use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

use probe_core::{
    Environment, EnvironmentResolutionError, EnvironmentVariable, Variable, VariableValue,
    VariableValueSet, VariableValueVariant, validate_unique_variable_names,
};
use serde_yaml_ng::Value;

use super::create::environment_value;
use super::new_file::{NewFileError, write_new_file};
use super::yaml::{map, string_key};
use super::{
    EnvironmentPersistence, EnvironmentYamlMutation, SaveError, SaveLock, mapping_child,
    mutate_existing_document,
};

pub(super) fn persist_environment_yaml(
    persistence: &EnvironmentPersistence,
    original_source: &[u8],
    mutation: &EnvironmentYamlMutation,
) -> Result<Vec<u8>, SaveError> {
    mutate_existing_document(&persistence.document_path, original_source, |document| {
        let environment = environment_document_mut(document, persistence)?;
        apply_environment_mutation(environment, mutation)
    })
}

pub(super) fn persist_bundled_environment_create(
    document_path: &Path,
    original_source: &[u8],
    environment: &Environment,
) -> Result<Vec<u8>, SaveError> {
    mutate_existing_document(document_path, original_source, |document| {
        let mapping = document.as_mapping_mut().ok_or_else(|| {
            SaveError::InvalidDocument("the collection document is not a mapping".to_owned())
        })?;
        let config = mapping_child(mapping, "config")?;
        let key = string_key("environments");
        if !config.get(&key).is_some_and(Value::is_sequence) {
            config.insert(key.clone(), Value::Sequence(Vec::new()));
        }
        let environments = config
            .get_mut(&key)
            .and_then(Value::as_sequence_mut)
            .ok_or_else(|| {
                SaveError::InvalidDocument(
                    "collection config has no environments sequence".to_owned(),
                )
            })?;
        environments.push(environment_value(environment));
        Ok(())
    })
}

pub(super) fn persist_unbundled_environment_create(
    root: &Path,
    environment: &Environment,
) -> Result<(PathBuf, Vec<u8>), SaveError> {
    let directory = root.join("environments");
    if !directory.exists() {
        fs::create_dir_all(&directory).map_err(|source| SaveError::Io {
            path: directory.clone(),
            source,
        })?;
    }
    let document_path = directory.join(format!("{}.yml", environment.name));
    if document_path.exists() {
        return Err(SaveError::ConcurrentModification(document_path));
    }
    let serialized = serde_yaml_ng::to_string(&environment_value(environment))
        .map_err(SaveError::Serialize)?
        .into_bytes();
    write_new_environment_file(&document_path, &serialized)?;
    Ok((document_path, serialized))
}

pub(super) fn persist_bundled_environment_delete(
    document_path: &Path,
    original_source: &[u8],
    index: usize,
) -> Result<Vec<u8>, SaveError> {
    mutate_existing_document(document_path, original_source, |document| {
        let mapping = document.as_mapping_mut().ok_or_else(|| {
            SaveError::InvalidDocument("the collection document is not a mapping".to_owned())
        })?;
        let config = mapping_child(mapping, "config")?;
        let environments = config
            .get_mut(string_key("environments"))
            .and_then(Value::as_sequence_mut)
            .ok_or_else(|| {
                SaveError::InvalidDocument(
                    "collection config has no environments sequence".to_owned(),
                )
            })?;
        if index >= environments.len() {
            return Err(SaveError::InvalidDocument(format!(
                "environment index {index} is out of bounds"
            )));
        }
        environments.remove(index);
        Ok(())
    })
}

pub(super) fn unbundled_rename_destination(
    persistence: &EnvironmentPersistence,
    original_name: &str,
    new_name: &str,
) -> Option<PathBuf> {
    if persistence.bundled_index.is_some() || original_name == new_name {
        return None;
    }
    let extension = persistence
        .document_path
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or("yml");
    let destination = persistence
        .document_path
        .with_file_name(format!("{new_name}.{extension}"));
    (destination != persistence.document_path).then_some(destination)
}

pub(super) fn persist_unbundled_environment_rename(
    old_path: &Path,
    new_path: &Path,
    original_source: &[u8],
    replacement: &Environment,
) -> Result<(Vec<u8>, PathBuf), SaveError> {
    let _old_lock = SaveLock::acquire(old_path)?;
    let _new_lock = SaveLock::acquire(new_path)?;
    if new_path.exists() {
        return Err(SaveError::ConcurrentModification(new_path.to_owned()));
    }
    let current = fs::read(old_path).map_err(|source| SaveError::Io {
        path: old_path.to_owned(),
        source,
    })?;
    if current != original_source {
        return Err(SaveError::ConcurrentModification(old_path.to_owned()));
    }
    let mut document: Value = serde_yaml_ng::from_slice(original_source).map_err(|error| {
        SaveError::InvalidDocument(format!("retained source cannot be parsed: {error}"))
    })?;
    apply_environment_replace(&mut document, replacement)?;
    let serialized = serde_yaml_ng::to_string(&document)
        .map_err(SaveError::Serialize)?
        .into_bytes();
    write_new_environment_file(new_path, &serialized)?;
    if let Err(error) = remove_unbundled_environment_file(old_path) {
        drop(fs::remove_file(new_path));
        return Err(error);
    }
    Ok((serialized, new_path.to_owned()))
}

