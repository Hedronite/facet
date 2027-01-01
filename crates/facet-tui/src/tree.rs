//! Sidebar tree with collapse + search state.
//!
//! `TreeView` holds the session-only collapse set, the search query, and
//! produces the visible rows in source order. Workspace keys remain
//! session-only per the architecture contract.

use std::collections::BTreeSet;

use probe_core::{FolderKey, RequestKey, Workspace, WorkspaceFolder, WorkspaceItemRef};

/// One row in the visible tree.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Row {
    Folder {
        key: FolderKey,
        depth: u8,
        /// Recursive request count, used for the `▸ Folder (3)` badge.
        request_count: u32,
    },
    Request {
        key: RequestKey,
        depth: u8,
    },
}

/// Sidebar state. Visible rows rebuild whenever the workspace, collapse
/// set, or search query changes.
#[derive(Default)]
pub(crate) struct TreeView {
    workspace: Option<Workspace>,
    collapsed: BTreeSet<FolderKey>,
    search: String,
    visible: Vec<Row>,
    selection: usize,
}

impl TreeView {
    /// Resets state to a fresh workspace, fully expanded.
    pub(crate) fn reset(&mut self, workspace: Workspace) {
        self.workspace = Some(workspace);
        self.collapsed.clear();
        self.search.clear();
        self.rebuild();
        self.selection = self.first_request_index().unwrap_or(0);
    }

    /// Updates the workspace in place (after persistence writes).
    pub(crate) fn set_workspace(&mut self, workspace: Workspace) {
        self.workspace = Some(workspace);
        self.rebuild();
    }

    /// Returns the workspace if one is loaded.
    #[cfg(test)]
    pub(crate) fn workspace(&self) -> Option<&Workspace> {
        self.workspace.as_ref()
    }

    /// True if the search query is non-empty.
    pub(crate) fn has_search(&self) -> bool {
        !self.search.is_empty()
    }

    /// Current search query.
    pub(crate) fn search(&self) -> &str {
        &self.search
    }

    /// Replaces the search query, rebuilding visible rows.
    #[cfg(test)]
    pub(crate) fn set_search(&mut self, query: impl Into<String>) {
        self.search = query.into();
        self.rebuild();
    }

    /// Pushes a character to the search query (no-op when no workspace).
    pub(crate) fn push_search(&mut self, ch: char) {
        if self.workspace.is_some() {
            self.search.push(ch);
            self.rebuild();
        }
    }

    /// Pops the last search character.
    pub(crate) fn pop_search(&mut self) {
        if self.search.pop().is_some() {
            self.rebuild();
        }
    }

    /// Clears the search query and restores the unfiltered tree.
    pub(crate) fn clear_search(&mut self) {
        if !self.search.is_empty() {
            let current = self.selected_request_key();
            self.search.clear();
            self.rebuild();
            if let Some(key) = current
                && let Some(index) = self.index_of_request(key)
            {
                self.selection = index;
            }
        }
    }

    /// Toggles the collapsed state of `key` and keeps that folder selected.
    pub(crate) fn toggle_collapsed(&mut self, key: FolderKey) {
        if !self.collapsed.remove(&key) {
            self.collapsed.insert(key);
        }
        self.rebuild();
        if let Some(index) = self.visible.iter().position(|row| match row {
            Row::Folder { key: candidate, .. } => *candidate == key,
            Row::Request { .. } => false,
        }) {
            self.selection = index;
        }
    }

    /// True when `key` is collapsed.
    pub(crate) fn is_collapsed(&self, key: FolderKey) -> bool {
        self.collapsed.contains(&key)
    }

    /// Currently visible rows in source order.
    pub(crate) fn visible_rows(&self) -> &[Row] {
        &self.visible
    }

    /// Current selection index into `visible_rows`.
    pub(crate) fn selection(&self) -> usize {
        self.selection
    }

    /// Currently selected row, if any.
    #[cfg(test)]
    pub(crate) fn selected_row(&self) -> Option<Row> {
        self.visible.get(self.selection).copied()
    }

    /// Moves the selection by `delta`, clamped to the visible range.
    pub(crate) fn move_selection(&mut self, delta: isize) {
        if self.visible.is_empty() {
            return;
        }
        let len = self.visible.len() as isize;
        let current = self.selection as isize;
        let next = usize::try_from((current + delta).clamp(0, len - 1)).unwrap_or(0);
        self.selection = next;
    }

    /// `gg` — first visible row.
    pub(crate) fn select_first(&mut self) {
        if !self.visible.is_empty() {
            self.selection = 0;
        }
    }

