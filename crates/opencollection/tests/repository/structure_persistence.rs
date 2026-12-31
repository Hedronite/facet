use super::*;

fn create_request_op(
    parent: Option<&str>,
    index: Option<usize>,
    name: &str,
    method: Option<&str>,
    url: Option<&str>,
) -> StructureOperation {
    StructureOperation::CreateRequest {
        parent: parent.map(str::to_owned),
        index,
        name: name.to_owned(),
        method: method.map(str::to_owned),
        url: url.map(str::to_owned),
    }
}

fn rename_request_op(selector: &str, name: &str) -> StructureOperation {
    StructureOperation::RenameRequest {
        selector: selector.to_owned(),
        name: name.to_owned(),
    }
}

fn rename_folder_op(selector: &str, name: &str) -> StructureOperation {
    StructureOperation::RenameFolder {
        selector: selector.to_owned(),
        name: name.to_owned(),
    }
}

fn move_request_op(
    selector: &str,
    parent: Option<&str>,
    index: Option<usize>,
) -> StructureOperation {
    StructureOperation::MoveRequest {
        selector: selector.to_owned(),
        parent: parent.map(str::to_owned),
        index,
    }
}

fn move_folder_op(
    selector: &str,
    parent: Option<&str>,
    index: Option<usize>,
) -> StructureOperation {
    StructureOperation::MoveFolder {
        selector: selector.to_owned(),
        parent: parent.map(str::to_owned),
        index,
    }
}

fn create_folder_op(parent: Option<&str>, index: Option<usize>, name: &str) -> StructureOperation {
    StructureOperation::CreateFolder {
        parent: parent.map(str::to_owned),
        index,
        name: name.to_owned(),
    }
}

fn fresh_bundled(suffix: &str) -> Result<(support::TemporaryPath, LoadedWorkspace), String> {
    let path = temporary_path(suffix);
    fs::copy(fixture("phase16-bundled.yml"), &*path).map_err(|error| error.to_string())?;
    let loaded = load_workspace(&path).map_err(|error| error.to_string())?;
    Ok((path, loaded))
}

fn fresh_unbundled(suffix: &str) -> Result<(support::TemporaryPath, LoadedWorkspace), String> {
    let root = temporary_path(suffix);
    copy_directory(&fixture("phase16-unbundled"), &root).map_err(|error| error.to_string())?;
    let loaded = load_workspace(&root).map_err(|error| error.to_string())?;
    Ok((root, loaded))
}

#[test]
fn bundled_structure_create_rename_move_and_folder_survive_reload() {
    let (path, mut loaded) = fresh_bundled("phase16-bundled-edit").unwrap();
    let created = loaded
        .apply_structure(&create_request_op(
            Some("items/1"),
            Some(0),
            "Created",
            Some("PUT"),
            Some("https://example.com/created"),
        ))
        .unwrap();
    assert_eq!(created.selector.as_deref(), Some("items/1/items/0"));
    let renamed = loaded
        .apply_structure(&rename_request_op("items/1/items/0", "Renamed"))
        .unwrap();
    let remap = renamed
        .selector_remaps
        .get("items/1/items/0")
        .map(String::as_str);
    assert_eq!(remap, Some("items/1/items/0"));
    let moved = loaded
        .apply_structure(&move_request_op("items/1/items/0", None, Some(0)))
        .unwrap();
    assert_eq!(moved.selector.as_deref(), Some("items/0"));
    loaded
        .apply_structure(&create_folder_op(None, None, "Empty"))
        .unwrap();
    let delete = StructureOperation::DeleteRequest {
        selector: "items/1".to_owned(),
    };
    loaded.apply_structure(&delete).unwrap();
    let reloaded = load_workspace(&path).unwrap();
    assert_eq!(reloaded.requests().len(), 2);
    let key = reloaded.request_key("items/0").unwrap();
    let renamed = reloaded.workspace().request(key).unwrap();
    assert_eq!(renamed.metadata.name.as_deref(), Some("Renamed"));
    assert_eq!(renamed.method.as_deref(), Some("PUT"));
    assert_eq!(reloaded.folders().len(), 2);
    let saved = fs::read_to_string(&path).unwrap();
    assert!(saved.contains("vendor.example"));
    assert!(saved.contains("x-folder: retained"));
}

#[test]
fn bundled_request_rename_updates_only_renamed_snapshot() {
    let (_path, mut loaded) = fresh_bundled("phase16-bundled-rename-snapshot").unwrap();
    loaded
        .apply_structure(&rename_request_op("items/1/items/0", "Renamed"))
        .unwrap();
    let renamed = loaded
        .workspace()
        .request(loaded.request_key("items/1/items/0").unwrap())
        .unwrap();
    assert_eq!(renamed.metadata.name.as_deref(), Some("Renamed"));
    let alpha = loaded
        .workspace()
        .request(loaded.request_key("items/0").unwrap())
        .unwrap();
    assert_eq!(alpha.metadata.name.as_deref(), Some("Alpha"));
}

