use std::collections::BTreeMap;

use serde_yaml_ng::Value;

use super::{
    ItemKind, StructureError, StructureOperation, StructureResult, checked_index, ensure_kind,
    folder_value, item, item_mut, items_mut, parse_selector, request_value, selector_for,
    selector_from_path, selector_parent, set_info_field, validate_name,
};

pub(super) fn mutate_bundled(
    document: &mut Value,
    operation: &StructureOperation,
) -> Result<StructureResult, StructureError> {
    match operation {
        StructureOperation::CreateRequest { .. }
        | StructureOperation::CreateFolder { .. }
        | StructureOperation::RenameRequest { .. }
        | StructureOperation::RenameFolder { .. } => mutate_bundled_edit(document, operation),
        StructureOperation::DeleteRequest { .. }
        | StructureOperation::DeleteFolder { .. }
        | StructureOperation::DuplicateRequest { .. } => mutate_bundled_remove(document, operation),
        other => mutate_bundled_reposition(document, other),
    }
}

fn mutate_bundled_edit(
    document: &mut Value,
    operation: &StructureOperation,
) -> Result<StructureResult, StructureError> {
    match operation {
        StructureOperation::CreateRequest { .. } | StructureOperation::CreateFolder { .. } => {
            mutate_bundled_create(document, operation)
        }
        StructureOperation::RenameRequest { .. } | StructureOperation::RenameFolder { .. } => {
            mutate_bundled_rename(document, operation)
        }
        _ => Err(StructureError::InvalidDocument(
            "unexpected bundled edit operation".to_owned(),
        )),
    }
}

fn mutate_bundled_remove(
    document: &mut Value,
    operation: &StructureOperation,
) -> Result<StructureResult, StructureError> {
    match operation {
        StructureOperation::DeleteRequest { .. } | StructureOperation::DeleteFolder { .. } => {
            mutate_bundled_delete(document, operation)
        }
        StructureOperation::DuplicateRequest { selector } => duplicate_bundled(document, selector),
        _ => Err(StructureError::InvalidDocument(
            "unexpected bundled remove operation".to_owned(),
        )),
    }
}

fn mutate_bundled_reposition(
    document: &mut Value,
    operation: &StructureOperation,
) -> Result<StructureResult, StructureError> {
    match operation {
        StructureOperation::MoveRequest { .. } | StructureOperation::MoveFolder { .. } => {
            mutate_bundled_move(document, operation)
        }
        StructureOperation::ReorderRequest { .. } | StructureOperation::ReorderFolder { .. } => {
            mutate_bundled_reorder(document, operation)
        }
        _ => Err(StructureError::InvalidDocument(
            "unexpected bundled reposition operation".to_owned(),
        )),
    }
}

fn mutate_bundled_create(
    document: &mut Value,
    operation: &StructureOperation,
) -> Result<StructureResult, StructureError> {
    match operation {
        StructureOperation::CreateRequest {
            parent,
            index,
            name,
            method,
            url,
        } => create_bundled_request(
            document,
            parent.as_deref(),
            *index,
            name,
            method.clone(),
            url.clone(),
        ),
        StructureOperation::CreateFolder {
            parent,
            index,
            name,
        } => create_bundled_folder(document, parent.as_deref(), *index, name),
        _ => Err(StructureError::InvalidDocument(
            "unexpected bundled create operation".to_owned(),
        )),
    }
}

fn create_bundled_request(
    document: &mut Value,
    parent: Option<&str>,
    index: Option<usize>,
    name: &str,
    method: Option<String>,
    url: Option<String>,
) -> Result<StructureResult, StructureError> {
    validate_name(name)?;
    let parent_path = destination_path(document, parent)?;
    let items = items_mut(document, &parent_path)?;
    let index = checked_index(index, items.len())?;
    items.insert(index, request_value(name, method, url));
    Ok(result(
        ItemKind::Request,
        None,
        parent.map(str::to_owned),
        index,
        &parent_path,
    ))
}

