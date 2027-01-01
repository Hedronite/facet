//! `facet session start|end|list|show`: agent sessions in the machine store.
//!
//! A session is the unit a harness turns on and off around a run of work.
//! `session start` prints a bare ULID in human mode so
//! `export FACET_SESSION=$(facet session start)` works without `jq`;
//! `request run` stamps that id on every recorded run (and mints the session
//! row if the harness invented the id itself, see `facet-record`). Sessions
//! are cross-workspace, so they live in the machine store only; the `runs`
//! count is taken from the workspace store discovered from the current
//! directory and omitted when there is none.

use std::env;

use facet_record::{actor_from_env, session_from_env};
use lattice::{
    CONFIG_FILE, HistoryQuery, LatticeConfig, LatticeError, MachineStore, SessionQuery, SessionRow,
    WorkspaceStore, machine_config_dir, now_ms,
};
use serde_json::{Map, Value, json};

use crate::{
    CommandOutput, FacetError, args, json_ext,
    presentation::format_utc,
    workspace::{ConfigOverrides, locate_root, open_store},
};

const DEFAULT_LIMIT: usize = 50;

/// The `current` alias resolves `FACET_SESSION` wherever an id is accepted.
pub(crate) const CURRENT: &str = "current";

pub(crate) fn session(args: &[String]) -> Result<CommandOutput, FacetError> {
    let Some((verb, rest)) = args.split_first() else {
        return Err(FacetError::invalid_arguments(
            "session requires a subcommand: start, end, list, or show",
        ));
    };
    match verb.as_str() {
        "start" => start(rest),
        "end" => end(rest),
        "list" => list(rest),
        "show" => show(rest),
        other => Err(FacetError::invalid_arguments(format!(
            "unknown session subcommand: {other} (expected start, end, list, or show)"
        ))),
    }
}

/// Resolves `current` to `FACET_SESSION`; any other value is returned as is.
pub(crate) fn resolve_session_id(value: &str) -> Result<String, FacetError> {
    if value == CURRENT {
        session_from_env().ok_or_else(FacetError::session_not_set)
    } else {
        Ok(value.to_owned())
    }
}

fn start(args: &[String]) -> Result<CommandOutput, FacetError> {
    let (actor, meta) = parse_start(args)?;
    let machine = open_machine()?;
    let workspace = workspace_from_cwd();
    start_in(&machine, workspace.as_ref(), &actor, &meta)
}

fn parse_start(args: &[String]) -> Result<(String, String), FacetError> {
    let parsed = args::parse(args, &["--actor", "--meta"], &[])?;
    if !parsed.positionals().is_empty() {
        return Err(FacetError::invalid_arguments(
            "session start takes no positional arguments",
        ));
    }
    let actor = parsed
        .value("--actor")?
        .map_or_else(actor_from_env, str::to_owned);
    let meta = build_meta(parsed.value("--meta")?)?;
    Ok((actor, meta))
}

fn start_in(
    machine: &MachineStore,
    workspace: Option<&WorkspaceStore>,
    actor: &str,
    meta: &str,
) -> Result<CommandOutput, FacetError> {
    let row = machine
        .start_session(actor, Some(meta), now_ms())
        .map_err(FacetError::lattice)?;
    let runs = count_runs(workspace, &row.id)?;
    Ok(CommandOutput::new(
        format!("{}\n", row.id),
        json!({ "session": session_json(&row, runs) }),
    ))
}

fn end(args: &[String]) -> Result<CommandOutput, FacetError> {
    let id = parse_end_id(args)?;
    let machine = open_machine()?;
    let workspace = workspace_from_cwd();
    end_in(&machine, workspace.as_ref(), &id)
}

fn parse_end_id(args: &[String]) -> Result<String, FacetError> {
    let parsed = args::parse(args, &[], &[])?;
    match parsed.positionals() {
        [] => session_from_env().ok_or_else(FacetError::session_not_set),
        [id] => resolve_session_id(id),
        _ => Err(FacetError::invalid_arguments(
            "session end accepts at most one <id>",
        )),
    }
}