#[test]
fn bundled_move_handles_destination_index_shifts() {
    let (path, mut loaded) = fresh_bundled("phase16-bundled-moves").unwrap();
    let moved = loaded
        .apply_structure(&move_request_op("items/0", Some("items/1"), Some(1)))
        .unwrap();
    assert_eq!(moved.selector.as_deref(), Some("items/0/items/1"));
    assert_eq!(
        moved.selector_remaps.get("items/0").map(String::as_str),
        Some("items/0/items/1")
    );
    assert_eq!(
        moved.selector_remaps.get("items/1").map(String::as_str),
        Some("items/0")
    );
    assert_eq!(
        moved
            .selector_remaps
            .get("items/1/items/0")
            .map(String::as_str),
        Some("items/0/items/0")
    );
    let reloaded = load_workspace(&path).unwrap();
    let key = reloaded.request_key("items/0/items/1").unwrap();
    let first = reloaded.workspace().request(key).unwrap();
    assert_eq!(first.metadata.name.as_deref(), Some("Alpha"));
}

#[test]
fn bundled_reorder_preserves_unsaved_request_edits() {
    let (path, mut loaded) = fresh_bundled("phase16-bundled-reorder").unwrap();
    let moved_op = move_request_op("items/0", Some("items/1"), Some(1));
    loaded.apply_structure(&moved_op).unwrap();
    let moved_key = loaded.request_key("items/0/items/1").unwrap();
    loaded.request_mut(moved_key).unwrap().url = Some("https://example.com/unsaved".to_owned());
    let reordered = loaded
        .apply_structure(&StructureOperation::ReorderRequest {
            selector: "items/0/items/1".to_owned(),
            index: 0,
        })
        .unwrap();
    assert_eq!(reordered.selector.as_deref(), Some("items/0/items/0"));
    assert_eq!(
        reordered
            .selector_remaps
            .get("items/0/items/1")
            .map(String::as_str),
        Some("items/0/items/0")
    );
    assert_eq!(
        reordered
            .selector_remaps
            .get("items/0/items/0")
            .map(String::as_str),
        Some("items/0/items/1")
    );
    let key = loaded.request_key("items/0/items/0").unwrap();
    assert_eq!(
        loaded
            .workspace()
            .request(key)
            .and_then(|request| request.url.as_deref()),
        Some("https://example.com/unsaved")
    );
    let reloaded = load_workspace(&path).unwrap();
    let first = reloaded
        .workspace()
        .request(reloaded.request_key("items/0/items/0").unwrap())
        .unwrap();
    assert_eq!(first.metadata.name.as_deref(), Some("Alpha"));
}

#[test]
fn bundled_duplicate_request_copies_request_after_original() {
    let (path, mut loaded) = fresh_bundled("phase16-bundled-duplicate").unwrap();
    let duplicated = loaded
        .apply_structure(&StructureOperation::DuplicateRequest {
            selector: "items/0".to_owned(),
        })
        .unwrap();
    assert_eq!(duplicated.selector.as_deref(), Some("items/1"));
    assert_eq!(
        duplicated
            .selector_remaps
            .get("items/0")
            .map(String::as_str),
        Some("items/0")
    );
    assert_eq!(
        duplicated
            .selector_remaps
            .get("items/1")
            .map(String::as_str),
        Some("items/2")
    );
    assert_eq!(
        duplicated
            .selector_remaps
            .get("items/1/items/0")
            .map(String::as_str),
        Some("items/2/items/0")
    );
    let reloaded = load_workspace(&path).unwrap();
    let copy = reloaded
        .workspace()
        .request(reloaded.request_key("items/1").unwrap())
        .unwrap();
    assert_eq!(copy.metadata.name.as_deref(), Some("Alpha Copied"));
    assert_eq!(copy.method.as_deref(), Some("GET"));
    assert_eq!(copy.url.as_deref(), Some("https://example.com/alpha"));
    let saved = fs::read_to_string(&path).unwrap();
    assert!(saved.contains("x-request: retained"));
}

