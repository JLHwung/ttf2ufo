//! fontFeatures' data model (`fontFeatures/__init__.py`), reduced to what the
//! binary unparser produces.
//!
//! Python object identity is modelled with indices: routines live in an
//! arena (`FontFeatures::arena`) and `FontFeatures::routines` is the ordered
//! list of arena indices that Python keeps in `ff.routines`.
//!
//! fontFeatures works on glyph names. Here a glyph is a number ([`G`]) that
//! [`Syms`] turns back into its name, so that classes of thousands of glyphs
//! are compared, hashed, sorted and shared without touching a string.

use std::rc::Rc;

use indexmap::IndexMap;

use crate::fx::FxIndexMap;
use crate::names::GlyphOrder;
pub(crate) use crate::syms::{G, Syms};

/// One glyph-stream position: a list of glyphs. Lists are shared: a class of
/// a contextual lookup is one list, however many rules use it.
#[derive(Clone, Debug)]
pub enum Slot {
    One(G),
    Many(Rc<[G]>),
}

impl Slot {
    pub fn new(glyphs: Vec<G>) -> Slot {
        match glyphs[..] {
            [g] => Slot::One(g),
            _ => Slot::Many(glyphs.into()),
        }
    }

    pub fn shared(glyphs: &Rc<[G]>) -> Slot {
        match glyphs[..] {
            [g] => Slot::One(g),
            _ => Slot::Many(glyphs.clone()),
        }
    }

    pub fn glyphs(&self) -> &[G] {
        match self {
            Slot::One(g) => std::slice::from_ref(g),
            Slot::Many(glyphs) => glyphs,
        }
    }

    pub fn len(&self) -> usize {
        match self {
            Slot::One(_) => 1,
            Slot::Many(glyphs) => glyphs.len(),
        }
    }
}

/// A sequence of slots: a range of [`FontFeatures::slots`]. Rules number in
/// the hundreds of thousands, so their slots are not allocated one by one.
#[derive(Clone, Copy, Debug)]
pub struct Slots {
    start: u32,
    len: u32,
}

impl Slots {
    /// No slots.
    pub const NONE: Slots = Slots { start: 0, len: 0 };

    pub fn len(self) -> usize {
        self.len as usize
    }

    pub fn is_empty(self) -> bool {
        self.len == 0
    }

    pub fn range(self) -> std::ops::Range<usize> {
        self.start as usize..(self.start + self.len) as usize
    }
}

/// A `(script, language)` pair.
pub type LangPair = (String, String);

/// `fontFeatures.RoutineReference` as used inside chaining rules. The name
/// is captured when the reference is created (and filled in by `resolve`
/// when empty), so it can go stale if the routine is renamed later.
#[derive(Clone, Debug)]
pub struct Ref {
    pub routine: usize,
    pub name: Rc<str>,
}

/// `fontFeatures.RoutineReference` as stored in `ff.features`.
#[derive(Clone, Debug)]
pub struct FeatRef {
    pub routine: usize,
    pub languages: Vec<LangPair>,
}

/// `fontFeatures.ValueRecord` as built by `GPOSUnparser.makeValueRecord`
/// (zero values are stored as `None`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ValueRecord {
    pub x_placement: Option<i32>,
    pub y_placement: Option<i32>,
    pub x_advance: Option<i32>,
    pub y_advance: Option<i32>,
}

impl ValueRecord {
    /// `ValueRecord.__bool__`
    pub fn truthy(&self) -> bool {
        self.x_placement.is_some()
            || self.y_placement.is_some()
            || self.x_advance.is_some()
            || self.y_advance.is_some()
    }
}

#[derive(Clone, Debug)]
pub struct Attachment {
    pub base_name: String,
    pub fullname: String,
    pub bases: FxIndexMap<G, (i32, i32)>,
    pub marks: FxIndexMap<G, (i32, i32)>,
    pub force_markmark: bool,
}

/// Glyphs and their anchor positions.
pub type Anchors = FxIndexMap<G, (i32, i32)>;

/// A ligature component's anchors: (mark class index, position).
pub type ComponentAnchors = Vec<(usize, (i32, i32))>;

/// A mark-to-ligature subtable (fontFeatures has no rule for it, and writes
/// nothing): one mark class per mark class of the subtable, and for each
/// ligature, per component, the anchor of each class that has one.
#[derive(Clone, Debug)]
pub struct LigatureAttachment {
    /// (mark class name, marks and their anchors)
    pub classes: Vec<(String, Anchors)>,
    /// (ligature, per component: (class index, anchor))
    pub ligatures: Vec<(G, Vec<ComponentAnchors>)>,
}

impl Attachment {
    pub fn is_cursive(&self) -> bool {
        self.base_name == "cursive_entry" || self.base_name == "entry"
    }
}

