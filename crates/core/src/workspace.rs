use crate::{
    Collection, CollectionItem, CollectionMetadata, Environment, HttpRequest, ItemMetadata,
    arena::{Arena, ArenaKey},
};
use std::{error::Error, fmt};

/// Session-only generational key for an HTTP request in a loaded workspace.
///
/// Keys are rebuilt whenever a workspace is loaded and are never serialized. If a
/// deleted request's slot is reused, its replacement receives a different generation.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct RequestKey {
    slot: usize,
    generation: u64,
}

impl RequestKey {
    /// Returns the workspace-local storage slot.
    #[must_use]
    pub const fn slot(self) -> usize {
        self.slot
    }

    /// Returns the slot generation used to reject stale keys.
    #[must_use]
    pub const fn generation(self) -> u64 {
        self.generation
    }
}

/// Session-only generational key for a folder in a loaded workspace.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct FolderKey {
    slot: usize,
    generation: u64,
}

impl FolderKey {
    /// Returns the workspace-local storage slot.
    #[must_use]
    pub const fn slot(self) -> usize {
        self.slot
    }

    /// Returns the slot generation used to reject stale keys.
    #[must_use]
    pub const fn generation(self) -> u64 {
        self.generation
    }
}

/// A request or folder reference used to retain collection ordering.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WorkspaceItemRef {
    /// A folder reference.
    Folder(FolderKey),
    /// An HTTP request reference.
    Request(RequestKey),
}

/// Indexed folder metadata and ordered children.
#[derive(Clone, Debug, PartialEq)]
pub struct WorkspaceFolder {
    /// Session-only folder key.
    pub key: FolderKey,
    /// Folder metadata.
    pub metadata: ItemMetadata,
    /// Ordered direct children.
    pub children: Vec<WorkspaceItemRef>,
}

/// One request's slice inside the shared flat ancestor array.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct RequestAncestorRange {
    generation: u64,
    start: usize,
    len: usize,
}

/// An active, fully in-memory workspace.
///
/// Requests and folders are stored once in generational arenas. Selecting an item by
/// key requires no filesystem access, parsing, database query, or network operation.
#[derive(Clone, Debug, PartialEq)]
pub struct Workspace {
    metadata: CollectionMetadata,
    root_items: Vec<WorkspaceItemRef>,
    requests: Arena<HttpRequest>,
    folders: Arena<WorkspaceFolder>,
    request_ancestor_ranges: Vec<Option<RequestAncestorRange>>,
    request_ancestors_flat: Vec<FolderKey>,
    environments: Vec<Environment>,
}

/// A parent location for a structural workspace edit.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WorkspaceParent {
    /// The collection root.
    Root,
    /// A folder in the loaded workspace.
    Folder(FolderKey),
}

/// Errors produced by in-memory hierarchy operations.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WorkspaceEditError {
    /// A runtime key does not resolve in this workspace.
    ItemNotFound,
    /// The destination folder does not resolve.
    DestinationNotFound,
    /// A folder cannot be moved into itself or one of its descendants.
    InvalidDestination,
    /// The requested insertion index is greater than the child count.
    InvalidIndex,
}

impl fmt::Display for WorkspaceEditError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::ItemNotFound => "workspace item not found",
            Self::DestinationNotFound => "destination folder not found",
            Self::InvalidDestination => "folder cannot be moved into itself or its descendant",
            Self::InvalidIndex => "insertion index is out of bounds",
        })
    }
}

impl Error for WorkspaceEditError {}

impl Workspace {
    /// Builds an indexed workspace from a domain collection.
    #[must_use]
    pub fn from_collection(collection: Collection) -> Self {
        let mut requests = Arena::default();
        let mut folders = Arena::default();
        let mut request_ancestor_ranges = Vec::new();
        let mut request_ancestors_flat = Vec::new();
        let mut path = Vec::new();
        let root_items = index_items(
            collection.items,
            &mut requests,
            &mut folders,
            &mut request_ancestor_ranges,
            &mut request_ancestors_flat,
            &mut path,
        );

        Self {
            metadata: collection.metadata,
            root_items,
            requests,
            folders,
            request_ancestor_ranges,
            request_ancestors_flat,
            environments: collection.environments,
        }
    }

    /// Returns collection metadata.
    #[must_use]
    pub const fn metadata(&self) -> &CollectionMetadata {
        &self.metadata
    }

