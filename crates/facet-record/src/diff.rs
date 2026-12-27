//! Hash-first comparison of two recorded runs (`facet diff`, TUI `:diff`).
//!
//! [`compare`] is pure: it looks only at the two rows. Body equality needs
//! bytes when a body is inline (no hash on the row), so [`diff_request_bodies`]
//! and [`diff_response_bodies`] take the store and settle it. Headers compare
//! as sorted `name: value` lists; they are already redacted, so a token change
//! shows as no change, and `requestHash` will not move either since auth
//! enters it by scheme only.

use lattice::{BodyRef, LatticeError, RunRow, WorkspaceStore, sha256_hex};
use probe_http::MAX_IN_MEMORY_RESPONSE_BYTES;
use serde_json::{Value, json};

/// Lines per side above which a unified diff is not attempted.
const MAX_DIFF_LINES: usize = 2000;

/// One differing scalar or header field. `field` uses the `history` JSON
/// path names so an agent can map back without a legend.
#[derive(Clone, Debug, PartialEq)]
pub struct FieldChange {
    /// `history` JSON path, e.g. `status` or `response.headers`.
    pub field: &'static str,
    /// Value on run A.
    pub a: Value,
    /// Value on run B.
    pub b: Value,
}

/// Fields that are always compared and reported but never flip `equal`:
/// they describe provenance, not bytes or outcome.
pub const PROVENANCE_FIELDS: &[&str] = &["durationMs", "actor", "tags"];

/// Metadata comparison of two runs.
#[derive(Clone, Debug, PartialEq)]
pub struct RunDiff {
    /// Every differing field, provenance included.
    pub changes: Vec<FieldChange>,
    /// True when nothing but [`PROVENANCE_FIELDS`] differs. Body equality
    /// for inline bodies is settled separately with bytes.
    pub metadata_equal: bool,
    /// `requestHash` equal.
    pub request_hash_equal: bool,
}

fn compare_entries(a: &RunRow, b: &RunRow) -> [(&'static str, Value, Value); 14] {
    [
        ("method", json!(a.method), json!(b.method)),
        ("url", json!(a.url), json!(b.url)),
        ("status", json!(a.status), json!(b.status)),
        ("error", json!(a.error), json!(b.error)),
        ("durationMs", json!(a.duration_ms), json!(b.duration_ms)),
        ("environment", json!(a.environment), json!(b.environment)),
        ("actor", json!(a.actor), json!(b.actor)),
        ("requestHash", json!(a.request_hash), json!(b.request_hash)),
        (
            "request.headers",
            header_lines(a.req_headers.as_deref()),
            header_lines(b.req_headers.as_deref()),
        ),
        (
            "response.headers",
            header_lines(a.res_headers.as_deref()),
            header_lines(b.res_headers.as_deref()),
        ),
        (
            "request.body.hash",
            json!(a.req_body.hash),
            json!(b.req_body.hash),
        ),
        (
            "response.body.hash",
            json!(a.res_body.hash),
            json!(b.res_body.hash),
        ),
        (
            "response.contentType",
            json!(a.res_content_type),
            json!(b.res_content_type),
        ),
        (
            "tags",
            tags_value(a.tags.as_deref()),
            tags_value(b.tags.as_deref()),
        ),
    ]
}

/// Compares the recorded metadata of two runs. Pure; no I/O.
#[must_use]
pub fn compare(a: &RunRow, b: &RunRow) -> RunDiff {
    let changes: Vec<FieldChange> = compare_entries(a, b)
        .into_iter()
        .filter_map(|(field, left, right)| {
            (left != right).then_some(FieldChange {
                field,
                a: left,
                b: right,
            })
        })
        .collect();
    let metadata_equal = changes
        .iter()
        .all(|change| PROVENANCE_FIELDS.contains(&change.field));
    RunDiff {
        changes,
        metadata_equal,
        request_hash_equal: a.request_hash == b.request_hash,
    }
}

/// One side of a body comparison.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BodySide {
    /// SHA-256 of the body: the blob hash, or computed from inline bytes.
    pub hash: Option<String>,
    /// Body length in bytes.
    pub size_bytes: Option<u64>,
    /// `blob`, `inline`, or `none`.
    pub retention: &'static str,
}

