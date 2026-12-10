//! GPOS-derived data: kerning and groups (extractor's
//! _extractOpenTypeKerningFromGPOS / _extractOpenTypeKerningFromKern) and mark
//! anchors (extractAnchors).

use std::collections::{HashMap, HashSet};

use indexmap::IndexMap;
use read_fonts::tables::gpos::{
    AnchorTable, CursivePos, Gpos, MarkBasePos, MarkLigPos, MarkLigPosFormat1, MarkMarkPos,
    PairPos, PositionLookup, PositionSubtables,
};
use read_fonts::types::Tag;
use read_fonts::{FontRef, TableProvider};

use crate::Error;
use crate::features::tables::{ClassDefs, class_defs};
use crate::fx::{FxHashMap, FxHashSet, FxIndexMap};
use crate::names::GlyphOrder;
use crate::otl::{MarkAttachment, coverage_gids, coverage_glyphs, tag_str};
use crate::plist::{Dict, Value};
use crate::pyfmt::{py_set_order, tuple_hash};
use crate::syms::{G, Syms};
use crate::ufo::Anchor;

/// (lookup index, subtable index, class index)
type ClassId = (usize, usize, usize);

/// The glyphs of a kerning class: a Python set of glyph names, which
/// extractor sorts where it uses it. Here it is sorted by name, each glyph
/// once.
type Members = Vec<G>;

/// One side of a kerning pair. Glyph names and classes are numbers, so that
/// the pairs, which extractor rewrites three times over, are small and
/// cheap to hash.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Side {
    Glyph(G),
    /// A class, as its index in [`Kerning::ids`].
    Class(u32),
    /// A group name.
    Name(G),
}

type Pairs = FxIndexMap<(Side, Side), i64>;

/// The classes of one side of a subtable or more, by index in
/// [`Kerning::ids`].
type Classes = FxIndexMap<u32, Members>;

/// What the kerning extraction keeps while it runs.
struct Kerning<'a> {
    syms: Syms<'a>,
    /// Every class seen.
    ids: Vec<ClassId>,
}

/// `_makeScriptOrder`: script tags, sorted. A null ScriptList, which extractor
/// fails on, has none.
fn script_order(gpos: &Gpos) -> Result<Vec<String>, Error> {
    if gpos.script_list_offset().is_null() {
        return Ok(Vec::new());
    }
    let mut scripts: Vec<String> = gpos
        .script_list()?
        .script_records()
        .iter()
        .map(|r| tag_str(r.script_tag()))
        .collect();
    scripts.sort();
    Ok(scripts)
}

/// `_gatherLookupIndexes`: script -> lookup indexes of the given features. A
/// null ScriptList or FeatureList, which extractor fails on, has none.
fn gather_lookup_indexes(gpos: &Gpos, tags: &[&str]) -> Result<HashMap<String, Vec<usize>>, Error> {
    if gpos.script_list_offset().is_null() || gpos.feature_list_offset().is_null() {
        let scripts = script_order(gpos)?;
        return Ok(scripts.into_iter().map(|s| (s, Vec::new())).collect());
    }
    let feature_list = gpos.feature_list()?;
    let records = feature_list.feature_records();
    let desired: Vec<usize> = records
        .iter()
        .enumerate()
        .filter(|(_, r)| tags.contains(&tag_str(r.feature_tag()).as_str()))
        .map(|(i, _)| i)
        .collect();
    let script_list = gpos.script_list()?;
    let mut result = HashMap::new();
    for record in script_list.script_records() {
        let script = record.script(script_list.offset_data())?;
        // the default LangSys, then each LangSys, in order
        let mut lang_systems = Vec::new();
        if let Some(default) = script.default_lang_sys() {
            lang_systems.push(default?);
        }
        for lang in script.lang_sys_records() {
            lang_systems.push(lang.lang_sys(script.offset_data())?);
        }
        let features = lang_systems.iter().flat_map(|ls| {
            ls.feature_indices()
                .iter()
                .map(|i| i.get() as usize)
                .filter(|i| desired.contains(i))
        });
        let mut lookups = Vec::new();
        for f in features {
            let feature = records[f].feature(feature_list.offset_data())?;
            for l in feature.lookup_list_indices() {
                let l = l.get() as usize;
                if !lookups.contains(&l) {
                    lookups.push(l);
                }
            }
        }
        result.insert(tag_str(record.script_tag()), lookups);
    }
    Ok(result)
}

/// The lookups of the given features, script by script in `_makeScriptOrder`
/// order, each lookup only the first time it is seen.
fn lookups_by_script(gpos: &Gpos, tags: &[&str]) -> Result<Vec<Vec<usize>>, Error> {
    let lookup_indexes = gather_lookup_indexes(gpos, tags)?;
    let mut seen = HashSet::new();
    Ok(script_order(gpos)?
        .iter()
        .map(|script| {
            lookup_indexes
                .get(script)
                .into_iter()
                .flatten()
                .copied()
                .filter(|&index| seen.insert(index))
                .collect()
        })
        .collect())
}

/// `gpos.LookupList.Lookup[index]`. extractor only reaches the LookupList
/// through a referenced lookup, so a null LookupList is fine as long as no
/// wanted feature uses one.
fn gpos_lookup<'a>(gpos: &Gpos<'a>, index: usize) -> Result<PositionLookup<'a>, Error> {
    Ok(gpos.lookup_list()?.lookups().get(index)?)
}

