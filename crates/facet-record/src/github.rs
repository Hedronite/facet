use probe_core::{Body, HttpRequest, RequestBody, TransportLock};
use probe_http::{HttpError, HttpResponse, ResponseHeader};
use std::process::{Command, Output, Stdio};
use std::time::Instant;
use zeroize::Zeroizing;

use crate::SENSITIVE_HEADERS;
use crate::child::{self, ChildError, Program};
use crate::hydrate::Hydration;

/// Supplies `githubToken` only for a request whose YAML explicitly references it.
/// The token comes from `gh`'s credential store and never enters YAML or Lattice.
///
/// # Errors
///
/// Returns [`ChildError`] when subprocess execution is disabled or when
/// `FACET_GH` is set to an invalid path.
pub fn auth_token_for(
    request: &HttpRequest,
    overrides: &[(String, String)],
) -> Result<Option<Zeroizing<String>>, ChildError> {
    if !wants_github_token(request, overrides) {
        return Ok(None);
    }
    let Some(output) = child::output(Program::Gh, ["auth", "token"])? else {
        return Ok(None);
    };
    Ok(parse_token_output(&output))
}

fn references_github_token(request: &HttpRequest) -> bool {
    request.headers.iter().any(|header| {
        header.name.eq_ignore_ascii_case("authorization")
            && header.value.contains("{{githubToken}}")
    })
}

fn overrides_github_token(overrides: &[(String, String)]) -> bool {
    overrides
        .iter()
        .any(|(name, value)| name == "githubToken" && !value.is_empty())
}

fn parse_token_output(output: &Output) -> Option<Zeroizing<String>> {
    if !output.status.success() {
        return None;
    }
    let token = String::from_utf8(output.stdout.clone()).ok()?;
    let token = token.trim().to_owned();
    (!token.is_empty()).then(|| Zeroizing::new(token))
}

/// Failure while resolving a request-scoped `githubToken`.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum GitHubTokenError {
    /// `githubToken` was requested for a URL outside `https://api.github.com`.
    HostRefused {
        /// Refused host, without userinfo, port, or path.
        host: Option<String>,
    },
    /// Subprocess execution was disabled, or `gh` could not be resolved.
    Subprocess(ChildError),
}

impl GitHubTokenError {
    /// Stable programmatic category.
    #[must_use]
    pub fn category(&self) -> &'static str {
        match self {
            Self::HostRefused { .. } => "github_token_host_refused",
            Self::Subprocess(error) => error.category(),
        }
    }

    /// Refused host, when one could be parsed from the URL.
    #[must_use]
    pub fn host(&self) -> Option<&str> {
        match self {
            Self::HostRefused { host } => host.as_deref(),
            Self::Subprocess(_) => None,
        }
    }
}

impl std::fmt::Display for GitHubTokenError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::HostRefused { host: Some(host) } => write!(
                formatter,
                "githubToken from gh is sent only to https://api.github.com, not to {host}"
            ),
            Self::HostRefused { host: None } => {
                formatter.write_str("githubToken from gh is sent only to https://api.github.com")
            }
            Self::Subprocess(error) => error.fmt(formatter),
        }
    }
}

impl std::error::Error for GitHubTokenError {}

/// Supplies `githubToken` from `gh` for a request that explicitly references it.
///
/// The rendered URL must be exactly `https://api.github.com` (port 443 or
/// absent, no userinfo); a foreign host is refused before any spawn. A
/// passing request becomes a locked secret request, and the token value is
/// added to `hydration.redact`. With child processes disabled
/// (`FACET_NO_SUBPROCESS` or [`crate::child::disable`]), it fails
/// `subprocess_disabled` before anything is sent.
///
/// # Errors
///
/// Returns [`GitHubTokenError::HostRefused`] for a non-GitHub URL and
/// [`GitHubTokenError::Subprocess`] when subprocess execution is disabled
/// or `gh` cannot be resolved.
pub fn add_github_token(
    request: &HttpRequest,
    rendered_url: &str,
    overrides: &mut Vec<(String, String)>,
    hydration: &mut Hydration,
) -> Result<(), GitHubTokenError> {
    if !wants_github_token(request, overrides) {
        return Ok(());
    }
    ensure_github_host(rendered_url)?;
    mark_secret_request(hydration);
    if child::disabled() {
        return Err(GitHubTokenError::Subprocess(ChildError::Disabled));
    }
    fetch_and_register_token(request, overrides, hydration)
}

