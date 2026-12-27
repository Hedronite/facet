//! P1a G1 / N2b: one transport-lock predicate decides, for `facet` and
//! `probe` alike, whether a send is locked (no redirects, no env proxy).
//!
//! Every value below is a canary, not a credential, and no assertion message
//! prints one.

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

use probe_core::{
    Environment, EnvironmentVariable, Header, HttpRequest, SecretVariable, TransportLock,
    transport_lock,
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
macro_rules! check_ne {
    ($a:expr, $b:expr, $($arg:tt)+) => {
        if $a == $b { return Err(format!("{}: {:?} == {:?}", format_args!($($arg)+), $a, $b)); }
    };
}

const TOKEN: &str = "n2b-token-canary-not-a-credential";
const SECRET_KEY: &str = "n2b-master-key-canary";
const TAG: &str = "n2b-tag-plain";
const PROXY_TARGET: &str = "http://n2b-proxy-target.invalid";
const PROXY_VARS: [&str; 6] = [
    "HTTP_PROXY",
    "http_proxy",
    "HTTPS_PROXY",
    "https_proxy",
    "ALL_PROXY",
    "all_proxy",
];
const OK: &[u8] = b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\
      Content-Length: 2\r\nConnection: close\r\n\r\n{}";

#[derive(Clone, Copy, Debug, PartialEq)]
enum Bin {
    Facet,
    Probe,
}

impl Bin {
    fn path(self) -> &'static Path {
        common::bins::shipped(match self {
            Self::Facet => "facet",
            Self::Probe => "probe",
        })
    }
}

struct Host {
    url: String,
    requests: Receiver<String>,
}

impl Host {
    fn spawn() -> TestResult<Self> {
        Self::serve("127.0.0.1:0", OK.to_vec())
    }

    fn spawn_v6() -> TestResult<Self> {
        Self::serve("[::1]:0", OK.to_vec())
    }

    fn redirect_to(location: &str) -> TestResult<Self> {
        let response = format!(
            "HTTP/1.1 302 Found\r\nLocation: {location}\r\n\
             Content-Length: 0\r\nConnection: close\r\n\r\n"
        );
        Self::serve("127.0.0.1:0", response.into_bytes())
    }

    fn serve(address: &str, response: Vec<u8>) -> TestResult<Self> {
        let listener = TcpListener::bind(address).map_err(|e| format!("bind: {e}"))?;
        let addr = listener.local_addr().map_err(|e| format!("addr: {e}"))?;
        let url = format!("http://{addr}");
        let (sender, requests) = mpsc::channel();
        thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { return };
                stream.set_read_timeout(Some(Duration::from_secs(5))).ok();
                let head = read_head(&mut stream);
                if sender.send(head).is_err() {
                    return;
                }
                stream.write_all(&response).ok();
            }
        });
        Ok(Self { url, requests })
    }

    fn hit(&self, what: &str) -> TestResult<String> {
        let head = self
            .requests
            .recv_timeout(Duration::from_secs(5))
            .map_err(|error| format!("{what}: expected a request at this host ({error})"))?;
        self.untouched(what);
        Ok(head)
    }

    fn untouched(&self, what: &str) {
        assert!(
            self.requests.try_recv().is_err(),
            "{what}: a request reached this host"
        );
    }
}

