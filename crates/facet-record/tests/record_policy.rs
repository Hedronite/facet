//! P1a G3 / H4: the Facet-owned `facet:` key.
//!
//! Each case runs through the shipped `facet` binary for `request run`,
//! `replay` and MCP, in the bundled and the unbundled layout.

mod common;

use std::{
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    path::{Path, PathBuf},
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
    sync::mpsc::{self, Receiver},
    thread,
    time::Duration,
};

use serde_json::{Value, json};

type TestResult<T = ()> = Result<T, String>;

macro_rules! check {
    ($cond:expr, $($arg:tt)+) => {
        if !($cond) { return Err(format!($($arg)+)); }
    };
}
macro_rules! check_eq {
    ($a:expr, $b:expr, $($arg:tt)+) => {
        if $a != $b { return Err(format!("{}: {:?} != {:?}", format_args!($($arg)+), $a, $b)); }
    };
}
macro_rules! check_ne {
    ($a:expr, $b:expr, $($arg:tt)+) => {
        if $a == $b { return Err(format!("{}: {:?} == {:?}", format_args!($($arg)+), $a, $b)); }
    };
}

const VALUE_CANARY: &str = "g3-value-canary";
const SECRET_KEY: &str = "g3-master-key-canary";
const PROXY_VARS: [&str; 6] = [
    "HTTP_PROXY",
    "http_proxy",
    "HTTPS_PROXY",
    "https_proxy",
    "ALL_PROXY",
    "all_proxy",
];
const OK: &[u8] = b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\
      Content-Length: 17\r\nConnection: close\r\n\r\n{\"g3\":\"response\"}";

struct Host {
    url: String,
    requests: Receiver<String>,
}

impl Host {
    fn spawn() -> TestResult<Self> {
        let listener = TcpListener::bind("127.0.0.1:0").map_err(|e| format!("bind: {e}"))?;
        let addr = listener.local_addr().map_err(|e| format!("addr: {e}"))?;
        let url = format!("http://{addr}");
        let (sender, requests) = mpsc::channel();
        thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { return };
                stream.set_read_timeout(Some(Duration::from_secs(5))).ok();
                let mut head = Vec::new();
                let mut buffer = [0_u8; 4096];
                while !head.windows(4).any(|window| window == b"\r\n\r\n") {
                    match stream.read(&mut buffer) {
                        Ok(0) | Err(_) => break,
                        Ok(read) => {
                            if let Some(chunk) = buffer.get(..read) {
                                head.extend_from_slice(chunk);
                            }
                        }
                    }
                }
                let line = String::from_utf8_lossy(&head)
                    .lines()
                    .next()
                    .unwrap_or_default()
                    .to_owned();
                if sender.send(line).is_err() {
                    return;
                }
                stream.write_all(OK).ok();
            }
        });
        Ok(Self { url, requests })
    }

    fn hit(&self, what: &str) -> TestResult {
        self.requests
            .recv_timeout(Duration::from_secs(5))
            .map_err(|e| format!("{what}: expected a request at this host ({e})"))?;
        self.untouched(what);
        Ok(())
    }

    fn untouched(&self, what: &str) {
        assert!(
            self.requests.try_recv().is_err(),
            "{what}: a request reached this host"
        );
    }
}

#[derive(Clone, Copy, Debug)]
enum Layout {
    Bundled,
    Unbundled,
}

#[derive(Clone, Copy, Debug)]
enum Level {
    Collection,
    Item,
}

#[derive(Clone, Copy, Debug, Default)]
struct Shape<'a> {
    collection: Option<&'a str>,
    item: Option<&'a str>,
    extras: bool,
}

impl<'a> Shape<'a> {
    fn at(level: Level, value: &'a str) -> Self {
        match level {
            Level::Collection => Self {
                collection: Some(value),
                ..Self::default()
            },
            Level::Item => Self {
                item: Some(value),
                ..Self::default()
            },
        }
    }
}

