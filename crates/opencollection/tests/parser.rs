//! OpenCollection parser integration tests.

use std::{fs, path::PathBuf, time::Duration};

use probe_core::{
    AuthenticationKind, AuthenticationValue, Body, CollectionItem, EnvironmentVariable,
    MultipartValue, RawBodyKind, RequestBody, VariableValue, VariableValueSet, VariableValueType,
    Workspace, WorkspaceItemRef,
};
use probe_opencollection::parse;

fn fixture(name: &str) -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/opencollection")
        .join(name);
    fs::read_to_string(path).unwrap_or_default()
}

#[test]
fn parses_collection_folders_and_metadata() {
    let parsed = parse(&fixture("phase1-bundled.yml")).unwrap();
    let collection = parsed.collection();

    assert_eq!(collection.metadata.name.as_deref(), Some("Pet Store"));
    assert_eq!(
        collection.metadata.summary.as_deref(),
        Some("Requests for the example pet service")
    );
    assert_eq!(collection.metadata.version.as_deref(), Some("2.1.0"));
    assert_eq!(collection.metadata.authors.len(), 1);
    assert_eq!(
        collection
            .metadata
            .authors
            .first()
            .and_then(|author| author.email.as_deref()),
        Some("probe@example.com")
    );
    assert_eq!(collection.items.len(), 2);

    let Some(CollectionItem::Folder(folder)) = collection.items.first() else {
        unreachable!("first item should be a folder");
    };
    assert_eq!(folder.metadata.name.as_deref(), Some("Pets"));
    assert_eq!(folder.metadata.sequence, Some(1.0));
    assert_eq!(folder.items.len(), 1);
}

#[test]
fn parses_http_request_fields_and_settings() {
    let parsed = parse(&fixture("phase1-bundled.yml")).unwrap();
    let collection = parsed.collection();
    let Some(CollectionItem::Folder(folder)) = collection.items.first() else {
        unreachable!("first item should be a folder");
    };
    let Some(CollectionItem::HttpRequest(request)) = folder.items.first() else {
        unreachable!("folder child should be an HTTP request");
    };
    assert_eq!(request.metadata.name.as_deref(), Some("List pets"));
    assert_eq!(request.method.as_deref(), Some("GET"));
    assert_eq!(request.url.as_deref(), Some("https://api.example.com/pets"));
    assert_eq!(request.headers.len(), 2);
    let first_header = request.headers.first().unwrap();
    let second_header = request.headers.get(1).unwrap();
    assert_eq!(first_header.name, "Accept");
    assert!(!first_header.disabled);
    assert!(second_header.disabled);
    assert_eq!(request.query_parameters.len(), 1);
    let query = request.query_parameters.first().unwrap();
    assert_eq!(query.name, "limit");
    assert_eq!(query.value, "25");
    assert_eq!(request.path_parameters.len(), 1);
    let path = request.path_parameters.first().unwrap();
    assert_eq!(path.name, "ownerId");
    assert_eq!(path.value, "42");
    assert_eq!(
        request.settings.timeout,
        Some(Duration::from_micros(2_500_500))
    );
    assert_eq!(request.settings.follow_redirects, Some(false));
    assert_eq!(request.settings.max_redirects, Some(3));
}

#[test]
fn fixtures_round_trip_without_data_loss() {
    for name in [
        "phase1-round-trip.yml",
        "phase1-bodies-auth-environments.yml",
    ] {
        let source = fixture(name);
        let parsed = parse(&source).unwrap();
        let serialized = parsed.to_yaml().unwrap();
        let reparsed = parse(&serialized).unwrap();

        assert_eq!(parsed.collection(), reparsed.collection(), "{name}");

        let before: serde_yaml_ng::Value = serde_yaml_ng::from_str(&source).unwrap();
        let after: serde_yaml_ng::Value = serde_yaml_ng::from_str(&serialized).unwrap();
        assert_eq!(before, after, "{name}");
    }
}

