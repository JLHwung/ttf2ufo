//! Character mappings, as fontTools decodes the `cmap` table.

use std::cell::OnceCell;
use std::rc::Rc;

use indexmap::IndexMap;
use read_fonts::tables::cmap::{Cmap, Cmap14, CmapSubtable, PlatformId};
use read_fonts::{FontRef, TableProvider};

use crate::Error;
use crate::names::GlyphOrder;
use crate::plist::{Dict, Value};
use crate::pyfmt::int_set_order;

/// One decoded subtable: fontTools' `subtable.cmap` dict, code -> glyph id,
/// in dict (insertion) order. Mappings to glyph 0 are dropped, as
/// fontTools' `_make_map` does.
struct Subtable {
    platform: u16,
    encoding: u16,
    /// Shared by the encoding records that point to one subtable, as the
    /// Windows and Unicode platform records usually do.
    map: Rc<IndexMap<u32, u32>>,
    /// A format 14 subtable's variation sequences.
    uvs: Option<Vec<UvsRecord>>,
}

/// The decoded subtables of a font's `cmap` table, decoded when first asked
/// for: the glyph names can need them, and then the code points do again.
#[derive(Default)]
pub(crate) struct Decoded(OnceCell<Result<Vec<Subtable>, String>>);

impl Decoded {
    fn subtables(&self, cmap: &Cmap) -> Result<&[Subtable], Error> {
        let decoded = self
            .0
            .get_or_init(|| decode_subtables(cmap).map_err(|e| e.to_string()));
        match decoded {
            Ok(subtables) => Ok(subtables),
            Err(e) => Err(e.clone().into()),
        }
    }
}

/// The subtables with mappings from code points, each once: encoding
/// records that share a subtable add nothing to what is collected from them.
fn unicode_maps(subtables: &[Subtable]) -> Vec<&IndexMap<u32, u32>> {
    let mut maps: Vec<&Rc<IndexMap<u32, u32>>> = Vec::new();
    for t in subtables.iter().filter(|t| t.is_unicode()) {
        if !maps.iter().any(|seen| Rc::ptr_eq(seen, &t.map)) {
            maps.push(&t.map);
        }
    }
    maps.into_iter().map(|map| &**map).collect()
}

/// `CmapSubtable.isUnicode()`
fn is_unicode(platform: u16, encoding: u16) -> bool {
    platform == 0 || (platform == 3 && matches!(encoding, 0 | 1 | 10))
}

impl Subtable {
    fn is_unicode(&self) -> bool {
        is_unicode(self.platform, self.encoding)
    }
}

/// A format 14 subtable's records: variation selector -> base characters
/// with their glyph, `None` for the default UVS.
fn uvs_records(t: &Cmap14) -> Result<Vec<UvsRecord>, Error> {
    let data = t.offset_data();
    let mut uvs = Vec::new();
    for selector in t.var_selector() {
        let mut entries = Vec::new();
        if let Some(default) = selector.default_uvs(data) {
            for range in default?.ranges() {
                let first = range.start_unicode_value().to_u32();
                for uv in first..=first + range.additional_count() as u32 {
                    entries.push((uv, None));
                }
            }
        }
        if let Some(non_default) = selector.non_default_uvs(data) {
            for mapping in non_default?.uvs_mapping() {
                entries.push((
                    mapping.unicode_value().to_u32(),
                    Some(mapping.glyph_id() as u32),
                ));
            }
        }
        uvs.push((selector.var_selector().to_u32(), entries));
    }
    Ok(uvs)
}

fn insert(map: &mut IndexMap<u32, u32>, code: u32, gid: u32) {
    if gid != 0 {
        map.insert(code, gid);
    }
}

