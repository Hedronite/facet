//! Workspace input (mirrors `probe-cli`) plus Lattice store location.

use std::{
    io::Read,
    path::{Path, PathBuf},
};

use lattice::WorkspaceStore;
use probe_opencollection::{LoadedWorkspace, load_workspace, load_workspace_from_str};

use crate::FacetError;

#[derive(Debug)]
pub(crate) enum WorkspaceInput {
    Path(PathBuf),
    Stdin,
}

impl WorkspaceInput {
    pub(crate) fn from_argument(argument: &str) -> Self {
        if argument == "-" {
            Self::Stdin
        } else {
            Self::Path(PathBuf::from(argument))
        }
    }

    /// Directory beside the collection: the workspace root for Lattice.
    pub(crate) fn base_directory(&self) -> Option<PathBuf> {
        match self {
            Self::Path(path) if path.is_dir() => Some(path.clone()),
            Self::Path(path) => Some(path.parent().map_or_else(
                || PathBuf::from("."),
                |parent| {
                    if parent.as_os_str().is_empty() {
                        PathBuf::from(".")
                    } else {
                        parent.to_owned()
                    }
                },
            )),
            Self::Stdin => None,
        }
    }
}

pub(crate) fn load(
    input: &WorkspaceInput,
    stdin: &mut impl Read,
) -> Result<LoadedWorkspace, FacetError> {
    match input {
        WorkspaceInput::Path(path) => load_workspace(path),
        WorkspaceInput::Stdin => {
            let mut source = String::new();
            stdin
                .read_to_string(&mut source)
                .map_err(|error| FacetError::stdin(&error))?;
            load_workspace_from_str(&source)
        }
    }
    .map_err(|error| FacetError::invalid_workspace(error.to_string()))
}

pub(crate) use facet_record::ConfigOverrides;

/// Reads `--inline-body-max` / `--history-retention` from parsed arguments.
pub(crate) fn overrides_from_parsed(
    parsed: &crate::args::Parsed,
) -> Result<ConfigOverrides, FacetError> {
    let inline_body_max = parsed
        .value("--inline-body-max")?
        .map(lattice::parse_byte_size)
        .transpose()
        .map_err(|error| FacetError::invalid_arguments(error.to_string()))?;
    let history_retention = parsed
        .value("--history-retention")?
        .map(lattice::parse_retention)
        .transpose()
        .map_err(|error| FacetError::invalid_arguments(error.to_string()))?;
    Ok(ConfigOverrides {
        inline_body_max,
        history_retention,
    })
}

/// Opens or creates the store for `root` with the shared configuration path.
pub(crate) fn open_store(
    root: &Path,
    overrides: &ConfigOverrides,
) -> Result<WorkspaceStore, FacetError> {
    facet_record::open_store(root, overrides).map_err(FacetError::lattice)
}

/// Finds the workspace root for an optional path argument (default: cwd).
pub(crate) fn locate_root(path: Option<&str>) -> (PathBuf, Option<PathBuf>) {
    let start = path.map_or_else(|| PathBuf::from("."), PathBuf::from);
    let root = WorkspaceStore::discover(&start);
    (start, root)
}

#[cfg(test)]
mod tests {
    use std::io;

    use super::*;
    use crate::{FacetError, args};

    fn ensure_eq<A: PartialEq<B> + std::fmt::Debug, B: std::fmt::Debug>(
        actual: &A,
        expected: &B,
        message: &str,
    ) {
        assert!(actual == expected, "{message}: {actual:?} != {expected:?}");
    }

    struct FailingReader;

    impl Read for FailingReader {
        fn read(&mut self, _buf: &mut [u8]) -> io::Result<usize> {
            Err(io::Error::other("read failed"))
        }
    }

    #[test]
    fn workspace_input_classifies_arguments_and_base_directories() {
        let stdin = WorkspaceInput::from_argument("-");
        assert!(matches!(stdin, WorkspaceInput::Stdin), "dash is stdin");
        ensure_eq(&stdin.base_directory(), &None, "stdin has no base");
        let file = WorkspaceInput::from_argument("sub/collection.yml");
        ensure_eq(
            &file.base_directory(),
            &Some(std::path::PathBuf::from("sub")),
            "nested file base",
        );
        let bare = WorkspaceInput::from_argument("collection.yml");
        ensure_eq(
            &bare.base_directory(),
            &Some(std::path::PathBuf::from(".")),
            "bare file base",
        );
        ensure_eq(
            &WorkspaceInput::from_argument(".").base_directory(),
            &Some(std::path::PathBuf::from(".")),
            "directory base",
        );
    }

    #[test]
    fn load_reads_valid_stdin_and_reports_errors() {
        let mut valid = b"opencollection: 1.0.0\ninfo:\n  name: Test\nbundled: true\nitems:\n  - info: { name: One, type: http, seq: 1 }\n    http:\n      method: GET\n      url: https://example.test\n".as_slice();
        let loaded = load(&WorkspaceInput::Stdin, &mut valid);
        assert!(loaded.is_ok(), "valid stdin loads");
        let error = load(&WorkspaceInput::Stdin, &mut FailingReader);
        ensure_eq(
            &error.err().map(|error| error.category),
            &Some("stdin_error"),
            "stdin read error",
        );
        let mut bad = b"not a collection".as_slice();
        let error = load(&WorkspaceInput::Stdin, &mut bad);
        ensure_eq(
            &error.err().map(|error| error.category),
            &Some("invalid_workspace"),
            "invalid yaml error",
        );
        let missing = load(
            &WorkspaceInput::Path(std::path::PathBuf::from("/nonexistent/collection.yml")),
            &mut io::empty(),
        );
        ensure_eq(
            &missing.err().map(|error| error.category),
            &Some("invalid_workspace"),
            "missing file error",
        );
    }

    #[test]
    fn overrides_parse_sizes_and_retention() -> Result<(), String> {
        let flags = ["--inline-body-max", "--history-retention"];
        let parsed = args::parse(
            &[
                "--inline-body-max".to_owned(),
                "64KiB".to_owned(),
                "--history-retention".to_owned(),
                "30d".to_owned(),
            ],
            &flags,
            &[],
        )
        .map_err(|error| error.message)?;
        let overrides = overrides_from_parsed(&parsed).map_err(|error| error.message)?;
        ensure_eq(&overrides.inline_body_max, &Some(65536), "inline size");
        ensure_eq(
            &overrides.history_retention.is_some(),
            &true,
            "retention parsed",
        );
        for (flag, value) in [
            ("--inline-body-max", "bad"),
            ("--history-retention", "bogus"),
        ] {
            let parsed = args::parse(&[flag.to_owned(), value.to_owned()], &flags, &[])
                .map_err(|error| error.message)?;
            let error = overrides_from_parsed(&parsed)
                .err()
                .map(|error: FacetError| error.category);
            ensure_eq(&error, &Some("invalid_arguments"), "invalid override");
        }
        Ok(())
    }

    #[test]
    fn open_store_and_locate_root_round_trip() -> Result<(), String> {
        let dir = tempfile::tempdir().map_err(|error| error.to_string())?;
        let store =
            open_store(dir.path(), &ConfigOverrides::default()).map_err(|error| error.message)?;
        ensure_eq(&store.workspace_id().is_empty(), &false, "workspace id");
        let (start, root) = locate_root(dir.path().to_str());
        ensure_eq(&start, &dir.path().to_path_buf(), "start path");
        ensure_eq(&root.is_some(), &true, "root discovered");
        Ok(())
    }
}
