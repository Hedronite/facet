use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
};

use atomic_write_file::AtomicWriteFile;
use serde_yaml_ng::{Mapping, Value};

use crate::repository::{
    LoadedWorkspace, SaveError, SaveLock, WorkspaceSource, atomic_write, load_workspace,
    relative_selector,
};

mod bundled;
mod errors;
mod filesystem;
mod unbundled;

use bundled::mutate_bundled;
pub use errors::StructureError;
use filesystem::discover_documents;
use unbundled::mutate_unbundled;

/// The kind of collection item affected by a structural operation.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ItemKind {
    /// An HTTP request.
    Request,
    /// A folder.
    Folder,
}

impl ItemKind {
    /// Returns the stable lowercase representation used by CLI JSON.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Request => "request",
            Self::Folder => "folder",
        }
    }
}

/// A repository-owned structural workspace operation.
#[non_exhaustive]
#[derive(Clone, Debug, PartialEq)]
pub enum StructureOperation {
    /// Creates an HTTP request.
    CreateRequest {
        /// Destination folder selector, or `None` for the root.
        parent: Option<String>,
        /// Insertion index, or `None` to append.
        index: Option<usize>,
        /// Request name.
        name: String,
        /// Initial method.
        method: Option<String>,
        /// Initial URL.
        url: Option<String>,
    },
    /// Creates an empty folder.
    CreateFolder {
        /// Destination folder selector, or `None` for the root.
        parent: Option<String>,
        /// Insertion index, or `None` to append.
        index: Option<usize>,
        /// Folder name.
        name: String,
    },
    /// Renames a request, including its path in an unbundled workspace.
    RenameRequest {
        /// Selector of the request to rename.
        selector: String,
        /// New request name.
        name: String,
    },
    /// Renames a folder, including its path in an unbundled workspace.
    RenameFolder {
        /// Selector of the folder to rename.
        selector: String,
        /// New folder name.
        name: String,
    },
    /// Deletes a request.
    DeleteRequest {
        /// Selector of the request to delete.
        selector: String,
    },
    /// Duplicates a request after the original sibling.
    DuplicateRequest {
        /// Selector of the request to duplicate.
        selector: String,
    },
    /// Deletes a folder and its descendants.
    DeleteFolder {
        /// Selector of the folder to delete.
        selector: String,
    },
    /// Moves or reorders a request.
    MoveRequest {
        /// Selector of the request to move.
        selector: String,
        /// Destination folder selector, or `None` for the root.
        parent: Option<String>,
        /// Destination index, or `None` to append.
        index: Option<usize>,
    },
    /// Moves or reorders a folder.
    MoveFolder {
        /// Selector of the folder to move.
        selector: String,
        /// Destination folder selector, or `None` for the root.
        parent: Option<String>,
        /// Destination index, or `None` to append.
        index: Option<usize>,
    },
    /// Reorders a request within its current parent.
    ReorderRequest {
        /// Selector of the request to reorder.
        selector: String,
        /// New zero-based index within the parent.
        index: usize,
    },
    /// Reorders a folder within its current parent.
    ReorderFolder {
        /// Selector of the folder to reorder.
        selector: String,
        /// New zero-based index within the parent.
        index: usize,
    },
}

impl StructureOperation {
    fn selected_item(&self) -> Option<(&str, ItemKind)> {
        match self {
            Self::DuplicateRequest { selector } => Some((selector, ItemKind::Request)),
            _ => self.source(),
        }
    }

    fn source(&self) -> Option<(&str, ItemKind)> {
        match self {
            Self::RenameRequest { selector, .. }
            | Self::DeleteRequest { selector }
            | Self::MoveRequest { selector, .. }
            | Self::ReorderRequest { selector, .. } => Some((selector, ItemKind::Request)),
            Self::RenameFolder { selector, .. }
            | Self::DeleteFolder { selector }
            | Self::MoveFolder { selector, .. }
            | Self::ReorderFolder { selector, .. } => Some((selector, ItemKind::Folder)),
            Self::CreateRequest { .. }
            | Self::CreateFolder { .. }
            | Self::DuplicateRequest { .. } => None,
        }
    }

    fn destination_parent(&self) -> Option<&str> {
        match self {
            Self::CreateRequest { parent, .. }
            | Self::CreateFolder { parent, .. }
            | Self::MoveRequest { parent, .. }
            | Self::MoveFolder { parent, .. } => parent.as_deref(),
            _ => None,
        }
    }

    fn removes_source(&self) -> bool {
        matches!(
            self,
            Self::DeleteRequest { .. }
                | Self::DeleteFolder { .. }
                | Self::MoveRequest { .. }
                | Self::MoveFolder { .. }
                | Self::ReorderRequest { .. }
                | Self::ReorderFolder { .. }
        )
    }

    fn inserts_item(&self) -> bool {
        matches!(
            self,
            Self::CreateRequest { .. }
                | Self::CreateFolder { .. }
                | Self::DuplicateRequest { .. }
                | Self::MoveRequest { .. }
                | Self::MoveFolder { .. }
                | Self::ReorderRequest { .. }
                | Self::ReorderFolder { .. }
        )
    }
}

/// The persisted location resulting from a structural operation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StructureResult {
    /// Affected item kind.
    pub kind: ItemKind,
    /// Selector before the operation, when an existing item was changed.
    pub previous_selector: Option<String>,
    /// Selector after the operation, or `None` after deletion.
    pub selector: Option<String>,
    /// Parent folder selector after the operation.
    pub parent: Option<String>,
    /// Zero-based persisted position after the operation.
    pub index: Option<usize>,
    /// Complete old-to-new selector mapping for every surviving known item.
    pub selector_remaps: BTreeMap<String, String>,
}

