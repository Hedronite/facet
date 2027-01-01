//! JSON array-index lookup that yields null instead of panicking on a miss.

use serde_json::Value;

/// Reads a JSON array element by index, yielding null when absent.
pub(crate) trait JsonIdx {
    fn idx(&self, index: usize) -> &Value;
}

impl JsonIdx for Value {
    fn idx(&self, index: usize) -> &Value {
        self.get(index).unwrap_or(&Value::Null)
    }
}

impl JsonIdx for [Value] {
    fn idx(&self, index: usize) -> &Value {
        self.get(index).unwrap_or(&Value::Null)
    }
}

impl JsonIdx for Vec<Value> {
    fn idx(&self, index: usize) -> &Value {
        self.as_slice().idx(index)
    }
}

impl JsonIdx for [&Value] {
    fn idx(&self, index: usize) -> &Value {
        self.get(index).copied().unwrap_or(&Value::Null)
    }
}

impl JsonIdx for Vec<&Value> {
    fn idx(&self, index: usize) -> &Value {
        self.as_slice().idx(index)
    }
}