fn create_bundled_folder(
    document: &mut Value,
    parent: Option<&str>,
    index: Option<usize>,
    name: &str,
) -> Result<StructureResult, StructureError> {
    validate_name(name)?;
    let parent_path = destination_path(document, parent)?;
    let items = items_mut(document, &parent_path)?;
    let index = checked_index(index, items.len())?;
    items.insert(index, folder_value(name));
    Ok(result(
        ItemKind::Folder,
        None,
        parent.map(str::to_owned),
        index,
        &parent_path,
    ))
}

fn mutate_bundled_rename(
    document: &mut Value,
    operation: &StructureOperation,
) -> Result<StructureResult, StructureError> {
    let (selector, name, kind) = match operation {
        StructureOperation::RenameRequest { selector, name } => (selector, name, ItemKind::Request),
        StructureOperation::RenameFolder { selector, name } => (selector, name, ItemKind::Folder),
        _ => {
            return Err(StructureError::InvalidDocument(
                "unexpected bundled rename operation".to_owned(),
            ));
        }
    };
    validate_name(name)?;
    rename_bundled(document, selector, kind, name)?;
    let (parent, index) = selector_parent(selector)?;
    Ok(StructureResult {
        kind,
        previous_selector: Some(selector.clone()),
        selector: Some(selector.clone()),
        parent,
        index: Some(index),
        selector_remaps: BTreeMap::new(),
    })
}

fn mutate_bundled_delete(
    document: &mut Value,
    operation: &StructureOperation,
) -> Result<StructureResult, StructureError> {
    match operation {
        StructureOperation::DeleteRequest { selector } => {
            delete_bundled(document, selector, ItemKind::Request)
        }
        StructureOperation::DeleteFolder { selector } => {
            delete_bundled(document, selector, ItemKind::Folder)
        }
        _ => Err(StructureError::InvalidDocument(
            "unexpected bundled delete operation".to_owned(),
        )),
    }
}

fn mutate_bundled_move(
    document: &mut Value,
    operation: &StructureOperation,
) -> Result<StructureResult, StructureError> {
    match operation {
        StructureOperation::MoveRequest {
            selector,
            parent,
            index,
        } => move_bundled(
            document,
            selector.clone(),
            ItemKind::Request,
            parent.as_deref(),
            *index,
        ),
        StructureOperation::MoveFolder {
            selector,
            parent,
            index,
        } => move_bundled(
            document,
            selector.clone(),
            ItemKind::Folder,
            parent.as_deref(),
            *index,
        ),
        _ => Err(StructureError::InvalidDocument(
            "unexpected bundled move operation".to_owned(),
        )),
    }
}

fn mutate_bundled_reorder(
    document: &mut Value,
    operation: &StructureOperation,
) -> Result<StructureResult, StructureError> {
    let (selector, index, kind) = match operation {
        StructureOperation::ReorderRequest { selector, index } => {
            (selector, *index, ItemKind::Request)
        }
        StructureOperation::ReorderFolder { selector, index } => {
            (selector, *index, ItemKind::Folder)
        }
        _ => {
            return Err(StructureError::InvalidDocument(
                "unexpected bundled reorder operation".to_owned(),
            ));
        }
    };
    let (parent, _) = selector_parent(selector)?;
    move_bundled(
        document,
        selector.clone(),
        kind,
        parent.as_deref(),
        Some(index),
    )
}

fn split_selector(path: &[usize]) -> (&[usize], usize) {
    path.split_last()
        .map_or((&[], 0), |(&index, parent)| (parent, index))
}

pub(super) fn move_bundled(
    document: &mut Value,
    selector: String,
    kind: ItemKind,
    parent: Option<&str>,
    requested_index: Option<usize>,
) -> Result<StructureResult, StructureError> {
    let descendant_prefix = format!("{selector}/items/");
    if kind == ItemKind::Folder
        && parent.is_some_and(|destination| {
            destination == selector.as_str() || destination.starts_with(&descendant_prefix)
        })
    {
        return Err(StructureError::InvalidDestination(
            "folder cannot be moved into itself or its descendant".to_owned(),
        ));
    }
    let source_path = parse_selector(&selector)?;
    let (source_parent, source_index) = split_selector(&source_path);
    let mut destination_path = destination_path(document, parent)?;
    let source_items = items_mut(document, source_parent)?;
    let item = source_items
        .get(source_index)
        .ok_or_else(|| StructureError::ItemNotFound {
            kind,
            selector: selector.clone(),
        })?;
    ensure_kind(item, kind, &selector)?;
    let moved_item = source_items.remove(source_index);
    adjust_path_after_removal(&mut destination_path, source_parent, source_index);
    let destination_items = items_mut(document, &destination_path)?;
    let index = checked_index(requested_index, destination_items.len())?;
    destination_items.insert(index, moved_item);
    let actual_parent = selector_from_path(&destination_path);
    Ok(result(
        kind,
        Some(selector),
        actual_parent,
        index,
        &destination_path,
    ))
}