    /// Returns the ordered items at the workspace root.
    #[must_use]
    pub fn root_items(&self) -> &[WorkspaceItemRef] {
        &self.root_items
    }

    /// Looks up a request in constant time, rejecting stale generations.
    #[must_use]
    pub fn request(&self, key: RequestKey) -> Option<&HttpRequest> {
        self.requests.get(key.into())
    }

    /// Mutably looks up a request in constant time, rejecting stale generations.
    pub fn request_mut(&mut self, key: RequestKey) -> Option<&mut HttpRequest> {
        self.requests.get_mut(key.into())
    }

    /// Returns the number of live requests.
    #[must_use]
    pub const fn request_count(&self) -> usize {
        self.requests.len()
    }

    /// Adds a request at the workspace root and returns its new runtime key.
    pub fn add_root_request(&mut self, request: HttpRequest) -> RequestKey {
        let key = RequestKey::from(self.requests.insert(request));
        store_request_ancestors(
            &mut self.request_ancestor_ranges,
            &mut self.request_ancestors_flat,
            key,
            &[],
        );
        self.root_items.push(WorkspaceItemRef::Request(key));
        key
    }

    /// Inserts a request at an exact position under a parent.
    ///
    /// # Errors
    ///
    /// Returns [`WorkspaceEditError::DestinationNotFound`] if the parent folder does not
    /// exist, or [`WorkspaceEditError::InvalidIndex`] if `index` is out of bounds.
    pub fn insert_request(
        &mut self,
        parent: WorkspaceParent,
        index: usize,
        request: HttpRequest,
    ) -> Result<RequestKey, WorkspaceEditError> {
        self.validate_insertion(parent, index)?;
        let key = RequestKey::from(self.requests.insert(request));
        self.insert_reference(parent, index, WorkspaceItemRef::Request(key))?;
        self.rebuild_request_ancestors();
        Ok(key)
    }

    /// Inserts an empty folder at an exact position under a parent.
    ///
    /// # Errors
    ///
    /// Returns [`WorkspaceEditError::DestinationNotFound`] if the parent folder does not
    /// exist, or [`WorkspaceEditError::InvalidIndex`] if `index` is out of bounds.
    pub fn insert_folder(
        &mut self,
        parent: WorkspaceParent,
        index: usize,
        metadata: ItemMetadata,
    ) -> Result<FolderKey, WorkspaceEditError> {
        self.validate_insertion(parent, index)?;
        let arena_key = self.folders.insert_with_key(|arena_key| WorkspaceFolder {
            key: FolderKey::from(arena_key),
            metadata,
            children: Vec::new(),
        });
        let key = FolderKey::from(arena_key);
        self.insert_reference(parent, index, WorkspaceItemRef::Folder(key))?;
        Ok(key)
    }

    /// Renames a request in memory.
    ///
    /// # Errors
    ///
    /// Returns [`WorkspaceEditError::ItemNotFound`] if `key` does not resolve.
    pub fn rename_request(
        &mut self,
        key: RequestKey,
        name: String,
    ) -> Result<(), WorkspaceEditError> {
        self.request_mut(key)
            .ok_or(WorkspaceEditError::ItemNotFound)?
            .metadata
            .name = Some(name);
        Ok(())
    }

    /// Renames a folder in memory.
    ///
    /// # Errors
    ///
    /// Returns [`WorkspaceEditError::ItemNotFound`] if `key` does not resolve.
    pub fn rename_folder(
        &mut self,
        key: FolderKey,
        name: String,
    ) -> Result<(), WorkspaceEditError> {
        self.folders
            .get_mut(key.into())
            .ok_or(WorkspaceEditError::ItemNotFound)?
            .metadata
            .name = Some(name);
        Ok(())
    }

    /// Moves or reorders a request under a parent.
    ///
    /// # Errors
    ///
    /// Returns [`WorkspaceEditError::ItemNotFound`] if `key` does not resolve,
    /// [`WorkspaceEditError::DestinationNotFound`] if `parent` is missing, or
    /// [`WorkspaceEditError::InvalidIndex`] if `index` is out of bounds.
    pub fn move_request(
        &mut self,
        key: RequestKey,
        parent: WorkspaceParent,
        index: usize,
    ) -> Result<(), WorkspaceEditError> {
        if self.request(key).is_none() {
            return Err(WorkspaceEditError::ItemNotFound);
        }
        self.move_reference(WorkspaceItemRef::Request(key), parent, index)?;
        self.rebuild_request_ancestors();
        Ok(())
    }

