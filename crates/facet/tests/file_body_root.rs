//! P1b G2 / H7: a file body or multipart file part is sent only from inside
//! the collection root.
//!
//! Each refusal (`..`, absolute outside, a symlink out, a multipart part
//! out, a missing file, no root) exits 5 with `file_body_outside_root`
//! before anything is sent: a loopback mock sees no connection, and no
//! output names the path. This holds on `request run`, `--dry-run`,
//! `replay` and MCP; the TUI is frontend's test. The inside cases
//! (relative, absolute, a symlink in) send exactly the file's bytes.
//! `--allow-file-outside-root` lets an outside file through on run and
//! replay; MCP has no way to ask for it.
//!
//! These drive the shipped binary and touch no network. Every value below
//! is a canary, not a credential.

#![cfg(unix)]

#[path = "common/json_key.rs"]
mod json_key;
#[path = "common/sandbox.rs"]
mod sandbox;

use std::{
    fs,
    io::{ErrorKind, Read, Write},
    net::TcpListener,
    path::{Path, PathBuf},
    process::{Output, Stdio},
    thread::{self, JoinHandle},
    time::Duration,
};

use json_key::JsonKey;
use sandbox::Sandbox;
use serde_json::{Value, json};

const INSIDE: &[u8] = b"h7-inside-bytes";
const OUTSIDE: &[u8] = b"h7-outside-bytes";
const REFUSED_EXIT: i32 = 5;
/// Strings that would mean a path leaked into output.
const LEAKS: [&str; 5] = ["out.bin", "nope.bin", "link-out", "../", "h7-outside-bytes"];

/// Selector, file body YAML. `__OUT__` and `__IN__` become absolute paths.
const ITEMS: [(&str, &str); 9] = [
    ("relative inside", "file: in.bin"),
    ("absolute inside", "file: __IN__"),
    ("symlink in", "file: link-in"),
    ("dotdot out", "file: ../out.bin"),
    ("absolute out", "file: __OUT__"),
    ("symlink out", "file: link-out"),
    ("multipart out", "multipart: ../out.bin"),
    ("missing", "file: nope.bin"),
    ("multipart in", "multipart: in.bin"),
];

/// `<sandbox>/col/` holds the collection, `in.bin`, `link-in -> in.bin` and
/// `link-out -> ../out.bin`; `<sandbox>/out.bin` is outside the root.
struct Fx {
    sandbox: Sandbox,
    collection: PathBuf,
}

impl Fx {
    fn new() -> std::io::Result<Self> {
        let sandbox = Sandbox::new()?;
        let col = sandbox.root().join("col");
        fs::create_dir(&col)?;
        fs::write(col.join("in.bin"), INSIDE)?;
        fs::write(sandbox.root().join("out.bin"), OUTSIDE)?;
        std::os::unix::fs::symlink("in.bin", col.join("link-in"))?;
        std::os::unix::fs::symlink("../out.bin", col.join("link-out"))?;
        let collection = col.join("collection.yml");
        Ok(Self {
            sandbox,
            collection,
        })
    }

    fn ws(&self) -> &str {
        self.collection.to_str().unwrap_or("")
    }

    /// Writes the collection with every item pointing at `url`, and with
    /// item `swap` (if any) reading `swap_body` instead.
    fn write(&self, url: &str, swap: Option<(usize, &str)>) -> std::io::Result<String> {
        let source = collection_yaml(self.sandbox.root(), url, swap);
        fs::write(&self.collection, &source)?;
        Ok(source)
    }

    fn facet(&self, arguments: &[&str]) -> std::io::Result<Output> {
        self.sandbox.facet().args(arguments).arg("--json").output()
    }
}

fn collection_yaml(root: &Path, url: &str, swap: Option<(usize, &str)>) -> String {
    let inside = root.join("col/in.bin").to_string_lossy().into_owned();
    let outside = root.join("out.bin").to_string_lossy().into_owned();
    let mut source = String::from(
        "opencollection: 1.0.0\ninfo: { name: H7 file root }\nbundled: true\nitems:\n",
    );
    for (index, (name, body)) in ITEMS.iter().enumerate() {
        let body = match swap {
            Some((swapped, replacement)) if swapped == index => replacement,
            _ => body,
        };
        let body = body.replace("__IN__", &inside).replace("__OUT__", &outside);
        let yaml = match body.split_once(": ") {
            Some(("file", path)) => format!(
                "      body:\n        type: file\n        data:\n          - filePath: \"{path}\"\n            contentType: application/octet-stream\n            selected: true\n"
            ),
            Some(("multipart", path)) => format!(
                "      body:\n        type: multipart-form\n        data:\n          - name: upload\n            type: file\n            value: \"{path}\"\n"
            ),
            _ => String::new(),
        };
        source.push_str(&format!(
            "  - info: {{ name: {name}, type: http, seq: {} }}\n    http:\n      method: POST\n      url: {url}/h7\n{yaml}",
            index + 1
        ));
    }
    source
}

