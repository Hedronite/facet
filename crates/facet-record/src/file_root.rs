//! H7: file bodies stay under the collection root.
//!
//! `probe-http` opens a file body, or a multipart file part, at whatever
//! path the resolved request names: relative to `base_directory`, or
//! absolute. [`confine`] runs before every send. It resolves each such path
//! the way `probe-http` would, canonicalizes it and the root, and refuses a
//! path whose canonical form is not a regular file inside the canonical
//! root, compared by component. It hands back a copy of the request with
//! those canonical paths, which is what gets sent. No error carries a path.
//!
//! Residual: the check and `probe-http`'s open are two steps. Someone who
//! can write inside the root can swap the file between them; see
//! `docs/FACET.md`.

use std::path::{Path, PathBuf};

use probe_core::{
    Body, HttpRequest, MultipartPart, MultipartPartKind, MultipartValue, RequestBody,
};

/// What [`confine`] does with a path outside the root.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Outside {
    /// Refuse it. The TUI and MCP always pass this.
    Refuse,
    /// Let it through, still canonicalized and rewritten:
    /// `--allow-file-outside-root` on `request run` and `replay` only.
    Allow,
}

/// Why a file body was refused before the send. Never names a path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum FileRootError {
    /// The canonical path is outside the canonical root (`..`, an absolute
    /// path, or a symlink).
    Outside,
    /// The file does not exist, is not a regular file, or its canonical
    /// path is not UTF-8.
    Missing,
    /// There is no root on disk to compare against.
    NoBase,
}

impl FileRootError {
    /// Stable programmatic category, the same for every reason.
    #[must_use]
    pub fn category(self) -> &'static str {
        "file_body_outside_root"
    }

    /// Which check refused the path.
    #[must_use]
    pub fn reason(self) -> &'static str {
        match self {
            Self::Outside => "outside_root",
            Self::Missing => "missing",
            Self::NoBase => "no_base",
        }
    }
}

impl std::fmt::Display for FileRootError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::Outside => "a file body resolves outside the collection root",
            Self::Missing => "a file body is missing or is not a regular file",
            Self::NoBase => "a file body needs a collection on disk to resolve against",
        })
    }
}

impl std::error::Error for FileRootError {}

/// `request` with every file path `probe-http` would open rewritten to its
/// canonical absolute form, or the reason one is refused. Checked: the
/// single body, or every selected variant; in it, every selected file
/// reference and every enabled, named multipart file part. A request with
/// no file path comes back unchanged. The caller sends the returned copy
/// and keeps `request` for its hash, preview and record.
///
/// # Errors
///
/// [`FileRootError::NoBase`] with no canonical `base_directory`,
/// [`FileRootError::Missing`] for a path that is not a regular file, and
/// [`FileRootError::Outside`] for one outside the root. With
/// [`Outside::Allow`], only `Missing` is returned.
pub fn confine(
    request: &HttpRequest,
    base_directory: Option<&Path>,
    outside: Outside,
) -> Result<HttpRequest, FileRootError> {
    let mut confined = request.clone();
    let root = Root {
        base: base_directory,
        canonical: base_directory.and_then(|base| base.canonicalize().ok()),
        outside,
    };
    match confined.body.as_mut() {
        Some(RequestBody::Single(body)) => root.body(body)?,
        Some(RequestBody::Variants(variants)) => {
            for variant in variants.iter_mut().filter(|variant| variant.selected) {
                root.body(&mut variant.body)?;
            }
        }
        _ => {}
    }
    Ok(confined)
}

fn is_checked_file_part(part: &MultipartPart) -> bool {
    part.kind == MultipartPartKind::File && !part.disabled && !part.name.trim().is_empty()
}

struct Root<'a> {
    base: Option<&'a Path>,
    canonical: Option<PathBuf>,
    outside: Outside,
}

