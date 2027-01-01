//! Semantic design tokens for the Facet TUI.
//!
//! Maps the Porcelain Honey (light) and Graphite Honey (dark) palettes
//! onto a role-based token model. Their palette values retain historical
//! provenance from `crates/desktop/src/theme.rs` at audited source SHA
//! `2c6ecfd` (Apache-2.0), as recorded in the root NOTICE. Components consume
//! `Theme`/`Style` values rather than embedding raw colors so appearance can
//! change without touching call sites.
//!
//! The palette constants remain intentionally duplicated; this TUI has no
//! dependency on the retired GPUI desktop crate.
//!
//! Three resolvers are provided per token, selected by the terminal's
//! color depth:
//! 1. Truecolor — `Color::Rgb` from the canonical hex.
//! 2. 256-color — `Color::Indexed` chosen to keep the domain colors
//!    distinct (GET teal, success jade, POST/honey distinct from DELETE).
//! 3. 16-color — named ANSI. The resolver never collapses GET/POST/DELETE
//!    into the same channel; on 16-color GET is Cyan, POST is Yellow+Bold,
//!    DELETE is LightRed, and 2xx is LightGreen.

use ratatui::style::{Color, Modifier, Style};

const PORCELAIN_HONEY_PALETTE: Palette = Palette {
    window: Role::new(rgb(0x4b4641), rgb(0xf8f6f2)),
    sidebar: Role::new(rgb(0x4b4641), rgb(0xf1eee9)),
    editor: Role::new(rgb(0x4b4641), rgb(0xfaf8f5)),
    raised: Role::new(rgb(0x4b4641), rgb(0xfcf9f5)),
    overlay: Role::new(rgb(0x4b4641), rgb(0xfdfbf8)),
    text_primary: rgb(0x4b4641),
    text_secondary: rgb(0x6c655e),
    text_muted: rgb(0x8b837a),
    text_placeholder: rgb(0xa9a199),
    text_inverse: rgb(0xffffff),
    border_subtle: rgb(0xe7e1d9),
    border_standard: rgb(0xdcd4cb),
    border_strong: rgb(0xc5b9ad),
    border_focused: rgb(0xe7821b),
    accent: rgb(0xe7821b),
    accent_hover: rgb(0xd96f10),
    accent_pressed: rgb(0xb9570c),
    accent_disabled: rgb(0xe7e1d9),
    accent_disabled_fg: rgb(0xa9a199),
    selection_active_bg: rgb(0xe7821b),
    selection_active_fg: rgb(0xffffff),
    selection_inactive_bg: rgb(0xebe5de),
    selection_inactive_fg: rgb(0x4b4641),
    status_success: rgb(0x2d8a5b),
    status_warning: rgb(0xe7821b),
    status_error: rgb(0xc43d3d),
    status_informational: rgb(0x227c8f),
    method_get: rgb(0x1f8a70),
    method_post: rgb(0xe7821b),
    method_put: rgb(0xaa7d24),
    method_patch: rgb(0x7c5bbd),
    method_delete: rgb(0xc43d3d),
    method_other: rgb(0x7a7469),
    response_informational: rgb(0x227c8f),
    response_success: rgb(0x2d8a5b),
    response_redirect: rgb(0xaa7d24),
    response_client_error: rgb(0xe7821b),
    response_server_error: rgb(0xc43d3d),
    syntax_property: rgb(0x227c8f),
    syntax_string: rgb(0x2d8a5b),
    syntax_number: rgb(0xe7821b),
    syntax_boolean: rgb(0x7c5bbd),
    syntax_null: rgb(0x7a7469),
    syntax_punctuation: rgb(0xa9a199),
};

const GRAPHITE_HONEY_PALETTE: Palette = Palette {
    window: Role::new(rgb(0xe9e6e0), rgb(0x1d1e22)),
    sidebar: Role::new(rgb(0xe9e6e0), rgb(0x1a1b1f)),
    editor: Role::new(rgb(0xe9e6e0), rgb(0x222327)),
    raised: Role::new(rgb(0xe9e6e0), rgb(0x222327)),
    overlay: Role::new(rgb(0xe9e6e0), rgb(0x292a2e)),
    text_primary: rgb(0xe9e6e0),
    text_secondary: rgb(0xcac5bd),
    text_muted: rgb(0xa7a19a),
    text_placeholder: rgb(0x807c76),
    text_inverse: rgb(0x1d1e22),
    border_subtle: rgb(0x2b2c31),
    border_standard: rgb(0x3c3e43),
    border_strong: rgb(0x57585d),
    border_focused: rgb(0xd98e26),
    accent: rgb(0xd98e26),
    accent_hover: rgb(0xf0a338),
    accent_pressed: rgb(0xb97620),
    accent_disabled: rgb(0x2b2c31),
    accent_disabled_fg: rgb(0x807c76),
    selection_active_bg: rgb(0xd98e26),
    selection_active_fg: rgb(0x1d1e22),
    selection_inactive_bg: rgb(0x2b2c31),
    selection_inactive_fg: rgb(0xe9e6e0),
    status_success: rgb(0x79d19a),
    status_warning: rgb(0xe39a32),
    status_error: rgb(0xff7f7f),
    status_informational: rgb(0x75c6d4),
    method_get: rgb(0x72d6c2),
    method_post: rgb(0xe39a32),
    method_put: rgb(0xcaa95f),
    method_patch: rgb(0xb89af7),
    method_delete: rgb(0xff7f7f),
    method_other: rgb(0xa6a39e),
    response_informational: rgb(0x75c6d4),
    response_success: rgb(0x79d19a),
    response_redirect: rgb(0xcaa95f),
    response_client_error: rgb(0xe39a32),
    response_server_error: rgb(0xff7f7f),
    syntax_property: rgb(0x75c6d4),
    syntax_string: rgb(0x79d19a),
    syntax_number: rgb(0xe39a32),
    syntax_boolean: rgb(0xb89af7),
    syntax_null: rgb(0xa6a39e),
    syntax_punctuation: rgb(0x85817b),
};

