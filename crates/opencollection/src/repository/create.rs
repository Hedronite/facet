use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
};

use atomic_write_file::AtomicWriteFile;
use probe_core::{
    Author, CollectionItem, CollectionMetadata, Environment, EnvironmentVariable, Folder,
    HttpRequest, ItemMetadata, RequestSettings, SecretVariable,
};
use serde::Serialize;
use serde_yaml_ng::{Mapping, Value};

use super::environment::new_environment_variable_value;
use super::new_file::{NewFileError, write_new_file};
use super::yaml::{
    authentication_value, header_value, map, path_parameter_value, query_parameter_value,
    request_body_value, string_key,
};
use super::{CreateError, LoadedWorkspace, load_workspace, load_workspace_from_str};

/// Policy controlling whether workspace creation may replace an existing file.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ReplacePolicy {
    /// Refuse to overwrite an existing destination.
    RefuseExisting,
    /// Replace an existing destination file.
    ReplaceExisting,
}

impl ReplacePolicy {
    const fn replaces(self) -> bool {
        matches!(self, Self::ReplaceExisting)
    }
}

/// Creates an empty bundled OpenCollection YAML file at `path` and loads it.
///
/// When `path` has no extension, `.yml` is appended. `name` overrides the collection
/// title; otherwise the file stem is used. Existing files are left unchanged unless
/// `policy` requests replacement. Directories are rejected.
///
/// # Errors
///
/// Returns [`CreateError`] if the destination is a directory, already exists under
/// [`ReplacePolicy::RefuseExisting`], cannot be written, or cannot be loaded back.
pub fn create_bundled_workspace(
    path: impl AsRef<Path>,
    name: Option<&str>,
    policy: ReplacePolicy,
) -> Result<LoadedWorkspace, CreateError> {
    let path = with_yaml_extension(path.as_ref());
    ensure_create_destination(&path, policy)?;
    let collection_name = collection_name_from_path(&path, name);
    let source = bundled_collection_yaml(&collection_name)?;
    write_collection_file(&path, source.as_bytes())?;
    load_workspace(&path).map_err(CreateError::Load)
}

fn ensure_create_destination(path: &Path, policy: ReplacePolicy) -> Result<(), CreateError> {
    if path.is_dir() {
        return Err(CreateError::IsDirectory(path.to_owned()));
    }
    if path.exists() && !policy.replaces() {
        return Err(CreateError::AlreadyExists(path.to_owned()));
    }
    Ok(())
}

/// Creates a bundled OpenCollection workspace from a domain collection.
///
/// The destination is written atomically and is never overwritten. The resulting
/// document is loaded again before success is returned, so callers never receive a
/// workspace that the repository itself cannot read.
///
/// # Errors
///
/// Returns [`CreateError`] if the destination is a directory or already exists, if
/// the collection cannot be serialized or validated, or if the new file cannot be
/// written or loaded back.
pub fn create_bundled_workspace_from_collection(
    path: impl AsRef<Path>,
    collection: &probe_core::Collection,
) -> Result<LoadedWorkspace, CreateError> {
    let path = with_yaml_extension(path.as_ref());
    if path.is_dir() {
        return Err(CreateError::IsDirectory(path));
    }
    let document = bundled_collection_value(collection);
    let source = serde_yaml_ng::to_string(&document).map_err(CreateError::Serialize)?;
    let source = source.strip_prefix("---\n").unwrap_or(&source);
    // Validate the complete document before creating the destination. This keeps
    // conversion errors from leaving a newly-created but unusable collection behind.
    load_workspace_from_str(source).map_err(CreateError::Load)?;
    write_new_collection_file(&path, source.as_bytes())?;
    load_workspace(&path).map_err(CreateError::Load)
}

/// Writes a completed document to a previously nonexistent path without ever
/// replacing a concurrently-created destination.
///
/// A temporary file is fully flushed before it is hard-linked into place. Creating
/// the final link is an atomic create-if-absent operation on the destination
/// filesystem, unlike an atomic rename which would replace an existing path.
fn write_new_collection_file(path: &Path, contents: &[u8]) -> Result<(), CreateError> {
    match write_new_file(path, contents) {
        Ok(()) => Ok(()),
        Err(NewFileError::AlreadyExists) => Err(CreateError::AlreadyExists(path.to_owned())),
        Err(NewFileError::Io(source)) => Err(CreateError::Io {
            path: path.to_owned(),
            source,
        }),
    }
}

