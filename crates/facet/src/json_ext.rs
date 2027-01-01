//! Safe JSON field helpers shared by the Facet command modules.

use serde_json::Value;

static NULL: Value = Value::Null;

/// A field of `value` by key, or `null` when absent or not an object.
pub(crate) fn field<'a>(value: &'a Value, key: &str) -> &'a Value {
    value.get(key).unwrap_or(&NULL)
}

/// A string field, or the empty string when absent or not a string.
pub(crate) fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    field(value, key).as_str().unwrap_or("")
}

/// A string field, or `None` when absent or not a string.
pub(crate) fn opt_text<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    field(value, key).as_str()
}

/// A boolean field, or `false` when absent or not a boolean.
pub(crate) fn flag(value: &Value, key: &str) -> bool {
    field(value, key).as_bool().unwrap_or(false)
}

/// An integer field, or `None` when absent or not an integer.
pub(crate) fn int(value: &Value, key: &str) -> Option<i64> {
    field(value, key).as_i64()
}

/// Sets `key` on `value` when it is an object.
pub(crate) fn set(value: &mut Value, key: &str, item: Value) {
    if let Some(object) = value.as_object_mut() {
        object.insert(key.to_owned(), item);
    }
}

/// Removes `key` from `value` when it is an object.
pub(crate) fn remove(value: &mut Value, key: &str) {
    if let Some(object) = value.as_object_mut() {
        object.remove(key);
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::{field, flag, int, opt_text, remove, set, text};

    #[test]
    fn field_helpers_read_missing_and_wrong_types_safely() {
        let value = json!({
            "name": "facet",
            "count": 7,
            "enabled": true,
            "null": null,
        });
        assert_eq!(text(&value, "name"), "facet");
        assert_eq!(opt_text(&value, "name"), Some("facet"));
        assert_eq!(opt_text(&value, "missing"), None);
        assert_eq!(text(&value, "missing"), "");
        assert_eq!(text(&value, "count"), "");
        assert!(flag(&value, "enabled"));
        assert!(!flag(&value, "name"));
        assert_eq!(int(&value, "count"), Some(7));
        assert_eq!(int(&value, "missing"), None);
        assert_eq!(field(&value, "missing"), &Value::Null);
        assert_eq!(field(&json!([]), "name"), &Value::Null);
    }

    #[test]
    fn set_and_remove_touch_only_objects() {
        let mut value = json!({ "a": 1 });
        set(&mut value, "b", json!(2));
        assert_eq!(field(&value, "b"), 2);
        remove(&mut value, "a");
        assert_eq!(field(&value, "a"), &Value::Null);
        let mut scalar = json!(5);
        set(&mut scalar, "b", json!(2));
        remove(&mut scalar, "b");
        assert_eq!(scalar, json!(5));
    }
}