/// Light or dark palette selection.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum Appearance {
    /// Porcelain Honey — warm porcelain light, golden-orange accent.
    Light,
    /// Graphite Honey — deep carbon dark, golden-orange accent.
    Dark,
}

impl Appearance {
    /// Human-facing appearance name.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Light => "Porcelain Honey",
            Self::Dark => "Graphite Honey",
        }
    }

    /// Parses `--appearance` values. Graphite is the dark default;
    /// Porcelain is the light appearance.
    #[must_use]
    pub fn from_flag(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "graphite" | "dark" | "graphite-honey" => Some(Self::Dark),
            "porcelain" | "light" | "porcelain-honey" => Some(Self::Light),
            _ => None,
        }
    }
}

/// One role's foreground/background pair.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Role {
    pub(crate) fg: Color,
    pub(crate) bg: Color,
}

impl Role {
    pub(crate) const fn new(fg: Color, bg: Color) -> Self {
        Self { fg, bg }
    }
}

/// Full semantic palette for one appearance.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Palette {
    pub(crate) window: Role,
    pub(crate) sidebar: Role,
    pub(crate) editor: Role,
    pub(crate) raised: Role,
    pub(crate) overlay: Role,
    pub(crate) text_primary: Color,
    pub(crate) text_secondary: Color,
    pub(crate) text_muted: Color,
    pub(crate) text_placeholder: Color,
    pub(crate) text_inverse: Color,
    pub(crate) border_subtle: Color,
    pub(crate) border_standard: Color,
    pub(crate) border_strong: Color,
    pub(crate) border_focused: Color,
    pub(crate) accent: Color,
    pub(crate) accent_hover: Color,
    pub(crate) accent_pressed: Color,
    pub(crate) accent_disabled: Color,
    pub(crate) accent_disabled_fg: Color,
    pub(crate) selection_active_bg: Color,
    pub(crate) selection_active_fg: Color,
    pub(crate) selection_inactive_bg: Color,
    pub(crate) selection_inactive_fg: Color,
    pub(crate) status_success: Color,
    pub(crate) status_warning: Color,
    pub(crate) status_error: Color,
    pub(crate) status_informational: Color,
    pub(crate) method_get: Color,
    pub(crate) method_post: Color,
    pub(crate) method_put: Color,
    pub(crate) method_patch: Color,
    pub(crate) method_delete: Color,
    pub(crate) method_other: Color,
    pub(crate) response_informational: Color,
    pub(crate) response_success: Color,
    pub(crate) response_redirect: Color,
    pub(crate) response_client_error: Color,
    pub(crate) response_server_error: Color,
    pub(crate) syntax_property: Color,
    pub(crate) syntax_string: Color,
    pub(crate) syntax_number: Color,
    pub(crate) syntax_boolean: Color,
    pub(crate) syntax_null: Color,
    pub(crate) syntax_punctuation: Color,
}

impl Palette {
    /// Porcelain Honey — warm porcelain light theme.
    pub(crate) const fn porcelain_honey() -> Self {
        PORCELAIN_HONEY_PALETTE
    }

    /// Graphite Honey — deep carbon dark theme, paired with Porcelain Honey.
    pub(crate) const fn graphite_honey() -> Self {
        GRAPHITE_HONEY_PALETTE
    }

    /// Resolves the palette for the chosen appearance.
    pub(crate) const fn for_appearance(appearance: Appearance) -> Self {
        match appearance {
            Appearance::Light => Self::porcelain_honey(),
            Appearance::Dark => Self::graphite_honey(),
        }
    }

    /// Returns the method color for an HTTP method name.
    pub(crate) fn method(&self, method: &str) -> Color {
        match method.to_ascii_uppercase().as_str() {
            "GET" => self.method_get,
            "POST" => self.method_post,
            "PUT" => self.method_put,
            "PATCH" => self.method_patch,
            "DELETE" => self.method_delete,
            _ => self.method_other,
        }
    }

    /// Returns the response color for a numeric HTTP status code.
    pub(crate) fn response_status(&self, status: u16) -> Color {
        match status {
            100..=199 => self.response_informational,
            200..=299 => self.response_success,
            300..=399 => self.response_redirect,
            400..=499 => self.response_client_error,
            500..=599 => self.response_server_error,
            _ => self.text_muted,
        }
    }
}

