# ttf2ufo

Extract a UFO from a TrueType font, as
[ufo-extractor](https://github.com/robotools/extractor)'s `extractufo` 0.8.1
does (fontTools 4.61, ufoLib2, fontFeatures 1.9), with some of its bugs fixed
(see [Differences from extractufo](#differences-from-extractufo)).

```sh
ttf2ufo Font.ttf                 # writes Font.ttf.ufo, like extractufo
ttf2ufo Font.ttf Out.ufo
ttf2ufo --update Font.ttf Out.ufo
```

Without `--update` the output must not exist (extractufo refuses too). With
`--update` an existing UFO is updated in place: only files whose content
changed are rewritten, and files the font no longer produces (stale `.glif`
files, a dropped `kerning.plist`) are removed. Unchanged files keep their
mtime, so git does not re-hash them.

Either way the UFO is checked before anything is written, so a font that
extractufo would fail to save leaves the output untouched. `.glif` files are
rendered one at a time while they are written or compared, so the whole
package is never in memory at once.

Set `TTF2UFO_TIMING=1` to print how long each stage takes.

## Install

```sh
cargo install ttf2ufo
```

## Library

The crate is also a library. `ttf2ufo::extract` turns font data into an
in-memory `Ufo`, which `save` writes as a new package and `sync` uses to
update an existing one:

```rust
let ufo = ttf2ufo::extract(&std::fs::read("Font.ttf")?)?;
ufo.save(std::path::Path::new("Font.ttf.ufo"))?;
```

See the API documentation (`cargo doc --open`) for the rest.

## What is extracted

Everything `extractufo` writes for a TrueType font, plus data it leaves out
or gets wrong (see [Differences from extractufo](#differences-from-extractufo)):

- glyphs: outlines (including fontTools' x shift when a glyph's stored `xMin`
  disagrees with its `hmtx` left side bearing), components with their
  `public.objectLibs` flags, `public.truetype.overlap`, unicodes (in
  CPython's set order, as extractor lists them), vertical metrics, GPOS
  anchors (mark-to-base, mark-to-mark, mark-to-ligature and cursive), GDEF
  ligature carets as `caret_` anchors, and per-glyph TrueType instructions
  with fontTools' outline hash;
- `fontinfo.plist` (head, name, OS/2, hhea, vhea, post, gasp), with ufoLib's
  validators applied the way extractor's `RelaxedInfo` does;
- `lib.plist`: glyph order, Unicode variation sequences, GDEF glyph
  categories, the `meta` table, the font-wide TrueType programs (`fpgm`,
  `prep`, `cvt `, `maxp` limits);
- `kerning.plist` and `groups.plist` from GPOS pair positioning (or `kern`);
- `features.fea`, a port of fontFeatures' `unparse(font, do_gdef=True).asFea()`,
  with what fontFeatures leaves out: mark-to-ligature lookups, feature
  parameters, ligature carets, the BASE table and the OS/2 optical size
  range.

## Differences from extractufo

- Mark anchors are kept whatever their anchor format; extractufo drops those
  that aren't format 1, which in variable fonts is all of them
  ([robotools/extractor#80](https://github.com/robotools/extractor/issues/80)).
- A name record that can't be decoded is skipped; extractufo 0.8.1 fails
  ([robotools/extractor#78](https://github.com/robotools/extractor/issues/78)).
  So is one whose string isn't valid in XML, such as one with a control
  character, which extractufo fails to write.
- Of the name records with the same name, platform, encoding and language
  IDs, the last one is kept, as the UFO 3 spec has it; extractufo fails.
- An OS/2 weight class outside 1–1000 is left out; ufoLib2 rejects it, so
  extractufo fails.
- A font without an OS/2 table, as some Apple fonts are, is extracted
  without the OS/2 values; extractufo fails.
- A GPOS table with a null ScriptList or FeatureList has no kerning or
  anchors (and a `kern` table is used); extractufo fails.
- `features.fea` is the same for every run. fontFeatures iterates Python
  sets of glyph names, so extractufo's order of `pos cursive` rules, and of
  the glyphs of class 0 in contextual format 2 rules, changes with
  `PYTHONHASHSEED`; ttf2ufo uses glyph order. A one-glyph class 0, which
  crashes extractufo, is written as that glyph
  ([simoncozens/fontFeatures#75](https://github.com/simoncozens/fontFeatures/issues/75)).
- More `features.fea` files compile with feaLib: `aalt` and `size` get no
  `script` or `language` statements
  ([simoncozens/fontFeatures#64](https://github.com/simoncozens/fontFeatures/issues/64)),
  `languagesystem DFLT dflt` comes first, lookups are defined before the
  contextual lookups that use them, features don't reference lookups without
  rules (such as empty single substitutions), mark-to-base
  lookups use `pos base` even for a base glyph that GDEF calls a mark,
  contextual rules are `sub` or `pos` by the table they come from (also
  `ignore pos` in GPOS, where fontFeatures always writes `ignore sub`), a
  mark class without marks is left out, and a ligature input
  that a lookup already defines (and so can't apply) is dropped. Extension
  lookups are named `ExtensionGSUB…` and `ExtensionGPOS…`, as contextual
  ones are, since the two tables' names could clash. Of 582 tested fonts with
  features, 579 then compile; feaLib can't express the other three (glyph
  names with `;`, or a mark in two mark classes of one lookup). Such glyph
  names are left out of `GlyphClassDef`, where every classified glyph is
  listed.
- Some values follow the
  [UFO 3 spec](https://unifiedfontobject.org/versions/ufo3/) where
  extractufo leaves them out or gets them wrong:
  - `openTypeOS2Selection` keeps `fsSelection` bits 7–9 (USE_TYPO_METRICS,
    WWS, OBLIQUE); extractufo keeps only bits 1–4.
  - `openTypeNameSampleText` is name ID 19; extractufo reads ID 20, the
    PostScript CID findfont name.
  - `openTypeOS2FamilyClass` is extracted from `sFamilyClass`.
  - `public.truetype.instructions` has `maxSizeOfInstructions` with the
    other `maxp` limits.
  - GDEF glyph classes are kept: in `public.openTypeCategories`, and in
    `features.fea`'s `GlyphClassDef`, which extractufo writes with empty
    classes (it doesn't ask fontFeatures to read GDEF). Compiled from
    extractufo's UFO, a font has no mark glyphs, so lookups that ignore
    marks don't.
  - The `meta` table is kept in `public.openTypeMeta`: `dlng` and `slng`
    as arrays of ScriptLangTags, other tags as data.
  - `public.truetype.overlap` is true for a simple glyph with
    `OVERLAP_SIMPLE`, which extractufo doesn't read, and for a composite
    glyph with `OVERLAP_COMPOUND` on any component, where extractufo takes
    the last component's flag.
  - `kerning.plist` has a zero value only for an exception: a pair that
    without it would get another value, from a pair with a group.
    extractufo keeps every zero that a format 1 pair positioning subtable
    or a `kern` table has.
  - GDEF ligature carets are `caret_1`, `caret_2`, … anchors, whose `x` is
    the caret's position and whose `y` is 0. A caret at a contour point
    (CaretValue format 2) takes the point's `x`, and is left out when the
    glyph has no such point, as a composite glyph has none of its own.
  - A whole number is written as an integer, as the spec asks, where
    fontTools has a float: `italicAngle` (extractufo writes `0.0`), a
    component's scale (`-1.0`), and a `public.verticalOrigin` that comes
    from float arithmetic. The outline hashes of
    `public.truetype.instructions` are still made from fontTools' numbers,
    as ufo2ft checks them.
- Some data is kept, or kept right, where extractufo drops or misreads it:
  - `kerning.plist` takes only horizontal `kern` subtables (not vertical,
    cross-stream, minimum or variation ones), and adds up a pair's values
    across subtables unless one has the override bit, as OpenType does;
    extractufo merges every subtable, a later value replacing an earlier
    one. Class-based subtables (format 2, and Apple's format 3) are read as
    glyph pairs; extractufo fails on them. Other formats, such as Apple's
    contextual format 1, which kerning.plist can't hold, are skipped with
    a warning.
  - GDEF ligature carets are written to `features.fea`'s GDEF block, as
    `LigatureCaretByPos` (CaretValue formats 1 and 3; FEA has no device
    tables there) or `LigatureCaretByIndex` (format 2); a ligature whose
    carets mix the two is left out.
  - Feature parameters, which fontFeatures leaves out, are written to
    `features.fea`: `featureNames` for `ss01`–`ss20`, `cvParameters` for
    `cv01`–`cv99`, and `parameters` and `sizemenuname` for `size`, which
    gets a feature block of its own when it has no lookups. Names are the
    Windows Unicode and Mac Roman records, which feaLib reads.
  - The BASE table, which fontFeatures leaves out, is written to a
    `table BASE` block: baseline tags, the scripts with a coordinate for
    each, and their MinMax records. FEA can't write a script without
    baseline values, a MinMax without both coordinates, feature MinMax
    records, or BaseCoord formats 2 and 3 beyond the coordinate.
  - Mark-to-ligature lookups, which fontFeatures doesn't unparse, are
    written as `pos ligature` rules, one per ligature, with mark classes
    named after the lookup (`MarkToLigature12_0`, …).
  - Mark-to-ligature lookups of the `mark` and `mkmk` features give glyph
    anchors too, as mark-to-base and mark-to-mark ones do in extractufo:
    `Anchor-N_1`, `Anchor-N_2`, … on a ligature's components (the names
    ufo2ft reads) and `_Anchor-N` on the marks, numbered after the other
    anchors.
  - Cursive lookups of the `curs` feature give `entry` and `exit` anchors,
    as ufo2ft reads them: numbered when there are several lookups
    (`entry.1`, `entry.2`, …), and with the direction of the lookup's
    RightToLeft flag (`entry.RTL`, `exit.1.LTR`, …), which ufo2ft would
    otherwise guess from the glyphs' scripts.
  - OS/2 version 5's optical size range, which `fontinfo.plist` has no
    field for, is written to a `table OS/2` block, in twips as the FEA spec
    has it. feaLib reads `LowerOpSize` and `UpperOpSize` as points, so a
    font it builds gets 20 times the size
    ([fonttools/fonttools#4446](https://github.com/fonttools/fonttools/issues/4446)).

## Not supported

CFF-flavored (`.otf`) fonts stop with an error.

Where extractufo itself fails, ttf2ufo fails too rather than writing a UFO:
for example point-matched components, a non-ASCII OS/2 vendor ID, cmap
formats 8 and 10 on a Unicode platform, strings other than name records
that are not valid in XML (such as glyph names), cyclic components,
unnamed lookups in a feaLib `Debg` table, and layout tables that fontTools
can't read.

## Tests

`cargo test` runs:

- `tests/extractor_test.rs` and `tests/stream_test.rs`: ports of
  ufo-extractor's own tests (`extractor_test.py`, `stream_test.py`);
- `tests/golden_test.rs`: every file of the extracted UFO compared byte for
  byte with extractufo's output for the same font;
- `tests/features_test.rs`: `features.fea` alone, reporting the first line
  that differs;
- `tests/deviations_test.rs`: the fonts where ttf2ufo deliberately differs
  from extractufo;
- `tests/disk_test.rs`: `save` and `--update` put on disk the files that
  the golden tests compare, and `--update` rewrites only what changed;
- unit tests for the Python behaviors that leak into the output (float
  `repr`, CPython set iteration order, tuple hashing, legacy name-record
  codecs, glyph file names), checked against values generated with
  CPython 3.14 and fontTools.

`tests/compare.py` compares ttf2ufo with extractufo on any fonts, with
extractufo patched to make the same fixes as ttf2ufo (`--plain` for
unpatched). extractufo is slow, so the hashes of its output are cached in
`~/.cache/ttf2ufo`, per font and per version of the reference packages:

```sh
cargo build --release
/path/to/reference/python tests/compare.py --list fonts.txt
```

`tests/data/regenerate.py` rebuilds the expected outputs, the generated
tables in `src/agl.rs` and `src/codecs/`, and the codec and glyph file name
unit-test cases from the Python reference implementation; see
`tests/data/README.md` for where the test data comes from.

## Benchmarks

`cargo bench` runs two [criterion](https://github.com/bheisler/criterion.rs)
suites:

- `benches/extract.rs`, in memory: `extract` as a whole, each of its stages
  (glyph order, `cmap`, glyphs, kerning, features and so on) and the
  serialization (`to_files`, `.glif` rendering, plists);
- `benches/write.rs`, on disk: `save`, and `sync` on a package that is up to
  date, partly changed or missing, each also from the font's bytes, as the
  command line runs them. A UFO is a file per glyph, so these measure the
  file system more than ttf2ufo: creating a file takes longer than reading
  and rendering its glyph.

Both run on the IBM Plex fonts in `tests/data/fonts`, and on the fonts that
`TTF2UFO_BENCH_FONTS` names (paths separated by `:`), which is how to
measure a large font:

```sh
TTF2UFO_BENCH_FONTS=/path/to/Large.ttf cargo bench
cargo bench --bench extract -- features    # one suite, benchmarks by name
cargo bench -- --save-baseline before      # to compare with later:
cargo bench -- --baseline before
```

`TTF2UFO_BENCH_DIR` is where the `write` suite puts its packages (default:
the system's temporary directory). `cargo test --benches` runs every
benchmark once, as a test.

## License

MIT, see [LICENSE](LICENSE). The test data in `tests/data` comes from
third parties under their own licenses; see `tests/data/README.md`.
