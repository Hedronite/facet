use std::{
    error::Error,
    fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

use probe_core::{
    AuthenticationKind, AuthenticationValue, Body, CollectionItem, EnvironmentVariable, Folder,
    HttpRequest, ImportDiagnostic, MultipartPartKind, RequestBody, VariableValue, VariableValueSet,
    VariableValueType, WorkspaceItemRef, lossy_import_diagnostic,
};
use probe_opencollection::create_bundled_workspace_from_collection;
use serde_json::{Value, json};

use super::{
    COLLECTION_VARIABLES_ENVIRONMENT, ImportMode, ImportedPostmanCollection, PostmanImportError,
    PostmanImportPreview, PostmanSourceFormat, inspect_postman_source,
};

static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

struct TempJson {
    path: PathBuf,
}

impl TempJson {
    fn new(label: &str, content: &str) -> Self {
        let id = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("probe-postman-{}-{id}-{label}", std::process::id()));
        fs::write(&path, content).unwrap();
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempJson {
    fn drop(&mut self) {
        drop(fs::remove_file(&self.path));
    }
}

fn temporary_path(label: &str) -> PathBuf {
    let id = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!("probe-postman-{}-{id}-{label}", std::process::id()))
}

struct TempOutput(PathBuf);

impl TempOutput {
    fn new(label: &str) -> Self {
        Self(temporary_path(label))
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempOutput {
    fn drop(&mut self) {
        drop(fs::remove_file(&self.0));
    }
}

fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/postman")
        .join(name)
}

fn inspect_value(label: &str, value: &Value) -> Result<PostmanImportPreview, PostmanImportError> {
    let file = TempJson::new(label, &value.to_string());
    inspect_postman_source(file.path())
}

const SCHEMA_V21: &str = "https://schema.getpostman.com/json/collection/v2.1.0/collection.json";
const SCHEMA_V2: &str = "https://schema.getpostman.com/json/collection/v2.0.0/collection.json";

fn collection_with_schema(name: &str, schema: &str, items: Value) -> Value {
    let mut info = serde_json::Map::new();
    info.insert("name".to_owned(), Value::String(name.to_owned()));
    info.insert("schema".to_owned(), Value::String(schema.to_owned()));
    let mut document = serde_json::Map::new();
    document.insert("info".to_owned(), Value::Object(info));
    document.insert("item".to_owned(), items);
    Value::Object(document)
}

fn v21_collection(name: &str, items: Value) -> Value {
    collection_with_schema(name, SCHEMA_V21, items)
}

fn v2_collection(name: &str, items: Value) -> Value {
    collection_with_schema(name, SCHEMA_V2, items)
}

fn v21_variables(name: &str, variables: Value) -> Value {
    let mut collection = v21_collection(name, json!([]));
    collection
        .as_object_mut()
        .unwrap()
        .insert("variable".to_owned(), variables);
    collection
}

fn request_item(name: &str, request: Value) -> Value {
    let mut object = serde_json::Map::new();
    object.insert("name".to_owned(), Value::String(name.to_owned()));
    object.insert("request".to_owned(), request);
    Value::Object(object)
}

fn fixture_imported(name: &str, mode: ImportMode) -> ImportedPostmanCollection {
    inspect_postman_source(fixture(name))
        .unwrap()
        .convert(mode)
        .unwrap()
}

fn value_imported(label: &str, value: &Value, mode: ImportMode) -> ImportedPostmanCollection {
    inspect_value(label, value).unwrap().convert(mode).unwrap()
}

fn has_diagnostic(imported: &ImportedPostmanCollection, code: &str) -> bool {
    imported
        .diagnostics
        .iter()
        .any(|diagnostic| diagnostic.code == code)
}

fn variable_at(variables: &[EnvironmentVariable], index: usize) -> &probe_core::Variable {
    plain_variable(variables.get(index).unwrap()).unwrap()
}

fn requests_from(imported: &ImportedPostmanCollection) -> Vec<&HttpRequest> {
    imported
        .collection
        .items
        .iter()
        .map(as_request)
        .collect::<Option<Vec<_>>>()
        .unwrap()
}

fn folder_requests(imported: &ImportedPostmanCollection) -> Vec<&HttpRequest> {
    imported
        .collection
        .items
        .first()
        .and_then(as_folder)
        .unwrap()
        .items
        .iter()
        .map(as_request)
        .collect::<Option<Vec<_>>>()
        .unwrap()
}

fn typed_variable_parts(variable: &probe_core::Variable) -> Option<(&VariableValueType, &str)> {
    match variable.value.as_ref()? {
        VariableValueSet::Single(VariableValue::Typed { kind, data }) => {
            Some((kind, data.as_str()))
        }
        _ => None,
    }
}

fn assert_typed_variable(
    variables: &[EnvironmentVariable],
    index: usize,
    kind: &VariableValueType,
    data: &str,
) {
    assert_eq!(
        typed_variable_parts(variable_at(variables, index)),
        Some((kind, data))
    );
}

fn assert_string_variable(variables: &[EnvironmentVariable], index: usize, text: &str) {
    assert_eq!(
        variable_at(variables, index).value.clone(),
        Some(VariableValueSet::Single(VariableValue::String(
            text.to_owned()
        )))
    );
}

fn auth_property<'a>(
    imported: &'a ImportedPostmanCollection,
    name: &str,
) -> &'a AuthenticationValue {
    first_request(&imported.collection)
        .authentication
        .as_ref()
        .unwrap()
        .properties
        .get(name)
        .unwrap()
}

