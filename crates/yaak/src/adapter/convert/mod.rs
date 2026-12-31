use std::collections::{BTreeMap, BTreeSet};

use super::{
    ImportMode, ImportedYaakWorkspace, Resources, YaakEnvironment, YaakFolder, YaakHttpRequest,
    YaakImportError, YaakImportPreview, YaakWorkspace, YaakWorkspaceSummary,
};
use probe_core::{
    Collection, CollectionItem, CollectionMetadata, Environment, EnvironmentVariable, Folder,
    ImportDiagnostic, ItemMetadata, Variable, VariableValue, VariableValueSet,
    lossy_import_diagnostic_count, sort_import_diagnostics,
};

pub(super) fn convert_preview(
    preview: &YaakImportPreview,
    workspace_id: Option<&str>,
    mode: ImportMode,
) -> Result<ImportedYaakWorkspace, YaakImportError> {
    let workspace = select_workspace(preview, workspace_id)?;
    let summary = workspace_summary(workspace);
    let mut diagnostics = preview.diagnostics.clone();
    diagnose_workspace(workspace, &mut diagnostics);
    let folders = workspace_folders(preview, &workspace.id);
    validate_folder_graph(workspace, &folders, &preview.resources)?;
    let collection = build_collection(workspace, &preview.resources, &folders, &mut diagnostics)?;
    diagnose_unsupported_resources(&preview.resources, workspace, &mut diagnostics);
    sort_import_diagnostics(&mut diagnostics);
    let requires_partial = lossy_import_diagnostic_count(&diagnostics) > 0;
    if requires_partial && !mode.allows_partial() {
        return Err(YaakImportError::Unsupported(diagnostics));
    }
    Ok(ImportedYaakWorkspace {
        workspace: summary,
        collection,
        diagnostics,
        partial: requires_partial,
    })
}

fn workspace_summary(workspace: &YaakWorkspace) -> YaakWorkspaceSummary {
    YaakWorkspaceSummary {
        id: workspace.id.clone(),
        name: workspace.name.clone(),
    }
}

fn workspace_folders<'a>(
    preview: &'a YaakImportPreview,
    workspace_id: &str,
) -> BTreeMap<&'a str, &'a YaakFolder> {
    preview
        .resources
        .folders
        .iter()
        .filter(|folder| folder.workspace_id == workspace_id)
        .map(|folder| (folder.id.as_str(), folder))
        .collect()
}

fn build_collection(
    workspace: &YaakWorkspace,
    resources: &Resources,
    folders: &BTreeMap<&str, &YaakFolder>,
    diagnostics: &mut Vec<ImportDiagnostic>,
) -> Result<Collection, YaakImportError> {
    let metadata = CollectionMetadata {
        name: Some(workspace.name.clone()),
        summary: nonempty(&workspace.description),
        ..CollectionMetadata::default()
    };
    let environments = convert_environments(workspace, resources, diagnostics)?;
    let items = convert_items(workspace, None, folders, resources, diagnostics);
    Ok(Collection {
        metadata,
        items,
        environments,
    })
}

fn diagnose_unsupported_resources(
    resources: &Resources,
    workspace: &YaakWorkspace,
    diagnostics: &mut Vec<ImportDiagnostic>,
) {
    diagnose_unsupported_requests(
        &resources.grpc_requests,
        workspace,
        "grpc_request",
        "gRPC requests are not supported by the current Probe domain",
        diagnostics,
    );
    diagnose_unsupported_requests(
        &resources.websocket_requests,
        workspace,
        "websocket_request",
        "WebSocket requests are not supported by the current Probe domain",
        diagnostics,
    );
    for resource in &resources.unsupported_resources {
        diagnose_unsupported_resource(resource, workspace, diagnostics);
    }
}

fn diagnose_unsupported_resource(
    resource: &super::UnsupportedResource,
    workspace: &YaakWorkspace,
    diagnostics: &mut Vec<ImportDiagnostic>,
) {
    if resource.workspace_id.as_deref() != Some(workspace.id.as_str()) {
        return;
    }
    diagnostics.push(lossy(
        "unsupported_resource",
        &resource.model,
        Some(&resource.id),
        None,
        &format!(
            "Yaak resource model '{}' is not supported by the current Probe domain",
            resource.model
        ),
    ));
}

fn diagnose_unsupported_requests(
    resources: &[super::UnsupportedRequest],
    workspace: &YaakWorkspace,
    resource_type: &str,
    message: &str,
    diagnostics: &mut Vec<ImportDiagnostic>,
) {
    for resource in resources
        .iter()
        .filter(|resource| resource.workspace_id == workspace.id)
    {
        diagnostics.push(lossy(
            "unsupported_resource",
            resource_type,
            Some(&resource.id),
            None,
            message,
        ));
    }
}

