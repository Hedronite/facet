//! End-to-end acceptance journeys for the `probe` binary.

use std::{
    fs,
    io::{self, Read, Write},
    net::TcpListener,
    path::PathBuf,
    process::Command,
    thread::{self, JoinHandle},
    time::{SystemTime, UNIX_EPOCH},
};

use serde_json::Value;

fn probe() -> Command {
    Command::new(env!("CARGO_BIN_EXE_probe"))
}

fn fixture(path: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/opencollection")
        .join(path)
}

fn postman_fixture(path: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/postman")
        .join(path)
}

fn temporary_path(suffix: &str) -> PathBuf {
    let unique = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_nanos());
    std::env::temp_dir().join(format!(
        "probe-cli-acceptance-{}-{unique}-{suffix}",
        std::process::id()
    ))
}

fn at(value: &Value, path: &[&str]) -> Value {
    let mut current = value;
    for key in path {
        let next = match key.parse::<usize>() {
            Ok(index) => current.get(index),
            Err(_) => current.get(*key),
        };
        let Some(next) = next else {
            return Value::Null;
        };
        current = next;
    }
    current.clone()
}

fn run_json(arguments: &[&str]) -> Value {
    let Ok(output) = probe().args(arguments).arg("--json").output() else {
        return Value::Null;
    };
    assert!(
        output.status.success(),
        "{}: {}",
        arguments.join(" "),
        String::from_utf8_lossy(&output.stdout)
    );
    assert!(output.stderr.is_empty(), "stderr should be empty");
    serde_json::from_slice(&output.stdout).unwrap_or(Value::Null)
}

fn serve_once(
    body: Vec<u8>,
    content_type: &str,
) -> io::Result<(String, JoinHandle<io::Result<()>>)> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let address = listener.local_addr()?;
    let content_type = content_type.to_owned();
    let handle = thread::spawn(move || {
        let (mut stream, _) = listener.accept()?;
        let mut buffer = [0_u8; 1024];
        let read = stream.read(&mut buffer)?;
        if read == 0 {
            return Err(io::Error::other("connection closed before request"));
        }
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        );
        stream.write_all(response.as_bytes())?;
        stream.write_all(&body)?;
        Ok(())
    });
    Ok((format!("http://{address}"), handle))
}

#[test]
fn acceptance_collection_create_validate_and_inspect_journey() {
    let path = temporary_path("created.yml");
    let path_text = path.to_str().unwrap();
    let created = run_json(&["collection", "create", path_text, "--name", "Pet Store"]);
    assert_eq!(at(&created, &["created"]), true);
    assert_eq!(at(&created, &["collection", "name"]), "Pet Store");
    assert_eq!(at(&created, &["counts", "requests"]), 0);
    assert!(path.is_file());

    let validated = run_json(&["collection", "validate", path_text]);
    assert_eq!(at(&validated, &["valid"]), true);
    assert_eq!(at(&validated, &["collection", "name"]), "Pet Store");

    let inspected = run_json(&[
        "request",
        "get",
        fixture("phase4-environments.yml").to_str().unwrap(),
        "items/0",
        "--environment",
        "development",
    ]);
    assert_eq!(at(&inspected, &["method"]), "GET");
    assert_eq!(at(&inspected, &["name"]), "Resolved users");
    assert_eq!(
        at(&inspected, &["headers", "0", "value"]),
        "Bearer development-token"
    );
    fs::remove_file(path).unwrap();
}

#[test]
fn acceptance_environment_and_request_inspection_journey() {
    let workspace = temporary_path("env-journey.yml");
    fs::copy(fixture("phase4-environments.yml"), &workspace).unwrap();
    let workspace_text = workspace.to_str().unwrap();
    let set = run_json(&[
        "environment",
        "set",
        workspace_text,
        "--environment",
        "development",
        "--name",
        "token",
        "--value",
        "rotated",
    ]);
    assert_eq!(at(&set, &["operation"]), "set");
    assert_eq!(at(&set, &["value"]), "rotated");
    let resolved = run_json(&[
        "request",
        "get",
        workspace_text,
        "items/0",
        "--environment",
        "development",
    ]);
    assert_eq!(at(&resolved, &["url"]), "https://dev.example.com/au/users");
    assert_eq!(at(&resolved, &["headers", "0", "value"]), "Bearer rotated");
    fs::remove_file(workspace).unwrap();
}

#[test]
fn acceptance_request_run_loopback_journey() {
    let (server_url, server) =
        serve_once(b"{\"result\":\"ok\"}".to_vec(), "application/json").unwrap();
    let source = fs::read_to_string(fixture("phase5-http.yml")).unwrap();
    let workspace = temporary_path("run-journey.yml");
    fs::write(&workspace, source.replace("__SERVER_URL__", &server_url)).unwrap();
    let output = run_json(&[
        "request",
        "run",
        workspace.to_str().unwrap(),
        "items/0",
        "--environment",
        "local",
    ]);
    assert_eq!(at(&output, &["request", "method"]), "POST");
    assert_eq!(at(&output, &["response", "status"]), 200);
    assert_eq!(
        at(&output, &["response", "body", "content"]),
        "{\"result\":\"ok\"}"
    );
    server.join().unwrap().unwrap();
    fs::remove_file(workspace).unwrap();
}

#[test]
fn acceptance_import_journey() {
    let destination = temporary_path("import-journey.yml");
    let destination_text = destination.to_str().unwrap();
    let imported = run_json(&[
        "collection",
        "import",
        "postman",
        postman_fixture("collection-v2.json").to_str().unwrap(),
        destination_text,
    ]);
    assert_eq!(at(&imported, &["imported"]), true);
    assert_eq!(at(&imported, &["partial"]), false);
    assert!(destination.is_file());

    let lossy = probe()
        .args(["collection", "import", "postman"])
        .arg(postman_fixture("collection-lossy.json"))
        .arg(temporary_path("lossy.yml"))
        .args(["--json"])
        .output()
        .unwrap();
    assert_eq!(lossy.status.code(), Some(8));
    let lossy_json: Value = serde_json::from_slice(&lossy.stdout).unwrap();
    assert_eq!(
        at(&lossy_json, &["error", "category"]),
        "unsupported_import"
    );
    fs::remove_file(destination).unwrap();
}

#[test]
fn acceptance_error_exit_codes_journey() {
    let invalid = probe().args(["unknown", "--json"]).output().unwrap();
    assert_eq!(invalid.status.code(), Some(2));
    let missing = probe()
        .args([
            "collection",
            "validate",
            "/nonexistent/probe-acceptance.yml",
            "--json",
        ])
        .output()
        .unwrap();
    assert_eq!(missing.status.code(), Some(3));
    let not_found = probe()
        .args(["request", "get"])
        .arg(fixture("unbundled"))
        .args(["missing.yml", "--json"])
        .output()
        .unwrap();
    assert_eq!(not_found.status.code(), Some(4));
}