fn assert_invalid_collection(label: &str, value: &Value) {
    let result =
        inspect_value(label, value).and_then(|preview| preview.convert(ImportMode::Strict));
    assert!(
        matches!(result, Err(PostmanImportError::Invalid(_))),
        "expected invalid collection for {label}"
    );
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

fn first_request(collection: &probe_core::Collection) -> &HttpRequest {
    collection.items.first().and_then(as_request).unwrap()
}

fn plain_variable(variable: &EnvironmentVariable) -> Option<&probe_core::Variable> {
    match variable {
        EnvironmentVariable::Plain(variable) => Some(variable),
        _ => None,
    }
}

#[test]
fn imports_v21_collection_into_domain_model() {
    let preview = inspect_postman_source(fixture("collection-v2.1.json")).unwrap();
    assert_eq!(preview.format(), PostmanSourceFormat::CollectionV2_1);
    let imported = preview.convert(ImportMode::Strict).unwrap();
    assert_eq!(imported.source.id.as_deref(), Some("pm_v21"));
    assert_eq!(
        imported.collection.metadata.name.as_deref(),
        Some("Postman Pets")
    );
    assert_eq!(
        imported.collection.metadata.summary.as_deref(),
        Some("Pet operations")
    );
    assert_eq!(
        imported.collection.metadata.version.as_deref(),
        Some("1.2.3-beta")
    );
    assert_eq!(imported.collection.items.len(), 1);
    assert_eq!(
        imported
            .collection
            .environments
            .first()
            .map(|environment| environment.name.as_str()),
        Some(COLLECTION_VARIABLES_ENVIRONMENT)
    );
    assert!(!imported.partial);
}

#[test]
fn imports_v21_collection_request_and_folder_shape() {
    let imported = fixture_imported("collection-v2.1.json", ImportMode::Strict);
    let folder = imported
        .collection
        .items
        .first()
        .and_then(as_folder)
        .unwrap();
    let request = folder.items.first().and_then(as_request).unwrap();
    assert_eq!(request.url.as_deref(), Some("{{baseUrl}}/pets/:petId"));
    assert_eq!(
        request
            .query_parameters
            .first()
            .map(|parameter| parameter.name.as_str()),
        Some("expand")
    );
    assert_eq!(
        request
            .path_parameters
            .first()
            .map(|parameter| parameter.name.as_str()),
        Some("petId")
    );
    assert_eq!(
        request.authentication.as_ref().map(|auth| &auth.kind),
        Some(&AuthenticationKind::Bearer)
    );
    assert!(matches!(
        request.body,
        Some(RequestBody::Single(Body::Raw(_)))
    ));
}

#[test]
fn imports_v21_collection_variable_values() {
    let imported = fixture_imported("collection-v2.1.json", ImportMode::Strict);
    let variables = &imported.collection.environments.first().unwrap().variables;
    assert!(matches!(
        variable_at(variables, 0).value.clone(),
        Some(VariableValueSet::Single(VariableValue::String(_)))
    ));
    assert!(matches!(
        variable_at(variables, 2).value.clone(),
        Some(VariableValueSet::Single(VariableValue::Typed {
            kind: VariableValueType::Number,
            data
        })) if data == "25"
    ));
    assert!(matches!(
        variable_at(variables, 3).value.clone(),
        Some(VariableValueSet::Single(VariableValue::Typed {
            kind: VariableValueType::Boolean,
            data
        })) if data == "true"
    ));
    assert!(matches!(
        variable_at(variables, 4).value.clone(),
        Some(VariableValueSet::Single(VariableValue::Typed {
            kind: VariableValueType::Object,
            ..
        }))
    ));
    assert!(matches!(
        variable_at(variables, 5).value.clone(),
        Some(VariableValueSet::Single(VariableValue::Typed {
            kind: VariableValueType::Null,
            ..
        }))
    ));
}

#[test]
fn imports_v2_object_authentication() {
    let preview = inspect_postman_source(fixture("collection-v2.json")).unwrap();
    assert_eq!(preview.format(), PostmanSourceFormat::CollectionV2);
    let imported = preview.convert(ImportMode::Strict).unwrap();
    let request = first_request(&imported.collection);
    let authentication = request.authentication.as_ref().unwrap();
    assert_eq!(authentication.kind, AuthenticationKind::Basic);
    assert_eq!(
        authentication.properties.get("username"),
        Some(&AuthenticationValue::String("demo".to_owned()))
    );
}

#[test]
fn imports_all_supported_bodies() {
    let imported = fixture_imported("collection-bodies-v2.1.json", ImportMode::Strict);
    assert!(!imported.partial);
    let folder = imported
        .collection
        .items
        .first()
        .and_then(as_folder)
        .unwrap();
    assert_eq!(folder.items.len(), 5);
    let requests = folder_requests(&imported);
    let raw = requests.first().unwrap();
    assert_eq!(
        raw.url.as_deref(),
        Some("https://api.example.com/pets/:petId")
    );
    assert_eq!(
        raw.query_parameters
            .first()
            .map(|parameter| parameter.value.as_str()),
        Some("right")
    );
    assert!(raw.query_parameters.first().unwrap().disabled);
    assert!(raw.path_parameters.first().unwrap().disabled);
    assert_eq!(
        raw.authentication.as_ref().map(|auth| &auth.kind),
        Some(&AuthenticationKind::Bearer)
    );
    assert!(requests.get(1).unwrap().authentication.is_none());
    assert!(matches!(raw.body, Some(RequestBody::Single(Body::Raw(_)))));
}

#[test]
fn imports_all_body_kinds_and_authentication_inheritance() {
    let imported = fixture_imported("collection-bodies-v2.1.json", ImportMode::Strict);
    let requests = folder_requests(&imported);
    assert!(matches!(
        requests.get(1).unwrap().body,
        Some(RequestBody::Single(Body::FormUrlEncoded(_)))
    ));
    assert!(matches!(
        requests.get(2).unwrap().body,
        Some(RequestBody::Single(Body::Multipart(_)))
    ));
    if let Some(RequestBody::Single(Body::Multipart(parts))) = &requests.get(2).unwrap().body {
        assert_eq!(parts.get(1).unwrap().kind, MultipartPartKind::File);
    }
    assert!(matches!(
        requests.get(3).unwrap().body,
        Some(RequestBody::Single(Body::File(_)))
    ));
    assert!(matches!(
        requests.get(4).unwrap().body,
        Some(RequestBody::Single(Body::Raw(_)))
    ));
}

#[test]
fn imports_string_url_request_fields() {
    let imported = fixture_imported("collection-bodies-v2.1.json", ImportMode::Strict);
    let string_request = imported
        .collection
        .items
        .get(1)
        .and_then(as_request)
        .unwrap();
    assert_eq!(string_request.metadata.name.as_deref(), Some("String URL"));
    assert_eq!(string_request.metadata.sequence, Some(1.0));
    assert_eq!(string_request.method.as_deref(), Some("GET"));
    assert_eq!(
        string_request.url.as_deref(),
        Some("https://api.example.com/string")
    );
    assert_eq!(
        string_request
            .authentication
            .as_ref()
            .map(|auth| &auth.kind),
        Some(&AuthenticationKind::Basic)
    );
}

#[test]
fn strict_mode_rejects_lossy_data_and_partial_is_explicit() {
    let preview = inspect_postman_source(fixture("collection-lossy.json")).unwrap();
    let diagnostics = preview
        .convert(ImportMode::Strict)
        .err()
        .and_then(|error| match error {
            PostmanImportError::Unsupported(diagnostics) => Some(diagnostics),
            _ => None,
        })
        .unwrap();
    for code in [
        "unsupported_scripts",
        "unsupported_examples",
        "unknown_field",
        "unsupported_variable_scope",
    ] {
        assert!(
            diagnostics.iter().any(|item| item.code == code),
            "missing diagnostic {code}"
        );
    }
    let imported = preview.convert(ImportMode::AllowPartial).unwrap();
    assert!(imported.partial);
    assert!(
        imported
            .diagnostics
            .iter()
            .any(|item| item.code == "dynamic_variable_unsupported")
    );
    assert!(
        imported
            .diagnostics
            .iter()
            .any(|item| item.code == "execution_unsupported")
    );
}

#[test]
fn rejects_malformed_json_and_unknown_schema() {
    let malformed = inspect_postman_source(fixture("malformed.json")).unwrap_err();
    assert!(matches!(malformed, PostmanImportError::Invalid(_)));
    let error = inspect_postman_source(fixture("collection-v3.json")).unwrap_err();
    assert!(matches!(error, PostmanImportError::Invalid(_)));
}

#[test]
fn inspect_errors_cover_io_and_directories() {
    let missing = temporary_path("missing.json");
    assert!(matches!(
        inspect_postman_source(&missing),
        Err(PostmanImportError::Io { .. })
    ));
    let directory = temporary_path("directory");
    fs::create_dir_all(&directory).unwrap();
    assert!(matches!(
        inspect_postman_source(&directory),
        Err(PostmanImportError::Invalid(_))
    ));
    fs::remove_dir_all(directory).unwrap();
}

#[test]
fn inspect_errors_cover_invalid_json_schema_and_name() {
    for value in [
        json!({"info": {"name": "No schema"}}),
        json!({"info": {"name": "   ", "schema": SCHEMA_V21}, "item": []}),
        json!({"info": {"name": "Wrong shape", "schema": 42}, "item": []}),
        json!({"info": "not an object"}),
    ] {
        assert!(matches!(
            inspect_value("invalid", &value),
            Err(PostmanImportError::Invalid(_))
        ));
    }
    let upper = json!({"info": {"name": "Upper", "schema": SCHEMA_V2.to_uppercase()}, "item": []});
    assert_eq!(
        inspect_value("upper", &upper).unwrap().format(),
        PostmanSourceFormat::CollectionV2
    );
}

#[test]
fn collection_metadata_covers_description_and_version_shapes() {
    let cases = [
        (
            json!("Summary text"),
            Some("Summary text"),
            json!("2.0.0"),
            Some("2.0.0"),
        ),
        (
            json!({"content": "Object summary"}),
            Some("Object summary"),
            json!({"major": 1, "minor": 0, "patch": 2}),
            Some("1.0.2"),
        ),
        (json!({"content": "  "}), None, json!({"major": 1}), None),
        (json!(null), None, json!(42), None),
        (json!({"other": "x"}), None, Value::Null, None),
    ];
    for (index, (description, summary, version, expected_version)) in cases.iter().enumerate() {
        let value = json!({
            "info": {
                "name": format!("Meta {index}"),
                "schema": "https://schema.getpostman.com/json/collection/v2.1.0/collection.json",
                "description": description,
                "version": version
            },
            "item": []
        });
        let imported = inspect_value("meta", &value)
            .unwrap()
            .convert(ImportMode::Strict)
            .unwrap();
        assert_eq!(imported.collection.metadata.summary.as_deref(), *summary);
        assert_eq!(
            imported.collection.metadata.version.as_deref(),
            *expected_version
        );
    }
}

#[test]
fn collection_diagnostics_cover_unknown_fields_and_protocol_profile() {
    let value = json!({
        "info": {
            "name": "Diagnostics",
            "schema": "https://schema.getpostman.com/json/collection/v2.1.0/collection.json",
            "infoExtra": [1],
            "nullExtra": null,
            "emptyText": "  ",
            "emptyArray": [],
            "emptyObject": {},
            "falseExtra": false,
            "zeroExtra": 0
        },
        "mystery": {"enabled": true},
        "protocolProfileBehavior": {"followRedirects": false},
        "event": [{"listen": "prerequest"}],
        "item": []
    });
    let imported = inspect_value("collection-diagnostics", &value)
        .unwrap()
        .convert(ImportMode::AllowPartial)
        .unwrap();
    let fields: Vec<_> = imported
        .diagnostics
        .iter()
        .filter_map(|diagnostic| diagnostic.field.as_deref())
        .collect();
    assert!(fields.contains(&"mystery"));
    assert!(fields.contains(&"infoExtra"));
    assert!(fields.contains(&"zeroExtra"));
    assert!(fields.contains(&"protocolProfileBehavior"));
    assert!(
        imported
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.code == "unsupported_scripts")
    );
}