fn select_workspace<'a>(
    preview: &'a YaakImportPreview,
    workspace_id: Option<&str>,
) -> Result<&'a YaakWorkspace, YaakImportError> {
    if let Some(id) = workspace_id {
        return preview
            .resources
            .workspaces
            .iter()
            .find(|workspace| workspace.id == id)
            .ok_or_else(|| YaakImportError::WorkspaceNotFound(id.to_owned()));
    }
    if let [workspace] = preview.resources.workspaces.as_slice() {
        return Ok(workspace);
    }
    Err(YaakImportError::WorkspaceSelectionRequired(
        preview.workspaces(),
    ))
}

fn validate_folder_graph(
    workspace: &YaakWorkspace,
    folders: &BTreeMap<&str, &YaakFolder>,
    resources: &Resources,
) -> Result<(), YaakImportError> {
    validate_folder_parents(folders)?;
    validate_folder_cycles(folders)?;
    validate_request_folders(workspace, folders, resources)
}

fn validate_folder_parents(folders: &BTreeMap<&str, &YaakFolder>) -> Result<(), YaakImportError> {
    for folder in folders.values() {
        if let Some(parent) = folder.folder_id.as_deref()
            && !folders.contains_key(parent)
        {
            return Err(YaakImportError::Invalid(format!(
                "Yaak folder '{}' references missing parent '{parent}'",
                folder.id
            )));
        }
    }
    Ok(())
}

fn validate_folder_cycles(folders: &BTreeMap<&str, &YaakFolder>) -> Result<(), YaakImportError> {
    for folder in folders.values() {
        let mut seen = BTreeSet::new();
        let mut current = Some(folder.id.as_str());
        while let Some(id) = current {
            if !seen.insert(id) {
                return Err(YaakImportError::Invalid(format!(
                    "Yaak folder hierarchy contains a cycle at '{id}'"
                )));
            }
            current = folders
                .get(id)
                .and_then(|folder| folder.folder_id.as_deref());
        }
    }
    Ok(())
}

fn validate_request_folders(
    workspace: &YaakWorkspace,
    folders: &BTreeMap<&str, &YaakFolder>,
    resources: &Resources,
) -> Result<(), YaakImportError> {
    for request in resources
        .http_requests
        .iter()
        .filter(|request| request.workspace_id == workspace.id)
    {
        if let Some(parent) = request.folder_id.as_deref()
            && !folders.contains_key(parent)
        {
            return Err(YaakImportError::Invalid(format!(
                "Yaak request '{}' references missing folder '{parent}'",
                request.id
            )));
        }
    }
    Ok(())
}

#[derive(Clone, Copy)]
enum SourceItem<'a> {
    Folder(&'a YaakFolder),
    Request(&'a YaakHttpRequest),
}

impl SourceItem<'_> {
    fn priority(&self) -> f64 {
        match self {
            Self::Folder(folder) => folder.sort_priority,
            Self::Request(request) => request.sort_priority,
        }
    }

    fn id(&self) -> &str {
        match self {
            Self::Folder(folder) => &folder.id,
            Self::Request(request) => &request.id,
        }
    }
}

fn convert_items(
    workspace: &YaakWorkspace,
    parent_id: Option<&str>,
    folders: &BTreeMap<&str, &YaakFolder>,
    resources: &Resources,
    diagnostics: &mut Vec<ImportDiagnostic>,
) -> Vec<CollectionItem> {
    let mut items = sorted_source_items(workspace, parent_id, folders, resources);
    sort_source_items(&mut items);
    items
        .into_iter()
        .map(|item| convert_source_item(workspace, item, folders, resources, diagnostics))
        .collect()
}

fn sorted_source_items<'a>(
    workspace: &YaakWorkspace,
    parent_id: Option<&str>,
    folders: &BTreeMap<&'a str, &'a YaakFolder>,
    resources: &'a Resources,
) -> Vec<SourceItem<'a>> {
    let folder_items = folders
        .values()
        .copied()
        .filter(|folder| folder.folder_id.as_deref() == parent_id)
        .map(SourceItem::Folder);
    let request_items = resources
        .http_requests
        .iter()
        .filter(|request| {
            request.workspace_id == workspace.id && request.folder_id.as_deref() == parent_id
        })
        .map(SourceItem::Request);
    folder_items.chain(request_items).collect()
}

