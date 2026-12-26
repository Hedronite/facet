use std::{
    collections::{BTreeMap, BTreeSet},
    error::Error,
    fmt,
};

use zeroize::Zeroizing;

use crate::{Environment, EnvironmentVariable, Variable, VariableValue, VariableValueSet};

/// An environment selected and resolved entirely in memory.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ResolvedEnvironment {
    name: String,
    variables: BTreeMap<String, String>,
    secrets_without_values: BTreeSet<String>,
}

impl ResolvedEnvironment {
    /// Returns the selected environment name, or an empty string when only runtime
    /// overrides were resolved.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Returns all resolved, non-secret variables in deterministic name order.
    #[must_use]
    pub const fn variables(&self) -> &BTreeMap<String, String> {
        &self.variables
    }

    /// Returns secret variable names that have no runtime value.
    #[must_use]
    pub const fn secrets_without_values(&self) -> &BTreeSet<String> {
        &self.secrets_without_values
    }

    /// Looks up a resolved variable.
    #[must_use]
    pub fn variable(&self, name: &str) -> Option<&str> {
        self.variables.get(name).map(String::as_str)
    }

    /// Interpolates `{{variable}}` references in a request value.
    ///
    /// References with no usable plain-variable value are preserved literally so
    /// callers can intentionally send template syntax. Unavailable secrets still
    /// produce an error rather than being sent in place of their value.
    ///
    /// # Errors
    ///
    /// Returns an [`EnvironmentResolutionError`] if a referenced secret is unavailable or
    /// interpolation syntax is malformed.
    pub fn interpolate(&self, input: &str) -> Result<String, EnvironmentResolutionError> {
        interpolate(input, |name| {
            if self.secrets_without_values.contains(name) {
                Err(EnvironmentResolutionError::SecretVariableUnavailable(
                    name.to_owned(),
                ))
            } else {
                Ok(self.variables.get(name).cloned())
            }
        })
    }

    /// Interpolates `{{variable}}` references and rejects any unavailable value.
    ///
    /// # Errors
    ///
    /// Returns an [`EnvironmentResolutionError`] if a referenced variable is missing,
    /// a referenced secret is unavailable, or interpolation syntax is malformed.
    pub fn interpolate_strict(&self, input: &str) -> Result<String, EnvironmentResolutionError> {
        interpolate(input, |name| {
            if self.secrets_without_values.contains(name) {
                Err(EnvironmentResolutionError::SecretVariableUnavailable(
                    name.to_owned(),
                ))
            } else {
                self.variables
                    .get(name)
                    .cloned()
                    .map(Some)
                    .ok_or_else(|| EnvironmentResolutionError::MissingVariable(name.to_owned()))
            }
        })
    }
}

/// A deterministic environment-selection or interpolation failure.
#[non_exhaustive]
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum EnvironmentResolutionError {
    /// The selected environment does not exist.
    EnvironmentNotFound(String),
    /// Two environment documents use the same name.
    DuplicateEnvironment(String),
    /// An environment extends a parent that does not exist.
    ParentEnvironmentNotFound {
        /// Child environment name.
        environment: String,
        /// Missing parent environment name.
        parent: String,
    },
    /// Environment inheritance contains a cycle.
    EnvironmentInheritanceCycle(Vec<String>),
    /// A referenced variable is absent, disabled, or has no value.
    MissingVariable(String),
    /// A referenced secret has no runtime value provider.
    SecretVariableUnavailable(String),
    /// A variable value has no selected variant.
    NoSelectedVariant {
        /// Environment containing the variable.
        environment: String,
        /// Variable name.
        variable: String,
    },
    /// A variable value has more than one selected variant.
    MultipleSelectedVariants {
        /// Environment containing the variable.
        environment: String,
        /// Variable name.
        variable: String,
    },
    /// Variable values refer to each other cyclically.
    VariableInterpolationCycle(Vec<String>),
    /// An interpolation starts with `{{` but has no valid closing expression.
    MalformedInterpolation,
    /// An environment name is empty or otherwise unusable for creation.
    InvalidEnvironmentName,
    /// A variable name is empty or otherwise unusable for set/unset.
    InvalidVariableName,
    /// The named environment has no entry for this variable.
    VariableNotFound {
        /// Environment that was asked to unset the variable.
        environment: String,
        /// Variable name.
        variable: String,
    },
    /// Two variables in the same environment share a name, including across plain and secret kinds.
    DuplicateVariable {
        /// Environment containing the colliding names.
        environment: String,
        /// Variable name that appears more than once.
        variable: String,
    },
    /// The environment is used as another environment's parent.
    EnvironmentInUse(String),
}

