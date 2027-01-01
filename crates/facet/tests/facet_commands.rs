//! Golden-file JSON contract for every Facet-owned command (Surface 6), plus
//! the behaviors an agent depends on: recording, the reader rule from the CLI
//! side, read-only SQL, and a dry-run-by-default gc.

#[path = "common/fixture.rs"]
mod fixture;
#[path = "common/golden.rs"]
mod golden;
#[path = "common/json_idx.rs"]
mod json_idx;
#[path = "common/json_key.rs"]
mod json_key;
#[path = "common/normalize.rs"]
mod normalize;
#[path = "common/sandbox.rs"]
mod sandbox;
#[path = "common/sandbox_error.rs"]
mod sandbox_error;
#[path = "common/sandbox_git.rs"]
mod sandbox_git;
#[path = "common/sandbox_run.rs"]
mod sandbox_run;
#[path = "common/sandbox_run_session.rs"]
mod sandbox_run_session;
#[path = "common/sandbox_secret.rs"]
mod sandbox_secret;
#[path = "common/sandbox_secret_set.rs"]
mod sandbox_secret_set;
#[path = "common/sandbox_session.rs"]
mod sandbox_session;
#[path = "common/sandbox_workspace.rs"]
mod sandbox_workspace;
#[path = "common/serve_again.rs"]
mod serve_again;
#[path = "common/serve_once.rs"]
mod serve_once;

use std::{
    fs,
    path::{Path, PathBuf},
};

use fixture::fixture;
use golden::assert_golden;
use json_idx::JsonIdx;
use json_key::JsonKey;
use normalize::{normalize, normalize_error};
use sandbox::Sandbox;
use serde_json::{Value, json};
use serve_again::serve_again;
use serve_once::serve_once;

const ECHO_BODY: &[u8] = br#"{"users":[]}"#;

const TAGGED: [&str; 6] = [
    "--tag",
    "smoke",
    "--tag",
    "golden",
    "--inline-body-max",
    "0",
];

fn start_halo_session(sandbox: &Sandbox) -> Result<Value, Box<dyn std::error::Error>> {
    sandbox.run_json(&[
        "session",
        "start",
        "--actor",
        "halo-qa",
        "--meta",
        r#"{"note":"golden"}"#,
    ])
}

fn mark_workspace_dirty(workspace: &Path) -> std::io::Result<()> {
    let source = fs::read_to_string(workspace)?;
    fs::write(workspace, format!("{source}# dirty\n"))
}

fn env_set_value(
    sandbox: &Sandbox,
    ws: &str,
    name: &str,
    value: &str,
) -> Result<Value, Box<dyn std::error::Error>> {
    sandbox.run_json(&[
        "env",
        "set",
        ws,
        "--environment",
        "local",
        "--name",
        name,
        "--value",
        value,
    ])
}

fn success_json(output: &std::process::Output) -> Result<Value, Box<dyn std::error::Error>> {
    if !output.status.success() {
        return Err(format!(
            "exit {:?}\nstdout: {}\nstderr: {}",
            output.status.code(),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
        .into());
    }
    if !output.stderr.is_empty() {
        return Err(format!(
            "unexpected stderr: {}",
            String::from_utf8_lossy(&output.stderr)
        )
        .into());
    }
    Ok(serde_json::from_slice(&output.stdout)?)
}

fn record_one_run(sandbox: &Sandbox, extra: &[&str]) -> Result<Value, Box<dyn std::error::Error>> {
    record_run_with(sandbox, &[], extra)
}

/// A run whose mock server answers with `body` instead of [`ECHO_BODY`].
fn record_run_body(sandbox: &Sandbox, body: &[u8]) -> Result<Value, Box<dyn std::error::Error>> {
    let (url, server) = serve_once(body.to_vec(), "application/json")?;
    let workspace = sandbox.workspace(&url)?;
    let Some(workspace) = workspace.to_str() else {
        return Err("workspace path is not UTF-8".into());
    };
    let value = sandbox.run_json(&[
        "request",
        "run",
        workspace,
        "items/0",
        "--environment",
        "local",
    ])?;
    server
        .join()
        .map_err(|error| format!("mock server panicked: {error:?}"))?;
    Ok(value)
}

fn record_run_with(
    sandbox: &Sandbox,
    env: &[(&str, &str)],
    extra: &[&str],
) -> Result<Value, Box<dyn std::error::Error>> {
    let (url, server) = serve_once(ECHO_BODY.to_vec(), "application/json")?;
    let workspace = sandbox.workspace(&url)?;
    let ws = workspace.to_str().ok_or("workspace path")?;
    let mut arguments = vec!["request", "run", ws, "items/0", "--environment", "local"];
    arguments.extend_from_slice(extra);
    let mut command = sandbox.facet();
    for (name, value) in env {
        command.env(name, value);
    }
    let output = command.args(&arguments).arg("--json").output()?;
    let sent = server
        .join()
        .map_err(|error| format!("mock server panicked: {error:?}"))?;
    if sent != br#"{"source":"cli"}"# {
        return Err(format!(
            "unexpected request body: {:?}",
            String::from_utf8_lossy(&sent)
        )
        .into());
    }
    success_json(&output)
}

fn run_count(sandbox: &Sandbox, arguments: &[&str]) -> Result<usize, Box<dyn std::error::Error>> {
    let value = sandbox.run_json(arguments)?;
    let runs = value
        .key("runs")
        .as_array()
        .ok_or("runs array missing from history")?;
    Ok(runs.len())
}

/// A well-formed ULID no store has ever minted.
const UNKNOWN_ULID: &str = "01ARZ3NDEKTSV4RRFFQ69G5FAV";

#[test]
fn version_json_is_golden_and_names_probe() {
    let sandbox = Sandbox::new().unwrap();
    let value = sandbox.run_json(&["--version"]).unwrap();
    assert_eq!(*value.key("name"), "facet");
    assert_golden("version.json", &normalize(value)).unwrap();
}

#[test]
fn request_run_keeps_the_upstream_envelope_and_records() {
    let sandbox = Sandbox::new().unwrap();
    let value = record_one_run(&sandbox, &[]).unwrap();

    // Upstream fields, byte for byte in shape.
    assert_eq!(*value.key("schemaVersion"), 1);
    assert_eq!(*value.key("response").key("status"), 200);
    assert_eq!(
        *value.key("response").key("body").key("content"),
        r#"{"users":[]}"#
    );
    assert_eq!(*value.key("response").key("body").key("omitted"), false);
    // Facet's additive field.
    assert_eq!(*value.key("lattice").key("recorded"), true);
    assert_eq!(*value.key("lattice").key("indexed"), true);
    assert_eq!(
        *value.key("lattice").key("responseBody").key("retention"),
        "inline"
    );
    assert_golden("run.json", &normalize(value)).unwrap();

    let facet = sandbox.root().join(".facet");
    assert!(facet.join("lattice.db").is_file());
    assert!(facet.join("workspace.toml").is_file());
    assert!(facet.join(".gitignore").is_file());
    assert!(sandbox.root().join("machine/lattice.db").is_file());
}

#[test]
fn history_json_is_golden_and_carries_no_bodies_by_default() {
    let sandbox = Sandbox::new().unwrap();
    let run = record_one_run(&sandbox, &[]).unwrap();
    let history = sandbox
        .run_json(&["history", sandbox.root().to_str().unwrap()])
        .unwrap();
    assert_eq!(history.key("runs").as_array().unwrap().len(), 1);
    let row = history.key("runs").idx(0);
    assert_eq!(*row.key("id"), *run.key("lattice").key("runId"));
    assert_eq!(*row.key("requestPath"), "items/0");
    assert_eq!(*row.key("environment"), "local");
    assert_eq!(*row.key("status"), 200);
    assert_eq!(*row.key("actor"), "human");
    assert_eq!(*row.key("response").key("body").key("sizeBytes"), 12);
    assert!(row.key("response").key("body").get("content").is_none());
    assert_golden("history.json", &normalize(history)).unwrap();
}

#[test]
fn history_bodies_hydrates_inline_response_and_keeps_request_blob() {
    let sandbox = Sandbox::new().unwrap();
    record_one_run(&sandbox, &[]).unwrap();
    let root = sandbox.root().to_str().unwrap();
    let with_bodies = sandbox.run_json(&["history", root, "--bodies"]).unwrap();
    assert_eq!(
        *with_bodies
            .key("runs")
            .idx(0)
            .key("response")
            .key("body")
            .key("content"),
        r#"{"users":[]}"#
    );
    assert_eq!(
        *with_bodies
            .key("runs")
            .idx(0)
            .key("request")
            .key("body")
            .key("retention"),
        "blob"
    );
    assert!(
        with_bodies
            .key("runs")
            .idx(0)
            .key("request")
            .key("body")
            .key("content")
            .is_null()
    );
    assert_golden("history_bodies.json", &normalize(with_bodies)).unwrap();
    let none = sandbox
        .run_json(&["history", root, "--status", "500"])
        .unwrap();
    assert_eq!(none.key("runs").as_array().unwrap().len(), 0);
}

#[test]
fn history_without_a_store_is_empty_not_an_error() {
    let sandbox = Sandbox::new().unwrap();
    let history = sandbox
        .run_json(&["history", sandbox.root().to_str().unwrap()])
        .unwrap();
    assert!(history.key("workspace").is_null());
    assert_eq!(*history.key("runs"), json!([]));
}

#[test]
fn history_sql_is_golden_and_read_only() {
    let sandbox = Sandbox::new().unwrap();
    record_one_run(&sandbox, &["--tag", "smoke"]).unwrap();
    let root = sandbox.root().to_str().unwrap();
    let result = sandbox
        .run_json(&[
            "history",
            root,
            "--sql",
            "SELECT request_path, status, actor, tags FROM runs",
        ])
        .unwrap();
    assert_eq!(
        *result.key("columns"),
        json!(["request_path", "status", "actor", "tags"])
    );
    assert_eq!(
        *result.key("rows").idx(0),
        json!(["items/0", 200, "human", "[\"smoke\"]"])
    );
    assert_golden("history_sql.json", &normalize(result)).unwrap();
}

#[test]
fn history_sql_rejects_writes_and_syntax_errors() {
    let sandbox = Sandbox::new().unwrap();
    record_one_run(&sandbox, &[]).unwrap();
    let root = sandbox.root().to_str().unwrap();
    let (write_code, write_error) = sandbox
        .run_error_json(&["history", root, "--sql", "DELETE FROM runs"])
        .unwrap();
    assert_eq!(write_code, 2);
    assert_eq!(*write_error.key("error").key("category"), "sql_read_only");
    assert_golden("error_sql_read_only.json", &normalize_error(write_error)).unwrap();
    let (bad_code, bad_error) = sandbox
        .run_error_json(&["history", root, "--sql", "SELEC nope"])
        .unwrap();
    assert_eq!(bad_code, 2);
    assert_eq!(*bad_error.key("error").key("category"), "invalid_sql");
    assert_golden("error_invalid_sql.json", &normalize_error(bad_error)).unwrap();
    let still_there = sandbox
        .run_json(&["history", root, "--sql", "SELECT count(*) FROM runs"])
        .unwrap();
    assert_eq!(*still_there.key("rows").idx(0).idx(0), 1);
}

#[test]
fn history_sql_without_a_store_is_lattice_not_found() {
    let sandbox = Sandbox::new().unwrap();
    let output = sandbox
        .facet()
        .args([
            "history",
            sandbox.root().to_str().unwrap(),
            "--sql",
            "SELECT 1",
            "--json",
        ])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(9));
    let error: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(*error.key("error").key("category"), "lattice_not_found");
    assert_eq!(*error.key("error").key("exitCode"), 9);
}

#[test]
fn blob_json_is_golden_and_raw_mode_streams_bytes() {
    let sandbox = Sandbox::new().unwrap();
    // A zero threshold makes every body a blob.
    let run = record_one_run(&sandbox, &["--inline-body-max", "0"]).unwrap();
    assert_eq!(
        *run.key("lattice").key("responseBody").key("retention"),
        "blob"
    );
    let hash = run
        .key("lattice")
        .key("responseBody")
        .key("hash")
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(hash.len(), 64);
    let root = sandbox.root().to_str().unwrap();
    assert!(sandbox.root().join(".facet/blobs").join(&hash).is_file());
    let blob = sandbox.run_json(&["blob", &hash, root]).unwrap();
    assert_eq!(*blob.key("blob").key("sizeBytes"), 12);
    assert_eq!(*blob.key("blob").key("contentType"), "application/json");
    assert_eq!(
        *blob.key("blob").key("body").key("content"),
        r#"{"users":[]}"#
    );
    assert_golden("blob.json", &normalize(blob)).unwrap();
    let raw = sandbox
        .facet()
        .args(["blob", &hash, root])
        .output()
        .unwrap();
    assert!(raw.status.success());
    assert_eq!(raw.stdout, ECHO_BODY);
    let target = sandbox.root().join("body.json");
    let written = sandbox
        .run_json(&["blob", &hash, root, "--output", target.to_str().unwrap()])
        .unwrap();
    assert_eq!(*written.key("blob").key("body").key("content"), Value::Null);
    assert_eq!(fs::read(&target).unwrap(), ECHO_BODY);
}

#[test]
fn history_bodies_never_inlines_blob_body() {
    let sandbox = Sandbox::new().unwrap();
    let run = record_one_run(&sandbox, &["--inline-body-max", "0"]).unwrap();
    let root = sandbox.root().to_str().unwrap();
    let hash = run
        .key("lattice")
        .key("responseBody")
        .key("hash")
        .as_str()
        .unwrap()
        .to_owned();
    let history = sandbox.run_json(&["history", root, "--bodies"]).unwrap();
    let body = history.key("runs").idx(0).key("response").key("body");
    assert_eq!(*body.key("retention"), "blob");
    assert_eq!(*body.key("hash"), hash);
    assert_eq!(*body.key("omitted"), true);
    assert_eq!(*body.key("omissionReason"), "blob");
}

#[test]
fn request_body_reader_rule_at_cli() {
    let sandbox = Sandbox::new().unwrap();
    record_one_run(&sandbox, &["--inline-body-max", "0"]).unwrap();
    let root = sandbox.root().to_str().unwrap();

    let history = sandbox.run_json(&["history", root]).unwrap();
    let req_hash = history.key("runs")[0]
        .key("request")
        .key("body")
        .key("hash")
        .as_str()
        .unwrap();
    assert_eq!(req_hash.len(), 64);
    assert!(sandbox.root().join(".facet/blobs").join(req_hash).is_file());

    let blob = sandbox.run_json(&["blob", req_hash, root]).unwrap();
    assert_eq!(*blob.key("blob").key("sizeBytes"), 16);
    assert_eq!(
        *blob.key("blob").key("body").key("content"),
        r#"{"source":"cli"}"#
    );
    assert_golden("blob_request.json", &normalize(blob)).unwrap();

    let with_bodies = sandbox.run_json(&["history", root, "--bodies"]).unwrap();
    let req = &with_bodies.key("runs")[0].key("request").key("body");
    assert_eq!(req["retention"], "blob");
    assert_eq!(req["hash"], req_hash);
    assert_eq!(req["omitted"], true);
    assert_eq!(req["omissionReason"], "blob");
    assert!(req["content"].is_null());
}

