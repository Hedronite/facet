use std::{
    ffi::OsString,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::Duration,
};

use reqwest::Response;
use tokio::io::AsyncWriteExt;

use crate::{
    HttpError, MAX_IN_MEMORY_RESPONSE_BYTES, ResponseBodyFile, ResponseCache,
    cache::{ResponseCacheReservation, ResponseCacheReservationError},
};

static OUTPUT_SEQUENCE: AtomicU64 = AtomicU64::new(0);

/// A response header retained independently of the HTTP implementation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ResponseHeader {
    /// Header name.
    pub name: String,
    /// Header value. Invalid UTF-8 bytes are represented lossily.
    pub value: String,
}

/// A completed HTTP response and its execution metadata.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HttpResponse {
    /// Numeric HTTP status code.
    pub status: u16,
    /// Canonical reason phrase when one is defined.
    pub reason: String,
    /// Final URL after redirects.
    pub url: String,
    /// Total time through receipt of the complete response body.
    pub duration: Duration,
    /// Decoded response-body size in bytes.
    pub size: usize,
    /// Response headers sorted deterministically by name and value.
    pub headers: Vec<ResponseHeader>,
    /// Raw response body, bounded to [`MAX_IN_MEMORY_RESPONSE_BYTES`].
    ///
    /// When incomplete, this is the leading preview of the complete body.
    pub body: Vec<u8>,
    /// Whether `body` contains the complete response body.
    pub body_complete: bool,
    /// Complete automatically managed body when it exceeded the in-memory bound.
    pub body_file: Option<ResponseBodyFile>,
    /// Why the complete body could not be retained, when applicable.
    pub body_retention_error: Option<String>,
}

pub(crate) struct CollectedBody {
    pub(crate) preview: Vec<u8>,
    pub(crate) size: usize,
    pub(crate) complete: bool,
    pub(crate) file: Option<ResponseBodyFile>,
    pub(crate) retention_error: Option<String>,
}

#[derive(Default)]
struct CollectorState {
    preview: Vec<u8>,
    size: usize,
    spool: Option<ActiveSpool>,
    exceeded_limit: bool,
    retention_error: Option<String>,
}

impl CollectorState {
    async fn push_chunk(
        &mut self,
        chunk: &[u8],
        cache: Option<&ResponseCache>,
        expected_size: Option<u64>,
    ) -> Result<(), HttpError> {
        self.size = checked_response_size(self.size, chunk.len())?;
        if self.spool.is_some() {
            self.write_spooled_chunk(chunk).await;
            return Ok(());
        }
        if self.exceeded_limit {
            return Ok(());
        }
        let preview_length = (MAX_IN_MEMORY_RESPONSE_BYTES - self.preview.len()).min(chunk.len());
        self.preview
            .extend_from_slice(chunk.get(..preview_length).unwrap_or_default());
        if preview_length == chunk.len() {
            return Ok(());
        }
        self.exceeded_limit = true;
        let Some(cache) = cache else {
            return Ok(());
        };
        let remainder = chunk.get(preview_length..).unwrap_or_default();
        self.begin_spool(cache, expected_size, remainder).await;
        Ok(())
    }

    async fn write_spooled_chunk(&mut self, chunk: &[u8]) {
        let Some(active) = &mut self.spool else {
            return;
        };
        let next_size = active.written.saturating_add(chunk.len() as u64);
        if next_size > active.max_bytes {
            self.retention_error = Some(quota_message(active.cache_quota_bytes));
            self.spool = None;
        } else if let Err(error) = active.file.write_all(chunk).await {
            self.retention_error = Some(retention_failure(&error));
            self.spool = None;
        } else {
            active.written = next_size;
        }
    }

    async fn begin_spool(
        &mut self,
        cache: &ResponseCache,
        expected_size: Option<u64>,
        remainder: &[u8],
    ) {
        match reserve(cache, expected_size, self.size as u64).await {
            Ok(reservation) => {
                let mut active = ActiveSpool::new(reservation, cache.quota_bytes());
                if let Err(error) = active.write_initial(&self.preview, remainder).await {
                    self.retention_error = Some(retention_failure(&error));
                } else {
                    active.written = self.size as u64;
                    self.spool = Some(active);
                }
            }
            Err(ReserveFailure::QuotaExceeded) => {
                self.retention_error = Some(quota_message(cache.quota_bytes()));
            }
            Err(ReserveFailure::Initialization(message)) => {
                self.retention_error = Some(format!(
                    "Could not initialize the response cache: {message}"
                ));
            }
        }
    }

    async fn finish(mut self) -> CollectedBody {
        let file = match self.spool {
            Some(active) => match active.finish().await {
                Ok(file) => Some(file),
                Err(error) => {
                    self.retention_error = Some(retention_failure(&error));
                    None
                }
            },
            None => None,
        };
        CollectedBody {
            preview: self.preview,
            size: self.size,
            complete: !self.exceeded_limit,
            file,
            retention_error: self.retention_error,
        }
    }
}

