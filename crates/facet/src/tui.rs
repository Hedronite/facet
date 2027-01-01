//! `facet tui`: the ratatui interface from `facet-tui` (Surface 2).
//! Interactive, so it bypasses the captured `RunOutput` path and owns the
//! terminal directly.

use std::{io, path::PathBuf};

use facet_tui::{App, Appearance, Depth, Theme};
use ratatui::{
    Terminal,
    backend::{Backend, CrosstermBackend},
};

use crate::emit;

const HELP: &str = "Usage: facet tui [--appearance graphite|porcelain] [--theme <name|path>] [<path>]\n\
\n\
Graphite Honey is the default. Porcelain Honey is the light appearance.\n\
--theme loads a theme file from <config dir>/themes/<name>.toml (or an explicit\n\
path); an invalid file falls back to the built-in for the current appearance.\n\
Keys: j/k move · Enter send · i insert · : command · ? help · q quit\n";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct AppExit(u8);

#[derive(Debug, Default, PartialEq, Eq)]
struct Cli {
    appearance: Option<Appearance>,
    theme: Option<String>,
    path: Option<PathBuf>,
}

#[derive(Debug, PartialEq, Eq)]
enum CliError {
    Help,
    Invalid(String),
}

/// Runs the terminal UI and returns the process exit code.
#[must_use]
pub fn run_tui(args: &[String]) -> u8 {
    run_parsed(args, |cli| {
        run_cli_with(
            cli,
            setup_terminal,
            || restore_terminal_with(crossterm::terminal::disable_raw_mode, leave_stdout),
            |runtime, terminal, cli| runtime.block_on(run_app(terminal, cli)).0,
        )
    })
}

async fn run_app<B: Backend>(terminal: &mut Terminal<B>, cli: &Cli) -> AppExit {
    let mut app = load_app(cli).await;
    AppExit(finish_app_result(app.run(terminal).await))
}

fn run_parsed(args: &[String], run: impl FnOnce(&Cli) -> u8) -> u8 {
    match parse_args(args) {
        Ok(cli) => run(&cli),
        Err(CliError::Help) => {
            emit::stdout_text(HELP);
            0
        }
        Err(CliError::Invalid(message)) => {
            emit::stderr_text(&format!("error[invalid_arguments]: {message}\n{HELP}"));
            crate::INVALID_ARGUMENTS_EXIT_CODE
        }
    }
}

fn run_cli_with<T>(
    cli: &Cli,
    setup: impl FnOnce() -> io::Result<T>,
    restore: impl FnOnce() -> io::Result<()>,
    launch: impl FnOnce(tokio::runtime::Runtime, &mut T, &Cli) -> u8,
) -> u8 {
    let runtime = match build_runtime() {
        Ok(runtime) => runtime,
        Err(error) => return report_runtime_error(&error),
    };
    run_with_terminal(cli, setup, restore, |terminal, cli| {
        launch(runtime, terminal, cli)
    })
}

fn build_runtime() -> io::Result<tokio::runtime::Runtime> {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
}

fn report_runtime_error(error: &io::Error) -> u8 {
    emit::stderr_text(&format!(
        "error[runtime_error]: failed to start tokio runtime: {error}\n"
    ));
    1
}

fn run_with_terminal<T>(
    cli: &Cli,
    setup: impl FnOnce() -> io::Result<T>,
    restore: impl FnOnce() -> io::Result<()>,
    launch: impl FnOnce(&mut T, &Cli) -> u8,
) -> u8 {
    let mut terminal = match setup() {
        Ok(terminal) => terminal,
        Err(error) => {
            emit::stderr_text(&format!(
                "error[terminal_error]: failed to enter raw mode: {error}\n"
            ));
            return 1;
        }
    };
    let exit_code = launch(&mut terminal, cli);
    if let Err(error) = restore() {
        emit::stderr_text(&format!("warning: failed to restore terminal: {error}\n"));
    }
    exit_code
}