#[test]
fn blob_not_found_uses_exit_code_4() {
    let sandbox = Sandbox::new().unwrap();
    record_one_run(&sandbox, &[]).unwrap();
    let missing = "0".repeat(64);
    let (code, error) = sandbox
        .run_error_json(&["blob", &missing, sandbox.root().to_str().unwrap()])
        .unwrap();
    assert_eq!(code, 4);
    assert_eq!(*error.key("error").key("category"), "blob_not_found");
    assert_golden("error_blob_not_found.json", &normalize_error(error)).unwrap();
}

#[test]
fn gc_is_a_dry_run_unless_yes() {
    let sandbox = Sandbox::new().unwrap();
    record_one_run(&sandbox, &["--inline-body-max", "0"]).unwrap();
    let root = sandbox.root().to_str().unwrap();
    let blobs = sandbox.root().join(".facet/blobs");
    let orphan = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
    fs::write(blobs.join(orphan), b"abc").unwrap();

    let dry = sandbox.run_json(&["gc", root]).unwrap();
    assert_eq!(*dry.key("applied"), false);
    assert_eq!(*dry.key("orphans")[0].key("hash"), orphan);
    assert_eq!(*dry.key("bytesReclaimable"), 3);
    assert!(blobs.join(orphan).is_file());
    let human = sandbox.facet().args(["gc", root]).output().unwrap();
    assert!(human.status.success());
    let text = String::from_utf8_lossy(&human.stdout);
    assert!(text.contains("Retention: unlimited"), "{text}");
    assert!(text.contains("Orphaned blobs: 1 (3 B)"), "{text}");
    assert!(text.contains(&format!("  {orphan}\t3 B\n")), "{text}");

    let applied = sandbox.run_json(&["gc", root, "--yes"]).unwrap();
    assert_eq!(*applied.key("applied"), true);
    assert!(!blobs.join(orphan).exists());
    // Threshold 0 blobbed both request and response; gc must keep both referenced files.
    assert_eq!(
        fs::read_dir(&blobs).unwrap().count(),
        2,
        "referenced req and res blobs survive"
    );

    let clean = sandbox.run_json(&["gc", root]).unwrap();
    assert_eq!(*clean.key("orphans"), json!([]));
    assert_golden("gc.json", &normalize(clean)).unwrap();
}

#[test]
fn gc_expires_runs_by_retention_at_cli() {
    let sandbox = Sandbox::new().unwrap();
    let first = record_one_run(&sandbox, &["--inline-body-max", "0"]).unwrap();
    let run_id = first.key("lattice").key("runId").as_str().unwrap();
    sandbox
        .backdate_run(run_id, lattice::now_ms() - 3 * 86_400_000)
        .unwrap();
    record_one_run(&sandbox, &["--inline-body-max", "0"]).unwrap();
    let root = sandbox.root().to_str().unwrap();
    let stamps = sandbox
        .run_json(&[
            "history",
            root,
            "--sql",
            "SELECT started_at FROM runs ORDER BY started_at ASC",
        ])
        .unwrap();
    assert_eq!(stamps.key("rows").as_array().unwrap().len(), 2);
    let gap = stamps.key("rows").idx(1).idx(0).as_i64().unwrap()
        - stamps.key("rows").idx(0).idx(0).as_i64().unwrap();
    assert!(
        gap > 86_400_000,
        "backdated run should be more than a day older"
    );
    let dry = sandbox
        .run_json(&["gc", root, "--history-retention", "1d"])
        .unwrap();
    assert_eq!(*dry.key("applied"), false);
    assert_eq!(*dry.key("retention"), "1d");
    assert_eq!(*dry.key("runsExpired"), 1);
    // Identical bodies share blob files; the fresh run keeps them referenced.
    assert_eq!(dry.key("orphans").as_array().unwrap().len(), 0);
    assert_golden("gc_retention_expired.json", &normalize(dry)).unwrap();
}

#[test]
fn gc_retention_yes_removes_expired_runs_and_keeps_blobs() {
    let sandbox = Sandbox::new().unwrap();
    let first = record_one_run(&sandbox, &["--inline-body-max", "0"]).unwrap();
    let run_id = first.key("lattice").key("runId").as_str().unwrap();
    sandbox
        .backdate_run(run_id, lattice::now_ms() - 3 * 86_400_000)
        .unwrap();
    record_one_run(&sandbox, &["--inline-body-max", "0"]).unwrap();
    let root = sandbox.root().to_str().unwrap();
    let applied = sandbox
        .run_json(&["gc", root, "--history-retention", "1d", "--yes"])
        .unwrap();
    assert_eq!(*applied.key("applied"), true);
    assert_eq!(*applied.key("runsExpired"), 1);
    let history = sandbox.run_json(&["history", root]).unwrap();
    assert_eq!(history.key("runs").as_array().unwrap().len(), 1);
    assert_eq!(
        fs::read_dir(sandbox.root().join(".facet/blobs"))
            .unwrap()
            .count(),
        2,
        "fresh run keeps req and res blobs"
    );
}

#[test]
fn no_record_flag_skips_lattice() {
    let sandbox = Sandbox::new().unwrap();
    let value = record_one_run(&sandbox, &["--no-record"]).unwrap();
    assert_eq!(*value.key("lattice").key("recorded"), false);
    assert_eq!(*value.key("lattice").key("reason"), "disabled");
    assert!(!sandbox.root().join(".facet").exists());
}

#[test]
fn actor_and_tags_are_recorded() {
    let sandbox = Sandbox::new().unwrap();
    let (url, server) = serve_once(ECHO_BODY.to_vec(), "application/json").unwrap();
    let workspace = sandbox.workspace(&url).unwrap();
    let output = sandbox
        .facet()
        .env("FACET_ACTOR", "halo-qa")
        .args([
            "request",
            "run",
            workspace.to_str().unwrap(),
            "items/0",
            "--environment",
            "local",
            "--tag",
            "a",
            "--tag",
            "b",
            "--json",
        ])
        .output()
        .unwrap();
    server.join().unwrap();
    assert!(output.status.success());

    let history = sandbox
        .run_json(&[
            "history",
            sandbox.root().to_str().unwrap(),
            "--actor",
            "halo-qa",
        ])
        .unwrap();
    assert_eq!(*history.key("runs")[0].key("actor"), "halo-qa");
    assert_eq!(*history.key("runs")[0].key("tags"), json!(["a", "b"]));
}

#[test]
fn missing_selector_matches_upstream_category_and_exit_code() {
    let sandbox = Sandbox::new().unwrap();
    let workspace = sandbox.workspace("http://127.0.0.1:9").unwrap();
    let output = sandbox
        .facet()
        .args([
            "request",
            "run",
            workspace.to_str().unwrap(),
            "items/99",
            "--json",
        ])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(4));
    let error: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(*error.key("error").key("category"), "request_not_found");
    assert!(!sandbox.root().join(".facet").exists());
}

#[test]
fn transport_failure_is_recorded_with_null_status() {
    let sandbox = Sandbox::new().unwrap();
    // Port 9 (discard) is closed on a normal host; the connection is refused.
    let workspace = sandbox.workspace("http://127.0.0.1:9").unwrap();
    let output = sandbox
        .facet()
        .args([
            "request",
            "run",
            workspace.to_str().unwrap(),
            "items/0",
            "--environment",
            "local",
            "--json",
        ])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(6));
    let error: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(*error.key("error").key("category"), "network_execution");
    assert_eq!(
        *error
            .key("error")
            .key("details")
            .key("lattice")
            .key("recorded"),
        true
    );

    let history = sandbox
        .run_json(&["history", sandbox.root().to_str().unwrap()])
        .unwrap();
    let row = &history.key("runs")[0];
    assert!(row["status"].is_null());
    assert!(!row["error"].as_str().unwrap().is_empty());
    assert_eq!(*row["response"].key("body").key("retention"), "none");
}

#[test]
fn delegated_commands_are_untouched() {
    let sandbox = Sandbox::new().unwrap();
    let workspace = sandbox.workspace("http://127.0.0.1:9").unwrap();
    let value = sandbox
        .run_json(&["request", "list", workspace.to_str().unwrap()])
        .unwrap();
    assert_eq!(*value.key("schemaVersion"), 1);
    assert_eq!(*value.key("requests")[0].key("selector"), "items/0");
    assert!(!sandbox.root().join(".facet").exists());
}

#[test]
fn session_lifecycle_is_golden_and_start_prints_a_bare_ulid() {
    let sandbox = Sandbox::new().unwrap();
    // Human mode prints the id alone so `$(facet session start)` needs no jq.
    let output = sandbox.facet().args(["session", "start"]).output().unwrap();
    assert!(output.status.success());
    assert!(output.stderr.is_empty());
    let bare = String::from_utf8(output.stdout).unwrap();
    assert!(bare.ends_with('\n'));
    let bare_id = bare.trim().to_owned();
    assert!(lattice::is_ulid(&bare_id), "not a ULID: {bare_id:?}");

    let started = start_halo_session(&sandbox).unwrap();
    let session = started.key("session");
    assert!(lattice::is_ulid(session.key("id").as_str().unwrap()));
    assert_eq!(*session.key("actor"), "halo-qa");
    assert!(session.key("startedAt").is_number());
    assert!(session.key("endedAt").is_null());
    assert_eq!(*session.key("meta").key("note"), "golden");
    assert!(session.key("meta").key("cwd").is_string());
    assert!(
        session.key("meta").get("herdr").is_none(),
        "env is scrubbed"
    );
    assert!(started.key("session").get("runs").is_none(), "no store yet");
    assert_golden("session_start.json", &normalize(started.clone())).unwrap();
    let id = session.key("id").as_str().unwrap().to_owned();

    let shown = sandbox.run_json(&["session", "show", &id]).unwrap();
    assert_eq!(*shown.key("session"), *started.key("session"));
    let current = sandbox
        .run_json_in_session(&id, &["session", "show", "current"])
        .unwrap();
    assert_eq!(*current.key("session").key("id"), id);
}

#[test]
fn session_list_reports_open_sessions_and_actor_filter() {
    let sandbox = Sandbox::new().unwrap();
    let bare = sandbox.facet().args(["session", "start"]).output().unwrap();
    let bare_id = String::from_utf8(bare.stdout).unwrap().trim().to_owned();
    let started = start_halo_session(&sandbox).unwrap();
    let id = started
        .key("session")
        .key("id")
        .as_str()
        .unwrap()
        .to_owned();
    let open = sandbox.run_json(&["session", "list", "--open"]).unwrap();
    let open_ids: Vec<&str> = open
        .key("sessions")
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row.key("id").as_str().unwrap())
        .collect();
    assert_eq!(open_ids.len(), 2);
    assert!(open_ids.contains(&id.as_str()) && open_ids.contains(&bare_id.as_str()));
    let by_actor = sandbox
        .run_json(&["session", "list", "--actor", "halo-qa"])
        .unwrap();
    assert_eq!(by_actor.key("sessions").as_array().unwrap().len(), 1);
    assert_eq!(*by_actor.key("sessions").idx(0).key("id"), id);
    assert_golden("session_list.json", &normalize(by_actor)).unwrap();
}

#[test]
fn session_end_is_idempotent_and_golden() {
    let sandbox = Sandbox::new().unwrap();
    let bare = sandbox.facet().args(["session", "start"]).output().unwrap();
    let bare_id = String::from_utf8(bare.stdout).unwrap().trim().to_owned();
    let started = start_halo_session(&sandbox).unwrap();
    let id = started
        .key("session")
        .key("id")
        .as_str()
        .unwrap()
        .to_owned();
    let ended = sandbox.run_json(&["session", "end", &id]).unwrap();
    assert_eq!(*ended.key("alreadyEnded"), false);
    assert!(ended.key("session").key("endedAt").is_number());
    assert_golden("session_end.json", &normalize(ended.clone())).unwrap();
    let again = sandbox.run_json(&["session", "end", &id]).unwrap();
    assert_eq!(*again.key("alreadyEnded"), true);
    assert_eq!(
        *again.key("session").key("endedAt"),
        *ended.key("session").key("endedAt")
    );
    let from_env = sandbox
        .run_json_in_session(&bare_id, &["session", "end"])
        .unwrap();
    assert_eq!(*from_env.key("session").key("id"), bare_id);
    assert_eq!(*from_env.key("alreadyEnded"), false);
    let none_open = sandbox.run_json(&["session", "list", "--open"]).unwrap();
    assert_eq!(*none_open.key("sessions"), json!([]));
    assert_eq!(
        sandbox
            .run_json(&["session", "list"])
            .unwrap()
            .key("sessions")
            .as_array()
            .unwrap()
            .len(),
        2
    );
}

#[test]
fn session_errors_use_exit_codes_and_categories() {
    let sandbox = Sandbox::new().unwrap();
    let (code, error) = sandbox.run_error_json(&["session", "end"]).unwrap();
    assert_eq!(code, 5);
    assert_eq!(*error.key("error").key("category"), "session_not_set");
    let (code, error) = sandbox
        .run_error_json(&["session", "show", UNKNOWN_ULID])
        .unwrap();
    assert_eq!(code, 4);
    assert_eq!(*error.key("error").key("category"), "session_not_found");
    assert_golden("error_session_not_found.json", &normalize_error(error)).unwrap();
    let (code, error) = sandbox
        .run_error_json(&["session", "end", UNKNOWN_ULID])
        .unwrap();
    assert_eq!(code, 4);
    assert_eq!(*error.key("error").key("category"), "session_not_found");
    let (code, error) = sandbox
        .run_error_json(&["session", "start", "--meta", "[1]"])
        .unwrap();
    assert_eq!(code, 2);
    assert_eq!(*error.key("error").key("category"), "invalid_arguments");
    let (code, _) = sandbox.run_error_json(&["session", "frobnicate"]).unwrap();
    assert_eq!(code, 2);
}

#[test]
fn history_id_is_golden_and_exclusive_with_filters() {
    let sandbox = Sandbox::new().unwrap();
    let run = record_one_run(&sandbox, &[]).unwrap();
    let run_id = run.key("lattice").key("runId").as_str().unwrap();
    let root = sandbox.root().to_str().unwrap();
    let one = sandbox
        .run_json(&["history", root, "--id", run_id])
        .unwrap();
    assert!(one.get("runs").is_none(), "--id is one object, not a list");
    assert_eq!(*one.key("run").key("id"), run_id);
    assert_eq!(*one.key("run").key("requestPath"), "items/0");
    assert_eq!(
        *one.key("workspace").key("id"),
        *run.key("lattice").key("workspaceId")
    );
    assert!(
        one.key("run")
            .key("response")
            .key("body")
            .get("content")
            .is_none()
    );
    assert_golden("history_id.json", &normalize(one)).unwrap();
    let with_bodies = sandbox
        .run_json(&["history", root, "--id", run_id, "--bodies"])
        .unwrap();
    assert_eq!(
        *with_bodies
            .key("run")
            .key("response")
            .key("body")
            .key("content"),
        r#"{"users":[]}"#
    );
}

