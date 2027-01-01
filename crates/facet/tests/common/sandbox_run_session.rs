//! Fallible session-scoped `facet … --json` invocation helper.

use serde_json::Value;

use crate::sandbox::Sandbox;

impl Sandbox {
    /// Runs `facet … --json` inside a session and returns parsed stdout.
    pub(crate) fn run_json_in_session(
        &self,
        session: &str,
        arguments: &[&str],
    ) -> Result<Value, Box<dyn std::error::Error>> {
        let output = self
            .facet_in_session(session)
            .args(arguments)
            .arg("--json")
            .output()?;
        if !output.status.success() {
            return Err(format!(
                "exit {:?}\nstdout: {}\nstderr: {}",
                output.status.code(),
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            )
            .into());
        }
        Ok(serde_json::from_slice(&output.stdout)?)
    }
}
