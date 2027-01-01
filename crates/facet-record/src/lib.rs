//! Shared run-recording path for the Facet adapters (`facet` CLI and
//! `facet-tui`). Builds the Lattice row from a resolved request and its HTTP
//! outcome, redacts secrets, places bodies by threshold, and indexes the run
//! in the machine store. It lives here so that no frontend owns the logic
//! (Probe's invariant: business logic never in an adapter).

#![forbid(unsafe_code)]

pub mod child;
mod diff;
pub mod file_root;
mod github;
mod hydrate;
mod policy;
pub mod redact;
mod transport;

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

pub use child::{ChildError, Program};
pub use diff::{
    BodyDiff, BodySide, DiffText, FieldChange, PROVENANCE_FIELDS, RunDiff, compare,
    diff_request_bodies, diff_response_bodies, unified_diff,
};
pub use github::{GitHubTokenError, add_github_token, api_fallback, auth_token_for};
pub use hydrate::{HydrateError, Hydration, overlay_secrets};
pub use policy::{PolicyError, RecordPolicy, record_policy};
pub use redact::Redactor;
pub use transport::{http_engine_from_env, http_engine_from_kubeconfig, kube_api_base_from_env};
pub use zeroize::Zeroizing;

use lattice::{
    BodyInput, LatticeConfig, LatticeError, MachineStore, NewRun, Retention, RunRow,
    WorkspaceStore, now_ms, sha256_hex,
};
use probe_core::{Body, FormField, Header, HttpRequest, RequestBody};
use probe_http::{HttpError, HttpResponse, ResponseHeader};
use serde_json::{Value, json};

/// Header names whose values are never written to Lattice.
const SENSITIVE_HEADERS: &[&str] = &[
    "authorization",
    "proxy-authorization",
    "cookie",
    "set-cookie",
    "x-api-key",
    "x-auth-token",
    "api-key",
    "x-amz-security-token",
];
const REDACTED: &str = "<redacted>";

/// Flag-level overrides applied over the file-based Lattice configuration.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ConfigOverrides {
    /// `--inline-body-max`.
    pub inline_body_max: Option<u64>,
    /// `--history-retention`.
    pub history_retention: Option<Retention>,
}

impl ConfigOverrides {
    /// Applies the overrides to a loaded configuration.
    pub fn apply(&self, config: &mut LatticeConfig) {
        if let Some(value) = self.inline_body_max {
            config.inline_body_max = value;
        }
        if let Some(value) = self.history_retention {
            config.history_retention = value;
        }
    }
}

/// Loads configuration for `root` (machine file, then workspace file, then
/// overrides) and opens or creates its workspace store.
///
/// # Errors
///
/// Returns [`LatticeError`] when configuration loading or opening the store
/// fails.
pub fn open_store(
    root: &Path,
    overrides: &ConfigOverrides,
) -> Result<WorkspaceStore, LatticeError> {
    let mut config = LatticeConfig::load(root)?;
    overrides.apply(&mut config);
    WorkspaceStore::open(root, config)
}

/// `FACET_NO_RECORD` is set to something other than empty or `0`.
#[must_use]
pub fn recording_disabled() -> bool {
    std::env::var_os("FACET_NO_RECORD").is_some_and(|value| !value.is_empty() && value != "0")
}

/// `FACET_ACTOR`, or `human`.
#[must_use]
pub fn actor_from_env() -> String {
    std::env::var("FACET_ACTOR")
        .ok()
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "human".to_owned())
}

/// `FACET_SESSION`, when set and non-empty.
#[must_use]
pub fn session_from_env() -> Option<String> {
    std::env::var("FACET_SESSION")
        .ok()
        .filter(|value| !value.is_empty())
}

