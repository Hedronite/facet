//! Versioned, human-editable theme files (the Theme files section in
//! `docs/FACET.md`), for `facet tui` only. No GPUI desktop theme files are
//! shipped in this workspace.
//!
//! A theme file is TOML at `<config dir>/themes/<name>.toml` (the config
//! dir is `FACET_CONFIG_DIR` or the platform config dir for `facet`):
//!
//! ```toml
//! version = 1
//! name = "midnight-honey"
//! extends = "graphite"          # built-in base: graphite | porcelain
//!
//! [colors]
//! accent = "#e7821b"
//! window_bg = "#1d1e22"
//! ```
//!
//! Rules, per DESIGN.md: parsing and validation live here, outside every
//! component; unsupported versions and invalid fields reject the **whole
//! file**; missing tokens merge with the built-in base; a rejected file
//! leaves a complete built-in theme in place; errors name the source file
//! and the offending field. Unknown top-level keys are tolerated (the
//! format grows additively inside a version); unknown `[colors]` tokens
//! are rejected — a typo'd token silently doing nothing is the worse
//! failure for a color file. Colors are `#rrggbb` only.

use std::fmt;
use std::path::{Path, PathBuf};

use ratatui::style::Color;

use crate::theme::{Appearance, Depth, Palette, Theme};

/// The only schema version this binary reads.
pub(crate) const THEME_FILE_VERSION: i64 = 1;

/// A parsed, validated theme file: the built-in base it extends plus the
/// merged palette (overrides applied, everything else from the base).
#[derive(Clone, Debug)]
pub struct ThemeFile {
    name: String,
    extends: Appearance,
    palette: Palette,
    /// Number of `[colors]` overrides the file set.
    overrides: usize,
}

impl ThemeFile {
    /// Reads and validates a theme file.
    ///
    /// # Errors
    ///
    /// Returns [`ThemeFileError`] when the file cannot be read or fails validation.
    pub fn load(path: &Path) -> Result<Self, ThemeFileError> {
        let text = std::fs::read_to_string(path).map_err(|error| ThemeFileError::Io {
            path: path.to_path_buf(),
            message: error.to_string(),
        })?;
        Self::parse(path, &text)
    }

    /// Parses and validates. `path` is used for error reporting and the
    /// default name (file stem); the file is never read here.
    ///
    /// # Errors
    ///
    /// Returns [`ThemeFileError`] when the document is malformed, has an
    /// unsupported version, or names a missing, invalid, or unknown field.
    pub(crate) fn parse(path: &Path, text: &str) -> Result<Self, ThemeFileError> {
        let table = parse_table(path, text, "theme file must be a TOML table")?;
        let version = required_version(path, &table)?;
        if version != THEME_FILE_VERSION {
            return Err(ThemeFileError::UnsupportedVersion {
                path: path.to_path_buf(),
                found: version,
            });
        }
        let extends = parse_extends(path, &table)?;
        let name = parse_name(path, &table)?;
        let mut palette = Palette::for_appearance(extends);
        let overrides = table
            .get("colors")
            .map_or(Ok(0), |colors| apply_colors(path, colors, &mut palette))?;
        Ok(Self {
            name,
            extends,
            palette,
            overrides,
        })
    }

    /// Parses an Omarchy colors.toml palette.
    ///
    /// # Errors
    ///
    /// Returns [`ThemeFileError`] when the document is not a TOML table or a
    /// mapped color is not `#rrggbb`.
    pub(crate) fn parse_omarchy(
        path: &Path,
        name: &str,
        text: &str,
    ) -> Result<Self, ThemeFileError> {
        let table = parse_table(path, text, "Omarchy colors.toml must be a TOML table")?;
        let extends = table
            .get("mode")
            .and_then(toml::Value::as_str)
            .and_then(Appearance::from_flag)
            .unwrap_or(Appearance::Dark);
        let mut palette = Palette::for_appearance(extends);
        let overrides = apply_omarchy(path, &table, &mut palette)?;
        Ok(Self {
            name: name.to_owned(),
            extends,
            palette,
            overrides,
        })
    }

    /// Theme name (`name =` or the file stem).
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The built-in base this theme extends.
    pub fn extends(&self) -> Appearance {
        self.extends
    }

    /// How many `[colors]` tokens the file set.
    pub fn override_count(&self) -> usize {
        self.overrides
    }

    /// Builds the active theme at a color depth.
    pub(crate) fn theme(&self, depth: Depth) -> Theme {
        Theme::from_palette(self.extends, self.palette).with_depth(depth)
    }
}

