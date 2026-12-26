use std::{
    io,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::{SystemTime, UNIX_EPOCH},
};

static BODY_SEQUENCE: AtomicU64 = AtomicU64::new(0);
static SESSION_SEQUENCE: AtomicU64 = AtomicU64::new(0);

/// A process-safe, quota-bounded cache for complete large response bodies.
#[derive(Clone, Debug)]
pub struct ResponseCache {
    inner: Arc<ResponseCacheInner>,
}

#[derive(Debug)]
struct ResponseCacheInner {
    directory: PathBuf,
    quota_bytes: u64,
    session: Mutex<Option<ResponseCacheSession>>,
}

#[derive(Debug)]
struct ResponseCacheSession {
    directory: PathBuf,
    _lease: std::fs::File,
}

impl ResponseCache {
    /// Creates a lazily initialized cache rooted at `directory`.
    #[must_use]
    pub fn new(directory: PathBuf, quota_bytes: u64) -> Self {
        Self {
            inner: Arc::new(ResponseCacheInner {
                directory,
                quota_bytes,
                session: Mutex::new(None),
            }),
        }
    }

    /// Returns the maximum combined size of retained response bodies.
    #[must_use]
    pub fn quota_bytes(&self) -> u64 {
        self.inner.quota_bytes
    }

    /// Initializes the process session and removes cache sessions left by crashes.
    ///
    /// This performs filesystem I/O and should run off a UI thread.
    ///
    /// # Errors
    ///
    /// Returns an I/O error when the cache directory or session lease cannot be
    /// created or when stale session cleanup fails.
    pub fn initialize(&self) -> io::Result<()> {
        self.ensure_session().map(drop)
    }

    pub(crate) fn reserve(
        &self,
        expected_bytes: Option<u64>,
        minimum_bytes: u64,
    ) -> Result<ResponseCacheReservation, ResponseCacheReservationError> {
        let session_directory = self
            .ensure_session()
            .map_err(ResponseCacheReservationError::Io)?;
        let _quota_lock = locked_file(&self.inner.directory.join("quota.lock"))
            .map_err(ResponseCacheReservationError::Io)?;
        recover_orphaned_sessions(&self.inner.directory, Some(&session_directory))
            .map_err(ResponseCacheReservationError::Io)?;

        let used = retained_body_bytes(&self.inner.directory)
            .map_err(ResponseCacheReservationError::Io)?;
        let available = self.inner.quota_bytes.saturating_sub(used);
        let reserved_bytes =
            expected_bytes.map_or(available, |expected| expected.max(minimum_bytes));
        if reserved_bytes > available {
            return Err(ResponseCacheReservationError::QuotaExceeded);
        }

        let (file, path) = allocate_body_file(&session_directory, reserved_bytes)
            .map_err(ResponseCacheReservationError::Io)?;
        Ok(ResponseCacheReservation {
            file,
            body_file: ResponseBodyFile {
                inner: Arc::new(ResponseBodyFileInner {
                    path,
                    _cache: self.clone(),
                }),
            },
            max_bytes: reserved_bytes,
        })
    }

    fn ensure_session(&self) -> io::Result<PathBuf> {
        let mut session = self
            .inner
            .session
            .lock()
            .map_err(|_| io::Error::other("response cache state is unavailable"))?;
        if let Some(session) = session.as_ref() {
            return Ok(session.directory.clone());
        }

        std::fs::create_dir_all(&self.inner.directory)?;
        let _quota_lock = locked_file(&self.inner.directory.join("quota.lock"))?;
        recover_orphaned_sessions(&self.inner.directory, None)?;

        let directory = create_session_directory(&self.inner.directory)?;
        let lease = locked_file(&directory.join("session.lock"))?;
        *session = Some(ResponseCacheSession {
            directory: directory.clone(),
            _lease: lease,
        });
        Ok(directory)
    }
}

fn allocate_body_file(
    session_directory: &Path,
    reserved_bytes: u64,
) -> io::Result<(std::fs::File, PathBuf)> {
    loop {
        let sequence = BODY_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let path = session_directory.join(format!("response-{sequence}.body"));
        match create_private_file(&path) {
            Ok(file) => return finalize_body_file(file, path, reserved_bytes),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    }
}

fn finalize_body_file(
    file: std::fs::File,
    path: PathBuf,
    reserved_bytes: u64,
) -> io::Result<(std::fs::File, PathBuf)> {
    if let Err(error) = file.set_len(reserved_bytes) {
        drop(file);
        std::fs::remove_file(&path).ok();
        return Err(error);
    }
    Ok((file, path))
}

fn create_session_directory(base: &Path) -> io::Result<PathBuf> {
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    create_session_directory_at(base, timestamp)
}

fn create_session_directory_at(base: &Path, timestamp: u128) -> io::Result<PathBuf> {
    loop {
        let sequence = SESSION_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let path = base.join(format!(
            "session-{}-{timestamp}-{sequence}",
            std::process::id()
        ));
        match std::fs::create_dir(&path) {
            Ok(()) => return Ok(path),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    }
}

impl PartialEq for ResponseCache {
    fn eq(&self, other: &Self) -> bool {
        self.inner.directory == other.inner.directory
            && self.inner.quota_bytes == other.inner.quota_bytes
    }
}

impl Eq for ResponseCache {}

/// An automatically managed complete response body stored on disk.
///
/// Clones share ownership. The file is removed when the final owner is dropped.
#[derive(Clone, Debug)]
pub struct ResponseBodyFile {
    inner: Arc<ResponseBodyFileInner>,
}

#[derive(Debug)]
struct ResponseBodyFileInner {
    path: PathBuf,
    _cache: ResponseCache,
}

impl ResponseBodyFile {
    /// Returns the complete body's path for bounded or streaming reads.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.inner.path
    }
}

impl PartialEq for ResponseBodyFile {
    fn eq(&self, other: &Self) -> bool {
        self.inner.path == other.inner.path
    }
}

impl Eq for ResponseBodyFile {}

impl Drop for ResponseBodyFileInner {
    fn drop(&mut self) {
        std::fs::remove_file(&self.path).ok();
    }
}

pub(crate) struct ResponseCacheReservation {
    pub(crate) file: std::fs::File,
    pub(crate) body_file: ResponseBodyFile,
    pub(crate) max_bytes: u64,
}

pub(crate) enum ResponseCacheReservationError {
    QuotaExceeded,
    Io(io::Error),
}

fn create_private_file(path: &Path) -> io::Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true).write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    let file = options.open(path)?;
    if let Err(error) = set_private_permissions(&file) {
        drop(file);
        std::fs::remove_file(path).ok();
        return Err(error);
    }
    Ok(file)
}

