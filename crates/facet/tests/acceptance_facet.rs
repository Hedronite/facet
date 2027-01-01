//! End-to-end acceptance journeys for the `facet` binary.
//!
//! Every test drives the shipped binary through `std::process::Command` with
//! isolated machine/config stores in a temporary directory. Loopback mock
//! servers keep the journeys offline, and all assertions are root-safe.

use std::{
    fs,
    io::{self, Read, Write},
    net::{TcpListener, TcpStream},
    path::{Path, PathBuf},
    process::Command,
    thread::{self, JoinHandle},
};

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tempfile::TempDir;

/// JSON lookup helpers that yield null instead of panicking on a miss.
trait Json {
    fn key(&self, name: &str) -> &Value;
    fn idx(&self, index: usize) -> &Value;
}

impl Json for Value {
    fn key(&self, name: &str) -> &Value {
        self.get(name).unwrap_or(&Value::Null)
    }

    fn idx(&self, index: usize) -> &Value {
        self.get(index).unwrap_or(&Value::Null)
    }
}

/// An isolated `facet` command whose stores live under `root`.
fn facet(root: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_facet"));
    command
        .env("FACET_DATA_DIR", root.join("machine"))
        .env("FACET_CONFIG_DIR", root.join("config"))
        .env("HOME", root)
        .env_remove("FACET_ACTOR")
        .env_remove("FACET_SESSION")
        .env_remove("FACET_NO_RECORD")
        .env_remove("FACET_KUBECONFIG")
        .env_remove("FACET_KUBE_CONTEXT")
        .env_remove("FACET_HEDRON_DB")
        .env_remove("FACET_HEDRON_TOKEN")
        .env_remove("FACET_NO_SUBPROCESS")
        .env_remove("FACET_GIT")
        .env("FACET_GH", root.join("missing-gh"))
        .env("FACET_SECRET_KEY", "test-master-key")
        .env_remove("HERDR_WORKSPACE_ID")
        .env_remove("HERDR_TAB_ID")
        .env_remove("HERDR_PANE_ID")
        .current_dir(root);
    command
}

fn serve_sequence(bodies: &[Vec<u8>]) -> io::Result<(String, JoinHandle<Vec<Vec<u8>>>)> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let url = format!("http://{}", listener.local_addr()?);
    let bodies = bodies.to_vec();
    let handle = thread::spawn(move || serve_all(&listener, &bodies));
    Ok((url, handle))
}

fn serve_all(listener: &TcpListener, bodies: &[Vec<u8>]) -> Vec<Vec<u8>> {
    let mut requests = Vec::new();
    for body in bodies {
        let Ok((mut stream, _)) = listener.accept() else {
            break;
        };
        let request = read_request(&mut stream).unwrap_or_default();
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        );
        drop(stream.write_all(response.as_bytes()));
        drop(stream.write_all(body));
        requests.push(request);
    }
    requests
}

fn read_request(stream: &mut TcpStream) -> io::Result<Vec<u8>> {
    let mut buffer = Vec::new();
    let mut chunk = [0_u8; 8 * 1024];
    let header_end = loop {
        if let Some(position) = buffer.windows(4).position(|bytes| bytes == b"\r\n\r\n") {
            break position + 4;
        }
        read_chunk(stream, &mut buffer, &mut chunk)?;
    };
    let head = String::from_utf8_lossy(buffer.get(..header_end).unwrap_or_default()).into_owned();
    let length = head
        .lines()
        .filter_map(|line| line.split_once(':'))
        .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
        .and_then(|(_, value)| value.trim().parse::<usize>().ok())
        .unwrap_or(0);
    while buffer.len().saturating_sub(header_end) < length {
        read_chunk(stream, &mut buffer, &mut chunk)?;
    }
    let end = header_end
        .checked_add(length)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "body length overflow"))?;
    Ok(buffer.get(header_end..end).unwrap_or_default().to_vec())
}

fn read_chunk(
    stream: &mut TcpStream,
    buffer: &mut Vec<u8>,
    chunk: &mut [u8; 8 * 1024],
) -> io::Result<()> {
    let count = stream.read(chunk)?;
    if count == 0 {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "connection closed before request complete",
        ));
    }
    let bytes = chunk
        .get(..count)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "read overflow"))?;
    buffer.extend_from_slice(bytes);
    Ok(())
}