/// A plain environment variable as it appears after inheritance, together with its source.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EffectiveEnvironmentVariable {
    /// Plain variable definition that currently wins for this name.
    pub variable: Variable,
    /// Environment that defines this effective value.
    pub defined_in: String,
    /// Index in the selected environment's variable list when this entry is local.
    pub direct_index: Option<usize>,
}

/// Validates environment identity and inheritance independently of variable use.
///
/// This is suitable for workspace validation because it does not require selecting an
/// environment or resolving variables that a request may never reference.
///
/// # Errors
///
/// Returns an [`EnvironmentResolutionError`] if duplicate environment names exist,
/// a declared parent environment is missing, or inheritance forms a cycle.
pub fn validate_environments(
    environments: &[Environment],
) -> Result<(), EnvironmentResolutionError> {
    EnvironmentIndex::new(environments).map(|_| ())
}

struct EnvironmentIndex<'a> {
    by_name: BTreeMap<&'a str, &'a Environment>,
}

impl<'a> EnvironmentIndex<'a> {
    fn new(environments: &'a [Environment]) -> Result<Self, EnvironmentResolutionError> {
        let mut by_name = BTreeMap::new();
        for environment in environments {
            if by_name
                .insert(environment.name.as_str(), environment)
                .is_some()
            {
                return Err(EnvironmentResolutionError::DuplicateEnvironment(
                    environment.name.clone(),
                ));
            }
        }

        let mut validated = BTreeSet::new();
        for environment in environments {
            validate_environment_inheritance(
                &environment.name,
                &by_name,
                &mut Vec::new(),
                &mut validated,
            )?;
        }
        Ok(Self { by_name })
    }

    fn get(&self, name: &str) -> Option<&'a Environment> {
        self.by_name.get(name).copied()
    }

    fn inheritance_chain(
        &self,
        selected: &str,
    ) -> Result<Vec<&'a Environment>, EnvironmentResolutionError> {
        let mut environment = self
            .get(selected)
            .ok_or_else(|| EnvironmentResolutionError::EnvironmentNotFound(selected.to_owned()))?;
        let mut chain = Vec::new();
        loop {
            chain.push(environment);
            let Some(parent) = environment.extends.as_deref() else {
                break;
            };
            environment = self.get(parent).ok_or_else(|| {
                EnvironmentResolutionError::ParentEnvironmentNotFound {
                    environment: environment.name.clone(),
                    parent: parent.to_owned(),
                }
            })?;
        }
        chain.reverse();
        Ok(chain)
    }
}

fn validate_environment_inheritance<'a>(
    name: &'a str,
    environments: &BTreeMap<&'a str, &'a Environment>,
    stack: &mut Vec<String>,
    validated: &mut BTreeSet<String>,
) -> Result<(), EnvironmentResolutionError> {
    if validated.contains(name) {
        return Ok(());
    }
    if let Some(position) = stack.iter().position(|item| item == name) {
        let mut cycle = stack.get(position..).unwrap_or_default().to_vec();
        cycle.push(name.to_owned());
        return Err(EnvironmentResolutionError::EnvironmentInheritanceCycle(
            cycle,
        ));
    }

    let Some(environment) = environments.get(name) else {
        return Err(EnvironmentResolutionError::EnvironmentNotFound(
            name.to_owned(),
        ));
    };
    stack.push(name.to_owned());
    if let Some(parent) = environment.extends.as_deref() {
        if !environments.contains_key(parent) {
            return Err(EnvironmentResolutionError::ParentEnvironmentNotFound {
                environment: environment.name.clone(),
                parent: parent.to_owned(),
            });
        }
        validate_environment_inheritance(parent, environments, stack, validated)?;
    }
    stack.pop();
    validated.insert(name.to_owned());
    Ok(())
}

