use std::{path::Path, time::Duration};

use probe_core::{
    Authentication, AuthenticationKind, AuthenticationValue, Body, FileReference, FormField,
    HttpRequest, MultipartPart, MultipartPartKind, MultipartValue, RawBody, RawBodyKind,
    RequestBody,
};
use reqwest::{
    Client, Method, RequestBuilder,
    header::{CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue},
    multipart::{Form, Part},
};
use zeroize::Zeroizing;

use crate::{ExecutionOptions, HttpError};

#[derive(Clone, Copy)]
enum ContentTypeState {
    Present,
    Absent,
}

pub(crate) async fn build_request(
    client: &Client,
    request: &HttpRequest,
    options: &ExecutionOptions,
) -> Result<RequestBuilder, HttpError> {
    let method = supported_method(request.method.as_deref())?;
    let url = request.url.as_deref().ok_or(HttpError::MissingUrl)?;
    let url = probe_core::apply_path_parameters(url, &request.path_parameters);
    let headers = request_headers(request)?;
    let content_type = if headers.contains_key(CONTENT_TYPE) {
        ContentTypeState::Present
    } else {
        ContentTypeState::Absent
    };
    let mut builder = client.request(method, url).headers(headers);
    builder = apply_query_and_timeout(builder, request);
    if let Some(body) = selected_body(request.body.as_ref())? {
        builder = apply_body(builder, body, content_type, options).await?;
    }
    if let Some(authentication) = request.authentication.as_ref() {
        builder = apply_authentication(builder, authentication)?;
    }
    Ok(builder)
}

fn apply_query_and_timeout(mut builder: RequestBuilder, request: &HttpRequest) -> RequestBuilder {
    let query: Vec<_> = request
        .query_parameters
        .iter()
        .filter(|parameter| !parameter.disabled && is_named(&parameter.name))
        .map(|parameter| (parameter.name.as_str(), parameter.value.as_str()))
        .collect();
    if !query.is_empty() {
        builder = builder.query(&query);
    }
    if let Some(timeout) = request
        .settings
        .timeout
        .filter(|value| *value > Duration::ZERO)
    {
        builder = builder.timeout(timeout);
    }
    builder
}

fn is_named(name: &str) -> bool {
    !name.trim().is_empty()
}

const SUPPORTED_METHODS: &[(&str, Method)] = &[
    ("GET", Method::GET),
    ("POST", Method::POST),
    ("PUT", Method::PUT),
    ("PATCH", Method::PATCH),
    ("DELETE", Method::DELETE),
];

fn supported_method(method: Option<&str>) -> Result<Method, HttpError> {
    let method = method.ok_or(HttpError::MissingMethod)?.trim();
    SUPPORTED_METHODS
        .iter()
        .find(|(name, _)| method.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.clone())
        .ok_or_else(|| HttpError::UnsupportedMethod(method.to_ascii_uppercase()))
}

fn request_headers(request: &HttpRequest) -> Result<HeaderMap, HttpError> {
    let mut headers = HeaderMap::new();
    for header in request
        .headers
        .iter()
        .filter(|header| !header.disabled && is_named(&header.name))
    {
        let name = HeaderName::from_bytes(header.name.as_bytes())
            .map_err(|_| HttpError::InvalidHeaderName(header.name.clone()))?;
        let value = HeaderValue::from_str(&header.value)
            .map_err(|_| HttpError::InvalidHeaderValue(header.name.clone()))?;
        headers.append(name, value);
    }
    Ok(headers)
}

fn selected_body(body: Option<&RequestBody>) -> Result<Option<&Body>, HttpError> {
    match body {
        None => Ok(None),
        Some(RequestBody::Single(body)) => Ok(Some(body)),
        Some(RequestBody::Variants(variants)) => {
            let selected = select_exactly_one(
                variants.iter().filter(|variant| variant.selected),
                "request body variants have no selected value",
                "request body variants have multiple selected values",
            )?;
            Ok(Some(&selected.body))
        }
        Some(_) => Err(HttpError::InvalidBodySelection(
            "unsupported request body variant".to_owned(),
        )),
    }
}