#[test]
fn history_id_human_mode_prints_header_and_row() {
    let sandbox = Sandbox::new().unwrap();
    let run = record_one_run(&sandbox, &[]).unwrap();
    let run_id = run.key("lattice").key("runId").as_str().unwrap();
    let root = sandbox.root().to_str().unwrap();
    let human = sandbox
        .facet()
        .args(["history", root, "--id", run_id])
        .output()
        .unwrap();
    assert!(human.status.success());
    let text = String::from_utf8(human.stdout).unwrap();
    assert_eq!(text.lines().count(), 2, "header plus one row");
    assert!(text.lines().nth(1).unwrap().starts_with(run_id));
}

#[test]
fn history_id_rejects_conflicting_filters_and_missing_runs() {
    let sandbox = Sandbox::new().unwrap();
    let run = record_one_run(&sandbox, &[]).unwrap();
    let run_id = run.key("lattice").key("runId").as_str().unwrap();
    let root = sandbox.root().to_str().unwrap();
    let (code, error) = sandbox
        .run_error_json(&["history", root, "--id", UNKNOWN_ULID])
        .unwrap();
    assert_eq!(code, 4);
    assert_eq!(*error.key("error").key("category"), "run_not_found");
    assert_golden("error_run_not_found.json", &normalize_error(error)).unwrap();
    for extra in [
        &["--status", "200"][..],
        &["--tag", "x"][..],
        &["--sql", "SELECT 1"][..],
    ] {
        let mut arguments = vec!["history", root, "--id", run_id];
        arguments.extend_from_slice(extra);
        let (code, error) = sandbox.run_error_json(&arguments).unwrap();
        assert_eq!(code, 2, "{extra:?}");
        assert_eq!(*error.key("error").key("category"), "invalid_arguments");
    }
    let empty = Sandbox::new().unwrap();
    let (code, error) = empty
        .run_error_json(&["history", empty.root().to_str().unwrap(), "--id", run_id])
        .unwrap();
    assert_eq!(code, 4);
    assert_eq!(*error.key("error").key("category"), "run_not_found");
}

#[test]
fn history_session_filter_and_mint_if_missing() {
    let sandbox = Sandbox::new().unwrap();
    let root = sandbox.root().to_str().unwrap();
    let started = sandbox
        .run_json(&["session", "start", "--actor", "claude.halo-fullstack"])
        .unwrap();
    let id = started
        .key("session")
        .key("id")
        .as_str()
        .unwrap()
        .to_owned();
    let first = record_run_with(&sandbox, &[("FACET_SESSION", &id)], &[]).unwrap();
    let second = record_run_with(&sandbox, &[("FACET_SESSION", &id)], &["--tag", "smoke"]).unwrap();
    let outside = record_one_run(&sandbox, &[]).unwrap();
    assert_eq!(run_count(&sandbox, &["history", root]).unwrap(), 3);
    let in_session = sandbox
        .run_json(&["history", root, "--session", &id])
        .unwrap();
    let rows = in_session.key("runs").as_array().unwrap();
    assert_eq!(rows.len(), 2);
    assert!(rows.iter().all(|row| *row.key("sessionId") == id));
    let ids: Vec<&Value> = rows.iter().map(|row| row.key("id")).collect();
    assert!(ids.contains(&first.key("lattice").key("runId")));
    assert!(ids.contains(&second.key("lattice").key("runId")));
    assert!(!ids.contains(&outside.key("lattice").key("runId")));
    assert_golden("history_session.json", &normalize(in_session)).unwrap();
    let current = sandbox
        .run_json_in_session(&id, &["history", root, "--session", "current"])
        .unwrap();
    assert_eq!(current.key("runs").as_array().unwrap().len(), 2);
    let (code, error) = sandbox
        .run_error_json(&["history", root, "--session", "current"])
        .unwrap();
    assert_eq!(code, 5);
    assert_eq!(*error.key("error").key("category"), "session_not_set");
    assert_golden("error_session_not_set.json", &normalize_error(error)).unwrap();
}

#[test]
fn session_rows_report_run_counts() {
    let sandbox = Sandbox::new().unwrap();
    let started = sandbox
        .run_json(&["session", "start", "--actor", "claude.halo-fullstack"])
        .unwrap();
    let id = started
        .key("session")
        .key("id")
        .as_str()
        .unwrap()
        .to_owned();
    record_run_with(&sandbox, &[("FACET_SESSION", &id)], &[]).unwrap();
    record_run_with(&sandbox, &[("FACET_SESSION", &id)], &["--tag", "smoke"]).unwrap();
    let shown = sandbox.run_json(&["session", "show", &id]).unwrap();
    assert_eq!(*shown.key("session").key("runs"), 2);
    let listed = sandbox.run_json(&["session", "list"]).unwrap();
    assert_eq!(*listed.key("sessions").idx(0).key("runs"), 2);
}

#[test]
fn session_mints_unknown_session_from_first_run() {
    let sandbox = Sandbox::new().unwrap();
    let (code, error) = sandbox
        .run_error_json(&["session", "show", UNKNOWN_ULID])
        .unwrap();
    assert_eq!(code, 4);
    assert_eq!(*error.key("error").key("category"), "session_not_found");
    record_run_with(
        &sandbox,
        &[("FACET_SESSION", UNKNOWN_ULID), ("FACET_ACTOR", "halo-qa")],
        &[],
    )
    .unwrap();
    let minted = sandbox
        .run_json(&["session", "show", UNKNOWN_ULID])
        .unwrap();
    assert_eq!(*minted.key("session").key("id"), UNKNOWN_ULID);
    assert_eq!(*minted.key("session").key("actor"), "halo-qa");
    assert!(minted.key("session").key("endedAt").is_null());
    assert!(minted.key("session").key("meta").is_null());
    assert_eq!(*minted.key("session").key("runs"), 1);
}

#[test]
fn session_mint_is_stable_across_later_runs() {
    let sandbox = Sandbox::new().unwrap();
    let root = sandbox.root().to_str().unwrap();
    record_run_with(
        &sandbox,
        &[("FACET_SESSION", UNKNOWN_ULID), ("FACET_ACTOR", "halo-qa")],
        &[],
    )
    .unwrap();
    let minted = sandbox
        .run_json(&["session", "show", UNKNOWN_ULID])
        .unwrap();
    record_run_with(
        &sandbox,
        &[
            ("FACET_SESSION", UNKNOWN_ULID),
            ("FACET_ACTOR", "someone-else"),
        ],
        &[],
    )
    .unwrap();
    let again = sandbox
        .run_json(&["session", "show", UNKNOWN_ULID])
        .unwrap();
    assert_eq!(*again.key("session").key("actor"), "halo-qa");
    assert_eq!(
        *again.key("session").key("startedAt"),
        *minted.key("session").key("startedAt")
    );
    assert_eq!(*again.key("session").key("runs"), 2);
    assert_golden("session_show.json", &normalize(again)).unwrap();
    assert_eq!(
        run_count(&sandbox, &["history", root, "--session", UNKNOWN_ULID]).unwrap(),
        2
    );
}

#[test]
fn history_environment_tag_and_hash_filters() {
    let sandbox = Sandbox::new().unwrap();
    let tagged = record_one_run(&sandbox, &TAGGED).unwrap();
    record_one_run(&sandbox, &[]).unwrap();
    let root = sandbox.root().to_str().unwrap();
    let tagged_id = tagged.key("lattice").key("runId").as_str().unwrap();
    assert_eq!(
        run_count(&sandbox, &["history", root, "--environment", "local"]).unwrap(),
        2
    );
    assert_eq!(
        run_count(&sandbox, &["history", root, "--environment", "prod"]).unwrap(),
        0
    );
    assert_eq!(
        run_count(&sandbox, &["history", root, "--tag", "smoke"]).unwrap(),
        1
    );
    assert_eq!(
        run_count(
            &sandbox,
            &["history", root, "--tag", "smoke", "--tag", "golden"]
        )
        .unwrap(),
        1
    );
    assert_eq!(
        run_count(
            &sandbox,
            &["history", root, "--tag", "smoke", "--tag", "nope"]
        )
        .unwrap(),
        0,
        "tag filter ANDs"
    );
    let by_tag = sandbox
        .run_json(&["history", root, "--tag", "smoke"])
        .unwrap();
    assert_eq!(*by_tag.key("runs").idx(0).key("id"), tagged_id);
}

#[test]
fn history_hash_filter_is_column_agnostic_and_case_insensitive() {
    let sandbox = Sandbox::new().unwrap();
    let tagged = record_one_run(&sandbox, &TAGGED).unwrap();
    record_one_run(&sandbox, &[]).unwrap();
    let root = sandbox.root().to_str().unwrap();
    let tagged_id = tagged.key("lattice").key("runId").as_str().unwrap();
    let response_hash = tagged
        .key("lattice")
        .key("responseBody")
        .key("hash")
        .as_str()
        .unwrap();
    let by_response = sandbox
        .run_json(&["history", root, "--tag", "smoke", "--hash", response_hash])
        .unwrap();
    assert_eq!(by_response.key("runs").as_array().unwrap().len(), 1);
    assert_eq!(*by_response.key("runs").idx(0).key("id"), tagged_id);
    assert_eq!(
        *by_response.key("runs").idx(0).key("matchedHash"),
        "responseBody"
    );
    assert_golden("history_tag_hash.json", &normalize(by_response)).unwrap();
    let upper = sandbox
        .run_json(&["history", root, "--hash", &response_hash.to_uppercase()])
        .unwrap();
    assert_eq!(upper.key("runs").as_array().unwrap().len(), 1);
    let (code, _) = sandbox
        .run_error_json(&["history", root, "--hash", "nope", "--sql", "SELECT 1"])
        .unwrap();
    assert_eq!(code, 2);
}

#[test]
fn history_hash_filter_matches_request_and_body_hashes() {
    let sandbox = Sandbox::new().unwrap();
    let tagged = record_one_run(&sandbox, &TAGGED).unwrap();
    record_one_run(&sandbox, &[]).unwrap();
    let root = sandbox.root().to_str().unwrap();
    let tagged_id = tagged.key("lattice").key("runId").as_str().unwrap();
    let request_hash = tagged.key("lattice").key("requestHash").as_str().unwrap();
    let by_request = sandbox
        .run_json(&["history", root, "--hash", request_hash])
        .unwrap();
    let rows = by_request.key("runs").as_array().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(*rows.idx(0).key("id"), tagged_id);
    assert_eq!(*rows.idx(0).key("matchedHash"), "request");
    let body_hash = rows
        .idx(0)
        .key("request")
        .key("body")
        .key("hash")
        .as_str()
        .unwrap();
    let by_body = sandbox
        .run_json(&["history", root, "--hash", body_hash])
        .unwrap();
    let rows = by_body.key("runs").as_array().unwrap();
    assert_eq!(rows.len(), 2);
    assert!(
        rows.iter()
            .all(|row| *row.key("matchedHash") == "requestBody")
    );
    let plain = sandbox.run_json(&["history", root]).unwrap();
    assert!(plain.key("runs").idx(0).get("matchedHash").is_none());
    assert_eq!(
        run_count(&sandbox, &["history", root, "--hash", &"0".repeat(64)]).unwrap(),
        0
    );
}

fn record_original_run(
    sandbox: &Sandbox,
) -> Result<(String, String, String, String), Box<dyn std::error::Error>> {
    let (url, server) = serve_once(ECHO_BODY.to_vec(), "application/json")?;
    let workspace = sandbox.workspace(&url)?;
    let ws = workspace.to_str().ok_or("workspace path")?.to_owned();
    let original = sandbox.run_json(&[
        "request",
        "run",
        &ws,
        "items/0",
        "--environment",
        "local",
        "--tag",
        "smoke",
    ])?;
    server
        .join()
        .map_err(|error| format!("mock server panicked: {error:?}"))?;
    let lattice = original.key("lattice");
    let run_id = lattice.key("runId").as_str().ok_or("run id")?.to_owned();
    let request_hash = lattice
        .key("requestHash")
        .as_str()
        .ok_or("request hash")?
        .to_owned();
    Ok((url, ws, run_id, request_hash))
}

fn assert_replay_lineage(replayed: &Value, run_id: &str, request_hash: &str) {
    assert_eq!(*replayed.key("response").key("status"), 200, "status");
    assert_eq!(*replayed.key("lattice").key("recorded"), true, "recorded");
    assert_eq!(
        *replayed.key("lattice").key("replayedFrom"),
        run_id,
        "lineage"
    );
    assert_eq!(*replayed.key("lattice").key("hashChanged"), false, "hash");
    assert_eq!(
        *replayed.key("lattice").key("requestHash"),
        request_hash,
        "request hash"
    );
}

