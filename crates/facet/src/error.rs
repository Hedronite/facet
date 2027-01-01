//! Facet error contract. Categories and exit codes for delegated behavior
//! mirror `probe-cli`'s `error.rs` exactly; Facet adds `lattice_*`,
//! `blob_not_found`, `run_not_found`, `session_not_found`, `session_not_set`,
//! `invalid_sql`, and `sql_read_only`.

use facet_record::{
    GitHubTokenError, HydrateError, PolicyError, Redactor, child::ChildError,
    file_root::FileRootError,
};
use lattice::LatticeError;
use probe_core::EnvironmentResolutionError;
use probe_http::HttpError;
use serde_json::Value;

use crate::{
    ASSERTION_EXIT_CODE, CONFIGURATION_EXIT_CODE, EXECUTION_EXIT_CODE, INVALID_ARGUMENTS_EXIT_CODE,
    INVALID_WORKSPACE_EXIT_CODE, LATTICE_EXIT_CODE, REQUEST_NOT_FOUND_EXIT_CODE,
};
use serde_json::json;

/// A structured command failure.
#[derive(Debug)]
pub struct FacetError {
    /// Stable programmatic category.
    pub category: &'static str,
    /// Human diagnostic; not part of the stable contract.
    pub message: String,
    /// Process exit code.
    pub exit_code: u8,
    /// Optional structured details.
    pub details: Option<Value>,
}

impl FacetError {
    fn new(category: &'static str, message: impl Into<String>, exit_code: u8) -> Self {
        Self {
            category,
            message: message.into(),
            exit_code,
            details: None,
        }
    }

    /// The versioned JSON error document (`schemaVersion` + `error`).
    #[must_use]
    pub fn envelope(&self) -> Value {
        let mut value = json!({
            "schemaVersion": crate::JSON_SCHEMA_VERSION,
            "error": {
                "category": self.category,
                "exitCode": self.exit_code,
                "message": self.message,
            }
        });
        if let Some(details) = &self.details
            && let Some(error) = value.get_mut("error").and_then(Value::as_object_mut)
        {
            error.insert("details".to_owned(), details.clone());
        }
        value
    }

    /// The message and every string in `details` through
    /// [`redact_message`].
    #[must_use]
    pub(crate) fn redact(mut self, redactor: &Redactor) -> Self {
        self.message = redact_message(redactor, &self.message);
        if let Some(details) = &mut self.details {
            crate::redact_strings(details, &|text| {
                let redacted = redact_message(redactor, text);
                (redacted != text).then_some(redacted)
            });
        }
        self
    }

    /// Attaches structured details.
    #[must_use]
    pub fn with_details(mut self, details: Value) -> Self {
        self.details = Some(details);
        self
    }

    pub(crate) fn invalid_arguments(message: impl Into<String>) -> Self {
        Self::new("invalid_arguments", message, INVALID_ARGUMENTS_EXIT_CODE)
    }

    pub(crate) fn invalid_workspace(message: impl Into<String>) -> Self {
        Self::new("invalid_workspace", message, INVALID_WORKSPACE_EXIT_CODE)
    }

    pub(crate) fn request_not_found(selector: &str) -> Self {
        Self::new(
            "request_not_found",
            format!("request selector not found: {selector}"),
            REQUEST_NOT_FOUND_EXIT_CODE,
        )
    }

    pub(crate) fn blob_not_found(hash: &str) -> Self {
        Self::new(
            "blob_not_found",
            format!("blob not found: {hash}"),
            REQUEST_NOT_FOUND_EXIT_CODE,
        )
    }

    /// `history --id` with an unknown run id. Extends "not found" (exit 4)
    /// the same way `blob_not_found` does.
    pub(crate) fn run_not_found(id: &str) -> Self {
        Self::new(
            "run_not_found",
            format!("run not found: {id}"),
            REQUEST_NOT_FOUND_EXIT_CODE,
        )
    }

    /// `diff` with one or both runs missing (exit 4); `details.missing` lists them.
    pub(crate) fn runs_not_found(missing: &[&str]) -> Self {
        Self::new(
            "run_not_found",
            format!("run not found: {}", missing.join(", ")),
            REQUEST_NOT_FOUND_EXIT_CODE,
        )
        .with_details(json!({ "missing": missing }))
    }

