//! Integration tests for loading mTLS kubeconfig files without leaking credentials.

use base64::{Engine as _, prelude::BASE64_STANDARD};
use facet_record::http_engine_from_kubeconfig;
use rcgen::{
    BasicConstraints, CertificateParams, DnType, ExtendedKeyUsagePurpose, IsCa, Issuer, KeyPair,
    KeyUsagePurpose,
};
use serde_json::{Value, json};

type TestResult<T = ()> = Result<T, String>;

macro_rules! check {
    ($cond:expr, $($arg:tt)+) => {
        if !($cond) { return Err(format!($($arg)+)); }
    };
}

struct Pki {
    ca: String,
    client_cert: String,
    client_key: String,
}

impl Pki {
    fn try_new() -> TestResult<Self> {
        let mut ca_params = CertificateParams::default();
        ca_params
            .distinguished_name
            .push(DnType::CommonName, "test-cluster-ca");
        ca_params.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
        ca_params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
        let ca_key = KeyPair::generate().map_err(|error| format!("ca key: {error}"))?;
        let ca_cert = ca_params
            .self_signed(&ca_key)
            .map_err(|error| format!("ca cert: {error}"))?;
        let issuer = Issuer::from_params(&ca_params, &ca_key);
        let mut params = CertificateParams::new(Vec::<String>::new())
            .map_err(|error| format!("client params: {error}"))?;
        params
            .distinguished_name
            .push(DnType::CommonName, "facet-test");
        params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
        params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ClientAuth];
        let key = KeyPair::generate().map_err(|error| format!("client key: {error}"))?;
        let cert = params
            .signed_by(&key, &issuer)
            .map_err(|error| format!("client cert: {error}"))?;
        Ok(Self {
            ca: ca_cert.pem(),
            client_cert: cert.pem(),
            client_key: key.serialize_pem(),
        })
    }
}

fn kube(pki: &Pki) -> Value {
    json!({"apiVersion":"v1", "kind":"Config", "current-context":"m1",
        "clusters":[{"name":"cluster", "cluster":{"server":"https://127.0.0.1:6443", "certificate-authority-data":BASE64_STANDARD.encode(&pki.ca)}}],
        "users":[{"name":"facet", "user":{"client-certificate-data":BASE64_STANDARD.encode(&pki.client_cert), "client-key-data":BASE64_STANDARD.encode(&pki.client_key)}}],
        "contexts":[{"name":"m1", "context":{"cluster":"cluster", "user":"facet", "namespace":"api-smoke"}}]})
}

fn load(
    doc: &Value,
    selected: Option<&str>,
) -> TestResult<Result<probe_http::HttpEngine, probe_http::HttpError>> {
    let dir = tempfile::tempdir().map_err(|error| format!("tempdir: {error}"))?;
    let path = dir.path().join("config");
    let bytes = serde_json::to_vec(doc).map_err(|error| format!("encode: {error}"))?;
    std::fs::write(&path, bytes).map_err(|error| format!("write: {error}"))?;
    Ok(http_engine_from_kubeconfig(&path, selected))
}

fn set_field(doc: &mut Value, section: &str, nested: &str, key: &str, val: Value) -> TestResult {
    let target = doc
        .get_mut(section)
        .and_then(|arr| arr.get_mut(0))
        .and_then(|entry| entry.get_mut(nested))
        .and_then(Value::as_object_mut)
        .ok_or_else(|| format!("missing {section}[0].{nested}"))?;
    target.insert(key.to_owned(), val);
    Ok(())
}

fn replace_nested(doc: &mut Value, section: &str, nested: &str, val: Value) -> TestResult {
    let target = doc
        .get_mut(section)
        .and_then(|arr| arr.get_mut(0))
        .and_then(Value::as_object_mut)
        .ok_or_else(|| format!("missing {section}[0]"))?;
    target.insert(nested.to_owned(), val);
    Ok(())
}

fn run_embedded_and_relative() -> TestResult {
    let pki = Pki::try_new()?;
    let doc = kube(&pki);
    check!(load(&doc, None)?.is_ok(), "embedded kubeconfig loads");
    let mut explicit = doc.clone();
    if let Some(obj) = explicit.as_object_mut() {
        obj.insert("current-context".to_owned(), json!("absent"));
    }
    check!(load(&explicit, Some("m1"))?.is_ok(), "explicit context");
    check!(load(&explicit, None)?.is_err(), "absent default context");
    let dir = tempfile::tempdir().map_err(|error| format!("tempdir: {error}"))?;
    std::fs::write(dir.path().join("ca.pem"), &pki.ca).map_err(|e| format!("ca: {e}"))?;
    std::fs::write(dir.path().join("client.pem"), &pki.client_cert)
        .map_err(|e| format!("cert: {e}"))?;
    std::fs::write(dir.path().join("key.pem"), &pki.client_key).map_err(|e| format!("key: {e}"))?;
    let mut files = doc;
    replace_nested(
        &mut files,
        "clusters",
        "cluster",
        json!({"server":"https://127.0.0.1:6443", "certificate-authority":"ca.pem"}),
    )?;
    replace_nested(
        &mut files,
        "users",
        "user",
        json!({"client-certificate":"client.pem", "client-key":"key.pem"}),
    )?;
    let path = dir.path().join("config.yaml");
    let yaml = serde_yaml_ng::to_string(&files).map_err(|e| format!("yaml: {e}"))?;
    std::fs::write(&path, yaml).map_err(|e| format!("write yaml: {e}"))?;
    check!(
        http_engine_from_kubeconfig(&path, None).is_ok(),
        "relative file credentials load"
    );
    Ok(())
}

