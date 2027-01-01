//! Facet command-line adapter.
//!
//! Facet is Probe cut for the terminal with Lattice underneath. Every Probe
//! command is delegated to `probe-cli` verbatim, so the upstream JSON contract
//! (`docs/CLI.md`) holds unchanged. Facet owns four things:
//!
//! - `request run` executes through the same core and HTTP engine as Probe,
//!   then records the run in the workspace Lattice store.
//! - `history`, `blob`, and `gc` read and maintain that store.
//! - `session` starts, ends, lists, and shows agent sessions in the machine store.
//! - `replay` re-sends a recorded run from the current YAML; `diff` compares two runs.
//! - `env` sets and lists machine-store environment values (metadata only on read).
//! - `request run --expect` / `--dry-run`: the assertion (exit 1) and the preview.
//! - `mcp` serves the same functions as Model Context Protocol tools over stdio.
//! - `apply --frozen` executes a frozen bundle without the Nickel VM.
//! - `tui` opens the terminal UI.
//!
//! Contract details for the Facet-only commands live in `docs/FACET.md`.

#![forbid(unsafe_code)]

use std::{
    borrow::Cow,
    io::{self, Read},
};

use facet_record::Redactor;
use serde_json::{Value, json};

mod args;
mod diff;
mod docs_eod;
mod doctor;
mod emit;
mod env;
mod error;
mod expect;
mod frozen_apply;
mod frozen_ledger;
mod history;
mod json_ext;
mod mcp;
mod pin;
mod presentation;
mod replay;
mod run;
mod session;
mod text;
mod theme;
mod tui;
mod workspace;

pub use error::FacetError;
pub use mcp::{TOOLS as MCP_TOOLS, run_mcp};
pub use probe_cli::{
    CONFIGURATION_EXIT_CODE, EXECUTION_EXIT_CODE, IMPORT_EXIT_CODE, INVALID_ARGUMENTS_EXIT_CODE,
    INVALID_WORKSPACE_EXIT_CODE, JSON_SCHEMA_VERSION, PERSISTENCE_EXIT_CODE,
    REQUEST_NOT_FOUND_EXIT_CODE,
};
pub use tui::run_tui;

/// Exit code used when the Lattice store cannot be opened, read, or written.
/// Extends the upstream exit-code table; never renumbers it.
pub const LATTICE_EXIT_CODE: u8 = 9;

/// Exit code for the assertion family: the check the caller asked for is
/// false (`replay --frozen` refused, `diff` found differences). Unix's `1`,
/// as in `test`, `grep`, `diff`, `cmp`; unused upstream (constants start at
/// 2), so it never collides.
pub const ASSERTION_EXIT_CODE: u8 = 1;

/// How a successful command result is rendered to the process streams.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum OutputMode {
    Human,
    Json,
    Quiet,
}

impl OutputMode {
    const fn failure_format(self) -> FailureFormat {
        match self {
            Self::Json => FailureFormat::Json,
            Self::Human | Self::Quiet => FailureFormat::Human,
        }
    }
}

/// How an error envelope is rendered for the caller.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum FailureFormat {
    Human,
    Json,
}

/// Captured CLI output and process status. `stdout` is bytes because
/// `facet blob` writes a raw body.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RunOutput {
    /// Command output written to stdout.
    pub stdout: Vec<u8>,
    /// Diagnostics written to stderr.
    pub stderr: String,
    /// Process exit code.
    pub exit_code: u8,
}

impl RunOutput {
    fn success(stdout: Vec<u8>, stderr: String) -> Self {
        Self {
            stdout,
            stderr,
            exit_code: 0,
        }
    }

    fn failure(error: &FacetError, format: FailureFormat) -> Self {
        match format {
            FailureFormat::Json => Self {
                stdout: pretty_json(&error.envelope()).into_bytes(),
                stderr: String::new(),
                exit_code: error.exit_code,
            },
            FailureFormat::Human => Self {
                stdout: Vec::new(),
                stderr: format!("error[{}]: {}\n", error.category, error.message),
                exit_code: error.exit_code,
            },
        }
    }
}

