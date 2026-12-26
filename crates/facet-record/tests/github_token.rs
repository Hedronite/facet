//! P1a G5 / FN-2: the `githubToken` Facet takes from `gh` goes only to
//! `https://api.github.com`.
//!
//! A collection that names `{{githubToken}}` for any other host fails
//! `github_token_host_refused` before `gh` runs and before anything is sent,
//! in `request run`, `--dry-run` and `replay`. Every value below is a canary,
//! not a credential, and no assertion message prints one.

#![cfg(unix)]

mod common;

use std::{
    io::{Read, Write},
    net::TcpListener,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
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

const GH_TOKEN: &str = "fn2-gh-canary";
const VAR_TOKEN: &str = "fn2-var-token";
const SECRET_KEY: &str = "fn2-master-key-canary";
const PROXY_VARS: [&str; 6] = [
    "HTTP_PROXY",
    "http_proxy",
    "HTTPS_PROXY",
    "https_proxy",
    "ALL_PROXY",
    "all_proxy",
];
const REFUSED_EXIT: i32 = 5;

#[derive(Clone, Copy)]
enum OutputFormat {
    Json,
    Human,
}

struct Mock {
    url: String,
    requests: Receiver<String>,
}

impl Mock {
    fn spawn() -> TestResult<Self> {
        let listener = TcpListener::bind("127.0.0.1:0").map_err(|e| format!("bind: {e}"))?;
        let addr = listener.local_addr().map_err(|e| format!("addr: {e}"))?;
        let url = format!("http://{addr}");
        let (sender, requests) = mpsc::channel();
        thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { return };
                stream.set_read_timeout(Some(Duration::from_secs(5))).ok();
                let request = read_head(&mut stream);
                if sender.send(request).is_err() {
                    return;
                }
                let body = "fn2-mock-body";
                let reply = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\n\
                     Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                stream.write_all(reply.as_bytes()).ok();
            }
        });
        Ok(Self { url, requests })
    }

    fn hit(&self, what: &str) -> TestResult<String> {
        let request = self
            .requests
            .recv_timeout(Duration::from_secs(5))
            .map_err(|error| format!("{what}: expected a request at the mock ({error})"))?;
        self.untouched(what);
        Ok(request)
    }

    fn untouched(&self, what: &str) {
        assert!(
            self.requests.try_recv().is_err(),
            "{what}: a request reached the mock"
        );
    }
}

