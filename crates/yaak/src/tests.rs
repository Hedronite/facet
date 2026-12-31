use std::{
    error::Error,
    fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

use probe_core::{
    AuthenticationKind, AuthenticationValue, Body, CollectionItem, EnvironmentVariable, Folder,
    HttpRequest, ImportDiagnosticSeverity, MultipartPartKind, MultipartValue, RawBody, RawBodyKind,
    RequestBody, VariableValue, VariableValueSet,
};
use serde_json::{Map, Value, json};

use crate::{
    ImportMode, ImportedYaakWorkspace, YaakImportError, YaakImportPreview, YaakSourceFormat,
    inspect_yaak_source,
};

static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

struct TempFile {
    path: PathBuf,
}

impl TempFile {
    fn new(label: &str, content: &str) -> Self {
        let path = temporary_path(label);
        fs::write(&path, content).unwrap();
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempFile {
    fn drop(&mut self) {
        drop(fs::remove_file(&self.path));
    }
}

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(label: &str) -> Self {
        let path = temporary_path(label);
        fs::create_dir_all(&path).unwrap();
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        drop(fs::remove_dir_all(&self.path));
    }
}

fn temporary_path(label: &str) -> PathBuf {
    let id = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!("probe-yaak-{}-{id}-{label}", std::process::id()))
}

fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/yaak")
        .join(name)
}

fn inspect_text(label: &str, content: &str) -> Result<YaakImportPreview, YaakImportError> {
    let file = TempFile::new(label, content);
    inspect_yaak_source(file.path())
}

fn inspect_value(label: &str, value: &Value) -> Result<YaakImportPreview, YaakImportError> {
    inspect_text(label, &value.to_string())
}

fn export(schema: i64, resources: Value) -> Value {
    let mut document = Map::new();
    document.insert("yaakSchema".to_owned(), json!(schema));
    document.insert("resources".to_owned(), resources);
    Value::Object(document)
}

fn workspace(id: &str, name: &str) -> Value {
    json!({"model": "workspace", "id": id, "name": name})
}

fn inspect_sync_files(
    label: &str,
    files: &[(&str, &str)],
) -> Result<YaakImportPreview, YaakImportError> {
    let root = TempDir::new(label);
    for (name, content) in files {
        fs::write(root.path().join(name), content).unwrap();
    }
    inspect_yaak_source(root.path())
}

fn convert_export(
    label: &str,
    value: &Value,
    workspace_id: Option<&str>,
    mode: ImportMode,
) -> Result<ImportedYaakWorkspace, YaakImportError> {
    inspect_value(label, value)?.convert(workspace_id, mode)
}

fn strict_export(value: &Value) -> ImportedYaakWorkspace {
    convert_export("strict", value, None, ImportMode::Strict).unwrap()
}

fn partial_export(value: &Value) -> ImportedYaakWorkspace {
    convert_export("partial", value, None, ImportMode::AllowPartial).unwrap()
}

fn has_diagnostic(imported: &ImportedYaakWorkspace, code: &str) -> bool {
    imported
        .diagnostics
        .iter()
        .any(|diagnostic| diagnostic.code == code)
}

fn as_folder(item: &CollectionItem) -> Option<&Folder> {
    match item {
        CollectionItem::Folder(folder) => Some(folder),
        _ => None,
    }
}

fn as_request(item: &CollectionItem) -> Option<&HttpRequest> {
    match item {
        CollectionItem::HttpRequest(request) => Some(request),
        _ => None,
    }
}

fn first_request(imported: &ImportedYaakWorkspace) -> &HttpRequest {
    let folder = imported
        .collection
        .items
        .first()
        .and_then(as_folder)
        .unwrap();
    folder.items.first().and_then(as_request).unwrap()
}

fn named_request<'a>(imported: &'a ImportedYaakWorkspace, name: &str) -> &'a HttpRequest {
    imported
        .collection
        .items
        .iter()
        .filter_map(as_request)
        .find(|request| request.metadata.name.as_deref() == Some(name))
        .unwrap()
}

fn top_level_requests(imported: &ImportedYaakWorkspace) -> Vec<&HttpRequest> {
    imported
        .collection
        .items
        .iter()
        .map(as_request)
        .collect::<Option<Vec<_>>>()
        .unwrap()
}

fn folder_requests(imported: &ImportedYaakWorkspace) -> Vec<&HttpRequest> {
    imported
        .collection
        .items
        .iter()
        .flat_map(|item| match item {
            CollectionItem::Folder(folder) => folder.items.as_slice(),
            _ => &[],
        })
        .filter_map(as_request)
        .collect()
}

fn raw_kind(imported: &ImportedYaakWorkspace, name: &str) -> Option<RawBodyKind> {
    match named_request(imported, name).body.as_ref()? {
        RequestBody::Single(Body::Raw(body)) => Some(body.kind.clone()),
        _ => None,
    }
}

fn raw_data<'a>(imported: &'a ImportedYaakWorkspace, name: &str) -> Option<&'a str> {
    match named_request(imported, name).body.as_ref()? {
        RequestBody::Single(Body::Raw(body)) => Some(body.data.as_str()),
        _ => None,
    }
}

fn auth_property<'a>(imported: &'a ImportedYaakWorkspace, name: &str) -> &'a AuthenticationValue {
    named_request(imported, "Request")
        .authentication
        .as_ref()
        .unwrap()
        .properties
        .get(name)
        .unwrap()
}

fn assert_invalid_export(label: &str, value: &Value) {
    let result = convert_export(label, value, None, ImportMode::Strict);
    assert!(
        matches!(result, Err(YaakImportError::Invalid(_))),
        "expected invalid export for {label}"
    );
}

#[test]
fn converts_export_http_hierarchy_and_environment() {
    let preview = inspect_yaak_source(fixture("export-v4.json")).unwrap();
    assert_eq!(preview.format(), YaakSourceFormat::ExportJson);
    assert_eq!(preview.format().as_str(), "yaak_export");
    assert_eq!(
        preview.workspaces(),
        [crate::YaakWorkspaceSummary {
            id: "wk_1".to_owned(),
            name: "Pets".to_owned()
        }]
    );
    let imported = preview.convert(None, ImportMode::Strict).unwrap();
    assert_eq!(imported.workspace.id, "wk_1");
    assert_eq!(imported.collection.metadata.name.as_deref(), Some("Pets"));
    assert_eq!(
        imported
            .collection
            .environments
            .first()
            .map(|environment| environment.name.as_str()),
        Some("Global Variables")
    );
    let request = first_request(&imported);
    assert_eq!(request.path_parameters.first().unwrap().name, "id");
    assert_eq!(request.query_parameters.first().unwrap().name, "page");
    assert_eq!(request.headers.first().unwrap().value, "{{TOKEN}}");
    assert_eq!(
        request.authentication.as_ref().unwrap().kind,
        AuthenticationKind::Bearer
    );
    let Some(RequestBody::Single(Body::Raw(body))) = &request.body else {
        return;
    };
    assert!(body.data.contains("{{TOKEN}}"));
}