    /// `replay --frozen` when the current YAML resolves to a different
    /// request than the recorded one. Assertion family (exit 1): no network,
    /// no Lattice row.
    pub(crate) fn replay_changed(run_id: &str, recorded: &str, current: &str) -> Self {
        Self::new(
            "replay_changed",
            format!("request changed since {run_id}; --frozen refuses to replay"),
            ASSERTION_EXIT_CODE,
        )
        .with_details(json!({
            "replayedFrom": run_id,
            "recordedHash": recorded,
            "currentHash": current,
        }))
    }

    /// `facet theme check` on a rejected theme file (exit 1, assertion
    /// family): the TUI would fall back to a built-in; `check` reports it
    /// instead, naming the file and field in `details`.
    pub(crate) fn theme_invalid(error: &facet_tui::ThemeFileError) -> Self {
        Self::new("theme_invalid", error.to_string(), ASSERTION_EXIT_CODE).with_details(json!({
            "path": error.path().to_string_lossy(),
            "field": error.field(),
        }))
    }

    /// `pin get <name>` with no such pin (exit 4).
    pub(crate) fn pin_not_found(name: &str) -> Self {
        Self::new(
            "pin_not_found",
            format!("pin not found: {name}"),
            REQUEST_NOT_FOUND_EXIT_CODE,
        )
    }

    /// A stored value Facet wrote itself cannot be read back (exit 9).
    pub(crate) fn lattice_corrupt(message: impl Into<String>) -> Self {
        Self::new("lattice_error", message, LATTICE_EXIT_CODE)
    }

    /// `session end|show <id>` with an unknown session id (exit 4).
    pub(crate) fn session_not_found(id: &str) -> Self {
        Self::new(
            "session_not_found",
            format!("session not found: {id}"),
            REQUEST_NOT_FOUND_EXIT_CODE,
        )
    }

    /// `--session current` or `session end` with no `FACET_SESSION` in the
    /// environment. Configuration family (exit 5): the caller fixes inputs.
    pub(crate) fn session_not_set() -> Self {
        Self::new(
            "session_not_set",
            "FACET_SESSION is not set; run `export FACET_SESSION=$(facet session start)` \
             or pass an explicit session id",
            CONFIGURATION_EXIT_CODE,
        )
    }

    pub(crate) fn lattice_not_found(path: &std::path::Path) -> Self {
        Self::new(
            "lattice_not_found",
            format!(
                "no Lattice store found at or above {}; run a request with facet first",
                path.display()
            ),
            LATTICE_EXIT_CODE,
        )
    }

    pub(crate) fn lattice(error: LatticeError) -> Self {
        match error {
            LatticeError::ReadOnlyQuery => Self::new(
                "sql_read_only",
                error.to_string(),
                INVALID_ARGUMENTS_EXIT_CODE,
            ),
            error if error.is_query_error() => Self::new(
                "invalid_sql",
                error.to_string(),
                INVALID_ARGUMENTS_EXIT_CODE,
            ),
            LatticeError::Config(error) => Self::new(
                "invalid_arguments",
                error.to_string(),
                INVALID_ARGUMENTS_EXIT_CODE,
            ),
            // The secrets layer cannot serve: configuration family, so the
            // caller fixes inputs (set FACET_SECRET_KEY / keyring) and retries.
            LatticeError::Secret(error) => Self::new(
                "secret_backend_unavailable",
                error.to_string(),
                CONFIGURATION_EXIT_CODE,
            ),
            error => Self::new("lattice_error", error.to_string(), LATTICE_EXIT_CODE),
        }
    }