impl fmt::Display for EnvironmentResolutionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(message) = self.static_message() {
            return f.write_str(message);
        }
        if let Some(handled) = self.fmt_environment_error(f)? {
            return Ok(handled);
        }
        if let Some(handled) = self.fmt_variable_or_usage_error(f)? {
            return Ok(handled);
        }
        self.fmt_scoped_variable_error(f)
    }
}

impl EnvironmentResolutionError {
    const fn static_message(&self) -> Option<&'static str> {
        match self {
            Self::MalformedInterpolation => Some("malformed variable interpolation"),
            Self::InvalidEnvironmentName => Some("environment name must not be empty"),
            Self::InvalidVariableName => Some("variable name must not be empty"),
            _ => None,
        }
    }

    fn fmt_environment_error(&self, f: &mut fmt::Formatter<'_>) -> Result<Option<()>, fmt::Error> {
        match self {
            Self::EnvironmentNotFound(n) => write!(f, "environment not found: {n}").map(Some),
            Self::DuplicateEnvironment(n) => {
                write!(f, "environment name is duplicated: {n}").map(Some)
            }
            Self::ParentEnvironmentNotFound {
                environment: e,
                parent: p,
            } => write!(f, "environment '{e}' extends missing environment '{p}'").map(Some),
            Self::EnvironmentInheritanceCycle(names) => {
                write!(f, "environment inheritance cycle: {}", names.join(" -> ")).map(Some)
            }
            _ => Ok(None),
        }
    }

    fn fmt_variable_or_usage_error(
        &self,
        f: &mut fmt::Formatter<'_>,
    ) -> Result<Option<()>, fmt::Error> {
        match self {
            Self::EnvironmentInUse(n) => {
                write!(f, "environment '{n}' is extended by another environment").map(Some)
            }
            Self::MissingVariable(n) => write!(f, "variable not found: {n}").map(Some),
            Self::SecretVariableUnavailable(n) => {
                write!(f, "secret variable has no runtime value: {n}").map(Some)
            }
            Self::VariableInterpolationCycle(names) => {
                write!(f, "variable interpolation cycle: {}", names.join(" -> ")).map(Some)
            }
            _ => Ok(None),
        }
    }

    fn fmt_scoped_variable_error(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoSelectedVariant {
                environment: e,
                variable: v,
            } => {
                write!(
                    f,
                    "variable '{v}' in environment '{e}' has no selected variant"
                )
            }
            Self::MultipleSelectedVariants {
                environment: e,
                variable: v,
            } => {
                write!(
                    f,
                    "variable '{v}' in environment '{e}' has multiple selected variants"
                )
            }
            Self::VariableNotFound {
                environment: e,
                variable: v,
            } => {
                write!(f, "variable '{v}' is not defined on environment '{e}'")
            }
            Self::DuplicateVariable {
                environment: e,
                variable: v,
            } => {
                write!(f, "environment '{e}' has duplicate variable '{v}'")
            }
            _ => Ok(()),
        }
    }
}

impl Error for EnvironmentResolutionError {}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum RawVariable {
    Value(Zeroizing<String>),
    Unavailable,
    Secret,
}

#[derive(Clone, Copy)]
pub(crate) enum EffectiveVariableDeclaration {
    Plain,
    Secret,
    Disabled,
}

pub(crate) fn effective_variable_declarations(
    environments: &[Environment],
    selected: Option<&str>,
) -> Result<BTreeMap<String, EffectiveVariableDeclaration>, EnvironmentResolutionError> {
    let Some(selected) = selected else {
        return Ok(BTreeMap::new());
    };
    let index = EnvironmentIndex::new(environments)?;
    let mut declarations = BTreeMap::new();
    for environment in index.inheritance_chain(selected)? {
        for variable in &environment.variables {
            if let Some((name, declaration)) = classify_declaration(variable) {
                declarations.insert(name, declaration);
            }
        }
    }
    Ok(declarations)
}

