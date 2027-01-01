//! `facet doctor`: preflight checks for the Lattice stores and the secret
//! backend. Reports, never fixes. Exit 0 healthy, 1 warnings, 9 when the
//! machine store cannot be opened. `--probe` round-trips a throwaway
//! secret through the secrets layer to test usability; otherwise usability
//! is reported as null (not checked). No value or secret_ref is ever printed.

use std::path::{Path, PathBuf};

use lattice::{
    LatticeConfig, MachineStore, SecretConfig, WorkspaceStore, machine_config_dir, machine_data_dir,
};
use serde_json::{Value, json};

use crate::{ASSERTION_EXIT_CODE, CommandOutput, FacetError, LATTICE_EXIT_CODE, args, json_ext};

const DOCTOR_FLAGS: &[&str] = &[];
const DOCTOR_SWITCHES: &[&str] = &["--probe"];
const PROBE_VALUE: &str = "facet-doctor-probe-not-a-real-secret";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum MachineState {
    Closed,
    Open,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ProbeMode {
    Run,
    Skip,
}

impl ProbeMode {
    fn selected(self) -> bool {
        matches!(self, Self::Run)
    }

    fn usable_without_probe(self) -> Option<bool> {
        self.selected().then_some(false)
    }
}

struct DoctorDirs {
    data: Option<PathBuf>,
    config: Option<PathBuf>,
    db: Option<PathBuf>,
}

impl DoctorDirs {
    fn current() -> Self {
        let data = machine_data_dir();
        let db = data.as_ref().map(|dir| dir.join(lattice::DB_FILE));
        Self {
            data,
            config: machine_config_dir(),
            db,
        }
    }

    fn machine_json(&self, state: MachineState, schema_version: Option<i64>) -> Value {
        let mut value = json!({
            "opened": state == MachineState::Open,
            "dataDir": display_path(self.data.as_deref()),
            "configDir": display_path(self.config.as_deref()),
            "dbPath": display_path(self.db.as_deref()),
        });
        if let Some(version) = schema_version {
            json_ext::set(&mut value, "schemaVersion", json!(version));
        }
        value
    }
}

fn display_path(path: Option<&Path>) -> Option<String> {
    path.map(|path| path.to_string_lossy().to_string())
}

pub(crate) fn doctor(args: &[String]) -> Result<CommandOutput, FacetError> {
    let dirs = DoctorDirs::current();
    doctor_with(
        args,
        &dirs,
        |config| MachineStore::open(config).map_err(|error| error.to_string()),
        SecretConfig::from_env,
        Path::new("."),
    )
}

fn doctor_with(
    args: &[String],
    dirs: &DoctorDirs,
    open_machine: impl FnOnce(&LatticeConfig) -> Result<MachineStore, String>,
    read_secret: impl FnOnce() -> Result<SecretConfig, lattice::SecretError>,
    cwd: &Path,
) -> Result<CommandOutput, FacetError> {
    let mode = parse_doctor_args(args)?;
    let config = LatticeConfig::default();
    let mut warnings: Vec<String> = Vec::new();

    // The machine store is the one thing that can force a non-zero exit on its
    // own: when it cannot be opened, Lattice is unreachable (exit 9).
    let machine_json = match machine_json_from_result(open_machine(&config), dirs) {
        Ok(json) => json,
        Err(error) => return Ok(machine_failure_output(mode, dirs, &error)),
    };

    // Workspace store discovered from the current directory. Missing is a
    // warning, not fatal: a fresh checkout has no `.facet` until a run lands.
    let workspace_json = workspace_report(config, cwd, &mut warnings);
    let (backend, usable) = secret_report(read_secret(), mode, &mut warnings);
    let secrets_json = json!({
        "backend": backend,
        "usable": usable,
        "probe": mode.selected(),
    });
    let doctor_json = json!({
        "machine": machine_json,
        "workspace": workspace_json,
        "secrets": secrets_json,
        "env": env_json(),
    });
    let exit_code = if warnings.is_empty() {
        0
    } else {
        ASSERTION_EXIT_CODE
    };
    Ok(finish(&doctor_json, &warnings, exit_code))
}

fn machine_failure_output(mode: ProbeMode, dirs: &DoctorDirs, error: &str) -> CommandOutput {
    let machine_json = dirs.machine_json(MachineState::Closed, None);
    let doctor_json = json!({
        "machine": machine_json,
        "workspace": json!({ "found": false }),
        "secrets": json!({
            "backend": "unknown",
            "usable": mode.usable_without_probe(),
            "probe": mode.selected(),
        }),
        "env": env_json(),
    });
    let warnings = vec![format!("machine store unreachable: {error}")];
    finish(&doctor_json, &warnings, LATTICE_EXIT_CODE)
}

fn parse_doctor_args(args: &[String]) -> Result<ProbeMode, FacetError> {
    let parsed = args::parse(args, DOCTOR_FLAGS, DOCTOR_SWITCHES)?;
    if !parsed.positionals().is_empty() {
        return Err(FacetError::invalid_arguments(
            "doctor takes no positional arguments (only --probe, --json, --quiet)",
        ));
    }
    Ok(if parsed.switch("--probe") {
        ProbeMode::Run
    } else {
        ProbeMode::Skip
    })
}

fn machine_json_from_result(
    result: Result<MachineStore, String>,
    dirs: &DoctorDirs,
) -> Result<Value, String> {
    match result {
        Ok(store) => Ok(dirs.machine_json(MachineState::Open, store.schema_version().ok())),
        Err(error) => Err(error),
    }
}

fn workspace_report(config: LatticeConfig, cwd: &Path, warnings: &mut Vec<String>) -> Value {
    let Some(root) = WorkspaceStore::discover(cwd) else {
        warnings.push("no workspace store found from the current directory".into());
        return json!({ "found": false });
    };
    match WorkspaceStore::open(&root, config) {
        Ok(store) => json!({
            "found": true,
            "id": store.workspace_id(),
            "path": store.root().to_string_lossy(),
            "schemaVersion": store.schema_version().ok(),
        }),
        Err(error) => {
            warnings.push(format!("workspace store found but not openable: {error}"));
            json!({ "found": true, "path": root.to_string_lossy() })
        }
    }
}

/// Secret backend in use (keyring vs encrypted) from the environment.
/// `FACET_SECRET_KEY` set and empty is encrypted-but-unusable; surfaced
/// as usable=false rather than an error.
fn secret_report(
    config: Result<SecretConfig, lattice::SecretError>,
    mode: ProbeMode,
    warnings: &mut Vec<String>,
) -> (&'static str, Option<bool>) {
    match config {
        Ok(secret_config) => {
            let backend = if secret_config.is_encrypted() {
                "encrypted"
            } else {
                "keyring"
            };
            let usable = if mode.selected() {
                Some(probe_secret_usable(
                    |value| lattice::put_secret_with(value, &secret_config),
                    &secret_config,
                    warnings,
                ))
            } else {
                None
            };
            (backend, usable)
        }
        Err(lattice::SecretError::EmptySecretKey) => {
            warnings.push(format!(
                "{} is set but empty; secrets backend is encrypted but unusable",
                lattice::SECRET_KEY_ENV,
            ));
            ("encrypted", mode.usable_without_probe())
        }
        Err(error) => {
            warnings.push(format!("secret backend could not be resolved: {error}"));
            ("unknown", mode.usable_without_probe())
        }
    }
}

/// Whether `FACET_NO_SUBPROCESS` turns every child process off: any
/// non-empty value. `--no-subprocess` is per command, so doctor never sees it.
fn no_subprocess() -> bool {
    std::env::var_os("FACET_NO_SUBPROCESS").is_some_and(|value| !value.is_empty())
}

/// `FACET_*` presence (names only; values are never printed by any command).
fn env_json() -> Value {
    json!({
        "FACET_ACTOR": std::env::var_os("FACET_ACTOR").is_some(),
        "FACET_SESSION": std::env::var_os("FACET_SESSION").is_some(),
        "FACET_DATA_DIR": std::env::var_os("FACET_DATA_DIR").is_some(),
        "FACET_CONFIG_DIR": std::env::var_os("FACET_CONFIG_DIR").is_some(),
        "FACET_NO_RECORD": std::env::var_os("FACET_NO_RECORD").is_some(),
        "FACET_NO_SUBPROCESS": no_subprocess(),
        "FACET_SECRET_KEY": std::env::var_os("FACET_SECRET_KEY").is_some(),
    })
}

/// Round-trips a throwaway secret through the secrets layer to test usability.
/// Uses a fresh keyring account / encrypted blob, then deletes it. Best
/// effort: a failure sets `usable=false` and pushes a warning.
fn probe_secret_usable(
    put: impl FnOnce(&str) -> Result<lattice::StoredSecret, lattice::SecretError>,
    config: &SecretConfig,
    warnings: &mut Vec<String>,
) -> bool {
    match put(PROBE_VALUE) {
        Ok(stored) => finish_probe(&stored.reference, config, warnings),
        Err(error) => {
            warnings.push(format!("secret backend probe failed: {error}"));
            false
        }
    }
}

fn finish_probe(reference: &str, config: &SecretConfig, warnings: &mut Vec<String>) -> bool {
    let got = lattice::get_secret_with(reference, config);
    drop(lattice::delete_secret_with(reference, config));
    match got {
        Ok(Some(round_tripped)) if round_tripped.as_str() == PROBE_VALUE => true,
        Ok(_) => {
            // Never print what came back: it is a stored value.
            warnings.push("secret backend round-trip mismatch; marked unusable".to_owned());
            false
        }
        Err(error) => {
            warnings.push(format!("secret backend read-back failed: {error}"));
            false
        }
    }
}

fn finish(doctor_json: &Value, warnings: &[String], exit_code: u8) -> CommandOutput {
    let human = doctor_human(doctor_json, warnings);
    let mut output =
        CommandOutput::new(human, json!({ "doctor": doctor_json })).with_exit_code(exit_code);
    output = warnings
        .iter()
        .fold(output, |acc, warning| acc.warn(warning.clone()));
    output
}

fn doctor_human(doctor: &Value, warnings: &[String]) -> Vec<u8> {
    let machine = json_ext::field(doctor, "machine");
    let workspace = json_ext::field(doctor, "workspace");
    let secrets = json_ext::field(doctor, "secrets");
    let mut lines = vec![
        "Facet doctor".to_owned(),
        machine_line(machine),
        workspace_line(workspace),
        secrets_line(secrets),
        format!(
            "  child processes: {} (FACET_NO_SUBPROCESS)",
            if no_subprocess() { "off" } else { "on" }
        ),
        "  env: FACET_* presence checked (values never printed)".to_owned(),
    ];
    push_warnings(&mut lines, warnings);
    lines.push(String::new());
    lines.join("\n").into_bytes()
}

fn machine_line(machine: &Value) -> String {
    let detail = if json_ext::flag(machine, "opened") {
        format!(
            "schema v{}",
            json_ext::int(machine, "schemaVersion").unwrap_or(0)
        )
    } else {
        "not openable".to_owned()
    };
    format!("  machine store: {detail}")
}

fn workspace_line(workspace: &Value) -> String {
    let detail = if json_ext::flag(workspace, "found") {
        json_ext::opt_text(workspace, "id")
            .map_or_else(|| "found but no id".to_owned(), |id| format!("id {id}"))
    } else {
        "not found from cwd".to_owned()
    };
    format!("  workspace: {detail}")
}

fn secrets_line(secrets: &Value) -> String {
    let backend = json_ext::opt_text(secrets, "backend").unwrap_or("unknown");
    let usable = match secrets.get("usable") {
        Some(Value::Bool(true)) => "usable",
        Some(Value::Bool(false)) => "not usable",
        _ => "usability not checked (pass --probe)",
    };
    format!("  secrets: backend {backend}, {usable}")
}

fn push_warnings(lines: &mut Vec<String>, warnings: &[String]) {
    if warnings.is_empty() {
        lines.push("healthy".to_owned());
        return;
    }
    lines.push(format!("{} warning(s)", warnings.len()));
    for warning in warnings {
        lines.push(format!("  - {warning}"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn human_for(doctor: &Value, warnings: &[String]) -> String {
        ok(String::from_utf8(doctor_human(doctor, warnings)))
    }

    fn ok<T, E>(result: Result<T, E>) -> T {
        match result {
            Ok(value) => value,
            Err(_) => unreachable!("expected Ok"),
        }
    }

    #[test]
    fn human_renders_healthy_and_warning_branches() {
        let healthy = json!({
            "machine": { "opened": true, "schemaVersion": 3 },
            "workspace": { "found": true, "id": "ws-1" },
            "secrets": { "backend": "encrypted", "usable": true },
        });
        let text = human_for(&healthy, &[]);
        assert!(text.contains("machine store: schema v3"));
        assert!(text.contains("workspace: id ws-1"));
        assert!(text.contains("secrets: backend encrypted, usable"));
        assert!(text.contains("healthy"));

        let degraded = json!({
            "machine": { "opened": false },
            "workspace": { "found": true },
            "secrets": { "backend": "keyring", "usable": false },
        });
        let text = human_for(&degraded, &["first warning".to_owned()]);
        assert!(text.contains("machine store: not openable"));
        assert!(text.contains("workspace: found but no id"));
        assert!(text.contains("secrets: backend keyring, not usable"));
        assert!(text.contains("1 warning(s)"));
        assert!(text.contains("  - first warning"));

        let unknown = json!({
            "machine": { "opened": true },
            "workspace": { "found": false },
            "secrets": {},
        });
        let text = human_for(&unknown, &[]);
        assert!(text.contains("machine store: schema v0"));
        assert!(text.contains("workspace: not found from cwd"));
        assert!(text.contains("backend unknown, usability not checked"));
    }

    #[test]
    fn finish_carries_exit_code_and_warnings() {
        let doctor_json = json!({ "machine": { "opened": true, "schemaVersion": 1 } });
        let output = finish(&doctor_json, &["warn".to_owned()], ASSERTION_EXIT_CODE);
        assert_eq!(output.exit_code, ASSERTION_EXIT_CODE);
        assert_eq!(output.warnings, ["warn"]);
        assert_eq!(json_ext::field(&output.json, "doctor"), &doctor_json);
    }

    #[test]
    fn machine_json_omits_absent_paths_and_schema() {
        let dirs = DoctorDirs {
            data: None,
            config: Some(PathBuf::from("/tmp/config")),
            db: Some(PathBuf::from("/tmp/data/lattice.db")),
        };
        let closed = dirs.machine_json(MachineState::Closed, None);
        assert_eq!(json_ext::field(&closed, "opened"), false);
        assert_eq!(json_ext::field(&closed, "dataDir"), &Value::Null);
        assert_eq!(json_ext::field(&closed, "configDir"), "/tmp/config");
        assert!(closed.get("schemaVersion").is_none());
        let open = dirs.machine_json(MachineState::Open, Some(3));
        assert_eq!(json_ext::field(&open, "schemaVersion"), 3);
    }

    #[test]
    fn env_json_lists_only_presence_flags() {
        let env = env_json();
        for key in [
            "FACET_ACTOR",
            "FACET_SESSION",
            "FACET_DATA_DIR",
            "FACET_CONFIG_DIR",
            "FACET_NO_RECORD",
            "FACET_NO_SUBPROCESS",
            "FACET_SECRET_KEY",
        ] {
            assert!(json_ext::field(&env, key).is_boolean(), "{key}");
        }
    }

    #[test]
    fn parse_doctor_args_rejects_positionals() {
        let error = match parse_doctor_args(&["extra".to_owned()]) {
            Ok(_) => unreachable!("positional must fail"),
            Err(error) => error,
        };
        assert_eq!(error.category, "invalid_arguments");
        assert_eq!(ok(parse_doctor_args(&[])), ProbeMode::Skip);
        assert_eq!(
            ok(parse_doctor_args(&["--probe".to_owned()])),
            ProbeMode::Run
        );
    }
    fn ensure_eq<A: PartialEq<B> + std::fmt::Debug, B: std::fmt::Debug>(
        actual: &A,
        expected: &B,
        message: &str,
    ) {
        assert!(actual == expected, "{message}: {actual:?} != {expected:?}");
    }
    macro_rules! check_eq {
        ($actual:expr, $expected:expr, $message:expr $(,)?) => {{ ensure_eq(&$actual, &$expected, $message) }};
    }
    macro_rules! check {
        ($condition:expr, $message:expr $(,)?) => {{ ensure_eq(&$condition, &true, $message) }};
    }

    fn temp_dirs(dir: &Path) -> DoctorDirs {
        DoctorDirs {
            data: Some(dir.to_path_buf()),
            config: Some(dir.join("config")),
            db: Some(dir.join("lattice.db")),
        }
    }

    #[test]
    fn doctor_with_reports_workspace_and_probe_success() -> Result<(), String> {
        let dir = tempfile::tempdir().map_err(|error| error.to_string())?;
        drop(
            WorkspaceStore::open(dir.path(), LatticeConfig::default())
                .map_err(|error| error.to_string())?,
        );
        let db = dir.path().join("machine.db");
        let dirs = temp_dirs(dir.path());
        let output = doctor_with(
            &[],
            &dirs,
            |config| MachineStore::open_at(&db, config).map_err(|error| error.to_string()),
            || Ok(SecretConfig::encrypted(b"test-key")),
            dir.path(),
        )
        .map_err(|error| error.message)?;
        let doctor = json_ext::field(&output.json, "doctor");
        let workspace = json_ext::field(doctor, "workspace");
        check_eq!(json_ext::field(workspace, "found"), true, "workspace found");
        let secrets = json_ext::field(doctor, "secrets");
        check_eq!(
            json_ext::field(secrets, "usable"),
            &Value::Null,
            "usable without probe"
        );
        check_eq!(output.exit_code, 0, "healthy workspace exits zero");

        let probed = doctor_with(
            &["--probe".to_owned()],
            &dirs,
            |config| MachineStore::open_at(&db, config).map_err(|error| error.to_string()),
            || Ok(SecretConfig::encrypted(b"test-key")),
            dir.path(),
        )
        .map_err(|error| error.message)?;
        let probed_doctor = json_ext::field(&probed.json, "doctor");
        let secrets = json_ext::field(probed_doctor, "secrets");
        check_eq!(json_ext::field(secrets, "usable"), true, "probe usable");
        check_eq!(json_ext::field(secrets, "probe"), true, "probe flag");
        Ok(())
    }

    #[test]
    fn doctor_with_reports_missing_workspace_and_empty_key() -> Result<(), String> {
        let dir = tempfile::tempdir().map_err(|error| error.to_string())?;
        let db = dir.path().join("machine.db");
        let dirs = temp_dirs(dir.path());
        let output = doctor_with(
            &[],
            &dirs,
            |config| MachineStore::open_at(&db, config).map_err(|error| error.to_string()),
            || Err(lattice::SecretError::EmptySecretKey),
            dir.path(),
        )
        .map_err(|error| error.message)?;
        check_eq!(output.exit_code, 1, "warnings exit one");
        let doctor = json_ext::field(&output.json, "doctor");
        let secrets = json_ext::field(doctor, "secrets");
        check_eq!(
            json_ext::field(secrets, "backend"),
            "encrypted",
            "empty key backend"
        );
        check_eq!(
            json_ext::field(json_ext::field(doctor, "workspace"), "found"),
            false,
            "no workspace"
        );
        check_eq!(output.warnings.len(), 2, "missing workspace + empty key");
        Ok(())
    }

    #[test]
    fn doctor_with_reports_unknown_secret_backend() -> Result<(), String> {
        let dir = tempfile::tempdir().map_err(|error| error.to_string())?;
        let db = dir.path().join("machine.db");
        let dirs = temp_dirs(dir.path());
        let unknown = doctor_with(
            &["--probe".to_owned()],
            &dirs,
            |config| MachineStore::open_at(&db, config).map_err(|error| error.to_string()),
            || Err(lattice::SecretError::Keyring("down".to_owned())),
            dir.path(),
        )
        .map_err(|error| error.message)?;
        let doctor = json_ext::field(&unknown.json, "doctor");
        let secrets = json_ext::field(doctor, "secrets");
        check_eq!(
            json_ext::field(secrets, "backend"),
            "unknown",
            "unknown backend"
        );
        check_eq!(
            json_ext::field(secrets, "usable"),
            &Value::Bool(false),
            "probe unusable"
        );
        Ok(())
    }

    #[test]
    fn doctor_with_machine_failure_returns_exit_nine() -> Result<(), String> {
        let dir = tempfile::tempdir().map_err(|error| error.to_string())?;
        let dirs = temp_dirs(dir.path());
        let output = doctor_with(
            &["--probe".to_owned()],
            &dirs,
            |_config| Err("broken store".to_owned()),
            || Ok(SecretConfig::keyring()),
            dir.path(),
        )
        .map_err(|error| error.message)?;
        check_eq!(output.exit_code, LATTICE_EXIT_CODE, "exit nine");
        check_eq!(output.warnings.len(), 1, "one warning");
        let doctor = json_ext::field(&output.json, "doctor");
        let machine = json_ext::field(doctor, "machine");
        check_eq!(json_ext::field(machine, "opened"), false, "machine closed");
        let secrets = json_ext::field(doctor, "secrets");
        check_eq!(
            json_ext::field(secrets, "usable"),
            &Value::Bool(false),
            "probe skipped usable false"
        );
        Ok(())
    }

    #[test]
    fn finish_probe_reports_mismatch_and_read_errors() -> Result<(), String> {
        let config = SecretConfig::encrypted(b"test-key");
        let stored =
            lattice::put_secret_with("other-value", &config).map_err(|error| error.to_string())?;
        let mut warnings = Vec::new();
        check!(
            !finish_probe(&stored.reference, &config, &mut warnings),
            "mismatch should be unusable"
        );
        check_eq!(warnings.len(), 1, "mismatch warning");
        let mut warnings = Vec::new();
        check!(
            !finish_probe("bad-prefix", &config, &mut warnings),
            "unknown ref should be unusable"
        );
        check_eq!(warnings.len(), 1, "read-back warning");
        let mut warnings = Vec::new();
        let stored =
            lattice::put_secret_with(PROBE_VALUE, &config).map_err(|error| error.to_string())?;
        check!(
            finish_probe(&stored.reference, &config, &mut warnings),
            "matching round trip usable"
        );
        check!(warnings.is_empty(), "no warning on success");
        Ok(())
    }

    #[test]
    fn workspace_report_marks_found_but_unopenable() -> Result<(), String> {
        let dir = tempfile::tempdir().map_err(|error| error.to_string())?;
        drop(
            WorkspaceStore::open(dir.path(), LatticeConfig::default())
                .map_err(|error| error.to_string())?,
        );
        std::fs::write(dir.path().join(".facet/lattice.db"), "not a database").unwrap_or(());
        let mut warnings = Vec::new();
        let report = workspace_report(LatticeConfig::default(), dir.path(), &mut warnings);
        check_eq!(json_ext::field(&report, "found"), true, "found");
        check!(!warnings.is_empty(), "unopenable warns");
        Ok(())
    }

    #[test]
    fn current_dirs_and_keyring_secret_report() -> Result<(), String> {
        let dirs = DoctorDirs::current();
        let _ = (dirs.data, dirs.config, dirs.db);
        let mut warnings = Vec::new();
        let (backend, usable) =
            secret_report(Ok(SecretConfig::keyring()), ProbeMode::Skip, &mut warnings);
        check_eq!(backend, "keyring", "keyring backend");
        check_eq!(usable, None, "skip probe usable");
        let mut warnings = Vec::new();
        let (backend, usable) = secret_report(
            Ok(SecretConfig::encrypted(b"key")),
            ProbeMode::Run,
            &mut warnings,
        );
        check_eq!(backend, "encrypted", "encrypted backend");
        check_eq!(usable, Some(true), "probe success");
        Ok(())
    }

    #[test]
    fn probe_mode_usable_without_probe_is_none_when_skipping() {
        check_eq!(
            ProbeMode::Skip.usable_without_probe(),
            None,
            "skip leaves usability unchecked"
        );
        check_eq!(
            ProbeMode::Run.usable_without_probe(),
            Some(false),
            "run marks probe required"
        );
    }

    #[test]
    fn probe_secret_usable_reports_a_failing_probe() {
        let mut warnings = Vec::new();
        let usable = probe_secret_usable(
            |_| {
                Err(lattice::SecretError::Keyring(
                    "probe unavailable".to_owned(),
                ))
            },
            &SecretConfig::keyring(),
            &mut warnings,
        );
        check!(!usable, "failed probe is unusable");
        check_eq!(warnings.len(), 1, "probe failure warning");
        check!(
            warnings
                .first()
                .is_some_and(|warning| warning.contains("probe unavailable")),
            "warning carries the backend error"
        );
    }
}