#[test]
fn collection_diagnostics_ignore_falsy_extra_fields() {
    let value = json!({
        "info": {
            "name": "Falsy extras",
            "schema": "https://schema.getpostman.com/json/collection/v2.1.0/collection.json",
            "infoExtra": [1],
            "nullExtra": null,
            "emptyText": "  ",
            "emptyArray": [],
            "emptyObject": {},
            "falseExtra": false,
            "zeroExtra": 0
        },
        "item": []
    });
    let imported = value_imported("collection-falsy", &value, ImportMode::AllowPartial);
    let fields: Vec<_> = imported
        .diagnostics
        .iter()
        .filter_map(|diagnostic| diagnostic.field.as_deref())
        .collect();
    assert!(fields.contains(&"infoExtra"));
    assert!(fields.contains(&"zeroExtra"));
    for ignored in [
        "nullExtra",
        "emptyText",
        "emptyArray",
        "emptyObject",
        "falseExtra",
    ] {
        assert!(!fields.contains(&ignored), "falsy field {ignored} reported");
    }
}

#[test]
fn item_diagnostics_and_shape_errors_are_reported() {
    let value = v21_collection(
        "Items",
        json!([{
            "name": "Folder",
            "description": "Folder description",
            "event": [{"listen": "test"}],
            "variable": [{"key": "scoped", "value": "lost"}],
            "protocolProfileBehavior": {"strictSSL": false},
            "folderExtra": true,
            "item": [{"name": "Child", "request": {"method": "GET", "url": "https://example.com"}}]
        }]),
    );
    let imported = inspect_value("item-diagnostics", &value)
        .unwrap()
        .convert(ImportMode::AllowPartial)
        .unwrap();
    let codes: Vec<_> = imported
        .diagnostics
        .iter()
        .map(|diagnostic| diagnostic.code)
        .collect();
    for code in [
        "unknown_field",
        "unsupported_description",
        "unsupported_scripts",
        "unsupported_setting",
        "unsupported_variable_scope",
    ] {
        assert!(codes.contains(&code), "missing code {code}");
    }
    let folder = imported
        .collection
        .items
        .first()
        .and_then(as_folder)
        .unwrap();
    let child = folder.items.first().and_then(as_request).unwrap();
    assert_eq!(child.metadata.name.as_deref(), Some("Child"));
}

#[test]
fn item_shape_errors_cover_both_and_neither_kinds() {
    let both = v21_collection(
        "Both",
        json!([{
            "name": "Broken",
            "item": [{"name": "Child", "request": "https://example.com"}],
            "request": "https://example.com"
        }]),
    );
    assert_invalid_collection("both", &both);
    let neither = v21_collection("Neither", json!([{"name": "Empty"}]));
    assert_invalid_collection("neither", &neither);
}

#[test]
fn item_responses_emit_lossy_diagnostics() {
    let with_responses = v21_collection(
        "Responses",
        json!([{"name": "Request", "request": "https://example.com", "response": [{"name": "Example"}]}]),
    );
    let imported = value_imported("responses", &with_responses, ImportMode::AllowPartial);
    assert!(has_diagnostic(&imported, "unsupported_examples"));
}

#[test]
fn request_diagnostics_cover_descriptions_proxy_certificate_and_extra() {
    let value = v21_collection(
        "Request diagnostics",
        json!([{
            "name": "Request",
            "request": {
                "method": "GET",
                "url": "https://example.com/{{$randomUUID}}",
                "description": {"content": "Request description"},
                "proxy": {"host": "proxy.example.com"},
                "certificate": {"name": "cert"},
                "requestExtra": 1,
                "header": null
            }
        }]),
    );
    let imported = inspect_value("request-diagnostics", &value)
        .unwrap()
        .convert(ImportMode::AllowPartial)
        .unwrap();
    let codes: Vec<_> = imported
        .diagnostics
        .iter()
        .map(|diagnostic| diagnostic.code)
        .collect();
    for code in [
        "unsupported_description",
        "unsupported_setting",
        "unknown_field",
        "dynamic_variable_unsupported",
    ] {
        assert!(codes.contains(&code), "missing code {code}");
    }
}