#[test]
fn converts_directory_sync_fixture() {
    let preview = inspect_yaak_source(fixture("sync")).unwrap();
    assert_eq!(preview.format(), YaakSourceFormat::SyncDirectory);
    assert_eq!(preview.format().as_str(), "yaak_sync");
    let imported = preview.convert(None, ImportMode::Strict).unwrap();
    assert_eq!(
        imported.collection.metadata.name.as_deref(),
        Some("Sync Pets")
    );
    assert_eq!(
        imported.collection.metadata.summary.as_deref(),
        Some("Imported from Yaak Directory Sync")
    );
    assert_eq!(imported.collection.environments.len(), 1);
    assert_eq!(imported.collection.items.len(), 1);
}

#[test]
fn accepts_every_supported_export_schema() {
    for schema in 1..=4 {
        let value = export(
            schema,
            json!({"workspaces": [workspace(&format!("wk_{schema}"), &format!("Schema {schema}"))]}),
        );
        let imported = strict_export(&value);
        assert_eq!(
            imported.collection.metadata.name.as_deref(),
            Some(format!("Schema {schema}").as_str())
        );
    }
}

#[test]
fn strict_mode_rejects_lossy_resources_and_partial_reports_them() {
    let value = export(
        4,
        json!({
            "workspaces": [workspace("wk_1", "Mixed")],
            "grpcRequests": [{"model": "grpc_request", "id": "gr_1", "workspaceId": "wk_1"}]
        }),
    );
    let preview = inspect_value("lossy", &value).unwrap();
    assert!(matches!(
        preview.convert(None, ImportMode::Strict),
        Err(YaakImportError::Unsupported(_))
    ));
    let imported = preview.convert(None, ImportMode::AllowPartial).unwrap();
    assert!(imported.partial);
    assert!(has_diagnostic(&imported, "unsupported_resource"));
    assert!(imported.diagnostics.iter().any(|diagnostic| {
        diagnostic.severity == ImportDiagnosticSeverity::Lossy
            && diagnostic.resource_id.as_deref() == Some("gr_1")
    }));
}

#[test]
fn import_error_display_diagnostics_and_source_cover_variants() {
    let invalid = YaakImportError::Invalid("bad".to_owned());
    assert_eq!(invalid.to_string(), "bad");
    assert!(invalid.diagnostics().is_none());
    assert!(Error::source(&invalid).is_none());
    let io = YaakImportError::Io {
        path: PathBuf::from("missing.json"),
        source: std::io::Error::new(std::io::ErrorKind::NotFound, "gone"),
    };
    assert!(io.to_string().contains("cannot read missing.json"));
    assert!(Error::source(&io).is_some());
    let summary = crate::YaakWorkspaceSummary {
        id: "wk".to_owned(),
        name: "Work".to_owned(),
    };
    let selection = YaakImportError::WorkspaceSelectionRequired(vec![summary]);
    assert!(selection.to_string().contains("1 workspaces"));
    assert!(Error::source(&selection).is_none());
    assert!(
        YaakImportError::WorkspaceNotFound("wk".to_owned())
            .to_string()
            .contains("wk")
    );
    let diagnostic = probe_core::lossy_import_diagnostic("code", "item", None, None, "msg");
    let unsupported = YaakImportError::Unsupported(vec![diagnostic]);
    assert!(unsupported.diagnostics().is_some());
    assert!(unsupported.to_string().contains("1 item(s)"));
}

#[test]
fn inspect_errors_cover_io_invalid_json_schema_and_missing_resources() {
    let missing = temporary_path("missing.json");
    assert!(matches!(
        inspect_yaak_source(&missing),
        Err(YaakImportError::Io { .. })
    ));
    assert!(matches!(
        inspect_text("bad-json", "{"),
        Err(YaakImportError::Invalid(_))
    ));
    for schema in [0, 5] {
        let value = export(schema, json!({"workspaces": []}));
        let error = inspect_value("schema", &value).unwrap_err();
        assert!(matches!(
            error,
            YaakImportError::Invalid(message)
                if message == format!(
                    "unsupported Yaak export schema {schema}; supported schemas are 1 through 4"
                )
        ));
    }
    let empty = export(4, json!({}));
    assert!(matches!(
        inspect_value("empty", &empty).unwrap_err(),
        YaakImportError::Invalid(_)
    ));
    let invalid_sync = inspect_sync_files("empty-dir", &[]).unwrap_err();
    assert!(matches!(invalid_sync, YaakImportError::Invalid(_)));
}

#[test]
fn export_extra_fields_are_reported_as_unknown_fields() {
    let value = json!({
        "yaakSchema": 4,
        "exportExtra": 1,
        "resources": {
            "resourcesExtra": true,
            "workspaces": [workspace("wk_1", "Extras")]
        }
    });
    let imported = partial_export(&value);
    let fields: Vec<_> = imported
        .diagnostics
        .iter()
        .filter(|diagnostic| diagnostic.code == "unknown_field")
        .filter_map(|diagnostic| diagnostic.field.as_deref())
        .collect();
    assert!(fields.contains(&"exportExtra"));
    assert!(fields.contains(&"resourcesExtra"));
}

