//! Execute a `schemaVersion: 1` frozen apply bundle without Nickel.
//!
//! This module must not import the Nickel VM crate, `frozen_ledger`, `args`,
//! `run`, or `workspace`.

use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};

use facet_record::{api_fallback, http_engine_from_env, kube_api_base_from_env};
use hedron_core::Store;
use probe_core::{
    Body, Header, HttpRequest, ItemMetadata, RawBody, RawBodyKind, RequestBody, RequestSettings,
    TransportLock,
};
use probe_http::{ExecutionOptions, HttpError};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::docs_eod::check_shape;
use crate::json_ext;
use crate::{CommandOutput, FacetError};

const REQUIRED: &[&str] = &[
    "schemaVersion",
    "path",
    "moduleHash",
    "exportHash",
    "contractSet",
    "varNames",
    "sourceSnapshot",
    "cluster",
    "intent",
    "calls",
];

/// Summary of projections executed for a frozen apply bundle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ApplyAction {
    pub(crate) cluster: ClusterAction,
    pub(crate) intent: IntentAction,
    pub(crate) calls: CallsAction,
}

/// Outcome of applying cluster resources from a frozen bundle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ClusterAction {
    pub(crate) skipped: bool,
    pub(crate) posted: usize,
    pub(crate) results: Vec<ClusterPostResult>,
}

/// HTTP status recorded for a single resource posted to the cluster.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ClusterPostResult {
    pub(crate) kind: String,
    pub(crate) name: String,
    pub(crate) status: u16,
}

/// Outcome of recording desired-state intent entries from a frozen bundle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct IntentAction {
    pub(crate) skipped: bool,
    pub(crate) put: usize,
    pub(crate) names: Vec<String>,
}

/// Outcome of executing API call definitions from a frozen bundle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CallsAction {
    pub(crate) skipped: bool,
    pub(crate) executed: usize,
}

impl ApplyAction {
    pub(crate) fn to_json(&self) -> Value {
        json!({
            "cluster": self.cluster.to_json(),
            "intent": self.intent.to_json(),
            "calls": self.calls.to_json(),
        })
    }
}

impl ClusterAction {
    fn to_json(&self) -> Value {
        json!({
            "skipped": self.skipped,
            "posted": self.posted,
            "results": self.results.iter().map(|row| json!({
                "kind": row.kind,
                "name": row.name,
                "status": row.status,
            })).collect::<Vec<_>>(),
        })
    }
}

impl IntentAction {
    fn to_json(&self) -> Value {
        json!({
            "skipped": self.skipped,
            "put": self.put,
            "names": self.names,
        })
    }
}

impl CallsAction {
    fn to_json(&self) -> Value {
        json!({
            "skipped": self.skipped,
            "executed": self.executed,
        })
    }
}

/// Validated metadata and payloads persisted for a frozen apply run.
pub(crate) struct FrozenRecord {
    pub(crate) path: PathBuf,
    pub(crate) module_hash: String,
    pub(crate) export_hash: String,
    pub(crate) contract_set: String,
    pub(crate) snapshot: Value,
    pub(crate) artifact: Value,
    pub(crate) var_names: Vec<String>,
}

struct Bundle {
    path: PathBuf,
    module_hash: String,
    export_hash: String,
    contract_set: String,
    var_names: Vec<String>,
    snapshot: Value,
    cluster: Value,
    intent: Value,
    calls: Value,
}

struct ParsedSnapshot {
    entry: String,
    sources: BTreeMap<String, String>,
}

impl ParsedSnapshot {
    fn into_value(self) -> Value {
        json!({ "entry": self.entry, "sources": self.sources })
    }

    fn source(&self) -> Option<&str> {
        self.sources.get(&self.entry).map(String::as_str)
    }
}

pub(crate) fn apply(
    frozen: &str,
    stdin: &mut impl Read,
) -> Result<(CommandOutput, FrozenRecord), FacetError> {
    let value = read_bundle_value(frozen, stdin)?;
    let bundle = parse_bundle(&value)?;
    let action = execute_projections(&bundle.cluster, &bundle.intent, &bundle.calls)?;
    let envelope = json!({
        "path": bundle.path.display().to_string(),
        "moduleHash": bundle.module_hash,
        "exportHash": bundle.export_hash,
        "contractSet": bundle.contract_set,
        "cluster": bundle.cluster,
        "intent": bundle.intent,
        "calls": bundle.calls,
        "action": action.to_json(),
    });
    let human = format!(
        "ok {} (moduleHash={} exportHash={} contractSet={} cluster.posted={} intent.put={})\n",
        bundle.path.display(),
        bundle.module_hash,
        bundle.export_hash,
        bundle.contract_set,
        action.cluster.posted,
        action.intent.put,
    );
    let record = FrozenRecord {
        path: bundle.path,
        module_hash: bundle.module_hash,
        export_hash: bundle.export_hash,
        contract_set: bundle.contract_set,
        snapshot: bundle.snapshot,
        artifact: envelope.clone(),
        var_names: bundle.var_names,
    };
    Ok((CommandOutput::new(human, envelope), record))
}