    /// Secret hydration could not proceed for a declared secret.
    pub(crate) fn hydrate(error: HydrateError) -> Self {
        match error {
            HydrateError::BackendUnavailable { name, reason } => Self::new(
                "secret_backend_unavailable",
                format!("secret backend unavailable for {name}: {reason}"),
                CONFIGURATION_EXIT_CODE,
            )
            .with_details(json!({ "variable": name })),
            HydrateError::Lattice(error) => Self::lattice(error),
            HydrateError::HostOverride { name } => Self::new(
                "host_override_refused",
                format!("host override refused for {name}"),
                CONFIGURATION_EXIT_CODE,
            )
            .with_details(json!({ "variable": name })),
            other => Self::new(
                "secret_hydration_failed",
                other.to_string(),
                CONFIGURATION_EXIT_CODE,
            ),
        }
    }

    /// A child process (`gh`, `git`) Facet would start was refused before
    /// spawn: `subprocess_disabled` when `--no-subprocess` or
    /// `FACET_NO_SUBPROCESS` turned children off, `subprocess_path_refused`
    /// when `FACET_GH` / `FACET_GIT` is not an absolute path to a regular
    /// file. The message names the program and variable, never a path.
    pub(crate) fn subprocess(error: &ChildError) -> Self {
        Self::new(error.category(), error.to_string(), CONFIGURATION_EXIT_CODE)
    }

    /// A file body or multipart file part of `selector` resolves outside the
    /// collection root, is missing, or has no root to resolve against.
    /// Refused before anything is sent. Names the request and the reason,
    /// never the path.
    pub(crate) fn file_body_outside_root(selector: &str, error: FileRootError) -> Self {
        Self::new(
            error.category(),
            format!("{error} (request {selector})"),
            CONFIGURATION_EXIT_CODE,
        )
        .with_details(json!({ "request": selector, "reason": error.reason() }))
    }

    /// The `gh` token was asked for a request whose URL is not
    /// `https://api.github.com`. Refused before `gh` runs; names the host
    /// only, never the token, path or query.
    pub(crate) fn github_token_host_refused(host: Option<&str>) -> Self {
        let error = Self::new(
            "github_token_host_refused",
            match host {
                Some(host) => format!(
                    "githubToken from gh is sent only to https://api.github.com, not to {host}"
                ),
                None => "githubToken from gh is sent only to https://api.github.com".to_owned(),
            },
            CONFIGURATION_EXIT_CODE,
        );
        match host {
            Some(host) => error.with_details(json!({ "host": host })),
            None => error,
        }
    }

    pub(crate) fn output(path: &std::path::Path, error: &std::io::Error) -> Self {
        Self::new(
            "output_error",
            format!("cannot write {}: {error}", path.display()),
            EXECUTION_EXIT_CODE,
        )
    }

    /// Mirrors `probe-cli`'s environment-resolution mapping.
    /// A bad `facet:` key (exit 3, like any invalid collection). Details
    /// name the key path only; neither part carries a value.
    pub(crate) fn policy(error: &PolicyError) -> Self {
        Self::new(
            error.category(),
            error.to_string(),
            INVALID_WORKSPACE_EXIT_CODE,
        )
        .with_details(json!({ "path": error.path() }))
    }

    pub(crate) fn configuration(error: &EnvironmentResolutionError) -> Self {
        if matches!(
            error,
            EnvironmentResolutionError::InvalidVariableName
                | EnvironmentResolutionError::InvalidEnvironmentName
        ) {
            return Self::invalid_arguments(error.to_string());
        }
        Self::new(
            configuration_category(error),
            error.to_string(),
            CONFIGURATION_EXIT_CODE,
        )
    }

    /// Maps a shared `githubToken` resolution failure to the CLI contract.
    pub(crate) fn github_token(error: &GitHubTokenError) -> Self {
        match error {
            GitHubTokenError::HostRefused { host } => {
                Self::github_token_host_refused(host.as_deref())
            }
            GitHubTokenError::Subprocess(child) => Self::subprocess(child),
            other => Self::new(other.category(), other.to_string(), CONFIGURATION_EXIT_CODE),
        }
    }

    /// Mirrors `probe-cli`'s HTTP mapping.
    pub(crate) fn http(error: &HttpError) -> Self {
        let category = if error.is_configuration() {
            "request_configuration"
        } else {
            match error {
                HttpError::Timeout => "request_timeout",
                HttpError::Cancelled => "request_cancelled",
                HttpError::ResponseOutput { .. } => "output_error",
                _ => "network_execution",
            }
        };
        let exit_code = if error.is_configuration() {
            CONFIGURATION_EXIT_CODE
        } else {
            EXECUTION_EXIT_CODE
        };
        Self::new(category, error.to_string(), exit_code)
    }

