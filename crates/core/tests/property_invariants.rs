//! Property-based tests for `probe-core` environment resolution and path parameter rewriting.

use proptest::prelude::*;

use probe_core::{
    Environment, EnvironmentResolutionError, EnvironmentVariable, QueryParameter, Variable,
    VariableValue, VariableValueSet, apply_path_parameters, resolve_environment,
    resolve_environment_with_overrides,
};

fn plain(name: &str, value: &str) -> EnvironmentVariable {
    EnvironmentVariable::Plain(Variable {
        name: Some(name.to_owned()),
        value: Some(VariableValueSet::Single(VariableValue::String(
            value.to_owned(),
        ))),
        disabled: false,
    })
}

fn env(name: &str, extends: Option<&str>, variables: Vec<EnvironmentVariable>) -> Environment {
    Environment {
        name: name.to_owned(),
        color: None,
        extends: extends.map(str::to_owned),
        dot_env_file_path: None,
        variables,
    }
}

fn ident_strategy() -> impl Strategy<Value = String> {
    "[a-zA-Z_][a-zA-Z0-9_]{0,12}".prop_map(String::from)
}

fn safe_value_strategy() -> impl Strategy<Value = String> {
    "[a-zA-Z0-9._~ -]{0,24}".prop_map(String::from)
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    #[test]
    fn property_runtime_overrides_precede_inheritance_and_last_override_wins(
        key in ident_strategy(),
        parent_val in safe_value_strategy(),
        child_val in safe_value_strategy(),
        first_override in safe_value_strategy(),
        last_override in safe_value_strategy(),
    ) {
        let envs = [
            env("parent", None, vec![plain(&key, &parent_val)]),
            env("child", Some("parent"), vec![plain(&key, &child_val)]),
        ];
        let resolved = resolve_environment_with_overrides(
            &envs,
            Some("child"),
            &[
                (key.clone(), first_override),
                (key.clone(), last_override.clone()),
            ],
        );
        prop_assert!(resolved.is_ok());
        if let Ok(resolved) = resolved {
            prop_assert_eq!(resolved.variable(&key), Some(last_override.as_str()));
        }
    }

    #[test]
    fn property_environment_inheritance_cycles_always_error(
        len in 1usize..=5usize,
    ) {
        let envs: Vec<Environment> = (0..len)
            .map(|idx| {
                let next = (idx + 1) % len;
                env(&format!("e{idx}"), Some(&format!("e{next}")), vec![])
            })
            .collect();
        let res = resolve_environment(&envs, "e0");
        prop_assert!(matches!(
            res,
            Err(EnvironmentResolutionError::EnvironmentInheritanceCycle(_))
        ));
    }

    #[test]
    fn property_path_parameter_rewrite_preserves_query_and_fragment(
        name in ident_strategy(),
        value in "[a-zA-Z0-9/_ -]{0,24}",
        query in "[a-z0-9=]{0,16}",
        fragment in "[a-z0-9]{0,12}",
    ) {
        let url = format!("https://api.example.com/items/:{name}?{query}#{fragment}");
        let param = QueryParameter {
            name,
            value,
            disabled: false,
        };
        let rewritten = apply_path_parameters(&url, &[param]);
        let expected_tail = format!("?{query}#{fragment}");
        prop_assert!(rewritten.ends_with(&expected_tail));
        prop_assert!(rewritten.starts_with("https://api.example.com/items/"));
        let segment = rewritten
            .strip_prefix("https://api.example.com/items/")
            .and_then(|rest| rest.strip_suffix(&expected_tail));
        prop_assert!(segment.is_some());
        if let Some(segment) = segment {
            prop_assert!(!segment.contains('/'));
            prop_assert!(!segment.contains(' '));
        }
    }
}
