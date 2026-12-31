use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};

use probe_core::{CollectionItem, Environment, Workspace, WorkspaceItemRef, validate_environments};
use serde_yaml_ng::Value;

use super::{
    EnvironmentPersistence, LoadError, LoadedWorkspace, LocatedFolder, LocatedRequest,
    RequestPersistence, SourceDocument, WorkspaceSource,
};
use crate::{EnvironmentDocument, ParseError, ParsedCollection, parse, project_item};

/// Loads a bundled OpenCollection file or an unbundled collection directory.
///
/// # Errors
///
/// Returns [`LoadError`] if the path cannot be resolved or read, the YAML or item
/// documents fail to parse, the bundled mode disagrees with the resource kind, or
/// cross-document environment validation fails.
pub fn load_workspace(path: impl AsRef<Path>) -> Result<LoadedWorkspace, LoadError> {
    let path = path.as_ref();
    let canonical_path = fs::canonicalize(path).map_err(|source| LoadError::Io {
        path: path.to_owned(),
        source,
    })?;
    if canonical_path.is_dir() {
        if let Some(config) = config_file(&canonical_path, "opencollection") {
            let source = read_to_string(&config)?;
            if parse(&source).is_ok_and(|parsed| parsed.is_bundled()) {
                return load_bundled_source(&source, Some(&config));
            }
        }
        load_unbundled(&canonical_path)
    } else {
        load_bundled(&canonical_path)
    }
}

/// Loads a bundled OpenCollection workspace from an in-memory YAML document.
///
/// Structural selectors are identical to selectors produced when the same bundled
/// document is loaded from a file.
///
/// # Errors
///
/// Returns [`LoadError`] if the YAML fails to parse, the document is not bundled,
/// or workspace validation fails.
pub fn load_workspace_from_str(source: &str) -> Result<LoadedWorkspace, LoadError> {
    load_bundled_source(source, None)
}

#[derive(Debug)]
enum LocatorNode {
    Folder {
        selector: String,
        children: Vec<LocatorNode>,
    },
    Request {
        selector: String,
        persistence: Option<RequestPersistence>,
    },
}

fn load_bundled(path: &Path) -> Result<LoadedWorkspace, LoadError> {
    let source = read_to_string(path)?;
    load_bundled_source(&source, Some(path))
}

fn load_bundled_source(
    source: &str,
    document_path: Option<&Path>,
) -> Result<LoadedWorkspace, LoadError> {
    let source_name = document_path.unwrap_or_else(|| Path::new("<memory>"));
    let parsed = parse(source).map_err(|source| LoadError::Parse {
        path: source_name.to_owned(),
        source,
    })?;
    if !parsed.is_bundled() {
        return Err(LoadError::InvalidMode {
            path: source_name.to_owned(),
            expected_bundled: true,
        });
    }
    let nodes = bundled_locator_nodes(parsed.document(), "items", document_path);
    let workspace = Workspace::from_collection(parsed.into_collection());
    let mut loaded = index_locators(workspace, &nodes);
    if let Some(path) = document_path {
        loaded.environment_persistence =
            bundled_environment_persistences(loaded.workspace.environments(), path);
        loaded.documents.insert(
            path.to_owned(),
            SourceDocument {
                original_source: source.as_bytes().to_vec(),
            },
        );
        loaded.source = WorkspaceSource::Bundled(path.to_owned());
    }
    Ok(loaded)
}

fn load_unbundled(root: &Path) -> Result<LoadedWorkspace, LoadError> {
    let root_config = config_file(root, "opencollection")
        .ok_or_else(|| LoadError::MissingRoot(root.to_owned()))?;
    let source = read_to_string(&root_config)?;
    let parsed = parse_unbundled_root(&root_config, &source)?;
    let mut collection = parsed.into_collection();
    let mut documents = BTreeMap::new();
    documents.insert(
        root_config.clone(),
        SourceDocument {
            original_source: source.into_bytes(),
        },
    );
    let loaded_items = read_items(root, root, "opencollection", &mut documents)?;
    let (items, nodes): (Vec<_>, Vec<_>) = loaded_items.into_iter().unzip();
    collection.items = items;
    let mut environment_persistence =
        bundled_environment_persistences(&collection.environments, &root_config);
    let file_environments = read_environments(root, &mut documents)?;
    append_environments(
        &mut collection,
        &mut environment_persistence,
        file_environments,
    );
    validate_environments(&collection.environments).map_err(|error| LoadError::Validation {
        path: root.to_owned(),
        message: error.to_string(),
    })?;

    let workspace = Workspace::from_collection(collection);
    let mut loaded = index_locators(workspace, &nodes);
    loaded.environment_persistence = environment_persistence;
    loaded.documents = documents;
    loaded.source = WorkspaceSource::Unbundled(root.to_owned());
    Ok(loaded)
}

