//! `Ufo::save` and `Ufo::sync` put on disk exactly the files that
//! `Ufo::to_files` returns.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use ttf2ufo::ufo::Ufo;

/// A directory for one test's output, removed when dropped.
struct Scratch(PathBuf);

impl Scratch {
    fn new(test: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("ttf2ufo-{test}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Scratch(dir)
    }

    fn ufo(&self) -> PathBuf {
        self.0.join("Font.ufo")
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn extract(font: &str) -> Ufo {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/data/fonts")
        .join(font);
    ttf2ufo::extract(&std::fs::read(path).unwrap()).unwrap()
}

fn read_tree(root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut files = BTreeMap::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                stack.push(path);
            } else {
                let content = std::fs::read(&path).unwrap();
                files.insert(path.strip_prefix(root).unwrap().to_path_buf(), content);
            }
        }
    }
    files
}

/// The files that differ between two trees, by path.
fn differences(
    actual: &BTreeMap<PathBuf, Vec<u8>>,
    expected: &BTreeMap<PathBuf, Vec<u8>>,
) -> Vec<PathBuf> {
    let paths = actual.keys().chain(expected.keys());
    let mut different: Vec<PathBuf> = paths
        .filter(|path| actual.get(*path) != expected.get(*path))
        .cloned()
        .collect();
    different.dedup();
    different
}

#[test]
fn save_writes_the_files_of_to_files() {
    for font in [
        "IBM Plex Serif-Text-FL.ttf",
        "UVSTest.ttf",
        "KoreanMakeupName.ttf",
    ] {
        let scratch = Scratch::new("save");
        let ufo = extract(font);
        ufo.save(&scratch.ufo()).unwrap();
        let expected = ufo.to_files().unwrap();
        assert!(expected.len() > 5, "{font}");
        assert_eq!(
            differences(&read_tree(&scratch.ufo()), &expected),
            Vec::<PathBuf>::new(),
            "{font}"
        );
        // like extractufo, save does not overwrite
        assert!(ufo.save(&scratch.ufo()).is_err(), "{font}");
    }
}

#[test]
fn sync_creates_a_missing_package() {
    let scratch = Scratch::new("sync-new");
    let ufo = extract("IBM Plex Serif-Text-FL.ttf");
    let expected = ufo.to_files().unwrap();
    assert_eq!(ufo.sync(&scratch.ufo()).unwrap(), (expected.len(), 0));
    assert_eq!(
        differences(&read_tree(&scratch.ufo()), &expected),
        Vec::<PathBuf>::new()
    );
}

#[test]
fn sync_rewrites_only_what_changed() {
    let scratch = Scratch::new("sync");
    let root = scratch.ufo();
    let ufo = extract("IBM Plex Serif-Text-FL.ttf");
    let expected = ufo.to_files().unwrap();
    ufo.save(&root).unwrap();
    assert_eq!(ufo.sync(&root).unwrap(), (0, 0));

    // every file is old, to see which ones sync writes
    let old = SystemTime::now() - Duration::from_secs(3600);
    for path in expected.keys() {
        let file = std::fs::File::options()
            .write(true)
            .open(root.join(path))
            .unwrap();
        file.set_modified(old).unwrap();
    }

    // a file with other content of the same length, a longer one, a shorter
    // one, a missing one, and two that the font doesn't produce
    let glifs: Vec<&PathBuf> = expected
        .keys()
        .filter(|path| path.extension().is_some_and(|e| e == "glif"))
        .collect();
    let (same_length, longer, shorter, missing) = (glifs[0], glifs[1], glifs[2], glifs[3]);
    let mut content = expected[same_length].clone();
    let last = content.len() - 2;
    content[last] = b'#';
    std::fs::write(root.join(same_length), content).unwrap();
    let mut content = expected[longer].clone();
    content.push(b'\n');
    std::fs::write(root.join(longer), content).unwrap();
    std::fs::write(root.join(shorter), b"").unwrap();
    std::fs::remove_file(root.join(missing)).unwrap();
    std::fs::write(root.join("glyphs/stale_.glif"), b"stale").unwrap();
    std::fs::write(root.join("kerning.plist.bak"), b"stale").unwrap();
    std::fs::write(root.join("fontinfo.plist"), b"changed").unwrap();

    assert_eq!(ufo.sync(&root).unwrap(), (5, 2));
    assert_eq!(
        differences(&read_tree(&root), &expected),
        Vec::<PathBuf>::new()
    );
    let rewritten = [
        same_length,
        longer,
        shorter,
        missing,
        &PathBuf::from("fontinfo.plist"),
    ];
    for path in expected.keys() {
        let modified = std::fs::metadata(root.join(path))
            .unwrap()
            .modified()
            .unwrap();
        let kept = modified < SystemTime::now() - Duration::from_secs(1800);
        assert_eq!(kept, !rewritten.contains(&path), "{}", path.display());
    }
    assert_eq!(ufo.sync(&root).unwrap(), (0, 0));
}

#[test]
fn glif_is_the_file_of_to_files() {
    let ufo = extract("IBM Plex Serif-Text-ufo2ft.ttf");
    let files = ufo.to_files().unwrap();
    let glifs: Vec<&Vec<u8>> = files
        .iter()
        .filter(|(path, _)| path.extension().is_some_and(|e| e == "glif"))
        .map(|(_, content)| content)
        .collect();
    assert_eq!(glifs.len(), ufo.glyphs.len());
    for glyph in &ufo.glyphs {
        let glif = glyph.to_glif().into_bytes();
        assert!(glifs.contains(&&glif), "{}", glyph.name);
    }
}
