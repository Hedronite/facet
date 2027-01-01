//! Fallible `facet … --json` invocation helper.

use serde_json::Value;

use crate::sandbox::Sandbox;

impl Sandbox {
    pub(crate) fn run_json(&self, arguments: &[&str]) -> Result<Value, Box<dyn std::error::Error>> {
        let output = self.facet().args(arguments).arg("--json").output()?;
        if !output.status.success() {
            return Err(format!(
                "exit {:?}\nstdout: {}\nstderr: {}",
                output.status.code(),
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            )
            .into());
        }
        if !output.stderr.is_empty() {
            return Err(format!(
                "unexpected stderr: {}",
                String::from_utf8_lossy(&output.stderr)
            )
            .into());
        }
        Ok(serde_json::from_slice(&output.stdout)?)
    }
}
