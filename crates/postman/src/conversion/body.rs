use probe_core::{
    Body, FileReference, FormField, ImportDiagnostic, MultipartPart, MultipartPartKind,
    MultipartValue, RawBody, RawBodyKind, RequestBody,
};
use serde::Deserialize;
use serde_json::{Map, Value};

use super::convert_string;
use crate::{
    PostmanImportError,
    diagnostics::{
        extra_fields as diagnose_extra_fields, json_text, lossy, meaningful,
        nonempty_description as diagnose_nonempty_description, value_string, warning,
    },
    schema::{PostmanBody, PostmanFile, PostmanFormParameter, PostmanParameter},
};

pub(super) fn convert_body(
    value: &Value,
    resource_id: &str,
    diagnostics: &mut Vec<ImportDiagnostic>,
) -> Result<Option<RequestBody>, PostmanImportError> {
    if value.is_null() {
        return Ok(None);
    }
    let body = parse_body(value, resource_id)?;
    diagnose_extra_fields("body", Some(resource_id), &body.extra, diagnostics);
    if body.disabled {
        diagnose_disabled_body(resource_id, diagnostics);
        return Ok(None);
    }
    let Some(mode) = body.mode.as_deref() else {
        return Ok(None);
    };
    diagnose_body_options(mode, &body.options, resource_id, diagnostics);
    diagnose_inactive_body_data(&body, mode, resource_id, diagnostics);
    convert_selected_body(&body, mode, resource_id, diagnostics)
}

fn parse_body(value: &Value, resource_id: &str) -> Result<PostmanBody, PostmanImportError> {
    PostmanBody::deserialize(value).map_err(|error| {
        PostmanImportError::Invalid(format!(
            "invalid Postman body for request '{resource_id}': {error}"
        ))
    })
}

fn diagnose_disabled_body(resource_id: &str, diagnostics: &mut Vec<ImportDiagnostic>) {
    diagnostics.push(lossy(
        "unsupported_body_state",
        "request",
        Some(resource_id),
        Some("body.disabled"),
        "a disabled Postman body cannot be represented by the current Probe domain",
    ));
}

fn convert_selected_body(
    body: &PostmanBody,
    mode: &str,
    resource_id: &str,
    diagnostics: &mut Vec<ImportDiagnostic>,
) -> Result<Option<RequestBody>, PostmanImportError> {
    let converted = match mode {
        "raw" => Some(convert_raw_body(body, resource_id, diagnostics)),
        "urlencoded" => Some(convert_urlencoded_body(body, resource_id, diagnostics)),
        "formdata" => Some(convert_multipart_body(body, resource_id, diagnostics)),
        other => convert_other_body(body, other, resource_id, diagnostics),
    };
    Ok(converted.map(RequestBody::Single))
}

fn convert_other_body(
    body: &PostmanBody,
    mode: &str,
    resource_id: &str,
    diagnostics: &mut Vec<ImportDiagnostic>,
) -> Option<Body> {
    match mode {
        "file" => Some(convert_file_body(
            body.file.as_ref(),
            resource_id,
            diagnostics,
        )),
        "graphql" => Some(convert_graphql_body(body)),
        other => {
            diagnostics.push(lossy(
                "unsupported_body_type",
                "request",
                Some(resource_id),
                Some("body.mode"),
                &format!("Postman body mode '{other}' is not supported"),
            ));
            None
        }
    }
}

fn convert_graphql_body(body: &PostmanBody) -> Body {
    Body::Raw(RawBody {
        kind: RawBodyKind::Json,
        data: json_text(body.graphql.as_ref().unwrap_or(&Value::Null)),
    })
}

fn convert_raw_body(
    body: &PostmanBody,
    resource_id: &str,
    diagnostics: &mut Vec<ImportDiagnostic>,
) -> Body {
    let kind = match body
        .options
        .pointer("/raw/language")
        .and_then(Value::as_str)
    {
        Some("json") => RawBodyKind::Json,
        Some("xml") => RawBodyKind::Xml,
        Some("sparql") => RawBodyKind::Sparql,
        _ => RawBodyKind::Text,
    };
    Body::Raw(RawBody {
        kind,
        data: convert_string(
            body.raw.as_deref().unwrap_or_default(),
            "request",
            resource_id,
            "body.raw",
            diagnostics,
        ),
    })
}

fn convert_urlencoded_body(
    body: &PostmanBody,
    resource_id: &str,
    diagnostics: &mut Vec<ImportDiagnostic>,
) -> Body {
    Body::FormUrlEncoded(
        body.urlencoded
            .iter()
            .map(|field| convert_urlencoded_field(field, resource_id, diagnostics))
            .collect(),
    )
}

