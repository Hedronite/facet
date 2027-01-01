//! TUI rendering: title, collection tree, request editor, response
//! pane, and footer status line. All colors come from `Theme`/`Palette`
//! so a single switch on `Appearance` restyles every pane.
//!
//! Layout follows the desktop analog: sidebar on the left; work area on
//! the right splits **vertically** (request over response). Chrome is
//! quiet — pane borders are stone. Accent fill is reserved for the title
//! chip, the tree selection pill, and Send.

use ratatui::Frame;
use ratatui::layout::{Alignment, Constraint, Direction, Layout, Rect};
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, List, ListItem, Paragraph, Wrap};
use unicode_width::UnicodeWidthStr;

use crate::app::{
    App, BodyKind, Focus, Mode, RequestFocus, ResponseTab, ResponseView, RunStatus, Section,
};
use crate::theme::{PaletteToken, Styles, resolve};
use crate::tree::Row;

fn area_at(areas: &[Rect], index: usize) -> Rect {
    areas.get(index).copied().unwrap_or_default()
}

fn to_u16(value: usize) -> u16 {
    u16::try_from(value).unwrap_or(u16::MAX)
}

#[derive(Clone, Copy)]
struct EditState {
    focused: bool,
    insert: bool,
    on_value: bool,
}

#[derive(Clone, Copy)]
enum PaneTitle {
    Focused,
    Idle,
}

impl PaneTitle {
    fn marker(self) -> &'static str {
        match self {
            Self::Focused => "▸ ",
            Self::Idle => "  ",
        }
    }

    fn style(self, styles: Styles) -> Style {
        match self {
            Self::Focused => styles.title_focused,
            Self::Idle => styles.muted,
        }
    }
}

const SIDEBAR_WIDTH: Constraint = Constraint::Length(36);

/// Top-level entry: paint the whole frame for `app`.
pub(crate) fn draw(frame: &mut Frame<'_>, app: &App) {
    let styles = Styles::for_theme(app.theme());
    let area = frame.area();
    frame.render_widget(Block::default().style(styles.base), area);
    let shell = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Min(1),
            Constraint::Length(1),
        ])
        .split(area);
    render_title(frame, area_at(&shell, 0), app, styles);
    render_body(frame, area_at(&shell, 1), app, styles);
    render_footer(frame, area_at(&shell, 2), app, styles);
    let middle = area_at(&shell, 1);
    render_chrome_overlays(frame, middle, app, styles);
    render_data_overlays(frame, middle, app, styles);
}

fn render_chrome_overlays(frame: &mut Frame<'_>, area: Rect, app: &App, styles: Styles) {
    if app.env_dropdown_open() {
        render_env_dropdown(frame, area, app, styles);
    }
    if matches!(app.status(), RunStatus::Running) {
        render_running_overlay(frame, area, styles);
    }
    if app.help_open() {
        render_help_overlay(frame, area, styles);
    }
}

fn render_data_overlays(frame: &mut Frame<'_>, area: Rect, app: &App, styles: Styles) {
    if app.history_grid().is_some() {
        render_history_grid(frame, area, app, styles);
    }
    if app.env_overlay().is_some() {
        render_env_overlay(frame, area, app, styles);
    }
    if let Some((title, lines)) = app.data_overlay() {
        render_data_overlay(frame, area, title, lines, styles);
    }
    if app.open_picker().is_some() {
        render_open_picker(frame, area, app, styles);
    }
    if let Some(path) = app.open_confirm() {
        render_open_confirm(frame, area, path, styles);
    }
}

fn render_title(frame: &mut Frame<'_>, area: Rect, app: &App, styles: Styles) {
    let (title, appearance) = title_text(area, app);
    let line = Line::from(vec![
        Span::styled(title, styles.title),
        Span::styled(format!(" {appearance}"), styles.muted),
    ]);
    frame.render_widget(Paragraph::new(line).style(styles.base), area);
}

fn title_text(area: Rect, app: &App) -> (String, String) {
    let dirty = if app.editor_dirty() { " •" } else { "" };
    let path = app.collection_path_short();
    let collection = app.collection_name();
    let full = full_title(collection, path.as_deref(), dirty);
    let name = name_title(collection, dirty);
    let appearance = title_appearance(app);
    let label_width = appearance.width() + 1;
    let title_width = usize::from(area.width).saturating_sub(label_width);
    let title = if full.width() <= title_width {
        full
    } else {
        name
    };
    (cell(&title, title_width), appearance)
}

fn full_title(collection: Option<&str>, path: Option<&str>, dirty: &str) -> String {
    match (collection, path) {
        (Some(name), Some(path)) => format!(" facet · {name}{dirty} · {path} "),
        (Some(name), None) => format!(" facet · {name}{dirty} "),
        (None, Some(path)) => format!(" facet · {path}{dirty} "),
        (None, None) => format!(" facet{dirty} "),
    }
}

fn name_title(collection: Option<&str>, dirty: &str) -> String {
    match collection {
        Some(name) => format!(" facet · {name}{dirty} "),
        None => format!(" facet{dirty} "),
    }
}

fn title_appearance(app: &App) -> String {
    app.custom_theme_name()
        .map(str::to_string)
        .unwrap_or_else(|| app.theme().appearance().label().to_string())
}

fn render_body(frame: &mut Frame<'_>, area: Rect, app: &App, styles: Styles) {
    let columns = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([SIDEBAR_WIDTH, Constraint::Min(20)])
        .split(area);
    render_sidebar(frame, area_at(&columns, 0), app, styles);
    render_work_area(frame, area_at(&columns, 1), app, styles);
}

fn render_sidebar(frame: &mut Frame<'_>, area: Rect, app: &App, styles: Styles) {
    let focused = app.focus() == Focus::Tree;
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(if focused {
            styles.title_focused
        } else {
            styles.border
        })
        .style(styles.sidebar);
    let inner = block.inner(area);
    app.viewports.tree.set(inner.height);
    frame.render_widget(block, area);
    let title_state = if focused {
        PaneTitle::Focused
    } else {
        PaneTitle::Idle
    };
    render_pane_title(frame, area, " Collection ", title_state, styles);
    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(1), Constraint::Min(1)])
        .split(inner);
    render_search(frame, area_at(&rows, 0), app, styles);
    render_tree(frame, area_at(&rows, 1), app, styles);
}

fn render_search(frame: &mut Frame<'_>, area: Rect, app: &App, styles: Styles) {
    if area.width == 0 {
        return;
    }
    let query = app.search();
    let line = if app.searching() {
        Line::from(vec![
            Span::styled(" /", styles.accent_text),
            Span::styled(query.to_string(), styles.sidebar),
            Span::styled("▌", styles.accent_text),
        ])
    } else if query.is_empty() {
        Line::from(Span::styled(" Search requests…", styles.placeholder))
    } else {
        Line::from(vec![
            Span::styled(" /", styles.muted),
            Span::styled(query.to_string(), styles.sidebar),
        ])
    };
    frame.render_widget(Paragraph::new(line).style(styles.sidebar), area);
}

fn render_work_area(frame: &mut Frame<'_>, area: Rect, app: &App, styles: Styles) {
    let focused = matches!(app.focus(), Focus::Request | Focus::Response);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(if focused {
            styles.title_focused
        } else {
            styles.border
        })
        .style(styles.editor);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let title_state = if focused {
        PaneTitle::Focused
    } else {
        PaneTitle::Idle
    };
    if !app.has_collection() {
        render_pane_title(frame, area, " facet ", title_state, styles);
        render_splash(frame, inner, styles);
        return;
    }
    render_pane_title(frame, area, " Request / Response ", title_state, styles);
    let request_height = if inner.height >= 22 { 12 } else { 8 };
    let split = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(request_height), Constraint::Min(5)])
        .split(inner);
    render_request_pane(frame, area_at(&split, 0), app, styles);
    render_response_pane(frame, area_at(&split, 1), app, styles);
}

/// Release-train codename shown in the footer's first segment.
pub(crate) const CODENAME: &str = "G38";
/// Subtitle under the wordmark on the splash.
pub(crate) const TAGLINE: &str = "local-first api client";

/// Seven-node lattice glyph from the design alpha: a hexagon of six nodes
/// around a center, spokes to every vertex. Nodes take the bright brand
/// color, lines the accent.
const LATTICE_GLYPH: [&str; 11] = [
    "     ●     ",
    "   ╱ │ ╲   ",
    " ●   │   ● ",
    " │╲  │  ╱│ ",
    " │ ╲ │ ╱ │ ",
    " │   ●   │ ",
    " │ ╱ │ ╲ │ ",
    " │╱  │  ╲│ ",
    " ●   │   ● ",
    "   ╲ │ ╱   ",
    "     ●     ",
];

/// Box-drawing wordmark, three rows, honey.
const WORDMARK: [&str; 3] = [
    "┌─  ┌─┐ ┌─  ┌─┐ ─┬─",
    "├─  ├─┤ │   ├─┘  │ ",
    "│   ┴ ┴ └─  └─┘  ┴ ",
];

/// The lattice glyph inside an outer hexagon outline, 14×23. The hexagon
/// is drawn with ASCII `/`, `\`, `-` so the renderer can style it apart
/// from the glyph: edges become `╱ ╲ ─` in `brand_fill` (the one filled
/// brand frame). Glyph chars keep their node/line styles. Concentric
/// with the glyph: every glyph row clears the outline by at least one
/// cell.
const SPLASH_HEXAGON: [&str; 14] = [
    "         /---\\         ",
    "        /  ●  \\        ",
    "       / ╱ │ ╲ \\       ",
    "      /●   │   ●\\      ",
    "     / │╲  │  ╱│ \\     ",
    "    /  │ ╲ │ ╱ │  \\    ",
    "   /   │   ●   │   \\   ",
    "   \\   │ ╱ │ ╲ │   /   ",
    "    \\  │╱  │  ╲│  /    ",
    "     \\ ●   │   ● /     ",
    "      \\  ╲ │ ╱  /      ",
    "       \\   ●   /       ",
    "        \\     /        ",
    "         \\---/         ",
];

/// Splash for `facet tui` without a collection: lattice glyph, wordmark,
/// tagline, and how to open something. Tall and wide enough panes get the
/// glyph inside the outer hexagon outline. Degrades by height: hexagon
/// first, then the bare glyph, then the wordmark, then a single line.
fn render_splash(frame: &mut Frame<'_>, area: Rect, styles: Styles) {
    if area.width < 24 || area.height < 3 {
        let line = Line::from(Span::styled("facet · local-first api client", styles.brand));
        frame.render_widget(
            Paragraph::new(line)
                .alignment(Alignment::Center)
                .style(styles.editor),
            area,
        );
        return;
    }
    let lines = splash_lines(area, styles);
    let height = to_u16(lines.len()).min(area.height);
    let target = centered(area, area.width, height);
    frame.render_widget(
        Paragraph::new(lines)
            .alignment(Alignment::Center)
            .style(styles.editor),
        target,
    );
}

fn splash_lines(area: Rect, styles: Styles) -> Vec<Line<'static>> {
    let wordmark_height = to_u16(WORDMARK.len()) + 5;
    let hexagon_width = SPLASH_HEXAGON
        .first()
        .map_or(0, |row| to_u16(row.chars().count()));
    let show_hexagon = area.height >= to_u16(SPLASH_HEXAGON.len()) + wordmark_height
        && area.width >= hexagon_width + 2;
    let show_glyph = area.height >= to_u16(LATTICE_GLYPH.len()) + wordmark_height;
    let mut lines: Vec<Line<'static>> = Vec::new();
    let art: &[&str] = if show_hexagon {
        &SPLASH_HEXAGON
    } else if show_glyph {
        &LATTICE_GLYPH
    } else {
        &[]
    };
    for row in art {
        lines.push(Line::from(splash_art_spans(row, styles)));
    }
    if !art.is_empty() {
        lines.push(Line::raw(""));
    }
    for row in WORDMARK {
        lines.push(Line::from(Span::styled(row, styles.brand)));
    }
    lines.push(Line::from(Span::styled(TAGLINE, styles.muted)));
    lines.push(Line::raw(""));
    lines.push(Line::from(Span::styled(
        "open a collection · facet tui <path>",
        styles.placeholder,
    )));
    lines
}

/// Styles one row of splash art. ASCII `/ \ -` are stand-ins for the
/// hexagon outline (rendered as `╱ ╲ ─` in the filled brand band); `●`
/// is a lattice node; any other non-space char is a lattice edge.
fn splash_art_spans(row: &str, styles: Styles) -> Vec<Span<'static>> {
    row.chars()
        .map(|ch| match ch {
            '●' => Span::styled(ch.to_string(), styles.brand_bright),
            '/' => Span::styled("╱", styles.brand_fill),
            '\\' => Span::styled("╲", styles.brand_fill),
            '-' => Span::styled("─", styles.brand_fill),
            ' ' => Span::raw(" "),
            _ => Span::styled(ch.to_string(), styles.brand_line),
        })
        .collect()
}

fn render_pane_title(
    frame: &mut Frame<'_>,
    area: Rect,
    label: &str,
    state: PaneTitle,
    styles: Styles,
) {
    let paragraph = Paragraph::new(Line::from(vec![
        Span::raw(state.marker()),
        Span::styled(label, state.style(styles)),
    ]));
    let title_area = Rect {
        x: area.x + 2,
        y: area.y,
        width: area.width.saturating_sub(2),
        height: 1,
    };
    frame.render_widget(paragraph, title_area);
}

fn render_tree(frame: &mut Frame<'_>, area: Rect, app: &App, styles: Styles) {
    if area.height == 0 {
        return;
    }
    let rows = app.rows();
    if rows.is_empty() {
        let empty = if app.has_search() {
            "  no matching requests"
        } else {
            "  Create or open a collection…"
        };
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(empty, styles.muted))).style(styles.sidebar),
            area,
        );
        return;
    }
    let items: Vec<ListItem<'_>> = rows
        .iter()
        .enumerate()
        .map(|(index, row)| row_item(*row, index, app.selection(), app, styles))
        .collect();
    let list = List::new(items)
        .style(styles.sidebar)
        .highlight_style(styles.selected_row)
        .highlight_symbol("  ");
    let mut state = ratatui::widgets::ListState::default();
    state.select(Some(app.selection()));
    frame.render_stateful_widget(list, area, &mut state);
}

fn row_item(row: Row, index: usize, selection: usize, app: &App, styles: Styles) -> ListItem<'_> {
    let selected = index == selection;
    let (depth, prefix, label, name) = row_parts(row, app);
    let indent = "  ".repeat(usize::from(depth));
    let method_cell = method_cell(&label);
    let line = if selected {
        styled_row_line(indent, prefix, method_cell, name, styles.selected_row)
    } else {
        let style = method_style(&label, app, styles);
        styled_row_line(indent, prefix, method_cell, name, style)
    };
    ListItem::new(line)
}

