//! The Facet-owned `facet:` key: recording policy read back from the
//! OpenCollection source, before anything is sent.
//!
//! Layouts the loader accepts, all covered here. A bundled collection is
//! one YAML file whose requests sit in a root `items` sequence, with
//! structural selectors like `items/0` or `items/0/items/1`. An unbundled
//! collection is a directory whose `opencollection.y*ml` collection file is
//! either a whole bundled collection (the loader then treats it as bundled)
//! or collection-level YAML above per-request and per-folder files, where
//! the selector is the workspace-relative path of the request file.
//!
//! The key is a mapping. At collection level `facet: { record: never }`
//! forbids recording for every request; at item level
//! `facet: { record: false }` forbids it for that request. Inside `facet:`
//! everything is strict: an unknown key, a wrong type or an unknown value
//! is a [`PolicyError`] that names the key path and never echoes a value.
//! Outside `facet:` nothing is inspected: unknown YAML stays accepted and
//! preserved by the loader, exactly as before.
//!
//! Whatever failed for a source that was given — unreadable, unparseable,
//! oversized, no collection file, a vanished request file — is drift that
//! fails closed: [`RecordPolicy::Forbidden`], so the send still happens but
//! nothing is recorded. Only `None` (an in-memory or stdin workspace)
//! has nothing to re-read and stays allowed.

use std::{fmt, fs, io::Read, path::Path};

use serde_yaml_ng::{Mapping, Value};

const MAX_POLICY_BYTES: u64 = 4 * 1024 * 1024;

/// Errors from reading the `facet:` key. Every message names the key path
/// and never echoes a value.
#[derive(Clone, Debug)]
pub struct PolicyError {
    path: String,
    reason: &'static str,
}

impl PolicyError {
    fn new(path: impl Into<String>, reason: &'static str) -> Self {
        Self {
            path: path.into(),
            reason,
        }
    }

    /// The key path, e.g. `facet`, `facet.<name>` or `facet.record`.
    #[must_use]
    pub fn path(&self) -> &str {
        &self.path
    }

    /// The error category the CLI reports this under: `facet_key_invalid`.
    #[must_use]
    pub const fn category(&self) -> &'static str {
        "facet_key_invalid"
    }
}

impl fmt::Display for PolicyError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "invalid facet key `{}`: {}",
            self.path, self.reason
        )
    }
}

impl std::error::Error for PolicyError {}

/// Whether recording is allowed for one request.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[non_exhaustive]
pub enum RecordPolicy {
    /// No `facet:` rule applies; flags, env and MCP `noRecord` may still
    /// turn recording off.
    #[default]
    Allowed,
    /// `facet: { record: never }` or `{ record: false }` forbade it. No run
    /// row and no blob, whatever the flags, `FACET_NO_RECORD` or MCP
    /// `noRecord` say.
    Forbidden,
}

impl RecordPolicy {
    /// False only for an explicit `facet` forbid: flags can turn recording
    /// off, never on.
    #[must_use]
    pub const fn allows_record(self) -> bool {
        matches!(self, Self::Allowed)
    }
}

/// Reads the recording policy for `selector` from the collection source.
///
/// `source` is the source path of the workspace: the bundled YAML file, or
/// the unbundled collection directory. `None` (an in-memory or stdin
/// workspace) has nothing to re-read, so the policy is
/// [`RecordPolicy::Allowed`].
///
/// # Errors
///
/// Returns [`PolicyError`] when a `facet:` mapping contains an unknown key,
/// wrong type, or unsupported value. Unreadable, oversized, or missing
/// on-disk sources fail closed as [`RecordPolicy::Forbidden`].
pub fn record_policy(source: Option<&Path>, selector: &str) -> Result<RecordPolicy, PolicyError> {
    let Some(source) = source else {
        return Ok(RecordPolicy::Allowed);
    };
    if source.is_file() {
        let Some(document) = document_at(source) else {
            return Ok(RecordPolicy::Forbidden);
        };
        return request_policy(&document, selector);
    }
    if source.is_dir() {
        return directory_policy(source, selector);
    }
    Ok(RecordPolicy::Forbidden)
}

fn directory_policy(source: &Path, selector: &str) -> Result<RecordPolicy, PolicyError> {
    let Some(config) = collection_file(source) else {
        return Ok(RecordPolicy::Forbidden);
    };
    let Some(document) = document_at(&config) else {
        return Ok(RecordPolicy::Forbidden);
    };
    if is_bundled(&document) {
        return request_policy(&document, selector);
    }
    if !selector_stays_in_source(source, selector) {
        return Ok(RecordPolicy::Forbidden);
    }
    let Some(item) = document_at(&source.join(selector)) else {
        return Ok(RecordPolicy::Forbidden);
    };
    let collection_rule = rule_of(&document)?;
    let item_rule = rule_of(&item)?;
    combine(collection_rule, item_rule)
}

