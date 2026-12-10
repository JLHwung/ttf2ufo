//! Port of `fontFeatures.ttLib` (GTableUnparser, GSUBUnparser, GPOSUnparser):
//! binary GSUB/GPOS lookups to fontFeatures routines.

use std::collections::HashSet;
use std::rc::Rc;

use read_fonts::ReadError;
use read_fonts::tables::gpos::{
    AnchorTable, CursivePos, Gpos, MarkBasePos, MarkLigPos, MarkMarkPos, PairPos, PositionLookup,
    PositionSubtables, SinglePos,
};
use read_fonts::tables::gsub::{
    AlternateSubst, Gsub, LigatureSubst, MultipleSubst, ReverseChainSingleSubst, SingleSubst,
    SubstitutionLookup, SubstitutionSubtables,
};
use read_fonts::tables::layout::{
    ChainedSequenceContext, ClassDef, CoverageTable, FeatureList, LangSys, ScriptList,
    SequenceContext, SequenceLookupRecord,
};
use read_fonts::types::{BigEndian, GlyphId16};

use super::model::{
    Attachment, FeatRef, FontFeatures, G, LigatureAttachment, Ref, Routine, Rule, RuleKind, Slot,
    Slots, ValueRecord,
};
use super::tables::{Classes, GdefInfo, class_defs, coverage_glyphs};
use crate::Error;
use crate::fx::{FxHashMap, FxHashSet, FxIndexMap};
use crate::otl::{MarkAttachment, coverage_gids, tag_str};

/// Collects an iterator of read results, failing on the first error.
fn all<T>(items: impl Iterator<Item = Result<T, ReadError>>) -> Result<Vec<T>, ReadError> {
    items.collect()
}

/// Python's `dict(pairs)`: each key once, where it first came, with the
/// value it last had.
fn dict<V>(pairs: Vec<(G, V)>) -> Vec<(G, V)> {
    // a coverage table lists glyphs in increasing order
    if pairs.is_sorted_by(|a, b| a.0 < b.0) {
        return pairs;
    }
    let map: FxIndexMap<G, V> = pairs.into_iter().collect();
    map.into_iter().collect()
}

fn anchor_xy(a: &AnchorTable) -> (i32, i32) {
    (a.x_coordinate() as i32, a.y_coordinate() as i32)
}

fn value_record(vr: &read_fonts::tables::gpos::ValueRecord) -> ValueRecord {
    let nz = |v: Option<i16>| v.filter(|&v| v != 0).map(|v| v as i32);
    ValueRecord {
        x_placement: nz(vr.x_placement()),
        y_placement: nz(vr.y_placement()),
        x_advance: nz(vr.x_advance()),
        y_advance: nz(vr.y_advance()),
    }
}

/// The lookups a chaining rule calls, each with its input position.
type Lookups = Vec<(u32, Ref)>;

/// No slots: the context of a rule without one.
const NONE: Slots = Slots::NONE;

/// Python's `repr` of a list of ints.
fn py_int_list(v: &[u16]) -> String {
    let items: Vec<String> = v.iter().map(|i| i.to_string()).collect();
    format!("[{}]", items.join(", "))
}

pub struct Unparser<'a, 'n> {
    pub ff: &'a mut FontFeatures<'n>,
    pub gdef: &'a GdefInfo,
    /// `_table`: "GSUB" or "GPOS".
    pub table: &'static str,
    /// The font's `Debg` table, parsed as JSON (or the parse error).
    debg: Option<&'a Result<serde_json::Value, String>>,
    index: usize,
    /// Arena indices of this table's routines, by lookup index.
    lookups: Vec<usize>,
    /// The lookup being unparsed: its index, flag, mark filtering set, and
    /// whether it is an extension lookup.
    current_lookup: usize,
    flag: u16,
    mark_filtering_set: Option<u16>,
    is_ext: bool,
    /// The glyphs of each GDEF mark attachment class a lookup flag named.
    mark_attachment_sets: FxHashMap<u16, Rc<[G]>>,
}

impl<'a, 'n> Unparser<'a, 'n> {
    pub fn new(
        ff: &'a mut FontFeatures<'n>,
        gdef: &'a GdefInfo,
        table: &'static str,
        debg: Option<&'a Result<serde_json::Value, String>>,
    ) -> Self {
        Unparser {
            ff,
            gdef,
            table,
            debg,
            index: 0,
            lookups: Vec::new(),
            current_lookup: 0,
            flag: 0,
            mark_filtering_set: None,
            is_ext: false,
            mark_attachment_sets: FxHashMap::default(),
        }
    }

    fn gensym(&mut self) -> String {
        self.index += 1;
        self.index.to_string()
    }

    fn name(&mut self, gid: u32) -> G {
        self.ff.syms.glyph(gid)
    }

    fn coverage(&mut self, cov: &CoverageTable) -> Result<Vec<G>, Error> {
        coverage_glyphs(&mut self.ff.syms, cov)
    }

    /// A sequence of one slot with one glyph.
    fn single(&mut self, g: G) -> Slots {
        let start = self.ff.mark();
        self.ff.slots.push(Slot::One(g));
        self.ff.since(start)
    }

    /// A sequence of one slot.
    fn slot(&mut self, slot: Slot) -> Slots {
        let start = self.ff.mark();
        self.ff.slots.push(slot);
        self.ff.since(start)
    }

    /// A slot of a positioning rule: the glyphs sorted by name, which is how
    /// `asFea` writes them.
    fn sorted_slot(&self, mut glyphs: Vec<G>) -> Slot {
        self.ff.syms.sort(&mut glyphs);
        Slot::new(glyphs)
    }

