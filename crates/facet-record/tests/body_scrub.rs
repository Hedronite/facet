//! P1a G4 / H5a: request bodies are scrubbed of known secrets at write.
//!
//! These drive the shipped `facet` binary. Every value below is a canary,
//! and no assertion message prints one.

mod common;

use std::{
    io::{Read, Write},
    net::TcpListener,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::mpsc::{self, Receiver},
    thread,
    time::Duration,
};

use serde_json::Value;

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

const TOKEN: &str = "g4-token canary&/=+1";
const TOKEN_FORM: &str = "g4-token+canary%26%2F%3D%2B1";
const STEM: &str = "g4-token";
const SECRET_KEY: &str = "g4-master-key-canary";
const PROXY_VARS: [&str; 6] = [
    "HTTP_PROXY",
    "http_proxy",
    "HTTPS_PROXY",
    "https_proxy",
    "ALL_PROXY",
    "all_proxy",
];
const OK: &[u8] = b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\
      Content-Length: 11\r\nConnection: close\r\n\r\n{\"g4\":\"ok\"}";

struct Host {
    url: String,
    bodies: Receiver<Vec<u8>>,
}

impl Host {
    fn spawn() -> TestResult<Self> {
        let listener = TcpListener::bind("127.0.0.1:0").map_err(|e| format!("bind: {e}"))?;
        let addr = listener.local_addr().map_err(|e| format!("addr: {e}"))?;
        let url = format!("http://{addr}");
        let (sender, bodies) = mpsc::channel();
        thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { return };
                stream.set_read_timeout(Some(Duration::from_secs(5))).ok();
                if sender.send(read_body(&mut stream)).is_err() {
                    return;
                }
                stream.write_all(OK).ok();
            }
        });
        Ok(Self { url, bodies })
    }

    fn body(&self, what: &str) -> TestResult<Vec<u8>> {
        let body = self
            .bodies
            .recv_timeout(Duration::from_secs(5))
            .map_err(|e| format!("{what}: expected a request at this host ({e})"))?;
        check!(
            self.bodies.try_recv().is_err(),
            "{what}: more than one request at this host"
        );
        Ok(body)
    }
}

