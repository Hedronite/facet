//! JSON object-key lookup that yields null instead of panicking on a miss.

use serde_json::Value;

/// Reads a JSON object member by name, yielding null when absent.
pub(crate) trait JsonKey {
    fn key(&self, name: &str) -> &Value;
}

impl JsonKey for Value {
    fn key(&self, name: &str) -> &Value {
        self.get(name).unwrap_or(&Value::Null)
    }
}
