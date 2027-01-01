//! The agent skill in `.agents/skills/facet/` is a thin wrapper over Facet CLI reads.
//! These tests lock the argv it is allowed to build and the CLI facts that
//! wrapper depends on: `--json` after the subcommand, metadata history, env
//! list without values, and hash-first diff.

#[path = "common/fixture.rs"]
mod fixture;
#[path = "common/json_idx.rs"]
mod json_idx;
#[path = "common/json_key.rs"]
mod json_key;
#[path = "common/sandbox.rs"]
mod sandbox;
#[path = "common/sandbox_run.rs"]
mod sandbox_run;
#[path = "common/sandbox_session.rs"]
mod sandbox_session;
#[path = "common/sandbox_workspace.rs"]
mod sandbox_workspace;
#[path = "common/serve_again.rs"]
mod serve_again;
#[path = "common/serve_once.rs"]
mod serve_once;

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
};

use json_idx::JsonIdx;
use json_key::JsonKey;
use sandbox::Sandbox;
use serde_json::{Value, json};
use serve_again::serve_again;
use serve_once::serve_once;

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn skill_nu() -> std::io::Result<String> {
    fs::read_to_string(repo_root().join(".agents/skills/facet/facet.nu"))
}

fn flag_tokens(source: &str) -> Vec<String> {
    let bytes = source.as_bytes();
    let mut flags = Vec::new();
    let mut index = 0;
    while let Some(offset) = bytes
        .get(index..)
        .and_then(|rest| rest.iter().position(|byte| *byte == b'-'))
    {
        let start = index + offset;
        let Some(first) = bytes.get(start) else { break };
        let Some(second) = bytes.get(start + 1) else {
            break;
        };
        if *first == b'-' && *second == b'-' {
            let mut end = start + 2;
            while bytes
                .get(end)
                .is_some_and(|byte| byte.is_ascii_alphanumeric() || *byte == b'-')
            {
                end += 1;
            }
            if end > start + 2
                && let Some(flag) = source.get(start..end)
            {
                flags.push(flag.to_owned());
            }
            index = end;
        } else {
            index = start + 1;
        }
    }
    flags
}

fn allow_flags(source: &str) -> Result<Vec<String>, &'static str> {
    let line = source
        .lines()
        .find(|line| line.starts_with("# allow-flags:"))
        .ok_or("allow-flags comment")?;
    Ok(line
        .trim_start_matches("# allow-flags:")
        .split_whitespace()
        .map(str::to_owned)
        .collect())
}

const DENIED_SKILL_FLAGS: [&str; 14] = [
    "--bodies",
    "--value",
    "--dry-run",
    "--output",
    "--probe",
    "--var",
    "--expect",
    "--frozen",
    "--secret",
    "--yes",
    "blob",
    "replay",
    "request run",
    "updatedAt",
];

const SKILL_COMMANDS: [&str; 14] = [
    "\"history\"",
    "\"last\"",
    "\"session\"",
    "\"list\"",
    "\"show\"",
    "\"pin\"",
    "\"env\"",
    "\"diff\"",
    "\"doctor\"",
    "\"--id\"",
    "\"--sql\"",
    "\"get\"",
    "stderr:",
    "project-names",
];

const SKILL_MD_PHRASES: [&str; 26] = [
    "history --bodies",
    "history --id",
    "history --sql",
    "diff --bodies",
    "request run",
    "request list",
    "request get",
    "tetractl",
    "Nickel lives only in Tetra",
    "facet apply --frozen",
    "session start",
    "session end",
    "env set",
    "env delete",
    "sql_read_only",
    "redacted",
    "--dry-run",
    "blob",
    "names only",
    "facet history --json",
    "FACET_ACTOR",
    "human",
    "ok: false",
    "stderr",
    "opencollection.yml",
    ".facet/lattice.db",
];

