//! `facet mcp`: a Model Context Protocol server over stdio.
//!
//! A typed adapter over the same functions the CLI uses. Every tool maps its
//! arguments onto the command function (`run::run`, `history::history`,
//! `session::session`, …) and returns that function's JSON document as the
//! tool result: the existing `schemaVersion: 1` envelopes, byte for byte the
//! same as `facet <command> --json`. Errors are the same
//! `error.{category, exitCode, message, details}` object. There are no
//! MCP-only fields and there is never a `std::process::Command`.
//!
//! `request_list` / `request_get` are Probe's commands; Facet delegates them
//! to `probe_cli::run` in-process, exactly as the CLI does, and returns the
//! upstream document unchanged.
//!
//! Transport: JSON-RPC 2.0, one message per line, stdin → stdout. Logging
//! goes to stderr only. No HTTP transport in v1.

use std::io::{self, BufRead, Write};

use lattice::{LatticeConfig, MachineStore, WorkspaceStore};
use serde_json::{Map, Value, json};

use crate::{
    CommandOutput, FacetError, diff, emit, history, replay, run, session, version, versioned_json,
    workspace::WorkspaceInput,
};

/// Protocol version answered when the client's is unknown.
const PROTOCOL_VERSION: &str = "2025-06-18";
const MAX_FRAME_BYTES: usize = 8 * 1024 * 1024;

