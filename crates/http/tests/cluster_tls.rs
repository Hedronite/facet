//! Integration tests for origin-scoped mutual-TLS client configuration.

use probe_core::{Header, HttpRequest};
use probe_http::{ClusterTls, ExecutionOptions, HttpEngine};
use rcgen::{
    BasicConstraints, CertificateParams, DnType, ExtendedKeyUsagePurpose, IsCa, Issuer, KeyPair,
    KeyUsagePurpose,
};
use rustls::{
    RootCertStore, ServerConfig,
    pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject},
    server::WebPkiClientVerifier,
};
use std::{sync::Arc, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
    task::JoinHandle,
};
use tokio_rustls::TlsAcceptor;

type Captures = Vec<(Vec<u8>, String)>;
type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

struct Pki {
    ca: String,
    server_cert: String,
    server_key: String,
    client_cert: String,
    client_key: String,
}

impl Pki {
    fn try_new(names: &[&str]) -> TestResult<Self> {
        let mut ca_params = CertificateParams::default();
        ca_params
            .distinguished_name
            .push(DnType::CommonName, "test-cluster-ca");
        ca_params.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
        ca_params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
        let ca_key = KeyPair::generate()?;
        let ca_cert = ca_params.self_signed(&ca_key)?;
        let issuer = Issuer::from_params(&ca_params, &ca_key);
        let (server_cert, server_key) = issue_cert(
            &issuer,
            "test-server",
            names.iter().map(|v| (*v).to_owned()).collect(),
            ExtendedKeyUsagePurpose::ServerAuth,
        )?;
        let (client_cert, client_key) = issue_cert(
            &issuer,
            "facet-test",
            Vec::new(),
            ExtendedKeyUsagePurpose::ClientAuth,
        )?;
        Ok(Self {
            ca: ca_cert.pem(),
            server_cert,
            server_key,
            client_cert,
            client_key,
        })
    }

    fn client_pem(&self) -> String {
        format!("{}\n{}", self.client_cert, self.client_key)
    }
}

fn issue_cert(
    issuer: &Issuer<'_, &KeyPair>,
    common_name: &str,
    names: Vec<String>,
    usage: ExtendedKeyUsagePurpose,
) -> TestResult<(String, String)> {
    let mut params = CertificateParams::new(names)?;
    params
        .distinguished_name
        .push(DnType::CommonName, common_name);
    params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
    params.extended_key_usages = vec![usage];
    let key = KeyPair::generate()?;
    let cert = params.signed_by(&key, issuer)?;
    Ok((cert.pem(), key.serialize_pem()))
}

fn must_ok(result: TestResult) {
    assert!(
        result.is_ok(),
        "{}",
        result.err().map_or_else(String::new, |e| e.to_string())
    );
}

fn build_server_config(pki: &Pki) -> TestResult<ServerConfig> {
    let mut roots = RootCertStore::empty();
    roots.add(CertificateDer::from_pem_slice(pki.ca.as_bytes())?)?;
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let verifier =
        WebPkiClientVerifier::builder_with_provider(Arc::new(roots), Arc::clone(&provider))
            .build()?;
    Ok(ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()?
        .with_client_cert_verifier(verifier)
        .with_single_cert(
            vec![CertificateDer::from_pem_slice(pki.server_cert.as_bytes())?],
            PrivateKeyDer::from_pem_slice(pki.server_key.as_bytes())?,
        )?)
}

async fn server(
    pki: &Pki,
    responses: Vec<String>,
) -> TestResult<(String, JoinHandle<Result<Captures, String>>)> {
    let config = build_server_config(pki)?;
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("https://{}", listener.local_addr()?);
    let task = tokio::spawn(async move {
        tokio::time::timeout(Duration::from_secs(5), async {
            let acceptor = TlsAcceptor::from(Arc::new(config));
            let mut captured = Vec::new();
            for response in responses {
                let (socket, _) = listener.accept().await.map_err(|e| e.to_string())?;
                let mut stream = acceptor.accept(socket).await.map_err(|e| e.to_string())?;
                let peer = stream
                    .get_ref()
                    .1
                    .peer_certificates()
                    .and_then(|certs| certs.first())
                    .ok_or_else(|| "missing peer certificate".to_owned())?
                    .to_vec();
                let raw = read_http_head(&mut stream).await?;
                captured.push((peer, raw));
                stream
                    .write_all(response.as_bytes())
                    .await
                    .map_err(|e| e.to_string())?;
                stream.shutdown().await.map_err(|e| e.to_string())?;
            }
            Ok(captured)
        })
        .await
        .map_err(|e| e.to_string())?
    });
    Ok((url, task))
}

async fn read_http_head(
    stream: &mut tokio_rustls::server::TlsStream<tokio::net::TcpStream>,
) -> Result<String, String> {
    let mut request = Vec::new();
    while !request.ends_with(b"\r\n\r\n") {
        request.push(stream.read_u8().await.map_err(|e| e.to_string())?);
        if request.len() > 8192 {
            return Err("oversized request".into());
        }
    }
    String::from_utf8(request).map_err(|e| e.to_string())
}

fn ok_response() -> String {
    "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok".into()
}

fn get_request(url: String) -> HttpRequest {
    HttpRequest {
        method: Some("GET".into()),
        url: Some(url),
        ..Default::default()
    }
}

fn make_engine(url: &str, pki: &Pki) -> TestResult<HttpEngine> {
    Ok(HttpEngine::with_cluster_tls(ClusterTls::from_pem(
        url,
        pki.ca.as_bytes(),
        pki.client_pem().as_bytes(),
    )?)?)
}

