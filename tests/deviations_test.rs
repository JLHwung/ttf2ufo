//! Where ttf2ufo deliberately differs from extractufo 0.8.1, which fails or
//! drops data on these fonts. tests/data/regenerate.py builds them.

use ttf2ufo::plist::{Dict, Value};
use ttf2ufo::ufo::{Anchor, Ufo};

fn extract(name: &str) -> Ufo {
    let path = format!(
        "{}/tests/data/deviations/{name}.ttf",
        env!("CARGO_MANIFEST_DIR")
    );
    ttf2ufo::extract(&std::fs::read(path).unwrap()).unwrap()
}

fn anchors(ufo: &Ufo, glyph: &str) -> Vec<Anchor> {
    ufo.glyph(glyph).expect(glyph).anchors.clone()
}

fn anchor(x: i64, y: i64, name: &str) -> Anchor {
    Anchor {
        x,
        y,
        name: name.into(),
    }
}

/// extractor 0.8.1 drops mark anchors that aren't format 1
/// (robotools/extractor#80); base anchors of any format it keeps.
#[test]
fn mark_anchors_of_any_format() {
    let ufo = extract("MarkAnchorFormat3");
    assert_eq!(anchors(&ufo, "a"), [anchor(250, 520, "Anchor-0")]);
    assert_eq!(anchors(&ufo, "acutecomb"), [anchor(0, 500, "_Anchor-0")]);
    assert_eq!(anchors(&ufo, "gravecomb"), [anchor(0, 510, "_Anchor-0")]);
}

/// fontFeatures 1.9 crashes on a one-glyph class 0 (TypeError: 'set' object
/// is not subscriptable, simoncozens/fontFeatures#75).
#[test]
fn one_glyph_class_0() {
    let ufo = extract("Class0OneGlyph");
    assert!(
        ufo.features
            .contains("sub a' lookup SingleSubstitution1 .notdef;"),
        "{}",
        ufo.features
    );
    let ufo = extract("PairClass0OneGlyph");
    assert!(
        ufo.features.contains("pos [a b] e -20;"),
        "{}",
        ufo.features
    );
}

/// extractor 0.8.1 fails on a name record it can't decode; its master skips
/// the record (robotools/extractor#78).
#[test]
fn undecodable_name_record_is_skipped() {
    let ufo = extract("UndecodableName");
    let Some(Value::Array(records)) = ufo.info.get("openTypeNameRecords") else {
        panic!("no openTypeNameRecords");
    };
    let mac_arabic: Vec<_> = records
        .iter()
        .filter(|r| {
            let Value::Dict(d) = r else { return false };
            d.get("platformID") == Some(&Value::Int(1))
                && d.get("encodingID") == Some(&Value::Int(4))
        })
        .collect();
    assert!(mac_arabic.is_empty(), "{mac_arabic:?}");
    assert_eq!(ufo.info.get("familyName"), Some(&Value::Str("Test".into())));
}

/// extractor keeps only fsSelection bits 1-4; UFO 3 and ufoLib also allow
/// 7-9 (USE_TYPO_METRICS, WWS, OBLIQUE).
#[test]
fn fs_selection_bits_7_to_9() {
    let ufo = extract("FsSelectionBits");
    let bits = [1, 7, 8, 9].map(Value::Int).to_vec();
    assert_eq!(
        ufo.info.get("openTypeOS2Selection"),
        Some(&Value::Array(bits))
    );
}

/// The sample text is name ID 19; extractor reads ID 20, the PostScript CID
/// findfont name.
#[test]
fn sample_text_is_name_id_19() {
    let ufo = extract("SampleTextName");
    assert_eq!(
        ufo.info.get("openTypeNameSampleText"),
        Some(&Value::Str("Sample text".into()))
    );
}

/// extractor leaves out openTypeOS2FamilyClass.
#[test]
fn os2_family_class() {
    let ufo = extract("FamilyClass");
    assert_eq!(
        ufo.info.get("openTypeOS2FamilyClass"),
        Some(&Value::Array(vec![Value::Int(8), Value::Int(1)]))
    );
}