/// A command's human and JSON renderings plus any stderr diagnostics.
#[derive(Debug)]
pub(crate) struct CommandOutput {
    human: Vec<u8>,
    json: Value,
    warnings: Vec<String>,
    /// `error[category]: message` lines for stderr (suppressed by --quiet).
    errors: Vec<String>,
    exit_code: u8,
}

impl CommandOutput {
    pub(crate) fn new(human: impl Into<Vec<u8>>, json: Value) -> Self {
        Self {
            human: human.into(),
            json,
            warnings: Vec::new(),
            errors: Vec::new(),
            exit_code: 0,
        }
    }

    /// A complete success document that nonetheless failed the caller's
    /// assertion (`--expect`): the document stays, `error` is added to the
    /// JSON, the human view gains an `error[...]` line on stderr, and the
    /// process exits with the error's code.
    pub(crate) fn fail(mut self, error: FacetError) -> Self {
        let mut envelope = json!({
            "category": error.category,
            "exitCode": error.exit_code,
            "message": error.message,
        });
        if let Some(details) = error.details {
            json_ext::set(&mut envelope, "details", details);
        }
        self.errors.push(format!(
            "error[{}]: {}
",
            error.category, error.message
        ));
        json_ext::set(&mut self.json, "error", envelope);
        self.exit_code = error.exit_code;
        self
    }

    pub(crate) fn warn(mut self, warning: impl Into<String>) -> Self {
        self.warnings.push(warning.into());
        self
    }

    /// The JSON document, warnings, and exit code, for adapters that do not
    /// print (the MCP server).
    pub(crate) fn into_parts(self) -> (Value, Vec<String>, u8) {
        (self.json, self.warnings, self.exit_code)
    }

    /// The known-values pass over everything this output prints: every
    /// JSON string, the human view, warnings and `error[...]` lines.
    pub(crate) fn redact(mut self, redactor: &Redactor) -> Self {
        redact_strings(&mut self.json, &|text| owned(redactor.text(text)));
        if let Cow::Owned(human) = redactor.bytes(&self.human) {
            self.human = human;
        }
        for line in self.warnings.iter_mut().chain(self.errors.iter_mut()) {
            *line = error::redact_message(redactor, line);
        }
        self
    }

    /// A successful document that still signals an assertion outcome
    /// (`diff` differs). Output is rendered as usual; only the code changes.
    pub(crate) fn with_exit_code(mut self, exit_code: u8) -> Self {
        self.exit_code = exit_code;
        self
    }

    fn render(self, mode: OutputMode) -> RunOutput {
        let stdout = match mode {
            OutputMode::Quiet => Vec::new(),
            OutputMode::Json => pretty_json(&versioned_json(self.json)).into_bytes(),
            OutputMode::Human => self.human,
        };
        let mut stderr: String = self
            .warnings
            .iter()
            .map(|warning| format!("warning: {warning}\n"))
            .collect();
        // The JSON document carries `error`; the human view says it on stderr.
        if mode == OutputMode::Human {
            stderr.extend(self.errors.iter().map(String::as_str));
        }
        RunOutput {
            stdout,
            stderr,
            exit_code: self.exit_code,
        }
    }
}