fn parse_unbundled_root(root_config: &Path, source: &str) -> Result<ParsedCollection, LoadError> {
    let parsed = parse(source).map_err(|source| LoadError::Parse {
        path: root_config.to_owned(),
        source,
    })?;
    if parsed.is_bundled() {
        return Err(LoadError::InvalidMode {
            path: root_config.to_owned(),
            expected_bundled: false,
        });
    }
    Ok(parsed)
}

fn append_environments(
    collection: &mut probe_core::Collection,
    environment_persistence: &mut BTreeMap<String, EnvironmentPersistence>,
    file_environments: Vec<(Environment, PathBuf)>,
) {
    for (environment, path) in file_environments {
        environment_persistence.insert(
            environment.name.clone(),
            EnvironmentPersistence {
                document_path: path,
                bundled_index: None,
            },
        );
        collection.environments.push(environment);
    }
}

fn read_items(
    directory: &Path,
    root: &Path,
    reserved_stem: &str,
    documents: &mut BTreeMap<PathBuf, SourceDocument>,
) -> Result<Vec<(CollectionItem, LocatorNode)>, LoadError> {
    let mut entries = read_directory(directory)?;
    entries.sort_by_key(|entry| entry.file_name());
    let mut items = Vec::new();
    for entry in entries {
        collect_item_entry(&entry, root, reserved_stem, documents, &mut items)?;
    }
    sort_items(&mut items);
    Ok(items)
}

fn collect_item_entry(
    entry: &fs::DirEntry,
    root: &Path,
    reserved_stem: &str,
    documents: &mut BTreeMap<PathBuf, SourceDocument>,
    items: &mut Vec<(CollectionItem, LocatorNode)>,
) -> Result<(), LoadError> {
    let file_type = entry.file_type().map_err(|source| LoadError::Io {
        path: entry.path(),
        source,
    })?;
    if file_type.is_symlink() {
        return Ok(());
    }
    let path = entry.path();
    if file_type.is_dir() {
        collect_folder_item(&path, root, documents, items)
    } else {
        collect_request_item(&path, root, reserved_stem, documents, items)
    }
}

fn collect_folder_item(
    path: &Path,
    root: &Path,
    documents: &mut BTreeMap<PathBuf, SourceDocument>,
    items: &mut Vec<(CollectionItem, LocatorNode)>,
) -> Result<(), LoadError> {
    if let Some(item) = read_folder_entry(path, root, documents)? {
        items.push(item);
    }
    Ok(())
}

fn collect_request_item(
    path: &Path,
    root: &Path,
    reserved_stem: &str,
    documents: &mut BTreeMap<PathBuf, SourceDocument>,
    items: &mut Vec<(CollectionItem, LocatorNode)>,
) -> Result<(), LoadError> {
    if candidate_request_path(path, reserved_stem)
        && let Some(item) = read_request_entry(path, root, documents)?
    {
        items.push(item);
    }
    Ok(())
}

fn candidate_request_path(path: &Path, reserved_stem: &str) -> bool {
    is_yaml_file(path) && path.file_stem().and_then(|stem| stem.to_str()) != Some(reserved_stem)
}

fn read_folder_entry(
    path: &Path,
    root: &Path,
    documents: &mut BTreeMap<PathBuf, SourceDocument>,
) -> Result<Option<(CollectionItem, LocatorNode)>, LoadError> {
    let Some(folder_config) = config_file(path, "folder") else {
        return Ok(None);
    };
    let read = read_item(&folder_config)?;
    documents.insert(
        folder_config.clone(),
        SourceDocument {
            original_source: read.original_source.clone(),
        },
    );
    let mut folder = match read.item {
        Some(CollectionItem::Folder(folder)) => folder,
        Some(_) => {
            return Err(LoadError::InvalidItem {
                path: folder_config,
                message: "folder.yml must describe a folder".to_owned(),
            });
        }
        None => return Ok(None),
    };
    let children = read_items(path, root, "folder", documents)?;
    let (child_items, child_nodes): (Vec<_>, Vec<_>) = children.into_iter().unzip();
    folder.items = child_items;
    Ok(Some((
        CollectionItem::Folder(folder),
        LocatorNode::Folder {
            selector: relative_selector(root, path),
            children: child_nodes,
        },
    )))
}