fn wants_github_token(request: &HttpRequest, overrides: &[(String, String)]) -> bool {
    references_github_token(request) && !overrides_github_token(overrides)
}

fn ensure_github_host(url: &str) -> Result<(), GitHubTokenError> {
    if is_github_api(url) {
        Ok(())
    } else {
        Err(GitHubTokenError::HostRefused {
            host: url_host(url).map(str::to_owned),
        })
    }
}

fn mark_secret_request(hydration: &mut Hydration) {
    if !hydration.lock.is_locked() {
        hydration.lock = TransportLock::SecretReferenced;
    }
    hydration.references_secret = true;
}

fn fetch_and_register_token(
    request: &HttpRequest,
    overrides: &mut Vec<(String, String)>,
    hydration: &mut Hydration,
) -> Result<(), GitHubTokenError> {
    let token = auth_token_for(request, overrides).map_err(GitHubTokenError::Subprocess)?;
    if let Some(token) = token {
        overrides.push(("githubToken".to_owned(), token.to_string()));
        hydration.redact.push(token);
        hydration.hydrated.push("githubToken".to_owned());
        hydration.source = Some("gh");
    }
    Ok(())
}

/// `https://api.github.com`, ignoring ASCII case, with no userinfo, port
/// 443 or none, and nothing after the authority but a path, query or fragment.
fn is_github_api(url: &str) -> bool {
    const ORIGIN: &str = "https://api.github.com";
    let Some(origin) = url.get(..ORIGIN.len()) else {
        return false;
    };
    if !origin.eq_ignore_ascii_case(ORIGIN) {
        return false;
    }
    let Some(rest) = url.get(ORIGIN.len()..) else {
        return false;
    };
    let rest = rest.strip_prefix(":443").unwrap_or(rest);
    rest.is_empty() || rest.starts_with(['/', '?', '#'])
}

/// The host of `url`: the authority without userinfo or port, or `None`.
fn url_host(url: &str) -> Option<&str> {
    let (_, rest) = url.split_once("://")?;
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let host = authority
        .rsplit_once('@')
        .map_or(authority, |(_, host)| host);
    let host = match host.rfind(':') {
        Some(colon) if host.get(colon..).is_some_and(|tail| !tail.contains(']')) => {
            host.get(..colon).unwrap_or(host)
        }
        _ => host,
    };
    (!host.is_empty()).then_some(host)
}

/// Runs a GitHub collection request through `gh` when native HTTP failed.
/// A successful exchange is returned as an ordinary `HttpResponse`, so the
/// existing recorder writes it exactly like a native response.
///
/// Never for a locked send: a `lock` other than
/// [`probe_core::TransportLock::Open`] means the native error stands. It
/// never puts a header named in `SENSITIVE_HEADERS` on argv, nor a header
/// whose value holds a value in `known`; a body carrying a known value
/// does not travel to a child's stdin at all. The disable switch, or a
/// refused `gh` path, keeps the fallback out entirely.
pub fn api_fallback(
    request: &HttpRequest,
    lock: TransportLock,
    known: &[Zeroizing<String>],
) -> Option<Result<HttpResponse, HttpError>> {
    if lock.is_locked() {
        return None;
    }
    let url = request.url.as_deref()?;
    let endpoint = github_api_path(url)?;
    let body = request_body(request);
    if body
        .as_deref()
        .is_some_and(|body| contains_a_known_value(body, known))
    {
        return None;
    }
    let gh = child::child(Program::Gh).ok()??;
    run_gh_command(&gh, request, endpoint, known, body)
}

fn write_stdin_body(stdin: Option<std::process::ChildStdin>, body: &str) {
    if let Some(mut pipe) = stdin {
        std::io::Write::write_all(&mut pipe, body.as_bytes()).ok();
    }
}

fn run_gh_command(
    gh: &child::Child,
    request: &HttpRequest,
    endpoint: &str,
    known: &[Zeroizing<String>],
    body: Option<String>,
) -> Option<Result<HttpResponse, HttpError>> {
    let url = request.url.as_deref().unwrap_or("");
    let stdin_body = if body.is_some() {
        StdinBody::Present
    } else {
        StdinBody::Absent
    };
    let mut command = build_api_command(gh, request, endpoint, known, stdin_body);
    let started = Instant::now();
    let mut running = command.spawn().ok()?;
    if let Some(body) = body {
        write_stdin_body(running.stdin.take(), &body);
    }
    let output = match running.wait_with_output() {
        Ok(output) => output,
        Err(error) => return Some(Err(HttpError::Transport(error.to_string()))),
    };
    Some(response_from_output(url, started, output))
}