fn request_policy(document: &Value, selector: &str) -> Result<RecordPolicy, PolicyError> {
    let collection_rule = rule_of(document)?;
    let Some(item) = walk_selector(document, selector) else {
        return Ok(RecordPolicy::Forbidden);
    };
    if !item.is_mapping() {
        return Ok(RecordPolicy::Forbidden);
    }
    let item_rule = rule_of(item)?;
    combine(collection_rule, item_rule)
}

fn walk_selector<'a>(document: &'a Value, selector: &str) -> Option<&'a Value> {
    let tokens = selector.split('/').collect::<Vec<_>>();
    let (pairs, remainder) = tokens.as_chunks::<2>();
    if !remainder.is_empty() {
        return None;
    }
    let mut node = document;
    for [key, index] in pairs {
        let sequence = node.get(key)?.as_sequence()?;
        node = sequence.get(index.parse::<usize>().ok()?)?;
    }
    Some(node)
}

fn combine(collection: Option<bool>, item: Option<bool>) -> Result<RecordPolicy, PolicyError> {
    if collection.unwrap_or(true) && item.unwrap_or(true) {
        Ok(RecordPolicy::Allowed)
    } else {
        Ok(RecordPolicy::Forbidden)
    }
}

fn rule_of(document: &Value) -> Result<Option<bool>, PolicyError> {
    let Some(facet) = facet_mapping(document)? else {
        return Ok(None);
    };
    validate_keys(facet)?;
    let Some(value) = facet.get("record") else {
        return Ok(None);
    };
    if let Some(forbids) = known_value(value) {
        Ok(Some(forbids))
    } else {
        Err(PolicyError::new(
            "facet.record",
            "must be `never` or `false`",
        ))
    }
}

fn known_value(value: &Value) -> Option<bool> {
    match value {
        Value::String(text) if text == "never" => Some(false),
        Value::Bool(false) => Some(false),
        _ => None,
    }
}

fn facet_mapping(document: &Value) -> Result<Option<&Mapping>, PolicyError> {
    match document.get("facet") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Mapping(mapping)) => Ok(Some(mapping)),
        Some(_) => Err(PolicyError::new("facet", "must be a mapping")),
    }
}

fn validate_keys(facet: &Mapping) -> Result<(), PolicyError> {
    for name in facet.keys() {
        let Some(name) = name.as_str() else {
            return Err(PolicyError::new("facet", "keys must be strings"));
        };
        if name != "record" {
            return Err(PolicyError::new(
                format!("facet.{name}"),
                "unknown facet key",
            ));
        }
    }
    Ok(())
}

fn is_bundled(document: &Value) -> bool {
    document.get("bundled").and_then(Value::as_bool) == Some(true)
}

fn collection_file(root: &Path) -> Option<std::path::PathBuf> {
    ["yml", "yaml"]
        .into_iter()
        .map(|extension| root.join(format!("opencollection.{extension}")))
        .find(|path| fs::metadata(path).is_ok_and(|meta| meta.is_file()))
}

fn selector_stays_in_source(source: &Path, selector: &str) -> bool {
    if selector.is_empty()
        || !Path::new(selector)
            .components()
            .all(|component| matches!(component, std::path::Component::Normal(_)))
    {
        return false;
    }
    let target = source.join(selector).canonicalize().ok();
    let root = source.canonicalize().ok();
    match (target, root) {
        (Some(target), Some(root)) => target.starts_with(root),
        _ => false,
    }
}