fn end_in(
    machine: &MachineStore,
    workspace: Option<&WorkspaceStore>,
    id: &str,
) -> Result<CommandOutput, FacetError> {
    let before = machine
        .session(id)
        .map_err(FacetError::lattice)?
        .ok_or_else(|| FacetError::session_not_found(id))?;
    let already_ended = before.ended_at.is_some();
    let row = if already_ended {
        before
    } else {
        machine
            .end_session(id, now_ms())
            .map_err(FacetError::lattice)?
            .ok_or_else(|| FacetError::session_not_found(id))?
    };
    let ended_at = row.ended_at.map_or_else(|| "-".to_owned(), format_utc);
    let human = if already_ended {
        format!("session {} already ended at {ended_at}\n", row.id)
    } else {
        format!("session {} ended at {ended_at}\n", row.id)
    };
    let runs = count_runs(workspace, &row.id)?;
    Ok(CommandOutput::new(
        human,
        json!({ "session": session_json(&row, runs), "alreadyEnded": already_ended }),
    ))
}

fn show(args: &[String]) -> Result<CommandOutput, FacetError> {
    let id = parse_show_id(args)?;
    let machine = open_machine()?;
    let workspace = workspace_from_cwd();
    show_in(&machine, workspace.as_ref(), &id)
}

fn parse_show_id(args: &[String]) -> Result<String, FacetError> {
    let parsed = args::parse(args, &[], &[])?;
    let [id] = parsed.positionals() else {
        return Err(FacetError::invalid_arguments(
            "session show requires exactly one <id> (or `current`)",
        ));
    };
    resolve_session_id(id)
}

fn show_in(
    machine: &MachineStore,
    workspace: Option<&WorkspaceStore>,
    id: &str,
) -> Result<CommandOutput, FacetError> {
    let row = machine
        .session(id)
        .map_err(FacetError::lattice)?
        .ok_or_else(|| FacetError::session_not_found(id))?;
    let runs = count_runs(workspace, &row.id)?;
    let mut human = format!(
        "ID\t{}\nACTOR\t{}\nSTARTED\t{}\nENDED\t{}\n",
        row.id,
        row.actor,
        format_utc(row.started_at),
        row.ended_at.map_or_else(|| "-".to_owned(), format_utc),
    );
    if let Some(runs) = runs {
        human.push_str(&format!("RUNS\t{runs}\n"));
    }
    if let Some(meta) = &row.meta {
        human.push_str(&format!("META\t{meta}\n"));
    }
    Ok(CommandOutput::new(
        human,
        json!({ "session": session_json(&row, runs) }),
    ))
}

fn list(args: &[String]) -> Result<CommandOutput, FacetError> {
    let query = parse_list_query(args)?;
    let machine = open_machine()?;
    let workspace = workspace_from_cwd();
    list_in(&machine, workspace.as_ref(), &query)
}

fn parse_list_query(args: &[String]) -> Result<SessionQuery, FacetError> {
    let parsed = args::parse(args, &["--limit", "--actor"], &["--open"])?;
    if !parsed.positionals().is_empty() {
        return Err(FacetError::invalid_arguments(
            "session list takes no positional arguments",
        ));
    }
    let query = SessionQuery {
        limit: parsed
            .parsed_value::<usize>("--limit", "a positive number")?
            .unwrap_or(DEFAULT_LIMIT),
        actor: parsed.value("--actor")?.map(str::to_owned),
        open_only: parsed.switch("--open"),
    };
    if query.limit == 0 {
        return Err(FacetError::invalid_arguments("--limit must be at least 1"));
    }
    Ok(query)
}

fn list_in(
    machine: &MachineStore,
    workspace: Option<&WorkspaceStore>,
    query: &SessionQuery,
) -> Result<CommandOutput, FacetError> {
    let rows = machine.sessions(query).map_err(FacetError::lattice)?;
    let mut lines = vec!["ID\tACTOR\tSTARTED\tENDED\tRUNS".to_owned()];
    let mut sessions = Vec::with_capacity(rows.len());
    for row in &rows {
        let runs = count_runs(workspace, &row.id)?;
        lines.push(format!(
            "{}\t{}\t{}\t{}\t{}",
            row.id,
            row.actor,
            format_utc(row.started_at),
            row.ended_at.map_or_else(|| "-".to_owned(), format_utc),
            runs.map_or_else(|| "-".to_owned(), |runs| runs.to_string()),
        ));
        sessions.push(session_json(row, runs));
    }
    Ok(CommandOutput::new(
        format!("{}\n", lines.join("\n")),
        json!({ "sessions": sessions }),
    ))
}

/// Opens the machine store with the machine-level configuration only.
/// Sessions are cross-workspace, so no workspace file applies.
pub(crate) fn open_machine() -> Result<MachineStore, FacetError> {
    let config = load_machine_config(machine_config_dir().as_deref())?;
    MachineStore::open(&config).map_err(FacetError::lattice)
}

