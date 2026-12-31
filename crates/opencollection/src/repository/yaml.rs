use probe_core::{
    Authentication, AuthenticationKind, AuthenticationValue, Body, FileReference, FormField,
    Header, MultipartPart, MultipartPartKind, MultipartValue, QueryParameter, RawBody, RawBodyKind,
    RequestBody,
};
use serde_yaml_ng::Value;

pub(super) fn string_key(name: &str) -> Value {
    Value::String(name.to_owned())
}

pub(super) fn set_optional(mapping: &mut serde_yaml_ng::Mapping, name: &str, value: Option<Value>) {
    let key = string_key(name);
    if let Some(value) = value {
        mapping.insert(key, value);
    } else {
        mapping.remove(&key);
    }
}

pub(super) fn set_optional_merged(
    mapping: &mut serde_yaml_ng::Mapping,
    name: &str,
    value: Option<Value>,
) {
    let key = string_key(name);
    if let Some(mut value) = value {
        if let Some(existing) = mapping.remove(&key) {
            merge_yaml(&mut value, existing);
        }
        mapping.insert(key, value);
    } else {
        mapping.remove(&key);
    }
}

pub(super) fn merge_yaml(replacement: &mut Value, existing: Value) {
    match (replacement, existing) {
        (Value::Mapping(replacement), Value::Mapping(existing)) => {
            for (key, old_value) in existing {
                if let Some(new_value) = replacement.get_mut(&key) {
                    merge_yaml(new_value, old_value);
                } else {
                    replacement.insert(key, old_value);
                }
            }
        }
        (Value::Sequence(replacement), Value::Sequence(existing)) => {
            for (new_value, old_value) in replacement.iter_mut().zip(existing) {
                merge_yaml(new_value, old_value);
            }
        }
        _ => {}
    }
}