#[test]
fn bundled_folder_rename_move_reorder_and_delete_survive_reload() {
    let (path, mut loaded) = fresh_bundled("phase16-bundled-folders").unwrap();
    let renamed = loaded
        .apply_structure(&rename_folder_op("items/1", "Renamed"))
        .unwrap();
    assert_eq!(renamed.selector.as_deref(), Some("items/1"));
    let moved = loaded
        .apply_structure(&move_folder_op("items/1", None, Some(0)))
        .unwrap();
    assert_eq!(moved.selector.as_deref(), Some("items/0"));
    let reordered = loaded
        .apply_structure(&StructureOperation::ReorderFolder {
            selector: "items/0".to_owned(),
            index: 1,
        })
        .unwrap();
    assert_eq!(reordered.selector.as_deref(), Some("items/1"));
    assert_eq!(reordered.index, Some(1));
    let created = loaded
        .apply_structure(&create_folder_op(None, None, "Empty"))
        .unwrap();
    assert_eq!(created.selector.as_deref(), Some("items/2"));
    let deleted = loaded
        .apply_structure(&StructureOperation::DeleteFolder {
            selector: "items/2".to_owned(),
        })
        .unwrap();
    assert_eq!(deleted.selector, None);
    let reloaded = load_workspace(&path).unwrap();
    assert_eq!(reloaded.workspace().folder_count(), 1);
    let folder = reloaded.folders().first().unwrap();
    assert_eq!(folder.selector(), "items/1");
    let name = reloaded
        .workspace()
        .folder(folder.key())
        .and_then(|folder| folder.metadata.name.as_deref());
    assert_eq!(name, Some("Renamed"));
}

#[test]
fn unbundled_structure_create_rename_and_move_edits() {
    let (_root, mut loaded) = fresh_unbundled("phase16-unbundled-edit").unwrap();
    let created = loaded
        .apply_structure(&create_request_op(
            Some("group"),
            Some(0),
            "Created Request",
            Some("PATCH"),
            Some("https://example.com/created"),
        ))
        .unwrap();
    assert_eq!(
        created.selector.as_deref(),
        Some("group/created-request.yml")
    );
    let renamed = loaded
        .apply_structure(&rename_request_op(
            "group/created-request.yml",
            "Renamed Request",
        ))
        .unwrap();
    assert_eq!(
        renamed.selector.as_deref(),
        Some("group/renamed-request.yml")
    );
    let folder = loaded
        .apply_structure(&create_folder_op(None, Some(0), "Destination"))
        .unwrap();
    assert_eq!(folder.selector.as_deref(), Some("destination"));
    let moved = loaded
        .apply_structure(&move_request_op(
            "group/renamed-request.yml",
            Some("destination"),
            Some(0),
        ))
        .unwrap();
    assert_eq!(
        moved.selector.as_deref(),
        Some("destination/renamed-request.yml")
    );
}

#[test]
fn unbundled_structure_delete_and_unknown_fields_survive_reload() {
    let (root, mut loaded) = fresh_unbundled("phase16-unbundled-delete").unwrap();
    let unsupported = fs::read(root.join("group/unsupported.yml")).unwrap();
    loaded
        .apply_structure(&StructureOperation::DeleteRequest {
            selector: "alpha.yml".to_owned(),
        })
        .unwrap();
    let reloaded = load_workspace(&root).unwrap();
    assert_eq!(
        reloaded
            .requests()
            .first()
            .map(|request| request.selector()),
        Some("group/nested.yml")
    );
    assert_eq!(
        reloaded.folders().first().map(|folder| folder.selector()),
        Some("group")
    );
    assert!(
        fs::read_to_string(root.join("opencollection.yml"))
            .unwrap()
            .contains("vendor.example")
    );
    assert!(
        fs::read_to_string(root.join("group/folder.yml"))
            .unwrap()
            .contains("x-folder: retained")
    );
    assert_eq!(
        fs::read(root.join("group/unsupported.yml")).unwrap(),
        unsupported
    );
}

#[test]
fn unbundled_folder_edits_survive_reload() {
    let (root, mut loaded) = fresh_unbundled("phase16-unbundled-folders").unwrap();
    loaded
        .apply_structure(&create_folder_op(None, None, "Destination"))
        .unwrap();
    let renamed = loaded
        .apply_structure(&rename_folder_op("group", "Renamed Group"))
        .unwrap();
    assert_eq!(renamed.selector.as_deref(), Some("renamed-group"));
    let moved = loaded
        .apply_structure(&move_folder_op(
            "renamed-group",
            Some("destination"),
            Some(0),
        ))
        .unwrap();
    assert_eq!(moved.selector.as_deref(), Some("destination/renamed-group"));
    assert!(
        loaded
            .request_key("destination/renamed-group/nested.yml")
            .is_some()
    );
    let reordered = loaded
        .apply_structure(&StructureOperation::ReorderFolder {
            selector: "destination".to_owned(),
            index: 0,
        })
        .unwrap();
    assert_eq!(reordered.index, Some(0));
    loaded
        .apply_structure(&StructureOperation::DeleteFolder {
            selector: "destination/renamed-group".to_owned(),
        })
        .unwrap();
    let reloaded = load_workspace(&root).unwrap();
    assert_eq!(
        reloaded.folders().first().map(|folder| folder.selector()),
        Some("destination")
    );
    assert_eq!(reloaded.workspace().folder_count(), 1);
    assert_eq!(reloaded.workspace().request_count(), 1);
}