#[test]
fn legacy_requests_and_generated_workspace_environment_convert() {
    let value = json!({
        "yaakSchema": 4,
        "resources": {
            "workspaces": [{
                "model": "workspace", "id": "wk_1", "name": "Legacy",
                "variables": [{"name": "TOKEN", "value": "abc", "enabled": false, "extra": 1}]
            }],
            "environments": [{
                "model": "environment", "id": "ev_child", "workspaceId": "wk_1",
                "name": "Child", "parentModel": "environment"
            }],
            "requests": [{
                "model": "http_request", "id": "rq_1", "workspaceId": "wk_1",
                "name": "Old", "method": "GET", "url": "https://example.com"
            }]
        }
    });
    let imported = partial_export(&value);
    assert_eq!(imported.collection.items.len(), 1);
    let environment = imported
        .collection
        .environments
        .iter()
        .find(|environment| environment.name == "Global Variables")
        .unwrap();
    assert_eq!(environment.extends, None);
    let variable = match environment.variables.first().unwrap() {
        EnvironmentVariable::Plain(variable) => variable,
        _ => return,
    };
    assert_eq!(variable.name.as_deref(), Some("TOKEN"));
    assert!(variable.disabled);
    assert_eq!(
        variable.value,
        Some(VariableValueSet::Single(VariableValue::String(
            "abc".to_owned()
        )))
    );
    assert!(has_diagnostic(&imported, "unknown_field"));
}

#[test]
fn generated_workspace_environment_is_base_for_child_environment() {
    let value = export(
        4,
        json!({
            "workspaces": [{
                "model": "workspace", "id": "wk_1", "name": "Legacy",
                "variables": [{"name": "TOKEN", "value": "abc"}]
            }],
            "environments": [{
                "model": "environment", "id": "ev_child", "workspaceId": "wk_1",
                "name": "Child", "parentModel": "environment"
            }]
        }),
    );
    let imported = strict_export(&value);
    let child = imported
        .collection
        .environments
        .iter()
        .find(|environment| environment.name == "Child")
        .unwrap();
    assert_eq!(child.extends.as_deref(), Some("Global Variables"));
}
#[test]
fn sync_directory_covers_models_ignored_entries_and_errors() {
    let preview = inspect_sync_files(
        "sync-models",
        &[
            ("yaak.wk_1.YAML", "model: workspace\nid: wk_1\nname: Sync\n"),
            ("yaak.ev_1.yaml", "model: environment\nid: ev_1\nworkspaceId: wk_1\nname: Env\nparentModel: workspace\n"),
            ("yaak.fl_1.yml", "model: folder\nid: fl_1\nworkspaceId: wk_1\nname: Folder\n"),
            ("yaak.rq_1.json", "{\"model\":\"http_request\",\"id\":\"rq_1\",\"workspaceId\":\"wk_1\",\"name\":\"Req\",\"method\":\"GET\",\"url\":\"https://example.com\"}"),
            ("yaak.gr_1.yaml", "model: grpc_request\nid: gr_1\nworkspaceId: wk_1\n"),
            ("yaak.ws_1.yaml", "model: websocket_request\nid: ws_1\nworkspaceId: wk_1\n"),
            ("yaak.sse_1.yaml", "model: sse_request\nid: sse_1\nworkspaceId: wk_1\n"),
            ("ignored.txt", "model: workspace\nid: bad\nname: Ignored\n"),
            ("yaak.nomodel.yaml", "id: no_model\nname: Skip\n"),
        ],
    )
    .unwrap();
    let imported = preview.convert(None, ImportMode::AllowPartial).unwrap();
    assert!(imported.partial);
    let codes: Vec<_> = imported
        .diagnostics
        .iter()
        .map(|diagnostic| diagnostic.resource_type.as_str())
        .collect();
    assert!(codes.contains(&"grpc_request"));
    assert!(codes.contains(&"websocket_request"));
    assert!(codes.contains(&"sse_request"));
    assert!(imported.diagnostics.iter().any(|diagnostic| {
        diagnostic.resource_type == "grpc_request" && diagnostic.message.contains("gRPC requests")
    }));
    assert!(imported.diagnostics.iter().any(|diagnostic| {
        diagnostic.resource_type == "websocket_request"
            && diagnostic.message.contains("WebSocket requests")
    }));
}

#[test]
fn sync_directory_covers_nested_directory_and_errors() {
    let root = TempDir::new("sync-errors");
    fs::create_dir(root.path().join("nested")).unwrap();
    fs::write(
        root.path().join("yaak.wk_1.yaml"),
        "model: workspace\nid: wk_1\nname: Sync\n",
    )
    .unwrap();
    let preview = inspect_yaak_source(root.path()).unwrap();
    assert_eq!(preview.format(), YaakSourceFormat::SyncDirectory);
    let missing_id =
        inspect_sync_files("missing-id", &[("yaak.x.yaml", "model: folder\n")]).unwrap_err();
    assert!(
        missing_id.to_string().contains("missing id"),
        "{missing_id}"
    );
    assert!(matches!(
        inspect_sync_files("bad-yaml", &[("yaak.x.yaml", "[")]),
        Err(YaakImportError::Invalid(_))
    ));
    assert!(matches!(
        inspect_sync_files("bad-json", &[("yaak.x.json", "{")]),
        Err(YaakImportError::Invalid(_))
    ));
    assert!(matches!(
        inspect_sync_files(
            "bad-model",
            &[("yaak.wk.yaml", "model: workspace\nid: 7\n")]
        ),
        Err(YaakImportError::Invalid(_))
    ));
    assert!(matches!(
        inspect_sync_files(
            "bad-shape",
            &[("yaak.wk.yaml", "model: workspace\nid: wk\nname: 7\n")]
        ),
        Err(YaakImportError::Invalid(_))
    ));
}

#[test]
fn workspace_selection_covers_multiple_missing_and_explicit_ids() {
    let value = export(
        4,
        json!({
            "workspaces": [workspace("wk_1", "One"), workspace("wk_2", "Two")],
            "folders": [
                {"model": "folder", "id": "fl_1", "workspaceId": "wk_1", "name": "One folder", "sortPriority": 0},
                {"model": "folder", "id": "fl_2", "workspaceId": "wk_2", "name": "Two folder", "sortPriority": 0}
            ]
        }),
    );
    let preview = inspect_value("selection", &value).unwrap();
    assert_eq!(preview.workspaces().len(), 2);
    let error = preview.convert(None, ImportMode::Strict).unwrap_err();
    assert!(matches!(
        error,
        YaakImportError::WorkspaceSelectionRequired(workspaces) if workspaces.len() == 2
    ));
    assert!(matches!(
        preview.convert(Some("missing"), ImportMode::Strict),
        Err(YaakImportError::WorkspaceNotFound(id)) if id == "missing"
    ));
    let imported = preview.convert(Some("wk_2"), ImportMode::Strict).unwrap();
    assert_eq!(imported.workspace.name, "Two");
    let folder = imported
        .collection
        .items
        .first()
        .and_then(as_folder)
        .unwrap();
    assert_eq!(folder.metadata.name.as_deref(), Some("Two folder"));
}