fn read_request_entry(
    path: &Path,
    root: &Path,
    documents: &mut BTreeMap<PathBuf, SourceDocument>,
) -> Result<Option<(CollectionItem, LocatorNode)>, LoadError> {
    let read = read_item(path)?;
    documents.insert(
        path.to_owned(),
        SourceDocument {
            original_source: read.original_source.clone(),
        },
    );
    let Some(item) = read.item else {
        return Ok(None);
    };
    match item {
        CollectionItem::HttpRequest(request) => Ok(Some((
            CollectionItem::HttpRequest(request),
            LocatorNode::Request {
                selector: relative_selector(root, path),
                persistence: Some(RequestPersistence {
                    document_path: path.to_owned(),
                    item_path: Vec::new(),
                }),
            },
        ))),
        _ => Err(LoadError::InvalidItem {
            path: path.to_owned(),
            message: "folders must be represented by directories with folder.yml".to_owned(),
        }),
    }
}

fn sort_items(items: &mut [(CollectionItem, LocatorNode)]) {
    items.sort_by(|(left, left_node), (right, right_node)| {
        item_sequence(left)
            .total_cmp(&item_sequence(right))
            .then_with(|| locator_selector(left_node).cmp(locator_selector(right_node)))
    });
}

struct ReadItem {
    item: Option<CollectionItem>,
    original_source: Vec<u8>,
}

fn read_item(path: &Path) -> Result<ReadItem, LoadError> {
    let source = read_to_string(path)?;
    let value: Value = serde_yaml_ng::from_str(&source).map_err(|source| LoadError::Parse {
        path: path.to_owned(),
        source: ParseError::new(source),
    })?;
    let item = project_item(value).map_err(|source| LoadError::Parse {
        path: path.to_owned(),
        source: ParseError::new(source),
    })?;
    Ok(ReadItem {
        item,
        original_source: source.into_bytes(),
    })
}

fn read_environments(
    root: &Path,
    documents: &mut BTreeMap<PathBuf, SourceDocument>,
) -> Result<Vec<(Environment, PathBuf)>, LoadError> {
    let directory = root.join("environments");
    if !directory.is_dir() {
        return Ok(Vec::new());
    }

    let mut entries = read_directory(&directory)?;
    entries.sort_by_key(|entry| entry.file_name());
    let mut environments = Vec::new();
    for entry in entries {
        let path = entry.path();
        let file_type = entry.file_type().map_err(|source| LoadError::Io {
            path: path.clone(),
            source,
        })?;
        if !file_type.is_file() || !is_yaml_file(&path) {
            continue;
        }
        let source = read_to_string(&path)?;
        let environment: EnvironmentDocument =
            serde_yaml_ng::from_str(&source).map_err(|source| LoadError::Parse {
                path: path.clone(),
                source: ParseError::new(source),
            })?;
        documents.insert(
            path.clone(),
            SourceDocument {
                original_source: source.into_bytes(),
            },
        );
        environments.push((environment.into_domain(), path));
    }
    Ok(environments)
}

fn bundled_environment_persistences(
    environments: &[Environment],
    document_path: &Path,
) -> BTreeMap<String, EnvironmentPersistence> {
    environments
        .iter()
        .enumerate()
        .map(|(index, environment)| {
            (
                environment.name.clone(),
                EnvironmentPersistence {
                    document_path: document_path.to_owned(),
                    bundled_index: Some(index),
                },
            )
        })
        .collect()
}

fn bundled_locator_nodes(
    document: &Value,
    prefix: &str,
    document_path: Option<&Path>,
) -> Vec<LocatorNode> {
    let items = document
        .get("items")
        .and_then(Value::as_sequence)
        .map_or(&[][..], Vec::as_slice);
    locator_nodes_from_items(items, prefix, document_path, &[])
}

