use std::path::PathBuf;

use probe_core::RequestUpdate;
use probe_opencollection::StructureOperation;
use probe_postman::ImportMode as PostmanImportMode;
use probe_yaak::ImportMode as YaakImportMode;

use crate::{CliError, WorkspaceInput};

#[derive(Debug)]
pub(crate) enum Command {
    Collection(CollectionCommand),
    Request(RequestCommand),
    Structure(StructureCommand),
    Environment(EnvironmentCommand),
}

#[derive(Debug)]
pub(crate) enum CollectionCommand {
    Create {
        path: PathBuf,
        name: Option<String>,
    },
    ImportYaak {
        source: PathBuf,
        destination: PathBuf,
        workspace: Option<String>,
        mode: YaakImportMode,
    },
    ImportPostman {
        source: PathBuf,
        destination: PathBuf,
        mode: PostmanImportMode,
    },
    Validate {
        input: WorkspaceInput,
    },
}

#[derive(Debug)]
pub(crate) enum RequestCommand {
    List {
        input: WorkspaceInput,
    },
    Get {
        input: WorkspaceInput,
        selector: String,
        environment: Option<String>,
        strict_variables: VariableMode,
    },
    Variables {
        input: WorkspaceInput,
        selector: String,
        environment: Option<String>,
    },
    Run {
        input: WorkspaceInput,
        selector: String,
        environment: Option<String>,
        variables: Vec<(String, String)>,
        output: Option<PathBuf>,
        strict_variables: VariableMode,
    },
    Set {
        input: WorkspaceInput,
        selector: String,
        update: RequestUpdate,
    },
}

#[derive(Debug)]
pub(crate) enum StructureCommand {
    Edit {
        input: WorkspaceInput,
        operation_name: &'static str,
        operation: StructureOperation,
    },
    ListFolders {
        input: WorkspaceInput,
    },
}