impl LoadedWorkspace {
    /// Applies a structural edit and refreshes all runtime keys and repository selectors.
    ///
    /// # Errors
    ///
    /// Returns [`StructureError`] if the workspace is read-only, the operation or
    /// destination is invalid, a source file was modified, or persistence or reload fails.
    pub fn apply_structure(
        &mut self,
        operation: &StructureOperation,
    ) -> Result<StructureResult, StructureError> {
        validate_operation_selectors(self, operation)?;
        let source = self.source.clone();
        let request_snapshots = self.request_snapshots();
        let old_items = self.item_kinds();
        let (path, mut result) = match &source {
            WorkspaceSource::Bundled(path) => (path.clone(), self.apply_bundled(path, operation)?),
            WorkspaceSource::Unbundled(root) => {
                (root.clone(), self.apply_unbundled(root, operation)?)
            }
            WorkspaceSource::Memory => return Err(StructureError::ReadOnlySource),
        };
        result.selector_remaps = build_selector_remaps(&source, operation, &result, &old_items)?;
        let mut fresh = reload_committed_workspace(path, &result, |path| {
            load_workspace(path).map_err(|error| error.to_string())
        })?;
        restore_request_snapshots(
            &mut fresh,
            request_snapshots,
            operation,
            &result.selector_remaps,
        );
        *self = fresh;
        Ok(result)
    }

    fn request_snapshots(&self) -> Vec<(String, probe_core::HttpRequest)> {
        self.requests()
            .iter()
            .filter_map(|located| {
                self.workspace()
                    .request(located.key())
                    .cloned()
                    .map(|request| (located.selector().to_owned(), request))
            })
            .collect()
    }

    fn item_kinds(&self) -> Vec<(String, ItemKind)> {
        self.requests()
            .iter()
            .map(|located| (located.selector().to_owned(), ItemKind::Request))
            .chain(
                self.folders()
                    .iter()
                    .map(|located| (located.selector().to_owned(), ItemKind::Folder)),
            )
            .collect()
    }

    fn apply_bundled(
        &self,
        path: &Path,
        operation: &StructureOperation,
    ) -> Result<StructureResult, StructureError> {
        let baseline = self
            .documents
            .get(path)
            .ok_or_else(|| StructureError::InvalidDocument("missing bundled baseline".to_owned()))?
            .original_source
            .clone();
        let _lock = SaveLock::acquire(path)?;
        verify_source(path, &baseline)?;
        let mut document: Value = serde_yaml_ng::from_slice(&baseline)
            .map_err(|error| StructureError::InvalidDocument(error.to_string()))?;
        let result = mutate_bundled(&mut document, operation)?;
        let serialized = serde_yaml_ng::to_string(&document)
            .map_err(|error| StructureError::InvalidDocument(error.to_string()))?;
        atomic_write(path, serialized.as_bytes(), &baseline)?;
        Ok(result)
    }

    fn apply_unbundled(
        &self,
        root: &Path,
        operation: &StructureOperation,
    ) -> Result<StructureResult, StructureError> {
        let root_config = root.join("opencollection.yml");
        let lock_path = if root_config.exists() {
            root_config
        } else {
            root.join("opencollection.yaml")
        };
        let _lock = SaveLock::acquire(&lock_path)?;
        let expected_paths: BTreeSet<_> = self.documents.keys().cloned().collect();
        let current_paths = discover_documents(root)?;
        if expected_paths != current_paths
            && let Some(changed) = expected_paths.symmetric_difference(&current_paths).next()
        {
            return Err(StructureError::ConcurrentModification(changed.clone()));
        }
        for (path, document) in &self.documents {
            verify_source(path, &document.original_source)?;
        }
        mutate_unbundled(root, operation)
    }
}

fn restore_request_snapshots(
    fresh: &mut LoadedWorkspace,
    snapshots: Vec<(String, probe_core::HttpRequest)>,
    operation: &StructureOperation,
    remaps: &BTreeMap<String, String>,
) {
    for (old_selector, mut request) in snapshots {
        let Some(new_selector) = remaps.get(&old_selector) else {
            continue;
        };
        if let StructureOperation::RenameRequest { selector, name } = operation
            && selector == &old_selector
        {
            request.metadata.name = Some(name.clone());
        }
        let Some(key) = fresh.request_key(new_selector) else {
            continue;
        };
        let Some(fresh_request) = fresh.request_mut(key) else {
            continue;
        };
        request.metadata.sequence = fresh_request.metadata.sequence;
        *fresh_request = request;
    }
}

fn reload_committed_workspace(
    path: PathBuf,
    result: &StructureResult,
    loader: impl FnOnce(PathBuf) -> Result<LoadedWorkspace, String>,
) -> Result<LoadedWorkspace, StructureError> {
    loader(path).map_err(|message| StructureError::CommittedRefreshFailed {
        result: Box::new(result.clone()),
        message,
    })
}

fn validate_operation_selectors(
    workspace: &LoadedWorkspace,
    operation: &StructureOperation,
) -> Result<(), StructureError> {
    if let Some((selector, kind)) = operation.selected_item() {
        ensure_selected_item_exists(workspace, selector, kind)?;
    }
    ensure_destination_parent_exists(workspace, operation.destination_parent())
}