pub(crate) async fn collect_bounded(
    response: &mut Response,
    cache: Option<&ResponseCache>,
    expected_size: Option<u64>,
) -> Result<CollectedBody, HttpError> {
    let mut state = CollectorState::default();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|error| map_reqwest_error(&error))?
    {
        state.push_chunk(&chunk, cache, expected_size).await?;
    }
    Ok(state.finish().await)
}

enum ReserveFailure {
    QuotaExceeded,
    Initialization(String),
}

async fn reserve(
    cache: &ResponseCache,
    expected_size: Option<u64>,
    minimum_size: u64,
) -> Result<ResponseCacheReservation, ReserveFailure> {
    let cache = cache.clone();
    match tokio::task::spawn_blocking(move || cache.reserve(expected_size, minimum_size)).await {
        Ok(Ok(reservation)) => Ok(reservation),
        Ok(Err(ResponseCacheReservationError::QuotaExceeded)) => Err(ReserveFailure::QuotaExceeded),
        Ok(Err(ResponseCacheReservationError::Io(error))) => {
            Err(ReserveFailure::Initialization(error.to_string()))
        }
        Err(error) => Err(ReserveFailure::Initialization(error.to_string())),
    }
}

struct ActiveSpool {
    file: tokio::fs::File,
    body_file: ResponseBodyFile,
    written: u64,
    max_bytes: u64,
    cache_quota_bytes: u64,
}

impl ActiveSpool {
    fn new(reservation: ResponseCacheReservation, cache_quota_bytes: u64) -> Self {
        Self {
            file: tokio::fs::File::from_std(reservation.file),
            body_file: reservation.body_file,
            written: 0,
            max_bytes: reservation.max_bytes,
            cache_quota_bytes,
        }
    }

    async fn write_initial(&mut self, preview: &[u8], remainder: &[u8]) -> std::io::Result<()> {
        self.file.write_all(preview).await?;
        self.file.write_all(remainder).await
    }

    async fn finish(mut self) -> std::io::Result<ResponseBodyFile> {
        self.file.set_len(self.written).await?;
        self.file.flush().await?;
        Ok(self.body_file)
    }
}

fn checked_response_size(size: usize, chunk_size: usize) -> Result<usize, HttpError> {
    size.checked_add(chunk_size).ok_or_else(|| {
        HttpError::Transport("response body size exceeds platform limits".to_owned())
    })
}

fn retention_failure(error: &std::io::Error) -> String {
    format!("Could not retain the complete response: {error}")
}

fn quota_message(quota_bytes: u64) -> String {
    const MEBIBYTE: u64 = 1024 * 1024;
    let quota = if quota_bytes.is_multiple_of(MEBIBYTE) {
        format!("{} MiB", quota_bytes / MEBIBYTE)
    } else {
        format!("{quota_bytes} byte")
    };
    format!(
        "The complete response was not retained because the {quota} response cache quota was reached."
    )
}

pub(crate) async fn stream_to_file(
    response: &mut Response,
    output: &Path,
) -> Result<usize, HttpError> {
    let (mut file, mut temporary) = create_temporary_output(output).await?;
    let mut size = 0_usize;
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|error| map_reqwest_error(&error))?
    {
        size = checked_response_size(size, chunk.len())?;
        file.write_all(&chunk)
            .await
            .map_err(|error| output_error(output, &error))?;
    }
    file.flush()
        .await
        .map_err(|error| output_error(output, &error))?;
    file.sync_all()
        .await
        .map_err(|error| output_error(output, &error))?;
    drop(file);
    replace_output(&temporary.path, output).await?;
    temporary.committed = true;
    Ok(size)
}