#[test]
fn folder_graph_validation_covers_missing_cycle_and_request_folder() {
    let missing_parent = export(
        4,
        json!({
            "workspaces": [workspace("wk_1", "Folders")],
            "folders": [{"model": "folder", "id": "fl_1", "workspaceId": "wk_1", "name": "F", "folderId": "missing"}]
        }),
    );
    assert_invalid_export("missing-parent", &missing_parent);
    let cycle = export(
        4,
        json!({
            "workspaces": [workspace("wk_1", "Folders")],
            "folders": [
                {"model": "folder", "id": "fl_1", "workspaceId": "wk_1", "name": "A", "folderId": "fl_2"},
                {"model": "folder", "id": "fl_2", "workspaceId": "wk_1", "name": "B", "folderId": "fl_1"}
            ]
        }),
    );
    assert_invalid_export("cycle", &cycle);
    let missing_folder = export(
        4,
        json!({
            "workspaces": [workspace("wk_1", "Folders")],
            "httpRequests": [{"model": "http_request", "id": "rq_1", "workspaceId": "wk_1", "folderId": "missing", "name": "R", "method": "GET", "url": "https://example.com"}]
        }),
    );
    assert_invalid_export("missing-request-folder", &missing_folder);
}

#[test]
fn items_sort_by_priority_then_id_and_preserve_nested_folders() {
    let value = export(
        4,
        json!({
            "workspaces": [workspace("wk_1", "Sorted")],
            "folders": [
                {"model": "folder", "id": "fl_b", "workspaceId": "wk_1", "name": "Beta", "sortPriority": 1},
                {"model": "folder", "id": "fl_a", "workspaceId": "wk_1", "name": "Alpha", "sortPriority": 1},
                {"model": "folder", "id": "fl_c", "workspaceId": "wk_1", "name": "Child", "folderId": "fl_a", "sortPriority": 0}
            ],
            "httpRequests": [
                {"model": "http_request", "id": "rq_b", "workspaceId": "wk_1", "name": "ZB", "method": "GET", "url": "https://example.com", "sortPriority": 1},
                {"model": "http_request", "id": "rq_a", "workspaceId": "wk_1", "name": "ZA", "method": "GET", "url": "https://example.com", "sortPriority": 1},
                {"model": "http_request", "id": "rq_z0", "workspaceId": "wk_1", "name": "First", "method": "GET", "url": "https://example.com", "sortPriority": 0}
            ]
        }),
    );
    let imported = strict_export(&value);
    let names = imported
        .collection
        .items
        .iter()
        .map(|item| match item {
            CollectionItem::Folder(folder) => folder.metadata.name.clone().unwrap(),
            CollectionItem::HttpRequest(request) => request.metadata.name.clone().unwrap(),
            _ => String::new(),
        })
        .collect::<Vec<_>>();
    assert_eq!(names, ["First", "Alpha", "Beta", "ZA", "ZB"]);
    let alpha = imported
        .collection
        .items
        .iter()
        .filter_map(as_folder)
        .find(|folder| folder.metadata.name.as_deref() == Some("Alpha"))
        .unwrap();
    assert_eq!(alpha.items.len(), 1);
    let child = alpha.items.first().and_then(as_folder).unwrap();
    assert_eq!(child.metadata.name.as_deref(), Some("Child"));
}

#[test]
fn workspace_and_folder_diagnostics_are_emitted() {
    let value = export(
        4,
        json!({
            "workspaces": [{
                "model": "workspace",
                "id": "wk_1",
                "name": "Diag",
                "encryptionKeyChallenge": "secret",
                "settingDnsOverrides": [{"host": "example.com"}],
                "workspaceExtra": 1
            }],
            "folders": [
                {"model": "folder", "id": "fl_1", "workspaceId": "wk_1", "name": "F", "description": "desc", "folderExtra": true},
                {"model": "folder", "id": "fl_2", "workspaceId": "wk_1", "name": "E", "description": " "}
            ],
            "httpRequests": [{
                "model": "http_request", "id": "rq_1", "workspaceId": "wk_1", "folderId": "fl_1",
                "name": "R", "method": "GET", "url": "https://example.com", "description": "req", "requestExtra": 1
            }]
        }),
    );
    let imported = partial_export(&value);
    assert!(has_diagnostic(&imported, "unknown_field"));
    assert!(has_diagnostic(&imported, "unsupported_field"));
    assert!(has_diagnostic(&imported, "unsupported_setting"));
    assert!(
        imported
            .diagnostics
            .iter()
            .filter(|d| d.code == "unknown_field")
            .count()
            >= 3
    );
}

#[test]
fn environment_conversion_covers_parents_scopes_and_errors() {
    let valid = export(
        4,
        json!({
            "workspaces": [workspace("wk_1", "Envs")],
            "environments": [
                {"model": "environment", "id": "ev_base", "workspaceId": "wk_1", "name": "Base", "parentModel": "workspace", "color": "#fff", "extra": 1},
                {"model": "environment", "id": "ev_child", "workspaceId": "wk_1", "name": "Child", "parentModel": "environment", "parentId": "ev_base"},
                {"model": "environment", "id": "ev_default", "workspaceId": "wk_1", "name": "Default", "parentModel": "environment"},
                {"model": "environment", "id": "ev_folder", "workspaceId": "wk_1", "name": "Folder scoped", "parentModel": "folder"}
            ]
        }),
    );
    let imported = partial_export(&valid);
    assert_eq!(imported.collection.environments.len(), 3);
    let environments = &imported.collection.environments;
    assert_eq!(environments.first().unwrap().color.as_deref(), Some("#fff"));
    assert_eq!(
        environments.get(1).unwrap().extends.as_deref(),
        Some("Base")
    );
    assert_eq!(
        environments.get(2).unwrap().extends.as_deref(),
        Some("Base")
    );
    assert!(has_diagnostic(&imported, "unsupported_environment_scope"));
    assert!(has_diagnostic(&imported, "unknown_field"));
}

