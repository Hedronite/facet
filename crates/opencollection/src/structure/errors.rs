use std::{error::Error, fmt, io, path::PathBuf};

use crate::repository::SaveError;

use super::{ItemKind, StructureResult};

/// A stable structural editing failure.
#[non_exhaustive]
#[derive(Debug)]
pub enum StructureError {
    /// The selected item does not exist.
    ItemNotFound {
        /// Kind of item that was not found.
        kind: ItemKind,
        /// Selector that did not resolve.
        selector: String,
    },
    /// The destination parent folder does not exist.
    DestinationNotFound(String),
    /// An item already exists at the destination.
    DuplicateDestination(String),
    /// The destination selector or target path is invalid.
    InvalidDestination(String),
    /// The item name is empty or has no usable path characters.
    InvalidName(String),
    /// The requested insertion index exceeds the child count.
    InvalidIndex {
        /// Requested insertion index.
        index: usize,
        /// Number of children at the destination.
        child_count: usize,
    },
    /// The workspace is in-memory and cannot be structurally edited on disk.
    ReadOnlySource,
    /// A source file changed after it was loaded.
    ConcurrentModification(PathBuf),
    /// A structural operation requires operator recovery from snapshots.
    RecoveryRequired(String),
    /// The operation committed but reloading the workspace failed.
    CommittedRefreshFailed {
        /// Result of the committed operation.
        result: Box<StructureResult>,
        /// Reload error message.
        message: String,
    },
    /// The operation committed but cleanup of a tombstone failed.
    CommittedCleanupFailed {
        /// Result of the committed operation.
        result: Box<StructureResult>,
        /// Tombstone path that still needs cleanup.
        path: PathBuf,
        /// Cleanup error message.
        message: String,
    },
    /// A retained document no longer has the expected shape.
    InvalidDocument(String),
    /// A filesystem operation failed.
    Io {
        /// Path that failed.
        path: PathBuf,
        /// Underlying filesystem error.
        source: io::Error,
    },
}

impl StructureError {
    /// Returns the stable category used by automation adapters.
    #[must_use]
    pub const fn category(&self) -> &'static str {
        match self {
            Self::ItemNotFound { .. }
            | Self::DestinationNotFound(_)
            | Self::DuplicateDestination(_) => self.selector_lookup_category(),
            Self::InvalidDestination(_) | Self::InvalidName(_) | Self::InvalidIndex { .. } => {
                self.selector_validation_category()
            }
            Self::ReadOnlySource | Self::ConcurrentModification(_) | Self::RecoveryRequired(_) => {
                self.state_category()
            }
            Self::CommittedRefreshFailed { .. }
            | Self::CommittedCleanupFailed { .. }
            | Self::InvalidDocument(_)
            | Self::Io { .. } => self.persistence_category(),
        }
    }

    const fn selector_lookup_category(&self) -> &'static str {
        match self {
            Self::ItemNotFound {
                kind: ItemKind::Request,
                ..
            } => "request_not_found",
            Self::ItemNotFound {
                kind: ItemKind::Folder,
                ..
            } => "folder_not_found",
            Self::DestinationNotFound(_) => "destination_not_found",
            Self::DuplicateDestination(_) => "duplicate_destination",
            _ => "persistence_error",
        }
    }

    const fn selector_validation_category(&self) -> &'static str {
        match self {
            Self::InvalidDestination(_) => "invalid_destination",
            Self::InvalidName(_) => "invalid_name",
            Self::InvalidIndex { .. } => "invalid_index",
            _ => "persistence_error",
        }
    }

    const fn state_category(&self) -> &'static str {
        match self {
            Self::ReadOnlySource => "persistence_read_only",
            Self::ConcurrentModification(_) => "workspace_modified",
            Self::RecoveryRequired(_) => "recovery_required",
            _ => "persistence_error",
        }
    }

    const fn persistence_category(&self) -> &'static str {
        match self {
            Self::CommittedRefreshFailed { .. } => "committed_refresh_failed",
            Self::CommittedCleanupFailed { .. } => "committed_cleanup_failed",
            Self::InvalidDocument(_) | Self::Io { .. } => "persistence_error",
            _ => "persistence_error",
        }
    }
}

impl fmt::Display for StructureError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ItemNotFound { .. }
            | Self::DestinationNotFound(_)
            | Self::DuplicateDestination(_) => fmt_selector_lookup(self, formatter),
            Self::InvalidDestination(_)
            | Self::InvalidName(_)
            | Self::InvalidIndex { .. }
            | Self::ReadOnlySource => fmt_selector_validation(self, formatter),
            Self::ConcurrentModification(_)
            | Self::RecoveryRequired(_)
            | Self::CommittedRefreshFailed { .. } => fmt_commit_state(self, formatter),
            Self::CommittedCleanupFailed { .. } | Self::InvalidDocument(_) | Self::Io { .. } => {
                fmt_commit_cleanup(self, formatter)
            }
        }
    }
}