#[derive(Clone, Debug)]
pub enum RuleKind {
    Substitution {
        input: Slots,
        replacement: Slots,
        precontext: Slots,
        postcontext: Slots,
        reverse: bool,
        force_alt: bool,
    },
    /// One or two glyph slots, each with its value record. The slots are
    /// sorted by name, as `asFea` writes them.
    Positioning {
        glyphs: Slots,
        valuerecords: [ValueRecord; 2],
    },
    Attachment(Box<Attachment>),
    LigatureAttachment(Box<LigatureAttachment>),
    Chaining {
        input: Slots,
        precontext: Slots,
        postcontext: Slots,
        /// The lookups the rule calls, each with the input position it is
        /// called at, in the order of the positions. fontFeatures has a list
        /// of lookups, or `None`, per input position.
        lookups: Vec<(u32, Ref)>,
        note: Option<Box<str>>,
        /// Whether the rule comes from GPOS, which decides `pos` or `sub`.
        /// fontFeatures takes the stage from the first lookup the rule
        /// calls, which an `ignore` rule hasn't, and which is unknown for a
        /// called lookup that starts with an `ignore` rule.
        gpos: bool,
    },
}

#[derive(Clone, Debug)]
pub struct Rule {
    pub kind: RuleKind,
    /// `rule.address`: the lookup index, or `None`.
    pub address: Option<usize>,
}

impl Rule {
    /// `type(rule).__name__`
    pub fn type_name(&self) -> &'static str {
        match self.kind {
            RuleKind::Substitution { .. } => "Substitution",
            RuleKind::Positioning { .. } => "Positioning",
            RuleKind::Attachment(_) => "Attachment",
            RuleKind::LigatureAttachment(_) => "LigatureAttachment",
            RuleKind::Chaining { .. } => "Chaining",
        }
    }

    pub fn is_chaining(&self) -> bool {
        matches!(self.kind, RuleKind::Chaining { .. })
    }

    /// `fontFeatures.feaLib.Routine.lookup_type`
    pub fn fea_lookup_type(&self, slots: &[Slot]) -> u32 {
        match &self.kind {
            RuleKind::Substitution { .. } => sub_lookup_type(self, slots).unwrap_or(0),
            RuleKind::Positioning { glyphs, .. } => pos_lookup_type(*glyphs),
            RuleKind::Attachment(a) => a.is_cursive() as u32,
            RuleKind::LigatureAttachment(_) => 0,
            RuleKind::Chaining { .. } => 1,
        }
    }
}

/// `fontFeatures.ttLib.Substitution.lookup_type`. The unparser never
/// produces substitutions with chained lookups, and its only rules with
/// context are reverse ones, so `forFea` makes no difference here.
pub fn sub_lookup_type(rule: &Rule, slots: &[Slot]) -> Option<u32> {
    let RuleKind::Substitution {
        input,
        replacement,
        precontext,
        postcontext,
        reverse,
        force_alt,
    } = &rule.kind
    else {
        return None;
    };
    if *reverse {
        return Some(8);
    }
    if replacement.is_empty() {
        return Some(2);
    }
    if !precontext.is_empty() || !postcontext.is_empty() {
        return Some(6);
    }
    if input.len() == 1 && replacement.len() == 1 {
        let first = |s: Slots| slots[s.range()][0].len();
        if *force_alt || (first(*input) == 1 && first(*replacement) > 1) {
            return Some(3);
        }
        return Some(1);
    }
    if input.len() > 1 && replacement.len() == 1 {
        return Some(4);
    }
    if input.len() > 1 && replacement.len() > 1 {
        return Some(9);
    }
    if replacement.len() > 1 {
        return Some(2);
    }
    None
}

/// `fontFeatures.ttLib.Positioning.lookup_type` (the unparser never adds
/// context to positioning rules).
pub fn pos_lookup_type(glyphs: Slots) -> u32 {
    match glyphs.len() {
        1 => 1,
        2 => 2,
        _ => 8,
    }
}

#[derive(Clone, Debug, Default)]
pub struct Routine {
    pub name: Rc<str>,
    pub rules: Vec<Rule>,
    pub flags: u16,
    pub languages: Vec<LangPair>,
    pub mark_filtering_set: Option<Rc<[G]>>,
    pub mark_attachment_set: Option<Rc<[G]>>,
    pub usecount: i64,
    /// The named classes (by index) that stand for the two sets in the
    /// routine's `lookupflag` statement.
    pub mark_filtering_set_as_class: Option<usize>,
    pub mark_attachment_set_as_class: Option<usize>,
    /// `routine.address` from the font's `Debg` table, already joined as
    /// `" ".join(str(x) for x in address)`.
    pub address: Option<String>,
}

