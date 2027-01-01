//! `facet request run`: execute through the shared core and HTTP engine
//! exactly as `probe request run` does, then record the run in Lattice.
//! `facet replay` reuses [`render`] and the run helpers with its own resolution.

use std::{
    borrow::Cow,
    io::Read,
    path::{Path, PathBuf},
    time::Instant,
};

use facet_record::{
    Hydration, RecordPolicy, RecordRequest, Recording, Redactor, Zeroizing, actor_from_env,
    file_root::{self, Outside},
    overlay_secrets, record, record_policy, recording_disabled, request_preview_json,
    session_from_env,
};
use lattice::now_ms;
use probe_core::{
    HttpRequest, TransportLock, resolve_environment_with_overrides, resolve_request,
    resolve_request_strict,
};
use probe_http::{ExecutionOptions, HttpEngine, HttpError, HttpResponse};
use probe_opencollection::LoadedWorkspace;
use serde_json::{Value, json};

use crate::{
    CommandOutput, FacetError, args,
    expect::{EXPECT_FAIL_LABEL, Expectation},
    json_ext,
    presentation::{response_human, response_json},
    workspace::{ConfigOverrides, WorkspaceInput, load, overrides_from_parsed},
};

const VALUE_FLAGS: &[&str] = &[
    "--environment",
    "--output",
    "--var",
    "--tag",
    "--expect",
    "--inline-body-max",
    "--history-retention",
];
const SWITCH_FLAGS: &[&str] = &[
    "--strict-variables",
    "--no-record",
    "--dry-run",
    "--no-subprocess",
    "--allow-file-outside-root",
];

/// Whether unresolved variables fail the resolution.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum StrictMode {
    Lenient,
    Strict,
}

fn strict_mode(parsed: &args::Parsed) -> StrictMode {
    if parsed.switch("--strict-variables") {
        StrictMode::Strict
    } else {
        StrictMode::Lenient
    }
}

fn outside_mode(parsed: &args::Parsed) -> Outside {
    if parsed.switch("--allow-file-outside-root") {
        Outside::Allow
    } else {
        Outside::Refuse
    }
}

/// One executed request: when it started, how long it took, and the outcome.
pub(crate) struct Execution {
    pub(crate) started_at: i64,
    pub(crate) elapsed_ms: i64,
    pub(crate) result: Result<HttpResponse, HttpError>,
}

/// Owned options parsed from one `request run` command line.
struct RunOptions {
    input: WorkspaceInput,
    selector: String,
    environment: Option<String>,
    output: Option<PathBuf>,
    strict: StrictMode,
    variables: Vec<(String, String)>,
    tags: Vec<String>,
    should_record: bool,
    overrides: ConfigOverrides,
    expect: Option<Expectation>,
    dry_run: bool,
    outside: Outside,
}

/// The rendered outcome row passed to [`render`].
pub(crate) struct RenderRow<'a> {
    pub(crate) request: &'a HttpRequest,
    pub(crate) execution: Execution,
    pub(crate) output: Option<&'a Path>,
    pub(crate) lattice_json: Value,
    pub(crate) lattice_human: String,
    pub(crate) warnings: Vec<String>,
    pub(crate) redactor: &'a Redactor,
}

#[derive(Clone, Copy)]
struct RecordPlan<'a> {
    options: &'a RunOptions,
    request: &'a HttpRequest,
    execution: &'a Execution,
    hydration: &'a Hydration,
    policy: RecordPolicy,
    miss: bool,
}

struct FinishRun<'a> {
    options: &'a RunOptions,
    request: &'a HttpRequest,
    execution: Execution,
    hydration: &'a Hydration,
    policy: RecordPolicy,
    redactor: &'a Redactor,
}

enum TransportAccess {
    Direct,
    Locked,
}

struct TransportPolicy<'a> {
    access: TransportAccess,
    fallback_lock: TransportLock,
    known: &'a [Zeroizing<String>],
}

/// `request run`. Everything it prints, success or error, goes through one
/// [`Redactor`] built from the run's known secret values.
pub(crate) fn run(args: &[String], stdin: &mut impl Read) -> Result<CommandOutput, FacetError> {
    let mut redactor = Redactor::default();
    match run_unredacted(args, stdin, &mut redactor) {
        Ok(output) => Ok(output.redact(&redactor)),
        Err(error) => Err(error.redact(&redactor)),
    }
}

/// `request run` before redaction. Fills `redactor` once the run knows its
/// secret values.
fn run_unredacted(
    args: &[String],
    stdin: &mut impl Read,
    redactor: &mut Redactor,
) -> Result<CommandOutput, FacetError> {
    let options = parse_run_options(args)?;
    let loaded = load(&options.input, stdin)?;
    execute_run(&options, &loaded, redactor)
}