/// Outcome of comparing one body across two runs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BodyDiff {
    /// Run A's body.
    pub a: BodySide,
    /// Run B's body.
    pub b: BodySide,
    /// Whether the bytes are equal (hashes first; inline bodies by bytes).
    pub equal: bool,
    /// Unified diff when requested, the bodies differ, and both are inline
    /// UTF-8 text.
    pub text: Option<String>,
    /// Why `text` is absent: `blob`, `binary`, `too_large`, or `none`.
    pub omission_reason: Option<&'static str>,
}

impl BodyDiff {
    /// JSON shape used by `facet diff`.
    #[must_use]
    pub fn json(&self) -> Value {
        json!({
            "a": side_json(&self.a),
            "b": side_json(&self.b),
            "equal": self.equal,
            "text": self.text,
            "omissionReason": self.omission_reason,
        })
    }
}

fn side_json(side: &BodySide) -> Value {
    json!({
        "hash": side.hash,
        "sizeBytes": side.size_bytes,
        "retention": side.retention,
    })
}

/// Whether [`diff_response_bodies`] should compute a unified text diff for
/// differing inline UTF-8 bodies.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum DiffText {
    /// Include the unified diff when both inline bodies are UTF-8 and bounded.
    Include,
    /// Compare hashes/sizes only without computing diff text.
    Omit,
}

/// Request bodies are hash-only (v2), so this never reads bytes and never
/// produces text; pull a body with `facet blob` when one is needed.
#[must_use]
pub fn diff_request_bodies(a: &RunRow, b: &RunRow) -> BodyDiff {
    let left = side_from_ref(&a.req_body, None);
    let right = side_from_ref(&b.req_body, None);
    let equal = left.hash == right.hash;
    let omission_reason = if equal {
        None
    } else if left.retention == "none" && right.retention == "none" {
        Some("none")
    } else {
        Some("blob")
    };
    BodyDiff {
        a: left,
        b: right,
        equal,
        text: None,
        omission_reason,
    }
}

/// Compares response bodies. Blob bodies compare by hash without reading.
/// Inline bodies are read (they are at most `inline_body_max`) and hashed;
/// with [`DiffText::Include`], differing inline UTF-8 bodies yield a unified diff.
///
/// # Errors
///
/// Returns [`LatticeError`] when reading an inline response body from the
/// workspace store fails.
pub fn diff_response_bodies(
    store: &WorkspaceStore,
    a: &RunRow,
    b: &RunRow,
    diff_text: DiffText,
) -> Result<BodyDiff, LatticeError> {
    let bytes_a = inline_bytes(store, a)?;
    let bytes_b = inline_bytes(store, b)?;
    let left = side_from_ref(&a.res_body, bytes_a.as_deref());
    let right = side_from_ref(&b.res_body, bytes_b.as_deref());
    let equal = left.hash == right.hash;
    let mut diff = BodyDiff {
        a: left,
        b: right,
        equal,
        text: None,
        omission_reason: None,
    };
    if equal || !matches!(diff_text, DiffText::Include) {
        return Ok(diff);
    }
    let has_blob = if a.res_body.hash.is_some() || b.res_body.hash.is_some() {
        BlobPresence::Present
    } else {
        BlobPresence::Absent
    };
    let (text, reason) = compute_body_diff(bytes_a.as_deref(), bytes_b.as_deref(), has_blob);
    diff.text = text;
    diff.omission_reason = reason;
    Ok(diff)
}

#[derive(Clone, Copy)]
enum BlobPresence {
    Present,
    Absent,
}

fn compute_body_diff(
    bytes_a: Option<&[u8]>,
    bytes_b: Option<&[u8]>,
    has_blob: BlobPresence,
) -> (Option<String>, Option<&'static str>) {
    match (bytes_a, bytes_b) {
        (Some(a), Some(b)) => compute_present_body_diff(a, b),
        _ => (
            None,
            Some(match has_blob {
                BlobPresence::Present => "blob",
                BlobPresence::Absent => "none",
            }),
        ),
    }
}

