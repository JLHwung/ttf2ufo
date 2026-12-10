//! Glyph outlines and per-glyph TrueType data: extractor's
//! extractOpenTypeGlyphs, extractGlyphPrograms and _extractCompositeFlags.

use std::fmt::Write as _;

use rayon::prelude::*;
use read_fonts::tables::glyf::{
    Anchor as TtAnchor, CompositeGlyphFlags, CurvePoint, Glyph as TtGlyph, SimpleGlyph,
};
use read_fonts::types::GlyphId;
use read_fonts::{FontRef, TableProvider};
use sha2::{Digest, Sha512};

use crate::Error;
use crate::buf::{Buf, LONGEST_INT, write_int};
use crate::instructions::lib_assembly_with;
use crate::names::GlyphOrder;
use crate::plist::{Dict, Value};
use crate::pyfmt::{Num, float_repr_signed};
use crate::ufo::{Component, Glyph, Point, PointType};

/// fontTools' otRound.
fn ot_round(v: f64) -> i64 {
    (v + 0.5).floor() as i64
}

/// fontTools' `floatToFixedToFloat(value, precisionBits=14)`.
fn f2dot14_round(v: f64) -> f64 {
    ot_round(v * 16384.0) as f64 / 16384.0
}

/// Buffers that a thread reuses from glyph to glyph.
#[derive(Default)]
struct Scratch {
    flags: Vec<u8>,
    points: Vec<CurvePoint>,
    hash: Buf,
}

/// The points of a simple glyph, as read-fonts' `SimpleGlyph::points` yields
/// them (none at all for a glyph whose data is too short for its points),
/// decoded in one go into `points`: the iterator costs several times more
/// per point.
fn read_points(glyph: &SimpleGlyph, flags: &mut Vec<u8>, points: &mut Vec<CurvePoint>) {
    const ON_CURVE: u8 = 0x01;
    const X_SHORT: u8 = 0x02;
    const Y_SHORT: u8 = 0x04;
    const REPEAT: u8 = 0x08;
    const X_SAME_OR_POSITIVE: u8 = 0x10;
    const Y_SAME_OR_POSITIVE: u8 = 0x20;
    const CUBIC: u8 = 0x80;
    /// The bytes a coordinate takes: one when short, none when the same as
    /// the previous one, else two.
    fn coordinate_len(flag: u8, short: u8, same: u8) -> usize {
        if flag & short != 0 {
            1
        } else if flag & same != 0 {
            0
        } else {
            2
        }
    }
    flags.clear();
    points.clear();
    let Some(count) = glyph
        .end_pts_of_contours()
        .last()
        .and_then(|last| last.get().checked_add(1))
    else {
        return;
    };
    let count = count as usize;
    let data = glyph.glyph_data();

    // The flags, each as often as it repeats, and the lengths of the
    // coordinate arrays that follow them.
    let mut bytes = data.iter();
    let (mut x_len, mut y_len) = (0, 0);
    while flags.len() < count {
        let Some(&flag) = bytes.next() else { return };
        let repeats = if flag & REPEAT != 0 {
            let Some(&repeats) = bytes.next() else { return };
            repeats as usize + 1
        } else {
            1
        };
        if repeats > count - flags.len() {
            return;
        }
        x_len += repeats * coordinate_len(flag, X_SHORT, X_SAME_OR_POSITIVE);
        y_len += repeats * coordinate_len(flag, Y_SHORT, Y_SAME_OR_POSITIVE);
        flags.resize(flags.len() + repeats, flag);
    }
    let coordinates = bytes.as_slice();
    if coordinates.len() < x_len + y_len {
        return;
    }
    let (mut xs, mut ys) = (
        coordinates[..x_len].iter(),
        coordinates[x_len..x_len + y_len].iter(),
    );

    // Each coordinate is a difference to the previous point's.
    fn delta(bytes: &mut std::slice::Iter<u8>, flag: u8, short: u8, same: u8) -> i16 {
        let mut byte = || *bytes.next().expect("the lengths were added up above");
        if flag & short != 0 {
            let value = byte() as i16;
            if flag & same != 0 { value } else { -value }
        } else if flag & same != 0 {
            0
        } else {
            i16::from_be_bytes([byte(), byte()])
        }
    }
    let (mut x, mut y) = (0i16, 0i16);
    points.extend(flags.iter().map(|&flag| {
        x = x.wrapping_add(delta(&mut xs, flag, X_SHORT, X_SAME_OR_POSITIVE));
        y = y.wrapping_add(delta(&mut ys, flag, Y_SHORT, Y_SAME_OR_POSITIVE));
        CurvePoint {
            x,
            y,
            on_curve: flag & ON_CURVE != 0,
            cubic: flag & CUBIC != 0,
        }
    }));
}