fn with_yaml_extension(path: &Path) -> PathBuf {
    match path.extension().and_then(|extension| extension.to_str()) {
        Some(extension)
            if extension.eq_ignore_ascii_case("yml") || extension.eq_ignore_ascii_case("yaml") =>
        {
            path.to_owned()
        }
        Some(_) => path.to_owned(),
        None => path.with_extension("yml"),
    }
}

fn collection_name_from_path(path: &Path, name: Option<&str>) -> String {
    if let Some(name) = name.map(str::trim).filter(|name| !name.is_empty()) {
        return name.to_owned();
    }
    path.file_stem()
        .and_then(|stem| stem.to_str())
        .map(str::trim)
        .filter(|stem| !stem.is_empty())
        .unwrap_or("Collection")
        .to_owned()
}

fn bundled_collection_yaml(name: &str) -> Result<String, CreateError> {
    let document = NewBundledCollection {
        opencollection: "1.0.0",
        info: NewCollectionInfo { name },
        bundled: true,
    };
    let yaml = serde_yaml_ng::to_string(&document).map_err(CreateError::Serialize)?;
    Ok(yaml
        .strip_prefix("---\n")
        .unwrap_or(&yaml)
        .trim_start()
        .to_owned())
}

fn write_collection_file(path: &Path, contents: &[u8]) -> Result<(), CreateError> {
    let map_io = |source| CreateError::Io {
        path: path.to_owned(),
        source,
    };
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
        && !parent.exists()
    {
        fs::create_dir_all(parent).map_err(map_io)?;
    }
    let mut file = AtomicWriteFile::open(path).map_err(map_io)?;
    file.write_all(contents).map_err(map_io)?;
    file.sync_all().map_err(map_io)?;
    file.commit().map_err(map_io)?;
    Ok(())
}

#[derive(Serialize)]
struct NewBundledCollection<'a> {
    opencollection: &'a str,
    info: NewCollectionInfo<'a>,
    bundled: bool,
}

#[derive(Serialize)]
struct NewCollectionInfo<'a> {
    name: &'a str,
}

fn bundled_collection_value(collection: &probe_core::Collection) -> Value {
    let mut root = Mapping::new();
    root.insert(
        string_key("opencollection"),
        Value::String("1.0.0".to_owned()),
    );
    root.insert(
        string_key("info"),
        collection_info_value(&collection.metadata),
    );
    root.insert(string_key("bundled"), Value::Bool(true));
    if !collection.environments.is_empty() {
        root.insert(
            string_key("config"),
            map([(
                "environments",
                Value::Sequence(
                    collection
                        .environments
                        .iter()
                        .map(environment_value)
                        .collect(),
                ),
            )]),
        );
    }
    root.insert(
        string_key("items"),
        Value::Sequence(collection.items.iter().map(collection_item_value).collect()),
    );
    Value::Mapping(root)
}

fn insert_optional_string(mapping: &mut Mapping, key: &str, value: Option<&str>) {
    if let Some(value) = value {
        mapping.insert(string_key(key), Value::String(value.to_owned()));
    }
}

fn collection_info_value(metadata: &CollectionMetadata) -> Value {
    let mut info = Mapping::new();
    insert_optional_string(&mut info, "name", metadata.name.as_deref());
    insert_optional_string(&mut info, "summary", metadata.summary.as_deref());
    insert_optional_string(&mut info, "version", metadata.version.as_deref());
    if !metadata.authors.is_empty() {
        info.insert(
            string_key("authors"),
            Value::Sequence(metadata.authors.iter().map(author_value).collect()),
        );
    }
    Value::Mapping(info)
}

fn author_value(author: &Author) -> Value {
    let mut value = Mapping::new();
    insert_optional_string(&mut value, "name", author.name.as_deref());
    insert_optional_string(&mut value, "email", author.email.as_deref());
    insert_optional_string(&mut value, "url", author.url.as_deref());
    Value::Mapping(value)
}

fn collection_item_value(item: &CollectionItem) -> Value {
    match item {
        CollectionItem::Folder(folder) => folder_item_value(folder),
        CollectionItem::HttpRequest(request) => http_request_item_value(request),
        _ => Value::Null,
    }
}

fn folder_item_value(folder: &Folder) -> Value {
    let mut item = item_info_value(&folder.metadata, "folder");
    item.insert(
        string_key("items"),
        Value::Sequence(folder.items.iter().map(collection_item_value).collect()),
    );
    Value::Mapping(item)
}

