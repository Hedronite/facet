use std::{collections::BTreeSet, fs, path::Path};

use serde::Deserialize;
use serde_json::Value;

use super::{
    ExportDocument, Resources, YaakEnvironment, YaakImportError, YaakImportPreview,
    YaakSourceFormat, YaakWorkspace, convert,
};

pub(super) fn inspect(path: &Path) -> Result<YaakImportPreview, YaakImportError> {
    if path.is_dir() {
        inspect_sync_directory(path)
    } else {
        inspect_export_file(path)
    }
}

fn inspect_export_file(path: &Path) -> Result<YaakImportPreview, YaakImportError> {
    let mut document = read_export_document(path)?;
    validate_export_schema(document.yaak_schema)?;
    migrate_export(&mut document);
    let diagnostics = document_diagnostics(&document);
    validate_resources(&document.resources)?;
    Ok(YaakImportPreview {
        format: YaakSourceFormat::ExportJson,
        resources: document.resources,
        diagnostics,
    })
}

fn read_export_document(path: &Path) -> Result<ExportDocument, YaakImportError> {
    let source = fs::read_to_string(path).map_err(|source| YaakImportError::Io {
        path: path.to_owned(),
        source,
    })?;
    serde_json::from_str(&source)
        .map_err(|error| YaakImportError::Invalid(format!("invalid Yaak export JSON: {error}")))
}

fn validate_export_schema(schema: i64) -> Result<(), YaakImportError> {
    if (1..=4).contains(&schema) {
        return Ok(());
    }
    Err(YaakImportError::Invalid(format!(
        "unsupported Yaak export schema {schema}; supported schemas are 1 through 4"
    )))
}

fn document_diagnostics(document: &ExportDocument) -> Vec<super::ImportDiagnostic> {
    let mut diagnostics = Vec::new();
    convert::diagnose_extra_fields("export", None, &document.extra, &mut diagnostics);
    convert::diagnose_extra_fields(
        "resources",
        None,
        &document.resources.extra,
        &mut diagnostics,
    );
    diagnostics
}

fn inspect_sync_directory(path: &Path) -> Result<YaakImportPreview, YaakImportError> {
    let mut resources = Resources::default();
    for entry in sync_entries(path)? {
        let entry_path = entry.path();
        if !entry
            .file_type()
            .map_err(|source| YaakImportError::Io {
                path: entry_path.clone(),
                source,
            })?
            .is_file()
        {
            continue;
        }
        let Some(extension) = sync_extension(&entry_path) else {
            continue;
        };
        let value = read_sync_value(&entry_path, &extension)?;
        let Some(model) = value
            .get("model")
            .and_then(Value::as_str)
            .map(str::to_owned)
        else {
            continue;
        };
        validate_sync_id(&value, &entry_path)?;
        push_sync_model(&mut resources, &model, value, &entry_path)?;
    }
    migrate_resources(&mut resources);
    validate_resources(&resources)?;
    Ok(YaakImportPreview {
        format: YaakSourceFormat::SyncDirectory,
        resources,
        diagnostics: Vec::new(),
    })
}

fn sync_entries(path: &Path) -> Result<Vec<fs::DirEntry>, YaakImportError> {
    let mut entries = fs::read_dir(path)
        .map_err(|source| YaakImportError::Io {
            path: path.to_owned(),
            source,
        })?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|source| YaakImportError::Io {
            path: path.to_owned(),
            source,
        })?;
    entries.sort_by_key(fs::DirEntry::file_name);
    Ok(entries)
}

fn sync_extension(path: &Path) -> Option<String> {
    let extension = path
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    matches!(extension.as_str(), "yaml" | "yml" | "json").then_some(extension)
}

fn validate_sync_id(value: &Value, path: &Path) -> Result<(), YaakImportError> {
    if value.get("id").and_then(Value::as_str).is_some() {
        return Ok(());
    }
    Err(YaakImportError::Invalid(format!(
        "Yaak sync model {} is missing id",
        path.display()
    )))
}

