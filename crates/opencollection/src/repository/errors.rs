use std::{error::Error, fmt, io, path::PathBuf};

use probe_core::EnvironmentResolutionError;

use crate::ParseError;

/// An error raised while creating an OpenCollection workspace.
#[non_exhaustive]
#[derive(Debug)]
pub enum CreateError {
    /// The destination already exists and replacement was not requested.
    AlreadyExists(PathBuf),
    /// The destination is a directory.
    IsDirectory(PathBuf),
    /// YAML serialization failed.
    Serialize(serde_yaml_ng::Error),
    /// A filesystem operation failed.
    Io {
        /// Path that could not be written.
        path: PathBuf,
        /// Underlying filesystem error.
        source: io::Error,
    },
    /// The new document could not be loaded after it was written.
    Load(LoadError),
}

impl fmt::Display for CreateError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AlreadyExists(_) | Self::IsDirectory(_) => fmt_create_path(self, formatter),
            Self::Serialize(source) => {
                write!(formatter, "cannot serialize OpenCollection YAML: {source}")
            }
            Self::Io { path, source } => {
                write!(formatter, "cannot create {}: {source}", path.display())
            }
            Self::Load(error) => write!(formatter, "{error}"),
        }
    }
}

fn fmt_create_path(error: &CreateError, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
    match error {
        CreateError::AlreadyExists(path) => {
            write!(
                formatter,
                "refusing to overwrite existing file: {}",
                path.display()
            )
        }
        CreateError::IsDirectory(path) => {
            write!(
                formatter,
                "cannot create a collection at directory {}",
                path.display()
            )
        }
        _ => Ok(()),
    }
}

impl Error for CreateError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Serialize(source) => Some(source),
            Self::Io { source, .. } => Some(source),
            Self::Load(error) => Some(error),
            _ => None,
        }
    }
}

/// An error raised while loading an OpenCollection workspace.
#[non_exhaustive]
#[derive(Debug)]
pub enum LoadError {
    /// A filesystem operation failed.
    Io {
        /// Path that could not be read.
        path: PathBuf,
        /// Underlying filesystem error.
        source: io::Error,
    },
    /// A YAML document failed to parse.
    Parse {
        /// Path whose YAML failed to parse.
        path: PathBuf,
        /// Parse error raised by the YAML layer.
        source: ParseError,
    },
    /// An unbundled collection has no root configuration file.
    MissingRoot(PathBuf),
    /// A collection item has an unsupported shape for its filesystem location.
    InvalidItem {
        /// Path of the invalid item.
        path: PathBuf,
        /// Human-readable validation failure.
        message: String,
    },
    /// The document mode does not match how the workspace was opened.
    InvalidMode {
        /// Document path with the conflicting mode.
        path: PathBuf,
        /// Whether a bundled document was expected.
        expected_bundled: bool,
    },
    /// Cross-document workspace semantics are invalid.
    Validation {
        /// Workspace path that failed validation.
        path: PathBuf,
        /// Human-readable validation failure.
        message: String,
    },
}

impl fmt::Display for LoadError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io { .. } | Self::Parse { .. } | Self::MissingRoot(_) => {
                fmt_load_source(self, formatter)
            }
            Self::InvalidItem { .. } | Self::InvalidMode { .. } | Self::Validation { .. } => {
                fmt_load_shape(self, formatter)
            }
        }
    }
}

fn fmt_load_source(error: &LoadError, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
    match error {
        LoadError::Io { path, source } => {
            write!(formatter, "failed to read {}: {source}", path.display())
        }
        LoadError::Parse { path, source } => {
            write!(formatter, "failed to parse {}: {source}", path.display())
        }
        LoadError::MissingRoot(path) => write!(
            formatter,
            "{} does not contain opencollection.yml or opencollection.yaml",
            path.display()
        ),
        _ => Ok(()),
    }
}