#[test]
fn environment_conversion_rejects_invalid_graphs() {
    let multiple_bases = export(
        4,
        json!({
            "workspaces": [workspace("wk_1", "Envs")],
            "environments": [
                {"model": "environment", "id": "ev_a", "workspaceId": "wk_1", "name": "A", "parentModel": "workspace"},
                {"model": "environment", "id": "ev_b", "workspaceId": "wk_1", "name": "B", "parentModel": "workspace"}
            ]
        }),
    );
    assert_invalid_export("multiple-base", &multiple_bases);
    let duplicate = export(
        4,
        json!({
            "workspaces": [workspace("wk_1", "Envs")],
            "environments": [
                {"model": "environment", "id": "ev_a", "workspaceId": "wk_1", "name": "Same", "parentModel": "workspace"},
                {"model": "environment", "id": "ev_b", "workspaceId": "wk_1", "name": "Same", "parentModel": "workspace"}
            ]
        }),
    );
    assert_invalid_export("duplicate-env", &duplicate);
    let missing_parent = export(
        4,
        json!({
            "workspaces": [workspace("wk_1", "Envs")],
            "environments": [{"model": "environment", "id": "ev_a", "workspaceId": "wk_1", "name": "A", "parentModel": "environment", "parentId": "missing"}]
        }),
    );
    assert_invalid_export("missing-env-parent", &missing_parent);
}

#[test]
fn environment_parent_models_normalize_from_base_flag() {
    let value = export(
        4,
        json!({
            "workspaces": [workspace("wk_1", "Envs")],
            "environments": [
                {"model": "environment", "id": "ev_a", "workspaceId": "wk_1", "name": "Base", "base": true},
                {"model": "environment", "id": "ev_b", "workspaceId": "wk_1", "name": "Child", "base": false}
            ]
        }),
    );
    let imported = strict_export(&value);
    let environments = &imported.collection.environments;
    assert_eq!(environments.len(), 2);
    assert_eq!(environments.first().unwrap().extends, None);
    assert_eq!(
        environments.get(1).unwrap().extends.as_deref(),
        Some("Base")
    );
}

#[test]
fn environment_variables_convert_templates_and_defaults() {
    let value = export(
        4,
        json!({
            "workspaces": [workspace("wk_1", "Vars")],
            "environments": [{
                "model": "environment", "id": "ev_1", "workspaceId": "wk_1", "name": "Vars", "parentModel": "workspace",
                "variables": [
                    {"name": "", "value": "${[TOKEN]}", "enabled": true, "extra": 1},
                    {"name": "D", "value": "${[env.MISSING]}", "enabled": false},
                    {"name": "B", "value": "${[bad()]}"}
                ]
            }]
        }),
    );
    let imported = partial_export(&value);
    let environment = imported.collection.environments.first().unwrap();
    assert_eq!(environment.variables.len(), 3);
    let variable = match environment.variables.first().unwrap() {
        EnvironmentVariable::Plain(variable) => variable,
        _ => return,
    };
    assert_eq!(variable.name, None);
    assert_eq!(
        variable.value,
        Some(VariableValueSet::Single(VariableValue::String(
            "{{TOKEN}}".to_owned()
        )))
    );
    let second = match environment.variables.get(1).unwrap() {
        EnvironmentVariable::Plain(variable) => variable,
        _ => return,
    };
    assert!(second.disabled);
    assert_eq!(
        second.value,
        Some(VariableValueSet::Single(VariableValue::String(
            "{{MISSING}}".to_owned()
        )))
    );
    assert!(has_diagnostic(&imported, "unsupported_template"));
}

#[test]
fn templates_convert_simple_and_preserve_unsupported_expressions() {
    let value = export(
        4,
        json!({
            "workspaces": [workspace("wk_1", "Templates")],
            "httpRequests": [{
                "model": "http_request", "id": "rq_1", "workspaceId": "wk_1",
                "name": "R", "method": "GET",
                "url": "${[env.TOKEN]}/a/${[TOKEN]}/b/${[env.FOO.BAR]}/c/${[foo.bar]}/d/${[bad()]}/e/${[ spaced ]}/g/${[]}/f/${[unterminated"
            }]
        }),
    );
    let imported = partial_export(&value);
    let request = imported
        .collection
        .items
        .first()
        .and_then(as_request)
        .unwrap();
    assert_eq!(
        request.url.as_deref(),
        Some(
            "{{TOKEN}}/a/{{TOKEN}}/b/{{FOO.BAR}}/c/${[foo.bar]}/d/${[bad()]}/e/{{spaced}}/g/${[]}/f/${[unterminated"
        )
    );
    let template_diagnostics = imported
        .diagnostics
        .iter()
        .filter(|diagnostic| diagnostic.code == "unsupported_template")
        .count();
    assert_eq!(template_diagnostics, 4);
}

#[test]
fn headers_inherit_and_override_case_insensitively() {
    let value = export(
        4,
        json!({
            "workspaces": [{
                "model": "workspace", "id": "wk_1", "name": "Headers",
                "headers": [{"name": "X-Base", "value": "base"}, {"name": "X-Disabled", "value": "off", "enabled": false}]
            }],
            "folders": [{
                "model": "folder", "id": "fl_1", "workspaceId": "wk_1", "name": "F",
                "headers": [{"name": "x-base", "value": "folder"}, {"name": "X-Folder", "value": "${[TOKEN]}"}]
            }],
            "httpRequests": [{
                "model": "http_request", "id": "rq_1", "workspaceId": "wk_1", "folderId": "fl_1",
                "name": "R", "method": "GET", "url": "https://example.com",
                "headers": [{"name": "X-Folder", "value": "request", "enabled": true}]
            }]
        }),
    );
    let imported = strict_export(&value);
    let request = first_request(&imported);
    let headers = request
        .headers
        .iter()
        .map(|header| (header.name.as_str(), header.value.as_str(), header.disabled))
        .collect::<Vec<_>>();
    assert_eq!(
        headers,
        [
            ("x-base", "folder", false),
            ("X-Disabled", "off", true),
            ("X-Folder", "request", false)
        ]
    );
}

#[test]
fn headers_cover_templates_and_extra_fields() {
    let value = export(
        4,
        json!({
            "workspaces": [workspace("wk_1", "Headers")],
            "httpRequests": [{
                "model": "http_request", "id": "rq_1", "workspaceId": "wk_1",
                "name": "R", "method": "GET", "url": "https://example.com",
                "headers": [{"name": "${[env.NAME]}", "value": "${[env.LAST]}", "extra": 1}]
            }]
        }),
    );
    let imported = partial_export(&value);
    let request = named_request(&imported, "R");
    assert_eq!(request.headers.first().unwrap().name, "{{NAME}}");
    assert_eq!(request.headers.first().unwrap().value, "{{LAST}}");
    assert!(has_diagnostic(&imported, "unknown_field"));
}

