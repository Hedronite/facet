//! `facet history`, `facet blob`, and `facet gc`: the agent-facing reads and
//! the one maintenance command over the workspace Lattice store.
//! Metadata is cheap and returned by default; payloads are explicit pulls.
//! `history --id <ulid>` is the recall seam replay and diff stand on.

use std::{
    fs,
    path::{Path, PathBuf},
};

use lattice::{HistoryQuery, RunRow, SqlValue, WorkspaceStore};
use probe_http::MAX_IN_MEMORY_RESPONSE_BYTES;
use serde_json::{Value, json};

use crate::{
    CommandOutput, FacetError, args, json_ext,
    presentation::{format_utc, human_size, stored_body_json},
    session::resolve_session_id,
    workspace::{ConfigOverrides, locate_root, open_store, overrides_from_parsed},
};

const DEFAULT_LIMIT: usize = 50;

/// Query-side filters. `--id` and `--sql` are each exclusive with all of them.
const HISTORY_FILTER_FLAGS: &[&str] = &[
    "--limit",
    "--request",
    "--status",
    "--actor",
    "--since",
    "--session",
    "--environment",
    "--tag",
    "--hash",
];
const HISTORY_VALUE_FLAGS: &[&str] = &[
    "--limit",
    "--request",
    "--status",
    "--actor",
    "--since",
    "--session",
    "--environment",
    "--tag",
    "--hash",
    "--id",
    "--sql",
];
const HISTORY_SWITCH_FLAGS: &[&str] = &["--bodies"];
const HISTORY_HEADER: &str = "ID\tSTARTED\tSTATUS\tMS\tMETHOD\tREQUEST\tSIZE\tACTOR";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum BodyMode {
    Omit,
    Include,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum BodySide {
    Request,
    Response,
}

fn body_mode(parsed: &args::Parsed) -> BodyMode {
    if parsed.switch("--bodies") {
        BodyMode::Include
    } else {
        BodyMode::Omit
    }
}

fn has_history_filters(parsed: &args::Parsed) -> bool {
    HISTORY_FILTER_FLAGS
        .iter()
        .any(|flag| !parsed.values(flag).is_empty())
}

pub(crate) fn history(args: &[String]) -> Result<CommandOutput, FacetError> {
    let parsed = args::parse(args, HISTORY_VALUE_FLAGS, HISTORY_SWITCH_FLAGS)?;
    let path = single_optional_path(parsed.positionals(), "history")?;
    let (start, root) = locate_root(path);
    let include = body_mode(&parsed);
    if let Some(sql) = parsed.value("--sql")? {
        return history_sql(&parsed, &start, root, sql, include);
    }
    if let Some(id) = parsed.value("--id")? {
        return history_by_id(&parsed, root, id, include);
    }
    history_list(&parsed, root, include)
}

fn history_sql(
    parsed: &args::Parsed,
    start: &Path,
    root: Option<PathBuf>,
    sql: &str,
    include: BodyMode,
) -> Result<CommandOutput, FacetError> {
    if has_history_filters(parsed)
        || include == BodyMode::Include
        || parsed.value("--id")?.is_some()
    {
        return Err(FacetError::invalid_arguments(
            "--sql cannot be combined with history filters, --id, or --bodies",
        ));
    }
    let root = root.ok_or_else(|| FacetError::lattice_not_found(start))?;
    let store = open_store(&root, &ConfigOverrides::default())?;
    let result = store.query(sql).map_err(FacetError::lattice)?;
    Ok(sql_output(&store, &result))
}

fn history_by_id(
    parsed: &args::Parsed,
    root: Option<PathBuf>,
    id: &str,
    include: BodyMode,
) -> Result<CommandOutput, FacetError> {
    if has_history_filters(parsed) {
        return Err(FacetError::invalid_arguments(
            "--id cannot be combined with history filters",
        ));
    }
    // No store means the run cannot exist: same answer as an unknown id.
    let root = root.ok_or_else(|| FacetError::run_not_found(id))?;
    let store = open_store(&root, &ConfigOverrides::default())?;
    let row = store
        .run(id)
        .map_err(FacetError::lattice)?
        .ok_or_else(|| FacetError::run_not_found(id))?;
    Ok(CommandOutput::new(
        format!("{HISTORY_HEADER}\n{}\n", history_line(&row)),
        json!({
            "workspace": workspace_json(&store),
            "run": run_json(&store, &row, include)?,
        }),
    ))
}

fn history_list(
    parsed: &args::Parsed,
    root: Option<PathBuf>,
    include: BodyMode,
) -> Result<CommandOutput, FacetError> {
    let (query, hash) = parse_filters(parsed)?;
    let Some(root) = root else {
        return Ok(CommandOutput::new(
            "No Lattice store found; run a request with facet first.\n",
            json!({ "workspace": Value::Null, "runs": [] }),
        ));
    };
    let store = open_store(&root, &ConfigOverrides::default())?;
    let rows = store.history(&query).map_err(FacetError::lattice)?;
    let mut lines = vec![HISTORY_HEADER.to_owned()];
    let mut runs = Vec::with_capacity(rows.len());
    for row in &rows {
        lines.push(history_line(row));
        runs.push(run_entry(&store, row, include, hash.as_deref())?);
    }
    Ok(CommandOutput::new(
        format!("{}\n", lines.join("\n")),
        json!({ "workspace": workspace_json(&store), "runs": runs }),
    ))
}

fn run_entry(
    store: &WorkspaceStore,
    row: &RunRow,
    include: BodyMode,
    hash: Option<&str>,
) -> Result<Value, FacetError> {
    let mut run = run_json(store, row, include)?;
    if let Some(hash) = hash {
        json_ext::set(&mut run, "matchedHash", matched_hash(row, hash));
    }
    Ok(run)
}

/// The query-side filters shared by `history` and `last`, plus the
/// lowercased `--hash` argument for `matchedHash`.
fn parse_filters(parsed: &args::Parsed) -> Result<(HistoryQuery, Option<String>), FacetError> {
    let hash = parsed
        .value("--hash")?
        .map(|value| value.trim().to_ascii_lowercase());
    let query = HistoryQuery {
        limit: parsed
            .parsed_value::<usize>("--limit", "a positive number")?
            .unwrap_or(DEFAULT_LIMIT),
        request_path: parsed.value("--request")?.map(str::to_owned),
        status: parsed.parsed_value::<i64>("--status", "an HTTP status code")?,
        actor: parsed.value("--actor")?.map(str::to_owned),
        since: parsed.parsed_value::<i64>("--since", "Unix milliseconds")?,
        session_id: parsed
            .value("--session")?
            .map(resolve_session_id)
            .transpose()?,
        environment: parsed.value("--environment")?.map(str::to_owned),
        tags: parsed
            .values("--tag")
            .into_iter()
            .map(str::to_owned)
            .collect(),
        hash: hash.clone(),
    };
    if query.limit == 0 {
        return Err(FacetError::invalid_arguments("--limit must be at least 1"));
    }
    Ok((query, hash))
}

/// `facet last [<path>] [filters]`: the newest matching run. Human mode
/// prints the bare ULID, so `facet replay $(facet last --status 500)` is a
/// one-liner; JSON is the `history --id` shape (`{ workspace, run }`).
/// No match (or no store) is `run_not_found`, exit 4, so a shell
/// substitution never yields an empty id.
pub(crate) fn last(args: &[String]) -> Result<CommandOutput, FacetError> {
    const LAST_VALUE_FLAGS: &[&str] = &[
        "--request",
        "--status",
        "--actor",
        "--since",
        "--session",
        "--environment",
        "--tag",
        "--hash",
    ];
    let parsed = args::parse(args, LAST_VALUE_FLAGS, &["--bodies"])?;
    let path = single_optional_path(parsed.positionals(), "last")?;
    let (mut query, hash) = parse_filters(&parsed)?;
    query.limit = 1;
    let (_, root) = locate_root(path);
    let none = || FacetError::run_not_found("no run matches");
    let root = root.ok_or_else(none)?;
    let store = open_store(&root, &ConfigOverrides::default())?;
    let row = store
        .history(&query)
        .map_err(FacetError::lattice)?
        .into_iter()
        .next()
        .ok_or_else(none)?;
    let run = run_entry(&store, &row, body_mode(&parsed), hash.as_deref())?;
    Ok(CommandOutput::new(
        format!("{}\n", row.id),
        json!({ "workspace": workspace_json(&store), "run": run }),
    ))
}

/// One human table row (columns follow [`HISTORY_HEADER`]).
fn history_line(row: &RunRow) -> String {
    format!(
        "{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
        row.id,
        format_utc(row.started_at),
        row.status
            .map_or_else(|| "ERR".to_owned(), |status| status.to_string()),
        row.duration_ms
            .map_or_else(|| "-".to_owned(), |ms| ms.to_string()),
        row.method,
        row.request_path,
        row.res_body.len.map_or_else(
            || "-".to_owned(),
            |len| human_size(usize::try_from(len).unwrap_or(usize::MAX)),
        ),
        row.actor,
    )
}

/// Which hash column `--hash` hit, computed here rather than in SQL so the
/// store stays column-agnostic. `null` only if the filter and the row
/// disagree, which the query prevents.
fn matched_hash(row: &RunRow, hash: &str) -> Value {
    if row.request_hash == hash {
        json!("request")
    } else if row.req_body.hash.as_deref() == Some(hash) {
        json!("requestBody")
    } else if row.res_body.hash.as_deref() == Some(hash) {
        json!("responseBody")
    } else {
        Value::Null
    }
}

pub(crate) fn blob(args: &[String]) -> Result<CommandOutput, FacetError> {
    let parsed = args::parse(args, &["--output"], &[])?;
    let (hash, path) = blob_target(parsed.positionals())?;
    let output = parsed.value("--output")?.map(PathBuf::from);
    let (_, root) = locate_root(path);
    let root = root.ok_or_else(|| FacetError::blob_not_found(hash))?;
    let store = open_store(&root, &ConfigOverrides::default())?;
    let blob = store
        .blob(hash)
        .map_err(FacetError::lattice)?
        .ok_or_else(|| FacetError::blob_not_found(hash))?;
    let (human, body) = blob_body(&blob, output.as_deref())?;
    Ok(CommandOutput::new(
        human,
        json!({
            "blob": {
                "hash": blob.hash,
                "sizeBytes": blob.len,
                "contentType": blob.content_type,
                "body": body,
            }
        }),
    ))
}

fn blob_target(positionals: &[String]) -> Result<(&str, Option<&str>), FacetError> {
    match positionals {
        [hash] => Ok((hash.as_str(), None)),
        [hash, path] => Ok((hash.as_str(), Some(path.as_str()))),
        _ => Err(FacetError::invalid_arguments(
            "blob requires <hash> and an optional <path>",
        )),
    }
}

fn blob_body(blob: &lattice::Blob, output: Option<&Path>) -> Result<(Vec<u8>, Value), FacetError> {
    if let Some(output) = output {
        fs::write(output, &blob.bytes).map_err(|error| FacetError::output(output, &error))?;
        let mut body = stored_body_json(None, None);
        json_ext::set(&mut body, "omitted", json!(false));
        json_ext::set(&mut body, "omissionReason", Value::Null);
        json_ext::set(&mut body, "outputPath", json!(output.to_string_lossy()));
        let human = format!("Blob {} written to {}\n", blob.hash, output.display()).into_bytes();
        Ok((human, body))
    } else {
        let mut body = if blob.bytes.len() > MAX_IN_MEMORY_RESPONSE_BYTES {
            stored_body_json(None, Some("too_large"))
        } else {
            stored_body_json(Some(&blob.bytes), None)
        };
        json_ext::set(&mut body, "outputPath", Value::Null);
        Ok((blob.bytes.clone(), body))
    }
}

pub(crate) fn gc(args: &[String]) -> Result<CommandOutput, FacetError> {
    let parsed = args::parse(args, &["--history-retention"], &["--yes"])?;
    let path = single_optional_path(parsed.positionals(), "gc")?;
    let overrides = overrides_from_parsed(&parsed)?;
    let apply = parsed.switch("--yes");
    let (_, root) = locate_root(path);
    let Some(root) = root else {
        return Ok(gc_no_store());
    };
    let store = open_store(&root, &overrides)?;
    let mode = if apply {
        lattice::GcMode::Apply
    } else {
        lattice::GcMode::DryRun
    };
    let report = store.gc(mode).map_err(FacetError::lattice)?;
    Ok(gc_output(&store, &report))
}

fn gc_no_store() -> CommandOutput {
    CommandOutput::new(
        "No Lattice store found; nothing to collect.\n",
        json!({
            "workspace": Value::Null,
            "applied": false,
            "retention": "unlimited",
            "runsExpired": 0,
            "orphans": [],
            "registryOrphans": 0,
            "bytesReclaimable": 0,
        }),
    )
}

fn gc_output(store: &WorkspaceStore, report: &lattice::GcReport) -> CommandOutput {
    let human = gc_human(report);
    CommandOutput::new(
        human,
        json!({
            "workspace": workspace_json(store),
            "applied": report.applied,
            "retention": report.retention.to_string(),
            "runsExpired": report.runs_expired,
            "orphans": report.orphans.iter().map(|(hash, len)| json!({
                "hash": hash,
                "sizeBytes": len,
            })).collect::<Vec<_>>(),
            "registryOrphans": report.registry_orphans,
            "bytesReclaimable": report.bytes_reclaimable,
        }),
    )
}

fn gc_human(report: &lattice::GcReport) -> String {
    let mut human = format!(
        "Retention: {}\nExpired runs: {}\nOrphaned blobs: {} ({})\n",
        report.retention,
        report.runs_expired,
        report.orphans.len(),
        human_u64(report.bytes_reclaimable),
    );
    for (hash, len) in &report.orphans {
        human.push_str(&format!("  {hash}\t{}\n", human_u64(*len)));
    }
    human.push_str(if report.applied {
        "Deleted.\n"
    } else {
        "Dry run; nothing deleted. Re-run with --yes to delete.\n"
    });
    human
}

fn human_u64(bytes: u64) -> String {
    human_size(usize::try_from(bytes).unwrap_or(usize::MAX))
}

fn single_optional_path<'a>(
    positionals: &'a [String],
    command: &str,
) -> Result<Option<&'a str>, FacetError> {
    match positionals {
        [] => Ok(None),
        [path] => Ok(Some(path.as_str())),
        _ => Err(FacetError::invalid_arguments(format!(
            "{command} accepts at most one <path>"
        ))),
    }
}