fn row_parts(row: Row, app: &App) -> (u8, &'static str, String, String) {
    match row {
        Row::Folder {
            depth,
            key,
            request_count,
        } => {
            let name = app
                .folder_name(key)
                .unwrap_or_else(|| "<folder>".to_string());
            let prefix = if app.tree_is_collapsed(key) {
                "▸ "
            } else {
                "▾ "
            };
            (
                depth,
                prefix,
                String::new(),
                format!("{name} ({request_count})"),
            )
        }
        Row::Request { depth, key } => {
            let (name, method) = app
                .request_name_and_method(key)
                .unwrap_or_else(|| ("<request>".to_string(), "GET".to_string()));
            (depth, "  ", method_label(&method), name)
        }
    }
}

fn method_cell(label: &str) -> String {
    if label.is_empty() {
        "    ".to_string()
    } else {
        format!("{label:<4}")
    }
}

fn styled_row_line(
    indent: String,
    prefix: &str,
    cell: String,
    name: String,
    style: Style,
) -> Line<'static> {
    Line::from(vec![
        Span::styled(indent, style),
        Span::styled(prefix.to_owned(), style),
        Span::styled(cell, style),
        Span::styled(" ", style),
        Span::styled(name, style),
    ])
}

fn method_style(label: &str, app: &App, styles: Styles) -> Style {
    if label.is_empty() {
        styles.sidebar
    } else {
        let token = method_token(label);
        styles.method.fg(resolve(app.theme(), token))
    }
}

fn method_label(method: &str) -> String {
    const SHORT: [(&str, &str); 5] = [
        ("DELETE", "DEL"),
        ("PATCH", "PAT"),
        ("OPTIONS", "OPT"),
        ("CONNECT", "CON"),
        ("HEAD", "HEAD"),
    ];
    let upper = method.to_ascii_uppercase();
    if let Some((_, label)) = SHORT.iter().find(|(name, _)| *name == upper) {
        return (*label).to_owned();
    }
    if upper.len() <= 4 {
        upper
    } else {
        "HTTP".to_string()
    }
}

fn method_token(label: &str) -> PaletteToken {
    const TOKENS: [(&str, PaletteToken); 5] = [
        ("GET", PaletteToken::MethodGet),
        ("POST", PaletteToken::MethodPost),
        ("PUT", PaletteToken::MethodPut),
        ("PAT", PaletteToken::MethodPatch),
        ("DEL", PaletteToken::MethodDelete),
    ];
    TOKENS
        .iter()
        .find(|(name, _)| *name == label)
        .map_or(PaletteToken::MethodOther, |(_, token)| *token)
}

fn render_request_pane(frame: &mut Frame<'_>, area: Rect, app: &App, styles: Styles) {
    if area.height == 0 {
        return;
    }
    app.viewports.request.set(area.height);
    let show_kinds = app.section() == Section::Body && area.height >= 6;
    let mut constraints = vec![
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Length(1),
    ];
    if show_kinds {
        constraints.push(Constraint::Length(1));
    }
    constraints.push(Constraint::Min(1));
    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints(constraints)
        .split(area);
    render_breadcrumb(frame, area_at(&rows, 0), app, styles);
    render_url_bar(frame, area_at(&rows, 1), app, styles);
    render_section_tabs(frame, area_at(&rows, 2), app, styles);
    if show_kinds {
        render_body_kinds(frame, area_at(&rows, 3), app, styles);
        render_section_editor(frame, area_at(&rows, 4), app, styles);
    } else {
        render_section_editor(frame, area_at(&rows, 3), app, styles);
    }
}

fn render_breadcrumb(frame: &mut Frame<'_>, area: Rect, app: &App, styles: Styles) {
    let text = match app.selected_request() {
        Some((key, _)) => {
            let ancestors = app.ancestor_chain(key);
            if ancestors.is_empty() {
                " Collection".to_string()
            } else {
                format!(" Collection › {ancestors}")
            }
        }
        None => " no request selected".to_string(),
    };
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(text, styles.muted))).style(styles.editor),
        area,
    );
}

fn render_url_bar(frame: &mut Frame<'_>, area: Rect, app: &App, styles: Styles) {
    let send_width = 8;
    let split = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Min(8),
            Constraint::Length(send_width.min(area.width)),
        ])
        .split(area);
    let method = app.method();
    let method_color = app.theme().palette().method(method);
    let url_focused = app.focus() == Focus::Request && app.request_focus() == RequestFocus::Url;
    let insert = app.mode() == Mode::Insert && url_focused;
    let mut url = app.editor().url.clone();
    if insert {
        url.push('▌');
    }
    let url_style = if url_focused {
        styles
            .url
            .add_modifier(ratatui::style::Modifier::UNDERLINED)
    } else {
        styles.url
    };
    let url_line = Line::from(vec![
        Span::styled(format!(" {:<4} ", method), styles.method.fg(method_color)),
        Span::styled("▾ ", styles.muted),
        Span::styled(url, url_style),
    ]);
    frame.render_widget(
        Paragraph::new(url_line).style(styles.editor),
        area_at(&split, 0),
    );
    let send_label = match app.status() {
        RunStatus::Running => " Cancel ",
        _ => "  Send  ",
    };
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(send_label, styles.title))),
        area_at(&split, 1),
    );
}

fn render_section_tabs(frame: &mut Frame<'_>, area: Rect, app: &App, styles: Styles) {
    let env_label = env_tab_label(app);
    let env_width = to_u16(env_label.chars().count());
    let split = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Min(10),
            Constraint::Length(env_width.min(area.width)),
        ])
        .split(area);
    let spans = section_tab_spans(app, styles);
    frame.render_widget(
        Paragraph::new(Line::from(spans)).style(styles.editor),
        area_at(&split, 0),
    );
    let env_style = if app.env_dropdown_open() {
        styles.accent_text
    } else {
        styles.muted
    };
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(env_label, env_style))).style(styles.editor),
        area_at(&split, 1),
    );
}

fn env_tab_label(app: &App) -> String {
    match app.active_environment_name() {
        Some(name) => format!(" {name} ▾ "),
        None => " No env ▾ ".to_string(),
    }
}

fn section_tab_spans(app: &App, styles: Styles) -> Vec<Span<'static>> {
    let editor = app.editor();
    let mut spans = vec![Span::raw(" ")];
    for section in Section::ALL {
        let count = section_tab_count(section, editor);
        let label = if matches!(section, Section::Body | Section::Auth) && count == 0 {
            format!(" {} ", section.label())
        } else {
            format!(" {} {count} ", section.label())
        };
        let style = if app.section() == section {
            styles.stone_pill
        } else {
            styles.muted
        };
        spans.push(Span::styled(label, style));
        spans.push(Span::raw(" "));
    }
    spans
}

fn section_tab_count(section: Section, editor: &crate::app::Editor) -> usize {
    match section {
        Section::Path => editor.path_rows.len(),
        Section::Query => editor.query_rows.len(),
        Section::Headers => editor.header_rows.len(),
        Section::Body => {
            usize::from(editor.body_kind != BodyKind::None || !editor.body_text.is_empty())
        }
        Section::Auth => usize::from(editor.auth_label != "No authentication"),
    }
}

fn render_body_kinds(frame: &mut Frame<'_>, area: Rect, app: &App, styles: Styles) {
    let mut spans = vec![Span::raw(" ")];
    for kind in BodyKind::ALL {
        let label = format!(" {} ", kind.label());
        let selected = app.editor().body_kind == kind;
        let style = if selected {
            styles
                .accent_text
                .add_modifier(ratatui::style::Modifier::UNDERLINED)
        } else {
            styles.muted
        };
        spans.push(Span::styled(label, style));
    }
    frame.render_widget(Paragraph::new(Line::from(spans)).style(styles.editor), area);
}

fn render_section_editor(frame: &mut Frame<'_>, area: Rect, app: &App, styles: Styles) {
    if area.height == 0 {
        return;
    }
    let focused = app.focus() == Focus::Request && app.request_focus() == RequestFocus::Editor;
    let state = EditState {
        focused,
        insert: app.mode() == Mode::Insert && focused,
        on_value: app.kv_on_value(),
    };
    let lines = section_editor_lines(app, state, styles);
    frame.render_widget(
        Paragraph::new(lines)
            .style(styles.editor)
            .wrap(Wrap { trim: false }),
        area,
    );
}

fn section_editor_lines(app: &App, state: EditState, styles: Styles) -> Vec<Line<'static>> {
    match app.section() {
        Section::Path => kv_lines(&app.editor().path_rows, app.kv_index(), state, styles),
        Section::Query => kv_lines(&app.editor().query_rows, app.kv_index(), state, styles),
        Section::Headers => kv_lines(&app.editor().header_rows, app.kv_index(), state, styles),
        Section::Body => body_lines(app, state, styles),
        Section::Auth => vec![Line::from(Span::styled(
            format!("  {}", app.editor().auth_label),
            styles.muted,
        ))],
    }
}

fn kv_lines(
    rows: &[(String, String)],
    index: usize,
    state: EditState,
    styles: Styles,
) -> Vec<Line<'static>> {
    if rows.is_empty() {
        return vec![Line::from(Span::styled(
            "  empty · n add row · i edit",
            styles.placeholder,
        ))];
    }
    rows.iter()
        .enumerate()
        .map(|(row_index, (name, value))| kv_line(row_index, index, (name, value), state, styles))
        .collect()
}

fn kv_line(
    row_index: usize,
    index: usize,
    (name, value): (&String, &String),
    state: EditState,
    styles: Styles,
) -> Line<'static> {
    let active = state.focused && row_index == index;
    let cell = if !active {
        KvFocus::Inactive
    } else if state.on_value {
        KvFocus::Value
    } else {
        KvFocus::Name
    };
    let (name_style, value_style) = kv_styles(cell, styles);
    let (name, value) = kv_cell_text(name, value, state, cell);
    Line::from(vec![
        Span::styled("  ", styles.editor),
        Span::styled(format!("{name:<16}"), name_style),
        Span::styled("  ", styles.editor),
        Span::styled(value, value_style),
    ])
}

#[derive(Clone, Copy)]
enum KvFocus {
    Inactive,
    Name,
    Value,
}

fn kv_styles(cell: KvFocus, styles: Styles) -> (Style, Style) {
    match cell {
        KvFocus::Name => (styles.stone_pill, styles.editor),
        KvFocus::Value => (styles.muted, styles.stone_pill),
        KvFocus::Inactive => (styles.muted, styles.editor),
    }
}

fn kv_cell_text(name: &str, value: &str, state: EditState, cell: KvFocus) -> (String, String) {
    let mut name = name.to_owned();
    let mut value = value.to_owned();
    if state.insert {
        match cell {
            KvFocus::Value => value.push('▌'),
            KvFocus::Name => name.push('▌'),
            KvFocus::Inactive => {}
        }
    }
    (name, value)
}

fn body_lines(app: &App, state: EditState, styles: Styles) -> Vec<Line<'static>> {
    match app.editor().body_kind {
        BodyKind::Form | BodyKind::Multipart | BodyKind::File => {
            vec![Line::from(Span::styled(
                "  this body kind is not editable in the TUI yet",
                styles.placeholder,
            ))]
        }
        BodyKind::None if app.editor().body_text.is_empty() => {
            vec![Line::from(Span::styled(
                "  no body · b cycle kind · i edit",
                styles.placeholder,
            ))]
        }
        _ => body_text_lines(app, state, styles),
    }
}

fn body_text_lines(app: &App, state: EditState, styles: Styles) -> Vec<Line<'static>> {
    let mut text = app.editor().body_text.clone();
    if state.insert {
        text.push('▌');
    }
    if text.is_empty() {
        vec![Line::from(Span::styled("  ", styles.editor))]
    } else {
        text.lines()
            .map(|line| Line::from(Span::styled(format!("  {line}"), styles.editor)))
            .collect()
    }
}

fn render_response_pane(frame: &mut Frame<'_>, area: Rect, app: &App, styles: Styles) {
    if area.height == 0 {
        return;
    }
    app.viewports.response.set(area.height.saturating_sub(2));
    let focused = app.focus() == Focus::Response;
    let header_style = if focused {
        styles.title_focused
    } else {
        styles.muted
    };
    let lines = response_pane_lines(app, styles, header_style);
    frame.render_widget(
        Paragraph::new(lines)
            .style(styles.editor)
            .scroll((app.response_scroll(), 0))
            .wrap(Wrap { trim: false }),
        area,
    );
}

fn response_pane_lines(app: &App, styles: Styles, header_style: Style) -> Vec<Line<'static>> {
    if let Some(response) = app.response() {
        return response_lines(response, app, styles, header_style, app.response_origin());
    }
    match app.status() {
        RunStatus::Running => vec![Line::from(Span::styled(
            "  Sending… / waiting for the server",
            styles.status_running,
        ))],
        RunStatus::Failed(message) => vec![
            Line::from(Span::styled("  error", styles.status_error)),
            Line::from(Span::styled(format!("  {message}"), styles.muted)),
        ],
        _ => vec![Line::from(Span::styled(
            "  Send a request to see its response.",
            styles.muted,
        ))],
    }
}

fn response_lines(
    response: &ResponseView,
    app: &App,
    styles: Styles,
    header_style: Style,
    origin: Option<&str>,
) -> Vec<Line<'static>> {
    let mut lines = response_header_lines(response, app, styles, header_style, origin);
    lines.push(response_tab_line(app, styles));
    lines.push(Line::from(""));
    append_response_body(&mut lines, response, app.response_tab(), styles);
    lines
}

fn response_header_lines(
    response: &ResponseView,
    app: &App,
    styles: Styles,
    header_style: Style,
    origin: Option<&str>,
) -> Vec<Line<'static>> {
    let status_color = app.theme().palette().response_status(response.status);
    let label = origin.unwrap_or("Response");
    vec![
        Line::from(vec![
            Span::styled(format!("  {label}  "), header_style),
            Span::styled(
                format!("{} {}", response.status, response.reason),
                styles.base.fg(status_color),
            ),
            Span::styled(
                format!("  · {} ms", response.duration.as_millis()),
                styles.muted,
            ),
        ]),
        Line::from(Span::styled(format!("  {}", response.url), styles.url)),
    ]
}