fn locator_nodes_from_items(
    items: &[Value],
    prefix: &str,
    document_path: Option<&Path>,
    parent_path: &[usize],
) -> Vec<LocatorNode> {
    items
        .iter()
        .enumerate()
        .filter_map(|(index, value)| {
            let mut item_path = parent_path.to_vec();
            item_path.push(index);
            let item_type = value
                .get("info")
                .and_then(|info| info.get("type"))
                .and_then(Value::as_str);
            match item_type {
                Some("http") => Some(LocatorNode::Request {
                    selector: format!("{prefix}/{index}"),
                    persistence: document_path.map(|path| RequestPersistence {
                        document_path: path.to_owned(),
                        item_path,
                    }),
                }),
                Some("folder") => {
                    let children = value
                        .get("items")
                        .and_then(Value::as_sequence)
                        .map_or(&[][..], Vec::as_slice);
                    Some(LocatorNode::Folder {
                        selector: format!("{prefix}/{index}"),
                        children: locator_nodes_from_items(
                            children,
                            &format!("{prefix}/{index}/items"),
                            document_path,
                            &item_path,
                        ),
                    })
                }
                _ => None,
            }
        })
        .collect()
}

fn index_locators(workspace: Workspace, nodes: &[LocatorNode]) -> LoadedWorkspace {
    let mut requests = Vec::new();
    let mut folders = Vec::new();
    index_locator_nodes(
        &workspace,
        workspace.root_items(),
        nodes,
        &mut requests,
        &mut folders,
    );
    let request_indices_by_selector = index_by(&requests, |request| request.selector.clone());
    let folder_indices_by_selector = index_by(&folders, |folder| folder.selector.clone());
    let request_indices_by_key = index_by(&requests, |request| request.key);
    let folder_indices_by_key = index_by(&folders, |folder| folder.key);
    LoadedWorkspace {
        workspace,
        requests,
        folders,
        request_indices_by_selector,
        folder_indices_by_selector,
        request_indices_by_key,
        folder_indices_by_key,
        environment_persistence: BTreeMap::new(),
        documents: BTreeMap::new(),
        source: WorkspaceSource::Memory,
    }
}

fn index_by<T, K: Ord>(items: &[T], key: impl Fn(&T) -> K) -> BTreeMap<K, usize> {
    items
        .iter()
        .enumerate()
        .map(|(index, item)| (key(item), index))
        .collect()
}

fn item_sequence(item: &CollectionItem) -> f64 {
    match item {
        CollectionItem::Folder(folder) => folder.metadata.sequence,
        CollectionItem::HttpRequest(request) => request.metadata.sequence,
        _ => None,
    }
    .unwrap_or(f64::INFINITY)
}

fn locator_selector(node: &LocatorNode) -> &str {
    match node {
        LocatorNode::Folder { selector, .. } | LocatorNode::Request { selector, .. } => selector,
    }
}

fn index_locator_nodes(
    workspace: &Workspace,
    items: &[WorkspaceItemRef],
    nodes: &[LocatorNode],
    requests: &mut Vec<LocatedRequest>,
    folders: &mut Vec<LocatedFolder>,
) {
    for (item, node) in items.iter().zip(nodes) {
        match (item, node) {
            (
                WorkspaceItemRef::Request(key),
                LocatorNode::Request {
                    selector,
                    persistence,
                },
            ) => {
                requests.push(LocatedRequest {
                    selector: selector.clone(),
                    key: *key,
                    persistence: persistence.clone(),
                });
            }
            (WorkspaceItemRef::Folder(key), LocatorNode::Folder { selector, children }) => {
                folders.push(LocatedFolder {
                    selector: selector.clone(),
                    key: *key,
                });
                if let Some(folder) = workspace.folder(*key) {
                    index_locator_nodes(workspace, &folder.children, children, requests, folders);
                }
            }
            _ => {}
        }
    }
}

fn config_file(directory: &Path, stem: &str) -> Option<PathBuf> {
    ["yml", "yaml"]
        .into_iter()
        .map(|extension| directory.join(format!("{stem}.{extension}")))
        .find(|path| path.is_file())
}

fn read_directory(path: &Path) -> Result<Vec<fs::DirEntry>, LoadError> {
    fs::read_dir(path)
        .map_err(|source| LoadError::Io {
            path: path.to_owned(),
            source,
        })?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|source| LoadError::Io {
            path: path.to_owned(),
            source,
        })
}

