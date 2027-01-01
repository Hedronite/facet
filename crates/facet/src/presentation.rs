//! Response rendering. `response_human` and `response_json` keep
//! `probe-cli`'s presentation shape so `facet request run` keeps the
//! upstream contract; Facet appends its `lattice` field afterwards. Both
//! show the request and final URL through [`Redactor::url`] and each
//! response header through [`Redactor::header`]; the caller runs the
//! known-values pass over the whole document.

use std::path::Path;

use facet_record::Redactor;
use probe_core::HttpRequest;
use probe_http::{HttpResponse, MAX_IN_MEMORY_RESPONSE_BYTES};
use serde_json::{Value, json};

pub(crate) fn response_human(
    request: &HttpRequest,
    response: &HttpResponse,
    output: Option<&Path>,
    redactor: &Redactor,
) -> String {
    let mut rendered = response_header_human(request, response, redactor);
    rendered.push('\n');
    rendered.push_str(&response_body_human(response, output));
    rendered
}

fn response_header_human(
    request: &HttpRequest,
    response: &HttpResponse,
    redactor: &Redactor,
) -> String {
    let method = request.method.as_deref().unwrap_or("<unset>");
    let url = request
        .url
        .as_deref()
        .map_or_else(|| "<unset>".to_owned(), |url| redactor.url(url));
    let mut rendered = format!(
        "{method} {url}\n\n{} {}\n{} ms\n{}\nFinal URL: {}\nHeaders:\n",
        response.status,
        response.reason,
        response.duration.as_millis(),
        human_size(response.size),
        redactor.url(response.url.as_str()),
    );
    if response.headers.is_empty() {
        rendered.push_str("  (none)\n");
    } else {
        for header in &response.headers {
            rendered.push_str(&format!(
                "  {}: {}\n",
                header.name,
                redactor.header(&header.name, &header.value)
            ));
        }
    }
    rendered
}

fn response_body_human(response: &HttpResponse, output: Option<&Path>) -> String {
    let mut rendered = String::new();
    if let Some(output) = output {
        rendered.push_str(&format!("Response body written to {}\n", output.display()));
    } else if !response.body_complete {
        rendered.push_str(&format!(
            "Response body omitted because it exceeds {} bytes; use --output <file>.\n",
            MAX_IN_MEMORY_RESPONSE_BYTES
        ));
    } else if let Ok(body) = std::str::from_utf8(&response.body) {
        rendered.push_str(body);
        if !body.ends_with('\n') {
            rendered.push('\n');
        }
    } else {
        rendered.push_str("Binary response body omitted; use --output <file>.\n");
    }
    rendered
}

pub(crate) fn response_json(
    request: &HttpRequest,
    response: &HttpResponse,
    output: Option<&Path>,
    redactor: &Redactor,
) -> Value {
    let output_path = output.map(|path| path.to_string_lossy().into_owned());
    let (content, encoding, omitted, omission_reason) = if output.is_some() {
        (None, None, false, None)
    } else if !response.body_complete {
        (None, None, true, Some("too_large"))
    } else if let Ok(body) = std::str::from_utf8(&response.body) {
        (Some(body), Some("utf8"), false, None)
    } else {
        (None, None, true, Some("binary"))
    };
    json!({
        "request": {
            "method": request.method,
            "url": request.url.as_deref().map(|url| redactor.url(url)),
        },
        "response": {
            "body": {
                "content": content,
                "encoding": encoding,
                "omissionReason": omission_reason,
                "omitted": omitted,
                "outputPath": output_path,
            },
            "durationMs": response.duration.as_millis(),
            "headers": response.headers.iter().map(|header| json!({
                "name": header.name,
                "value": redactor.header(&header.name, &header.value),
            })).collect::<Vec<_>>(),
            "reason": response.reason,
            "sizeBytes": response.size,
            "status": response.status,
            "url": redactor.url(response.url.as_str()),
        }
    })
}

/// The upstream `body` object shape for bytes Facet already holds.
pub(crate) fn stored_body_json(bytes: Option<&[u8]>, omission: Option<&str>) -> Value {
    let (content, encoding, omitted, omission_reason) = match (bytes, omission) {
        (_, Some(reason)) => (None, None, true, Some(reason.to_owned())),
        (None, None) => (None, None, true, Some("not_retained".to_owned())),
        (Some(bytes), None) if bytes.len() > MAX_IN_MEMORY_RESPONSE_BYTES => {
            (None, None, true, Some("too_large".to_owned()))
        }
        (Some(bytes), None) => match std::str::from_utf8(bytes) {
            Ok(text) => (Some(text.to_owned()), Some("utf8"), false, None),
            Err(_) => (None, None, true, Some("binary".to_owned())),
        },
    };
    json!({
        "content": content,
        "encoding": encoding,
        "omissionReason": omission_reason,
        "omitted": omitted,
    })
}

