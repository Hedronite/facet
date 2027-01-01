//! Throwaway workspace directories and an isolated `facet` command.

use std::{path::Path, process::Command};

/// A throwaway workspace: the collection, its `.facet/`, and a private
/// machine store, all under one temporary directory.
pub(crate) struct Sandbox {
    dir: tempfile::TempDir,
}

impl Sandbox {
    pub(crate) fn new() -> std::io::Result<Self> {
        Ok(Self {
            dir: tempfile::tempdir()?,
        })
    }

    pub(crate) fn root(&self) -> &Path {
        self.dir.path()
    }

    /// A `facet` command whose machine store and config live in the sandbox.
    pub(crate) fn facet(&self) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_facet"));
        command
            .env("FACET_DATA_DIR", self.root().join("machine"))
            .env("FACET_CONFIG_DIR", self.root().join("config"))
            .env_remove("FACET_ACTOR")
            .env_remove("FACET_SESSION")
            .env_remove("FACET_NO_RECORD")
            .env_remove("FACET_KUBECONFIG")
            .env_remove("FACET_KUBE_CONTEXT")
            .env_remove("FACET_HEDRON_DB")
            .env_remove("FACET_HEDRON_TOKEN")
            // `gh` and `git` come from FACET_GH / FACET_GIT or a fixed list,
            // never PATH. A missing FACET_GH is refused, so no test reaches a
            // real `gh`; a test that wants one points FACET_GH at a stub.
            .env("FACET_GH", self.root().join("no-gh"))
            .env_remove("FACET_GIT")
            .env_remove("FACET_NO_SUBPROCESS")
            // Encrypted secrets backend: deterministic, no OS keyring prompts.
            .env("FACET_SECRET_KEY", "test-master-key")
            // Session metadata picks these up when present; goldens must not.
            .env_remove("HERDR_WORKSPACE_ID")
            .env_remove("HERDR_TAB_ID")
            .env_remove("HERDR_PANE_ID")
            // Session commands count runs from the workspace store discovered
            // from the current directory.
            .current_dir(self.root());
        command
    }
}