fn response_tab_line(app: &App, styles: Styles) -> Line<'static> {
    let mut tabs = vec![Span::raw("  ")];
    for tab in ResponseTab::ALL {
        let style = if app.response_tab() == tab {
            styles.stone_pill
        } else {
            styles.muted
        };
        tabs.push(Span::styled(format!(" {} ", tab.label()), style));
        tabs.push(Span::raw(" "));
    }
    Line::from(tabs)
}

fn append_response_body(
    lines: &mut Vec<Line<'static>>,
    response: &ResponseView,
    tab: ResponseTab,
    styles: Styles,
) {
    match tab {
        ResponseTab::Pretty => push_body_lines(lines, &response.pretty_body(), styles),
        ResponseTab::Raw => push_body_lines(lines, &response.body, styles),
        ResponseTab::Headers => append_headers(lines, &response.headers, styles),
        ResponseTab::Inspect => append_inspect(lines, response, styles),
    }
}

fn append_headers(lines: &mut Vec<Line<'static>>, headers: &[(String, String)], styles: Styles) {
    for (name, value) in headers {
        lines.push(Line::from(vec![
            Span::styled(format!("    {name}: "), styles.muted),
            Span::styled(value.clone(), styles.editor),
        ]));
    }
}

fn append_inspect(lines: &mut Vec<Line<'static>>, response: &ResponseView, styles: Styles) {
    let content_type = response.content_type().unwrap_or("—");
    let rows = [
        ("status", format!("{} {}", response.status, response.reason)),
        ("url", response.url.clone()),
        ("duration", format!("{} ms", response.duration.as_millis())),
        ("body", format!("{} bytes", response.body_len)),
        ("content-type", content_type.to_string()),
        ("headers", response.headers.len().to_string()),
    ];
    for (name, value) in rows {
        lines.push(Line::from(vec![
            Span::styled(format!("    {name}: "), styles.muted),
            Span::styled(value, styles.editor),
        ]));
    }
}

fn push_body_lines(lines: &mut Vec<Line<'static>>, body: &str, styles: Styles) {
    for line in body.lines() {
        lines.push(Line::from(Span::styled(
            format!("    {line}"),
            styles.editor,
        )));
    }
}

/// Footer from the design alpha: `[ G38 │ lattice ready │ hints │ graphite honey ]`.
/// Brackets in honey, separators in stone. Segments drop from the middle
/// outward when the terminal is narrow.
fn render_footer(frame: &mut Frame<'_>, area: Rect, app: &App, styles: Styles) {
    let mode = app.mode();
    let mut segments: Vec<(String, Style)> = vec![
        (CODENAME.to_string(), styles.muted),
        (
            mode.indicator().to_string(),
            footer_mode_style(mode, styles),
        ),
        (footer_status_label(app), footer_status_style(app, styles)),
        (footer_hint(app), styles.muted),
        (footer_appearance(app), styles.muted),
    ];
    let available = usize::from(area.width);
    if footer_width(&segments) > available {
        drop(segments.remove(3));
    }
    if footer_width(&segments) > available {
        drop(segments.remove(0));
    }
    let mut spans = vec![Span::styled("[ ", styles.brand)];
    for (index, (text, style)) in segments.iter().enumerate() {
        if index > 0 {
            spans.push(Span::styled(" │ ", styles.border));
        }
        spans.push(Span::styled(text.clone(), *style));
    }
    let used = footer_width(&segments);
    spans.push(Span::raw(" ".repeat(available.saturating_sub(used))));
    spans.push(Span::styled(" ]", styles.brand));
    frame.render_widget(Paragraph::new(Line::from(spans)).style(styles.base), area);
}

fn footer_status_style(app: &App, styles: Styles) -> Style {
    match app.status() {
        RunStatus::Idle => styles.status_idle,
        RunStatus::Running => styles.status_running,
        RunStatus::Done { status, .. } if (200..=299).contains(status) => styles.status_success,
        RunStatus::Done { status, .. } => {
            let color = app.theme().palette().response_status(*status);
            styles.base.fg(color)
        }
        RunStatus::Failed(_) => styles.status_error,
    }
}

fn footer_status_label(app: &App) -> String {
    match app.status() {
        RunStatus::Idle if app.lattice_ready() => "lattice ready".to_string(),
        RunStatus::Idle => "lattice idle".to_string(),
        RunStatus::Done { status, duration } => {
            let lattice = match app.last_recording() {
                Some(summary) if summary.run_id.is_some() => " · recorded",
                Some(_) => " · unrecorded",
                None => "",
            };
            format!("{} · {} ms{lattice}", status, duration.as_millis())
        }
        other => other.label().to_string(),
    }
}

fn footer_mode_style(mode: Mode, styles: Styles) -> Style {
    match mode {
        Mode::Normal => styles.muted,
        Mode::Insert | Mode::Command => styles.accent_text,
    }
}

fn footer_hint(app: &App) -> String {
    if app.mode() == Mode::Command {
        return format!(":{}", app.command_line());
    }
    if app.mode() == Mode::Insert {
        return "insert · Esc normal · Enter save".to_string();
    }
    if let Some(hint) = modal_hint(app) {
        return hint.to_string();
    }
    if let Some(hint) = input_hint(app) {
        return hint.to_string();
    }
    "j/k · Enter send · i insert · : command · ? help · q quit".to_string()
}

fn modal_hint(app: &App) -> Option<&'static str> {
    if app.help_open() {
        return Some("help · Esc close");
    }
    if app.history_grid().is_some() {
        return Some("history · Enter hydrate · y yank · / filter · Esc close");
    }
    if app.open_confirm().is_some() {
        return Some("unsaved changes · w write+open · y discard · n cancel");
    }
    if app.open_picker().is_some() {
        return Some("open · j/k select · Enter mount · / filter · r refresh · Esc close");
    }
    if app.env_overlay().is_some() {
        return Some("env · a add · e set value · d delete · Esc close");
    }
    if app.data_overlay().is_some() {
        return Some("overlay · Esc close");
    }
    None
}

fn input_hint(app: &App) -> Option<&'static str> {
    if app.searching() {
        return Some("search · Enter apply · Esc clear");
    }
    if app.env_dropdown_open() {
        return Some("env · j/k select · Enter close");
    }
    None
}

fn footer_appearance(app: &App) -> String {
    app.custom_theme_name()
        .map(str::to_string)
        .unwrap_or_else(|| app.theme().appearance().label().to_lowercase())
}

fn footer_width(segments: &[(String, Style)]) -> usize {
    4 + segments.iter().map(|(text, _)| text.width()).sum::<usize>()
        + 3 * segments.len().saturating_sub(1)
}

fn env_dropdown_names(app: &App) -> Vec<String> {
    std::iter::once("No environment".to_string())
        .chain(app.environments().iter().map(|entry| {
            let inherit = entry
                .inherits_from
                .as_deref()
                .map(|parent| format!(" ← {parent}"))
                .unwrap_or_default();
            format!("{}{inherit}  ({})", entry.name, entry.variable_count)
        }))
        .collect()
}

fn render_env_dropdown(frame: &mut Frame<'_>, area: Rect, app: &App, styles: Styles) {
    let names = env_dropdown_names(app);
    let width = names
        .iter()
        .map(|name| to_u16(name.chars().count()))
        .max()
        .unwrap_or(16)
        .saturating_add(4)
        .min(area.width.saturating_sub(2))
        .max(18);
    let height = (to_u16(names.len()) + 2)
        .min(area.height.saturating_sub(2))
        .max(3);
    let overlay = Rect {
        x: area.x + area.width.saturating_sub(width).saturating_sub(2),
        y: area.y.saturating_add(2),
        width,
        height,
    };
    frame.render_widget(Clear, overlay);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(styles.border)
        .style(styles.editor)
        .title(" env ");
    let inner = block.inner(overlay);
    frame.render_widget(block, overlay);
    let selected = app.active_environment().map(|index| index + 1).unwrap_or(0);
    let items: Vec<ListItem<'_>> = names
        .into_iter()
        .enumerate()
        .map(|(index, name)| env_dropdown_item(index, name, selected, styles))
        .collect();
    frame.render_widget(List::new(items).style(styles.editor), inner);
}

fn env_dropdown_item(
    index: usize,
    name: String,
    selected: usize,
    styles: Styles,
) -> ListItem<'static> {
    let active = index == selected;
    let style = if active {
        styles.accent_text
    } else {
        styles.editor
    };
    let prefix = if active { " › " } else { "   " };
    ListItem::new(Line::from(vec![
        Span::styled(prefix, style),
        Span::styled(name, style),
    ]))
}

/// Send-in-flight overlay: the seven-node lattice glyph over a caption.
/// Falls back to the caption-only box when the pane is too small for the
/// glyph.
fn render_running_overlay(frame: &mut Frame<'_>, area: Rect, styles: Styles) {
    let overlay_width = 20u16;
    let overlay_height = to_u16(LATTICE_GLYPH.len()) + 4;
    if area.width < overlay_width || area.height < overlay_height {
        let overlay = centered(area, 30.min(area.width), 3.min(area.height));
        frame.render_widget(Clear, overlay);
        let block = Block::default()
            .borders(Borders::ALL)
            .border_style(styles.border);
        let text =
            Paragraph::new(Span::styled("  Sending request…", styles.status_running)).block(block);
        frame.render_widget(text, overlay);
        return;
    }
    let overlay = centered(area, overlay_width, overlay_height);
    frame.render_widget(Clear, overlay);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(styles.border)
        .style(styles.editor);
    let mut lines: Vec<Line<'static>> = Vec::new();
    for row in LATTICE_GLYPH {
        lines.push(Line::from(splash_art_spans(row, styles)));
    }
    lines.push(Line::raw(""));
    lines.push(Line::from(Span::styled(
        "Sending request…",
        styles.status_running,
    )));
    frame.render_widget(
        Paragraph::new(lines)
            .alignment(Alignment::Center)
            .block(block),
        overlay,
    );
}

const HELP_KEYS: [(&str, &str); 21] = [
    ("j/k · arrows", "move (tree, rows, response scroll)"),
    ("Ctrl-U / Ctrl-D", "half-page up / down (focused pane)"),
    ("gg / G", "first / last row (tree, request, response)"),
    ("Enter", "folder toggle · open · send · :send"),
    ("i / a", "insert (URL or section) · Esc back"),
    ("/", "search · Enter apply · Esc clear"),
    ("e", "environment dropdown · :env <name>"),
    ("[ ]", "section / response tabs"),
    ("h/l · Space", "collapse folder · name/value"),
    ("m / b", "method · body kind"),
    ("n / d", "add / delete a row"),
    ("Ctrl-W h/j/k/l", "focus pane · Ctrl-W w cycles"),
    ("Ctrl-S", "save to disk · :w"),
    (":", "command line (:w :q :send :theme :history :sql)"),
    (
        ":open [path]",
        "mount a collection without quitting · bare opens the picker",
    ),
    (":recent", "recently seen collections · Enter mounts"),
    (
        ":history grid",
        "j/k · Enter hydrate · y yank id · / filter",
    ),
    (
        ":open picker",
        "j/k · Enter mount · / filter · r refresh · Esc close",
    ),
    (
        ":env overlay",
        "metadata only · a add · e set value · d delete",
    ),
    ("?", "this help · :help"),
    ("q", "quit · Esc cancels run/overlay"),
];

/// `?` help overlay: the whole keymap in one stone box. Keys in accent,
/// actions in editor text. This is option A's discoverability device —
/// one overlay, no which-key.
fn render_help_overlay(frame: &mut Frame<'_>, area: Rect, styles: Styles) {
    let width = 68u16.min(area.width);
    let height = (to_u16(HELP_KEYS.len()) + 4).min(area.height);
    let overlay = centered(area, width, height);
    frame.render_widget(Clear, overlay);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(styles.border)
        .style(styles.editor)
        .title(Span::styled(" facet keys ", styles.brand));
    let mut lines = Vec::new();
    for (key, action) in HELP_KEYS {
        lines.push(Line::from(vec![
            Span::styled(format!(" {key:<14}"), styles.accent_text),
            Span::styled(action, styles.editor),
        ]));
    }
    lines.push(Line::raw(""));
    lines.push(Line::from(Span::styled(
        " normal · i inserts · : commands · arrows always work",
        styles.muted,
    )));
    frame.render_widget(Paragraph::new(lines).block(block), overlay);
}

/// Fixed-width cell: exact fits pass through, longer text truncates from
/// the right with `…`, shorter text space-pads.
fn cell(text: &str, width: usize) -> String {
    let text_width = UnicodeWidthStr::width(text);
    if text_width == width {
        return text.to_string();
    }
    let mut out = String::new();
    let mut used = 0;
    if text_width < width {
        out.push_str(text);
        used = text_width;
    } else {
        for ch in text.chars() {
            let ch_width = unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0);
            if used + ch_width > width.saturating_sub(1) {
                break;
            }
            out.push(ch);
            used += ch_width;
        }
        out.push('…');
        used += 1;
    }
    while used < width {
        out.push(' ');
        used += 1;
    }
    out
}

/// `:history` grid (Goal 2): one row per Lattice run, run id visible.
/// Column order is fixed — `STARTED STATUS MS METHOD REQUEST ACTOR ID` —
/// with REQUEST taking the slack. The focused row's full ULID is on the
/// overlay footer so `y` is discoverable.
fn render_history_grid(frame: &mut Frame<'_>, area: Rect, app: &App, styles: Styles) {
    let Some(grid) = app.history_grid() else {
        return;
    };
    let palette = app.theme().palette();
    let visible = grid.visible_indices();
    let overlay = history_overlay_rect(area, grid, visible.len());
    frame.render_widget(Clear, overlay);
    let block = history_block(grid, styles);
    let inner = block.inner(overlay);
    frame.render_widget(block, overlay);
    let lines = history_lines(app, grid, &visible, inner, palette, styles);
    frame.render_widget(Paragraph::new(lines).style(styles.editor), inner);
}

fn history_overlay_rect(area: Rect, grid: &crate::app::HistoryGrid, visible: usize) -> Rect {
    let width = history_overlay_width(area);
    let sparkline_rows = u16::from(!grid.sparkline.is_empty());
    let height = (to_u16(visible.max(1)) + 4 + sparkline_rows)
        .min(area.height.saturating_sub(2))
        .max(5);
    centered(area, width, height)
}