/// A glyph's TrueType program, and the hash of its outline when that is
/// known from the glyph alone.
struct Program<'a> {
    code: &'a [u8],
    id: Option<String>,
}

/// Read every glyph's outline, width, components, and TrueType program.
pub fn extract_glyphs(
    font: &FontRef,
    names: &GlyphOrder,
    unicodes: &[Vec<u32>],
) -> Result<Vec<Glyph>, Error> {
    let glyf = font.glyf()?;
    let loca = font.loca(None)?;
    let hmtx = font.hmtx()?;
    let vmtx = font.vmtx().ok();
    let vorg = font.vorg().ok();
    let num = names.len();

    // Glyphs are independent of each other here, so read them in parallel.
    type Read<'a> = (Glyph, Option<Program<'a>>);
    let read_glyph = |scratch: &mut Scratch, gid: usize| -> Result<Read, Error> {
        let Scratch {
            flags,
            points: pts,
            hash,
        } = scratch;
        let name = &names.names()[gid];
        let id = GlyphId::new(gid as u32);
        let width = hmtx.advance(id).unwrap_or(0) as i64;
        let lsb = hmtx.side_bearing(id).unwrap_or(0) as i32;
        let mut glyph = Glyph::new(name.clone(), width);
        glyph.unicodes = unicodes[gid].clone();
        let mut program = None;
        // the simple glyph, for the vertical origin below
        let mut simple = None;
        match loca.get_glyf(id, &glyf)? {
            None => {}
            Some(TtGlyph::Simple(g)) => {
                // OVERLAP_SIMPLE, which extractor doesn't read; written only
                // when set, as there is no overlap in most glyphs
                if g.has_overlapping_contours() {
                    glyph
                        .lib
                        .insert("public.truetype.overlap".into(), true.into());
                }
                // fontTools' glyph set shifts x by (hmtx lsb - stored xMin)
                let offset = lsb - g.x_min() as i32;
                read_points(&g, flags, pts);
                glyph.contours.reserve(g.end_pts_of_contours().len());
                let mut start = 0usize;
                for end in g.end_pts_of_contours() {
                    let end = end.get() as usize + 1;
                    let contour = pts.get(start..end).ok_or("bad glyf contour")?;
                    start = end;
                    let last = contour.last().ok_or("empty glyf contour")?;
                    let off_curve = |cubic: bool| {
                        if cubic {
                            PointType::Curve
                        } else {
                            PointType::QCurve
                        }
                    };
                    let mut seg = if last.on_curve {
                        PointType::Line
                    } else {
                        off_curve(last.cubic)
                    };
                    let mut points = Vec::with_capacity(contour.len());
                    for p in contour {
                        let typ = if p.on_curve {
                            let t = seg;
                            seg = PointType::Line;
                            Some(t)
                        } else {
                            seg = off_curve(p.cubic);
                            None
                        };
                        points.push(Point {
                            x: p.x as i32 + offset,
                            y: p.y as i32,
                            typ,
                        });
                    }
                    glyph.contours.push(points);
                }
                // extractGlyphPrograms' hash, of an outline without
                // components, while the points are at hand
                hash.clear();
                hash_width(hash, &glyph);
                hash_contours(hash, &glyph);
                program = Some(Program {
                    code: g.instructions(),
                    id: Some(hash_id(hash.as_slice())),
                });
                simple = Some(g);
            }
            Some(TtGlyph::Composite(g)) => {
                program = g.instructions().map(|code| Program { code, id: None });
                let mut object_libs = Dict::new();
                let mut overlap = false;
                for (ci, c) in g.components().enumerate() {
                    let base = names.name(c.glyph.to_u32());
                    let transform = component_info(&c).map_err(|e| format!("{name}: {e}"))?;
                    let identifier = format!("component{ci}");
                    let mut flags = Dict::new();
                    flags.insert(
                        "public.truetype.roundOffsetToGrid".into(),
                        c.flags
                            .contains(CompositeGlyphFlags::ROUND_XY_TO_GRID)
                            .into(),
                    );
                    flags.insert(
                        "public.truetype.useMyMetrics".into(),
                        c.flags.contains(CompositeGlyphFlags::USE_MY_METRICS).into(),
                    );
                    object_libs.insert(identifier.clone(), Value::Dict(flags));
                    // OVERLAP_COMPOUND belongs on the first component; any
                    // will do (extractor takes the last component's flag)
                    overlap |= c.flags.contains(CompositeGlyphFlags::OVERLAP_COMPOUND);
                    glyph.components.push(Component {
                        base,
                        transform,
                        identifier: Some(identifier),
                    });
                }
                glyph
                    .lib
                    .insert("public.objectLibs".into(), Value::Dict(object_libs));
                if !glyph.components.is_empty() {
                    glyph
                        .lib
                        .insert("public.truetype.overlap".into(), overlap.into());
                }
            }
        }

        // vertical metrics
        if let Some(vmtx) = &vmtx
            && let Some(height) = vmtx.advance(id)
        {
            glyph.height = height as i64;
            if let Some(vorg) = &vorg {
                glyph.lib.insert(
                    "public.verticalOrigin".into(),
                    (vorg.vertical_origin_y(id) as i64).into(),
                );
            } else {
                let tsb = vmtx.side_bearing(id).unwrap_or(0) as i64;
                let mut y_max = None;
                match &simple {
                    Some(g) => simple_y_max(g, pts, None, &mut y_max)?,
                    None => control_y_max(&glyf, &loca, num, id, None, 0, &mut y_max)?,
                }
                if let Some(y_max) = y_max {
                    // a whole number as an integer, as the UFO 3 spec asks,
                    // though the arithmetic gave a float
                    let origin = add(Num::Int(tsb), y_max);
                    glyph
                        .lib
                        .insert("public.verticalOrigin".into(), origin.into());
                }
            }
        }
        Ok((glyph, program))
    };
    let (mut glyphs, programs): (Vec<Glyph>, Vec<Option<Program>>) = (0..num)
        .into_par_iter()
        .map_init(Scratch::default, read_glyph)
        .collect::<Result<Vec<_>, Error>>()?
        .into_iter()
        .unzip();

    // extractGlyphPrograms: needs every glyph's outline for the component hash
    let instructions: Vec<Option<Dict>> = programs
        .into_par_iter()
        .enumerate()
        .map_init(
            Default::default,
            |scratch, (gid, program)| -> Result<_, Error> {
                let (hash, assembly): &mut (Buf, Vec<u8>) = scratch;
                let Some(program) = program else {
                    return Ok(None);
                };
                let id = match program.id {
                    Some(id) => id,
                    None => {
                        hash.clear();
                        hash_width(hash, &glyphs[gid]);
                        hash_glyph(&glyphs, names, gid, true, &mut Vec::new(), hash)?;
                        hash_id(hash.as_slice())
                    }
                };
                let entries = [
                    (
                        "assembly".to_string(),
                        lib_assembly_with(program.code, assembly)?.into(),
                    ),
                    ("formatVersion".to_string(), "1".into()),
                    ("id".to_string(), id.into()),
                ];
                // in key order, which builds the dict without comparisons
                Ok(Some(Dict::from_iter(entries)))
            },
        )
        .collect::<Result<_, Error>>()?;
    glyphs
        .par_iter_mut()
        .zip(instructions)
        .for_each(|(glyph, instructions)| {
            if let Some(dict) = instructions {
                glyph
                    .lib
                    .insert("public.truetype.instructions".into(), Value::Dict(dict));
            }
        });
    Ok(glyphs)
}

