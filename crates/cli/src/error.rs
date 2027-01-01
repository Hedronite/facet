use probe_core::{EnvironmentResolutionError, ImportDiagnostic};
use probe_http::HttpError;
use probe_opencollection::{CreateError, SaveError, StructureError};
use probe_postman::PostmanImportError;
use probe_yaak::YaakImportError;
use serde_json::{Value, json};

use crate::{
    CONFIGURATION_EXIT_CODE, EXECUTION_EXIT_CODE, IMPORT_EXIT_CODE, INVALID_ARGUMENTS_EXIT_CODE,
    INVALID_WORKSPACE_EXIT_CODE, PERSISTENCE_EXIT_CODE, REQUEST_NOT_FOUND_EXIT_CODE,
};

#[derive(Debug)]
pub(crate) struct CliError {
    pub(crate) category: &'static str,
    pub(crate) message: String,
    pub(crate) exit_code: u8,
    pub(crate) details: Option<Value>,
}

impl CliError {
    pub(crate) fn invalid_arguments(message: impl Into<String>) -> Self {
        Self {
            category: "invalid_arguments",
            message: message.into(),
            exit_code: INVALID_ARGUMENTS_EXIT_CODE,
            details: None,
        }
    }

    pub(crate) fn invalid_workspace(message: impl Into<String>) -> Self {
        Self {
            category: "invalid_workspace",
            message: message.into(),
            exit_code: INVALID_WORKSPACE_EXIT_CODE,
            details: None,
        }
    }

    pub(crate) fn request_not_found(selector: &str) -> Self {
        Self {
            category: "request_not_found",
            message: format!("request selector not found: {selector}"),
            exit_code: REQUEST_NOT_FOUND_EXIT_CODE,
            details: None,
        }
    }

    pub(crate) fn configuration(error: &EnvironmentResolutionError) -> Self {
        if matches!(
            error,
            EnvironmentResolutionError::InvalidVariableName
                | EnvironmentResolutionError::InvalidEnvironmentName
        ) {
            return Self::invalid_arguments(error.to_string());
        }
        Self {
            category: environment_category(error),
            message: error.to_string(),
            exit_code: CONFIGURATION_EXIT_CODE,
            details: None,
        }
    }

    pub(crate) fn http(error: &HttpError) -> Self {
        let configuration = error.is_configuration();
        let category = if configuration {
            "request_configuration"
        } else {
            http_runtime_category(error)
        };
        let exit_code = if configuration {
            CONFIGURATION_EXIT_CODE
        } else {
            EXECUTION_EXIT_CODE
        };
        Self {
            category,
            message: error.to_string(),
            exit_code,
            details: None,
        }
    }

    pub(crate) fn runtime(error: &std::io::Error) -> Self {
        Self {
            category: "runtime_error",
            message: format!("cannot start asynchronous HTTP runtime: {error}"),
            exit_code: EXECUTION_EXIT_CODE,
            details: None,
        }
    }

    pub(crate) fn stdin(error: &std::io::Error) -> Self {
        Self {
            category: "stdin_error",
            message: format!("cannot read OpenCollection YAML from stdin: {error}"),
            exit_code: INVALID_WORKSPACE_EXIT_CODE,
            details: None,
        }
    }

    pub(crate) fn persistence(error: &SaveError) -> Self {
        let (category, exit_code) = match error {
            SaveError::RequestNotFound(_) => ("request_not_found", REQUEST_NOT_FOUND_EXIT_CODE),
            SaveError::EmptyUpdate => ("invalid_arguments", INVALID_ARGUMENTS_EXIT_CODE),
            SaveError::ReadOnlySource => ("persistence_read_only", PERSISTENCE_EXIT_CODE),
            SaveError::ConcurrentModification(_) => ("workspace_modified", PERSISTENCE_EXIT_CODE),
            SaveError::Environment(error) => return Self::configuration(error),
            _ => ("persistence_error", PERSISTENCE_EXIT_CODE),
        };
        Self {
            category,
            message: error.to_string(),
            exit_code,
            details: None,
        }
    }