fn execute_run(
    options: &RunOptions,
    loaded: &LoadedWorkspace,
    redactor: &mut Redactor,
) -> Result<CommandOutput, FacetError> {
    let hydrated = hydrate_run(options, loaded)?;
    *redactor = Redactor::new(
        hydrated
            .hydration
            .redact
            .iter()
            .map(|value| value.to_string()),
    );
    let request = resolve_run_request(options, loaded, &hydrated)?;
    let base = options.input.base_directory();
    let sendable = confine_files(
        &request,
        base.as_deref(),
        &options.selector,
        options.outside,
    )?;
    if options.dry_run {
        return Ok(dry_run_result(
            &request,
            &hydrated.hydration,
            options.environment.as_deref(),
        ));
    }
    let execution = send(
        &sendable,
        &hydrated.hydration,
        options.input.base_directory(),
        options.output.as_deref(),
    )?;
    finish_run(FinishRun {
        options,
        request: &request,
        execution,
        hydration: &hydrated.hydration,
        policy: hydrated.policy,
        redactor,
    })
}

fn resolve_run_request<'a>(
    options: &RunOptions,
    loaded: &'a LoadedWorkspace,
    hydrated: &HydratedRun,
) -> Result<Cow<'a, HttpRequest>, FacetError> {
    let raw = lookup_request(loaded, &options.selector)?;
    resolve_selected(
        loaded,
        raw,
        options.environment.as_deref(),
        &hydrated.merged,
        options.strict,
    )
}

struct HydratedRun {
    hydration: Hydration,
    merged: Vec<(String, String)>,
    policy: RecordPolicy,
}

fn hydrate_run(options: &RunOptions, loaded: &LoadedWorkspace) -> Result<HydratedRun, FacetError> {
    let base = options.input.base_directory();
    let raw = lookup_request(loaded, &options.selector)?;
    let policy = policy_for(&options.input, &options.selector)?;
    let mut hydration = hydrate(
        base.as_deref(),
        options.environment.as_deref(),
        raw,
        loaded,
        &options.variables,
    )?;
    let mut merged = hydration.merged(&options.variables);
    add_auth_token(
        loaded,
        raw,
        options.environment.as_deref(),
        &mut hydration,
        &mut merged,
    )?;
    Ok(HydratedRun {
        hydration,
        merged,
        policy,
    })
}

fn parse_run_options(args: &[String]) -> Result<RunOptions, FacetError> {
    let parsed = args::parse(args, VALUE_FLAGS, SWITCH_FLAGS)?;
    if parsed.switch("--no-subprocess") {
        facet_record::child::disable();
    }
    let [path, selector] = parsed.positionals() else {
        return Err(FacetError::invalid_arguments(
            "request run requires <path> and <selector>",
        ));
    };
    let options = RunOptions {
        input: WorkspaceInput::from_argument(path),
        selector: selector.clone(),
        environment: parsed.value("--environment")?.map(str::to_owned),
        output: parsed.value("--output")?.map(PathBuf::from),
        strict: strict_mode(&parsed),
        variables: parse_vars(&parsed)?,
        tags: parsed
            .values("--tag")
            .into_iter()
            .map(str::to_owned)
            .collect(),
        should_record: !parsed.switch("--no-record") && !recording_disabled(),
        overrides: overrides_from_parsed(&parsed)?,
        expect: parsed
            .value("--expect")?
            .map(Expectation::parse)
            .transpose()?,
        dry_run: parsed.switch("--dry-run"),
        outside: outside_mode(&parsed),
    };
    validate_dry_run(&options)?;
    Ok(options)
}

fn validate_dry_run(options: &RunOptions) -> Result<(), FacetError> {
    if options.dry_run && (options.expect.is_some() || options.output.is_some()) {
        return Err(FacetError::invalid_arguments(
            "--dry-run sends nothing; it cannot be combined with --expect or --output",
        ));
    }
    Ok(())
}

fn dry_run_result(
    request: &HttpRequest,
    hydration: &Hydration,
    environment: Option<&str>,
) -> CommandOutput {
    let preview = dry_run_output(request, hydration, environment);
    case_warnings(hydration)
        .into_iter()
        .fold(preview, CommandOutput::warn)
}

fn finish_run(run: FinishRun<'_>) -> Result<CommandOutput, FacetError> {
    let FinishRun {
        options,
        request,
        execution,
        hydration,
        policy,
        redactor,
    } = run;
    let miss = expect_miss(options.expect.as_ref(), &execution);
    let recording = record_run(&RecordPlan {
        options,
        request,
        execution: &execution,
        hydration,
        policy,
        miss: miss.is_some(),
    });
    let (lattice_json, lattice_human) = with_secrets(
        recording.json(),
        recording.human(),
        hydration,
        options.environment.as_deref(),
    );
    let warnings = case_warnings(hydration)
        .into_iter()
        .chain(recording.warning())
        .collect();
    let rendered = render(RenderRow {
        request,
        execution,
        output: options.output.as_deref(),
        lattice_json,
        lattice_human,
        warnings,
        redactor,
    })?;
    Ok(apply_miss(rendered, miss))
}

pub(crate) fn expect_miss(
    expect: Option<&Expectation>,
    execution: &Execution,
) -> Option<FacetError> {
    let status = execution
        .result
        .as_ref()
        .ok()
        .map(|response| response.status);
    expect.and_then(|expect| expect.miss(status))
}

pub(crate) fn apply_miss(rendered: CommandOutput, miss: Option<FacetError>) -> CommandOutput {
    match miss {
        Some(error) => rendered.fail(error),
        None => rendered,
    }
}

