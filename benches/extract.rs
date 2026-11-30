//! Extraction and serialization in memory: no file system involved.
//!
//! - `extract`: font bytes to [`ttf2ufo::ufo::Ufo`], the whole pipeline;
//! - `stage`: each step of `extract` on its own, to see where the time goes;
//! - `serialize`: the `Ufo` to the bytes of every file of the package, and
//!   the steps of that.
//!
//! Throughput is in glyphs, so fonts of different sizes can be compared.
//!
//! What a benchmark returns is dropped after its time is taken: freeing a
//! large font's glyphs takes about as long as reading them, and the command
//! line doesn't free them at all.

mod common;

use std::hint::black_box;

use criterion::{BenchmarkId, Criterion, Throughput, criterion_group, criterion_main};
use read_fonts::FontRef;
use ttf2ufo::{cmap, features, glyphs, info, instructions, layout, names, plist};

fn extract(c: &mut Criterion) {
    let mut group = c.benchmark_group("extract");
    for font in common::fonts() {
        let glyphs = ttf2ufo::extract(&font.data).unwrap().glyphs.len();
        group.throughput(Throughput::Elements(glyphs as u64));
        group.bench_with_input(
            BenchmarkId::from_parameter(&font.label),
            &font,
            |b, font| b.iter_with_large_drop(|| ttf2ufo::extract(black_box(&font.data)).unwrap()),
        );
    }
    group.finish();
}

fn stage(c: &mut Criterion) {
    for font in common::fonts() {
        let mut group = c.benchmark_group(format!("stage/{}", font.label));
        let f = FontRef::new(&font.data).unwrap();
        let order = names::glyph_order(&f).unwrap();
        let chars = cmap::char_map(&f, order.len()).unwrap();
        group.throughput(Throughput::Elements(order.len() as u64));

        group.bench_function("glyph_order", |b| {
            b.iter_with_large_drop(|| names::glyph_order(black_box(&f)).unwrap())
        });
        group.bench_function("info", |b| {
            b.iter_with_large_drop(|| info::extract_info(black_box(&f)).unwrap())
        });
        group.bench_function("cmap", |b| {
            b.iter_with_large_drop(|| cmap::char_map(black_box(&f), order.len()).unwrap())
        });
        group.bench_function("glyphs", |b| {
            b.iter_with_large_drop(|| {
                glyphs::extract_glyphs(black_box(&f), &order, &chars.unicodes).unwrap()
            })
        });
        group.bench_function("kerning", |b| {
            b.iter_with_large_drop(|| layout::extract_kerning(black_box(&f), &order).unwrap())
        });
        group.bench_function("features", |b| {
            b.iter_with_large_drop(|| features::extract_features(black_box(&f), &order).unwrap())
        });
        group.bench_function("anchors", |b| {
            b.iter_with_large_drop(|| layout::extract_anchors(black_box(&f), &order).unwrap())
        });
        group.bench_function("instructions", |b| {
            b.iter_with_large_drop(|| instructions::font_lib(black_box(&f)).unwrap())
        });
        group.finish();
    }
}

fn serialize(c: &mut Criterion) {
    for font in common::fonts() {
        let mut group = c.benchmark_group(format!("serialize/{}", font.label));
        let ufo = ttf2ufo::extract(&font.data).unwrap();
        group.throughput(Throughput::Elements(ufo.glyphs.len() as u64));

        // everything `save` does short of touching the disk
        group.bench_function("to_files", |b| {
            b.iter_with_large_drop(|| black_box(&ufo).to_files().unwrap())
        });
        group.bench_function("validate", |b| {
            b.iter(|| black_box(&ufo).validate().unwrap())
        });
        // on one thread, to measure the renderer rather than the thread pool
        group.bench_function("glif", |b| {
            b.iter(|| {
                ufo.glyphs
                    .iter()
                    .map(|g| black_box(g).to_glif().len())
                    .sum::<usize>()
            })
        });
        group.bench_function("lib_plist", |b| {
            b.iter(|| plist::dict_file(black_box(&ufo.lib)))
        });
        group.bench_function("kerning_plist", |b| {
            b.iter(|| plist::dict_file(black_box(&ufo.kerning)))
        });
        group.finish();
    }
}

criterion_group!(benches, extract, stage, serialize);
criterion_main!(benches);