fn http_request_item_value(request: &HttpRequest) -> Value {
    let mut item = item_info_value(&request.metadata, "http");
    item.insert(
        string_key("http"),
        Value::Mapping(request_http_value(request)),
    );
    if let Some(settings) = request_settings_value(&request.settings) {
        item.insert(string_key("settings"), settings);
    }
    Value::Mapping(item)
}

fn request_http_value(request: &HttpRequest) -> Mapping {
    let mut http = Mapping::new();
    insert_optional_string(&mut http, "method", request.method.as_deref());
    insert_optional_string(&mut http, "url", request.url.as_deref());
    if !request.headers.is_empty() {
        http.insert(
            string_key("headers"),
            Value::Sequence(request.headers.iter().map(header_value).collect()),
        );
    }
    let parameters = request_parameters_value(request);
    if !parameters.is_empty() {
        http.insert(string_key("params"), Value::Sequence(parameters));
    }
    if let Some(body) = &request.body {
        http.insert(string_key("body"), request_body_value(body));
    }
    if let Some(authentication) = &request.authentication {
        http.insert(string_key("auth"), authentication_value(authentication));
    }
    http
}

fn request_parameters_value(request: &HttpRequest) -> Vec<Value> {
    request
        .query_parameters
        .iter()
        .map(query_parameter_value)
        .chain(request.path_parameters.iter().map(path_parameter_value))
        .collect()
}

fn item_info_value(metadata: &ItemMetadata, item_type: &str) -> Mapping {
    let mut info = Mapping::new();
    info.insert(string_key("type"), Value::String(item_type.to_owned()));
    insert_optional_string(&mut info, "name", metadata.name.as_deref());
    if let Some(sequence) = metadata.sequence
        && let Ok(value) = serde_yaml_ng::to_value(sequence)
    {
        info.insert(string_key("seq"), value);
    }
    let mut item = Mapping::new();
    item.insert(string_key("info"), Value::Mapping(info));
    item
}

fn request_settings_value(settings: &RequestSettings) -> Option<Value> {
    let mut value = Mapping::new();
    if let Some(timeout) = settings.timeout
        && let Ok(timeout) = serde_yaml_ng::to_value(timeout.as_secs_f64() * 1000.0)
    {
        value.insert(string_key("timeout"), timeout);
    }
    if let Some(follow_redirects) = settings.follow_redirects {
        value.insert(string_key("followRedirects"), Value::Bool(follow_redirects));
    }
    if let Some(max_redirects) = settings.max_redirects
        && let Ok(max_redirects) = serde_yaml_ng::to_value(max_redirects)
    {
        value.insert(string_key("maxRedirects"), max_redirects);
    }
    (!value.is_empty()).then(|| Value::Mapping(value))
}

pub(super) fn environment_value(environment: &Environment) -> Value {
    let mut value = Mapping::new();
    value.insert(string_key("name"), Value::String(environment.name.clone()));
    insert_optional_string(&mut value, "color", environment.color.as_deref());
    insert_optional_string(&mut value, "extends", environment.extends.as_deref());
    insert_optional_string(
        &mut value,
        "dotEnvFilePath",
        environment.dot_env_file_path.as_deref(),
    );
    if !environment.variables.is_empty() {
        value.insert(
            string_key("variables"),
            Value::Sequence(
                environment
                    .variables
                    .iter()
                    .map(environment_variable_value)
                    .collect(),
            ),
        );
    }
    Value::Mapping(value)
}

fn environment_variable_value(variable: &EnvironmentVariable) -> Value {
    match variable {
        EnvironmentVariable::Plain(variable) => new_environment_variable_value(variable),
        EnvironmentVariable::Secret(variable) => secret_environment_variable_value(variable),
        _ => Value::Null,
    }
}

fn secret_environment_variable_value(variable: &SecretVariable) -> Value {
    let mut value = Mapping::new();
    insert_optional_string(&mut value, "name", variable.name.as_deref());
    value.insert(string_key("secret"), Value::Bool(true));
    if let Some(kind) = &variable.value_type {
        value.insert(string_key("type"), Value::String(kind.as_str().to_owned()));
    }
    if variable.disabled {
        value.insert(string_key("disabled"), Value::Bool(true));
    }
    Value::Mapping(value)
}

