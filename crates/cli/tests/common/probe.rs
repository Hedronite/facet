//! Probe binary command helper.

use std::process::Command;

pub(crate) fn probe() -> Command {
    Command::new(env!("CARGO_BIN_EXE_probe"))
}
