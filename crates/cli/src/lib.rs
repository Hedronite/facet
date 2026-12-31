//! Command-line presentation adapter for Probe.

#![forbid(unsafe_code)]

use std::io::{self, Read};

use serde_json::json;

mod collection;
mod command;
mod environment;
mod error;
mod presentation;
mod request;
mod structure;
mod workspace;

use command::{
    CollectionCommand, Command, EnvironmentCommand, RequestCommand, StructureCommand,
    parse as parse_command,
};
use error::CliError;
use request::RunRequest;
use workspace::{WorkspaceInput, load};

/// Exit code used when command-line arguments are invalid.
pub const INVALID_ARGUMENTS_EXIT_CODE: u8 = 2;
/// Exit code used when a workspace cannot be loaded or parsed.
pub const INVALID_WORKSPACE_EXIT_CODE: u8 = 3;
/// Exit code used when a request selector does not exist.
pub const REQUEST_NOT_FOUND_EXIT_CODE: u8 = 4;
/// Exit code reserved for environment and configuration errors.
pub const CONFIGURATION_EXIT_CODE: u8 = 5;
/// Exit code used for request execution and output errors.
pub const EXECUTION_EXIT_CODE: u8 = 6;
/// Exit code used for persistence failures and external-modification conflicts.
pub const PERSISTENCE_EXIT_CODE: u8 = 7;
/// Exit code used when a source requires an explicitly lossy import.
pub const IMPORT_EXIT_CODE: u8 = 8;
/// Version of the documented machine-readable JSON contracts.
pub const JSON_SCHEMA_VERSION: u64 = 1;

/// Captured CLI output and process status.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RunOutput {
    /// Command output written to stdout.
    pub stdout: String,
    /// Diagnostics written to stderr.
    pub stderr: String,
    /// Process exit code.
    pub exit_code: u8,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum OutputMode {
    Human,
    Json,
    Quiet,
}

#[derive(Debug)]
struct FlagFailure {
    error: CliError,
    mode: OutputMode,
}

impl RunOutput {
    fn success(stdout: String) -> Self {
        Self {
            stdout,
            stderr: String::new(),
            exit_code: 0,
        }
    }

    fn failure(error: CliError, mode: OutputMode) -> Self {
        if mode == OutputMode::Json {
            let mut error_json = json!({
                "category": error.category,
                "exitCode": error.exit_code,
                "message": error.message,
            });
            if let Some(details) = error.details
                && let Some(object) = error_json.as_object_mut()
            {
                object.insert("details".to_owned(), details);
            }
            let value = json!({
                "schemaVersion": JSON_SCHEMA_VERSION,
                "error": error_json,
            });
            Self {
                stdout: pretty_json(&value),
                stderr: String::new(),
                exit_code: error.exit_code,
            }
        } else {
            Self {
                stdout: String::new(),
                stderr: format!("error[{}]: {}\n", error.category, error.message),
                exit_code: error.exit_code,
            }
        }
    }
}

#[derive(Debug)]
struct CommandOutput {
    human: String,
    json: serde_json::Value,
}

impl CommandOutput {
    fn render(self, mode: OutputMode) -> String {
        match mode {
            OutputMode::Quiet => String::new(),
            OutputMode::Json => pretty_json(&versioned_json(self.json)),
            OutputMode::Human => self.human,
        }
    }
}

/// Returns the stable top-level help text.
#[must_use]
pub const fn help() -> &'static str {
    HELP_TEXT
}

/// Returns the probe CLI version, sourced from the Cargo workspace version.
#[must_use]
pub const fn version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