pub(super) fn map(entries: impl IntoIterator<Item = (&'static str, Value)>) -> Value {
    Value::Mapping(
        entries
            .into_iter()
            .map(|(key, value)| (string_key(key), value))
            .collect(),
    )
}

pub(super) fn merge_sequence_preserving(
    parent: &mut serde_yaml_ng::Mapping,
    name: &str,
    replacements: Vec<Value>,
    preserved_keys: &[&str],
) {
    let key = string_key(name);
    let existing = parent
        .get(&key)
        .and_then(Value::as_sequence)
        .cloned()
        .unwrap_or_default();
    let merged = replacements
        .into_iter()
        .enumerate()
        .map(|(index, replacement)| {
            merge_sequence_item(replacement, existing.get(index), preserved_keys)
        })
        .collect();
    parent.insert(key, Value::Sequence(merged));
}

fn merge_sequence_item(
    replacement: Value,
    existing: Option<&Value>,
    preserved_keys: &[&str],
) -> Value {
    let Some(Value::Mapping(mut old)) = existing.cloned() else {
        return replacement;
    };
    let Value::Mapping(new) = replacement else {
        return replacement;
    };
    for (key, value) in new {
        let preserved = preserved_keys
            .iter()
            .any(|preserved| key == string_key(preserved))
            && old.contains_key(&key);
        if !preserved {
            old.insert(key, value);
        }
    }
    Value::Mapping(old)
}

pub(super) fn header_value(header: &Header) -> Value {
    map([
        ("name", Value::String(header.name.clone())),
        ("value", Value::String(header.value.clone())),
        ("disabled", Value::Bool(header.disabled)),
    ])
}

pub(super) fn query_parameter_value(parameter: &QueryParameter) -> Value {
    parameter_value(parameter, "query")
}

pub(super) fn path_parameter_value(parameter: &QueryParameter) -> Value {
    parameter_value(parameter, "path")
}

pub(super) fn parameter_value(parameter: &QueryParameter, parameter_type: &str) -> Value {
    map([
        ("name", Value::String(parameter.name.clone())),
        ("value", Value::String(parameter.value.clone())),
        ("type", Value::String(parameter_type.to_owned())),
        ("disabled", Value::Bool(parameter.disabled)),
    ])
}

pub(super) fn merge_parameters(
    parent: &mut serde_yaml_ng::Mapping,
    query: Option<&[QueryParameter]>,
    path: Option<&[QueryParameter]>,
) {
    let key = string_key("params");
    let existing = parent
        .get(&key)
        .and_then(Value::as_sequence)
        .cloned()
        .unwrap_or_default();
    let mut query = query.map(|values| values.iter().map(query_parameter_value));
    let mut path = path.map(|values| values.iter().map(path_parameter_value));
    let mut merged = Vec::new();

    for old in existing {
        merge_existing_parameter(old, &mut query, &mut path, &mut merged);
    }
    if let Some(values) = query {
        merged.extend(values);
    }
    if let Some(values) = path {
        merged.extend(values);
    }
    parent.insert(key, Value::Sequence(merged));
}

fn merge_existing_parameter<Q, P>(
    old: Value,
    query: &mut Option<Q>,
    path: &mut Option<P>,
    merged: &mut Vec<Value>,
) where
    Q: Iterator<Item = Value>,
    P: Iterator<Item = Value>,
{
    let parameter_type = old
        .as_mapping()
        .and_then(|mapping| mapping.get(string_key("type")))
        .and_then(Value::as_str);
    match parameter_type {
        Some("query") => merge_parameter_replacement(query, old, merged),
        Some("path") => merge_parameter_replacement(path, old, merged),
        _ => merged.push(old),
    }
}

fn merge_parameter_replacement<I>(source: &mut Option<I>, old: Value, merged: &mut Vec<Value>)
where
    I: Iterator<Item = Value>,
{
    let Some(iterator) = source else {
        merged.push(old);
        return;
    };
    let Some(mut replacement) = iterator.next() else {
        return;
    };
    merge_yaml(&mut replacement, old);
    merged.push(replacement);
}

pub(super) fn request_body_value(body: &RequestBody) -> Value {
    match body {
        RequestBody::Single(body) => body_value(body),
        RequestBody::Variants(variants) => Value::Sequence(
            variants
                .iter()
                .map(|variant| {
                    map([
                        ("title", Value::String(variant.title.clone())),
                        ("selected", Value::Bool(variant.selected)),
                        ("body", body_value(&variant.body)),
                    ])
                })
                .collect(),
        ),
        _ => Value::Null,
    }
}

pub(super) fn body_value(body: &Body) -> Value {
    match body {
        Body::Raw(body) => raw_body_value(body),
        Body::FormUrlEncoded(fields) => sequence_body_value(
            "form-urlencoded",
            fields.iter().map(form_field_value).collect(),
        ),
        Body::Multipart(parts) => sequence_body_value(
            "multipart-form",
            parts.iter().map(multipart_part_value).collect(),
        ),
        Body::File(files) => {
            sequence_body_value("file", files.iter().map(file_reference_value).collect())
        }
        _ => Value::Null,
    }
}

fn raw_body_value(body: &RawBody) -> Value {
    map([
        (
            "type",
            Value::String(raw_body_kind_str(&body.kind).to_owned()),
        ),
        ("data", Value::String(body.data.clone())),
    ])
}

const fn raw_body_kind_str(kind: &RawBodyKind) -> &'static str {
    match kind {
        RawBodyKind::Json => "json",
        RawBodyKind::Xml => "xml",
        RawBodyKind::Sparql => "sparql",
        _ => "text",
    }
}

fn sequence_body_value(kind: &str, values: Vec<Value>) -> Value {
    map([
        ("type", Value::String(kind.to_owned())),
        ("data", Value::Sequence(values)),
    ])
}

pub(super) fn form_field_value(field: &FormField) -> Value {
    map([
        ("name", Value::String(field.name.clone())),
        ("value", Value::String(field.value.clone())),
        ("disabled", Value::Bool(field.disabled)),
    ])
}

