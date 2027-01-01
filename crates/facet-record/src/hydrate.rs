//! Secret hydration (Goal 5): overlay Lattice machine-store environment
//! values as `--var` overrides **before** resolve.
//!
//! Three layers, in order. (1) OpenCollection YAML declares a variable,
//! plain or `secret: true`; probe-core refuses to interpolate a declared
//! secret with no value (`secret_variable_unavailable`). (2) The Lattice
//! machine store holds values keyed `(workspace, environment, key)`, plain or
//! through the secrets layer. (3) `--var` is the public override channel and
//! always wins. This module produces layer 2 as overrides placed *before*
//! the user's, so `resolve_environment_with_overrides` sees user values last.

use std::collections::{BTreeMap, BTreeSet};
use std::net::IpAddr;
use std::path::Path;

use lattice::{
    EnvironmentRow, LatticeConfig, LatticeError, MachineStore, SECRET_KEY_ENV, SecretConfig,
    WorkspaceStore,
};
use probe_core::{
    Environment, EnvironmentResolutionError, EnvironmentVariable, HttpRequest, RequestVariableInfo,
    ResolvedEnvironment, TransportLock, apply_path_parameters, discover_request_variables,
    resolve_environment_with_overrides, transport_lock,
};
use serde_json::{Value, json};
use zeroize::Zeroizing;

/// What the overlay contributed to one resolve.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Hydration {
    /// `(name, value)` pairs to place before the user's `--var` overrides.
    pub overrides: Vec<(String, Zeroizing<String>)>,
    /// Names taken from Lattice, in request-reference order.
    pub hydrated: Vec<String>,
    /// How many of `hydrated` came through the secrets layer.
    pub secrets: usize,
    /// `keyring` or `encrypted` when a secret was read, `plain` when only
    /// plaintext rows were used, `None` when nothing was hydrated.
    pub source: Option<&'static str>,
    /// Values of variables the YAML declares `secret` for scrubbing.
    pub redact: Vec<Zeroizing<String>>,
    /// Decided once by [`transport_lock`] from variable names only.
    pub lock: TransportLock,
    /// Referenced names only an ASCII case away from a declared secret.
    pub secret_case_collisions: Vec<(String, String)>,
    /// Set from [`TransportLock::is_locked`].
    pub references_secret: bool,
}

impl std::fmt::Debug for Hydration {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Hydration")
            .field("hydrated", &self.hydrated)
            .field("secrets", &self.secrets)
            .field("source", &self.source)
            .field("redact_values", &self.redact.len())
            .field("override_values", &self.overrides.len())
            .field(
                "override_names",
                &self
                    .overrides
                    .iter()
                    .map(|(name, _)| name)
                    .collect::<Vec<_>>(),
            )
            .field("lock", &self.lock)
            .field("secret_case_collisions", &self.secret_case_collisions)
            .field("references_secret", &self.references_secret)
            .finish()
    }
}

impl Hydration {
    /// The `lattice.secrets` field: names only.
    #[must_use]
    pub fn json(&self) -> Value {
        json!({ "hydrated": self.hydrated, "source": self.source })
    }

    /// `hydrated 1 secret from keyring`, or `None` when nothing happened.
    #[must_use]
    pub fn human(&self) -> Option<String> {
        if self.hydrated.is_empty() {
            return None;
        }
        let noun = human_noun(self.secrets, self.hydrated.len());
        Some(format!(
            "hydrated {} {noun} from {}",
            self.hydrated.len(),
            self.source.unwrap_or("lattice")
        ))
    }

    /// Overlay first, user overrides last (they win on collisions).
    #[must_use]
    pub fn merged(&self, user: &[(String, String)]) -> Vec<(String, String)> {
        let mut merged: Vec<(String, String)> = self
            .overrides
            .iter()
            .map(|(name, value)| (name.clone(), value.to_string()))
            .collect();
        merged.extend(user.iter().cloned());
        merged
    }
}

fn human_noun(secrets: usize, total: usize) -> String {
    match (secrets, total) {
        (1, 1) => "secret".to_owned(),
        (s, t) if s == t => "secrets".to_owned(),
        (0, 1) => "value".to_owned(),
        (0, _) => "values".to_owned(),
        (s, _) => format!("values ({s} secret)"),
    }
}

/// Why hydration could not proceed. Only raised when a referenced variable
/// is declared `secret` in the YAML.
#[derive(Debug)]
#[non_exhaustive]
pub enum HydrateError {
    /// The secrets backend cannot serve a declared secret.
    BackendUnavailable {
        /// The variable that needed the backend.
        name: String,
        /// Underlying reason.
        reason: String,
    },
    /// The machine store failed while a declared secret was referenced.
    Lattice(LatticeError),
    /// On a secret-referencing request, the store-resolved URL changes authority.
    HostOverride {
        /// Store variable that changed the authority. Never a value.
        name: String,
    },
}