    /// `G` — last visible row.
    pub(crate) fn select_last(&mut self) {
        if !self.visible.is_empty() {
            self.selection = self.visible.len() - 1;
        }
    }

    /// Returns the request at the current selection, if any.
    pub(crate) fn selected_request_key(&self) -> Option<RequestKey> {
        self.visible.get(self.selection).and_then(|row| match row {
            Row::Request { key, .. } => Some(*key),
            Row::Folder { .. } => None,
        })
    }

    /// Returns the folder at the current selection, if any.
    pub(crate) fn selected_folder_key(&self) -> Option<FolderKey> {
        self.visible.get(self.selection).and_then(|row| match row {
            Row::Folder { key, .. } => Some(*key),
            Row::Request { .. } => None,
        })
    }

    fn first_request_index(&self) -> Option<usize> {
        self.visible
            .iter()
            .position(|row| matches!(row, Row::Request { .. }))
    }

    fn index_of_request(&self, key: RequestKey) -> Option<usize> {
        self.visible.iter().position(|row| match row {
            Row::Request { key: candidate, .. } => *candidate == key,
            Row::Folder { .. } => false,
        })
    }

    fn rebuild(&mut self) {
        let Some(workspace) = self.workspace.as_ref() else {
            self.visible.clear();
            self.selection = 0;
            return;
        };
        let query = self.search.trim().to_ascii_lowercase();
        let mut out: Vec<Row> = Vec::new();
        for item in workspace.root_items() {
            walk(*item, 0, workspace, &self.collapsed, &query, &mut out);
        }
        self.visible = out;
        if self.visible.is_empty() {
            self.selection = 0;
        } else if self.selection >= self.visible.len() {
            self.selection = self.visible.len() - 1;
        }
    }
}

struct Walker<'a> {
    workspace: &'a Workspace,
    collapsed: &'a BTreeSet<FolderKey>,
    query: &'a str,
    out: &'a mut Vec<Row>,
}

impl Walker<'_> {
    fn filter_active(&self) -> bool {
        !self.query.is_empty()
    }

    fn walk(&mut self, item: WorkspaceItemRef, depth: u8) {
        if let WorkspaceItemRef::Folder(key) = item {
            self.folder(key, depth);
        } else if let WorkspaceItemRef::Request(key) = item {
            self.request(key, depth);
        }
    }

    fn folder(&mut self, key: FolderKey, depth: u8) {
        let Some(folder) = self.workspace.folder(key) else {
            return;
        };
        let request_count = count_requests(folder, self.workspace);
        let start = self.out.len();
        let descend = self.filter_active() || !self.collapsed.contains(&key);
        if descend {
            for child in &folder.children {
                self.walk(*child, depth.saturating_add(1));
            }
        }
        let name_match = self.filter_active() && folder_name_matches(folder, self.query);
        let child_emitted = self.out.len() > start;
        if !self.filter_active() || name_match || child_emitted {
            self.out.insert(
                start,
                Row::Folder {
                    key,
                    depth,
                    request_count,
                },
            );
        }
    }

    fn request(&mut self, key: RequestKey, depth: u8) {
        let Some(request) = self.workspace.request(key) else {
            return;
        };
        let name = request
            .metadata
            .name
            .as_deref()
            .unwrap_or("")
            .to_ascii_lowercase();
        let url = request.url.as_deref().unwrap_or("").to_ascii_lowercase();
        if !self.filter_active() || name.contains(self.query) || url.contains(self.query) {
            self.out.push(Row::Request { key, depth });
        }
    }
}

fn walk(
    item: WorkspaceItemRef,
    depth: u8,
    workspace: &Workspace,
    collapsed: &BTreeSet<FolderKey>,
    query: &str,
    out: &mut Vec<Row>,
) {
    let mut walker = Walker {
        workspace,
        collapsed,
        query,
        out,
    };
    walker.walk(item, depth);
}

fn folder_name_matches(folder: &WorkspaceFolder, query: &str) -> bool {
    folder
        .metadata
        .name
        .as_deref()
        .unwrap_or("")
        .to_ascii_lowercase()
        .contains(query)
}

fn count_requests(folder: &WorkspaceFolder, workspace: &Workspace) -> u32 {
    let mut total = 0u32;
    let mut stack: Vec<&WorkspaceFolder> = vec![folder];
    while let Some(active) = stack.pop() {
        for child in &active.children {
            if let WorkspaceItemRef::Folder(key) = *child {
                if let Some(nested) = workspace.folder(key) {
                    stack.push(nested);
                }
            } else if let WorkspaceItemRef::Request(_) = *child {
                total += 1;
            }
        }
    }
    total
}