fn classify_declaration(
    variable: &EnvironmentVariable,
) -> Option<(String, EffectiveVariableDeclaration)> {
    match variable {
        EnvironmentVariable::Plain(var) => Some((
            var.name.clone()?,
            if var.disabled {
                EffectiveVariableDeclaration::Disabled
            } else {
                EffectiveVariableDeclaration::Plain
            },
        )),
        EnvironmentVariable::Secret(var) => Some((
            var.name.clone()?,
            if var.disabled {
                EffectiveVariableDeclaration::Disabled
            } else {
                EffectiveVariableDeclaration::Secret
            },
        )),
    }
}

/// Selects an environment, applies its inheritance chain, and resolves variable values.
///
/// # Errors
///
/// Returns an [`EnvironmentResolutionError`] if environment validation fails, `selected` is
/// missing, a variant selection is invalid, or variable interpolation fails.
pub fn resolve_environment(
    environments: &[Environment],
    selected: &str,
) -> Result<ResolvedEnvironment, EnvironmentResolutionError> {
    resolve_environment_with_overrides(environments, Some(selected), &[])
}

/// Resolves an optional selected environment after applying invocation-only overrides.
///
/// Overrides are applied after inheritance and before variable interpolation. When a name
/// occurs more than once, the last value wins. Passing `None` for `selected` resolves only
/// the supplied runtime variables without selecting or modifying a persisted environment.
///
/// # Errors
///
/// Returns an [`EnvironmentResolutionError`] if environment validation fails, `selected` is
/// missing, an override name is empty, a variant selection is invalid, or interpolation fails.
pub fn resolve_environment_with_overrides(
    environments: &[Environment],
    selected: Option<&str>,
    overrides: &[(String, String)],
) -> Result<ResolvedEnvironment, EnvironmentResolutionError> {
    let mut raw = if let Some(selected) = selected {
        raw_variables(environments, selected)?
    } else {
        EnvironmentIndex::new(environments)?;
        BTreeMap::new()
    };
    for (name, value) in overrides {
        if name.is_empty() {
            return Err(EnvironmentResolutionError::InvalidVariableName);
        }
        raw.insert(
            name.clone(),
            RawVariable::Value(Zeroizing::new(value.clone())),
        );
    }

    let mut variables = BTreeMap::new();
    let mut resolving = Vec::new();
    for name in raw.keys() {
        if matches!(raw.get(name), Some(RawVariable::Value(_))) {
            resolve_variable(name, &raw, &mut variables, &mut resolving)?;
        }
    }

    let secrets_without_values = raw
        .iter()
        .filter_map(|(name, value)| matches!(value, RawVariable::Secret).then_some(name.clone()))
        .collect();
    Ok(ResolvedEnvironment {
        name: selected.unwrap_or_default().to_owned(),
        variables,
        secrets_without_values,
    })
}

pub(crate) fn raw_variables(
    environments: &[Environment],
    selected: &str,
) -> Result<BTreeMap<String, RawVariable>, EnvironmentResolutionError> {
    let index = EnvironmentIndex::new(environments)?;
    let mut raw = BTreeMap::new();
    for environment in index.inheritance_chain(selected)? {
        for variable in &environment.variables {
            if let Some((name, value)) = raw_variable_entry(variable, &environment.name)? {
                raw.insert(name, value);
            }
        }
    }
    Ok(raw)
}

fn raw_variable_entry(
    variable: &EnvironmentVariable,
    environment_name: &str,
) -> Result<Option<(String, RawVariable)>, EnvironmentResolutionError> {
    match variable {
        EnvironmentVariable::Plain(variable) => {
            let Some(name) = variable.name.as_ref() else {
                return Ok(None);
            };
            let value = match (&variable.value, variable.disabled) {
                (_, true) | (None, false) => RawVariable::Unavailable,
                (Some(value), false) => {
                    RawVariable::Value(Zeroizing::new(select_value(value, environment_name, name)?))
                }
            };
            Ok(Some((name.clone(), value)))
        }
        EnvironmentVariable::Secret(variable) => Ok(variable.name.clone().map(|name| {
            let entry = if variable.disabled {
                RawVariable::Unavailable
            } else {
                RawVariable::Secret
            };
            (name, entry)
        })),
    }
}

