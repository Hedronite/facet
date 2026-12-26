//! Integration tests for environment resolution, edits, request models, and error formatting.

use std::collections::BTreeMap;

use probe_core::{
    Authentication, AuthenticationKind, AuthenticationValue, Body, BodyVariant,
    EffectiveEnvironmentVariable, Environment, EnvironmentResolutionError, EnvironmentVariable,
    FormField, Header, HttpRequest, MultipartPart, MultipartPartKind, MultipartValue,
    QueryParameter, RawBody, RawBodyKind, RequestBody, RequestUpdate, SecretVariable, Variable,
    VariableValue, VariableValueSet, VariableValueType, VariableValueVariant, create_environment,
    delete_environment, effective_environment_variables, replace_environment, resolve_environment,
    resolve_environment_with_overrides, resolve_request, resolve_request_strict,
    revert_created_environment, set_environment_variable, unset_environment_variable,
};

fn variable(name: &str, value: &str) -> EnvironmentVariable {
    let val = VariableValue::String(value.to_owned());
    EnvironmentVariable::Plain(Variable {
        name: Some(name.to_owned()),
        value: Some(VariableValueSet::Single(val)),
        disabled: false,
    })
}

fn variant_var(name: &str, variants: Vec<VariableValueVariant>) -> EnvironmentVariable {
    EnvironmentVariable::Plain(Variable {
        name: Some(name.to_owned()),
        value: Some(VariableValueSet::Variants(variants)),
        disabled: false,
    })
}

fn selected(title: &str, value: VariableValue) -> VariableValueVariant {
    VariableValueVariant {
        title: title.to_owned(),
        selected: true,
        value,
    }
}

fn unselected(title: &str, value: VariableValue) -> VariableValueVariant {
    VariableValueVariant {
        title: title.to_owned(),
        selected: false,
        value,
    }
}

fn typed(kind: VariableValueType, data: &str) -> VariableValue {
    VariableValue::Typed {
        kind,
        data: data.to_owned(),
    }
}

fn secret(name: &str) -> EnvironmentVariable {
    EnvironmentVariable::Secret(SecretVariable {
        name: Some(name.to_owned()),
        value_type: None,
        disabled: false,
    })
}

fn disabled_plain(name: &str, value: &str) -> EnvironmentVariable {
    let val = VariableValue::String(value.to_owned());
    EnvironmentVariable::Plain(Variable {
        name: Some(name.to_owned()),
        value: Some(VariableValueSet::Single(val)),
        disabled: true,
    })
}