fn build_rejected_cases(original: &Value) -> TestResult<Vec<Value>> {
    let mut cases = Vec::new();
    for server in [
        "http://127.0.0.1:6443",
        "https://user:secret@127.0.0.1",
        "https://127.0.0.1/prefix",
        "https://127.0.0.1?token=secret",
    ] {
        let mut doc = original.clone();
        set_field(&mut doc, "clusters", "cluster", "server", json!(server))?;
        cases.push(doc);
    }
    push_canary_fields(
        &mut cases,
        original,
        "users",
        "user",
        &[
            "exec",
            "auth-provider",
            "token",
            "tokenFile",
            "username",
            "password",
            "as",
        ],
    )?;
    push_canary_fields(
        &mut cases,
        original,
        "clusters",
        "cluster",
        &["tls-server-name", "proxy-url"],
    )?;
    cases.extend(build_extra_rejected_cases(original)?);
    Ok(cases)
}

fn push_canary_fields(
    cases: &mut Vec<Value>,
    original: &Value,
    section: &str,
    nested: &str,
    keys: &[&str],
) -> TestResult {
    for key in keys {
        let mut doc = original.clone();
        set_field(
            &mut doc,
            section,
            nested,
            key,
            json!("credential-canary-do-not-print"),
        )?;
        cases.push(doc);
    }
    Ok(())
}

fn build_extra_rejected_cases(original: &Value) -> TestResult<Vec<Value>> {
    let mut cases = Vec::new();
    let mut doc = original.clone();
    set_field(
        &mut doc,
        "clusters",
        "cluster",
        "insecure-skip-tls-verify",
        json!(true),
    )?;
    cases.push(doc);
    let mut doc = original.clone();
    set_field(&mut doc, "users", "user", "client-key", json!("extra.pem"))?;
    cases.push(doc);
    let mut doc = original.clone();
    set_field(
        &mut doc,
        "users",
        "user",
        "client-key-data",
        json!("invalid-base64 credential-canary-do-not-print"),
    )?;
    cases.push(doc);
    let mut doc = original.clone();
    let contexts = doc
        .get_mut("contexts")
        .and_then(Value::as_array_mut)
        .ok_or_else(|| "missing contexts".to_owned())?;
    if let Some(entry) = contexts.first().cloned() {
        contexts.push(entry);
    }
    cases.push(doc);
    let mut doc = original.clone();
    set_field(&mut doc, "contexts", "context", "user", json!("missing"))?;
    cases.push(doc);
    Ok(cases)
}

fn run_rejected() -> TestResult {
    let pki = Pki::try_new()?;
    let cases = build_rejected_cases(&kube(&pki))?;
    for doc in cases {
        let error = match load(&doc, None)? {
            Ok(_) => return Err("expected rejected kubeconfig".to_owned()),
            Err(error) => error,
        };
        check!(error.is_configuration(), "expected configuration error");
        check!(
            !format!("{error:?}").contains("credential-canary-do-not-print"),
            "debug must not leak canary"
        );
        check!(
            !error.to_string().contains(&pki.client_key),
            "display must not leak key"
        );
    }
    Ok(())
}

fn run_malformed_or_oversized() -> TestResult {
    let dir = tempfile::tempdir().map_err(|e| format!("tempdir: {e}"))?;
    let path = dir.path().join("config");
    std::fs::write(&path, "client-key: [credential-canary-do-not-print")
        .map_err(|e| format!("write malformed: {e}"))?;
    let error = match http_engine_from_kubeconfig(&path, None) {
        Ok(_) => return Err("expected malformed error".to_owned()),
        Err(error) => error,
    };
    check!(
        !error.to_string().contains("credential-canary-do-not-print"),
        "malformed error must not leak canary"
    );
    std::fs::write(&path, vec![b'x'; 4 * 1024 * 1024 + 1])
        .map_err(|e| format!("write oversized: {e}"))?;
    let error = match http_engine_from_kubeconfig(&path, None) {
        Ok(_) => return Err("expected oversized error".to_owned()),
        Err(error) => error,
    };
    check!(
        error.to_string().contains("exceeds 4 MiB"),
        "oversized error must mention limit"
    );
    Ok(())
}

#[test]
fn loads_embedded_and_relative_file_credentials_with_explicit_context() {
    let res = run_embedded_and_relative();
    assert!(res.is_ok(), "{res:?}");
}

#[test]
fn rejects_ambiguous_insecure_and_executable_credentials_without_leaking_material() {
    let res = run_rejected();
    assert!(res.is_ok(), "{res:?}");
}

#[test]
fn malformed_or_oversized_input_has_safe_diagnostics() {
    let res = run_malformed_or_oversized();
    assert!(res.is_ok(), "{res:?}");
}
