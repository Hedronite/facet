use std::path::Path;

use probe_core::{
    AuthenticationValue, Body, HttpRequest, MultipartPartKind, MultipartValue, RawBodyKind,
    RequestBody, VariableValueType,
};
use probe_http::{HttpResponse, MAX_IN_MEMORY_RESPONSE_BYTES};
use serde_json::{Map, Value, json};

pub(super) fn response_human(
    request: &HttpRequest,
    response: &HttpResponse,
    output: Option<&Path>,
) -> String {
    let method = request.method.as_deref().unwrap_or("<unset>");
    let url = request.url.as_deref().unwrap_or("<unset>");
    let mut rendered = format!(
        "{method} {url}\n\n{} {}\n{} ms\n{}\nFinal URL: {}\nHeaders:\n",
        response.status,
        response.reason,
        response.duration.as_millis(),
        human_size(response.size),
        response.url,
    );
    if response.headers.is_empty() {
        rendered.push_str("  (none)\n");
    } else {
        for header in &response.headers {
            rendered.push_str(&format!("  {}: {}\n", header.name, header.value));
        }
    }
    rendered.push('\n');
    if let Some(output) = output {
        rendered.push_str(&format!("Response body written to {}\n", output.display()));
    } else if !response.body_complete {
        rendered.push_str(&format!(
            "Response body omitted because it exceeds {} bytes; use --output <file>.\n",
            MAX_IN_MEMORY_RESPONSE_BYTES
        ));
    } else if let Ok(body) = std::str::from_utf8(&response.body) {
        rendered.push_str(body);
        if !body.ends_with('\n') {
            rendered.push('\n');
        }
    } else {
        rendered.push_str("Binary response body omitted; use --output <file>.\n");
    }
    rendered
}

pub(super) fn response_json(
    request: &HttpRequest,
    response: &HttpResponse,
    output: Option<&Path>,
) -> Value {
    let output_path = output.map(|path| path.to_string_lossy().into_owned());
    let (content, encoding, omitted, omission_reason) = if output.is_some() {
        (None, None, false, None)
    } else if !response.body_complete {
        (None, None, true, Some("too_large"))
    } else if let Ok(body) = std::str::from_utf8(&response.body) {
        (Some(body), Some("utf8"), false, None)
    } else {
        (None, None, true, Some("binary"))
    };
    json!({
        "request": {
            "method": request.method,
            "url": request.url,
        },
        "response": {
            "body": {
                "content": content,
                "encoding": encoding,
                "omissionReason": omission_reason,
                "omitted": omitted,
                "outputPath": output_path,
            },
            "durationMs": response.duration.as_millis(),
            "headers": response.headers.iter().map(|header| json!({
                "name": header.name,
                "value": header.value,
            })).collect::<Vec<_>>(),
            "reason": response.reason,
            "sizeBytes": response.size,
            "status": response.status,
            "url": response.url,
        }
    })
}

fn human_size(size: usize) -> String {
    if size < 1024 {
        format!("{size} B")
    } else if size < 1024 * 1024 {
        format!("{:.1} KB", size as f64 / 1024.0)
    } else {
        format!("{:.1} MB", size as f64 / (1024.0 * 1024.0))
    }
}

pub(super) fn request_human(
    selector: &str,
    environment: Option<&str>,
    request: &HttpRequest,
) -> String {
    let mut output = String::new();
    output.push_str(&format!(
        "Name: {}\nSelector: {selector}\nEnvironment: {}\nMethod: {}\nURL: {}\n",
        request.metadata.name.as_deref().unwrap_or("<unnamed>"),
        environment.unwrap_or("<none>"),
        request.method.as_deref().unwrap_or("<unset>"),
        request.url.as_deref().unwrap_or("<unset>"),
    ));

    output.push_str("Headers:\n");
    if request.headers.is_empty() {
        output.push_str("  (none)\n");
    } else {
        for header in &request.headers {
            let state = if header.disabled { " [disabled]" } else { "" };
            output.push_str(&format!("  {}: {}{state}\n", header.name, header.value));
        }
    }

    output.push_str("Path parameters:\n");
    if request.path_parameters.is_empty() {
        output.push_str("  (none)\n");
    } else {
        for parameter in &request.path_parameters {
            let state = if parameter.disabled {
                " [disabled]"
            } else {
                ""
            };
            output.push_str(&format!(
                "  :{}={}{state}\n",
                parameter.name, parameter.value
            ));
        }
    }

    output.push_str("Query parameters:\n");
    if request.query_parameters.is_empty() {
        output.push_str("  (none)\n");
    } else {
        for parameter in &request.query_parameters {
            let state = if parameter.disabled {
                " [disabled]"
            } else {
                ""
            };
            output.push_str(&format!(
                "  {}={}{state}\n",
                parameter.name, parameter.value
            ));
        }
    }

    output.push_str(&format!(
        "Body: {}\nAuthentication: {}\n",
        body_summary(request.body.as_ref()),
        request
            .authentication
            .as_ref()
            .map(|auth| auth.kind.as_str())
            .unwrap_or("<unset>"),
    ));
    output
}