/// What happened to the Lattice write for this run.
#[derive(Debug)]
#[non_exhaustive]
pub enum Recording {
    /// The run row landed in the workspace store.
    Recorded {
        /// The recorded row (boxed to keep enum size compact).
        run: Box<RunRow>,
        /// Workspace ULID the row belongs to.
        workspace_id: String,
        /// Outcome of writing the best-effort machine-store pointer row.
        indexed: Result<(), LatticeError>,
        /// Whether the run's session was minted in the machine store.
        session_created: bool,
    },
    /// Recording was not attempted (`disabled`, `stdin_workspace`,
    /// `facet_policy`).
    Skipped(&'static str),
    /// Recording was attempted and failed; the run itself still happened.
    Failed(String),
}

impl Recording {
    /// Machine-readable summary (the `lattice` field of `request run --json`).
    #[must_use]
    pub fn json(&self) -> Value {
        match self {
            Self::Recorded {
                run,
                workspace_id,
                indexed,
                ..
            } => json!({
                "recorded": true,
                "runId": run.id,
                "workspaceId": workspace_id,
                "indexed": indexed.is_ok(),
                "requestHash": run.request_hash,
                "responseBody": {
                    "sizeBytes": run.res_body.len,
                    "hash": run.res_body.hash,
                    "retention": run.res_body.retention(),
                },
            }),
            Self::Skipped(reason) => json!({ "recorded": false, "reason": reason }),
            Self::Failed(message) => json!({
                "recorded": false,
                "reason": "error",
                "message": message,
            }),
        }
    }

    /// One-line human summary.
    #[must_use]
    pub fn human(&self) -> String {
        match self {
            Self::Recorded {
                run, workspace_id, ..
            } => format!("run {} recorded (workspace {workspace_id})", run.id),
            Self::Skipped(reason) => format!("not recorded ({reason})"),
            Self::Failed(message) => format!("not recorded ({message})"),
        }
    }

    /// Stderr-worthy warning, if any.
    #[must_use]
    pub fn warning(&self) -> Option<String> {
        match self {
            Self::Recorded {
                indexed: Err(error),
                ..
            } => Some(format!(
                "run recorded but not indexed in the machine store: {error}"
            )),
            Self::Failed(message) => Some(format!("run not recorded in Lattice: {message}")),
            _ => None,
        }
    }
}

/// Everything needed to record one executed request.
#[derive(Clone, Copy, Debug)]
pub struct RecordRequest<'a> {
    /// Workspace root (the directory beside the collection).
    pub root: Option<&'a Path>,
    /// CLI-level configuration overrides.
    pub overrides: &'a ConfigOverrides,
    /// Repository selector of the request.
    pub selector: &'a str,
    /// Environment name used to resolve the request.
    pub environment: Option<&'a str>,
    /// The resolved request as executed.
    pub request: &'a HttpRequest,
    /// Unix milliseconds when execution started.
    pub started_at: i64,
    /// Wall-clock duration of the execution.
    pub elapsed_ms: i64,
    /// The HTTP outcome.
    pub result: &'a Result<HttpResponse, HttpError>,
    /// File the response body was streamed to, if any.
    pub output: Option<&'a Path>,
    /// Tags to store with the run.
    pub tags: &'a [String],
    /// `human` or an agent name.
    pub actor: &'a str,
    /// Machine-store session id.
    pub session: Option<&'a str>,
    /// `runs.id` this run replays (`facet replay`), if any.
    pub replayed_from: Option<&'a str>,
    /// Names of the `--var` overrides used at resolve time.
    pub var_names: &'a [String],
    /// Secret values to scrub from stored text and request-body bytes.
    pub redact: &'a [Zeroizing<String>],
    /// The Facet-owned `facet:` policy of this request.
    pub policy: RecordPolicy,
}