fn read_body(stream: &mut impl Read) -> Vec<u8> {
    let mut request = Vec::new();
    let mut buffer = [0_u8; 4096];
    let head_end = loop {
        if let Some(end) = request.windows(4).position(|window| window == b"\r\n\r\n") {
            break end + 4;
        }
        match stream.read(&mut buffer) {
            Ok(0) | Err(_) => return Vec::new(),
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
    request.split_off(head_end)
}

struct Run {
    code: Option<i32>,
    stdout: String,
}

struct Sandbox {
    dir: tempfile::TempDir,
    workspace: PathBuf,
}

impl Sandbox {
    fn new(collection_url: &str) -> TestResult<Self> {
        Self::with_fixture(collection_url, "body_scrub.yml")
    }

    fn with_fixture(collection_url: &str, fixture: &str) -> TestResult<Self> {
        let dir = tempfile::tempdir().map_err(|e| format!("tempdir: {e}"))?;
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures")
            .join(fixture);
        let source = std::fs::read_to_string(fixture).map_err(|e| format!("fixture: {e}"))?;
        let workspace = dir.path().join("workspace.yml");
        std::fs::write(
            &workspace,
            source.replace("__COLLECTION_URL__", collection_url),
        )
        .map_err(|e| format!("write workspace: {e}"))?;
        Ok(Self { dir, workspace })
    }

    fn ws(&self) -> TestResult<&str> {
        self.workspace
            .to_str()
            .ok_or_else(|| "non-utf8 workspace path".to_owned())
    }

    fn run(&self, arguments: &[&str]) -> TestResult<Run> {
        let output = self.output(arguments)?;
        let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
        let label = arguments.first().copied().unwrap_or_default();
        assert_clean(&format!("facet {label}"), "stderr", &output.stderr);
        Ok(Run {
            code: output.status.code(),
            stdout,
        })
    }

    fn output(&self, arguments: &[&str]) -> TestResult<std::process::Output> {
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
            .args(arguments)
            .stdin(Stdio::null())
            .output()
            .map_err(|e| format!("facet run: {e}"))
    }

    fn json(&self, what: &str, arguments: &[&str]) -> TestResult<Value> {
        let run = self.run(arguments)?;
        check_eq!(run.code, Some(0), "{what}: exit");
        assert_clean(what, "stdout", run.stdout.as_bytes());
        serde_json::from_str(&run.stdout)
            .map_err(|error| format!("{what}: stdout should be JSON ({error})"))
    }

    fn assert_store_clean(&self, what: &str) -> TestResult {
        let files = self.store_files()?;
        for (name, bytes) in &files {
            assert_clean(what, name, bytes);
        }
        check!(!files.is_empty(), "{what}: the store was written");
        Ok(())
    }

    fn store_files(&self) -> TestResult<Vec<(String, Vec<u8>)>> {
        let mut pending = vec![self.dir.path().to_owned()];
        let mut files = Vec::new();
        while let Some(dir) = pending.pop() {
            let entries = std::fs::read_dir(&dir).map_err(|e| format!("read_dir: {e}"))?;
            for entry in entries.filter_map(Result::ok) {
                let path = entry.path();
                if path.is_dir() {
                    pending.push(path);
                } else if path != self.workspace {
                    let bytes = std::fs::read(&path).unwrap_or_default();
                    let name = path
                        .strip_prefix(self.dir.path())
                        .unwrap_or(&path)
                        .display()
                        .to_string();
                    files.push((name, bytes));
                }
            }
        }
        Ok(files)
    }
}

fn assert_clean(what: &str, place: &str, bytes: &[u8]) {
    assert!(
        find(bytes, STEM).is_none(),
        "{what}: the token is in {place}"
    );
}

fn find(bytes: &[u8], needle: &str) -> Option<usize> {
    bytes
        .windows(needle.len())
        .position(|window| window == needle.as_bytes())
}

fn json_str<'a>(value: &'a Value, path: &[&str], what: &str) -> TestResult<&'a str> {
    path.iter()
        .try_fold(value, |acc, key| acc.get(key))
        .and_then(Value::as_str)
        .ok_or_else(|| format!("{what}: missing string field"))
}

#[derive(Clone, Copy, Debug)]
enum Source {
    Store,
    Var,
}

#[derive(Clone, Copy)]
enum RowKind {
    Secret,
    Plain,
}

struct Body {
    item: &'static str,
    sent: &'static str,
    plain: &'static str,
}

const BODIES: [Body; 2] = [
    Body {
        item: "items/0",
        sent: TOKEN,
        plain: "g4-plain-body",
    },
    Body {
        item: "items/1",
        sent: TOKEN_FORM,
        plain: "note=g4+plain+body",
    },
];

fn read_stored_body(sandbox: &Sandbox, what: &str, stored: &Value) -> TestResult<String> {
    let ws = sandbox.ws()?;
    if let Some(hash) = stored.get("hash").and_then(Value::as_str) {
        let target = sandbox.dir.path().join("request-body.out");
        let target_str = target
            .to_str()
            .ok_or_else(|| "non-utf8 target path".to_owned())?;
        sandbox.json(what, &["blob", hash, ws, "--output", target_str, "--json"])?;
        let bytes = std::fs::read(&target).map_err(|e| format!("read blob: {e}"))?;
        std::fs::remove_file(&target).map_err(|e| format!("rm blob: {e}"))?;
        check_eq!(
            lattice::sha256_hex(&bytes),
            hash,
            "{what}: the blob hash is the hash of the stored bytes"
        );
        let blob = sandbox.json(what, &["blob", hash, ws, "--json"])?;
        return Ok(json_str(&blob, &["blob", "body", "content"], what)?.to_owned());
    }
    Ok(json_str(stored, &["content"], what)?.to_owned())
}

