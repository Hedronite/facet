//! P0 / H13 & N2: host-override refusal and locked transport on early returns.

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

use facet_record::overlay_secrets;
use probe_core::{Environment, EnvironmentVariable, Header, HttpRequest, SecretVariable};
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

const STORE_MARK: &str = "h13-store-canary";
const TOKEN: &str = "h13-token-canary-not-a-credential";
const SECRET_KEY: &str = "h13-master-key-canary";
const USER_MARK: &str = "h13-user-canary";
const PASS_MARK: &str = "h13-pass-canary";
const PROXY_TARGET: &str = "http://n2-proxy-target.invalid";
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

#[derive(Clone, Copy)]
enum OutputFormat {
    Json,
    Human,
}

#[derive(Clone, Copy)]
enum SecretMode {
    Secret,
    Plain,
}

struct Host {
    url: String,
    requests: Receiver<String>,
}

impl Host {
    fn spawn() -> TestResult<Self> {
        Self::spawn_at("127.0.0.1:0")
    }

    fn spawn_at(address: &str) -> TestResult<Self> {
        Self::serve(address, OK.to_vec())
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
            .map_err(|e| format!("{what}: expected a request at this host ({e})"))?;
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

#[derive(Clone, Copy, Debug)]
enum Token {
    Store,
    Var,
}

struct Run {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

struct Sandbox {
    dir: tempfile::TempDir,
    workspace: PathBuf,
    canaries: Vec<String>,
}

impl Sandbox {
    fn new(collection_url: &str) -> TestResult<Self> {
        Self::with_fixture("host_override.yml", collection_url)
    }

    fn with_fixture(fixture: &str, collection_url: &str) -> TestResult<Self> {
        let dir = tempfile::tempdir().map_err(|e| format!("tempdir: {e}"))?;
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures")
            .join(fixture);
        let source = std::fs::read_to_string(path).map_err(|e| format!("fixture: {e}"))?;
        let authority = collection_url
            .strip_prefix("http://")
            .ok_or_else(|| "loopback hosts are http".to_owned())?;
        let workspace = dir.path().join("workspace.yml");
        std::fs::write(
            &workspace,
            source
                .replace("__COLLECTION_URL__", collection_url)
                .replace("__COLLECTION_AUTHORITY__", authority),
        )
        .map_err(|e| format!("write workspace: {e}"))?;
        Ok(Self {
            dir,
            workspace,
            canaries: vec![
                STORE_MARK.to_owned(),
                USER_MARK.to_owned(),
                PASS_MARK.to_owned(),
                TOKEN.to_owned(),
                SECRET_KEY.to_owned(),
            ],
        })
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

    fn run(&self, arguments: &[&str]) -> TestResult<Run> {
        self.run_with(arguments, None, None)
    }

    fn run_with(
        &self,
        arguments: &[&str],
        proxy: Option<&Host>,
        stdin: Option<&str>,
    ) -> TestResult<Run> {
        let mut command = self.facet();
        command.args(arguments);
        if let Some(proxy) = proxy {
            for name in PROXY_VARS {
                command.env(name, &proxy.url);
            }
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
        let output = child.wait_with_output().map_err(|e| format!("wait: {e}"))?;
        Ok(Run {
            code: output.status.code(),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        })
    }

    fn scrub(&self, text: &str) -> String {
        self.canaries.iter().fold(text.to_owned(), |text, canary| {
            text.replace(canary, "<canary>")
        })
    }

    fn assert_clean(&self, what: &str, text: &str) {
        for canary in &self.canaries {
            assert!(
                !text.contains(canary.as_str()),
                "{what}: a canary value is in the output:\n{}",
                self.scrub(text)
            );
        }
    }

    fn env_set(&self, name: &str, value: &str, mode: SecretMode) -> TestResult {
        let ws = self.ws()?;
        let mut arguments = vec![
            "env",
            "set",
            ws,
            "--environment",
            "local",
            "--name",
            name,
            "--value",
            value,
            "--json",
        ];
        if matches!(mode, SecretMode::Secret) {
            arguments.push("--secret");
        }
        let run = self.run(&arguments)?;
        check_eq!(
            run.code,
            Some(0),
            "env set {name}: {}",
            self.scrub(&run.stderr)
        );
        Ok(())
    }

    fn store_host(&mut self, name: &str, host: &Host) -> TestResult<String> {
        self.store_value(name, &format!("{}/{STORE_MARK}", host.url))
    }

    fn store_value(&mut self, name: &str, value: &str) -> TestResult<String> {
        self.env_set(name, value, SecretMode::Plain)?;
        self.canaries.insert(0, value.to_owned());
        Ok(value.to_owned())
    }

    fn request(&self, item: &str, extra: &[&str], format: OutputFormat) -> TestResult<Run> {
        let ws = self.ws()?;
        let mut arguments = vec!["request", "run", ws, item, "--environment", "local"];
        arguments.extend_from_slice(extra);
        if matches!(format, OutputFormat::Json) {
            arguments.push("--json");
        }
        self.run(&arguments)
    }

    fn assert_refused(
        &self,
        what: &str,
        item: &str,
        extra: &[&str],
        name: &str,
        hosts: &[&Host],
    ) -> TestResult {
        let run = self.request(item, extra, OutputFormat::Json)?;
        self.assert_clean(what, &run.stdout);
        self.assert_clean(what, &run.stderr);
        let code = run.code.ok_or_else(|| format!("{what}: signalled"))?;
        check_ne!(code, 0, "{what}: refusal must exit non-zero");
        let envelope = self.json(what, &run)?;
        let error = envelope.get("error").unwrap_or(&Value::Null);
        check_eq!(
            error.get("category").and_then(Value::as_str),
            Some("host_override_refused"),
            "{what}"
        );
        check_eq!(error.get("exitCode"), Some(&json!(code)), "{what}");
        check_eq!(
            error.get("details"),
            Some(&json!({ "variable": name })),
            "{what}"
        );
        check!(
            error
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .contains(name),
            "{what}: message names variable"
        );
        for host in hosts {
            host.untouched(what);
        }
        let human = self.request(item, extra, OutputFormat::Human)?;
        self.assert_clean(what, &human.stdout);
        self.assert_clean(what, &human.stderr);
        check_eq!(human.code, Some(code), "{what}: human exit");
        for host in hosts {
            host.untouched(what);
        }
        self.assert_history_clean(what)
    }

    fn assert_history_clean(&self, what: &str) -> TestResult {
        let ws = self.ws()?;
        let history = self.run(&["history", ws, "--json"])?;
        self.assert_clean(what, &history.stdout);
        self.assert_clean(what, &history.stderr);
        let dump = self.run(&[
            "history",
            ws,
            "--sql",
            "SELECT url, req_headers, error FROM runs",
            "--json",
        ])?;
        self.assert_clean(what, &dump.stdout);
        self.assert_clean(what, &dump.stderr);
        Ok(())
    }

    fn json(&self, what: &str, run: &Run) -> TestResult<Value> {
        serde_json::from_str(&run.stdout).map_err(|error| {
            format!(
                "{what}: stdout should be JSON ({error}), exit {:?}\nstdout: {}\nstderr: {}",
                run.code,
                self.scrub(&run.stdout),
                self.scrub(&run.stderr)
            )
        })
    }
}

fn json_str<'a>(value: &'a Value, path: &[&str], what: &str) -> TestResult<&'a str> {
    path.iter()
        .try_fold(value, |acc, key| acc.get(key))
        .and_then(Value::as_str)
        .ok_or_else(|| format!("{what}: missing string field"))
}

fn strip_http(url: &str) -> TestResult<&str> {
    url.strip_prefix("http://")
        .ok_or_else(|| "expected http:// url".to_owned())
}

fn port_of(url: &str) -> TestResult<&str> {
    url.rsplit(':')
        .next()
        .ok_or_else(|| "missing port".to_owned())
}

fn for_each_token(
    mut case: impl FnMut(Token, &[&str], &mut Sandbox) -> TestResult,
    fixture: &str,
    url: &str,
) -> TestResult {
    let var = format!("token={TOKEN}");
    for token in [Token::Store, Token::Var] {
        let mut sandbox = Sandbox::with_fixture(fixture, url)?;
        let extra: &[&str] = match token {
            Token::Store => {
                sandbox.env_set("token", TOKEN, SecretMode::Secret)?;
                &[]
            }
            Token::Var => &["--var", &var],
        };
        case(token, extra, &mut sandbox)?;
    }
    Ok(())
}

#[derive(Clone, Copy, Debug)]
enum EarlyReturn {
    NoWorkspace,
    NoEnvironment,
    MalformedReference,
    UnknownEnvironment,
}

impl EarlyReturn {
    fn run(self, sandbox: &Sandbox, item: usize, proxy: Option<&Host>) -> TestResult<Run> {
        let var = format!("token={TOKEN}");
        let item = match self {
            Self::MalformedReference => format!("items/{}", item + 4),
            _ => format!("items/{item}"),
        };
        let source;
        let (workspace, stdin) = match self {
            Self::NoWorkspace => {
                source = std::fs::read_to_string(&sandbox.workspace)
                    .map_err(|e| format!("read ws: {e}"))?;
                ("-", Some(source.as_str()))
            }
            _ => (sandbox.ws()?, None),
        };
        let mut arguments = vec!["request", "run", workspace, item.as_str()];
        match self {
            Self::NoEnvironment => {}
            Self::UnknownEnvironment => arguments.extend(["--environment", "n2-absent"]),
            _ => arguments.extend(["--environment", "local"]),
        }
        arguments.extend(["--var", var.as_str(), "--json"]);
        sandbox.run_with(&arguments, proxy, stdin)
    }

    fn sends(self) -> bool {
        matches!(self, Self::NoWorkspace | Self::NoEnvironment)
    }
}

const EARLY_RETURNS: [EarlyReturn; 4] = [
    EarlyReturn::NoWorkspace,
    EarlyReturn::NoEnvironment,
    EarlyReturn::MalformedReference,
    EarlyReturn::UnknownEnvironment,
];

fn assert_var_secret_clean(sandbox: &Sandbox, what: &str, run: &Run) {
    sandbox.assert_clean(what, &run.stderr);
    if let Ok(value) = serde_json::from_str::<Value>(&run.stdout) {
        if let Some(lattice) = value.get("lattice") {
            sandbox.assert_clean(what, &lattice.to_string());
        }
        if let Some(error) = value.get("error") {
            sandbox.assert_clean(what, &error.to_string());
        }
    }
}

const STORE_SECRETS: [(&str, &str, &str); 2] = [
    ("apiKey", "items/0", "items/1"),
    ("ghost", "items/2", "items/3"),
];

fn case_warnings(stderr: &str) -> Vec<&str> {
    stderr
        .lines()
        .filter(|line| line.contains("differs only by case"))
        .collect()
}

#[test]
fn secret_request_refuses_store_host_row() {
    let res = (|| -> TestResult {
        for (item, name) in [("items/0", "serverUrl"), ("items/1", "baseUrl")] {
            for token in [Token::Store, Token::Var] {
                let what = format!("{name} with token from {token:?}");
                let collection = Host::spawn()?;
                let store = Host::spawn()?;
                let mut sandbox = Sandbox::new(&collection.url)?;
                sandbox.store_host(name, &store)?;
                let var = format!("token={TOKEN}");
                let extra: &[&str] = match token {
                    Token::Store => {
                        sandbox.env_set("token", TOKEN, SecretMode::Secret)?;
                        &[]
                    }
                    Token::Var => &["--var", &var],
                };
                sandbox.assert_refused(&what, item, extra, name, &[&store, &collection])?;
            }
        }
        Ok(())
    })();
    assert!(res.is_ok(), "{res:?}");
}

#[test]
fn secret_request_refuses_store_host_under_any_variable_name() {
    let res = (|| -> TestResult {
        let cases = [("items/0", "apiUrl", false), ("items/1", "host", true)];
        for (item, name, authority_only) in cases {
            let collection = Host::spawn()?;
            let store = Host::spawn_at("[::1]:0")?;
            for_each_token(
                |token, extra, sandbox| {
                    let what = format!("{name} with token from {token:?}");
                    if authority_only {
                        sandbox.store_value(name, strip_http(&store.url)?)?;
                    } else {
                        sandbox.store_host(name, &store)?;
                    }
                    sandbox.assert_refused(&what, item, extra, name, &[&store, &collection])
                },
                "host_override_names.yml",
                &collection.url,
            )?;
        }
        Ok(())
    })();
    assert!(res.is_ok(), "{res:?}");
}

#[test]
fn secret_request_refuses_store_host_under_case_variants() {
    let res = (|| -> TestResult {
        for (item, name) in [
            ("items/2", "ServerURL"),
            ("items/3", "BASEURL"),
            ("items/4", "serverurl"),
        ] {
            let collection = Host::spawn()?;
            let store = Host::spawn_at("[::1]:0")?;
            for_each_token(
                |token, extra, sandbox| {
                    let what = format!("{name} with token from {token:?}");
                    sandbox.store_host(name, &store)?;
                    sandbox.assert_refused(&what, item, extra, name, &[&store, &collection])
                },
                "host_override_names.yml",
                &collection.url,
            )?;
        }
        for (fixture, item, name) in [
            ("host_override.yml", "items/0", "serverUrl"),
            ("host_override_names.yml", "items/0", "apiUrl"),
        ] {
            let collection = Host::spawn()?;
            let store = Host::spawn()?;
            let port = port_of(&store.url)?;
            for_each_token(
                |token, extra, sandbox| {
                    let what = format!("{name} as LOCALHOST with token from {token:?}");
                    sandbox.store_value(name, &format!("http://LOCALHOST:{port}/{STORE_MARK}"))?;
                    sandbox.assert_refused(&what, item, extra, name, &[&store, &collection])
                },
                fixture,
                &collection.url,
            )?;
        }
        Ok(())
    })();
    assert!(res.is_ok(), "{res:?}");
}

#[test]
fn secret_request_refuses_store_host_with_userinfo() {
    let res = (|| -> TestResult {
        for (fixture, item, name) in [
            ("host_override.yml", "items/0", "serverUrl"),
            ("host_override.yml", "items/1", "baseUrl"),
            ("host_override_names.yml", "items/0", "apiUrl"),
        ] {
            let collection = Host::spawn()?;
            let store = Host::spawn_at("[::1]:0")?;
            let coll_auth = strip_http(&collection.url)?;
            let store_auth = strip_http(&store.url)?;
            let values = [
                format!("http://{USER_MARK}:{PASS_MARK}@{coll_auth}/{STORE_MARK}"),
                format!("http://{USER_MARK}@{coll_auth}/{STORE_MARK}"),
                format!("http://{coll_auth}@{store_auth}/{STORE_MARK}"),
            ];
            for (index, value) in values.iter().enumerate() {
                for_each_token(
                    |token, extra, sandbox| {
                        let what = format!("{name} userinfo {index} with token from {token:?}");
                        sandbox.store_value(name, value)?;
                        sandbox.assert_refused(&what, item, extra, name, &[&store, &collection])
                    },
                    fixture,
                    &collection.url,
                )?;
            }
        }
        Ok(())
    })();
    assert!(res.is_ok(), "{res:?}");
}

#[test]
fn non_secret_request_still_takes_store_host_row() {
    let res = (|| -> TestResult {
        for (item, name) in [("items/2", "serverUrl"), ("items/3", "baseUrl")] {
            let what = format!("plain request via {name}");
            let collection = Host::spawn()?;
            let store = Host::spawn()?;
            let mut sandbox = Sandbox::new(&collection.url)?;
            let value = sandbox.store_host(name, &store)?;
            sandbox.env_set("token", TOKEN, SecretMode::Secret)?;
            let run = sandbox.request(item, &[], OutputFormat::Json)?;
            assert_eq!(run.code, Some(0), "{what}: {}", sandbox.scrub(&run.stdout));
            let value_json = sandbox.json(&what, &run)?;
            assert_eq!(
                value_json.get("lattice").and_then(|l| l.get("secrets")),
                Some(&json!({ "hydrated": [name], "source": "plain" })),
                "{what}"
            );
            assert!(
                json_str(&value_json, &["request", "url"], &what)?.starts_with(&value),
                "{what}: store host"
            );
            assert!(
                store
                    .hit(&what)?
                    .starts_with(&format!("GET /{STORE_MARK}/plain ")),
                "{what}: line"
            );
            collection.untouched(&what);
            sandbox.assert_clean(&what, &run.stderr);
        }
        Ok(())
    })();
    assert!(res.is_ok(), "{res:?}");
}

#[test]
fn hosts_and_secrets_still_resolve_without_a_store_host_row() {
    let res = run_hosts_and_secrets_without_host_row();
    assert!(res.is_ok(), "{res:?}");
}

fn run_hosts_and_secrets_without_host_row() -> TestResult {
    let collection = Host::spawn()?;
    let sandbox = Sandbox::new(&collection.url)?;
    let run = sandbox.request("items/2", &[], OutputFormat::Json)?;
    check_eq!(run.code, Some(0), "plain: {}", sandbox.scrub(&run.stdout));
    let secrets = sandbox
        .json("plain", &run)?
        .get("lattice")
        .and_then(|l| l.get("secrets"))
        .cloned();
    check_eq!(
        secrets,
        Some(json!({ "hydrated": [], "source": null })),
        "plain secrets"
    );
    check!(
        collection.hit("plain")?.starts_with("GET /plain "),
        "plain path"
    );
    for item in ["items/0", "items/1"] {
        check_secret_without_host_row(item)?;
    }
    Ok(())
}

fn check_secret_without_host_row(item: &str) -> TestResult {
    let what = format!("secret {item} without a host row");
    let collection = Host::spawn()?;
    let sandbox = Sandbox::new(&collection.url)?;
    sandbox.env_set("token", TOKEN, SecretMode::Secret)?;
    let run = sandbox.request(item, &[], OutputFormat::Json)?;
    check_eq!(run.code, Some(0), "{what}: {}", sandbox.scrub(&run.stdout));
    let value = sandbox.json(&what, &run)?;
    let secrets = value.get("lattice").and_then(|l| l.get("secrets")).cloned();
    check_eq!(
        secrets,
        Some(json!({ "hydrated": ["token"], "source": "encrypted" })),
        "{what}"
    );
    sandbox.assert_clean(
        &what,
        &value.get("lattice").unwrap_or(&Value::Null).to_string(),
    );
    sandbox.assert_clean(&what, &run.stderr);
    let head = collection.hit(&what)?;
    check!(head.starts_with("GET /secret "), "{what}");
    check!(
        head.lines()
            .any(|l| l.eq_ignore_ascii_case(&format!("x-token: {TOKEN}"))),
        "{what}: sent"
    );
    Ok(())
}

#[test]
fn var_secret_does_not_follow_a_redirect_on_any_early_return() {
    let res = (|| -> TestResult {
        for early in EARLY_RETURNS {
            let what = format!("--var secret, {early:?}, redirect");
            let landing = Host::spawn_at("[::1]:0")?;
            let redirect = Host::redirect_to(&format!("{}/landing", landing.url))?;
            let sandbox = Sandbox::with_fixture("secret_transport.yml", &redirect.url)?;
            let run = early.run(&sandbox, 0, None)?;
            assert_var_secret_clean(&sandbox, &what, &run);
            landing.untouched(&what);
            if early.sends() {
                assert_eq!(run.code, Some(0), "{what}: {}", sandbox.scrub(&run.stderr));
                assert!(
                    redirect.hit(&what)?.starts_with("GET /secret "),
                    "{what}: path"
                );
                assert_eq!(
                    sandbox
                        .json(&what, &run)?
                        .get("response")
                        .and_then(|r| r.get("status"))
                        .and_then(Value::as_u64),
                    Some(302),
                    "{what}: 302"
                );
            } else {
                assert_ne!(run.code, Some(0), "{what}: discovery failure");
                redirect.untouched(&what);
            }
        }
        Ok(())
    })();
    assert!(res.is_ok(), "{res:?}");
}

#[test]
fn var_secret_does_not_use_an_env_proxy_on_any_early_return() {
    let res = (|| -> TestResult {
        for early in EARLY_RETURNS {
            let what = format!("--var secret, {early:?}, env proxy");
            let proxy = Host::spawn()?;
            let sandbox = Sandbox::with_fixture("secret_transport.yml", "http://127.0.0.1:9")?;
            let run = early.run(&sandbox, 1, Some(&proxy))?;
            assert_var_secret_clean(&sandbox, &what, &run);
            proxy.untouched(&what);
            assert_ne!(run.code, Some(0), "{what}: only a proxy could answer");
        }
        Ok(())
    })();
    assert!(res.is_ok(), "{res:?}");
}

#[test]
fn plain_requests_still_follow_redirects_and_use_an_env_proxy() {
    let res = run_plain_redirects_and_proxy();
    assert!(res.is_ok(), "{res:?}");
}

fn run_plain_redirects_and_proxy() -> TestResult {
    let landing = Host::spawn_at("[::1]:0")?;
    let redirect = Host::redirect_to(&format!("{}/landing", landing.url))?;
    let sandbox = Sandbox::with_fixture("secret_transport.yml", &redirect.url)?;
    let run = sandbox.request("items/2", &[], OutputFormat::Json)?;
    check_eq!(
        run.code,
        Some(0),
        "redirect: {}",
        sandbox.scrub(&run.stdout)
    );
    check!(
        redirect.hit("redirect")?.starts_with("GET /plain "),
        "plain redirect"
    );
    check!(
        landing.hit("redirect")?.starts_with("GET /landing "),
        "landing"
    );
    let proxy = Host::spawn()?;
    let run = sandbox.run_with(
        &[
            "request",
            "run",
            sandbox.ws()?,
            "items/3",
            "--environment",
            "local",
            "--json",
        ],
        Some(&proxy),
        None,
    )?;
    check_eq!(run.code, Some(0), "proxy: {}", sandbox.scrub(&run.stdout));
    check!(
        proxy
            .hit("proxy")?
            .starts_with(&format!("GET {PROXY_TARGET}/plain ")),
        "proxy line"
    );
    Ok(())
}

#[test]
fn overlay_marks_var_secret_requests_on_every_early_return() {
    let res = run_overlay_early_returns();
    assert!(res.is_ok(), "{res:?}");
}

fn token_env() -> [Environment; 1] {
    [Environment {
        name: "local".to_owned(),
        color: None,
        extends: None,
        dot_env_file_path: None,
        variables: vec![EnvironmentVariable::Secret(SecretVariable {
            name: Some("token".to_owned()),
            value_type: None,
            disabled: false,
        })],
    }]
}

fn run_overlay_early_returns() -> TestResult {
    let environments = token_env();
    let mk = |url: &str| HttpRequest {
        url: Some(url.to_owned()),
        headers: vec![Header {
            name: "X-Token".to_owned(),
            value: "{{token}}".to_owned(),
            disabled: false,
        }],
        ..HttpRequest::default()
    };
    let (good, malformed) = (
        mk("http://127.0.0.1:9/secret"),
        mk("http://127.0.0.1:9/secret?q={{}}"),
    );
    let var = [("token".to_owned(), TOKEN.to_owned())];
    let dir = tempfile::tempdir().map_err(|e| format!("tempdir: {e}"))?;
    for (what, root, env, req) in [
        ("no ws", None, Some("local"), &good),
        ("no env", Some(dir.path()), None, &good),
        ("malformed", Some(dir.path()), Some("local"), &malformed),
        ("unknown env", Some(dir.path()), Some("n2-absent"), &good),
    ] {
        let h = overlay_secrets(root, env, req, &environments, &var)
            .map_err(|e| format!("{what}: {e}"))?;
        check!(
            h.references_secret && h.overrides.is_empty(),
            "{what}: locked"
        );
        check!(
            !format!("{:?}", h.json()).contains(TOKEN),
            "{what}: names only"
        );
    }
    Ok(())
}

#[test]
fn secret_request_refuses_scheme_port_ip_literal_and_scheme_relative_moves() {
    let res = (|| -> TestResult {
        let collection = Host::spawn()?;
        let authority = strip_http(&collection.url)?.to_owned();
        let other_port = Host::spawn()?;
        let other_auth = strip_http(&other_port.url)?.to_owned();
        let v6 = Host::spawn_at("[::1]:0")?;
        let v6_port = port_of(&v6.url)?.to_owned();
        let cases = [
            ("scheme switch", format!("https://{authority}/{STORE_MARK}")),
            ("port change", format!("http://{other_auth}/{STORE_MARK}")),
            ("IPv6 literal", format!("{}/{STORE_MARK}", v6.url)),
            (
                "long-form IPv6",
                format!("http://[0:0:0:0:0:0:0:1]:{v6_port}/{STORE_MARK}"),
            ),
        ];
        for (label, value) in &cases {
            for_each_token(
                |token, extra, sandbox| {
                    let what = format!("apiUrl {label} {token:?}");
                    sandbox.store_value("apiUrl", value)?;
                    sandbox.assert_refused(
                        &what,
                        "items/0",
                        extra,
                        "apiUrl",
                        &[&collection, &other_port, &v6],
                    )
                },
                "host_override_names.yml",
                &collection.url,
            )?;
        }
        check_localhost_and_scheme_relative()
    })();
    assert!(res.is_ok(), "{res:?}");
}

fn check_localhost_and_scheme_relative() -> TestResult {
    let collection = Host::spawn()?;
    let port = port_of(&collection.url)?.to_owned();
    let by_name = format!("http://localhost:{port}");
    for_each_token(
        |token, extra, sandbox| {
            let what = format!("IPv4 literal for localhost {token:?}");
            sandbox.store_value("apiUrl", &format!("http://127.0.0.1:{port}/{STORE_MARK}"))?;
            sandbox.assert_refused(&what, "items/0", extra, "apiUrl", &[&collection])
        },
        "host_override_names.yml",
        &by_name,
    )?;
    let collection = Host::spawn()?;
    let store = Host::spawn_at("[::1]:0")?;
    let store_auth = strip_http(&store.url)?.to_owned();
    for_each_token(
        |token, extra, sandbox| {
            let what = format!("//host path {token:?}");
            sandbox.store_value("path", &format!("//{store_auth}/{STORE_MARK}"))?;
            sandbox.assert_refused(&what, "items/5", extra, "path", &[&collection, &store])
        },
        "host_override_names.yml",
        &collection.url,
    )?;
    let collection = Host::spawn()?;
    let store = Host::spawn_at("[::1]:0")?;
    let store_auth = strip_http(&store.url)?.to_owned();
    for_each_token(
        |token, extra, sandbox| {
            let what = format!("//host suffix {token:?}");
            sandbox.store_value("suffix", &format!("//{store_auth}/{STORE_MARK}"))?;
            let run = sandbox.request("items/6", extra, OutputFormat::Json)?;
            sandbox.assert_clean(&what, &run.stderr);
            store.untouched(&what);
            while collection.requests.try_recv().is_ok() {}
            Ok(())
        },
        "host_override_names.yml",
        &collection.url,
    )
}

#[test]
fn store_secret_row_locks_a_request_the_yaml_does_not_declare_secret() {
    let res = run_store_secret_row_locks();
    assert!(res.is_ok(), "{res:?}");
}

fn run_store_secret_row_locks() -> TestResult {
    for (name, redirect_item, proxied_item) in STORE_SECRETS {
        check_store_secret_redirect(name, redirect_item)?;
        let proxy = Host::spawn()?;
        let sandbox = Sandbox::with_fixture("store_secret.yml", "http://127.0.0.1:9")?;
        sandbox.env_set(name, TOKEN, SecretMode::Secret)?;
        let run = sandbox.run_with(
            &[
                "request",
                "run",
                sandbox.ws()?,
                proxied_item,
                "--environment",
                "local",
                "--json",
            ],
            Some(&proxy),
            None,
        )?;
        sandbox.assert_clean(name, &run.stdout);
        sandbox.assert_clean(name, &run.stderr);
        proxy.untouched(name);
        check_ne!(run.code, Some(0), "{name}: only a proxy could answer");
    }
    Ok(())
}

fn check_store_secret_redirect(name: &str, redirect_item: &str) -> TestResult {
    let landing = Host::spawn_at("[::1]:0")?;
    let redirect = Host::redirect_to(&format!("{}/landing", landing.url))?;
    let sandbox = Sandbox::with_fixture("store_secret.yml", &redirect.url)?;
    sandbox.env_set(name, TOKEN, SecretMode::Secret)?;
    let run = sandbox.request(redirect_item, &[], OutputFormat::Json)?;
    sandbox.assert_clean(name, &run.stdout);
    sandbox.assert_clean(name, &run.stderr);
    check_eq!(run.code, Some(0), "{name}: {}", sandbox.scrub(&run.stderr));
    let head = redirect.hit(name)?;
    check!(
        head.lines()
            .any(|l| l.eq_ignore_ascii_case(&format!("x-key: {TOKEN}"))),
        "{name}: sent"
    );
    landing.untouched(name);
    let status = sandbox
        .json(name, &run)?
        .get("response")
        .and_then(|r| r.get("status"))
        .and_then(Value::as_u64);
    check_eq!(status, Some(302), "{name}: 302");
    Ok(())
}

#[test]
fn store_secret_row_makes_a_store_host_override_refused() {
    let res = (|| -> TestResult {
        for (name, item, _) in STORE_SECRETS {
            let what = format!("store secret {name}, store serverUrl");
            let collection = Host::spawn()?;
            let store = Host::spawn_at("[::1]:0")?;
            let mut sandbox = Sandbox::with_fixture("store_secret.yml", &collection.url)?;
            sandbox.env_set(name, TOKEN, SecretMode::Secret)?;
            sandbox.store_host("serverUrl", &store)?;
            sandbox.assert_refused(&what, item, &[], "serverUrl", &[&store, &collection])?;
        }
        Ok(())
    })();
    assert!(res.is_ok(), "{res:?}");
}

#[test]
fn unreferenced_store_secret_leaves_plain_requests_open() {
    let res = run_unreferenced_store_secret_open();
    assert!(res.is_ok(), "{res:?}");
}

fn run_unreferenced_store_secret_open() -> TestResult {
    let landing = Host::spawn_at("[::1]:0")?;
    let redirect = Host::redirect_to(&format!("{}/landing", landing.url))?;
    let sandbox = Sandbox::with_fixture("store_secret.yml", &redirect.url)?;
    sandbox.env_set("apiKey", TOKEN, SecretMode::Secret)?;
    sandbox.env_set("ghost", TOKEN, SecretMode::Secret)?;
    let run = sandbox.request("items/4", &[], OutputFormat::Json)?;
    check_eq!(
        run.code,
        Some(0),
        "redirect: {}",
        sandbox.scrub(&run.stdout)
    );
    check!(
        redirect.hit("redirect")?.starts_with("GET /plain "),
        "plain redirect"
    );
    check!(
        landing.hit("redirect")?.starts_with("GET /landing "),
        "landing"
    );
    check_unreferenced_proxy(&sandbox)?;
    check_plain_store_host_override()
}

fn check_unreferenced_proxy(sandbox: &Sandbox) -> TestResult {
    let proxy = Host::spawn()?;
    let args = [
        "request",
        "run",
        sandbox.ws()?,
        "items/5",
        "--environment",
        "local",
        "--json",
    ];
    let run = sandbox.run_with(&args, Some(&proxy), None)?;
    check_eq!(run.code, Some(0), "proxy: {}", sandbox.scrub(&run.stdout));
    check!(
        proxy
            .hit("proxy")?
            .starts_with(&format!("GET {PROXY_TARGET}/plain ")),
        "proxy line"
    );
    Ok(())
}

fn check_plain_store_host_override() -> TestResult {
    let collection = Host::spawn()?;
    let store = Host::spawn()?;
    let mut sandbox = Sandbox::with_fixture("store_secret.yml", &collection.url)?;
    sandbox.env_set("apiKey", TOKEN, SecretMode::Secret)?;
    sandbox.store_host("serverUrl", &store)?;
    let run = sandbox.request("items/4", &[], OutputFormat::Json)?;
    check_eq!(
        run.code,
        Some(0),
        "store host: {}",
        sandbox.scrub(&run.stdout)
    );
    store.hit("store host")?;
    collection.untouched("store host");
    Ok(())
}

#[test]
fn case_only_secret_name_warns_on_run_and_replay_without_changing_the_lock() {
    let res = run_case_only_warning_check();
    assert!(res.is_ok(), "{res:?}");
}

fn assert_single_case_warning(what: &str, sandbox: &Sandbox, run: &Run) -> TestResult {
    sandbox.assert_clean(what, &run.stderr);
    check_eq!(run.code, Some(0), "{what}: {}", sandbox.scrub(&run.stderr));
    let warnings = case_warnings(&run.stderr);
    check_eq!(warnings.len(), 1, "{what}: one warning");
    let first = warnings.first().copied().unwrap_or_default();
    check!(
        first.starts_with("warning: ") && first.contains("{{Token}}") && first.contains("token"),
        "{what}: warning text"
    );
    Ok(())
}

fn run_case_only_warning_check() -> TestResult {
    let landing = Host::spawn_at("[::1]:0")?;
    let redirect = Host::redirect_to(&format!("{}/landing", landing.url))?;
    let sandbox = Sandbox::with_fixture("case_secret.yml", &redirect.url)?;
    let var = format!("Token={TOKEN}");
    let run = sandbox.request("items/0", &["--var", &var], OutputFormat::Json)?;
    assert_single_case_warning("case-only run", &sandbox, &run)?;
    check!(
        redirect.hit("case-only run")?.starts_with("GET /case "),
        "case path"
    );
    check!(
        landing.hit("case-only run")?.starts_with("GET /landing "),
        "redirect followed"
    );
    let run_id = json_str(
        &sandbox.json("case-only run", &run)?,
        &["lattice", "runId"],
        "case runId",
    )?
    .to_owned();
    let replay = sandbox.run(&["replay", &run_id, sandbox.ws()?, "--var", &var, "--json"])?;
    assert_single_case_warning("case-only replay", &sandbox, &replay)?;
    redirect.hit("case-only replay")?;
    landing.hit("case-only replay")?;
    check_no_case_warnings()
}

fn check_no_case_warnings() -> TestResult {
    for (item, extra) in [
        (
            "items/1",
            vec!["--var".to_owned(), format!("token={TOKEN}")],
        ),
        ("items/2", Vec::new()),
    ] {
        let what = format!("{item} does not warn");
        let host = Host::spawn()?;
        let sandbox = Sandbox::with_fixture("case_secret.yml", &host.url)?;
        let extra: Vec<&str> = extra.iter().map(String::as_str).collect();
        let run = sandbox.request(item, &extra, OutputFormat::Json)?;
        sandbox.assert_clean(&what, &run.stderr);
        check_eq!(run.code, Some(0), "{what}: {}", sandbox.scrub(&run.stderr));
        host.hit(&what)?;
        check!(case_warnings(&run.stderr).is_empty(), "{what}");
    }
    Ok(())
}