async fn create_temporary_output(
    output: &Path,
) -> Result<(tokio::fs::File, TemporaryOutput), HttpError> {
    let file_name = output
        .file_name()
        .ok_or_else(|| HttpError::ResponseOutput {
            path: output.to_owned(),
            message: "output path has no file name".to_owned(),
        })?;
    let parent = output.parent().unwrap_or_else(|| Path::new("."));
    loop {
        let sequence = OUTPUT_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let mut temporary_name = OsString::from(".");
        temporary_name.push(file_name);
        temporary_name.push(format!(".probe-{}-{sequence}.part", std::process::id()));
        let path = parent.join(temporary_name);
        match tokio::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .await
        {
            Ok(file) => {
                return Ok((
                    file,
                    TemporaryOutput {
                        path,
                        committed: false,
                    },
                ));
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(output_error(output, &error)),
        }
    }
}

async fn replace_output(temporary: &Path, output: &Path) -> Result<(), HttpError> {
    #[cfg(windows)]
    if tokio::fs::try_exists(output)
        .await
        .map_err(|error| output_error(output, &error))?
    {
        tokio::fs::remove_file(output)
            .await
            .map_err(|error| output_error(output, &error))?;
    }
    tokio::fs::rename(temporary, output)
        .await
        .map_err(|error| output_error(output, &error))
}

fn output_error(output: &Path, error: &std::io::Error) -> HttpError {
    HttpError::ResponseOutput {
        path: output.to_owned(),
        message: error.to_string(),
    }
}

struct TemporaryOutput {
    path: PathBuf,
    committed: bool,
}

impl Drop for TemporaryOutput {
    fn drop(&mut self) {
        if !self.committed {
            std::fs::remove_file(&self.path).ok();
        }
    }
}

pub(crate) fn map_reqwest_error(error: &reqwest::Error) -> HttpError {
    if error.is_timeout() {
        HttpError::Timeout
    } else if error.is_builder() {
        HttpError::InvalidRequest(error.to_string())
    } else {
        HttpError::Transport(error.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn size_quota_and_error_helpers_cover_boundaries() {
        assert_eq!(checked_response_size(10, 5), Ok(15));
        assert!(checked_response_size(usize::MAX, 1).is_err());
        assert!(quota_message(2 * 1024 * 1024).contains("2 MiB"));
        assert!(quota_message(500).contains("500 byte"));
        let io_err = std::io::Error::other("boom");
        assert!(retention_failure(&io_err).contains("boom"));
        assert!(matches!(
            output_error(Path::new("out.bin"), &io_err),
            HttpError::ResponseOutput { .. }
        ));
    }

    #[tokio::test]
    async fn temporary_output_rejects_missing_filename_and_cleans_uncommitted() {
        assert!(matches!(
            create_temporary_output(Path::new("/")).await,
            Err(HttpError::ResponseOutput { .. })
        ));
        let path = std::env::temp_dir().join(format!("probe-http-drop-{}.bin", std::process::id()));
        if let Ok((file, temp)) = create_temporary_output(&path).await {
            let temp_path = temp.path.clone();
            drop(file);
            assert!(temp_path.exists());
            drop(temp);
            assert!(!temp_path.exists());
        }
    }

    #[tokio::test]
    async fn collector_state_handles_spool_overflow_and_init_failure() {
        let dir = std::env::temp_dir().join(format!("probe-http-col-{}", std::process::id()));
        let cache = ResponseCache::new(dir.clone(), MAX_IN_MEMORY_RESPONSE_BYTES as u64 + 16);
        let big = vec![b'a'; MAX_IN_MEMORY_RESPONSE_BYTES + 8];
        let mut state = CollectorState::default();
        assert!(state.push_chunk(&big, Some(&cache), None).await.is_ok());
        assert!(
            state
                .push_chunk(&[b'b'; 32], Some(&cache), None)
                .await
                .is_ok()
        );
        let collected = state.finish().await;
        assert!(!collected.complete);
        assert!(collected.file.is_none());
        assert!(
            collected
                .retention_error
                .as_deref()
                .is_some_and(|m| m.contains("quota"))
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn temp_output_retries_collision_and_spool_allows_exact_limit() {
        let dir = std::env::temp_dir().join(format!("probe-http-col2-{}", std::process::id()));
        assert!(std::fs::create_dir_all(&dir).is_ok());
        let out = dir.join("out.bin");
        let seq = OUTPUT_SEQUENCE.load(Ordering::Relaxed);
        let clash = dir.join(format!(".out.bin.probe-{}-{seq}.part", std::process::id()));
        assert!(std::fs::write(&clash, b"x").is_ok());
        assert!(create_temporary_output(&out).await.is_ok());
        assert!(
            create_temporary_output(&dir.join("missing/out.bin"))
                .await
                .is_err()
        );

        let cache = ResponseCache::new(dir.join("c"), MAX_IN_MEMORY_RESPONSE_BYTES as u64 + 16);
        let exact = vec![b'z'; MAX_IN_MEMORY_RESPONSE_BYTES + 8];
        let mut state = CollectorState::default();
        assert!(state.push_chunk(&exact, Some(&cache), None).await.is_ok());
        assert!(
            state
                .push_chunk(&[b'y'; 8], Some(&cache), None)
                .await
                .is_ok()
        );
        let done = state.finish().await;
        assert!(done.file.is_some() && done.retention_error.is_none());
        drop(done);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn collector_state_reports_cache_init_failure_and_skips_after_limit() {
        let blocker = std::env::temp_dir().join(format!("probe-http-file-{}", std::process::id()));
        assert!(std::fs::write(&blocker, b"not a dir").is_ok());
        let cache = ResponseCache::new(blocker.clone(), MAX_IN_MEMORY_RESPONSE_BYTES as u64 + 64);
        let big = vec![b'a'; MAX_IN_MEMORY_RESPONSE_BYTES + 8];
        let mut state = CollectorState::default();
        assert!(state.push_chunk(&big, Some(&cache), None).await.is_ok());
        assert!(
            state
                .push_chunk(&[b'b'; 8], Some(&cache), None)
                .await
                .is_ok()
        );
        let done = state.finish().await;
        assert!(!done.complete && done.file.is_none());
        assert!(
            done.retention_error
                .as_deref()
                .is_some_and(|m| m.contains("initialize"))
        );
        std::fs::remove_file(&blocker).ok();
    }
}
