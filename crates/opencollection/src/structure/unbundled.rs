use std::{
    collections::BTreeMap,
    fs, io,
    path::{Path, PathBuf},
};

use serde_yaml_ng::Value;

use super::bundled::copied_request_name;
use super::filesystem::{direct_children, reorder_directories};
use super::{
    ItemKind, StructureError, StructureOperation, StructureResult, create_atomic,
    destination_directory, ensure_absent, ensure_kind, existing_path, io_error, item_config,
    item_value, relative_parent, request_value, set_info_field, slug, unbundled_result,
    unique_suffix, validate_name,
};

pub(super) fn mutate_unbundled(
    root: &Path,
    operation: &StructureOperation,
) -> Result<StructureResult, StructureError> {
    match operation {
        StructureOperation::CreateRequest { .. } | StructureOperation::CreateFolder { .. } => {
            create_unbundled(root, operation)
        }
        StructureOperation::RenameRequest { .. }
        | StructureOperation::RenameFolder { .. }
        | StructureOperation::DeleteRequest { .. }
        | StructureOperation::DeleteFolder { .. }
        | StructureOperation::DuplicateRequest { .. } => manage_unbundled(root, operation),
        StructureOperation::MoveRequest { .. } | StructureOperation::MoveFolder { .. } => {
            move_unbundled_operation(root, operation)
        }
        StructureOperation::ReorderRequest { .. } | StructureOperation::ReorderFolder { .. } => {
            reorder_unbundled_operation(root, operation)
        }
    }
}

fn invalid_operation() -> StructureError {
    StructureError::InvalidDocument("unexpected unbundled structure operation".to_owned())
}

fn create_unbundled(
    root: &Path,
    operation: &StructureOperation,
) -> Result<StructureResult, StructureError> {
    match operation {
        StructureOperation::CreateRequest {
            parent,
            index,
            name,
            method,
            url,
        } => create_unbundled_request(
            root,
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
        } => create_unbundled_folder(root, parent.as_deref(), *index, name),
        _ => Err(invalid_operation()),
    }
}

fn manage_unbundled(
    root: &Path,
    operation: &StructureOperation,
) -> Result<StructureResult, StructureError> {
    match operation {
        StructureOperation::RenameRequest { selector, name } => {
            rename_unbundled(root, selector.clone(), ItemKind::Request, name.clone())
        }
        StructureOperation::RenameFolder { selector, name } => {
            rename_unbundled(root, selector.clone(), ItemKind::Folder, name.clone())
        }
        StructureOperation::DeleteRequest { selector } => {
            delete_unbundled(root, selector.clone(), ItemKind::Request)
        }
        StructureOperation::DeleteFolder { selector } => {
            delete_unbundled(root, selector.clone(), ItemKind::Folder)
        }
        StructureOperation::DuplicateRequest { selector } => duplicate_unbundled(root, selector),
        _ => Err(invalid_operation()),
    }
}

fn move_unbundled_operation(
    root: &Path,
    operation: &StructureOperation,
) -> Result<StructureResult, StructureError> {
    match operation {
        StructureOperation::MoveRequest {
            selector,
            parent,
            index,
        } => move_unbundled(root, selector, ItemKind::Request, parent.as_deref(), *index),
        StructureOperation::MoveFolder {
            selector,
            parent,
            index,
        } => move_unbundled(root, selector, ItemKind::Folder, parent.as_deref(), *index),
        _ => Err(invalid_operation()),
    }
}

fn reorder_unbundled_operation(
    root: &Path,
    operation: &StructureOperation,
) -> Result<StructureResult, StructureError> {
    match operation {
        StructureOperation::ReorderRequest { selector, index } => {
            reorder_unbundled(root, selector, ItemKind::Request, *index)
        }
        StructureOperation::ReorderFolder { selector, index } => {
            reorder_unbundled(root, selector, ItemKind::Folder, *index)
        }
        _ => Err(invalid_operation()),
    }
}

fn first_reorder_index(indices: &[usize]) -> Result<usize, StructureError> {
    indices
        .first()
        .copied()
        .ok_or_else(|| StructureError::InvalidDocument("reorder plan returned no index".to_owned()))
}