fn read_bundle_value(frozen: &str, stdin: &mut impl Read) -> Result<Value, FacetError> {
    let raw = if frozen == "-" {
        let mut buf = String::new();
        stdin
            .read_to_string(&mut buf)
            .map_err(|error| FacetError::stdin_bundle(&error))?;
        buf
    } else {
        std::fs::read_to_string(frozen).map_err(|error| {
            FacetError::invalid_workspace(format!("cannot read {frozen}: {error}"))
        })?
    };
    serde_json::from_str(&raw).map_err(|error| frozen_err(format!("invalid JSON: {error}")))
}

pub(crate) fn execute_projections(
    cluster: &Value,
    intent: &Value,
    calls: &Value,
) -> Result<ApplyAction, FacetError> {
    let cluster = apply_cluster(cluster)?;
    let intent = apply_intent(intent)?;
    let calls = apply_calls(calls)?;
    Ok(ApplyAction {
        cluster,
        intent,
        calls,
    })
}

fn frozen_err(message: impl Into<String>) -> FacetError {
    FacetError::invalid_arguments(format!("frozen bundle: {}", message.into()))
}

fn parse_bundle(value: &Value) -> Result<Bundle, FacetError> {
    let object = value
        .as_object()
        .ok_or_else(|| frozen_err("must be a JSON object"))?;
    validate_bundle_keys(object)?;
    if !is_exact_one(json_ext::field(value, "schemaVersion")) {
        return Err(frozen_err("schemaVersion must be the integer 1"));
    }
    let path = non_empty_str(json_ext::field(value, "path"), "path")?;
    let module_hash = hex64(json_ext::field(value, "moduleHash"), "moduleHash")?;
    let export_hash = hex64(json_ext::field(value, "exportHash"), "exportHash")?;
    let contract_set = non_empty_str(json_ext::field(value, "contractSet"), "contractSet")?;
    let var_names = parse_var_names(json_ext::field(value, "varNames"))?;
    let snapshot = parse_snapshot(json_ext::field(value, "sourceSnapshot"), &path)?;
    let source = snapshot
        .source()
        .ok_or_else(|| frozen_err("sourceSnapshot.sources must contain entry"))?;
    if sha256_hex(source.as_bytes()) != module_hash {
        return Err(frozen_err(
            "moduleHash does not match sha256 of sourceSnapshot.sources[entry]",
        ));
    }
    let cluster = json_ext::field(value, "cluster").clone();
    let intent = json_ext::field(value, "intent").clone();
    let calls = json_ext::field(value, "calls").clone();
    validate_projection_shapes(&cluster, &intent, &calls)?;
    Ok(Bundle {
        path: PathBuf::from(path),
        module_hash,
        export_hash,
        contract_set,
        var_names,
        snapshot: snapshot.into_value(),
        cluster,
        intent,
        calls,
    })
}

fn validate_bundle_keys(object: &Map<String, Value>) -> Result<(), FacetError> {
    for key in object.keys() {
        if !REQUIRED.contains(&key.as_str()) {
            return Err(frozen_err(format!("unknown key {key}")));
        }
    }
    for key in REQUIRED {
        if !object.contains_key(*key) {
            return Err(frozen_err(format!("missing key {key}")));
        }
    }
    Ok(())
}

fn validate_projection_shapes(
    cluster: &Value,
    intent: &Value,
    calls: &Value,
) -> Result<(), FacetError> {
    if !(cluster.is_array() || cluster.is_null()) {
        return Err(frozen_err("cluster must be an array or null"));
    }
    if !(intent.is_array() || intent.is_null()) {
        return Err(frozen_err("intent must be an array or null"));
    }
    if !(calls.is_object() || calls.is_null()) {
        return Err(frozen_err("calls must be an object or null"));
    }
    Ok(())
}

fn is_exact_one(value: &Value) -> bool {
    matches!(value, Value::Number(n) if n.as_i64() == Some(1))
}

fn non_empty_str(value: &Value, key: &str) -> Result<String, FacetError> {
    let text = value
        .as_str()
        .ok_or_else(|| frozen_err(format!("{key} must be a string")))?;
    if text.is_empty() {
        return Err(frozen_err(format!("{key} must be non-empty")));
    }
    Ok(text.to_owned())
}

fn hex64(value: &Value, key: &str) -> Result<String, FacetError> {
    let text = non_empty_str(value, key)?;
    if text.len() != 64 || !text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        return Err(frozen_err(format!(
            "{key} must be 64 lowercase hex characters"
        )));
    }
    Ok(text)
}

fn parse_var_names(value: &Value) -> Result<Vec<String>, FacetError> {
    let array = value
        .as_array()
        .ok_or_else(|| frozen_err("varNames must be an array"))?;
    let mut names = Vec::new();
    for item in array {
        let name = item
            .as_str()
            .ok_or_else(|| frozen_err("varNames entries must be strings"))?;
        if name.is_empty() {
            return Err(frozen_err("varNames entries must be non-empty"));
        }
        if name.contains('=') {
            return Err(frozen_err("varNames entries must not contain '='"));
        }
        names.push(name.to_owned());
    }
    Ok(names)
}

fn parse_snapshot(value: &Value, path: &str) -> Result<ParsedSnapshot, FacetError> {
    let object = value
        .as_object()
        .ok_or_else(|| frozen_err("sourceSnapshot must be an object"))?;
    if !has_snapshot_keys(object) {
        return Err(frozen_err(
            "sourceSnapshot must be exactly {\"entry\", \"sources\"}",
        ));
    }
    let entry = snapshot_entry(object)?;
    check_entry_path(path, entry)?;
    let sources = parse_sources(object.get("sources"))?;
    if !sources.contains_key(entry) {
        return Err(frozen_err("sourceSnapshot.sources must contain entry"));
    }
    Ok(ParsedSnapshot {
        entry: entry.to_owned(),
        sources,
    })
}