/// `_extractFeatureClasses`: the classes of a class definition, in the order
/// fontTools' dict has them, then class 0, and the index of each class
/// number.
fn feature_classes(
    st: &mut Kerning,
    lookup: usize,
    subtable: usize,
    defs: &ClassDefs,
    coverage: Option<&[G]>,
) -> (Classes, FxHashMap<usize, u32>) {
    let mut class_dict: FxIndexMap<u16, Members> = FxIndexMap::default();
    for (glyph, cls) in defs {
        class_dict.entry(*cls).or_default().push(*glyph);
    }
    // a class definition has no class 0: it is the rest of the coverage
    let class0 = coverage
        .unwrap_or_default()
        .iter()
        .copied()
        .filter(|g| !defs.contains_key(g))
        .collect();
    class_dict.insert(0, class0);
    let mut classes = Classes::default();
    let mut index = FxHashMap::default();
    for (cls, mut members) in class_dict {
        st.syms.sort(&mut members);
        members.dedup();
        let id = st.ids.len() as u32;
        st.ids.push((lookup, subtable, cls as usize));
        index.insert(cls as usize, id);
        classes.insert(id, members);
    }
    (classes, index)
}

fn x_advance(record: &read_fonts::tables::gpos::ValueRecord) -> Option<i64> {
    record.x_advance().map(|v| v as i64)
}

/// `_gatherKerningForLookup`
fn kerning_for_lookup(
    st: &mut Kerning,
    gpos: &Gpos,
    index: usize,
) -> Result<Option<(Pairs, Classes, Classes)>, Error> {
    let lookup = gpos_lookup(gpos, index)?;
    if !matches!(lookup.lookup_type(), 2 | 9) {
        return Ok(None);
    }
    let mut kerning = Pairs::default();
    let mut left = Classes::default();
    let mut right = Classes::default();
    let PositionSubtables::Pair(subtables) = lookup.subtables()? else {
        return Ok(Some((kerning, left, right)));
    };
    for (si, subtable) in subtables.iter().enumerate() {
        match subtable? {
            PairPos::Format1(t) => {
                let coverage = st.syms.glyphs(coverage_gids(&t.coverage()?)?);
                let use_first = !t.value_format1().is_empty();
                if t.pair_sets().len() < coverage.len() {
                    // `pairSets[index]` for every coverage glyph: IndexError
                    return Err("PairPos format 1 has fewer PairSets than coverage glyphs".into());
                }
                for (i, pair_set) in t.pair_sets().iter().enumerate() {
                    let Some(&left_glyph) = coverage.get(i) else {
                        break;
                    };
                    let pair_set = pair_set?;
                    kerning.reserve(pair_set.pair_value_count() as usize);
                    for record in pair_set.pair_value_records().iter() {
                        let record = record?;
                        let value = if use_first {
                            record.value_record1()
                        } else {
                            record.value_record2()
                        };
                        if let Some(v) = x_advance(value) {
                            let right_glyph = st.syms.glyph(record.second_glyph().to_u32());
                            kerning.insert((Side::Glyph(left_glyph), Side::Glyph(right_glyph)), v);
                        }
                    }
                }
            }
            PairPos::Format2(t) => {
                let coverage = st.syms.glyphs(coverage_gids(&t.coverage()?)?);
                let defs = class_defs(&mut st.syms, &t.class_def1()?)?;
                let (l, mut left_index) = feature_classes(st, index, si, &defs, Some(&coverage));
                let defs = class_defs(&mut st.syms, &t.class_def2()?)?;
                let (r, mut right_index) = feature_classes(st, index, si, &defs, None);
                // a class without glyphs is in no class definition
                let mut class = |index_of: &mut FxHashMap<usize, u32>, cls: usize| {
                    *index_of.entry(cls).or_insert_with(|| {
                        st.ids.push((index, si, cls));
                        st.ids.len() as u32 - 1
                    })
                };
                let use_first = !t.value_format1().is_empty();
                for (c1, class1) in t.class1_records().iter().enumerate() {
                    let class1 = class1?;
                    for (c2, class2) in class1.class2_records().iter().enumerate() {
                        let class2 = class2?;
                        let value = if use_first {
                            class2.value_record1()
                        } else {
                            class2.value_record2()
                        };
                        if let Some(v) = x_advance(value).filter(|v| *v != 0) {
                            let pair = (
                                Side::Class(class(&mut left_index, c1)),
                                Side::Class(class(&mut right_index, c2)),
                            );
                            kerning.insert(pair, v);
                        }
                    }
                }
                left.extend(l);
                right.extend(r);
            }
            // extractor only handles pair positioning formats 1 and 2
            _ => {}
        }
    }
    Ok(Some((kerning, left, right)))
}

/// `_findSingleMemberGroups`: removes one-glyph classes, returning them.
fn find_single_member_groups(groups: &mut [Vec<Classes>]) -> FxHashMap<u32, Side> {
    let mut singles = FxHashMap::default();
    for group in groups.iter_mut() {
        for dict in group.iter_mut() {
            dict.retain(|id, members| {
                if let [glyph] = members[..] {
                    singles.insert(*id, Side::Glyph(glyph));
                    false
                } else {
                    true
                }
            });
        }
    }
    singles
}