#[derive(Clone, Copy)]
enum CreatedTarget {
    File,
    Directory,
}

fn cleanup_failed_creation(
    path: &Path,
    target: CreatedTarget,
    label: &str,
    error: StructureError,
) -> StructureError {
    let cleanup = match target {
        CreatedTarget::Directory => fs::remove_dir_all(path),
        CreatedTarget::File => fs::remove_file(path),
    };
    match cleanup {
        Ok(()) => error,
        Err(cleanup) => StructureError::RecoveryRequired(format!(
            "could not remove failed {label} {}: {cleanup}",
            path.display()
        )),
    }
}

fn create_unbundled_request(
    root: &Path,
    parent: Option<&str>,
    index: Option<usize>,
    name: &str,
    method: Option<String>,
    url: Option<String>,
) -> Result<StructureResult, StructureError> {
    validate_name(name)?;
    let directory = destination_directory(root, parent)?;
    let path = directory.join(format!("{}.yml", slug(name)?));
    ensure_absent(root, &path)?;
    let contents = serde_yaml_ng::to_string(&request_value(name, method, url))
        .map_err(|error| StructureError::InvalidDocument(error.to_string()))?;
    create_atomic(&path, contents.as_bytes())?;
    let index = match reorder_directories(&[(&directory, Some((&path, index)))]) {
        Ok(indices) => first_reorder_index(&indices)?,
        Err(error) => {
            return Err(cleanup_failed_creation(
                &path,
                CreatedTarget::File,
                "request creation",
                error,
            ));
        }
    };
    Ok(unbundled_result(
        root,
        ItemKind::Request,
        None,
        &path,
        index,
    ))
}

fn create_unbundled_folder(
    root: &Path,
    parent: Option<&str>,
    index: Option<usize>,
    name: &str,
) -> Result<StructureResult, StructureError> {
    validate_name(name)?;
    let directory = destination_directory(root, parent)?;
    let path = directory.join(slug(name)?);
    ensure_absent(root, &path)?;
    fs::create_dir(&path).map_err(|source| io_error(&path, source))?;
    let config = path.join("folder.yml");
    let contents = serde_yaml_ng::to_string(&item_value(name, "folder", None))
        .map_err(|error| StructureError::InvalidDocument(error.to_string()))?;
    if let Err(error) = create_atomic(&config, contents.as_bytes()) {
        return Err(cleanup_failed_creation(
            &path,
            CreatedTarget::Directory,
            "folder creation",
            error,
        ));
    }
    let index = match reorder_directories(&[(&directory, Some((&path, index)))]) {
        Ok(indices) => first_reorder_index(&indices)?,
        Err(error) => {
            return Err(cleanup_failed_creation(
                &path,
                CreatedTarget::Directory,
                "folder creation",
                error,
            ));
        }
    };
    Ok(unbundled_result(root, ItemKind::Folder, None, &path, index))
}

pub(super) fn reorder_unbundled(
    root: &Path,
    selector: &str,
    kind: ItemKind,
    index: usize,
) -> Result<StructureResult, StructureError> {
    let path = existing_path(root, selector, kind)?;
    let parent = parent_of(&path)?;
    let indices = reorder_directories(&[(parent, Some((&path, Some(index))))])?;
    Ok(unbundled_result(
        root,
        kind,
        Some(selector.to_owned()),
        &path,
        first_reorder_index(&indices)?,
    ))
}

pub(super) fn rename_unbundled(
    root: &Path,
    selector: String,
    kind: ItemKind,
    name: String,
) -> Result<StructureResult, StructureError> {
    validate_name(&name)?;
    let old = existing_path(root, &selector, kind)?;
    let parent = parent_of(&old)?;
    let index = direct_children(parent)?
        .iter()
        .position(|child| child.path == old)
        .ok_or_else(|| {
            StructureError::InvalidDocument(
                "validated item is missing from its directory".to_owned(),
            )
        })?;
    let extension = (kind == ItemKind::Request).then_some("yml");
    let mut new = parent.join(slug(&name)?);
    if let Some(extension) = extension {
        new.set_extension(extension);
    }
    let original = read_item_bytes(&item_config(&old, kind))?;
    if new != old {
        ensure_absent(root, &new)?;
        fs::rename(&old, &new).map_err(|source| io_error(&old, source))?;
    }
    write_renamed_document(&new, &old, kind, name, &original)?;
    Ok(unbundled_result(root, kind, Some(selector), &new, index))
}