pub(super) fn request_json(
    selector: &str,
    environment: Option<&str>,
    request: &HttpRequest,
) -> Value {
    let headers: Vec<_> = request
        .headers
        .iter()
        .map(|header| {
            json!({
                "disabled": header.disabled,
                "name": header.name,
                "value": header.value,
            })
        })
        .collect();
    let query_parameters: Vec<_> = request
        .query_parameters
        .iter()
        .map(|parameter| {
            json!({
                "disabled": parameter.disabled,
                "name": parameter.name,
                "value": parameter.value,
            })
        })
        .collect();
    let path_parameters: Vec<_> = request
        .path_parameters
        .iter()
        .map(|parameter| {
            json!({
                "disabled": parameter.disabled,
                "name": parameter.name,
                "value": parameter.value,
            })
        })
        .collect();
    let authentication = request.authentication.as_ref().map(|auth| {
        let properties: Map<_, _> = auth
            .properties
            .iter()
            .map(|(name, value)| (name.clone(), authentication_value(value)))
            .collect();
        json!({
            "properties": properties,
            "type": auth.kind.as_str(),
        })
    });

    json!({
        "authentication": authentication,
        "body": request.body.as_ref().map(request_body_json),
        "environment": environment,
        "headers": headers,
        "method": request.method,
        "name": request.metadata.name,
        "pathParameters": path_parameters,
        "queryParameters": query_parameters,
        "selector": selector,
        "url": request.url,
    })
}

fn body_summary(body: Option<&RequestBody>) -> &'static str {
    match body {
        None => "<unset>",
        Some(RequestBody::Single(Body::Raw(raw))) => raw_body_kind(&raw.kind),
        Some(RequestBody::Single(Body::FormUrlEncoded(_))) => "form-urlencoded",
        Some(RequestBody::Single(Body::Multipart(_))) => "multipart-form",
        Some(RequestBody::Single(Body::File(_))) => "file",
        Some(RequestBody::Variants(_)) => "variants",
        Some(_) => "<unknown>",
    }
}

fn request_body_json(body: &RequestBody) -> Value {
    match body {
        RequestBody::Single(body) => json!({
            "mode": "single",
            "value": body_json(body),
        }),
        RequestBody::Variants(variants) => json!({
            "mode": "variants",
            "variants": variants.iter().map(|variant| json!({
                "body": body_json(&variant.body),
                "selected": variant.selected,
                "title": variant.title,
            })).collect::<Vec<_>>(),
        }),
        _ => Value::Null,
    }
}

fn body_json(body: &Body) -> Value {
    match body {
        Body::Raw(body) => json!({
            "data": body.data,
            "type": raw_body_kind(&body.kind),
        }),
        Body::FormUrlEncoded(fields) => json!({
            "data": fields.iter().map(|field| json!({
                "disabled": field.disabled,
                "name": field.name,
                "value": field.value,
            })).collect::<Vec<_>>(),
            "type": "form-urlencoded",
        }),
        Body::Multipart(parts) => json!({
            "data": parts.iter().map(|part| json!({
                "contentType": part.content_type,
                "disabled": part.disabled,
                "name": part.name,
                "type": multipart_part_kind(&part.kind),
                "value": multipart_value_json(&part.value),
            })).collect::<Vec<_>>(),
            "type": "multipart-form",
        }),
        Body::File(files) => json!({
            "data": files.iter().map(|file| json!({
                "contentType": file.content_type,
                "filePath": file.file_path,
                "selected": file.selected,
            })).collect::<Vec<_>>(),
            "type": "file",
        }),
        _ => Value::Null,
    }
}

const fn multipart_part_kind(kind: &MultipartPartKind) -> &'static str {
    match kind {
        MultipartPartKind::Text => "text",
        MultipartPartKind::File => "file",
        _ => "unknown",
    }
}

fn multipart_value_json(value: &MultipartValue) -> Value {
    match value {
        MultipartValue::Single(value) => json!(value),
        MultipartValue::Multiple(values) => json!(values),
        _ => Value::Null,
    }
}

const fn raw_body_kind(kind: &RawBodyKind) -> &'static str {
    match kind {
        RawBodyKind::Json => "json",
        RawBodyKind::Text => "text",
        RawBodyKind::Xml => "xml",
        RawBodyKind::Sparql => "sparql",
        _ => "unknown",
    }
}

