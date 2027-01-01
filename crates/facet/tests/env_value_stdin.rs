//! P1b G3 / H12: `facet env set --value-stdin`, and the `--value --secret`
//! warning.
//!
//! A piped value is stored without one trailing newline, `env list` shows
//! metadata only, and a later run hydrates the exact value. Every refusal
//! (empty, a terminal, `--value` too, not UTF-8) is `invalid_arguments`
//! (exit 2), stores nothing and echoes nothing. `--value` with `--secret`
//! prints one stderr warning that holds no value.
//!
//! These drive the shipped binary and touch no network: the one send goes
//! to a loopback mock. Every value below is a canary, not a credential.

#![cfg(unix)]

#[path = "common/json_idx.rs"]
mod json_idx;
#[path = "common/json_key.rs"]
mod json_key;
#[path = "common/sandbox.rs"]
mod sandbox;
#[path = "common/sandbox_secret.rs"]
mod sandbox_secret;
#[path = "common/serve_once.rs"]
mod serve_once;

use std::{
    io::Write,
    process::{Output, Stdio},
};

use json_idx::JsonIdx;
use json_key::JsonKey;
use sandbox::Sandbox;
use serde_json::{Value, json};
use serve_once::serve_once;

const CANARY: &str = "h12-stdin-canary-value";
const ARGV_CANARY: &str = "h12-argv-canary-value";
const INVALID_ARGUMENTS_EXIT: i32 = 2;

fn env_set(
    sandbox: &Sandbox,
    ws: &str,
    extra: &[&str],
    stdin: Option<&[u8]>,
) -> std::io::Result<Output> {
    let mut command = sandbox.facet();
    command
        .args([
            "env",
            "set",
            ws,
            "--environment",
            "local",
            "--name",
            "token",
        ])
        .args(extra)
        .arg("--json")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    match stdin {
        Some(_) => command.stdin(Stdio::piped()),
        None => command.stdin(Stdio::null()),
    };
    let mut child = command.spawn()?;
    if let Some(bytes) = stdin {
        // A refusal may exit before reading; a closed pipe is not a failure.
        if let Some(mut stdin) = child.stdin.take() {
            drop(stdin.write_all(bytes));
        }
    }
    child.wait_with_output()
}

