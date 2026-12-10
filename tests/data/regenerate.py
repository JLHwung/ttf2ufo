#!/usr/bin/env python3
"""Regenerate the expected test outputs from the Python reference implementation.

    python3 tests/data/regenerate.py

Requires ufo-extractor 0.8.1 (with fontFeatures) and ufoLib2, which is what the
expected files were produced with. It writes:

- tests/data/expected/<font>.ufo for every tests/data/fonts/*.ttf, as
  `extractufo` writes it (extractor.extractUFO into a ufoLib2 Font, saved as a
  package) with the fixes ttf2ufo makes applied to extractor and fontFeatures
  (tests/compare.py's patches);
- tests/data/stream/*.bin: bytecode for the assembly samples of extractor's
  tests/stream_test.py, compiled with fontTools;
- tests/data/fonts/Cmap2.ttf, fonts/KoreanMakeupName.ttf and
  tests/data/deviations/*.ttf: small test fonts built with fontTools;
- tests/data/filename_cases.json and codec_cases.json: unit-test cases for
  glyph file names and legacy name-record decoding;
- src/agl.rs and src/codecs/: the Adobe Glyph List and Python's codec tables.
"""
import copy
import shutil
import sys
from pathlib import Path

import extractor
import ufoLib2
from fontTools.ttLib.tables.ttProgram import Program

HERE = Path(__file__).parent

# Samples from extractor/tests/stream_test.py
STREAM_SAMPLES = {
    "sample": """PUSHB[ ]	/* 4 values pushed */
1 2 3 4
PUSHW[ ]	/* 2 values pushed */
1 -1
PUSHW[ ]	/* 2 values pushed */
5 512
SPVTCA[0]	/* SetPVectorToAxis */
SPVTCA[1]	/* SetPVectorToAxis */
SFVTL[0]	/* SetFVectorToLine */
SFVTL[1]	/* SetFVectorToLine */
MDAP[0]	/* MoveDirectAbsPt */
MDAP[1]	/* MoveDirectAbsPt */
IF[ ]	/* If */
  SHP[0]	/* ShiftPointByLastPoint */
  SHC[1]	/* ShiftContourByLastPt */
EIF[ ]	/* EndIf */
MSIRP[1]	/* MoveStackIndirRelPt */
MD[0]	/* MeasureDistance */
GC[1]	/* GetCoordOnPVector */
ROUND[01]	/* Round */
MDRP[00110]	/* MoveDirectRelPt */""",
    "sample_keyerror": "MDRP[00111]	/* MoveDirectRelPt */",
}

# Glyph names for tests/data/filename_cases.json: case clashes, reserved
# names, illegal characters and names long enough to be truncated.
FILENAME_CASES = [
    "A", "a_", "A", "con", "a.con.b", ".notdef", "x" * 260, "X" * 260,
    "x" * 248 + ".con", "x" * 240, "x" * 240, "nul.Prn", "a\x00b", "a\x01b",
    "\u00c9", "\u00e9_",
]


def write_filename_cases():
    """File names userNameToFileName gives FILENAME_CASES in sequence."""
    import json

    from fontTools.misc.filenames import userNameToFileName

    existing, cases = set(), []
    for name in FILENAME_CASES:
        file_name = userNameToFileName(name, existing, suffix=".glif")
        existing.add(file_name.lower())
        cases.append((name, file_name))
    (HERE / "filename_cases.json").write_text(json.dumps(cases) + "\n")


def write_agl():
    """src/agl.rs: fontTools.agl.UV2AGL as a sorted Rust table."""
    import fontTools
    from fontTools import agl

    lines = [
        "//! fontTools.agl.UV2AGL (fontTools %s): code point -> Adobe Glyph List" % fontTools.version,
        "//! name, used for glyph names derived from the cmap. Generated; see",
        "//! tests/data/regenerate.py.",
        "",
        "/// (code point, glyph name), sorted by code point.",
        "pub static UV2AGL: &[(u32, &str)] = &[",
    ]
    lines += ['    (0x%04X, "%s"),' % item for item in sorted(agl.UV2AGL.items())]
    lines += [
        "];",
        "",
        "/// `agl.UV2AGL.get(uv)`",
        "pub fn uv2agl(uv: u32) -> Option<&'static str> {",
        "    UV2AGL",
        "        .binary_search_by_key(&uv, |&(u, _)| u)",
        "        .ok()",
        "        .map(|i| UV2AGL[i].1)",
        "}",
    ]
    (HERE.parent.parent / "src" / "agl.rs").write_text("\n".join(lines) + "\n")


# Python codecs fontTools uses for legacy name records (encodingTools), other
# than mac_roman, latin1, ascii and UTF-16.
SINGLE_BYTE_CODECS = [
    "mac_iceland", "mac_turkish", "mac_croatian", "mac_latin2", "mac_romanian",
    "mac_greek", "mac_cyrillic",
]
DOUBLE_BYTE_CODECS = ["shift_jis", "gb2312", "big5", "euc_kr", "johab"]