fn read_head(stream: &mut impl Read) -> String {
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
    String::from_utf8_lossy(&head).into_owned()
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
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/transport_lock.yml");
        let source = std::fs::read_to_string(path).map_err(|e| format!("fixture: {e}"))?;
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

    fn clear_facet_env(command: &mut Command, root: &Path) {
        command
            .env("FACET_DATA_DIR", root.join("machine"))
            .env("FACET_CONFIG_DIR", root.join("config"))
            .env("FACET_SECRET_KEY", SECRET_KEY);
        for key in [
            "FACET_ACTOR",
            "FACET_SESSION",
            "FACET_NO_RECORD",
            "FACET_KUBECONFIG",
            "FACET_KUBE_CONTEXT",
            "FACET_HEDRON_DB",
            "FACET_HEDRON_TOKEN",
            "HERDR_WORKSPACE_ID",
            "HERDR_TAB_ID",
            "HERDR_PANE_ID",
        ] {
            command.env_remove(key);
        }
    }

    fn run(
        &self,
        bin: Bin,
        arguments: &[&str],
        proxy: Option<&Host>,
        stdin: Option<&str>,
    ) -> TestResult<Run> {
        let root = self.dir.path();
        let mut command = Command::new(bin.path());
        command.args(arguments).current_dir(root);
        if bin == Bin::Facet {
            Self::clear_facet_env(&mut command, root);
        }
        command.env_remove("NO_PROXY").env_remove("no_proxy");
        for name in PROXY_VARS {
            match proxy {
                Some(p) => command.env(name, &p.url),
                None => command.env_remove(name),
            };
        }
        command
            .stdin(if stdin.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = command.spawn().map_err(|e| format!("spawn: {e}"))?;
        if let Some(text) = stdin {
            let mut pipe = child
                .stdin
                .take()
                .ok_or_else(|| "missing stdin".to_owned())?;
            pipe.write_all(text.as_bytes())
                .map_err(|e| format!("write stdin: {e}"))?;
        }
        let output = child
            .wait_with_output()
            .map_err(|e| format!("wait_with_output: {e}"))?;
        Ok(Run {
            code: output.status.code(),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        })
    }

    fn store_token(&self) -> TestResult {
        let ws = self.ws()?;
        let run = self.run(
            Bin::Facet,
            &[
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
            ],
            None,
            None,
        )?;
        check_eq!(run.code, Some(0), "env set token: {}", scrub(&run.stderr));
        Ok(())
    }
}

fn scrub(text: &str) -> String {
    [TOKEN, SECRET_KEY]
        .iter()
        .fold(text.to_owned(), |text, canary| {
            text.replace(canary, "<canary>")
        })
}

fn assert_clean(what: &str, text: &str) {
    for canary in [TOKEN, SECRET_KEY] {
        assert!(
            !text.contains(canary),
            "{what}: a canary value is in the output:\n{}",
            scrub(text)
        );
    }
}

fn assert_run_clean(what: &str, run: &Run) {
    assert_clean(what, &run.stderr);
    if let Ok(value) = serde_json::from_str::<Value>(&run.stdout) {
        if let Some(lattice) = value.get("lattice") {
            assert_clean(what, &lattice.to_string());
        }
        if let Some(error) = value.get("error") {
            assert_clean(what, &error.to_string());
        }
    }
}

fn status(what: &str, run: &Run) -> TestResult<Value> {
    let value: Value = serde_json::from_str(&run.stdout).map_err(|error| {
        format!(
            "{what}: stdout should be JSON ({error}), exit {:?}\nstdout: {}\nstderr: {}",
            run.code,
            scrub(&run.stdout),
            scrub(&run.stderr)
        )
    })?;
    Ok(value
        .get("response")
        .and_then(|r| r.get("status"))
        .cloned()
        .unwrap_or(Value::Null))
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Lock {
    Locked,
    Open,
    NotSent,
}

#[derive(Clone, Copy, Debug)]
enum Input {
    File,
    Stdin,
}

#[derive(Clone, Copy, Debug)]
enum Var {
    Token,
    Tag,
}

struct Case {
    what: &'static str,
    item: usize,
    environment: Option<&'static str>,
    var: Option<Var>,
    store_token: bool,
}

impl Case {
    const fn new(what: &'static str, item: usize) -> Self {
        Self {
            what,
            item,
            environment: None,
            var: None,
            store_token: false,
        }
    }

    const fn env(mut self, environment: &'static str) -> Self {
        self.environment = Some(environment);
        self
    }

    const fn var(mut self, var: Var) -> Self {
        self.var = Some(var);
        self
    }

    const fn store_token(mut self) -> Self {
        self.store_token = true;
        self
    }

    fn path(&self) -> &'static str {
        const PATHS: [&str; 4] = ["plain", "secret", "tagged", "malformed"];
        PATHS.get(self.item).copied().unwrap_or("plain")
    }

    fn run(
        &self,
        bin: Bin,
        input: Input,
        sandbox: &Sandbox,
        proxy: Option<&Host>,
    ) -> TestResult<Run> {
        let item = format!("items/{}", self.item);
        let var = match self.var {
            Some(Var::Token) => Some(format!("token={TOKEN}")),
            Some(Var::Tag) => Some(format!("tag={TAG}")),
            None => None,
        };
        let source;
        let (workspace, stdin) = match input {
            Input::File => (sandbox.ws()?, None),
            Input::Stdin => {
                source = std::fs::read_to_string(&sandbox.workspace)
                    .map_err(|e| format!("read workspace: {e}"))?;
                ("-", Some(source.as_str()))
            }
        };
        let mut arguments = vec!["request", "run", workspace, item.as_str()];
        if let Some(environment) = self.environment {
            arguments.extend(["--environment", environment]);
        }
        if let Some(var) = &var {
            arguments.extend(["--var", var.as_str()]);
        }
        arguments.push("--json");
        sandbox.run(bin, &arguments, proxy, stdin)
    }
}

fn check(case: &Case, lock: Lock) -> TestResult {
    let bins: &[Bin] = if case.store_token {
        &[Bin::Facet]
    } else {
        &[Bin::Facet, Bin::Probe]
    };
    let inputs: &[Input] = if case.store_token {
        &[Input::File]
    } else {
        &[Input::File, Input::Stdin]
    };
    for &bin in bins {
        for &input in inputs {
            check_redirect(case, lock, bin, input)?;
            check_proxy(case, lock, bin, input)?;
        }
    }
    Ok(())
}

fn check_redirect(case: &Case, lock: Lock, bin: Bin, input: Input) -> TestResult {
    let what = format!("{} [{bin:?}, {input:?}, redirect]", case.what);
    let landing = Host::spawn_v6()?;
    let redirect = Host::redirect_to(&format!("{}/landing", landing.url))?;
    let sandbox = Sandbox::new(&redirect.url)?;
    if case.store_token {
        sandbox.store_token()?;
    }

    let run = case.run(bin, input, &sandbox, None)?;
    assert_run_clean(&what, &run);
    if lock == Lock::NotSent {
        check_ne!(run.code, Some(0), "{what}: must not succeed");
        redirect.untouched(&what);
        landing.untouched(&what);
        return Ok(());
    }
    check_eq!(run.code, Some(0), "{what}: {}", scrub(&run.stdout));
    check!(
        redirect
            .hit(&what)?
            .starts_with(&format!("GET /{}", case.path())),
        "{what}: unexpected request line"
    );
    if lock == Lock::Locked {
        landing.untouched(&what);
        check_eq!(status(&what, &run)?, 302, "{what}: the 302 is the answer");
    } else {
        check!(
            landing.hit(&what)?.starts_with("GET /landing "),
            "{what}: the redirect is followed"
        );
        check_eq!(status(&what, &run)?, 200, "{what}: the landing answers");
    }
    Ok(())
}

fn check_proxy(case: &Case, lock: Lock, bin: Bin, input: Input) -> TestResult {
    let what = format!("{} [{bin:?}, {input:?}, env proxy]", case.what);
    let proxy = Host::spawn()?;
    let sandbox = Sandbox::new(PROXY_TARGET)?;
    if case.store_token {
        sandbox.store_token()?;
    }

    let run = case.run(bin, input, &sandbox, Some(&proxy))?;
    assert_run_clean(&what, &run);
    if lock == Lock::Open {
        check_eq!(run.code, Some(0), "{what}: {}", scrub(&run.stdout));
        let head = proxy.hit(&what)?;
        check!(
            head.starts_with(&format!("GET {PROXY_TARGET}/{} ", case.path())),
            "{what}: unexpected request line"
        );
        check_eq!(status(&what, &run)?, 200, "{what}: the proxy answers");
    } else {
        proxy.untouched(&what);
        check_ne!(run.code, Some(0), "{what}: only a proxy could answer");
    }
    Ok(())
}

#[derive(Clone, Copy)]
enum TokenHeader {
    Include,
    Omit,
}
fn make_request(url: &str, with_token: TokenHeader) -> HttpRequest {
    HttpRequest {
        url: Some(format!("http://127.0.0.1:9{url}")),
        headers: match with_token {
            TokenHeader::Include => vec![Header {
                name: "X-Token".to_owned(),
                value: "{{token}}".to_owned(),
                disabled: false,
            }],
            TokenHeader::Omit => Vec::new(),
        },
        ..HttpRequest::default()
    }
}

#[derive(Clone, Copy)]
enum Supply {
    Yes,
    No,
}

fn pred_case(
    what: &'static str,
    url: &str,
    tok: TokenHeader,
    env: Option<&'static str>,
    supplied: Supply,
    lock: TransportLock,
) -> (
    &'static str,
    HttpRequest,
    Option<&'static str>,
    bool,
    TransportLock,
) {
    (
        what,
        make_request(url, tok),
        env,
        matches!(supplied, Supply::Yes),
        lock,
    )
}

type PredCase = (
    &'static str,
    HttpRequest,
    Option<&'static str>,
    bool,
    TransportLock,
);

fn discovery_pred_cases() -> Vec<PredCase> {
    vec![
        pred_case(
            "malformed, no env",
            "/malformed?q={{}}",
            TokenHeader::Omit,
            None,
            Supply::No,
            TransportLock::DiscoveryFailed,
        ),
        pred_case(
            "malformed, env",
            "/malformed?q={{}}",
            TokenHeader::Omit,
            Some("local"),
            Supply::No,
            TransportLock::DiscoveryFailed,
        ),
        pred_case(
            "malformed, --var token",
            "/malformed?q={{}}",
            TokenHeader::Include,
            None,
            Supply::Yes,
            TransportLock::DiscoveryFailed,
        ),
    ]
}

fn predicate_cases() -> Vec<(
    &'static str,
    HttpRequest,
    Option<&'static str>,
    bool,
    TransportLock,
)> {
    let mut cases = discovery_pred_cases();
    cases.push(pred_case(
        "plain, no env",
        "/plain",
        TokenHeader::Omit,
        None,
        Supply::No,
        TransportLock::Open,
    ));
    cases.push(pred_case(
        "--var token, no env",
        "/secret",
        TokenHeader::Include,
        None,
        Supply::Yes,
        TransportLock::VarUnclassified,
    ));
    cases.push(pred_case(
        "secret, env",
        "/secret",
        TokenHeader::Include,
        Some("local"),
        Supply::No,
        TransportLock::SecretReferenced,
    ));
    cases.push(pred_case(
        "plain, env",
        "/plain",
        TokenHeader::Omit,
        Some("local"),
        Supply::Yes,
        TransportLock::Open,
    ));
    cases
}

#[test]
fn discovery_failure_locks_transport() {
    let res = (|| -> TestResult {
        check(&Case::new("malformed reference", 3), Lock::Locked)?;
        check(
            &Case::new("malformed reference, environment selected", 3).env("local"),
            Lock::NotSent,
        )?;
        check(
            &Case::new("unknown environment", 0).env("n2b-absent"),
            Lock::NotSent,
        )?;
        check(
            &Case::new("unknown environment, secret item", 1)
                .env("n2b-absent")
                .var(Var::Token),
            Lock::NotSent,
        )
    })();
    assert!(res.is_ok(), "{res:?}");
}

#[test]
fn discovery_failure_is_its_own_transport_lock_branch() {
    let environments = [Environment {
        name: "local".to_owned(),
        color: None,
        extends: None,
        dot_env_file_path: None,
        variables: vec![EnvironmentVariable::Secret(SecretVariable {
            name: Some("token".to_owned()),
            value_type: None,
            disabled: false,
        })],
    }];
    for (what, request, selected, supplied, expected) in predicate_cases() {
        let lock = transport_lock(&request, &environments, selected, |name| {
            supplied && name == "token"
        });
        assert_eq!(lock, expected, "{what}");
        assert_eq!(
            lock.is_locked(),
            expected != TransportLock::Open,
            "{what}: is_locked"
        );
    }
    assert!(
        TransportLock::DiscoveryFailed.is_locked(),
        "discovery failure locks"
    );
    assert!(!TransportLock::Open.is_locked(), "open does not lock");
}

#[test]
fn referenced_declared_secret_with_an_environment_locks_transport() {
    let res = (|| -> TestResult {
        check(
            &Case::new("secret from --var", 1)
                .env("local")
                .var(Var::Token),
            Lock::Locked,
        )?;
        check(
            &Case::new("secret from the store", 1)
                .env("local")
                .store_token(),
            Lock::Locked,
        )
    })();
    assert!(res.is_ok(), "{res:?}");
}

#[test]
fn supplied_var_without_an_environment_locks_transport() {
    let res = (|| -> TestResult {
        check(&Case::new("--var token", 1).var(Var::Token), Lock::Locked)?;
        check(&Case::new("--var tag", 2).var(Var::Tag), Lock::Locked)
    })();
    assert!(res.is_ok(), "{res:?}");
}

#[test]
fn plain_request_without_an_environment_follows_redirects_and_uses_an_env_proxy() {
    let res = (|| -> TestResult {
        check(&Case::new("plain", 0), Lock::Open)?;
        check(
            &Case::new("plain, unreferenced --var", 0).var(Var::Tag),
            Lock::Open,
        )
    })();
    assert!(res.is_ok(), "{res:?}");
}

#[test]
fn plain_request_with_an_environment_follows_redirects_and_uses_an_env_proxy() {
    let res = (|| -> TestResult {
        check(&Case::new("plain", 0).env("local"), Lock::Open)?;
        check(
            &Case::new("plain variable from the environment", 2).env("local"),
            Lock::Open,
        )?;
        check(
            &Case::new("plain variable from --var", 2)
                .env("local")
                .var(Var::Tag),
            Lock::Open,
        )?;
        check(
            &Case::new("plain, unreferenced secret in the store", 0)
                .env("local")
                .store_token(),
            Lock::Open,
        )
    })();
    assert!(res.is_ok(), "{res:?}");
}