    pub(crate) fn create(error: CreateError) -> Self {
        match error {
            CreateError::AlreadyExists(_) | CreateError::IsDirectory(_) => {
                Self::invalid_arguments(error.to_string())
            }
            CreateError::Load(error) => Self::invalid_workspace(error.to_string()),
            _ => Self {
                category: "persistence_error",
                message: error.to_string(),
                exit_code: PERSISTENCE_EXIT_CODE,
                details: None,
            },
        }
    }

    pub(crate) fn structure(error: &StructureError) -> Self {
        let category = error.category();
        let exit_code = match category {
            "request_not_found" | "folder_not_found" => REQUEST_NOT_FOUND_EXIT_CODE,
            "duplicate_destination"
            | "destination_not_found"
            | "invalid_destination"
            | "invalid_name"
            | "invalid_index" => INVALID_ARGUMENTS_EXIT_CODE,
            _ => PERSISTENCE_EXIT_CODE,
        };
        Self {
            category,
            message: error.to_string(),
            exit_code,
            details: None,
        }
    }

    pub(crate) fn yaak(error: YaakImportError) -> Self {
        match error {
            YaakImportError::WorkspaceSelectionRequired(workspaces) => Self {
                category: "workspace_selection_required",
                message: format!(
                    "Yaak source contains {} workspaces; select one with --workspace <id>",
                    workspaces.len()
                ),
                exit_code: INVALID_ARGUMENTS_EXIT_CODE,
                details: Some(json!({
                    "workspaces": workspaces.into_iter().map(|workspace| json!({
                        "id": workspace.id,
                        "name": workspace.name,
                    })).collect::<Vec<_>>()
                })),
            },
            YaakImportError::WorkspaceNotFound(id) => Self {
                category: "workspace_not_found",
                message: format!("Yaak workspace not found: {id}"),
                exit_code: INVALID_ARGUMENTS_EXIT_CODE,
                details: None,
            },
            YaakImportError::Unsupported(diagnostics) => {
                unsupported_import("Yaak workspace", &diagnostics)
            }
            YaakImportError::Invalid(message) => invalid_import(message),
            other => invalid_import(other.to_string()),
        }
    }

    pub(crate) fn postman(error: PostmanImportError) -> Self {
        match error {
            PostmanImportError::Unsupported(diagnostics) => {
                unsupported_import("Postman collection", &diagnostics)
            }
            PostmanImportError::Invalid(message) => invalid_import(message),
            other => invalid_import(other.to_string()),
        }
    }
}

fn environment_category(error: &EnvironmentResolutionError) -> &'static str {
    environment_category_lookup(error)
        .or_else(|| environment_category_runtime(error))
        .unwrap_or("environment_resolution")
}

fn environment_category_lookup(error: &EnvironmentResolutionError) -> Option<&'static str> {
    match error {
        EnvironmentResolutionError::EnvironmentNotFound(_) => Some("environment_not_found"),
        EnvironmentResolutionError::DuplicateEnvironment(_) => Some("duplicate_environment"),
        EnvironmentResolutionError::ParentEnvironmentNotFound { .. } => {
            Some("parent_environment_not_found")
        }
        EnvironmentResolutionError::EnvironmentInheritanceCycle(_) => {
            Some("environment_inheritance_cycle")
        }
        EnvironmentResolutionError::DuplicateVariable { .. } => Some("duplicate_variable"),
        EnvironmentResolutionError::EnvironmentInUse(_) => Some("environment_in_use"),
        _ => None,
    }
}

fn environment_category_runtime(error: &EnvironmentResolutionError) -> Option<&'static str> {
    match error {
        EnvironmentResolutionError::MissingVariable(_) => Some("missing_variable"),
        EnvironmentResolutionError::VariableNotFound { .. } => Some("variable_not_found"),
        EnvironmentResolutionError::SecretVariableUnavailable(_) => {
            Some("secret_variable_unavailable")
        }
        _ => None,
    }
}

fn http_runtime_category(error: &HttpError) -> &'static str {
    match error {
        HttpError::Timeout => "request_timeout",
        HttpError::Cancelled => "request_cancelled",
        HttpError::ResponseOutput { .. } => "output_error",
        _ => "network_execution",
    }
}