#[test]
fn skill_source_stays_on_the_safe_command_set() {
    let source = skill_nu().unwrap();
    let mut found = flag_tokens(&source);
    found.sort();
    found.dedup();
    let mut allowed = allow_flags(&source).unwrap();
    allowed.sort();
    assert_eq!(found, allowed);

    for denied in DENIED_SKILL_FLAGS {
        assert!(
            !source.contains(denied),
            "skill body contains {denied}, which is outside the safe command set"
        );
    }
    assert!(source.contains("^facet ...$args --json"));
    assert!(!source.contains("^facet --json"));
    assert!(source.contains("FACET_ACTOR"));
    assert!(source.contains("\"human\""));
    assert!(source.contains("opencollection.yml"));
    assert!(source.contains("lattice.db"));
    assert!(source.contains("cd $found.dir"));
    assert!(!source.contains("facet-skill"));
    for command in SKILL_COMMANDS {
        assert!(source.contains(command), "missing {command}");
    }
}

#[test]
fn skill_markdown_documents_the_safe_command_set() {
    let skill = fs::read_to_string(repo_root().join(".agents/skills/facet/SKILL.md")).unwrap();
    for phrase in SKILL_MD_PHRASES {
        assert!(skill.contains(phrase), "SKILL.md missing {phrase}");
    }
    let readme = fs::read_to_string(repo_root().join("README.md")).unwrap();
    assert!(readme.contains("## Agent use: skills + CLI first, MCP still shipped"));
    assert!(readme.contains(".agents/skills/facet/"));
    assert!(readme.contains("scripts/sync-skills"));
    assert!(readme.contains("`facet mcp`"));
    let keys = frontmatter_keys(&skill).unwrap();
    assert_eq!(keys, BTreeSet::from(["description", "name"]));
}

/// Harness copies are ordinary files with the same bytes as `.agents/skills/`.
#[test]
fn skill_copies_match_canonical_bytes() {
    let root = repo_root();
    let canonical = root.join(".agents/skills");
    let source = skill_tree(&canonical).unwrap();
    assert!(
        source.files.contains_key(Path::new("facet/SKILL.md")),
        "canonical skill is missing"
    );
    assert!(source.files.contains_key(Path::new("facet/facet.nu")));

    for copy in [".claude/skills", ".grok/skills", ".cursor/skills"] {
        let tree = skill_tree(&root.join(copy)).unwrap();
        assert_eq!(tree.dirs, source.dirs, "{copy} directories differ");
        assert_eq!(
            tree.files.keys().collect::<Vec<_>>(),
            source.files.keys().collect::<Vec<_>>(),
            "{copy} file paths differ"
        );
        for (path, bytes) in &source.files {
            assert_eq!(
                tree.files.get(path).map(Vec::as_slice),
                Some(bytes.as_slice()),
                "{copy} {path:?} bytes differ"
            );
        }
    }

    for absent in [".omp/skills", ".codex/skills", "skills"] {
        assert!(!root.join(absent).exists(), "{absent} should not exist");
    }

    let claude = fs::read_to_string(root.join("CLAUDE.md")).unwrap();
    assert_eq!(claude, "@AGENTS.md\n");
}

fn frontmatter_keys(skill: &str) -> Result<BTreeSet<&str>, &'static str> {
    let body = skill.strip_prefix("---\n").ok_or("SKILL.md start")?;
    let end = body.find("\n---\n").ok_or("SKILL.md end")?;
    let block = body.get(..end).ok_or("SKILL.md block")?;
    let mut keys = BTreeSet::new();
    for line in block
        .lines()
        .filter(|line| !line.is_empty() && !line.starts_with(' ') && !line.starts_with('\t'))
    {
        let (key, _) = line.split_once(':').ok_or("frontmatter key")?;
        keys.insert(key);
    }
    Ok(keys)
}

struct SkillTree {
    dirs: BTreeSet<PathBuf>,
    files: BTreeMap<PathBuf, Vec<u8>>,
}

fn skill_tree(root: &Path) -> std::io::Result<SkillTree> {
    let mut tree = SkillTree {
        dirs: BTreeSet::new(),
        files: BTreeMap::new(),
    };
    walk_skill_tree(root, root, &mut tree)?;
    Ok(tree)
}