fn ensure_selected_item_exists(
    workspace: &LoadedWorkspace,
    selector: &str,
    kind: ItemKind,
) -> Result<(), StructureError> {
    let exists = match kind {
        ItemKind::Request => workspace.request_key(selector).is_some(),
        ItemKind::Folder => workspace.folder_key(selector).is_some(),
    };
    if exists {
        Ok(())
    } else {
        Err(StructureError::ItemNotFound {
            kind,
            selector: selector.to_owned(),
        })
    }
}

fn ensure_destination_parent_exists(
    workspace: &LoadedWorkspace,
    parent: Option<&str>,
) -> Result<(), StructureError> {
    if let Some(parent) = parent
        && workspace.folder_key(parent).is_none()
    {
        return Err(StructureError::DestinationNotFound(parent.to_owned()));
    }
    Ok(())
}

fn build_selector_remaps(
    source: &WorkspaceSource,
    operation: &StructureOperation,
    result: &StructureResult,
    old_items: &[(String, ItemKind)],
) -> Result<BTreeMap<String, String>, StructureError> {
    match source {
        WorkspaceSource::Bundled(_) => bundled_selector_remaps(operation, result, old_items),
        WorkspaceSource::Unbundled(_) => {
            Ok(unbundled_selector_remaps(operation, result, old_items))
        }
        WorkspaceSource::Memory => Ok(BTreeMap::new()),
    }
}

#[derive(Clone, Copy)]
enum RemapMode {
    Keep,
    Delete,
}

fn unbundled_selector_remaps(
    operation: &StructureOperation,
    result: &StructureResult,
    old_items: &[(String, ItemKind)],
) -> BTreeMap<String, String> {
    let source = operation.source();
    let mode = if matches!(
        operation,
        StructureOperation::DeleteRequest { .. } | StructureOperation::DeleteFolder { .. }
    ) {
        RemapMode::Delete
    } else {
        RemapMode::Keep
    };
    old_items
        .iter()
        .filter_map(|(selector, _)| unbundled_remap_selector(selector, source, mode, result))
        .collect()
}

fn unbundled_remap_selector(
    selector: &str,
    source: Option<(&str, ItemKind)>,
    mode: RemapMode,
    result: &StructureResult,
) -> Option<(String, String)> {
    let Some((source_selector, source_kind)) = source else {
        return Some((selector.to_owned(), selector.to_owned()));
    };
    let descendant_prefix = format!("{source_selector}/");
    let affected = selector == source_selector
        || (source_kind == ItemKind::Folder && selector.starts_with(&descendant_prefix));
    if !affected {
        return Some((selector.to_owned(), selector.to_owned()));
    }
    if matches!(mode, RemapMode::Delete) {
        return None;
    }
    let target = result.selector.as_deref()?;
    let remainder = selector.strip_prefix(source_selector).unwrap_or_default();
    Some((selector.to_owned(), format!("{target}{remainder}")))
}

struct BundledRemapContext<'a> {
    source_path: Option<&'a [usize]>,
    insertion_path: Option<&'a [usize]>,
    removes_source: bool,
    moved_source: bool,
}

fn bundled_selector_remaps(
    operation: &StructureOperation,
    result: &StructureResult,
    old_items: &[(String, ItemKind)],
) -> Result<BTreeMap<String, String>, StructureError> {
    let source_path = operation
        .source()
        .map(|(selector, _)| parse_selector(selector))
        .transpose()?;
    let removes_source = operation.removes_source();
    let insertion_path = if operation.inserts_item() {
        result.selector.as_deref().map(parse_selector).transpose()?
    } else {
        None
    };
    let context = BundledRemapContext {
        source_path: source_path.as_deref(),
        insertion_path: insertion_path.as_deref(),
        removes_source,
        moved_source: removes_source && operation.inserts_item(),
    };
    let mut remaps = BTreeMap::new();
    for (selector, _) in old_items {
        if let Some(remapped) = map_bundled_selector(selector, &context)? {
            remaps.insert(selector.clone(), remapped);
        }
    }
    Ok(remaps)
}

fn map_bundled_selector(
    selector: &str,
    context: &BundledRemapContext<'_>,
) -> Result<Option<String>, StructureError> {
    let mut path = parse_selector(selector)?;
    if context.removes_source
        && let Some(source_path) = context.source_path
        && path.starts_with(source_path)
    {
        return map_moved_bundled_selector(&path, source_path, context);
    }
    if context.removes_source {
        let source_path = context.source_path.ok_or_else(|| {
            StructureError::InvalidDocument("removing operation has no source selector".to_owned())
        })?;
        shift_after_removal(&mut path, source_path);
    }
    if let Some(insertion_path) = context.insertion_path {
        shift_after_insertion(&mut path, insertion_path);
    }
    Ok(Some(selector_from_full_path(&path)))
}

fn map_moved_bundled_selector(
    path: &[usize],
    source_path: &[usize],
    context: &BundledRemapContext<'_>,
) -> Result<Option<String>, StructureError> {
    if !context.moved_source {
        return Ok(None);
    }
    let target = context.insertion_path.ok_or_else(|| {
        StructureError::InvalidDocument("move result has no destination selector".to_owned())
    })?;
    let remainder = path.get(source_path.len()..).unwrap_or_default();
    let mut moved = target.to_vec();
    moved.extend_from_slice(remainder);
    Ok(Some(selector_from_full_path(&moved)))
}

