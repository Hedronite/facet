//! `facet env set|list|delete`: Facet's machine-store environment values,
//! keyed by workspace. This is **not** Probe's `environment` command (which
//! edits YAML and rejects secrets); the two stores are different and the
//! names do not collide. Values are written here and read by the hydration
//! overlay at resolve time. No command ever prints a value.
//!
//! `set --value-stdin` reads the value from a pipe instead of argv, where
//! other processes can see it. The buffer is zeroed on drop.

use std::io::{IsTerminal, Read};

use facet_record::Zeroizing;
use lattice::{
    EnvEntry, EnvironmentValue, LatticeConfig, LatticeError, MachineStore, SecretConfig,
};
use serde_json::{Value, json};

use crate::{
    CommandOutput, FacetError, args,
    presentation::format_utc,
    workspace::{ConfigOverrides, WorkspaceInput, locate_root, open_store},
};

/// The one `env set --value --secret` warning. It never holds the value.
const ARGV_SECRET_WARNING: &str = "--value with --secret puts the value on argv, where other \
     processes on this machine can read it; pipe it to --value-stdin instead";

pub(crate) fn env(args: &[String], stdin: &mut impl Read) -> Result<CommandOutput, FacetError> {
    let Some((verb, rest)) = args.split_first() else {
        return Err(FacetError::invalid_arguments(
            "env requires a subcommand: set, list, or delete",
        ));
    };
    match verb.as_str() {
        "set" => set(rest, stdin),
        "list" => list(rest),
        "delete" => delete(rest),
        other => Err(FacetError::invalid_arguments(format!(
            "unknown env subcommand: {other} (expected set, list, or delete)"
        ))),
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum InputSource {
    Pipe,
    Terminal,
}

struct SetOptions {
    path: Option<String>,
    environment: String,
    name: String,
    value: Zeroizing<String>,
    secret: bool,
    on_argv: bool,
}

fn set(args: &[String], stdin: &mut impl Read) -> Result<CommandOutput, FacetError> {
    let options = parse_set(args, stdin)?;
    let root = set_root(options.path.as_deref())?;
    let store = open_store(&root, &ConfigOverrides::default())?;
    let machine = open_machine(store.config())?;
    let env_val = if options.secret {
        // Fail before writing when the backend cannot hold a secret.
        SecretConfig::from_env()
            .map_err(|error| FacetError::lattice(LatticeError::Secret(error)))?;
        EnvironmentValue::Secret(&options.value)
    } else {
        EnvironmentValue::Plain(&options.value)
    };
    machine
        .set_environment(EnvEntry::new(
            store.workspace_id(),
            &options.environment,
            &options.name,
            env_val,
        ))
        .map_err(FacetError::lattice)?;
    let row = stored_row(&machine, &store, &options)?;
    let output = set_output(&store, &row);
    Ok(if options.secret && options.on_argv {
        output.warn(ARGV_SECRET_WARNING)
    } else {
        output
    })
}

fn parse_set(args: &[String], stdin: &mut impl Read) -> Result<SetOptions, FacetError> {
    let parsed = args::parse(
        args,
        &["--environment", "--name", "--value"],
        &["--secret", "--value-stdin"],
    )?;
    let path = single_optional_path(parsed.positionals(), "env set")?.map(str::to_owned);
    let environment = required(&parsed, "--environment")?.to_owned();
    let name = required(&parsed, "--name")?.to_owned();
    let on_argv = parsed.value("--value")?;
    let value = set_value(&parsed, on_argv, stdin)?;
    Ok(SetOptions {
        path,
        environment,
        name,
        value,
        secret: parsed.switch("--secret"),
        on_argv: on_argv.is_some(),
    })
}

fn set_value(
    parsed: &args::Parsed,
    on_argv: Option<&str>,
    stdin: &mut impl Read,
) -> Result<Zeroizing<String>, FacetError> {
    match (on_argv, parsed.switch("--value-stdin")) {
        (Some(_), true) => Err(FacetError::invalid_arguments(
            "--value and --value-stdin cannot be used together",
        )),
        (Some(value), false) => Ok(Zeroizing::new(value.to_owned())),
        (None, true) => {
            let source = if std::io::stdin().is_terminal() {
                InputSource::Terminal
            } else {
                InputSource::Pipe
            };
            value_from_stdin(stdin, source)
        }
        (None, false) => Err(FacetError::invalid_arguments(
            "--value or --value-stdin is required",
        )),
    }
}

fn set_root(path: Option<&str>) -> Result<std::path::PathBuf, FacetError> {
    // `set` may be the first Lattice write for a collection: create the
    // workspace store beside it when none exists yet.
    let (start, root) = locate_root(path);
    match root {
        Some(root) => Ok(root),
        None => WorkspaceInput::from_argument(&start.to_string_lossy())
            .base_directory()
            .ok_or_else(|| FacetError::invalid_arguments("env set needs a collection on disk")),
    }
}

fn stored_row(
    machine: &MachineStore,
    store: &lattice::WorkspaceStore,
    options: &SetOptions,
) -> Result<lattice::EnvironmentRow, FacetError> {
    let rows = machine
        .environments(store.workspace_id())
        .map_err(FacetError::lattice)?;
    let found = rows
        .into_iter()
        .find(|row| row.name == options.environment && row.key == options.name);
    Ok(found.unwrap_or_else(|| lattice::EnvironmentRow {
        name: options.environment.clone(),
        key: options.name.clone(),
        secret: options.secret,
        updated_at: lattice::now_ms(),
    }))
}

fn set_output(store: &lattice::WorkspaceStore, row: &lattice::EnvironmentRow) -> CommandOutput {
    CommandOutput::new(
        format!(
            "{}/{} set ({}) for workspace {}\n",
            row.name,
            row.key,
            if row.secret { "secret" } else { "plain" },
            store.workspace_id()
        ),
        json!({
            "workspace": workspace_json(store),
            "entry": entry_json(row),
        }),
    )
}

/// `--value-stdin`: everything on `reader` (stdin) less one trailing `\n`
/// or `\r\n`, in buffers zeroed on drop. Refuses a terminal, since there is
/// no echo-off prompt, an empty value and one that is not UTF-8. No error
/// holds anything that was read.
fn value_from_stdin(
    reader: &mut impl Read,
    source: InputSource,
) -> Result<Zeroizing<String>, FacetError> {
    if matches!(source, InputSource::Terminal) {
        return Err(FacetError::invalid_arguments(
            "--value-stdin reads a pipe, not a terminal: pipe the value in",
        ));
    }
    let mut bytes = Zeroizing::new(Vec::with_capacity(4096));
    reader
        .read_to_end(&mut bytes)
        .map_err(|_| FacetError::invalid_arguments("--value-stdin could not read stdin"))?;
    let keep = if bytes.ends_with(b"\r\n") {
        bytes.len() - 2
    } else if bytes.ends_with(b"\n") {
        bytes.len() - 1
    } else {
        bytes.len()
    };
    bytes.truncate(keep);
    if bytes.is_empty() {
        return Err(FacetError::invalid_arguments(
            "--value-stdin read an empty value",
        ));
    }
    let text = std::str::from_utf8(&bytes).map_err(|_| {
        FacetError::invalid_arguments("--value-stdin read a value that is not UTF-8")
    })?;
    Ok(Zeroizing::new(text.to_owned()))
}

fn list(args: &[String]) -> Result<CommandOutput, FacetError> {
    let parsed = args::parse(args, &["--environment"], &[])?;
    let path = single_optional_path(parsed.positionals(), "env list")?;
    let filter = parsed.value("--environment")?;
    let (_, root) = locate_root(path);
    let Some(root) = root else {
        return Ok(CommandOutput::new(
            "No Lattice store found; nothing set.\n",
            json!({ "workspace": Value::Null, "entries": [] }),
        ));
    };
    let store = open_store(&root, &ConfigOverrides::default())?;
    let machine = open_machine(store.config())?;
    let rows: Vec<_> = machine
        .environments(store.workspace_id())
        .map_err(FacetError::lattice)?
        .into_iter()
        .filter(|row| filter.is_none_or(|name| row.name == name))
        .collect();
    let mut lines = vec!["ENVIRONMENT\tNAME\tSECRET\tUPDATED".to_owned()];
    for row in &rows {
        lines.push(format!(
            "{}\t{}\t{}\t{}",
            row.name,
            row.key,
            if row.secret { "yes" } else { "no" },
            format_utc(row.updated_at)
        ));
    }
    Ok(CommandOutput::new(
        format!("{}\n", lines.join("\n")),
        json!({
            "workspace": workspace_json(&store),
            "entries": rows.iter().map(entry_json).collect::<Vec<_>>(),
        }),
    ))
}

fn delete(args: &[String]) -> Result<CommandOutput, FacetError> {
    let parsed = args::parse(args, &["--environment", "--name"], &[])?;
    let path = single_optional_path(parsed.positionals(), "env delete")?;
    let environment = required(&parsed, "--environment")?;
    let name = required(&parsed, "--name")?;
    let (start, root) = locate_root(path);
    let root = root.ok_or_else(|| FacetError::lattice_not_found(&start))?;
    let store = open_store(&root, &ConfigOverrides::default())?;
    let machine = open_machine(store.config())?;
    let deleted = machine
        .delete_environment(store.workspace_id(), environment, name)
        .map_err(FacetError::lattice)?;
    Ok(CommandOutput::new(
        if deleted {
            format!("{environment}/{name} deleted\n")
        } else {
            format!("{environment}/{name} was not set\n")
        },
        json!({
            "workspace": workspace_json(&store),
            "environment": environment,
            "name": name,
            "deleted": deleted,
        }),
    ))
}

fn open_machine(config: &LatticeConfig) -> Result<MachineStore, FacetError> {
    MachineStore::open(config).map_err(FacetError::lattice)
}

fn required<'a>(parsed: &'a args::Parsed, flag: &str) -> Result<&'a str, FacetError> {
    parsed
        .value(flag)?
        .ok_or_else(|| FacetError::invalid_arguments(format!("{flag} is required")))
}

