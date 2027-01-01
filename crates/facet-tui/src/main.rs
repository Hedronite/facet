//! Facet TUI binary entrypoint.

use std::{env, fmt, io, path::PathBuf, process::ExitCode};

use facet_tui::{Appearance, run_tui_interactive};

const HELP: &str = "Usage: facet-tui [--appearance graphite|porcelain] [--theme <name|path>] [collection.yml]\n\
\n\
Graphite Honey is the default. Porcelain Honey is the light appearance.\n\
--theme loads a theme file; invalid files fall back to the built-in.\n\
Keys: j/k move · Enter send · i insert · : command · ? help · q quit";

fn main() -> ExitCode {
    let mut err = io::stderr();
    run_cli(env::args().skip(1), &mut err, run_tui_interactive)
}

type Launch = fn(Option<Appearance>, Option<String>, Option<PathBuf>) -> Result<(), String>;

fn run_cli(
    args: impl IntoIterator<Item = String>,
    err: &mut dyn io::Write,
    launch: Launch,
) -> ExitCode {
    let cli = match parse_args(args) {
        Ok(cli) => cli,
        Err(message) => return usage_error(&message, err),
    };
    match launch(cli.appearance, cli.theme, cli.path) {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            report(err, format_args!("facet-tui: {message}"));
            ExitCode::from(1)
        }
    }
}

fn usage_error(message: &str, err: &mut dyn io::Write) -> ExitCode {
    if message == "help" {
        write_help(err);
        return ExitCode::SUCCESS;
    }
    report(err, format_args!("facet-tui: {message}"));
    write_help(err);
    ExitCode::from(2)
}

fn report(err: &mut dyn io::Write, message: fmt::Arguments<'_>) {
    drop(writeln!(err, "{message}"));
}

fn write_help(err: &mut dyn io::Write) {
    report(err, format_args!("{HELP}"));
}

#[derive(Debug, Eq, PartialEq)]
struct Cli {
    appearance: Option<Appearance>,
    theme: Option<String>,
    path: Option<PathBuf>,
}

fn parse_args(args: impl IntoIterator<Item = String>) -> Result<Cli, String> {
    let mut cli = Cli {
        appearance: None,
        theme: None,
        path: None,
    };
    let mut iter = args.into_iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--help" | "-h" => return Err("help".to_string()),
            "--appearance" => {
                let value = iter
                    .next()
                    .ok_or_else(|| "--appearance requires graphite or porcelain".to_string())?;
                cli.appearance = Some(parse_appearance(&value)?);
            }
            "--theme" => {
                let value = iter
                    .next()
                    .ok_or_else(|| "--theme requires a theme name or path".to_string())?;
                cli.theme = Some(value);
            }
            _ => parse_inline_or_path(&mut cli, arg)?,
        }
    }
    Ok(cli)
}

fn parse_inline_or_path(cli: &mut Cli, arg: String) -> Result<(), String> {
    if let Some(value) = arg.strip_prefix("--appearance=") {
        cli.appearance = Some(parse_appearance(value)?);
        return Ok(());
    }
    if let Some(value) = arg.strip_prefix("--theme=") {
        cli.theme = Some(value.to_owned());
        return Ok(());
    }
    if cli.path.is_none() && !arg.starts_with('-') {
        cli.path = Some(PathBuf::from(arg));
        return Ok(());
    }
    Err(format!("unexpected argument: {arg}"))
}

fn parse_appearance(value: &str) -> Result<Appearance, String> {
    Appearance::from_flag(value).ok_or_else(|| format!("unknown appearance '{value}'"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_owned()).collect()
    }

    #[test]
    fn parse_args_accepts_flags_and_positional_path() {
        let cli = parse_args(args(&[
            "--appearance",
            "porcelain",
            "--theme=midnight",
            "collection.yml",
        ]))
        .unwrap();
        assert_eq!(cli.appearance, Some(Appearance::Light));
        assert_eq!(cli.theme.as_deref(), Some("midnight"));
        assert_eq!(cli.path, Some(PathBuf::from("collection.yml")));
        let inline = parse_args(args(&["--appearance=graphite", "--theme", "nord"])).unwrap();
        assert_eq!(inline.appearance, Some(Appearance::Dark));
        assert_eq!(inline.theme.as_deref(), Some("nord"));
    }

    #[test]
    fn parse_args_reports_help_and_invalid_arguments() {
        for value in ["--help", "-h"] {
            assert_eq!(parse_args(args(&[value])), Err("help".to_string()));
        }
        assert_eq!(
            parse_args(args(&["--appearance"])),
            Err("--appearance requires graphite or porcelain".to_string())
        );
        assert_eq!(
            parse_args(args(&["--theme"])),
            Err("--theme requires a theme name or path".to_string())
        );
        assert_eq!(
            parse_args(args(&["--appearance=neon"])),
            Err("unknown appearance 'neon'".to_string())
        );
        assert_eq!(
            parse_args(args(&["--appearance", "neon"])),
            Err("unknown appearance 'neon'".to_string())
        );
        assert_eq!(
            parse_args(args(&["-x"])),
            Err("unexpected argument: -x".to_string())
        );
        assert_eq!(
            parse_args(args(&["one.yml", "two.yml"])),
            Err("unexpected argument: two.yml".to_string())
        );
    }

    #[test]
    fn run_cli_reports_help_errors_and_launch_results() {
        let mut err = Vec::new();
        let code = run_cli(args(&["--help"]), &mut err, |_, _, _| Ok(()));
        assert_eq!(code, ExitCode::SUCCESS);
        assert!(String::from_utf8_lossy(&err).contains("Usage: facet-tui"));
        let mut err = Vec::new();
        let code = run_cli(args(&["--bogus"]), &mut err, |_, _, _| Ok(()));
        assert_eq!(code, ExitCode::from(2));
        assert!(String::from_utf8_lossy(&err).contains("unexpected argument: --bogus"));
        let mut err = Vec::new();
        let code = run_cli(args(&[]), &mut err, |_, _, _| Err("boom".to_string()));
        assert_eq!(code, ExitCode::from(1));
        assert_eq!(String::from_utf8_lossy(&err), "facet-tui: boom\n");
        let mut err = Vec::new();
        let code = run_cli(args(&[]), &mut err, |_, _, _| Ok(()));
        assert_eq!(code, ExitCode::SUCCESS);
        assert!(err.is_empty());
    }

    #[test]
    fn help_and_report_write_full_usage() {
        let mut err = Vec::new();
        write_help(&mut err);
        let help = String::from_utf8_lossy(&err);
        assert!(help.contains("Graphite Honey is the default"));
        assert!(help.contains("Keys: j/k move"));
        let mut err = Vec::new();
        report(&mut err, format_args!("hello {}", 1));
        assert_eq!(String::from_utf8_lossy(&err), "hello 1\n");
    }
}