pub(super) fn persist_unbundled_environment_delete(
    document_path: &Path,
    original_source: &[u8],
) -> Result<(), SaveError> {
    let _save_lock = SaveLock::acquire(document_path)?;
    let current = fs::read(document_path).map_err(|source| SaveError::Io {
        path: document_path.to_owned(),
        source,
    })?;
    if current != original_source {
        return Err(SaveError::ConcurrentModification(document_path.to_owned()));
    }
    remove_unbundled_environment_file(document_path)
}

pub(super) fn remove_unbundled_environment_file(document_path: &Path) -> Result<(), SaveError> {
    static NEXT_DELETE_ID: AtomicU64 = AtomicU64::new(0);
    let filename = document_path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("environment.yml");
    let tombstone = loop {
        let id = NEXT_DELETE_ID.fetch_add(1, Ordering::Relaxed);
        let candidate = document_path.with_file_name(format!(
            ".{filename}.probe-delete-{}-{id}",
            std::process::id()
        ));
        if !candidate.exists() {
            break candidate;
        }
    };
    fs::rename(document_path, &tombstone).map_err(|source| SaveError::Io {
        path: document_path.to_owned(),
        source,
    })?;
    if let Err(source) = fs::remove_file(&tombstone) {
        drop(fs::rename(&tombstone, document_path));
        return Err(SaveError::Io {
            path: tombstone,
            source,
        });
    }
    Ok(())
}

pub(super) fn write_new_environment_file(path: &Path, contents: &[u8]) -> Result<(), SaveError> {
    match write_new_file(path, contents) {
        Ok(()) => Ok(()),
        Err(NewFileError::AlreadyExists) => Err(SaveError::ConcurrentModification(path.to_owned())),
        Err(NewFileError::Io(source)) => Err(SaveError::Io {
            path: path.to_owned(),
            source,
        }),
    }
}

pub(super) fn environment_document_mut<'a>(
    document: &'a mut Value,
    persistence: &EnvironmentPersistence,
) -> Result<&'a mut Value, SaveError> {
    let Some(index) = persistence.bundled_index else {
        return Ok(document);
    };
    let mapping = document.as_mapping_mut().ok_or_else(|| {
        SaveError::InvalidDocument("the collection document is not a mapping".to_owned())
    })?;
    let config = mapping_child(mapping, "config")?;
    let environments = config
        .get_mut(string_key("environments"))
        .and_then(Value::as_sequence_mut)
        .ok_or_else(|| {
            SaveError::InvalidDocument("collection config has no environments sequence".to_owned())
        })?;
    environments.get_mut(index).ok_or_else(|| {
        SaveError::InvalidDocument(format!("environment index {index} is out of bounds"))
    })
}

pub(super) fn apply_environment_mutation(
    environment: &mut Value,
    mutation: &EnvironmentYamlMutation,
) -> Result<(), SaveError> {
    match mutation {
        EnvironmentYamlMutation::Set { variable } => {
            apply_environment_variable_set(environment, variable)
        }
        EnvironmentYamlMutation::Unset { name } => {
            apply_environment_variable_unset(environment, name)
        }
        EnvironmentYamlMutation::Replace {
            environment: replacement,
        } => apply_environment_replace(environment, replacement),
    }
}

pub(super) fn environment_replacement_with_retained_secrets(
    original: &Environment,
    mut replacement: Environment,
) -> Result<Environment, SaveError> {
    validate_unique_variable_names(&replacement).map_err(SaveError::Environment)?;
    let mut merged = Vec::new();
    let mut seen = BTreeSet::new();
    for variable in &original.variables {
        retain_original_variable(
            variable,
            &replacement.variables,
            &replacement.name,
            &mut merged,
            &mut seen,
        )?;
    }
    merge_replacement_variables(replacement.variables, &mut merged, &mut seen);
    replacement.variables = merged;
    Ok(replacement)
}

fn retain_original_variable(
    variable: &EnvironmentVariable,
    replacement_variables: &[EnvironmentVariable],
    replacement_name: &str,
    merged: &mut Vec<EnvironmentVariable>,
    seen: &mut BTreeSet<String>,
) -> Result<(), SaveError> {
    if let EnvironmentVariable::Secret(secret) = variable {
        let Some(name) = secret.name.as_deref().filter(|name| !name.is_empty()) else {
            merged.push(variable.clone());
            return Ok(());
        };
        if find_replacement_plain(replacement_variables, name).is_some() {
            return Err(SaveError::Environment(
                EnvironmentResolutionError::DuplicateVariable {
                    environment: replacement_name.to_owned(),
                    variable: name.to_owned(),
                },
            ));
        }
        seen.insert(name.to_owned());
        merged.push(variable.clone());
        return Ok(());
    }
    if let EnvironmentVariable::Plain(plain) = variable {
        let Some(name) = plain.name.as_deref().filter(|name| !name.is_empty()) else {
            merged.push(variable.clone());
            return Ok(());
        };
        if let Some(updated) = find_replacement_plain(replacement_variables, name) {
            seen.insert(name.to_owned());
            merged.push(EnvironmentVariable::Plain(updated.clone()));
        }
    }
    Ok(())
}

