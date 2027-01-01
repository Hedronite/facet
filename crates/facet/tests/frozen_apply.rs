//! Hermetic `facet apply --frozen` tests. HOME + FACET_CONFIG_DIR live in the
//! sandbox so nothing writes the operator `~/.facet/lattice.db`.

#[path = "common/json_idx.rs"]
mod json_idx;
#[path = "common/json_key.rs"]
mod json_key;
#[path = "common/sandbox.rs"]
mod sandbox;

use std::fs;
use std::io::Write;
use std::path::Path;

use json_idx::JsonIdx;
use json_key::JsonKey;
use sandbox::Sandbox;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

const WORLD: &str = r#"
let lib = import "lib.ncl" in
{
  replicas = 1,
  cluster = [ lib.pod { name = "web", n = replicas } ],
  intent = [
    {
      name = "test-docs-eod",
      importance = 0.5,
      spec = { kind = "docs_eod", date = "2026-09-12", required_briefs = [] },
    },
  ],
  calls = {
    opencollection = "1.0.0",
    environments = [ { name = "dev", variables = [ { name = "TOKEN", secret_ref = "kr:me" } ] } ],
    plaintext_token | not_exported = "hunter2",
  },
}
"#;

const LIB: &str = r#"
{
  pod = fun args => {
    apiVersion = "v1",
    kind = "Pod",
    metadata.name = args.name,
    metadata.annotations.replicas = std.to_string args.n,
  },
}
"#;

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn write_world(root: &Path) -> std::io::Result<()> {
    fs::write(root.join("lib.ncl"), LIB)?;
    fs::write(root.join("world.ncl"), WORLD)?;
    Ok(())
}

fn snapshot(root: &Path) -> std::io::Result<Value> {
    let mut sources = serde_json::Map::new();
    for name in ["lib.ncl", "world.ncl"] {
        sources.insert(name.to_owned(), json!(fs::read_to_string(root.join(name))?));
    }
    Ok(json!({"entry": "world.ncl", "sources": sources}))
}

fn bundle(root: &Path) -> Result<Value, Box<dyn std::error::Error>> {
    let snap = snapshot(root)?;
    let entry = snap
        .key("sources")
        .key("world.ncl")
        .as_str()
        .ok_or("world.ncl snapshot missing")?;
    let module_hash = sha256_hex(entry.as_bytes());
    Ok(json!({
        "schemaVersion": 1,
        "path": "world.ncl",
        "moduleHash": module_hash,
        "exportHash": "c59535830c90b27220168775e936398073c61a8e073df4af8f9ca52b212ccff7",
        "contractSet": "k8s-1.34-h3s-0.9.1",
        "varNames": [],
        "sourceSnapshot": snap,
        "cluster": [{"apiVersion":"v1","kind":"Pod","metadata":{"name":"web"}}],
        "intent": [{
            "name": "test-docs-eod",
            "importance": 0.5,
            "spec": {"kind":"docs_eod","date":"2026-09-12","required_briefs":[]}
        }],
        "calls": {"opencollection":"1.0.0"}
    }))
}

fn init_store(sandbox: &Sandbox) -> Result<(), Box<dyn std::error::Error>> {
    let out = sandbox.facet().args(["history", "--json"]).output()?;
    if out.status.code() != Some(0) {
        return Err(format!("init lattice: {}", String::from_utf8_lossy(&out.stderr)).into());
    }
    Ok(())
}

fn run_frozen(
    sandbox: &Sandbox,
    extra: &[&str],
    body: &Value,
) -> Result<std::process::Output, Box<dyn std::error::Error>> {
    init_store(sandbox)?;
    let path = sandbox.root().join("bundle.json");
    fs::write(&path, serde_json::to_vec(body)?)?;
    let path = path.to_string_lossy().into_owned();
    let mut cmd = sandbox.facet();
    cmd.env("HOME", sandbox.root());
    cmd.args(["apply", "--frozen", path.as_str()]);
    cmd.args(extra);
    Ok(cmd.output()?)
}

