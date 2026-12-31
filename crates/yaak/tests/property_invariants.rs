//! Property-based tests for Yaak export/sync conversion determinism,
//! lossy-diagnostic emission with strict fail-closed mode, and sync-directory
//! inspection invariants.

use std::{
    fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

use probe_yaak::{
    ImportMode, ImportedYaakWorkspace, YaakImportError, YaakImportPreview, YaakSourceFormat,
    inspect_yaak_source,
};
use proptest::prelude::*;
use proptest::test_runner::TestCaseError;
use serde_json::{Map, Value, json};

static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

struct TempFile {
    path: PathBuf,
}

impl TempFile {
    fn new(label: &str, content: &str) -> Result<Self, String> {
        let id = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "probe-yaak-property-{}-{id}-{label}",
            std::process::id()
        ));
        fs::write(&path, content).map_err(|error| error.to_string())?;
        Ok(Self { path })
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
    fn new(label: &str) -> Result<Self, String> {
        let id = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "probe-yaak-property-{}-{id}-{label}",
            std::process::id()
        ));
        fs::create_dir_all(&path).map_err(|error| error.to_string())?;
        Ok(Self { path })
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

fn inspect_text(label: &str, content: &str) -> Result<YaakImportPreview, String> {
    let file = TempFile::new(label, content)?;
    inspect_yaak_source(file.path()).map_err(|error| error.to_string())
}

fn inspect_value(label: &str, value: &Value) -> Result<YaakImportPreview, String> {
    inspect_text(label, &value.to_string())
}

fn deterministic_export(
    value: &Value,
    workspace_id: Option<&str>,
    mode: ImportMode,
) -> Result<ImportedYaakWorkspace, String> {
    let first = inspect_value("property-export", value)?
        .convert(workspace_id, mode)
        .map_err(|error| error.to_string())?;
    let second = inspect_value("property-export", value)?
        .convert(workspace_id, mode)
        .map_err(|error| error.to_string())?;
    if first.collection != second.collection
        || first.workspace != second.workspace
        || first.diagnostics != second.diagnostics
    {
        return Err("export conversion changed between runs".to_owned());
    }
    Ok(first)
}

fn body_for_mode(mode: &str, value: &str) -> (Value, Value) {
    match mode {
        "json" => (json!("application/json"), json!({"text": value})),
        "form" => (
            json!("application/x-www-form-urlencoded"),
            json!({"form": [{"name": "field", "value": value}]}),
        ),
        "multipart" => (
            json!("multipart/form-data"),
            json!({"form": [
                {"name": "field", "value": value},
                {"name": "file", "file": "upload.txt"}
            ]}),
        ),
        "binary" => (json!("binary"), json!({"filePath": value})),
        _ => (json!("graphql"), json!({"text": value})),
    }
}

fn export_document(resources: Map<String, Value>) -> Value {
    let mut document = Map::new();
    document.insert("yaakSchema".to_owned(), json!(4));
    document.insert("resources".to_owned(), Value::Object(resources));
    Value::Object(document)
}

fn lossy_request(flags: u8, dynamic: &str) -> Value {
    let url = if flags & 16 != 0 {
        format!("https://example.com/${{[{dynamic}.value]}}")
    } else {
        "https://example.com/plain".to_owned()
    };
    let mut request = Map::new();
    request.insert("model".to_owned(), json!("http_request"));
    request.insert("id".to_owned(), json!("rq_1"));
    request.insert("workspaceId".to_owned(), json!("wk_1"));
    request.insert("name".to_owned(), json!("Request"));
    request.insert("method".to_owned(), json!("GET"));
    request.insert("url".to_owned(), Value::String(url));
    if flags & 8 != 0 {
        request.insert("description".to_owned(), json!("desc"));
    }
    if flags & 4 != 0 {
        request.insert("folderId".to_owned(), json!("fl_1"));
    }
    if flags & 32 != 0 {
        request.insert("extraField".to_owned(), json!(true));
    }
    Value::Object(request)
}

