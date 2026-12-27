//! Concurrency fixture: N writers and M readers on one workspace store.
//! WAL + busy_timeout must let every write land and every read succeed.

use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    thread,
    time::Duration,
};

use lattice::{BodyInput, GcMode, HistoryQuery, LatticeConfig, NewRun, WorkspaceStore, now_ms};

const WRITERS: usize = 4;
const RUNS_PER_WRITER: usize = 25;
const READERS: usize = 2;

fn spawn_readers(
    root: &Arc<std::path::Path>,
    config: &LatticeConfig,
    stop: &Arc<AtomicBool>,
    reads: &Arc<AtomicUsize>,
) -> Vec<thread::JoinHandle<()>> {
    (0..READERS)
        .map(|_| {
            let root = Arc::clone(root);
            let config = config.clone();
            let stop = Arc::clone(stop);
            let reads = Arc::clone(reads);
            thread::spawn(move || {
                let Ok(store) = WorkspaceStore::open(&root, config) else {
                    return;
                };
                while !stop.load(Ordering::Relaxed) {
                    let rows = store.history(&HistoryQuery {
                        limit: 10,
                        ..HistoryQuery::default()
                    });
                    assert!(rows.is_ok(), "readers never block or fail under WAL");
                    if let Ok(rows) = rows {
                        for row in &rows {
                            assert!(store.response_body(row).is_ok(), "response_body failed");
                        }
                    }
                    reads.fetch_add(1, Ordering::Relaxed);
                    thread::sleep(Duration::from_millis(1));
                }
            })
        })
        .collect()
}

fn spawn_writers(
    root: &Arc<std::path::Path>,
    config: &LatticeConfig,
) -> Vec<thread::JoinHandle<()>> {
    (0..WRITERS)
        .map(|writer| {
            let root = Arc::clone(root);
            let config = config.clone();
            thread::spawn(move || {
                let Ok(store) = WorkspaceStore::open(&root, config) else {
                    return;
                };
                for index in 0..RUNS_PER_WRITER {
                    let path = format!("writer-{writer}.yml");
                    let body = format!("writer {writer} run {index} body payload");
                    let body_input = if index % 2 == 0 {
                        BodyInput::Bytes(body.as_bytes())
                    } else {
                        BodyInput::Bytes(b"small")
                    };
                    let recorded = store.record_run(&NewRun {
                        started_at: now_ms(),
                        duration_ms: Some(1),
                        request_path: &path,
                        request_hash: "hash",
                        method: "GET",
                        url: "http://127.0.0.1/",
                        status: Some(200),
                        res_body: body_input,
                        actor: "contention",
                        ..NewRun::default()
                    });
                    assert!(recorded.is_ok(), "writes retry within busy_timeout");
                }
            })
        })
        .collect()
}

#[test]
fn concurrent_writers_and_readers_never_lose_a_run() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let root: Arc<std::path::Path> = Arc::from(dir.path());
    let config = LatticeConfig {
        inline_body_max: 16,
        ..LatticeConfig::default()
    };
    // First open serializes schema creation before the race starts.
    WorkspaceStore::open(&root, config.clone())?;

    let stop = Arc::new(AtomicBool::new(false));
    let reads = Arc::new(AtomicUsize::new(0));
    let readers = spawn_readers(&root, &config, &stop, &reads);
    let writers = spawn_writers(&root, &config);

    for writer in writers {
        writer
            .join()
            .map_err(|err| format!("writer thread panicked: {err:?}"))?;
    }
    stop.store(true, Ordering::Relaxed);
    for reader in readers {
        reader
            .join()
            .map_err(|err| format!("reader thread panicked: {err:?}"))?;
    }

    let store = WorkspaceStore::open(&root, config)?;
    let count = store.count_runs()?;
    if count != (WRITERS * RUNS_PER_WRITER) as i64 {
        return Err(format!("expected {} runs, got {count}", WRITERS * RUNS_PER_WRITER).into());
    }
    if reads.load(Ordering::Relaxed) == 0 {
        return Err("expected at least one concurrent read".into());
    }
    let report = store.gc(GcMode::DryRun)?;
    if !report.orphans.is_empty() {
        return Err(format!("unexpected orphan blobs: {:?}", report.orphans).into());
    }
    Ok(())
}
