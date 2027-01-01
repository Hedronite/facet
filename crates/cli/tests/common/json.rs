//! Safe JSON lookup helpers for Probe CLI integration tests.

use serde_json::Value;

const NULL: Value = Value::Null;

pub(crate) fn at(value: &Value, path: &[&str]) -> Value {
    let mut current = value;
    for key in path {
        let next = match key.parse::<usize>() {
            Ok(index) => current.get(index),
            Err(_) => current.get(*key),
        };
        let Some(next) = next else {
            return NULL;
        };
        current = next;
    }
    current.clone()
}
