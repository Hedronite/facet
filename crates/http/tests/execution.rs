//! Integration tests for request execution, redirects, auth, and bounded responses.

use std::{collections::BTreeMap, io, time::Duration};

use probe_core::{
    Authentication, AuthenticationKind, AuthenticationValue, Body, FileReference, FormField,
    Header, MultipartPart, MultipartPartKind, MultipartValue, QueryParameter, RawBody, RawBodyKind,
    RequestBody,
};
use probe_http::{ExecutionOptions, HttpEngine};
use tokio::net::TcpListener;

#[path = "execution/support.rs"]
mod support;

use support::{TestResult, read_request, request, serve_once, temporary_path, write_response};

fn must_ok(result: TestResult) {
    assert!(
        result.is_ok(),
        "{}",
        result.err().map_or_else(String::new, |e| e.to_string())
    );
}

macro_rules! check {
    ($cond:expr, $msg:expr) => {
        if !$cond {
            return Err($msg.into());
        }
    };
}

fn header(name: &str, value: &str) -> Header {
    Header {
        name: name.to_owned(),
        value: value.to_owned(),
        disabled: false,
    }
}

fn disabled_header(name: &str, value: &str) -> Header {
    Header {
        name: name.to_owned(),
        value: value.to_owned(),
        disabled: true,
    }
}

fn query(name: &str, value: &str) -> QueryParameter {
    QueryParameter {
        name: name.to_owned(),
        value: value.to_owned(),
        disabled: false,
    }
}

fn form_field(name: &str, value: &str) -> FormField {
    FormField {
        name: name.to_owned(),
        value: value.to_owned(),
        disabled: false,
    }
}

#[tokio::test]
async fn ignores_enabled_parameters_without_names() {
    must_ok(run_ignores_unnamed().await);
}

async fn run_ignores_unnamed() -> TestResult {
    let (base_url, captured) = serve_once("200 OK", &[], b"ok").await?;
    let mut req = request("POST", format!("{base_url}/unnamed"));
    req.headers = vec![
        header("", "ignored"),
        header("   ", "ignored"),
        header("X-Valid", "sent"),
    ];
    req.query_parameters = vec![
        query("", "ignored"),
        query("   ", "ignored"),
        query("limit", "10"),
        query("flag", ""),
    ];
    req.body = Some(RequestBody::Single(Body::FormUrlEncoded(vec![
        form_field("", "ignored"),
        form_field("name", "Probe"),
    ])));
    HttpEngine::new()?
        .execute(&req, &ExecutionOptions::default())
        .await?;
    let cap = captured.await??;
    check!(
        cap.request_line == "POST /unnamed?limit=10&flag= HTTP/1.1",
        "request line"
    );
    check!(cap.header("x-valid") == Some("sent"), "x-valid");
    check!(
        cap.headers.iter().all(|(n, _)| !n.trim().is_empty()),
        "no empty headers"
    );
    check!(cap.body == b"name=Probe", "form body");
    Ok(())
}

#[tokio::test]
async fn ignores_multipart_parts_without_names() {
    must_ok(run_ignores_unnamed_multipart().await);
}

async fn run_ignores_unnamed_multipart() -> TestResult {
    let (base_url, captured) = serve_once("200 OK", &[], b"ok").await?;
    let mut req = request("POST", format!("{base_url}/upload"));
    req.body = Some(RequestBody::Single(Body::Multipart(vec![
        MultipartPart {
            name: String::new(),
            kind: MultipartPartKind::Text,
            value: MultipartValue::Single("ignored".to_owned()),
            content_type: None,
            disabled: false,
        },
        MultipartPart {
            name: "caption".to_owned(),
            kind: MultipartPartKind::Text,
            value: MultipartValue::Single("hello".to_owned()),
            content_type: None,
            disabled: false,
        },
    ])));
    HttpEngine::new()?
        .execute(&req, &ExecutionOptions::default())
        .await?;
    let body = String::from_utf8_lossy(&captured.await??.body).into_owned();
    check!(
        body.contains("name=\"caption\"") && body.contains("hello"),
        "caption present"
    );
    check!(
        !body.contains("name=\"\"") && !body.contains("ignored"),
        "empty ignored"
    );
    Ok(())
}

fn json_bearer_request(base_url: &str) -> probe_core::HttpRequest {
    let mut req = request("POST", format!("{base_url}/users/:userId?existing=yes"));
    req.headers = vec![
        header("X-Probe", "enabled"),
        disabled_header("X-Skipped", "disabled"),
    ];
    req.query_parameters = vec![query("search", "hello world")];
    req.path_parameters = vec![query("userId", "probe/user")];
    req.body = Some(RequestBody::Single(Body::Raw(RawBody {
        kind: RawBodyKind::Json,
        data: "{\"name\":\"Milo\"}".to_owned(),
    })));
    req.authentication = Some(Authentication {
        kind: AuthenticationKind::Bearer,
        properties: BTreeMap::from([(
            "token".to_owned(),
            AuthenticationValue::String("token-value".to_owned()),
        )]),
    });
    req
}