fn compute_present_body_diff(a: &[u8], b: &[u8]) -> (Option<String>, Option<&'static str>) {
    if a.len() > MAX_IN_MEMORY_RESPONSE_BYTES || b.len() > MAX_IN_MEMORY_RESPONSE_BYTES {
        return (None, Some("too_large"));
    }
    let (Ok(text_a), Ok(text_b)) = (std::str::from_utf8(a), std::str::from_utf8(b)) else {
        return (None, Some("binary"));
    };
    unified_diff(text_a, text_b, "a", "b")
        .map_or((None, Some("too_large")), |text| (Some(text), None))
}

fn inline_bytes(store: &WorkspaceStore, run: &RunRow) -> Result<Option<Vec<u8>>, LatticeError> {
    if run.res_body.hash.is_some() || !run.res_body.inline_present {
        return Ok(None);
    }
    store.response_body(run)
}

fn side_from_ref(body: &BodyRef, inline: Option<&[u8]>) -> BodySide {
    let hash = body.hash.clone().or_else(|| inline.map(sha256_hex));
    BodySide {
        hash,
        size_bytes: body.len.or_else(|| inline.map(|bytes| bytes.len() as u64)),
        retention: body.retention(),
    }
}

fn header_lines(source: Option<&str>) -> Value {
    let Some(Value::Array(items)) = source.and_then(|text| serde_json::from_str(text).ok()) else {
        return Value::Null;
    };
    let mut lines: Vec<String> = items
        .iter()
        .filter_map(|item| {
            let name = item.get("name")?.as_str()?;
            let value = item.get("value")?.as_str()?;
            Some(format!("{}: {value}", name.to_ascii_lowercase()))
        })
        .collect();
    lines.sort();
    json!(lines)
}

fn tags_value(source: Option<&str>) -> Value {
    let mut tags: Vec<String> = source
        .and_then(|text| serde_json::from_str::<Vec<String>>(text).ok())
        .unwrap_or_default();
    tags.sort();
    json!(tags)
}

/// Line-based unified diff with three lines of context, computed with an
/// in-crate LCS (no dependency). Returns `None` when either side exceeds
/// [`MAX_DIFF_LINES`].
#[must_use]
pub fn unified_diff(a: &str, b: &str, label_a: &str, label_b: &str) -> Option<String> {
    let lines_a: Vec<&str> = a.lines().collect();
    let lines_b: Vec<&str> = b.lines().collect();
    if lines_a.len() > MAX_DIFF_LINES || lines_b.len() > MAX_DIFF_LINES {
        return None;
    }
    let ops = edit_script(&lines_a, &lines_b);
    let mut out = format!("--- {label_a}\n+++ {label_b}\n");
    let mut index = 0;
    while let Some((op, _, _)) = ops.get(index) {
        if *op == Op::Equal {
            index += 1;
            continue;
        }
        let start = index.saturating_sub(3);
        let end = find_hunk_end(&ops, index);
        append_hunk(
            &mut out,
            ops.get(start..end).unwrap_or_default(),
            &lines_a,
            &lines_b,
        );
        index = end;
    }
    Some(out)
}

fn find_hunk_end(ops: &[(Op, usize, usize)], mut end: usize) -> usize {
    loop {
        while ops.get(end).is_some_and(|(op, _, _)| *op != Op::Equal) {
            end += 1;
        }
        let mut run = end;
        while ops.get(run).is_some_and(|(op, _, _)| *op == Op::Equal) {
            run += 1;
        }
        if run < ops.len() && run - end <= 6 {
            end = run;
            continue;
        }
        return (end + 3).min(ops.len());
    }
}