    pub(crate) fn runtime(error: &std::io::Error) -> Self {
        Self::new(
            "runtime_error",
            format!("cannot start asynchronous HTTP runtime: {error}"),
            EXECUTION_EXIT_CODE,
        )
    }

    pub(crate) fn stdin(error: &std::io::Error) -> Self {
        Self::new(
            "stdin_error",
            format!("cannot read OpenCollection YAML from stdin: {error}"),
            INVALID_WORKSPACE_EXIT_CODE,
        )
    }

    pub(crate) fn stdin_bundle(error: &std::io::Error) -> Self {
        Self::new(
            "stdin_error",
            format!("cannot read frozen bundle from stdin: {error}"),
            INVALID_WORKSPACE_EXIT_CODE,
        )
    }
}

fn configuration_category(error: &EnvironmentResolutionError) -> &'static str {
    if let Some(category) = environment_category(error) {
        return category;
    }
    variable_category(error).unwrap_or("environment_resolution")
}

fn environment_category(error: &EnvironmentResolutionError) -> Option<&'static str> {
    match error {
        EnvironmentResolutionError::EnvironmentNotFound(_) => Some("environment_not_found"),
        EnvironmentResolutionError::DuplicateEnvironment(_) => Some("duplicate_environment"),
        EnvironmentResolutionError::ParentEnvironmentNotFound { .. } => {
            Some("parent_environment_not_found")
        }
        EnvironmentResolutionError::EnvironmentInheritanceCycle(_) => {
            Some("environment_inheritance_cycle")
        }
        EnvironmentResolutionError::EnvironmentInUse(_) => Some("environment_in_use"),
        _ => None,
    }
}

fn variable_category(error: &EnvironmentResolutionError) -> Option<&'static str> {
    match error {
        EnvironmentResolutionError::MissingVariable(_) => Some("missing_variable"),
        EnvironmentResolutionError::VariableNotFound { .. } => Some("variable_not_found"),
        EnvironmentResolutionError::SecretVariableUnavailable(_) => {
            Some("secret_variable_unavailable")
        }
        EnvironmentResolutionError::DuplicateVariable { .. } => Some("duplicate_variable"),
        _ => None,
    }
}

/// `text` with every known value replaced, and every URL in it (a transport
/// error names the URL it failed on) through [`Redactor::url`], which also
/// strips userinfo.
pub(crate) fn redact_message(redactor: &Redactor, text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(separator) = rest.find("://") {
        let start = rest[..separator]
            .rfind(|character: char| {
                !(character.is_ascii_alphanumeric() || matches!(character, '+' | '-' | '.'))
            })
            .map_or(0, |index| index + 1);
        let end = rest[separator..]
            .find(|character: char| {
                character.is_whitespace() || matches!(character, ')' | '"' | '\'' | '<' | '>' | '`')
            })
            .map_or(rest.len(), |offset| separator + offset);
        out.push_str(&redactor.text(&rest[..start]));
        out.push_str(&redactor.url(&rest[start..end]));
        rest = &rest[end..];
    }
    out.push_str(&redactor.text(rest));
    out
}

#[cfg(test)]
mod tests {
    use facet_record::{GitHubTokenError, HydrateError, Redactor, child::ChildError};
    use lattice::{ConfigError, LatticeError, SecretError};
    use probe_core::EnvironmentResolutionError;
    use probe_http::HttpError;
    use serde_json::json;

    use super::FacetError;
    use crate::json_ext;

    fn check_error(error: &FacetError, category: &str, exit_code: u8) {
        assert_eq!(error.category, category, "category for {category}");
        assert_eq!(error.exit_code, exit_code, "exit code for {category}");
    }