/// Tool names, in the order `tools/list` reports them.
pub const TOOLS: &[&str] = &[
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

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum McpMode {
    Help,
    Invalid,
    Serve,
}

fn mcp_mode(args: &[String]) -> McpMode {
    if args.iter().any(|arg| arg == "-h" || arg == "--help") {
        McpMode::Help
    } else if args.is_empty() {
        McpMode::Serve
    } else {
        McpMode::Invalid
    }
}

/// Serves MCP over the process's stdin/stdout until EOF. Exit code 0 on a
/// clean EOF, 1 on an I/O failure.
#[must_use]
pub fn run_mcp(args: &[String]) -> u8 {
    match mcp_mode(args) {
        McpMode::Help => {
            emit::stdout_text(&format!(
                "facet mcp: Model Context Protocol server over stdio (JSON-RPC 2.0, one message per line).\n\
                 Tools: {}.\nSee docs/FACET.md § mcp.\n",
                TOOLS.join(", ")
            ));
            0
        }
        McpMode::Invalid => {
            emit::stderr_text("error[invalid_arguments]: mcp takes no arguments\n");
            2
        }
        McpMode::Serve => {
            let stdin = io::stdin().lock();
            let stdout = io::stdout().lock();
            serve_exit(serve(stdin, stdout))
        }
    }
}

fn serve_exit(result: io::Result<()>) -> u8 {
    match result {
        Ok(()) => 0,
        Err(error) => {
            emit::stderr_text(&format!("error[mcp_io]: {error}\n"));
            1
        }
    }
}

/// Reads JSON-RPC messages from `input` and writes responses to `output`.
pub(crate) fn serve<R: BufRead, W: Write>(mut input: R, mut output: W) -> io::Result<()> {
    let mut frame = Vec::with_capacity(8 * 1024);
    while let Some(kind) = read_frame(&mut input, &mut frame)? {
        if let Some(response) = frame_response(&frame, kind) {
            write_message(&mut output, &response)?;
        }
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum FrameKind {
    Normal,
    Oversized,
}

fn frame_response(frame: &[u8], kind: FrameKind) -> Option<Value> {
    if kind == FrameKind::Oversized {
        return Some(rpc_error(
            Value::Null,
            -32700,
            "parse error: MCP frame exceeds 8 MiB".to_owned(),
        ));
    }
    if frame.iter().all(|byte| byte.is_ascii_whitespace()) {
        return None;
    }
    let line = match std::str::from_utf8(frame) {
        Ok(line) => line,
        Err(error) => {
            return Some(rpc_error(
                Value::Null,
                -32700,
                format!("parse error: {error}"),
            ));
        }
    };
    let message: Value = match serde_json::from_str(line) {
        Ok(message) => message,
        Err(error) => {
            return Some(rpc_error(
                Value::Null,
                -32700,
                format!("parse error: {error}"),
            ));
        }
    };
    handle(&message)
}

fn read_frame<R: BufRead>(input: &mut R, frame: &mut Vec<u8>) -> io::Result<Option<FrameKind>> {
    frame.clear();
    let mut kind = FrameKind::Normal;
    loop {
        let (consumed, ended) = {
            let buffer = input.fill_buf()?;
            if buffer.is_empty() {
                return if frame.is_empty() {
                    Ok(None)
                } else {
                    Ok(Some(kind))
                };
            }
            let newline = buffer.iter().position(|byte| *byte == b'\n');
            let consumed = newline.map_or(buffer.len(), |index| index + 1);
            let payload_len = newline.unwrap_or(consumed);
            let room = MAX_FRAME_BYTES.saturating_sub(frame.len());
            let copied = payload_len.min(room);
            let piece = buffer.get(..copied).unwrap_or_default();
            frame.extend_from_slice(piece);
            if copied < payload_len {
                kind = FrameKind::Oversized;
            }
            (consumed, newline.is_some())
        };
        input.consume(consumed);
        if ended {
            return Ok(Some(kind));
        }
    }
}

fn write_message<W: Write>(output: &mut W, message: &Value) -> io::Result<()> {
    let mut text = serde_json::to_string(message).unwrap_or_else(|_| "null".to_owned());
    text.push('\n');
    output.write_all(text.as_bytes())?;
    output.flush()
}

/// Handles one message. `None` for notifications (no `id`).
pub(crate) fn handle(message: &Value) -> Option<Value> {
    let method = message.get("method").and_then(Value::as_str).unwrap_or("");
    if method.starts_with("notifications/") {
        return None;
    }
    let id = message.get("id").cloned()?;
    let params = message.get("params").cloned().unwrap_or(Value::Null);
    Some(dispatch_method(id, method, &params))
}

fn dispatch_method(id: Value, method: &str, params: &Value) -> Value {
    match method {
        "initialize" => rpc_result(id, initialize_result(params)),
        "ping" => rpc_result(id, json!({})),
        "tools/list" => rpc_result(id, json!({ "tools": tool_descriptions() })),
        "tools/call" => tool_call_response(id, params),
        other => rpc_error(id, -32601, format!("method not found: {other}")),
    }
}

fn tool_call_response(id: Value, params: &Value) -> Value {
    let name = params.get("name").and_then(Value::as_str).unwrap_or("");
    let arguments = params
        .get("arguments")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    if !TOOLS.contains(&name) {
        return rpc_error(id, -32602, format!("unknown tool: {name}"));
    }
    let (document, is_error) = call_tool(name, &arguments);
    rpc_result(
        id,
        json!({
            "content": [{ "type": "text", "text": pretty(&document) }],
            "structuredContent": document,
            "isError": is_error,
        }),
    )
}

fn initialize_result(params: &Value) -> Value {
    let protocol = params
        .get("protocolVersion")
        .and_then(Value::as_str)
        .unwrap_or(PROTOCOL_VERSION);
    json!({
        "protocolVersion": protocol,
        "capabilities": { "tools": { "listChanged": false } },
        "serverInfo": { "name": "facet", "version": version() },
        "instructions": concat!(
            "Facet: run, recall, replay HTTP requests with a Lattice history. ",
            "Every tool result is the same schemaVersion 1 JSON as `facet <command> --json`; ",
            "errors carry error.{category, exitCode, message, details}. ",
            "Bodies are explicit pulls (blob_get). Never pass secret values as arguments; ",
            "store them with `facet env set` and let hydration supply them. ",
            "TypeSafe/Jev: hydrate typesafeApiKey via facet env set --secret (TYPESAFE_API_KEY), never Lattice; jevShadow empty/ask/escalate/hold ≠ approve."
        ),
    })
}

fn rpc_result(id: Value, result: Value) -> Value {
    let mut object = Map::new();
    object.insert("jsonrpc".to_owned(), json!("2.0"));
    object.insert("id".to_owned(), id);
    object.insert("result".to_owned(), result);
    Value::Object(object)
}

fn rpc_error(id: Value, code: i64, message: String) -> Value {
    let mut error = Map::new();
    error.insert("code".to_owned(), json!(code));
    error.insert("message".to_owned(), Value::String(message));
    let mut object = Map::new();
    object.insert("jsonrpc".to_owned(), json!("2.0"));
    object.insert("id".to_owned(), id);
    object.insert("error".to_owned(), Value::Object(error));
    Value::Object(object)
}

fn pretty(value: &Value) -> String {
    serde_json::to_string_pretty(value).unwrap_or_else(|_| "null".to_owned())
}

/// Runs one tool. Returns the versioned document and whether it is an error
/// (a `FacetError`, or a success document that carries `error`, such as an
/// `--expect` miss).
fn call_tool(name: &str, arguments: &Map<String, Value>) -> (Value, bool) {
    match dispatch(name, arguments) {
        Ok(output) => {
            let (json, _warnings, _exit_code) = output.into_parts();
            let document = versioned_json(json);
            let is_error = document.get("error").is_some();
            (document, is_error)
        }
        Err(error) => (error.envelope(), true),
    }
}

type ToolHandler = fn(&Map<String, Value>) -> Result<CommandOutput, FacetError>;

const HANDLERS: &[(&str, ToolHandler)] = &[
    ("session_start", tool_session_start),
    ("session_end", tool_session_end),
    ("request_list", tool_request_list),
    ("request_get", tool_request_get),
    ("request_run", tool_request_run),
    ("history_list", tool_history_list),
    ("history_get", tool_history_get),
    ("blob_get", tool_blob_get),
    ("run_diff", tool_run_diff),
    ("run_replay", tool_run_replay),
    ("sql_query", tool_sql_query),
];

fn dispatch(name: &str, arguments: &Map<String, Value>) -> Result<CommandOutput, FacetError> {
    let handler = HANDLERS
        .iter()
        .find(|(tool, _)| *tool == name)
        .map(|(_, handler)| *handler);
    match handler {
        Some(handler) => handler(arguments),
        None => Err(FacetError::invalid_arguments(format!(
            "unknown tool: {name}"
        ))),
    }
}

fn tool_session_start(arguments: &Map<String, Value>) -> Result<CommandOutput, FacetError> {
    let args = Args(arguments);
    let mut argv = vec!["start".to_owned()];
    push_value(&mut argv, "--actor", args.string("actor")?);
    if let Some(meta) = args.object("meta")? {
        argv.push("--meta".to_owned());
        argv.push(Value::Object(meta).to_string());
    }
    session::session(&argv)
}

fn tool_session_end(arguments: &Map<String, Value>) -> Result<CommandOutput, FacetError> {
    let args = Args(arguments);
    let mut argv = vec!["end".to_owned()];
    if let Some(id) = args.string("id")? {
        argv.push(id);
    }
    session::session(&argv)
}

fn tool_request_list(arguments: &Map<String, Value>) -> Result<CommandOutput, FacetError> {
    let args = Args(arguments);
    let path = args.required("path")?;
    delegate(&["request", "list", &path])
}

fn tool_request_get(arguments: &Map<String, Value>) -> Result<CommandOutput, FacetError> {
    let args = Args(arguments);
    let path = args.required("path")?;
    let selector = args.required("selector")?;
    let mut argv = vec!["request", "get", path.as_str(), selector.as_str()];
    let environment = args.string("environment")?;
    if let Some(environment) = &environment {
        argv.push("--environment");
        argv.push(environment);
    }
    if args.bool("strictVariables")? {
        argv.push("--strict-variables");
    }
    delegate(&argv)
}

fn tool_request_run(arguments: &Map<String, Value>) -> Result<CommandOutput, FacetError> {
    let args = Args(arguments);
    let path = args.required("path")?;
    let selector = args.required("selector")?;
    let environment = args.string("environment")?;
    let vars = args.vars("var")?;
    reject_lattice_backed_vars(&path, environment.as_deref(), &vars)?;
    let mut argv = vec![path, selector];
    push_value(&mut argv, "--environment", environment);
    push_vars(&mut argv, &vars);
    push_list(&mut argv, "--tag", args.strings("tag")?);
    push_value(&mut argv, "--expect", args.expect()?);
    if args.bool("dryRun")? {
        argv.push("--dry-run".to_owned());
    }
    if args.bool("strictVariables")? {
        argv.push("--strict-variables".to_owned());
    }
    if args.bool("noRecord")? {
        argv.push("--no-record".to_owned());
    }
    run::run(&argv, &mut io::empty())
}

fn tool_history_list(arguments: &Map<String, Value>) -> Result<CommandOutput, FacetError> {
    let args = Args(arguments);
    let mut argv = Vec::new();
    if let Some(path) = args.string("path")? {
        argv.push(path);
    }
    push_value(
        &mut argv,
        "--limit",
        args.integer("limit")?.map(|n| n.to_string()),
    );
    push_value(&mut argv, "--request", args.string("request")?);
    push_value(
        &mut argv,
        "--status",
        args.integer("status")?.map(|n| n.to_string()),
    );
    push_value(&mut argv, "--actor", args.string("actor")?);
    push_value(
        &mut argv,
        "--since",
        args.integer("since")?.map(|n| n.to_string()),
    );
    push_value(&mut argv, "--session", args.string("session")?);
    push_value(&mut argv, "--environment", args.string("environment")?);
    push_list(&mut argv, "--tag", args.strings("tag")?);
    push_value(&mut argv, "--hash", args.string("hash")?);
    if args.bool("bodies")? {
        argv.push("--bodies".to_owned());
    }
    history::history(&argv)
}

fn tool_history_get(arguments: &Map<String, Value>) -> Result<CommandOutput, FacetError> {
    let args = Args(arguments);
    let mut argv = Vec::new();
    if let Some(path) = args.string("path")? {
        argv.push(path);
    }
    argv.push("--id".to_owned());
    argv.push(args.required("id")?);
    if args.bool("bodies")? {
        argv.push("--bodies".to_owned());
    }
    history::history(&argv)
}

fn tool_blob_get(arguments: &Map<String, Value>) -> Result<CommandOutput, FacetError> {
    let args = Args(arguments);
    let mut argv = vec![args.required("hash")?];
    if let Some(path) = args.string("path")? {
        argv.push(path);
    }
    history::blob(&argv)
}

fn tool_run_diff(arguments: &Map<String, Value>) -> Result<CommandOutput, FacetError> {
    let args = Args(arguments);
    let mut argv = vec![args.required("a")?, args.required("b")?];
    if let Some(path) = args.string("path")? {
        argv.push(path);
    }
    if args.bool("bodies")? {
        argv.push("--bodies".to_owned());
    }
    diff::diff(&argv)
}

fn tool_run_replay(arguments: &Map<String, Value>) -> Result<CommandOutput, FacetError> {
    let args = Args(arguments);
    let id = args.required("id")?;
    let path = args.string("path")?.unwrap_or_else(|| ".".to_owned());
    let environment = args.string("environment")?;
    let vars = args.vars("var")?;
    reject_lattice_backed_vars(&path, environment.as_deref(), &vars)?;
    let mut argv = vec![id, path];
    push_value(&mut argv, "--environment", environment);
    push_vars(&mut argv, &vars);
    push_list(&mut argv, "--tag", args.strings("tag")?);
    push_value(&mut argv, "--expect", args.expect()?);
    if args.bool("frozen")? {
        argv.push("--frozen".to_owned());
    }
    replay::replay(&argv, &mut io::empty())
}

fn tool_sql_query(arguments: &Map<String, Value>) -> Result<CommandOutput, FacetError> {
    let args = Args(arguments);
    let mut argv = Vec::new();
    if let Some(path) = args.string("path")? {
        argv.push(path);
    }
    argv.push("--sql".to_owned());
    argv.push(args.required("sql")?);
    history::history(&argv)
}

/// Probe's own commands, in-process, the upstream document unchanged.
fn delegate(argv: &[&str]) -> Result<CommandOutput, FacetError> {
    let mut args: Vec<String> = argv.iter().map(|item| (*item).to_owned()).collect();
    args.push("--json".to_owned());
    let output = probe_cli::run(args);
    let document: Value = serde_json::from_str(&output.stdout).map_err(|error| {
        FacetError::invalid_arguments(format!("upstream did not return JSON: {error}"))
    })?;
    // Upstream's error envelope (non-zero exit) passes through unchanged;
    // `call_tool` flags it by its `error` key. `versioned_json` re-inserts
    // the schemaVersion upstream already set.
    Ok(CommandOutput::new(Vec::new(), document))
}

/// MCP must not take raw secrets as tool arguments when a Lattice env key
/// exists: the value would sit in the client's transcript. Hydration
/// supplies stored values; `facet env set` changes them.
fn reject_lattice_backed_vars(
    path: &str,
    environment: Option<&str>,
    vars: &[(String, String)],
) -> Result<(), FacetError> {
    if vars.is_empty() {
        return Ok(());
    }
    let Some(base) = WorkspaceInput::from_argument(path).base_directory() else {
        return Ok(());
    };
    let Some(root) = WorkspaceStore::discover(&base) else {
        return Ok(());
    };
    let Ok(Some(store)) = LatticeConfig::load(&root)
        .map_err(lattice::LatticeError::from)
        .and_then(|config| WorkspaceStore::open_existing(&root, config))
    else {
        return Ok(());
    };
    let Ok(machine) = MachineStore::open(store.config()) else {
        return Ok(());
    };
    let Ok(rows) = machine.environments(store.workspace_id()) else {
        return Ok(());
    };
    for (name, _) in vars {
        let stored = rows
            .iter()
            .any(|row| row.key == *name && environment.is_none_or(|env| row.name == env));
        if stored {
            return Err(FacetError::invalid_arguments(format!(
                "`{name}` is stored in the Facet machine store; MCP tools must not receive its \
                 value as an argument. Let hydration supply it, or change it with `facet env set`."
            )));
        }
    }
    Ok(())
}

fn push_value(argv: &mut Vec<String>, flag: &str, value: Option<String>) {
    if let Some(value) = value {
        argv.push(flag.to_owned());
        argv.push(value);
    }
}

fn push_list(argv: &mut Vec<String>, flag: &str, values: Vec<String>) {
    for value in values {
        argv.push(flag.to_owned());
        argv.push(value);
    }
}

fn push_vars(argv: &mut Vec<String>, vars: &[(String, String)]) {
    for (name, value) in vars {
        argv.push("--var".to_owned());
        argv.push(format!("{name}={value}"));
    }
}

/// Typed access to a tool's `arguments` object.
struct Args<'a>(&'a Map<String, Value>);

impl Args<'_> {
    fn required(&self, key: &str) -> Result<String, FacetError> {
        self.string(key)?
            .ok_or_else(|| FacetError::invalid_arguments(format!("{key} is required")))
    }

    fn string(&self, key: &str) -> Result<Option<String>, FacetError> {
        match self.0.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(text)) => Ok(Some(text.clone())),
            Some(other) => Err(FacetError::invalid_arguments(format!(
                "{key} must be a string, got {other}"
            ))),
        }
    }

    fn integer(&self, key: &str) -> Result<Option<i64>, FacetError> {
        match self.0.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::Number(number)) if number.is_i64() => Ok(number.as_i64()),
            Some(other) => Err(FacetError::invalid_arguments(format!(
                "{key} must be an integer, got {other}"
            ))),
        }
    }

    fn bool(&self, key: &str) -> Result<bool, FacetError> {
        match self.0.get(key) {
            None | Some(Value::Null) => Ok(false),
            Some(Value::Bool(flag)) => Ok(*flag),
            Some(other) => Err(FacetError::invalid_arguments(format!(
                "{key} must be a boolean, got {other}"
            ))),
        }
    }

    fn strings(&self, key: &str) -> Result<Vec<String>, FacetError> {
        match self.0.get(key) {
            None | Some(Value::Null) => Ok(Vec::new()),
            Some(Value::Array(items)) => items
                .iter()
                .map(|item| {
                    item.as_str().map(str::to_owned).ok_or_else(|| {
                        FacetError::invalid_arguments(format!(
                            "{key} must be an array of strings, got {item}"
                        ))
                    })
                })
                .collect(),
            Some(other) => Err(FacetError::invalid_arguments(format!(
                "{key} must be an array of strings, got {other}"
            ))),
        }
    }

    fn object(&self, key: &str) -> Result<Option<Map<String, Value>>, FacetError> {
        match self.0.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::Object(map)) => Ok(Some(map.clone())),
            Some(other) => Err(FacetError::invalid_arguments(format!(
                "{key} must be an object, got {other}"
            ))),
        }
    }

    /// `{ "name": "value" }` → `--var name=value` pairs, in key order.
    fn vars(&self, key: &str) -> Result<Vec<(String, String)>, FacetError> {
        let Some(map) = self.object(key)? else {
            return Ok(Vec::new());
        };
        map.into_iter()
            .map(|(name, value)| match value {
                Value::String(text) => Ok((name, text)),
                Value::Number(number) => Ok((name, number.to_string())),
                Value::Bool(flag) => Ok((name, flag.to_string())),
                other => Err(FacetError::invalid_arguments(format!(
                    "{key}.{name} must be a string, got {other}"
                ))),
            })
            .collect()
    }

    /// `expect`: a string spec (`"2xx"`, `"200,201"`) or an array of codes
    /// and class strings, joined into the CLI spec.
    fn expect(&self) -> Result<Option<String>, FacetError> {
        match self.0.get("expect") {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(text)) => Ok(Some(text.clone())),
            Some(Value::Array(items)) => expect_array(items),
            Some(other) => Err(FacetError::invalid_arguments(format!(
                "expect must be a string or an array, got {other}"
            ))),
        }
    }
}

