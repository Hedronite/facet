use std::{collections::BTreeMap, time::Duration};

use probe_core::{
    Authentication, AuthenticationKind, AuthenticationValue, Body, FileReference, FormField,
    Header, HttpRequest, ImportDiagnostic, ItemMetadata, MultipartPart, MultipartPartKind,
    MultipartValue, QueryParameter, RawBody, RawBodyKind, RequestBody, RequestSettings,
};
use serde_json::{Map, Value};

use super::diagnostics::{convert_templates, diagnose_extra_fields, lossy, nonempty, warning};
use crate::adapter::{
    InheritedSetting, YaakFolder, YaakFormField, YaakHeader, YaakHttpRequest, YaakParameter,
    YaakWorkspace,
};

const BUILTIN_AUTHENTICATION_KINDS: &[(&str, AuthenticationKind)] = &[
    ("awsv4", AuthenticationKind::AwsV4),
    ("basic", AuthenticationKind::Basic),
    ("bearer", AuthenticationKind::Bearer),
    ("digest", AuthenticationKind::Digest),
    ("ntlm", AuthenticationKind::Ntlm),
    ("apikey", AuthenticationKind::ApiKey),
    ("oauth1", AuthenticationKind::OAuth1),
    ("oauth2", AuthenticationKind::OAuth2),
];

pub(super) fn convert_request(
    workspace: &YaakWorkspace,
    request: &YaakHttpRequest,
    folders: &BTreeMap<&str, &YaakFolder>,
    diagnostics: &mut Vec<ImportDiagnostic>,
) -> HttpRequest {
    diagnose_request_fields(request, diagnostics);
    let ancestors = folder_ancestors(request.folder_id.as_deref(), folders);
    let headers = effective_headers(workspace, &ancestors, request, diagnostics);
    let authentication = effective_authentication(workspace, &ancestors, request, diagnostics);
    let settings = effective_settings(workspace, &ancestors, request, diagnostics);
    let (query_parameters, path_parameters) = convert_url_parameters(request, diagnostics);
    HttpRequest {
        metadata: ItemMetadata {
            name: nonempty(&request.name),
            sequence: Some(request.sort_priority),
        },
        method: nonempty(&request.method),
        url: Some(convert_templates(
            &request.url,
            "http_request",
            &request.id,
            "url",
            diagnostics,
        )),
        headers,
        query_parameters,
        path_parameters,
        body: convert_body(request, diagnostics),
        authentication,
        settings,
    }
}

fn diagnose_request_fields(request: &YaakHttpRequest, diagnostics: &mut Vec<ImportDiagnostic>) {
    diagnose_extra_fields(
        "http_request",
        Some(&request.id),
        &request.extra,
        diagnostics,
    );
    if !request.description.trim().is_empty() {
        diagnostics.push(lossy(
            "unsupported_field",
            "http_request",
            Some(&request.id),
            Some("description"),
            "request descriptions cannot be represented by the current Probe domain",
        ));
    }
}

fn convert_url_parameters(
    request: &YaakHttpRequest,
    diagnostics: &mut Vec<ImportDiagnostic>,
) -> (Vec<QueryParameter>, Vec<QueryParameter>) {
    let mut query_parameters = Vec::new();
    let mut path_parameters = Vec::new();
    for parameter in &request.url_parameters {
        let (is_path, converted) = convert_url_parameter(parameter, &request.id, diagnostics);
        if is_path {
            path_parameters.push(converted);
        } else {
            query_parameters.push(converted);
        }
        diagnose_extra_fields(
            "http_request",
            Some(&request.id),
            &parameter.extra,
            diagnostics,
        );
    }
    (query_parameters, path_parameters)
}

fn convert_url_parameter(
    parameter: &YaakParameter,
    resource_id: &str,
    diagnostics: &mut Vec<ImportDiagnostic>,
) -> (bool, QueryParameter) {
    let name = convert_templates(
        &parameter.name,
        "http_request",
        resource_id,
        "urlParameters.name",
        diagnostics,
    );
    let converted = QueryParameter {
        name: name.strip_prefix(':').unwrap_or(&name).to_owned(),
        value: convert_templates(
            &parameter.value,
            "http_request",
            resource_id,
            "urlParameters.value",
            diagnostics,
        ),
        disabled: !parameter.enabled.unwrap_or(true),
    };
    (name.starts_with(':'), converted)
}

fn folder_ancestors<'a>(
    folder_id: Option<&str>,
    folders: &'a BTreeMap<&str, &'a YaakFolder>,
) -> Vec<&'a YaakFolder> {
    let mut chain = Vec::new();
    let mut current = folder_id;
    while let Some(folder) = current.and_then(|id| folders.get(id).copied()) {
        chain.push(folder);
        current = folder.folder_id.as_deref();
    }
    chain.reverse();
    chain
}