/// The start of HashPointPen's pre-image: the advance width.
fn hash_width(out: &mut Buf, glyph: &Glyph) {
    out.push(b'w');
    out.extend(itoa::Buffer::new().format(glyph.width).as_bytes());
}

/// HashPointPen's pre-image of the contours: `f"{tag}{x:g}{y:+g}"` for each
/// point (coordinates are ints), and `|` after each contour.
fn hash_contours(out: &mut Buf, glyph: &Glyph) {
    for contour in &glyph.contours {
        // hot path: written in place, into room for the longest points
        const LONGEST: usize = 1 + LONGEST_INT + 1 + LONGEST_INT;
        let room = out.room(contour.len() * LONGEST + 1);
        let mut at = 0;
        for p in contour {
            room[at] = p.typ.map_or(b'o', |t| t.as_str().as_bytes()[0]);
            at += 1;
            at = write_int(room, at, p.x);
            if p.y >= 0 {
                room[at] = b'+';
                at += 1;
            }
            at = write_int(room, at, p.y);
        }
        room[at] = b'|';
        out.wrote(at + 1);
    }
}

/// HashPointPen's `hash`: the pre-image itself when short, else its SHA-512.
fn hash_id(data: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    if data.len() < 128 {
        return String::from_utf8(data.to_vec()).expect("the pre-image is ASCII");
    }
    let mut id = String::with_capacity(128);
    for byte in Sha512::digest(data) {
        id.push(HEX[(byte >> 4) as usize] as char);
        id.push(HEX[(byte & 15) as usize] as char);
    }
    id
}