fn walk_skill_tree(root: &Path, path: &Path, tree: &mut SkillTree) -> std::io::Result<()> {
    let meta = fs::symlink_metadata(path)?;
    if meta.file_type().is_symlink() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("{} is a symlink", path.display()),
        ));
    }
    if meta.is_dir() {
        if path != root {
            tree.dirs
                .insert(path.strip_prefix(root).unwrap_or(path).to_path_buf());
        }
        for entry in fs::read_dir(path)? {
            walk_skill_tree(root, &entry?.path(), tree)?;
        }
    } else {
        let rel = path.strip_prefix(root).unwrap_or(path).to_path_buf();
        tree.files.insert(rel, fs::read(path)?);
    }
    Ok(())
}

const HELP_FLAGS: [&str; 10] = [
    "--limit",
    "--request",
    "--status",
    "--session",
    "--open",
    "--environment",
    "--bodies",
    "--id",
    "--json",
    "--dry-run",
];

const HELP_LINES: [&str; 5] = [
    "session list",
    "session show",
    "pin list",
    "env list",
    "facet doctor",
];

#[test]
fn json_after_subcommand_selects_facet_history() {
    let sandbox = Sandbox::new().unwrap();
    let help = sandbox.facet().arg("--help").output().unwrap();
    let help_text = String::from_utf8(help.stdout).unwrap();
    for flag in HELP_FLAGS {
        assert!(help_text.contains(flag), "help missing {flag}");
    }
    for line in HELP_LINES {
        assert!(
            help_text.contains(line) || help_text.contains(line.trim_start_matches("facet ")),
            "help missing {line}"
        );
    }

    // The first token selects Facet or Probe, before `--json` is stripped.
    let leading = sandbox
        .facet()
        .args(["--json", "history"])
        .output()
        .unwrap();
    assert!(!leading.status.success());
    let leading_text = String::from_utf8(leading.stdout).unwrap();
    assert!(!leading_text.contains("\"runs\""));

    let trailing = sandbox
        .facet()
        .args(["history", "--json"])
        .output()
        .unwrap();
    assert!(trailing.status.success());
    let document: Value = serde_json::from_slice(&trailing.stdout).unwrap();
    assert_eq!(*document.key("schemaVersion"), 1);
    assert!(document.get("runs").is_some());

    let unknown = sandbox
        .facet()
        .args(["history", "--not-a-skill-flag", "--json"])
        .output()
        .unwrap();
    assert_eq!(unknown.status.code(), Some(2));
}

#[test]
fn facet_reads_without_a_store_keep_their_exit_codes() {
    let sandbox = Sandbox::new().unwrap();
    let bodies = sandbox
        .facet()
        .args(["history", "--bodies", "--json"])
        .output()
        .unwrap();
    assert!(bodies.status.success());
    let by_id = sandbox
        .facet()
        .args(["history", "--id", "01ARZ3NDEKTSV4RRFFQ69G5FAV", "--json"])
        .output()
        .unwrap();
    assert_eq!(by_id.status.code(), Some(4));
    let doctor = sandbox.facet().args(["doctor", "--json"]).output().unwrap();
    assert_eq!(
        doctor.status.code(),
        Some(1),
        "no workspace store is a warning, and the document is still on stdout"
    );
    let doctor_json: Value = serde_json::from_slice(&doctor.stdout).unwrap();
    assert_eq!(*doctor_json.key("schemaVersion"), 1);
    assert_eq!(
        *doctor_json.key("doctor").key("secrets").key("probe"),
        false
    );
    assert!(!doctor_json.to_string().contains("test-master-key"));
}

