//! features.fea: a port of fontFeatures' `unparse(font).asFea()`, which is what
//! ufo-extractor uses to decompile GSUB/GPOS into feature code.
//!
//! - `unparse`: `fontFeatures.ttLib` (binary lookups to routines and rules)
//! - `fea`: `FontFeatures.asFeaAST()` and the feaLib AST serialisation
//! - `model`: the fontFeatures objects both work on
//! - `tables`: inverted class definitions and the GDEF data the unparser reads

mod fea;
mod model;
pub(crate) mod tables;
mod unparse;

use read_fonts::types::Tag;
use read_fonts::{FontRef, TableProvider};

use crate::Error;
use crate::names::GlyphOrder;
use model::FontFeatures;
use tables::GdefInfo;
use unparse::Unparser;

/// Decompile the font's GSUB and GPOS tables into feature code as
/// `fontFeatures.ttLib.unparse(font, do_gdef=True).asFea()` does, but in a
/// stable order and without its crash on a one-glyph class 0
/// (simoncozens/fontFeatures#75). extractor doesn't pass `do_gdef`, so its
/// GDEF block has empty glyph classes.
pub fn extract_features(font: &FontRef, names: &GlyphOrder) -> Result<String, Error> {
    let has_gsub = font.table_data(Tag::new(b"GSUB")).is_some();
    let has_gpos = font.table_data(Tag::new(b"GPOS")).is_some();
    let mut ff = FontFeatures::new(names);
    let gdef = GdefInfo::load(font, &mut ff.syms);
    // fontTools parses `Debg` lazily; a parse error only matters when read.
    let debg = font
        .table_data(Tag::new(b"Debg"))
        .map(|d| serde_json::from_slice(d.as_bytes()).map_err(|e| e.to_string()));
    if has_gsub {
        let gsub = font.gsub()?;
        Unparser::new(&mut ff, &gdef, "GSUB", debg.as_ref()).unparse_gsub(&gsub)?;
    }
    if has_gpos {
        let gpos = font.gpos()?;
        Unparser::new(&mut ff, &gdef, "GPOS", debg.as_ref()).unparse_gpos(&gpos)?;
    }
    // GDEFUnparser
    ff.glyphclasses = tables::glyph_categories(font, &mut ff.syms)?;
    ff.lig_carets = tables::lig_carets(font, &mut ff.syms)?;
    ff.feature_params = tables::feature_params(font)?;
    ff.base_axes = tables::base_axes(font)?;
    if let Ok(os2) = font.os2()
        && let (Some(lower), Some(upper)) = (
            os2.us_lower_optical_point_size(),
            os2.us_upper_optical_point_size(),
        )
    {
        ff.optical_size = Some((lower, upper));
    }
    fea::as_fea(&mut ff)
}