fn append_hunk(out: &mut String, slice: &[(Op, usize, usize)], lines_a: &[&str], lines_b: &[&str]) {
    let (mut a_count, mut b_count) = (0_usize, 0_usize);
    let mut a_start = None;
    let mut b_start = None;
    let mut body = String::new();
    for (op, a_line, b_line) in slice {
        a_start.get_or_insert(*a_line);
        b_start.get_or_insert(*b_line);
        let (prefix, line) = match op {
            Op::Equal => {
                a_count += 1;
                b_count += 1;
                (' ', lines_a.get(*a_line).copied().unwrap_or_default())
            }
            Op::Delete => {
                a_count += 1;
                ('-', lines_a.get(*a_line).copied().unwrap_or_default())
            }
            Op::Insert => {
                b_count += 1;
                ('+', lines_b.get(*b_line).copied().unwrap_or_default())
            }
        };
        body.push(prefix);
        body.push_str(line);
        body.push('\n');
    }
    out.push_str(&format!(
        "@@ -{},{a_count} +{},{b_count} @@\n{body}",
        a_start.unwrap_or(0) + 1,
        b_start.unwrap_or(0) + 1
    ));
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Op {
    Equal,
    Delete,
    Insert,
}

fn build_lcs_table(a: &[&str], b: &[&str]) -> Vec<u32> {
    let (n, m) = (a.len(), b.len());
    let width = m + 1;
    let mut table = vec![0_u32; (n + 1) * width];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            let val = if a.get(i) == b.get(j) {
                table.get((i + 1) * width + j + 1).copied().unwrap_or(0) + 1
            } else {
                let down = table.get((i + 1) * width + j).copied().unwrap_or(0);
                let right = table.get(i * width + j + 1).copied().unwrap_or(0);
                down.max(right)
            };
            if let Some(cell) = table.get_mut(i * width + j) {
                *cell = val;
            }
        }
    }
    table
}

/// Edit script as `(op, index into a, index into b)`; for `Equal` and
/// `Delete` the a-index is the line, for `Insert` the b-index is the line.
fn edit_script(a: &[&str], b: &[&str]) -> Vec<(Op, usize, usize)> {
    let (n, m) = (a.len(), b.len());
    let width = m + 1;
    let table = build_lcs_table(a, b);
    let mut ops = Vec::with_capacity(n + m);
    let (mut i, mut j) = (0, 0);
    while let (Some(left), Some(rhs)) = (a.get(i), b.get(j)) {
        if left == rhs {
            ops.push((Op::Equal, i, j));
            i += 1;
            j += 1;
            continue;
        }
        // When a[i] != b[j], table[i, j] == max(down, right), so down >= right iff down == cur.
        let down = table.get((i + 1) * width + j).copied().unwrap_or(0);
        let cur = table.get(i * width + j).copied().unwrap_or(0);
        if down == cur {
            ops.push((Op::Delete, i, j));
            i += 1;
        } else {
            ops.push((Op::Insert, i, j));
            j += 1;
        }
    }
    ops.extend((i..n).map(|idx| (Op::Delete, idx, j)));
    ops.extend((j..m).map(|idx| (Op::Insert, n, idx)));
    ops
}

#[cfg(test)]
mod tests {
    use lattice::{BodyRef, RunRow};

    use super::{MAX_DIFF_LINES, compare, compute_body_diff, diff_request_bodies, unified_diff};