fn select_exactly_one<T>(
    mut items: impl Iterator<Item = T>,
    none_message: &'static str,
    many_message: &'static str,
) -> Result<T, HttpError> {
    let item = items
        .next()
        .ok_or_else(|| HttpError::InvalidBodySelection(none_message.to_owned()))?;
    if items.next().is_some() {
        return Err(HttpError::InvalidBodySelection(many_message.to_owned()));
    }
    Ok(item)
}

async fn apply_body(
    builder: RequestBuilder,
    body: &Body,
    content_type: ContentTypeState,
    options: &ExecutionOptions,
) -> Result<RequestBuilder, HttpError> {
    match body {
        Body::Raw(body) => Ok(apply_raw_body(builder, body, content_type)),
        Body::FormUrlEncoded(fields) => Ok(apply_form_body(builder, fields)),
        Body::Multipart(parts) => apply_multipart_body(builder, parts, options).await,
        Body::File(files) => apply_file_body(builder, files, content_type, options).await,
        _ => Err(HttpError::InvalidBody(
            "unsupported request body kind".to_owned(),
        )),
    }
}

fn apply_raw_body(
    mut builder: RequestBuilder,
    body: &RawBody,
    content_type: ContentTypeState,
) -> RequestBuilder {
    if matches!(content_type, ContentTypeState::Absent) {
        builder = builder.header(CONTENT_TYPE, raw_content_type(&body.kind));
    }
    builder.body(raw_body_data(body))
}

fn apply_form_body(builder: RequestBuilder, fields: &[FormField]) -> RequestBuilder {
    let fields: Vec<_> = fields
        .iter()
        .filter(|field| !field.disabled && is_named(&field.name))
        .map(|field| (field.name.as_str(), field.value.as_str()))
        .collect();
    builder.form(&fields)
}

async fn apply_multipart_body(
    builder: RequestBuilder,
    parts: &[MultipartPart],
    options: &ExecutionOptions,
) -> Result<RequestBuilder, HttpError> {
    let mut form = Form::new();
    for part in parts
        .iter()
        .filter(|part| !part.disabled && is_named(&part.name))
    {
        form = apply_multipart_part(form, part, options).await?;
    }
    Ok(builder.multipart(form))
}

async fn apply_file_body(
    mut builder: RequestBuilder,
    files: &[FileReference],
    content_type: ContentTypeState,
    options: &ExecutionOptions,
) -> Result<RequestBuilder, HttpError> {
    let file = select_exactly_one(
        files.iter().filter(|file| file.selected),
        "file body has no selected file",
        "file body has multiple selected files",
    )?;
    let path = resolve_path(&file.file_path, options);
    let handle = tokio::fs::File::open(&path)
        .await
        .map_err(|error| file_error(path.clone(), &error))?;
    if matches!(content_type, ContentTypeState::Absent) {
        builder = builder.header(CONTENT_TYPE, file.content_type.as_str());
    }
    Ok(builder.body(reqwest::Body::from(handle)))
}

async fn apply_multipart_part(
    form: Form,
    part: &MultipartPart,
    options: &ExecutionOptions,
) -> Result<Form, HttpError> {
    match part.kind {
        MultipartPartKind::Text => apply_text_part(form, part),
        MultipartPartKind::File => apply_file_part(form, part, options).await,
        _ => Err(HttpError::InvalidBody(format!(
            "unsupported multipart part kind for '{}'",
            part.name
        ))),
    }
}

fn apply_text_part(form: Form, part: &MultipartPart) -> Result<Form, HttpError> {
    let MultipartValue::Single(value) = &part.value else {
        return Err(HttpError::InvalidBody(format!(
            "multipart text field '{}' must have one value",
            part.name
        )));
    };
    let value = apply_part_content_type(Part::text(value.clone()), part)?;
    Ok(form.part(part.name.clone(), value))
}

async fn apply_file_part(
    mut form: Form,
    part: &MultipartPart,
    options: &ExecutionOptions,
) -> Result<Form, HttpError> {
    match &part.value {
        MultipartValue::Single(path) => {
            form = add_multipart_file(form, part, path, options).await?;
        }
        MultipartValue::Multiple(paths) => {
            for path in paths {
                form = add_multipart_file(form, part, path, options).await?;
            }
        }
        _ => {
            return Err(HttpError::InvalidBody(format!(
                "unsupported multipart value for '{}'",
                part.name
            )));
        }
    }
    Ok(form)
}

