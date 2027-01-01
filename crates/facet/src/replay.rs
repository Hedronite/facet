//! `facet replay <runId> [<path>]`: re-resolve the **current** YAML at the
//! recorded environment and send it again, recording lineage.
//!
//! Replay truth is current YAML plus recorded environment. There is no
//! "send stored bytes" mode: stored headers are redacted, auth enters the
//! hash by scheme only, and request bodies are content-addressed blobs that
//! may hold secrets. `--frozen` is refuse-on-change only: when the resolved
//! request hashes differently from the recorded row, exit 1 with no network
//! and no Lattice row.
//!
//! Like `request run`, everything replay prints goes through one
//! [`Redactor`], whose known values include the token replay sends.

use std::{io::Read, path::Path};

use facet_record::Hydration;
use facet_record::{
    RecordRequest, Recording, Redactor, actor_from_env, file_root::Outside, record,
    recording_disabled, request_hash_of, session_from_env,
};
use lattice::{MachineStore, RunRow, WorkspaceStore};
use probe_core::HttpRequest;
use probe_opencollection::LoadedWorkspace;
use serde_json::json;

use crate::{
    CommandOutput, FacetError, args,
    expect::{EXPECT_FAIL_LABEL, Expectation},
    json_ext,
    run::{
        Execution, RenderRow, StrictMode, add_auth_token, apply_miss, case_warnings, confine_files,
        expect_miss, hydrate, lookup_request, parse_vars, policy_for, render, resolve_selected,
        send, var_names, with_secrets,
    },
    text,
    workspace::{ConfigOverrides, WorkspaceInput, load, open_store, overrides_from_parsed},
};

const VALUE_FLAGS: &[&str] = &[
    "--environment",
    "--var",
    "--tag",
    "--expect",
    "--inline-body-max",
    "--history-retention",
];
const SWITCH_FLAGS: &[&str] = &[
    "--frozen",
    "--strict-variables",
    "--no-record",
    "--no-subprocess",
    "--allow-file-outside-root",
];

struct ReplayOptions {
    input: WorkspaceInput,
    base: std::path::PathBuf,
    environment: Option<String>,
    run_id: String,
    frozen: bool,
    strict: StrictMode,
    should_record: bool,
    outside: Outside,
    overrides: ConfigOverrides,
    variables: Vec<(String, String)>,
    expect: Option<Expectation>,
    extra_tags: Vec<String>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum HashState {
    Unchanged,
    Changed,
}

struct FinishReplay<'a> {
    options: &'a ReplayOptions,
    row: &'a RunRow,
    environment: Option<&'a str>,
    request: &'a HttpRequest,
    execution: Execution,
    hydration: &'a Hydration,
    policy: facet_record::RecordPolicy,
    warnings: Vec<String>,
    hash: HashState,
    redactor: &'a Redactor,
}

pub(crate) fn replay(args: &[String], stdin: &mut impl Read) -> Result<CommandOutput, FacetError> {
    let mut redactor = Redactor::default();
    match replay_unredacted(args, stdin, &mut redactor) {
        Ok(output) => Ok(output.redact(&redactor)),
        Err(error) => Err(error.redact(&redactor)),
    }
}

fn parse_replay_options(args: &[String]) -> Result<ReplayOptions, FacetError> {
    let parsed = args::parse(args, VALUE_FLAGS, SWITCH_FLAGS)?;
    if parsed.switch("--no-subprocess") {
        facet_record::child::disable();
    }
    let (run_id, input, base) = replay_target(&parsed)?;
    let strict = if parsed.switch("--strict-variables") {
        StrictMode::Strict
    } else {
        StrictMode::Lenient
    };
    let outside = if parsed.switch("--allow-file-outside-root") {
        Outside::Allow
    } else {
        Outside::Refuse
    };
    Ok(ReplayOptions {
        input,
        base,
        environment: parsed.value("--environment")?.map(str::to_owned),
        run_id,
        frozen: parsed.switch("--frozen"),
        strict,
        should_record: !parsed.switch("--no-record") && !recording_disabled(),
        outside,
        overrides: overrides_from_parsed(&parsed)?,
        variables: parse_vars(&parsed)?,
        expect: parsed
            .value("--expect")?
            .map(Expectation::parse)
            .transpose()?,
        extra_tags: parsed
            .values("--tag")
            .into_iter()
            .map(str::to_owned)
            .collect(),
    })
}

