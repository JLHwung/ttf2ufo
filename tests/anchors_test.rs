//! Mark anchors of every format, unlike extractor 0.8.1, which skips mark
//! anchors that aren't format 1 (robotools/extractor#80).

use ttf2ufo::ufo::Anchor;

fn anchors(ufo: &ttf2ufo::ufo::Ufo, glyph: &str) -> Vec<Anchor> {
    ufo.glyph(glyph).expect(glyph).anchors.clone()
}

fn anchor(x: i64, y: i64, name: &str) -> Anchor {
    Anchor {
        x,
        y,
        name: name.into(),
    }
}

#[test]
fn mark_anchors_of_any_format() {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/data/anchors/MarkAnchorFormat3.ttf"
    );
    let ufo = ttf2ufo::extract(&std::fs::read(path).unwrap()).unwrap();
    // format 3 base anchor: extractor keeps these too
    assert_eq!(anchors(&ufo, "a"), [anchor(250, 520, "Anchor-0")]);
    // format 3 mark anchor: extractor 0.8.1 drops it
    assert_eq!(anchors(&ufo, "acutecomb"), [anchor(0, 500, "_Anchor-0")]);
    // format 1 mark anchor
    assert_eq!(anchors(&ufo, "gravecomb"), [anchor(0, 510, "_Anchor-0")]);
}