struct Run {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

struct Sandbox {
    dir: tempfile::TempDir,
    layout: Layout,
    url: String,
    workspace: PathBuf,
}

impl Sandbox {
    fn new(layout: Layout, url: &str, shape: Shape<'_>) -> TestResult<Self> {
        let dir = tempfile::tempdir().map_err(|e| format!("tempdir: {e}"))?;
        let workspace = match layout {
            Layout::Bundled => dir.path().join("workspace.yml"),
            Layout::Unbundled => dir.path().join("collection"),
        };
        let sandbox = Self {
            dir,
            layout,
            url: url.to_owned(),
            workspace,
        };
        sandbox.write(shape)?;
        Ok(sandbox)
    }

    fn write(&self, shape: Shape<'_>) -> TestResult {
        let header = build_header(self.layout, shape);
        let one = build_one(&self.url, shape);
        let two = format!(
            "info:\n  name: Two\n  type: http\n  seq: 2\nhttp:\n  method: GET\n  url: \"{}/two\"\n",
            self.url
        );
        match self.layout {
            Layout::Bundled => {
                let items = [one, two]
                    .iter()
                    .map(|item| {
                        let mut lines = item.lines();
                        let first = lines.next().unwrap_or_default();
                        let rest: String = lines.map(|line| format!("    {line}\n")).collect();
                        format!("  - {first}\n{rest}")
                    })
                    .collect::<String>();
                std::fs::write(&self.workspace, format!("{header}items:\n{items}"))
                    .map_err(|e| format!("write bundled: {e}"))?;
            }
            Layout::Unbundled => {
                std::fs::create_dir_all(&self.workspace).map_err(|e| format!("mkdir: {e}"))?;
                std::fs::write(self.workspace.join("opencollection.yml"), header)
                    .map_err(|e| format!("write collection: {e}"))?;
                std::fs::write(self.workspace.join("one.yml"), one)
                    .map_err(|e| format!("write one: {e}"))?;
                std::fs::write(self.workspace.join("two.yml"), two)
                    .map_err(|e| format!("write two: {e}"))?;
            }
        }
        Ok(())
    }

    fn ws(&self) -> TestResult<&str> {
        self.workspace
            .to_str()
            .ok_or_else(|| "non-utf8 workspace path".to_owned())
    }

    fn root(&self) -> &Path {
        match self.layout {
            Layout::Bundled => self.dir.path(),
            Layout::Unbundled => &self.workspace,
        }
    }

    fn facet(&self) -> Command {
        let root = self.dir.path();
        let mut command = Command::new(common::bins::shipped("facet"));
        command
            .env("FACET_DATA_DIR", root.join("machine"))
            .env("FACET_CONFIG_DIR", root.join("config"))
            .env("FACET_SECRET_KEY", SECRET_KEY)
            .env_remove("FACET_ACTOR")
            .env_remove("FACET_SESSION")
            .env_remove("FACET_NO_RECORD")
            .env_remove("FACET_KUBECONFIG")
            .env_remove("FACET_KUBE_CONTEXT")
            .env_remove("FACET_HEDRON_DB")
            .env_remove("FACET_HEDRON_TOKEN")
            .env_remove("HERDR_WORKSPACE_ID")
            .env_remove("HERDR_TAB_ID")
            .env_remove("HERDR_PANE_ID")
            .env_remove("NO_PROXY")
            .env_remove("no_proxy")
            .current_dir(root);
        for name in PROXY_VARS {
            command.env_remove(name);
        }
        command
    }

    fn run_with(&self, arguments: &[&str], env: &[(&str, &str)]) -> TestResult<Run> {
        let mut command = self.facet();
        for (name, value) in env {
            command.env(name, value);
        }
        let output = command
            .args(arguments)
            .stdin(Stdio::null())
            .output()
            .map_err(|e| format!("facet run: {e}"))?;
        Ok(Run {
            code: output.status.code(),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        })
    }

    fn run(&self, arguments: &[&str]) -> TestResult<Run> {
        self.run_with(arguments, &[])
    }

    fn selector(&self, name: &str) -> TestResult<String> {
        let run = self.run(&["request", "list", self.ws()?, "--json"])?;
        check_eq!(run.code, Some(0), "request list");
        let list: Value =
            serde_json::from_str(&run.stdout).map_err(|e| format!("list JSON: {e}"))?;
        list.get("requests")
            .and_then(Value::as_array)
            .and_then(|requests| {
                requests
                    .iter()
                    .find(|request| request.get("name").and_then(Value::as_str) == Some(name))
                    .and_then(|request| request.get("selector").and_then(Value::as_str))
            })
            .map(str::to_owned)
            .ok_or_else(|| format!("no request named {name}"))
    }