fn read_to_string(path: &Path) -> Result<String, LoadError> {
    fs::read_to_string(path).map_err(|source| LoadError::Io {
        path: path.to_owned(),
        source,
    })
}

fn is_yaml_file(path: &Path) -> bool {
    matches!(
        path.extension().and_then(|value| value.to_str()),
        Some("yml" | "yaml")
    )
}

pub(crate) fn relative_selector(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .components()
        .map(|component| component.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/")
}

#[cfg(test)]
mod sequence_tests {
    use super::item_sequence;
    use probe_core::{CollectionItem, Folder, HttpRequest, ItemMetadata};

    #[test]
    fn item_sequence_returns_metadata_sequence_or_infinity() {
        let folder = CollectionItem::Folder(Folder {
            metadata: ItemMetadata {
                sequence: Some(2.5),
                ..ItemMetadata::default()
            },
            items: Vec::new(),
        });
        let req = CollectionItem::HttpRequest(Box::new(HttpRequest {
            metadata: ItemMetadata {
                sequence: Some(7.0),
                ..ItemMetadata::default()
            },
            ..HttpRequest::default()
        }));
        let unset = CollectionItem::HttpRequest(Box::default());
        assert_eq!(item_sequence(&folder), 2.5);
        assert_eq!(item_sequence(&req), 7.0);
        assert!(item_sequence(&unset).is_infinite());
    }
}

#[cfg(test)]
mod loader_tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> std::io::Result<Self> {
            let stamp = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos();
            let path = std::env::temp_dir().join(format!(
                "probe-loader-test-{}-{stamp}-{name}",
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

    fn write(root: &Path, relative: &str, contents: &str) -> Result<(), LoadError> {
        let path = root.join(relative);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|source| LoadError::Io {
                path: parent.to_owned(),
                source,
            })?;
        }
        fs::write(&path, contents).map_err(|source| LoadError::Io { path, source })
    }

    fn write_unbundled_root(root: &Path) -> Result<(), LoadError> {
        write(
            root,
            "opencollection.yml",
            "opencollection: 1.0.0\ninfo: { name: Unbundled }\nbundled: false\n",
        )
    }

    #[test]
    fn missing_root_and_invalid_root_modes_are_reported() {
        let root = TempDir::new("missing-root").unwrap();
        let error = load_workspace(&root.0).unwrap_err();
        assert!(matches!(error, LoadError::MissingRoot(_)));

        write(&root.0, "opencollection.yml", "[").unwrap();
        let error = load_workspace(&root.0).unwrap_err();
        assert!(matches!(error, LoadError::Parse { .. }));

        write(
            &root.0,
            "opencollection.yml",
            "opencollection: 1.0.0\ninfo: { name: Bundled }\nbundled: true\n",
        )
        .unwrap();
        let bundled = load_workspace(&root.0).unwrap();
        assert!(!bundled.uses_path_locators());
        let error = parse_unbundled_root(
            Path::new("opencollection.yml"),
            "opencollection: 1.0.0\ninfo: { name: Bundled }\nbundled: true\n",
        )
        .unwrap_err();
        assert!(matches!(
            error,
            LoadError::InvalidMode {
                expected_bundled: false,
                ..
            }
        ));
    }

    #[test]
    fn unbundled_validation_and_item_shape_errors_are_reported() {
        let root = TempDir::new("unbundled-errors").unwrap();
        write_unbundled_root(&root.0).unwrap();
        write(
            &root.0,
            "environments/bad.yml",
            "name: bad\nextends: missing\n",
        )
        .unwrap();
        let error = load_workspace(&root.0).unwrap_err();
        assert!(matches!(error, LoadError::Validation { .. }));

        let folder_root = TempDir::new("folder-errors").unwrap();
        write_unbundled_root(&folder_root.0).unwrap();
        write(
            &folder_root.0,
            "weird/folder.yml",
            "info: { name: Weird, type: http }\nhttp: { method: GET }\n",
        )
        .unwrap();
        let error = load_workspace(&folder_root.0).unwrap_err();
        assert!(matches!(error, LoadError::InvalidItem { .. }));

        write(
            &folder_root.0,
            "badfolder.yml",
            "info: { name: Folder, type: folder }\nitems: []\n",
        )
        .unwrap();
        let error = load_workspace(&folder_root.0).unwrap_err();
        assert!(matches!(error, LoadError::InvalidItem { .. }));
    }

    #[test]
    fn unbundled_parse_errors_and_skipped_entries() {
        let root = TempDir::new("parse-errors").unwrap();
        write_unbundled_root(&root.0).unwrap();
        write(&root.0, "broken.yml", "[").unwrap();
        let error = load_workspace(&root.0).unwrap_err();
        assert!(matches!(error, LoadError::Parse { .. }));
        let shape_root = TempDir::new("shape-error").unwrap();
        write_unbundled_root(&shape_root.0).unwrap();
        write(
            &shape_root.0,
            "shape.yml",
            "info: { type: http }\nhttp: [1]\n",
        )
        .unwrap();
        let error = load_workspace(&shape_root.0).unwrap_err();
        assert!(matches!(error, LoadError::Parse { .. }));
        let env_root = TempDir::new("env-parse-error").unwrap();
        write_unbundled_root(&env_root.0).unwrap();
        write(&env_root.0, "environments/notes.txt", "not yaml").unwrap();
        write(
            &env_root.0,
            "environments/nested/file.yml",
            "name: nested\n",
        )
        .unwrap();
        let loaded = load_workspace(&env_root.0).unwrap();
        assert!(loaded.workspace().environments().is_empty());
        write(&env_root.0, "environments/bad.yml", "[").unwrap();
        let error = load_workspace(&env_root.0).unwrap_err();
        assert!(matches!(error, LoadError::Parse { .. }));
    }
    #[test]
    fn items_sort_by_sequence_then_selector() {
        let root = TempDir::new("sort").unwrap();
        write_unbundled_root(&root.0).unwrap();
        let first = "info: { name: Z, type: http, seq: 1 }\nhttp: { method: GET }\n";
        let second = "info: { name: A, type: http, seq: 2 }\nhttp: { method: GET }\n";
        let last = "info: { name: M, type: http }\nhttp: { method: GET }\n";
        write(&root.0, "z.yml", first).unwrap();
        write(&root.0, "a.yml", second).unwrap();
        write(&root.0, "m.yml", last).unwrap();
        let loaded = load_workspace(&root.0).unwrap();
        let selectors: Vec<_> = loaded
            .requests()
            .iter()
            .map(|request| request.selector())
            .collect();
        assert_eq!(selectors, ["z.yml", "a.yml", "m.yml"]);
    }

    #[test]
    fn folder_yaml_fallback_and_skipped_unknown_folders() {
        let root = TempDir::new("folder-fallback").unwrap();
        write_unbundled_root(&root.0).unwrap();
        write(
            &root.0,
            "skip/folder.yml",
            "info: { name: Skip, type: note }\n",
        )
        .unwrap();
        write(
            &root.0,
            "group/folder.yaml",
            "info: { name: Group, type: folder }\n",
        )
        .unwrap();
        write(
            &root.0,
            "group/child.yml",
            "info: { name: Child, type: http }\nhttp: { method: GET }\n",
        )
        .unwrap();
        let loaded = load_workspace(&root.0).unwrap();
        assert_eq!(loaded.workspace().folder_count(), 1);
        assert_eq!(loaded.workspace().request_count(), 1);
        assert!(loaded.request_key("group/child.yml").is_some());
    }

    #[cfg(unix)]
    #[test]
    fn unbundled_symlinks_are_skipped() {
        use std::os::unix::fs::symlink;

        let root = TempDir::new("symlink-skip").unwrap();
        write_unbundled_root(&root.0).unwrap();
        write(
            &root.0,
            "real.yml",
            "info: { name: Real, type: http }\nhttp: { method: GET }\n",
        )
        .unwrap();
        symlink(root.0.join("real.yml"), root.0.join("linked.yml")).unwrap();
        let loaded = load_workspace(&root.0).unwrap();
        assert_eq!(loaded.workspace().request_count(), 1);
        assert!(loaded.request_key("real.yml").is_some());
    }

    #[test]
    fn direct_io_helpers_report_filesystem_errors() {
        let missing = Path::new("/definitely-missing-probe-path/file.yml");
        assert!(matches!(read_to_string(missing), Err(LoadError::Io { .. })));
        assert!(matches!(read_directory(missing), Err(LoadError::Io { .. })));
        assert!(!is_yaml_file(Path::new("notes.txt")));
    }
}