#[test]
fn parses_environment_metadata_and_plain_variables() {
    let parsed = parse(&fixture("phase1-bodies-auth-environments.yml")).unwrap();
    let collection = parsed.collection();

    assert_eq!(collection.environments.len(), 2);
    let development = collection.environments.first().unwrap();
    assert_eq!(development.name, "development");
    assert_eq!(development.color.as_deref(), Some("green"));
    assert_eq!(
        development.dot_env_file_path.as_deref(),
        Some(".env.development")
    );
    assert_eq!(development.variables.len(), 4);
    let Some(EnvironmentVariable::Plain(retries)) = development.variables.get(1) else {
        unreachable!("retries should be a plain variable");
    };
    assert_eq!(
        retries.value,
        Some(VariableValueSet::Single(VariableValue::Typed {
            kind: VariableValueType::Number,
            data: "3".to_owned(),
        }))
    );
}

#[test]
fn parses_environment_variants_and_secrets() {
    let parsed = parse(&fixture("phase1-bodies-auth-environments.yml")).unwrap();
    let collection = parsed.collection();
    let development = collection.environments.first().unwrap();
    let Some(EnvironmentVariable::Plain(region)) = development.variables.get(2) else {
        unreachable!("region should be a plain variable");
    };
    let Some(VariableValueSet::Variants(region_values)) = &region.value else {
        unreachable!("region should have variants");
    };
    assert_eq!(region_values.len(), 2);
    assert!(region_values.first().unwrap().selected);
    let Some(EnvironmentVariable::Secret(secret)) = development.variables.get(3) else {
        unreachable!("apiToken should be secret");
    };
    assert_eq!(secret.name.as_deref(), Some("apiToken"));
    assert_eq!(secret.value_type, Some(VariableValueType::String));
    assert_eq!(
        collection
            .environments
            .get(1)
            .and_then(|environment| environment.extends.as_deref()),
        Some("development")
    );
}

fn parsed_requests() -> Result<Vec<probe_core::HttpRequest>, String> {
    let parsed = parse(&fixture("phase1-bodies-auth-environments.yml"))
        .map_err(|error| error.to_string())?;
    Ok(parsed
        .collection()
        .items
        .iter()
        .filter_map(|item| match item {
            CollectionItem::HttpRequest(request) => Some((**request).clone()),
            _ => None,
        })
        .collect())
}

