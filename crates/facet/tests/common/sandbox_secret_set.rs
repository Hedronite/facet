//! Secret env-set piped-value helper.

use std::{io::Write, process::Stdio};

use serde_json::Value;

use crate::sandbox::Sandbox;

impl Sandbox {
    /// `facet env set --secret` with the value piped to `--value-stdin`, the
    /// way a user should store a secret: `--value --secret` warns on stderr.
    pub(crate) fn env_set_secret(
        &self,
        ws: &str,
        environment: &str,
        name: &str,
        value: &str,
    ) -> Result<Value, Box<dyn std::error::Error>> {
        let mut child = self
            .facet()
            .args([
                "env",
                "set",
                ws,
                "--environment",
                environment,
                "--name",
                name,
            ])
            .args(["--value-stdin", "--secret", "--json"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let Some(mut stdin) = child.stdin.take() else {
            return Err("piped stdin missing".into());
        };
        drop(stdin.write_all(value.as_bytes()));
        drop(stdin);
        let output = child.wait_with_output()?;
        if !output.status.success() || !output.stderr.is_empty() {
            return Err(format!(
                "env set --value-stdin: exit {:?}, stderr: {}",
                output.status.code(),
                String::from_utf8_lossy(&output.stderr)
            )
            .into());
        }
        Ok(serde_json::from_slice(&output.stdout)?)
    }
}