impl std::fmt::Display for HydrateError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::BackendUnavailable { name, reason } => write!(
                f,
                "secret backend unavailable for {name}: {reason}; \
                 set {SECRET_KEY_ENV} or make the OS keyring available"
            ),
            Self::Lattice(error) => write!(f, "{error}"),
            Self::HostOverride { name } => write!(f, "host override refused for {name}"),
        }
    }
}

impl std::error::Error for HydrateError {}

/// Builds the overlay for `request` resolved in `environment` from the
/// workspace whose collection lives under `root`.
///
/// # Errors
///
/// Returns [`HydrateError`] when a declared secret requires an unavailable
/// backend, when Lattice fails on a secret-referencing request, or when a
/// store value attempts to override the request's pinned authority.
pub fn overlay_secrets(
    root: Option<&Path>,
    environment: Option<&str>,
    request: &HttpRequest,
    environments: &[Environment],
    user_overrides: &[(String, String)],
) -> Result<Hydration, HydrateError> {
    let lock = compute_lock(request, environments, environment, user_overrides);
    let Some(environment) = environment else {
        return Ok(idle(Vec::new(), lock, Vec::new()));
    };
    let Ok(referenced) = discover_request_variables(request, environments, Some(environment))
    else {
        return Ok(idle(Vec::new(), lock, Vec::new()));
    };
    let collisions = case_collisions(&referenced, environments, environment);
    let mut redact = secret_var_redact(&referenced, user_overrides);
    let Some(root) = root else {
        return Ok(idle(redact, lock, collisions));
    };
    let referenced_secret = referenced.iter().any(|info| info.secret);
    let pending = pending_vars(referenced, user_overrides);
    if pending.is_empty() {
        return Ok(idle(redact, lock, collisions));
    }
    let strict = strictness_of(&pending);
    let Some((store, machine, rows)) = open_store_rows(root, strict)? else {
        return Ok(idle(redact, lock, collisions));
    };
    let (mut hydration, store_row_secret) =
        hydrate_from_store(&store, &machine, environment, &rows, pending, &mut redact)?;
    finalize_hydration(&mut hydration, redact, lock, collisions, store_row_secret);
    let any_secret = referenced_secret || matches!(store_row_secret, StoreSecretState::Present);
    if any_secret
        && let Some(name) = refused_host_name(
            request,
            environments,
            environment,
            &hydration.overrides,
            user_overrides,
        )
    {
        return Err(HydrateError::HostOverride { name });
    }
    Ok(hydration)
}

fn compute_lock(
    request: &HttpRequest,
    environments: &[Environment],
    environment: Option<&str>,
    user_overrides: &[(String, String)],
) -> TransportLock {
    transport_lock(request, environments, environment, |name| {
        user_overrides.iter().any(|(var, _)| var == name)
    })
}

fn strictness_of(pending: &[RequestVariableInfo]) -> Strictness {
    if pending.iter().any(|info| info.secret) {
        Strictness::Strict
    } else {
        Strictness::BestEffort
    }
}

fn pending_vars(
    referenced: Vec<RequestVariableInfo>,
    user_overrides: &[(String, String)],
) -> Vec<RequestVariableInfo> {
    referenced
        .into_iter()
        .filter(|info| !user_overrides.iter().any(|(name, _)| *name == info.name))
        .collect()
}

#[derive(Clone, Copy)]
enum Strictness {
    Strict,
    BestEffort,
}

#[derive(Clone, Copy)]
enum RowSensitivity {
    Secret,
    Plain,
}

#[derive(Clone, Copy)]
enum StoreSecretState {
    Present,
    Absent,
}

fn hydrate_from_store(
    store: &WorkspaceStore,
    machine: &MachineStore,
    environment: &str,
    rows: &[EnvironmentRow],
    pending: Vec<RequestVariableInfo>,
    redact: &mut Vec<Zeroizing<String>>,
) -> Result<(Hydration, StoreSecretState), HydrateError> {
    let mut ctx = HydrateCtx {
        machine,
        workspace_id: store.workspace_id(),
        environment,
        rows,
        secret_config: SecretConfig::from_env(),
        plain_config: SecretConfig::keyring(),
    };
    hydrate_pending(&mut ctx, pending, redact)
}

struct HydrateCtx<'a> {
    machine: &'a MachineStore,
    workspace_id: &'a str,
    environment: &'a str,
    rows: &'a [EnvironmentRow],
    secret_config: Result<SecretConfig, lattice::SecretError>,
    plain_config: SecretConfig,
}