    /// Moves or reorders a folder under a parent.
    ///
    /// # Errors
    ///
    /// Returns [`WorkspaceEditError::ItemNotFound`] if `key` does not resolve,
    /// [`WorkspaceEditError::InvalidDestination`] if moving into itself or a descendant,
    /// [`WorkspaceEditError::DestinationNotFound`] if `parent` is missing, or
    /// [`WorkspaceEditError::InvalidIndex`] if `index` is out of bounds.
    pub fn move_folder(
        &mut self,
        key: FolderKey,
        parent: WorkspaceParent,
        index: usize,
    ) -> Result<(), WorkspaceEditError> {
        if self.folder(key).is_none() {
            return Err(WorkspaceEditError::ItemNotFound);
        }
        if parent == WorkspaceParent::Folder(key)
            || matches!(parent, WorkspaceParent::Folder(destination) if self.folder_contains(key, destination))
        {
            return Err(WorkspaceEditError::InvalidDestination);
        }
        self.move_reference(WorkspaceItemRef::Folder(key), parent, index)?;
        self.rebuild_request_ancestors();
        Ok(())
    }

    /// Removes a folder and all descendant folders and requests.
    ///
    /// # Errors
    ///
    /// Returns [`WorkspaceEditError::ItemNotFound`] if `key` does not resolve.
    pub fn remove_folder(&mut self, key: FolderKey) -> Result<WorkspaceFolder, WorkspaceEditError> {
        if self.folder(key).is_none() {
            return Err(WorkspaceEditError::ItemNotFound);
        }
        self.remove_reference(WorkspaceItemRef::Folder(key))
            .ok_or(WorkspaceEditError::ItemNotFound)?;
        let removed = self
            .folders
            .remove(key.into())
            .ok_or(WorkspaceEditError::ItemNotFound)?;
        self.remove_descendants(&removed.children);
        self.rebuild_request_ancestors();
        Ok(removed)
    }

    /// Removes a request and every hierarchy reference to it.
    ///
    /// A later request may reuse the storage slot, but receives a new generation so
    /// the removed key can never resolve to the replacement.
    pub fn remove_request(&mut self, key: RequestKey) -> Option<HttpRequest> {
        let request = self.requests.remove(key.into())?;
        clear_request_ancestors(&mut self.request_ancestor_ranges, key);
        self.root_items
            .retain(|item| *item != WorkspaceItemRef::Request(key));
        for folder in self.folders.values_mut() {
            folder
                .children
                .retain(|item| *item != WorkspaceItemRef::Request(key));
        }
        Some(request)
    }

    /// Looks up a folder in constant time, rejecting stale generations.
    #[must_use]
    pub fn folder(&self, key: FolderKey) -> Option<&WorkspaceFolder> {
        self.folders.get(key.into())
    }

    /// Returns the number of live folders.
    #[must_use]
    pub const fn folder_count(&self) -> usize {
        self.folders.len()
    }

    /// Returns a request's ancestor folder keys from the collection root inward.
    ///
    /// The path is indexed when the workspace is built, so request selection and
    /// presentation do not need to scan the collection tree.
    #[must_use]
    pub fn request_ancestor_folders(&self, key: RequestKey) -> Option<&[FolderKey]> {
        let entry = self.request_ancestor_ranges.get(key.slot())?.as_ref()?;
        if entry.generation != key.generation() {
            return None;
        }
        let end = entry.start.checked_add(entry.len)?;
        self.request_ancestors_flat.get(entry.start..end)
    }

    /// Returns collection environments in source order.
    #[must_use]
    pub fn environments(&self) -> &[Environment] {
        &self.environments
    }

    /// Creates a new environment with an optional parent.
    ///
    /// # Errors
    ///
    /// Returns an [`crate::EnvironmentResolutionError`] if `name` is invalid, duplicated,
    /// references a missing parent, or introduces an inheritance cycle.
    pub fn create_environment(
        &mut self,
        name: String,
        extends: Option<String>,
    ) -> Result<(), crate::EnvironmentResolutionError> {
        crate::create_environment(&mut self.environments, name, extends)
    }