fn replay_target(
    parsed: &args::Parsed,
) -> Result<(String, WorkspaceInput, std::path::PathBuf), FacetError> {
    let (run_id, path) = match parsed.positionals() {
        [run_id] => (run_id.clone(), "."),
        [run_id, path] => (run_id.clone(), path.as_str()),
        _ => {
            return Err(FacetError::invalid_arguments(
                "replay requires <runId> and an optional <path>",
            ));
        }
    };
    let input = WorkspaceInput::from_argument(path);
    let Some(base) = input.base_directory() else {
        return Err(FacetError::invalid_arguments(
            "replay needs a collection on disk (a stdin workspace has no Lattice store)",
        ));
    };
    Ok((run_id, input, base))
}

/// `replay` before redaction. Fills `redactor` once the run knows its secret
/// values.
fn replay_unredacted(
    args: &[String],
    stdin: &mut impl Read,
    redactor: &mut Redactor,
) -> Result<CommandOutput, FacetError> {
    let options = parse_replay_options(args)?;
    let row = load_run_row(&options.base, &options.overrides, &options.run_id)?;
    let loaded = load(&options.input, stdin)?;
    let prepared = prepare_replay(&options, &row, &loaded)?;
    *redactor = Redactor::new(
        prepared
            .hydration
            .redact
            .iter()
            .map(|value| value.to_string()),
    );
    let sendable = confine_files(
        &prepared.request,
        Some(options.base.as_path()),
        &row.request_path,
        options.outside,
    )
    .map_err(|error| attach_replayed_from(error, &row.id))?;
    let execution = send(
        &sendable,
        &prepared.hydration,
        options.input.base_directory(),
        None,
    )?;
    finish_replay(FinishReplay {
        options: &options,
        row: &row,
        environment: prepared.environment.as_deref(),
        request: &prepared.request,
        execution,
        hydration: &prepared.hydration,
        policy: prepared.policy,
        warnings: prepared.warnings,
        hash: prepared.hash,
        redactor,
    })
}

struct ResolvedReplay<'a> {
    hydration: Hydration,
    policy: facet_record::RecordPolicy,
    request: std::borrow::Cow<'a, HttpRequest>,
    warnings: Vec<String>,
}

fn resolve_replay_request<'a>(
    options: &ReplayOptions,
    row: &RunRow,
    loaded: &'a LoadedWorkspace,
    environment: Option<&str>,
) -> Result<ResolvedReplay<'a>, FacetError> {
    let selector = row.request_path.as_str();
    let mut warnings = replay_var_warnings(row, &options.variables);
    let raw =
        lookup_request(loaded, selector).map_err(|error| attach_replayed_from(error, &row.id))?;
    let policy = policy_for(&options.input, selector)?;
    let mut hydration = hydrate(
        Some(&options.base),
        environment,
        raw,
        loaded,
        &options.variables,
    )?;
    warnings.extend(case_warnings(&hydration));
    let mut merged = hydration.merged(&options.variables);
    add_auth_token(loaded, raw, environment, &mut hydration, &mut merged)
        .map_err(|error| attach_replayed_from(error, &row.id))?;
    let request = resolve_selected(loaded, raw, environment, &merged, options.strict)
        .map_err(|error| attach_replayed_from(error, &row.id))?;
    Ok(ResolvedReplay {
        hydration,
        policy,
        request,
        warnings,
    })
}