fn expect_array(items: &[Value]) -> Result<Option<String>, FacetError> {
    let tokens = items
        .iter()
        .map(expect_token)
        .collect::<Result<Vec<_>, FacetError>>()?;
    Ok(Some(tokens.join(",")))
}

fn expect_token(item: &Value) -> Result<String, FacetError> {
    match item {
        Value::Number(number) => Ok(number.to_string()),
        Value::String(text) => Ok(text.clone()),
        other => Err(FacetError::invalid_arguments(format!(
            "expect entries must be codes or classes, got {other}"
        ))),
    }
}

fn string_prop(description: &str) -> Value {
    json!({ "type": "string", "description": description })
}

fn integer_prop(description: &str) -> Value {
    json!({ "type": "integer", "description": description })
}

fn boolean_prop(description: &str) -> Value {
    json!({ "type": "boolean", "description": description })
}

fn strings_prop(description: &str) -> Value {
    json!({
        "type": "array",
        "items": { "type": "string" },
        "description": description,
    })
}

fn path_optional_prop() -> Value {
    string_prop(
        "File or directory inside the workspace (default: current directory); Facet walks up to .facet/lattice.db",
    )
}

fn path_required_prop() -> Value {
    string_prop("Collection path: an OpenCollection YAML file or an unbundled workspace directory")
}

