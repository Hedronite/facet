//! DuckDB in-process analytics smoke (`lattice-duckdb` feature).
//!
//! Proves the DuckDB Rust crate can, in-process, ATTACH the SQLite lattice
//! workspace store (via the `sqlite` extension) and run analytics over
//! `runs`/`blobs`. The default engine stays rusqlite.

#![cfg(feature = "lattice-duckdb")]

use std::{
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use duckdb::Connection;

const WORKSPACE_SQL: &str = include_str!("../migrations/workspace/0001_init.sql");

/// Seeds a workspace store via the system `sqlite3` CLI (separate process,
/// separate SQLite — avoids any in-process rusqlite/duckdb SQLite symbol
/// coupling) and returns the DB path.
fn seed_store(root: &Path) -> Result<PathBuf, Box<dyn std::error::Error>> {
    let dir = root.join(lattice::FACET_DIR);
    std::fs::create_dir_all(&dir)?;
    let db = dir.join(lattice::DB_FILE);
    let mut child = Command::new("sqlite3")
        .arg(&db)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::inherit())
        .spawn()?;
    let mut stdin = child.stdin.take().ok_or("sqlite3 stdin missing")?;
    stdin.write_all(WORKSPACE_SQL.as_bytes())?;
    drop(stdin);
    if !child.wait()?.success() {
        return Err("sqlite3 CLI failed to apply schema".into());
    }
    let status = Command::new("sqlite3")
        .arg(&db)
        .arg(
            "INSERT INTO runs (id, started_at, duration_ms, request_path, request_hash, method, url, status, actor, res_body_len) VALUES \
             ('01JADUCKDB00000001',1757000001000,128,'users/list.yml','h1','GET','http://api/users',200,'agent-a',512), \
             ('01JADUCKDB00000002',1757000002000,407,'users/list.yml','h1','GET','http://api/users',200,'agent-a',512), \
             ('01JADUCKDB00000003',1757000003000,503,'items/0','h2','POST','http://api/items',500,'human',2048);",
        )
        .stdout(Stdio::null())
        .stderr(Stdio::inherit())
        .status()?;
    if !status.success() {
        return Err("sqlite3 CLI failed to insert rows".into());
    }
    Ok(db)
}

#[test]
fn duckdb_attaches_lattice_and_runs_analytics() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let db = seed_store(dir.path())?;
    let conn = Connection::open_in_memory()?;
    conn.execute_batch("LOAD sqlite;")?;
    let db_str = db.to_str().ok_or("non-utf8 temp db path")?;
    conn.execute_batch(&format!(
        "ATTACH '{}' AS lattice (TYPE sqlite, READ_ONLY);",
        db_str.replace('\'', "''")
    ))?;
    let mut stmt = conn.prepare(
        "SELECT request_path, count(*) FROM lattice.runs \
         GROUP BY request_path ORDER BY request_path",
    )?;
    let rows: Vec<(String, i64)> = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<_, _>>()?;
    if rows
        != vec![
            ("items/0".to_string(), 1),
            ("users/list.yml".to_string(), 2),
        ]
    {
        return Err(format!("unexpected rows: {rows:?}").into());
    }
    let avg_ok: i64 = conn.query_row(
        "SELECT count(*) FROM lattice.runs WHERE status >= 200 AND status < 300",
        [],
        |r| r.get(0),
    )?;
    if avg_ok != 2 {
        return Err(format!("expected 2 ok rows, got {avg_ok}").into());
    }
    conn.close().map_err(|(_, err)| err)?;
    Ok(())
}