    fn row(status: Option<i64>, res_headers: &str) -> RunRow {
        RunRow {
            id: "01ARZ3NDEKTSV4RRFFQ69G5FAV".to_owned(),
            started_at: 1,
            duration_ms: Some(10),
            request_path: "items/0".to_owned(),
            request_hash: "9f".to_owned(),
            environment: Some("local".to_owned()),
            method: "GET".to_owned(),
            url: "http://x/".to_owned(),
            status,
            error: None,
            req_headers: None,
            res_headers: Some(res_headers.to_owned()),
            req_body: BodyRef::default(),
            res_body: BodyRef::default(),
            res_content_type: None,
            session_id: None,
            actor: "human".to_owned(),
            tags: Some(r#"["b","a"]"#.to_owned()),
            replayed_from: None,
            var_names: None,
        }
    }

    #[test]
    fn provenance_never_flips_equal_and_headers_sort() {
        let a = row(
            Some(200),
            r#"[{"name":"B","value":"2"},{"name":"a","value":"1"}]"#,
        );
        let mut b = row(
            Some(200),
            r#"[{"name":"a","value":"1"},{"name":"b","value":"2"}]"#,
        );
        b.duration_ms = Some(99);
        b.tags = Some(r#"["a","b"]"#.to_owned());
        let diff = compare(&a, &b);
        assert!(diff.metadata_equal);
        assert_eq!(diff.changes.first().map(|c| c.field), Some("durationMs"));

        b.tags = Some(r#"["a","b","retry"]"#.to_owned());
        b.actor = "halo-qa".to_owned();
        assert!(
            compare(&a, &b).metadata_equal,
            "tags and actor are provenance"
        );
        b.status = Some(500);
        let diff = compare(&a, &b);
        assert!(!diff.metadata_equal);
        assert!(diff.changes.iter().any(|change| change.field == "status"));
    }

    #[test]
    fn request_and_response_body_diffs_cover_omission_reasons() {
        let mut a = row(Some(200), "[]");
        let mut b = row(Some(200), "[]");
        assert!(diff_request_bodies(&a, &b).equal);
        a.req_body.hash = Some("aa".to_owned());
        b.req_body.hash = Some("bb".to_owned());
        let diff = diff_request_bodies(&a, &b);
        assert!(!diff.equal);
        assert_eq!(diff.omission_reason, Some("blob"));
        assert_eq!(
            compute_body_diff(None, None, super::BlobPresence::Absent),
            (None, Some("none"))
        );
        assert_eq!(
            compute_body_diff(None, None, super::BlobPresence::Present),
            (None, Some("blob"))
        );
        assert_eq!(
            compute_body_diff(Some(&[0xff]), Some(b"ok"), super::BlobPresence::Absent),
            (None, Some("binary"))
        );
        assert!(
            compute_body_diff(Some(b"a\n"), Some(b"b\n"), super::BlobPresence::Absent)
                .0
                .is_some()
        );
    }

    #[test]
    fn unified_diff_marks_changed_lines_and_bounds_size() {
        let a = "one\ntwo\nthree\nfour\nfive\nsix\nseven\n";
        let b = "one\ntwo\nthree\nFOUR\nfive\nsix\nseven\n";
        let text = unified_diff(a, b, "a", "b").unwrap_or_default();
        assert!(
            text.starts_with("--- a\n+++ b\n@@ -1,7 +1,7 @@\n"),
            "{text}"
        );
        assert!(text.contains(" three\n-four\n+FOUR\n five\n"), "{text}");
        assert!(unified_diff("x", "x", "a", "b").is_some_and(|t| t.ends_with("+++ b\n")));
        let huge = "x\n".repeat(MAX_DIFF_LINES + 1);
        assert!(unified_diff(&huge, "x", "a", "b").is_none());
    }

    fn blob_row(hash: Option<&str>) -> lattice::RunRow {
        let mut r = row(Some(200), "[]");
        r.res_body.hash = hash.map(str::to_owned);
        r
    }

    #[test]
    fn diff_response_bodies_honors_diff_text_and_blob_flags() {
        let Ok(tmp) = tempfile::tempdir() else {
            return;
        };
        let Ok(store) =
            lattice::WorkspaceStore::open(tmp.path(), lattice::LatticeConfig::default())
        else {
            return;
        };
        let (plain, blob_a, blob_b) = (blob_row(None), blob_row(Some("aa")), blob_row(Some("bb")));
        assert!(
            super::diff_response_bodies(&store, &plain, &plain, super::DiffText::Include)
                .ok()
                .is_some_and(|d| d.equal)
        );
        assert!(
            super::diff_response_bodies(&store, &plain, &blob_b, super::DiffText::Omit)
                .ok()
                .is_some_and(|d| d.omission_reason.is_none())
        );
        assert_eq!(
            super::diff_response_bodies(&store, &plain, &blob_b, super::DiffText::Include)
                .ok()
                .and_then(|d| d.omission_reason),
            Some("blob")
        );
        assert_eq!(
            super::diff_response_bodies(&store, &blob_a, &plain, super::DiffText::Include)
                .ok()
                .and_then(|d| d.omission_reason),
            Some("blob")
        );
        let huge = "x\n".repeat(MAX_DIFF_LINES + 1);
        assert_eq!(
            compute_body_diff(
                Some(huge.as_bytes()),
                Some(b"y"),
                super::BlobPresence::Absent
            ),
            (None, Some("too_large"))
        );
    }

    #[test]
    fn compute_present_body_diff_checks_exact_cap_both_sides() {
        let exact = vec![b'a'; super::MAX_IN_MEMORY_RESPONSE_BYTES];
        let over = vec![b'a'; super::MAX_IN_MEMORY_RESPONSE_BYTES + 1];
        assert_eq!(
            compute_body_diff(Some(&exact), Some(&exact), super::BlobPresence::Absent).1,
            None
        );
        assert_eq!(
            compute_body_diff(Some(&over), Some(b"x"), super::BlobPresence::Absent),
            (None, Some("too_large"))
        );
        assert_eq!(
            compute_body_diff(Some(b"x"), Some(&over), super::BlobPresence::Absent),
            (None, Some("too_large"))
        );
    }

    #[test]
    fn find_hunk_end_merges_within_double_context_and_splits_after() {
        let a6 = "c0\ne1\ne2\ne3\ne4\ne5\ne6\nc1\n";
        let b6 = "C0\ne1\ne2\ne3\ne4\ne5\ne6\nC1\n";
        let merged = unified_diff(a6, b6, "a", "b").unwrap_or_default();
        assert_eq!(
            merged.matches("@@ ").count(),
            1,
            "6 equal lines merge: {merged}"
        );
        let a7 = "c0\ne1\ne2\ne3\ne4\ne5\ne6\ne7\nc1\n";
        let b7 = "C0\ne1\ne2\ne3\ne4\ne5\ne6\ne7\nC1\n";
        let split = unified_diff(a7, b7, "a", "b").unwrap_or_default();
        assert_eq!(
            split.matches("@@ ").count(),
            2,
            "7 equal lines split: {split}"
        );
        assert!(
            split.contains(" e1\n e2\n e3\n@@ "),
            "exact 3 trailing context: {split}"
        );
        let a_tail = "c0\nt1\nt2\nt3\nt4\n";
        let b_tail = "C0\nt1\nt2\nt3\nt4\n";
        let tail = unified_diff(a_tail, b_tail, "a", "b").unwrap_or_default();
        assert!(
            tail.ends_with(" t1\n t2\n t3\n") && !tail.contains("t4"),
            "clamped tail: {tail}"
        );
    }

    #[test]
    fn lcs_table_and_edit_script_match_asymmetric_inputs() {
        use super::{Op, build_lcs_table, edit_script};
        let a = ["a", "b", "c", "d"];
        let b = ["a", "x", "c", "y", "z", "d"];
        let tbl = build_lcs_table(&a, &b);
        assert_eq!(tbl.first().copied(), Some(3));
        assert_eq!(tbl.get(7).copied(), Some(2));
        assert_eq!(tbl.get(14).copied(), Some(2));
        assert_eq!(tbl.len(), 35);
        let ops = edit_script(&a, &b);
        let expected = vec![
            (Op::Equal, 0, 0),
            (Op::Delete, 1, 1),
            (Op::Insert, 2, 1),
            (Op::Equal, 2, 2),
            (Op::Insert, 3, 3),
            (Op::Insert, 3, 4),
            (Op::Equal, 3, 5),
        ];
        assert_eq!(ops, expected);
    }

    #[test]
    fn lcs_and_edit_script_kill_all_index_and_boundary_mutants() {
        use super::{Op, build_lcs_table, edit_script};
        assert_eq!(
            build_lcs_table(&["k", "m", "n"], &["k", "k", "m", "n"])
                .first()
                .copied(),
            Some(3)
        );
        assert_eq!(
            build_lcs_table(&["k", "k", "m", "n"], &["k", "m", "n"])
                .first()
                .copied(),
            Some(3)
        );
        assert_eq!(
            edit_script(&["a"], &["a", "b"]),
            vec![(Op::Equal, 0, 0), (Op::Insert, 1, 1)]
        );
        assert_eq!(
            edit_script(&["a", "b"], &["a", "a", "a"]),
            vec![
                (Op::Equal, 0, 0),
                (Op::Delete, 1, 1),
                (Op::Insert, 2, 1),
                (Op::Insert, 2, 2)
            ]
        );
        assert_eq!(
            edit_script(&["a", "b"], &["x", "a", "b"]),
            vec![(Op::Insert, 0, 0), (Op::Equal, 0, 1), (Op::Equal, 1, 2)]
        );
    }
}
