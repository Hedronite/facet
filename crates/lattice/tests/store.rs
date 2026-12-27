//! Workspace-store behavior: schema, threshold placement, the reader rule,
//! read-only SQL, and mark-and-sweep gc.

use std::fs;

use lattice::{
    BodyInput, EnvEntry, EnvironmentValue, GcMode, HistoryQuery, LatticeConfig, LatticeError,
    MachineStore, NewRun, Retention, SecretConfig, SessionQuery, SqlValue,
    WORKSPACE_SCHEMA_VERSION, WorkspaceStore, now_ms, sha256_hex,
};

fn config(threshold: u64) -> LatticeConfig {
    LatticeConfig {
        inline_body_max: threshold,
        ..LatticeConfig::default()
    }
}

fn run<'a>(path: &'a str, body: &'a [u8]) -> NewRun<'a> {
    NewRun {
        started_at: now_ms(),
        duration_ms: Some(12),
        request_path: path,
        request_hash: "deadbeef",
        method: "GET",
        url: "http://127.0.0.1/x",
        status: Some(200),
        res_body: BodyInput::Bytes(body),
        res_content_type: Some("text/plain"),
        ..NewRun::default()
    }
}

#[test]
fn open_connection_honors_wal_flag() {
    let wal_dir = tempfile::tempdir().unwrap();
    let store = WorkspaceStore::open(wal_dir.path(), LatticeConfig::default()).unwrap();
    let wal_db = wal_dir.path().join(".facet/lattice.db");
    // WAL is a file-mode: a fresh connection sees it.
    let wal_mode: String = rusqlite::Connection::open(&wal_db)
        .unwrap()
        .query_row("PRAGMA journal_mode", [], |row| row.get(0))
        .unwrap();
    assert_eq!(wal_mode, "wal");
    assert_eq!(
        pragma_busy_timeout(&store),
        5000,
        "default busy_timeout is 5 s"
    );

    let rollback_dir = tempfile::tempdir().unwrap();
    let store = WorkspaceStore::open(
        rollback_dir.path(),
        LatticeConfig {
            wal: false,
            busy_timeout_ms: 1234,
            ..LatticeConfig::default()
        },
    )
    .unwrap();
    let rollback_db = rollback_dir.path().join(".facet/lattice.db");
    let rollback_mode: String = rusqlite::Connection::open(&rollback_db)
        .unwrap()
        .query_row("PRAGMA journal_mode", [], |row| row.get(0))
        .unwrap();
    assert_eq!(rollback_mode, "delete");
    assert_eq!(pragma_busy_timeout(&store), 1234);
}

fn cell(result: &lattice::SqlResult, row: usize, col: usize) -> Option<&SqlValue> {
    result.rows.get(row).and_then(|r| r.get(col))
}

fn pragma_busy_timeout(store: &WorkspaceStore) -> i64 {
    // busy_timeout is per-connection; WorkspaceStore::query opens a
    // read-only connection and applies config.busy_timeout_ms to it.
    store
        .query("PRAGMA busy_timeout")
        .ok()
        .and_then(|res| res.rows.into_iter().next())
        .and_then(|row| row.into_iter().next())
        .and_then(|value| match value {
            SqlValue::Integer(n) => Some(n),
            _ => None,
        })
        .unwrap_or(-1)
}

