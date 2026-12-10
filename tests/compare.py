"""Compare ttf2ufo's output with extractufo's, caching extractufo's.

Run with a Python that has the reference packages (ufo-extractor 0.8.1,
fontFeatures 1.9.0, fontTools 4.61.1, ufoLib2 0.18.1):

    python tests/compare.py [options] FONT... [--list FILE]

For every font it prints SAME, DIFF (with the files that differ), REFFAIL
(only extractufo failed), RSFAIL (only ttf2ufo failed) or BOTHFAIL, then a
summary.

extractufo is slow, so its output is reduced to a sha256 per file and
cached in ~/.cache/ttf2ufo/extractufo/ (or $TTF2UFO_CACHE), keyed by the
font's content and by the reference: package versions, extractor's and
fontFeatures' patched sources and the patch set. A font is extracted once
per reference; a changed reference starts a new cache.

By default extractufo is patched with the fixes ttf2ufo makes (the README's
"Differences from extractufo"), so SAME means byte-identical:
robotools/extractor#80 (mark anchors of any format), #78 (skip undecodable
name records) and simoncozens/fontFeatures#75 (sets of glyph names in glyph
order), the features.fea fixes that let feaLib compile it, and the
fontinfo.plist, lib.plist, kerning.plist and anchor values extractor leaves
out or gets wrong against the UFO 3 spec. --plain leaves those out. Either
way, extractor's versionMinor (robotools/extractor#81) is fixed, and
PYTHONHASHSEED is 0.
"""

import argparse
import concurrent.futures
import hashlib
import json
import os
import subprocess
import sys
import tempfile
from pathlib import Path

HERE = Path(__file__).resolve().parent