#[test]
fn replay_uses_current_yaml_and_records_lineage() {
    let sandbox = Sandbox::new().unwrap();
    let (url, ws, run_id, request_hash) = record_original_run(&sandbox).unwrap();
    let ws = ws.as_str();
    let again = serve_again(&url, ECHO_BODY.to_vec()).unwrap();
    let replayed = sandbox
        .run_json(&["replay", &run_id, ws, "--tag", "again"])
        .unwrap();
    assert_eq!(again.join().unwrap(), br#"{"source":"cli"}"#);
    assert_replay_lineage(&replayed, &run_id, &request_hash);
    assert_golden("replay.json", &normalize(replayed.clone())).unwrap();
    let replay_id = replayed
        .key("lattice")
        .key("runId")
        .as_str()
        .unwrap()
        .to_owned();
    let row = sandbox
        .run_json(&["history", ws, "--id", &replay_id])
        .unwrap();
    assert_eq!(*row.key("run").key("replayedFrom"), run_id);
    assert_eq!(*row.key("run").key("tags"), json!(["smoke", "again"]));
    assert_eq!(*row.key("run").key("varNames"), json!([]));
    assert_eq!(*row.key("run").key("environment"), "local");
    let source = sandbox.run_json(&["history", ws, "--id", &run_id]).unwrap();
    assert!(source.key("run").key("replayedFrom").is_null());
    let lineage = sandbox
        .run_json(&[
            "history",
            ws,
            "--sql",
            &format!("SELECT count(*) FROM runs WHERE replayed_from = '{run_id}'"),
        ])
        .unwrap();
    assert_eq!(lineage.key("rows").idx(0).idx(0), 1);
    let human = sandbox
        .facet()
        .args(["replay", &run_id, ws, "--no-record"])
        .output();
    assert!(human.is_ok());
}

#[test]
fn replay_frozen_refuses_changed_request_without_recording() {
    let sandbox = Sandbox::new().unwrap();
    let (_url, ws, run_id, _hash) = record_original_run(&sandbox).unwrap();
    let ws = ws.as_str();
    let var = format!("serverUrl={}", "http://127.0.0.1:9");
    let before = run_count(&sandbox, &["history", ws]).unwrap();
    let (code, error) = sandbox
        .run_error_json(&["replay", &run_id, ws, "--var", &var, "--frozen"])
        .unwrap();
    assert_eq!(code, 1);
    assert_eq!(*error.key("error").key("category"), "replay_changed");
    assert_eq!(
        *error.key("error").key("details").key("replayedFrom"),
        run_id
    );
    assert_ne!(
        *error.key("error").key("details").key("recordedHash"),
        *error.key("error").key("details").key("currentHash")
    );
    assert_golden("error_replay_changed.json", &normalize_error(error)).unwrap();
    assert_eq!(
        run_count(&sandbox, &["history", ws]).unwrap(),
        before,
        "no row on refuse"
    );
}

#[test]
fn replay_with_var_warns_and_records_var_names() {
    let sandbox = Sandbox::new().unwrap();
    let (_url, ws, run_id, _hash) = record_original_run(&sandbox).unwrap();
    let ws = ws.as_str();
    let (moved_url, moved) = serve_once(ECHO_BODY.to_vec(), "application/json").unwrap();
    let var = format!("serverUrl={moved_url}");
    let output = sandbox
        .facet()
        .args(["replay", &run_id, ws, "--var", &var, "--json"])
        .output()
        .unwrap();
    moved.join().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("warning: request changed since"),
        "{stderr}"
    );
    let changed: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(*changed.key("lattice").key("hashChanged"), true);
    assert_eq!(*changed.key("lattice").key("replayedFrom"), run_id);
    let changed_id = changed.key("lattice").key("runId").as_str().unwrap();
    let changed_row = sandbox
        .run_json(&["history", ws, "--id", changed_id])
        .unwrap();
    assert_eq!(
        *changed_row.key("run").key("varNames"),
        json!(["serverUrl"])
    );
    let dump = sandbox
        .run_json(&["history", ws, "--sql", "SELECT var_names FROM runs"])
        .unwrap();
    assert!(
        !dump.to_string().contains(&moved_url),
        "--var values must never persist"
    );
}

#[test]
fn replaying_a_var_run_without_its_var_warns() {
    let sandbox = Sandbox::new().unwrap();
    let (url, ws, run_id, _hash) = record_original_run(&sandbox).unwrap();
    let ws = ws.as_str();
    let (moved_url, moved) = serve_once(ECHO_BODY.to_vec(), "application/json").unwrap();
    let var = format!("serverUrl={moved_url}");
    let output = sandbox
        .facet()
        .args(["replay", &run_id, ws, "--var", &var, "--json"])
        .output()
        .unwrap();
    moved.join().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let changed: Value = serde_json::from_slice(&output.stdout).unwrap();
    let changed_id = changed
        .key("lattice")
        .key("runId")
        .as_str()
        .unwrap()
        .to_owned();
    let again = serve_again(&url, ECHO_BODY.to_vec()).unwrap();
    let output = sandbox
        .facet()
        .args(["replay", &changed_id, ws, "--json"])
        .output()
        .unwrap();
    again.join().unwrap();
    assert!(output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("was recorded with --var serverUrl"),
        "{stderr}"
    );
    assert!(stderr.contains("request changed since"), "{stderr}");
}

#[test]
fn replay_errors_for_unknown_run_and_missing_store() {
    let sandbox = Sandbox::new().unwrap();
    let (_url, ws, run_id, _hash) = record_original_run(&sandbox).unwrap();
    let ws = ws.as_str();
    let (code, error) = sandbox
        .run_error_json(&["replay", UNKNOWN_ULID, ws])
        .unwrap();
    assert_eq!(code, 4);
    assert_eq!(*error.key("error").key("category"), "run_not_found");
    assert!(error.key("error").get("details").is_none());
    let empty = Sandbox::new().unwrap();
    let empty_ws = empty.workspace("http://127.0.0.1:9").unwrap();
    let (code, error) = empty
        .run_error_json(&["replay", &run_id, empty_ws.to_str().unwrap()])
        .unwrap();
    assert_eq!(code, 9);
    assert_eq!(*error.key("error").key("category"), "lattice_not_found");
    let (code, _) = sandbox.run_error_json(&["replay"]).unwrap();
    assert_eq!(code, 2);
}

#[test]
fn replay_of_run_in_other_workspace_names_workspace() {
    let sandbox = Sandbox::new().unwrap();
    let (_url, ws, _run_id, _hash) = record_original_run(&sandbox).unwrap();
    let ws = ws.as_str();
    let other_dir = sandbox.root().join("other");
    fs::create_dir_all(&other_dir).unwrap();
    let source = fs::read_to_string(fixture("phase5-http.yml")).unwrap();
    let other_ws = other_dir.join("workspace.yml");
    let (other_url, other_server) = serve_once(ECHO_BODY.to_vec(), "application/json").unwrap();
    fs::write(&other_ws, source.replace("__SERVER_URL__", &other_url)).unwrap();
    let other_run = sandbox
        .run_json(&[
            "request",
            "run",
            other_ws.to_str().unwrap(),
            "items/0",
            "--environment",
            "local",
        ])
        .unwrap();
    other_server.join().unwrap();
    let other_id = other_run.key("lattice").key("runId").as_str().unwrap();
    let (code, error) = sandbox.run_error_json(&["replay", other_id, ws]).unwrap();
    assert_eq!(code, 4);
    assert_eq!(
        *error.key("error").key("details").key("workspaceId"),
        *other_run.key("lattice").key("workspaceId")
    );
    assert_golden("error_replay_run_elsewhere.json", &normalize_error(error)).unwrap();
}

fn assert_equal_diff(equal: &Value) {
    assert_eq!(*equal.key("equal"), true, "equal flag");
    assert_eq!(
        *equal.key("changes"),
        json!([
            { "field": "durationMs", "a": 10, "b": 20 },
            { "field": "tags", "a": [], "b": ["retry"] },
        ]),
        "changes"
    );
    assert_eq!(
        *equal.key("request").key("hash").key("equal"),
        true,
        "request hash"
    );
    assert_eq!(
        *equal.key("request").key("body").key("equal"),
        true,
        "request body"
    );
    assert_eq!(
        *equal.key("response").key("body").key("equal"),
        true,
        "response body"
    );
    assert_eq!(
        *equal.key("response").key("body").key("a").key("retention"),
        "inline",
        "retention"
    );
    assert!(
        equal
            .key("response")
            .key("body")
            .key("a")
            .key("hash")
            .is_string(),
        "inline bodies are hashed"
    );
}

#[test]
fn diff_is_hash_first_and_exit_1_when_different() {
    let sandbox = Sandbox::new().unwrap();
    let (url, server) = serve_once(ECHO_BODY.to_vec(), "application/json").unwrap();
    let workspace = sandbox.workspace(&url).unwrap();
    let ws = workspace.to_str().unwrap();
    let a = sandbox
        .run_json(&["request", "run", ws, "items/0", "--environment", "local"])
        .unwrap();
    server.join().unwrap();
    let id_a = a.key("lattice").key("runId").as_str().unwrap().to_owned();
    let again = serve_again(&url, ECHO_BODY.to_vec()).unwrap();
    let b = sandbox
        .run_json(&["replay", &id_a, ws, "--tag", "retry"])
        .unwrap();
    again.join().unwrap();
    let id_b = b.key("lattice").key("runId").as_str().unwrap().to_owned();
    sandbox.set_duration_ms(&id_a, 10).unwrap();
    sandbox.set_duration_ms(&id_b, 20).unwrap();
    let equal = sandbox.run_json(&["diff", &id_a, &id_b, ws]).unwrap();
    assert_equal_diff(&equal);
    let hash = equal
        .key("request")
        .key("hash")
        .key("a")
        .as_str()
        .unwrap_or_default();
    let short = format!("{}…", hash.get(..12).unwrap_or(hash));
    assert_golden("diff_equal.json", &normalize(equal)).unwrap();
    let status = sandbox
        .facet()
        .args(["diff", &id_a, &id_b, ws])
        .output()
        .unwrap();
    assert_eq!(status.status.code(), Some(0));
    let human = String::from_utf8_lossy(&status.stdout);
    assert!(
        human.contains(&format!("request hash: equal ({short})")),
        "{human}"
    );
    assert!(human.contains("response body: equal"), "{human}");
}

fn assert_changed_diff(changed: &Value) {
    assert_eq!(*changed.key("equal"), false, "equal flag");
    let fields: Vec<Option<&str>> = changed
        .key("changes")
        .as_array()
        .into_iter()
        .flatten()
        .map(|change| change.key("field").as_str())
        .collect();
    assert!(!fields.is_empty(), "changes should be listed");
    assert!(
        fields.contains(&Some("url")) && fields.contains(&Some("requestHash")),
        "{fields:?}"
    );
    assert!(
        fields.contains(&Some("response.headers")),
        "content-length moved: {fields:?}"
    );
    assert!(!fields.contains(&Some("status")), "status should be equal");
    let request = changed.key("request");
    let response = changed.key("response");
    assert_eq!(*request.key("hash").key("equal"), false, "request hash");
    assert_eq!(
        *request.key("body").key("equal"),
        true,
        "same request body blob"
    );
    assert_eq!(*response.key("body").key("equal"), false, "response body");
    let text = response.key("body").key("text").as_str();
    assert!(
        text.is_some_and(|text| text.starts_with("--- a\n+++ b\n@@ ")),
        "{text:?}"
    );
    assert!(
        text.is_some_and(|text| text.contains("-{\"users\":[]}\n+{\"users\":[1]}\n")),
        "{text:?}"
    );
}

