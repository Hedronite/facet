//! `facet diff <a> <b> [<path>]`: hash-first comparison of two recorded runs.
//! Exit 0 when equal, 1 when different (assertion family), 4 when a run is
//! missing, 9 when there is no store.

use facet_record::{
    BodyDiff, DiffText, RunDiff, compare, diff_request_bodies, diff_response_bodies,
};
use lattice::{RunRow, WorkspaceStore};
use serde_json::{Value, json};

use crate::{
    ASSERTION_EXIT_CODE, CommandOutput, FacetError, args, text,
    workspace::{ConfigOverrides, locate_root, open_store},
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Change {
    Equal,
    Differs,
}

fn diff_text_mode(parsed: &args::Parsed) -> DiffText {
    if parsed.switch("--bodies") {
        DiffText::Include
    } else {
        DiffText::Omit
    }
}

pub(crate) fn diff(args: &[String]) -> Result<CommandOutput, FacetError> {
    let parsed = args::parse(args, &[], &["--bodies"])?;
    let (id_a, id_b, path) = diff_target(parsed.positionals())?;
    let diff_text = diff_text_mode(&parsed);
    let (start, root) = locate_root(path);
    let root = root.ok_or_else(|| FacetError::lattice_not_found(&start))?;
    let store = open_store(&root, &ConfigOverrides::default())?;
    let row_a = store.run(id_a).map_err(FacetError::lattice)?;
    let row_b = store.run(id_b).map_err(FacetError::lattice)?;
    let (Some(a), Some(b)) = (&row_a, &row_b) else {
        return Err(missing_runs(id_a, id_b, &row_a, &row_b));
    };
    let meta = compare(a, b);
    let request_body = diff_request_bodies(a, b);
    let response_body =
        diff_response_bodies(&store, a, b, diff_text).map_err(FacetError::lattice)?;
    let equal = meta.metadata_equal && request_body.equal && response_body.equal;
    let human = diff_human(a, b, &meta, &request_body, &response_body);
    let summary = DiffSummary {
        store: &store,
        a,
        b,
        meta: &meta,
        request_body: &request_body,
        response_body: &response_body,
        equal,
    };
    let json = diff_json(&summary);
    let output = CommandOutput::new(human, json);
    Ok(if equal {
        output
    } else {
        output.with_exit_code(ASSERTION_EXIT_CODE)
    })
}

fn diff_target(positionals: &[String]) -> Result<(&str, &str, Option<&str>), FacetError> {
    match positionals {
        [a, b] => Ok((a.as_str(), b.as_str(), None)),
        [a, b, path] => Ok((a.as_str(), b.as_str(), Some(path.as_str()))),
        _ => Err(FacetError::invalid_arguments(
            "diff requires <idA> <idB> and an optional <path>",
        )),
    }
}

fn missing_runs(
    id_a: &str,
    id_b: &str,
    row_a: &Option<RunRow>,
    row_b: &Option<RunRow>,
) -> FacetError {
    let missing: Vec<&str> = [(id_a, row_a.is_none()), (id_b, row_b.is_none())]
        .into_iter()
        .filter(|(_, missing)| *missing)
        .map(|(id, _)| id)
        .collect();
    FacetError::runs_not_found(&missing)
}

fn diff_human(
    a: &RunRow,
    b: &RunRow,
    meta: &RunDiff,
    request_body: &BodyDiff,
    response_body: &BodyDiff,
) -> String {
    let mut human = metadata_section(meta);
    let hash_change = if meta.request_hash_equal {
        Change::Equal
    } else {
        Change::Differs
    };
    human.push_str(&hash_line(hash_change, &a.request_hash, &b.request_hash));
    human.push_str(&body_sections(request_body, response_body));
    if let Some(text) = &response_body.text {
        human.push_str(text);
    }
    human
}

fn body_sections(request_body: &BodyDiff, response_body: &BodyDiff) -> String {
    let request_change = if request_body.equal {
        Change::Equal
    } else {
        Change::Differs
    };
    let response_change = if response_body.equal {
        Change::Equal
    } else {
        Change::Differs
    };
    format!(
        "request body: {}\nresponse body: {}\n",
        body_line(
            request_change,
            request_body.a.hash.as_deref(),
            request_body.b.hash.as_deref()
        ),
        body_line(
            response_change,
            response_body.a.hash.as_deref(),
            response_body.b.hash.as_deref()
        )
    )
}

fn metadata_section(meta: &RunDiff) -> String {
    if meta.changes.is_empty() {
        return "no metadata changes\n".to_owned();
    }
    let mut human = "FIELD\tA\tB\n".to_owned();
    for change in &meta.changes {
        human.push_str(&format!(
            "{}\t{}\t{}\n",
            change.field,
            compact(&change.a),
            compact(&change.b)
        ));
    }
    human
}

fn hash_line(change: Change, a: &str, b: &str) -> String {
    match change {
        Change::Equal => format!("request hash: equal ({})\n", short(a)),
        Change::Differs => format!("request hash: differs ({} → {})\n", short(a), short(b)),
    }
}

#[derive(Clone, Copy)]
struct DiffSummary<'a> {
    store: &'a WorkspaceStore,
    a: &'a RunRow,
    b: &'a RunRow,
    meta: &'a RunDiff,
    request_body: &'a BodyDiff,
    response_body: &'a BodyDiff,
    equal: bool,
}

fn diff_json(summary: &DiffSummary<'_>) -> Value {
    let DiffSummary {
        store,
        a,
        b,
        meta,
        request_body,
        response_body,
        equal,
    } = *summary;
    json!({
        "workspace": { "id": store.workspace_id(), "path": store.root().to_string_lossy() },
        "a": stamp(a),
        "b": stamp(b),
        "equal": equal,
        "changes": meta.changes.iter().map(|change| json!({
            "field": change.field,
            "a": change.a,
            "b": change.b,
        })).collect::<Vec<_>>(),
        "request": {
            "hash": { "a": a.request_hash, "b": b.request_hash, "equal": meta.request_hash_equal },
            "body": request_body.json(),
        },
        "response": {
            "body": response_body.json(),
        },
    })
}

fn stamp(row: &RunRow) -> Value {
    json!({ "id": row.id, "startedAt": row.started_at, "status": row.status })
}

fn short(hash: &str) -> String {
    text::short_hash(hash)
}

fn body_line(change: Change, a: Option<&str>, b: Option<&str>) -> String {
    let show = |hash: Option<&str>| hash.map_or_else(|| "none".to_owned(), short);
    match change {
        Change::Equal => format!("equal ({})", show(a)),
        Change::Differs => format!("differs ({} → {})", show(a), show(b)),
    }
}

fn compact(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Null => "-".to_owned(),
        other => other.to_string(),
    }
}