/// Why a theme file was rejected. Every variant names the file; field
/// errors name the field (DESIGN.md: report source and field, never crash).
#[derive(Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum ThemeFileError {
    /// Unreadable file.
    Io {
        /// Source path.
        path: PathBuf,
        /// Underlying I/O error message.
        message: String,
    },
    /// Not TOML / not a table.
    Parse {
        /// Source path.
        path: PathBuf,
        /// Parse error message.
        message: String,
    },
    /// A required field is absent.
    MissingField {
        /// Source path.
        path: PathBuf,
        /// Missing field name.
        field: &'static str,
    },
    /// `version` is not 1.
    UnsupportedVersion {
        /// Source path.
        path: PathBuf,
        /// Version value found in the file.
        found: i64,
    },
    /// A field has the wrong type or an invalid value.
    InvalidField {
        /// Source path.
        path: PathBuf,
        /// Field path (for example `colors.accent` or `extends`).
        field: String,
        /// Why the value was rejected.
        reason: String,
    },
    /// A `[colors]` token this version does not know.
    UnknownField {
        /// Source path.
        path: PathBuf,
        /// Unknown field path.
        field: String,
    },
}

impl ThemeFileError {
    /// The source file.
    pub fn path(&self) -> &Path {
        match self {
            Self::Io { path, .. }
            | Self::Parse { path, .. }
            | Self::MissingField { path, .. }
            | Self::UnsupportedVersion { path, .. }
            | Self::InvalidField { path, .. }
            | Self::UnknownField { path, .. } => path,
        }
    }

    /// The offending field, when the error has one.
    pub fn field(&self) -> Option<&str> {
        match self {
            Self::MissingField { field, .. } => Some(field),
            Self::InvalidField { field, .. } | Self::UnknownField { field, .. } => Some(field),
            _ => None,
        }
    }
}

impl fmt::Display for ThemeFileError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io { path, message } => {
                write!(formatter, "{}: {message}", path.display())
            }
            Self::Parse { path, message } => {
                write!(formatter, "{}: {message}", path.display())
            }
            Self::MissingField { path, field } => {
                write!(
                    formatter,
                    "{}: missing required field `{field}`",
                    path.display()
                )
            }
            Self::UnsupportedVersion { path, found } => write!(
                formatter,
                "{}: unsupported theme version {found} (this facet reads version {THEME_FILE_VERSION})",
                path.display()
            ),
            Self::InvalidField {
                path,
                field,
                reason,
            } => write!(formatter, "{}: {field}: {reason}", path.display()),
            Self::UnknownField { path, field } => write!(
                formatter,
                "{}: unknown token `{field}` (see docs/FACET.md § Theme files)",
                path.display()
            ),
        }
    }
}

impl std::error::Error for ThemeFileError {}

/// The themes directory: `<config dir>/themes`.
pub(crate) fn themes_dir() -> Option<PathBuf> {
    lattice::machine_config_dir().map(|dir| dir.join("themes"))
}

/// Resolves a `--theme` / `:theme` argument to a file path: an explicit
/// path (contains a separator or ends in `.toml`) is used as-is; a bare
/// name resolves to `<themes dir>/<name>.toml`.
///
/// # Errors
///
/// Returns [`ThemeFileError::Io`] when a bare name has no config directory.
pub(crate) fn resolve_theme_path(argument: &str) -> Result<PathBuf, ThemeFileError> {
    resolve_theme_path_with(themes_dir, argument)
}

fn resolve_theme_path_with(
    dir: impl FnOnce() -> Option<PathBuf>,
    argument: &str,
) -> Result<PathBuf, ThemeFileError> {
    let looks_like_path =
        argument.ends_with(".toml") || argument.contains('/') || argument.contains('\\');
    if looks_like_path {
        return Ok(PathBuf::from(argument));
    }
    let path = dir()
        .map(|dir| dir.join(format!("{argument}.toml")))
        .ok_or_else(|| ThemeFileError::Io {
            path: PathBuf::from(argument),
            message: "no config directory for theme discovery".to_string(),
        })?;
    Ok(path)
}

