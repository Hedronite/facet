//! Facet command-line binary entry point.

use std::{
    env,
    io::{self, Write},
    process::ExitCode,
};

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("tui") => {
            return ExitCode::from(facet_cli::run_tui(args.get(1..).unwrap_or_default()));
        }
        Some("mcp") => {
            return ExitCode::from(facet_cli::run_mcp(args.get(1..).unwrap_or_default()));
        }
        _ => {}
    }
    let mut stdin = io::stdin().lock();
    let output = facet_cli::run_with_stdin(args, &mut stdin);
    let mut stdout = io::stdout().lock();
    stdout.write_all(&output.stdout).unwrap_or(());
    stdout.flush().unwrap_or(());
    let mut stderr = io::stderr().lock();
    stderr.write_all(output.stderr.as_bytes()).unwrap_or(());
    ExitCode::from(output.exit_code)
}
