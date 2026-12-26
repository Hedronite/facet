use std::time::Duration;

use probe_core::RequestSettings;
use probe_http::{
    ExecutionOptions, HttpEngine, HttpError, MAX_IN_MEMORY_RESPONSE_BYTES, ResponseCache,
};

use super::support::{TestResult, delayed_server, request, serve_once, temporary_path};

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

async fn execute_cached(
    cache: &ResponseCache,
    path: &str,
    body: &[u8],
) -> TestResult<probe_http::HttpResponse> {
    let (base_url, captured) = serve_once("200 OK", &[], body).await?;
    let opts = ExecutionOptions {
        response_cache: Some(cache.clone()),
        ..ExecutionOptions::default()
    };
    let response = HttpEngine::new()?
        .execute(&request("GET", format!("{base_url}{path}")), &opts)
        .await?;
    captured.await??;
    Ok(response)
}

#[tokio::test]
async fn reports_timeout_and_cancellation_separately() {
    must_ok(run_timeout_and_cancel().await);
}

async fn run_timeout_and_cancel() -> TestResult {
    let (timeout_url, timeout_server) = delayed_server().await?;
    let mut timed = request("GET", timeout_url);
    timed.settings = RequestSettings {
        timeout: Some(Duration::from_millis(20)),
        ..RequestSettings::default()
    };
    let error = HttpEngine::new()?
        .execute(&timed, &ExecutionOptions::default())
        .await
        .err()
        .ok_or("expected timeout")?;
    check!(error == HttpError::Timeout, "timeout error");
    timeout_server.abort();
    let (cancel_url, cancel_server) = delayed_server().await?;
    let error = HttpEngine::new()?
        .execute_cancellable(
            &request("GET", cancel_url),
            &ExecutionOptions::default(),
            tokio::time::sleep(Duration::from_millis(20)),
        )
        .await
        .err()
        .ok_or("expected cancel")?;
    check!(error == HttpError::Cancelled, "cancelled error");
    cancel_server.abort();
    Ok(())
}

#[tokio::test]
async fn bounds_in_memory_responses_with_and_without_cache() {
    must_ok(run_bounds_check().await);
}

async fn run_bounds_check() -> TestResult {
    let body = vec![b'x'; MAX_IN_MEMORY_RESPONSE_BYTES + 32 * 1024];
    let dir = temporary_path("response-spool")?;
    let cache = ResponseCache::new(dir.clone(), MAX_IN_MEMORY_RESPONSE_BYTES as u64 * 2);
    let resp = execute_cached(&cache, "/bounded", &body).await?;
    check!(
        resp.size == body.len() && !resp.body_complete,
        "bounded size"
    );
    check!(
        resp.body == body.get(..MAX_IN_MEMORY_RESPONSE_BYTES).unwrap_or_default(),
        "preview"
    );
    let spool_path = resp
        .body_file
        .as_ref()
        .ok_or("spool file")?
        .path()
        .to_owned();
    check!(std::fs::read(&spool_path)? == body, "spool contents");
    let cloned = resp.clone();
    drop(resp);
    check!(spool_path.exists(), "clone retains spool");
    drop(cloned);
    check!(!spool_path.exists(), "drop removes spool");
    std::fs::remove_dir_all(dir)?;
    let (base_url, captured) = serve_once("200 OK", &[], &body).await?;
    let uncached = HttpEngine::new()?
        .execute(
            &request("GET", format!("{base_url}/nc")),
            &ExecutionOptions::default(),
        )
        .await?;
    captured.await??;
    check!(
        uncached.size == body.len() && !uncached.body_complete && uncached.body_file.is_none(),
        "uncached"
    );
    Ok(())
}

#[tokio::test]
async fn streams_large_response_to_file_output() {
    must_ok(run_stream_to_file().await);
}

async fn run_stream_to_file() -> TestResult {
    let body = vec![b'x'; MAX_IN_MEMORY_RESPONSE_BYTES + 32 * 1024];
    let output = temporary_path("streamed-response.bin")?;
    let (base_url, captured) = serve_once("200 OK", &[], &body).await?;
    let resp = HttpEngine::new()?
        .execute_to_file(
            &request("GET", format!("{base_url}/file")),
            &ExecutionOptions::default(),
            &output,
        )
        .await?;
    captured.await??;
    check!(
        resp.size == body.len() && resp.body.is_empty() && !resp.body_complete,
        "streamed meta"
    );
    check!(
        resp.body_file.is_none() && resp.body_retention_error.is_none(),
        "no spool"
    );
    check!(std::fs::read(&output)? == body, "output bytes");
    std::fs::remove_file(output)?;
    Ok(())
}

#[tokio::test]
async fn response_cache_enforces_the_global_quota_and_recovers_orphaned_sessions() {
    must_ok(run_quota_and_orphan().await);
}

fn seed_orphan(dir: &std::path::Path) -> TestResult<std::path::PathBuf> {
    let orphan = dir.join("session-crashed");
    std::fs::create_dir_all(&orphan)?;
    std::fs::write(orphan.join("session.lock"), [])?;
    std::fs::write(orphan.join("orphan.body"), vec![0; 4096])?;
    Ok(orphan)
}

async fn run_quota_and_orphan() -> TestResult {
    let body = vec![b'x'; MAX_IN_MEMORY_RESPONSE_BYTES + 32 * 1024];
    let dir = temporary_path("quota-response-cache")?;
    let orphan = seed_orphan(&dir)?;
    let quota = (body.len() as u64 * 2) - 1;
    let first_cache = ResponseCache::new(dir.clone(), quota);
    first_cache.initialize()?;
    check!(!orphan.exists(), "orphan removed");
    let first = execute_cached(&first_cache, "/first", &body).await?;
    let first_path = first
        .body_file
        .as_ref()
        .ok_or("first spool")?
        .path()
        .to_owned();
    let second_cache = ResponseCache::new(dir.clone(), quota);
    let second = execute_cached(&second_cache, "/second", &body).await?;
    check!(
        first_path.exists() && second.body_file.is_none(),
        "quota enforced"
    );
    check!(
        second
            .body_retention_error
            .as_deref()
            .is_some_and(|m| m.contains("quota")),
        "quota msg"
    );
    drop(first);
    drop(first_cache);
    let third = execute_cached(&second_cache, "/third", &body).await?;
    check!(
        third.body_file.is_some() && third.body_retention_error.is_none(),
        "space reclaimed"
    );
    drop(third);
    drop(second_cache);
    std::fs::remove_dir_all(dir)?;
    Ok(())
}