fn find_replacement_plain<'a>(
    variables: &'a [EnvironmentVariable],
    name: &str,
) -> Option<&'a Variable> {
    variables.iter().find_map(|variable| {
        if let EnvironmentVariable::Plain(plain) = variable
            && plain.name.as_deref() == Some(name)
        {
            return Some(plain);
        }
        None
    })
}

fn merge_replacement_variables(
    variables: Vec<EnvironmentVariable>,
    merged: &mut Vec<EnvironmentVariable>,
    seen: &mut BTreeSet<String>,
) {
    for variable in variables {
        let EnvironmentVariable::Plain(plain) = &variable else {
            continue;
        };
        let Some(name) = plain.name.as_deref().filter(|name| !name.is_empty()) else {
            merged.push(variable);
            continue;
        };
        if seen.insert(name.to_owned()) {
            merged.push(variable);
        }
    }
}

pub(super) fn apply_environment_replace(
    environment: &mut Value,
    replacement: &Environment,
) -> Result<(), SaveError> {
    let mapping = environment_mapping_mut(environment)?;
    mapping.insert(string_key("name"), Value::String(replacement.name.clone()));
    apply_extends_field(mapping, replacement.extends.as_deref());
    let variables = sequence_child(mapping, "variables")?;
    let plain = replacement
        .variables
        .iter()
        .filter_map(|variable| match variable {
            EnvironmentVariable::Plain(variable) => Some(variable),
            _ => None,
        })
        .collect::<Vec<_>>();
    let mut retained = retain_existing_variable_entries(std::mem::take(variables), &plain);
    append_new_variable_entries(&mut retained, &plain);
    *variables = retained;
    Ok(())
}

fn environment_mapping_mut(
    environment: &mut Value,
) -> Result<&mut serde_yaml_ng::Mapping, SaveError> {
    environment.as_mapping_mut().ok_or_else(|| {
        SaveError::InvalidDocument("the environment document is not a mapping".to_owned())
    })
}

fn apply_extends_field(mapping: &mut serde_yaml_ng::Mapping, extends: Option<&str>) {
    if let Some(parent) = extends {
        mapping.insert(string_key("extends"), Value::String(parent.to_owned()));
    } else {
        mapping.remove(string_key("extends"));
    }
}

enum ExistingEntry {
    Retain,
    Update(String),
}

fn retain_existing_variable_entries(entries: Vec<Value>, plain: &[&Variable]) -> Vec<Value> {
    let mut retained = Vec::new();
    for mut entry in entries {
        match classify_existing_entry(&entry) {
            ExistingEntry::Retain => retained.push(entry),
            ExistingEntry::Update(name) => {
                if let Some(variable) = plain
                    .iter()
                    .find(|variable| variable.name.as_deref() == Some(name.as_str()))
                    && let Some(existing) = entry.as_mapping_mut()
                {
                    existing.insert(string_key("disabled"), Value::Bool(variable.disabled));
                    merge_environment_variable_value(existing, variable);
                    retained.push(entry);
                }
            }
        }
    }
    retained
}

fn classify_existing_entry(entry: &Value) -> ExistingEntry {
    let Some(existing) = entry.as_mapping() else {
        return ExistingEntry::Retain;
    };
    if yaml_bool_field(existing, "secret") == Some(true) {
        return ExistingEntry::Retain;
    }
    let Some(name) = yaml_string_field(existing, "name") else {
        return ExistingEntry::Retain;
    };
    ExistingEntry::Update(name.to_owned())
}

fn append_new_variable_entries(retained: &mut Vec<Value>, plain: &[&Variable]) {
    for variable in plain {
        let name = variable.name.as_deref();
        let already_retained = retained.iter().any(|entry| {
            entry
                .as_mapping()
                .is_some_and(|entry| yaml_string_field(entry, "name") == name)
        });
        if !already_retained {
            retained.push(new_environment_variable_value(variable));
        }
    }
}

pub(super) fn apply_environment_variable_set(
    environment: &mut Value,
    variable: &Variable,
) -> Result<(), SaveError> {
    let name = variable.name.as_deref().ok_or_else(|| {
        SaveError::InvalidDocument("updated environment variable has no name".to_owned())
    })?;
    let mapping = environment_mapping_mut(environment)?;
    let variables = sequence_child(mapping, "variables")?;
    if let Some(existing) = variables.iter_mut().find_map(|entry| {
        let mapping = entry.as_mapping_mut()?;
        (yaml_string_field(mapping, "name") == Some(name)).then_some(mapping)
    }) {
        if yaml_bool_field(existing, "secret") == Some(true) {
            return Err(SaveError::InvalidDocument(format!(
                "cannot overwrite secret variable '{name}'"
            )));
        }
        existing.insert(string_key("disabled"), Value::Bool(variable.disabled));
        merge_environment_variable_value(existing, variable);
        return Ok(());
    }
    variables.push(new_environment_variable_value(variable));
    Ok(())
}

pub(super) fn apply_environment_variable_unset(
    environment: &mut Value,
    name: &str,
) -> Result<(), SaveError> {
    let mapping = environment_mapping_mut(environment)?;
    let variables = sequence_child(mapping, "variables")?;
    let Some(index) = variables.iter().position(|entry| {
        entry
            .as_mapping()
            .is_some_and(|mapping| yaml_string_field(mapping, "name") == Some(name))
    }) else {
        return Err(SaveError::InvalidDocument(format!(
            "variable '{name}' is missing from the retained environment document"
        )));
    };
    let masked = variables
        .get(index)
        .and_then(Value::as_mapping)
        .is_some_and(|mapping| yaml_bool_field(mapping, "secret") == Some(true));
    if masked {
        return Err(SaveError::InvalidDocument(format!(
            "cannot unset secret variable '{name}'"
        )));
    }
    variables.remove(index);
    Ok(())
}

