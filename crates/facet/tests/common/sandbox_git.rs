//! Git and workspace-store mutation helpers.

use crate::sandbox::Sandbox;

impl Sandbox {
    /// Turns the sandbox root into a git repository with one commit holding
    /// `workspace.yml`, returning HEAD's sha. Local only, no remote.
    pub(crate) fn git_init(&self) -> Result<String, Box<dyn std::error::Error>> {
        let git = |args: &[&str]| -> Result<String, Box<dyn std::error::Error>> {
            let output = std::process::Command::new("git")
                .arg("-C")
                .arg(self.root())
                .args(args)
                .output()?;
            if !output.status.success() {
                return Err(
                    format!("git {args:?}: {}", String::from_utf8_lossy(&output.stderr)).into(),
                );
            }
            Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
        };
        git(&["init", "-q"])?;
        git(&[
            "-c",
            "user.name=facet-test",
            "-c",
            "user.email=facet@test",
            "add",
            "workspace.yml",
        ])?;
        git(&[
            "-c",
            "user.name=facet-test",
            "-c",
            "user.email=facet@test",
            "commit",
            "-q",
            "-m",
            "fixture",
        ])?;
        git(&["rev-parse", "HEAD"])
    }

    /// Rewrites `duration_ms` for one run so `diff` output is deterministic.
    pub(crate) fn set_duration_ms(
        &self,
        run_id: &str,
        duration_ms: i64,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let db = std::path::absolute(self.root().join(".facet/lattice.db"))?;
        let conn = rusqlite::Connection::open(&db)?;
        let updated = conn.execute(
            "UPDATE runs SET duration_ms = ?1 WHERE id = ?2",
            rusqlite::params![duration_ms, run_id],
        )?;
        if updated != 1 {
            return Err(format!("set duration for one run: updated {updated}").into());
        }
        Ok(())
    }

    /// Rewrites `started_at` for one run in the workspace store (test helper).
    pub(crate) fn backdate_run(
        &self,
        run_id: &str,
        started_at_ms: i64,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let db = std::path::absolute(self.root().join(".facet/lattice.db"))?;
        if !db.is_file() {
            return Err(format!("missing {}", db.display()).into());
        }
        let conn = rusqlite::Connection::open(&db)?;
        let updated = conn.execute(
            "UPDATE runs SET started_at = ?1 WHERE id = ?2",
            rusqlite::params![started_at_ms, run_id],
        )?;
        if updated != 1 {
            return Err(format!("backdate one run in {}: updated {updated}", db.display()).into());
        }
        Ok(())
    }
}