fn has_snapshot_keys(object: &Map<String, Value>) -> bool {
    object.len() == 2 && object.contains_key("entry") && object.contains_key("sources")
}

fn snapshot_entry(object: &Map<String, Value>) -> Result<&str, FacetError> {
    let entry = object
        .get("entry")
        .and_then(Value::as_str)
        .ok_or_else(|| frozen_err("sourceSnapshot.entry must be a string"))?;
    if entry.is_empty() {
        return Err(frozen_err("sourceSnapshot.entry must be non-empty"));
    }
    Ok(entry)
}

fn check_entry_path(path: &str, entry: &str) -> Result<(), FacetError> {
    let file_name = Path::new(path)
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| frozen_err("path has no file name"))?;
    if entry != file_name {
        return Err(frozen_err(
            "sourceSnapshot.entry must equal the file name of path",
        ));
    }
    Ok(())
}

fn parse_sources(value: Option<&Value>) -> Result<BTreeMap<String, String>, FacetError> {
    let sources = value
        .and_then(Value::as_object)
        .ok_or_else(|| frozen_err("sourceSnapshot.sources must be an object"))?;
    let mut map = BTreeMap::new();
    for (key, item) in sources {
        let text = item
            .as_str()
            .ok_or_else(|| frozen_err("sourceSnapshot.sources values must be strings"))?;
        map.insert(key.clone(), text.to_owned());
    }
    Ok(map)
}

fn sha256_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for byte in digest {
        let high = HEX.get(usize::from(byte >> 4)).copied().unwrap_or(b'0');
        let low = HEX.get(usize::from(byte & 0xf)).copied().unwrap_or(b'0');
        out.push(char::from(high));
        out.push(char::from(low));
    }
    out
}

fn cluster_skipped() -> ClusterAction {
    ClusterAction {
        skipped: true,
        posted: 0,
        results: Vec::new(),
    }
}

fn apply_cluster(cluster: &Value) -> Result<ClusterAction, FacetError> {
    let objects = cluster_objects(cluster)?;
    if objects.is_empty() {
        return Ok(cluster_skipped());
    }
    let api_base = kube_api_base_from_env().map_err(|error| http_config(&error))?;
    apply_cluster_objects(&objects, api_base)
}

fn apply_cluster_objects(
    objects: &[&Value],
    api_base: Option<String>,
) -> Result<ClusterAction, FacetError> {
    let Some(api_base) = api_base else {
        return Ok(cluster_skipped());
    };
    let mut results = Vec::with_capacity(objects.len());
    for object in objects {
        results.push(post_cluster_object(&api_base, object)?);
    }
    Ok(ClusterAction {
        skipped: false,
        posted: results.len(),
        results,
    })
}

fn post_cluster_object(api_base: &str, object: &Value) -> Result<ClusterPostResult, FacetError> {
    let url = post_url(api_base, object)?;
    let status = http_post_json(&url, object)?;
    let metadata = json_ext::field(object, "metadata");
    Ok(ClusterPostResult {
        kind: json_ext::text(object, "kind").to_owned(),
        name: json_ext::text(metadata, "name").to_owned(),
        status,
    })
}

fn intent_skipped() -> IntentAction {
    IntentAction {
        skipped: true,
        put: 0,
        names: Vec::new(),
    }
}

fn apply_intent(intent: &Value) -> Result<IntentAction, FacetError> {
    let rows = intent_rows(intent)?;
    if rows.is_empty() {
        return Ok(intent_skipped());
    }
    apply_intent_rows(&rows, std::env::var_os("FACET_HEDRON_DB"))
}

fn apply_intent_rows(
    rows: &[&Value],
    db_path: Option<std::ffi::OsString>,
) -> Result<IntentAction, FacetError> {
    let Some(db_path) = db_path else {
        return Ok(intent_skipped());
    };
    if db_path.is_empty() {
        return Err(FacetError::invalid_arguments("FACET_HEDRON_DB is empty"));
    }
    let path = PathBuf::from(db_path);
    let (mut store, token) = open_hedron_store(&path)?;
    let mut names = Vec::with_capacity(rows.len());
    for row in rows {
        names.push(put_intent_row(&mut store, &token, row)?);
    }
    Ok(IntentAction {
        skipped: false,
        put: names.len(),
        names,
    })
}

fn put_intent_row(store: &mut Store, token: &str, row: &Value) -> Result<String, FacetError> {
    let name = json_ext::opt_text(row, "name")
        .filter(|value| !value.is_empty())
        .ok_or_else(|| FacetError::invalid_arguments("intent rows require a non-empty name"))?;
    let importance = json_ext::field(row, "importance").as_f64().unwrap_or(0.5);
    let spec = json_ext::field(row, "spec");
    check_shape(spec)
        .map_err(|error| FacetError::invalid_arguments(format!("intent spec shape: {error}")))?;
    let spec_json = serde_json::to_string(spec).map_err(|error| {
        FacetError::invalid_arguments(format!("intent spec is not JSON-serializable: {error}"))
    })?;
    let yaml_spec = serde_yaml::from_str(&spec_json).map_err(|error| {
        FacetError::invalid_arguments(format!("intent spec is not YAML-serializable: {error}"))
    })?;
    store
        .put_desired_state(token, name, yaml_spec, importance)
        .map_err(|error| hedron_error(&error))?;
    Ok(name.to_owned())
}