fn workspace_json(store: &WorkspaceStore) -> Value {
    json!({
        "id": store.workspace_id(),
        "path": store.root().to_string_lossy(),
    })
}

fn run_json(store: &WorkspaceStore, row: &RunRow, include: BodyMode) -> Result<Value, FacetError> {
    let request_body = body_json(row, &row.req_body, include, store, BodySide::Request)?;
    let response_body = body_json(row, &row.res_body, include, store, BodySide::Response)?;
    Ok(run_document(row, &request_body, &response_body))
}

fn run_document(row: &RunRow, request_body: &Value, response_body: &Value) -> Value {
    json!({
        "id": row.id,
        "startedAt": row.started_at,
        "durationMs": row.duration_ms,
        "requestPath": row.request_path,
        "requestHash": row.request_hash,
        "environment": row.environment,
        "method": row.method,
        "url": row.url,
        "status": row.status,
        "error": row.error,
        "actor": row.actor,
        "sessionId": row.session_id,
        "tags": parse_json_or(row.tags.as_deref(), &json!([])),
        "replayedFrom": row.replayed_from,
        "varNames": parse_json_or(row.var_names.as_deref(), &Value::Null),
        "request": {
            "headers": parse_json_or(row.req_headers.as_deref(), &Value::Null),
            "body": request_body,
        },
        "response": {
            "headers": parse_json_or(row.res_headers.as_deref(), &Value::Null),
            "contentType": row.res_content_type,
            "body": response_body,
        },
    })
}