fn record_run(plan: &RecordPlan<'_>) -> Recording {
    let RecordPlan {
        options,
        request,
        execution,
        hydration,
        policy,
        miss,
    } = *plan;
    if !options.should_record {
        return Recording::Skipped("disabled");
    }
    let mut tags = options.tags.clone();
    if miss {
        // Auto-tag, no schema: `history --tag expect:fail` answers "what
        // failed this session" without --sql.
        tags.push(EXPECT_FAIL_LABEL.to_owned());
    }
    let root = options.input.base_directory();
    let actor = actor_from_env();
    let session = session_from_env();
    record(&RecordRequest {
        root: root.as_deref(),
        overrides: &options.overrides,
        selector: &options.selector,
        environment: options.environment.as_deref(),
        request,
        started_at: execution.started_at,
        elapsed_ms: execution.elapsed_ms,
        result: &execution.result,
        output: options.output.as_deref(),
        tags: &tags,
        actor: &actor,
        session: session.as_deref(),
        replayed_from: None,
        var_names: &var_names(&options.variables),
        redact: &hydration.redact,
        policy,
    })
}

/// `--dry-run`: the resolved request (hydration included), nothing sent,
/// nothing recorded. `lattice.requestHash` is what a real run would store,
/// so an agent can compare it against a recorded run before firing.
pub(crate) fn dry_run_output(
    request: &HttpRequest,
    hydration: &Hydration,
    environment: Option<&str>,
) -> CommandOutput {
    let preview = request_preview_json(request, &hydration.redact);
    let mut human = dry_run_human(&preview);
    let lattice_seed = json!({
        "recorded": false,
        "reason": "dry_run",
        "requestHash": json_ext::field(&preview, "requestHash").clone(),
    });
    let (lattice_json, lattice_human) = with_secrets(
        lattice_seed,
        "not recorded (dry_run)".to_owned(),
        hydration,
        environment,
    );
    human.push_str(&format!("Lattice: {lattice_human}\n"));
    let mut request_preview = preview;
    json_ext::remove(&mut request_preview, "requestHash");
    let mut document = json!({ "dryRun": true, "request": request_preview });
    json_ext::set(&mut document, "lattice", lattice_json);
    CommandOutput::new(human, document)
}

fn dry_run_human(preview: &Value) -> String {
    let url = preview_url(preview);
    let method = json_ext::opt_text(preview, "method").unwrap_or("<unset>");
    let mut human = format!("{method} {url}\nHeaders:\n");
    preview_headers(&mut human, preview);
    human.push('\n');
    preview_body(&mut human, preview);
    human
}

fn preview_url(preview: &Value) -> String {
    let query: Vec<String> = preview
        .get("query")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter(|item| !json_ext::flag(item, "disabled"))
                .map(|item| {
                    format!(
                        "{}={}",
                        json_ext::text(item, "name"),
                        json_ext::text(item, "value")
                    )
                })
                .collect()
        })
        .unwrap_or_default();
    let url = json_ext::opt_text(preview, "url").unwrap_or("<unset>");
    if query.is_empty() {
        url.to_owned()
    } else {
        format!("{url}?{}", query.join("&"))
    }
}

fn preview_headers(human: &mut String, preview: &Value) {
    match preview.get("headers").and_then(Value::as_array) {
        Some(headers) if !headers.is_empty() => {
            for header in headers {
                human.push_str(&format!(
                    "  {}: {}\n",
                    json_ext::text(header, "name"),
                    json_ext::text(header, "value")
                ));
            }
        }
        _ => human.push_str("  (none)\n"),
    }
}

fn preview_body(human: &mut String, preview: &Value) {
    let body = json_ext::field(preview, "body");
    match (
        body.get("content").and_then(Value::as_str),
        body.get("sizeBytes").and_then(Value::as_u64),
    ) {
        (Some(content), _) => {
            human.push_str(content);
            if !content.ends_with('\n') {
                human.push('\n');
            }
        }
        (None, Some(size)) => human.push_str(&format!("Body omitted ({size} bytes)\n")),
        (None, None) => human.push_str("(no body)\n"),
    }
}

/// Secret hydration (Goal 5): Lattice environment values for the names the
/// request references, placed before the user's `--var` so those win.
/// Only with `--environment`; otherwise an empty overlay.
pub(crate) fn hydrate(
    base: Option<&Path>,
    environment: Option<&str>,
    request: &HttpRequest,
    loaded: &LoadedWorkspace,
    variables: &[(String, String)],
) -> Result<Hydration, FacetError> {
    overlay_secrets(
        base,
        environment,
        request,
        loaded.workspace().environments(),
        variables,
    )
    .map_err(FacetError::hydrate)
}

/// The collection's `facet:` recording policy for `selector`, read from
/// the source before anything is sent. A stdin workspace has none.
pub(crate) fn policy_for(
    input: &WorkspaceInput,
    selector: &str,
) -> Result<RecordPolicy, FacetError> {
    let source = match input {
        WorkspaceInput::Path(path) => Some(path.as_path()),
        WorkspaceInput::Stdin => None,
    };
    record_policy(source, selector).map_err(|error| FacetError::policy(&error))
}

