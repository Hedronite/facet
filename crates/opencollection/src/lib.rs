//! OpenCollection YAML adapter for Probe.
//!
//! The adapter retains the source document for loss-preserving serialization and
//! projects the supported subset into serialization-independent domain models.

#![forbid(unsafe_code)]

use std::{collections::BTreeMap, error::Error as StdError, fmt, time::Duration};

use probe_core::{
    Authentication, AuthenticationKind, AuthenticationValue, Author, Body, BodyVariant, Collection,
    CollectionItem, CollectionMetadata, Environment, EnvironmentVariable, FileReference, Folder,
    FormField, Header, HttpRequest, ItemMetadata, MultipartPart, MultipartPartKind, MultipartValue,
    QueryParameter, RawBody, RawBodyKind, RequestBody, RequestSettings, SecretVariable, Variable,
    VariableValue, VariableValueSet, VariableValueType, VariableValueVariant,
    validate_environments,
};
use serde::Deserialize;
use serde_yaml_ng::Value;

mod repository;
mod structure;

pub use repository::{
    CompletedEnvironmentCreate, CompletedEnvironmentDelete, CompletedEnvironmentReplace,
    CompletedEnvironmentSave, CompletedRequestSave, CreateError, LoadError, LoadedWorkspace,
    LocatedFolder, LocatedRequest, PreparedEnvironmentCreate, PreparedEnvironmentDelete,
    PreparedEnvironmentReplace, PreparedEnvironmentSave, PreparedRequestSave, ReplacePolicy,
    SaveError, create_bundled_workspace, create_bundled_workspace_from_collection, load_workspace,
    load_workspace_from_str,
};
pub use structure::{ItemKind, StructureError, StructureOperation, StructureResult};

#[cfg(test)]
mod totality_tests;

/// An OpenCollection document together with its supported domain projection.
#[derive(Clone, Debug)]
pub struct ParsedCollection {
    collection: Collection,
    document: Value,
    bundled: bool,
}

impl ParsedCollection {
    pub(crate) const fn document(&self) -> &Value {
        &self.document
    }

    pub(crate) const fn is_bundled(&self) -> bool {
        self.bundled
    }

    /// Returns the serialization-independent collection model.
    #[must_use]
    pub const fn collection(&self) -> &Collection {
        &self.collection
    }

    /// Consumes the parsed document and returns its domain model.
    #[must_use]
    pub fn into_collection(self) -> Collection {
        self.collection
    }

    /// Serializes the retained OpenCollection document back to YAML.
    ///
    /// Unsupported fields are emitted from the retained document rather than rebuilt
    /// from the supported domain projection.
    ///
    /// # Errors
    ///
    /// Returns [`ParseError`] if the retained document cannot be serialized.
    pub fn to_yaml(&self) -> Result<String, ParseError> {
        serde_yaml_ng::to_string(&self.document).map_err(ParseError::new)
    }
}

/// An error raised while parsing or serializing OpenCollection YAML.
#[derive(Debug)]
pub struct ParseError {
    source: serde_yaml_ng::Error,
}

impl ParseError {
    fn new(source: serde_yaml_ng::Error) -> Self {
        Self { source }
    }
}

impl fmt::Display for ParseError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "invalid OpenCollection YAML: {}", self.source)
    }
}

impl StdError for ParseError {
    fn source(&self) -> Option<&(dyn StdError + 'static)> {
        Some(&self.source)
    }
}

