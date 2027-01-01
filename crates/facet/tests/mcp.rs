//! `facet mcp` through the binary: JSON-RPC over stdio, every tool result
//! the same `schemaVersion: 1` document the CLI prints, errors the same
//! envelope, and the secret-argument refusal.

#[path = "common/fixture.rs"]
mod fixture;
#[path = "common/golden.rs"]
mod golden;
#[path = "common/json_idx.rs"]
mod json_idx;
#[path = "common/json_key.rs"]
mod json_key;
#[path = "common/sandbox.rs"]
mod sandbox;
#[path = "common/sandbox_secret.rs"]
mod sandbox_secret;
#[path = "common/sandbox_secret_set.rs"]
mod sandbox_secret_set;
#[path = "common/sandbox_workspace.rs"]
mod sandbox_workspace;
#[path = "common/serve_again.rs"]
mod serve_again;
#[path = "common/serve_once.rs"]
mod serve_once;

use std::{
    io::{BufRead, BufReader, Write},
    process::{Child, ChildStdin, ChildStdout, Stdio},
};

use golden::assert_golden;
use json_idx::JsonIdx;
use json_key::JsonKey;
use sandbox::Sandbox;
use serde_json::{Value, json};
use serve_again::serve_again;
use serve_once::serve_once;

const ECHO_BODY: &[u8] = br#"{"users":[]}"#;

struct Mcp {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    next_id: u64,
}

impl Mcp {
    fn start(sandbox: &Sandbox, env: &[(&str, &str)]) -> Result<Self, Box<dyn std::error::Error>> {
        let mut command = sandbox.facet();
        for (name, value) in env {
            command.env(name, value);
        }
        let mut child = command
            .arg("mcp")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let Some(stdin) = child.stdin.take() else {
            return Err("mcp stdin missing".into());
        };
        let Some(stdout) = child.stdout.take() else {
            return Err("mcp stdout missing".into());
        };
        Ok(Self {
            child,
            stdin,
            stdout: BufReader::new(stdout),
            next_id: 1,
        })
    }

    fn send(&mut self, message: &Value) -> Result<(), Box<dyn std::error::Error>> {
        let mut text = message.to_string();
        text.push('\n');
        self.stdin.write_all(text.as_bytes())?;
        self.stdin.flush()?;
        Ok(())
    }

    fn receive(&mut self) -> Result<Value, Box<dyn std::error::Error>> {
        let mut line = String::new();
        let read = self.stdout.read_line(&mut line)?;
        if read == 0 {
            return Err("server closed stdout".into());
        }
        Ok(serde_json::from_str(&line)?)
    }

    fn request(
        &mut self,
        method: &str,
        params: &Value,
    ) -> Result<Value, Box<dyn std::error::Error>> {
        let id = self.next_id;
        self.next_id += 1;
        self.send(&json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }))?;
        let response = self.receive()?;
        if response.key("id") != id {
            return Err(format!("response id mismatch: {response}").into());
        }
        Ok(response)
    }

    /// Calls a tool and returns `(structuredContent, isError)`.
    fn call(
        &mut self,
        name: &str,
        arguments: &Value,
    ) -> Result<(Value, bool), Box<dyn std::error::Error>> {
        let response = self.request(
            "tools/call",
            &json!({ "name": name, "arguments": arguments }),
        )?;
        let result = response.key("result");
        if !result.is_object() {
            return Err(format!("expected a result: {response}").into());
        }
        let text = result
            .key("content")
            .idx(0)
            .key("text")
            .as_str()
            .ok_or("tool result missing text")?;
        let text: Value = serde_json::from_str(text)?;
        if text != *result.key("structuredContent") {
            return Err(format!("text and structured content disagree: {text}").into());
        }
        Ok((
            result.key("structuredContent").clone(),
            result.key("isError") == true,
        ))
    }

    fn ok(&mut self, name: &str, arguments: &Value) -> Result<Value, Box<dyn std::error::Error>> {
        let (document, is_error) = self.call(name, arguments)?;
        if is_error {
            return Err(format!("{name} failed: {document}").into());
        }
        if *document.key("schemaVersion") != 1 {
            return Err(format!("{name} schemaVersion mismatch: {document}").into());
        }
        Ok(document)
    }

    fn err(&mut self, name: &str, arguments: &Value) -> Result<Value, Box<dyn std::error::Error>> {
        let (document, is_error) = self.call(name, arguments)?;
        if !is_error {
            return Err(format!("{name} should fail: {document}").into());
        }
        if *document.key("schemaVersion") != 1 {
            return Err(format!("{name} schemaVersion mismatch: {document}").into());
        }
        Ok(document)
    }

    fn finish(mut self) -> Result<(), Box<dyn std::error::Error>> {
        drop(self.stdin);
        let status = self.child.wait()?;
        if !status.success() {
            return Err(format!("clean EOF exits 0: {status}").into());
        }
        Ok(())
    }
}

