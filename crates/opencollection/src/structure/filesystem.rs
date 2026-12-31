use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
};

use serde_yaml_ng::Value;

use super::{
    StructureError, atomic_write, checked_index, create_atomic, io_error, set_info_field,
    unique_suffix,
};

type ReorderPlan<'a> = (&'a Path, Option<(&'a Path, Option<usize>)>);

pub(super) fn reorder_directories(plans: &[ReorderPlan<'_>]) -> Result<Vec<usize>, StructureError> {
    let mut outputs = Vec::with_capacity(plans.len());
    let mut updates = BTreeMap::<PathBuf, (Vec<u8>, Vec<u8>)>::new();
    for (directory, moved) in plans {
        let mut children = direct_children(directory)?;
        let resulting_index = if let Some((path, requested)) = moved {
            let position = children
                .iter()
                .position(|child| child.path == *path)
                .ok_or_else(|| StructureError::InvalidDestination(path.display().to_string()))?;
            let child = children.remove(position);
            let index = checked_index(*requested, children.len())?;
            children.insert(index, child);
            index
        } else {
            0
        };
        for (index, child) in children.iter().enumerate() {
            let original =
                fs::read(&child.config).map_err(|source| io_error(&child.config, source))?;
            let mut value: Value = serde_yaml_ng::from_slice(&original)
                .map_err(|error| StructureError::InvalidDocument(error.to_string()))?;
            set_info_field(&mut value, "seq", Value::Number((index as u64 + 1).into()))?;
            let serialized = serde_yaml_ng::to_string(&value)
                .map_err(|error| StructureError::InvalidDocument(error.to_string()))?
                .into_bytes();
            updates.insert(child.config.clone(), (original, serialized));
        }
        outputs.push(resulting_index);
    }
    write_transaction(&updates)?;
    Ok(outputs)
}

fn write_transaction(
    updates: &BTreeMap<PathBuf, (Vec<u8>, Vec<u8>)>,
) -> Result<(), StructureError> {
    write_transaction_with(updates, atomic_write)
}

pub(super) fn write_transaction_with(
    updates: &BTreeMap<PathBuf, (Vec<u8>, Vec<u8>)>,
    mut write: impl FnMut(&Path, &[u8], &[u8]) -> Result<(), super::SaveError>,
) -> Result<(), StructureError> {
    let snapshots = create_recovery_snapshots(updates)?;
    let mut written: Vec<PathBuf> = Vec::new();
    for (path, (original, replacement)) in updates {
        if let Err(error) = write(path, replacement, original) {
            return handle_write_failure(error, updates, &written, &snapshots, &mut write);
        }
        written.push(path.clone());
    }
    remove_recovery_snapshots(&snapshots);
    Ok(())
}

fn handle_write_failure(
    error: super::SaveError,
    updates: &BTreeMap<PathBuf, (Vec<u8>, Vec<u8>)>,
    written: &[PathBuf],
    snapshots: &RecoverySnapshots,
    write: &mut impl FnMut(&Path, &[u8], &[u8]) -> Result<(), super::SaveError>,
) -> Result<(), StructureError> {
    let mut rollback_failure = None;
    for completed in written.iter().rev() {
        if let Some((before, after)) = updates.get(completed)
            && let Err(rollback_error) = write(completed, before, after)
        {
            rollback_failure.get_or_insert_with(|| {
                format!(
                    "could not restore {}: {rollback_error}",
                    completed.display()
                )
            });
        }
    }
    if let Some(message) = rollback_failure {
        return Err(StructureError::RecoveryRequired(format!(
            "{message}; durable snapshots retained: {}",
            recovery_snapshot_summary(snapshots)
        )));
    }
    remove_recovery_snapshots(snapshots);
    Err(error.into())
}

struct RecoverySnapshots {
    directory: Option<PathBuf>,
    files: Vec<(PathBuf, PathBuf)>,
}

fn create_recovery_snapshots(
    updates: &BTreeMap<PathBuf, (Vec<u8>, Vec<u8>)>,
) -> Result<RecoverySnapshots, StructureError> {
    if updates.is_empty() {
        return Ok(RecoverySnapshots {
            directory: None,
            files: Vec::new(),
        });
    }
    let suffix = unique_suffix();
    let common = common_parent(updates.keys()).ok_or_else(|| {
        StructureError::InvalidDestination(
            "ordering transaction paths do not share a recovery directory".to_owned(),
        )
    })?;
    let directory = common.join(format!(".probe-recovery-{suffix}"));
    fs::create_dir(&directory).map_err(|source| io_error(&directory, source))?;
    let mut snapshots = RecoverySnapshots {
        directory: Some(directory.clone()),
        files: Vec::with_capacity(updates.len()),
    };
    let mut manifest = String::new();
    for (index, (path, (original, _))) in updates.iter().enumerate() {
        let backup = snapshot_backup_path(&directory, index, path);
        if let Err(error) = create_atomic(&backup, original) {
            remove_recovery_snapshots(&snapshots);
            return Err(error);
        }
        manifest.push_str(&format!("{}\t{}\n", backup.display(), path.display()));
        snapshots.files.push((path.clone(), backup));
    }
    let manifest_path = directory.join("manifest.txt");
    if let Err(error) = create_atomic(&manifest_path, manifest.as_bytes()) {
        remove_recovery_snapshots(&snapshots);
        return Err(error);
    }
    Ok(snapshots)
}

fn snapshot_backup_path(directory: &Path, index: usize, path: &Path) -> PathBuf {
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("document");
    directory.join(format!("{index:04}-{file_name}.bak"))
}

fn common_parent<'a>(mut paths: impl Iterator<Item = &'a PathBuf>) -> Option<PathBuf> {
    let mut common = paths.next()?.parent()?.to_owned();
    for path in paths {
        while !path.starts_with(&common) {
            if !common.pop() {
                return None;
            }
        }
    }
    Some(common)
}

fn remove_recovery_snapshots(snapshots: &RecoverySnapshots) {
    if let Some(directory) = &snapshots.directory {
        drop(fs::remove_dir_all(directory));
    }
}

fn recovery_snapshot_summary(snapshots: &RecoverySnapshots) -> String {
    snapshots
        .files
        .iter()
        .map(|(original, backup)| format!("{} -> {}", original.display(), backup.display()))
        .collect::<Vec<_>>()
        .join(", ")
}

#[derive(Debug)]
pub(super) struct DiskChild {
    pub(super) path: PathBuf,
    pub(super) config: PathBuf,
    pub(super) sequence: f64,
}

pub(super) fn direct_children(directory: &Path) -> Result<Vec<DiskChild>, StructureError> {
    let mut children = Vec::new();
    for entry in read_entries(directory)? {
        let path = entry.path();
        let Some(config) = child_config_path(&path) else {
            continue;
        };
        if let Some(child) = read_disk_child(path, config)? {
            children.push(child);
        }
    }
    children.sort_by(|left, right| {
        left.sequence
            .total_cmp(&right.sequence)
            .then_with(|| left.path.cmp(&right.path))
    });
    Ok(children)
}

fn child_config_path(path: &Path) -> Option<PathBuf> {
    if path.is_dir() {
        let yml = path.join("folder.yml");
        let yaml = path.join("folder.yaml");
        if yml.is_file() {
            return Some(yml);
        }
        return yaml.is_file().then_some(yaml);
    }
    let stem = path.file_stem().and_then(|value| value.to_str());
    let is_yaml = matches!(
        path.extension().and_then(|value| value.to_str()),
        Some("yml" | "yaml")
    );
    let reserved = matches!(stem, Some("opencollection" | "folder"));
    (is_yaml && !reserved).then(|| path.to_owned())
}

fn read_disk_child(path: PathBuf, config: PathBuf) -> Result<Option<DiskChild>, StructureError> {
    let source = fs::read(&config).map_err(|error| io_error(&config, error))?;
    let value: Value = serde_yaml_ng::from_slice(&source)
        .map_err(|error| StructureError::InvalidDocument(error.to_string()))?;
    let Some(info) = value.get("info") else {
        return Ok(None);
    };
    let Some(item_type) = info.get("type").and_then(Value::as_str) else {
        return Ok(None);
    };
    if !matches!(item_type, "http" | "folder") {
        return Ok(None);
    }
    let sequence = info
        .get("seq")
        .and_then(Value::as_f64)
        .unwrap_or(f64::INFINITY);
    Ok(Some(DiskChild {
        path,
        config,
        sequence,
    }))
}

pub(super) fn discover_documents(root: &Path) -> Result<BTreeSet<PathBuf>, StructureError> {
    let mut documents = BTreeSet::new();
    let root_config = ["yml", "yaml"]
        .into_iter()
        .map(|extension| root.join(format!("opencollection.{extension}")))
        .find(|path| path.is_file())
        .ok_or_else(|| StructureError::ConcurrentModification(root.join("opencollection.yml")))?;
    documents.insert(root_config);
    discover_item_documents(root, "opencollection", &mut documents)?;
    Ok(documents)
}

fn discover_item_documents(
    directory: &Path,
    reserved_stem: &str,
    documents: &mut BTreeSet<PathBuf>,
) -> Result<(), StructureError> {
    for entry in read_entries(directory)? {
        discover_item_entry(&entry, reserved_stem, documents)?;
    }
    Ok(())
}

fn discover_item_entry(
    entry: &fs::DirEntry,
    reserved_stem: &str,
    documents: &mut BTreeSet<PathBuf>,
) -> Result<(), StructureError> {
    let file_type = entry
        .file_type()
        .map_err(|source| io_error(&entry.path(), source))?;
    if file_type.is_symlink() {
        return Ok(());
    }
    let path = entry.path();
    if file_type.is_dir() {
        discover_folder_directory(&path, documents)?;
    } else if is_document_yaml(&path, reserved_stem) {
        documents.insert(path);
    }
    Ok(())
}

fn discover_folder_directory(
    path: &Path,
    documents: &mut BTreeSet<PathBuf>,
) -> Result<(), StructureError> {
    let config = ["yml", "yaml"]
        .into_iter()
        .map(|extension| path.join(format!("folder.{extension}")))
        .find(|candidate| candidate.is_file());
    if let Some(config) = config {
        documents.insert(config);
        discover_item_documents(path, "folder", documents)?;
    }
    Ok(())
}

fn is_document_yaml(path: &Path, reserved_stem: &str) -> bool {
    matches!(
        path.extension().and_then(|value| value.to_str()),
        Some("yml" | "yaml")
    ) && path.file_stem().and_then(|value| value.to_str()) != Some(reserved_stem)
}

fn read_entries(directory: &Path) -> Result<Vec<fs::DirEntry>, StructureError> {
    fs::read_dir(directory)
        .map_err(|source| io_error(directory, source))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|source| io_error(directory, source))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::repository::SaveError;
    use std::time::{SystemTime, UNIX_EPOCH};

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> std::io::Result<Self> {
            let stamp = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos();
            let path = std::env::temp_dir().join(format!(
                "probe-filesystem-test-{}-{stamp}-{name}",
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

    #[test]
    fn write_transaction_rolls_back_without_failure() {
        let root = TempDir::new("rollback-ok").unwrap();
        let mut updates = BTreeMap::new();
        updates.insert(root.0.join("a.yml"), (b"a".to_vec(), b"a2".to_vec()));
        updates.insert(root.0.join("b.yml"), (b"b".to_vec(), b"b2".to_vec()));
        let mut calls = 0;
        let error = write_transaction_with(&updates, |_, _, _| {
            calls += 1;
            if calls == 2 {
                Err(SaveError::EmptyUpdate)
            } else {
                Ok(())
            }
        })
        .unwrap_err();
        assert!(matches!(error, StructureError::InvalidDocument(_)));
        let entries: Vec<_> = fs::read_dir(&root.0).unwrap().collect();
        assert!(entries.is_empty());
    }

    #[test]
    fn write_transaction_rejects_unrelated_roots() {
        let mut updates = BTreeMap::new();
        updates.insert(PathBuf::from("/"), (b"a".to_vec(), b"b".to_vec()));
        let error = write_transaction_with(&updates, |_, _, _| Ok(())).unwrap_err();
        assert!(matches!(error, StructureError::InvalidDestination(_)));
    }

    #[test]
    fn direct_children_handles_folder_yaml_and_skips_unknown_items() {
        let root = TempDir::new("children").unwrap();
        fs::create_dir(root.0.join("group")).unwrap();
        fs::write(
            root.0.join("group/folder.yaml"),
            "info: { name: Group, type: folder }\n",
        )
        .unwrap();
        fs::write(root.0.join("skip-no-info.yml"), "other: true\n").unwrap();
        fs::write(
            root.0.join("skip-unknown.yml"),
            "info: { name: Note, type: note }\n",
        )
        .unwrap();
        fs::write(
            root.0.join("notes.txt"),
            "info: { name: Text, type: http }\nhttp: { method: GET }\n",
        )
        .unwrap();
        fs::write(
            root.0.join("folder.yml"),
            "info: { name: Reserved, type: folder }\n",
        )
        .unwrap();
        let children = direct_children(&root.0).unwrap();
        assert_eq!(children.len(), 1);
        let child = children.first().unwrap();
        assert!(child.config.ends_with("folder.yaml"));
        assert!(child.sequence.is_infinite());
    }

    #[test]
    fn discover_documents_covers_folder_yaml_and_symlink_skip() {
        let root = TempDir::new("discover").unwrap();
        fs::write(
            root.0.join("opencollection.yml"),
            "opencollection: 1.0.0\ninfo: { name: Root }\nbundled: false\n",
        )
        .unwrap();
        fs::create_dir(root.0.join("empty")).unwrap();
        fs::create_dir(root.0.join("group")).unwrap();
        fs::write(
            root.0.join("group/folder.yaml"),
            "info: { name: Group, type: folder }\n",
        )
        .unwrap();
        fs::write(root.0.join("group/child.yml"), "info: { type: http }\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            fs::write(root.0.join("real.yml"), "info: { type: http }\n").unwrap();
            symlink(root.0.join("real.yml"), root.0.join("link.yml")).unwrap();
        }
        fs::write(root.0.join("reads.txt"), "ignored").unwrap();
        let documents = discover_documents(&root.0).unwrap();
        assert!(!documents.contains(&root.0.join("reads.txt")));
        assert!(documents.contains(&root.0.join("group/folder.yaml")));
        assert!(documents.contains(&root.0.join("group/child.yml")));
        #[cfg(unix)]
        {
            assert!(documents.contains(&root.0.join("real.yml")));
            assert!(!documents.contains(&root.0.join("link.yml")));
        }
    }

    #[test]
    fn discover_documents_requires_root_config() {
        let root = TempDir::new("discover-missing").unwrap();
        let error = discover_documents(&root.0).unwrap_err();
        assert!(matches!(error, StructureError::ConcurrentModification(_)));
    }
}