fn load_machine_config(dir: Option<&std::path::Path>) -> Result<LatticeConfig, FacetError> {
    let mut config = LatticeConfig::default();
    if let Some(dir) = dir {
        config
            .apply_file(&dir.join(CONFIG_FILE))
            .map_err(|error| FacetError::lattice(LatticeError::Config(error)))?;
    }
    Ok(config)
}

/// The workspace store discovered from the current directory, if any. Used
/// only to count a session's runs; a missing store just omits the count.
fn workspace_from_cwd() -> Option<WorkspaceStore> {
    workspace_at(None)
}

fn workspace_at(path: Option<&str>) -> Option<WorkspaceStore> {
    let (_, root) = locate_root(path);
    open_store(&root?, &ConfigOverrides::default()).ok()
}

fn count_runs(store: Option<&WorkspaceStore>, session_id: &str) -> Result<Option<i64>, FacetError> {
    let Some(store) = store else {
        return Ok(None);
    };
    let query = HistoryQuery {
        limit: usize::MAX,
        session_id: Some(session_id.to_owned()),
        ..HistoryQuery::default()
    };
    let rows = store.history(&query).map_err(FacetError::lattice)?;
    Ok(Some(i64::try_from(rows.len()).unwrap_or(i64::MAX)))
}

/// Session metadata: Herdr ids from the environment when present, the
/// current directory, then the caller's `--meta` object on top (it wins on
/// key collisions). Pointers only; never transcripts or secrets.
fn build_meta(explicit: Option<&str>) -> Result<String, FacetError> {
    let mut meta = Map::new();
    let herdr = herdr_meta();
    if !herdr.is_empty() {
        meta.insert("herdr".to_owned(), Value::Object(herdr));
    }
    if let Ok(cwd) = env::current_dir() {
        meta.insert("cwd".to_owned(), json!(cwd.to_string_lossy()));
    }
    apply_explicit_meta(&mut meta, explicit)?;
    Ok(Value::Object(meta).to_string())
}

fn herdr_meta() -> Map<String, Value> {
    let mut herdr = Map::new();
    for (variable, key) in [
        ("HERDR_WORKSPACE_ID", "workspace"),
        ("HERDR_TAB_ID", "tab"),
        ("HERDR_PANE_ID", "pane"),
    ] {
        if let Ok(value) = env::var(variable)
            && !value.is_empty()
        {
            herdr.insert(key.to_owned(), json!(value));
        }
    }
    herdr
}

fn apply_explicit_meta(
    meta: &mut Map<String, Value>,
    explicit: Option<&str>,
) -> Result<(), FacetError> {
    let Some(text) = explicit else {
        return Ok(());
    };
    let value: Value = serde_json::from_str(text).map_err(|error| {
        FacetError::invalid_arguments(format!("--meta expects a JSON object: {error}"))
    })?;
    let Value::Object(user) = value else {
        return Err(FacetError::invalid_arguments(
            "--meta expects a JSON object",
        ));
    };
    meta.extend(user);
    Ok(())
}

fn session_json(row: &SessionRow, runs: Option<i64>) -> Value {
    let mut value = json!({
        "id": row.id,
        "actor": row.actor,
        "startedAt": row.started_at,
        "endedAt": row.ended_at,
        "meta": row
            .meta
            .as_deref()
            .and_then(|text| serde_json::from_str::<Value>(text).ok())
            .unwrap_or(Value::Null),
    });
    if let Some(runs) = runs {
        json_ext::set(&mut value, "runs", json!(runs));
    }
    value
}

#[cfg(test)]
mod tests {
    use super::*;
    use lattice::NewRun;

    fn ensure_eq<A: PartialEq<B> + std::fmt::Debug, B: std::fmt::Debug>(
        actual: &A,
        expected: &B,
        message: &str,
    ) {
        assert!(actual == expected, "{message}: {actual:?} != {expected:?}");
    }
    macro_rules! check {
        ($condition:expr, $message:expr $(,)?) => {{ ensure_eq(&$condition, &true, $message) }};
    }

    struct Fixture {
        _dir: tempfile::TempDir,
        _root: std::path::PathBuf,
        machine: MachineStore,
        workspace: WorkspaceStore,
    }