/// A loopback listener. [`Mock::serve`] answers one request and returns its
/// body; [`Mock::untouched`] proves nothing connected.
struct Mock {
    listener: TcpListener,
    url: String,
}

impl Mock {
    fn new() -> std::io::Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let url = format!("http://{}", listener.local_addr()?);
        Ok(Self { listener, url })
    }

    fn serve(&self) -> JoinHandle<Vec<u8>> {
        let Ok(listener) = self.listener.try_clone() else {
            return thread::spawn(Vec::new);
        };
        thread::spawn(move || {
            let Ok((mut stream, _)) = listener.accept() else {
                return Vec::new();
            };
            drop(stream.set_read_timeout(Some(Duration::from_secs(10))));
            let body = read_body(&mut stream).unwrap_or_default();
            drop(
                stream.write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}",
                ),
            );
            body
        })
    }

    fn untouched(&self, what: &str) -> Result<(), String> {
        self.listener
            .set_nonblocking(true)
            .map_err(|error| format!("{what}: nonblocking failed: {error}"))?;
        let result = match self.listener.accept() {
            Err(error) if error.kind() == ErrorKind::WouldBlock => Ok(()),
            Ok(_) => Err(format!("{what}: the mock received a connection")),
            Err(error) => Err(format!("{what}: accept failed: {error}")),
        };
        drop(self.listener.set_nonblocking(false));
        result
    }
}

/// The request body, by `Content-Length` or chunked transfer encoding.
fn read_body(stream: &mut impl Read) -> std::io::Result<Vec<u8>> {
    let mut data = Vec::new();
    let mut buffer = [0_u8; 8 * 1024];
    let header_end = read_head_end(stream, &mut data, &mut buffer)?;
    let head =
        String::from_utf8_lossy(data.get(..header_end).unwrap_or_default()).to_ascii_lowercase();
    let rest = data.get(header_end..).unwrap_or_default().to_vec();
    if head.contains("transfer-encoding: chunked") {
        return read_chunked(stream, rest, &mut buffer);
    }
    let length = head
        .lines()
        .filter_map(|line| line.split_once(':'))
        .find(|(name, _)| name.trim() == "content-length")
        .and_then(|(_, value)| value.trim().parse::<usize>().ok())
        .unwrap_or(0);
    read_exact_length(stream, rest, length, &mut buffer)
}

fn read_head_end(
    stream: &mut impl Read,
    data: &mut Vec<u8>,
    buffer: &mut [u8; 8 * 1024],
) -> std::io::Result<usize> {
    loop {
        if let Some(position) = data.windows(4).position(|bytes| bytes == b"\r\n\r\n") {
            return Ok(position + 4);
        }
        let count = stream.read(buffer)?;
        if count == 0 {
            return Err(std::io::Error::new(
                ErrorKind::UnexpectedEof,
                "connection closed before headers",
            ));
        }
        let chunk = buffer
            .get(..count)
            .ok_or_else(|| std::io::Error::new(ErrorKind::InvalidData, "read overflow"))?;
        data.extend_from_slice(chunk);
    }
}

fn read_chunked(
    stream: &mut impl Read,
    mut rest: Vec<u8>,
    buffer: &mut [u8; 8 * 1024],
) -> std::io::Result<Vec<u8>> {
    while !rest.ends_with(b"0\r\n\r\n") {
        let count = stream.read(buffer)?;
        if count == 0 {
            return Err(std::io::Error::new(
                ErrorKind::UnexpectedEof,
                "connection closed inside a chunked body",
            ));
        }
        let chunk = buffer
            .get(..count)
            .ok_or_else(|| std::io::Error::new(ErrorKind::InvalidData, "read overflow"))?;
        rest.extend_from_slice(chunk);
    }
    decode_chunked(&rest)
}

