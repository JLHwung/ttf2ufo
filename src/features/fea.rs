//! Port of `FontFeatures.asFeaAST()` (fontFeatures/feaLib) together with the
//! `asFea()` serialisation of the fontTools.feaLib.ast nodes it builds.
//!
//! fontFeatures builds the whole AST and then serialises it. Here each
//! statement is written as soon as it is known, straight into the one output
//! string; [`Block`] and [`Top`] reproduce how `asFea` joins and indents the
//! statements of a block.

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::rc::Rc;

use indexmap::IndexMap;

use super::model::{
    Anchors, Attachment, BaseAxis, FeaName, FeatRef, FeatureParams, FontFeatures, G, LigCaret,
    LigatureAttachment, Ref, Routine, Rule, RuleKind, Slot, Syms, ValueRecord, sub_lookup_type,
};
use crate::Error;
use crate::fx::{FxHashMap, FxIndexMap};

/// The spaces of one level of indentation (feaLib's `SHIFT`).
const SHIFT: usize = 4;

fn pad(out: &mut String, spaces: usize) {
    const SPACES: &str = "                ";
    match SPACES.get(..spaces) {
        Some(pad) => out.push_str(pad),
        None => out.extend(std::iter::repeat_n(' ', spaces)),
    }
}

fn int(out: &mut String, value: impl itoa::Integer) {
    out.push_str(itoa::Buffer::new().format(value));
}

/// The statements of the file: `"\n".join(statements)`.
struct Top {
    first: bool,
}

impl Top {
    /// Call before writing each statement.
    fn statement(&mut self, out: &mut String) {
        if !self.first {
            out.push('\n');
        }
        self.first = false;
    }
}

/// `Block.asFea`: each statement on its own line, indented by `level`
/// levels, and a line break after the last.
struct Block {
    indent: usize,
    empty: bool,
}

impl Block {
    fn new(level: usize) -> Self {
        Block {
            indent: level * SHIFT,
            empty: true,
        }
    }

    /// Call before writing each statement.
    fn statement(&mut self, out: &mut String) {
        if !self.empty {
            out.push('\n');
        }
        pad(out, self.indent);
        self.empty = false;
    }

    fn end(self, out: &mut String) {
        if self.empty {
            pad(out, self.indent);
        }
        out.push('\n');
    }

    /// Writes a `NestedBlock`, such as `featureNames { ... };`, as a
    /// statement of this block; `body` writes its statements.
    fn nested(&mut self, out: &mut String, name: &str, body: impl FnOnce(&mut String, &mut Block)) {
        self.statement(out);
        // feaLib indents the first line twice, as the block it is in
        // indents it too
        pad(out, self.indent);
        out.push_str(name);
        out.push_str(" {\n");
        let mut block = Block {
            indent: self.indent + SHIFT,
            empty: true,
        };
        body(out, &mut block);
        block.end(out);
        pad(out, self.indent);
        out.push_str("};\n");
    }
}

/// `BaseAxis.asFea` at one level of indentation.
fn base_axis_fea(axis: &BaseAxis) -> String {
    let direction = if axis.vertical { "Vert" } else { "Horiz" };
    let scripts: Vec<String> = axis
        .scripts
        .iter()
        .map(|(script, tag, coords)| {
            let coords: Vec<String> = coords.iter().map(i16::to_string).collect();
            format!("{script} {tag} {}", coords.join(" "))
        })
        .collect();
    let minmax: Vec<String> = axis
        .minmax
        .iter()
        .map(|(script, lang, min, max)| {
            format!("\n{direction}Axis.MinMax {script} {lang} {min}, {max};")
        })
        .collect();
    format!(
        "{direction}Axis.BaseTagList {};\n    {direction}Axis.BaseScriptList {};{}",
        axis.tags.join(" "),
        scripts.join(", "),
        minmax.join("\n")
    )
}

/// `name` (or `sizemenuname`) statements for the records of a name ID.
fn name_statements(out: &mut String, block: &mut Block, keyword: &str, names: &[FeaName]) {
    for (platform, encoding, language, string) in names {
        block.statement(out);
        out.push_str(keyword);
        out.push(' ');
        // `NameRecord.asFea`'s `simplify_name_attributes`
        match (platform, encoding, language) {
            (3, 1, 1033) => {}
            (1, 0, 0) => out.push_str("1 "),
            _ => write!(out, "{platform} {encoding} {language} ").unwrap(),
        }
        out.push('"');
        out.push_str(string);
        out.push_str("\";");
    }
}

/// The statements of a feature's parameters, as feaLib's AST writes them;
/// fontFeatures leaves the parameters out.
fn params_statements(out: &mut String, block: &mut Block, params: &FeatureParams) {
    match params {
        FeatureParams::StylisticSet(names) => {
            block.nested(out, "featureNames", |out, block| {
                name_statements(out, block, "name", names)
            });
        }
        FeatureParams::CharacterVariant { blocks, characters } => {
            block.nested(out, "cvParameters", |out, block| {
                for (name, names) in blocks {
                    block.nested(out, name, |out, block| {
                        name_statements(out, block, "name", names)
                    });
                }
                for c in characters {
                    block.statement(out);
                    write!(out, "Character {c:#x};").unwrap();
                }
            });
        }
        FeatureParams::Size {
            design_size,
            subfamily_id,
            range_start,
            range_end,
            menu_names,
        } => {
            // SizeParameters.asFea, on fontTools' values in points
            let points = |d: u16| d as f64 / 10.0;
            block.statement(out);
            write!(out, "parameters {:.1} {subfamily_id}", points(*design_size)).unwrap();
            if *range_start != 0 || *range_end != 0 {
                let decipoints = |d: u16| (points(d) * 10.0).trunc() as i64;
                write!(
                    out,
                    " {} {}",
                    decipoints(*range_start),
                    decipoints(*range_end)
                )
                .unwrap();
            }
            out.push(';');
            name_statements(out, block, "sizemenuname", menu_names);
        }
    }
}