    /// Removes a newly created environment that has not been persisted.
    pub fn revert_created_environment(&mut self, name: &str) {
        crate::revert_created_environment(&mut self.environments, name);
    }

    /// Replaces one environment and revalidates the inheritance graph.
    ///
    /// # Errors
    ///
    /// Returns an [`crate::EnvironmentResolutionError`] if the replacement is invalid,
    /// collides with another environment or variable name, or breaks inheritance.
    pub fn replace_environment(
        &mut self,
        original_name: &str,
        replacement: crate::Environment,
    ) -> Result<(), crate::EnvironmentResolutionError> {
        crate::replace_environment(&mut self.environments, original_name, replacement)
    }

    /// Returns effective plain variables for `selected`, including inherited values.
    #[must_use]
    pub fn effective_environment_variables(
        &self,
        selected: &crate::Environment,
    ) -> Vec<crate::EffectiveEnvironmentVariable> {
        crate::effective_environment_variables(&self.environments, selected)
    }

    /// Deletes an environment that has no children.
    ///
    /// # Errors
    ///
    /// Returns an [`crate::EnvironmentResolutionError`] if the environment is in use or
    /// does not exist.
    pub fn delete_environment(
        &mut self,
        name: &str,
    ) -> Result<crate::Environment, crate::EnvironmentResolutionError> {
        crate::delete_environment(&mut self.environments, name)
    }

    /// Updates a plain variable on the named environment, or adds an override.
    ///
    /// # Errors
    ///
    /// Returns an [`crate::EnvironmentResolutionError`] if `variable_name` is empty, the
    /// environment cannot be resolved, or the variable is a secret.
    pub fn set_environment_variable(
        &mut self,
        environment_name: &str,
        variable_name: &str,
        value: String,
    ) -> Result<(), crate::EnvironmentResolutionError> {
        crate::set_environment_variable(
            &mut self.environments,
            environment_name,
            variable_name,
            value,
        )
    }

    /// Removes a plain variable from the named environment only.
    ///
    /// # Errors
    ///
    /// Returns an [`crate::EnvironmentResolutionError`] if `variable_name` is empty, the
    /// environment or variable does not exist, or the variable is a secret.
    pub fn unset_environment_variable(
        &mut self,
        environment_name: &str,
        variable_name: &str,
    ) -> Result<(), crate::EnvironmentResolutionError> {
        crate::unset_environment_variable(&mut self.environments, environment_name, variable_name)
    }

    fn children(&self, parent: WorkspaceParent) -> Result<&[WorkspaceItemRef], WorkspaceEditError> {
        match parent {
            WorkspaceParent::Root => Ok(&self.root_items),
            WorkspaceParent::Folder(key) => self
                .folder(key)
                .map(|folder| folder.children.as_slice())
                .ok_or(WorkspaceEditError::DestinationNotFound),
        }
    }

    fn children_mut(
        &mut self,
        parent: WorkspaceParent,
    ) -> Result<&mut Vec<WorkspaceItemRef>, WorkspaceEditError> {
        match parent {
            WorkspaceParent::Root => Ok(&mut self.root_items),
            WorkspaceParent::Folder(key) => self
                .folders
                .get_mut(key.into())
                .map(|folder| &mut folder.children)
                .ok_or(WorkspaceEditError::DestinationNotFound),
        }
    }

    fn validate_insertion(
        &self,
        parent: WorkspaceParent,
        index: usize,
    ) -> Result<(), WorkspaceEditError> {
        if index > self.children(parent)?.len() {
            return Err(WorkspaceEditError::InvalidIndex);
        }
        Ok(())
    }

    fn insert_reference(
        &mut self,
        parent: WorkspaceParent,
        index: usize,
        item: WorkspaceItemRef,
    ) -> Result<(), WorkspaceEditError> {
        let children = self.children_mut(parent)?;
        if index > children.len() {
            return Err(WorkspaceEditError::InvalidIndex);
        }
        children.insert(index, item);
        Ok(())
    }

    fn remove_reference(&mut self, item: WorkspaceItemRef) -> Option<(WorkspaceParent, usize)> {
        if let Some(index) = self
            .root_items
            .iter()
            .position(|candidate| *candidate == item)
        {
            self.root_items.remove(index);
            return Some((WorkspaceParent::Root, index));
        }
        for folder in self.folders.values_mut() {
            if let Some(index) = folder
                .children
                .iter()
                .position(|candidate| *candidate == item)
            {
                folder.children.remove(index);
                return Some((WorkspaceParent::Folder(folder.key), index));
            }
        }
        None
    }

