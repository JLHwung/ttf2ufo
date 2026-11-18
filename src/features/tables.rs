//! The unparser's views of coverage tables, of class definitions
//! (`_invertClassDef`) and of the GDEF data it looks at, with glyphs as
//! [`G`] numbers. The glyph IDs of a coverage table are read by
//! [`crate::otl`], which the kerning extraction shares.

use std::cell::OnceCell;
use std::rc::Rc;

use indexmap::IndexMap;

use read_fonts::tables::base::MinMax;
use read_fonts::tables::gdef::{CaretValue, Gdef};
use read_fonts::tables::layout::{ClassDef, CoverageTable, FeatureParams as ReadParams};
use read_fonts::types::Tag;
use read_fonts::{FontRef, ReadError, TableProvider};

use super::model::{BaseAxis, FeatureParams, G, LigCaret, Syms};
use crate::Error;
use crate::fx::{FxHashMap, FxIndexMap};
use crate::info::fea_names;
use crate::otl::{coverage_gids, glyph_category, glyph_class_def, tag_str};

/// `Coverage.glyphs` as fontTools' `Coverage.postRead` builds it.
pub(crate) fn coverage_glyphs(syms: &mut Syms, cov: &CoverageTable) -> Result<Vec<G>, Error> {
    Ok(syms.glyphs(coverage_gids(cov)?))
}

/// `ClassDef.classDefs`: glyph -> class, in the order fontTools' dict has.
pub(crate) type ClassDefs = FxIndexMap<G, u16>;

/// `ClassDef.classDefs` as fontTools' `ClassDef.postRead` builds it (class 0
/// entries are omitted).
pub(crate) fn class_defs(syms: &mut Syms, cd: &ClassDef) -> Result<ClassDefs, Error> {
    let mut defs = ClassDefs::default();
    match cd {
        ClassDef::Format1(t) => {
            let start = t.start_glyph_id().to_u32();
            for (i, cls) in t.class_value_array().iter().enumerate() {
                let cls = cls.get();
                if cls != 0 {
                    defs.insert(syms.glyph(start + i as u32), cls);
                }
            }
        }
        ClassDef::Format2(t) => {
            for rec in t.class_range_records() {
                let cls = rec.class();
                if cls == 0 {
                    continue;
                }
                let start = rec.start_glyph_id().to_u32();
                let end = rec.end_glyph_id().to_u32();
                for gid in start..end + 1 {
                    defs.insert(syms.glyph(gid), cls);
                }
            }
        }
        other => {
            return Err(format!("unsupported ClassDef format {}", other.class_format()).into());
        }
    }
    Ok(defs)
}

/// fontFeatures' `GDEFUnparser`: the glyphs of GDEF's GlyphClassDef with
/// their categories, in `classDefs` order (see
/// [`crate::otl::glyph_categories`]). Empty when the font has no
/// GlyphClassDef.
pub(crate) fn glyph_categories(
    font: &FontRef,
    syms: &mut Syms,
) -> Result<Vec<(G, &'static str)>, Error> {
    let Some(cd) = glyph_class_def(font)? else {
        return Ok(Vec::new());
    };
    Ok(class_defs(syms, &cd)?
        .into_iter()
        .filter_map(|(glyph, cls)| Some((glyph, glyph_category(cls)?)))
        .collect())
}

/// `GTableUnparser._invertClassDef`: class -> glyphs, in first-seen order,
/// plus class 0 holding every other glyph of the font.
///
/// In Python class 0 is a `set` of glyph names, whose iteration order depends
/// on PYTHONHASHSEED; here it is in glyph order. Positioning rules sort their
/// classes before output, so this only shows through in contextual format 2
/// rules whose class 0 has 2 to 5 glyphs (larger classes are sorted into
/// named classes).
pub struct Classes {
    defs: ClassDefs,
    by_class: FxHashMap<u16, Rc<[G]>>,
    /// Most of the font, and often not used by any rule: made when asked for.
    class0: OnceCell<Rc<[G]>>,
}

impl Classes {
    pub fn new(defs: ClassDefs) -> Self {
        let mut by_class: FxHashMap<u16, Vec<G>> = FxHashMap::default();
        for (&glyph, &cls) in &defs {
            by_class.entry(cls).or_default().push(glyph);
        }
        Classes {
            defs,
            by_class: by_class
                .into_iter()
                .map(|(cls, glyphs)| (cls, glyphs.into()))
                .collect(),
            class0: OnceCell::new(),
        }
    }

    /// Whether the class has an entry; class 0 always has.
    pub fn has(&self, cls: u16) -> bool {
        cls == 0 || self.by_class.contains_key(&cls)
    }