fn workspace_yaml(server_url: &str) -> String {
    format!(
        "opencollection: 1.0.0\ninfo: {{ name: Acceptance journey }}\nbundled: true\nconfig:\n  environments:\n    - name: local\n      variables:\n        - name: serverUrl\n          value: {server_url}\nitems:\n  - info: {{ name: Echo, type: http, seq: 1 }}\n    http:\n      method: POST\n      url: \"{{{{serverUrl}}}}/echo\"\n      body:\n        type: json\n        data: '{{\"source\":\"cli\"}}'\n"
    )
}

struct Fixture {
    dir: TempDir,
    workspace: PathBuf,
    server: JoinHandle<Vec<Vec<u8>>>,
}

impl Fixture {
    fn new() -> Result<Self, Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let bodies = vec![br#"{"users":[]}"#.to_vec(), br#"{"users":[]}"#.to_vec()];
        let (url, server) = serve_sequence(&bodies)?;
        let workspace = dir.path().join("workspace.yml");
        fs::write(&workspace, workspace_yaml(&url))?;
        Ok(Self {
            dir,
            workspace,
            server,
        })
    }

    fn root(&self) -> &Path {
        self.dir.path()
    }

    fn root_str(&self) -> &str {
        self.dir.path().to_str().unwrap_or("")
    }

    fn ws(&self) -> &str {
        self.workspace.to_str().unwrap_or("")
    }

    fn json(&self, arguments: &[&str]) -> Result<Value, Box<dyn std::error::Error>> {
        let output = facet(self.root()).args(arguments).arg("--json").output()?;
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

    fn run_local(&self) -> Result<Value, Box<dyn std::error::Error>> {
        self.json(&[
            "request",
            "run",
            self.ws(),
            "items/0",
            "--environment",
            "local",
        ])
    }

    fn history(&self) -> Result<Value, Box<dyn std::error::Error>> {
        self.json(&["history", self.root_str()])
    }

    fn replay(&self, run_id: &str) -> Result<Value, Box<dyn std::error::Error>> {
        self.json(&["replay", run_id, self.ws()])
    }

    fn diff(&self, first: &str, second: &str) -> Result<Value, Box<dyn std::error::Error>> {
        self.json(&["diff", first, second, self.ws()])
    }

    fn env_set_greeting(&self) -> Result<Value, Box<dyn std::error::Error>> {
        self.json(&[
            "env",
            "set",
            self.ws(),
            "--environment",
            "local",
            "--name",
            "greeting",
            "--value",
            "hello",
        ])
    }

    fn env_list(&self) -> Result<Value, Box<dyn std::error::Error>> {
        self.json(&["env", "list", self.ws(), "--environment", "local"])
    }

    fn finish(self) -> Result<Vec<Vec<u8>>, Box<dyn std::error::Error>> {
        self.server
            .join()
            .map_err(|error| format!("mock server panicked: {error:?}").into())
    }
}

#[test]
fn acceptance_version_human_and_json() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let human = facet(root).args(["--version"]).output().unwrap();
    assert!(human.status.success(), "exit {:?}", human.status.code());
    assert!(human.stderr.is_empty(), "version stderr should be empty");
    let text = String::from_utf8(human.stdout).unwrap();
    let prefix = format!("facet {} (probe ", env!("CARGO_PKG_VERSION"));
    assert!(text.starts_with(&prefix), "version line: {text:?}");
    assert!(text.ends_with(")\n"), "version line: {text:?}");
    let json_out = facet(root).args(["--version", "--json"]).output().unwrap();
    assert!(json_out.status.success());
    assert!(json_out.stderr.is_empty());
    let value: Value = serde_json::from_slice(&json_out.stdout).unwrap();
    assert_eq!(*value.key("name"), "facet");
    assert_eq!(*value.key("version"), env!("CARGO_PKG_VERSION"));
    assert_eq!(*value.key("schemaVersion"), 1);
    assert!(
        value
            .key("probeVersion")
            .as_str()
            .is_some_and(|version| !version.is_empty()),
        "probeVersion should be present: {value}"
    );
    let tui_help = facet(root).args(["tui", "--help"]).output().unwrap();
    assert!(tui_help.status.success(), "tui --help exits zero");
    let text = String::from_utf8(tui_help.stdout).unwrap();
    assert!(
        text.contains("Usage: facet tui"),
        "tui --help names the tui: {text:?}"
    );
    let tui_bad = facet(root).args(["tui", "--unknown"]).output().unwrap();
    assert_eq!(tui_bad.status.code(), Some(2), "tui rejects unknown args");
    let stderr = String::from_utf8(tui_bad.stderr).unwrap();
    assert!(
        stderr.contains("error[invalid_arguments]"),
        "tui writes invalid arguments to stderr: {stderr:?}"
    );
}

