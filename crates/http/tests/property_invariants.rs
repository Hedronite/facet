//! Property-based invariants for `probe-http` request encoding, comment
//! stripping, and bounded response collection.

use std::{collections::BTreeMap, io, sync::OnceLock};

use probe_core::{
    Authentication, AuthenticationKind, AuthenticationValue, Body, Header, HttpRequest, RawBody,
    RawBodyKind, RequestBody,
};
use probe_http::{ExecutionOptions, HttpEngine, MAX_IN_MEMORY_RESPONSE_BYTES};
use proptest::prelude::*;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};

struct Harness {
    runtime: tokio::runtime::Runtime,
    engine: HttpEngine,
}

fn harness() -> Result<&'static Harness, Box<dyn std::error::Error>> {
    static HARNESS: OnceLock<Harness> = OnceLock::new();
    if let Some(existing) = HARNESS.get() {
        return Ok(existing);
    }
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let engine = HttpEngine::new()?;
    Ok(HARNESS.get_or_init(|| Harness { runtime, engine }))
}

async fn serve_once(
    body: Vec<u8>,
) -> io::Result<(String, tokio::task::JoinHandle<io::Result<String>>)> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let task = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await?;
        let req = read_request_raw(&mut stream).await?;
        let head = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        );
        stream.write_all(head.as_bytes()).await?;
        stream.write_all(&body).await?;
        Ok(req)
    });
    Ok((format!("http://{addr}"), task))
}

async fn read_request_raw(stream: &mut TcpStream) -> io::Result<String> {
    let mut buf = Vec::new();
    let header_end = loop {
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos + 4;
        }
        let mut chunk = [0_u8; 4096];
        let n = stream.read(&mut chunk).await?;
        if n == 0 {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "eof"));
        }
        buf.extend_from_slice(chunk.get(..n).unwrap_or_default());
    };
    let head = String::from_utf8_lossy(buf.get(..header_end).unwrap_or_default()).into_owned();
    let len = head
        .lines()
        .find_map(|l| {
            let (k, v) = l.split_once(':')?;
            k.trim()
                .eq_ignore_ascii_case("content-length")
                .then(|| v.trim().parse::<usize>().ok())
                .flatten()
        })
        .unwrap_or(0);
    while buf.len() < header_end + len {
        let mut chunk = [0_u8; 4096];
        let n = stream.read(&mut chunk).await?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(chunk.get(..n).unwrap_or_default());
    }
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    #[test]
    fn property_json_comments_preserve_quoted_comment_tokens(
        token in "[A-Za-z0-9_:/\\-]{1,24}",
        note in "[A-Za-z0-9 ]{0,24}",
    ) {
        let payload = format!("{{\"v\":\"//{token}/*{note}*/\"}} // {note}\n");
        let Ok(h) = harness() else { prop_assert!(false, "harness init failed"); return Ok(()); };
        let res: Result<String, Box<dyn std::error::Error>> = h.runtime.block_on(async {
            let (url, task) = serve_once(b"ok".to_vec()).await?;
            let req = HttpRequest {
                method: Some("POST".to_owned()),
                url: Some(format!("{url}/p")),
                body: Some(RequestBody::Single(Body::Raw(RawBody { kind: RawBodyKind::Json, data: payload }))),
                ..HttpRequest::default()
            };
            h.engine.execute(&req, &ExecutionOptions::default()).await?;
            Ok(task.await??)
        });
        let Ok(raw) = res else { prop_assert!(false, "request failed: {:?}", res.err()); return Ok(()); };
        let expected_quoted = format!("\"//{token}/*{note}*/\"");
        prop_assert!(raw.contains(&expected_quoted), "lost quoted token in {raw}");
    }

    #[test]
    fn property_bearer_auth_and_headers_forward_enabled_entries_only(
        token in "[A-Za-z0-9._-]{1,24}",
        enabled_val in "[A-Za-z0-9._-]{1,24}",
        disabled_val in "[A-Za-z0-9._-]{1,24}",
    ) {
        let expected_auth = format!("authorization: Bearer {token}");
        let expected_hdr = format!("x-keep: {enabled_val}");
        let Ok(h) = harness() else { prop_assert!(false, "harness init failed"); return Ok(()); };
        let res: Result<String, Box<dyn std::error::Error>> = h.runtime.block_on(async {
            let (url, task) = serve_once(b"ok".to_vec()).await?;
            let req = HttpRequest {
                method: Some("GET".to_owned()),
                url: Some(format!("{url}/auth")),
                headers: vec![
                    Header { name: "X-Keep".to_owned(), value: enabled_val, disabled: false },
                    Header { name: "X-Drop".to_owned(), value: disabled_val, disabled: true },
                    Header { name: "   ".to_owned(), value: "blank".to_owned(), disabled: false },
                ],
                authentication: Some(Authentication {
                    kind: AuthenticationKind::Bearer,
                    properties: BTreeMap::from([("token".to_owned(), AuthenticationValue::String(token))]),
                }),
                ..HttpRequest::default()
            };
            h.engine.execute(&req, &ExecutionOptions::default()).await?;
            Ok(task.await??)
        });
        let Ok(raw) = res else { prop_assert!(false, "request failed: {:?}", res.err()); return Ok(()); };
        let lower = raw.to_ascii_lowercase();
        prop_assert!(lower.contains(&expected_auth.to_ascii_lowercase()));
        prop_assert!(lower.contains(&expected_hdr.to_ascii_lowercase()));
        prop_assert!(!lower.contains("x-drop:"));
    }

    #[test]
    fn property_response_preview_never_exceeds_in_memory_bound(
        small_len in 0usize..=4096usize,
        over_by in prop_oneof![Just(0usize), 1usize..=64usize],
        check_boundary in 0u8..16u8,
    ) {
        let len = if check_boundary == 0 {
            MAX_IN_MEMORY_RESPONSE_BYTES + over_by
        } else {
            small_len
        };
        let Ok(h) = harness() else { prop_assert!(false, "harness init failed"); return Ok(()); };
        let res: Result<(usize, usize, bool), Box<dyn std::error::Error>> = h.runtime.block_on(async {
            let (url, task) = serve_once(vec![b'a'; len]).await?;
            let resp = h.engine.execute(
                &HttpRequest { method: Some("GET".to_owned()), url: Some(format!("{url}/b")), ..HttpRequest::default() },
                &ExecutionOptions::default(),
            ).await?;
            task.await??;
            Ok((resp.size, resp.body.len(), resp.body_complete))
        });
        let Ok((size, preview_len, complete)) = res else { prop_assert!(false, "request failed: {:?}", res.err()); return Ok(()); };
        prop_assert_eq!(size, len);
        prop_assert!(preview_len <= MAX_IN_MEMORY_RESPONSE_BYTES);
        prop_assert_eq!(complete, len <= MAX_IN_MEMORY_RESPONSE_BYTES);
    }
}