/// Color depth advertised by the terminal. Drives the resolver.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum Depth {
    /// Full 24-bit RGB color.
    Truecolor,
    /// 256-color indexed palette.
    Indexed,
    /// Basic 16-color ANSI slots.
    Ansi16,
}

impl Depth {
    /// Picks a depth from the `COLORTERM` / `TERM` environment the way
    /// `ratatui` and most TUIs do.
    #[must_use]
    pub fn from_env() -> Self {
        Self::from_values(
            std::env::var("COLORTERM").ok().as_deref(),
            std::env::var("TERM").ok().as_deref(),
        )
    }

    fn from_values(color_term: Option<&str>, term: Option<&str>) -> Self {
        if color_term.is_some_and(|value| {
            let value = value.to_ascii_lowercase();
            value.contains("truecolor") || value.contains("24bit")
        }) {
            return Self::Truecolor;
        }
        let term = term.unwrap_or_default();
        if term.contains("256color") || term.contains("256") {
            return Self::Indexed;
        }
        if term.is_empty() {
            return Self::Truecolor;
        }
        Self::Ansi16
    }
}

/// Active theme binding the palette to a concrete appearance + depth.
#[derive(Clone, Copy, Debug)]
pub struct Theme {
    appearance: Appearance,
    palette: Palette,
    depth: Depth,
}

impl Theme {
    /// Builds a truecolor theme for a built-in appearance.
    #[must_use]
    pub const fn new(appearance: Appearance) -> Self {
        Self {
            appearance,
            palette: Palette::for_appearance(appearance),
            depth: Depth::Truecolor,
        }
    }

    /// A theme over a custom palette (a theme file's overrides merged into
    /// a built-in base). The appearance stays the base's, so lower depths
    /// resolve through the built-in role channels.
    pub(crate) const fn from_palette(appearance: Appearance, palette: Palette) -> Self {
        Self {
            appearance,
            palette,
            depth: Depth::Truecolor,
        }
    }

    /// Sets the color depth resolver used by this theme.
    #[must_use]
    pub fn with_depth(mut self, depth: Depth) -> Self {
        self.depth = depth;
        self
    }

    /// The built-in appearance this theme resolves from.
    #[must_use]
    pub const fn appearance(self) -> Appearance {
        self.appearance
    }

    pub(crate) const fn palette(self) -> Palette {
        self.palette
    }

    /// The active color depth resolver.
    #[must_use]
    pub const fn depth(self) -> Depth {
        self.depth
    }

    pub(crate) fn toggle(self) -> Self {
        let next = match self.appearance {
            Appearance::Light => Appearance::Dark,
            Appearance::Dark => Appearance::Light,
        };
        Self {
            appearance: next,
            palette: Palette::for_appearance(next),
            depth: self.depth,
        }
    }

    /// Returns a `Theme` chosen from `COLORFGBG` when set: light background
    /// implies Porcelain, dark background implies Graphite. Falls back to
    /// Graphite Honey (the dark default per the flavor note).
    #[must_use]
    pub fn detect_default() -> Self {
        let colorfgbg = std::env::var("COLORFGBG").ok();
        let appearance = Self::appearance_from_colorfgbg(colorfgbg.as_deref());
        Self::new(appearance).with_depth(Depth::from_env())
    }

    fn appearance_from_colorfgbg(value: Option<&str>) -> Appearance {
        let Some(last) = value.and_then(|value| value.rsplit(';').next()) else {
            return Appearance::Dark;
        };
        match last {
            "white" | "7" | "7;" | "15;" => Appearance::Light,
            _ => Appearance::Dark,
        }
    }
}

impl Default for Theme {
    fn default() -> Self {
        Self::detect_default()
    }
}

/// 256-color resolver. Keep GET, success, POST, and DELETE in distinct
/// channels; near-truecolor hexes collapse gracefully but never blur the
/// method families.
const INDEXED_LIGHT: [Color; Role256::COUNT] = [
    Color::Indexed(255),
    Color::Indexed(255),
    Color::Indexed(231),
    Color::Indexed(239),
    Color::Indexed(245),
    Color::Indexed(252),
    Color::Indexed(208),
    Color::Indexed(231),
    Color::Indexed(36),
    Color::Indexed(136),
    Color::Indexed(97),
    Color::Indexed(167),
    Color::Indexed(244),
    Color::Indexed(29),
    Color::Indexed(30),
    Color::Indexed(167),
];
const INDEXED_DARK: [Color; Role256::COUNT] = [
    Color::Indexed(234),
    Color::Indexed(234),
    Color::Indexed(236),
    Color::Indexed(254),
    Color::Indexed(247),
    Color::Indexed(238),
    Color::Indexed(172),
    Color::Indexed(234),
    Color::Indexed(79),
    Color::Indexed(179),
    Color::Indexed(147),
    Color::Indexed(210),
    Color::Indexed(247),
    Color::Indexed(114),
    Color::Indexed(116),
    Color::Indexed(210),
];

pub(crate) fn indexed(appearance: Appearance, kind: Role256) -> Color {
    let table = match appearance {
        Appearance::Light => &INDEXED_LIGHT,
        Appearance::Dark => &INDEXED_DARK,
    };
    table.get(kind as usize).copied().unwrap_or(Color::Reset)
}