    #[test]
    fn envelope_carries_details_when_present() {
        let bare = FacetError::invalid_arguments("bad");
        let bare_envelope = bare.envelope();
        let bare_error = json_ext::field(&bare_envelope, "error");
        assert_eq!(json_ext::field(bare_error, "category"), "invalid_arguments");
        assert!(bare_error.get("details").is_none());
        let detailed = FacetError::request_not_found("items/9");
        let envelope = detailed.envelope();
        let error = json_ext::field(&envelope, "error");
        assert_eq!(json_ext::field(error, "category"), "request_not_found");
        assert_eq!(json_ext::field(error, "exitCode"), 4);
        assert!(json_ext::text(error, "message").contains("items/9"));
    }

    #[test]
    fn constructors_set_contract_categories_and_codes() {
        check_error(&FacetError::invalid_arguments("x"), "invalid_arguments", 2);
        check_error(&FacetError::invalid_workspace("x"), "invalid_workspace", 3);
        check_error(&FacetError::request_not_found("s"), "request_not_found", 4);
        check_error(&FacetError::blob_not_found("h"), "blob_not_found", 4);
        check_error(&FacetError::run_not_found("r"), "run_not_found", 4);
        let missing = FacetError::runs_not_found(&["a", "b"]);
        check_error(&missing, "run_not_found", 4);
        assert_eq!(missing.details, Some(json!({ "missing": ["a", "b"] })));
        let changed = FacetError::replay_changed("run", "old", "new");
        check_error(&changed, "replay_changed", 1);
        assert!(changed.details.is_some());
        check_error(&FacetError::pin_not_found("p"), "pin_not_found", 4);
        check_error(&FacetError::lattice_corrupt("bad"), "lattice_error", 9);
        check_error(&FacetError::session_not_found("s"), "session_not_found", 4);
        check_error(&FacetError::session_not_set(), "session_not_set", 5);
        let no_store = FacetError::lattice_not_found(std::path::Path::new("/tmp/x"));
        check_error(&no_store, "lattice_not_found", 9);
        let github = FacetError::github_token_host_refused(Some("evil.test"));
        check_error(&github, "github_token_host_refused", 5);
        assert_eq!(github.details, Some(json!({ "host": "evil.test" })));
        let github_none = FacetError::github_token_host_refused(None);
        check_error(&github_none, "github_token_host_refused", 5);
        assert_eq!(github_none.details, None);
        let runtime = FacetError::runtime(&std::io::Error::other("x"));
        check_error(&runtime, "runtime_error", 6);
        let stdin = FacetError::stdin(&std::io::Error::other("x"));
        check_error(&stdin, "stdin_error", 3);
        let stdin_bundle = FacetError::stdin_bundle(&std::io::Error::other("x"));
        check_error(&stdin_bundle, "stdin_error", 3);
        let output = FacetError::output(
            std::path::Path::new("/tmp/out"),
            &std::io::Error::other("x"),
        );
        check_error(&output, "output_error", 6);
    }

    #[test]
    fn theme_invalid_names_file_and_field() {
        let dir = tempfile::tempdir().unwrap_or_else(|_| unreachable!());
        let path = dir.path().join("bad.toml");
        std::fs::write(&path, "version = 2\nextends = \"graphite\"\n").unwrap_or(());
        let error = match facet_tui::theme_file::ThemeFile::load(&path) {
            Ok(_) => return,
            Err(error) => error,
        };
        let mapped = FacetError::theme_invalid(&error);
        check_error(&mapped, "theme_invalid", 1);
        assert!(mapped.message.contains("bad.toml"));
        assert!(mapped.details.is_some());
    }

    #[test]
    fn policy_error_maps_category_and_path() {
        let dir = tempfile::tempdir().unwrap_or_else(|_| unreachable!());
        let path = dir.path().join("bad.yml");
        let source =
            "opencollection: 1.0.0\nbundled: true\nfacet:\n  record: never\n  excluded: x\n";
        std::fs::write(&path, source).unwrap_or(());
        let error = match facet_record::record_policy(Some(&path), "items/0") {
            Ok(_) => return,
            Err(error) => error,
        };
        let mapped = FacetError::policy(&error);
        check_error(&mapped, "facet_key_invalid", 3);
        assert!(mapped.details.is_some());
    }