fn write_renamed_document(
    new: &Path,
    old: &Path,
    kind: ItemKind,
    name: String,
    original: &[u8],
) -> Result<(), StructureError> {
    let mut value: Value = serde_yaml_ng::from_slice(original)
        .map_err(|error| StructureError::InvalidDocument(error.to_string()))?;
    set_info_field(&mut value, "name", Value::String(name))?;
    let serialized = serde_yaml_ng::to_string(&value)
        .map_err(|error| StructureError::InvalidDocument(error.to_string()))?;
    let config = item_config(new, kind);
    if let Err(error) = super::atomic_write(&config, serialized.as_bytes(), original) {
        rollback_rename(new, old, error)?;
    }
    Ok(())
}

fn rollback_rename(
    new: &Path,
    old: &Path,
    error: crate::repository::SaveError,
) -> Result<(), StructureError> {
    if new != old
        && let Err(rollback) = fs::rename(new, old)
    {
        return Err(StructureError::RecoveryRequired(format!(
            "could not restore {} after rename failed: {rollback}",
            old.display()
        )));
    }
    Err(error.into())
}

fn read_item_bytes(path: &Path) -> Result<Vec<u8>, StructureError> {
    fs::read(path).map_err(|source| io_error(path, source))
}

pub(super) fn delete_unbundled(
    root: &Path,
    selector: String,
    kind: ItemKind,
) -> Result<StructureResult, StructureError> {
    let path = existing_path(root, &selector, kind)?;
    let parent = parent_of(&path)?;
    let tombstone = deletion_tombstone(root)?;
    fs::rename(&path, &tombstone).map_err(|source| io_error(&path, source))?;
    if let Err(error) = reorder_directories(&[(parent, None)]) {
        return Err(path_rollback_error(
            error,
            &path,
            fs::rename(&tombstone, &path),
        ));
    }
    let result = StructureResult {
        kind,
        previous_selector: Some(selector),
        selector: None,
        parent: relative_parent(root, parent),
        index: None,
        selector_remaps: BTreeMap::new(),
    };
    finish_deletion(&tombstone, result, |path| {
        if kind == ItemKind::Folder {
            fs::remove_dir_all(path)
        } else {
            fs::remove_file(path)
        }
    })
}

pub(super) fn duplicate_unbundled(
    root: &Path,
    selector: &str,
) -> Result<StructureResult, StructureError> {
    let source = existing_path(root, selector, ItemKind::Request)?;
    let parent = parent_of(&source)?;
    let source_index = direct_children(parent)?
        .iter()
        .position(|child| child.path == source)
        .ok_or_else(|| {
            StructureError::InvalidDocument(
                "validated request is missing from its directory".to_owned(),
            )
        })?;
    let original = read_item_bytes(&source)?;
    let mut value: Value = serde_yaml_ng::from_slice(&original)
        .map_err(|error| StructureError::InvalidDocument(error.to_string()))?;
    ensure_kind(&value, ItemKind::Request, selector)?;
    let name = copied_request_name(&value)?;
    set_info_field(&mut value, "name", Value::String(name.clone()))?;
    let path = parent.join(format!("{}.yml", slug(&name)?));
    ensure_absent(root, &path)?;
    let contents = serde_yaml_ng::to_string(&value)
        .map_err(|error| StructureError::InvalidDocument(error.to_string()))?;
    create_atomic(&path, contents.as_bytes())?;
    let plan = [(parent, Some((path.as_path(), Some(source_index + 1))))];
    let index = match reorder_directories(&plan) {
        Ok(indices) => first_reorder_index(&indices)?,
        Err(error) => {
            return Err(cleanup_failed_creation(
                &path,
                CreatedTarget::File,
                "request duplicate",
                error,
            ));
        }
    };
    Ok(unbundled_result(
        root,
        ItemKind::Request,
        None,
        &path,
        index,
    ))
}

