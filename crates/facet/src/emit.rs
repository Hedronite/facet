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

#[cfg(test)]
mod tests {
    use std::io::{self, Write};

    use super::*;

    struct FailingSink;

    impl Write for FailingSink {
        fn write(&mut self, _bytes: &[u8]) -> io::Result<usize> {
            Err(io::Error::other("closed pipe"))
        }

        fn flush(&mut self) -> io::Result<()> {
            Err(io::Error::other("closed pipe"))
        }
    }

    #[test]
    fn write_best_effort_writes_and_ignores_failures() {
        let mut sink = Vec::new();
        write_best_effort(&mut sink, b"best-effort\n");
        assert_eq!(sink, b"best-effort\n", "sink receives the text");
        let mut failing = FailingSink;
        write_best_effort(&mut failing, b"ignored");
    }
}