fn text(output: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

fn assert_no_canary(what: &str, text: &str) {
    for canary in [CANARY, ARGV_CANARY] {
        assert!(!text.contains(canary), "{what}: a value was printed");
    }
}

fn entries(sandbox: &Sandbox, ws: &str) -> Result<Value, Box<dyn std::error::Error>> {
    let list = sandbox
        .facet()
        .args(["env", "list", ws, "--json"])
        .output()?;
    if !list.status.success() {
        return Err("env list failed".into());
    }
    assert_no_canary("env list", &text(&list));
    let document: Value = serde_json::from_slice(&list.stdout)?;
    Ok(document.key("entries").clone())
}

fn assert_metadata_entry(listed: &Value, what: &str) {
    let entries = listed.as_array();
    assert!(entries.is_some(), "{what}: entries array");
    let Some(entries) = entries else { return };
    assert_eq!(entries.len(), 1, "{what}");
    let Some(entry) = entries.first() else { return };
    assert_eq!(entry.key("environment"), "local", "{what}");
    assert_eq!(entry.key("name"), "token", "{what}");
    assert_eq!(entry.key("secret"), true, "{what}");
    let mut keys: Vec<&str> = entry
        .as_object()
        .map(|object| object.keys().map(String::as_str).collect())
        .unwrap_or_default();
    keys.sort_unstable();
    assert_eq!(
        keys,
        ["environment", "name", "secret", "updatedAt"],
        "{what}"
    );
}

type PipedStored = (
    Sandbox,
    std::path::PathBuf,
    std::thread::JoinHandle<Vec<u8>>,
);

fn store_piped_value(newline: &str) -> Result<PipedStored, Box<dyn std::error::Error>> {
    let sandbox = Sandbox::new()?;
    let (url, server) = serve_once(br#"{"ok":true}"#.to_vec(), "application/json")?;
    let workspace = sandbox.secret_workspace(&url)?;
    let ws = workspace.to_str().ok_or("workspace path")?;
    let piped = format!("{CANARY}{newline}");
    let set = env_set(
        &sandbox,
        ws,
        &["--value-stdin", "--secret"],
        Some(piped.as_bytes()),
    )?;
    let what = format!("newline {newline:?}");
    if !set.status.success() {
        return Err(format!("{what}: {}", text(&set)).into());
    }
    assert_no_canary(&what, &text(&set));
    if String::from_utf8_lossy(&set.stderr).contains("warning:") {
        return Err(format!("{what}: --value-stdin warned").into());
    }
    let listed = entries(&sandbox, ws)?;
    assert_metadata_entry(&listed, &what);
    Ok((sandbox, workspace, server))
}

fn assert_hydrated_run(
    sandbox: &Sandbox,
    workspace: &std::path::Path,
    server: std::thread::JoinHandle<Vec<u8>>,
    newline: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    let ws = workspace.to_str().ok_or("workspace path")?;
    let what = format!("newline {newline:?}");
    let run = sandbox
        .facet()
        .args([
            "request",
            "run",
            ws,
            "items/0",
            "--environment",
            "local",
            "--json",
        ])
        .output()?;
    if !run.status.success() {
        return Err(format!("{what}: run {}", text(&run)).into());
    }
    assert_no_canary(&format!("{what} run"), &text(&run));
    // `serve_once` returns the request body, `{"token":"{{token}}"}`
    // rendered: exactly the value, with no newline kept.
    let received = server
        .join()
        .map_err(|error| format!("mock server panicked: {error:?}"))?;
    if received != format!(r#"{{"token":"{CANARY}"}}"#).into_bytes() {
        return Err(format!("{what}: the hydrated value differs").into());
    }
    Ok(())
}

#[test]
fn a_piped_value_round_trips_without_its_newline_and_lists_as_metadata() {
    for newline in ["\n", "\r\n", ""] {
        let (sandbox, workspace, server) = store_piped_value(newline).unwrap();
        assert_hydrated_run(&sandbox, &workspace, server, newline).unwrap();
    }
}

fn assert_refusal(
    sandbox: &Sandbox,
    ws: &str,
    what: &str,
    extra: &[&str],
    stdin: Option<&[u8]>,
) -> Result<(), Box<dyn std::error::Error>> {
    let output = env_set(sandbox, ws, extra, stdin)?;
    if output.status.code() != Some(INVALID_ARGUMENTS_EXIT) {
        return Err(format!("{what}: {}", text(&output)).into());
    }
    let envelope: Value = serde_json::from_slice(&output.stdout)?;
    if *envelope.key("error").key("category") != "invalid_arguments" {
        return Err(format!("{what}: unexpected envelope {envelope}").into());
    }
    assert_no_canary(what, &text(&output));
    Ok(())
}

#[test]
fn every_value_stdin_refusal_is_invalid_arguments_and_stores_nothing() {
    let sandbox = Sandbox::new().unwrap();
    let workspace = sandbox.secret_workspace("http://127.0.0.1:9").unwrap();
    let ws = workspace.to_str().unwrap();
    let mut not_utf8 = CANARY.as_bytes().to_vec();
    not_utf8.push(0xff);
    for secret in [false, true] {
        let extra: &[&str] = if secret {
            &["--value-stdin", "--secret"]
        } else {
            &["--value-stdin"]
        };
        assert_refusal(&sandbox, ws, "empty", extra, Some(b"")).unwrap();
        assert_refusal(&sandbox, ws, "newline only", extra, Some(b"\n")).unwrap();
        assert_refusal(&sandbox, ws, "crlf only", extra, Some(b"\r\n")).unwrap();
        assert_refusal(&sandbox, ws, "not UTF-8", extra, Some(&not_utf8)).unwrap();
    }
    assert_eq!(
        entries(&sandbox, ws).unwrap(),
        json!([]),
        "a refusal stored a value"
    );
}

#[test]
fn value_stdin_argument_conflicts_are_invalid_arguments() {
    let sandbox = Sandbox::new().unwrap();
    let workspace = sandbox.secret_workspace("http://127.0.0.1:9").unwrap();
    let ws = workspace.to_str().unwrap();
    let piped = format!("{CANARY}\n");
    for secret in [false, true] {
        let extra: &[&str] = if secret {
            &["--value-stdin", "--value", ARGV_CANARY, "--secret"]
        } else {
            &["--value-stdin", "--value", ARGV_CANARY]
        };
        assert_refusal(&sandbox, ws, "--value too", extra, Some(piped.as_bytes())).unwrap();
    }
    let neither: &[&str] = &["--secret"];
    assert_refusal(&sandbox, ws, "neither", neither, None).unwrap();
    assert_eq!(
        entries(&sandbox, ws).unwrap(),
        json!([]),
        "a refusal stored a value"
    );
}

/// macOS only: `script` gives the shipped binary a terminal for stdin. The
/// refusal logic itself is unit-tested in `env.rs` on every platform.
#[cfg(target_os = "macos")]
fn terminal_stdin_output(sandbox: &Sandbox, ws: &str) -> std::io::Result<std::process::Output> {
    let facet = sandbox.facet();
    let mut command = std::process::Command::new("/usr/bin/script");
    command
        .args(["-q", "/dev/null"])
        .arg(facet.get_program())
        .args([
            "env",
            "set",
            ws,
            "--environment",
            "local",
            "--name",
            "token",
        ])
        .args(["--value-stdin", "--secret", "--json"])
        .stdin(Stdio::null());
    for (key, value) in facet.get_envs() {
        match value {
            Some(value) => command.env(key, value),
            None => command.env_remove(key),
        };
    }
    if let Some(dir) = facet.get_current_dir() {
        command.current_dir(dir);
    }
    command.output()
}

#[cfg(target_os = "macos")]
#[test]
fn a_terminal_stdin_is_refused() {
    let sandbox = Sandbox::new().unwrap();
    let workspace = sandbox.secret_workspace("http://127.0.0.1:9").unwrap();
    let ws = workspace.to_str().unwrap();
    let output = terminal_stdin_output(&sandbox, ws).unwrap();
    assert_eq!(
        output.status.code(),
        Some(INVALID_ARGUMENTS_EXIT),
        "{}",
        text(&output)
    );
    assert!(text(&output).contains("invalid_arguments"));
    assert_eq!(
        entries(&sandbox, ws).unwrap(),
        json!([]),
        "a terminal stored a value"
    );
}

#[cfg(target_os = "macos")]
#[test]
fn a_piped_stdin_control_stores_the_value() {
    let sandbox = Sandbox::new().unwrap();
    let workspace = sandbox.secret_workspace("http://127.0.0.1:9").unwrap();
    let ws = workspace.to_str().unwrap();
    let set = env_set(
        &sandbox,
        ws,
        &["--value-stdin", "--secret"],
        Some(CANARY.as_bytes()),
    )
    .unwrap();
    assert!(set.status.success(), "control: {}", text(&set));
    assert_eq!(entries(&sandbox, ws).unwrap().as_array().unwrap().len(), 1);
}

#[test]
fn value_with_secret_warns_once_without_the_value() {
    let sandbox = Sandbox::new().unwrap();
    let workspace = sandbox.secret_workspace("http://127.0.0.1:9").unwrap();
    let ws = workspace.to_str().unwrap();

    let output = env_set(&sandbox, ws, &["--value", ARGV_CANARY, "--secret"], None).unwrap();
    assert!(output.status.success(), "{}", text(&output));
    let stderr = String::from_utf8_lossy(&output.stderr);
    let warnings: Vec<&str> = stderr
        .lines()
        .filter(|line| line.starts_with("warning:"))
        .collect();
    assert_eq!(warnings.len(), 1, "one warning");
    let warning = warnings.first().unwrap();
    assert!(
        warning.contains("--value-stdin"),
        "the warning names the fix"
    );
    assert!(warning.contains("argv"), "the warning names the exposure");
    assert_no_canary("--value --secret", &text(&output));
    assert_eq!(*entries(&sandbox, ws).unwrap().idx(0).key("secret"), true);

    // Without --secret, nothing changes: no warning.
    let output = env_set(&sandbox, ws, &["--value", ARGV_CANARY], None).unwrap();
    assert!(output.status.success(), "{}", text(&output));
    assert!(
        !String::from_utf8_lossy(&output.stderr).contains("warning:"),
        "--value without --secret warned"
    );
}