fn body_json(
    row: &RunRow,
    body: &lattice::BodyRef,
    include: BodyMode,
    store: &WorkspaceStore,
    side: BodySide,
) -> Result<Value, FacetError> {
    let mut value = json!({
        "sizeBytes": body.len,
        "hash": body.hash,
        "retention": body.retention(),
    });
    if include == BodyMode::Include {
        let content = body_content(row, body, store, side)?;
        merge_body(&mut value, &content);
    }
    Ok(value)
}

fn body_content(
    row: &RunRow,
    body: &lattice::BodyRef,
    store: &WorkspaceStore,
    side: BodySide,
) -> Result<Value, FacetError> {
    match body.retention() {
        "blob" => Ok(stored_body_json(None, Some("blob"))),
        "inline" => {
            let bytes = match side {
                BodySide::Request => store.request_body(row),
                BodySide::Response => store.response_body(row),
            }
            .map_err(FacetError::lattice)?;
            Ok(stored_body_json(bytes.as_deref(), None))
        }
        _ => Ok(stored_body_json(None, None)),
    }
}

fn merge_body(target: &mut Value, content: &Value) {
    if let (Some(target), Some(source)) = (target.as_object_mut(), content.as_object()) {
        for (key, item) in source {
            target.insert(key.clone(), item.clone());
        }
    }
}