const HELP_TEXT: &str = concat!(
    "Facet - Probe, cut for the terminal, with Lattice underneath\n",
    "\n",
    "Usage: facet [OPTIONS] <COMMAND>\n",
    "\n",
    "Facet is the API client, Lattice ledger, and frozen-bundle executor; Nickel lives in Tetra (`tetractl`).\n",
    "\n",
    "Every Probe command works unchanged (see `probe --help`). Facet adds:\n",
    "\n",
    "Commands:\n",
    "  request run <path> <selector>       Execute an HTTP request and record it in Lattice\n",
    "      [--expect <codes>] [--dry-run]  Assert the status (exit 1 on miss) or preview only\n",
    "  history [<path>]                    List recorded runs, newest first (metadata only)\n",
    "  history [<path>] --id <ulid>        Show one recorded run by id\n",
    "  last [<path>] [filters]             Newest matching run; prints its ULID (same filters as history)\n",
    "  pin <runId> --as <name> [<path>]    Name a run in the machine store\n",
    "  pin get <name> [<path>]             Print a pinned run id (dangling reported in JSON)\n",
    "  pin list [<path>] | pin delete <name>\n",
    "  history [<path>] --sql <query>      Run read-only SQL against the workspace store\n",
    "  session start                       Start a session; prints its ULID (use with FACET_SESSION)\n",
    "  session end [<id>|current]          End a session (default: $FACET_SESSION); idempotent\n",
    "  session list                        List sessions, newest first\n",
    "  session show <id>|current           Show one session\n",
    "  replay <runId> [<path>]             Re-send a recorded run from the current YAML\n",
    "  diff <idA> <idB> [<path>]           Compare two recorded runs, hashes first (exit 1 if different)\n",
    "  env set [<path>] --environment <e> --name <k> (--value <v> | --value-stdin) [--secret]\n",
    "                                      Store a value in the Facet machine store (hydrated at resolve)\n",
    "  env list [<path>] [--environment <e>] List stored values (metadata only, never values)\n",
    "  env delete [<path>] --environment <e> --name <k>\n",
    "  doctor [--probe]                   Preflight: machine/workspace stores, secret backend, FACET_* env\n",
    "  blob <hash> [<path>]                Fetch one stored body by SHA-256\n",
    "  gc [<path>] [--yes]                 Expire old runs and sweep orphaned blobs\n",
    "  theme check <path>                  Validate a facet-tui theme file (exit 1 if invalid)\n",
    "  theme list                          List built-in and discovered theme files\n",
    "  tui [<path>]                        Open the terminal UI\n",
    "  apply --frozen <path|->             Execute a schemaVersion 1 frozen bundle (file or stdin).\n",
    "                                      --frozen here means execute this bundle, not tetractl eval --frozen.\n",
    "  mcp                                 Serve the same commands as MCP tools over stdio\n",
    "\n",
    "Options:\n",
    "      --no-record             Execute without writing to Lattice\n",
    "      --expect <codes>        Assert the status: 200,201 or 2xx; miss is exit 1 expect_failed\n",
    "      --dry-run               Resolve and preview the request without sending or recording\n",
    "      --no-subprocess         Start no gh or git child (request run, replay); {{githubToken}} needs --var\n",
    "      --allow-file-outside-root Send a file body from outside the collection root (request run, replay)\n",
    "      --tag <tag>             Tag the recorded run, or filter history by tag (AND); may be repeated\n",
    "      --inline-body-max <n>   Inline bodies at or under this size (e.g. 64KiB)\n",
    "      --history-retention <r> Retention window for gc (unlimited or e.g. 30d)\n",
    "      --limit <n>             Maximum history rows (default 50)\n",
    "      --request <selector>    Only history for one request\n",
    "      --status <code>         Only history with one HTTP status\n",
    "      --actor <name>          Only history or sessions by one actor; session start actor\n",
    "      --since <unix-ms>       Only history started at or after this time\n",
    "      --session <id>|current  Only history recorded in one session\n",
    "      --environment <name>    Only history resolved with one environment\n",
    "      --hash <sha256>         Only history whose request, request body, or response body hash matches\n",
    "      --id <ulid>             One run by id (exclusive with the filters above)\n",
    "      --bodies                Include inline bodies in history JSON; unified body diff for diff\n",
    "      --frozen                Refuse to replay when the request hash changed (exit 1)\n",
    "      --secret                Store the env value through the secrets layer (env set)\n",
    "      --meta <json>           Session metadata object (session start)\n",
    "      --open                  Only sessions still open (session list)\n",
    "      --output <file>         Write a blob to a file instead of stdout\n",
    "      --yes                   Apply gc deletions (default is a dry run)\n",
    "      --appearance <name>     TUI appearance: graphite or porcelain\n",
    "      --json                  Emit versioned deterministic JSON\n",
    "  -q, --quiet                 Suppress successful command output\n",
    "  -h, --help                  Print help\n",
    "  -V, --version               Print version\n",
    "\n",
    "Environment: FACET_ACTOR (run actor, default human), FACET_SESSION (session id),\n",
    "FACET_NO_RECORD=1 (never record), FACET_DATA_DIR / FACET_CONFIG_DIR (machine store paths),\n",
    "FACET_SECRET_KEY (encrypted secrets instead of the OS keyring), FACET_NO_SUBPROCESS=1\n",
    "(no gh or git child), FACET_GH / FACET_GIT (absolute path to that program).\n",
);