fn convert_urlencoded_field(
    field: &PostmanParameter,
    resource_id: &str,
    diagnostics: &mut Vec<ImportDiagnostic>,
) -> FormField {
    diagnose_nonempty_description("form_field", resource_id, &field.description, diagnostics);
    diagnose_extra_fields("form_field", Some(resource_id), &field.extra, diagnostics);
    FormField {
        name: value_string(&field.key),
        value: convert_string(
            &value_string(&field.value),
            "request",
            resource_id,
            "body.urlencoded.value",
            diagnostics,
        ),
        disabled: field.disabled,
    }
}

fn convert_multipart_body(
    body: &PostmanBody,
    resource_id: &str,
    diagnostics: &mut Vec<ImportDiagnostic>,
) -> Body {
    Body::Multipart(
        body.formdata
            .iter()
            .map(|field| convert_multipart_field(field, resource_id, diagnostics))
            .collect(),
    )
}

fn convert_multipart_field(
    field: &PostmanFormParameter,
    resource_id: &str,
    diagnostics: &mut Vec<ImportDiagnostic>,
) -> MultipartPart {
    diagnose_nonempty_description(
        "multipart_part",
        resource_id,
        &field.description,
        diagnostics,
    );
    diagnose_extra_fields(
        "multipart_part",
        Some(resource_id),
        &field.extra,
        diagnostics,
    );
    let is_file = field.field_type.as_deref() == Some("file");
    let value = if is_file {
        multipart_file_value(&field.src, resource_id, diagnostics)
    } else {
        MultipartValue::Single(convert_string(
            &value_string(&field.value),
            "request",
            resource_id,
            "body.formdata.value",
            diagnostics,
        ))
    };
    MultipartPart {
        name: value_string(&field.key),
        kind: if is_file {
            MultipartPartKind::File
        } else {
            MultipartPartKind::Text
        },
        value,
        content_type: field.content_type.clone(),
        disabled: field.disabled,
    }
}

fn convert_file_body(
    file: Option<&PostmanFile>,
    resource_id: &str,
    diagnostics: &mut Vec<ImportDiagnostic>,
) -> Body {
    if let Some(file) = file {
        diagnose_extra_fields("body_file", Some(resource_id), &file.extra, diagnostics);
        diagnose_embedded_file(file, resource_id, diagnostics);
    }
    let src = file.map_or(&Value::Null, |file| &file.src);
    let file_path = value_string(src);
    diagnose_file_relink(&file_path, resource_id, diagnostics);
    Body::File(vec![FileReference {
        file_path,
        content_type: String::new(),
        selected: !src.is_null(),
    }])
}

fn diagnose_embedded_file(
    file: &PostmanFile,
    resource_id: &str,
    diagnostics: &mut Vec<ImportDiagnostic>,
) {
    if file
        .content
        .as_deref()
        .is_some_and(|content| !content.is_empty())
    {
        diagnostics.push(lossy(
            "unsupported_embedded_file",
            "request",
            Some(resource_id),
            Some("body.file.content"),
            "embedded Postman file content cannot be represented by the current Probe domain",
        ));
    }
}

fn diagnose_file_relink(
    file_path: &str,
    resource_id: &str,
    diagnostics: &mut Vec<ImportDiagnostic>,
) {
    if !file_path.is_empty() {
        diagnostics.push(warning(
            "file_relink_required",
            "request",
            Some(resource_id),
            Some("body.file.src"),
            "Postman exports may store only a file name; relink the file before execution",
        ));
    }
}

fn diagnose_body_options(
    mode: &str,
    options: &Value,
    resource_id: &str,
    diagnostics: &mut Vec<ImportDiagnostic>,
) {
    if !meaningful(options) {
        return;
    }
    if mode != "raw" {
        diagnostics.push(lossy(
            "unsupported_body_options",
            "request",
            Some(resource_id),
            Some("body.options"),
            "Postman body options for this mode cannot be represented by the current Probe domain",
        ));
        return;
    }
    let Some(options) = options.as_object() else {
        diagnostics.push(lossy(
            "unsupported_body_options",
            "request",
            Some(resource_id),
            Some("body.options"),
            "Postman raw-body options are not in the supported object form",
        ));
        return;
    };
    diagnose_unknown_option_fields(options, &["raw"], resource_id, "body", diagnostics);
    let Some(raw) = options.get("raw").filter(|value| meaningful(value)) else {
        return;
    };
    diagnose_raw_body_options(raw, resource_id, diagnostics);
}