/// HashPointPen pre-image of a glyph, drawn as extractor does: through a
/// RoundingPointPen at the top level (`rounding`), directly for nested
/// components.
fn hash_glyph(
    glyphs: &[Glyph],
    names: &GlyphOrder,
    gid: usize,
    rounding: bool,
    stack: &mut Vec<usize>,
    out: &mut Buf,
) -> Result<(), Error> {
    let glyph = &glyphs[gid];
    hash_contours(out, glyph);
    for c in &glyph.components {
        let tr: String = if rounding {
            let mut s = String::new();
            for v in &c.transform[..4] {
                s.push_str(&float_repr_signed(f2dot14_round(v.as_f64())));
            }
            for v in &c.transform[4..] {
                write!(s, "{:+}", ot_round(v.as_f64()))?;
            }
            s
        } else {
            c.transform.iter().map(|v| v.repr_signed()).collect()
        };
        out.push(b'[');
        let base = names
            .gid(&c.base)
            .ok_or_else(|| format!("missing component base glyph {}", c.base))?
            as usize;
        if stack.contains(&base) || stack.len() > 1000 {
            // Python recurses until RecursionError
            return Err(format!("component cycle through glyph {}", c.base).into());
        }
        stack.push(base);
        hash_glyph(glyphs, names, base, false, stack, out)?;
        stack.pop();
        out.push(b'(');
        out.extend(tr.as_bytes());
        out.extend(b")]");
    }
    Ok(())
}

/// fontTools' `GlyphComponent.getComponentInfo()` transform:
/// (xx, xy, yx, yy, dx, dy), with ints where fontTools has ints.
fn component_info(c: &read_fonts::tables::glyf::Component) -> Result<[Num; 6], Error> {
    let TtAnchor::Offset { x, y } = c.anchor else {
        return Err("point-matched components are not supported".into());
    };
    let f = |v: read_fonts::types::F2Dot14| Num::Float(v.to_f64());
    let t = &c.transform;
    let scale_flags = CompositeGlyphFlags::WE_HAVE_A_SCALE
        | CompositeGlyphFlags::WE_HAVE_AN_X_AND_Y_SCALE
        | CompositeGlyphFlags::WE_HAVE_A_TWO_BY_TWO;
    // fontTools' (xx, xy, yx, yy); read-fonts names the 2x2 skews yx, xy
    let [xx, xy, yx, yy] = if c.flags.contains(CompositeGlyphFlags::WE_HAVE_A_TWO_BY_TWO) {
        [f(t.xx), f(t.yx), f(t.xy), f(t.yy)]
    } else if c.flags.intersects(scale_flags) {
        [f(t.xx), Num::Int(0), Num::Int(0), f(t.yy)]
    } else {
        [Num::Int(1), Num::Int(0), Num::Int(0), Num::Int(1)]
    };
    Ok([xx, xy, yx, yy, Num::Int(x as i64), Num::Int(y as i64)])
}

/// Python `a + b` on ints and floats.
fn add(a: Num, b: Num) -> Num {
    match (a, b) {
        (Num::Int(a), Num::Int(b)) => Num::Int(a + b),
        _ => Num::Float(a.as_f64() + b.as_f64()),
    }
}