pub struct FontFeatures<'a> {
    pub syms: Syms<'a>,
    /// The slots of every rule; see [`Slots`].
    pub slots: Vec<Slot>,
    /// Every routine ever created.
    pub arena: Vec<Routine>,
    /// `ff.routines`: arena indices, in order.
    pub routines: Vec<usize>,
    /// `ff.features`: feature tag -> references, in insertion order.
    pub features: IndexMap<String, Vec<FeatRef>>,
    /// `ff.glyphclasses`: glyph -> GDEF category, from `GDEFUnparser`.
    pub glyphclasses: Vec<(G, &'static str)>,
    /// GDEF ligature carets, in LigCaretList order (fontFeatures leaves
    /// them out).
    pub lig_carets: Vec<(G, LigCaret)>,
    /// Feature parameters by feature tag, from the first feature record of
    /// the tag that has them (fontFeatures leaves them out).
    pub feature_params: IndexMap<String, FeatureParams>,
    /// The BASE table's axes, as FEA can write them.
    pub base_axes: Vec<BaseAxis>,
    /// OS/2 version 5's (usLowerOpticalPointSize, usUpperOpticalPointSize)
    /// in twips, which fontinfo.plist has no field for.
    pub optical_size: Option<(u16, u16)>,
}

/// A BASE axis as feaLib's `BaseAxis` holds it.
#[derive(Clone, Debug, Default)]
pub struct BaseAxis {
    pub vertical: bool,
    /// BaseTagList
    pub tags: Vec<String>,
    /// BaseScriptList: (script, default baseline tag, a coordinate per tag)
    pub scripts: Vec<(String, String, Vec<i16>)>,
    /// MinMax: (script, language or `dflt`, min, max)
    pub minmax: Vec<(String, String, i16, i16)>,
}

/// A name record as FEA writes it: (platform, encoding, language, escaped
/// string).
pub type FeaName = (u16, u16, u16, String);

/// A feature's FeatureParams table.
#[derive(Clone, Debug)]
pub enum FeatureParams {
    /// `ssXX`: the names of the UINameID.
    StylisticSet(Vec<FeaName>),
    /// `cvXX`: the name blocks that have a name ID (FeatUILabelNameID,
    /// FeatUITooltipTextNameID, SampleTextNameID, then a ParamUILabelNameID
    /// per named parameter), and the characters.
    CharacterVariant {
        blocks: Vec<(&'static str, Vec<FeaName>)>,
        characters: Vec<u32>,
    },
    /// `size`, in decipoints, and the names of the SubfamilyNameID.
    Size {
        design_size: u16,
        subfamily_id: u16,
        range_start: u16,
        range_end: u16,
        menu_names: Vec<FeaName>,
    },
}

/// The carets of one ligature, as FEA can write them: all by position
/// (CaretValue formats 1 and 3, the device table of 3 dropped) or all by
/// contour point (format 2).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LigCaret {
    /// `LigatureCaretByPos`
    ByPos(Vec<i16>),
    /// `LigatureCaretByIndex`
    ByIndex(Vec<u16>),
}

impl<'a> FontFeatures<'a> {
    pub fn new(order: &'a GlyphOrder) -> Self {
        FontFeatures {
            syms: Syms::new(order),
            slots: Vec::new(),
            arena: Vec::new(),
            routines: Vec::new(),
            features: IndexMap::new(),
            glyphclasses: Vec::new(),
            lig_carets: Vec::new(),
            feature_params: IndexMap::new(),
            base_axes: Vec::new(),
            optical_size: None,
        }
    }

    /// Where the next slots go; [`FontFeatures::since`] makes a sequence of
    /// the slots pushed after it.
    pub fn mark(&self) -> u32 {
        self.slots.len() as u32
    }

    pub fn since(&self, start: u32) -> Slots {
        Slots {
            start,
            len: self.slots.len() as u32 - start,
        }
    }

    pub fn slots(&self, slots: Slots) -> &[Slot] {
        &self.slots[slots.range()]
    }

    pub fn slots_mut(&mut self, slots: Slots) -> &mut [Slot] {
        &mut self.slots[slots.range()]
    }

    pub fn new_routine(&mut self, routine: Routine) -> usize {
        self.arena.push(routine);
        self.arena.len() - 1
    }

    pub fn feature_mut(&mut self, tag: &str) -> &mut Vec<FeatRef> {
        if !self.features.contains_key(tag) {
            self.features.insert(tag.to_string(), Vec::new());
        }
        &mut self.features[tag]
    }

    /// `FontFeatures.resolveAllRoutines` / `RoutineReference.resolve`: give
    /// nameless chain references the current name of their routine.
    pub fn resolve_all_routines(&mut self) {
        for i in 0..self.routines.len() {
            let ri = self.routines[i];
            let mut rules = std::mem::take(&mut self.arena[ri].rules);
            for rule in &mut rules {
                if let RuleKind::Chaining { lookups, .. } = &mut rule.kind {
                    for (_, r) in lookups.iter_mut() {
                        if r.name.is_empty() {
                            r.name = self.arena[r.routine].name.clone();
                        }
                    }
                }
            }
            self.arena[ri].rules = rules;
        }
    }
}