/// Records one run in the workspace store beside the collection, then
/// indexes it in the machine store (best effort).
#[must_use]
pub fn record(req: &RecordRequest<'_>) -> Recording {
    if !req.policy.allows_record() {
        return Recording::Skipped("facet_policy");
    }
    let Some(root) = req.root else {
        return Recording::Skipped("stdin_workspace");
    };
    let root = workspace_root(root);
    match write_record(&root, req) {
        Ok(recording) => recording,
        Err(error) => Recording::Failed(error.to_string()),
    }
}

/// Resolves a collection-file workspace source to its parent directory.
fn workspace_root(root: &Path) -> PathBuf {
    if !root.is_file() {
        return root.to_path_buf();
    }
    root.parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
        .to_path_buf()
}

fn write_record(root: &Path, req: &RecordRequest<'_>) -> Result<Recording, LatticeError> {
    let store = open_store(root, req.overrides)?;
    let prepared = prepare_record(root, req);
    let run = store.record_run(&prepared.as_new_run(req))?;
    let (indexed, session_created) = index_run(&store, &run);
    Ok(Recording::Recorded {
        run: Box::new(run),
        workspace_id: store.workspace_id().to_owned(),
        indexed,
        session_created,
    })
}

struct PreparedRecord {
    request_hash: String,
    req_headers: String,
    error_text: Option<String>,
    res_headers: Option<String>,
    content_type: Option<String>,
    tags_json: Option<String>,
    redacted_url: String,
    var_names_json: String,
    stored_body: Option<Vec<u8>>,
}

impl PreparedRecord {
    fn as_new_run<'a>(&'a self, req: &'a RecordRequest<'_>) -> NewRun<'a> {
        let req_body = self
            .stored_body
            .as_deref()
            .map_or(BodyInput::None, BodyInput::Bytes);
        NewRun {
            started_at: req.started_at,
            duration_ms: Some(req.elapsed_ms),
            request_path: req.selector,
            request_hash: &self.request_hash,
            environment: req.environment,
            method: req.request.method.as_deref().unwrap_or(""),
            url: &self.redacted_url,
            status: req.result.as_ref().ok().map(|r| i64::from(r.status)),
            error: self.error_text.as_deref(),
            req_headers: Some(&self.req_headers),
            res_headers: self.res_headers.as_deref(),
            req_body,
            res_body: classify_res_body(req.result, req.output),
            res_content_type: self.content_type.as_deref(),
            session_id: req.session,
            actor: req.actor,
            tags: self.tags_json.as_deref(),
            replayed_from: req.replayed_from,
            var_names: Some(&self.var_names_json),
        }
    }
}

fn prepare_record(root: &Path, req: &RecordRequest<'_>) -> PreparedRecord {
    let raw_body = request_body_bytes(req.request);
    let redactor = Redactor::new(req.redact.iter().map(|value| value.as_str().to_owned()));
    let error_text = req
        .result
        .as_ref()
        .err()
        .map(|error| redactor.text(&error.to_string()).into_owned());
    let res_headers = req
        .result
        .as_ref()
        .ok()
        .map(|response| response_headers_json(&response.headers, &redactor).to_string());
    let stored_body = raw_body
        .as_deref()
        .map(|bytes| redactor.bytes(bytes).into_owned());
    PreparedRecord {
        request_hash: request_hash(req.request, raw_body.as_deref()),
        req_headers: request_headers_json(&req.request.headers, &redactor).to_string(),
        error_text,
        res_headers,
        content_type: extract_content_type(req.result),
        tags_json: collect_tags_json(root, req.tags),
        redacted_url: redactor.url(req.request.url.as_deref().unwrap_or("")),
        var_names_json: json!(req.var_names).to_string(),
        stored_body,
    }
}

fn extract_content_type(result: &Result<HttpResponse, HttpError>) -> Option<String> {
    result.as_ref().ok().and_then(|response| {
        response
            .headers
            .iter()
            .find(|header| header.name.eq_ignore_ascii_case("content-type"))
            .map(|header| header.value.clone())
    })
}