    fn fixture() -> Result<Fixture, String> {
        let dir = tempfile::tempdir().map_err(|error| error.to_string())?;
        let root = dir.path().join("workspace");
        std::fs::create_dir_all(&root).map_err(|error| error.to_string())?;
        let config = LatticeConfig::default();
        let machine = MachineStore::open_at(&dir.path().join("machine.db"), &config)
            .map_err(|error| error.to_string())?;
        let workspace = WorkspaceStore::open(&root, config).map_err(|error| error.to_string())?;
        Ok(Fixture {
            _dir: dir,
            _root: root,
            machine,
            workspace,
        })
    }

    fn record_one(workspace: &WorkspaceStore, session_id: Option<&str>) -> Result<(), String> {
        workspace
            .record_run(&NewRun {
                started_at: 1,
                duration_ms: Some(1),
                request_path: "items/0",
                request_hash: "hash",
                environment: None,
                method: "GET",
                url: "https://example.test",
                status: Some(200),
                error: None,
                req_headers: None,
                res_headers: None,
                req_body: lattice::BodyInput::None,
                res_body: lattice::BodyInput::None,
                res_content_type: None,
                session_id,
                actor: "human",
                tags: None,
                replayed_from: None,
                var_names: None,
            })
            .map(|_| ())
            .map_err(|error| error.to_string())
    }

    #[test]
    fn start_show_end_cover_lifecycle() -> Result<(), String> {
        let fx = fixture()?;
        let started = start_in(&fx.machine, Some(&fx.workspace), "human", "{}")
            .map_err(|error| error.message)?;
        let session = json_ext::field(&started.json, "session");
        let id = json_ext::text(session, "id").to_owned();
        record_one(&fx.workspace, Some(&id))?;
        let shown =
            show_in(&fx.machine, Some(&fx.workspace), &id).map_err(|error| error.message)?;
        let human = String::from_utf8(shown.human).unwrap_or_default();
        check!(human.contains("RUNS\t1"), "run count in human view");
        let ended = end_in(&fx.machine, Some(&fx.workspace), &id).map_err(|error| error.message)?;
        check!(
            json_ext::field(&ended.json, "alreadyEnded") == false,
            "first end is not already ended"
        );
        let again = end_in(&fx.machine, Some(&fx.workspace), &id).map_err(|error| error.message)?;
        check!(
            json_ext::field(&again.json, "alreadyEnded") == true,
            "second end is already ended"
        );
        Ok(())
    }

    #[test]
    fn list_in_reports_sessions_and_missing_errors() -> Result<(), String> {
        let fx = fixture()?;
        start_in(&fx.machine, Some(&fx.workspace), "human", "{}").map_err(|error| error.message)?;
        let query = SessionQuery {
            limit: 10,
            actor: None,
            open_only: false,
        };
        let listed =
            list_in(&fx.machine, Some(&fx.workspace), &query).map_err(|error| error.message)?;
        let sessions = json_ext::field(&listed.json, "sessions")
            .as_array()
            .cloned()
            .unwrap_or_default();
        check!(sessions.len() == 1, "one session listed");
        let missing = show_in(&fx.machine, None, "missing")
            .err()
            .map(|error| error.category);
        check!(missing == Some("session_not_found"), "missing session");
        let end_missing = end_in(&fx.machine, None, "missing")
            .err()
            .map(|error| error.category);
        check!(end_missing == Some("session_not_found"), "end missing");
        let open_query = SessionQuery {
            limit: 10,
            actor: None,
            open_only: true,
        };
        let open = list_in(&fx.machine, None, &open_query).map_err(|error| error.message)?;
        let open_sessions = json_ext::field(&open.json, "sessions")
            .as_array()
            .cloned()
            .unwrap_or_default();
        check!(open_sessions.len() == 1, "one open session");
        let first_open = open_sessions.first().ok_or("missing open session")?;
        check!(
            first_open.get("runs").is_none(),
            "runs omitted without workspace"
        );
        Ok(())
    }

    #[test]
    fn start_without_workspace_omits_runs() -> Result<(), String> {
        let fx = fixture()?;
        let started =
            start_in(&fx.machine, None, "agent", "{\"k\":1}").map_err(|error| error.message)?;
        let session = json_ext::field(&started.json, "session");
        check!(session.get("runs").is_none(), "no runs without workspace");
        Ok(())
    }