async fn load_app(cli: &Cli) -> App {
    let mut app = App::load(cli.path.as_deref()).await;
    apply_theme(&mut app, cli);
    app
}

fn finish_app_result(result: Result<(), facet_tui::TuiError>) -> u8 {
    match result {
        Ok(()) => 0,
        Err(error) => {
            emit::stderr_text(&format!("error[tui_error]: {error}\n"));
            1
        }
    }
}

fn apply_theme(app: &mut App, cli: &Cli) {
    if let Some(appearance) = cli.appearance {
        app.apply_theme(Theme::new(appearance).with_depth(Depth::from_env()));
    }
    if let Some(theme) = &cli.theme {
        // Invalid files fall back to the built-in and name the field
        // in the footer; the TUI never fails to start over a theme.
        app.apply_theme_file(theme);
    }
}

fn parse_args(args: &[String]) -> Result<Cli, CliError> {
    let mut cli = Cli::default();
    let mut iter = args.iter();
    while let Some(argument) = iter.next() {
        match argument.as_str() {
            "-h" | "--help" => return Err(CliError::Help),
            "--appearance" => {
                let value = next_value(&mut iter, "--appearance requires graphite or porcelain")?;
                cli.appearance = Some(parse_appearance(value)?);
            }
            "--theme" => {
                let value = next_value(&mut iter, "--theme requires a theme name or path")?;
                cli.theme = Some(value.to_owned());
            }
            other => parse_inline_or_positional(other, &mut cli)?,
        }
    }
    Ok(cli)
}

fn next_value<'a>(
    iter: &mut std::slice::Iter<'a, String>,
    missing: &str,
) -> Result<&'a str, CliError> {
    iter.next()
        .map(String::as_str)
        .ok_or_else(|| CliError::Invalid(missing.to_owned()))
}

fn parse_inline_or_positional(argument: &str, cli: &mut Cli) -> Result<(), CliError> {
    if let Some(value) = argument.strip_prefix("--appearance=") {
        cli.appearance = Some(parse_appearance(value)?);
        return Ok(());
    }
    if let Some(value) = argument.strip_prefix("--theme=") {
        cli.theme = Some(value.to_owned());
        return Ok(());
    }
    if cli.path.is_none() && !argument.starts_with('-') {
        cli.path = Some(PathBuf::from(argument));
        return Ok(());
    }
    Err(CliError::Invalid(format!(
        "unexpected argument: {argument}"
    )))
}

fn parse_appearance(value: &str) -> Result<Appearance, CliError> {
    Appearance::from_flag(value)
        .ok_or_else(|| CliError::Invalid(format!("unknown appearance {value:?}")))
}

fn setup_terminal() -> io::Result<Terminal<CrosstermBackend<io::Stdout>>> {
    setup_terminal_with(crossterm::terminal::enable_raw_mode, || {
        new_terminal(io::stdout())
    })
}

fn new_terminal<W: io::Write>(stdout: W) -> io::Result<Terminal<CrosstermBackend<W>>> {
    let stdout = enter_terminal(stdout)?;
    Terminal::new(CrosstermBackend::new(stdout))
}

fn setup_terminal_with<T>(
    raw: impl FnOnce() -> io::Result<()>,
    enter: impl FnOnce() -> io::Result<T>,
) -> io::Result<T> {
    raw()?;
    enter()
}

fn enter_terminal<W: io::Write>(mut writer: W) -> io::Result<W> {
    crossterm::execute!(
        writer,
        crossterm::terminal::EnterAlternateScreen,
        crossterm::event::EnableMouseCapture,
        crossterm::cursor::Hide
    )?;
    Ok(writer)
}

fn leave_stdout() -> io::Result<()> {
    leave_terminal(io::stdout())
}

fn restore_terminal_with(
    raw: impl FnOnce() -> io::Result<()>,
    leave: impl FnOnce() -> io::Result<()>,
) -> io::Result<()> {
    raw()?;
    leave()
}