    #[test]
    fn lattice_maps_each_variant() {
        check_error(
            &FacetError::lattice(LatticeError::ReadOnlyQuery),
            "sql_read_only",
            2,
        );
        check_error(
            &FacetError::lattice(LatticeError::Query("select".to_owned())),
            "invalid_sql",
            2,
        );
        check_error(
            &FacetError::lattice(LatticeError::Config(ConfigError::Toml("bad".to_owned()))),
            "invalid_arguments",
            2,
        );
        check_error(
            &FacetError::lattice(LatticeError::Secret(SecretError::EmptySecretKey)),
            "secret_backend_unavailable",
            5,
        );
        check_error(
            &FacetError::lattice(LatticeError::Engine("x".to_owned())),
            "lattice_error",
            9,
        );
    }

    #[test]
    fn hydrate_maps_known_variants() {
        let backend = FacetError::hydrate(HydrateError::BackendUnavailable {
            name: "token".to_owned(),
            reason: "locked".to_owned(),
        });
        check_error(&backend, "secret_backend_unavailable", 5);
        assert_eq!(backend.details, Some(json!({ "variable": "token" })));
        let host = FacetError::hydrate(HydrateError::HostOverride {
            name: "baseUrl".to_owned(),
        });
        check_error(&host, "host_override_refused", 5);
        assert!(host.details.is_some());
        let lattice =
            FacetError::hydrate(HydrateError::Lattice(LatticeError::Query("row".to_owned())));
        check_error(&lattice, "invalid_sql", 2);
    }

    #[test]
    fn subprocess_and_file_root_mappings() {
        let disabled = FacetError::subprocess(&ChildError::Disabled);
        check_error(&disabled, "subprocess_disabled", 5);
        let refused_path = FacetError::subprocess(&ChildError::PathRefused);
        check_error(&refused_path, "subprocess_path_refused", 5);
        for (reason, error) in [
            (
                "outside_root",
                facet_record::file_root::FileRootError::Outside,
            ),
            ("missing", facet_record::file_root::FileRootError::Missing),
            ("no_base", facet_record::file_root::FileRootError::NoBase),
        ] {
            let mapped = FacetError::file_body_outside_root("items/0", error);
            check_error(&mapped, "file_body_outside_root", 5);
            let details = mapped.details;
            assert_eq!(
                details.as_ref().and_then(|value| value.get("reason")),
                Some(&json!(reason))
            );
        }
    }

    #[test]
    fn github_token_error_mapping() {
        let refused = FacetError::github_token(&GitHubTokenError::HostRefused {
            host: Some("evil.test".to_owned()),
        });
        check_error(&refused, "github_token_host_refused", 5);
        assert_eq!(refused.details, Some(json!({ "host": "evil.test" })));
        let malformed = FacetError::github_token(&GitHubTokenError::HostRefused { host: None });
        check_error(&malformed, "github_token_host_refused", 5);
        assert_eq!(malformed.details, None);
        let disabled =
            FacetError::github_token(&GitHubTokenError::Subprocess(ChildError::Disabled));
        check_error(&disabled, "subprocess_disabled", 5);
        let path_refused =
            FacetError::github_token(&GitHubTokenError::Subprocess(ChildError::PathRefused));
        check_error(&path_refused, "subprocess_path_refused", 5);
    }

    fn check_configuration(error: &EnvironmentResolutionError, category: &str, exit_code: u8) {
        let mapped = FacetError::configuration(error);
        check_error(&mapped, category, exit_code);
    }

    #[test]
    fn configuration_maps_every_environment_variant() {
        check_configuration(
            &EnvironmentResolutionError::InvalidVariableName,
            "invalid_arguments",
            2,
        );
        check_configuration(
            &EnvironmentResolutionError::InvalidEnvironmentName,
            "invalid_arguments",
            2,
        );
        check_configuration(
            &EnvironmentResolutionError::EnvironmentNotFound("dev".to_owned()),
            "environment_not_found",
            5,
        );
        check_configuration(
            &EnvironmentResolutionError::DuplicateEnvironment("dev".to_owned()),
            "duplicate_environment",
            5,
        );
        check_configuration(
            &EnvironmentResolutionError::ParentEnvironmentNotFound {
                environment: "dev".to_owned(),
                parent: "base".to_owned(),
            },
            "parent_environment_not_found",
            5,
        );
        check_configuration(
            &EnvironmentResolutionError::EnvironmentInheritanceCycle(vec!["a".to_owned()]),
            "environment_inheritance_cycle",
            5,
        );
        check_configuration(
            &EnvironmentResolutionError::EnvironmentInUse("dev".to_owned()),
            "environment_in_use",
            5,
        );
    }