fn decode_chunked(rest: &[u8]) -> std::io::Result<Vec<u8>> {
    let mut body = Vec::new();
    let mut cursor = rest;
    loop {
        let Some(line_end) = cursor.windows(2).position(|bytes| bytes == b"\r\n") else {
            return Err(std::io::Error::new(
                ErrorKind::InvalidData,
                "missing chunk size line",
            ));
        };
        let size_text =
            String::from_utf8_lossy(cursor.get(..line_end).unwrap_or_default()).into_owned();
        let size =
            usize::from_str_radix(size_text.split(';').next().unwrap_or_default().trim(), 16)
                .map_err(|error| std::io::Error::new(ErrorKind::InvalidData, error))?;
        cursor = cursor
            .get(line_end + 2..)
            .ok_or_else(|| std::io::Error::new(ErrorKind::InvalidData, "short chunk header"))?;
        if size == 0 {
            return Ok(body);
        }
        let chunk = cursor
            .get(..size)
            .ok_or_else(|| std::io::Error::new(ErrorKind::InvalidData, "short chunk"))?;
        body.extend_from_slice(chunk);
        cursor = cursor
            .get(size + 2..)
            .ok_or_else(|| std::io::Error::new(ErrorKind::InvalidData, "short chunk tail"))?;
    }
}

fn read_exact_length(
    stream: &mut impl Read,
    mut rest: Vec<u8>,
    length: usize,
    buffer: &mut [u8; 8 * 1024],
) -> std::io::Result<Vec<u8>> {
    while rest.len() < length {
        let count = stream.read(buffer)?;
        if count == 0 {
            return Err(std::io::Error::new(
                ErrorKind::UnexpectedEof,
                "connection closed inside a body",
            ));
        }
        let chunk = buffer
            .get(..count)
            .ok_or_else(|| std::io::Error::new(ErrorKind::InvalidData, "read overflow"))?;
        rest.extend_from_slice(chunk);
    }
    rest.truncate(length);
    Ok(rest)
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack
        .windows(needle.len())
        .any(|window| window == needle)
}

