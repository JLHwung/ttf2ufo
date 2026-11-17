//! Port of `FontFeatures.asFeaAST()` (fontFeatures/feaLib) together with the
//! `asFea()` serialisation of the fontTools.feaLib.ast nodes it builds.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};

use indexmap::IndexMap;

use super::model::{
    Attachment, FeatRef, FontFeatures, Ref, Routine, Rule, RuleKind, Slot, ValueRecord,
    sub_lookup_type,
};
use crate::Error;

const SHIFT: &str = "    ";

/// `fontTools.feaLib.ast.fea_keywords`
const FEA_KEYWORDS: &[&str] = &[
    "anchor",
    "anchordef",
    "anon",
    "anonymous",
    "by",
    "contour",
    "cursive",
    "device",
    "enum",
    "enumerate",
    "excludedflt",
    "exclude_dflt",
    "feature",
    "from",
    "ignore",
    "ignorebaseglyphs",
    "ignoreligatures",
    "ignoremarks",
    "include",
    "includedflt",
    "include_dflt",
    "language",
    "languagesystem",
    "lookup",
    "lookupflag",
    "mark",
    "markattachmenttype",
    "markclass",
    "nameid",
    "null",
    "parameters",
    "pos",
    "position",
    "required",
    "righttoleft",
    "reversesub",
    "rsub",
    "script",
    "sub",
    "substitute",
    "subtable",
    "table",
    "usemarkfilteringset",
    "useextension",
    "valuerecorddef",
    "base",
    "gdef",
    "head",
    "hhea",
    "name",
    "vhea",
    "vmtx",
];

/// `ast.asFea(glyphname)`: escape glyph names that are keywords.
fn fea_glyph(g: &str) -> String {
    if FEA_KEYWORDS.contains(&g.to_lowercase().as_str()) {
        format!("\\{g}")
    } else {
        g.to_string()
    }
}

/// `GlyphClass(...).asFea()`
fn glyph_class(glyphs: &[String]) -> String {
    let names: Vec<String> = glyphs.iter().map(|g| fea_glyph(g)).collect();
    format!("[{}]", names.join(" "))
}

/// `glyphref` of feaLib/Substitution, Chaining and Attachment: a glyph name
/// for one glyph, an (unsorted) class otherwise.
fn glyphref(g: &[String]) -> String {
    if g.len() == 1 {
        fea_glyph(&g[0])
    } else {
        glyph_class(g)
    }
}

/// `glyphref` of feaLib/Positioning: classes are sorted.
fn glyphref_sorted(g: &[String]) -> String {
    if g.len() == 1 {
        fea_glyph(&g[0])
    } else {
        let mut sorted = g.to_vec();
        sorted.sort();
        glyph_class(&sorted)
    }
}

fn join_refs(slots: &[Slot]) -> String {
    slots
        .iter()
        .map(|s| glyphref(s))
        .collect::<Vec<_>>()
        .join(" ")
}

/// `ast.ValueRecord.asFea()` for a horizontal record without devices.
fn value_record(vr: &ValueRecord) -> String {
    if !vr.truthy() {
        return "<NULL>".to_string();
    }
    if vr.x_placement.is_none() && vr.y_placement.is_none() && vr.y_advance.is_none() {
        // Format A; xAdvance can't be None here since the record is truthy.
        return match vr.x_advance {
            Some(v) => v.to_string(),
            None => "None".to_string(),
        };
    }
    let z = |v: Option<i32>| v.unwrap_or(0);
    format!(
        "<{} {} {} {}>",
        z(vr.x_placement),
        z(vr.y_placement),
        z(vr.x_advance),
        z(vr.y_advance)
    )
}

fn anchor(pos: (i32, i32)) -> String {
    format!("<anchor {} {}>", pos.0, pos.1)
}

/// The subset of fontTools.feaLib.ast nodes whose `asFea` depends on the
/// indent; everything else is pre-rendered text.
enum Stmt {
    Text(String),
    Block(Vec<Stmt>),
    /// `MarkBasePosStatement` / `MarkMarkPosStatement` with one mark.
    MarkPos {
        kind: &'static str,
        glyphs: String,
        anchor: String,
        class: String,
    },
    Lookup {
        name: String,
        body: Vec<Stmt>,
    },
    Feature {
        name: String,
        body: Vec<Stmt>,
    },
}