fn lossy_resources(flags: u8, dynamic: &str) -> (Value, bool) {
    let mut resources = Map::new();
    resources.insert(
        "workspaces".to_owned(),
        json!([{
            "model": "workspace", "id": "wk_1", "name": "Lossy",
            "authenticationType": "basic", "authentication": {}
        }]),
    );
    if flags & 1 != 0 {
        resources.insert(
            "grpcRequests".to_owned(),
            json!([{"model": "grpc_request", "id": "gr_1", "workspaceId": "wk_1"}]),
        );
    }
    if flags & 2 != 0 {
        resources.insert(
            "websocketRequests".to_owned(),
            json!([{"model": "websocket_request", "id": "ws_1", "workspaceId": "wk_1"}]),
        );
    }
    if flags & 4 != 0 {
        resources.insert(
            "folders".to_owned(),
            json!([{"model": "folder", "id": "fl_1", "workspaceId": "wk_1", "name": "Folder", "description": "desc"}]),
        );
    }
    resources.insert(
        "httpRequests".to_owned(),
        Value::Array(vec![lossy_request(flags, dynamic)]),
    );
    (export_document(resources), flags & 63 != 0)
}

fn malformed_json_case(kind: usize, payload: &str) -> String {
    match kind % 4 {
        0 => format!("{{\"yaakSchema\":4,\"resources\":{payload}"),
        1 => format!("[{{{payload}"),
        2 => format!("{{\"yaakSchema\":4,\"bad\":\"{payload}\""),
        _ => format!("\"unterminated{payload}"),
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    #[test]
    fn property_export_collection_request_determinism(
        name in "[a-zA-Z0-9][a-zA-Z0-9 _.-]{0,23}",
        method in prop_oneof![Just("GET"), Just("POST"), Just("PUT"), Just("PATCH"), Just("DELETE")],
        path in "[a-z0-9/_-]{0,20}",
        header_value in "[A-Za-z0-9_-]{1,12}",
    ) {
        let value = json!({
            "yaakSchema": 4,
            "resources": {
                "workspaces": [{
                    "model": "workspace", "id": "wk_1", "name": name,
                    "variables": [{"name": "BASE", "value": "https://example.com"}]
                }],
                "httpRequests": [{
                    "model": "http_request", "id": "rq_1", "workspaceId": "wk_1",
                    "name": "Generated", "method": method,
                    "url": format!("${{[env.BASE]}}/{path}"),
                    "headers": [{"name": "X-Token", "value": header_value}],
                    "urlParameters": [{"name": "page", "value": header_value}]
                }]
            }
        });
        let imported = deterministic_export(&value, None, ImportMode::AllowPartial)
            .map_err(TestCaseError::fail)?;
        prop_assert_eq!(imported.workspace.name.as_str(), name.as_str());
        prop_assert_eq!(imported.collection.metadata.name.as_deref(), Some(name.as_str()));
        prop_assert_eq!(imported.collection.environments.len(), 1);
        prop_assert!(!imported.partial);
    }

    #[test]
    fn property_export_auth_and_body_conversion_determinism(
        auth_kind in prop_oneof![Just("basic"), Just("bearer"), Just("apikey"), Just("oauth2")],
        body_mode in prop_oneof![Just("json"), Just("form"), Just("multipart"), Just("binary"), Just("graphql")],
        value in "[a-zA-Z0-9_-]{1,16}",
    ) {
        let (body_type, body) = body_for_mode(body_mode, &value);
        let value = json!({
            "yaakSchema": 4,
            "resources": {
                "workspaces": [{"model": "workspace", "id": "wk_1", "name": "Body"}],
                "httpRequests": [{
                    "model": "http_request", "id": "rq_1", "workspaceId": "wk_1",
                    "name": "Generated", "method": "POST", "url": "https://example.com/path",
                    "authenticationType": auth_kind, "authentication": {"token": value},
                    "bodyType": body_type, "body": body
                }]
            }
        });
        let imported = deterministic_export(&value, None, ImportMode::AllowPartial)
            .map_err(TestCaseError::fail)?;
        prop_assert_eq!(imported.collection.metadata.name.as_deref(), Some("Body"));
        prop_assert!(!imported.partial);
    }

    #[test]
    fn property_lossy_diagnostics_fail_closed_in_strict_mode(
        flags in 0u8..64,
        dynamic in "[a-z0-9]{1,12}",
    ) {
        let (document, expected_lossy) = lossy_resources(flags, &dynamic);
        let preview = inspect_value("property-lossy", &document)
            .map_err(TestCaseError::fail)?;
        let imported = preview
            .convert(None, ImportMode::AllowPartial)
            .map_err(|error| TestCaseError::fail(error.to_string()))?;
        prop_assert_eq!(imported.partial, expected_lossy);
        if expected_lossy {
            prop_assert!(matches!(
                preview.convert(None, ImportMode::Strict),
                Err(YaakImportError::Unsupported(_))
            ));
            let has_lossy = imported
                .diagnostics
                .iter()
                .any(|diagnostic| diagnostic.severity == probe_yaak::ImportDiagnosticSeverity::Lossy);
            prop_assert!(has_lossy);
        } else {
            prop_assert!(preview.convert(None, ImportMode::Strict).is_ok());
        }
    }

    #[test]
    fn property_sync_directory_inspection_preserves_collection(
        name in "[a-zA-Z0-9][a-zA-Z0-9 _.-]{0,23}",
        path in "[a-z0-9/_-]{0,16}",
        header_value in "[A-Za-z0-9_-]{1,12}",
        method in prop_oneof![Just("GET"), Just("POST"), Just("PUT")],
    ) {
        let root = TempDir::new("sync").map_err(TestCaseError::fail)?;
        fs::write(
            root.path().join("yaak.wk_1.yaml"),
            format!("model: workspace\nid: wk_1\nname: \"{name}\"\n"),
        )
        .map_err(|error| TestCaseError::fail(error.to_string()))?;
        fs::write(
            root.path().join("yaak.fl_1.yaml"),
            "model: folder\nid: fl_1\nworkspaceId: wk_1\nname: Folder\nsortPriority: 0\n",
        )
        .map_err(|error| TestCaseError::fail(error.to_string()))?;
        fs::write(
            root.path().join("yaak.rq_1.yaml"),
            format!(
                "model: http_request\nid: rq_1\nworkspaceId: wk_1\nfolderId: fl_1\nname: Request\nmethod: {method}\nurl: https://example.com/{path}\nheaders:\n  - name: X-Token\n    value: \"{header_value}\"\nsortPriority: 0\n"
            ),
        )
        .map_err(|error| TestCaseError::fail(error.to_string()))?;
        fs::write(root.path().join("ignored.txt"), "not a model")
            .map_err(|error| TestCaseError::fail(error.to_string()))?;
        let preview = inspect_yaak_source(root.path())
            .map_err(|error| TestCaseError::fail(error.to_string()))?;
        prop_assert_eq!(preview.format(), YaakSourceFormat::SyncDirectory);
        prop_assert_eq!(preview.workspaces().len(), 1);
        let imported = preview
            .convert(None, ImportMode::Strict)
            .map_err(|error| TestCaseError::fail(error.to_string()))?;
        prop_assert_eq!(imported.collection.metadata.name.as_deref(), Some(name.as_str()));
        prop_assert_eq!(imported.collection.items.len(), 1);
        prop_assert!(!imported.partial);
    }

    #[test]
    fn property_invalid_json_fails_closed(
        kind in 0usize..4,
        payload in "[a-z0-9 _.-]{0,24}",
    ) {
        let content = malformed_json_case(kind, &payload);
        let result = inspect_text("invalid", &content);
        prop_assert!(result.is_err());
    }
}