#[tokio::test]
async fn executes_json_with_headers_query_bearer_auth_and_response_metadata() {
    must_ok(run_json_bearer().await);
}

async fn run_json_bearer() -> TestResult {
    let hdrs = &[("X-Zeta", "last"), ("X-Alpha", "first")];
    let (base_url, captured) = serve_once("201 Created", hdrs, b"created").await?;
    let resp = HttpEngine::new()?
        .execute(
            &json_bearer_request(&base_url),
            &ExecutionOptions::default(),
        )
        .await?;
    let cap = captured.await??;
    check!(
        cap.request_line == "POST /users/probe%2Fuser?existing=yes&search=hello+world HTTP/1.1",
        "line"
    );
    check!(
        cap.header("x-probe") == Some("enabled") && cap.header("x-skipped").is_none(),
        "headers"
    );
    check!(
        cap.header("authorization") == Some("Bearer token-value"),
        "auth"
    );
    check!(
        cap.header("content-type") == Some("application/json") && cap.body == br#"{"name":"Milo"}"#,
        "body"
    );
    check!(
        resp.status == 201 && resp.reason == "Created" && resp.body == b"created" && resp.size == 7,
        "resp"
    );
    check!(
        resp.headers.first().map(|h| h.name.as_str()) == Some("connection")
            && resp.duration > Duration::ZERO,
        "meta"
    );
    Ok(())
}

#[tokio::test]
async fn strips_json_body_comments_before_sending() {
    must_ok(run_strip_comments().await);
}