impl Root<'_> {
    fn body(&self, body: &mut Body) -> Result<(), FileRootError> {
        match body {
            Body::File(files) => {
                for file in files.iter_mut().filter(|file| file.selected) {
                    self.place(&mut file.file_path)?;
                }
            }
            Body::Multipart(parts) => self.multipart_parts(parts)?,
            _ => {}
        }
        Ok(())
    }

    fn multipart_parts(&self, parts: &mut [MultipartPart]) -> Result<(), FileRootError> {
        for part in parts.iter_mut().filter(|part| is_checked_file_part(part)) {
            self.place_multipart_value(&mut part.value)?;
        }
        Ok(())
    }

    fn place_multipart_value(&self, value: &mut MultipartValue) -> Result<(), FileRootError> {
        match value {
            MultipartValue::Single(path) => self.place(path),
            MultipartValue::Multiple(paths) => {
                paths.iter_mut().try_for_each(|path| self.place(path))
            }
            _ => Ok(()),
        }
    }

    /// Resolves `path` as `probe-http`'s `resolve_path` does, checks it,
    /// and rewrites it to the canonical form.
    fn place(&self, path: &mut String) -> Result<(), FileRootError> {
        if self.canonical.is_none() && self.outside == Outside::Refuse {
            return Err(FileRootError::NoBase);
        }
        let canonical = self.resolve_canonical(Path::new(path.as_str()))?;
        let inside = self
            .canonical
            .as_deref()
            .is_some_and(|root| canonical.starts_with(root));
        if !inside && self.outside == Outside::Refuse {
            return Err(FileRootError::Outside);
        }
        *path = canonical
            .into_os_string()
            .into_string()
            .map_err(|_| FileRootError::Missing)?;
        Ok(())
    }

    fn resolve_canonical(&self, given: &Path) -> Result<PathBuf, FileRootError> {
        let resolved = match (self.base, given.is_absolute()) {
            (Some(base), false) => base.join(given),
            _ => given.to_owned(),
        };
        // Intentionally drops the OS error so FileRootError never leaks a path.
        let canonical = resolved.canonicalize().ok().ok_or(FileRootError::Missing)?;
        if !canonical.is_file() {
            return Err(FileRootError::Missing);
        }
        Ok(canonical)
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use probe_core::{BodyVariant, FileReference, MultipartPart};

    use super::*;

    struct Tree {
        tmp: tempfile::TempDir,
    }

    impl Tree {
        fn new() -> Option<Self> {
            let tmp = tempfile::tempdir().ok()?;
            fs::create_dir(tmp.path().join("root")).ok()?;
            fs::create_dir(tmp.path().join("root/sub")).ok()?;
            fs::create_dir(tmp.path().join("root-x")).ok()?;
            fs::write(tmp.path().join("root/in.bin"), b"inside").ok()?;
            fs::write(tmp.path().join("root/sub/deep.bin"), b"deep").ok()?;
            fs::write(tmp.path().join("root-x/out.bin"), b"sibling").ok()?;
            fs::write(tmp.path().join("out.bin"), b"outside").ok()?;
            Some(Self { tmp })
        }

        fn root(&self) -> PathBuf {
            self.tmp.path().join("root")
        }

        fn canonical(&self, relative: &str) -> Option<String> {
            self.tmp
                .path()
                .join(relative)
                .canonicalize()
                .ok()?
                .into_os_string()
                .into_string()
                .ok()
        }
    }

    fn file_body(path: &str) -> HttpRequest {
        HttpRequest {
            body: Some(RequestBody::Single(Body::File(vec![FileReference {
                file_path: path.to_owned(),
                content_type: "application/octet-stream".to_owned(),
                selected: true,
            }]))),
            ..HttpRequest::default()
        }
    }

    fn enabled_multipart(value: MultipartValue) -> HttpRequest {
        HttpRequest {
            body: Some(RequestBody::Single(Body::Multipart(vec![MultipartPart {
                name: "upload".to_owned(),
                kind: MultipartPartKind::File,
                value,
                content_type: None,
                disabled: false,
            }]))),
            ..HttpRequest::default()
        }
    }

    fn disabled_multipart(value: MultipartValue) -> HttpRequest {
        HttpRequest {
            body: Some(RequestBody::Single(Body::Multipart(vec![MultipartPart {
                name: "upload".to_owned(),
                kind: MultipartPartKind::File,
                value,
                content_type: None,
                disabled: true,
            }]))),
            ..HttpRequest::default()
        }
    }

    fn sent_path(request: &HttpRequest) -> Option<&str> {
        match request.body.as_ref() {
            Some(RequestBody::Single(Body::File(files))) => {
                files.first().map(|f| f.file_path.as_str())
            }
            Some(RequestBody::Single(Body::Multipart(parts))) => {
                parts.first().and_then(|part| match &part.value {
                    MultipartValue::Single(path) => Some(path.as_str()),
                    MultipartValue::Multiple(paths) => paths.first().map(String::as_str),
                    _ => None,
                })
            }
            _ => None,
        }
    }

    fn refuse(tree: &Tree, request: &HttpRequest) -> Result<HttpRequest, FileRootError> {
        confine(request, Some(&tree.root()), Outside::Refuse)
    }

    #[test]
    fn relative_inside_is_rewritten_to_the_canonical_path() {
        let Some(tree) = Tree::new() else {
            return;
        };
        for given in ["in.bin", "./in.bin", "sub/../in.bin"] {
            let request = file_body(given);
            let sent = refuse(&tree, &request).ok();
            assert_eq!(
                sent.as_ref().and_then(sent_path),
                tree.canonical("root/in.bin").as_deref(),
                "{given}"
            );
            assert_eq!(
                sent_path(&request),
                Some(given),
                "the original is untouched"
            );
        }
        let sent = refuse(&tree, &file_body("sub/deep.bin")).ok();
        assert_eq!(
            sent.as_ref().and_then(sent_path),
            tree.canonical("root/sub/deep.bin").as_deref()
        );
    }

    #[test]
    fn absolute_inside_is_rewritten_and_absolute_outside_refused() {
        let Some(tree) = Tree::new() else {
            return;
        };
        let inside = tree.root().join("in.bin");
        let sent = refuse(&tree, &file_body(inside.to_str().unwrap_or_default())).ok();
        assert_eq!(
            sent.as_ref().and_then(sent_path),
            tree.canonical("root/in.bin").as_deref()
        );
        let outside = tree.tmp.path().join("out.bin");
        assert_eq!(
            refuse(&tree, &file_body(outside.to_str().unwrap_or_default())),
            Err(FileRootError::Outside)
        );
    }

    #[test]
    fn the_root_is_compared_by_component_not_by_prefix() {
        let Some(tree) = Tree::new() else {
            return;
        };
        let sibling = tree.tmp.path().join("root-x/out.bin");
        assert!(
            sibling
                .to_str()
                .zip(tree.root().to_str())
                .is_some_and(|(s, r)| s.starts_with(r))
        );
        assert_eq!(
            refuse(&tree, &file_body(sibling.to_str().unwrap_or_default())),
            Err(FileRootError::Outside)
        );
        assert_eq!(
            refuse(&tree, &file_body("../root-x/out.bin")),
            Err(FileRootError::Outside)
        );
    }

    #[test]
    fn dotdot_escape_is_refused() {
        let Some(tree) = Tree::new() else {
            return;
        };
        for given in ["../out.bin", "sub/../../out.bin"] {
            assert_eq!(
                refuse(&tree, &file_body(given)),
                Err(FileRootError::Outside),
                "{given}"
            );
        }
    }

    #[test]
    fn symlinks_are_judged_by_their_target() {
        let Some(tree) = Tree::new() else {
            return;
        };
        assert!(
            std::os::unix::fs::symlink(
                tree.tmp.path().join("out.bin"),
                tree.root().join("link-out")
            )
            .is_ok()
        );
        assert!(
            std::os::unix::fs::symlink(tree.root().join("in.bin"), tree.root().join("link-in"))
                .is_ok()
        );
        assert_eq!(
            refuse(&tree, &file_body("link-out")),
            Err(FileRootError::Outside)
        );
        let sent = refuse(&tree, &file_body("link-in")).ok();
        assert_eq!(
            sent.as_ref().and_then(sent_path),
            tree.canonical("root/in.bin").as_deref()
        );
    }

    #[test]
    fn missing_a_directory_and_no_base_are_refused() {
        let Some(tree) = Tree::new() else {
            return;
        };
        assert_eq!(
            refuse(&tree, &file_body("nope.bin")),
            Err(FileRootError::Missing)
        );
        assert_eq!(
            refuse(&tree, &file_body("sub")),
            Err(FileRootError::Missing)
        );
        assert_eq!(
            confine(&file_body("in.bin"), None, Outside::Refuse),
            Err(FileRootError::NoBase)
        );
        let missing_root = tree.tmp.path().join("no-such-root");
        assert_eq!(
            confine(&file_body("in.bin"), Some(&missing_root), Outside::Refuse),
            Err(FileRootError::NoBase)
        );
    }

    #[test]
    fn allow_lets_outside_through_canonicalized_but_never_a_missing_file() {
        let Some(tree) = Tree::new() else {
            return;
        };
        let allow = |request: &HttpRequest| confine(request, Some(&tree.root()), Outside::Allow);
        let sent = allow(&file_body("../out.bin")).ok();
        assert_eq!(
            sent.as_ref().and_then(sent_path),
            tree.canonical("out.bin").as_deref()
        );
        let outside = tree.tmp.path().join("out.bin");
        let sent = confine(
            &file_body(outside.to_str().unwrap_or_default()),
            None,
            Outside::Allow,
        )
        .ok();
        assert_eq!(
            sent.as_ref().and_then(sent_path),
            tree.canonical("out.bin").as_deref()
        );
        assert_eq!(
            allow(&file_body("../nope.bin")),
            Err(FileRootError::Missing)
        );
    }

    #[test]
    fn multipart_file_parts_are_checked_and_rewritten() {
        let Some(tree) = Tree::new() else {
            return;
        };
        let sent = refuse(
            &tree,
            &enabled_multipart(MultipartValue::Single("in.bin".into())),
        )
        .ok();
        assert_eq!(
            sent.as_ref().and_then(sent_path),
            tree.canonical("root/in.bin").as_deref()
        );
        assert_eq!(
            refuse(
                &tree,
                &enabled_multipart(MultipartValue::Single("../out.bin".into()))
            ),
            Err(FileRootError::Outside)
        );
        let both = MultipartValue::Multiple(vec!["in.bin".into(), "../out.bin".into()]);
        assert_eq!(
            refuse(&tree, &enabled_multipart(both)),
            Err(FileRootError::Outside)
        );
        let disabled = disabled_multipart(MultipartValue::Single("../out.bin".into()));
        assert_eq!(refuse(&tree, &disabled).ok().as_ref(), Some(&disabled));
    }

    fn selected_file_ref(path: &str) -> FileReference {
        FileReference {
            file_path: path.to_owned(),
            content_type: "text/plain".to_owned(),
            selected: true,
        }
    }
    fn unselected_file_ref(path: &str) -> FileReference {
        FileReference {
            file_path: path.to_owned(),
            content_type: "text/plain".to_owned(),
            selected: false,
        }
    }

    #[test]
    fn only_selected_files_and_variants_are_checked() {
        let Some(tree) = Tree::new() else {
            return;
        };
        let request = HttpRequest {
            body: Some(RequestBody::Variants(vec![
                BodyVariant {
                    title: "unused".to_owned(),
                    selected: false,
                    body: Body::File(vec![selected_file_ref("../out.bin")]),
                },
                BodyVariant {
                    title: "used".to_owned(),
                    selected: true,
                    body: Body::File(vec![
                        unselected_file_ref("../out.bin"),
                        selected_file_ref("in.bin"),
                    ]),
                },
            ])),
            ..HttpRequest::default()
        };
        let sent = refuse(&tree, &request).ok();
        let files = sent.as_ref().and_then(|s| match s.body.as_ref() {
            Some(RequestBody::Variants(v)) => v.get(1).and_then(|var| match &var.body {
                Body::File(files) => Some(files),
                _ => None,
            }),
            _ => None,
        });
        assert_eq!(
            files.and_then(|f| f.get(1)).map(|f| f.file_path.as_str()),
            tree.canonical("root/in.bin").as_deref()
        );
        assert_eq!(
            files.and_then(|f| f.first()).map(|f| f.file_path.as_str()),
            Some("../out.bin")
        );
    }

    #[test]
    fn a_request_without_a_file_body_is_unchanged_without_a_base() {
        let request = HttpRequest::default();
        assert_eq!(
            confine(&request, None, Outside::Refuse).ok().as_ref(),
            Some(&request)
        );
    }

    #[test]
    fn no_error_names_a_path() {
        for (error, reason) in [
            (FileRootError::Outside, "outside_root"),
            (FileRootError::Missing, "missing"),
            (FileRootError::NoBase, "no_base"),
        ] {
            let text = error.to_string();
            assert!(!text.contains('/'), "{text}");
            assert_eq!(error.category(), "file_body_outside_root");
            assert_eq!(error.reason(), reason);
        }
    }
}