fn history_lines(
    app: &App,
    grid: &crate::app::HistoryGrid,
    visible: &[usize],
    inner: Rect,
    palette: crate::theme::Palette,
    styles: Styles,
) -> Vec<Line<'static>> {
    let sparkline_rows = u16::from(!grid.sparkline.is_empty());
    let request_w = usize::from(inner.width).saturating_sub(HISTORY_FIXED - HISTORY_REQUEST_MIN);
    let body_height = usize::from(inner.height.saturating_sub(2 + sparkline_rows));
    app.viewports.grid.set(to_u16(body_height));
    let offset = if grid.selected >= body_height {
        grid.selected + 1 - body_height
    } else {
        0
    };
    let mut lines = vec![history_header(request_w, styles)];
    if let Some(sparkline) = history_sparkline(grid, inner, styles, palette) {
        lines.push(sparkline);
    }
    append_history_rows(
        &mut lines,
        grid,
        visible,
        &HistoryRowLayout {
            request_w,
            body_height,
            offset,
            palette,
            styles,
        },
    );
    lines.push(Line::from(Span::styled(
        cell(&history_footer(grid), usize::from(inner.width)),
        styles.muted,
    )));
    lines
}

const HISTORY_STARTED_W: usize = 11;
const HISTORY_STATUS_W: usize = 6;
const HISTORY_MS_W: usize = 6;
const HISTORY_METHOD_W: usize = 7;
const HISTORY_ACTOR_W: usize = 12;
const HISTORY_ID_W: usize = 8;
const HISTORY_REQUEST_MIN: usize = 12;
const HISTORY_CHROME: usize = 1 + 6 + 1;
const HISTORY_FIXED: usize = HISTORY_STARTED_W
    + HISTORY_STATUS_W
    + HISTORY_MS_W
    + HISTORY_METHOD_W
    + HISTORY_ACTOR_W
    + HISTORY_ID_W
    + HISTORY_CHROME
    + HISTORY_REQUEST_MIN;

fn history_overlay_width(area: Rect) -> u16 {
    to_u16(HISTORY_FIXED + 12).clamp(64, 110).min(area.width)
}

fn history_title(grid: &crate::app::HistoryGrid) -> String {
    let mut title = " history ".to_string();
    if grid.session_only {
        title = " history · this session ".to_string();
    }
    if !grid.filter.is_empty() {
        title = format!("{}· /{} ", title.trim_end(), grid.filter);
    }
    title
}

fn history_block(grid: &crate::app::HistoryGrid, styles: Styles) -> Block<'static> {
    Block::default()
        .borders(Borders::ALL)
        .border_style(styles.border)
        .style(styles.editor)
        .title(Span::styled(history_title(grid), styles.brand))
}

fn history_header(request_w: usize, styles: Styles) -> Line<'static> {
    Line::from(Span::styled(
        format!(
            " {} {} {} {} {} {} {}",
            cell("STARTED", HISTORY_STARTED_W),
            cell("STATUS", HISTORY_STATUS_W),
            cell("MS", HISTORY_MS_W),
            cell("METHOD", HISTORY_METHOD_W),
            cell("REQUEST", request_w),
            cell("ACTOR", HISTORY_ACTOR_W),
            cell("ID", HISTORY_ID_W),
        ),
        styles.muted,
    ))
}

fn history_sparkline(
    grid: &crate::app::HistoryGrid,
    inner: Rect,
    styles: Styles,
    palette: crate::theme::Palette,
) -> Option<Line<'static>> {
    if grid.sparkline.is_empty() {
        return None;
    }
    let mut spans = vec![Span::raw(" ")];
    for status in &grid.sparkline {
        let color = match status {
            Some(code) => palette.response_status(u16::try_from(*code).unwrap_or(0)),
            None => palette.text_placeholder,
        };
        spans.push(Span::styled("●", styles.base.fg(color)));
    }
    let label = match &grid.sparkline_selector {
        Some(selector) => format!("  last {} · {}", grid.sparkline.len(), selector),
        None => format!("  last {}", grid.sparkline.len()),
    };
    let used = 1 + grid.sparkline.len();
    spans.push(Span::styled(
        cell(&label, usize::from(inner.width).saturating_sub(used)),
        styles.muted,
    ));
    Some(Line::from(spans))
}

struct HistoryRowLayout {
    request_w: usize,
    body_height: usize,
    offset: usize,
    palette: crate::theme::Palette,
    styles: Styles,
}

fn append_history_rows(
    lines: &mut Vec<Line<'static>>,
    grid: &crate::app::HistoryGrid,
    visible: &[usize],
    layout: &HistoryRowLayout,
) {
    if visible.is_empty() {
        let empty = if grid.filter.is_empty() {
            " (no runs)"
        } else {
            " (no runs match the filter)"
        };
        lines.push(Line::from(Span::styled(empty, layout.styles.placeholder)));
    }
    for (row_index, &run_index) in visible
        .iter()
        .enumerate()
        .skip(layout.offset)
        .take(layout.body_height)
    {
        let Some(row) = grid.rows.get(run_index) else {
            continue;
        };
        let selection = if row_index == grid.selected {
            RowSelection::Selected
        } else {
            RowSelection::Plain
        };
        lines.push(history_row_line(
            row,
            selection,
            layout.request_w,
            layout.styles,
            layout.palette,
        ));
    }
}

#[derive(Clone, Copy)]
enum RowSelection {
    Selected,
    Plain,
}

fn history_row_line(
    row: &lattice::RunRow,
    selection: RowSelection,
    request_w: usize,
    styles: Styles,
    palette: crate::theme::Palette,
) -> Line<'static> {
    use crate::app::format_started;
    let status_text = row
        .status
        .map(|code| code.to_string())
        .unwrap_or_else(|| "ERR".to_string());
    let ms = row
        .duration_ms
        .map(|value| format!("{value:>6}"))
        .unwrap_or_else(|| "     -".to_string());
    let id8: String = row.id.chars().take(HISTORY_ID_W).collect();
    let started = cell(&format_started(row.started_at), HISTORY_STARTED_W);
    let cells = HistoryCells {
        started,
        status_text,
        ms,
        id8,
        request_w,
    };
    match selection {
        RowSelection::Selected => Line::from(Span::styled(
            history_selected_text(row, &cells),
            styles.selected_row,
        )),
        RowSelection::Plain => history_plain_line(row, &cells, styles, palette),
    }
}

struct HistoryCells {
    started: String,
    status_text: String,
    ms: String,
    id8: String,
    request_w: usize,
}

fn history_selected_text(row: &lattice::RunRow, cells: &HistoryCells) -> String {
    format!(
        " {} {} {} {} {} {} {}",
        cells.started,
        cell(&cells.status_text, HISTORY_STATUS_W),
        cells.ms,
        cell(&row.method, HISTORY_METHOD_W),
        cell(&row.request_path, cells.request_w),
        cell(&row.actor, HISTORY_ACTOR_W),
        cell(&cells.id8, HISTORY_ID_W),
    )
}

fn history_plain_line(
    row: &lattice::RunRow,
    cells: &HistoryCells,
    styles: Styles,
    palette: crate::theme::Palette,
) -> Line<'static> {
    let status_style = history_status_style(row.status, styles, palette);
    Line::from(vec![
        Span::styled(format!(" {}", cells.started), styles.editor),
        Span::styled(
            format!(" {}", cell(&cells.status_text, HISTORY_STATUS_W)),
            status_style,
        ),
        Span::styled(format!(" {} ", cells.ms), styles.editor),
        Span::styled(cell(&row.method, HISTORY_METHOD_W), styles.editor),
        Span::styled(
            format!(" {}", cell(&row.request_path, cells.request_w)),
            styles.editor,
        ),
        Span::styled(
            format!(" {}", cell(&row.actor, HISTORY_ACTOR_W)),
            styles.editor,
        ),
        Span::styled(format!(" {}", cell(&cells.id8, HISTORY_ID_W)), styles.muted),
    ])
}

fn history_status_style(
    status: Option<i64>,
    styles: Styles,
    palette: crate::theme::Palette,
) -> Style {
    match status {
        Some(code) => {
            let color = palette.response_status(u16::try_from(code).unwrap_or(0));
            styles.base.fg(color)
        }
        None => styles.status_error,
    }
}

fn history_footer(grid: &crate::app::HistoryGrid) -> String {
    if grid.filtering {
        format!(" /{}▌", grid.filter)
    } else if let Some(notice) = &grid.notice {
        format!(" {notice}")
    } else {
        match grid.selected_row() {
            Some(row) => format!(" {} · Enter hydrate · y yank · Esc close", row.id),
            None => " Esc close".to_string(),
        }
    }
}

/// The `:env` overlay (Facet rest 5): environment metadata from the
/// machine store. Values are never rendered — the set form masks secret
/// input, and the list shows environment / name / secret / updated only.
fn render_env_overlay(frame: &mut Frame<'_>, area: Rect, app: &App, styles: Styles) {
    let Some(overlay) = app.env_overlay() else {
        return;
    };
    let fixed = ENV_NAME_W + ENV_KEY_W + ENV_SECRET_W + ENV_UPDATED_W + ENV_CHROME;
    let width = to_u16(fixed + 8).clamp(56, 96).min(area.width);
    let height = (to_u16(overlay.rows.len().max(1)) + 4)
        .min(area.height.saturating_sub(2))
        .max(5);
    let rect = centered(area, width, height);
    frame.render_widget(Clear, rect);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(styles.border)
        .style(styles.editor)
        .title(Span::styled(" env ", styles.brand));
    let inner = block.inner(rect);
    frame.render_widget(block, rect);
    if inner.height < 2 {
        return;
    }
    let body_height = usize::from(inner.height.saturating_sub(2));
    app.viewports.env.set(to_u16(body_height));
    let mut lines = env_overlay_lines(overlay, body_height, styles);
    lines.push(Line::from(Span::styled(
        cell(&env_footer(overlay), usize::from(inner.width)),
        styles.muted,
    )));
    frame.render_widget(Paragraph::new(lines).style(styles.editor), inner);
}

const ENV_NAME_W: usize = 16;
const ENV_KEY_W: usize = 28;
const ENV_SECRET_W: usize = 6;
const ENV_UPDATED_W: usize = 11;
const ENV_CHROME: usize = 1 + 3 + 1;

fn env_overlay_lines(
    overlay: &crate::app::EnvOverlay,
    body_height: usize,
    styles: Styles,
) -> Vec<Line<'static>> {
    let header = Line::from(Span::styled(
        format!(
            " {} {} {} {}",
            cell("ENVIRONMENT", ENV_NAME_W),
            cell("NAME", ENV_KEY_W),
            cell("SECRET", ENV_SECRET_W),
            cell("UPDATED", ENV_UPDATED_W),
        ),
        styles.muted,
    ));
    let offset = if overlay.selected >= body_height {
        overlay.selected + 1 - body_height
    } else {
        0
    };
    let mut lines = vec![header];
    if overlay.rows.is_empty() {
        lines.push(Line::from(Span::styled(
            " (nothing set — `a` adds an entry)",
            styles.placeholder,
        )));
    }
    for (index, row) in overlay
        .rows
        .iter()
        .enumerate()
        .skip(offset)
        .take(body_height)
    {
        let style = if index == overlay.selected {
            styles.selected_row
        } else {
            styles.editor
        };
        lines.push(env_overlay_row_line(row, style));
    }
    lines
}

fn env_overlay_row_line(row: &lattice::EnvironmentRow, style: Style) -> Line<'static> {
    use crate::app::format_started;
    let text = format!(
        " {} {} {} {}",
        cell(&row.name, ENV_NAME_W),
        cell(&row.key, ENV_KEY_W),
        cell(if row.secret { "yes" } else { "no" }, ENV_SECRET_W),
        cell(&format_started(row.updated_at), ENV_UPDATED_W),
    );
    Line::from(Span::styled(text, style))
}

fn env_footer(overlay: &crate::app::EnvOverlay) -> String {
    if let Some(form) = &overlay.form {
        return env_form_footer(form);
    }
    if overlay.confirm_delete {
        return match overlay.rows.get(overlay.selected) {
            Some(row) => format!(" delete {}/{}? y/N", row.name, row.key),
            None => " delete? y/N".to_string(),
        };
    }
    if let Some(notice) = &overlay.notice {
        return format!(" {notice}");
    }
    " j/k move · a add · e set value · d delete · Esc close".to_string()
}

fn env_form_footer(form: &crate::app::EnvForm) -> String {
    let label = env_form_label(form.step);
    let context = env_form_context(form);
    let input = env_form_input(form);
    format!("{context} · {label}: {input}▌")
}

fn env_form_label(step: crate::app::EnvFormStep) -> &'static str {
    use crate::app::EnvFormStep;
    match step {
        EnvFormStep::Environment => "environment",
        EnvFormStep::Name => "name",
        EnvFormStep::Secret => "secret? y/N",
        EnvFormStep::Value => "value",
    }
}

fn env_form_context(form: &crate::app::EnvForm) -> String {
    use crate::app::EnvFormStep;
    match form.step {
        EnvFormStep::Environment => " set".to_string(),
        EnvFormStep::Name => format!(" set {}", form.environment),
        EnvFormStep::Secret | EnvFormStep::Value => {
            format!(" set {}/{}", form.environment, form.name)
        }
    }
}

fn env_form_input(form: &crate::app::EnvForm) -> String {
    if form.step == crate::app::EnvFormStep::Value && form.secret {
        "•".repeat(form.input.chars().count())
    } else {
        form.input.clone()
    }
}

fn render_data_overlay(
    frame: &mut Frame<'_>,
    area: Rect,
    title: &str,
    lines: &[String],
    styles: Styles,
) {
    let longest = lines
        .iter()
        .map(|line| line.chars().count())
        .max()
        .unwrap_or(20)
        .max(title.chars().count());
    let width = to_u16(longest + 4).clamp(40, 80).min(area.width);
    let height = (to_u16(lines.len()) + 2)
        .min(area.height.saturating_sub(2))
        .max(3);
    let overlay = centered(area, width, height);
    frame.render_widget(Clear, overlay);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(styles.border)
        .style(styles.editor)
        .title(Span::styled(title.to_string(), styles.brand));
    let body: Vec<Line<'static>> = lines
        .iter()
        .map(|line| Line::from(Span::styled(format!(" {line}"), styles.editor)))
        .collect();
    frame.render_widget(
        Paragraph::new(body).block(block).wrap(Wrap { trim: false }),
        overlay,
    );
}