/// Vendored Omarchy palettes: name, display path, embedded TOML.
const VENDORED_THEMES: [(&str, &str, &str); 24] = [
    (
        "hedron",
        "themes/omarchy/hedron/colors.toml",
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../themes/omarchy/hedron/colors.toml"
        )),
    ),
    (
        "hedron-light",
        "themes/omarchy/hedron-light/colors.toml",
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../themes/omarchy/hedron-light/colors.toml"
        )),
    ),
    (
        "catppuccin",
        "themes/omarchy/catppuccin/colors.toml",
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../themes/omarchy/catppuccin/colors.toml"
        )),
    ),
    (
        "catppuccin-latte",
        "themes/omarchy/catppuccin-latte/colors.toml",
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../themes/omarchy/catppuccin-latte/colors.toml"
        )),
    ),
    (
        "ethereal",
        "themes/omarchy/ethereal/colors.toml",
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../themes/omarchy/ethereal/colors.toml"
        )),
    ),
    (
        "everforest",
        "themes/omarchy/everforest/colors.toml",
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../themes/omarchy/everforest/colors.toml"
        )),
    ),
    (
        "flexoki-light",
        "themes/omarchy/flexoki-light/colors.toml",
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../themes/omarchy/flexoki-light/colors.toml"
        )),
    ),
    (
        "gruvbox",
        "themes/omarchy/gruvbox/colors.toml",
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../themes/omarchy/gruvbox/colors.toml"
        )),
    ),
    (
        "hackerman",
        "themes/omarchy/hackerman/colors.toml",
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../themes/omarchy/hackerman/colors.toml"
        )),
    ),
    (
        "kanagawa",
        "themes/omarchy/kanagawa/colors.toml",
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../themes/omarchy/kanagawa/colors.toml"
        )),
    ),
    (
        "last-horizon",
        "themes/omarchy/last-horizon/colors.toml",
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../themes/omarchy/last-horizon/colors.toml"
        )),
    ),
    (
        "lumon",
        "themes/omarchy/lumon/colors.toml",
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../themes/omarchy/lumon/colors.toml"
        )),
    ),
    (
        "lupine",
        "themes/omarchy/lupine/colors.toml",
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../themes/omarchy/lupine/colors.toml"
        )),
    ),
    (
        "matte-black",
        "themes/omarchy/matte-black/colors.toml",
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../themes/omarchy/matte-black/colors.toml"
        )),
    ),
    (
        "miasma",
        "themes/omarchy/miasma/colors.toml",
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../themes/omarchy/miasma/colors.toml"
        )),
    ),
    (
        "nord",
        "themes/omarchy/nord/colors.toml",
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../themes/omarchy/nord/colors.toml"
        )),
    ),
    (
        "osaka-jade",
        "themes/omarchy/osaka-jade/colors.toml",
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../themes/omarchy/osaka-jade/colors.toml"
        )),
    ),
    (
        "retro-82",
        "themes/omarchy/retro-82/colors.toml",
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../themes/omarchy/retro-82/colors.toml"
        )),
    ),
    (
        "ristretto",
        "themes/omarchy/ristretto/colors.toml",
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../themes/omarchy/ristretto/colors.toml"
        )),
    ),
    (
        "rose-pine",
        "themes/omarchy/rose-pine/colors.toml",
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../themes/omarchy/rose-pine/colors.toml"
        )),
    ),
    (
        "solitude",
        "themes/omarchy/solitude/colors.toml",
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../themes/omarchy/solitude/colors.toml"
        )),
    ),
    (
        "tokyo-night",
        "themes/omarchy/tokyo-night/colors.toml",
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../themes/omarchy/tokyo-night/colors.toml"
        )),
    ),
    (
        "vantablack",
        "themes/omarchy/vantablack/colors.toml",
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../themes/omarchy/vantablack/colors.toml"
        )),
    ),
    (
        "white",
        "themes/omarchy/white/colors.toml",
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../themes/omarchy/white/colors.toml"
        )),
    ),
];

/// Loads a named vendored Omarchy colors.toml palette.
///
/// # Errors
///
/// Returns [`ThemeFileError::Io`] for an unknown name and
/// [`ThemeFileError`] when the embedded palette fails validation.
pub(crate) fn load_named(name: &str) -> Result<ThemeFile, ThemeFileError> {
    let Some((_, path, text)) = VENDORED_THEMES
        .iter()
        .find(|(candidate, _, _)| *candidate == name)
    else {
        return Err(ThemeFileError::Io {
            path: PathBuf::from(name),
            message: "unknown vendored theme".to_owned(),
        });
    };
    ThemeFile::parse_omarchy(Path::new(path), name, text)
}

/// Reads the live Omarchy theme under `home`, when that state exists.
///
/// # Errors
///
/// Returns [`ThemeFileError`] when the live colors file cannot be read or
/// fails validation.
pub(crate) fn load_omarchy_at(home: &Path) -> Result<Option<ThemeFile>, ThemeFileError> {
    let root = home.join(".local/state/omarchy/current/theme");
    let colors = root.join("colors.toml");
    if !colors.is_file() {
        return Ok(None);
    }
    let name = std::fs::read_to_string(root.join("../theme.name"))
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "omarchy".to_owned());
    let text = std::fs::read_to_string(&colors).map_err(|error| ThemeFileError::Io {
        path: colors.clone(),
        message: error.to_string(),
    })?;
    ThemeFile::parse_omarchy(&colors, &name, &text).map(Some)
}