fn decode_subtables(cmap: &Cmap) -> Result<Vec<Subtable>, Error> {
    let mut out: Vec<Subtable> = Vec::new();
    // where each subtable decoded so far is in the table and in `out`
    let mut decoded: Vec<(u32, bool, usize)> = Vec::new();
    for (i, record) in cmap.encoding_records().iter().enumerate() {
        let platform = match record.platform_id() {
            PlatformId::Unicode => 0,
            PlatformId::Macintosh => 1,
            PlatformId::ISO => 2,
            PlatformId::Windows => 3,
            PlatformId::Custom => 4,
            _ => 0xFFFF,
        };
        let encoding = record.encoding_id();
        // fontTools decodes a subtable only when it's read, and only Unicode
        // subtables (and format 14) ever are: others can't fail extraction.
        let unicode = is_unicode(platform, encoding);
        // What a subtable decodes to depends on its data and on `unicode`.
        let offset = record.subtable_offset().to_u32();
        let same = decoded
            .iter()
            .find(|(o, u, _)| (*o, *u) == (offset, unicode));
        if let Some(&(_, _, same)) = same {
            let (map, uvs) = (out[same].map.clone(), out[same].uvs.clone());
            out.push(Subtable {
                platform,
                encoding,
                map,
                uvs,
            });
            continue;
        }
        decoded.push((offset, unicode, out.len()));
        let mut map = IndexMap::new();
        let mut uvs = None;
        let subtable = match cmap.subtable(i as u16) {
            Ok(t) => t,
            Err(_) if !unicode => {
                out.push(Subtable {
                    platform,
                    encoding,
                    map: Rc::new(map),
                    uvs,
                });
                continue;
            }
            Err(e) => return Err(e.into()),
        };
        match subtable {
            CmapSubtable::Format14(t) => uvs = Some(uvs_records(&t)?),
            _ if !unicode => {}
            CmapSubtable::Format0(t) => {
                for (code, gid) in t.glyph_id_array().iter().enumerate() {
                    insert(&mut map, code as u32, *gid as u32);
                }
            }
            CmapSubtable::Format4(t) => {
                // growing the map as it fills would rehash it many times
                map.reserve(MOST_CODES.min(t.glyph_id_array().len() + 4 * t.start_code().len()));
                let start = t.start_code();
                let end = t.end_code();
                let delta = t.id_delta();
                let range_offset = t.id_range_offsets();
                let glyph_ids = t.glyph_id_array();
                let seg_count = start.len();
                // fontTools skips the last segment ("don't do 0xffff!")
                for i in 0..seg_count.saturating_sub(1) {
                    let (s, e) = (start[i].get() as i64, end[i].get() as i64);
                    let d = delta[i].get() as i64;
                    let ro = range_offset[i].get() as i64;
                    let partial = ro / 2 - s + i as i64 - seg_count as i64;
                    for code in s..=e {
                        let gid = if ro == 0 {
                            (code + d) & 0xFFFF
                        } else {
                            // a negative index counts from the end, as in Python
                            let mut index = code + partial;
                            if index < 0 {
                                index += glyph_ids.len() as i64;
                            }
                            let g = usize::try_from(index)
                                .ok()
                                .and_then(|i| glyph_ids.get(i))
                                .ok_or("bad cmap format 4 index")?
                                .get() as i64;
                            if g != 0 { (g + d) & 0xFFFF } else { 0 }
                        };
                        insert(&mut map, code as u32, gid as u32);
                    }
                }
            }
            CmapSubtable::Format6(t) => {
                let first = t.first_code() as u32;
                for (i, gid) in t.glyph_id_array().iter().enumerate() {
                    insert(&mut map, first + i as u32, gid.get() as u32);
                }
            }
            CmapSubtable::Format12(t) => {
                let codes = t.groups().iter().map(|g| {
                    let codes = g.end_char_code().saturating_sub(g.start_char_code());
                    codes as usize + 1
                });
                map.reserve(MOST_CODES.min(codes.fold(0, usize::saturating_add)));
                for g in t.groups() {
                    for code in g.start_char_code()..=g.end_char_code() {
                        insert(
                            &mut map,
                            code,
                            g.start_glyph_id() + (code - g.start_char_code()),
                        );
                    }
                }
            }
            CmapSubtable::Format13(t) => {
                for g in t.groups() {
                    for code in g.start_char_code()..=g.end_char_code() {
                        insert(&mut map, code, g.glyph_id());
                    }
                }
            }
            CmapSubtable::Format2(t) => decode_format2(t.offset_data().as_bytes(), &mut map)?,
            other => {
                // fontTools has no decoder for formats 8 and 10 either, and
                // fails reading them (AttributeError: cmap)
                return Err(format!(
                    "cmap subtable format {} is not supported",
                    format_of(&other)
                )
                .into());
            }
        }
        out.push(Subtable {
            platform,
            encoding,
            map: Rc::new(map),
            uvs,
        });
    }
    Ok(out)
}

/// The most mappings that room is made for ahead in a subtable's map,
/// whatever the subtable says it has: one for every glyph a font can have.
const MOST_CODES: usize = 1 << 16;

