//! Integration tests for request variable discovery and transport locking.

use std::collections::BTreeMap;

use probe_core::{
    Authentication, AuthenticationKind, AuthenticationValue, Body, BodyVariant, Environment,
    EnvironmentResolutionError, EnvironmentVariable, FileReference, FormField, Header, HttpRequest,
    MultipartPart, MultipartPartKind, MultipartValue, QueryParameter, RawBody, RawBodyKind,
    RequestBody, RequestVariableInfo, SecretVariable, TransportLock, Variable, VariableUsage,
    VariableValue, VariableValueSet, discover_request_variables, transport_lock,
};

fn plain(name: &str) -> EnvironmentVariable {
    EnvironmentVariable::Plain(Variable {
        name: Some(name.to_owned()),
        value: None,
        disabled: false,
    })
}

fn valued(name: &str, value: &str) -> EnvironmentVariable {
    EnvironmentVariable::Plain(Variable {
        name: Some(name.to_owned()),
        value: Some(VariableValueSet::Single(VariableValue::String(
            value.to_owned(),
        ))),
        disabled: false,
    })
}

fn secret(name: &str) -> EnvironmentVariable {
    EnvironmentVariable::Secret(SecretVariable {
        name: Some(name.to_owned()),
        value_type: None,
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

fn multipart_variant() -> BodyVariant {
    let multi = MultipartPart {
        name: "{{multipartName}}".to_owned(),
        kind: MultipartPartKind::File,
        value: MultipartValue::Multiple(vec![
            "{{multipartValue}}".to_owned(),
            "{{multipartValue}}".to_owned(),
        ]),
        content_type: Some("{{multipartType}}".to_owned()),
        disabled: false,
    };
    let single = MultipartPart {
        name: "single".to_owned(),
        kind: MultipartPartKind::Text,
        value: MultipartValue::Single("{{singlePart}}".to_owned()),
        content_type: None,
        disabled: false,
    };
    BodyVariant {
        title: "multipart".to_owned(),
        selected: false,
        body: Body::Multipart(vec![multi, single]),
    }
}

fn request_body_variants() -> RequestBody {
    RequestBody::Variants(vec![
        BodyVariant {
            title: "raw".to_owned(),
            selected: true,
            body: Body::Raw(RawBody {
                kind: RawBodyKind::Json,
                data: "{{rawValue}} {{shared}}".to_owned(),
            }),
        },
        BodyVariant {
            title: "form".to_owned(),
            selected: false,
            body: Body::FormUrlEncoded(vec![FormField {
                name: "{{formName}}".to_owned(),
                value: "{{formValue}}".to_owned(),
                disabled: false,
            }]),
        },
        multipart_variant(),
        BodyVariant {
            title: "file".to_owned(),
            selected: false,
            body: Body::File(vec![FileReference {
                file_path: "{{filePath}}".to_owned(),
                content_type: "{{fileType}}".to_owned(),
                selected: true,
            }]),
        },
    ])
}

fn sample_auth() -> Authentication {
    Authentication {
        kind: AuthenticationKind::OAuth2,
        properties: BTreeMap::from([
            (
                "number".to_owned(),
                AuthenticationValue::Number("{{authNumber}}".to_owned()),
            ),
            ("flag".to_owned(), AuthenticationValue::Boolean(true)),
            ("empty".to_owned(), AuthenticationValue::Null),
            (
                "token".to_owned(),
                AuthenticationValue::Object(BTreeMap::from([(
                    "nested".to_owned(),
                    AuthenticationValue::Sequence(vec![AuthenticationValue::String(
                        "{{nestedAuth}}".to_owned(),
                    )]),
                )])),
            ),
        ]),
    }
}

fn comprehensive_request() -> HttpRequest {
    HttpRequest {
        method: Some("{{ method }}".to_owned()),
        url: Some("{{baseUrl}}/users/{{userId}}?again={{baseUrl}}".to_owned()),
        headers: vec![Header {
            name: "X-{{headerName}}".to_owned(),
            value: "Bearer {{token}} {{shared}} {{shared}}".to_owned(),
            disabled: false,
        }],
        query_parameters: vec![QueryParameter {
            name: "{{queryName}}".to_owned(),
            value: "{{queryValue}}/{{shared}}".to_owned(),
            disabled: false,
        }],
        path_parameters: vec![QueryParameter {
            name: "{{pathName}}".to_owned(),
            value: "{{pathValue}}/{{shared}}".to_owned(),
            disabled: false,
        }],
        body: Some(request_body_variants()),
        authentication: Some(sample_auth()),
        ..HttpRequest::default()
    }
}

fn find_info<'a>(vars: &'a [RequestVariableInfo], name: &str) -> Option<&'a RequestVariableInfo> {
    vars.iter().find(|variable| variable.name == name)
}

#[test]
fn discovers_every_resolved_request_field_and_deduplicates_deterministically() {
    let envs = vec![
        env(
            "base",
            None,
            vec![
                valued("baseUrl", "https://example.com"),
                secret("token"),
                plain("shared"),
            ],
        ),
        env("child", Some("base"), vec![]),
    ];
    let vars = discover_request_variables(&comprehensive_request(), &envs, Some("child"))
        .unwrap_or_default();
    let names = vars.iter().map(|v| v.name.as_str()).collect::<Vec<_>>();
    let mut sorted = names.clone();
    sorted.sort_unstable();
    assert_eq!(names, sorted);
    assert_eq!(
        find_info(&vars, "baseUrl").map(|v| (v.defined, v.secret)),
        Some((true, false))
    );
    assert_eq!(
        find_info(&vars, "token").map(|v| (v.defined, v.secret)),
        Some((true, true))
    );
    assert_eq!(find_info(&vars, "shared").map(|v| v.usages.len()), Some(4));
}

#[test]
fn discovers_multipart_single_and_nested_auth_usages() {
    let vars = discover_request_variables(&comprehensive_request(), &[], None).unwrap_or_default();
    assert_eq!(
        find_info(&vars, "singlePart").map(|v| v.usages.as_slice()),
        Some(
            [VariableUsage::Multipart {
                name: "single".to_owned()
            }]
            .as_slice()
        )
    );
    assert_eq!(
        find_info(&vars, "nestedAuth").map(|v| v.usages.as_slice()),
        Some(
            [VariableUsage::Authentication {
                name: "token".to_owned()
            }]
            .as_slice()
        )
    );
    assert!(find_info(&vars, "formValue").is_some());
    assert!(find_info(&vars, "filePath").is_some());
}

#[test]
fn effective_declarations_respect_inheritance_kind_overrides_and_disabled_shadowing() {
    let request = HttpRequest {
        url: Some("{{p}}/{{s}}/{{p2s}}/{{s2p}}/{{off}}".to_owned()),
        ..HttpRequest::default()
    };
    let disabled = EnvironmentVariable::Plain(Variable {
        name: Some("off".to_owned()),
        value: None,
        disabled: true,
    });
    let envs = vec![
        env(
            "base",
            None,
            vec![
                plain("p"),
                secret("s"),
                plain("p2s"),
                secret("s2p"),
                plain("off"),
            ],
        ),
        env(
            "child",
            Some("base"),
            vec![secret("p2s"), plain("s2p"), disabled],
        ),
    ];
    let vars = discover_request_variables(&request, &envs, Some("child")).unwrap_or_default();
    let flags = |name: &str| find_info(&vars, name).map(|v| (v.defined, v.secret));
    assert_eq!(flags("p"), Some((true, false)));
    assert_eq!(flags("s"), Some((true, true)));
    assert_eq!(flags("p2s"), Some((true, true)));
    assert_eq!(flags("s2p"), Some((true, false)));
    assert_eq!(flags("off"), Some((false, false)));
}

#[test]
fn transport_lock_and_malformed_interpolation_cover_all_states() {
    let secret_req = HttpRequest {
        url: Some("{{tok}}".to_owned()),
        ..HttpRequest::default()
    };
    let envs = [env("dev", None, vec![secret("tok")])];
    assert_eq!(
        transport_lock(&secret_req, &envs, Some("dev"), |_| false),
        TransportLock::SecretReferenced
    );
    assert!(TransportLock::SecretReferenced.is_locked());
    assert_eq!(
        transport_lock(&HttpRequest::default(), &envs, Some("dev"), |_| false),
        TransportLock::Open
    );
    assert!(!TransportLock::Open.is_locked());
    assert_eq!(
        transport_lock(&secret_req, &[], None, |n| n == "tok"),
        TransportLock::VarUnclassified
    );
    assert_eq!(
        transport_lock(&secret_req, &[], None, |_| false),
        TransportLock::Open
    );
    for bad_expr in ["{{", "{{ }}", "{{outer{{inner}}"] {
        let bad = HttpRequest {
            url: Some(bad_expr.to_owned()),
            ..HttpRequest::default()
        };
        assert_eq!(
            transport_lock(&bad, &[], None, |_| false),
            TransportLock::DiscoveryFailed
        );
        assert_eq!(
            discover_request_variables(&bad, &[], None),
            Err(EnvironmentResolutionError::MalformedInterpolation)
        );
    }
}