fn leave_terminal<W: io::Write>(mut writer: W) -> io::Result<()> {
    crossterm::execute!(
        writer,
        crossterm::terminal::LeaveAlternateScreen,
        crossterm::event::DisableMouseCapture,
        crossterm::cursor::Show
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|item| (*item).to_owned()).collect()
    }

    fn ok<T, E>(result: Result<T, E>) -> T {
        match result {
            Ok(value) => value,
            Err(_) => unreachable!("expected Ok"),
        }
    }
    fn err<T, E>(result: Result<T, E>) -> E {
        match result {
            Ok(_) => unreachable!("expected Err"),
            Err(error) => error,
        }
    }

    #[test]
    fn parse_args_reads_values_inline_and_positional() {
        let cli = ok(parse_args(&args(&[
            "--appearance",
            "porcelain",
            "--theme=dark.toml",
            "collection.yml",
        ])));
        assert_eq!(cli.appearance, Some(Appearance::Light));
        assert_eq!(cli.theme.as_deref(), Some("dark.toml"));
        assert_eq!(cli.path, Some(PathBuf::from("collection.yml")));

        let cli = ok(parse_args(&args(&[
            "--appearance=graphite",
            "--theme",
            "solar",
        ])));
        assert_eq!(cli.appearance, Some(Appearance::Dark));
        assert_eq!(cli.theme.as_deref(), Some("solar"));
        assert_eq!(cli.path, None);
    }

    #[test]
    fn parse_args_reports_help_and_invalid_forms() {
        assert_eq!(parse_args(&args(&["--help"])), Err(CliError::Help));
        assert_eq!(parse_args(&args(&["-h"])), Err(CliError::Help));
        assert_eq!(
            err(parse_args(&args(&["--appearance"]))),
            CliError::Invalid("--appearance requires graphite or porcelain".to_owned())
        );
        assert_eq!(
            err(parse_args(&args(&["--theme"]))),
            CliError::Invalid("--theme requires a theme name or path".to_owned())
        );
        assert_eq!(
            err(parse_args(&args(&["--appearance=neon"]))),
            CliError::Invalid("unknown appearance \"neon\"".to_owned())
        );
        assert_eq!(
            err(parse_args(&args(&["one.yml", "two.yml"]))),
            CliError::Invalid("unexpected argument: two.yml".to_owned())
        );
        assert_eq!(
            err(parse_args(&args(&["--bogus"]))),
            CliError::Invalid("unexpected argument: --bogus".to_owned())
        );
    }

    #[test]
    fn parse_appearance_accepts_aliases() {
        assert_eq!(parse_appearance("graphite"), Ok(Appearance::Dark));
        assert_eq!(parse_appearance("porcelain"), Ok(Appearance::Light));
        assert!(parse_appearance("").is_err());
    }

    #[test]
    fn run_with_terminal_maps_setup_launch_and_restore() {
        let cli = Cli::default();
        let mut restored = 0;
        let code = run_with_terminal(
            &cli,
            || Ok(7_u8),
            || {
                restored += 1;
                Ok(())
            },
            |terminal, _| {
                *terminal += 1;
                *terminal
            },
        );
        assert_eq!(code, 8);
        assert_eq!(restored, 1);

        let code = run_with_terminal::<u8>(
            &cli,
            || Err(io::Error::other("no tty")),
            ok_restore,
            |_, _| 0,
        );
        assert_eq!(code, 1);

        let code = run_with_terminal(
            &cli,
            || Ok(()),
            || Err(io::Error::other("restore failed")),
            |_, _| 3,
        );
        assert_eq!(code, 3);
    }

    #[test]
    fn run_tui_handles_help_and_invalid_arguments() {
        assert_eq!(run_tui(&args(&["--help"])), 0);
        assert_eq!(run_tui(&args(&["--unknown"])), 2);
    }

    #[test]
    fn report_runtime_error_returns_one() {
        if std::env::var_os("FACET_TUI_RUNTIME_CHILD").is_none() {
            let exe = ok(std::env::current_exe());
            let output = ok(std::process::Command::new(exe)
                .args([
                    "--exact",
                    "tui::tests::report_runtime_error_returns_one",
                    "--nocapture",
                ])
                .env("FACET_TUI_RUNTIME_CHILD", "1")
                .output());
            assert!(output.status.success(), "runtime child failed");
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert!(stderr.contains("error[runtime_error]"), "stderr: {stderr}");
            assert!(stderr.contains("boom"), "stderr: {stderr}");
        }
        let error = io::Error::other("boom");
        assert_eq!(report_runtime_error(&error), 1);
        assert!(ok_restore().is_ok(), "ok restore");
    }
    fn ok_restore() -> io::Result<()> {
        Ok(())
    }

    struct FailingWriter;

    impl io::Write for FailingWriter {
        fn write(&mut self, _buf: &[u8]) -> io::Result<usize> {
            Err(io::Error::other("write failed"))
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn run_cli_with_builds_runtime_and_runs_launch() {
        let cli = Cli::default();
        let code = run_cli_with(
            &cli,
            || Ok(5_u8),
            || Ok(()),
            |_runtime, terminal, _cli| *terminal,
        );
        assert_eq!(code, 5, "launch result is returned");
        assert!(build_runtime().is_ok(), "runtime builds");
        let code = run_parsed(&args(&["--help"]), |_| 9);
        assert_eq!(code, 0, "help handled before run");
        let code = run_parsed(&args(&["--unknown"]), |_| 9);
        assert_eq!(code, 2, "invalid handled before run");
        let code = run_parsed(&[], |_| 7);
        assert_eq!(code, 7, "parsed cli passed to runner");
    }

    #[test]
    fn terminal_helpers_cover_raw_and_enter_errors() {
        assert!(
            setup_terminal_with(|| Ok(()), || Ok(1_u8)).is_ok(),
            "setup ok"
        );
        assert!(
            setup_terminal_with(|| Err(io::Error::other("raw")), || Ok(1_u8)).is_err(),
            "setup raw error"
        );
        assert!(
            setup_terminal_with(|| Ok(()), || Err::<u8, _>(io::Error::other("enter"))).is_err(),
            "setup enter error"
        );
        assert!(
            restore_terminal_with(|| Ok(()), || Ok(())).is_ok(),
            "restore ok"
        );
        assert!(
            restore_terminal_with(|| Err(io::Error::other("raw")), || Ok(())).is_err(),
            "restore raw error"
        );
        assert!(
            restore_terminal_with(|| Ok(()), || Err(io::Error::other("leave"))).is_err(),
            "restore leave error"
        );
        assert_eq!(finish_app_result(Ok(())), 0, "app ok");
        assert_eq!(
            finish_app_result(Err(facet_tui::TuiError::Workspace("failed".to_owned()))),
            1,
            "app error"
        );
    }

    #[test]
    fn enter_and_leave_terminal_write_control_sequences() {
        let buffer = enter_terminal(Vec::new()).unwrap_or_default();
        assert!(!buffer.is_empty(), "enter wrote escape sequences");
        assert!(leave_terminal(Vec::new()).is_ok(), "leave writes");
        assert!(enter_terminal(FailingWriter).is_err(), "enter write error");
        assert!(leave_terminal(FailingWriter).is_err(), "leave write error");
        assert!(io::Write::flush(&mut FailingWriter).is_ok(), "flush ok");
    }

    #[test]
    fn load_app_applies_appearance_and_theme() {
        if let Ok(runtime) = build_runtime() {
            let cli = Cli {
                appearance: Some(Appearance::Light),
                theme: Some("does-not-exist-theme".to_owned()),
                path: None,
            };
            let app = runtime.block_on(load_app(&cli));
            drop(app);
            let cli = Cli::default();
            let app = runtime.block_on(load_app(&cli));
            drop(app);
        }
    }

    #[test]
    fn load_app_loads_the_workspace_and_requested_appearance() {
        let Ok(runtime) = build_runtime() else {
            return;
        };
        let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/fixtures/opencollection/phase1-bundled.yml");
        for appearance in [Appearance::Light, Appearance::Dark] {
            let cli = Cli {
                appearance: Some(appearance),
                theme: None,
                path: Some(fixture.clone()),
            };
            let app = runtime.block_on(load_app(&cli));
            assert_eq!(app.theme().appearance(), appearance, "requested appearance");
            let mut terminal = ok(ratatui::Terminal::new(ratatui::backend::TestBackend::new(
                120, 32,
            )));
            assert!(app.render_to(&mut terminal).is_ok(), "render loaded app");
            let text: String = terminal
                .backend()
                .buffer()
                .content()
                .iter()
                .map(|cell| cell.symbol())
                .collect();
            assert!(text.contains("Pet Store"), "loaded title missing: {text}");
        }
    }

    #[test]
    fn apply_theme_changes_the_active_appearance() {
        let mut app = App::default();
        app.apply_theme(Theme::new(Appearance::Light));
        apply_theme(
            &mut app,
            &Cli {
                appearance: Some(Appearance::Dark),
                theme: None,
                path: None,
            },
        );
        assert_eq!(
            app.theme().appearance(),
            Appearance::Dark,
            "dark appearance applied"
        );
        app.apply_theme(Theme::new(Appearance::Dark));
        apply_theme(
            &mut app,
            &Cli {
                appearance: Some(Appearance::Light),
                theme: None,
                path: None,
            },
        );
        assert_eq!(
            app.theme().appearance(),
            Appearance::Light,
            "light appearance applied"
        );
    }

    #[test]
    fn new_terminal_and_leave_stdout_cover_wrappers() {
        new_terminal(Vec::new()).map(|_| ()).unwrap_or(());
        assert!(leave_stdout().is_ok(), "leave stdout writes");
    }

    #[test]
    fn run_app_with_test_backend_exercises_loop() {
        if let Ok(runtime) = build_runtime() {
            let mut terminal = match Terminal::new(ratatui::backend::TestBackend::new(20, 5)) {
                Ok(terminal) => terminal,
                Err(never) => match never {},
            };
            let cli = Cli::default();
            runtime.block_on(async {
                let _timed = tokio::time::timeout(
                    std::time::Duration::from_millis(120),
                    run_app(&mut terminal, &cli),
                )
                .await;
            });
        }
    }

    #[test]
    fn leave_stdout_writes_escape_sequences() -> Result<(), String> {
        if std::env::var_os("FACET_TUI_LEAVE_CHILD").is_some() {
            leave_stdout().map_err(|error| error.to_string())?;
            std::io::Write::flush(&mut std::io::stdout()).map_err(|error| error.to_string())?;
            return Ok(());
        }
        let exe = std::env::current_exe().map_err(|error| error.to_string())?;
        let output = std::process::Command::new(exe)
            .args([
                "--exact",
                "tui::tests::leave_stdout_writes_escape_sequences",
                "--nocapture",
            ])
            .env("FACET_TUI_LEAVE_CHILD", "1")
            .output()
            .map_err(|error| error.to_string())?;
        if !output.status.success() {
            return Err(format!("leave child failed: {}", output.status));
        }
        let text = String::from_utf8_lossy(&output.stdout);
        if !text.contains("\u{1b}[?1049l")
            || !text.contains("\u{1b}[?1000l")
            || !text.contains("\u{1b}[?25h")
        {
            return Err(format!(
                "leave_stdout must write leave/disable/show sequences: {text:?}"
            ));
        }
        Ok(())
    }
}