    /// The glyphs of a class.
    pub fn get(&self, syms: &Syms, cls: u16) -> Option<&Rc<[G]>> {
        if cls != 0 {
            return self.by_class.get(&cls);
        }
        Some(self.class0.get_or_init(|| {
            let n = syms.glyph_count();
            let mut defined = vec![false; n as usize];
            for &glyph in self.defs.keys() {
                if let Some(d) = defined.get_mut(glyph as usize) {
                    *d = true;
                }
            }
            (0..n)
                .map(|gid| syms.in_order(gid))
                .filter(|&glyph| !defined[glyph as usize])
                .collect()
        }))
    }
}

/// GDEF's ligature carets, in LigCaretList order. A ligature without
/// carets, or whose carets mix positions (formats 1 and 3) and contour
/// points (format 2), which FEA can't write, is left out.
pub(crate) fn lig_carets(font: &FontRef, syms: &mut Syms) -> Result<Vec<(G, LigCaret)>, Error> {
    let Ok(gdef) = font.gdef() else {
        return Ok(Vec::new());
    };
    let Some(list) = gdef.lig_caret_list() else {
        return Ok(Vec::new());
    };
    let list = list?;
    let glyphs = coverage_glyphs(syms, &list.coverage()?)?;
    let mut out = Vec::new();
    for (glyph, lig) in glyphs.into_iter().zip(list.lig_glyphs().iter()) {
        let (mut pos, mut index) = (Vec::new(), Vec::new());
        for caret in lig?.caret_values().iter() {
            match caret? {
                CaretValue::Format1(c) => pos.push(c.coordinate()),
                CaretValue::Format2(c) => index.push(c.caret_value_point_index()),
                CaretValue::Format3(c) => pos.push(c.coordinate()),
            }
        }
        match (pos.is_empty(), index.is_empty()) {
            (false, true) => out.push((glyph, LigCaret::ByPos(pos))),
            (true, false) => out.push((glyph, LigCaret::ByIndex(index))),
            _ => {}
        }
    }
    Ok(out)
}

/// The FeatureParams of GSUB's, then GPOS's, feature records, by tag: for
/// each tag, those of its first record that has any. Only the tags fontTools
/// knows parameters for are read (`size`, `ss01`-`ss20`, `cv01`-`cv99`), and
/// a stylistic set whose UINameID is 0 is left out.
pub(crate) fn feature_params(font: &FontRef) -> Result<IndexMap<String, FeatureParams>, Error> {
    let mut lists = Vec::new();
    if font.table_data(Tag::new(b"GSUB")).is_some() {
        let gsub = font.gsub()?;
        if !gsub.feature_list_offset().is_null() {
            lists.push(gsub.feature_list()?);
        }
    }
    if font.table_data(Tag::new(b"GPOS")).is_some() {
        let gpos = font.gpos()?;
        if !gpos.feature_list_offset().is_null() {
            lists.push(gpos.feature_list()?);
        }
    }
    let mut out = IndexMap::new();
    for list in lists {
        for record in list.feature_records() {
            let tag = record.feature_tag();
            let raw = tag.to_be_bytes();
            let number = std::str::from_utf8(&raw[2..])
                .ok()
                .filter(|n| n.bytes().all(|b| b.is_ascii_digit()))
                .and_then(|n| n.parse::<u16>().ok());
            let known = match (&raw[..2], number) {
                (b"ss", Some(1..=20)) | (b"cv", Some(1..=99)) => true,
                _ => &raw == b"size",
            };
            let tag = tag_str(tag);
            if !known || out.contains_key(&tag) {
                continue;
            }
            let Some(params) = record.feature(list.offset_data())?.feature_params() else {
                continue;
            };
            let params = match params? {
                ReadParams::StylisticSet(p) => {
                    let id = p.ui_name_id().to_u16();
                    if id == 0 {
                        continue;
                    }
                    FeatureParams::StylisticSet(fea_names(font, id)?)
                }
                ReadParams::CharacterVariant(p) => {
                    let mut blocks = Vec::new();
                    for (block, id) in [
                        ("FeatUILabelNameID", p.feat_ui_label_name_id()),
                        ("FeatUITooltipTextNameID", p.feat_ui_tooltip_text_name_id()),
                        ("SampleTextNameID", p.sample_text_name_id()),
                    ] {
                        if id.to_u16() != 0 {
                            blocks.push((block, fea_names(font, id.to_u16())?));
                        }
                    }
                    let first = p.first_param_ui_label_name_id().to_u16();
                    for i in 0..p.num_named_parameters() {
                        let id = first.wrapping_add(i);
                        blocks.push(("ParamUILabelNameID", fea_names(font, id)?));
                    }
                    let characters = p.character().iter().map(|c| c.get().to_u32()).collect();
                    FeatureParams::CharacterVariant { blocks, characters }
                }
                ReadParams::Size(p) => {
                    let id = p.name_entry();
                    FeatureParams::Size {
                        design_size: p.design_size(),
                        subfamily_id: p.identifier(),
                        range_start: p.range_start(),
                        range_end: p.range_end(),
                        menu_names: if id == 0 {
                            Vec::new()
                        } else {
                            fea_names(font, id)?
                        },
                    }
                }
            };
            out.insert(tag, params);
        }
    }
    Ok(out)
}