#[test]
fn diff_reports_changed_response_fields_and_bodies_text() {
    let sandbox = Sandbox::new().unwrap();
    let (url, server) = serve_once(ECHO_BODY.to_vec(), "application/json").unwrap();
    let workspace = sandbox.workspace(&url).unwrap();
    let ws = workspace.to_str().unwrap();
    let a = sandbox
        .run_json(&["request", "run", ws, "items/0", "--environment", "local"])
        .unwrap();
    server.join().unwrap();
    let id_a = a.key("lattice").key("runId").as_str().unwrap().to_owned();
    let c = record_run_body(&sandbox, br#"{"users":[1]}"#).unwrap();
    let id_c = c.key("lattice").key("runId").as_str().unwrap().to_owned();
    sandbox.set_duration_ms(&id_a, 10).unwrap();
    sandbox.set_duration_ms(&id_c, 30).unwrap();
    let output = sandbox
        .facet()
        .args(["diff", &id_a, &id_c, ws, "--bodies", "--json"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    let changed: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_changed_diff(&changed);
    assert_golden("diff_changed.json", &normalize(changed)).unwrap();
}

#[test]
fn diff_without_bodies_omits_text_but_reports_difference() {
    let sandbox = Sandbox::new().unwrap();
    let (url, server) = serve_once(ECHO_BODY.to_vec(), "application/json").unwrap();
    let workspace = sandbox.workspace(&url).unwrap();
    let ws = workspace.to_str().unwrap();
    let a = sandbox
        .run_json(&["request", "run", ws, "items/0", "--environment", "local"])
        .unwrap();
    server.join().unwrap();
    let id_a = a.key("lattice").key("runId").as_str().unwrap().to_owned();
    let c = record_run_body(&sandbox, br#"{"users":[1]}"#).unwrap();
    let id_c = c.key("lattice").key("runId").as_str().unwrap().to_owned();
    let terse = sandbox
        .facet()
        .args(["diff", &id_a, &id_c, ws, "--json"])
        .output()
        .unwrap();
    assert_eq!(terse.status.code(), Some(1));
    let terse: Value = serde_json::from_slice(&terse.stdout).unwrap();
    assert!(terse.key("response").key("body").key("text").is_null());
    let human = sandbox
        .facet()
        .args(["diff", &id_a, &id_c, ws])
        .output()
        .unwrap();
    assert_eq!(human.status.code(), Some(1));
    let text = String::from_utf8_lossy(&human.stdout);
    assert!(text.contains("FIELD\tA\tB"), "{text}");
    assert!(text.contains("response body: differs"), "{text}");
    let quiet = sandbox
        .facet()
        .args(["diff", &id_a, &id_c, ws, "--quiet"])
        .output()
        .unwrap();
    assert_eq!(quiet.status.code(), Some(1));
    assert!(quiet.stdout.is_empty());
}

#[test]
fn diff_missing_runs_and_store_exit_codes() {
    let sandbox = Sandbox::new().unwrap();
    let run = record_one_run(&sandbox, &[]).unwrap();
    let id_a = run.key("lattice").key("runId").as_str().unwrap().to_owned();
    let ws = sandbox.root().to_str().unwrap();
    let (code, error) = sandbox
        .run_error_json(&["diff", &id_a, UNKNOWN_ULID, ws])
        .unwrap();
    assert_eq!(code, 4);
    assert_eq!(*error.key("error").key("category"), "run_not_found");
    assert_eq!(
        *error.key("error").key("details").key("missing"),
        json!([UNKNOWN_ULID])
    );
    assert_golden("error_diff_run_not_found.json", &normalize_error(error)).unwrap();
    let empty = Sandbox::new().unwrap();
    let (code, error) = empty
        .run_error_json(&["diff", &id_a, UNKNOWN_ULID, empty.root().to_str().unwrap()])
        .unwrap();
    assert_eq!(code, 9);
    assert_eq!(*error.key("error").key("category"), "lattice_not_found");
    let (code, _) = sandbox.run_error_json(&["diff", &id_a]).unwrap();
    assert_eq!(code, 2);
    let two_args = sandbox.run_json(&["diff", &id_a, &id_a]).unwrap();
    assert_eq!(*two_args.key("equal"), true, "two-arg diff uses cwd");
}

#[test]
fn replay_with_only_run_id_uses_the_current_workspace() {
    let sandbox = Sandbox::new().unwrap();
    let (url, ws, run_id, _hash) = record_original_run(&sandbox).unwrap();
    let root_config = sandbox.root().join("opencollection.yml");
    std::fs::rename(&ws, &root_config).unwrap();
    let again = serve_again(&url, ECHO_BODY.to_vec()).unwrap();
    let output = sandbox
        .facet()
        .args(["replay", &run_id, "--no-record", "--json"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "stdout: {} stderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    again.join().unwrap();
    let replayed: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(*replayed.key("lattice").key("replayedFrom"), run_id);
}

#[test]
fn replay_without_recording_skips_lattice_rows() {
    let sandbox = Sandbox::new().unwrap();
    let (url, ws, run_id, _hash) = record_original_run(&sandbox).unwrap();
    let before = run_count(&sandbox, &["history", &ws]).unwrap();
    let again = serve_again(&url, ECHO_BODY.to_vec()).unwrap();
    let no_record = sandbox
        .facet()
        .args(["replay", &run_id, &ws, "--no-record"])
        .output()
        .unwrap();
    again.join().unwrap();
    assert!(no_record.status.success());
    assert_eq!(
        run_count(&sandbox, &["history", &ws]).unwrap(),
        before,
        "--no-record must not record"
    );
    let again = serve_again(&url, ECHO_BODY.to_vec()).unwrap();
    let disabled = sandbox
        .facet()
        .env("FACET_NO_RECORD", "1")
        .args(["replay", &run_id, &ws])
        .output()
        .unwrap();
    again.join().unwrap();
    assert!(disabled.status.success());
    assert_eq!(
        run_count(&sandbox, &["history", &ws]).unwrap(),
        before,
        "FACET_NO_RECORD must not record"
    );
}

#[test]
fn replay_human_reports_request_unchanged() {
    let sandbox = Sandbox::new().unwrap();
    let (url, ws, run_id, _hash) = record_original_run(&sandbox).unwrap();
    let again = serve_again(&url, ECHO_BODY.to_vec()).unwrap();
    let human = sandbox
        .facet()
        .args(["replay", &run_id, &ws, "--no-record"])
        .output()
        .unwrap();
    again.join().unwrap();
    assert!(human.status.success());
    let text = String::from_utf8_lossy(&human.stdout);
    assert!(text.contains("replayed from"), "{text}");
    assert!(text.contains("(request unchanged)"), "{text}");
}

#[test]
fn session_start_records_herdr_metadata_from_environment() {
    let sandbox = Sandbox::new().unwrap();
    let output = sandbox
        .facet()
        .env("HERDR_WORKSPACE_ID", "w1")
        .env("HERDR_TAB_ID", "t1")
        .env("HERDR_PANE_ID", "p1")
        .args(["session", "start", "--json"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let value: Value = serde_json::from_slice(&output.stdout).unwrap();
    let herdr = value.key("session").key("meta").key("herdr");
    assert_eq!(*herdr.key("workspace"), "w1");
    assert_eq!(*herdr.key("tab"), "t1");
    assert_eq!(*herdr.key("pane"), "p1");
}

const SECRET_VALUE: &str = "hunter2-never-in-history";

/// Every read surface an agent has must be free of the secret value.
fn assert_no_secret_anywhere(
    sandbox: &Sandbox,
    ws: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    let surfaces = [
        sandbox.run_json(&["history", ws, "--bodies"])?.to_string(),
        sandbox
            .run_json(&["history", ws, "--sql", "SELECT * FROM runs"])?
            .to_string(),
        sandbox.run_json(&["env", "list", ws])?.to_string(),
        sandbox.run_json(&["session", "list"])?.to_string(),
    ];
    for surface in surfaces {
        if surface.contains(SECRET_VALUE) {
            return Err(format!("secret leaked: {surface}").into());
        }
        if surface.contains("enc:v1:") {
            return Err(format!("secret ref leaked: {surface}").into());
        }
        if surface.contains("test-master-key") {
            return Err(format!("key leaked: {surface}").into());
        }
    }
    Ok(())
}

#[test]
fn secret_request_body_blob_is_scrubbed_at_write() {
    let sandbox = Sandbox::new().unwrap();
    let (url, server) = serve_once(ECHO_BODY.to_vec(), "application/json").unwrap();
    let workspace = sandbox.secret_workspace(&url).unwrap();
    let ws = workspace.to_str().unwrap();
    sandbox
        .env_set_secret(ws, "local", "token", SECRET_VALUE)
        .unwrap();
    let run = sandbox
        .run_json(&[
            "request",
            "run",
            ws,
            "items/0",
            "--environment",
            "local",
            "--inline-body-max",
            "0",
        ])
        .unwrap();
    assert_eq!(
        String::from_utf8(server.join().unwrap()).unwrap(),
        format!(r#"{{"token":"{SECRET_VALUE}"}}"#),
        "the raw body is sent"
    );
    let run_id = run.key("lattice").key("runId").as_str().unwrap();
    let row = sandbox.run_json(&["history", ws, "--id", run_id]).unwrap();
    let body = row.key("run").key("request").key("body");
    let hash = body.key("hash").as_str().unwrap().to_owned();
    let stored = fs::read(sandbox.root().join(".facet/blobs").join(&hash)).unwrap();
    assert_eq!(stored, br#"{"token":"<redacted>"}"#);
    assert_eq!(
        lattice::sha256_hex(&stored),
        hash,
        "addressed by stored bytes"
    );
    let blob = sandbox.run_json(&["blob", &hash, ws]).unwrap();
    assert_golden("blob_request_scrubbed.json", &normalize(blob)).unwrap();
    assert_no_secret_anywhere(&sandbox, ws).unwrap();
}

#[test]
fn secret_hydration_overlays_lattice_values_before_resolve() {
    let sandbox = Sandbox::new().unwrap();
    let workspace = sandbox.secret_workspace("http://127.0.0.1:9").unwrap();
    let ws = workspace.to_str().unwrap();
    let run = ["request", "run", ws, "items/0", "--environment", "local"];

    // Declared secret, no value anywhere: core refuses, never sends empty.
    let (code, error) = sandbox.run_error_json(&run).unwrap();
    assert_eq!(code, 5);
    assert_eq!(
        *error.key("error").key("category"),
        "secret_variable_unavailable"
    );

    // `facet env set --secret` stores through the secrets layer; list is
    // metadata only.
    let set = sandbox
        .env_set_secret(ws, "local", "token", SECRET_VALUE)
        .unwrap();
    assert_eq!(*set.key("entry").key("secret"), true);
    assert_eq!(*set.key("entry").key("name"), "token");
    assert!(!set.to_string().contains(SECRET_VALUE));
    assert_golden("env_set.json", &normalize(set)).unwrap();
    let list = sandbox.run_json(&["env", "list", ws]).unwrap();
    assert_eq!(list.key("entries").as_array().unwrap().len(), 1);
    assert_eq!(*list.key("entries").idx(0).key("secret"), true);
    assert!(list.key("entries").idx(0).get("value").is_none());
    assert_golden("env_list.json", &normalize(list)).unwrap();
    let human = sandbox.facet().args(["env", "list", ws]).output().unwrap();
    assert!(!String::from_utf8_lossy(&human.stdout).contains(SECRET_VALUE));
}

fn assert_hydrated_secrets(hydrated: &Value) {
    assert_eq!(
        *hydrated.key("lattice").key("secrets").key("hydrated"),
        json!(["token"]),
        "hydrated names"
    );
    assert_eq!(
        *hydrated.key("lattice").key("secrets").key("source"),
        "encrypted",
        "secrets source"
    );
    assert!(
        !hydrated.key("lattice").to_string().contains(SECRET_VALUE),
        "lattice document should not carry the secret"
    );
}

fn assert_scrubbed_history_row(row: &Value) {
    assert_eq!(
        *row.key("run").key("varNames"),
        json!([]),
        "hydration is not --var"
    );
    assert!(
        row.key("run")
            .key("url")
            .as_str()
            .is_some_and(|url| url.contains("t=<redacted>")),
        "url scrubbed"
    );
    let headers = row.key("run").key("request").key("headers").as_array();
    let token = headers
        .into_iter()
        .flatten()
        .find(|header| *header.key("name") == "X-Token");
    assert_eq!(
        token.and_then(|header| header.key("value").as_str()),
        Some("<redacted>"),
        "X-Token header scrubbed"
    );
}

#[test]
fn secret_hydration_sends_and_scrubs_values_in_history() {
    let sandbox = Sandbox::new().unwrap();
    let (url, first) = serve_once(ECHO_BODY.to_vec(), "application/json").unwrap();
    let workspace = sandbox.secret_workspace(&url).unwrap();
    let ws = workspace.to_str().unwrap();
    let run = ["request", "run", ws, "items/0", "--environment", "local"];
    sandbox
        .env_set_secret(ws, "local", "token", SECRET_VALUE)
        .unwrap();
    let hydrated = sandbox.run_json(&run).unwrap();
    let sent = String::from_utf8(first.join().unwrap()).unwrap();
    assert_eq!(sent, format!(r#"{{"token":"{SECRET_VALUE}"}}"#));
    assert_hydrated_secrets(&hydrated);
    assert_golden("run_hydrated.json", &normalize(hydrated.clone())).unwrap();
    let run_id = hydrated
        .key("lattice")
        .key("runId")
        .as_str()
        .unwrap()
        .to_owned();
    let row = sandbox.run_json(&["history", ws, "--id", &run_id]).unwrap();
    assert_scrubbed_history_row(&row);
    assert_no_secret_anywhere(&sandbox, ws).unwrap();
}

#[test]
fn secret_human_run_after_server_gone_is_transport_failure() {
    let sandbox = Sandbox::new().unwrap();
    let workspace = sandbox.secret_workspace("http://127.0.0.1:9").unwrap();
    let ws = workspace.to_str().unwrap();
    sandbox
        .env_set_secret(ws, "local", "token", SECRET_VALUE)
        .unwrap();
    let human = sandbox
        .facet()
        .args(["request", "run", ws, "items/0", "--environment", "local"])
        .output()
        .unwrap();
    assert_eq!(
        human.status.code(),
        Some(6),
        "server gone: transport failure"
    );
}

#[test]
fn replay_hydrates_stored_secret_and_scrubs_history() {
    let sandbox = Sandbox::new().unwrap();
    let (url, first) = serve_once(ECHO_BODY.to_vec(), "application/json").unwrap();
    let workspace = sandbox.secret_workspace(&url).unwrap();
    let ws = workspace.to_str().unwrap();
    let run = ["request", "run", ws, "items/0", "--environment", "local"];
    sandbox
        .env_set_secret(ws, "local", "token", SECRET_VALUE)
        .unwrap();
    let hydrated = sandbox.run_json(&run).unwrap();
    let sent = String::from_utf8(first.join().unwrap()).unwrap();
    assert_eq!(sent, format!(r#"{{"token":"{SECRET_VALUE}"}}"#));
    assert_eq!(
        *hydrated.key("lattice").key("secrets").key("hydrated"),
        json!(["token"])
    );
    let run_id = hydrated
        .key("lattice")
        .key("runId")
        .as_str()
        .unwrap()
        .to_owned();
    let again = serve_again(&url, ECHO_BODY.to_vec()).unwrap();
    let replayed = sandbox.run_json(&["replay", &run_id, ws]).unwrap();
    assert_eq!(
        String::from_utf8(again.join().unwrap()).unwrap(),
        format!(r#"{{"token":"{SECRET_VALUE}"}}"#)
    );
    assert_eq!(
        *replayed.key("lattice").key("secrets").key("hydrated"),
        json!(["token"])
    );
    assert_eq!(*replayed.key("lattice").key("replayedFrom"), run_id);
    assert_no_secret_anywhere(&sandbox, ws).unwrap();
}

fn assert_overridden_run(overridden: &Value) {
    assert_eq!(
        *overridden.key("lattice").key("secrets").key("hydrated"),
        json!([]),
        "--var is not hydration"
    );
    assert!(
        overridden
            .key("lattice")
            .key("secrets")
            .key("source")
            .is_null(),
        "no secret source"
    );
}

fn assert_var_scrubbed_row(row: &Value) {
    assert!(
        row.key("run")
            .key("url")
            .as_str()
            .is_some_and(|url| url.contains("t=<redacted>")),
        "--var secret scrubbed"
    );
    assert_eq!(
        *row.key("run").key("varNames"),
        json!(["token"]),
        "var names"
    );
}

#[test]
fn var_overrides_win_over_stored_secret_and_are_scrubbed() {
    let sandbox = Sandbox::new().unwrap();
    let (url, second) = serve_once(ECHO_BODY.to_vec(), "application/json").unwrap();
    let workspace = sandbox.secret_workspace(&url).unwrap();
    let ws = workspace.to_str().unwrap();
    let overridden = sandbox
        .run_json(&[
            "request",
            "run",
            ws,
            "items/0",
            "--environment",
            "local",
            "--var",
            "token=from-var",
        ])
        .unwrap();
    assert_eq!(second.join().unwrap(), br#"{"token":"from-var"}"#);
    assert_overridden_run(&overridden);
    let overridden_id = overridden.key("lattice").key("runId").as_str().unwrap();
    let row = sandbox
        .run_json(&["history", ws, "--id", overridden_id])
        .unwrap();
    assert_var_scrubbed_row(&row);
}

#[test]
fn var_override_values_never_persist_in_sql() {
    let sandbox = Sandbox::new().unwrap();
    let (url, second) = serve_once(ECHO_BODY.to_vec(), "application/json").unwrap();
    let workspace = sandbox.secret_workspace(&url).unwrap();
    let ws = workspace.to_str().unwrap();
    sandbox
        .run_json(&[
            "request",
            "run",
            ws,
            "items/0",
            "--environment",
            "local",
            "--var",
            "token=from-var",
        ])
        .unwrap();
    assert_eq!(second.join().unwrap(), br#"{"token":"from-var"}"#);
    let dump = sandbox
        .run_json(&[
            "history",
            ws,
            "--sql",
            "SELECT url, req_headers, error FROM runs",
        ])
        .unwrap();
    assert!(!dump.to_string().contains("from-var"), "{dump}");
}

#[test]
fn secret_backend_unavailable_when_key_empty() {
    let sandbox = Sandbox::new().unwrap();
    let workspace = sandbox.secret_workspace("http://127.0.0.1:9").unwrap();
    let ws = workspace.to_str().unwrap();
    sandbox
        .env_set_secret(ws, "local", "token", SECRET_VALUE)
        .unwrap();
    let output = sandbox
        .facet()
        .env("FACET_SECRET_KEY", "")
        .args([
            "request",
            "run",
            ws,
            "items/0",
            "--environment",
            "local",
            "--json",
        ])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(5));
    let error: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        *error.key("error").key("category"),
        "secret_backend_unavailable"
    );
    assert_eq!(*error.key("error").key("details").key("variable"), "token");
    assert_golden(
        "error_secret_backend_unavailable.json",
        &normalize_error(error),
    )
    .unwrap();
}

#[test]
fn secret_env_set_reports_backend_unavailable() {
    let sandbox = Sandbox::new().unwrap();
    let workspace = sandbox.secret_workspace("http://127.0.0.1:9").unwrap();
    let ws = workspace.to_str().unwrap();
    sandbox
        .env_set_secret(ws, "local", "token", SECRET_VALUE)
        .unwrap();
    let output = sandbox
        .facet()
        .env("FACET_SECRET_KEY", "")
        .args([
            "env",
            "set",
            ws,
            "--environment",
            "local",
            "--name",
            "other",
        ])
        .args(["--value", "x", "--secret", "--json"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(5));
    assert_eq!(
        sandbox
            .run_json(&["env", "list", ws])
            .unwrap()
            .key("entries")
            .as_array()
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn secret_backend_unavailable_when_key_wrong() {
    let sandbox = Sandbox::new().unwrap();
    let workspace = sandbox.secret_workspace("http://127.0.0.1:9").unwrap();
    let ws = workspace.to_str().unwrap();
    sandbox
        .env_set_secret(ws, "local", "token", SECRET_VALUE)
        .unwrap();
    let output = sandbox
        .facet()
        .env("FACET_SECRET_KEY", "another-key")
        .args([
            "request",
            "run",
            ws,
            "items/0",
            "--environment",
            "local",
            "--json",
        ])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(5));
}

#[test]
fn deleting_stored_secret_makes_it_unavailable_again() {
    let sandbox = Sandbox::new().unwrap();
    let workspace = sandbox.secret_workspace("http://127.0.0.1:9").unwrap();
    let ws = workspace.to_str().unwrap();
    sandbox
        .env_set_secret(ws, "local", "token", SECRET_VALUE)
        .unwrap();
    let deleted = sandbox
        .run_json(&[
            "env",
            "delete",
            ws,
            "--environment",
            "local",
            "--name",
            "token",
        ])
        .unwrap();
    assert_eq!(*deleted.key("deleted"), true);
    let (code, error) = sandbox
        .run_error_json(&["request", "run", ws, "items/0", "--environment", "local"])
        .unwrap();
    assert_eq!(code, 5);
    assert_eq!(
        *error.key("error").key("category"),
        "secret_variable_unavailable"
    );
    let (code, _) = sandbox
        .run_error_json(&["env", "set", ws, "--name", "x", "--value", "y"])
        .unwrap();
    assert_eq!(code, 2);
}

#[test]
fn plain_lattice_values_hydrate_silently_and_yaml_only_runs_are_unchanged() {
    let sandbox = Sandbox::new().unwrap();
    let (url, server) = serve_once(ECHO_BODY.to_vec(), "application/json").unwrap();
    let workspace = sandbox.workspace(&url).unwrap();
    let ws = workspace.to_str().unwrap();
    let plain = sandbox
        .run_json(&["request", "run", ws, "items/0", "--environment", "local"])
        .unwrap();
    server.join().unwrap();
    assert_eq!(
        *plain.key("lattice").key("secrets"),
        json!({ "hydrated": [], "source": null })
    );
    // No environment selected: upstream sends the literal template (and
    // fails to build the URL); there is no hydration and no `secrets` field.
    let (code, bare) = sandbox
        .run_error_json(&["request", "run", ws, "items/0"])
        .unwrap();
    assert_eq!(code, 5);
    assert_eq!(*bare.key("error").key("category"), "request_configuration");
    assert!(
        bare.key("error")
            .key("details")
            .key("lattice")
            .get("secrets")
            .is_none()
    );
}

fn assert_plain_hydration(value: &Value, moved_url: &str) {
    assert_eq!(
        *value.key("lattice").key("secrets").key("hydrated"),
        json!(["serverUrl"]),
        "hydrated names"
    );
    assert_eq!(
        *value.key("lattice").key("secrets").key("source"),
        "plain",
        "secrets source"
    );
    assert!(
        value
            .key("request")
            .key("url")
            .as_str()
            .is_some_and(|url| url.starts_with(moved_url)),
        "request url should use the Lattice value"
    );
}

#[test]
fn plain_lattice_values_override_yaml_without_secret_backend() {
    let sandbox = Sandbox::new().unwrap();
    let workspace = sandbox.workspace("http://127.0.0.1:9").unwrap();
    let ws = workspace.to_str().unwrap();
    let (moved_url, moved) = serve_once(ECHO_BODY.to_vec(), "application/json").unwrap();
    env_set_value(&sandbox, ws, "serverUrl", &moved_url).unwrap();
    let output = sandbox
        .facet()
        .env("FACET_SECRET_KEY", "")
        .args([
            "request",
            "run",
            ws,
            "items/0",
            "--environment",
            "local",
            "--json",
        ])
        .output()
        .unwrap();
    moved.join().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let value: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_plain_hydration(&value, &moved_url);
}

#[test]
fn unreferenced_lattice_values_are_ignored() {
    let sandbox = Sandbox::new().unwrap();
    let (url3, third) = serve_once(ECHO_BODY.to_vec(), "application/json").unwrap();
    let workspace = sandbox.workspace(&url3).unwrap();
    let ws = workspace.to_str().unwrap();
    sandbox
        .run_json(&[
            "env",
            "set",
            ws,
            "--environment",
            "local",
            "--name",
            "unused",
            "--value",
            "z",
        ])
        .unwrap();
    let value = sandbox
        .run_json(&["request", "run", ws, "items/0", "--environment", "local"])
        .unwrap();
    third.join().unwrap();
    assert_eq!(
        *value.key("lattice").key("secrets").key("hydrated"),
        json!([])
    );
    let list = sandbox
        .run_json(&["env", "list", ws, "--environment", "local"])
        .unwrap();
    assert_eq!(*list.key("entries").idx(0).key("name"), "unused");
    let none = sandbox
        .run_json(&["env", "list", ws, "--environment", "prod"])
        .unwrap();
    assert_eq!(*none.key("entries"), json!([]));
}

#[test]
fn doctor_reports_stores_secrets_backend_and_env_presence() {
    let sandbox = Sandbox::new().unwrap();
    // Recording a run lays down `.facet`, so the workspace store is found.
    record_one_run(&sandbox, &[]).unwrap();
    let doctor = sandbox.run_json(&["doctor"]).unwrap();
    let doctor = doctor.key("doctor");
    assert_eq!(*doctor.key("machine").key("opened"), true);
    assert!(
        doctor
            .key("machine")
            .key("schemaVersion")
            .as_i64()
            .is_some()
    );
    assert_eq!(*doctor.key("workspace").key("found"), true);
    assert!(doctor.key("workspace").key("id").as_str().is_some());
    assert_eq!(*doctor.key("workspace").key("schemaVersion"), 3);
    // Sandbox sets FACET_SECRET_KEY (encrypted backend); no other FACET_*.
    assert_eq!(*doctor.key("secrets").key("backend"), "encrypted");
    assert_eq!(*doctor.key("secrets").key("usable"), Value::Null);
    assert_eq!(*doctor.key("secrets").key("probe"), false);
    let document = json!({"doctor": doctor, "schemaVersion": 1});
    assert_golden("doctor.json", &normalize(document)).unwrap();
}

#[test]
fn doctor_reports_env_presence_and_human_healthy_output() {
    let sandbox = Sandbox::new().unwrap();
    record_one_run(&sandbox, &[]).unwrap();
    let doctor = sandbox.run_json(&["doctor"]).unwrap();
    let env = doctor.key("doctor").key("env");
    assert_eq!(*env.key("FACET_ACTOR"), false);
    assert_eq!(*env.key("FACET_SESSION"), false);
    assert_eq!(*env.key("FACET_DATA_DIR"), true);
    assert_eq!(*env.key("FACET_CONFIG_DIR"), true);
    assert_eq!(*env.key("FACET_NO_RECORD"), false);
    assert_eq!(*env.key("FACET_SECRET_KEY"), true);
    let human = sandbox.facet().args(["doctor"]).output().unwrap();
    assert_eq!(human.status.code(), Some(0));
    let human_text = String::from_utf8_lossy(&human.stdout);
    assert!(human_text.contains("healthy"), "{}", human_text);
    assert!(!human_text.contains("test-master-key"));
}

#[test]
fn doctor_probe_round_trips_a_secret_and_marks_the_backend_usable() {
    let sandbox = Sandbox::new().unwrap();
    record_one_run(&sandbox, &[]).unwrap();

    let doctor = sandbox.run_json(&["doctor", "--probe"]).unwrap();
    assert_eq!(
        *doctor.key("doctor").key("secrets").key("backend"),
        "encrypted"
    );
    assert_eq!(*doctor.key("doctor").key("secrets").key("usable"), true);
    assert_eq!(*doctor.key("doctor").key("secrets").key("probe"), true);
    // The probe must not leave the probe value anywhere in the output.
    assert!(
        !doctor
            .to_string()
            .contains("facet-doctor-probe-not-a-real-secret")
    );
    assert_golden("doctor_probe.json", &normalize(doctor)).unwrap();
}

#[test]
fn history_sql_attach_is_refused() {
    let sandbox = Sandbox::new().unwrap();
    record_one_run(&sandbox, &[]).unwrap();
    let root = sandbox.root().to_str().unwrap();
    sandbox
        .env_set_secret(root, "local", "token", "probe-secret-value")
        .unwrap();
    let machine_db = sandbox.root().join("machine").join("lattice.db");
    assert!(
        machine_db.is_file(),
        "machine store exists at {}",
        machine_db.display()
    );
    let attach = format!("ATTACH 'file:{}' AS machine", machine_db.to_string_lossy());
    let (attach_code, attach_error) = sandbox
        .run_error_json(&["history", root, "--sql", &attach])
        .unwrap();
    assert_eq!(attach_code, 2);
    let category = attach_error.key("error").key("category").as_str().unwrap();
    assert!(
        category == "invalid_sql" || category == "sql_read_only",
        "ATTACH of the machine store must be refused, got {category}"
    );
}

#[test]
fn history_sql_cannot_reach_the_machine_store_or_any_secret_ref() {
    let sandbox = Sandbox::new().unwrap();
    record_one_run(&sandbox, &[]).unwrap();
    let root = sandbox.root().to_str().unwrap();
    // Put a real secret in the machine store so `environments.secret_ref` exists.
    sandbox
        .env_set_secret(root, "local", "token", "probe-secret-value")
        .unwrap();
    let (env_code, env_error) = sandbox
        .run_error_json(&[
            "history",
            root,
            "--sql",
            "SELECT count(*) FROM environments",
        ])
        .unwrap();
    assert_eq!(env_code, 2);
    assert_eq!(*env_error.key("error").key("category"), "invalid_sql");
    let (col_code, col_error) = sandbox
        .run_error_json(&["history", root, "--sql", "SELECT secret_ref FROM runs"])
        .unwrap();
    assert_eq!(col_code, 2);
    assert_eq!(*col_error.key("error").key("category"), "invalid_sql");
    let dump = sandbox
        .run_json(&["history", root, "--sql", "SELECT * FROM runs"])
        .unwrap();
    assert!(
        !dump
            .key("columns")
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c.as_str() == Some("secret_ref")),
        "secret_ref must not be a column in the workspace store"
    );
    assert!(!dump.to_string().contains("probe-secret-value"));
    assert!(!dump.to_string().contains("enc:v1:"));
    assert!(!dump.to_string().contains("kr:"));
}

#[test]
fn expect_hits_pass_without_error() {
    let sandbox = Sandbox::new().unwrap();
    let hit = record_one_run(&sandbox, &["--expect", "2xx"]).unwrap();
    assert_eq!(*hit.key("response").key("status"), 200);
    assert!(hit.get("error").is_none());
    let hit = record_one_run(&sandbox, &["--expect", "201, 200"]).unwrap();
    assert!(hit.get("error").is_none());
}

#[test]
fn expect_is_exit_1_on_a_miss_with_the_full_document() {
    let sandbox = Sandbox::new().unwrap();
    // Miss: full success document plus `error`, exit 1, recorded and tagged.
    let (url, server) = serve_once(ECHO_BODY.to_vec(), "application/json").unwrap();
    let workspace = sandbox.workspace(&url).unwrap();
    let ws = workspace.to_str().unwrap();
    let output = sandbox
        .facet()
        .args(["request", "run", ws, "items/0", "--environment", "local"])
        .args(["--expect", "201,204", "--tag", "smoke", "--json"])
        .output()
        .unwrap();
    server.join().unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stderr.is_empty(), "json mode keeps stderr clean");
    let miss: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(*miss.key("response").key("status"), 200);
    assert_eq!(
        *miss.key("response").key("body").key("content"),
        r#"{"users":[]}"#
    );
    assert_eq!(*miss.key("lattice").key("recorded"), true);
    assert_eq!(*miss.key("error").key("category"), "expect_failed");
    assert_eq!(*miss.key("error").key("exitCode"), 1);
    assert_eq!(
        *miss.key("error").key("details").key("expected"),
        json!([201, 204])
    );
    assert_eq!(*miss.key("error").key("details").key("actual"), 200);
    assert_golden("run_expect_failed.json", &normalize(miss.clone())).unwrap();
    let run_id = miss.key("lattice").key("runId").as_str().unwrap();
    let failed = sandbox
        .run_json(&["history", ws, "--tag", "expect:fail"])
        .unwrap();
    assert_eq!(failed.key("runs").as_array().unwrap().len(), 1);
    assert_eq!(*failed.key("runs").idx(0).key("id"), run_id);
    assert_eq!(
        *failed.key("runs").idx(0).key("tags"),
        json!(["smoke", "expect:fail"])
    );
}

#[test]
fn expect_human_and_quiet_miss_outputs() {
    let sandbox = Sandbox::new().unwrap();
    let (url, server) = serve_once(ECHO_BODY.to_vec(), "application/json").unwrap();
    let workspace = sandbox.workspace(&url).unwrap();
    let ws = workspace.to_str().unwrap();
    let human = sandbox
        .facet()
        .args([
            "request",
            "run",
            ws,
            "items/0",
            "--environment",
            "local",
            "--expect",
            "3xx",
        ])
        .output()
        .unwrap();
    server.join().unwrap();
    assert_eq!(human.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&human.stdout).contains("200 OK"));
    assert!(String::from_utf8_lossy(&human.stderr).starts_with("error[expect_failed]:"));
    let (url, server) = serve_once(ECHO_BODY.to_vec(), "application/json").unwrap();
    let workspace = sandbox.workspace(&url).unwrap();
    let ws = workspace.to_str().unwrap();
    let quiet = sandbox
        .facet()
        .args(["request", "run", ws, "items/0", "--environment", "local"])
        .args(["--expect", "500", "--quiet"])
        .output()
        .unwrap();
    server.join().unwrap();
    assert_eq!(quiet.status.code(), Some(1));
    assert!(quiet.stdout.is_empty());
    assert!(quiet.stderr.is_empty());
}

#[test]
fn expect_transport_failure_and_bad_specs_keep_exit_codes() {
    let sandbox = Sandbox::new().unwrap();
    let dead = sandbox.workspace("http://127.0.0.1:9").unwrap();
    let (code, error) = sandbox
        .run_error_json(&[
            "request",
            "run",
            dead.to_str().unwrap(),
            "items/0",
            "--environment",
            "local",
            "--expect",
            "2xx",
        ])
        .unwrap();
    assert_eq!(code, 6);
    assert_eq!(*error.key("error").key("category"), "network_execution");
    assert!(error.get("response").is_none());
    for bad in ["20x", "6xx", "ok", "200,"] {
        let (code, error) = sandbox
            .run_error_json(&[
                "request",
                "run",
                dead.to_str().unwrap(),
                "items/0",
                "--expect",
                bad,
            ])
            .unwrap();
        assert_eq!(code, 2, "{bad}");
        assert_eq!(*error.key("error").key("category"), "invalid_arguments");
    }
}

#[test]
fn replay_expect_miss_keeps_lineage_and_tags_once() {
    let sandbox = Sandbox::new().unwrap();
    let (url, server) = serve_once(ECHO_BODY.to_vec(), "application/json").unwrap();
    let workspace = sandbox.workspace(&url).unwrap();
    let ws = workspace.to_str().unwrap();
    let output = sandbox
        .facet()
        .args(["request", "run", ws, "items/0", "--environment", "local"])
        .args(["--expect", "201,204", "--tag", "smoke", "--json"])
        .output()
        .unwrap();
    server.join().unwrap();
    assert_eq!(output.status.code(), Some(1));
    let miss: Value = serde_json::from_slice(&output.stdout).unwrap();
    let run_id = miss.key("lattice").key("runId").as_str().unwrap();
    let again = serve_again(&url, ECHO_BODY.to_vec()).unwrap();
    let output = sandbox
        .facet()
        .args(["replay", run_id, ws, "--expect", "404", "--json"])
        .output()
        .unwrap();
    again.join().unwrap();
    assert_eq!(output.status.code(), Some(1));
    let replayed: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(*replayed.key("error").key("category"), "expect_failed");
    assert_eq!(*replayed.key("lattice").key("replayedFrom"), run_id);
    let tagged = sandbox
        .run_json(&["history", ws, "--tag", "expect:fail"])
        .unwrap();
    assert_eq!(tagged.key("runs").as_array().unwrap().len(), 2);
    assert_eq!(
        *tagged.key("runs").idx(0).key("tags"),
        json!(["smoke", "expect:fail"])
    );
}

fn assert_dry_request(preview: &Value) {
    assert_eq!(*preview.key("dryRun"), true, "dryRun flag");
    assert_eq!(*preview.key("request").key("method"), "POST", "method");
    assert_eq!(
        *preview.key("request").key("url"),
        "http://127.0.0.1:9/echo",
        "url"
    );
    assert_eq!(
        *preview.key("request").key("query"),
        json!([{ "disabled": false, "name": "mode", "value": "cli" }]),
        "query"
    );
    let headers = preview.key("request").key("headers");
    assert!(headers.is_array(), "headers array present");
    if let Some(headers) = headers.as_array() {
        assert!(
            headers
                .iter()
                .any(|h| *h.key("name") == "X-Probe" && *h.key("value") == "phase-five"),
            "X-Probe header present"
        );
        assert!(
            headers
                .iter()
                .all(|h| { *h.key("name") != "Authorization" || *h.key("value") == "<redacted>" }),
            "{headers:?}"
        );
    }
    assert_eq!(
        *preview.key("request").key("body").key("content"),
        r#"{"source":"cli"}"#,
        "body content"
    );
    assert_eq!(
        *preview.key("request").key("body").key("sizeBytes"),
        16,
        "body size"
    );
}

fn assert_dry_lattice(preview: &Value) {
    assert_eq!(*preview.key("lattice").key("recorded"), false, "recorded");
    assert_eq!(*preview.key("lattice").key("reason"), "dry_run", "reason");
    assert_eq!(
        preview
            .key("lattice")
            .key("requestHash")
            .as_str()
            .map(str::len),
        Some(64),
        "request hash length"
    );
    assert_eq!(
        *preview.key("lattice").key("secrets"),
        json!({ "hydrated": [], "source": null }),
        "secrets"
    );
    assert!(preview.get("response").is_none(), "no response sent");
}

#[test]
fn dry_run_previews_without_sending_or_recording() {
    let sandbox = Sandbox::new().unwrap();
    // A dead port proves nothing is sent.
    let workspace = sandbox.workspace("http://127.0.0.1:9").unwrap();
    let ws = workspace.to_str().unwrap();
    let preview = sandbox
        .run_json(&[
            "request",
            "run",
            ws,
            "items/0",
            "--environment",
            "local",
            "--dry-run",
        ])
        .unwrap();
    assert_dry_request(&preview);
    assert_dry_lattice(&preview);
    assert_golden("run_dry_run.json", &normalize(preview)).unwrap();
    assert!(!sandbox.root().join(".facet").exists(), "nothing recorded");
}

#[test]
fn dry_run_hash_matches_a_real_run() {
    let sandbox = Sandbox::new().unwrap();
    let (url, server) = serve_once(ECHO_BODY.to_vec(), "application/json").unwrap();
    let workspace = sandbox.workspace(&url).unwrap();
    let ws = workspace.to_str().unwrap();
    let again = sandbox
        .run_json(&[
            "request",
            "run",
            ws,
            "items/0",
            "--environment",
            "local",
            "--dry-run",
        ])
        .unwrap();
    let real = sandbox
        .run_json(&["request", "run", ws, "items/0", "--environment", "local"])
        .unwrap();
    server.join().unwrap();
    assert_eq!(
        *again.key("lattice").key("requestHash"),
        *real.key("lattice").key("requestHash")
    );
    assert_eq!(run_count(&sandbox, &["history", ws]).unwrap(), 1);
}

#[test]
fn dry_run_redacts_hydrated_secrets() {
    let sandbox = Sandbox::new().unwrap();
    let secret_ws = sandbox.secret_workspace("http://127.0.0.1:9").unwrap();
    let sws = secret_ws.to_str().unwrap();
    sandbox
        .env_set_secret(sws, "local", "token", SECRET_VALUE)
        .unwrap();
    let hydrated = sandbox
        .run_json(&[
            "request",
            "run",
            sws,
            "items/0",
            "--environment",
            "local",
            "--dry-run",
        ])
        .unwrap();
    assert_eq!(
        *hydrated.key("lattice").key("secrets").key("hydrated"),
        json!(["token"])
    );
    assert!(!hydrated.to_string().contains(SECRET_VALUE), "{hydrated}");
    assert!(
        hydrated
            .key("request")
            .key("url")
            .as_str()
            .unwrap()
            .contains("t=<redacted>")
    );
    assert_eq!(
        *hydrated.key("request").key("body").key("content"),
        r#"{"token":"<redacted>"}"#
    );
}

#[test]
fn dry_run_human_output_and_excluded_flags() {
    let sandbox = Sandbox::new().unwrap();
    let workspace = sandbox.workspace("http://127.0.0.1:9").unwrap();
    let ws = workspace.to_str().unwrap();
    let human = sandbox
        .facet()
        .args([
            "request",
            "run",
            ws,
            "items/0",
            "--environment",
            "local",
            "--dry-run",
        ])
        .output()
        .unwrap();
    assert!(human.status.success());
    let text = String::from_utf8_lossy(&human.stdout);
    assert!(text.starts_with("POST http://"), "{text}");
    assert!(text.contains("Lattice: not recorded (dry_run)"), "{text}");
    for extra in [["--expect", "2xx"], ["--output", "x"]] {
        let mut arguments = vec!["request", "run", ws, "items/0", "--dry-run"];
        arguments.extend_from_slice(&extra);
        let (code, _) = sandbox.run_error_json(&arguments).unwrap();
        assert_eq!(code, 2);
    }
}

#[test]
fn git_head_auto_tag_is_recorded_clean_and_dirty() {
    let sandbox = Sandbox::new().unwrap();
    let (url, server) = serve_once(ECHO_BODY.to_vec(), "application/json").unwrap();
    let workspace = sandbox.workspace(&url).unwrap();
    let ws = workspace.to_str().unwrap();
    let sha = sandbox.git_init().unwrap();
    assert_eq!(sha.len(), 40);
    let clean_tag = format!("git:{sha}");
    let clean = sandbox
        .run_json(&[
            "request",
            "run",
            ws,
            "items/0",
            "--environment",
            "local",
            "--tag",
            "smoke",
        ])
        .unwrap();
    server.join().unwrap();
    let clean_id = clean.key("lattice").key("runId").as_str().unwrap();
    let row = sandbox
        .run_json(&["history", ws, "--id", clean_id])
        .unwrap();
    assert_eq!(*row.key("run").key("tags"), json!(["smoke", clean_tag]));
}

#[test]
fn git_head_auto_tag_marks_dirty_tree() {
    let sandbox = Sandbox::new().unwrap();
    let (url, server) = serve_once(ECHO_BODY.to_vec(), "application/json").unwrap();
    let workspace = sandbox.workspace(&url).unwrap();
    let ws = workspace.to_str().unwrap();
    let sha = sandbox.git_init().unwrap();
    mark_workspace_dirty(&workspace).unwrap();
    let dirty = sandbox
        .run_json(&["request", "run", ws, "items/0", "--environment", "local"])
        .unwrap();
    server.join().unwrap();
    let dirty_id = dirty.key("lattice").key("runId").as_str().unwrap();
    let row = sandbox
        .run_json(&["history", ws, "--id", dirty_id])
        .unwrap();
    assert_eq!(
        *row.key("run").key("tags"),
        json!([format!("git:{sha}-dirty")])
    );
}

#[test]
fn history_tag_queries_match_git_auto_tags() {
    let sandbox = Sandbox::new().unwrap();
    let (url, server) = serve_once(ECHO_BODY.to_vec(), "application/json").unwrap();
    let workspace = sandbox.workspace(&url).unwrap();
    let ws = workspace.to_str().unwrap();
    let sha = sandbox.git_init().unwrap();
    let clean_tag = format!("git:{sha}");
    sandbox
        .run_json(&["request", "run", ws, "items/0", "--environment", "local"])
        .unwrap();
    server.join().unwrap();
    mark_workspace_dirty(&workspace).unwrap();
    let again = serve_again(&url, ECHO_BODY.to_vec()).unwrap();
    sandbox
        .run_json(&["request", "run", ws, "items/0", "--environment", "local"])
        .unwrap();
    again.join().unwrap();
    assert_eq!(
        run_count(&sandbox, &["history", ws, "--tag", &clean_tag]).unwrap(),
        1
    );
    assert_eq!(
        run_count(
            &sandbox,
            &["history", ws, "--tag", &format!("git:{sha}-dirty")]
        )
        .unwrap(),
        1
    );
}

#[test]
fn replay_recomputes_auto_tags_on_dirty_tree() {
    let sandbox = Sandbox::new().unwrap();
    let (url, server) = serve_once(ECHO_BODY.to_vec(), "application/json").unwrap();
    let workspace = sandbox.workspace(&url).unwrap();
    let ws = workspace.to_str().unwrap();
    let sha = sandbox.git_init().unwrap();
    let clean = sandbox
        .run_json(&[
            "request",
            "run",
            ws,
            "items/0",
            "--environment",
            "local",
            "--tag",
            "smoke",
        ])
        .unwrap();
    server.join().unwrap();
    let clean_id = clean
        .key("lattice")
        .key("runId")
        .as_str()
        .unwrap()
        .to_owned();
    mark_workspace_dirty(&workspace).unwrap();
    let again = serve_again(&url, ECHO_BODY.to_vec()).unwrap();
    let replayed = sandbox
        .run_json(&["replay", &clean_id, ws, "--tag", "retry"])
        .unwrap();
    again.join().unwrap();
    let replay_id = replayed.key("lattice").key("runId").as_str().unwrap();
    let row = sandbox
        .run_json(&["history", ws, "--id", replay_id])
        .unwrap();
    assert_eq!(
        *row.key("run").key("tags"),
        json!(["smoke", "retry", format!("git:{sha}-dirty")])
    );
}

#[test]
fn expect_fail_source_does_not_taint_a_passing_replay() {
    let sandbox = Sandbox::new().unwrap();
    let (url, server) = serve_once(ECHO_BODY.to_vec(), "application/json").unwrap();
    let workspace = sandbox.workspace(&url).unwrap();
    let ws = workspace.to_str().unwrap();
    let sha = sandbox.git_init().unwrap();
    mark_workspace_dirty(&workspace).unwrap();
    let output = sandbox
        .facet()
        .args(["request", "run", ws, "items/0", "--environment", "local"])
        .args(["--expect", "500", "--json"])
        .output()
        .unwrap();
    server.join().unwrap();
    assert_eq!(output.status.code(), Some(1));
    let failed: Value = serde_json::from_slice(&output.stdout).unwrap();
    let failed_id = failed.key("lattice").key("runId").as_str().unwrap();
    let again = serve_again(&url, ECHO_BODY.to_vec()).unwrap();
    let passing = sandbox
        .run_json(&["replay", failed_id, ws, "--expect", "200"])
        .unwrap();
    again.join().unwrap();
    let row = sandbox
        .run_json(&[
            "history",
            ws,
            "--id",
            passing.key("lattice").key("runId").as_str().unwrap(),
        ])
        .unwrap();
    assert_eq!(
        *row.key("run").key("tags"),
        json!([format!("git:{sha}-dirty")])
    );
}

#[test]
fn outside_a_git_repository_record_adds_no_auto_tags() {
    let plain = Sandbox::new().unwrap();
    let value = record_one_run(&plain, &[]).unwrap();
    let row = plain
        .run_json(&[
            "history",
            plain.root().to_str().unwrap(),
            "--id",
            value.key("lattice").key("runId").as_str().unwrap(),
        ])
        .unwrap();
    assert_eq!(*row.key("run").key("tags"), json!([]));
}

#[test]
fn last_prints_the_newest_matching_run_or_exit_4() {
    let sandbox = Sandbox::new().unwrap();
    let root = sandbox.root().to_str().unwrap().to_owned();
    let (code, error) = sandbox.run_error_json(&["last", &root]).unwrap();
    assert_eq!(code, 4, "no store: nothing to substitute");
    assert_eq!(*error.key("error").key("category"), "run_not_found");
    let first = record_one_run(&sandbox, &["--tag", "a"]).unwrap();
    let second = record_one_run(&sandbox, &["--tag", "b"]).unwrap();
    let second_id = second.key("lattice").key("runId").as_str().unwrap();
    let first_id = first.key("lattice").key("runId").as_str().unwrap();
    let output = sandbox.facet().args(["last", &root]).output().unwrap();
    assert!(output.status.success());
    assert_eq!(
        String::from_utf8_lossy(&output.stdout).trim(),
        second_id,
        "bare ULID"
    );
    let last = sandbox.run_json(&["last", &root]).unwrap();
    assert_eq!(*last.key("run").key("id"), second_id);
    assert!(last.get("runs").is_none(), "history --id shape");
    assert_golden("last.json", &normalize(last)).unwrap();
    let by_tag = sandbox.run_json(&["last", &root, "--tag", "a"]).unwrap();
    assert_eq!(*by_tag.key("run").key("id"), first_id);
    let by_status = sandbox
        .run_json(&["last", &root, "--status", "200", "--request", "items/0"])
        .unwrap();
    assert_eq!(*by_status.key("run").key("id"), second_id);
    let with_bodies = sandbox.run_json(&["last", &root, "--bodies"]).unwrap();
    assert_eq!(
        *with_bodies
            .key("run")
            .key("response")
            .key("body")
            .key("content"),
        r#"{"users":[]}"#
    );
}

#[test]
fn last_errors_for_no_matching_run_and_bad_filters() {
    let sandbox = Sandbox::new().unwrap();
    record_one_run(&sandbox, &[]).unwrap();
    let root = sandbox.root().to_str().unwrap().to_owned();
    let (code, error) = sandbox
        .run_error_json(&["last", &root, "--status", "500"])
        .unwrap();
    assert_eq!(code, 4);
    assert_eq!(*error.key("error").key("category"), "run_not_found");
    assert_golden("error_last_none.json", &normalize_error(error)).unwrap();
    let (code, _) = sandbox
        .run_error_json(&["last", &root, "--session", "current"])
        .unwrap();
    assert_eq!(code, 5);
    let (code, _) = sandbox
        .run_error_json(&["last", &root, "--limit", "2"])
        .unwrap();
    assert_eq!(code, 2, "last has no --limit");
}

#[test]
fn pins_name_runs_in_the_machine_store() {
    let sandbox = Sandbox::new().unwrap();
    let root = sandbox.root().to_str().unwrap().to_owned();
    let run = record_one_run(&sandbox, &[]).unwrap();
    let run_id = run.key("lattice").key("runId").as_str().unwrap().to_owned();
    let pinned = sandbox
        .run_json(&["pin", &run_id, "--as", "auth-ok", &root])
        .unwrap();
    assert_eq!(*pinned.key("pin").key("name"), "auth-ok");
    assert_eq!(*pinned.key("pin").key("runId"), run_id);
    assert_eq!(
        *pinned.key("pin").key("workspaceId"),
        *run.key("lattice").key("workspaceId")
    );
    assert_eq!(*pinned.key("pin").key("dangling"), false);
    // `pin get` prints the bare id so replay can substitute it.
    let output = sandbox
        .facet()
        .args(["pin", "get", "auth-ok", &root])
        .output()
        .unwrap();
    assert!(output.status.success());
    assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), run_id);
    let got = sandbox.run_json(&["pin", "get", "auth-ok", &root]).unwrap();
    assert_eq!(*got.key("pin").key("dangling"), false);
    assert_golden("pin_get.json", &normalize(got)).unwrap();
    let listed = sandbox.run_json(&["pin", "list", &root]).unwrap();
    assert_eq!(listed.key("pins").as_array().unwrap().len(), 1);
    assert_golden("pin_list.json", &normalize(listed)).unwrap();
}

#[test]
fn pin_without_workspace_marks_dangling_unknown() {
    let sandbox = Sandbox::new().unwrap();
    let root = sandbox.root().to_str().unwrap().to_owned();
    let run = record_one_run(&sandbox, &[]).unwrap();
    let run_id = run.key("lattice").key("runId").as_str().unwrap().to_owned();
    sandbox
        .run_json(&["pin", &run_id, "--as", "auth-ok", &root])
        .unwrap();
    let elsewhere = Sandbox::new().unwrap();
    let output = elsewhere
        .facet()
        .env("FACET_DATA_DIR", sandbox.root().join("machine"))
        .args([
            "pin",
            "get",
            "auth-ok",
            elsewhere.root().to_str().unwrap(),
            "--json",
        ])
        .output()
        .unwrap();
    let unknown: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert!(unknown.key("pin").key("dangling").is_null());
}

#[test]
fn pin_refuses_bad_names_unknown_runs_and_missing_pins() {
    let sandbox = Sandbox::new().unwrap();
    let root = sandbox.root().to_str().unwrap().to_owned();
    let run = record_one_run(&sandbox, &[]).unwrap();
    let first_id = run.key("lattice").key("runId").as_str().unwrap().to_owned();
    sandbox
        .run_json(&["pin", &first_id, "--as", "auth-ok", &root])
        .unwrap();
    let again = record_one_run(&sandbox, &[]).unwrap();
    let again_id = again.key("lattice").key("runId").as_str().unwrap();
    let repinned = sandbox
        .run_json(&["pin", again_id, "--as", "auth-ok", &root])
        .unwrap();
    assert_eq!(*repinned.key("pin").key("runId"), again_id);
    let (code, _) = sandbox
        .run_error_json(&["pin", again_id, "--as", "bad name", &root])
        .unwrap();
    assert_eq!(code, 2);
    let (code, error) = sandbox
        .run_error_json(&["pin", UNKNOWN_ULID, "--as", "x", &root])
        .unwrap();
    assert_eq!(code, 4);
    assert_eq!(*error.key("error").key("category"), "run_not_found");
    let (code, _) = sandbox
        .run_error_json(&["pin", "not-a-ulid", "--as", "x", &root])
        .unwrap();
    assert_eq!(code, 2);
    let (code, error) = sandbox
        .run_error_json(&["pin", "get", "nope", &root])
        .unwrap();
    assert_eq!(code, 4);
    assert_eq!(*error.key("error").key("category"), "pin_not_found");
    assert_golden("error_pin_not_found.json", &normalize_error(error)).unwrap();
}

#[test]
fn pin_dangles_after_gc_and_delete_is_idempotent() {
    let sandbox = Sandbox::new().unwrap();
    let root = sandbox.root().to_str().unwrap().to_owned();
    let run = record_one_run(&sandbox, &[]).unwrap();
    let run_id = run.key("lattice").key("runId").as_str().unwrap().to_owned();
    sandbox
        .run_json(&["pin", &run_id, "--as", "auth-ok", &root])
        .unwrap();
    sandbox
        .backdate_run(&run_id, lattice::now_ms() - 3 * 86_400_000)
        .unwrap();
    sandbox
        .run_json(&["gc", &root, "--history-retention", "1d", "--yes"])
        .unwrap();
    let dangling = sandbox.run_json(&["pin", "get", "auth-ok", &root]).unwrap();
    assert_eq!(*dangling.key("pin").key("dangling"), true);
    let deleted = sandbox.run_json(&["pin", "delete", "auth-ok"]).unwrap();
    assert_eq!(*deleted.key("deleted"), true);
    let deleted = sandbox.run_json(&["pin", "delete", "auth-ok"]).unwrap();
    assert_eq!(*deleted.key("deleted"), false);
    assert_eq!(
        *sandbox
            .run_json(&["pin", "list", &root])
            .unwrap()
            .key("pins"),
        json!([])
    );
}

fn theme_fixture(name: &str) -> String {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/themes")
        .join(name)
        .display()
        .to_string()
}

#[test]
fn theme_check_validates_a_theme_file() {
    let sandbox = Sandbox::new().unwrap();
    let checked = sandbox
        .run_json(&["theme", "check", &theme_fixture("midnight-honey.toml")])
        .unwrap();
    assert_eq!(*checked.key("theme").key("valid"), true);
    assert_eq!(*checked.key("theme").key("name"), "midnight-honey");
    assert_eq!(*checked.key("theme").key("extends"), "graphite");
    assert_eq!(*checked.key("theme").key("overrides"), 4);
    assert_golden("theme_check_valid.json", &normalize(checked)).unwrap();
}

#[test]
fn theme_check_rejects_an_invalid_file_with_file_and_field() {
    let sandbox = Sandbox::new().unwrap();
    let (code, error) = sandbox
        .run_error_json(&["theme", "check", &theme_fixture("broken-accent.toml")])
        .unwrap();
    assert_eq!(code, 1, "a rejected theme file is the assertion family");
    assert_eq!(*error.key("error").key("category"), "theme_invalid");
    assert_eq!(
        *error.key("error").key("details").key("field"),
        "colors.accent"
    );
    assert_golden("error_theme_invalid.json", &normalize_error(error)).unwrap();

    // A missing file and a missing argument are their own categories.
    let (code, error) = sandbox
        .run_error_json(&["theme", "check", "nope.toml"])
        .unwrap();
    assert_eq!(code, 1);
    assert_eq!(*error.key("error").key("category"), "theme_invalid");
    let (code, _) = sandbox.run_error_json(&["theme", "check"]).unwrap();
    assert_eq!(code, 2);
}

#[test]
fn theme_list_shows_built_ins_and_discovers_files() {
    let sandbox = Sandbox::new().unwrap();
    // Sandbox config dir has no themes yet: built-ins only.
    let list = sandbox.run_json(&["theme", "list"]).unwrap();
    let names: Vec<&str> = list
        .key("themes")
        .as_array()
        .into_iter()
        .flatten()
        .map(|theme| theme.key("name").as_str().unwrap_or_default())
        .collect();
    assert_eq!(names, ["graphite", "porcelain"]);
    assert_golden("theme_list.json", &normalize(list)).unwrap();
}

#[test]
fn theme_list_reports_discovered_files_and_broken_errors() {
    let sandbox = Sandbox::new().unwrap();
    let themes_dir = sandbox.root().join("config/themes");
    fs::create_dir_all(&themes_dir).unwrap();
    fs::write(
        themes_dir.join("midnight-honey.toml"),
        "version = 1\nextends = \"graphite\"\n[colors]\naccent = \"#e7821b\"\n",
    )
    .unwrap();
    fs::write(themes_dir.join("oops.toml"), "version = 9\n").unwrap();
    let list = sandbox.run_json(&["theme", "list"]).unwrap();
    let themes = list.key("themes").as_array().unwrap();
    assert_eq!(themes.len(), 4);
    assert_eq!(*themes.idx(2).key("name"), "midnight-honey");
    assert_eq!(*themes.idx(2).key("source"), "file");
    assert_eq!(*themes.idx(2).key("valid"), true);
    assert_eq!(*themes.idx(3).key("name"), "oops");
    assert_eq!(*themes.idx(3).key("valid"), false);
    assert!(
        themes
            .idx(3)
            .key("error")
            .as_str()
            .is_some_and(|error| error.contains("unsupported theme version 9"))
    );
}

#[test]
fn cluster_configuration_failure_is_recorded_without_sending_or_exposing_credentials() {
    let sandbox = Sandbox::new().unwrap();
    let workspace = sandbox.workspace("https://127.0.0.1:1").unwrap();
    let config = sandbox.root().join("invalid-kubeconfig");
    fs::write(&config, "client-key: [credential-canary-do-not-print").unwrap();
    let output = sandbox
        .facet()
        .env("FACET_KUBECONFIG", &config)
        .args([
            "request",
            "run",
            workspace.to_str().unwrap(),
            "items/0",
            "--environment",
            "local",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(!output.status.success());
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(!text.contains("credential-canary-do-not-print"));
    let result: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(
        *result
            .key("error")
            .key("details")
            .key("lattice")
            .key("recorded"),
        true
    );
    let history = sandbox.run_json(&["history"]).unwrap();
    assert_eq!(history.key("runs").as_array().unwrap().len(), 1);
    assert!(history.key("runs")[0].key("status").is_null());
    assert!(
        !history
            .to_string()
            .contains("credential-canary-do-not-print")
    );
}

#[cfg(unix)]
const GITHUB_AUTH_SOURCE: &str = r#"opencollection: 1.0.0
info: { name: GitHub auth }
bundled: true
config:
  environments:
    - name: auth
      variables:
        - name: githubToken
          value: ""
items:
  - info: { name: Get repo, type: http }
    http:
      method: GET
      url: https://api.github.com.invalid/repos/example/project
      headers:
        - name: Authorization
          value: Bearer {{githubToken}}
  - info: { name: Get repo without auth, type: http }
    http:
      method: GET
      url: https://api.github.com/repos/example/project
"#;

#[cfg(unix)]
type GithubFixture = (Sandbox, PathBuf, PathBuf, PathBuf);

#[cfg(unix)]
fn github_auth_fixture() -> Result<GithubFixture, Box<dyn std::error::Error>> {
    use std::os::unix::fs::PermissionsExt;
    let sandbox = Sandbox::new()?;
    let bin = sandbox.root().join("bin");
    fs::create_dir(&bin)?;
    let marker = sandbox.root().join("gh-auth-ran");
    let gh = bin.join("gh");
    fs::write(
        &gh,
        format!(
            "#!/bin/sh\nif [ \"$1\" = auth ]; then : > '{}'; printf gh-secret-token; else printf '{{\"source\":\"gh\"}}'; fi\n",
            marker.display()
        ),
    )?;
    fs::set_permissions(&gh, fs::Permissions::from_mode(0o755))?;
    let workspace = sandbox.root().join("github.yml");
    fs::write(&workspace, GITHUB_AUTH_SOURCE)?;
    Ok((sandbox, gh, workspace, marker))
}

#[cfg(unix)]
fn run_github_item(
    sandbox: &Sandbox,
    gh: &Path,
    workspace: &Path,
    item: &str,
) -> Result<std::process::Output, std::io::Error> {
    sandbox
        .facet()
        .env("FACET_GH", gh)
        // The native engine fails before it connects, so the
        // api.github.com item reaches the `gh api` fallback offline.
        .env("FACET_KUBECONFIG", "")
        .args([
            "request",
            "run",
            workspace.to_str().unwrap_or_default(),
            item,
            "--environment",
            "auth",
            "--json",
        ])
        .output()
}

#[cfg(unix)]
#[test]
fn github_gh_auth_token_is_refused_for_non_github_host() {
    let (sandbox, gh, workspace, marker) = github_auth_fixture().unwrap();
    // `api.github.com.invalid` is not GitHub: the token is refused before
    // `gh auth token` runs, and nothing is sent or recorded.
    let output = run_github_item(&sandbox, &gh, &workspace, "items/0").unwrap();
    assert_eq!(output.status.code(), Some(5));
    let stdout = String::from_utf8_lossy(&output.stdout);
    let envelope: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(
        *envelope.key("error").key("category"),
        "github_token_host_refused"
    );
    assert_eq!(
        *envelope.key("error").key("details").key("host"),
        "api.github.com.invalid"
    );
    assert!(!marker.exists(), "gh auth token ran for a refused host");
    assert!(!stdout.contains("gh-secret-token"));
    assert!(!String::from_utf8_lossy(&output.stderr).contains("gh-secret-token"));
}

#[cfg(unix)]
#[test]
fn github_gh_api_fallback_never_persists_token() {
    let (sandbox, gh, workspace, marker) = github_auth_fixture().unwrap();
    let output = run_github_item(&sandbox, &gh, &workspace, "items/1").unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    let answered: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(
        *answered.key("response").key("body").key("content"),
        "{\"source\":\"gh\"}",
        "the gh api fallback should answer"
    );
    assert!(!marker.exists(), "gh auth token ran without githubToken");
    assert!(!stdout.contains("gh-secret-token"));
    assert!(!GITHUB_AUTH_SOURCE.contains("gh-secret-token"));
    let rewritten = fs::read_to_string(&workspace).unwrap();
    assert!(!rewritten.contains("gh-secret-token"));
    let db = rusqlite::Connection::open(sandbox.root().join(".facet/lattice.db")).unwrap();
    let (runs, headers): (i64, String) = db
        .query_row(
            "SELECT COUNT(*), group_concat(req_headers) FROM runs",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(runs, 1, "only the fallback run is recorded");
    assert!(!headers.contains("gh-secret-token"));
}