/// Whether feaLib's lexer reads `g` as one glyph name: a name start
/// character, then name characters. FEA can't write other names, such as
/// ones with `;`.
fn fea_expressible(g: &str) -> bool {
    let mut chars = g.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || "_+*:.^~!".contains(c))
        && chars.all(|c| c.is_ascii_alphanumeric() || "_.+*:^~!/-".contains(c))
}

/// `GlyphClass(...).asFea()`
fn glyph_class(out: &mut String, syms: &Syms, glyphs: &[G]) {
    out.push('[');
    for (i, &g) in glyphs.iter().enumerate() {
        if i > 0 {
            out.push(' ');
        }
        syms.write(out, g);
    }
    out.push(']');
}

/// `glyphref` of feaLib/Substitution, Chaining, Attachment and Positioning:
/// a glyph name for one glyph, a class otherwise. (Positioning sorts the
/// class; its slots are sorted when the rule is made.)
fn glyphref(out: &mut String, syms: &Syms, glyphs: &[G]) {
    match glyphs {
        [g] => syms.write(out, *g),
        _ => glyph_class(out, syms, glyphs),
    }
}

fn join_refs(out: &mut String, syms: &Syms, slots: &[Slot]) {
    for (i, slot) in slots.iter().enumerate() {
        if i > 0 {
            out.push(' ');
        }
        glyphref(out, syms, slot.glyphs());
    }
}

/// `ast.ValueRecord.asFea()` for a horizontal record without devices.
fn value_record(out: &mut String, vr: &ValueRecord) {
    if !vr.truthy() {
        out.push_str("<NULL>");
        return;
    }
    if vr.x_placement.is_none() && vr.y_placement.is_none() && vr.y_advance.is_none() {
        // Format A; xAdvance can't be None here since the record is truthy.
        match vr.x_advance {
            Some(v) => int(out, v),
            None => out.push_str("None"),
        }
        return;
    }
    out.push('<');
    for (i, v) in [vr.x_placement, vr.y_placement, vr.x_advance, vr.y_advance]
        .into_iter()
        .enumerate()
    {
        if i > 0 {
            out.push(' ');
        }
        int(out, v.unwrap_or(0));
    }
    out.push('>');
}

fn anchor(out: &mut String, pos: (i32, i32)) {
    out.push_str("<anchor ");
    int(out, pos.0);
    out.push(' ');
    int(out, pos.1);
    out.push('>');
}

/// Python's `str.isspace()` for one character (what `\s` matches).
fn py_space(c: char) -> bool {
    c.is_whitespace() || ('\x1c'..='\x1f').contains(&c)
}

/// `re.search(r"\[\s*\]", fea)`
fn has_empty_class(s: &str) -> bool {
    let mut rest = s;
    while let Some(open) = rest.find('[') {
        rest = &rest[open + 1..];
        match rest.trim_start_matches(py_space).chars().next() {
            Some(']') => return true,
            _ => continue,
        }
    }
    false
}

/// `sortByAnchor`: group glyphs by anchor position, in first-seen order.
fn sort_by_anchor(items: &FxIndexMap<G, (i32, i32)>) -> FxIndexMap<(i32, i32), Vec<G>> {
    let mut groups: FxIndexMap<(i32, i32), Vec<G>> = FxIndexMap::default();
    for (&glyph, pos) in items {
        groups.entry(*pos).or_default().push(glyph);
    }
    groups
}

/// A class of `ff.namedClasses`.
struct NamedClass {
    name: String,
    /// The glyphs, as the class definition lists them.
    glyphs: Rc<[G]>,
    /// `@name`, once a rule has used the class in place of its glyphs.
    reference: Option<G>,
}

/// State that fontFeatures keeps in `ff.namedClasses`, `ff.scratch`,
/// `ff.symbols` and the module-global counter of feaLib/Routine.py.
#[derive(Default)]
struct FeaState {
    named_classes: Vec<NamedClass>,
    /// The classes (as indices) by their glyphs, sorted by name.
    named_by_sorted: HashMap<Vec<G>, usize>,
    /// The class of each glyph list seen so far, by where the list is. Rules
    /// share their lists, so most lists have been seen. The list is kept, so
    /// that nothing else is allocated in its place.
    named_by_list: FxHashMap<*const G, (Rc<[G]>, usize)>,
    /// `ff.scratch["index"]` (Chaining.gensym)
    scratch_index: usize,
    /// `ff.scratch["mark_classes_done"]`
    mark_classes_done: HashSet<(String, Vec<G>)>,
    /// feaLib/Routine.py's global `counter`. It is per process in Python;
    /// extractufo converts one font per call, so it starts at 0 here.
    routine_counter: usize,
    /// `ff.symbols`
    symbols: HashMap<String, usize>,
}