# (module file, original text, replacement): source patches applied to the
# reference before it runs. FIXES are what ttf2ufo changes on purpose.
ALWAYS = [
    (
        "extractor/formats/opentype.py",
        "    version = str(round(head.fontRevision, 3))\n",
        '    version = f"{round(head.fontRevision, 6):.3f}"\n',
    ),
]
FIXES = [
    (  # robotools/extractor#80
        "extractor/formats/opentype.py",
        "        if (markAnchor.Format != 1):\n",
        "        if False:\n",
    ),
    (  # robotools/extractor#78, as on extractor's master
        "extractor/formats/opentype.py",
        "        string = record.toUnicode()\n",
        "        try:\n"
        "            string = record.toUnicode()\n"
        "        except UnicodeDecodeError:\n"
        "            continue\n",
    ),
    (  # simoncozens/fontFeatures#75
        "fontFeatures/feaLib/Attachment.py",
        "        allglyphs = set(self.bases.keys()) | set(self.marks.keys())\n",
        "        allglyphs = list(dict.fromkeys([*self.bases, *self.marks]))\n",
    ),
    (  # simoncozens/fontFeatures#75
        "fontFeatures/ttLib/GTableUnparser.py",
        "        classes[0] = glyphset - set(a.keys())\n",
        "        classes[0] = [g for g in font.getGlyphOrder() if g not in a]\n",
    ),
]
# fontinfo.plist and lib.plist values extractor leaves out or gets wrong,
# against the UFO 3 spec (ttf2ufo makes the same fixes)
FIXES += [
    (  # fsSelection bits 7-9 (USE_TYPO_METRICS, WWS, OBLIQUE) are allowed
        "extractor/formats/opentype.py",
        "        fsSelection = [i for i in fsSelection if i in (1, 2, 3, 4)]\n",
        "        fsSelection = [i for i in fsSelection if i in (1, 2, 3, 4, 7, 8, 9)]\n",
    ),
    (  # the sample text is name ID 19; 20 is the PostScript CID findfont name
        "extractor/formats/opentype.py",
        "        openTypeNameSampleText=_priorityOrder(20),\n",
        "        openTypeNameSampleText=_priorityOrder(19),\n",
    ),
    (  # sFamilyClass, which extractor leaves out
        "extractor/formats/opentype.py",
        "    # XXX info.openTypeOS2FamilyClass\n",
        "    info.openTypeOS2FamilyClass = [os2.sFamilyClass >> 8, os2.sFamilyClass & 0xFF]\n",
    ),
    (  # maxSizeOfInstructions, one of the spec's maxp keys
        "extractor/formats/opentype.py",
        '            "maxInstructionDefs": maxp.maxInstructionDefs,\n',
        '            "maxInstructionDefs": maxp.maxInstructionDefs,\n'
        '            "maxSizeOfInstructions": maxp.maxSizeOfInstructions,\n',
    ),
    (  # GDEF glyph classes: public.openTypeCategories...
        "extractor/formats/opentype.py",
        "    lib[\"public.openTypePostUnderlinePosition\"] = post.underlinePosition\n",
        "    lib[\"public.openTypePostUnderlinePosition\"] = post.underlinePosition\n"
        "    if \"GDEF\" in source and source[\"GDEF\"].table.GlyphClassDef is not None:\n"
        "        names = {1: \"base\", 2: \"ligature\", 3: \"mark\", 4: \"component\"}\n"
        "        classDefs = source[\"GDEF\"].table.GlyphClassDef.classDefs\n"
        "        categories = {g: names[c] for g, c in classDefs.items() if c in names}\n"
        "        if categories:\n"
        "            lib[\"public.openTypeCategories\"] = categories\n",
    ),
    (  # the 'meta' table as public.openTypeMeta
        "extractor/formats/opentype.py",
        "            lib[\"public.openTypeCategories\"] = categories\n",
        "            lib[\"public.openTypeCategories\"] = categories\n"
        "    try:\n"
        "        meta = {}\n"
        "        for tag, value in source[\"meta\"].data.items() if \"meta\" in source else []:\n"
        "            if tag in (\"dlng\", \"slng\"):\n"
        "                value = [t.strip() for t in value.split(\",\") if t.strip()]\n"
        "            meta[tag] = value\n"
        "        if meta:\n"
        "            lib[\"public.openTypeMeta\"] = meta\n"
        "    except Exception as e:\n"
        "        print(f\"  Skipping the 'meta' table: {e}\")\n",
    ),
    (  # overlap: any component's OVERLAP_COMPOUND, not the last one's...
        "extractor/formats/opentype.py",
        "            c.flags & OVERLAP_COMPOUND\n        )\n",
        "            c.flags & OVERLAP_COMPOUND\n"
        "        ) or dest_glyph.lib.get(\"public.truetype.overlap\", False)\n",
    ),
    (  # ...and OVERLAP_SIMPLE, on the first point of a simple glyph
        "extractor/formats/opentype.py",
        "            _extractCompositeFlags(glyph, dest_glyph)\n",
        "            _extractCompositeFlags(glyph, dest_glyph)\n"
        "        elif glyph.numberOfContours > 0 and glyph.flags[0] & 0x40:\n"
        "            dest_glyph.lib[\"public.truetype.overlap\"] = True\n",
    ),
    (  # ...and in features.fea, which otherwise gets empty glyph classes
        "extractor/formats/opentype.py",
        "        return unparse(source).asFea()\n",
        "        return unparse(source, do_gdef=True).asFea()\n",
    ),
    (  # a class without a category (above 4) is left out, not a KeyError
        "fontFeatures/ttLib/GDEFUnparser.py",
        "            self.ff.glyphclasses[key] = classNames[val]\n",
        "            if val in classNames:\n"
        "                self.ff.glyphclasses[key] = classNames[val]\n",
    ),
]
# data that extractor writes nowhere, or wrongly, written to kerning.plist
# and features.fea (ttf2ufo makes the same fixes)
FIXES += [
    (  # 'kern': horizontal subtables only, added up unless they override
        "extractor/formats/opentype.py",
        "        kerning.update(subtable.kernTable)\n",
        "        if subtable.apple:\n"
        "            usable, override = not subtable.coverage & 0xE0, False\n"
        "        else:\n"
        "            usable = subtable.coverage & 0x07 == 0x01\n"
        "            override = subtable.coverage & 0x08\n"
        "        if not usable:\n"
        "            continue\n"
        "        for pair, value in subtable.kernTable.items():\n"
        "            if override or pair not in kerning:\n"
        "                kerning[pair] = value\n"
        "            else:\n"
        "                kerning[pair] += value\n",
    ),
    (  # a name record that isn't valid in XML skipped, as an undecodable one
        "extractor/formats/opentype.py",
        "        except UnicodeDecodeError:\n            continue\n",
        "        except UnicodeDecodeError:\n"
        "            continue\n"
        "        if any(\n"
        "            (ord(c) < 0x20 and c not in \"\\t\\n\\r\") or c in \"\\ufffe\\uffff\"\n"
        "            for c in string\n"
        "        ):\n"
        "            continue\n",
    ),
    (  # a GPOS with a null ScriptList or FeatureList has no kerning or anchors
        "extractor/formats/opentype.py",
        "    scripts = []\n    for scriptRecord in gpos.ScriptList.ScriptRecord:\n",
        "    scripts = []\n"
        "    for scriptRecord in (gpos.ScriptList.ScriptRecord if gpos.ScriptList else []):\n",
    ),
    (
        "extractor/formats/opentype.py",
        "        for index, featureRecord in enumerate(gpos.FeatureList.FeatureRecord)\n",
        "        for index, featureRecord in enumerate(\n"
        "            gpos.FeatureList.FeatureRecord if gpos.FeatureList else []\n"
        "        )\n",
    ),
    (
        "extractor/formats/opentype.py",
        "    scriptDesiredFeatureIndexes = {}\n"
        "    for scriptRecord in gpos.ScriptList.ScriptRecord:\n",
        "    scriptDesiredFeatureIndexes = {}\n"
        "    for scriptRecord in (gpos.ScriptList.ScriptRecord if gpos.ScriptList else []):\n",
    ),
    (  # no OS/2 fields for a font without an OS/2 table
        "extractor/formats/opentype.py",
        '    os2 = source["OS/2"]\n',
        '    if "OS/2" not in source:\n'
        "        return\n"
        '    os2 = source["OS/2"]\n',
    ),
    (  # a weight class outside 1-1000, which ufoLib2 refuses, left out
        "extractor/formats/opentype.py",
        '    copyAttr(os2, "usWeightClass", info, "openTypeOS2WeightClass")\n',
        "    if 1 <= os2.usWeightClass <= 1000:\n"
        '        copyAttr(os2, "usWeightClass", info, "openTypeOS2WeightClass")\n',
    ),
    (  # 'kern' formats 2 and 3 (class-based) as pairs; other formats, which
        # extractor fails on, skipped
        "extractor/formats/opentype.py",
        "def _extractOpenTypeKerningFromKern(source):\n",
        "def _classKernSubtable(source, subtable, apple):\n"
        '    """A format 2 or 3 \'kern\' subtable, which fontTools keeps as bytes, as\n'
        '    a format 0 one: its nonzero pairs, coverage and header layout."""\n'
        "    import struct\n"
        "    from types import SimpleNamespace\n"
        "\n"
        "    data = subtable.data\n"
        "    header = 8 if apple else 6\n"
        "\n"
        "    def u(at, n):\n"
        '        return int.from_bytes(struct.unpack(">%ds" % n, data[at : at + n])[0], "big")\n'
        "\n"
        "    def s16(at):\n"
        '        return struct.unpack(">h", data[at : at + 2])[0]\n'
        "\n"
        "    glyph = source.getGlyphName\n"
        "    pairs = {}\n"
        "    if subtable.format not in (2, 3):\n"
        '        print("  Skipping a \'kern\' subtable of format %d" % subtable.format)\n'
        "        return None\n"
        "    try:\n"
        "        if subtable.format == 2:\n"
        "            left, right, array = u(header + 2, 2), u(header + 4, 2), u(header + 6, 2)\n"
        "\n"
        "            def classes(at):\n"
        "                first = u(at, 2)\n"
        "                return [(first + i, u(at + 4 + 2 * i, 2)) for i in range(u(at + 2, 2))]\n"
        "\n"
        "            for l, row in classes(left):\n"
        "                if row < array:\n"
        "                    continue\n"
        "                for r, column in classes(right):\n"
        "                    value = s16(row + column)\n"
        "                    if value:\n"
        "                        pairs[glyph(l), glyph(r)] = value\n"
        "        else:\n"
        "            glyphs = u(header, 2)\n"
        "            values, leftCount, rightCount = u(header + 2, 1), u(header + 3, 1), u(header + 4, 1)\n"
        "            valuesAt = header + 6\n"
        "            leftAt = valuesAt + 2 * values\n"
        "            rightAt = leftAt + glyphs\n"
        "            indexAt = rightAt + glyphs\n"
        "            for l in range(glyphs):\n"
        "                lc = u(leftAt + l, 1)\n"
        "                if lc >= leftCount:\n"
        "                    raise IndexError(lc)\n"
        "                for r in range(glyphs):\n"
        "                    rc = u(rightAt + r, 1)\n"
        "                    if rc >= rightCount:\n"
        "                        raise IndexError(rc)\n"
        "                    index = u(indexAt + lc * rightCount + rc, 1)\n"
        "                    if index >= values:\n"
        "                        raise IndexError(index)\n"
        "                    value = s16(valuesAt + 2 * index)\n"
        "                    if value:\n"
        "                        pairs[glyph(l), glyph(r)] = value\n"
        "        coverage = data[4 if apple else 5]\n"
        "    except (struct.error, IndexError):\n"
        '        print("  Skipping a malformed \'kern\' subtable of format %d" % subtable.format)\n'
        "        return None\n"
        "    return SimpleNamespace(version=0, apple=apple, coverage=coverage, kernTable=pairs)\n"
        "\n"
        "\n"
        "def _extractOpenTypeKerningFromKern(source):\n"
    ),
    (
        "extractor/formats/opentype.py",
        "        if subtable.version != 0:\n",
        '        if not hasattr(subtable, "kernTable"):\n'
        "            subtable = _classKernSubtable(source, subtable, kern.version == 1.0)\n"
        "            if subtable is None:\n"
        "                continue\n"
        "        if subtable.version != 0:\n"
    ),
    (  # GDEF ligature carets: read them...
        "fontFeatures/ttLib/GDEFUnparser.py",
        "        if self.table.GlyphClassDef is not None:\n",
        "        if self.table.LigCaretList is not None:\n"
        "            carets = self.ff.scratch[\"ligatureCarets\"] = []\n"
        "            caretList = self.table.LigCaretList\n"
        "            for glyph, lig in zip(caretList.Coverage.glyphs, caretList.LigGlyph):\n"
        "                formats = {cv.Format for cv in lig.CaretValue}\n"
        "                if formats == {2}:\n"
        "                    values = [cv.CaretValuePoint for cv in lig.CaretValue]\n"
        "                    carets.append((glyph, True, values))\n"
        "                elif formats and 2 not in formats:\n"
        "                    values = [cv.Coordinate for cv in lig.CaretValue]\n"
        "                    carets.append((glyph, False, values))\n"
        "        if self.table.GlyphClassDef is not None:\n",
    ),
    (  # ...and write them after GlyphClassDef
        "fontFeatures/feaLib/FontFeatures.py",
        "        ff.statements.append(gdef)\n",
        "        for glyph, byIndex, values in self.scratch.get(\"ligatureCarets\", []):\n"
        "            if not re.fullmatch(r\"[A-Za-z_+*:.^~!][A-Za-z0-9_.+*:^~!/-]*\", glyph):\n"
        "                continue\n"
        "            if byIndex:\n"
        "                statement = feaast.LigatureCaretByIndexStatement\n"
        "            else:\n"
        "                statement = feaast.LigatureCaretByPosStatement\n"
        "            gdef.statements.append(statement(feaast.GlyphName(glyph), values))\n"
        "        ff.statements.append(gdef)\n",
    ),
    (  # feature parameters (featureNames, cvParameters, size): read them...
        "extractor/formats/opentype.py",
        "def extractOpenTypeFeatures(source):\n",
        "def _feaNames(source, nameID, statement, *args):\n"
        "    import fontTools.feaLib.ast as feaast\n"
        "\n"
        "    out = []\n"
        '    for record in source["name"].names:\n'
        "        if record.nameID != nameID:\n"
        "            continue\n"
        "        if (record.platformID, record.platEncID) not in ((3, 0), (3, 1), (3, 10), (1, 0)):\n"
        "            continue\n"
        "        try:\n"
        "            string = record.toUnicode()\n"
        "        except UnicodeDecodeError:\n"
        "            continue\n"
        "        ids = (record.platformID, record.platEncID, record.langID)\n"
        "        fea = feaast.NameRecord(nameID, *ids, string).asFea()\n"
        '        out.append(statement(*args, *ids, fea[fea.index(\'"\') + 1 : -2]))\n'
        "    return out\n"
        "\n"
        "\n"
        "def _featureParams(source):\n"
        "    import fontTools.feaLib.ast as feaast\n"
        "\n"
        "    params = {}\n"
        '    for tableTag in ("GSUB", "GPOS"):\n'
        "        if tableTag not in source or not source[tableTag].table.FeatureList:\n"
        "            continue\n"
        "        for record in source[tableTag].table.FeatureList.FeatureRecord:\n"
        "            tag, fp = record.FeatureTag, record.Feature.FeatureParams\n"
        "            if fp is None or tag in params:\n"
        "                continue\n"
        "            kind = type(fp).__name__\n"
        '            if kind == "FeatureParamsStylisticSet":\n'
        "                if not fp.UINameID:\n"
        "                    continue\n"
        '                block = feaast.NestedBlock(tag, "featureNames")\n'
        "                block.statements = _feaNames(\n"
        "                    source, fp.UINameID, feaast.FeatureNameStatement, tag\n"
        "                )\n"
        "                params[tag] = [block]\n"
        '            elif kind == "FeatureParamsCharacterVariants":\n'
        '                block = feaast.NestedBlock(tag, "cvParameters")\n'
        "                ids = [\n"
        '                    ("FeatUILabelNameID", fp.FeatUILabelNameID),\n'
        '                    ("FeatUITooltipTextNameID", fp.FeatUITooltipTextNameID),\n'
        '                    ("SampleTextNameID", fp.SampleTextNameID),\n'
        "                ]\n"
        "                ids = [(name, nameID) for name, nameID in ids if nameID]\n"
        "                for i in range(fp.NumNamedParameters):\n"
        "                    nameID = (fp.FirstParamUILabelNameID + i) & 0xFFFF\n"
        '                    ids.append(("ParamUILabelNameID", nameID))\n'
        "                for name, nameID in ids:\n"
        "                    sub = feaast.NestedBlock(tag, name)\n"
        "                    sub.statements = _feaNames(\n"
        "                        source,\n"
        "                        nameID,\n"
        "                        lambda *a: feaast.CVParametersNameStatement(*a, block_name=name),\n"
        "                        nameID,\n"
        "                    )\n"
        "                    block.statements.append(sub)\n"
        "                for character in fp.Character:\n"
        "                    block.statements.append(feaast.CharacterStatement(character, tag))\n"
        "                params[tag] = [block]\n"
        '            elif kind == "FeatureParamsSize":\n'
        "                statements = [\n"
        "                    feaast.SizeParameters(\n"
        "                        fp.DesignSize, fp.SubfamilyID, fp.RangeStart, fp.RangeEnd\n"
        "                    )\n"
        "                ]\n"
        "                if fp.SubfamilyNameID:\n"
        "                    statements += _feaNames(\n"
        '                        source, fp.SubfamilyNameID, feaast.FeatureNameStatement, "size"\n'
        "                    )\n"
        "                params[tag] = statements\n"
        "    return params\n"
        "\n"
        "\n"
        "def extractOpenTypeFeatures(source):\n"
    ),
    (
        "extractor/formats/opentype.py",
        "        return unparse(source, do_gdef=True).asFea()\n",
        "        ff = unparse(source, do_gdef=True)\n"
        "        ff.scratch[\"featureParams\"] = _featureParams(source)\n"
        "        return ff.asFea()\n",
    ),
    (  # ...write them first in the first block of their feature...
        "fontFeatures/feaLib/FontFeatures.py",
        "    for k, v in self.features.items():\n        for routine in v:\n",
        "    params = dict(self.scratch.get(\"featureParams\", {}))\n"
        "    for k, v in self.features.items():\n        for routine in v:\n",
    ),
    (
        "fontFeatures/feaLib/FontFeatures.py",
        "            f = feaast.FeatureBlock(k)\n",
        "            f = feaast.FeatureBlock(k)\n"
        "            f.statements.extend(params.pop(k, []))\n",
    ),
    (  # ...or in a block of their own
        "fontFeatures/feaLib/FontFeatures.py",
        "    return ff\n",
        "    for k, statements in params.items():\n"
        "        f = feaast.FeatureBlock(k)\n"
        "        f.statements.extend(statements)\n"
        "        ff.statements.append(f)\n"
        "    return ff\n",
    ),
    (  # the BASE table: read it...
        "extractor/formats/opentype.py",
        "def _feaNames(source, nameID, statement, *args):\n",
        "def _baseAxes(source):\n"
        "    import fontTools.feaLib.ast as feaast\n"
        "\n"
        '    if "BASE" not in source:\n'
        "        return []\n"
        "    out = []\n"
        '    table = source["BASE"].table\n'
        "    for vertical, axis in ((False, table.HorizAxis), (True, table.VertAxis)):\n"
        "        if axis is None or axis.BaseTagList is None or axis.BaseScriptList is None:\n"
        "            continue\n"
        "        tags = [t.rstrip() for t in axis.BaseTagList.BaselineTag]\n"
        "        scripts, minmax = [], []\n"
        "        for record in axis.BaseScriptList.BaseScriptRecord:\n"
        "            script = record.BaseScript\n"
        "            if script is None or script.BaseValues is None:\n"
        "                continue\n"
        "            values = script.BaseValues\n"
        "            coords = values.BaseCoord\n"
        "            if values.DefaultIndex >= len(tags) or len(coords) != len(tags):\n"
        "                continue\n"
        "            if any(c is None for c in coords):\n"
        "                continue\n"
        "            name = record.BaseScriptTag.rstrip()\n"
        "            default = tags[values.DefaultIndex]\n"
        "            scripts.append((name, default, [c.Coordinate for c in coords]))\n"
        '            languages = [("dflt", script.DefaultMinMax)]\n'
        "            for lang in script.BaseLangSysRecord or []:\n"
        "                languages.append((lang.BaseLangSysTag.rstrip(), lang.MinMax))\n"
        "            for language, mm in languages:\n"
        "                if mm is None or mm.MinCoord is None or mm.MaxCoord is None:\n"
        "                    continue\n"
        "                minmax.append(\n"
        "                    (name, language, mm.MinCoord.Coordinate, mm.MaxCoord.Coordinate)\n"
        "                )\n"
        "        if tags and scripts:\n"
        "            baseAxis = feaast.BaseAxis(tags, scripts, vertical)\n"
        "            baseAxis.minmax = minmax\n"
        "            out.append(baseAxis)\n"
        "    return out\n"
        "\n"
        "\n"
        "def _feaNames(source, nameID, statement, *args):\n"
    ),
    (
        "extractor/formats/opentype.py",
        "        ff.scratch[\"featureParams\"] = _featureParams(source)\n",
        "        ff.scratch[\"featureParams\"] = _featureParams(source)\n"
        "        ff.scratch[\"baseAxes\"] = _baseAxes(source)\n",
    ),
    (  # OS/2 version 5's optical size range, in twips as FEA has it (fontTools
        # reads points): read it...
        "extractor/formats/opentype.py",
        "        ff.scratch[\"baseAxes\"] = _baseAxes(source)\n",
        "        ff.scratch[\"baseAxes\"] = _baseAxes(source)\n"
        "        if \"OS/2\" in source and source[\"OS/2\"].version >= 5:\n"
        "            os2 = source[\"OS/2\"]\n"
        "            ff.scratch[\"opticalSize\"] = (\n"
        "                round(os2.usLowerOpticalPointSize * 20),\n"
        "                round(os2.usUpperOpticalPointSize * 20),\n"
        "            )\n",
    ),
    (  # ...and write it after the GDEF block
        "fontFeatures/feaLib/FontFeatures.py",
        "        ff.statements.append(gdef)\n",
        "        ff.statements.append(gdef)\n"
        "    if \"opticalSize\" in self.scratch:\n"
        "        os2 = feaast.TableBlock(\"OS/2\")\n"
        "        lower, upper = self.scratch[\"opticalSize\"]\n"
        "        os2.statements.append(feaast.OS2Field(\"loweropsize\", lower))\n"
        "        os2.statements.append(feaast.OS2Field(\"upperopsize\", upper))\n"
        "        ff.statements.append(os2)\n",
    ),
    (  # ...and write it after the GDEF block
        "fontFeatures/feaLib/FontFeatures.py",
        "        ff.statements.append(gdef)\n",
        "        ff.statements.append(gdef)\n"
        "    if self.scratch.get(\"baseAxes\"):\n"
        "        base = feaast.TableBlock(\"BASE\")\n"
        "        base.statements.extend(self.scratch[\"baseAxes\"])\n"
        "        ff.statements.append(base)\n",
    ),
    (  # mark-to-ligature, which fontFeatures doesn't unparse: a rule...
        "fontFeatures/ttLib/GPOSUnparser.py",
        "class GPOSUnparser(GTableUnparser):\n",
        "class LigatureAttachment(fontFeatures.Attachment):\n"
        '    """A mark-to-ligature subtable: its mark classes (name, marks), and per\n'
        '    ligature and component the anchors of the classes (index, position)."""\n'
        "\n"
        "    def __init__(self, classes, ligatures, flags=0, address=None):\n"
        '        super().__init__("ligature", "_ligature", flags=flags, address=address)\n'
        "        self.classes = classes\n"
        "        self.ligatures = ligatures\n"
        "\n"
        "    def feaPreamble(self, ff):\n"
        "        import fontTools.feaLib.ast as feaast\n"
        "        from fontFeatures.feaLib.Attachment import _glyphref\n"
        "\n"
        '        done = ff.scratch.setdefault("mark_classes_done", {})\n'
        "        b = feaast.Block()\n"
        "        for name, marks in self.classes:\n"
        "            anchors = {}\n"
        "            for glyph, pos in marks.items():\n"
        "                anchors.setdefault(pos, []).append(glyph)\n"
        "            for pos, glyphs in anchors.items():\n"
        "                if (name, tuple(glyphs)) in done:\n"
        "                    continue\n"
        "                b.statements.append(\n"
        "                    feaast.MarkClassDefinition(\n"
        "                        feaast.MarkClass(name), feaast.Anchor(*pos), _glyphref(glyphs)\n"
        "                    )\n"
        "                )\n"
        "                done[(name, tuple(glyphs))] = True\n"
        "        return [b]\n"
        "\n"
        "    def asFeaAST(self):\n"
        "        import fontTools.feaLib.ast as feaast\n"
        "\n"
        "        b = feaast.Block()\n"
        "        for glyph, components in self.ligatures:\n"
        "            marks = [\n"
        "                [\n"
        "                    (feaast.Anchor(*pos), feaast.MarkClass(self.classes[c][0]))\n"
        "                    for c, pos in component\n"
        "                    if self.classes[c][1]\n"
        "                ]\n"
        "                for component in components\n"
        "            ]\n"
        "            b.statements.append(\n"
        "                feaast.MarkLigPosStatement(feaast.GlyphName(glyph), marks)\n"
        "            )\n"
        "        return b\n"
        "\n"
        "\n"
        "class GPOSUnparser(GTableUnparser):\n"
    ),
    (  # ...for each subtable
        "fontFeatures/ttLib/GPOSUnparser.py",
        '        b = fontFeatures.Routine(name=self.getname("MarkToLigature" + self.gensym()))\n'
        "        self._fix_flags(b, lookup)\n"
        '        self.unparsable(b, "Mark to lig pos", lookup)\n'
        "        return b, []\n",
        '        b = fontFeatures.Routine(name=self.getname("MarkToLigature" + self.gensym()))\n'
        "        self._fix_flags(b, lookup)\n"
        "        n = 0\n"
        "        for subtable in lookup.SubTable:\n"
        "            assert subtable.Format == 1\n"
        "            classes = []\n"
        "            for classId in range(subtable.ClassCount):\n"
        "                marks = self._formatMarkArray(\n"
        "                    subtable.MarkArray, subtable.MarkCoverage, classId\n"
        "                )\n"
        '                classes.append(("%s_%i" % (b.name, n + classId), marks))\n'
        "            n += subtable.ClassCount\n"
        "            ligatures = []\n"
        "            for glyph, attach in zip(\n"
        "                subtable.LigatureCoverage.glyphs, subtable.LigatureArray.LigatureAttach\n"
        "            ):\n"
        "                components = []\n"
        "                for record in attach.ComponentRecord:\n"
        "                    components.append(\n"
        "                        [\n"
        "                            (classId, (anchor.XCoordinate, anchor.YCoordinate))\n"
        "                            for classId, anchor in enumerate(record.LigatureAnchor)\n"
        "                            if anchor is not None\n"
        "                        ]\n"
        "                    )\n"
        "                ligatures.append((glyph, components))\n"
        "            b.addRule(\n"
        "                LigatureAttachment(\n"
        "                    classes,\n"
        "                    ligatures,\n"
        "                    flags=lookup.LookupFlag,\n"
        "                    address=self.currentLookup,\n"
        "                )\n"
        "            )\n"
        "        return b, []\n"
    ),
    (  # mark-to-ligature anchors, which extractor skips
        "extractor/formats/opentype.py",
        '            destination[mark].appendAnchor({"x": markAnchors[mark]["x"], "y": markAnchors[mark]["y"], "name": f"_Anchor-{groupIndex}"})\n',
        '            destination[mark].appendAnchor({"x": markAnchors[mark]["x"], "y": markAnchors[mark]["y"], "name": f"_Anchor-{groupIndex}"})\n'
        "\n"
        "    # mark-to-ligature lookups: groups numbered after the others\n"
        "    groups = _gatherLigatureAnchors(gpos, scriptOrder)\n"
        "    for groupIndex, (ligatures, marks) in enumerate(groups, len(anchorGroups)):\n"
        "        for glyph, anchors in ligatures.items():\n"
        "            for component, x, y in anchors:\n"
        '                name = f"Anchor-{groupIndex}_{component}"\n'
        '                destination[glyph].appendAnchor({"x": x, "y": y, "name": name})\n'
        "        for mark, (x, y) in marks.items():\n"
        '            name = f"_Anchor-{groupIndex}"\n'
        '            destination[mark].appendAnchor({"x": x, "y": y, "name": name})\n'
        "\n"
        "\n"
        "def _gatherLigatureAnchors(gpos, scriptOrder):\n"
        '    lookupIndexes = _gatherLookupIndexes(gpos, ["mark", "mkmk"])\n'
        "    groups = []\n"
        "    seenLookups = set()\n"
        "    for script in scriptOrder:\n"
        "        for lookupIndex in lookupIndexes[script]:\n"
        "            if lookupIndex in seenLookups:\n"
        "                continue\n"
        "            seenLookups.add(lookupIndex)\n"
        "            lookup = gpos.LookupList.Lookup[lookupIndex]\n"
        "            subtables = lookup.SubTable\n"
        "            if lookup.LookupType == 9:\n"
        "                if subtables[0].ExtensionLookupType != 5:\n"
        "                    continue\n"
        "                subtables = [s.ExtSubTable for s in subtables]\n"
        "            elif lookup.LookupType != 5:\n"
        "                continue\n"
        "            for subtable in subtables:\n"
        "                if subtable.Format != 1:\n"
        "                    continue\n"
        "                classes = [({}, {}) for i in range(subtable.ClassCount)]\n"
        "                ligatureGlyphs = subtable.LigatureCoverage.glyphs\n"
        "                attaches = subtable.LigatureArray.LigatureAttach\n"
        "                for glyph, attach in zip(ligatureGlyphs, attaches):\n"
        "                    for component, record in enumerate(attach.ComponentRecord, 1):\n"
        "                        for classId, anchor in enumerate(record.LigatureAnchor):\n"
        "                            if anchor is None or classId >= len(classes):\n"
        "                                continue\n"
        "                            ligatures = classes[classId][0]\n"
        "                            ligatures.setdefault(glyph, []).append(\n"
        "                                (component, anchor.XCoordinate, anchor.YCoordinate)\n"
        "                            )\n"
        "                markGlyphs = subtable.MarkCoverage.glyphs\n"
        "                for glyph, record in zip(markGlyphs, subtable.MarkArray.MarkRecord):\n"
        "                    if record.Class < len(classes):\n"
        "                        anchor = record.MarkAnchor\n"
        "                        classes[record.Class][1][glyph] = (\n"
        "                            anchor.XCoordinate,\n"
        "                            anchor.YCoordinate,\n"
        "                        )\n"
        "                groups.extend(classes)\n"
        "    return groups\n"
    ),
    (  # cursive entry and exit anchors, which extractor skips
        "extractor/formats/opentype.py",
        '            destination[mark].appendAnchor({"x": x, "y": y, "name": name})\n',
        '            destination[mark].appendAnchor({"x": x, "y": y, "name": name})\n'
        "\n"
        "    # cursive attachment: entry and exit anchors, numbered if there are\n"
        "    # several lookups, with the direction of the RightToLeft flag\n"
        "    cursive = _gatherCursiveAnchors(gpos, scriptOrder)\n"
        "    for i, (rtl, glyphs) in enumerate(cursive, 1):\n"
        '        number = f".{i}" if len(cursive) > 1 else ""\n'
        '        direction = ".RTL" if rtl else ".LTR"\n'
        "        for glyph, anchors in glyphs.items():\n"
        '            for kind, anchor in zip(("entry", "exit"), anchors):\n'
        "                if anchor is not None:\n"
        "                    name = kind + number + direction\n"
        "                    x, y = anchor\n"
        '                    destination[glyph].appendAnchor({"x": x, "y": y, "name": name})\n'
        "\n"
        "\n"
        "def _gatherCursiveAnchors(gpos, scriptOrder):\n"
        '    lookupIndexes = _gatherLookupIndexes(gpos, ["curs"])\n'
        "    lookups = []\n"
        "    seenLookups = set()\n"
        "    for script in scriptOrder:\n"
        "        for lookupIndex in lookupIndexes[script]:\n"
        "            if lookupIndex in seenLookups:\n"
        "                continue\n"
        "            seenLookups.add(lookupIndex)\n"
        "            lookup = gpos.LookupList.Lookup[lookupIndex]\n"
        "            subtables = lookup.SubTable\n"
        "            if lookup.LookupType == 9:\n"
        "                if subtables[0].ExtensionLookupType != 3:\n"
        "                    continue\n"
        "                subtables = [s.ExtSubTable for s in subtables]\n"
        "            elif lookup.LookupType != 3:\n"
        "                continue\n"
        "            glyphs = {}\n"
        "            for subtable in subtables:\n"
        "                if subtable.Format != 1:\n"
        "                    continue\n"
        "                records = subtable.EntryExitRecord\n"
        "                for glyph, record in zip(subtable.Coverage.glyphs, records):\n"
        "                    if glyph in glyphs:\n"
        "                        continue\n"
        "                    glyphs[glyph] = tuple(\n"
        "                        None if a is None else (a.XCoordinate, a.YCoordinate)\n"
        "                        for a in (record.EntryAnchor, record.ExitAnchor)\n"
        "                    )\n"
        "            lookups.append((bool(lookup.LookupFlag & 1), glyphs))\n"
        "    return lookups\n"
    ),
]
# rules of the UFO 3 spec that extractor's output breaks, and one of its
# conventions that extractor leaves out (ttf2ufo makes the same fixes)
FIXES += [
    (  # of the name records with the same IDs, the last one counts
        "extractor/formats/opentype.py",
        "    info.openTypeNameRecords = [record[-1] for record in sorted(records)]\n",
        "    records = {record[:4]: record for record in records}\n"
        "    info.openTypeNameRecords = [records[key][-1] for key in sorted(records)]\n",
    ),
    (  # a zero kerning value is only stored for an exception
        "extractor/formats/opentype.py",
        "        groups[name] = list(sorted(group))\n    return kerning, groups\n",
        "        groups[name] = list(sorted(group))\n"
        "    _dropZeroPairs(kerning, groups)\n"
        "    return kerning, groups\n"
        "\n"
        "\n"
        "def _dropZeroPairs(kerning, groups):\n"
        '    """Remove the pairs with a value of zero that aren\'t exceptions: those\n'
        "    that have no other value without it, as the UFO 3 spec looks a pair up\n"
        '    (glyph and group, group and glyph, then group and group)."""\n'
        "    prefixes = (\"public.kern1.\", \"public.kern2.\")\n"
        "    groupOf = ({}, {})\n"
        "    for name, members in groups.items():\n"
        "        for glyph in members:\n"
        "            groupOf[not name.startswith(prefixes[0])][glyph] = name\n"
        "\n"
        "    def sides(pair):\n"
        "        # each side as (glyph, group): a group has no glyph\n"
        "        return [\n"
        "            (None, name) if name.startswith(prefix) else (name, of.get(name))\n"
        "            for name, prefix, of in zip(pair, prefixes, groupOf)\n"
        "        ]\n"
        "\n"
        "    # a pair is only an exception to pairs with more groups, so those are\n"
        "    # settled first\n"
        "    for glyphs in range(3):\n"
        "        for pair in [pair for pair, value in kerning.items() if value == 0]:\n"
        "            (l, lGroup), (r, rGroup) = sides(pair)\n"
        "            if (l is not None) + (r is not None) != glyphs:\n"
        "                continue\n"
        "            behind = 0\n"
        "            for other in ((l, rGroup), (lGroup, r), (lGroup, rGroup)):\n"
        "                if None not in other and other != pair and other in kerning:\n"
        "                    behind = kerning[other]\n"
        "                    break\n"
        "            if behind == 0:\n"
        "                del kerning[pair]\n",
    ),
    (  # GDEF ligature carets as caret_1, caret_2, ... anchors: read them...
        "extractor/formats/opentype.py",
        "def extractAnchors(source, destination):\n",
        "def _extractCarets(source, destination):\n"
        '    if "GDEF" not in source or source["GDEF"].table.LigCaretList is None:\n'
        "        return\n"
        '    caretList = source["GDEF"].table.LigCaretList\n'
        "    for glyphName, lig in zip(caretList.Coverage.glyphs, caretList.LigGlyph):\n"
        "        if glyphName not in destination:\n"
        "            continue\n"
        "        glyph = destination[glyphName]\n"
        "        points = [point for contour in glyph.contours for point in contour.points]\n"
        "        for number, caret in enumerate(lig.CaretValue, 1):\n"
        "            if caret.Format != 2:\n"
        "                x = caret.Coordinate\n"
        "            elif caret.CaretValuePoint < len(points):\n"
        "                # a caret at a contour point: where the point is\n"
        "                x = points[caret.CaretValuePoint].x\n"
        "            else:\n"
        "                continue\n"
        '            glyph.appendAnchor({"x": x, "y": 0, "name": f"caret_{number}"})\n'
        "\n"
        "\n"
        "def extractAnchors(source, destination):\n",
    ),
    (  # ...after the GPOS anchors
        "extractor/formats/opentype.py",
        "    if doAnchors:\n        extractAnchors(source, destination)\n",
        "    if doAnchors:\n"
        "        extractAnchors(source, destination)\n"
        "        _extractCarets(source, destination)\n",
    ),
    (  # whole numbers as integers, not floats: the italic angle...
        "extractor/formats/opentype.py",
        "    info.italicAngle = post.italicAngle\n",
        "    info.italicAngle = _wholeAsInt(post.italicAngle)\n",
    ),
    (
        "extractor/formats/opentype.py",
        "def binaryToIntList(value, start=0):\n",
        "def _wholeAsInt(value):\n"
        "    return int(value) if value == int(value) else value\n"
        "\n"
        "\n"
        "def binaryToIntList(value, start=0):\n",
    ),
    (  # ...the vertical origin...
        "extractor/formats/opentype.py",
        "                destinationGlyph.verticalOrigin = tsb + yMax\n",
        "                destinationGlyph.verticalOrigin = _wholeAsInt(tsb + yMax)\n",
    ),
    (  # ...and the components' transformations, once the outline hashes of
        # the glyph programs are made, which have fontTools' floats
        "extractor/formats/opentype.py",
        "        _extractCarets(source, destination)\n",
        "        _extractCarets(source, destination)\n"
        "    if doGlyphs:\n"
        "        from fontTools.misc.transform import Transform\n"
        "\n"
        "        for glyph in destination:\n"
        "            for component in glyph.components:\n"
        "                whole = map(_wholeAsInt, component.transformation)\n"
        "                component.transformation = Transform(*whole)\n",
    ),
]
# features.fea fixes, so that feaLib can compile it (ttf2ufo makes the same)
FIXES += [
    (  # "languagesystem DFLT dflt" must come first
        "fontFeatures/feaLib/FontFeatures.py",
        "    for s, entry in self.scripts_and_languages.items():\n",
        "    order = dict(self.scripts_and_languages)\n"
        "    if \"DFLT\" in order:\n"
        "        order = {\"DFLT\": order.pop(\"DFLT\"), **order}\n"
        "        if \"dflt\" in order[\"DFLT\"]:\n"
        "            order[\"DFLT\"] = [\"dflt\"] + [l for l in order[\"DFLT\"] if l != \"dflt\"]\n"
        "    for s, entry in order.items():\n",
    ),
    (  # referenced lookups before their users
        "fontFeatures/feaLib/FontFeatures.py",
        "    newRoutines = [self.routines[i] for i in reorderAndResolve(self)]\n",
        "    newRoutines = _references_first([self.routines[i] for i in reorderAndResolve(self)])\n",
    ),
    (
        "fontFeatures/feaLib/FontFeatures.py",
        "def asFeaAST(self, do_gdef=True):\n",
        "def _references_first(routines):\n"
        "    from fontFeatures import Chaining\n"
        "\n"
        "    present = {id(r) for r in routines}\n"
        "    seen, out = set(), []\n"
        "\n"
        "    def visit(routine):\n"
        "        if id(routine) in seen:\n"
        "            return\n"
        "        seen.add(id(routine))\n"
        "        for rule in routine.rules:\n"
        "            if isinstance(rule, Chaining):\n"
        "                for lookuplist in rule.lookups:\n"
        "                    for ref in lookuplist or []:\n"
        "                        if id(ref.routine) in present:\n"
        "                            visit(ref.routine)\n"
        "        out.append(routine)\n"
        "\n"
        "    for routine in routines:\n"
        "        visit(routine)\n"
        "    return out\n"
        "\n"
        "\n"
        "def asFeaAST(self, do_gdef=True):\n",
    ),
    (  # no references to lookups without rules, which aren't written
        "fontFeatures/feaLib/FontFeatures.py",
        "            # Putting each routine in its own feature saves problems...\n",
        "            if not routine.routine.rules:\n"
        "                continue\n"
        "            # Putting each routine in its own feature saves problems...\n",
    ),
    (  # mark-to-base lookups write pos base for every base glyph
        "fontFeatures/feaLib/Attachment.py",
        "            if self.font:\n"
        "                if categorize_glyph(self.font, base[0][0])[0] == \"mark\":\n"
        "                    statementtype = feaast.MarkMarkPosStatement\n",
        "",
    ),
    (  # pos or sub by the rule's table: tag each rule with its table...
        "fontFeatures/ttLib/GTableUnparser.py",
        "        return unparser(lookup)\n",
        "        routine, deps = unparser(lookup)\n"
        "        for rule in routine.rules:\n"
        "            rule.table_stage = \"pos\" if self._table == \"GPOS\" else \"sub\"\n"
        "        return routine, deps\n",
    ),
    (  # ...and use it, rather than the stage of the first lookup called
        "fontFeatures/feaLib/Chaining.py",
        "def _complex(self):\n    if self.stage == \"sub\":\n",
        "def _complex(self):\n"
        "    if (self.table_stage if hasattr(self, \"table_stage\") else self.stage) == \"sub\":\n",
    ),
    (
        "fontFeatures/feaLib/Chaining.py",
        "        # Fill in the blanks\n        if self.stage == \"sub\":\n",
        "        # Fill in the blanks\n"
        "        if (self.table_stage if hasattr(self, \"table_stage\") else self.stage) == \"sub\":\n",
    ),
    (  # ...including for rules without lookups, always "ignore sub" before
        "fontFeatures/feaLib/Chaining.py",
        "        return feaast.IgnoreSubstStatement(\n",
        "        ignore = feaast.IgnoreSubstStatement\n"
        "        if getattr(self, \"table_stage\", \"sub\") == \"pos\":\n"
        "            ignore = feaast.IgnorePosStatement\n"
        "        return ignore(\n",
    ),
    (  # nothing for a mark class without marks, which is never defined
        "fontFeatures/feaLib/Attachment.py",
        "    b = feaast.Block()\n    if self.is_cursive:\n",
        "    b = feaast.Block()\n"
        "    if not self.is_cursive and not self.marks:\n"
        "        return b\n"
        "    if self.is_cursive:\n",
    ),
    (  # skip a ligature input already defined in the lookup (first wins)
        "fontFeatures/ttLib/GSUBUnparser.py",
        "                    for x in lig.Component:\n"
        "                        substarray.append(glyph(x))\n",
        "                    for x in lig.Component:\n"
        "                        substarray.append(glyph(x))\n"
        "                    key = tuple(tuple(x) for x in substarray)\n"
        "                    if key in seen:\n"
        "                        continue\n"
        "                    seen.add(key)\n",
    ),
    (
        "fontFeatures/ttLib/GSUBUnparser.py",
        "        for sub in lookup.SubTable:\n"
        "            for first, ligatures in sub.ligatures.items():\n",
        "        seen = set()\n"
        "        for sub in lookup.SubTable:\n"
        "            for first, ligatures in sub.ligatures.items():\n",
    ),
    (  # extension lookup names include the table, so GSUB and GPOS can't clash
        "fontFeatures/ttLib/GTableUnparser.py",
        "            name=self.getname(\"Extension\" + self.gensym()),\n",
        "            name=self.getname(\"Extension\" + self._table + self.gensym()),\n",
    ),
    (  # no script or language statements in aalt and size
        "fontFeatures/feaLib/FontFeatures.py",
        "            if lang:\n",
        "            if lang and k not in (\"aalt\", \"size\"):\n",
    ),
    (  # no glyph names in GlyphClassDef that FEA can't write, such as "a;"
        "fontFeatures/feaLib/FontFeatures.py",
        "    for k, v in gc.items():\n",
        "    import re\n"
        "\n"
        "    for k, v in gc.items():\n"
        "        if not re.fullmatch(r\"[A-Za-z_+*:.^~!][A-Za-z0-9_.+*:^~!/-]*\", k):\n"
        "            continue\n",
    ),
]
MODULES = {
    "extractor/formats/opentype.py": "extractor.formats.opentype",
    "fontFeatures/feaLib/Attachment.py": "fontFeatures.feaLib.Attachment",
    "fontFeatures/ttLib/GTableUnparser.py": "fontFeatures.ttLib.GTableUnparser",
    "fontFeatures/feaLib/FontFeatures.py": "fontFeatures.feaLib.FontFeatures",
    "fontFeatures/feaLib/Chaining.py": "fontFeatures.feaLib.Chaining",
    "fontFeatures/ttLib/GSUBUnparser.py": "fontFeatures.ttLib.GSUBUnparser",
    "fontFeatures/ttLib/GDEFUnparser.py": "fontFeatures.ttLib.GDEFUnparser",
    "fontFeatures/ttLib/GPOSUnparser.py": "fontFeatures.ttLib.GPOSUnparser",
}