/// Parses a bundled OpenCollection YAML document.
///
/// Items outside the currently supported folder and HTTP request subset remain in
/// the retained YAML document but are not projected into the domain model.
///
/// # Errors
///
/// Returns [`ParseError`] if the YAML is syntactically invalid, the document does not
/// declare OpenCollection `1.0.0`, or the projected models fail validation.
pub fn parse(source: &str) -> Result<ParsedCollection, ParseError> {
    let document: Value = serde_yaml_ng::from_str(source).map_err(ParseError::new)?;
    let wire: CollectionDocument =
        serde_yaml_ng::from_value(document.clone()).map_err(ParseError::new)?;
    if wire.opencollection != "1.0.0" {
        return Err(ParseError::new(
            <serde_yaml_ng::Error as serde::de::Error>::custom(format!(
                "unsupported OpenCollection version '{}'; supported version is 1.0.0",
                wire.opencollection
            )),
        ));
    }
    let bundled = wire.bundled;
    let collection = wire.into_domain().map_err(ParseError::new)?;
    validate_environments(&collection.environments).map_err(|error| {
        ParseError::new(<serde_yaml_ng::Error as serde::de::Error>::custom(
            error.to_string(),
        ))
    })?;

    Ok(ParsedCollection {
        collection,
        document,
        bundled,
    })
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CollectionDocument {
    opencollection: String,
    info: CollectionInfoDocument,
    bundled: bool,
    #[serde(default)]
    items: Vec<Value>,
    #[serde(default)]
    config: CollectionConfigDocument,
}

impl CollectionDocument {
    fn into_domain(self) -> Result<Collection, serde_yaml_ng::Error> {
        Ok(Collection {
            metadata: self.info.into_domain(),
            items: project_items(self.items)?,
            environments: self
                .config
                .environments
                .into_iter()
                .map(EnvironmentDocument::into_domain)
                .collect(),
        })
    }
}

#[derive(Debug, Default, Deserialize)]
struct CollectionConfigDocument {
    #[serde(default)]
    environments: Vec<EnvironmentDocument>,
}

#[derive(Debug, Default, Deserialize)]
struct CollectionInfoDocument {
    name: Option<String>,
    summary: Option<String>,
    version: Option<String>,
    #[serde(default)]
    authors: Vec<AuthorDocument>,
}

impl CollectionInfoDocument {
    fn into_domain(self) -> CollectionMetadata {
        CollectionMetadata {
            name: self.name,
            summary: self.summary,
            version: self.version,
            authors: self
                .authors
                .into_iter()
                .map(AuthorDocument::into_domain)
                .collect(),
        }
    }
}

#[derive(Debug, Deserialize)]
struct AuthorDocument {
    name: Option<String>,
    email: Option<String>,
    url: Option<String>,
}

impl AuthorDocument {
    fn into_domain(self) -> Author {
        Author {
            name: self.name,
            email: self.email,
            url: self.url,
        }
    }
}

#[derive(Debug, Default, Deserialize)]
struct ItemInfoDocument {
    name: Option<String>,
    seq: Option<f64>,
}

#[derive(Debug, Default, Deserialize)]
struct ItemKindDocument {
    #[serde(default)]
    info: ItemKindInfoDocument,
}

#[derive(Debug, Default, Deserialize)]
struct ItemKindInfoDocument {
    #[serde(rename = "type")]
    item_type: Option<String>,
}

impl ItemInfoDocument {
    fn into_domain(self) -> ItemMetadata {
        ItemMetadata {
            name: self.name,
            sequence: self.seq,
        }
    }
}

#[derive(Debug, Default, Deserialize)]
struct ItemDocument {
    #[serde(default)]
    info: ItemInfoDocument,
    #[serde(default)]
    items: Vec<Value>,
    http: Option<HttpDetailsDocument>,
    #[serde(default)]
    settings: RequestSettingsDocument,
}

#[derive(Debug, Default, Deserialize)]
struct RequestSettingsDocument {
    timeout: Option<Value>,
    #[serde(rename = "followRedirects")]
    follow_redirects: Option<bool>,
    #[serde(rename = "maxRedirects")]
    max_redirects: Option<usize>,
}

impl RequestSettingsDocument {
    fn into_domain(self) -> Result<RequestSettings, serde_yaml_ng::Error> {
        Ok(RequestSettings {
            timeout: parse_request_timeout(self.timeout)?,
            follow_redirects: self.follow_redirects,
            max_redirects: self.max_redirects,
        })
    }
}

fn parse_request_timeout(value: Option<Value>) -> Result<Option<Duration>, serde_yaml_ng::Error> {
    match value {
        None => Ok(None),
        Some(Value::String(value)) if value == "inherit" => Ok(None),
        Some(Value::Number(value)) => parse_timeout_number(&value),
        Some(_) => Err(timeout_error(
            "request timeout must be milliseconds or 'inherit'",
        )),
    }
}

fn parse_timeout_number(
    value: &serde_yaml_ng::Number,
) -> Result<Option<Duration>, serde_yaml_ng::Error> {
    let milliseconds = value
        .as_f64()
        .ok_or_else(|| timeout_error("request timeout must be a finite non-negative number"))?;
    if milliseconds.is_sign_negative() || !milliseconds.is_finite() {
        return Err(timeout_error(
            "request timeout must be a finite non-negative number",
        ));
    }
    let duration = Duration::try_from_secs_f64(milliseconds / 1000.0)
        .map_err(|error| timeout_error(&format!("request timeout is too large: {error}")))?;
    Ok(Some(duration))
}

fn timeout_error(message: &str) -> serde_yaml_ng::Error {
    <serde_yaml_ng::Error as serde::de::Error>::custom(message)
}

#[derive(Debug, Default, Deserialize)]
struct HttpDetailsDocument {
    method: Option<String>,
    url: Option<String>,
    #[serde(default)]
    headers: Vec<HeaderDocument>,
    #[serde(default)]
    params: Vec<ParameterDocument>,
    body: Option<Value>,
    auth: Option<Value>,
}

#[derive(Debug, Deserialize)]
struct HeaderDocument {
    name: String,
    value: String,
    #[serde(default)]
    disabled: bool,
}

impl HeaderDocument {
    fn into_domain(self) -> Header {
        Header {
            name: self.name,
            value: self.value,
            disabled: self.disabled,
        }
    }
}

#[derive(Debug, Deserialize)]
struct ParameterDocument {
    name: String,
    value: String,
    #[serde(rename = "type")]
    parameter_type: String,
    #[serde(default)]
    disabled: bool,
}

impl ParameterDocument {
    fn into_domain(self) -> QueryParameter {
        QueryParameter {
            name: self.name,
            value: self.value,
            disabled: self.disabled,
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct EnvironmentDocument {
    name: String,
    color: Option<String>,
    extends: Option<String>,
    dot_env_file_path: Option<String>,
    #[serde(default)]
    variables: Vec<EnvironmentVariableDocument>,
}

impl EnvironmentDocument {
    fn into_domain(self) -> Environment {
        Environment {
            name: self.name,
            color: self.color,
            extends: self.extends,
            dot_env_file_path: self.dot_env_file_path,
            variables: self
                .variables
                .into_iter()
                .map(EnvironmentVariableDocument::into_domain)
                .collect(),
        }
    }
}

#[derive(Debug, Deserialize)]
struct EnvironmentVariableDocument {
    name: Option<String>,
    value: Option<VariableValueSetDocument>,
    #[serde(default)]
    disabled: bool,
    #[serde(rename = "secret", default)]
    is_masked: bool,
    #[serde(rename = "type")]
    value_type: Option<VariableValueTypeDocument>,
}

impl EnvironmentVariableDocument {
    fn into_domain(self) -> EnvironmentVariable {
        if self.is_masked {
            EnvironmentVariable::Secret(SecretVariable {
                name: self.name,
                value_type: self.value_type.map(VariableValueTypeDocument::into_domain),
                disabled: self.disabled,
            })
        } else {
            EnvironmentVariable::Plain(Variable {
                name: self.name,
                value: self.value.map(VariableValueSetDocument::into_domain),
                disabled: self.disabled,
            })
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum VariableValueSetDocument {
    String(String),
    Typed(TypedVariableValueDocument),
    Variants(Vec<VariableValueVariantDocument>),
}

impl VariableValueSetDocument {
    fn into_domain(self) -> VariableValueSet {
        match self {
            Self::String(value) => VariableValueSet::Single(VariableValue::String(value)),
            Self::Typed(value) => VariableValueSet::Single(value.into_domain()),
            Self::Variants(variants) => VariableValueSet::Variants(
                variants
                    .into_iter()
                    .map(VariableValueVariantDocument::into_domain)
                    .collect(),
            ),
        }
    }
}

#[derive(Debug, Deserialize)]
struct TypedVariableValueDocument {
    #[serde(rename = "type")]
    value_type: VariableValueTypeDocument,
    data: String,
}

impl TypedVariableValueDocument {
    fn into_domain(self) -> VariableValue {
        VariableValue::Typed {
            kind: self.value_type.into_domain(),
            data: self.data,
        }
    }
}

#[derive(Debug, Deserialize)]
struct VariableValueVariantDocument {
    title: String,
    #[serde(default)]
    selected: bool,
    value: VariableValueDocument,
}

impl VariableValueVariantDocument {
    fn into_domain(self) -> VariableValueVariant {
        VariableValueVariant {
            title: self.title,
            selected: self.selected,
            value: self.value.into_domain(),
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum VariableValueDocument {
    String(String),
    Typed(TypedVariableValueDocument),
}

impl VariableValueDocument {
    fn into_domain(self) -> VariableValue {
        match self {
            Self::String(value) => VariableValue::String(value),
            Self::Typed(value) => value.into_domain(),
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "lowercase")]
enum VariableValueTypeDocument {
    String,
    Number,
    Boolean,
    Null,
    Object,
}

impl VariableValueTypeDocument {
    const fn into_domain(self) -> VariableValueType {
        match self {
            Self::String => VariableValueType::String,
            Self::Number => VariableValueType::Number,
            Self::Boolean => VariableValueType::Boolean,
            Self::Null => VariableValueType::Null,
            Self::Object => VariableValueType::Object,
        }
    }
}

#[derive(Debug, Deserialize)]
struct BodyKindDocument {
    #[serde(rename = "type")]
    body_type: String,
}

#[derive(Debug, Deserialize)]
struct RawBodyDocument {
    #[serde(rename = "type")]
    body_type: RawBodyKindDocument,
    data: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "lowercase")]
enum RawBodyKindDocument {
    Json,
    Text,
    Xml,
    Sparql,
}

impl RawBodyKindDocument {
    const fn into_domain(self) -> RawBodyKind {
        match self {
            Self::Json => RawBodyKind::Json,
            Self::Text => RawBodyKind::Text,
            Self::Xml => RawBodyKind::Xml,
            Self::Sparql => RawBodyKind::Sparql,
        }
    }
}

#[derive(Debug, Deserialize)]
struct FormBodyDocument {
    data: Vec<FormFieldDocument>,
}

#[derive(Debug, Deserialize)]
struct FormFieldDocument {
    name: String,
    value: String,
    #[serde(default)]
    disabled: bool,
}

impl FormFieldDocument {
    fn into_domain(self) -> FormField {
        FormField {
            name: self.name,
            value: self.value,
            disabled: self.disabled,
        }
    }
}

#[derive(Debug, Deserialize)]
struct MultipartBodyDocument {
    data: Vec<MultipartPartDocument>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct MultipartPartDocument {
    name: String,
    #[serde(rename = "type")]
    part_type: MultipartPartKindDocument,
    value: MultipartValueDocument,
    content_type: Option<String>,
    #[serde(default)]
    disabled: bool,
}

impl MultipartPartDocument {
    fn into_domain(self) -> MultipartPart {
        MultipartPart {
            name: self.name,
            kind: self.part_type.into_domain(),
            value: self.value.into_domain(),
            content_type: self.content_type,
            disabled: self.disabled,
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "lowercase")]
enum MultipartPartKindDocument {
    Text,
    File,
}

impl MultipartPartKindDocument {
    const fn into_domain(self) -> MultipartPartKind {
        match self {
            Self::Text => MultipartPartKind::Text,
            Self::File => MultipartPartKind::File,
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum MultipartValueDocument {
    Single(String),
    Multiple(Vec<String>),
}

impl MultipartValueDocument {
    fn into_domain(self) -> MultipartValue {
        match self {
            Self::Single(value) => MultipartValue::Single(value),
            Self::Multiple(values) => MultipartValue::Multiple(values),
        }
    }
}

#[derive(Debug, Deserialize)]
struct FileBodyDocument {
    data: Vec<FileReferenceDocument>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct FileReferenceDocument {
    file_path: String,
    content_type: String,
    selected: bool,
}

impl FileReferenceDocument {
    fn into_domain(self) -> FileReference {
        FileReference {
            file_path: self.file_path,
            content_type: self.content_type,
            selected: self.selected,
        }
    }
}

#[derive(Debug, Deserialize)]
struct BodyVariantDocument {
    title: String,
    #[serde(default)]
    selected: bool,
    body: Value,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum AuthenticationDocument {
    Inherit(String),
    Scheme(AuthenticationSchemeDocument),
}

#[derive(Debug, Deserialize)]
struct AuthenticationSchemeDocument {
    #[serde(rename = "type")]
    authentication_type: String,
    #[serde(flatten)]
    properties: BTreeMap<String, Value>,
}

fn project_request_body(value: Value) -> Result<Option<RequestBody>, serde_yaml_ng::Error> {
    if value.is_sequence() {
        let variants: Vec<BodyVariantDocument> = serde_yaml_ng::from_value(value)?;
        let mut projected = Vec::with_capacity(variants.len());

        for variant in variants {
            if let Some(body) = project_body(variant.body)? {
                projected.push(BodyVariant {
                    title: variant.title,
                    selected: variant.selected,
                    body,
                });
            }
        }

        Ok(Some(RequestBody::Variants(projected)))
    } else {
        Ok(project_body(value)?.map(RequestBody::Single))
    }
}

fn project_body(value: Value) -> Result<Option<Body>, serde_yaml_ng::Error> {
    let kind: BodyKindDocument = serde_yaml_ng::from_value(value.clone())?;

    match kind.body_type.as_str() {
        "json" | "text" | "xml" | "sparql" => {
            let body: RawBodyDocument = serde_yaml_ng::from_value(value)?;
            Ok(Some(Body::Raw(RawBody {
                kind: body.body_type.into_domain(),
                data: body.data,
            })))
        }
        "form-urlencoded" => {
            let body: FormBodyDocument = serde_yaml_ng::from_value(value)?;
            Ok(Some(Body::FormUrlEncoded(
                body.data
                    .into_iter()
                    .map(FormFieldDocument::into_domain)
                    .collect(),
            )))
        }
        "multipart-form" => {
            let body: MultipartBodyDocument = serde_yaml_ng::from_value(value)?;
            Ok(Some(Body::Multipart(
                body.data
                    .into_iter()
                    .map(MultipartPartDocument::into_domain)
                    .collect(),
            )))
        }
        "file" => {
            let body: FileBodyDocument = serde_yaml_ng::from_value(value)?;
            Ok(Some(Body::File(
                body.data
                    .into_iter()
                    .map(FileReferenceDocument::into_domain)
                    .collect(),
            )))
        }
        _ => Ok(None),
    }
}

fn project_authentication(value: Value) -> Result<Authentication, serde_yaml_ng::Error> {
    let auth: AuthenticationDocument = serde_yaml_ng::from_value(value)?;
    Ok(authentication_from_document(auth))
}

fn authentication_from_document(auth: AuthenticationDocument) -> Authentication {
    match auth {
        AuthenticationDocument::Inherit(value) => Authentication {
            kind: inherit_authentication_kind(value),
            properties: BTreeMap::new(),
        },
        AuthenticationDocument::Scheme(auth) => Authentication {
            kind: authentication_kind(&auth.authentication_type),
            properties: auth
                .properties
                .into_iter()
                .map(|(name, value)| (name, authentication_value(value)))
                .collect(),
        },
    }
}

fn inherit_authentication_kind(value: String) -> AuthenticationKind {
    if value == "inherit" {
        AuthenticationKind::Inherit
    } else {
        AuthenticationKind::Other(value)
    }
}

fn authentication_kind(value: &str) -> AuthenticationKind {
    match value {
        "awsv4" => AuthenticationKind::AwsV4,
        "basic" => AuthenticationKind::Basic,
        "wsse" => AuthenticationKind::Wsse,
        other => authentication_kind_second(other),
    }
}

fn authentication_kind_second(value: &str) -> AuthenticationKind {
    match value {
        "bearer" => AuthenticationKind::Bearer,
        "digest" => AuthenticationKind::Digest,
        "ntlm" => AuthenticationKind::Ntlm,
        other => authentication_kind_third(other),
    }
}

fn authentication_kind_third(value: &str) -> AuthenticationKind {
    match value {
        "apikey" => AuthenticationKind::ApiKey,
        "oauth1" => AuthenticationKind::OAuth1,
        "oauth2" => AuthenticationKind::OAuth2,
        other => AuthenticationKind::Other(other.to_owned()),
    }
}

fn authentication_value(value: Value) -> AuthenticationValue {
    match value {
        Value::Sequence(values) => {
            AuthenticationValue::Sequence(values.into_iter().map(authentication_value).collect())
        }
        Value::Mapping(values) => authentication_object_value(values),
        Value::Tagged(value) => authentication_value(value.value),
        scalar => authentication_scalar_value(scalar),
    }
}

fn authentication_object_value(values: serde_yaml_ng::Mapping) -> AuthenticationValue {
    AuthenticationValue::Object(
        values
            .into_iter()
            .filter_map(|(name, value)| {
                name.as_str()
                    .map(str::to_owned)
                    .map(|name| (name, authentication_value(value)))
            })
            .collect(),
    )
}

fn authentication_scalar_value(value: Value) -> AuthenticationValue {
    match value {
        Value::Null => AuthenticationValue::Null,
        Value::Bool(value) => AuthenticationValue::Boolean(value),
        Value::Number(value) => AuthenticationValue::Number(value.to_string()),
        Value::String(value) => AuthenticationValue::String(value),
        _ => AuthenticationValue::String(String::new()),
    }
}

fn project_items(items: Vec<Value>) -> Result<Vec<CollectionItem>, serde_yaml_ng::Error> {
    items
        .into_iter()
        .map(project_item)
        .filter_map(Result::transpose)
        .collect()
}

fn project_item(value: Value) -> Result<Option<CollectionItem>, serde_yaml_ng::Error> {
    let kind: ItemKindDocument = serde_yaml_ng::from_value(value.clone())?;

    match kind.info.item_type.as_deref() {
        Some("folder") => project_folder_item(value).map(Some),
        Some("http") => project_http_item(value).map(Some),
        _ => Ok(None),
    }
}

fn project_folder_item(value: Value) -> Result<CollectionItem, serde_yaml_ng::Error> {
    let item: ItemDocument = serde_yaml_ng::from_value(value)?;
    Ok(CollectionItem::Folder(Folder {
        metadata: item.info.into_domain(),
        items: project_items(item.items)?,
    }))
}

fn project_http_item(value: Value) -> Result<CollectionItem, serde_yaml_ng::Error> {
    let item: ItemDocument = serde_yaml_ng::from_value(value)?;
    let settings = item.settings.into_domain()?;
    let HttpDetailsDocument {
        method,
        url,
        headers,
        params,
        body,
        auth,
    } = item.http.unwrap_or_default();
    let (query_parameters, path_parameters) = project_parameters(params);
    let (body, authentication) = project_http_payload(body, auth)?;
    Ok(CollectionItem::HttpRequest(Box::new(HttpRequest {
        metadata: item.info.into_domain(),
        method,
        url,
        headers: headers
            .into_iter()
            .map(HeaderDocument::into_domain)
            .collect(),
        query_parameters,
        path_parameters,
        body,
        authentication,
        settings,
    })))
}

fn project_parameters(
    params: Vec<ParameterDocument>,
) -> (Vec<QueryParameter>, Vec<QueryParameter>) {
    let mut query_parameters = Vec::new();
    let mut path_parameters = Vec::new();
    for parameter in params {
        match parameter.parameter_type.as_str() {
            "query" => query_parameters.push(parameter.into_domain()),
            "path" => path_parameters.push(parameter.into_domain()),
            _ => {}
        }
    }
    (query_parameters, path_parameters)
}

fn project_http_payload(
    body: Option<Value>,
    auth: Option<Value>,
) -> Result<(Option<RequestBody>, Option<Authentication>), serde_yaml_ng::Error> {
    let body = body.map(project_request_body).transpose()?.flatten();
    let authentication = auth.map(project_authentication).transpose()?;
    Ok((body, authentication))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_error_exposes_source_and_message() {
        let error = parse("[").unwrap_err();
        assert!(error.to_string().contains("invalid OpenCollection YAML"));
        assert!(StdError::source(&error).is_some());
    }

    #[test]
    fn request_timeout_parser_covers_valid_and_invalid_values() {
        assert_eq!(parse_request_timeout(None).unwrap(), None);
        let inherit = Value::String("inherit".to_owned());
        assert_eq!(parse_request_timeout(Some(inherit)).unwrap(), None);
        assert!(
            parse_request_timeout(Some(Value::Number(1500.into())))
                .unwrap()
                .is_some()
        );
        let negative = parse_request_timeout(Some(Value::Number((-1).into())))
            .unwrap_err()
            .to_string();
        assert!(negative.contains("finite non-negative"), "{negative}");
        for invalid in [Value::Bool(true), Value::String("bogus".to_owned())] {
            let message = parse_request_timeout(Some(invalid))
                .unwrap_err()
                .to_string();
            assert!(message.contains("milliseconds or 'inherit'"), "{message}");
        }
        let huge: Value = serde_yaml_ng::from_str("1e30").unwrap();
        let huge_message = parse_timeout_number_for_test(huge).unwrap_err().to_string();
        assert!(huge_message.contains("too large"), "{huge_message}");
        let nan: Value = serde_yaml_ng::from_str(".nan").unwrap();
        let nan_message = parse_timeout_number_for_test(nan).unwrap_err().to_string();
        assert!(nan_message.contains("finite non-negative"), "{nan_message}");
    }

    fn parse_timeout_number_for_test(
        value: Value,
    ) -> Result<Option<Duration>, serde_yaml_ng::Error> {
        if let Value::Number(number) = value {
            parse_timeout_number(&number)
        } else {
            Ok(None)
        }
    }

    #[test]
    fn parsing_covers_typed_variants_and_unknown_items() {
        let source = concat!(
            "opencollection: 1.0.0\n",
            "info: { name: Shapes }\n",
            "bundled: true\n",
            "config:\n",
            "  environments:\n",
            "    - name: dev\n",
            "      variables:\n",
            "        - name: typed\n",
            "          value:\n",
            "            - title: T\n",
            "              value: { type: number, data: \"1\" }\n",
            "items:\n",
            "  - info: { name: Unsupported }\n",
            "    x: 1\n",
        );
        let parsed = parse(source).unwrap();
        let collection = parsed.collection();
        assert!(collection.items.is_empty());
        let environment = collection.environments.first().unwrap();
        let Some(EnvironmentVariable::Plain(variable)) = environment.variables.first() else {
            unreachable!("variable should be plain");
        };
        assert!(matches!(
            variable.value,
            Some(VariableValueSet::Variants(ref variants))
                if matches!(
                    variants.first().map(|variant| &variant.value),
                    Some(VariableValue::Typed { .. })
                )
        ));
    }

    #[test]
    fn parsing_covers_xml_and_sparql_bodies() {
        let source = concat!(
            "opencollection: 1.0.0\n",
            "info: { name: Bodies }\n",
            "bundled: true\n",
            "items:\n",
            "  - info: { type: http, name: xml }\n",
            "    http: { method: POST, body: { type: xml, data: \"<a/>\" } }\n",
            "  - info: { type: http, name: sparql }\n",
            "    http: { method: POST, body: { type: sparql, data: SELECT } }\n",
        );
        let parsed = parse(source).unwrap();
        let collection = parsed.collection();
        assert_eq!(collection.items.len(), 2);
        let Some(CollectionItem::HttpRequest(first)) = collection.items.first() else {
            unreachable!("first item should be a request");
        };
        assert!(matches!(
            first.body,
            Some(RequestBody::Single(Body::Raw(RawBody {
                kind: RawBodyKind::Xml,
                ..
            })))
        ));
        let Some(CollectionItem::HttpRequest(second)) = collection.items.get(1) else {
            unreachable!("second item should be a request");
        };
        assert!(matches!(
            second.body,
            Some(RequestBody::Single(Body::Raw(RawBody {
                kind: RawBodyKind::Sparql,
                ..
            })))
        ));
    }

    fn authentication_fixture_kinds() -> Result<Vec<AuthenticationKind>, String> {
        let mut source =
            String::from("opencollection: 1.0.0\ninfo: { name: Auth }\nbundled: true\nitems:\n");
        for (index, kind) in [
            "inherit", "awsv4", "basic", "wsse", "bearer", "digest", "ntlm", "apikey", "oauth1",
            "oauth2", "future",
        ]
        .iter()
        .enumerate()
        {
            source.push_str(&format!(
                "  - info: {{ type: http, name: r{index} }}\n    http: {{ method: GET, auth: {{ type: {kind} }} }}\n"
            ));
        }
        source.push_str(
            "  - info: { type: http, name: inherit-kind }\n    http: { method: GET, auth: inherit }\n",
        );
        source.push_str(
            "  - info: { type: http, name: other-kind }\n    http: { method: GET, auth: custom-scheme }\n",
        );
        let parsed = parse(&source).map_err(|error| error.to_string())?;
        Ok(parsed
            .collection()
            .items
            .iter()
            .filter_map(|item| match item {
                CollectionItem::HttpRequest(request) => request
                    .authentication
                    .as_ref()
                    .map(|auth| auth.kind.clone()),
                _ => None,
            })
            .collect())
    }

    #[test]
    fn parsing_covers_builtin_authentication_schemes() {
        let kinds = authentication_fixture_kinds().unwrap();
        assert_eq!(kinds.len(), 13);
        for expected in [
            AuthenticationKind::AwsV4,
            AuthenticationKind::Basic,
            AuthenticationKind::Wsse,
            AuthenticationKind::Bearer,
            AuthenticationKind::Digest,
            AuthenticationKind::Ntlm,
            AuthenticationKind::ApiKey,
            AuthenticationKind::OAuth1,
            AuthenticationKind::OAuth2,
        ] {
            assert!(kinds.contains(&expected), "{expected:?}");
        }
    }

    #[test]
    fn parsing_covers_inherit_and_other_authentication_kinds() {
        let kinds = authentication_fixture_kinds().unwrap();
        assert!(kinds.contains(&AuthenticationKind::Inherit));
        assert!(kinds.contains(&AuthenticationKind::Other("future".to_owned())));
        assert!(kinds.contains(&AuthenticationKind::Other("custom-scheme".to_owned())));
    }

    #[test]
    fn authentication_values_cover_scalars_sequences_objects_and_tags() {
        assert_eq!(authentication_value(Value::Null), AuthenticationValue::Null);
        assert_eq!(
            authentication_value(Value::Bool(true)),
            AuthenticationValue::Boolean(true)
        );
        assert_eq!(
            authentication_value(Value::Number(7.into())),
            AuthenticationValue::Number("7".to_owned())
        );
        let sequence = Value::Sequence(vec![Value::String("a".to_owned())]);
        let expected =
            AuthenticationValue::Sequence(vec![AuthenticationValue::String("a".to_owned())]);
        assert_eq!(authentication_value(sequence), expected);
        let tagged: Value = serde_yaml_ng::from_str("!custom value").unwrap();
        assert_eq!(
            authentication_value(tagged),
            AuthenticationValue::String("value".to_owned())
        );
        let mut mapping = serde_yaml_ng::Mapping::new();
        mapping.insert(Value::Number(1.into()), Value::String("skip".to_owned()));
        mapping.insert(Value::String("ok".to_owned()), Value::Bool(true));
        let rendered = authentication_value(Value::Mapping(mapping));
        assert!(matches!(
            rendered,
            AuthenticationValue::Object(ref values)
                if values.len() == 1 && values.get("ok") == Some(&AuthenticationValue::Boolean(true))
        ));
    }
}
