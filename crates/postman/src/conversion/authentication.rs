use std::collections::BTreeMap;

use probe_core::{Authentication, AuthenticationKind, AuthenticationValue, ImportDiagnostic};
use serde_json::{Map, Value};

use super::convert_string;
use crate::{
    PostmanImportError, PostmanSourceFormat,
    diagnostics::{lossy, meaningful, value_string, warning},
};

const BUILTIN_AUTHENTICATION_KINDS: &[(&str, AuthenticationKind)] = &[
    ("apikey", AuthenticationKind::ApiKey),
    ("awsv4", AuthenticationKind::AwsV4),
    ("basic", AuthenticationKind::Basic),
    ("bearer", AuthenticationKind::Bearer),
    ("digest", AuthenticationKind::Digest),
    ("ntlm", AuthenticationKind::Ntlm),
    ("oauth1", AuthenticationKind::OAuth1),
    ("oauth2", AuthenticationKind::OAuth2),
];

pub(super) fn convert_authentication(
    auth: Option<&Value>,
    format: PostmanSourceFormat,
    resource_id: &str,
    diagnostics: &mut Vec<ImportDiagnostic>,
) -> Result<Option<Authentication>, PostmanImportError> {
    let Some(object) = authentication_object(auth, resource_id)? else {
        return Ok(None);
    };
    let auth_type = authentication_type(object, resource_id)?;
    if auth_type == "noauth" {
        return Ok(None);
    }
    diagnose_inactive_auth(object, auth_type, resource_id, diagnostics);
    let kind = authentication_kind(auth_type);
    diagnose_execution_support(&kind, resource_id, diagnostics);
    let properties = convert_properties(
        format,
        object.get(auth_type).unwrap_or(&Value::Null),
        resource_id,
        diagnostics,
    )?;
    Ok(Some(Authentication { kind, properties }))
}

fn authentication_object<'a>(
    auth: Option<&'a Value>,
    resource_id: &str,
) -> Result<Option<&'a Map<String, Value>>, PostmanImportError> {
    let Some(auth) = auth.filter(|auth| !auth.is_null()) else {
        return Ok(None);
    };
    let object = auth.as_object().ok_or_else(|| {
        PostmanImportError::Invalid(format!(
            "Postman authentication for request '{resource_id}' must be an object"
        ))
    })?;
    Ok(Some(object))
}

fn authentication_type<'a>(
    object: &'a Map<String, Value>,
    resource_id: &str,
) -> Result<&'a str, PostmanImportError> {
    object.get("type").and_then(Value::as_str).ok_or_else(|| {
        PostmanImportError::Invalid(format!(
            "Postman authentication for request '{resource_id}' is missing type"
        ))
    })
}

fn diagnose_inactive_auth(
    object: &Map<String, Value>,
    auth_type: &str,
    resource_id: &str,
    diagnostics: &mut Vec<ImportDiagnostic>,
) {
    for (field, value) in object {
        if field != "type" && field != auth_type && meaningful(value) {
            diagnostics.push(lossy(
                "inactive_auth_configuration",
                "request",
                Some(resource_id),
                Some(field),
                "inactive Postman authentication configuration cannot be represented on the selected authentication method",
            ));
        }
    }
}

fn authentication_kind(auth_type: &str) -> AuthenticationKind {
    BUILTIN_AUTHENTICATION_KINDS
        .iter()
        .find_map(|(name, kind)| (*name == auth_type).then(|| kind.clone()))
        .unwrap_or_else(|| AuthenticationKind::Other(auth_type.to_owned()))
}

fn diagnose_execution_support(
    kind: &AuthenticationKind,
    resource_id: &str,
    diagnostics: &mut Vec<ImportDiagnostic>,
) {
    if !matches!(kind, AuthenticationKind::Basic | AuthenticationKind::Bearer) {
        diagnostics.push(warning(
            "execution_unsupported",
            "request",
            Some(resource_id),
            Some("auth.type"),
            &format!(
                "authentication type '{}' is preserved but the current Probe HTTP engine cannot execute it",
                kind.as_str()
            ),
        ));
    }
}

fn convert_properties(
    format: PostmanSourceFormat,
    value: &Value,
    resource_id: &str,
    diagnostics: &mut Vec<ImportDiagnostic>,
) -> Result<BTreeMap<String, AuthenticationValue>, PostmanImportError> {
    match format {
        PostmanSourceFormat::CollectionV2 => convert_v2_properties(value, resource_id, diagnostics),
        PostmanSourceFormat::CollectionV2_1 => {
            convert_v21_properties(value, resource_id, diagnostics)
        }
    }
}

fn convert_v2_properties(
    value: &Value,
    resource_id: &str,
    diagnostics: &mut Vec<ImportDiagnostic>,
) -> Result<BTreeMap<String, AuthenticationValue>, PostmanImportError> {
    match value {
        Value::Null => Ok(BTreeMap::new()),
        Value::Object(properties) => Ok(properties
            .iter()
            .map(|(name, value)| (name.clone(), auth_value(value, resource_id, diagnostics)))
            .collect()),
        _ => Err(PostmanImportError::Invalid(format!(
            "Postman v2 authentication properties for request '{resource_id}' must be an object"
        ))),
    }
}