/// 16-color resolver. The dark/light split picks the background tone
/// (Black vs White); the rest of the slots are chosen so GET, POST,
/// DELETE, 2xx, and 4xx remain distinct without collapsing to Yellow.
const ANSI_LIGHT: [Color; Role16::COUNT] = [
    Color::White,
    Color::Black,
    Color::DarkGray,
    Color::Gray,
    Color::Yellow,
    Color::White,
    Color::Cyan,
    Color::Black,
    Color::Magenta,
    Color::Red,
    Color::DarkGray,
    Color::Green,
    Color::Blue,
    Color::Red,
];
const ANSI_DARK: [Color; Role16::COUNT] = [
    Color::Black,
    Color::White,
    Color::DarkGray,
    Color::DarkGray,
    Color::Yellow,
    Color::Black,
    Color::LightCyan,
    Color::White,
    Color::Magenta,
    Color::LightRed,
    Color::Gray,
    Color::LightGreen,
    Color::Cyan,
    Color::LightRed,
];

pub(crate) fn ansi(appearance: Appearance, kind: Role16) -> Color {
    let table = match appearance {
        Appearance::Light => &ANSI_LIGHT,
        Appearance::Dark => &ANSI_DARK,
    };
    table.get(kind as usize).copied().unwrap_or(Color::Reset)
}

/// Semantic palette role mapped to an ANSI 256-color index.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(usize)]
pub(crate) enum Role256 {
    Window,
    Sidebar,
    Overlay,
    TextPrimary,
    TextMuted,
    Border,
    Accent,
    AccentInverse,
    MethodGet,
    MethodPut,
    MethodPatch,
    MethodDelete,
    MethodOther,
    StatusSuccess,
    StatusInformational,
    StatusError,
}

impl Role256 {
    const COUNT: usize = 16;
}

/// Semantic palette role mapped to a basic 16-color ANSI slot.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(usize)]
pub(crate) enum Role16 {
    Background,
    TextPrimary,
    TextMuted,
    Border,
    Accent,
    AccentInverse,
    MethodGet,
    MethodPut,
    MethodPatch,
    MethodDelete,
    MethodOther,
    StatusSuccess,
    StatusInformational,
    StatusError,
}

impl Role16 {
    const COUNT: usize = 14;
}

/// Resolves a semantic token through the active depth. `palette` is the
/// canonical truecolor palette; this maps it to indexed/16-color when
/// the terminal cannot render truecolor.
pub(crate) fn resolve(theme: Theme, palette_token: PaletteToken) -> Color {
    let palette = theme.palette();
    let truth = palette_token.truth(&palette);
    match theme.depth() {
        Depth::Truecolor => truth,
        Depth::Indexed => indexed(theme.appearance(), palette_token.into_role256(truth)),
        Depth::Ansi16 => ansi(theme.appearance(), palette_token.into_role16(truth)),
    }
}

/// Identifies which role a token is, so resolvers can pick a sensible
/// channel without re-implementing the palette mapping per widget.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(usize)]
pub(crate) enum PaletteToken {
    WindowBg,
    SidebarBg,
    EditorBg,
    TextPrimary,
    TextSecondary,
    TextMuted,
    TextPlaceholder,
    TextInverse,
    BorderStandard,
    Accent,
    MethodGet,
    MethodPost,
    MethodPut,
    MethodPatch,
    MethodDelete,
    MethodOther,
    StatusSuccess,
    StatusInformational,
    StatusError,
    SelectionInactiveBg,
    SelectionInactiveFg,
}

type TruthFn = fn(&Palette) -> Color;

struct TokenRow {
    role256: Role256,
    role16: Role16,
    truth: TruthFn,
}

