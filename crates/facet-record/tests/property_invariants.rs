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

const REFERENCE_REDACTED: &str = "<redacted>";

fn reference_percent_encode(value: &str, space: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(char::from(byte));
            }
            b' ' => out.push_str(space),
            other => out.push_str(&format!("%{other:02X}")),
        }
    }
    out
}

fn reference_lower_hex(encoded: &str) -> String {
    let mut out = String::with_capacity(encoded.len());
    let mut hex_left = 0;
    for character in encoded.chars() {
        if hex_left > 0 {
            out.push(character.to_ascii_lowercase());
            hex_left -= 1;
        } else {
            if character == '%' {
                hex_left = 2;
            }
            out.push(character);
        }
    }
    out
}

fn reference_url_forms(value: &str) -> Vec<String> {
    let Ok(mut parsed) = url::Url::parse("http://h/") else {
        return Vec::new();
    };
    parsed.set_query(Some(value));
    let query = parsed.query().unwrap_or_default().to_owned();
    parsed.set_query(None);
    parsed.set_path(&format!("/{value}"));
    let path = parsed.path().get(1..).unwrap_or_default().to_owned();
    vec![query, path]
}

fn reference_encoded_forms(value: &str) -> Vec<String> {
    let mut forms = vec![value.to_owned()];
    for space in ["%20", "+"] {
        let upper = reference_percent_encode(value, space);
        let lower = reference_lower_hex(&upper);
        if !forms.contains(&upper) {
            forms.push(upper);
        }
        if !forms.contains(&lower) {
            forms.push(lower);
        }
    }
    let serialized: String = url::form_urlencoded::byte_serialize(value.as_bytes()).collect();
    if !forms.contains(&serialized) {
        forms.push(serialized);
    }
    for form in reference_url_forms(value) {
        if !forms.contains(&form) {
            forms.push(form);
        }
    }
    forms
}

fn reference_patterns(values: &[String]) -> Vec<String> {
    let mut values_seen: Vec<String> = Vec::new();
    let mut patterns: Vec<String> = Vec::new();
    for value in values {
        if value.len() < MIN_REDACT_LEN || values_seen.contains(value) {
            continue;
        }
        for pattern in reference_encoded_forms(value) {
            if !patterns.contains(&pattern) {
                patterns.push(pattern);
            }
        }
        patterns.sort_by_key(|pattern| std::cmp::Reverse(pattern.len()));
        values_seen.push(value.clone());
    }
    patterns
}

fn reference_replace_bytes(haystack: &[u8], needle: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let mut cursor = 0;
    let mut found = false;
    while let Some(relative) = haystack.get(cursor..).and_then(|tail| {
        tail.windows(needle.len())
            .position(|window| window == needle)
    }) {
        let index = cursor + relative;
        out.extend_from_slice(haystack.get(cursor..index).unwrap_or_default());
        out.extend_from_slice(REFERENCE_REDACTED.as_bytes());
        cursor = index + needle.len();
        found = true;
    }
    found.then(|| {
        out.extend_from_slice(haystack.get(cursor..).unwrap_or_default());
        out
    })
}

fn reference_text<'a>(input: &'a str, patterns: &[String]) -> std::borrow::Cow<'a, str> {
    let mut out = std::borrow::Cow::Borrowed(input);
    for pattern in patterns {
        if out.contains(pattern.as_str()) {
            out = std::borrow::Cow::Owned(out.replace(pattern.as_str(), REFERENCE_REDACTED));
        }
    }
    out
}

fn reference_bytes<'a>(input: &'a [u8], patterns: &[String]) -> std::borrow::Cow<'a, [u8]> {
    let mut out = std::borrow::Cow::Borrowed(input);
    for pattern in patterns {
        if let Some(replaced) = reference_replace_bytes(&out, pattern.as_bytes()) {
            out = std::borrow::Cow::Owned(replaced);
        }
    }
    out
}

fn check_redactor_reference(secrets: &[String], text: &str, bytes: &[u8]) -> Result<(), String> {
    let patterns = reference_patterns(secrets);
    let redactor = facet_record::Redactor::new(secrets.iter().cloned());
    let expected_text = reference_text(text, &patterns);
    let actual_text = redactor.text(text);
    if actual_text.as_ref() != expected_text.as_ref() {
        return Err(format!(
            "text mismatch for {secrets:?} on {text:?}: {:?} != {:?}",
            actual_text.as_ref(),
            expected_text.as_ref()
        ));
    }
    if matches!(actual_text, std::borrow::Cow::Borrowed(_))
        != matches!(expected_text, std::borrow::Cow::Borrowed(_))
    {
        return Err(format!("text Cow variant mismatch for {text:?}"));
    }
    let expected_bytes = reference_bytes(bytes, &patterns);
    let actual_bytes = redactor.bytes(bytes);
    if actual_bytes.as_ref() != expected_bytes.as_ref() {
        return Err(format!("bytes mismatch on {bytes:?}"));
    }
    if matches!(actual_bytes, std::borrow::Cow::Borrowed(_))
        != matches!(expected_bytes, std::borrow::Cow::Borrowed(_))
    {
        return Err(format!("bytes Cow variant mismatch on {bytes:?}"));
    }
    Ok(())
}

proptest! {
    #![proptest_config(proptest_config())]

    #[test]
    fn property_redactor_matches_reference_longest_first(
        secrets in prop::collection::vec("[A-Za-z0-9<>/ %+_-]{4,12}", 1..5),
        payload in "[A-Za-z0-9<>/ %+_-]{0,120}",
    ) {
        check_redactor_reference(&secrets, &payload, payload.as_bytes())
            .map_err(TestCaseError::fail)?;
    }

    #[test]
    fn property_redactor_binary_overlapping_matches_reference(
        left in "[ab]{4,8}",
        right in "[ab]{4,8}",
        bytes in prop::collection::vec(any::<u8>(), 0..160),
    ) {
        let secrets = vec![left.clone(), right.clone(), format!("{left}{right}")];
        check_redactor_reference(&secrets, "", &bytes).map_err(TestCaseError::fail)?;
    }
}