fn fmt_selector_lookup(error: &StructureError, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
    match error {
        StructureError::ItemNotFound { kind, selector } => {
            write!(
                formatter,
                "{} selector not found: {selector}",
                kind.as_str()
            )
        }
        StructureError::DestinationNotFound(selector) => {
            write!(formatter, "destination folder not found: {selector}")
        }
        StructureError::DuplicateDestination(selector) => {
            write!(formatter, "destination already exists: {selector}")
        }
        _ => Ok(()),
    }
}

fn fmt_selector_validation(
    error: &StructureError,
    formatter: &mut fmt::Formatter<'_>,
) -> fmt::Result {
    match error {
        StructureError::InvalidDestination(message) | StructureError::InvalidName(message) => {
            formatter.write_str(message)
        }
        StructureError::InvalidIndex { index, child_count } => write!(
            formatter,
            "insertion index {index} exceeds child count {child_count}"
        ),
        StructureError::ReadOnlySource => {
            formatter.write_str("an in-memory workspace is read-only")
        }
        _ => Ok(()),
    }
}

fn fmt_commit_state(error: &StructureError, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
    match error {
        StructureError::ConcurrentModification(path) => write!(
            formatter,
            "refusing to overwrite externally modified file: {}",
            path.display()
        ),
        StructureError::RecoveryRequired(message) => {
            write!(
                formatter,
                "structural operation requires recovery: {message}"
            )
        }
        StructureError::CommittedRefreshFailed { result, message } => write!(
            formatter,
            "structural operation committed at {} but workspace refresh failed: {message}",
            result.selector.as_deref().unwrap_or("<deleted>")
        ),
        _ => Ok(()),
    }
}

fn fmt_commit_cleanup(error: &StructureError, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
    match error {
        StructureError::CommittedCleanupFailed { path, message, .. } => write!(
            formatter,
            "structural operation committed but cleanup is required at {}: {message}",
            path.display()
        ),
        StructureError::InvalidDocument(message) => formatter.write_str(message),
        StructureError::Io { path, source } => write!(formatter, "{}: {source}", path.display()),
        _ => Ok(()),
    }
}

impl Error for StructureError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Io { source, .. } => Some(source),
            _ => None,
        }
    }
}

impl From<SaveError> for StructureError {
    fn from(error: SaveError) -> Self {
        match error {
            SaveError::ReadOnlySource => Self::ReadOnlySource,
            SaveError::ConcurrentModification(path) => Self::ConcurrentModification(path),
            SaveError::InvalidDocument(message) => Self::InvalidDocument(message),
            other => convert_save_context(other),
        }
    }
}

fn convert_save_context(error: SaveError) -> StructureError {
    match error {
        SaveError::Serialize(error) => StructureError::InvalidDocument(error.to_string()),
        SaveError::Io { path, source } => StructureError::Io { path, source },
        SaveError::RequestNotFound(selector) => StructureError::ItemNotFound {
            kind: ItemKind::Request,
            selector,
        },
        other => convert_save_fallback(other),
    }
}