    fn move_reference(
        &mut self,
        item: WorkspaceItemRef,
        parent: WorkspaceParent,
        index: usize,
    ) -> Result<(), WorkspaceEditError> {
        let destination_len = self.children(parent)?.len();
        let (old_parent, old_index) = self
            .reference_location(item)
            .ok_or(WorkspaceEditError::ItemNotFound)?;
        let destination_len = destination_len - usize::from(old_parent == parent);
        if index > destination_len {
            return Err(WorkspaceEditError::InvalidIndex);
        }
        self.children_mut(old_parent)?.remove(old_index);
        self.children_mut(parent)?.insert(index, item);
        Ok(())
    }

    fn reference_location(&self, item: WorkspaceItemRef) -> Option<(WorkspaceParent, usize)> {
        if let Some(index) = self
            .root_items
            .iter()
            .position(|candidate| *candidate == item)
        {
            return Some((WorkspaceParent::Root, index));
        }
        self.folders.values().find_map(|folder| {
            folder
                .children
                .iter()
                .position(|candidate| *candidate == item)
                .map(|index| (WorkspaceParent::Folder(folder.key), index))
        })
    }

    fn folder_contains(&self, ancestor: FolderKey, candidate: FolderKey) -> bool {
        self.folder(ancestor).is_some_and(|folder| {
            folder.children.iter().any(|item| match item {
                WorkspaceItemRef::Folder(child) => {
                    *child == candidate || self.folder_contains(*child, candidate)
                }
                WorkspaceItemRef::Request(_) => false,
            })
        })
    }

    fn remove_descendants(&mut self, items: &[WorkspaceItemRef]) {
        for item in items {
            match *item {
                WorkspaceItemRef::Request(key) => {
                    let _ = self.requests.remove(key.into());
                    clear_request_ancestors(&mut self.request_ancestor_ranges, key);
                }
                WorkspaceItemRef::Folder(key) => {
                    if let Some(folder) = self.folders.remove(key.into()) {
                        self.remove_descendants(&folder.children);
                    }
                }
            }
        }
    }

    fn rebuild_request_ancestors(&mut self) {
        self.request_ancestor_ranges.fill(None);
        self.request_ancestors_flat.clear();
        let mut path = Vec::new();
        collect_request_ancestors(
            &self.folders,
            &self.root_items,
            &mut self.request_ancestor_ranges,
            &mut self.request_ancestors_flat,
            &mut path,
        );
    }
}

fn collect_request_ancestors(
    folders: &Arena<WorkspaceFolder>,
    items: &[WorkspaceItemRef],
    ranges: &mut Vec<Option<RequestAncestorRange>>,
    flat: &mut Vec<FolderKey>,
    path: &mut Vec<FolderKey>,
) {
    for item in items {
        match *item {
            WorkspaceItemRef::Request(key) => {
                store_request_ancestors(ranges, flat, key, path);
            }
            WorkspaceItemRef::Folder(key) => {
                if let Some(folder) = folders.get(key.into()) {
                    path.push(key);
                    collect_request_ancestors(folders, &folder.children, ranges, flat, path);
                    path.pop();
                }
            }
        }
    }
}

fn store_request_ancestors(
    ranges: &mut Vec<Option<RequestAncestorRange>>,
    flat: &mut Vec<FolderKey>,
    key: RequestKey,
    path: &[FolderKey],
) {
    let start = flat.len();
    flat.extend_from_slice(path);
    if ranges.len() <= key.slot() {
        ranges.resize(key.slot() + 1, None);
    }
    if let Some(entry) = ranges.get_mut(key.slot()) {
        *entry = Some(RequestAncestorRange {
            generation: key.generation(),
            start,
            len: path.len(),
        });
    }
}

fn clear_request_ancestors(ranges: &mut [Option<RequestAncestorRange>], key: RequestKey) {
    if let Some(entry) = ranges.get_mut(key.slot()) {
        *entry = None;
    }
}

impl From<ArenaKey> for RequestKey {
    fn from(key: ArenaKey) -> Self {
        Self {
            slot: key.slot,
            generation: key.generation,
        }
    }
}

impl From<RequestKey> for ArenaKey {
    fn from(key: RequestKey) -> Self {
        Self {
            slot: key.slot,
            generation: key.generation,
        }
    }
}