/// fontTools' `cmap_format_2.decompile`: a high-byte mapping. Each first
/// byte selects a sub-header; sub-header 0 maps single bytes, the others map
/// the second byte of two-byte codes.
fn decode_format2(table: &[u8], map: &mut IndexMap<u32, u32>) -> Result<(), Error> {
    const BAD: &str = "bad cmap format 2 subtable";
    let u16_at = |data: &[u8], at: usize| -> Result<u16, Error> {
        Ok(u16::from_be_bytes(
            data.get(at..at + 2).ok_or(BAD)?.try_into()?,
        ))
    };
    let length = (u16_at(table, 2)? as usize).min(table.len());
    let data = &table[..length];
    let keys: Vec<usize> = (0..256)
        .map(|i| Ok(u16_at(data, 6 + 2 * i)? as usize / 8))
        .collect::<Result<_, Error>>()?;
    // (firstCode, idDelta, glyphIndexArray) per sub-header
    const SUBHEADERS: usize = 6 + 512;
    let max = keys.iter().copied().max().unwrap_or(0);
    let mut subheaders = Vec::with_capacity(max + 1);
    for i in 0..=max {
        let pos = SUBHEADERS + 8 * i;
        let first = u16_at(data, pos)? as usize;
        let count = u16_at(data, pos + 2)? as usize;
        let delta = u16_at(data, pos + 4)? as i16 as i64;
        let range_offset = u16_at(data, pos + 6)? as usize;
        let start = pos + 8 + range_offset - 2;
        let glyphs: Vec<u16> = data
            .get(start..)
            .unwrap_or_default()
            .as_chunks::<2>()
            .0
            .iter()
            .take(count)
            .map(|c| u16::from_be_bytes(*c))
            .collect();
        subheaders.push((first, count, delta, glyphs));
    }
    let glyph = |glyphs: &[u16], index: usize, delta: i64| -> Result<u32, Error> {
        let gi = *glyphs.get(index).ok_or(BAD)? as i64;
        Ok(if gi == 0 {
            0
        } else {
            (gi + delta).rem_euclid(0x10000) as u32
        })
    };
    for (first_byte, &key) in keys.iter().enumerate() {
        let (first, count, delta, glyphs) = &subheaders[key];
        if key == 0 {
            if first_byte < *first || first_byte >= first + count {
                continue;
            }
            let gid = glyph(glyphs, first_byte - first, *delta)?;
            insert(map, first_byte as u32, gid);
        } else {
            for offset in 0..*count {
                let gid = glyph(glyphs, offset, *delta)?;
                insert(map, (first_byte * 256 + first + offset) as u32, gid);
            }
        }
    }
    Ok(())
}

fn format_of(t: &CmapSubtable) -> u16 {
    match t {
        CmapSubtable::Format0(_) => 0,
        CmapSubtable::Format2(_) => 2,
        CmapSubtable::Format4(_) => 4,
        CmapSubtable::Format6(_) => 6,
        CmapSubtable::Format8(_) => 8,
        CmapSubtable::Format10(_) => 10,
        CmapSubtable::Format12(_) => 12,
        CmapSubtable::Format13(_) => 13,
        CmapSubtable::Format14(_) => 14,
        CmapSubtable::Format15(_) => 15,
    }
}

/// The font's `cmap` table, or `None` without one.
fn optional_cmap<'a>(font: &FontRef<'a>) -> Result<Option<Cmap<'a>>, Error> {
    match font.cmap() {
        Ok(cmap) => Ok(Some(cmap)),
        Err(read_fonts::ReadError::TableIsMissing(_)) => Ok(None),
        Err(e) => Err(e.into()),
    }
}

/// `cmap.buildReversedMin()`, by glyph id: the lowest code point mapped to
/// each glyph by a Unicode subtable. Empty without a `cmap` table.
pub fn reversed_min(font: &FontRef) -> Result<std::collections::HashMap<u32, u32>, Error> {
    let mut result = std::collections::HashMap::new();
    let Some(cmap) = optional_cmap(font)? else {
        return Ok(result);
    };
    for map in unicode_maps(Decoded::default().subtables(&cmap)?) {
        for (&code, &gid) in map {
            result
                .entry(gid)
                .and_modify(|c: &mut u32| *c = (*c).min(code))
                .or_insert(code);
        }
    }
    Ok(result)
}

/// [`reversed_min`] for the glyphs of the font, as a list by glyph ID with
/// `None` for the glyphs that no code point maps to.
pub(crate) fn reversed_min_by_gid(
    font: &FontRef,
    decoded: &Decoded,
    num_glyphs: usize,
) -> Result<Vec<Option<u32>>, Error> {
    let mut result = vec![None; num_glyphs];
    let Some(cmap) = optional_cmap(font)? else {
        return Ok(result);
    };
    for map in unicode_maps(decoded.subtables(&cmap)?) {
        for (&code, &gid) in map {
            if let Some(lowest) = result.get_mut(gid as usize) {
                *lowest = Some(lowest.map_or(code, |c: u32| c.min(code)));
            }
        }
    }
    Ok(result)
}