/// One entry of `facet theme list`: a built-in or a file on disk.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ThemeEntry {
    /// Theme name (`graphite` / `porcelain` for built-ins).
    pub name: String,
    /// `built-in` or `file`.
    pub source: &'static str,
    /// File path for file themes.
    pub path: Option<PathBuf>,
    /// Base appearance for file themes that parse.
    pub extends: Option<Appearance>,
    /// Validation error text for files that do not parse.
    pub error: Option<String>,
}

/// Built-ins first, then every `*.toml` in the themes directory (sorted),
/// validated but never fatal — invalid files list with their error.
pub fn list_themes() -> Vec<ThemeEntry> {
    list_themes_in(themes_dir())
}

fn list_themes_in(dir: Option<PathBuf>) -> Vec<ThemeEntry> {
    let mut entries = builtin_themes();
    let Some(dir) = dir else {
        return entries;
    };
    let Ok(read_dir) = std::fs::read_dir(&dir) else {
        return entries;
    };
    let mut files: Vec<PathBuf> = read_dir
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "toml"))
        .collect();
    files.sort();
    entries.extend(files.into_iter().map(file_theme_entry));
    entries
}

fn builtin_themes() -> Vec<ThemeEntry> {
    vec![
        ThemeEntry {
            name: "graphite".to_string(),
            source: "built-in",
            path: None,
            extends: Some(Appearance::Dark),
            error: None,
        },
        ThemeEntry {
            name: "porcelain".to_string(),
            source: "built-in",
            path: None,
            extends: Some(Appearance::Light),
            error: None,
        },
    ]
}

fn file_theme_entry(path: PathBuf) -> ThemeEntry {
    match ThemeFile::load(&path) {
        Ok(theme) => ThemeEntry {
            name: theme.name().to_string(),
            source: "file",
            path: Some(path),
            extends: Some(theme.extends()),
            error: None,
        },
        Err(error) => ThemeEntry {
            name: theme_name_fallback(&path),
            source: "file",
            path: Some(path),
            extends: None,
            error: Some(error.to_string()),
        },
    }
}

fn theme_name_fallback(path: &Path) -> String {
    path.file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_else(|| "theme".to_string())
}

/// `#rrggbb` → RGB. The only accepted color literal.
fn parse_hex(text: &str) -> Option<Color> {
    let hex = text.strip_prefix('#')?;
    if hex.len() != 6 || !hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    let channel = |index: usize| {
        let part = hex.get(index..index + 2)?;
        u8::from_str_radix(part, 16).ok()
    };
    Some(Color::Rgb(channel(0)?, channel(2)?, channel(4)?))
}

fn parse_table(path: &Path, text: &str, message: &str) -> Result<toml::Table, ThemeFileError> {
    let document: toml::Value = toml::from_str(text).map_err(|error| ThemeFileError::Parse {
        path: path.to_path_buf(),
        message: error.to_string(),
    })?;
    match document {
        toml::Value::Table(table) => Ok(table),
        _ => Err(ThemeFileError::Parse {
            path: path.to_path_buf(),
            message: message.to_owned(),
        }),
    }
}

fn required_version(path: &Path, table: &toml::Table) -> Result<i64, ThemeFileError> {
    let version = table
        .get("version")
        .ok_or_else(|| ThemeFileError::MissingField {
            path: path.to_path_buf(),
            field: "version",
        })?;
    version
        .as_integer()
        .ok_or_else(|| ThemeFileError::InvalidField {
            path: path.to_path_buf(),
            field: "version".to_string(),
            reason: "expected an integer".to_string(),
        })
}

fn parse_extends(path: &Path, table: &toml::Table) -> Result<Appearance, ThemeFileError> {
    let value = table
        .get("extends")
        .ok_or_else(|| ThemeFileError::MissingField {
            path: path.to_path_buf(),
            field: "extends",
        })?;
    let text = value.as_str().ok_or_else(|| ThemeFileError::InvalidField {
        path: path.to_path_buf(),
        field: "extends".to_string(),
        reason: "expected \"graphite\" or \"porcelain\"".to_string(),
    })?;
    Appearance::from_flag(text).ok_or_else(|| ThemeFileError::InvalidField {
        path: path.to_path_buf(),
        field: "extends".to_string(),
        reason: format!("expected \"graphite\" or \"porcelain\", got {text:?}"),
    })
}

fn parse_name(path: &Path, table: &toml::Table) -> Result<String, ThemeFileError> {
    let Some(value) = table.get("name") else {
        return Ok(theme_name_fallback(path));
    };
    let name = value.as_str().ok_or_else(|| ThemeFileError::InvalidField {
        path: path.to_path_buf(),
        field: "name".to_string(),
        reason: "expected a string".to_string(),
    })?;
    if name.is_empty() {
        return Err(ThemeFileError::InvalidField {
            path: path.to_path_buf(),
            field: "name".to_string(),
            reason: "must not be empty".to_string(),
        });
    }
    Ok(name.to_string())
}