pub(super) fn adjust_path_after_removal(
    destination_path: &mut [usize],
    source_parent: &[usize],
    source_index: usize,
) {
    if destination_path.get(..source_parent.len()) == Some(source_parent)
        && let Some(target) = destination_path.get_mut(source_parent.len())
        && *target > source_index
    {
        *target -= 1;
    }
}

pub(super) fn delete_bundled(
    document: &mut Value,
    selector: &str,
    kind: ItemKind,
) -> Result<StructureResult, StructureError> {
    let path = parse_selector(selector)?;
    let (parent_path, index) = split_selector(&path);
    let items = items_mut(document, parent_path)?;
    let item = items
        .get(index)
        .ok_or_else(|| StructureError::ItemNotFound {
            kind,
            selector: selector.to_owned(),
        })?;
    ensure_kind(item, kind, selector)?;
    items.remove(index);
    let (parent, _) = selector_parent(selector)?;
    Ok(StructureResult {
        kind,
        previous_selector: Some(selector.to_owned()),
        selector: None,
        parent,
        index: None,
        selector_remaps: BTreeMap::new(),
    })
}

pub(super) fn duplicate_bundled(
    document: &mut Value,
    selector: &str,
) -> Result<StructureResult, StructureError> {
    let path = parse_selector(selector)?;
    let (parent_path, index) = split_selector(&path);
    let mut duplicate = item(document, &path)
        .ok_or_else(|| StructureError::ItemNotFound {
            kind: ItemKind::Request,
            selector: selector.to_owned(),
        })?
        .clone();
    ensure_kind(&duplicate, ItemKind::Request, selector)?;
    let name = copied_request_name(&duplicate)?;
    set_info_field(&mut duplicate, "name", Value::String(name))?;
    let items = items_mut(document, parent_path)?;
    let insertion_index = index + 1;
    items.insert(insertion_index, duplicate);
    Ok(result(
        ItemKind::Request,
        None,
        selector_from_path(parent_path),
        insertion_index,
        parent_path,
    ))
}

pub(super) fn rename_bundled(
    document: &mut Value,
    selector: &str,
    kind: ItemKind,
    name: &str,
) -> Result<(), StructureError> {
    let path = parse_selector(selector)?;
    let item = item_mut(document, &path).ok_or_else(|| StructureError::ItemNotFound {
        kind,
        selector: selector.to_owned(),
    })?;
    ensure_kind(item, kind, selector)?;
    set_info_field(item, "name", Value::String(name.to_owned()))
}

pub(super) fn copied_request_name(value: &Value) -> Result<String, StructureError> {
    let original = value
        .get("info")
        .and_then(|info| info.get("name"))
        .and_then(Value::as_str)
        .unwrap_or("Untitled request");
    let name = format!("{original} Copied");
    validate_name(&name)?;
    Ok(name)
}

pub(super) fn destination_path(
    document: &Value,
    selector: Option<&str>,
) -> Result<Vec<usize>, StructureError> {
    let Some(selector) = selector else {
        return Ok(Vec::new());
    };
    let path = parse_selector(selector)?;
    let item = item(document, &path)
        .ok_or_else(|| StructureError::DestinationNotFound(selector.to_owned()))?;
    ensure_kind(item, ItemKind::Folder, selector)
        .map_err(|_| StructureError::DestinationNotFound(selector.to_owned()))?;
    Ok(path)
}