fn effective_headers(
    workspace: &YaakWorkspace,
    ancestors: &[&YaakFolder],
    request: &YaakHttpRequest,
    diagnostics: &mut Vec<ImportDiagnostic>,
) -> Vec<Header> {
    let mut headers = Vec::<Header>::new();
    let iter = workspace
        .headers
        .iter()
        .chain(ancestors.iter().flat_map(|folder| folder.headers.iter()))
        .chain(request.headers.iter());
    for header in iter {
        let converted = convert_header(header, &request.id, diagnostics);
        merge_header(&mut headers, converted);
        diagnose_extra_fields("header", header.id.as_deref(), &header.extra, diagnostics);
    }
    headers
}

fn convert_header(
    header: &YaakHeader,
    resource_id: &str,
    diagnostics: &mut Vec<ImportDiagnostic>,
) -> Header {
    Header {
        name: convert_templates(
            &header.name,
            "http_request",
            resource_id,
            "headers.name",
            diagnostics,
        ),
        value: convert_templates(
            &header.value,
            "http_request",
            resource_id,
            "headers.value",
            diagnostics,
        ),
        disabled: !header.enabled.unwrap_or(true),
    }
}

fn merge_header(headers: &mut Vec<Header>, converted: Header) {
    if let Some(existing) = headers
        .iter_mut()
        .find(|existing| existing.name.eq_ignore_ascii_case(&converted.name))
    {
        *existing = converted;
    } else {
        headers.push(converted);
    }
}

fn effective_auth_configuration<'a>(
    workspace: &'a YaakWorkspace,
    ancestors: &[&'a YaakFolder],
    request: &'a YaakHttpRequest,
) -> Option<(&'a str, &'a Map<String, Value>)> {
    let mut owner_type = workspace.authentication_type.as_deref();
    let mut owner = &workspace.authentication;
    for folder in ancestors {
        if folder.authentication_type.is_some() {
            owner_type = folder.authentication_type.as_deref();
            owner = &folder.authentication;
        }
    }
    if request.authentication_type.is_some() {
        owner_type = request.authentication_type.as_deref();
        owner = &request.authentication;
    }
    Some((owner_type?, owner))
}

fn effective_authentication(
    workspace: &YaakWorkspace,
    ancestors: &[&YaakFolder],
    request: &YaakHttpRequest,
    diagnostics: &mut Vec<ImportDiagnostic>,
) -> Option<Authentication> {
    let (auth_type, owner) = effective_auth_configuration(workspace, ancestors, request)?;
    if auth_type == "none" {
        return None;
    }
    let Some(kind) = builtin_authentication_kind(auth_type) else {
        diagnostics.push(lossy(
            "unsupported_authentication",
            "http_request",
            Some(&request.id),
            Some("authenticationType"),
            &format!("Yaak authentication type '{auth_type}' is not defined by OpenCollection"),
        ));
        return None;
    };
    diagnose_authentication_support(&kind, &request.id, diagnostics);
    let properties = owner
        .iter()
        .map(|(name, value)| {
            (
                name.clone(),
                json_auth_value(
                    value,
                    &request.id,
                    &format!("authentication.{name}"),
                    diagnostics,
                ),
            )
        })
        .collect();
    Some(Authentication { kind, properties })
}

fn builtin_authentication_kind(auth_type: &str) -> Option<AuthenticationKind> {
    BUILTIN_AUTHENTICATION_KINDS
        .iter()
        .find_map(|(name, kind)| (*name == auth_type).then(|| kind.clone()))
}

fn diagnose_authentication_support(
    kind: &AuthenticationKind,
    request_id: &str,
    diagnostics: &mut Vec<ImportDiagnostic>,
) {
    if matches!(kind, AuthenticationKind::Basic | AuthenticationKind::Bearer) {
        return;
    }
    diagnostics.push(warning(
        "execution_unsupported",
        "http_request",
        Some(request_id),
        Some("authenticationType"),
        &format!(
            "authentication type '{}' is preserved but the current Probe HTTP engine cannot execute it",
            kind.as_str()
        ),
    ));
}

fn json_auth_value(
    value: &Value,
    request_id: &str,
    field: &str,
    diagnostics: &mut Vec<ImportDiagnostic>,
) -> AuthenticationValue {
    match value {
        Value::Null => AuthenticationValue::Null,
        Value::Bool(value) => AuthenticationValue::Boolean(*value),
        Value::Number(value) => AuthenticationValue::Number(value.to_string()),
        Value::String(value) => AuthenticationValue::String(convert_templates(
            value,
            "http_request",
            request_id,
            field,
            diagnostics,
        )),
        _ => json_auth_container(value, request_id, field, diagnostics),
    }
}