/// The pairs with their classes replaced as `left` and `right` tell: a
/// Python dict filled in the pairs' order, so of the pairs that become the
/// same, the first decides the place and the last the value.
fn rename_pairs(
    kerning: Pairs,
    left: &FxHashMap<u32, Side>,
    right: &FxHashMap<u32, Side>,
) -> Pairs {
    if left.is_empty() && right.is_empty() {
        return kerning;
    }
    let map = |side: Side, rename: &FxHashMap<u32, Side>| match side {
        Side::Class(id) => rename.get(&id).copied().unwrap_or(side),
        other => other,
    };
    let mut out = Pairs::with_capacity_and_hasher(kerning.len(), Default::default());
    for ((l, r), v) in kerning {
        out.insert((map(l, left), map(r, right)), v);
    }
    out
}

/// `_mergeClasses`: classes in first-seen order, and the rename map of
/// classes merged into an identical one.
fn merge_classes(st: &Kerning, groups: &[Vec<Classes>]) -> (Classes, FxHashMap<u32, Side>) {
    let mut tree: IndexMap<&Members, Vec<u32>> = IndexMap::new();
    for group in groups {
        for dict in group {
            for (id, members) in dict {
                let ids = tree.entry(members).or_default();
                if !ids.contains(id) {
                    ids.push(*id);
                }
            }
        }
    }
    let mut classes = Classes::default();
    let mut rename = FxHashMap::default();
    for (members, ids) in tree {
        // names.pop() on a Python set of tuples
        let order = py_set_order(ids.iter().map(|&id| {
            let (lookup, subtable, class) = st.ids[id as usize];
            let hash = tuple_hash(&[lookup as u64, subtable as u64, class as u64]);
            (hash, id)
        }));
        let keep = order[0];
        for other in &order[1..] {
            rename.insert(*other, Side::Class(keep));
        }
        classes.insert(keep, members.clone());
    }
    (classes, rename)
}

/// `_renameClasses`
fn rename_classes(st: &mut Kerning, classes: &Classes, prefix: &str) -> FxHashMap<u32, Side> {
    let mut rename = FxHashMap::default();
    let mut used: FxHashSet<G> = FxHashSet::default();
    for (id, glyphs) in classes {
        let name = match glyphs[..] {
            [] => {
                let (lookup, subtable, class) = st.ids[*id as usize];
                let name = format!("{prefix}_empty_lu.{lookup}_st.{subtable}_cl.{class}");
                st.syms.intern(&name)
            }
            [glyph] => glyph,
            // the first of the sorted names
            [first, ..] => {
                let name = format!("{prefix}{}", st.syms.name(first));
                st.syms.intern(&name)
            }
        };
        if used.insert(name) {
            rename.insert(*id, Side::Name(name));
        } else {
            eprintln!(
                "  Dropping duplicate group rename target:\n    {:?} -> {}",
                st.ids[*id as usize],
                st.syms.name(name)
            );
        }
    }
    rename
}

/// The name of a side, as a number.
fn side_name(st: &Kerning, side: Side) -> Result<G, Error> {
    match side {
        Side::Glyph(name) | Side::Name(name) => Ok(name),
        Side::Class(id) => {
            Err(format!("kerning class {:?} could not be named", st.ids[id as usize]).into())
        }
    }
}

/// kerning.plist: first glyph or group -> second glyph or group -> value.
/// Of the pairs with the same two names, the last one counts.
fn nested(st: &Kerning, pairs: Vec<(G, G, i64)>) -> Dict {
    if pairs.is_empty() {
        return Dict::new();
    }
    // Where each name comes among the names in use, sorted. Sorting the
    // pairs by that, and so by name, lets both levels of the dict be built
    // in order, which takes far fewer string comparisons than inserting.
    let mut used = vec![false; st.syms.len()];
    let mut names: Vec<G> = Vec::new();
    for name in pairs.iter().flat_map(|&(l, r, _)| [l, r]) {
        if !std::mem::replace(&mut used[name as usize], true) {
            names.push(name);
        }
    }
    st.syms.sort(&mut names);
    let mut position: FxHashMap<G, u32> = FxHashMap::default();
    position.extend(names.iter().enumerate().map(|(i, &g)| (g, i as u32)));
    let mut keyed: Vec<(u64, i64)> = pairs
        .iter()
        .map(|&(l, r, v)| ((position[&l] as u64) << 32 | position[&r] as u64, v))
        .collect();
    // stable: the last of equal pairs stays last
    keyed.sort_by_key(|&(key, _)| key);
    let name = |position: u64| st.syms.name(names[position as u32 as usize]).to_string();
    let mut out: Vec<(String, Value)> = Vec::new();
    let mut seconds: Vec<(String, Value)> = Vec::new();
    for (i, &(key, value)) in keyed.iter().enumerate() {
        let next = keyed.get(i + 1).map(|&(next, _)| next);
        if next == Some(key) {
            continue;
        }
        seconds.push((name(key), Value::Int(value)));
        if next.map(|next| next >> 32) != Some(key >> 32) {
            let seconds: Dict = std::mem::take(&mut seconds).into_iter().collect();
            out.push((name(key >> 32), Value::Dict(seconds)));
        }
    }
    out.into_iter().collect()
}