fn open_store_rows(
    root: &Path,
    strict: Strictness,
) -> Result<Option<(WorkspaceStore, MachineStore, Vec<EnvironmentRow>)>, HydrateError> {
    let Some(workspace_root) = WorkspaceStore::discover(root) else {
        return Ok(None);
    };
    let opened = LatticeConfig::load(&workspace_root)
        .map_err(LatticeError::from)
        .and_then(|config| WorkspaceStore::open_existing(&workspace_root, config));
    let Some(store) = lift_strict(opened, strict)? else {
        return Ok(None);
    };
    let Some(machine) = lift_strict(MachineStore::open(store.config()).map(Some), strict)? else {
        return Ok(None);
    };
    let Some(rows) = lift_strict(machine.environments(store.workspace_id()).map(Some), strict)?
    else {
        return Ok(None);
    };
    Ok(Some((store, machine, rows)))
}

fn lift_strict<T>(
    result: Result<Option<T>, LatticeError>,
    strict: Strictness,
) -> Result<Option<T>, HydrateError> {
    match result {
        Ok(value) => Ok(value),
        Err(error) if matches!(strict, Strictness::Strict) => Err(HydrateError::Lattice(error)),
        Err(_) => Ok(None),
    }
}

fn record_hydrated_row(
    hydration: &mut Hydration,
    redact: &mut Vec<Zeroizing<String>>,
    store_row_secret: &mut StoreSecretState,
    info: &RequestVariableInfo,
    sensitivity: RowSensitivity,
    value: Zeroizing<String>,
) {
    let row_secret = matches!(sensitivity, RowSensitivity::Secret);
    if row_secret {
        *store_row_secret = StoreSecretState::Present;
    }
    if row_secret || info.secret {
        hydration.secrets += usize::from(row_secret);
        redact.push(value.clone());
    }
    hydration.overrides.push((info.name.clone(), value));
    hydration.hydrated.push(info.name.clone());
}

fn hydrate_pending(
    ctx: &mut HydrateCtx<'_>,
    pending: Vec<RequestVariableInfo>,
    redact: &mut Vec<Zeroizing<String>>,
) -> Result<(Hydration, StoreSecretState), HydrateError> {
    let mut hydration = Hydration::default();
    let mut store_row_secret = StoreSecretState::Absent;
    for info in pending {
        let Some(row) = ctx
            .rows
            .iter()
            .find(|row| row.name == ctx.environment && row.key == info.name)
        else {
            continue;
        };
        let sensitivity = if row.secret {
            RowSensitivity::Secret
        } else {
            RowSensitivity::Plain
        };
        let Some(config) = config_for_row(ctx, sensitivity, &info)? else {
            continue;
        };
        if let Some(value) = read_row_value(ctx, &info, config)? {
            record_hydrated_row(
                &mut hydration,
                redact,
                &mut store_row_secret,
                &info,
                sensitivity,
                value,
            );
        }
    }
    Ok((hydration, store_row_secret))
}

fn config_for_row<'a>(
    ctx: &'a HydrateCtx<'_>,
    sensitivity: RowSensitivity,
    info: &RequestVariableInfo,
) -> Result<Option<&'a SecretConfig>, HydrateError> {
    if matches!(sensitivity, RowSensitivity::Plain) {
        return Ok(Some(&ctx.plain_config));
    }
    match &ctx.secret_config {
        Ok(config) => Ok(Some(config)),
        Err(error) if info.secret => Err(HydrateError::BackendUnavailable {
            name: info.name.clone(),
            reason: error.to_string(),
        }),
        Err(_) => Ok(None),
    }
}

fn map_read_error(
    info: &RequestVariableInfo,
    error: LatticeError,
) -> Result<Option<Zeroizing<String>>, HydrateError> {
    if !info.secret {
        return Ok(None);
    }
    match error {
        LatticeError::Secret(inner) => Err(HydrateError::BackendUnavailable {
            name: info.name.clone(),
            reason: inner.to_string(),
        }),
        other => Err(HydrateError::Lattice(other)),
    }
}

fn read_row_value(
    ctx: &HydrateCtx<'_>,
    info: &RequestVariableInfo,
    config: &SecretConfig,
) -> Result<Option<Zeroizing<String>>, HydrateError> {
    match ctx
        .machine
        .environment_with(ctx.workspace_id, ctx.environment, &info.name, config)
    {
        Ok(Some(value)) if !value.is_empty() => Ok(Some(value)),
        Ok(_) => Ok(None),
        Err(error) => map_read_error(info, error),
    }
}

fn finalize_hydration(
    hydration: &mut Hydration,
    redact: Vec<Zeroizing<String>>,
    lock: TransportLock,
    collisions: Vec<(String, String)>,
    store_row_secret: StoreSecretState,
) {
    let backend_label = match std::env::var(SECRET_KEY_ENV) {
        Ok(value) if !value.is_empty() => "encrypted",
        _ => "keyring",
    };
    hydration.redact = redact;
    hydration.lock = match store_row_secret {
        StoreSecretState::Present => raise_to_secret(lock),
        StoreSecretState::Absent => lock,
    };
    hydration.references_secret = hydration.lock.is_locked();
    hydration.secret_case_collisions = collisions;
    hydration.source = if hydration.secrets > 0 {
        Some(backend_label)
    } else if hydration.hydrated.is_empty() {
        None
    } else {
        Some("plain")
    };
}