/// extractor leaves out GDEF glyph classes: no public.openTypeCategories,
/// and empty classes in features.fea's GlyphClassDef. A glyph name FEA
/// can't write is only left out of features.fea.
#[test]
fn gdef_glyph_classes() {
    let ufo = extract("GdefCategories");
    let categories = [
        ("a", "base"),
        ("f_i", "ligature"),
        ("acutecomb", "mark"),
        ("a.part", "component"),
        ("semi;colon", "base"),
    ]
    .into_iter()
    .map(|(g, c)| (g.to_string(), Value::Str(c.into())))
    .collect();
    assert_eq!(
        ufo.lib.get("public.openTypeCategories"),
        Some(&Value::Dict(categories))
    );
    assert!(
        ufo.features
            .contains("GlyphClassDef [a], [f_i], [acutecomb], [a.part];"),
        "{}",
        ufo.features
    );
}

/// extractor leaves out the 'meta' table.
#[test]
fn meta_table() {
    let ufo = extract("Meta");
    let tags = |tags: &[&str]| Value::Array(tags.iter().map(|t| Value::from(*t)).collect());
    let meta = [
        ("appl", Value::Data((0..100).collect())),
        ("bild", Value::Data(Vec::new())),
        ("dlng", tags(&["Latn", "Cyrl", "Hans"])),
        ("priv", Value::Data(b"private".to_vec())),
        ("slng", tags(&["Latn", "Grek"])),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_string(), v))
    .collect();
    assert_eq!(ufo.lib.get("public.openTypeMeta"), Some(&Value::Dict(meta)));
}

/// extractor doesn't read OVERLAP_SIMPLE, and takes the last component's
/// OVERLAP_COMPOUND, which belongs on the first.
#[test]
fn overlap_flags() {
    let ufo = extract("OverlapFlags");
    let overlap = |glyph: &str| {
        ufo.glyph(glyph)
            .unwrap()
            .lib
            .get("public.truetype.overlap")
            .cloned()
    };
    assert_eq!(overlap("square"), Some(Value::Bool(true)));
    assert_eq!(overlap("plain"), None);
    assert_eq!(overlap("both"), Some(Value::Bool(true)));
}

/// extractor merges every 'kern' subtable, the last value of a pair
/// winning; only horizontal subtables are kerning, and their values add up
/// unless a subtable overrides.
#[test]
fn kern_coverage() {
    let ufo = extract("KernCoverage");
    let a: Dict = [
        ("B".to_string(), Value::Int(-60)),
        ("C".to_string(), Value::Int(-5)),
    ]
    .into_iter()
    .collect();
    let expected: Dict = [("A".to_string(), Value::Dict(a))].into_iter().collect();
    assert_eq!(ufo.kerning, expected);
}

/// fontFeatures leaves GDEF ligature carets out of features.fea.
#[test]
fn ligature_carets() {
    let ufo = extract("LigatureCarets");
    let gdef = "table GDEF {
    GlyphClassDef [], [], [], [];
    LigatureCaretByPos f_i 300;
    LigatureCaretByPos f_f_i 250 500;
    LigatureCaretByIndex c_t 3;
} GDEF;
";
    assert!(ufo.features.contains(gdef), "{}", ufo.features);
}

/// extractor makes no anchors of GDEF ligature carets; in UFO 3 they are
/// `caret_` anchors. A caret at a contour point is where fontTools draws
/// the point, and is left out when the glyph has no such point.
#[test]
fn ligature_caret_anchors() {
    let ufo = extract("LigatureCarets");
    assert_eq!(anchors(&ufo, "f_i"), [anchor(300, 0, "caret_1")]);
    assert_eq!(
        anchors(&ufo, "f_f_i"),
        [anchor(250, 0, "caret_1"), anchor(500, 0, "caret_2")]
    );
    assert_eq!(anchors(&ufo, "c_t"), [anchor(100, 0, "caret_1")]);
    assert_eq!(anchors(&ufo, "mixed"), [anchor(100, 0, "caret_1")]);
    assert_eq!(anchors(&ufo, "empty"), []);
    assert_eq!(anchors(&ufo, "semi;lig"), [anchor(100, 0, "caret_1")]);
}

/// fontFeatures leaves feature parameters out of features.fea.
#[test]
fn feature_params() {
    let ufo = extract("FeatureParams");
    for expected in [
        "    featureNames {
        name 1 \"caf\\8e\";
        name \"Alternate \\0022a\\0022 \\005c caf\\00e9\";
        name 3 1 1041 \"\\4ee3\\66ff\";
    };
",
        "                ParamUILabelNameID {
            name \"Second\";
        };

        Character 0x61;
        Character 0x1f600;
    };