async fn add_multipart_file(
    form: Form,
    part: &MultipartPart,
    path: &str,
    options: &ExecutionOptions,
) -> Result<Form, HttpError> {
    let path = resolve_path(path, options);
    let value = Part::file(&path)
        .await
        .map_err(|error| file_error(path.clone(), &error))?;
    let value = apply_part_content_type(value, part)?;
    Ok(form.part(part.name.clone(), value))
}

fn apply_part_content_type(value: Part, part: &MultipartPart) -> Result<Part, HttpError> {
    let Some(content_type) = part.content_type.as_deref() else {
        return Ok(value);
    };
    value.mime_str(content_type).map_err(|error| {
        HttpError::InvalidBody(format!(
            "invalid content type for multipart field '{}': {error}",
            part.name
        ))
    })
}

fn resolve_path(path: &str, options: &ExecutionOptions) -> std::path::PathBuf {
    let path = Path::new(path);
    match (&options.base_directory, path.is_absolute()) {
        (_, true) | (None, false) => path.to_owned(),
        (Some(base), false) => base.join(path),
    }
}

fn file_error(path: std::path::PathBuf, error: &std::io::Error) -> HttpError {
    HttpError::File {
        path,
        message: error.to_string(),
    }
}

fn apply_authentication(
    builder: RequestBuilder,
    authentication: &Authentication,
) -> Result<RequestBuilder, HttpError> {
    match &authentication.kind {
        AuthenticationKind::Basic => {
            let username = authentication_string(authentication, "username", "basic")?;
            // Hold a zeroized transient copy while reqwest encodes the header.
            let password = Zeroizing::new(
                authentication_string(authentication, "password", "basic")?.to_owned(),
            );
            Ok(builder.basic_auth(username, Some(password.as_str())))
        }
        AuthenticationKind::Bearer => {
            // Hold a zeroized transient copy while reqwest encodes the header.
            let token = Zeroizing::new(
                authentication_string(authentication, "token", "bearer")?.to_owned(),
            );
            Ok(builder.bearer_auth(token.as_str()))
        }
        kind => Err(HttpError::UnsupportedAuthentication(
            kind.as_str().to_owned(),
        )),
    }
}

fn authentication_string<'a>(
    authentication: &'a Authentication,
    property: &'static str,
    scheme: &'static str,
) -> Result<&'a str, HttpError> {
    match authentication.properties.get(property) {
        Some(AuthenticationValue::String(value)) => Ok(value),
        _ => Err(HttpError::MissingAuthenticationProperty { scheme, property }),
    }
}

const fn raw_content_type(kind: &RawBodyKind) -> &'static str {
    match kind {
        RawBodyKind::Json => "application/json",
        RawBodyKind::Text => "text/plain; charset=utf-8",
        RawBodyKind::Xml => "application/xml",
        RawBodyKind::Sparql => "application/sparql-query",
        _ => "application/octet-stream",
    }
}

fn raw_body_data(body: &RawBody) -> String {
    match body.kind {
        RawBodyKind::Json => strip_json_comments(&body.data),
        _ => body.data.clone(),
    }
}

#[derive(Clone, Copy)]
enum EscapeState {
    Plain,
    Escaped,
}

#[derive(Clone, Copy)]
enum StarState {
    Other,
    Star,
}

#[derive(Clone, Copy)]
enum CommentState {
    Normal,
    String(EscapeState),
    LineComment,
    BlockComment(StarState),
}

fn step_normal(
    character: char,
    chars: &mut std::iter::Peekable<std::str::Chars<'_>>,
    stripped: &mut String,
) -> CommentState {
    if character == '"' {
        stripped.push('"');
        return CommentState::String(EscapeState::Plain);
    }
    if character == '/' {
        match chars.peek() {
            Some('/') => {
                chars.next();
                stripped.push_str("  ");
                return CommentState::LineComment;
            }
            Some('*') => {
                chars.next();
                stripped.push_str("  ");
                return CommentState::BlockComment(StarState::Other);
            }
            _ => {}
        }
    }
    stripped.push(character);
    CommentState::Normal
}