#[cfg(test)]
mod tests {
    use super::*;
    use probe_core::{
        Authentication, AuthenticationKind, Body, BodyVariant, Collection, CollectionMetadata,
        Environment, EnvironmentVariable, FileReference, FormField, Header, MultipartPart,
        MultipartPartKind, MultipartValue, QueryParameter, RawBody, RawBodyKind, RequestBody,
        Variable, VariableValue, VariableValueSet, VariableValueType,
    };

    #[test]
    fn environment_variable_value_serializes_plain() {
        let plain = EnvironmentVariable::Plain(Variable {
            name: Some("base".to_owned()),
            value: Some(VariableValueSet::Single(VariableValue::String(
                "https://a.test".to_owned(),
            ))),
            disabled: false,
        });
        let plain_yaml = environment_variable_value(&plain);
        assert_eq!(plain_yaml.get("name").and_then(Value::as_str), Some("base"));
        assert_eq!(
            plain_yaml.get("value").and_then(Value::as_str),
            Some("https://a.test")
        );
    }

    #[test]
    fn environment_variable_value_serializes_secret() {
        let secret = EnvironmentVariable::Secret(SecretVariable {
            name: Some("token".to_owned()),
            value_type: Some(VariableValueType::String),
            disabled: true,
        });
        let secret_yaml = environment_variable_value(&secret);
        assert_eq!(
            secret_yaml.get("name").and_then(Value::as_str),
            Some("token")
        );
        assert_eq!(
            secret_yaml.get("secret").and_then(Value::as_bool),
            Some(true)
        );
        assert_eq!(
            secret_yaml.get("type").and_then(Value::as_str),
            Some("string")
        );
        assert_eq!(
            secret_yaml.get("disabled").and_then(Value::as_bool),
            Some(true)
        );
        let bare_secret = EnvironmentVariable::Secret(SecretVariable {
            name: None,
            value_type: None,
            disabled: false,
        });
        let bare_yaml = environment_variable_value(&bare_secret);
        assert_eq!(bare_yaml.get("secret").and_then(Value::as_bool), Some(true));
        assert!(bare_yaml.get("name").is_none());
    }

    fn sample_metadata() -> CollectionMetadata {
        CollectionMetadata {
            name: Some("Full".to_owned()),
            summary: Some("Summary".to_owned()),
            version: Some("1.0".to_owned()),
            authors: vec![
                Author {
                    name: Some("A".to_owned()),
                    email: Some("a@example.com".to_owned()),
                    url: Some("https://a.example".to_owned()),
                },
                Author {
                    name: None,
                    email: None,
                    url: None,
                },
            ],
        }
    }

    fn sample_request_body() -> RequestBody {
        RequestBody::Variants(vec![BodyVariant {
            title: "json".to_owned(),
            selected: true,
            body: Body::Raw(RawBody {
                kind: RawBodyKind::Json,
                data: "{}".to_owned(),
            }),
        }])
    }

    fn sample_authentication() -> Authentication {
        let mut properties = std::collections::BTreeMap::new();
        properties.insert(
            "token".to_owned(),
            probe_core::AuthenticationValue::String("t".to_owned()),
        );
        Authentication {
            kind: AuthenticationKind::Bearer,
            properties,
        }
    }

    fn sample_request() -> HttpRequest {
        HttpRequest {
            metadata: ItemMetadata {
                name: Some("Request".to_owned()),
                sequence: Some(2.0),
            },
            method: Some("POST".to_owned()),
            url: Some("https://example.com".to_owned()),
            headers: vec![Header {
                name: "X-Test".to_owned(),
                value: "1".to_owned(),
                disabled: true,
            }],
            query_parameters: vec![QueryParameter {
                name: "q".to_owned(),
                value: "1".to_owned(),
                disabled: false,
            }],
            path_parameters: vec![QueryParameter {
                name: "id".to_owned(),
                value: "2".to_owned(),
                disabled: true,
            }],
            body: Some(sample_request_body()),
            authentication: Some(sample_authentication()),
            settings: RequestSettings {
                timeout: Some(std::time::Duration::from_millis(1500)),
                follow_redirects: Some(false),
                max_redirects: Some(5),
            },
        }
    }

    fn body_request(body: Body) -> HttpRequest {
        HttpRequest {
            body: Some(RequestBody::Single(body)),
            ..HttpRequest::default()
        }
    }

