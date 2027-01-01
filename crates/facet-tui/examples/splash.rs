//! Headless render of the `facet tui` splash (no collection loaded) at
//! 100×30, dumped as a text grid. Pair with `smoke` for the loaded state.
//!
//! Run with:
//!   cargo run -p facet-tui --example splash
//!   cargo run -p facet-tui --example splash -- --appearance porcelain
//!   cargo run -p facet-tui --example splash -- --running --styles
//!
//! `--running` overlays the send-in-flight lattice glyph; `--styles`
//! prints the resolved brand styles so color checks work without a
//! color terminal.

use std::io::{self, Write};
use std::process::ExitCode;

use facet_tui::{App, Appearance, Depth, Styles, Theme};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use unicode_width::UnicodeWidthChar;

#[derive(Clone, Copy)]
struct Options {
    appearance: Appearance,
    running: bool,
    show_styles: bool,
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    let options = match parse_args(std::env::args().skip(1)) {
        Ok(options) => options,
        Err(message) => {
            drop(writeln!(io::stderr(), "splash: {message}"));
            return ExitCode::from(2);
        }
    };
    match run(options).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            drop(writeln!(io::stderr(), "splash: {error}"));
            ExitCode::from(1)
        }
    }
}

fn parse_args(args: impl IntoIterator<Item = String>) -> Result<Options, String> {
    let mut options = Options {
        appearance: Appearance::Dark,
        running: false,
        show_styles: false,
    };
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--appearance" => {
                let value = args
                    .next()
                    .ok_or_else(|| "--appearance graphite|porcelain".to_owned())?;
                options.appearance = Appearance::from_flag(&value)
                    .ok_or_else(|| "unknown appearance (graphite|porcelain)".to_owned())?;
            }
            "--running" => options.running = true,
            "--styles" => options.show_styles = true,
            other => return Err(format!("unexpected argument: {other}")),
        }
    }
    Ok(options)
}

async fn run(options: Options) -> Result<(), Box<dyn std::error::Error>> {
    let theme = Theme::new(options.appearance).with_depth(Depth::Truecolor);
    let mut app = App::load(None).await;
    app.apply_theme(theme);
    if options.running {
        app.preview_running();
    }

    let backend = TestBackend::new(100, 30);
    let mut terminal = Terminal::new(backend)?;
    app.render_to(&mut terminal)?;

    let buffer = terminal.backend().buffer();
    let mut out = io::stdout().lock();
    for y in 0..buffer.area.height {
        writeln!(out, "{}", row_text(buffer, y).trim_end())?;
    }
    if options.show_styles {
        write_styles(&mut out, theme)?;
    }
    Ok(())
}

fn row_text(buffer: &ratatui::buffer::Buffer, y: u16) -> String {
    let mut line = String::new();
    for x in 0..buffer.area.width {
        let symbol = buffer[(x, y)].symbol();
        if symbol.is_empty() {
            line.push(' ');
        } else {
            line.extend(symbol.chars().filter(|ch| ch.width().unwrap_or(0) > 0));
        }
    }
    line
}

fn write_styles(out: &mut impl Write, theme: Theme) -> io::Result<()> {
    let styles = Styles::for_theme(theme);
    writeln!(out, "--- appearance={:?}", theme.appearance())?;
    writeln!(out, "brand        {:?}", styles.brand)?;
    writeln!(out, "brand_bright {:?}", styles.brand_bright)?;
    writeln!(out, "brand_line   {:?}", styles.brand_line)?;
    writeln!(out, "brand_fill   {:?}", styles.brand_fill)?;
    Ok(())
}
