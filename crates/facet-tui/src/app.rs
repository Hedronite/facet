use std::{
    cell::Cell,
    error::Error,
    fmt, io,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use facet_record::{ConfigOverrides, RecordPolicy, RecordRequest, Recording, Zeroizing, record};

use crossterm::event::{KeyCode, KeyModifiers};
use lattice::{
    EnvEntry, EnvironmentRow, EnvironmentValue, HistoryQuery, LatticeConfig, MachineStore, RunRow,
    SecretConfig, SqlValue, WorkspaceStore,
};
use probe_core::{
    FolderKey, Header, HttpRequest, QueryParameter, RequestKey, RequestUpdate, TransportLock,
    resolve_request, transport_lock,
};
use probe_http::{ExecutionOptions, HttpError, HttpResponse};
use probe_opencollection::{LoadedWorkspace, SaveError, load_workspace};
use ratatui::Terminal;
use ratatui::backend::{Backend, CrosstermBackend};
use tokio::sync::mpsc;
use tokio::sync::watch;

use crate::theme::{Appearance, Depth, Theme};
use crate::theme_file::{self, ThemeFile};
use crate::tree::{Row, TreeView};

/// Top-level TUI error type. Wraps I/O, OpenCollection, and HTTP failures
/// in a single variant family so the main entrypoint can show a clean
/// status message without re-implementing error handling.
#[derive(Debug)]
#[non_exhaustive]
pub enum TuiError {
    /// Terminal or filesystem I/O failure.
    Io(io::Error),
    /// Workspace load or save failure.
    Workspace(String),
    /// HTTP engine failure.
    Http(String),
    /// Terminal draw failure.
    Draw(String),
}

impl fmt::Display for TuiError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(formatter, "io error: {error}"),
            Self::Workspace(message) => write!(formatter, "workspace: {message}"),
            Self::Http(message) => write!(formatter, "http: {message}"),
            Self::Draw(message) => write!(formatter, "draw: {message}"),
        }
    }
}

impl Error for TuiError {}

impl From<io::Error> for TuiError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

/// Focusable pane.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum Focus {
    #[default]
    Tree,
    Request,
    Response,
}

/// Which field inside the request pane is active.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum RequestFocus {
    #[default]
    Url,
    Editor,
}

/// App-wide vim mode (Surface 2, option A). `Normal` is the verb state —
/// navigation, pane keys, and the flat arrow/enter fallback all live here.
/// `Insert` is the only place text fields accept input. `Command` is the
/// `:` command line. The footer shows a three-letter indicator
/// (NOR/INS/CMD), helix-style.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum Mode {
    #[default]
    Normal,
    Insert,
    Command,
}

impl Mode {
    pub(crate) fn indicator(self) -> &'static str {
        match self {
            Mode::Normal => "NOR",
            Mode::Insert => "INS",
            Mode::Command => "CMD",
        }
    }
}

/// Section tab the user is currently inside. Matches the desktop labels
/// (Path / Query / Headers / Body / Authentication) and is rendered as
/// a single stone-pill row in the work area.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[repr(usize)]
pub(crate) enum Section {
    #[default]
    Path,
    Query,
    Headers,
    Body,
    Auth,
}

impl Section {
    pub(crate) const ALL: [Section; 5] = [
        Section::Path,
        Section::Query,
        Section::Headers,
        Section::Body,
        Section::Auth,
    ];
    const LABELS: [&'static str; 5] = ["Path", "Query", "Headers", "Body", "Auth"];

    pub(crate) fn label(self) -> &'static str {
        Self::LABELS.get(self as usize).copied().unwrap_or("Path")
    }

    pub(crate) fn next(self) -> Self {
        let next = (self as usize + 1) % Self::ALL.len();
        Self::ALL.get(next).copied().unwrap_or(Self::Path)
    }

    pub(crate) fn prev(self) -> Self {
        let prev = (self as usize + Self::ALL.len() - 1) % Self::ALL.len();
        Self::ALL.get(prev).copied().unwrap_or(Self::Path)
    }

    pub(crate) fn is_kv(self) -> bool {
        matches!(self, Section::Path | Section::Query | Section::Headers)
    }
}

/// Tabs on the response pane. `Pretty` formats the body when it can (JSON
/// today); `Raw` shows the body exactly as decoded; `Headers` lists response
/// headers; `Inspect` is the run summary (status, timing, sizes).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[repr(usize)]
pub(crate) enum ResponseTab {
    #[default]
    Pretty,
    Raw,
    Headers,
    Inspect,
}

impl ResponseTab {
    pub(crate) const ALL: [ResponseTab; 4] = [
        ResponseTab::Pretty,
        ResponseTab::Raw,
        ResponseTab::Headers,
        ResponseTab::Inspect,
    ];
    const LABELS: [&'static str; 4] = ["Pretty", "Raw", "Headers", "Inspect"];

    pub(crate) fn label(self) -> &'static str {
        Self::LABELS.get(self as usize).copied().unwrap_or("Pretty")
    }

    pub(crate) fn next(self) -> Self {
        let next = (self as usize + 1) % Self::ALL.len();
        Self::ALL.get(next).copied().unwrap_or(Self::Pretty)
    }

    pub(crate) fn prev(self) -> Self {
        let prev = (self as usize + Self::ALL.len() - 1) % Self::ALL.len();
        Self::ALL.get(prev).copied().unwrap_or(Self::Pretty)
    }
}

/// Status of the most recent send, or the current run.
#[derive(Clone, Debug, Default)]
pub(crate) enum RunStatus {
    #[default]
    Idle,
    Running,
    Done {
        status: u16,
        duration: Duration,
    },
    Failed(String),
}

impl RunStatus {
    pub(crate) fn label(&self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Running => "running…",
            Self::Done { .. } => "done",
            Self::Failed(_) => "failed",
        }
    }
}

/// One response body preview, capped for the response pane.
#[derive(Clone, Debug)]
pub(crate) struct ResponseView {
    pub(crate) status: u16,
    pub(crate) reason: String,
    pub(crate) url: String,
    pub(crate) duration: Duration,
    pub(crate) headers: Vec<(String, String)>,
    pub(crate) body: String,
    /// Byte length of the body as received, before lossy UTF-8 decoding.
    pub(crate) body_len: usize,
}

impl ResponseView {
    pub(crate) fn from_response(response: HttpResponse) -> Self {
        let body_len = response.body.len();
        let body = String::from_utf8_lossy(&response.body).into_owned();
        Self {
            status: response.status,
            reason: response.reason,
            url: response.url,
            duration: response.duration,
            headers: response
                .headers
                .into_iter()
                .map(|header| (header.name, header.value))
                .collect(),
            body,
            body_len,
        }
    }

    /// Value of the `Content-Type` response header, if present.
    pub(crate) fn content_type(&self) -> Option<&str> {
        self.headers
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case("content-type"))
            .map(|(_, value)| value.as_str())
    }

    /// Body for the Pretty tab: indented JSON when the payload parses as
    /// JSON, otherwise the raw decoded text unchanged.
    pub(crate) fn pretty_body(&self) -> String {
        let trimmed = self.body.trim_start();
        let looks_json = trimmed.starts_with('{') || trimmed.starts_with('[');
        if !looks_json {
            return self.body.clone();
        }
        match serde_json::from_str::<serde_json::Value>(&self.body) {
            Ok(value) => serde_json::to_string_pretty(&value).unwrap_or_else(|_| self.body.clone()),
            Err(_) => self.body.clone(),
        }
    }
}

/// Mutable buffer the user is editing. Mirrors the request field that
/// was focused when insert mode was entered. Save flushes this back
/// into the `LoadedWorkspace` via `RequestUpdate`.
#[derive(Clone, Debug, Default)]
pub(crate) struct Editor {
    pub(crate) url: String,
    pub(crate) path_rows: Vec<(String, String)>,
    pub(crate) query_rows: Vec<(String, String)>,
    pub(crate) header_rows: Vec<(String, String)>,
    pub(crate) body_text: String,
    pub(crate) body_kind: BodyKind,
    pub(crate) auth_label: String,
}

/// Body representation displayed and edited in the request pane.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[repr(usize)]
pub(crate) enum BodyKind {
    #[default]
    None,
    Json,
    Text,
    Xml,
    Sparql,
    Form,
    Multipart,
    File,
}

impl BodyKind {
    pub(crate) const ALL: [BodyKind; 8] = [
        BodyKind::None,
        BodyKind::Json,
        BodyKind::Text,
        BodyKind::Xml,
        BodyKind::Sparql,
        BodyKind::Form,
        BodyKind::Multipart,
        BodyKind::File,
    ];
    const LABELS: [&'static str; 8] = [
        "None",
        "JSON",
        "Text",
        "XML",
        "SPARQL",
        "Form",
        "Multipart",
        "File",
    ];

    pub(crate) fn label(self) -> &'static str {
        Self::LABELS.get(self as usize).copied().unwrap_or("None")
    }

    fn next(self) -> Self {
        let next = (self as usize + 1) % Self::ALL.len();
        Self::ALL.get(next).copied().unwrap_or(Self::None)
    }
}

/// Snapshot of the loaded request used to detect unsaved edits.
#[derive(Clone, Debug, Default)]
pub(crate) struct EditorSnapshot {
    pub(crate) url: String,
    pub(crate) method: String,
    pub(crate) path_rows: Vec<(String, String)>,
    pub(crate) header_rows: Vec<(String, String)>,
    pub(crate) query_rows: Vec<(String, String)>,
    pub(crate) body_text: String,
    pub(crate) body_kind: BodyKind,
}

impl EditorSnapshot {
    pub(crate) fn from_request(request: &HttpRequest) -> Self {
        Self {
            url: request.url.clone().unwrap_or_default(),
            method: request.method.clone().unwrap_or_else(|| "GET".to_string()),
            path_rows: request
                .path_parameters
                .iter()
                .map(|param| (param.name.clone(), param.value.clone()))
                .collect(),
            header_rows: request
                .headers
                .iter()
                .map(|header| (header.name.clone(), header.value.clone()))
                .collect(),
            query_rows: request
                .query_parameters
                .iter()
                .map(|param| (param.name.clone(), param.value.clone()))
                .collect(),
            body_text: body_text(request),
            body_kind: body_kind(request),
        }
    }

    pub(crate) fn matches(&self, method: &str, editor: &Editor) -> bool {
        self.url == editor.url
            && self.method == method
            && self.path_rows == editor.path_rows
            && self.header_rows == editor.header_rows
            && self.query_rows == editor.query_rows
            && self.body_text == editor.body_text
            && self.body_kind == editor.body_kind
    }
}

fn body_text(request: &HttpRequest) -> String {
    match &request.body {
        Some(probe_core::RequestBody::Single(probe_core::Body::Raw(raw))) => raw.data.clone(),
        _ => String::new(),
    }
}

fn body_kind(request: &HttpRequest) -> BodyKind {
    let Some(probe_core::RequestBody::Single(body)) = &request.body else {
        return BodyKind::None;
    };
    match body {
        probe_core::Body::Raw(raw) => raw_body_kind(&raw.kind),
        probe_core::Body::FormUrlEncoded(_) => BodyKind::Form,
        probe_core::Body::Multipart(_) => BodyKind::Multipart,
        probe_core::Body::File(_) => BodyKind::File,
        _ => BodyKind::None,
    }
}

fn raw_body_kind(kind: &probe_core::RawBodyKind) -> BodyKind {
    match kind {
        probe_core::RawBodyKind::Json => BodyKind::Json,
        probe_core::RawBodyKind::Xml => BodyKind::Xml,
        probe_core::RawBodyKind::Sparql => BodyKind::Sparql,
        _ => BodyKind::Text,
    }
}

fn auth_label(request: &HttpRequest) -> String {
    match &request.authentication {
        Some(auth) => auth.kind.as_str().to_string(),
        None => "No authentication".to_string(),
    }
}

#[derive(Debug, Default)]
struct NavState {
    help_open: bool,
    ctrl_w_pending: bool,
    g_pending: bool,
}

#[derive(Debug, Default)]
struct InputState {
    env_dropdown_open: bool,
    searching: bool,
}

#[derive(Debug, Default)]
struct EditorFlags {
    dirty: bool,
    kv_on_value: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PickerMode {
    All,
    RecentOnly,
}

enum OpenAction {
    Ignored,
    Close,
    Refresh(PickerMode),
    Open(PathBuf),
}

#[derive(Clone, Copy)]
enum TextEdit {
    Push(char),
    Pop,
}

impl TextEdit {
    fn apply(self, text: &mut String) {
        match self {
            Self::Push(ch) => text.push(ch),
            Self::Pop => {
                text.pop();
            }
        }
    }
}

fn open_picker_command(picker: &OpenPicker, code: KeyCode) -> OpenAction {
    match code {
        KeyCode::Esc | KeyCode::Char('q') => OpenAction::Close,
        KeyCode::Char('r') => OpenAction::Refresh(if picker.recents_only {
            PickerMode::RecentOnly
        } else {
            PickerMode::All
        }),
        KeyCode::Enter => picker
            .selected_entry()
            .map_or(OpenAction::Ignored, |entry| {
                OpenAction::Open(entry.path.clone())
            }),
        _ => OpenAction::Ignored,
    }
}

#[derive(Clone, Copy)]
enum FormStart {
    New,
    Edit,
}

enum EnvFormAction {
    Cancel,
    Next,
    Submit,
    Reject(&'static str),
    Ignore,
}

#[derive(Clone, Copy)]
enum HistoryScope {
    All,
    Session,
}

/// TUI application state.
#[derive(Default)]
pub struct App {
    pub(crate) loaded: Option<LoadedWorkspace>,
    tree: TreeView,
    /// Active environments selectable from the dropdown. `None` when no
    /// environment is selected (CLI parity: `--environment <name>`).
    environments: Vec<EnvironmentEntry>,
    active_environment: Option<usize>,
    input: InputState,
    focus: Focus,
    request_focus: RequestFocus,
    theme_state: Theme,
    /// Name of the active theme file (`:theme <name>` / `--theme`), when
    /// the palette came from disk instead of a built-in.
    custom_theme: Option<String>,
    section: Section,
    mode: Mode,
    /// `:` command-line buffer (Command mode).
    command: String,
    nav: NavState,
    /// `:sql` overlay (title + body lines). `:history` is the grid below.
    data_overlay: Option<(String, Vec<String>)>,
    /// `:history` grid overlay (Goal 2).
    history_grid: Option<HistoryGrid>,
    /// `:env` overlay (Facet rest 5): machine-store env metadata editor.
    env_overlay: Option<EnvOverlay>,
    /// `:open` / `:recent` collection picker.
    open_picker: Option<OpenPicker>,
    /// Collection waiting on a dirty-buffer confirm before it is mounted.
    open_confirm: Option<PathBuf>,
    /// Test hook: redirects the env overlay's machine store away from the
    /// platform data dir (the workspace lints forbid env-var unsafe).
    machine_dir: Option<PathBuf>,
    /// Test hook: overrides the home directory used for live Omarchy themes.
    home_override: Option<PathBuf>,
    /// Last frame's pane heights, for `ctrl+u`/`ctrl+d` half-page scroll.
    pub(crate) viewports: Viewports,
    /// Set when the response pane shows a hydrated Lattice run instead of
    /// a live send; rendered as the pane title (`run 01K… · replayed view`).
    response_origin: Option<String>,
    editor: Editor,
    editor_snapshot: EditorSnapshot,
    edits: EditorFlags,
    kv_index: usize,
    method: String,
    status: RunStatus,
    response_scroll: u16,
    response_tab: ResponseTab,
    response: Option<ResponseView>,
    /// Receiver for completion events from background runs.
    pending: Option<mpsc::Receiver<(RunResult, Option<RecordSummary>)>>,
    /// Lattice outcome of the last send.
    last_recording: Option<RecordSummary>,
    /// Cancellation signal for an in-flight HTTP request.
    cancel: Option<watch::Sender<bool>>,
    /// Set by quit keys; the run loop breaks on it so the caller can
    /// restore the terminal instead of dying mid-frame via `process::exit`.
    should_quit: bool,
}

impl fmt::Debug for App {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("App")
            .field("has_collection", &self.loaded.is_some())
            .field("mode", &self.mode)
            .field("focus", &self.focus)
            .field("in_flight", &self.is_in_flight())
            .field("should_quit", &self.should_quit)
            .finish()
    }
}

/// Summary row shown in the environment picker.
#[derive(Clone, Debug)]
pub(crate) struct EnvironmentEntry {
    pub(crate) name: String,
    pub(crate) inherits_from: Option<String>,
    pub(crate) variable_count: usize,
}

/// Result returned from a background HTTP request execution.
#[derive(Debug)]
pub(crate) enum RunResult {
    Ok(ResponseView),
    Err(String),
}

/// What Lattice did with the last send, for the footer.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct RecordSummary {
    /// Run ULID when the row landed.
    pub(crate) run_id: Option<String>,
    /// `recorded`, a skip reason, or `unrecorded: <why>`.
    pub(crate) note: String,
}

impl RecordSummary {
    #[must_use]
    pub(crate) fn from_recording(recording: &Recording) -> Self {
        match recording {
            Recording::Recorded { run, .. } => Self {
                run_id: Some(run.id.clone()),
                note: "recorded".to_string(),
            },
            Recording::Skipped(reason) => Self {
                run_id: None,
                note: (*reason).to_string(),
            },
            Recording::Failed(message) => Self {
                run_id: None,
                note: format!("unrecorded: {message}"),
            },
            _ => Self {
                run_id: None,
                note: "unrecorded".to_string(),
            },
        }
    }
}

/// Bodies over the engine's in-memory cap are not pulled into the response
/// pane on hydrate; the grid shows `blob <hash> · omitted` instead (same
/// cap as the CLI's `--bodies` path).
fn hydrate_body_cap() -> u64 {
    u64::try_from(probe_http::MAX_IN_MEMORY_RESPONSE_BYTES).unwrap_or(u64::MAX)
}

/// `:history` grid state (Goal 2). A navigable table of Lattice runs —
/// not a text dump. Keys live in Normal mode inside the overlay:
/// `j`/`k`/arrows move, `gg`/`G` jump, Enter hydrates the response pane
/// from the store, `y` yanks the run id (OSC 52), `Y` yanks the response
/// body hash, `/` filters by selector substring, `s` toggles
/// "this session only", Esc/`q` closes.
pub(crate) struct HistoryGrid {
    /// Workspace root the store was opened from; reopened per hydrate so
    /// the grid never holds a SQLite handle across the UI loop.
    pub(crate) root: PathBuf,
    /// Newest-first runs as last queried.
    pub(crate) rows: Vec<RunRow>,
    /// Selection index into the *filtered* view, not `rows`.
    pub(crate) selected: usize,
    /// `/` selector substring filter.
    pub(crate) filter: String,
    /// True while the `/` input is capturing keys.
    pub(crate) filtering: bool,
    /// `s` — restrict to runs recorded under `$FACET_SESSION`.
    pub(crate) session_only: bool,
    /// Awaiting the second `g` of `gg`.
    pub(crate) g_pending: bool,
    /// Footer notice (`yanked 01K…`, hydrate errors). Cleared on move.
    pub(crate) notice: Option<String>,
    /// Last ≤24 statuses of the focused row's selector, oldest → newest.
    /// Sparkline paint only — refreshed when the focused selector changes,
    /// never on a timer, never a verb.
    pub(crate) sparkline: Vec<Option<i64>>,
    /// Selector the sparkline was queried for. Dedupes requeries when
    /// `j`/`k` moves between two rows of the same request.
    pub(crate) sparkline_selector: Option<String>,
}

impl HistoryGrid {
    fn new(root: PathBuf, rows: Vec<RunRow>) -> Self {
        Self {
            root,
            rows,
            selected: 0,
            filter: String::new(),
            filtering: false,
            session_only: false,
            g_pending: false,
            notice: None,
            sparkline: Vec::new(),
            sparkline_selector: None,
        }
    }

    /// Indices into `rows` that pass the `/` filter, in display order.
    pub(crate) fn visible_indices(&self) -> Vec<usize> {
        let needle = self.filter.to_lowercase();
        self.rows
            .iter()
            .enumerate()
            .filter(|(_, row)| {
                needle.is_empty() || row.request_path.to_lowercase().contains(&needle)
            })
            .map(|(index, _)| index)
            .collect()
    }

    /// The focused row, if any survive the filter.
    pub(crate) fn selected_row(&self) -> Option<&RunRow> {
        let visible = self.visible_indices();
        visible
            .get(self.selected)
            .and_then(|&index| self.rows.get(index))
    }

    fn clamp_selection(&mut self) {
        let len = self.visible_indices().len();
        self.selected = if len == 0 {
            0
        } else {
            self.selected.min(len - 1)
        };
    }

    fn move_selection(&mut self, delta: isize) {
        let len = self.visible_indices().len() as isize;
        if len == 0 {
            return;
        }
        self.selected =
            usize::try_from((self.selected as isize + delta).clamp(0, len - 1)).unwrap_or(0);
        self.notice = None;
    }
}

/// Where a `:open` candidate came from. Recents are ordered by the machine
/// store's `last_seen`; nearby entries are a one-level scan of the current
/// directory, so the picker works on a machine with no run history yet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OpenOrigin {
    Recent,
    Nearby,
}

impl OpenOrigin {
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Recent => "recent",
            Self::Nearby => "nearby",
        }
    }
}

/// One row of the `:open` picker.
#[derive(Clone, Debug)]
pub(crate) struct OpenEntry {
    /// Path handed to `load_workspace`: a bundled YAML file or an unbundled
    /// root directory.
    pub(crate) path: PathBuf,
    /// Display text — the path shortened against `$HOME` and the cwd.
    pub(crate) label: String,
    pub(crate) origin: OpenOrigin,
}

/// `:open` / `:recent` collection picker. Same grammar as the `:history`
/// grid (`j/k`, `gg`/`G`, `/` filter, Enter, Esc) so there is one list idiom
/// in the TUI rather than two.
pub(crate) struct OpenPicker {
    pub(crate) rows: Vec<OpenEntry>,
    /// Selection index into the *filtered* view, not `rows`.
    pub(crate) selected: usize,
    pub(crate) filter: String,
    pub(crate) filtering: bool,
    pub(crate) g_pending: bool,
    /// Footer notice (load failures). Cleared on move.
    pub(crate) notice: Option<String>,
    /// True when `:recent` opened this picker, so nearby rows were skipped.
    pub(crate) recents_only: bool,
}

impl OpenPicker {
    fn new(rows: Vec<OpenEntry>, mode: PickerMode) -> Self {
        Self {
            rows,
            selected: 0,
            filter: String::new(),
            filtering: false,
            g_pending: false,
            notice: None,
            recents_only: mode == PickerMode::RecentOnly,
        }
    }

    /// Indices into `rows` that pass the `/` filter, in display order.
    pub(crate) fn visible_indices(&self) -> Vec<usize> {
        let needle = self.filter.to_lowercase();
        self.rows
            .iter()
            .enumerate()
            .filter(|(_, row)| needle.is_empty() || row.label.to_lowercase().contains(&needle))
            .map(|(index, _)| index)
            .collect()
    }

    /// The focused entry, if any survive the filter.
    pub(crate) fn selected_entry(&self) -> Option<&OpenEntry> {
        let visible = self.visible_indices();
        visible
            .get(self.selected)
            .and_then(|&index| self.rows.get(index))
    }

    fn clamp_selection(&mut self) {
        let len = self.visible_indices().len();
        self.selected = if len == 0 {
            0
        } else {
            self.selected.min(len - 1)
        };
    }

    fn move_selection(&mut self, delta: isize) {
        let len = self.visible_indices().len() as isize;
        if len == 0 {
            return;
        }
        self.selected =
            usize::try_from((self.selected as isize + delta).clamp(0, len - 1)).unwrap_or(0);
        self.notice = None;
    }
}

/// `:env` overlay (Facet rest 5): the machine store's environment metadata
/// for this workspace. Values are never displayed — the list is metadata
/// only, and the set form masks secret input.
pub(crate) struct EnvOverlay {
    /// Workspace the entries belong to (machine store key).
    pub(crate) workspace_id: String,
    pub(crate) rows: Vec<EnvironmentRow>,
    pub(crate) selected: usize,
    /// The `a`/`e` set form, while it is being filled in.
    pub(crate) form: Option<EnvForm>,
    /// `d` was pressed; the next `y` confirms the delete.
    pub(crate) confirm_delete: bool,
    /// Transient footer line ("local/token set (secret)").
    pub(crate) notice: Option<String>,
    /// Awaiting a second `g` for `gg`.
    pub(crate) g_pending: bool,
}

impl EnvOverlay {
    fn new(workspace_id: String, rows: Vec<EnvironmentRow>) -> Self {
        Self {
            workspace_id,
            rows,
            selected: 0,
            form: None,
            confirm_delete: false,
            notice: None,
            g_pending: false,
        }
    }

    fn move_selection(&mut self, delta: isize) {
        let len = self.rows.len() as isize;
        if len == 0 {
            return;
        }
        self.selected =
            usize::try_from((self.selected as isize + delta).clamp(0, len - 1)).unwrap_or(0);
        self.notice = None;
    }

    fn clamp_selection(&mut self) {
        let len = self.rows.len();
        self.selected = if len == 0 {
            0
        } else {
            self.selected.min(len - 1)
        };
    }
}

/// The `a`/`e` set form: environment → name → secret? → value, one field
/// at a time in the overlay footer. Enter advances, Esc cancels.
pub(crate) struct EnvForm {
    pub(crate) step: EnvFormStep,
    pub(crate) environment: String,
    pub(crate) name: String,
    pub(crate) secret: bool,
    /// Buffer for the field being edited.
    pub(crate) input: String,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum EnvFormStep {
    Environment,
    Name,
    Secret,
    Value,
}

/// Viewport heights in rows, updated by `ui::draw` every frame so
/// `ctrl+u` / `ctrl+d` can scroll half a page. `Cell` because rendering
/// borrows `&App`.
#[derive(Debug, Default)]
pub(crate) struct Viewports {
    pub(crate) tree: Cell<u16>,
    pub(crate) request: Cell<u16>,
    pub(crate) response: Cell<u16>,
    pub(crate) grid: Cell<u16>,
    pub(crate) env: Cell<u16>,
}

fn half_page_rows(cell: &Cell<u16>) -> isize {
    isize::from(cell.get().max(2) as i16) / 2
}

fn env_form_key_action(form: &mut EnvForm, code: KeyCode) -> EnvFormAction {
    match code {
        KeyCode::Esc => EnvFormAction::Cancel,
        KeyCode::Backspace => {
            form.input.pop();
            EnvFormAction::Ignore
        }
        KeyCode::Enter => env_form_enter_action(form),
        KeyCode::Char(ch) if !ch.is_control() => {
            form.input.push(ch);
            EnvFormAction::Ignore
        }
        _ => EnvFormAction::Ignore,
    }
}

fn env_form_enter_action(form: &mut EnvForm) -> EnvFormAction {
    match form.step {
        EnvFormStep::Environment => {
            let value = form.input.trim().to_string();
            if value.is_empty() {
                return EnvFormAction::Reject("environment must not be empty");
            }
            form.environment = value;
            form.input.clear();
            form.step = EnvFormStep::Name;
            EnvFormAction::Next
        }
        EnvFormStep::Name => {
            let value = form.input.trim().to_string();
            if value.is_empty() {
                return EnvFormAction::Reject("name must not be empty");
            }
            form.name = value;
            form.input.clear();
            form.step = EnvFormStep::Secret;
            EnvFormAction::Next
        }
        EnvFormStep::Secret => {
            form.secret = matches!(form.input.trim().to_ascii_lowercase().as_str(), "y" | "yes");
            form.input.clear();
            form.step = EnvFormStep::Value;
            EnvFormAction::Next
        }
        EnvFormStep::Value => EnvFormAction::Submit,
    }
}

fn sparkline_statuses(root: &Path, selector: &str, scope: HistoryScope) -> Vec<Option<i64>> {
    sparkline_statuses_with(root, selector, scope, facet_record::session_from_env())
}

fn sparkline_statuses_with(
    root: &Path,
    selector: &str,
    scope: HistoryScope,
    session: Option<String>,
) -> Vec<Option<i64>> {
    WorkspaceStore::open_existing(root, LatticeConfig::default())
        .ok()
        .flatten()
        .and_then(|store| {
            store
                .history(&HistoryQuery {
                    limit: 24,
                    request_path: Some(selector.to_owned()),
                    session_id: match scope {
                        HistoryScope::All => None,
                        HistoryScope::Session => session,
                    },
                    ..HistoryQuery::default()
                })
                .ok()
        })
        .map(|rows| rows.iter().map(|row| row.status).collect::<Vec<_>>())
        .unwrap_or_default()
        .into_iter()
        .rev()
        .collect()
}

fn hydrated_view(store: &WorkspaceStore, row: &RunRow) -> ResponseView {
    let body = hydrated_body(store, row);
    let status = row
        .status
        .and_then(|code| u16::try_from(code).ok())
        .unwrap_or(0);
    let reason = match row.status {
        Some(_) => reason_phrase(status).to_string(),
        None => row.error.clone().unwrap_or_default(),
    };
    ResponseView {
        status,
        reason,
        url: row.url.clone(),
        duration: Duration::from_millis(
            row.duration_ms
                .and_then(|ms| u64::try_from(ms).ok())
                .unwrap_or(0),
        ),
        headers: parse_stored_headers(row.res_headers.as_deref()),
        body_len: row
            .res_body
            .len
            .and_then(|len| usize::try_from(len).ok())
            .unwrap_or(body.len()),
        body,
    }
}

fn editor_from_request(request: &HttpRequest) -> Editor {
    Editor {
        url: request.url.clone().unwrap_or_default(),
        path_rows: request
            .path_parameters
            .iter()
            .map(|param| (param.name.clone(), param.value.clone()))
            .collect(),
        query_rows: request
            .query_parameters
            .iter()
            .map(|param| (param.name.clone(), param.value.clone()))
            .collect(),
        header_rows: request
            .headers
            .iter()
            .map(|header| (header.name.clone(), header.value.clone()))
            .collect(),
        body_text: body_text(request),
        body_kind: body_kind(request),
        auth_label: auth_label(request),
    }
}

fn references_github_token_header(request: &HttpRequest) -> bool {
    request.headers.iter().any(|header| {
        header.name.eq_ignore_ascii_case("authorization")
            && header.value.contains("{{githubToken}}")
    })
}

struct SendPlan {
    root: Option<PathBuf>,
    selector: Option<String>,
    environment: Option<String>,
    request: HttpRequest,
    redact: Vec<Zeroizing<String>>,
    lock: TransportLock,
    sendable: HttpRequest,
    options: ExecutionOptions,
    policy: RecordPolicy,
    should_record: bool,
    actor: String,
    session: Option<String>,
}

async fn send_task(
    plan: SendPlan,
    cancel_signal: watch::Receiver<bool>,
    sender: mpsc::Sender<(RunResult, Option<RecordSummary>)>,
) {
    let started_at = lattice::now_ms();
    let clock = Instant::now();
    let outcome = send_outcome(&plan, cancel_signal).await;
    let elapsed_ms = i64::try_from(clock.elapsed().as_millis()).unwrap_or(i64::MAX);
    let outcome = redact_outcome(outcome, &plan.redact);
    let summary = Some(send_record_summary(&plan, started_at, elapsed_ms, &outcome));
    let result = match outcome {
        Ok(response) => RunResult::Ok(ResponseView::from_response(response)),
        Err(error) => RunResult::Err(redacted_text(&error.to_string(), &plan.redact)),
    };
    drop(sender.send((result, summary)).await);
}

fn redacted_text(text: &str, redact: &[Zeroizing<String>]) -> String {
    if redact.is_empty() {
        return text.to_owned();
    }
    let redactor = facet_record::Redactor::new(redact.iter().map(|value| value.to_string()));
    redactor.text(text).into_owned()
}

fn redact_outcome(
    outcome: Result<HttpResponse, HttpError>,
    redact: &[Zeroizing<String>],
) -> Result<HttpResponse, HttpError> {
    outcome.map(|response| redact_http_response(response, redact))
}

fn redact_http_response(mut response: HttpResponse, redact: &[Zeroizing<String>]) -> HttpResponse {
    if redact.is_empty() {
        return response;
    }
    let redactor = facet_record::Redactor::new(redact.iter().map(|value| value.to_string()));
    response.reason = redactor.text(&response.reason).into_owned();
    response.url = redactor.url(&response.url);
    for header in &mut response.headers {
        header.name = redactor.text(&header.name).into_owned();
        header.value = redactor.header(&header.name, &header.value).into_owned();
    }
    response.body = redactor.bytes(&response.body).into_owned();
    response
}

#[cfg(test)]
fn redacted_response_view(response: HttpResponse, redact: &[Zeroizing<String>]) -> ResponseView {
    ResponseView::from_response(redact_http_response(response, redact))
}

async fn send_outcome(
    plan: &SendPlan,
    mut cancel_signal: watch::Receiver<bool>,
) -> Result<HttpResponse, HttpError> {
    let engine = facet_record::http_engine_from_env()?;
    let cancel = async move {
        loop {
            if *cancel_signal.borrow() {
                return;
            }
            if cancel_signal.changed().await.is_err() {
                return;
            }
        }
    };
    if plan.lock.is_locked() {
        engine
            .execute_cancellable_locked(&plan.sendable, &plan.options, cancel)
            .await
    } else {
        engine
            .execute_cancellable(&plan.sendable, &plan.options, cancel)
            .await
    }
}

fn send_record_summary(
    plan: &SendPlan,
    started_at: i64,
    elapsed_ms: i64,
    outcome: &Result<HttpResponse, HttpError>,
) -> RecordSummary {
    let summary = if plan.should_record {
        let recording = record(&RecordRequest {
            root: plan.root.as_deref(),
            overrides: &ConfigOverrides::default(),
            selector: plan.selector.as_deref().unwrap_or(""),
            environment: plan.environment.as_deref(),
            request: &plan.request,
            started_at,
            elapsed_ms,
            result: outcome,
            output: None,
            tags: &[],
            actor: &plan.actor,
            session: plan.session.as_deref(),
            replayed_from: None,
            var_names: &[],
            redact: &plan.redact,
            policy: plan.policy,
        });
        RecordSummary::from_recording(&recording)
    } else {
        RecordSummary {
            run_id: None,
            note: if plan.root.is_none() {
                "no workspace".to_string()
            } else {
                "disabled".to_string()
            },
        }
    };
    RecordSummary {
        run_id: summary.run_id,
        note: redacted_text(&summary.note, &plan.redact),
    }
}

fn command_canonical(name: &str) -> &'static str {
    const ALIASES: [(&str, &str); 19] = [
        ("", ""),
        ("q", "q"),
        ("quit", "q"),
        ("w", "w"),
        ("write", "w"),
        ("wq", "wq"),
        ("send", "send"),
        ("help", "help"),
        ("open", "open"),
        ("e", "open"),
        ("edit", "open"),
        ("recent", "recent"),
        ("recents", "recent"),
        ("history", "history"),
        ("sql", "sql"),
        ("theme", "theme"),
        ("appearance", "theme"),
        ("env", "env"),
        ("environment", "env"),
    ];
    ALIASES
        .iter()
        .find(|(alias, _)| *alias == name)
        .map_or("unknown", |(_, canonical)| *canonical)
}

fn sql_result_lines(result: &lattice::SqlResult) -> Vec<String> {
    let mut lines = vec![result.columns.join("  ")];
    if result.rows.is_empty() {
        lines.push("(no rows)".to_string());
    }
    for row in result.rows.iter().take(200) {
        lines.push(
            row.iter()
                .map(sql_value_human)
                .collect::<Vec<_>>()
                .join("  "),
        );
    }
    lines
}

fn poll_event(tick: tokio::time::Duration) -> Result<Option<crossterm::event::Event>, io::Error> {
    if crossterm::event::poll(tick)? {
        return Ok(Some(crossterm::event::read()?));
    }
    Ok(None)
}

fn secret_available(form: &EnvForm, config: Result<SecretConfig, String>) -> Result<(), String> {
    if !form.secret {
        return Ok(());
    }
    config.map(|_| ())
}

fn environment_value<'a>(form: &EnvForm, value: &'a str) -> EnvironmentValue<'a> {
    if form.secret {
        EnvironmentValue::Secret(value)
    } else {
        EnvironmentValue::Plain(value)
    }
}

fn should_record(root: Option<&Path>) -> bool {
    root.is_some() && !facet_record::recording_disabled()
}

fn env_form_note(form: &EnvForm) -> String {
    format!(
        "{}/{} set ({})",
        form.environment,
        form.name,
        if form.secret { "secret" } else { "plain" }
    )
}

impl App {
    /// Loads a workspace from disk (or starts empty when no path is given).
    pub async fn load(path: Option<&Path>) -> Self {
        let mut app = Self::empty();
        if let Some(path) = path {
            match load_workspace(path) {
                Ok(loaded) => app.adopt(loaded),
                Err(error) => {
                    app.status = RunStatus::Failed(format!("load failed: {error}"));
                }
            }
        }
        app.refresh_live_theme();
        app
    }

    fn empty() -> Self {
        let mut app = Self {
            theme_state: Theme::new(Appearance::Dark).with_depth(Depth::from_env()),
            method: "GET".to_string(),
            edits: EditorFlags {
                dirty: false,
                kv_on_value: true,
            },
            ..Self::default()
        };
        app.focus = Focus::Tree;
        app
    }

    fn adopt(&mut self, loaded: LoadedWorkspace) {
        let envs: Vec<EnvironmentEntry> = loaded
            .workspace()
            .environments()
            .iter()
            .map(|env| EnvironmentEntry {
                name: env.name.clone(),
                inherits_from: env.extends.clone(),
                variable_count: env.variables.len(),
            })
            .collect();
        self.environments = envs;
        self.active_environment = None;
        self.input.env_dropdown_open = false;
        let workspace = loaded.workspace().clone();
        self.tree.reset(workspace);
        self.loaded = Some(loaded);
        self.refresh_editor_from_selection();
    }

    fn refresh_editor_from_selection(&mut self) {
        let extracted = self.selected_request().map(|(_, request)| {
            (
                request.method.clone().unwrap_or_else(|| "GET".to_string()),
                editor_from_request(request),
                EditorSnapshot::from_request(request),
            )
        });
        // The response pane and status belong to the previously selected
        // request, so moving off it clears them -- unless a send is in flight,
        // where clearing would report Idle while the task is still running and
        // leave `:open` believing nothing is happening.
        let in_flight = self.is_in_flight();
        let Some((method, editor, snapshot)) = extracted else {
            self.clear_editor();
            if !in_flight {
                self.reset_response_state();
            }
            return;
        };
        self.method = method;
        self.editor = editor;
        self.editor_snapshot = snapshot;
        self.edits.dirty = false;
        if !in_flight {
            self.reset_response_state();
            self.response_scroll = 0;
        }
        self.kv_index = 0;
        self.edits.kv_on_value = true;
        self.request_focus = RequestFocus::Url;
    }

