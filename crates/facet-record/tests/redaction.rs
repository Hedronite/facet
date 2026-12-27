//! P1a G2 / H3, H3a: one redactor on every output surface.
//!
//! These drive the shipped `facet` binary. Every value below is a canary,
//! not a credential, and no assertion message prints one.

#![cfg(unix)]

mod common;

use std::{
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    os::unix::fs::PermissionsExt,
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

const TOKEN: &str = "g2-token canary/1";
const PASS: &str = "g2-pass-canary";
const COOKIE: &str = "g2-cookie-canary";
const MINTED: &str = "g2-minted-canary";
const GH_TOKEN: &str = "g2-gh-canary";
const SECRET_KEY: &str = "g2-master-key-canary";
const STEMS: [&str; 6] = [
    "g2-token",
    "g2-pass",
    "g2-cookie",
    "g2-minted",
    "g2-gh",
    "g2-master-key",
];
const PROXY_VARS: [&str; 6] = [
    "HTTP_PROXY",
    "http_proxy",
    "HTTPS_PROXY",
    "https_proxy",
    "ALL_PROXY",
    "all_proxy",
];

#[derive(Clone, Copy)]
enum OutputFormat {
    Json,
    Human,
}

struct Echo {
    url: String,
    requests: Receiver<String>,
}

impl Echo {
    fn spawn(status: u16) -> TestResult<Self> {
        let listener = TcpListener::bind("127.0.0.1:0").map_err(|e| format!("bind: {e}"))?;
        let addr = listener.local_addr().map_err(|e| format!("addr: {e}"))?;
        let url = format!("http://{addr}");
        let (sender, requests) = mpsc::channel();
        thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { return };
                stream.set_read_timeout(Some(Duration::from_secs(5))).ok();
                let request = read_request(&mut stream);
                let body = format!("plain-body-marker\n{request}");
                let reason = if status >= 500 { "Server Error" } else { "OK" };
                let response = format!(
                    "HTTP/1.1 {status} {reason}\r\nContent-Type: text/plain\r\n\
                     Set-Cookie: sid={COOKIE}; Path=/\r\nX-Auth-Token: {MINTED}\r\n\
                     X-Plain: plain-header-value\r\nContent-Length: {}\r\n\
                     Connection: close\r\n\r\n{body}",
                    body.len()
                );
                if sender.send(request).is_err() {
                    return;
                }
                stream.write_all(response.as_bytes()).ok();
            }
        });
        Ok(Self { url, requests })
    }

    fn hit(&self, what: &str) -> TestResult<String> {
        let request = self
            .requests
            .recv_timeout(Duration::from_secs(5))
            .map_err(|e| format!("{what}: expected a request at this host ({e})"))?;
        self.untouched(what);
        Ok(request)
    }

    fn untouched(&self, what: &str) {
        assert!(
            self.requests.try_recv().is_err(),
            "{what}: a request reached this host"
        );
    }
}

fn read_request(stream: &mut impl Read) -> String {
    let mut request = Vec::new();
    let mut buffer = [0_u8; 4096];
    let head_end = loop {
        if let Some(end) = request.windows(4).position(|window| window == b"\r\n\r\n") {
            break end + 4;
        }
        match stream.read(&mut buffer) {
            Ok(0) | Err(_) => return String::from_utf8_lossy(&request).into_owned(),
            Ok(read) => {
                if let Some(chunk) = buffer.get(..read) {
                    request.extend_from_slice(chunk);
                }
            }
        }
    };
    let head =
        String::from_utf8_lossy(request.get(..head_end).unwrap_or_default()).to_ascii_lowercase();
    let length = head
        .lines()
        .find_map(|line| line.strip_prefix("content-length:"))
        .and_then(|value| value.trim().parse::<usize>().ok())
        .unwrap_or(0);
    while request.len() < head_end + length {
        match stream.read(&mut buffer) {
            Ok(0) | Err(_) => break,
            Ok(read) => {
                if let Some(chunk) = buffer.get(..read) {
                    request.extend_from_slice(chunk);
                }
            }
        }
    }
    String::from_utf8_lossy(&request).into_owned()
}