#[test]
fn unbundled_duplicate_request_copies_request_after_original() {
    let (root, mut loaded) = fresh_unbundled("phase16-unbundled-duplicate").unwrap();
    let duplicated = loaded
        .apply_structure(&StructureOperation::DuplicateRequest {
            selector: "alpha.yml".to_owned(),
        })
        .unwrap();
    assert_eq!(duplicated.selector.as_deref(), Some("alpha-copied.yml"));
    assert_eq!(duplicated.index, Some(1));
    assert_eq!(
        duplicated
            .selector_remaps
            .get("alpha.yml")
            .map(String::as_str),
        Some("alpha.yml")
    );
    let reloaded = load_workspace(&root).unwrap();
    let copy = reloaded
        .workspace()
        .request(reloaded.request_key("alpha-copied.yml").unwrap())
        .unwrap();
    assert_eq!(copy.metadata.name.as_deref(), Some("Alpha Copied"));
    assert_eq!(copy.method.as_deref(), Some("GET"));
    assert_eq!(copy.url.as_deref(), Some("https://example.com/alpha"));
    let saved = fs::read_to_string(root.join("alpha-copied.yml")).unwrap();
    assert!(saved.contains("x-request: retained"));
    assert!(saved.contains("seq: 2"));
}

#[test]
fn structure_edits_reject_reserved_selectors_and_rogue_parents() {
    let (root, mut loaded) = fresh_unbundled("phase16-errors-reserved").unwrap();
    for reserved in ["opencollection.yml", "group/unsupported.yml"] {
        let rejected = loaded
            .apply_structure(&StructureOperation::DeleteRequest {
                selector: reserved.to_owned(),
            })
            .unwrap_err();
        assert!(matches!(
            rejected,
            StructureError::ItemNotFound {
                kind: probe_opencollection::ItemKind::Request,
                ..
            }
        ));
        assert!(root.join(reserved).exists());
    }
    fs::create_dir(root.join("rogue")).unwrap();
    fs::write(
        root.join("rogue/folder.yml"),
        "info: { name: Rogue, type: folder }\n",
    )
    .unwrap();
    let unsupported_parent = loaded
        .apply_structure(&create_request_op(
            Some("rogue"),
            None,
            "Unsafe",
            None,
            None,
        ))
        .unwrap_err();
    assert!(matches!(
        unsupported_parent,
        StructureError::DestinationNotFound(_)
    ));
    assert!(!root.join("rogue/unsafe.yml").exists());
}

#[test]
fn structure_edits_reject_duplicates_descendants_and_external_creation() {
    let (root, mut loaded) = fresh_unbundled("phase16-errors-duplicate").unwrap();
    let duplicate = loaded
        .apply_structure(&create_request_op(None, None, "Alpha", None, None))
        .unwrap_err();
    assert!(matches!(duplicate, StructureError::DuplicateDestination(_)));
    let descendant = loaded
        .apply_structure(&move_folder_op("group", Some("group"), None))
        .unwrap_err();
    assert!(matches!(descendant, StructureError::InvalidDestination(_)));
    fs::write(
        root.join("external.yml"),
        "info: { name: External, type: http }\nhttp: { method: GET }\n",
    )
    .unwrap();
    let external_creation = loaded
        .apply_structure(&create_folder_op(None, None, "Should Conflict"))
        .unwrap_err();
    assert!(matches!(
        external_creation,
        StructureError::ConcurrentModification(_)
    ));
}

#[test]
fn structure_edits_reject_externally_modified_documents() {
    let (root, mut loaded) = fresh_unbundled("phase16-errors-conflict").unwrap();
    let original = fs::read_to_string(root.join("alpha.yml")).unwrap();
    fs::write(
        root.join("alpha.yml"),
        format!("{original}\nexternal: true\n"),
    )
    .unwrap();
    let conflict = loaded
        .apply_structure(&StructureOperation::DeleteRequest {
            selector: "alpha.yml".to_owned(),
        })
        .unwrap_err();
    assert!(matches!(
        conflict,
        StructureError::ConcurrentModification(_)
    ));
    assert!(root.join("alpha.yml").exists());
}