    #[test]
    fn configuration_maps_every_variable_variant() {
        check_configuration(
            &EnvironmentResolutionError::MissingVariable("token".to_owned()),
            "missing_variable",
            5,
        );
        check_configuration(
            &EnvironmentResolutionError::VariableNotFound {
                environment: "dev".to_owned(),
                variable: "token".to_owned(),
            },
            "variable_not_found",
            5,
        );
        check_configuration(
            &EnvironmentResolutionError::SecretVariableUnavailable("token".to_owned()),
            "secret_variable_unavailable",
            5,
        );
        check_configuration(
            &EnvironmentResolutionError::DuplicateVariable {
                environment: "dev".to_owned(),
                variable: "token".to_owned(),
            },
            "duplicate_variable",
            5,
        );
        check_configuration(
            &EnvironmentResolutionError::NoSelectedVariant {
                environment: "dev".to_owned(),
                variable: "token".to_owned(),
            },
            "environment_resolution",
            5,
        );
        check_configuration(
            &EnvironmentResolutionError::MalformedInterpolation,
            "environment_resolution",
            5,
        );
    }

    #[test]
    fn http_maps_configuration_timeout_cancel_output_and_transport() {
        check_error(
            &FacetError::http(&HttpError::MissingMethod),
            "request_configuration",
            5,
        );
        check_error(&FacetError::http(&HttpError::Timeout), "request_timeout", 6);
        check_error(
            &FacetError::http(&HttpError::Cancelled),
            "request_cancelled",
            6,
        );
        let output = FacetError::http(&HttpError::ResponseOutput {
            path: std::path::PathBuf::from("/tmp/out"),
            message: "denied".to_owned(),
        });
        check_error(&output, "output_error", 6);
        check_error(
            &FacetError::http(&HttpError::Transport("reset".to_owned())),
            "network_execution",
            6,
        );
    }

    #[test]
    fn redact_sanitizes_message_and_nested_details() {
        let redactor = Redactor::new([String::from("s3cr3t-token")]);
        let error = FacetError::new(
            "network_execution",
            "failed https://user:pass@example.test/path?q=s3cr3t-token with s3cr3t-token",
            6,
        )
        .with_details(json!({
            "url": "https://example.test/?token=s3cr3t-token",
            "nested": ["keep s3cr3t-token", 1, true, null],
            "object": { "value": "s3cr3t-token" },
        }));
        let redacted = error.redact(&redactor);
        assert!(!redacted.message.contains("s3cr3t-token"), "message leaked");
        assert!(!redacted.message.contains("user:pass"), "userinfo leaked");
        let details = redacted.details;
        let text = details
            .as_ref()
            .map(|value| value.to_string())
            .unwrap_or_default();
        assert!(!text.contains("s3cr3t-token"), "details leaked");
        let url = details
            .as_ref()
            .and_then(|value| value.get("url"))
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default();
        assert!(url.contains("<redacted>"), "url not redacted: {url}");
    }

    #[test]
    fn redact_message_handles_urls_quotes_and_plain_text() {
        let redactor = Redactor::new([String::from("tok-1234")]);
        for input in [
            "plain text",
            "error at https://example.test/a?x=tok-1234, retry",
            "url (https://example.test) and 'https://other.test/?k=tok-1234'",
            "end https://example.test/x\"after",
            "prefix https://tok-1234@example.test/path suffix",
        ] {
            let output = super::redact_message(&redactor, input);
            assert!(!output.contains("tok-1234"), "token leaked in {output}");
        }
    }
}