def write_codecs():
    """src/codecs/tables.rs and src/codecs/*.bin: Python's decoding tables
    for SINGLE_BYTE_CODECS and DOUBLE_BYTE_CODECS, and the byte mappings of
    fontTools' x_mac_*_ttx codecs.

    A <codec>.bin file lists the byte pairs that decode to one character, as
    runs: u16 first pair, u16 count, then count u16 characters (big-endian).
    """
    import struct

    import fontTools
    from fontTools.encodings.codecs import _extended_encodings

    out = HERE.parent.parent / "src" / "codecs"
    out.mkdir(exist_ok=True)

    def single(codec):
        table = []
        for b in range(256):
            try:
                s = bytes([b]).decode(codec)
            except UnicodeDecodeError:
                table.append(0xFFFF)
                continue
            assert len(s) == 1 and ord(s) < 0xFFFF
            table.append(ord(s))
        return table

    lines = [
        "//! Decoding tables of the Python codecs fontTools %s uses for legacy" % fontTools.version,
        "//! name records. Generated; see tests/data/regenerate.py.",
        "",
        "/// Byte -> character for each byte that decodes on its own (0xFFFF: none).",
        "pub static SINGLE: &[(&str, [u16; 256])] = &[",
    ]
    for codec in SINGLE_BYTE_CODECS + DOUBLE_BYTE_CODECS:
        values = ", ".join("0x%04X" % v for v in single(codec))
        lines.append('    ("%s", [%s]),' % (codec, values))
    lines += ["];", "", "/// Byte pairs that decode to one character (see `pair`)."]
    lines.append("pub static PAIRS: &[(&str, &[u8])] = &[")
    for codec in DOUBLE_BYTE_CODECS:
        lone = single(codec)
        pairs = []
        for lead in range(256):
            if lone[lead] != 0xFFFF:
                continue
            for trail in range(256):
                try:
                    s = bytes([lead, trail]).decode(codec)
                except UnicodeDecodeError:
                    continue
                assert len(s) == 1 and ord(s) <= 0xFFFF
                pairs.append((lead << 8 | trail, ord(s)))
        data = bytearray()
        i = 0
        while i < len(pairs):
            j = i
            while j + 1 < len(pairs) and pairs[j + 1][0] == pairs[j][0] + 1:
                j += 1
            data += struct.pack(">HH", pairs[i][0], j - i + 1)
            data += b"".join(struct.pack(">H", c) for _, c in pairs[i : j + 1])
            i = j + 1
        (out / f"{codec}.bin").write_bytes(bytes(data))
        lines.append('    ("%s", include_bytes!("%s.bin")),' % (codec, codec))
    lines += [
        "];",
        "",
        "/// A fontTools x_mac_*_ttx codec: (name, base codec, extra bytes), the",
        "/// extra bytes used where the base codec fails.",
        "pub type Extended = (&'static str, &'static str, &'static [(u8, char)]);",
        "",
        "pub static EXTENDED: &[Extended] = &[",
    ]
    for name, (base, mapping) in _extended_encodings.items():
        items = []
        for key, value in sorted(mapping.items()):
            assert len(key) == 1 and len(value) == 1
            items.append("(0x%02X, '\\u{%X}')" % (key[0], ord(value)))
        lines.append('    ("%s", "%s", &[%s]),' % (name, base, ", ".join(items)))
    lines.append("];")

    # euc_kr decodes KS X 1001:1998 Annex 3 make-up sequences, A4 D4 then
    # A4 <choseong> A4 <jungseong> A4 <jongseong>, to one syllable; take the
    # choseong and jongseong indexes for bytes A1..BE from the decoder.
    def syllable(cho, jong):
        try:
            s = bytes([0xA4, 0xD4, 0xA4, cho, 0xA4, 0xBF, 0xA4, jong]).decode("euc_kr")
        except UnicodeDecodeError:
            return None
        return ord(s) - 0xAC00

    cho = [syllable(b, 0xD4) for b in range(0xA1, 0xBF)]
    jong = [syllable(0xA1, b) for b in range(0xA1, 0xBF)]
    lines += [
        "",
        "/// EUC-KR make-up sequences: the choseong index for bytes A1..BE",
        "/// (0xFF: none).",
        "pub static EUC_KR_CHOSEONG: [u8; 30] = [%s];"
        % ", ".join("0xFF" if s is None else str(s // 588) for s in cho),
        "",
        "/// EUC-KR make-up sequences: the jongseong index for bytes A1..BE",
        "/// (0xFF: none); A4 D4 is no jongseong.",
        "pub static EUC_KR_JONGSEONG: [u8; 30] = [%s];"
        % ", ".join("0xFF" if s is None else str(s % 28) for s in jong),
    ]
    (out / "tables.rs").write_text("\n".join(lines) + "\n")


def write_codec_cases():
    """tests/data/codec_cases.json: random byte strings and how Python
    decodes them (null for a UnicodeDecodeError) with every codec of
    write_codecs, for the unit test in src/codecs/mod.rs."""
    import json
    import random

    import fontTools.encodings.codecs  # noqa: F401 (registers x_mac_*_ttx)
    from fontTools.encodings.codecs import _extended_encodings

    rng = random.Random(1)
    cases = []
    for codec in SINGLE_BYTE_CODECS + DOUBLE_BYTE_CODECS + list(_extended_encodings):
        valid = []
        for lead in range(256):
            for trail in [None] + list(range(256)):
                b = bytes([lead]) if trail is None else bytes([lead, trail])
                try:
                    if len(b.decode(codec)) == 1:
                        valid.append(b)
                except UnicodeDecodeError:
                    pass
        for _ in range(100):
            parts = [rng.choice(valid) for _ in range(rng.randrange(1, 8))]
            if rng.random() < 0.3:  # sometimes a random byte, often invalid
                parts.insert(rng.randrange(len(parts) + 1), bytes([rng.randrange(256)]))
            b = b"".join(parts)
            try:
                text = b.decode(codec)
            except UnicodeDecodeError:
                text = None
            cases.append([codec, b.hex(), text])
        if codec in ("euc_kr", "x_mac_korean_ttx"):
            # KS X 1001 make-up sequences, mostly with jamo in range
            def jamo(lo, hi):
                return rng.randrange(lo, hi + 1) if rng.random() < 0.9 else rng.randrange(0xA1, 0xFF)

            for _ in range(100):
                parts = []
                for _ in range(rng.randrange(1, 4)):
                    parts.append(rng.choice(valid))
                    parts.append(bytes([
                        0xA4, 0xD4, 0xA4, jamo(0xA1, 0xBE), 0xA4, jamo(0xBF, 0xD3),
                        0xA4, rng.choice([0xD4, jamo(0xA1, 0xBE)]),
                    ]))
                b = b"".join(parts)
                if rng.random() < 0.1:  # sometimes cut short
                    b = b[: rng.randrange(1, len(b))]
                try:
                    text = b.decode(codec)
                except UnicodeDecodeError:
                    text = None
                cases.append([codec, b.hex(), text])
    (HERE / "codec_cases.json").write_text(json.dumps(cases) + "\n")


def _small_font(names, cmap, fea=None):
    """A minimal TrueType font (empty glyphs) for the hand-built test fonts."""
    from fontTools.feaLib.builder import addOpenTypeFeaturesFromString
    from fontTools.fontBuilder import FontBuilder
    from fontTools.pens.ttGlyphPen import TTGlyphPen

    fb = FontBuilder(1000, isTTF=True)
    # fixed timestamps, so that regenerating gives the same files
    fb.updateHead(created=0x7C25_9DC0, modified=0x7C25_9DC0)
    fb.font.recalcTimestamp = False
    fb.setupGlyphOrder(names)
    fb.setupCharacterMap(cmap)
    fb.setupGlyf({n: TTGlyphPen(None).glyph() for n in names})
    fb.setupHorizontalMetrics({n: (500, 0) for n in names})
    fb.setupHorizontalHeader()
    fb.setupNameTable({"familyName": "Test", "styleName": "Regular"})
    fb.setupOS2()
    fb.setupPost()
    if fea:
        addOpenTypeFeaturesFromString(fb.font, fea)
    return fb.font


def write_test_fonts():
    """Hand-built test fonts.

    fonts/ (compared with extractufo by tests/golden_test.rs):
    - Cmap2.ttf: a format 2 cmap subtable on the Windows Unicode platform;
    - KoreanMakeupName.ttf: Korean name records (3, 5) and (1, 3) with a
      KS X 1001 Annex 3 make-up sequence.

    deviations/ (where ttf2ufo deliberately differs from extractufo 0.8.1,
    checked by tests/deviations_test.rs):
    - MarkAnchorFormat3.ttf: mark anchors in formats 1 and 3
      (robotools/extractor#80);
    - Class0OneGlyph.ttf, PairClass0OneGlyph.ttf: a one-glyph class 0 in a
      chaining and a pair positioning rule (simoncozens/fontFeatures#75);
    - UndecodableName.ttf: a name record that doesn't decode
      (robotools/extractor#78);
    - FsSelectionBits.ttf: fsSelection bits 7-9, which extractor drops;
    - SampleTextName.ttf: name IDs 19 (sample text) and 20, which extractor
      takes for the sample text;
    - FamilyClass.ttf: an OS/2 sFamilyClass, which extractor leaves out;
    - GdefCategories.ttf: GDEF glyph classes 1-5, which extractor leaves
      out (class 5 has no category);
    - Meta.ttf: a 'meta' table, which extractor leaves out;
    - OverlapFlags.ttf: OVERLAP_SIMPLE, which extractor doesn't read, and
      OVERLAP_COMPOUND on the first of two components, where extractor
      takes the last component's flag;
    - KernCoverage.ttf: 'kern' subtables that add up, override, or aren't
      horizontal, which extractor all merges, the last value winning;
    - LigatureCarets.ttf: GDEF ligature carets in each CaretValue format,
      mixed, missing, and on a glyph name FEA can't write, which extractor
      makes no anchors of;
    - FeatureParams.ttf: ssXX, cvXX and size feature parameters, with names
      that need escaping, which fontFeatures leaves out;
    - BaseTable.ttf: a BASE table, with records FEA can and can't write;
    - MarkToLigature.ttf: mark-to-ligature attachment, which fontFeatures
      doesn't unparse and extractor takes no anchors from;
    - Cursive.ttf: two cursive lookups, which extractor takes no anchors
      from;
    - OpticalSize.ttf: an OS/2 version 5 optical size range;
    - KernClasses.ttf, KernClassesApple.ttf: class-based 'kern' subtables
      (OpenType format 2, Apple format 3) and a format 1 one, which extractor
      fails on;
    - WeightClass0.ttf: an OS/2 usWeightClass of 0, which extractor fails on;
    - NoOS2.ttf: no OS/2 table, which extractor fails on;
    - NullFeatureList.ttf: a GPOS with a null FeatureList and LookupList and
      a GSUB with a null ScriptList, which extractor fails on, and a 'kern'
      table;
    - ControlCharacterName.ttf: a name record with a control character,
      which extractor then fails to write;
    - DuplicateNames.ttf: two name records with the same IDs, which
      extractor fails on;
    - ZeroKerning.ttf, ZeroKernTable.ttf: zero kerning values in GPOS, one
      of them an exception to a class pair, and in a 'kern' table, which
      extractor all keeps;
    - WholeNumbers.ttf: an italic angle, component scales and vertical
      origins that are whole numbers, which extractor writes as floats, and
      some that aren't.
    """
    from fontTools.ttLib.tables import otTables as ot
    from fontTools.ttLib.tables._c_m_a_p import CmapSubtable
    from fontTools.ttLib.tables._n_a_m_e import NameRecord

    fonts = HERE / "fonts"
    deviations = HERE / "deviations"
    deviations.mkdir(exist_ok=True)

    font = _small_font([".notdef", "A", "B", "uni8141"], {})
    sub = CmapSubtable.newSubtable(2)
    sub.platformID, sub.platEncID, sub.language = 3, 1, 0
    sub.cmap = {0x41: "A", 0x42: "B", 0x8141: "uni8141"}
    font["cmap"].tables = [sub]
    font.save(fonts / "Cmap2.ttf")

    font = _small_font([".notdef"], {})
    makeup = bytes([0xA4, 0xD4, 0xA4, 0xA1, 0xA4, 0xBF, 0xA4, 0xD4])  # U+AC00
    for platform, encoding, language in [(3, 5, 0x412), (1, 3, 23)]:
        rec = NameRecord()
        rec.nameID, rec.platformID, rec.platEncID, rec.langID = 1, platform, encoding, language
        rec.string = b"Test " + makeup
        font["name"].names.append(rec)
    assert {r.toUnicode() for r in font["name"].names if r.nameID == 1} == {"Test", "Test \uac00"}
    font.save(fonts / "KoreanMakeupName.ttf")

    font = _small_font(
        [".notdef", "a", "acutecomb", "gravecomb"],
        {0x61: "a", 0x301: "acutecomb", 0x300: "gravecomb"},
        """
        table GDEF {
            GlyphClassDef [a], , [acutecomb gravecomb], ;
        } GDEF;
        markClass acutecomb <anchor 0 500 <device 12 1> <device 12 -1>> @TOP;
        markClass gravecomb <anchor 0 510> @TOP;
        feature mark {
            pos base a <anchor 250 520 <device 12 1> <device 12 -1>> mark @TOP;
        } mark;
        """,
    )
    st = font["GPOS"].table.LookupList.Lookup[0].SubTable[0]
    formats = {g: r.MarkAnchor.Format for g, r in zip(st.MarkCoverage.glyphs, st.MarkArray.MarkRecord)}
    assert formats == {"acutecomb": 3, "gravecomb": 1}, formats
    font.save(deviations / "MarkAnchorFormat3.ttf")

    names = [".notdef", "a", "b", "c", "d", "e"]
    cmap = {ord(n): n for n in names[1:]}
    font = _small_font(names, cmap, """
        lookup single { sub a by b; } single;
        lookup chain { sub a' lookup single b; } chain;
        feature ccmp { lookup chain; } ccmp;
        """)
    # lookup 1 becomes ChainContextSubst format 2 whose rule's lookahead is
    # class 0, holding only .notdef
    st = ot.ChainContextSubst()
    st.Format = 2
    st.Coverage = ot.Coverage()
    st.Coverage.glyphs = ["a"]
    st.BacktrackClassDef, st.InputClassDef, st.LookAheadClassDef = ot.ClassDef(), ot.ClassDef(), ot.ClassDef()
    st.BacktrackClassDef.classDefs = {}
    st.InputClassDef.classDefs = {"a": 1}
    st.LookAheadClassDef.classDefs = {g: 1 for g in names[1:]}
    rule = ot.ChainSubClassRule()
    rule.Backtrack, rule.Input, rule.LookAhead = [], [], [0]
    rec = ot.SubstLookupRecord()
    rec.SequenceIndex, rec.LookupListIndex = 0, 0
    rule.SubstLookupRecord = [rec]
    classset = ot.ChainSubClassSet()
    classset.ChainSubClassRule = [rule]
    st.ChainSubClassSet = [None, classset]
    font["GSUB"].table.LookupList.Lookup[1].SubTable = [st]
    font.save(deviations / "Class0OneGlyph.ttf")

    font = _small_font(names, cmap, """
        @A = [a b];
        @B = [.notdef a b c d];
        feature kern { pos @A @B -50; } kern;
        """)
    # class 2 #0 holds only "e"; give it a value
    st = font["GPOS"].table.LookupList.Lookup[0].SubTable[0]
    assert st.Format == 2
    st.Class1Record[st.ClassDef1.classDefs.get("a", 0)].Class2Record[0].Value1.XAdvance = -20
    font.save(deviations / "PairClass0OneGlyph.ttf")

    font = _small_font([".notdef"], {})
    rec = NameRecord()
    # Mac Arabic: fontTools has no codec for it and falls back to ASCII
    rec.nameID, rec.platformID, rec.platEncID, rec.langID = 1, 1, 4, 12
    rec.string = b"\xc7\xe1"
    font["name"].names.append(rec)
    font.save(deviations / "UndecodableName.ttf")

    font = _small_font([".notdef"], {})
    # bit 1 (UNDERSCORE) and 7-9 (USE_TYPO_METRICS, WWS, OBLIQUE) on top of
    # bit 6 (REGULAR)
    font["OS/2"].version = 4
    font["OS/2"].fsSelection = 1 << 6 | 1 << 1 | 1 << 7 | 1 << 8 | 1 << 9
    font.save(deviations / "FsSelectionBits.ttf")

    font = _small_font([".notdef"], {})
    font["name"].setName("Sample text", 19, 3, 1, 0x409)
    font["name"].setName("CIDFindfontName", 20, 3, 1, 0x409)
    font.save(deviations / "SampleTextName.ttf")

    font = _small_font([".notdef"], {})
    font["OS/2"].sFamilyClass = 8 << 8 | 1  # sans serif, IBM neo-grotesque gothic
    font.save(deviations / "FamilyClass.ttf")

    names = [".notdef", "a", "f_i", "acutecomb", "a.part", "x", "semi;colon"]
    font = _small_font(names, {0x61: "a", 0x301: "acutecomb"}, """
        table GDEF {
            GlyphClassDef [a], [f_i], [acutecomb], [a.part];
        } GDEF;
        """)
    # "x" has no category, and FEA can't write "semi;colon"
    font["GDEF"].table.GlyphClassDef.classDefs.update({"x": 5, "semi;colon": 1})
    font.save(deviations / "GdefCategories.ttf")

    from fontTools.ttLib import newTable

    font = _small_font([".notdef"], {})
    font["meta"] = newTable("meta")
    font["meta"].data = {
        "dlng": "Latn, Cyrl ,Hans",
        "slng": "Latn,,Grek",
        "appl": bytes(range(100)),
        "bild": b"",
        "priv": b"private",
    }
    font.save(deviations / "Meta.ttf")

    from fontTools.pens.ttGlyphPen import TTGlyphPen
    from fontTools.ttLib.tables._g_l_y_f import OVERLAP_COMPOUND, flagOverlapSimple

    names = [".notdef", "square", "plain", "both"]
    font = _small_font(names, {})
    glyf = font["glyf"]
    for name in ["square", "plain"]:
        pen = TTGlyphPen(None)
        pen.moveTo((0, 0))
        pen.lineTo((0, 100))
        pen.lineTo((100, 100))
        pen.lineTo((100, 0))
        pen.closePath()
        glyf[name] = pen.glyph()
    glyf["square"].flags[0] |= flagOverlapSimple
    pen = TTGlyphPen(glyf)
    pen.addComponent("square", (1, 0, 0, 1, 0, 0))
    pen.addComponent("plain", (1, 0, 0, 1, 50, 50))
    glyf["both"] = pen.glyph()
    glyf["both"].components[0].flags |= OVERLAP_COMPOUND
    font.save(deviations / "OverlapFlags.ttf")

    from fontTools.ttLib.tables._k_e_r_n import KernTable_format_0

    names = [".notdef", "A", "B", "C"]
    font = _small_font(names, {})
    font["kern"] = newTable("kern")
    font["kern"].version = 0
    font["kern"].kernTables = []
    for coverage, pairs in [
        (0x01, {("A", "B"): -50}),  # horizontal
        (0x01, {("A", "B"): -10, ("A", "C"): -20}),  # added
        (0x05, {("B", "C"): 30}),  # cross-stream
        (0x03, {("B", "C"): 40}),  # minimum
        (0x00, {("B", "A"): 99}),  # vertical
        (0x09, {("A", "C"): -5}),  # overrides
    ]:
        st = KernTable_format_0()
        st.coverage, st.kernTable = coverage, pairs
        font["kern"].kernTables.append(st)
    font.save(deviations / "KernCoverage.ttf")

    names = [".notdef", "f_i", "f_f_i", "c_t", "mixed", "empty", "semi;lig"]
    font = _small_font(names, {})
    carets = {
        "f_i": [(1, 300)],
        "f_f_i": [(1, 250), (3, 500)],
        "c_t": [(2, 3)],
        "mixed": [(1, 100), (2, 4)],  # FEA can't mix them
        "empty": [],
        "semi;lig": [(1, 100)],
    }
    # c_t's caret is at its point 3. The outline starts at x = 50 and the
    # left side bearing stays 0, so fontTools draws it 50 units to the left.
    pen = TTGlyphPen(None)
    pen.moveTo((50, 0))
    pen.lineTo((50, 100))
    pen.lineTo((150, 100))
    pen.lineTo((150, 0))
    pen.closePath()
    font["glyf"]["c_t"] = pen.glyph()
    lcl = ot.LigCaretList()
    lcl.Coverage = ot.Coverage()
    lcl.Coverage.glyphs = list(carets)
    lcl.LigGlyph = []
    for values in carets.values():
        lig = ot.LigGlyph()
        lig.CaretValue = []
        for fmt, value in values:
            cv = ot.CaretValue()
            cv.Format = fmt
            if fmt == 2:
                cv.CaretValuePoint = value
            else:
                cv.Coordinate = value
            if fmt == 3:
                cv.DeviceTable = ot.Device()
                cv.DeviceTable.StartSize = cv.DeviceTable.EndSize = 12
                cv.DeviceTable.DeltaFormat = 1
                cv.DeviceTable.DeltaValue = [1]
            lig.CaretValue.append(cv)
        lcl.LigGlyph.append(lig)
    font["GDEF"] = newTable("GDEF")
    font["GDEF"].table = gdef = ot.GDEF()
    gdef.Version = 0x00010000
    gdef.GlyphClassDef = gdef.AttachList = gdef.MarkAttachClassDef = None
    gdef.LigCaretList = lcl
    font.save(deviations / "LigatureCarets.ttf")

    names = [".notdef", "a", "a.alt", "a.alt2"]
    font = _small_font(names, {0x61: "a"}, r'''
        languagesystem DFLT dflt;
        feature ss01 {
            featureNames {
                name "Alternate \0022a\0022 \005c caf\00e9";
                name 1 "caf\8e";
                name 3 1 0x411 "\4ee3\66ff";
            };
            sub a by a.alt;
        } ss01;
        feature ss02 {
            sub a by a.alt2;
        } ss02;
        feature cv01 {
            cvParameters {
                FeatUILabelNameID { name "Alternates of a"; };
                FeatUITooltipTextNameID { name "Tooltip"; };
                SampleTextNameID { name "a"; };
                ParamUILabelNameID { name "First"; };
                ParamUILabelNameID { name "Second"; };
                Character 0x61;
                Character 0x1F600;
            };
            sub a by a.alt;
        } cv01;
        feature size {
            parameters 10.0 3 80 139;
            sizemenuname "Text";
            sizemenuname 1 "Text Mac";
        } size;
        ''')
    # ss02 gets parameters with UINameID 0, which say nothing
    for record in font["GSUB"].table.FeatureList.FeatureRecord:
        if record.FeatureTag == "ss02":
            record.Feature.FeatureParams = ot.FeatureParamsStylisticSet()
            record.Feature.FeatureParams.Version = 0
            record.Feature.FeatureParams.UINameID = 0
    font.save(deviations / "FeatureParams.ttf")

    font = _small_font([".notdef"], {}, '''
        table BASE {
            HorizAxis.BaseTagList ideo romn;
            HorizAxis.BaseScriptList latn romn -120 0, hani ideo -120 0;
            HorizAxis.MinMax latn dflt -300, 900;
            HorizAxis.MinMax latn TRK -310, 910;
            VertAxis.BaseTagList ideo romn;
            VertAxis.BaseScriptList hani ideo 0 120;
        } BASE;
        ''')
    axis = font["BASE"].table.HorizAxis
    # a script with a MinMax but no BaseValues, and a MinMax without a
    # maximum: FEA can write neither
    record = ot.BaseScriptRecord()
    record.BaseScriptTag = "cyrl"
    record.BaseScript = ot.BaseScript()
    record.BaseScript.BaseValues = None
    record.BaseScript.DefaultMinMax = copy.deepcopy(
        axis.BaseScriptList.BaseScriptRecord[1].BaseScript.DefaultMinMax
    )
    record.BaseScript.BaseLangSysRecord = []
    axis.BaseScriptList.BaseScriptRecord.insert(0, record)
    latn = axis.BaseScriptList.BaseScriptRecord[2]
    assert latn.BaseScriptTag == "latn"
    deu = ot.BaseLangSysRecord()
    deu.BaseLangSysTag = "DEU "
    deu.MinMax = copy.deepcopy(latn.BaseScript.DefaultMinMax)
    deu.MinMax.MaxCoord = None
    latn.BaseScript.BaseLangSysRecord.insert(0, deu)
    font.save(deviations / "BaseTable.ttf")

    names = [".notdef", "f_i", "f_f_i", "acutecomb", "gravecomb", "dotbelowcomb"]
    font = _small_font(names, {0x301: "acutecomb", 0x300: "gravecomb", 0x323: "dotbelowcomb"}, '''
        markClass [acutecomb gravecomb] <anchor 0 500> @TOP;
        markClass dotbelowcomb <anchor 0 -50> @BOTTOM;
        feature mark {
            pos ligature f_i <anchor 150 700> mark @TOP <anchor 150 -100> mark @BOTTOM
                ligComponent <anchor 400 700> mark @TOP;
            pos ligature f_f_i <anchor 100 700> mark @TOP
                ligComponent <anchor NULL>
                ligComponent <anchor 500 700> mark @TOP <anchor 500 -100> mark @BOTTOM;
        } mark;
        ''')
    font.save(deviations / "MarkToLigature.ttf")

    names = [".notdef", "a", "b", "c"]
    font = _small_font(names, {}, '''
        feature curs {
            lookup RTL {
                lookupflag RightToLeft IgnoreMarks;
                pos cursive a <anchor 0 0> <anchor 500 100>;
                pos cursive b <anchor NULL> <anchor 400 50>;
            } RTL;
            lookup LTR {
                lookupflag 0;
                pos cursive c <anchor 10 20> <anchor NULL>;
                pos cursive a <anchor 5 5> <anchor 495 105>;
            } LTR;
        } curs;
        ''')
    font.save(deviations / "Cursive.ttf")

    font = _small_font([".notdef"], {})
    font["OS/2"].version = 5
    # fontTools has these in points; the font has 120 and 240 twips
    font["OS/2"].usLowerOpticalPointSize = 6
    font["OS/2"].usUpperOpticalPointSize = 12
    font.save(deviations / "OpticalSize.ttf")

    import struct

    from fontTools.ttLib.tables._k_e_r_n import KernTable_format_unkown

    def raw_subtable(fmt, header, body):
        st = KernTable_format_unkown(fmt)
        st.data = header(len(body)) + body
        return st

    names = [".notdef", "A", "B", "C", "D"]
    font = _small_font(names, {})
    font["kern"] = newTable("kern")
    font["kern"].version = 0
    pairs = KernTable_format_0()
    pairs.coverage, pairs.kernTable = 0x01, {("A", "C"): -5}
    # format 2: left classes A, B and C (C's offset is before the array, so
    # it has none), right classes C and D; 2 x 2 values
    left = struct.pack(">HH3H", 1, 3, 32, 36, 0)
    right = struct.pack(">HH2H", 3, 2, 0, 2)
    array = struct.pack(">4h", -10, 0, -20, -30)
    body = struct.pack(">4H", 4, 14, 24, 32) + left + right + array
    ot_header = lambda n: struct.pack(">HHBB", 0, n + 6, 2, 0x01)
    font["kern"].kernTables = [
        pairs,
        raw_subtable(2, ot_header, body),
        raw_subtable(1, lambda n: struct.pack(">HHBB", 0, n + 6, 1, 0x01), b"\0" * 4),
    ]
    font.save(deviations / "KernClasses.ttf")

    font = _small_font(names, {})
    font["kern"] = newTable("kern")
    font["kern"].version = 1.0
    # format 3: classes 1 (A, B) on the left, 1 (C, D) on the right
    body = struct.pack(">HBBBB", 5, 3, 2, 2, 0) + struct.pack(">3h", 0, -15, 25)
    body += bytes([0, 1, 1, 0, 0]) + bytes([0, 0, 0, 1, 1]) + bytes([0, 0, 1, 2])
    apple_header = lambda fmt: lambda n: struct.pack(">LBBH", n + 8, 0, fmt, 0)
    font["kern"].kernTables = [
        raw_subtable(3, apple_header(3), body),
        raw_subtable(1, apple_header(1), b"\0" * 4),
    ]
    font.save(deviations / "KernClassesApple.ttf")

    font = _small_font([".notdef"], {})
    font["OS/2"].usWeightClass = 0
    font.save(deviations / "WeightClass0.ttf")

    font = _small_font([".notdef"], {})
    del font["OS/2"]
    font.save(deviations / "NoOS2.ttf")

    names = [".notdef", "A", "B"]
    font = _small_font(names, {}, '''
        feature kern { pos A B -10; } kern;
        feature liga { sub A B by A; } liga;
        ''')
    gpos = font["GPOS"].table
    gpos.FeatureList = gpos.LookupList = None
    for record in gpos.ScriptList.ScriptRecord:
        record.Script.DefaultLangSys.FeatureIndex = []
    font["GSUB"].table.ScriptList = None
    font["kern"] = newTable("kern")
    font["kern"].version = 0
    pairs = KernTable_format_0()
    pairs.coverage, pairs.kernTable = 0x01, {("A", "B"): -20}
    font["kern"].kernTables = [pairs]
    font.save(deviations / "NullFeatureList.ttf")

    font = _small_font([".notdef"], {})
    font["name"].setName("\x01", 3, 1, 0, 0)  # comes before the Windows one
    font["name"].setName("Unique", 3, 3, 1, 0x409)
    font.save(deviations / "ControlCharacterName.ttf")

    font = _small_font([".notdef"], {})
    for string in ["A first", "B last"]:  # the order the table is written in
        rec = NameRecord()
        rec.nameID, rec.platformID, rec.platEncID, rec.langID = 9, 3, 1, 0x409
        rec.string = string
        font["name"].names.append(rec)
    font.save(deviations / "DuplicateNames.ttf")
    from fontTools.ttLib import TTFont

    saved = TTFont(deviations / "DuplicateNames.ttf")["name"].names
    designers = [r.toUnicode() for r in saved if r.nameID == 9]
    assert designers == ["A first", "B last"], designers

    # A C is an exception to the class pair, A X and X A to nothing
    names = [".notdef", "A", "B", "C", "D", "X"]
    font = _small_font(names, {}, """
        @L = [A B];
        @R = [C D];
        feature kern {
            pos A C 0;
            pos A X 0;
            pos X A 0;
            pos B X -10;
            pos @L @R -50;
        } kern;
        """)
    formats = [st.Format for st in font["GPOS"].table.LookupList.Lookup[0].SubTable]
    assert formats == [1, 2], formats
    font.save(deviations / "ZeroKerning.ttf")

    font = _small_font([".notdef", "A", "B", "C"], {})
    font["kern"] = newTable("kern")
    font["kern"].version = 0
    font["kern"].kernTables = []
    # A B adds up to zero
    for pairs in [{("A", "B"): -50, ("B", "A"): 0, ("A", "C"): -5}, {("A", "B"): 50}]:
        st = KernTable_format_0()
        st.coverage, st.kernTable = 0x01, pairs
        font["kern"].kernTables.append(st)
    font.save(deviations / "ZeroKernTable.ttf")

    from fontTools.fontBuilder import FontBuilder

    names = [".notdef", "tall", "arch", "half", "flipped"]
    font = _small_font(names, {})
    font["post"].italicAngle = -12.0
    glyf = font["glyf"]
    pen = TTGlyphPen(None)
    pen.moveTo((0, 0))
    pen.lineTo((0, 101))
    pen.lineTo((100, 101))
    pen.lineTo((100, 0))
    pen.closePath()
    glyf["tall"] = pen.glyph()
    # only off-curve points: the highest point fontTools draws is the one
    # between the last and the first, at y = 100.0
    pen = TTGlyphPen(None)
    pen.qCurveTo((0, 100), (50, 0), (100, 100), None)
    pen.closePath()
    glyf["arch"] = pen.glyph()
    pen = TTGlyphPen(glyf)
    pen.addComponent("tall", (0.5, 0, 0, 0.5, 0, 0))
    glyf["half"] = pen.glyph()
    pen = TTGlyphPen(glyf)
    pen.addComponent("tall", (-1, 0, 0, 1, 500, 0))
    glyf["flipped"] = pen.glyph()
    # without a VORG table, the vertical origin is the top side bearing
    # added to the highest point
    fb = FontBuilder(font=font)
    fb.setupVerticalMetrics({n: (1000, 20) for n in names})
    fb.setupVerticalHeader()
    font.save(deviations / "WholeNumbers.ttf")


def main():
    print("extractor", extractor.__version__, file=sys.stderr)
    sys.path.insert(0, str(HERE.parent))
    import compare

    compare.apply_patches()
    write_test_fonts()
    expected = HERE / "expected"
    expected.mkdir(exist_ok=True)
    for font in sorted((HERE / "fonts").glob("*.ttf")):
        out = expected / f"{font.stem}.ufo"
        if out.exists():
            shutil.rmtree(out)
        ufo = ufoLib2.Font()
        extractor.extractUFO(str(font), ufo)
        ufo.save(out, structure="package")
        print("wrote", out, file=sys.stderr)

    for name, asm in STREAM_SAMPLES.items():
        program = Program()
        program.fromAssembly(asm)
        (HERE / "stream" / f"{name}.bin").write_bytes(program.getBytecode())
        (HERE / "stream" / f"{name}.ttxasm").write_text(asm)

    write_filename_cases()
    write_agl()
    write_codecs()
    write_codec_cases()


if __name__ == "__main__":
    main()