const HELP_TEXT: &str = concat!(
    "Probe - a fast, native, local-first API client\n",
    "\n",
    "Usage: probe [OPTIONS] <COMMAND>\n",
    "\n",
    "Commands:\n",
    "  collection create <path>            Create an empty bundled collection\n",
    "  collection import postman <source> <destination>  Import a Postman collection\n",
    "  collection import yaak <source> <destination>     Import a Yaak workspace\n",
    "  collection validate <path>          Validate an OpenCollection workspace\n",
    "  request list <path>                 List HTTP requests\n",
    "  request get <path> <selector>       Inspect an HTTP request\n",
    "  request variables <path> <selector> Discover variables referenced by a request\n",
    "  request run <path> <selector>       Execute an HTTP request\n",
    "  request set <path> <selector>       Set and persist HTTP request fields\n",
    "  request create|rename|delete|move|reorder   Edit request structure\n",
    "  folder list <path>                  List folders\n",
    "  folder create|rename|delete|move|reorder    Edit folder structure\n",
    "  environment create <path>           Create a new environment\n",
    "  environment list <path>             List environments\n",
    "  environment set <path>              Set and persist an environment variable\n",
    "  environment unset <path>            Remove an environment variable override\n",
    "  environment delete <path>           Delete an environment\n",
    "  environment rename <path>           Rename an environment\n",
    "\n",
    "Options:\n",
    "      --environment <name>  Environment used to resolve or mutate variables\n",
    "      --extends <name>       Parent environment for environment create\n",
    "      --output <file>        Write the response body to a file\n",
    "      --var <NAME=VALUE>     Override a variable for this request execution; may be repeated\n",
    "      --strict-variables      Reject request variables without an available value\n",
    "      --name <name>          Set a request, folder, collection, environment, or variable name\n",
    "      --method <method>      Set an HTTP method\n",
    "      --url <url>            Set a request URL\n",
    "      --value <value>        Set an environment variable value\n",
    "      --parent <selector>    Destination folder (omit for collection root)\n",
    "      --index <index>        Zero-based insertion position (omit to append)\n",
    "      --workspace <id>       Select a workspace from a multi-workspace import\n",
    "      --allow-partial        Explicitly allow lossy import conversion\n",
    "      --json                Emit versioned deterministic JSON\n",
    "  -q, --quiet               Suppress successful command output\n",
    "  -h, --help                Print help\n",
    "  -V, --version             Print version\n",
);

const COLLECTION_HELP: &str = concat!(
    "Usage: probe collection <COMMAND>\n",
    "\n",
    "Commands:\n",
    "  create <path> [--name <name>]  Create an empty bundled OpenCollection YAML file\n",
    "  import postman <source.json> <destination> [--allow-partial]\n",
    "  import yaak <source> <destination> [--workspace <id>] [--allow-partial]\n",
    "  validate <path|->              Validate a bundled file, stdin (-), or unbundled directory\n",
    "\n",
    "create writes a new bundled collection and refuses to overwrite an existing path.\n",
    "When --name is omitted, the collection title is the file stem. A missing .yml\n",
    "extension is added. validate accepts a bundled YAML file, stdin (-), or an unbundled directory.\n",
    "Postman import accepts an official Collection v2.0 or v2.1 JSON export. Yaak import\n",
    "accepts an official export JSON file or Directory Sync folder. Imports never\n",
    "overwrite an existing destination. Multi-workspace exports require --workspace.\n",
);

const REQUEST_HELP: &str = concat!(
    "Usage: probe request <COMMAND>\n",
    "\n",
    "Commands:\n",
    "  list <path|->                 List requests and repository selectors\n",
    "  get <path|-> <selector> [--environment <name>] [--strict-variables]  Inspect one request\n",
    "  variables <path|-> <selector> [--environment <name>]  Discover referenced variables\n",
    "  run <path|-> <selector> [--environment <name>] [--strict-variables] [--var <NAME=VALUE>]... [--output <file>]\n",
    "  set <path> <selector> [--name <name>] [--method <method>] [--url <url>]\n",
    "  create <path> --name <name> [--parent <folder>] [--index <index>] [--method <method>] [--url <url>]\n",
    "  rename <path> <selector> --name <name>\n",
    "  delete <path> <selector>\n",
    "  move <path> <selector> [--parent <folder>] [--index <index>]\n",
    "  reorder <path> <selector> --index <index>\n",
    "\n",
    "Options:\n",
    "      --var <NAME=VALUE>  Override a variable for this request execution. May be specified multiple times.\n",
    "      --strict-variables   Reject request variables without an available value.\n",
);