fn apply_colors(
    path: &Path,
    colors: &toml::Value,
    palette: &mut Palette,
) -> Result<usize, ThemeFileError> {
    let colors = colors
        .as_table()
        .ok_or_else(|| ThemeFileError::InvalidField {
            path: path.to_path_buf(),
            field: "colors".to_string(),
            reason: "expected a table of token = \"#rrggbb\"".to_string(),
        })?;
    let mut overrides = 0;
    for (token, value) in colors {
        let field = format!("colors.{token}");
        let hex = value.as_str().ok_or_else(|| ThemeFileError::InvalidField {
            path: path.to_path_buf(),
            field: field.clone(),
            reason: "expected a \"#rrggbb\" string".to_string(),
        })?;
        let color = parse_hex(hex).ok_or_else(|| ThemeFileError::InvalidField {
            path: path.to_path_buf(),
            field: field.clone(),
            reason: format!("expected \"#rrggbb\", got {hex:?}"),
        })?;
        if !set_token(palette, token, color) {
            return Err(ThemeFileError::UnknownField {
                path: path.to_path_buf(),
                field,
            });
        }
        overrides += 1;
    }
    Ok(overrides)
}

fn apply_omarchy(
    path: &Path,
    table: &toml::Table,
    palette: &mut Palette,
) -> Result<usize, ThemeFileError> {
    const MAPPINGS: [(&str, &str); 8] = [
        ("accent", "accent"),
        ("selection", "selection_active_bg"),
        ("muted", "text_muted"),
        ("background", "window_bg"),
        ("dark_background", "sidebar_bg"),
        ("lighter_background", "editor_bg"),
        ("foreground", "text_primary"),
        ("light_foreground", "text_secondary"),
    ];
    let mut overrides = 0;
    for (source, target) in MAPPINGS {
        let Some(value) = table.get(source).and_then(toml::Value::as_str) else {
            continue;
        };
        let color = parse_hex(value).ok_or_else(|| ThemeFileError::InvalidField {
            path: path.to_path_buf(),
            field: source.to_owned(),
            reason: format!("expected #rrggbb, got {value:?}"),
        })?;
        let _ = set_token(palette, target, color);
        overrides += 1;
    }
    if let Some(value) = table.get("selection").and_then(toml::Value::as_str)
        && let Some(color) = parse_hex(value)
    {
        let _ = set_token(palette, "selection_inactive_bg", color);
    }
    Ok(overrides)
}

type TokenSetter = fn(&mut Palette, Color);

macro_rules! token_setter {
    ($field:ident) => {
        |palette: &mut Palette, color: Color| palette.$field = color
    };
    ($role:ident.$field:ident) => {
        |palette: &mut Palette, color: Color| palette.$role.$field = color
    };
}

const TOKEN_SETTERS: [(&str, TokenSetter); 49] = [
    ("window_fg", token_setter!(window.fg)),
    ("window_bg", token_setter!(window.bg)),
    ("sidebar_fg", token_setter!(sidebar.fg)),
    ("sidebar_bg", token_setter!(sidebar.bg)),
    ("editor_fg", token_setter!(editor.fg)),
    ("editor_bg", token_setter!(editor.bg)),
    ("raised_fg", token_setter!(raised.fg)),
    ("raised_bg", token_setter!(raised.bg)),
    ("overlay_fg", token_setter!(overlay.fg)),
    ("overlay_bg", token_setter!(overlay.bg)),
    ("text_primary", token_setter!(text_primary)),
    ("text_secondary", token_setter!(text_secondary)),
    ("text_muted", token_setter!(text_muted)),
    ("text_placeholder", token_setter!(text_placeholder)),
    ("text_inverse", token_setter!(text_inverse)),
    ("border_subtle", token_setter!(border_subtle)),
    ("border_standard", token_setter!(border_standard)),
    ("border_strong", token_setter!(border_strong)),
    ("border_focused", token_setter!(border_focused)),
    ("accent", token_setter!(accent)),
    ("accent_hover", token_setter!(accent_hover)),
    ("accent_pressed", token_setter!(accent_pressed)),
    ("accent_disabled", token_setter!(accent_disabled)),
    ("accent_disabled_fg", token_setter!(accent_disabled_fg)),
    ("selection_active_bg", token_setter!(selection_active_bg)),
    ("selection_active_fg", token_setter!(selection_active_fg)),
    (
        "selection_inactive_bg",
        token_setter!(selection_inactive_bg),
    ),
    (
        "selection_inactive_fg",
        token_setter!(selection_inactive_fg),
    ),
    ("status_success", token_setter!(status_success)),
    ("status_warning", token_setter!(status_warning)),
    ("status_error", token_setter!(status_error)),
    ("status_informational", token_setter!(status_informational)),
    ("method_get", token_setter!(method_get)),
    ("method_post", token_setter!(method_post)),
    ("method_put", token_setter!(method_put)),
    ("method_patch", token_setter!(method_patch)),
    ("method_delete", token_setter!(method_delete)),
    ("method_other", token_setter!(method_other)),
    (
        "response_informational",
        token_setter!(response_informational),
    ),
    ("response_success", token_setter!(response_success)),
    ("response_redirect", token_setter!(response_redirect)),
    (
        "response_client_error",
        token_setter!(response_client_error),
    ),
    (
        "response_server_error",
        token_setter!(response_server_error),
    ),
    ("syntax_property", token_setter!(syntax_property)),
    ("syntax_string", token_setter!(syntax_string)),
    ("syntax_number", token_setter!(syntax_number)),
    ("syntax_boolean", token_setter!(syntax_boolean)),
    ("syntax_null", token_setter!(syntax_null)),
    ("syntax_punctuation", token_setter!(syntax_punctuation)),
];