struct Run {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

struct Sandbox {
    dir: tempfile::TempDir,
    workspace: PathBuf,
}

impl Sandbox {
    fn new(collection_url: &str) -> TestResult<Self> {
        let dir = tempfile::tempdir().map_err(|e| format!("tempdir: {e}"))?;
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/redaction.yml");
        let source = std::fs::read_to_string(fixture).map_err(|e| format!("fixture: {e}"))?;
        let workspace = dir.path().join("workspace.yml");
        std::fs::write(
            &workspace,
            source.replace("__COLLECTION_URL__", collection_url),
        )
        .map_err(|e| format!("write workspace: {e}"))?;
        let bin = dir.path().join("bin");
        std::fs::create_dir(&bin).map_err(|e| format!("mkdir bin: {e}"))?;
        let gh = bin.join("gh");
        std::fs::write(&gh, format!("#!/bin/sh\necho '{GH_TOKEN}'\n"))
            .map_err(|e| format!("write gh: {e}"))?;
        std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755))
            .map_err(|e| format!("chmod gh: {e}"))?;
        Ok(Self { dir, workspace })
    }

    fn ws(&self) -> TestResult<&str> {
        self.workspace
            .to_str()
            .ok_or_else(|| "non-utf8 workspace path".to_owned())
    }

    fn facet(&self) -> Command {
        let root = self.dir.path();
        let mut command = Command::new(common::bins::shipped("facet"));
        command
            .env("FACET_GH", root.join("bin").join("gh"))
            .env_remove("FACET_GIT")
            .env_remove("FACET_NO_SUBPROCESS")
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
            .env_remove("GH_TOKEN")
            .env_remove("GITHUB_TOKEN")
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

    fn run(&self, arguments: &[&str]) -> TestResult<Run> {
        let output = self
            .facet()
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

    fn env_set(&self, name: &str, value: &str) -> TestResult {
        let ws = self.ws()?;
        let run = self.run(&[
            "env",
            "set",
            ws,
            "--environment",
            "local",
            "--name",
            name,
            "--value",
            value,
            "--secret",
            "--json",
        ])?;
        check_eq!(run.code, Some(0), "env set {name}");
        Ok(())
    }
}

fn assert_clean(what: &str, stream: &str, text: &str) {
    for stem in STEMS {
        assert!(!text.contains(stem), "{what}: a canary is in {stream}");
    }
}

fn assert_run_clean(what: &str, run: &Run) {
    assert_clean(what, "stdout", &run.stdout);
    assert_clean(what, "stderr", &run.stderr);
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

fn header<'a>(document: &'a Value, name: &str) -> Option<&'a str> {
    document
        .get("response")
        .and_then(|r| r.get("headers"))
        .and_then(Value::as_array)?
        .iter()
        .find(|header| {
            header
                .get("name")
                .and_then(Value::as_str)
                .is_some_and(|header| header.eq_ignore_ascii_case(name))
        })
        .and_then(|header| header.get("value").and_then(Value::as_str))
}

#[derive(Clone, Copy, Debug)]
enum Source {
    Store,
    Var,
}

impl Source {
    fn arguments(self, sandbox: &Sandbox) -> TestResult<Vec<String>> {
        match self {
            Self::Store => {
                sandbox.env_set("token", TOKEN)?;
                sandbox.env_set("pass", PASS)?;
                Ok(Vec::new())
            }
            Self::Var => Ok(vec![
                "--var".to_owned(),
                format!("token={TOKEN}"),
                "--var".to_owned(),
                format!("pass={PASS}"),
            ]),
        }
    }
}