const FOLDER_HELP: &str = concat!(
    "Usage: probe folder <COMMAND>\n",
    "\n",
    "Commands:\n",
    "  list <path|->                 List folders and repository selectors\n",
    "  create <path> --name <name> [--parent <folder>] [--index <index>]\n",
    "  rename <path> <selector> --name <name>\n",
    "  delete <path> <selector>\n",
    "  move <path> <selector> [--parent <folder>] [--index <index>]\n",
    "  reorder <path> <selector> --index <index>\n",
);

const ENVIRONMENT_HELP: &str = concat!(
    "Usage: probe environment <COMMAND>\n",
    "\n",
    "Commands:\n",
    "  list <path|->                 List environments\n",
    "  create <path> --name <name> [--extends <parent>]\n",
    "  set <path> --environment <name> --name <var> --value <value>\n",
    "  unset <path> --environment <name> --name <var>\n",
    "  delete <path> --environment <name>\n",
    "  rename <path> --environment <name> --name <new>\n",
    "\n",
    "Create adds a new environment with an optional parent. Delete removes a leaf environment.\n",
    "Rename changes a leaf environment's name. Set writes a plain variable on the named\n",
    "environment. A parent-only variable is overridden on the selected environment.\n",
    "Unset removes that environment's entry so a parent value can show through. Stdin\n",
    "workspaces cannot be persisted.\n",
);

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
    let mode = match parse_global_flags(&mut args) {
        Ok(mode) => mode,
        Err(failure) => return RunOutput::failure(failure.error, failure.mode),
    };
    if let Some(help_text) = help_request(&args) {
        return RunOutput::success(help_text.to_owned());
    }
    if let Some(rendered) = version_response(&args, mode) {
        return RunOutput::success(rendered);
    }
    match parse_command(args).and_then(|command| execute(command, stdin)) {
        Ok(output) => RunOutput::success(output.render(mode)),
        Err(error) => RunOutput::failure(error, mode),
    }
}

fn parse_global_flags(args: &mut Vec<String>) -> Result<OutputMode, FlagFailure> {
    let json_count = remove_flags(args, &["--json"]);
    let quiet_count = remove_flags(args, &["-q", "--quiet"]);
    validate_flag_counts(json_count, quiet_count)?;
    Ok(output_mode(json_count, quiet_count))
}

fn validate_flag_counts(json_count: usize, quiet_count: usize) -> Result<(), FlagFailure> {
    if json_count > 1 {
        return Err(FlagFailure {
            error: CliError::invalid_arguments("--json may only be specified once"),
            mode: OutputMode::Json,
        });
    }
    if quiet_count > 1 {
        let mode = if json_count == 1 {
            OutputMode::Json
        } else {
            OutputMode::Human
        };
        return Err(FlagFailure {
            error: CliError::invalid_arguments("--quiet may only be specified once"),
            mode,
        });
    }
    if json_count == 1 && quiet_count == 1 {
        return Err(FlagFailure {
            error: CliError::invalid_arguments("--json and --quiet cannot be used together"),
            mode: OutputMode::Json,
        });
    }
    Ok(())
}

fn output_mode(json_count: usize, quiet_count: usize) -> OutputMode {
    if quiet_count == 1 {
        OutputMode::Quiet
    } else if json_count == 1 {
        OutputMode::Json
    } else {
        OutputMode::Human
    }
}

fn help_request(args: &[String]) -> Option<&'static str> {
    if args.is_empty() {
        return Some(help());
    }
    if !args
        .iter()
        .any(|argument| matches!(argument.as_str(), "-h" | "--help"))
    {
        return None;
    }
    Some(help_group(args))
}

fn help_group(args: &[String]) -> &'static str {
    match args.first().map(String::as_str) {
        Some("collection") => COLLECTION_HELP,
        Some("request") => REQUEST_HELP,
        Some("folder") => FOLDER_HELP,
        Some("environment") => ENVIRONMENT_HELP,
        _ => help(),
    }
}

fn version_response(args: &[String], mode: OutputMode) -> Option<String> {
    let flag = args.first().map(String::as_str);
    if args.len() != 1 || !matches!(flag, Some("-V" | "--version")) {
        return None;
    }
    let output = CommandOutput {
        human: format!("probe {}\n", version()),
        json: json!({
            "name": "probe",
            "version": version()
        }),
    };
    Some(output.render(mode))
}