/// Exit 5, `file_body_outside_root` for `selector` with `reason`, and no
/// path or outside byte anywhere in the output.
fn assert_refused(
    what: &str,
    output: &Output,
    selector: &str,
    reason: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    if output.status.code() != Some(REFUSED_EXIT) {
        return Err(format!(
            "{what}: exit {:?}, expected {REFUSED_EXIT}",
            output.status.code()
        )
        .into());
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let envelope: Value = serde_json::from_str(&stdout)
        .map_err(|error| format!("{what}: stdout is not JSON: {error}"))?;
    let error = envelope.key("error");
    if *error.key("category") != "file_body_outside_root" {
        return Err(format!("{what}: category {}", error.key("category")).into());
    }
    if *error.key("details").key("request") != selector {
        return Err(format!(
            "{what}: request detail {}, expected {selector}",
            error.key("details").key("request")
        )
        .into());
    }
    if *error.key("details").key("reason") != reason {
        return Err(format!(
            "{what}: reason detail {}, expected {reason}",
            error.key("details").key("reason")
        )
        .into());
    }
    assert_no_leak(what, &format!("{stdout}{stderr}"))?;
    Ok(())
}

fn assert_no_leak(what: &str, text: &str) -> Result<(), String> {
    for leak in LEAKS {
        if text.contains(leak) {
            return Err(format!("{what}: output names {leak}"));
        }
    }
    if text.contains("/col/") {
        return Err(format!("{what}: output names the root"));
    }
    Ok(())
}

const REFUSALS: [(usize, &str); 5] = [
    (3, "outside_root"),
    (4, "outside_root"),
    (5, "outside_root"),
    (6, "outside_root"),
    (7, "missing"),
];

#[test]
fn refusals_send_nothing_and_name_no_path_on_run_and_dry_run() {
    let fx = Fx::new().unwrap();
    let mock = Mock::new().unwrap();
    fx.write(&mock.url, None).unwrap();
    for (index, reason) in REFUSALS {
        let selector = format!("items/{index}");
        let what = ITEMS.get(index).unwrap().0;
        let run = fx
            .facet(&["request", "run", fx.ws(), &selector, "--no-record"])
            .unwrap();
        assert_refused(what, &run, &selector, reason).unwrap();
        let dry = fx
            .facet(&["request", "run", fx.ws(), &selector, "--dry-run"])
            .unwrap();
        assert_refused(&format!("{what} --dry-run"), &dry, &selector, reason).unwrap();
        mock.untouched(what).unwrap();
    }
}

#[test]
fn inside_files_send_their_exact_bytes() {
    let fx = Fx::new().unwrap();
    let mock = Mock::new().unwrap();
    fx.write(&mock.url, None).unwrap();
    for index in [0, 1, 2] {
        let server = mock.serve();
        let run = fx
            .facet(&["request", "run", fx.ws(), &format!("items/{index}")])
            .unwrap();
        let what = ITEMS.get(index).unwrap().0;
        assert!(
            run.status.success(),
            "{what}: {}",
            String::from_utf8_lossy(&run.stdout)
        );
        assert_eq!(server.join().unwrap(), INSIDE, "{what}: bytes differ");
    }
    mock.untouched("inside").unwrap();
}

#[test]
fn multipart_inside_is_sent_and_dry_runs_send_nothing() {
    let fx = Fx::new().unwrap();
    let mock = Mock::new().unwrap();
    fx.write(&mock.url, None).unwrap();
    let server = mock.serve();
    let run = fx
        .facet(&["request", "run", fx.ws(), "items/8", "--no-record"])
        .unwrap();
    assert!(run.status.success(), "multipart in");
    let body = server.join().unwrap();
    assert!(contains(&body, INSIDE), "multipart in: file bytes missing");
    assert!(!contains(&body, OUTSIDE));
    for index in [0, 1, 2, 8] {
        let dry = fx
            .facet(&[
                "request",
                "run",
                fx.ws(),
                &format!("items/{index}"),
                "--dry-run",
            ])
            .unwrap();
        assert!(
            dry.status.success(),
            "{} --dry-run",
            ITEMS.get(index).unwrap().0
        );
    }
    mock.untouched("dry runs").unwrap();
}

#[test]
fn no_root_is_refused_and_the_flag_lets_an_absolute_file_through() {
    let fx = Fx::new().unwrap();
    let mock = Mock::new().unwrap();
    let source = collection_yaml(fx.sandbox.root(), &mock.url, None);
    let stdin_run = |extra: &[&str]| {
        let mut child = fx
            .sandbox
            .facet()
            .args(["request", "run", "-"])
            .args(extra)
            .arg("--json")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(source.as_bytes())
            .unwrap();
        child.wait_with_output().unwrap()
    };
    for (selector, what) in [("items/0", "stdin relative"), ("items/1", "stdin absolute")] {
        let run = stdin_run(&[selector]);
        assert_refused(what, &run, selector, "no_base").unwrap();
        let dry = stdin_run(&[selector, "--dry-run"]);
        assert_refused(what, &dry, selector, "no_base").unwrap();
    }
    mock.untouched("no root").unwrap();

    // The flag: with no root an absolute path goes through, canonicalized.
    let server = mock.serve();
    let run = stdin_run(&["items/4", "--allow-file-outside-root"]);
    assert!(run.status.success(), "flag with no root");
    assert_eq!(server.join().unwrap(), OUTSIDE);
}

#[test]
fn the_flag_lets_an_outside_file_through_on_run() {
    let fx = Fx::new().unwrap();
    let mock = Mock::new().unwrap();
    fx.write(&mock.url, None).unwrap();
    for index in [3, 4, 5] {
        let server = mock.serve();
        let run = fx
            .facet(&[
                "request",
                "run",
                fx.ws(),
                &format!("items/{index}"),
                "--allow-file-outside-root",
                "--no-record",
            ])
            .unwrap();
        let what = ITEMS.get(index).unwrap().0;
        assert!(run.status.success(), "{what} with the flag");
        assert_eq!(server.join().unwrap(), OUTSIDE, "{what}: bytes differ");
    }
    let server = mock.serve();
    let run = fx
        .facet(&[
            "request",
            "run",
            fx.ws(),
            "items/6",
            "--allow-file-outside-root",
            "--no-record",
        ])
        .unwrap();
    assert!(run.status.success(), "multipart out with the flag");
    assert!(contains(&server.join().unwrap(), OUTSIDE));
    mock.untouched("outside with flag").unwrap();
}

#[test]
fn the_flag_never_lets_a_missing_file_through() {
    let fx = Fx::new().unwrap();
    let mock = Mock::new().unwrap();
    fx.write(&mock.url, None).unwrap();
    let run = fx
        .facet(&[
            "request",
            "run",
            fx.ws(),
            "items/7",
            "--allow-file-outside-root",
        ])
        .unwrap();
    assert_refused("missing with the flag", &run, "items/7", "missing").unwrap();
    mock.untouched("missing with the flag").unwrap();
}

fn record_inside_item(fx: &Fx, mock: &Mock) -> Result<String, Box<dyn std::error::Error>> {
    let server = mock.serve();
    let run = fx.facet(&["request", "run", fx.ws(), "items/0"])?;
    if !run.status.success() {
        return Err("record failed".into());
    }
    if server
        .join()
        .map_err(|error| format!("mock server panicked: {error:?}"))?
        != INSIDE
    {
        return Err("recorded bytes differ".into());
    }
    let recorded: Value = serde_json::from_slice(&run.stdout)?;
    let id = recorded
        .key("lattice")
        .key("runId")
        .as_str()
        .ok_or("recorded run id")?;
    Ok(id.to_owned())
}

const REPLAY_REFUSALS: [(&str, &str); 5] = [
    ("file: ../out.bin", "outside_root"),
    ("file: __OUT__", "outside_root"),
    ("file: link-out", "outside_root"),
    ("multipart: ../out.bin", "outside_root"),
    ("file: nope.bin", "missing"),
];

#[test]
fn replay_refuses_an_outside_file() {
    let fx = Fx::new().unwrap();
    let mock = Mock::new().unwrap();
    fx.write(&mock.url, None).unwrap();
    let id = record_inside_item(&fx, &mock).unwrap();
    // Positive control: the unchanged YAML replays and sends the same bytes.
    let server = mock.serve();
    let replay = fx.facet(&["replay", &id, fx.ws(), "--no-record"]).unwrap();
    assert!(replay.status.success(), "control replay");
    assert_eq!(server.join().unwrap(), INSIDE);
    // The current YAML now reads each outside case for that item.
    for (body, reason) in REPLAY_REFUSALS {
        fx.write(&mock.url, Some((0, body))).unwrap();
        let replay = fx.facet(&["replay", &id, fx.ws(), "--no-record"]).unwrap();
        assert_refused(&format!("replay {body}"), &replay, "items/0", reason).unwrap();
        let envelope: Value = serde_json::from_slice(&replay.stdout).unwrap();
        assert_eq!(
            *envelope.key("error").key("details").key("replayedFrom"),
            id.as_str()
        );
        mock.untouched(body).unwrap();
    }
}

#[test]
fn replay_flag_allows_outside_file() {
    let fx = Fx::new().unwrap();
    let mock = Mock::new().unwrap();
    fx.write(&mock.url, None).unwrap();
    let id = record_inside_item(&fx, &mock).unwrap();
    fx.write(&mock.url, Some((0, "file: ../out.bin"))).unwrap();
    let server = mock.serve();
    let replay = fx
        .facet(&[
            "replay",
            &id,
            fx.ws(),
            "--allow-file-outside-root",
            "--no-record",
        ])
        .unwrap();
    assert!(replay.status.success(), "replay with the flag");
    assert_eq!(server.join().unwrap(), OUTSIDE);
}

/// `facet mcp`, fed `calls` as `tools/call` after the handshake; returns
/// each call's `(structuredContent, isError)` and the raw stdout.
type McpOutcome = (Vec<(Value, bool)>, String);

fn mcp_input(calls: &[Value]) -> Vec<Value> {
    let mut input = vec![
        json!({ "jsonrpc": "2.0", "id": 0, "method": "initialize", "params": {
            "protocolVersion": "2025-06-18", "capabilities": {},
            "clientInfo": { "name": "h7", "version": "0" } } }),
        json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
    ];
    for (index, call) in calls.iter().enumerate() {
        input.push(
            json!({ "jsonrpc": "2.0", "id": index + 1, "method": "tools/call", "params": call }),
        );
    }
    input
}

fn mcp(fx: &Fx, calls: &[Value]) -> Result<McpOutcome, Box<dyn std::error::Error>> {
    let mut child = fx
        .sandbox
        .facet()
        .arg("mcp")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let input = mcp_input(calls);
    let mut stdin = child.stdin.take().ok_or("mcp stdin missing")?;
    for message in &input {
        writeln!(stdin, "{message}")?;
    }
    drop(stdin);
    let output = child.wait_with_output()?;
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let mut results = vec![(Value::Null, false); calls.len()];
    for line in stdout.lines() {
        let response: Value = serde_json::from_str(line)?;
        let Some(id) = response.key("id").as_u64().filter(|id| *id > 0) else {
            continue;
        };
        let index = usize::try_from(id)?.checked_sub(1).ok_or("zero id")?;
        let slot = results
            .get_mut(index)
            .ok_or("response index out of range")?;
        *slot = match response.get("result") {
            Some(result) => (
                result.key("structuredContent").clone(),
                result.key("isError") == true,
            ),
            // A JSON-RPC error is a refusal too.
            None => (response.key("error").clone(), true),
        };
    }
    Ok((results, stdout))
}

fn outside_mcp_calls(fx: &Fx) -> Vec<Value> {
    let mut calls = Vec::new();
    for (index, _) in REFUSALS {
        calls.push(json!({ "name": "request_run",
            "arguments": { "path": fx.ws(), "selector": format!("items/{index}") } }));
    }
    // An outside-root argument is not a way in.
    calls.push(json!({ "name": "request_run",
        "arguments": { "path": fx.ws(), "selector": "items/3",
            "allowFileOutsideRoot": true } }));
    calls
}

#[test]
fn mcp_sends_inside_file() {
    let fx = Fx::new().unwrap();
    let mock = Mock::new().unwrap();
    fx.write(&mock.url, None).unwrap();
    let server = mock.serve();
    let (results, _) = mcp(
        &fx,
        &[json!({ "name": "request_run",
            "arguments": { "path": fx.ws(), "selector": "items/0", "noRecord": true } })],
    )
    .unwrap();
    assert!(
        !results.first().unwrap().1,
        "mcp inside: {}",
        results.first().unwrap().0
    );
    assert_eq!(server.join().unwrap(), INSIDE);
    mock.untouched("mcp inside").unwrap();
}

#[test]
fn mcp_refuses_outside_files_with_no_way_to_allow_them() {
    let fx = Fx::new().unwrap();
    let mock = Mock::new().unwrap();
    fx.write(&mock.url, None).unwrap();
    let calls = outside_mcp_calls(&fx);
    let (results, stdout) = mcp(&fx, &calls).unwrap();
    for (position, (index, reason)) in REFUSALS.iter().enumerate() {
        let (document, is_error) = results.get(position).unwrap();
        let what = ITEMS.get(*index).unwrap().0;
        assert!(is_error, "mcp {what}: {document}");
        assert_eq!(
            *document.key("error").key("category"),
            "file_body_outside_root",
            "mcp {what}"
        );
        assert_eq!(
            *document.key("error").key("details").key("reason"),
            *reason,
            "mcp {what}"
        );
    }
    assert!(
        results.get(REFUSALS.len()).unwrap().1,
        "mcp allowFileOutsideRoot was honoured"
    );
    assert_no_leak("mcp", &stdout).unwrap();
    mock.untouched("mcp").unwrap();
}

#[test]
fn mcp_replay_refuses_an_outside_file() {
    let fx = Fx::new().unwrap();
    let mock = Mock::new().unwrap();
    fx.write(&mock.url, None).unwrap();
    let server = mock.serve();
    let run = fx.facet(&["request", "run", fx.ws(), "items/0"]).unwrap();
    assert!(run.status.success(), "record");
    assert_eq!(server.join().unwrap(), INSIDE);
    let recorded: Value = serde_json::from_slice(&run.stdout).unwrap();
    let id = recorded
        .key("lattice")
        .key("runId")
        .as_str()
        .unwrap()
        .to_owned();

    fx.write(&mock.url, Some((0, "file: ../out.bin"))).unwrap();
    let (results, stdout) = mcp(
        &fx,
        &[json!({ "name": "run_replay",
            "arguments": { "id": id, "path": fx.ws(), "noRecord": true } })],
    )
    .unwrap();
    let (document, is_error) = results.first().unwrap();
    assert!(is_error, "mcp replay: {document}");
    assert_eq!(
        *document.key("error").key("category"),
        "file_body_outside_root"
    );
    assert_no_leak("mcp replay", &stdout).unwrap();
    mock.untouched("mcp replay").unwrap();
}