fn expect_prop() -> Value {
    json!({
        "description": "Assert the status after a real run: \"2xx\", \"200,201\", or an array like [200, \"3xx\"]. Miss → exit 1 expect_failed with the full document.",
        "oneOf": [ { "type": "string" }, { "type": "array", "items": { "oneOf": [ { "type": "integer" }, { "type": "string" } ] } } ],
    })
}

fn var_prop() -> Value {
    json!({
        "type": "object",
        "additionalProperties": { "type": "string" },
        "description": "Variable overrides (--var). Never a secret: names stored in the Facet machine store are refused; hydration supplies them.",
    })
}

fn schema(properties: Value, required: &[&str]) -> Value {
    let mut object = Map::new();
    object.insert("type".to_owned(), json!("object"));
    object.insert("properties".to_owned(), properties);
    object.insert("required".to_owned(), json!(required));
    object.insert("additionalProperties".to_owned(), json!(false));
    Value::Object(object)
}

fn tool(name: &str, description: &str, input_schema: Value) -> Value {
    let mut object = Map::new();
    object.insert("name".to_owned(), json!(name));
    object.insert("description".to_owned(), json!(description));
    object.insert("inputSchema".to_owned(), input_schema);
    Value::Object(object)
}

/// `tools/list` entries: name, description, JSON Schema for the arguments.
pub(crate) fn tool_descriptions() -> Vec<Value> {
    vec![
        session_start_tool(),
        session_end_tool(),
        request_list_tool(),
        request_get_tool(),
        request_run_tool(),
        history_list_tool(),
        history_get_tool(),
        blob_get_tool(),
        run_diff_tool(),
        run_replay_tool(),
        sql_query_tool(),
    ]
}