    fn request(&self, name: &str, extra: &[&str], env: &[(&str, &str)]) -> TestResult<Run> {
        let selector = self.selector(name)?;
        let mut arguments = vec![
            "request",
            "run",
            self.ws()?,
            selector.as_str(),
            "--inline-body-max",
            "0",
            "--json",
        ];
        arguments.extend_from_slice(extra);
        self.run_with(&arguments, env)
    }

    fn rows(&self) -> TestResult<usize> {
        let run = self.run(&["history", self.ws()?, "--json"])?;
        check_eq!(run.code, Some(0), "history");
        let history: Value =
            serde_json::from_str(&run.stdout).map_err(|e| format!("history JSON: {e}"))?;
        Ok(history
            .get("runs")
            .and_then(Value::as_array)
            .map_or(0, Vec::len))
    }

    fn blobs(&self) -> usize {
        std::fs::read_dir(self.root().join(".facet/blobs")).map_or(0, |entries| {
            entries
                .filter_map(Result::ok)
                .filter(|entry| !entry.file_name().to_string_lossy().starts_with('.'))
                .count()
        })
    }

    fn counts(&self) -> TestResult<(usize, usize)> {
        Ok((self.rows()?, self.blobs()))
    }
}

fn build_header(layout: Layout, shape: Shape<'_>) -> String {
    let mut header = "opencollection: 1.0.0\ninfo:\n  name: Record policy fixture\n".to_owned();
    header.push_str(match layout {
        Layout::Bundled => "bundled: true\n",
        Layout::Unbundled => "bundled: false\n",
    });
    if let Some(value) = shape.collection {
        header.push_str(&format!("facet: {value}\n"));
    }
    if shape.extras {
        header.push_str("x-vendor:\n  anything: g3-plain\n");
    }
    header
}

fn build_one(url: &str, shape: Shape<'_>) -> String {
    let mut one = format!(
        "info:\n  name: One\n  type: http\n  seq: 1\nhttp:\n  method: POST\n  \
         url: \"{url}/one\"\n  body:\n    type: json\n    data: '{{\"g3\":\"request\"}}'\n"
    );
    if let Some(value) = shape.item {
        one.push_str(&format!("facet: {value}\n"));
    }
    if shape.extras {
        one.push_str("x-note: keep me\n");
    }
    one
}

fn parse_json(what: &str, run: &Run) -> TestResult<Value> {
    serde_json::from_str(&run.stdout)
        .map_err(|error| format!("{what}: stdout should be JSON ({error})"))
}

fn json_str<'a>(value: &'a Value, path: &[&str], what: &str) -> TestResult<&'a str> {
    path.iter()
        .try_fold(value, |acc, key| acc.get(key))
        .and_then(Value::as_str)
        .ok_or_else(|| format!("{what}: missing string field"))
}

fn assert_no_canary(what: &str, stream: &str, text: &str) {
    assert!(
        !text.contains(VALUE_CANARY),
        "{what}: the facet value is echoed in {stream}"
    );
}

struct Mcp {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    next_id: u64,
}