/// The pairs without the zero values that the UFO 3 spec says not to store:
/// those that aren't an exception. A pair is one when, without it, the
/// spec's lookup finds another value for it: glyph and group, group and
/// glyph, then group and group. `group_of` has each glyph's kerning group,
/// for the first and the second side.
fn drop_zero_pairs(
    st: &Kerning,
    pairs: Vec<(G, G, i64)>,
    group_of: &[FxHashMap<G, G>; 2],
) -> Vec<(G, G, i64)> {
    // of the pairs with the same names, the last one counts
    let mut values: FxHashMap<(G, G), i64> = pairs.iter().map(|&(l, r, v)| ((l, r), v)).collect();
    // each side as (glyph, group): a group has no glyph
    let side = |name: G, prefix: &str, group_of: &FxHashMap<G, G>| {
        if st.syms.name(name).starts_with(prefix) {
            (None, Some(name))
        } else {
            (Some(name), group_of.get(&name).copied())
        }
    };
    let sides = |(l, r): (G, G)| {
        (
            side(l, "public.kern1.", &group_of[0]),
            side(r, "public.kern2.", &group_of[1]),
        )
    };
    // A pair is only an exception to pairs with more groups, so those are
    // settled first: the zeros in the order of how many glyphs they have.
    let mut zeros: Vec<(usize, (G, G))> = values
        .iter()
        .filter(|&(_, &value)| value == 0)
        .map(|(&pair, _)| {
            let ((l, _), (r, _)) = sides(pair);
            (l.is_some() as usize + r.is_some() as usize, pair)
        })
        .collect();
    zeros.sort_unstable();
    for (_, pair) in zeros {
        let ((l, l_group), (r, r_group)) = sides(pair);
        let behind = [(l, r_group), (l_group, r), (l_group, r_group)]
            .into_iter()
            .filter_map(|(l, r)| Some((l?, r?)))
            .filter(|other| *other != pair)
            .find_map(|other| values.get(&other).copied());
        if behind.unwrap_or(0) == 0 {
            values.remove(&pair);
        }
    }
    let mut pairs = pairs;
    pairs.retain(|&(l, r, _)| values.contains_key(&(l, r)));
    pairs
}

/// (kerning.plist, groups.plist) contents.
pub fn extract_kerning(font: &FontRef, names: &GlyphOrder) -> Result<(Dict, Dict), Error> {
    let mut st = Kerning {
        syms: Syms::new(names),
        ids: Vec::new(),
    };
    // the pairs, while they are looked up by their sides, and in the end
    let mut kerning = Pairs::default();
    let mut pairs: Vec<((Side, Side), i64)> = Vec::new();
    let mut groups = Dict::new();
    // each glyph's group, for the first and the second side
    let mut group_of: [FxHashMap<G, G>; 2] = Default::default();
    if let Ok(gpos) = font.gpos() {
        let mut kerning_dicts: Vec<Vec<Pairs>> = Vec::new();
        let mut left_dicts: Vec<Vec<Classes>> = Vec::new();
        let mut right_dicts: Vec<Vec<Classes>> = Vec::new();
        for lookups in lookups_by_script(&gpos, &["kern"])? {
            let (mut k, mut l, mut r) = (Vec::new(), Vec::new(), Vec::new());
            for index in lookups {
                if let Some((pairs, lc, rc)) = kerning_for_lookup(&mut st, &gpos, index)? {
                    k.push(pairs);
                    l.push(lc);
                    r.push(rc);
                }
            }
            if !k.is_empty() {
                kerning_dicts.push(k);
                left_dicts.push(l);
                right_dicts.push(r);
            }
        }
        if let [group] = &mut kerning_dicts[..]
            && let [dict] = &mut group[..]
        {
            kerning = std::mem::take(dict);
        } else {
            for group in kerning_dicts.iter().rev() {
                for dict in group {
                    for (key, value) in dict {
                        kerning.insert(*key, *value);
                    }
                }
            }
        }
        let left_singles = find_single_member_groups(&mut left_dicts);
        let right_singles = find_single_member_groups(&mut right_dicts);
        kerning = rename_pairs(kerning, &left_singles, &right_singles);
        let (left_classes, left_merge) = merge_classes(&st, &left_dicts);
        let (right_classes, right_merge) = merge_classes(&st, &right_dicts);
        for classes in [&left_classes, &right_classes] {
            let mut seen: FxHashSet<G> = FxHashSet::default();
            if !classes.values().flatten().all(|g| seen.insert(*g)) {
                return Err("Kerning classes are in an conflicting state.".into());
            }
        }
        kerning = rename_pairs(kerning, &left_merge, &right_merge);
        let left_rename = rename_classes(&mut st, &left_classes, "public.kern1.");
        let right_rename = rename_classes(&mut st, &right_classes, "public.kern2.");
        // Each class gets a name of its own, and no pair has a name yet, so
        // pairs that differ still do: the pairs are renamed where they are.
        pairs = kerning
            .drain(..)
            .map(|((l, r), v)| {
                let renamed = |side: Side, rename: &FxHashMap<u32, Side>| match side {
                    Side::Class(id) => rename.get(&id).copied().unwrap_or(side),
                    other => other,
                };
                ((renamed(l, &left_rename), renamed(r, &right_rename)), v)
            })
            .collect();
        // only zero pairs are looked up by their glyphs' groups
        let zeros = pairs.iter().any(|&(_, value)| value == 0);
        for (side, (classes, rename)) in [
            (&left_classes, &left_rename),
            (&right_classes, &right_rename),
        ]
        .into_iter()
        .enumerate()
        {
            for (id, glyphs) in classes {
                if glyphs.len() == 1 {
                    continue;
                }
                let group = rename.get(id).copied().unwrap_or(Side::Class(*id));
                let group = side_name(&st, group)?;
                if zeros {
                    group_of[side].extend(glyphs.iter().map(|g| (*g, group)));
                }
                groups.insert(
                    st.syms.name(group).to_string(),
                    Value::Array(glyphs.iter().map(|g| st.syms.name(*g).into()).collect()),
                );
            }
        }
    }
    if pairs.is_empty()
        && let Some(data) = font.table_data(Tag::new(b"kern"))
    {
        pairs = kern_table(data.as_bytes(), &mut st.syms)?
            .into_iter()
            .collect();
        groups = Dict::new();
        group_of = Default::default();
    }
    let mut named: Vec<(G, G, i64)> = Vec::with_capacity(pairs.len());
    for ((l, r), v) in pairs {
        named.push((side_name(&st, l)?, side_name(&st, r)?, v));
    }
    // A zero value is only stored for an exception, as the UFO 3 spec has
    // it; extractor keeps every pair.
    if named.iter().any(|&(_, _, value)| value == 0) {
        named = drop_zero_pairs(&st, named, &group_of);
    }
    Ok((nested(&st, named), groups))
}

