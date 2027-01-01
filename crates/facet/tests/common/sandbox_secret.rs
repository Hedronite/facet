//! Secret-workspace fixture helper.

use std::path::PathBuf;

use crate::sandbox::Sandbox;

impl Sandbox {
    /// A bundled collection whose request references a declared secret
    /// (`token`, `secret: true`) in its URL query, a custom header, and its
    /// body, so the mock server sees the hydrated value, nothing but Lattice
    /// can supply it, and every stored text column is exercised by scrubbing.
    pub(crate) fn secret_workspace(&self, server_url: &str) -> std::io::Result<PathBuf> {
        let source = format!(
            "opencollection: 1.0.0\ninfo:\n  name: Secret fixture\nbundled: true\nconfig:\n  environments:\n    - name: local\n      variables:\n        - name: serverUrl\n          value: {server_url}\n        - secret: true\n          name: token\n          type: string\nitems:\n  - info:\n      name: Echo secret\n      type: http\n      seq: 1\n    http:\n      method: POST\n      url: \"{{{{serverUrl}}}}/echo?t={{{{token}}}}\"\n      headers:\n        - name: X-Token\n          value: \"{{{{token}}}}\"\n      body:\n        type: json\n        data: '{{\"token\":\"{{{{token}}}}\"}}'\n"
        );
        let path = self.root().join("workspace.yml");
        std::fs::write(&path, source)?;
        Ok(path)
    }
}