pub(super) fn merge_environment_variable_value(
    existing: &mut serde_yaml_ng::Mapping,
    variable: &Variable,
) {
    match (&variable.value, existing.get_mut(string_key("value"))) {
        (Some(VariableValueSet::Variants(variants)), Some(Value::Sequence(existing_variants))) => {
            merge_variable_variants(existing_variants, variants);
        }
        (Some(value), Some(existing_value)) => {
            merge_yaml_variable_value(existing_value, value);
        }
        (Some(value), None) => {
            existing.insert(string_key("value"), variable_value_set_yaml(value));
        }
        (None, _) => {
            existing.remove(string_key("value"));
        }
    }
}

pub(super) fn merge_variable_variants(existing: &mut [Value], variants: &[VariableValueVariant]) {
    for (index, variant) in variants.iter().enumerate() {
        let Some(existing) = existing.get_mut(index).and_then(Value::as_mapping_mut) else {
            continue;
        };
        existing.insert(string_key("selected"), Value::Bool(variant.selected));
        match existing.get_mut(string_key("value")) {
            Some(existing_value) => {
                merge_yaml_variable_value(
                    existing_value,
                    &VariableValueSet::Single(variant.value.clone()),
                );
            }
            None => {
                existing.insert(string_key("value"), variable_value_yaml(&variant.value));
            }
        }
    }
}

pub(super) fn merge_yaml_variable_value(existing: &mut Value, value: &VariableValueSet) {
    if let Value::Mapping(mapping) = existing {
        match value {
            VariableValueSet::Single(VariableValue::Typed { data, .. })
            | VariableValueSet::Single(VariableValue::String(data))
                if mapping.contains_key(string_key("data")) =>
            {
                mapping.insert(string_key("data"), Value::String(data.clone()));
                return;
            }
            _ => {}
        }
    }
    *existing = variable_value_set_yaml(value);
}

pub(super) fn new_environment_variable_value(variable: &Variable) -> Value {
    let mut mapping = serde_yaml_ng::Mapping::new();
    if let Some(name) = &variable.name {
        mapping.insert(string_key("name"), Value::String(name.clone()));
    }
    if let Some(value) = &variable.value {
        mapping.insert(string_key("value"), variable_value_set_yaml(value));
    }
    if variable.disabled {
        mapping.insert(string_key("disabled"), Value::Bool(true));
    }
    Value::Mapping(mapping)
}

pub(super) fn variable_value_set_yaml(value: &VariableValueSet) -> Value {
    match value {
        VariableValueSet::Single(value) => variable_value_yaml(value),
        VariableValueSet::Variants(variants) => Value::Sequence(
            variants
                .iter()
                .map(|variant| {
                    map([
                        ("title", Value::String(variant.title.clone())),
                        ("selected", Value::Bool(variant.selected)),
                        ("value", variable_value_yaml(&variant.value)),
                    ])
                })
                .collect(),
        ),
        _ => Value::Null,
    }
}

pub(super) fn variable_value_yaml(value: &VariableValue) -> Value {
    match value {
        VariableValue::String(value) => Value::String(value.clone()),
        VariableValue::Typed { kind, data } => map([
            ("type", Value::String(kind.as_str().to_owned())),
            ("data", Value::String(data.clone())),
        ]),
        _ => Value::Null,
    }
}

pub(super) fn sequence_child<'a>(
    parent: &'a mut serde_yaml_ng::Mapping,
    name: &str,
) -> Result<&'a mut Vec<Value>, SaveError> {
    let key = string_key(name);
    if !parent.contains_key(&key) {
        parent.insert(key.clone(), Value::Sequence(Vec::new()));
    }
    parent
        .get_mut(&key)
        .and_then(Value::as_sequence_mut)
        .ok_or_else(|| SaveError::InvalidDocument(format!("'{name}' is not a sequence")))
}

pub(super) fn yaml_string_field<'a>(
    mapping: &'a serde_yaml_ng::Mapping,
    name: &str,
) -> Option<&'a str> {
    mapping.get(string_key(name)).and_then(Value::as_str)
}

pub(super) fn yaml_bool_field(mapping: &serde_yaml_ng::Mapping, name: &str) -> Option<bool> {
    mapping.get(string_key(name)).and_then(Value::as_bool)
}

#[cfg(test)]
mod tests {
    use super::*;
    use probe_core::{SecretVariable, VariableValueType};

    fn plain_var(name: Option<&str>, value: Option<&str>) -> EnvironmentVariable {
        EnvironmentVariable::Plain(Variable {
            name: name.map(str::to_owned),
            value: value.map(|v| VariableValueSet::Single(VariableValue::String(v.to_owned()))),
            disabled: false,
        })
    }

    fn secret_var(name: Option<&str>) -> EnvironmentVariable {
        EnvironmentVariable::Secret(SecretVariable {
            name: name.map(str::to_owned),
            value_type: Some(VariableValueType::String),
            disabled: true,
        })
    }