fn convert_v21_properties(
    value: &Value,
    resource_id: &str,
    diagnostics: &mut Vec<ImportDiagnostic>,
) -> Result<BTreeMap<String, AuthenticationValue>, PostmanImportError> {
    match value {
        Value::Null => Ok(BTreeMap::new()),
        Value::Array(attributes) => attributes
            .iter()
            .map(|attribute| convert_attribute(attribute, resource_id, diagnostics))
            .collect(),
        _ => Err(PostmanImportError::Invalid(format!(
            "Postman v2.1 authentication properties for request '{resource_id}' must be an array"
        ))),
    }
}

fn convert_attribute(
    attribute: &Value,
    resource_id: &str,
    diagnostics: &mut Vec<ImportDiagnostic>,
) -> Result<(String, AuthenticationValue), PostmanImportError> {
    let attribute = attribute_object(attribute, resource_id)?;
    let key = attribute_key(attribute, resource_id)?;
    diagnose_unknown_attribute_fields(attribute, resource_id, diagnostics);
    let value = attribute.get("value").unwrap_or(&Value::Null);
    let value_type = attribute.get("type").and_then(Value::as_str);
    Ok((
        key,
        typed_auth_value(value, value_type, resource_id, diagnostics),
    ))
}

fn attribute_object<'a>(
    attribute: &'a Value,
    resource_id: &str,
) -> Result<&'a Map<String, Value>, PostmanImportError> {
    attribute.as_object().ok_or_else(|| {
        PostmanImportError::Invalid(format!(
            "Postman authentication attribute for request '{resource_id}' must be an object"
        ))
    })
}

fn attribute_key(
    attribute: &Map<String, Value>,
    resource_id: &str,
) -> Result<String, PostmanImportError> {
    attribute
        .get("key")
        .and_then(Value::as_str)
        .filter(|key| !key.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| {
            PostmanImportError::Invalid(format!(
                "Postman authentication attribute for request '{resource_id}' is missing key"
            ))
        })
}

fn diagnose_unknown_attribute_fields(
    attribute: &Map<String, Value>,
    resource_id: &str,
    diagnostics: &mut Vec<ImportDiagnostic>,
) {
    for (field, value) in attribute {
        if !matches!(field.as_str(), "key" | "value" | "type") && meaningful(value) {
            diagnostics.push(lossy(
                "unknown_field",
                "authentication_attribute",
                Some(resource_id),
                Some(field),
                &format!(
                    "unknown Postman authentication field '{field}' cannot be guaranteed to survive import"
                ),
            ));
        }
    }
}

fn auth_value(
    value: &Value,
    resource_id: &str,
    diagnostics: &mut Vec<ImportDiagnostic>,
) -> AuthenticationValue {
    match value {
        Value::Null => AuthenticationValue::Null,
        Value::Bool(value) => AuthenticationValue::Boolean(*value),
        Value::Number(value) => AuthenticationValue::Number(value.to_string()),
        Value::String(value) => AuthenticationValue::String(convert_string(
            value,
            "request",
            resource_id,
            "auth.value",
            diagnostics,
        )),
        _ => auth_container_value(value, resource_id, diagnostics),
    }
}

fn auth_container_value(
    value: &Value,
    resource_id: &str,
    diagnostics: &mut Vec<ImportDiagnostic>,
) -> AuthenticationValue {
    match value {
        Value::Array(values) => AuthenticationValue::Sequence(
            values
                .iter()
                .map(|value| auth_value(value, resource_id, diagnostics))
                .collect(),
        ),
        Value::Object(values) => AuthenticationValue::Object(
            values
                .iter()
                .map(|(name, value)| (name.clone(), auth_value(value, resource_id, diagnostics)))
                .collect(),
        ),
        _ => AuthenticationValue::Null,
    }
}

fn typed_auth_value(
    value: &Value,
    value_type: Option<&str>,
    resource_id: &str,
    diagnostics: &mut Vec<ImportDiagnostic>,
) -> AuthenticationValue {
    match value_type {
        Some("boolean") => boolean_auth_value(value, resource_id, diagnostics),
        Some("number") => AuthenticationValue::Number(convert_string(
            &value_string(value),
            "request",
            resource_id,
            "auth.value",
            diagnostics,
        )),
        Some("string") => AuthenticationValue::String(convert_string(
            &value_string(value),
            "request",
            resource_id,
            "auth.value",
            diagnostics,
        )),
        Some("any" | "default") | None => auth_value(value, resource_id, diagnostics),
        Some(kind) => {
            diagnose_unsupported_auth_value_type(kind, resource_id, diagnostics);
            auth_value(value, resource_id, diagnostics)
        }
    }
}

fn boolean_auth_value(
    value: &Value,
    resource_id: &str,
    diagnostics: &mut Vec<ImportDiagnostic>,
) -> AuthenticationValue {
    match value {
        Value::Bool(value) => AuthenticationValue::Boolean(*value),
        Value::String(value) if value.eq_ignore_ascii_case("true") => {
            AuthenticationValue::Boolean(true)
        }
        Value::String(value) if value.eq_ignore_ascii_case("false") => {
            AuthenticationValue::Boolean(false)
        }
        _ => auth_value(value, resource_id, diagnostics),
    }
}

fn diagnose_unsupported_auth_value_type(
    kind: &str,
    resource_id: &str,
    diagnostics: &mut Vec<ImportDiagnostic>,
) {
    diagnostics.push(lossy(
        "unsupported_auth_value_type",
        "authentication_attribute",
        Some(resource_id),
        Some("type"),
        &format!("Postman authentication value type '{kind}' is not supported"),
    ));
}