fn session_start_tool() -> Value {
    tool(
        "session_start",
        "Start a session in the machine store and return it ({ session: { id, actor, startedAt, endedAt, meta, runs? } }). Export the id as FACET_SESSION for the runs that follow.",
        schema(
            json!({
                "actor": string_prop("Agent name (default: FACET_ACTOR, else human)"),
                "meta": json!({ "type": "object", "description": "Pointers only (harness ids, cwd); merged over Herdr ids. Never transcripts or secrets." }),
            }),
            &[],
        ),
    )
}

fn session_end_tool() -> Value {
    tool(
        "session_end",
        "End a session (default: FACET_SESSION). Idempotent: alreadyEnded says whether it was already closed.",
        schema(
            json!({ "id": string_prop("Session ULID, or `current`") }),
            &[],
        ),
    )
}

fn request_list_tool() -> Value {
    tool(
        "request_list",
        "Probe's request list for a collection: { requests: [ { selector, name, method, url, … } ] }. Use selectors, never names.",
        schema(json!({ "path": path_required_prop() }), &["path"]),
    )
}

fn request_get_tool() -> Value {
    tool(
        "request_get",
        "Probe's request get: one request as stored, or resolved with an environment.",
        schema(
            json!({
                "path": path_required_prop(),
                "selector": string_prop("Request selector from request_list"),
                "environment": string_prop("Environment name to resolve with"),
                "strictVariables": boolean_prop("Fail on any unresolved variable"),
            }),
            &["path", "selector"],
        ),
    )
}