fn prepare_replay<'a>(
    options: &ReplayOptions,
    row: &RunRow,
    loaded: &'a LoadedWorkspace,
) -> Result<PreparedReplay<'a>, FacetError> {
    let environment = options
        .environment
        .clone()
        .or_else(|| row.environment.clone());
    let ResolvedReplay {
        hydration,
        policy,
        request,
        mut warnings,
    } = resolve_replay_request(options, row, loaded, environment.as_deref())?;
    let current_hash = request_hash_of(&request);
    let hash = if current_hash != row.request_hash {
        if options.frozen {
            return Err(FacetError::replay_changed(
                &row.id,
                &row.request_hash,
                &current_hash,
            ));
        }
        warnings.push(changed_warning(row, &current_hash));
        HashState::Changed
    } else {
        HashState::Unchanged
    };
    Ok(PreparedReplay {
        environment,
        hydration,
        policy,
        request,
        warnings,
        hash,
    })
}

struct PreparedReplay<'a> {
    environment: Option<String>,
    hydration: Hydration,
    policy: facet_record::RecordPolicy,
    request: std::borrow::Cow<'a, HttpRequest>,
    warnings: Vec<String>,
    hash: HashState,
}

fn load_run_row(
    base: &Path,
    overrides: &ConfigOverrides,
    run_id: &str,
) -> Result<RunRow, FacetError> {
    let root = WorkspaceStore::discover(base).ok_or_else(|| FacetError::lattice_not_found(base))?;
    let store = open_store(&root, overrides)?;
    match store.run(run_id).map_err(FacetError::lattice)? {
        Some(row) => Ok(row),
        None => Err(run_not_found_with_breadcrumb(&store, run_id)),
    }
}

fn replay_var_warnings(row: &RunRow, variables: &[(String, String)]) -> Vec<String> {
    let Some(recorded) = row
        .var_names
        .as_deref()
        .and_then(|text| serde_json::from_str::<Vec<String>>(text).ok())
    else {
        return Vec::new();
    };
    let passed = var_names(variables);
    let missing: Vec<&str> = recorded
        .iter()
        .filter(|name| !passed.contains(name))
        .map(String::as_str)
        .collect();
    if missing.is_empty() {
        return Vec::new();
    }
    vec![format!(
        "run {} was recorded with --var {}; pass them again",
        row.id,
        missing.join(", ")
    )]
}

fn attach_replayed_from(mut error: FacetError, run_id: &str) -> FacetError {
    match &mut error.details {
        Some(serde_json::Value::Object(details)) => {
            details.insert("replayedFrom".to_owned(), json!(run_id));
        }
        Some(other) => {
            let mut details = serde_json::Map::new();
            details.insert("replayedFrom".to_owned(), json!(run_id));
            *other = serde_json::Value::Object(details);
        }
        None => {
            error.details = Some(json!({ "replayedFrom": run_id }));
        }
    }
    error
}

fn changed_warning(row: &RunRow, current_hash: &str) -> String {
    format!(
        "request changed since {}: recorded {}…, current {}…",
        row.id,
        text::short_hash(&row.request_hash),
        text::short_hash(current_hash)
    )
}

fn finish_replay(run: FinishReplay<'_>) -> Result<CommandOutput, FacetError> {
    let missing = expect_miss(run.options.expect.as_ref(), &run.execution);
    let tags = replay_tags(run.row, run.options, &missing);
    let recording = record_replay(&ReplayRecord {
        options: run.options,
        row: run.row,
        environment: run.environment,
        request: run.request,
        execution: &run.execution,
        hydration: run.hydration,
        policy: run.policy,
        tags: &tags,
    });
    let mut warnings = run.warnings;
    if let Some(warning) = recording.warning() {
        warnings.push(warning);
    }
    let (lattice_json, lattice_human) = replay_lattice(
        &recording,
        run.hydration,
        run.environment,
        &run.row.id,
        run.hash,
    );
    let rendered = render(RenderRow {
        request: run.request,
        execution: run.execution,
        output: None,
        lattice_json,
        lattice_human,
        warnings,
        redactor: run.redactor,
    })?;
    Ok(apply_miss(rendered, missing))
}