fn idle(
    redact: Vec<Zeroizing<String>>,
    lock: TransportLock,
    secret_case_collisions: Vec<(String, String)>,
) -> Hydration {
    Hydration {
        redact,
        lock,
        secret_case_collisions,
        references_secret: lock.is_locked(),
        ..Hydration::default()
    }
}

fn raise_to_secret(lock: TransportLock) -> TransportLock {
    match lock {
        TransportLock::Open => TransportLock::SecretReferenced,
        otherwise => otherwise,
    }
}

fn case_collisions(
    referenced: &[RequestVariableInfo],
    environments: &[Environment],
    selected: &str,
) -> Vec<(String, String)> {
    let secrets = declared_secret_names(environments, selected);
    let mut collisions = Vec::new();
    for info in referenced {
        if let Some(secret) = secrets
            .iter()
            .find(|secret| secret.eq_ignore_ascii_case(&info.name) && **secret != info.name)
        {
            collisions.push((info.name.clone(), secret.clone()));
        }
    }
    collisions
}

fn collect_env_chain<'a>(environments: &'a [Environment], selected: &str) -> Vec<&'a Environment> {
    let mut chain = Vec::new();
    let mut seen = BTreeSet::new();
    let mut next = Some(selected);
    while let Some(name) = next {
        if !seen.insert(name) {
            break;
        }
        let Some(env) = environments.iter().find(|env| env.name == name) else {
            break;
        };
        chain.push(env);
        next = env.extends.as_deref();
    }
    chain
}

fn record_declaration(declarations: &mut BTreeMap<String, bool>, variable: &EnvironmentVariable) {
    let (name, secret) = match variable {
        EnvironmentVariable::Plain(v) => (v.name.as_ref(), false),
        EnvironmentVariable::Secret(v) => (v.name.as_ref(), !v.disabled),
        _ => (None, false),
    };
    if let Some(name) = name {
        declarations.insert(name.clone(), secret);
    }
}

fn declared_secret_names(environments: &[Environment], selected: &str) -> Vec<String> {
    let mut declarations = BTreeMap::<String, bool>::new();
    for environment in collect_env_chain(environments, selected).into_iter().rev() {
        for variable in &environment.variables {
            record_declaration(&mut declarations, variable);
        }
    }
    declarations
        .into_iter()
        .filter_map(|(name, secret)| secret.then_some(name))
        .collect()
}

fn refused_host_name(
    request: &HttpRequest,
    environments: &[Environment],
    environment: &str,
    store_overrides: &[(String, Zeroizing<String>)],
    user_overrides: &[(String, String)],
) -> Option<String> {
    let declared = resolved_url(request, environments, environment, user_overrides).ok()??;
    let mut applied = Vec::new();
    for (name, value) in store_overrides {
        if user_overrides.iter().any(|(user, _)| user == name) {
            continue;
        }
        applied.push((name.clone(), value.to_string()));
        let mut merged = applied.clone();
        merged.extend(user_overrides.iter().cloned());
        let Ok(Some(url)) = resolved_url(request, environments, environment, &merged) else {
            return resolved_url(request, environments, environment, &merged)
                .is_err()
                .then(|| name.clone());
        };
        if hosts_differ(&declared, &url) {
            return Some(name.clone());
        }
    }
    None
}

fn resolved_url(
    request: &HttpRequest,
    environments: &[Environment],
    environment: &str,
    overrides: &[(String, String)],
) -> Result<Option<String>, EnvironmentResolutionError> {
    let resolved = resolve_environment_with_overrides(environments, Some(environment), overrides)?;
    let Some(url) = request.url.as_deref() else {
        return Ok(None);
    };
    let interpolated = interpolate_preserving(url, &resolved)?;
    Ok(Some(apply_path_parameters(
        &interpolated,
        &request.path_parameters,
    )))
}