const TOOL_NAMES: [&str; 11] = [
    "session_start",
    "session_end",
    "request_list",
    "request_get",
    "request_run",
    "history_list",
    "history_get",
    "blob_get",
    "run_diff",
    "run_replay",
    "sql_query",
];

#[test]
fn mcp_handshake_and_tool_list_are_golden() {
    let sandbox = Sandbox::new().unwrap();
    let mut mcp = Mcp::start(&sandbox, &[]).unwrap();
    let init = mcp
        .request(
            "initialize",
            &json!({ "protocolVersion": "2025-06-18",
            "capabilities": {}, "clientInfo": { "name": "test", "version": "0" } }),
        )
        .unwrap();
    assert_eq!(*init.key("result").key("protocolVersion"), "2025-06-18");
    assert_eq!(*init.key("result").key("serverInfo").key("name"), "facet");
    assert!(
        init.key("result")
            .key("capabilities")
            .key("tools")
            .is_object()
    );
    mcp.send(&json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }))
        .unwrap();
    let pong = mcp.request("ping", &json!({})).unwrap();
    assert_eq!(*pong.key("result"), json!({}));

    let list = mcp.request("tools/list", &json!({})).unwrap();
    let tools = list.key("result").key("tools").as_array().unwrap();
    assert_eq!(tools.len(), TOOL_NAMES.len());
    let names: Vec<&str> = tools
        .iter()
        .map(|tool| tool.key("name").as_str().unwrap())
        .collect();
    assert_eq!(names, TOOL_NAMES);
    assert_golden("mcp_tools.json", list.key("result")).unwrap();

    let missing = mcp.request("resources/list", &json!({})).unwrap();
    assert_eq!(*missing.key("error").key("code"), -32601);
    let unknown = mcp
        .request(
            "tools/call",
            &json!({ "name": "gc_apply", "arguments": {} }),
        )
        .unwrap();
    assert_eq!(*unknown.key("error").key("code"), -32602);
    mcp.finish().unwrap();
}

#[test]
fn mcp_session_and_request_tools_return_cli_documents() {
    let sandbox = Sandbox::new().unwrap();
    let url = "http://127.0.0.1:9".to_owned();
    let workspace = sandbox.workspace(&url).unwrap();
    let ws = workspace.to_str().unwrap();
    let mut mcp = Mcp::start(&sandbox, &[("FACET_ACTOR", "mcp-test")]).unwrap();
    let session = mcp
        .ok("session_start", &json!({ "meta": { "note": "mcp" } }))
        .unwrap();
    assert_eq!(*session.key("session").key("actor"), "mcp-test");
    assert_eq!(*session.key("session").key("meta").key("note"), "mcp");
    assert!(lattice::is_ulid(
        session.key("session").key("id").as_str().unwrap()
    ));

    let list = mcp.ok("request_list", &json!({ "path": ws })).unwrap();
    assert_eq!(*list.key("requests").idx(0).key("selector"), "items/0");
    let get = mcp
        .ok(
            "request_get",
            &json!({ "path": ws, "selector": "items/0", "environment": "local" }),
        )
        .unwrap();
    assert_eq!(*get.key("method"), "POST");
    assert!(get.key("url").as_str().unwrap().starts_with(&url), "{get}");
    let missing = mcp
        .err(
            "request_get",
            &json!({ "path": ws, "selector": "items/99" }),
        )
        .unwrap();
    assert_eq!(*missing.key("error").key("category"), "request_not_found");
    assert_eq!(*missing.key("error").key("exitCode"), 4);
    mcp.finish().unwrap();
}

