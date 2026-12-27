//! The shipped `facet` and `probe` binaries for tests that drive them.
//!
//! Every test process asks for them, and nextest runs each test in its own
//! process. `cargo build` re-links `<target-dir>/<profile>/<bin>` on every
//! call, fresh or not, so a process spawning that path while another builds
//! can see it missing. Two rules keep every spawn safe:
//!
//! - The build uses its own target dir, `<target>/facet-record-shipped/target`,
//!   so it never re-links `target/<profile>/facet` or `probe`, which the
//!   `facet-cli` and `probe-cli` tests spawn as `CARGO_BIN_EXE_*`.
//! - Each process takes a lock, runs the one build invocation below, and
//!   copies each binary to a path named for its contents. Tests spawn the
//!   copy, which no build touches.

use std::{
    fs::{self, File},
    path::{Path, PathBuf},
    process::Command,
    sync::OnceLock,
    time::UNIX_EPOCH,
};

use serde_json::Value;

/// `facet` or `probe`, built from this workspace with the profile running
/// this test. The build is a no-op when fresh and rebuilds
/// when a source changed, so the binary is never stale.
pub(crate) fn shipped(bin: &str) -> &'static Path {
    static BINS: OnceLock<Result<[PathBuf; 2], String>> = OnceLock::new();
    let bins = BINS.get_or_init(build);
    assert!(bins.is_ok(), "shipped binaries build failed: {bins:?}");
    let Ok([facet, probe]) = bins else {
        return Path::new("");
    };
    match bin {
        "facet" => facet,
        "probe" => probe,
        other => {
            assert_eq!(other, "facet", "no shipped binary named {other}");
            Path::new("")
        }
    }
}

fn locate_target() -> Result<(PathBuf, String, Option<String>), String> {
    let exe = std::env::current_exe().map_err(|e| format!("current_exe: {e}"))?;
    let profile_dir = exe
        .parent()
        .and_then(Path::parent)
        .ok_or_else(|| "missing profile directory".to_owned())?;
    let profile = profile_dir
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| "non-utf8 profile name".to_owned())?
        .to_owned();
    let parent = profile_dir
        .parent()
        .ok_or_else(|| "missing target directory".to_owned())?;
    if parent.join("CACHEDIR.TAG").exists() {
        return Ok((parent.to_path_buf(), profile, None));
    }
    let root = parent
        .parent()
        .ok_or_else(|| "missing outer target directory".to_owned())?
        .to_path_buf();
    let triple = parent
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| "non-utf8 target triple".to_owned())?
        .to_owned();
    Ok((root, profile, Some(triple)))
}

fn run_cargo_build(
    shipped: &Path,
    profile: &str,
    triple: Option<&str>,
) -> Result<Vec<Value>, String> {
    let mut command = Command::new(env!("CARGO"));
    command
        .args(["build", "--locked"])
        .args(["-p", "facet-cli", "--bin", "facet"])
        .args(["-p", "probe-cli", "--bin", "probe"])
        .args(["--message-format", "json-render-diagnostics"])
        .args([
            "--profile",
            if profile == "debug" { "dev" } else { profile },
        ])
        .arg("--target-dir")
        .arg(shipped.join("target"))
        .current_dir(env!("CARGO_MANIFEST_DIR"));
    if let Some(triple) = triple {
        command.arg("--target").arg(triple);
    }
    let output = command.output().map_err(|e| format!("cargo run: {e}"))?;
    if !output.status.success() {
        return Err(format!(
            "cargo build -p facet-cli -p probe-cli failed:\n{}",
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect())
}

fn find_built(messages: &[Value], copies: &Path, bin: &str) -> Result<PathBuf, String> {
    let path = messages
        .iter()
        .filter(|message| {
            message.get("reason").and_then(Value::as_str) == Some("compiler-artifact")
                && message
                    .get("target")
                    .and_then(|target| target.get("name"))
                    .and_then(Value::as_str)
                    == Some(bin)
        })
        .find_map(|message| {
            message
                .get("executable")
                .and_then(Value::as_str)
                .map(PathBuf::from)
        })
        .ok_or_else(|| format!("cargo should report the {bin} executable"))?;
    copy(&path, copies, bin)
}

fn build() -> Result<[PathBuf; 2], String> {
    let (target, profile, triple) = locate_target()?;
    let shipped = target.join("facet-record-shipped");
    let copies = shipped.join(&profile).join("bins");
    fs::create_dir_all(&copies).map_err(|e| format!("create_dir_all: {e}"))?;
    // Held until this function returns: one build and copy at a time.
    let lock = File::create(copies.join(".lock")).map_err(|e| format!("lock file: {e}"))?;
    lock.lock().map_err(|e| format!("lock build: {e}"))?;
    let messages = run_cargo_build(&shipped, &profile, triple.as_deref())?;
    let bins = [
        find_built(&messages, &copies, "facet")?,
        find_built(&messages, &copies, "probe")?,
    ];
    drop(lock);
    Ok(bins)
}

/// `path` copied to `<copies>/<bin>-<size>-<mtime>`, written once and
/// renamed into place, so a spawn never sees a partial file. Older copies
/// of `bin` are removed; a process still running one keeps its inode.
fn copy(path: &Path, copies: &Path, bin: &str) -> Result<PathBuf, String> {
    let metadata = fs::metadata(path).map_err(|e| format!("metadata: {e}"))?;
    let modified = metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |since| since.as_nanos());
    let name = format!("{bin}-{}-{modified}", metadata.len());
    let target = copies.join(&name);
    if !target.exists() {
        let partial = copies.join(format!(".{name}.partial"));
        fs::copy(path, &partial).map_err(|e| format!("copy binary: {e}"))?;
        fs::rename(&partial, &target).map_err(|e| format!("rename binary: {e}"))?;
    }
    for entry in fs::read_dir(copies).map_err(|e| format!("read_dir: {e}"))? {
        let entry = entry.map_err(|e| format!("dir entry: {e}"))?;
        let file_name = entry.file_name();
        let file_name = file_name.to_string_lossy();
        if file_name.starts_with(&format!("{bin}-")) && file_name != name {
            fs::remove_file(entry.path()).ok();
        }
    }
    Ok(target)
}