fn fmt_load_shape(error: &LoadError, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
    match error {
        LoadError::InvalidItem { path, message } => {
            write!(formatter, "invalid item {}: {message}", path.display())
        }
        LoadError::InvalidMode {
            path,
            expected_bundled,
        } => write!(
            formatter,
            "{} declares bundled: {}, but this workspace requires bundled: {}",
            path.display(),
            !expected_bundled,
            expected_bundled
        ),
        LoadError::Validation { path, message } => {
            write!(formatter, "invalid workspace {}: {message}", path.display())
        }
        _ => Ok(()),
    }
}

impl Error for LoadError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Io { source, .. } => Some(source),
            Self::Parse { source, .. } => Some(source),
            _ => None,
        }
    }
}

/// An error raised while persisting an OpenCollection request update.
#[non_exhaustive]
#[derive(Debug)]
pub enum SaveError {
    /// No request matched the repository selector.
    RequestNotFound(String),
    /// The requested update did not contain any changed fields.
    EmptyUpdate,
    /// The workspace came from an in-memory source such as stdin.
    ReadOnlySource,
    /// The source changed after it was loaded and was not overwritten.
    ConcurrentModification(PathBuf),
    /// A retained source document no longer has the expected OpenCollection shape.
    InvalidDocument(String),
    /// Domain environment mutation failed.
    Environment(EnvironmentResolutionError),
    /// YAML serialization failed.
    Serialize(serde_yaml_ng::Error),
    /// An atomic filesystem operation failed.
    Io {
        /// Path that could not be persisted.
        path: PathBuf,
        /// Underlying filesystem error.
        source: io::Error,
    },
}

impl fmt::Display for SaveError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::RequestNotFound(_) | Self::EmptyUpdate | Self::ReadOnlySource => {
                fmt_save_simple(self, formatter)
            }
            Self::ConcurrentModification(_) | Self::InvalidDocument(_) | Self::Environment(_) => {
                fmt_save_context(self, formatter)
            }
            Self::Serialize(_) | Self::Io { .. } => fmt_save_source(self, formatter),
        }
    }
}

fn fmt_save_simple(error: &SaveError, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
    match error {
        SaveError::RequestNotFound(selector) => {
            write!(formatter, "request selector not found: {selector}")
        }
        SaveError::EmptyUpdate => formatter.write_str("request update has no changed fields"),
        SaveError::ReadOnlySource => {
            formatter.write_str("a workspace loaded from stdin cannot be persisted")
        }
        _ => Ok(()),
    }
}

fn fmt_save_context(error: &SaveError, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
    match error {
        SaveError::ConcurrentModification(path) => write!(
            formatter,
            "refusing to overwrite externally modified file: {}",
            path.display()
        ),
        SaveError::InvalidDocument(message) => write!(
            formatter,
            "cannot update retained OpenCollection document: {message}"
        ),
        SaveError::Environment(error) => write!(formatter, "{error}"),
        _ => Ok(()),
    }
}

fn fmt_save_source(error: &SaveError, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
    match error {
        SaveError::Serialize(source) => {
            write!(formatter, "cannot serialize OpenCollection YAML: {source}")
        }
        SaveError::Io { path, source } => {
            write!(formatter, "cannot persist {}: {source}", path.display())
        }
        _ => Ok(()),
    }
}