pub(super) fn deletion_tombstone(root: &Path) -> Result<PathBuf, StructureError> {
    let parent = root.parent().ok_or_else(|| {
        StructureError::InvalidDestination(
            "workspace root has no parent for recoverable deletion".to_owned(),
        )
    })?;
    let tombstone = parent.join(format!(".probe-delete-{}", unique_suffix()));
    if tombstone.exists() {
        Err(StructureError::DuplicateDestination(
            tombstone.display().to_string(),
        ))
    } else {
        Ok(tombstone)
    }
}

pub(super) fn finish_deletion(
    tombstone: &Path,
    result: StructureResult,
    cleanup: impl FnOnce(&Path) -> io::Result<()>,
) -> Result<StructureResult, StructureError> {
    match cleanup(tombstone) {
        Ok(()) => Ok(result),
        Err(error) => Err(StructureError::CommittedCleanupFailed {
            result: Box::new(result),
            path: tombstone.to_owned(),
            message: error.to_string(),
        }),
    }
}

pub(super) fn move_unbundled(
    root: &Path,
    selector: &str,
    kind: ItemKind,
    parent_selector: Option<&str>,
    index: Option<usize>,
) -> Result<StructureResult, StructureError> {
    let old = existing_path(root, selector, kind)?;
    let old_parent = parent_of(&old)?;
    let destination = destination_directory(root, parent_selector)?;
    if kind == ItemKind::Folder && destination.starts_with(&old) {
        return Err(StructureError::InvalidDestination(
            "folder cannot be moved into itself or its descendant".to_owned(),
        ));
    }
    let new = destination.join(
        old.file_name()
            .ok_or_else(|| StructureError::InvalidDestination(selector.to_owned()))?,
    );
    if new != old {
        ensure_absent(root, &new)?;
        fs::rename(&old, &new).map_err(|source| io_error(&old, source))?;
    }
    let resulting_index = reorder_move_plans(old_parent, &destination, &new, index, &old)?;
    Ok(unbundled_result(
        root,
        kind,
        Some(selector.to_owned()),
        &new,
        resulting_index,
    ))
}

fn reorder_move_plans(
    old_parent: &Path,
    destination: &Path,
    new: &Path,
    index: Option<usize>,
    old: &Path,
) -> Result<usize, StructureError> {
    let plans = if old_parent == destination {
        vec![(destination, Some((new, index)))]
    } else {
        vec![(old_parent, None), (destination, Some((new, index)))]
    };
    match reorder_directories(&plans) {
        Ok(indices) => last_reorder_index(&indices),
        Err(error) => {
            let rollback = if new == old {
                Ok(())
            } else {
                fs::rename(new, old)
            };
            Err(path_rollback_error(error, old, rollback))
        }
    }
}

fn last_reorder_index(indices: &[usize]) -> Result<usize, StructureError> {
    indices.last().copied().ok_or_else(|| {
        StructureError::InvalidDocument("destination plan returned no index".to_owned())
    })
}

fn parent_of(path: &Path) -> Result<&Path, StructureError> {
    path.parent().ok_or_else(|| {
        StructureError::InvalidDocument("workspace item has no parent directory".to_owned())
    })
}