fn single_optional_path<'a>(
    positionals: &'a [String],
    command: &str,
) -> Result<Option<&'a str>, FacetError> {
    match positionals {
        [] => Ok(None),
        [path] => Ok(Some(path.as_str())),
        _ => Err(FacetError::invalid_arguments(format!(
            "{command} accepts at most one <path>"
        ))),
    }
}

fn workspace_json(store: &lattice::WorkspaceStore) -> Value {
    json!({
        "id": store.workspace_id(),
        "path": store.root().to_string_lossy(),
    })
}

/// Metadata only. There is no field for the value and there never will be.
fn entry_json(row: &lattice::EnvironmentRow) -> Value {
    json!({
        "environment": row.name,
        "name": row.key,
        "secret": row.secret,
        "updatedAt": row.updated_at,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const CANARY: &str = "h12-stdin-canary";

    fn ensure_eq<A: PartialEq<B> + std::fmt::Debug, B: std::fmt::Debug>(
        actual: &A,
        expected: &B,
        message: &str,
    ) {
        assert!(actual == expected, "{message}: {actual:?} != {expected:?}");
    }

    fn read(input: &[u8], source: InputSource) -> Result<String, FacetError> {
        value_from_stdin(&mut &input[..], source).map(|value| value.as_str().to_owned())
    }

    fn refused(input: &[u8], source: InputSource) -> FacetError {
        match read(input, source) {
            Ok(_) => unreachable!("input should be refused"),
            Err(error) => {
                assert_eq!(error.category, "invalid_arguments");
                assert!(!error.message.contains(CANARY), "the value was echoed");
                error
            }
        }
    }

    #[test]
    fn one_trailing_newline_is_stripped() {
        assert_eq!(
            read(format!("{CANARY}\n").as_bytes(), InputSource::Pipe).unwrap(),
            CANARY
        );
        assert_eq!(
            read(format!("{CANARY}\r\n").as_bytes(), InputSource::Pipe).unwrap(),
            CANARY
        );
        assert_eq!(read(CANARY.as_bytes(), InputSource::Pipe).unwrap(), CANARY);
        assert_eq!(
            read(format!("{CANARY}\n\n").as_bytes(), InputSource::Pipe).unwrap(),
            format!("{CANARY}\n")
        );
        assert_eq!(
            read(format!(" {CANARY} \n").as_bytes(), InputSource::Pipe).unwrap(),
            format!(" {CANARY} ")
        );
    }

    #[test]
    fn empty_terminal_and_non_utf8_are_refused_without_echo() {
        refused(b"", InputSource::Pipe);
        refused(b"\n", InputSource::Pipe);
        refused(b"\r\n", InputSource::Pipe);
        refused(format!("{CANARY}\n").as_bytes(), InputSource::Terminal);
        let mut bytes = CANARY.as_bytes().to_vec();
        bytes.push(0xff);
        refused(&bytes, InputSource::Pipe);
    }
    #[test]
    fn env_dispatch_and_parse_errors_are_invalid_arguments() {
        for args in [
            Vec::new(),
            vec!["bogus".to_owned()],
            vec!["set".to_owned(), "a".to_owned(), "b".to_owned()],
            vec!["set".to_owned(), "--value".to_owned(), "x".to_owned()],
            vec![
                "set".to_owned(),
                "--environment".to_owned(),
                "dev".to_owned(),
                "--name".to_owned(),
                "k".to_owned(),
                "--value".to_owned(),
                "x".to_owned(),
                "--value-stdin".to_owned(),
            ],
        ] {
            let mut input = &b""[..];
            match env(&args, &mut input) {
                Ok(_) => unreachable!("args should fail: {args:?}"),
                Err(error) => assert_eq!(error.category, "invalid_arguments", "{args:?}"),
            }
        }
        let mut empty = &b""[..];
        let error = env(
            &["set".to_owned(), "--value".to_owned(), "x".to_owned()],
            &mut empty,
        )
        .err()
        .map(|error| error.category);
        assert_eq!(error, Some("invalid_arguments"), "missing flags");
        assert_eq!(
            single_optional_path(&["a".to_owned(), "b".to_owned()], "env set")
                .err()
                .map(|error| error.category),
            Some("invalid_arguments"),
            "too many paths"
        );
    }

    #[test]
    fn stored_row_falls_back_when_machine_has_no_row() -> Result<(), String> {
        let dir = tempfile::tempdir().map_err(|error| error.to_string())?;
        let root = dir.path().join("workspace");
        std::fs::create_dir_all(&root).map_err(|error| error.to_string())?;
        let machine =
            MachineStore::open_at(&dir.path().join("machine.db"), &LatticeConfig::default())
                .map_err(|error| error.to_string())?;
        let store = lattice::WorkspaceStore::open(&root, LatticeConfig::default())
            .map_err(|error| error.to_string())?;
        let options = SetOptions {
            path: None,
            environment: "dev".to_owned(),
            name: "key".to_owned(),
            value: Zeroizing::new("value".to_owned()),
            secret: true,
            on_argv: false,
        };
        let row = stored_row(&machine, &store, &options).map_err(|error| error.message)?;
        ensure_eq(&row.name, &"dev", "fallback env name");
        ensure_eq(&row.key, &"key", "fallback key");
        ensure_eq(&row.secret, &true, "fallback secret flag");
        let mut empty = &b""[..];
        let parsed = parse_set(
            &[
                "--environment".to_owned(),
                "dev".to_owned(),
                "--name".to_owned(),
                "key".to_owned(),
                "--value".to_owned(),
                "value".to_owned(),
                "--secret".to_owned(),
            ],
            &mut empty,
        )
        .map_err(|error| error.message)?;
        ensure_eq(&parsed.environment, &"dev", "parsed environment");
        ensure_eq(&parsed.name, &"key", "parsed name");
        ensure_eq(&(parsed.secret && parsed.on_argv), &true, "parsed flags");
        Ok(())
    }

    macro_rules! machine_fixture {
        () => {{
            let dir = tempfile::tempdir().map_err(|error| error.to_string())?;
            let root = dir.path().join("workspace");
            std::fs::create_dir_all(&root).map_err(|error| error.to_string())?;
            let machine =
                MachineStore::open_at(&dir.path().join("machine.db"), &LatticeConfig::default())
                    .map_err(|error| error.to_string())?;
            let store = lattice::WorkspaceStore::open(&root, LatticeConfig::default())
                .map_err(|error| error.to_string())?;
            (dir, machine, store)
        }};
    }

    #[test]
    fn stored_row_returns_the_exact_machine_row() -> Result<(), String> {
        let (_dir, machine, store) = machine_fixture!();
        let secrets = SecretConfig::encrypted(b"test-key");
        let workspace = store.workspace_id();
        for (env, key, value) in [("dev", "OTHER", "other"), ("prod", "key", "x")] {
            machine
                .set_environment_with(
                    EnvEntry::new(workspace, env, key, EnvironmentValue::Plain(value)),
                    &secrets,
                )
                .map_err(|error| error.to_string())?;
        }
        machine
            .set_environment_with(
                EnvEntry::new(workspace, "dev", "key", EnvironmentValue::Plain("value")),
                &secrets,
            )
            .map_err(|error| error.to_string())?;
        let rows = machine
            .environments(workspace)
            .map_err(|error| error.to_string())?;
        let expected = rows
            .iter()
            .find(|row| row.name == "dev" && row.key == "key")
            .cloned()
            .ok_or("matching environment row missing")?;
        let options = SetOptions {
            path: None,
            environment: "dev".to_owned(),
            name: "key".to_owned(),
            value: Zeroizing::new(String::new()),
            secret: true,
            on_argv: false,
        };
        let found = stored_row(&machine, &store, &options).map_err(|error| error.message)?;
        ensure_eq(&found, &expected, "stored_row returns the exact row");
        Ok(())
    }

    #[test]
    fn stored_row_ignores_partial_matches() -> Result<(), String> {
        let (_dir, machine, store) = machine_fixture!();
        let secrets = SecretConfig::encrypted(b"test-key");
        let workspace = store.workspace_id();
        for (env, key) in [("dev", "OTHER"), ("prod", "key")] {
            machine
                .set_environment_with(
                    EnvEntry::new(workspace, env, key, EnvironmentValue::Plain("v")),
                    &secrets,
                )
                .map_err(|error| error.to_string())?;
        }
        let options = SetOptions {
            path: None,
            environment: "missing".to_owned(),
            name: "key".to_owned(),
            value: Zeroizing::new(String::new()),
            secret: false,
            on_argv: false,
        };
        let missing = stored_row(&machine, &store, &options).map_err(|error| error.message)?;
        ensure_eq(&missing.name, &"missing", "no partial name match");
        ensure_eq(&missing.key, &"key", "fallback key");
        ensure_eq(&missing.secret, &false, "fallback secret flag");
        Ok(())
    }
}