impl Mcp {
    fn start(sandbox: &Sandbox) -> TestResult<Self> {
        let mut child = sandbox
            .facet()
            .arg("mcp")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("spawn mcp: {e}"))?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| "missing stdin".to_owned())?;
        let stdout = BufReader::new(
            child
                .stdout
                .take()
                .ok_or_else(|| "missing stdout".to_owned())?,
        );
        Ok(Self {
            child,
            stdin,
            stdout,
            next_id: 1,
        })
    }

    fn call(&mut self, name: &str, arguments: &Value) -> TestResult<(String, Value)> {
        let id = self.next_id;
        self.next_id += 1;
        let mut message = json!({
            "jsonrpc": "2.0", "id": id, "method": "tools/call",
            "params": { "name": name, "arguments": arguments },
        })
        .to_string();
        message.push('\n');
        self.stdin
            .write_all(message.as_bytes())
            .map_err(|e| format!("{name}: write: {e}"))?;
        self.stdin
            .flush()
            .map_err(|e| format!("{name}: flush: {e}"))?;
        let mut line = String::new();
        let read = self
            .stdout
            .read_line(&mut line)
            .map_err(|e| format!("{name}: read: {e}"))?;
        check!(read > 0, "{name}: server closed stdout");
        let response: Value =
            serde_json::from_str(&line).map_err(|e| format!("{name}: response not JSON ({e})"))?;
        check_eq!(
            response.get("id").and_then(Value::as_u64),
            Some(id),
            "{name}: id"
        );
        Ok((line, response.get("result").cloned().unwrap_or(Value::Null)))
    }

    fn finish(mut self) -> TestResult {
        drop(self.stdin);
        let status = self.child.wait().map_err(|e| format!("wait mcp: {e}"))?;
        check!(status.success(), "clean EOF exits 0");
        Ok(())
    }
}

type Flag<'a> = (&'a str, &'a [&'a str], &'a [(&'a str, &'a str)]);

const LAYOUTS: [Layout; 2] = [Layout::Bundled, Layout::Unbundled];
const POLICIES: [(Level, &str); 2] = [
    (Level::Collection, "{ record: never }"),
    (Level::Item, "{ record: false }"),
];

#[derive(Clone, Copy)]
enum KeyKind {
    Unknown,
    Other,
}

fn invalid_cases() -> Vec<(&'static str, Level, KeyKind, String)> {
    let unk = format!("{{ record: never, g3-unknown: {VALUE_CANARY} }}");
    let item_unk = format!("{{ record: false, g3-unknown: {VALUE_CANARY} }}");
    let arr = format!("{{ record: [{VALUE_CANARY}] }}");
    let val = format!("{{ record: {VALUE_CANARY} }}");
    let raw = VALUE_CANARY.to_owned();
    vec![
        (
            "collection unknown key",
            Level::Collection,
            KeyKind::Unknown,
            unk,
        ),
        (
            "collection wrong type",
            Level::Collection,
            KeyKind::Other,
            arr,
        ),
        (
            "collection unknown value",
            Level::Collection,
            KeyKind::Other,
            val.clone(),
        ),
        (
            "collection key not a mapping",
            Level::Collection,
            KeyKind::Other,
            raw.clone(),
        ),
        ("item unknown key", Level::Item, KeyKind::Unknown, item_unk),
        ("item wrong type", Level::Item, KeyKind::Other, val),
        ("item key not a mapping", Level::Item, KeyKind::Other, raw),
    ]
}