struct ScrubContext<'a> {
    what: &'a str,
    body: &'a Body,
    source: Source,
    inline_max: &'a str,
    run_id: &'a str,
    request_hash: &'a str,
    var: &'a str,
}

fn prepare_scrub_args<'a>(
    sandbox: &Sandbox,
    what: &str,
    source: Source,
    var: &'a str,
) -> TestResult<Vec<&'a str>> {
    let ws = sandbox.ws()?;
    let mut extra = vec!["--environment", "local"];
    match source {
        Source::Store => {
            let set = sandbox.run(&[
                "env",
                "set",
                ws,
                "--environment",
                "local",
                "--name",
                "token",
                "--value",
                TOKEN,
                "--secret",
                "--json",
            ])?;
            check_eq!(set.code, Some(0), "{what}: env set");
        }
        Source::Var => extra.extend(["--var", var]),
    }
    Ok(extra)
}

fn check_scrubbed_case(body: &Body, source: Source, inline_max: &str) -> TestResult {
    let var = format!("token={TOKEN}");
    let what = format!("{} from {source:?}, inline max {inline_max}", body.item);
    let host = Host::spawn()?;
    let sandbox = Sandbox::new(&host.url)?;
    let ws = sandbox.ws()?;
    let extra = prepare_scrub_args(&sandbox, &what, source, &var)?;
    let mut args = vec!["request", "run", ws, body.item];
    args.extend_from_slice(&extra);
    args.extend(["--inline-body-max", inline_max, "--json"]);
    let run = sandbox.json(&what, &args)?;
    check!(
        find(&host.body(&what)?, body.sent).is_some(),
        "{what}: token sent"
    );
    let run_id = json_str(&run, &["lattice", "runId"], &what)?.to_owned();
    let request_hash = json_str(&run, &["lattice", "requestHash"], &what)?.to_owned();
    let mut dry = vec!["request", "run", ws, body.item];
    dry.extend_from_slice(&extra);
    dry.extend(["--dry-run", "--json"]);
    let preview = sandbox.json(&format!("{what}, dry run"), &dry)?;
    check_eq!(
        json_str(&preview, &["lattice", "requestHash"], &what)?,
        request_hash,
        "{what}: raw hash"
    );
    let ctx = ScrubContext {
        what: &what,
        body,
        source,
        inline_max,
        run_id: &run_id,
        request_hash: &request_hash,
        var: &var,
    };
    verify_scrubbed_storage(&sandbox, &host, &ctx)
}

fn verify_scrubbed_storage(sandbox: &Sandbox, host: &Host, ctx: &ScrubContext<'_>) -> TestResult {
    let ws = sandbox.ws()?;
    let what = ctx.what;
    let row = sandbox.json(
        what,
        &["history", ws, "--id", ctx.run_id, "--bodies", "--json"],
    )?;
    let stored = row
        .get("run")
        .and_then(|r| r.get("request"))
        .and_then(|r| r.get("body"))
        .ok_or_else(|| format!("{what}: missing stored body"))?;
    let content = read_stored_body(sandbox, what, stored)?;
    check!(content.contains(ctx.body.plain), "{what}: plain text kept");
    check!(content.contains("<redacted>"), "{what}: the token replaced");
    let sql = sandbox.json(
        what,
        &["history", ws, "--sql", "SELECT * FROM runs", "--json"],
    )?;
    check!(
        sql.get("rows")
            .and_then(Value::as_array)
            .is_some_and(|rows| !rows.is_empty()),
        "{what}: runs rows present"
    );
    sandbox.json(
        what,
        &["history", ws, "--sql", "SELECT * FROM blobs", "--json"],
    )?;
    sandbox.assert_store_clean(what)?;
    verify_frozen_replay(sandbox, host, ctx)
}