impl Stmt {
    fn fea(&self, indent: &str) -> String {
        match self {
            Stmt::Text(t) => t.clone(),
            Stmt::Block(stmts) => block_fea(stmts, indent),
            Stmt::MarkPos {
                kind,
                glyphs,
                anchor,
                class,
            } => {
                format!("pos {kind} {glyphs}\n{indent}{SHIFT}{anchor} mark @{class};")
            }
            Stmt::Lookup { name, body } => {
                format!(
                    "lookup {name} {{\n{}{indent}}} {name};\n",
                    block_fea(body, indent)
                )
            }
            Stmt::Feature { name, body } => {
                let name = name.trim();
                format!(
                    "{indent}feature {name} {{\n{}{indent}}} {name};\n",
                    block_fea(body, indent)
                )
            }
        }
    }
}

/// `Block.asFea`
fn block_fea(stmts: &[Stmt], indent: &str) -> String {
    let indent = format!("{indent}{SHIFT}");
    let parts: Vec<String> = stmts.iter().map(|s| s.fea(&indent)).collect();
    format!("{indent}{}\n", parts.join(&format!("\n{indent}")))
}

/// Python's `str.isspace()` for one character (what `\s` matches).
fn py_space(c: char) -> bool {
    c.is_whitespace() || ('\x1c'..='\x1f').contains(&c)
}

/// `re.search(r"\[\s*\]", fea)`
fn has_empty_class(s: &str) -> bool {
    let chars: Vec<char> = s.chars().collect();
    for (i, &c) in chars.iter().enumerate() {
        if c == '[' {
            let mut j = i + 1;
            while j < chars.len() && py_space(chars[j]) {
                j += 1;
            }
            if j < chars.len() && chars[j] == ']' {
                return true;
            }
        }
    }
    false
}

/// `bad_statement_to_comment`
fn bad_statement_to_comment(s: Stmt) -> Stmt {
    let fea = s.fea("");
    if has_empty_class(&fea) {
        Stmt::Text(format!("# {fea}"))
    } else {
        s
    }
}

/// `sortByAnchor`: group glyphs by anchor position, in first-seen order.
fn sort_by_anchor(items: &IndexMap<String, (i32, i32)>) -> IndexMap<(i32, i32), Vec<String>> {
    let mut groups: IndexMap<(i32, i32), Vec<String>> = IndexMap::new();
    for (name, pos) in items {
        groups.entry(*pos).or_default().push(name.clone());
    }
    groups
}

/// State that fontFeatures keeps in `ff.namedClasses`, `ff.scratch`,
/// `ff.symbols` and the module-global counter of feaLib/Routine.py.
#[derive(Default)]
struct FeaState {
    named_classes: Vec<(String, Vec<String>)>,
    named_by_sorted: HashMap<Vec<String>, String>,
    /// `ff.scratch["index"]` (Chaining.gensym)
    scratch_index: usize,
    /// `ff.scratch["mark_classes_done"]`
    mark_classes_done: HashSet<(String, Vec<String>)>,
    /// feaLib/Routine.py's global `counter`. It is per process in Python;
    /// extractufo converts one font per call, so it starts at 0 here.
    routine_counter: usize,
    /// `ff.symbols`
    symbols: HashMap<String, usize>,
}

impl FeaState {
    /// `FontFeatures.getNamedClassFor`
    fn get_named_class_for(&mut self, glyphs: Vec<String>, name: String) -> String {
        let sorted: Cow<[String]> = if glyphs.is_sorted() {
            Cow::Borrowed(&glyphs)
        } else {
            let mut sorted = glyphs.clone();
            // equal strings are indistinguishable, so unstable is fine
            sorted.sort_unstable();
            Cow::Owned(sorted)
        };
        if let Some(k) = self.named_by_sorted.get(sorted.as_ref()) {
            return k.clone();
        }
        self.named_by_sorted
            .insert(sorted.into_owned(), name.clone());
        self.named_classes.push((name.clone(), glyphs));
        name
    }

    /// Chaining.gensym
    fn chain_gensym(&mut self) -> String {
        self.scratch_index += 1;
        self.scratch_index.to_string()
    }