fn assert_invalid(what: &str, kind: KeyKind, error: &Value, line: &str) {
    assert_no_canary(what, "output", line);
    assert_eq!(
        error.get("category").and_then(Value::as_str),
        Some("facet_key_invalid"),
        "{what}"
    );
    assert_ne!(
        error.get("exitCode").and_then(Value::as_i64),
        Some(0),
        "{what}: non-zero"
    );
    let path = error
        .get("details")
        .and_then(|d| d.get("path"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    assert!(path.contains("facet"), "{what}: details name the key path");
    if matches!(kind, KeyKind::Unknown) {
        assert!(path.contains("g3-unknown"), "{what}: unknown key named");
    }
}

fn check_policy_combo(layout: Layout, level: Level, value: &str) -> TestResult {
    let host = Host::spawn()?;
    let sandbox = Sandbox::new(layout, &host.url, Shape::at(level, value))?;
    let flags: [Flag<'_>; 3] = [
        ("no flag", &[], &[]),
        ("--no-record", &["--no-record"], &[]),
        ("FACET_NO_RECORD", &[], &[("FACET_NO_RECORD", "1")]),
    ];
    for (flag, extra, env) in flags {
        let what = format!("{level:?} policy, {layout:?}, {flag}");
        let run = sandbox.request("One", extra, env)?;
        check_eq!(run.code, Some(0), "{what}: run succeeds");
        host.hit(&what)?;
        check_eq!(
            parse_json(&what, &run)?
                .get("lattice")
                .and_then(|l| l.get("recorded"))
                .and_then(Value::as_bool),
            Some(false),
            "{what}"
        );
        check_eq!(sandbox.counts()?, (0, 0), "{what}: no row, no blob");
    }
    check_policy_mcp(&sandbox, &host, layout, level)
}

fn check_policy_mcp(sandbox: &Sandbox, host: &Host, layout: Layout, level: Level) -> TestResult {
    let ws = sandbox.ws()?.to_owned();
    let selector = sandbox.selector("One")?;
    let mut mcp = Mcp::start(sandbox)?;
    for no_record in [false, true] {
        let what = format!("{level:?} policy, {layout:?}, MCP noRecord {no_record}");
        let (_, result) = mcp.call(
            "request_run",
            &json!({ "path": ws, "selector": selector, "noRecord": no_record }),
        )?;
        check_eq!(
            result.get("isError").and_then(Value::as_bool),
            Some(false),
            "{what}"
        );
        host.hit(&what)?;
        check_eq!(
            result
                .get("structuredContent")
                .and_then(|s| s.get("lattice"))
                .and_then(|l| l.get("recorded"))
                .and_then(Value::as_bool),
            Some(false),
            "{what}"
        );
        check_eq!(sandbox.counts()?, (0, 0), "{what}: no row, no blob");
    }
    mcp.finish()?;
    if matches!(level, Level::Item) {
        let what = format!("item policy, {layout:?}, the other item");
        let run = sandbox.request("Two", &[], &[])?;
        check_eq!(run.code, Some(0), "{what}");
        host.hit(&what)?;
        check_eq!(sandbox.rows()?, 1, "{what}: one row");
    }
    Ok(())
}

fn assert_invalid_run_modes(
    sandbox: &Sandbox,
    host: &Host,
    what: &str,
    kind: KeyKind,
    selector: &str,
) -> TestResult {
    let ws = sandbox.ws()?;
    for args in [
        vec!["request", "run", ws, selector, "--json"],
        vec!["request", "run", ws, selector],
    ] {
        let run = sandbox.run(&args)?;
        assert_no_canary(what, "stderr", &run.stderr);
        assert_no_canary(what, "stdout", &run.stdout);
        let code = run.code.ok_or_else(|| format!("{what}: signalled"))?;
        check_ne!(code, 0, "{what}: non-zero");
        if args.contains(&"--json") {
            let env = parse_json(what, &run)?;
            let err = env.get("error").unwrap_or(&Value::Null);
            assert_invalid(what, kind, err, &run.stdout);
            check_eq!(
                err.get("exitCode").and_then(Value::as_i64),
                Some(i64::from(code)),
                "{what}"
            );
        } else {
            check!(
                run.stderr.contains("error[facet_key_invalid]"),
                "{what}: error line"
            );
        }
        host.untouched(what);
    }
    Ok(())
}

fn check_invalid_combo(
    layout: Layout,
    case: &str,
    level: Level,
    kind: KeyKind,
    value: &str,
) -> TestResult {
    let what = format!("{case}, {layout:?}");
    let host = Host::spawn()?;
    let sandbox = Sandbox::new(layout, &host.url, Shape::default())?;
    let first = sandbox.request("One", &[], &[])?;
    check_eq!(first.code, Some(0), "{what}: first run");
    host.hit(&what)?;
    let run_id = json_str(&parse_json(&what, &first)?, &["lattice", "runId"], &what)?.to_owned();
    let selector = sandbox.selector("One")?;
    let before = sandbox.counts()?;
    sandbox.write(Shape::at(level, value))?;
    assert_invalid_run_modes(&sandbox, &host, &what, kind, &selector)?;
    check_invalid_replay_and_mcp(
        &sandbox,
        &host,
        &InvalidCtx {
            what: &what,
            kind,
            run_id: &run_id,
            selector: &selector,
            before,
        },
    )
}

struct InvalidCtx<'a> {
    what: &'a str,
    kind: KeyKind,
    run_id: &'a str,
    selector: &'a str,
    before: (usize, usize),
}

fn check_invalid_replay_and_mcp(
    sandbox: &Sandbox,
    host: &Host,
    ctx: &InvalidCtx<'_>,
) -> TestResult {
    let ws = sandbox.ws()?;
    let what = ctx.what;
    let replay = sandbox.run(&["replay", ctx.run_id, ws, "--json"])?;
    assert_no_canary(what, "stderr", &replay.stderr);
    check_ne!(replay.code, Some(0), "{what}: replay non-zero");
    let err = parse_json(what, &replay)?
        .get("error")
        .cloned()
        .unwrap_or(Value::Null);
    assert_invalid(what, ctx.kind, &err, &replay.stdout);
    host.untouched(what);
    let mut mcp = Mcp::start(sandbox)?;
    for (tool, arguments) in [
        (
            "request_run",
            json!({ "path": ws, "selector": ctx.selector }),
        ),
        ("run_replay", json!({ "id": ctx.run_id, "path": ws })),
    ] {
        let (line, result) = mcp.call(tool, &arguments)?;
        check_eq!(
            result.get("isError").and_then(Value::as_bool),
            Some(true),
            "{what}: {tool}"
        );
        let err = result
            .get("structuredContent")
            .and_then(|s| s.get("error"))
            .unwrap_or(&Value::Null);
        assert_invalid(what, ctx.kind, err, &line);
        host.untouched(what);
    }
    mcp.finish()?;
    check_eq!(sandbox.counts()?, ctx.before, "{what}: nothing recorded");
    Ok(())
}

#[test]
fn recording_still_happens_without_the_key() {
    let res = (|| -> TestResult {
        for layout in LAYOUTS {
            let what = format!("no key, {layout:?}");
            let host = Host::spawn()?;
            let sandbox = Sandbox::new(layout, &host.url, Shape::default())?;
            let run = sandbox.request("One", &[], &[])?;
            assert_eq!(run.code, Some(0), "{what}: run");
            host.hit(&what)?;
            let (rows, blobs) = sandbox.counts()?;
            assert_eq!(rows, 1, "{what}: one row");
            assert!(blobs > 0, "{what}: bodies placed as blobs");
            assert_eq!(
                parse_json(&what, &run)?
                    .get("lattice")
                    .and_then(|l| l.get("recorded"))
                    .and_then(Value::as_bool),
                Some(true),
                "{what}"
            );
        }
        Ok(())
    })();
    assert!(res.is_ok(), "{res:?}");
}

#[test]
fn record_policy_writes_no_row_and_no_blob_whatever_the_flags() {
    let res = (|| -> TestResult {
        for layout in LAYOUTS {
            for (level, value) in POLICIES {
                check_policy_combo(layout, level, value)?;
            }
        }
        Ok(())
    })();
    assert!(res.is_ok(), "{res:?}");
}

fn check_replay_policy(layout: Layout, level: Level, value: &str) -> TestResult {
    let what = format!("replay under {level:?} policy, {layout:?}");
    let host = Host::spawn()?;
    let sandbox = Sandbox::new(layout, &host.url, Shape::default())?;
    let run = sandbox.request("One", &[], &[])?;
    check_eq!(run.code, Some(0), "{what}: first run");
    host.hit(&what)?;
    let run_id = json_str(&parse_json(&what, &run)?, &["lattice", "runId"], &what)?.to_owned();
    let before = sandbox.counts()?;
    sandbox.write(Shape::at(level, value))?;
    let ws = sandbox.ws()?;
    let replay = sandbox.run(&["replay", &run_id, ws, "--json"])?;
    check_eq!(replay.code, Some(0), "{what}: replay succeeds");
    host.hit(&what)?;
    check_eq!(
        parse_json(&what, &replay)?
            .get("lattice")
            .and_then(|l| l.get("recorded"))
            .and_then(Value::as_bool),
        Some(false),
        "{what}"
    );
    check_eq!(sandbox.counts()?, before, "{what}: nothing new");
    let mut mcp = Mcp::start(&sandbox)?;
    let (_, result) = mcp.call("run_replay", &json!({ "id": run_id, "path": ws }))?;
    check_eq!(
        result.get("isError").and_then(Value::as_bool),
        Some(false),
        "{what}: MCP"
    );
    host.hit(&what)?;
    check_eq!(sandbox.counts()?, before, "{what}: nothing new from MCP");
    mcp.finish()
}

#[test]
fn record_policy_also_stops_replay_recording() {
    let res = (|| -> TestResult {
        for layout in LAYOUTS {
            for (level, value) in POLICIES {
                check_replay_policy(layout, level, value)?;
            }
        }
        Ok(())
    })();
    assert!(res.is_ok(), "{res:?}");
}

#[test]
fn invalid_facet_key_is_refused_before_anything_is_sent() {
    let res = (|| -> TestResult {
        for layout in LAYOUTS {
            for (case, level, kind, value) in invalid_cases() {
                check_invalid_combo(layout, case, level, kind, &value)?;
            }
        }
        Ok(())
    })();
    assert!(res.is_ok(), "{res:?}");
}

#[test]
fn unknown_keys_outside_facet_are_still_accepted() {
    let res = (|| -> TestResult {
        for layout in LAYOUTS {
            let what = format!("extras, {layout:?}");
            let host = Host::spawn()?;
            let sandbox = Sandbox::new(
                layout,
                &host.url,
                Shape {
                    extras: true,
                    ..Shape::default()
                },
            )?;
            let run = sandbox.request("One", &[], &[])?;
            assert_eq!(run.code, Some(0), "{what}: run");
            host.hit(&what)?;
            let run_id =
                json_str(&parse_json(&what, &run)?, &["lattice", "runId"], &what)?.to_owned();
            let ws = sandbox.ws()?;
            let replay = sandbox.run(&["replay", &run_id, ws, "--json"])?;
            assert_eq!(replay.code, Some(0), "{what}: replay");
            host.hit(&what)?;
            let mut mcp = Mcp::start(&sandbox)?;
            let (_, result) = mcp.call(
                "request_run",
                &json!({ "path": ws, "selector": sandbox.selector("One")? }),
            )?;
            assert_eq!(
                result.get("isError").and_then(Value::as_bool),
                Some(false),
                "{what}: MCP"
            );
            host.hit(&what)?;
            mcp.finish()?;
            assert_eq!(sandbox.rows()?, 3, "{what}: every send recorded");
        }
        Ok(())
    })();
    assert!(res.is_ok(), "{res:?}");
}

#[test]
fn a_yaml_round_trip_keeps_the_facet_key() {
    let res = (|| -> TestResult {
        for layout in LAYOUTS {
            for (level, value) in POLICIES {
                check_round_trip(layout, level, value)?;
            }
        }
        Ok(())
    })();
    assert!(res.is_ok(), "{res:?}");
}

fn policy_file(sandbox: &Sandbox, layout: Layout, level: Level) -> std::path::PathBuf {
    match (layout, level) {
        (Layout::Bundled, _) => sandbox.workspace.clone(),
        (Layout::Unbundled, Level::Collection) => sandbox.workspace.join("opencollection.yml"),
        (Layout::Unbundled, Level::Item) => sandbox.workspace.join("one.yml"),
    }
}

fn check_round_trip(layout: Layout, level: Level, value: &str) -> TestResult {
    let what = format!("round trip, {level:?} policy, {layout:?}");
    let host = Host::spawn()?;
    let shape = Shape {
        extras: true,
        ..Shape::at(level, value)
    };
    let sandbox = Sandbox::new(layout, &host.url, shape)?;
    let selector = sandbox.selector("One")?;
    let set = sandbox.run(&[
        "request",
        "set",
        sandbox.ws()?,
        &selector,
        "--name",
        "One",
        "--json",
    ])?;
    check_eq!(set.code, Some(0), "{what}: request set");
    let source = std::fs::read_to_string(policy_file(&sandbox, layout, level))
        .map_err(|e| format!("read yaml: {e}"))?;
    let expected = if matches!(level, Level::Collection) {
        "record: never"
    } else {
        "record: false"
    };
    check!(
        source.contains("facet:") && source.contains(expected),
        "{what}: facet key kept"
    );
    check!(
        source.contains("x-vendor") || source.contains("x-note"),
        "{what}: extras kept"
    );
    let run = sandbox.request("One", &[], &[])?;
    check_eq!(run.code, Some(0), "{what}: run");
    host.hit(&what)?;
    check_eq!(sandbox.counts()?, (0, 0), "{what}: still not recorded");
    Ok(())
}