fn parse_json_or(source: Option<&str>, fallback: &Value) -> Value {
    source
        .and_then(|text| serde_json::from_str(text).ok())
        .unwrap_or_else(|| fallback.clone())
}

fn sql_output(store: &WorkspaceStore, result: &lattice::SqlResult) -> CommandOutput {
    let mut lines = vec![result.columns.join("\t")];
    let mut rows = Vec::with_capacity(result.rows.len());
    for row in &result.rows {
        lines.push(
            row.iter()
                .map(sql_value_human)
                .collect::<Vec<_>>()
                .join("\t"),
        );
        rows.push(Value::Array(row.iter().map(sql_value_json).collect()));
    }
    CommandOutput::new(
        format!("{}\n", lines.join("\n")),
        json!({
            "workspace": workspace_json(store),
            "columns": result.columns,
            "rows": rows,
            "redactedColumns": result.redacted_columns,
        }),
    )
}

fn sql_value_json(value: &SqlValue) -> Value {
    match value {
        SqlValue::Null => Value::Null,
        SqlValue::Integer(number) => json!(number),
        SqlValue::Real(number) => json!(number),
        SqlValue::Text(text) => json!(text),
        SqlValue::Blob(bytes) => json!({ "type": "blob", "sizeBytes": bytes.len() }),
    }
}

