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

    #[test]
    fn stdout_and_stderr_wrappers_write_text() -> Result<(), String> {
        if std::env::var_os("FACET_EMIT_WRAPPER_CHILD").is_some() {
            stdout_text("emit-stdout-canary\n");
            stderr_text("emit-stderr-canary\n");
            return Ok(());
        }
        let exe = std::env::current_exe().map_err(|error| error.to_string())?;
        let output = std::process::Command::new(exe)
            .args([
                "--exact",
                "emit::tests::stdout_and_stderr_wrappers_write_text",
                "--nocapture",
            ])
            .env("FACET_EMIT_WRAPPER_CHILD", "1")
            .output()
            .map_err(|error| error.to_string())?;
        if !output.status.success() {
            return Err(format!("wrapper child failed: {}", output.status));
        }
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        if !stdout.contains("emit-stdout-canary") {
            return Err(format!("stdout wrapper wrote: {stdout}"));
        }
        if !stderr.contains("emit-stderr-canary") {
            return Err(format!("stderr wrapper wrote: {stderr}"));
        }
        Ok(())
    }
}