fn unnamed_plain() -> EnvironmentVariable {
    EnvironmentVariable::Plain(Variable {
        name: None,
        value: None,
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

fn effective_names(rows: &[EffectiveEnvironmentVariable]) -> Vec<(&str, &str, bool)> {
    rows.iter()
        .map(|r| {
            (
                r.variable.name.as_deref().unwrap_or(""),
                r.defined_in.as_str(),
                r.direct_index.is_some(),
            )
        })
        .collect()
}

fn sample_request() -> HttpRequest {
    let qp = QueryParameter {
        name: "tenant".to_owned(),
        value: "{{tenant}}".to_owned(),
        disabled: false,
    };
    HttpRequest {
        method: Some("{{method}}".to_owned()),
        url: Some("{{baseUrl}}/users".to_owned()),
        headers: vec![Header {
            name: "X-{{tenant}}".to_owned(),
            value: "Bearer {{token}}".to_owned(),
            disabled: false,
        }],
        query_parameters: vec![qp.clone()],
        path_parameters: vec![qp],
        body: Some(RequestBody::Variants(vec![BodyVariant {
            title: "form".to_owned(),
            selected: true,
            body: Body::FormUrlEncoded(vec![FormField {
                name: "owner".to_owned(),
                value: "{{tenant}}".to_owned(),
                disabled: false,
            }]),
        }])),
        authentication: Some(Authentication {
            kind: AuthenticationKind::Bearer,
            properties: BTreeMap::from([(
                "token".to_owned(),
                AuthenticationValue::String("{{token}}".to_owned()),
            )]),
        }),
        ..HttpRequest::default()
    }
}

fn editable_dev_vars() -> Vec<EnvironmentVariable> {
    let num = VariableValueSet::Single(typed(VariableValueType::Number, "1"));
    vec![
        variable("plainStr", "old"),
        EnvironmentVariable::Plain(Variable {
            name: Some("typed".to_owned()),
            value: Some(num),
            disabled: false,
        }),
        variant_var(
            "selStr",
            vec![selected("a", VariableValue::String("x".to_owned()))],
        ),
        variant_var(
            "selTyped",
            vec![selected("a", typed(VariableValueType::String, "y"))],
        ),
        EnvironmentVariable::Plain(Variable {
            name: Some("noneVar".to_owned()),
            value: None,
            disabled: false,
        }),
        secret("secretToken"),
    ]
}

#[test]
fn resolves_inheritance_overrides_and_variants() {
    let us = unselected("US", VariableValue::String("us".to_owned()));
    let au = selected("AU", VariableValue::String("au".to_owned()));
    let base_vars = vec![
        variable("host", "a"),
        variable("url", "https://{{host}}"),
        variant_var("region", vec![us, au]),
    ];
    let envs = vec![
        env("base", None, base_vars),
        env("dev", Some("base"), vec![variable("host", "d")]),
    ];
    let resolved = resolve_environment(&envs, "dev");
    let get = |k: &str| resolved.as_ref().ok().and_then(|r| r.variable(k));
    assert_eq!(
        (get("host"), get("url"), get("region")),
        (Some("d"), Some("https://d"), Some("au"))
    );
    assert_eq!(
        resolved
            .as_ref()
            .ok()
            .map(|r| r.interpolate("{{ url }}/{{region}}")),
        Some(Ok("https://d/au".to_owned()))
    );
}

#[test]
fn runtime_variables_override_selected_and_inherited_values_before_resolution() {
    let envs = vec![
        env(
            "base",
            None,
            vec![
                variable("baseUrl", "https://api.example.com"),
                variable("usersUrl", "{{baseUrl}}/users"),
                variable("region", "au"),
            ],
        ),
        env(
            "dev",
            Some("base"),
            vec![variable("baseUrl", "https://dev.example.com")],
        ),
    ];
    let overrides = [
        (
            "baseUrl".to_owned(),
            "https://staging.example.com".to_owned(),
        ),
        ("region".to_owned(), "us".to_owned()),
        ("rt".to_owned(), "ok".to_owned()),
    ];
    let resolved = resolve_environment_with_overrides(&envs, Some("dev"), &overrides);
    assert_eq!(
        resolved.as_ref().ok().and_then(|r| r.variable("usersUrl")),
        Some("https://staging.example.com/users")
    );
    assert_eq!(
        resolved.as_ref().ok().and_then(|r| r.variable("rt")),
        Some("ok")
    );
}

#[test]
fn runtime_only_last_value_wins_and_rejects_empty_name() {
    let resolved = resolve_environment_with_overrides(
        &[],
        None,
        &[
            ("id".to_owned(), "1".to_owned()),
            ("id".to_owned(), "2".to_owned()),
        ],
    );
    assert_eq!(resolved.as_ref().ok().map(|r| r.name()), Some(""));
    assert_eq!(
        resolved.as_ref().ok().and_then(|r| r.variable("id")),
        Some("2")
    );
    assert_eq!(
        resolved
            .as_ref()
            .ok()
            .map(|r| r.interpolate("/users/{{id}}")),
        Some(Ok("/users/2".to_owned()))
    );
    assert_eq!(
        resolve_environment_with_overrides(&[], None, &[(String::new(), "v".to_owned())]),
        Err(EnvironmentResolutionError::InvalidVariableName)
    );
}

#[test]
fn resolves_supported_request_fields_without_mutating_the_source() {
    let request = sample_request();
    let complete = [env(
        "c",
        None,
        vec![
            variable("method", "POST"),
            variable("baseUrl", "https://dev.example.com"),
            variable("token", "tok"),
            variable("tenant", "p"),
        ],
    )];
    let resolved = resolve_environment(&complete, "c");
    let out = resolved
        .as_ref()
        .ok()
        .and_then(|r| resolve_request(&request, r).ok());
    assert_eq!(request.url.as_deref(), Some("{{baseUrl}}/users"));
    assert_eq!(out.as_ref().and_then(|r| r.method.as_deref()), Some("POST"));
    assert_eq!(
        out.as_ref()
            .and_then(|r| r.headers.first())
            .map(|h| h.name.as_str()),
        Some("X-p")
    );
    assert_eq!(
        resolved
            .as_ref()
            .ok()
            .and_then(|r| resolve_request_strict(&request, r).ok())
            .and_then(|r| r.method),
        Some("POST".to_owned())
    );
}

fn sparse_env() -> [Environment; 1] {
    let unnamed_s = EnvironmentVariable::Secret(SecretVariable {
        name: None,
        value_type: None,
        disabled: false,
    });
    let off_s = EnvironmentVariable::Secret(SecretVariable {
        name: Some("offSec".to_owned()),
        value_type: None,
        disabled: true,
    });
    let empty_p = EnvironmentVariable::Plain(Variable {
        name: Some("empty".to_owned()),
        value: None,
        disabled: false,
    });
    [env(
        "dev",
        None,
        vec![
            disabled_plain("disabled", "h"),
            secret("token"),
            unnamed_plain(),
            unnamed_s,
            off_s,
            empty_p,
        ],
    )]
}

#[test]
fn preserves_undefined_variables_and_handles_disabled_and_unnamed_entries() {
    let resolved = resolve_environment(&sparse_env(), "dev");
    let interp = |expr: &str| resolved.as_ref().ok().map(|r| r.interpolate(expr));
    let strict = |expr: &str| resolved.as_ref().ok().map(|r| r.interpolate_strict(expr));
    assert_eq!(interp("{{missing}}"), Some(Ok("{{missing}}".to_owned())));
    assert_eq!(
        interp("{{ disabled }}"),
        Some(Ok("{{ disabled }}".to_owned()))
    );
    assert_eq!(
        strict("{{missing}}"),
        Some(Err(EnvironmentResolutionError::MissingVariable(
            "missing".to_owned()
        )))
    );
    assert_eq!(
        interp("{{token}}"),
        Some(Err(EnvironmentResolutionError::SecretVariableUnavailable(
            "token".to_owned()
        )))
    );
}

#[test]
fn rejects_cycles_and_reuses_cached_resolution() {
    let inc = [env("a", Some("b"), vec![]), env("b", Some("a"), vec![])];
    assert!(matches!(
        resolve_environment(&inc, "a"),
        Err(EnvironmentResolutionError::EnvironmentInheritanceCycle(_))
    ));
    let vc = [env(
        "dev",
        None,
        vec![variable("a", "{{b}}"), variable("b", "{{a}}")],
    )];
    assert!(matches!(
        resolve_environment(&vc, "dev"),
        Err(EnvironmentResolutionError::VariableInterpolationCycle(_))
    ));
    let cached = [env(
        "dev",
        None,
        vec![
            variable("base", "v"),
            variable("one", "{{base}}1"),
            variable("two", "{{base}}2"),
        ],
    )];
    assert_eq!(
        resolve_environment(&cached, "dev")
            .ok()
            .and_then(|e| e.variable("two").map(str::to_owned)),
        Some("v2".to_owned())
    );
}

#[test]
fn rejects_missing_and_secret_variable_references() {
    let miss_ref = [env("dev", None, vec![variable("a", "{{nope}}")])];
    assert_eq!(
        resolve_environment(&miss_ref, "dev"),
        Err(EnvironmentResolutionError::MissingVariable(
            "nope".to_owned()
        ))
    );
    let sec_ref = [env("dev", None, vec![secret("s"), variable("a", "{{s}}")])];
    assert_eq!(
        resolve_environment(&sec_ref, "dev"),
        Err(EnvironmentResolutionError::SecretVariableUnavailable(
            "s".to_owned()
        ))
    );
}

#[test]
fn rejects_missing_and_multiple_selected_variants() {
    let none = [env(
        "dev",
        None,
        vec![variant_var(
            "r",
            vec![unselected("AU", VariableValue::String("au".to_owned()))],
        )],
    )];
    assert_eq!(
        resolve_environment(&none, "dev"),
        Err(EnvironmentResolutionError::NoSelectedVariant {
            environment: "dev".to_owned(),
            variable: "r".to_owned()
        })
    );
    let many = [env(
        "dev",
        None,
        vec![variant_var(
            "r",
            vec![
                selected("A", VariableValue::String("a".to_owned())),
                selected("B", VariableValue::String("b".to_owned())),
            ],
        )],
    )];
    assert_eq!(
        resolve_environment(&many, "dev"),
        Err(EnvironmentResolutionError::MultipleSelectedVariants {
            environment: "dev".to_owned(),
            variable: "r".to_owned()
        })
    );
}

#[test]
fn resolves_raw_body_value() {
    let resolved = resolve_environment(&[env("dev", None, vec![variable("v", "ok")])], "dev");
    let raw = HttpRequest {
        body: Some(RequestBody::Single(Body::Raw(RawBody {
            kind: RawBodyKind::Json,
            data: "{{v}}".to_owned(),
        }))),
        ..HttpRequest::default()
    };
    assert_eq!(
        resolved
            .as_ref()
            .ok()
            .and_then(|e| resolve_request(&raw, e).ok())
            .and_then(|r| r.body),
        Some(RequestBody::Single(Body::Raw(RawBody {
            kind: RawBodyKind::Json,
            data: "ok".to_owned()
        })))
    );
}

#[test]
fn resolves_multipart_body_value() {
    let resolved = resolve_environment(&[env("dev", None, vec![variable("v", "ok")])], "dev");
    let part = MultipartPart {
        name: "u".to_owned(),
        kind: MultipartPartKind::File,
        value: MultipartValue::Multiple(vec!["{{v}}".to_owned()]),
        content_type: Some("{{v}}".to_owned()),
        disabled: false,
    };
    let multi = HttpRequest {
        body: Some(RequestBody::Single(Body::Multipart(vec![part]))),
        ..HttpRequest::default()
    };
    let expected = MultipartPart {
        name: "u".to_owned(),
        kind: MultipartPartKind::File,
        value: MultipartValue::Multiple(vec!["ok".to_owned()]),
        content_type: Some("ok".to_owned()),
        disabled: false,
    };
    assert_eq!(
        resolved
            .as_ref()
            .ok()
            .and_then(|e| resolve_request(&multi, e).ok())
            .and_then(|r| r.body),
        Some(RequestBody::Single(Body::Multipart(vec![expected])))
    );
}

#[test]
fn set_environment_variable_covers_all_value_shapes() {
    let mut envs = vec![
        env("base", None, vec![variable("host", "a"), secret("inhSec")]),
        env("dev", Some("base"), editable_dev_vars()),
    ];
    for key in ["plainStr", "typed", "selStr", "selTyped", "host"] {
        assert_eq!(
            set_environment_variable(&mut envs, "dev", key, "new".to_owned()),
            Ok(())
        );
    }
    assert_eq!(
        resolve_environment(&envs, "dev")
            .ok()
            .and_then(|e| e.variable("selTyped").map(str::to_owned)),
        Some("new".to_owned())
    );
    let mut none_env = [env(
        "dev",
        None,
        vec![EnvironmentVariable::Plain(Variable {
            name: Some("n".to_owned()),
            value: None,
            disabled: false,
        })],
    )];
    assert_eq!(
        set_environment_variable(&mut none_env, "dev", "n", "ok".to_owned()),
        Ok(())
    );
    let mut empty_env = [env("dev", None, vec![variant_var("e", vec![])])];
    assert_eq!(
        set_environment_variable(&mut empty_env, "dev", "e", "ok".to_owned()),
        Err(EnvironmentResolutionError::NoSelectedVariant {
            environment: "dev".to_owned(),
            variable: "e".to_owned()
        })
    );
}

#[test]
fn set_environment_variable_rejects_secrets_missing_and_empty_names() {
    let mut envs = vec![
        env("base", None, vec![secret("inhSec")]),
        env("dev", Some("base"), vec![secret("sec")]),
    ];
    assert_eq!(
        set_environment_variable(&mut envs, "dev", "sec", "x".to_owned()),
        Err(EnvironmentResolutionError::SecretVariableUnavailable(
            "sec".to_owned()
        ))
    );
    assert_eq!(
        set_environment_variable(&mut envs, "dev", "inhSec", "x".to_owned()),
        Err(EnvironmentResolutionError::SecretVariableUnavailable(
            "inhSec".to_owned()
        ))
    );
    assert_eq!(
        set_environment_variable(&mut envs, "missing", "h", "x".to_owned()),
        Err(EnvironmentResolutionError::EnvironmentNotFound(
            "missing".to_owned()
        ))
    );
    assert_eq!(
        set_environment_variable(&mut envs, "dev", "", "x".to_owned()),
        Err(EnvironmentResolutionError::InvalidVariableName)
    );
}

#[test]
fn unset_environment_variable_covers_success_and_errors() {
    let mut envs = vec![
        env("base", None, vec![variable("host", "a")]),
        env(
            "dev",
            Some("base"),
            vec![variable("host", "d"), secret("sec")],
        ),
    ];
    assert_eq!(unset_environment_variable(&mut envs, "dev", "host"), Ok(()));
    assert_eq!(
        unset_environment_variable(&mut envs, "dev", "host"),
        Err(EnvironmentResolutionError::VariableNotFound {
            environment: "dev".to_owned(),
            variable: "host".to_owned()
        })
    );
    assert_eq!(
        unset_environment_variable(&mut envs, "dev", "sec"),
        Err(EnvironmentResolutionError::SecretVariableUnavailable(
            "sec".to_owned()
        ))
    );
    assert_eq!(
        unset_environment_variable(&mut envs, "missing", "host"),
        Err(EnvironmentResolutionError::EnvironmentNotFound(
            "missing".to_owned()
        ))
    );
}

#[test]
fn create_revert_and_delete_environment_respect_children() {
    let mut envs = vec![env("base", None, vec![])];
    assert_eq!(
        create_environment(&mut envs, String::new(), None),
        Err(EnvironmentResolutionError::InvalidEnvironmentName)
    );
    assert_eq!(
        create_environment(&mut envs, "base".to_owned(), None),
        Err(EnvironmentResolutionError::DuplicateEnvironment(
            "base".to_owned()
        ))
    );
    assert_eq!(
        create_environment(&mut envs, "s".to_owned(), Some("nope".to_owned())),
        Err(EnvironmentResolutionError::ParentEnvironmentNotFound {
            environment: "s".to_owned(),
            parent: "nope".to_owned()
        })
    );
    assert_eq!(
        create_environment(&mut envs, "tmp".to_owned(), Some("base".to_owned())),
        Ok(())
    );
    revert_created_environment(&mut envs, "base");
    assert_eq!(
        delete_environment(&mut envs, "base"),
        Err(EnvironmentResolutionError::EnvironmentInUse(
            "base".to_owned()
        ))
    );
    assert_eq!(
        delete_environment(&mut envs, "missing"),
        Err(EnvironmentResolutionError::EnvironmentNotFound(
            "missing".to_owned()
        ))
    );
    revert_created_environment(&mut envs, "tmp");
    assert_eq!(envs.len(), 1);
}

#[test]
fn replace_environment_checks_rename_empty_missing_and_duplicates() {
    let mut envs = vec![
        env("base", None, vec![]),
        env("dev", Some("base"), vec![variable("a", "1")]),
    ];
    assert_eq!(
        replace_environment(&mut envs, "base", env("", None, vec![])),
        Err(EnvironmentResolutionError::InvalidEnvironmentName)
    );
    assert_eq!(
        replace_environment(&mut envs, "missing", env("x", None, vec![])),
        Err(EnvironmentResolutionError::EnvironmentNotFound(
            "missing".to_owned()
        ))
    );
    assert_eq!(
        replace_environment(&mut envs, "base", env("dev", None, vec![])),
        Err(EnvironmentResolutionError::DuplicateEnvironment(
            "dev".to_owned()
        ))
    );
    assert_eq!(
        replace_environment(
            &mut envs,
            "dev",
            env("dev", Some("base"), vec![variable("a", "1"), secret("a")])
        ),
        Err(EnvironmentResolutionError::DuplicateVariable {
            environment: "dev".to_owned(),
            variable: "a".to_owned()
        })
    );
    assert_eq!(
        replace_environment(&mut envs, "base", env("shared", None, vec![])),
        Ok(())
    );
    assert_eq!(
        envs.get(1).and_then(|e| e.extends.as_deref()),
        Some("shared")
    );
}

#[test]
fn effective_environment_variables_handles_cycles_missing_parents_and_secrets() {
    let envs = vec![
        env(
            "root",
            Some("dev"),
            vec![variable("host", "r"), secret("shadowed")],
        ),
        env(
            "base",
            Some("root"),
            vec![
                variable("host", "b"),
                disabled_plain("off", "h"),
                variable("tok", "p"),
                unnamed_plain(),
            ],
        ),
        env(
            "dev",
            Some("base"),
            vec![secret("tok"), variable("local", "d"), unnamed_plain()],
        ),
    ];
    let Some(dev) = envs.get(2) else {
        return assert_eq!(envs.len(), 3);
    };
    assert_eq!(
        effective_names(&effective_environment_variables(&envs, dev)),
        vec![
            ("local", "dev", true),
            ("", "dev", true),
            ("host", "base", false),
            ("off", "base", false)
        ]
    );
    assert!(
        effective_environment_variables(&[], &env("orphan", Some("missing"), vec![])).is_empty()
    );
}

#[test]
fn environment_error_display_covers_environment_variants() {
    use EnvironmentResolutionError as E;
    let c = |a: &str| a.to_owned();
    let cases = [
        (E::EnvironmentNotFound(c("e")), "environment not found: e"),
        (
            E::DuplicateEnvironment(c("d")),
            "environment name is duplicated: d",
        ),
        (
            E::ParentEnvironmentNotFound {
                environment: c("c"),
                parent: c("p"),
            },
            "environment 'c' extends missing environment 'p'",
        ),
        (
            E::EnvironmentInheritanceCycle(vec![c("a"), c("a")]),
            "environment inheritance cycle: a -> a",
        ),
        (
            E::EnvironmentInUse(c("e")),
            "environment 'e' is extended by another environment",
        ),
        (
            E::MalformedInterpolation,
            "malformed variable interpolation",
        ),
        (
            E::InvalidEnvironmentName,
            "environment name must not be empty",
        ),
        (E::InvalidVariableName, "variable name must not be empty"),
    ];
    for (err, expected) in cases {
        assert_eq!(err.to_string(), expected);
    }
}

fn assert_display(cases: &[(EnvironmentResolutionError, &str)]) {
    for (err, expected) in cases {
        assert_eq!(err.to_string(), *expected, "unexpected Display for {err:?}");
    }
}

#[test]
fn environment_error_display_covers_variable_variants() {
    use EnvironmentResolutionError as E;
    let c = str::to_owned;
    assert_display(&[
        (E::MissingVariable(c("m")), "variable not found: m"),
        (
            E::SecretVariableUnavailable(c("s")),
            "secret variable has no runtime value: s",
        ),
        (
            E::VariableInterpolationCycle(vec![c("x"), c("x")]),
            "variable interpolation cycle: x -> x",
        ),
        (
            E::VariableNotFound {
                environment: c("e"),
                variable: c("v"),
            },
            "variable 'v' is not defined on environment 'e'",
        ),
        (
            E::DuplicateVariable {
                environment: c("e"),
                variable: c("v"),
            },
            "environment 'e' has duplicate variable 'v'",
        ),
    ]);
}

#[test]
fn environment_error_display_covers_variant_selection_variants() {
    use EnvironmentResolutionError as E;
    let c = str::to_owned;
    assert_display(&[
        (
            E::NoSelectedVariant {
                environment: c("e"),
                variable: c("v"),
            },
            "variable 'v' in environment 'e' has no selected variant",
        ),
        (
            E::MultipleSelectedVariants {
                environment: c("e"),
                variable: c("v"),
            },
            "variable 'v' in environment 'e' has multiple selected variants",
        ),
    ]);
}

#[test]
fn value_types_and_authentication_kinds_match_canonical_names() {
    assert_eq!(
        [
            VariableValueType::String,
            VariableValueType::Number,
            VariableValueType::Boolean,
            VariableValueType::Null,
            VariableValueType::Object
        ]
        .map(|t| t.as_str()),
        ["string", "number", "boolean", "null", "object"]
    );
    let kinds = [
        (AuthenticationKind::Inherit, "inherit"),
        (AuthenticationKind::AwsV4, "awsv4"),
        (AuthenticationKind::Basic, "basic"),
        (AuthenticationKind::Wsse, "wsse"),
        (AuthenticationKind::Bearer, "bearer"),
        (AuthenticationKind::Digest, "digest"),
        (AuthenticationKind::Ntlm, "ntlm"),
        (AuthenticationKind::ApiKey, "apikey"),
        (AuthenticationKind::OAuth1, "oauth1"),
        (AuthenticationKind::OAuth2, "oauth2"),
        (AuthenticationKind::Other("custom".to_owned()), "custom"),
    ];
    for (kind, name) in kinds {
        assert_eq!(kind.as_str(), name);
    }
}

#[test]
fn request_update_is_empty_and_apply_cover_all_fields() {
    assert!(RequestUpdate::default().is_empty());
    let hdr = Header {
        name: "x".to_owned(),
        value: "1".to_owned(),
        disabled: false,
    };
    let update = RequestUpdate {
        name: Some("n".to_owned()),
        method: Some("PUT".to_owned()),
        url: Some("https://example.com".to_owned()),
        headers: Some(vec![hdr]),
        query_parameters: Some(vec![]),
        path_parameters: Some(vec![]),
        body: Some(None),
        authentication: Some(None),
    };
    assert!(!update.is_empty());
    let mut request = HttpRequest::default();
    update.apply(&mut request);
    assert_eq!(
        (
            request.metadata.name.as_deref(),
            request.method.as_deref(),
            request.url.as_deref()
        ),
        (Some("n"), Some("PUT"), Some("https://example.com"))
    );
    assert_eq!(request.headers.len(), 1);
}