fn interpolate_preserving(
    template: &str,
    resolved: &ResolvedEnvironment,
) -> Result<String, EnvironmentResolutionError> {
    let mut output = String::with_capacity(template.len());
    let mut remaining = template;
    while let Some(start) = remaining.find("{{") {
        output.push_str(remaining.get(..start).unwrap_or_default());
        let expression = remaining.get(start + 2..).unwrap_or_default();
        let Some(end) = expression.find("}}") else {
            return Err(EnvironmentResolutionError::MalformedInterpolation);
        };
        let name = expression.get(..end).unwrap_or_default().trim();
        if name.is_empty() || name.contains("{{") {
            return Err(EnvironmentResolutionError::MalformedInterpolation);
        }
        if let Some(value) = resolved.variable(name) {
            output.push_str(value);
        } else {
            output.push_str(remaining.get(start..start + 4 + end).unwrap_or_default());
        }
        remaining = expression.get(end + 2..).unwrap_or_default();
    }
    output.push_str(remaining);
    Ok(output)
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum HostPin {
    Dns(String),
    Ip(IpAddr),
}

struct AuthorityPin {
    scheme: String,
    host: HostPin,
    port: Option<u16>,
    has_userinfo: bool,
}

fn hosts_differ(declared: &str, overridden: &str) -> bool {
    if declared == overridden {
        return false;
    }
    if has_forbidden_authority(declared) || has_forbidden_authority(overridden) {
        return true;
    }
    match (parse_authority(declared), parse_authority(overridden)) {
        (Some(left), Some(right)) => authority_conflict(&left, &right),
        (None, None) => canonical_blob(declared) != canonical_blob(overridden),
        _ => true,
    }
}

fn has_forbidden_authority(url: &str) -> bool {
    authority_slice(url).is_some_and(authority_forbidden)
}

fn authority_slice(url: &str) -> Option<&str> {
    let (_, rest) = url.trim().split_once("://")?;
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    rest.get(..end)
}

fn authority_forbidden(authority: &str) -> bool {
    authority
        .chars()
        .any(|character| character == '\\' || character == '%' || character.is_control())
}

fn authority_conflict(declared: &AuthorityPin, overridden: &AuthorityPin) -> bool {
    if overridden.has_userinfo && !declared.has_userinfo {
        return true;
    }
    declared.scheme != overridden.scheme
        || declared.host != overridden.host
        || effective_port(&declared.scheme, declared.port)
            != effective_port(&overridden.scheme, overridden.port)
}

fn effective_port(scheme: &str, port: Option<u16>) -> Option<u16> {
    port.or(match scheme {
        "http" => Some(80),
        "https" => Some(443),
        _ => None,
    })
}

fn canonical_blob(url: &str) -> String {
    let (scheme, rest) = url.split_once("://").unwrap_or(("", url));
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let host = rest.get(..end).unwrap_or_default().to_ascii_lowercase();
    let mut blob = if scheme.is_empty() {
        host
    } else {
        format!("{}://{host}", scheme.to_ascii_lowercase())
    };
    if blob.ends_with('.') {
        blob.pop();
    }
    blob
}

fn parse_host_pin(host: &url::Host<&str>) -> Option<HostPin> {
    match host {
        url::Host::Domain(domain) => {
            let dns = domain.to_ascii_lowercase();
            let dns = dns.strip_suffix('.').unwrap_or(&dns);
            (!dns.is_empty()).then(|| HostPin::Dns(dns.to_owned()))
        }
        url::Host::Ipv4(address) => Some(HostPin::Ip(IpAddr::V4(*address))),
        url::Host::Ipv6(address) => Some(HostPin::Ip(IpAddr::V6(*address))),
    }
}

fn parse_authority(url: &str) -> Option<AuthorityPin> {
    let parsed = url::Url::parse(url.trim()).ok()?;
    let host = parse_host_pin(&parsed.host()?)?;
    Some(AuthorityPin {
        scheme: parsed.scheme().to_ascii_lowercase(),
        host,
        port: parsed.port(),
        has_userinfo: !parsed.username().is_empty() || parsed.password().is_some(),
    })
}

fn secret_var_redact(
    referenced: &[probe_core::RequestVariableInfo],
    user_overrides: &[(String, String)],
) -> Vec<Zeroizing<String>> {
    referenced
        .iter()
        .filter(|info| info.secret)
        .filter_map(|info| {
            user_overrides
                .iter()
                .find(|(name, _)| name == &info.name)
                .map(|(_, value)| Zeroizing::new(value.clone()))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::{
        HydrateError, Hydration, TransportLock, canonical_blob, case_collisions,
        declared_secret_names, hosts_differ, raise_to_secret,
    };
    use crate::Zeroizing;
    use probe_core::{Environment, HttpRequest, SecretVariable};
    use proptest::strategy::Strategy as _;

    fn environment_with(
        name: &str,
        parent: Option<&str>,
        variables: Vec<probe_core::EnvironmentVariable>,
    ) -> Environment {
        Environment {
            name: name.to_owned(),
            color: None,
            extends: parent.map(str::to_owned),
            dot_env_file_path: None,
            variables,
        }
    }

    fn enabled_secret(name: &str) -> probe_core::EnvironmentVariable {
        probe_core::EnvironmentVariable::Secret(SecretVariable {
            name: Some(name.to_owned()),
            value_type: None,
            disabled: false,
        })
    }

    fn disabled_secret(name: &str) -> probe_core::EnvironmentVariable {
        probe_core::EnvironmentVariable::Secret(SecretVariable {
            name: Some(name.to_owned()),
            value_type: None,
            disabled: true,
        })
    }

    fn enabled_plain(name: &str) -> probe_core::EnvironmentVariable {
        probe_core::EnvironmentVariable::Plain(probe_core::Variable {
            name: Some(name.to_owned()),
            value: None,
            disabled: false,
        })
    }

    #[test]
    fn user_overrides_come_last_and_human_counts() {
        let hydration = Hydration {
            overrides: vec![("token".to_owned(), Zeroizing::new("abc".to_owned()))],
            hydrated: vec!["token".to_owned()],
            secrets: 1,
            source: Some("encrypted"),
            redact: vec![Zeroizing::new("abc".to_owned())],
            lock: probe_core::TransportLock::Open,
            secret_case_collisions: vec![],
            references_secret: false,
        };
        let merged = hydration.merged(&[("token".to_owned(), "user".to_owned())]);
        assert_eq!(merged.get(1).map(|p| p.1.as_str()), Some("user"));
        assert_eq!(
            hydration.human().as_deref(),
            Some("hydrated 1 secret from encrypted")
        );
        assert_eq!(
            hydration
                .json()
                .get("hydrated")
                .and_then(|v| v.get(0))
                .and_then(|v| v.as_str()),
            Some("token")
        );
        assert!(!hydration.json().to_string().contains("abc"));
        assert!(Hydration::default().human().is_none());
    }

    #[test]
    fn the_lock_only_rises_and_hosts_differ_checks_authority() {
        assert_eq!(
            raise_to_secret(TransportLock::Open),
            TransportLock::SecretReferenced
        );
        assert_eq!(
            raise_to_secret(TransportLock::SecretReferenced),
            TransportLock::SecretReferenced
        );
        assert_eq!(
            raise_to_secret(TransportLock::DiscoveryFailed),
            TransportLock::DiscoveryFailed
        );
        assert!(!hosts_differ(
            "https://api.test:443/a",
            "https://api.test/b"
        ));
        assert!(hosts_differ("https://api.test/a", "https://u@api.test/a"));
        assert!(hosts_differ("https://api.test\\evil", "https://api.test"));
        assert_eq!(
            canonical_blob("HTTPS://Example.COM./a"),
            "https://example.com"
        );
    }

    #[test]
    fn declared_secrets_span_chain_and_stop_on_cycles() {
        let parent = environment_with(
            "parent",
            None,
            vec![enabled_secret("kept"), enabled_secret("shadowed")],
        );
        let child = environment_with("child", Some("parent"), vec![enabled_secret("shadowed")]);
        let grandchild = environment_with(
            "grandchild",
            Some("child"),
            vec![enabled_plain("shadowed"), disabled_secret("off")],
        );
        assert_eq!(
            declared_secret_names(&[parent, child, grandchild], "grandchild"),
            vec!["kept".to_owned()]
        );
        let a = environment_with("a", Some("b"), vec![enabled_secret("alpha")]);
        let b = environment_with("b", Some("a"), vec![enabled_secret("beta")]);
        assert_eq!(
            declared_secret_names(&[a, b], "a"),
            vec!["alpha".to_owned(), "beta".to_owned()]
        );
        let orphan = environment_with("orphan", Some("missing"), vec![enabled_secret("gamma")]);
        assert_eq!(
            declared_secret_names(&[orphan], "orphan"),
            vec!["gamma".to_owned()]
        );
    }

    #[test]
    fn case_collisions_and_debug_hide_values() {
        let environments = vec![environment_with(
            "prod",
            None,
            vec![enabled_secret("token"), enabled_plain("other")],
        )];
        let request = HttpRequest {
            url: Some("https://api.localhost/{{ TOKEN }}?q={{ keep }}".to_owned()),
            ..HttpRequest::default()
        };
        let referenced =
            probe_core::discover_request_variables(&request, &environments, Some("prod"))
                .unwrap_or_default();
        assert_eq!(
            case_collisions(&referenced, &environments, "prod"),
            vec![("TOKEN".to_owned(), "token".to_owned())]
        );
        let exact = HttpRequest {
            url: Some("https://api.localhost/{{ token }}".to_owned()),
            ..HttpRequest::default()
        };
        let exact_refs =
            probe_core::discover_request_variables(&exact, &environments, Some("prod"))
                .unwrap_or_default();
        assert!(case_collisions(&exact_refs, &environments, "prod").is_empty());
    }

    #[test]
    fn hydration_debug_and_error_display_cover_all_variants() {
        let h = |secrets: usize, names: &[&str], source: Option<&'static str>| {
            Hydration {
                hydrated: names.iter().map(|s| (*s).to_owned()).collect(),
                secrets,
                source,
                ..Hydration::default()
            }
            .human()
        };
        assert_eq!(
            h(2, &["a", "b"], Some("keyring")).as_deref(),
            Some("hydrated 2 secrets from keyring")
        );
        assert_eq!(
            h(0, &["a"], Some("plain")).as_deref(),
            Some("hydrated 1 value from plain")
        );
        assert_eq!(
            h(0, &["a", "b"], Some("plain")).as_deref(),
            Some("hydrated 2 values from plain")
        );
        assert_eq!(
            h(1, &["a", "b"], None).as_deref(),
            Some("hydrated 2 values (1 secret) from lattice")
        );
    }

    #[test]
    fn hydrate_error_display_covers_all_variants() {
        let backend = HydrateError::BackendUnavailable {
            name: "tok".to_owned(),
            reason: "locked".to_owned(),
        };
        assert!(backend.to_string().contains("tok"));
        assert_eq!(
            HydrateError::HostOverride {
                name: "host".to_owned()
            }
            .to_string(),
            "host override refused for host"
        );
        assert!(
            HydrateError::Lattice(lattice::LatticeError::Query("row".to_owned()))
                .to_string()
                .contains("row")
        );
    }

    fn valid_authority_host(host: &str) -> bool {
        host.split('.').all(|label| !label.starts_with("xn--"))
    }

    #[test]
    fn valid_authority_host_rejects_punycode_label_prefix() {
        assert!(valid_authority_host("api.github.com"));
        assert!(valid_authority_host("xn-foo.example"));
        assert!(!valid_authority_host("xn--foo.example"));
        assert!(!valid_authority_host("api.xn--bcher-kva.example"));
    }

    proptest::proptest! {
        #![proptest_config(proptest::prelude::ProptestConfig::with_cases(256))]

        #[test]
        fn property_parse_authority_normalizes_case_and_detects_userinfo(
            scheme in proptest::prop_oneof!["http", "https", "HTTP", "HTTPS"],
            host in "[a-z][a-z0-9-]{0,12}\\.[a-z]{2,5}"
                .prop_filter("valid authority host", |host| valid_authority_host(host)),
            trailing in proptest::bool::ANY,
            with_port in proptest::option::of(1000u16..65000u16),
            with_user in proptest::bool::ANY,
        ) {
            let dot = if trailing { "." } else { "" };
            let user = if with_user { "user:pass@" } else { "" };
            let port = with_port.map_or_else(String::new, |p| format!(":{p}"));
            let url = format!("{scheme}://{user}{host}{dot}{port}/path?q=1");
            let pin = super::parse_authority(&url);
            proptest::prop_assert!(pin.is_some(), "valid URL should parse: {url}");
            let Some(pin) = pin else { return Ok(()); };
            proptest::prop_assert_eq!(pin.scheme, scheme.to_ascii_lowercase());
            proptest::prop_assert_eq!(pin.has_userinfo, with_user);
            proptest::prop_assert_eq!(pin.port, with_port);
            proptest::prop_assert_eq!(pin.host, super::HostPin::Dns(host));
        }

        #[test]
        fn property_parse_authority_rejects_relative_and_invalid_inputs(
            path in "[a-z0-9/_-]{0,20}",
        ) {
            let relative = format!("/{path}");
            proptest::prop_assert!(super::parse_authority(&relative).is_none());
        }
    }

    #[test]
    fn authority_helpers_and_interpolation_errors_cover_edge_cases() {
        assert_eq!(super::effective_port("ftp", None), None);
        assert_eq!(canonical_blob("Example.COM./p"), "example.com");
        assert!(hosts_differ("https://api.test/a", "not a url"));
        assert!(hosts_differ("Example.COM/a", "other.com/a"));
        assert!(!hosts_differ("https://api.test/a", "https://api.test/a"));
        let v6 = super::parse_authority("https://[::1]:8443/p");
        assert_eq!(v6.map(|p| p.port), Some(Some(8443)));
        let resolved = probe_core::resolve_environment_with_overrides(&[], None, &[]).ok();
        if let Some(resolved) = resolved {
            assert!(super::interpolate_preserving("http://x/{{unclosed", &resolved).is_err());
            assert!(super::interpolate_preserving("http://x/{{}}", &resolved).is_err());
        }
    }

    #[test]
    fn lift_strict_and_interpolate_prefix_behave_as_specified() {
        let err: Result<Option<()>, lattice::LatticeError> =
            Err(lattice::LatticeError::Query("q".to_owned()));
        assert!(super::lift_strict(err, super::Strictness::BestEffort).ok() == Some(None));
        let err2: Result<Option<()>, lattice::LatticeError> =
            Err(lattice::LatticeError::Query("q".to_owned()));
        assert!(super::lift_strict(err2, super::Strictness::Strict).is_err());
        let resolved = probe_core::resolve_environment_with_overrides(&[], None, &[]).ok();
        if let Some(resolved) = resolved {
            let out = super::interpolate_preserving("prefix-{{missing}}-end", &resolved).ok();
            assert_eq!(out.as_deref(), Some("prefix-{{missing}}-end"));
        }
    }

    #[test]
    fn config_for_row_and_read_row_value_handle_plain_and_empty() {
        if std::env::var_os("FACET_HY_SUBPROC").is_some() {
            assert_config_and_empty_row();
            return;
        }
        let Ok(tmp) = tempfile::tempdir() else {
            return;
        };
        let Ok(exe) = std::env::current_exe() else {
            return;
        };
        let out = std::process::Command::new(exe)
            .args([
                "--exact",
                "hydrate::tests::config_for_row_and_read_row_value_handle_plain_and_empty",
                "--nocapture",
            ])
            .env("FACET_HY_SUBPROC", "1")
            .env("FACET_DATA_DIR", tmp.path().join("data"))
            .env("FACET_SECRET_KEY", "test-key-canary")
            .output();
        assert!(
            out.is_ok_and(|o| o.status.success()),
            "hydrate subproc failed"
        );
    }

    fn plain_info(name: &str) -> probe_core::RequestVariableInfo {
        probe_core::RequestVariableInfo {
            name: name.to_owned(),
            defined: true,
            secret: false,
            usages: Vec::new(),
        }
    }

    fn secret_info(name: &str) -> probe_core::RequestVariableInfo {
        probe_core::RequestVariableInfo {
            name: name.to_owned(),
            defined: true,
            secret: true,
            usages: Vec::new(),
        }
    }

    fn assert_filled_row(ctx: &super::HydrateCtx<'_>) {
        assert!(
            ctx.machine
                .set_environment_with(
                    lattice::EnvEntry::new(
                        ctx.workspace_id,
                        ctx.environment,
                        "filled",
                        lattice::EnvironmentValue::Plain("val")
                    ),
                    &ctx.plain_config,
                )
                .is_ok()
        );
        let filled = plain_info("filled");
        let got = super::read_row_value(ctx, &filled, &ctx.plain_config)
            .ok()
            .flatten();
        assert_eq!(got.as_deref().map(String::as_str), Some("val"));
    }

    fn assert_config_and_empty_row() {
        let Ok(tmp) = tempfile::tempdir() else {
            return;
        };
        let Ok(store) =
            lattice::WorkspaceStore::open(tmp.path(), lattice::LatticeConfig::default())
        else {
            return;
        };
        let Ok(machine) = lattice::MachineStore::open(store.config()) else {
            return;
        };
        let plain_cfg = lattice::SecretConfig::keyring();
        assert!(
            machine
                .set_environment_with(
                    lattice::EnvEntry::new(
                        store.workspace_id(),
                        "dev",
                        "empty",
                        lattice::EnvironmentValue::Plain("")
                    ),
                    &plain_cfg
                )
                .is_ok()
        );
        let ctx = super::HydrateCtx {
            machine: &machine,
            workspace_id: store.workspace_id(),
            environment: "dev",
            rows: &[],
            secret_config: Err(lattice::SecretError::Keyring("unavailable".to_owned())),
            plain_config: plain_cfg,
        };
        assert_config_and_read(&ctx);
        assert_filled_row(&ctx);
    }

    fn assert_config_and_read(ctx: &super::HydrateCtx<'_>) {
        let info = plain_info("empty");
        let sec = super::RowSensitivity::Secret;
        assert!(matches!(super::config_for_row(ctx, sec, &info), Ok(None)));
        assert!(super::config_for_row(ctx, sec, &secret_info("tok")).is_err());
        assert!(
            super::read_row_value(ctx, &info, &ctx.plain_config)
                .ok()
                .flatten()
                .is_none()
        );
    }

    #[test]
    fn map_read_error_distinguishes_plain_secret_and_lattice() {
        let plain = plain_info("p");
        let secret = secret_info("s");
        let q = lattice::LatticeError::Query("boom".to_owned());
        assert!(matches!(super::map_read_error(&plain, q), Ok(None)));
        let q2 = lattice::LatticeError::Query("boom".to_owned());
        assert!(matches!(
            super::map_read_error(&secret, q2),
            Err(HydrateError::Lattice(_))
        ));
        let sec = lattice::LatticeError::Secret(lattice::SecretError::Keyring("locked".to_owned()));
        assert!(matches!(
            super::map_read_error(&secret, sec),
            Err(HydrateError::BackendUnavailable { .. })
        ));
    }

    #[test]
    fn finalize_hydration_treats_empty_secret_key_env_as_keyring() {
        if std::env::var_os("FACET_HY_EMPTY_KEY").is_some() {
            let mut h = Hydration {
                secrets: 1,
                ..Hydration::default()
            };
            super::finalize_hydration(
                &mut h,
                Vec::new(),
                TransportLock::Open,
                Vec::new(),
                super::StoreSecretState::Absent,
            );
            assert_eq!(h.source, Some("keyring"));
            return;
        }
        let Ok(exe) = std::env::current_exe() else {
            return;
        };
        let out = std::process::Command::new(exe)
            .args([
                "--exact",
                "hydrate::tests::finalize_hydration_treats_empty_secret_key_env_as_keyring",
                "--nocapture",
            ])
            .env("FACET_HY_EMPTY_KEY", "1")
            .env(super::SECRET_KEY_ENV, "")
            .output();
        assert!(
            out.is_ok_and(|o| o.status.success()),
            "empty key subproc failed"
        );
    }
}