/// Parses a bounded YAML source file (`MAX_POLICY_BYTES`); `None` fails closed.
fn document_at(path: &Path) -> Option<Value> {
    let file = fs::File::open(path).ok()?;
    let mut bytes = Vec::new();
    file.take(MAX_POLICY_BYTES + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() as u64 > MAX_POLICY_BYTES {
        return None;
    }
    serde_yaml_ng::from_slice(&bytes).ok()
}

#[cfg(test)]
mod tests {
    use super::{PolicyError, RecordPolicy, record_policy};
    use std::{fs, path::Path, path::PathBuf};

    const CANARY: &str = "g3-policy-canary";
    const BUNDLED_HEADER: &str = "opencollection: 1.0.0\nbundled: true\n";
    const BUNDLED_ITEMS: &str = concat!(
        "items:\n",
        "  - info:\n      type: http\n      name: One\n",
        "    facet:\n      record: false\n",
        "  - info:\n      type: http\n      name: Two\n",
    );

    fn policy_of(source: Option<&Path>, selector: &str) -> Option<RecordPolicy> {
        let res = record_policy(source, selector);
        assert!(
            res.is_ok(),
            "unexpected policy error: {:?}",
            res.as_ref().err()
        );
        res.ok()
    }

    fn policy_err(source: &Path, selector: &str) -> Option<PolicyError> {
        record_policy(Some(source), selector).err()
    }

    fn bundled(source: &str) -> Option<(PathBuf, tempfile::TempDir)> {
        let temporary = tempfile::tempdir().ok()?;
        let file = temporary.path().join("workspace.yml");
        fs::write(&file, source).ok()?;
        Some((file, temporary))
    }

    fn unbundled(
        collection: Option<&str>,
        items: &[(&str, &str)],
    ) -> Option<(PathBuf, tempfile::TempDir)> {
        let temporary = tempfile::tempdir().ok()?;
        let dir = temporary.path().join("collection");
        fs::create_dir_all(&dir).ok()?;
        if let Some(collection) = collection {
            fs::write(dir.join("opencollection.yml"), collection).ok()?;
        }
        for (name, source) in items {
            fs::write(dir.join(name), source).ok()?;
        }
        Some((dir, temporary))
    }

    #[test]
    fn nothing_given_means_allowed() {
        assert_eq!(policy_of(None, "items/0"), Some(RecordPolicy::Allowed));
    }

    #[test]
    fn unreadable_unparseable_and_oversized_sources_fail_closed() {
        assert_eq!(
            policy_of(
                Some(Path::new("/g3-never-created/workspace.yml")),
                "items/0"
            ),
            Some(RecordPolicy::Forbidden)
        );
        let Some((broken, _t)) =
            bundled("opencollection: 1.0.0\nbundled: true\nitems: [unclosed\n")
        else {
            return;
        };
        assert_eq!(
            policy_of(Some(&broken), "items/0"),
            Some(RecordPolicy::Forbidden)
        );
        let Some(tmp) = tempfile::tempdir().ok() else {
            return;
        };
        let big = tmp.path().join("huge.yml");
        let write_comment = |len: usize| {
            let mut yaml = format!("{BUNDLED_HEADER}{BUNDLED_ITEMS}# ").into_bytes();
            yaml.resize(len, b'a');
            fs::write(&big, yaml).is_ok()
        };
        assert!(write_comment(4_194_304));
        assert_eq!(
            policy_of(Some(&big), "items/1"),
            Some(RecordPolicy::Allowed)
        );
        assert!(write_comment(4_194_305));
        assert_eq!(
            policy_of(Some(&big), "items/1"),
            Some(RecordPolicy::Forbidden)
        );
        assert!(write_comment(4_194_306));
        assert_eq!(
            policy_of(Some(&big), "items/1"),
            Some(RecordPolicy::Forbidden)
        );
    }

    #[test]
    fn collection_item_and_nested_rules_resolve() {
        let all = format!("{BUNDLED_HEADER}facet:\n  record: never\n{BUNDLED_ITEMS}");
        let Some((file, _t)) = bundled(&all) else {
            return;
        };
        assert_eq!(
            policy_of(Some(&file), "items/0"),
            Some(RecordPolicy::Forbidden)
        );
        assert_eq!(
            policy_of(Some(&file), "items/1"),
            Some(RecordPolicy::Forbidden)
        );
        let Some((file, _t)) = bundled(&format!("{BUNDLED_HEADER}{BUNDLED_ITEMS}")) else {
            return;
        };
        assert_eq!(
            policy_of(Some(&file), "items/0"),
            Some(RecordPolicy::Forbidden)
        );
        assert_eq!(
            policy_of(Some(&file), "items/1"),
            Some(RecordPolicy::Allowed)
        );
        let nested = "opencollection: 1.0.0\nbundled: true\nitems:\n  - info:\n      type: folder\n    items:\n      - info:\n          type: http\n          name: Deep\n        facet:\n          record: false\n      - info:\n          type: http\n          name: Near\n";
        let Some((file, _t)) = bundled(nested) else {
            return;
        };
        assert_eq!(
            policy_of(Some(&file), "items/0/items/0"),
            Some(RecordPolicy::Forbidden)
        );
        assert_eq!(
            policy_of(Some(&file), "items/0/items/1"),
            Some(RecordPolicy::Allowed)
        );
    }

    #[test]
    fn absent_empty_and_external_keys_stay_allowed() {
        let empty = "opencollection: 1.0.0\nbundled: true\nfacet:\nitems:\n  - info:\n      type: http\n      name: One\n    facet: null\n";
        let Some((file, _t)) = bundled(empty) else {
            return;
        };
        assert_eq!(
            policy_of(Some(&file), "items/0"),
            Some(RecordPolicy::Allowed)
        );
        let vendor = format!(
            "opencollection: 1.0.0\nbundled: true\nx-vendor:\n  anything: {CANARY}\nitems:\n  - info:\n      type: http\n      name: One\n    x-note: {CANARY}\n"
        );
        let Some((file, _t)) = bundled(&vendor) else {
            return;
        };
        assert_eq!(
            policy_of(Some(&file), "items/0"),
            Some(RecordPolicy::Allowed)
        );
    }

    #[test]
    fn unknown_keys_and_wrong_shapes_never_echo_values() {
        let bad_key = format!(
            "opencollection: 1.0.0\nbundled: true\nfacet:\n  record: never\n  excluded: {CANARY}\n"
        );
        let Some((file, _t)) = bundled(&bad_key) else {
            return;
        };
        let msg = policy_err(&file, "items/0")
            .map(|e| e.to_string())
            .unwrap_or_default();
        assert!(
            msg.contains("facet.excluded")
                && msg.contains("unknown facet key")
                && !msg.contains(CANARY)
        );
        let cases = [
            format!("opencollection: 1.0.0\nbundled: true\nfacet:\n  record:\n    - {CANARY}\n"),
            "opencollection: 1.0.0\nbundled: true\nfacet:\n  record: hever\n".to_owned(),
            "opencollection: 1.0.0\nbundled: true\nfacet:\n  record: true\n".to_owned(),
            "opencollection: 1.0.0\nbundled: true\nfacet: not-mapping\n".to_owned(),
        ];
        for source in cases {
            let Some((file, _t)) = bundled(&source) else {
                return;
            };
            let err = policy_err(&file, "items/0");
            assert!(err.as_ref().is_some_and(
                |e| e.category() == "facet_key_invalid" && !e.to_string().contains(CANARY)
            ));
        }
    }

    #[test]
    fn unbundled_and_bundled_selectors_fail_closed() {
        let coll = "opencollection: 1.0.0\nbundled: false\nfacet:\n  record: never\n";
        let one = "info:\n  type: http\n  name: One\nfacet:\n  record: false\n";
        let Some((dir, _t)) = unbundled(
            Some(coll),
            &[("one.yml", one), ("two.yml", "info:\n  type: http\n")],
        ) else {
            return;
        };
        assert_eq!(
            policy_of(Some(&dir), "one.yml"),
            Some(RecordPolicy::Forbidden)
        );
        assert_eq!(
            policy_of(Some(&dir), "gone.yml"),
            Some(RecordPolicy::Forbidden)
        );
        let Some((bare, _t)) = unbundled(None, &[("one.yml", one)]) else {
            return;
        };
        assert_eq!(
            policy_of(Some(&bare), "one.yml"),
            Some(RecordPolicy::Forbidden)
        );
        assert_bad_bundled_selectors();
    }

    fn assert_bad_bundled_selectors() {
        let Some((file, _t)) = bundled(&format!("{BUNDLED_HEADER}{BUNDLED_ITEMS}")) else {
            return;
        };
        for selector in ["", "items", "items/0/items", "items/9", "items/x"] {
            assert_eq!(
                policy_of(Some(&file), selector),
                Some(RecordPolicy::Forbidden),
                "{selector:?}"
            );
        }
        let Some((whole, _t)) = unbundled(Some(&format!("{BUNDLED_HEADER}{BUNDLED_ITEMS}")), &[])
        else {
            return;
        };
        assert_eq!(
            policy_of(Some(&whole), "items/0"),
            Some(RecordPolicy::Forbidden)
        );
    }

    #[test]
    fn unbundled_selectors_cannot_escape_via_traversal_or_symlink() {
        let one = "info:\n  type: http\n  name: One\nfacet:\n  record: false\n";
        let Some((dir, _t)) = unbundled(
            Some("opencollection: 1.0.0\nbundled: false\n"),
            &[("one.yml", one)],
        ) else {
            return;
        };
        for selector in ["../one.yml", "sub/../../one.yml", "/one.yml", ""] {
            assert_eq!(
                policy_of(Some(&dir), selector),
                Some(RecordPolicy::Forbidden),
                "{selector:?}"
            );
        }
        let Some(outside) = tempfile::tempdir().ok() else {
            return;
        };
        let outside_body = outside.path().join("outside.yml");
        assert!(fs::write(&outside_body, one).is_ok());
        assert!(std::os::unix::fs::symlink(&outside_body, dir.join("escape.yml")).is_ok());
        assert_eq!(
            policy_of(Some(&dir), "escape.yml"),
            Some(RecordPolicy::Forbidden)
        );
    }

    #[test]
    fn policy_error_exposes_path_and_category() {
        let err = super::PolicyError::new("facet.record", "bad value");
        assert_eq!(err.path(), "facet.record");
        assert_eq!(err.category(), "facet_key_invalid");
        assert_eq!(
            err.to_string(),
            "invalid facet key `facet.record`: bad value"
        );
    }
}
