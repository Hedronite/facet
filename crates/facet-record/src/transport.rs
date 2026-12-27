//! Explicit project kubeconfig loading for Facet's shared HTTP transport.
//! No ambient KUBECONFIG discovery, credential plugins, insecure TLS, or mutation
//! of canonical YAML. Diagnostics never include credential values or YAML text.

use std::{
    collections::BTreeMap,
    fs::File,
    io::Read,
    path::{Path, PathBuf},
};

use base64::{Engine as _, prelude::BASE64_STANDARD};
use probe_http::{ClusterTls, HttpEngine, HttpError};
use serde::Deserialize;
use serde_json::Value;

const MAX_FILE_BYTES: u64 = 4 * 1024 * 1024;

/// Builds the shared transport from an explicitly selected project kubeconfig.
/// Without `FACET_KUBECONFIG`, ordinary Facet HTTP behavior is unchanged.
/// `FACET_KUBE_CONTEXT` optionally selects a context within that one file.
///
/// # Errors
///
/// Returns [`HttpError::ClientConfiguration`] when environment selection or
/// kubeconfig validation fails.
pub fn http_engine_from_env() -> Result<HttpEngine, HttpError> {
    let Some((path, context)) = kube_selection_from_env()? else {
        return HttpEngine::new();
    };
    http_engine_from_kubeconfig(&path, context.as_deref())
}

/// Returns the Kubernetes API server URL from `FACET_KUBECONFIG` when set.
///
/// # Errors
///
/// Returns [`HttpError::ClientConfiguration`] when environment selection or
/// kubeconfig validation fails.
pub fn kube_api_base_from_env() -> Result<Option<String>, HttpError> {
    let Some((path, context)) = kube_selection_from_env()? else {
        return Ok(None);
    };
    let resolved = resolve_kubeconfig(&path, context.as_deref())?;
    Ok(Some(
        resolved.cluster.server.trim_end_matches('/').to_owned(),
    ))
}

fn kube_selection_from_env() -> Result<Option<(PathBuf, Option<String>)>, HttpError> {
    let Some(path) = std::env::var_os("FACET_KUBECONFIG") else {
        return Ok(None);
    };
    if path.is_empty() {
        return Err(config("FACET_KUBECONFIG is empty"));
    }
    let context = parse_kube_context(std::env::var("FACET_KUBE_CONTEXT"))?;
    Ok(Some((PathBuf::from(path), context)))
}

fn parse_kube_context(
    value: Result<String, std::env::VarError>,
) -> Result<Option<String>, HttpError> {
    match value {
        Ok(value) if !value.is_empty() => Ok(Some(value)),
        Ok(_) => Err(config("FACET_KUBE_CONTEXT is empty")),
        Err(std::env::VarError::NotPresent) => Ok(None),
        Err(_) => Err(config("FACET_KUBE_CONTEXT is not valid UTF-8")),
    }
}

/// Loads a single kubeconfig and creates a verified client-certificate engine.
/// This synchronous filesystem work belongs off the UI event thread.
///
/// # Errors
///
/// Returns [`HttpError::ClientConfiguration`] when the kubeconfig or any
/// referenced credential file is missing, oversized, invalid, or uses an
/// unsupported authentication mode.
pub fn http_engine_from_kubeconfig(
    path: &Path,
    selected: Option<&str>,
) -> Result<HttpEngine, HttpError> {
    let resolved = resolve_kubeconfig(path, selected)?;
    let base = path.parent().unwrap_or_else(|| Path::new("."));
    let ca = material(base, &resolved.cluster.ca_data, &resolved.cluster.ca_file)?;
    let cert = material(base, &resolved.user.cert_data, &resolved.user.cert_file)?;
    let key = material(base, &resolved.user.key_data, &resolved.user.key_file)?;
    let mut identity = cert;
    identity.push(b'\n');
    identity.extend_from_slice(&key);
    HttpEngine::with_cluster_tls(ClusterTls::from_pem(
        &resolved.cluster.server,
        &ca,
        &identity,
    )?)
}

struct ResolvedKube {
    cluster: Cluster,
    user: User,
}