    fn clear_editor(&mut self) {
        self.method = "GET".to_string();
        self.editor = Editor::default();
        self.editor_snapshot = EditorSnapshot::default();
        self.edits.dirty = false;
        self.kv_index = 0;
    }

    fn reset_response_state(&mut self) {
        self.response = None;
        self.response_origin = None;
        self.status = RunStatus::Idle;
    }

    /// Returns the current request selected in the tree, if any.
    pub(crate) fn selected_request(&self) -> Option<(RequestKey, &HttpRequest)> {
        let key = self.tree.selected_request_key()?;
        let loaded = self.loaded.as_ref()?;
        let request = loaded.workspace().request(key)?;
        Some((key, request))
    }

    fn base_directory(&self) -> Option<std::path::PathBuf> {
        self.loaded
            .as_ref()
            .and_then(|loaded| loaded.source_path().map(|path| path.to_path_buf()))
    }

    /// The directory file bodies resolve against: the source itself when it
    /// is a directory, else the bundled file's parent, as the CLI does.
    fn file_root_directory(&self) -> Option<std::path::PathBuf> {
        let source = self.base_directory()?;
        if source.is_dir() {
            return Some(source);
        }
        Some(match source.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => parent.to_path_buf(),
            _ => std::path::PathBuf::from("."),
        })
    }

    /// Applies a `RequestUpdate` for the currently selected request, then
    /// persists the document.
    pub(crate) fn save_current(&mut self) -> Result<(), SaveError> {
        let Some((key, request)) = self.selected_request() else {
            return Ok(());
        };
        let original = body_kind(request);
        let Some(loaded) = self.loaded.as_mut() else {
            return Ok(());
        };
        let selector = loaded
            .request_selector(key)
            .ok_or_else(|| SaveError::RequestNotFound("selected".to_string()))?
            .to_string();
        let update = build_update(&self.method, &self.editor, original);
        loaded.update_request(&selector, &update)?;
        let new_workspace = loaded.workspace().clone();
        self.tree.set_workspace(new_workspace);
        self.refresh_editor_from_selection();
        self.status = RunStatus::Idle;
        Ok(())
    }

    /// Whether a send is in flight.
    ///
    /// The live channels are the truth, not `RunStatus::Running`: the status is
    /// display state that several paths reset (tree navigation refreshes the
    /// editor and clears the response pane), while `pending`/`cancel` live
    /// exactly as long as the background task. `run_selected` already guards on
    /// `pending`; anything else that must not race a send guards on this.
    #[must_use]
    pub(crate) fn is_in_flight(&self) -> bool {
        self.pending.is_some() || self.cancel.is_some()
    }

    /// Cancels the in-flight HTTP request, if any. Idempotent.
    pub(crate) fn cancel_run(&mut self) {
        if let Some(sender) = self.cancel.take() {
            let _sent = sender.send(true);
        }
    }

    /// Cancels an in-flight send and drops its channels, so no completion can
    /// land after this returns. Used when the collection under the run is
    /// about to change.
    fn abandon_run(&mut self) {
        self.cancel_run();
        self.pending = None;
        self.cancel = None;
    }

    /// Drains a finished background run, if one has completed. Extracted from
    /// the event loop so the "a completion cannot land on a collection that
    /// did not issue it" rule is testable without a terminal.
    fn poll_pending(&mut self) {
        if let Some(receiver) = self.pending.as_mut()
            && let Ok((result, recording)) = receiver.try_recv()
        {
            self.last_recording = recording;
            self.apply_run_result(result);
            self.pending = None;
            self.cancel = None;
        }
    }

    /// Runs the event loop until the user quits.
    ///
    /// # Errors
    ///
    /// Returns [`TuiError`] when terminal input or drawing fails.
    pub async fn run<B: Backend>(&mut self, terminal: &mut Terminal<B>) -> Result<(), TuiError> {
        let tick = tokio::time::Duration::from_millis(100);
        let mut last_draw = std::time::Instant::now();
        while !self.should_quit {
            self.before_draw(terminal, tick, &mut last_draw)?;
            if let Some(event) = poll_event(tick)? {
                self.handle_input(terminal, event, &mut last_draw).await?;
            }
        }
        Ok(())
    }

    fn before_draw<B: Backend>(
        &mut self,
        terminal: &mut Terminal<B>,
        tick: tokio::time::Duration,
        last_draw: &mut std::time::Instant,
    ) -> Result<(), TuiError> {
        self.poll_pending();
        if last_draw.elapsed() >= tick {
            self.draw(terminal)?;
            *last_draw = std::time::Instant::now();
        }
        Ok(())
    }

    async fn handle_input<B: Backend>(
        &mut self,
        terminal: &mut Terminal<B>,
        event: crossterm::event::Event,
        last_draw: &mut std::time::Instant,
    ) -> Result<(), TuiError> {
        if self.handle_event(event).await? {
            self.draw(terminal)?;
            *last_draw = std::time::Instant::now();
        }
        Ok(())
    }

    fn draw<B: Backend>(&self, terminal: &mut Terminal<B>) -> Result<(), TuiError> {
        terminal
            .draw(|frame| crate::ui::draw(frame, self))
            .map(|_| ())
            .map_err(|error| TuiError::Draw(error.to_string()))
    }

    /// Public form of `draw` used by the headless smoke harness.
    ///
    /// # Errors
    ///
    /// Returns [`TuiError`] when the terminal draw fails.
    pub fn render_to<B: Backend>(&self, terminal: &mut Terminal<B>) -> Result<(), TuiError> {
        self.draw(terminal)
    }

    /// Marks the app as mid-send so headless harnesses can render the
    /// running overlay without a network. Not part of the product API.
    #[doc(hidden)]
    pub fn preview_running(&mut self) {
        self.status = RunStatus::Running;
    }

    /// Injects a Lattice outcome for headless renders. Not product API.
    #[doc(hidden)]
    #[cfg(test)]
    pub(crate) fn preview_recording(&mut self, summary: Option<RecordSummary>) {
        self.last_recording = summary;
    }

    /// Lattice outcome of the last send, if any.
    pub(crate) fn last_recording(&self) -> Option<&RecordSummary> {
        self.last_recording.as_ref()
    }

    /// Opens the `?` help overlay for headless harnesses. Not part of the
    /// product API.
    #[doc(hidden)]
    #[cfg(test)]
    pub(crate) fn preview_help(&mut self) {
        self.nav.help_open = true;
    }

    /// Returns `Ok(true)` when the event was consumed and a redraw is wanted.
    async fn handle_event(&mut self, event: crossterm::event::Event) -> Result<bool, TuiError> {
        use crossterm::event::{Event, KeyEvent, KeyEventKind};

        if matches!(event, Event::FocusGained) {
            self.refresh_live_theme();
            return Ok(true);
        }
        if let Event::Key(KeyEvent {
            code,
            kind,
            modifiers,
            ..
        }) = event
            && kind == KeyEventKind::Press
        {
            return self.handle_key(code, modifiers).await;
        }
        Ok(false)
    }

    async fn handle_key(
        &mut self,
        code: KeyCode,
        modifiers: KeyModifiers,
    ) -> Result<bool, TuiError> {
        if let Some(consumed) = self.handle_mode_key(code, modifiers).await? {
            return Ok(consumed);
        }
        if self.nav.help_open {
            return self.handle_help_key(code);
        }
        if let Some(consumed) = self.handle_active_key(code, modifiers)? {
            return Ok(consumed);
        }
        if matches!(code, KeyCode::Esc) && self.cancel.is_some() {
            self.cancel_run();
            return Ok(true);
        }
        self.handle_normal_key(code, modifiers).await
    }

    async fn handle_mode_key(
        &mut self,
        code: KeyCode,
        modifiers: KeyModifiers,
    ) -> Result<Option<bool>, TuiError> {
        match self.mode {
            Mode::Insert => Ok(Some(self.handle_insert_key(code, modifiers)?)),
            Mode::Command => Ok(Some(self.handle_command_key(code).await?)),
            Mode::Normal => Ok(None),
        }
    }

    fn handle_active_key(
        &mut self,
        code: KeyCode,
        modifiers: KeyModifiers,
    ) -> Result<Option<bool>, TuiError> {
        if let Some(consumed) = self.handle_modal_key(code, modifiers)? {
            return Ok(Some(consumed));
        }
        if let Some(consumed) = self.handle_prompt_key(code, modifiers)? {
            return Ok(Some(consumed));
        }
        if self.handle_pending_chord(code) {
            return Ok(Some(true));
        }
        Ok(None)
    }

    fn handle_modal_key(
        &mut self,
        code: KeyCode,
        modifiers: KeyModifiers,
    ) -> Result<Option<bool>, TuiError> {
        if self.open_confirm.is_some() {
            return Ok(Some(self.handle_open_confirm_key(code)?));
        }
        if self.open_picker.is_some() {
            return Ok(Some(self.handle_open_picker_key(code, modifiers)?));
        }
        if self.history_grid.is_some() {
            return Ok(Some(self.handle_history_key(code, modifiers)?));
        }
        if self.env_overlay.is_some() {
            return Ok(Some(self.handle_env_overlay_key(code, modifiers)?));
        }
        if self.data_overlay.is_some() {
            return Ok(Some(self.handle_data_overlay_key(code)?));
        }
        Ok(None)
    }

    fn handle_prompt_key(
        &mut self,
        code: KeyCode,
        modifiers: KeyModifiers,
    ) -> Result<Option<bool>, TuiError> {
        if self.input.env_dropdown_open {
            return Ok(Some(self.handle_env_dropdown_key(code)?));
        }
        if self.input.searching {
            return Ok(Some(self.handle_search_key(code, modifiers)?));
        }
        Ok(None)
    }

    fn handle_pending_chord(&mut self, code: KeyCode) -> bool {
        if self.nav.ctrl_w_pending {
            self.nav.ctrl_w_pending = false;
            self.handle_focus_chord(code);
            return true;
        }
        if !self.nav.g_pending {
            return false;
        }
        self.nav.g_pending = false;
        match code {
            KeyCode::Char('g') => {
                self.jump_home();
                true
            }
            KeyCode::Char('G') => {
                self.jump_end();
                true
            }
            KeyCode::Esc => true,
            _ => false,
        }
    }

    async fn handle_normal_key(
        &mut self,
        code: KeyCode,
        modifiers: KeyModifiers,
    ) -> Result<bool, TuiError> {
        if let Some(consumed) = self.handle_mode_verb(code, modifiers) {
            return Ok(consumed);
        }
        if let Some(consumed) = self.handle_chord_key(code, modifiers) {
            return Ok(consumed);
        }
        if let Some(consumed) = self.handle_focus_key(code) {
            return Ok(consumed);
        }
        if let Some(consumed) = self.handle_focus_action_key(code) {
            return Ok(consumed);
        }
        if let Some(consumed) = self.handle_scroll_key(code, modifiers) {
            return Ok(consumed);
        }
        if matches!(code, KeyCode::Enter) {
            self.run_selected().await?;
            return Ok(true);
        }
        Ok(false)
    }

    fn handle_mode_verb(&mut self, code: KeyCode, modifiers: KeyModifiers) -> Option<bool> {
        match (code, modifiers) {
            (KeyCode::Char('q'), _) => {
                self.should_quit = true;
                Some(true)
            }
            (KeyCode::Esc, _) => Some(true),
            (KeyCode::Char('c'), KeyModifiers::CONTROL) => {
                self.should_quit = true;
                Some(true)
            }
            (KeyCode::Char(':'), _) => {
                self.mode = Mode::Command;
                self.command.clear();
                Some(true)
            }
            (KeyCode::Char('?'), _) => {
                self.nav.help_open = true;
                Some(true)
            }
            _ => None,
        }
    }

    fn handle_chord_key(&mut self, code: KeyCode, modifiers: KeyModifiers) -> Option<bool> {
        match (code, modifiers) {
            (KeyCode::Char('w'), KeyModifiers::CONTROL) => {
                self.nav.ctrl_w_pending = true;
                Some(true)
            }
            (KeyCode::Char('g'), _) => {
                self.nav.g_pending = true;
                Some(true)
            }
            (KeyCode::Char('G'), _) => {
                self.jump_end();
                Some(true)
            }
            (KeyCode::Char('s'), KeyModifiers::CONTROL) => {
                self.save_with_status();
                Some(true)
            }
            (KeyCode::Char('e'), _) => {
                self.input.env_dropdown_open = true;
                Some(true)
            }
            _ => None,
        }
    }

    fn handle_focus_key(&mut self, code: KeyCode) -> Option<bool> {
        match code {
            KeyCode::Char('/') if self.focus == Focus::Tree => {
                self.input.searching = true;
                Some(true)
            }
            KeyCode::Tab => {
                self.focus_next();
                self.refresh_live_theme();
                Some(true)
            }
            KeyCode::BackTab => {
                self.focus_prev();
                self.refresh_live_theme();
                Some(true)
            }
            _ => None,
        }
    }

    fn focus_next(&mut self) {
        self.focus = match self.focus {
            Focus::Tree => Focus::Request,
            Focus::Request => Focus::Response,
            Focus::Response => Focus::Tree,
        };
    }

    fn focus_prev(&mut self) {
        self.focus = match self.focus {
            Focus::Tree => Focus::Response,
            Focus::Request => Focus::Tree,
            Focus::Response => Focus::Request,
        };
    }

    fn handle_focus_action_key(&mut self, code: KeyCode) -> Option<bool> {
        match self.focus {
            Focus::Tree => self.handle_tree_key(code),
            Focus::Request => self.handle_request_key(code),
            Focus::Response => self.handle_response_key(code),
        }
    }

    fn handle_tree_key(&mut self, code: KeyCode) -> Option<bool> {
        match code {
            KeyCode::Char('h' | 'l' | ' ') | KeyCode::Left | KeyCode::Right => {
                self.toggle_collapse_selected();
                Some(true)
            }
            KeyCode::Down | KeyCode::Char('j') => {
                self.tree.move_selection(1);
                self.refresh_editor_from_selection();
                Some(true)
            }
            KeyCode::Up | KeyCode::Char('k') => {
                self.tree.move_selection(-1);
                self.refresh_editor_from_selection();
                Some(true)
            }
            KeyCode::Enter => {
                self.tree_enter();
                Some(true)
            }
            _ => None,
        }
    }

    fn tree_enter(&mut self) {
        if self.tree.selected_folder_key().is_some() {
            self.toggle_collapse_selected();
        } else if self.tree.selected_request_key().is_some() {
            self.focus = Focus::Request;
            self.request_focus = RequestFocus::Url;
        }
    }

    fn handle_request_key(&mut self, code: KeyCode) -> Option<bool> {
        if let Some(consumed) = self.handle_request_section_key(code) {
            return Some(consumed);
        }
        if let Some(consumed) = self.handle_request_section_command_key(code) {
            return Some(consumed);
        }
        self.handle_request_kv_key(code)
    }

    fn handle_request_section_key(&mut self, code: KeyCode) -> Option<bool> {
        match code {
            KeyCode::Char(']') => {
                self.section = self.section.next();
                self.request_focus = RequestFocus::Editor;
                self.kv_index = 0;
                Some(true)
            }
            KeyCode::Char('[') => {
                self.section = self.section.prev();
                self.request_focus = RequestFocus::Editor;
                self.kv_index = 0;
                Some(true)
            }
            KeyCode::Char('i' | 'a') => {
                self.ensure_kv_row();
                self.mode = Mode::Insert;
                Some(true)
            }
            KeyCode::Char('m') => {
                cycle_method(&mut self.method);
                self.edits.dirty = true;
                Some(true)
            }
            _ => None,
        }
    }

    fn handle_request_section_command_key(&mut self, code: KeyCode) -> Option<bool> {
        match code {
            KeyCode::Char('b') if self.section == Section::Body => {
                self.editor.body_kind = self.editor.body_kind.next();
                self.edits.dirty = true;
                Some(true)
            }
            KeyCode::Char('n') if self.section.is_kv() => {
                self.add_kv_row();
                Some(true)
            }
            KeyCode::Char('d') if self.section.is_kv() => {
                self.delete_kv_row();
                Some(true)
            }
            _ => None,
        }
    }

    fn handle_request_kv_key(&mut self, code: KeyCode) -> Option<bool> {
        match code {
            KeyCode::Char('h') | KeyCode::Left if self.section.is_kv() => {
                self.edits.kv_on_value = false;
                Some(true)
            }
            KeyCode::Char('l') | KeyCode::Right if self.section.is_kv() => {
                self.edits.kv_on_value = true;
                Some(true)
            }
            KeyCode::Down | KeyCode::Char('j') => {
                self.move_request_cursor(1);
                Some(true)
            }
            KeyCode::Up | KeyCode::Char('k') => {
                self.move_request_cursor(-1);
                Some(true)
            }
            _ => None,
        }
    }

    fn handle_response_key(&mut self, code: KeyCode) -> Option<bool> {
        match code {
            KeyCode::Char(']') => {
                self.response_tab = self.response_tab.next();
                self.response_scroll = 0;
                Some(true)
            }
            KeyCode::Char('[') => {
                self.response_tab = self.response_tab.prev();
                self.response_scroll = 0;
                Some(true)
            }
            KeyCode::Down | KeyCode::Char('j') => {
                self.response_scroll = self.response_scroll.saturating_add(1);
                Some(true)
            }
            KeyCode::Up | KeyCode::Char('k') => {
                self.response_scroll = self.response_scroll.saturating_sub(1);
                Some(true)
            }
            _ => None,
        }
    }

    fn handle_scroll_key(&mut self, code: KeyCode, modifiers: KeyModifiers) -> Option<bool> {
        match (code, modifiers) {
            (KeyCode::PageDown, _) => {
                self.response_scroll = self.response_scroll.saturating_add(10);
                Some(true)
            }
            (KeyCode::PageUp, _) => {
                self.response_scroll = self.response_scroll.saturating_sub(10);
                Some(true)
            }
            (KeyCode::Char('d'), KeyModifiers::CONTROL) => {
                self.half_page(1);
                Some(true)
            }
            (KeyCode::Char('u'), KeyModifiers::CONTROL) => {
                self.half_page(-1);
                Some(true)
            }
            _ => None,
        }
    }

    fn save_with_status(&mut self) {
        if let Err(error) = self.save_current() {
            self.status = RunStatus::Failed(format!("save: {error}"));
        }
    }

    fn handle_insert_key(
        &mut self,
        code: KeyCode,
        _modifiers: KeyModifiers,
    ) -> Result<bool, TuiError> {
        match code {
            KeyCode::Esc => {
                self.mode = Mode::Normal;
                Ok(true)
            }
            KeyCode::Enter => {
                self.save_with_status();
                self.mode = Mode::Normal;
                Ok(true)
            }
            KeyCode::Backspace => {
                self.pop_in_active();
                Ok(true)
            }
            KeyCode::Char(ch) => {
                self.push_in_active(ch);
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    /// Second key of the `Ctrl-W` focus chord (vim window style).
    /// `h`/`l` left-right, `j`/`k` down-up across the stacked right panes,
    /// `w` cycles like Tab. Any other key just ends the chord.
    fn handle_focus_chord(&mut self, code: KeyCode) {
        match code {
            KeyCode::Char('h') | KeyCode::Left => self.focus = Focus::Tree,
            KeyCode::Char('k') | KeyCode::Up | KeyCode::Char('l') | KeyCode::Right => {
                self.focus = Focus::Request;
            }
            KeyCode::Char('j') | KeyCode::Down => self.focus = Focus::Response,
            KeyCode::Char('w') => self.focus_next(),
            _ => {}
        }
        self.refresh_live_theme();
    }

    /// `:` command line. Esc cancels, Enter executes, printable chars edit.
    async fn handle_command_key(&mut self, code: KeyCode) -> Result<bool, TuiError> {
        match code {
            KeyCode::Esc => {
                self.mode = Mode::Normal;
                self.command.clear();
                Ok(true)
            }
            KeyCode::Enter => {
                self.execute_command().await?;
                Ok(true)
            }
            KeyCode::Backspace => {
                self.command.pop();
                Ok(true)
            }
            KeyCode::Char(ch) => {
                self.command.push(ch);
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    /// Executes the `:` buffer and returns to Normal mode. Command set is
    /// vim grammar, not aliases: `w`/`q`/`wq`, `send`, `theme`, `history`,
    /// `sql`, `env`, `help`. Bare `:theme` toggles Graphite ↔ Porcelain.
    async fn execute_command(&mut self) -> Result<(), TuiError> {
        let (name, arg) = self.take_command();
        if self.execute_file_verb(&name, &arg) {
            return Ok(());
        }
        if self.execute_control_verb(&name, &arg).await? {
            return Ok(());
        }
        if self.execute_open_verb(&name, &arg) {
            return Ok(());
        }
        if self.execute_theme_verb(&name, &arg) {
            return Ok(());
        }
        if self.execute_env_verb(&name, &arg) {
            return Ok(());
        }
        if !name.is_empty() {
            self.status = RunStatus::Failed(format!("unknown command :{name}"));
        }
        Ok(())
    }

    fn take_command(&mut self) -> (String, String) {
        let input = self.command.trim().to_string();
        self.command.clear();
        self.mode = Mode::Normal;
        let (name, arg) = match input.split_once(char::is_whitespace) {
            Some((name, rest)) => (name, rest.trim()),
            None => (input.as_str(), ""),
        };
        let canonical = command_canonical(name);
        (canonical.to_owned(), arg.to_owned())
    }

    fn execute_file_verb(&mut self, name: &str, _arg: &str) -> bool {
        match name {
            "q" => self.should_quit = true,
            "w" => self.save_with_status(),
            "wq" => {
                self.save_with_status();
                self.should_quit = true;
            }
            _ => return false,
        }
        true
    }

    async fn execute_control_verb(&mut self, name: &str, _arg: &str) -> Result<bool, TuiError> {
        match name {
            "send" => self.run_selected().await?,
            "help" => {
                self.data_overlay = None;
                self.nav.help_open = true;
            }
            _ => return Ok(false),
        }
        Ok(true)
    }

    fn execute_open_verb(&mut self, name: &str, arg: &str) -> bool {
        match name {
            "open" => {
                if arg.is_empty() {
                    self.show_open_picker(PickerMode::All);
                } else {
                    self.request_open(Self::expand_home(arg));
                }
            }
            "recent" => self.show_open_picker(PickerMode::RecentOnly),
            "history" => self.show_history(),
            "sql" => self.show_sql(arg),
            _ => return false,
        }
        true
    }

    fn execute_theme_verb(&mut self, name: &str, arg: &str) -> bool {
        if name != "theme" {
            return false;
        }
        match arg {
            "" | "toggle" => {
                self.theme_state = self.theme_state.toggle();
                self.custom_theme = None;
            }
            "graphite" | "dark" => {
                self.theme_state =
                    Theme::new(Appearance::Dark).with_depth(self.theme_state.depth());
                self.custom_theme = None;
            }
            "porcelain" | "light" => {
                self.theme_state =
                    Theme::new(Appearance::Light).with_depth(self.theme_state.depth());
                self.custom_theme = None;
            }
            other => self.apply_theme_file(other),
        }
        true
    }

    fn execute_env_verb(&mut self, name: &str, arg: &str) -> bool {
        if name != "env" {
            return false;
        }
        if arg.is_empty() {
            self.show_env_overlay();
        } else if arg.eq_ignore_ascii_case("none") {
            self.active_environment = None;
        } else if let Some(index) = self
            .environments
            .iter()
            .position(|entry| entry.name.eq_ignore_ascii_case(arg))
        {
            self.active_environment = Some(index);
        } else {
            self.status = RunStatus::Failed(format!("no environment named {arg}"));
        }
        true
    }

    /// `?` help overlay: any of Esc/q/?/Enter closes it.
    fn handle_help_key(&mut self, code: KeyCode) -> Result<bool, TuiError> {
        match code {
            KeyCode::Esc | KeyCode::Enter | KeyCode::Char('q') | KeyCode::Char('?') => {
                self.nav.help_open = false;
                Ok(true)
            }
            _ => Ok(true),
        }
    }

    /// `:history` / `:sql` overlay: Esc/q/Enter closes it.
    fn handle_data_overlay_key(&mut self, code: KeyCode) -> Result<bool, TuiError> {
        match code {
            KeyCode::Esc | KeyCode::Enter | KeyCode::Char('q') => {
                self.data_overlay = None;
                Ok(true)
            }
            _ => Ok(true),
        }
    }

    // ── `:env` overlay (Facet rest 5) ─────────────────────────────────
    //
    // Metadata only: the list comes from `MachineStore::environments`,
    // which never returns values. `a`/`e` open the set form (environment
    // → name → secret? → value, secret values masked), `d` deletes after
    // a `y` confirm. The value is passed to the machine store and dropped;
    // it is never rendered after entry.

    fn show_env_overlay(&mut self) {
        match self.open_lattice() {
            Ok(None) => self.open_data_overlay(
                " env ",
                vec!["No Lattice store found; run a request first.".to_string()],
            ),
            Err(error) => {
                self.status = RunStatus::Failed(format!("env: {error}"));
            }
            Ok(Some(store)) => {
                let workspace_id = store.workspace_id().to_string();
                match self.list_env(&workspace_id) {
                    Ok(rows) => {
                        self.nav.help_open = false;
                        self.data_overlay = None;
                        self.history_grid = None;
                        self.env_overlay = Some(EnvOverlay::new(workspace_id, rows));
                    }
                    Err(error) => {
                        self.status = RunStatus::Failed(format!("env: {error}"));
                    }
                }
            }
        }
    }

    fn env_machine(&self) -> Result<MachineStore, String> {
        match &self.machine_dir {
            Some(dir) => {
                std::fs::create_dir_all(dir).map_err(|error| error.to_string())?;
                MachineStore::open_at(&dir.join(lattice::DB_FILE), &LatticeConfig::default())
                    .map_err(|error| error.to_string())
            }
            None => {
                MachineStore::open(&LatticeConfig::default()).map_err(|error| error.to_string())
            }
        }
    }

    fn list_env(&self, workspace_id: &str) -> Result<Vec<EnvironmentRow>, String> {
        self.env_machine()?
            .environments(workspace_id)
            .map_err(|error| error.to_string())
    }

    fn refresh_env_overlay(&mut self) {
        let Some(workspace_id) = self
            .env_overlay
            .as_ref()
            .map(|overlay| overlay.workspace_id.clone())
        else {
            return;
        };
        match self.list_env(&workspace_id) {
            Ok(rows) => {
                if let Some(overlay) = self.env_overlay.as_mut() {
                    overlay.rows = rows;
                    overlay.clamp_selection();
                }
            }
            Err(error) => {
                self.status = RunStatus::Failed(format!("env: {error}"));
            }
        }
    }

    fn handle_env_overlay_key(
        &mut self,
        code: KeyCode,
        modifiers: KeyModifiers,
    ) -> Result<bool, TuiError> {
        let form_open = self
            .env_overlay
            .as_ref()
            .is_some_and(|overlay| overlay.form.is_some());
        if form_open {
            return self.handle_env_form_key(code);
        }
        self.env_confirm_key(code);
        if self.env_gg_key(code) {
            return Ok(true);
        }
        if self.env_close_key(code) {
            return Ok(true);
        }
        self.env_nav_key(code, modifiers);
        self.env_verb_key(code);
        Ok(true)
    }

    fn env_confirm_key(&mut self, code: KeyCode) {
        let Some(overlay) = self.env_overlay.as_mut() else {
            return;
        };
        if !overlay.confirm_delete {
            return;
        }
        overlay.confirm_delete = false;
        let confirmed = matches!(code, KeyCode::Char('y' | 'Y'));
        if confirmed {
            self.env_delete_selected();
        }
    }

    fn env_gg_key(&mut self, code: KeyCode) -> bool {
        let Some(overlay) = self.env_overlay.as_mut() else {
            return false;
        };
        if !overlay.g_pending {
            return false;
        }
        overlay.g_pending = false;
        match code {
            KeyCode::Char('g') => {
                overlay.selected = 0;
                overlay.notice = None;
                true
            }
            KeyCode::Char('G') => {
                overlay.selected = overlay.rows.len().saturating_sub(1);
                overlay.notice = None;
                true
            }
            KeyCode::Esc => true,
            _ => false,
        }
    }

    fn env_close_key(&mut self, code: KeyCode) -> bool {
        if matches!(code, KeyCode::Esc | KeyCode::Char('q')) {
            self.env_overlay = None;
            return true;
        }
        false
    }

    fn env_nav_key(&mut self, code: KeyCode, modifiers: KeyModifiers) {
        if self.env_jump_key(code) {
            return;
        }
        let rows = half_page_rows(&self.viewports.env);
        let Some(overlay) = self.env_overlay.as_mut() else {
            return;
        };
        match (code, modifiers) {
            (KeyCode::Char('j') | KeyCode::Down, _) => overlay.move_selection(1),
            (KeyCode::Char('k') | KeyCode::Up, _) => overlay.move_selection(-1),
            (KeyCode::Char('d'), KeyModifiers::CONTROL) => overlay.move_selection(rows),
            (KeyCode::Char('u'), KeyModifiers::CONTROL) => overlay.move_selection(-rows),
            _ => {}
        }
    }

    fn env_jump_key(&mut self, code: KeyCode) -> bool {
        let Some(overlay) = self.env_overlay.as_mut() else {
            return false;
        };
        match code {
            KeyCode::Char('G') => {
                overlay.selected = overlay.rows.len().saturating_sub(1);
                overlay.notice = None;
            }
            KeyCode::Char('g') => overlay.g_pending = true,
            _ => return false,
        }
        true
    }

    fn env_verb_key(&mut self, code: KeyCode) -> bool {
        match code {
            KeyCode::Char('a') => {
                self.env_form_start(FormStart::New);
                true
            }
            KeyCode::Char('e') | KeyCode::Enter => {
                self.env_form_start(FormStart::Edit);
                true
            }
            KeyCode::Char('d') => {
                self.begin_env_delete();
                true
            }
            _ => false,
        }
    }

    fn begin_env_delete(&mut self) {
        let Some(overlay) = self.env_overlay.as_mut() else {
            return;
        };
        if overlay.rows.is_empty() {
            overlay.notice = Some("nothing to delete".to_string());
        } else {
            overlay.confirm_delete = true;
        }
    }

    /// Opens the set form. `FormStart::Edit` targets the selected row (secret
    /// flag prefilled, straight to the secret step); otherwise the form starts
    /// at the environment step with the active environment prefilled.
    fn env_form_start(&mut self, start: FormStart) {
        let active = self
            .active_environment
            .and_then(|index| self.environments.get(index))
            .map(|entry| entry.name.clone());
        let Some(overlay) = self.env_overlay.as_mut() else {
            return;
        };
        let form = match start {
            FormStart::Edit => {
                let Some(row) = overlay.rows.get(overlay.selected) else {
                    overlay.notice = Some("nothing to edit".to_string());
                    return;
                };
                EnvForm {
                    step: EnvFormStep::Secret,
                    environment: row.name.clone(),
                    name: row.key.clone(),
                    secret: row.secret,
                    input: String::new(),
                }
            }
            FormStart::New => EnvForm {
                step: EnvFormStep::Environment,
                input: active.unwrap_or_default(),
                environment: String::new(),
                name: String::new(),
                secret: false,
            },
        };
        overlay.form = Some(form);
        overlay.notice = None;
    }

    fn handle_env_form_key(&mut self, code: KeyCode) -> Result<bool, TuiError> {
        let action = {
            let Some(overlay) = self.env_overlay.as_mut() else {
                return Ok(true);
            };
            let Some(form) = overlay.form.as_mut() else {
                return Ok(true);
            };
            env_form_key_action(form, code)
        };
        match action {
            EnvFormAction::Cancel => {
                if let Some(overlay) = self.env_overlay.as_mut() {
                    overlay.form = None;
                }
            }
            EnvFormAction::Submit => self.env_form_submit(),
            EnvFormAction::Reject(message) => {
                if let Some(overlay) = self.env_overlay.as_mut() {
                    overlay.notice = Some(message.to_string());
                }
            }
            EnvFormAction::Next | EnvFormAction::Ignore => {}
        }
        Ok(true)
    }

    /// Writes the form's value to the machine store. The value leaves the
    /// form buffer for `set_environment` and is never shown again.
    fn env_form_submit(&mut self) {
        let Some((workspace_id, form)) = self.env_overlay.as_mut().and_then(|overlay| {
            let form = overlay.form.take()?;
            Some((overlay.workspace_id.clone(), form))
        }) else {
            return;
        };
        let config = SecretConfig::from_env().map_err(|error| error.to_string());
        if let Err(error) = secret_available(&form, config) {
            self.status = RunStatus::Failed(format!("env: {error}"));
            return;
        }
        let value = form.input.clone();
        let entry = EnvEntry::new(
            &workspace_id,
            &form.environment,
            &form.name,
            environment_value(&form, &value),
        );
        let result = self
            .env_machine()
            .and_then(|m| m.set_environment(entry).map_err(|e| e.to_string()));
        drop(value);
        match result {
            Ok(()) => {
                if let Some(overlay) = self.env_overlay.as_mut() {
                    overlay.notice = Some(env_form_note(&form));
                }
                self.refresh_env_overlay();
            }
            Err(error) => {
                self.status = RunStatus::Failed(format!("env: {error}"));
            }
        }
    }

    fn env_delete_selected(&mut self) {
        let Some((workspace_id, environment, name)) =
            self.env_overlay.as_ref().and_then(|overlay| {
                overlay.rows.get(overlay.selected).map(|row| {
                    (
                        overlay.workspace_id.clone(),
                        row.name.clone(),
                        row.key.clone(),
                    )
                })
            })
        else {
            return;
        };
        let result = self.env_machine().and_then(|machine| {
            machine
                .delete_environment(&workspace_id, &environment, &name)
                .map_err(|error| error.to_string())
        });
        match result {
            Ok(_) => {
                if let Some(overlay) = self.env_overlay.as_mut() {
                    overlay.notice = Some(format!("{environment}/{name} deleted"));
                }
                self.refresh_env_overlay();
            }
            Err(error) => {
                self.status = RunStatus::Failed(format!("env: {error}"));
            }
        }
    }

    fn jump_home(&mut self) {
        match self.focus {
            Focus::Tree => {
                self.tree.select_first();
                self.refresh_editor_from_selection();
            }
            Focus::Request => {
                self.request_focus = RequestFocus::Url;
                self.kv_index = 0;
            }
            Focus::Response => self.response_scroll = 0,
        }
    }

    /// `ctrl+d` / `ctrl+u`: half-page in the focused pane. Tree and
    /// request move the cursor; the response pane scrolls.
    fn half_page(&mut self, direction: isize) {
        match self.focus {
            Focus::Tree => {
                let rows = half_page_rows(&self.viewports.tree);
                self.tree.move_selection(rows * direction);
                self.refresh_editor_from_selection();
            }
            Focus::Request => {
                let rows = half_page_rows(&self.viewports.request);
                self.move_request_cursor(rows * direction);
            }
            Focus::Response => {
                let rows = u16::try_from(half_page_rows(&self.viewports.response)).unwrap_or(0);
                self.response_scroll = if direction > 0 {
                    self.response_scroll.saturating_add(rows)
                } else {
                    self.response_scroll.saturating_sub(rows)
                };
            }
        }
    }

    fn jump_end(&mut self) {
        match self.focus {
            Focus::Tree => {
                self.tree.select_last();
                self.refresh_editor_from_selection();
            }
            Focus::Request => {
                self.request_focus = RequestFocus::Editor;
                let len = self.kv_len();
                if len > 0 {
                    self.kv_index = len - 1;
                }
            }
            Focus::Response => self.response_scroll = 10_000,
        }
    }

    fn open_data_overlay(&mut self, title: impl Into<String>, lines: Vec<String>) {
        self.nav.help_open = false;
        self.data_overlay = Some((title.into(), lines));
    }

    fn workspace_root(&self) -> Option<PathBuf> {
        let source = self.loaded.as_ref()?.source_path()?;
        if source.is_dir() {
            Some(source.to_path_buf())
        } else {
            Some(
                source
                    .parent()
                    .filter(|parent| !parent.as_os_str().is_empty())
                    .unwrap_or_else(|| Path::new("."))
                    .to_path_buf(),
            )
        }
    }

    /// Expands a leading `~` so `:open ~/work/api.yml` behaves like the shell.
    fn expand_home(raw: &str) -> PathBuf {
        let Some(rest) = raw.strip_prefix('~') else {
            return PathBuf::from(raw);
        };
        let Some(home) = std::env::home_dir() else {
            return PathBuf::from(raw);
        };
        match rest.strip_prefix('/') {
            Some(tail) => home.join(tail),
            None if rest.is_empty() => home,
            // `~other/...` is another user's home; leave it for the OS to reject.
            None => PathBuf::from(raw),
        }
    }

    /// Turns a remembered or typed path into something `load_workspace`
    /// accepts.
    ///
    /// The machine store remembers a workspace by its *root* directory, which
    /// is all `facet replay` needs. But a bundled collection whose file is not
    /// named `opencollection.yml` cannot be loaded from that directory alone,
    /// so a recents row would be dead on Enter. Resolve the directory to the
    /// single collection file inside it when that is unambiguous; otherwise
    /// hand the path back untouched and let `load_workspace` report why.
    fn resolve_collection(path: &Path) -> PathBuf {
        if !path.is_dir() {
            return path.to_path_buf();
        }
        if path.join("opencollection.yml").is_file() || path.join("opencollection.yaml").is_file() {
            return path.to_path_buf();
        }
        let Ok(entries) = std::fs::read_dir(path) else {
            return path.to_path_buf();
        };
        let mut candidates: Vec<PathBuf> = entries
            .flatten()
            .map(|entry| entry.path())
            .filter(|candidate| {
                candidate.is_file()
                    && candidate
                        .extension()
                        .and_then(|ext| ext.to_str())
                        .is_some_and(|ext| {
                            ext.eq_ignore_ascii_case("yml") || ext.eq_ignore_ascii_case("yaml")
                        })
            })
            .collect();
        candidates.sort();
        match candidates.len() {
            1 => candidates.remove(0),
            _ => path.to_path_buf(),
        }
    }

    /// Shortens a path for chrome: relative to the cwd when it is below it,
    /// else `~`-prefixed, else absolute.
    fn shorten_path(path: &Path) -> String {
        if let Ok(cwd) = std::env::current_dir()
            && let Ok(relative) = path.strip_prefix(&cwd)
            && !relative.as_os_str().is_empty()
        {
            return relative.display().to_string();
        }
        if let Some(home) = std::env::home_dir()
            && let Ok(relative) = path.strip_prefix(&home)
        {
            return format!("~/{}", relative.display());
        }
        path.display().to_string()
    }

    /// Path of the collection currently mounted, shortened for the title bar.
    #[must_use]
    pub(crate) fn collection_path_short(&self) -> Option<String> {
        self.loaded
            .as_ref()
            .and_then(LoadedWorkspace::source_path)
            .map(Self::shorten_path)
    }

    /// Recents from the machine store, newest first. The machine store is the
    /// cross-workspace registry `facet` already writes on every recorded run
    /// (handoff two-store law), so recents need no new state of their own.
    /// Paths that no longer exist are dropped rather than offered.
    fn recent_entries(&self) -> Vec<OpenEntry> {
        let Ok(machine) = self.env_machine() else {
            return Vec::new();
        };
        let Ok(rows) = machine.workspaces() else {
            return Vec::new();
        };
        let current = self.workspace_root();
        rows.into_iter()
            .map(|row| PathBuf::from(row.path))
            .filter(|path| path.exists())
            .filter(|path| current.as_ref() != Some(path))
            .map(|path| Self::resolve_collection(&path))
            .map(|path| OpenEntry {
                label: Self::shorten_path(&path),
                path,
                origin: OpenOrigin::Recent,
            })
            .collect()
    }

    /// One-level scan of the current directory for things `load_workspace`
    /// accepts: `*.yml`/`*.yaml` files, and subdirectories holding an
    /// `opencollection.yml`. Depth stays at one so `:open` is predictable and
    /// cheap in a large tree.
    fn nearby_entries() -> Vec<OpenEntry> {
        let Ok(cwd) = std::env::current_dir() else {
            return Vec::new();
        };
        Self::nearby_entries_in(&cwd)
    }

    fn nearby_entries_in(cwd: &Path) -> Vec<OpenEntry> {
        fn is_root(dir: &Path) -> bool {
            dir.join("opencollection.yml").is_file() || dir.join("opencollection.yaml").is_file()
        }

        let mut found = Vec::new();
        if is_root(cwd) {
            found.push(cwd.to_path_buf());
        }
        let Ok(entries) = std::fs::read_dir(cwd) else {
            return Vec::new();
        };
        let mut paths: Vec<PathBuf> = entries.flatten().map(|entry| entry.path()).collect();
        paths.sort();
        for path in paths {
            if path.is_dir() {
                if is_root(&path) {
                    found.push(path);
                }
                continue;
            }
            let is_yaml = path
                .extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| {
                    ext.eq_ignore_ascii_case("yml") || ext.eq_ignore_ascii_case("yaml")
                });
            if is_yaml {
                found.push(path);
            }
        }
        found
            .into_iter()
            .map(|path| OpenEntry {
                label: Self::shorten_path(&path),
                path,
                origin: OpenOrigin::Nearby,
            })
            .collect()
    }

    /// Opens the `:open` picker. `PickerMode::RecentOnly` is the `:recent`
    /// entry point.
    fn show_open_picker(&mut self, mode: PickerMode) {
        let mut rows = self.recent_entries();
        if mode == PickerMode::All {
            let seen: Vec<PathBuf> = rows.iter().map(|row| row.path.clone()).collect();
            rows.extend(
                Self::nearby_entries()
                    .into_iter()
                    .filter(|entry| !seen.contains(&entry.path)),
            );
        }
        let mut picker = OpenPicker::new(rows, mode);
        if picker.rows.is_empty() {
            picker.notice = Some(if mode == PickerMode::RecentOnly {
                "no recent collections yet".to_string()
            } else {
                "nothing to open here — try `:open <path>`".to_string()
            });
        }
        self.nav.help_open = false;
        self.data_overlay = None;
        self.history_grid = None;
        self.env_overlay = None;
        self.open_picker = Some(picker);
    }

    /// Records a mounted collection in the machine store so it shows up under
    /// `:recent` next time. Only workspaces that already have a store get an
    /// id, so browsing never creates a `.facet/` directory as a side effect.
    fn remember_recent(&self) {
        let Some(root) = self.workspace_root() else {
            return;
        };
        let Ok(Some(store)) = WorkspaceStore::open_existing(&root, LatticeConfig::default()) else {
            return;
        };
        let Ok(machine) = self.env_machine() else {
            return;
        };
        let name = self.collection_name().map(str::to_string);
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |elapsed| {
                i64::try_from(elapsed.as_millis()).unwrap_or(i64::MAX)
            });
        drop(machine.touch_workspace(store.workspace_id(), store.root(), name.as_deref(), now));
    }

    /// Mounts `path` in place, without quitting the TUI (TUI-01).
    ///
    /// A failed load leaves the current collection mounted: a typo in `:open`
    /// must not cost the operator their seated workspace.
    fn open_path(&mut self, path: &Path) {
        let path = &Self::resolve_collection(path);
        match load_workspace(path) {
            Ok(loaded) => {
                self.remount(loaded);
                let shown = self
                    .collection_path_short()
                    .unwrap_or_else(|| path.display().to_string());
                self.status = RunStatus::Idle;
                self.remember_recent();
                self.open_picker = None;
                self.open_confirm = None;
                self.notice_opened(&shown);
            }
            Err(error) => {
                let message = format!("open failed: {error}");
                match self.open_picker.as_mut() {
                    Some(picker) => picker.notice = Some(message),
                    None => self.status = RunStatus::Failed(message),
                }
                self.open_confirm = None;
            }
        }
    }

    fn notice_opened(&mut self, shown: &str) {
        self.response_origin = Some(format!("opened {shown}"));
    }

    /// Swaps the mounted collection and clears everything scoped to the old
    /// one. The workspace Lattice is resolved from `loaded` on every access
    /// (`workspace_root`), so dropping the old view is what actually prevents
    /// one collection's runs showing under another (TUI-02).
    fn remount(&mut self, loaded: LoadedWorkspace) {
        // Last line of defence for run bleed. `request_open` refuses while a
        // send is in flight, but a completion that is already queued on the
        // channel would otherwise be drained by the event loop *after* the swap
        // and applied to a collection that never issued it. Cancel and drop the
        // channels here so no result can survive the remount.
        self.abandon_run();
        self.adopt(loaded);
        // Run state belongs to the collection that produced it.
        self.response = None;
        self.response_origin = None;
        self.response_scroll = 0;
        self.response_tab = ResponseTab::Pretty;
        self.last_recording = None;
        self.status = RunStatus::Idle;
        // Overlays are views onto the old workspace store.
        self.history_grid = None;
        self.data_overlay = None;
        self.env_overlay = None;
        self.nav.help_open = false;
        // The editor was refreshed from the new selection by `adopt`.
        self.edits.dirty = false;
        self.input.searching = false;
        self.mode = Mode::Normal;
        self.focus = Focus::Tree;
        self.section = Section::Path;
        self.request_focus = RequestFocus::Url;
        self.nav.g_pending = false;
        self.nav.ctrl_w_pending = false;
    }

    /// `:open` / `:recent` entry point. Refuses mid-run so an in-flight send
    /// cannot record into a store the operator has already navigated away
    /// from, and routes through a confirm when the editor is dirty.
    fn request_open(&mut self, path: PathBuf) {
        // Guard on the live channels, not `RunStatus::Running`: tree navigation
        // resets the status while the background task keeps running, so a
        // status check here would wave a mid-flight send straight through.
        if self.is_in_flight() {
            // Esc only signals the task; `pending` outlives `cancel` until the
            // run actually reports, so the message must not imply that one
            // keypress clears the way (PM ruling 2026-09-11: keep `cancel_run`
            // semantics, fix the wording).
            let message =
                "a run is in flight — Esc to cancel, then wait for it to finish".to_string();
            match self.open_picker.as_mut() {
                Some(picker) => picker.notice = Some(message),
                None => self.status = RunStatus::Failed(message),
            }
            return;
        }
        if self.edits.dirty {
            self.open_picker = None;
            self.open_confirm = Some(path);
            return;
        }
        self.open_path(&path);
    }

    /// `:open` picker keys, mirroring the `:history` grid grammar.
    fn handle_open_picker_key(
        &mut self,
        code: KeyCode,
        modifiers: KeyModifiers,
    ) -> Result<bool, TuiError> {
        if self.open_picker_edit_key(code, modifiers) {
            return Ok(true);
        }
        let action = {
            let Some(picker) = self.open_picker.as_ref() else {
                return Ok(true);
            };
            open_picker_command(picker, code)
        };
        match action {
            OpenAction::Ignored => {}
            OpenAction::Close => self.open_picker = None,
            OpenAction::Refresh(mode) => self.show_open_picker(mode),
            OpenAction::Open(path) => self.request_open(path),
        }
        Ok(true)
    }

    fn open_picker_edit_key(&mut self, code: KeyCode, modifiers: KeyModifiers) -> bool {
        self.open_picker_filter_key(code)
            || self.open_picker_gg_key(code)
            || self.open_picker_nav_key(code, modifiers)
    }

    fn open_picker_filter_key(&mut self, code: KeyCode) -> bool {
        let Some(picker) = self.open_picker.as_mut() else {
            return false;
        };
        if !picker.filtering {
            return false;
        }
        match code {
            KeyCode::Esc => {
                picker.filtering = false;
                picker.filter.clear();
                picker.clamp_selection();
            }
            KeyCode::Enter => picker.filtering = false,
            KeyCode::Backspace => {
                picker.filter.pop();
                picker.clamp_selection();
            }
            KeyCode::Char(ch) if !ch.is_control() => {
                picker.filter.push(ch);
                picker.selected = 0;
            }
            _ => {}
        }
        true
    }

    fn open_picker_gg_key(&mut self, code: KeyCode) -> bool {
        let Some(picker) = self.open_picker.as_mut() else {
            return false;
        };
        if !picker.g_pending {
            return false;
        }
        picker.g_pending = false;
        match code {
            KeyCode::Char('g') => {
                picker.selected = 0;
                picker.notice = None;
                true
            }
            KeyCode::Char('G') => {
                picker.selected = picker.visible_indices().len().saturating_sub(1);
                picker.notice = None;
                true
            }
            _ => false,
        }
    }

    fn open_picker_nav_key(&mut self, code: KeyCode, modifiers: KeyModifiers) -> bool {
        if self.open_picker_jump_key(code) {
            return true;
        }
        let Some(picker) = self.open_picker.as_mut() else {
            return false;
        };
        match (code, modifiers) {
            (KeyCode::Char('j') | KeyCode::Down, _) => picker.move_selection(1),
            (KeyCode::Char('k') | KeyCode::Up, _) => picker.move_selection(-1),
            (KeyCode::Char('d'), KeyModifiers::CONTROL) => picker.move_selection(5),
            (KeyCode::Char('u'), KeyModifiers::CONTROL) => picker.move_selection(-5),
            (KeyCode::Char('/'), _) => {
                picker.filtering = true;
                picker.filter.clear();
                picker.selected = 0;
            }
            _ => return false,
        }
        true
    }

    fn open_picker_jump_key(&mut self, code: KeyCode) -> bool {
        let Some(picker) = self.open_picker.as_mut() else {
            return false;
        };
        match code {
            KeyCode::Char('g') => picker.g_pending = true,
            KeyCode::Char('G') => {
                picker.selected = picker.visible_indices().len().saturating_sub(1);
                picker.notice = None;
            }
            _ => return false,
        }
        true
    }

    /// Dirty-buffer confirm (TUI-02). `w` writes first, `y` discards, anything
    /// else keeps the operator where they are — the safe default.
    fn handle_open_confirm_key(&mut self, code: KeyCode) -> Result<bool, TuiError> {
        let Some(path) = self.open_confirm.clone() else {
            return Ok(true);
        };
        match code {
            KeyCode::Char('y') | KeyCode::Char('Y') => {
                self.open_confirm = None;
                self.open_path(&path);
            }
            KeyCode::Char('w') | KeyCode::Char('W') => {
                if let Err(error) = self.save_current() {
                    self.open_confirm = None;
                    self.status = RunStatus::Failed(format!("save: {error}"));
                    return Ok(true);
                }
                self.open_confirm = None;
                self.open_path(&path);
            }
            KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => {
                self.open_confirm = None;
            }
            _ => {}
        }
        Ok(true)
    }

    fn open_lattice(&self) -> Result<Option<WorkspaceStore>, String> {
        let Some(root) = self.workspace_root() else {
            return Ok(None);
        };
        WorkspaceStore::open_existing(&root, LatticeConfig::default())
            .map_err(|error| error.to_string())
    }

    fn show_history(&mut self) {
        match self.open_lattice() {
            Ok(None) => self.open_data_overlay(
                " history ",
                vec!["No Lattice store found; run a request first.".to_string()],
            ),
            Err(error) => {
                self.status = RunStatus::Failed(format!("history: {error}"));
            }
            Ok(Some(store)) => {
                let Some(root) = self.workspace_root() else {
                    self.status = RunStatus::Failed("history: store went away".to_string());
                    return;
                };
                match Self::query_history(&store, HistoryScope::All) {
                    Ok(rows) => {
                        self.nav.help_open = false;
                        self.data_overlay = None;
                        self.history_grid = Some(HistoryGrid::new(root, rows));
                        self.refresh_sparkline();
                    }
                    Err(error) => {
                        self.status = RunStatus::Failed(format!("history: {error}"));
                    }
                }
            }
        }
    }

    fn query_history(
        store: &WorkspaceStore,
        scope: HistoryScope,
    ) -> Result<Vec<RunRow>, lattice::LatticeError> {
        Self::query_history_with(store, scope, facet_record::session_from_env())
    }

    fn query_history_with(
        store: &WorkspaceStore,
        scope: HistoryScope,
        session: Option<String>,
    ) -> Result<Vec<RunRow>, lattice::LatticeError> {
        store.history(&HistoryQuery {
            limit: 50,
            session_id: match scope {
                HistoryScope::All => None,
                HistoryScope::Session => session,
            },
            ..HistoryQuery::default()
        })
    }

    /// Re-runs the grid query after the `s` session toggle, preserving the
    /// `/` filter and clamping the selection.
    fn refresh_history_grid(&mut self) {
        let Some((root, scope)) = self.history_scope() else {
            return;
        };
        match Self::load_history_rows(&root, scope) {
            Ok(Some(rows)) => self.apply_history_rows(rows),
            Ok(None) => {
                self.history_grid = None;
                self.status = RunStatus::Failed("history: store went away".to_string());
            }
            Err(error) => {
                self.status = RunStatus::Failed(format!("history: {error}"));
            }
        }
    }

    fn history_scope(&self) -> Option<(PathBuf, HistoryScope)> {
        let grid = self.history_grid.as_ref()?;
        let scope = if grid.session_only {
            HistoryScope::Session
        } else {
            HistoryScope::All
        };
        Some((grid.root.clone(), scope))
    }

    fn load_history_rows(
        root: &Path,
        scope: HistoryScope,
    ) -> Result<Option<Vec<RunRow>>, lattice::LatticeError> {
        let Some(store) = WorkspaceStore::open_existing(root, LatticeConfig::default())? else {
            return Ok(None);
        };
        Self::query_history(&store, scope).map(Some)
    }

    fn apply_history_rows(&mut self, rows: Vec<RunRow>) {
        if let Some(grid) = self.history_grid.as_mut() {
            grid.rows = rows;
            grid.clamp_selection();
        }
    }

    /// Runs the last-≤24-statuses query for the focused row's selector.
    /// No-op when the grid is closed or the focused selector is unchanged,
    /// so callers can invoke it after every grid key without thinking.
    fn refresh_sparkline(&mut self) {
        let Some(grid) = self.history_grid.as_ref() else {
            return;
        };
        let selector = grid.selected_row().map(|row| row.request_path.clone());
        if selector == grid.sparkline_selector {
            return;
        }
        let Some(selector) = selector else {
            if let Some(grid) = self.history_grid.as_mut() {
                grid.sparkline.clear();
                grid.sparkline_selector = None;
            }
            return;
        };
        let root = grid.root.clone();
        let scope = if grid.session_only {
            HistoryScope::Session
        } else {
            HistoryScope::All
        };
        let statuses = sparkline_statuses(&root, &selector, scope);
        if let Some(grid) = self.history_grid.as_mut() {
            grid.sparkline = statuses;
            grid.sparkline_selector = Some(selector);
        }
    }

    /// Normal-mode keys while the `:history` grid is open. Esc closes the
    /// grid (or exits the `/` input); it never quits the app.
    fn handle_history_key(
        &mut self,
        code: KeyCode,
        modifiers: KeyModifiers,
    ) -> Result<bool, TuiError> {
        let consumed = self.handle_history_key_inner(code, modifiers)?;
        // Paint follows the focus; no-op unless the focused selector moved.
        self.refresh_sparkline();
        Ok(consumed)
    }

    fn handle_history_key_inner(
        &mut self,
        code: KeyCode,
        modifiers: KeyModifiers,
    ) -> Result<bool, TuiError> {
        if self.history_filter_key(code) {
            return Ok(true);
        }
        if self.history_gg_key(code) {
            return Ok(true);
        }
        if self.history_toggle_key(code, modifiers) {
            return Ok(true);
        }
        self.history_nav_key(code);
        self.history_row_key(code);
        Ok(true)
    }

    fn history_filter_key(&mut self, code: KeyCode) -> bool {
        let Some(grid) = self.history_grid.as_mut() else {
            return false;
        };
        if !grid.filtering {
            return false;
        }
        match code {
            KeyCode::Esc => {
                grid.filtering = false;
                grid.filter.clear();
                grid.clamp_selection();
            }
            KeyCode::Enter => grid.filtering = false,
            KeyCode::Backspace => {
                grid.filter.pop();
                grid.selected = 0;
            }
            KeyCode::Char(ch) if !ch.is_control() => {
                grid.filter.push(ch);
                grid.selected = 0;
            }
            _ => {}
        }
        true
    }

    fn history_gg_key(&mut self, code: KeyCode) -> bool {
        let Some(grid) = self.history_grid.as_mut() else {
            return false;
        };
        if !grid.g_pending {
            return false;
        }
        grid.g_pending = false;
        match code {
            KeyCode::Char('g') => {
                grid.selected = 0;
                grid.notice = None;
                true
            }
            KeyCode::Char('G') => {
                let len = grid.visible_indices().len();
                grid.selected = len.saturating_sub(1);
                grid.notice = None;
                true
            }
            KeyCode::Esc => true,
            _ => false,
        }
    }

    fn history_toggle_key(&mut self, code: KeyCode, modifiers: KeyModifiers) -> bool {
        match (code, modifiers) {
            (KeyCode::Char('d'), KeyModifiers::CONTROL) => {
                self.history_move_half_page(1);
                true
            }
            (KeyCode::Char('u'), KeyModifiers::CONTROL) => {
                self.history_move_half_page(-1);
                true
            }
            (KeyCode::Char('s'), _) => {
                self.toggle_history_session();
                true
            }
            _ => false,
        }
    }

    fn history_move_half_page(&mut self, direction: isize) {
        let rows = half_page_rows(&self.viewports.grid);
        if let Some(grid) = self.history_grid.as_mut() {
            grid.move_selection(rows * direction);
        }
    }

    fn toggle_history_session(&mut self) {
        if facet_record::session_from_env().is_some() {
            self.toggle_history_session_active();
        } else if let Some(grid) = self.history_grid.as_mut() {
            grid.notice = Some("FACET_SESSION not set".to_string());
        }
    }

    fn toggle_history_session_active(&mut self) {
        if let Some(grid) = self.history_grid.as_mut() {
            grid.session_only = !grid.session_only;
            grid.selected = 0;
        }
        self.refresh_history_grid();
    }

    fn history_nav_key(&mut self, code: KeyCode) {
        if self.history_close_key(code) {
            return;
        }
        if self.history_jump_key(code) {
            return;
        }
        self.history_edit_key(code);
    }

    fn history_close_key(&mut self, code: KeyCode) -> bool {
        if matches!(code, KeyCode::Esc | KeyCode::Char('q')) {
            self.history_grid = None;
            return true;
        }
        false
    }

    fn history_jump_key(&mut self, code: KeyCode) -> bool {
        let Some(grid) = self.history_grid.as_mut() else {
            return false;
        };
        match code {
            KeyCode::Home => {
                grid.selected = 0;
                grid.notice = None;
                true
            }
            KeyCode::End | KeyCode::Char('G') => {
                let len = grid.visible_indices().len();
                grid.selected = len.saturating_sub(1);
                grid.notice = None;
                true
            }
            _ => false,
        }
    }

    fn history_edit_key(&mut self, code: KeyCode) {
        let Some(grid) = self.history_grid.as_mut() else {
            return;
        };
        match code {
            KeyCode::Char('j') | KeyCode::Down => grid.move_selection(1),
            KeyCode::Char('k') | KeyCode::Up => grid.move_selection(-1),
            KeyCode::Char('g') => grid.g_pending = true,
            KeyCode::Char('/') => grid.filtering = true,
            _ => {}
        }
    }

    fn history_row_key(&mut self, code: KeyCode) {
        match code {
            KeyCode::Char('y') => self.history_yank_id(),
            KeyCode::Char('Y') => self.history_yank_hash(),
            KeyCode::Enter => self.history_hydrate_selected(),
            _ => {}
        }
    }

    fn history_yank_id(&mut self) {
        let Some(id) = self
            .history_grid
            .as_ref()
            .and_then(|grid| grid.selected_row())
            .map(|row| row.id.clone())
        else {
            return;
        };
        let mut out = io::stdout();
        drop(osc52_yank(&id, &mut out));
        if let Some(grid) = self.history_grid.as_mut() {
            grid.notice = Some(format!("yanked {id}"));
        }
    }

    fn history_yank_hash(&mut self) {
        let Some(hash) = self
            .history_grid
            .as_ref()
            .and_then(|grid| grid.selected_row())
            .map(|row| row.res_body.hash.clone())
        else {
            return;
        };
        if let Some(grid) = self.history_grid.as_mut() {
            match hash {
                Some(hash) => {
                    let mut out = io::stdout();
                    drop(osc52_yank(&hash, &mut out));
                    let short: String = hash.chars().take(8).collect();
                    grid.notice = Some(format!("yanked body hash {short}"));
                }
                None => {
                    grid.notice = Some("no response body hash on this run".to_string());
                }
            }
        }
    }

    fn history_hydrate_selected(&mut self) {
        let Some(id) = self
            .history_grid
            .as_ref()
            .and_then(|grid| grid.selected_row())
            .map(|row| row.id.clone())
        else {
            return;
        };
        self.hydrate_from_history(&id);
    }

    /// Enter on a grid row: load the run and its stored response body from
    /// Lattice into the response pane, then close the grid so the replayed
    /// view is visible. The pane title names the run.
    fn hydrate_from_history(&mut self, run_id: &str) {
        let Some(root) = self.history_grid.as_ref().map(|grid| grid.root.clone()) else {
            return;
        };
        let Some(store) = self.open_history_store(&root) else {
            return;
        };
        let Some(row) = self.history_run(&store, run_id) else {
            return;
        };
        let view = hydrated_view(&store, &row);
        let origin = format!("run {} · replayed view", row.id);
        self.response = Some(view);
        self.response_origin = Some(origin);
        self.response_scroll = 0;
        self.response_tab = ResponseTab::Pretty;
        self.history_grid = None;
        self.focus = Focus::Response;
    }

    fn open_history_store(&mut self, root: &Path) -> Option<WorkspaceStore> {
        match WorkspaceStore::open_existing(root, LatticeConfig::default()) {
            Ok(Some(store)) => Some(store),
            Ok(None) => {
                self.history_grid = None;
                self.status = RunStatus::Failed("history: store went away".to_string());
                None
            }
            Err(error) => {
                self.status = RunStatus::Failed(format!("history: {error}"));
                None
            }
        }
    }

    fn history_run(&mut self, store: &WorkspaceStore, run_id: &str) -> Option<RunRow> {
        match store.run(run_id) {
            Ok(Some(row)) => Some(row),
            Ok(None) => {
                if let Some(grid) = self.history_grid.as_mut() {
                    grid.notice = Some(format!("run {run_id} not found"));
                }
                None
            }
            Err(error) => {
                self.status = RunStatus::Failed(format!("history: {error}"));
                None
            }
        }
    }

    fn show_sql(&mut self, sql: &str) {
        if sql.is_empty() {
            self.status = RunStatus::Failed("usage: :sql <query>".to_string());
            return;
        }
        match self.open_lattice() {
            Ok(None) => self.open_data_overlay(
                " sql ",
                vec!["No Lattice store found; run a request first.".to_string()],
            ),
            Err(error) => {
                self.status = RunStatus::Failed(format!("sql: {error}"));
            }
            Ok(Some(store)) => self.execute_sql(&store, sql),
        }
    }

    fn execute_sql(&mut self, store: &WorkspaceStore, sql: &str) {
        match store.query(sql) {
            Ok(result) => {
                let lines = sql_result_lines(&result);
                self.open_data_overlay(" sql ", lines);
            }
            Err(error) => {
                self.status = RunStatus::Failed(format!("sql: {error}"));
            }
        }
    }

    fn handle_search_key(
        &mut self,
        code: KeyCode,
        modifiers: KeyModifiers,
    ) -> Result<bool, TuiError> {
        match (code, modifiers) {
            (KeyCode::Esc, _) => {
                self.tree.clear_search();
                self.input.searching = false;
                self.refresh_editor_from_selection();
                Ok(true)
            }
            (KeyCode::Enter, _) => {
                self.input.searching = false;
                Ok(true)
            }
            (KeyCode::Backspace, _) => {
                self.tree.pop_search();
                self.refresh_editor_from_selection();
                Ok(true)
            }
            (KeyCode::Char(ch), _) if !ch.is_control() => {
                self.tree.push_search(ch);
                self.refresh_editor_from_selection();
                Ok(true)
            }
            _ => Ok(true),
        }
    }

    fn handle_env_dropdown_key(&mut self, code: KeyCode) -> Result<bool, TuiError> {
        match code {
            KeyCode::Esc | KeyCode::Char('e' | 'w') => {
                self.input.env_dropdown_open = false;
                Ok(true)
            }
            KeyCode::Down | KeyCode::Char('j') => {
                self.cycle_environment(1);
                Ok(true)
            }
            KeyCode::Up | KeyCode::Char('k') => {
                self.cycle_environment(-1);
                Ok(true)
            }
            KeyCode::Enter => {
                self.input.env_dropdown_open = false;
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    fn cycle_environment(&mut self, delta: isize) {
        let len = self.environments.len();
        let slots = len + 1;
        let current = self.active_environment.unwrap_or(len);
        let next =
            usize::try_from((current as isize + delta).rem_euclid(slots as isize)).unwrap_or(0);
        self.active_environment = (next < len).then_some(next);
    }

    fn kv_rows_mut(&mut self) -> Option<&mut Vec<(String, String)>> {
        match self.section {
            Section::Path => Some(&mut self.editor.path_rows),
            Section::Query => Some(&mut self.editor.query_rows),
            Section::Headers => Some(&mut self.editor.header_rows),
            Section::Body | Section::Auth => None,
        }
    }

    fn kv_len(&self) -> usize {
        match self.section {
            Section::Path => self.editor.path_rows.len(),
            Section::Query => self.editor.query_rows.len(),
            Section::Headers => self.editor.header_rows.len(),
            Section::Body | Section::Auth => 0,
        }
    }

    fn ensure_kv_row(&mut self) {
        if !self.section.is_kv() {
            return;
        }
        if self.kv_len() == 0 {
            self.add_kv_row();
        }
        let len = self.kv_len();
        if len > 0 {
            self.kv_index = self.kv_index.min(len - 1);
        }
    }

    fn add_kv_row(&mut self) {
        let next_index = {
            let Some(rows) = self.kv_rows_mut() else {
                return;
            };
            rows.push((String::new(), String::new()));
            rows.len() - 1
        };
        self.kv_index = next_index;
        self.edits.kv_on_value = false;
        self.edits.dirty = true;
        self.request_focus = RequestFocus::Editor;
    }

    fn delete_kv_row(&mut self) {
        let index = self.kv_index;
        let next_index = {
            let Some(rows) = self.kv_rows_mut() else {
                return;
            };
            if index >= rows.len() {
                return;
            }
            rows.remove(index);
            if rows.is_empty() {
                0
            } else {
                index.min(rows.len() - 1)
            }
        };
        self.kv_index = next_index;
        self.edits.dirty = true;
    }

    fn move_request_cursor(&mut self, delta: isize) {
        if self.request_focus == RequestFocus::Url {
            if delta > 0 {
                self.request_focus = RequestFocus::Editor;
            }
            return;
        }
        let len = isize::try_from(self.kv_len()).unwrap_or(isize::MAX);
        if len == 0 {
            if delta < 0 {
                self.request_focus = RequestFocus::Url;
            }
            return;
        }
        let current = isize::try_from(self.kv_index).unwrap_or(0);
        let next = current + delta;
        if next < 0 {
            self.request_focus = RequestFocus::Url;
        } else {
            self.kv_index = usize::try_from(next.clamp(0, len - 1)).unwrap_or(0);
        }
    }

    fn push_in_active(&mut self, ch: char) {
        self.apply_text_edit(TextEdit::Push(ch));
    }

    fn pop_in_active(&mut self) {
        self.apply_text_edit(TextEdit::Pop);
    }

    fn apply_text_edit(&mut self, edit: TextEdit) {
        if self.request_focus == RequestFocus::Url {
            edit.apply(&mut self.editor.url);
            self.edits.dirty = true;
            return;
        }
        match self.section {
            Section::Path | Section::Query | Section::Headers => {
                self.ensure_kv_row();
                self.apply_kv_edit(edit);
            }
            Section::Body => {
                edit.apply(&mut self.editor.body_text);
                self.edits.dirty = true;
            }
            Section::Auth => {}
        }
    }

    fn apply_kv_edit(&mut self, edit: TextEdit) {
        let index = self.kv_index;
        let on_value = self.edits.kv_on_value;
        let mutated = if let Some(rows) = self.kv_rows_mut()
            && let Some(row) = rows.get_mut(index)
        {
            edit.apply(if on_value { &mut row.1 } else { &mut row.0 });
            true
        } else {
            false
        };
        if mutated {
            self.edits.dirty = true;
        }
    }

    fn toggle_collapse_selected(&mut self) {
        if let Some(key) = self.tree.selected_folder_key() {
            self.tree.toggle_collapsed(key);
        }
    }

    /// The transport lock for `request` under the active environment, from
    /// probe-core's shared predicate and variable names only. The TUI has no
    /// `--var`, and store rows are keyed by environment, so nothing counts as
    /// supplied without a selection.
    fn send_lock(&self, request: &HttpRequest) -> TransportLock {
        let environments = self
            .loaded
            .as_ref()
            .map_or(&[][..], |loaded| loaded.workspace().environments());
        transport_lock(
            request,
            environments,
            self.active_environment_name(),
            |_| false,
        )
    }

    /// The request to send, the secret values hydrated into it (which the
    /// recorder scrubs from stored text), and its transport lock.
    fn prepared_request_with_redact(
        &self,
    ) -> Result<(HttpRequest, Vec<Zeroizing<String>>, TransportLock), String> {
        let Some((_, request)) = self.selected_request() else {
            return Err("no request selected".to_string());
        };
        let mut prepared = request.clone();
        build_update(&self.method, &self.editor, body_kind(request)).apply(&mut prepared);
        let lock = self.send_lock(&prepared);
        let env_name = match self.send_environment() {
            Ok(name) => name,
            Err(lock) => return Ok((prepared, Vec::new(), lock)),
        };
        let Some(loaded) = self.loaded.as_ref() else {
            return Ok((prepared, Vec::new(), TransportLock::DiscoveryFailed));
        };
        let environments = loaded.workspace().environments();
        let mut hydration = facet_record::overlay_secrets(
            self.base_directory().as_deref(),
            env_name.as_deref(),
            &prepared,
            environments,
            &[],
        )
        .map_err(|error| error.to_string())?;
        let mut merged = hydration.merged(&[]);
        let rendered_url =
            self.github_render_url(&prepared, environments, env_name.as_deref(), &merged)?;
        facet_record::add_github_token(&prepared, &rendered_url, &mut merged, &mut hydration)
            .map_err(|error| format!("{}: {error}", error.category()))?;
        let lock = hydrated_lock(lock, hydration.lock);
        let resolved = if env_name.is_some() || !merged.is_empty() {
            self.resolve_prepared(&prepared, environments, env_name.as_deref(), &merged)?
        } else {
            prepared
        };
        for (_, value) in &mut merged {
            value.clear();
        }
        Ok((resolved, hydration.redact, lock))
    }

    fn send_environment(&self) -> Result<Option<String>, TransportLock> {
        match self.active_environment {
            None => Ok(None),
            Some(index) => self
                .environments
                .get(index)
                .map(|entry| Some(entry.name.clone()))
                .ok_or(TransportLock::DiscoveryFailed),
        }
    }

    fn github_render_url(
        &self,
        prepared: &HttpRequest,
        environments: &[probe_core::Environment],
        env_name: Option<&str>,
        merged: &[(String, String)],
    ) -> Result<String, String> {
        if !references_github_token_header(prepared) {
            return Ok(prepared.url.clone().unwrap_or_default());
        }
        let mut stand_in = merged.to_vec();
        stand_in.push(("githubToken".to_owned(), "<githubToken>".to_owned()));
        let rendered = self.resolve_prepared(prepared, environments, env_name, &stand_in)?;
        Ok(rendered.url.unwrap_or_default())
    }

    fn resolve_prepared(
        &self,
        prepared: &HttpRequest,
        environments: &[probe_core::Environment],
        env_name: Option<&str>,
        overrides: &[(String, String)],
    ) -> Result<HttpRequest, String> {
        let plain: Vec<(String, String)> = overrides
            .iter()
            .map(|(name, value)| (name.clone(), value.clone()))
            .collect();
        let resolved =
            probe_core::resolve_environment_with_overrides(environments, env_name, &plain);
        plain
            .into_iter()
            .for_each(|(_, value)| drop(Zeroizing::new(value)));
        let resolved = resolved.map_err(|error| error.to_string())?;
        resolve_request(prepared, &resolved).map_err(|error| error.to_string())
    }

    async fn run_selected(&mut self) -> Result<(), TuiError> {
        let selector = self
            .tree
            .selected_request_key()
            .and_then(|key| self.loaded.as_ref()?.request_selector(key))
            .map(str::to_string);
        self.send_selected(selector).await
    }

    /// Sends the selected request and records it under `selector`. Split
    /// from [`Self::run_selected`] so a test can send without a selector.
    async fn send_selected(&mut self, selector: Option<String>) -> Result<(), TuiError> {
        if self.pending.is_some() {
            return Ok(());
        }
        let root = self.base_directory();
        let Some(policy) = self.send_policy(root.as_deref(), selector.as_deref()) else {
            return Ok(());
        };
        let (request, redact, lock) = match self.prepared_request_with_redact() {
            Ok(prepared) => prepared,
            Err(message) => {
                self.status = RunStatus::Failed(message);
                return Ok(());
            }
        };
        let file_root = self.file_root_directory();
        let Some(sendable) = self.confine_send(&request, file_root.as_deref()) else {
            return Ok(());
        };
        let should_record = should_record(root.as_deref());
        let plan = SendPlan {
            root,
            selector,
            environment: self.active_environment_name().map(str::to_string),
            request,
            redact,
            lock,
            sendable,
            options: ExecutionOptions {
                base_directory: file_root,
                response_cache: None,
            },
            policy,
            should_record,
            actor: facet_record::actor_from_env(),
            session: facet_record::session_from_env(),
        };
        self.start_send(plan);
        Ok(())
    }

    fn send_policy(&mut self, root: Option<&Path>, selector: Option<&str>) -> Option<RecordPolicy> {
        match facet_record::record_policy(root, selector.unwrap_or("")) {
            Ok(policy) => Some(policy),
            Err(error) => {
                self.status = RunStatus::Failed(format!("{}: {error}", error.category()));
                None
            }
        }
    }

    fn confine_send(
        &mut self,
        request: &HttpRequest,
        file_root: Option<&Path>,
    ) -> Option<HttpRequest> {
        match facet_record::file_root::confine(
            request,
            file_root,
            facet_record::file_root::Outside::Refuse,
        ) {
            Ok(sendable) => Some(sendable),
            Err(error) => {
                self.status =
                    RunStatus::Failed(format!("{}: {}", error.category(), error.reason()));
                None
            }
        }
    }

    fn start_send(&mut self, plan: SendPlan) {
        let (sender, receiver) = mpsc::channel(1);
        let (cancel_sender, cancel_signal) = watch::channel(false);
        self.cancel = Some(cancel_sender);
        self.pending = Some(receiver);
        self.status = RunStatus::Running;
        self.response = None;
        self.response_origin = None;
        self.response_scroll = 0;
        self.last_recording = None;
        drop(tokio::spawn(async move {
            send_task(plan, cancel_signal, sender).await;
        }));
    }

    /// `pub(crate)` so headless render tests and the smoke example can
    /// inject a canned response without a network.
    pub(crate) fn apply_run_result(&mut self, result: RunResult) {
        match result {
            RunResult::Ok(view) => {
                self.status = RunStatus::Done {
                    status: view.status,
                    duration: view.duration,
                };
                self.response_origin = None;
                self.response = Some(view);
            }
            RunResult::Err(message) => {
                self.status = RunStatus::Failed(message);
            }
        }
    }

    /// Returns a slice of the visible sidebar rows.
    pub(crate) fn rows(&self) -> &[Row] {
        self.tree.visible_rows()
    }

    /// Current row selection index.
    pub(crate) fn selection(&self) -> usize {
        self.tree.selection()
    }

    /// Current focus pane.
    pub(crate) fn focus(&self) -> Focus {
        self.focus
    }

    /// Current section tab.
    pub(crate) fn section(&self) -> Section {
        self.section
    }

    /// Current editor mode.
    pub(crate) fn mode(&self) -> Mode {
        self.mode
    }

    /// The `:` command-line buffer, shown in the footer in Command mode.
    pub(crate) fn command_line(&self) -> &str {
        &self.command
    }

    pub(crate) fn help_open(&self) -> bool {
        self.nav.help_open
    }

    /// `:sql` overlay, if open.
    pub(crate) fn data_overlay(&self) -> Option<&(String, Vec<String>)> {
        self.data_overlay.as_ref()
    }

    /// `:history` grid, if open.
    pub(crate) fn history_grid(&self) -> Option<&HistoryGrid> {
        self.history_grid.as_ref()
    }

    /// Pane title override when the response is a hydrated Lattice run.
    pub(crate) fn response_origin(&self) -> Option<&str> {
        self.response_origin.as_deref()
    }

    /// Opens a history grid over canned rows for headless harnesses.
    /// Not part of the product API.
    #[doc(hidden)]
    #[cfg(test)]
    pub(crate) fn preview_history_grid(&mut self, rows: Vec<RunRow>) {
        self.nav.help_open = false;
        self.data_overlay = None;
        self.history_grid = Some(HistoryGrid::new(PathBuf::from("."), rows));
    }

    /// Paints a canned sparkline onto the open grid for headless renders.
    /// Not part of the product API.
    #[doc(hidden)]
    #[cfg(test)]
    pub(crate) fn preview_sparkline(&mut self, statuses: Vec<Option<i64>>) {
        if let Some(grid) = self.history_grid.as_mut() {
            grid.sparkline_selector = grid.selected_row().map(|row| row.request_path.clone());
            grid.sparkline = statuses;
        }
    }

    /// Redirects the env overlay's machine store into `dir` (tests).
    /// Not part of the product API.
    #[doc(hidden)]
    #[cfg(test)]
    pub(crate) fn preview_machine_dir(&mut self, dir: PathBuf) {
        self.machine_dir = Some(dir);
    }

    /// Installs an env overlay for headless renders, without a machine
    /// store. Not part of the product API.
    #[doc(hidden)]
    #[cfg(test)]
    pub(crate) fn preview_env_overlay(&mut self, rows: Vec<EnvironmentRow>) {
        self.env_overlay = Some(EnvOverlay::new("preview-workspace".to_string(), rows));
    }

    /// Opens the env overlay's set form mid-flight for headless renders.
    /// Not part of the product API.
    #[doc(hidden)]
    #[cfg(test)]
    pub(crate) fn preview_data_overlay(&mut self, title: impl Into<String>, lines: Vec<String>) {
        self.open_data_overlay(title, lines);
    }

    #[cfg(test)]
    pub(crate) fn preview_env_form(&mut self, input: &str) {
        if let Some(overlay) = self.env_overlay.as_mut() {
            overlay.form = Some(EnvForm {
                step: EnvFormStep::Value,
                environment: "local".to_string(),
                name: "token".to_string(),
                secret: true,
                input: input.to_string(),
            });
        }
    }

    #[cfg(test)]
    pub(crate) fn preview_env_dropdown(
        &mut self,
        environments: Vec<EnvironmentEntry>,
        active: Option<usize>,
    ) {
        self.environments = environments;
        self.active_environment = active;
        self.input.env_dropdown_open = true;
    }

    #[cfg(test)]
    pub(crate) fn preview_searching(&mut self) {
        self.input.searching = true;
    }

    #[cfg(test)]
    pub(crate) fn preview_searching_done(&mut self) {
        self.input.searching = false;
    }

    #[cfg(test)]
    pub(crate) fn preview_open_picker(&mut self, rows: Vec<OpenEntry>) {
        self.open_picker = Some(OpenPicker::new(rows, PickerMode::All));
    }

    #[cfg(test)]
    pub(crate) fn preview_status(&mut self, status: RunStatus) {
        self.status = status;
    }

    #[cfg(test)]
    pub(crate) fn preview_editor(&mut self, editor: Editor) {
        self.editor = editor;
    }

    #[cfg(test)]
    pub(crate) fn preview_editor_state(
        &mut self,
        focus: Focus,
        request_focus: RequestFocus,
        mode: Mode,
        section: Section,
    ) {
        self.focus = focus;
        self.request_focus = request_focus;
        self.mode = mode;
        self.section = section;
    }

    /// Which request-pane field is active.
    pub(crate) fn request_focus(&self) -> RequestFocus {
        self.request_focus
    }

    /// True when `key` is collapsed in the sidebar tree.
    pub(crate) fn tree_is_collapsed(&self, key: FolderKey) -> bool {
        self.tree.is_collapsed(key)
    }

    /// Current method (URL bar left side).
    pub(crate) fn method(&self) -> &str {
        &self.method
    }

    /// Current editor buffer.
    pub(crate) fn editor(&self) -> &Editor {
        &self.editor
    }

    /// Whether the editor has unsaved changes.
    pub(crate) fn editor_dirty(&self) -> bool {
        self.edits.dirty || !self.editor_snapshot.matches(&self.method, &self.editor)
    }

    /// Search query for the sidebar.
    pub(crate) fn search(&self) -> &str {
        self.tree.search()
    }

    /// True if the sidebar search input is capturing keys.
    pub(crate) fn searching(&self) -> bool {
        self.input.searching
    }

    /// True if the sidebar is currently filtered.
    pub(crate) fn has_search(&self) -> bool {
        self.tree.has_search()
    }

    /// Index of the active key/value row in Path/Query/Headers.
    pub(crate) fn kv_index(&self) -> usize {
        self.kv_index
    }

    /// True when the value cell (not the name) is selected.
    pub(crate) fn kv_on_value(&self) -> bool {
        self.edits.kv_on_value
    }

    /// Current theme.
    pub fn theme(&self) -> Theme {
        self.theme_state
    }

    /// Replaces the active theme (used by the headless smoke render
    /// and `--appearance` overrides).
    pub fn apply_theme(&mut self, theme: Theme) {
        self.theme_state = theme;
        self.custom_theme = None;
    }

    /// Re-reads the live Omarchy theme; it wins whenever its state exists.
    pub fn refresh_live_theme(&mut self) {
        let home = self.home_override.clone().or_else(std::env::home_dir);
        let loaded = home.map_or(Ok(None), |home| theme_file::load_omarchy_at(&home));
        match loaded {
            Ok(Some(file)) => self.apply_omarchy_theme(&file),
            Ok(None) => {}
            Err(error) => self.status = RunStatus::Failed(format!("omarchy theme: {error}")),
        }
    }

    fn apply_omarchy_theme(&mut self, file: &ThemeFile) {
        let name = file.name().to_owned();
        self.theme_state = file.theme(self.theme_state.depth());
        self.custom_theme = Some(name);
    }

    /// `:theme <name|path>` / `--theme`: load a theme file and paint with
    /// it. On any error the built-in for the current appearance stays (or
    /// is restored, reverting a previously applied file) and the footer
    /// names the file and field — invalid files never take the chrome down.
    pub fn apply_theme_file(&mut self, argument: &str) {
        let result =
            theme_file::resolve_theme_path(argument).and_then(|path| ThemeFile::load(&path));
        let result = if result.is_err()
            && !argument.ends_with(".toml")
            && !argument.contains('/')
            && !argument.contains('\\')
        {
            theme_file::load_named(argument).or(result)
        } else {
            result
        };
        match result {
            Ok(file) => {
                let name = file.name().to_string();
                self.theme_state = file.theme(self.theme_state.depth());
                self.custom_theme = Some(name);
            }
            Err(error) => {
                self.theme_state =
                    Theme::new(self.theme_state.appearance()).with_depth(self.theme_state.depth());
                self.custom_theme = None;
                self.status = RunStatus::Failed(format!("theme: {error}"));
            }
        }
    }

    /// The active theme file's name, when one is applied.
    pub(crate) fn custom_theme_name(&self) -> Option<&str> {
        self.custom_theme.as_deref()
    }

    /// Response pane scroll offset.
    pub(crate) fn response_tab(&self) -> ResponseTab {
        self.response_tab
    }

    pub(crate) fn response_scroll(&self) -> u16 {
        self.response_scroll
    }

    /// Most recent response, if any.
    pub(crate) fn response(&self) -> Option<&ResponseView> {
        self.response.as_ref()
    }

    /// Current run status.
    pub(crate) fn status(&self) -> &RunStatus {
        &self.status
    }

    /// The `:env` overlay, when open.
    pub(crate) fn env_overlay(&self) -> Option<&EnvOverlay> {
        self.env_overlay.as_ref()
    }

    /// Available environment entries.
    pub(crate) fn environments(&self) -> &[EnvironmentEntry] {
        &self.environments
    }

    /// Active environment index.
    pub(crate) fn active_environment(&self) -> Option<usize> {
        self.active_environment
    }

    /// Whether the env dropdown overlay is open.
    pub(crate) fn env_dropdown_open(&self) -> bool {
        self.input.env_dropdown_open
    }

    /// Active environment name, if any.
    pub(crate) fn active_environment_name(&self) -> Option<&str> {
        self.active_environment
            .and_then(|index| self.environments.get(index))
            .map(|entry| entry.name.as_str())
    }

    /// The collection metadata, if a workspace is loaded.
    pub(crate) fn collection_name(&self) -> Option<&str> {
        self.loaded
            .as_ref()
            .and_then(|loaded| loaded.workspace().metadata().name.as_deref())
    }

    /// Test hook: seeds the `:` buffer so render tests can drive a command
    /// without going through key events.
    #[cfg(test)]
    pub(crate) fn command_for_test(&mut self, input: &str) {
        self.command = input.to_string();
    }

    /// Test hook: runs the seeded `:` buffer.
    #[cfg(test)]
    pub(crate) async fn execute_command_for_test(&mut self) {
        self.execute_command().await.unwrap();
    }

    /// Test hook: marks the editor dirty without synthesising an edit.
    #[cfg(test)]
    pub(crate) fn mark_dirty_for_test(&mut self) {
        self.edits.dirty = true;
    }

    /// Test hook: opens the `?` overlay.
    #[cfg(test)]
    pub(crate) fn open_help_for_test(&mut self) {
        self.nav.help_open = true;
    }

    /// The `:open` picker, when open.
    #[must_use]
    pub(crate) fn open_picker(&self) -> Option<&OpenPicker> {
        self.open_picker.as_ref()
    }

    /// The collection awaiting a dirty-buffer confirm, when one is pending.
    #[must_use]
    pub(crate) fn open_confirm(&self) -> Option<&Path> {
        self.open_confirm.as_deref()
    }

    /// Whether a collection is loaded (the splash shows when it is not).
    pub(crate) fn has_collection(&self) -> bool {
        self.loaded.is_some()
    }

    /// Whether a Lattice workspace store exists beside the loaded collection
    /// (`.facet/lattice.db` in the collection directory).
    pub(crate) fn lattice_ready(&self) -> bool {
        self.workspace_root()
            .map(|root| root.join(".facet").join("lattice.db").is_file())
            .unwrap_or(false)
    }

    /// Resolves a folder's display name from its session key.
    pub(crate) fn folder_name(&self, key: FolderKey) -> Option<String> {
        let loaded = self.loaded.as_ref()?;
        let folder = loaded.workspace().folder(key)?;
        Some(display_name(folder.metadata.name.as_deref(), "folder"))
    }

    /// Resolves a request's display name and HTTP method.
    pub(crate) fn request_name_and_method(&self, key: RequestKey) -> Option<(String, String)> {
        let loaded = self.loaded.as_ref()?;
        let request = loaded.workspace().request(key)?;
        let name = display_name(request.metadata.name.as_deref(), "request");
        let method = request.method.clone().unwrap_or_else(|| "GET".to_string());
        Some((name, method))
    }

    /// Returns a `›`-joined chain of folder names for a request's ancestors.
    pub(crate) fn ancestor_chain(&self, key: RequestKey) -> String {
        let Some(loaded) = self.loaded.as_ref() else {
            return String::new();
        };
        let Some(chain) = loaded.workspace().request_ancestor_folders(key) else {
            return String::new();
        };
        chain
            .iter()
            .filter_map(|folder_key| self.folder_name(*folder_key))
            .collect::<Vec<_>>()
            .join(" › ")
    }
}

/// The lock a send uses once hydration ran: hydration's, which can only
/// raise the predicate's (a store row marked secret locks a variable the
/// YAML declares plain). Were it ever lower, the predicate's lock stands,
/// so a send is never less strict than the declarations say.
fn hydrated_lock(predicate: TransportLock, hydration: TransportLock) -> TransportLock {
    if predicate.is_locked() && !hydration.is_locked() {
        predicate
    } else {
        hydration
    }
}

/// Stored response body for the replayed view: inline bytes or the blob,
/// capped at 16 MiB; over that the pane says `blob <hash> · omitted`.
fn hydrated_body(store: &WorkspaceStore, row: &RunRow) -> String {
    if row.res_body.len.is_some_and(|len| len > hydrate_body_cap()) {
        let hash = row.res_body.hash.as_deref().unwrap_or("?");
        return format!("blob {hash} · omitted");
    }
    match store.response_body(row) {
        Ok(Some(bytes)) => String::from_utf8_lossy(&bytes).into_owned(),
        Ok(None) => match &row.res_body.hash {
            Some(hash) => format!("blob {hash} · not in store"),
            None => String::new(),
        },
        Err(error) => format!("body unreadable: {error}"),
    }
}

/// Stored response headers are a JSON array of `{"name", "value"}`.
fn parse_stored_headers(json: Option<&str>) -> Vec<(String, String)> {
    let Some(json) = json else {
        return Vec::new();
    };
    let Ok(items) = serde_json::from_str::<Vec<serde_json::Value>>(json) else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|item| {
            Some((
                item.get("name")?.as_str()?.to_string(),
                item.get("value")?.as_str()?.to_string(),
            ))
        })
        .collect()
}

/// Canonical reason phrase for the codes a replayed view is likely to
/// show. Lattice stores the status, not the phrase; unknown codes render
/// as the bare number.
fn reason_phrase(status: u16) -> &'static str {
    const REASONS: [(u16, &str); 21] = [
        (200, "OK"),
        (201, "Created"),
        (202, "Accepted"),
        (204, "No Content"),
        (301, "Moved Permanently"),
        (302, "Found"),
        (304, "Not Modified"),
        (307, "Temporary Redirect"),
        (308, "Permanent Redirect"),
        (400, "Bad Request"),
        (401, "Unauthorized"),
        (403, "Forbidden"),
        (404, "Not Found"),
        (405, "Method Not Allowed"),
        (409, "Conflict"),
        (422, "Unprocessable Content"),
        (429, "Too Many Requests"),
        (500, "Internal Server Error"),
        (502, "Bad Gateway"),
        (503, "Service Unavailable"),
        (504, "Gateway Timeout"),
    ];
    REASONS
        .iter()
        .find(|(code, _)| *code == status)
        .map_or("", |(_, reason)| *reason)
}

/// Yanks text to the system clipboard via OSC 52 — no clipboard crate.
/// Terminals that ignore OSC 52 just swallow the sequence.
fn osc52_yank<W: std::io::Write>(text: &str, out: &mut W) -> std::io::Result<()> {
    use base64::Engine as _;
    let encoded = base64::engine::general_purpose::STANDARD.encode(text.as_bytes());
    out.write_all(format!("\x1b]52;c;{encoded}\x07").as_bytes())?;
    out.flush()
}

/// `MM-DD HH:MM` UTC for the grid's STARTED column.
pub(crate) fn format_started(unix_ms: i64) -> String {
    let seconds = unix_ms.div_euclid(1000);
    let days = seconds.div_euclid(86_400);
    let day_seconds = seconds.rem_euclid(86_400);
    let (_, month, day) = civil_from_days(days);
    format!(
        "{month:02}-{day:02} {:02}:{:02}",
        day_seconds / 3600,
        (day_seconds % 3600) / 60,
    )
}

/// Howard Hinnant's days-from-civil inverse; same math the CLI's
/// `format_utc` uses, duplicated so the TUI takes no date dependency.
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = u32::try_from(doy - (153 * mp + 2) / 5 + 1).unwrap_or(1);
    let month = u32::try_from(if mp < 10 { mp + 3 } else { mp - 9 }).unwrap_or(1);
    (if month <= 2 { year + 1 } else { year }, month, day)
}

fn sql_value_human(value: &SqlValue) -> String {
    match value {
        SqlValue::Null => "NULL".to_owned(),
        SqlValue::Integer(number) => number.to_string(),
        SqlValue::Real(number) => number.to_string(),
        SqlValue::Text(text) => text.clone(),
        SqlValue::Blob(bytes) => format!("<blob {} bytes>", bytes.len()),
    }
}

fn display_name(name: Option<&str>, fallback: &str) -> String {
    name.map(str::to_string)
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| fallback.to_string())
}

const METHOD_CYCLE: &[&str] = &["GET", "POST", "PUT", "PATCH", "DELETE", "HEAD"];

fn cycle_method(slot: &mut String) {
    let upper = slot.to_ascii_uppercase();
    let position = METHOD_CYCLE.iter().position(|method| *method == upper);
    let next = match position {
        Some(idx) => METHOD_CYCLE
            .get((idx + 1) % METHOD_CYCLE.len())
            .copied()
            .unwrap_or("GET"),
        None => "GET",
    };
    *slot = next.to_string();
}

/// `original` is the body kind the request has on disk. The editor cannot
/// edit form, multipart or file bodies, so while it still shows that kind
/// the request keeps its own body, for the send and for the save.
fn build_update(method: &str, editor: &Editor, original: BodyKind) -> RequestUpdate {
    RequestUpdate {
        name: None,
        method: Some(method.to_string()),
        url: Some(editor.url.clone()),
        headers: Some(map_headers(&editor.header_rows)),
        query_parameters: Some(map_parameters(&editor.query_rows)),
        path_parameters: Some(map_parameters(&editor.path_rows)),
        body: if keeps_own_body(editor.body_kind, original) {
            None
        } else {
            Some(edited_body(editor.body_kind, &editor.body_text))
        },
        authentication: None,
    }
}

fn map_headers(rows: &[(String, String)]) -> Vec<Header> {
    rows.iter()
        .map(|(name, value)| Header {
            name: name.clone(),
            value: value.clone(),
            disabled: false,
        })
        .collect()
}

fn map_parameters(rows: &[(String, String)]) -> Vec<QueryParameter> {
    rows.iter()
        .map(|(name, value)| QueryParameter {
            name: name.clone(),
            value: value.clone(),
            disabled: false,
        })
        .collect()
}

fn keeps_own_body(kind: BodyKind, original: BodyKind) -> bool {
    matches!(kind, BodyKind::Form | BodyKind::Multipart | BodyKind::File) && kind == original
}

fn edited_body(kind: BodyKind, text: &str) -> Option<probe_core::RequestBody> {
    let raw_kind = edited_raw_kind(kind)?;
    Some(probe_core::RequestBody::Single(probe_core::Body::Raw(
        probe_core::RawBody {
            kind: raw_kind,
            data: text.to_owned(),
        },
    )))
}

fn edited_raw_kind(kind: BodyKind) -> Option<probe_core::RawBodyKind> {
    match kind {
        BodyKind::Json => Some(probe_core::RawBodyKind::Json),
        BodyKind::Text => Some(probe_core::RawBodyKind::Text),
        BodyKind::Xml => Some(probe_core::RawBodyKind::Xml),
        BodyKind::Sparql => Some(probe_core::RawBodyKind::Sparql),
        BodyKind::None | BodyKind::Form | BodyKind::Multipart | BodyKind::File => None,
    }
}

struct TuiLaunch {
    appearance: Option<Appearance>,
    theme: Option<String>,
    path: Option<PathBuf>,
}

/// Runs the terminal UI for the facade binary and returns startup errors.
///
/// # Errors
///
/// Returns a message when the terminal cannot enter raw mode, the runtime
/// fails to build, or the UI fails while running or restoring the terminal.
pub fn run_tui_interactive(
    appearance: Option<Appearance>,
    theme: Option<String>,
    path: Option<PathBuf>,
) -> Result<(), String> {
    let terminal = enter_terminal()?;
    let launch = TuiLaunch {
        appearance,
        theme,
        path,
    };
    run_with_terminal(launch, terminal)
}

fn run_with_terminal<B: Backend>(cli: TuiLaunch, mut terminal: Terminal<B>) -> Result<(), String> {
    let result = run_runtime(cli, &mut terminal);
    let restored = crossterm::terminal::disable_raw_mode()
        .map_err(|error| format!("failed to restore terminal: {error}"))
        .and_then(|()| {
            cleanup_terminal(io::stdout())
                .map_err(|error| format!("failed to restore terminal: {error}"))
        });
    restored.and(result)
}

fn enter_terminal() -> Result<Terminal<CrosstermBackend<io::Stdout>>, String> {
    setup_terminal().map_err(|error| format!("failed to enter raw mode: {error}"))
}

fn run_runtime<B: Backend>(cli: TuiLaunch, terminal: &mut Terminal<B>) -> Result<(), String> {
    let runtime = build_runtime()?;
    runtime.block_on(run_app(cli, terminal))
}

fn build_runtime() -> Result<tokio::runtime::Runtime, String> {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|error| format!("failed to start tokio runtime: {error}"))
}

async fn load_app(cli: &TuiLaunch) -> App {
    let mut app = App::load(cli.path.as_deref()).await;
    apply_cli_theme(&mut app, cli.appearance, cli.theme.as_deref());
    app.refresh_live_theme();
    app
}

async fn run_app<B: Backend>(cli: TuiLaunch, terminal: &mut Terminal<B>) -> Result<(), String> {
    let mut app = load_app(&cli).await;
    app.run(terminal).await.map_err(|error| error.to_string())
}

fn apply_cli_theme(app: &mut App, appearance: Option<Appearance>, theme: Option<&str>) {
    if let Some(appearance) = appearance {
        app.apply_theme(Theme::new(appearance).with_depth(Depth::from_env()));
    }
    if let Some(theme) = theme {
        app.apply_theme_file(theme);
    }
}

fn write_enter<W: io::Write>(mut writer: W) -> io::Result<()> {
    crossterm::execute!(
        writer,
        crossterm::terminal::EnterAlternateScreen,
        crossterm::event::EnableMouseCapture,
        crossterm::event::EnableFocusChange,
        crossterm::cursor::Hide
    )
}

fn write_leave<W: io::Write>(mut writer: W) -> io::Result<()> {
    crossterm::execute!(
        writer,
        crossterm::terminal::LeaveAlternateScreen,
        crossterm::event::DisableMouseCapture,
        crossterm::event::DisableFocusChange,
        crossterm::cursor::Show
    )
}

fn configure_terminal<W: io::Write>(writer: W) -> io::Result<Terminal<CrosstermBackend<W>>> {
    let mut writer = writer;
    write_enter(&mut writer)?;
    Terminal::new(CrosstermBackend::new(writer))
}

fn cleanup_terminal<W: io::Write>(writer: W) -> io::Result<()> {
    write_leave(writer)
}

fn setup_terminal() -> io::Result<Terminal<CrosstermBackend<io::Stdout>>> {
    crossterm::terminal::enable_raw_mode()?;
    configure_terminal(io::stdout())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// A temp dir name no other test in this process can share. `cargo
    /// test` runs every test as a thread of one process, and the macOS clock
    /// ticks in microseconds, so pid and time alone collide; the counter
    /// does not.
    fn unique_temp_dir(prefix: &str) -> PathBuf {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        std::env::temp_dir().join(format!(
            "{prefix}-{}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ))
    }

    /// Asserts `collection` is mounted. A failed load keeps the old root and
    /// puts its reason in the status, so the failure message carries it.
    #[track_caller]
    fn assert_mounted(app: &App, collection: &Path) {
        let mounted = app
            .workspace_root()
            .and_then(|root| root.canonicalize().ok());
        let expected = collection.parent().and_then(|dir| dir.canonicalize().ok());
        assert!(
            mounted.is_some() && mounted == expected,
            "mounted {mounted:?}, expected {expected:?}; status {:?}",
            app.status
        );
    }

    fn fixture() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/fixtures/opencollection/phase1-bundled.yml")
    }

    #[tokio::test]
    async fn load_defaults_to_graphite_honey() {
        let app = App::load(Some(&fixture())).await;
        assert_eq!(app.theme().appearance(), Appearance::Dark);
    }

    #[tokio::test]
    async fn loads_pet_store_and_selects_a_request() {
        let app = App::load(Some(&fixture())).await;
        assert_eq!(app.collection_name(), Some("Pet Store"));
        assert!(app.selected_request().is_some());
        assert!(app.editor().url.contains("example.com"));
        assert_eq!(app.section(), Section::Path);
        assert_eq!(app.focus(), Focus::Tree);
    }

    #[tokio::test]
    async fn collapse_hides_folder_children() {
        let mut app = App::load(Some(&fixture())).await;
        let before = app.rows().len();
        assert!(before > 1, "pet store should list folder + requests");
        // Select the folder row explicitly: row 0 is Pets.
        app.tree.select_first();
        assert!(
            app.tree.selected_folder_key().is_some(),
            "expected Pets folder at row 0"
        );
        app.toggle_collapse_selected();
        assert!(app.rows().len() < before);
        let Some(Row::Folder { key, .. }) = app.rows().first() else {
            return;
        };
        assert!(app.tree_is_collapsed(*key));
    }

    #[tokio::test]
    async fn section_tabs_cycle() {
        let mut app = App::load(Some(&fixture())).await;
        assert_eq!(app.section(), Section::Path);
        app.section = app.section.next();
        assert_eq!(app.section(), Section::Query);
        app.section = app.section.prev();
        assert_eq!(app.section(), Section::Path);
        app.section = Section::Auth.next();
        assert_eq!(app.section(), Section::Path);
    }

    #[tokio::test]
    async fn response_tabs_cycle() {
        let mut app = App::load(Some(&fixture())).await;
        assert_eq!(app.response_tab(), ResponseTab::Pretty);
        app.response_tab = app.response_tab.next();
        assert_eq!(app.response_tab(), ResponseTab::Raw);
        app.response_tab = app.response_tab.next();
        app.response_tab = app.response_tab.next();
        assert_eq!(app.response_tab(), ResponseTab::Inspect);
        app.response_tab = app.response_tab.next();
        assert_eq!(app.response_tab(), ResponseTab::Pretty);
        app.response_tab = app.response_tab.prev();
        assert_eq!(app.response_tab(), ResponseTab::Inspect);
    }

    #[test]
    fn pretty_body_formats_json_and_passes_through_text() {
        let json = ResponseView {
            status: 200,
            reason: "OK".to_string(),
            url: "https://example.com".to_string(),
            duration: Duration::from_millis(1),
            headers: vec![("Content-Type".to_string(), "application/json".to_string())],
            body: "{\"a\":1}".to_string(),
            body_len: 7,
        };
        assert_eq!(json.pretty_body(), "{\n  \"a\": 1\n}");
        assert_eq!(json.content_type(), Some("application/json"));
        assert_eq!(json.body_len, 7);

        let text = ResponseView {
            status: 200,
            reason: "OK".to_string(),
            url: "https://example.com".to_string(),
            duration: Duration::from_millis(1),
            headers: Vec::new(),
            body: "plain text".to_string(),
            body_len: 10,
        };
        assert_eq!(text.pretty_body(), "plain text");
        assert_eq!(text.content_type(), None);

        // JSON-looking but invalid: fall back to the raw body.
        let broken = ResponseView {
            body: "{not json".to_string(),
            body_len: 9,
            ..json
        };
        assert_eq!(broken.pretty_body(), "{not json");
    }

    #[tokio::test]
    async fn command_line_runs_vim_verbs() {
        let mut app = App::load(Some(&fixture())).await;
        assert_eq!(app.mode(), Mode::Normal);

        // `:` enters Command mode; typing accumulates; Enter executes.
        key(&mut app, KeyCode::Char(':')).await;
        assert_eq!(app.mode(), Mode::Command);
        for ch in "theme porcelain".chars() {
            app.handle_command_key(KeyCode::Char(ch)).await.unwrap();
        }
        assert_eq!(app.command_line(), "theme porcelain");
        app.handle_command_key(KeyCode::Enter).await.unwrap();
        assert_eq!(app.mode(), Mode::Normal);
        assert_eq!(app.theme().appearance(), Appearance::Light);

        // :env with an unknown name fails loudly; :env none clears.
        app.command = "env nosuch".to_string();
        app.execute_command().await.unwrap();
        assert!(matches!(app.status(), RunStatus::Failed(message) if message.contains("nosuch")));
        app.command = "env none".to_string();
        app.execute_command().await.unwrap();
        assert!(app.active_environment.is_none());

        // Unknown command is an error, not a quit.
        app.command = "frobnicate".to_string();
        app.execute_command().await.unwrap();
        assert!(
            matches!(app.status(), RunStatus::Failed(message) if message.contains("unknown command"))
        );
        assert!(!app.should_quit);

        // :q quits.
        app.command = "q".to_string();
        app.execute_command().await.unwrap();
        assert!(app.should_quit);
    }

    #[tokio::test]
    async fn command_mode_esc_cancels_without_running() {
        let mut app = App::load(Some(&fixture())).await;
        key(&mut app, KeyCode::Char(':')).await;
        app.handle_command_key(KeyCode::Char('q')).await.unwrap();
        app.handle_command_key(KeyCode::Esc).await.unwrap();
        assert_eq!(app.mode(), Mode::Normal);
        assert_eq!(app.command_line(), "");
        assert!(!app.should_quit);
    }

    #[tokio::test]
    async fn command_send_and_help_verbs() {
        let mut app = App::load(Some(&fixture())).await;
        app.command = "help".to_string();
        app.execute_command().await.unwrap();
        assert!(app.help_open());
        app.nav.help_open = false;

        app.command = "send".to_string();
        app.execute_command().await.unwrap();
        assert!(matches!(app.status(), RunStatus::Running));
        assert!(app.pending.is_some());
        app.cancel_run();
    }

    #[tokio::test]
    async fn a_enters_insert_and_appearance_has_no_normal_verb() {
        let mut app = App::load(Some(&fixture())).await;
        let before = app.theme().appearance();
        app.focus = Focus::Request;
        key(&mut app, KeyCode::Char('a')).await;
        assert_eq!(app.mode(), Mode::Insert);
        assert_eq!(app.theme().appearance(), before);
        key(&mut app, KeyCode::Esc).await;
        // `t` is unbound in Normal: appearance only moves via :theme.
        key(&mut app, KeyCode::Char('t')).await;
        assert_eq!(app.theme().appearance(), before);
        assert_eq!(app.mode(), Mode::Normal);
    }

    #[tokio::test]
    async fn esc_in_normal_never_quits() {
        let mut app = App::load(Some(&fixture())).await;
        key(&mut app, KeyCode::Esc).await;
        assert!(!app.should_quit);
        assert_eq!(app.mode(), Mode::Normal);
        // Overlay first: Esc closes help, still no quit.
        keys(&mut app, &[KeyCode::Char('?'), KeyCode::Esc]).await;
        assert!(!app.help_open());
        assert!(!app.should_quit);
        // q quits.
        key(&mut app, KeyCode::Char('q')).await;
        assert!(app.should_quit);
    }

    #[tokio::test]
    async fn ctrl_w_focus_chord_moves_between_panes() {
        let mut app = App::load(Some(&fixture())).await;
        assert_eq!(app.focus(), Focus::Tree);
        ctrl_key(&mut app, KeyCode::Char('w')).await;
        key(&mut app, KeyCode::Char('l')).await;
        assert_eq!(app.focus(), Focus::Request);
        ctrl_key(&mut app, KeyCode::Char('w')).await;
        key(&mut app, KeyCode::Char('j')).await;
        assert_eq!(app.focus(), Focus::Response);
        ctrl_key(&mut app, KeyCode::Char('w')).await;
        key(&mut app, KeyCode::Char('h')).await;
        assert_eq!(app.focus(), Focus::Tree);
        // Ctrl-W w cycles like Tab.
        ctrl_key(&mut app, KeyCode::Char('w')).await;
        key(&mut app, KeyCode::Char('w')).await;
        assert_eq!(app.focus(), Focus::Request);
        // An unknown second key just ends the chord.
        ctrl_key(&mut app, KeyCode::Char('w')).await;
        key(&mut app, KeyCode::Char('x')).await;
        assert_eq!(app.focus(), Focus::Request);
    }

    #[tokio::test]
    async fn flat_fallback_arrows_tab_enter_drive_the_flow() {
        let mut app = App::load(Some(&fixture())).await;
        assert_eq!(app.mode(), Mode::Normal);
        // Up to the top of the tree, then arrows move the selection.
        for _ in 0..5 {
            key(&mut app, KeyCode::Up).await;
        }
        assert_eq!(app.selection(), 0);
        key(&mut app, KeyCode::Down).await;
        assert_eq!(app.selection(), 1);
        key(&mut app, KeyCode::Up).await;
        // Row 0 is the Pets folder: Enter collapses and re-expands it.
        let rows_before = app.rows().len();
        key(&mut app, KeyCode::Enter).await;
        assert!(app.rows().len() < rows_before);
        key(&mut app, KeyCode::Enter).await;
        assert_eq!(app.rows().len(), rows_before);
        // Enter on a request opens the editor.
        keys(&mut app, &[KeyCode::Down, KeyCode::Enter]).await;
        assert_eq!(app.focus(), Focus::Request);
        // Arrows move inside the request pane; Tab cycles focus.
        keys(&mut app, &[KeyCode::Down, KeyCode::Tab]).await;
        assert_eq!(app.focus(), Focus::Response);
        key(&mut app, KeyCode::Down).await;
        assert_eq!(app.response_scroll(), 1);
        key(&mut app, KeyCode::Tab).await;
        assert_eq!(app.focus(), Focus::Tree);
        assert_eq!(app.mode(), Mode::Normal);
        assert!(!app.should_quit);
    }

    #[tokio::test]
    async fn help_overlay_opens_and_closes() {
        let mut app = App::load(Some(&fixture())).await;
        assert!(!app.help_open());
        key(&mut app, KeyCode::Char('?')).await;
        assert!(app.help_open());
        // Keys are swallowed while help is open (no verbs fire).
        key(&mut app, KeyCode::Char('t')).await;
        assert!(app.help_open());
        key(&mut app, KeyCode::Esc).await;
        assert!(!app.help_open());
    }

    #[tokio::test]
    async fn insert_mode_is_the_only_text_mode() {
        let mut app = App::load(Some(&fixture())).await;
        app.focus = Focus::Request;
        key(&mut app, KeyCode::Char('i')).await;
        assert_eq!(app.mode(), Mode::Insert);
        key(&mut app, KeyCode::Esc).await;
        assert_eq!(app.mode(), Mode::Normal);
    }

    #[tokio::test]
    async fn search_filters_pet_store() {
        let mut app = App::load(Some(&fixture())).await;
        app.tree.set_search("health");
        let names: Vec<_> = app
            .rows()
            .iter()
            .filter_map(|row| match row {
                Row::Request { key, .. } => app.request_name_and_method(*key).map(|(name, _)| name),
                _ => None,
            })
            .collect();
        assert_eq!(names, vec!["Health check".to_string()]);
    }

    #[tokio::test]
    async fn bare_theme_toggles_graphite_and_porcelain() {
        let mut app = App::load(Some(&fixture())).await;
        assert_eq!(app.theme().appearance(), Appearance::Dark);
        app.command = "theme".to_string();
        app.execute_command().await.unwrap();
        assert_eq!(app.theme().appearance(), Appearance::Light);
        app.command = "theme toggle".to_string();
        app.execute_command().await.unwrap();
        assert_eq!(app.theme().appearance(), Appearance::Dark);
        app.command = "theme porcelain".to_string();
        app.execute_command().await.unwrap();
        assert_eq!(app.theme().appearance(), Appearance::Light);
        app.command = "theme graphite".to_string();
        app.execute_command().await.unwrap();
        assert_eq!(app.theme().appearance(), Appearance::Dark);
    }

    fn write_theme_pair(dir: &Path) -> (PathBuf, PathBuf) {
        let valid = dir.join("midnight-honey.toml");
        std::fs::write(
            &valid,
            "version = 1\nname = \"midnight-honey\"\nextends = \"porcelain\"\n\
             [colors]\naccent = \"#ff0000\"\n",
        )
        .unwrap();
        let broken = dir.join("broken.toml");
        std::fs::write(&broken, "version = 2\nextends = \"graphite\"\n").unwrap();
        (valid, broken)
    }

    #[tokio::test]
    async fn theme_file_command_applies_and_falls_back() {
        let dir = tempfile::tempdir().unwrap();
        let (valid, broken) = write_theme_pair(dir.path());

        let mut app = App::load(Some(&fixture())).await;
        app.command = format!("theme {}", valid.display());
        app.execute_command().await.unwrap();
        assert_eq!(app.custom_theme_name(), Some("midnight-honey"));
        assert_eq!(app.theme().appearance(), Appearance::Light);
        assert_eq!(
            app.theme().palette().accent,
            ratatui::style::Color::Rgb(255, 0, 0)
        );

        // Invalid → back to the built-in for the current appearance, with
        // the file and field named in the footer.
        app.command = format!("theme {}", broken.display());
        app.execute_command().await.unwrap();
        assert_eq!(app.custom_theme_name(), None);
        assert_eq!(app.theme().appearance(), Appearance::Light);
        assert_eq!(
            app.theme().palette().accent,
            crate::theme::Palette::porcelain_honey().accent
        );
        match app.status() {
            RunStatus::Failed(message) => {
                assert!(message.contains("broken.toml"), "{message}");
                assert!(message.contains("version"), "{message}");
            }
            other => assert!(
                matches!(other, RunStatus::Failed(_)),
                "expected failure status, got {other:?}"
            ),
        }

        // A missing file fails the same way and keeps the built-in.
        app.command = format!("theme {}", dir.path().join("nope.toml").display());
        app.execute_command().await.unwrap();
        assert_eq!(app.custom_theme_name(), None);
        assert!(matches!(app.status(), RunStatus::Failed(_)));

        // Built-ins still win back the chrome afterwards.
        app.command = "theme graphite".to_string();
        app.execute_command().await.unwrap();
        assert_eq!(app.theme().appearance(), Appearance::Dark);
    }

    async fn key(app: &mut App, code: KeyCode) {
        app.handle_key(code, KeyModifiers::NONE).await.unwrap();
    }

    async fn keys(app: &mut App, codes: &[KeyCode]) {
        for code in codes {
            key(app, *code).await;
        }
    }

    async fn ctrl_key(app: &mut App, code: KeyCode) {
        app.handle_key(code, KeyModifiers::CONTROL).await.unwrap();
    }

    async fn type_str(app: &mut App, text: &str) {
        for ch in text.chars() {
            key(app, KeyCode::Char(ch)).await;
        }
    }

    #[tokio::test]
    async fn env_overlay_edits_machine_store_metadata_only() {
        let (dir, mut app) = app_with_store().await;
        // The workspace lints forbid env-var unsafe, so the machine store
        // is redirected by hook instead of FACET_DATA_DIR. The encrypted
        // secrets backend needs no keyring; set_environment_with uses
        // SecretConfig::from_env, which defaults to keyring — so exercise
        // the plain path here and leave secret storage to lattice's tests.
        app.preview_machine_dir(dir.join("machine"));

        // Bare :env opens the overlay on this workspace's entries.
        app.command = "env".to_string();
        app.execute_command().await.unwrap();
        assert!(app.env_overlay().is_some());
        assert!(app.env_overlay().unwrap().rows.is_empty());

        // `a` → environment → name → secret? → value.
        key(&mut app, KeyCode::Char('a')).await;
        type_str(&mut app, "local").await;
        key(&mut app, KeyCode::Enter).await;
        type_str(&mut app, "token").await;
        key(&mut app, KeyCode::Enter).await;
        // Empty answer at "secret? y/N" means plain.
        key(&mut app, KeyCode::Enter).await;
        type_str(&mut app, "hunter2").await;
        key(&mut app, KeyCode::Enter).await;

        let overlay = app.env_overlay().unwrap();
        assert_eq!(overlay.rows.len(), 1);
        let Some(first) = overlay.rows.first() else {
            return;
        };
        assert_eq!(first.name, "local");
        assert_eq!(first.key, "token");
        assert!(!first.secret);
        // The notice carries metadata only — never the value.
        assert_eq!(overlay.notice.as_deref(), Some("local/token set (plain)"));

        // `d` then anything-but-y keeps the row; `d` then `y` deletes.
        keys(&mut app, &[KeyCode::Char('d'), KeyCode::Char('n')]).await;
        assert_eq!(app.env_overlay().unwrap().rows.len(), 1);
        keys(&mut app, &[KeyCode::Char('d'), KeyCode::Char('y')]).await;
        let overlay = app.env_overlay().unwrap();
        assert!(overlay.rows.is_empty());
        assert_eq!(overlay.notice.as_deref(), Some("local/token deleted"));

        // Esc closes.
        key(&mut app, KeyCode::Esc).await;
        assert!(app.env_overlay().is_none());
    }

    #[tokio::test]
    async fn ctrl_d_and_ctrl_u_scroll_half_a_page() {
        let (_dir, mut app) = app_with_store().await;

        // Tree: half of a 10-row viewport is 5 rows (clamped at the ends).
        app.viewports.tree.set(10);
        let len = app.rows().len();
        ctrl_key(&mut app, KeyCode::Char('u')).await;
        assert_eq!(app.selection(), 0, "ctrl+u clamps at the top");
        ctrl_key(&mut app, KeyCode::Char('d')).await;
        assert_eq!(app.selection(), 5.min(len - 1));
        ctrl_key(&mut app, KeyCode::Char('u')).await;
        assert_eq!(app.selection(), 0);

        // Response pane scrolls by half its viewport.
        app.focus = Focus::Response;
        app.viewports.response.set(10);
        ctrl_key(&mut app, KeyCode::Char('d')).await;
        assert_eq!(app.response_scroll, 5);
        ctrl_key(&mut app, KeyCode::Char('u')).await;
        assert_eq!(app.response_scroll, 0);
        app.focus = Focus::Tree;

        // History grid: viewport 2 → half-page is one row.
        app.command = "history".to_string();
        app.execute_command().await.unwrap();
        app.viewports.grid.set(2);
        assert_eq!(app.history_grid().unwrap().selected, 0);
        ctrl_key(&mut app, KeyCode::Char('d')).await;
        assert_eq!(app.history_grid().unwrap().selected, 1);
        ctrl_key(&mut app, KeyCode::Char('u')).await;
        assert_eq!(app.history_grid().unwrap().selected, 0);
        key(&mut app, KeyCode::Esc).await;

        // Env overlay: viewport 4 → half-page is two rows.
        let rows = (0..10)
            .map(|index| EnvironmentRow {
                name: "local".to_string(),
                key: format!("key-{index}"),
                secret: false,
                updated_at: 0,
            })
            .collect();
        app.preview_env_overlay(rows);
        app.viewports.env.set(4);
        ctrl_key(&mut app, KeyCode::Char('d')).await;
        assert_eq!(app.env_overlay().unwrap().selected, 2);
        ctrl_key(&mut app, KeyCode::Char('u')).await;
        assert_eq!(app.env_overlay().unwrap().selected, 0);
    }

    #[tokio::test]
    async fn gg_and_g_jump_the_tree() {
        let mut app = App::load(Some(&fixture())).await;
        assert!(app.rows().len() > 1);
        key(&mut app, KeyCode::Char('G')).await;
        assert_eq!(app.selection(), app.rows().len() - 1);
        keys(&mut app, &[KeyCode::Char('g'), KeyCode::Char('g')]).await;
        assert_eq!(app.selection(), 0);
        // A lone `g` then Esc does not jump and does not quit.
        keys(
            &mut app,
            &[KeyCode::Char('G'), KeyCode::Char('g'), KeyCode::Esc],
        )
        .await;
        assert_eq!(app.selection(), app.rows().len() - 1);
        assert!(!app.should_quit);
    }

    #[tokio::test]
    async fn history_and_sql_open_overlays() {
        let mut app = App::load(Some(&fixture())).await;
        app.command = "history".to_string();
        app.execute_command().await.unwrap();
        let (title, lines) = app.data_overlay().unwrap();
        assert!(title.contains("history"), "{title}");
        assert!(
            lines.iter().any(|line| line.contains("No Lattice store")),
            "{lines:?}"
        );
        key(&mut app, KeyCode::Esc).await;
        assert!(app.data_overlay().is_none());

        app.command = "sql".to_string();
        app.execute_command().await.unwrap();
        assert!(
            matches!(app.status(), RunStatus::Failed(message) if message.contains("usage: :sql")),
            "{:?}",
            app.status()
        );

        app.command = "sql SELECT 1".to_string();
        app.execute_command().await.unwrap();
        let (title, lines) = app.data_overlay().unwrap();
        assert!(title.contains("sql"), "{title}");
        assert!(
            lines.iter().any(|line| line.contains("No Lattice store")),
            "{lines:?}"
        );
    }

    /// Temp collection dir with a Lattice store holding two runs; the
    /// first has an inline response body for the hydrate path.
    fn record_pet_runs(store: &WorkspaceStore) {
        store
            .record_run(&lattice::NewRun {
                started_at: lattice::now_ms(),
                duration_ms: Some(12),
                request_path: "Pets/List pets",
                request_hash: "abc",
                method: "GET",
                url: "https://example.com/pets",
                status: Some(200),
                res_headers: Some(r#"[{"name":"content-type","value":"application/json"}]"#),
                res_body: lattice::BodyInput::Bytes(b"{\"pets\":[]}"),
                res_content_type: Some("application/json"),
                actor: "human",
                ..Default::default()
            })
            .unwrap();
        store
            .record_run(&lattice::NewRun {
                started_at: lattice::now_ms() + 1,
                duration_ms: Some(40),
                request_path: "Pets/Create pet",
                request_hash: "def",
                method: "POST",
                url: "https://example.com/pets",
                status: Some(500),
                actor: "claude.halo-fullstack",
                ..Default::default()
            })
            .unwrap();
    }

    async fn app_with_store() -> (std::path::PathBuf, App) {
        let dir = unique_temp_dir("facet-tui-s2");
        std::fs::create_dir_all(&dir).unwrap();
        let yaml = dir.join("collection.yml");
        std::fs::copy(fixture(), &yaml).unwrap();
        let store = WorkspaceStore::open(&dir, LatticeConfig::default()).unwrap();
        record_pet_runs(&store);
        drop(store);
        let app = App::load(Some(&yaml)).await;
        assert!(
            app.loaded.is_some(),
            "store fixture loads; status {:?}",
            app.status
        );
        (dir, app)
    }

    /// Two collections in separate directories, each with its own store.
    async fn two_collections() -> (PathBuf, PathBuf, PathBuf, App) {
        let base = unique_temp_dir("facet-tui-open");
        let first = base.join("alpha");
        let second = base.join("beta");
        std::fs::create_dir_all(&first).unwrap();
        std::fs::create_dir_all(&second).unwrap();
        let first_yaml = first.join("collection.yml");
        let second_yaml = second.join("collection.yml");
        std::fs::copy(fixture(), &first_yaml).unwrap();
        std::fs::copy(fixture(), &second_yaml).unwrap();

        // Only the first collection has a recorded run, so a run from it would
        // be visible if the remount leaked state.
        let store = WorkspaceStore::open(&first, LatticeConfig::default()).unwrap();
        store
            .record_run(&lattice::NewRun {
                started_at: lattice::now_ms(),
                duration_ms: Some(12),
                request_path: "Pets/List pets",
                request_hash: "abc",
                method: "GET",
                url: "https://example.com/pets",
                status: Some(200),
                actor: "human",
                ..Default::default()
            })
            .unwrap();
        drop(store);
        WorkspaceStore::open(&second, LatticeConfig::default()).unwrap();

        let mut app = App::load(Some(&first_yaml)).await;
        assert!(
            app.loaded.is_some(),
            "first collection loads; status {:?}",
            app.status
        );
        app.preview_machine_dir(base.join("machine"));
        (base, first_yaml, second_yaml, app)
    }

    #[tokio::test]
    async fn open_mounts_another_collection_without_quitting() {
        let (base, _first, second, mut app) = two_collections().await;

        app.command = format!("open {}", second.display());
        app.execute_command().await.unwrap();

        assert!(!app.should_quit, ":open must not quit the TUI");
        // The workspace root follows the newly opened collection.
        assert_mounted(&app, &second);
        assert!(app.has_collection());
        std::fs::remove_dir_all(&base).ok();
    }

    #[tokio::test]
    async fn open_remount_does_not_bleed_runs_between_collections() {
        let (base, _first, second, mut app) = two_collections().await;

        // Seat a history grid and a response against the first collection.
        app.command = "history".to_string();
        app.execute_command().await.unwrap();
        assert!(
            app.history_grid().is_some(),
            "first collection has a recorded run"
        );
        app.response_origin = Some("run 01K… · replayed view".to_string());

        app.command = format!("open {}", second.display());
        app.execute_command().await.unwrap();

        assert!(
            app.history_grid().is_none(),
            "the previous collection's history grid must not survive a remount"
        );
        assert!(app.response().is_none(), "response pane is cleared");
        assert!(app.last_recording.is_none());

        // The second store is real but empty, so its own history is empty too.
        app.command = "history".to_string();
        app.execute_command().await.unwrap();
        let rows = app.history_grid().map(|grid| grid.rows.len()).unwrap_or(0);
        assert_eq!(rows, 0, "no runs from the prior collection appear");
        std::fs::remove_dir_all(&base).ok();
    }

    #[tokio::test]
    async fn open_picker_lists_recents_from_the_machine_store() {
        let (base, first, second, mut app) = two_collections().await;

        // Mounting registers each collection in the machine store.
        app.command = format!("open {}", second.display());
        app.execute_command().await.unwrap();
        app.command = format!("open {}", first.display());
        app.execute_command().await.unwrap();

        app.command = "recent".to_string();
        app.execute_command().await.unwrap();
        let picker = app.open_picker().unwrap();
        assert!(picker.recents_only);
        assert!(
            picker
                .rows
                .iter()
                .all(|row| row.origin == OpenOrigin::Recent),
            ":recent shows recents only"
        );
        let parents: Vec<PathBuf> = picker
            .rows
            .iter()
            .filter_map(|row| row.path.parent().map(Path::to_path_buf))
            .collect();
        assert!(
            parents.iter().any(|parent| parent.ends_with("beta")),
            "the previously mounted collection is remembered: {:?}",
            picker.rows
        );
        assert!(
            !parents.iter().any(|parent| parent.ends_with("alpha")),
            "the collection already mounted is not offered as a recent"
        );
        std::fs::remove_dir_all(&base).ok();
    }

    #[tokio::test]
    async fn open_picker_enter_mounts_the_selected_collection() {
        let (base, first, second, mut app) = two_collections().await;

        app.command = format!("open {}", second.display());
        app.execute_command().await.unwrap();
        app.command = format!("open {}", first.display());
        app.execute_command().await.unwrap();

        app.command = "recent".to_string();
        app.execute_command().await.unwrap();
        assert!(app.open_picker().unwrap().selected_entry().is_some());

        key(&mut app, KeyCode::Enter).await;

        assert!(app.open_picker().is_none(), "Enter closes the picker");
        assert_mounted(&app, &second);
        std::fs::remove_dir_all(&base).ok();
    }

    #[tokio::test]
    async fn open_picker_filters_and_escapes() {
        let (base, _first, _second, mut app) = two_collections().await;
        app.command = "open".to_string();
        app.execute_command().await.unwrap();
        assert!(app.open_picker().is_some());

        key(&mut app, KeyCode::Char('/')).await;
        assert!(app.open_picker().unwrap().filtering);
        for ch in "zzzznomatch".chars() {
            key(&mut app, KeyCode::Char(ch)).await;
        }
        assert!(app.open_picker().unwrap().visible_indices().is_empty());

        // Esc clears the filter, a second Esc closes the picker.
        key(&mut app, KeyCode::Esc).await;
        assert!(!app.open_picker().unwrap().filtering);
        key(&mut app, KeyCode::Esc).await;
        assert!(app.open_picker().is_none());
        assert!(!app.should_quit, "Esc closes the picker, it never quits");
        std::fs::remove_dir_all(&base).ok();
    }

    #[tokio::test]
    async fn open_confirms_before_discarding_a_dirty_buffer() {
        let (base, _first, second, mut app) = two_collections().await;
        let original_root = app.workspace_root().unwrap();

        app.editor.url = "https://example.com/edited".to_string();
        app.edits.dirty = true;

        app.command = format!("open {}", second.display());
        app.execute_command().await.unwrap();

        // Nothing is mounted yet: the confirm is holding the remount.
        assert_eq!(
            app.open_confirm().map(Path::to_path_buf),
            Some(second.clone())
        );
        assert_eq!(app.workspace_root().unwrap(), original_root);

        // `n` keeps the operator where they are, edit intact.
        key(&mut app, KeyCode::Char('n')).await;
        assert!(app.open_confirm().is_none());
        assert_eq!(app.workspace_root().unwrap(), original_root);
        assert!(app.edits.dirty, "declining the switch keeps the edit");

        // `y` discards and mounts.
        app.command = format!("open {}", second.display());
        app.execute_command().await.unwrap();
        key(&mut app, KeyCode::Char('y')).await;
        assert!(app.open_confirm().is_none());
        assert!(
            !app.edits.dirty,
            "remount resets the dirty flag; status {:?}",
            app.status
        );
        assert_mounted(&app, &second);
        std::fs::remove_dir_all(&base).ok();
    }

    /// Seats a fake in-flight send: the channels a real `run_selected` would
    /// hold, without the network. Returns the sender so a test can queue a
    /// completion the way a finishing background task would.
    fn seat_in_flight(app: &mut App) -> mpsc::Sender<(RunResult, Option<RecordSummary>)> {
        let (sender, receiver) = mpsc::channel(1);
        let (cancel_sender, _cancel_signal) = watch::channel(false);
        app.cancel = Some(cancel_sender);
        app.pending = Some(receiver);
        app.status = RunStatus::Running;
        sender
    }

    /// QA Phase 2, TUI-02 regression. The reported chain was:
    ///   1. tree `j`/`k` reset `status` to Idle even with a send in flight,
    ///   2. `:open` only refused on `RunStatus::Running`, so it proceeded,
    ///   3. `remount` left `pending`/`cancel` alive, so the completion landed
    ///      on the collection that never issued it.
    /// Each link is asserted separately so a future regression names itself.
    #[tokio::test]
    async fn open_refuses_mid_flight_even_after_tree_navigation() {
        let (base, _first, second, mut app) = two_collections().await;
        let original_root = app.workspace_root().unwrap();
        let _sender = seat_in_flight(&mut app);

        // Link 1: navigating the tree must not report Idle over a live send.
        app.focus = Focus::Tree;
        key(&mut app, KeyCode::Char('j')).await;
        assert!(
            app.is_in_flight(),
            "the send is still in flight after tree navigation"
        );
        assert!(
            matches!(app.status(), RunStatus::Running),
            "tree navigation must not clobber Running: {:?}",
            app.status()
        );

        // Link 2: `:open` refuses, and the seated collection is untouched.
        app.command = format!("open {}", second.display());
        app.execute_command().await.unwrap();
        assert_eq!(
            app.workspace_root().unwrap(),
            original_root,
            ":open must not swap collections mid-flight"
        );
        // The wording is pinned, not just the fact of a refusal: Esc alone does
        // not clear the way, because `pending` outlives `cancel` until the task
        // reports. A message that says otherwise sends the operator in a loop.
        let RunStatus::Failed(message) = app.status() else {
            assert!(
                matches!(app.status(), RunStatus::Failed(_)),
                "the refusal is reported: {:?}",
                app.status()
            );
            return;
        };
        assert!(message.contains("in flight"), "{message}");
        assert!(
            message.contains("wait for it to finish"),
            "the refusal must not imply Esc alone unblocks :open: {message}"
        );
        assert!(app.is_in_flight(), "refusing does not cancel the run");

        std::fs::remove_dir_all(&base).ok();
    }

    /// Link 3: `remount` is the last line of defence. `request_open` refuses
    /// while a send is in flight, so this calls the mount path directly -- the
    /// invariant must hold for any future caller that forgets to check, not
    /// only for the one path that currently checks.
    #[tokio::test]
    async fn a_queued_completion_cannot_land_on_the_next_collection() {
        let (base, _first, second, mut app) = two_collections().await;
        let sender = seat_in_flight(&mut app);

        // The background task finishes just as the collection is swapped.
        sender
            .send((
                RunResult::Err("late completion from the previous collection".to_string()),
                None,
            ))
            .await
            .unwrap();

        app.open_path(&second);

        assert_mounted(&app, &second);
        assert!(
            !app.is_in_flight(),
            "remount drops both channels (pending={}, cancel={})",
            app.pending.is_some(),
            app.cancel.is_some()
        );

        // Draining now must be a no-op -- the queued result has nowhere to land.
        app.poll_pending();
        assert!(
            app.response().is_none(),
            "a completion from the previous collection must not surface here"
        );
        assert!(app.last_recording.is_none(), "nor its recording");
        assert!(
            !matches!(app.status(), RunStatus::Failed(_)),
            "nor its failure: {:?}",
            app.status()
        );

        std::fs::remove_dir_all(&base).ok();
    }

    /// The operator's recovery path from the refusal: Esc cancels, the loop
    /// drains the cancelled run against the collection that issued it, and the
    /// switch then goes through. Cancelling alone is not enough -- `pending`
    /// outlives `cancel` until the task actually reports.
    #[tokio::test]
    async fn cancel_then_drain_releases_the_switch() {
        let (base, _first, second, mut app) = two_collections().await;
        let original_root = app.workspace_root().unwrap();
        let sender = seat_in_flight(&mut app);

        app.cancel_run();
        assert!(
            app.is_in_flight(),
            "cancelling signals the task; the run is not over until it reports"
        );
        app.command = format!("open {}", second.display());
        app.execute_command().await.unwrap();
        assert_eq!(
            app.workspace_root().unwrap(),
            original_root,
            "still refused while the cancelled run has not reported"
        );

        // The task reports, the event loop drains it against collection A.
        sender
            .send((RunResult::Err("cancelled".to_string()), None))
            .await
            .unwrap();
        app.poll_pending();
        assert!(!app.is_in_flight(), "the run is over once it reports");

        app.command = format!("open {}", second.display());
        app.execute_command().await.unwrap();
        // The switch goes through once nothing is in flight.
        assert_mounted(&app, &second);
        std::fs::remove_dir_all(&base).ok();
    }

    /// The guard is the live channel, not the status. A run whose status has
    /// been reset to Idle by unrelated UI work is still a run.
    #[tokio::test]
    async fn in_flight_is_the_channel_not_the_status() {
        let (base, _first, second, mut app) = two_collections().await;
        let original_root = app.workspace_root().unwrap();
        let _sender = seat_in_flight(&mut app);

        // Force the exact state the bug produced: channels live, status Idle.
        app.status = RunStatus::Idle;
        assert!(app.is_in_flight());

        app.command = format!("open {}", second.display());
        app.execute_command().await.unwrap();
        assert_eq!(
            app.workspace_root().unwrap(),
            original_root,
            "an Idle status over a live channel must still refuse"
        );

        std::fs::remove_dir_all(&base).ok();
    }

    /// Tree navigation keeps its ordinary behaviour when nothing is running:
    /// the response pane belongs to the request you moved off.
    #[tokio::test]
    async fn tree_navigation_still_clears_the_response_when_idle() {
        let (base, _first, _second, mut app) = two_collections().await;
        app.response_origin = Some("run 01K… · replayed view".to_string());
        app.status = RunStatus::Failed("previous".to_string());
        app.focus = Focus::Tree;

        key(&mut app, KeyCode::Char('j')).await;

        assert!(!app.is_in_flight());
        assert!(app.response().is_none());
        assert!(
            matches!(app.status(), RunStatus::Idle),
            "idle navigation still resets status: {:?}",
            app.status()
        );
        std::fs::remove_dir_all(&base).ok();
    }

    #[tokio::test]
    async fn open_failure_keeps_the_current_collection() {
        let (base, _first, _second, mut app) = two_collections().await;
        let original_root = app.workspace_root().unwrap();

        app.command = "open /nonexistent/nope.yml".to_string();
        app.execute_command().await.unwrap();

        assert_eq!(
            app.workspace_root().unwrap(),
            original_root,
            "a bad path must not unmount the seated collection"
        );
        assert!(
            matches!(app.status(), RunStatus::Failed(message) if message.contains("open failed")),
            "the failure is reported: {:?}",
            app.status()
        );
        std::fs::remove_dir_all(&base).ok();
    }

    #[tokio::test]
    async fn collection_path_is_available_for_chrome() {
        let (base, first, _second, app) = two_collections().await;
        let shown = app.collection_path_short().unwrap();
        assert!(
            first
                .display()
                .to_string()
                .ends_with(shown.trim_start_matches("~/"))
                || shown.contains("collection.yml"),
            "chrome shows a usable path: {shown}"
        );
        std::fs::remove_dir_all(&base).ok();
    }

    fn selected_history_path(app: &App) -> String {
        app.history_grid()
            .unwrap()
            .selected_row()
            .unwrap()
            .request_path
            .clone()
    }

    #[tokio::test]
    async fn history_opens_a_grid_with_run_ids() {
        let (dir, mut app) = app_with_store().await;
        assert!(app.lattice_ready());
        app.command = "history".to_string();
        app.execute_command().await.unwrap();
        assert!(app.data_overlay().is_none(), "grid replaced the dump");
        let grid = app.history_grid().unwrap();
        assert_eq!(grid.rows.len(), 2);
        // Newest first: the POST 500 is row zero.
        let row = grid.selected_row().unwrap();
        assert_eq!(row.request_path, "Pets/Create pet");
        assert!(!row.id.is_empty(), "run id visible");

        // j/k move, gg/G jump, Esc closes without quitting.
        key(&mut app, KeyCode::Char('j')).await;
        assert_eq!(selected_history_path(&app), "Pets/List pets");
        keys(&mut app, &[KeyCode::Char('k'), KeyCode::Char('G')]).await;
        assert_eq!(selected_history_path(&app), "Pets/List pets");
        keys(&mut app, &[KeyCode::Char('g'), KeyCode::Char('g')]).await;
        assert_eq!(selected_history_path(&app), "Pets/Create pet");
        key(&mut app, KeyCode::Esc).await;
        assert!(app.history_grid().is_none());
        assert!(!app.should_quit);

        drop(std::fs::remove_dir_all(&dir));
    }

    #[tokio::test]
    async fn history_enter_hydrates_the_response_pane() {
        let (dir, mut app) = app_with_store().await;
        app.command = "history".to_string();
        app.execute_command().await.unwrap();
        // Move to the 200 run with the inline body and hydrate it.
        keys(&mut app, &[KeyCode::Char('j'), KeyCode::Enter]).await;

        assert!(app.history_grid().is_none(), "hydrate closes the grid");
        assert_eq!(app.focus(), Focus::Response);
        let response = app.response().unwrap();
        assert_eq!(response.status, 200);
        assert_eq!(response.reason, "OK");
        assert_eq!(response.url, "https://example.com/pets");
        assert_eq!(response.body, "{\"pets\":[]}");
        assert_eq!(
            response.headers,
            vec![("content-type".to_string(), "application/json".to_string())]
        );
        let origin = app.response_origin().unwrap();
        assert!(origin.starts_with("run 01"), "{origin}");
        assert!(origin.ends_with("· replayed view"), "{origin}");

        // A live send result supersedes the replayed view's title.
        app.apply_run_result(RunResult::Ok(ResponseView {
            status: 200,
            reason: "OK".to_string(),
            url: "https://example.com/pets".to_string(),
            duration: Duration::from_millis(3),
            headers: Vec::new(),
            body: "{}".to_string(),
            body_len: 2,
        }));
        assert!(app.response_origin().is_none());

        drop(std::fs::remove_dir_all(&dir));
    }

    #[tokio::test]
    async fn history_y_yanks_the_run_id() {
        let (dir, mut app) = app_with_store().await;
        app.command = "history".to_string();
        app.execute_command().await.unwrap();
        let id = app
            .history_grid()
            .unwrap()
            .selected_row()
            .unwrap()
            .id
            .clone();
        key(&mut app, KeyCode::Char('y')).await;
        let grid = app.history_grid().unwrap();
        assert_eq!(
            grid.notice.as_deref(),
            Some(format!("yanked {id}").as_str())
        );

        // Y on a run without a blob body says so instead of yanking.
        key(&mut app, KeyCode::Char('Y')).await;
        let grid = app.history_grid().unwrap();
        assert!(
            grid.notice
                .as_deref()
                .is_some_and(|note| note.contains("no response body hash")),
            "{:?}",
            grid.notice
        );

        drop(std::fs::remove_dir_all(&dir));
    }

    #[tokio::test]
    async fn history_slash_filters_by_selector() {
        let (dir, mut app) = app_with_store().await;
        app.command = "history".to_string();
        app.execute_command().await.unwrap();
        key(&mut app, KeyCode::Char('/')).await;
        for ch in "create".chars() {
            key(&mut app, KeyCode::Char(ch)).await;
        }
        key(&mut app, KeyCode::Enter).await;
        let grid = app.history_grid().unwrap();
        assert_eq!(grid.visible_indices().len(), 1);
        assert_eq!(grid.selected_row().unwrap().request_path, "Pets/Create pet");
        // Esc while not filtering closes the grid.
        key(&mut app, KeyCode::Esc).await;
        assert!(app.history_grid().is_none());

        drop(std::fs::remove_dir_all(&dir));
    }

    #[tokio::test]
    async fn history_session_toggle_needs_facet_session() {
        let (dir, mut app) = app_with_store().await;
        app.command = "history".to_string();
        app.execute_command().await.unwrap();
        // The test harness scrubs FACET_SESSION, so `s` explains itself.
        if facet_record::session_from_env().is_none() {
            key(&mut app, KeyCode::Char('s')).await;
            let grid = app.history_grid().unwrap();
            assert_eq!(
                grid.notice.as_deref(),
                Some("FACET_SESSION not set"),
                "{:?}",
                grid.notice
            );
            assert!(!grid.session_only);
        }
        drop(std::fs::remove_dir_all(&dir));
    }

    fn record_sparkline_runs(dir: &Path) {
        let store = WorkspaceStore::open(dir, LatticeConfig::default()).unwrap();
        for (status, offset) in [(Some(500), 10), (None, 20)] {
            store
                .record_run(&lattice::NewRun {
                    started_at: lattice::now_ms() + offset,
                    duration_ms: Some(5),
                    request_path: "Pets/List pets",
                    request_hash: "abc",
                    method: "GET",
                    url: "https://example.com/pets",
                    status,
                    error: status.is_none().then_some("connection refused"),
                    actor: "human",
                    ..Default::default()
                })
                .unwrap();
        }
    }

    #[tokio::test]
    async fn history_sparkline_follows_the_focused_selector() {
        let (dir, mut app) = app_with_store().await;
        // Two more "Pets/List pets" runs: a 500 and a transport error, so
        // that selector has a three-cell line ending in stone.
        record_sparkline_runs(&dir);
        app.command = "history".to_string();
        app.execute_command().await.unwrap();
        // Newest run overall is the error run of "Pets/List pets".
        let grid = app.history_grid().unwrap();
        assert_eq!(grid.sparkline_selector.as_deref(), Some("Pets/List pets"));
        assert_eq!(
            grid.sparkline,
            vec![Some(200), Some(500), None],
            "oldest → newest, None = unrecorded"
        );

        // j within the same selector keeps the line; the next j lands on
        // "Pets/Create pet" and repaints.
        key(&mut app, KeyCode::Char('j')).await;
        assert_eq!(
            app.history_grid().unwrap().sparkline,
            vec![Some(200), Some(500), None],
            "same selector: no requery, no repaint"
        );
        key(&mut app, KeyCode::Char('j')).await;
        let grid = app.history_grid().unwrap();
        assert_eq!(grid.sparkline_selector.as_deref(), Some("Pets/Create pet"));
        assert_eq!(grid.sparkline, vec![Some(500)]);

        // Closing the grid clears nothing but never queries either.
        key(&mut app, KeyCode::Esc).await;
        assert!(app.history_grid().is_none());

        drop(std::fs::remove_dir_all(&dir));
    }

    #[tokio::test]
    async fn sql_reads_an_existing_store() {
        let (dir, mut app) = app_with_store().await;
        app.command = "sql SELECT status, method, request_path FROM runs".to_string();
        app.execute_command().await.unwrap();
        let (_, lines) = app.data_overlay().unwrap();
        assert!(
            lines.iter().any(|line| line.contains("List pets")),
            "{lines:?}"
        );

        drop(std::fs::remove_dir_all(&dir));
    }

    #[tokio::test]
    async fn open_bundled_directory_mounts_collection() {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../foundry/facet/collections/github");
        let mut app = App::load(None).await;
        app.command = format!("open {}", path.display());
        app.execute_command().await.unwrap();
        assert_eq!(app.collection_name(), Some("GitHub (Halo agent)"));
        assert!(app.has_collection());
    }

    #[tokio::test]
    async fn focus_gained_reloads_live_theme() {
        let mut app = App::load(None).await;
        let redraw = app
            .handle_event(crossterm::event::Event::FocusGained)
            .await
            .unwrap();
        assert!(redraw);
    }

    /// Selects the request named `name` and syncs the editor, as a tree
    /// click does.
    fn select_request_named(app: &mut App, name: &str) {
        let mut found = false;
        for _ in 0..app.rows().len() {
            let matches = app
                .selected_request()
                .and_then(|(_, request)| request.metadata.name.as_deref())
                == Some(name);
            if matches {
                app.refresh_editor_from_selection();
                found = true;
                break;
            }
            app.tree.move_selection(1);
        }
        assert!(found, "no request named {name}");
    }

    #[tokio::test]
    async fn send_lock_is_open_for_plain_send_without_environment() {
        let app = App::load(Some(&fixture())).await;
        assert_eq!(app.active_environment(), None);
        let (request, redact, lock) = app.prepared_request_with_redact().unwrap();
        assert!(
            request
                .url
                .as_deref()
                .is_some_and(|url| url.contains("api.example.com/pets")),
            "prepared URL: {:?}",
            request.url
        );
        assert_eq!(request.method.as_deref(), Some("GET"));
        assert_eq!(lock, TransportLock::Open);
        assert!(!lock.is_locked());
        assert!(redact.is_empty());
    }

    #[tokio::test]
    async fn send_lock_keeps_secret_send_locked() {
        let dir = unique_temp_dir("facet-tui-lock");
        std::fs::create_dir_all(&dir).unwrap();
        let yaml = dir.join("collection.yml");
        std::fs::copy(
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../../tests/fixtures/opencollection/phase4-environments.yml"),
            &yaml,
        )
        .unwrap();
        let mut app = App::load(Some(&yaml)).await;
        select_request_named(&mut app, "Secret variable");

        // With no environment the reference is unclassified but unsupplied.
        let request = app.selected_request().map(|(_, r)| r.clone()).unwrap();
        assert_eq!(app.send_lock(&request), TransportLock::Open);

        app.command = "env development".to_string();
        app.execute_command().await.unwrap();
        assert_eq!(app.active_environment_name(), Some("development"));
        assert_eq!(app.send_lock(&request), TransportLock::SecretReferenced);
        // No stored value: the send stops before transport, naming the
        // variable only.
        let error = app.prepared_request_with_redact().unwrap_err();
        assert!(error.contains("secretToken"), "{error}");

        // A selection that no longer names an environment stays locked.
        app.active_environment = Some(app.environments().len());
        let (_, _, lock) = app.prepared_request_with_redact().unwrap();
        assert_eq!(lock, TransportLock::DiscoveryFailed);
        std::fs::remove_dir_all(&dir).ok();
    }

    /// A bundled collection in a temp dir, with a store beside it so an
    /// allowed run would record, and one request to `url` carrying
    /// `item_facet` as its item-level YAML.
    async fn app_with_policy(tag: &str, url: &str, item_facet: &str) -> (PathBuf, App) {
        let dir = unique_temp_dir(&format!("facet-tui-{tag}"));
        std::fs::create_dir_all(&dir).unwrap();
        let yaml = dir.join("collection.yml");
        std::fs::write(
            &yaml,
            format!(
                "opencollection: 1.0.0\n\
                 info:\n  name: Policy\n\
                 bundled: true\n\
                 items:\n\
                 \x20 - info:\n      name: Ping\n      type: http\n      seq: 1\n\
                 \x20   {item_facet}\n\
                 \x20   http:\n      method: GET\n      url: {url}\n"
            ),
        )
        .unwrap();
        drop(WorkspaceStore::open(&dir, LatticeConfig::default()).unwrap());
        let app = App::load(Some(&yaml)).await;
        assert!(
            app.selected_request().is_some(),
            "collection loads; status {:?}",
            app.status
        );
        (dir, app)
    }

    fn stored_runs(dir: &Path) -> usize {
        WorkspaceStore::open(dir, LatticeConfig::default())
            .unwrap()
            .history(&HistoryQuery::default())
            .unwrap()
            .len()
    }

    /// A loopback server that answers one request with `200 ok`. Joining
    /// the handle proves the request reached it.
    fn accept_with_timeout(listener: &std::net::TcpListener) -> std::net::TcpStream {
        listener.set_nonblocking(true).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            match listener.accept() {
                Ok((stream, _)) => {
                    stream.set_nonblocking(false).unwrap();
                    return stream;
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    assert!(
                        Instant::now() < deadline,
                        "server timed out waiting for request"
                    );
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(error) => {
                    assert!(!error.to_string().is_empty(), "accept failed: {error}");
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
        }
    }

    fn one_shot_server() -> (String, std::thread::JoinHandle<()>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/ping", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            use std::io::{Read, Write};
            let mut stream = accept_with_timeout(&listener);
            let mut buffer = [0_u8; 1024];
            drop(stream.read(&mut buffer));
            stream
                .write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 2\r\nconnection: close\r\n\r\nok")
                .unwrap();
        });
        (url, server)
    }

    async fn finish_send(app: &mut App) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while app.is_in_flight() {
            assert!(Instant::now() < deadline, "send did not finish");
            app.poll_pending();
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    #[tokio::test]
    async fn forbidden_request_is_sent_but_writes_no_row() {
        let (url, server) = one_shot_server();
        let (dir, mut app) =
            app_with_policy("policy-forbid", &url, "facet: { record: false }").await;

        app.run_selected().await.unwrap();
        finish_send(&mut app).await;
        server.join().unwrap();

        assert!(
            matches!(app.status, RunStatus::Done { status: 200, .. }),
            "{:?}",
            app.status
        );
        let summary = app.last_recording().unwrap();
        assert_eq!(summary.note, "facet_policy");
        assert_eq!(summary.run_id, None);
        assert_eq!(stored_runs(&dir), 0);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn invalid_facet_key_stops_the_send() {
        // Nothing listens here; the send must never be attempted.
        let (dir, mut app) = app_with_policy(
            "policy-invalid",
            "http://127.0.0.1:9/never",
            "facet: { record: sk-live-canary }",
        )
        .await;

        app.run_selected().await.unwrap();

        assert!(!app.is_in_flight(), "nothing was sent");
        let RunStatus::Failed(message) = &app.status else {
            assert!(
                matches!(&app.status, RunStatus::Failed(_)),
                "expected a failed status, got {:?}",
                app.status
            );
            return;
        };
        assert!(message.starts_with("facet_key_invalid"), "{message}");
        assert!(message.contains("facet.record"), "{message}");
        assert!(!message.contains("sk-live-canary"), "{message}");
        assert!(app.last_recording().is_none());
        assert_eq!(stored_runs(&dir), 0);
        std::fs::remove_dir_all(&dir).ok();
    }

    const PROBE_ROOT: &str = "FACET_TUI_PROBE_ROOT";
    const GH_CANARY: &str = "gho_tui_switch_canary";

    /// A `/bin/sh` stub that appends its argv to `marker`, answers
    /// `git -C DIR rev-parse HEAD` with a fixed SHA, and prints the canary
    /// for `gh auth token`.
    fn marker_stub(dir: &Path, name: &str) -> (PathBuf, PathBuf) {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join(name);
        let marker = dir.join(format!("{name}.called"));
        std::fs::write(
            &path,
            format!(
                "#!/bin/sh\n\
                 echo \"$*\" >> '{}'\n\
                 if [ \"$3\" = rev-parse ]; then echo 0123456789abcdef0123456789abcdef01234567; fi\n\
                 if [ \"$1\" = auth ]; then echo {GH_CANARY}; fi\n\
                 exit 0\n",
                marker.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        (path, marker)
    }

    fn probe_root() -> PathBuf {
        PathBuf::from(std::env::var_os(PROBE_ROOT).unwrap())
    }

    fn run_probe_child(test: &str, root: &Path, subprocess: Option<&str>) -> PathBuf {
        let (gh, gh_marker) = marker_stub(root, "gh");
        let (git, _git_marker) = marker_stub(root, "git");
        let mut child = std::process::Command::new(std::env::current_exe().unwrap());
        child
            .args([
                "--exact",
                test,
                "--ignored",
                "--nocapture",
                "--test-threads=1",
            ])
            .env(PROBE_ROOT, root)
            .env("FACET_GH", &gh)
            .env("FACET_GIT", &git)
            .env_remove("FACET_NO_SUBPROCESS")
            .env_remove("FACET_NO_RECORD")
            .env_remove("FACET_SESSION")
            .env_remove("FACET_KUBECONFIG")
            .env_remove("GH_TOKEN")
            .env_remove("GITHUB_TOKEN");
        if let Some(value) = subprocess {
            child.env("FACET_NO_SUBPROCESS", value);
        }
        let out = child.output().unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            out.status.success(),
            "{test} failed\n{stdout}\n{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(
            stdout.contains(&format!("{test} ... ok")),
            "{test} did not run: {stdout}"
        );
        gh_marker
    }

    #[test]
    fn bundled_collection_records_at_workspace_root() {
        let root = unique_temp_dir("facet-tui-record-probe");
        std::fs::create_dir_all(&root).unwrap();
        let gh_marker = run_probe_child("app::tests::record_probe_child", &root, None);
        assert!(!gh_marker.exists(), "gh ran for a plain send");
        assert!(root.join("bundled/.facet/lattice.db").exists());
        assert!(root.join("directory/.facet/lattice.db").exists());
        assert!(!root.join("never/.facet").exists());
        drop(std::fs::remove_dir_all(&root));
    }

    #[test]
    fn github_token_probe_child_runs_only_for_github() {
        let root = unique_temp_dir("facet-tui-github-probe");
        std::fs::create_dir_all(&root).unwrap();
        let gh_marker = run_probe_child("app::tests::github_token_probe_child", &root, None);
        assert!(gh_marker.exists(), "gh ran for api.github.com");
        drop(std::fs::remove_dir_all(&root));
    }

    #[test]
    fn github_token_probe_child_refuses_subprocesses() {
        let root = unique_temp_dir("facet-tui-github-disabled");
        std::fs::create_dir_all(&root).unwrap();
        let gh_marker = run_probe_child(
            "app::tests::github_token_disabled_probe_child",
            &root,
            Some("1"),
        );
        assert!(!gh_marker.exists(), "gh ran under FACET_NO_SUBPROCESS");
        drop(std::fs::remove_dir_all(&root));
    }

    #[tokio::test]
    #[ignore = "run in its own process by bundled_collection_records_at_workspace_root"]
    async fn record_probe_child() {
        let root = probe_root();
        probe_bundled_send(&root).await;
        probe_directory_send(&root).await;
        probe_never_send(&root).await;
    }

    fn large_one_shot_server() -> (String, std::thread::JoinHandle<()>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/large", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            use std::io::{Read, Write};
            let mut stream = accept_with_timeout(&listener);
            let mut buffer = [0_u8; 1024];
            drop(stream.read(&mut buffer));
            let body = vec![b'B'; 70_000];
            let head = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: text/plain\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                body.len()
            );
            stream.write_all(head.as_bytes()).unwrap();
            stream.write_all(&body).unwrap();
        });
        (url, server)
    }

    fn write_bundled_probe(dir: &Path, url: &str, facet: &str) {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(
            dir.join("collection.yml"),
            format!(
                "opencollection: 1.0.0\n\
                 info:\n  name: RecordProbe\n\
                 {facet}bundled: true\n\
                 items:\n\
                 \x20 - info:\n      name: Ping\n      type: http\n      seq: 1\n\
                 \x20   http:\n      method: GET\n      url: {url}\n"
            ),
        )
        .unwrap();
    }

    fn write_directory_probe(dir: &Path, url: &str) {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(
            dir.join("opencollection.yml"),
            "opencollection: 1.0.0\ninfo:\n  name: DirProbe\nbundled: false\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("ping.yml"),
            format!(
                "info:\n  name: Ping\n  type: http\n  seq: 1\n\
                 http:\n  method: GET\n  url: {url}\n"
            ),
        )
        .unwrap();
    }

    async fn send_large_probe(app: &mut App, server: std::thread::JoinHandle<()>) {
        app.run_selected().await.unwrap();
        finish_send(app).await;
        server.join().unwrap();
        assert!(
            matches!(app.status, RunStatus::Done { status: 200, .. }),
            "{:?}",
            app.status
        );
    }

    fn assert_recorded_blob_and_tag(dir: &Path) {
        let store = WorkspaceStore::open_existing(dir, LatticeConfig::default())
            .unwrap()
            .unwrap();
        let rows = store
            .history(&HistoryQuery {
                limit: 50,
                ..HistoryQuery::default()
            })
            .unwrap();
        assert_eq!(rows.len(), 1, "one run row");
        let Some(row) = rows.first() else {
            return;
        };
        let tags = row.tags.clone().unwrap_or_default();
        assert!(
            tags.contains("git:0123456789abcdef0123456789abcdef01234567"),
            "{tags}"
        );
        assert!(
            row.res_body.hash.is_some(),
            "response body should be a blob: {row:?}"
        );
        let hash = row.res_body.hash.as_deref().unwrap();
        let blob = dir.join(".facet/blobs").join(hash);
        assert!(blob.is_file(), "blob missing at {}", blob.display());
        assert_eq!(
            std::fs::read(&blob).unwrap().len(),
            70_000,
            "blob keeps the body"
        );
        assert_eq!(
            store.response_body(row).unwrap().unwrap().len(),
            70_000,
            "store reads the blob back"
        );
    }

    async fn probe_bundled_send(root: &Path) {
        let dir = root.join("bundled");
        let (url, server) = large_one_shot_server();
        write_bundled_probe(&dir, &url, "");
        let mut app = App::load(Some(&dir.join("collection.yml"))).await;
        assert!(app.selected_request().is_some(), "{:?}", app.status);
        send_large_probe(&mut app, server).await;
        assert_eq!(app.last_recording().unwrap().note, "recorded");
        assert!(app.last_recording().unwrap().run_id.is_some());
        assert!(dir.join(".facet/lattice.db").is_file());
        assert_recorded_blob_and_tag(&dir);
    }

    async fn probe_directory_send(root: &Path) {
        let dir = root.join("directory");
        let (url, server) = large_one_shot_server();
        write_directory_probe(&dir, &url);
        let mut app = App::load(Some(&dir)).await;
        assert!(app.selected_request().is_some(), "{:?}", app.status);
        send_large_probe(&mut app, server).await;
        assert_eq!(app.last_recording().unwrap().note, "recorded");
        assert!(dir.join(".facet/lattice.db").is_file());
        assert_recorded_blob_and_tag(&dir);
    }

    async fn probe_never_send(root: &Path) {
        let dir = root.join("never");
        let (url, server) = large_one_shot_server();
        write_bundled_probe(&dir, &url, "facet:\n  record: never\n");
        let mut app = App::load(Some(&dir.join("collection.yml"))).await;
        assert!(app.selected_request().is_some(), "{:?}", app.status);
        send_large_probe(&mut app, server).await;
        let summary = app.last_recording().unwrap();
        assert_eq!(summary.note, "facet_policy");
        assert_eq!(summary.run_id, None);
        assert!(
            !dir.join(".facet").exists(),
            "record: never writes no store"
        );
    }

    #[tokio::test]
    async fn no_root_send_writes_nothing() {
        let mut app = App::load(None).await;
        assert!(app.selected_request().is_none());
        app.run_selected().await.unwrap();
        assert!(!app.is_in_flight());
        assert!(
            matches!(app.status(), RunStatus::Failed(message) if message.contains("no request selected")),
            "{:?}",
            app.status
        );
    }

    fn write_github_probe(dir: &Path, url: &str) {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(
            dir.join("collection.yml"),
            format!(
                "opencollection: 1.0.0\n\
                 info:\n  name: GitHubProbe\n\
                 bundled: true\n\
                 items:\n\
                 \x20 - info:\n      name: User\n      type: http\n      seq: 1\n\
                 \x20   http:\n      method: GET\n      url: {url}\n\
                 \x20     headers:\n\
                 \x20       - name: Authorization\n          value: \"Bearer {{{{githubToken}}}}\"\n"
            ),
        )
        .unwrap();
    }

    async fn probe_github_refusal(root: &Path) {
        let dir = root.join("refusal");
        write_github_probe(&dir, "http://127.0.0.1:9/user");
        let mut app = App::load(Some(&dir.join("collection.yml"))).await;
        app.run_selected().await.unwrap();
        assert!(!app.is_in_flight());
        let RunStatus::Failed(message) = app.status() else {
            assert!(
                matches!(app.status(), RunStatus::Failed(_)),
                "expected refusal, got {:?}",
                app.status()
            );
            return;
        };
        assert!(message.contains("github_token_host_refused"), "{message}");
        assert!(message.contains("127.0.0.1"), "{message}");
        assert!(!message.contains(GH_CANARY), "{message}");
        assert!(
            !root.join("gh.called").exists(),
            "gh ran for a foreign host"
        );
        assert!(!dir.join(".facet").exists(), "refusal records nothing");
        let screen = dump_screen(&app);
        assert!(!screen.contains(GH_CANARY), "screen leaked token");
    }

    fn token_echo_response() -> HttpResponse {
        let mut body = vec![b'x'; 70_000];
        body.extend_from_slice(GH_CANARY.as_bytes());
        HttpResponse {
            status: 200,
            reason: format!("OK {GH_CANARY}"),
            url: format!("https://api.github.com/user?token={GH_CANARY}"),
            duration: Duration::from_millis(5),
            size: body.len(),
            headers: vec![
                probe_http::ResponseHeader {
                    name: "content-type".to_string(),
                    value: "text/plain".to_string(),
                },
                probe_http::ResponseHeader {
                    name: "x-echo".to_string(),
                    value: GH_CANARY.to_string(),
                },
            ],
            body,
            body_complete: true,
            body_file: None,
            body_retention_error: None,
        }
    }

    fn dump_screen(app: &App) -> String {
        let backend = ratatui::backend::TestBackend::new(120, 32);
        let mut terminal = ratatui::Terminal::new(backend).unwrap();
        app.render_to(&mut terminal).unwrap();
        let buffer = terminal.backend().buffer();
        let mut out = String::new();
        for y in 0..buffer.area.height {
            for x in 0..buffer.area.width {
                out.push_str(buffer[(x, y)].symbol());
            }
            out.push('\n');
        }
        out
    }

    fn assert_no_canary_tree(path: &Path) {
        if path.is_dir() {
            for entry in std::fs::read_dir(path).unwrap().filter_map(Result::ok) {
                assert_no_canary_tree(&entry.path());
            }
            return;
        }
        let bytes = std::fs::read(path).unwrap();
        assert!(
            !bytes
                .windows(GH_CANARY.len())
                .any(|w| w == GH_CANARY.as_bytes()),
            "canary leaked in {}",
            path.display()
        );
    }

    fn probe_send_plan(
        record_dir: PathBuf,
        request: HttpRequest,
        redact: Vec<Zeroizing<String>>,
        lock: TransportLock,
    ) -> SendPlan {
        SendPlan {
            root: Some(record_dir.clone()),
            selector: Some("items/0".to_string()),
            environment: None,
            request: request.clone(),
            redact,
            lock,
            sendable: request,
            options: ExecutionOptions {
                base_directory: Some(record_dir),
                response_cache: None,
            },
            policy: RecordPolicy::Allowed,
            should_record: true,
            actor: "probe".to_string(),
            session: None,
        }
    }

    fn assert_redacted_screen(app: &mut App, redact: &[Zeroizing<String>], summary: RecordSummary) {
        let view = redacted_response_view(token_echo_response(), redact);
        assert!(!view.body.contains(GH_CANARY));
        assert!(!view.headers.iter().any(|(_, v)| v.contains(GH_CANARY)));
        assert!(!view.reason.contains(GH_CANARY));
        assert!(!view.url.contains(GH_CANARY));
        app.response = Some(view);
        app.status = RunStatus::Done {
            status: 200,
            duration: Duration::ZERO,
        };
        app.last_recording = Some(summary);
        let screen = dump_screen(app);
        assert!(!screen.contains(GH_CANARY), "screen leaked token");
        let message = redacted_text(&format!("transport error with {GH_CANARY}"), redact);
        assert!(!message.contains(GH_CANARY), "{message}");
        app.status = RunStatus::Failed(message);
        let screen = dump_screen(app);
        assert!(!screen.contains(GH_CANARY), "status screen leaked token");
    }

    async fn probe_github_locked(root: &Path) {
        let dir = root.join("github");
        write_github_probe(&dir, "https://api.github.com/user");
        let mut app = App::load(Some(&dir.join("collection.yml"))).await;
        let (request, redact, lock) = app.prepared_request_with_redact().unwrap();
        assert_eq!(lock, TransportLock::SecretReferenced);
        assert!(lock.is_locked());
        assert!(
            request.headers.iter().any(|h| h.value.contains(GH_CANARY)),
            "resolved request carries the gh token"
        );
        assert!(redact.iter().any(|v| v.as_str() == GH_CANARY));
        assert!(root.join("gh.called").exists(), "gh ran for api.github.com");
        let record_dir = root.join("record");
        std::fs::create_dir_all(&record_dir).unwrap();
        let plan = probe_send_plan(record_dir.clone(), request, redact.clone(), lock);
        let outcome = redact_outcome(Ok(token_echo_response()), &redact);
        let summary = send_record_summary(&plan, lattice::now_ms(), 5, &outcome);
        assert_eq!(summary.note, "recorded", "{summary:?}");
        assert!(summary.run_id.is_some());
        assert!(!format!("{summary:?}").contains(GH_CANARY));
        assert_no_canary_tree(&record_dir);
        assert_redacted_screen(&mut app, &redact, summary);
    }

    #[tokio::test]
    #[ignore = "run in its own process by github_token_probe_child_runs_only_for_github"]
    async fn github_token_probe_child() {
        let root = probe_root();
        probe_github_refusal(&root).await;
        probe_github_locked(&root).await;
    }

    #[tokio::test]
    #[ignore = "run in its own process by github_token_probe_child_refuses_subprocesses"]
    async fn github_token_disabled_probe_child() {
        let root = probe_root();
        let dir = root.join("disabled");
        write_github_probe(&dir, "https://api.github.com/user");
        let mut app = App::load(Some(&dir.join("collection.yml"))).await;
        app.run_selected().await.unwrap();
        assert!(!app.is_in_flight());
        let RunStatus::Failed(message) = app.status() else {
            assert!(
                matches!(app.status(), RunStatus::Failed(_)),
                "expected refusal, got {:?}",
                app.status()
            );
            return;
        };
        assert!(message.starts_with("subprocess_disabled"), "{message}");
        assert!(message.contains("FACET_NO_SUBPROCESS"), "{message}");
        assert!(!message.contains(GH_CANARY), "{message}");
        assert!(!root.join("gh.called").exists(), "gh ran under the switch");
        assert!(!dir.join(".facet").exists(), "refusal records nothing");
        let screen = dump_screen(&app);
        assert!(!screen.contains(GH_CANARY), "screen leaked token");
    }

    /// A bundled collection in its own temp dir whose one request sends
    /// the file at `file_path` as its body.
    async fn app_with_file_body(tag: &str, url: &str, file_path: &str) -> (PathBuf, App) {
        let dir = unique_temp_dir(&format!("facet-tui-{tag}"));
        std::fs::create_dir_all(&dir).unwrap();
        let yaml = dir.join("collection.yml");
        std::fs::write(
            &yaml,
            format!(
                "opencollection: 1.0.0\n\
                 info:\n  name: Files\n\
                 bundled: true\n\
                 items:\n\
                 \x20 - info:\n      name: Upload\n      type: http\n      seq: 1\n\
                 \x20   http:\n      method: POST\n      url: {url}\n\
                 \x20     body:\n        type: file\n        data:\n\
                 \x20         - filePath: {file_path}\n            contentType: text/plain\n            selected: true\n"
            ),
        )
        .unwrap();
        drop(WorkspaceStore::open(&dir, LatticeConfig::default()).unwrap());
        let app = App::load(Some(&yaml)).await;
        assert!(
            app.selected_request().is_some(),
            "collection loads; status {:?}",
            app.status
        );
        (dir, app)
    }

    /// H7: a file body outside the collection root never reaches the
    /// network, through `..` or an absolute path. The TUI has no flag to
    /// let it through, and the status names neither the path nor the file.
    #[tokio::test]
    async fn file_body_outside_root_stops_the_send() {
        let outside = unique_temp_dir("facet-tui-outside-canary");
        std::fs::create_dir_all(&outside).unwrap();
        let secret = outside.join("secret-canary.txt");
        std::fs::write(&secret, "outside-canary-bytes").unwrap();
        let outside_name = outside.file_name().unwrap().to_str().unwrap().to_string();
        for (tag, file_path) in [
            (
                "file-dotdot",
                format!("../{outside_name}/secret-canary.txt"),
            ),
            ("file-absolute", secret.display().to_string()),
        ] {
            // Nothing listens here; the send must never be attempted.
            let (dir, mut app) =
                app_with_file_body(tag, "http://127.0.0.1:9/never", &file_path).await;

            app.run_selected().await.unwrap();

            assert!(!app.is_in_flight(), "{tag}: nothing was sent");
            let RunStatus::Failed(message) = &app.status else {
                assert!(
                    matches!(&app.status, RunStatus::Failed(_)),
                    "{tag}: expected a failed status, got {:?}",
                    app.status
                );
                continue;
            };
            assert!(
                message.starts_with("file_body_outside_root"),
                "{tag}: {message}"
            );
            assert!(message.contains("outside_root"), "{tag}: {message}");
            assert!(!message.contains("secret-canary"), "{tag}: {message}");
            assert!(!message.contains(&outside_name), "{tag}: {message}");
            assert!(app.last_recording().is_none(), "{tag}");
            assert_eq!(stored_runs(&dir), 0, "{tag}");
            std::fs::remove_dir_all(&dir).ok();
        }
        std::fs::remove_dir_all(&outside).ok();
    }

    /// H7: a relative file body inside a bundled collection resolves
    /// against the collection directory, and its bytes are sent.
    fn inside_root_server() -> (String, std::thread::JoinHandle<Vec<u8>>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/upload", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            use std::io::{Read, Write};
            let mut stream = accept_with_timeout(&listener);
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut seen = Vec::new();
            let mut buffer = [0_u8; 1024];
            while !String::from_utf8_lossy(&seen).contains("inside-root-bytes") {
                match stream.read(&mut buffer) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        let Some(chunk) = buffer.get(..n) else {
                            break;
                        };
                        seen.extend_from_slice(chunk);
                    }
                }
            }
            stream
                .write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 2\r\nconnection: close\r\n\r\nok")
                .unwrap();
            seen
        });
        (url, server)
    }

    #[tokio::test]
    async fn file_body_inside_root_is_sent() {
        let (url, server) = inside_root_server();
        let (dir, mut app) = app_with_file_body("file-inside", &url, "./body.txt").await;
        std::fs::write(dir.join("body.txt"), "inside-root-bytes").unwrap();

        app.run_selected().await.unwrap();
        finish_send(&mut app).await;
        let seen = server.join().unwrap();

        assert!(
            matches!(app.status, RunStatus::Done { status: 200, .. }),
            "{:?}",
            app.status
        );
        assert!(
            String::from_utf8_lossy(&seen).contains("inside-root-bytes"),
            "body bytes were sent"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    /// The editor cannot edit a file body, so a save keeps it on disk.
    #[tokio::test]
    async fn save_keeps_a_file_body() {
        let (dir, mut app) =
            app_with_file_body("file-save", "http://127.0.0.1:9/never", "./body.txt").await;
        app.save_current().unwrap();
        let yaml = std::fs::read_to_string(dir.join("collection.yml")).unwrap();
        assert!(yaml.contains("body.txt"), "{yaml}");
        std::fs::remove_dir_all(&dir).ok();
    }

    /// FN-1: with an environment selected, a variable the YAML declares
    /// plain passes the predicate as Open, and a store row marked secret
    /// raises hydration's lock. The send takes the raised lock in every
    /// build profile, debug or release.
    #[tokio::test]
    async fn store_secret_row_locks_a_yaml_plain_variable() {
        let mut app = App::load(Some(
            &PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../../tests/fixtures/opencollection/phase4-environments.yml"),
        ))
        .await;
        select_request_named(&mut app, "Resolved users");
        app.command = "env development".to_string();
        app.execute_command().await.unwrap();
        assert_eq!(app.active_environment_name(), Some("development"));
        let request = app.selected_request().map(|(_, r)| r.clone()).unwrap();
        // `token` is declared plain, so the declaration-based predicate is
        // Open on its own.
        let predicate = app.send_lock(&request);
        assert_eq!(predicate, TransportLock::Open);

        let lock = hydrated_lock(predicate, TransportLock::SecretReferenced);
        assert_eq!(lock, TransportLock::SecretReferenced);
        assert!(lock.is_locked());
        // Hydration that locks nothing leaves a plain send open, and can
        // never open a send the predicate locked.
        assert_eq!(
            hydrated_lock(TransportLock::Open, TransportLock::Open),
            TransportLock::Open
        );
        assert_eq!(
            hydrated_lock(TransportLock::SecretReferenced, TransportLock::Open),
            TransportLock::SecretReferenced
        );
    }

    /// SecOps review #53 N-1: a send with a workspace root but no selector cannot tie
    /// a `facet:` rule to its request, so it records nothing. The request is
    /// still sent. No `facet:` key is present, so only the missing selector
    /// withholds the row.
    #[tokio::test]
    async fn send_without_a_selector_is_sent_but_writes_no_row() {
        let (url, server) = one_shot_server();
        let (dir, mut app) = app_with_policy("policy-no-selector", &url, "# no facet key").await;
        assert!(app.workspace_root().is_some(), "a root is present");

        app.send_selected(None).await.unwrap();
        finish_send(&mut app).await;
        server.join().unwrap();

        assert!(
            matches!(app.status, RunStatus::Done { status: 200, .. }),
            "{:?}",
            app.status
        );
        let summary = app.last_recording().unwrap();
        assert_eq!(summary.note, "facet_policy");
        assert_eq!(summary.run_id, None);
        assert_eq!(stored_runs(&dir), 0);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn body_kind_maps_raw_variants() {
        let req = |body| HttpRequest {
            body,
            ..HttpRequest::default()
        };
        let raw = |kind| {
            Some(probe_core::RequestBody::Single(probe_core::Body::Raw(
                probe_core::RawBody {
                    kind,
                    data: String::new(),
                },
            )))
        };
        assert_eq!(body_kind(&req(None)), BodyKind::None);
        assert_eq!(
            body_kind(&req(raw(probe_core::RawBodyKind::Json))),
            BodyKind::Json
        );
        assert_eq!(
            body_kind(&req(raw(probe_core::RawBodyKind::Text))),
            BodyKind::Text
        );
        assert_eq!(
            body_kind(&req(raw(probe_core::RawBodyKind::Xml))),
            BodyKind::Xml
        );
        assert_eq!(
            body_kind(&req(raw(probe_core::RawBodyKind::Sparql))),
            BodyKind::Sparql
        );
    }

    #[test]
    fn body_kind_maps_non_raw_variants() {
        let req = |body| HttpRequest {
            body,
            ..HttpRequest::default()
        };
        assert_eq!(
            body_kind(&req(Some(probe_core::RequestBody::Single(
                probe_core::Body::FormUrlEncoded(Vec::new())
            )))),
            BodyKind::Form
        );
        assert_eq!(
            body_kind(&req(Some(probe_core::RequestBody::Single(
                probe_core::Body::Multipart(Vec::new())
            )))),
            BodyKind::Multipart
        );
        assert_eq!(
            body_kind(&req(Some(probe_core::RequestBody::Single(
                probe_core::Body::File(Vec::new())
            )))),
            BodyKind::File
        );
    }

    #[test]
    fn record_summary_formats_skipped_and_failed() {
        let skipped = RecordSummary::from_recording(&Recording::Skipped("policy"));
        assert_eq!(skipped.run_id, None);
        assert_eq!(skipped.note, "policy");
        let failed = RecordSummary::from_recording(&Recording::Failed("disk".to_owned()));
        assert_eq!(failed.run_id, None);
        assert_eq!(failed.note, "unrecorded: disk");
    }
    #[test]
    fn tui_error_and_enum_tables_cover_every_variant() {
        let [io_err, work, http, draw] = [
            TuiError::Io(io::Error::other("boom")),
            TuiError::Workspace("w".to_string()),
            TuiError::Http("h".to_string()),
            TuiError::Draw("d".to_string()),
        ];
        assert_eq!(io_err.to_string(), "io error: boom");
        assert_eq!(work.to_string(), "workspace: w");
        assert_eq!(http.to_string(), "http: h");
        assert_eq!(draw.to_string(), "draw: d");
        let converted: TuiError = io::Error::other("io").into();
        assert!(converted.to_string().contains("io error: io"));
        assert_eq!(Mode::Normal.indicator(), "NOR");
        assert_eq!(Mode::Insert.indicator(), "INS");
        assert_eq!(Mode::Command.indicator(), "CMD");
        for section in Section::ALL {
            assert!(!section.label().is_empty());
            assert_eq!(section.next().next().next().next().next(), section);
            assert_eq!(section.prev().next(), section);
        }
        for tab in ResponseTab::ALL {
            assert_eq!(tab.next().next().next().next(), tab);
            assert_eq!(tab.prev().next(), tab);
        }
        for kind in BodyKind::ALL {
            let _ = kind.next();
        }
        assert_eq!(RunStatus::Idle.label(), "idle");
        assert_eq!(RunStatus::Running.label(), "running…");
        assert_eq!(RunStatus::Failed("x".to_string()).label(), "failed");
        assert!(format!("{:?}", App::default()).contains("has_collection"));
    }

    #[test]
    fn value_and_format_helpers_cover_all_branches() {
        assert_eq!(reason_phrase(200), "OK");
        assert_eq!(reason_phrase(504), "Gateway Timeout");
        assert_eq!(reason_phrase(511), "");
        assert_eq!(display_name(None, "fallback"), "fallback");
        assert_eq!(display_name(Some(""), "fallback"), "fallback");
        assert_eq!(display_name(Some("name"), "fallback"), "name");
        let mut method = "GET".to_string();
        for expected in ["POST", "PUT", "PATCH", "DELETE", "HEAD", "GET"] {
            cycle_method(&mut method);
            assert_eq!(method, expected);
        }
        cycle_method(&mut method);
        method = "weird".to_string();
        cycle_method(&mut method);
        assert_eq!(method, "GET");
        assert!(parse_stored_headers(None).is_empty());
        assert!(parse_stored_headers(Some("not json")).is_empty());
        assert!(parse_stored_headers(Some("[1, {}]")).is_empty());
        assert_eq!(
            parse_stored_headers(Some(r#"[{"name":"a","value":"b"}]"#)),
            vec![("a".to_string(), "b".to_string())]
        );
        assert_eq!(sql_value_human(&SqlValue::Null), "NULL");
        assert_eq!(sql_value_human(&SqlValue::Integer(3)), "3");
        assert_eq!(sql_value_human(&SqlValue::Real(1.5)), "1.5");
        assert_eq!(sql_value_human(&SqlValue::Text("t".to_string())), "t");
        assert_eq!(
            sql_value_human(&SqlValue::Blob(vec![1, 2])),
            "<blob 2 bytes>"
        );
        assert_eq!(format_started(0), "01-01 00:00");
        assert!(format_started(1_757_250_000_123).contains('-'));
        let mut text = String::new();
        TextEdit::Push('a').apply(&mut text);
        TextEdit::Push('b').apply(&mut text);
        TextEdit::Pop.apply(&mut text);
        assert_eq!(text, "a");
    }

    #[test]
    fn edited_raw_kind_covers_all_kinds() {
        assert!(edited_raw_kind(BodyKind::None).is_none());
        assert!(edited_raw_kind(BodyKind::Form).is_none());
        assert!(edited_raw_kind(BodyKind::Multipart).is_none());
        assert!(edited_raw_kind(BodyKind::File).is_none());
        assert_eq!(
            edited_raw_kind(BodyKind::Json),
            Some(probe_core::RawBodyKind::Json)
        );
        assert_eq!(
            edited_raw_kind(BodyKind::Text),
            Some(probe_core::RawBodyKind::Text)
        );
        assert_eq!(
            edited_raw_kind(BodyKind::Xml),
            Some(probe_core::RawBodyKind::Xml)
        );
        assert_eq!(
            edited_raw_kind(BodyKind::Sparql),
            Some(probe_core::RawBodyKind::Sparql)
        );
        assert!(edited_body(BodyKind::Json, "{}").is_some());
        assert!(edited_body(BodyKind::Form, "{}").is_none());
    }

    #[test]
    fn build_update_and_snapshot_helpers_cover() {
        let mut editor = Editor {
            url: "https://example.test".to_string(),
            header_rows: vec![("H".to_string(), "V".to_string())],
            query_rows: vec![("q".to_string(), "1".to_string())],
            path_rows: vec![("id".to_string(), "2".to_string())],
            body_text: "body".to_string(),
            body_kind: BodyKind::Text,
            ..Editor::default()
        };
        let update = build_update("POST", &editor, BodyKind::None);
        assert_eq!(update.method.as_deref(), Some("POST"));
        assert!(matches!(update.body, Some(Some(_))));
        editor.body_kind = BodyKind::Form;
        assert!(build_update("POST", &editor, BodyKind::Form).body.is_none());
        assert!(matches!(
            build_update("POST", &editor, BodyKind::Json).body,
            Some(None)
        ));
        let snapshot = EditorSnapshot::from_request(&HttpRequest::default());
        assert!(snapshot.matches("GET", &Editor::default()));
        let changed = Editor {
            url: "x".to_string(),
            ..Editor::default()
        };
        assert!(!snapshot.matches("GET", &changed));
    }

    #[test]
    fn redaction_helpers_cover_empty_and_nonempty_paths() {
        let redact = vec![Zeroizing::new(GH_CANARY.to_string())];
        assert_eq!(redacted_text("plain", &[]), "plain");
        assert_eq!(redacted_text("has secret", &redact), "has secret");
        assert_eq!(
            redacted_text(&format!("token {GH_CANARY}"), &redact),
            "token <redacted>"
        );
        let response = token_echo_response();
        let plain = redact_http_response(token_echo_response(), &[]);
        assert_eq!(plain.body.len(), response.body.len());
        assert!(matches!(
            redact_outcome(Err(HttpError::Transport("x".to_string())), &redact),
            Err(HttpError::Transport(_))
        ));
    }

    #[tokio::test]
    async fn hydrated_body_and_view_cover_branches() {
        let (dir, _app) = app_with_store().await;
        let store = WorkspaceStore::open(&dir, LatticeConfig::default()).unwrap();
        let rows = store
            .history(&HistoryQuery {
                limit: 50,
                ..HistoryQuery::default()
            })
            .unwrap();
        let row = rows
            .iter()
            .find(|row| row.status == Some(200))
            .unwrap()
            .clone();
        assert!(hydrated_body(&store, &row).contains("pets"));
        let mut omitted = row.clone();
        omitted.res_body.len = Some(hydrate_body_cap() + 1);
        omitted.res_body.hash = Some("abc".to_string());
        assert_eq!(hydrated_body(&store, &omitted), "blob abc · omitted");
        let mut missing = row.clone();
        missing.id = "missing".to_string();
        missing.res_body.len = Some(1);
        missing.res_body.hash = Some("abc".to_string());
        assert_eq!(hydrated_body(&store, &missing), "blob abc · not in store");
        missing.res_body.hash = None;
        missing.res_body.len = None;
        assert!(hydrated_body(&store, &missing).starts_with("body unreadable"));
        let empty = rows
            .iter()
            .find(|row| row.status == Some(500))
            .unwrap()
            .clone();
        assert_eq!(hydrated_body(&store, &empty), "");
        let failed = RunRow {
            status: None,
            error: Some("boom".to_string()),
            ..row
        };
        let view = hydrated_view(&store, &failed);
        assert_eq!(view.reason, "boom");
        drop(std::fs::remove_dir_all(&dir));
    }

    fn touch_state_getters(app: &App) {
        let _v = app.is_in_flight();
        let _v = app.rows();
        let _v = app.selection();
        let _v = app.focus();
        let _v = app.section();
        let _v = app.mode();
        let _v = app.command_line();
        let _v = app.help_open();
        let _v = app.data_overlay();
        let _v = app.history_grid();
        let _v = app.response_origin();
        let _v = app.request_focus();
        let _v = app.method();
        let _v = app.editor();
        let _v = app.editor_dirty();
        let _v = app.search();
        let _v = app.searching();
        let _v = app.has_search();
        let _v = app.kv_index();
        let _v = app.kv_on_value();
    }

    fn touch_more_getters(app: &App) {
        let _v = app.theme();
        let _v = app.custom_theme_name();
        let _v = app.response_tab();
        let _v = app.response_scroll();
        let _v = app.response();
        let _v = app.status();
        let _v = app.env_overlay();
        let _v = app.environments();
        let _v = app.active_environment();
        let _v = app.env_dropdown_open();
        let _v = app.active_environment_name();
        let _v = app.collection_name();
        let _v = app.open_picker();
        let _v = app.open_confirm();
        let _v = app.has_collection();
        let _v = app.lattice_ready();
        let _v = app.collection_path_short();
    }

    #[tokio::test]
    async fn getters_cover_loaded_and_empty_app() {
        let app = App::load(Some(&fixture())).await;
        touch_state_getters(&app);
        touch_more_getters(&app);
        let row = app.rows().first().copied().unwrap();
        if let Row::Folder { key, .. } = row {
            let _v = app.tree_is_collapsed(key);
            let _v = app.folder_name(key);
        }
        if let Row::Request { key, .. } = row {
            let _v = app.request_name_and_method(key);
            let _v = app.ancestor_chain(key);
        }
        let empty = App::load(None).await;
        assert_eq!(empty.collection_name(), None);
        let _v = empty.request_focus();
        let _v = empty.response_scroll();
        let key = match row {
            Row::Request { key, .. } => key,
            Row::Folder { .. } => return,
        };
        assert!(empty.ancestor_chain(key).is_empty());
    }

    #[tokio::test]
    async fn nearby_picker_and_home_helpers_cover_branches() {
        let dir = unique_temp_dir("facet-tui-nearby");
        let sub = dir.join("sub");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(dir.join("opencollection.yml"), "x").unwrap();
        std::fs::write(sub.join("opencollection.yaml"), "x").unwrap();
        std::fs::write(dir.join("one.yml"), "x").unwrap();
        std::fs::write(dir.join("two.yaml"), "x").unwrap();
        std::fs::write(dir.join("skip.txt"), "x").unwrap();
        let entries = App::nearby_entries_in(&dir);
        assert_eq!(entries.len(), 5);
        assert!(App::nearby_entries_in(&dir.join("missing")).is_empty());
        assert_eq!(App::resolve_collection(&dir.join("sub")), dir.join("sub"));
        let ambiguous = App::resolve_collection(&dir);
        assert_eq!(ambiguous, dir);
        let flat = unique_temp_dir("facet-tui-flat");
        std::fs::create_dir_all(&flat).unwrap();
        std::fs::write(flat.join("one.yml"), "x").unwrap();
        assert_eq!(App::resolve_collection(&flat), flat.join("one.yml"));
        assert_eq!(
            App::resolve_collection(&flat.join("one.yml")),
            flat.join("one.yml")
        );
        assert_eq!(App::expand_home("plain"), PathBuf::from("plain"));
        assert_eq!(App::expand_home("~user/x"), PathBuf::from("~user/x"));
        assert!(App::expand_home("~").is_absolute());
        assert!(App::expand_home("~/x").ends_with("x"));
        drop(std::fs::remove_dir_all(&dir));
        drop(std::fs::remove_dir_all(&flat));
    }

    #[tokio::test]
    async fn live_theme_and_history_scope_helpers_cover() {
        let mut app = App::load(None).await;
        let home = unique_temp_dir("facet-tui-home");
        let theme_root = home.join(".local/state/omarchy/current/theme");
        std::fs::create_dir_all(&theme_root).unwrap();
        std::fs::write(theme_root.join("colors.toml"), "accent = \"#010203\"\n").unwrap();
        std::fs::write(
            home.join(".local/state/omarchy/current/theme.name"),
            "live\n",
        )
        .unwrap();
        app.home_override = Some(home.clone());
        app.refresh_live_theme();
        assert_eq!(app.custom_theme_name(), Some("live"));
        let file = theme_file::load_named("nord").unwrap();
        app.apply_omarchy_theme(&file);
        assert_eq!(app.custom_theme_name(), Some("nord"));
        drop(std::fs::remove_dir_all(&home));
        let (dir, mut stored) = app_with_store().await;
        stored.command = "history".to_string();
        stored.execute_command().await.unwrap();
        {
            let grid = stored.history_grid.as_mut().unwrap();
            grid.session_only = true;
            grid.selected = 99;
        }
        stored.refresh_history_grid();
        stored.refresh_sparkline();
        assert!(stored.history_grid.is_some());
        drop(std::fs::remove_dir_all(&dir));
    }

    fn minimal_plan(root: Option<PathBuf>, request: HttpRequest, lock: TransportLock) -> SendPlan {
        SendPlan {
            root,
            selector: None,
            environment: None,
            sendable: request.clone(),
            request,
            redact: Vec::new(),
            lock,
            options: ExecutionOptions::default(),
            policy: RecordPolicy::Allowed,
            should_record: false,
            actor: "probe".to_string(),
            session: None,
        }
    }

    #[tokio::test]
    async fn send_helpers_cover_locked_and_cancel() {
        let (url, server) = one_shot_server();
        let request = HttpRequest {
            method: Some("GET".to_string()),
            url: Some(url),
            ..HttpRequest::default()
        };
        let plan = minimal_plan(None, request, TransportLock::SecretReferenced);
        let outcome = send_outcome(&plan, watch::channel(false).1).await;
        assert!(outcome.is_ok());
        server.join().unwrap();
        let (sender, receiver) = watch::channel(true);
        let _sent = sender.send(true);
        assert!(send_outcome(&plan, receiver).await.is_err());
        let (sender, receiver) = watch::channel(false);
        drop(sender);
        assert!(send_outcome(&plan, receiver).await.is_err());
    }

    #[tokio::test]
    async fn send_record_summary_disabled_branches_cover() {
        let request = HttpRequest::default();
        let plan = minimal_plan(None, request.clone(), TransportLock::Open);
        let err = Err(HttpError::Transport("boom".to_string()));
        assert_eq!(send_record_summary(&plan, 0, 1, &err).note, "no workspace");
        let dir = unique_temp_dir("facet-tui-disabled");
        std::fs::create_dir_all(&dir).unwrap();
        let rooted = minimal_plan(Some(dir.clone()), request, TransportLock::Open);
        assert_eq!(send_record_summary(&rooted, 0, 1, &err).note, "disabled");
        drop(std::fs::remove_dir_all(&dir));
    }

    #[tokio::test]
    async fn quit_mode_help_command_and_chord_keys_cover() {
        let (dir, mut app) = app_with_policy("keys-quit", "http://127.0.0.1:9/never", "").await;
        key(&mut app, KeyCode::Char('?')).await;
        assert!(app.help_open());
        assert!(
            app.handle_key(KeyCode::Char('x'), KeyModifiers::NONE)
                .await
                .unwrap()
        );
        key(&mut app, KeyCode::Char('?')).await;
        assert!(!app.help_open());
        keys(&mut app, &[KeyCode::Esc, KeyCode::Char('q')]).await;
        assert!(app.should_quit);
        app.should_quit = false;
        ctrl_key(&mut app, KeyCode::Char('c')).await;
        assert!(app.should_quit);
        app.should_quit = false;
        key(&mut app, KeyCode::Char(':')).await;
        assert_eq!(app.mode(), Mode::Command);
        assert!(!app.handle_command_key(KeyCode::Left).await.unwrap());
        keys(
            &mut app,
            &[KeyCode::Char('x'), KeyCode::Backspace, KeyCode::Esc],
        )
        .await;
        assert_eq!(app.mode(), Mode::Normal);
        let _ = app
            .handle_event(crossterm::event::Event::Resize(80, 24))
            .await
            .unwrap();
        let press = crossterm::event::Event::Key(crossterm::event::KeyEvent::new(
            KeyCode::Esc,
            KeyModifiers::NONE,
        ));
        assert!(app.handle_event(press).await.unwrap());
        drop(std::fs::remove_dir_all(&dir));
    }

    async fn focus_chord_walk(app: &mut App) {
        ctrl_key(app, KeyCode::Char('w')).await;
        key(app, KeyCode::Char('l')).await;
        assert_eq!(app.focus(), Focus::Request);
        ctrl_key(app, KeyCode::Char('w')).await;
        key(app, KeyCode::Char('j')).await;
        assert_eq!(app.focus(), Focus::Response);
        ctrl_key(app, KeyCode::Char('w')).await;
        key(app, KeyCode::Char('h')).await;
        assert_eq!(app.focus(), Focus::Tree);
        ctrl_key(app, KeyCode::Char('w')).await;
        key(app, KeyCode::Char('w')).await;
        assert_eq!(app.focus(), Focus::Request);
        ctrl_key(app, KeyCode::Char('w')).await;
        key(app, KeyCode::Char('x')).await;
    }

    async fn g_chord_and_search_walk(app: &mut App) {
        key(app, KeyCode::Char('g')).await;
        key(app, KeyCode::Char('g')).await;
        key(app, KeyCode::Char('g')).await;
        key(app, KeyCode::Char('G')).await;
        key(app, KeyCode::Char('g')).await;
        key(app, KeyCode::Esc).await;
        key(app, KeyCode::Char('g')).await;
        key(app, KeyCode::Char('x')).await;
        app.focus = Focus::Tree;
        key(app, KeyCode::Char('/')).await;
        assert!(app.searching());
        key(app, KeyCode::Char('p')).await;
        key(app, KeyCode::Backspace).await;
        key(app, KeyCode::Enter).await;
        assert!(!app.searching());
        key(app, KeyCode::Char('/')).await;
        key(app, KeyCode::Char('x')).await;
        key(app, KeyCode::Esc).await;
        assert!(!app.has_search());
    }

    async fn env_dropdown_walk(app: &mut App) {
        key(app, KeyCode::Char('e')).await;
        assert!(app.env_dropdown_open());
        key(app, KeyCode::Char('j')).await;
        key(app, KeyCode::Char('k')).await;
        key(app, KeyCode::Enter).await;
        assert!(!app.env_dropdown_open());
        key(app, KeyCode::Char('e')).await;
        key(app, KeyCode::Esc).await;
        key(app, KeyCode::Char('e')).await;
        key(app, KeyCode::Char('x')).await;
        assert!(app.env_dropdown_open());
        key(app, KeyCode::Char('w')).await;
        assert!(!app.env_dropdown_open());
        app.cycle_environment(1);
        assert_eq!(app.active_environment(), None);
    }

    #[tokio::test]
    async fn pending_chords_focus_search_and_dropdown_cover() {
        let (dir, mut app) = app_with_policy("keys-chords", "http://127.0.0.1:9/never", "").await;
        focus_chord_walk(&mut app).await;
        g_chord_and_search_walk(&mut app).await;
        env_dropdown_walk(&mut app).await;
        drop(std::fs::remove_dir_all(&dir));
    }

    async fn request_sections_kv_walk(app: &mut App) {
        app.focus = Focus::Request;
        app.request_focus = RequestFocus::Url;
        key(app, KeyCode::Char('j')).await;
        assert_eq!(app.request_focus(), RequestFocus::Editor);
        key(app, KeyCode::Char(']')).await;
        assert_eq!(app.section(), Section::Query);
        key(app, KeyCode::Char('[')).await;
        assert_eq!(app.section(), Section::Path);
        key(app, KeyCode::Char('m')).await;
        assert_eq!(app.method(), "POST");
        key(app, KeyCode::Char('n')).await;
        assert_eq!(app.editor().path_rows.len(), 1);
        key(app, KeyCode::Char('h')).await;
        assert!(!app.kv_on_value());
        key(app, KeyCode::Char('i')).await;
        assert_eq!(app.mode(), Mode::Insert);
        type_str(app, "id").await;
        key(app, KeyCode::Backspace).await;
        assert!(
            !app.handle_key(KeyCode::Left, KeyModifiers::NONE)
                .await
                .unwrap()
        );
        key(app, KeyCode::Enter).await;
        assert_eq!(app.mode(), Mode::Normal);
        key(app, KeyCode::Char('l')).await;
        assert!(app.kv_on_value());
        key(app, KeyCode::Char('a')).await;
        key(app, KeyCode::Char('b')).await;
        key(app, KeyCode::Enter).await;
        key(app, KeyCode::Char('d')).await;
        assert!(app.editor().path_rows.is_empty());
        key(app, KeyCode::Char('d')).await;
    }

    async fn request_body_auth_walk(app: &mut App) {
        for _ in 0..3 {
            key(app, KeyCode::Char(']')).await;
        }
        assert_eq!(app.section(), Section::Body);
        key(app, KeyCode::Char('b')).await;
        key(app, KeyCode::Char('i')).await;
        type_str(app, "body").await;
        key(app, KeyCode::Backspace).await;
        key(app, KeyCode::Enter).await;
        key(app, KeyCode::Char(']')).await;
        assert_eq!(app.section(), Section::Auth);
        key(app, KeyCode::Char('i')).await;
        type_str(app, "x").await;
        key(app, KeyCode::Backspace).await;
        key(app, KeyCode::Enter).await;
        key(app, KeyCode::Char(']')).await;
        assert_eq!(app.section(), Section::Path);
    }

    #[tokio::test]
    async fn request_keys_cover_sections_editor_and_kv_rows() {
        let (dir, mut app) = app_with_policy("keys-request", "http://127.0.0.1:9/never", "").await;
        request_sections_kv_walk(&mut app).await;
        request_body_auth_walk(&mut app).await;
        drop(std::fs::remove_dir_all(&dir));
    }

    async fn tree_and_focus_walk(app: &mut App) {
        key(app, KeyCode::Char('h')).await;
        key(app, KeyCode::Char('l')).await;
        key(app, KeyCode::Char('j')).await;
        key(app, KeyCode::Char('k')).await;
        key(app, KeyCode::Enter).await;
        key(app, KeyCode::Tab).await;
        assert_eq!(app.focus(), Focus::Response);
        key(app, KeyCode::BackTab).await;
        assert_eq!(app.focus(), Focus::Request);
        key(app, KeyCode::Char('G')).await;
        ctrl_key(app, KeyCode::Char('u')).await;
        ctrl_key(app, KeyCode::Char('d')).await;
        key(app, KeyCode::Char(']')).await;
        key(app, KeyCode::Char('[')).await;
        key(app, KeyCode::Char('k')).await;
        key(app, KeyCode::Char('j')).await;
    }

    async fn response_scroll_walk(app: &mut App) {
        app.focus = Focus::Response;
        key(app, KeyCode::Char(']')).await;
        key(app, KeyCode::Char('[')).await;
        key(app, KeyCode::Down).await;
        key(app, KeyCode::Up).await;
        key(app, KeyCode::PageDown).await;
        key(app, KeyCode::PageUp).await;
        ctrl_key(app, KeyCode::Char('d')).await;
        ctrl_key(app, KeyCode::Char('u')).await;
        key(app, KeyCode::Char('G')).await;
        key(app, KeyCode::Tab).await;
    }

    #[tokio::test]
    async fn response_tree_scroll_and_cancel_keys_cover() {
        let (dir, mut app) = app_with_policy("keys-scroll", "http://127.0.0.1:9/never", "").await;
        app.viewports.tree.set(10);
        app.viewports.request.set(10);
        app.viewports.response.set(10);
        tree_and_focus_walk(&mut app).await;
        response_scroll_walk(&mut app).await;
        let (sender, receiver) = watch::channel(false);
        app.cancel = Some(sender);
        key(&mut app, KeyCode::Esc).await;
        assert!(*receiver.borrow());
        assert!(app.cancel.is_none());
        drop(std::fs::remove_dir_all(&dir));
    }

    #[tokio::test]
    async fn env_overlay_create_and_submit_cover() {
        let (dir, mut app) = app_with_store().await;
        app.preview_machine_dir(dir.join("machine"));
        app.command = "env".to_string();
        app.execute_command().await.unwrap();
        assert!(app.env_overlay().is_some());
        keys(&mut app, &[KeyCode::Char('a'), KeyCode::Enter]).await;
        assert!(app.env_overlay().unwrap().notice.is_some());
        type_str(&mut app, "local").await;
        keys(&mut app, &[KeyCode::Enter, KeyCode::Enter]).await;
        assert!(app.env_overlay().unwrap().notice.is_some());
        type_str(&mut app, "token").await;
        keys(&mut app, &[KeyCode::Enter, KeyCode::Enter]).await;
        type_str(&mut app, "hunter2").await;
        key(&mut app, KeyCode::Enter).await;
        let overlay = app.env_overlay().unwrap();
        assert_eq!(overlay.rows.len(), 1);
        assert_eq!(overlay.notice.as_deref(), Some("local/token set (plain)"));
        key(&mut app, KeyCode::Char('e')).await;
        assert!(app.env_overlay().unwrap().form.is_some());
        keys(&mut app, &[KeyCode::Char('x'), KeyCode::Backspace]).await;
        assert!(
            app.handle_key(KeyCode::Left, KeyModifiers::NONE)
                .await
                .unwrap()
        );
        key(&mut app, KeyCode::Esc).await;
        assert!(app.env_overlay().unwrap().form.is_none());
        keys(&mut app, &[KeyCode::Char('d'), KeyCode::Char('x')]).await;
        assert_eq!(app.env_overlay().unwrap().rows.len(), 1);
        keys(&mut app, &[KeyCode::Char('d'), KeyCode::Char('y')]).await;
        assert!(app.env_overlay().unwrap().rows.is_empty());
        key(&mut app, KeyCode::Char('d')).await;
        assert!(app.env_overlay().unwrap().notice.is_some());
        key(&mut app, KeyCode::Esc).await;
        assert!(app.env_overlay().is_none());
        drop(std::fs::remove_dir_all(&dir));
    }

    fn env_preview_rows(app: &mut App) {
        app.preview_env_overlay(vec![
            EnvironmentRow {
                name: "local".to_string(),
                key: "a".to_string(),
                secret: false,
                updated_at: 0,
            },
            EnvironmentRow {
                name: "prod".to_string(),
                key: "b".to_string(),
                secret: true,
                updated_at: 1,
            },
        ]);
        app.viewports.env.set(4);
    }

    async fn env_nav_walk(app: &mut App) {
        key(app, KeyCode::Char('j')).await;
        key(app, KeyCode::Char('k')).await;
        key(app, KeyCode::Down).await;
        key(app, KeyCode::Up).await;
        ctrl_key(app, KeyCode::Char('d')).await;
        ctrl_key(app, KeyCode::Char('u')).await;
        key(app, KeyCode::Char('G')).await;
        key(app, KeyCode::Char('g')).await;
        key(app, KeyCode::Char('g')).await;
        key(app, KeyCode::Char('g')).await;
        key(app, KeyCode::Char('G')).await;
        key(app, KeyCode::Char('g')).await;
        key(app, KeyCode::Esc).await;
        key(app, KeyCode::Char('g')).await;
        key(app, KeyCode::Char('x')).await;
    }

    fn env_error_walk(dir: &Path, app: &mut App) {
        app.env_confirm_key(KeyCode::Char('n'));
        app.env_gg_key(KeyCode::Char('g'));
        app.env_close_key(KeyCode::Char('q'));
        assert!(app.env_overlay().is_none());
        app.env_form_start(FormStart::New);
        let bad = dir.join("not-a-dir");
        std::fs::write(&bad, "x").unwrap();
        app.preview_machine_dir(bad);
        app.preview_env_overlay(Vec::new());
        app.env_form_start(FormStart::Edit);
        assert!(app.env_overlay().unwrap().notice.is_some());
        app.env_form_start(FormStart::New);
        app.env_delete_selected();
        app.refresh_env_overlay();
        app.show_env_overlay();
        assert!(matches!(app.status(), RunStatus::Failed(_)));
    }

    #[tokio::test]
    async fn env_overlay_nav_gg_errors_and_missing_store_cover() {
        let (dir, mut app) = app_with_store().await;
        env_preview_rows(&mut app);
        env_nav_walk(&mut app).await;
        env_error_walk(&dir, &mut app);
        drop(std::fs::remove_dir_all(&dir));
        let mut no_store = App::load(Some(&fixture())).await;
        no_store.command = "env".to_string();
        no_store.execute_command().await.unwrap();
        assert!(no_store.data_overlay().is_some());
    }

    #[tokio::test]
    async fn history_filter_jump_yank_and_toggle_keys_cover() {
        let (dir, mut app) = app_with_store().await;
        app.command = "history".to_string();
        app.execute_command().await.unwrap();
        history_filter_jump_walk(&mut app).await;
        history_yank_toggle_walk(&mut app).await;
        drop(std::fs::remove_dir_all(&dir));
    }

    async fn history_filter_jump_walk(app: &mut App) {
        key(app, KeyCode::Char('/')).await;
        type_str(app, "pet").await;
        key(app, KeyCode::Backspace).await;
        key(app, KeyCode::Enter).await;
        key(app, KeyCode::Char('/')).await;
        key(app, KeyCode::Esc).await;
        key(app, KeyCode::Char('g')).await;
        key(app, KeyCode::Char('g')).await;
        key(app, KeyCode::Char('g')).await;
        key(app, KeyCode::Char('G')).await;
        key(app, KeyCode::Char('g')).await;
        key(app, KeyCode::Esc).await;
        key(app, KeyCode::Char('g')).await;
        key(app, KeyCode::Char('x')).await;
        key(app, KeyCode::Home).await;
        key(app, KeyCode::End).await;
        key(app, KeyCode::Char('j')).await;
        key(app, KeyCode::Char('k')).await;
        key(app, KeyCode::Down).await;
        key(app, KeyCode::Up).await;
        ctrl_key(app, KeyCode::Char('d')).await;
        ctrl_key(app, KeyCode::Char('u')).await;
        key(app, KeyCode::Char('y')).await;
        key(app, KeyCode::Char('Y')).await;
    }

    async fn history_yank_toggle_walk(app: &mut App) {
        if let Some(grid) = app.history_grid.as_mut()
            && let Some(row) = grid.rows.first_mut()
        {
            row.res_body.hash = Some("0123456789abcdef".to_string());
        }
        key(app, KeyCode::Char('Y')).await;
        assert!(app.history_grid.is_some());
        key(app, KeyCode::Char('s')).await;
        app.toggle_history_session_active();
        app.toggle_history_session_active();
        app.history_grid.as_mut().unwrap().session_only = true;
        app.refresh_history_grid();
        app.refresh_sparkline();
        app.history_grid = None;
        app.refresh_history_grid();
        app.refresh_sparkline();
    }

    #[tokio::test]
    async fn history_errors_missing_runs_and_sql_cover() {
        let (dir, mut app) = app_with_store().await;
        app.command = "history".to_string();
        app.execute_command().await.unwrap();
        if let Some(grid) = app.history_grid.as_mut()
            && let Some(row) = grid.rows.first_mut()
        {
            row.id = "missing".to_string();
        }
        key(&mut app, KeyCode::Enter).await;
        assert!(app.history_grid.is_some());
        let store = WorkspaceStore::open_existing(&dir, LatticeConfig::default())
            .unwrap()
            .unwrap();
        assert!(app.history_run(&store, "missing").is_none());
        app.history_grid = None;
        app.hydrate_from_history("missing");
        let missing = dir.join("gone");
        assert!(app.open_history_store(&missing).is_none());
        std::fs::create_dir_all(missing.join(".facet")).unwrap();
        std::fs::write(missing.join(".facet/lattice.db"), b"not sqlite").unwrap();
        assert!(app.open_history_store(&missing).is_none());
        app.command = "sql SELECT status, method, request_path FROM runs".to_string();
        app.execute_command().await.unwrap();
        let (_, lines) = app.data_overlay().unwrap();
        assert!(lines.len() >= 2);
        app.command = "sql SELECT status FROM runs WHERE 0".to_string();
        app.execute_command().await.unwrap();
        let (_, lines) = app.data_overlay().unwrap();
        assert!(lines.iter().any(|line| line == "(no rows)"));
        app.command = "sql bogus".to_string();
        app.execute_command().await.unwrap();
        assert!(matches!(app.status(), RunStatus::Failed(_)));
        app.command = "sql SELECT 1".to_string();
        app.execute_command().await.unwrap();
        drop(std::fs::remove_dir_all(&dir));
    }

    #[tokio::test]
    async fn show_history_and_sql_corrupt_store_cover() {
        let dir = unique_temp_dir("facet-tui-corrupt");
        std::fs::create_dir_all(dir.join(".facet")).unwrap();
        let yaml = dir.join("collection.yml");
        std::fs::copy(fixture(), &yaml).unwrap();
        std::fs::write(dir.join(".facet/lattice.db"), b"not sqlite").unwrap();
        let mut app = App::load(Some(&yaml)).await;
        app.command = "history".to_string();
        app.execute_command().await.unwrap();
        assert!(matches!(app.status(), RunStatus::Failed(_)));
        app.command = "sql SELECT 1".to_string();
        app.execute_command().await.unwrap();
        assert!(matches!(app.status(), RunStatus::Failed(_)));
        let mut no_store = App::load(Some(&fixture())).await;
        no_store.command = "history".to_string();
        no_store.execute_command().await.unwrap();
        assert!(no_store.data_overlay().is_some());
        let mut no_store_sql = App::load(Some(&fixture())).await;
        no_store_sql.command = "sql SELECT 1".to_string();
        no_store_sql.execute_command().await.unwrap();
        assert!(no_store_sql.data_overlay().is_some());
        drop(std::fs::remove_dir_all(&dir));
    }

    #[tokio::test]
    async fn picker_filter_gg_nav_and_commands_cover() {
        let (dir, mut app) = app_with_policy("keys-picker", "http://127.0.0.1:9/never", "").await;
        let entries = vec![
            OpenEntry {
                path: dir.join("missing-a.yml"),
                label: "Pets/a.yml".to_string(),
                origin: OpenOrigin::Recent,
            },
            OpenEntry {
                path: dir.join("missing-b.yml"),
                label: "Users/b.yml".to_string(),
                origin: OpenOrigin::Nearby,
            },
        ];
        app.open_picker = Some(OpenPicker::new(entries, PickerMode::All));
        picker_nav_walk(&mut app).await;
        picker_command_walk(&mut app, &dir).await;
        drop(std::fs::remove_dir_all(&dir));
    }

    async fn picker_nav_walk(app: &mut App) {
        key(app, KeyCode::Char('/')).await;
        type_str(app, "pet").await;
        key(app, KeyCode::Backspace).await;
        key(app, KeyCode::Enter).await;
        key(app, KeyCode::Char('/')).await;
        key(app, KeyCode::Esc).await;
        key(app, KeyCode::Char('g')).await;
        key(app, KeyCode::Char('g')).await;
        key(app, KeyCode::Char('g')).await;
        key(app, KeyCode::Char('G')).await;
        key(app, KeyCode::Char('g')).await;
        key(app, KeyCode::Char('x')).await;
        key(app, KeyCode::Char('j')).await;
        key(app, KeyCode::Char('k')).await;
        key(app, KeyCode::Down).await;
        key(app, KeyCode::Up).await;
        ctrl_key(app, KeyCode::Char('d')).await;
        ctrl_key(app, KeyCode::Char('u')).await;
        key(app, KeyCode::Char('G')).await;
        key(app, KeyCode::Char('g')).await;
    }

    async fn picker_command_walk(app: &mut App, dir: &Path) {
        key(app, KeyCode::Char('r')).await;
        assert!(app.open_picker().is_some());
        key(app, KeyCode::Char('q')).await;
        assert!(app.open_picker().is_none());
        app.open_picker = Some(OpenPicker::new(
            vec![OpenEntry {
                path: dir.join("missing-a.yml"),
                label: "missing".to_string(),
                origin: OpenOrigin::Recent,
            }],
            PickerMode::All,
        ));
        key(app, KeyCode::Enter).await;
        assert!(app.open_picker().unwrap().notice.is_some());
        key(app, KeyCode::Esc).await;
    }

    #[tokio::test]
    async fn picker_empty_notices_inflight_and_confirm_cover() {
        let (dir, mut app) = app_with_policy("keys-picker2", "http://127.0.0.1:9/never", "").await;
        app.preview_machine_dir(dir.join("machine"));
        app.show_open_picker(PickerMode::RecentOnly);
        assert!(app.open_picker().unwrap().notice.is_some());
        app.show_open_picker(PickerMode::All);
        let _sender = seat_in_flight(&mut app);
        app.open_picker = Some(OpenPicker::new(Vec::new(), PickerMode::All));
        app.request_open(dir.join("x.yml"));
        assert!(
            app.open_picker()
                .unwrap()
                .notice
                .as_deref()
                .unwrap()
                .contains("in flight")
        );
        app.abandon_run();
        app.edits.dirty = true;
        app.open_confirm = Some(dir.join("x.yml"));
        key(&mut app, KeyCode::Char('x')).await;
        assert!(app.open_confirm.is_some());
        key(&mut app, KeyCode::Esc).await;
        assert!(app.open_confirm.is_none());
        key(&mut app, KeyCode::Char('y')).await;
        app.edits.dirty = true;
        app.open_confirm = Some(dir.join("x.yml"));
        drop(std::fs::remove_file(dir.join("collection.yml")));
        key(&mut app, KeyCode::Char('w')).await;
        assert!(app.open_confirm.is_none());
        assert!(matches!(app.status(), RunStatus::Failed(_)));
        let copy = dir.join("copy.yml");
        std::fs::write(&copy, "# x\n").unwrap();
        app.edits.dirty = true;
        app.open_confirm = Some(copy);
        key(&mut app, KeyCode::Char('n')).await;
        assert!(app.open_confirm.is_none());
        drop(std::fs::remove_dir_all(&dir));
    }

    fn screen_for(app: &App, width: u16, height: u16) -> String {
        let backend = ratatui::backend::TestBackend::new(width, height);
        let mut terminal = ratatui::Terminal::new(backend).unwrap();
        app.render_to(&mut terminal).unwrap();
        let buffer = terminal.backend().buffer();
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
    async fn render_ui_sections_search_and_editor_states_cover() {
        let (dir, mut app) = app_with_store().await;
        app.apply_theme(Theme::new(Appearance::Dark).with_depth(Depth::Truecolor));
        render_search_tree_states(&mut app);
        render_editor_sections(&mut app);
        drop(std::fs::remove_dir_all(&dir));
    }

    fn render_search_tree_states(app: &mut App) {
        let _ = screen_for(app, 120, 32);
        app.input.searching = true;
        app.tree.push_search('p');
        let _ = screen_for(app, 120, 32);
        app.input.searching = false;
        app.tree.push_search('e');
        let _ = screen_for(app, 120, 32);
        app.tree.set_search("zzzz");
        let _ = screen_for(app, 120, 32);
        app.tree.clear_search();
    }

    fn render_editor_sections(app: &mut App) {
        app.focus = Focus::Request;
        app.request_focus = RequestFocus::Editor;
        app.mode = Mode::Insert;
        app.section = Section::Path;
        app.editor.path_rows = vec![
            ("id".to_string(), "1".to_string()),
            ("empty".to_string(), String::new()),
        ];
        app.kv_index = 0;
        app.edits.kv_on_value = false;
        let _ = screen_for(app, 120, 32);
        app.edits.kv_on_value = true;
        let _ = screen_for(app, 120, 32);
        app.section = Section::Query;
        app.editor.query_rows = vec![("q".to_string(), "v".to_string())];
        let _ = screen_for(app, 120, 32);
        app.section = Section::Headers;
        app.editor.header_rows = vec![("H".to_string(), "V".to_string())];
        let _ = screen_for(app, 120, 32);
        app.section = Section::Body;
        app.editor.body_kind = BodyKind::None;
        app.editor.body_text.clear();
        let _ = screen_for(app, 120, 32);
        app.editor.body_kind = BodyKind::Form;
        let _ = screen_for(app, 120, 32);
        app.editor.body_kind = BodyKind::Json;
        app.editor.body_text = "a\nb".to_string();
        let _ = screen_for(app, 120, 32);
        app.editor.body_text.clear();
        let _ = screen_for(app, 120, 32);
        app.section = Section::Auth;
        let _ = screen_for(app, 120, 32);
    }

    #[tokio::test]
    async fn render_ui_title_collapse_env_and_splash_variants_cover() {
        let (dir, mut app) = app_with_store().await;
        app.apply_theme(Theme::new(Appearance::Dark).with_depth(Depth::Truecolor));
        if let Some(Row::Folder { key, .. }) = app.rows().first().copied() {
            app.tree.toggle_collapsed(key);
        }
        let _ = screen_for(&app, 30, 8);
        app.tree
            .reset(app.loaded.as_ref().unwrap().workspace().clone());
        app.mark_dirty_for_test();
        let _ = screen_for(&app, 120, 32);
        app.apply_theme_file("nord");
        let _ = screen_for(&app, 120, 32);
        app.environments = vec![
            EnvironmentEntry {
                name: "local".to_string(),
                inherits_from: None,
                variable_count: 1,
            },
            EnvironmentEntry {
                name: "prod".to_string(),
                inherits_from: Some("base".to_string()),
                variable_count: 2,
            },
        ];
        app.active_environment = Some(0);
        app.input.env_dropdown_open = true;
        let _ = screen_for(&app, 120, 32);
        app.active_environment = None;
        let _ = screen_for(&app, 120, 32);
        app.input.env_dropdown_open = false;
        app.tree = TreeView::default();
        app.section = Section::Path;
        let _ = screen_for(&app, 120, 32);
        let empty = App::load(None).await;
        let _ = screen_for(&empty, 20, 2);
        let _ = screen_for(&empty, 100, 10);
        let _ = screen_for(&empty, 100, 22);
        let _ = screen_for(&empty, 100, 32);
        drop(std::fs::remove_dir_all(&dir));
    }

    #[tokio::test]
    async fn render_ui_response_states_and_tabs_cover() {
        let (dir, mut app) = app_with_store().await;
        app.apply_theme(Theme::new(Appearance::Dark).with_depth(Depth::Truecolor));
        let _ = screen_for(&app, 120, 32);
        app.status = RunStatus::Running;
        let _ = screen_for(&app, 120, 32);
        app.status = RunStatus::Failed("boom".to_string());
        let _ = screen_for(&app, 120, 32);
        app.status = RunStatus::Idle;
        app.focus = Focus::Response;
        app.apply_run_result(RunResult::Ok(ResponseView {
            status: 200,
            reason: "OK".to_string(),
            url: "https://example.com/pets".to_string(),
            duration: Duration::from_millis(2),
            headers: vec![
                ("Content-Type".to_string(), "text/plain".to_string()),
                ("x-extra".to_string(), "v".to_string()),
            ],
            body: "line1\nline2".to_string(),
            body_len: 11,
        }));
        app.response_origin = Some("run 1 · replayed view".to_string());
        for tab in ResponseTab::ALL {
            app.response_tab = tab;
            let _ = screen_for(&app, 120, 32);
        }
        if let Some(response) = app.response.as_mut() {
            response.headers.clear();
        }
        app.response_tab = ResponseTab::Inspect;
        let _ = screen_for(&app, 120, 32);
        drop(std::fs::remove_dir_all(&dir));
    }

    fn history_render_rows(dir: &Path) -> Vec<RunRow> {
        let store = WorkspaceStore::open(dir, LatticeConfig::default()).unwrap();
        let rows = store
            .history(&HistoryQuery {
                limit: 50,
                ..HistoryQuery::default()
            })
            .unwrap();
        let first = rows.first().unwrap().clone();
        let mut failed = first.clone();
        failed.id = "01ARZ3NDEKTSV4RRFFQ69G5FAW".to_string();
        failed.status = None;
        failed.duration_ms = None;
        failed.error = Some("boom".to_string());
        let mut second = first.clone();
        second.id = "01ARZ3NDEKTSV4RRFFQ69G5FAX".to_string();
        second.status = Some(500);
        vec![second, failed, first]
    }

    #[tokio::test]
    async fn render_ui_history_grid_branches_cover() {
        let (dir, mut app) = app_with_store().await;
        app.apply_theme(Theme::new(Appearance::Dark).with_depth(Depth::Truecolor));
        app.preview_history_grid(history_render_rows(&dir));
        app.preview_sparkline(vec![Some(200), Some(500), None]);
        let _ = screen_for(&app, 120, 32);
        if let Some(grid) = app.history_grid.as_mut() {
            grid.sparkline_selector = None;
        }
        let _ = screen_for(&app, 120, 32);
        if let Some(grid) = app.history_grid.as_mut() {
            grid.sparkline.clear();
            grid.filter = "pet".to_string();
            grid.filtering = true;
            grid.notice = Some("notice".to_string());
            grid.session_only = true;
            grid.selected = 99;
        }
        let _ = screen_for(&app, 120, 32);
        app.preview_history_grid(Vec::new());
        let _ = screen_for(&app, 120, 32);
        if let Some(grid) = app.history_grid.as_mut() {
            grid.filter = "x".to_string();
        }
        let _ = screen_for(&app, 120, 32);
        drop(std::fs::remove_dir_all(&dir));
    }

    #[tokio::test]
    async fn render_ui_env_data_and_picker_overlays_cover() {
        let (dir, mut app) = app_with_store().await;
        app.apply_theme(Theme::new(Appearance::Dark).with_depth(Depth::Truecolor));
        render_env_and_data_overlays(&mut app);
        let rows = picker_render_rows(&dir);
        app.open_picker = Some(OpenPicker::new(rows.clone(), PickerMode::All));
        let _ = screen_for(&app, 120, 32);
        if let Some(picker) = app.open_picker.as_mut() {
            picker.filtering = true;
            picker.filter = "pet".to_string();
        }
        let _ = screen_for(&app, 120, 32);
        if let Some(picker) = app.open_picker.as_mut() {
            picker.filtering = false;
        }
        let _ = screen_for(&app, 120, 32);
        if let Some(picker) = app.open_picker.as_mut() {
            picker.notice = Some("oops".to_string());
        }
        let _ = screen_for(&app, 120, 32);
        app.open_picker = Some(OpenPicker::new(Vec::new(), PickerMode::RecentOnly));
        let _ = screen_for(&app, 120, 32);
        app.open_picker = Some(OpenPicker::new(rows, PickerMode::All));
        if let Some(picker) = app.open_picker.as_mut() {
            picker.selected = 99;
        }
        let _ = screen_for(&app, 120, 32);
        drop(std::fs::remove_dir_all(&dir));
    }

    fn picker_render_rows(dir: &Path) -> Vec<OpenEntry> {
        vec![
            OpenEntry {
                path: dir.join("a.yml"),
                label: "Pets/a.yml".to_string(),
                origin: OpenOrigin::Recent,
            },
            OpenEntry {
                path: dir.join("b.yml"),
                label: "Users/b.yml".to_string(),
                origin: OpenOrigin::Nearby,
            },
        ]
    }

    fn render_env_and_data_overlays(app: &mut App) {
        app.preview_env_overlay(Vec::new());
        let _ = screen_for(app, 120, 32);
        app.preview_env_overlay(vec![
            EnvironmentRow {
                name: "local".to_string(),
                key: "a".to_string(),
                secret: false,
                updated_at: 0,
            },
            EnvironmentRow {
                name: "prod".to_string(),
                key: "b".to_string(),
                secret: true,
                updated_at: 1,
            },
        ]);
        let _ = screen_for(app, 120, 32);
        render_env_form_steps(app);
        if let Some(overlay) = app.env_overlay.as_mut() {
            overlay.form = None;
            overlay.selected = 1;
            overlay.confirm_delete = true;
        }
        let _ = screen_for(app, 120, 32);
        if let Some(overlay) = app.env_overlay.as_mut() {
            overlay.confirm_delete = false;
            overlay.notice = Some("notice".to_string());
        }
        let _ = screen_for(app, 120, 32);
        app.env_overlay = None;
        app.preview_data_overlay(" sql ", vec!["a".to_string(), "b".to_string()]);
        let _ = screen_for(app, 120, 32);
        app.preview_data_overlay("t", Vec::new());
        let _ = screen_for(app, 120, 32);
        app.data_overlay = None;
    }

    fn render_env_form_steps(app: &mut App) {
        for step in [
            EnvFormStep::Environment,
            EnvFormStep::Name,
            EnvFormStep::Secret,
            EnvFormStep::Value,
        ] {
            if let Some(overlay) = app.env_overlay.as_mut() {
                overlay.form = Some(EnvForm {
                    step,
                    environment: "local".to_string(),
                    name: "token".to_string(),
                    secret: true,
                    input: "abc".to_string(),
                });
            }
            let _ = screen_for(app, 120, 32);
        }
    }

    #[tokio::test]
    async fn render_ui_footer_statuses_and_hints_cover() {
        let (dir, mut app) = app_with_store().await;
        app.apply_theme(Theme::new(Appearance::Dark).with_depth(Depth::Truecolor));
        let _ = screen_for(&app, 120, 32);
        app.preview_running();
        let _ = screen_for(&app, 120, 32);
        let _ = screen_for(&app, 10, 5);
        app.apply_run_result(RunResult::Ok(ResponseView {
            status: 200,
            reason: "OK".to_string(),
            url: "http://127.0.0.1/".to_string(),
            duration: Duration::from_millis(2),
            headers: Vec::new(),
            body: "ok".to_string(),
            body_len: 2,
        }));
        app.preview_recording(Some(RecordSummary {
            run_id: Some("01ARZ3NDEKTSV4RRFFQ69G5FAV".to_string()),
            note: "recorded".to_string(),
        }));
        let _ = screen_for(&app, 120, 32);
        app.preview_recording(Some(RecordSummary {
            run_id: None,
            note: "disabled".to_string(),
        }));
        let _ = screen_for(&app, 120, 32);
        drop(std::fs::remove_dir_all(&dir));
    }

    #[tokio::test]
    async fn render_ui_footer_failed_and_idle_cover() {
        let (dir, mut app) = app_with_store().await;
        app.preview_recording(None);
        app.apply_run_result(RunResult::Ok(ResponseView {
            status: 500,
            reason: "Server Error".to_string(),
            url: "http://127.0.0.1/".to_string(),
            duration: Duration::from_millis(2),
            headers: Vec::new(),
            body: "err".to_string(),
            body_len: 3,
        }));
        let _ = screen_for(&app, 120, 32);
        app.status = RunStatus::Failed("boom".to_string());
        let _ = screen_for(&app, 120, 32);
        let idle = App::load(Some(&fixture())).await;
        let mut idle = idle;
        idle.apply_theme(Theme::new(Appearance::Light).with_depth(Depth::Truecolor));
        let _ = screen_for(&idle, 120, 32);
        drop(std::fs::remove_dir_all(&dir));
    }

    #[tokio::test]
    async fn render_ui_footer_overlay_hints_cover() {
        let (dir, mut app) = app_with_store().await;
        app.apply_theme(Theme::new(Appearance::Dark).with_depth(Depth::Truecolor));
        app.mode = Mode::Command;
        app.command = "abc".to_string();
        let _ = screen_for(&app, 120, 32);
        app.mode = Mode::Insert;
        let _ = screen_for(&app, 120, 32);
        app.mode = Mode::Normal;
        app.nav.help_open = true;
        let _ = screen_for(&app, 120, 32);
        app.nav.help_open = false;
        app.preview_history_grid(Vec::new());
        let _ = screen_for(&app, 120, 32);
        app.history_grid = None;
        app.open_confirm = Some(dir.join("x.yml"));
        let _ = screen_for(&app, 120, 32);
        app.open_confirm = None;
        app.open_picker = Some(OpenPicker::new(Vec::new(), PickerMode::All));
        let _ = screen_for(&app, 120, 32);
        app.open_picker = None;
        app.preview_env_overlay(Vec::new());
        let _ = screen_for(&app, 120, 32);
        app.env_overlay = None;
        app.preview_data_overlay(" t ", vec!["x".to_string()]);
        let _ = screen_for(&app, 120, 32);
        app.data_overlay = None;
        app.input.searching = true;
        let _ = screen_for(&app, 120, 32);
        app.input.searching = false;
        app.input.env_dropdown_open = true;
        let _ = screen_for(&app, 120, 32);
        app.input.env_dropdown_open = false;
        app.apply_theme_file("nord");
        let _ = screen_for(&app, 120, 32);
        let _ = screen_for(&app, 12, 6);
        drop(std::fs::remove_dir_all(&dir));
    }
    struct FailingBackend;

    impl Backend for FailingBackend {
        type Error = io::Error;

        fn draw<'a, I>(&mut self, _content: I) -> io::Result<()>
        where
            I: Iterator<Item = (u16, u16, &'a ratatui::buffer::Cell)>,
        {
            Err(io::Error::other("draw failed"))
        }

        fn hide_cursor(&mut self) -> io::Result<()> {
            Ok(())
        }

        fn show_cursor(&mut self) -> io::Result<()> {
            Ok(())
        }

        fn get_cursor_position(&mut self) -> io::Result<ratatui::layout::Position> {
            Ok(ratatui::layout::Position { x: 0, y: 0 })
        }

        fn set_cursor_position<P: Into<ratatui::layout::Position>>(
            &mut self,
            _position: P,
        ) -> io::Result<()> {
            Ok(())
        }

        fn clear(&mut self) -> io::Result<()> {
            Ok(())
        }

        fn clear_region(&mut self, _clear_type: ratatui::backend::ClearType) -> io::Result<()> {
            Ok(())
        }

        fn size(&self) -> io::Result<ratatui::layout::Size> {
            Ok(ratatui::layout::Size::new(80, 24))
        }

        fn window_size(&mut self) -> io::Result<ratatui::backend::WindowSize> {
            Ok(ratatui::backend::WindowSize {
                columns_rows: ratatui::layout::Size::new(80, 24),
                pixels: ratatui::layout::Size::new(0, 0),
            })
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn run_loop_and_draw_helpers_are_observable() {
        let mut app = App::load(Some(&fixture())).await;
        let mut terminal = Terminal::new(FailingBackend).unwrap();
        app.should_quit = true;
        assert!(app.run(&mut terminal).await.is_ok());
        app.should_quit = false;
        assert!(app.run(&mut terminal).await.is_err());
        let mut app = App::load(Some(&fixture())).await;
        let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(80, 24)).unwrap();
        let tick = Duration::from_millis(100);
        let mut last = Instant::now().checked_sub(tick).unwrap();
        app.before_draw(&mut terminal, tick, &mut last).unwrap();
        let text: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(ratatui::buffer::Cell::symbol)
            .collect();
        assert!(text.contains("Pet Store"), "before_draw draws: {text:?}");
    }

    #[tokio::test]
    async fn handle_input_draws_and_poll_event_reports_headless_error() {
        let mut app = App::load(Some(&fixture())).await;
        let mut last = Instant::now();
        let focus = crossterm::event::Event::FocusGained;
        let mut fresh = Terminal::new(ratatui::backend::TestBackend::new(80, 24)).unwrap();
        app.handle_input(&mut fresh, focus.clone(), &mut last)
            .await
            .unwrap();
        let drawn: String = fresh
            .backend()
            .buffer()
            .content()
            .iter()
            .map(ratatui::buffer::Cell::symbol)
            .collect();
        assert!(drawn.contains("Pet Store"), "handle_input draws: {drawn:?}");
        assert!(poll_event(Duration::ZERO).is_err());
        assert!(app.handle_event(focus).await.unwrap());
    }

    #[test]
    fn env_form_submit_helpers_cover_plain_secret_and_note() {
        let form = EnvForm {
            step: EnvFormStep::Value,
            environment: "local".to_string(),
            name: "token".to_string(),
            secret: false,
            input: "x".to_string(),
        };
        let secret = EnvForm {
            step: EnvFormStep::Value,
            environment: "local".to_string(),
            name: "token".to_string(),
            secret: true,
            input: "x".to_string(),
        };
        assert!(secret_available(&form, Err("empty".to_string())).is_ok());
        assert_eq!(
            secret_available(&secret, Err("empty".to_string())).unwrap_err(),
            "empty"
        );
        assert!(secret_available(&secret, Ok(SecretConfig::keyring())).is_ok());
        assert!(matches!(
            environment_value(&form, "x"),
            EnvironmentValue::Plain("x")
        ));
        assert_eq!(env_form_note(&form), "local/token set (plain)");
        assert!(matches!(
            environment_value(&secret, "x"),
            EnvironmentValue::Secret("x")
        ));
        assert_eq!(env_form_note(&secret), "local/token set (secret)");
    }

    #[tokio::test]
    async fn cli_theme_and_terminal_helpers_cover() {
        let mut app = App::load(None).await;
        apply_cli_theme(&mut app, None, None);
        assert_eq!(app.theme().appearance(), Appearance::Dark);
        apply_cli_theme(&mut app, Some(Appearance::Light), None);
        assert_eq!(app.theme().appearance(), Appearance::Light);
        apply_cli_theme(&mut app, None, Some("nord"));
        assert_eq!(app.theme().appearance(), Appearance::Dark);
        apply_cli_theme(&mut app, Some(Appearance::Dark), Some("missing"));
        assert_eq!(app.theme().appearance(), Appearance::Dark);
        let mut entered = Vec::new();
        write_enter(&mut entered).unwrap();
        assert!(!entered.is_empty());
        let mut left = Vec::new();
        cleanup_terminal(&mut left).unwrap();
        assert!(!left.is_empty());
        let mut configured = Vec::new();
        let _terminal = configure_terminal(&mut configured);
    }

    #[test]
    fn empty_app_and_colorfgbg_child_ignore_env_theme() {
        let app = App::empty();
        assert_eq!(app.method(), "GET");
        assert_eq!(app.focus(), Focus::Tree);
        assert!(app.kv_on_value());
        let exe = std::env::current_exe().unwrap();
        let out = std::process::Command::new(exe)
            .args([
                "--exact",
                "app::tests::empty_theme_child",
                "--ignored",
                "--test-threads=1",
            ])
            .env("COLORFGBG", "0;white")
            .env("FACET_TUI_EMPTY_THEME_CHILD", "1")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    #[test]
    #[ignore = "run in its own process by empty_app_and_colorfgbg_child_ignore_env_theme"]
    fn empty_theme_child() {
        assert_eq!(
            std::env::var("FACET_TUI_EMPTY_THEME_CHILD").as_deref(),
            Ok("1")
        );
        assert_eq!(App::empty().theme().appearance(), Appearance::Dark);
    }

    #[tokio::test]
    async fn editor_state_and_inflight_selection_contracts() {
        let mut app = App::load(Some(&fixture())).await;
        assert!(!app.editor_dirty());
        app.method = "POST".to_string();
        assert!(app.editor_dirty());
        app.clear_editor();
        assert_eq!(app.method(), "GET");
        assert!(app.editor().url.is_empty());
        assert!(app.editor().path_rows.is_empty());
        assert_eq!(app.kv_index(), 0);
        app.mark_dirty_for_test();
        assert!(app.editor_dirty());
        let mut app = App::load(Some(&fixture())).await;
        let (_sender, receiver) = mpsc::channel(1);
        app.pending = Some(receiver);
        app.response = Some(ResponseView {
            status: 200,
            reason: "OK".to_string(),
            url: "https://example.com".to_string(),
            duration: Duration::from_millis(1),
            headers: Vec::new(),
            body: String::new(),
            body_len: 0,
        });
        app.response_scroll = 7;
        app.refresh_editor_from_selection();
        assert!(app.response().is_some());
        assert_eq!(app.response_scroll(), 7);
        app.pending = None;
        app.refresh_editor_from_selection();
        assert!(app.response().is_none());
        assert_eq!(app.response_scroll(), 0);
    }

    #[tokio::test]
    async fn request_kv_and_response_scroll_handlers_contract() {
        let mut app = App::load(Some(&fixture())).await;
        app.request_focus = RequestFocus::Editor;
        app.section = Section::Path;
        app.editor.path_rows = vec![
            ("a".to_string(), "1".to_string()),
            ("b".to_string(), "2".to_string()),
        ];
        app.kv_index = 1;
        app.edits.kv_on_value = true;
        assert_eq!(app.handle_request_kv_key(KeyCode::Char('h')), Some(true));
        assert!(!app.kv_on_value());
        assert_eq!(app.handle_request_kv_key(KeyCode::Char('l')), Some(true));
        assert!(app.kv_on_value());
        assert_eq!(app.handle_request_kv_key(KeyCode::Up), Some(true));
        assert_eq!(app.kv_index(), 0);
        assert_eq!(app.handle_request_kv_key(KeyCode::Char('k')), Some(true));
        assert_eq!(app.request_focus(), RequestFocus::Url);
        app.section = Section::Body;
        app.request_focus = RequestFocus::Editor;
        app.kv_index = 0;
        app.edits.kv_on_value = true;
        assert_eq!(app.handle_request_kv_key(KeyCode::Char('h')), None);
        assert_eq!(app.handle_request_kv_key(KeyCode::Char('l')), None);
        assert!(app.kv_on_value());
    }

    #[tokio::test]
    async fn response_tab_and_scroll_handlers_contract() {
        let mut app = App::load(Some(&fixture())).await;
        app.response_tab = ResponseTab::Pretty;
        app.response_scroll = 4;
        assert_eq!(app.handle_response_key(KeyCode::Char(']')), Some(true));
        assert_eq!(app.response_tab(), ResponseTab::Raw);
        assert_eq!(app.response_scroll(), 0);
        assert_eq!(app.handle_response_key(KeyCode::Char('[')), Some(true));
        assert_eq!(app.response_tab(), ResponseTab::Pretty);
        app.response_scroll = 4;
        assert_eq!(app.handle_response_key(KeyCode::Up), Some(true));
        assert_eq!(app.response_scroll(), 3);
        assert_eq!(app.handle_response_key(KeyCode::Char('k')), Some(true));
        assert_eq!(app.response_scroll(), 2);
        app.response_scroll = 0;
        assert_eq!(
            app.handle_scroll_key(KeyCode::PageDown, KeyModifiers::NONE),
            Some(true)
        );
        assert_eq!(app.response_scroll(), 10);
        assert_eq!(
            app.handle_scroll_key(KeyCode::PageUp, KeyModifiers::NONE),
            Some(true)
        );
        assert_eq!(app.response_scroll(), 0);
    }

    #[tokio::test]
    async fn execute_file_verbs_and_save_error_status_contracts() {
        let (dir, mut app) = app_with_policy("save-file", "http://127.0.0.1:9/never", "").await;
        assert!(app.execute_file_verb("w", ""));
        assert!(!app.should_quit);
        std::fs::remove_dir_all(&dir).unwrap();
        app.save_with_status();
        assert!(
            matches!(app.status(), RunStatus::Failed(message) if message.starts_with("save:")),
            "status {:?}",
            app.status()
        );
        let (dir2, mut wq) = app_with_policy("wq-file", "http://127.0.0.1:9/never", "").await;
        assert!(wq.execute_file_verb("wq", ""));
        assert!(wq.should_quit);
        drop(std::fs::remove_dir_all(&dir2));
    }

    async fn app_with_picker() -> App {
        let mut app = App::load(None).await;
        let entries = vec![
            OpenEntry {
                path: PathBuf::from("a"),
                label: "alpha".to_string(),
                origin: OpenOrigin::Recent,
            },
            OpenEntry {
                path: PathBuf::from("b"),
                label: "beta".to_string(),
                origin: OpenOrigin::Nearby,
            },
            OpenEntry {
                path: PathBuf::from("c"),
                label: "gamma".to_string(),
                origin: OpenOrigin::Recent,
            },
        ];
        app.open_picker = Some(OpenPicker::new(entries, PickerMode::All));
        app
    }

    #[tokio::test]
    async fn picker_jump_and_gg_keys_contract() {
        let mut app = app_with_picker().await;
        assert!(app.open_picker_jump_key(KeyCode::Char('g')));
        assert!(app.open_picker().unwrap().g_pending);
        assert!(app.open_picker_jump_key(KeyCode::Char('G')));
        assert_eq!(app.open_picker().unwrap().selected, 2);
        assert!(!app.open_picker_jump_key(KeyCode::Esc));
        app.open_picker.as_mut().unwrap().g_pending = true;
        app.open_picker.as_mut().unwrap().selected = 1;
        app.open_picker.as_mut().unwrap().notice = Some("old".to_string());
        assert!(app.open_picker_gg_key(KeyCode::Char('g')));
        assert_eq!(app.open_picker().unwrap().selected, 0);
        assert!(app.open_picker().unwrap().notice.is_none());
        app.open_picker.as_mut().unwrap().g_pending = true;
        app.open_picker.as_mut().unwrap().selected = 0;
        app.open_picker.as_mut().unwrap().notice = Some("old".to_string());
        assert!(app.open_picker_gg_key(KeyCode::Char('G')));
        assert_eq!(app.open_picker().unwrap().selected, 2);
        assert!(app.open_picker().unwrap().notice.is_none());
    }

    #[tokio::test]
    async fn picker_nav_keys_contract() {
        let mut app = app_with_picker().await;
        assert!(app.open_picker_nav_key(KeyCode::Char('d'), KeyModifiers::CONTROL));
        assert_eq!(app.open_picker().unwrap().selected, 2);
        app.open_picker.as_mut().unwrap().selected = 0;
        assert!(app.open_picker_nav_key(KeyCode::Char('u'), KeyModifiers::CONTROL));
        assert_eq!(app.open_picker().unwrap().selected, 0);
        assert!(!app.open_picker_nav_key(KeyCode::Char('d'), KeyModifiers::NONE));
    }

    #[tokio::test]
    async fn history_direct_keys_contract() {
        let mut app = App::load(None).await;
        let mut grid = HistoryGrid::new(PathBuf::from("."), Vec::new());
        grid.g_pending = true;
        grid.selected = 0;
        grid.notice = Some("old".to_string());
        app.history_grid = Some(grid);
        assert!(app.history_gg_key(KeyCode::Char('G')));
        assert_eq!(app.history_grid().unwrap().selected, 0);
        assert!(app.history_grid().unwrap().notice.is_none());
        let mut grid = HistoryGrid::new(PathBuf::from("."), Vec::new());
        grid.filtering = true;
        grid.filter = "ab".to_string();
        grid.selected = 1;
        app.history_grid = Some(grid);
        assert!(app.history_filter_key(KeyCode::Char('c')));
        assert_eq!(app.history_grid().unwrap().filter, "abc");
        assert_eq!(app.history_grid().unwrap().selected, 0);
        assert!(app.history_filter_key(KeyCode::Backspace));
        assert_eq!(app.history_grid().unwrap().filter, "ab");
        assert!(app.history_filter_key(KeyCode::Enter));
        assert!(!app.history_grid().unwrap().filtering);
        app.history_grid.as_mut().unwrap().filtering = true;
        app.history_grid.as_mut().unwrap().filter = "ok".to_string();
        assert!(app.history_filter_key(KeyCode::Char('\u{7}')));
        assert_eq!(app.history_grid().unwrap().filter, "ok");
        assert!(app.history_filter_key(KeyCode::Esc));
        assert!(!app.history_grid().unwrap().filtering);
        assert!(app.history_grid().unwrap().filter.is_empty());
    }

    #[tokio::test]
    async fn history_store_scope_refresh_and_apply_contracts() {
        let (dir, mut app) = app_with_store().await;
        app.command = "history".to_string();
        app.execute_command().await.unwrap();
        let root = app.history_grid().unwrap().root.clone();
        let (scope_root, scope) = app.history_scope().unwrap();
        assert_eq!(scope_root, root);
        assert!(matches!(scope, HistoryScope::All));
        app.history_grid.as_mut().unwrap().session_only = true;
        let (_, session_scope) = app.history_scope().unwrap();
        assert!(matches!(session_scope, HistoryScope::Session));
        let rows = App::load_history_rows(&root, HistoryScope::All)
            .unwrap()
            .unwrap();
        assert!(!rows.is_empty());
        assert!(
            App::load_history_rows(&dir.join("missing"), HistoryScope::All)
                .unwrap()
                .is_none()
        );
        let store = WorkspaceStore::open(&dir, LatticeConfig::default()).unwrap();
        assert!(
            App::query_history_with(&store, HistoryScope::Session, Some("absent".to_string()))
                .unwrap()
                .is_empty()
        );
        app.history_grid.as_mut().unwrap().rows.clear();
        app.history_grid.as_mut().unwrap().selected = 99;
        app.apply_history_rows(rows.clone());
        assert_eq!(app.history_grid().unwrap().rows.len(), rows.len());
        assert!(app.history_grid().unwrap().selected < rows.len());
        app.history_grid.as_mut().unwrap().rows.clear();
        app.refresh_history_grid();
        assert!(!app.history_grid().unwrap().rows.is_empty());
        drop(std::fs::remove_dir_all(&dir));
    }

    #[tokio::test]
    async fn github_render_url_and_send_helpers_contracts() {
        let app = App::load(None).await;
        let prepared = HttpRequest {
            url: Some("https://api.github.com/{{id}}".to_string()),
            headers: vec![Header {
                name: "Authorization".to_string(),
                value: "Bearer {{githubToken}}".to_string(),
                disabled: false,
            }],
            ..HttpRequest::default()
        };
        let merged = vec![("id".to_string(), "42".to_string())];
        assert_eq!(
            app.github_render_url(&prepared, &[], None, &merged)
                .unwrap(),
            "https://api.github.com/42"
        );
        let plain = HttpRequest {
            headers: Vec::new(),
            ..prepared
        };
        assert_eq!(
            app.github_render_url(&plain, &[], None, &merged).unwrap(),
            "https://api.github.com/{{id}}"
        );
        assert!(!should_record(None));
        assert!(should_record(Some(Path::new("."))));
        let mut app = App::empty();
        assert_eq!(
            app.send_policy(Some(Path::new(".")), None),
            Some(RecordPolicy::Forbidden)
        );
        assert!(
            app.send_policy(Some(Path::new(".")), Some("Pets/List pets"))
                .is_some()
        );
    }

    #[test]
    fn osc52_yank_writes_sequence_and_propagates_failure() {
        let mut out = Vec::new();
        osc52_yank("abc", &mut out).unwrap();
        assert_eq!(out, b"\x1b]52;c;YWJj\x07");
        struct NoFlush;
        impl io::Write for NoFlush {
            fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
                Ok(buf.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                Err(io::Error::other("no flush"))
            }
        }
        assert!(osc52_yank("abc", &mut NoFlush).is_err());
    }
    #[test]
    fn references_token_and_body_tables_contract() {
        let header = |name: &str, value: &str| HttpRequest {
            headers: vec![Header {
                name: name.to_string(),
                value: value.to_string(),
                disabled: false,
            }],
            ..HttpRequest::default()
        };
        assert!(references_github_token_header(&header(
            "authorization",
            "Bearer {{githubToken}}"
        )));
        assert!(!references_github_token_header(&header(
            "Authorization",
            "Bearer plain"
        )));
        assert!(!references_github_token_header(&header(
            "X-Other",
            "Bearer {{githubToken}}"
        )));
    }

    #[test]
    fn body_kind_tables_contract() {
        for (kind, expected) in [
            (probe_core::RawBodyKind::Json, BodyKind::Json),
            (probe_core::RawBodyKind::Text, BodyKind::Text),
            (probe_core::RawBodyKind::Xml, BodyKind::Xml),
            (probe_core::RawBodyKind::Sparql, BodyKind::Sparql),
        ] {
            assert_eq!(raw_body_kind(&kind), expected);
        }
        let labels = [
            "None",
            "JSON",
            "Text",
            "XML",
            "SPARQL",
            "Form",
            "Multipart",
            "File",
        ];
        for (index, kind) in BodyKind::ALL.iter().enumerate() {
            assert_eq!(kind.label(), labels.get(index).copied().unwrap());
            assert_eq!(kind.next(), *BodyKind::ALL.get((index + 1) % 8).unwrap());
        }
    }

    #[test]
    fn civil_from_days_and_format_started_cover_dates() {
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(10_956), (1999, 12, 31));
        assert_eq!(civil_from_days(11_016), (2000, 2, 29));
        assert_eq!(civil_from_days(19_782), (2024, 2, 29));
        assert_eq!(civil_from_days(20_818), (2026, 12, 31));
        assert_eq!(format_started(20_818 * 86_400_000), "12-31 00:00");
        let params = map_parameters(&[("limit".to_string(), "25".to_string())]);
        assert_eq!(params.len(), 1);
        assert_eq!(params.first().unwrap().name, "limit");
        assert_eq!(params.first().unwrap().value, "25");
        assert!(!params.first().unwrap().disabled);
        let req = HttpRequest {
            url: Some("https://example.com".to_string()),
            method: Some("POST".to_string()),
            path_parameters: vec![probe_core::QueryParameter {
                name: "id".to_string(),
                value: "42".to_string(),
                disabled: false,
            }],
            ..HttpRequest::default()
        };
        let editor = editor_from_request(&req);
        assert_eq!(editor.url, "https://example.com");
        assert_eq!(editor.path_rows, vec![("id".to_string(), "42".to_string())]);
        assert_eq!(editor.auth_label, "No authentication");
    }

    #[tokio::test]
    async fn empty_and_no_selection_inflight_contracts() {
        let mut app = App::load(None).await;
        let (_sender, receiver) = mpsc::channel(1);
        app.pending = Some(receiver);
        app.response = Some(ResponseView {
            status: 200,
            reason: "OK".to_string(),
            url: "https://example.com".to_string(),
            duration: Duration::from_millis(1),
            headers: Vec::new(),
            body: String::new(),
            body_len: 0,
        });
        app.response_scroll = 4;
        app.refresh_editor_from_selection();
        assert!(app.response().is_some());
        assert_eq!(app.response_scroll(), 4);
        let exe = std::env::current_exe().unwrap();
        let out = std::process::Command::new(exe)
            .args([
                "--exact",
                "app::tests::empty_theme_child",
                "--ignored",
                "--test-threads=1",
            ])
            .env("COLORFGBG", "0;white")
            .env("FACET_TUI_EMPTY_THEME_CHILD", "1")
            .output()
            .unwrap();
        assert!(out.status.success());
    }

    #[tokio::test]
    async fn cancel_chord_and_focus_keys_contract() {
        let (dir, mut app) = app_with_policy("chord-save", "http://127.0.0.1:9/never", "").await;
        let (sender, receiver) = watch::channel(false);
        app.cancel = Some(sender);
        drop(app.handle_key(KeyCode::Char('x'), KeyModifiers::NONE).await);
        assert!(app.cancel.is_some());
        assert!(!*receiver.borrow());
        assert!(
            app.handle_key(KeyCode::Esc, KeyModifiers::NONE)
                .await
                .unwrap()
        );
        assert!(app.cancel.is_none());
        assert!(*receiver.borrow());
        app.nav.g_pending = true;
        assert!(app.handle_pending_chord(KeyCode::Char('G')));
        assert_eq!(app.selection(), app.rows().len() - 1);
        app.nav.g_pending = true;
        assert!(app.handle_pending_chord(KeyCode::Esc));
        app.nav.g_pending = true;
        assert!(!app.handle_pending_chord(KeyCode::Char('x')));
        assert_eq!(
            app.handle_chord_key(KeyCode::Char('s'), KeyModifiers::CONTROL),
            Some(true)
        );
        app.focus = Focus::Request;
        assert_eq!(app.handle_focus_key(KeyCode::Char('/')), None);
        app.focus = Focus::Tree;
        assert_eq!(app.handle_focus_key(KeyCode::Char('/')), Some(true));
        assert!(app.searching());
        drop(std::fs::remove_dir_all(&dir));
    }

    #[tokio::test]
    async fn tree_toggle_keys_contract() {
        let mut app = App::load(Some(&fixture())).await;
        app.input.searching = false;
        assert_eq!(app.handle_tree_key(KeyCode::Char('h')), Some(true));
        assert_eq!(app.handle_tree_key(KeyCode::Right), Some(true));
        assert_eq!(app.handle_tree_key(KeyCode::Left), Some(true));
    }

    #[tokio::test]
    async fn section_command_keys_contract() {
        let mut app = App::load(Some(&fixture())).await;
        app.request_focus = RequestFocus::Editor;
        app.section = Section::Body;
        let before_kind = app.editor().body_kind;
        assert_eq!(
            app.handle_request_section_command_key(KeyCode::Char('b')),
            Some(true)
        );
        assert_ne!(app.editor().body_kind, before_kind);
        assert_eq!(
            app.handle_request_section_command_key(KeyCode::Char('n')),
            None
        );
        assert_eq!(
            app.handle_request_section_command_key(KeyCode::Char('d')),
            None
        );
        app.section = Section::Path;
        let before_kind = app.editor().body_kind;
        assert_eq!(
            app.handle_request_section_command_key(KeyCode::Char('b')),
            None
        );
        assert_eq!(app.editor().body_kind, before_kind);
        let before_rows = app.editor().path_rows.len();
        assert_eq!(
            app.handle_request_section_command_key(KeyCode::Char('n')),
            Some(true)
        );
        assert_eq!(app.editor().path_rows.len(), before_rows + 1);
        assert_eq!(
            app.handle_request_section_command_key(KeyCode::Char('d')),
            Some(true)
        );
        assert_eq!(app.editor().path_rows.len(), before_rows);
    }

    async fn env_populated_app() -> App {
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
        app
    }

    #[tokio::test]
    async fn env_gg_jump_and_nav_contract() {
        let mut app = env_populated_app().await;
        assert!(!app.env_gg_key(KeyCode::Char('g')));
        assert!(!app.env_jump_key(KeyCode::Char('x')));
        assert!(app.env_jump_key(KeyCode::Char('G')));
        assert_eq!(app.env_overlay().unwrap().selected, 2);
        app.env_overlay.as_mut().unwrap().selected = 1;
        assert!(app.env_jump_key(KeyCode::Char('g')));
        assert!(app.env_overlay().unwrap().g_pending);
        app.env_overlay.as_mut().unwrap().notice = Some("old".to_string());
        assert!(app.env_gg_key(KeyCode::Char('g')));
        assert_eq!(app.env_overlay().unwrap().selected, 0);
        assert!(app.env_overlay().unwrap().notice.is_none());
        app.env_overlay.as_mut().unwrap().g_pending = true;
        app.env_overlay.as_mut().unwrap().notice = Some("old".to_string());
        assert!(app.env_gg_key(KeyCode::Char('G')));
        assert_eq!(app.env_overlay().unwrap().selected, 2);
        assert!(app.env_overlay().unwrap().notice.is_none());
        app.env_overlay.as_mut().unwrap().g_pending = true;
        assert!(app.env_gg_key(KeyCode::Esc));
        app.env_overlay.as_mut().unwrap().g_pending = true;
        assert!(!app.env_gg_key(KeyCode::Char('x')));
        app.env_overlay.as_mut().unwrap().selected = 1;
        app.env_nav_key(KeyCode::Char('k'), KeyModifiers::NONE);
        assert_eq!(app.env_overlay().unwrap().selected, 0);
        app.env_nav_key(KeyCode::Char('j'), KeyModifiers::NONE);
        assert_eq!(app.env_overlay().unwrap().selected, 1);
        app.env_nav_key(KeyCode::Char('k'), KeyModifiers::NONE);
        assert_eq!(app.env_overlay().unwrap().selected, 0);
    }

    #[tokio::test]
    async fn history_selection_and_toggle_contract() {
        let (dir, mut app) = app_with_store().await;
        app.command = "history".to_string();
        app.execute_command().await.unwrap();
        let base = app
            .history_grid
            .as_ref()
            .unwrap()
            .rows
            .first()
            .unwrap()
            .clone();
        let root = app.history_grid.as_ref().unwrap().root.clone();
        let rows: Vec<lattice::RunRow> = (0..10)
            .map(|index| {
                let mut row = base.clone();
                row.id = format!("{index}");
                row.request_path = format!("path-{index}");
                row
            })
            .collect();
        let mut grid = HistoryGrid::new(root, rows);
        grid.selected = 0;
        app.history_grid = Some(grid);
        app.viewports.grid.set(10);
        app.history_move_half_page(2);
        assert_eq!(app.history_grid().unwrap().selected, 9);
        app.history_grid.as_mut().unwrap().selected = 5;
        app.toggle_history_session_active();
        assert!(app.history_grid().unwrap().session_only);
        assert_eq!(app.history_grid().unwrap().selected, 0);
        drop(std::fs::remove_dir_all(&dir));
    }

    #[tokio::test]
    async fn history_jump_and_edit_keys_contract() {
        let (dir, mut app) = app_with_store().await;
        app.command = "history".to_string();
        app.execute_command().await.unwrap();
        let base = app
            .history_grid
            .as_ref()
            .unwrap()
            .rows
            .first()
            .unwrap()
            .clone();
        let root = app.history_grid.as_ref().unwrap().root.clone();
        let rows: Vec<lattice::RunRow> = (0..10)
            .map(|index| {
                let mut row = base.clone();
                row.id = format!("{index}");
                row.request_path = format!("path-{index}");
                row
            })
            .collect();
        let mut grid = HistoryGrid::new(root, rows);
        grid.selected = 4;
        grid.notice = Some("old".to_string());
        app.history_grid = Some(grid);
        assert!(app.history_jump_key(KeyCode::Home));
        assert_eq!(app.history_grid().unwrap().selected, 0);
        assert!(app.history_grid().unwrap().notice.is_none());
        app.history_grid.as_mut().unwrap().notice = Some("old".to_string());
        assert!(app.history_jump_key(KeyCode::End));
        assert_eq!(app.history_grid().unwrap().selected, 9);
        assert!(!app.history_jump_key(KeyCode::Char('x')));
        app.history_grid.as_mut().unwrap().selected = 1;
        app.history_edit_key(KeyCode::Char('k'));
        assert_eq!(app.history_grid().unwrap().selected, 0);
        drop(std::fs::remove_dir_all(&dir));
    }

    #[tokio::test]
    async fn picker_filter_command_contract() {
        let mut app = App::load(None).await;
        let entries = vec![
            OpenEntry {
                path: PathBuf::from("a"),
                label: "alpha".to_string(),
                origin: OpenOrigin::Recent,
            },
            OpenEntry {
                path: PathBuf::from("b"),
                label: "beta".to_string(),
                origin: OpenOrigin::Nearby,
            },
        ];
        let mut picker = OpenPicker::new(entries, PickerMode::RecentOnly);
        assert!(matches!(
            open_picker_command(&picker, KeyCode::Char('r')),
            OpenAction::Refresh(PickerMode::RecentOnly)
        ));
        picker.recents_only = false;
        assert!(matches!(
            open_picker_command(&picker, KeyCode::Char('r')),
            OpenAction::Refresh(PickerMode::All)
        ));
        picker.filtering = true;
        picker.filter = "ab".to_string();
        picker.selected = 1;
        app.open_picker = Some(picker);
        assert!(app.open_picker_filter_key(KeyCode::Enter));
        assert!(!app.open_picker().unwrap().filtering);
        app.open_picker.as_mut().unwrap().filtering = true;
        assert!(app.open_picker_filter_key(KeyCode::Backspace));
        assert_eq!(app.open_picker().unwrap().filter, "a");
        app.open_picker.as_mut().unwrap().filter = "ok".to_string();
        assert!(app.open_picker_filter_key(KeyCode::Char('\u{7}')));
        assert_eq!(app.open_picker().unwrap().filter, "ok");
        assert!(app.open_picker_filter_key(KeyCode::Esc));
        assert!(!app.open_picker().unwrap().filtering);
    }

    #[tokio::test]
    async fn picker_open_mode_notice_contract() {
        let mut app = App::load(None).await;
        let machine = unique_temp_dir("facet-tui-picker-mode");
        std::fs::create_dir_all(&machine).unwrap();
        app.preview_machine_dir(machine.clone());
        app.show_open_picker(PickerMode::RecentOnly);
        assert!(app.open_picker().unwrap().recents_only);
        assert!(
            app.open_picker()
                .unwrap()
                .notice
                .as_deref()
                .is_some_and(|notice| notice.contains("no recent"))
        );
        app.show_open_picker(PickerMode::All);
        assert!(!app.open_picker().unwrap().recents_only);
        drop(std::fs::remove_dir_all(&machine));
    }

    #[test]
    fn move_cursor_contract() {
        let mut app = App::empty();
        app.request_focus = RequestFocus::Editor;
        app.section = Section::Path;
        app.editor.path_rows.clear();
        app.move_request_cursor(0);
        assert_eq!(app.request_focus(), RequestFocus::Editor);
        app.move_request_cursor(-1);
        assert_eq!(app.request_focus(), RequestFocus::Url);
        app.request_focus = RequestFocus::Editor;
        app.editor.path_rows = vec![
            ("a".to_string(), "1".to_string()),
            ("b".to_string(), "2".to_string()),
            ("c".to_string(), "3".to_string()),
            ("d".to_string(), "4".to_string()),
        ];
        app.kv_index = 0;
        app.move_request_cursor(5);
        assert_eq!(app.kv_index(), 3);
    }

    #[test]
    fn text_edit_contract() {
        let mut app = App::empty();
        app.request_focus = RequestFocus::Url;
        app.editor.url.clear();
        app.push_in_active('x');
        assert_eq!(app.editor().url, "x");
        app.pop_in_active();
        assert!(app.editor().url.is_empty());
        app.apply_text_edit(TextEdit::Push('a'));
        assert_eq!(app.editor().url, "a");
        app.request_focus = RequestFocus::Editor;
        app.section = Section::Path;
        app.editor.path_rows = vec![("n".to_string(), "v".to_string())];
        app.kv_index = 0;
        app.edits.kv_on_value = false;
        app.pop_in_active();
        assert_eq!(app.editor().path_rows.first().unwrap().0, "");
        app.push_in_active('z');
        assert_eq!(app.editor().path_rows.first().unwrap().0, "z");
        app.edits.kv_on_value = true;
        app.push_in_active('q');
        assert_eq!(app.editor().path_rows.first().unwrap().1, "vq");
        app.section = Section::Body;
        app.request_focus = RequestFocus::Editor;
        app.apply_text_edit(TextEdit::Push('b'));
        assert_eq!(app.editor().body_text, "b");
        app.section = Section::Auth;
        app.apply_text_edit(TextEdit::Push('x'));
        assert_eq!(app.editor().body_text, "b");
    }

    #[test]
    fn half_page_zero_and_tiny_response_path_cover() {
        let mut app = App::empty();
        app.focus = Focus::Response;
        app.viewports.response.set(10);
        app.response_scroll = 5;
        app.half_page(0);
        assert_eq!(app.response_scroll(), 0);
        app.focus = Focus::Request;
        app.request_focus = RequestFocus::Url;
        app.viewports.request.set(10);
        app.half_page(1);
        assert_eq!(app.request_focus(), RequestFocus::Editor);
        app.focus = Focus::Tree;
        app.viewports.tree.set(10);
        app.half_page(1);
    }

    #[tokio::test]
    async fn send_environment_prepared_and_start_contracts() {
        let mut app = App::load(None).await;
        assert_eq!(app.send_environment(), Ok(None));
        app.preview_env_dropdown(
            vec![EnvironmentEntry {
                name: "one".to_string(),
                inherits_from: None,
                variable_count: 1,
            }],
            Some(0),
        );
        assert_eq!(app.send_environment(), Ok(Some("one".to_string())));
        app.active_environment = Some(99);
        assert_eq!(app.send_environment(), Err(TransportLock::DiscoveryFailed));
        let (dir, mut app) = app_with_policy("send-start", "http://127.0.0.1:9/never", "").await;
        app.send_selected(None).await.unwrap();
        assert!(app.is_in_flight());
        assert!(matches!(app.status(), RunStatus::Running));
        app.abandon_run();
        drop(std::fs::remove_dir_all(&dir));
    }

    #[tokio::test]
    async fn send_task_sends_channel_outcome() {
        let request = HttpRequest {
            method: Some("GET".to_string()),
            url: Some("http://127.0.0.1:9/never".to_string()),
            ..HttpRequest::default()
        };
        let plan = minimal_plan(None, request, TransportLock::Open);
        let (sender, mut receiver) = mpsc::channel(1);
        send_task(plan, watch::channel(false).1, sender).await;
        let outcome = receiver.try_recv().unwrap();
        assert!(matches!(outcome.0, RunResult::Err(_)));
        assert!(outcome.1.is_some());
    }

    #[test]
    fn terminal_runner_helpers_report_errors_without_a_tty() {
        assert!(run_tui_interactive(None, None, None).is_err());
        let runtime = build_runtime().unwrap();
        let cli = TuiLaunch {
            appearance: Some(Appearance::Light),
            theme: Some("nord".to_string()),
            path: Some(fixture()),
        };
        let app = runtime.block_on(load_app(&cli));
        assert_eq!(app.collection_name(), Some("Pet Store"));
        assert_eq!(app.custom_theme_name(), Some("nord"));
        let backend = ratatui::backend::TestBackend::new(40, 10);
        let mut terminal = Terminal::new(backend).unwrap();
        let cli = TuiLaunch {
            appearance: None,
            theme: None,
            path: None,
        };
        assert!(runtime.block_on(run_app(cli, &mut terminal)).is_err());
        let backend = ratatui::backend::TestBackend::new(40, 10);
        let mut terminal = Terminal::new(backend).unwrap();
        let cli = TuiLaunch {
            appearance: None,
            theme: None,
            path: None,
        };
        assert!(run_runtime(cli, &mut terminal).is_err());
        let backend = ratatui::backend::TestBackend::new(40, 10);
        let terminal = Terminal::new(backend).unwrap();
        let cli = TuiLaunch {
            appearance: None,
            theme: None,
            path: None,
        };
        assert!(run_with_terminal(cli, terminal).is_err());
    }

    #[test]
    fn nearby_entries_child_process_contract() {
        let dir = unique_temp_dir("facet-tui-nearby-child");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("opencollection.yml"), "x").unwrap();
        let exe = std::env::current_exe().unwrap();
        let out = std::process::Command::new(exe)
            .args([
                "--exact",
                "app::tests::nearby_entries_child",
                "--ignored",
                "--test-threads=1",
            ])
            .current_dir(&dir)
            .env("FACET_TUI_NEARBY_CHILD", "1")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        drop(std::fs::remove_dir_all(&dir));
    }

    #[test]
    #[ignore = "run in its own process by nearby_entries_child_process_contract"]
    fn nearby_entries_child() {
        assert_eq!(std::env::var("FACET_TUI_NEARBY_CHILD").as_deref(), Ok("1"));
        let entries = App::nearby_entries();
        assert!(!entries.is_empty());
        assert!(entries.iter().any(|entry| entry.path.is_dir()));
    }
    #[tokio::test]
    async fn env_form_action_and_overlay_move_contract() {
        let mut form = EnvForm {
            step: EnvFormStep::Value,
            environment: "local".to_string(),
            name: "token".to_string(),
            secret: false,
            input: "ab".to_string(),
        };
        assert!(matches!(
            env_form_key_action(&mut form, KeyCode::Backspace),
            EnvFormAction::Ignore
        ));
        assert_eq!(form.input, "a");
        assert!(matches!(
            env_form_key_action(&mut form, KeyCode::Char('\u{7}')),
            EnvFormAction::Ignore
        ));
        assert_eq!(form.input, "a");
        assert!(matches!(
            env_form_key_action(&mut form, KeyCode::Char('x')),
            EnvFormAction::Ignore
        ));
        assert_eq!(form.input, "ax");
        assert!(matches!(
            env_form_key_action(&mut form, KeyCode::Esc),
            EnvFormAction::Cancel
        ));
        let mut app = env_populated_app().await;
        app.env_overlay.as_mut().unwrap().selected = 0;
        app.env_overlay.as_mut().unwrap().move_selection(99);
        assert_eq!(app.env_overlay().unwrap().selected, 2);
        app.env_overlay.as_mut().unwrap().move_selection(99);
        assert_eq!(app.env_overlay().unwrap().selected, 2);
    }

    #[tokio::test]
    async fn sparkline_statuses_session_scope_contract() {
        let (dir, mut stored) = app_with_store().await;
        let all = sparkline_statuses(&dir, "Pets/List pets", HistoryScope::All);
        assert!(!all.is_empty());
        assert!(
            sparkline_statuses_with(
                &dir,
                "Pets/List pets",
                HistoryScope::Session,
                Some("absent".to_string())
            )
            .is_empty()
        );
        stored.command = "history".to_string();
        stored.execute_command().await.unwrap();
        assert!(stored.history_grid().is_some());
        drop(std::fs::remove_dir_all(&dir));
    }

    #[tokio::test]
    async fn env_dropdown_and_cycle_keys_contract() {
        let envs = vec![
            EnvironmentEntry {
                name: "one".to_string(),
                inherits_from: None,
                variable_count: 1,
            },
            EnvironmentEntry {
                name: "two".to_string(),
                inherits_from: None,
                variable_count: 1,
            },
            EnvironmentEntry {
                name: "three".to_string(),
                inherits_from: None,
                variable_count: 1,
            },
        ];
        let mut app = App::empty();
        app.preview_env_dropdown(envs, None);
        assert!(app.handle_env_dropdown_key(KeyCode::Down).unwrap());
        assert_eq!(app.active_environment(), Some(0));
        assert!(app.handle_env_dropdown_key(KeyCode::Down).unwrap());
        assert_eq!(app.active_environment(), Some(1));
        assert!(app.handle_env_dropdown_key(KeyCode::Up).unwrap());
        assert_eq!(app.active_environment(), Some(0));
        assert!(app.handle_env_dropdown_key(KeyCode::Up).unwrap());
        assert_eq!(app.active_environment(), None);
        app.cycle_environment(1);
        assert_eq!(app.active_environment(), Some(0));
        app.cycle_environment(-1);
        assert_eq!(app.active_environment(), None);
        app.active_environment = Some(2);
        app.cycle_environment(1);
        assert_eq!(app.active_environment(), None);
    }
}