impl Error for SaveError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Serialize(source) => Some(source),
            Self::Io { source, .. } => Some(source),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn create_error_display_and_source_cover_all_variants() {
        let yaml = serde_yaml_ng::from_str::<serde_yaml_ng::Value>("[").unwrap_err();
        let serialize = CreateError::Serialize(yaml);
        assert!(serialize.to_string().contains("cannot serialize"));
        assert!(serialize.source().is_some());
        let io = CreateError::Io {
            path: PathBuf::from("a.yml"),
            source: io::Error::other("denied"),
        };
        assert!(io.to_string().contains("cannot create a.yml"));
        assert!(io.source().is_some());
        let exists = CreateError::AlreadyExists(PathBuf::from("a.yml"));
        assert!(exists.to_string().contains("refusing to overwrite"));
        assert!(exists.source().is_none());
        let directory = CreateError::IsDirectory(PathBuf::from("a.yml"));
        assert!(directory.to_string().contains("directory a.yml"));
        assert!(directory.source().is_none());
        let load = CreateError::Load(LoadError::MissingRoot(PathBuf::from("root")));
        assert!(load.to_string().contains("root does not contain"));
        assert!(load.source().is_some());
    }

    #[test]
    fn load_error_display_and_source_cover_all_variants() {
        let io = LoadError::Io {
            path: PathBuf::from("a.yml"),
            source: io::Error::other("denied"),
        };
        assert!(io.to_string().contains("failed to read a.yml"));
        assert!(io.source().is_some());
        let yaml = serde_yaml_ng::from_str::<serde_yaml_ng::Value>("[").unwrap_err();
        let parse = LoadError::Parse {
            path: PathBuf::from("a.yml"),
            source: ParseError::new(yaml),
        };
        assert!(parse.to_string().contains("failed to parse a.yml"));
        assert!(parse.source().is_some());
        let missing = LoadError::MissingRoot(PathBuf::from("root"));
        assert!(missing.to_string().contains("does not contain"));
        assert!(missing.source().is_none());
        let item = LoadError::InvalidItem {
            path: PathBuf::from("folder.yml"),
            message: "bad".to_owned(),
        };
        assert!(item.to_string().contains("invalid item folder.yml"));
        assert!(item.source().is_none());
        let mode = LoadError::InvalidMode {
            path: PathBuf::from("a.yml"),
            expected_bundled: true,
        };
        assert!(mode.to_string().contains("requires bundled: true"));
        assert!(mode.source().is_none());
        let unbundled = LoadError::InvalidMode {
            path: PathBuf::from("a.yml"),
            expected_bundled: false,
        };
        assert!(unbundled.to_string().contains("requires bundled: false"));
        let validation = LoadError::Validation {
            path: PathBuf::from("root"),
            message: "cyclic".to_owned(),
        };
        assert!(validation.to_string().contains("invalid workspace root"));
        assert!(validation.source().is_none());
    }

    #[test]
    fn save_error_display_and_source_cover_all_variants() {
        let missing = SaveError::RequestNotFound("items/0".to_owned());
        assert!(missing.to_string().contains("request selector not found"));
        assert!(missing.source().is_none());
        let empty = SaveError::EmptyUpdate;
        assert!(empty.to_string().contains("no changed fields"));
        assert!(empty.source().is_none());
        let readonly = SaveError::ReadOnlySource;
        assert!(readonly.to_string().contains("stdin"));
        assert!(readonly.source().is_none());
        let conflict = SaveError::ConcurrentModification(PathBuf::from("a.yml"));
        assert!(conflict.to_string().contains("externally modified"));
        assert!(conflict.source().is_none());
        let invalid = SaveError::InvalidDocument("bad".to_owned());
        assert!(invalid.to_string().contains("cannot update"));
        assert!(invalid.source().is_none());
        let environment = SaveError::Environment(EnvironmentResolutionError::EnvironmentNotFound(
            "dev".to_owned(),
        ));
        assert!(environment.to_string().contains("dev"));
        assert!(environment.source().is_none());
        let yaml = serde_yaml_ng::from_str::<serde_yaml_ng::Value>("[").unwrap_err();
        let serialize = SaveError::Serialize(yaml);
        assert!(serialize.to_string().contains("cannot serialize"));
        assert!(serialize.source().is_some());
        let io = SaveError::Io {
            path: PathBuf::from("a.yml"),
            source: io::Error::other("denied"),
        };
        assert!(io.to_string().contains("cannot persist a.yml"));
        assert!(io.source().is_some());
    }
}