def patched_sources(plain):
    """Module name -> (file, patched source)."""
    import importlib

    patches = ALWAYS + ([] if plain else FIXES)
    out = {}
    for rel, name in MODULES.items():
        module = importlib.import_module(name)
        src = Path(module.__file__).read_text()
        for file, old, new in patches:
            if file != rel:
                continue
            if new in src and old not in src:
                continue  # already applied, e.g. a locally patched install
            if src.count(old) != 1:
                raise SystemExit(f"{rel}: patch target not found: {old.strip()!r}")
            src = src.replace(old, new)
        out[name] = (module.__file__, src)
    return out


def fingerprint(plain):
    from importlib.metadata import version

    h = hashlib.sha256()
    for pkg in ["ufo-extractor", "fontFeatures", "fonttools", "ufoLib2", "lxml"]:
        h.update(f"{pkg}={version(pkg)}\n".encode())
    for name, (_, src) in sorted(patched_sources(plain).items()):
        h.update(f"{name}\n{src}\n".encode())
    return h.hexdigest()[:16]


def manifest(ufo):
    """Relative path -> sha256 of every file in a UFO package."""
    return {
        str(p.relative_to(ufo)): hashlib.sha256(p.read_bytes()).hexdigest()
        for p in sorted(Path(ufo).rglob("*"))
        if p.is_file()
    }