async fn run_strip_comments() -> TestResult {
    let (base_url, captured) = serve_once("200 OK", &[], b"ok").await?;
    let mut req = request("POST", format!("{base_url}/comments"));
    req.body = Some(RequestBody::Single(Body::Raw(RawBody {
        kind: RawBodyKind::Json,
        data: "{\n  // line\n  \"url\": \"https://example.com/a//b\",\n  \"lit\": \"/* no */\",\n  /* block */\n  \"name\": \"Café\"\n}".to_owned(),
    })));
    HttpEngine::new()?
        .execute(&req, &ExecutionOptions::default())
        .await?;
    let body = String::from_utf8(captured.await??.body)?;
    check!(
        !body.contains("line") && !body.contains("block"),
        "comments stripped"
    );
    check!(
        body.contains(r#""url": "https://example.com/a//b""#)
            && body.contains(r#""lit": "/* no */""#)
            && body.contains(r#""name": "Café""#),
        "strings kept"
    );
    Ok(())
}

#[tokio::test]
async fn supports_all_phase_five_methods() {
    must_ok(run_all_methods().await);
}

async fn run_all_methods() -> TestResult {
    for method in ["GET", "POST", "PUT", "PATCH", "DELETE"] {
        let (base_url, captured) = serve_once("204 No Content", &[], b"").await?;
        let resp = HttpEngine::new()?
            .execute(
                &request(method, format!("{base_url}/method")),
                &ExecutionOptions::default(),
            )
            .await?;
        check!(resp.status == 204, "204");
        check!(
            captured.await??.request_line == format!("{method} /method HTTP/1.1"),
            method
        );
    }
    Ok(())
}

#[tokio::test]
async fn sends_urlencoded_forms_and_basic_auth() {
    must_ok(run_form_basic_auth().await);
}

async fn run_form_basic_auth() -> TestResult {
    let (base_url, captured) = serve_once("200 OK", &[], b"ok").await?;
    let mut req = request("POST", format!("{base_url}/form"));
    req.body = Some(RequestBody::Single(Body::FormUrlEncoded(vec![
        form_field("name", "Probe Client"),
        FormField {
            name: "skip".to_owned(),
            value: "true".to_owned(),
            disabled: true,
        },
    ])));
    req.authentication = Some(Authentication {
        kind: AuthenticationKind::Basic,
        properties: BTreeMap::from([
            (
                "username".to_owned(),
                AuthenticationValue::String("demo".to_owned()),
            ),
            (
                "password".to_owned(),
                AuthenticationValue::String("secret".to_owned()),
            ),
        ]),
    });
    HttpEngine::new()?
        .execute(&req, &ExecutionOptions::default())
        .await?;
    let cap = captured.await??;
    check!(
        cap.header("content-type") == Some("application/x-www-form-urlencoded"),
        "form ct"
    );
    check!(
        cap.header("authorization") == Some("Basic ZGVtbzpzZWNyZXQ="),
        "basic auth"
    );
    check!(cap.body == b"name=Probe+Client", "form body");
    Ok(())
}

#[tokio::test]
async fn sends_text_body_with_default_content_type() {
    must_ok(run_text_body().await);
}

async fn run_text_body() -> TestResult {
    let (base_url, captured) = serve_once("200 OK", &[], b"ok").await?;
    let mut req = request("PATCH", format!("{base_url}/text"));
    req.body = Some(RequestBody::Single(Body::Raw(RawBody {
        kind: RawBodyKind::Text,
        data: "plain text // keep this".to_owned(),
    })));
    HttpEngine::new()?
        .execute(&req, &ExecutionOptions::default())
        .await?;
    let cap = captured.await??;
    check!(
        cap.header("content-type") == Some("text/plain; charset=utf-8"),
        "text ct"
    );
    check!(cap.body == b"plain text // keep this", "text body");
    Ok(())
}

#[tokio::test]
async fn sends_multipart_text_and_file_parts_from_the_execution_base_directory() {
    must_ok(run_multipart_upload().await);
}

fn multipart_request(url: String, filename: String) -> probe_core::HttpRequest {
    let mut req = request("POST", url);
    req.body = Some(RequestBody::Single(Body::Multipart(vec![
        MultipartPart {
            name: "caption".to_owned(),
            kind: MultipartPartKind::Text,
            value: MultipartValue::Single("hello".to_owned()),
            content_type: None,
            disabled: false,
        },
        MultipartPart {
            name: "asset".to_owned(),
            kind: MultipartPartKind::File,
            value: MultipartValue::Single(filename),
            content_type: Some("text/plain".to_owned()),
            disabled: false,
        },
    ])));
    req
}

async fn run_multipart_upload() -> TestResult {
    let path = temporary_path("multipart.txt")?;
    std::fs::write(&path, b"file contents")?;
    let dir = path.parent().ok_or("missing parent")?.to_owned();
    let name = path
        .file_name()
        .ok_or("missing name")?
        .to_string_lossy()
        .into_owned();
    let (base_url, captured) = serve_once("200 OK", &[], b"uploaded").await?;
    let opts = ExecutionOptions {
        base_directory: Some(dir),
        ..ExecutionOptions::default()
    };
    HttpEngine::new()?
        .execute(
            &multipart_request(format!("{base_url}/upload"), name),
            &opts,
        )
        .await?;
    let cap = captured.await??;
    let body = String::from_utf8_lossy(&cap.body);
    check!(
        cap.header("content-type")
            .is_some_and(|v| v.starts_with("multipart/form-data; boundary=")),
        "ct"
    );
    check!(
        body.contains("caption") && body.contains("hello") && body.contains("file contents"),
        "parts"
    );
    std::fs::remove_file(path)?;
    Ok(())
}

#[tokio::test]
async fn streams_selected_file_body() {
    must_ok(run_stream_file_body().await);
}

async fn run_stream_file_body() -> TestResult {
    let path = temporary_path("body.txt")?;
    std::fs::write(&path, b"streamed body")?;
    let directory = path.parent().ok_or("missing parent")?.to_owned();
    let filename = path
        .file_name()
        .ok_or("missing name")?
        .to_string_lossy()
        .into_owned();
    let (base_url, captured) = serve_once("200 OK", &[], b"ok").await?;
    let mut req = request("PUT", format!("{base_url}/file"));
    req.body = Some(RequestBody::Single(Body::File(vec![FileReference {
        file_path: filename,
        content_type: "text/plain".to_owned(),
        selected: true,
    }])));
    let opts = ExecutionOptions {
        base_directory: Some(directory),
        ..ExecutionOptions::default()
    };
    HttpEngine::new()?.execute(&req, &opts).await?;
    let cap = captured.await??;
    check!(
        cap.header("content-type") == Some("text/plain") && cap.body == b"streamed body",
        "file body"
    );
    std::fs::remove_file(path)?;
    Ok(())
}

#[tokio::test]
async fn follows_or_returns_redirects_according_to_request_settings() {
    must_ok(run_redirects().await);
}

async fn spawn_redirect_server() -> TestResult<(
    std::net::SocketAddr,
    tokio::task::JoinHandle<io::Result<support::CapturedRequest>>,
)> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let handle = tokio::spawn(async move {
        let (mut first, _) = listener.accept().await?;
        read_request(&mut first).await?;
        write_response(
            &mut first,
            "302 Found",
            &[("Location".to_owned(), format!("http://{address}/final"))],
            b"",
        )
        .await?;
        let (mut second, _) = listener.accept().await?;
        let captured = read_request(&mut second).await?;
        write_response(&mut second, "200 OK", &[], b"final").await?;
        Ok(captured)
    });
    Ok((address, handle))
}

async fn run_redirects() -> TestResult {
    let (address, server) = spawn_redirect_server().await?;
    let mut following = request("GET", format!("http://{address}/redirect"));
    following.settings.max_redirects = Some(3);
    let resp = HttpEngine::new()?
        .execute(&following, &ExecutionOptions::default())
        .await?;
    check!(resp.status == 200 && resp.body == b"final", "followed");
    check!(
        server.await??.request_line == "GET /final HTTP/1.1",
        "final line"
    );
    let (base_url, captured) = serve_once(
        "302 Found",
        &[("Location", "http://127.0.0.1:1/unreachable")],
        b"redirect",
    )
    .await?;
    let mut not_following = request("GET", format!("{base_url}/redirect"));
    not_following.settings.follow_redirects = Some(false);
    check!(
        HttpEngine::new()?
            .execute(&not_following, &ExecutionOptions::default())
            .await?
            .status
            == 302,
        "302"
    );
    captured.await??;
    Ok(())
}

#[path = "execution/response.rs"]
mod response;