fn json_auth_container(
    value: &Value,
    request_id: &str,
    field: &str,
    diagnostics: &mut Vec<ImportDiagnostic>,
) -> AuthenticationValue {
    match value {
        Value::Array(values) => AuthenticationValue::Sequence(
            values
                .iter()
                .map(|value| json_auth_value(value, request_id, field, diagnostics))
                .collect(),
        ),
        Value::Object(values) => AuthenticationValue::Object(
            values
                .iter()
                .map(|(name, value)| {
                    (
                        name.clone(),
                        json_auth_value(value, request_id, field, diagnostics),
                    )
                })
                .collect(),
        ),
        _ => AuthenticationValue::Null,
    }
}

struct CookieSettings {
    send_cookies: bool,
    store_cookies: bool,
}

struct EffectiveSettings {
    timeout: i64,
    follow_redirects: bool,
    validate_certificates: bool,
    cookies: CookieSettings,
}

impl EffectiveSettings {
    fn from_workspace(workspace: &YaakWorkspace) -> Self {
        Self {
            timeout: workspace.setting_request_timeout.unwrap_or(0),
            follow_redirects: workspace.setting_follow_redirects.unwrap_or(true),
            validate_certificates: workspace.setting_validate_certificates.unwrap_or(true),
            cookies: CookieSettings {
                send_cookies: workspace.setting_send_cookies.unwrap_or(true),
                store_cookies: workspace.setting_store_cookies.unwrap_or(true),
            },
        }
    }

    fn apply_folder(&mut self, folder: &YaakFolder) {
        override_setting(&folder.setting_request_timeout, &mut self.timeout);
        override_setting(&folder.setting_follow_redirects, &mut self.follow_redirects);
        override_setting(
            &folder.setting_validate_certificates,
            &mut self.validate_certificates,
        );
        override_setting(&folder.setting_send_cookies, &mut self.cookies.send_cookies);
        override_setting(
            &folder.setting_store_cookies,
            &mut self.cookies.store_cookies,
        );
    }

    fn apply_request(&mut self, request: &YaakHttpRequest) {
        override_setting(&request.setting_request_timeout, &mut self.timeout);
        override_setting(
            &request.setting_follow_redirects,
            &mut self.follow_redirects,
        );
        override_setting(
            &request.setting_validate_certificates,
            &mut self.validate_certificates,
        );
        override_setting(
            &request.setting_send_cookies,
            &mut self.cookies.send_cookies,
        );
        override_setting(
            &request.setting_store_cookies,
            &mut self.cookies.store_cookies,
        );
    }

    fn validate(&self, request_id: &str, diagnostics: &mut Vec<ImportDiagnostic>) {
        if !self.validate_certificates {
            diagnostics.push(lossy(
                "unsupported_setting",
                "http_request",
                Some(request_id),
                Some("settingValidateCertificates"),
                "disabling certificate validation cannot be represented by the current Probe domain",
            ));
        }
        if !self.cookies.send_cookies || !self.cookies.store_cookies {
            diagnostics.push(lossy(
                "unsupported_setting",
                "http_request",
                Some(request_id),
                Some("cookieSettings"),
                "Yaak cookie-jar settings cannot be represented by the current Probe domain",
            ));
        }
    }

    fn into_request_settings(self) -> RequestSettings {
        RequestSettings {
            timeout: timeout_from_millis(self.timeout),
            follow_redirects: Some(self.follow_redirects),
            max_redirects: None,
        }
    }
}

fn effective_settings(
    workspace: &YaakWorkspace,
    ancestors: &[&YaakFolder],
    request: &YaakHttpRequest,
    diagnostics: &mut Vec<ImportDiagnostic>,
) -> RequestSettings {
    let mut settings = EffectiveSettings::from_workspace(workspace);
    for folder in ancestors {
        settings.apply_folder(folder);
    }
    settings.apply_request(request);
    settings.validate(&request.id, diagnostics);
    settings.into_request_settings()
}

fn timeout_from_millis(timeout: i64) -> Option<Duration> {
    if timeout <= 0 {
        return None;
    }
    Some(Duration::from_millis(
        u64::try_from(timeout).unwrap_or_default(),
    ))
}

fn override_setting<T: Copy + Default>(setting: &Option<InheritedSetting<T>>, value: &mut T) {
    if let Some(setting) = setting
        && setting.enabled.unwrap_or(false)
    {
        *value = setting.value;
    }
}