fn request(
    sandbox: &Sandbox,
    item: &str,
    extra: &[String],
    format: OutputFormat,
) -> TestResult<Run> {
    let ws = sandbox.ws()?;
    let mut arguments = vec!["request", "run", ws, item, "--environment", "local"];
    arguments.extend(extra.iter().map(String::as_str));
    if matches!(format, OutputFormat::Json) {
        arguments.push("--json");
    }
    sandbox.run(&arguments)
}

fn assert_echo_json(what: &str, run: &Run, status: u16) -> TestResult {
    let document = parse_json(what, run)?;
    check_eq!(
        document
            .get("response")
            .and_then(|r| r.get("status"))
            .and_then(Value::as_u64),
        Some(u64::from(status)),
        "{what}"
    );
    check_eq!(
        header(&document, "x-plain"),
        Some("plain-header-value"),
        "{what}"
    );
    check_eq!(
        header(&document, "set-cookie"),
        Some("<redacted>"),
        "{what}"
    );
    check_eq!(
        header(&document, "x-auth-token"),
        Some("<redacted>"),
        "{what}"
    );
    for section in ["request", "response"] {
        let url = json_str(&document, &[section, "url"], what)?;
        check!(
            url.contains("t=<redacted>"),
            "{what}: query value not redacted"
        );
        check!(
            url.contains("plain=plain-query-value"),
            "{what}: plain query lost"
        );
    }
    Ok(())
}

fn assert_echo_controls(what: &str, run: &Run, format: OutputFormat, status: u16) -> TestResult {
    for plain in [
        "plain-header-value",
        "plain-body-marker",
        "plain-query-value",
        "plain-request-header",
        "plain-request-body",
    ] {
        check!(run.stdout.contains(plain), "{what}: {plain} should print");
    }
    check!(
        run.stdout.contains("<redacted>"),
        "{what}: nothing redacted"
    );
    if matches!(format, OutputFormat::Json) {
        return assert_echo_json(what, run, status);
    }
    let lower = run.stdout.to_ascii_lowercase();
    check!(lower.contains("set-cookie: <redacted>"), "{what}: cookie");
    check!(lower.contains("x-auth-token: <redacted>"), "{what}: minted");
    check!(lower.contains("final url: http://"), "{what}: final url");
    Ok(())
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
        let result = response.get("result").cloned().unwrap_or(Value::Null);
        Ok((line, result))
    }

    fn finish(mut self) -> TestResult {
        drop(self.stdin);
        let status = self.child.wait().map_err(|e| format!("wait mcp: {e}"))?;
        check!(status.success(), "clean EOF exits 0");
        Ok(())
    }
}

#[test]
fn live_run_and_5xx_redact_urls_headers_and_bodies() {
    let res = (|| -> TestResult {
        for status in [200, 500] {
            for source in [Source::Store, Source::Var] {
                for format in [OutputFormat::Human, OutputFormat::Json] {
                    let what = format!("run {status} from {source:?}");
                    let echo = Echo::spawn(status)?;
                    let sandbox = Sandbox::new(&echo.url)?;
                    let extra = source.arguments(&sandbox)?;
                    let run = request(&sandbox, "items/0", &extra, format)?;
                    assert_run_clean(&what, &run);
                    assert_eq!(run.code, Some(0), "{what}: exit");
                    assert!(
                        echo.hit(&what)?.contains(TOKEN),
                        "{what}: the token was sent"
                    );
                    assert_echo_controls(&what, &run, format, status)?;
                }
            }
        }
        Ok(())
    })();
    assert!(res.is_ok(), "{res:?}");
}