const TOKEN_ROWS: [TokenRow; 21] = [
    TokenRow {
        role256: Role256::Window,
        role16: Role16::Background,
        truth: |p| p.window.bg,
    },
    TokenRow {
        role256: Role256::Sidebar,
        role16: Role16::Background,
        truth: |p| p.sidebar.bg,
    },
    TokenRow {
        role256: Role256::Window,
        role16: Role16::Background,
        truth: |p| p.editor.bg,
    },
    TokenRow {
        role256: Role256::TextPrimary,
        role16: Role16::TextPrimary,
        truth: |p| p.text_primary,
    },
    TokenRow {
        role256: Role256::TextPrimary,
        role16: Role16::TextPrimary,
        truth: |p| p.text_secondary,
    },
    TokenRow {
        role256: Role256::TextMuted,
        role16: Role16::TextMuted,
        truth: |p| p.text_muted,
    },
    TokenRow {
        role256: Role256::TextMuted,
        role16: Role16::TextMuted,
        truth: |p| p.text_placeholder,
    },
    TokenRow {
        role256: Role256::AccentInverse,
        role16: Role16::AccentInverse,
        truth: |p| p.text_inverse,
    },
    TokenRow {
        role256: Role256::Border,
        role16: Role16::Border,
        truth: |p| p.border_standard,
    },
    TokenRow {
        role256: Role256::Accent,
        role16: Role16::Accent,
        truth: |p| p.accent,
    },
    TokenRow {
        role256: Role256::MethodGet,
        role16: Role16::MethodGet,
        truth: |p| p.method_get,
    },
    TokenRow {
        role256: Role256::Accent,
        role16: Role16::Accent,
        truth: |p| p.method_post,
    },
    TokenRow {
        role256: Role256::MethodPut,
        role16: Role16::MethodPut,
        truth: |p| p.method_put,
    },
    TokenRow {
        role256: Role256::MethodPatch,
        role16: Role16::MethodPatch,
        truth: |p| p.method_patch,
    },
    TokenRow {
        role256: Role256::MethodDelete,
        role16: Role16::MethodDelete,
        truth: |p| p.method_delete,
    },
    TokenRow {
        role256: Role256::MethodOther,
        role16: Role16::MethodOther,
        truth: |p| p.method_other,
    },
    TokenRow {
        role256: Role256::StatusSuccess,
        role16: Role16::StatusSuccess,
        truth: |p| p.status_success,
    },
    TokenRow {
        role256: Role256::StatusInformational,
        role16: Role16::StatusInformational,
        truth: |p| p.status_informational,
    },
    TokenRow {
        role256: Role256::StatusError,
        role16: Role16::StatusError,
        truth: |p| p.status_error,
    },
    TokenRow {
        role256: Role256::Overlay,
        role16: Role16::Border,
        truth: |p| p.selection_inactive_bg,
    },
    TokenRow {
        role256: Role256::TextPrimary,
        role16: Role16::TextPrimary,
        truth: |p| p.selection_inactive_fg,
    },
];

impl PaletteToken {
    fn row(self) -> &'static TokenRow {
        static FALLBACK: TokenRow = TokenRow {
            role256: Role256::Window,
            role16: Role16::Background,
            truth: |_| Color::Reset,
        };
        TOKEN_ROWS.get(self as usize).unwrap_or(&FALLBACK)
    }

    fn truth(self, palette: &Palette) -> Color {
        (self.row().truth)(palette)
    }

    fn into_role256(self, _truth: Color) -> Role256 {
        self.row().role256
    }

    fn into_role16(self, _truth: Color) -> Role16 {
        self.row().role16
    }
}

/// Resolved ratatui styles derived from the active theme and color mode.
#[derive(Clone, Copy, Debug)]
pub struct Styles {
    pub(crate) base: Style,
    pub(crate) title: Style,
    pub(crate) border: Style,
    pub(crate) title_focused: Style,
    pub(crate) status_idle: Style,
    pub(crate) status_running: Style,
    pub(crate) status_success: Style,
    pub(crate) status_error: Style,
    pub(crate) selected_row: Style,
    pub(crate) muted: Style,
    pub(crate) method: Style,
    pub(crate) url: Style,
    pub(crate) sidebar: Style,
    pub(crate) editor: Style,
    pub(crate) stone_pill: Style,
    pub(crate) placeholder: Style,
    pub(crate) accent_text: Style,
    /// Wordmark and footer brackets: bold accent on the window ground.
    pub brand: Style,
    /// Lattice nodes on the splash.
    pub brand_bright: Style,
    /// Lattice edges on the splash.
    pub brand_line: Style,
    /// Filled brand band: carbon-on-gold (text inverse on accent), bold.
    /// Reserved for the splash hexagon outline — the one place the brand
    /// gets a filled frame instead of a line.
    pub brand_fill: Style,
}

impl Styles {
    /// Builds a coherent set of `Style` values for the given theme. The
    /// chrome here never paints a pane border in the accent color;
    /// accent is reserved for fills (selected row, Send) and the title.
    #[must_use]
    pub fn for_theme(theme: Theme) -> Self {
        let colors = ChromeColors::new(theme);
        let base = Style::new().fg(colors.text_primary).bg(colors.window_bg);
        let (title, title_focused, selected_row, brand_fill) = colors.fills(base);
        let (status_running, status_success, status_error) = colors.statuses(base);
        let brand_line = base.fg(colors.accent);
        let brand = brand_line.add_modifier(Modifier::BOLD);
        Self {
            base,
            title,
            border: base.fg(colors.border),
            title_focused,
            status_idle: base.fg(colors.muted),
            status_running,
            status_success,
            status_error,
            selected_row,
            muted: base.fg(colors.muted),
            method: base.add_modifier(Modifier::BOLD),
            url: base.fg(colors.text_secondary),
            sidebar: Style::new().fg(colors.text_primary).bg(colors.sidebar_bg),
            editor: Style::new().fg(colors.text_primary).bg(colors.editor_bg),
            stone_pill: Style::new()
                .fg(colors.selection_inactive_fg)
                .bg(colors.selection_inactive_bg)
                .add_modifier(Modifier::BOLD),
            placeholder: base.fg(colors.placeholder),
            accent_text: base.fg(colors.accent).add_modifier(Modifier::BOLD),
            brand,
            brand_bright: brand,
            brand_line,
            brand_fill,
        }
    }
}

struct ChromeColors {
    window_bg: Color,
    sidebar_bg: Color,
    editor_bg: Color,
    text_primary: Color,
    text_secondary: Color,
    text_inverse: Color,
    muted: Color,
    placeholder: Color,
    border: Color,
    accent: Color,
    selection_inactive_bg: Color,
    selection_inactive_fg: Color,
    status_informational: Color,
    status_success: Color,
    status_error: Color,
}