#[test]
fn open_lays_down_the_facet_directory_and_schema() {
    let dir = tempfile::tempdir().unwrap();
    let store = WorkspaceStore::open(dir.path(), LatticeConfig::default()).unwrap();

    let facet = dir.path().join(".facet");
    assert!(facet.join("lattice.db").is_file());
    assert!(facet.join(".gitignore").is_file());
    assert!(facet.join("workspace.toml").is_file());
    assert!(lattice::is_ulid(store.workspace_id()));
    assert_eq!(store.schema_version().unwrap(), WORKSPACE_SCHEMA_VERSION);

    // Reopening keeps the identity and does not re-run migrations.
    let again = WorkspaceStore::open(dir.path(), LatticeConfig::default()).unwrap();
    assert_eq!(again.workspace_id(), store.workspace_id());
    assert_eq!(again.schema_version().unwrap(), WORKSPACE_SCHEMA_VERSION);

    let tables = again
        .query("SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name")
        .unwrap();
    let names: Vec<String> = tables
        .rows
        .iter()
        .filter_map(|row| match row.first() {
            Some(SqlValue::Text(text)) => Some(text.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(names, ["blobs", "runs", "schema_version"]);
}

#[test]
fn discover_walks_up_from_a_nested_path() {
    let dir = tempfile::tempdir().unwrap();
    WorkspaceStore::open(dir.path(), LatticeConfig::default()).unwrap();
    let nested = dir.path().join("users/deep");
    fs::create_dir_all(&nested).unwrap();
    let file = nested.join("list.yml");
    fs::write(&file, "x").unwrap();

    let found = WorkspaceStore::discover(&file).unwrap();
    assert_eq!(found, std::path::absolute(dir.path()).unwrap());
    assert!(WorkspaceStore::discover(&std::env::temp_dir().join("nope-facet")).is_none());
}

#[test]
fn bodies_land_inline_or_as_blobs_by_threshold() {
    let dir = tempfile::tempdir().unwrap();
    let store = WorkspaceStore::open(dir.path(), config(8)).unwrap();

    let small = store.record_run(&run("a.yml", b"tiny")).unwrap();
    assert_eq!(small.res_body.retention(), "inline");
    assert_eq!(small.res_body.len, Some(4));
    assert!(small.res_body.hash.is_none());
    assert_eq!(store.response_body(&small).unwrap().unwrap(), b"tiny");

    let big = store.record_run(&run("a.yml", b"not tiny at all")).unwrap();
    assert_eq!(big.res_body.retention(), "blob");
    let hash = big.res_body.hash.clone().unwrap();
    assert_eq!(hash, sha256_hex(b"not tiny at all"));
    assert!(store.blobs_dir().join(&hash).is_file());
    assert_eq!(
        store.response_body(&big).unwrap().unwrap(),
        b"not tiny at all"
    );

    let blob = store.blob(&hash).unwrap().unwrap();
    assert_eq!(blob.len, 15);
    assert_eq!(blob.content_type.as_deref(), Some("text/plain"));
    assert!(store.blob("0000").unwrap().is_none());

    // Identical bodies share one file and one registry row.
    let again = store.record_run(&run("b.yml", b"not tiny at all")).unwrap();
    assert_eq!(again.res_body.hash.as_deref(), Some(hash.as_str()));
    assert_eq!(fs::read_dir(store.blobs_dir()).unwrap().count(), 1);
    let registry = store.query("SELECT count(*) FROM blobs").unwrap();
    assert_eq!(cell(&registry, 0, 0), Some(&SqlValue::Integer(1)));

    // Unretained bodies keep their length and nothing else.
    let unretained = store
        .record_run(&NewRun {
            res_body: BodyInput::Unretained { len: 99 },
            ..run("c.yml", b"")
        })
        .unwrap();
    assert_eq!(unretained.res_body.retention(), "none");
    assert_eq!(unretained.res_body.len, Some(99));
    assert!(store.response_body(&unretained).unwrap().is_none());
}

#[test]
fn request_bodies_are_hash_only_regardless_of_size() {
    // v2: request bodies always live in a blob file keyed by
    // req_body_hash, never inline — even a 4-byte body at a 1 MiB threshold.
    let dir = tempfile::tempdir().unwrap();
    let store = WorkspaceStore::open(dir.path(), config(1 << 20)).unwrap();
    let recorded = store
        .record_run(&NewRun {
            req_body: BodyInput::Bytes(b"tiny"),
            ..run("a.yml", b"response")
        })
        .unwrap();
    assert_eq!(recorded.req_body.retention(), "blob");
    assert_eq!(recorded.req_body.len, Some(4));
    let hash = recorded.req_body.hash.clone().unwrap();
    assert_eq!(hash, sha256_hex(b"tiny"));
    assert!(store.blobs_dir().join(&hash).is_file());
    assert_eq!(store.request_body(&recorded).unwrap().unwrap(), b"tiny");
    // The inline column is gone: a direct SELECT must not find req_body.
    let cols = store
        .query("SELECT count(*) FROM pragma_table_info('runs') WHERE name = 'req_body'")
        .unwrap();
    assert_eq!(cell(&cols, 0, 0), Some(&SqlValue::Integer(0)));
}

fn seed_v1_inline_run(root: &std::path::Path) -> Result<(), Box<dyn std::error::Error>> {
    let facet = root.join(".facet");
    fs::create_dir_all(&facet)?;
    let conn = rusqlite::Connection::open(facet.join("lattice.db"))?;
    conn.execute_batch(include_str!("../migrations/workspace/0001_init.sql"))?;
    conn.execute(
        "INSERT INTO runs (id, started_at, request_path, request_hash, method, url, req_body, actor) \
         VALUES ('01J00000000000000000000001', 1, 'a.yml', 'deadbeef', 'POST', 'http://x', ?1, 'human')",
        [b"legacy-inline-req".as_slice()],
    )?;
    Ok(())
}

#[test]
fn v1_to_v2_migration_hydrates_inline_request_bodies() {
    let dir = tempfile::tempdir().unwrap();
    seed_v1_inline_run(dir.path()).unwrap();
    let store = WorkspaceStore::open(dir.path(), config(1 << 20)).unwrap();
    assert_eq!(store.schema_version().unwrap(), WORKSPACE_SCHEMA_VERSION);
    let migrated = store.run("01J00000000000000000000001").unwrap().unwrap();
    assert_eq!(migrated.req_body.retention(), "blob");
    assert_eq!(
        migrated.req_body.hash,
        Some(sha256_hex(b"legacy-inline-req"))
    );
    assert_eq!(
        store.request_body(&migrated).unwrap().as_deref(),
        Some(b"legacy-inline-req".as_slice())
    );
}

#[test]
fn reader_rule_never_branches_on_length() {
    let dir = tempfile::tempdir().unwrap();
    let store = WorkspaceStore::open(dir.path(), config(1 << 20)).unwrap();
    let recorded = store.record_run(&run("a.yml", b"short")).unwrap();
    assert_eq!(recorded.res_body.retention(), "inline");

    // A stale or misleading length must not steer reads away from the inline column.
    let db = dir.path().join(".facet/lattice.db");
    let conn = rusqlite::Connection::open(&db).unwrap();
    conn.execute(
        "UPDATE runs SET res_body_len = 999999 WHERE id = ?1",
        rusqlite::params![recorded.id],
    )
    .unwrap();
    drop(conn);

    let row = store.run(&recorded.id).unwrap().unwrap();
    assert_eq!(row.res_body.len, Some(999999));
    assert!(row.res_body.hash.is_none());
    assert_eq!(store.response_body(&row).unwrap().unwrap(), b"short");
}

#[test]
fn reader_rule_survives_a_threshold_change() {
    let dir = tempfile::tempdir().unwrap();
    // Written with a 4-byte threshold: 10 bytes becomes a blob.
    let blob_run = WorkspaceStore::open(dir.path(), config(4))
        .unwrap()
        .record_run(&run("a.yml", b"0123456789"))
        .unwrap();
    // Written with a 1 MiB threshold: the same 10 bytes stay inline.
    let inline_run = WorkspaceStore::open(dir.path(), config(1 << 20))
        .unwrap()
        .record_run(&run("a.yml", b"0123456789"))
        .unwrap();

    // A reader with yet another threshold reads both by the hash column.
    let reader = WorkspaceStore::open(dir.path(), config(0)).unwrap();
    let blob_row = reader.run(&blob_run.id).unwrap().unwrap();
    let inline_row = reader.run(&inline_run.id).unwrap().unwrap();
    assert_eq!(blob_row.res_body.len, inline_row.res_body.len);
    assert_eq!(blob_row.res_body.retention(), "blob");
    assert_eq!(inline_row.res_body.retention(), "inline");
    assert_eq!(
        reader.response_body(&blob_row).unwrap().unwrap(),
        b"0123456789"
    );
    assert_eq!(
        reader.response_body(&inline_row).unwrap().unwrap(),
        b"0123456789"
    );
}

fn hist_count(
    store: &WorkspaceStore,
    query: &HistoryQuery,
) -> Result<usize, lattice::LatticeError> {
    store.history(query).map(|rows| rows.len())
}

#[test]
fn history_filters_and_orders_newest_first() {
    let dir = tempfile::tempdir().unwrap();
    let store = WorkspaceStore::open(dir.path(), config(1 << 20)).unwrap();
    for (started_at, actor, status, path, body) in [
        (1_000, "human", 200, "a.yml", b"1"),
        (1_001, "agent-x", 500, "b.yml", b"2"),
        (1_002, "human", 200, "a.yml", b"3"),
    ] {
        store
            .record_run(&NewRun {
                started_at,
                actor,
                status: Some(status),
                ..run(path, body)
            })
            .unwrap();
    }
    assert_history_filters(&store).unwrap();
}

fn assert_history_filters(store: &WorkspaceStore) -> Result<(), Box<dyn std::error::Error>> {
    let base = HistoryQuery {
        limit: 10,
        ..HistoryQuery::default()
    };
    let all = store.history(&base)?;
    if (
        all.len(),
        all.first().map(|r| r.started_at),
        all.get(2).map(|r| r.started_at),
    ) != (3, Some(1_002), Some(1_000))
    {
        return Err("bad ordering".into());
    }
    assert_history_predicates(store, base)
}

fn assert_history_predicates(
    store: &WorkspaceStore,
    base: HistoryQuery,
) -> Result<(), Box<dyn std::error::Error>> {
    type QueryCheck = (&'static str, fn(&mut HistoryQuery), usize);
    let checks: &[QueryCheck] = &[
        ("path", |q| q.request_path = Some("a.yml".into()), 2),
        ("actor", |q| q.actor = Some("agent-x".into()), 1),
        ("since", |q| q.since = Some(1_001), 2),
        ("limit", |q| q.limit = 1, 1),
    ];
    for (label, mutate, expected) in checks {
        let mut query = base.clone();
        mutate(&mut query);
        if hist_count(store, &query)? != *expected {
            return Err((*label).into());
        }
    }
    let failures = store.history(&HistoryQuery {
        status: Some(500),
        ..base
    })?;
    if failures.first().map(|r| r.request_path.as_str()) != Some("b.yml") {
        return Err("status".into());
    }
    Ok(())
}

#[test]
fn sql_escape_hatch_is_read_only() {
    let dir = tempfile::tempdir().unwrap();
    let store = WorkspaceStore::open(dir.path(), config(1 << 20)).unwrap();
    store.record_run(&run("a.yml", b"body")).unwrap();

    let result = store
        .query("SELECT request_path, status, res_body_len FROM runs")
        .unwrap();
    assert_eq!(result.columns, ["request_path", "status", "res_body_len"]);
    assert_eq!(cell(&result, 0, 1), Some(&SqlValue::Integer(200)));

    let write = store.query("DELETE FROM runs");
    assert!(matches!(write, Err(LatticeError::ReadOnlyQuery)));
    assert_eq!(store.count_runs().unwrap(), 1);

    let multi = store.query("SELECT 1; DELETE FROM runs");
    assert!(multi.is_err());
    assert_eq!(store.count_runs().unwrap(), 1);

    let bad = store.query("SELEC nope").unwrap_err();
    assert!(bad.is_query_error(), "{bad}");
}

const SQL_SENTINEL: &str = "sql-sentinel-secret-value";

fn seed_sql_secrets(root: &std::path::Path) -> Result<WorkspaceStore, Box<dyn std::error::Error>> {
    let store = WorkspaceStore::open(root, config(1 << 20))?;
    store.record_run(&run("a.yml", b"placeholder"))?;
    let conn = rusqlite::Connection::open(root.join(".facet/lattice.db"))?;
    conn.execute("ALTER TABLE runs ADD COLUMN req_body BLOB", [])?;
    conn.execute(
        "UPDATE runs SET req_body = ?1, res_body = ?1, req_headers = ?1, res_headers = ?1",
        [SQL_SENTINEL],
    )?;
    conn.execute(
        "CREATE TABLE environments (key TEXT, value TEXT, secret_ref TEXT)",
        [],
    )?;
    conn.execute(
        "INSERT INTO environments (key, value, secret_ref) VALUES ('token', ?1, ?1)",
        [SQL_SENTINEL],
    )?;
    Ok(store)
}

fn check_sql_star(store: &WorkspaceStore) -> Result<(), Box<dyn std::error::Error>> {
    let star = store.query("SELECT * FROM runs")?;
    assert_no_sentinel("SELECT *", &star);
    for name in ["req_body", "res_body", "req_headers", "res_headers"] {
        let index = star.columns.iter().position(|c| c == name).ok_or(name)?;
        if cell(&star, 0, index) != Some(&SqlValue::Null) {
            return Err(format!("{name} leaked").into());
        }
    }
    if star.redacted_columns
        != [
            "runs.req_body",
            "runs.req_headers",
            "runs.res_body",
            "runs.res_headers",
        ]
    {
        return Err(format!("bad redacted: {:?}", star.redacted_columns).into());
    }
    let length = store.query("SELECT length(res_body), length(req_headers) FROM runs")?;
    if (cell(&length, 0, 0), cell(&length, 0, 1)) != (Some(&SqlValue::Null), Some(&SqlValue::Null))
    {
        return Err("length leaked".into());
    }
    Ok(())
}

fn check_sql_alias_and_env(store: &WorkspaceStore) -> Result<(), Box<dyn std::error::Error>> {
    let alias = store.query("SELECT req_headers AS h, request_path FROM runs")?;
    assert_no_sentinel("alias", &alias);
    if (cell(&alias, 0, 0), cell(&alias, 0, 1))
        != (Some(&SqlValue::Null), Some(&SqlValue::Text("a.yml".into())))
    {
        return Err("alias mismatch".into());
    }
    if alias.redacted_columns != ["runs.req_headers"] {
        return Err("alias redacted mismatch".into());
    }
    let env = store.query("SELECT key, value, secret_ref FROM environments")?;
    if (cell(&env, 0, 0), cell(&env, 0, 1), cell(&env, 0, 2))
        != (
            Some(&SqlValue::Text("token".into())),
            Some(&SqlValue::Null),
            Some(&SqlValue::Null),
        )
    {
        return Err("env mismatch".into());
    }
    if env.redacted_columns != ["environments.secret_ref", "environments.value"] {
        return Err("env redacted mismatch".into());
    }
    check_sql_writes_denied(store)
}

fn check_sql_writes_denied(store: &WorkspaceStore) -> Result<(), Box<dyn std::error::Error>> {
    for sql in [
        "CREATE VIEW leak AS SELECT req_headers FROM runs",
        "PRAGMA user_version = 7",
    ] {
        if !matches!(store.query(sql), Err(LatticeError::ReadOnlyQuery)) {
            return Err(format!("{sql} allowed").into());
        }
    }
    assert_no_sentinel("table_info", &store.query("PRAGMA table_info(runs)")?);
    if store
        .query("SELECT load_extension('not-a-library')")
        .is_ok()
    {
        return Err("load_extension allowed".into());
    }
    Ok(())
}

fn check_sql_hex_null(store: &WorkspaceStore) -> Result<(), Box<dyn std::error::Error>> {
    let sentinel_hex: String = SQL_SENTINEL.bytes().map(|b| format!("{b:02X}")).collect();
    for sql in [
        "SELECT hex(res_body) FROM runs",
        "SELECT hex(req_body) FROM runs",
    ] {
        let result = store.query(sql)?;
        assert_no_sentinel(sql, &result);
        if format!("{result:?}").contains(&sentinel_hex) {
            return Err(format!("{sql} leaked hex").into());
        }
        let ok = result.rows.iter().all(|row| {
            row.iter().all(|v| {
                matches!(v, SqlValue::Null) || matches!(v, SqlValue::Text(t) if t.is_empty())
            })
        });
        if !ok {
            return Err(format!("{sql} unexpected value").into());
        }
    }
    Ok(())
}

#[test]
fn sql_authorizer_nulls_secret_columns_in_every_reference() {
    let dir = tempfile::tempdir().unwrap();
    let store = seed_sql_secrets(dir.path()).unwrap();
    for sql in [
        "SELECT req_headers AS h FROM runs",
        "SELECT substr(res_body, 1, 500) FROM runs",
        "SELECT res_body || '' FROM runs",
        "WITH c AS (SELECT req_headers AS h FROM runs) SELECT h FROM c",
        "SELECT h FROM (SELECT res_headers AS h FROM runs)",
        "SELECT json_extract(json_object('v', req_headers), '$.v') FROM runs",
        "SELECT length(res_body) FROM runs",
        "SELECT value AS v FROM environments",
        "SELECT substr(secret_ref, 1, 20) FROM environments",
    ] {
        let result = store.query(sql).unwrap();
        assert_no_sentinel(sql, &result);
        assert!(
            result
                .rows
                .iter()
                .all(|row| row.iter().all(|v| *v == SqlValue::Null)),
            "{sql}"
        );
    }
    check_sql_hex_null(&store).unwrap();
    check_sql_star(&store).unwrap();
    check_sql_alias_and_env(&store).unwrap();
}

fn assert_no_sentinel(sql: &str, result: &lattice::SqlResult) {
    let dumped = format!("{result:?}");
    assert!(
        !dumped.contains(SQL_SENTINEL),
        "{sql} leaked the sentinel: {dumped}"
    );
}

#[test]
fn gc_is_mark_and_sweep_with_a_dry_run() {
    let dir = tempfile::tempdir().unwrap();
    let store = WorkspaceStore::open(dir.path(), config(2)).unwrap();
    let kept = store.record_run(&run("a.yml", b"kept body")).unwrap();
    let orphan_hash = sha256_hex(b"orphan body");
    fs::write(store.blobs_dir().join(&orphan_hash), b"orphan body").unwrap();

    let dry = store.gc(GcMode::DryRun).unwrap();
    assert!(!dry.applied);
    assert_eq!(dry.retention, Retention::Unlimited);
    assert_eq!(dry.runs_expired, 0);
    assert_eq!(dry.orphans, [(orphan_hash.clone(), 11)]);
    assert_eq!(dry.bytes_reclaimable, 11);
    assert!(store.blobs_dir().join(&orphan_hash).is_file());

    let applied = store.gc(GcMode::Apply).unwrap();
    assert!(applied.applied);
    assert!(!store.blobs_dir().join(&orphan_hash).exists());
    assert!(
        store
            .blobs_dir()
            .join(kept.res_body.hash.as_deref().unwrap())
            .is_file()
    );
    assert_eq!(store.count_runs().unwrap(), 1);
}

#[test]
fn gc_expires_runs_by_retention_and_sweeps_their_blobs() {
    let dir = tempfile::tempdir().unwrap();
    let store = WorkspaceStore::open(
        dir.path(),
        LatticeConfig {
            inline_body_max: 2,
            history_retention: Retention::Days(1),
            ..LatticeConfig::default()
        },
    )
    .unwrap();
    let old = store
        .record_run(&NewRun {
            started_at: now_ms() - 3 * 86_400_000,
            ..run("old.yml", b"old body")
        })
        .unwrap();
    let fresh = store.record_run(&run("new.yml", b"new body")).unwrap();

    let dry = store.gc(GcMode::DryRun).unwrap();
    assert_eq!(dry.runs_expired, 1);
    assert_eq!(dry.orphans.len(), 1);
    assert_eq!(
        dry.orphans.first().map(|(h, _)| h.as_str()),
        old.res_body.hash.as_deref()
    );

    store.gc(GcMode::Apply).unwrap();
    assert_eq!(store.count_runs().unwrap(), 1);
    assert!(store.run(&old.id).unwrap().is_none());
    assert!(store.run(&fresh.id).unwrap().is_some());
    assert!(
        !store
            .blobs_dir()
            .join(old.res_body.hash.as_deref().unwrap())
            .exists()
    );
}

#[test]
fn machine_store_indexes_runs_by_workspace() {
    let dir = tempfile::tempdir().unwrap();
    let store = WorkspaceStore::open(dir.path(), config(1 << 20)).unwrap();
    let recorded = store.record_run(&run("a.yml", b"body")).unwrap();

    let machine = MachineStore::open_at(&dir.path().join("machine.db"), store.config()).unwrap();
    assert_eq!(
        machine.schema_version().unwrap(),
        lattice::MACHINE_SCHEMA_VERSION
    );
    machine
        .touch_workspace(store.workspace_id(), store.root(), Some("Pets"), now_ms())
        .unwrap();
    machine.index_run(&recorded, store.workspace_id()).unwrap();
    machine.index_run(&recorded, store.workspace_id()).unwrap();

    assert_eq!(machine.count_indexed_runs().unwrap(), 1);
    let workspaces = machine.workspaces().unwrap();
    assert_eq!(workspaces.len(), 1);
    assert_eq!(
        workspaces.first().map(|w| w.id.as_str()),
        Some(store.workspace_id())
    );
    assert_eq!(
        workspaces.first().and_then(|w| w.name.as_deref()),
        Some("Pets")
    );

    // v2: run_index carries duration_ms and actor.
    let conn = rusqlite::Connection::open(dir.path().join("machine.db")).unwrap();
    let (duration_ms, actor): (Option<i64>, Option<String>) = conn
        .query_row(
            "SELECT duration_ms, actor FROM run_index WHERE run_id = ?1",
            rusqlite::params![recorded.id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(duration_ms, Some(12));
    assert_eq!(actor.as_deref(), Some("human"));
}

fn env_entry<'a>(wsid: &'a str, key: &'a str, value: EnvironmentValue<'a>) -> EnvEntry<'a> {
    EnvEntry::new(wsid, "local", key, value)
}

fn check_env_metadata(
    machine: &MachineStore,
    wsid: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    let mut rows = machine.environments(wsid)?;
    rows.sort_by(|a, b| a.key.cmp(&b.key));
    if rows.len() != 2
        || rows.first().map(|r| (r.key.as_str(), r.secret)) != Some(("API_TOKEN", true))
    {
        return Err("bad API_TOKEN metadata".into());
    }
    if rows.get(1).map(|r| (r.key.as_str(), r.secret)) != Some(("API_URL", false)) {
        return Err("bad API_URL metadata".into());
    }
    Ok(())
}

fn check_env_downgrade_and_delete(
    machine: &MachineStore,
    wsid: &str,
    key_cfg: &SecretConfig,
) -> Result<(), Box<dyn std::error::Error>> {
    check_env_metadata(machine, wsid)?;
    let wrong = SecretConfig::encrypted(b"wrong");
    if machine
        .environment_with(wsid, "local", "API_TOKEN", &wrong)
        .is_ok()
    {
        return Err("wrong key".into());
    }
    let plain = env_entry(wsid, "API_TOKEN", EnvironmentValue::Plain("plain-now"));
    machine.set_environment_with(plain, key_cfg)?;
    let got = machine.environment_with(wsid, "local", "API_TOKEN", key_cfg)?;
    if got.as_deref().map(String::as_str) != Some("plain-now") {
        return Err("downgrade".into());
    }
    check_env_deleted(machine, wsid, key_cfg)
}

fn check_env_deleted(
    machine: &MachineStore,
    wsid: &str,
    key_cfg: &SecretConfig,
) -> Result<(), Box<dyn std::error::Error>> {
    if machine
        .environments(wsid)?
        .iter()
        .any(|r| r.key == "API_TOKEN" && r.secret)
    {
        return Err("still secret".into());
    }
    if !machine.delete_environment_with(wsid, "local", "API_TOKEN", key_cfg)? {
        return Err("delete".into());
    }
    if machine
        .environment_with(wsid, "local", "API_TOKEN", key_cfg)?
        .is_some()
    {
        return Err("remained".into());
    }
    if machine.delete_environment_with(wsid, "local", "API_TOKEN", key_cfg)? {
        return Err("re-delete".into());
    }
    Ok(())
}

#[test]
fn environments_round_trip_plain_and_secret() {
    let dir = tempfile::tempdir().unwrap();
    let store = WorkspaceStore::open(dir.path(), config(1 << 20)).unwrap();
    let machine = MachineStore::open_at(&dir.path().join("machine.db"), store.config()).unwrap();
    let wsid = store.workspace_id();
    let kr = SecretConfig::keyring();
    machine
        .set_environment_with(
            env_entry(wsid, "API_URL", EnvironmentValue::Plain("http://x")),
            &kr,
        )
        .unwrap();
    assert_eq!(
        machine
            .environment_with(wsid, "local", "API_URL", &kr)
            .unwrap()
            .as_deref()
            .map(String::as_str),
        Some("http://x")
    );
    let key_cfg = SecretConfig::encrypted(b"test-master-key");
    machine
        .set_environment_with(
            env_entry(wsid, "API_TOKEN", EnvironmentValue::Secret("tok-123")),
            &key_cfg,
        )
        .unwrap();
    assert_eq!(
        machine
            .environment_with(wsid, "local", "API_TOKEN", &key_cfg)
            .unwrap()
            .as_deref()
            .map(String::as_str),
        Some("tok-123")
    );
    check_env_downgrade_and_delete(&machine, wsid, &key_cfg).unwrap();
}

fn check_session_end_and_missing(
    machine: &MachineStore,
    id: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    let ended = machine.end_session(id, 2_000)?.ok_or("missing session")?;
    if ended.ended_at != Some(2_000) {
        return Err("ended_at mismatch".into());
    }
    if machine
        .end_session(id, 9_999)?
        .ok_or("missing ended")?
        .ended_at
        != Some(2_000)
    {
        return Err("end moved".into());
    }
    if !machine
        .sessions(&SessionQuery {
            limit: 10,
            open_only: true,
            ..SessionQuery::default()
        })?
        .is_empty()
    {
        return Err("still open".into());
    }
    if machine.sessions(&SessionQuery {
        limit: 10,
        ..SessionQuery::default()
    })? != [ended]
    {
        return Err("all mismatch".into());
    }
    if machine.session("01K4NOPE00000000000000000")?.is_some() {
        return Err("ghost session".into());
    }
    if machine
        .end_session("01K4NOPE00000000000000000", 3_000)?
        .is_some()
    {
        return Err("ghost end".into());
    }
    Ok(())
}

#[test]
fn session_start_end_list_show_round_trip() {
    let dir = tempfile::tempdir().unwrap();
    let machine =
        MachineStore::open_at(&dir.path().join("machine.db"), &LatticeConfig::default()).unwrap();
    let meta = r#"{"tool":{"tab":"workspace:task"}}"#;
    let started = machine
        .start_session("agent.alpha", Some(meta), 1_000)
        .unwrap();
    assert!(lattice::is_ulid(&started.id));
    assert_eq!(
        (started.actor.as_str(), started.started_at, started.ended_at),
        ("agent.alpha", 1_000, None)
    );
    assert_eq!(started.meta.as_deref(), Some(meta));
    assert_eq!(machine.session(&started.id).unwrap(), Some(started.clone()));
    let open = SessionQuery {
        limit: 10,
        open_only: true,
        ..SessionQuery::default()
    };
    assert_eq!(
        machine.sessions(&open).unwrap(),
        std::slice::from_ref(&started)
    );
    check_session_end_and_missing(&machine, &started.id).unwrap();
}

#[test]
fn session_list_filters_by_actor_and_orders_newest_first() {
    let dir = tempfile::tempdir().unwrap();
    let machine =
        MachineStore::open_at(&dir.path().join("machine.db"), &LatticeConfig::default()).unwrap();
    let a = machine.start_session("agent-a", None, 1_000).unwrap();
    let b = machine.start_session("agent-b", None, 2_000).unwrap();
    let c = machine.start_session("agent-a", None, 3_000).unwrap();

    let all = machine
        .sessions(&SessionQuery {
            limit: 10,
            ..SessionQuery::default()
        })
        .unwrap();
    assert_eq!(
        all.iter().map(|row| row.id.clone()).collect::<Vec<_>>(),
        [c.id.clone(), b.id, a.id]
    );

    let agent_a = machine
        .sessions(&SessionQuery {
            limit: 10,
            actor: Some("agent-a".into()),
            ..SessionQuery::default()
        })
        .unwrap();
    assert_eq!(
        agent_a.iter().map(|row| row.started_at).collect::<Vec<_>>(),
        [3_000, 1_000]
    );

    let limited = machine
        .sessions(&SessionQuery {
            limit: 1,
            ..SessionQuery::default()
        })
        .unwrap();
    assert_eq!(limited, [c]);
}

#[test]
fn ensure_session_is_idempotent_mint_if_missing() {
    let dir = tempfile::tempdir().unwrap();
    let machine =
        MachineStore::open_at(&dir.path().join("machine.db"), &LatticeConfig::default()).unwrap();

    // First call mints the row.
    let created = machine
        .ensure_session("01K4ENSURE0000000000000001", "agent-x", 1_000)
        .unwrap();
    assert!(created);
    let row = machine
        .session("01K4ENSURE0000000000000001")
        .unwrap()
        .unwrap();
    assert_eq!(row.actor, "agent-x");
    assert_eq!(row.started_at, 1_000);
    assert!(row.ended_at.is_none());
    assert!(row.meta.is_none());

    // Second call with the same id is a no-op: created is false, actor and
    // started_at are unchanged even when different arguments are passed.
    let created_again = machine
        .ensure_session("01K4ENSURE0000000000000001", "someone-else", 9_999)
        .unwrap();
    assert!(!created_again);
    let row_after = machine
        .session("01K4ENSURE0000000000000001")
        .unwrap()
        .unwrap();
    assert_eq!(row_after.actor, "agent-x");
    assert_eq!(row_after.started_at, 1_000);

    // A different id mints a new row.
    let created_other = machine
        .ensure_session("01K4ENSURE0000000000000002", "agent-x", 2_000)
        .unwrap();
    assert!(created_other);
}

fn query_ids(
    store: &WorkspaceStore,
    query: &HistoryQuery,
) -> Result<Vec<String>, lattice::LatticeError> {
    store
        .history(query)
        .map(|rows| rows.into_iter().map(|r| r.id).collect())
}

fn check_tag_and_hash_filters(
    store: &WorkspaceStore,
    target: &str,
    no_sess: &str,
    hashes: [String; 3],
) -> Result<(), Box<dyn std::error::Error>> {
    let by_tags = |t: &[&str]| HistoryQuery {
        limit: 10,
        tags: t.iter().map(|s| (*s).to_owned()).collect(),
        ..HistoryQuery::default()
    };
    if query_ids(store, &by_tags(&["smoke", "regression"]))? != [target] {
        return Err("both tags".into());
    }
    if query_ids(store, &by_tags(&["regression"]))? != [target] {
        return Err("single tag".into());
    }
    if query_ids(store, &by_tags(&["smoke"]))?
        .iter()
        .any(|id| id == no_sess)
    {
        return Err("untagged".into());
    }
    check_hash_filters(store, target, hashes)
}

fn check_hash_filters(
    store: &WorkspaceStore,
    target: &str,
    hashes: [String; 3],
) -> Result<(), Box<dyn std::error::Error>> {
    for h in hashes {
        if query_ids(
            store,
            &HistoryQuery {
                limit: 10,
                hash: Some(h),
                ..HistoryQuery::default()
            },
        )? != [target]
        {
            return Err("hash".into());
        }
    }
    if !query_ids(
        store,
        &HistoryQuery {
            limit: 10,
            hash: Some(sha256_hex(b"nowhere")),
            ..HistoryQuery::default()
        },
    )?
    .is_empty()
    {
        return Err("missing hash".into());
    }
    let both = HistoryQuery {
        limit: 10,
        session_id: Some("01K4SESS0000000000000000A".into()),
        tags: vec!["smoke".into()],
        ..HistoryQuery::default()
    };
    if query_ids(store, &both)? != [target] {
        return Err("session+tag".into());
    }
    Ok(())
}

fn seed_primary_filtered_run(
    store: &WorkspaceStore,
    req_body: &[u8],
    res_body: &[u8],
    req_h: &str,
) -> Result<String, Box<dyn std::error::Error>> {
    let first = store.record_run(&NewRun {
        started_at: 1_000,
        request_path: "Pets/List",
        request_hash: req_h,
        environment: Some("local"),
        url: "http://x/pets",
        status: Some(200),
        req_body: BodyInput::Bytes(req_body),
        res_body: BodyInput::Bytes(res_body),
        session_id: Some("01K4SESS0000000000000000A"),
        actor: "agent-x",
        tags: Some(r#"["smoke","regression"]"#),
        ..NewRun::default()
    })?;
    let (res_h, req_bh) = (sha256_hex(res_body), sha256_hex(req_body));
    if first.req_body.hash.as_deref() != Some(req_bh.as_str())
        || first.res_body.hash.as_deref() != Some(res_h.as_str())
    {
        return Err("hash".into());
    }
    Ok(first.id)
}

fn seed_filtered_runs(
    store: &WorkspaceStore,
) -> Result<(String, String, [String; 3]), Box<dyn std::error::Error>> {
    let res_body = b"a response long enough for blob".as_slice();
    let req_body = b"a request body for blob".as_slice();
    let req_h = sha256_hex(b"resolved-request-canonical");
    let first_id = seed_primary_filtered_run(store, req_body, res_body, &req_h)?;
    let base = NewRun {
        request_path: "Pets/List",
        request_hash: "deadbeef",
        url: "http://x/pets",
        ..NewRun::default()
    };
    store.record_run(&NewRun {
        started_at: 2_000,
        environment: Some("ci"),
        status: Some(500),
        session_id: Some("01K4SESS0000000000000000B"),
        actor: "agent-x",
        tags: Some(r#"["smoke"]"#),
        ..base
    })?;
    let third = store.record_run(&NewRun {
        started_at: 3_000,
        environment: Some("local"),
        status: Some(200),
        ..base
    })?;
    Ok((
        first_id,
        third.id,
        [sha256_hex(res_body), sha256_hex(req_body), req_h],
    ))
}

#[test]
fn history_filters_by_session_environment_tag_and_hash() {
    let dir = tempfile::tempdir().unwrap();
    let store = WorkspaceStore::open(dir.path(), config(4)).unwrap();
    let (target, no_sess, hashes) = seed_filtered_runs(&store).unwrap();
    assert_eq!(
        query_ids(
            &store,
            &HistoryQuery {
                limit: 10,
                session_id: Some("01K4SESS0000000000000000A".into()),
                ..HistoryQuery::default()
            }
        )
        .unwrap(),
        [target.as_str()]
    );
    let local = store
        .history(&HistoryQuery {
            limit: 10,
            environment: Some("local".into()),
            ..HistoryQuery::default()
        })
        .unwrap();
    assert_eq!(local.len(), 2);
    assert!(
        local
            .iter()
            .all(|r| r.environment.as_deref() == Some("local"))
    );
    check_tag_and_hash_filters(&store, &target, &no_sess, hashes).unwrap();
}

#[test]
fn replay_lineage_columns_round_trip() {
    let dir = tempfile::tempdir().unwrap();
    let store = WorkspaceStore::open(dir.path(), config(1024)).unwrap();
    assert_eq!(store.schema_version().unwrap(), 3);
    let plain = store.record_run(&run("a.yml", b"x")).unwrap();
    assert!(plain.replayed_from.is_none());
    assert!(
        plain.var_names.is_none(),
        "NewRun default leaves var_names unknown"
    );
    let replayed = store
        .record_run(&NewRun {
            replayed_from: Some(&plain.id),
            var_names: Some(r#"["token"]"#),
            ..run("a.yml", b"x")
        })
        .unwrap();
    assert_eq!(replayed.replayed_from.as_deref(), Some(plain.id.as_str()));
    assert_eq!(replayed.var_names.as_deref(), Some(r#"["token"]"#));
    let lineage = store
        .query(&format!(
            "SELECT id FROM runs WHERE replayed_from = '{}'",
            plain.id
        ))
        .unwrap();
    assert_eq!(lineage.rows.len(), 1);
    assert_eq!(cell(&lineage, 0, 0), Some(&SqlValue::Text(replayed.id)));
}

#[test]
fn machine_index_answers_which_workspace_holds_a_run() {
    let dir = tempfile::tempdir().unwrap();
    let store = WorkspaceStore::open(dir.path(), config(1024)).unwrap();
    let machine = MachineStore::open_at(&dir.path().join("machine.db"), store.config()).unwrap();
    let row = store.record_run(&run("a.yml", b"x")).unwrap();
    assert_eq!(machine.indexed_run(&row.id).unwrap(), None);
    machine
        .touch_workspace(store.workspace_id(), store.root(), None, now_ms())
        .unwrap();
    machine.index_run(&row, store.workspace_id()).unwrap();
    let (workspace_id, path) = machine.indexed_run(&row.id).unwrap().unwrap();
    assert_eq!(workspace_id, store.workspace_id());
    assert_eq!(path, store.root().to_string_lossy());
}

#[test]
fn preferences_round_trip_by_prefix() {
    let dir = tempfile::tempdir().unwrap();
    let machine =
        MachineStore::open_at(&dir.path().join("machine.db"), &LatticeConfig::default()).unwrap();
    assert_eq!(machine.preference("pin.auth").unwrap(), None);
    machine
        .set_preference("pin.auth", r#"{"runId":"a"}"#)
        .unwrap();
    machine.set_preference("pin.b", r#"{"runId":"b"}"#).unwrap();
    machine
        .set_preference("tui.theme", r#""graphite""#)
        .unwrap();
    machine
        .set_preference("pin.auth", r#"{"runId":"a2"}"#)
        .unwrap();
    assert_eq!(
        machine.preference("pin.auth").unwrap().as_deref(),
        Some(r#"{"runId":"a2"}"#)
    );
    let pins = machine.preferences("pin.").unwrap();
    assert_eq!(pins.len(), 2);
    assert_eq!(pins.first().map(|(k, _)| k.as_str()), Some("pin.auth"));
    assert!(machine.delete_preference("pin.b").unwrap());
    assert!(!machine.delete_preference("pin.b").unwrap());
    assert_eq!(machine.preferences("pin.").unwrap().len(), 1);
}