#[test]
fn headers_cover_string_lines_objects_and_values() {
    let value = v21_collection(
        "Headers",
        json!([{
            "name": "Headers",
            "request": {
                "method": "GET",
                "url": "https://example.com",
                "header": " X-One : 1 \n\nX-Dyn: {{$random}}\n",
                "body": {"mode": "raw", "raw": "x"}
            }
        }]),
    );
    let imported = inspect_value("headers-string", &value)
        .unwrap()
        .convert(ImportMode::AllowPartial)
        .unwrap();
    let request = first_request(&imported.collection);
    assert_eq!(request.headers.len(), 2);
    assert_eq!(request.headers.first().unwrap().name, "X-One");
    assert_eq!(request.headers.first().unwrap().value, "1");
    assert!(
        imported
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.code == "dynamic_variable_unsupported")
    );
}

#[test]
fn header_objects_cover_scalar_shapes_and_metadata() {
    let value = v21_collection(
        "Header objects",
        json!([{
            "name": "Headers",
            "request": {
                "method": "GET",
                "url": "https://example.com",
                "header": [
                    {"key": null, "value": true},
                    {"key": 2, "value": 42, "disabled": true},
                    {"key": "X-Arr", "value": ["a"], "description": "desc", "extra": 1},
                    {"key": "X-Obj", "value": {"k": "v"}}
                ]
            }
        }]),
    );
    let imported = inspect_value("headers-objects", &value)
        .unwrap()
        .convert(ImportMode::AllowPartial)
        .unwrap();
    let request = first_request(&imported.collection);
    assert_eq!(request.headers.len(), 4);
    assert_eq!(request.headers.first().unwrap().name, "");
    assert_eq!(request.headers.first().unwrap().value, "true");
    assert_eq!(request.headers.get(1).unwrap().name, "2");
    assert_eq!(request.headers.get(1).unwrap().value, "42");
    assert!(request.headers.get(1).unwrap().disabled);
    assert_eq!(request.headers.get(2).unwrap().value, "[\"a\"]");
    assert_eq!(request.headers.get(3).unwrap().value, "{\"k\":\"v\"}");
    assert!(
        imported
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.code == "unsupported_description")
    );
}

#[test]
fn headers_cover_invalid_lines_and_shapes() {
    let bad_line = v21_collection(
        "Bad header",
        json!([{"name": "Headers", "request": {"method": "GET", "url": "https://example.com", "header": "MissingColon"}}]),
    );
    assert!(matches!(
        inspect_value("bad-header", &bad_line)
            .unwrap()
            .convert(ImportMode::Strict),
        Err(PostmanImportError::Invalid(_))
    ));
    let bad_shape = v21_collection(
        "Bad header shape",
        json!([{"name": "Headers", "request": {"method": "GET", "url": "https://example.com", "header": {"not": "array"}}}]),
    );
    assert!(matches!(
        inspect_value("bad-header-shape", &bad_shape)
            .unwrap()
            .convert(ImportMode::Strict),
        Err(PostmanImportError::Invalid(_))
    ));
    let null_header = v21_collection(
        "Null header",
        json!([{"name": "Headers", "request": {"method": "GET", "url": "https://example.com", "header": null}}]),
    );
    let imported = inspect_value("null-header", &null_header)
        .unwrap()
        .convert(ImportMode::Strict)
        .unwrap();
    assert!(first_request(&imported.collection).headers.is_empty());
}

#[test]
fn url_conversion_covers_raw_queries_fragments_and_parameters() {
    let value = v21_collection(
        "Urls",
        json!([{
            "name": "Raw queries",
            "request": {
                "method": "GET",
                "url": {
                    "raw": "https://example.com/path?q=old#frag",
                    "query": [
                        {"key": "q", "value": "new", "disabled": true, "description": "desc", "extra": 1},
                        {"key": null, "value": true}
                    ],
                    "variable": [{"id": "idOnly", "value": 7, "disabled": true}, {}],
                    "extra": {"x": 1}
                }
            }
        }]),
    );
    let imported = value_imported("urls-raw", &value, ImportMode::AllowPartial);
    let request = first_request(&imported.collection);
    assert_eq!(
        request.url.as_deref(),
        Some("https://example.com/path#frag")
    );
    assert_eq!(request.query_parameters.len(), 2);
    assert_eq!(request.query_parameters.first().unwrap().name, "q");
    assert_eq!(request.query_parameters.first().unwrap().value, "new");
    assert!(request.query_parameters.first().unwrap().disabled);
    assert_eq!(request.query_parameters.get(1).unwrap().name, "");
    assert_eq!(request.query_parameters.get(1).unwrap().value, "true");
    assert_eq!(request.path_parameters.first().unwrap().name, "idOnly");
    assert_eq!(request.path_parameters.first().unwrap().value, "7");
    assert_eq!(request.path_parameters.get(1).unwrap().name, "");
    assert!(!request.path_parameters.get(1).unwrap().disabled);
}