impl ChromeColors {
    fn new(theme: Theme) -> Self {
        Self {
            window_bg: resolve(theme, PaletteToken::WindowBg),
            sidebar_bg: resolve(theme, PaletteToken::SidebarBg),
            editor_bg: resolve(theme, PaletteToken::EditorBg),
            text_primary: resolve(theme, PaletteToken::TextPrimary),
            text_secondary: resolve(theme, PaletteToken::TextSecondary),
            text_inverse: resolve(theme, PaletteToken::TextInverse),
            muted: resolve(theme, PaletteToken::TextMuted),
            placeholder: resolve(theme, PaletteToken::TextPlaceholder),
            border: resolve(theme, PaletteToken::BorderStandard),
            accent: resolve(theme, PaletteToken::Accent),
            selection_inactive_bg: resolve(theme, PaletteToken::SelectionInactiveBg),
            selection_inactive_fg: resolve(theme, PaletteToken::SelectionInactiveFg),
            status_informational: resolve(theme, PaletteToken::StatusInformational),
            status_success: resolve(theme, PaletteToken::StatusSuccess),
            status_error: resolve(theme, PaletteToken::StatusError),
        }
    }

    fn fills(&self, base: Style) -> (Style, Style, Style, Style) {
        let title = Style::new()
            .fg(self.text_inverse)
            .bg(self.accent)
            .add_modifier(Modifier::BOLD);
        let title_focused = Style::new()
            .fg(self.accent)
            .bg(self.window_bg)
            .add_modifier(Modifier::BOLD);
        let selected_row = base
            .fg(self.text_inverse)
            .bg(self.accent)
            .add_modifier(Modifier::BOLD);
        let brand_fill = Style::new()
            .fg(self.text_inverse)
            .bg(self.accent)
            .add_modifier(Modifier::BOLD);
        (title, title_focused, selected_row, brand_fill)
    }

    fn statuses(&self, base: Style) -> (Style, Style, Style) {
        let running = base
            .fg(self.status_informational)
            .add_modifier(Modifier::BOLD);
        let success = base.fg(self.status_success).add_modifier(Modifier::BOLD);
        let error = base.fg(self.status_error).add_modifier(Modifier::BOLD);
        (running, success, error)
    }
}

