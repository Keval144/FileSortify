//! Criterion benchmarks for `filesortify-core::plan_sort`.
#![allow(missing_docs)]

use std::path::Path;
use std::time::{Duration, SystemTime};

use criterion::{black_box, criterion_group, criterion_main, BenchmarkId, Criterion};
use filesortify_core::{plan_sort, Config, DestIndex, DirEntryMeta, RuleSet};

fn make_entries(root: &Path, count: usize, mtime: SystemTime) -> Vec<DirEntryMeta> {
    let exts = [
        "pdf",
        "jpg",
        "png",
        "mp4",
        "mp3",
        "zip",
        "tar.gz",
        "rs",
        "py",
        "json",
        "csv",
        "docx",
        "mkv",
        "webp",
        "svg",
        "unknownext",
    ];
    (0..count)
        .map(|i| {
            let ext = exts[i % exts.len()];
            let name = format!("file_{i:05}.{ext}");
            DirEntryMeta {
                path: root.join(&name),
                file_name: name,
                is_file: true,
                is_dir: false,
                is_symlink: false,
                size: 1024 + i as u64,
                mtime,
            }
        })
        .collect()
}

fn bench_plan_sort(c: &mut Criterion) {
    let root = Path::new("/downloads");
    let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000);
    let now = t0 + Duration::from_secs(600);
    let mut config = Config::default();
    config.general.stability_check = false;
    let rules = RuleSet::compile(&config.rules, &config.ignore).unwrap();
    let dests = DestIndex::new(false);

    let mut group = c.benchmark_group("plan_sort");
    for size in [100usize, 1_000, 10_000] {
        let entries = make_entries(root, size, t0);
        group.bench_with_input(BenchmarkId::from_parameter(size), &entries, |b, data| {
            b.iter(|| {
                plan_sort(
                    black_box(root),
                    black_box(data),
                    black_box(&dests),
                    black_box(&rules),
                    black_box(&config),
                    black_box(now),
                    |_| false,
                    |_| true,
                )
            });
        });
    }
    group.finish();
}

criterion_group!(benches, bench_plan_sort);
criterion_main!(benches);
