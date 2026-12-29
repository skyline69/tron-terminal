//! User configuration.
//!
//! The config directory is `$XDG_CONFIG_HOME/tron`, usually `~/.config/tron`, on
//! Linux and macOS alike. `TRON_CONFIG_DIR` overrides it.
//!
//! ```text
//! ~/.config/tron/
//!   config.toml           main configuration
//!   themes/<name>.toml    color themes, selected with `theme = "<name>"`
//!   shaders/<name>.wgsl   post-processing shaders, listed in `[shader] files`
//! ```
//!
//! Every field has a default, so an empty or missing file is valid.

use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};

use etcetera::{AppStrategy, AppStrategyArgs};
use serde::{Deserialize, Deserializer};

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("cannot read {path}: {source}")]
    Read {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("invalid config {path}: {source}")]
    Parse {
        path: PathBuf,
        #[source]
        source: Box<toml::de::Error>,
    },
    #[error("theme `{0}` not found")]
    ThemeNotFound(String),
}

include!(concat!(env!("OUT_DIR"), "/builtin.rs"));

/// The documented example configuration, written as `config.toml` when there is none.
pub const EXAMPLE_CONFIG: &str = include_str!("../../../examples/config.toml");

/// Locations of configuration and data files.
#[derive(Debug, Clone)]
pub struct Paths {
    pub config_dir: PathBuf,
    pub config_file: PathBuf,
    pub themes_dir: PathBuf,
    pub shaders_dir: PathBuf,
    /// Generated data, such as the compiled terminfo entry.
    pub data_dir: PathBuf,
}