fn read_head(stream: &mut impl Read) -> String {
    let mut request = Vec::new();
    let mut buffer = [0_u8; 4096];
    while !request.windows(4).any(|window| window == b"\r\n\r\n") {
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
    marker: PathBuf,
}

impl Sandbox {
    fn new(collection_url: &str) -> TestResult<Self> {
        let dir = tempfile::tempdir().map_err(|e| format!("tempdir: {e}"))?;
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/github_token.yml");
        let source = std::fs::read_to_string(fixture).map_err(|e| format!("fixture: {e}"))?;
        let workspace = dir.path().join("workspace.yml");
        std::fs::write(
            &workspace,
            source.replace("__COLLECTION_URL__", collection_url),
        )
        .map_err(|e| format!("write workspace: {e}"))?;
        let marker = dir.path().join("gh-ran");
        let bin = dir.path().join("bin");
        std::fs::create_dir(&bin).map_err(|e| format!("mkdir bin: {e}"))?;
        let gh = bin.join("gh");
        std::fs::write(
            &gh,
            format!(
                "#!/bin/sh\n: > '{}'\nprintf '%s\\n' '{GH_TOKEN}'\n",
                marker.display()
            ),
        )
        .map_err(|e| format!("write gh: {e}"))?;
        std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755))
            .map_err(|e| format!("chmod gh: {e}"))?;
        Ok(Self {
            dir,
            workspace,
            marker,
        })
    }

    fn ws(&self) -> TestResult<&str> {
        self.workspace
            .to_str()
            .ok_or_else(|| "non-utf8 workspace path".to_owned())
    }

    fn run(&self, arguments: &[&str]) -> TestResult<Run> {
        let root = self.dir.path();
        let mut command = Command::new(common::bins::shipped("facet"));
        command
            .args(arguments)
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
            .stdin(Stdio::null())
            .current_dir(root);
        for name in PROXY_VARS {
            command.env_remove(name);
        }
        let output = command.output().map_err(|e| format!("facet run: {e}"))?;
        Ok(Run {
            code: output.status.code(),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        })
    }

    fn request(&self, item: &str, extra: &[&str]) -> TestResult<Run> {
        let mut arguments = vec!["request", "run", self.ws()?, item];
        arguments.extend_from_slice(extra);
        self.run(&arguments)
    }

    fn gh_ran(&self) -> bool {
        self.marker.exists()
    }

    fn assert_refused(
        &self,
        what: &str,
        run: &Run,
        format: OutputFormat,
        host: Option<&str>,
    ) -> TestResult {
        assert_no_canary(what, run);
        check!(!self.gh_ran(), "{what}: gh ran");
        check_eq!(run.code, Some(REFUSED_EXIT), "{what}: exit");
        if matches!(format, OutputFormat::Human) {
            check!(
                run.stderr.contains("github_token_host_refused"),
                "{what}: error line"
            );
            return Ok(());
        }
        let document = parse_json(what, run)?;
        let error = document.get("error").unwrap_or(&Value::Null);
        check_eq!(
            error.get("category").and_then(Value::as_str),
            Some("github_token_host_refused"),
            "{what}"
        );
        check_eq!(
            error.get("exitCode").and_then(Value::as_i64),
            Some(i64::from(REFUSED_EXIT)),
            "{what}"
        );
        if let Some(host) = host {
            assert_refused_host(what, error, host)?;
        }
        Ok(())
    }
}

fn assert_refused_host(what: &str, error: &Value, host: &str) -> TestResult {
    check_eq!(
        error
            .get("details")
            .and_then(|d| d.get("host"))
            .and_then(Value::as_str),
        Some(host),
        "{what}: host"
    );
    check!(
        error
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .contains(host),
        "{what}: msg"
    );
    Ok(())
}

fn parse_json(what: &str, run: &Run) -> TestResult<Value> {
    serde_json::from_str(&run.stdout)
        .map_err(|error| format!("{what}: stdout should be JSON ({error})"))
}

fn assert_no_canary(what: &str, run: &Run) {
    for (stream, text) in [("stdout", &run.stdout), ("stderr", &run.stderr)] {
        assert!(
            !text.contains(GH_TOKEN),
            "{what}: the gh canary is in {stream}"
        );
    }
}

fn run_id(what: &str, run: &Run) -> TestResult<String> {
    let document = parse_json(what, run)?;
    document
        .get("lattice")
        .and_then(|l| l.get("runId"))
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| format!("{what}: the run is recorded"))
}

fn run_loopback_refused() -> TestResult {
    let mock = Mock::spawn()?;
    let sandbox = Sandbox::new(&mock.url)?;
    for environment in [&[][..], &["--environment", "local"][..]] {
        for dry_run in [false, true] {
            for format in [OutputFormat::Human, OutputFormat::Json] {
                let what = format!(
                    "run items/0, env {}, dry-run {dry_run}",
                    !environment.is_empty()
                );
                let mut extra = environment.to_vec();
                if dry_run {
                    extra.push("--dry-run");
                }
                if matches!(format, OutputFormat::Json) {
                    extra.push("--json");
                }
                let run = sandbox.request("items/0", &extra)?;
                sandbox.assert_refused(&what, &run, format, Some("127.0.0.1"))?;
                mock.untouched(&what);
            }
        }
    }
    Ok(())
}