#[test]
fn parses_bodies_and_authentication_shapes() {
    let requests = parsed_requests().unwrap();
    assert_eq!(requests.len(), 5);
    let first = requests.first().unwrap();
    let second = requests.get(1).unwrap();
    let third = requests.get(2).unwrap();
    let fourth = requests.get(3).unwrap();
    let fifth = requests.get(4).unwrap();
    let Some(RequestBody::Single(Body::Raw(raw))) = &first.body else {
        unreachable!("first request should have a raw body");
    };
    assert_eq!(raw.kind, RawBodyKind::Json);
    assert_eq!(raw.data, r#"{"name":"Milo"}"#);
    let Some(RequestBody::Single(Body::FormUrlEncoded(fields))) = &second.body else {
        unreachable!("second request should have a form body");
    };
    assert_eq!(fields.len(), 2);
    assert!(fields.get(1).unwrap().disabled);
    let Some(RequestBody::Single(Body::Multipart(parts))) = &third.body else {
        unreachable!("third request should have a multipart body");
    };
    assert_eq!(parts.len(), 2);
    assert_eq!(
        parts.get(1).unwrap().value,
        MultipartValue::Multiple(vec![
            "./images/one.png".to_owned(),
            "./images/two.png".to_owned()
        ])
    );
    let Some(RequestBody::Single(Body::File(files))) = &fourth.body else {
        unreachable!("fourth request should have a file body");
    };
    let file = files.first().unwrap();
    assert_eq!(file.file_path, "./archive.zip");
    assert!(file.selected);
    let Some(RequestBody::Variants(variants)) = &fifth.body else {
        unreachable!("fifth request should have body variants");
    };
    assert_eq!(variants.len(), 2);
    assert!(variants.first().unwrap().selected);
}

#[test]
fn parses_request_authentication_shapes() {
    let requests = parsed_requests().unwrap();
    let bearer = requests.first().unwrap().authentication.as_ref().unwrap();
    assert_eq!(bearer.kind, AuthenticationKind::Bearer);
    assert_eq!(
        bearer.properties.get("token"),
        Some(&AuthenticationValue::String("{{apiToken}}".to_owned()))
    );
    assert_eq!(
        requests
            .get(1)
            .and_then(|request| request.authentication.as_ref())
            .map(|auth| &auth.kind),
        Some(&AuthenticationKind::Basic)
    );
    assert_eq!(
        requests
            .get(3)
            .and_then(|request| request.authentication.as_ref())
            .map(|auth| &auth.kind),
        Some(&AuthenticationKind::Inherit)
    );
    let oauth = requests.get(4).unwrap().authentication.as_ref().unwrap();
    assert_eq!(oauth.kind, AuthenticationKind::OAuth2);
    assert_eq!(
        oauth.properties.get("flow"),
        Some(&AuthenticationValue::String(
            "client_credentials".to_owned()
        ))
    );
}

#[test]
fn loads_and_indexes_more_than_one_thousand_requests() {
    let parsed = parse(&fixture("phase2-large-workspace.yml")).unwrap();
    let workspace = Workspace::from_collection(parsed.into_collection());

    assert_eq!(workspace.request_count(), 1_001);
    assert_eq!(workspace.root_items().len(), 1_001);
    let Some(WorkspaceItemRef::Request(last_request)) = workspace.root_items().last() else {
        unreachable!("last root item should be a request");
    };
    assert_eq!(
        workspace
            .request(*last_request)
            .and_then(|request| request.metadata.name.as_deref()),
        Some("Request 1000")
    );
}

#[test]
fn rejects_missing_or_unsupported_collection_headers() {
    for source in [
        "info: { name: Missing version }\nbundled: true\n",
        "opencollection: 1.0.0\nbundled: true\n",
        "opencollection: 1.0.0\ninfo: { name: Missing mode }\n",
        "opencollection: 999.0.0\ninfo: { name: Future }\nbundled: true\n",
    ] {
        assert!(parse(source).is_err(), "unexpectedly accepted:\n{source}");
    }
}

#[test]
fn rejects_invalid_environment_inheritance_during_parse() {
    let source = concat!(
        "opencollection: 1.0.0\n",
        "info: { name: Invalid environments }\n",
        "bundled: true\n",
        "config:\n",
        "  environments:\n",
        "    - { name: development, extends: missing }\n",
    );

    assert!(parse(source).is_err());
}

#[test]
fn parses_request_timeout_and_settings_variants() {
    let source = concat!(
        "opencollection: 1.0.0\n",
        "info: { name: Settings }\n",
        "bundled: true\n",
        "items:\n",
        "  - info: { type: http, name: Inherit timeout }\n",
        "    http: { method: GET }\n",
        "    settings: { timeout: inherit, followRedirects: true, maxRedirects: 2 }\n",
        "  - info: { type: http, name: No timeout }\n",
        "    http: { method: GET }\n",
    );
    let parsed = parse(source).unwrap();
    let collection = parsed.collection();
    let Some(CollectionItem::HttpRequest(first)) = collection.items.first() else {
        unreachable!("first item should be a request");
    };
    assert_eq!(first.settings.timeout, None);
    assert_eq!(first.settings.follow_redirects, Some(true));
    assert_eq!(first.settings.max_redirects, Some(2));
    let Some(CollectionItem::HttpRequest(second)) = collection.items.get(1) else {
        unreachable!("second item should be a request");
    };
    assert_eq!(second.settings.timeout, None);
}

#[test]
fn rejects_invalid_request_timeouts() {
    for timeout in ["-1", "1e309", "true", "not-a-timeout", "\"bogus\""] {
        let source = format!(
            "opencollection: 1.0.0\ninfo: {{ name: Bad }}\nbundled: true\nitems:\n  - info: {{ type: http }}\n    settings: {{ timeout: {timeout} }}\n"
        );
        assert!(parse(&source).is_err(), "accepted timeout {timeout}");
    }
}
