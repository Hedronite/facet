//! Session-scoped `facet` command helper.

use std::process::Command;

use crate::sandbox::Sandbox;

impl Sandbox {
    /// [`Self::facet`] with `FACET_SESSION` set, as a harness would run it.
    pub(crate) fn facet_in_session(&self, session: &str) -> Command {
        let mut command = self.facet();
        command.env("FACET_SESSION", session);
        command
    }
}