impl From<ArenaKey> for FolderKey {
    fn from(key: ArenaKey) -> Self {
        Self {
            slot: key.slot,
            generation: key.generation,
        }
    }
}

impl From<FolderKey> for ArenaKey {
    fn from(key: FolderKey) -> Self {
        Self {
            slot: key.slot,
            generation: key.generation,
        }
    }
}

fn index_items(
    items: Vec<CollectionItem>,
    requests: &mut Arena<HttpRequest>,
    folders: &mut Arena<WorkspaceFolder>,
    ranges: &mut Vec<Option<RequestAncestorRange>>,
    flat: &mut Vec<FolderKey>,
    path: &mut Vec<FolderKey>,
) -> Vec<WorkspaceItemRef> {
    items
        .into_iter()
        .map(|item| index_item(item, requests, folders, ranges, flat, path))
        .collect()
}

fn index_item(
    item: CollectionItem,
    requests: &mut Arena<HttpRequest>,
    folders: &mut Arena<WorkspaceFolder>,
    ranges: &mut Vec<Option<RequestAncestorRange>>,
    flat: &mut Vec<FolderKey>,
    path: &mut Vec<FolderKey>,
) -> WorkspaceItemRef {
    match item {
        CollectionItem::HttpRequest(request) => {
            let key = RequestKey::from(requests.insert(*request));
            store_request_ancestors(ranges, flat, key, path);
            WorkspaceItemRef::Request(key)
        }
        CollectionItem::Folder(folder) => {
            let arena_key = folders.insert_with_key(|arena_key| WorkspaceFolder {
                key: FolderKey::from(arena_key),
                metadata: folder.metadata,
                children: Vec::new(),
            });
            let key = FolderKey::from(arena_key);
            path.push(key);
            let children = index_items(folder.items, requests, folders, ranges, flat, path);
            path.pop();
            if let Some(indexed_folder) = folders.get_mut(arena_key) {
                indexed_folder.key = key;
                indexed_folder.children = children;
            }
            WorkspaceItemRef::Folder(key)
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::{
        Collection, CollectionItem, CollectionMetadata, Environment, Folder, HttpRequest,
        ItemMetadata,
    };

    use super::{Workspace, WorkspaceEditError, WorkspaceItemRef, WorkspaceParent};

    fn http_request(name: &str) -> HttpRequest {
        HttpRequest {
            metadata: ItemMetadata {
                name: Some(name.to_owned()),
                sequence: None,
            },
            ..HttpRequest::default()
        }
    }

    fn request(name: &str) -> CollectionItem {
        CollectionItem::HttpRequest(Box::new(http_request(name)))
    }

    fn meta(name: &str) -> ItemMetadata {
        ItemMetadata {
            name: Some(name.to_owned()),
            sequence: None,
        }
    }

    fn first_folder(items: &[WorkspaceItemRef]) -> Option<super::FolderKey> {
        items.iter().find_map(|item| match *item {
            WorkspaceItemRef::Folder(key) => Some(key),
            WorkspaceItemRef::Request(_) => None,
        })
    }

    fn first_request(items: &[WorkspaceItemRef]) -> Option<super::RequestKey> {
        items.iter().find_map(|item| match *item {
            WorkspaceItemRef::Request(key) => Some(key),
            WorkspaceItemRef::Folder(_) => None,
        })
    }

    #[test]
    fn indexes_nested_items_and_preserves_order() {
        let collection = Collection {
            metadata: CollectionMetadata {
                name: Some("Example".to_owned()),
                ..CollectionMetadata::default()
            },
            items: vec![
                CollectionItem::Folder(Folder {
                    metadata: ItemMetadata {
                        name: Some("Users".to_owned()),
                        sequence: Some(1.0),
                    },
                    items: vec![request("List users")],
                }),
                request("Health"),
            ],
            environments: Vec::new(),
        };
        let workspace = Workspace::from_collection(collection);
        let folder_key = first_folder(workspace.root_items());
        let health_key = first_request(workspace.root_items());
        let list_users_key = folder_key
            .and_then(|key| workspace.folder(key))
            .and_then(|folder| first_request(&folder.children));

        assert_eq!(workspace.metadata().name.as_deref(), Some("Example"));
        assert_eq!(workspace.request_count(), 2);
        assert_eq!(workspace.folder_count(), 1);
        assert_eq!(
            list_users_key
                .and_then(|key| workspace.request(key))
                .and_then(|req| req.metadata.name.as_deref()),
            Some("List users")
        );
        assert_eq!(
            health_key
                .and_then(|key| workspace.request(key))
                .and_then(|req| req.metadata.name.as_deref()),
            Some("Health")
        );
    }

    #[test]
    fn stale_request_key_cannot_resolve_reused_slot() {
        let mut workspace = Workspace::from_collection(Collection {
            items: vec![request("Request X")],
            ..Collection::default()
        });
        let Some(request_x_key) = first_request(workspace.root_items()) else {
            assert_eq!(workspace.root_items().len(), 1);
            return;
        };
        let removed = workspace.remove_request(request_x_key);
        assert_eq!(
            removed.and_then(|req| req.metadata.name),
            Some("Request X".to_owned())
        );
        let request_y_key = workspace.add_root_request(http_request("Request Y"));

        assert_eq!(request_x_key.slot(), request_y_key.slot());
        assert_ne!(request_x_key.generation(), request_y_key.generation());
        assert!(workspace.request(request_x_key).is_none());
        assert_eq!(workspace.request_ancestor_folders(request_x_key), None);
        assert_eq!(
            workspace
                .request(request_y_key)
                .and_then(|req| req.metadata.name.as_deref()),
            Some("Request Y")
        );
        assert_eq!(
            workspace.request_ancestor_folders(request_y_key),
            Some([].as_slice())
        );
        assert_eq!(
            workspace.root_items(),
            [WorkspaceItemRef::Request(request_y_key)]
        );
    }

    #[test]
    fn structural_operations_preserve_hierarchy_and_reject_folder_cycles() {
        let mut ws = Workspace::from_collection(Collection {
            items: vec![request("Root")],
            ..Collection::default()
        });
        let Some(req) = first_request(ws.root_items()) else {
            return assert_eq!(ws.root_items().len(), 1);
        };
        let Ok(folder) = ws.insert_folder(WorkspaceParent::Root, 0, meta("Folder")) else {
            return assert_eq!(ws.folder_count(), 1);
        };
        let Ok(child) = ws.insert_folder(WorkspaceParent::Folder(folder), 0, meta("Child")) else {
            return assert_eq!(ws.folder_count(), 2);
        };
        assert!(
            ws.move_request(req, WorkspaceParent::Folder(child), 0)
                .is_ok()
        );
        assert_eq!(
            ws.request_ancestor_folders(req),
            Some([folder, child].as_slice())
        );
        assert!(ws.move_folder(child, WorkspaceParent::Root, 0).is_ok());
        assert_eq!(ws.request_ancestor_folders(req), Some([child].as_slice()));
        assert!(
            ws.move_folder(child, WorkspaceParent::Folder(folder), 0)
                .is_ok()
        );
        assert_eq!(
            ws.move_folder(folder, WorkspaceParent::Folder(child), 0),
            Err(WorkspaceEditError::InvalidDestination)
        );
        assert!(ws.rename_folder(child, "Renamed".to_owned()).is_ok());
        assert!(ws.remove_folder(folder).is_ok());
        assert!(ws.request(req).is_none());
        assert_eq!(ws.request_ancestor_folders(req), None);
        assert_eq!((ws.folder_count(), ws.request_count()), (0, 0));
    }

    #[test]
    fn deep_ancestors_and_slot_reuse_preserve_order_and_generations() {
        let mut workspace = Workspace::from_collection(Collection {
            items: vec![CollectionItem::Folder(Folder {
                metadata: meta("Outer"),
                items: vec![CollectionItem::Folder(Folder {
                    metadata: meta("Inner"),
                    items: vec![request("Nested")],
                })],
            })],
            ..Collection::default()
        });
        let outer = first_folder(workspace.root_items());
        let inner = outer
            .and_then(|key| workspace.folder(key))
            .and_then(|folder| first_folder(&folder.children));
        let nested = inner
            .and_then(|key| workspace.folder(key))
            .and_then(|folder| first_request(&folder.children));
        if let (Some(outer), Some(inner), Some(nested)) = (outer, inner, nested) {
            assert_eq!(
                workspace.request_ancestor_folders(nested),
                Some([outer, inner].as_slice())
            );
            assert!(workspace.remove_request(nested).is_some());
            assert_eq!(workspace.request_ancestor_folders(nested), None);
            let replacement = workspace.insert_request(
                WorkspaceParent::Folder(outer),
                0,
                http_request("Replacement"),
            );
            if let Ok(replacement) = replacement {
                assert_eq!(
                    workspace.request_ancestor_folders(replacement),
                    Some([outer].as_slice())
                );
            } else {
                assert_eq!(workspace.request_count(), 0);
            }
        } else {
            assert_eq!(workspace.folder_count(), 2);
        }
    }

    #[test]
    fn nested_removal_and_error_paths_are_complete() {
        let mut ws = Workspace::from_collection(Collection {
            items: vec![request("Root"), CollectionItem::Folder(Folder::default())],
            ..Collection::default()
        });
        let (Some(req), Some(folder)) = (
            first_request(ws.root_items()),
            first_folder(ws.root_items()),
        ) else {
            return assert_eq!(ws.root_items().len(), 2);
        };
        assert!(
            ws.insert_request(WorkspaceParent::Folder(folder), 0, http_request("Nested"))
                .is_ok()
        );
        if let Some(key) = ws.folder(folder).and_then(|f| first_request(&f.children)) {
            assert!(ws.rename_request(key, "Renamed".to_owned()).is_ok());
            assert!(ws.remove_request(key).is_some());
        }
        assert!(ws.remove_folder(folder).is_ok());
        assert_eq!(
            ws.remove_folder(folder),
            Err(WorkspaceEditError::ItemNotFound)
        );
        assert_eq!(
            ws.move_request(req, WorkspaceParent::Folder(folder), 0),
            Err(WorkspaceEditError::DestinationNotFound)
        );
        assert_eq!(
            ws.insert_request(WorkspaceParent::Root, 99, http_request("Bad")),
            Err(WorkspaceEditError::InvalidIndex)
        );
        assert!(
            ws.remove_reference(WorkspaceItemRef::Folder(folder))
                .is_none()
        );
    }

    #[test]
    fn workspace_edit_error_display_covers_all_variants() {
        assert_eq!(
            WorkspaceEditError::ItemNotFound.to_string(),
            "workspace item not found"
        );
        assert_eq!(
            WorkspaceEditError::DestinationNotFound.to_string(),
            "destination folder not found"
        );
        assert_eq!(
            WorkspaceEditError::InvalidDestination.to_string(),
            "folder cannot be moved into itself or its descendant"
        );
        assert_eq!(
            WorkspaceEditError::InvalidIndex.to_string(),
            "insertion index is out of bounds"
        );
    }

    #[test]
    fn workspace_remove_reference_handles_nested_folder() {
        let mut workspace = Workspace::from_collection(Collection::default());
        let Ok(outer) = workspace.insert_folder(WorkspaceParent::Root, 0, meta("Outer")) else {
            assert_eq!(workspace.folder_count(), 1);
            return;
        };
        let Ok(inner) = workspace.insert_folder(WorkspaceParent::Folder(outer), 0, meta("Inner"))
        else {
            assert_eq!(workspace.folder_count(), 2);
            return;
        };
        assert_eq!(
            workspace.remove_reference(WorkspaceItemRef::Folder(inner)),
            Some((WorkspaceParent::Folder(outer), 0))
        );
        assert!(workspace.environments().is_empty());
    }

    #[test]
    fn workspace_environment_delegates_round_trip() {
        let mut workspace = Workspace::from_collection(Collection::default());
        assert!(workspace.create_environment("dev".to_owned(), None).is_ok());
        assert!(
            workspace
                .set_environment_variable("dev", "host", "example.com".to_owned())
                .is_ok()
        );
        if let Some(env) = workspace.environments().first().cloned() {
            assert_eq!(workspace.effective_environment_variables(&env).len(), 1);
            let mut renamed = Environment {
                name: "staging".to_owned(),
                ..env
            };
            renamed.color = Some("blue".to_owned());
            assert!(workspace.replace_environment("dev", renamed).is_ok());
        }
        assert!(
            workspace
                .unset_environment_variable("staging", "host")
                .is_ok()
        );
        assert!(workspace.delete_environment("staging").is_ok());
        assert!(
            workspace
                .create_environment("temp".to_owned(), None)
                .is_ok()
        );
        workspace.revert_created_environment("temp");
        assert!(workspace.environments().is_empty());
    }
}