/// Returns the stable top-level help text.
#[must_use]
pub const fn help() -> &'static str {
    HELP_TEXT
}

/// Returns the Facet version, sourced from the Cargo workspace version.
#[must_use]
pub const fn version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

/// Runs the CLI adapter for arguments that exclude the executable name.
#[must_use]
pub fn run<I, S>(args: I) -> RunOutput
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    run_with_stdin(args, &mut io::empty())
}

/// Runs the CLI adapter with a reader used when the workspace path is `-`.
#[must_use]
pub fn run_with_stdin<I, S, R>(args: I, stdin: &mut R) -> RunOutput
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
    R: Read,
{
    let mut args: Vec<String> = args
        .into_iter()
        .map(|argument| argument.as_ref().to_owned())
        .collect();

    if !owned_command(&args) {
        let output = probe_cli::run_with_stdin(args, stdin);
        return RunOutput {
            stdout: output.stdout.into_bytes(),
            stderr: output.stderr,
            exit_code: output.exit_code,
        };
    }

    let mode = match strip_global_flags(&mut args) {
        Ok(mode) => mode,
        Err((error, format)) => return RunOutput::failure(&error, format),
    };
    if wants_help(&args) {
        return RunOutput::success(help().as_bytes().to_vec(), String::new());
    }
    if is_version_message(&args) {
        let output = version_output();
        return output.render(mode);
    }

    match command_result(&args, stdin) {
        Ok(output) => output.render(mode),
        Err(error) => RunOutput::failure(&error, mode.failure_format()),
    }
}

/// Whether Facet owns this command instead of delegating to Probe.
fn owned_command(args: &[String]) -> bool {
    match args.first().map(String::as_str) {
        None => true,
        Some(
            "history" | "last" | "pin" | "mcp" | "session" | "replay" | "diff" | "env" | "doctor"
            | "blob" | "gc" | "theme" | "tui" | "apply" | "-V" | "--version" | "-h" | "--help",
        ) => true,
        Some("request") => args.get(1).map(String::as_str) == Some("run"),
        Some(_) => false,
    }
}

fn wants_help(args: &[String]) -> bool {
    args.is_empty()
        || args
            .iter()
            .any(|argument| matches!(argument.as_str(), "-h" | "--help"))
}

fn is_version_message(args: &[String]) -> bool {
    args == ["-V"] || args == ["--version"]
}

fn version_output() -> CommandOutput {
    CommandOutput::new(
        format!("facet {} (probe {})\n", version(), probe_cli::version()),
        json!({
            "name": "facet",
            "version": version(),
            "probeVersion": probe_cli::version(),
        }),
    )
}

fn command_result(args: &[String], stdin: &mut impl Read) -> Result<CommandOutput, FacetError> {
    let command = args.first().map(String::as_str).unwrap_or("");
    let rest = args.get(1..).unwrap_or_default();
    match command {
        "request" => run::run(args.get(2..).unwrap_or_default(), stdin),
        "history" | "last" | "blob" | "gc" => history_command(command, rest),
        "pin" | "session" | "env" => state_command(command, rest, stdin),
        "replay" | "diff" | "doctor" | "theme" | "apply" => tool_command(command, rest, stdin),
        "tui" | "mcp" => Err(interactive_error(command)),
        other => Err(unknown_command(other)),
    }
}

fn history_command(command: &str, args: &[String]) -> Result<CommandOutput, FacetError> {
    match command {
        "history" => history::history(args),
        "last" => history::last(args),
        "blob" => history::blob(args),
        "gc" => history::gc(args),
        _ => Err(unknown_command(command)),
    }
}

fn state_command(
    command: &str,
    args: &[String],
    stdin: &mut impl Read,
) -> Result<CommandOutput, FacetError> {
    match command {
        "pin" => pin::pin(args),
        "session" => session::session(args),
        "env" => env::env(args, stdin),
        _ => Err(unknown_command(command)),
    }
}

fn tool_command(
    command: &str,
    args: &[String],
    stdin: &mut impl Read,
) -> Result<CommandOutput, FacetError> {
    match command {
        "replay" => replay::replay(args, stdin),
        "diff" => diff::diff(args),
        "doctor" => doctor::doctor(args),
        "theme" => theme::theme(args),
        "apply" => apply_cmd(args, stdin),
        _ => Err(unknown_command(command)),
    }
}