#[test]
fn acceptance_collection_run_record_history_diff_env_journey() {
    let fx = Fixture::new().unwrap();
    let run = fx.run_local().unwrap();
    assert_eq!(*run.key("response").key("status"), 200);
    assert_eq!(*run.key("lattice").key("recorded"), true);
    let run_id = run.key("lattice").key("runId").as_str().unwrap().to_owned();
    let history = fx.history().unwrap();
    assert_eq!(history.key("runs").as_array().unwrap().len(), 1);
    assert_eq!(*history.key("runs").idx(0).key("id"), run_id);
    let replayed = fx.replay(&run_id).unwrap();
    assert_eq!(*replayed.key("lattice").key("replayedFrom"), run_id);
    let replay_id = replayed
        .key("lattice")
        .key("runId")
        .as_str()
        .unwrap()
        .to_owned();
    let diff = fx.diff(&run_id, &replay_id).unwrap();
    assert_eq!(*diff.key("equal"), true);
    let set = fx.env_set_greeting().unwrap();
    assert_eq!(*set.key("entry").key("name"), "greeting");
    let listed = fx.env_list().unwrap();
    let entries = listed.key("entries").as_array().unwrap();
    assert_eq!(entries.len(), 1);
    let entry = entries.first().unwrap();
    assert_eq!(*entry.key("name"), "greeting");
    assert!(entry.get("value").is_none());
    let bodies = fx.finish().unwrap();
    assert_eq!(bodies.len(), 2);
    assert_eq!(
        bodies.first().unwrap().as_slice(),
        br#"{"source":"cli"}"#,
        "the mock server should see the rendered JSON body"
    );
}

const GITHUB_TOKEN_COLLECTION: &str = r#"opencollection: 1.0.0
info: { name: Acceptance github token }
bundled: true
items:
  - info: { name: Token, type: http, seq: 1 }
    http:
      method: GET
      url: https://api.github.com/user
      headers:
        - name: Authorization
          value: Bearer {{githubToken}}
"#;

const NON_GITHUB_TOKEN_COLLECTION: &str = r#"opencollection: 1.0.0
info: { name: Acceptance non-github token }
bundled: true
items:
  - info: { name: Elsewhere, type: http, seq: 1 }
    http:
      method: GET
      url: https://api.github.com.invalid/user
      headers:
        - name: Authorization
          value: Bearer {{githubToken}}
"#;

#[test]
fn acceptance_no_subprocess_refuses_github_token_request() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let workspace = root.join("github.yml");
    fs::write(&workspace, GITHUB_TOKEN_COLLECTION).unwrap();
    let ws = workspace.to_str().unwrap();
    let missing = root.join("missing-gh");
    let env_case = facet(root)
        .env("FACET_NO_SUBPROCESS", "1")
        .env("FACET_GH", &missing)
        .args(["request", "run", ws, "items/0", "--json"])
        .output()
        .unwrap();
    assert_eq!(env_case.status.code(), Some(5));
    let error: Value = serde_json::from_slice(&env_case.stdout).unwrap();
    assert_eq!(*error.key("error").key("category"), "subprocess_disabled");
    assert!(!String::from_utf8_lossy(&env_case.stderr).contains("token"));
    let flag_case = facet(root)
        .env("FACET_GH", &missing)
        .args(["request", "run", ws, "items/0", "--no-subprocess", "--json"])
        .output()
        .unwrap();
    assert_eq!(flag_case.status.code(), Some(5));
    let error: Value = serde_json::from_slice(&flag_case.stdout).unwrap();
    assert_eq!(*error.key("error").key("category"), "subprocess_disabled");
}