fn request_run_tool() -> Value {
    tool(
        "request_run",
        "Execute a request through Facet and record it in Lattice. Result is Probe's request-run document plus lattice { runId, requestHash, secrets, … }. With dryRun the request is resolved and previewed, nothing sent or recorded. TypeSafe/Jev: hydrate typesafeApiKey via facet env set --secret (TYPESAFE_API_KEY), never Lattice; jevShadow empty/ask/escalate/hold ≠ approve.",
        schema(
            json!({
                "path": path_required_prop(),
                "selector": string_prop("Request selector"),
                "environment": string_prop("Environment name; enables secret hydration from the machine store"),
                "var": var_prop(),
                "tag": strings_prop("Tags to store with the run"),
                "expect": expect_prop(),
                "dryRun": boolean_prop("Preview only: resolve, redact, do not send"),
                "strictVariables": boolean_prop("Fail on any unresolved variable"),
                "noRecord": boolean_prop("Execute without writing to Lattice"),
            }),
            &["path", "selector"],
        ),
    )
}

fn history_list_tool() -> Value {
    tool(
        "history_list",
        "Recorded runs, newest first, metadata only (bodies are explicit pulls). Filters AND together.",
        schema(
            json!({
                "path": path_optional_prop(),
                "limit": integer_prop("Maximum rows (default 50)"),
                "request": string_prop("Only runs of this selector"),
                "status": integer_prop("Only runs with this HTTP status"),
                "actor": string_prop("Only runs by this actor"),
                "since": integer_prop("Only runs started at or after this Unix millisecond time"),
                "session": string_prop("Session ULID, or `current` for FACET_SESSION"),
                "environment": string_prop("Only runs resolved with this environment"),
                "tag": strings_prop("Every listed tag must be present"),
                "hash": string_prop("Request hash, request body hash, or response body hash; rows say matchedHash"),
                "bodies": boolean_prop("Include inline bodies"),
            }),
            &[],
        ),
    )
}

fn history_get_tool() -> Value {
    tool(
        "history_get",
        "One recorded run by id: { workspace, run }. run_not_found (exit 4) when unknown.",
        schema(
            json!({
                "id": string_prop("Run ULID"),
                "path": path_optional_prop(),
                "bodies": boolean_prop("Include inline bodies"),
            }),
            &["id"],
        ),
    )
}

fn blob_get_tool() -> Value {
    tool(
        "blob_get",
        "One stored body by SHA-256: { blob: { hash, sizeBytes, contentType, body } }. Bodies may contain secrets the redaction list cannot see.",
        schema(
            json!({
                "hash": string_prop("SHA-256 hex from a history row"),
                "path": path_optional_prop(),
            }),
            &["hash"],
        ),
    )
}

fn run_diff_tool() -> Value {
    tool(
        "run_diff",
        "Hash-first comparison of two recorded runs: changes by field, request.hash, both bodies. durationMs, actor, and tags never flip equal.",
        schema(
            json!({
                "a": string_prop("Run ULID"),
                "b": string_prop("Run ULID"),
                "path": path_optional_prop(),
                "bodies": boolean_prop("Unified diff for differing inline UTF-8 response bodies"),
            }),
            &["a", "b"],
        ),
    )
}

