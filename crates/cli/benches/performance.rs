//! Probe CLI performance benchmarks.

use std::{hint::black_box, process::Command, time::Duration};

use criterion::{BatchSize, BenchmarkId, Criterion, Throughput};
use probe_core::Workspace;
use probe_opencollection::{load_workspace_from_str, parse};

#[path = "support/fixtures.rs"]
mod fixtures;

use fixtures::{WORKSPACE_SIZES, bundled_workspace};

fn parsing(criterion: &mut Criterion) {
    let mut group = criterion.benchmark_group("opencollection_parsing");
    group.sample_size(10);
    group.measurement_time(Duration::from_secs(3));

    for request_count in WORKSPACE_SIZES {
        let source = bundled_workspace(request_count);
        group.throughput(Throughput::Elements(request_count as u64));
        group.bench_with_input(
            BenchmarkId::from_parameter(request_count),
            &source,
            |bencher, source| {
                bencher.iter(|| {
                    if let Ok(parsed) = parse(black_box(source)) {
                        black_box(parsed);
                    }
                });
            },
        );
    }
    group.finish();
}

fn workspace_construction(criterion: &mut Criterion) {
    let mut group = criterion.benchmark_group("workspace_construction");
    group.sample_size(10);
    group.measurement_time(Duration::from_secs(3));

    for request_count in WORKSPACE_SIZES {
        let source = bundled_workspace(request_count);
        let Ok(parsed) = parse(&source) else {
            continue;
        };
        let collection = parsed.into_collection();
        group.throughput(Throughput::Elements(request_count as u64));
        group.bench_function(BenchmarkId::from_parameter(request_count), |bencher| {
            bencher.iter_batched(
                || collection.clone(),
                |collection| Workspace::from_collection(black_box(collection)),
                BatchSize::SmallInput,
            );
        });
    }
    group.finish();
}

fn request_lookup(criterion: &mut Criterion) {
    let mut group = criterion.benchmark_group("request_lookup");

    for request_count in WORKSPACE_SIZES {
        let source = bundled_workspace(request_count);
        let Ok(loaded) = load_workspace_from_str(&source) else {
            continue;
        };
        let keys: Vec<_> = loaded
            .requests()
            .iter()
            .map(|request| request.key())
            .collect();
        let mut index = 0;
        group.bench_function(BenchmarkId::from_parameter(request_count), |bencher| {
            bencher.iter(|| {
                let Some(key) = keys.get(index % keys.len()).copied() else {
                    return;
                };
                index = index.wrapping_add(997);
                if let Some(request) = loaded.workspace().request(black_box(key)) {
                    black_box(request);
                }
            });
        });
    }
    group.finish();
}

fn cli_startup(criterion: &mut Criterion) {
    let probe = env!("CARGO_BIN_EXE_probe");
    criterion.bench_function("cli_startup/help", |bencher| {
        bencher.iter(|| {
            let Ok(output) = Command::new(probe).arg("--help").output() else {
                return;
            };
            assert!(output.status.success(), "probe --help should succeed");
            black_box(output);
        });
    });
}

fn performance() {
    let mut criterion = Criterion::default().configure_from_args();
    parsing(&mut criterion);
    workspace_construction(&mut criterion);
    request_lookup(&mut criterion);
    cli_startup(&mut criterion);
}

fn main() {
    performance();
    Criterion::default().configure_from_args().final_summary();
}