pub(super) fn path_rollback_error(
    operation_error: StructureError,
    original_path: &Path,
    rollback: io::Result<()>,
) -> StructureError {
    match rollback {
        Ok(()) => operation_error,
        Err(rollback_error) => StructureError::RecoveryRequired(format!(
            "operation failed ({operation_error}); could not restore {}: {rollback_error}",
            original_path.display()
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::load_workspace;
    use std::time::{SystemTime, UNIX_EPOCH};

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> std::io::Result<Self> {
            let stamp = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos();
            let path = std::env::temp_dir().join(format!(
                "probe-unbundled-test-{}-{stamp}-{name}",
                std::process::id()
            ));
            fs::create_dir_all(&path)?;
            Ok(Self(path))
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            drop(fs::remove_dir_all(&self.0));
        }
    }

    const ROOT_CONFIG: &str = "opencollection: 1.0.0\ninfo: { name: Test }\nbundled: false\n";
    const ALPHA_REQUEST: &str =
        "info: { name: Alpha, type: http, seq: 1 }\nhttp: { method: GET }\n";
    const GROUP_FOLDER: &str = "info: { name: Group, type: folder, seq: 2 }\n";
    const NESTED_REQUEST: &str =
        "info: { name: Nested, type: http, seq: 1 }\nhttp: { method: POST }\n";

    fn write(root: &Path, relative: &str, contents: &str) -> std::io::Result<()> {
        let path = root.join(relative);
        let parent = path.parent().unwrap_or(Path::new("."));
        fs::create_dir_all(parent)?;
        fs::write(path, contents)
    }

    fn fixture_root() -> std::io::Result<TempDir> {
        let root = TempDir::new("root")?;
        write(&root.0, "opencollection.yml", ROOT_CONFIG)?;
        write(&root.0, "alpha.yml", ALPHA_REQUEST)?;
        write(&root.0, "group/folder.yml", GROUP_FOLDER)?;
        write(&root.0, "group/nested.yml", NESTED_REQUEST)?;
        Ok(root)
    }

    #[test]
    fn reorder_and_same_parent_move_unbundled_requests() {
        let root = fixture_root().unwrap();
        let mut loaded = load_workspace(&root.0).unwrap();
        let reordered = loaded
            .apply_structure(&StructureOperation::ReorderRequest {
                selector: "group/nested.yml".to_owned(),
                index: 0,
            })
            .unwrap();
        assert_eq!(reordered.selector.as_deref(), Some("group/nested.yml"));
        let moved = loaded
            .apply_structure(&StructureOperation::MoveRequest {
                selector: "alpha.yml".to_owned(),
                parent: Some("group".to_owned()),
                index: Some(0),
            })
            .unwrap();
        assert_eq!(moved.selector.as_deref(), Some("group/alpha.yml"));
        let same_parent = loaded
            .apply_structure(&StructureOperation::MoveRequest {
                selector: "group/nested.yml".to_owned(),
                parent: Some("group".to_owned()),
                index: Some(0),
            })
            .unwrap();
        assert_eq!(same_parent.selector.as_deref(), Some("group/nested.yml"));
        let renamed = loaded
            .apply_structure(&StructureOperation::RenameRequest {
                selector: "group/nested.yml".to_owned(),
                name: "Nested".to_owned(),
            })
            .unwrap();
        assert_eq!(renamed.selector.as_deref(), Some("group/nested.yml"));
    }

    #[test]
    fn direct_helpers_report_invalid_index_and_rollback_paths() {
        assert!(matches!(
            first_reorder_index(&[]),
            Err(StructureError::InvalidDocument(_))
        ));
        assert!(matches!(
            last_reorder_index(&[]),
            Err(StructureError::InvalidDocument(_))
        ));
        let error = cleanup_failed_creation(
            Path::new("/definitely-missing-creation-path"),
            CreatedTarget::File,
            "request creation",
            StructureError::ReadOnlySource,
        );
        assert!(matches!(error, StructureError::RecoveryRequired(_)));
        let root = TempDir::new("cleanup").unwrap();
        let file = root.0.join("file.yml");
        fs::write(&file, b"x").unwrap();
        let cleanup_error = cleanup_failed_creation(
            &file,
            CreatedTarget::File,
            "request creation",
            StructureError::ReadOnlySource,
        );
        assert!(matches!(cleanup_error, StructureError::ReadOnlySource));
        assert!(!file.exists());
        let directory = root.0.join("dir");
        fs::create_dir(&directory).unwrap();
        let cleanup_error = cleanup_failed_creation(
            &directory,
            CreatedTarget::Directory,
            "folder creation",
            StructureError::ReadOnlySource,
        );
        assert!(matches!(cleanup_error, StructureError::ReadOnlySource));
        assert!(!directory.exists());
    }

    #[test]
    fn rollback_and_path_helpers_cover_error_branches() {
        let root = TempDir::new("rollback").unwrap();
        let new_path = root.0.join("new.yml");
        let old_path = root.0.join("old.yml");
        let error = rollback_rename(
            &new_path,
            &old_path,
            crate::repository::SaveError::ReadOnlySource,
        )
        .unwrap_err();
        assert!(matches!(error, StructureError::RecoveryRequired(_)));
        let same = rollback_rename(
            &new_path,
            &new_path,
            crate::repository::SaveError::ReadOnlySource,
        )
        .unwrap_err();
        assert!(matches!(same, StructureError::ReadOnlySource));
        let success = path_rollback_error(StructureError::ReadOnlySource, &old_path, Ok(()));
        assert!(matches!(success, StructureError::ReadOnlySource));
        assert!(matches!(
            parent_of(Path::new("/")),
            Err(StructureError::InvalidDocument(_))
        ));
        assert!(matches!(
            deletion_tombstone(Path::new("/")),
            Err(StructureError::InvalidDestination(_))
        ));
    }

    #[test]
    fn failed_creation_cleanup_removes_created_request_and_folder() {
        let root = TempDir::new("failed-cleanup").unwrap();
        write(&root.0, "bad.yml", "[").unwrap();
        let error =
            create_unbundled_request(&root.0, None, None, "Created", None, None).unwrap_err();
        assert!(matches!(error, StructureError::InvalidDocument(_)));
        assert!(!root.0.join("created.yml").exists());
        let error = create_unbundled_folder(&root.0, None, None, "Created Folder").unwrap_err();
        assert!(matches!(error, StructureError::InvalidDocument(_)));
        assert!(!root.0.join("created-folder").exists());
    }

    #[test]
    fn renamed_document_write_failure_rolls_back() {
        let root = TempDir::new("rename-failure").unwrap();
        let path = root.0.join("alpha.yml");
        fs::write(&path, b"different: true\n").unwrap();
        let error = write_renamed_document(
            &path,
            &path,
            ItemKind::Request,
            "Alpha".to_owned(),
            b"info: { name: Old, type: http }\n",
        )
        .unwrap_err();
        assert!(matches!(error, StructureError::ConcurrentModification(_)));
    }

    #[test]
    fn missing_position_errors_for_rename_and_duplicate() {
        let root = fixture_root().unwrap();
        let error = rename_unbundled(
            &root.0,
            "opencollection.yml".to_owned(),
            ItemKind::Request,
            "Renamed".to_owned(),
        )
        .unwrap_err();
        assert!(matches!(error, StructureError::InvalidDocument(_)));
        let error = duplicate_unbundled(&root.0, "opencollection.yml").unwrap_err();
        assert!(matches!(error, StructureError::InvalidDocument(_)));
    }

    #[test]
    fn delete_rolls_back_when_reordering_fails() {
        let root = fixture_root().unwrap();
        write(&root.0, "bad.yml", "[").unwrap();
        let error =
            delete_unbundled(&root.0, "alpha.yml".to_owned(), ItemKind::Request).unwrap_err();
        assert!(matches!(error, StructureError::InvalidDocument(_)));
        assert!(root.0.join("alpha.yml").is_file());
    }

    #[test]
    fn move_plan_rollback_reports_recovery_when_restore_fails() {
        let root = TempDir::new("move-plan").unwrap();
        let missing_parent = root.0.join("missing-parent");
        let destination = root.0.join("destination");
        let old = root.0.join("old.yml");
        let new = root.0.join("new.yml");
        let error =
            reorder_move_plans(&missing_parent, &destination, &new, None, &old).unwrap_err();
        assert!(matches!(error, StructureError::RecoveryRequired(_)));
        let same = root.0.join("same.yml");
        write(&root.0, "bad.yml", "[").unwrap();
        let error = reorder_move_plans(&root.0, &root.0, &same, None, &same).unwrap_err();
        assert!(matches!(error, StructureError::InvalidDocument(_)));
    }
}

#[cfg(test)]
mod dispatch_tests {
    use super::*;

    #[test]
    fn unbundled_dispatch_rejects_mismatched_operations() {
        let root = Path::new("ignored-root");
        let delete = StructureOperation::DeleteRequest {
            selector: "alpha.yml".to_owned(),
        };
        assert!(create_unbundled(root, &delete).is_err());
        let create = StructureOperation::CreateRequest {
            parent: None,
            index: None,
            name: "Created".to_owned(),
            method: None,
            url: None,
        };
        assert!(manage_unbundled(root, &create).is_err());
        assert!(move_unbundled_operation(root, &create).is_err());
        assert!(reorder_unbundled_operation(root, &create).is_err());
    }
}
