//! An in-memory UFO and its serialization, matching what ufoLib2's
//! `Font.save(path, structure="package")` writes.

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use rayon::prelude::*;

use crate::Error;
use crate::buf::{Buf, LONGEST_INT, write_int};
use crate::plist::{self, Dict, Sink, Value, escape_attr};
use crate::pyfmt::Num;

/// The segment type of an on-curve point. Contours from TrueType outlines
/// are closed, so there is no `move`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PointType {
    /// `line`
    Line,
    /// `curve` (cubic)
    Curve,
    /// `qcurve` (quadratic)
    QCurve,
}

impl PointType {
    /// The `type` attribute in a .glif file.
    pub fn as_str(self) -> &'static str {
        match self {
            PointType::Line => "line",
            PointType::Curve => "curve",
            PointType::QCurve => "qcurve",
        }
    }
}

/// A contour point in font units. Kept small (12 bytes): a large CJK font
/// has tens of millions of them.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Point {
    /// Horizontal position.
    pub x: i32,
    /// Vertical position.
    pub y: i32,
    /// Segment type; `None` for off-curve points.
    pub typ: Option<PointType>,
}

/// A reference to another glyph, placed with an affine transformation.
#[derive(Clone, Debug, PartialEq)]
pub struct Component {
    /// Name of the referenced glyph.
    pub base: String,
    /// (xScale, xyScale, yxScale, yScale, xOffset, yOffset)
    pub transform: [Num; 6],
    /// The component's identifier, the key of its entry in the glyph lib's
    /// `public.objectLibs`.
    pub identifier: Option<String>,
}

/// A named anchor point, taken from GPOS attachment or a GDEF ligature
/// caret.
#[derive(Clone, Debug, PartialEq)]
pub struct Anchor {
    /// Horizontal position.
    pub x: i64,
    /// Vertical position; 0 for a ligature caret, which has none.
    pub y: i64,
    /// Anchor name. For mark attachment, `Anchor-N` on base glyphs and
    /// `_Anchor-N` on marks, where N numbers the anchor groups, as extractor
    /// names them; `caret_N` for a ligature's Nth caret.
    pub name: String,
}

/// A glyph of the default layer, written as one `.glif` file.
#[derive(Clone, Debug, PartialEq)]
pub struct Glyph {
    /// Glyph name.
    pub name: String,
    /// Advance width.
    pub width: i64,
    /// Advance height, from `vmtx`; 0 when the font has none.
    pub height: i64,
    /// Code points mapped to this glyph, in the order extractor lists them.
    pub unicodes: Vec<u32>,
    /// Anchors, in the order they are written.
    pub anchors: Vec<Anchor>,
    /// Closed contours; each is a list of points.
    pub contours: Vec<Vec<Point>>,
    /// Components, written after the contours.
    pub components: Vec<Component>,
    /// The glyph's `lib`, such as `public.objectLibs`, `public.truetype.overlap`
    /// and `public.truetype.instructions`.
    pub lib: Dict,
}

impl Glyph {
    /// An empty glyph with the given name and advance width.
    pub fn new(name: String, width: i64) -> Self {
        Glyph {
            name,
            width,
            height: 0,
            unicodes: Vec::new(),
            anchors: Vec::new(),
            contours: Vec::new(),
            components: Vec::new(),
            lib: Dict::new(),
        }
    }

    /// The .glif file, as fontTools' glifLib writes format 2.
    pub fn to_glif(&self) -> String {
        // room for most glyphs, so that the buffer doesn't grow in steps
        let mut glif = Buf::with_room(4096);
        self.write_glif(&mut glif);
        String::from_utf8(glif.into_vec()).expect("a .glif is written from strings")
    }

