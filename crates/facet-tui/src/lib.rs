//! Facet's ratatui TUI (`facet tui`).
//!
//! Layout + semantic-token translation of the Porcelain Honey /
//! Graphite Honey palette, preserving historical palette provenance from the
//! retired desktop source onto terminal cells. The TUI is an interface over
//! the shared application and domain crates (CLI parity), not a parallel runtime.

mod app;
mod theme;
pub mod theme_file;
mod tree;
mod ui;

pub use app::{App, TuiError, run_tui_interactive};
pub use theme::{Appearance, Depth, Styles, Theme};
pub use theme_file::{ThemeEntry, ThemeFile, ThemeFileError};