fn replay_lattice(
    recording: &Recording,
    hydration: &Hydration,
    environment: Option<&str>,
    run_id: &str,
    hash: HashState,
) -> (serde_json::Value, String) {
    let (mut lattice_json, lattice_human) =
        with_secrets(recording.json(), recording.human(), hydration, environment);
    json_ext::set(&mut lattice_json, "replayedFrom", json!(run_id));
    let state = if hash == HashState::Changed {
        "request changed"
    } else {
        "request unchanged"
    };
    json_ext::set(
        &mut lattice_json,
        "hashChanged",
        json!(hash == HashState::Changed),
    );
    let lattice_human = format!("{lattice_human} · replayed from {run_id} ({state})");
    (lattice_json, lattice_human)
}

fn replay_tags(row: &RunRow, options: &ReplayOptions, miss: &Option<FacetError>) -> Vec<String> {
    let mut tags = merged_tags(row.tags.as_deref(), &options.extra_tags);
    if miss.is_some() && !tags.iter().any(|label| label == EXPECT_FAIL_LABEL) {
        tags.push(EXPECT_FAIL_LABEL.to_owned());
    }
    tags
}

struct ReplayRecord<'a> {
    options: &'a ReplayOptions,
    row: &'a RunRow,
    environment: Option<&'a str>,
    request: &'a HttpRequest,
    execution: &'a Execution,
    hydration: &'a Hydration,
    policy: facet_record::RecordPolicy,
    tags: &'a [String],
}

fn record_replay(plan: &ReplayRecord<'_>) -> Recording {
    if !plan.options.should_record {
        return Recording::Skipped("disabled");
    }
    let actor = actor_from_env();
    let session = session_from_env();
    record(&RecordRequest {
        root: Some(plan.options.base.as_path()),
        overrides: &plan.options.overrides,
        selector: &plan.row.request_path,
        environment: plan.environment,
        request: plan.request,
        started_at: plan.execution.started_at,
        elapsed_ms: plan.execution.elapsed_ms,
        result: &plan.execution.result,
        output: None,
        tags: plan.tags,
        actor: &actor,
        session: session.as_deref(),
        replayed_from: Some(&plan.row.id),
        var_names: &var_names(&plan.options.variables),
        redact: &plan.hydration.redact,
        policy: plan.policy,
    })
}

/// Recorded user tags first, then `--tag` additions, without duplicates.
fn merged_tags(recorded: Option<&str>, extra: &[String]) -> Vec<String> {
    // The source's own tags carry over; Facet's auto-tags (`git:`,
    // `expect:`) describe that run and are recomputed for this one.
    let mut tags: Vec<String> = recorded
        .and_then(|text| serde_json::from_str::<Vec<String>>(text).ok())
        .unwrap_or_default()
        .into_iter()
        .filter(|tag| !facet_record::is_auto_tag(tag))
        .collect();
    for tag in extra {
        if !tags.contains(tag) {
            tags.push(tag.clone());
        }
    }
    tags
}

/// `run_not_found`, with the workspace the machine index knows the run
/// under when it lives elsewhere (one query; best effort).
fn run_not_found_with_breadcrumb(store: &WorkspaceStore, run_id: &str) -> FacetError {
    let error = FacetError::run_not_found(run_id);
    let elsewhere = MachineStore::open(store.config())
        .ok()
        .and_then(|machine| machine.indexed_run(run_id).ok().flatten());
    match elsewhere {
        Some((workspace_id, path)) if workspace_id != store.workspace_id() => {
            error.with_details(json!({
                "workspaceId": workspace_id,
                "workspacePath": path,
            }))
        }
        _ => error,
    }
}
