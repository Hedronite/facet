//! Property-based tests for Postman collection conversion determinism,
//! lossy-diagnostic emission, and invalid-JSON fail-closed behaviour.

use std::{
    fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

use probe_postman::{
    ImportMode, ImportedPostmanCollection, PostmanImportError, PostmanImportPreview,
    inspect_postman_source,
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
            "probe-postman-property-{}-{id}-{label}",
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

fn inspect_value(label: &str, value: &Value) -> Result<PostmanImportPreview, String> {
    let file = TempFile::new(label, &value.to_string())?;
    inspect_postman_source(file.path()).map_err(|error| error.to_string())
}

fn generated_collection(name: &str, request: Value) -> Value {
    let mut info = Map::new();
    info.insert("name".to_owned(), Value::String(name.to_owned()));
    info.insert(
        "schema".to_owned(),
        Value::String(
            "https://schema.getpostman.com/json/collection/v2.1.0/collection.json".to_owned(),
        ),
    );
    let mut item = Map::new();
    item.insert("name".to_owned(), Value::String("Generated".to_owned()));
    item.insert("request".to_owned(), request);
    let mut document = Map::new();
    document.insert("info".to_owned(), Value::Object(info));
    document.insert("item".to_owned(), Value::Array(vec![Value::Object(item)]));
    Value::Object(document)
}

fn auth_object(kind: &str, value: &str) -> Value {
    let mut auth = Map::new();
    auth.insert("type".to_owned(), Value::String(kind.to_owned()));
    auth.insert(
        kind.to_owned(),
        json!([{"key": "value", "value": value, "type": "string"}]),
    );
    Value::Object(auth)
}

fn body_for_mode(mode: &str, value: &str) -> Value {
    match mode {
        "raw" => json!({"mode": "raw", "raw": value, "options": {"raw": {"language": "json"}}}),
        "urlencoded" => {
            json!({"mode": "urlencoded", "urlencoded": [{"key": "name", "value": value}]})
        }
        "formdata" => {
            json!({"mode": "formdata", "formdata": [{"key": "name", "value": value, "type": "text"}]})
        }
        "file" => json!({"mode": "file", "file": {"src": value}}),
        _ => json!({"mode": "graphql", "graphql": {"query": value}}),
    }
}

fn deterministic_collection(
    value: &Value,
    mode: ImportMode,
) -> Result<ImportedPostmanCollection, String> {
    let first = inspect_value("property-determinism", value)?
        .convert(mode)
        .map_err(|error| error.to_string())?;
    let second = inspect_value("property-determinism", value)?
        .convert(mode)
        .map_err(|error| error.to_string())?;
    if first.collection != second.collection
        || first.source != second.source
        || first.diagnostics != second.diagnostics
    {
        return Err("conversion output changed between runs".to_owned());
    }
    Ok(first)
}

fn malformed_json_case(kind: usize, payload: &str) -> String {
    match kind % 5 {
        0 => format!("{{\"info\":{payload}"),
        1 => format!("[{payload}"),
        2 => format!("{{\"info\":{{\"name\":\"{payload}\",\"schema\":"),
        3 => format!("\"unterminated{payload}"),
        _ => format!("{{\"info\":{{\"name\":\"{payload}\"}},\"item\":["),
    }
}

fn lossy_document(flags: u8, dynamic: &str) -> (Value, bool) {
    let include_script = flags & 1 != 0;
    let include_example = flags & 2 != 0;
    let include_extra = flags & 4 != 0;
    let include_dynamic = flags & 8 != 0;
    let url = if include_dynamic {
        format!("https://api.example.com/{{{{$random{dynamic}}}}}")
    } else {
        "https://api.example.com/plain".to_owned()
    };
    let mut item = Map::new();
    item.insert("name".to_owned(), Value::String("Request".to_owned()));
    item.insert("request".to_owned(), json!({"method": "GET", "url": url}));
    if include_example {
        item.insert("response".to_owned(), json!([{"name": "Example"}]));
    }
    let mut info = Map::new();
    info.insert(
        "name".to_owned(),
        Value::String("Lossy property".to_owned()),
    );
    info.insert(
        "schema".to_owned(),
        Value::String(
            "https://schema.getpostman.com/json/collection/v2.1.0/collection.json".to_owned(),
        ),
    );
    let mut document = Map::new();
    document.insert("info".to_owned(), Value::Object(info));
    document.insert("item".to_owned(), Value::Array(vec![Value::Object(item)]));
    if include_script {
        document.insert("event".to_owned(), json!([{"listen": "test"}]));
    }
    if include_extra {
        document.insert("unknownExtra".to_owned(), json!({"kept": true}));
    }
    (
        Value::Object(document),
        include_script || include_example || include_extra,
    )
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    #[test]
    fn property_collection_import_preserves_identity_and_is_deterministic(
        name in "[a-zA-Z0-9][a-zA-Z0-9 _.-]{0,23}",
        method in prop_oneof![Just("GET"), Just("POST"), Just("PUT"), Just("PATCH"), Just("DELETE")],
        path in "[a-z0-9/_-]{0,24}",
        scheme in prop_oneof![Just("https"), Just("http")],
    ) {
        let url = format!("{scheme}://api.example.com/{path}");
        let value = generated_collection(&name, json!({"method": method, "url": url}));
        let imported = deterministic_collection(&value, ImportMode::Strict)
            .map_err(TestCaseError::fail)?;
        prop_assert_eq!(imported.source.name.as_str(), name.as_str());
        prop_assert_eq!(
            imported.collection.metadata.name.as_deref(),
            Some(name.as_str())
        );
        prop_assert!(imported.diagnostics.is_empty());
    }

    #[test]
    fn property_url_auth_and_body_conversion_is_deterministic(
        value in "[a-zA-Z0-9_-]{1,16}",
        auth_kind in prop_oneof![Just("basic"), Just("bearer"), Just("apikey"), Just("digest"), Just("custom")],
        body_mode in prop_oneof![Just("raw"), Just("urlencoded"), Just("formdata"), Just("file"), Just("graphql")],
        host in "[a-z0-9-]{1,12}",
        path in "[a-z0-9/_-]{0,16}",
    ) {
        let url = format!("https://{host}.example.com/{path}");
        let request = json!({
            "method": "POST",
            "url": url,
            "auth": auth_object(auth_kind, &value),
            "body": body_for_mode(body_mode, &value)
        });
        let imported = deterministic_collection(
            &generated_collection("Generated", request),
            ImportMode::AllowPartial,
        )
        .map_err(TestCaseError::fail)?;
        prop_assert!(!imported.partial);
    }

    #[test]
    fn property_lossy_diagnostics_are_reported_and_fail_closed(
        flags in 0u8..16,
        dynamic in "[a-z0-9]{1,12}",
    ) {
        let expected_lossy = flags & 7 != 0;
        let include_dynamic = flags & 8 != 0;
        let (document, derived_lossy) = lossy_document(flags, &dynamic);
        prop_assert_eq!(derived_lossy, expected_lossy);
        let preview = inspect_value("property-lossy", &document)
            .map_err(TestCaseError::fail)?;
        let imported = preview
            .convert(ImportMode::AllowPartial)
            .map_err(|error| TestCaseError::fail(error.to_string()))?;
        prop_assert_eq!(imported.partial, expected_lossy);
        if expected_lossy {
            prop_assert!(matches!(
                preview.convert(ImportMode::Strict),
                Err(PostmanImportError::Unsupported(_))
            ));
            let has_lossy = imported
                .diagnostics
                .iter()
                .any(|diagnostic| diagnostic.severity == probe_core::ImportDiagnosticSeverity::Lossy);
            prop_assert!(has_lossy);
        } else {
            prop_assert!(preview.convert(ImportMode::Strict).is_ok());
        }
        if include_dynamic {
            let has_dynamic = imported
                .diagnostics
                .iter()
                .any(|diagnostic| diagnostic.code == "dynamic_variable_unsupported");
            prop_assert!(has_dynamic);
        }
    }

    #[test]
    fn property_invalid_json_fails_closed(
        kind in 0usize..5,
        payload in "[a-z0-9 _.-]{0,24}",
    ) {
        let content = malformed_json_case(kind, &payload);
        let file = TempFile::new("invalid.json", &content)
            .map_err(TestCaseError::fail)?;
        let result = inspect_postman_source(file.path());
        prop_assert!(matches!(result, Err(PostmanImportError::Invalid(_))));
    }
}