#[test]
fn mcp_run_and_history_tools_return_cli_documents() {
    let sandbox = Sandbox::new().unwrap();
    let (url, server) = serve_once(ECHO_BODY.to_vec(), "application/json").unwrap();
    let workspace = sandbox.workspace(&url).unwrap();
    let ws = workspace.to_str().unwrap();
    let mut mcp = Mcp::start(&sandbox, &[("FACET_ACTOR", "mcp-test")]).unwrap();
    let run = mcp
        .ok(
            "request_run",
            &json!({
                "path": ws, "selector": "items/0", "environment": "local",
                "tag": ["mcp"], "expect": [200, "3xx"],
            }),
        )
        .unwrap();
    assert_eq!(server.join().unwrap(), br#"{"source":"cli"}"#);
    assert_eq!(*run.key("response").key("status"), 200);
    assert_eq!(*run.key("lattice").key("recorded"), true);
    assert!(run.get("error").is_none());
    let run_id = run.key("lattice").key("runId").as_str().unwrap().to_owned();
    let history = mcp
        .ok("history_list", &json!({ "path": ws, "tag": ["mcp"] }))
        .unwrap();
    assert_eq!(history.key("runs").as_array().unwrap().len(), 1);
    assert_eq!(*history.key("runs").idx(0).key("id"), run_id);
    let one = mcp
        .ok(
            "history_get",
            &json!({ "id": run_id, "path": ws, "bodies": true }),
        )
        .unwrap();
    assert_eq!(
        *one.key("run").key("response").key("body").key("content"),
        r#"{"users":[]}"#
    );
    mcp.finish().unwrap();
}

#[test]
fn mcp_blob_get_returns_stored_request_body() {
    let sandbox = Sandbox::new().unwrap();
    let (url, server) = serve_once(ECHO_BODY.to_vec(), "application/json").unwrap();
    let workspace = sandbox.workspace(&url).unwrap();
    let ws = workspace.to_str().unwrap();
    let mut mcp = Mcp::start(&sandbox, &[]).unwrap();
    let run = mcp
        .ok(
            "request_run",
            &json!({ "path": ws, "selector": "items/0", "environment": "local" }),
        )
        .unwrap();
    server.join().unwrap();
    let run_id = run.key("lattice").key("runId").as_str().unwrap();
    let one = mcp
        .ok(
            "history_get",
            &json!({ "id": run_id, "path": ws, "bodies": true }),
        )
        .unwrap();
    let request_hash = one.key("run").key("request").key("body").key("hash");
    let request_hash = request_hash.as_str().unwrap().to_owned();
    let blob = mcp
        .ok("blob_get", &json!({ "hash": request_hash, "path": ws }))
        .unwrap();
    assert_eq!(
        *blob.key("blob").key("body").key("content"),
        r#"{"source":"cli"}"#
    );
    mcp.finish().unwrap();
}

#[test]
fn mcp_sql_query_enforces_read_only_and_unknown_run_error() {
    let sandbox = Sandbox::new().unwrap();
    let (url, server) = serve_once(ECHO_BODY.to_vec(), "application/json").unwrap();
    let workspace = sandbox.workspace(&url).unwrap();
    let ws = workspace.to_str().unwrap();
    let mut mcp = Mcp::start(&sandbox, &[]).unwrap();
    mcp.ok(
        "request_run",
        &json!({ "path": ws, "selector": "items/0", "environment": "local" }),
    )
    .unwrap();
    server.join().unwrap();
    let count = mcp
        .ok(
            "sql_query",
            &json!({ "sql": "SELECT count(*) FROM runs", "path": ws }),
        )
        .unwrap();
    assert_eq!(count.key("rows").idx(0).idx(0), 1);
    let write = mcp
        .err(
            "sql_query",
            &json!({ "sql": "DELETE FROM runs", "path": ws }),
        )
        .unwrap();
    assert_eq!(*write.key("error").key("category"), "sql_read_only");
    let nope = mcp
        .err(
            "history_get",
            &json!({ "id": "01ARZ3NDEKTSV4RRFFQ69G5FAV", "path": ws }),
        )
        .unwrap();
    assert_eq!(*nope.key("error").key("category"), "run_not_found");
    assert_eq!(*nope.key("error").key("exitCode"), 4);
    mcp.finish().unwrap();
}

#[test]
fn mcp_replay_and_diff_return_cli_documents() {
    let sandbox = Sandbox::new().unwrap();
    let (url, server) = serve_once(ECHO_BODY.to_vec(), "application/json").unwrap();
    let workspace = sandbox.workspace(&url).unwrap();
    let ws = workspace.to_str().unwrap();
    let mut mcp = Mcp::start(&sandbox, &[]).unwrap();
    let run = mcp
        .ok(
            "request_run",
            &json!({ "path": ws, "selector": "items/0", "environment": "local" }),
        )
        .unwrap();
    server.join().unwrap();
    let run_id = run.key("lattice").key("runId").as_str().unwrap().to_owned();
    let again = serve_again(&url, ECHO_BODY.to_vec()).unwrap();
    let replayed = mcp
        .ok(
            "run_replay",
            &json!({ "id": run_id, "path": ws, "expect": "2xx" }),
        )
        .unwrap();
    again.join().unwrap();
    assert_eq!(*replayed.key("lattice").key("replayedFrom"), run_id);
    let replay_id = replayed
        .key("lattice")
        .key("runId")
        .as_str()
        .unwrap()
        .to_owned();
    let diff = mcp
        .ok(
            "run_diff",
            &json!({ "a": run_id, "b": replay_id, "path": ws }),
        )
        .unwrap();
    assert_eq!(*diff.key("equal"), true);
    mcp.finish().unwrap();
}

#[test]
fn mcp_expect_miss_and_dry_run_return_cli_documents() {
    let sandbox = Sandbox::new().unwrap();
    let (url, server) = serve_once(ECHO_BODY.to_vec(), "application/json").unwrap();
    let workspace = sandbox.workspace(&url).unwrap();
    let ws = workspace.to_str().unwrap();
    let mut mcp = Mcp::start(&sandbox, &[]).unwrap();
    let miss = mcp
        .err(
            "request_run",
            &json!({
                "path": ws, "selector": "items/0", "environment": "local", "expect": "404",
            }),
        )
        .unwrap();
    server.join().unwrap();
    assert_eq!(*miss.key("response").key("status"), 200);
    assert_eq!(*miss.key("error").key("category"), "expect_failed");
    assert_eq!(*miss.key("error").key("exitCode"), 1);
    assert!(miss.key("lattice").key("runId").is_string());
    let preview = mcp
        .ok(
            "request_run",
            &json!({
                "path": ws, "selector": "items/0", "environment": "local", "dryRun": true,
            }),
        )
        .unwrap();
    assert_eq!(*preview.key("dryRun"), true);
    assert_eq!(*preview.key("lattice").key("reason"), "dry_run");
    mcp.finish().unwrap();
}

#[test]
fn mcp_transport_failure_and_session_end_errors() {
    let sandbox = Sandbox::new().unwrap();
    let workspace = sandbox.workspace("http://127.0.0.1:9").unwrap();
    let ws = workspace.to_str().unwrap();
    let mut mcp = Mcp::start(&sandbox, &[]).unwrap();
    let session = mcp.ok("session_start", &json!({})).unwrap();
    let dead = mcp
        .err(
            "request_run",
            &json!({
                "path": ws, "selector": "items/0", "environment": "local",
                "var": { "serverUrl": "http://127.0.0.1:9" },
            }),
        )
        .unwrap();
    assert_eq!(*dead.key("error").key("category"), "network_execution");
    assert_eq!(*dead.key("error").key("exitCode"), 6);
    let ended = mcp
        .ok(
            "session_end",
            &json!({ "id": session.key("session").key("id") }),
        )
        .unwrap();
    assert_eq!(*ended.key("alreadyEnded"), false);
    let unset = mcp.err("session_end", &json!({})).unwrap();
    assert_eq!(*unset.key("error").key("category"), "session_not_set");
    assert_eq!(*unset.key("error").key("exitCode"), 5);
    mcp.finish().unwrap();
}

#[test]
fn mcp_refuses_secret_values_as_arguments() {
    let sandbox = Sandbox::new().unwrap();
    let workspace = sandbox.secret_workspace("http://127.0.0.1:9").unwrap();
    let ws = workspace.to_str().unwrap();
    sandbox
        .env_set_secret(ws, "local", "token", "stored-secret")
        .unwrap();
    let mut mcp = Mcp::start(&sandbox, &[]).unwrap();
    let refused = mcp
        .err(
            "request_run",
            &json!({
                "path": ws, "selector": "items/0", "environment": "local",
                "var": { "token": "leaked-in-transcript" },
            }),
        )
        .unwrap();
    assert_eq!(*refused.key("error").key("category"), "invalid_arguments");
    assert!(
        refused
            .key("error")
            .key("message")
            .as_str()
            .is_some_and(|message| message.contains("facet env set")),
        "the refusal should point at facet env set"
    );
    // The refusal happens before any run: nothing recorded.
    let history = mcp.ok("history_list", &json!({ "path": ws })).unwrap();
    assert_eq!(*history.key("runs"), json!([]));
    mcp.finish().unwrap();
}

#[test]
fn mcp_unknown_var_name_is_ordinary_override() {
    let sandbox = Sandbox::new().unwrap();
    let workspace = sandbox.secret_workspace("http://127.0.0.1:9").unwrap();
    let ws = workspace.to_str().unwrap();
    sandbox
        .env_set_secret(ws, "local", "token", "stored-secret")
        .unwrap();
    let mut mcp = Mcp::start(&sandbox, &[]).unwrap();
    // A name with no stored value is an ordinary override.
    let other = mcp
        .err(
            "request_run",
            &json!({
                "path": ws, "selector": "items/0", "environment": "local",
                "var": { "serverUrl": "http://127.0.0.1:9" },
            }),
        )
        .unwrap();
    assert_eq!(*other.key("error").key("category"), "network_execution");
    assert_eq!(
        *other
            .key("error")
            .key("details")
            .key("lattice")
            .key("secrets")
            .key("hydrated"),
        json!(["token"])
    );
    mcp.finish().unwrap();
}