fn step_string(character: char, escape: EscapeState, stripped: &mut String) -> CommentState {
    stripped.push(character);
    match (escape, character) {
        (EscapeState::Escaped, _) => CommentState::String(EscapeState::Plain),
        (EscapeState::Plain, '\\') => CommentState::String(EscapeState::Escaped),
        (EscapeState::Plain, '"') => CommentState::Normal,
        (EscapeState::Plain, _) => CommentState::String(EscapeState::Plain),
    }
}

fn step_line_comment(character: char, stripped: &mut String) -> CommentState {
    if matches!(character, '\n' | '\r') {
        stripped.push(character);
        CommentState::Normal
    } else {
        stripped.push(' ');
        CommentState::LineComment
    }
}

fn step_block_comment(character: char, star: StarState, stripped: &mut String) -> CommentState {
    stripped.push(if matches!(character, '\n' | '\r') {
        character
    } else {
        ' '
    });
    if matches!(star, StarState::Star) && character == '/' {
        CommentState::Normal
    } else if character == '*' {
        CommentState::BlockComment(StarState::Star)
    } else {
        CommentState::BlockComment(StarState::Other)
    }
}

fn strip_json_comments(source: &str) -> String {
    let mut stripped = String::with_capacity(source.len());
    let mut chars = source.chars().peekable();
    let mut state = CommentState::Normal;

    while let Some(character) = chars.next() {
        state = match state {
            CommentState::Normal => step_normal(character, &mut chars, &mut stripped),
            CommentState::String(escape) => step_string(character, escape, &mut stripped),
            CommentState::LineComment => step_line_comment(character, &mut stripped),
            CommentState::BlockComment(star) => step_block_comment(character, star, &mut stripped),
        };
    }

    stripped
}

#[cfg(test)]
mod tests {
    use super::*;
    use probe_core::{BodyVariant, Header};
    use std::collections::BTreeMap;

    #[test]
    fn supported_method_and_raw_content_type_cover_all_variants() {
        assert_eq!(supported_method(Some("get")), Ok(Method::GET));
        assert_eq!(supported_method(Some(" post ")), Ok(Method::POST));
        assert_eq!(supported_method(Some("PUT")), Ok(Method::PUT));
        assert_eq!(supported_method(Some("patch")), Ok(Method::PATCH));
        assert_eq!(supported_method(Some("DELETE")), Ok(Method::DELETE));
        assert_eq!(supported_method(None), Err(HttpError::MissingMethod));
        assert_eq!(
            supported_method(Some("trace")),
            Err(HttpError::UnsupportedMethod("TRACE".to_owned()))
        );
        assert_eq!(raw_content_type(&RawBodyKind::Json), "application/json");
        assert_eq!(
            raw_content_type(&RawBodyKind::Text),
            "text/plain; charset=utf-8"
        );
        assert_eq!(raw_content_type(&RawBodyKind::Xml), "application/xml");
        assert_eq!(
            raw_content_type(&RawBodyKind::Sparql),
            "application/sparql-query"
        );
    }