fn remove_flags(args: &mut Vec<String>, flags: &[&str]) -> usize {
    let count = args
        .iter()
        .filter(|argument| flags.contains(&argument.as_str()))
        .count();
    args.retain(|argument| !flags.contains(&argument.as_str()));
    count
}

fn execute(command: Command, stdin: &mut impl Read) -> Result<CommandOutput, CliError> {
    match command {
        Command::Collection(command) => execute_collection(command, stdin),
        Command::Request(command) => execute_request(command, stdin),
        Command::Structure(command) => execute_structure(command, stdin),
        Command::Environment(command) => execute_environment(command, stdin),
    }
}

fn execute_collection(
    command: CollectionCommand,
    stdin: &mut impl Read,
) -> Result<CommandOutput, CliError> {
    match command {
        CollectionCommand::Create { path, name } => collection::create(path, name.as_deref()),
        CollectionCommand::ImportYaak {
            source,
            destination,
            workspace,
            mode,
        } => collection::import_yaak(&source, destination, workspace.as_deref(), mode),
        CollectionCommand::ImportPostman {
            source,
            destination,
            mode,
        } => collection::import_postman(&source, destination, mode),
        CollectionCommand::Validate { input } => collection::validate(&input, stdin),
    }
}

fn execute_request(
    command: RequestCommand,
    stdin: &mut impl Read,
) -> Result<CommandOutput, CliError> {
    if matches!(command, RequestCommand::Run { .. }) {
        return execute_run(command, stdin);
    }
    match command {
        RequestCommand::List { input } => request::list(&input, stdin),
        RequestCommand::Get {
            input,
            selector,
            environment,
            strict_variables,
        } => request::get(
            &input,
            &selector,
            environment.as_deref(),
            strict_variables,
            stdin,
        ),
        RequestCommand::Variables {
            input,
            selector,
            environment,
        } => request::variables(&input, &selector, environment.as_deref(), stdin),
        RequestCommand::Set {
            input,
            selector,
            update,
        } => request::update(&input, &selector, &update, stdin),
        RequestCommand::Run { .. } => Err(CliError::invalid_arguments(
            "internal request dispatch mismatch",
        )),
    }
}

fn execute_run(command: RequestCommand, stdin: &mut impl Read) -> Result<CommandOutput, CliError> {
    match command {
        RequestCommand::Run {
            input,
            selector,
            environment,
            variables,
            output,
            strict_variables,
        } => {
            let params = RunRequest {
                input: &input,
                selector: &selector,
                environment: environment.as_deref(),
                variables: &variables,
                output: output.as_ref(),
                strict_variables,
            };
            request::run(&params, stdin)
        }
        _ => Err(CliError::invalid_arguments(
            "internal request dispatch mismatch",
        )),
    }
}

fn execute_structure(
    command: StructureCommand,
    stdin: &mut impl Read,
) -> Result<CommandOutput, CliError> {
    match command {
        StructureCommand::Edit {
            input,
            operation_name,
            operation,
        } => structure::edit(&input, operation_name, &operation, stdin),
        StructureCommand::ListFolders { input } => structure::list_folders(&input, stdin),
    }
}

fn execute_environment(
    command: EnvironmentCommand,
    stdin: &mut impl Read,
) -> Result<CommandOutput, CliError> {
    match command {
        EnvironmentCommand::List { input } => environment::list(&input, stdin),
        EnvironmentCommand::Create {
            input,
            name,
            extends,
        } => environment::create(&input, &name, extends, stdin),
        EnvironmentCommand::Set {
            input,
            environment,
            name,
            value,
        } => environment::set_variable(&input, &environment, &name, value, stdin),
        EnvironmentCommand::Unset {
            input,
            environment,
            name,
        } => environment::unset_variable(&input, &environment, &name, stdin),
        EnvironmentCommand::Delete { input, environment } => {
            environment::delete(&input, &environment, stdin)
        }
        EnvironmentCommand::Rename {
            input,
            environment,
            name,
        } => environment::rename(&input, &environment, &name, stdin),
    }
}

fn versioned_json(mut value: serde_json::Value) -> serde_json::Value {
    if let Some(object) = value.as_object_mut() {
        object.insert("schemaVersion".to_owned(), json!(JSON_SCHEMA_VERSION));
    }
    value
}