pub(super) fn result(
    kind: ItemKind,
    previous_selector: Option<String>,
    parent: Option<String>,
    index: usize,
    parent_path: &[usize],
) -> StructureResult {
    StructureResult {
        kind,
        previous_selector,
        selector: Some(selector_for(parent_path, index)),
        parent,
        index: Some(index),
        selector_remaps: BTreeMap::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn fixture_document() -> Value {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/fixtures/opencollection/phase16-bundled.yml");
        let source = std::fs::read_to_string(path).unwrap();
        serde_yaml_ng::from_str(&source).unwrap()
    }

    #[test]
    fn move_folder_rejects_self_destination_and_missing_items() {
        let mut document = fixture_document();
        let error = move_bundled(
            &mut document,
            "items/1".to_owned(),
            ItemKind::Folder,
            Some("items/1"),
            None,
        )
        .unwrap_err();
        assert!(matches!(error, StructureError::InvalidDestination(_)));
        let error = delete_bundled(&mut document, "items/9", ItemKind::Request).unwrap_err();
        assert!(matches!(error, StructureError::ItemNotFound { .. }));
        let error = move_bundled(
            &mut document,
            "items/9".to_owned(),
            ItemKind::Request,
            None,
            None,
        )
        .unwrap_err();
        assert!(matches!(error, StructureError::ItemNotFound { .. }));
        assert_eq!(split_selector(&[]), (&[][..], 0));
        let error = delete_bundled(&mut document, "items/1", ItemKind::Request).unwrap_err();
        assert!(matches!(error, StructureError::ItemNotFound { .. }));
    }

    #[test]
    fn duplicate_and_rename_missing_or_wrong_kind_errors() {
        let mut document = fixture_document();
        let error = duplicate_bundled(&mut document, "items/9").unwrap_err();
        assert!(matches!(error, StructureError::ItemNotFound { .. }));
        let error = duplicate_bundled(&mut document, "items/1").unwrap_err();
        assert!(matches!(error, StructureError::ItemNotFound { .. }));
        let error = rename_bundled(&mut document, "items/9", ItemKind::Request, "X").unwrap_err();
        assert!(matches!(error, StructureError::ItemNotFound { .. }));
        let error = rename_bundled(&mut document, "items/1", ItemKind::Request, "X").unwrap_err();
        assert!(matches!(error, StructureError::ItemNotFound { .. }));
    }

    #[test]
    fn bundled_dispatch_rejects_mismatched_operations() {
        let mut document = fixture_document();
        let delete = StructureOperation::DeleteRequest {
            selector: "items/0".to_owned(),
        };
        assert!(mutate_bundled_create(&mut document, &delete).is_err());
        assert!(mutate_bundled_rename(&mut document, &delete).is_err());
        assert!(mutate_bundled_move(&mut document, &delete).is_err());
        assert!(mutate_bundled_reorder(&mut document, &delete).is_err());
        let create = StructureOperation::CreateRequest {
            parent: None,
            index: None,
            name: "Created".to_owned(),
            method: None,
            url: None,
        };
        assert!(mutate_bundled_delete(&mut document, &create).is_err());
        assert!(mutate_bundled_edit(&mut document, &delete).is_err());
        assert!(mutate_bundled_remove(&mut document, &create).is_err());
        assert!(mutate_bundled_reposition(&mut document, &delete).is_err());
    }

    #[test]
    fn adjust_path_after_removal_leaves_equal_and_less_indices() {
        let mut path = vec![1usize, 2];
        adjust_path_after_removal(&mut path, &[1], 2);
        assert_eq!(path, vec![1, 2]);
        let mut path = vec![1usize, 3];
        adjust_path_after_removal(&mut path, &[1], 2);
        assert_eq!(path, vec![1, 2]);
        let mut path = vec![1usize, 1];
        adjust_path_after_removal(&mut path, &[1], 2);
        assert_eq!(path, vec![1, 1]);
        let mut path = vec![2usize, 5];
        adjust_path_after_removal(&mut path, &[1], 2);
        assert_eq!(path, vec![2, 5]);
    }

    #[test]
    fn empty_selector_guards_return_invalid_document() {
        let mut document = fixture_document();
        assert!(matches!(
            delete_bundled(&mut document, "", ItemKind::Request),
            Err(StructureError::InvalidDestination(_))
        ));
    }
}