const fn multipart_part_kind(kind: &MultipartPartKind) -> &'static str {
    match kind {
        MultipartPartKind::File => "file",
        _ => "text",
    }
}

fn multipart_value_yaml(value: &MultipartValue) -> Value {
    match value {
        MultipartValue::Single(value) => Value::String(value.clone()),
        MultipartValue::Multiple(values) => {
            Value::Sequence(values.iter().cloned().map(Value::String).collect())
        }
        _ => Value::Null,
    }
}

pub(super) fn multipart_part_value(part: &MultipartPart) -> Value {
    let mut value = serde_yaml_ng::Mapping::new();
    value.insert(string_key("name"), Value::String(part.name.clone()));
    value.insert(
        string_key("type"),
        Value::String(multipart_part_kind(&part.kind).to_owned()),
    );
    value.insert(string_key("value"), multipart_value_yaml(&part.value));
    value.insert(string_key("disabled"), Value::Bool(part.disabled));
    value.insert(
        string_key("contentType"),
        part.content_type
            .clone()
            .map(Value::String)
            .unwrap_or(Value::Null),
    );
    Value::Mapping(value)
}

pub(super) fn file_reference_value(file: &FileReference) -> Value {
    map([
        ("filePath", Value::String(file.file_path.clone())),
        ("contentType", Value::String(file.content_type.clone())),
        ("selected", Value::Bool(file.selected)),
    ])
}

pub(super) fn authentication_value(authentication: &Authentication) -> Value {
    if authentication.kind == AuthenticationKind::Inherit {
        return Value::String("inherit".to_owned());
    }
    let mut value = serde_yaml_ng::Mapping::new();
    value.insert(
        string_key("type"),
        Value::String(authentication.kind.as_str().to_owned()),
    );
    value.extend(
        authentication
            .properties
            .iter()
            .map(|(name, value)| (Value::String(name.clone()), auth_property_value(value))),
    );
    Value::Mapping(value)
}

pub(super) fn auth_property_value(value: &AuthenticationValue) -> Value {
    match value {
        AuthenticationValue::Sequence(values) => {
            Value::Sequence(values.iter().map(auth_property_value).collect())
        }
        AuthenticationValue::Object(values) => Value::Mapping(
            values
                .iter()
                .map(|(name, value)| (Value::String(name.clone()), auth_property_value(value)))
                .collect(),
        ),
        other => auth_scalar_value(other),
    }
}