#[cfg(test)]
mod tests {
    use super::*;
    use probe_core::{Collection, CollectionItem, Folder, HttpRequest, ItemMetadata};

    fn collection(items: Vec<CollectionItem>) -> Collection {
        Collection {
            metadata: Default::default(),
            items,
            environments: Vec::new(),
        }
    }

    fn folder(name: &str, children: Vec<CollectionItem>) -> CollectionItem {
        CollectionItem::Folder(Folder {
            metadata: ItemMetadata {
                name: Some(name.to_string()),
                ..Default::default()
            },
            items: children,
        })
    }

    fn request(name: &str) -> CollectionItem {
        CollectionItem::HttpRequest(Box::new(HttpRequest {
            metadata: ItemMetadata {
                name: Some(name.to_string()),
                ..Default::default()
            },
            ..Default::default()
        }))
    }

    fn request_with_url(name: &str, url: &str) -> CollectionItem {
        CollectionItem::HttpRequest(Box::new(HttpRequest {
            metadata: ItemMetadata {
                name: Some(name.to_string()),
                ..Default::default()
            },
            url: Some(url.to_string()),
            ..Default::default()
        }))
    }

    #[test]
    fn expand_all_lists_every_request() {
        let workspace = Workspace::from_collection(collection(vec![
            request("alpha"),
            folder(
                "beta",
                vec![
                    request("beta-1"),
                    folder("nested", vec![request("nested-1")]),
                ],
            ),
            request("gamma"),
        ]));
        let mut view = TreeView::default();
        view.reset(workspace);
        let visible: Vec<_> = view
            .visible_rows()
            .iter()
            .map(|row| match row {
                Row::Folder { depth, .. } => format!("F d={depth}"),
                Row::Request { depth, .. } => format!("R d={depth}"),
            })
            .collect();
        assert_eq!(
            visible,
            vec![
                "R d=0".to_string(),
                "F d=0".to_string(),
                "R d=1".to_string(),
                "F d=1".to_string(),
                "R d=2".to_string(),
                "R d=0".to_string(),
            ]
        );
    }

    #[test]
    fn collapse_hides_descendants() {
        let workspace = Workspace::from_collection(collection(vec![folder(
            "beta",
            vec![
                request("beta-1"),
                folder("nested", vec![request("nested-1")]),
            ],
        )]));
        let mut view = TreeView::default();
        view.reset(workspace);
        let Some(Row::Folder {
            key: folder_key, ..
        }) = view.visible_rows().first()
        else {
            return;
        };
        let folder_key = *folder_key;
        view.toggle_collapsed(folder_key);
        let visible = view.visible_rows();
        assert_eq!(visible.len(), 1, "collapsed folder hides its descendants");
        assert!(view.is_collapsed(folder_key));
        assert!(matches!(view.selected_row(), Some(Row::Folder { .. })));
    }

    #[test]
    fn search_filters_visible_rows() {
        let workspace = Workspace::from_collection(collection(vec![
            request_with_url("List pets", "https://api.example.com/pets"),
            request_with_url("Health", "https://api.example.com/health"),
        ]));
        let mut view = TreeView::default();
        view.reset(workspace);
        view.set_search("pet");
        let names: Vec<_> = view
            .visible_rows()
            .iter()
            .filter_map(|row| match row {
                Row::Request { key, .. } => {
                    let request = view.workspace().unwrap().request(*key).unwrap();
                    Some(request.metadata.name.clone().unwrap_or_default())
                }
                _ => None,
            })
            .collect();
        assert_eq!(names, vec!["List pets".to_string()]);
    }

    #[test]
    fn search_finds_under_folder_with_match() {
        let workspace = Workspace::from_collection(collection(vec![folder(
            "Pets",
            vec![request_with_url("List", "https://api.example.com/pets")],
        )]));
        let mut view = TreeView::default();
        view.reset(workspace);
        view.set_search("PET");
        assert_eq!(
            view.visible_rows().len(),
            2,
            "folder and its child stay visible"
        );
    }

    #[test]
    fn search_opens_collapsed_folder() {
        let workspace = Workspace::from_collection(collection(vec![folder(
            "Pets",
            vec![request_with_url("List", "https://api.example.com/pets")],
        )]));
        let mut view = TreeView::default();
        view.reset(workspace);
        let Some(Row::Folder {
            key: folder_key, ..
        }) = view.visible_rows().first()
        else {
            return;
        };
        let folder_key = *folder_key;
        view.toggle_collapsed(folder_key);
        assert_eq!(view.visible_rows().len(), 1);
        view.set_search("list");
        assert_eq!(view.visible_rows().len(), 2);
    }