    #[test]
    fn build_meta_merges_and_rejects_bad_input() -> Result<(), String> {
        let meta = build_meta(Some("{\"extra\":true}")).map_err(|error| error.message)?;
        let parsed: Value = serde_json::from_str(&meta).map_err(|error| error.to_string())?;
        check!(
            json_ext::field(&parsed, "extra") == true,
            "explicit meta kept"
        );
        check!(!json_ext::text(&parsed, "cwd").is_empty(), "cwd recorded");
        check!(build_meta(None).is_ok(), "default meta");
        check!(build_meta(Some("[]")).is_err(), "array rejected");
        check!(build_meta(Some("not json")).is_err(), "bad json rejected");
        Ok(())
    }

    #[test]
    fn session_json_includes_runs_and_meta() -> Result<(), String> {
        let row = SessionRow {
            id: "s".to_owned(),
            actor: "human".to_owned(),
            started_at: 0,
            ended_at: None,
            meta: Some("{\"k\":1}".to_owned()),
        };
        let with_runs = session_json(&row, Some(2));
        check!(json_ext::field(&with_runs, "runs") == 2, "runs included");
        check!(
            json_ext::field(&with_runs, "meta").is_object(),
            "meta parsed"
        );
        let no_runs = session_json(&row, None);
        check!(no_runs.get("runs").is_none(), "runs omitted");
        let malformed = SessionRow {
            meta: Some("not json".to_owned()),
            ..row
        };
        check!(
            json_ext::field(&session_json(&malformed, None), "meta").is_null(),
            "bad meta null"
        );
        Ok(())
    }

    #[test]
    fn resolve_session_id_returns_explicit_value() {
        assert_eq!(
            resolve_session_id("abc").ok().as_deref(),
            Some("abc"),
            "explicit id returned"
        );
    }

    #[test]
    fn dispatch_reports_subcommand_errors() {
        for (args, label) in [
            (vec![], "no subcommand"),
            (vec!["bogus".to_owned()], "unknown subcommand"),
            (
                vec!["start".to_owned(), "extra".to_owned()],
                "start positionals",
            ),
            (
                vec!["list".to_owned(), "--limit".to_owned(), "0".to_owned()],
                "list zero limit",
            ),
            (
                vec!["end".to_owned(), "a".to_owned(), "b".to_owned()],
                "end arity",
            ),
            (vec!["show".to_owned()], "show arity"),
            (
                vec!["start".to_owned(), "--meta".to_owned(), "[]".to_owned()],
                "start bad meta",
            ),
        ] {
            assert_eq!(
                session(&args).err().map(|error| error.category),
                Some("invalid_arguments"),
                "{label}"
            );
        }
    }

    #[test]
    fn machine_config_and_workspace_at_cover_paths() -> Result<(), String> {
        let config = load_machine_config(None).map_err(|error| error.message)?;
        let _ = config;
        let dir = tempfile::tempdir().map_err(|error| error.to_string())?;
        std::fs::write(dir.path().join(CONFIG_FILE), "not = [valid")
            .map_err(|error| error.to_string())?;
        let bad = load_machine_config(Some(dir.path()));
        check!(bad.is_err(), "bad config rejected");
        let fx = fixture()?;
        let path = fx._root.to_str();
        check!(workspace_at(path).is_some(), "workspace discovered");
        check!(
            workspace_at(Some("/nonexistent/path")).is_none(),
            "missing workspace none"
        );
        Ok(())
    }

    #[test]
    fn parse_helpers_cover_valid_arguments() -> Result<(), String> {
        let (actor, meta) = parse_start(&[
            "--actor".to_owned(),
            "bot".to_owned(),
            "--meta".to_owned(),
            "{\"k\":1}".to_owned(),
        ])
        .map_err(|error| error.message)?;
        check!(actor == "bot", "actor parsed");
        check!(meta.contains("\"k\":1"), "meta parsed");
        let id = parse_end_id(&["abc".to_owned()]).map_err(|error| error.message)?;
        check!(id == "abc", "end id parsed");
        let id = parse_show_id(&["abc".to_owned()]).map_err(|error| error.message)?;
        check!(id == "abc", "show id parsed");
        let query = parse_list_query(&[
            "--limit".to_owned(),
            "5".to_owned(),
            "--actor".to_owned(),
            "bot".to_owned(),
            "--open".to_owned(),
        ])
        .map_err(|error| error.message)?;
        check!(query.limit == 5 && query.open_only, "list query parsed");
        check!(query.actor.as_deref() == Some("bot"), "list actor parsed");
        check!(
            parse_list_query(&["extra".to_owned()]).is_err(),
            "list positionals rejected"
        );
        Ok(())
    }
}