/// Applies one `[colors]` token. Returns `false` for a token this schema
/// version does not define. The token names are the public contract;
/// docs/FACET.md § Theme files lists them in the same groups.
fn set_token(palette: &mut Palette, token: &str, color: Color) -> bool {
    let Some((_, setter)) = TOKEN_SETTERS.iter().find(|(name, _)| *name == token) else {
        return false;
    };
    setter(palette, color);
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn path() -> &'static Path {
        Path::new("midnight-honey.toml")
    }

    #[test]
    fn valid_file_merges_overrides_with_the_base() {
        let theme = ThemeFile::parse(
            path(),
            r##"
version = 1
name = "midnight-honey"
extends = "graphite"

[colors]
accent = "#ff0000"
window_bg = "#101012"
"##,
        )
        .unwrap();
        assert_eq!(theme.name(), "midnight-honey");
        assert_eq!(theme.extends(), Appearance::Dark);
        assert_eq!(theme.override_count(), 2);
        assert_eq!(theme.palette.accent, Color::Rgb(255, 0, 0));
        assert_eq!(theme.palette.window.bg, Color::Rgb(16, 16, 18));
        // Untouched tokens come from Graphite Honey.
        assert_eq!(
            theme.palette.text_primary,
            Palette::graphite_honey().text_primary
        );
    }

    #[test]
    fn name_defaults_to_the_file_stem() {
        let theme = ThemeFile::parse(path(), "version = 1\nextends = \"porcelain\"\n").unwrap();
        assert_eq!(theme.name(), "midnight-honey");
        assert_eq!(theme.extends(), Appearance::Light);
        assert_eq!(theme.override_count(), 0);
    }

    #[test]
    fn unsupported_version_rejects_the_file() {
        let error = ThemeFile::parse(path(), "version = 2\nextends = \"graphite\"\n").unwrap_err();
        assert_eq!(
            error,
            ThemeFileError::UnsupportedVersion {
                path: path().to_path_buf(),
                found: 2,
            }
        );
    }

    #[test]
    fn missing_version_rejects_the_file() {
        let error = ThemeFile::parse(path(), "extends = \"graphite\"\n").unwrap_err();
        assert_eq!(
            error,
            ThemeFileError::MissingField {
                path: path().to_path_buf(),
                field: "version",
            }
        );
    }

    #[test]
    fn bad_hex_names_the_field() {
        let error = ThemeFile::parse(
            path(),
            "version = 1\nextends = \"graphite\"\n[colors]\naccent = \"red\"\n",
        )
        .unwrap_err();
        assert_eq!(
            error,
            ThemeFileError::InvalidField {
                path: path().to_path_buf(),
                field: "colors.accent".to_string(),
                reason: "expected \"#rrggbb\", got \"red\"".to_string(),
            }
        );
    }

    #[test]
    fn unknown_color_token_rejects_the_file() {
        let error = ThemeFile::parse(
            path(),
            "version = 1\nextends = \"graphite\"\n[colors]\naccnet = \"#ff0000\"\n",
        )
        .unwrap_err();
        assert_eq!(
            error,
            ThemeFileError::UnknownField {
                path: path().to_path_buf(),
                field: "colors.accnet".to_string(),
            }
        );
    }

    #[test]
    fn unknown_top_level_keys_are_tolerated() {
        // Additive growth inside a version: a future optional key must not
        // break this binary.
        let theme = ThemeFile::parse(
            path(),
            "version = 1\nextends = \"graphite\"\nauthor = \"example\"\n",
        )
        .unwrap();
        assert_eq!(theme.extends(), Appearance::Dark);
    }

    #[test]
    fn invalid_extends_rejects_the_file() {
        let error = ThemeFile::parse(path(), "version = 1\nextends = \"neon\"\n").unwrap_err();
        assert!(matches!(
            error,
            ThemeFileError::InvalidField { field, .. } if field == "extends"
        ));
    }

    #[test]
    fn syntax_error_is_a_parse_error() {
        let error = ThemeFile::parse(path(), "version = = 1\n").unwrap_err();
        assert!(matches!(error, ThemeFileError::Parse { .. }));
    }

    #[test]
    fn uppercase_hex_is_accepted() {
        let theme = ThemeFile::parse(
            path(),
            "version = 1\nextends = \"graphite\"\n[colors]\naccent = \"#E7821B\"\n",
        )
        .unwrap();
        assert_eq!(theme.palette.accent, Color::Rgb(0xe7, 0x82, 0x1b));
    }

    #[test]
    fn theme_builds_at_any_depth() {
        let file = ThemeFile::parse(path(), "version = 1\nextends = \"graphite\"\n").unwrap();
        let theme = file.theme(Depth::Indexed);
        assert_eq!(theme.appearance(), Appearance::Dark);
        assert_eq!(theme.depth(), Depth::Indexed);
    }

    #[test]
    fn omarchy_palette_maps_known_keys_and_keeps_missing_defaults() {
        let file = ThemeFile::parse_omarchy(
            Path::new("colors.toml"),
            "Omahedron",
            r##"mode = "light"
accent = "#010203"
foreground = "#040506"
"##,
        )
        .unwrap();
        assert_eq!(file.name(), "Omahedron");
        assert_eq!(file.extends(), Appearance::Light);
        assert_eq!(file.override_count(), 2);
        assert_eq!(file.palette.accent, Color::Rgb(1, 2, 3));
        assert_eq!(file.palette.text_primary, Color::Rgb(4, 5, 6));
        assert_eq!(
            file.palette.text_muted,
            Palette::porcelain_honey().text_muted
        );
    }

    #[test]
    fn vendored_omarchy_theme_is_selectable() {
        let theme = super::load_named("hedron").unwrap();
        assert_eq!(theme.name(), "hedron");
        assert_eq!(theme.extends(), Appearance::Dark);
    }

    #[test]
    fn all_bundled_omarchy_themes_are_selectable() {
        for name in [
            "catppuccin",
            "catppuccin-latte",
            "ethereal",
            "everforest",
            "flexoki-light",
            "gruvbox",
            "hackerman",
            "kanagawa",
            "last-horizon",
            "lumon",
            "lupine",
            "matte-black",
            "miasma",
            "nord",
            "osaka-jade",
            "retro-82",
            "ristretto",
            "rose-pine",
            "solitude",
            "tokyo-night",
            "vantablack",
            "white",
            "hedron",
            "hedron-light",
        ] {
            let theme = super::load_named(name).unwrap();
            assert_eq!(theme.name(), name);
        }
    }

    #[test]
    fn omarchy_priority_prefers_muted_and_foreground() {
        let file = ThemeFile::parse_omarchy(
            Path::new("colors.toml"),
            "priority",
            r##"mode = "dark"
muted = "#010203"
dark_foreground = "#040506"
foreground = "#070809"
bright_foreground = "#0a0b0c"
"##,
        )
        .unwrap();
        assert_eq!(file.palette.text_muted, Color::Rgb(1, 2, 3));
        assert_eq!(file.palette.text_primary, Color::Rgb(7, 8, 9));
    }
    #[test]
    fn error_accessors_and_display_cover_every_variant() {
        let path = Path::new("bad.toml");
        let parse = ThemeFileError::Parse {
            path: path.to_path_buf(),
            message: "boom".to_string(),
        };
        assert_eq!(parse.path(), path);
        assert_eq!(parse.field(), None);
        assert!(parse.to_string().contains("bad.toml: boom"));
        let missing = ThemeFileError::MissingField {
            path: path.to_path_buf(),
            field: "extends",
        };
        assert_eq!(missing.path(), path);
        assert_eq!(missing.field(), Some("extends"));
        assert!(
            missing
                .to_string()
                .contains("missing required field `extends`")
        );
        let unknown = ThemeFileError::UnknownField {
            path: path.to_path_buf(),
            field: "colors.nope".to_string(),
        };
        assert_eq!(unknown.field(), Some("colors.nope"));
        assert!(unknown.to_string().contains("unknown token `colors.nope`"));
        let version = ThemeFileError::UnsupportedVersion {
            path: path.to_path_buf(),
            found: 2,
        };
        assert!(version.to_string().contains("version 2"));
    }

    #[test]
    fn parse_rejects_each_invalid_field_shape() {
        assert!(matches!(
            ThemeFile::parse(path(), "1").unwrap_err(),
            ThemeFileError::Parse { .. }
        ));
        assert!(matches!(
            ThemeFile::parse(path(), "version = \"1\"\nextends = \"graphite\"\n").unwrap_err(),
            ThemeFileError::InvalidField { field, .. } if field == "version"
        ));
        assert!(matches!(
            ThemeFile::parse(path(), "version = 1\n").unwrap_err(),
            ThemeFileError::MissingField {
                field: "extends",
                ..
            }
        ));
        assert!(matches!(
            ThemeFile::parse(path(), "version = 1\nextends = 1\n").unwrap_err(),
            ThemeFileError::InvalidField { field, .. } if field == "extends"
        ));
        assert!(matches!(
            ThemeFile::parse(path(), "version = 1\nextends = \"graphite\"\nname = 1\n").unwrap_err(),
            ThemeFileError::InvalidField { field, .. } if field == "name"
        ));
        assert!(matches!(
            ThemeFile::parse(path(), "version = 1\nextends = \"graphite\"\nname = \"\"\n").unwrap_err(),
            ThemeFileError::InvalidField { field, .. } if field == "name"
        ));
        assert!(matches!(
            ThemeFile::parse(path(), "version = 1\nextends = \"graphite\"\ncolors = 1\n").unwrap_err(),
            ThemeFileError::InvalidField { field, .. } if field == "colors"
        ));
        assert!(matches!(
            ThemeFile::parse(path(), "version = 1\nextends = \"graphite\"\n[colors]\naccent = 1\n").unwrap_err(),
            ThemeFileError::InvalidField { field, .. } if field == "colors.accent"
        ));
        let omarchy =
            ThemeFile::parse_omarchy(Path::new("colors.toml"), "bad", "accent = \"nope\"\n")
                .unwrap_err();
        assert!(matches!(omarchy, ThemeFileError::InvalidField { field, .. } if field == "accent"));
    }

    #[test]
    fn path_resolution_and_theme_listing_cover_filesystem_branches() {
        let dir = tempfile::tempdir().unwrap();
        let themes = dir.path().join("themes");
        std::fs::create_dir_all(&themes).unwrap();
        std::fs::write(
            themes.join("good.toml"),
            "version = 1\nextends = \"graphite\"\n",
        )
        .unwrap();
        std::fs::write(themes.join("bad.toml"), "version = 2\n").unwrap();
        std::fs::write(themes.join("ignored.txt"), "x").unwrap();
        let entries = super::list_themes_in(Some(themes.clone()));
        assert_eq!(entries.len(), 4);
        assert_eq!(entries.iter().filter(|e| e.error.is_some()).count(), 1);
        assert!(super::list_themes_in(Some(dir.path().join("missing"))).len() == 2);
        assert!(super::list_themes_in(None).len() == 2);
        assert_eq!(
            super::resolve_theme_path_with(|| Some(themes.clone()), "good").unwrap(),
            themes.join("good.toml")
        );
        assert_eq!(
            super::resolve_theme_path_with(|| None, "good")
                .unwrap_err()
                .path(),
            Path::new("good")
        );
        assert_eq!(
            super::resolve_theme_path_with(|| None, "x.toml").unwrap(),
            PathBuf::from("x.toml")
        );
        let unknown = super::load_named("not-a-theme").unwrap_err();
        assert!(unknown.to_string().contains("unknown vendored theme"));
    }

    #[test]
    fn live_omarchy_state_covers_missing_named_and_invalid_files() {
        let dir = tempfile::tempdir().unwrap();
        assert!(super::load_omarchy_at(dir.path()).unwrap().is_none());
        let root = dir.path().join(".local/state/omarchy/current/theme");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("colors.toml"), "accent = \"#010203\"\n").unwrap();
        let loaded = super::load_omarchy_at(dir.path()).unwrap().unwrap();
        assert_eq!(loaded.name(), "omarchy");
        std::fs::write(
            dir.path().join(".local/state/omarchy/current/theme.name"),
            " custom \n",
        )
        .unwrap();
        let loaded = super::load_omarchy_at(dir.path()).unwrap().unwrap();
        assert_eq!(loaded.name(), "custom");
        std::fs::write(root.join("colors.toml"), "accent = \"bad\"\n").unwrap();
        assert!(super::load_omarchy_at(dir.path()).is_err());
        let _omarchy = super::load_omarchy_at(dir.path());
        assert!(!super::list_themes().is_empty());
    }
}