fn resolve_kubeconfig(path: &Path, selected: Option<&str>) -> Result<ResolvedKube, HttpError> {
    let source = read_bounded(path)?;
    let kube: Kubeconfig =
        serde_yaml_ng::from_slice(&source).map_err(|_| config("invalid kubeconfig document"))?;
    if kube.api_version != "v1" || kube.kind != "Config" {
        return Err(config("kubeconfig requires apiVersion v1 and kind Config"));
    }
    let context_name = selected.unwrap_or(&kube.current_context);
    let context = unique(&kube.contexts, context_name, |entry| &entry.name)?;
    let cluster = unique(&kube.clusters, &context.context.cluster, |entry| {
        &entry.name
    })?
    .cluster
    .clone();
    let user = unique(&kube.users, &context.context.user, |entry| &entry.name)?
        .user
        .clone();
    validate_kube_profile(&cluster, &user)?;
    Ok(ResolvedKube { cluster, user })
}

fn validate_kube_profile(cluster: &Cluster, user: &User) -> Result<(), HttpError> {
    if cluster.insecure_skip_tls_verify || !cluster.extra.is_empty() || !user.extra.is_empty() {
        return Err(config(
            "unsupported kubeconfig transport/authentication: use verified CA and client certificate/key; exec, auth-provider, bearer tokens, proxies, TLS-name overrides and impersonation are not supported by this profile",
        ));
    }
    Ok(())
}

fn unique<'a, T>(
    entries: &'a [T],
    selected: &str,
    name: impl Fn(&T) -> &str,
) -> Result<&'a T, HttpError> {
    if selected.is_empty() {
        return Err(config(
            "kubeconfig context, cluster and user names must be nonempty",
        ));
    }
    let mut matches = entries.iter().filter(|entry| name(entry) == selected);
    let found = matches
        .next()
        .ok_or_else(|| config("selected kubeconfig context, cluster or user is missing"))?;
    if matches.next().is_some() {
        return Err(config("selected kubeconfig name is duplicated"));
    }
    Ok(found)
}

fn material(
    base: &Path,
    data: &Option<String>,
    file: &Option<PathBuf>,
) -> Result<Vec<u8>, HttpError> {
    match (data, file) {
        (Some(data), None) => BASE64_STANDARD
            .decode(data)
            .map_err(|_| config("invalid base64 credential data in kubeconfig")),
        (None, Some(file)) => read_bounded(&base.join(file)),
        _ => Err(config(
            "kubeconfig requires exactly one data or file source for each CA, client certificate and private key",
        )),
    }
}

fn read_bounded(path: &Path) -> Result<Vec<u8>, HttpError> {
    let file = File::open(path)
        .map_err(|_| config("cannot open kubeconfig or referenced credential file"))?;
    let mut bytes = Vec::new();
    file.take(MAX_FILE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| config("cannot read kubeconfig or referenced credential file"))?;
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return Err(config("kubeconfig or credential file exceeds 4 MiB"));
    }
    Ok(bytes)
}

fn config(message: &str) -> HttpError {
    HttpError::ClientConfiguration(message.to_owned())
}

#[derive(Deserialize)]
#[serde(rename_all = "kebab-case")]
struct Kubeconfig {
    #[serde(rename = "apiVersion")]
    api_version: String,
    kind: String,
    #[serde(default)]
    current_context: String,
    clusters: Vec<NamedCluster>,
    users: Vec<NamedUser>,
    contexts: Vec<NamedContext>,
}
#[derive(Deserialize)]
struct NamedCluster {
    name: String,
    cluster: Cluster,
}
#[derive(Deserialize)]
struct NamedUser {
    name: String,
    user: User,
}
#[derive(Deserialize)]
struct NamedContext {
    name: String,
    context: Context,
}
#[derive(Deserialize)]
struct Context {
    cluster: String,
    user: String,
}
#[derive(Deserialize, Clone)]
struct Cluster {
    server: String,
    #[serde(default, rename = "certificate-authority-data")]
    ca_data: Option<String>,
    #[serde(default, rename = "certificate-authority")]
    ca_file: Option<PathBuf>,
    #[serde(default, rename = "insecure-skip-tls-verify")]
    insecure_skip_tls_verify: bool,
    #[serde(flatten)]
    extra: BTreeMap<String, Value>,
}
#[derive(Deserialize, Clone)]
struct User {
    #[serde(default, rename = "client-certificate-data")]
    cert_data: Option<String>,
    #[serde(default, rename = "client-certificate")]
    cert_file: Option<PathBuf>,
    #[serde(default, rename = "client-key-data")]
    key_data: Option<String>,
    #[serde(default, rename = "client-key")]
    key_file: Option<PathBuf>,
    #[serde(flatten)]
    extra: BTreeMap<String, Value>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unique_and_material_enforce_required_invariants() {
        let items = vec!["a", "b", "b"];
        assert!(unique(&items, "", |s| s).is_err());
        assert_eq!(unique(&items, "a", |s| s).ok().copied(), Some("a"));
        assert!(unique(&items, "missing", |s| s).is_err());
        assert!(unique(&items, "b", |s| s).is_err());
        assert!(material(Path::new("."), &Some("!!!".to_owned()), &None).is_err());
        assert!(material(Path::new("."), &None, &None).is_err());
        assert_eq!(
            material(Path::new("."), &Some("b2s=".to_owned()), &None).ok(),
            Some(b"ok".to_vec())
        );
    }