/// `:open` / `:recent` collection picker (TUI-01). Recents come from the
/// machine store, nearby rows from a one-level scan of the cwd; the origin
/// column says which, so an operator can tell a remembered workspace from a
/// file that merely sits next to them.
fn render_open_picker(frame: &mut Frame<'_>, area: Rect, app: &App, styles: Styles) {
    let Some(picker) = app.open_picker() else {
        return;
    };
    let visible = picker.visible_indices();
    let width = 72u16.min(area.width);
    let height = (to_u16(visible.len().max(1)) + 4)
        .min(area.height.saturating_sub(2))
        .max(5);
    let rect = centered(area, width, height);
    frame.render_widget(Clear, rect);
    let title = if picker.recents_only {
        " recent collections "
    } else {
        " open collection "
    };
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(styles.border)
        .style(styles.editor)
        .title(Span::styled(title, styles.brand));
    let inner = block.inner(rect);
    frame.render_widget(block, rect);
    if inner.height < 2 {
        return;
    }
    let lines = open_picker_lines(picker, &visible, inner, styles);
    frame.render_widget(Paragraph::new(lines), inner);
}

fn open_picker_lines(
    picker: &crate::app::OpenPicker,
    visible: &[usize],
    inner: Rect,
    styles: Styles,
) -> Vec<Line<'static>> {
    let body_height = usize::from(inner.height.saturating_sub(1));
    let offset = if picker.selected >= body_height {
        picker.selected + 1 - body_height
    } else {
        0
    };
    let mut lines = Vec::new();
    if visible.is_empty() {
        lines.push(Line::from(Span::styled(
            " (nothing to show — `:open <path>` takes a path directly)",
            styles.placeholder,
        )));
    }
    let label_w = usize::from(inner.width).saturating_sub(OPEN_ORIGIN_W + 3);
    for (position, &index) in visible.iter().enumerate().skip(offset).take(body_height) {
        let Some(row) = picker.rows.get(index) else {
            continue;
        };
        let origin = row.origin.label();
        let text = format!(
            " {} {}",
            cell(&row.label, label_w),
            cell(origin, OPEN_ORIGIN_W)
        );
        let style = if position == picker.selected {
            styles.selected_row
        } else {
            styles.editor
        };
        lines.push(Line::from(Span::styled(text, style)));
    }
    lines.push(Line::from(Span::styled(
        open_picker_footer(picker),
        styles.muted,
    )));
    lines
}

const OPEN_ORIGIN_W: usize = 6;

fn open_picker_footer(picker: &crate::app::OpenPicker) -> String {
    if picker.filtering {
        format!(" /{}", picker.filter)
    } else if let Some(notice) = &picker.notice {
        format!(" {notice}")
    } else if picker.filter.is_empty() {
        " j/k move · Enter mount · / filter · r refresh · Esc close".to_string()
    } else {
        format!(" filter /{} · Esc clears", picker.filter)
    }
}

/// Dirty-buffer confirm before a remount (TUI-02). Cancel is the default:
/// no key other than `w` or `y` discards the operator's edit.
fn render_open_confirm(frame: &mut Frame<'_>, area: Rect, path: &std::path::Path, styles: Styles) {
    let target = path.display().to_string();
    let width = 68u16.min(area.width);
    let rect = centered(area, width, 7u16.min(area.height));
    frame.render_widget(Clear, rect);

    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(styles.border)
        .style(styles.editor)
        .title(Span::styled(" unsaved changes ", styles.brand));
    let inner = block.inner(rect);
    frame.render_widget(block, rect);

    let body_w = inner.width as usize;
    let lines = vec![
        Line::from(Span::styled(
            format!(
                " {}",
                cell("This request has unsaved edits.", body_w.saturating_sub(1))
            ),
            styles.editor,
        )),
        Line::from(Span::styled(
            format!(" open {}", cell(&target, body_w.saturating_sub(6))),
            styles.muted,
        )),
        Line::raw(""),
        Line::from(vec![
            Span::styled(" w ", styles.accent_text),
            Span::styled("write and open   ", styles.editor),
            Span::styled("y ", styles.accent_text),
            Span::styled("discard and open   ", styles.editor),
            Span::styled("n ", styles.accent_text),
            Span::styled("stay", styles.editor),
        ]),
    ];
    frame.render_widget(Paragraph::new(lines), inner);
}

