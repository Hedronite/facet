use super::*;

#[test]
fn creates_a_bundled_workspace_from_a_domain_collection_without_overwriting() {
    let path = temporary_path("domain-import.yml");
    let collection = Collection {
        metadata: CollectionMetadata {
            name: Some("Imported Pets".to_owned()),
            ..CollectionMetadata::default()
        },
        items: vec![CollectionItem::HttpRequest(Box::new(HttpRequest {
            metadata: ItemMetadata {
                name: Some("List pets".to_owned()),
                ..ItemMetadata::default()
            },
            method: Some("GET".to_owned()),
            url: Some("https://example.com/pets".to_owned()),
            ..HttpRequest::default()
        }))],
        ..Collection::default()
    };

    let loaded = create_bundled_workspace_from_collection(&path, &collection).unwrap();
    assert_eq!(loaded.workspace().request_count(), 1);
    assert_eq!(
        loaded.workspace().metadata().name.as_deref(),
        Some("Imported Pets")
    );
    let saved = fs::read_to_string(&path).unwrap();
    assert!(saved.contains("opencollection: 1.0.0"));
    assert!(saved.contains("name: List pets"));

    let error = create_bundled_workspace_from_collection(&path, &collection).unwrap_err();
    assert!(matches!(error, CreateError::AlreadyExists(_)));
    fs::remove_file(path).unwrap();
}

#[test]
fn loads_bundled_file_with_structural_selectors() {
    let loaded = load_workspace(fixture("phase1-bundled.yml")).unwrap();
    let selectors: Vec<_> = loaded
        .requests()
        .iter()
        .map(|request| request.selector())
        .collect();

    assert_eq!(selectors, ["items/0/items/0", "items/1"]);
    let key = loaded.request_key("items/0/items/0").unwrap();
    assert_eq!(
        loaded
            .workspace()
            .request(key)
            .and_then(|request| request.metadata.name.as_deref()),
        Some("List pets")
    );
    let folder = loaded.folders().first().unwrap();
    assert_eq!(folder.selector(), "items/0");
    assert_eq!(loaded.folder_selector(folder.key()), Some("items/0"));
}

#[test]
fn loads_unbundled_directory_with_relative_path_selectors() {
    let loaded = load_workspace(fixture("unbundled")).unwrap();
    let selectors: Vec<_> = loaded
        .requests()
        .iter()
        .map(|request| request.selector())
        .collect();

    assert_eq!(selectors, ["health.yml", "users/list-users.yml"]);
    assert_eq!(loaded.workspace().request_count(), 2);
    assert_eq!(loaded.workspace().folder_count(), 1);
    let folder = loaded.folders().first().unwrap();
    assert_eq!(folder.selector(), "users");
    assert_eq!(loaded.folder_key("users"), Some(folder.key()));
    assert_eq!(loaded.workspace().environments().len(), 1);
    assert_eq!(
        loaded
            .workspace()
            .environments()
            .first()
            .map(|environment| environment.name.as_str()),
        Some("development")
    );
}