    fn sample_items() -> Vec<CollectionItem> {
        let form = Body::FormUrlEncoded(vec![FormField {
            name: "f".to_owned(),
            value: "v".to_owned(),
            disabled: false,
        }]);
        let multipart = Body::Multipart(vec![MultipartPart {
            name: "p".to_owned(),
            kind: MultipartPartKind::Text,
            value: MultipartValue::Single("t".to_owned()),
            content_type: None,
            disabled: false,
        }]);
        let file = Body::File(vec![FileReference {
            file_path: "a.bin".to_owned(),
            content_type: "application/octet-stream".to_owned(),
            selected: true,
        }]);
        vec![
            CollectionItem::Folder(Folder {
                metadata: ItemMetadata {
                    name: Some("Folder".to_owned()),
                    sequence: Some(1.5),
                },
                items: vec![CollectionItem::HttpRequest(Box::new(sample_request()))],
            }),
            CollectionItem::HttpRequest(Box::new(body_request(form))),
            CollectionItem::HttpRequest(Box::new(body_request(multipart))),
            CollectionItem::HttpRequest(Box::new(body_request(file))),
        ]
    }

    fn sample_environment() -> Environment {
        Environment {
            name: "dev".to_owned(),
            color: Some("green".to_owned()),
            extends: Some("base".to_owned()),
            dot_env_file_path: Some(".env".to_owned()),
            variables: vec![EnvironmentVariable::Plain(Variable {
                name: Some("host".to_owned()),
                value: Some(VariableValueSet::Single(VariableValue::Typed {
                    kind: VariableValueType::String,
                    data: "x".to_owned(),
                })),
                disabled: true,
            })],
        }
    }

    fn sample_collection() -> Collection {
        Collection {
            metadata: sample_metadata(),
            items: sample_items(),
            environments: vec![sample_environment()],
        }
    }

    #[test]
    fn bundled_collection_value_serializes_all_supported_shapes() {
        let value = bundled_collection_value(&sample_collection());
        assert_eq!(value.get("bundled").and_then(Value::as_bool), Some(true));
        assert_eq!(
            value
                .get("config")
                .and_then(|config| config.get("environments"))
                .and_then(Value::as_sequence)
                .map(Vec::len),
            Some(1)
        );
        let items = value.get("items").and_then(Value::as_sequence).unwrap();
        assert_eq!(items.len(), 4);
        let minimal = bundled_collection_value(&Collection::default());
        assert!(minimal.get("config").is_none());
    }

    #[test]
    fn bundled_collection_value_preserves_authors() {
        let value = bundled_collection_value(&sample_collection());
        let info = value.get("info").unwrap();
        let authors = info.get("authors").unwrap().as_sequence().unwrap();
        let first = authors.first().unwrap();
        assert_eq!(first.get("name").and_then(Value::as_str), Some("A"));
        assert_eq!(
            first.get("email").and_then(Value::as_str),
            Some("a@example.com")
        );
        assert_eq!(
            first.get("url").and_then(Value::as_str),
            Some("https://a.example")
        );
        let second = authors.get(1).unwrap();
        assert!(second.get("name").is_none());
        assert!(second.get("email").is_none());
        assert!(second.get("url").is_none());
    }

    #[test]
    fn bundled_collection_value_preserves_request_fields() {
        let value = bundled_collection_value(&sample_collection());
        let items = value.get("items").unwrap().as_sequence().unwrap();
        let folder = items.first().unwrap();
        let nested = folder.get("items").unwrap().as_sequence().unwrap();
        let request = nested.first().unwrap();
        let http = request.get("http").unwrap().as_mapping().unwrap();
        assert_eq!(http.get("method").and_then(Value::as_str), Some("POST"));
        assert_eq!(
            http.get("url").and_then(Value::as_str),
            Some("https://example.com")
        );
        let headers = http.get("headers").unwrap().as_sequence().unwrap();
        let header = headers.first().unwrap();
        assert_eq!(header.get("name").and_then(Value::as_str), Some("X-Test"));
        let params = http.get("params").unwrap().as_sequence().unwrap();
        assert_eq!(params.len(), 2);
        let query = params.first().unwrap();
        assert_eq!(query.get("name").and_then(Value::as_str), Some("q"));
        let path = params.get(1).unwrap();
        assert_eq!(path.get("name").and_then(Value::as_str), Some("id"));
        assert!(http.get("body").is_some());
        let auth = http.get("auth").unwrap();
        assert_eq!(auth.get("type").and_then(Value::as_str), Some("bearer"));
        let settings = request.get("settings").unwrap();
        assert_eq!(
            settings.get("followRedirects").and_then(Value::as_bool),
            Some(false)
        );
    }