/// Add a 'kern' subtable's pairs to `pairs`. kerning.plist holds horizontal
/// kerning only. extractor merges every subtable, a later value replacing an
/// earlier one; OpenType adds them unless the subtable has the override bit.
fn merge_kern_subtable(pairs: &mut Pairs, table: Pairs, apple: bool, coverage: u64) {
    let (usable, overrides) = if apple {
        // not vertical, cross-stream or variation
        (coverage & 0xE0 == 0, false)
    } else {
        // horizontal, not minimum or cross-stream; bit 3 is "override"
        (coverage & 0x07 == 0x01, coverage & 0x08 != 0)
    };
    if !usable {
        eprintln!("  Skipping a 'kern' subtable with coverage {coverage:#04x}");
        return;
    }
    for (pair, value) in table {
        match pairs.get_mut(&pair) {
            Some(total) if !overrides => *total += value,
            _ => {
                pairs.insert(pair, value);
            }
        }
    }
}

/// A big-endian unsigned integer of `n` bytes at `at`.
fn kern_be(d: &[u8], at: usize, n: usize) -> Result<usize, Error> {
    let bytes = d.get(at..at + n).ok_or("bad 'kern' subtable")?;
    Ok(bytes.iter().fold(0usize, |v, b| v << 8 | *b as usize))
}

/// The nonzero pairs of a class-based 'kern' subtable (format 2, OpenType
/// and Apple), whose `header` bytes come before the format's fields. The
/// class tables hold byte offsets from the subtable's start: a left glyph's
/// row in the kerning array, a right glyph's column. A glyph outside a class
/// table, or whose left offset is before the array, isn't kerned.
fn kern_format_2(sub: &[u8], header: usize, syms: &mut Syms) -> Result<Pairs, Error> {
    let (left, right, array) = (
        kern_be(sub, header + 2, 2)?,
        kern_be(sub, header + 4, 2)?,
        kern_be(sub, header + 6, 2)?,
    );
    let classes = |at: usize| -> Result<Vec<(usize, usize)>, Error> {
        let first = kern_be(sub, at, 2)?;
        (0..kern_be(sub, at + 2, 2)?)
            .map(|i| Ok((first + i, kern_be(sub, at + 4 + 2 * i, 2)?)))
            .collect()
    };
    let (left, right) = (classes(left)?, classes(right)?);
    let mut pairs = Pairs::default();
    for &(l, row) in left.iter().filter(|(_, row)| *row >= array) {
        for &(r, column) in &right {
            let value = kern_be(sub, row + column, 2)? as u16 as i16 as i64;
            if value != 0 {
                let mut side = |g: usize| Side::Glyph(syms.glyph(g as u32));
                pairs.insert((side(l), side(r)), value);
            }
        }
    }
    Ok(pairs)
}

/// The nonzero pairs of a compact class-based 'kern' subtable (Apple's
/// format 3): a left and a right class per glyph, and per pair of classes
/// an index into the kerning values.
fn kern_format_3(sub: &[u8], header: usize, syms: &mut Syms) -> Result<Pairs, Error> {
    let glyphs = kern_be(sub, header, 2)?;
    let (values, left_classes, right_classes) = (
        kern_be(sub, header + 2, 1)?,
        kern_be(sub, header + 3, 1)?,
        kern_be(sub, header + 4, 1)?,
    );
    let values_at = header + 6;
    let left_at = values_at + 2 * values;
    let right_at = left_at + glyphs;
    let index_at = right_at + glyphs;
    let class = |at: usize, g: usize, count: usize| -> Result<usize, Error> {
        let c = kern_be(sub, at + g, 1)?;
        if c >= count {
            return Err("'kern' class out of range".into());
        }
        Ok(c)
    };
    let mut pairs = Pairs::default();
    for l in 0..glyphs {
        let lc = class(left_at, l, left_classes)?;
        for r in 0..glyphs {
            let rc = class(right_at, r, right_classes)?;
            let index = kern_be(sub, index_at + lc * right_classes + rc, 1)?;
            if index >= values {
                return Err("'kern' value index out of range".into());
            }
            let value = kern_be(sub, values_at + 2 * index, 2)? as u16 as i16 as i64;
            if value != 0 {
                let mut side = |g: usize| Side::Glyph(syms.glyph(g as u32));
                pairs.insert((side(l), side(r)), value);
            }
        }
    }
    Ok(pairs)
}