/// The BASE table's axes as FEA can write them: a script needs BaseValues
/// with a coordinate per baseline tag, and a MinMax both coordinates; other
/// scripts and MinMax records are left out, as are an axis's FeatMinMax
/// records and what BaseCoord formats 2 and 3 add to the coordinate. An
/// axis without baseline tags or scripts is left out.
pub(crate) fn base_axes(font: &FontRef) -> Result<Vec<BaseAxis>, Error> {
    if font.table_data(Tag::new(b"BASE")).is_none() {
        return Ok(Vec::new());
    }
    let base = font.base()?;
    let tag = |t: Tag| tag_str(t).trim_end().to_string();
    let mut out = Vec::new();
    for (vertical, axis) in [(false, base.horiz_axis()), (true, base.vert_axis())] {
        let Some(axis) = axis else { continue };
        let axis = axis?;
        let Some(tags) = axis.base_tag_list() else {
            continue;
        };
        if axis.base_script_list_offset().is_null() {
            continue;
        }
        let tags: Vec<String> = tags?.baseline_tags().iter().map(|t| tag(t.get())).collect();
        let list = axis.base_script_list()?;
        let mut scripts = Vec::new();
        let mut minmax = Vec::new();
        for record in list.base_script_records() {
            if record.base_script_offset().is_null() {
                continue;
            }
            let script = record.base_script(list.offset_data())?;
            let Some(values) = script.base_values() else {
                continue;
            };
            let values = values?;
            let offsets = values.base_coord_offsets();
            let default = values.default_baseline_index() as usize;
            if default >= tags.len()
                || offsets.len() != tags.len()
                || offsets.iter().any(|o| o.get().is_null())
            {
                continue;
            }
            let coords = values
                .base_coords()
                .iter()
                .map(|c| c.map(|c| c.coordinate()))
                .collect::<Result<Vec<i16>, _>>()?;
            let name = tag(record.base_script_tag());
            scripts.push((name.clone(), tags[default].clone(), coords));
            let mut add =
                |language: String, mm: Option<Result<MinMax, ReadError>>| -> Result<(), Error> {
                    let Some(mm) = mm else { return Ok(()) };
                    let mm = mm?;
                    if let (Some(min), Some(max)) = (mm.min_coord(), mm.max_coord()) {
                        minmax.push((name.clone(), language, min?.coordinate(), max?.coordinate()));
                    }
                    Ok(())
                };
            add("dflt".into(), script.default_min_max())?;
            for lang in script.base_lang_sys_records() {
                let mm =
                    (!lang.min_max_offset().is_null()).then(|| lang.min_max(script.offset_data()));
                add(tag(lang.base_lang_sys_tag()), mm)?;
            }
        }
        if !tags.is_empty() && !scripts.is_empty() {
            out.push(BaseAxis {
                vertical,
                tags,
                scripts,
                minmax,
            });
        }
    }
    Ok(out)
}

/// The parts of GDEF that the unparser reads. Each is `Err` when reading it
/// would fail in Python (missing table or subtable).
pub struct GdefInfo {
    pub mark_attach: Result<ClassDefs, String>,
    pub mark_glyph_sets: Result<Vec<Rc<[G]>>, String>,
}

impl GdefInfo {
    pub fn load(font: &FontRef, syms: &mut Syms) -> Self {
        let gdef: Option<Gdef> = font.gdef().ok();
        let Some(gdef) = gdef else {
            let missing = "the font has no GDEF table".to_string();
            return GdefInfo {
                mark_attach: Err(missing.clone()),
                mark_glyph_sets: Err(missing),
            };
        };
        let mark_attach = match gdef.original_mark_attach_class_def() {
            None => Err("GDEF has no MarkAttachClassDef".to_string()),
            Some(cd) => cd
                .map_err(|e| e.to_string())
                .and_then(|cd| class_defs(syms, &cd).map_err(|e| e.to_string())),
        };
        let mark_glyph_sets = match gdef.original_mark_glyph_sets_def() {
            None => Err("GDEF has no MarkGlyphSetsDef".to_string()),
            Some(sets) => sets.map_err(|e| e.to_string()).and_then(|sets| {
                sets.coverages()
                    .iter()
                    .map(|c| {
                        c.map_err(Error::from)
                            .and_then(|c| coverage_glyphs(syms, &c))
                            .map(Rc::from)
                            .map_err(|e| e.to_string())
                    })
                    .collect()
            }),
        };
        GdefInfo {
            mark_attach,
            mark_glyph_sets,
        }
    }
}