fn apply_calls(calls: &Value) -> Result<CallsAction, FacetError> {
    let items = calls
        .get("items")
        .and_then(Value::as_array)
        .filter(|items| !items.is_empty());
    if items.is_none() {
        return Ok(CallsAction {
            skipped: true,
            executed: 0,
        });
    }
    Ok(CallsAction {
        skipped: true,
        executed: 0,
    })
}

fn cluster_objects(cluster: &Value) -> Result<Vec<&Value>, FacetError> {
    if cluster.is_null() {
        return Ok(Vec::new());
    }
    let array = cluster
        .as_array()
        .ok_or_else(|| FacetError::invalid_arguments("cluster projection must be an array"))?;
    Ok(array.iter().collect())
}

fn intent_rows(intent: &Value) -> Result<Vec<&Value>, FacetError> {
    if intent.is_null() {
        return Ok(Vec::new());
    }
    let array = intent
        .as_array()
        .ok_or_else(|| FacetError::invalid_arguments("intent projection must be an array"))?;
    Ok(array.iter().collect())
}

fn post_url(api_base: &str, object: &Value) -> Result<String, FacetError> {
    let api_version = json_ext::opt_text(object, "apiVersion")
        .ok_or_else(|| FacetError::invalid_arguments("cluster object requires apiVersion"))?;
    let kind = json_ext::opt_text(object, "kind")
        .ok_or_else(|| FacetError::invalid_arguments("cluster object requires kind"))?;
    if api_version != "v1" {
        return Err(FacetError::invalid_arguments(format!(
            "unsupported apiVersion {api_version} in frozen cluster object"
        )));
    }
    let namespace =
        json_ext::opt_text(json_ext::field(object, "metadata"), "namespace").unwrap_or("default");
    let resource = kind_to_resource(kind)?;
    Ok(format!(
        "{}/{}/namespaces/{}/{}",
        api_base.trim_end_matches('/'),
        "api/v1",
        namespace,
        resource
    ))
}

fn kind_to_resource(kind: &str) -> Result<&'static str, FacetError> {
    match kind {
        "Pod" => Ok("pods"),
        "Service" => Ok("services"),
        other => Err(FacetError::invalid_arguments(format!(
            "unsupported cluster kind {other}"
        ))),
    }
}

fn json_post_request(url: &str, body: &Value) -> Result<HttpRequest, FacetError> {
    let data = serde_json::to_string(body).map_err(|error| {
        FacetError::invalid_arguments(format!("cluster object is not JSON-serializable: {error}"))
    })?;
    Ok(HttpRequest {
        metadata: ItemMetadata::default(),
        method: Some("POST".to_owned()),
        url: Some(url.to_owned()),
        headers: vec![Header {
            name: "Content-Type".to_owned(),
            value: "application/json".to_owned(),
            disabled: false,
        }],
        query_parameters: Vec::new(),
        path_parameters: Vec::new(),
        body: Some(RequestBody::Single(Body::Raw(RawBody {
            kind: RawBodyKind::Json,
            data,
        }))),
        authentication: None,
        settings: RequestSettings::default(),
    })
}

fn http_post_json(url: &str, body: &Value) -> Result<u16, FacetError> {
    let request = json_post_request(url, body)?;
    let options = ExecutionOptions {
        base_directory: None,
        ..ExecutionOptions::default()
    };
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|error| FacetError::runtime(&error))?;
    let engine = http_engine_from_env();
    let mut result = runtime.block_on(async {
        let engine = engine?;
        engine
            .execute_cancellable(&request, &options, tokio::signal::ctrl_c())
            .await
    });
    if result.is_err()
        && let Some(Ok(response)) = api_fallback(&request, TransportLock::Open, &[])
    {
        result = Ok(response);
    }
    let status = result
        .as_ref()
        .map(|response| response.status)
        .map_err(FacetError::http)?;
    Ok(status)
}

fn http_config(error: &HttpError) -> FacetError {
    match error {
        HttpError::ClientConfiguration(message) => FacetError::invalid_arguments(message.clone()),
        other => FacetError::http(other),
    }
}

fn hedron_error(error: &hedron_core::Error) -> FacetError {
    FacetError::invalid_arguments(error.to_string())
}

fn open_hedron_store(path: &Path) -> Result<(Store, String), FacetError> {
    let mut store = Store::open(path).map_err(|error| hedron_error(&error))?;
    if let Ok(token) = std::env::var("FACET_HEDRON_TOKEN")
        && !token.is_empty()
    {
        return Ok((store, token));
    }
    if hedrondb_empty(path)? {
        let boot = store
            .bootstrap(
                &hedron_env("FACET_HEDRON_VAULT", "facet"),
                &hedron_env("FACET_HEDRON_AGENT", "facet"),
                &hedron_env("FACET_HEDRON_HTEC", "facet"),
            )
            .map_err(|error| hedron_error(&error))?;
        return Ok((store, boot.token));
    }
    Err(FacetError::invalid_arguments(
        "FACET_HEDRON_TOKEN is required for a non-empty HedronDB store",
    ))
}