fn lockfile_package_names(lock: &str) -> Vec<&str> {
    let mut names = Vec::new();
    let mut in_package = false;
    for line in lock.lines() {
        let trimmed = line.trim();
        if trimmed == "[[package]]" {
            in_package = true;
            continue;
        }
        if trimmed.starts_with('[') {
            in_package = false;
            continue;
        }
        if in_package
            && let Some(name) = trimmed
                .strip_prefix("name = \"")
                .and_then(|rest| rest.strip_suffix('"'))
        {
            names.push(name);
        }
    }
    names
}

#[test]
fn frozen_apply_graph_excludes_hedron_ncl_and_nickel_vm() {
    let lock_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../Cargo.lock");
    let lock = fs::read_to_string(&lock_path).unwrap();
    let names = lockfile_package_names(&lock);
    assert!(
        !names.is_empty(),
        "Cargo.lock should contain package entries"
    );
    for name in names {
        assert!(
            name != "hedron-ncl" && !name.starts_with("nickel-lang-"),
            "forbidden package present in Cargo.lock: {name}"
        );
    }
}

#[test]
fn apply_frozen_json_and_human_and_quiet() {
    let sandbox = Sandbox::new().unwrap();
    write_world(sandbox.root()).unwrap();
    let body = bundle(sandbox.root()).unwrap();
    let json_out = run_frozen(&sandbox, &["--json"], &body).unwrap();
    assert_eq!(
        json_out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&json_out.stderr)
    );
    let v: Value = serde_json::from_slice(&json_out.stdout).unwrap();
    assert_eq!(*v.key("schemaVersion"), 1);
    assert_eq!(*v.key("path"), "world.ncl");
    assert_eq!(*v.key("contractSet"), "k8s-1.34-h3s-0.9.1");
    assert_eq!(*v.key("action").key("cluster").key("skipped"), true);
    assert_eq!(*v.key("action").key("intent").key("skipped"), true);
    assert!(json_out.stderr.is_empty());

    let human = run_frozen(&sandbox, &[], &body).unwrap();
    assert_eq!(human.status.code(), Some(0));
    let line = String::from_utf8_lossy(&human.stdout);
    assert!(line.starts_with("ok world.ncl (moduleHash="));
    assert!(line.contains("cluster.posted=0"));
    assert!(line.contains("intent.put=0"));
    assert!(line.ends_with("\n"));

    let quiet = run_frozen(&sandbox, &["-q"], &body).unwrap();
    assert_eq!(quiet.status.code(), Some(0));
    assert!(quiet.stdout.is_empty());
}

#[test]
fn apply_frozen_stdin() {
    let sandbox = Sandbox::new().unwrap();
    write_world(sandbox.root()).unwrap();
    init_store(&sandbox).unwrap();
    let body = bundle(sandbox.root()).unwrap();
    let mut child = sandbox.facet();
    child.env("HOME", sandbox.root());
    child.args(["apply", "--frozen", "-", "--json"]);
    child.stdin(std::process::Stdio::piped());
    child.stdout(std::process::Stdio::piped());
    child.stderr(std::process::Stdio::piped());
    let mut proc = child.spawn().unwrap();
    proc.stdin
        .as_mut()
        .unwrap()
        .write_all(serde_json::to_vec(&body).unwrap().as_slice())
        .unwrap();
    let out = proc.wait_with_output().unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(*v.key("schemaVersion"), 1);
}

fn row_tags(row: &Value) -> Vec<String> {
    row.key("tags")
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|tag| tag.as_str())
        .map(str::to_owned)
        .collect()
}

fn assert_frozen_session_row(row: &Value) {
    assert_eq!(*row.key("method"), "NCL", "method");
    assert_eq!(*row.key("requestPath"), "ncl:apply", "requestPath");
    assert_eq!(*row.key("actor"), "agent:qa", "actor");
    assert_eq!(
        *row.key("sessionId"),
        "01ARZ3NDEKTSV4RRFFQ69G5FAV",
        "sessionId"
    );
    let tags = row_tags(row);
    assert!(
        tags.iter().any(|tag| tag.starts_with("ncl:module:")),
        "module tag: {tags:?}"
    );
    assert!(
        tags.iter().any(|tag| tag.starts_with("ncl:export:")),
        "export tag: {tags:?}"
    );
    assert!(
        tags.iter()
            .any(|tag| tag == "ncl:contracts:k8s-1.34-h3s-0.9.1"),
        "contracts tag: {tags:?}"
    );
}