    /// A routine named `prefix` plus the next symbol, with the current
    /// lookup's flags and mark sets.
    fn start(&mut self, prefix: &str) -> Result<Routine, Error> {
        let name = format!("{prefix}{}", self.gensym());
        self.routine(name.into())
    }

    /// `_fix_flags`: a routine with the current lookup's flags and mark sets.
    fn routine(&mut self, name: Rc<str>) -> Result<Routine, Error> {
        let flag = self.flag;
        let mut r = Routine {
            name,
            flags: flag,
            ..Default::default()
        };
        let mat = flag & 0xFF00;
        if mat != 0 {
            let defs = self
                .gdef
                .mark_attach
                .as_ref()
                .map_err(|e| Error::from(e.clone()))?;
            let wanted = mat >> 8;
            let set = self.mark_attachment_sets.entry(wanted).or_insert_with(|| {
                defs.iter()
                    .filter(|(_, c)| **c == wanted)
                    .map(|(g, _)| *g)
                    .collect()
            });
            r.mark_attachment_set = Some(set.clone());
        }
        if flag & 0x10 != 0 {
            if let Some(idx) = self.mark_filtering_set {
                let sets = self
                    .gdef
                    .mark_glyph_sets
                    .as_ref()
                    .map_err(|e| Error::from(e.clone()))?;
                let set = sets
                    .get(idx as usize)
                    .ok_or("MarkFilteringSet index out of range")?;
                r.mark_filtering_set = Some(set.clone());
            }
            if r.mark_filtering_set.is_none() {
                return Err("lookup uses a mark filtering set but has none".into());
            }
        }
        Ok(r)
    }

    fn rule(&self, kind: RuleKind) -> Rule {
        Rule {
            kind,
            address: Some(self.current_lookup),
        }
    }

    /// A substitution rule without context.
    fn subst(&self, input: Slots, replacement: Slots, force_alt: bool) -> Rule {
        self.rule(RuleKind::Substitution {
            input,
            replacement,
            precontext: NONE,
            postcontext: NONE,
            reverse: false,
            force_alt,
        })
    }

    fn glyph_names(&mut self, gids: &[BigEndian<GlyphId16>]) -> Vec<G> {
        gids.iter().map(|g| self.name(g.get().to_u32())).collect()
    }

    /// Push a slot per glyph.
    fn push_each(&mut self, gids: &[BigEndian<GlyphId16>]) {
        for g in gids {
            let g = self.name(g.get().to_u32());
            self.ff.slots.push(Slot::One(g));
        }
    }

    /// One slot per glyph.
    fn names_of(&mut self, gids: &[BigEndian<GlyphId16>]) -> Slots {
        let start = self.ff.mark();
        self.push_each(gids);
        self.ff.since(start)
    }