fn convert_body(
    request: &YaakHttpRequest,
    diagnostics: &mut Vec<ImportDiagnostic>,
) -> Option<RequestBody> {
    let body_type = request.body_type.as_deref()?;
    let body = match raw_body_kind(body_type) {
        Some(kind) => Body::Raw(RawBody {
            kind,
            data: body_text(request, diagnostics),
        }),
        None => convert_structured_body(request, body_type, diagnostics),
    };
    Some(RequestBody::Single(body))
}

fn raw_body_kind(body_type: &str) -> Option<RawBodyKind> {
    match body_type {
        "application/json" | "graphql" => Some(RawBodyKind::Json),
        "application/xml" | "text/xml" => Some(RawBodyKind::Xml),
        "application/sparql-query" => Some(RawBodyKind::Sparql),
        "text/plain" | "other" => Some(RawBodyKind::Text),
        _ => None,
    }
}

fn convert_structured_body(
    request: &YaakHttpRequest,
    body_type: &str,
    diagnostics: &mut Vec<ImportDiagnostic>,
) -> Body {
    match body_type {
        "application/x-www-form-urlencoded" => {
            Body::FormUrlEncoded(convert_form_fields(request, diagnostics))
        }
        "multipart/form-data" => Body::Multipart(convert_multipart_parts(request, diagnostics)),
        "binary" => convert_binary_body(request, diagnostics),
        other => unsupported_body(request, other, diagnostics),
    }
}

fn convert_form_fields(
    request: &YaakHttpRequest,
    diagnostics: &mut Vec<ImportDiagnostic>,
) -> Vec<FormField> {
    body_forms(request)
        .into_iter()
        .map(|field| FormField {
            name: convert_templates(
                &field.name,
                "http_request",
                &request.id,
                "body.form.name",
                diagnostics,
            ),
            value: convert_templates(
                field.value.as_deref().unwrap_or_default(),
                "http_request",
                &request.id,
                "body.form.value",
                diagnostics,
            ),
            disabled: !field.enabled.unwrap_or(true),
        })
        .collect()
}

fn convert_multipart_parts(
    request: &YaakHttpRequest,
    diagnostics: &mut Vec<ImportDiagnostic>,
) -> Vec<MultipartPart> {
    body_forms(request)
        .into_iter()
        .map(|field| convert_multipart_part(field, &request.id, diagnostics))
        .collect()
}

fn convert_multipart_part(
    field: YaakFormField,
    request_id: &str,
    diagnostics: &mut Vec<ImportDiagnostic>,
) -> MultipartPart {
    let file = field.file.as_deref();
    MultipartPart {
        name: convert_templates(
            &field.name,
            "http_request",
            request_id,
            "body.form.name",
            diagnostics,
        ),
        kind: if file.is_some() {
            MultipartPartKind::File
        } else {
            MultipartPartKind::Text
        },
        value: MultipartValue::Single(convert_templates(
            file.or(field.value.as_deref()).unwrap_or_default(),
            "http_request",
            request_id,
            "body.form.value",
            diagnostics,
        )),
        content_type: field.content_type,
        disabled: !field.enabled.unwrap_or(true),
    }
}

fn convert_binary_body(request: &YaakHttpRequest, diagnostics: &mut Vec<ImportDiagnostic>) -> Body {
    let file_path = request
        .body
        .get("filePath")
        .and_then(Value::as_str)
        .unwrap_or_default();
    Body::File(vec![FileReference {
        file_path: convert_templates(
            file_path,
            "http_request",
            &request.id,
            "body.filePath",
            diagnostics,
        ),
        content_type: String::new(),
        selected: true,
    }])
}

fn unsupported_body(
    request: &YaakHttpRequest,
    body_type: &str,
    diagnostics: &mut Vec<ImportDiagnostic>,
) -> Body {
    diagnostics.push(lossy(
        "unsupported_body_type",
        "http_request",
        Some(&request.id),
        Some("bodyType"),
        &format!("Yaak body type '{body_type}' is not supported"),
    ));
    Body::Raw(RawBody {
        kind: RawBodyKind::Text,
        data: body_text(request, diagnostics),
    })
}

fn body_text(request: &YaakHttpRequest, diagnostics: &mut Vec<ImportDiagnostic>) -> String {
    convert_templates(
        request
            .body
            .get("text")
            .and_then(Value::as_str)
            .unwrap_or_default(),
        "http_request",
        &request.id,
        "body.text",
        diagnostics,
    )
}

fn body_forms(request: &YaakHttpRequest) -> Vec<YaakFormField> {
    request
        .body
        .get("form")
        .cloned()
        .and_then(|value| serde_json::from_value(value).ok())
        .unwrap_or_default()
}