def apply_patches(plain=False):
    """Patch the imported extractor and fontFeatures in place (see FIXES)."""
    import extractor
    import fontFeatures

    for name, (file, src) in patched_sources(plain).items():
        module = sys.modules[name]
        namespace = dict(module.__dict__)
        exec(compile(src, file, "exec"), namespace)
        for key, new in namespace.items():
            old = module.__dict__.get(key)
            if isinstance(old, type) and isinstance(new, type) and old is not new:
                # keep the class (subclasses elsewhere derive from it), take
                # its new methods
                for attr, value in vars(new).items():
                    if callable(value) and not attr.startswith("__"):
                        setattr(old, attr, value)
            else:
                module.__dict__[key] = new
    # rebind functions imported by name before patching
    from extractor.formats import opentype
    from fontFeatures.feaLib import Attachment

    extractor._extractFunctions["OTF"] = opentype.extractFontFromOpenType
    fontFeatures.Attachment.asFeaAST = Attachment.asFeaAST
    from fontFeatures.feaLib import FontFeatures

    fontFeatures.FontFeatures.asFeaAST = FontFeatures.asFeaAST
    from fontFeatures.feaLib import Chaining

    fontFeatures.Chaining.asFeaAST = Chaining.asFeaAST


def reference_extract(font, out, plain):
    """Run extractufo, patched, on font into the UFO package out."""
    import extractor
    import ufoLib2

    apply_patches(plain)
    ufo = ufoLib2.Font()
    extractor.extractUFO(font, ufo)
    ufo.save(out, structure="package")