#[test]
fn apply_frozen_session_and_actor_and_lattice_row() {
    let sandbox = Sandbox::new().unwrap();
    write_world(sandbox.root()).unwrap();
    let body = bundle(sandbox.root()).unwrap();
    init_store(&sandbox).unwrap();
    let path = sandbox.root().join("bundle.json");
    fs::write(&path, serde_json::to_vec(&body).unwrap()).unwrap();
    let out = sandbox
        .facet()
        .env("HOME", sandbox.root())
        .env("FACET_SESSION", "01ARZ3NDEKTSV4RRFFQ69G5FAV")
        .env("FACET_ACTOR", "agent:qa")
        .args(["apply", "--frozen", path.to_str().unwrap(), "--json"])
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let hist = sandbox
        .facet()
        .env("HOME", sandbox.root())
        .args(["history", "--json", "--limit", "1"])
        .output()
        .unwrap();
    let v: Value = serde_json::from_slice(&hist.stdout).unwrap();
    assert_frozen_session_row(v.key("runs").idx(0));
}

#[test]
fn apply_frozen_indexes_session_in_machine_store() {
    let sandbox = Sandbox::new().unwrap();
    write_world(sandbox.root()).unwrap();
    let body = bundle(sandbox.root()).unwrap();
    init_store(&sandbox).unwrap();
    let path = sandbox.root().join("bundle.json");
    fs::write(&path, serde_json::to_vec(&body).unwrap()).unwrap();
    let out = sandbox
        .facet()
        .env("HOME", sandbox.root())
        .env("FACET_SESSION", "01ARZ3NDEKTSV4RRFFQ69G5FAV")
        .env("FACET_ACTOR", "agent:qa")
        .args(["apply", "--frozen", path.to_str().unwrap(), "--json"])
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let session = sandbox
        .facet()
        .env("HOME", sandbox.root())
        .args(["session", "show", "01ARZ3NDEKTSV4RRFFQ69G5FAV", "--json"])
        .output()
        .unwrap();
    assert_eq!(
        session.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&session.stderr)
    );
    let value: Value = serde_json::from_slice(&session.stdout).unwrap();
    assert_eq!(*value.key("session").key("actor"), "agent:qa");
    assert_eq!(*value.key("session").key("runs"), 1);
}