fn diagnose_raw_body_options(
    raw: &Value,
    resource_id: &str,
    diagnostics: &mut Vec<ImportDiagnostic>,
) {
    let Some(raw) = raw.as_object() else {
        diagnostics.push(lossy(
            "unsupported_body_options",
            "request",
            Some(resource_id),
            Some("body.options.raw"),
            "Postman raw-body options are not in the supported object form",
        ));
        return;
    };
    diagnose_unknown_option_fields(raw, &["language"], resource_id, "raw-body", diagnostics);
    if let Some(language) = raw.get("language").and_then(Value::as_str)
        && !matches!(language, "" | "json" | "xml" | "sparql" | "text")
    {
        diagnostics.push(lossy(
            "unsupported_raw_language",
            "request",
            Some(resource_id),
            Some("body.options.raw.language"),
            &format!("Postman raw-body language '{language}' is imported as plain text"),
        ));
    }
}

fn diagnose_unknown_option_fields(
    options: &Map<String, Value>,
    allowed: &[&str],
    resource_id: &str,
    label: &str,
    diagnostics: &mut Vec<ImportDiagnostic>,
) {
    for (field, value) in options {
        if allowed.contains(&field.as_str()) || !meaningful(value) {
            continue;
        }
        diagnostics.push(lossy(
            "unknown_field",
            "body_options",
            Some(resource_id),
            Some(field),
            &format!(
                "unknown Postman {label} option '{field}' cannot be guaranteed to survive import"
            ),
        ));
    }
}

fn diagnose_inactive_body_data(
    body: &PostmanBody,
    mode: &str,
    resource_id: &str,
    diagnostics: &mut Vec<ImportDiagnostic>,
) {
    diagnose_inactive_raw(body, mode, resource_id, diagnostics);
    diagnose_inactive_urlencoded(body, mode, resource_id, diagnostics);
    diagnose_inactive_formdata(body, mode, resource_id, diagnostics);
    diagnose_inactive_file(body, mode, resource_id, diagnostics);
    diagnose_inactive_graphql(body, mode, resource_id, diagnostics);
}

fn diagnose_inactive_raw(
    body: &PostmanBody,
    mode: &str,
    resource_id: &str,
    diagnostics: &mut Vec<ImportDiagnostic>,
) {
    if mode != "raw" && body.raw.as_deref().is_some_and(|value| !value.is_empty()) {
        diagnose_inactive_field("raw", resource_id, diagnostics);
    }
}

fn diagnose_inactive_urlencoded(
    body: &PostmanBody,
    mode: &str,
    resource_id: &str,
    diagnostics: &mut Vec<ImportDiagnostic>,
) {
    if mode != "urlencoded" && !body.urlencoded.is_empty() {
        diagnose_inactive_field("urlencoded", resource_id, diagnostics);
    }
}

fn diagnose_inactive_formdata(
    body: &PostmanBody,
    mode: &str,
    resource_id: &str,
    diagnostics: &mut Vec<ImportDiagnostic>,
) {
    if mode != "formdata" && !body.formdata.is_empty() {
        diagnose_inactive_field("formdata", resource_id, diagnostics);
    }
}

fn diagnose_inactive_file(
    body: &PostmanBody,
    mode: &str,
    resource_id: &str,
    diagnostics: &mut Vec<ImportDiagnostic>,
) {
    if mode != "file" && body.file.is_some() {
        diagnose_inactive_field("file", resource_id, diagnostics);
    }
}

fn diagnose_inactive_graphql(
    body: &PostmanBody,
    mode: &str,
    resource_id: &str,
    diagnostics: &mut Vec<ImportDiagnostic>,
) {
    if mode != "graphql" && body.graphql.as_ref().is_some_and(meaningful) {
        diagnose_inactive_field("graphql", resource_id, diagnostics);
    }
}

fn diagnose_inactive_field(
    field: &str,
    resource_id: &str,
    diagnostics: &mut Vec<ImportDiagnostic>,
) {
    diagnostics.push(lossy(
        "inactive_body_data",
        "request",
        Some(resource_id),
        Some(field),
        "inactive Postman body data cannot be represented alongside the selected body mode",
    ));
}

fn multipart_file_value(
    value: &Value,
    resource_id: &str,
    diagnostics: &mut Vec<ImportDiagnostic>,
) -> MultipartValue {
    let values = match value {
        Value::Array(values) => values
            .iter()
            .map(|value| multipart_file_path(value, resource_id, diagnostics))
            .collect::<Vec<_>>(),
        Value::Null => Vec::new(),
        value => vec![multipart_file_path(value, resource_id, diagnostics)],
    };
    match <Vec<String> as TryInto<[String; 1]>>::try_into(values) {
        Ok([value]) => MultipartValue::Single(value),
        Err(values) => MultipartValue::Multiple(values),
    }
}

fn multipart_file_path(
    value: &Value,
    resource_id: &str,
    diagnostics: &mut Vec<ImportDiagnostic>,
) -> String {
    convert_string(
        &value_string(value),
        "request",
        resource_id,
        "body.formdata.src",
        diagnostics,
    )
}
