//! Stdin CLI invocation helper.

use std::io::Write;
use std::process::{Output, Stdio};

use crate::probe_helper::probe;

pub(crate) fn run_with_stdin(arguments: &[&str], stdin: &[u8]) -> std::io::Result<Output> {
    let mut child = probe()
        .args(arguments)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let Some(mut pipe) = child.stdin.take() else {
        return Err(std::io::Error::other("stdin pipe unavailable"));
    };
    pipe.write_all(stdin)?;
    drop(pipe);
    child.wait_with_output()
}