fn collect_tags_json(root: &Path, tags: &[String]) -> Option<String> {
    let mut all_tags = tags.to_vec();
    if let Some(tag) = git_tag(root)
        && !all_tags.contains(&tag)
    {
        all_tags.push(tag);
    }
    (!all_tags.is_empty()).then(|| json!(all_tags).to_string())
}

fn classify_res_body<'a>(
    result: &'a Result<HttpResponse, HttpError>,
    output: Option<&'a Path>,
) -> BodyInput<'a> {
    let Ok(response) = result else {
        return BodyInput::None;
    };
    if let Some(output) = output {
        BodyInput::File(output)
    } else if response.body_complete {
        BodyInput::Bytes(&response.body)
    } else if let Some(file) = &response.body_file {
        BodyInput::File(file.path())
    } else {
        BodyInput::Unretained {
            len: response.size as u64,
        }
    }
}

fn index_run(store: &WorkspaceStore, run: &RunRow) -> (Result<(), LatticeError>, bool) {
    let machine = match MachineStore::open(store.config()) {
        Ok(machine) => machine,
        Err(error) => return (Err(error), false),
    };
    if let Err(error) = machine.touch_workspace(store.workspace_id(), store.root(), None, now_ms())
    {
        return (Err(error), false);
    }
    let session_created = run
        .session_id
        .as_deref()
        .and_then(|id| machine.ensure_session(id, &run.actor, now_ms()).ok())
        .unwrap_or(false);
    let indexed = machine.index_run(run, store.workspace_id());
    (indexed, session_created)
}

fn request_body_bytes(request: &HttpRequest) -> Option<Vec<u8>> {
    match request.body.as_ref()? {
        RequestBody::Single(body) => single_body_bytes(body),
        RequestBody::Variants(variants) => variants
            .iter()
            .find(|variant| variant.selected)
            .and_then(|variant| single_body_bytes(&variant.body)),
        _ => None,
    }
}

fn single_body_bytes(body: &Body) -> Option<Vec<u8>> {
    match body {
        Body::Raw(raw) => Some(raw.data.clone().into_bytes()),
        Body::FormUrlEncoded(fields) => Some(form_encode(fields).into_bytes()),
        _ => None,
    }
}

fn form_encode(fields: &[FormField]) -> String {
    fields
        .iter()
        .filter(|field| !field.disabled)
        .map(|field| format!("{}={}", url_encode(&field.name), url_encode(&field.value)))
        .collect::<Vec<_>>()
        .join("&")
}

fn url_encode(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(char::from(byte));
            }
            b' ' => out.push('+'),
            other => out.push_str(&format!("%{other:02X}")),
        }
    }
    out
}

/// What `--dry-run` shows: the resolved request as it would be sent, with
/// the same redactions Lattice applies.
#[must_use]
pub fn request_preview_json(request: &HttpRequest, redact: &[Zeroizing<String>]) -> Value {
    let redactor = Redactor::new(redact.iter().map(|value| value.as_str().to_owned()));
    let body = request_body_bytes(request);
    let headers: Value =
        serde_json::from_str(&request_headers_json(&request.headers, &redactor).to_string())
            .unwrap_or(Value::Null);
    let query: Vec<Value> = request
        .query_parameters
        .iter()
        .map(|parameter| {
            json!({
                "disabled": parameter.disabled,
                "name": parameter.name,
                "value": redactor.text(&parameter.value),
            })
        })
        .collect();
    json!({
        "method": request.method,
        "url": redactor.url(request.url.as_deref().unwrap_or("")),
        "query": query,
        "headers": headers,
        "body": preview_body_json(body.as_deref(), &redactor),
        "requestHash": request_hash(request, body.as_deref()),
    })
}

