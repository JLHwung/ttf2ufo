//! The fonts the benchmarks run on.

use std::path::Path;

/// A font to benchmark: a short label for the report and the file's bytes.
pub struct Font {
    pub label: String,
    pub data: Vec<u8>,
}

/// The fonts checked in under `tests/data/fonts` that are big enough to
/// measure, then every font `TTF2UFO_BENCH_FONTS` names (paths separated by
/// `:`), so that large fonts can be measured without being checked in.
pub fn fonts() -> Vec<Font> {
    let bundled = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/fonts");
    let mut paths = vec![
        bundled.join("IBM Plex Serif-Text-FL.ttf"),
        bundled.join("IBM Plex Serif-Text-ufo2ft.ttf"),
    ];
    if let Some(extra) = std::env::var_os("TTF2UFO_BENCH_FONTS") {
        paths.extend(std::env::split_paths(&extra).filter(|p| !p.as_os_str().is_empty()));
    }
    paths.into_iter().map(|path| load(&path)).collect()
}

fn load(path: &Path) -> Font {
    let data = std::fs::read(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let stem = path.file_stem().unwrap_or_default().to_string_lossy();
    // criterion uses the label as a directory name
    let label = stem.replace(|c: char| !c.is_ascii_alphanumeric() && c != '-', "_");
    Font { label, data }
}
