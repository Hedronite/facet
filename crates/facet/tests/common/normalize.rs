//! Volatile-field normalization for golden JSON documents.

use serde_json::{Value, json};

/// Error envelopes carry volatile `message` text; category and exitCode are the contract.
pub(crate) fn normalize_error(value: Value) -> Value {
    let mut normalized = normalize(value);
    if let Value::Object(root) = &mut normalized
        && let Some(Value::Object(error)) = root.get_mut("error")
    {
        error.insert("message".to_owned(), json!("<message>"));
    }
    normalized
}

/// Replaces values that legitimately differ between runs (ids, times,
/// hashes, paths, ports) so JSON can be compared against a golden file.
pub(crate) fn normalize(value: Value) -> Value {
    match value {
        Value::Object(map) => Value::Object(
            map.into_iter()
                .map(|(key, value)| {
                    let replaced = match key.as_str() {
                        "version" | "probeVersion" => json!("<version>"),
                        "id" | "runId" | "workspaceId" => json!("<ulid>"),
                        "sessionId" | "replayedFrom" if value.is_string() => json!("<ulid>"),
                        "startedAt" | "durationMs" | "updatedAt" | "pinnedAt" => json!("<int>"),
                        "endedAt" if value.is_number() => json!("<int>"),
                        "requestHash" | "recordedHash" | "currentHash" => json!("<sha256>"),
                        "hash" if value.is_string() => json!("<sha256>"),
                        "path" | "outputPath" | "cwd" | "workspacePath" | "dataDir"
                        | "configDir" | "dbPath"
                            if value.is_string() =>
                        {
                            json!("<path>")
                        }
                        "url" if value.is_string() => json!("<url>"),
                        // `diff` change rows and hash pairs: `{ "a": …, "b": … }`.
                        "a" | "b" if is_sha256(&value) => json!("<sha256>"),
                        "a" | "b"
                            if value
                                .as_str()
                                .is_some_and(|text| text.starts_with("http://")) =>
                        {
                            json!("<url>")
                        }
                        _ => normalize(value),
                    };
                    (key, replaced)
                })
                .collect(),
        ),
        Value::Array(items) => Value::Array(items.into_iter().map(normalize).collect()),
        other => other,
    }
}

fn is_sha256(value: &Value) -> bool {
    value
        .as_str()
        .is_some_and(|text| text.len() == 64 && text.bytes().all(|byte| byte.is_ascii_hexdigit()))
}
