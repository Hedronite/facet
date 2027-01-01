//! Phase-5 HTTP fixture workspace helper.

use std::path::PathBuf;

use crate::sandbox::Sandbox;

impl Sandbox {
    /// Writes the phase-5 HTTP fixture with `__SERVER_URL__` replaced.
    pub(crate) fn workspace(&self, server_url: &str) -> std::io::Result<PathBuf> {
        let source = crate::fixture::fixture("phase5-http.yml");
        let source = std::fs::read_to_string(source)?;
        let path = self.root().join("workspace.yml");
        std::fs::write(&path, source.replace("__SERVER_URL__", server_url))?;
        Ok(path)
    }
}