/// `_extractOpenTypeKerningFromKern`, over fontTools' `kern` decompile: the
/// OpenType (version 0) and Apple (version 1.0) layouts. Every subtable must
/// be format 0: other formats have no `version`, so extractor fails on them.
fn kern_table(d: &[u8], syms: &mut Syms) -> Result<Pairs, Error> {
    fn be(d: &[u8], at: usize, n: usize) -> Result<u64, Error> {
        let bytes = d.get(at..at + n).ok_or("bad 'kern' table")?;
        Ok(bytes.iter().fold(0u64, |v, b| v << 8 | *b as u64))
    }
    let version = be(d, 0, 2)?;
    // `self.version == 1.0` picks the Apple subtable header; `apple` is what
    // fontTools passes on to the format 0 subtable.
    let (apple, apple_header, n_tables, mut data) = if d.len() >= 8 && version == 1 {
        let v = be(d, 0, 4)?;
        (true, v == 0x0001_0000, be(d, 4, 4)?, &d[8..])
    } else {
        (false, version == 1, be(d, 2, 2)?, &d[4..])
    };
    let mut pairs = Pairs::default();
    for _ in 0..n_tables {
        let (mut length, format) = if apple_header {
            (be(data, 0, 4)? as usize, be(data, 5, 1)?)
        } else {
            let length = be(data, 2, 2)? as usize;
            let format = be(data, 4, 1)?;
            if n_tables == 1 && format == 0 {
                // fontTools ignores the length of a lone format 0 subtable
                (be(data, 6, 2)? as usize * 6 + 14, format)
            } else {
                (length, format)
            }
        };
        length = length.min(data.len());
        let sub = &data[..length];
        if format != 0 {
            // fontTools keeps other formats as bytes, whose header is read
            // by the table version; extractor fails on them
            data = &data[length..];
            let header = if apple_header { 8 } else { 6 };
            let table = match format {
                2 => kern_format_2(sub, header, syms),
                3 => kern_format_3(sub, header, syms),
                _ => {
                    eprintln!("  Skipping a 'kern' subtable of format {format}");
                    continue;
                }
            };
            let (Ok(coverage), Ok(table)) = (be(sub, if apple_header { 4 } else { 5 }, 1), table)
            else {
                eprintln!("  Skipping a malformed 'kern' subtable of format {format}");
                continue;
            };
            merge_kern_subtable(&mut pairs, table, apple_header, coverage);
            continue;
        }
        // fontTools keeps one byte of the coverage field: the high byte of an
        // Apple subtable's, the low byte of an OpenType one's
        let coverage = be(sub, if apple { 4 } else { 5 }, 1)?;
        let body = if apple {
            &sub[8.min(sub.len())..]
        } else {
            if be(sub, 0, 2)? != 0 {
                return Err(
                    format!("unsupported kern subtable version: {}", be(sub, 0, 2)?).into(),
                );
            }
            &sub[6.min(sub.len())..]
        };
        let n = be(body, 0, 2)? as usize;
        // fontTools' kernTable: the last value of a pair in the subtable
        let mut table = Pairs::default();
        for i in 0..n {
            let p = 8 + 6 * i;
            let value = be(body, p + 4, 2)? as u16 as i16 as i64;
            table.insert(
                (
                    Side::Glyph(syms.glyph(be(body, p, 2)? as u32)),
                    Side::Glyph(syms.glyph(be(body, p + 2, 2)? as u32)),
                ),
                value,
            );
        }
        data = &data[length..];
        merge_kern_subtable(&mut pairs, table, apple, coverage);
    }
    Ok(pairs)
}

fn anchor_xy(anchor: &AnchorTable) -> (i64, i64) {
    (anchor.x_coordinate() as i64, anchor.y_coordinate() as i64)
}

/// Per anchor group: (base glyph -> position, mark glyph -> position).
type AnchorGroup = (IndexMap<String, (i64, i64)>, IndexMap<String, (i64, i64)>);

fn grow(groups: &mut Vec<AnchorGroup>, len: usize) {
    while groups.len() < len {
        groups.push((IndexMap::new(), IndexMap::new()));
    }
}