fn verify_frozen_replay(sandbox: &Sandbox, host: &Host, ctx: &ScrubContext<'_>) -> TestResult {
    let ws = sandbox.ws()?;
    let mut replay = vec!["replay", ctx.run_id, ws, "--frozen"];
    if matches!(ctx.source, Source::Var) {
        replay.extend(["--var", ctx.var]);
    }
    replay.extend(["--inline-body-max", ctx.inline_max, "--json"]);
    let replayed = sandbox.json(&format!("{}, frozen replay", ctx.what), &replay)?;
    host.body(ctx.what)?;
    let changed = replayed
        .get("lattice")
        .and_then(|l| l.get("hashChanged"))
        .and_then(Value::as_bool);
    check_eq!(changed, Some(false), "{}: frozen", ctx.what);
    check_eq!(
        json_str(&replayed, &["lattice", "requestHash"], ctx.what)?,
        ctx.request_hash,
        "{}: replay hash",
        ctx.what
    );
    sandbox.assert_store_clean(&format!("{}, after replay", ctx.what))
}

struct CapturedOutputs<'a> {
    run: &'a std::process::Output,
    history: &'a std::process::Output,
    stored: &'a [u8],
}

fn fetch_blob_bytes(sandbox: &Sandbox, what: &str, hash: &str) -> TestResult<Vec<u8>> {
    let ws = sandbox.ws()?;
    let target = sandbox.dir.path().join("request-body.out");
    let target_str = target
        .to_str()
        .ok_or_else(|| "non-utf8 target".to_owned())?;
    let blob = sandbox.output(&["blob", hash, ws, "--output", target_str, "--json"])?;
    check_eq!(blob.status.code(), Some(0), "{what}: blob exit");
    let stored = std::fs::read(&target).map_err(|e| format!("read blob: {e}"))?;
    std::fs::remove_file(&target).map_err(|e| format!("rm blob: {e}"))?;
    Ok(stored)
}

fn seed_store_token(sandbox: &Sandbox, what: &str, kind: RowKind) -> TestResult {
    let mut set = vec![
        "env",
        "set",
        sandbox.ws()?,
        "--environment",
        "local",
        "--name",
        "token",
        "--value",
        TOKEN,
        "--json",
    ];
    if matches!(kind, RowKind::Secret) {
        set.push("--secret");
    }
    check_eq!(
        sandbox.output(&set)?.status.code(),
        Some(0),
        "{what}: env set"
    );
    Ok(())
}

fn run_and_fetch_history(
    sandbox: &Sandbox,
    host: &Host,
    what: &str,
    body: &Body,
    kind: RowKind,
) -> TestResult<(std::process::Output, std::process::Output, String)> {
    let ws = sandbox.ws()?;
    seed_store_token(sandbox, what, kind)?;
    let run = sandbox.output(&[
        "request",
        "run",
        ws,
        body.item,
        "--environment",
        "local",
        "--json",
    ])?;
    check_eq!(run.status.code(), Some(0), "{what}: run exit");
    check!(
        find(&host.body(what)?, body.sent).is_some(),
        "{what}: token sent"
    );
    let doc: Value =
        serde_json::from_slice(&run.stdout).map_err(|e| format!("{what}: run JSON ({e})"))?;
    let run_id = json_str(&doc, &["lattice", "runId"], what)?.to_owned();
    let history = sandbox.output(&["history", ws, "--id", &run_id, "--bodies", "--json"])?;
    check_eq!(history.status.code(), Some(0), "{what}: history exit");
    let row_json: Value = serde_json::from_slice(&history.stdout)
        .map_err(|e| format!("{what}: history JSON ({e})"))?;
    let hash = json_str(&row_json, &["run", "request", "body", "hash"], what)?.to_owned();
    Ok((run, history, hash))
}

