//! Extract a UFO from a TrueType font as ufo-extractor's `extractufo`
//! (fontTools / ufoLib2) does, with some of its bugs fixed (see the README).
//!
//! [`extract`] reads the font into an in-memory [`Ufo`], which can then be
//! written as a new UFO package or used to update an existing one:
//!
//! ```no_run
//! use std::path::Path;
//!
//! # fn main() -> Result<(), ttf2ufo::Error> {
//! let data = std::fs::read("Font.ttf")?;
//! let ufo = ttf2ufo::extract(&data)?;
//! println!("{} glyphs", ufo.glyphs.len());
//!
//! // Write a new UFO; fails if the path exists.
//! ufo.save(Path::new("Font.ttf.ufo"))?;
//!
//! // Or update an existing UFO, rewriting only files that changed.
//! let (written, removed) = ufo.sync(Path::new("Font.ufo"))?;
//! # Ok(())
//! # }
//! ```
//!
//! [`Ufo::to_files`] returns every file of the package without touching the
//! disk.
//!
//! The other modules hold the extraction steps, named after the extractor
//! functions they port, and the formatting helpers that reproduce Python's
//! output exactly. Fonts that would need behavior this crate does not
//! implement, such as CFF outlines, make [`extract`] return an error instead
//! of producing different output, as do fonts extractufo itself fails on;
//! the README lists them.

#![warn(missing_docs)]

pub mod agl;
mod buf;
pub mod cmap;
pub mod codecs;
pub mod features;
mod fx;
pub mod glyphs;
pub mod info;
pub mod instructions;
pub mod layout;
pub mod names;
pub mod otl;
pub mod plist;
pub mod pyfmt;
mod syms;
pub mod ufo;

/// Error type used throughout the crate.
pub type Error = Box<dyn std::error::Error + Send + Sync>;

use read_fonts::FontRef;
use read_fonts::types::Tag;

use plist::Value;
use ufo::Ufo;

/// Print how long each stage took when TTF2UFO_TIMING is set.
pub(crate) struct Timer {
    start: std::time::Instant,
    enabled: bool,
}

impl Timer {
    pub(crate) fn new() -> Self {
        Timer {
            start: std::time::Instant::now(),
            enabled: std::env::var_os("TTF2UFO_TIMING").is_some(),
        }
    }

    pub(crate) fn lap(&self, what: &str) {
        if self.enabled {
            eprintln!("{:>8.3}s {what}", self.start.elapsed().as_secs_f64());
        }
    }

    /// [`Timer::lap`] for a stage that has just given `result`.
    pub(crate) fn after<T>(&self, what: &str, result: T) -> T {
        self.lap(what);
        result
    }
}

/// Extract a UFO from TrueType font data, as `extractufo` does.
pub fn extract(data: &[u8]) -> Result<Ufo, Error> {
    let timer = Timer::new();
    let font = FontRef::new(data)?;
    if font.table_data(Tag::new(b"glyf")).is_none() {
        return Err("only TrueType-flavored fonts (with a 'glyf' table) are supported".into());
    }
    // the `cmap` subtables, decoded once for the glyph names and the code points
    let cmap = cmap::Decoded::default();
    let names = names::glyph_order_with(&font, &cmap)?;
    timer.lap("glyph order");

    // extractOpenTypeInfo
    let (info, mut lib) = info::extract_info(&font)?;
    timer.lap("info");

    // GDEF glyph classes, which extractor leaves out
    if let Some(categories) = otl::glyph_categories(&font, &names)?
        && !categories.is_empty()
    {
        let dict = categories
            .into_iter()
            .map(|(glyph, category)| (glyph, category.into()))
            .collect();
        lib.insert("public.openTypeCategories".into(), Value::Dict(dict));
    }

    // extractOpenTypeGlyphs + extractUnicodeVariationSequences
    let char_map = cmap::char_map_with(&font, &cmap, names.len())?;
    timer.lap("cmap");
    // The glyphs, the kerning and the features don't depend on each other:
    // each is read on its own thread. An error is reported from the first
    // of them, as if they were read in this order.
    let (glyphs, (kerning, features)) = rayon::join(
        || {
            let glyphs = glyphs::extract_glyphs(&font, &names, &char_map.unicodes);
            timer.after("glyphs", glyphs)
        },
        || {
            rayon::join(
                // extractOpenTypeKerning
                || timer.after("kerning", layout::extract_kerning(&font, &names)),
                // extractOpenTypeFeatures
                || timer.after("features", features::extract_features(&font, &names)),
            )
        },
    );
    let mut glyphs = glyphs?;
    if let Some(sequences) = char_map.uvs_lib(&names)? {
        lib.insert("public.unicodeVariationSequences".into(), sequences);
    }

    // extractGlyphOrder
    if !names.is_empty() {
        lib.insert("public.glyphOrder".into(), names.names().to_vec().into());
    }

    let (kerning, groups) = kerning?;
    let features = features?;

    // extractInstructions (glyph programs are handled with the glyphs)
    lib.insert(
        "public.truetype.instructions".into(),
        Value::Dict(instructions::font_lib(&font)?),
    );

    // extractAnchors
    for (glyph, anchors) in layout::extract_anchors(&font, &names)? {
        let gid = names
            .gid(&glyph)
            .ok_or_else(|| format!("anchor for missing glyph {glyph}"))?;
        glyphs[gid as usize].anchors.extend(anchors);
    }

    // GDEF ligature carets, which extractor leaves out, as the UFO 3 spec
    // names them: caret_1, caret_2, ... anchors, whose x is the position. A
    // caret at a contour point (CaretValue format 2) takes the point's x;
    // a composite glyph has no points of its own, so such a caret is left
    // out.
    for (gid, carets) in layout::extract_carets(&font)? {
        let Some(glyph) = glyphs.get_mut(gid as usize) else {
            continue;
        };
        for (i, caret) in carets.into_iter().enumerate() {
            let x = match caret {
                layout::Caret::Coordinate(x) => Some(x as i64),
                layout::Caret::Point(index) => {
                    let mut points = glyph.contours.iter().flatten();
                    points.nth(index as usize).map(|p| p.x as i64)
                }
            };
            if let Some(x) = x {
                glyph.anchors.push(ufo::Anchor {
                    x,
                    y: 0,
                    name: format!("caret_{}", i + 1),
                });
            }
        }
    }

    timer.lap("instructions, anchors");
    Ok(Ufo {
        info,
        lib,
        groups,
        kerning,
        features,
        glyphs,
    })
}