#[test]
fn apply_frozen_e5_empty_hedron_db() {
    let sandbox = Sandbox::new().unwrap();
    write_world(sandbox.root()).unwrap();
    let body = bundle(sandbox.root()).unwrap();
    init_store(&sandbox).unwrap();
    let path = sandbox.root().join("bundle.json");
    fs::write(&path, serde_json::to_vec(&body).unwrap()).unwrap();
    let out = sandbox
        .facet()
        .env("HOME", sandbox.root())
        .env("FACET_HEDRON_DB", "")
        .args(["apply", "--frozen", path.to_str().unwrap(), "--json"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(*v.key("error").key("category"), "invalid_arguments");
    assert!(
        v.key("error")
            .key("message")
            .as_str()
            .unwrap()
            .contains("FACET_HEDRON_DB is empty")
    );
}

#[test]
fn apply_frozen_e7_bad_spec_without_db_skips_shape() {
    let sandbox = Sandbox::new().unwrap();
    write_world(sandbox.root()).unwrap();
    let mut body = bundle(sandbox.root()).unwrap();
    *body.pointer_mut("/intent/0/spec/date").unwrap() = json!(1);
    let out = run_frozen(&sandbox, &["--json"], &body).unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(*v.key("action").key("intent").key("skipped"), true);
}

#[test]
fn apply_frozen_e4_bad_date_with_db() {
    let sandbox = Sandbox::new().unwrap();
    write_world(sandbox.root()).unwrap();
    let db = sandbox.root().join("hedron.sqlite");
    let mut body = bundle(sandbox.root()).unwrap();
    *body.pointer_mut("/intent/0/spec/date").unwrap() = json!(1);
    init_store(&sandbox).unwrap();
    let path = sandbox.root().join("bundle.json");
    fs::write(&path, serde_json::to_vec(&body).unwrap()).unwrap();
    let out = sandbox
        .facet()
        .env("HOME", sandbox.root())
        .env("FACET_HEDRON_DB", &db)
        .args(["apply", "--frozen", path.to_str().unwrap(), "--json"])
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(2),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(*v.key("error").key("category"), "invalid_arguments");
    assert!(
        v.key("error")
            .key("message")
            .as_str()
            .unwrap()
            .contains("intent spec shape:")
    );
}

#[test]
fn apply_frozen_e6_unknown_kind_with_db() {
    let sandbox = Sandbox::new().unwrap();
    write_world(sandbox.root()).unwrap();
    let db = sandbox.root().join("hedron.sqlite");
    let mut body = bundle(sandbox.root()).unwrap();
    *body.pointer_mut("/intent/0/spec/kind").unwrap() = json!("nope");
    init_store(&sandbox).unwrap();
    let path = sandbox.root().join("bundle.json");
    fs::write(&path, serde_json::to_vec(&body).unwrap()).unwrap();
    let out = sandbox
        .facet()
        .env("HOME", sandbox.root())
        .env("FACET_HEDRON_DB", &db)
        .args(["apply", "--frozen", path.to_str().unwrap(), "--json"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(
        v.key("error")
            .key("message")
            .as_str()
            .unwrap()
            .contains("unknown desired state kind")
    );
}

#[test]
fn apply_frozen_schema_errors() {
    let sandbox = Sandbox::new().unwrap();
    write_world(sandbox.root()).unwrap();
    let mut body = bundle(sandbox.root()).unwrap();
    body.as_object_mut()
        .unwrap()
        .insert("nope".to_owned(), json!(1));
    let out = run_frozen(&sandbox, &["--json"], &body).unwrap();
    assert_eq!(out.status.code(), Some(2));
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(*v.key("error").key("category"), "invalid_arguments");
    assert!(
        v.key("error")
            .key("message")
            .as_str()
            .unwrap()
            .starts_with("frozen bundle:")
    );

    let mut body = bundle(sandbox.root()).unwrap();
    body.as_object_mut()
        .unwrap()
        .insert("moduleHash".to_owned(), json!("deadbeef"));
    let out = run_frozen(&sandbox, &["--json"], &body).unwrap();
    assert_eq!(out.status.code(), Some(2));
}

#[test]
fn apply_frozen_cli_errors() {
    let sandbox = Sandbox::new().unwrap();
    write_world(sandbox.root()).unwrap();
    let out = sandbox
        .facet()
        .env("HOME", sandbox.root())
        .args(["apply", "--frozen", "missing.json", "--json"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(3));
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(*v.key("error").key("category"), "invalid_workspace");

    let out = sandbox
        .facet()
        .env("HOME", sandbox.root())
        .args(["apply", "--json"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));

    let out = sandbox
        .facet()
        .env("HOME", sandbox.root())
        .args([
            "apply", "--frozen", "a.json", "--frozen", "b.json", "--json",
        ])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
}

#[test]
fn apply_frozen_never_ncl_invalid() {
    let sandbox = Sandbox::new().unwrap();
    write_world(sandbox.root()).unwrap();
    let mut body = bundle(sandbox.root()).unwrap();
    body.as_object_mut()
        .unwrap()
        .insert("varNames".to_owned(), json!(["a=b"]));
    let out = run_frozen(&sandbox, &["--json"], &body).unwrap();
    assert_eq!(out.status.code(), Some(2));
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_ne!(*v.key("error").key("category"), "ncl_invalid");
    assert_ne!(*v.key("error").key("exitCode"), 5);
}

fn history_apply_rows(sandbox: &Sandbox) -> Result<Vec<Value>, Box<dyn std::error::Error>> {
    let hist = sandbox
        .facet()
        .env("HOME", sandbox.root())
        .args(["history", "--json"])
        .output()?;
    if hist.status.code() != Some(0) {
        return Err(format!(
            "history apply rows failed: {}",
            String::from_utf8_lossy(&hist.stderr)
        )
        .into());
    }
    let v: Value = serde_json::from_slice(&hist.stdout)?;
    Ok(v.key("runs")
        .as_array()
        .ok_or("runs array missing")?
        .iter()
        .filter(|row| row.key("requestPath") == "ncl:apply")
        .cloned()
        .collect())
}

fn blob_bytes(sandbox: &Sandbox, hash: &str) -> std::io::Result<Vec<u8>> {
    fs::read(sandbox.root().join(".facet/blobs").join(hash))
}

#[test]
fn apply_frozen_intent_put() {
    let sandbox = Sandbox::new().unwrap();
    write_world(sandbox.root()).unwrap();
    let db = sandbox.root().join("hedron.db");
    hedron_core::Store::open(&db).unwrap();
    let body = bundle(sandbox.root()).unwrap();
    init_store(&sandbox).unwrap();
    let path = sandbox.root().join("bundle.json");
    fs::write(&path, serde_json::to_vec(&body).unwrap()).unwrap();
    let out = sandbox
        .facet()
        .env("HOME", sandbox.root())
        .env("FACET_HEDRON_DB", &db)
        .args(["apply", "--frozen", path.to_str().unwrap(), "--json"])
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(*v.key("action").key("intent").key("skipped"), false);
    assert_eq!(*v.key("action").key("intent").key("put"), 1);
    assert_eq!(
        *v.key("action").key("intent").key("names"),
        json!(["test-docs-eod"])
    );
}

fn assert_row_matches_golden(row: &Value, golden: &Value) {
    for key in [
        "method",
        "requestPath",
        "requestHash",
        "url",
        "actor",
        "tags",
        "varNames",
    ] {
        assert_eq!(row.key(key), golden.key(key), "{key}");
    }
    assert_eq!(
        row.key("request").key("body").key("hash").as_str(),
        golden.key("requestBodyHash").as_str(),
        "request body hash"
    );
    assert_eq!(
        row.key("request").key("body").key("sizeBytes").as_u64(),
        golden.key("requestBodySizeBytes").as_u64(),
        "request body size"
    );
    assert_eq!(
        row.key("response").key("body").key("hash").as_str(),
        golden.key("responseBodyHash").as_str(),
        "response body hash"
    );
    assert_eq!(
        row.key("response").key("body").key("sizeBytes").as_u64(),
        golden.key("responseBodySizeBytes").as_u64(),
        "response body size"
    );
}

#[test]
fn apply_frozen_lattice_blob_parity_with_ncl_apply() {
    let sandbox = Sandbox::new().unwrap();
    write_world(sandbox.root()).unwrap();
    init_store(&sandbox).unwrap();
    let frozen = bundle(sandbox.root()).unwrap();
    let path = sandbox.root().join("bundle.json");
    fs::write(&path, serde_json::to_vec(&frozen).unwrap()).unwrap();
    let frozen_out = sandbox
        .facet()
        .env("HOME", sandbox.root())
        .args(["apply", "--frozen", path.to_str().unwrap(), "--json"])
        .output()
        .unwrap();
    assert_eq!(
        frozen_out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&frozen_out.stderr)
    );
    let rows = history_apply_rows(&sandbox).unwrap();
    assert_eq!(rows.len(), 1, "one ncl:apply row");
    let row = rows.idx(0);
    let golden: Value =
        serde_json::from_str(include_str!("fixtures/frozen_apply_lattice_apply_row.json")).unwrap();
    assert_row_matches_golden(row, &golden);
    let req_hash = row.key("request").key("body").key("hash").as_str().unwrap();
    let res_hash = row
        .key("response")
        .key("body")
        .key("hash")
        .as_str()
        .unwrap();
    assert!(!blob_bytes(&sandbox, req_hash).unwrap().is_empty());
    assert!(!blob_bytes(&sandbox, res_hash).unwrap().is_empty());
}

#[test]
fn apply_frozen_more_schema_and_cli_errors() {
    let sandbox = Sandbox::new().unwrap();
    write_world(sandbox.root()).unwrap();
    let mut body = bundle(sandbox.root()).unwrap();
    body.as_object_mut()
        .unwrap()
        .insert("schemaVersion".to_owned(), json!("1"));
    let out = run_frozen(&sandbox, &["--json"], &body).unwrap();
    assert_eq!(out.status.code(), Some(2));
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(
        v.key("error")
            .key("message")
            .as_str()
            .unwrap()
            .starts_with("frozen bundle:")
    );

    let mut body = bundle(sandbox.root()).unwrap();
    *body.pointer_mut("/sourceSnapshot/entry").unwrap() = json!("lib.ncl");
    let out = run_frozen(&sandbox, &["--json"], &body).unwrap();
    assert_eq!(out.status.code(), Some(2));

    let out = sandbox
        .facet()
        .env("HOME", sandbox.root())
        .args(["apply", "--frozen", "bundle.json", "extra", "--json"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));

    let out = sandbox
        .facet()
        .env("HOME", sandbox.root())
        .args(["apply", "--frozen", "bundle.json", "--dry-run", "--json"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
}

#[cfg(unix)]
#[path = "../../../tests/support/cluster_pki.rs"]
mod cluster_pki;

#[cfg(unix)]
const K8S_MOCK_PY: &str = r#"import http.server, ssl, sys, pathlib
port = int(sys.argv[1])
server_cert, server_key, ca, ready = sys.argv[2:6]
class H(http.server.BaseHTTPRequestHandler):
    def do_POST(self):
        n = int(self.headers.get("Content-Length") or 0)
        self.rfile.read(n)
        body = b'{"ok":true}'
        self.send_response(201)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)
    def log_message(self, fmt, *args):
        sys.stderr.write((fmt % args) + "\n")
httpd = http.server.HTTPServer(("127.0.0.1", port), H)
ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
ctx.minimum_version = ssl.TLSVersion.TLSv1_2
ctx.load_cert_chain(server_cert, server_key)
ctx.load_verify_locations(ca)
ctx.verify_mode = ssl.CERT_OPTIONAL
httpd.socket = ctx.wrap_socket(httpd.socket, server_side=True)
pathlib.Path(ready).write_text("ok")
httpd.handle_request()
"#;

#[cfg(unix)]
struct MockHttps {
    child: std::process::Child,
    log: std::path::PathBuf,
    port: u16,
}

#[cfg(unix)]
impl Drop for MockHttps {
    fn drop(&mut self) {
        drop(self.child.kill());
        drop(self.child.wait());
    }
}

#[cfg(unix)]
macro_rules! ensure {
    ($condition:expr, $message:expr) => {
        if !$condition {
            return Err(String::from($message).into());
        }
    };
}

#[cfg(unix)]
fn wait_ready(ready: &Path, log: &Path) -> Result<(), Box<dyn std::error::Error>> {
    use std::time::{Duration, Instant};
    let deadline = Instant::now() + Duration::from_secs(5);
    while !ready.exists() {
        if Instant::now() >= deadline {
            let text = fs::read_to_string(log).unwrap_or_default();
            return Err(format!("https mock never became ready: {text}").into());
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    Ok(())
}

#[cfg(unix)]
fn start_mock_https(
    sandbox: &Sandbox,
    pki: &cluster_pki::Pki,
) -> Result<MockHttps, Box<dyn std::error::Error>> {
    use std::process::{Command, Stdio};
    let tls = sandbox.root().join("tls");
    fs::create_dir_all(&tls)?;
    let ca_pem = tls.join("ca.pem");
    let server_key = tls.join("server.key");
    let server_pem = tls.join("server.pem");
    fs::write(&ca_pem, &pki.ca)?;
    fs::write(&server_pem, &pki.server_cert)?;
    fs::write(&server_key, &pki.server_key)?;
    let ready = tls.join("ready");
    let log = tls.join("server.log");
    let server_py = sandbox.root().join("k8s_mock.py");
    fs::write(&server_py, K8S_MOCK_PY)?;
    let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    let port = listener.local_addr()?.port();
    drop(listener);
    let log_file = fs::File::create(&log)?;
    let child = Command::new("python3")
        .args([
            server_py.to_string_lossy().as_ref(),
            &port.to_string(),
            server_pem.to_string_lossy().as_ref(),
            server_key.to_string_lossy().as_ref(),
            ca_pem.to_string_lossy().as_ref(),
            ready.to_string_lossy().as_ref(),
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::from(log_file.try_clone()?))
        .stderr(Stdio::from(log_file))
        .spawn()?;
    let mock = MockHttps { child, log, port };
    wait_ready(&ready, &mock.log)?;
    Ok(mock)
}

#[cfg(unix)]
fn write_kubeconfig(
    sandbox: &Sandbox,
    pki: &cluster_pki::Pki,
    port: u16,
) -> Result<std::path::PathBuf, Box<dyn std::error::Error>> {
    use base64::{Engine as _, prelude::BASE64_STANDARD};
    let b64 = |pem: &str| BASE64_STANDARD.encode(pem.as_bytes());
    let kube = sandbox.root().join("kubeconfig");
    fs::write(
        &kube,
        format!(
            "apiVersion: v1\nkind: Config\ncurrent-context: t\n\
contexts:\n- name: t\n  context: {{cluster: c, user: u}}\n\
clusters:\n- name: c\n  cluster:\n    server: https://127.0.0.1:{port}\n    certificate-authority-data: {}\n\
users:\n- name: u\n  user:\n    client-certificate-data: {}\n    client-key-data: {}\n",
            b64(&pki.ca),
            b64(&pki.client_cert),
            b64(&pki.client_key)
        ),
    )?;
    Ok(kube)
}

#[cfg(unix)]
fn run_cluster_apply(
    sandbox: &Sandbox,
    kube: &Path,
) -> Result<std::process::Output, Box<dyn std::error::Error>> {
    let mut body = bundle(sandbox.root())?;
    *body.pointer_mut("/cluster").ok_or("cluster path")? = json!([{
        "apiVersion": "v1",
        "kind": "Pod",
        "metadata": {"name": "web", "namespace": "default"}
    }]);
    init_store(sandbox)?;
    let path = sandbox.root().join("bundle.json");
    fs::write(&path, serde_json::to_vec(&body)?)?;
    let path = path.to_string_lossy().into_owned();
    let output = sandbox
        .facet()
        .env("HOME", sandbox.root())
        .env("FACET_KUBECONFIG", kube)
        .args(["apply", "--frozen", path.as_str(), "--json"])
        .output()?;
    Ok(output)
}

#[cfg(unix)]
#[test]
fn apply_frozen_cluster_post_against_mock_https() -> Result<(), Box<dyn std::error::Error>> {
    let sandbox = Sandbox::new()?;
    write_world(sandbox.root())?;
    let pki = cluster_pki::Pki::new(&["127.0.0.1"])?;
    ensure!(
        !pki.client_pem().is_empty(),
        "client pem should not be empty"
    );
    let mock = start_mock_https(&sandbox, &pki)?;
    let kube = write_kubeconfig(&sandbox, &pki, mock.port)?;
    let out = run_cluster_apply(&sandbox, &kube)?;
    let log_text = fs::read_to_string(&mock.log).unwrap_or_default();
    ensure!(
        out.status.code() == Some(0),
        format!(
            "stdout={} stderr={} server={log_text}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        )
    );
    let v: Value = serde_json::from_slice(&out.stdout)?;
    let cluster = v.key("action").key("cluster");
    ensure!(*cluster.key("skipped") == false, "cluster skipped");
    ensure!(*cluster.key("posted") == 1, "cluster posted count");
    let result = cluster.key("results").idx(0);
    ensure!(*result.key("kind") == "Pod", "result kind");
    ensure!(*result.key("name") == "web", "result name");
    ensure!(*result.key("status") == 201, "result status");
    Ok(())
}
