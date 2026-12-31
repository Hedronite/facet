//! Property-based tests for OpenCollection persistence, preservation, environment
//! resolution, and path-confinement invariants.

use std::{
    fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

use probe_core::{EnvironmentVariable, RequestUpdate, resolve_environment};
use probe_opencollection::{
    ReplacePolicy, StructureOperation, create_bundled_workspace, load_workspace, parse,
};
use proptest::prelude::*;

static NEXT_CASE: AtomicU64 = AtomicU64::new(0);

struct TempRoot(PathBuf);

impl TempRoot {
    fn new(label: &str) -> Result<Self, String> {
        let id = NEXT_CASE.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "probe-property-{label}-{}-{id}",
            std::process::id()
        ));
        fs::create_dir_all(&path).map_err(|error| error.to_string())?;
        Ok(Self(path))
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempRoot {
    fn drop(&mut self) {
        drop(fs::remove_dir_all(&self.0));
    }
}

fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/opencollection")
        .join(name)
}

fn round_trip_case(name: &str, method: &str, url: &str) -> Result<(), String> {
    let root = TempRoot::new("roundtrip")?;
    let file = root.path().join("collection.yml");
    fs::copy(fixture("phase1-round-trip.yml"), &file).map_err(|error| error.to_string())?;
    let mut loaded = load_workspace(&file).map_err(|error| error.to_string())?;
    let update = RequestUpdate {
        name: Some(name.to_owned()),
        method: Some(method.to_owned()),
        url: Some(url.to_owned()),
        ..RequestUpdate::default()
    };
    loaded
        .update_request("items/0", &update)
        .map_err(|error| error.to_string())?;
    let reloaded = load_workspace(&file).map_err(|error| error.to_string())?;
    let key = reloaded
        .request_key("items/0")
        .ok_or("missing request key")?;
    let request = reloaded.workspace().request(key).ok_or("missing request")?;
    if request.metadata.name.as_deref() != Some(name) {
        return Err("name did not round-trip".to_owned());
    }
    if request.method.as_deref() != Some(method) {
        return Err("method did not round-trip".to_owned());
    }
    if request.url.as_deref() != Some(url) {
        return Err("url did not round-trip".to_owned());
    }
    let saved = fs::read_to_string(&file).map_err(|error| error.to_string())?;
    if !saved.contains("vendor.example") {
        return Err("unknown field was not preserved".to_owned());
    }
    Ok(())
}

fn unknown_yaml_case(key: &str, value: &str) -> Result<(), String> {
    let source = format!(
        "opencollection: 1.0.0\ninfo: {{ name: Unknown }}\nbundled: true\n{key}: \"{value}\"\nx-unsupported: true\nitems:\n  - info: {{ type: note, name: Ignored }}\n    x-item: keep\n"
    );
    let parsed = parse(&source).map_err(|error| error.to_string())?;
    if !parsed.collection().items.is_empty() {
        return Err("unsupported item projected into domain".to_owned());
    }
    let serialized = parsed.to_yaml().map_err(|error| error.to_string())?;
    let reparsed = parse(&serialized).map_err(|error| error.to_string())?;
    if parsed.collection() != reparsed.collection() {
        return Err("projection changed across round-trip".to_owned());
    }
    let before: serde_yaml_ng::Value =
        serde_yaml_ng::from_str(&source).map_err(|error| error.to_string())?;
    let after: serde_yaml_ng::Value =
        serde_yaml_ng::from_str(&serialized).map_err(|error| error.to_string())?;
    if before != after {
        return Err("retained YAML changed across round-trip".to_owned());
    }
    if !serialized.contains(key) || !serialized.contains(value) {
        return Err("unknown key or value was dropped".to_owned());
    }
    Ok(())
}

fn environment_case(variable: &str, parent: &str, child: &str) -> Result<(), String> {
    let source = format!(
        "opencollection: 1.0.0\ninfo: {{ name: Env }}\nbundled: true\nconfig:\n  environments:\n    - name: base\n      variables:\n        - name: {variable}\n          value: \"{parent}\"\n        - name: token\n          secret: true\n          type: string\n    - name: child\n      extends: base\n      variables:\n        - name: {variable}\n          value: \"{child}\"\n        - name: token\n          secret: true\n          type: string\n"
    );
    let parsed = parse(&source).map_err(|error| error.to_string())?;
    let collection = parsed.collection();
    let resolved = resolve_environment(&collection.environments, "child")
        .map_err(|error| error.to_string())?;
    if resolved.variable(variable) != Some(child) {
        return Err("child value did not take precedence".to_owned());
    }
    if resolved.variable("token").is_some() {
        return Err("secret variable leaked a value".to_owned());
    }
    if !resolved.secrets_without_values().contains("token") {
        return Err("secret variable was not marked without a value".to_owned());
    }
    if resolved.interpolate_strict("{{token}}").is_ok() {
        return Err("secret interpolation unexpectedly succeeded".to_owned());
    }
    for environment in &collection.environments {
        let has_secret = environment.variables.iter().any(|candidate| {
            matches!(
                candidate,
                EnvironmentVariable::Secret(secret) if secret.name.as_deref() == Some("token")
            )
        });
        if !has_secret {
            return Err("masked variable did not project as secret".to_owned());
        }
    }
    Ok(())
}