#[derive(Debug)]
pub(crate) enum EnvironmentCommand {
    List {
        input: WorkspaceInput,
    },
    Create {
        input: WorkspaceInput,
        name: String,
        extends: Option<String>,
    },
    Set {
        input: WorkspaceInput,
        environment: String,
        name: String,
        value: String,
    },
    Unset {
        input: WorkspaceInput,
        environment: String,
        name: String,
    },
    Delete {
        input: WorkspaceInput,
        environment: String,
    },
    Rename {
        input: WorkspaceInput,
        environment: String,
        name: String,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum VariableMode {
    Lenient,
    Strict,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum CollectionAction {
    Create,
    ImportYaak,
    ImportPostman,
    Validate,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum RequestAction {
    List,
    Get,
    Variables,
    Run,
    Set,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum RequestEditAction {
    Create,
    Rename,
    Delete,
    Move,
    Reorder,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum FolderAction {
    List,
    Create,
    Rename,
    Delete,
    Move,
    Reorder,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum EnvironmentAction {
    List,
    Create,
    Set,
    Unset,
    Delete,
    Rename,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum SpecKind {
    Collection(CollectionAction),
    Request(RequestAction),
    RequestEdit(RequestEditAction),
    Folder(FolderAction),
    Environment(EnvironmentAction),
}

struct CommandSpec {
    kind: SpecKind,
    group: &'static str,
    action: &'static str,
    format: Option<&'static str>,
    arity: usize,
    allowed: &'static [&'static str],
    required: &'static [&'static str],
    reject: &'static [usize],
    require_update: bool,
}

static COMMANDS: &[CommandSpec] = &[
    CommandSpec {
        kind: SpecKind::Collection(CollectionAction::Create),
        group: "collection",
        action: "create",
        format: None,
        arity: 3,
        allowed: &["--name"],
        required: &[],
        reject: &[2],
        require_update: false,
    },
    CommandSpec {
        kind: SpecKind::Collection(CollectionAction::ImportYaak),
        group: "collection",
        action: "import",
        format: Some("yaak"),
        arity: 5,
        allowed: &["--workspace", "--allow-partial"],
        required: &[],
        reject: &[3, 4],
        require_update: false,
    },
    CommandSpec {
        kind: SpecKind::Collection(CollectionAction::ImportPostman),
        group: "collection",
        action: "import",
        format: Some("postman"),
        arity: 5,
        allowed: &["--allow-partial"],
        required: &[],
        reject: &[3, 4],
        require_update: false,
    },
    CommandSpec {
        kind: SpecKind::Collection(CollectionAction::Validate),
        group: "collection",
        action: "validate",
        format: None,
        arity: 3,
        allowed: &[],
        required: &[],
        reject: &[],
        require_update: false,
    },
    CommandSpec {
        kind: SpecKind::Request(RequestAction::List),
        group: "request",
        action: "list",
        format: None,
        arity: 3,
        allowed: &[],
        required: &[],
        reject: &[],
        require_update: false,
    },
    CommandSpec {
        kind: SpecKind::Request(RequestAction::Get),
        group: "request",
        action: "get",
        format: None,
        arity: 4,
        allowed: &["--environment", "--strict-variables"],
        required: &[],
        reject: &[],
        require_update: false,
    },
    CommandSpec {
        kind: SpecKind::Request(RequestAction::Variables),
        group: "request",
        action: "variables",
        format: None,
        arity: 4,
        allowed: &["--environment"],
        required: &[],
        reject: &[],
        require_update: false,
    },
    CommandSpec {
        kind: SpecKind::Request(RequestAction::Run),
        group: "request",
        action: "run",
        format: None,
        arity: 4,
        allowed: &["--environment", "--output", "--var", "--strict-variables"],
        required: &[],
        reject: &[],
        require_update: false,
    },
    CommandSpec {
        kind: SpecKind::Request(RequestAction::Set),
        group: "request",
        action: "set",
        format: None,
        arity: 4,
        allowed: &["--name", "--method", "--url"],
        required: &[],
        reject: &[],
        require_update: true,
    },
    CommandSpec {
        kind: SpecKind::RequestEdit(RequestEditAction::Create),
        group: "request",
        action: "create",
        format: None,
        arity: 3,
        allowed: &["--name", "--method", "--url", "--parent", "--index"],
        required: &["--name"],
        reject: &[],
        require_update: false,
    },
    CommandSpec {
        kind: SpecKind::RequestEdit(RequestEditAction::Rename),
        group: "request",
        action: "rename",
        format: None,
        arity: 4,
        allowed: &["--name"],
        required: &["--name"],
        reject: &[],
        require_update: false,
    },
    CommandSpec {
        kind: SpecKind::RequestEdit(RequestEditAction::Delete),
        group: "request",
        action: "delete",
        format: None,
        arity: 4,
        allowed: &[],
        required: &[],
        reject: &[],
        require_update: false,
    },
    CommandSpec {
        kind: SpecKind::RequestEdit(RequestEditAction::Move),
        group: "request",
        action: "move",
        format: None,
        arity: 4,
        allowed: &["--parent", "--index"],
        required: &[],
        reject: &[],
        require_update: false,
    },
    CommandSpec {
        kind: SpecKind::RequestEdit(RequestEditAction::Reorder),
        group: "request",
        action: "reorder",
        format: None,
        arity: 4,
        allowed: &["--index"],
        required: &["--index"],
        reject: &[],
        require_update: false,
    },
    CommandSpec {
        kind: SpecKind::Folder(FolderAction::List),
        group: "folder",
        action: "list",
        format: None,
        arity: 3,
        allowed: &[],
        required: &[],
        reject: &[],
        require_update: false,
    },
    CommandSpec {
        kind: SpecKind::Folder(FolderAction::Create),
        group: "folder",
        action: "create",
        format: None,
        arity: 3,
        allowed: &["--name", "--parent", "--index"],
        required: &["--name"],
        reject: &[],
        require_update: false,
    },
    CommandSpec {
        kind: SpecKind::Folder(FolderAction::Rename),
        group: "folder",
        action: "rename",
        format: None,
        arity: 4,
        allowed: &["--name"],
        required: &["--name"],
        reject: &[],
        require_update: false,
    },
    CommandSpec {
        kind: SpecKind::Folder(FolderAction::Delete),
        group: "folder",
        action: "delete",
        format: None,
        arity: 4,
        allowed: &[],
        required: &[],
        reject: &[],
        require_update: false,
    },
    CommandSpec {
        kind: SpecKind::Folder(FolderAction::Move),
        group: "folder",
        action: "move",
        format: None,
        arity: 4,
        allowed: &["--parent", "--index"],
        required: &[],
        reject: &[],
        require_update: false,
    },
    CommandSpec {
        kind: SpecKind::Folder(FolderAction::Reorder),
        group: "folder",
        action: "reorder",
        format: None,
        arity: 4,
        allowed: &["--index"],
        required: &["--index"],
        reject: &[],
        require_update: false,
    },
    CommandSpec {
        kind: SpecKind::Environment(EnvironmentAction::List),
        group: "environment",
        action: "list",
        format: None,
        arity: 3,
        allowed: &[],
        required: &[],
        reject: &[],
        require_update: false,
    },
    CommandSpec {
        kind: SpecKind::Environment(EnvironmentAction::Create),
        group: "environment",
        action: "create",
        format: None,
        arity: 3,
        allowed: &["--name", "--extends"],
        required: &["--name"],
        reject: &[],
        require_update: false,
    },
    CommandSpec {
        kind: SpecKind::Environment(EnvironmentAction::Set),
        group: "environment",
        action: "set",
        format: None,
        arity: 3,
        allowed: &["--environment", "--name", "--value"],
        required: &["--environment", "--name", "--value"],
        reject: &[],
        require_update: false,
    },
    CommandSpec {
        kind: SpecKind::Environment(EnvironmentAction::Unset),
        group: "environment",
        action: "unset",
        format: None,
        arity: 3,
        allowed: &["--environment", "--name"],
        required: &["--environment", "--name"],
        reject: &[],
        require_update: false,
    },
    CommandSpec {
        kind: SpecKind::Environment(EnvironmentAction::Delete),
        group: "environment",
        action: "delete",
        format: None,
        arity: 3,
        allowed: &["--environment"],
        required: &["--environment"],
        reject: &[],
        require_update: false,
    },
    CommandSpec {
        kind: SpecKind::Environment(EnvironmentAction::Rename),
        group: "environment",
        action: "rename",
        format: None,
        arity: 3,
        allowed: &["--environment", "--name"],
        required: &["--environment", "--name"],
        reject: &[],
        require_update: false,
    },
];

struct Options {
    environment: Option<String>,
    output: Option<PathBuf>,
    update: RequestUpdate,
    parent: Option<String>,
    index: Option<usize>,
    value: Option<String>,
    extends: Option<String>,
    workspace: Option<String>,
    allow_partial: bool,
    variables: Vec<(String, String)>,
    strict_variables: VariableMode,
}

impl Options {
    fn present(&self) -> Vec<&'static str> {
        let mut present = Vec::new();
        push_present(&mut present, self.environment.as_ref(), "--environment");
        push_present(&mut present, self.output.as_ref(), "--output");
        push_present(&mut present, self.update.name.as_ref(), "--name");
        push_present(&mut present, self.update.method.as_ref(), "--method");
        push_present(&mut present, self.update.url.as_ref(), "--url");
        push_present(&mut present, self.parent.as_ref(), "--parent");
        push_present(&mut present, self.index.as_ref(), "--index");
        push_present(&mut present, self.value.as_ref(), "--value");
        push_present(&mut present, self.extends.as_ref(), "--extends");
        push_present(&mut present, self.workspace.as_ref(), "--workspace");
        if self.allow_partial {
            present.push("--allow-partial");
        }
        push_present(&mut present, self.variables.first(), "--var");
        if matches!(self.strict_variables, VariableMode::Strict) {
            present.push("--strict-variables");
        }
        present
    }
}

fn push_present<T>(present: &mut Vec<&'static str>, value: Option<&T>, name: &'static str) {
    if value.is_some() {
        present.push(name);
    }
}

pub(crate) fn parse(mut args: Vec<String>) -> Result<Command, CliError> {
    let options = extract_options(&mut args)?;
    validate_scoped_options(&args, &options)?;
    let Some(spec) = find_spec(&args) else {
        return Err(invalid_command());
    };
    validate_spec(&args, &options, spec)?;
    Ok(build_command(spec.kind, &args, options))
}

fn find_spec(args: &[String]) -> Option<&'static CommandSpec> {
    let group = args.first().map(String::as_str)?;
    let action = args.get(1).map(String::as_str)?;
    let format = if group == "collection" && action == "import" {
        args.get(2).map(String::as_str)
    } else {
        None
    };
    COMMANDS.iter().find(|spec| {
        spec.group == group
            && spec.action == action
            && spec.format == format
            && spec.arity == args.len()
    })
}

fn validate_spec(args: &[String], options: &Options, spec: &CommandSpec) -> Result<(), CliError> {
    let present = options.present();
    let allowed = present.iter().all(|option| spec.allowed.contains(option));
    let required = spec.required.iter().all(|option| present.contains(option));
    let positions = spec
        .reject
        .iter()
        .all(|index| args.get(*index).is_some_and(|arg| arg != "-"));
    let update = !spec.require_update || !options.update.is_empty();
    if allowed && required && positions && update {
        Ok(())
    } else {
        Err(invalid_command())
    }
}

fn build_command(kind: SpecKind, args: &[String], options: Options) -> Command {
    match kind {
        SpecKind::Collection(action) => build_collection(action, args, options),
        SpecKind::Request(action) => build_request(action, args, options),
        SpecKind::RequestEdit(action) => build_request_edit(action, args, options),
        SpecKind::Folder(action) => build_folder(action, args, options),
        SpecKind::Environment(action) => build_environment(action, args, options),
    }
}

fn arg(args: &[String], index: usize) -> &str {
    args.get(index).map(String::as_str).unwrap_or("")
}

fn build_collection(action: CollectionAction, args: &[String], options: Options) -> Command {
    let Options {
        update,
        workspace,
        allow_partial,
        ..
    } = options;
    match action {
        CollectionAction::Create => Command::Collection(CollectionCommand::Create {
            path: PathBuf::from(arg(args, 2)),
            name: update.name,
        }),
        CollectionAction::ImportYaak => Command::Collection(CollectionCommand::ImportYaak {
            source: PathBuf::from(arg(args, 3)),
            destination: PathBuf::from(arg(args, 4)),
            workspace,
            mode: if allow_partial {
                YaakImportMode::AllowPartial
            } else {
                YaakImportMode::Strict
            },
        }),
        CollectionAction::ImportPostman => Command::Collection(CollectionCommand::ImportPostman {
            source: PathBuf::from(arg(args, 3)),
            destination: PathBuf::from(arg(args, 4)),
            mode: if allow_partial {
                PostmanImportMode::AllowPartial
            } else {
                PostmanImportMode::Strict
            },
        }),
        CollectionAction::Validate => Command::Collection(CollectionCommand::Validate {
            input: input(arg(args, 2)),
        }),
    }
}

fn build_request(action: RequestAction, args: &[String], options: Options) -> Command {
    let Options {
        environment,
        output,
        update,
        variables,
        strict_variables,
        ..
    } = options;
    match action {
        RequestAction::List => Command::Request(RequestCommand::List {
            input: input(arg(args, 2)),
        }),
        RequestAction::Get => Command::Request(RequestCommand::Get {
            input: input(arg(args, 2)),
            selector: arg(args, 3).to_owned(),
            environment,
            strict_variables,
        }),
        RequestAction::Variables => Command::Request(RequestCommand::Variables {
            input: input(arg(args, 2)),
            selector: arg(args, 3).to_owned(),
            environment,
        }),
        RequestAction::Run => Command::Request(RequestCommand::Run {
            input: input(arg(args, 2)),
            selector: arg(args, 3).to_owned(),
            environment,
            variables,
            output,
            strict_variables,
        }),
        RequestAction::Set => Command::Request(RequestCommand::Set {
            input: input(arg(args, 2)),
            selector: arg(args, 3).to_owned(),
            update,
        }),
    }
}

fn build_request_edit(action: RequestEditAction, args: &[String], options: Options) -> Command {
    let Options {
        parent,
        index,
        update,
        ..
    } = options;
    let name = update.name.unwrap_or_default();
    let operation = match action {
        RequestEditAction::Create => StructureOperation::CreateRequest {
            parent,
            index,
            name,
            method: update.method,
            url: update.url,
        },
        RequestEditAction::Rename => StructureOperation::RenameRequest {
            selector: arg(args, 3).to_owned(),
            name,
        },
        RequestEditAction::Delete => StructureOperation::DeleteRequest {
            selector: arg(args, 3).to_owned(),
        },
        RequestEditAction::Move => StructureOperation::MoveRequest {
            selector: arg(args, 3).to_owned(),
            parent,
            index,
        },
        RequestEditAction::Reorder => StructureOperation::ReorderRequest {
            selector: arg(args, 3).to_owned(),
            index: index.unwrap_or_default(),
        },
    };
    structure(input(arg(args, 2)), request_edit_name(action), operation)
}

const fn request_edit_name(action: RequestEditAction) -> &'static str {
    match action {
        RequestEditAction::Create => "create",
        RequestEditAction::Rename => "rename",
        RequestEditAction::Delete => "delete",
        RequestEditAction::Move => "move",
        RequestEditAction::Reorder => "reorder",
    }
}

fn build_folder(action: FolderAction, args: &[String], options: Options) -> Command {
    let Options {
        parent,
        index,
        update,
        ..
    } = options;
    let name = update.name.unwrap_or_default();
    match action {
        FolderAction::List => Command::Structure(StructureCommand::ListFolders {
            input: input(arg(args, 2)),
        }),
        FolderAction::Create => folder_create(args, name, parent, index),
        FolderAction::Rename => folder_rename(args, name),
        FolderAction::Delete => folder_delete(args),
        FolderAction::Move => folder_move(args, parent, index),
        FolderAction::Reorder => folder_reorder(args, index),
    }
}

fn folder_create(
    args: &[String],
    name: String,
    parent: Option<String>,
    index: Option<usize>,
) -> Command {
    structure(
        input(arg(args, 2)),
        "create",
        StructureOperation::CreateFolder {
            parent,
            index,
            name,
        },
    )
}

fn folder_rename(args: &[String], name: String) -> Command {
    structure(
        input(arg(args, 2)),
        "rename",
        StructureOperation::RenameFolder {
            selector: arg(args, 3).to_owned(),
            name,
        },
    )
}

fn folder_delete(args: &[String]) -> Command {
    structure(
        input(arg(args, 2)),
        "delete",
        StructureOperation::DeleteFolder {
            selector: arg(args, 3).to_owned(),
        },
    )
}

fn folder_move(args: &[String], parent: Option<String>, index: Option<usize>) -> Command {
    structure(
        input(arg(args, 2)),
        "move",
        StructureOperation::MoveFolder {
            selector: arg(args, 3).to_owned(),
            parent,
            index,
        },
    )
}

fn folder_reorder(args: &[String], index: Option<usize>) -> Command {
    structure(
        input(arg(args, 2)),
        "reorder",
        StructureOperation::ReorderFolder {
            selector: arg(args, 3).to_owned(),
            index: index.unwrap_or_default(),
        },
    )
}

fn build_environment(action: EnvironmentAction, args: &[String], options: Options) -> Command {
    let Options {
        environment,
        update,
        value,
        extends,
        ..
    } = options;
    let environment = environment.unwrap_or_default();
    let name = update.name.unwrap_or_default();
    match action {
        EnvironmentAction::List => Command::Environment(EnvironmentCommand::List {
            input: input(arg(args, 2)),
        }),
        EnvironmentAction::Create => Command::Environment(EnvironmentCommand::Create {
            input: input(arg(args, 2)),
            name,
            extends,
        }),
        EnvironmentAction::Set => Command::Environment(EnvironmentCommand::Set {
            input: input(arg(args, 2)),
            environment,
            name,
            value: value.unwrap_or_default(),
        }),
        EnvironmentAction::Unset => Command::Environment(EnvironmentCommand::Unset {
            input: input(arg(args, 2)),
            environment,
            name,
        }),
        EnvironmentAction::Delete => Command::Environment(EnvironmentCommand::Delete {
            input: input(arg(args, 2)),
            environment,
        }),
        EnvironmentAction::Rename => Command::Environment(EnvironmentCommand::Rename {
            input: input(arg(args, 2)),
            environment,
            name,
        }),
    }
}

fn structure(
    input: WorkspaceInput,
    operation_name: &'static str,
    operation: StructureOperation,
) -> Command {
    Command::Structure(StructureCommand::Edit {
        input,
        operation_name,
        operation,
    })
}

fn is_environment_create(args: &[String]) -> bool {
    matches!(args, [group, action, _] if group == "environment" && action == "create")
}

fn is_import(args: &[String], format: &str) -> bool {
    matches!(args, [group, action, got, _, _] if group == "collection" && action == "import" && got == format)
}

fn validate_scoped_options(args: &[String], options: &Options) -> Result<(), CliError> {
    validate_extends_scope(args, options)?;
    validate_workspace_scope(args, options)?;
    validate_partial_scope(args, options)
}

fn validate_extends_scope(args: &[String], options: &Options) -> Result<(), CliError> {
    if options.extends.is_none() || is_environment_create(args) {
        return Ok(());
    }
    Err(CliError::invalid_arguments(
        "--extends is only valid for environment create",
    ))
}

fn validate_workspace_scope(args: &[String], options: &Options) -> Result<(), CliError> {
    if options.workspace.is_none() || is_import(args, "yaak") {
        return Ok(());
    }
    Err(CliError::invalid_arguments(
        "--workspace is only valid for Yaak import",
    ))
}

fn validate_partial_scope(args: &[String], options: &Options) -> Result<(), CliError> {
    if !options.allow_partial || is_import(args, "yaak") || is_import(args, "postman") {
        return Ok(());
    }
    Err(CliError::invalid_arguments(
        "--allow-partial is only valid for collection import",
    ))
}

fn extract_options(args: &mut Vec<String>) -> Result<Options, CliError> {
    Ok(Options {
        environment: extract_string_option(args, "--environment")?,
        output: extract_string_option(args, "--output")?.map(PathBuf::from),
        update: RequestUpdate {
            name: extract_string_option(args, "--name")?,
            method: extract_string_option(args, "--method")?,
            url: extract_string_option(args, "--url")?,
            ..RequestUpdate::default()
        },
        parent: extract_string_option(args, "--parent")?,
        index: extract_index(args)?,
        value: extract_string_option(args, "--value")?,
        extends: extract_string_option(args, "--extends")?,
        workspace: extract_string_option(args, "--workspace")?,
        allow_partial: extract_flag(args, "--allow-partial")?,
        variables: extract_variables(args)?,
        strict_variables: if extract_flag(args, "--strict-variables")? {
            VariableMode::Strict
        } else {
            VariableMode::Lenient
        },
    })
}

fn extract_variables(args: &mut Vec<String>) -> Result<Vec<(String, String)>, CliError> {
    let mut variables = Vec::new();
    while let Some(position) = args.iter().position(|argument| argument == "--var") {
        if position + 1 >= args.len() {
            return Err(invalid_variable());
        }
        let argument = args.remove(position + 1);
        args.remove(position);
        let Some((name, value)) = argument.split_once('=') else {
            return Err(invalid_variable());
        };
        if name.is_empty() {
            return Err(invalid_variable());
        }
        variables.push((name.to_owned(), value.to_owned()));
    }
    Ok(variables)
}

fn invalid_variable() -> CliError {
    CliError::invalid_arguments("--var requires NAME=VALUE with a non-empty name")
}

fn extract_flag(args: &mut Vec<String>, option: &'static str) -> Result<bool, CliError> {
    let count = args.iter().filter(|argument| argument == &option).count();
    if count > 1 {
        return Err(duplicate_option(option));
    }
    args.retain(|argument| argument != option);
    Ok(count == 1)
}

fn extract_string_option(
    args: &mut Vec<String>,
    option: &'static str,
) -> Result<Option<String>, CliError> {
    let positions: Vec<_> = args
        .iter()
        .enumerate()
        .filter_map(|(index, argument)| (argument == option).then_some(index))
        .collect();
    match positions.as_slice() {
        [] => Ok(None),
        [_, _, ..] => Err(duplicate_option(option)),
        [position] => {
            if !matches!(
                args.get(*position + 1),
                Some(candidate) if !candidate.is_empty() && !candidate.starts_with('-')
            ) {
                return Err(CliError::invalid_arguments(format!(
                    "{option} requires a non-empty value"
                )));
            }
            let value = args.remove(*position + 1);
            args.remove(*position);
            Ok(Some(value))
        }
    }
}

fn extract_index(args: &mut Vec<String>) -> Result<Option<usize>, CliError> {
    extract_string_option(args, "--index")?
        .map(|value| {
            value
                .parse()
                .map_err(|_| CliError::invalid_arguments("--index requires a non-negative integer"))
        })
        .transpose()
}

fn input(path: &str) -> WorkspaceInput {
    WorkspaceInput::from_argument(path)
}

fn duplicate_option(option: &str) -> CliError {
    CliError::invalid_arguments(format!("{option} may only be specified once"))
}

fn invalid_command() -> CliError {
    CliError::invalid_arguments("invalid command; run 'probe --help' for usage")
}

#[cfg(test)]
mod tests {
    use super::{Command, parse};
    use crate::error::CliError;

    fn parse_args(args: &[&str]) -> Result<Command, CliError> {
        parse(args.iter().map(|arg| (*arg).to_owned()).collect())
    }

    fn assert_valid(command: &str) {
        let args: Vec<&str> = command.split_whitespace().collect();
        assert!(parse_args(&args).is_ok(), "{command}");
    }

    fn invalid_message(command: &str) -> Result<String, &'static str> {
        let args: Vec<&str> = command.split_whitespace().collect();
        match parse_args(&args) {
            Err(error) => Ok(error.message),
            Ok(_) => Err("expected parse failure"),
        }
    }

    #[test]
    fn parse_rejects_invalid_shapes() {
        let cases: &[&[&str]] = &[
            &[],
            &["collection"],
            &["collection", "create"],
            &["collection", "create", "-"],
            &["collection", "import", "postman", "src"],
            &["collection", "import", "postman", "-", "dest"],
            &["collection", "import", "postman", "src", "-"],
            &["collection", "import", "other", "src", "dest"],
            &["collection", "validate"],
            &["request", "list"],
            &["request", "get", "p"],
            &["request", "set", "p", "s"],
            &["request", "create", "p", "--method", "GET"],
            &["folder", "create", "p"],
            &["folder", "create", "p", "--name", "x", "--depth", "1"],
            &["request", "reorder", "p", "s"],
            &["environment"],
            &["environment", "create", "p"],
            &["environment", "set", "p", "--environment", "dev"],
            &["environment", "unset", "p", "--environment", "dev"],
            &["environment", "delete", "p"],
            &["environment", "rename", "p", "--environment", "dev"],
            &["environment", "rename", "p", "--name", "n"],
        ];
        for args in cases {
            let error = parse_args(args).unwrap_err();
            assert_eq!(error.category, "invalid_arguments", "{args:?}");
        }
    }

    #[test]
    fn parse_rejects_invalid_string_option_values() {
        for (command, expected) in [
            (
                "collection create p --name a --name b",
                "--name may only be specified once",
            ),
            (
                "collection create p --name",
                "--name requires a non-empty value",
            ),
            (
                "collection create p --name --method GET",
                "--name requires a non-empty value",
            ),
        ] {
            let message = invalid_message(command).unwrap();
            assert!(message.contains(expected), "{command}: {message}");
        }
        let error = parse_args(&["collection", "create", "p", "--name", ""]).unwrap_err();
        assert!(
            error.message.contains("--name requires a non-empty value"),
            "{}",
            error.message
        );
    }

    #[test]
    fn parse_rejects_invalid_index_and_var_values() {
        for (command, expected) in [
            (
                "request reorder p s --index nope",
                "--index requires a non-negative integer",
            ),
            (
                "request reorder p s --index 0 --index 1",
                "--index may only be specified once",
            ),
            ("request run p s --var", "--var requires NAME=VALUE"),
            ("request run p s --var x", "--var requires NAME=VALUE"),
            ("request run p s --var =v", "--var requires NAME=VALUE"),
            (
                "collection import postman s d --allow-partial --allow-partial",
                "--allow-partial may only be specified once",
            ),
        ] {
            let message = invalid_message(command).unwrap();
            assert!(message.contains(expected), "{command}: {message}");
        }
    }

    #[test]
    fn parse_rejects_invalid_option_scopes() {
        for (command, expected) in [
            (
                "request list p --extends base",
                "--extends is only valid for environment create",
            ),
            (
                "collection import postman s d --workspace wk",
                "--workspace is only valid for Yaak import",
            ),
            (
                "collection validate p --allow-partial",
                "--allow-partial is only valid for collection import",
            ),
            ("collection validate p --name x", "invalid command"),
            (
                "environment list p --extends base",
                "--extends is only valid for environment create",
            ),
        ] {
            let message = invalid_message(command).unwrap();
            assert!(message.contains(expected), "{command}: {message}");
        }
    }

    #[test]
    fn parse_accepts_collection_commands() {
        assert_valid("collection create p --name named");
        assert_valid("collection import yaak s.json d.yml --workspace wk_1 --allow-partial");
        assert_valid("collection import postman s.json d.yml --allow-partial");
        assert_valid("collection validate -");
    }

    #[test]
    fn parse_accepts_request_commands() {
        assert_valid("request list p");
        assert_valid("request get p s --environment dev --strict-variables");
        assert_valid("request variables p s --environment dev");
        assert_valid(
            "request run p s --environment dev --output out.bin --var a=b --strict-variables",
        );
        assert_valid("request set p s --name n --method PUT --url u");
        assert_valid("request create p --name n --parent items/0 --index 0 --method POST --url u");
        assert_valid("request rename p s --name n");
        assert_valid("request delete p s");
        assert_valid("request move p s --parent items/0 --index 1");
        assert_valid("request reorder p s --index 2");
    }

    #[test]
    fn parse_accepts_folder_and_environment_commands() {
        assert_valid("folder list p");
        assert_valid("folder create p --name n --parent items/0 --index 0");
        assert_valid("folder rename p s --name n");
        assert_valid("folder delete p s");
        assert_valid("folder move p s --parent items/0 --index 1");
        assert_valid("folder reorder p s --index 2");
        assert_valid("environment list p");
        assert_valid("environment create p --name staging --extends base");
        assert_valid("environment set p --environment dev --name n --value v");
        assert_valid("environment unset p --environment dev --name n");
        assert_valid("environment delete p --environment dev");
        assert_valid("environment rename p --environment dev --name n");
    }
}
