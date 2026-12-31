//! Probe command-line entry point.

use std::{
    env,
    io::{self, Write},
    process::ExitCode,
};

fn main() -> ExitCode {
    let mut stdin = io::stdin().lock();
    let output = probe_cli::run_with_stdin(env::args().skip(1), &mut stdin);
    if emit(&output.stdout, &output.stderr).is_err() {
        return ExitCode::from(1);
    }
    ExitCode::from(output.exit_code)
}

fn emit(stdout: &str, stderr: &str) -> io::Result<()> {
    let mut out = io::stdout().lock();
    out.write_all(stdout.as_bytes())?;
    let mut err = io::stderr().lock();
    err.write_all(stderr.as_bytes())?;
    Ok(())
}