fn open_lock_file(path: &Path) -> io::Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    let file = options.open(path)?;
    set_private_permissions(&file)?;
    Ok(file)
}

fn locked_file(path: &Path) -> io::Result<std::fs::File> {
    let file = open_lock_file(path)?;
    file.lock()?;
    Ok(file)
}

fn set_private_permissions(file: &std::fs::File) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    }
    #[cfg(not(unix))]
    let _ = file;
    Ok(())
}

fn recover_orphaned_sessions(base: &Path, current: Option<&Path>) -> io::Result<()> {
    for entry in std::fs::read_dir(base)? {
        let entry = entry?;
        let path = entry.path();
        if !entry.file_type()?.is_dir()
            || !entry.file_name().to_string_lossy().starts_with("session-")
            || current == Some(path.as_path())
        {
            continue;
        }
        try_remove_orphan(&path);
    }
    Ok(())
}

fn try_remove_orphan(path: &Path) {
    let Ok(lease) = open_lock_file(&path.join("session.lock")) else {
        return;
    };
    if lease.try_lock().is_ok() {
        drop(lease);
        std::fs::remove_dir_all(path).ok();
    }
}

fn retained_body_bytes(base: &Path) -> io::Result<u64> {
    let mut total = 0_u64;
    for entry in std::fs::read_dir(base)? {
        let entry = entry?;
        if !entry.file_type()?.is_dir() {
            continue;
        }
        for file in std::fs::read_dir(entry.path())? {
            let file = file?;
            if file.file_type()?.is_file() && file.file_name().to_string_lossy().ends_with(".body")
            {
                total = total.saturating_add(file.metadata()?.len());
            }
        }
    }
    Ok(total)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_cache_dir(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        std::env::temp_dir().join(format!(
            "probe-http-cache-{}-{nanos}-{label}",
            std::process::id()
        ))
    }

    #[test]
    fn reserve_equality_and_orphan_recovery_cover_cache_paths() {
        let dir = temp_cache_dir("ops");
        let cache = ResponseCache::new(dir.clone(), 4096);
        let same = ResponseCache::new(dir.clone(), 4096);
        let different = ResponseCache::new(dir.clone(), 8192);
        assert_eq!(cache, same);
        assert_ne!(cache, different);
        assert_eq!(cache.quota_bytes(), 4096);
        assert!(cache.initialize().is_ok());

        let orphan = dir.join("session-stale");
        assert!(std::fs::create_dir_all(&orphan).is_ok());
        assert!(std::fs::write(dir.join("ignored.txt"), b"x").is_ok());
        let first = cache.reserve(None, 64);
        let Ok(first) = first else {
            assert!(first.is_ok(), "first reserve should succeed");
            return;
        };
        assert!(!orphan.exists(), "orphan should be removed");
        assert_eq!(first.max_bytes, 4096);
        assert_eq!(first.body_file, first.body_file.clone());
        assert!(matches!(
            cache.reserve(Some(1), 1),
            Err(ResponseCacheReservationError::QuotaExceeded)
        ));
        let path = first.body_file.path().to_owned();
        drop(first);
        assert!(!path.exists(), "drop should delete body file");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn allocators_retry_on_existing_collision_and_propagate_other_errors() {
        let dir = temp_cache_dir("collide");
        assert!(std::fs::create_dir_all(&dir).is_ok());
        let next_body = BODY_SEQUENCE.load(Ordering::Relaxed);
        let body_clash = dir.join(format!("response-{next_body}.body"));
        assert!(std::fs::write(&body_clash, b"x").is_ok());
        assert!(allocate_body_file(&dir, 16).is_ok());
        let missing = dir.join("missing");
        assert!(allocate_body_file(&missing, 16).is_err());

        let next_sess = SESSION_SEQUENCE.load(Ordering::Relaxed);
        let sess_clash = dir.join(format!("session-{}-42-{next_sess}", std::process::id()));
        assert!(std::fs::create_dir(&sess_clash).is_ok());
        assert!(create_session_directory_at(&dir, 42).is_ok());
        assert!(create_session_directory_at(&missing, 42).is_err());
        std::fs::remove_dir_all(&dir).ok();
    }
}