    #[test]
    fn variable_value_set_yaml_covers_single_typed_and_variants() {
        let single = variable_value_set_yaml(&VariableValueSet::Single(VariableValue::String(
            "v".to_owned(),
        )));
        assert_eq!(single.as_str(), Some("v"));
        let typed = variable_value_set_yaml(&VariableValueSet::Single(VariableValue::Typed {
            kind: VariableValueType::Number,
            data: "7".to_owned(),
        }));
        assert_eq!(typed.get("data").and_then(Value::as_str), Some("7"));
        let variants =
            variable_value_set_yaml(&VariableValueSet::Variants(vec![VariableValueVariant {
                title: "a".to_owned(),
                selected: true,
                value: VariableValue::String("1".to_owned()),
            }]));
        assert!(variants.is_sequence());
        let variable = Variable {
            name: Some("x".to_owned()),
            value: Some(VariableValueSet::Single(VariableValue::String(
                "1".to_owned(),
            ))),
            disabled: true,
        };
        let rendered = new_environment_variable_value(&variable);
        assert_eq!(
            rendered.get("disabled").and_then(Value::as_bool),
            Some(true)
        );
        let unnamed = Variable {
            name: None,
            value: None,
            disabled: false,
        };
        assert!(new_environment_variable_value(&unnamed).is_mapping());
    }

    #[test]
    fn environment_replacement_retains_secrets_and_rejects_collision() {
        let original = Environment {
            name: "dev".to_owned(),
            color: None,
            extends: None,
            dot_env_file_path: None,
            variables: vec![
                secret_var(Some("tok")),
                secret_var(None),
                plain_var(None, None),
                plain_var(Some("drop"), None),
                plain_var(Some("keep"), Some("old")),
            ],
        };
        let replacement = Environment {
            name: "dev".to_owned(),
            color: None,
            extends: None,
            dot_env_file_path: None,
            variables: vec![
                plain_var(Some("keep"), Some("new")),
                plain_var(None, None),
                plain_var(Some("added"), None),
            ],
        };
        let merged = environment_replacement_with_retained_secrets(&original, replacement).unwrap();
        assert_eq!(merged.variables.len(), 6);
        let conflict = Environment {
            name: "dev".to_owned(),
            color: None,
            extends: None,
            dot_env_file_path: None,
            variables: vec![plain_var(Some("tok"), None)],
        };
        assert!(environment_replacement_with_retained_secrets(&original, conflict).is_err());
    }

    fn replacement_env() -> Environment {
        Environment {
            name: "new".to_owned(),
            color: None,
            extends: Some("base".to_owned()),
            dot_env_file_path: None,
            variables: vec![
                EnvironmentVariable::Plain(Variable {
                    name: Some("host".to_owned()),
                    value: Some(VariableValueSet::Single(VariableValue::Typed {
                        kind: VariableValueType::String,
                        data: "new".to_owned(),
                    })),
                    disabled: true,
                }),
                EnvironmentVariable::Plain(Variable {
                    name: Some("added".to_owned()),
                    value: None,
                    disabled: false,
                }),
            ],
        }
    }

    #[test]
    fn apply_environment_replace_updates_known_and_retains_unknown_entries() {
        let mut document = map([("name", Value::String("old".to_owned()))]);
        let replacement = replacement_env();
        let doc_map = document.as_mapping_mut().unwrap();
        doc_map.insert(
            string_key("variables"),
            Value::Sequence(vec![
                map([
                    ("name", Value::String("host".to_owned())),
                    ("data", Value::String("old".to_owned())),
                ]),
                map([
                    ("name", Value::String("token".to_owned())),
                    ("secret", Value::Bool(true)),
                ]),
                Value::String("opaque".to_owned()),
            ]),
        );
        apply_environment_replace(&mut document, &replacement).unwrap();
        let text = serde_yaml_ng::to_string(&document).unwrap();
        assert!(text.contains("new"));
        assert!(text.contains("token"));
        assert!(text.contains("opaque"));
        assert_eq!(
            document.get("extends").and_then(Value::as_str),
            Some("base")
        );
        let mut no_parent = replacement.clone();
        no_parent.extends = None;
        apply_environment_replace(&mut document, &no_parent).unwrap();
        assert!(document.get("extends").is_none());
        let mut invalid = Value::String("not-a-map".to_owned());
        assert!(apply_environment_replace(&mut invalid, &replacement).is_err());
    }

    fn variables_document() -> Value {
        map([(
            "variables",
            Value::Sequence(vec![
                map([
                    ("name", Value::String("host".to_owned())),
                    ("value", Value::String("old".to_owned())),
                ]),
                map([
                    ("name", Value::String("token".to_owned())),
                    ("secret", Value::Bool(true)),
                ]),
            ]),
        )])
    }