#[test]
fn url_parameters_split_path_and_query_and_disable() {
    let value = export(
        4,
        json!({
            "workspaces": [workspace("wk_1", "Params")],
            "httpRequests": [{
                "model": "http_request", "id": "rq_1", "workspaceId": "wk_1",
                "name": "R", "method": "GET", "url": "https://example.com/:id",
                "urlParameters": [
                    {"name": ":id", "value": "${[ID]}", "enabled": false, "extra": 1},
                    {"name": "page", "value": "1"},
                    {"name": ":other", "value": "2", "enabled": true}
                ]
            }]
        }),
    );
    let imported = partial_export(&value);
    let request = imported
        .collection
        .items
        .first()
        .and_then(as_request)
        .unwrap();
    assert_eq!(
        request
            .path_parameters
            .iter()
            .map(|parameter| parameter.name.as_str())
            .collect::<Vec<_>>(),
        ["id", "other"]
    );
    assert!(request.path_parameters.first().unwrap().disabled);
    assert_eq!(request.query_parameters.first().unwrap().name, "page");
    assert_eq!(request.query_parameters.first().unwrap().value, "1");
    assert!(has_diagnostic(&imported, "unknown_field"));
}

fn authentication_request(index: usize, kind: &str) -> Value {
    json!({
        "model": "http_request", "id": format!("rq_{index}"), "workspaceId": "wk_1",
        "name": "R", "method": "GET", "url": "https://example.com",
        "authenticationType": kind, "authentication": {}
    })
}

#[test]
fn authentication_schemes_and_warnings_cover_builtin_table() {
    let kinds = [
        "awsv4", "basic", "bearer", "digest", "ntlm", "apikey", "oauth1", "oauth2",
    ];
    let requests = kinds
        .iter()
        .enumerate()
        .map(|(index, kind)| authentication_request(index, kind))
        .collect::<Vec<_>>();
    let value = export(
        4,
        json!({"workspaces": [workspace("wk_1", "Auth")], "httpRequests": requests}),
    );
    let imported = partial_export(&value);
    let actual = top_level_requests(&imported)
        .into_iter()
        .map(|request| request.authentication.as_ref().unwrap().kind.clone())
        .collect::<Vec<_>>();
    assert_eq!(
        actual,
        [
            AuthenticationKind::AwsV4,
            AuthenticationKind::Basic,
            AuthenticationKind::Bearer,
            AuthenticationKind::Digest,
            AuthenticationKind::Ntlm,
            AuthenticationKind::ApiKey,
            AuthenticationKind::OAuth1,
            AuthenticationKind::OAuth2
        ]
    );
    assert!(has_diagnostic(&imported, "execution_unsupported"));
}

#[test]
fn authentication_inheritance_covers_none_unknown_and_overrides() {
    let value = export(
        4,
        json!({
            "workspaces": [{
                "model": "workspace", "id": "wk_1", "name": "Auth",
                "authenticationType": "bearer", "authentication": {"token": "ws"}
            }],
            "folders": [
                {"model": "folder", "id": "fl_1", "workspaceId": "wk_1", "name": "F", "authenticationType": "basic", "authentication": {"username": "u"}},
                {"model": "folder", "id": "fl_2", "workspaceId": "wk_1", "name": "Inherit"}
            ],
            "httpRequests": [
                {"model": "http_request", "id": "rq_1", "workspaceId": "wk_1", "folderId": "fl_1", "name": "R1", "method": "GET", "url": "https://example.com"},
                {"model": "http_request", "id": "rq_2", "workspaceId": "wk_1", "folderId": "fl_2", "name": "R2", "method": "GET", "url": "https://example.com", "authenticationType": "none"},
                {"model": "http_request", "id": "rq_3", "workspaceId": "wk_1", "folderId": "fl_2", "name": "R3", "method": "GET", "url": "https://example.com", "authenticationType": "mystery", "authentication": {}}
            ]
        }),
    );
    let imported = partial_export(&value);
    let requests = folder_requests(&imported);
    assert_eq!(requests.len(), 3);
    assert_eq!(
        requests
            .first()
            .unwrap()
            .authentication
            .as_ref()
            .unwrap()
            .kind,
        AuthenticationKind::Basic
    );
    assert!(requests.get(1).unwrap().authentication.is_none());
    assert!(requests.get(2).unwrap().authentication.is_none());
    assert!(has_diagnostic(&imported, "unsupported_authentication"));
}

#[test]
fn authentication_property_values_cover_all_json_shapes() {
    let mut properties = Map::new();
    properties.insert("null".to_owned(), Value::Null);
    properties.insert("bool".to_owned(), json!(true));
    properties.insert("number".to_owned(), json!(3));
    properties.insert("text".to_owned(), json!("${[env.TOKEN]}"));
    properties.insert("list".to_owned(), json!([null, false, 2, "x", {"n": 1}]));
    properties.insert("object".to_owned(), json!({"child": [1, 2]}));
    let value = export(
        4,
        json!({
            "workspaces": [{
                "model": "workspace", "id": "wk_1", "name": "Auth",
                "authenticationType": "basic", "authentication": properties
            }],
            "httpRequests": [{"model": "http_request", "id": "rq_1", "workspaceId": "wk_1", "name": "Request", "method": "GET", "url": "https://example.com"}]
        }),
    );
    let imported = strict_export(&value);
    for (key, expected) in [
        ("null", AuthenticationValue::Null),
        ("bool", AuthenticationValue::Boolean(true)),
        ("number", AuthenticationValue::Number("3".to_owned())),
        ("text", AuthenticationValue::String("{{TOKEN}}".to_owned())),
    ] {
        assert_eq!(auth_property(&imported, key), &expected);
    }
    assert!(matches!(
        auth_property(&imported, "list"),
        AuthenticationValue::Sequence(_)
    ));
    assert!(matches!(
        auth_property(&imported, "object"),
        AuthenticationValue::Object(_)
    ));
}