pub(crate) fn human_size(size: usize) -> String {
    if size < 1024 {
        format!("{size} B")
    } else if size < 1024 * 1024 {
        format!("{:.1} KB", size as f64 / 1024.0)
    } else {
        format!("{:.1} MB", size as f64 / (1024.0 * 1024.0))
    }
}

/// Formats Unix milliseconds as `YYYY-MM-DDTHH:MM:SS.mmmZ` without a
/// calendar dependency (Howard Hinnant's civil-from-days).
pub(crate) fn format_utc(unix_ms: i64) -> String {
    let seconds = unix_ms.div_euclid(1000);
    let millis = unix_ms.rem_euclid(1000);
    let days = seconds.div_euclid(86_400);
    let day_seconds = seconds.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{millis:03}Z",
        day_seconds / 3600,
        (day_seconds % 3600) / 60,
        day_seconds % 60,
    )
}

fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if month <= 2 { year + 1 } else { year };
    (year, month, day)
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use facet_record::Redactor;
    use probe_core::{HttpRequest, RequestSettings};
    use probe_http::{HttpResponse, ResponseHeader};

    use super::{format_utc, human_size, response_human, response_json, stored_body_json};
    use crate::json_ext;

    fn request() -> HttpRequest {
        HttpRequest {
            metadata: Default::default(),
            method: Some("GET".to_owned()),
            url: Some("https://user:pass@example.test/path?token=s3cr3t-token".to_owned()),
            headers: Vec::new(),
            query_parameters: Vec::new(),
            path_parameters: Vec::new(),
            body: None,
            authentication: None,
            settings: RequestSettings::default(),
        }
    }

    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    enum BodyComplete {
        Yes,
        No,
    }

    fn response(body: &[u8], complete: BodyComplete, headers: Vec<ResponseHeader>) -> HttpResponse {
        HttpResponse {
            status: 200,
            reason: "OK".to_owned(),
            url: "https://example.test/final?token=s3cr3t-token".to_owned(),
            duration: Duration::from_millis(12),
            size: body.len(),
            headers,
            body: body.to_vec(),
            body_complete: complete == BodyComplete::Yes,
            body_file: None,
            body_retention_error: None,
        }
    }

    fn redactor() -> Redactor {
        Redactor::new([String::from("s3cr3t-token")])
    }

    #[test]
    fn formats_unix_milliseconds_as_utc() {
        assert_eq!(format_utc(0), "1970-01-01T00:00:00.000Z");
        assert_eq!(format_utc(1_757_160_000_123), "2025-09-06T12:00:00.123Z");
        assert_eq!(format_utc(951_782_400_000), "2000-02-29T00:00:00.000Z");
    }

    #[test]
    fn sizes_match_upstream() {
        assert_eq!(human_size(12), "12 B");
        assert_eq!(human_size(2048), "2.0 KB");
    }

    #[test]
    fn stored_body_reports_omissions() {
        assert_eq!(
            json_ext::field(&stored_body_json(Some(b"hi"), None), "content"),
            "hi"
        );
        assert_eq!(
            json_ext::field(&stored_body_json(Some(&[0xFF]), None), "omissionReason"),
            "binary"
        );
        assert_eq!(
            json_ext::field(&stored_body_json(None, None), "omissionReason"),
            "not_retained"
        );
        assert_eq!(
            json_ext::field(&stored_body_json(None, Some("blob")), "omissionReason"),
            "blob"
        );
    }

    #[test]
    fn response_human_renders_headers_and_utf8_body() {
        let request = request();
        let response = response(
            b"{\"ok\":true}",
            BodyComplete::Yes,
            vec![ResponseHeader {
                name: "X-Api-Key".to_owned(),
                value: "s3cr3t-token".to_owned(),
            }],
        );
        let rendered = response_human(&request, &response, None, &redactor());
        assert!(rendered.starts_with("GET https://<redacted>@example.test/path?token=<redacted>"));
        assert!(rendered.contains("200 OK"));
        assert!(rendered.contains("Final URL:"));
        assert!(rendered.contains("X-Api-Key: <redacted>"));
        assert!(rendered.ends_with("{\"ok\":true}\n"));
        assert!(!rendered.contains("s3cr3t-token"));
        assert!(!rendered.contains("user:pass"));
    }

    #[test]
    fn response_human_covers_empty_headers_output_and_omissions() {
        let request = request();
        let empty = response(b"body\n", BodyComplete::Yes, Vec::new());
        let rendered = response_human(&request, &empty, None, &redactor());
        assert!(rendered.contains("  (none)\n"));
        assert!(rendered.ends_with("body\n"));

        let output = std::path::Path::new("/tmp/out.bin");
        let written = response_human(&request, &empty, Some(output), &redactor());
        assert!(written.contains("Response body written to /tmp/out.bin"));

        let incomplete = response(b"", BodyComplete::No, Vec::new());
        let omitted = response_human(&request, &incomplete, None, &redactor());
        assert!(omitted.contains("Response body omitted because it exceeds"));

        let binary = response(&[0xff, 0x00], BodyComplete::Yes, Vec::new());
        let rendered_binary = response_human(&request, &binary, None, &redactor());
        assert!(rendered_binary.contains("Binary response body omitted"));
    }

    #[test]
    fn response_human_handles_unset_request_fields() {
        let mut request = request();
        request.method = None;
        request.url = None;
        let response = response(b"ok", BodyComplete::Yes, Vec::new());
        let rendered = response_human(&request, &response, None, &redactor());
        assert!(rendered.starts_with("<unset> <unset>"));
    }

    #[test]
    fn response_json_covers_utf8_output_incomplete_and_binary() {
        let request = request();
        let utf8 = response(b"hi", BodyComplete::Yes, Vec::new());
        let value = response_json(&request, &utf8, None, &redactor());
        assert_eq!(
            json_ext::field(json_ext::field(&value, "response"), "status"),
            200
        );
        assert_eq!(
            json_ext::field(
                json_ext::field(json_ext::field(&value, "response"), "body"),
                "content"
            ),
            "hi"
        );
        let request_value = json_ext::field(&value, "request");
        assert!(
            json_ext::field(request_value, "url")
                .as_str()
                .is_some_and(|url| !url.contains("s3cr3t-token"))
        );

        let output = std::path::Path::new("/tmp/out.bin");
        let written = response_json(&request, &utf8, Some(output), &redactor());
        let written_body = json_ext::field(json_ext::field(&written, "response"), "body");
        assert_eq!(json_ext::field(written_body, "omitted"), false);
        assert_eq!(json_ext::field(written_body, "outputPath"), "/tmp/out.bin");

        let incomplete = response(b"", BodyComplete::No, Vec::new());
        let omitted = response_json(&request, &incomplete, None, &redactor());
        let omitted_body = json_ext::field(json_ext::field(&omitted, "response"), "body");
        assert_eq!(json_ext::field(omitted_body, "omissionReason"), "too_large");
        assert_eq!(json_ext::field(omitted_body, "omitted"), true);

        let binary = response(&[0xff], BodyComplete::Yes, Vec::new());
        let binary_value = response_json(&request, &binary, None, &redactor());
        let binary_body = json_ext::field(json_ext::field(&binary_value, "response"), "body");
        assert_eq!(json_ext::field(binary_body, "omissionReason"), "binary");
    }

    #[test]
    fn response_json_handles_unset_request_fields_and_redacts_headers() {
        let mut request = request();
        request.method = None;
        request.url = None;
        let response = response(
            b"ok",
            BodyComplete::Yes,
            vec![ResponseHeader {
                name: "Authorization".to_owned(),
                value: "Bearer s3cr3t-token".to_owned(),
            }],
        );
        let value = response_json(&request, &response, None, &redactor());
        assert_eq!(
            json_ext::field(json_ext::field(&value, "request"), "method"),
            &serde_json::Value::Null
        );
        assert_eq!(
            json_ext::field(json_ext::field(&value, "request"), "url"),
            &serde_json::Value::Null
        );
        let text = value.to_string();
        assert!(!text.contains("s3cr3t-token"));
    }

    #[test]
    fn stored_body_reports_too_large_and_omission_reason() {
        let large = vec![b'a'; probe_http::MAX_IN_MEMORY_RESPONSE_BYTES + 1];
        let value = stored_body_json(Some(&large), None);
        assert_eq!(json_ext::field(&value, "omissionReason"), "too_large");
        assert_eq!(json_ext::field(&value, "omitted"), true);
        let explicit = stored_body_json(Some(b"x"), Some("custom"));
        assert_eq!(json_ext::field(&explicit, "omissionReason"), "custom");
        let utf8 = stored_body_json(Some(b"text"), None);
        assert_eq!(json_ext::field(&utf8, "content"), "text");
        assert_eq!(json_ext::field(&utf8, "encoding"), "utf8");
    }

    #[test]
    fn human_size_covers_units() {
        assert_eq!(human_size(2048), "2.0 KB");
        assert_eq!(human_size(2 * 1024 * 1024), "2.0 MB");
    }

    #[test]
    fn format_utc_covers_month_and_year_boundaries() {
        assert_eq!(format_utc(1_704_067_200_000), "2024-01-01T00:00:00.000Z");
        assert_eq!(format_utc(1_709_251_199_999), "2024-02-29T23:59:59.999Z");
        assert_eq!(format_utc(1_735_689_600_000), "2025-01-01T00:00:00.000Z");
    }
}