fn check_store_row_case(body: &Body, kind: RowKind) -> TestResult {
    let label = if matches!(kind, RowKind::Secret) {
        "secret"
    } else {
        "plain"
    };
    let what = format!("{} over a {label} store row", body.item);
    let host = Host::spawn()?;
    let sandbox = Sandbox::with_fixture(&host.url, "body_scrub_plain.yml")?;
    let (run, history, hash) = run_and_fetch_history(&sandbox, &host, &what, body, kind)?;
    let stored = fetch_blob_bytes(&sandbox, &what, &hash)?;
    verify_store_row_outputs(
        &sandbox,
        &what,
        kind,
        body,
        &hash,
        &CapturedOutputs {
            run: &run,
            history: &history,
            stored: &stored,
        },
    )
}

fn assert_secret_outputs_clean(
    sandbox: &Sandbox,
    what: &str,
    body: &Body,
    captured: &CapturedOutputs<'_>,
    extras: &[(&str, &std::process::Output)],
) -> TestResult {
    for (place, out) in [("run", captured.run), ("history", captured.history)]
        .into_iter()
        .chain(extras.iter().copied())
    {
        assert_clean(what, &format!("{place} stdout"), &out.stdout);
        assert_clean(what, &format!("{place} stderr"), &out.stderr);
    }
    assert_clean(what, "the blob", captured.stored);
    check!(
        find(captured.stored, body.plain).is_some(),
        "{what}: plain text kept"
    );
    check!(
        find(captured.stored, "<redacted>").is_some(),
        "{what}: token replaced"
    );
    sandbox.assert_store_clean(what)
}

fn verify_store_row_outputs(
    sandbox: &Sandbox,
    what: &str,
    kind: RowKind,
    body: &Body,
    hash: &str,
    captured: &CapturedOutputs<'_>,
) -> TestResult {
    let ws = sandbox.ws()?;
    let blob_json = sandbox.output(&["blob", hash, ws, "--json"])?;
    check_eq!(blob_json.status.code(), Some(0), "{what}: blob --json exit");
    let sql_runs = sandbox.output(&["history", ws, "--sql", "SELECT * FROM runs", "--json"])?;
    let sql_blobs = sandbox.output(&["history", ws, "--sql", "SELECT * FROM blobs", "--json"])?;
    check_eq!(sql_runs.status.code(), Some(0), "{what}: SELECT runs");
    check_eq!(sql_blobs.status.code(), Some(0), "{what}: SELECT blobs");
    if matches!(kind, RowKind::Secret) {
        return assert_secret_outputs_clean(
            sandbox,
            what,
            body,
            captured,
            &[
                ("blob", &blob_json),
                ("sql runs", &sql_runs),
                ("sql blobs", &sql_blobs),
            ],
        );
    }
    check!(
        find(captured.stored, body.sent).is_some(),
        "{what}: plain value in blob"
    );
    check!(
        find(captured.stored, "<redacted>").is_none(),
        "{what}: nothing redacted"
    );
    check!(
        sandbox
            .store_files()?
            .iter()
            .any(|(_, b)| find(b, STEM).is_some()),
        "{what}: plain in store"
    );
    Ok(())
}

#[test]
fn request_bodies_are_scrubbed_at_write_and_still_hash_raw() {
    let res = (|| -> TestResult {
        for body in &BODIES {
            for source in [Source::Store, Source::Var] {
                for inline_max in ["0", "64KiB"] {
                    check_scrubbed_case(body, source, inline_max)?;
                }
            }
        }
        Ok(())
    })();
    assert!(res.is_ok(), "{res:?}");
}

#[test]
fn a_secret_store_row_over_a_plain_yaml_variable_is_scrubbed_from_the_body() {
    let res = (|| -> TestResult {
        for body in &BODIES {
            for kind in [RowKind::Secret, RowKind::Plain] {
                check_store_row_case(body, kind)?;
            }
        }
        Ok(())
    })();
    assert!(res.is_ok(), "{res:?}");
}
