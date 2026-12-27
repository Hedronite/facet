//! facet-lattice: run-history store for Facet.
//!
//! Sits beside an OpenCollection workspace and remembers every run.
//! It never holds the collection itself; OpenCollection YAML on disk stays
//! canonical and Git stays the sync layer. Two separate database files:
//!
//! - **Workspace store** `.facet/lattice.db` next to the YAML. Run history
//!   for that workspace. Bodies are inline at or under `inline_body_max`,
//!   otherwise content-addressed files under `.facet/blobs/<sha256>`.
//! - **Machine store** `~/.local/share/facet/lattice.db` (XDG data dir).
//!   Cross-workspace state: workspace registry, run index, sessions,
//!   environments, preferences.
//!
//! Bundled SQLite is the default engine. See `docs/LATTICE-ENGINES.md` for
//! configuration, file safety, and limitations. The library is published on
//! crates.io as `facet-lattice`.

#![forbid(unsafe_code)]

mod blobs;
mod config;
mod database;
mod machine;
mod secrets;
mod store;
mod ulid;

use std::{fmt, io, path::PathBuf};

pub use blobs::{BodyInput, StoredBody, sha256_hex};
pub use config::{ConfigError, Engine, LatticeConfig, Retention, parse_byte_size, parse_retention};
pub use machine::{
    EnvEntry, EnvironmentRow, EnvironmentValue, MachineStore, SessionQuery, SessionRow,
    machine_config_dir, machine_data_dir,
};
pub use rusqlite::types::Value as SqlValue;
pub use secrets::{
    ENCRYPTED_REF_PREFIX, KEYRING_REF_PREFIX, SECRET_KEY_ENV, SecretBackend, SecretConfig,
    SecretError, StoredSecret, backend_of, delete_secret, delete_secret_with, get_secret,
    get_secret_with, put_secret, put_secret_with,
};
pub use store::{
    BLOBS_DIR, Blob, BodyRef, CONFIG_FILE, DB_FILE, FACET_DIR, GcMode, GcReport, HistoryQuery,
    NewRun, RunRow, SqlResult, WORKSPACE_FILE, WorkspaceStore,
};
pub use ulid::{is_ulid, ulid};

/// Current workspace-store schema version (highest numbered migration).
pub const WORKSPACE_SCHEMA_VERSION: i64 = 3;
/// Current machine-store schema version (highest numbered migration).
pub const MACHINE_SCHEMA_VERSION: i64 = 2;

/// Failures raised by Lattice.
#[derive(Debug)]
#[non_exhaustive]
pub enum LatticeError {
    /// The selected database engine cannot be opened with this configuration.
    Engine(String),
    /// A caller-provided SQL statement could not be parsed or prepared.
    Query(String),
    /// SQLite reported an error.
    Sqlite(rusqlite::Error),
    /// A filesystem operation failed.
    Io {
        /// Path involved in the failure.
        path: PathBuf,
        /// Underlying I/O error.
        source: io::Error,
    },
    /// Configuration could not be parsed.
    Config(ConfigError),
    /// A secret at rest operation failed.
    Secret(SecretError),
    /// A `--sql` query attempted to write.
    ReadOnlyQuery,
    /// No machine data directory could be resolved.
    NoDataDir,
}

impl LatticeError {
    fn write_detail(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Engine(message) => write!(f, "lattice engine error: {message}"),
            Self::Query(message) => write!(f, "lattice query error: {message}"),
            Self::ReadOnlyQuery => write!(
                f,
                "--sql queries are read-only; use facet commands to write"
            ),
            Self::NoDataDir => write!(
                f,
                "cannot resolve the machine data directory; set FACET_DATA_DIR"
            ),
            other => other.write_source(f),
        }
    }

    fn write_source(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Sqlite(error) => write!(f, "lattice store error: {error}"),
            Self::Io { path, source } => {
                write!(f, "lattice I/O error at {}: {source}", path.display())
            }
            Self::Config(error) => write!(f, "lattice configuration error: {error}"),
            Self::Secret(error) => write!(f, "lattice secret error: {error}"),
            _ => Ok(()),
        }
    }
}

impl fmt::Display for LatticeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.write_detail(f)
    }
}

impl std::error::Error for LatticeError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Sqlite(error) => Some(error),
            Self::Io { source, .. } => Some(source),
            Self::Config(error) => Some(error),
            Self::Secret(error) => Some(error),
            Self::Engine(_) | Self::Query(_) | Self::ReadOnlyQuery | Self::NoDataDir => None,
        }
    }
}

impl From<rusqlite::Error> for LatticeError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Sqlite(error)
    }
}

