//! Glyph names as numbers.
//!
//! extractor and fontFeatures work on glyph names: they compare them, hash
//! them, sort them and copy them around. Here a name is a number ([`G`]) that
//! [`Syms`] turns back into the name, so that classes of thousands of glyphs
//! are handled without touching a string.

use std::cell::{Cell, OnceCell, RefCell};
use std::collections::HashMap;

use crate::names::GlyphOrder;

/// A glyph name, as a number: equal numbers are equal names. Glyphs of the
/// font are their glyph ID; every other name (a glyph ID beyond the glyph
/// order, a `@class` reference) is numbered after them.
pub(crate) type G = u32;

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

/// Whether `ast.asFea(glyphname)` escapes the name: it is a keyword.
fn is_fea_keyword(name: &str) -> bool {
    // no keyword starts with `@`, as class references do
    !name.starts_with('@') && FEA_KEYWORDS.contains(&name.to_lowercase().as_str())
}

/// The first eight bytes of a name, as a number that orders like the name.
fn prefix(name: &str) -> u64 {
    let bytes = name.as_bytes();
    let mut head = [0u8; 8];
    let n = bytes.len().min(8);
    head[..n].copy_from_slice(&bytes[..n]);
    u64::from_be_bytes(head)
}

/// The names behind the [`G`] numbers.
pub(crate) struct Syms<'a> {
    order: &'a GlyphOrder,
    /// The number of glyphs in the order.
    n: u32,
    /// With duplicate names in the glyph order, the one glyph ID that stands
    /// for each name; empty otherwise.
    canon: Vec<G>,
    /// Names that are not in the glyph order, numbered from `n`.
    extra: Vec<String>,
    extra_index: HashMap<String, G>,
    /// The position of each glyph of the order when sorted by name, and the
    /// glyphs in that order. Built when enough has been sorted to pay for it.
    rank: OnceCell<(Vec<u32>, Vec<G>)>,
    /// How many glyphs have been sorted by comparing names.
    sorted: Cell<usize>,
    /// Scratch space of [`Syms::sort`], all zeros between calls.
    counts: RefCell<Vec<u32>>,
    /// Per glyph of the order: 0 not checked yet, 1 plain, 2 a keyword.
    /// Made when the first name is written.
    keyword: OnceCell<Vec<Cell<u8>>>,
}

impl<'a> Syms<'a> {
    pub fn new(order: &'a GlyphOrder) -> Self {
        let canon = if order.has_duplicates() {
            order
                .names()
                .iter()
                .map(|name| order.gid(name).expect("a name of the order"))
                .collect()
        } else {
            Vec::new()
        };
        Syms {
            order,
            n: order.len() as u32,
            canon,
            extra: Vec::new(),
            extra_index: HashMap::new(),
            rank: OnceCell::new(),
            sorted: Cell::new(0),
            counts: RefCell::new(Vec::new()),
            keyword: OnceCell::new(),
        }
    }

    /// The number of glyphs in the glyph order.
    pub fn glyph_count(&self) -> u32 {
        self.n
    }

    /// The number of names: every [`G`] is less than this.
    pub fn len(&self) -> usize {
        self.n as usize + self.extra.len()
    }

    /// fontTools' `getGlyphName(gid)`, as a [`G`].
    #[inline]
    pub fn glyph(&mut self, gid: u32) -> G {
        if gid < self.n {
            if self.canon.is_empty() {
                gid
            } else {
                self.canon[gid as usize]
            }
        } else {
            // `glyph%05d`, which a glyph of the font may be called too
            self.intern(&format!("glyph{gid:05}"))
        }
    }

    /// [`Syms::glyph`] on each glyph ID.
    pub fn glyphs(&mut self, mut gids: Vec<u32>) -> Vec<G> {
        if !self.canon.is_empty() || gids.iter().any(|&gid| gid >= self.n) {
            for gid in gids.iter_mut() {
                *gid = self.glyph(*gid);
            }
        }
        gids
    }