fn centered(area: Rect, width: u16, height: u16) -> Rect {
    Rect {
        x: area.x + (area.width.saturating_sub(width)) / 2,
        y: area.y + (area.height.saturating_sub(height)) / 2,
        width,
        height,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::{Appearance, Depth, Theme};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use std::{fs, path::PathBuf};

    fn fixture() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/fixtures/opencollection/phase1-bundled.yml")
    }

    fn dump(buffer: &ratatui::buffer::Buffer) -> String {
        let mut out = String::new();
        for y in 0..buffer.area.height {
            for x in 0..buffer.area.width {
                out.push_str(buffer[(x, y)].symbol());
            }
            out.push('\n');
        }
        out
    }

    #[tokio::test]
    async fn graphite_render_includes_ship_chrome() {
        let mut app = App::load(Some(&fixture())).await;
        app.apply_theme(Theme::new(Appearance::Dark).with_depth(Depth::Truecolor));
        let backend = TestBackend::new(120, 32);
        let mut terminal = Terminal::new(backend).unwrap();
        app.render_to(&mut terminal).unwrap();
        let text = dump(terminal.backend().buffer());

        assert!(text.contains("Search requests"), "search row: {text}");
        assert!(text.contains("Path"), "section tabs: {text}");
        assert!(text.contains("Query"), "{text}");
        assert!(text.contains("Headers"), "{text}");
        assert!(text.contains("Body"), "{text}");
        assert!(text.contains("Auth"), "{text}");
        assert!(text.contains("Send"), "{text}");
        assert!(text.contains("No env"), "{text}");
        assert!(text.contains("Graphite Honey"), "{text}");
        assert!(
            !text.contains('╔') && !text.contains('╗'),
            "no double-line boxes"
        );
        assert!(
            text.contains("List pets") || text.contains("Pets"),
            "{text}"
        );
    }

    #[tokio::test]
    async fn open_picker_renders_rows_and_hints() {
        let mut app = App::load(Some(&fixture())).await;
        app.apply_theme(Theme::new(Appearance::Dark).with_depth(Depth::Truecolor));
        app.command_for_test("open");
        app.execute_command_for_test().await;

        let backend = TestBackend::new(120, 32);
        let mut terminal = Terminal::new(backend).unwrap();
        app.render_to(&mut terminal).unwrap();
        let text = dump(terminal.backend().buffer());

        assert!(text.contains("open collection"), "picker title: {text}");
        assert!(text.contains("Enter mount"), "picker hints: {text}");
        assert!(text.contains("Esc close"), "picker hints: {text}");
    }

    #[tokio::test]
    async fn dirty_confirm_renders_its_three_choices() {
        let mut app = App::load(Some(&fixture())).await;
        app.apply_theme(Theme::new(Appearance::Dark).with_depth(Depth::Truecolor));
        app.mark_dirty_for_test();
        app.command_for_test("open /somewhere/else.yml");
        app.execute_command_for_test().await;

        let backend = TestBackend::new(120, 32);
        let mut terminal = Terminal::new(backend).unwrap();
        app.render_to(&mut terminal).unwrap();
        let text = dump(terminal.backend().buffer());

        assert!(text.contains("unsaved changes"), "confirm title: {text}");
        assert!(text.contains("write and open"), "{text}");
        assert!(text.contains("discard and open"), "{text}");
        assert!(text.contains("stay"), "{text}");
    }

    #[tokio::test]
    async fn title_bar_shows_the_collection_path() {
        let app = App::load(Some(&fixture())).await;
        let backend = TestBackend::new(300, 32);
        let mut terminal = Terminal::new(backend).unwrap();
        app.render_to(&mut terminal).unwrap();
        let text = dump(terminal.backend().buffer());

        assert!(text.contains("Pet Store"), "name still shown: {text}");
        assert!(
            text.contains("phase1-bundled.yml"),
            "chrome shows the collection path (TUI-03): {text}"
        );
    }

    #[tokio::test]
    async fn help_lists_open_and_recent() {
        let mut app = App::load(Some(&fixture())).await;
        app.open_help_for_test();
        let backend = TestBackend::new(120, 40);
        let mut terminal = Terminal::new(backend).unwrap();
        app.render_to(&mut terminal).unwrap();
        let text = dump(terminal.backend().buffer());

        assert!(text.contains(":open"), "help lists :open: {text}");
        assert!(text.contains(":recent"), "help lists :recent: {text}");
    }

    #[tokio::test]
    async fn response_pane_shows_tab_row_and_pretty_json() {
        use crate::app::{ResponseView, RunResult};
        use std::time::Duration;

        let mut app = App::load(Some(&fixture())).await;
        app.apply_theme(Theme::new(Appearance::Dark).with_depth(Depth::Truecolor));
        app.apply_run_result(RunResult::Ok(ResponseView {
            status: 200,
            reason: "OK".to_string(),
            url: "https://example.com/pets".to_string(),
            duration: Duration::from_millis(42),
            headers: vec![("Content-Type".to_string(), "application/json".to_string())],
            body: "{\"id\":1}".to_string(),
            body_len: 8,
        }));
        let backend = TestBackend::new(120, 32);
        let mut terminal = Terminal::new(backend).unwrap();
        app.render_to(&mut terminal).unwrap();
        let text = dump(terminal.backend().buffer());

        assert!(text.contains("200 OK"), "status line: {text}");
        assert!(text.contains("Pretty"), "tab row: {text}");
        assert!(text.contains("Raw"), "{text}");
        assert!(text.contains("Headers"), "{text}");
        assert!(text.contains("Inspect"), "{text}");
        // Pretty tab is the default: JSON is indented, not one line.
        assert!(text.contains("\"id\": 1"), "pretty body: {text}");
    }

    #[tokio::test]
    async fn porcelain_render_uses_light_label() {
        let mut app = App::load(Some(&fixture())).await;
        app.apply_theme(Theme::new(Appearance::Light).with_depth(Depth::Truecolor));
        let backend = TestBackend::new(120, 24);
        let mut terminal = Terminal::new(backend).unwrap();
        app.render_to(&mut terminal).unwrap();
        let text = dump(terminal.backend().buffer());
        assert!(text.contains("Porcelain Honey"), "{text}");
        assert!(text.contains("Send"), "{text}");
    }

    #[tokio::test]
    async fn splash_renders_when_no_collection_is_loaded() {
        let mut app = App::load(None).await;
        app.apply_theme(Theme::new(Appearance::Dark).with_depth(Depth::Truecolor));
        let backend = TestBackend::new(100, 30);
        let mut terminal = Terminal::new(backend).unwrap();
        app.render_to(&mut terminal).unwrap();
        let text = dump(terminal.backend().buffer());

        assert!(text.contains("local-first api client"), "tagline: {text}");
        assert!(text.contains("┌─┐ ┌─  ┌─┐ ─┬─"), "wordmark: {text}");
        assert_eq!(text.matches('●').count(), 7, "seven lattice nodes: {text}");
        assert!(text.contains("facet tui <path>"), "open hint: {text}");
        assert!(!text.contains("Request / Response"), "{text}");
    }

    #[tokio::test]
    async fn splash_wraps_the_glyph_in_the_hexagon_when_tall() {
        let mut app = App::load(None).await;
        app.apply_theme(Theme::new(Appearance::Dark).with_depth(Depth::Truecolor));
        let backend = TestBackend::new(100, 30);
        let mut terminal = Terminal::new(backend).unwrap();
        app.render_to(&mut terminal).unwrap();
        let text = dump(terminal.backend().buffer());

        assert!(text.contains("╱───╲"), "hexagon top edge: {text}");
        assert!(text.contains("╲───╱"), "hexagon bottom edge: {text}");
        assert_eq!(
            text.matches('●').count(),
            7,
            "outline adds no nodes: {text}"
        );
        assert!(text.contains("local-first api client"), "{text}");
    }

    #[tokio::test]
    async fn porcelain_splash_renders_the_hexagon() {
        let mut app = App::load(None).await;
        app.apply_theme(Theme::new(Appearance::Light).with_depth(Depth::Truecolor));
        let backend = TestBackend::new(100, 30);
        let mut terminal = Terminal::new(backend).unwrap();
        app.render_to(&mut terminal).unwrap();
        let text = dump(terminal.backend().buffer());

        assert!(text.contains("Porcelain Honey"), "{text}");
        assert!(text.contains("╱───╲"), "hexagon in porcelain: {text}");
        assert!(text.contains("local-first api client"), "{text}");
    }

    #[tokio::test]
    async fn running_overlay_shows_the_lattice_glyph() {
        let mut app = App::load(Some(&fixture())).await;
        app.apply_theme(Theme::new(Appearance::Dark).with_depth(Depth::Truecolor));
        app.preview_running();
        let backend = TestBackend::new(120, 32);
        let mut terminal = Terminal::new(backend).unwrap();
        app.render_to(&mut terminal).unwrap();
        let text = dump(terminal.backend().buffer());

        assert!(text.contains("Sending request…"), "caption: {text}");
        assert_eq!(
            text.matches('●').count(),
            7,
            "overlay glyph has seven nodes: {text}"
        );
    }

    #[tokio::test]
    async fn footer_is_the_bracketed_status_bar() {
        let mut app = App::load(Some(&fixture())).await;
        app.apply_theme(Theme::new(Appearance::Dark).with_depth(Depth::Truecolor));
        let backend = TestBackend::new(120, 32);
        let mut terminal = Terminal::new(backend).unwrap();
        app.render_to(&mut terminal).unwrap();
        let text = dump(terminal.backend().buffer());
        let footer = text.lines().last().unwrap();

        assert!(footer.starts_with("[ G38 │ "), "{footer}");
        assert!(
            footer.contains("lattice idle"),
            "no store beside the fixture: {footer}"
        );
        assert!(footer.contains("│ graphite honey"), "{footer}");
        assert!(footer.trim_end().ends_with(']'), "{footer}");
        assert!(
            footer.contains("q quit"),
            "hints fit at 120 columns: {footer}"
        );
    }

    #[tokio::test]
    async fn footer_shows_the_mode_indicator() {
        let mut app = App::load(Some(&fixture())).await;
        app.apply_theme(Theme::new(Appearance::Dark).with_depth(Depth::Truecolor));
        let backend = TestBackend::new(120, 32);
        let mut terminal = Terminal::new(backend).unwrap();
        app.render_to(&mut terminal).unwrap();
        let text = dump(terminal.backend().buffer());
        let footer = text.lines().last().unwrap();

        assert!(footer.starts_with("[ G38 │ NOR │ "), "{footer}");
        assert!(
            footer.contains("? help"),
            "normal hints mention help: {footer}"
        );
    }

    #[tokio::test]
    async fn help_overlay_lists_the_keymap() {
        let mut app = App::load(Some(&fixture())).await;
        app.apply_theme(Theme::new(Appearance::Dark).with_depth(Depth::Truecolor));
        app.preview_help();
        let backend = TestBackend::new(120, 32);
        let mut terminal = Terminal::new(backend).unwrap();
        app.render_to(&mut terminal).unwrap();
        let text = dump(terminal.backend().buffer());

        assert!(text.contains("facet keys"), "title: {text}");
        assert!(text.contains("command line"), ": row: {text}");
        assert!(text.contains(":history"), "history verb: {text}");
        assert!(text.contains("gg / G"), "gg/G: {text}");
        assert!(
            text.contains("arrows always work"),
            "flat fallback note: {text}"
        );
    }

    fn history_row() -> lattice::RunRow {
        lattice::RunRow {
            id: "01ARZ3NDEKTSV4RRFFQ69G5FAV".to_string(),
            started_at: 1_757_250_000_123,
            duration_ms: Some(12),
            request_path: "Pets/List pets".to_string(),
            request_hash: "9f86d081".to_string(),
            environment: None,
            method: "GET".to_string(),
            url: "https://example.com/pets".to_string(),
            status: Some(200),
            error: None,
            req_headers: None,
            res_headers: None,
            req_body: lattice::BodyRef::default(),
            res_body: lattice::BodyRef::default(),
            res_content_type: None,
            session_id: None,
            actor: "claude.halo-fullstack".to_string(),
            tags: None,
            replayed_from: None,
            var_names: None,
        }
    }

    #[tokio::test]
    async fn history_grid_renders_rows_with_run_ids() {
        let mut app = App::load(Some(&fixture())).await;
        app.apply_theme(Theme::new(Appearance::Dark).with_depth(Depth::Truecolor));
        app.preview_history_grid(vec![history_row()]);
        app.preview_sparkline(vec![Some(200), Some(200), Some(500), None]);
        let backend = TestBackend::new(120, 32);
        let mut terminal = Terminal::new(backend).unwrap();
        app.render_to(&mut terminal).unwrap();
        let text = dump(terminal.backend().buffer());
        assert!(text.contains("history"), "title: {text}");
        assert!(text.contains("STARTED"), "header: {text}");
        assert!(text.contains("STATUS"), "{text}");
        assert!(text.contains("Pets/List pets"), "{text}");
        // The grid shows the id fragment in-row and the full ULID on the
        // overlay footer so `y` is discoverable.
        assert!(text.contains("01ARZ3ND"), "id fragment: {text}");
        assert!(
            text.contains("01ARZ3NDEKTSV4RRFFQ69G5FAV · Enter hydrate"),
            "footer id: {text}"
        );
        assert!(
            text.contains("history · Enter hydrate · y yank"),
            "footer hints: {text}"
        );
        // Sparkline: four nodes for four runs, labeled with the selector.
        assert!(text.contains("●●●●"), "sparkline nodes: {text}");
        assert!(
            text.contains("last 4 · Pets/List pets"),
            "sparkline label: {text}"
        );
    }

    #[tokio::test]
    async fn footer_drops_hints_before_codename_when_narrow() {
        let mut app = App::load(Some(&fixture())).await;
        app.apply_theme(Theme::new(Appearance::Dark).with_depth(Depth::Truecolor));
        let backend = TestBackend::new(60, 20);
        let mut terminal = Terminal::new(backend).unwrap();
        app.render_to(&mut terminal).unwrap();
        let text = dump(terminal.backend().buffer());
        let footer = text.lines().last().unwrap();

        assert!(footer.starts_with("[ G38 │ "), "{footer}");
        assert!(!footer.contains("q quit"), "hints dropped: {footer}");
        assert!(footer.contains("graphite honey"), "{footer}");
    }

    #[tokio::test]
    async fn footer_marks_a_recorded_send() {
        use crate::app::{RecordSummary, ResponseView, RunResult};
        use std::time::Duration;
        let mut app = App::load(Some(&fixture())).await;
        app.apply_theme(Theme::new(Appearance::Dark).with_depth(Depth::Truecolor));
        app.apply_run_result(RunResult::Ok(ResponseView {
            status: 200,
            reason: "OK".to_string(),
            url: "http://127.0.0.1/".to_string(),
            duration: Duration::from_millis(12),
            headers: Vec::new(),
            body: "{}".to_string(),
            body_len: 2,
        }));
        app.preview_recording(Some(RecordSummary {
            run_id: Some("01ARZ3NDEKTSV4RRFFQ69G5FAV".to_string()),
            note: "recorded".to_string(),
        }));
        let backend = TestBackend::new(120, 32);
        let mut terminal = Terminal::new(backend).unwrap();
        app.render_to(&mut terminal).unwrap();
        let text = dump(terminal.backend().buffer());
        let footer = text.lines().last().unwrap();
        assert!(footer.contains("200 · 12 ms · recorded"), "{footer}");

        app.preview_recording(Some(RecordSummary {
            run_id: None,
            note: "unrecorded: boom".to_string(),
        }));
        app.render_to(&mut terminal).unwrap();
        let text = dump(terminal.backend().buffer());
        assert!(
            text.lines().last().unwrap().contains("· unrecorded"),
            "{text}"
        );
    }

    #[tokio::test]
    async fn env_overlay_lists_metadata_and_masks_secret_input() {
        let mut app = App::load(Some(&fixture())).await;
        app.apply_theme(Theme::new(Appearance::Dark).with_depth(Depth::Truecolor));
        app.preview_env_overlay(vec![
            lattice::EnvironmentRow {
                name: "local".to_string(),
                key: "token".to_string(),
                secret: true,
                updated_at: 0,
            },
            lattice::EnvironmentRow {
                name: "local".to_string(),
                key: "host".to_string(),
                secret: false,
                updated_at: 0,
            },
        ]);
        // Mid-form on a secret value: the footer masks the input.
        app.preview_env_form("hunter2");
        let backend = TestBackend::new(120, 32);
        let mut terminal = Terminal::new(backend).unwrap();
        app.render_to(&mut terminal).unwrap();
        let text = dump(terminal.backend().buffer());

        assert!(text.contains(" env "), "title: {text}");
        assert!(text.contains("ENVIRONMENT"), "header: {text}");
        assert!(text.contains("token"), "name column: {text}");
        assert!(text.contains("yes"), "secret column: {text}");
        assert!(
            text.contains("set local/token · value: ••••••"),
            "masked value prompt: {text}"
        );
        assert!(
            !text.contains("hunter2"),
            "secret value must never render: {text}"
        );
    }

    #[tokio::test]
    async fn long_collection_path_keeps_full_theme_label() {
        let root = tempfile::tempdir().unwrap();
        let nested = root.path().join("a".repeat(180));
        fs::create_dir_all(&nested).unwrap();
        let collection = nested.join("collection.yml");
        fs::copy(fixture(), &collection).unwrap();
        let app = App::load(Some(&collection)).await;
        let mut terminal = Terminal::new(TestBackend::new(120, 32)).unwrap();
        app.render_to(&mut terminal).unwrap();
        assert!(dump(terminal.backend().buffer()).contains("Graphite Honey"));
    }
    fn empty_picker() -> crate::app::OpenPicker {
        crate::app::OpenPicker {
            rows: Vec::new(),
            selected: 0,
            filter: String::new(),
            filtering: false,
            g_pending: false,
            notice: None,
            recents_only: false,
        }
    }

    #[test]
    fn title_helpers_cover_every_combination() {
        assert_eq!(full_title(None, None, ""), " facet ");
        assert_eq!(full_title(None, Some("p.yml"), " •"), " facet · p.yml • ");
        assert_eq!(full_title(Some("Name"), None, ""), " facet · Name ");
        assert_eq!(
            full_title(Some("Name"), Some("p.yml"), ""),
            " facet · Name · p.yml "
        );
        assert_eq!(name_title(Some("Name"), ""), " facet · Name ");
        assert_eq!(name_title(None, " •"), " facet • ");
    }

    #[test]
    fn method_labels_tokens_and_cells_cover_all_arms() {
        assert_eq!(method_label("GET"), "GET");
        assert_eq!(method_label("delete"), "DEL");
        assert_eq!(method_label("PATCH"), "PAT");
        assert_eq!(method_label("OPTIONS"), "OPT");
        assert_eq!(method_label("CONNECT"), "CON");
        assert_eq!(method_label("HEAD"), "HEAD");
        assert_eq!(method_label("UNKNOWNLY"), "HTTP");
        for (label, token) in [
            ("GET", PaletteToken::MethodGet),
            ("POST", PaletteToken::MethodPost),
            ("PUT", PaletteToken::MethodPut),
            ("PAT", PaletteToken::MethodPatch),
            ("DEL", PaletteToken::MethodDelete),
            ("OTHER", PaletteToken::MethodOther),
        ] {
            assert_eq!(method_token(label), token);
        }
        assert_eq!(cell("abc", 3), "abc");
        assert_eq!(cell("ab", 4), "ab  ");
        assert!(cell("abcdef", 4).ends_with('…'));
        assert!(cell("abcdef", 0).contains('…'));
    }

    #[test]
    fn splash_lines_cover_glyph_only_and_no_art_heights() {
        let styles = Styles::for_theme(Theme::new(Appearance::Dark));
        let glyph = splash_lines(Rect::new(0, 0, 100, 20), styles);
        assert!(glyph.len() > 3);
        let bare = splash_lines(Rect::new(0, 0, 100, 4), styles);
        assert!(!bare.is_empty());
    }

    #[test]
    fn footer_and_overlay_footer_helpers_cover_branches() {
        let styles = Styles::for_theme(Theme::new(Appearance::Dark));
        let palette = Theme::new(Appearance::Dark).palette();
        assert_eq!(
            history_status_style(Some(200), styles, palette).fg,
            styles.base.fg(palette.response_success).fg
        );
        assert_eq!(
            history_status_style(None, styles, palette).fg,
            styles.status_error.fg
        );
        let picker = empty_picker();
        assert!(open_picker_footer(&picker).contains("j/k move"));
        let mut filtered = empty_picker();
        filtered.filter = "pet".to_string();
        assert!(open_picker_footer(&filtered).contains("filter /pet"));
        let mut notice = empty_picker();
        notice.notice = Some("oops".to_string());
        assert_eq!(open_picker_footer(&notice), " oops");
        let mut filtering = empty_picker();
        filtering.filtering = true;
        filtering.filter = "a".to_string();
        assert_eq!(open_picker_footer(&filtering), " /a");
    }

    #[tokio::test]
    async fn tiny_rects_and_missing_overlays_return_cleanly() {
        let app = App::load(None).await;
        let styles = Styles::for_theme(Theme::new(Appearance::Dark));
        let mut terminal = Terminal::new(TestBackend::new(10, 10)).unwrap();
        terminal
            .draw(|frame| {
                let zero = Rect::new(0, 0, 0, 0);
                render_search(frame, zero, &app, styles);
                render_tree(frame, zero, &app, styles);
                render_request_pane(frame, zero, &app, styles);
                render_section_editor(frame, zero, &app, styles);
                render_response_pane(frame, zero, &app, styles);
                render_history_grid(frame, Rect::new(0, 0, 30, 20), &app, styles);
                render_env_overlay(frame, Rect::new(0, 0, 30, 20), &app, styles);
                render_open_picker(frame, Rect::new(0, 0, 30, 20), &app, styles);
            })
            .unwrap();
        let _ = styles;
    }
    fn line_text(line: &Line<'_>) -> String {
        line.spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect()
    }

    fn open_entries(count: usize) -> Vec<crate::app::OpenEntry> {
        (0..count)
            .map(|index| crate::app::OpenEntry {
                path: PathBuf::from(format!("{index}")),
                label: format!("row{index}"),
                origin: crate::app::OpenOrigin::Recent,
            })
            .collect()
    }

    #[test]
    fn splash_lines_respect_exact_boundaries() {
        let styles = Styles::for_theme(Theme::new(Appearance::Dark));
        let wordmark_height = u16::try_from(WORDMARK.len()).unwrap() + 5;
        let hexagon_width = u16::try_from(SPLASH_HEXAGON.first().unwrap().chars().count()).unwrap();
        let hex_height = u16::try_from(SPLASH_HEXAGON.len()).unwrap() + wordmark_height;
        let hex = splash_lines(Rect::new(0, 0, hexagon_width + 2, hex_height), styles);
        let first = hex.first().unwrap();
        assert!(line_text(first).contains('╱'), "hex edge: {first:?}");
        let glyph_height = u16::try_from(LATTICE_GLYPH.len()).unwrap() + wordmark_height;
        let glyph = splash_lines(Rect::new(0, 0, 20, glyph_height), styles);
        assert_eq!(
            line_text(glyph.first().unwrap()),
            *LATTICE_GLYPH.first().unwrap()
        );
        let fallback = splash_lines(Rect::new(0, 0, hexagon_width, hex_height), styles);
        assert_eq!(
            line_text(fallback.first().unwrap()),
            *LATTICE_GLYPH.first().unwrap()
        );
        let short = splash_lines(Rect::new(0, 0, hexagon_width + 2, 10), styles);
        assert_eq!(
            line_text(short.first().unwrap()),
            *WORDMARK.first().unwrap()
        );
        let bare = splash_lines(Rect::new(0, 0, 20, glyph_height - 1), styles);
        assert_eq!(line_text(bare.first().unwrap()), *WORDMARK.first().unwrap());
    }

    #[tokio::test]
    async fn tree_pane_title_and_row_helpers_contract() {
        let app = App::load(Some(&fixture())).await;
        let styles = Styles::for_theme(Theme::new(Appearance::Dark));
        let mut terminal = Terminal::new(TestBackend::new(60, 14)).unwrap();
        terminal
            .draw(|frame| {
                let area = frame.area();
                render_pane_title(frame, area, "Request", PaneTitle::Focused, styles);
                render_tree(frame, Rect::new(0, 2, 36, 10), &app, styles);
            })
            .unwrap();
        let text = dump(terminal.backend().buffer());
        assert!(text.contains("▸ Request"), "pane title: {text}");
        assert!(text.contains("Pets"), "tree folder: {text}");
        assert!(text.contains("List pets"), "tree request: {text}");
        let row = *app
            .rows()
            .iter()
            .find(|row| matches!(row, Row::Request { .. }))
            .unwrap();
        let item = row_item(row, 0, 0, &app, styles);
        let plain = row_item(row, 0, 1, &app, styles);
        let mut terminal = Terminal::new(TestBackend::new(36, 2)).unwrap();
        terminal
            .draw(|frame| {
                frame.render_widget(List::new(vec![item, plain]), Rect::new(0, 0, 36, 2));
            })
            .unwrap();
        let buffer = terminal.backend().buffer();
        assert_eq!(Some(buffer[(0, 0)].bg), styles.selected_row.bg);
        assert_eq!(Some(buffer[(0, 1)].bg), styles.method.bg);
    }

    #[tokio::test]
    async fn row_parts_and_method_cells_contract() {
        let app = App::load(Some(&fixture())).await;
        let rows = app.rows();
        let folder = *rows
            .iter()
            .find(|row| matches!(row, Row::Folder { .. }))
            .unwrap();
        let request = *rows
            .iter()
            .find(|row| matches!(row, Row::Request { .. }))
            .unwrap();
        let (depth, prefix, label, name) = row_parts(folder, &app);
        assert_eq!(depth, 0);
        assert_eq!(prefix, "▾ ");
        assert_eq!(label, "");
        assert_eq!(name, "Pets (1)");
        let (depth, prefix, label, name) = row_parts(request, &app);
        assert!(depth >= 1);
        assert_eq!(prefix, "  ");
        assert_eq!(label, "GET");
        assert_eq!(name, "List pets");
        assert_eq!(method_cell(""), "    ");
        assert_eq!(method_cell("GET"), "GET ");
        assert_eq!(method_cell("DELETE"), "DELETE");
    }

    #[tokio::test]
    async fn section_tabs_and_env_label_contract() {
        let mut app = App::load(Some(&fixture())).await;
        let styles = Styles::for_theme(Theme::new(Appearance::Dark));
        let spans = section_tab_spans(&app, styles);
        let path = spans
            .iter()
            .find(|span| span.content.contains("Path"))
            .unwrap();
        let query = spans
            .iter()
            .find(|span| span.content.contains("Query"))
            .unwrap();
        assert_eq!(path.style, styles.stone_pill);
        assert_eq!(query.style, styles.muted);
        assert_eq!(env_tab_label(&app), " No env ▾ ");
        app.preview_env_dropdown(
            vec![crate::app::EnvironmentEntry {
                name: "local".to_string(),
                inherits_from: None,
                variable_count: 1,
            }],
            Some(0),
        );
        assert_eq!(env_tab_label(&app), " local ▾ ");
    }

    #[tokio::test]
    async fn footer_input_hints_contract() {
        let mut app = App::load(Some(&fixture())).await;
        assert_eq!(input_hint(&app), None);
        app.preview_searching();
        assert_eq!(input_hint(&app), Some("search · Enter apply · Esc clear"));
        app.preview_searching_done();
        app.preview_env_dropdown(Vec::new(), None);
        assert_eq!(input_hint(&app), Some("env · j/k select · Enter close"));
        assert_eq!(env_dropdown_names(&app), vec!["No environment".to_string()]);
    }

    #[tokio::test]
    async fn env_dropdown_names_and_render_contract() {
        let mut app = App::load(Some(&fixture())).await;
        let styles = Styles::for_theme(Theme::new(Appearance::Dark));
        app.preview_env_dropdown(
            vec![
                crate::app::EnvironmentEntry {
                    name: "one".to_string(),
                    inherits_from: None,
                    variable_count: 1,
                },
                crate::app::EnvironmentEntry {
                    name: "two".to_string(),
                    inherits_from: Some("base".to_string()),
                    variable_count: 2,
                },
            ],
            Some(0),
        );
        assert_eq!(
            env_dropdown_names(&app),
            vec![
                "No environment".to_string(),
                "one  (1)".to_string(),
                "two ← base  (2)".to_string()
            ]
        );
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        terminal
            .draw(|frame| {
                let area = frame.area();
                render_env_dropdown(frame, area, &app, styles);
            })
            .unwrap();
        let text = dump(terminal.backend().buffer());
        assert!(text.contains(" env "), "env title: {text}");
        assert!(text.contains("› one"), "selected env row: {text}");
        let bottom = text.lines().position(|line| line.contains('└'));
        assert_eq!(bottom, Some(6), "env overlay bottom row: {text}");
    }

    #[test]
    fn env_dropdown_item_styles_selected_row() {
        let styles = Styles::for_theme(Theme::new(Appearance::Dark));
        let active = env_dropdown_item(1, "one".to_string(), 1, styles);
        let mut terminal = Terminal::new(TestBackend::new(20, 1)).unwrap();
        terminal
            .draw(|frame| {
                let area = frame.area();
                frame.render_widget(List::new(vec![active]), area);
            })
            .unwrap();
        let buffer = terminal.backend().buffer();
        assert_eq!(buffer[(1, 0)].symbol(), "›");
        assert_eq!(Some(buffer[(1, 0)].fg), styles.accent_text.fg);
        let idle = env_dropdown_item(0, "zero".to_string(), 1, styles);
        let mut terminal = Terminal::new(TestBackend::new(20, 1)).unwrap();
        terminal
            .draw(|frame| {
                let area = frame.area();
                frame.render_widget(List::new(vec![idle]), area);
            })
            .unwrap();
        let buffer = terminal.backend().buffer();
        assert_eq!(buffer[(3, 0)].symbol(), "z");
        assert_eq!(Some(buffer[(3, 0)].fg), styles.editor.fg);
    }

    #[test]
    fn help_overlay_uses_exact_height() {
        let styles = Styles::for_theme(Theme::new(Appearance::Dark));
        let mut terminal = Terminal::new(TestBackend::new(80, 100)).unwrap();
        terminal
            .draw(|frame| {
                let area = frame.area();
                render_help_overlay(frame, area, styles);
            })
            .unwrap();
        let text = dump(terminal.backend().buffer());
        let expected = (100 - (HELP_KEYS.len() + 4)) / 2;
        let actual = text.lines().position(|line| line.contains("facet keys"));
        assert_eq!(actual, Some(expected), "{text}");
    }

    #[tokio::test]
    async fn data_overlay_uses_exact_height() {
        let styles = Styles::for_theme(Theme::new(Appearance::Dark));
        let mut app = App::load(None).await;
        app.preview_data_overlay(
            " sql ",
            vec!["abcdefghijk".to_string(), "b".to_string(), "c".to_string()],
        );
        let lines = &app.data_overlay().unwrap().1;
        let mut terminal = Terminal::new(TestBackend::new(80, 21)).unwrap();
        terminal
            .draw(|frame| {
                let area = frame.area();
                render_data_overlay(frame, area, " sql ", lines, styles);
            })
            .unwrap();
        let text = dump(terminal.backend().buffer());
        let title = text.lines().nth(8).unwrap();
        assert!(title.contains(" sql "), "{text}");
        assert_eq!(title.chars().position(|ch| ch == '┌'), Some(20), "{title}");
    }

    #[tokio::test]
    async fn open_picker_uses_exact_height() {
        let styles = Styles::for_theme(Theme::new(Appearance::Dark));
        let mut app = App::load(None).await;
        app.preview_open_picker(open_entries(5));
        let mut terminal = Terminal::new(TestBackend::new(80, 30)).unwrap();
        terminal
            .draw(|frame| {
                let area = frame.area();
                render_open_picker(frame, area, &app, styles);
            })
            .unwrap();
        let text = dump(terminal.backend().buffer());
        let actual = text
            .lines()
            .position(|line| line.contains("open collection"));
        assert_eq!(actual, Some(10), "{text}");
    }

    #[test]
    fn open_picker_lines_scroll_and_highlight_contract() {
        let styles = Styles::for_theme(Theme::new(Appearance::Dark));
        let mut picker = empty_picker();
        picker.rows = open_entries(4);
        let visible = picker.visible_indices();
        let inner = Rect::new(0, 0, 40, 3);
        let top = open_picker_lines(&picker, &visible, inner, styles);
        assert_eq!(top.len(), 3);
        let first = top.first().unwrap();
        assert!(line_text(first).contains("row0"));
        assert_eq!(line_text(first).chars().count(), 39);
        assert_eq!(first.spans.first().unwrap().style, styles.selected_row);
        let second = top.get(1).unwrap();
        assert!(line_text(second).contains("row1"));
        assert_eq!(second.spans.first().unwrap().style, styles.editor);
        picker.selected = 3;
        let scrolled = open_picker_lines(&picker, &visible, inner, styles);
        assert_eq!(scrolled.len(), 3);
        assert!(line_text(scrolled.first().unwrap()).contains("row2"));
        assert!(line_text(scrolled.get(1).unwrap()).contains("row3"));
        let empty = open_picker_lines(&picker, &[], inner, styles);
        assert!(line_text(empty.first().unwrap()).contains("nothing to show"));
        assert!(line_text(empty.last().unwrap()).contains("j/k move"));
    }

    #[test]
    fn history_overlay_rect_contract() {
        let grid = crate::app::HistoryGrid {
            root: PathBuf::from("."),
            rows: Vec::new(),
            selected: 0,
            filter: String::new(),
            filtering: false,
            session_only: false,
            g_pending: false,
            notice: None,
            sparkline: Vec::new(),
            sparkline_selector: None,
        };
        let area = Rect::new(0, 0, 100, 30);
        assert_eq!(
            history_overlay_rect(area, &grid, 0),
            Rect::new(9, 12, 82, 5)
        );
        let mut lit = grid;
        lit.sparkline = vec![Some(200)];
        assert_eq!(history_overlay_rect(area, &lit, 2), Rect::new(9, 11, 82, 7));
    }

    #[tokio::test]
    async fn history_lines_window_and_offset_contract() {
        let app = App::load(None).await;
        let styles = Styles::for_theme(Theme::new(Appearance::Dark));
        let rows: Vec<lattice::RunRow> = (0..6)
            .map(|index| {
                let mut row = history_row();
                row.id = format!("id-{index}");
                row.request_path = format!("path-{index}");
                row.status = Some(200);
                row
            })
            .collect();
        let grid = crate::app::HistoryGrid {
            root: PathBuf::from("."),
            rows,
            selected: 5,
            filter: String::new(),
            filtering: false,
            session_only: false,
            g_pending: false,
            notice: None,
            sparkline: vec![Some(200)],
            sparkline_selector: Some("path-5".to_string()),
        };
        let visible = grid.visible_indices();
        let lines = history_lines(
            &app,
            &grid,
            &visible,
            Rect::new(0, 0, 80, 4),
            app.theme().palette(),
            styles,
        );
        assert_eq!(app.viewports.grid.get(), 1);
        assert_eq!(lines.len(), 4);
        let row_text = line_text(lines.get(2).unwrap());
        assert!(row_text.contains("path-5"), "{row_text}");
        assert!(row_text.contains("GET"), "{row_text}");
        assert_eq!(row_text.chars().count(), 79, "{row_text}");
    }
    #[test]
    fn pane_title_and_section_counts_contract() {
        let styles = Styles::for_theme(Theme::new(Appearance::Dark));
        assert_eq!(PaneTitle::Focused.style(styles), styles.title_focused);
        assert_eq!(PaneTitle::Idle.style(styles), styles.muted);
        let mut editor = crate::app::Editor {
            path_rows: vec![("a".to_string(), "1".to_string()); 2],
            query_rows: vec![("q".to_string(), "1".to_string())],
            header_rows: vec![("h".to_string(), "1".to_string()); 3],
            auth_label: "No authentication".to_string(),
            ..crate::app::Editor::default()
        };
        assert_eq!(section_tab_count(Section::Path, &editor), 2);
        assert_eq!(section_tab_count(Section::Query, &editor), 1);
        assert_eq!(section_tab_count(Section::Headers, &editor), 3);
        assert_eq!(section_tab_count(Section::Body, &editor), 0);
        assert_eq!(section_tab_count(Section::Auth, &editor), 0);
        editor.body_text = "x".to_string();
        assert_eq!(section_tab_count(Section::Body, &editor), 1);
        editor.body_kind = BodyKind::Json;
        assert_eq!(section_tab_count(Section::Body, &editor), 1);
        editor.auth_label = "Bearer".to_string();
        assert_eq!(section_tab_count(Section::Auth, &editor), 1);
        editor.auth_label = "No authentication".to_string();
        assert_eq!(section_tab_count(Section::Auth, &editor), 0);
    }

    fn sample_kv() -> (String, String) {
        ("name".to_string(), "value".to_string())
    }

    #[test]
    fn kv_styles_and_cells_contract() {
        let styles = Styles::for_theme(Theme::new(Appearance::Dark));
        let inactive = EditState {
            focused: false,
            insert: false,
            on_value: true,
        };
        let insert = EditState {
            focused: true,
            insert: true,
            on_value: true,
        };
        assert_eq!(
            kv_styles(KvFocus::Name, styles),
            (styles.stone_pill, styles.editor)
        );
        assert_eq!(
            kv_styles(KvFocus::Value, styles),
            (styles.muted, styles.stone_pill)
        );
        assert_eq!(
            kv_styles(KvFocus::Inactive, styles),
            (styles.muted, styles.editor)
        );
        assert_eq!(
            kv_cell_text("n", "v", inactive, KvFocus::Inactive),
            ("n".to_string(), "v".to_string())
        );
        assert_eq!(
            kv_cell_text("n", "v", insert, KvFocus::Value),
            ("n".to_string(), "v▌".to_string())
        );
        assert_eq!(
            kv_cell_text("n", "v", insert, KvFocus::Name),
            ("n▌".to_string(), "v".to_string())
        );
    }

    #[test]
    fn kv_lines_and_line_styles_contract() {
        let styles = Styles::for_theme(Theme::new(Appearance::Dark));
        let inactive = EditState {
            focused: false,
            insert: false,
            on_value: true,
        };
        let empty = kv_lines(&[], 0, inactive, styles);
        assert!(line_text(empty.first().unwrap()).contains("empty"));
        let (name, value) = sample_kv();
        let lines = kv_lines(&[(name.clone(), value.clone())], 0, inactive, styles);
        assert_eq!(lines.len(), 1);
        let insert = EditState {
            focused: true,
            insert: true,
            on_value: true,
        };
        let line = kv_line(0, 0, (&name, &value), insert, styles);
        assert_eq!(line.spans.get(1).unwrap().style, styles.muted);
        assert_eq!(line.spans.get(3).unwrap().style, styles.stone_pill);
        let inactive_line = kv_line(0, 0, (&name, &value), inactive, styles);
        assert_eq!(inactive_line.spans.get(1).unwrap().style, styles.muted);
        assert_eq!(inactive_line.spans.get(3).unwrap().style, styles.editor);
    }

    #[test]
    fn append_headers_and_inspect_contract() {
        let styles = Styles::for_theme(Theme::new(Appearance::Dark));
        let mut lines = Vec::new();
        append_headers(
            &mut lines,
            &[("X-Test".to_string(), "yes".to_string())],
            styles,
        );
        assert_eq!(lines.len(), 1);
        assert!(line_text(lines.first().unwrap()).contains("X-Test: yes"));
        let response = ResponseView {
            status: 201,
            reason: "Created".to_string(),
            url: "https://example.com".to_string(),
            duration: std::time::Duration::from_millis(7),
            headers: Vec::new(),
            body: String::new(),
            body_len: 3,
        };
        let mut inspect = Vec::new();
        append_inspect(&mut inspect, &response, styles);
        let text = inspect.iter().map(line_text).collect::<Vec<_>>().join("|");
        for needle in [
            "201 Created",
            "https://example.com",
            "7 ms",
            "3 bytes",
            "—",
            "headers: 0",
        ] {
            assert!(text.contains(needle), "{needle}: {text}");
        }
    }

    fn sample_history_grid(
        rows: Vec<lattice::RunRow>,
        filter: &str,
        sparkline: Vec<Option<i64>>,
    ) -> crate::app::HistoryGrid {
        crate::app::HistoryGrid {
            root: PathBuf::from("."),
            rows,
            selected: 0,
            filter: filter.to_string(),
            filtering: false,
            session_only: false,
            g_pending: false,
            notice: None,
            sparkline,
            sparkline_selector: None,
        }
    }

    #[test]
    fn history_title_block_sparkline_contract() {
        let styles = Styles::for_theme(Theme::new(Appearance::Dark));
        let palette = Theme::new(Appearance::Dark).palette();
        let base = sample_history_grid(Vec::new(), "", Vec::new());
        assert_eq!(history_title(&base), " history ");
        let mut session = sample_history_grid(Vec::new(), "", Vec::new());
        session.session_only = true;
        assert_eq!(history_title(&session), " history · this session ");
        let filtered = sample_history_grid(Vec::new(), "pet", Vec::new());
        assert_eq!(history_title(&filtered), " history· /pet ");
        let mut both = sample_history_grid(Vec::new(), "pet", Vec::new());
        both.session_only = true;
        assert_eq!(history_title(&both), " history · this session· /pet ");
        let mut terminal = Terminal::new(TestBackend::new(40, 3)).unwrap();
        terminal
            .draw(|frame| {
                let area = frame.area();
                frame.render_widget(history_block(&filtered, styles), area);
            })
            .unwrap();
        assert!(dump(terminal.backend().buffer()).contains("history· /pet"));
        let mut lit = sample_history_grid(Vec::new(), "", vec![Some(200), None]);
        lit.sparkline_selector = Some("p".to_string());
        let line = history_sparkline(&lit, Rect::new(0, 0, 30, 1), styles, palette).unwrap();
        assert_eq!(line_text(&line).chars().count(), 30);
        assert!(line_text(&line).contains("last 2 · p"));
        lit.sparkline_selector = None;
        let line = history_sparkline(&lit, Rect::new(0, 0, 30, 1), styles, palette).unwrap();
        assert!(line_text(&line).contains("last 2"));
        assert!(history_sparkline(&base, Rect::new(0, 0, 30, 1), styles, palette).is_none());
    }

    #[test]
    fn history_selected_row_contract() {
        let styles = Styles::for_theme(Theme::new(Appearance::Dark));
        let palette = Theme::new(Appearance::Dark).palette();
        let row = history_row();
        let cells = HistoryCells {
            started: "01-01 00:00".to_string(),
            status_text: "200".to_string(),
            ms: "    12".to_string(),
            id8: "01ARZ3ND".to_string(),
            request_w: 20,
        };
        let selected = history_selected_text(&row, &cells);
        for needle in ["01-01 00:00", "200", "GET", "Pets/List pets", "01ARZ3ND"] {
            assert!(selected.contains(needle), "{needle}: {selected}");
        }
        let selected_line = history_row_line(&row, RowSelection::Selected, 20, styles, palette);
        assert_eq!(
            selected_line.spans.first().unwrap().style,
            styles.selected_row
        );
        let plain_line = history_row_line(&row, RowSelection::Plain, 20, styles, palette);
        assert!(plain_line.spans.len() > 1);
        assert_eq!(plain_line.spans.first().unwrap().style, styles.editor);
        let plain = history_plain_line(&row, &cells, styles, palette);
        assert!(line_text(&plain).contains("Pets/List pets"));
    }

    #[test]
    fn append_history_rows_selection_contract() {
        let styles = Styles::for_theme(Theme::new(Appearance::Dark));
        let palette = Theme::new(Appearance::Dark).palette();
        let row = history_row();
        let mut lines = Vec::new();
        let grid = sample_history_grid(vec![row.clone(), row], "", Vec::new());
        let layout = HistoryRowLayout {
            request_w: 20,
            body_height: 2,
            offset: 0,
            palette,
            styles,
        };
        append_history_rows(&mut lines, &grid, &[0, 1], &layout);
        assert_eq!(lines.len(), 2);
        assert_eq!(
            lines.first().unwrap().spans.first().unwrap().style,
            styles.selected_row
        );
        assert_eq!(
            lines.get(1).unwrap().spans.first().unwrap().style,
            styles.editor
        );
    }

    #[tokio::test]
    async fn section_editor_render_contract() {
        let styles = Styles::for_theme(Theme::new(Appearance::Dark));
        let mut app = App::load(Some(&fixture())).await;
        app.preview_editor(crate::app::Editor {
            url: "https://example.com".to_string(),
            body_text: "hi".to_string(),
            body_kind: BodyKind::Json,
            ..crate::app::Editor::default()
        });
        app.preview_editor_state(
            Focus::Request,
            RequestFocus::Editor,
            Mode::Insert,
            Section::Body,
        );
        let mut terminal = Terminal::new(TestBackend::new(60, 5)).unwrap();
        terminal
            .draw(|frame| {
                let area = frame.area();
                render_section_editor(frame, area, &app, styles);
            })
            .unwrap();
        assert!(dump(terminal.backend().buffer()).contains("hi▌"));
        app.preview_editor_state(
            Focus::Tree,
            RequestFocus::Editor,
            Mode::Insert,
            Section::Body,
        );
        let mut terminal = Terminal::new(TestBackend::new(60, 5)).unwrap();
        terminal
            .draw(|frame| {
                let area = frame.area();
                render_section_editor(frame, area, &app, styles);
            })
            .unwrap();
        assert!(!dump(terminal.backend().buffer()).contains('▌'));
    }

    #[tokio::test]
    async fn section_editor_lines_contract() {
        let styles = Styles::for_theme(Theme::new(Appearance::Dark));
        let mut app = App::load(Some(&fixture())).await;
        let state = EditState {
            focused: false,
            insert: false,
            on_value: false,
        };
        app.preview_editor_state(
            Focus::Request,
            RequestFocus::Editor,
            Mode::Normal,
            Section::Path,
        );
        assert!(!section_editor_lines(&app, state, styles).is_empty());
    }

    #[tokio::test]
    async fn body_lines_and_response_pane_contract() {
        let styles = Styles::for_theme(Theme::new(Appearance::Dark));
        let mut app = App::load(None).await;
        let state = EditState {
            focused: true,
            insert: true,
            on_value: false,
        };
        app.preview_editor(crate::app::Editor {
            body_kind: BodyKind::Form,
            ..crate::app::Editor::default()
        });
        let line = body_lines(&app, state, styles).remove(0);
        assert!(line_text(&line).contains("not editable"));
        app.preview_editor(crate::app::Editor::default());
        let line = body_lines(&app, state, styles).remove(0);
        assert!(line_text(&line).contains("no body"));
        app.preview_editor(crate::app::Editor {
            body_kind: BodyKind::Json,
            body_text: "line1\nline2".to_string(),
            ..crate::app::Editor::default()
        });
        let lines = body_lines(&app, state, styles);
        assert!(line_text(lines.first().unwrap()).contains("line1"));
        assert!(line_text(lines.last().unwrap()).contains("line2▌"));
        app.preview_status(RunStatus::Running);
        let running = response_pane_lines(&app, styles, styles.muted);
        assert!(line_text(running.first().unwrap()).contains("Sending"));
        app.preview_status(RunStatus::Failed("boom".to_string()));
        let failed = response_pane_lines(&app, styles, styles.muted);
        assert!(line_text(failed.first().unwrap()).contains("error"));
        assert!(line_text(failed.get(1).unwrap()).contains("boom"));
    }

    #[tokio::test]
    async fn footer_status_modes_contract() {
        let styles = Styles::for_theme(Theme::new(Appearance::Dark));
        let mut app = App::load(Some(&fixture())).await;
        app.preview_status(RunStatus::Idle);
        assert_eq!(footer_status_style(&app, styles), styles.status_idle);
        app.preview_status(RunStatus::Running);
        assert_eq!(footer_status_style(&app, styles), styles.status_running);
        app.preview_status(RunStatus::Done {
            status: 204,
            duration: std::time::Duration::from_millis(1),
        });
        assert_eq!(footer_status_style(&app, styles), styles.status_success);
        app.preview_status(RunStatus::Done {
            status: 404,
            duration: std::time::Duration::from_millis(1),
        });
        assert_eq!(
            footer_status_style(&app, styles),
            styles.base.fg(app.theme().palette().response_status(404))
        );
        app.preview_status(RunStatus::Failed("x".to_string()));
        assert_eq!(footer_status_style(&app, styles), styles.status_error);
        assert_eq!(footer_mode_style(Mode::Normal, styles), styles.muted);
        assert_eq!(footer_mode_style(Mode::Insert, styles), styles.accent_text);
        assert_eq!(footer_mode_style(Mode::Command, styles), styles.accent_text);
    }

    #[tokio::test]
    async fn footer_render_boundaries_contract() {
        let styles = Styles::for_theme(Theme::new(Appearance::Dark));
        let mut app = App::load(Some(&fixture())).await;
        app.preview_status(RunStatus::Idle);
        let segments = [
            (CODENAME.to_string(), styles.muted),
            (Mode::Normal.indicator().to_string(), styles.muted),
            (footer_status_label(&app), styles.muted),
            (footer_hint(&app), styles.muted),
            (footer_appearance(&app), styles.muted),
        ];
        let full = u16::try_from(footer_width(&segments)).unwrap();
        let mut terminal = Terminal::new(TestBackend::new(full, 1)).unwrap();
        terminal
            .draw(|frame| {
                let area = frame.area();
                render_footer(frame, area, &app, styles);
            })
            .unwrap();
        let text = dump(terminal.backend().buffer());
        assert!(text.contains(&footer_hint(&app)), "{text}");
        assert!(text.contains(CODENAME), "{text}");
        let no_hint = u16::try_from(footer_width(&[
            segments[0].clone(),
            segments[1].clone(),
            segments[2].clone(),
            segments[4].clone(),
        ]))
        .unwrap();
        let mut terminal = Terminal::new(TestBackend::new(no_hint, 1)).unwrap();
        terminal
            .draw(|frame| {
                let area = frame.area();
                render_footer(frame, area, &app, styles);
            })
            .unwrap();
        let text = dump(terminal.backend().buffer());
        assert!(text.contains(CODENAME), "{text}");
        assert!(!text.contains(&footer_hint(&app)), "{text}");
    }

    #[tokio::test]
    async fn url_bar_renders_url_and_send_contract() {
        let styles = Styles::for_theme(Theme::new(Appearance::Dark));
        let app = App::load(Some(&fixture())).await;
        let mut terminal = Terminal::new(TestBackend::new(80, 1)).unwrap();
        terminal
            .draw(|frame| {
                let area = frame.area();
                render_url_bar(frame, area, &app, styles);
            })
            .unwrap();
        let text = dump(terminal.backend().buffer());
        assert!(text.contains("api.example.com/pets"), "{text}");
        assert!(text.contains("Send"), "{text}");
    }

    #[tokio::test]
    async fn env_overlay_bounds_contract() {
        let styles = Styles::for_theme(Theme::new(Appearance::Dark));
        let mut app = App::load(None).await;
        app.preview_env_overlay(vec![
            lattice::EnvironmentRow {
                name: "local".to_string(),
                key: "a".to_string(),
                secret: false,
                updated_at: 0,
            },
            lattice::EnvironmentRow {
                name: "local".to_string(),
                key: "b".to_string(),
                secret: true,
                updated_at: 1,
            },
            lattice::EnvironmentRow {
                name: "prod".to_string(),
                key: "c".to_string(),
                secret: false,
                updated_at: 2,
            },
        ]);
        let mut terminal = Terminal::new(TestBackend::new(100, 20)).unwrap();
        terminal
            .draw(|frame| {
                let area = frame.area();
                render_env_overlay(frame, area, &app, styles);
            })
            .unwrap();
        let text = dump(terminal.backend().buffer());
        let lines: Vec<&str> = text.lines().collect();
        let top = lines.iter().position(|line| line.contains('┌')).unwrap();
        assert_eq!(top, 6, "{text}");
        let top_line = lines.get(top).unwrap();
        let left = top_line.chars().position(|ch| ch == '┌').unwrap();
        let right = top_line.chars().position(|ch| ch == '┐').unwrap();
        assert_eq!(left, 13, "{top_line}");
        assert_eq!(right - left + 1, 74, "{top_line}");
    }

    #[test]
    fn env_overlay_lines_selection_contract() {
        let styles = Styles::for_theme(Theme::new(Appearance::Dark));
        let overlay = crate::app::EnvOverlay {
            workspace_id: "w".to_string(),
            rows: vec![
                lattice::EnvironmentRow {
                    name: "local".to_string(),
                    key: "a".to_string(),
                    secret: false,
                    updated_at: 0,
                },
                lattice::EnvironmentRow {
                    name: "prod".to_string(),
                    key: "b".to_string(),
                    secret: true,
                    updated_at: 1,
                },
            ],
            selected: 0,
            form: None,
            confirm_delete: false,
            notice: None,
            g_pending: false,
        };
        let rendered = env_overlay_lines(&overlay, 2, styles);
        assert_eq!(rendered.len(), 3);
        assert_eq!(
            rendered.get(1).unwrap().spans.first().unwrap().style,
            styles.selected_row
        );
        assert_eq!(
            rendered.get(2).unwrap().spans.first().unwrap().style,
            styles.editor
        );
    }

    #[test]
    fn env_form_input_mask_contract() {
        let mut form = crate::app::EnvForm {
            step: crate::app::EnvFormStep::Value,
            environment: "local".to_string(),
            name: "token".to_string(),
            secret: true,
            input: "abc".to_string(),
        };
        assert_eq!(env_form_input(&form), "•••");
        form.secret = false;
        assert_eq!(env_form_input(&form), "abc");
        form.secret = true;
        form.step = crate::app::EnvFormStep::Name;
        assert_eq!(env_form_input(&form), "abc");
    }
}