/// Python `a * b` on ints and floats.
fn mul(a: Num, b: Num) -> Num {
    match (a, b) {
        (Num::Int(a), Num::Int(b)) => Num::Int(a * b),
        _ => Num::Float(a.as_f64() * b.as_f64()),
    }
}

/// Python `0.5 * (a + b)`, BasePen's implied on-curve point.
fn half_sum(a: Num, b: Num) -> Num {
    Num::Float(0.5 * add(a, b).as_f64())
}

type Pt = (Num, Num);

/// `Glyph.draw`'s cubic implied point: `maybeInt((a + b) * 0.5)` per axis.
fn maybe_int_mid(a: Pt, b: Pt) -> Pt {
    let mid = |u: Num, v: Num| {
        let m = add(u, v).as_f64() * 0.5;
        if m == m.trunc() {
            Num::Int(m as i64)
        } else {
            Num::Float(m)
        }
    };
    (mid(a.0, b.0), mid(a.1, b.1))
}

/// `Transform.transform(other)`: `outer` applied after `inner`.
fn compose(outer: &[Num; 6], inner: &[Num; 6]) -> [Num; 6] {
    let [xx1, xy1, yx1, yy1, dx1, dy1] = *inner;
    let [xx2, xy2, yx2, yy2, dx2, dy2] = *outer;
    [
        add(mul(xx1, xx2), mul(xy1, yx2)),
        add(mul(xx1, xy2), mul(xy1, yy2)),
        add(mul(yx1, xx2), mul(yy1, yx2)),
        add(mul(yx1, xy2), mul(yy1, yy2)),
        add(add(mul(xx2, dx1), mul(yx2, dy1)), dx2),
        add(add(mul(xy2, dx1), mul(yy2, dy1)), dy2),
    ]
}

/// `Transform.transformPoint`, or the point itself without a TransformPen.
fn apply(t: Option<&[Num; 6]>, (x, y): Pt) -> Pt {
    match t {
        None => (x, y),
        Some(&[xx, xy, yx, yy, dx, dy]) => (
            add(add(mul(xx, x), mul(yx, y)), dx),
            add(add(mul(xy, x), mul(yy, y)), dy),
        ),
    }
}

/// `updateBounds` on yMax: Python's `max(yMax, y)` keeps the earlier value
/// on a tie, which decides between an int and an equal float.
fn update(y_max: &mut Option<Num>, y: Num) {
    if y_max.is_none_or(|m| y.as_f64() > m.as_f64()) {
        *y_max = Some(y);
    }
}

/// `BasePen.qCurveTo` via `decomposeQuadraticSegment` into
/// `ControlBoundsPen._qCurveToOne`: off-curve and implied points in order.
fn quad_segments(points: &[Pt], y_max: &mut Option<Num>) {
    let n = points.len() - 1;
    for i in 0..n - 1 {
        update(y_max, points[i].1);
        update(y_max, half_sum(points[i].1, points[i + 1].1));
    }
    update(y_max, points[n - 1].1);
    update(y_max, points[n].1);
}

/// yMax of a glyph's control points as extractor gets it: the glyph drawn
/// (`Glyph.draw`) into a `ControlBoundsPen`, which decomposes components
/// through a `TransformPen` unless their transform is the identity. The
/// result is a Python int or float, as the arithmetic makes it.
fn control_y_max(
    glyf: &read_fonts::tables::glyf::Glyf,
    loca: &read_fonts::tables::loca::Loca,
    num_glyphs: usize,
    id: GlyphId,
    transform: Option<&[Num; 6]>,
    depth: usize,
    y_max: &mut Option<Num>,
) -> Result<(), Error> {
    if depth > 1000 {
        // a component cycle: Python recurses until RecursionError
        return Err("component nesting too deep".into());
    }
    match loca.get_glyf(id, glyf)? {
        None => {}
        Some(TtGlyph::Simple(g)) => {
            let (mut flags, mut pts) = (Vec::new(), Vec::new());
            read_points(&g, &mut flags, &mut pts);
            simple_y_max(&g, &pts, transform, y_max)?;
        }
        Some(TtGlyph::Composite(g)) => {
            for c in g.components() {
                let info = component_info(&c)?;
                // DecomposingPen skips components missing from the glyph set
                if c.glyph.to_u32() as usize >= num_glyphs {
                    continue;
                }
                let t = match transform {
                    Some(outer) => compose(outer, &info),
                    None => info,
                };
                let identity = t
                    .iter()
                    .zip([1.0, 0.0, 0.0, 1.0, 0.0, 0.0])
                    .all(|(v, d)| v.as_f64() == d);
                let inner = (!identity).then_some(&t);
                control_y_max(glyf, loca, num_glyphs, c.glyph, inner, depth + 1, y_max)?;
            }
        }
    }
    Ok(())
}