fn convert_save_fallback(error: SaveError) -> StructureError {
    match error {
        SaveError::EmptyUpdate => {
            StructureError::InvalidDocument("empty structural update".to_owned())
        }
        SaveError::Environment(error) => StructureError::InvalidDocument(error.to_string()),
        _ => StructureError::InvalidDocument("unsupported structural save error".to_owned()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn result() -> Box<StructureResult> {
        Box::new(StructureResult {
            kind: ItemKind::Request,
            previous_selector: None,
            selector: None,
            parent: None,
            index: None,
            selector_remaps: std::collections::BTreeMap::new(),
        })
    }

    fn assert_error(error: &StructureError, category: &str, expected_source: Option<()>) {
        assert_eq!(error.category(), category, "{error:?}");
        assert!(!error.to_string().is_empty(), "{error:?}");
        assert_eq!(
            error.source().is_some(),
            expected_source.is_some(),
            "{error:?}"
        );
    }

    #[test]
    fn structure_error_lookup_categories_and_display() {
        let cases = [
            (
                StructureError::ItemNotFound {
                    kind: ItemKind::Request,
                    selector: "items/0".to_owned(),
                },
                "request_not_found",
                None,
            ),
            (
                StructureError::ItemNotFound {
                    kind: ItemKind::Folder,
                    selector: "items/0".to_owned(),
                },
                "folder_not_found",
                None,
            ),
            (
                StructureError::DestinationNotFound("items/9".to_owned()),
                "destination_not_found",
                None,
            ),
            (
                StructureError::DuplicateDestination("items/0".to_owned()),
                "duplicate_destination",
                None,
            ),
        ];
        for (error, category, has_source) in cases {
            assert_error(&error, category, has_source);
        }
    }

    #[test]
    fn structure_error_validation_and_state_categories_and_display() {
        let cases = [
            (
                StructureError::InvalidDestination("bad".to_owned()),
                "invalid_destination",
                None,
            ),
            (
                StructureError::InvalidName("bad".to_owned()),
                "invalid_name",
                None,
            ),
            (
                StructureError::InvalidIndex {
                    index: 4,
                    child_count: 2,
                },
                "invalid_index",
                None,
            ),
            (
                StructureError::ReadOnlySource,
                "persistence_read_only",
                None,
            ),
            (
                StructureError::ConcurrentModification(PathBuf::from("a.yml")),
                "workspace_modified",
                None,
            ),
            (
                StructureError::RecoveryRequired("snapshots".to_owned()),
                "recovery_required",
                None,
            ),
        ];
        for (error, category, has_source) in cases {
            assert_error(&error, category, has_source);
        }
    }

    #[test]
    fn structure_error_persistence_categories_and_display() {
        let cases = [
            (
                StructureError::CommittedRefreshFailed {
                    result: result(),
                    message: "read failed".to_owned(),
                },
                "committed_refresh_failed",
                None,
            ),
            (
                StructureError::CommittedCleanupFailed {
                    result: result(),
                    path: PathBuf::from("tombstone"),
                    message: "cleanup failed".to_owned(),
                },
                "committed_cleanup_failed",
                None,
            ),
            (
                StructureError::InvalidDocument("bad".to_owned()),
                "persistence_error",
                None,
            ),
            (
                StructureError::Io {
                    path: PathBuf::from("a.yml"),
                    source: io::Error::other("denied"),
                },
                "persistence_error",
                Some(()),
            ),
        ];
        for (error, category, has_source) in cases {
            assert_error(&error, category, has_source);
        }
    }

    #[test]
    fn structure_error_committed_refresh_renders_selector_or_deleted_marker() {
        let formatter_error = StructureError::CommittedRefreshFailed {
            result: Box::new(StructureResult {
                kind: ItemKind::Request,
                previous_selector: None,
                selector: Some("items/0".to_owned()),
                parent: None,
                index: Some(0),
                selector_remaps: std::collections::BTreeMap::new(),
            }),
            message: "failed".to_owned(),
        };
        assert!(formatter_error.to_string().contains("items/0"));
    }

    #[test]
    fn from_save_error_covers_all_variants() {
        let yaml = serde_yaml_ng::from_str::<serde_yaml_ng::Value>("[").unwrap_err();
        let cases = [
            (SaveError::ReadOnlySource, "persistence_read_only"),
            (
                SaveError::ConcurrentModification(PathBuf::from("a.yml")),
                "workspace_modified",
            ),
            (
                SaveError::InvalidDocument("bad".to_owned()),
                "persistence_error",
            ),
            (SaveError::Serialize(yaml), "persistence_error"),
            (
                SaveError::Io {
                    path: PathBuf::from("a.yml"),
                    source: io::Error::other("denied"),
                },
                "persistence_error",
            ),
            (
                SaveError::RequestNotFound("items/0".to_owned()),
                "request_not_found",
            ),
            (SaveError::EmptyUpdate, "persistence_error"),
            (
                SaveError::Environment(
                    probe_core::EnvironmentResolutionError::EnvironmentNotFound("dev".to_owned()),
                ),
                "persistence_error",
            ),
        ];
        for (error, expected) in cases {
            let converted = StructureError::from(error);
            assert_eq!(converted.category(), expected);
        }
        let unconvertible = convert_save_fallback(SaveError::ReadOnlySource);
        assert_eq!(unconvertible.category(), "persistence_error");
    }

    #[test]
    fn from_save_error_preserves_specific_messages() {
        let empty = StructureError::from(SaveError::EmptyUpdate);
        assert!(
            empty.to_string().contains("empty structural update"),
            "{empty}"
        );
        let environment =
            probe_core::EnvironmentResolutionError::EnvironmentNotFound("dev".to_owned());
        let converted = StructureError::from(SaveError::Environment(environment));
        assert!(converted.to_string().contains("dev"), "{converted}");
    }
}