fn run_lookalike_hosts() -> TestResult {
    let mock = Mock::spawn()?;
    let sandbox = Sandbox::new(&mock.url)?;
    for (item, host) in [
        ("items/2", None),
        ("items/3", Some("api.github.com")),
        ("items/4", Some("api.github.com.invalid")),
    ] {
        let what = format!("dry-run {item}");
        let run = sandbox.request(item, &["--dry-run", "--json"])?;
        sandbox.assert_refused(&what, &run, OutputFormat::Json, host)?;
        let run = sandbox.request(item, &["--dry-run"])?;
        sandbox.assert_refused(&what, &run, OutputFormat::Human, None)?;
    }
    mock.untouched("look-alike hosts");
    Ok(())
}

fn run_without_gh_token() -> TestResult {
    let mock = Mock::spawn()?;
    let sandbox = Sandbox::new(&mock.url)?;

    let run = sandbox.request("items/1", &["--json"])?;
    assert_no_canary("control", &run);
    check_eq!(run.code, Some(0), "control: exit");
    check!(
        mock.hit("control")?.starts_with("GET /plain "),
        "control path"
    );
    check!(run.stdout.contains("fn2-mock-body"), "control: body prints");
    check!(!sandbox.gh_ran(), "control: gh ran");

    let var = format!("githubToken={VAR_TOKEN}");
    let run = sandbox.request("items/0", &["--var", &var, "--json"])?;
    assert_no_canary("--var", &run);
    check_eq!(run.code, Some(0), "--var: exit");
    let request = mock.hit("--var")?;
    check!(request.starts_with("GET /gh "), "--var path");
    check!(
        request.contains(VAR_TOKEN),
        "--var: the user's value is sent"
    );
    check!(!sandbox.gh_ran(), "--var: gh ran");
    Ok(())
}

fn run_replay_refused() -> TestResult {
    let mock = Mock::spawn()?;
    let sandbox = Sandbox::new(&mock.url)?;
    let var = format!("githubToken={VAR_TOKEN}");
    let recorded = sandbox.request("items/0", &["--var", &var, "--json"])?;
    check_eq!(recorded.code, Some(0), "recorded run: exit");
    mock.hit("recorded run")?;
    let token_run = run_id("recorded run", &recorded)?;
    for format in [OutputFormat::Human, OutputFormat::Json] {
        let mut args = vec!["replay", token_run.as_str(), sandbox.ws()?];
        if matches!(format, OutputFormat::Json) {
            args.push("--json");
        }
        let replay = sandbox.run(&args)?;
        sandbox.assert_refused("replay items/0", &replay, format, Some("127.0.0.1"))?;
        if matches!(format, OutputFormat::Json) {
            let doc = parse_json("replay items/0", &replay)?;
            check_eq!(
                doc.get("error")
                    .and_then(|e| e.get("details"))
                    .and_then(|d| d.get("replayedFrom")),
                Some(&json!(token_run)),
                "lineage"
            );
        }
        mock.untouched("replay items/0");
    }
    let control = sandbox.request("items/1", &["--json"])?;
    check_eq!(control.code, Some(0), "control run: exit");
    mock.hit("control run")?;
    let control_run = run_id("control run", &control)?;
    let replay = sandbox.run(&["replay", control_run.as_str(), sandbox.ws()?, "--json"])?;
    assert_no_canary("control replay", &replay);
    check_eq!(replay.code, Some(0), "control replay: exit");
    check!(
        mock.hit("control replay")?.starts_with("GET /plain "),
        "control replay path"
    );
    check!(!sandbox.gh_ran(), "control replay: gh ran");
    Ok(())
}

#[test]
fn gh_token_for_a_loopback_host_is_refused_before_gh_runs() {
    let res = run_loopback_refused();
    assert!(res.is_ok(), "{res:?}");
}

#[test]
fn gh_token_never_goes_to_a_host_that_only_looks_like_github() {
    let res = run_lookalike_hosts();
    assert!(res.is_ok(), "{res:?}");
}

#[test]
fn requests_without_the_gh_token_reach_the_mock() {
    let res = run_without_gh_token();
    assert!(res.is_ok(), "{res:?}");
}

#[test]
fn replay_of_a_gh_token_request_is_refused_before_gh_runs() {
    let res = run_replay_refused();
    assert!(res.is_ok(), "{res:?}");
}
