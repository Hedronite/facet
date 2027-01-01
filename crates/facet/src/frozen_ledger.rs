//! Lattice eval ledger for `facet apply --frozen` (T3/T4).

use std::path::{Path, PathBuf};

use facet_record::{ConfigOverrides, actor_from_env, open_store, session_from_env};
use lattice::{BodyInput, MachineStore, NewRun, RunRow, WorkspaceStore, now_ms};
use serde_json::{Value, json};

use crate::{FacetError, emit};

const METHOD: &str = "NCL";
const APPLY_SELECTOR: &str = "ncl:apply";

/// Persisted fields of one successful frozen apply.
pub(crate) struct FrozenApply<'a> {
    pub(crate) path: &'a Path,
    pub(crate) module_hash: &'a str,
    pub(crate) export_hash: &'a str,
    pub(crate) contract_set: &'a str,
    pub(crate) snapshot: &'a Value,
    pub(crate) artifact: &'a Value,
    pub(crate) var_names: &'a [String],
}

struct LedgerContent {
    source_blob: Vec<u8>,
    freeze_blob: Vec<u8>,
    tags: String,
    var_names: String,
    request_path: String,
    actor: String,
    session: Option<String>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum RecordingMode {
    Enabled,
    Disabled,
}

/// Best-effort Lattice row for a successful frozen apply. Never fails the apply.
pub(crate) fn record_frozen_apply(apply: &FrozenApply<'_>) {
    let mode = recording_mode_from(std::env::var_os("FACET_NO_RECORD").as_deref());
    record_frozen_apply_mode(mode, apply);
}

fn recording_mode_from(value: Option<&std::ffi::OsStr>) -> RecordingMode {
    if value.is_some_and(|value| !value.is_empty() && value != "0") {
        RecordingMode::Disabled
    } else {
        RecordingMode::Enabled
    }
}

fn record_frozen_apply_mode(mode: RecordingMode, apply: &FrozenApply<'_>) {
    if mode == RecordingMode::Disabled {
        return;
    }
    if let Err(error) = try_record_frozen(apply) {
        emit::stderr_text(&format!("facet: ncl apply ledger: {error:?}\n"));
    }
}

pub(crate) fn workspace_root(path: &Path) -> Result<PathBuf, FacetError> {
    let absolute = std::path::absolute(path).map_err(|error| {
        FacetError::invalid_workspace(format!("cannot resolve {}: {error}", path.display()))
    })?;
    if let Some(root) = WorkspaceStore::discover(&absolute) {
        return Ok(root);
    }
    Ok(absolute.parent().map(Path::to_path_buf).unwrap_or(absolute))
}

pub(crate) fn module_path(workspace_root: &Path, path: &Path) -> String {
    let absolute = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    absolute
        .strip_prefix(workspace_root)
        .unwrap_or(&absolute)
        .display()
        .to_string()
}

fn index_run(store: &WorkspaceStore, run: &RunRow) {
    let machine = match MachineStore::open(store.config()) {
        Ok(machine) => machine,
        Err(_) => return,
    };
    machine
        .touch_workspace(store.workspace_id(), store.root(), None, now_ms())
        .unwrap_or(());
    if let Some(session_id) = run.session_id.as_deref() {
        machine
            .ensure_session(session_id, &run.actor, now_ms())
            .unwrap_or(false);
    }
    machine.index_run(run, store.workspace_id()).unwrap_or(());
}

fn try_record_frozen(apply: &FrozenApply<'_>) -> Result<(), FacetError> {
    let workspace_root = workspace_root(apply.path)?;
    let store = open_store(
        &workspace_root,
        &ConfigOverrides {
            inline_body_max: Some(0),
            history_retention: None,
        },
    )
    .map_err(FacetError::lattice)?;
    let content = ledger_content(apply, &workspace_root)?;
    let new_run = build_new_run(apply, &content);
    let run = store.record_run(&new_run).map_err(FacetError::lattice)?;
    index_run(&store, &run);
    Ok(())
}

fn ledger_content(
    apply: &FrozenApply<'_>,
    workspace_root: &Path,
) -> Result<LedgerContent, FacetError> {
    let source_blob = serde_json::to_vec(apply.snapshot)
        .map_err(|error| FacetError::invalid_arguments(error.to_string()))?;
    let freeze_blob = serde_json::to_vec(apply.artifact)
        .map_err(|error| FacetError::invalid_arguments(error.to_string()))?;
    let tags = json!([
        format!("ncl:module:{}", apply.module_hash),
        format!("ncl:export:{}", apply.export_hash),
        format!("ncl:contracts:{}", apply.contract_set),
    ])
    .to_string();
    Ok(LedgerContent {
        source_blob,
        freeze_blob,
        tags,
        var_names: json!(apply.var_names).to_string(),
        request_path: module_path(workspace_root, apply.path),
        actor: actor_from_env(),
        session: session_from_env(),
    })
}

fn build_new_run<'a>(apply: &FrozenApply<'a>, content: &'a LedgerContent) -> NewRun<'a> {
    NewRun {
        started_at: now_ms(),
        duration_ms: Some(0),
        request_path: APPLY_SELECTOR,
        request_hash: apply.module_hash,
        environment: None,
        method: METHOD,
        url: &content.request_path,
        status: Some(200),
        error: None,
        req_headers: None,
        res_headers: Some(r#"{"content-type":"application/json"}"#),
        req_body: BodyInput::Bytes(&content.source_blob),
        res_body: BodyInput::Bytes(&content.freeze_blob),
        res_content_type: Some("application/json"),
        session_id: content.session.as_deref(),
        actor: &content.actor,
        tags: Some(&content.tags),
        replayed_from: None,
        var_names: Some(&content.var_names),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ensure_eq<A: PartialEq<B> + std::fmt::Debug, B: std::fmt::Debug>(
        actual: &A,
        expected: &B,
        message: &str,
    ) {
        assert!(actual == expected, "{message}: {actual:?} != {expected:?}");
    }
    macro_rules! check_eq {
        ($actual:expr, $expected:expr, $message:expr $(,)?) => {{ ensure_eq(&$actual, &$expected, $message) }};
    }

    #[test]
    fn module_path_is_relative_when_under_the_root() -> Result<(), String> {
        check_eq!(
            module_path(
                Path::new("/workspace"),
                Path::new("/workspace/sub/world.ncl")
            ),
            "sub/world.ncl",
            "relative module path"
        );
        Ok(())
    }

    #[test]
    fn workspace_root_finds_discovered_root_or_parent() -> Result<(), String> {
        let dir = tempfile::tempdir().map_err(|error| error.to_string())?;
        let file = dir.path().join("world.ncl");
        std::fs::write(&file, "{}").map_err(|error| error.to_string())?;
        let root = workspace_root(&file).map_err(|error| error.message)?;
        check_eq!(root.is_dir(), true, "plain file root is parent dir");
        let facet = dir.path().join(".facet");
        std::fs::create_dir_all(&facet).map_err(|error| error.to_string())?;
        std::fs::write(facet.join("lattice.db"), "").map_err(|error| error.to_string())?;
        let discovered = workspace_root(&file).map_err(|error| error.message)?;
        let expected = dir
            .path()
            .canonicalize()
            .map_err(|error| error.to_string())?;
        let actual = discovered
            .canonicalize()
            .map_err(|error| error.to_string())?;
        check_eq!(actual, expected, "discovered workspace root");
        Ok(())
    }

    #[test]
    fn ledger_content_serializes_snapshot_and_tags() -> Result<(), String> {
        let apply = FrozenApply {
            path: Path::new("/workspace/world.ncl"),
            module_hash: "abc",
            export_hash: "def",
            contract_set: "set",
            snapshot: &json!({ "entry": "world.ncl" }),
            artifact: &json!({ "ok": true }),
            var_names: &["var".to_owned()],
        };
        let content =
            ledger_content(&apply, Path::new("/workspace")).map_err(|error| error.message)?;
        check_eq!(content.request_path.as_str(), "world.ncl", "request path");
        check_eq!(content.tags.contains("ncl:module:abc"), true, "module tag");
        check_eq!(content.tags.contains("ncl:export:def"), true, "export tag");
        check_eq!(
            content.tags.contains("ncl:contracts:set"),
            true,
            "contracts tag"
        );
        check_eq!(content.var_names.as_str(), "[\"var\"]", "var names");
        let run = build_new_run(&apply, &content);
        check_eq!(run.request_path, "ncl:apply", "selector");
        check_eq!(run.method, "NCL", "method");
        check_eq!(run.status, Some(200), "status");
        Ok(())
    }
    #[test]
    fn record_mode_skips_when_disabled_and_reports_unwritable_ledger() {
        let apply = FrozenApply {
            path: Path::new("/dev/null/world.ncl"),
            module_hash: "abc",
            export_hash: "def",
            contract_set: "set",
            snapshot: &json!({ "entry": "world.ncl" }),
            artifact: &json!({ "ok": true }),
            var_names: &[],
        };
        record_frozen_apply_mode(RecordingMode::Disabled, &apply);
        record_frozen_apply_mode(RecordingMode::Enabled, &apply);
    }

    #[test]
    fn recording_mode_matches_no_record_environment_flag() {
        assert!(recording_mode_from(None) == RecordingMode::Enabled, "unset");
        assert!(
            recording_mode_from(Some(std::ffi::OsStr::new(""))) == RecordingMode::Enabled,
            "empty enabled"
        );
        assert!(
            recording_mode_from(Some(std::ffi::OsStr::new("0"))) == RecordingMode::Enabled,
            "zero enabled"
        );
        assert!(
            recording_mode_from(Some(std::ffi::OsStr::new("1"))) == RecordingMode::Disabled,
            "one disabled"
        );
    }
}