    #[test]
    fn apply_environment_variable_set_handles_errors_and_updates() {
        let mut document = variables_document();
        let updated = Variable {
            name: Some("host".to_owned()),
            value: Some(VariableValueSet::Single(VariableValue::String(
                "new".to_owned(),
            ))),
            disabled: true,
        };
        apply_environment_variable_set(&mut document, &updated).unwrap();
        let missing_name = Variable {
            name: None,
            value: None,
            disabled: false,
        };
        assert!(apply_environment_variable_set(&mut document, &missing_name).is_err());
        let secret = Variable {
            name: Some("token".to_owned()),
            value: None,
            disabled: false,
        };
        assert!(apply_environment_variable_set(&mut document, &secret).is_err());
        let added = Variable {
            name: Some("extra".to_owned()),
            value: None,
            disabled: false,
        };
        apply_environment_variable_set(&mut document, &added).unwrap();
        assert!(document.get("variables").is_some());
        let mut invalid = Value::String("not-a-map".to_owned());
        assert!(apply_environment_variable_set(&mut invalid, &updated).is_err());
    }

    #[test]
    fn apply_environment_variable_unset_handles_errors_and_updates() {
        let mut document = variables_document();
        apply_environment_variable_unset(&mut document, "host").unwrap();
        assert!(apply_environment_variable_unset(&mut document, "missing").is_err());
        assert!(apply_environment_variable_unset(&mut document, "token").is_err());
        let mut invalid = Value::String("not-a-map".to_owned());
        assert!(apply_environment_variable_unset(&mut invalid, "x").is_err());
        let mut not_sequence = map([("variables", Value::String("bad".to_owned()))]);
        assert!(apply_environment_variable_unset(&mut not_sequence, "x").is_err());
    }

    #[test]
    fn merge_helpers_cover_typed_string_and_scalar_values() {
        let mut existing = map([
            ("data", Value::String("old".to_owned())),
            ("note", Value::Bool(true)),
        ]);
        merge_yaml_variable_value(
            &mut existing,
            &VariableValueSet::Single(VariableValue::Typed {
                kind: VariableValueType::String,
                data: "typed".to_owned(),
            }),
        );
        assert_eq!(existing.get("data").and_then(Value::as_str), Some("typed"));
        merge_yaml_variable_value(
            &mut existing,
            &VariableValueSet::Single(VariableValue::String("plain".to_owned())),
        );
        assert_eq!(existing.get("data").and_then(Value::as_str), Some("plain"));
        let mut scalar = Value::String("old".to_owned());
        merge_yaml_variable_value(
            &mut scalar,
            &VariableValueSet::Single(VariableValue::String("new".to_owned())),
        );
        assert_eq!(scalar.as_str(), Some("new"));
    }

    #[test]
    fn merge_helpers_cover_missing_variable_entries() {
        let mut existing_map = serde_yaml_ng::Mapping::new();
        existing_map.insert(string_key("value"), Value::String("old".to_owned()));
        merge_environment_variable_value(
            &mut existing_map,
            &Variable {
                name: Some("x".to_owned()),
                value: None,
                disabled: false,
            },
        );
        assert!(existing_map.get("value").is_none());
        merge_environment_variable_value(
            &mut existing_map,
            &Variable {
                name: Some("x".to_owned()),
                value: Some(VariableValueSet::Single(VariableValue::String(
                    "new".to_owned(),
                ))),
                disabled: false,
            },
        );
        assert!(existing_map.get("value").is_some());
        let mut no_value = serde_yaml_ng::Mapping::new();
        no_value.insert(string_key("name"), Value::String("x".to_owned()));
        merge_environment_variable_value(
            &mut no_value,
            &Variable {
                name: Some("x".to_owned()),
                value: Some(VariableValueSet::Variants(vec![VariableValueVariant {
                    title: "t".to_owned(),
                    selected: true,
                    value: VariableValue::String("v".to_owned()),
                }])),
                disabled: false,
            },
        );
    }

    #[test]
    fn merge_yaml_variable_value_replaces_mapping_without_data_key() {
        let mut existing = map([("note", Value::Bool(true))]);
        merge_yaml_variable_value(
            &mut existing,
            &VariableValueSet::Single(VariableValue::String("new".to_owned())),
        );
        assert_eq!(existing.as_str(), Some("new"));
    }

    #[test]
    fn merge_helpers_cover_variant_entries() {
        let mut variants = vec![
            map([("selected", Value::Bool(false))]),
            Value::String("ignored".to_owned()),
        ];
        merge_variable_variants(
            &mut variants,
            &[VariableValueVariant {
                title: "t".to_owned(),
                selected: true,
                value: VariableValue::String("v".to_owned()),
            }],
        );
        assert!(variants.first().unwrap().get("value").is_some());
    }

    #[test]
    fn environment_document_mut_handles_bundled_and_unbundled_indexes() {
        let unbundled = EnvironmentPersistence {
            document_path: PathBuf::from("x.yml"),
            bundled_index: None,
        };
        let mut document = map([("name", Value::String("dev".to_owned()))]);
        assert!(environment_document_mut(&mut document, &unbundled).is_ok());
        let bundled = EnvironmentPersistence {
            document_path: PathBuf::from("x.yml"),
            bundled_index: Some(0),
        };
        let mut root = serde_yaml_ng::Mapping::new();
        root.insert(
            string_key("config"),
            map([(
                "environments",
                Value::Sequence(vec![map([("name", Value::String("dev".to_owned()))])]),
            )]),
        );
        let mut root_value = Value::Mapping(root);
        assert!(environment_document_mut(&mut root_value, &bundled).is_ok());
        let missing = EnvironmentPersistence {
            document_path: PathBuf::from("x.yml"),
            bundled_index: Some(3),
        };
        assert!(environment_document_mut(&mut root_value, &missing).is_err());
        let mut missing_config = map([]);
        assert!(environment_document_mut(&mut missing_config, &bundled).is_err());
    }

