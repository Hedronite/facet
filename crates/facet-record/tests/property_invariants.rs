//! Property-based invariants for `facet-record` public APIs (`proptest`).

use facet_record::{
    MIN_REDACT_LEN,
    file_root::{self, Outside},
    request_hash_of, scrub, unified_diff,
};
use probe_core::{Body, FileReference, Header, HttpRequest, RequestBody};
use proptest::prelude::*;

fn proptest_config() -> ProptestConfig {
    ProptestConfig::with_cases(256)
}

proptest! {
    #![proptest_config(proptest_config())]

    #[test]
    fn property_redactor_completeness_and_idempotence(
        prefix in "[a-z0-9 _:-]{0,16}",
        secret in "[A-Za-z0-9!@#$%^&*_-]{4,24}",
        suffix in "[a-z0-9 _:-]{0,16}",
    ) {
        let input = format!("{prefix}{secret}{suffix}");
        let once = scrub(&input, std::slice::from_ref(&secret));
        let twice = scrub(&once, std::slice::from_ref(&secret));
        prop_assert!(!once.contains(&secret), "secret leaked in scrubbed output");
        prop_assert!(once.contains("<redacted>"), "expected redaction marker");
        prop_assert_eq!(once, twice, "scrub must be idempotent");
    }

    #[test]
    fn property_short_values_below_min_len_are_not_redacted(
        prefix in "[a-z]{0,8}",
        short in "[A-Za-z0-9]{0,3}",
        suffix in "[a-z]{0,8}",
    ) {
        prop_assume!(short.len() < MIN_REDACT_LEN);
        let input = format!("{prefix}{short}{suffix}");
        let out = scrub(&input, std::slice::from_ref(&short));
        prop_assert_eq!(out, input, "values shorter than MIN_REDACT_LEN must not redact");
    }

    #[test]
    fn property_file_root_confine_rejects_parent_traversal(
        depth in 1usize..=4,
        leaf in "[a-z][a-z0-9_-]{0,12}",
    ) {
        let dir = tempfile::tempdir().map_err(|e| TestCaseError::fail(format!("tempdir: {e}")))?;
        let mut raw = String::new();
        for _ in 0..depth {
            raw.push_str("../");
        }
        raw.push_str(&leaf);
        let req = HttpRequest {
            body: Some(RequestBody::Single(Body::File(vec![FileReference {
                file_path: raw.clone(),
                content_type: String::new(),
                selected: true,
            }]))),
            ..HttpRequest::default()
        };
        let result = file_root::confine(&req, Some(dir.path()), Outside::Refuse);
        prop_assert!(result.is_err(), "traversal path must be refused: {raw}");
    }

    #[test]
    fn property_file_root_confine_keeps_safe_children_inside_root(
        sub in "[a-z][a-z0-9_-]{0,8}",
        file in "[a-z][a-z0-9_-]{0,8}",
    ) {
        let dir = tempfile::tempdir().map_err(|e| TestCaseError::fail(format!("tempdir: {e}")))?;
        let nested = dir.path().join(&sub);
        std::fs::create_dir_all(&nested)
            .map_err(|e| TestCaseError::fail(format!("mkdir: {e}")))?;
        let target = nested.join(&file);
        std::fs::write(&target, b"ok")
            .map_err(|e| TestCaseError::fail(format!("write: {e}")))?;
        let rel = format!("{sub}/{file}");
        let req = HttpRequest {
            body: Some(RequestBody::Single(Body::File(vec![FileReference {
                file_path: rel,
                content_type: String::new(),
                selected: true,
            }]))),
            ..HttpRequest::default()
        };
        let confined = file_root::confine(&req, Some(dir.path()), Outside::Refuse)
            .map_err(|e| TestCaseError::fail(format!("confine failed: {e}")))?;
        let root_canon = dir.path().canonicalize()
            .map_err(|e| TestCaseError::fail(format!("canon: {e}")))?;
        let out_path = match confined.body {
            Some(RequestBody::Single(Body::File(refs))) => {
                refs.first().map(|v| v.file_path.clone()).unwrap_or_default()
            }
            _ => String::new(),
        };
        prop_assert!(
            std::path::Path::new(&out_path).starts_with(&root_canon),
            "confined path escaped root: {out_path}"
        );
    }

    #[test]
    fn property_unified_diff_header_and_self_diff_empty(
        lines in prop::collection::vec("[a-z0-9 ]{0,20}", 0..20),
        other in prop::collection::vec("[a-z0-9 ]{0,20}", 0..20),
    ) {
        let a = lines.join("\n");
        let b = other.join("\n");
        let self_diff = unified_diff(&a, &a, "a", "b")
            .ok_or_else(|| TestCaseError::fail("small self diff must succeed"))?;
        prop_assert!(self_diff.starts_with("--- a\n+++ b\n"), "missing header");
        prop_assert!(self_diff.ends_with("+++ b\n"), "self diff must have no hunks");
        let diff = unified_diff(&a, &b, "a", "b")
            .ok_or_else(|| TestCaseError::fail("small diff must succeed"))?;
        prop_assert!(diff.starts_with("--- a\n+++ b\n"), "missing diff header");
        if a == b {
            prop_assert_eq!(diff, self_diff);
        } else {
            prop_assert!(diff.contains("@@ "), "changed diff must contain a hunk header");
        }
    }

    #[test]
    fn property_request_hash_is_deterministic_hex(
        path in "[a-z0-9/_-]{1,24}",
        header_val in "[a-zA-Z0-9_-]{0,20}",
    ) {
        let req = HttpRequest {
            method: Some("GET".to_owned()),
            url: Some(format!("https://example.test/{path}")),
            headers: vec![Header {
                name: "X-Probe".to_owned(),
                value: header_val,
                disabled: false,
            }],
            ..HttpRequest::default()
        };
        let first = request_hash_of(&req);
        let second = request_hash_of(&req);
        prop_assert_eq!(&first, &second, "request hash must be deterministic");
        prop_assert_eq!(first.len(), 64, "sha256 hex length");
        prop_assert!(first.bytes().all(|b| b.is_ascii_hexdigit()), "hex digits only");
    }
}