fn pretty_json(value: &serde_json::Value) -> String {
    let mut output = serde_json::to_string_pretty(value).unwrap_or_default();
    output.push('\n');
    output
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::{INVALID_WORKSPACE_EXIT_CODE, RunOutput, run_with_stdin, version};

    fn run(args: &[&str]) -> RunOutput {
        run_with_stdin(args.to_vec(), &mut Cursor::new(Vec::new()))
    }

    #[test]
    fn validate_rejects_yaml_without_opencollection_headers() {
        let mut stdin = Cursor::new(b"{}\n");
        let output = run_with_stdin(["collection", "validate", "-", "--json"], &mut stdin);

        assert_eq!(output.exit_code, INVALID_WORKSPACE_EXIT_CODE);
        assert!(output.stdout.contains("invalid_workspace"));
    }

    #[test]
    fn help_returns_top_level_and_group_text() {
        let cases: &[(&[&str], &str)] = &[
            (&[], "Probe - a fast, native"),
            (&["--help"], "Usage: probe [OPTIONS]"),
            (&["-h"], "Usage: probe [OPTIONS]"),
            (&["collection", "--help"], "Usage: probe collection"),
            (&["request", "--help"], "Usage: probe request"),
            (&["folder", "--help"], "Usage: probe folder"),
            (&["environment", "--help"], "Usage: probe environment"),
            (&["unknown", "--help"], "Usage: probe [OPTIONS]"),
            (
                &["collection", "create", "--help"],
                "Usage: probe collection",
            ),
        ];
        for (args, expected) in cases {
            let output = run(args);
            assert_eq!(output.exit_code, 0, "{args:?}");
            assert!(
                output.stdout.contains(expected),
                "{args:?}: {}",
                output.stdout
            );
            assert!(output.stderr.is_empty(), "{args:?}");
        }
    }

    #[test]
    fn version_modes_render_human_json_and_quiet() {
        for flag in ["--version", "-V"] {
            let human = run(&[flag]);
            assert_eq!(human.exit_code, 0);
            assert_eq!(human.stdout, format!("probe {}\n", version()));
            let json = run(&[flag, "--json"]);
            assert_eq!(json.exit_code, 0);
            let value: serde_json::Value = serde_json::from_str(&json.stdout).unwrap();
            assert_eq!(value.get("schemaVersion"), Some(&serde_json::json!(1)));
            assert_eq!(value.get("name"), Some(&serde_json::json!("probe")));
            assert_eq!(value.get("version"), Some(&serde_json::json!(version())));
            let quiet = run(&[flag, "--quiet"]);
            assert_eq!(quiet.exit_code, 0);
            assert!(quiet.stdout.is_empty());
        }
        let wrapper = super::run(["--version"]);
        assert_eq!(wrapper.exit_code, 0);
    }

    #[test]
    fn global_flag_errors_use_expected_output_mode() {
        let json_duplicate = run(&["--json", "--json", "--help"]);
        assert_eq!(json_duplicate.exit_code, 2);
        assert!(
            json_duplicate
                .stdout
                .contains("--json may only be specified once"),
            "{}",
            json_duplicate.stdout
        );
        assert!(json_duplicate.stderr.is_empty());
        let quiet_duplicate = run(&["--quiet", "-q", "--help"]);
        assert_eq!(quiet_duplicate.exit_code, 2);
        assert!(quiet_duplicate.stdout.is_empty());
        assert!(
            quiet_duplicate
                .stderr
                .contains("--quiet may only be specified once"),
            "{}",
            quiet_duplicate.stderr
        );
        let quiet_duplicate_json = run(&["--json", "--quiet", "-q", "--help"]);
        assert_eq!(quiet_duplicate_json.exit_code, 2);
        assert!(
            quiet_duplicate_json
                .stdout
                .contains("--quiet may only be specified once"),
            "{}",
            quiet_duplicate_json.stdout
        );
        let conflict = run(&["--json", "--quiet", "collection", "validate", "-"]);
        assert_eq!(conflict.exit_code, 2);
        assert!(
            conflict
                .stdout
                .contains("--json and --quiet cannot be used together"),
            "{}",
            conflict.stdout
        );
    }
}