/// [`control_y_max`] of a simple glyph, whose points are `pts`.
fn simple_y_max(
    g: &SimpleGlyph,
    pts: &[CurvePoint],
    transform: Option<&[Num; 6]>,
    y_max: &mut Option<Num>,
) -> Result<(), Error> {
    let tp = |p: &read_fonts::tables::glyf::CurvePoint| {
        apply(transform, (Num::Int(p.x as i64), Num::Int(p.y as i64)))
    };
    let mut start = 0usize;
    for end in g.end_pts_of_contours() {
        let end = end.get() as usize + 1;
        let contour = pts.get(start..end).ok_or("bad glyf contour")?;
        start = end;
        if contour.is_empty() {
            return Err("empty glyf contour".into());
        }
        let raw = |p: &read_fonts::tables::glyf::CurvePoint| -> Pt {
            (Num::Int(p.x as i64), Num::Int(p.y as i64))
        };
        match contour.iter().position(|p| p.on_curve) {
            None if contour.iter().any(|p| p.cubic) => {
                // all off-curve cubic: implied on-curve points
                // computed in glyph space, then curveTo(p1, p2, p3)
                if !contour.iter().all(|p| p.cubic) || contour.len() % 2 != 0 {
                    return Err("malformed cubic glyf contour".into());
                }
                let n = contour.len();
                let (l, f) = (raw(&contour[n - 1]), raw(&contour[0]));
                update(y_max, apply(transform, maybe_int_mid(l, f)).1);
                for i in (0..n).step_by(2) {
                    let p2 = raw(&contour[i + 1]);
                    let p4 = raw(&contour[(i + 2) % n]);
                    update(y_max, tp(&contour[i]).1);
                    update(y_max, tp(&contour[i + 1]).1);
                    update(y_max, apply(transform, maybe_int_mid(p2, p4)).1);
                }
            }
            None => {
                // qCurveTo(*offCurves, None): implied start point first
                let mut points: Vec<Pt> = contour.iter().map(tp).collect();
                let (last, first) = (points[points.len() - 1], points[0]);
                let implied = (half_sum(last.0, first.0), half_sum(last.1, first.1));
                update(y_max, implied.1);
                points.push(implied);
                quad_segments(&points, y_max);
            }
            Some(first_on) => {
                // rotated to end on the first on-curve point, the moveTo
                let f = first_on + 1;
                let rotated: Vec<_> = contour[f..].iter().chain(&contour[..f]).collect();
                update(y_max, tp(rotated[rotated.len() - 1]).1);
                let mut rest = &rotated[..];
                while !rest.is_empty() {
                    let next_on = rest.iter().position(|p| p.on_curve).unwrap() + 1;
                    if next_on == 1 {
                        if rest.len() > 1 {
                            update(y_max, tp(rest[0]).1);
                        }
                    } else if rest[..next_on - 1].iter().any(|p| p.cubic) {
                        let count = next_on;
                        if !rest[..count - 1].iter().all(|p| p.cubic)
                            || count < 3
                            || (count - 1) % 2 != 0
                        {
                            return Err("malformed cubic glyf contour".into());
                        }
                        for i in (0..count - 3).step_by(2) {
                            update(y_max, tp(rest[i]).1);
                            update(y_max, tp(rest[i + 1]).1);
                            let mid = maybe_int_mid(raw(rest[i + 1]), raw(rest[i + 2]));
                            update(y_max, apply(transform, mid).1);
                        }
                        for p in &rest[count - 3..count] {
                            update(y_max, tp(p).1);
                        }
                    } else {
                        let seg: Vec<Pt> = rest[..next_on].iter().map(|p| tp(p)).collect();
                        quad_segments(&seg, y_max);
                    }
                    rest = &rest[next_on..];
                }
            }
        }
    }
    Ok(())
}
