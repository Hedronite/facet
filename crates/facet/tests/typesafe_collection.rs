//! Offline checks for the TypeSafe Jev example collection.
//!
//! Parses the shipped YAML and dry-runs every selector. No live TypeSafe
//! key: missing hydration is fail-closed; a dummy `--var` is enough to
//! preview resolve.

#[path = "common/json_key.rs"]
mod json_key;
#[path = "common/sandbox.rs"]
mod sandbox;
#[path = "common/sandbox_error.rs"]
mod sandbox_error;
#[path = "common/sandbox_run.rs"]
mod sandbox_run;

use std::fs;
use std::path::PathBuf;

use json_key::JsonKey;
use probe_core::{
    Body, CollectionItem, EnvironmentVariable, RawBodyKind, RequestBody, VariableValue,
    VariableValueSet,
};
use probe_opencollection::parse;
use sandbox::Sandbox;
use serde_json::Value;

fn typesafe_yaml_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../docs/examples/typesafe/opencollection.yml")
}

fn typesafe_source() -> std::io::Result<String> {
    fs::read_to_string(typesafe_yaml_path())
}

fn raw_json_body(request: &probe_core::HttpRequest) -> Option<&str> {
    match &request.body {
        Some(RequestBody::Single(Body::Raw(raw))) if raw.kind == RawBodyKind::Json => {
            Some(&raw.data)
        }
        _ => None,
    }
}

#[test]
fn typesafe_example_parses_as_choice_and_noul_gates() {
    let source = typesafe_source().unwrap();
    assert!(
        !source.contains("sk-") && !source.contains("Bearer ts_"),
        "example YAML must not bake an API key"
    );
    let parsed = parse(&source).unwrap();
    let collection = parsed.collection();
    assert_eq!(
        collection.metadata.name.as_deref(),
        Some("TypeSafe Jev (Facet native)")
    );
    assert_eq!(collection.metadata.version.as_deref(), Some("0.2.0"));
    assert_eq!(collection.environments.len(), 1);
    let environment = collection.environments.first().unwrap();
    assert_eq!(environment.name, "typesafe");
}

#[test]
fn typesafe_example_environments_declare_secret_and_shadow() {
    let source = typesafe_source().unwrap();
    let parsed = parse(&source).unwrap();
    let collection = parsed.collection();
    let Some(environment) = collection.environments.first() else {
        return;
    };
    let mut saw_secret_key = false;
    let mut saw_shadow = false;
    let mut saw_plain_api_key = false;
    for variable in &environment.variables {
        match variable {
            EnvironmentVariable::Secret(secret) => {
                assert_eq!(secret.name.as_deref(), Some("typesafeApiKey"));
                saw_secret_key = true;
            }
            EnvironmentVariable::Plain(plain) if plain.name.as_deref() == Some("jevShadow") => {
                assert_eq!(
                    plain.value,
                    Some(VariableValueSet::Single(VariableValue::String(
                        "true".to_owned()
                    )))
                );
                saw_shadow = true;
            }
            EnvironmentVariable::Plain(plain)
                if plain.name.as_deref() == Some("typesafeApiKey") =>
            {
                saw_plain_api_key = true;
            }
            _ => {}
        }
    }
    assert!(saw_secret_key, "typesafeApiKey must be declared secret");
    assert!(saw_shadow, "jevShadow=true is the collection default");
    assert!(
        !saw_plain_api_key,
        "typesafeApiKey must be secret: true with no YAML value"
    );
}

const EXPECTED_REQUESTS: [(&str, &str, &str); 4] = [
    ("Smoke noul", "noul", "reachable"),
    ("Tool gate", "choice", "allow"),
    ("Loop stop escalate", "choice", "next"),
    ("Recipe vs adhoc", "choice", "path"),
];