fn should_forward_header(header: &probe_core::Header, known: &[Zeroizing<String>]) -> bool {
    !SENSITIVE_HEADERS
        .iter()
        .any(|name| header.name.eq_ignore_ascii_case(name))
        && !contains_a_known_value(&header.value, known)
}

#[derive(Clone, Copy)]
enum StdinBody {
    Present,
    Absent,
}

fn build_api_command(
    gh: &child::Child,
    request: &HttpRequest,
    endpoint: &str,
    known: &[Zeroizing<String>],
    stdin_body: StdinBody,
) -> Command {
    let method = request.method.as_deref().unwrap_or("GET");
    let mut command = gh.command();
    command
        .arg("api")
        .arg(if endpoint.is_empty() { "/" } else { endpoint })
        .arg("--method")
        .arg(method)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for header in request
        .headers
        .iter()
        .filter(|header| should_forward_header(header, known))
    {
        command
            .arg("--header")
            .arg(format!("{}: {}", header.name, header.value));
    }
    if matches!(stdin_body, StdinBody::Present) {
        // The only stdin a child ever reads: an unlocked, known-value-free
        // body, because `gh api --input -` takes it off argv.
        command.arg("--input").arg("-").stdin(Stdio::piped());
    }
    command
}

fn response_from_output(
    url: &str,
    started: Instant,
    output: Output,
) -> Result<HttpResponse, HttpError> {
    if !output.status.success() {
        let message = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        return Err(HttpError::Transport(if message.is_empty() {
            "gh api failed".to_owned()
        } else {
            message
        }));
    }
    Ok(HttpResponse {
        status: 200,
        reason: "OK".to_owned(),
        url: url.to_owned(),
        duration: started.elapsed(),
        size: output.stdout.len(),
        headers: vec![ResponseHeader {
            name: "content-type".to_owned(),
            value: "application/json".to_owned(),
        }],
        body: output.stdout,
        body_complete: true,
        body_file: None,
        body_retention_error: None,
    })
}

/// The path part of a `https://api.github.com` URL, or `None` for anything
/// else: scheme and host match the origin exactly (ignoring ASCII case),
/// the port is 443 or absent, and nothing follows the authority but a
/// path, query or fragment.
fn github_api_path(url: &str) -> Option<&str> {
    const ORIGIN: &str = "https://api.github.com";
    let origin = url.get(..ORIGIN.len())?;
    if !origin.eq_ignore_ascii_case(ORIGIN) {
        return None;
    }
    let rest = url.get(ORIGIN.len()..)?;
    let rest = rest.strip_prefix(":443").unwrap_or(rest);
    (rest.is_empty() || rest.starts_with(['/', '?', '#'])).then_some(rest)
}

/// Whether any non-empty value in `known` occurs in `text`. An empty value
/// can never match.
fn contains_a_known_value(text: &str, known: &[Zeroizing<String>]) -> bool {
    known.iter().any(|known| {
        let known = known.as_str();
        !known.is_empty() && text.contains(known)
    })
}