fn preview_body_json(body: Option<&[u8]>, redactor: &Redactor) -> Value {
    const MAX_PREVIEW_BODY: usize = 64 * 1024;
    let Some(bytes) = body else {
        return json!({ "content": Value::Null, "sizeBytes": Value::Null, "omitted": false, "omissionReason": Value::Null });
    };
    if bytes.len() > MAX_PREVIEW_BODY {
        return json!({ "content": Value::Null, "sizeBytes": bytes.len(), "omitted": true, "omissionReason": "too_large" });
    }
    match std::str::from_utf8(bytes) {
        Ok(text) => {
            json!({ "content": redactor.text(text), "sizeBytes": bytes.len(), "omitted": false, "omissionReason": Value::Null })
        }
        Err(_) => {
            json!({ "content": Value::Null, "sizeBytes": bytes.len(), "omitted": true, "omissionReason": "binary" })
        }
    }
}

/// The `request_hash` Lattice would store for `request` as resolved now.
#[must_use]
pub fn request_hash_of(request: &HttpRequest) -> String {
    let body = request_body_bytes(request);
    request_hash(request, body.as_deref())
}

fn request_hash(request: &HttpRequest, body: Option<&[u8]>) -> String {
    let canonical = json!({
        "auth": request.authentication.as_ref().map(|auth| auth.kind.as_str()),
        "body": body.map(sha256_hex),
        "headers": request.headers.iter().map(|h| json!([h.name, h.value, h.disabled])).collect::<Vec<_>>(),
        "method": request.method,
        "path": request.path_parameters.iter().map(|p| json!([p.name, p.value, p.disabled])).collect::<Vec<_>>(),
        "query": request.query_parameters.iter().map(|p| json!([p.name, p.value, p.disabled])).collect::<Vec<_>>(),
        "url": request.url,
    });
    sha256_hex(canonical.to_string().as_bytes())
}

fn request_headers_json(headers: &[Header], redactor: &Redactor) -> Value {
    Value::Array(
        headers
            .iter()
            .map(|header| {
                json!({
                    "disabled": header.disabled,
                    "name": redactor.text(&header.name),
                    "value": redactor.header(&header.name, &header.value),
                })
            })
            .collect(),
    )
}

fn response_headers_json(headers: &[ResponseHeader], redactor: &Redactor) -> Value {
    Value::Array(
        headers
            .iter()
            .map(|header| {
                json!({
                    "name": redactor.text(&header.name),
                    "value": redactor.header(&header.name, &header.value),
                })
            })
            .collect(),
    )
}

/// Prefixes of tags Facet writes itself (`git:<sha>[-dirty]`, `expect:fail`).
pub const AUTO_TAG_PREFIXES: &[&str] = &["git:", "expect:"];

/// Whether `tag` is one Facet wrote itself.
#[must_use]
pub fn is_auto_tag(tag: &str) -> bool {
    AUTO_TAG_PREFIXES
        .iter()
        .any(|prefix| tag.starts_with(prefix))
}

/// `git:<sha>` or `git:<sha>-dirty` for the repository containing `dir`.
#[must_use]
pub fn git_tag(dir: &Path) -> Option<String> {
    let git = |args: &[&str]| {
        let mut argv: Vec<&OsStr> = vec![OsStr::new("-C"), dir.as_os_str()];
        argv.extend(args.iter().map(OsStr::new));
        child::output(Program::Git, argv)
            .ok()?
            .filter(|output| output.status.success())
            .map(|output| String::from_utf8_lossy(&output.stdout).into_owned())
    };
    let sha = git(&["rev-parse", "HEAD"])?;
    let sha = sha.trim();
    if sha.len() != 40 || !sha.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    let dirty = !git(&["status", "--porcelain", "--untracked-files=no"])?
        .trim()
        .is_empty();
    Some(if dirty {
        format!("git:{sha}-dirty")
    } else {
        format!("git:{sha}")
    })
}

/// Shortest secret value that is scrubbed from stored text.
pub const MIN_REDACT_LEN: usize = 4;