    /// Append the .glif file ([`Glyph::to_glif`]) to `out`.
    pub(crate) fn write_glif(&self, out: &mut Buf) {
        let s = out;
        s.text("<?xml version='1.0' encoding='UTF-8'?>\n<glyph name=\"");
        s.text(&escape_attr(&self.name));
        s.text("\" format=\"2\">\n");
        let mut num = itoa::Buffer::new();
        if self.width != 0 || self.height != 0 {
            s.text("  <advance");
            if self.height != 0 {
                s.text(" height=\"");
                s.text(num.format(self.height));
                s.text("\"");
            }
            if self.width != 0 {
                s.text(" width=\"");
                s.text(num.format(self.width));
                s.text("\"");
            }
            s.text("/>\n");
        }
        for (i, u) in self.unicodes.iter().enumerate() {
            // each code point once; a glyph has few
            if !self.unicodes[..i].contains(u) {
                s.text("  <unicode hex=\"");
                write_hex(s, *u);
                s.text("\"/>\n");
            }
        }
        for a in &self.anchors {
            s.text("  <anchor x=\"");
            s.text(num.format(a.x));
            s.text("\" y=\"");
            s.text(num.format(a.y));
            s.text("\" name=\"");
            s.text(&escape_attr(&a.name));
            s.text("\"/>\n");
        }
        s.text("  <outline>\n");
        self.write_contours(s);
        const NAMES: [&str; 6] = [
            "xScale", "xyScale", "yxScale", "yScale", "xOffset", "yOffset",
        ];
        const DEFAULTS: [f64; 6] = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];
        for c in &self.components {
            s.text("    <component base=\"");
            s.text(&escape_attr(&c.base));
            s.text("\"");
            for i in 0..6 {
                if c.transform[i].as_f64() != DEFAULTS[i] {
                    s.text(" ");
                    s.text(NAMES[i]);
                    s.text("=\"");
                    // A whole number as an integer, as the UFO 3 spec asks:
                    // fontTools has floats for a scale (-1.0). The outline
                    // hashes are made from fontTools' numbers all the same.
                    match c.transform[i].as_int() {
                        Some(value) => s.text(num.format(value)),
                        None => s.text(&c.transform[i].repr()),
                    }
                    s.text("\"");
                }
            }
            if let Some(id) = &c.identifier {
                s.text(" identifier=\"");
                s.text(&escape_attr(id));
                s.text("\"");
            }
            s.text("/>\n");
        }
        s.text("  </outline>\n");
        if !self.lib.is_empty() {
            s.text("  <lib>\n");
            plist::write_dict_to(s, &self.lib, 2);
            s.text("  </lib>\n");
        }
        s.text("</glyph>\n");
    }

    /// Append the `<contour>` elements. A large font has tens of millions of
    /// points, so each point is written into room made ahead, in pieces of
    /// fixed sizes: appending pieces of varying length costs several times
    /// more.
    fn write_contours(&self, out: &mut Buf) {
        const OPEN: &[u8] = b"    <contour>\n";
        const CLOSE: &[u8] = b"    </contour>\n";
        const X: &[u8; 16] = b"      <point x=\"";
        const Y: &[u8; 5] = b"\" y=\"";
        /// The end of a point element, padded, and its length.
        type End = ([u8; 18], usize);
        const fn end(text: &[u8]) -> End {
            let mut padded = [0; 18];
            let mut i = 0;
            while i < text.len() {
                padded[i] = text[i];
                i += 1;
            }
            (padded, text.len())
        }
        const OFF_CURVE: End = end(b"\"/>\n");
        const LINE: End = end(b"\" type=\"line\"/>\n");
        const CURVE: End = end(b"\" type=\"curve\"/>\n");
        const QCURVE: End = end(b"\" type=\"qcurve\"/>\n");
        const LONGEST: usize = X.len() + LONGEST_INT + Y.len() + LONGEST_INT + 18;

        let points: usize = self.contours.iter().map(Vec::len).sum();
        let room = self.contours.len() * (OPEN.len() + CLOSE.len()) + points * LONGEST;
        let buf = out.room(room);
        let mut at = 0;
        for contour in &self.contours {
            buf[at..at + OPEN.len()].copy_from_slice(OPEN);
            at += OPEN.len();
            for p in contour {
                buf[at..at + X.len()].copy_from_slice(X);
                at = write_int(buf, at + X.len(), p.x);
                buf[at..at + Y.len()].copy_from_slice(Y);
                at = write_int(buf, at + Y.len(), p.y);
                let (end, len) = match p.typ {
                    None => &OFF_CURVE,
                    Some(PointType::Line) => &LINE,
                    Some(PointType::Curve) => &CURVE,
                    Some(PointType::QCurve) => &QCURVE,
                };
                buf[at..at + 18].copy_from_slice(end);
                at += len;
            }
            buf[at..at + CLOSE.len()].copy_from_slice(CLOSE);
            at += CLOSE.len();
        }
        out.wrote(at);
    }
}