fn sort_source_items(items: &mut [SourceItem<'_>]) {
    items.sort_by(|left, right| {
        left.priority()
            .total_cmp(&right.priority())
            .then_with(|| left.id().cmp(right.id()))
    });
}

fn convert_source_item(
    workspace: &YaakWorkspace,
    item: SourceItem<'_>,
    folders: &BTreeMap<&str, &YaakFolder>,
    resources: &Resources,
    diagnostics: &mut Vec<ImportDiagnostic>,
) -> CollectionItem {
    match item {
        SourceItem::Folder(folder) => {
            diagnose_folder(folder, diagnostics);
            CollectionItem::Folder(Folder {
                metadata: ItemMetadata {
                    name: nonempty(&folder.name),
                    sequence: Some(folder.sort_priority),
                },
                items: convert_items(workspace, Some(&folder.id), folders, resources, diagnostics),
            })
        }
        SourceItem::Request(request) => CollectionItem::HttpRequest(Box::new(convert_request(
            workspace,
            request,
            folders,
            diagnostics,
        ))),
    }
}

mod diagnostics;
mod request;

pub(super) use diagnostics::diagnose_extra_fields;
use diagnostics::{convert_templates, diagnose_folder, diagnose_workspace, lossy, nonempty};
use request::convert_request;

fn convert_environments(
    workspace: &YaakWorkspace,
    resources: &Resources,
    diagnostics: &mut Vec<ImportDiagnostic>,
) -> Result<Vec<Environment>, YaakImportError> {
    let selected = workspace_environments(resources, &workspace.id);
    let by_id = environments_by_id(&selected);
    let base_environment = single_base_environment(&selected, &workspace.id)?;
    let mut names = BTreeSet::new();
    let mut converted = Vec::new();
    for environment in selected {
        if let Some(env) = convert_environment(
            environment,
            &by_id,
            base_environment,
            &mut names,
            diagnostics,
        )? {
            converted.push(env);
        }
    }
    Ok(converted)
}

fn workspace_environments<'a>(
    resources: &'a Resources,
    workspace_id: &str,
) -> Vec<&'a YaakEnvironment> {
    resources
        .environments
        .iter()
        .filter(|environment| environment.workspace_id == workspace_id)
        .collect()
}

fn environments_by_id<'a>(
    selected: &[&'a YaakEnvironment],
) -> BTreeMap<&'a str, &'a YaakEnvironment> {
    selected
        .iter()
        .map(|environment| (environment.id.as_str(), *environment))
        .collect()
}

fn single_base_environment<'a>(
    selected: &[&'a YaakEnvironment],
    workspace_id: &str,
) -> Result<Option<&'a YaakEnvironment>, YaakImportError> {
    let mut base = selected
        .iter()
        .copied()
        .filter(|environment| environment.parent_model == "workspace");
    let base_environment = base.next();
    if base.next().is_some() {
        return Err(YaakImportError::Invalid(format!(
            "Yaak workspace '{workspace_id}' contains multiple global environments"
        )));
    }
    Ok(base_environment)
}

fn convert_environment<'a>(
    environment: &'a YaakEnvironment,
    by_id: &BTreeMap<&'a str, &'a YaakEnvironment>,
    base_environment: Option<&'a YaakEnvironment>,
    names: &mut BTreeSet<&'a str>,
    diagnostics: &mut Vec<ImportDiagnostic>,
) -> Result<Option<Environment>, YaakImportError> {
    diagnose_extra_fields(
        "environment",
        Some(&environment.id),
        &environment.extra,
        diagnostics,
    );
    if environment.parent_model == "folder" {
        diagnostics.push(lossy(
            "unsupported_environment_scope",
            "environment",
            Some(&environment.id),
            Some("parentModel"),
            "folder-scoped environments cannot be represented by OpenCollection",
        ));
        return Ok(None);
    }
    if !names.insert(environment.name.as_str()) {
        return Err(YaakImportError::Invalid(format!(
            "Yaak workspace contains duplicate environment name '{}'",
            environment.name
        )));
    }
    let extends = environment_extends(environment, by_id, base_environment)?;
    let variables = environment_variables(environment, diagnostics);
    Ok(Some(Environment {
        name: environment.name.clone(),
        color: environment.color.clone(),
        extends,
        dot_env_file_path: None,
        variables,
    }))
}

fn environment_extends<'a>(
    environment: &'a YaakEnvironment,
    by_id: &BTreeMap<&'a str, &'a YaakEnvironment>,
    base_environment: Option<&'a YaakEnvironment>,
) -> Result<Option<String>, YaakImportError> {
    if environment.parent_model == "workspace" {
        return Ok(None);
    }
    if let Some(parent_id) = environment.parent_id.as_deref() {
        let parent = by_id.get(parent_id).ok_or_else(|| {
            YaakImportError::Invalid(format!(
                "Yaak environment '{}' references missing parent '{parent_id}'",
                environment.id
            ))
        })?;
        return Ok(Some(parent.name.clone()));
    }
    Ok(base_environment.map(|environment| environment.name.clone()))
}

fn environment_variables(
    environment: &YaakEnvironment,
    diagnostics: &mut Vec<ImportDiagnostic>,
) -> Vec<EnvironmentVariable> {
    environment
        .variables
        .iter()
        .map(|variable| {
            diagnose_extra_fields(
                "environment_variable",
                variable.id.as_deref(),
                &variable.extra,
                diagnostics,
            );
            EnvironmentVariable::Plain(Variable {
                name: nonempty(&variable.name),
                value: Some(VariableValueSet::Single(VariableValue::String(
                    convert_templates(
                        &variable.value,
                        "environment",
                        &environment.id,
                        "variables.value",
                        diagnostics,
                    ),
                ))),
                disabled: !variable.enabled.unwrap_or(true),
            })
        })
        .collect()
}