",
        "feature size {
    parameters 10.0 3 80 139;
    sizemenuname 1 \"Text Mac\";
    sizemenuname \"Text\";
} size;
",
        // a UINameID of 0 says nothing
        "feature ss02 {
    script DFLT;",
    ] {
        assert!(ufo.features.contains(expected), "{}", ufo.features);
    }
}

/// fontFeatures leaves the BASE table out of features.fea.
#[test]
fn base_table() {
    let ufo = extract("BaseTable");
    let base = "table BASE {
    HorizAxis.BaseTagList ideo romn;
    HorizAxis.BaseScriptList hani ideo -120 0, latn romn -120 0;
HorizAxis.MinMax latn dflt -300, 900;

HorizAxis.MinMax latn TRK -310, 910;
    VertAxis.BaseTagList ideo romn;
    VertAxis.BaseScriptList hani ideo 0 120;
} BASE;
";
    assert!(ufo.features.contains(base), "{}", ufo.features);
}

/// fontFeatures doesn't unparse mark-to-ligature lookups.
#[test]
fn mark_to_ligature() {
    let ufo = extract("MarkToLigature");
    for expected in [
        "markClass [acutecomb gravecomb] <anchor 0 500> @MarkToLigature1_0;",
        "markClass dotbelowcomb <anchor 0 -50> @MarkToLigature1_1;",
        "        pos ligature f_f_i
                <anchor 100 700> mark @MarkToLigature1_0
            ligComponent
                <anchor NULL>
            ligComponent
                <anchor 500 700> mark @MarkToLigature1_0
                <anchor 500 -100> mark @MarkToLigature1_1;",
    ] {
        assert!(ufo.features.contains(expected), "{}", ufo.features);
    }
}

/// extractor takes anchors from mark-to-base and mark-to-mark lookups only.
/// Mark-to-ligature anchors get the component number, as ufo2ft reads them.
#[test]
fn mark_to_ligature_anchors() {
    let ufo = extract("MarkToLigature");
    assert_eq!(
        anchors(&ufo, "f_i"),
        [
            anchor(150, 700, "Anchor-0_1"),
            anchor(400, 700, "Anchor-0_2"),
            anchor(150, -100, "Anchor-1_1"),
        ]
    );
    assert_eq!(
        anchors(&ufo, "f_f_i"),
        [
            anchor(100, 700, "Anchor-0_1"),
            anchor(500, 700, "Anchor-0_3"),
            anchor(500, -100, "Anchor-1_3"),
        ]
    );
    assert_eq!(anchors(&ufo, "gravecomb"), [anchor(0, 500, "_Anchor-0")]);
    assert_eq!(anchors(&ufo, "dotbelowcomb"), [anchor(0, -50, "_Anchor-1")]);
}

/// extractor takes no anchors from cursive lookups.
#[test]
fn cursive_anchors() {
    let ufo = extract("Cursive");
    assert_eq!(
        anchors(&ufo, "a"),
        [
            anchor(0, 0, "entry.1.RTL"),
            anchor(500, 100, "exit.1.RTL"),
            anchor(5, 5, "entry.2.LTR"),
            anchor(495, 105, "exit.2.LTR"),
        ]
    );
    assert_eq!(anchors(&ufo, "b"), [anchor(400, 50, "exit.1.RTL")]);
    assert_eq!(anchors(&ufo, "c"), [anchor(10, 20, "entry.2.LTR")]);
}

/// fontinfo.plist has no field for OS/2 version 5's optical size range;
/// features.fea can hold it, in twips.
#[test]
fn optical_size() {
    let ufo = extract("OpticalSize");
    let os2 = "table OS/2 {
    LowerOpSize 120;
    UpperOpSize 240;
} OS/2;
";
    assert!(ufo.features.contains(os2), "{}", ufo.features);
}

fn kerning(ufo: &Ufo) -> Vec<(String, String, i64)> {
    let mut out = Vec::new();
    for (left, row) in &ufo.kerning {
        let Value::Dict(row) = row else {
            panic!("{row:?}")
        };
        for (right, value) in row {
            let Value::Int(value) = value else {
                panic!("{value:?}")
            };
            out.push((left.clone(), right.clone(), *value));
        }
    }
    out
}