fn sql_value_human(value: &SqlValue) -> String {
    match value {
        SqlValue::Null => "NULL".to_owned(),
        SqlValue::Integer(number) => number.to_string(),
        SqlValue::Real(number) => number.to_string(),
        SqlValue::Text(text) => text.clone(),
        SqlValue::Blob(bytes) => format!("<blob {} bytes>", bytes.len()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ensure_eq<A: PartialEq<B> + std::fmt::Debug, B: std::fmt::Debug>(
        actual: &A,
        expected: &B,
        message: &str,
    ) {
        assert!(actual == expected, "{message}: {actual:?} != {expected:?}");
    }

    fn run_row() -> RunRow {
        RunRow {
            id: "id".to_owned(),
            started_at: 0,
            duration_ms: None,
            request_path: "items/0".to_owned(),
            request_hash: "reqhash".to_owned(),
            environment: None,
            method: "GET".to_owned(),
            url: "https://example.test".to_owned(),
            status: Some(200),
            error: None,
            req_headers: None,
            res_headers: None,
            req_body: lattice::BodyRef {
                len: None,
                hash: Some("reqbody".to_owned()),
                inline_present: false,
            },
            res_body: lattice::BodyRef {
                len: None,
                hash: Some("resbody".to_owned()),
                inline_present: false,
            },
            res_content_type: None,
            session_id: None,
            actor: "human".to_owned(),
            tags: None,
            replayed_from: None,
            var_names: None,
        }
    }

    #[test]
    fn matched_hash_names_every_source_or_null() {
        let row = run_row();
        ensure_eq(&matched_hash(&row, "reqhash"), &json!("request"), "request");
        ensure_eq(
            &matched_hash(&row, "reqbody"),
            &json!("requestBody"),
            "request body",
        );
        ensure_eq(
            &matched_hash(&row, "resbody"),
            &json!("responseBody"),
            "response body",
        );
        ensure_eq(&matched_hash(&row, "missing"), &Value::Null, "null");
    }

    #[test]
    fn blob_target_and_path_arity_errors() {
        let one = vec!["hash".to_owned()];
        ensure_eq(&blob_target(&one).ok(), &Some(("hash", None)), "one arg");
        let two = vec!["hash".to_owned(), "path".to_owned()];
        ensure_eq(
            &blob_target(&two).ok(),
            &Some(("hash", Some("path"))),
            "two args",
        );
        ensure_eq(&blob_target(&[]).is_err(), &true, "zero args error");
        ensure_eq(
            &single_optional_path(&["a".to_owned(), "b".to_owned()], "history").is_err(),
            &true,
            "path arity error",
        );
    }

    #[test]
    fn parse_filters_rejects_zero_limit_and_gc_without_store_is_stable() {
        let parsed = args::parse(&["--limit".to_owned(), "0".to_owned()], &["--limit"], &[])
            .unwrap_or_else(|_| args::Parsed::default());
        ensure_eq(
            &parse_filters(&parsed).is_err(),
            &true,
            "zero limit rejected",
        );
        let output = gc_no_store();
        ensure_eq(
            json_ext::field(&output.json, "retention"),
            &json!("unlimited"),
            "no store retention",
        );
        let _ = history_line(&run_row());
    }

    #[test]
    fn sql_values_cover_every_variant() -> Result<(), String> {
        let cases = [
            (SqlValue::Null, Value::Null, "NULL"),
            (SqlValue::Integer(7), json!(7), "7"),
            (SqlValue::Real(1.5), json!(1.5), "1.5"),
            (SqlValue::Text("x".to_owned()), json!("x"), "x"),
            (
                SqlValue::Blob(vec![1, 2]),
                json!({"type":"blob","sizeBytes":2}),
                "<blob 2 bytes>",
            ),
        ];
        for (value, expected_json, expected_human) in cases {
            ensure_eq(&sql_value_json(&value), &expected_json, "json variant");
            ensure_eq(&sql_value_human(&value), &expected_human, "human variant");
        }
        ensure_eq(
            &parse_json_or(Some("{\"a\":1}"), &Value::Null),
            &json!({"a":1}),
            "json parsed",
        );
        ensure_eq(
            &parse_json_or(Some("bad"), &Value::Null),
            &Value::Null,
            "bad",
        );
        ensure_eq(&parse_json_or(None, &json!([])), &json!([]), "missing");
        Ok(())
    }

    fn blob_from(bytes: Vec<u8>) -> lattice::Blob {
        let len = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
        lattice::Blob {
            hash: "abc".to_owned(),
            len,
            content_type: None,
            bytes,
        }
    }

    #[test]
    fn blob_body_handles_large_and_output_modes() -> Result<(), String> {
        let dir = tempfile::tempdir().map_err(|error| error.to_string())?;
        let out = dir.path().join("body.bin");
        let (human, body) =
            blob_body(&blob_from(b"hi".to_vec()), Some(&out)).map_err(|error| error.message)?;
        ensure_eq(&json_ext::field(&body, "omitted"), &false, "not omitted");
        ensure_eq(
            &String::from_utf8_lossy(&human).contains("written to"),
            &true,
            "written human",
        );
        ensure_eq(
            &std::fs::read(&out).map_err(|error| error.to_string())?,
            &b"hi".to_vec(),
            "file bytes",
        );
        let large = blob_from(vec![b'a'; MAX_IN_MEMORY_RESPONSE_BYTES + 1]);
        let (_, body) = blob_body(&large, None).map_err(|error| error.message)?;
        ensure_eq(
            &json_ext::field(&body, "omissionReason"),
            &"too_large",
            "too large",
        );
        let (_, body) =
            blob_body(&blob_from(b"x".to_vec()), None).map_err(|error| error.message)?;
        ensure_eq(&json_ext::field(&body, "content"), &"x", "inline content");
        Ok(())
    }

    #[test]
    fn blob_body_at_the_inline_limit_stays_inline() -> Result<(), String> {
        let blob = blob_from(vec![b'a'; MAX_IN_MEMORY_RESPONSE_BYTES]);
        let (_, body) = blob_body(&blob, None).map_err(|error| error.message)?;
        ensure_eq(json_ext::field(&body, "omitted"), &false, "limit inclusive");
        ensure_eq(
            json_ext::field(&body, "omissionReason"),
            &Value::Null,
            "no omission",
        );
        Ok(())
    }
}