    #[test]
    fn resolve_kubeconfig_rejects_bad_docs_and_unsupported_fields() {
        let Ok(tmp) = tempfile::tempdir() else {
            return;
        };
        let bad = tmp.path().join("bad.yml");
        assert!(
            std::fs::write(
                &bad,
                "apiVersion: v2\nkind: Config\nclusters: []\nusers: []\ncontexts: []\n"
            )
            .is_ok()
        );
        assert!(resolve_kubeconfig(&bad, None).is_err());
        assert!(std::fs::write(&bad, "not: [valid").is_ok());
        assert!(resolve_kubeconfig(&bad, None).is_err());
        let missing = tmp.path().join("missing.yml");
        assert!(read_bounded(&missing).is_err());
        assert!(kube_selection_from_env().is_ok());
    }

    #[test]
    fn parse_kube_context_handles_all_env_states() {
        assert_eq!(
            super::parse_kube_context(Ok("m1".to_owned())).ok(),
            Some(Some("m1".to_owned()))
        );
        assert!(super::parse_kube_context(Ok(String::new())).is_err());
        assert_eq!(
            super::parse_kube_context(Err(std::env::VarError::NotPresent)).ok(),
            Some(None)
        );
        let bad = std::ffi::OsString::from(String::new());
        assert!(super::parse_kube_context(Err(std::env::VarError::NotUnicode(bad))).is_err());
    }

    #[test]
    fn kube_api_base_from_env_returns_configured_server() {
        if std::env::var_os("FACET_KUBE_SUBPROC").is_some() {
            assert_eq!(
                kube_api_base_from_env().ok().flatten().as_deref(),
                Some("https://127.0.0.1:6443")
            );
            return;
        }
        run_kube_subproc();
    }

    fn run_kube_subproc() {
        let Ok(tmp) = tempfile::tempdir() else {
            return;
        };
        let Some(cfg) = write_test_kubeconfig(tmp.path()) else {
            return;
        };
        let Ok(exe) = std::env::current_exe() else {
            return;
        };
        let out = std::process::Command::new(exe)
            .args([
                "--exact",
                "transport::tests::kube_api_base_from_env_returns_configured_server",
                "--nocapture",
            ])
            .env("FACET_KUBE_SUBPROC", "1")
            .env("FACET_KUBECONFIG", &cfg)
            .env_remove("FACET_KUBE_CONTEXT")
            .output();
        assert!(out.is_ok_and(|o| o.status.success()), "kube subproc failed");
    }

    fn write_test_kubeconfig(dir: &std::path::Path) -> Option<PathBuf> {
        use base64::{Engine as _, prelude::BASE64_STANDARD};
        use rcgen::{BasicConstraints, CertificateParams, DnType, IsCa, KeyPair, KeyUsagePurpose};
        let mut params = CertificateParams::default();
        params.distinguished_name.push(DnType::CommonName, "ca");
        params.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
        params.key_usages = vec![KeyUsagePurpose::KeyCertSign];
        let key = KeyPair::generate().ok()?;
        let cert = params.self_signed(&key).ok()?;
        let ca = BASE64_STANDARD.encode(cert.pem());
        let ck = BASE64_STANDARD.encode(key.serialize_pem());
        let doc = serde_json::json!({
            "apiVersion": "v1", "kind": "Config", "current-context": "m1",
            "clusters": [{"name": "c", "cluster": {"server": "https://127.0.0.1:6443/", "certificate-authority-data": ca}}],
            "users": [{"name": "u", "user": {"client-certificate-data": ca, "client-key-data": ck}}],
            "contexts": [{"name": "m1", "context": {"cluster": "c", "user": "u"}}]
        });
        let path = dir.join("config");
        std::fs::write(&path, serde_json::to_vec(&doc).ok()?).ok()?;
        Some(path)
    }
}