fn shift_after_removal(path: &mut [usize], removed: &[usize]) {
    let Some((&removed_index, removed_parent)) = removed.split_last() else {
        return;
    };
    let prefix_matches = path.get(..removed_parent.len()) == Some(removed_parent);
    let Some(target) = path.get_mut(removed_parent.len()) else {
        return;
    };
    if prefix_matches && *target > removed_index {
        *target -= 1;
    }
}

fn shift_after_insertion(path: &mut [usize], inserted: &[usize]) {
    let Some((&inserted_index, inserted_parent)) = inserted.split_last() else {
        return;
    };
    let prefix_matches = path.get(..inserted_parent.len()) == Some(inserted_parent);
    let Some(target) = path.get_mut(inserted_parent.len()) else {
        return;
    };
    if prefix_matches && *target >= inserted_index {
        *target += 1;
    }
}

fn selector_from_full_path(path: &[usize]) -> String {
    path.split_last()
        .map_or_else(String::new, |(&index, parent)| selector_for(parent, index))
}

fn request_value(name: &str, method: Option<String>, url: Option<String>) -> Value {
    let mut http = Mapping::new();
    if let Some(method) = method {
        http.insert(Value::String("method".to_owned()), Value::String(method));
    }
    if let Some(url) = url {
        http.insert(Value::String("url".to_owned()), Value::String(url));
    }
    item_value(name, "http", Some(Value::Mapping(http)))
}

fn folder_value(name: &str) -> Value {
    let mut value = item_value(name, "folder", None);
    if let Some(mapping) = value.as_mapping_mut() {
        mapping.insert(
            Value::String("items".to_owned()),
            Value::Sequence(Vec::new()),
        );
    }
    value
}

fn item_value(name: &str, kind: &str, details: Option<Value>) -> Value {
    let mut info = Mapping::new();
    info.insert(
        Value::String("name".to_owned()),
        Value::String(name.to_owned()),
    );
    info.insert(
        Value::String("type".to_owned()),
        Value::String(kind.to_owned()),
    );
    let mut item = Mapping::new();
    item.insert(Value::String("info".to_owned()), Value::Mapping(info));
    if let Some(details) = details {
        item.insert(Value::String(kind.to_owned()), details);
    }
    Value::Mapping(item)
}

fn ensure_kind(value: &Value, expected: ItemKind, selector: &str) -> Result<(), StructureError> {
    let actual = value
        .get("info")
        .and_then(|info| info.get("type"))
        .and_then(Value::as_str);
    let matches = matches!(
        (expected, actual),
        (ItemKind::Request, Some("http")) | (ItemKind::Folder, Some("folder"))
    );
    if matches {
        Ok(())
    } else {
        Err(StructureError::ItemNotFound {
            kind: expected,
            selector: selector.to_owned(),
        })
    }
}

fn item<'a>(document: &'a Value, path: &[usize]) -> Option<&'a Value> {
    let mut current = document;
    for index in path {
        current = current.get("items")?.as_sequence()?.get(*index)?;
    }
    Some(current)
}

fn item_mut<'a>(document: &'a mut Value, path: &[usize]) -> Option<&'a mut Value> {
    let mut current = document;
    for index in path {
        current = current
            .as_mapping_mut()?
            .get_mut(Value::String("items".to_owned()))?
            .as_sequence_mut()?
            .get_mut(*index)?;
    }
    Some(current)
}

fn items_mut<'a>(
    document: &'a mut Value,
    parent_path: &[usize],
) -> Result<&'a mut Vec<Value>, StructureError> {
    let parent = item_mut(document, parent_path)
        .ok_or_else(|| StructureError::InvalidDocument("item parent does not exist".to_owned()))?;
    let mapping = parent.as_mapping_mut().ok_or_else(|| {
        StructureError::InvalidDocument("item parent is not a mapping".to_owned())
    })?;
    let key = Value::String("items".to_owned());
    if !mapping.contains_key(&key) {
        mapping.insert(key.clone(), Value::Sequence(Vec::new()));
    }
    mapping
        .get_mut(&key)
        .and_then(Value::as_sequence_mut)
        .ok_or_else(|| StructureError::InvalidDocument("items is not a sequence".to_owned()))
}

fn invalid_selector(selector: &str) -> StructureError {
    StructureError::InvalidDestination(format!("invalid bundled selector: {selector}"))
}

fn invalid_selector_detail(selector: &str, detail: &str) -> StructureError {
    StructureError::InvalidDestination(format!("invalid bundled selector: {selector}: {detail}"))
}

fn parse_selector(selector: &str) -> Result<Vec<usize>, StructureError> {
    let parts: Vec<_> = selector.split('/').collect();
    if parts.len() < 2 || parts.len() % 2 != 0 {
        return Err(invalid_selector(selector));
    }
    let mut path = Vec::with_capacity(parts.len() / 2);
    for pair in parts.as_chunks::<2>().0 {
        let [segment, index] = *pair;
        if segment != "items" {
            return Err(invalid_selector(selector));
        }
        path.push(
            index
                .parse::<usize>()
                .map_err(|error| invalid_selector_detail(selector, &error.to_string()))?,
        );
    }
    Ok(path)
}

fn selector_for(parent_path: &[usize], index: usize) -> String {
    let mut selector = String::new();
    for ancestor in parent_path {
        selector.push_str(&format!("items/{ancestor}/"));
    }
    selector.push_str(&format!("items/{index}"));
    selector
}

fn selector_from_path(path: &[usize]) -> Option<String> {
    path.split_last()
        .map(|(&index, parent)| selector_for(parent, index))
}