fn push_sync_model(
    resources: &mut Resources,
    model: &str,
    value: Value,
    path: &Path,
) -> Result<(), YaakImportError> {
    match model {
        "workspace" => resources.workspaces.push(from_value(value, path)?),
        "environment" => resources.environments.push(from_value(value, path)?),
        "folder" => resources.folders.push(from_value(value, path)?),
        other => push_sync_request_or_unsupported(resources, other, value, path)?,
    }
    Ok(())
}

fn push_sync_request_or_unsupported(
    resources: &mut Resources,
    model: &str,
    value: Value,
    path: &Path,
) -> Result<(), YaakImportError> {
    match model {
        "http_request" => resources.http_requests.push(from_value(value, path)?),
        "grpc_request" => resources.grpc_requests.push(from_value(value, path)?),
        "websocket_request" => resources.websocket_requests.push(from_value(value, path)?),
        _ => resources
            .unsupported_resources
            .push(from_value(value, path)?),
    }
    Ok(())
}

fn read_sync_value(path: &Path, extension: &str) -> Result<Value, YaakImportError> {
    let source = fs::read_to_string(path).map_err(|source| YaakImportError::Io {
        path: path.to_owned(),
        source,
    })?;
    if extension == "json" {
        serde_json::from_str(&source).map_err(|error| invalid_sync_model(path, error))
    } else {
        let yaml: serde_yaml_ng::Value =
            serde_yaml_ng::from_str(&source).map_err(|error| invalid_sync_model(path, error))?;
        serde_json::to_value(yaml).map_err(|error| invalid_sync_model(path, error))
    }
}

fn invalid_sync_model(path: &Path, error: impl std::fmt::Display) -> YaakImportError {
    YaakImportError::Invalid(format!(
        "invalid Yaak sync model {}: {error}",
        path.display()
    ))
}

fn from_value<T: for<'de> Deserialize<'de>>(
    value: Value,
    path: &Path,
) -> Result<T, YaakImportError> {
    serde_json::from_value(value).map_err(|error| {
        YaakImportError::Invalid(format!(
            "invalid Yaak sync model {}: {error}",
            path.display()
        ))
    })
}

fn migrate_export(document: &mut ExportDocument) {
    document
        .resources
        .http_requests
        .append(&mut document.resources.requests);
    migrate_resources(&mut document.resources);
}

fn migrate_resources(resources: &mut Resources) {
    let generated = resources
        .workspaces
        .iter_mut()
        .filter_map(generate_environment)
        .collect::<Vec<_>>();
    resources.environments.extend(generated);
    for environment in &mut resources.environments {
        normalize_parent_model(environment);
    }
}

fn generate_environment(workspace: &mut YaakWorkspace) -> Option<YaakEnvironment> {
    if workspace.variables.is_empty() {
        return None;
    }
    Some(YaakEnvironment {
        model: "environment".to_owned(),
        id: format!("GENERATE_ID::base_env_{}", workspace.id),
        workspace_id: workspace.id.clone(),
        name: "Global Variables".to_owned(),
        parent_model: "workspace".to_owned(),
        variables: std::mem::take(&mut workspace.variables),
        ..YaakEnvironment::default()
    })
}

fn normalize_parent_model(environment: &mut YaakEnvironment) {
    if !environment.parent_model.is_empty() {
        return;
    }
    environment.parent_model = match environment.base {
        Some(true) => "workspace",
        _ => "environment",
    }
    .to_owned();
}

fn validate_resources(resources: &Resources) -> Result<(), YaakImportError> {
    if resources.workspaces.is_empty() {
        return Err(YaakImportError::Invalid(
            "Yaak source does not contain a workspace".to_owned(),
        ));
    }
    let mut ids = BTreeSet::new();
    for (model, id) in resources.identities() {
        if id.trim().is_empty() {
            return Err(YaakImportError::Invalid(format!(
                "Yaak {model} has an empty id"
            )));
        }
        if !ids.insert(id) {
            return Err(YaakImportError::Invalid(format!(
                "duplicate Yaak resource id: {id}"
            )));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_sync_value_reports_io_error() {
        let path =
            std::env::temp_dir().join(format!("probe-yaak-missing-{}.yaml", std::process::id()));
        assert!(matches!(
            read_sync_value(&path, "yaml"),
            Err(YaakImportError::Io { .. })
        ));
    }
}