/// The `githubToken` the request's Authorization header references, from
/// `gh`, merged last and added to the values the run redacts. The token
/// goes only to `https://api.github.com`: any other rendered URL fails
/// `github_token_host_refused` before `gh` runs. A request that passes the
/// host check is a secret request and sends locked, before `gh` is asked.
/// With child processes off (`--no-subprocess`, `FACET_NO_SUBPROCESS`) it
/// then fails `subprocess_disabled`, before anything is sent.
pub(crate) fn add_auth_token(
    loaded: &LoadedWorkspace,
    request: &HttpRequest,
    environment: Option<&str>,
    hydration: &mut Hydration,
    merged_variables: &mut Vec<(String, String)>,
) -> Result<(), FacetError> {
    let rendered = render_github_token_url(loaded, request, environment, merged_variables)?;
    facet_record::add_github_token(request, &rendered, merged_variables, hydration)
        .map_err(|error| FacetError::github_token(&error))
}

/// Renders the request URL with a `githubToken` stand-in when the request
/// references it, so a token placed in the authority still refuses.
fn render_github_token_url(
    loaded: &LoadedWorkspace,
    request: &HttpRequest,
    environment: Option<&str>,
    merged_variables: &[(String, String)],
) -> Result<String, FacetError> {
    let references_token = request.headers.iter().any(|header| {
        header.name.eq_ignore_ascii_case("authorization")
            && header.value.contains("{{githubToken}}")
    });
    if !references_token {
        return Ok(request.url.clone().unwrap_or_default());
    }
    let mut stand_in = merged_variables.to_vec();
    stand_in.push(("githubToken".to_owned(), "<githubToken>".to_owned()));
    let rendered = resolve_selected(loaded, request, environment, &stand_in, StrictMode::Lenient)?;
    Ok(rendered.url.clone().unwrap_or_default())
}

/// One warning per referenced name that is only a case away from a
/// declared secret (`{{Token}}` against `token`): that reference is not the
/// secret, so it is neither hydrated nor treated as one. Names only.
pub(crate) fn case_warnings(hydration: &Hydration) -> Vec<String> {
    hydration
        .secret_case_collisions
        .iter()
        .map(|(referenced, secret)| {
            format!(
                "{{{{{referenced}}}}} differs only by case from the declared secret \
                 {secret}; it is not treated as that secret"
            )
        })
        .collect()
}

/// Adds `lattice.secrets` (names only) whenever an environment was selected,
/// and the human note when something was hydrated.
pub(crate) fn with_secrets(
    mut lattice_json: Value,
    mut lattice_human: String,
    hydration: &Hydration,
    environment: Option<&str>,
) -> (Value, String) {
    if environment.is_some() {
        json_ext::set(&mut lattice_json, "secrets", hydration.json());
    }
    if let Some(note) = hydration.human() {
        lattice_human = format!("{lattice_human} · {note}");
    }
    (lattice_json, lattice_human)
}

/// Parses repeated `--var NAME=VALUE` flags in order.
pub(crate) fn parse_vars(parsed: &args::Parsed) -> Result<Vec<(String, String)>, FacetError> {
    parsed
        .values("--var")
        .into_iter()
        .map(|entry| {
            entry
                .split_once('=')
                .filter(|(name, _)| !name.is_empty())
                .map(|(name, value)| (name.to_owned(), value.to_owned()))
                .ok_or_else(|| {
                    FacetError::invalid_arguments(format!(
                        "--var expects NAME=VALUE, got {entry:?}"
                    ))
                })
        })
        .collect()
}

/// The names of the `--var` overrides, in order; values never leave here.
pub(crate) fn var_names(variables: &[(String, String)]) -> Vec<String> {
    variables.iter().map(|(name, _)| name.clone()).collect()
}

/// The request as sent: every file body and multipart file part checked
/// against the collection root by [`file_root::confine`] and rewritten to its
/// canonical path. The caller keeps `request` for its hash, preview and
/// record. `outside` is `Allow` only for `--allow-file-outside-root`, which
/// only `request run` and `replay` take; the TUI and MCP never allow it.
pub(crate) fn confine_files(
    request: &HttpRequest,
    base_directory: Option<&Path>,
    selector: &str,
    outside: Outside,
) -> Result<HttpRequest, FacetError> {
    file_root::confine(request, base_directory, outside)
        .map_err(|error| FacetError::file_body_outside_root(selector, error))
}

/// Sends `request` for `run` and `replay`. A secret request (including one
/// carrying the `gh` token) takes the locked transport: redirects off, proxy
/// environment ignored, and no `gh api` fallback.
pub(crate) fn send(
    request: &HttpRequest,
    hydration: &Hydration,
    base_directory: Option<PathBuf>,
    output: Option<&Path>,
) -> Result<Execution, FacetError> {
    let lock = match hydration.lock {
        TransportLock::Open if hydration.references_secret => TransportLock::SecretReferenced,
        lock => lock,
    };
    let access = if hydration.references_secret {
        TransportAccess::Locked
    } else {
        TransportAccess::Direct
    };
    execute_transport(
        request,
        base_directory,
        output,
        TransportPolicy {
            access,
            fallback_lock: lock,
            known: &hydration.redact,
        },
    )
}