fn run_replay_tool() -> Value {
    tool(
        "run_replay",
        "Re-send a recorded run from the current YAML at the recorded environment; the new run carries replayedFrom. frozen refuses when the request hash changed (exit 1 replay_changed).",
        schema(
            json!({
                "id": string_prop("Run ULID to replay"),
                "path": string_prop("Collection path (default: current directory)"),
                "environment": string_prop("Override the recorded environment"),
                "var": var_prop(),
                "tag": strings_prop("Extra tags (the recorded ones carry over)"),
                "expect": expect_prop(),
                "frozen": boolean_prop("Refuse when the resolved request differs from the recorded hash"),
            }),
            &["id"],
        ),
    )
}

fn sql_query_tool() -> Value {
    tool(
        "sql_query",
        "Read-only SQL over the workspace store (runs, blobs). Body, header, and environment secret columns are NULL. Writes fail with sql_read_only. The machine store is never attached.",
        schema(
            json!({
                "sql": string_prop("One SELECT statement"),
                "path": path_optional_prop(),
            }),
            &["sql"],
        ),
    )
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{
        Args, FrameKind, HANDLERS, MAX_FRAME_BYTES, TOOLS, frame_response, handle, mcp_mode, serve,
        serve_exit, tool_descriptions,
    };
    use crate::json_ext;

    fn ok<T, E>(result: Result<T, E>) -> T {
        match result {
            Ok(value) => value,
            Err(_) => unreachable!("expected Ok"),
        }
    }
    fn some<T>(value: Option<T>) -> T {
        match value {
            Some(value) => value,
            None => unreachable!("expected Some"),
        }
    }

    #[test]
    fn frame_limit_and_io_exit_codes_are_pinned() {
        assert_eq!(MAX_FRAME_BYTES, 8_388_608, "8 MiB frame limit");
        assert_eq!(serve_exit(Ok(())), 0, "clean EOF exits zero");
        let error = std::io::Error::other("broken pipe");
        assert_eq!(serve_exit(Err(error)), 1, "io failure exits one");
    }

    #[test]
    fn lists_every_tool_with_a_schema() {
        let tools = tool_descriptions();
        assert_eq!(tools.len(), TOOLS.len());
        for (tool, name) in tools.iter().zip(TOOLS) {
            assert_eq!(json_ext::field(tool, "name"), *name);
            let schema = json_ext::field(tool, "inputSchema");
            assert_eq!(json_ext::field(schema, "type"), "object");
            assert_eq!(json_ext::field(schema, "additionalProperties"), false);
        }
        let handler_names: Vec<&str> = HANDLERS.iter().map(|(name, _)| *name).collect();
        assert_eq!(handler_names, TOOLS);
    }

    #[test]
    fn initialize_ping_and_unknown_method() {
        let init = some(handle(
            &json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize",
            "params": { "protocolVersion": "2024-11-05" } }),
        ));
        assert_eq!(
            json_ext::field(json_ext::field(&init, "result"), "protocolVersion"),
            "2024-11-05"
        );
        assert_eq!(
            json_ext::field(
                json_ext::field(json_ext::field(&init, "result"), "serverInfo"),
                "name"
            ),
            "facet"
        );
        assert!(
            handle(&json!({ "jsonrpc": "2.0", "method": "notifications/initialized" })).is_none()
        );
        let pong = some(handle(
            &json!({ "jsonrpc": "2.0", "id": 2, "method": "ping" }),
        ));
        assert_eq!(json_ext::field(&pong, "result"), &json!({}));
        let missing = some(handle(
            &json!({ "jsonrpc": "2.0", "id": 3, "method": "nope" }),
        ));
        assert_eq!(
            json_ext::field(json_ext::field(&missing, "error"), "code"),
            -32601
        );
        let unknown_tool = some(handle(
            &json!({ "jsonrpc": "2.0", "id": 4, "method": "tools/call",
            "params": { "name": "gc_apply", "arguments": {} } }),
        ));
        assert_eq!(
            json_ext::field(json_ext::field(&unknown_tool, "error"), "code"),
            -32602
        );
    }

    #[test]
    fn serve_reports_parse_errors_and_keeps_going() {
        let ping = b"{\"jsonrpc\":\"2.0\",\"id\":9,\"method\":\"ping\"}\n";
        for mut malformed in [
            b"not json\n".to_vec(),
            {
                let mut frame = vec![b'{'; MAX_FRAME_BYTES + 1];
                frame.push(b'\n');
                frame
            },
            vec![0xff, b'\n'],
        ] {
            malformed.extend_from_slice(ping);
            let mut output = Vec::new();
            ok(serve(&malformed[..], &mut output));
            let text = ok(String::from_utf8(output));
            let lines: Vec<serde_json::Value> = text
                .lines()
                .map(|line| ok(serde_json::from_str(line)))
                .collect();
            assert_eq!(lines.len(), 2);
            let first = some(lines.first());
            assert_eq!(
                json_ext::field(json_ext::field(first, "error"), "code"),
                -32700
            );
            let second = some(lines.get(1));
            assert_eq!(json_ext::field(second, "id"), 9);
        }
    }

    #[test]
    fn serve_handles_eof_frames_without_newline_and_empty_input() {
        let mut output = Vec::new();
        ok(serve(&b"{}"[..], &mut output));
        assert!(output.is_empty(), "non-request ignored at EOF");
        let mut output = Vec::new();
        ok(serve(&b""[..], &mut output));
        assert!(output.is_empty(), "empty input ignored");
        let mut output = Vec::new();
        ok(serve(
            &b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}"[..],
            &mut output,
        ));
        assert!(!output.is_empty(), "frame at EOF answered");
        let mut output = Vec::new();
        let mut frame = vec![b' '; MAX_FRAME_BYTES + 1];
        frame.extend_from_slice(b"{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"ping\"}\n");
        ok(serve(&frame[..], &mut output));
        assert!(!output.is_empty(), "oversized frame answered");
    }

    #[test]
    fn tool_errors_are_facet_envelopes() {
        let response = some(handle(
            &json!({ "jsonrpc": "2.0", "id": 5, "method": "tools/call",
            "params": { "name": "history_get", "arguments": { "id": 42 } } }),
        ));
        let result = json_ext::field(&response, "result");
        assert_eq!(json_ext::field(result, "isError"), true);
        let document = json_ext::field(result, "structuredContent");
        assert_eq!(json_ext::field(document, "schemaVersion"), 1);
        let error = json_ext::field(document, "error");
        assert_eq!(json_ext::field(error, "category"), "invalid_arguments");
        assert_eq!(json_ext::field(error, "exitCode"), 2);
    }

    #[test]
    fn args_accessors_validate_types_and_lists() {
        let map = json!({
            "s": "text",
            "i": 7,
            "b": true,
            "list": ["a", "b"],
            "obj": { "one": "1", "two": 2, "three": false },
            "expect": [200, "3xx"],
        });
        let object = match map.as_object() {
            Some(object) => object,
            None => unreachable!(),
        };
        let args = Args(object);
        assert_eq!(ok(args.required("s")), "text");
        assert_eq!(ok(args.integer("i")), Some(7));
        assert!(ok(args.bool("b")));
        assert_eq!(ok(args.strings("list")), ["a", "b"]);
        assert_eq!(
            ok(args.vars("obj")),
            vec![
                ("one".to_owned(), "1".to_owned()),
                ("three".to_owned(), "false".to_owned()),
                ("two".to_owned(), "2".to_owned()),
            ]
        );
        assert_eq!(args.expect().unwrap().as_deref(), Some("200,3xx"));
        assert_eq!(ok(args.string("missing")), None);
        assert_eq!(ok(args.integer("missing")), None);
        assert!(!ok(args.bool("missing")));
        assert!(ok(args.strings("missing")).is_empty());
        assert_eq!(ok(args.object("missing")), None);
        let blank = json!({});
        let empty = match blank.as_object() {
            Some(object) => Args(object),
            None => unreachable!(),
        };
        assert!(ok(empty.expect()).is_none());
    }

    #[test]
    fn args_accessors_report_bad_types() {
        let map = json!({
            "i": "x",
            "b": "x",
            "s": 1,
            "list": [1],
            "obj": 1,
            "objbad": { "k": [] },
            "expect": 1,
            "expectbad": [true],
        });
        let object = match map.as_object() {
            Some(object) => object,
            None => unreachable!(),
        };
        let args = Args(object);
        assert!(args.required("missing").is_err());
        assert!(args.string("s").is_err());
        assert!(args.integer("i").is_err());
        assert!(args.bool("b").is_err());
        assert!(args.strings("list").is_err());
        assert!(args.object("obj").is_err());
        assert!(args.vars("objbad").is_err());
        assert!(args.expect().is_err());
        let bad_expect = json!({ "expect": [true] });
        let args = Args(match bad_expect.as_object() {
            Some(object) => object,
            None => unreachable!(),
        });
        assert!(args.expect().is_err());
        let string_expect = json!({ "expect": "2xx" });
        let args = Args(match string_expect.as_object() {
            Some(object) => object,
            None => unreachable!(),
        });
        assert_eq!(args.expect().unwrap().as_deref(), Some("2xx"));
    }

    #[test]
    fn run_mcp_reports_help_and_invalid_arguments() {
        assert_eq!(super::run_mcp(&["--help".to_owned()]), 0);
        assert_eq!(super::run_mcp(&["extra".to_owned()]), 2);
    }

    #[test]
    fn mcp_mode_and_frame_response_cover_edges() {
        assert_eq!(mcp_mode(&[]), super::McpMode::Serve);
        assert_eq!(mcp_mode(&["--help".to_owned()]), super::McpMode::Help);
        assert_eq!(mcp_mode(&["--bad".to_owned()]), super::McpMode::Invalid);
        assert!(frame_response(b"   \n", FrameKind::Normal).is_none());
        let oversized = some(frame_response(b"x", FrameKind::Oversized));
        assert_eq!(
            json_ext::field(json_ext::field(&oversized, "error"), "code"),
            -32700
        );
        assert!(frame_response(b"{}", FrameKind::Normal).is_none());
    }
}