    /// The glyph of the order at `gid`, which must be in the order.
    #[inline]
    pub fn in_order(&self, gid: u32) -> G {
        if self.canon.is_empty() {
            gid
        } else {
            self.canon[gid as usize]
        }
    }

    /// The number for any name.
    pub fn intern(&mut self, name: &str) -> G {
        if let Some(gid) = self.order.gid(name) {
            return gid;
        }
        if let Some(&g) = self.extra_index.get(name) {
            return g;
        }
        let g = self.n + self.extra.len() as u32;
        self.extra.push(name.to_string());
        self.extra_index.insert(name.to_string(), g);
        g
    }

    #[inline]
    pub fn name(&self, g: G) -> &str {
        if g < self.n {
            &self.order.names()[g as usize]
        } else {
            &self.extra[(g - self.n) as usize]
        }
    }

    /// Append `ast.asFea(glyphname)`: the name, escaped if it is a keyword.
    #[inline]
    pub fn write(&self, out: &mut String, g: G) {
        let name = self.name(g);
        let checked = self
            .keyword
            .get_or_init(|| vec![Cell::new(0); self.n as usize]);
        let keyword = match checked.get(g as usize) {
            Some(known) => match known.get() {
                0 => {
                    let keyword = is_fea_keyword(name);
                    known.set(1 + keyword as u8);
                    keyword
                }
                state => state == 2,
            },
            None => is_fea_keyword(name),
        };
        if keyword {
            out.push('\\');
        }
        out.push_str(name);
    }

    /// Sort by name, as Python sorts a list of glyph names.
    pub fn sort(&self, glyphs: &mut [G]) {
        if glyphs.len() < 2 {
            return;
        }
        let by_name = |a: &G, b: &G| self.name(*a).cmp(self.name(*b));
        if glyphs.iter().any(|&g| g >= self.n) {
            glyphs.sort_unstable_by(by_name);
            return;
        }
        let n = self.n as usize;
        if self.rank.get().is_none() {
            // Ranking every name costs about as much as sorting that many
            // glyphs by name.
            let sorted = self.sorted.get() + glyphs.len();
            self.sorted.set(sorted);
            if sorted < n {
                glyphs.sort_unstable_by(by_name);
                return;
            }
        }
        let (rank, by_rank) = self.rank.get_or_init(|| self.ranks());
        if glyphs.len() < n / 16 {
            glyphs.sort_unstable_by_key(|&g| rank[g as usize]);
            return;
        }
        // a large part of the font: count the glyphs at each rank
        let mut counts = self.counts.borrow_mut();
        counts.resize(n, 0);
        for &g in glyphs.iter() {
            counts[rank[g as usize] as usize] += 1;
        }
        let mut next = 0;
        for (count, &g) in counts.iter_mut().zip(by_rank) {
            for _ in 0..*count {
                glyphs[next] = g;
                next += 1;
            }
            *count = 0;
        }
    }

    /// Each glyph's position among the names of the order when sorted, and
    /// the glyphs in that order.
    fn ranks(&self) -> (Vec<u32>, Vec<G>) {
        let names = self.order.names();
        // most comparisons are settled by the first bytes, without following
        // the pointers to both names
        let mut keyed: Vec<(u64, u32)> = names
            .iter()
            .enumerate()
            .map(|(gid, name)| (prefix(name), gid as u32))
            .collect();
        keyed.sort_unstable_by(|a, b| {
            a.0.cmp(&b.0)
                .then_with(|| names[a.1 as usize].cmp(&names[b.1 as usize]))
        });
        let mut rank = vec![0; names.len()];
        let mut by_rank = Vec::with_capacity(names.len());
        for (position, &(_, gid)) in keyed.iter().enumerate() {
            rank[gid as usize] = position as u32;
            by_rank.push(gid);
        }
        (rank, by_rank)
    }
}