#[test]
fn dry_run_uses_the_same_redaction() {
    let res = (|| -> TestResult {
        for source in [Source::Store, Source::Var] {
            for format in [OutputFormat::Human, OutputFormat::Json] {
                let what = format!("dry run from {source:?}");
                let echo = Echo::spawn(200)?;
                let sandbox = Sandbox::new(&echo.url)?;
                let mut extra = source.arguments(&sandbox)?;
                extra.push("--dry-run".to_owned());
                let run = request(&sandbox, "items/0", &extra, format)?;
                assert_run_clean(&what, &run);
                assert_eq!(run.code, Some(0), "{what}: exit");
                echo.untouched(&what);
                for plain in [
                    "plain-request-header",
                    "plain-query-value",
                    "plain-request-body",
                ] {
                    assert!(run.stdout.contains(plain), "{what}: {plain} should print");
                }
                assert!(
                    run.stdout.contains("<redacted>"),
                    "{what}: nothing redacted"
                );
            }
        }
        Ok(())
    })();
    assert!(res.is_ok(), "{res:?}");
}

#[test]
fn transport_errors_are_redacted_on_stdout_and_stderr() {
    let res = (|| -> TestResult {
        for (item, redacted_in_message) in [("items/1", true), ("items/2", false)] {
            for source in [Source::Store, Source::Var] {
                for format in [OutputFormat::Human, OutputFormat::Json] {
                    let what = format!("unreachable {item} from {source:?}");
                    let sandbox = Sandbox::new("http://127.0.0.1:9")?;
                    let extra = source.arguments(&sandbox)?;
                    let run = request(&sandbox, item, &extra, format)?;
                    assert_run_clean(&what, &run);
                    assert_ne!(run.code, Some(0), "{what}: must fail");
                    let message = match format {
                        OutputFormat::Json => {
                            let document = parse_json(&what, &run)?;
                            assert_eq!(
                                json_str(&document, &["error", "category"], &what)?,
                                "network_execution",
                                "{what}"
                            );
                            json_str(&document, &["error", "message"], &what)?.to_owned()
                        }
                        OutputFormat::Human => {
                            assert!(run.stderr.contains("error["), "{what}: error line");
                            run.stderr.clone()
                        }
                    };
                    assert!(message.contains("127.0.0.1:9"), "{what}: the URL is named");
                    if redacted_in_message {
                        assert!(message.contains("t=<redacted>"), "{what}: query redacted");
                    }
                }
            }
        }
        Ok(())
    })();
    assert!(res.is_ok(), "{res:?}");
}

#[test]
fn replay_redacts_and_knows_the_token_it_sends() {
    let res = (|| -> TestResult {
        let what = "replay items/0";
        let echo = Echo::spawn(200)?;
        let sandbox = Sandbox::new(&echo.url)?;
        sandbox.env_set("token", TOKEN)?;
        let run = request(&sandbox, "items/0", &[], OutputFormat::Json)?;
        assert_run_clean(what, &run);
        assert_eq!(run.code, Some(0), "{what}: first run");
        assert!(echo.hit(what)?.contains(TOKEN), "{what}: run sends it");
        let run_id = json_str(&parse_json(what, &run)?, &["lattice", "runId"], what)?.to_owned();
        for format in [OutputFormat::Human, OutputFormat::Json] {
            let mut arguments = vec!["replay", run_id.as_str(), sandbox.ws()?];
            if matches!(format, OutputFormat::Json) {
                arguments.push("--json");
            }
            let replay = sandbox.run(&arguments)?;
            assert_run_clean(what, &replay);
            assert_eq!(replay.code, Some(0), "{what}: exit");
            assert!(echo.hit(what)?.contains(TOKEN), "{what}: replay sends it");
            assert!(replay.stdout.contains("plain-body-marker"), "{what}: body");
            assert!(replay.stdout.contains("<redacted>"), "{what}: redacted");
            if matches!(format, OutputFormat::Json) {
                let document = parse_json(what, &replay)?;
                assert_eq!(
                    json_str(&document, &["lattice", "replayedFrom"], what)?,
                    run_id
                );
                assert_eq!(
                    document
                        .get("lattice")
                        .and_then(|l| l.get("hashChanged"))
                        .and_then(Value::as_bool),
                    Some(false),
                    "{what}: hash unchanged"
                );
            }
        }
        Ok(())
    })();
    assert!(res.is_ok(), "{res:?}");
}