fn interactive_error(command: &str) -> FacetError {
    let message = match command {
        "tui" => "tui is interactive and must be started from the facet binary",
        _ => "mcp serves stdio and must be started from the facet binary",
    };
    FacetError::invalid_arguments(message)
}

fn unknown_command(command: &str) -> FacetError {
    FacetError::invalid_arguments(format!("unknown command: {command}"))
}

fn apply_cmd(args: &[String], stdin: &mut impl Read) -> Result<CommandOutput, FacetError> {
    let parsed = args::parse(args, &["--frozen"], &[])?;
    if !parsed.positionals().is_empty() {
        return Err(FacetError::invalid_arguments(
            "apply takes no positional arguments; use --frozen <path|->",
        ));
    }
    let frozen = parsed
        .value("--frozen")?
        .ok_or_else(|| FacetError::invalid_arguments("apply requires --frozen <path|->"))?;
    let (output, rec) = frozen_apply::apply(frozen, stdin)?;
    frozen_ledger::record_frozen_apply(&frozen_ledger::FrozenApply {
        path: &rec.path,
        module_hash: &rec.module_hash,
        export_hash: &rec.export_hash,
        contract_set: &rec.contract_set,
        snapshot: &rec.snapshot,
        artifact: &rec.artifact,
        var_names: &rec.var_names,
    });
    Ok(output)
}

/// Removes `--json` and `--quiet` with upstream's exact rules.
fn strip_global_flags(args: &mut Vec<String>) -> Result<OutputMode, (FacetError, FailureFormat)> {
    let json_count = remove_flags(args, &["--json"]);
    let quiet_count = remove_flags(args, &["-q", "--quiet"]);
    if json_count > 1 {
        return Err((
            FacetError::invalid_arguments("--json may only be specified once"),
            FailureFormat::Json,
        ));
    }
    if quiet_count > 1 {
        return Err((
            FacetError::invalid_arguments("--quiet may only be specified once"),
            failure_format(json_count),
        ));
    }
    if json_count == 1 && quiet_count == 1 {
        return Err((
            FacetError::invalid_arguments("--json and --quiet cannot be used together"),
            FailureFormat::Json,
        ));
    }
    Ok(match (json_count, quiet_count) {
        (1, 0) => OutputMode::Json,
        (0, 1) => OutputMode::Quiet,
        _ => OutputMode::Human,
    })
}

fn failure_format(json_count: usize) -> FailureFormat {
    if json_count == 1 {
        FailureFormat::Json
    } else {
        FailureFormat::Human
    }
}

fn remove_flags(args: &mut Vec<String>, flags: &[&str]) -> usize {
    let count = args
        .iter()
        .filter(|argument| flags.contains(&argument.as_str()))
        .count();
    args.retain(|argument| !flags.contains(&argument.as_str()));
    count
}

/// Replaces each string in `value` (not object keys) for which `redact`
/// returns a new one.
pub(crate) fn redact_strings(value: &mut Value, redact: &dyn Fn(&str) -> Option<String>) {
    match value {
        Value::String(text) => {
            if let Some(redacted) = redact(text) {
                *text = redacted;
            }
        }
        Value::Array(items) => {
            for item in items {
                redact_strings(item, redact);
            }
        }
        Value::Object(map) => {
            for item in map.values_mut() {
                redact_strings(item, redact);
            }
        }
        Value::Null | Value::Bool(_) | Value::Number(_) => {}
    }
}

/// `Some` when a redaction changed `text`.
pub(crate) fn owned(text: Cow<'_, str>) -> Option<String> {
    match text {
        Cow::Owned(text) => Some(text),
        Cow::Borrowed(_) => None,
    }
}

pub(crate) fn versioned_json(mut value: Value) -> Value {
    if let Some(object) = value.as_object_mut() {
        object.insert("schemaVersion".to_owned(), json!(JSON_SCHEMA_VERSION));
    }
    value
}

fn pretty_json(value: &Value) -> String {
    let mut output = serde_json::to_string_pretty(value)
        .unwrap_or_else(|_| serde_json::to_string(value).unwrap_or_default());
    output.push('\n');
    output
}

#[cfg(test)]
mod tests {
    use std::borrow::Cow;