#[test]
fn acceptance_non_github_host_is_refused_before_gh_spawn() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let workspace = root.join("github.yml");
    fs::write(&workspace, NON_GITHUB_TOKEN_COLLECTION).unwrap();
    let ws = workspace.to_str().unwrap();
    let missing = root.join("missing-gh");
    let output = facet(root)
        .env("FACET_GH", &missing)
        .args(["request", "run", ws, "items/0", "--json"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(5));
    let error: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        *error.key("error").key("category"),
        "github_token_host_refused"
    );
    assert_eq!(
        *error.key("error").key("details").key("host"),
        "api.github.com.invalid"
    );
    assert!(
        !output.stderr.is_empty() || !output.stdout.is_empty(),
        "a refusal should be reported"
    );
}

const WORLD_SOURCE: &str = "{ world = 1 }";
const FROZEN_EXPORT_HASH: &str = "c59535830c90b27220168775e936398073c61a8e073df4af8f9ca52b212ccff7";

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn frozen_bundle(module_hash: &str) -> Value {
    json!({
        "schemaVersion": 1,
        "path": "world.ncl",
        "moduleHash": module_hash,
        "exportHash": FROZEN_EXPORT_HASH,
        "contractSet": "k8s-1.34-h3s-0.9.1",
        "varNames": [],
        "sourceSnapshot": {
            "entry": "world.ncl",
            "sources": { "world.ncl": WORLD_SOURCE }
        },
        "cluster": [{
            "apiVersion": "v1",
            "kind": "Pod",
            "metadata": {"name": "web"}
        }],
        "intent": [{
            "name": "test-docs-eod",
            "importance": 0.5,
            "spec": {
                "kind": "docs_eod",
                "date": "2026-09-12",
                "required_briefs": []
            }
        }],
        "calls": {"opencollection": "1.0.0"}
    })
}

fn frozen_fixture() -> Result<(TempDir, PathBuf), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let init = facet(dir.path()).args(["history", "--json"]).output()?;
    if !init.status.success() {
        return Err(format!("init store: {}", String::from_utf8_lossy(&init.stderr)).into());
    }
    let root = dir.path().to_path_buf();
    Ok((dir, root))
}

fn write_bundle(
    root: &Path,
    name: &str,
    module_hash: &str,
) -> Result<PathBuf, Box<dyn std::error::Error>> {
    let path = root.join(name);
    fs::write(&path, serde_json::to_vec(&frozen_bundle(module_hash))?)?;
    Ok(path)
}

#[test]
fn acceptance_apply_frozen_valid_bundle_is_recorded() {
    let (_dir, root) = frozen_fixture().unwrap();
    let root = root.as_path();
    let hash = sha256_hex(WORLD_SOURCE.as_bytes());
    let path = write_bundle(root, "bundle.json", &hash).unwrap();
    let out = facet(root)
        .args(["apply", "--frozen", path.to_str().unwrap(), "--json"])
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let value: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(*value.key("schemaVersion"), 1);
    assert_eq!(*value.key("path"), "world.ncl");
    assert_eq!(*value.key("action").key("cluster").key("skipped"), true);
    let history = facet(root)
        .args(["history", root.to_str().unwrap(), "--json"])
        .output()
        .unwrap();
    assert!(history.status.success());
    let rows: Value = serde_json::from_slice(&history.stdout).unwrap();
    assert_eq!(rows.key("runs").as_array().unwrap().len(), 1);
    assert_eq!(*rows.key("runs").idx(0).key("requestPath"), "ncl:apply");
}

#[test]
fn acceptance_apply_frozen_hash_mismatch_is_refused_without_row() {
    let (_dir, root) = frozen_fixture().unwrap();
    let root = root.as_path();
    let bad_hash = "0".repeat(64);
    let path = write_bundle(root, "bad.json", &bad_hash).unwrap();
    let refused = facet(root)
        .args(["apply", "--frozen", path.to_str().unwrap(), "--json"])
        .output()
        .unwrap();
    assert_eq!(refused.status.code(), Some(2));
    let error: Value = serde_json::from_slice(&refused.stdout).unwrap();
    assert_eq!(*error.key("error").key("category"), "invalid_arguments");
    let message = error
        .key("error")
        .key("message")
        .as_str()
        .unwrap_or_default();
    assert!(
        message.contains("moduleHash does not match"),
        "hash mismatch refusal: {error}"
    );
    let history = facet(root)
        .args(["history", root.to_str().unwrap(), "--json"])
        .output()
        .unwrap();
    assert!(history.status.success());
    let rows: Value = serde_json::from_slice(&history.stdout).unwrap();
    assert_eq!(
        rows.key("runs").as_array().unwrap().len(),
        0,
        "a refused bundle records no row"
    );
}