    #[test]
    fn http_request_value_omits_empty_optional_fields() {
        let http = request_http_value(&HttpRequest::default());
        assert!(http.is_empty());
        let item = http_request_item_value(&HttpRequest::default());
        let mapping = item.as_mapping().unwrap();
        assert!(mapping.get("settings").is_none());
        let http = mapping.get("http").and_then(Value::as_mapping).unwrap();
        assert!(http.is_empty());
    }

    #[test]
    fn item_and_settings_helpers_cover_empty_and_sequence_cases() {
        assert_eq!(
            collection_item_value(&CollectionItem::Folder(Folder::default())),
            {
                let mut value = item_info_value(&ItemMetadata::default(), "folder");
                value.insert(string_key("items"), Value::Sequence(Vec::new()));
                Value::Mapping(value)
            }
        );
        assert!(request_settings_value(&RequestSettings::default()).is_none());
        let settings = request_settings_value(&RequestSettings {
            timeout: None,
            follow_redirects: None,
            max_redirects: Some(2),
        })
        .unwrap();
        assert!(settings.get("maxRedirects").is_some());
        let metadata = ItemMetadata {
            name: None,
            sequence: Some(1.0),
        };
        let info = item_info_value(&metadata, "http");
        assert!(info.get("info").and_then(|v| v.get("seq")).is_some());
        let folder = Folder {
            metadata: ItemMetadata {
                name: Some("F".to_owned()),
                sequence: None,
            },
            items: Vec::new(),
        };
        assert!(folder_item_value(&folder).get("items").is_some());
        assert_eq!(
            collection_item_value(&CollectionItem::HttpRequest(Box::default())),
            http_request_item_value(&HttpRequest::default())
        );
    }

    #[test]
    fn replace_policy_and_extension_helpers_cover_paths() {
        assert!(!ReplacePolicy::RefuseExisting.replaces());
        assert!(ReplacePolicy::ReplaceExisting.replaces());
        assert_eq!(with_yaml_extension(Path::new("a")), PathBuf::from("a.yml"));
        assert_eq!(
            with_yaml_extension(Path::new("a.YML")),
            PathBuf::from("a.YML")
        );
        assert_eq!(
            with_yaml_extension(Path::new("a.yaml")),
            PathBuf::from("a.yaml")
        );
        assert_eq!(
            with_yaml_extension(Path::new("a.json")),
            PathBuf::from("a.json")
        );
        assert_eq!(
            collection_name_from_path(Path::new(" .yml"), Some("  ")),
            "Collection"
        );
        assert_eq!(
            collection_name_from_path(Path::new("api.yml"), Some(" Custom ")),
            "Custom"
        );
    }

    #[test]
    fn create_errors_cover_directory_existing_and_io_paths() {
        let root = std::env::temp_dir().join(format!(
            "probe-create-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |duration| duration.as_nanos())
        ));
        fs::create_dir_all(&root).unwrap();
        let directory = root.join("dir.yml");
        fs::create_dir(&directory).unwrap();
        assert!(matches!(
            create_bundled_workspace(&directory, None, ReplacePolicy::RefuseExisting),
            Err(CreateError::IsDirectory(_))
        ));
        assert!(matches!(
            create_bundled_workspace_from_collection(&directory, &Collection::default()),
            Err(CreateError::IsDirectory(_))
        ));
        let file = root.join("existing.yml");
        fs::write(&file, b"keep").unwrap();
        assert!(matches!(
            create_bundled_workspace(&file, None, ReplacePolicy::RefuseExisting),
            Err(CreateError::AlreadyExists(_))
        ));
        let blocker = root.join("blocker");
        fs::write(&blocker, b"file").unwrap();
        let impossible = blocker.join("collection.yml");
        assert!(matches!(
            create_bundled_workspace(&impossible, None, ReplacePolicy::RefuseExisting),
            Err(CreateError::Io { .. })
        ));
        assert!(matches!(
            write_new_collection_file(&file, b"x"),
            Err(CreateError::AlreadyExists(_))
        ));
        let target = root.join("made");
        let from_collection =
            create_bundled_workspace_from_collection(&target, &Collection::default()).unwrap();
        assert_eq!(from_collection.workspace().request_count(), 0);
        fs::remove_dir_all(&root).unwrap();
    }
}