    use facet_record::Redactor;
    use serde_json::json;

    use super::{
        CommandOutput, FailureFormat, INVALID_ARGUMENTS_EXIT_CODE, OutputMode, command_result,
        json_ext, owned, owned_command, redact_strings, run, run_with_stdin, strip_global_flags,
    };

    #[test]
    fn wants_help_covers_empty_flags_and_other_arguments() {
        assert!(super::wants_help(&[]), "empty args show help");
        assert!(super::wants_help(&["-h".to_owned()]), "short help flag");
        assert!(super::wants_help(&["--help".to_owned()]), "long help flag");
        assert!(
            super::wants_help(&["history".to_owned(), "--help".to_owned()]),
            "help flag after a command"
        );
        assert!(
            !super::wants_help(&["history".to_owned()]),
            "commands do not ask for help"
        );
    }

    #[test]
    fn version_names_both_binaries() {
        let output = run(["--version", "--json"]);
        assert_eq!(output.exit_code, 0);
        let value: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(json_ext::field(&value, "name"), "facet");
        assert_eq!(json_ext::field(&value, "schemaVersion"), 1);
        assert!(json_ext::field(&value, "probeVersion").is_string());
    }

    /// `scripts/version-check.sh` parses this exact human line to gate releases
    /// (git tag == Cargo == binary). Reformatting it silently breaks that gate,
    /// so the shape is pinned here rather than only in the JSON payload.
    #[test]
    fn version_human_line_stays_gateable() {
        let output = run(["--version"]);
        assert_eq!(output.exit_code, 0);
        let human = String::from_utf8(output.stdout).unwrap();
        let line = human.lines().next().unwrap();

        let facet_version = super::version();
        let probe_version = probe_cli::version();
        assert_eq!(
            line,
            format!("facet {facet_version} (probe {probe_version})")
        );

        // The gate reads the version as the second whitespace-separated field.
        let mut fields = line.split_whitespace();
        assert_eq!(fields.next(), Some("facet"));
        assert_eq!(fields.next(), Some(facet_version));
    }

    /// The Facet CLI and the vendored Probe cut are independent version axes.
    /// Neither is ever bumped just to make the parenthetical read symmetrical,
    /// so this asserts the line reports each crate's own version, not one twice.
    #[test]
    fn version_axes_are_reported_independently() {
        assert_eq!(super::version(), env!("CARGO_PKG_VERSION"));

        let output = run(["--version", "--json"]);
        let value: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(
            json_ext::field(&value, "version"),
            env!("CARGO_PKG_VERSION")
        );
        assert_eq!(
            json_ext::field(&value, "probeVersion"),
            probe_cli::version()
        );
    }

    #[test]
    fn delegates_unknown_commands_to_probe() {
        let output = run(["collection", "validate", "/nonexistent/path.yml", "--json"]);
        assert_ne!(output.exit_code, 0);
        assert!(String::from_utf8_lossy(&output.stdout).contains("invalid_workspace"));
    }

    #[test]
    fn rejects_json_with_quiet_like_upstream() {
        let output = run(["history", "--json", "--quiet"]);
        assert_eq!(output.exit_code, INVALID_ARGUMENTS_EXIT_CODE);
        assert!(String::from_utf8_lossy(&output.stdout).contains("invalid_arguments"));
    }
    #[test]
    fn strip_global_flags_selects_output_mode() {
        for (args, mode) in [
            (vec!["history"], OutputMode::Human),
            (vec!["history", "--json"], OutputMode::Json),
            (vec!["history", "-q"], OutputMode::Quiet),
        ] {
            let mut owned = args
                .iter()
                .map(|item| (*item).to_owned())
                .collect::<Vec<_>>();
            let actual = strip_global_flags(&mut owned)
                .map_err(|(error, format)| format!("{} {format:?}", error.category));
            assert_eq!(actual, Ok(mode), "{args:?}");
        }
    }