fn check_mcp_run_and_replay(mcp: &mut Mcp, echo: &Echo, ws: &str) -> TestResult {
    let (line, result) = mcp.call(
        "request_run",
        &json!({ "path": ws, "selector": "items/0", "environment": "local" }),
    )?;
    assert_clean("mcp request_run", "result", &line);
    check!(echo.hit("mcp request_run")?.contains(TOKEN), "run sends it");
    check_eq!(
        result.get("isError").and_then(Value::as_bool),
        Some(false),
        "request_run ok"
    );
    let doc = result.get("structuredContent").unwrap_or(&Value::Null);
    check_eq!(
        header(doc, "x-plain"),
        Some("plain-header-value"),
        "plain header"
    );
    check_eq!(
        header(doc, "set-cookie"),
        Some("<redacted>"),
        "set-cookie redacted"
    );
    let body = json_str(doc, &["response", "body", "content"], "mcp body")?;
    check!(
        body.contains("plain-body-marker") && body.contains("<redacted>"),
        "mcp body"
    );
    let run_id = json_str(doc, &["lattice", "runId"], "mcp runId")?.to_owned();
    let (line, result) = mcp.call("run_replay", &json!({ "id": run_id, "path": ws }))?;
    assert_clean("mcp run_replay", "result", &line);
    check!(
        echo.hit("mcp run_replay")?.contains(TOKEN),
        "replay sends it"
    );
    check_eq!(
        result.get("isError").and_then(Value::as_bool),
        Some(false),
        "replay ok"
    );
    Ok(())
}

#[test]
fn mcp_request_run_and_run_replay_are_redacted() {
    let res = (|| -> TestResult {
        let echo = Echo::spawn(200)?;
        let sandbox = Sandbox::new(&echo.url)?;
        sandbox.env_set("token", TOKEN)?;
        let ws = sandbox.ws()?.to_owned();
        let mut mcp = Mcp::start(&sandbox)?;
        check_mcp_run_and_replay(&mut mcp, &echo, &ws)?;
        let (line, result) = mcp.call(
            "request_run",
            &json!({ "path": ws, "selector": "items/1", "environment": "local" }),
        )?;
        assert_clean("mcp transport error", "result", &line);
        check_eq!(
            result.get("isError").and_then(Value::as_bool),
            Some(true),
            "error flag"
        );
        let msg = json_str(
            &result,
            &["structuredContent", "error", "message"],
            "mcp err",
        )?;
        check!(
            msg.contains("t=<redacted>"),
            "mcp transport error: query redacted"
        );
        mcp.finish()
    })();
    assert!(res.is_ok(), "{res:?}");
}

#[test]
fn plain_request_prints_headers_and_body_unchanged() {
    let res = (|| -> TestResult {
        for format in [OutputFormat::Human, OutputFormat::Json] {
            let what = "plain request";
            let echo = Echo::spawn(200)?;
            let sandbox = Sandbox::new(&echo.url)?;
            let run = request(&sandbox, "items/4", &[], format)?;
            assert_run_clean(what, &run);
            assert_eq!(run.code, Some(0), "{what}: exit");
            echo.hit(what)?;
            assert!(run.stdout.contains("plain-header-value"), "{what}: header");
            assert!(run.stdout.contains("plain-body-marker"), "{what}: body");
            assert!(
                run.stdout
                    .to_ascii_lowercase()
                    .contains("x-plain-request: plain-request-header"),
                "{what}: the echoed request header"
            );
            if matches!(format, OutputFormat::Json) {
                let document = parse_json(what, &run)?;
                assert_eq!(
                    json_str(&document, &["request", "url"], what)?,
                    format!("{}/plain", echo.url),
                    "{what}: url unchanged"
                );
                let body = json_str(&document, &["response", "body", "content"], what)?;
                assert!(!body.contains("<redacted>"), "{what}: nothing to redact");
            }
        }
        Ok(())
    })();
    assert!(res.is_ok(), "{res:?}");
}