    #[test]
    fn folder_request_count_is_recursive() {
        let workspace = Workspace::from_collection(collection(vec![folder(
            "beta",
            vec![
                request("a"),
                request("b"),
                folder("nested", vec![request("c"), request("d"), request("e")]),
            ],
        )]));
        let mut view = TreeView::default();
        view.reset(workspace);
        let counts: Vec<_> = view
            .visible_rows()
            .iter()
            .filter_map(|row| match row {
                Row::Folder { request_count, .. } => Some(*request_count),
                _ => None,
            })
            .collect();
        assert_eq!(counts, vec![5, 3]);
    }

    #[test]
    fn select_first_and_last_jump_the_visible_rows() {
        let workspace = Workspace::from_collection(collection(vec![
            request("alpha"),
            request("beta"),
            request("gamma"),
        ]));
        let mut view = TreeView::default();
        view.reset(workspace);
        view.move_selection(1);
        assert_eq!(view.selection(), 1);
        view.select_last();
        assert_eq!(view.selection(), 2);
        view.select_first();
        assert_eq!(view.selection(), 0);
    }

    #[test]
    fn search_matches_folder_name_and_hides_non_matches() {
        let workspace = Workspace::from_collection(collection(vec![
            folder("Invoices", vec![request("list")]),
            folder("Users", vec![request("profile")]),
        ]));
        let mut view = TreeView::default();
        view.reset(workspace);
        view.set_search("invoice");
        assert_eq!(view.visible_rows().len(), 1);
        view.set_search("zzz-missing");
        assert!(view.visible_rows().is_empty());
        view.clear_search();
        assert_eq!(view.visible_rows().len(), 4);
    }

    #[test]
    fn empty_and_stale_tree_state_is_safe() {
        let mut view = TreeView::default();
        view.move_selection(2);
        view.clear_search();
        view.push_search('x');
        view.pop_search();
        let ws = Workspace::from_collection(collection(vec![folder("f", vec![])]));
        let Some(WorkspaceItemRef::Folder(key)) = ws.root_items().first().copied() else {
            return;
        };
        view.toggle_collapsed(key);
        assert!(view.visible_rows().is_empty());
        view.set_search("stale");
        assert!(view.visible_rows().is_empty());
    }

    #[test]
    fn search_push_pop_and_clear_restore_selection() {
        let workspace = Workspace::from_collection(collection(vec![
            request_with_url("List pets", "https://api.example.com/pets"),
            request_with_url("Health", "https://api.example.com/health"),
        ]));
        let mut view = TreeView::default();
        view.reset(workspace);
        view.set_search("pet");
        view.pop_search();
        view.pop_search();
        view.pop_search();
        assert_eq!(view.visible_rows().len(), 2);
        view.push_search('h');
        view.push_search('e');
        assert_eq!(view.visible_rows().len(), 1);
        view.clear_search();
        assert_eq!(view.visible_rows().len(), 2);
        assert!(view.selected_request_key().is_some());
        view.clear_search();
    }

    #[test]
    fn clear_search_with_folder_selected_and_stale_folder_toggle() {
        let mut workspace = Workspace::from_collection(collection(vec![
            folder("Pets", vec![request("List")]),
            request("Health"),
        ]));
        let Some(WorkspaceItemRef::Folder(key)) = workspace.root_items().first().copied() else {
            return;
        };
        assert!(workspace.remove_folder(key).is_ok());
        let mut view = TreeView::default();
        view.reset(workspace);
        view.toggle_collapsed(key);
        assert!(view.selected_request_key().is_some());
        assert!(view.selected_folder_key().is_none());
    }

    #[test]
    fn walk_ignores_stale_keys() {
        let mut ws =
            Workspace::from_collection(collection(vec![folder("a", vec![]), request("r")]));
        let (Some(fk_ref), Some(rk_ref)) = (
            ws.root_items().first().copied(),
            ws.root_items().get(1).copied(),
        ) else {
            return;
        };
        if let WorkspaceItemRef::Folder(fk) = fk_ref {
            assert!(ws.remove_folder(fk).is_ok());
        }
        if let WorkspaceItemRef::Request(rk) = rk_ref {
            assert!(ws.remove_request(rk).is_some());
        }
        let mut out = Vec::new();
        walk(fk_ref, 0, &ws, &BTreeSet::new(), "", &mut out);
        walk(rk_ref, 0, &ws, &BTreeSet::new(), "", &mut out);
        assert!(out.is_empty());
    }
}