/// Append a code point as glifLib does: `"%04X"`.
fn write_hex(out: &mut Buf, value: u32) {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let digits = (8 - value.leading_zeros() as usize / 4).max(4);
    for i in (0..digits).rev() {
        out.push(HEX[(value >> (4 * i) & 15) as usize]);
    }
}

/// fontTools' `reservedFileNames`.
const RESERVED: &[&str] = &[
    "con", "prn", "aux", "clock$", "nul", "a:-z:", "com1", "lpt1", "lpt2", "lpt3", "com2", "com3",
    "com4",
];

/// fontTools.misc.filenames.userNameToFileName with suffix ".glif".
pub fn glyph_file_name(name: &str, existing_lower: &mut HashSet<String>) -> String {
    if let Some(file) = ascii_glyph_file_name(name) {
        // an ASCII name without capitals is its own lower case
        if file.bytes().any(|b| b.is_ascii_uppercase()) {
            let lower = file.to_ascii_lowercase();
            if !existing_lower.contains(&lower) {
                existing_lower.insert(lower);
                return file;
            }
        } else if !existing_lower.contains(&file) {
            existing_lower.insert(file.clone());
            return file;
        }
        // a clash: the general case below
    }
    general_glyph_file_name(name, existing_lower)
}

/// [`glyph_file_name`], for any name.
fn general_glyph_file_name(name: &str, existing_lower: &mut HashSet<String>) -> String {
    // fontTools' list has r"\0" (backslash, zero), so NUL is not replaced
    const ILLEGAL: &[char] = &['"', '*', '+', '/', ':', '<', '>', '?', '[', '\\', ']', '|'];
    const SUFFIX: &str = ".glif";
    let mut user = name.to_string();
    if user.starts_with('.') {
        user = format!("_{}", &user[1..]);
    }
    let mut filtered = String::new();
    for c in user.chars() {
        if ILLEGAL.contains(&c) || (1..32).contains(&(c as u32)) || c as u32 == 0x7F {
            filtered.push('_');
        } else {
            filtered.push(c);
            // `character != character.lower()`, without allocating
            if !c.to_lowercase().eq(std::iter::once(c)) {
                filtered.push('_');
            }
        }
    }
    // truncated before the reserved-name prefixes are added
    let filtered: String = filtered.chars().take(255 - SUFFIX.len()).collect();
    let mut base: String = filtered
        .split('.')
        .map(|part| {
            if RESERVED.contains(&part.to_lowercase().as_str()) {
                format!("_{part}")
            } else {
                part.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join(".");
    let mut file = format!("{base}{SUFFIX}");
    let mut file_lower = file.to_lowercase();
    if existing_lower.contains(&file_lower) {
        // handleClash1: room for a 15-digit counter between name and suffix
        let len = base.chars().count();
        if len + SUFFIX.len() + 15 > 255 {
            base = base.chars().take(255 - SUFFIX.len() - 15).collect();
        }
        let mut n = 1u64;
        loop {
            let cand = format!("{base}{n:015}{SUFFIX}");
            let cand_lower = cand.to_lowercase();
            if !existing_lower.contains(&cand_lower) {
                file = cand;
                file_lower = cand_lower;
                break;
            }
            n += 1;
        }
    }
    existing_lower.insert(file_lower);
    file
}

/// [`glyph_file_name`] before it looks for clashes, for the usual glyph
/// name: ASCII, without control characters, and short enough that nothing
/// is cut off. `None` for other names.
fn ascii_glyph_file_name(name: &str) -> Option<String> {
    const SUFFIX: &str = ".glif";
    let bytes = name.as_bytes();
    // every character may get a `_` after it
    if bytes.len() > (255 - SUFFIX.len()) / 2 || !bytes.iter().all(|b| (0x20..0x7F).contains(b)) {
        return None;
    }
    let mut file = String::with_capacity(2 * bytes.len() + 1 + SUFFIX.len());
    // The part between dots that is being written starts here. A part that
    // is a reserved name gets a `_` before it.
    let mut part = 0;
    let end_part = |file: &mut String, part: usize| {
        if RESERVED.contains(&&file[part..]) {
            file.insert(part, '_');
        }
    };
    for (i, &b) in bytes.iter().enumerate() {
        match b {
            b'.' if i == 0 => file.push('_'),
            b'.' => {
                end_part(&mut file, part);
                file.push('.');
                part = file.len();
            }
            b'"' | b'*' | b'+' | b'/' | b':' | b'<' | b'>' | b'?' | b'[' | b'\\' | b']' | b'|' => {
                file.push('_')
            }
            b'A'..=b'Z' => {
                file.push(b as char);
                file.push('_');
            }
            _ => file.push(b as char),
        }
    }
    end_part(&mut file, part);
    file.push_str(SUFFIX);
    Some(file)
}

/// glifLib's `GLIFPointPen` validation that TrueType outlines can fail: a
/// curve point after more than two off-curve points (a cubic segment with
/// several off-curve pairs). The count restarts with each contour.
fn check_outline(glyph: &Glyph) -> Result<(), Error> {
    for contour in &glyph.contours {
        // TrueType outlines rarely have cubic curves; looking for one this
        // way takes no branch per point
        let curves = contour
            .iter()
            .fold(false, |any, p| any | (p.typ == Some(PointType::Curve)));
        if !curves {
            continue;
        }
        let mut off_curves = 0;
        for p in contour {
            match p.typ {
                None => off_curves += 1,
                Some(t) => {
                    if t == PointType::Curve && off_curves > 2 {
                        return Err("too many offcurve points before curve point.".into());
                    }
                    off_curves = 0;
                }
            }
        }
    }
    Ok(())
}

/// A whole UFO in memory.
#[derive(Clone, Debug, Default)]
pub struct Ufo {
    /// `fontinfo.plist`.
    pub info: Dict,
    /// `lib.plist`; not written when empty.
    pub lib: Dict,
    /// `groups.plist`; not written when empty.
    pub groups: Dict,
    /// `kerning.plist`; not written when empty.
    pub kerning: Dict,
    /// `features.fea`; not written when empty.
    pub features: String,
    /// In glyph order.
    pub glyphs: Vec<Glyph>,
}

impl Ufo {
    /// The glyph with the given name, if any.
    pub fn glyph(&self, name: &str) -> Option<&Glyph> {
        self.glyphs.iter().find(|g| g.name == name)
    }

    /// Fail where ufoLib2's save fails: a string that goes into a plist or
    /// .glif is not XML compatible (see [`plist::check_xml_str`]; features.fea
    /// is plain text and is not checked), or glifLib's point pen rejects an
    /// outline.
    pub fn validate(&self) -> Result<(), Error> {
        for (file, dict) in [
            ("fontinfo.plist", &self.info),
            ("groups.plist", &self.groups),
            ("kerning.plist", &self.kerning),
            ("lib.plist", &self.lib),
        ] {
            plist::check_xml_dict(dict)
                .map_err(|e| format!("'{file}' could not be written: {e}"))?;
        }
        self.glyphs
            .par_iter()
            .try_for_each(|g| -> Result<(), Error> {
                let strings = std::iter::once(&g.name)
                    .chain(g.anchors.iter().map(|a| &a.name))
                    .chain(g.components.iter().map(|c| &c.base))
                    .chain(g.components.iter().filter_map(|c| c.identifier.as_ref()));
                strings
                    .map(|s| plist::check_xml_str(s))
                    .chain(std::iter::once(plist::check_xml_dict(&g.lib)))
                    .chain(std::iter::once(check_outline(g)))
                    .collect::<Result<(), Error>>()
                    .map_err(|e| format!("glyph {:?} could not be written: {e}", g.name).into())
            })
    }

    /// Every file of the UFO package: relative path -> content. Fails where
    /// ufoLib2's save fails (see [`Ufo::validate`]).
    ///
    /// This holds the whole package in memory; [`Ufo::save`] and [`Ufo::sync`]
    /// render each glyph only while writing it.
    pub fn to_files(&self) -> Result<BTreeMap<PathBuf, Vec<u8>>, Error> {
        let package = self.package()?;
        let mut files: Vec<(PathBuf, Vec<u8>)> = package
            .glyphs
            .into_par_iter()
            .map_init(Buf::default, |glif, (path, g)| {
                glif.clear();
                g.write_glif(glif);
                // a copy of the right size; `glif` has grown to the largest
                (path, glif.as_slice().to_vec())
            })
            .collect();
        files.extend(package.files);
        // The map is built much faster from sorted files, and comparing
        // paths is slow: sort by the text of the path, which mostly agrees.
        files.par_sort_by(|a, b| a.0.as_os_str().cmp(b.0.as_os_str()));
        Ok(files.into_iter().collect())
    }

    /// The package's files, with the .glif files left to render: validates
    /// first, so nothing is written for a UFO that ufoLib2 would refuse.
    fn package(&self) -> Result<Package<'_>, Error> {
        self.validate()?;
        let mut files = Vec::new();
        let mut put = |path: &str, content: String| {
            files.push((PathBuf::from(path), content.into_bytes()));
        };
        let mut meta = Dict::new();
        meta.insert("creator".into(), "com.github.fonttools.ufoLib".into());
        meta.insert("formatVersion".into(), 3.into());
        put("metainfo.plist", plist::dict_file(&meta));
        put("fontinfo.plist", plist::dict_file(&self.info));
        if !self.groups.is_empty() {
            put("groups.plist", plist::dict_file(&self.groups));
        }
        if !self.kerning.is_empty() {
            put("kerning.plist", plist::dict_file(&self.kerning));
        }
        if !self.features.is_empty() {
            put("features.fea", self.features.clone());
        }
        if !self.lib.is_empty() {
            put("lib.plist", plist::dict_file(&self.lib));
        }
        put(
            "layercontents.plist",
            plist::to_file(&Value::Array(vec![Value::Array(vec![
                "public.default".into(),
                "glyphs".into(),
            ])])),
        );
        let mut existing = HashSet::with_capacity(self.glyphs.len());
        let mut glyphs = Vec::with_capacity(self.glyphs.len());
        for g in &self.glyphs {
            let file = glyph_file_name(&g.name, &mut existing);
            glyphs.push((PathBuf::from(format!("glyphs/{file}")), g));
        }
        put("glyphs/contents.plist", contents_plist(&glyphs));
        Ok(Package { files, glyphs })
    }

    /// Write the UFO to `path`, which must not exist yet.
    pub fn save(&self, path: &Path) -> Result<(), Error> {
        if path.exists() {
            return Err(format!("{} already exists", path.display()).into());
        }
        let timer = crate::Timer::new();
        let package = self.package()?;
        timer.lap("serialize");
        std::fs::create_dir_all(path.join("glyphs"))?;
        package.for_each_file(|_, rel, content| Ok(std::fs::write(path.join(rel), content)?))?;
        timer.lap("write");
        Ok(())
    }

    /// Update the UFO at `path` in place: rewrite only files whose content
    /// changed and remove files the UFO no longer has. Returns
    /// (files written, files removed).
    pub fn sync(&self, path: &Path) -> Result<(usize, usize), Error> {
        let timer = crate::Timer::new();
        let package = self.package()?;
        timer.lap("serialize");
        std::fs::create_dir_all(path.join("glyphs"))?;
        let written = AtomicUsize::new(0);
        package.for_each_file(|old, rel, content| {
            let full = path.join(rel);
            if !same_content(&full, content, old) {
                std::fs::write(&full, content)?;
                written.fetch_add(1, Ordering::Relaxed);
            }
            Ok(())
        })?;
        timer.lap("compare/write");
        let produced: HashSet<&Path> = package.paths().collect();
        let mut removed = 0;
        for dir in [path.to_path_buf(), path.join("glyphs")] {
            for entry in std::fs::read_dir(&dir)? {
                let entry = entry?;
                if !entry.file_type()?.is_file() {
                    continue;
                }
                if !produced.contains(entry.path().strip_prefix(path)?) {
                    std::fs::remove_file(entry.path())?;
                    removed += 1;
                }
            }
        }
        Ok((written.into_inner(), removed))
    }
}

/// `glyphs/contents.plist`: a dict of glyph name -> file name, written
/// without making the dict. `glyphs` has each glyph with its path in the
/// package.
fn contents_plist(glyphs: &[(PathBuf, &Glyph)]) -> String {
    // A dict's keys are sorted, and of the glyphs with one name the last
    // one's file is the name's value.
    let mut entries: Vec<(&str, &Path)> = glyphs
        .iter()
        .map(|(path, glyph)| (glyph.name.as_str(), path.as_path()))
        .collect();
    if !entries.is_sorted_by(|a, b| a.0 < b.0) {
        entries.par_sort_by_key(|&(name, _)| name);
    }
    plist::file_with(|out| {
        if entries.is_empty() {
            out.push_str("  <dict/>\n");
            return;
        }
        out.push_str("  <dict>\n");
        for (i, (name, path)) in entries.iter().enumerate() {
            if entries.get(i + 1).is_some_and(|next| next.0 == *name) {
                continue;
            }
            let file = path.file_name().and_then(|file| file.to_str());
            plist::write_key(out, name, 1);
            out.push_str("    <string>");
            out.push_str(&plist::escape_text(file.expect("the path of a .glif")));
            out.push_str("</string>\n");
        }
        out.push_str("  </dict>\n");
    })
}

/// A UFO package ready to write: the top-level files and `contents.plist`
/// rendered, the .glif files as the glyphs to render.
struct Package<'a> {
    files: Vec<(PathBuf, Vec<u8>)>,
    glyphs: Vec<(PathBuf, &'a Glyph)>,
}

impl Package<'_> {
    /// Every file's path relative to the package.
    fn paths(&self) -> impl Iterator<Item = &Path> {
        self.files
            .iter()
            .map(|(p, _)| p.as_path())
            .chain(self.glyphs.iter().map(|(p, _)| p.as_path()))
    }

    /// Calls `f` on every file, in parallel, with a buffer for `f` to use
    /// that is kept from file to file. Each .glif is rendered just before
    /// `f` sees it, so the package's glyph files are never all in memory at
    /// once.
    fn for_each_file(
        &self,
        f: impl Fn(&mut Vec<u8>, &Path, &[u8]) -> Result<(), Error> + Sync,
    ) -> Result<(), Error> {
        let each = || {
            self.files
                .par_iter()
                .try_for_each_init(Vec::new, |scratch, (rel, content)| f(scratch, rel, content))?;
            self.glyphs.par_iter().try_for_each_init(
                || (Buf::default(), Vec::new()),
                |(glif, scratch), (rel, g)| {
                    glif.clear();
                    g.write_glif(glif);
                    f(scratch, rel, glif.as_slice())
                },
            )
        };
        // The work is nearly all in the file system, which does little of
        // it in parallel: more threads than this only get in each other's
        // way, and creating files gets slower.
        const IO_THREADS: usize = 4;
        if rayon::current_num_threads() <= IO_THREADS {
            return each();
        }
        rayon::ThreadPoolBuilder::new()
            .num_threads(IO_THREADS)
            .build()?
            .install(each)
    }
}

/// Whether the file at `path` already holds `content`. The length is
/// checked first, which is much cheaper than opening the file, so a changed
/// file is usually not read. The file is read into `scratch`.
fn same_content(path: &Path, content: &[u8], scratch: &mut Vec<u8>) -> bool {
    use std::io::Read;
    if !std::fs::metadata(path).is_ok_and(|meta| meta.len() == content.len() as u64) {
        return false;
    }
    let Ok(mut file) = std::fs::File::open(path) else {
        return false;
    };
    // one byte more than the content, to see that the file ends there
    let len = content.len() + 1;
    if scratch.len() < len {
        scratch.resize(len, 0);
    }
    let mut filled = 0;
    while filled < len {
        match file.read(&mut scratch[filled..len]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => return false,
        }
    }
    &scratch[..filled] == content
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The quick way to a file name gives what the general one does.
    #[test]
    fn ascii_glyph_file_names_match_the_general_case() {
        let names = [
            "a",
            "A",
            "AE",
            "uni4E00",
            ".notdef",
            ".",
            "..",
            "a.",
            ".a",
            "a..b",
            "con",
            "CON",
            "con.alt",
            "alt.con",
            "a.aux.b",
            "aux.",
            ".aux",
            "_con",
            "con_",
            "a:-z:",
            "clock$",
            "com1.lpt3",
            "nul.NUL.nul",
            "a b",
            "f_f_i",
            "A.B.C",
            "x*y",
            "x\\y",
            "[x]",
            "a|b",
            "",
            "com4",
            "com5",
            "lpt1x",
            "a.com2",
            "Aacute.sc",
            "x+y?z<w>v\"u/t:s",
        ];
        let long = [
            "x".repeat(125),
            "X".repeat(125),
            "x".repeat(126),
            "X.".repeat(62),
        ];
        for name in names.into_iter().chain(long.iter().map(String::as_str)) {
            let general = general_glyph_file_name(name, &mut HashSet::new());
            assert_eq!(
                glyph_file_name(name, &mut HashSet::new()),
                general,
                "{name:?}"
            );
            // and when the name is taken
            let (mut quick, mut slow) = (HashSet::new(), HashSet::new());
            glyph_file_name(name, &mut quick);
            general_glyph_file_name(name, &mut slow);
            assert_eq!(
                glyph_file_name(name, &mut quick),
                general_glyph_file_name(name, &mut slow),
                "{name:?} again"
            );
            assert_eq!(quick, slow, "{name:?}");
        }
    }

    #[test]
    fn point_stays_small() {
        assert_eq!(std::mem::size_of::<Point>(), 12);
    }

    /// File names from fontTools' `userNameToFileName(name, existing,
    /// suffix=".glif")`, each added to `existing` in turn.
    #[test]
    fn glyph_file_names_match_fonttools() {
        let cases: Vec<(String, String)> =
            serde_json::from_str(include_str!("../tests/data/filename_cases.json")).unwrap();
        let mut existing = HashSet::new();
        for (name, expected) in cases {
            assert_eq!(glyph_file_name(&name, &mut existing), expected, "{name:?}");
        }
    }
}