fn hedrondb_empty(path: &Path) -> Result<bool, FacetError> {
    let conn = rusqlite::Connection::open(path).map_err(|error| {
        FacetError::invalid_arguments(format!("cannot open HedronDB store: {error}"))
    })?;
    let count: i64 = conn
        .query_row("SELECT COUNT(*) FROM nodes", [], |row| row.get(0))
        .map_err(|error| {
            FacetError::invalid_arguments(format!("cannot read HedronDB nodes: {error}"))
        })?;
    Ok(count == 0)
}

fn hedron_env(name: &str, default: &str) -> String {
    match std::env::var(name) {
        Ok(value) if !value.is_empty() => value,
        _ => default.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};
    use std::io::{self, Read};
    use std::path::Path;

    use super::*;

    fn ensure_eq<A: PartialEq<B> + std::fmt::Debug, B: std::fmt::Debug>(
        actual: &A,
        expected: &B,
        message: &str,
    ) {
        assert!(actual == expected, "{message}: {actual:?} != {expected:?}");
    }
    macro_rules! check {
        ($condition:expr, $message:expr $(,)?) => {{ ensure_eq(&$condition, &true, $message) }};
    }

    fn lockfile_package_names(lock: &str) -> Vec<&str> {
        let mut names = Vec::new();
        let mut in_package = false;
        for line in lock.lines() {
            let trimmed = line.trim();
            if trimmed == "[[package]]" {
                in_package = true;
                continue;
            }
            if trimmed.starts_with('[') {
                in_package = false;
                continue;
            }
            if in_package
                && let Some(name) = trimmed
                    .strip_prefix("name = \"")
                    .and_then(|rest| rest.strip_suffix('"'))
            {
                names.push(name);
            }
        }
        names
    }

    fn valid_snapshot(source: &str) -> Value {
        json!({
            "entry": "world.ncl",
            "sources": { "world.ncl": source },
        })
    }

    fn valid_bundle() -> Value {
        let source = "let lib = 1 in {}";
        json!({
            "schemaVersion": 1,
            "path": "world.ncl",
            "moduleHash": sha256_hex(source.as_bytes()),
            "exportHash": "c59535830c90b27220168775e936398073c61a8e073df4af8f9ca52b212ccff7",
            "contractSet": "k8s-1.34-h3s-0.9.1",
            "varNames": ["a"],
            "sourceSnapshot": valid_snapshot(source),
            "cluster": null,
            "intent": null,
            "calls": null,
        })
    }

    fn bundle_error(value: &Value) -> Result<FacetError, String> {
        match parse_bundle(value) {
            Ok(_) => Err("unexpected: bundle parsed".to_owned()),
            Err(error) => Ok(error),
        }
    }

    fn with_field(original: &Value, field: &str, replacement: Value) -> Value {
        let mut value = original.clone();
        json_ext::set(&mut value, field, replacement);
        value
    }

    struct FailingReader;

    impl Read for FailingReader {
        fn read(&mut self, _buf: &mut [u8]) -> io::Result<usize> {
            Err(io::Error::other("read failed"))
        }
    }

    #[test]
    fn lockfile_excludes_hedron_ncl_and_nickel_vm() {
        let lock_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../Cargo.lock");
        let lock = match std::fs::read_to_string(&lock_path) {
            Ok(lock) => lock,
            Err(error) => {
                assert!(
                    error.to_string().is_empty(),
                    "Cargo.lock should be readable: {error}"
                );
                return;
            }
        };
        let names = lockfile_package_names(&lock);
        assert!(
            !names.is_empty(),
            "Cargo.lock should contain package entries"
        );
        for name in names {
            assert!(
                name != "hedron-ncl" && !name.starts_with("nickel-lang-"),
                "forbidden package present in Cargo.lock: {name}"
            );
        }
    }

    #[test]
    fn docs_eod_contract_validates_required_fields() {
        assert_eq!(
            crate::docs_eod::KIND,
            "docs_eod",
            "kind constant must match"
        );
        let missing_kind = json!({"date":"2026-09-12","required_briefs":[]});
        let missing_date = json!({"kind":"docs_eod","required_briefs":[]});
        let bad_briefs = json!({"kind":"docs_eod","date":"2026-09-12","required_briefs":[1]});
        assert!(
            crate::docs_eod::check_shape(&missing_kind).is_err(),
            "missing kind must be rejected"
        );
        assert!(
            crate::docs_eod::check_shape(&missing_date).is_err(),
            "missing date must be rejected"
        );
        assert!(
            crate::docs_eod::check_shape(&bad_briefs).is_err(),
            "non-string required_briefs entry must be rejected"
        );
    }

    #[test]
    fn docs_eod_check_shape_pinned_fixtures() {
        let valid = json!({"kind":"docs_eod","date":"2026-09-12","required_briefs":[]});
        let e4 = json!({"kind":"docs_eod","date":1,"required_briefs":[]});
        let e6 = json!({"kind":"nope","date":"2026-09-12","required_briefs":[]});
        assert_eq!(
            crate::docs_eod::check_shape(&valid)
                .map(|s| s.date)
                .map_err(|e| e.to_string()),
            Ok("2026-09-12".to_owned()),
            "valid spec"
        );
        assert_eq!(
            crate::docs_eod::check_shape(&e4).map_err(|e| e.to_string()),
            Err("docs_eod spec: invalid type: integer `1`, expected a string".to_owned()),
            "bad date type"
        );
        assert_eq!(
            crate::docs_eod::check_shape(&e6).map_err(|e| e.to_string()),
            Err("unknown desired state kind \"nope\"".to_owned()),
            "unknown kind"
        );
    }

    #[test]
    fn parse_bundle_accepts_valid_bundle() -> Result<(), String> {
        let value = valid_bundle();
        let bundle = parse_bundle(&value).map_err(|error| error.message)?;
        check!(bundle.path == Path::new("world.ncl"), "path");
        check!(bundle.contract_set == "k8s-1.34-h3s-0.9.1", "contract set");
        check!(bundle.var_names == ["a"], "var names");
        check!(
            json_ext::field(&bundle.snapshot, "entry") == "world.ncl",
            "snapshot entry",
        );
        Ok(())
    }

    fn shape_error_cases() -> Vec<(&'static str, Value, &'static str)> {
        vec![
            (
                "schemaVersion",
                json!("1"),
                "frozen bundle: schemaVersion must be the integer 1",
            ),
            ("path", json!(""), "frozen bundle: path must be non-empty"),
            (
                "moduleHash",
                json!("deadbeef"),
                "frozen bundle: moduleHash must be 64 lowercase hex characters",
            ),
            (
                "varNames",
                json!("x"),
                "frozen bundle: varNames must be an array",
            ),
            (
                "sourceSnapshot",
                json!(1),
                "frozen bundle: sourceSnapshot must be an object",
            ),
            (
                "cluster",
                json!({}),
                "frozen bundle: cluster must be an array or null",
            ),
            (
                "intent",
                json!({}),
                "frozen bundle: intent must be an array or null",
            ),
            (
                "calls",
                json!([]),
                "frozen bundle: calls must be an object or null",
            ),
        ]
    }

    #[test]
    fn parse_bundle_rejects_shape_and_key_errors() -> Result<(), String> {
        check!(
            bundle_error(&json!([]))?.message == "frozen bundle: must be a JSON object",
            "non-object",
        );
        let extra = with_field(&valid_bundle(), "extra", json!(1));
        check!(
            bundle_error(&extra)?.message == "frozen bundle: unknown key extra",
            "unknown key",
        );
        let mut missing = valid_bundle();
        if let Some(object) = missing.as_object_mut() {
            object.remove("calls");
        }
        check!(
            bundle_error(&missing)?.message == "frozen bundle: missing key calls",
            "missing key",
        );
        for (field, replacement, expected) in shape_error_cases() {
            let value = with_field(&valid_bundle(), field, replacement);
            check!(bundle_error(&value)?.message == expected, expected);
        }
        Ok(())
    }

    fn nested_snapshot_cases() -> Vec<(Value, &'static str)> {
        vec![
            (
                json!({"entry":"world.ncl"}),
                "frozen bundle: sourceSnapshot must be exactly {\"entry\", \"sources\"}",
            ),
            (
                json!({
                    "entry":"world.ncl",
                    "sources":{"world.ncl":"let lib = 1 in {}"},
                    "extra":1
                }),
                "frozen bundle: sourceSnapshot must be exactly {\"entry\", \"sources\"}",
            ),
            (
                json!({"entry":1,"sources":{}}),
                "frozen bundle: sourceSnapshot.entry must be a string",
            ),
            (
                json!({"entry":"","sources":{}}),
                "frozen bundle: sourceSnapshot.entry must be non-empty",
            ),
            (
                json!({"entry":"other.ncl","sources":{}}),
                "frozen bundle: sourceSnapshot.entry must equal the file name of path",
            ),
            (
                json!({"entry":"world.ncl","sources":[]}),
                "frozen bundle: sourceSnapshot.sources must be an object",
            ),
            (
                json!({"entry":"world.ncl","sources":{"world.ncl":1}}),
                "frozen bundle: sourceSnapshot.sources values must be strings",
            ),
            (
                json!({"entry":"world.ncl","sources":{"lib.ncl":"x"}}),
                "frozen bundle: sourceSnapshot.sources must contain entry",
            ),
        ]
    }

    #[test]
    fn parse_bundle_rejects_snapshot_and_hash_errors() -> Result<(), String> {
        let empty_name = with_field(&valid_bundle(), "varNames", json!([""]));
        check!(
            bundle_error(&empty_name)?.message
                == "frozen bundle: varNames entries must be non-empty",
            "empty var",
        );
        let eq_name = with_field(&valid_bundle(), "varNames", json!(["a=b"]));
        check!(
            bundle_error(&eq_name)?.message
                == "frozen bundle: varNames entries must not contain '='",
            "equals var",
        );
        for (snapshot, expected) in nested_snapshot_cases() {
            let value = with_field(&valid_bundle(), "sourceSnapshot", snapshot);
            check!(bundle_error(&value)?.message == expected, expected);
        }
        let bad_hash = with_field(
            &valid_bundle(),
            "moduleHash",
            json!("0000000000000000000000000000000000000000000000000000000000000000"),
        );
        check!(
            bundle_error(&bad_hash)?.message
                == "frozen bundle: moduleHash does not match sha256 of sourceSnapshot.sources[entry]",
            "hash mismatch",
        );
        check!(
            bundle_error(&json!({"path": "x"}))?.category == "invalid_arguments",
            "category",
        );
        Ok(())
    }

    #[test]
    fn apply_from_stdin_and_errors() -> Result<(), String> {
        let value = valid_bundle();
        let raw = serde_json::to_string(&value).map_err(|error| error.to_string())?;
        let (output, record) = apply("-", &mut raw.as_bytes()).map_err(|error| error.message)?;
        check!(record.path == Path::new("world.ncl"), "record path");
        let action = json_ext::field(&output.json, "action");
        check!(
            json_ext::field(json_ext::field(action, "cluster"), "skipped") == true,
            "cluster skipped",
        );
        let stdin_error = match apply("-", &mut FailingReader) {
            Ok(_) => return Err("failing reader should error".to_owned()),
            Err(error) => error,
        };
        check!(stdin_error.category == "stdin_error", "stdin category");
        let bad_json = match apply("-", &mut "not json".as_bytes()) {
            Ok(_) => return Err("bad json should error".to_owned()),
            Err(error) => error,
        };
        check!(bad_json.category == "invalid_arguments", "json category");
        let missing_file = match apply("/nonexistent/frozen.json", &mut io::empty()) {
            Ok(_) => return Err("missing file should error".to_owned()),
            Err(error) => error,
        };
        check!(
            missing_file.category == "invalid_workspace",
            "file category",
        );
        Ok(())
    }

    #[test]
    fn execute_projections_handles_empty_and_invalid_projections() -> Result<(), String> {
        let action = execute_projections(&Value::Null, &Value::Null, &Value::Null)
            .map_err(|error| error.message)?;
        check!(action.cluster.skipped, "cluster skipped");
        check!(action.intent.skipped, "intent skipped");
        check!(action.calls.skipped, "calls skipped");
        check!(
            json_ext::field(json_ext::field(&action.to_json(), "calls"), "skipped") == true,
            "calls json",
        );
        let calls = apply_calls(&json!({"items": [1]})).map_err(|error| error.message)?;
        check!(calls.skipped, "calls action");
        check!(cluster_objects(&json!("x")).is_err(), "cluster error");
        check!(intent_rows(&json!("x")).is_err(), "intent error");
        Ok(())
    }

    #[test]
    fn post_url_and_kind_resources() -> Result<(), String> {
        let pod = json!({
            "apiVersion": "v1",
            "kind": "Pod",
            "metadata": { "namespace": "app", "name": "web" },
        });
        check!(
            post_url("https://cluster.test/", &pod).map_err(|error| error.message)?
                == "https://cluster.test/api/v1/namespaces/app/pods",
            "pod url",
        );
        let service = json!({ "apiVersion": "v1", "kind": "Service" });
        check!(
            post_url("https://cluster.test", &service).map_err(|error| error.message)?
                == "https://cluster.test/api/v1/namespaces/default/services",
            "service url",
        );
        check!(
            post_url("https://cluster.test", &json!({"kind":"Pod"})).is_err(),
            "no api"
        );
        check!(
            post_url("https://cluster.test", &json!({"apiVersion":"v1"})).is_err(),
            "no kind"
        );
        check!(
            post_url(
                "https://cluster.test",
                &json!({"apiVersion":"v2","kind":"Pod"})
            )
            .is_err(),
            "bad api",
        );
        check!(kind_to_resource("Deployment").is_err(), "bad kind");
        Ok(())
    }

    #[test]
    fn json_post_request_builds_a_post_and_http_config_maps_errors() -> Result<(), String> {
        let request = json_post_request("https://cluster.test", &json!({"a": 1}))
            .map_err(|error| error.message)?;
        check!(request.method.as_deref() == Some("POST"), "method");
        check!(
            request.url.as_deref() == Some("https://cluster.test"),
            "url",
        );
        let invalid = http_config(&HttpError::ClientConfiguration("bad tls".to_owned()));
        check!(invalid.category == "invalid_arguments", "invalid config");
        let other = http_config(&HttpError::Timeout);
        check!(other.category == "request_timeout", "timeout");
        Ok(())
    }

    #[test]
    fn sha256_hex_and_hedron_env_helpers() -> Result<(), String> {
        check!(
            sha256_hex(b"abc")
                == "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
            "sha256",
        );
        check!(
            hedron_env("FACET_DOCTOR_ABSENT_ENV", "default") == "default",
            "hedron env",
        );
        Ok(())
    }
    fn serve_status(
        status: &'static str,
    ) -> Result<(String, std::thread::JoinHandle<Result<(), String>>), String> {
        let listener =
            std::net::TcpListener::bind("127.0.0.1:0").map_err(|error| error.to_string())?;
        let addr = listener.local_addr().map_err(|error| error.to_string())?;
        let handle = std::thread::spawn(move || {
            use std::io::Write;
            let (mut stream, _) = listener.accept().map_err(|error| error.to_string())?;
            let mut buffer = [0_u8; 4096];
            let _read = stream
                .read(&mut buffer)
                .map_err(|error| error.to_string())?;
            let response =
                format!("HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
            stream
                .write_all(response.as_bytes())
                .map_err(|error| error.to_string())?;
            stream.flush().map_err(|error| error.to_string())
        });
        Ok((format!("http://{addr}"), handle))
    }

    #[test]
    fn cluster_projection_posts_objects_and_skips_without_base() -> Result<(), String> {
        let objects = [json!({
            "apiVersion": "v1",
            "kind": "Pod",
            "metadata": { "name": "web" },
        })];
        let refs: Vec<&Value> = objects.iter().collect();
        let skipped = apply_cluster_objects(&refs, None).map_err(|error| error.message)?;
        check!(skipped.skipped && skipped.posted == 0, "no base skips");
        let (base, handle) = serve_status("201 Created")?;
        let action = apply_cluster_objects(&refs, Some(base)).map_err(|error| error.message)?;
        handle
            .join()
            .map_err(|error| format!("server thread panicked: {error:?}"))??;
        check!(!action.skipped && action.posted == 1, "posted one");
        let first = action.results.first().ok_or("missing result")?;
        check!(
            first.kind == "Pod" && first.name == "web" && first.status == 201,
            "result row"
        );
        let json = action.to_json();
        let result = json_ext::field(&json, "results")
            .as_array()
            .and_then(|rows| rows.first())
            .cloned()
            .unwrap_or(Value::Null);
        check!(
            json_ext::text(&result, "kind") == "Pod"
                && json_ext::text(&result, "name") == "web"
                && json_ext::int(&result, "status") == Some(201),
            &format!("result json row: {result}")
        );
        let bad = post_cluster_object("http://127.0.0.1:9", &json!({"kind": "Pod"}));
        check!(bad.is_err(), "missing apiVersion errors before post");
        check!(
            apply_cluster(&Value::Null)
                .map_err(|error| error.message)?
                .skipped,
            "null cluster skips"
        );
        Ok(())
    }

    fn intent_row() -> Value {
        json!({
            "name": "test-docs-eod",
            "importance": 0.5,
            "spec": {"kind": "docs_eod", "date": "2026-09-12", "required_briefs": []},
        })
    }

    fn fresh_hedron_db(dir: &Path, name: &str) -> Result<PathBuf, String> {
        let db = dir.join(name);
        drop(hedron_core::Store::open(&db).map_err(|error| error.to_string())?);
        Ok(db)
    }

    #[test]
    fn intent_projection_records_rows_and_reports_errors() -> Result<(), String> {
        let empty = apply_intent(&json!([])).map_err(|error| error.message)?;
        check!(empty.skipped, "empty intent skipped");
        let row = intent_row();
        let refs = [&row];
        let skipped = apply_intent_rows(&refs, None).map_err(|error| error.message)?;
        check!(skipped.skipped, "no db skips");
        let empty_path = apply_intent_rows(&refs, Some(std::ffi::OsString::new()));
        check!(empty_path.is_err(), "empty db path errors");
        let dir = tempfile::tempdir().map_err(|error| error.to_string())?;
        let db = fresh_hedron_db(dir.path(), "hedron.db")?;
        let result = apply_intent_rows(&refs, Some(db.as_os_str().to_owned()))
            .map_err(|error| error.message)?;
        check!(!result.skipped && result.put == 1, "put one");
        check!(
            result.names.first().map(String::as_str) == Some("test-docs-eod"),
            "name"
        );
        let bad_db = fresh_hedron_db(dir.path(), "bad.db")?;
        let bad_row = json!({"spec": {}});
        let bad_refs = [&bad_row];
        let bad = apply_intent_rows(&bad_refs, Some(bad_db.as_os_str().to_owned()));
        check!(bad.is_err(), "missing name errors");
        let bad_shape = json!({"name": "x", "spec": {"kind": "nope"}});
        let bad_refs = [&bad_shape];
        let bad = apply_intent_rows(&bad_refs, Some(bad_db.as_os_str().to_owned()));
        check!(bad.is_err(), "bad shape errors");
        Ok(())
    }

    #[test]
    fn hedron_env_reads_present_values_and_defaults() {
        assert_eq!(
            hedron_env("FACET_DOCTOR_ABSENT_ENV", "default"),
            "default",
            "absent env uses default"
        );
        if let Ok(path) = std::env::var("PATH")
            && !path.is_empty()
        {
            assert_eq!(hedron_env("PATH", "fallback"), path, "present env wins");
        }
    }

    #[test]
    fn projection_collectors_and_hedron_errors() -> Result<(), String> {
        check!(
            apply_cluster(&json!([]))
                .map_err(|error| error.message)?
                .skipped,
            "empty cluster skips"
        );
        let pods = json!([{"apiVersion": "v1", "kind": "Pod"}]);
        let rows = match pods.as_array() {
            Some(rows) => rows,
            None => return Err("pod array".to_owned()),
        };
        let refs: Vec<&Value> = rows.iter().collect();
        check!(
            cluster_objects(&pods).map_err(|error| error.message)?.len() == 1,
            "cluster objects"
        );
        check!(
            apply_cluster_objects(&refs, None)
                .map_err(|error| error.message)?
                .skipped,
            "missing base skips"
        );
        let intents = json!([intent_row()]);
        check!(
            intent_rows(&intents).map_err(|error| error.message)?.len() == 1,
            "intent rows"
        );
        let dir = tempfile::tempdir().map_err(|error| error.to_string())?;
        let bad = dir.path().join("bad.db");
        std::fs::write(&bad, "not a database").map_err(|error| error.to_string())?;
        check!(open_hedron_store(&bad).is_err(), "invalid store errors");
        check!(hedrondb_empty(&bad).is_err(), "invalid nodes query errors");
        let missing = dir.path().join("missing-dir").join("hedron.db");
        check!(open_hedron_store(&missing).is_err(), "missing store errors");
        Ok(())
    }
}