macro_rules! check {
    ($cond:expr, $msg:expr) => {
        if !$cond {
            return Err($msg.into());
        }
    };
}

#[tokio::test]
async fn verifies_server_and_sends_the_client_certificate_without_request_secrets() {
    must_ok(
        async {
            let pki = Pki::try_new(&["127.0.0.1"])?;
            let (url, task) = server(&pki, vec![ok_response()]).await?;
            let client = make_engine(&url, &pki)?;
            let debug = format!("{client:?}");
            check!(!debug.contains("PRIVATE KEY"), "debug leaked key header");
            check!(!debug.contains(&pki.client_key), "debug leaked key");
            let resp = client
                .execute(
                    &get_request(format!("{url}/api")),
                    &ExecutionOptions::default(),
                )
                .await?;
            check!(resp.status == 200, "status 200");
            let requests = task.await??;
            let first = requests.first().ok_or("expected request")?;
            let expected_cert =
                CertificateDer::from_pem_slice(pki.client_cert.as_bytes())?.to_vec();
            check!(first.0 == expected_cert, "peer cert mismatch");
            check!(first.1.starts_with("GET /api HTTP/1.1"), "request line");
            check!(
                !first.1.to_lowercase().contains("authorization"),
                "no auth header"
            );
            check!(!first.1.contains("PRIVATE KEY"), "no key in request");
            Ok(())
        }
        .await,
    );
}

#[tokio::test]
async fn rejects_foreign_ca_client_and_wrong_hostname() {
    must_ok(
        async {
            for case in ["ca", "client", "hostname"] {
                let san = if case == "hostname" {
                    &["localhost"]
                } else {
                    &["127.0.0.1"]
                };
                let pki = Pki::try_new(san)?;
                let other = Pki::try_new(&["127.0.0.1"])?;
                let (url, task) = server(&pki, vec![ok_response()]).await?;
                let ca = if case == "ca" { &other.ca } else { &pki.ca };
                let id = if case == "client" {
                    other.client_pem()
                } else {
                    pki.client_pem()
                };
                let tls = ClusterTls::from_pem(&url, ca.as_bytes(), id.as_bytes())?;
                let client = HttpEngine::with_cluster_tls(tls)?;
                let res = client
                    .execute(&get_request(url), &ExecutionOptions::default())
                    .await;
                check!(res.is_err(), case);
                check!(task.await?.is_err(), case);
            }
            Ok(())
        }
        .await,
    );
}

#[tokio::test]
async fn refuses_out_of_scope_urls_and_conflicting_headers_before_connecting() {
    must_ok(run_refuses_out_of_scope().await);
}

async fn run_refuses_out_of_scope() -> TestResult {
    let pki = Pki::try_new(&["127.0.0.1"])?;
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let port = listener.local_addr()?.port();
    let url = format!("https://{}", listener.local_addr()?);
    let client = make_engine(&url, &pki)?;
    for foreign in [
        url.replace("https:", "http:"),
        format!("https://localhost:{port}/"),
        url.replace("https://", "https://name:password@"),
    ] {
        let err = client
            .execute(&get_request(foreign), &ExecutionOptions::default())
            .await
            .err()
            .ok_or("expected err")?;
        check!(err.is_configuration(), "foreign URL must be config error");
    }
    assert_headers_refused(&client, &url).await?;
    check!(
        tokio::time::timeout(Duration::from_millis(100), listener.accept())
            .await
            .is_err(),
        "must not connect"
    );
    Ok(())
}

async fn assert_headers_refused(client: &HttpEngine, url: &str) -> TestResult {
    for name in [
        "Authorization",
        "Host",
        "Proxy-Authorization",
        "Impersonate-User",
    ] {
        let mut req = get_request(url.to_owned());
        req.headers.push(Header {
            name: name.into(),
            value: "not-sent".into(),
            disabled: false,
        });
        let err = client
            .execute(&req, &ExecutionOptions::default())
            .await
            .err()
            .ok_or("expected err")?;
        check!(err.is_configuration(), name);
    }
    Ok(())
}

#[tokio::test]
async fn permits_same_origin_redirects_but_never_connects_to_a_foreign_target() {
    must_ok(
        async {
            let pki = Pki::try_new(&["127.0.0.1"])?;
            let redirect = "HTTP/1.1 302 Found\r\nLocation: /next\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_owned();
            let (url, task) = server(&pki, vec![redirect, ok_response()]).await?;
            let client = make_engine(&url, &pki)?;
            let mut req = get_request(url);
            req.settings.max_redirects = Some(2);
            check!(client.execute(&req, &ExecutionOptions::default()).await?.status == 200, "200");
            let captured = task.await??;
            check!(captured.get(1).is_some_and(|c| c.1.starts_with("GET /next HTTP/1.1")), "redirected");
            let target = TcpListener::bind("127.0.0.1:0").await?;
            let escape = format!("HTTP/1.1 302 Found\r\nLocation: https://{}/escape\r\nContent-Length: 0\r\nConnection: close\r\n\r\n", target.local_addr()?);
            let (url, task) = server(&pki, vec![escape]).await?;
            let client = make_engine(&url, &pki)?;
            check!(client.execute(&get_request(url), &ExecutionOptions::default()).await.is_err(), "escape rejected");
            check!(task.await??.len() == 1, "one request");
            check!(tokio::time::timeout(Duration::from_millis(100), target.accept()).await.is_err(), "never reached target");
            Ok(())
        }
        .await,
    );
}