#[test]
fn unbundled_loader_preserves_valid_dot_probe_items() {
    let root = temporary_path("dot-probe-items");
    copy_directory(&fixture("phase16-unbundled"), &root).unwrap();
    let folder = root.join(".probe-visible");
    fs::create_dir(&folder).unwrap();
    fs::write(
        folder.join("folder.yml"),
        "info: { name: Visible folder, type: folder }\n",
    )
    .unwrap();
    fs::write(
        root.join(".probe-visible.yml"),
        "info: { name: Visible request, type: http }\nhttp: { method: GET }\n",
    )
    .unwrap();

    let loaded = load_workspace(&root).unwrap();

    assert_eq!(loaded.workspace().folder_count(), 2);
    assert_eq!(loaded.workspace().request_count(), 3);
    assert!(loaded.folder_key(".probe-visible").is_some());
    assert!(loaded.request_key(".probe-visible.yml").is_some());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn bundled_selector_uses_source_position_when_unsupported_items_are_skipped() {
    let loaded = load_workspace(fixture("phase3-bundled-selectors.yml")).unwrap();

    assert_eq!(loaded.requests().len(), 1);
    assert_eq!(
        loaded.requests().first().map(|request| request.selector()),
        Some("items/1")
    );
}

#[test]
fn loads_bundled_workspace_from_yaml_source() {
    let source = std::fs::read_to_string(fixture("phase1-bundled.yml")).unwrap();
    let loaded = load_workspace_from_str(&source).unwrap();

    let selectors: Vec<_> = loaded
        .requests()
        .iter()
        .map(|request| request.selector())
        .collect();
    assert_eq!(selectors, ["items/0/items/0", "items/1"]);
}

#[test]
fn bundled_update_save_reload_preserves_unknown_fields() {
    let path = temporary_path("bundled.yml");
    fs::copy(fixture("phase1-round-trip.yml"), &path).unwrap();
    let mut loaded = load_workspace(&path).unwrap();

    loaded
        .update_request(
            "items/0",
            &RequestUpdate {
                method: Some("PUT".to_owned()),
                url: Some("https://api.example.com/pets/42".to_owned()),
                ..RequestUpdate::default()
            },
        )
        .unwrap();
    loaded
        .update_request(
            "items/0",
            &RequestUpdate {
                name: Some("Replace pet".to_owned()),
                ..RequestUpdate::default()
            },
        )
        .unwrap();

    let reloaded = load_workspace(&path).unwrap();
    let key = reloaded.request_key("items/0").unwrap();
    let request = reloaded.workspace().request(key).unwrap();
    assert_eq!(request.metadata.name.as_deref(), Some("Replace pet"));
    assert_eq!(request.method.as_deref(), Some("PUT"));
    assert_eq!(
        request.url.as_deref(),
        Some("https://api.example.com/pets/42")
    );

    let saved = fs::read_to_string(&path).unwrap();
    assert!(saved.contains("vendor.example"));
    assert!(saved.contains("description: Creates a pet"));
    assert!(saved.contains("runtime:"));
    assert!(saved.contains("encodeUrl: true"));
    fs::remove_file(path).unwrap();
}

fn desktop_update() -> RequestUpdate {
    let mut properties = std::collections::BTreeMap::new();
    properties.insert(
        "username".to_owned(),
        AuthenticationValue::String("probe".to_owned()),
    );
    RequestUpdate {
        method: Some("PATCH".to_owned()),
        url: Some("https://api.example.com/pets/42".to_owned()),
        headers: Some(vec![Header {
            name: "X-Probe".to_owned(),
            value: "desktop".to_owned(),
            disabled: true,
        }]),
        query_parameters: Some(vec![QueryParameter {
            name: "preview".to_owned(),
            value: "true".to_owned(),
            disabled: false,
        }]),
        path_parameters: Some(vec![QueryParameter {
            name: "petId".to_owned(),
            value: "42".to_owned(),
            disabled: false,
        }]),
        body: Some(Some(RequestBody::Single(Body::FormUrlEncoded(vec![
            FormField {
                name: "name".to_owned(),
                value: "Milo".to_owned(),
                disabled: false,
            },
        ])))),
        authentication: Some(Some(Authentication {
            kind: AuthenticationKind::Basic,
            properties,
        })),
        ..RequestUpdate::default()
    }
}

fn assert_desktop_request(request: &probe_core::HttpRequest) {
    assert_eq!(request.method.as_deref(), Some("PATCH"), "method");
    assert!(!request.headers.is_empty(), "missing header");
    if let Some(header) = request.headers.first() {
        assert_eq!(header.name, "X-Probe", "header name");
        assert!(header.disabled, "header disabled");
    }
    assert!(!request.query_parameters.is_empty(), "missing query");
    if let Some(query) = request.query_parameters.first() {
        assert_eq!(query.name, "preview", "query name");
    }
    assert!(!request.path_parameters.is_empty(), "missing path");
    if let Some(path) = request.path_parameters.first() {
        assert_eq!(path.name, "petId", "path name");
        assert_eq!(path.value, "42", "path value");
    }
    assert!(
        matches!(
            request.body,
            Some(RequestBody::Single(Body::FormUrlEncoded(_)))
        ),
        "body shape"
    );
    assert_eq!(
        request.authentication.as_ref().map(|auth| &auth.kind),
        Some(&AuthenticationKind::Basic),
        "authentication kind"
    );
}

#[test]
fn desktop_editable_fields_survive_a_prepared_save_and_reload() {
    let path = temporary_path("desktop-fields.yml");
    fs::copy(fixture("phase1-round-trip.yml"), &path).unwrap();
    let mut loaded = load_workspace(&path).unwrap();
    let prepared = loaded
        .prepare_request_save("items/0", desktop_update())
        .unwrap();
    let completed = prepared.execute().unwrap();
    loaded.complete_request_save(completed);

    let reloaded = load_workspace(&path).unwrap();
    let key = reloaded.request_key("items/0").unwrap();
    let request = reloaded.workspace().request(key).unwrap();
    assert_desktop_request(request);
    let saved = fs::read_to_string(&path).unwrap();
    assert!(saved.contains("vendor.example"));
    assert!(saved.contains("description: Payload media type"));
    fs::remove_file(path).unwrap();
}

#[test]
fn every_supported_body_and_authentication_shape_survives_desktop_style_saves() {
    let path = temporary_path("desktop-body-shapes.yml");
    fs::copy(fixture("phase1-bodies-auth-environments.yml"), &path).unwrap();
    let mut loaded = load_workspace(&path).unwrap();
    let snapshots: Vec<_> = loaded
        .requests()
        .iter()
        .map(|located| {
            (
                located.selector().to_owned(),
                loaded.workspace().request(located.key()).unwrap().clone(),
            )
        })
        .collect();

    for (selector, request) in &snapshots {
        let update = RequestUpdate {
            method: request.method.clone(),
            url: request.url.clone(),
            headers: Some(request.headers.clone()),
            query_parameters: Some(request.query_parameters.clone()),
            path_parameters: Some(request.path_parameters.clone()),
            body: Some(request.body.clone()),
            authentication: Some(request.authentication.clone()),
            ..RequestUpdate::default()
        };
        let saved = loaded
            .prepare_request_save(selector, update)
            .unwrap()
            .execute()
            .unwrap();
        loaded.complete_request_save(saved);
    }

    let reloaded = load_workspace(&path).unwrap();
    for (selector, expected) in snapshots {
        let actual = reloaded
            .workspace()
            .request(reloaded.request_key(&selector).unwrap())
            .unwrap();
        assert_eq!(actual, &expected, "request {selector} changed after save");
    }
    fs::remove_file(path).unwrap();
}

#[test]
fn updates_a_nested_bundled_request_by_structural_locator() {
    let path = temporary_path("nested-bundled.yml");
    fs::copy(fixture("phase1-bundled.yml"), &path).unwrap();
    let mut loaded = load_workspace(&path).unwrap();

    loaded
        .update_request(
            "items/0/items/0",
            &RequestUpdate {
                url: Some("https://api.example.com/v2/pets".to_owned()),
                ..RequestUpdate::default()
            },
        )
        .unwrap();

    let reloaded = load_workspace(&path).unwrap();
    let key = reloaded.request_key("items/0/items/0").unwrap();
    assert_eq!(
        reloaded
            .workspace()
            .request(key)
            .and_then(|request| request.url.as_deref()),
        Some("https://api.example.com/v2/pets")
    );
    let saved = fs::read_to_string(&path).unwrap();
    assert!(saved.contains("name: ownerId"));
    assert!(saved.contains("type: path"));
    fs::remove_file(path).unwrap();
}

#[test]
fn unbundled_update_preserves_request_extensions() {
    let root = temporary_path("unbundled");
    fs::create_dir(&root).unwrap();
    fs::write(
        root.join("opencollection.yml"),
        "opencollection: 1.0.0\ninfo:\n  name: Persistence\nbundled: false\n",
    )
    .unwrap();
    fs::write(
        root.join("health.yml"),
        concat!(
            "info:\n  name: Health\n  type: http\n",
            "http:\n  method: GET\n  url: https://example.com/health\n",
            "extensions:\n  vendor.example:\n    color: blue\n",
        ),
    )
    .unwrap();
    let mut loaded = load_workspace(&root).unwrap();

    loaded
        .update_request(
            "health.yml",
            &RequestUpdate {
                url: Some("https://example.com/ready".to_owned()),
                ..RequestUpdate::default()
            },
        )
        .unwrap();

    let reloaded = load_workspace(&root).unwrap();
    let key = reloaded.request_key("health.yml").unwrap();
    assert_eq!(
        reloaded
            .workspace()
            .request(key)
            .and_then(|request| request.url.as_deref()),
        Some("https://example.com/ready")
    );
    let saved = fs::read_to_string(root.join("health.yml")).unwrap();
    assert!(saved.contains("vendor.example"));
    assert!(saved.contains("color: blue"));
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn refuses_to_overwrite_an_externally_modified_document() {
    let path = temporary_path("conflict.yml");
    fs::copy(fixture("phase1-round-trip.yml"), &path).unwrap();
    let mut loaded = load_workspace(&path).unwrap();
    let mut external = fs::read_to_string(&path).unwrap();
    external.push_str("external: true\n");
    fs::write(&path, &external).unwrap();

    let error = loaded
        .update_request(
            "items/0",
            &RequestUpdate {
                url: Some("https://should-not-be-written.example".to_owned()),
                ..RequestUpdate::default()
            },
        )
        .unwrap_err();

    assert!(matches!(error, SaveError::ConcurrentModification(_)));
    assert_eq!(fs::read_to_string(&path).unwrap(), external);
    let key = loaded.request_key("items/0").unwrap();
    assert_eq!(
        loaded
            .workspace()
            .request(key)
            .and_then(|request| request.url.as_deref()),
        Some("https://should-not-be-written.example")
    );
    fs::remove_file(path).unwrap();
}

#[test]
fn independently_loaded_writers_detect_the_first_save() {
    let path = temporary_path("two-writers.yml");
    fs::copy(fixture("phase1-round-trip.yml"), &path).unwrap();
    let mut first = load_workspace(&path).unwrap();
    let mut second = load_workspace(&path).unwrap();

    first
        .update_request(
            "items/0",
            &RequestUpdate {
                name: Some("First writer".to_owned()),
                ..RequestUpdate::default()
            },
        )
        .unwrap();
    let error = second
        .update_request(
            "items/0",
            &RequestUpdate {
                name: Some("Second writer".to_owned()),
                ..RequestUpdate::default()
            },
        )
        .unwrap_err();

    assert!(matches!(error, SaveError::ConcurrentModification(_)));
    assert!(
        fs::read_to_string(&path)
            .unwrap()
            .contains("name: First writer")
    );
    fs::remove_file(path).unwrap();
}

#[cfg(unix)]
#[test]
fn bundled_update_preserves_a_symlink_and_updates_its_target() {
    use std::os::unix::fs::symlink;

    let target = temporary_path("symlink-target.yml");
    let link = temporary_path("symlink.yml");
    fs::copy(fixture("phase1-round-trip.yml"), &target).unwrap();
    symlink(&target, &link).unwrap();
    let mut loaded = load_workspace(&link).unwrap();

    loaded
        .update_request(
            "items/0",
            &RequestUpdate {
                name: Some("Updated through symlink".to_owned()),
                ..RequestUpdate::default()
            },
        )
        .unwrap();

    assert!(
        fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert!(
        fs::read_to_string(&target)
            .unwrap()
            .contains("name: Updated through symlink")
    );
    fs::remove_file(link).unwrap();
    fs::remove_file(target).unwrap();
}

#[test]
fn rejects_a_bundled_flag_that_disagrees_with_the_source_kind() {
    let error = load_workspace_from_str(
        "opencollection: 1.0.0\ninfo: { name: Wrong mode }\nbundled: false\n",
    )
    .unwrap_err();

    assert!(matches!(
        error,
        probe_opencollection::LoadError::InvalidMode { .. }
    ));
}

#[test]
fn rejects_empty_and_missing_request_updates() {
    let path = temporary_path("empty-update.yml");
    fs::copy(fixture("phase1-round-trip.yml"), &path).unwrap();
    let mut loaded = load_workspace(&path).unwrap();
    let empty = loaded
        .update_request("items/0", &RequestUpdate::default())
        .unwrap_err();
    assert!(matches!(empty, SaveError::EmptyUpdate));
    let missing = loaded
        .update_request(
            "items/99",
            &RequestUpdate {
                name: Some("Missing".to_owned()),
                ..RequestUpdate::default()
            },
        )
        .unwrap_err();
    assert!(matches!(missing, SaveError::RequestNotFound(_)));
    let prepare_empty = loaded
        .prepare_request_save("items/0", RequestUpdate::default())
        .unwrap_err();
    assert!(matches!(prepare_empty, SaveError::EmptyUpdate));
    fs::remove_file(path).unwrap();
}

#[test]
fn rejects_read_only_and_missing_prepared_request_updates() {
    let source = fs::read_to_string(fixture("phase1-round-trip.yml")).unwrap();
    let mut memory = load_workspace_from_str(&source).unwrap();
    let read_only = memory
        .update_request(
            "items/0",
            &RequestUpdate {
                name: Some("Read only".to_owned()),
                ..RequestUpdate::default()
            },
        )
        .unwrap_err();
    assert!(matches!(read_only, SaveError::ReadOnlySource));
    let prepare_read_only = memory
        .prepare_request_save(
            "items/0",
            RequestUpdate {
                name: Some("Read only".to_owned()),
                ..RequestUpdate::default()
            },
        )
        .unwrap_err();
    assert!(matches!(prepare_read_only, SaveError::ReadOnlySource));
    let prepare_missing = memory
        .prepare_request_save(
            "items/99",
            RequestUpdate {
                name: Some("Missing".to_owned()),
                ..RequestUpdate::default()
            },
        )
        .unwrap_err();
    assert!(matches!(prepare_missing, SaveError::RequestNotFound(_)));
}
