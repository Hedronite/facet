use std::{error::Error, fmt, path::PathBuf};

/// A request-construction, cancellation, timeout, or transport failure.
#[derive(Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum HttpError {
    /// Request method is absent.
    MissingMethod,
    /// Request URL is absent.
    MissingUrl,
    /// Method is outside the Phase 5 HTTP subset.
    UnsupportedMethod(String),
    /// A request header name is invalid.
    InvalidHeaderName(String),
    /// A request header value is invalid.
    InvalidHeaderValue(String),
    /// A body variant could not be selected unambiguously.
    InvalidBodySelection(String),
    /// A body definition is inconsistent with its declared kind.
    InvalidBody(String),
    /// A required authentication property is absent or not a string.
    MissingAuthenticationProperty {
        /// Authentication scheme.
        scheme: &'static str,
        /// Required property.
        property: &'static str,
    },
    /// The parsed authentication kind is not supported in Phase 5.
    UnsupportedAuthentication(String),
    /// A request-body file could not be opened or configured.
    File {
        /// Resolved file path.
        path: PathBuf,
        /// Underlying diagnostic.
        message: String,
    },
    /// The HTTP client could not be configured.
    ClientConfiguration(String),
    /// Reqwest rejected the method, URL, headers, or another request component.
    InvalidRequest(String),
    /// The configured total timeout elapsed.
    Timeout,
    /// Execution was cancelled by the caller.
    Cancelled,
    /// Connection, protocol, or response-body failure.
    Transport(String),
    /// A response body could not be written to its requested destination.
    ResponseOutput {
        /// Requested final output path.
        path: PathBuf,
        /// Underlying diagnostic.
        message: String,
    },
}

impl HttpError {
    /// Returns whether this is a deterministic request-configuration failure.
    #[must_use]
    pub const fn is_configuration(&self) -> bool {
        matches!(
            self,
            Self::MissingMethod
                | Self::MissingUrl
                | Self::UnsupportedMethod(_)
                | Self::InvalidHeaderName(_)
                | Self::InvalidHeaderValue(_)
                | Self::InvalidBodySelection(_)
                | Self::InvalidBody(_)
                | Self::MissingAuthenticationProperty { .. }
                | Self::UnsupportedAuthentication(_)
                | Self::File { .. }
                | Self::ClientConfiguration(_)
                | Self::InvalidRequest(_)
        )
    }

    fn static_message(&self) -> Option<&'static str> {
        match self {
            Self::MissingMethod => Some("HTTP request method is not set"),
            Self::MissingUrl => Some("HTTP request URL is not set"),
            Self::Timeout => Some("HTTP request timed out"),
            Self::Cancelled => Some("HTTP request was cancelled"),
            _ => None,
        }
    }

    fn fmt_request_error(&self, formatter: &mut fmt::Formatter<'_>) -> Option<fmt::Result> {
        match self {
            Self::UnsupportedMethod(method) => {
                Some(write!(formatter, "unsupported HTTP method: {method}"))
            }
            Self::InvalidHeaderName(name) => Some(write!(formatter, "invalid header name: {name}")),
            Self::InvalidHeaderValue(name) => {
                Some(write!(formatter, "invalid value for header: {name}"))
            }
            Self::InvalidBodySelection(message) | Self::InvalidBody(message) => {
                Some(formatter.write_str(message))
            }
            Self::UnsupportedAuthentication(scheme) => Some(write!(
                formatter,
                "unsupported authentication scheme: {scheme}"
            )),
            _ => None,
        }
    }

    fn fmt_auth_or_file(&self, formatter: &mut fmt::Formatter<'_>) -> Option<fmt::Result> {
        match self {
            Self::MissingAuthenticationProperty { scheme, property } => Some(write!(
                formatter,
                "{scheme} authentication requires '{property}'"
            )),
            Self::File { path, message } => Some(write!(
                formatter,
                "cannot read '{}': {message}",
                path.display()
            )),
            Self::ResponseOutput { path, message } => Some(write!(
                formatter,
                "cannot write response body to '{}': {message}",
                path.display()
            )),
            _ => None,
        }
    }

    fn fmt_transport_error(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ClientConfiguration(message) => {
                write!(formatter, "cannot configure HTTP client: {message}")
            }
            Self::InvalidRequest(message) => {
                write!(formatter, "cannot construct HTTP request: {message}")
            }
            Self::Transport(message) => write!(formatter, "HTTP execution failed: {message}"),
            _ => Ok(()),
        }
    }
}

impl fmt::Display for HttpError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(message) = self.static_message() {
            return formatter.write_str(message);
        }
        if let Some(result) = self
            .fmt_request_error(formatter)
            .or_else(|| self.fmt_auth_or_file(formatter))
        {
            return result;
        }
        self.fmt_transport_error(formatter)
    }
}

impl Error for HttpError {}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_cases(cases: &[(HttpError, bool, &str)]) {
        for (error, is_config, expected) in cases {
            assert_eq!(error.is_configuration(), *is_config, "{expected}");
            assert_eq!(error.to_string(), *expected, "display mismatch");
        }
    }

    #[test]
    fn display_and_classification_cover_static_and_request_variants() {
        assert_cases(&[
            (
                HttpError::MissingMethod,
                true,
                "HTTP request method is not set",
            ),
            (HttpError::MissingUrl, true, "HTTP request URL is not set"),
            (
                HttpError::UnsupportedMethod("TRACE".to_owned()),
                true,
                "unsupported HTTP method: TRACE",
            ),
            (
                HttpError::InvalidHeaderName("bad name".to_owned()),
                true,
                "invalid header name: bad name",
            ),
            (
                HttpError::InvalidHeaderValue("x-bad".to_owned()),
                true,
                "invalid value for header: x-bad",
            ),
            (
                HttpError::InvalidBodySelection("pick one".to_owned()),
                true,
                "pick one",
            ),
            (
                HttpError::InvalidBody("bad body".to_owned()),
                true,
                "bad body",
            ),
            (
                HttpError::UnsupportedAuthentication("oauth".to_owned()),
                true,
                "unsupported authentication scheme: oauth",
            ),
        ]);
    }

    #[test]
    fn display_and_classification_cover_io_variants() {
        assert_cases(&[
            (
                HttpError::MissingAuthenticationProperty {
                    scheme: "basic",
                    property: "password",
                },
                true,
                "basic authentication requires 'password'",
            ),
            (
                HttpError::File {
                    path: PathBuf::from("a.bin"),
                    message: "missing".to_owned(),
                },
                true,
                "cannot read 'a.bin': missing",
            ),
            (
                HttpError::ClientConfiguration("tls".to_owned()),
                true,
                "cannot configure HTTP client: tls",
            ),
            (
                HttpError::InvalidRequest("bad url".to_owned()),
                true,
                "cannot construct HTTP request: bad url",
            ),
        ]);
    }

    #[test]
    fn display_and_classification_cover_transport_variants() {
        assert_cases(&[
            (HttpError::Timeout, false, "HTTP request timed out"),
            (HttpError::Cancelled, false, "HTTP request was cancelled"),
            (
                HttpError::Transport("reset".to_owned()),
                false,
                "HTTP execution failed: reset",
            ),
            (
                HttpError::ResponseOutput {
                    path: PathBuf::from("out.bin"),
                    message: "denied".to_owned(),
                },
                false,
                "cannot write response body to 'out.bin': denied",
            ),
        ]);
    }
}