impl FeaState {
    /// `FontFeatures.getNamedClassFor`: the class with these glyphs, in any
    /// order. Without one, they become a class with `name()` as its name,
    /// listing them in this order, or sorted by name for `sort`.
    fn get_named_class_for(
        &mut self,
        syms: &Syms,
        glyphs: &Rc<[G]>,
        sort: bool,
        name: impl FnOnce() -> String,
    ) -> usize {
        if let Some((_, class)) = self.named_by_list.get(&glyphs.as_ptr()) {
            return *class;
        }
        let mut sorted = glyphs.to_vec();
        syms.sort(&mut sorted);
        let class = match self.named_by_sorted.get(&sorted) {
            Some(class) => *class,
            None => {
                let class = self.named_classes.len();
                self.named_classes.push(NamedClass {
                    name: name(),
                    glyphs: if sort {
                        sorted.as_slice().into()
                    } else {
                        glyphs.clone()
                    },
                    reference: None,
                });
                self.named_by_sorted.insert(sorted, class);
                class
            }
        };
        self.named_by_list
            .insert(glyphs.as_ptr(), (glyphs.clone(), class));
        class
    }

    /// Chaining.gensym
    fn chain_gensym(&mut self) -> usize {
        self.scratch_index += 1;
        self.scratch_index
    }

    /// feaLib/Routine.gensym
    fn routine_gensym(&mut self) -> usize {
        self.routine_counter += 1;
        self.routine_counter
    }

    /// `FontFeatures.gensym`
    fn ff_gensym(&mut self, category: &str) -> String {
        let n = self.symbols.entry(category.to_string()).or_insert(0);
        *n += 1;
        format!("{category}{n}")
    }

    /// `replaceLongWithClasses`
    fn replace_long_with_classes(&mut self, syms: &mut Syms, slots: &mut [Slot]) {
        for slot in slots.iter_mut() {
            let Slot::Many(glyphs) = slot else { continue };
            if glyphs.len() > 5 {
                // the name is taken even if the glyphs already have a class
                let n = self.chain_gensym();
                let class = self.get_named_class_for(syms, glyphs, true, || format!("class{n}"));
                let class = &mut self.named_classes[class];
                let reference = *class
                    .reference
                    .get_or_insert_with(|| syms.intern(&format!("@{}", class.name)));
                *slot = Slot::One(reference);
            }
        }
    }
}