fn request_body(request: &HttpRequest) -> Option<String> {
    match request.body.as_ref()? {
        RequestBody::Single(Body::Raw(body)) => Some(body.data.clone()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use probe_core::{Header, RawBody, RawBodyKind};

    #[test]
    fn github_api_path_accepts_exact_origin_only() {
        assert_eq!(github_api_path("https://api.github.com"), Some(""));
        assert_eq!(
            github_api_path("https://API.GITHUB.COM:443/repos"),
            Some("/repos")
        );
        assert_eq!(github_api_path("https://api.github.com?a=1"), Some("?a=1"));
        assert_eq!(github_api_path("https://api.github.com.evil/x"), None);
        assert_eq!(github_api_path("http://api.github.com/x"), None);
        assert_eq!(github_api_path("https://api.github.com:8443/x"), None);
    }

    #[test]
    fn token_reference_override_and_known_value_guards_work() {
        let mut req = HttpRequest::default();
        assert!(!references_github_token(&req));
        req.headers.push(Header {
            name: "Authorization".to_owned(),
            value: "Bearer {{githubToken}}".to_owned(),
            disabled: false,
        });
        assert!(references_github_token(&req));
        assert!(!overrides_github_token(&[(
            "githubToken".to_owned(),
            String::new()
        )]));
        assert!(overrides_github_token(&[(
            "githubToken".to_owned(),
            "tok".to_owned()
        )]));
        let known = [
            Zeroizing::new("secret-val".to_owned()),
            Zeroizing::new(String::new()),
        ];
        assert!(contains_a_known_value("x secret-val y", &known));
        assert!(!contains_a_known_value("clean", &known));
        req.body = Some(RequestBody::Single(Body::Raw(RawBody {
            kind: RawBodyKind::Json,
            data: "{}".to_owned(),
        })));
        assert_eq!(request_body(&req).as_deref(), Some("{}"));
        assert!(api_fallback(&req, TransportLock::SecretReferenced, &known).is_none());
    }

    #[cfg(unix)]
    fn mock_output(code: i32, stdout: &[u8], stderr: &[u8]) -> std::process::Output {
        use std::os::unix::process::ExitStatusExt;
        std::process::Output {
            status: std::process::ExitStatus::from_raw(code),
            stdout: stdout.to_vec(),
            stderr: stderr.to_vec(),
        }
    }

    #[cfg(unix)]
    #[test]
    fn response_from_output_maps_failures_and_success() {
        let now = std::time::Instant::now();
        let err = super::response_from_output(
            "https://api.github.com/",
            now,
            mock_output(256, b"", b"rate limit"),
        );
        assert!(
            err.err()
                .is_some_and(|e| e.to_string().contains("rate limit"))
        );
        let err =
            super::response_from_output("https://api.github.com/", now, mock_output(256, b"", b""));
        assert!(
            err.err()
                .is_some_and(|e| e.to_string().contains("gh api failed"))
        );
        let ok =
            super::response_from_output("https://api.github.com/", now, mock_output(0, b"{}", b""));
        assert_eq!(ok.ok().map(|r| r.status), Some(200));
    }

    #[cfg(unix)]
    fn write_stub_gh(dir: &std::path::Path, body: &str) -> Option<std::path::PathBuf> {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join("gh");
        std::fs::write(&path, body).ok()?;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).ok()?;
        Some(path)
    }

    #[cfg(unix)]
    #[test]
    fn auth_token_and_api_fallback_exercise_stub_gh() {
        let mut req = HttpRequest {
            url: Some("https://api.github.com/repos/a/b".to_owned()),
            body: Some(RequestBody::Single(Body::Raw(RawBody {
                kind: RawBodyKind::Text,
                data: "hello".to_owned(),
            }))),
            headers: vec![Header {
                name: "Authorization".to_owned(),
                value: "Bearer {{githubToken}}".to_owned(),
                disabled: false,
            }],
            ..HttpRequest::default()
        };
        if std::env::var_os("FACET_GH_SUBPROC").is_some() {
            let tok = auth_token_for(&req, &[]).ok().flatten();
            assert_eq!(tok.as_deref().map(String::as_str), Some("ghp_stub_123"));
            assert_eq!(
                auth_token_for(&req, &[("githubToken".to_owned(), "ov".to_owned())])
                    .ok()
                    .flatten(),
                None
            );
            req.headers.clear();
            assert_eq!(auth_token_for(&req, &[]).ok().flatten(), None);
            let res = api_fallback(&req, TransportLock::Open, &[]).and_then(Result::ok);
            assert!(res.is_some_and(
                |r| r.status == 200 && String::from_utf8_lossy(&r.body).contains("hello")
            ));
            return;
        }
        run_gh_subproc();
    }

    #[cfg(unix)]
    fn run_gh_subproc() {
        let Ok(tmp) = tempfile::tempdir() else {
            return;
        };
        let Some(gh) = write_stub_gh(
            tmp.path(),
            "#!/bin/sh\nif [ \"$1\" = auth ]; then echo ghp_stub_123; else cat; fi\n",
        ) else {
            return;
        };
        let Ok(exe) = std::env::current_exe() else {
            return;
        };
        let out = Command::new(exe)
            .args([
                "--exact",
                "github::tests::auth_token_and_api_fallback_exercise_stub_gh",
                "--nocapture",
            ])
            .env("FACET_GH_SUBPROC", "1")
            .env("FACET_GH", &gh)
            .env_remove("FACET_NO_SUBPROCESS")
            .output();
        assert!(out.is_ok_and(|o| o.status.success()), "gh subproc failed");
    }

    #[cfg(unix)]
    #[test]
    fn parse_token_output_and_header_guards_kill_all_branches() {
        let wrong_name = HttpRequest {
            headers: vec![Header {
                name: "X-Other".to_owned(),
                value: "{{githubToken}}".to_owned(),
                disabled: false,
            }],
            ..HttpRequest::default()
        };
        let wrong_val = HttpRequest {
            headers: vec![Header {
                name: "Authorization".to_owned(),
                value: "Bearer plain".to_owned(),
                disabled: false,
            }],
            ..HttpRequest::default()
        };
        assert!(!references_github_token(&wrong_name) && !references_github_token(&wrong_val));
        assert_eq!(
            parse_token_output(&mock_output(0, b"  tok_abc \n", b""))
                .as_deref()
                .map(String::as_str),
            Some("tok_abc")
        );
        assert!(parse_token_output(&mock_output(0, b"   \n", b"")).is_none());
        assert!(parse_token_output(&mock_output(256, b"tok_abc", b"")).is_none());
        assert!(parse_token_output(&mock_output(0, &[0xff], b"")).is_none());
        let known = [Zeroizing::new("secret-val".to_owned())];
        let h = |name: &str, value: &str| Header {
            name: name.to_owned(),
            value: value.to_owned(),
            disabled: false,
        };
        assert!(should_forward_header(&h("X-Ok", "plain"), &known));
        assert!(!should_forward_header(
            &h("Authorization", "Bearer ok"),
            &known
        ));
        assert!(!should_forward_header(&h("X-Ok", "has secret-val"), &known));
        assert!(!should_forward_header(&h("Cookie", "secret-val"), &known));
    }
    fn github_request() -> HttpRequest {
        HttpRequest {
            headers: vec![Header {
                name: "Authorization".to_owned(),
                value: "Bearer {{githubToken}}".to_owned(),
                disabled: false,
            }],
            ..HttpRequest::default()
        }
    }

    #[test]
    fn github_api_url_accepts_only_exact_origin() {
        for url in [
            "https://api.github.com",
            "https://api.github.com/",
            "https://api.github.com/user",
            "https://API.GitHub.COM/user",
            "https://api.github.com:443/user",
            "https://api.github.com?x=1",
            "https://api.github.com#x",
        ] {
            assert!(is_github_api(url), "{url} should be allowed");
        }
        for url in [
            "",
            "api.github.com/user",
            "http://api.github.com/user",
            "https://api.github.com:8443/user",
            "https://api.github.com:4430/user",
            "https://api.github.com:/user",
            "https://api.github.com./user",
            "https://api.github.com.invalid/user",
            "https://api.github.community/user",
            "https://user@api.github.com/user",
            "https://user:pass@api.github.com/user",
            "https://api.github.com@127.0.0.1/user",
            "https://api.github.com\\@127.0.0.1/user",
            "https://api.github.com<githubToken>/user",
            "https://github.com/user",
            "http://127.0.0.1:9/user",
            " https://api.github.com/user",
        ] {
            assert!(!is_github_api(url), "{url} should be refused");
        }
    }

    #[test]
    fn refused_host_is_named_without_userinfo_port_or_path() {
        assert_eq!(url_host("http://127.0.0.1:9/x?q=1"), Some("127.0.0.1"));
        assert_eq!(url_host("https://u:p@evil.test/x"), Some("evil.test"));
        assert_eq!(url_host("https://[::1]:8080/x"), Some("[::1]"));
        assert_eq!(url_host("https://[::1]/x"), Some("[::1]"));
        assert_eq!(url_host("not a url"), None);
        assert_eq!(url_host("https:///x"), None);
    }

    #[test]
    fn add_github_token_returns_ok_without_reference_or_with_override() {
        let mut hydration = Hydration::default();
        let mut overrides = Vec::new();
        let plain = HttpRequest::default();
        assert_eq!(
            add_github_token(
                &plain,
                "https://api.github.com",
                &mut overrides,
                &mut hydration
            ),
            Ok(())
        );
        let request = github_request();
        let mut provided = vec![("githubToken".to_owned(), "provided".to_owned())];
        assert_eq!(
            add_github_token(
                &request,
                "https://api.github.com",
                &mut provided,
                &mut hydration
            ),
            Ok(())
        );
        assert_eq!(provided.len(), 1);
    }

    #[test]
    fn add_github_token_refuses_foreign_and_malformed_hosts() {
        let request = github_request();
        let mut hydration = Hydration::default();
        let mut overrides = Vec::new();
        let error = add_github_token(
            &request,
            "http://127.0.0.1:9/x",
            &mut overrides,
            &mut hydration,
        )
        .unwrap_err();
        assert_eq!(error.category(), "github_token_host_refused");
        assert_eq!(error.host(), Some("127.0.0.1"));
        assert!(error.to_string().contains("not to 127.0.0.1"));
        assert_eq!(hydration.lock, TransportLock::Open);
        assert!(!hydration.references_secret);
        assert!(overrides.is_empty());
        let malformed =
            add_github_token(&request, "not a url", &mut overrides, &mut hydration).unwrap_err();
        assert_eq!(malformed.host(), None);
        assert_eq!(
            malformed.to_string(),
            "githubToken from gh is sent only to https://api.github.com"
        );
    }

    #[cfg(unix)]
    fn exercise_add_github_token_stub_child() {
        let request = github_request();
        let mut hydration = Hydration::default();
        let mut overrides = vec![("base".to_owned(), "https://api.github.com".to_owned())];
        add_github_token(
            &request,
            "https://api.github.com/user",
            &mut overrides,
            &mut hydration,
        )
        .unwrap();
        assert!(
            overrides
                .iter()
                .any(|(name, value)| name == "githubToken" && value == "ghp_add_stub")
        );
        assert!(
            hydration
                .redact
                .iter()
                .any(|value| value.as_str() == "ghp_add_stub")
        );
        assert_eq!(hydration.hydrated, ["githubToken"]);
        assert_eq!(hydration.source, Some("gh"));
        assert_eq!(hydration.lock, TransportLock::SecretReferenced);
        assert!(hydration.references_secret);
        let mut locked = Hydration {
            lock: TransportLock::VarUnclassified,
            ..Hydration::default()
        };
        let mut overrides = Vec::new();
        add_github_token(
            &request,
            "https://API.github.com:443/user",
            &mut overrides,
            &mut locked,
        )
        .unwrap();
        assert_eq!(locked.lock, TransportLock::VarUnclassified);
        assert!(locked.references_secret);
    }

    #[cfg(unix)]
    #[test]
    fn add_github_token_uses_stub_gh_and_locks_and_redacts() {
        if std::env::var_os("FACET_GH_ADD_SUBPROC").is_some() {
            exercise_add_github_token_stub_child();
            return;
        }
        let Ok(tmp) = tempfile::tempdir() else {
            return;
        };
        let Some(gh) = write_stub_gh(tmp.path(), "#!/bin/sh\nprintf 'ghp_add_stub\\n'\n") else {
            return;
        };
        let Ok(exe) = std::env::current_exe() else {
            return;
        };
        let out = Command::new(exe)
            .args([
                "--exact",
                "github::tests::add_github_token_uses_stub_gh_and_locks_and_redacts",
                "--nocapture",
            ])
            .env("FACET_GH_ADD_SUBPROC", "1")
            .env("FACET_GH", &gh)
            .env_remove("FACET_NO_SUBPROCESS")
            .output();
        assert!(
            out.is_ok_and(|o| o.status.success()),
            "add token subproc failed"
        );
    }

    #[cfg(unix)]
    fn exercise_add_github_token_disabled_child() {
        let request = github_request();
        let mut hydration = Hydration::default();
        let mut overrides = Vec::new();
        let error = add_github_token(
            &request,
            "https://api.github.com/user",
            &mut overrides,
            &mut hydration,
        )
        .unwrap_err();
        assert_eq!(error.category(), "subprocess_disabled");
        assert!(error.host().is_none());
        assert!(error.to_string().contains("FACET_NO_SUBPROCESS"));
        assert!(hydration.references_secret);
        assert_eq!(hydration.lock, TransportLock::SecretReferenced);
        assert!(overrides.is_empty());
        assert!(hydration.redact.is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn add_github_token_refuses_when_subprocess_disabled() {
        if std::env::var_os("FACET_GH_DISABLED_SUBPROC").is_some() {
            exercise_add_github_token_disabled_child();
            return;
        }
        let Ok(exe) = std::env::current_exe() else {
            return;
        };
        let out = Command::new(exe)
            .args([
                "--exact",
                "github::tests::add_github_token_refuses_when_subprocess_disabled",
                "--nocapture",
            ])
            .env("FACET_GH_DISABLED_SUBPROC", "1")
            .env("FACET_NO_SUBPROCESS", "1")
            .output();
        assert!(
            out.is_ok_and(|o| o.status.success()),
            "disabled token subproc failed"
        );
    }
}