fn selector_parent(selector: &str) -> Result<(Option<String>, usize), StructureError> {
    let mut path = parse_selector(selector)?;
    let index = path.pop().ok_or_else(|| invalid_selector(selector))?;
    Ok((selector_from_path(&path), index))
}

fn set_info_field(value: &mut Value, name: &str, field: Value) -> Result<(), StructureError> {
    let mapping = value.as_mapping_mut().ok_or_else(|| {
        StructureError::InvalidDocument("collection item is not a mapping".to_owned())
    })?;
    let info = mapping
        .get_mut(Value::String("info".to_owned()))
        .and_then(Value::as_mapping_mut)
        .ok_or_else(|| StructureError::InvalidDocument("item info is not a mapping".to_owned()))?;
    info.insert(Value::String(name.to_owned()), field);
    Ok(())
}

fn checked_index(requested: Option<usize>, child_count: usize) -> Result<usize, StructureError> {
    let index = requested.unwrap_or(child_count);
    if index > child_count {
        Err(StructureError::InvalidIndex { index, child_count })
    } else {
        Ok(index)
    }
}

fn validate_name(name: &str) -> Result<(), StructureError> {
    if name.trim().is_empty() {
        Err(StructureError::InvalidName(
            "item name must not be empty".to_owned(),
        ))
    } else {
        Ok(())
    }
}

fn slug(name: &str) -> Result<String, StructureError> {
    let mut output = String::new();
    let mut separator = false;
    for character in name.trim().chars() {
        if character.is_ascii_alphanumeric() {
            if separator && !output.is_empty() {
                output.push('-');
            }
            output.push(character.to_ascii_lowercase());
            separator = false;
        } else {
            separator = true;
        }
    }
    if output.is_empty() {
        Err(StructureError::InvalidName(
            "item name must contain an ASCII letter or number for an unbundled path".to_owned(),
        ))
    } else {
        Ok(output)
    }
}

fn has_folder_config(path: &Path) -> bool {
    path.is_dir() && (path.join("folder.yml").is_file() || path.join("folder.yaml").is_file())
}

fn destination_directory(root: &Path, parent: Option<&str>) -> Result<PathBuf, StructureError> {
    let Some(parent) = parent else {
        return Ok(root.to_owned());
    };
    let path = safe_join(root, parent)?;
    if has_folder_config(&path) {
        Ok(path)
    } else {
        Err(StructureError::DestinationNotFound(parent.to_owned()))
    }
}

fn valid_item_path(path: &Path, kind: ItemKind) -> bool {
    match kind {
        ItemKind::Request => path.is_file(),
        ItemKind::Folder => has_folder_config(path),
    }
}

fn existing_path(root: &Path, selector: &str, kind: ItemKind) -> Result<PathBuf, StructureError> {
    let path = safe_join(root, selector)?;
    if valid_item_path(&path, kind) {
        Ok(path)
    } else {
        Err(StructureError::ItemNotFound {
            kind,
            selector: selector.to_owned(),
        })
    }
}

fn safe_join(root: &Path, selector: &str) -> Result<PathBuf, StructureError> {
    let relative = Path::new(selector);
    if relative.is_absolute()
        || relative
            .components()
            .any(|component| !matches!(component, std::path::Component::Normal(_)))
    {
        return Err(StructureError::InvalidDestination(format!(
            "selector must be a normalized workspace-relative path: {selector}"
        )));
    }
    Ok(root.join(relative))
}

fn ensure_absent(root: &Path, path: &Path) -> Result<(), StructureError> {
    if path.exists() {
        Err(StructureError::DuplicateDestination(relative_selector(
            root, path,
        )))
    } else {
        Ok(())
    }
}

fn item_config(path: &Path, kind: ItemKind) -> PathBuf {
    if kind == ItemKind::Request {
        path.to_owned()
    } else {
        let yml = path.join("folder.yml");
        if yml.is_file() {
            yml
        } else {
            path.join("folder.yaml")
        }
    }
}

fn unbundled_result(
    root: &Path,
    kind: ItemKind,
    previous_selector: Option<String>,
    path: &Path,
    index: usize,
) -> StructureResult {
    StructureResult {
        kind,
        previous_selector,
        selector: Some(relative_selector(root, path)),
        parent: path
            .parent()
            .and_then(|parent| relative_parent(root, parent)),
        index: Some(index),
        selector_remaps: BTreeMap::new(),
    }
}

fn relative_parent(root: &Path, parent: &Path) -> Option<String> {
    (parent != root).then(|| relative_selector(root, parent))
}

fn verify_source(path: &Path, expected: &[u8]) -> Result<(), StructureError> {
    let current = fs::read(path).map_err(|source| {
        if source.kind() == io::ErrorKind::NotFound {
            StructureError::ConcurrentModification(path.to_owned())
        } else {
            io_error(path, source)
        }
    })?;
    if current == expected {
        Ok(())
    } else {
        Err(StructureError::ConcurrentModification(path.to_owned()))
    }
}

fn create_atomic(path: &Path, contents: &[u8]) -> Result<(), StructureError> {
    let mut file = AtomicWriteFile::open(path).map_err(|source| io_error(path, source))?;
    file.write_all(contents)
        .map_err(|source| io_error(path, source))?;
    file.sync_all().map_err(|source| io_error(path, source))?;
    file.commit().map_err(|source| io_error(path, source))
}