/// A variation selector's entries: (base char, Some(glyph id) | None for default UVS).
pub type UvsRecord = (u32, Vec<(u32, Option<u32>)>);

/// Character mapping data extractor needs.
pub struct CharMap {
    /// Per glyph id: its code points in `list(cmap.buildReversed()[name])` order.
    pub unicodes: Vec<Vec<u32>>,
    /// `cmap.getBestCmap()`, code -> glyph id.
    pub best: Option<IndexMap<u32, u32>>,
    /// Format 14 subtables: variation selector -> [(base char, Some(glyph) | None for default)].
    pub uvs: Vec<UvsRecord>,
}

impl CharMap {
    /// The `public.unicodeVariationSequences` lib entry: variation selector
    /// -> base character -> glyph name, or `None` without format 14 data.
    pub fn uvs_lib(&self, names: &GlyphOrder) -> Result<Option<Value>, Error> {
        if self.uvs.is_empty() {
            return Ok(None);
        }
        let mut sequences = Dict::new();
        for (selector, entries) in &self.uvs {
            let mut map = Dict::new();
            for (base, glyph) in entries {
                let gid = match glyph {
                    Some(gid) => *gid,
                    None => *self
                        .best
                        .as_ref()
                        .and_then(|best| best.get(base))
                        .ok_or_else(|| format!("default UVS U+{base:04X} has no cmap entry"))?,
                };
                map.insert(format!("{base:04X}"), names.name(gid).into());
            }
            sequences.insert(format!("{selector:04X}"), Value::Dict(map));
        }
        Ok(Some(Value::Dict(sequences)))
    }
}

/// Read the `cmap` table. A font without one has no code points and no
/// variation sequences.
pub fn char_map(font: &FontRef, num_glyphs: usize) -> Result<CharMap, Error> {
    char_map_with(font, &Decoded::default(), num_glyphs)
}

/// [`char_map`], with the subtables that may have been decoded already.
pub(crate) fn char_map_with(
    font: &FontRef,
    decoded: &Decoded,
    num_glyphs: usize,
) -> Result<CharMap, Error> {
    // extractor calls `source.get("cmap").buildReversed()` unconditionally
    let cmap = font.cmap().map_err(|e| match e {
        read_fonts::ReadError::TableIsMissing(_) => {
            "fonts without a 'cmap' table are not supported".into()
        }
        e => Error::from(e),
    })?;
    let subtables = decoded.subtables(&cmap)?;

    // buildReversed: name -> set of code points, over all Unicode subtables.
    // The code points of all glyphs go into one list, glyph after glyph:
    // `starts` has where each glyph's are.
    let maps = unicode_maps(subtables);
    let mut starts = vec![0u32; num_glyphs + 1];
    for &gid in maps.iter().flat_map(|map| map.values()) {
        if (gid as usize) < num_glyphs {
            starts[gid as usize + 1] += 1;
        }
    }
    for gid in 0..num_glyphs {
        starts[gid + 1] += starts[gid];
    }
    let mut codes = vec![0u32; starts[num_glyphs] as usize];
    let mut next = starts.clone();
    for (&code, &gid) in maps.iter().flat_map(|map| map.iter()) {
        if (gid as usize) < num_glyphs {
            codes[next[gid as usize] as usize] = code;
            next[gid as usize] += 1;
        }
    }
    let unicodes = (0..num_glyphs)
        .map(|gid| {
            let codes = &codes[starts[gid] as usize..starts[gid + 1] as usize];
            match codes {
                [] => Vec::new(),
                // one code point, in however many subtables: a set of one
                [first, rest @ ..] if rest.iter().all(|code| code == first) => vec![*first],
                _ => int_set_order(codes.iter().map(|&code| code as u64))
                    .into_iter()
                    .map(|code| code as u32)
                    .collect(),
            }
        })
        .collect();

    // getBestCmap preference order
    const PREFS: [(u16, u16); 8] = [
        (3, 10),
        (0, 6),
        (0, 4),
        (3, 1),
        (0, 3),
        (0, 2),
        (0, 1),
        (0, 0),
    ];
    let best = PREFS.iter().find_map(|&(p, e)| {
        subtables
            .iter()
            .find(|t| t.platform == p && t.encoding == e)
            .map(|t| (*t.map).clone())
    });

    // extractor assigns the lib key once per format 14 subtable: the last
    // one wins
    let uvs = subtables
        .iter()
        .filter_map(|t| t.uvs.as_ref())
        .next_back()
        .cloned()
        .unwrap_or_default();
    Ok(CharMap {
        unicodes,
        best,
        uvs,
    })
}