/// extractor fails on 'kern' subtables other than format 0. Class-based
/// ones (format 2, Apple's format 3) are read as pairs, added to the
/// others; format 1 is skipped.
#[test]
fn class_based_kern_subtables() {
    let pair = |l: &str, r: &str, v| (l.to_string(), r.to_string(), v);
    assert_eq!(
        kerning(&extract("KernClasses")),
        [
            pair("A", "C", -15),
            pair("B", "C", -20),
            pair("B", "D", -30)
        ]
    );
    let apple = kerning(&extract("KernClassesApple"));
    assert_eq!(apple.len(), 10, "{apple:?}");
    assert!(apple.contains(&pair("A", "B", -15)), "{apple:?}");
    assert!(apple.contains(&pair("B", "D", 25)), "{apple:?}");
}

/// ufoLib2 rejects a weight class outside 1-1000, so extractor fails on it.
#[test]
fn weight_class_0_is_left_out() {
    let ufo = extract("WeightClass0");
    assert_eq!(ufo.info.get("openTypeOS2WeightClass"), None);
}

/// extractor fails on a font without an OS/2 table.
#[test]
fn no_os2_table() {
    let ufo = extract("NoOS2");
    assert_eq!(ufo.info.get("openTypeOS2WeightClass"), None);
    assert_eq!(ufo.info.get("familyName"), Some(&Value::Str("Test".into())));
}

/// extractor fails on a GPOS table with a null FeatureList; it has no
/// kerning, so the 'kern' table's is used.
#[test]
fn null_feature_list() {
    let ufo = extract("NullFeatureList");
    assert_eq!(kerning(&ufo), [("A".into(), "B".into(), -20)]);
}

/// A name record with a control character makes extractor's UFO
/// unwritable; it is skipped like an undecodable one.
#[test]
fn control_character_name_record_is_skipped() {
    let ufo = extract("ControlCharacterName");
    assert_eq!(
        ufo.info.get("openTypeNameUniqueID"),
        Some(&Value::Str("Unique".into()))
    );
}

/// extractor fails on name records with the same IDs: it sorts them, and
/// can't compare two. In UFO 3 the last one counts.
#[test]
fn last_of_duplicate_name_records() {
    let ufo = extract("DuplicateNames");
    let last = Value::Str("B last".into());
    assert_eq!(ufo.info.get("openTypeNameDesigner"), Some(&last));
    let Some(Value::Array(records)) = ufo.info.get("openTypeNameRecords") else {
        panic!("no name records")
    };
    let designers: Vec<&Value> = records
        .iter()
        .filter_map(|record| match record {
            Value::Dict(record) if record["nameID"] == Value::Int(9) => Some(&record["string"]),
            _ => None,
        })
        .collect();
    assert_eq!(designers, [&last]);
}

/// extractor keeps every zero kerning value. UFO 3 stores one only for an
/// exception: A C is one to the class pair, A X and X A are to nothing. In
/// a 'kern' table, which has no classes, no zero is one, whether it is
/// stored or the sum of two subtables' values.
#[test]
fn zero_kerning_values() {
    let pair = |l: &str, r: &str, v| (l.to_string(), r.to_string(), v);
    assert_eq!(
        kerning(&extract("ZeroKerning")),
        [
            pair("A", "C", 0),
            pair("B", "X", -10),
            pair("public.kern1.A", "public.kern2.C", -50)
        ]
    );
    assert_eq!(kerning(&extract("ZeroKernTable")), [pair("A", "C", -5)]);
}

/// extractor writes fontTools' floats; UFO 3 asks for an integer where a
/// float is a whole number: the italic angle, a component's scale, and a
/// vertical origin that comes from float arithmetic. Other floats stay.
#[test]
fn whole_floats_are_integers() {
    let ufo = extract("WholeNumbers");
    assert_eq!(ufo.info.get("italicAngle"), Some(&Value::Int(-12)));
    let origin = |glyph: &str| ufo.glyph(glyph).expect(glyph).lib["public.verticalOrigin"].clone();
    assert_eq!(origin("tall"), Value::Int(121));
    assert_eq!(origin("arch"), Value::Int(120));
    assert_eq!(origin("flipped"), Value::Int(121));
    assert_eq!(origin("half"), Value::Real(70.5));
    let glif = |glyph: &str| ufo.glyph(glyph).expect(glyph).to_glif();
    let flipped = "<component base=\"tall\" xScale=\"-1\" xOffset=\"500\" identifier";
    assert!(glif("flipped").contains(flipped), "{}", glif("flipped"));
    let half = "<component base=\"tall\" xScale=\"0.5\" yScale=\"0.5\" identifier";
    assert!(glif("half").contains(half), "{}", glif("half"));
}
