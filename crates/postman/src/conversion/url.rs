use probe_core::{ImportDiagnostic, QueryParameter};
use serde::Deserialize;
use serde_json::Value;

use super::{
    convert_string,
    variables::{diagnose_variable_metadata, variable_name},
};
use crate::{
    PostmanImportError,
    diagnostics::{
        extra_fields as diagnose_extra_fields, meaningful, nonempty,
        nonempty_description as diagnose_nonempty_description, value_string,
    },
    schema::{PostmanParameter, PostmanUrl, PostmanVariable},
};

pub(super) fn convert_url(
    value: &Value,
    resource_id: &str,
    diagnostics: &mut Vec<ImportDiagnostic>,
) -> Result<(String, Vec<QueryParameter>, Vec<QueryParameter>), PostmanImportError> {
    if let Some(url) = value.as_str() {
        return Ok((
            convert_string(url, "request", resource_id, "url", diagnostics),
            Vec::new(),
            Vec::new(),
        ));
    }
    let url = parse_url(value, resource_id)?;
    diagnose_extra_fields("url", Some(resource_id), &url.extra, diagnostics);
    let query_parameters = url
        .query
        .iter()
        .map(|parameter| convert_query_parameter(parameter, resource_id, diagnostics))
        .collect::<Vec<_>>();
    let path_parameters = url
        .variable
        .iter()
        .map(|variable| convert_path_parameter(variable, resource_id, diagnostics))
        .collect::<Vec<_>>();
    let base = resolve_url_base(&url, resource_id, &query_parameters)?;
    Ok((
        convert_string(&base, "request", resource_id, "url", diagnostics),
        query_parameters,
        path_parameters,
    ))
}

fn parse_url(value: &Value, resource_id: &str) -> Result<PostmanUrl, PostmanImportError> {
    PostmanUrl::deserialize(value).map_err(|error| {
        PostmanImportError::Invalid(format!(
            "invalid Postman URL for request '{resource_id}': {error}"
        ))
    })
}

fn convert_query_parameter(
    parameter: &PostmanParameter,
    resource_id: &str,
    diagnostics: &mut Vec<ImportDiagnostic>,
) -> QueryParameter {
    diagnose_nonempty_description(
        "query_parameter",
        resource_id,
        &parameter.description,
        diagnostics,
    );
    diagnose_extra_fields(
        "query_parameter",
        Some(resource_id),
        &parameter.extra,
        diagnostics,
    );
    QueryParameter {
        name: value_string(&parameter.key),
        value: convert_string(
            &value_string(&parameter.value),
            "request",
            resource_id,
            "url.query.value",
            diagnostics,
        ),
        disabled: parameter.disabled,
    }
}

fn convert_path_parameter(
    variable: &PostmanVariable,
    resource_id: &str,
    diagnostics: &mut Vec<ImportDiagnostic>,
) -> QueryParameter {
    diagnose_variable_metadata(variable, "path_variable", resource_id, diagnostics);
    QueryParameter {
        name: variable_name(variable).unwrap_or_default(),
        value: convert_string(
            &value_string(&variable.value),
            "request",
            resource_id,
            "url.variable.value",
            diagnostics,
        ),
        disabled: variable.disabled,
    }
}

fn resolve_url_base(
    url: &PostmanUrl,
    resource_id: &str,
    query_parameters: &[QueryParameter],
) -> Result<String, PostmanImportError> {
    let raw = raw_url_text(url);
    let base = if has_structured_url(url) {
        reconstruct_url(url)
    } else if query_parameters.is_empty() {
        raw
    } else {
        strip_query_preserving_fragment(&raw)
    };
    if base.trim().is_empty() {
        return Err(PostmanImportError::Invalid(format!(
            "Postman request '{resource_id}' has no usable URL"
        )));
    }
    Ok(base)
}

fn raw_url_text(url: &PostmanUrl) -> String {
    url.raw
        .as_deref()
        .filter(|raw| !raw.trim().is_empty())
        .map(str::to_owned)
        .unwrap_or_default()
}

fn has_structured_url(url: &PostmanUrl) -> bool {
    url.protocol
        .as_deref()
        .is_some_and(|value| !value.is_empty())
        || meaningful(&url.host)
        || meaningful(&url.path)
        || !url.port.is_empty()
        || !url.hash.is_empty()
}

fn reconstruct_url(url: &PostmanUrl) -> String {
    let mut result = url_prefix(url);
    append_port(&mut result, &url.port);
    append_path(&mut result, &url.path);
    append_hash(&mut result, &url.hash);
    result
}

fn url_prefix(url: &PostmanUrl) -> String {
    let host = url_host(&url.host);
    match url.protocol.as_deref() {
        Some(protocol) if !protocol.is_empty() => format!("{protocol}://{host}"),
        _ => host,
    }
}

fn url_host(value: &Value) -> String {
    match value {
        Value::String(value) => value.clone(),
        Value::Array(values) => values
            .iter()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join("."),
        _ => String::new(),
    }
}

fn append_port(result: &mut String, port: &str) {
    if let Some(port) = nonempty(port) {
        result.push(':');
        result.push_str(&port);
    }
}

fn append_path(result: &mut String, value: &Value) {
    let path = url_path(value);
    if !path.is_empty() {
        result.push('/');
        result.push_str(&path);
    }
}

fn url_path(value: &Value) -> String {
    match value {
        Value::String(value) => value.trim_start_matches('/').to_owned(),
        Value::Array(values) => values
            .iter()
            .filter_map(path_segment)
            .collect::<Vec<_>>()
            .join("/"),
        _ => String::new(),
    }
}

fn path_segment(value: &Value) -> Option<String> {
    value.as_str().map(str::to_owned).or_else(|| {
        value
            .get("value")
            .and_then(Value::as_str)
            .map(str::to_owned)
    })
}

fn append_hash(result: &mut String, hash: &str) {
    if let Some(hash) = nonempty(hash) {
        result.push('#');
        result.push_str(&hash);
    }
}

fn strip_query_preserving_fragment(raw: &str) -> String {
    let Some(query) = raw.find('?') else {
        return raw.to_owned();
    };
    let fragment = raw[query..]
        .find('#')
        .map(|offset| &raw[query + offset..])
        .unwrap_or_default();
    format!("{}{}", &raw[..query], fragment)
}