    /// feaLib/Routine.gensym
    fn routine_gensym(&mut self, prefix: &str) -> String {
        self.routine_counter += 1;
        format!("{prefix}{}", self.routine_counter)
    }

    /// `FontFeatures.gensym`
    fn ff_gensym(&mut self, category: &str) -> String {
        let n = self.symbols.entry(category.to_string()).or_insert(0);
        *n += 1;
        format!("{category}{n}")
    }

    /// `replaceLongWithClasses`
    fn replace_long_with_classes(&mut self, slots: &mut [Slot]) {
        for slot in slots.iter_mut() {
            if slot.len() > 5 {
                // the slot is replaced by the class reference below
                let mut sorted = std::mem::take(slot);
                sorted.sort_unstable();
                let name = format!("class{}", self.chain_gensym());
                let classname = self.get_named_class_for(sorted, name);
                *slot = vec![format!("@{classname}")];
            }
        }
    }
}

/// `FontFeatures.partitionRoutine` keyed on `(languages, type(rule),
/// lookup_type(rule))`, with `replaceRoutineWithSplitList`. Rules made by the
/// unparser have no languages, so the key reduces to the type and lookup type.
fn partition_routine(ff: &mut FontFeatures, rid: usize) -> Result<Option<Vec<usize>>, Error> {
    if ff.arena[rid].rules.is_empty() {
        return Ok(None);
    }
    let rules = std::mem::take(&mut ff.arena[rid].rules);
    // The routine without its rules, for the split-off copies.
    let template = ff.arena[rid].clone();
    let mut groups: IndexMap<(&'static str, u32), Vec<Rule>> = IndexMap::new();
    for rule in rules {
        let key = (rule.type_name(), rule.fea_lookup_type());
        groups.entry(key).or_default().push(rule);
    }
    let mut groups = groups.into_values();
    ff.arena[rid].rules = groups.next().unwrap();
    let mut all = vec![rid];
    for rules in groups {
        let copy = Routine {
            rules,
            ..template.clone()
        };
        all.push(ff.new_routine(copy));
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
    let order = ff.routines.clone();
    for r in order {
        for rule in ff.arena[r].rules.iter_mut() {
            let RuleKind::Chaining { lookups, .. } = &mut rule.kind else {
                continue;
            };
            for list in lookups.iter_mut().flatten() {
                let mut i = 0;
                while i < list.len() {
                    if list[i].routine == rid {
                        list.splice(i..i + 1, new_refs.iter().cloned());
                    }
                    i += 1;
                }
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
                for r in lookups.iter().flatten().flatten() {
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
                    for r in lookups.iter().flatten().flatten() {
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

struct Writer<'a> {
    ff: &'a mut FontFeatures,
    st: FeaState,
}

impl Writer<'_> {
    /// `Routine.feaPreamble` (with the rules' preambles)
    fn routine_preamble(&mut self, rid: usize) -> Result<Vec<Stmt>, Error> {
        let mut pre = Vec::new();
        let mut rules = std::mem::take(&mut self.ff.arena[rid].rules);
        for rule in rules.iter_mut() {
            match &mut rule.kind {
                RuleKind::Attachment(att) if !att.is_cursive() => {
                    let mut block = Vec::new();
                    for (pos, glyphs) in sort_by_anchor(&att.marks) {
                        let key = (att.fullname.clone(), glyphs.clone());
                        if !self.st.mark_classes_done.contains(&key) {
                            block.push(Stmt::Text(format!(
                                "markClass {} {} @{};",
                                glyphref(&glyphs),
                                anchor(pos),
                                att.fullname
                            )));
                            self.st.mark_classes_done.insert(key);
                        }
                    }
                    pre.push(Stmt::Block(block));
                }
                RuleKind::Chaining {
                    input,
                    precontext,
                    postcontext,
                    lookups,
                    ..
                } => {
                    self.st.replace_long_with_classes(input);
                    self.st.replace_long_with_classes(precontext);
                    self.st.replace_long_with_classes(postcontext);
                    for r in lookups.iter_mut().flatten().flatten() {
                        if self.ff.arena[r.routine].name.is_empty() {
                            let name = format!("ChainedRoutine{}", self.st.chain_gensym());
                            self.ff.arena[r.routine].name = name;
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
            let name = self.st.routine_gensym("markAttachmentSet");
            let cls = self.st.get_named_class_for(set, name);
            self.ff.arena[rid].mark_attachment_set_as_class = Some(cls);
        }
        if flags & 0x10 != 0 {
            let set = self.ff.arena[rid]
                .mark_filtering_set
                .clone()
                .ok_or("markFilteringSet is None")?;
            let name = self.st.routine_gensym("markFilteringSet");
            let cls = self.st.get_named_class_for(set, name);
            self.ff.arena[rid].mark_filtering_set_as_class = Some(cls);
        }
        Ok(pre)
    }

    /// `Routine.asFeaAST`
    fn routine_ast(&self, rid: usize) -> Result<Stmt, Error> {
        let routine = &self.ff.arena[rid];
        let mut body = Vec::new();
        body.push(Stmt::Text(lookupflag(routine)));
        body.push(Stmt::Text(";".to_string()));
        if let Some(address) = &routine.address {
            body.push(Stmt::Text(format!("# Original source: {address} ")));
        }
        // A routine address is a tuple, never equal to a rule's int address.
        let mut lastaddress: Option<usize> = None;
        for rule in &routine.rules {
            if let Some(a) = rule.address
                && a != 0
                && Some(a) != lastaddress
            {
                body.push(Stmt::Text(format!("# Original source: {a} ")));
                lastaddress = Some(a);
            }
            if let RuleKind::Chaining {
                note: Some(note), ..
            } = &rule.kind
            {
                let lines: Vec<String> = note.split('\n').map(|n| format!("# {n}")).collect();
                body.push(Stmt::Text(lines.join("\n")));
            }
            body.push(bad_statement_to_comment(self.rule_ast(rule)?));
        }
        if routine.name.is_empty() {
            Ok(Stmt::Block(body))
        } else {
            Ok(Stmt::Lookup {
                name: routine.name.clone(),
                body,
            })
        }
    }

    /// `Rule.asFeaAST`
    fn rule_ast(&self, rule: &Rule) -> Result<Stmt, Error> {
        match &rule.kind {
            RuleKind::Substitution { .. } => substitution_ast(rule),
            RuleKind::Positioning {
                glyphs,
                valuerecords,
            } => {
                let refs: Vec<String> = glyphs.iter().map(|g| glyphref_sorted(g)).collect();
                if glyphs.len() == 1 {
                    // SinglePosStatement without context
                    Ok(Stmt::Text(format!(
                        "pos {} {};",
                        refs[0],
                        value_record(&valuerecords[0])
                    )))
                } else if glyphs.len() == 2 {
                    // PairPosStatement
                    if valuerecords[1].truthy() {
                        Ok(Stmt::Text(format!(
                            "pos {} {} {} {};",
                            refs[0],
                            value_record(&valuerecords[0]),
                            refs[1],
                            value_record(&valuerecords[1])
                        )))
                    } else {
                        Ok(Stmt::Text(format!(
                            "pos {} {} {};",
                            refs[0],
                            refs[1],
                            value_record(&valuerecords[0])
                        )))
                    }
                } else {
                    Err("positioning rule with more than two glyphs".into())
                }
            }
            RuleKind::Attachment(att) => self.attachment_ast(att),
            RuleKind::Chaining {
                input,
                precontext,
                postcontext,
                lookups,
                gpos,
                ..
            } => {
                let verb = if *gpos { "pos" } else { "sub" };
                if lookups.iter().any(|l| l.is_some()) {
                    // ChainContextSubstStatement / ChainContextPosStatement
                    let mut marked = String::new();
                    for (i, g) in input.iter().enumerate() {
                        marked += &glyphref(g);
                        marked += "'";
                        if let Some(Some(list)) = lookups.get(i) {
                            for lu in list {
                                marked += " lookup ";
                                marked += &lu.name;
                            }
                        }
                        if i + 1 < input.len() {
                            marked += " ";
                        }
                    }
                    let res = with_context(precontext, &marked, postcontext);
                    Ok(Stmt::Text(format!("{verb} {res};")))
                } else {
                    // IgnoreSubstStatement, or IgnorePosStatement in a GPOS
                    // lookup, where fontFeatures writes "ignore sub" too
                    let marked: Vec<String> =
                        input.iter().map(|g| format!("{}'", glyphref(g))).collect();
                    let res = with_context(precontext, &marked.join(" "), postcontext);
                    Ok(Stmt::Text(format!("ignore {verb} {res};")))
                }
            }
        }
    }

    /// `Attachment.asFeaAST`
    fn attachment_ast(&self, att: &Attachment) -> Result<Stmt, Error> {
        let mut block = Vec::new();
        if !att.is_cursive() && att.marks.is_empty() {
            // a mark class without marks: its mark class is never defined
            // (no markClass statement), so referencing it can't compile
            return Ok(Stmt::Block(block));
        }
        if att.is_cursive() {
            // Python iterates `set(bases) | set(marks)`, whose order depends
            // on PYTHONHASHSEED; entries then exits-only glyphs are used here.
            let mut glyphs: Vec<&String> = att.bases.keys().collect();
            for g in att.marks.keys() {
                if !att.bases.contains_key(g) {
                    glyphs.push(g);
                }
            }
            for g in glyphs {
                let entry = att
                    .bases
                    .get(g)
                    .map(|p| anchor(*p))
                    .unwrap_or_else(|| "<anchor NULL>".into());
                let exit = att
                    .marks
                    .get(g)
                    .map(|p| anchor(*p))
                    .unwrap_or_else(|| "<anchor NULL>".into());
                block.push(Stmt::Text(format!(
                    "pos cursive {} {} {};",
                    glyphref(std::slice::from_ref(g)),
                    entry,
                    exit
                )));
            }
        } else {
            for (pos, glyphs) in sort_by_anchor(&att.bases) {
                // The lookup type decides, not the base glyph's GDEF class:
                // fontFeatures writes `pos mark` for a mark glyph in a
                // mark-to-base lookup, which FEA can't mix with `pos base`.
                let kind = if att.force_markmark { "mark" } else { "base" };
                block.push(Stmt::MarkPos {
                    kind,
                    glyphs: glyphref(&glyphs),
                    anchor: anchor(pos),
                    class: att.fullname.clone(),
                });
            }
        }
        Ok(Stmt::Block(block))
    }
}

/// The glyphs of a contextual statement: the precontext, the already
/// rendered marked glyphs (`glyph'`), and the postcontext.
fn with_context(precontext: &[Slot], marked: &str, postcontext: &[Slot]) -> String {
    let mut res = String::new();
    if !precontext.is_empty() {
        res += &join_refs(precontext);
        res += " ";
    }
    res += marked;
    if !postcontext.is_empty() {
        res += " ";
        res += &join_refs(postcontext);
    }
    res
}

/// `LookupFlagStatement.asFea`
fn lookupflag(routine: &Routine) -> String {
    let mut res: Vec<String> = Vec::new();
    let names = [
        "RightToLeft",
        "IgnoreBaseGlyphs",
        "IgnoreLigatures",
        "IgnoreMarks",
    ];
    for (i, name) in names.iter().enumerate() {
        if routine.flags & (1 << i) != 0 {
            res.push(name.to_string());
        }
    }
    if routine.flags & 0xFF00 != 0
        && let Some(c) = &routine.mark_attachment_set_as_class
    {
        res.push(format!("MarkAttachmentType @{c}"));
    }
    if routine.flags & 0x10 != 0
        && let Some(c) = &routine.mark_filtering_set_as_class
    {
        res.push(format!("UseMarkFilteringSet @{c}"));
    }
    if res.is_empty() {
        res.push("0".to_string());
    }
    format!("lookupflag {};", res.join(" "))
}

/// `Substitution.asFeaAST` for the shapes the unparser produces.
fn substitution_ast(rule: &Rule) -> Result<Stmt, Error> {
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
    let lut = sub_lookup_type(rule);
    let has_context = !precontext.is_empty() || !postcontext.is_empty();
    // The "glyph(s)'" part of a statement, with context if any.
    let target = |glyphs: Vec<String>| -> String {
        if has_context {
            let marked: Vec<String> = glyphs.iter().map(|g| format!("{g}'")).collect();
            with_context(precontext, &marked.join(" "), postcontext)
        } else {
            glyphs.join(" ")
        }
    };
    let Some(lut) = lut else {
        return Ok(Stmt::Text(String::new()));
    };
    if replacement.is_empty() {
        // MultipleSubstStatement deleting the glyph
        return Ok(Stmt::Text(format!(
            "sub {} by NULL;",
            target(vec![glyphref(&input[0])])
        )));
    }
    match lut {
        1 => {
            // SingleSubstStatement
            let glyphs: Vec<String> = input.iter().map(|g| glyphref(g)).collect();
            Ok(Stmt::Text(format!(
                "sub {} by {};",
                target(glyphs),
                join_refs(replacement)
            )))
        }
        2 => {
            // is_paired() is false: every input slot has a single glyph.
            Ok(Stmt::Text(format!(
                "sub {} by {};",
                target(vec![glyphref(&input[0])]),
                join_refs(replacement)
            )))
        }
        3 => Ok(Stmt::Text(format!(
            "sub {} from {};",
            target(vec![glyphref(&input[0])]),
            glyph_class(&replacement[0])
        ))),
        4 => {
            // has_classes() is false: every slot has a single glyph.
            let glyphs: Vec<String> = input.iter().map(|g| glyphref(g)).collect();
            Ok(Stmt::Text(format!(
                "sub {} by {};",
                target(glyphs),
                glyphref(&replacement[0])
            )))
        }
        8 => {
            // ReverseChainSingleSubstStatement
            let glyphs: Vec<String> = input.iter().map(|g| glyphref(g)).collect();
            Ok(Stmt::Text(format!(
                "rsub {} by {};",
                target(glyphs),
                glyphref(&replacement[0])
            )))
        }
        other => Err(format!("cannot express GSUB lookup type {other} as a substitution").into()),
    }
}

/// `FontFeatures.asFea()` (`asFeaAST(do_gdef=True).asFea()`).
pub fn as_fea(ff: &mut FontFeatures) -> Result<String, Error> {
    let mut statements: Vec<Stmt> = Vec::new();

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
                statements.push(Stmt::Text(format!("languagesystem {} {};", s, l.trim())));
            }
        }
    }

    // add_gdef: the unparser never fills ff.glyphclasses.
    statements.push(Stmt::Text(
        "table GDEF {\n    GlyphClassDef [], [], [], [];\n} GDEF;\n".to_string(),
    ));

    // Partition routines by rule type.
    for fi in 0..ff.features.len() {
        let mut i = 0;
        while i < ff.features[fi].len() {
            let rid = ff.features[fi][i].routine;
            if let Some(parts) = partition_routine(ff, rid)?
                && !ff.arena[rid].name.is_empty()
                && parts.len() > 1
            {
                for p in parts {
                    let rule = &ff.arena[p].rules[0];
                    let suffix =
                        format!("DFLT_dflt_{}_{}", rule.type_name(), rule.fea_lookup_type());
                    ff.arena[p].name.push_str(&suffix);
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
            w.ff.arena[rid].name = w.st.ff_gensym("Routine_");
        }
        let pre = w.routine_preamble(rid)?;
        if !w.ff.arena[rid].rules.is_empty() {
            statements.extend(pre);
        }
    }

    for (name, glyphs) in &w.st.named_classes {
        statements.push(Stmt::Text(format!("@{name} = {};", glyph_class(glyphs))));
    }

    statements.push(Stmt::Text(String::new()));

    for &rid in &new_routines {
        if !w.ff.arena[rid].rules.is_empty() {
            statements.push(w.routine_ast(rid)?);
        }
    }

    for (tag, refs) in &w.ff.features {
        for r in refs {
            if w.ff.arena[r.routine].rules.is_empty() {
                continue; // no lookup block was written for it
            }
            let mut body = Vec::new();
            // FEA allows no script or language statements in aalt and size
            let languages = r
                .languages
                .first()
                .filter(|_| !matches!(tag.as_str(), "aalt" | "size"));
            if let Some((script, lang)) = languages {
                body.push(Stmt::Text(format!("script {};", script.trim())));
                body.push(Stmt::Text(format!("language {};", lang.trim())));
            }
            let name = &w.ff.arena[r.routine].name;
            if name.is_empty() {
                return Err("a feature references an unnamed routine".into());
            }
            body.push(Stmt::Block(vec![Stmt::Text(format!("lookup {name};"))]));
            statements.push(Stmt::Feature {
                name: tag.clone(),
                body,
            });
        }
    }

    let parts: Vec<String> = statements.iter().map(|s| s.fea("")).collect();
    Ok(parts.join("\n"))
}