    #[test]
    fn strip_json_comments_handles_escapes_crlf_and_lone_slash() {
        let input = r#"{"a":"\"//keep\"","b":1/2} // drop"#;
        let out = strip_json_comments(input);
        assert!(out.contains(r#""\"//keep\"""#), "got {out}");
        assert!(out.contains("1/2"), "got {out}");
        assert!(!out.contains("drop"), "got {out}");
        assert_eq!(
            strip_json_comments("/* a\r\nb */\"x\""),
            "    \r\n    \"x\""
        );
        assert_eq!(strip_json_comments("a // b\r\nc"), "a     \r\nc");
        assert_eq!(strip_json_comments("/* *x */"), "        ");
    }

    #[test]
    fn headers_auth_and_selected_body_cover_error_paths() {
        let mut bad_name = HttpRequest::default();
        bad_name.headers.push(Header {
            name: "bad header".to_owned(),
            value: "v".to_owned(),
            disabled: false,
        });
        assert!(matches!(
            request_headers(&bad_name),
            Err(HttpError::InvalidHeaderName(_))
        ));
        let mut bad_val = HttpRequest::default();
        bad_val.headers.push(Header {
            name: "x-ok".to_owned(),
            value: "a\nb".to_owned(),
            disabled: false,
        });
        assert!(matches!(
            request_headers(&bad_val),
            Err(HttpError::InvalidHeaderValue(_))
        ));
        let client = Client::new();
        let inherit = Authentication {
            kind: AuthenticationKind::Inherit,
            properties: BTreeMap::new(),
        };
        assert!(matches!(
            apply_authentication(client.get("https://example.test"), &inherit),
            Err(HttpError::UnsupportedAuthentication(_))
        ));
        let missing_token = Authentication {
            kind: AuthenticationKind::Bearer,
            properties: BTreeMap::new(),
        };
        assert!(matches!(
            apply_authentication(client.get("https://example.test"), &missing_token),
            Err(HttpError::MissingAuthenticationProperty { .. })
        ));
    }

    #[test]
    fn selected_body_and_resolve_path_handle_variants() {
        assert!(matches!(selected_body(None), Ok(None)));
        let one = RequestBody::Variants(vec![BodyVariant {
            title: "v".to_owned(),
            selected: true,
            body: Body::FormUrlEncoded(Vec::new()),
        }]);
        assert!(matches!(selected_body(Some(&one)), Ok(Some(_))));
        let none = RequestBody::Variants(Vec::new());
        assert!(matches!(
            selected_body(Some(&none)),
            Err(HttpError::InvalidBodySelection(_))
        ));
        let two = RequestBody::Variants(vec![
            BodyVariant {
                title: "a".to_owned(),
                selected: true,
                body: Body::FormUrlEncoded(Vec::new()),
            },
            BodyVariant {
                title: "b".to_owned(),
                selected: true,
                body: Body::FormUrlEncoded(Vec::new()),
            },
        ]);
        assert!(matches!(
            selected_body(Some(&two)),
            Err(HttpError::InvalidBodySelection(_))
        ));
        assert_eq!(
            resolve_path("/abs/file", &ExecutionOptions::default()),
            std::path::PathBuf::from("/abs/file")
        );
        assert_eq!(
            resolve_path("rel.bin", &ExecutionOptions::default()),
            std::path::PathBuf::from("rel.bin")
        );
    }

    #[tokio::test]
    async fn apply_body_covers_raw_and_missing_file() {
        let client = Client::new();
        let options = ExecutionOptions::default();
        let xml = Body::Raw(RawBody {
            kind: RawBodyKind::Xml,
            data: "<x/>".to_owned(),
        });
        assert!(
            apply_body(
                client.post("https://example.test"),
                &xml,
                ContentTypeState::Absent,
                &options
            )
            .await
            .is_ok()
        );
        let no_file = Body::File(Vec::new());
        assert!(
            apply_body(
                client.post("https://example.test"),
                &no_file,
                ContentTypeState::Present,
                &options
            )
            .await
            .is_err()
        );
    }

    #[tokio::test]
    async fn apply_multipart_covers_error_branches() {
        let options = ExecutionOptions::default();
        let bad_text = MultipartPart {
            name: "bad".to_owned(),
            kind: MultipartPartKind::Text,
            value: MultipartValue::Multiple(vec!["a".to_owned()]),
            content_type: None,
            disabled: false,
        };
        assert!(apply_text_part(Form::new(), &bad_text).is_err());
        let bad_mime = MultipartPart {
            name: "m".to_owned(),
            kind: MultipartPartKind::Text,
            value: MultipartValue::Single("v".to_owned()),
            content_type: Some("not a mime / type / x".to_owned()),
            disabled: false,
        };
        assert!(apply_text_part(Form::new(), &bad_mime).is_err());
        let missing_file = MultipartPart {
            name: "upload".to_owned(),
            kind: MultipartPartKind::File,
            value: MultipartValue::Multiple(vec!["/nonexistent/facet-http-test".to_owned()]),
            content_type: None,
            disabled: false,
        };
        assert!(matches!(
            apply_file_part(Form::new(), &missing_file, &options).await,
            Err(HttpError::File { .. })
        ));
    }
}