fn auth_scalar_value(value: &AuthenticationValue) -> Value {
    match value {
        AuthenticationValue::String(value) => Value::String(value.clone()),
        AuthenticationValue::Number(value) => {
            serde_yaml_ng::from_str(value).unwrap_or_else(|_| Value::String(value.clone()))
        }
        AuthenticationValue::Boolean(value) => Value::Bool(*value),
        AuthenticationValue::Null => Value::Null,
        _ => Value::String(String::new()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use probe_core::{BodyVariant, Header};
    use std::collections::BTreeMap;

    fn mapping(entries: &[(&str, Value)]) -> serde_yaml_ng::Mapping {
        entries
            .iter()
            .map(|(key, value)| (string_key(key), value.clone()))
            .collect()
    }

    #[test]
    fn yaml_body_helpers_cover_known_variants() {
        let raw = |kind| {
            body_value(&Body::Raw(RawBody {
                kind,
                data: "x".to_owned(),
            }))
        };
        for (kind, expected) in [
            (RawBodyKind::Json, "json"),
            (RawBodyKind::Text, "text"),
            (RawBodyKind::Xml, "xml"),
            (RawBodyKind::Sparql, "sparql"),
        ] {
            assert_eq!(
                raw(kind).get("type").and_then(Value::as_str),
                Some(expected)
            );
        }
        assert!(
            request_body_value(&RequestBody::Variants(vec![BodyVariant {
                title: "v".to_owned(),
                selected: true,
                body: Body::FormUrlEncoded(Vec::new()),
            }]))
            .is_sequence()
        );
        assert!(body_value(&Body::FormUrlEncoded(Vec::new())).is_mapping());
        assert!(body_value(&Body::Multipart(Vec::new())).is_mapping());
        assert!(body_value(&Body::File(Vec::new())).is_mapping());
    }

    #[test]
    fn yaml_multipart_helpers_cover_known_variants() {
        let part = multipart_part_value(&MultipartPart {
            name: "upload".to_owned(),
            kind: MultipartPartKind::File,
            value: MultipartValue::Multiple(vec!["a".to_owned()]),
            content_type: Some("text/plain".to_owned()),
            disabled: false,
        });
        assert_eq!(part.get("type").and_then(Value::as_str), Some("file"));
        assert_eq!(
            part.get("contentType").and_then(Value::as_str),
            Some("text/plain")
        );
        let text_part = multipart_part_value(&MultipartPart {
            name: "note".to_owned(),
            kind: MultipartPartKind::Text,
            value: MultipartValue::Single("hi".to_owned()),
            content_type: None,
            disabled: true,
        });
        assert_eq!(text_part.get("type").and_then(Value::as_str), Some("text"));
        assert_eq!(text_part.get("value").and_then(Value::as_str), Some("hi"));
        assert_eq!(text_part.get("contentType"), Some(&Value::Null));
    }

    #[test]
    fn yaml_auth_property_helpers_cover_known_variants() {
        let mut obj = BTreeMap::new();
        obj.insert("n".to_owned(), AuthenticationValue::Number("3".to_owned()));
        obj.insert(
            "bad".to_owned(),
            AuthenticationValue::Number("[".to_owned()),
        );
        obj.insert("b".to_owned(), AuthenticationValue::Boolean(true));
        obj.insert("u".to_owned(), AuthenticationValue::Null);
        obj.insert("s".to_owned(), AuthenticationValue::String("x".to_owned()));
        obj.insert(
            "seq".to_owned(),
            AuthenticationValue::Sequence(vec![AuthenticationValue::String("x".to_owned())]),
        );
        let rendered = auth_property_value(&AuthenticationValue::Object(obj));
        assert_eq!(rendered.get("b").and_then(Value::as_bool), Some(true));
        assert_eq!(rendered.get("u"), Some(&Value::Null));
        assert_eq!(rendered.get("s").and_then(Value::as_str), Some("x"));
        assert_eq!(rendered.get("n").and_then(Value::as_i64), Some(3));
        assert_eq!(rendered.get("bad").and_then(Value::as_str), Some("["));
        assert!(rendered.get("seq").is_some_and(Value::is_sequence));
    }

    #[test]
    fn yaml_merge_helpers_preserve_existing_fields() {
        let mut replacement = Value::Mapping(mapping(&[
            ("keep", Value::String("new".to_owned())),
            ("added", Value::Bool(true)),
        ]));
        let existing = Value::Mapping(mapping(&[
            ("keep", Value::Number(1.into())),
            ("extra", Value::String("old".to_owned())),
        ]));
        merge_yaml(&mut replacement, existing);
        let map_value = replacement.as_mapping().unwrap();
        assert_eq!(map_value.get("keep").and_then(Value::as_str), Some("new"));
        assert_eq!(map_value.get("extra").and_then(Value::as_str), Some("old"));
        let mut seq = Value::Sequence(vec![Value::Mapping(mapping(&[("a", Value::Bool(true))]))]);
        let old_seq = Value::Sequence(vec![Value::Mapping(mapping(&[(
            "a",
            Value::Number(2.into()),
        )]))]);
        merge_yaml(&mut seq, old_seq);
        assert!(seq.is_sequence());
        let mut scalar = Value::String("x".to_owned());
        merge_yaml(&mut scalar, Value::Number(1.into()));
        assert_eq!(scalar.as_str(), Some("x"));
    }

    #[test]
    fn yaml_optional_merge_helpers_preserve_existing_fields() {
        let mut parent = mapping(&[(
            "body",
            Value::Mapping(mapping(&[("old", Value::Bool(true))])),
        )]);
        let new_body = Value::Mapping(mapping(&[("new", Value::Bool(true))]));
        set_optional_merged(&mut parent, "body", Some(new_body));
        let body = parent.get("body").and_then(Value::as_mapping).unwrap();
        assert!(body.get("old").is_some());
        assert!(body.get("new").is_some());
        set_optional_merged(&mut parent, "body", None);
        assert!(parent.get("body").is_none());
        set_optional(&mut parent, "x", Some(Value::Bool(true)));
        assert!(parent.get("x").is_some());
        set_optional(&mut parent, "x", None);
        assert!(parent.get("x").is_none());
    }

    #[test]
    fn yaml_sequence_preserving_keeps_preserved_keys_and_handles_non_mappings() {
        let mut parent = mapping(&[(
            "headers",
            Value::Sequence(vec![
                Value::Mapping(mapping(&[
                    ("name", Value::String("Old header".to_owned())),
                    ("x", Value::Bool(true)),
                ])),
                Value::String("scalar".to_owned()),
            ]),
        )]);
        merge_sequence_preserving(
            &mut parent,
            "headers",
            vec![
                header_value(&Header {
                    name: "New".to_owned(),
                    value: "v".to_owned(),
                    disabled: true,
                }),
                Value::Mapping(mapping(&[("k", Value::Bool(true))])),
                Value::String("extra".to_owned()),
            ],
            &["name"],
        );
        let headers = parent.get("headers").and_then(Value::as_sequence).unwrap();
        let first = headers.first().and_then(Value::as_mapping).unwrap();
        assert_eq!(
            first.get("name").and_then(Value::as_str),
            Some("Old header")
        );
        assert_eq!(first.get("x").and_then(Value::as_bool), Some(true));
        assert_eq!(first.get("value").and_then(Value::as_str), Some("v"));
        assert_eq!(headers.get(2).and_then(Value::as_str), Some("extra"));
    }

    fn merge_parameter_parent() -> serde_yaml_ng::Mapping {
        mapping(&[(
            "params",
            Value::Sequence(vec![
                Value::Mapping(mapping(&[
                    ("type", Value::String("query".to_owned())),
                    ("note", Value::String("keep".to_owned())),
                ])),
                Value::Mapping(mapping(&[("type", Value::String("path".to_owned()))])),
                Value::Mapping(mapping(&[("type", Value::String("header".to_owned()))])),
                Value::String("non-mapping".to_owned()),
            ]),
        )])
    }

    fn sample_query() -> QueryParameter {
        QueryParameter {
            name: "q".to_owned(),
            value: "1".to_owned(),
            disabled: false,
        }
    }

    #[test]
    fn yaml_merge_parameters_handles_query_path_and_unknown_types() {
        let mut parent = merge_parameter_parent();
        merge_parameters(&mut parent, Some(&[sample_query()]), None);
        let params = parent.get("params").and_then(Value::as_sequence).unwrap();
        assert_eq!(params.len(), 4);
        let query = params.first().and_then(Value::as_mapping).unwrap();
        assert_eq!(query.get("note").and_then(Value::as_str), Some("keep"));
        assert_eq!(query.get("name").and_then(Value::as_str), Some("q"));
        assert_eq!(
            params
                .get(1)
                .and_then(Value::as_mapping)
                .and_then(|mapping| mapping.get("type"))
                .and_then(Value::as_str),
            Some("path")
        );
        assert_eq!(params.get(3).and_then(Value::as_str), Some("non-mapping"));
    }

    #[test]
    fn yaml_merge_parameters_appends_query_and_path() {
        let mut empty_parent = mapping(&[]);
        merge_parameters(
            &mut empty_parent,
            Some(&[sample_query()]),
            Some(&[QueryParameter {
                name: "p".to_owned(),
                value: "2".to_owned(),
                disabled: true,
            }]),
        );
        let appended = empty_parent
            .get("params")
            .and_then(Value::as_sequence)
            .unwrap();
        assert_eq!(appended.len(), 2);
        assert_eq!(
            appended
                .first()
                .and_then(Value::as_mapping)
                .and_then(|mapping| mapping.get("type"))
                .and_then(Value::as_str),
            Some("query")
        );
        assert_eq!(
            appended
                .get(1)
                .and_then(Value::as_mapping)
                .and_then(|mapping| mapping.get("type"))
                .and_then(Value::as_str),
            Some("path")
        );
    }

    #[test]
    fn yaml_merge_parameters_replaces_existing_query_and_path_entries() {
        let mut parent = mapping(&[(
            "params",
            Value::Sequence(vec![
                Value::Mapping(mapping(&[
                    ("type", Value::String("query".to_owned())),
                    ("note", Value::String("qkeep".to_owned())),
                ])),
                Value::Mapping(mapping(&[
                    ("type", Value::String("path".to_owned())),
                    ("note", Value::String("pkeep".to_owned())),
                ])),
            ]),
        )]);
        let path_param = QueryParameter {
            name: "p".to_owned(),
            value: "2".to_owned(),
            disabled: true,
        };
        merge_parameters(&mut parent, Some(&[sample_query()]), Some(&[path_param]));
        let params = parent.get("params").and_then(Value::as_sequence).unwrap();
        assert_eq!(params.len(), 2);
        let query = params.first().and_then(Value::as_mapping).unwrap();
        assert_eq!(query.get("name").and_then(Value::as_str), Some("q"));
        assert_eq!(query.get("note").and_then(Value::as_str), Some("qkeep"));
        let path = params.get(1).and_then(Value::as_mapping).unwrap();
        assert_eq!(path.get("name").and_then(Value::as_str), Some("p"));
        assert_eq!(path.get("note").and_then(Value::as_str), Some("pkeep"));
    }

    #[test]
    fn yaml_scalar_and_reference_values_cover_all_shapes() {
        let reference = FileReference {
            file_path: "a".to_owned(),
            content_type: "text/plain".to_owned(),
            selected: true,
        };
        assert_eq!(
            file_reference_value(&reference)
                .get("filePath")
                .and_then(Value::as_str),
            Some("a")
        );
        let field = FormField {
            name: "f".to_owned(),
            value: "v".to_owned(),
            disabled: false,
        };
        assert_eq!(
            form_field_value(&field).get("name").and_then(Value::as_str),
            Some("f")
        );
        assert_eq!(
            query_parameter_value(&sample_query())
                .get("type")
                .and_then(Value::as_str),
            Some("query")
        );
        let path_parameter = QueryParameter {
            name: "p".to_owned(),
            value: "1".to_owned(),
            disabled: false,
        };
        assert_eq!(
            path_parameter_value(&path_parameter)
                .get("type")
                .and_then(Value::as_str),
            Some("path")
        );
    }

    #[test]
    fn yaml_raw_body_value_preserves_data() {
        let body = Body::Raw(RawBody {
            kind: RawBodyKind::Json,
            data: "{\"a\":1}".to_owned(),
        });
        assert_eq!(
            body_value(&body).get("data").and_then(Value::as_str),
            Some("{\"a\":1}")
        );
    }

    #[test]
    fn yaml_authentication_values_cover_inherit_and_scheme() {
        let auth = authentication_value(&Authentication {
            kind: AuthenticationKind::Inherit,
            properties: BTreeMap::new(),
        });
        assert_eq!(auth.as_str(), Some("inherit"));
        let mut properties = BTreeMap::new();
        properties.insert("a".to_owned(), AuthenticationValue::String("v".to_owned()));
        let auth = authentication_value(&Authentication {
            kind: AuthenticationKind::Basic,
            properties,
        });
        assert_eq!(auth.get("type").and_then(Value::as_str), Some("basic"));
    }
}