fn io_error(path: &Path, source: io::Error) -> StructureError {
    StructureError::Io {
        path: path.to_owned(),
        source,
    }
}

fn unique_suffix() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    static NEXT_SUFFIX: AtomicU64 = AtomicU64::new(0);

    format!(
        "{}-{}-{}",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos(),
        std::process::id(),
        NEXT_SUFFIX.fetch_add(1, Ordering::Relaxed)
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::structure::filesystem::write_transaction_with;
    use crate::structure::unbundled::{finish_deletion, path_rollback_error, rename_unbundled};

    fn temp_path(prefix: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "{prefix}-{}-{}",
            std::process::id(),
            unique_suffix()
        ))
    }

    fn directory_paths(path: &Path) -> io::Result<Vec<PathBuf>> {
        fs::read_dir(path)?
            .map(|entry| entry.map(|entry| entry.path()))
            .collect()
    }

    #[test]
    fn transaction_reports_a_failed_rollback() {
        let root = temp_path("probe-transaction-test");
        fs::create_dir(&root).unwrap();
        let mut updates = BTreeMap::new();
        updates.insert(root.join("a.yml"), (b"first".to_vec(), b"changed".to_vec()));
        updates.insert(
            root.join("b.yml"),
            (b"second".to_vec(), b"changed".to_vec()),
        );
        let mut calls = 0;
        let error = write_transaction_with(&updates, |path, _, _| {
            calls += 1;
            match calls {
                1 => Ok(()),
                2 => Err(SaveError::ConcurrentModification(path.to_owned())),
                3 => Err(SaveError::Io {
                    path: path.to_owned(),
                    source: io::Error::other("rollback failed"),
                }),
                _ => unreachable!(),
            }
        })
        .unwrap_err();
        assert!(matches!(error, StructureError::RecoveryRequired(_)));
        assert_eq!(calls, 3);
        let snapshots = directory_paths(&root).unwrap();
        assert_eq!(snapshots.len(), 1);
        let snapshot = snapshots.first().unwrap();
        assert!(snapshot.is_dir());
        let recovery_files = directory_paths(snapshot).unwrap();
        let backups = recovery_files
            .iter()
            .filter(|path| path.extension().and_then(|value| value.to_str()) == Some("bak"));
        assert!(
            backups
                .clone()
                .all(|path| { matches!(fs::read(path).unwrap().as_slice(), b"first" | b"second") })
        );
        assert_eq!(backups.count(), 2);
        assert!(snapshot.join("manifest.txt").is_file());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn rename_preflights_every_fallible_document_read_before_moving_the_path() {
        let root = std::env::temp_dir().join(format!(
            "probe-rename-test-{}-{}",
            std::process::id(),
            unique_suffix()
        ));
        fs::create_dir(&root).unwrap();
        fs::write(
            root.join("alpha.yml"),
            "info: { name: Alpha, type: http }\nhttp: { method: GET }\n",
        )
        .unwrap();
        fs::write(root.join("broken.yml"), "[\n").unwrap();

        let error = rename_unbundled(
            &root,
            "alpha.yml".to_owned(),
            ItemKind::Request,
            "Renamed".to_owned(),
        )
        .unwrap_err();

        assert!(matches!(error, StructureError::InvalidDocument(_)));
        assert!(root.join("alpha.yml").exists());
        assert!(!root.join("renamed.yml").exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn committed_refresh_failure_is_distinct_from_a_failed_write() {
        let result = StructureResult {
            kind: ItemKind::Request,
            previous_selector: None,
            selector: Some("created.yml".to_owned()),
            parent: None,
            index: Some(0),
            selector_remaps: BTreeMap::new(),
        };

        let error = reload_committed_workspace(PathBuf::from("workspace"), &result, |_| {
            Err("transient read failure".to_owned())
        })
        .unwrap_err();

        assert_eq!(error.category(), "committed_refresh_failed");
        assert!(matches!(
            error,
            StructureError::CommittedRefreshFailed {
                result: committed,
                ..
            } if *committed == result
        ));
    }

    #[test]
    fn committed_cleanup_failure_retains_the_result_and_external_tombstone() {
        let result = StructureResult {
            kind: ItemKind::Folder,
            previous_selector: Some("group".to_owned()),
            selector: None,
            parent: None,
            index: None,
            selector_remaps: BTreeMap::new(),
        };
        let tombstone = PathBuf::from("outside").join(".probe-delete-test");

        let error = finish_deletion(&tombstone, result.clone(), |_| {
            Err(io::Error::other("cleanup failed"))
        })
        .unwrap_err();

        assert_eq!(error.category(), "committed_cleanup_failed");
        assert!(matches!(
            error,
            StructureError::CommittedCleanupFailed {
                result: committed,
                path,
                ..
            } if *committed == result && path == tombstone
        ));
    }

    #[test]
    fn path_rollback_failure_preserves_the_original_recovery_details() {
        let error = path_rollback_error(
            StructureError::RecoveryRequired(
                "durable snapshots retained in recovery manifest".to_owned(),
            ),
            Path::new("workspace-item"),
            Err(io::Error::other("rename failed")),
        );
        let message = error.to_string();

        assert!(message.contains("recovery manifest"));
        assert!(message.contains("workspace-item"));
        assert!(message.contains("rename failed"));
    }

    #[test]
    fn unique_suffixes_do_not_collide_within_a_process() {
        let suffixes = (0..1_000).map(|_| unique_suffix()).collect::<BTreeSet<_>>();

        assert_eq!(suffixes.len(), 1_000);
    }
}

#[cfg(test)]
mod coverage_tests {
    use super::*;
    use crate::load_workspace_from_str;
    use std::time::{SystemTime, UNIX_EPOCH};

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> std::io::Result<Self> {
            let stamp = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos();
            let path = std::env::temp_dir().join(format!(
                "probe-structure-test-{}-{stamp}-{name}",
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

    fn write(root: &Path, relative: &str, contents: &str) -> std::io::Result<()> {
        let path = root.join(relative);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(path, contents)
    }

    #[test]
    fn memory_workspaces_reject_structural_edits() {
        let source = "opencollection: 1.0.0\ninfo: { name: Memory }\nbundled: true\nitems: []\n";
        let mut workspace = load_workspace_from_str(source).unwrap();
        let operation = StructureOperation::CreateRequest {
            parent: None,
            index: None,
            name: "New".to_owned(),
            method: None,
            url: None,
        };
        let error = workspace.apply_structure(&operation).unwrap_err();
        assert!(matches!(error, StructureError::ReadOnlySource));
    }

    #[test]
    fn unbundled_yaml_root_fallback_supports_structural_edits() {
        let root = TempDir::new("yaml-root").unwrap();
        write(
            &root.0,
            "opencollection.yaml",
            "opencollection: 1.0.0\ninfo: { name: Yaml Root }\nbundled: false\n",
        )
        .unwrap();
        let mut workspace = load_workspace(&root.0).unwrap();
        let result = workspace
            .apply_structure(&StructureOperation::CreateRequest {
                parent: None,
                index: None,
                name: "Created".to_owned(),
                method: Some("GET".to_owned()),
                url: None,
            })
            .unwrap();
        assert_eq!(result.selector.as_deref(), Some("created.yml"));
        assert!(root.0.join("created.yml").is_file());
    }

    #[test]
    fn selector_validation_and_parse_errors_are_reported() {
        let (_path, mut workspace) =
            load_bundled_for_test("phase16-bundled.yml", "selector-errors.yml").unwrap();
        let missing_folder = workspace
            .apply_structure(&StructureOperation::DeleteFolder {
                selector: "items/9".to_owned(),
            })
            .unwrap_err();
        assert!(matches!(
            missing_folder,
            StructureError::ItemNotFound {
                kind: ItemKind::Folder,
                ..
            }
        ));
        for invalid in [
            "",
            "items",
            "items/0/x",
            "bad/0",
            "items/a",
            "items/0/items",
        ] {
            assert!(parse_selector(invalid).is_err(), "accepted {invalid}");
        }
        assert_eq!(parse_selector("items/0/items/1").unwrap(), vec![0, 1]);
        assert_eq!(parse_selector("items/12").unwrap(), vec![12]);
    }

    fn load_bundled_for_test(
        name: &str,
        target: &str,
    ) -> Result<(TempDir, LoadedWorkspace), String> {
        let root = TempDir::new(target).map_err(|error| error.to_string())?;
        let path = root.0.join("collection.yml");
        let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/fixtures/opencollection")
            .join(name);
        fs::copy(fixture, &path).map_err(|error| error.to_string())?;
        let loaded = load_workspace(&path).map_err(|error| error.to_string())?;
        Ok((root, loaded))
    }

    #[test]
    fn item_tree_helpers_report_invalid_shapes() {
        let mut scalar = Value::String("x".to_owned());
        assert!(items_mut(&mut scalar, &[]).is_err());
        let mut root: Value = serde_yaml_ng::from_str("items:\n  - scalar\n").unwrap();
        assert!(items_mut(&mut root, &[0]).is_err());
        let mut wrong: Value = serde_yaml_ng::from_str("items: bad\n").unwrap();
        assert!(items_mut(&mut wrong, &[]).is_err());
        let mut empty = Value::Mapping(Mapping::new());
        let inserted = items_mut(&mut empty, &[]).unwrap();
        assert!(inserted.is_empty());
        let mut item_not_mapping: Value = serde_yaml_ng::from_str("items: [{}]\n").unwrap();
        assert!(item_mut(&mut item_not_mapping, &[0]).is_some());
        assert!(set_info_field(&mut scalar, "name", Value::Null).is_err());
        let mut no_info: Value = serde_yaml_ng::from_str("{}\n").unwrap();
        assert!(set_info_field(&mut no_info, "name", Value::Null).is_err());
        let mut bad_info: Value = serde_yaml_ng::from_str("info: [1]\n").unwrap();
        assert!(set_info_field(&mut bad_info, "name", Value::Null).is_err());
    }

    #[test]
    fn kind_index_name_and_slug_validators_cover_errors() {
        let folder: Value = serde_yaml_ng::from_str("info: { type: folder }\n").unwrap();
        assert!(ensure_kind(&folder, ItemKind::Request, "items/0").is_err());
        assert!(ensure_kind(&folder, ItemKind::Folder, "items/0").is_ok());
        assert!(matches!(
            checked_index(Some(5), 2),
            Err(StructureError::InvalidIndex { .. })
        ));
        assert_eq!(checked_index(None, 2).unwrap(), 2);
        assert!(validate_name(" ").is_err());
        assert!(validate_name("Name").is_ok());
        assert!(slug("!!!").is_err());
        assert_eq!(slug(" Hello World ").unwrap(), "hello-world");
        assert_eq!(slug("a--b__c").unwrap(), "a-b-c");
        assert_eq!(slug("a ").unwrap(), "a");
    }

    #[test]
    fn path_helpers_reject_traversal_and_report_missing_items() {
        let root = TempDir::new("path-helpers").unwrap();
        assert!(safe_join(&root.0, "../escape").is_err());
        assert!(safe_join(&root.0, "/absolute").is_err());
        assert!(safe_join(&root.0, "a/../b").is_err());
        assert_eq!(
            safe_join(&root.0, "a/b.yml").unwrap(),
            root.0.join("a/b.yml")
        );
        assert!(matches!(
            destination_directory(&root.0, Some("missing")),
            Err(StructureError::DestinationNotFound(_))
        ));
        assert_eq!(destination_directory(&root.0, None).unwrap(), root.0);
        assert!(matches!(
            existing_path(&root.0, "missing.yml", ItemKind::Request),
            Err(StructureError::ItemNotFound { .. })
        ));
        fs::create_dir(root.0.join("empty")).unwrap();
        assert!(!has_folder_config(&root.0.join("empty")));
        assert!(destination_directory(&root.0, Some("empty")).is_err());
        fs::create_dir(root.0.join("folder")).unwrap();
        fs::write(
            root.0.join("folder/folder.yaml"),
            "info: { type: folder }\n",
        )
        .unwrap();
        assert!(existing_path(&root.0, "folder", ItemKind::Folder).is_ok());
        assert_eq!(
            item_config(&root.0.join("folder"), ItemKind::Folder),
            root.0.join("folder/folder.yaml")
        );
        assert!(root.0.join("folder").exists());
    }

    #[test]
    fn verify_source_reports_missing_and_unreadable_paths() {
        let root = TempDir::new("verify").unwrap();
        let missing = root.0.join("missing.yml");
        assert!(matches!(
            verify_source(&missing, b"x"),
            Err(StructureError::ConcurrentModification(_))
        ));
        assert!(matches!(
            verify_source(&root.0, b"x"),
            Err(StructureError::Io { .. })
        ));
    }

    #[test]
    fn remap_helpers_cover_memory_source() {
        let memory = WorkspaceSource::Memory;
        let operation = StructureOperation::CreateRequest {
            parent: None,
            index: None,
            name: "x".to_owned(),
            method: None,
            url: None,
        };
        let result = StructureResult {
            kind: ItemKind::Request,
            previous_selector: None,
            selector: None,
            parent: None,
            index: None,
            selector_remaps: BTreeMap::new(),
        };
        assert!(
            build_selector_remaps(&memory, &operation, &result, &[])
                .unwrap()
                .is_empty()
        );
        assert_eq!(selector_from_full_path(&[]), "");
        assert!(selector_from_path(&[]).is_none());
    }

    #[test]
    fn shift_helpers_cover_path_edges() {
        let mut path = vec![1usize];
        shift_after_removal(&mut path, &[]);
        shift_after_insertion(&mut path, &[]);
        assert_eq!(path, vec![1]);
        let mut path = vec![1usize, 2];
        shift_after_removal(&mut path, &[1, 2]);
        assert_eq!(path, vec![1, 2]);
        let mut path = vec![1usize, 2];
        shift_after_insertion(&mut path, &[1, 2]);
        assert_eq!(path, vec![1, 3]);
        let mut path = vec![1usize, 3];
        shift_after_removal(&mut path, &[1, 2]);
        assert_eq!(path, vec![1, 2]);
        let mut path = vec![1usize, 1];
        shift_after_insertion(&mut path, &[1, 2]);
        assert_eq!(path, vec![1, 1]);
        let mut path = vec![2usize, 5];
        shift_after_removal(&mut path, &[1, 2]);
        shift_after_insertion(&mut path, &[1, 2]);
        assert_eq!(path, vec![2, 5]);
    }

    #[test]
    fn unbundled_remap_selector_covers_source_kinds_and_descendants() {
        let result = StructureResult {
            kind: ItemKind::Folder,
            previous_selector: Some("folder".to_owned()),
            selector: Some("renamed".to_owned()),
            parent: None,
            index: None,
            selector_remaps: BTreeMap::new(),
        };
        let folder = Some(("folder", ItemKind::Folder));
        let request = Some(("folder", ItemKind::Request));
        assert_eq!(
            unbundled_remap_selector("folder", folder, RemapMode::Keep, &result),
            Some(("folder".to_owned(), "renamed".to_owned()))
        );
        assert_eq!(
            unbundled_remap_selector("folder/child.yml", folder, RemapMode::Keep, &result),
            Some((
                "folder/child.yml".to_owned(),
                "renamed/child.yml".to_owned()
            ))
        );
        assert_eq!(
            unbundled_remap_selector("sibling.yml", folder, RemapMode::Keep, &result),
            Some(("sibling.yml".to_owned(), "sibling.yml".to_owned()))
        );
        assert_eq!(
            unbundled_remap_selector("folder/child.yml", request, RemapMode::Keep, &result),
            Some(("folder/child.yml".to_owned(), "folder/child.yml".to_owned()))
        );
    }

    #[test]
    fn remap_helpers_cover_absent_source_and_insertion_paths() {
        let context = BundledRemapContext {
            source_path: None,
            insertion_path: None,
            removes_source: true,
            moved_source: false,
        };
        assert!(map_bundled_selector("items/0", &context).is_err());
        let moved_context = BundledRemapContext {
            source_path: Some(&[0]),
            insertion_path: None,
            removes_source: true,
            moved_source: true,
        };
        assert!(map_bundled_selector("items/0", &moved_context).is_err());
    }
}