/// Replaces every occurrence of each known secret value, and of its
/// URL-encoded forms, with `<redacted>`.
#[must_use]
pub fn scrub(text: &str, secrets: &[String]) -> String {
    Redactor::new(secrets.iter().cloned())
        .text(text)
        .into_owned()
}

#[cfg(test)]
mod tests {
    use probe_core::{Body, FormField, Header, HttpRequest, RawBody, RawBodyKind, RequestBody};
    use probe_http::HttpResponse;
    use std::time::Duration;

    use super::{
        ConfigOverrides, RecordPolicy, RecordRequest, Recording, form_encode, record,
        redact::Redactor, request_body_bytes, request_hash, request_headers_json,
        request_preview_json, scrub, url_encode,
    };
    use crate::Zeroizing;
    use lattice::sha256_hex;

    fn request(url: &str) -> HttpRequest {
        HttpRequest {
            method: Some("GET".to_owned()),
            url: Some(url.to_owned()),
            headers: vec![
                Header {
                    name: "Authorization".to_owned(),
                    value: "Bearer secret".to_owned(),
                    disabled: false,
                },
                Header {
                    name: "Accept".to_owned(),
                    value: "application/json".to_owned(),
                    disabled: false,
                },
            ],
            ..HttpRequest::default()
        }
    }

    fn ok_response() -> HttpResponse {
        HttpResponse {
            status: 200,
            reason: "OK".to_owned(),
            url: "https://api.example.test/call".to_owned(),
            duration: Duration::ZERO,
            size: 2,
            headers: vec![],
            body: b"{}".to_vec(),
            body_complete: true,
            body_file: None,
            body_retention_error: None,
        }
    }

    fn header_val(headers: &serde_json::Value, idx: usize) -> Option<&str> {
        headers
            .get(idx)
            .and_then(|h| h.get("value"))
            .and_then(serde_json::Value::as_str)
    }

    fn run_recorded(
        request: &HttpRequest,
        secrets: &[String],
    ) -> Option<(Box<lattice::RunRow>, tempfile::TempDir)> {
        let store = tempfile::tempdir().ok()?;
        let outcome = Ok(ok_response());
        let redact: Vec<Zeroizing<String>> = secrets.iter().cloned().map(Zeroizing::new).collect();
        let recording = record(&RecordRequest {
            root: Some(store.path()),
            overrides: &ConfigOverrides::default(),
            selector: "items/0",
            environment: None,
            request,
            started_at: 0,
            elapsed_ms: 1,
            result: &outcome,
            output: None,
            tags: &[],
            actor: "human",
            session: Some("sess-1"),
            replayed_from: None,
            var_names: &[],
            redact: &redact,
            policy: RecordPolicy::Allowed,
        });
        match recording {
            Recording::Recorded { run, .. } => Some((run, store)),
            other => {
                assert!(
                    matches!(other, Recording::Recorded { .. }),
                    "got {}",
                    other.json()
                );
                None
            }
        }
    }

    #[test]
    fn redacts_headers_urls_and_encodes_forms() {
        let headers = request_headers_json(&request("http://x/").headers, &Redactor::default());
        assert_eq!(header_val(&headers, 0), Some("<redacted>"));
        assert_eq!(header_val(&headers, 1), Some("application/json"));
        let r = Redactor::default();
        assert_eq!(
            r.url("https://user:pw@api.example.com/v1?x=1"),
            "https://<redacted>@api.example.com/v1?x=1"
        );
        assert_eq!(url_encode("a b&c"), "a+b%26c");
        let fields = vec![
            FormField {
                name: "q".to_owned(),
                value: "x y".to_owned(),
                disabled: false,
            },
            FormField {
                name: "skip".to_owned(),
                value: "me".to_owned(),
                disabled: true,
            },
        ];
        assert_eq!(form_encode(&fields), "q=x+y");
        assert_eq!(
            scrub(
                "http://x/?t=hunter2&u=ab",
                &["hunter2".to_owned(), "ab".to_owned()]
            ),
            "http://x/?t=<redacted>&u=ab"
        );
    }