CHANGED = "the reference changed during the run"


def run_reference(font, plain, timeout, reference, save=None):
    """{"files": manifest} or {"error": message}, from a fresh process that
    checks it still has the `reference` fingerprint."""
    with tempfile.TemporaryDirectory() as tmp:
        out = save or os.path.join(tmp, "ref.ufo")
        cmd = [sys.executable, "-I", __file__, "--reference-worker", font, out, reference]
        if plain:
            cmd.append("--plain")
        env = dict(os.environ, PYTHONHASHSEED="0")
        try:
            r = subprocess.run(cmd, env=env, capture_output=True, text=True, timeout=timeout)
        except subprocess.TimeoutExpired:
            return {"error": f"timed out after {timeout}s"}
        if r.returncode == 3:
            return {"error": CHANGED}
        if r.returncode:
            # extractor prints the traceback of the cause, then raises its own
            # ExtractorError ("There was an error reading the OTF file")
            lines = [l for l in (r.stdout + r.stderr).splitlines() if l.strip()]
            errors = [
                l for l in lines
                if not l.startswith(" ") and ("Error" in l or "Exception" in l) and ":" in l
            ]
            return {"error": (errors or lines or ["failed"])[0].strip()}
        return {"files": manifest(out)}


def run_ttf2ufo(binary, font, save=None):
    with tempfile.TemporaryDirectory() as tmp:
        out = save or os.path.join(tmp, "rs.ufo")
        r = subprocess.run([binary, font, out], capture_output=True, text=True)
        if r.returncode:
            return {"error": (r.stderr.strip().splitlines() or ["failed"])[-1]}
        return {"files": manifest(out)}