    #[test]
    fn write_and_rename_helpers_cover_edge_cases() {
        let root = std::env::temp_dir().join(format!(
            "probe-env-write-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |duration| duration.as_nanos())
        ));
        fs::create_dir_all(&root).unwrap();
        let path = root.join("env.yml");
        write_new_environment_file(&path, b"name: test\n").unwrap();
        assert!(matches!(
            write_new_environment_file(&path, b"x"),
            Err(SaveError::ConcurrentModification(_))
        ));
        let blocker = root.join("blocker");
        fs::write(&blocker, b"x").unwrap();
        assert!(matches!(
            write_new_environment_file(&blocker.join("child.yml"), b"x"),
            Err(SaveError::Io { .. })
        ));
        let unbundled = EnvironmentPersistence {
            document_path: PathBuf::from("x.yml"),
            bundled_index: None,
        };
        let bundled = EnvironmentPersistence {
            document_path: PathBuf::from("x.yml"),
            bundled_index: Some(0),
        };
        assert!(unbundled_rename_destination(&unbundled, "dev", "dev").is_none());
        let renamed = unbundled_rename_destination(&unbundled, "dev", "staging");
        assert_eq!(renamed, Some(PathBuf::from("staging.yml")));
        assert!(unbundled_rename_destination(&bundled, "dev", "staging").is_none());
        fs::remove_dir_all(&root).unwrap();
    }
}

