//! Writing and updating a UFO package on disk. These measure the file
//! system as much as ttf2ufo: a UFO is one file per glyph.
//!
//! - `save`: a new package (`ttf2ufo FONT.ttf`);
//! - `sync_unchanged`: `--update` on a package that is already up to date,
//!   which rewrites nothing;
//! - `sync_changed`: `--update` when one glyph in a hundred changed;
//! - `sync_new`: `--update` into an empty directory.
//!
//! Each also runs end to end from the font's bytes (`extract_and_…`), which
//! is what the command line does.
//!
//! Set `TTF2UFO_BENCH_DIR` to choose the directory (and so the file system)
//! the packages are written to; the default is the system's temporary
//! directory.

mod common;

use std::hint::black_box;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use criterion::{BenchmarkId, Criterion, Throughput, criterion_group, criterion_main};
use ttf2ufo::ufo::Ufo;

/// Time `routine` on a path that `prepare` set up just before, without
/// timing `prepare`.
fn timed(iters: u64, mut prepare: impl FnMut(), mut routine: impl FnMut()) -> Duration {
    let mut total = Duration::ZERO;
    for _ in 0..iters {
        prepare();
        let start = Instant::now();
        routine();
        total += start.elapsed();
    }
    total
}

/// A directory for benchmark output, removed when dropped.
struct Scratch(PathBuf);

impl Scratch {
    /// `TTF2UFO_BENCH_DIR`, or the system's temporary directory, holds the
    /// scratch directory: the file system it is on is what gets measured.
    fn new() -> Self {
        let root = std::env::var_os("TTF2UFO_BENCH_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        let dir = root.join(format!("ttf2ufo-bench-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Scratch(dir)
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn remove(path: &Path) {
    match std::fs::remove_dir_all(path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => panic!("{}: {e}", path.display()),
        _ => {}
    }
}

/// A copy of `ufo` in which one glyph in a hundred is wider.
fn changed(ufo: &Ufo) -> Ufo {
    let mut other = ufo.clone();
    for glyph in other.glyphs.iter_mut().step_by(100) {
        glyph.width += 1;
    }
    other
}

fn write(c: &mut Criterion) {
    let scratch = Scratch::new();
    let mut group = c.benchmark_group("write");
    // one iteration creates or reads every file of the package
    group
        .sample_size(10)
        .warm_up_time(Duration::from_secs(1))
        .measurement_time(Duration::from_secs(5));
    for font in common::fonts() {
        let ufo = ttf2ufo::extract(&font.data).unwrap();
        let other = changed(&ufo);
        let path = scratch.path(&format!("{}.ufo", font.label));
        group.throughput(Throughput::Elements(ufo.glyphs.len() as u64));

        group.bench_function(BenchmarkId::new("save", &font.label), |b| {
            b.iter_custom(|iters| timed(iters, || remove(&path), || ufo.save(&path).unwrap()))
        });
        group.bench_function(BenchmarkId::new("extract_and_save", &font.label), |b| {
            b.iter_custom(|iters| {
                timed(
                    iters,
                    || remove(&path),
                    || {
                        let ufo = ttf2ufo::extract(black_box(&font.data)).unwrap();
                        ufo.save(&path).unwrap()
                    },
                )
            })
        });
        group.bench_function(BenchmarkId::new("sync_new", &font.label), |b| {
            b.iter_custom(|iters| {
                timed(
                    iters,
                    || remove(&path),
                    || {
                        ufo.sync(&path).unwrap();
                    },
                )
            })
        });

        remove(&path);
        ufo.save(&path).unwrap();
        group.bench_function(BenchmarkId::new("sync_unchanged", &font.label), |b| {
            b.iter(|| assert_eq!(ufo.sync(&path).unwrap(), (0, 0)))
        });
        group.bench_function(
            BenchmarkId::new("extract_and_sync_unchanged", &font.label),
            |b| {
                b.iter(|| {
                    let ufo = ttf2ufo::extract(black_box(&font.data)).unwrap();
                    assert_eq!(ufo.sync(&path).unwrap(), (0, 0))
                })
            },
        );
        group.bench_function(BenchmarkId::new("sync_changed", &font.label), |b| {
            b.iter_custom(|iters| {
                timed(
                    iters,
                    || {
                        ufo.sync(&path).unwrap();
                    },
                    || {
                        let (written, removed) = other.sync(&path).unwrap();
                        assert!(written > 0 && removed == 0);
                    },
                )
            })
        });
        remove(&path);
    }
    group.finish();
}

criterion_group!(benches, write);
criterion_main!(benches);
