//! Headless smoke render for the Probe TUI.
//!
//! Renders the TUI into a virtual 120×32 buffer using `ratatui::backend::TestBackend`,
//! dumps every cell to stdout as a text grid, and prints a one-line summary. The
//! fixture is the bundled Pet Store collection at
//! `tests/fixtures/opencollection/phase1-bundled.yml`.
//!
//! Run with:
//!   cargo run -p facet-tui --example smoke

use std::io::{self, Write};
use std::path::PathBuf;

use facet_tui::{App, Appearance, Depth, Theme};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use unicode_width::UnicodeWidthChar;

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/opencollection/phase1-bundled.yml");
    let mut app = App::load(Some(fixture.as_path())).await;
    // Default to Graphite Honey (the dark flavor) so the smoke render
    // shows the carbon-on-gold selection and accent.
    app.apply_theme(Theme::new(Appearance::Dark).with_depth(Depth::Truecolor));

    let backend = TestBackend::new(120, 32);
    let mut terminal = Terminal::new(backend)?;
    app.render_to(&mut terminal)?;

    let buffer = terminal.backend().buffer().clone();
    let mut out = io::stdout().lock();
    write_buffer(&mut out, &buffer)?;
    writeln!(
        out,
        "--- rendered: {}x{}  appearance={:?}",
        buffer.area.width,
        buffer.area.height,
        app.theme().appearance(),
    )?;
    Ok(())
}

fn write_buffer(out: &mut impl Write, buffer: &Buffer) -> io::Result<()> {
    for y in 0..buffer.area.height {
        let mut line = String::new();
        for x in 0..buffer.area.width {
            let cell = &buffer[(x, y)];
            let symbol = cell.symbol();
            if symbol.is_empty() {
                line.push(' ');
            } else {
                for ch in symbol.chars() {
                    if ch.width().unwrap_or(0) == 0 {
                        continue;
                    }
                    line.push(ch);
                }
            }
        }
        writeln!(out, "{line}")?;
    }
    Ok(())
}