fn authentication_value(value: &AuthenticationValue) -> Value {
    match value {
        AuthenticationValue::String(value) => json!(value),
        AuthenticationValue::Boolean(value) => json!(value),
        AuthenticationValue::Number(value) => json!({
            "data": value,
            "type": VariableValueType::Number.as_str(),
        }),
        AuthenticationValue::Null => Value::Null,
        AuthenticationValue::Sequence(values) => {
            Value::Array(values.iter().map(authentication_value).collect())
        }
        AuthenticationValue::Object(values) => Value::Object(
            values
                .iter()
                .map(|(name, value)| (name.clone(), authentication_value(value)))
                .collect(),
        ),
        _ => Value::Null,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use probe_core::{BodyVariant, FileReference, FormField, MultipartPart, RawBody};
    use std::collections::BTreeMap;

    #[test]
    fn body_summary_and_raw_kind_cover_all_known_variants() {
        let raw = |kind| {
            RequestBody::Single(Body::Raw(RawBody {
                kind,
                data: "x".to_owned(),
            }))
        };
        assert_eq!(body_summary(None), "<unset>");
        assert_eq!(body_summary(Some(&raw(RawBodyKind::Json))), "json");
        assert_eq!(body_summary(Some(&raw(RawBodyKind::Text))), "text");
        assert_eq!(body_summary(Some(&raw(RawBodyKind::Xml))), "xml");
        assert_eq!(body_summary(Some(&raw(RawBodyKind::Sparql))), "sparql");
        assert_eq!(
            body_summary(Some(&RequestBody::Single(Body::FormUrlEncoded(vec![])))),
            "form-urlencoded"
        );
        assert_eq!(
            body_summary(Some(&RequestBody::Single(Body::Multipart(vec![])))),
            "multipart-form"
        );
        assert_eq!(
            body_summary(Some(&RequestBody::Single(Body::File(vec![])))),
            "file"
        );
        assert_eq!(
            body_summary(Some(&RequestBody::Variants(vec![]))),
            "variants"
        );
    }

    #[test]
    fn body_json_and_multipart_helpers_preserve_exact_shapes() {
        assert_eq!(multipart_part_kind(&MultipartPartKind::Text), "text");
        assert_eq!(multipart_part_kind(&MultipartPartKind::File), "file");
        assert_eq!(
            multipart_value_json(&MultipartValue::Single("a".to_owned())),
            json!("a")
        );
        assert_eq!(
            multipart_value_json(&MultipartValue::Multiple(vec![
                "a".to_owned(),
                "b".to_owned()
            ])),
            json!(["a", "b"])
        );
        let multipart = body_json(&Body::Multipart(vec![MultipartPart {
            name: "f".to_owned(),
            kind: MultipartPartKind::File,
            value: MultipartValue::Multiple(vec!["p1".to_owned()]),
            content_type: Some("text/plain".to_owned()),
            disabled: false,
        }]));
        assert_eq!(
            multipart,
            json!({
                "type": "multipart-form",
                "data": [{
                    "contentType": "text/plain",
                    "disabled": false,
                    "name": "f",
                    "type": "file",
                    "value": ["p1"],
                }]
            })
        );
    }

    #[test]
    fn request_body_json_and_authentication_value_cover_all_variants() {
        let raw = body_json(&Body::Raw(RawBody {
            kind: RawBodyKind::Json,
            data: "{}".to_owned(),
        }));
        assert_eq!(raw.get("type"), Some(&json!("json")));
        assert_eq!(raw_body_kind(&RawBodyKind::Text), "text");
        let variant = request_body_json(&RequestBody::Variants(vec![BodyVariant {
            title: "v1".to_owned(),
            selected: true,
            body: Body::FormUrlEncoded(vec![FormField {
                name: "k".to_owned(),
                value: "v".to_owned(),
                disabled: false,
            }]),
        }]));
        assert_eq!(variant.get("mode"), Some(&json!("variants")));
        let file = body_json(&Body::File(vec![FileReference {
            file_path: "a.bin".to_owned(),
            content_type: "application/octet-stream".to_owned(),
            selected: true,
        }]));
        assert_eq!(file.get("type"), Some(&json!("file")));
        let mut map = BTreeMap::new();
        map.insert("n".to_owned(), AuthenticationValue::Number("42".to_owned()));
        map.insert("b".to_owned(), AuthenticationValue::Boolean(true));
        map.insert("u".to_owned(), AuthenticationValue::Null);
        map.insert(
            "s".to_owned(),
            AuthenticationValue::Sequence(vec![AuthenticationValue::String("ok".to_owned())]),
        );
        let obj = authentication_value(&AuthenticationValue::Object(map));
        assert_eq!(obj.get("b"), Some(&json!(true)));
        assert_eq!(obj.get("n").and_then(|v| v.get("data")), Some(&json!("42")));
        assert_eq!(obj.get("u"), Some(&Value::Null));
        assert_eq!(obj.get("s"), Some(&json!(["ok"])));
    }
}