#[test]
fn wrapped_history_and_last_omit_bodies() {
    let sandbox = Sandbox::new().unwrap();
    let (url, server) =
        serve_once(br#"{"skill":"body-marker"}"#.to_vec(), "application/json").unwrap();
    let workspace = sandbox.workspace(&url).unwrap();
    let path = workspace.to_str().unwrap().to_owned();
    sandbox
        .run_json(&["request", "run", &path, "items/0", "--environment", "local"])
        .unwrap();
    server.join().unwrap();
    let history = sandbox
        .run_json(&[
            "history",
            &path,
            "--limit",
            "20",
            "--request",
            "items/0",
            "--status",
            "200",
        ])
        .unwrap();
    assert!(
        history
            .key("runs")
            .idx(0)
            .key("response")
            .key("body")
            .get("content")
            .is_none()
    );
    assert!(
        !history.to_string().contains("body-marker"),
        "history included a stored body"
    );
}

#[test]
fn wrapped_history_session_filter_is_exclusive() {
    let sandbox = Sandbox::new().unwrap();
    let workspace = sandbox.workspace("http://127.0.0.1:9").unwrap();
    let path = workspace.to_str().unwrap().to_owned();
    let filtered = sandbox
        .run_json(&[
            "history",
            &path,
            "--limit",
            "1",
            "--session",
            "01ARZ3NDEKTSV4RRFFQ69G5FAV",
        ])
        .unwrap();
    assert_eq!(filtered.key("runs").as_array().unwrap().len(), 0);
}

#[test]
fn wrapped_last_omits_store_body() {
    let sandbox = Sandbox::new().unwrap();
    let (url, server) =
        serve_once(br#"{"skill":"body-marker"}"#.to_vec(), "application/json").unwrap();
    let workspace = sandbox.workspace(&url).unwrap();
    let path = workspace.to_str().unwrap().to_owned();
    let first = sandbox
        .run_json(&["request", "run", &path, "items/0", "--environment", "local"])
        .unwrap();
    server.join().unwrap();
    let first_id = first
        .key("lattice")
        .key("runId")
        .as_str()
        .unwrap()
        .to_owned();
    let last = sandbox
        .run_json(&["last", &path, "--request", "items/0"])
        .unwrap();
    assert_eq!(*last.key("run").key("id"), first_id);
    assert!(
        last.key("run")
            .key("response")
            .key("body")
            .get("content")
            .is_none()
    );
    assert!(
        !last.to_string().contains("body-marker"),
        "last included a stored body"
    );
}

#[test]
fn wrapped_diff_omits_body_text() {
    let sandbox = Sandbox::new().unwrap();
    let (url, server) =
        serve_once(br#"{"skill":"body-marker"}"#.to_vec(), "application/json").unwrap();
    let workspace = sandbox.workspace(&url).unwrap();
    let path = workspace.to_str().unwrap().to_owned();
    let first = sandbox
        .run_json(&["request", "run", &path, "items/0", "--environment", "local"])
        .unwrap();
    server.join().unwrap();
    let first_id = first
        .key("lattice")
        .key("runId")
        .as_str()
        .unwrap()
        .to_owned();
    let again = serve_again(&url, br#"{"skill":"other-body"}"#.to_vec()).unwrap();
    let second = sandbox
        .run_json(&["request", "run", &path, "items/0", "--environment", "local"])
        .unwrap();
    again.join().unwrap();
    let second_id = second
        .key("lattice")
        .key("runId")
        .as_str()
        .unwrap()
        .to_owned();
    let diff = sandbox
        .facet()
        .args(["diff", &first_id, &second_id, &path, "--json"])
        .output()
        .unwrap();
    assert_eq!(diff.status.code(), Some(1));
    let diff_json: Value = serde_json::from_slice(&diff.stdout).unwrap();
    assert_eq!(*diff_json.key("equal"), false);
    assert!(diff_json.key("response").key("body").key("text").is_null());
    let diff_text = diff_json.to_string();
    assert!(
        !diff_text.contains("body-marker") && !diff_text.contains("other-body"),
        "diff without --bodies included body text"
    );
}

#[test]
fn wrapped_env_sessions_and_pins_keep_metadata_only() {
    let sandbox = Sandbox::new().unwrap();
    let workspace = sandbox.workspace("http://127.0.0.1:9").unwrap();
    let path = workspace.to_str().unwrap().to_owned();
    let marker = "env-value-marker";
    sandbox
        .run_json(&[
            "env",
            "set",
            &path,
            "--environment",
            "local",
            "--name",
            "token",
            "--value",
            marker,
        ])
        .unwrap();
    let listed = sandbox
        .run_json(&["env", "list", &path, "--environment", "local"])
        .unwrap();
    let entry = listed.key("entries").idx(0);
    assert_eq!(*entry.key("environment"), "local");
    assert_eq!(*entry.key("name"), "token");
    assert!(entry.get("value").is_none());
    assert!(entry.get("name").is_some());
    assert!(
        !listed.to_string().contains(marker),
        "env list printed a stored value"
    );
}

#[test]
fn wrapped_sessions_and_pins_keep_metadata_only() {
    let sandbox = Sandbox::new().unwrap();
    let workspace = sandbox.workspace("http://127.0.0.1:9").unwrap();
    let path = workspace.to_str().unwrap().to_owned();
    let sessions = sandbox.run_json(&["session", "list", "--open"]).unwrap();
    assert!(sessions.get("sessions").is_some());
    let started = sandbox.run_json(&["session", "start"]).unwrap();
    let session_id = started.key("session").key("id").as_str().unwrap();
    let shown = sandbox.run_json(&["session", "show", session_id]).unwrap();
    assert_eq!(*shown.key("session").key("id"), session_id);
    let current = sandbox
        .facet_in_session(session_id)
        .args(["session", "show", "current", "--json"])
        .output()
        .unwrap();
    assert!(current.status.success());
    let pins = sandbox.run_json(&["pin", "list", &path]).unwrap();
    assert!(pins.get("pins").is_some());
}

const SQL_SENTINEL: &str = "sql-sentinel-secret-value";

const SQL_SENTINEL_EXPRESSIONS: [&str; 9] = [
    "SELECT req_headers AS h FROM runs",
    "SELECT substr(res_body, 1, 500) FROM runs",
    "SELECT res_body || '' FROM runs",
    "WITH c AS (SELECT req_headers AS h FROM runs) SELECT h FROM c",
    "SELECT h FROM (SELECT res_headers AS h FROM runs)",
    "SELECT json_extract(json_object('v', req_headers), '$.v') FROM runs",
    "SELECT length(res_body) FROM runs",
    "SELECT value AS v FROM environments",
    "SELECT substr(secret_ref, 1, 40) FROM environments",
];

fn seeded_sql_sandbox() -> Result<(Sandbox, String), Box<dyn std::error::Error>> {
    let sandbox = Sandbox::new()?;
    let (url, server) = serve_once(br#"{"ok":true}"#.to_vec(), "application/json")?;
    let workspace = sandbox.workspace(&url)?;
    let path = workspace.to_str().ok_or("workspace path")?.to_owned();
    sandbox.run_json(&["request", "run", &path, "items/0", "--environment", "local"])?;
    server
        .join()
        .map_err(|error| format!("mock server panicked: {error:?}"))?;
    let db = rusqlite::Connection::open(sandbox.root().join(".facet/lattice.db"))?;
    db.execute("ALTER TABLE runs ADD COLUMN req_body BLOB", [])?;
    db.execute(
        "UPDATE runs SET req_body = ?1, res_body = ?1, req_headers = ?1, res_headers = ?1",
        [SQL_SENTINEL],
    )?;
    db.execute(
        "CREATE TABLE environments (key TEXT, value TEXT, secret_ref TEXT)",
        [],
    )?;
    db.execute(
        "INSERT INTO environments (key, value, secret_ref) VALUES ('token', ?1, ?1)",
        [SQL_SENTINEL],
    )?;
    drop(db);
    Ok((sandbox, path))
}

/// The authorizer nulls secret columns at the source, so aliases and
/// expressions cannot bring the text back. `length` is allowed and is NULL.
#[test]
fn sql_authorizer_hides_secret_text_from_the_envelope() {
    let (sandbox, path) = seeded_sql_sandbox().unwrap();
    for sql in SQL_SENTINEL_EXPRESSIONS {
        let (code, envelope) = sql_envelope(&sandbox, &path, sql).unwrap();
        assert_eq!(code, 0, "{sql}\n{envelope}");
        assert!(
            !envelope.contains(SQL_SENTINEL),
            "{sql} leaked the sentinel:\n{envelope}"
        );
        let document: Value = serde_json::from_str(&envelope).unwrap();
        let rows = document.key("rows").as_array().unwrap();
        assert!(
            rows.iter()
                .all(|row| { row.as_array().unwrap().iter().all(|cell| cell.is_null()) }),
            "{sql} did not null the secret reference:\n{envelope}"
        );
    }
}

#[test]
fn sql_authorizer_hides_hex_encoded_secret_text() {
    let (sandbox, path) = seeded_sql_sandbox().unwrap();
    let sentinel_hex: String = SQL_SENTINEL
        .bytes()
        .map(|byte| format!("{byte:02X}"))
        .collect();
    for sql in [
        "SELECT hex(res_body) FROM runs",
        "SELECT hex(req_body) FROM runs",
    ] {
        let (code, envelope) = sql_envelope(&sandbox, &path, sql).unwrap();
        assert_eq!(code, 0, "{sql}\n{envelope}");
        assert!(!envelope.contains(SQL_SENTINEL), "{envelope}");
        assert!(
            !envelope.contains(&sentinel_hex),
            "{sql} leaked hex(secret):\n{envelope}"
        );
        let document: Value = serde_json::from_str(&envelope).unwrap();
        let cell = document.key("rows").idx(0).idx(0);
        assert!(
            cell.is_null() || cell.as_str() == Some(""),
            "{sql}: {envelope}"
        );
    }
}

#[test]
fn sql_authorizer_redacts_secret_columns_from_select_star() {
    let (sandbox, path) = seeded_sql_sandbox().unwrap();
    let (code, envelope) = sql_envelope(
        &sandbox,
        &path,
        "SELECT length(res_body), length(req_headers) FROM runs",
    )
    .unwrap();
    assert_eq!(code, 0, "{envelope}");
    let document: Value = serde_json::from_str(&envelope).unwrap();
    assert_eq!(*document.key("rows").idx(0), json!([null, null]));
    assert!(!envelope.contains(SQL_SENTINEL));

    let (code, envelope) = sql_envelope(
        &sandbox,
        &path,
        "SELECT req_headers AS h, request_path FROM runs",
    )
    .unwrap();
    assert_eq!(code, 0, "{envelope}");
    let document: Value = serde_json::from_str(&envelope).unwrap();
    assert_eq!(*document.key("rows").idx(0).idx(0), Value::Null);
    assert_eq!(*document.key("rows").idx(0).idx(1), "items/0");
    assert_eq!(
        *document.key("redactedColumns"),
        json!(["runs.req_headers"])
    );
    assert!(!envelope.contains(SQL_SENTINEL));
}

#[test]
fn sql_authorizer_redacts_select_star_and_rejects_views() {
    let (sandbox, path) = seeded_sql_sandbox().unwrap();
    let (code, envelope) = sql_envelope(&sandbox, &path, "SELECT * FROM runs").unwrap();
    assert_eq!(code, 0, "{envelope}");
    let document: Value = serde_json::from_str(&envelope).unwrap();
    for column in ["req_body", "res_body", "req_headers", "res_headers"] {
        let columns = document.key("columns").as_array().unwrap();
        let index = columns.iter().position(|name| name == column);
        assert!(index.is_some(), "{column} missing");
        let Some(index) = index else { continue };
        assert!(document.key("rows").idx(0).idx(index).is_null(), "{column}");
    }
    assert_eq!(
        *document.key("redactedColumns"),
        json!([
            "runs.req_body",
            "runs.req_headers",
            "runs.res_body",
            "runs.res_headers"
        ])
    );
    assert!(!envelope.contains(SQL_SENTINEL));
    let (code, envelope) = sql_envelope(
        &sandbox,
        &path,
        "CREATE VIEW leak AS SELECT req_headers FROM runs",
    )
    .unwrap();
    assert_ne!(code, 0, "a read-only connection must not create a view");
    assert!(!envelope.contains(SQL_SENTINEL), "{envelope}");
}

fn sql_envelope(
    sandbox: &Sandbox,
    path: &str,
    sql: &str,
) -> Result<(u8, String), Box<dyn std::error::Error>> {
    let output = sandbox
        .facet()
        .args(["history", path, "--sql", sql, "--json"])
        .output()?;
    let code = u8::try_from(output.status.code().unwrap_or(255)).unwrap_or(255);
    let stdout = String::from_utf8(output.stdout)?;
    let stderr = String::from_utf8(output.stderr)?;
    Ok((code, format!("{stdout}{stderr}")))
}