def compare(ref, rs):
    if "error" in ref and "error" in rs:
        return "BOTHFAIL", f"extractufo: {ref['error']} | ttf2ufo: {rs['error']}"
    if "error" in ref:
        return "REFFAIL", ref["error"]
    if "error" in rs:
        return "RSFAIL", rs["error"]
    a, b = ref["files"], rs["files"]
    differ = sorted(p for p in set(a) | set(b) if a.get(p) != b.get(p))
    return ("SAME", "") if not differ else ("DIFF", " ".join(differ))


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("fonts", nargs="*")
    parser.add_argument("--list", help="file with one font path per line")
    parser.add_argument("--ttf2ufo", default=str(HERE.parent / "target/release/ttf2ufo"))
    parser.add_argument("--plain", action="store_true", help="unfixed extractufo")
    parser.add_argument("-j", "--jobs", type=int, default=os.cpu_count())
    parser.add_argument("--timeout", type=int, default=1800, help="seconds per extractufo run")
    parser.add_argument("--keep", help="save both UFOs of differing fonts here")
    parser.add_argument("--reference-worker", nargs=3, help=argparse.SUPPRESS)
    args = parser.parse_args()

    if args.reference_worker:
        font, out, reference = args.reference_worker
        if fingerprint(args.plain) != reference:
            sys.exit(3)  # this script or the packages changed since the start
        reference_extract(font, out, args.plain)
        return

    fonts = list(args.fonts)
    if args.list:
        fonts += [l for l in Path(args.list).read_text().splitlines() if l.strip()]
    if not fonts:
        parser.error("no fonts given")
    if not os.path.exists(args.ttf2ufo):
        parser.error(f"{args.ttf2ufo} not found; run cargo build --release")

    cache_root = Path(os.environ.get("TTF2UFO_CACHE", Path.home() / ".cache/ttf2ufo"))
    reference = fingerprint(args.plain)
    cache = cache_root / "extractufo" / reference
    cache.mkdir(parents=True, exist_ok=True)

    def one(font):
        key = hashlib.sha256(Path(font).read_bytes()).hexdigest()
        entry = cache / f"{key}.json"
        if entry.exists():
            ref = json.loads(entry.read_text())
        else:
            ref = run_reference(font, args.plain, args.timeout, reference)
            if ref.get("error") == CHANGED:
                sys.exit(f"{CHANGED}; nothing more cached, rerun it")
            if not ref.get("error", "").startswith("timed out"):
                entry.write_text(json.dumps(ref, indent=0, sort_keys=True))
        status, detail = compare(ref, run_ttf2ufo(args.ttf2ufo, font))
        if status == "DIFF" and args.keep:
            dest = Path(args.keep) / key[:12]
            dest.mkdir(parents=True, exist_ok=True)
            (dest / "font.txt").write_text(font + "\n")
            for name in ["ref.ufo", "rs.ufo"]:
                subprocess.run(["rm", "-rf", str(dest / name)])
            run_reference(font, args.plain, args.timeout, reference, save=str(dest / "ref.ufo"))
            run_ttf2ufo(args.ttf2ufo, font, save=str(dest / "rs.ufo"))
            detail += f" (kept in {dest})"
        return font, status, detail

    counts = {}
    pool = concurrent.futures.ThreadPoolExecutor(args.jobs)
    try:
        for font, status, detail in pool.map(one, fonts):
            counts[status] = counts.get(status, 0) + 1
            print(f"{status} {font}" + (f": {detail}" if detail else ""), flush=True)
    finally:
        pool.shutdown(cancel_futures=True)
    print(", ".join(f"{n} {s}" for s, n in sorted(counts.items())), f"(cache: {cache})")


if __name__ == "__main__":
    main()
