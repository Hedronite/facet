//! Golden-file comparison helper.

use std::{fs, path::PathBuf};

use serde_json::Value;

/// Pretty JSON with sorted keys regardless of serde_json's map feature.
pub(crate) fn canonical(value: &Value) -> Result<String, serde_json::Error> {
    fn sorted(value: &Value) -> Value {
        match value {
            Value::Object(map) => {
                let mut entries: Vec<(&String, &Value)> = map.iter().collect();
                entries.sort_by_key(|(key, _)| (*key).clone());
                let mut out = serde_json::Map::new();
                for (key, value) in entries {
                    out.insert(key.clone(), sorted(value));
                }
                Value::Object(out)
            }
            Value::Array(items) => Value::Array(items.iter().map(sorted).collect()),
            other => other.clone(),
        }
    }
    serde_json::to_string_pretty(&sorted(value))
}

/// Compares against `tests/golden/<name>`; set `UPDATE_GOLDEN=1` to rewrite.
pub(crate) fn assert_golden(name: &str, value: &Value) -> Result<(), Box<dyn std::error::Error>> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/golden")
        .join(name);
    let actual = canonical(value)?;
    if std::env::var_os("UPDATE_GOLDEN").is_some() {
        fs::write(&path, format!("{actual}\n"))?;
        return Ok(());
    }
    let expected = fs::read_to_string(&path)
        .map_err(|error| format!("missing golden {}: {error}", path.display()))?;
    if actual.trim_end() != expected.trim_end() {
        return Err(
            format!("golden mismatch for {name}; run with UPDATE_GOLDEN=1 to accept").into(),
        );
    }
    Ok(())
}