/// Executes one resolved request on a fresh single-thread runtime, with
/// Ctrl-C cancellation and optional streaming to `output`.
fn execute_transport(
    request: &HttpRequest,
    base_directory: Option<PathBuf>,
    output: Option<&Path>,
    policy: TransportPolicy<'_>,
) -> Result<Execution, FacetError> {
    let options = ExecutionOptions {
        base_directory,
        ..ExecutionOptions::default()
    };
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|error| FacetError::runtime(&error))?;
    let started_at = now_ms();
    let clock = Instant::now();
    let mut result = runtime.block_on(dispatch_engine(request, &options, output, policy.access));
    if result.is_err()
        && let Some(Ok(response)) =
            facet_record::api_fallback(request, policy.fallback_lock, policy.known)
    {
        result = Ok(response);
    }
    let elapsed_ms = i64::try_from(clock.elapsed().as_millis()).unwrap_or(i64::MAX);
    Ok(Execution {
        started_at,
        elapsed_ms,
        result,
    })
}

async fn dispatch_engine(
    request: &HttpRequest,
    options: &ExecutionOptions,
    output: Option<&Path>,
    access: TransportAccess,
) -> Result<HttpResponse, HttpError> {
    let engine = facet_record::http_engine_from_env()?;
    match access {
        TransportAccess::Locked => dispatch_locked(&engine, request, options, output).await,
        TransportAccess::Direct => dispatch_direct(&engine, request, options, output).await,
    }
}

async fn dispatch_locked(
    engine: &HttpEngine,
    request: &HttpRequest,
    options: &ExecutionOptions,
    output: Option<&Path>,
) -> Result<HttpResponse, HttpError> {
    match output {
        Some(output) => {
            engine
                .execute_cancellable_to_file_locked(
                    request,
                    options,
                    output,
                    tokio::signal::ctrl_c(),
                )
                .await
        }
        None => {
            engine
                .execute_cancellable_locked(request, options, tokio::signal::ctrl_c())
                .await
        }
    }
}

async fn dispatch_direct(
    engine: &HttpEngine,
    request: &HttpRequest,
    options: &ExecutionOptions,
    output: Option<&Path>,
) -> Result<HttpResponse, HttpError> {
    match output {
        Some(output) => {
            engine
                .execute_cancellable_to_file(request, options, output, tokio::signal::ctrl_c())
                .await
        }
        None => {
            engine
                .execute_cancellable(request, options, tokio::signal::ctrl_c())
                .await
        }
    }
}

/// Renders the upstream response document plus Facet's `lattice` field
/// (`lattice_json` / `lattice_human`), or the upstream error envelope with
/// `error.details.lattice` on a transport failure. URLs and response
/// headers go through `redactor` here; the caller redacts the rest.
pub(crate) fn render(row: RenderRow<'_>) -> Result<CommandOutput, FacetError> {
    let RenderRow {
        request,
        execution,
        output,
        lattice_json,
        lattice_human,
        warnings,
        redactor,
    } = row;
    match execution.result {
        Ok(response) => {
            let human = format!(
                "{}\nLattice: {lattice_human}\n",
                response_human(request, &response, output, redactor),
            );
            let mut json = response_json(request, &response, output, redactor);
            json_ext::set(&mut json, "lattice", lattice_json);
            Ok(warnings
                .into_iter()
                .fold(CommandOutput::new(human, json), CommandOutput::warn))
        }
        Err(error) => {
            Err(FacetError::http(&error).with_details(json!({ "lattice": lattice_json })))
        }
    }
}

/// The unresolved request behind a selector.
pub(crate) fn lookup_request<'a>(
    loaded: &'a LoadedWorkspace,
    selector: &str,
) -> Result<&'a HttpRequest, FacetError> {
    let key = loaded
        .request_key(selector)
        .ok_or_else(|| FacetError::request_not_found(selector))?;
    loaded
        .workspace()
        .request(key)
        .ok_or_else(|| FacetError::request_not_found(selector))
}