#[test]
fn url_conversion_covers_fragment_free_stripping_and_string_urls() {
    let value = v21_collection(
        "Urls",
        json!([
            {"name": "No fragment", "request": {"method": "GET", "url": {
                "raw": "https://example.com/path?q=old",
                "query": [{"key": "q", "value": "new"}]
            }}},
            {"name": "Raw only", "request": {"method": "GET", "url": {"raw": "https://example.com/raw"}}},
            {"name": "String", "request": {"method": "GET", "url": "https://example.com/string"}}
        ]),
    );
    let imported = inspect_value("urls-strip", &value)
        .unwrap()
        .convert(ImportMode::Strict)
        .unwrap();
    let urls = imported
        .collection
        .items
        .iter()
        .map(as_request)
        .map(|request| request.unwrap().url.clone().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(
        urls,
        [
            "https://example.com/path".to_owned(),
            "https://example.com/raw".to_owned(),
            "https://example.com/string".to_owned()
        ]
    );
}

#[test]
fn url_conversion_covers_structured_reconstruction_shapes() {
    let value = v21_collection(
        "Urls",
        json!([
            {"name": "Structured", "request": {"method": "GET", "url": {
                "protocol": "https", "host": ["api", "example", "com"], "port": "8443",
                "path": ["v1", {"value": "pets"}, 9], "hash": "frag"
            }}},
            {"name": "String path", "request": {"method": "GET", "url": {
                "protocol": "", "host": "example.com", "path": "/one/two"
            }}},
            {"name": "Path array only", "request": {"method": "GET", "url": {"path": ["only"], "host": 9}}}
        ]),
    );
    let imported = value_imported("urls-structured", &value, ImportMode::Strict);
    let urls = requests_from(&imported)
        .into_iter()
        .map(|request| request.url.clone().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(
        urls.first().unwrap(),
        "https://api.example.com:8443/v1/pets#frag"
    );
    assert_eq!(urls.get(1).unwrap(), "example.com/one/two");
    assert_eq!(urls.get(2).unwrap(), "/only");
}

#[test]
fn url_conversion_has_structured_url_for_each_single_field() {
    let cases = [
        (json!({"raw": "raw", "protocol": "https"}), "https://"),
        (
            json!({"raw": "raw", "host": ["example", "com"]}),
            "example.com",
        ),
        (json!({"raw": "raw", "path": ["p"]}), "/p"),
        (json!({"raw": "raw", "port": "8080"}), ":8080"),
        (json!({"raw": "raw", "hash": "frag"}), "#frag"),
        (json!({"raw": "raw"}), "raw"),
    ];
    for (url, expected) in cases {
        let value = v21_collection(
            "Urls",
            json!([request_item("Case", json!({"method": "GET", "url": url}))]),
        );
        let imported = value_imported("url-single-field", &value, ImportMode::Strict);
        assert_eq!(
            first_request(&imported.collection).url.as_deref(),
            Some(expected)
        );
    }
}

#[test]
fn url_conversion_rejects_invalid_shapes_and_empty_urls() {
    let invalid_shape = v21_collection(
        "Bad url",
        json!([{"name": "Request", "request": {"method": "GET", "url": 9}}]),
    );
    assert!(matches!(
        inspect_value("bad-url", &invalid_shape)
            .unwrap()
            .convert(ImportMode::Strict),
        Err(PostmanImportError::Invalid(_))
    ));
    let empty = v21_collection(
        "Empty url",
        json!([{"name": "Request", "request": {"method": "GET", "url": {"raw": "  "}}}]),
    );
    assert!(matches!(
        inspect_value("empty-url", &empty)
            .unwrap()
            .convert(ImportMode::Strict),
        Err(PostmanImportError::Invalid(_))
    ));
}

#[test]
fn authentication_schemes_cover_builtin_table_and_unknown_types() {
    let kinds = [
        "apikey", "awsv4", "basic", "bearer", "digest", "ntlm", "oauth1", "oauth2", "custom",
    ];
    let items = kinds
        .into_iter()
        .map(|kind| request_item(kind, json!({"method": "GET", "url": "https://example.com", "auth": {"type": kind, kind: [{"key": "value", "value": "x"}]}})))
        .collect::<Vec<_>>();
    let imported = value_imported(
        "auth-schemes",
        &v21_collection("Auth", Value::Array(items)),
        ImportMode::AllowPartial,
    );
    let actual = requests_from(&imported)
        .into_iter()
        .map(|request| request.authentication.as_ref().unwrap().kind.clone())
        .collect::<Vec<_>>();
    assert_eq!(
        actual,
        [
            AuthenticationKind::ApiKey,
            AuthenticationKind::AwsV4,
            AuthenticationKind::Basic,
            AuthenticationKind::Bearer,
            AuthenticationKind::Digest,
            AuthenticationKind::Ntlm,
            AuthenticationKind::OAuth1,
            AuthenticationKind::OAuth2,
            AuthenticationKind::Other("custom".to_owned())
        ]
    );
    assert!(has_diagnostic(&imported, "execution_unsupported"));
}

#[test]
fn authentication_noauth_null_and_inactive_configuration() {
    let value = v21_collection(
        "Auth",
        json!([
            {"name": "None", "request": {"method": "GET", "url": "https://example.com", "auth": null}},
            {"name": "Noauth", "request": {"method": "GET", "url": "https://example.com", "auth": {"type": "noauth"}}},
            {"name": "Inactive", "request": {
                "method": "GET", "url": "https://example.com",
                "auth": {"type": "basic", "basic": [{"key": "username", "value": "u"}], "bearer": [{"key": "token", "value": "t"}], "empty": null}
            }}
        ]),
    );
    let imported = value_imported("auth-noauth", &value, ImportMode::AllowPartial);
    let requests = requests_from(&imported);
    assert!(requests.first().unwrap().authentication.is_none());
    assert!(requests.get(1).unwrap().authentication.is_none());
    assert_eq!(
        requests
            .get(2)
            .unwrap()
            .authentication
            .as_ref()
            .unwrap()
            .kind,
        AuthenticationKind::Basic
    );
    assert!(has_diagnostic(&imported, "inactive_auth_configuration"));
    assert!(
        imported
            .diagnostics
            .iter()
            .any(|d| d.field.as_deref() == Some("bearer"))
    );
    assert!(
        !imported
            .diagnostics
            .iter()
            .any(|d| d.field.as_deref() == Some("empty"))
    );
}

#[test]
fn v2_authentication_properties_cover_nested_value_shapes() {
    let mut properties = serde_json::Map::new();
    properties.insert("null".to_owned(), Value::Null);
    properties.insert("bool".to_owned(), json!(true));
    properties.insert("number".to_owned(), json!(1));
    properties.insert("text".to_owned(), json!("{{$random}}"));
    properties.insert("list".to_owned(), json!([null, false, 2, "x", {"n": 1}]));
    properties.insert("object".to_owned(), json!({"child": [1, 2]}));
    let value = v2_collection(
        "V2 auth",
        json!([request_item(
            "Request",
            json!({
                "method": "GET", "url": "https://example.com",
                "auth": {"type": "basic", "basic": properties}
            })
        )]),
    );
    let imported = value_imported("auth-v2-props", &value, ImportMode::AllowPartial);
    assert_eq!(auth_property(&imported, "null"), &AuthenticationValue::Null);
    assert_eq!(
        auth_property(&imported, "bool"),
        &AuthenticationValue::Boolean(true)
    );
    assert_eq!(
        auth_property(&imported, "number"),
        &AuthenticationValue::Number("1".to_owned())
    );
    assert_eq!(
        auth_property(&imported, "text"),
        &AuthenticationValue::String("{{$random}}".to_owned())
    );
    assert!(matches!(
        auth_property(&imported, "list"),
        AuthenticationValue::Sequence(_)
    ));
    assert!(matches!(
        auth_property(&imported, "object"),
        AuthenticationValue::Object(_)
    ));
    assert!(has_diagnostic(&imported, "dynamic_variable_unsupported"));
}

#[test]
fn v2_authentication_null_properties_are_empty() {
    let value = v2_collection(
        "Null auth",
        json!([request_item(
            "Request",
            json!({
                "method": "GET", "url": "https://example.com",
                "auth": {"type": "basic", "basic": null}
            })
        )]),
    );
    let imported = inspect_value("auth-v2-null", &value)
        .unwrap()
        .convert(ImportMode::Strict)
        .unwrap();
    assert!(
        first_request(&imported.collection)
            .authentication
            .as_ref()
            .unwrap()
            .properties
            .is_empty()
    );
}

#[test]
fn v21_authentication_null_properties_are_empty() {
    let value = v21_collection(
        "Null auth",
        json!([request_item(
            "Request",
            json!({"method": "GET", "url": "https://example.com", "auth": {"type": "basic", "basic": null}})
        )]),
    );
    let imported = value_imported("auth-v21-null", &value, ImportMode::Strict);
    assert!(
        first_request(&imported.collection)
            .authentication
            .as_ref()
            .unwrap()
            .properties
            .is_empty()
    );
}

#[test]
fn v21_authentication_attributes_cover_typed_values() {
    let value = v21_collection(
        "V21 auth",
        json!([request_item(
            "Request",
            json!({
                "method": "GET", "url": "https://example.com",
                "auth": {"type": "basic", "basic": [
                    {"key": "bool-true", "value": "TRUE", "type": "boolean"},
                    {"key": "bool-false", "value": "false", "type": "boolean"},
                    {"key": "bool-string", "value": "maybe", "type": "boolean"},
                    {"key": "num", "value": 12, "type": "number"},
                    {"key": "str", "value": "{{$random}}", "type": "string"},
                    {"key": "any", "value": [1, 2], "type": "any"},
                    {"key": "default", "value": {"a": 1}, "type": "default"}
                ]}
            })
        )]),
    );
    let imported = value_imported("auth-v21-attrs", &value, ImportMode::AllowPartial);
    for (key, expected) in [
        ("bool-true", AuthenticationValue::Boolean(true)),
        ("bool-false", AuthenticationValue::Boolean(false)),
        (
            "bool-string",
            AuthenticationValue::String("maybe".to_owned()),
        ),
        ("num", AuthenticationValue::Number("12".to_owned())),
        ("str", AuthenticationValue::String("{{$random}}".to_owned())),
    ] {
        assert_eq!(auth_property(&imported, key), &expected);
    }
    assert!(matches!(
        auth_property(&imported, "any"),
        AuthenticationValue::Sequence(_)
    ));
    assert!(matches!(
        auth_property(&imported, "default"),
        AuthenticationValue::Object(_)
    ));
    assert!(has_diagnostic(&imported, "dynamic_variable_unsupported"));
}

#[test]
fn v21_authentication_attributes_cover_defaults_metadata_and_unknown_types() {
    let value = v21_collection(
        "V21 auth",
        json!([request_item(
            "Request",
            json!({
                "method": "GET", "url": "https://example.com",
                "auth": {"type": "basic", "basic": [
                    {"key": "none", "value": "plain"},
                    {"key": "unknown", "value": 3, "type": "timestamp"},
                    {"key": "extra", "value": "v", "extra": 1, "ignore": null}
                ]}
            })
        )]),
    );
    let imported = value_imported("auth-v21-meta", &value, ImportMode::AllowPartial);
    assert_eq!(
        auth_property(&imported, "none"),
        &AuthenticationValue::String("plain".to_owned())
    );
    assert_eq!(
        auth_property(&imported, "unknown"),
        &AuthenticationValue::Number("3".to_owned())
    );
    assert!(has_diagnostic(&imported, "unsupported_auth_value_type"));
    assert!(has_diagnostic(&imported, "unknown_field"));
}

#[test]
fn authentication_input_errors_are_reported() {
    for request in [
        json!({"method": "GET", "url": "https://example.com", "auth": "basic"}),
        json!({"method": "GET", "url": "https://example.com", "auth": {"basic": {}}}),
        json!({"method": "GET", "url": "https://example.com", "auth": {"type": "basic", "basic": ["bad"]}}),
        json!({"method": "GET", "url": "https://example.com", "auth": {"type": "basic", "basic": [{"value": "x"}]}}),
    ] {
        let value = v21_collection("Bad auth", json!([request_item("Request", request)]));
        assert_invalid_collection("bad-auth", &value);
    }
    let wrong_v2 = v2_collection(
        "Wrong v2 auth",
        json!([request_item(
            "Request",
            json!({"method": "GET", "url": "https://example.com", "auth": {"type": "basic", "basic": []}})
        )]),
    );
    assert_invalid_collection("wrong-v2", &wrong_v2);
    let wrong_v21 = v21_collection(
        "Wrong v21 auth",
        json!([request_item(
            "Request",
            json!({"method": "GET", "url": "https://example.com", "auth": {"type": "basic", "basic": {}}})
        )]),
    );
    assert_invalid_collection("wrong-v21", &wrong_v21);
}

#[test]
fn variable_conversion_covers_declared_types() {
    let value = v21_variables(
        "Variables",
        json!([
            {"key": "string", "value": "hello", "type": "string"},
            {"key": "number", "value": "25", "type": "number"},
            {"key": "boolean", "value": "true", "type": "boolean"},
            {"key": "object", "value": {"a": 1}, "type": "object"},
            {"key": "null", "value": null, "type": "string"}
        ]),
    );
    let imported = value_imported("variables-declared", &value, ImportMode::Strict);
    let variables = &imported.collection.environments.first().unwrap().variables;
    assert_string_variable(variables, 0, "hello");
    assert_typed_variable(variables, 1, &VariableValueType::Number, "25");
    assert_typed_variable(variables, 2, &VariableValueType::Boolean, "true");
    assert_eq!(
        typed_variable_parts(variable_at(variables, 3)).map(|(kind, _)| kind),
        Some(&VariableValueType::Object)
    );
    assert_eq!(
        typed_variable_parts(variable_at(variables, 4)).map(|(kind, _)| kind),
        Some(&VariableValueType::Null)
    );
}

#[test]
fn variable_conversion_covers_inferred_types() {
    let value = v21_variables(
        "Variables",
        json!([
            {"key": "any", "value": [1, 2], "type": "any"},
            {"key": "default", "value": "plain", "type": "default"},
            {"key": "unsupported", "value": "raw", "type": "timestamp"},
            {"key": "inferred-string", "value": "{{$random}}"},
            {"key": "inferred-number", "value": 7},
            {"key": "inferred-bool", "value": false},
            {"key": "inferred-object", "value": {"k": 1}},
            {"id": "id-only", "value": true},
            {"key": "null-inferred", "value": null}
        ]),
    );
    let imported = value_imported("variables-inferred", &value, ImportMode::AllowPartial);
    let variables = &imported.collection.environments.first().unwrap().variables;
    assert_eq!(
        typed_variable_parts(variable_at(variables, 0)).map(|(kind, _)| kind),
        Some(&VariableValueType::Object)
    );
    assert_string_variable(variables, 1, "plain");
    assert_string_variable(variables, 2, "raw");
    assert_string_variable(variables, 3, "{{$random}}");
    assert_typed_variable(variables, 4, &VariableValueType::Number, "7");
    assert_typed_variable(variables, 5, &VariableValueType::Boolean, "false");
    assert_eq!(
        typed_variable_parts(variable_at(variables, 6)).map(|(kind, _)| kind),
        Some(&VariableValueType::Object)
    );
    assert_eq!(variable_at(variables, 7).name.as_deref(), Some("id-only"));
    assert_eq!(
        typed_variable_parts(variable_at(variables, 8)).map(|(kind, _)| kind),
        Some(&VariableValueType::Null)
    );
    assert!(has_diagnostic(&imported, "unsupported_variable_type"));
    assert!(has_diagnostic(&imported, "dynamic_variable_unsupported"));
}

#[test]
fn variable_conversion_reports_metadata_and_errors() {
    let duplicate = v21_variables(
        "Variables",
        json!([{"key": "one", "value": "x"}, {"key": "one", "value": "y"}]),
    );
    assert_invalid_collection("duplicate-var", &duplicate);
    let missing = v21_variables("Missing", json!([{"value": "x"}]));
    assert_invalid_collection("missing-var", &missing);
}
#[test]
fn variable_conversion_reports_metadata() {
    let metadata = v21_variables(
        "Metadata",
        json!([{"key": "one", "value": "x", "system": true, "description": {"content": "desc"}, "extra": 1, "ignore": null}]),
    );
    let imported = value_imported("var-meta", &metadata, ImportMode::AllowPartial);
    assert!(has_diagnostic(&imported, "unsupported_field"));
    assert!(has_diagnostic(&imported, "unsupported_description"));
    assert!(has_diagnostic(&imported, "unknown_field"));
    assert!(imported.collection_variables_environment.is_some());
}

#[test]
fn body_conversion_covers_raw_and_urlencoded_bodies() {
    let items = json!([
        request_item(
            "No body",
            json!({"method": "GET", "url": "https://example.com", "body": null})
        ),
        request_item(
            "Raw",
            json!({"method": "POST", "url": "https://example.com", "body": {"mode": "raw", "raw": "hello", "options": {"raw": {"language": "json"}}}})
        ),
        request_item(
            "Form",
            json!({"method": "POST", "url": "https://example.com", "body": {"mode": "urlencoded", "urlencoded": [{"key": "a", "value": true, "disabled": true, "description": "d", "extra": 1}]}})
        )
    ]);
    let imported = value_imported(
        "bodies-raw",
        &v21_collection("Bodies", items),
        ImportMode::AllowPartial,
    );
    let requests = requests_from(&imported);
    assert!(requests.first().unwrap().body.is_none());
    assert!(matches!(
        requests.get(1).unwrap().body,
        Some(RequestBody::Single(Body::Raw(_)))
    ));
    assert!(matches!(
        requests.get(2).unwrap().body,
        Some(RequestBody::Single(Body::FormUrlEncoded(_)))
    ));
    assert!(has_diagnostic(&imported, "unsupported_description"));
}

#[test]
fn body_conversion_covers_multipart_bodies() {
    let items = json!([request_item(
        "Multipart",
        json!({"method": "POST", "url": "https://example.com", "body": {
            "mode": "formdata", "formdata": [
                {"key": "t", "value": 3, "type": "text", "contentType": "text/plain", "disabled": true, "description": "d", "extra": 1},
                {"key": "f1", "src": "one.png", "type": "file"},
                {"key": "f2", "src": ["a.png", "b.png"], "type": "file"},
                {"key": "f3", "src": null, "type": "file"},
                {"key": "f4", "src": 4, "type": "file"}
            ]
        }})
    )]);
    let imported = value_imported(
        "bodies-multipart",
        &v21_collection("Bodies", items),
        ImportMode::AllowPartial,
    );
    let requests = requests_from(&imported);
    if let Some(RequestBody::Single(Body::Multipart(parts))) = &requests.first().unwrap().body {
        assert_eq!(parts.len(), 5);
        assert_eq!(parts.first().unwrap().kind, MultipartPartKind::Text);
        assert_eq!(
            parts.first().unwrap().value,
            probe_core::MultipartValue::Single("3".to_owned())
        );
        assert_eq!(parts.get(1).unwrap().kind, MultipartPartKind::File);
        assert!(matches!(
            parts.get(2).unwrap().value,
            probe_core::MultipartValue::Multiple(_)
        ));
        assert!(matches!(
            parts.get(3).unwrap().value,
            probe_core::MultipartValue::Multiple(_)
        ));
        assert!(matches!(
            parts.get(4).unwrap().value,
            probe_core::MultipartValue::Single(_)
        ));
    }
    assert!(has_diagnostic(&imported, "unsupported_description"));
}

#[test]
fn body_conversion_preserves_multipart_file_paths() {
    let items = json!([request_item(
        "Multipart",
        json!({"method": "POST", "url": "https://example.com", "body": {
            "mode": "formdata", "formdata": [
                {"key": "f1", "src": "one.png", "type": "file"},
                {"key": "f2", "src": ["a.png", "b.png"], "type": "file"},
                {"key": "f3", "src": null, "type": "file"},
                {"key": "f4", "src": 4, "type": "file"}
            ]
        }})
    )]);
    let imported = value_imported(
        "bodies-multipart-paths",
        &v21_collection("Bodies", items),
        ImportMode::AllowPartial,
    );
    let requests = requests_from(&imported);
    let Some(RequestBody::Single(Body::Multipart(parts))) = &requests.first().unwrap().body else {
        return;
    };
    assert_eq!(
        parts.first().unwrap().value,
        probe_core::MultipartValue::Single("one.png".to_owned())
    );
    assert_eq!(
        parts.get(1).unwrap().value,
        probe_core::MultipartValue::Multiple(vec!["a.png".to_owned(), "b.png".to_owned()])
    );
    assert_eq!(
        parts.get(2).unwrap().value,
        probe_core::MultipartValue::Multiple(vec![])
    );
    assert_eq!(
        parts.get(3).unwrap().value,
        probe_core::MultipartValue::Single("4".to_owned())
    );
}

#[test]
fn body_conversion_covers_file_bodies() {
    let embedded = v21_collection(
        "Bodies",
        json!([request_item(
            "File",
            json!({"method": "PUT", "url": "https://example.com", "body": {"mode": "file", "file": {"src": "payload.bin", "content": "embedded", "extra": 1}}})
        )]),
    );
    let imported = value_imported("bodies-file", &embedded, ImportMode::AllowPartial);
    assert!(matches!(
        requests_from(&imported).first().unwrap().body,
        Some(RequestBody::Single(Body::File(_)))
    ));
    assert!(has_diagnostic(&imported, "unsupported_embedded_file"));
    assert!(has_diagnostic(&imported, "file_relink_required"));
    assert!(has_diagnostic(&imported, "unknown_field"));
}

#[test]
fn body_conversion_empty_file_content_has_no_embedded_diagnostic() {
    let empty = v21_collection(
        "Bodies",
        json!([request_item(
            "Empty file",
            json!({"method": "PUT", "url": "https://example.com", "body": {"mode": "file", "file": {"content": ""}}})
        )]),
    );
    let imported = value_imported("bodies-empty-file", &empty, ImportMode::Strict);
    assert!(matches!(
        requests_from(&imported).first().unwrap().body,
        Some(RequestBody::Single(Body::File(_)))
    ));
}

#[test]
fn body_conversion_covers_graphql_and_raw_languages() {
    let items = json!([
        request_item(
            "GraphQL",
            json!({"method": "POST", "url": "https://example.com", "body": {"mode": "graphql", "graphql": {"q": 1}}})
        ),
        request_item(
            "XML",
            json!({"method": "POST", "url": "https://example.com", "body": {"mode": "raw", "raw": "x", "options": {"raw": {"language": "xml"}}}})
        ),
        request_item(
            "SPARQL",
            json!({"method": "POST", "url": "https://example.com", "body": {"mode": "raw", "raw": "x", "options": {"raw": {"language": "sparql"}}}})
        ),
        request_item(
            "Text",
            json!({"method": "POST", "url": "https://example.com", "body": {"mode": "raw", "raw": "x", "options": {"raw": {"language": "text"}}}})
        )
    ]);
    let imported = value_imported(
        "body-languages",
        &v21_collection("Bodies", items),
        ImportMode::Strict,
    );
    assert!(
        requests_from(&imported)
            .iter()
            .all(|request| matches!(request.body, Some(RequestBody::Single(Body::Raw(_)))))
    );
}

#[test]
fn body_conversion_covers_disabled_missing_and_unknown_modes() {
    let items = json!([
        request_item(
            "Disabled",
            json!({"method": "POST", "url": "https://example.com", "body": {"mode": "raw", "raw": "x", "disabled": true}})
        ),
        request_item(
            "No mode",
            json!({"method": "POST", "url": "https://example.com", "body": {"raw": "x"}})
        ),
        request_item(
            "Unknown mode",
            json!({"method": "POST", "url": "https://example.com", "body": {"mode": "unknown"}})
        )
    ]);
    let imported = value_imported(
        "body-modes",
        &v21_collection("Bodies", items),
        ImportMode::AllowPartial,
    );
    let requests = requests_from(&imported);
    for index in 0..3 {
        assert!(requests.get(index).unwrap().body.is_none());
    }
    assert!(has_diagnostic(&imported, "unsupported_body_state"));
    assert!(has_diagnostic(&imported, "unsupported_body_type"));
    let invalid = v21_collection(
        "Invalid body",
        json!([request_item(
            "Request",
            json!({"method": "POST", "url": "https://example.com", "body": 7})
        )]),
    );
    assert_invalid_collection("invalid-body", &invalid);
}

#[test]
fn body_diagnostics_cover_options_and_language() {
    let items = json!([
        request_item(
            "Non-raw options",
            json!({"method": "POST", "url": "https://example.com", "body": {"mode": "urlencoded", "options": {"x": 1}}})
        ),
        request_item(
            "Non-object options",
            json!({"method": "POST", "url": "https://example.com", "body": {"mode": "raw", "options": "bad"}})
        ),
        request_item(
            "Unknown option",
            json!({"method": "POST", "url": "https://example.com", "body": {"mode": "raw", "raw": "x", "options": {"other": 1, "ignored": null}}})
        ),
        request_item(
            "Raw non-object",
            json!({"method": "POST", "url": "https://example.com", "body": {"mode": "raw", "raw": "x", "options": {"raw": ["bad"]}}})
        ),
        request_item(
            "Raw unknown language",
            json!({"method": "POST", "url": "https://example.com", "body": {"mode": "raw", "raw": "x", "options": {"raw": {"language": "yaml", "other": 2, "ignored": false}}}})
        ),
        request_item(
            "Raw options skipped",
            json!({"method": "POST", "url": "https://example.com", "body": {"mode": "raw", "raw": "x", "options": {"raw": {}}}})
        )
    ]);
    let imported = value_imported(
        "body-options",
        &v21_collection("Bodies", items),
        ImportMode::AllowPartial,
    );
    assert!(has_diagnostic(&imported, "unsupported_body_options"));
    assert!(has_diagnostic(&imported, "unknown_field"));
    assert!(has_diagnostic(&imported, "unsupported_raw_language"));
}

#[test]
fn body_diagnostics_cover_inactive_data() {
    let items = json!([
        request_item(
            "Inactive fields",
            json!({"method": "POST", "url": "https://example.com", "body": {
                "mode": "raw", "raw": "x", "urlencoded": [{"key": "a", "value": "b"}],
                "formdata": [{"key": "a", "value": "b"}], "file": {"src": "a"}, "graphql": {"q": 1}
            }})
        ),
        request_item(
            "Inactive raw",
            json!({"method": "POST", "url": "https://example.com", "body": {"mode": "urlencoded", "urlencoded": [], "raw": "old"}})
        )
    ]);
    let imported = value_imported(
        "body-inactive",
        &v21_collection("Bodies", items),
        ImportMode::AllowPartial,
    );
    assert!(has_diagnostic(&imported, "inactive_body_data"));
    assert!(
        imported
            .diagnostics
            .iter()
            .filter(|d| d.code == "inactive_body_data")
            .count()
            >= 5
    );
}

#[test]
fn body_options_ignore_falsy_unknown_fields() {
    let items = json!([request_item(
        "Falsy",
        json!({"method": "POST", "url": "https://example.com", "body": {
            "mode": "raw", "raw": "x", "options": {"raw": {"language": "json", "ignoredNull": null, "ignoredFalse": false, "ignoredEmpty": ""}}
        }})
    )]);
    let imported = value_imported(
        "body-falsy-options",
        &v21_collection("Bodies", items),
        ImportMode::Strict,
    );
    assert!(!has_diagnostic(&imported, "unknown_field"));
}

#[test]
fn bundled_save_reload_preserves_imported_semantics_and_environment() {
    let imported = inspect_postman_source(fixture("collection-v2.1.json"))
        .unwrap()
        .convert(ImportMode::Strict)
        .unwrap();
    let destination = TempOutput::new("roundtrip.yml");
    let loaded =
        create_bundled_workspace_from_collection(destination.path(), &imported.collection).unwrap();
    let workspace = loaded.workspace();
    assert_eq!(workspace.metadata(), &imported.collection.metadata);
    assert_eq!(workspace.request_count(), 1);
    assert_eq!(workspace.folder_count(), 1);
    assert_eq!(workspace.environments(), imported.collection.environments);
    let WorkspaceItemRef::Folder(folder_key) = workspace.root_items().first().unwrap() else {
        return;
    };
    let folder = workspace.folder(*folder_key).unwrap();
    let WorkspaceItemRef::Request(request_key) = folder.children.first().unwrap() else {
        return;
    };
    let request = workspace.request(*request_key).unwrap();
    let source_folder = imported
        .collection
        .items
        .first()
        .and_then(as_folder)
        .unwrap();
    let source_request = source_folder.items.first().and_then(as_request).unwrap();
    assert_eq!(request, source_request);
}

#[test]
fn diagnose_helpers_cover_description_and_version_variants() {
    for (description, version) in [
        (json!("text"), json!("version")),
        (
            json!({"content": "object"}),
            json!({"major": 2, "minor": 3, "patch": 4, "identifier": "rc1"}),
        ),
        (json!([]), json!({"major": 2, "minor": 3})),
        (json!(true), json!(null)),
    ] {
        let value = json!({
            "info": {"name": "Helpers", "schema": "https://schema.getpostman.com/json/collection/v2.1.0/collection.json", "description": description, "version": version},
            "item": []
        });
        let imported = inspect_value("helpers", &value)
            .unwrap()
            .convert(ImportMode::Strict)
            .unwrap();
        assert!(imported.collection.metadata.name.is_some());
    }
}

#[test]
fn import_error_display_diagnostics_and_source_cover_variants() {
    let invalid = PostmanImportError::Invalid("bad".to_owned());
    assert_eq!(invalid.to_string(), "bad");
    assert!(invalid.diagnostics().is_none());
    assert!(Error::source(&invalid).is_none());
    let io = PostmanImportError::Io {
        path: PathBuf::from("missing.json"),
        source: std::io::Error::new(std::io::ErrorKind::NotFound, "gone"),
    };
    assert!(io.to_string().contains("cannot read missing.json"));
    assert!(Error::source(&io).is_some());
    let diagnostic = lossy_import_diagnostic("code", "request", Some("id"), None, "message");
    let unsupported = PostmanImportError::Unsupported(vec![diagnostic]);
    assert_eq!(
        unsupported.diagnostics().map(<[ImportDiagnostic]>::len),
        Some(1)
    );
    assert!(unsupported.to_string().contains("1 item(s)"));
    assert!(Error::source(&unsupported).is_none());
}

#[test]
fn inspect_postman_source_is_total_over_fixed_seed_corpus() {
    let file = TempOutput::new("totality.json");
    let mut seed = 0x504f_5354_4d41_4e31;
    for index in 0..2_048 {
        let content = totality_case(index, &mut seed);
        fs::write(file.path(), content).unwrap();
        // Totality boundary: arbitrary malformed JSON input must return an error, never panic.
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            drop(inspect_postman_source(file.path()));
        }));
        assert!(
            result.is_ok(),
            "Postman inspect panicked for corpus case {index}"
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

const FIXED_TOTALITY_CASES: [&str; 9] = ["", "\n", "{", "[]", "", "{\"a\":1,\"a\":2}", "", "", ""];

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

fn nested_array_totality(seed: &mut u64) -> String {
    let depth = 1 + bounded_totality(seed, 64);
    format!("{}0{}", "[".repeat(depth), "]".repeat(depth))
}

fn boolean_totality(seed: &mut u64) -> String {
    if next_totality(seed) & 1 == 0 {
        "yes\n".to_owned()
    } else {
        "on\n".to_owned()
    }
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