#[test]
fn typesafe_example_requests_carry_choice_and_noul_gates() {
    let source = typesafe_source().unwrap();
    let parsed = parse(&source).unwrap();
    let collection = parsed.collection();
    assert!(
        matches!(collection.items.first(), Some(CollectionItem::Folder(_))),
        "first item should be the System One folder"
    );
    let Some(CollectionItem::Folder(folder)) = collection.items.first() else {
        return;
    };
    assert_eq!(folder.metadata.name.as_deref(), Some("System One"));
    assert_eq!(folder.items.len(), 4);
    for (index, (name, primitive, question)) in EXPECTED_REQUESTS.into_iter().enumerate() {
        let item = folder.items.get(index);
        assert!(
            matches!(item, Some(CollectionItem::HttpRequest(_))),
            "{name} should be an HTTP request"
        );
        let Some(CollectionItem::HttpRequest(request)) = item else {
            continue;
        };
        assert_eq!(request.metadata.name.as_deref(), Some(name));
        assert_eq!(request.method.as_deref(), Some("POST"));
        assert_eq!(request.url.as_deref(), Some("{{typesafeApi}}/v1/systemone"));
        assert!(
            request
                .headers
                .iter()
                .any(|header| header.name == "Authorization"
                    && header.value == "Bearer {{typesafeApiKey}}")
        );
        let body = raw_json_body(request).unwrap();
        assert!(body.contains(&format!("\"type\": \"{primitive}\"")));
        assert!(body.contains(&format!("\"{question}\":")));
        assert!(!body.contains("TYPESAFE_API_KEY"));
    }
}

#[test]
fn typesafe_example_is_fail_closed_without_a_key() {
    let sandbox = Sandbox::new().unwrap();
    let path = sandbox.root().join("opencollection.yml");
    fs::write(&path, typesafe_source().unwrap()).unwrap();
    let ws = path.to_str().unwrap();

    let (code, error) = sandbox
        .run_error_json(&[
            "request",
            "run",
            ws,
            "items/0/items/0",
            "--environment",
            "typesafe",
        ])
        .unwrap();
    assert_eq!(code, 5);
    assert_eq!(
        *error.key("error").key("category"),
        "secret_variable_unavailable"
    );
}

fn assert_dry_preview(preview: &Value, selector: &str) {
    assert_eq!(*preview.key("dryRun"), true, "{selector}");
    assert_eq!(*preview.key("request").key("method"), "POST", "{selector}");
    assert_eq!(
        *preview.key("request").key("url"),
        "https://api.typesafe.ai/v1/systemone",
        "{selector}"
    );
    let headers = preview.key("request").key("headers").as_array();
    assert!(headers.is_some(), "{selector}: headers");
    let Some(headers) = headers else { return };
    assert!(
        headers
            .iter()
            .any(|header| header.key("name") == "Authorization"
                && header.key("value") == "<redacted>"),
        "{selector}: {headers:?}"
    );
    assert_eq!(*preview.key("lattice").key("recorded"), false, "{selector}");
    assert_eq!(
        *preview.key("lattice").key("reason"),
        "dry_run",
        "{selector}"
    );
    assert!(preview.get("response").is_none(), "{selector}");
    let body = preview.key("request").key("body").key("content").as_str();
    assert!(body.is_some(), "{selector}: body");
    let Some(body) = body else { return };
    assert!(!body.contains("not-a-live-key"), "{selector}");
    assert!(!body.contains("TYPESAFE_API_KEY"), "{selector}");
}

#[test]
fn typesafe_example_dry_runs_every_selector_without_network() {
    let sandbox = Sandbox::new().unwrap();
    let path = sandbox.root().join("opencollection.yml");
    fs::write(&path, typesafe_source().unwrap()).unwrap();
    let ws = path.to_str().unwrap();

    let selectors = [
        "items/0/items/0",
        "items/0/items/1",
        "items/0/items/2",
        "items/0/items/3",
    ];
    for selector in selectors {
        let preview = sandbox
            .run_json(&[
                "request",
                "run",
                ws,
                selector,
                "--environment",
                "typesafe",
                "--dry-run",
                "--var",
                "typesafeApiKey=not-a-live-key",
            ])
            .unwrap();
        assert_dry_preview(&preview, selector);
    }
}