    #[test]
    fn hash_tags_and_preview_cover_core_paths() {
        let first = request_hash(&request("http://a/"), Some(b"body"));
        assert_eq!(first, request_hash(&request("http://a/"), Some(b"body")));
        assert_ne!(first, request_hash(&request("http://b/"), Some(b"body")));
        assert!(super::is_auto_tag("git:0123abcd") && !super::is_auto_tag("smoke"));
        let preview = request_preview_json(&request("https://u:p@api.test/v1"), &[]);
        assert_eq!(
            preview.get("url").and_then(|v| v.as_str()),
            Some("https://<redacted>@api.test/v1")
        );
        assert_eq!(
            super::git_tag(
                tempfile::tempdir()
                    .ok()
                    .as_ref()
                    .map_or_else(|| std::path::Path::new("."), tempfile::TempDir::path)
            ),
            None
        );
    }

    #[test]
    fn raw_and_form_blobs_are_scrubbed_while_request_hash_keeps_raw() {
        let secret = "g4-body-canary-secret".to_owned();
        let req = HttpRequest {
            method: Some("POST".to_owned()),
            url: Some("https://api.example.test/call".to_owned()),
            body: Some(RequestBody::Single(Body::Raw(RawBody {
                kind: RawBodyKind::Text,
                data: format!("password={secret}\n"),
            }))),
            ..HttpRequest::default()
        };
        let Some((row, store)) = run_recorded(&req, std::slice::from_ref(&secret)) else {
            return;
        };
        let raw = request_body_bytes(&req).unwrap_or_default();
        assert_eq!(row.request_hash, request_hash(&req, Some(&raw)));
        let scrubbed = Redactor::new(vec![secret]).bytes(&raw).into_owned();
        assert_eq!(
            row.req_body.hash.as_deref(),
            Some(sha256_hex(&scrubbed).as_str())
        );
        let blob_path = store
            .path()
            .join(".facet/blobs")
            .join(row.req_body.hash.unwrap_or_default());
        assert_eq!(
            std::fs::read(blob_path).ok().as_deref(),
            Some(scrubbed.as_slice())
        );
    }

    #[test]
    fn recording_failed_and_unindexed_warnings_format_cleanly() {
        let failed = Recording::Failed("disk full".to_owned());
        assert_eq!(
            failed
                .json()
                .get("reason")
                .and_then(serde_json::Value::as_str),
            Some("error")
        );
        assert_eq!(failed.human(), "not recorded (disk full)");
        assert!(failed.warning().is_some_and(|w| w.contains("disk full")));
        let ok = ok_response();
        let ok_res = Ok(ok.clone());
        let bytes = super::classify_res_body(&ok_res, None);
        assert!(matches!(bytes, super::BodyInput::Bytes(_)));
        let path = std::path::Path::new("out.bin");
        assert!(matches!(
            super::classify_res_body(&Ok(ok.clone()), Some(path)),
            super::BodyInput::File(_)
        ));
        let mut unretained = ok;
        unretained.body_complete = false;
        assert!(matches!(
            super::classify_res_body(&Ok(unretained), None),
            super::BodyInput::Unretained { .. }
        ));
    }

    #[test]
    fn preview_body_marks_too_large_and_binary() {
        let redactor = Redactor::default();
        let big = vec![b'x'; 64 * 1024 + 1];
        let big_json = super::preview_body_json(Some(&big), &redactor);
        assert_eq!(
            big_json
                .get("omissionReason")
                .and_then(serde_json::Value::as_str),
            Some("too_large")
        );
        let bin = super::preview_body_json(Some(&[0xff, 0xfe]), &redactor);
        assert_eq!(
            bin.get("omissionReason")
                .and_then(serde_json::Value::as_str),
            Some("binary")
        );
    }