const fn rgb(value: u32) -> Color {
    Color::Rgb(
        ((value >> 16) & 0xff) as u8,
        ((value >> 8) & 0xff) as u8,
        (value & 0xff) as u8,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const ROLE256_ALL: [Role256; 16] = [
        Role256::Window,
        Role256::Sidebar,
        Role256::Overlay,
        Role256::TextPrimary,
        Role256::TextMuted,
        Role256::Border,
        Role256::Accent,
        Role256::AccentInverse,
        Role256::MethodGet,
        Role256::MethodPut,
        Role256::MethodPatch,
        Role256::MethodDelete,
        Role256::MethodOther,
        Role256::StatusSuccess,
        Role256::StatusInformational,
        Role256::StatusError,
    ];
    const ROLE16_ALL: [Role16; 14] = [
        Role16::Background,
        Role16::TextPrimary,
        Role16::TextMuted,
        Role16::Border,
        Role16::Accent,
        Role16::AccentInverse,
        Role16::MethodGet,
        Role16::MethodPut,
        Role16::MethodPatch,
        Role16::MethodDelete,
        Role16::MethodOther,
        Role16::StatusSuccess,
        Role16::StatusInformational,
        Role16::StatusError,
    ];

    #[test]
    fn both_appearances_round_trip() {
        let light = Theme::new(Appearance::Light);
        let dark = Theme::new(Appearance::Dark);
        assert_eq!(light.appearance(), Appearance::Light);
        assert_eq!(dark.appearance(), Appearance::Dark);
        assert_ne!(
            light.palette().window.bg,
            dark.palette().window.bg,
            "light and dark must differ on window background",
        );
    }

    #[test]
    fn accent_is_golden_orange_in_both_themes() {
        let light = Theme::new(Appearance::Light).palette();
        let dark = Theme::new(Appearance::Dark).palette();
        let (lr, lg, lb) = rgb_channels(light.accent);
        let (dr, dg, db) = rgb_channels(dark.accent);
        for (r, g, b) in [(lr, lg, lb), (dr, dg, db)] {
            assert!(r > 180, "accent red channel should be high, got {r}");
            assert!(g > 100, "accent green channel should be moderate, got {g}");
            assert!(b < 80, "accent blue channel should be low, got {b}");
        }
    }

    #[test]
    fn method_color_uses_families() {
        let palette = Theme::new(Appearance::Light).palette();
        assert_eq!(palette.method("GET"), palette.method_get);
        assert_eq!(palette.method("get"), palette.method_get);
        assert_eq!(palette.method("PATCH"), palette.method_patch);
        assert_eq!(palette.method("WAT"), palette.method_other);
    }

    #[test]
    fn response_status_buckets() {
        let palette = Theme::new(Appearance::Light).palette();
        assert_eq!(palette.response_status(101), palette.response_informational);
        assert_eq!(palette.response_status(204), palette.response_success);
        assert_eq!(palette.response_status(307), palette.response_redirect);
        assert_eq!(palette.response_status(404), palette.response_client_error);
        assert_eq!(palette.response_status(503), palette.response_server_error);
    }

    #[test]
    fn ansi_keeps_methods_distinct() {
        let dark = Theme::new(Appearance::Dark);
        let get = ansi(dark.appearance(), Role16::MethodGet);
        let post = ansi(dark.appearance(), Role16::Accent);
        let delete = ansi(dark.appearance(), Role16::MethodDelete);
        let success = ansi(dark.appearance(), Role16::StatusSuccess);
        assert_ne!(get, post, "GET and POST must differ in 16-color dark");
        assert_ne!(get, success, "GET and 2xx must differ in 16-color dark");
        assert_ne!(post, delete, "POST and DELETE must differ in 16-color dark");
    }

    #[test]
    fn indexed_keeps_methods_distinct() {
        let dark = Theme::new(Appearance::Dark);
        let get = indexed(dark.appearance(), Role256::MethodGet);
        let post = indexed(dark.appearance(), Role256::Accent);
        let delete = indexed(dark.appearance(), Role256::MethodDelete);
        assert_ne!(get, post);
        assert_ne!(post, delete);
    }

    #[test]
    fn appearance_flag_parses_aliases() {
        assert_eq!(Appearance::from_flag("graphite"), Some(Appearance::Dark));
        assert_eq!(Appearance::from_flag("Dark"), Some(Appearance::Dark));
        assert_eq!(
            Appearance::from_flag("porcelain-honey"),
            Some(Appearance::Light)
        );
        assert_eq!(Appearance::from_flag("light"), Some(Appearance::Light));
        assert_eq!(Appearance::from_flag("neon"), None);
    }

    #[test]
    fn stone_pill_is_not_honey_fill() {
        let dark = Theme::new(Appearance::Dark);
        let styles = Styles::for_theme(dark);
        assert_ne!(
            styles.stone_pill.bg, styles.selected_row.bg,
            "section tabs must not use the tree's honey fill"
        );
        assert_eq!(
            styles.selected_row.fg,
            Some(dark.palette().text_inverse),
            "dark selected row / Send is carbon on gold"
        );
    }

    #[test]
    fn brand_fill_is_the_filled_brand_band() {
        // The splash hexagon outline: text-inverse on accent, bold, in
        // both appearances. Distinct from the line/bright brand styles.
        for appearance in [Appearance::Dark, Appearance::Light] {
            let theme = Theme::new(appearance);
            let styles = Styles::for_theme(theme);
            let palette = theme.palette();
            assert_eq!(styles.brand_fill.fg, Some(palette.text_inverse));
            assert_eq!(styles.brand_fill.bg, Some(palette.accent));
            assert_ne!(
                styles.brand_fill.bg, styles.brand_line.bg,
                "fill must stand apart from the line style"
            );
        }
    }

    #[test]
    fn dark_filled_uses_carbon_foreground() {
        // The selected-row pair in Graphite is carbon (#1D1E22) on
        // gold (#D98E26). Light uses white on orange. The flavor note
        // calls this out as a load-bearing detail.
        let dark = Theme::new(Appearance::Dark).palette();
        let light = Theme::new(Appearance::Light).palette();
        assert_eq!(dark.text_inverse, rgb(0x1d1e22));
        assert_eq!(dark.selection_active_bg, dark.accent);
        assert_eq!(dark.selection_active_fg, dark.text_inverse);
        assert_eq!(light.text_inverse, rgb(0xffffff));
        assert_eq!(light.selection_active_fg, light.text_inverse);
    }

    #[test]
    fn depth_from_values_and_env_cover_all_branches() {
        assert_eq!(
            Depth::from_values(Some("truecolor"), None),
            Depth::Truecolor
        );
        assert_eq!(Depth::from_values(Some("24BIT"), None), Depth::Truecolor);
        assert_eq!(
            Depth::from_values(Some("truecolor"), Some("xterm")),
            Depth::Truecolor
        );
        assert_eq!(
            Depth::from_values(None, Some("xterm-256color")),
            Depth::Indexed
        );
        assert_eq!(Depth::from_values(None, Some("256")), Depth::Indexed);
        assert_eq!(Depth::from_values(None, Some("")), Depth::Truecolor);
        assert_eq!(Depth::from_values(None, None), Depth::Truecolor);
        assert_eq!(Depth::from_values(None, Some("xterm")), Depth::Ansi16);
        let _depth = Depth::from_env();
    }

    #[test]
    fn role_constructor_and_non_rgb_bucket_are_covered() {
        let role = Role::new(Color::Reset, Color::Black);
        assert_eq!(role.fg, Color::Reset);
        assert_eq!(rgb_channels(Color::Reset), (0, 0, 0));
    }

    #[test]
    fn appearance_from_colorfgbg_and_detect_default_cover_branches() {
        assert_eq!(Theme::appearance_from_colorfgbg(None), Appearance::Dark);
        assert_eq!(
            Theme::appearance_from_colorfgbg(Some("15;white")),
            Appearance::Light
        );
        assert_eq!(
            Theme::appearance_from_colorfgbg(Some("0;7")),
            Appearance::Light
        );
        assert_eq!(
            Theme::appearance_from_colorfgbg(Some("0;15;")),
            Appearance::Dark
        );
        assert_eq!(
            Theme::appearance_from_colorfgbg(Some("0;black")),
            Appearance::Dark
        );
        assert_eq!(
            Theme::appearance_from_colorfgbg(Some("15")),
            Appearance::Dark
        );
        let _theme = Theme::detect_default();
        let _default = Theme::default();
    }

    #[test]
    fn toggle_and_theme_accessors_round_trip() {
        let light = Theme::new(Appearance::Light);
        assert_eq!(light.toggle().appearance(), Appearance::Dark);
        assert_eq!(light.toggle().toggle().appearance(), Appearance::Light);
        assert_eq!(light.appearance(), Appearance::Light);
        assert_eq!(light.appearance().label(), "Porcelain Honey");
        assert_eq!(
            Theme::new(Appearance::Dark).appearance().label(),
            "Graphite Honey"
        );
        assert_eq!(Appearance::from_flag("PORCELAIN"), Some(Appearance::Light));
        assert_eq!(Appearance::from_flag("light"), Some(Appearance::Light));
        assert_eq!(Appearance::from_flag("graphite"), Some(Appearance::Dark));
    }

    #[test]
    fn every_palette_token_resolves_at_every_depth_and_appearance() {
        use PaletteToken::{
            Accent, BorderStandard, EditorBg, MethodDelete, MethodGet, MethodOther, MethodPatch,
            MethodPost, MethodPut, SelectionInactiveBg, SelectionInactiveFg, SidebarBg,
            StatusError, StatusInformational, StatusSuccess, TextInverse, TextMuted,
            TextPlaceholder, TextPrimary, TextSecondary, WindowBg,
        };
        let tokens = [
            WindowBg,
            SidebarBg,
            EditorBg,
            TextPrimary,
            TextSecondary,
            TextMuted,
            TextPlaceholder,
            TextInverse,
            BorderStandard,
            Accent,
            MethodGet,
            MethodPost,
            MethodPut,
            MethodPatch,
            MethodDelete,
            MethodOther,
            StatusSuccess,
            StatusInformational,
            StatusError,
            SelectionInactiveBg,
            SelectionInactiveFg,
        ];
        for appearance in [Appearance::Light, Appearance::Dark] {
            let palette = Palette::for_appearance(appearance);
            for token in tokens {
                let truth = token.truth(&palette);
                let _ = token.into_role256(truth);
                let _ = token.into_role16(truth);
                for depth in [Depth::Truecolor, Depth::Indexed, Depth::Ansi16] {
                    let _color = resolve(Theme::new(appearance).with_depth(depth), token);
                }
            }
        }
    }

    #[test]
    fn every_role_and_status_bucket_resolves() {
        for appearance in [Appearance::Light, Appearance::Dark] {
            for kind in ROLE256_ALL {
                let _color = indexed(appearance, kind);
            }
            for kind in ROLE16_ALL {
                let _color = ansi(appearance, kind);
            }
        }
        let palette = Theme::new(Appearance::Dark).palette();
        assert_eq!(palette.response_status(99), palette.text_muted);
        assert_eq!(palette.method("PUT"), palette.method_put);
        assert_eq!(palette.method("DELETE"), palette.method_delete);
        assert_eq!(palette.method("POST"), palette.method_post);
        assert_eq!(palette.method("OPTIONS"), palette.method_other);
    }

    #[test]
    fn styles_for_both_appearances_cover_all_depth_resolvers() {
        for appearance in [Appearance::Light, Appearance::Dark] {
            let theme = Theme::new(appearance);
            let truecolor = Styles::for_theme(theme);
            let indexed_styles = Styles::for_theme(theme.with_depth(Depth::Indexed));
            let ansi_styles = Styles::for_theme(theme.with_depth(Depth::Ansi16));
            assert_ne!(
                format!("{:?}", truecolor.base),
                format!("{:?}", indexed_styles.base)
            );
            assert_ne!(
                format!("{:?}", truecolor.base),
                format!("{:?}", ansi_styles.base)
            );
        }
    }

    fn rgb_channels(color: Color) -> (u8, u8, u8) {
        match color {
            Color::Rgb(r, g, b) => (r, g, b),
            _ => (0, 0, 0),
        }
    }
    #[test]
    fn chrome_status_styles_use_each_status_color() {
        for appearance in [Appearance::Light, Appearance::Dark] {
            let theme = Theme::new(appearance);
            let palette = theme.palette();
            let styles = Styles::for_theme(theme);
            assert_eq!(styles.status_running.fg, Some(palette.status_informational));
            assert_eq!(styles.status_success.fg, Some(palette.status_success));
            assert_eq!(styles.status_error.fg, Some(palette.status_error));
            assert!(styles.status_running.add_modifier.contains(Modifier::BOLD));
            assert!(styles.status_success.add_modifier.contains(Modifier::BOLD));
            assert!(styles.status_error.add_modifier.contains(Modifier::BOLD));
        }
    }
}