/// The anchor groups of one mark-to-base or mark-to-mark subtable, one per
/// base anchor index and mark class.
fn anchor_groups(t: &MarkAttachment, names: &GlyphOrder) -> Result<Vec<AnchorGroup>, Error> {
    let base_cov = coverage_glyphs(names, &t.base_coverage)?;
    let mark_cov = coverage_glyphs(names, &t.mark_coverage)?;
    let mut groups: Vec<AnchorGroup> = Vec::new();
    for (ri, row) in t.base_anchors.iter().enumerate() {
        for (ai, anchor) in row.iter().enumerate() {
            grow(&mut groups, ai + 1);
            if let Some(anchor) = anchor {
                let glyph = base_cov.get(ri).ok_or("base coverage too short")?;
                groups[ai]
                    .0
                    .insert(glyph.clone(), anchor_xy(&anchor.clone()?));
            }
        }
    }
    for (mi, record) in t.marks.mark_records().iter().enumerate() {
        let class = record.mark_class() as usize;
        grow(&mut groups, class + 1);
        // extractor skips mark anchors that aren't format 1 ("Unexpected
        // markAnchor format", robotools/extractor#80), though it keeps base
        // anchors of any format; variable fonts use format 3 throughout, so
        // their marks lost every anchor. Like base anchors, take the x and y
        // of any format, dropping the contour point (format 2) and device or
        // variation tables (format 3), which a UFO anchor can't hold.
        let anchor = record.mark_anchor(t.marks.offset_data())?;
        let glyph = mark_cov.get(mi).ok_or("mark coverage too short")?;
        groups[class].1.insert(glyph.clone(), anchor_xy(&anchor));
    }
    Ok(groups)
}

/// `extractAnchors`: glyph name -> anchors to append, in order.
pub fn extract_anchors(
    font: &FontRef,
    names: &GlyphOrder,
) -> Result<IndexMap<String, Vec<Anchor>>, Error> {
    let mut out: IndexMap<String, Vec<Anchor>> = IndexMap::new();
    let Ok(gpos) = font.gpos() else {
        return Ok(out);
    };
    let mut all: Vec<AnchorGroup> = Vec::new();
    for index in lookups_by_script(&gpos, &["mark", "mkmk"])?
        .into_iter()
        .flatten()
    {
        let lookup = gpos_lookup(&gpos, index)?;
        if !matches!(lookup.lookup_type(), 4 | 6 | 9) {
            continue;
        }
        let subtables = match lookup.subtables()? {
            PositionSubtables::MarkToBase(subtables) => subtables
                .iter()
                .map(|t| match t? {
                    MarkBasePos::Format1(t) => Ok(Some(MarkAttachment::mark_to_base(&t)?)),
                    _ => Ok(None),
                })
                .collect::<Result<Vec<_>, Error>>()?,
            PositionSubtables::MarkToMark(subtables) => subtables
                .iter()
                .map(|t| match t? {
                    MarkMarkPos::Format1(t) => Ok(Some(MarkAttachment::mark_to_mark(&t)?)),
                    _ => Ok(None),
                })
                .collect::<Result<Vec<_>, Error>>()?,
            _ => Vec::new(),
        };
        for subtable in subtables {
            match subtable {
                Some(t) => all.extend(anchor_groups(&t, names)?),
                None => eprintln!("  Skipping Anchor lookup subtable of unknown format."),
            }
        }
    }
    for (gi, (bases, marks)) in all.iter().enumerate() {
        for (glyph, (x, y)) in bases {
            out.entry(glyph.clone()).or_default().push(Anchor {
                x: *x,
                y: *y,
                name: format!("Anchor-{gi}"),
            });
        }
        for (glyph, (x, y)) in marks {
            out.entry(glyph.clone()).or_default().push(Anchor {
                x: *x,
                y: *y,
                name: format!("_Anchor-{gi}"),
            });
        }
    }

    // Mark-to-ligature lookups, which extractor skips: a group per class of
    // each subtable, numbered after the others, so that their names stay.
    // A ligature's anchors are named as ufo2ft reads them, with the
    // component number: Anchor-N_1, Anchor-N_2, ...
    let mut groups: Vec<LigatureGroup> = Vec::new();
    for index in lookups_by_script(&gpos, &["mark", "mkmk"])?
        .into_iter()
        .flatten()
    {
        let lookup = gpos_lookup(&gpos, index)?;
        if !matches!(lookup.lookup_type(), 5 | 9) {
            continue;
        }
        let PositionSubtables::MarkToLig(subtables) = lookup.subtables()? else {
            continue;
        };
        for t in subtables.iter() {
            let MarkLigPos::Format1(t) = t? else {
                continue;
            };
            groups.extend(ligature_groups(&t, names)?);
        }
    }
    for (i, (ligatures, marks)) in groups.iter().enumerate() {
        let gi = all.len() + i;
        for (glyph, anchors) in ligatures {
            for (component, (x, y)) in anchors {
                out.entry(glyph.clone()).or_default().push(Anchor {
                    x: *x,
                    y: *y,
                    name: format!("Anchor-{gi}_{component}"),
                });
            }
        }
        for (glyph, (x, y)) in marks {
            out.entry(glyph.clone()).or_default().push(Anchor {
                x: *x,
                y: *y,
                name: format!("_Anchor-{gi}"),
            });
        }
    }

    // Cursive lookups of the curs feature, which extractor skips: entry and
    // exit anchors as ufo2ft reads them, numbered when there are several
    // lookups (entry.1, entry.2, ...), with the direction of the lookup's
    // RightToLeft flag (.RTL or .LTR) so that ufo2ft doesn't guess it from
    // the glyphs' scripts.
    let mut cursive: Vec<(bool, IndexMap<String, CursiveAnchors>)> = Vec::new();
    for index in lookups_by_script(&gpos, &["curs"])?.into_iter().flatten() {
        let lookup = gpos_lookup(&gpos, index)?;
        if !matches!(lookup.lookup_type(), 3 | 9) {
            continue;
        }
        let PositionSubtables::Cursive(subtables) = lookup.subtables()? else {
            continue;
        };
        let xy = |a: &AnchorTable| (a.x_coordinate() as i64, a.y_coordinate() as i64);
        // as in OpenType, a glyph's first subtable is the one that applies
        let mut glyphs = IndexMap::new();
        for t in subtables.iter() {
            let CursivePos::Format1(t) = t? else {
                continue;
            };
            let coverage = coverage_glyphs(names, &t.coverage()?)?;
            for (glyph, record) in coverage.into_iter().zip(t.entry_exit_record()) {
                if glyphs.contains_key(&glyph) {
                    continue;
                }
                let entry = record.entry_anchor(t.offset_data()).transpose()?;
                let exit = record.exit_anchor(t.offset_data()).transpose()?;
                glyphs.insert(glyph, (entry.map(|a| xy(&a)), exit.map(|a| xy(&a))));
            }
        }
        cursive.push((lookup.lookup_flag().to_bits() & 1 != 0, glyphs));
    }
    for (i, (rtl, glyphs)) in cursive.iter().enumerate() {
        let number = if cursive.len() > 1 {
            format!(".{}", i + 1)
        } else {
            String::new()
        };
        let direction = if *rtl { "RTL" } else { "LTR" };
        for (glyph, (entry, exit)) in glyphs {
            for (kind, anchor) in [("entry", entry), ("exit", exit)] {
                if let Some((x, y)) = anchor {
                    out.entry(glyph.clone()).or_default().push(Anchor {
                        x: *x,
                        y: *y,
                        name: format!("{kind}{number}.{direction}"),
                    });
                }
            }
        }
    }
    Ok(out)
}

