//! Error-envelope JSON invocation helper.

use serde_json::Value;

use crate::sandbox::Sandbox;

impl Sandbox {
    /// Runs `facet … --json` and returns the exit code plus parsed stdout (errors
    /// are JSON on stdout, not stderr).
    pub(crate) fn run_error_json(
        &self,
        arguments: &[&str],
    ) -> Result<(u8, Value), Box<dyn std::error::Error>> {
        let output = self.facet().args(arguments).arg("--json").output()?;
        let code = output.status.code().unwrap_or(255);
        let exit_code = u8::try_from(code).unwrap_or(255);
        let value = serde_json::from_slice(&output.stdout).map_err(|error| {
            format!(
                "stdout should be JSON (exit {exit_code}): {error}\nstdout: {}\nstderr: {}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            )
        })?;
        Ok((exit_code, value))
    }
}