/// In a Flatpak, `XDG_CONFIG_HOME` points into the sandbox. tron keeps using the
/// host's `~/.config/tron`, so the configuration is the same outside the Flatpak.
fn flatpak_config_dir() -> Option<PathBuf> {
    if !Path::new("/.flatpak-info").exists() {
        return None;
    }
    let host = std::env::var_os("HOST_XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))?;
    Some(host.join("tron"))
}

impl Paths {
    pub fn discover() -> Option<Self> {
        let args = AppStrategyArgs { top_level_domain: "dev".into(), author: "tron".into(), app_name: "tron".into() };
        #[cfg(not(target_os = "macos"))]
        let strategy = etcetera::choose_app_strategy(args).ok()?;
        // Not ~/Library: terminal configuration on macOS lives with the other dotfiles.
        #[cfg(target_os = "macos")]
        let strategy = etcetera::app_strategy::Xdg::new(args).ok()?;
        let config_dir = std::env::var_os("TRON_CONFIG_DIR")
            .map(PathBuf::from)
            .or_else(flatpak_config_dir)
            .unwrap_or_else(|| strategy.config_dir());
        Some(Self::with_dirs(config_dir, strategy.data_dir()))
    }

    /// Writes the example configuration when `config.toml` does not exist yet.
    /// Returns whether it was written.
    pub fn create_config(&self) -> std::io::Result<bool> {
        if self.config_file.exists() {
            return Ok(false);
        }
        std::fs::create_dir_all(&self.config_dir)?;
        let file = std::fs::OpenOptions::new().write(true).create_new(true).open(&self.config_file);
        match file {
            Ok(mut file) => {
                std::io::Write::write_all(&mut file, EXAMPLE_CONFIG.as_bytes())?;
                Ok(true)
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => Ok(false),
            Err(error) => Err(error),
        }
    }

    pub fn with_dirs(config_dir: PathBuf, data_dir: PathBuf) -> Self {
        Self {
            config_file: config_dir.join("config.toml"),
            themes_dir: config_dir.join("themes"),
            shaders_dir: config_dir.join("shaders"),
            config_dir,
            data_dir,
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    /// Name of a theme in `themes/`, or a built-in theme.
    pub theme: Option<String>,
    /// Theme used when the system appearance is light. Falls back to `theme`.
    pub theme_light: Option<String>,
    /// Theme used when the system appearance is dark. Falls back to `theme`.
    pub theme_dark: Option<String>,
    pub font: FontConfig,
    pub window: WindowConfig,
    pub cursor: CursorConfig,
    /// Overrides applied on top of the theme.
    pub colors: ColorOverrides,
    pub scrollback: ScrollbackConfig,
    pub shell: ShellConfig,
    pub selection: SelectionConfig,
    pub clipboard: ClipboardConfig,
    pub shader: ShaderConfig,
    pub images: ImageConfig,
    pub bell: BellConfig,
    pub links: LinkConfig,
    pub notifications: NotificationConfig,
    pub harness: HarnessConfig,
    pub updates: UpdatesConfig,
    /// Show the startup screen (welcome, setup, tour) before the shell.
    /// Unset: only on the first launch.
    pub startup: Option<bool>,
    /// Animate the startup screen. Default true; `false` for reduced motion.
    pub startup_animations: Option<bool>,
    /// Key combination to action, for example `"ctrl+shift+c" = "copy"`.
    /// Entries override the defaults. `"none"` removes a default binding.
    pub keybindings: BTreeMap<String, String>,
}

/// Looks up a built-in theme TOML by name in O(1).
fn builtin_theme(name: &str) -> Option<&'static str> {
    static MAP: std::sync::OnceLock<std::collections::HashMap<&'static str, &'static str>> = std::sync::OnceLock::new();
    MAP.get_or_init(|| BUILTIN_THEMES.iter().copied().collect()).get(name).copied()
}

/// Looks up a built-in shader WGSL by name in O(1).
fn builtin_shader(name: &str) -> Option<&'static str> {
    static MAP: std::sync::OnceLock<std::collections::HashMap<&'static str, &'static str>> = std::sync::OnceLock::new();
    MAP.get_or_init(|| BUILTIN_SHADERS.iter().copied().collect()).get(name).copied()
}

/// Parses a theme TOML snippet directly into [`Colors`], avoiding full [`Config`] allocation.
pub fn parse_theme(text: &str) -> Result<Colors, toml::de::Error> {
    let mut colors = Colors::default();
    let theme: ColorOverrides = toml::from_str(text)?;
    theme.apply(&mut colors);
    colors.minimum_contrast = normalize_minimum_contrast(colors.minimum_contrast);
    Ok(colors)
}

impl Config {
    pub fn parse(text: &str) -> Result<Self, toml::de::Error> {
        toml::from_str(text)
    }

    /// Loads `config.toml`. A missing file yields the defaults.
    /// Default bindings merged with `[keybindings]`. Invalid entries are returned as errors.
    pub fn bindings(&self) -> (Vec<Binding>, Vec<String>) {
        static DEFAULTS: std::sync::OnceLock<Vec<Binding>> = std::sync::OnceLock::new();
        let defaults = DEFAULTS.get_or_init(|| {
            let mut map: BTreeMap<KeyCombo, Action> = BTreeMap::new();
            for (combo, action) in DEFAULT_BINDINGS {
                let combo = KeyCombo::parse(combo).expect("valid default binding");
                map.insert(combo, Action::parse(action).expect("valid default action"));
            }
            map.into_iter().map(|(combo, action)| Binding { combo, action }).collect()
        });
        if self.keybindings.is_empty() {
            return (defaults.clone(), Vec::new());
        }
        let mut map: BTreeMap<KeyCombo, Action> =
            defaults.iter().map(|b| (b.combo.clone(), b.action.clone())).collect();
        let mut errors = Vec::new();
        for (combo, action) in &self.keybindings {
            match (KeyCombo::parse(combo), Action::parse(action)) {
                (Some(combo), Some(Action::None)) => {
                    map.remove(&combo);
                }
                (Some(combo), Some(action)) => {
                    map.insert(combo, action);
                }
                (None, _) => errors.push(format!("invalid key combination `{combo}`")),
                (_, None) => errors.push(format!("unknown action `{action}` for `{combo}`")),
            }
        }
        (map.into_iter().map(|(combo, action)| Binding { combo, action }).collect(), errors)
    }

    /// `config.toml` with `overlay`, a partial TOML document, layered on top.
    /// Tables are merged key by key; other values in the overlay replace the file's.
    pub fn with_overlay(paths: Option<&Paths>, overlay: &str) -> Result<Self, ConfigError> {
        let base = match paths.map(|p| std::fs::read_to_string(&p.config_file)) {
            Some(Ok(text)) => text,
            Some(Err(error)) if error.kind() != std::io::ErrorKind::NotFound => {
                let path = paths.map(|p| p.config_file.clone()).unwrap_or_default();
                return Err(ConfigError::Read { path, source: error });
            }
            _ => String::new(),
        };
        let parse = |text: &str, path: PathBuf| {
            text.parse::<toml::Table>().map_err(|source| ConfigError::Parse { path, source: Box::new(source) })
        };
        let file = paths.map(|p| p.config_file.clone()).unwrap_or_default();
        let mut merged = parse(&base, file.clone())?;
        merge_tables(&mut merged, parse(overlay, PathBuf::from("<preview>"))?);
        toml::Value::Table(merged)
            .try_into()
            .map_err(|source| ConfigError::Parse { path: PathBuf::from("<preview>"), source: Box::new(source) })
    }

    pub fn load(paths: &Paths) -> Result<Self, ConfigError> {
        match std::fs::read_to_string(&paths.config_file) {
            Ok(text) => Self::parse(&text)
                .map_err(|source| ConfigError::Parse { path: paths.config_file.clone(), source: Box::new(source) }),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(source) => Err(ConfigError::Read { path: paths.config_file.clone(), source }),
        }
    }

    /// Theme name selected for the current system appearance (`Some(true)` for dark).
    pub fn active_theme(&self, dark: Option<bool>) -> Option<&str> {
        match dark {
            Some(true) => self.theme_dark.as_deref().or(self.theme.as_deref()),
            Some(false) => self.theme_light.as_deref().or(self.theme.as_deref()),
            None => self.theme.as_deref(),
        }
    }

    /// Final colors: built-in defaults, then the theme, then `[colors]`.
    pub fn colors(&self, paths: Option<&Paths>) -> Result<Colors, ConfigError> {
        self.colors_for(self.theme.as_deref(), paths)
    }

    /// Final colors using `theme_name` in place of the top-level `theme`.
    pub fn colors_for(&self, theme_name: Option<&str>, paths: Option<&Paths>) -> Result<Colors, ConfigError> {
        let mut colors = Colors::default();
        if let Some(name) = theme_name {
            let file = paths.map(|p| p.themes_dir.join(format!("{name}.toml"))).filter(|p| p.exists());
            let (path, text) = match (file, builtin_theme(name)) {
                (Some(path), _) => {
                    let text = std::fs::read_to_string(&path)
                        .map_err(|source| ConfigError::Read { path: path.clone(), source })?;
                    (path, text)
                }
                (None, Some(text)) => (PathBuf::from(format!("<built-in theme {name}>")), text.to_owned()),
                (None, None) => return Err(ConfigError::ThemeNotFound(name.to_owned())),
            };
            let theme: ColorOverrides =
                toml::from_str(&text).map_err(|source| ConfigError::Parse { path, source: Box::new(source) })?;
            theme.apply(&mut colors);
        }
        self.colors.apply(&mut colors);
        colors.minimum_contrast = normalize_minimum_contrast(colors.minimum_contrast);
        Ok(colors)
    }

    /// Reads the shader files listed in `[shader] files`, in order.
    pub fn shader_sources(&self, paths: Option<&Paths>) -> Vec<Result<ShaderSource, ConfigError>> {
        self.shader_sources_for(&self.shader.files, paths)
    }

    /// Reads the given shader `files`, relative to `shaders/` or built-in, in order.
    pub fn shader_sources_for(
        &self,
        files: &[String],
        paths: Option<&Paths>,
    ) -> Vec<Result<ShaderSource, ConfigError>> {
        files
            .iter()
            .map(|file| {
                let path = PathBuf::from(file);
                let path = match paths {
                    Some(paths) if path.is_relative() => paths.shaders_dir.join(path),
                    _ => path,
                };
                let source = match std::fs::read_to_string(&path) {
                    Ok(source) => source,
                    Err(error) => match builtin_shader(file) {
                        Some(source) if error.kind() == std::io::ErrorKind::NotFound => source.to_owned(),
                        _ => return Err(ConfigError::Read { path, source: error }),
                    },
                };
                Ok(ShaderSource { name: file.clone(), path, source })
            })
            .collect()
    }
}

/// Names of the built-in themes followed by the themes in `themes/`, without duplicates.
pub fn theme_names(paths: Option<&Paths>) -> Vec<String> {
    let mut names: Vec<String> = BUILTIN_THEMES.iter().map(|(name, _)| (*name).to_owned()).collect();
    names.extend(files_with_extension(paths.map(|p| p.themes_dir.as_path()), "toml"));
    dedup_keep_order(names)
}

/// File names of the built-in shaders followed by the shaders in `shaders/`, without duplicates.
pub fn shader_names(paths: Option<&Paths>) -> Vec<String> {
    let mut names: Vec<String> = BUILTIN_SHADERS.iter().map(|(name, _)| (*name).to_owned()).collect();
    let files = files_with_extension(paths.map(|p| p.shaders_dir.as_path()), "wgsl");
    names.extend(files.into_iter().map(|stem| format!("{stem}.wgsl")));
    dedup_keep_order(names)
}

fn files_with_extension(dir: Option<&Path>, extension: &str) -> Vec<String> {
    let Some(entries) = dir.and_then(|dir| std::fs::read_dir(dir).ok()) else { return Vec::new() };
    let mut stems: Vec<String> = entries
        .filter_map(|entry| entry.ok().map(|e| e.path()))
        .filter(|path| path.extension().is_some_and(|e| e == extension))
        .filter_map(|path| path.file_stem().map(|s| s.to_string_lossy().into_owned()))
        .collect();
    stems.sort();
    stems
}

fn dedup_keep_order(names: Vec<String>) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    names.into_iter().filter(|name| seen.insert(name.clone())).collect()
}

/// Merges `overlay` into `base`: nested tables recursively, everything else replaced.
fn merge_tables(base: &mut toml::Table, overlay: toml::Table) {
    for (key, value) in overlay {
        match (base.get_mut(&key), value) {
            (Some(toml::Value::Table(existing)), toml::Value::Table(nested)) => merge_tables(existing, nested),
            (_, value) => {
                base.insert(key, value);
            }
        }
    }
}

#[derive(Debug, Clone)]
pub struct ShaderSource {
    pub name: String,
    pub path: PathBuf,
    pub source: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct FontConfig {
    /// Family name, or a generic family such as `monospace`.
    pub family: String,
    /// Size in points.
    pub size: f32,
    /// Families tried, in order, before system fallback.
    pub fallback: Vec<String>,
    /// OpenType features, for example `["ss01", "-calt"]`.
    pub features: Vec<String>,
    /// Programming ligatures. `false` disables `calt`, `liga` and `dlig`.
    pub ligatures: bool,
    /// Families for bold, italic and bold italic text. Default: `family`.
    pub bold_family: Option<String>,
    pub italic_family: Option<String>,
    pub bold_italic_family: Option<String>,
    /// Variable font axes, for example `{ wght = 450, wdth = 90 }`.
    pub variations: BTreeMap<String, f32>,
    pub hinting: Hinting,
    /// Extra outline weight, from 0 to 1, as a fraction of synthetic bold.
    #[serde(deserialize_with = "deserialize_thicken")]
    pub thicken: f32,
    /// Reorder rows with right-to-left text (Arabic, Hebrew) for display.
    pub bidi: bool,
    /// Display width (`1` or `2`) for East Asian ambiguous-width characters (matches tmux `ambiguous-width`).
    #[serde(deserialize_with = "deserialize_ambiguous_width")]
    pub ambiguous_width: u8,
    /// Multiplier for cell width (0.5 to 2.0). `1.0` uses the font's natural advance.
    #[serde(deserialize_with = "deserialize_cell_width")]
    pub adjust_cell_width: f32,
    /// Multiplier for cell height (0.5 to 3.0). `1.0` uses the font's natural line height.
    #[serde(deserialize_with = "deserialize_cell_height")]
    pub adjust_cell_height: f32,
}

fn deserialize_ambiguous_width<'de, D: Deserializer<'de>>(deserializer: D) -> Result<u8, D::Error> {
    let value = u8::deserialize(deserializer)?;
    if value != 1 && value != 2 {
        return Err(serde::de::Error::custom("font.ambiguous_width must be 1 or 2"));
    }
    Ok(value)
}

fn deserialize_cell_width<'de, D: Deserializer<'de>>(deserializer: D) -> Result<f32, D::Error> {
    let value = f64::deserialize(deserializer)?;
    if !value.is_finite() || !(0.5..=2.0).contains(&value) {
        return Err(serde::de::Error::custom("font.adjust_cell_width must be a finite number between 0.5 and 2.0"));
    }
    Ok(value as f32)
}

fn deserialize_cell_height<'de, D: Deserializer<'de>>(deserializer: D) -> Result<f32, D::Error> {
    let value = f64::deserialize(deserializer)?;
    if !value.is_finite() || !(0.5..=3.0).contains(&value) {
        return Err(serde::de::Error::custom("font.adjust_cell_height must be a finite number between 0.5 and 3.0"));
    }
    Ok(value as f32)
}

fn deserialize_thicken<'de, D: Deserializer<'de>>(deserializer: D) -> Result<f32, D::Error> {
    let value = f64::deserialize(deserializer)?;
    if !value.is_finite() || !(0.0..=1.0).contains(&value) {
        return Err(serde::de::Error::custom("font.thicken must be a finite number between 0 and 1"));
    }
    let value = value as f32;
    Ok(if value == 0.0 { 0.0 } else { value })
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Hinting {
    /// Hint on low density displays (scale below 1.5), not on high density ones.
    #[default]
    Auto,
    On,
    Off,
}

impl Default for FontConfig {
    fn default() -> Self {
        Self {
            family: "monospace".into(),
            size: 12.0,
            fallback: Vec::new(),
            features: Vec::new(),
            ligatures: true,
            bold_family: None,
            italic_family: None,
            bold_italic_family: None,
            variations: BTreeMap::new(),
            hinting: Hinting::Auto,
            thicken: 0.0,
            bidi: true,
            ambiguous_width: 1,
            adjust_cell_width: 1.0,
            adjust_cell_height: 1.0,
        }
    }
}

impl FontConfig {
    /// Features to pass to the shaper.
    pub fn shaping_features(&self) -> Vec<String> {
        let mut features = self.features.clone();
        if !self.ligatures {
            features.extend(["-calt", "-liga", "-dlig"].map(String::from));
        }
        features
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct WindowConfig {
    pub title: String,
    /// Horizontal padding in logical pixels.
    pub padding_x: u16,
    /// Vertical padding in logical pixels.
    pub padding_y: u16,
    /// Center the cell grid so remainder pixels split evenly across opposite edges.
    pub center_grid: bool,
    /// Background opacity from 0.0 to 1.0.
    pub opacity: f32,
    /// Background opacity while unfocused (0.0 to 1.0). Defaults to `1.0`.
    pub unfocused_opacity: f32,
    /// Subtle content dimming while unfocused (0.0 to 0.8), blended toward background.
    pub unfocused_dim: f32,
    /// Blur what is behind a translucent window on macOS (NSVisualEffectView) and
    /// supporting Wayland compositors such as KDE Plasma.
    pub blur: bool,
    /// macOS `NSVisualEffectView` blur material used when `blur = true`.
    pub blur_material: BlurMaterial,
    pub decorations: bool,
    /// Wait for the display's refresh when presenting a frame. Off by default:
    /// tron paces frames itself, so presenting never blocks on the display.
    pub vsync: bool,
    pub columns: u16,
    pub rows: u16,
    /// Close the window when the shell exits.
    pub close_on_exit: bool,
    /// macOS: Option keys that act as Alt. The others type special characters.
    pub option_as_alt: OptionAsAlt,
    /// Draw the progress programs report (`OSC 9 ; 4`) as a glowing bar at the top edge.
    pub progress_bar: bool,
    /// Show a `SECURE INPUT` badge while a program turns off echo for a password prompt.
    pub secure_input_indicator: bool,
    /// Path to a PNG or JPEG background image drawn behind terminal cells.
    pub background_image: Option<String>,
    /// Opacity of the background image from 0.0 to 1.0.
    pub background_image_opacity: f32,
    /// How the background image fills the window.
    pub background_image_fit: BackgroundImageFit,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum BlurMaterial {
    #[default]
    FullscreenUi,
    HudWindow,
    Menu,
    Popover,
    Sidebar,
    Selection,
    Titlebar,
    HeaderView,
    Tooltip,
    UnderWindowBackground,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BackgroundImageFit {
    #[default]
    Cover,
    Contain,
    Stretch,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum OptionAsAlt {
    #[default]
    None,
    Left,
    Right,
    Both,
}

impl Default for WindowConfig {
    fn default() -> Self {
        Self {
            title: "tron".into(),
            padding_x: 10,
            padding_y: 8,
            center_grid: true,
            opacity: 1.0,
            unfocused_opacity: 1.0,
            unfocused_dim: 0.0,
            blur: false,
            blur_material: BlurMaterial::FullscreenUi,
            decorations: true,
            vsync: false,
            columns: 100,
            rows: 30,
            close_on_exit: true,
            option_as_alt: OptionAsAlt::None,
            progress_bar: true,
            secure_input_indicator: true,
            background_image: None,
            background_image_opacity: 0.35,
            background_image_fit: BackgroundImageFit::Cover,
        }
    }
}

#[cfg(not(target_os = "macos"))]
const DEFAULT_BINDINGS: &[(&str, &str)] = &[
    ("ctrl+shift+c", "copy"),
    ("ctrl+shift+v", "paste"),
    ("shift+insert", "paste_selection"),
    ("ctrl+equal", "increase_font_size"),
    ("ctrl+plus", "increase_font_size"),
    ("ctrl+minus", "decrease_font_size"),
    ("ctrl+0", "reset_font_size"),
    ("shift+page_up", "scroll_page_up"),
    ("shift+page_down", "scroll_page_down"),
    ("shift+home", "scroll_to_top"),
    ("shift+end", "scroll_to_bottom"),
    ("ctrl+shift+f", "search"),
    ("ctrl+shift+o", "link_hints"),
    ("ctrl+shift+p", "command_palette"),
    ("ctrl+shift+z", "scroll_to_previous_prompt"),
    ("ctrl+shift+x", "scroll_to_next_prompt"),
    ("ctrl+shift+g", "select_command_output"),
    ("ctrl+shift+n", "new_window"),
    ("ctrl+shift+i", "inspector"),
    ("ctrl+shift+comma", "reload_config"),
    // Ctrl+U: shells, readline and tmux delete the line before the cursor.
    ("ctrl+shift+backspace", "text:\u{15}"),
    // Home and End: to the beginning and end of the line being edited.
    ("ctrl+shift+left", "key:home"),
    ("ctrl+shift+right", "key:end"),
];

/// The Command key shortcuts of other macOS terminals.
#[cfg(target_os = "macos")]
const DEFAULT_BINDINGS: &[(&str, &str)] = &[
    ("super+c", "copy"),
    ("super+v", "paste"),
    ("shift+insert", "paste_selection"),
    ("super+equal", "increase_font_size"),
    ("super+plus", "increase_font_size"),
    ("super+minus", "decrease_font_size"),
    ("super+0", "reset_font_size"),
    ("shift+page_up", "scroll_page_up"),
    ("shift+page_down", "scroll_page_down"),
    ("super+page_up", "scroll_page_up"),
    ("super+page_down", "scroll_page_down"),
    ("super+home", "scroll_to_top"),
    ("super+end", "scroll_to_bottom"),
    ("super+k", "clear_scrollback"),
    ("super+f", "search"),
    ("super+shift+o", "link_hints"),
    ("super+shift+p", "command_palette"),
    ("super+up", "scroll_to_previous_prompt"),
    ("super+down", "scroll_to_next_prompt"),
    ("super+shift+up", "select_command_output"),
    ("super+n", "new_window"),
    ("super+alt+i", "inspector"),
    ("super+comma", "reload_config"),
    // Ctrl+U: shells, readline and tmux delete the line before the cursor.
    ("super+backspace", "text:\u{15}"),
    // Home and End: to the beginning and end of the line being edited.
    ("super+left", "key:home"),
    ("super+right", "key:end"),
];

#[cfg(not(target_os = "macos"))]
const OPEN_COMMAND: &str = "xdg-open";
#[cfg(target_os = "macos")]
const OPEN_COMMAND: &str = "open";

#[cfg(not(target_os = "macos"))]
const NOTIFY_COMMAND: &str = "notify-send";
#[cfg(target_os = "macos")]
const NOTIFY_COMMAND: &str = "osascript";

/// A key with modifiers.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct KeyCombo {
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
    pub super_key: bool,
    pub key: BindKey,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum BindKey {
    /// A character key, lowercase.
    Char(char),
    /// A named key: `enter`, `page_up`, `f5`, ...
    Named(String),
}

impl KeyCombo {
    pub fn parse(text: &str) -> Option<Self> {
        let mut combo = Self { ctrl: false, shift: false, alt: false, super_key: false, key: BindKey::Char(' ') };
        let lower = text.trim().to_ascii_lowercase();
        // A trailing `+` is the plus key itself ("ctrl++").
        let (mods, key) = match lower.strip_suffix("++") {
            Some(mods) => (mods, "+"),
            None => lower.rsplit_once('+').unwrap_or(("", lower.as_str())),
        };
        for modifier in mods.split('+').filter(|m| !m.is_empty()) {
            match modifier {
                "ctrl" | "control" => combo.ctrl = true,
                "shift" => combo.shift = true,
                "alt" | "option" => combo.alt = true,
                "super" | "cmd" | "meta" | "logo" => combo.super_key = true,
                _ => return None,
            }
        }
        combo.key = BindKey::parse(key)?;
        Some(combo)
    }
}

impl BindKey {
    pub fn parse(name: &str) -> Option<Self> {
        let mut chars = name.chars();
        if let (Some(c), None) = (chars.next(), chars.next()) {
            return Some(Self::Char(c.to_ascii_lowercase()));
        }
        let char_alias = match name {
            "plus" => Some('+'),
            "minus" => Some('-'),
            "equal" | "equals" => Some('='),
            "comma" => Some(','),
            "period" | "dot" => Some('.'),
            "slash" => Some('/'),
            "backslash" => Some('\\'),
            "space" => Some(' '),
            _ => None,
        };
        if let Some(c) = char_alias {
            return Some(Self::Char(c));
        }
        let named = match name {
            "return" => "enter",
            "esc" => "escape",
            "pageup" | "pgup" => "page_up",
            "pagedown" | "pgdn" => "page_down",
            "del" => "delete",
            "ins" => "insert",
            "arrowup" => "up",
            "arrowdown" => "down",
            "arrowleft" => "left",
            "arrowright" => "right",
            other => other,
        };
        let known =
            matches!(
                named,
                "enter"
                    | "tab"
                    | "backspace"
                    | "escape"
                    | "insert"
                    | "delete"
                    | "home"
                    | "end"
                    | "page_up"
                    | "page_down"
                    | "up"
                    | "down"
                    | "left"
                    | "right"
            ) || named.strip_prefix('f').and_then(|n| n.parse::<u8>().ok()).is_some_and(|n| (1..=35).contains(&n));
        known.then(|| Self::Named(named.to_owned()))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    Copy,
    Paste,
    PasteSelection,
    IncreaseFontSize,
    DecreaseFontSize,
    ResetFontSize,
    ScrollLineUp,
    ScrollLineDown,
    ScrollPageUp,
    ScrollPageDown,
    ScrollToTop,
    ScrollToBottom,
    ClearScrollback,
    /// Scrolls so the previous shell prompt is at the top (needs OSC 133 marks).
    ScrollToPreviousPrompt,
    ScrollToNextPrompt,
    /// Selects the output of the last command, or of the command at the top of the scrolled view.
    SelectCommandOutput,
    /// Copies that output to the clipboard.
    CopyCommandOutput,
    Search,
    /// Opens the command palette, which lists every command to type and run.
    CommandPalette,
    LinkHints,
    NewWindow,
    ReloadConfig,
    /// Opens the inspector window, or closes it when it is open.
    Inspector,
    /// Sends text to the application, written as `text:...`.
    SendText(String),
    /// Sends a key without modifiers to the application, written as `key:home`.
    SendKey(BindKey),
    /// Removes a default binding.
    None,
}

impl Action {
    pub fn parse(text: &str) -> Option<Self> {
        if let Some(rest) = text.strip_prefix("text:") {
            return Some(Self::SendText(rest.to_owned()));
        }
        if let Some(rest) = text.strip_prefix("key:") {
            return BindKey::parse(&rest.to_ascii_lowercase()).map(Self::SendKey);
        }
        Some(match text {
            "copy" => Self::Copy,
            "paste" => Self::Paste,
            "paste_selection" => Self::PasteSelection,
            "increase_font_size" => Self::IncreaseFontSize,
            "decrease_font_size" => Self::DecreaseFontSize,
            "reset_font_size" => Self::ResetFontSize,
            "scroll_line_up" => Self::ScrollLineUp,
            "scroll_line_down" => Self::ScrollLineDown,
            "scroll_page_up" => Self::ScrollPageUp,
            "scroll_page_down" => Self::ScrollPageDown,
            "scroll_to_top" => Self::ScrollToTop,
            "scroll_to_bottom" => Self::ScrollToBottom,
            "clear_scrollback" => Self::ClearScrollback,
            "scroll_to_previous_prompt" => Self::ScrollToPreviousPrompt,
            "scroll_to_next_prompt" => Self::ScrollToNextPrompt,
            "select_command_output" => Self::SelectCommandOutput,
            "copy_command_output" => Self::CopyCommandOutput,
            "search" => Self::Search,
            "link_hints" => Self::LinkHints,
            "command_palette" => Self::CommandPalette,
            "new_window" => Self::NewWindow,
            "reload_config" => Self::ReloadConfig,
            "inspector" => Self::Inspector,
            "none" => Self::None,
            _ => return None,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Binding {
    pub combo: KeyCombo,
    pub action: Action,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Bell {
    None,
    /// Flash the window.
    Visual,
    /// Ask the compositor for attention when the window is not focused.
    #[default]
    Attention,
    Both,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct BellConfig {
    pub mode: Bell,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct LinkConfig {
    /// Program that opens links clicked with Ctrl (Command on macOS).
    pub open_command: String,
    /// Editor command that opens `path:line[:col]` file links, for example
    /// `"code"`, `"zed"`, `"nvim"` or `"code --goto {path}:{line}:{col}"`.
    /// Default: `$VISUAL`, then `$EDITOR`, else `open_command` with the file path.
    pub editor: Option<String>,
}

impl Default for LinkConfig {
    fn default() -> Self {
        Self { open_command: OPEN_COMMAND.into(), editor: None }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum NotifyMode {
    Never,
    /// Show notifications only while the window does not have focus.
    #[default]
    Unfocused,
    Always,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct NotificationConfig {
    /// When desktop notifications from applications (OSC 9, 99, 777) are shown.
    /// Applications using OSC 99 may ask for a stricter condition.
    pub mode: NotifyMode,
    /// Program run as `command --app-name tron -- title body`. `osascript`
    /// shows a macOS notification instead.
    pub command: String,
}

impl Default for NotificationConfig {
    fn default() -> Self {
        Self { mode: NotifyMode::Unfocused, command: NOTIFY_COMMAND.into() }
    }
}

/// `[updates]`: telling when a newer tron is released.
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct UpdatesConfig {
    /// Look for a newer release on GitHub, at most once a day.
    pub check: bool,
}

impl Default for UpdatesConfig {
    fn default() -> Self {
        Self { check: true }
    }
}

/// Coding agent harnesses tron recognizes, by command name, with their brand colors.
pub const KNOWN_HARNESSES: &[(&str, [u8; 3])] = &[
    // Claude Code: Anthropic's Claude orange.
    ("claude", [0xD9, 0x77, 0x57]),
    // OpenAI Codex: the white Codex mark.
    ("codex", [0xFA, 0xFA, 0xFA]),
    // opencode: the primary color of its interface.
    ("opencode", [0xFA, 0xB2, 0x83]),
    // pi: the coral of its logo.
    ("pi", [0xF0, 0x90, 0x82]),
    // Gemini CLI: Gemini blue.
    ("gemini", [0x47, 0x96, 0xE3]),
    // Antigravity CLI: Antigravity blue.
    ("agy", [0x53, 0x7F, 0xC4]),
    // Amp: its orange.
    ("amp", [0xF6, 0x83, 0x3B]),
    // Crush: Charm's purple.
    ("crush", [0x6B, 0x50, 0xFF]),
    // Qwen Code: Qwen purple.
    ("qwen", [0x61, 0x5C, 0xED]),
    // Cursor's agent: Cursor's white.
    ("cursor-agent", [0xF5, 0xF5, 0xF5]),
];

/// `[harness]`: effects while a coding agent harness, such as Claude Code or
/// Codex, runs in the window.
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct HarnessConfig {
    /// Show the glowing line at the top edge when a harness starts.
    pub line: bool,
    /// Fade in new text the harness writes. Off by default.
    pub fade_in: bool,
    /// How long new text the harness writes takes to fade in, in milliseconds.
    /// Used when `fade_in` is true; 0 shows it at once.
    pub fade_in_ms: u64,
    /// Send desktop notifications for harness exits, turns, bells, and progress completion.
    pub notify: bool,
    /// Notify when a harness turn goes idle after working output.
    pub idle_notify: bool,
    /// Quiet seconds required before an idle turn notification fires (minimum 1).
    pub idle_seconds: u64,
    /// Optional per-harness notification override (`claude = false`).
    pub notify_on: BTreeMap<String, bool>,
    /// Line colors by command name. Adds harnesses and overrides the brand colors.
    pub colors: BTreeMap<String, Rgb>,
    /// Theme override by command name, applied while that harness runs.
    pub themes: BTreeMap<String, String>,
    /// Shader chain override by command name, applied while that harness runs.
    pub shaders: BTreeMap<String, Vec<String>>,
}

impl Default for HarnessConfig {
    fn default() -> Self {
        Self {
            line: true,
            fade_in: false,
            fade_in_ms: 150,
            notify: true,
            idle_notify: true,
            idle_seconds: 4,
            notify_on: BTreeMap::new(),
            colors: BTreeMap::new(),
            themes: BTreeMap::new(),
            shaders: BTreeMap::new(),
        }
    }
}

impl HarnessConfig {
    /// All known harness command names followed by any custom names configured
    /// under `[harness.colors]`, `[harness.themes]`, or `[harness.shaders]`.
    pub fn names(&self) -> Vec<String> {
        let mut names: Vec<String> = KNOWN_HARNESSES.iter().map(|(name, _)| (*name).to_owned()).collect();
        for name in self.colors.keys().chain(self.themes.keys()).chain(self.shaders.keys()) {
            if !names.contains(name) {
                names.push(name.clone());
            }
        }
        names
    }

    /// Brand or overridden color for `name`.
    pub fn color(&self, name: &str) -> Option<[u8; 3]> {
        self.colors
            .get(name)
            .map(|color| color.to_array())
            .or_else(|| KNOWN_HARNESSES.iter().find(|(known, _)| *known == name).map(|(_, color)| *color))
    }

    /// Whether notifications are enabled for harness `name`.
    pub fn should_notify(&self, name: &str) -> bool {
        self.notify && self.notify_on.get(name).copied().unwrap_or(true)
    }

    /// Idle quiet window before a finished harness turn notifies.
    pub fn idle_timeout(&self) -> std::time::Duration {
        std::time::Duration::from_secs(self.idle_seconds.max(1))
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Blinking {
    /// Blink when the application asks for a blinking cursor.
    #[default]
    App,
    Always,
    Never,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CursorShape {
    #[default]
    Block,
    Beam,
    Underline,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CursorConfig {
    pub shape: CursorShape,
    pub blinking: Blinking,
    /// Time the cursor stays on and off while blinking.
    pub blink_interval_ms: u64,
    /// Glide the cursor smoothly between cells.
    pub smooth: bool,
    /// Duration of smooth cursor glides in milliseconds. `0` snaps immediately.
    pub smooth_ms: u64,
    /// Fade the cursor smoothly while blinking instead of snapping on and off.
    pub fade_blink: bool,
    /// Override beam cursor width in logical pixels (minimum 1). Unset uses font stroke width.
    pub beam_width: Option<u16>,
    /// Override underline cursor height in logical pixels (minimum 1). Unset uses twice font stroke width.
    pub underline_height: Option<u16>,
}

impl Default for CursorConfig {
    fn default() -> Self {
        Self {
            shape: CursorShape::Block,
            blinking: Blinking::App,
            blink_interval_ms: 530,
            smooth: true,
            smooth_ms: 70,
            fade_blink: true,
            beam_width: None,
            underline_height: None,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ScrollbackConfig {
    pub lines: usize,
    /// Lines scrolled per mouse wheel step.
    pub multiplier: f32,
    /// Scroll by pixels instead of whole lines, easing the viewport to where the
    /// input asked for. Off by default.
    pub smooth: bool,
    /// How long the viewport takes to settle after a smooth scroll, in milliseconds.
    /// 0 follows the input without easing.
    pub smooth_ms: u64,
    /// Fade text out at the top and bottom edges where history continues past
    /// them. Never on the alternate screen, where full screen programs draw. On by default.
    pub fade_edges: bool,
    /// Draw a subtle colored mark in the left margin for OSC 133 command exit codes.
    pub exit_marks: bool,
    /// Draw a faint horizontal divider above each OSC 133 prompt line after command output. Off by default.
    pub command_dividers: bool,
    /// Tint the OSC 133 command block containing the active selection.
    pub command_highlight: bool,
}

impl Default for ScrollbackConfig {
    fn default() -> Self {
        Self {
            lines: 10_000,
            multiplier: 3.0,
            smooth: false,
            smooth_ms: 80,
            fade_edges: true,
            exit_marks: true,
            command_dividers: false,
            command_highlight: true,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ShellConfig {
    /// Defaults to `$SHELL`.
    pub program: Option<String>,
    pub args: Vec<String>,
    /// Value of `TERM`. `xterm-tron` uses the bundled terminfo entry.
    pub term: String,
    pub env: BTreeMap<String, String>,
}

impl Default for ShellConfig {
    fn default() -> Self {
        Self { program: None, args: Vec::new(), term: "xterm-tron".into(), env: BTreeMap::new() }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SelectionConfig {
    /// Characters that end a word on double click, besides whitespace.
    pub word_separators: String,
    /// Copy selections to the primary selection when released.
    pub copy_on_select: bool,
}

impl Default for SelectionConfig {
    fn default() -> Self {
        Self { word_separators: ",│`|:\"'()[]{}<>".into(), copy_on_select: true }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Osc52 {
    Disabled,
    /// Applications may set the clipboard.
    #[default]
    Copy,
    /// Applications may also read the clipboard.
    CopyPaste,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ClipboardConfig {
    pub osc52: Osc52,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Animation {
    /// Animate when a shader reads `tron.time` or `tron.frame`.
    #[default]
    Auto,
    Always,
    Never,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ShaderConfig {
    /// WGSL files, relative to `shaders/` or absolute. Applied in order.
    pub files: Vec<String>,
    pub animation: Animation,
    /// Frames per second of continuous animations, 0 (the default) for the
    /// display's refresh rate. A cap also slows animations further without focus.
    pub fps: u32,
    /// Seconds without typing, mouse input or output after which continuous
    /// animations pause, 0 (the default) to never pause them.
    pub pause_after: u32,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ImageConfig {
    /// Memory limit for decoded images, in MiB.
    pub memory_limit: u32,
    /// Allow applications to send images as file paths.
    pub file_transfer: bool,
}

impl Default for ImageConfig {
    fn default() -> Self {
        Self { memory_limit: 1024, file_transfer: true }
    }
}

/// A color written as `"#rrggbb"`.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Rgb {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

impl Rgb {
    pub const fn new(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b }
    }

    const fn hex(value: u32) -> Self {
        Self::new((value >> 16) as u8, (value >> 8) as u8, value as u8)
    }

    pub fn parse(text: &str) -> Option<Self> {
        let hex = text.strip_prefix('#').unwrap_or(text);
        if hex.len() != 6 {
            return None;
        }
        u32::from_str_radix(hex, 16).ok().map(Self::hex)
    }

    pub const fn to_array(self) -> [u8; 3] {
        [self.r, self.g, self.b]
    }
}

impl fmt::Debug for Rgb {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "#{:02x}{:02x}{:02x}", self.r, self.g, self.b)
    }
}

impl<'de> Deserialize<'de> for Rgb {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        Self::parse(&text).ok_or_else(|| serde::de::Error::custom(format!("invalid color `{text}`, expected #rrggbb")))
    }
}

/// Resolved colors.
#[derive(Debug, Clone, PartialEq)]
pub struct Colors {
    pub foreground: Rgb,
    pub background: Rgb,
    pub cursor: Rgb,
    /// Text color under a block cursor. Defaults to the background.
    pub cursor_text: Option<Rgb>,
    pub selection_background: Rgb,
    /// Text color inside selections. Defaults to the cell's own color.
    pub selection_foreground: Option<Rgb>,
    /// ANSI colors 0-7.
    pub normal: [Rgb; 8],
    /// ANSI colors 8-15.
    pub bright: [Rgb; 8],
    /// Draw bold text in colors 0-7 with the matching bright color.
    pub bold_is_bright: bool,
    /// Minimum WCAG contrast ratio between foreground and background (1.0 disables, up to 21.0).
    pub minimum_contrast: f32,
}

impl Default for Colors {
    /// The built-in "tron" theme.
    fn default() -> Self {
        Self {
            foreground: Rgb::hex(0xc7d5e0),
            background: Rgb::hex(0x0a0e14),
            cursor: Rgb::hex(0x4fd6ff),
            cursor_text: None,
            selection_background: Rgb::hex(0x1f4a6b),
            selection_foreground: None,
            normal: [
                Rgb::hex(0x1b2230),
                Rgb::hex(0xff5c75),
                Rgb::hex(0x5ce6a6),
                Rgb::hex(0xffc86b),
                Rgb::hex(0x4f9dff),
                Rgb::hex(0xc38bff),
                Rgb::hex(0x4fd6ff),
                Rgb::hex(0xc7d5e0),
            ],
            bright: [
                Rgb::hex(0x4a5568),
                Rgb::hex(0xff8095),
                Rgb::hex(0x86f0bf),
                Rgb::hex(0xffd99a),
                Rgb::hex(0x7fb8ff),
                Rgb::hex(0xd6adff),
                Rgb::hex(0x8ae6ff),
                Rgb::hex(0xeef4f8),
            ],
            bold_is_bright: false,
            minimum_contrast: 1.0,
        }
    }
}

fn normalize_minimum_contrast(value: f32) -> f32 {
    if !value.is_finite() || value <= 1.0 { 1.0 } else { value.min(21.0) }
}

impl Colors {
    /// The 16 ANSI colors as byte triples.
    pub fn ansi(&self) -> [[u8; 3]; 16] {
        let mut ansi = [[0u8; 3]; 16];
        for i in 0..8 {
            ansi[i] = self.normal[i].to_array();
            ansi[i + 8] = self.bright[i].to_array();
        }
        ansi
    }
}

/// Color settings where every field is optional. Used for themes and `[colors]`.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ColorOverrides {
    pub foreground: Option<Rgb>,
    pub background: Option<Rgb>,
    pub cursor: Option<Rgb>,
    pub cursor_text: Option<Rgb>,
    pub selection_background: Option<Rgb>,
    pub selection_foreground: Option<Rgb>,
    pub normal: Option<[Rgb; 8]>,
    pub bright: Option<[Rgb; 8]>,
    pub bold_is_bright: Option<bool>,
    pub minimum_contrast: Option<f32>,
}

impl ColorOverrides {
    pub fn apply(&self, colors: &mut Colors) {
        macro_rules! set {
            ($($field:ident),*) => { $( if let Some(value) = self.$field { colors.$field = value; } )* };
        }
        set!(foreground, background, cursor, selection_background, normal, bright, bold_is_bright, minimum_contrast);
        if self.cursor_text.is_some() {
            colors.cursor_text = self.cursor_text;
        }
        if self.selection_foreground.is_some() {
            colors.selection_foreground = self.selection_foreground;
        }
    }
}

/// Watches the config directory and calls back on changes.
pub struct Watcher {
    _watcher: notify::RecommendedWatcher,
}

impl Watcher {
    /// Creates the config directory if needed and starts watching it.
    pub fn new(paths: &Paths, on_change: impl Fn() + Send + 'static) -> Result<Self, notify::Error> {
        std::fs::create_dir_all(&paths.config_dir).map_err(notify::Error::io)?;
        let mut watcher = notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
            if let Ok(event) = event
                && (event.kind.is_modify() || event.kind.is_create() || event.kind.is_remove())
            {
                on_change();
            }
        })?;
        notify::Watcher::watch(&mut watcher, &paths.config_dir, notify::RecursiveMode::Recursive)?;
        Ok(Self { _watcher: watcher })
    }
}

/// Resolves a path relative to the config directory, for display.
pub fn display_path(path: &Path) -> String {
    match std::env::var_os("HOME").map(PathBuf::from) {
        Some(home) if path.starts_with(&home) => format!("~/{}", path.strip_prefix(&home).unwrap_or(path).display()),
        _ => path.display().to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_paths(name: &str) -> Paths {
        let dir = std::env::temp_dir().join(format!("tron-config-test-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("themes")).unwrap();
        std::fs::create_dir_all(dir.join("shaders")).unwrap();
        Paths::with_dirs(dir.clone(), dir.join("data"))
    }

    #[test]
    fn the_inspector_has_a_default_binding() {
        let bindings = Config::default().bindings().0;
        let binding = bindings.iter().find(|binding| binding.action == Action::Inspector);
        let combo = &binding.expect("the inspector is bound by default").combo;
        let expected = match cfg!(target_os = "macos") {
            true => KeyCombo::parse("super+alt+i"),
            false => KeyCombo::parse("ctrl+shift+i"),
        };
        assert_eq!(Some(combo), expected.as_ref());
    }

    #[test]
    fn empty_config_is_default() {
        let config = Config::parse("").unwrap();
        assert_eq!(config.font.family, "monospace");
        assert!(config.font.ligatures && config.font.bidi);
        assert_eq!(config.notifications.mode, NotifyMode::Unfocused);
        assert_eq!(config.links.editor, None);
        let with_editor = Config::parse("[links]\neditor = \"code --goto {path}:{line}:{col}\"").unwrap();
        assert_eq!(with_editor.links.editor.as_deref(), Some("code --goto {path}:{line}:{col}"));
    }

    #[test]
    fn font_thickening_defaults_to_zero() {
        assert_eq!(FontConfig::default().thicken, 0.0);
        assert_eq!(Config::parse("").unwrap().font.thicken, 0.0);
        assert_eq!(Config::parse("[font]\nsize = 16.0").unwrap().font.thicken, 0.0);
    }

    #[test]
    fn font_thickening_accepts_the_supported_range() {
        for value in ["0", "0.0", "-0.0", "0.25", "1", "1.0"] {
            let config = Config::parse(&format!("[font]\nthicken = {value}")).unwrap();
            assert_eq!(config.font.thicken, value.parse::<f32>().unwrap());
            assert!(!config.font.thicken.is_sign_negative(), "normalized {value}");
        }
        let paths = temp_paths("thicken-overlay");
        std::fs::write(&paths.config_file, "[font]\nthicken = 1\n").unwrap();
        let merged = Config::with_overlay(Some(&paths), "theme = \"nord\"\n").unwrap();
        assert_eq!(merged.font.thicken, 1.0);
        let _ = std::fs::remove_dir_all(&paths.config_dir);
    }

    #[test]
    fn font_thickening_rejects_invalid_values() {
        for value in ["-0.1", "1.1", "1.00000001", "nan", "inf", "-inf", "true", "\"0.25\""] {
            assert!(Config::parse(&format!("[font]\nthicken = {value}")).is_err(), "accepted {value}");
        }
    }

    #[test]
    fn partial_config() {
        let config = Config::parse(
            r##"
            [font]
            size = 14.5
            ligatures = false

            [colors]
            background = "#101010"
            "##,
        )
        .unwrap();
        assert_eq!(config.font.size, 14.5);
        assert_eq!(config.font.shaping_features(), ["-calt", "-liga", "-dlig"]);
        let colors = config.colors(None).unwrap();
        assert_eq!(colors.background, Rgb::new(16, 16, 16));
        assert_eq!(colors.foreground, Colors::default().foreground);
    }

    #[test]
    fn rejects_unknown_keys_and_bad_colors() {
        assert!(Config::parse("[font]\nfamliy = \"x\"").is_err());
        assert!(Config::parse("[colors]\nbackground = \"red\"").is_err());
    }

    #[test]
    fn keybindings_merge_with_defaults() {
        #[cfg(not(target_os = "macos"))]
        let (copy, paste, previous_prompt, delete_line, line_start) =
            ("ctrl+shift+c", "ctrl+shift+v", "ctrl+shift+z", "ctrl+shift+backspace", "ctrl+shift+left");
        #[cfg(target_os = "macos")]
        let (copy, paste, previous_prompt, delete_line, line_start) =
            ("super+c", "super+v", "super+up", "super+backspace", "super+left");
        let config = Config::parse(&format!(
            r#"
            [keybindings]
            "{copy}" = "none"
            "alt+enter" = "new_window"
            "ctrl++" = "increase_font_size"
            "super+k" = "text:\u0015"
            "ctrl+bogus" = "copy"
            "alt+h" = "key:nope"
            "#,
        ))
        .unwrap();
        let (bindings, errors) = config.bindings();
        let find = |combo: &str| {
            let combo = KeyCombo::parse(combo).unwrap();
            bindings.iter().find(|b| b.combo == combo).map(|b| b.action.clone())
        };
        assert_eq!(find(copy), None);
        assert_eq!(find(paste), Some(Action::Paste));
        assert_eq!(find("Alt+Return"), Some(Action::NewWindow));
        assert_eq!(find("ctrl+plus"), Some(Action::IncreaseFontSize));
        assert_eq!(find("super+k"), Some(Action::SendText("\u{15}".into())));
        assert_eq!(find(previous_prompt), Some(Action::ScrollToPreviousPrompt));
        assert_eq!(find(delete_line), Some(Action::SendText("\u{15}".into())));
        assert_eq!(find(line_start), Some(Action::SendKey(BindKey::Named("home".into()))));
        assert_eq!(errors.len(), 2);
    }

    #[test]
    fn overlay_merges_over_the_file_and_builtins_resolve() {
        let paths = temp_paths("overlay");
        std::fs::write(&paths.config_file, "# my config\n[font]\nsize = 15.0\nfamily = \"Iosevka\"\n").unwrap();
        std::fs::write(paths.themes_dir.join("mine.toml"), "background = \"#123456\"").unwrap();
        let config = Config::with_overlay(
            Some(&paths),
            "theme = \"nord\"\n[font]\nsize = 18.0\n[shader]\nfiles = [\"crt.wgsl\"]",
        )
        .unwrap();
        assert_eq!((config.font.size, config.font.family.as_str()), (18.0, "Iosevka"));
        assert_eq!(config.colors(Some(&paths)).unwrap().background, Rgb::new(0x2e, 0x34, 0x40));
        assert!(config.shader_sources(Some(&paths))[0].as_ref().unwrap().source.contains("fn shade"));
        assert!(Config::with_overlay(Some(&paths), "[font]\nsize = \"big\"").is_err());
        let themes = theme_names(Some(&paths));
        assert_eq!(themes.first().map(String::as_str), Some("tron"));
        assert!(themes.iter().any(|t| t == "mine") && themes.iter().any(|t| t == "dracula"));
        assert_eq!(shader_names(None).len(), BUILTIN_SHADERS.len());
        for (name, _) in BUILTIN_THEMES {
            let config = Config { theme: Some((*name).to_owned()), ..Config::default() };
            assert!(config.colors(None).is_ok(), "built-in theme {name}");
        }
        let _ = std::fs::remove_dir_all(&paths.config_dir);
    }

    #[test]
    fn theme_then_overrides_and_shaders() {
        let paths = temp_paths("theme");
        std::fs::write(paths.themes_dir.join("paper.toml"), "background = \"#ffffff\"\nforeground = \"#000000\"")
            .unwrap();
        std::fs::write(paths.shaders_dir.join("crt.wgsl"), "fn shade() {}").unwrap();
        std::fs::write(
            &paths.config_file,
            "theme = \"paper\"\n[colors]\nforeground = \"#333333\"\n[shader]\nfiles = [\"crt.wgsl\"]",
        )
        .unwrap();
        let config = Config::load(&paths).unwrap();
        let colors = config.colors(Some(&paths)).unwrap();
        assert_eq!(colors.background, Rgb::new(255, 255, 255));
        assert_eq!(colors.foreground, Rgb::new(51, 51, 51));
        let shaders = config.shader_sources(Some(&paths));
        assert_eq!(shaders[0].as_ref().unwrap().source, "fn shade() {}");
        assert!(matches!(
            Config::parse("theme = \"missing\"").unwrap().colors(Some(&paths)),
            Err(ConfigError::ThemeNotFound(_))
        ));
        let _ = std::fs::remove_dir_all(&paths.config_dir);
    }

    #[test]
    fn harness_fade_in_defaults_off_and_keeps_duration() {
        let default = Config::default();
        assert!(!default.harness.fade_in);
        assert_eq!(default.harness.fade_in_ms, 150);

        let duration_only = Config::parse("[harness]\nfade_in_ms = 250").unwrap();
        assert!(!duration_only.harness.fade_in);
        assert_eq!(duration_only.harness.fade_in_ms, 250);

        let enabled = Config::parse("[harness]\nfade_in = true\nfade_in_ms = 250").unwrap();
        assert!(enabled.harness.fade_in);
        assert_eq!(enabled.harness.fade_in_ms, 250);

        let example = Config::parse(EXAMPLE_CONFIG).unwrap();
        assert!(!example.harness.fade_in);
        assert_eq!(example.harness.fade_in_ms, 150);
    }

    #[test]
    fn parses_new_feature_configs() {
        let cfg = Config::parse(
            r#"
            [window]
            secure_input_indicator = false
            background_image = "~/bg.png"
            background_image_opacity = 0.5
            background_image_fit = "contain"

            [colors]
            minimum_contrast = 4.5

            [scrollback]
            exit_marks = false

            [harness]
            notify = false
            [harness.themes]
            agy = "nord"
            [harness.shaders]
            agy = ["crt.wgsl"]
            "#,
        )
        .unwrap();
        assert!(!cfg.window.secure_input_indicator);
        assert_eq!(cfg.window.background_image.as_deref(), Some("~/bg.png"));
        assert_eq!(cfg.window.background_image_opacity, 0.5);
        assert_eq!(cfg.window.background_image_fit, BackgroundImageFit::Contain);
        assert_eq!(cfg.colors(None).unwrap().minimum_contrast, 4.5);
        assert!(!cfg.scrollback.exit_marks);
        assert!(!cfg.harness.notify);
        assert_eq!(cfg.harness.themes.get("agy").map(String::as_str), Some("nord"));
        assert_eq!(cfg.harness.shaders.get("agy").map(Vec::as_slice), Some(&["crt.wgsl".to_owned()][..]));
    }

    #[test]
    fn parses_visual_configs_and_theme_appearance_fallbacks() {
        let cfg = Config::parse(
            r#"
            theme = "nord"
            theme_light = "tron-light"

            [font]
            adjust_cell_width = 1.1
            adjust_cell_height = 1.25

            [window]
            center_grid = false
            unfocused_opacity = 0.85
            unfocused_dim = 0.15
            blur = true
            blur_material = "hud-window"

            [cursor]
            smooth = false
            smooth_ms = 120
            fade_blink = false
            beam_width = 3
            underline_height = 2

            [scrollback]
            command_dividers = true
            command_highlight = false
            "#,
        )
        .unwrap();
        assert_eq!(cfg.active_theme(Some(false)), Some("tron-light"));
        assert_eq!(cfg.active_theme(Some(true)), Some("nord"));
        assert_eq!(cfg.active_theme(None), Some("nord"));
        assert_eq!(cfg.font.adjust_cell_width, 1.1);
        assert_eq!(cfg.font.adjust_cell_height, 1.25);
        assert!(!cfg.window.center_grid);
        assert_eq!(cfg.window.unfocused_opacity, 0.85);
        assert_eq!(cfg.window.unfocused_dim, 0.15);
        assert_eq!(cfg.window.blur_material, BlurMaterial::HudWindow);
        assert!(!cfg.cursor.smooth);
        assert_eq!(cfg.cursor.smooth_ms, 120);
        assert!(!cfg.cursor.fade_blink);
        assert_eq!(cfg.cursor.beam_width, Some(3));
        assert_eq!(cfg.cursor.underline_height, Some(2));
        assert!(cfg.scrollback.command_dividers);
        assert!(!cfg.scrollback.command_highlight);
        assert!(!Config::default().scrollback.command_dividers);

        assert!(Config::parse("[font]\nadjust_cell_width = 0.2").is_err());
        assert!(Config::parse("[font]\nadjust_cell_height = 4.0").is_err());
    }
}
