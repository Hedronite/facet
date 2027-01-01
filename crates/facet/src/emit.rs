//! Best-effort terminal writes, avoiding print macros in library code.

use std::io::{self, Write};

/// Writes `text` to stdout, ignoring write failures (a closed pipe).
pub(crate) fn stdout_text(text: &str) {
    write_best_effort(&mut io::stdout().lock(), text.as_bytes());
}

/// Writes `text` to stderr, ignoring write failures.
pub(crate) fn stderr_text(text: &str) {
    write_best_effort(&mut io::stderr().lock(), text.as_bytes());
}

fn write_best_effort(sink: &mut impl Write, bytes: &[u8]) {
    sink.write_all(bytes).unwrap_or(());
    sink.flush().unwrap_or(());
}