/// Mirrors `probe-cli`'s interpolation rules over an already looked-up
/// request. `variables` are applied last, so the caller decides precedence.
pub(crate) fn resolve_selected<'a>(
    loaded: &LoadedWorkspace,
    request: &'a HttpRequest,
    environment: Option<&str>,
    variables: &[(String, String)],
    strict: StrictMode,
) -> Result<Cow<'a, HttpRequest>, FacetError> {
    let workspace = loaded.workspace();
    if environment.is_some() || !variables.is_empty() || strict == StrictMode::Strict {
        let environment =
            resolve_environment_with_overrides(workspace.environments(), environment, variables)
                .map_err(|error| FacetError::configuration(&error))?;
        if strict == StrictMode::Strict {
            resolve_request_strict(request, &environment)
        } else {
            resolve_request(request, &environment)
        }
        .map(Cow::Owned)
        .map_err(|error| FacetError::configuration(&error))
    } else {
        Ok(Cow::Borrowed(request))
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::{os::unix::fs::PermissionsExt, path::Path, process::Command};

    use super::*;

    /// What the stub `gh auth token` prints: a canary, never a credential.
    const GH_TOKEN: &str = "fn2-unit-gh-canary";
    /// Set only in the child process [`gh_token_is_injected_only_for_github_api`]
    /// starts with the stub `gh` at `FACET_GH`.
    const CHILD: &str = "FACET_FN2_STUB_GH_MARKER";

    const COLLECTION: &str = r#"opencollection: 1.0.0
info:
  name: FN-2 unit
bundled: true
items:
  - info: { name: GitHub, type: http, seq: 1 }
    http:
      method: GET
      url: "{{base}}/user"
      headers:
        - name: Authorization
          value: "Bearer {{githubToken}}"
"#;

    const ALLOWED_URLS: &[&str] = &[
        "https://api.github.com",
        "https://api.github.com/",
        "https://api.github.com/user",
        "https://API.GitHub.COM/user",
        "https://api.github.com:443/user",
        "https://api.github.com?x=1",
        "https://api.github.com#x",
    ];

    const REFUSED_URLS: &[(&str, Option<&str>)] = &[
        ("", None),
        ("api.github.com/user", None),
        ("http://api.github.com/user", Some("api.github.com")),
        ("https://api.github.com:8443/user", Some("api.github.com")),
        ("https://api.github.com:4430/user", Some("api.github.com")),
        ("https://api.github.com:/user", Some("api.github.com")),
        ("https://api.github.com./user", Some("api.github.com.")),
        (
            "https://api.github.com.invalid/user",
            Some("api.github.com.invalid"),
        ),
        (
            "https://api.github.community/user",
            Some("api.github.community"),
        ),
        ("https://user@api.github.com/user", Some("api.github.com")),
        (
            "https://user:pass@api.github.com/user",
            Some("api.github.com"),
        ),
        ("https://api.github.com@127.0.0.1/user", Some("127.0.0.1")),
        ("https://api.github.com\\@127.0.0.1/user", Some("127.0.0.1")),
        (
            "https://api.github.com<githubToken>/user",
            Some("api.github.com<githubToken>"),
        ),
        ("https://github.com/user", Some("github.com")),
        ("http://127.0.0.1:9/user", Some("127.0.0.1")),
        ("http://127.0.0.1:9/x?q=1", Some("127.0.0.1")),
        ("https://u:p@evil.test/x", Some("evil.test")),
        ("https://[::1]:8080/x", Some("[::1]")),
        ("https://[::1]/x", Some("[::1]")),
        ("not a url", None),
        ("https:///x", None),
        (" https://api.github.com/user", Some("api.github.com")),
    ];

    macro_rules! ensure_eq {
        ($actual:expr, $expected:expr, $message:expr $(,)?) => {{
            let actual = &$actual;
            let expected = &$expected;
            assert!(
                actual == expected,
                "{}: {:?} != {:?}",
                $message,
                actual,
                expected
            );
        }};
    }
    macro_rules! check {
        ($condition:expr, $message:expr $(,)?) => {{ ensure_eq!($condition, true, $message) }};
    }
    macro_rules! request_with_url {
        ($template:expr, $url:expr) => {{
            let mut request = $template.clone();
            request.url = Some($url.to_string());
            request
        }};
    }
    macro_rules! uses_gh_token {
        ($merged:expr) => {{
            $merged
                .iter()
                .any(|(name, value)| name == "githubToken" && value == GH_TOKEN)
        }};
    }

    macro_rules! assert_refused_urls {
        ($loaded:expr, $template:expr, $marker:expr) => {{
            for (url, expected_host) in REFUSED_URLS {
                let request = request_with_url!($template, url);
                let mut hydration = Hydration::default();
                let mut merged = Vec::new();
                let error = match add_auth_token($loaded, &request, None, &mut hydration, &mut merged)
                {
                    Ok(()) => return Err(format!("{url} should refuse the gh token")),
                    Err(error) => error,
                };
                check!(
                    error.category == "github_token_host_refused",
                    format!("{url} category"),
                );
                match expected_host {
                    Some(host) => check!(
                        error.details == Some(json!({ "host": host })),
                        format!("{url} host details"),
                    ),
                    None => check!(error.details.is_none(), format!("{url} no details")),
                }
                check!(
                    !$marker.exists(),
                    format!("{url}: gh ran for a refused host")
                );
                check!(
                    !uses_gh_token!(&merged),
                    format!("{url}: token injected")
                );
                check!(
                    hydration.redact.is_empty() && hydration.hydrated.is_empty(),
                    format!("{url}: hydration mutated"),
                );
                check!(
                    !hydration.lock.is_locked() && !hydration.references_secret,
                    format!("{url}: lock raised"),
                );
            }
            Ok::<(), String>(())
        }};
    }

    macro_rules! assert_supplied_token_skips_gh {
        ($loaded:expr, $template:expr, $marker:expr) => {{
            let request = request_with_url!($template, "https://api.github.com/user");
            let mut hydration = Hydration::default();
            let mut merged = vec![("githubToken".to_owned(), "user-value".to_owned())];
            add_auth_token($loaded, &request, None, &mut hydration, &mut merged)
                .map_err(|error| error.message)?;
            check!(!$marker.exists(), "gh ran for a supplied githubToken");
            check!(
                merged == [("githubToken".to_owned(), "user-value".to_owned())],
                "supplied token overwritten",
            );
            check!(
                hydration.redact.is_empty() && hydration.hydrated.is_empty(),
                "supplied token hydrated",
            );
            check!(
                !hydration.lock.is_locked() && !hydration.references_secret,
                "supplied token locked",
            );
            Ok::<(), String>(())
        }};
    }

    macro_rules! assert_allowed_urls {
        ($loaded:expr, $template:expr, $marker:expr) => {{
            for url in ALLOWED_URLS {
                let request = request_with_url!($template, url);
                let mut hydration = Hydration::default();
                let mut merged = Vec::new();
                add_auth_token($loaded, &request, None, &mut hydration, &mut merged).map_err(
                    |error| format!("{url} should take the gh token: {}", error.message),
                )?;
                check!($marker.exists(), format!("{url}: gh did not run"));
                check!(
                    uses_gh_token!(&merged),
                    format!("{url}: token missing from variables"),
                );
                check!(
                    hydration
                        .redact
                        .iter()
                        .any(|value| value.as_str() == GH_TOKEN),
                    format!("{url}: token not redacted"),
                );
                check!(
                    hydration.hydrated == ["githubToken"],
                    format!("{url}: hydrated names"),
                );
                check!(hydration.source == Some("gh"), format!("{url}: source"),);
                check!(
                    hydration.lock == TransportLock::SecretReferenced
                        && hydration.lock.is_locked()
                        && hydration.references_secret,
                    format!("{url}: lock"),
                );
            }
            Ok::<(), String>(())
        }};
    }

    macro_rules! assert_allowed_keeps_existing_lock {
        ($loaded:expr, $template:expr) => {{
            let request = request_with_url!($template, "https://api.github.com/user");
            let mut hydration = Hydration {
                lock: TransportLock::VarUnclassified,
                ..Hydration::default()
            };
            let mut merged = Vec::new();
            add_auth_token($loaded, &request, None, &mut hydration, &mut merged)
                .map_err(|error| error.message)?;
            check!(
                hydration.lock == TransportLock::VarUnclassified,
                "existing lock lowered",
            );
            check!(hydration.references_secret, "secret flag not raised");
            Ok::<(), String>(())
        }};
    }

    macro_rules! assert_empty_token_asks_gh {
        ($loaded:expr, $template:expr) => {{
            let request = request_with_url!($template, "https://api.github.com/user");
            let mut hydration = Hydration::default();
            let mut merged = vec![("githubToken".to_owned(), String::new())];
            add_auth_token($loaded, &request, None, &mut hydration, &mut merged)
                .map_err(|error| error.message)?;
            check!(uses_gh_token!(&merged), "empty override did not ask gh");
            check!(
                hydration.lock == TransportLock::SecretReferenced,
                "empty override lock",
            );
            Ok::<(), String>(())
        }};
    }

    /// Runs [`stub_gh_child`] in a child process with a stub `gh` at
    /// `FACET_GH`: the test never changes its own environment and never
    /// touches the network.
    #[test]
    fn gh_token_is_injected_only_for_github_api() {
        let run_gh_child = || -> Result<(), String> {
            let dir = tempfile::tempdir().map_err(|error| error.to_string())?;
            let marker = dir.path().join("gh-ran");
            let gh = dir.path().join("gh");
            std::fs::write(
                &gh,
                format!(
                    "#!/bin/sh\n: > '{}'\nprintf '%s\\n' '{GH_TOKEN}'\n",
                    marker.display()
                ),
            )
            .map_err(|error| error.to_string())?;
            std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755))
                .map_err(|error| error.to_string())?;
            let current = std::env::current_exe().map_err(|error| error.to_string())?;
            let child = Command::new(current)
                .args(["--exact", "run::tests::stub_gh_child", "--ignored"])
                .args(["--nocapture", "--test-threads=1"])
                .env("FACET_GH", &gh)
                .env_remove("FACET_NO_SUBPROCESS")
                .env(CHILD, &marker)
                .output()
                .map_err(|error| error.to_string())?;
            let stdout = String::from_utf8_lossy(&child.stdout);
            check!(
                child.status.success(),
                format!("stub gh child failed: {stdout}"),
            );
            check!(
                stdout.contains("1 passed"),
                "the stub gh child test should run",
            );
            Ok(())
        };
        if let Err(error) = run_gh_child() {
            assert!(error.is_empty(), "stub gh child failed: {error}");
        }
    }

    #[test]
    #[ignore = "run by gh_token_is_injected_only_for_github_api"]
    fn stub_gh_child() {
        let Some(marker) = std::env::var_os(CHILD) else {
            return;
        };
        let marker = Path::new(&marker);
        let run_stub_checks = || -> Result<(), String> {
            let loaded = load(&WorkspaceInput::Stdin, &mut COLLECTION.as_bytes())
                .map_err(|error| error.message)?;
            let template = lookup_request(&loaded, "items/0")
                .map_err(|error| error.message)?
                .clone();
            assert_refused_urls!(&loaded, &template, marker)?;
            assert_supplied_token_skips_gh!(&loaded, &template, marker)?;
            assert_allowed_urls!(&loaded, &template, marker)?;
            assert_allowed_keeps_existing_lock!(&loaded, &template)?;
            assert_empty_token_asks_gh!(&loaded, &template)
        };
        if let Err(error) = run_stub_checks() {
            assert!(error.is_empty(), "stub gh child failed: {error}");
        }
    }

    #[test]
    fn preview_url_filters_disabled_query_items() {
        let preview = json!({
            "url": "https://api.github.com/user",
            "query": [
                {"name": "enabled", "value": "yes"},
                {"name": "disabled", "value": "no", "disabled": true}
            ]
        });
        assert_eq!(
            preview_url(&preview),
            "https://api.github.com/user?enabled=yes",
            "disabled query items are filtered"
        );
        assert_eq!(preview_url(&json!({})), "<unset>", "missing url");
        let plain = json!({"url": "https://example.test/x"});
        assert_eq!(preview_url(&plain), "https://example.test/x");
    }

    #[test]
    fn dry_run_human_renders_headers_and_body_variants() {
        let preview = json!({
            "method": "POST",
            "url": "https://example.test/item",
            "headers": [
                {"name": "Content-Type", "value": "application/json"},
                {"name": "X-Test", "value": "1"}
            ],
            "body": {"content": "hello", "sizeBytes": 5}
        });
        let human = dry_run_human(&preview);
        assert!(human.contains("POST https://example.test/item"), "{human}");
        assert!(human.contains("Content-Type: application/json"), "{human}");
        assert!(human.contains("X-Test: 1"), "{human}");
        assert!(human.contains("hello\n"), "content gets a trailing newline");
        let empty = dry_run_human(&json!({"method": "GET"}));
        assert!(empty.contains("GET <unset>"), "{empty}");
        assert!(empty.contains("  (none)\n"), "{empty}");
        assert!(empty.contains("(no body)\n"), "{empty}");
        let omitted = json!({
            "method": "DELETE",
            "url": "https://example.test/item",
            "headers": [],
            "body": {"sizeBytes": 42}
        });
        let human = dry_run_human(&omitted);
        assert!(human.contains("Body omitted (42 bytes)\n"), "{human}");
        let newline = json!({
            "method": "POST",
            "url": "https://example.test/item",
            "body": {"content": "line\n"}
        });
        let human = dry_run_human(&newline);
        assert!(human.contains("line\n"), "{human}");
        assert!(!human.contains("line\n\n"), "existing newline is kept");
    }

    #[test]
    fn render_github_token_url_requires_authorization_with_token() -> Result<(), String> {
        let loaded = load(&WorkspaceInput::Stdin, &mut COLLECTION.as_bytes())
            .map_err(|error| error.message)?;
        let mut request = lookup_request(&loaded, "items/0")
            .map_err(|error| error.message)?
            .clone();
        let header = request
            .headers
            .first_mut()
            .ok_or("request lost its header")?;
        header.value = "Bearer fixed".to_owned();
        let variables = vec![("base".to_owned(), "https://api.github.com".to_owned())];
        let rendered = render_github_token_url(&loaded, &request, None, &variables)
            .map_err(|error| error.message)?;
        if rendered != "{{base}}/user" {
            return Err(format!(
                "fixed authorization header should not render the url: {rendered}"
            ));
        }
        let header = request
            .headers
            .first_mut()
            .ok_or("request lost its header")?;
        header.value = "Bearer {{githubToken}}".to_owned();
        let rendered = render_github_token_url(&loaded, &request, None, &variables)
            .map_err(|error| error.message)?;
        if rendered != "https://api.github.com/user" {
            return Err(format!(
                "github token header should render the url: {rendered}"
            ));
        }
        Ok(())
    }

    #[test]
    fn resolve_selected_resolves_variables_and_enforces_strict_mode() -> Result<(), String> {
        let loaded = load(&WorkspaceInput::Stdin, &mut COLLECTION.as_bytes())
            .map_err(|error| error.message)?;
        let raw = lookup_request(&loaded, "items/0")
            .map_err(|error| error.message)?
            .clone();
        let partial = vec![("githubToken".to_owned(), "tok".to_owned())];
        let lenient = resolve_selected(&loaded, &raw, None, &partial, StrictMode::Lenient)
            .map_err(|error| error.message)?;
        let header = lenient
            .headers
            .first()
            .ok_or("resolved request lost its header")?;
        if header.value != "Bearer tok" {
            return Err(format!("variables are not substituted: {}", header.value));
        }
        let strict = resolve_selected(&loaded, &raw, None, &partial, StrictMode::Strict);
        if strict.is_ok() {
            return Err("strict mode accepted unresolved variables".to_owned());
        }
        let bare_strict = resolve_selected(&loaded, &raw, None, &[], StrictMode::Strict);
        if bare_strict.is_ok() {
            return Err("strict mode without overrides accepted unresolved variables".to_owned());
        }
        let full = vec![
            ("base".to_owned(), "https://api.github.com".to_owned()),
            ("githubToken".to_owned(), "tok".to_owned()),
        ];
        let resolved = resolve_selected(&loaded, &raw, None, &full, StrictMode::Strict)
            .map_err(|error| error.message)?;
        if resolved.url.as_deref() != Some("https://api.github.com/user") {
            return Err(format!("resolved url: {:?}", resolved.url));
        }
        let header = resolved
            .headers
            .first()
            .ok_or("strict resolved request lost its header")?;
        if header.value != "Bearer tok" {
            return Err(format!("strict header: {}", header.value));
        }
        Ok(())
    }
}