/// `FontFeatures.partitionRoutine` keyed on `(languages, type(rule),
/// lookup_type(rule))`, with `replaceRoutineWithSplitList`. Rules made by the
/// unparser have no languages, so the key reduces to the type and lookup type.
///
/// `chaining` tells, per routine of the arena, whether it has chaining rules.
fn partition_routine(
    ff: &mut FontFeatures,
    chaining: &mut Vec<bool>,
    rid: usize,
) -> Result<Option<Vec<usize>>, Error> {
    if ff.arena[rid].rules.is_empty() {
        return Ok(None);
    }
    let rules = std::mem::take(&mut ff.arena[rid].rules);
    let key = |rule: &Rule| (rule.type_name(), rule.fea_lookup_type(&ff.slots));
    let first = key(&rules[0]);
    let mut all = vec![rid];
    if rules.iter().all(|rule| key(rule) == first) {
        // one kind of rule, as in most routines: nothing to split
        ff.arena[rid].rules = rules;
    } else {
        // The routine without its rules, for the split-off copies.
        let template = ff.arena[rid].clone();
        let mut groups: IndexMap<(&'static str, u32), Vec<Rule>> = IndexMap::new();
        for rule in rules {
            groups.entry(key(&rule)).or_default().push(rule);
        }
        let mut groups = groups.into_values();
        ff.arena[rid].rules = groups.next().unwrap();
        for rules in groups {
            let copy = Routine {
                rules,
                ..template.clone()
            };
            all.push(ff.new_routine(copy));
        }
    }
    chaining.resize(ff.arena.len(), false);
    for &r in &all {
        chaining[r] = ff.arena[r].rules[0].is_chaining();
    }

    // replaceRoutineWithSplitList
    let index = ff
        .routines
        .iter()
        .position(|&r| r == rid)
        .ok_or("routine is not in the routine list")?;
    ff.routines.splice(index..index + 1, all.iter().copied());
    let new_refs: Vec<Ref> = all
        .iter()
        .map(|&r| Ref {
            routine: r,
            name: ff.arena[r].name.clone(),
        })
        .collect();
    for i in 0..ff.routines.len() {
        let r = ff.routines[i];
        if !chaining[r] {
            continue;
        }
        for rule in ff.arena[r].rules.iter_mut() {
            let RuleKind::Chaining { lookups, .. } = &mut rule.kind else {
                continue;
            };
            let mut i = 0;
            while i < lookups.len() {
                if lookups[i].1.routine == rid {
                    let position = lookups[i].0;
                    lookups.splice(i..i + 1, new_refs.iter().map(|new| (position, new.clone())));
                }
                i += 1;
            }
        }
    }
    for (_, list) in ff.features.iter_mut() {
        let mut i = 0;
        while i < list.len() {
            if list[i].routine == rid {
                list.splice(
                    i..i + 1,
                    all.iter().map(|&r| FeatRef {
                        routine: r,
                        languages: Vec::new(),
                    }),
                );
            }
            i += 1;
        }
    }
    Ok(Some(all))
}

/// Put every routine a chaining rule references before that routine, as
/// feaLib needs: a depth-first pass over `order`, which keeps an order that
/// is already right unchanged. fontFeatures' `reorderAndResolve` can leave a
/// referenced lookup after its user.
fn references_first(ff: &FontFeatures, order: Vec<usize>) -> Vec<usize> {
    fn visit(
        ff: &FontFeatures,
        rid: usize,
        present: &HashSet<usize>,
        seen: &mut HashSet<usize>,
        out: &mut Vec<usize>,
    ) {
        if !seen.insert(rid) {
            return;
        }
        for rule in &ff.arena[rid].rules {
            if let RuleKind::Chaining { lookups, .. } = &rule.kind {
                for (_, r) in lookups {
                    if present.contains(&r.routine) {
                        visit(ff, r.routine, present, seen, out);
                    }
                }
            }
        }
        out.push(rid);
    }
    let present: HashSet<usize> = order.iter().copied().collect();
    let mut seen = HashSet::new();
    let mut out = Vec::with_capacity(order.len());
    for rid in order {
        visit(ff, rid, &present, &mut seen, &mut out);
    }
    out
}

/// `reorderAndResolve`
fn reorder_and_resolve(ff: &mut FontFeatures) -> Result<Vec<usize>, Error> {
    ff.resolve_all_routines();
    let n = ff.routines.len();
    let mut ordering: Vec<usize> = (0..n).collect();
    let position: HashMap<usize, usize> = ff
        .routines
        .iter()
        .enumerate()
        .map(|(i, &r)| (r, i))
        .collect();
    for ptr in (0..n).rev() {
        let rid = ff.routines[ptr];
        if !ff.arena[rid].rules.iter().any(|r| r.is_chaining()) {
            continue;
        }
        let mut later = Vec::new();
        let mut referenced = Vec::new();
        for rule in &ff.arena[rid].rules {
            match &rule.kind {
                RuleKind::Chaining { lookups, .. } => {
                    for (_, r) in lookups {
                        referenced.push(r.routine);
                        let ix = *position
                            .get(&r.routine)
                            .ok_or("chained routine is not in the routine list")?;
                        if ix > ptr {
                            later.push(ix);
                        }
                    }
                }
                RuleKind::Substitution { .. } => {}
                _ => return Err("a routine mixes chaining and positioning rules".into()),
            }
        }
        for r in referenced {
            ff.arena[r].usecount = 999;
        }
        for ix in later {
            let p = ordering.iter().position(|&o| o == ix).unwrap();
            let f = ordering.remove(p);
            ordering.insert(ptr, f);
        }
    }
    Ok(ordering.into_iter().map(|i| ff.routines[i]).collect())
}

struct Writer<'a, 'n> {
    ff: &'a mut FontFeatures<'n>,
    st: FeaState,
}

impl Writer<'_, '_> {
    /// `Routine.feaPreamble` (with the rules' preambles): writes the mark
    /// classes of the routine's rules, a statement per rule.
    fn routine_preamble(
        &mut self,
        out: &mut String,
        top: &mut Top,
        rid: usize,
    ) -> Result<(), Error> {
        let mut rules = std::mem::take(&mut self.ff.arena[rid].rules);
        for rule in rules.iter_mut() {
            match &mut rule.kind {
                RuleKind::Attachment(att) if !att.is_cursive() => {
                    top.statement(out);
                    let mut block = Block::new(1);
                    self.mark_class(out, &mut block, &att.fullname, &att.marks);
                    block.end(out);
                }
                RuleKind::LigatureAttachment(att) => {
                    top.statement(out);
                    let mut block = Block::new(1);
                    for (name, marks) in &att.classes {
                        self.mark_class(out, &mut block, name, marks);
                    }
                    block.end(out);
                }
                RuleKind::Chaining {
                    input,
                    precontext,
                    postcontext,
                    lookups,
                    ..
                } => {
                    for slots in [*input, *precontext, *postcontext] {
                        let FontFeatures {
                            syms, slots: all, ..
                        } = &mut *self.ff;
                        self.st
                            .replace_long_with_classes(syms, &mut all[slots.range()]);
                    }
                    for (_, r) in lookups.iter_mut() {
                        if self.ff.arena[r.routine].name.is_empty() {
                            let name = format!("ChainedRoutine{}", self.st.chain_gensym());
                            self.ff.arena[r.routine].name = name.into();
                        }
                        if r.name.is_empty() {
                            r.name = self.ff.arena[r.routine].name.clone();
                        }
                    }
                }
                _ => {}
            }
        }
        self.ff.arena[rid].rules = rules;

        let flags = self.ff.arena[rid].flags;
        if flags & 0xFF00 != 0 {
            let set = self.ff.arena[rid]
                .mark_attachment_set
                .clone()
                .ok_or("markAttachmentSet is None")?;
            let n = self.st.routine_gensym();
            let name = || format!("markAttachmentSet{n}");
            let class = self
                .st
                .get_named_class_for(&self.ff.syms, &set, false, name);
            self.ff.arena[rid].mark_attachment_set_as_class = Some(class);
        }
        if flags & 0x10 != 0 {
            let set = self.ff.arena[rid]
                .mark_filtering_set
                .clone()
                .ok_or("markFilteringSet is None")?;
            let n = self.st.routine_gensym();
            let name = || format!("markFilteringSet{n}");
            let class = self
                .st
                .get_named_class_for(&self.ff.syms, &set, false, name);
            self.ff.arena[rid].mark_filtering_set_as_class = Some(class);
        }
        Ok(())
    }

    /// The `markClass` statements of a mark class, one per anchor position,
    /// that haven't been written yet.
    fn mark_class(&mut self, out: &mut String, block: &mut Block, name: &str, marks: &Anchors) {
        for (pos, glyphs) in sort_by_anchor(marks) {
            let key = (name.to_string(), glyphs);
            if !self.st.mark_classes_done.contains(&key) {
                block.statement(out);
                out.push_str("markClass ");
                glyphref(out, &self.ff.syms, &key.1);
                out.push(' ');
                anchor(out, pos);
                out.push_str(" @");
                out.push_str(name);
                out.push(';');
                self.st.mark_classes_done.insert(key);
            }
        }
    }

    /// `Routine.asFeaAST`, serialised: a lookup block, or only its
    /// statements for a routine without a name.
    fn routine(&self, out: &mut String, rid: usize) -> Result<(), Error> {
        let routine = &self.ff.arena[rid];
        let named = !routine.name.is_empty();
        if named {
            out.push_str("lookup ");
            out.push_str(&routine.name);
            out.push_str(" {\n");
        }
        let mut block = Block::new(1);
        block.statement(out);
        self.lookupflag(out, routine);
        block.statement(out);
        out.push(';');
        let source = |out: &mut String, block: &mut Block, address: &str| {
            block.statement(out);
            out.push_str("# Original source: ");
            out.push_str(address);
            out.push(' ');
        };
        if let Some(address) = &routine.address {
            source(out, &mut block, address);
        }
        // A routine address is a tuple, never equal to a rule's int address.
        let mut lastaddress: Option<usize> = None;
        for rule in &routine.rules {
            if let Some(a) = rule.address
                && a != 0
                && Some(a) != lastaddress
            {
                source(out, &mut block, itoa::Buffer::new().format(a));
                lastaddress = Some(a);
            }
            if let RuleKind::Chaining {
                note: Some(note), ..
            } = &rule.kind
            {
                block.statement(out);
                for (i, line) in note.split('\n').enumerate() {
                    if i > 0 {
                        out.push('\n');
                    }
                    out.push_str("# ");
                    out.push_str(line);
                }
            }
            block.statement(out);
            // `bad_statement_to_comment`: a statement with an empty glyph
            // class becomes a comment, of the statement as it is at the top
            // level. Its indentation makes no difference to the test.
            let start = out.len();
            self.rule(out, rule, 1)?;
            if has_empty_class(&out[start..]) {
                out.truncate(start);
                out.push_str("# ");
                self.rule(out, rule, 0)?;
            }
        }
        block.end(out);
        if named {
            out.push_str("} ");
            out.push_str(&routine.name);
            out.push_str(";\n");
        }
        Ok(())
    }

    /// `Rule.asFeaAST`, serialised as a statement of a block that is at
    /// `level` levels of indentation.
    fn rule(&self, out: &mut String, rule: &Rule, level: usize) -> Result<(), Error> {
        let syms = &self.ff.syms;
        match &rule.kind {
            RuleKind::Substitution { .. } => self.substitution(out, rule),
            RuleKind::Positioning {
                glyphs,
                valuerecords,
            } => {
                out.push_str("pos ");
                match self.ff.slots(*glyphs) {
                    // SinglePosStatement without context
                    [glyphs] => {
                        glyphref(out, syms, glyphs.glyphs());
                        out.push(' ');
                        value_record(out, &valuerecords[0]);
                    }
                    // PairPosStatement
                    [first, second] => {
                        glyphref(out, syms, first.glyphs());
                        out.push(' ');
                        if valuerecords[1].truthy() {
                            value_record(out, &valuerecords[0]);
                            out.push(' ');
                            glyphref(out, syms, second.glyphs());
                            out.push(' ');
                            value_record(out, &valuerecords[1]);
                        } else {
                            glyphref(out, syms, second.glyphs());
                            out.push(' ');
                            value_record(out, &valuerecords[0]);
                        }
                    }
                    _ => return Err("positioning rule with more than two glyphs".into()),
                }
                out.push(';');
                Ok(())
            }
            RuleKind::Attachment(att) => {
                self.attachment(out, att, level);
                Ok(())
            }
            RuleKind::LigatureAttachment(att) => {
                self.ligature_attachment(out, att, level);
                Ok(())
            }
            RuleKind::Chaining {
                input,
                precontext,
                postcontext,
                lookups,
                gpos,
                ..
            } => {
                // ChainContextSubstStatement / ChainContextPosStatement, or
                // without lookups IgnoreSubstStatement / IgnorePosStatement
                // (in a GPOS lookup fontFeatures writes "ignore sub" too)
                if lookups.is_empty() {
                    out.push_str("ignore ");
                }
                out.push_str(if *gpos { "pos " } else { "sub " });
                let precontext = self.ff.slots(*precontext);
                if !precontext.is_empty() {
                    join_refs(out, syms, precontext);
                    out.push(' ');
                }
                let mut lookups = lookups.iter().peekable();
                for (i, slot) in self.ff.slots(*input).iter().enumerate() {
                    if i > 0 {
                        out.push(' ');
                    }
                    glyphref(out, syms, slot.glyphs());
                    out.push('\'');
                    while let Some((_, lookup)) =
                        lookups.next_if(|(position, _)| *position as usize == i)
                    {
                        out.push_str(" lookup ");
                        out.push_str(&lookup.name);
                    }
                }
                let postcontext = self.ff.slots(*postcontext);
                if !postcontext.is_empty() {
                    out.push(' ');
                    join_refs(out, syms, postcontext);
                }
                out.push(';');
                Ok(())
            }
        }
    }

    /// `Attachment.asFeaAST`, serialised: a block of statements.
    fn attachment(&self, out: &mut String, att: &Attachment, level: usize) {
        let syms = &self.ff.syms;
        let mut block = Block::new(level + 1);
        if att.is_cursive() {
            // Python iterates `set(bases) | set(marks)`, whose order depends
            // on PYTHONHASHSEED; entries then exits-only glyphs are used here.
            let exits_only = att.marks.keys().filter(|g| !att.bases.contains_key(*g));
            for g in att.bases.keys().chain(exits_only) {
                block.statement(out);
                out.push_str("pos cursive ");
                syms.write(out, *g);
                for side in [&att.bases, &att.marks] {
                    out.push(' ');
                    match side.get(g) {
                        Some(pos) => anchor(out, *pos),
                        None => out.push_str("<anchor NULL>"),
                    }
                }
                out.push(';');
            }
        } else if !att.marks.is_empty() {
            // (a mark class without marks is never defined, as there is no
            // markClass statement for it, so referencing it can't compile)
            for (pos, glyphs) in sort_by_anchor(&att.bases) {
                // MarkBasePosStatement / MarkMarkPosStatement with one mark.
                // The lookup type decides, not the base glyph's GDEF class:
                // fontFeatures writes `pos mark` for a mark glyph in a
                // mark-to-base lookup, which FEA can't mix with `pos base`.
                block.statement(out);
                out.push_str(if att.force_markmark {
                    "pos mark "
                } else {
                    "pos base "
                });
                glyphref(out, syms, &glyphs);
                out.push('\n');
                pad(out, (level + 2) * SHIFT);
                anchor(out, pos);
                out.push_str(" mark @");
                out.push_str(&att.fullname);
                out.push(';');
            }
        }
        block.end(out);
    }

    /// A mark-to-ligature rule, serialised: a `pos ligature` statement
    /// (feaLib's `MarkLigPosStatement`) per ligature, as feaLib keeps only
    /// one per glyph. Each component has its anchors with their mark
    /// classes, or `<anchor NULL>`; anchors of a mark class without marks,
    /// which is never defined, are left out.
    fn ligature_attachment(&self, out: &mut String, att: &LigatureAttachment, level: usize) {
        let syms = &self.ff.syms;
        let mut block = Block::new(level + 1);
        for (glyph, components) in &att.ligatures {
            block.statement(out);
            out.push_str("pos ligature ");
            syms.write(out, *glyph);
            for (i, anchors) in components.iter().enumerate() {
                if i > 0 {
                    out.push('\n');
                    pad(out, (level + 2) * SHIFT);
                    out.push_str("ligComponent");
                }
                let mut none = true;
                for (class, pos) in anchors {
                    let (name, marks) = &att.classes[*class];
                    if marks.is_empty() {
                        continue;
                    }
                    none = false;
                    out.push('\n');
                    pad(out, (level + 3) * SHIFT);
                    anchor(out, *pos);
                    out.push_str(" mark @");
                    out.push_str(name);
                }
                if none {
                    out.push('\n');
                    pad(out, (level + 3) * SHIFT);
                    out.push_str("<anchor NULL>");
                }
            }
            out.push(';');
        }
        block.end(out);
    }

    /// `LookupFlagStatement.asFea`
    fn lookupflag(&self, out: &mut String, routine: &Routine) {
        out.push_str("lookupflag");
        let start = out.len();
        let names = [
            "RightToLeft",
            "IgnoreBaseGlyphs",
            "IgnoreLigatures",
            "IgnoreMarks",
        ];
        for (i, name) in names.iter().enumerate() {
            if routine.flags & (1 << i) != 0 {
                out.push(' ');
                out.push_str(name);
            }
        }
        if routine.flags & 0xFF00 != 0
            && let Some(class) = routine.mark_attachment_set_as_class
        {
            out.push_str(" MarkAttachmentType @");
            out.push_str(&self.st.named_classes[class].name);
        }
        if routine.flags & 0x10 != 0
            && let Some(class) = routine.mark_filtering_set_as_class
        {
            out.push_str(" UseMarkFilteringSet @");
            out.push_str(&self.st.named_classes[class].name);
        }
        if out.len() == start {
            out.push_str(" 0");
        }
        out.push(';');
    }

    /// `Substitution.asFeaAST` for the shapes the unparser produces,
    /// serialised.
    fn substitution(&self, out: &mut String, rule: &Rule) -> Result<(), Error> {
        let RuleKind::Substitution {
            input,
            replacement,
            precontext,
            postcontext,
            ..
        } = &rule.kind
        else {
            unreachable!()
        };
        let syms = &self.ff.syms;
        let Some(lut) = sub_lookup_type(rule, &self.ff.slots) else {
            return Ok(());
        };
        let input = self.ff.slots(*input);
        let replacement = self.ff.slots(*replacement);
        let precontext = self.ff.slots(*precontext);
        let postcontext = self.ff.slots(*postcontext);
        // The "glyph(s)'" part of a statement, with context if any.
        let target = |out: &mut String, glyphs: &[Slot]| {
            if precontext.is_empty() && postcontext.is_empty() {
                join_refs(out, syms, glyphs);
                return;
            }
            if !precontext.is_empty() {
                join_refs(out, syms, precontext);
                out.push(' ');
            }
            for (i, slot) in glyphs.iter().enumerate() {
                if i > 0 {
                    out.push(' ');
                }
                glyphref(out, syms, slot.glyphs());
                out.push('\'');
            }
            if !postcontext.is_empty() {
                out.push(' ');
                join_refs(out, syms, postcontext);
            }
        };
        if replacement.is_empty() {
            // MultipleSubstStatement deleting the glyph
            out.push_str("sub ");
            target(out, &input[..1]);
            out.push_str(" by NULL;");
            return Ok(());
        }
        match lut {
            // SingleSubstStatement
            1 => {
                out.push_str("sub ");
                target(out, input);
                out.push_str(" by ");
                join_refs(out, syms, replacement);
            }
            // is_paired() is false: every input slot has a single glyph.
            2 => {
                out.push_str("sub ");
                target(out, &input[..1]);
                out.push_str(" by ");
                join_refs(out, syms, replacement);
            }
            3 => {
                out.push_str("sub ");
                target(out, &input[..1]);
                out.push_str(" from ");
                glyph_class(out, syms, replacement[0].glyphs());
            }
            // has_classes() is false: every slot has a single glyph.
            4 => {
                out.push_str("sub ");
                target(out, input);
                out.push_str(" by ");
                glyphref(out, syms, replacement[0].glyphs());
            }
            // ReverseChainSingleSubstStatement
            8 => {
                out.push_str("rsub ");
                target(out, input);
                out.push_str(" by ");
                glyphref(out, syms, replacement[0].glyphs());
            }
            other => {
                return Err(
                    format!("cannot express GSUB lookup type {other} as a substitution").into(),
                );
            }
        }
        out.push(';');
        Ok(())
    }
}

/// `FontFeatures.asFea()` (`asFeaAST(do_gdef=True).asFea()`).
pub fn as_fea(ff: &mut FontFeatures) -> Result<String, Error> {
    let mut out = String::new();
    let mut top = Top { first: true };

    // add_language_system_statements / hoist_languages
    let mut scripts: IndexMap<String, Vec<String>> = IndexMap::new();
    let mut count = 0;
    for &rid in &ff.routines {
        for (script, lang) in &ff.arena[rid].languages {
            let langs = scripts.entry(script.clone()).or_default();
            if lang == "*" {
                continue;
            }
            if !langs.contains(lang) {
                count += 1;
                langs.push(lang.clone());
            }
        }
    }
    // feaLib requires "languagesystem DFLT dflt", if present, to come first
    if let Some(i) = scripts.get_index_of("DFLT") {
        scripts.move_index(i, 0);
        let langs = &mut scripts[0];
        if let Some(j) = langs.iter().position(|l| l == "dflt") {
            let dflt = langs.remove(j);
            langs.insert(0, dflt);
        }
    }
    if count >= 2 {
        for (s, langs) in &scripts {
            for l in langs {
                top.statement(&mut out);
                out.push_str("languagesystem ");
                out.push_str(s);
                out.push(' ');
                out.push_str(l.trim());
                out.push(';');
            }
        }
    }

    // add_gdef; FEA's order is base, ligature, mark, component
    top.statement(&mut out);
    out.push_str("table GDEF {\n    GlyphClassDef ");
    for (i, category) in ["base", "ligature", "mark", "component"]
        .into_iter()
        .enumerate()
    {
        if i > 0 {
            out.push_str(", ");
        }
        out.push('[');
        let mut first = true;
        for &(glyph, c) in &ff.glyphclasses {
            // a name FEA can't write would make the whole file fail; the
            // glyph keeps its category in public.openTypeCategories
            if c == category && fea_expressible(ff.syms.name(glyph)) {
                if !first {
                    out.push(' ');
                }
                first = false;
                ff.syms.write(&mut out, glyph);
            }
        }
        out.push(']');
    }
    out.push(';');
    // ligature carets, which fontFeatures leaves out
    for (glyph, carets) in &ff.lig_carets {
        if !fea_expressible(ff.syms.name(*glyph)) {
            continue;
        }
        out.push_str("\n    ");
        out.push_str(match carets {
            LigCaret::ByPos(_) => "LigatureCaretByPos ",
            LigCaret::ByIndex(_) => "LigatureCaretByIndex ",
        });
        ff.syms.write(&mut out, *glyph);
        match carets {
            LigCaret::ByPos(values) => {
                for &value in values {
                    out.push(' ');
                    int(&mut out, value);
                }
            }
            LigCaret::ByIndex(values) => {
                for &value in values {
                    out.push(' ');
                    int(&mut out, value);
                }
            }
        }
        out.push(';');
    }
    out.push_str("\n} GDEF;\n");
    // OS/2 version 5's optical size range, which fontinfo.plist can't hold,
    // in twips as the FEA spec has it (feaLib 4.61 reads points:
    // fonttools/fonttools#4446)
    if let Some((lower, upper)) = ff.optical_size {
        top.statement(&mut out);
        write!(
            out,
            "table OS/2 {{\n    LowerOpSize {lower};\n    UpperOpSize {upper};\n}} OS/2;\n"
        )
        .unwrap();
    }
    // the BASE table, which fontFeatures leaves out, as feaLib's BaseAxis
    // writes it (MinMax lines unindented, blank lines between them)
    if !ff.base_axes.is_empty() {
        top.statement(&mut out);
        out.push_str("table BASE {");
        for axis in &ff.base_axes {
            out.push_str("\n    ");
            out.push_str(&base_axis_fea(axis));
        }
        out.push_str("\n} BASE;\n");
    }

    // Partition routines by rule type.
    let mut chaining: Vec<bool> = ff
        .arena
        .iter()
        .map(|routine| routine.rules.iter().any(|rule| rule.is_chaining()))
        .collect();
    for fi in 0..ff.features.len() {
        let mut i = 0;
        while i < ff.features[fi].len() {
            let rid = ff.features[fi][i].routine;
            if let Some(parts) = partition_routine(ff, &mut chaining, rid)?
                && !ff.arena[rid].name.is_empty()
                && parts.len() > 1
            {
                for p in parts {
                    let rule = &ff.arena[p].rules[0];
                    let name = format!(
                        "{}DFLT_dflt_{}_{}",
                        ff.arena[p].name,
                        rule.type_name(),
                        rule.fea_lookup_type(&ff.slots)
                    );
                    ff.arena[p].name = name.into();
                }
            }
            i += 1;
        }
    }

    for &rid in &ff.routines {
        ff.arena[rid].usecount = 0;
    }

    // Split references to routines with several languages.
    for fi in 0..ff.features.len() {
        let mut references = Vec::new();
        for reference in &ff.features[fi] {
            let langs = &ff.arena[reference.routine].languages;
            if langs.len() > 1 {
                for l in langs {
                    references.push(FeatRef {
                        routine: reference.routine,
                        languages: vec![l.clone()],
                    });
                }
            } else {
                references.push(FeatRef {
                    routine: reference.routine,
                    languages: langs.clone(),
                });
            }
        }
        ff.features[fi] = references;
    }

    let new_routines = reorder_and_resolve(ff)?;
    let new_routines = references_first(ff, new_routines);

    let mut w = Writer {
        ff,
        st: FeaState::default(),
    };

    // Preamble
    for &rid in &new_routines {
        if w.ff.arena[rid].name.is_empty() && w.ff.arena[rid].usecount != 1 {
            w.ff.arena[rid].name = w.st.ff_gensym("Routine_").into();
        }
        w.routine_preamble(&mut out, &mut top, rid)?;
    }

    for class in &w.st.named_classes {
        top.statement(&mut out);
        out.push('@');
        out.push_str(&class.name);
        out.push_str(" = ");
        glyph_class(&mut out, &w.ff.syms, &class.glyphs);
        out.push(';');
    }

    // an empty statement
    top.statement(&mut out);

    for &rid in &new_routines {
        if !w.ff.arena[rid].rules.is_empty() {
            top.statement(&mut out);
            w.routine(&mut out, rid)?;
        }
    }

    // feature parameters go first in the first block written for the tag,
    // or in a block of their own at the end
    let mut params = std::mem::take(&mut w.ff.feature_params);
    for (tag, refs) in &w.ff.features {
        for r in refs {
            if w.ff.arena[r.routine].rules.is_empty() {
                continue; // no lookup block was written for it
            }
            let params = params.shift_remove(tag);
            let name = &w.ff.arena[r.routine].name;
            if name.is_empty() {
                return Err("a feature references an unnamed routine".into());
            }
            // FEA allows no script or language statements in aalt and size
            let languages = r
                .languages
                .first()
                .filter(|_| !matches!(tag.as_str(), "aalt" | "size"));
            let tag = tag.trim();
            top.statement(&mut out);
            out.push_str("feature ");
            out.push_str(tag);
            out.push_str(" {\n");
            let mut body = Block::new(1);
            if let Some(params) = &params {
                params_statements(&mut out, &mut body, params);
            }
            if let Some((script, lang)) = languages {
                body.statement(&mut out);
                out.push_str("script ");
                out.push_str(script.trim());
                out.push(';');
                body.statement(&mut out);
                out.push_str("language ");
                out.push_str(lang.trim());
                out.push(';');
            }
            body.statement(&mut out);
            let mut lookups = Block::new(2);
            lookups.statement(&mut out);
            out.push_str("lookup ");
            out.push_str(name);
            out.push(';');
            lookups.end(&mut out);
            body.end(&mut out);
            out.push_str("} ");
            out.push_str(tag);
            out.push_str(";\n");
        }
    }

    for (tag, params) in &params {
        let tag = tag.trim();
        top.statement(&mut out);
        out.push_str("feature ");
        out.push_str(tag);
        out.push_str(" {\n");
        let mut body = Block::new(1);
        params_statements(&mut out, &mut body, params);
        body.end(&mut out);
        out.push_str("} ");
        out.push_str(tag);
        out.push_str(";\n");
    }

    Ok(out)
}