fn confinement_operation(parent: String) -> StructureOperation {
    StructureOperation::CreateRequest {
        parent: Some(parent),
        index: None,
        name: "Escape".to_owned(),
        method: None,
        url: None,
    }
}

fn unbundled_confinement_case(root: &Path, prefix: &str, name: &str) -> Result<(), String> {
    let unbundled = root.join("unbundled");
    fs::create_dir_all(&unbundled).map_err(|error| error.to_string())?;
    let root_file = unbundled.join("opencollection.yml");
    let content = "opencollection: 1.0.0\ninfo: { name: Confine }\nbundled: false\nitems: []\n";
    fs::write(&root_file, content).map_err(|error| error.to_string())?;
    let mut loaded = load_workspace(&unbundled).map_err(|error| error.to_string())?;
    let operation = confinement_operation(format!("{prefix}{name}"));
    if loaded.apply_structure(&operation).is_ok() {
        return Err("unbundled traversal parent was accepted".to_owned());
    }
    if root.join(format!("{name}.yml")).exists() {
        return Err("escape file created outside workspace".to_owned());
    }
    Ok(())
}

fn bundled_confinement_case(root: &Path, name: &str) -> Result<(), String> {
    let bundled = root.join("bundled.yml");
    create_bundled_workspace(&bundled, Some("Bundled"), ReplacePolicy::RefuseExisting)
        .map_err(|error| error.to_string())?;
    let mut loaded = load_workspace(&bundled).map_err(|error| error.to_string())?;
    let operation = confinement_operation(format!("items/../{name}"));
    if loaded.apply_structure(&operation).is_ok() {
        return Err("bundled traversal parent was accepted".to_owned());
    }
    if !bundled.is_file() {
        return Err("bundled workspace disappeared".to_owned());
    }
    Ok(())
}

fn confinement_case(prefix: &str, name: &str) -> Result<(), String> {
    let root = TempRoot::new("confinement")?;
    unbundled_confinement_case(root.path(), prefix, name)?;
    bundled_confinement_case(root.path(), name)
}

fn safe_text() -> impl Strategy<Value = String> {
    "[a-zA-Z0-9_.:/ -]{1,32}".prop_map(String::from)
}

fn method() -> impl Strategy<Value = String> {
    prop_oneof![
        Just("GET".to_owned()),
        Just("POST".to_owned()),
        Just("PUT".to_owned()),
        Just("PATCH".to_owned()),
        Just("DELETE".to_owned()),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    #[test]
    fn property_canonical_yaml_load_modify_save_reload_round_trip(
        name in safe_text(),
        request_method in method(),
        url in "https://[a-z0-9.-]{1,20}/[a-z0-9/_-]{0,20}".prop_map(String::from),
    ) {
        let result = round_trip_case(&name, &request_method, &url);
        prop_assert!(result.is_ok(), "{:?}", result);
    }

    #[test]
    fn property_unknown_yaml_is_preserved(
        key in "x-prop-[a-z0-9_]{1,10}".prop_map(String::from),
        value in "[a-zA-Z0-9_. -]{1,24}".prop_map(String::from),
    ) {
        let result = unknown_yaml_case(&key, &value);
        prop_assert!(result.is_ok(), "{:?}", result);
    }

    #[test]
    fn property_environment_precedence_and_masking(
        variable in "v_[a-z0-9_]{1,10}".prop_map(String::from),
        parent in "[a-zA-Z0-9_.-]{1,20}".prop_map(String::from),
        child in "[a-zA-Z0-9_.-]{1,20}".prop_map(String::from),
    ) {
        let result = environment_case(&variable, &parent, &child);
        prop_assert!(result.is_ok(), "{:?}", result);
    }

    #[test]
    fn property_unbundled_and_bundled_path_confinement(
        prefix in prop_oneof![
            Just("../".to_owned()),
            Just("/".to_owned()),
            Just("group/../../".to_owned()),
            Just("./../".to_owned()),
        ],
        name in "[a-z][a-z0-9-]{1,12}".prop_map(String::from),
    ) {
        let result = confinement_case(&prefix, &name);
        prop_assert!(result.is_ok(), "{:?}", result);
    }
}