/// A GDEF ligature caret.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Caret {
    /// A coordinate (CaretValue format 1, and format 3 without its device
    /// or variation table).
    Coordinate(i16),
    /// The index of one of the glyph's contour points (format 2).
    Point(u16),
}

/// GDEF's ligature carets: glyph ID -> carets, in LigCaretList order.
pub fn extract_carets(font: &FontRef) -> Result<Vec<(u32, Vec<Caret>)>, Error> {
    use read_fonts::tables::gdef::CaretValue;
    let Ok(gdef) = font.gdef() else {
        return Ok(Vec::new());
    };
    let Some(list) = gdef.lig_caret_list() else {
        return Ok(Vec::new());
    };
    let list = list?;
    let glyphs = coverage_gids(&list.coverage()?)?;
    let mut out = Vec::new();
    for (glyph, lig) in glyphs.into_iter().zip(list.lig_glyphs().iter()) {
        let mut carets = Vec::new();
        for caret in lig?.caret_values().iter() {
            carets.push(match caret? {
                CaretValue::Format1(c) => Caret::Coordinate(c.coordinate()),
                CaretValue::Format2(c) => Caret::Point(c.caret_value_point_index()),
                CaretValue::Format3(c) => Caret::Coordinate(c.coordinate()),
            });
        }
        out.push((glyph, carets));
    }
    Ok(out)
}

/// A glyph's entry and exit anchors in a cursive lookup.
type CursiveAnchors = (Option<(i64, i64)>, Option<(i64, i64)>);

/// A mark-to-ligature class: each ligature's (component number from 1,
/// anchor) pairs, and the marks' anchors.
type LigatureGroup = (
    IndexMap<String, Vec<(usize, (i64, i64))>>,
    IndexMap<String, (i64, i64)>,
);

/// The anchor groups of a mark-to-ligature subtable, one per mark class.
fn ligature_groups(t: &MarkLigPosFormat1, names: &GlyphOrder) -> Result<Vec<LigatureGroup>, Error> {
    let xy = |a: &AnchorTable| (a.x_coordinate() as i64, a.y_coordinate() as i64);
    let lig_cov = coverage_glyphs(names, &t.ligature_coverage()?)?;
    let mark_cov = coverage_glyphs(names, &t.mark_coverage()?)?;
    let classes = t.mark_class_count() as usize;
    let mut groups: Vec<LigatureGroup> = vec![Default::default(); classes];
    let array = t.ligature_array()?;
    for (glyph, attach) in lig_cov.iter().zip(array.ligature_attaches().iter()) {
        let attach = attach?;
        for (ci, record) in attach.component_records().iter().enumerate() {
            let record = record?;
            let anchors = record.ligature_anchors(attach.offset_data());
            for (class, anchor) in anchors.iter().enumerate().take(classes) {
                if let Some(anchor) = anchor {
                    let anchor = xy(&anchor?);
                    groups[class]
                        .0
                        .entry(glyph.clone())
                        .or_default()
                        .push((ci + 1, anchor));
                }
            }
        }
    }
    let marks = t.mark_array()?;
    for (glyph, record) in mark_cov.iter().zip(marks.mark_records()) {
        let class = record.mark_class() as usize;
        if class < classes {
            let anchor = xy(&record.mark_anchor(marks.offset_data())?);
            groups[class].1.insert(glyph.clone(), anchor);
        }
    }
    Ok(groups)
}