    #[test]
    fn recording_warning_tags_content_type_and_preview_boundaries() {
        let mut ok = ok_response();
        ok.headers.push(probe_http::ResponseHeader {
            name: "Content-Type".to_owned(),
            value: "application/json".to_owned(),
        });
        assert_eq!(
            super::extract_content_type(&Ok(ok)).as_deref(),
            Some("application/json")
        );
        let empty = tempfile::tempdir().ok();
        let tags = super::collect_tags_json(
            empty
                .as_ref()
                .map_or(std::path::Path::new("."), tempfile::TempDir::path),
            &["smoke".to_owned()],
        );
        assert_eq!(tags.as_deref(), Some("[\"smoke\"]"));
        if let Some((row, _dir)) = run_recorded(&request("https://api.example.test/call"), &[]) {
            let unindexed = Recording::Recorded {
                run: row,
                workspace_id: "ws".to_owned(),
                indexed: Err(lattice::LatticeError::Query("boom".to_owned())),
                session_created: false,
            };
            assert!(unindexed.warning().is_some_and(|w| w.contains("boom")));
        }
        let exact = vec![b'x'; 64 * 1024];
        assert_eq!(
            super::preview_body_json(Some(&exact), &Redactor::default())
                .get("omitted")
                .and_then(serde_json::Value::as_bool),
            Some(false)
        );
        let over = vec![b'x'; 64 * 1024 + 1];
        assert_eq!(
            super::preview_body_json(Some(&over), &Redactor::default())
                .get("omissionReason")
                .and_then(serde_json::Value::as_str),
            Some("too_large")
        );
    }

    #[test]
    fn index_run_writes_machine_store_and_tracks_session_creation() {
        if std::env::var_os("FACET_LIB_SUBPROC").is_some() {
            let Ok(tmp) = tempfile::tempdir() else {
                return;
            };
            let req = request("https://api.example.test/call");
            let Some((row, ws_dir)) = run_recorded(&req, &[]) else {
                return;
            };
            let Ok(store) =
                lattice::WorkspaceStore::open(ws_dir.path(), lattice::LatticeConfig::default())
            else {
                return;
            };
            let mut row2 = *row;
            row2.session_id = Some("sess-brand-new".to_owned());
            let (res1, created1) = super::index_run(&store, &row2);
            assert!(res1.is_ok() && created1, "first index creates session");
            let (res2, created2) = super::index_run(&store, &row2);
            assert!(res2.is_ok() && !created2, "second index reuses session");
            let machine = lattice::MachineStore::open(store.config()).ok();
            let _ = tmp;
            assert!(machine.is_some());
            return;
        }
        run_index_subproc();
    }

    fn run_index_subproc() {
        let Ok(tmp) = tempfile::tempdir() else {
            return;
        };
        let Ok(exe) = std::env::current_exe() else {
            return;
        };
        let out = std::process::Command::new(exe)
            .args([
                "--exact",
                "tests::index_run_writes_machine_store_and_tracks_session_creation",
                "--nocapture",
            ])
            .env("FACET_LIB_SUBPROC", "1")
            .env("FACET_DATA_DIR", tmp.path().join("data"))
            .output();
        assert!(
            out.is_ok_and(|o| o.status.success()),
            "index_run subproc failed"
        );
    }
    #[test]
    fn workspace_root_normalizes_collection_file_parent() {
        let Ok(tmp) = tempfile::tempdir() else {
            return;
        };
        let file = tmp.path().join("collection.yml");
        if std::fs::write(&file, "x").is_err() {
            return;
        }
        assert_eq!(super::workspace_root(&file), tmp.path());
        assert_eq!(super::workspace_root(tmp.path()), tmp.path());
        let relative = std::path::Path::new("Cargo.toml");
        assert!(relative.is_file());
        assert_eq!(
            super::workspace_root(relative),
            std::path::PathBuf::from(".")
        );
    }
}