#[test]
fn settings_inherit_override_and_diagnose() {
    let value = export(
        4,
        json!({
            "workspaces": [{
                "model": "workspace", "id": "wk_1", "name": "Settings",
                "settingRequestTimeout": 2500, "settingFollowRedirects": false,
                "settingValidateCertificates": true, "settingSendCookies": true, "settingStoreCookies": true
            }],
            "folders": [{
                "model": "folder", "id": "fl_1", "workspaceId": "wk_1", "name": "F",
                "settingRequestTimeout": {"enabled": true, "value": 3000},
                "settingFollowRedirects": {"enabled": false, "value": true},
                "settingValidateCertificates": {"enabled": true, "value": false},
                "settingSendCookies": {"enabled": true, "value": false},
                "settingStoreCookies": {"enabled": true, "value": false}
            }],
            "httpRequests": [{
                "model": "http_request", "id": "rq_1", "workspaceId": "wk_1", "folderId": "fl_1",
                "name": "R", "method": "GET", "url": "https://example.com",
                "settingRequestTimeout": {"enabled": true, "value": 4000},
                "settingSendCookies": {"enabled": false, "value": true}
            }]
        }),
    );
    let imported = partial_export(&value);
    let request = first_request(&imported);
    assert_eq!(
        request.settings.timeout,
        Some(std::time::Duration::from_millis(4000))
    );
    assert_eq!(request.settings.follow_redirects, Some(false));
    assert!(has_diagnostic(&imported, "unsupported_setting"));
}

#[test]
fn settings_defaults_and_negative_timeout_are_safe() {
    let value = export(
        4,
        json!({
            "workspaces": [{
                "model": "workspace", "id": "wk_1", "name": "Settings",
                "settingRequestTimeout": -5
            }],
            "httpRequests": [{
                "model": "http_request", "id": "rq_1", "workspaceId": "wk_1",
                "name": "R", "method": "GET", "url": "https://example.com",
                "settingValidateCertificates": {"enabled": false, "value": false},
                "settingStoreCookies": {"enabled": true, "value": false}
            }]
        }),
    );
    let imported = partial_export(&value);
    let request = imported
        .collection
        .items
        .first()
        .and_then(as_request)
        .unwrap();
    assert_eq!(request.settings.timeout, None);
    assert_eq!(request.settings.follow_redirects, Some(true));
    assert!(has_diagnostic(&imported, "unsupported_setting"));
}

fn body_request(id: &str, name: &str, body_type: &str, text: &str) -> Value {
    json!({
        "model": "http_request", "id": id, "workspaceId": "wk_1", "name": name,
        "method": "POST", "url": "https://example.com",
        "bodyType": body_type, "body": {"text": text}
    })
}

#[test]
fn request_bodies_cover_raw_and_structured_modes() {
    let requests = [
        body_request("rq_json", "J", "application/json", "${[TOKEN]}"),
        body_request("rq_gql", "G", "graphql", "{}"),
        body_request("rq_xml", "X", "application/xml", "<x/>"),
        body_request("rq_txml", "X2", "text/xml", "<y/>"),
        body_request("rq_sparql", "S", "application/sparql-query", "SELECT"),
        body_request("rq_text", "T", "text/plain", "t"),
        body_request("rq_other", "O", "other", ""),
    ];
    let value = export(
        4,
        json!({"workspaces": [workspace("wk_1", "Bodies")], "httpRequests": requests}),
    );
    let imported = strict_export(&value);
    assert_eq!(raw_kind(&imported, "J"), Some(RawBodyKind::Json));
    assert_eq!(raw_data(&imported, "J"), Some("{{TOKEN}}"));
    assert_eq!(raw_kind(&imported, "G"), Some(RawBodyKind::Json));
    assert_eq!(raw_kind(&imported, "X"), Some(RawBodyKind::Xml));
    assert_eq!(raw_kind(&imported, "X2"), Some(RawBodyKind::Xml));
    assert_eq!(raw_kind(&imported, "S"), Some(RawBodyKind::Sparql));
    assert_eq!(raw_kind(&imported, "T"), Some(RawBodyKind::Text));
    assert_eq!(raw_kind(&imported, "O"), Some(RawBodyKind::Text));
    assert_eq!(raw_data(&imported, "O"), Some(""));
}

#[test]
fn request_bodies_cover_forms() {
    let value = export(
        4,
        json!({
            "workspaces": [workspace("wk_1", "Bodies")],
            "httpRequests": [
                {"model": "http_request", "id": "rq_form", "workspaceId": "wk_1", "name": "Form", "method": "POST", "url": "https://example.com",
                 "bodyType": "application/x-www-form-urlencoded",
                 "body": {"form": [{"name": "a", "value": "${[V]}", "enabled": false}, {"name": "b"}]}},
                {"model": "http_request", "id": "rq_badform", "workspaceId": "wk_1", "name": "Bad", "method": "POST", "url": "https://example.com",
                 "bodyType": "application/x-www-form-urlencoded", "body": {"form": "invalid"}}
            ]
        }),
    );
    let imported = partial_export(&value);
    let form = named_request(&imported, "Form").body.as_ref().unwrap();
    if let RequestBody::Single(Body::FormUrlEncoded(fields)) = form {
        assert_eq!(fields.len(), 2);
        assert_eq!(fields.first().unwrap().value, "{{V}}");
        assert!(fields.first().unwrap().disabled);
        assert_eq!(fields.get(1).unwrap().value, "");
    }
    assert!(matches!(
        named_request(&imported, "Bad").body.as_ref(),
        Some(RequestBody::Single(Body::FormUrlEncoded(_)))
    ));
}

#[test]
fn request_bodies_cover_multipart() {
    let value = export(
        4,
        json!({
            "workspaces": [workspace("wk_1", "Bodies")],
            "httpRequests": [{
                "model": "http_request", "id": "rq_multi", "workspaceId": "wk_1", "name": "Multi",
                "method": "POST", "url": "https://example.com", "bodyType": "multipart/form-data",
                "body": {"form": [
                    {"name": "text", "value": "v", "contentType": "text/plain"},
                    {"name": "file", "file": "path.txt", "contentType": "text/plain", "enabled": true}
                ]}
            }]
        }),
    );
    let imported = strict_export(&value);
    let multi = named_request(&imported, "Multi").body.as_ref().unwrap();
    if let RequestBody::Single(Body::Multipart(parts)) = multi {
        assert_eq!(parts.first().unwrap().kind, MultipartPartKind::Text);
        assert_eq!(parts.get(1).unwrap().kind, MultipartPartKind::File);
        assert_eq!(
            parts.get(1).unwrap().value,
            MultipartValue::Single("path.txt".to_owned())
        );
        assert_eq!(
            parts.get(1).unwrap().content_type.as_deref(),
            Some("text/plain")
        );
        assert!(!parts.get(1).unwrap().disabled);
    }
}