    /// One slot per coverage table.
    fn coverage_slots<'b>(
        &mut self,
        covs: impl Iterator<Item = Result<CoverageTable<'b>, ReadError>>,
    ) -> Result<Slots, Error> {
        let covs = all(covs)?;
        let start = self.ff.mark();
        for cov in &covs {
            let glyphs = self.coverage(cov)?;
            self.ff.slots.push(Slot::new(glyphs));
        }
        Ok(self.ff.since(start))
    }

    /// [`Unparser::coverage_slots`], in reverse: a backtrack sequence.
    fn reversed_coverage_slots<'b>(
        &mut self,
        covs: impl Iterator<Item = Result<CoverageTable<'b>, ReadError>>,
    ) -> Result<Slots, Error> {
        let slots = self.coverage_slots(covs)?;
        self.ff.slots_mut(slots).reverse();
        Ok(slots)
    }

    /// `_invertClassDef(classDef.classDefs)`
    fn classes(&mut self, cd: Result<ClassDef, ReadError>) -> Result<Classes, Error> {
        Ok(Classes::new(class_defs(&mut self.ff.syms, &cd?)?))
    }

    /// `classes[c]` for each class of a rule's sequence, a slot each. A
    /// class definition the subtable doesn't have (`None`) has no classes.
    /// fontFeatures 1.9 keeps class 0 as a set, which crashes on a one-glyph
    /// class 0 (simoncozens/fontFeatures#75); here it is a list in glyph
    /// order, as the fix proposed there makes it.
    fn push_classes(
        &mut self,
        classes: Option<&Classes>,
        sequence: &[BigEndian<u16>],
    ) -> Result<(), Error> {
        for c in sequence {
            let c = c.get();
            let glyphs = classes
                .and_then(|classes| classes.get(&self.ff.syms, c))
                .ok_or_else(|| format!("class {c} is not defined in the ClassDef"))?;
            self.ff.slots.push(Slot::shared(glyphs));
        }
        Ok(())
    }

    /// `[g for g in inputs.get(classId, []) if g in sub.Coverage.glyphs]`
    fn input_class(&self, inputs: &Classes, class_id: usize, cov: &FxHashSet<G>) -> Slot {
        let glyphs = u16::try_from(class_id)
            .ok()
            .and_then(|class_id| inputs.get(&self.ff.syms, class_id))
            .map(|glyphs| glyphs.iter().copied().filter(|g| cov.contains(g)).collect())
            .unwrap_or_default();
        Slot::new(glyphs)
    }

    // ------------------------------------------------------------------
    // Table level
    // ------------------------------------------------------------------

    /// `GTableUnparser.unparse` for GSUB.
    pub fn unparse_gsub(&mut self, gsub: &Gsub) -> Result<(), Error> {
        let Some(script_list) = gsub.original_script_list() else {
            return Ok(());
        };
        let script_list = script_list?;
        if let Some(lookup_list) = gsub.original_lookup_list() {
            let lookup_list = lookup_list?;
            let lookups = all(lookup_list.lookups().iter())?;
            self.unparse_lookup_list(&lookups, Self::unparse_gsub_lookup)?;
        }
        self.collect_features(&script_list, gsub.original_feature_list())
    }

    /// `GTableUnparser.unparse` for GPOS.
    pub fn unparse_gpos(&mut self, gpos: &Gpos) -> Result<(), Error> {
        let Some(script_list) = gpos.original_script_list() else {
            return Ok(());
        };
        let script_list = script_list?;
        if let Some(lookup_list) = gpos.original_lookup_list() {
            let lookup_list = lookup_list?;
            let lookups = all(lookup_list.lookups().iter())?;
            self.unparse_lookup_list(&lookups, Self::unparse_gpos_lookup)?;
        }
        self.collect_features(&script_list, gpos.original_feature_list())
    }

    /// `unparseLookups`
    fn unparse_lookup_list<L>(
        &mut self,
        lookups: &[L],
        unparse: fn(&mut Self, &L) -> Result<Routine, Error>,
    ) -> Result<(), Error> {
        self.make_dummies(lookups.len());
        for (idx, lookup) in lookups.iter().enumerate() {
            self.current_lookup = idx;
            let mut routine = unparse(self, lookup)?;
            self.apply_debug_info(&mut routine, idx)?;
            self.copy_routine(routine, idx);
        }
        Ok(())
    }

    fn make_dummies(&mut self, n: usize) {
        for _ in 0..n {
            let id = self.ff.new_routine(Routine::default());
            self.lookups.push(id);
            self.ff.routines.push(id);
        }
    }

    /// The `getDebugInfo` part of `unparseLookups`: with feaLib debug data in
    /// a `Debg` table, a lookup gets its source address and original name.
    fn apply_debug_info(&self, routine: &mut Routine, idx: usize) -> Result<(), Error> {
        use serde_json::Value as J;
        const KEY: &str = "com.github.fonttools.feaLib";
        let Some(debg) = self.debg else {
            return Ok(());
        };
        let data = debg
            .as_ref()
            .map_err(|e| format!("bad 'Debg' table: {e}"))?;
        // `KEY in data`, then `data[KEY][table][str(ix)]`
        let present = match data {
            J::Object(m) => m.contains_key(KEY),
            J::Array(a) => a.iter().any(|v| v.as_str() == Some(KEY)),
            J::String(s) => s.contains(KEY),
            _ => true,
        };
        if !present {
            return Ok(());
        }
        let bad = || {
            Error::from(format!(
                "'Debg' has no usable feaLib entry for {} lookup {idx}",
                self.table
            ))
        };
        let entry = data
            .get(KEY)
            .and_then(|d| d.get(self.table))
            .and_then(|d| d.get(idx.to_string()))
            .and_then(J::as_array)
            .filter(|a| a.len() >= 2)
            .ok_or_else(bad)?;
        // `debug_data[1].replace("-", "_")`: only a string has `replace`
        let name = entry[1].as_str().ok_or_else(bad)?.replace('-', "_");
        let location = match &entry[0] {
            J::String(s) => s.clone(),
            J::Null => "None".to_string(),
            J::Bool(b) => if *b { "True" } else { "False" }.to_string(),
            J::Number(n) if n.is_i64() || n.is_u64() => n.to_string(),
            _ => return Err("unsupported 'Debg' source location".into()),
        };
        routine.address = Some(format!("{} {idx} {location} {name}", self.table));
        if !name.is_empty() {
            routine.name = name.into();
        }
        Ok(())
    }

    /// `_copyRoutineToRoutine`
    fn copy_routine(&mut self, src: Routine, idx: usize) {
        let dst = &mut self.ff.arena[self.lookups[idx]];
        let usecount = dst.usecount;
        *dst = Routine { usecount, ..src };
    }

    /// `collectFeatures` / `_prepareFeatureLangSys`
    fn collect_features(
        &mut self,
        script_list: &ScriptList,
        feature_list: Option<Result<FeatureList, ReadError>>,
    ) -> Result<(), Error> {
        let feature_list = feature_list.transpose()?;
        for record in script_list.script_records() {
            let script_tag = tag_str(record.script_tag());
            let script = record.script(script_list.offset_data())?;
            if let Some(dls) = script.default_lang_sys() {
                let dls = dls?;
                self.prepare_feature_lang_sys("dflt", &dls, feature_list.as_ref(), &script_tag)?;
            }
            for lsr in script.lang_sys_records() {
                let lang_tag = tag_str(lsr.lang_sys_tag());
                let ls = lsr.lang_sys(script.offset_data())?;
                self.prepare_feature_lang_sys(&lang_tag, &ls, feature_list.as_ref(), &script_tag)?;
            }
        }
        self.ff.resolve_all_routines();
        Ok(())
    }

    fn prepare_feature_lang_sys(
        &mut self,
        lang_tag: &str,
        lang_sys: &LangSys,
        feature_list: Option<&FeatureList>,
        script_tag: &str,
    ) -> Result<(), Error> {
        for fi in lang_sys.feature_indices() {
            let fi = fi.get() as usize;
            let feature_list = feature_list.ok_or("FeatureList is missing")?;
            let record = feature_list
                .feature_records()
                .get(fi)
                .ok_or("feature index out of range")?;
            let feature_tag = tag_str(record.feature_tag());
            let feature = record.feature(feature_list.offset_data())?;
            for li in feature.lookup_list_indices() {
                let li = li.get() as usize;
                let routine = *self.lookups.get(li).ok_or("lookup index out of range")?;
                let pair = (script_tag.to_string(), lang_tag.to_string());
                let langs = &mut self.ff.arena[routine].languages;
                if !langs.contains(&pair) {
                    langs.push(pair);
                }
                let refs = self.ff.feature_mut(&feature_tag);
                if !refs.iter().any(|r| r.routine == routine) {
                    refs.push(FeatRef {
                        routine,
                        languages: Vec::new(),
                    });
                    self.ff.arena[routine].usecount += 1;
                }
            }
        }
        Ok(())
    }

    // ------------------------------------------------------------------
    // Lookup dispatch
    // ------------------------------------------------------------------

    /// Runs `f` on the subtables, or for an extension lookup, on each
    /// subtable separately and wraps the results into an "Extension" routine
    /// (`unparseExtension`).
    fn run<T>(
        &mut self,
        subtables: impl Iterator<Item = Result<T, ReadError>>,
        f: fn(&mut Self, Vec<T>) -> Result<Routine, Error>,
    ) -> Result<Routine, Error> {
        let subtables = all(subtables)?;
        if !self.is_ext {
            return f(self, subtables);
        }
        let mut rules = Vec::new();
        for sub in subtables {
            rules.extend(f(self, vec![sub])?.rules);
        }
        self.extension(rules)
    }

    fn extension(&mut self, rules: Vec<Rule>) -> Result<Routine, Error> {
        // GSUB and GPOS each count from 1, so a plain "Extension" name can be
        // defined twice; include the table, as contextual lookups do.
        let prefix = format!("Extension{}", self.table);
        let mut r = self.start(&prefix)?;
        r.rules = rules;
        Ok(r)
    }

    fn unparse_gsub_lookup(&mut self, lookup: &SubstitutionLookup) -> Result<Routine, Error> {
        self.flag = lookup.lookup_flag().to_bits();
        self.mark_filtering_set = lookup.mark_filtering_set();
        self.is_ext = lookup.lookup_type() == 7;
        match lookup.subtables()? {
            SubstitutionSubtables::Single(s) => self.run(s.iter(), Self::single_subst),
            SubstitutionSubtables::Multiple(s) => self.run(s.iter(), Self::multiple_subst),
            SubstitutionSubtables::Alternate(s) => self.run(s.iter(), Self::alternate_subst),
            SubstitutionSubtables::Ligature(s) => self.run(s.iter(), Self::ligature_subst),
            SubstitutionSubtables::Contextual(s) => self.run(s.iter(), Self::contextual),
            SubstitutionSubtables::ChainContextual(s) => {
                self.run(s.iter(), Self::chained_contextual)
            }
            SubstitutionSubtables::Reverse(s) => self.run(s.iter(), Self::reverse_subst),
            SubstitutionSubtables::EmptyExtension => self.extension(Vec::new()),
        }
    }

    fn unparse_gpos_lookup(&mut self, lookup: &PositionLookup) -> Result<Routine, Error> {
        self.flag = lookup.lookup_flag().to_bits();
        self.mark_filtering_set = lookup.mark_filtering_set();
        self.is_ext = lookup.lookup_type() == 9;
        match lookup.subtables()? {
            PositionSubtables::Single(s) => self.run(s.iter(), Self::single_pos),
            PositionSubtables::Pair(s) => self.run(s.iter(), Self::pair_pos),
            PositionSubtables::Cursive(s) => self.run(s.iter(), Self::cursive_pos),
            PositionSubtables::MarkToBase(s) => self.run(s.iter(), Self::mark_to_base),
            PositionSubtables::MarkToLig(s) => self.run(s.iter(), Self::mark_to_ligature),
            PositionSubtables::MarkToMark(s) => self.run(s.iter(), Self::mark_to_mark),
            PositionSubtables::Contextual(s) => self.run(s.iter(), Self::contextual),
            PositionSubtables::ChainContextual(s) => self.run(s.iter(), Self::chained_contextual),
            PositionSubtables::EmptyExtension => self.extension(Vec::new()),
        }
    }

    // ------------------------------------------------------------------
    // GSUB
    // ------------------------------------------------------------------

    fn single_subst(&mut self, subs: Vec<SingleSubst>) -> Result<Routine, Error> {
        let mut b = self.start("SingleSubstitution")?;
        for sub in subs {
            let mut mapping: Vec<(G, G)> = Vec::new();
            match &sub {
                SingleSubst::Format1(t) => {
                    let gids = coverage_gids(&t.coverage()?)?;
                    let delta = t.delta_glyph_id() as i32;
                    for gid in gids {
                        let out = (gid as i32 + delta).rem_euclid(65536) as u32;
                        mapping.push((self.name(gid), self.name(out)));
                    }
                }
                SingleSubst::Format2(t) => {
                    let input = self.coverage(&t.coverage()?)?;
                    if input.len() != t.glyph_count() as usize {
                        return Err("invalid SingleSubstFormat2 table".into());
                    }
                    for (inp, out) in input.into_iter().zip(t.substitute_glyph_ids()) {
                        mapping.push((inp, self.name(out.get().to_u32())));
                    }
                }
                _ => return Err("unsupported SingleSubst format".into()),
            }
            b.rules.reserve(mapping.len());
            for (k, v) in dict(mapping) {
                let input = self.single(k);
                let replacement = self.single(v);
                b.rules.push(self.subst(input, replacement, false));
            }
        }
        Ok(b)
    }

    fn multiple_subst(&mut self, subs: Vec<MultipleSubst>) -> Result<Routine, Error> {
        let mut b = self.start("MultipleSubstitution")?;
        for sub in subs {
            let MultipleSubst::Format1(t) = &sub else {
                return Err("unsupported MultipleSubst format".into());
            };
            let glyphs = self.coverage(&t.coverage()?)?;
            let seqs = all(t.sequences().iter())?;
            let mapping = dict(glyphs.into_iter().zip(seqs).collect());
            for (k, seq) in mapping {
                let input = self.single(k);
                let replacement = self.names_of(seq.substitute_glyph_ids());
                b.rules.push(self.subst(input, replacement, false));
            }
        }
        Ok(b)
    }

    fn alternate_subst(&mut self, subs: Vec<AlternateSubst>) -> Result<Routine, Error> {
        let mut b = self.start("AlternateSubstitution")?;
        for sub in subs {
            let AlternateSubst::Format1(t) = &sub else {
                return Err("unsupported AlternateSubst format".into());
            };
            let input = self.coverage(&t.coverage()?)?;
            let sets = all(t.alternate_sets().iter())?;
            if input.len() != sets.len() {
                return Err("AlternateSubst coverage and AlternateSet counts differ".into());
            }
            let alternates = dict(input.into_iter().zip(sets).collect());
            for (k, set) in alternates {
                let alts = self.glyph_names(set.alternate_glyph_ids());
                let input = self.single(k);
                let replacement = self.slot(Slot::new(alts));
                b.rules.push(self.subst(input, replacement, true));
            }
        }
        Ok(b)
    }

    fn ligature_subst(&mut self, subs: Vec<LigatureSubst>) -> Result<Routine, Error> {
        let mut b = self.start("LigatureSubstitution")?;
        // A ligature input seen before can't apply (the first match wins),
        // and feaLib rejects it in one lookup.
        let mut seen: HashSet<Vec<G>> = HashSet::new();
        for sub in subs {
            let LigatureSubst::Format1(t) = &sub else {
                return Err("unsupported LigatureSubst format".into());
            };
            let input = self.coverage(&t.coverage()?)?;
            let sets = all(t.ligature_sets().iter())?;
            if input.len() != sets.len() {
                return Err("LigatureSubst coverage and LigatureSet counts differ".into());
            }
            let mut ligatures = Vec::with_capacity(input.len());
            for (g, set) in input.into_iter().zip(sets) {
                ligatures.push((g, all(set.ligatures().iter())?));
            }
            for (first, ligs) in dict(ligatures) {
                for lig in ligs {
                    let mut glyphs = vec![first];
                    glyphs.extend(self.glyph_names(lig.component_glyph_ids()));
                    let ligature = self.name(lig.ligature_glyph().to_u32());
                    if seen.contains(&glyphs) {
                        continue;
                    }
                    let start = self.ff.mark();
                    self.ff.slots.extend(glyphs.iter().map(|&g| Slot::One(g)));
                    let input = self.ff.since(start);
                    seen.insert(glyphs);
                    let replacement = self.single(ligature);
                    b.rules.push(self.subst(input, replacement, false));
                }
            }
        }
        Ok(b)
    }

    fn reverse_subst(&mut self, subs: Vec<ReverseChainSingleSubst>) -> Result<Routine, Error> {
        let mut b = self.start("ReverseContextualSubstitution")?;
        for sub in subs {
            let ReverseChainSingleSubst::Format1(t) = &sub else {
                return Err("unsupported ReverseChainSingleSubst format".into());
            };
            let prefix = self.reversed_coverage_slots(t.backtrack_coverages().iter())?;
            let suffix = self.coverage_slots(t.lookahead_coverages().iter())?;
            let outputs = self.glyph_names(t.substitute_glyph_ids());
            let inputs = self.coverage(&t.coverage()?)?;
            let kind = RuleKind::Substitution {
                input: self.slot(Slot::new(inputs)),
                replacement: self.slot(Slot::new(outputs)),
                precontext: prefix,
                postcontext: suffix,
                reverse: true,
                force_alt: false,
            };
            // This is the one rule the unparser creates without an address.
            b.rules.push(Rule {
                kind,
                address: None,
            });
        }
        Ok(b)
    }

    // ------------------------------------------------------------------
    // GPOS
    // ------------------------------------------------------------------

    fn single_pos(&mut self, subs: Vec<SinglePos>) -> Result<Routine, Error> {
        let mut b = self.start("SinglePositioning")?;
        for sub in subs {
            match &sub {
                SinglePos::Format1(t) => {
                    let glyphs = self.coverage(&t.coverage()?)?;
                    let glyphs = self.sorted_slot(glyphs);
                    let kind = RuleKind::Positioning {
                        glyphs: self.slot(glyphs),
                        valuerecords: [value_record(&t.value_record()), ValueRecord::default()],
                    };
                    b.rules.push(self.rule(kind));
                }
                SinglePos::Format2(t) => {
                    let glyphs = self.coverage(&t.coverage()?)?;
                    let values = all(t.value_records().iter())?;
                    for (g, v) in glyphs.into_iter().zip(values.iter()) {
                        let kind = RuleKind::Positioning {
                            glyphs: self.single(g),
                            valuerecords: [value_record(v), ValueRecord::default()],
                        };
                        b.rules.push(self.rule(kind));
                    }
                }
                _ => return Err("unsupported SinglePos format".into()),
            }
        }
        Ok(b)
    }

    fn pair_pos(&mut self, subs: Vec<PairPos>) -> Result<Routine, Error> {
        let mut b = self.start("PairPositioning")?;
        for sub in subs {
            match &sub {
                PairPos::Format1(t) => {
                    let glyphs = self.coverage(&t.coverage()?)?;
                    let sets = all(t.pair_sets().iter())?;
                    for (g, set) in glyphs.into_iter().zip(sets) {
                        for vr in set.pair_value_records().iter() {
                            let vr = vr?;
                            let second = self.name(vr.second_glyph().to_u32());
                            let start = self.ff.mark();
                            self.ff.slots.push(Slot::One(g));
                            self.ff.slots.push(Slot::One(second));
                            let kind = RuleKind::Positioning {
                                glyphs: self.ff.since(start),
                                valuerecords: [
                                    value_record(vr.value_record1()),
                                    value_record(vr.value_record2()),
                                ],
                            };
                            b.rules.push(self.rule(kind));
                        }
                    }
                }
                PairPos::Format2(t) => {
                    let class1 = self.classes(t.class_def1())?;
                    let class2 = self.classes(t.class_def2())?;
                    let coverage: FxHashSet<G> =
                        self.coverage(&t.coverage()?)?.into_iter().collect();
                    // each class as it goes into rules, made when first used
                    let mut seconds: Vec<Option<Slot>> = Vec::new();
                    for (ix1, c1) in t.class1_records().iter().enumerate() {
                        let c1 = c1?;
                        if !class1.has(ix1 as u16) {
                            continue;
                        }
                        let mut first: Option<Slot> = None;
                        for (ix2, c2) in c1.class2_records().iter().enumerate() {
                            let c2 = c2?;
                            if !class2.has(ix2 as u16) {
                                continue;
                            }
                            let vr1 = value_record(c2.value_record1());
                            let vr2 = value_record(c2.value_record2());
                            if !vr1.truthy() && !vr2.truthy() {
                                continue;
                            }
                            // `list(set(class1[ix1]) & set(coverage))`: its order
                            // doesn't matter, positioning classes are sorted on output.
                            let first = first.get_or_insert_with(|| {
                                let all = class1.get(&self.ff.syms, ix1 as u16).unwrap();
                                let mut seen = FxHashSet::default();
                                let glyphs = all
                                    .iter()
                                    .copied()
                                    .filter(|g| coverage.contains(g) && seen.insert(*g))
                                    .collect();
                                self.sorted_slot(glyphs)
                            });
                            if seconds.len() <= ix2 {
                                seconds.resize(ix2 + 1, None);
                            }
                            let second = seconds[ix2].get_or_insert_with(|| {
                                let all = class2.get(&self.ff.syms, ix2 as u16).unwrap();
                                self.sorted_slot(all.to_vec())
                            });
                            let start = self.ff.mark();
                            self.ff.slots.push(first.clone());
                            self.ff.slots.push(second.clone());
                            let kind = RuleKind::Positioning {
                                glyphs: self.ff.since(start),
                                valuerecords: [vr1, vr2],
                            };
                            b.rules.push(self.rule(kind));
                        }
                    }
                }
                _ => return Err("unsupported PairPos format".into()),
            }
        }
        Ok(b)
    }

    fn cursive_pos(&mut self, subs: Vec<CursivePos>) -> Result<Routine, Error> {
        let mut b = self.start("CursiveAttachment")?;
        let mut entries: FxIndexMap<G, (i32, i32)> = FxIndexMap::default();
        let mut exits: FxIndexMap<G, (i32, i32)> = FxIndexMap::default();
        for sub in subs {
            let CursivePos::Format1(t) = &sub else {
                return Err("unsupported CursivePos format".into());
            };
            let glyphs = self.coverage(&t.coverage()?)?;
            for (g, rec) in glyphs.into_iter().zip(t.entry_exit_record()) {
                if let Some(a) = rec.entry_anchor(t.offset_data()) {
                    entries.insert(g, anchor_xy(&a?));
                }
                if let Some(a) = rec.exit_anchor(t.offset_data()) {
                    exits.insert(g, anchor_xy(&a?));
                }
            }
        }
        let att = Attachment {
            base_name: "cursive_entry".into(),
            fullname: "cursive_entry_cursive_exit".into(),
            bases: entries,
            marks: exits,
            force_markmark: false,
        };
        b.rules.push(self.rule(RuleKind::Attachment(Box::new(att))));
        Ok(b)
    }

    /// `_formatMarkArray`
    fn mark_array(
        &self,
        array: &read_fonts::tables::gpos::MarkArray,
        coverage: &[G],
        class_id: u16,
    ) -> Result<FxIndexMap<G, (i32, i32)>, Error> {
        let mut marks = FxIndexMap::default();
        for (i, rec) in array.mark_records().iter().enumerate() {
            if rec.mark_class() == class_id {
                let anchor = rec.mark_anchor(array.offset_data())?;
                let g = coverage.get(i).ok_or("mark coverage too short")?;
                marks.insert(*g, anchor_xy(&anchor));
            }
        }
        Ok(marks)
    }

    /// The rules of `unparseMarkToBase` and `unparseMarkToMark` for one
    /// subtable: an attachment per mark class.
    fn mark_attachments(
        &mut self,
        b: &mut Routine,
        t: &MarkAttachment,
        mark_to_mark: bool,
    ) -> Result<(), Error> {
        let mark_cov = self.coverage(&t.mark_coverage)?;
        let base_cov = self.coverage(&t.base_coverage)?;
        for class_id in 0..t.class_count {
            let prefix = format!("Anchor{}", self.gensym());
            let marks = self.mark_array(&t.marks, &mark_cov, class_id)?;
            let mut bases = FxIndexMap::default();
            for (i, row) in t.base_anchors.iter().enumerate() {
                let Some(anchor) = row.get(class_id as usize).cloned().flatten() else {
                    continue;
                };
                let anchor = anchor?;
                let g = base_cov.get(i).ok_or(if mark_to_mark {
                    "mark2 coverage too short"
                } else {
                    "base coverage too short"
                })?;
                bases.insert(*g, anchor_xy(&anchor));
            }
            let fullname = if mark_to_mark {
                format!("{prefix}_{prefix}_")
            } else {
                format!("{prefix}__{prefix}")
            };
            let att = Attachment {
                fullname,
                base_name: prefix,
                bases,
                marks,
                force_markmark: mark_to_mark,
            };
            b.rules.push(self.rule(RuleKind::Attachment(Box::new(att))));
        }
        Ok(())
    }

    fn mark_to_base(&mut self, subs: Vec<MarkBasePos>) -> Result<Routine, Error> {
        let mut b = self.start("MarkToBase")?;
        for sub in subs {
            let MarkBasePos::Format1(t) = &sub else {
                return Err("unsupported MarkBasePos format".into());
            };
            self.mark_attachments(&mut b, &MarkAttachment::mark_to_base(t)?, false)?;
        }
        Ok(b)
    }

    /// `unparseMarkToLigature`. fontFeatures only dumps the subtables as XML
    /// comments ("unparsable"), which `asFea` never prints; here each
    /// subtable is a rule. Its mark classes are named after the routine and
    /// numbered through the lookup, rather than with `gensym`, so that the
    /// names of later lookups don't change.
    fn mark_to_ligature(&mut self, subs: Vec<MarkLigPos>) -> Result<Routine, Error> {
        let mut b = self.start("MarkToLigature")?;
        let mut n = 0;
        for sub in subs {
            let MarkLigPos::Format1(t) = &sub else {
                return Err("unsupported MarkLigPos format".into());
            };
            let mark_cov = self.coverage(&t.mark_coverage()?)?;
            let lig_cov = self.coverage(&t.ligature_coverage()?)?;
            let marks = t.mark_array()?;
            let class_count = t.mark_class_count() as usize;
            let mut classes = Vec::new();
            for c in 0..class_count {
                let name = format!("{}_{}", b.name, n + c);
                classes.push((name, self.mark_array(&marks, &mark_cov, c as u16)?));
            }
            n += class_count;
            let array = t.ligature_array()?;
            let mut ligatures = Vec::new();
            for (i, attach) in array.ligature_attaches().iter().enumerate() {
                let attach = attach?;
                let glyph = lig_cov.get(i).ok_or("ligature coverage too short")?;
                let mut components = Vec::new();
                for record in attach.component_records().iter() {
                    let record = record?;
                    let mut anchors = Vec::new();
                    for (c, anchor) in record
                        .ligature_anchors(attach.offset_data())
                        .iter()
                        .enumerate()
                    {
                        if let Some(anchor) = anchor {
                            anchors.push((c, anchor_xy(&anchor?)));
                        }
                    }
                    components.push(anchors);
                }
                ligatures.push((*glyph, components));
            }
            let att = LigatureAttachment { classes, ligatures };
            b.rules
                .push(self.rule(RuleKind::LigatureAttachment(Box::new(att))));
        }
        Ok(b)
    }

    fn mark_to_mark(&mut self, subs: Vec<MarkMarkPos>) -> Result<Routine, Error> {
        let mut b = self.start("MarkToMark")?;
        for sub in subs {
            let MarkMarkPos::Format1(t) = &sub else {
                return Err("unsupported MarkMarkPos format".into());
            };
            self.mark_attachments(&mut b, &MarkAttachment::mark_to_mark(t)?, true)?;
        }
        Ok(b)
    }

    // ------------------------------------------------------------------
    // Contextual (GSUB 5/6, GPOS 7/8)
    // ------------------------------------------------------------------

    /// `_unparse_lookups`
    fn unparse_lookups(
        &self,
        records: &[SequenceLookupRecord],
        n_inputs: usize,
    ) -> Result<(Lookups, Option<Box<str>>), Error> {
        let indices: Vec<u16> = records.iter().map(|r| r.sequence_index()).collect();
        let mut sorted = indices.clone();
        sorted.sort();
        let note = (indices != sorted).then(|| {
            format!(
                "Out-of-order lookup application in lookup {}\n A chaining rule calls lookups in the order {}\n \
                 This cannot be directly expressed in Adobe FEA syntax;\n  asFea() output will be incorrect",
                self.current_lookup,
                py_int_list(&indices)
            )
            .into()
        });
        let mut lookups: Vec<(u32, Ref)> = Vec::with_capacity(records.len());
        for r in records {
            let li = r.lookup_list_index() as usize;
            let Some(&routine) = self.lookups.get(li) else {
                return Err(format!("Lookups unparsed out of order: unparse {li} first!").into());
            };
            let name = self.ff.arena[routine].name.clone();
            lookups.push((r.sequence_index() as u32, Ref { routine, name }));
        }
        // by position, in the order of the records at each position
        lookups.sort_by_key(|(position, _)| *position);
        if lookups
            .last()
            .is_some_and(|(position, _)| *position as usize >= n_inputs)
        {
            return Err(format!(
                "a contextual rule in lookup {} applies a lookup beyond its input sequence",
                self.current_lookup
            )
            .into());
        }
        Ok((lookups, note))
    }

    fn chain_rule(
        &self,
        input: Slots,
        precontext: Slots,
        postcontext: Slots,
        records: &[SequenceLookupRecord],
    ) -> Result<Rule, Error> {
        let (lookups, note) = self.unparse_lookups(records, input.len())?;
        Ok(self.rule(RuleKind::Chaining {
            input,
            precontext,
            postcontext,
            lookups,
            note,
            gpos: self.table == "GPOS",
        }))
    }

    fn contextual(&mut self, subs: Vec<SequenceContext>) -> Result<Routine, Error> {
        let mut b = self.start(&format!("Contextual{}", self.table))?;
        for sub in subs {
            match &sub {
                SequenceContext::Format1(t) => {
                    let cov = self.coverage(&t.coverage()?)?;
                    for (ruleset, first) in t.seq_rule_sets().iter().zip(cov) {
                        let ruleset = ruleset.ok_or("null SubRuleSet")??;
                        for rule in all(ruleset.seq_rules().iter())? {
                            let start = self.ff.mark();
                            self.ff.slots.push(Slot::One(first));
                            self.push_each(rule.input_sequence());
                            let input = self.ff.since(start);
                            let records = rule.seq_lookup_records();
                            let r = self.chain_rule(input, NONE, NONE, records)?;
                            b.rules.push(r);
                        }
                    }
                }
                SequenceContext::Format2(t) => {
                    let cov: FxHashSet<G> = self.coverage(&t.coverage()?)?.into_iter().collect();
                    let inputs = self.classes(t.class_def())?;
                    for (class_id, ruleset) in t.class_seq_rule_sets().iter().enumerate() {
                        let Some(ruleset) = ruleset else { continue };
                        let ruleset = ruleset?;
                        let inputclass = self.input_class(&inputs, class_id, &cov);
                        for rule in all(ruleset.class_seq_rules().iter())? {
                            let start = self.ff.mark();
                            self.ff.slots.push(inputclass.clone());
                            self.push_classes(Some(&inputs), rule.input_sequence())?;
                            let input = self.ff.since(start);
                            let records = rule.seq_lookup_records();
                            let r = self.chain_rule(input, NONE, NONE, records)?;
                            b.rules.push(r);
                        }
                    }
                }
                SequenceContext::Format3(t) => {
                    let input = self.coverage_slots(t.coverages().iter())?;
                    let r = self.chain_rule(input, NONE, NONE, t.seq_lookup_records())?;
                    b.rules.push(r);
                }
                _ => return Err("unsupported SequenceContext format".into()),
            }
        }
        Ok(b)
    }

    fn chained_contextual(&mut self, subs: Vec<ChainedSequenceContext>) -> Result<Routine, Error> {
        let mut b = self.start(&format!("ChainedContextual{}", self.table))?;
        for sub in subs {
            match &sub {
                ChainedSequenceContext::Format1(t) => {
                    let cov = self.coverage(&t.coverage()?)?;
                    for (ruleset, first) in t.chained_seq_rule_sets().iter().zip(cov) {
                        let ruleset = ruleset.ok_or("null ChainSubRuleSet")??;
                        for rule in all(ruleset.chained_seq_rules().iter())? {
                            let start = self.ff.mark();
                            self.ff.slots.push(Slot::One(first));
                            self.push_each(rule.input_sequence());
                            let input = self.ff.since(start);
                            let prefix = self.names_of(rule.backtrack_sequence());
                            self.ff.slots_mut(prefix).reverse();
                            let suffix = self.names_of(rule.lookahead_sequence());
                            let r =
                                self.chain_rule(input, prefix, suffix, rule.seq_lookup_records())?;
                            b.rules.push(r);
                        }
                    }
                }
                ChainedSequenceContext::Format2(t) => {
                    let backtrack = if t.backtrack_class_def_offset().is_null() {
                        None
                    } else {
                        Some(self.classes(t.backtrack_class_def())?)
                    };
                    let lookahead = if t.lookahead_class_def_offset().is_null() {
                        None
                    } else {
                        Some(self.classes(t.lookahead_class_def())?)
                    };
                    let inputs = self.classes(t.input_class_def())?;
                    let cov: FxHashSet<G> = self.coverage(&t.coverage()?)?.into_iter().collect();
                    for (class_id, ruleset) in t.chained_class_seq_rule_sets().iter().enumerate() {
                        let Some(ruleset) = ruleset else { continue };
                        let ruleset = ruleset?;
                        let inputclass = self.input_class(&inputs, class_id, &cov);
                        for rule in all(ruleset.chained_class_seq_rules().iter())? {
                            let start = self.ff.mark();
                            self.push_classes(backtrack.as_ref(), rule.backtrack_sequence())?;
                            let prefix = self.ff.since(start);
                            self.ff.slots_mut(prefix).reverse();
                            let start = self.ff.mark();
                            self.push_classes(lookahead.as_ref(), rule.lookahead_sequence())?;
                            let suffix = self.ff.since(start);
                            let start = self.ff.mark();
                            self.ff.slots.push(inputclass.clone());
                            self.push_classes(Some(&inputs), rule.input_sequence())?;
                            let input = self.ff.since(start);
                            let r =
                                self.chain_rule(input, prefix, suffix, rule.seq_lookup_records())?;
                            b.rules.push(r);
                        }
                    }
                }
                ChainedSequenceContext::Format3(t) => {
                    let prefix = self.reversed_coverage_slots(t.backtrack_coverages().iter())?;
                    let suffix = self.coverage_slots(t.lookahead_coverages().iter())?;
                    let input = self.coverage_slots(t.input_coverages().iter())?;
                    let r = self.chain_rule(input, prefix, suffix, t.seq_lookup_records())?;
                    b.rules.push(r);
                }
                _ => return Err("unsupported ChainedSequenceContext format".into()),
            }
        }
        Ok(b)
    }
}
