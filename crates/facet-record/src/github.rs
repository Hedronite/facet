use probe_core::{Body, HttpRequest, RequestBody, TransportLock};
use probe_http::{HttpError, HttpResponse, ResponseHeader};
use std::process::{Command, Output, Stdio};
use std::time::Instant;
use zeroize::Zeroizing;

use crate::SENSITIVE_HEADERS;
use crate::child::{self, ChildError, Program};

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
    if !references_github_token(request) || overrides_github_token(overrides) {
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
}
