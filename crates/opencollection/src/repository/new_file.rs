use std::{
    fs,
    fs::OpenOptions,
    io::{self, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

#[derive(Debug)]
pub(super) enum NewFileError {
    AlreadyExists,
    Io(io::Error),
}

/// Durably publishes `contents` at a previously nonexistent path.
///
/// The final hard link is an atomic create-if-absent operation. Cleanup failure
/// after publication is deliberately ignored because the destination is already
/// durable and visible.
pub(super) fn write_new_file(path: &Path, contents: &[u8]) -> Result<(), NewFileError> {
    ensure_parent_directory(path)?;
    let (temporary_path, file) = create_unique_temporary_file(path)?;
    let write_result = write_and_link(file, &temporary_path, path, contents);
    drop(fs::remove_file(&temporary_path));
    map_publish_result(write_result)
}

fn ensure_parent_directory(path: &Path) -> Result<(), NewFileError> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
        && !parent.exists()
    {
        fs::create_dir_all(parent).map_err(NewFileError::Io)?;
    }
    Ok(())
}

fn write_and_link(
    mut file: fs::File,
    temporary_path: &Path,
    path: &Path,
    contents: &[u8],
) -> io::Result<()> {
    file.write_all(contents)?;
    file.sync_all()?;
    drop(file);
    fs::hard_link(temporary_path, path)
}

fn map_publish_result(result: io::Result<()>) -> Result<(), NewFileError> {
    match result {
        Ok(()) => Ok(()),
        Err(source) if source.kind() == io::ErrorKind::AlreadyExists => {
            Err(NewFileError::AlreadyExists)
        }
        Err(source) => Err(NewFileError::Io(source)),
    }
}

fn create_unique_temporary_file(path: &Path) -> Result<(PathBuf, fs::File), NewFileError> {
    static NEXT_TEMPORARY_ID: AtomicU64 = AtomicU64::new(0);

    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty());
    let directory = parent.unwrap_or_else(|| Path::new("."));
    let filename = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("collection.yml");
    for _ in 0..128 {
        let id = NEXT_TEMPORARY_ID.fetch_add(1, Ordering::Relaxed);
        let candidate = directory.join(format!(
            ".{filename}.probe-import-{}-{id}.tmp",
            std::process::id()
        ));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(file) => return Ok((candidate, file)),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(source) => return Err(NewFileError::Io(source)),
        }
    }
    Err(NewFileError::Io(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "could not allocate a unique import temporary file",
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn write_new_file_reports_existing_destination_and_io_errors() {
        let root = std::env::temp_dir().join(format!(
            "probe-new-file-test-{}-{}",
            std::process::id(),
            NEXT_TEST_ID.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&root).unwrap();
        let existing = root.join("existing.yml");
        fs::write(&existing, b"keep").unwrap();
        assert!(matches!(
            write_new_file(&existing, b"new"),
            Err(NewFileError::AlreadyExists)
        ));
        assert_eq!(fs::read(&existing).unwrap(), b"keep");

        let nested = root.join("missing-dir").join("file.yml");
        write_new_file(&nested, b"content").unwrap();
        assert_eq!(fs::read(&nested).unwrap(), b"content");

        let blocker = root.join("blocker");
        fs::write(&blocker, b"file").unwrap();
        let impossible = blocker.join("child.yml");
        assert!(matches!(
            write_new_file(&impossible, b"x"),
            Err(NewFileError::Io(_))
        ));

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn write_new_file_reports_io_error_for_rejected_temporary_creation() {
        let root = std::env::temp_dir().join(format!(
            "probe-new-file-io-test-{}-{}",
            std::process::id(),
            NEXT_TEST_ID.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&root).unwrap();
        let destination = root.join("target.yml");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut permissions = fs::metadata(&root).unwrap().permissions();
            permissions.set_mode(0o555);
            fs::set_permissions(&root, permissions).unwrap();
            let result = write_new_file(&destination, b"x");
            let mut restore = fs::metadata(&root).unwrap().permissions();
            restore.set_mode(0o755);
            fs::set_permissions(&root, restore).unwrap();
            assert!(matches!(result, Err(NewFileError::Io(_))));
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn map_publish_result_distinguishes_existing_and_other_errors() {
        assert!(map_publish_result(Ok(())).is_ok());
        let existing = io::Error::new(io::ErrorKind::AlreadyExists, "exists");
        assert!(matches!(
            map_publish_result(Err(existing)),
            Err(NewFileError::AlreadyExists)
        ));
        let denied = io::Error::new(io::ErrorKind::PermissionDenied, "denied");
        assert!(matches!(
            map_publish_result(Err(denied)),
            Err(NewFileError::Io(_))
        ));
    }

    static NEXT_TEST_ID: AtomicU64 = AtomicU64::new(0);
}