    #[test]
    fn strip_global_flags_rejects_duplicates_and_mixed_modes() {
        let mut duplicate_json = vec!["--json".to_owned(), "--json".to_owned()];
        let format = strip_global_flags(&mut duplicate_json)
            .err()
            .map(|(error, format)| (error.category, format));
        assert_eq!(
            format,
            Some(("invalid_arguments", FailureFormat::Json)),
            "duplicate json"
        );
        let mut duplicate_quiet = vec!["-q".to_owned(), "--quiet".to_owned()];
        let format = strip_global_flags(&mut duplicate_quiet)
            .err()
            .map(|(error, format)| (error.category, format));
        assert_eq!(
            format,
            Some(("invalid_arguments", FailureFormat::Human)),
            "duplicate quiet"
        );
        let mut quiet_json_duplicate =
            vec!["--json".to_owned(), "--quiet".to_owned(), "-q".to_owned()];
        let format = strip_global_flags(&mut quiet_json_duplicate)
            .err()
            .map(|(error, format)| (error.category, format));
        assert_eq!(
            format,
            Some(("invalid_arguments", FailureFormat::Json)),
            "duplicate quiet with json"
        );
        let mut quiet_json = vec!["--quiet".to_owned(), "--json".to_owned()];
        let format = strip_global_flags(&mut quiet_json)
            .err()
            .map(|(error, format)| (error.category, format));
        assert_eq!(
            format,
            Some(("invalid_arguments", FailureFormat::Json)),
            "quiet and json"
        );
    }

    #[test]
    fn redact_strings_and_owned_cover_all_json_shapes() {
        let mut value = json!({
            "text": "secret-token",
            "keep": "safe",
            "array": ["secret-token", 1, true, null],
            "object": { "nested": "secret-token" },
        });
        let redactor = Redactor::new([String::from("secret-token")]);
        redact_strings(&mut value, &|text| owned(redactor.text(text)));
        assert_eq!(
            super::json_ext::field(&value, "text"),
            "<redacted>",
            "string redacted"
        );
        assert_eq!(
            super::json_ext::field(&value, "keep"),
            "safe",
            "safe string kept"
        );
        assert_eq!(owned(Cow::Owned("x".to_owned())), Some("x".to_owned()));
        assert_eq!(owned(Cow::Borrowed("x")), None);
    }

    #[test]
    fn command_output_redacts_human_json_warnings_and_errors() {
        let mut output =
            CommandOutput::new("human secret-token", json!({ "field": "secret-token" }))
                .warn("warn secret-token");
        output.errors.push("error secret-token".to_owned());
        let redactor = Redactor::new([String::from("secret-token")]);
        let redacted = output.redact(&redactor);
        assert!(
            !String::from_utf8_lossy(&redacted.human).contains("secret-token"),
            "human redacted"
        );
        assert!(
            !json_ext::field(&redacted.json, "field")
                .to_string()
                .contains("secret-token"),
            "json redacted"
        );
        assert!(
            redacted
                .warnings
                .iter()
                .all(|line| !line.contains("secret-token")),
            "warnings redacted"
        );
        assert!(
            redacted
                .errors
                .iter()
                .all(|line| !line.contains("secret-token")),
            "errors redacted"
        );
    }

    #[test]
    fn owned_command_and_command_result_dispatch_edges() {
        assert!(owned_command(&[]), "empty is owned");
        assert!(
            !owned_command(&["collection".to_owned(), "validate".to_owned()]),
            "probe command delegated"
        );
        assert!(
            owned_command(&["request".to_owned(), "run".to_owned()]),
            "request run owned"
        );
        assert!(
            !owned_command(&["request".to_owned(), "get".to_owned()]),
            "request get delegated"
        );
        let tui = run_with_stdin(["tui"], &mut std::io::empty());
        assert_eq!(tui.exit_code, INVALID_ARGUMENTS_EXIT_CODE, "tui error");
        assert!(tui.stderr.contains("tui is interactive"), "tui message");
        let mcp = run_with_stdin(["mcp"], &mut std::io::empty());
        assert_eq!(mcp.exit_code, INVALID_ARGUMENTS_EXIT_CODE, "mcp error");
        assert!(mcp.stderr.contains("mcp serves stdio"), "mcp message");
        let unknown = command_result(&["weird".to_owned()], &mut std::io::empty());
        assert!(unknown.is_err(), "unknown command rejected");
        let empty = run(Vec::<String>::new());
        assert_eq!(empty.exit_code, 0, "empty args show help");
        assert!(
            String::from_utf8_lossy(&empty.stdout).contains("Usage: facet"),
            "help rendered"
        );
    }
}