impl From<ConfigError> for LatticeError {
    fn from(error: ConfigError) -> Self {
        Self::Config(error)
    }
}

impl From<SecretError> for LatticeError {
    fn from(error: SecretError) -> Self {
        Self::Secret(error)
    }
}

fn is_sqlite_query_error(error: &rusqlite::Error) -> bool {
    match error {
        rusqlite::Error::SqliteFailure(failure, _) => matches!(
            failure.code,
            rusqlite::ErrorCode::Unknown | rusqlite::ErrorCode::ReadOnly
        ),
        rusqlite::Error::SqlInputError { .. } | rusqlite::Error::MultipleStatement => true,
        _ => false,
    }
}

impl LatticeError {
    /// Returns true when the failure is a SQLite parse or prepare failure
    /// caused by the caller's SQL rather than by the store.
    #[must_use]
    pub fn is_query_error(&self) -> bool {
        match self {
            Self::ReadOnlyQuery | Self::Query(_) => true,
            Self::Sqlite(error) => is_sqlite_query_error(error),
            _ => false,
        }
    }
}

pub(crate) fn io_error(path: impl Into<PathBuf>, source: io::Error) -> LatticeError {
    LatticeError::Io {
        path: path.into(),
        source,
    }
}

/// Current time as Unix milliseconds UTC.
#[must_use]
pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| i64::try_from(duration.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use std::{error::Error, io};

    use super::{ConfigError, LatticeError, SecretError, io_error, now_ms};

    #[test]
    fn lattice_error_formats_and_chains_sources() {
        let io_err = io_error(
            "missing.db",
            io::Error::new(io::ErrorKind::NotFound, "gone"),
        );
        let config_err = LatticeError::from(ConfigError::InvalidRetention("bad".into()));
        let cases = [
            (
                LatticeError::Engine("turso".into()),
                "lattice engine error: turso",
                false,
            ),
            (
                LatticeError::Query("bad sql".into()),
                "lattice query error: bad sql",
                false,
            ),
            (
                LatticeError::from(rusqlite::Error::QueryReturnedNoRows),
                "lattice store error: Query returned no rows",
                true,
            ),
            (io_err, "lattice I/O error at missing.db: gone", true),
            (
                config_err,
                "lattice configuration error: invalid retention \"bad\"; expected unlimited or e.g. 30d",
                true,
            ),
        ];
        for (err, expected, has_source) in cases {
            assert_eq!(err.to_string(), expected);
            assert_eq!(err.source().is_some(), has_source, "{expected}");
        }
        assert_remaining_error_variants();
    }

    fn assert_remaining_error_variants() {
        let cases = [
            (
                LatticeError::from(SecretError::EmptySecretKey),
                "lattice secret error: FACET_SECRET_KEY is set but empty",
                true,
            ),
            (
                LatticeError::ReadOnlyQuery,
                "--sql queries are read-only; use facet commands to write",
                false,
            ),
            (
                LatticeError::NoDataDir,
                "cannot resolve the machine data directory; set FACET_DATA_DIR",
                false,
            ),
        ];
        for (err, expected, has_source) in cases {
            assert_eq!(err.to_string(), expected);
            assert_eq!(err.source().is_some(), has_source, "{expected}");
        }
    }

    #[test]
    fn is_query_error_classifies_caller_sql_failures() {
        assert!(LatticeError::ReadOnlyQuery.is_query_error());
        assert!(LatticeError::Query("bad".into()).is_query_error());
        assert!(LatticeError::from(rusqlite::Error::MultipleStatement).is_query_error());
        assert!(
            LatticeError::from(rusqlite::Error::SqlInputError {
                error: rusqlite::ffi::Error::new(1),
                msg: "syntax".into(),
                sql: "SELECT".into(),
                offset: 0,
            })
            .is_query_error()
        );
        for code in [
            rusqlite::ffi::ErrorCode::Unknown,
            rusqlite::ffi::ErrorCode::ReadOnly,
        ] {
            let err = rusqlite::Error::SqliteFailure(
                rusqlite::ffi::Error {
                    code,
                    extended_code: 0,
                },
                None,
            );
            assert!(LatticeError::from(err).is_query_error());
        }
        let busy = rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error {
                code: rusqlite::ffi::ErrorCode::DatabaseBusy,
                extended_code: 0,
            },
            None,
        );
        assert!(!LatticeError::from(busy).is_query_error());
        assert!(!LatticeError::NoDataDir.is_query_error());
        assert!(!LatticeError::from(rusqlite::Error::QueryReturnedNoRows).is_query_error());
        assert!(now_ms() > 0);
    }
}