fn invalid_import(message: String) -> CliError {
    CliError {
        category: "invalid_import",
        message,
        exit_code: INVALID_WORKSPACE_EXIT_CODE,
        details: None,
    }
}

fn unsupported_import(source: &str, diagnostics: &[ImportDiagnostic]) -> CliError {
    let lossy_count = diagnostics
        .iter()
        .filter(|diagnostic| diagnostic.severity.as_str() == "lossy")
        .count();
    CliError {
        category: "unsupported_import",
        message: format!(
            "{source} contains {lossy_count} lossy item(s); inspect diagnostics or pass --allow-partial"
        ),
        exit_code: IMPORT_EXIT_CODE,
        details: Some(json!({
            "diagnostics": diagnostics.iter().map(import_diagnostic_json).collect::<Vec<_>>()
        })),
    }
}

pub(crate) fn import_diagnostic_json(diagnostic: &ImportDiagnostic) -> Value {
    json!({
        "code": diagnostic.code,
        "severity": diagnostic.severity.as_str(),
        "resourceType": diagnostic.resource_type,
        "resourceId": diagnostic.resource_id,
        "field": diagnostic.field,
        "message": diagnostic.message,
    })
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use probe_core::{ImportDiagnostic, ImportDiagnosticSeverity};
    use probe_opencollection::{ItemKind, LoadError};
    use probe_yaak::YaakWorkspaceSummary;

    use super::*;

    fn diagnostic(severity: ImportDiagnosticSeverity) -> ImportDiagnostic {
        ImportDiagnostic {
            code: "unsupported_resource",
            severity,
            resource_type: "grpc".to_owned(),
            resource_id: Some("grpc_1".to_owned()),
            field: None,
            message: "ignored".to_owned(),
        }
    }

    #[test]
    fn create_load_error_is_invalid_workspace() {
        let error = CliError::create(CreateError::Load(LoadError::MissingRoot(PathBuf::from(
            "missing",
        ))));
        assert_eq!(error.category, "invalid_workspace");
        assert_eq!(error.exit_code, INVALID_WORKSPACE_EXIT_CODE);
        assert!(error.message.contains("missing"));
    }

    #[test]
    fn create_maps_existing_directory_load_and_other_errors() {
        let existing = CliError::create(CreateError::AlreadyExists(PathBuf::from("a.yml")));
        assert_eq!(existing.category, "invalid_arguments");
        assert_eq!(existing.exit_code, INVALID_ARGUMENTS_EXIT_CODE);
        let directory = CliError::create(CreateError::IsDirectory(PathBuf::from("dir")));
        assert_eq!(directory.category, "invalid_arguments");
        assert_eq!(directory.exit_code, INVALID_ARGUMENTS_EXIT_CODE);
        let io = CliError::create(CreateError::Io {
            path: PathBuf::from("a.yml"),
            source: std::io::Error::other("disk"),
        });
        assert_eq!(io.category, "persistence_error");
        assert_eq!(io.exit_code, PERSISTENCE_EXIT_CODE);
    }

    #[test]
    fn configuration_maps_invalid_names() {
        let invalid = CliError::configuration(&EnvironmentResolutionError::InvalidVariableName);
        assert_eq!(invalid.category, "invalid_arguments");
        assert_eq!(invalid.exit_code, INVALID_ARGUMENTS_EXIT_CODE);
        let invalid_environment =
            CliError::configuration(&EnvironmentResolutionError::InvalidEnvironmentName);
        assert_eq!(invalid_environment.exit_code, INVALID_ARGUMENTS_EXIT_CODE);
    }

    #[test]
    fn configuration_maps_lookup_categories() {
        for (error, expected) in [
            (
                EnvironmentResolutionError::EnvironmentNotFound("dev".to_owned()),
                "environment_not_found",
            ),
            (
                EnvironmentResolutionError::DuplicateEnvironment("dev".to_owned()),
                "duplicate_environment",
            ),
            (
                EnvironmentResolutionError::ParentEnvironmentNotFound {
                    environment: "dev".to_owned(),
                    parent: "base".to_owned(),
                },
                "parent_environment_not_found",
            ),
            (
                EnvironmentResolutionError::EnvironmentInheritanceCycle(vec!["dev".to_owned()]),
                "environment_inheritance_cycle",
            ),
            (
                EnvironmentResolutionError::DuplicateVariable {
                    environment: "dev".to_owned(),
                    variable: "token".to_owned(),
                },
                "duplicate_variable",
            ),
            (
                EnvironmentResolutionError::EnvironmentInUse("base".to_owned()),
                "environment_in_use",
            ),
        ] {
            let mapped = CliError::configuration(&error);
            assert_eq!(mapped.category, expected);
            assert_eq!(mapped.exit_code, CONFIGURATION_EXIT_CODE);
        }
    }

    #[test]
    fn configuration_maps_runtime_and_fallback_categories() {
        for (error, expected) in [
            (
                EnvironmentResolutionError::MissingVariable("token".to_owned()),
                "missing_variable",
            ),
            (
                EnvironmentResolutionError::VariableNotFound {
                    environment: "dev".to_owned(),
                    variable: "token".to_owned(),
                },
                "variable_not_found",
            ),
            (
                EnvironmentResolutionError::SecretVariableUnavailable("token".to_owned()),
                "secret_variable_unavailable",
            ),
            (
                EnvironmentResolutionError::MalformedInterpolation,
                "environment_resolution",
            ),
        ] {
            let mapped = CliError::configuration(&error);
            assert_eq!(mapped.category, expected);
            assert_eq!(mapped.exit_code, CONFIGURATION_EXIT_CODE);
        }
    }

    #[test]
    fn http_maps_configuration_and_runtime_errors() {
        let configuration = CliError::http(&HttpError::MissingMethod);
        assert_eq!(configuration.category, "request_configuration");
        assert_eq!(configuration.exit_code, CONFIGURATION_EXIT_CODE);
        for (error, expected) in [
            (HttpError::Timeout, "request_timeout"),
            (HttpError::Cancelled, "request_cancelled"),
            (
                HttpError::ResponseOutput {
                    path: PathBuf::from("out.bin"),
                    message: "write".to_owned(),
                },
                "output_error",
            ),
            (
                HttpError::Transport("reset".to_owned()),
                "network_execution",
            ),
        ] {
            let mapped = CliError::http(&error);
            assert_eq!(mapped.category, expected);
            assert_eq!(mapped.exit_code, EXECUTION_EXIT_CODE);
        }
    }

    #[test]
    fn runtime_and_stdin_keep_their_categories_and_exit_codes() {
        let source = std::io::Error::other("broken");
        let runtime = CliError::runtime(&source);
        assert_eq!(runtime.category, "runtime_error");
        assert_eq!(runtime.exit_code, EXECUTION_EXIT_CODE);
        let stdin = CliError::stdin(&source);
        assert_eq!(stdin.category, "stdin_error");
        assert_eq!(stdin.exit_code, INVALID_WORKSPACE_EXIT_CODE);
    }

    #[test]
    fn persistence_maps_save_errors_and_delegates_environment_errors() {
        for (error, category, exit_code) in [
            (
                SaveError::RequestNotFound("items/0".to_owned()),
                "request_not_found",
                REQUEST_NOT_FOUND_EXIT_CODE,
            ),
            (
                SaveError::EmptyUpdate,
                "invalid_arguments",
                INVALID_ARGUMENTS_EXIT_CODE,
            ),
            (
                SaveError::ReadOnlySource,
                "persistence_read_only",
                PERSISTENCE_EXIT_CODE,
            ),
            (
                SaveError::ConcurrentModification(PathBuf::from("a.yml")),
                "workspace_modified",
                PERSISTENCE_EXIT_CODE,
            ),
            (
                SaveError::InvalidDocument("bad".to_owned()),
                "persistence_error",
                PERSISTENCE_EXIT_CODE,
            ),
        ] {
            let mapped = CliError::persistence(&error);
            assert_eq!(mapped.category, category);
            assert_eq!(mapped.exit_code, exit_code);
        }
        let environment = CliError::persistence(&SaveError::Environment(
            EnvironmentResolutionError::EnvironmentNotFound("dev".to_owned()),
        ));
        assert_eq!(environment.category, "environment_not_found");
        assert_eq!(environment.exit_code, CONFIGURATION_EXIT_CODE);
    }

    #[test]
    fn structure_maps_lookup_categories() {
        for (error, exit_code) in [
            (
                StructureError::ItemNotFound {
                    kind: ItemKind::Request,
                    selector: "items/0".to_owned(),
                },
                REQUEST_NOT_FOUND_EXIT_CODE,
            ),
            (
                StructureError::ItemNotFound {
                    kind: ItemKind::Folder,
                    selector: "items/0".to_owned(),
                },
                REQUEST_NOT_FOUND_EXIT_CODE,
            ),
            (
                StructureError::DestinationNotFound("items/9".to_owned()),
                INVALID_ARGUMENTS_EXIT_CODE,
            ),
            (
                StructureError::DuplicateDestination("items/1".to_owned()),
                INVALID_ARGUMENTS_EXIT_CODE,
            ),
        ] {
            let mapped = CliError::structure(&error);
            assert_eq!(mapped.category, error.category());
            assert_eq!(mapped.exit_code, exit_code);
        }
    }

    #[test]
    fn structure_maps_validation_and_persistence_categories() {
        for (error, exit_code) in [
            (
                StructureError::InvalidDestination("bad".to_owned()),
                INVALID_ARGUMENTS_EXIT_CODE,
            ),
            (
                StructureError::InvalidName("bad".to_owned()),
                INVALID_ARGUMENTS_EXIT_CODE,
            ),
            (
                StructureError::InvalidIndex {
                    index: 3,
                    child_count: 1,
                },
                INVALID_ARGUMENTS_EXIT_CODE,
            ),
            (StructureError::ReadOnlySource, PERSISTENCE_EXIT_CODE),
        ] {
            let mapped = CliError::structure(&error);
            assert_eq!(mapped.category, error.category());
            assert_eq!(mapped.exit_code, exit_code);
        }
    }

    #[test]
    fn yaak_import_errors_map_all_variants_and_diagnostics() {
        let selection = CliError::yaak(YaakImportError::WorkspaceSelectionRequired(vec![
            YaakWorkspaceSummary {
                id: "wk_a".to_owned(),
                name: "A".to_owned(),
            },
            YaakWorkspaceSummary {
                id: "wk_b".to_owned(),
                name: "B".to_owned(),
            },
        ]));
        assert_eq!(selection.category, "workspace_selection_required");
        assert_eq!(selection.exit_code, INVALID_ARGUMENTS_EXIT_CODE);
        assert!(selection.details.is_some());
        let missing = CliError::yaak(YaakImportError::WorkspaceNotFound("wk_x".to_owned()));
        assert_eq!(missing.category, "workspace_not_found");
        let invalid = CliError::yaak(YaakImportError::Invalid("bad".to_owned()));
        assert_eq!(invalid.category, "invalid_import");
        assert_eq!(invalid.exit_code, INVALID_WORKSPACE_EXIT_CODE);
        let unsupported = CliError::yaak(YaakImportError::Unsupported(vec![
            diagnostic(ImportDiagnosticSeverity::Lossy),
            diagnostic(ImportDiagnosticSeverity::Warning),
        ]));
        assert_eq!(unsupported.category, "unsupported_import");
        assert_eq!(unsupported.exit_code, IMPORT_EXIT_CODE);
        assert!(unsupported.message.contains("1 lossy"));
        let io = CliError::yaak(YaakImportError::Io {
            path: PathBuf::from("x.json"),
            source: std::io::Error::other("read"),
        });
        assert_eq!(io.category, "invalid_import");
    }

    #[test]
    fn postman_import_errors_map_all_variants() {
        let unsupported = CliError::postman(PostmanImportError::Unsupported(vec![diagnostic(
            ImportDiagnosticSeverity::Lossy,
        )]));
        assert_eq!(unsupported.category, "unsupported_import");
        assert_eq!(unsupported.exit_code, IMPORT_EXIT_CODE);
        let invalid = CliError::postman(PostmanImportError::Invalid("bad".to_owned()));
        assert_eq!(invalid.category, "invalid_import");
        let io = CliError::postman(PostmanImportError::Io {
            path: PathBuf::from("x.json"),
            source: std::io::Error::other("read"),
        });
        assert_eq!(io.category, "invalid_import");
    }
}