#[cfg(test)]
mod persistence_tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn plain_var(name: Option<&str>, value: Option<&str>) -> EnvironmentVariable {
        EnvironmentVariable::Plain(Variable {
            name: name.map(str::to_owned),
            value: value.map(|v| VariableValueSet::Single(VariableValue::String(v.to_owned()))),
            disabled: false,
        })
    }

    fn secret_var(name: Option<&str>) -> EnvironmentVariable {
        EnvironmentVariable::Secret(probe_core::SecretVariable {
            name: name.map(str::to_owned),
            value_type: Some(probe_core::VariableValueType::String),
            disabled: true,
        })
    }

    struct TestFile(PathBuf);

    impl TestFile {
        fn new(name: &str) -> Self {
            let stamp = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos();
            Self(std::env::temp_dir().join(format!(
                "probe-env-persist-{}-{stamp}-{name}",
                std::process::id()
            )))
        }
    }

    impl Drop for TestFile {
        fn drop(&mut self) {
            if self.0.is_dir() {
                drop(fs::remove_dir_all(&self.0));
            } else {
                drop(fs::remove_file(&self.0));
            }
        }
    }

    fn sample_environment() -> Environment {
        Environment {
            name: "added".to_owned(),
            color: None,
            extends: None,
            dot_env_file_path: None,
            variables: Vec::new(),
        }
    }

    fn write_and_call(
        contents: &str,
        call: impl FnOnce(&Path, &[u8]) -> Result<Vec<u8>, SaveError>,
    ) -> Result<Vec<u8>, SaveError> {
        let file = TestFile::new("document.yml");
        fs::write(&file.0, contents).map_err(|source| SaveError::Io {
            path: file.0.clone(),
            source,
        })?;
        call(&file.0, contents.as_bytes())
    }

    #[test]
    fn bundled_environment_create_reports_invalid_documents() {
        let environment = sample_environment();
        let scalar = write_and_call("just-a-scalar\n", |path, source| {
            persist_bundled_environment_create(path, source, &environment)
        });
        assert!(matches!(scalar, Err(SaveError::InvalidDocument(_))));
        let bad_config = write_and_call("config: not-a-map\n", |path, source| {
            persist_bundled_environment_create(path, source, &environment)
        });
        assert!(matches!(bad_config, Err(SaveError::InvalidDocument(_))));
        let created = write_and_call("config: {}\n", |path, source| {
            persist_bundled_environment_create(path, source, &environment)
        });
        assert!(created.is_ok());
    }

    #[test]
    fn unbundled_environment_create_reports_io_and_existing_documents() {
        let root = TestFile::new("env-root");
        fs::create_dir_all(&root.0).unwrap();
        let (path, bytes) =
            persist_unbundled_environment_create(&root.0, &sample_environment()).unwrap();
        assert!(path.is_file());
        assert!(!bytes.is_empty());
        let existing =
            persist_unbundled_environment_create(&root.0, &sample_environment()).unwrap_err();
        assert!(matches!(existing, SaveError::ConcurrentModification(_)));
        let blocker = root.0.join("blocker");
        fs::write(&blocker, b"file").unwrap();
        let io_error =
            persist_unbundled_environment_create(&blocker, &sample_environment()).unwrap_err();
        assert!(matches!(io_error, SaveError::Io { .. }));
    }

    #[test]
    fn bundled_environment_delete_reports_shape_and_index_errors() {
        let scalar = write_and_call("just-a-scalar\n", |path, source| {
            persist_bundled_environment_delete(path, source, 0)
        });
        assert!(matches!(scalar, Err(SaveError::InvalidDocument(_))));
        let bad_config = write_and_call("config: not-a-map\n", |path, source| {
            persist_bundled_environment_delete(path, source, 0)
        });
        assert!(matches!(bad_config, Err(SaveError::InvalidDocument(_))));
        let missing_sequence = write_and_call("config: {}\n", |path, source| {
            persist_bundled_environment_delete(path, source, 0)
        });
        assert!(matches!(
            missing_sequence,
            Err(SaveError::InvalidDocument(_))
        ));
        let out_of_bounds = write_and_call("config: { environments: [] }\n", |path, source| {
            persist_bundled_environment_delete(path, source, 1)
        });
        assert!(matches!(out_of_bounds, Err(SaveError::InvalidDocument(_))));
        let deleted = write_and_call(
            "config: { environments: [ { name: one } ] }\n",
            |path, source| persist_bundled_environment_delete(path, source, 0),
        );
        assert!(deleted.is_ok());
    }

    #[test]
    fn unbundled_environment_rename_reports_conflicts() {
        let directory = TestFile::new("env-rename");
        fs::create_dir_all(&directory.0).unwrap();
        let missing_old = directory.0.join("missing.yml");
        let new_path = directory.0.join("new.yml");
        let environment = sample_environment();
        let error = persist_unbundled_environment_rename(
            &missing_old,
            &new_path,
            b"name: old\n",
            &environment,
        )
        .unwrap_err();
        assert!(matches!(error, SaveError::Io { .. }));
        let old_path = directory.0.join("old.yml");
        fs::write(&old_path, b"name: old\n").unwrap();
        let conflict = persist_unbundled_environment_rename(
            &old_path,
            &new_path,
            b"name: different\n",
            &environment,
        )
        .unwrap_err();
        assert!(matches!(conflict, SaveError::ConcurrentModification(_)));
        fs::write(&old_path, b"[").unwrap();
        let invalid =
            persist_unbundled_environment_rename(&old_path, &new_path, b"[", &environment)
                .unwrap_err();
        assert!(matches!(invalid, SaveError::InvalidDocument(_)));
        fs::write(&old_path, b"name: old\n").unwrap();
        let renamed = persist_unbundled_environment_rename(
            &old_path,
            &new_path,
            b"name: old\n",
            &environment,
        )
        .unwrap();
        assert!(!renamed.0.is_empty());
        assert!(!old_path.exists());
    }

    #[test]
    fn unbundled_environment_delete_reports_conflicts() {
        let directory = TestFile::new("env-delete-conflict");
        fs::create_dir_all(&directory.0).unwrap();
        let delete_old = directory.0.join("delete.yml");
        let missing_delete = persist_unbundled_environment_delete(&delete_old, b"x").unwrap_err();
        assert!(matches!(missing_delete, SaveError::Io { .. }));
        fs::write(&delete_old, b"name: delete\n").unwrap();
        let stale = persist_unbundled_environment_delete(&delete_old, b"different").unwrap_err();
        assert!(matches!(stale, SaveError::ConcurrentModification(_)));
        persist_unbundled_environment_delete(&delete_old, b"name: delete\n").unwrap();
        assert!(!delete_old.exists());
    }

    #[test]
    fn remove_environment_file_handles_missing_and_directory_targets() {
        let directory = TestFile::new("env-remove");
        fs::create_dir_all(&directory.0).unwrap();
        let missing = directory.0.join("missing.yml");
        assert!(matches!(
            remove_unbundled_environment_file(&missing),
            Err(SaveError::Io { .. })
        ));
        let folder = directory.0.join("folder.yml");
        fs::create_dir(&folder).unwrap();
        assert!(matches!(
            remove_unbundled_environment_file(&folder),
            Err(SaveError::Io { .. })
        ));
        assert!(folder.is_dir());
        let file = directory.0.join("file.yml");
        fs::write(&file, b"name: x\n").unwrap();
        remove_unbundled_environment_file(&file).unwrap();
        assert!(!file.exists());
    }

    #[test]
    fn environment_document_mut_reports_scalar_and_missing_config() {
        let bundled = EnvironmentPersistence {
            document_path: PathBuf::from("x.yml"),
            bundled_index: Some(0),
        };
        let mut scalar = Value::String("scalar".to_owned());
        assert!(environment_document_mut(&mut scalar, &bundled).is_err());
        let mut no_envs: Value = serde_yaml_ng::from_str("config: {}\n").unwrap();
        assert!(environment_document_mut(&mut no_envs, &bundled).is_err());
    }

    #[test]
    fn environment_replacement_keeps_opaque_secret_and_unnamed_entries() {
        let original = Environment {
            name: "dev".to_owned(),
            color: None,
            extends: None,
            dot_env_file_path: None,
            variables: vec![plain_var(Some("keep"), Some("old"))],
        };
        let replacement = Environment {
            name: "dev".to_owned(),
            color: None,
            extends: None,
            dot_env_file_path: None,
            variables: vec![
                secret_var(Some("tok")),
                plain_var(Some("keep"), Some("new")),
            ],
        };
        let merged = environment_replacement_with_retained_secrets(&original, replacement).unwrap();
        assert_eq!(merged.variables.len(), 1);
        let mut document: Value =
            serde_yaml_ng::from_str("variables:\n  - secret: true\n  - name: keep\n  - opaque\n")
                .unwrap();
        assert!(apply_environment_replace(&mut document, &merged).is_ok());
    }
}