fn select_value(
    value: &VariableValueSet,
    environment: &str,
    variable: &str,
) -> Result<String, EnvironmentResolutionError> {
    let value = match value {
        VariableValueSet::Single(value) => value,
        VariableValueSet::Variants(variants) => {
            let mut selected = variants.iter().filter(|variant| variant.selected);
            let value =
                selected
                    .next()
                    .ok_or_else(|| EnvironmentResolutionError::NoSelectedVariant {
                        environment: environment.to_owned(),
                        variable: variable.to_owned(),
                    })?;
            if selected.next().is_some() {
                return Err(EnvironmentResolutionError::MultipleSelectedVariants {
                    environment: environment.to_owned(),
                    variable: variable.to_owned(),
                });
            }
            &value.value
        }
    };
    Ok(match value {
        VariableValue::String(value) | VariableValue::Typed { data: value, .. } => value.clone(),
    })
}

fn resolve_variable(
    name: &str,
    raw: &BTreeMap<String, RawVariable>,
    resolved: &mut BTreeMap<String, String>,
    stack: &mut Vec<String>,
) -> Result<String, EnvironmentResolutionError> {
    if let Some(value) = resolved.get(name) {
        return Ok(value.clone());
    }
    if let Some(position) = stack.iter().position(|item| item == name) {
        let mut cycle = stack.get(position..).unwrap_or_default().to_vec();
        cycle.push(name.to_owned());
        return Err(EnvironmentResolutionError::VariableInterpolationCycle(
            cycle,
        ));
    }

    let value = match raw.get(name) {
        Some(RawVariable::Value(value)) => value.as_str(),
        Some(RawVariable::Secret) => {
            return Err(EnvironmentResolutionError::SecretVariableUnavailable(
                name.to_owned(),
            ));
        }
        Some(RawVariable::Unavailable) | None => {
            return Err(EnvironmentResolutionError::MissingVariable(name.to_owned()));
        }
    };
    stack.push(name.to_owned());
    let value = interpolate(value, |reference| {
        resolve_variable(reference, raw, resolved, stack).map(Some)
    })?;
    stack.pop();
    resolved.insert(name.to_owned(), value.clone());
    Ok(value)
}

pub(crate) fn interpolate<F>(
    input: &str,
    mut lookup: F,
) -> Result<String, EnvironmentResolutionError>
where
    F: FnMut(&str) -> Result<Option<String>, EnvironmentResolutionError>,
{
    let mut output = String::with_capacity(input.len());
    let mut remaining = input;
    while let Some((prefix, literal, name, tail)) = split_next_interpolation(remaining)? {
        output.push_str(prefix);
        match lookup(name)? {
            Some(value) => output.push_str(&value),
            None => output.push_str(literal),
        }
        remaining = tail;
    }
    output.push_str(remaining);
    Ok(output)
}

fn split_next_interpolation(
    remaining: &str,
) -> Result<Option<(&str, &str, &str, &str)>, EnvironmentResolutionError> {
    let Some((prefix, rest)) = remaining.split_once("{{") else {
        return Ok(None);
    };
    let Some((raw_name, tail)) = rest.split_once("}}") else {
        return Err(EnvironmentResolutionError::MalformedInterpolation);
    };
    let name = raw_name.trim();
    if name.is_empty() || name.contains("{{") {
        return Err(EnvironmentResolutionError::MalformedInterpolation);
    }
    let literal_len = 2 + raw_name.len() + 2;
    let literal = remaining
        .get(prefix.len()..prefix.len() + literal_len)
        .unwrap_or_default();
    Ok(Some((prefix, literal, name, tail)))
}