#[test]
fn request_bodies_cover_binary_and_unknown_types() {
    let value = export(
        4,
        json!({
            "workspaces": [workspace("wk_1", "Bodies")],
            "httpRequests": [
                {"model": "http_request", "id": "rq_bin", "workspaceId": "wk_1", "name": "Binary", "method": "POST", "url": "https://example.com",
                 "bodyType": "binary", "body": {"filePath": "${[PATH]}"}},
                {"model": "http_request", "id": "rq_unknown", "workspaceId": "wk_1", "name": "Unknown", "method": "POST", "url": "https://example.com",
                 "bodyType": "application/unknown", "body": {"text": "fallback"}}
            ]
        }),
    );
    let imported = partial_export(&value);
    assert!(matches!(
        named_request(&imported, "Binary").body.as_ref(),
        Some(RequestBody::Single(Body::File(_)))
    ));
    assert!(
        matches!(named_request(&imported, "Unknown").body.as_ref(), Some(RequestBody::Single(Body::Raw(RawBody { kind: RawBodyKind::Text, data }))) if data == "fallback")
    );
    assert!(has_diagnostic(&imported, "unsupported_body_type"));
}

#[test]
fn request_without_body_and_description_diagnostics() {
    let value = export(
        4,
        json!({
            "workspaces": [workspace("wk_1", "Bodies")],
            "httpRequests": [
                {"model": "http_request", "id": "rq_1", "workspaceId": "wk_1", "name": "No body", "method": "GET", "url": "https://example.com"},
                {"model": "http_request", "id": "rq_2", "workspaceId": "wk_1", "name": "Desc", "method": "GET", "url": "https://example.com", "description": "text"}
            ]
        }),
    );
    let imported = partial_export(&value);
    let requests = imported
        .collection
        .items
        .iter()
        .map(as_request)
        .collect::<Option<Vec<_>>>()
        .unwrap();
    assert!(requests.first().unwrap().body.is_none());
    assert!(requests.get(1).unwrap().body.is_none());
    assert!(has_diagnostic(&imported, "unsupported_field"));
}

#[test]
fn resource_validation_errors_cover_empty_and_duplicate_ids() {
    let empty_id = export(4, json!({"workspaces": [workspace(" ", "Empty")]}));
    assert!(matches!(
        inspect_value("empty-id", &empty_id).unwrap_err(),
        YaakImportError::Invalid(_)
    ));
    let duplicate_id = export(
        4,
        json!({
            "workspaces": [workspace("wk_1", "Dup")],
            "folders": [{"model": "folder", "id": "wk_1", "workspaceId": "wk_1", "name": "F"}]
        }),
    );
    assert!(matches!(
        inspect_value("duplicate-id", &duplicate_id).unwrap_err(),
        YaakImportError::Invalid(_)
    ));
    let no_workspace = export(
        4,
        json!({"folders": [{"model": "folder", "id": "fl_1", "name": "F"}]}),
    );
    assert!(matches!(
        inspect_value("no-workspace", &no_workspace).unwrap_err(),
        YaakImportError::Invalid(_)
    ));
}

#[test]
fn inspect_yaak_json_and_yaml_is_total_over_fixed_seed_corpus() {
    let json_file = TempFile::new("totality.json", "");
    let sync = TempDir::new("totality-sync");
    let yaml_path = sync.path().join("yaak.wk_1.yaml");
    let mut seed = 0x5941_414b_544f_5441;
    for index in 0..2_048 {
        let source = totality_case(index, &mut seed);
        fs::write(json_file.path(), &source).unwrap();
        // Totality boundary: arbitrary malformed input must return an error, never panic.
        let json_result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            drop(inspect_yaak_source(json_file.path()));
        }));
        assert!(
            json_result.is_ok(),
            "Yaak JSON inspect panicked for corpus case {index}"
        );
        fs::write(&yaml_path, &source).unwrap();
        // Totality boundary: arbitrary malformed YAML input must return an error, never panic.
        let yaml_result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            drop(inspect_yaak_source(sync.path()));
        }));
        assert!(
            yaml_result.is_ok(),
            "Yaak YAML inspect panicked for corpus case {index}"
        );
    }
}

fn next_totality(seed: &mut u64) -> u64 {
    *seed = seed
        .wrapping_mul(6_364_136_223_846_793_005)
        .wrapping_add(1_442_695_040_888_963_407);
    *seed
}

fn bounded_totality(seed: &mut u64, upper: u64) -> usize {
    usize::try_from(next_totality(seed) % upper).unwrap_or(0)
}

const FIXED_TOTALITY_CASES: [&str; 9] = ["", "\n", "---", "{", "", "a: 1\na: 2\n", "", "", ""];

fn totality_case(index: usize, seed: &mut u64) -> String {
    match index % 9 {
        4 => nested_array_totality(seed),
        6 => boolean_totality(seed),
        7 => "\t".repeat(1 + bounded_totality(seed, 16)),
        8 => random_syntax_totality(seed),
        other => FIXED_TOTALITY_CASES
            .get(other)
            .copied()
            .unwrap_or_default()
            .to_owned(),
    }
}

fn boolean_totality(seed: &mut u64) -> String {
    if next_totality(seed) & 1 == 0 {
        "yes\n".to_owned()
    } else {
        "on\n".to_owned()
    }
}

fn nested_array_totality(seed: &mut u64) -> String {
    let depth = 1 + bounded_totality(seed, 64);
    format!("{}0{}", "[".repeat(depth), "]".repeat(depth))
}

fn random_syntax_totality(seed: &mut u64) -> String {
    let width = bounded_totality(seed, 48);
    let alphabet = b"{}[],:\"012xyz\n\t";
    (0..width)
        .map(|_| {
            let offset = bounded_totality(seed, u64::try_from(alphabet.len()).unwrap_or(1));
            char::from(alphabet.get(offset).copied().unwrap_or(b' '))
        })
        .collect()
}
