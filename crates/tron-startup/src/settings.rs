//! The Settings tab's options, the choices made on the startup screen, the TOML
//! previewed from them and saving them to `config.toml` without losing comments.

use std::collections::BTreeMap;
use std::io;

use tron_config::{Config, Paths};

/// Values a setting can take.
#[derive(Clone, Debug, PartialEq)]
pub enum Kind {
    Bool,
    /// One of these strings.
    Choice(Vec<String>),
    Float {
        min: f64,
        max: f64,
        step: f64,
    },
    Integer {
        min: i64,
        max: i64,
        step: i64,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub struct Setting {
    /// Dotted path in `config.toml`, such as `font.size`.
    pub key: &'static str,
    pub label: &'static str,
    pub help: &'static str,
    pub kind: Kind,
}

/// Stands for an unset `startup` key: show the screen on the first launch only.
const FIRST_LAUNCH: &str = "first launch";
const EVERY_LAUNCH: &str = "every launch";
const NEVER: &str = "never";
/// Stands for `shader.fps = 0`: animations follow the display's refresh rate.
const DISPLAY_RATE: &str = "display rate";

fn choice(values: &[&str]) -> Kind {
    Kind::Choice(values.iter().map(|v| (*v).to_owned()).collect())
}

/// Frame rates offered for `shader.fps`: the display's rate, then common rates up to
/// `max_fps`, the fastest connected monitor's refresh rate, which is offered too.
fn fps_choices(max_fps: Option<u32>) -> Kind {
    const RATES: [u32; 10] = [360, 240, 165, 144, 120, 90, 75, 60, 30, 15];
    let max = max_fps.unwrap_or(120);
    let mut choices = vec![DISPLAY_RATE.to_owned()];
    if !RATES.contains(&max) {
        choices.push(max.to_string());
    }
    choices.extend(RATES.iter().filter(|&&rate| rate <= max).map(u32::to_string));
    Kind::Choice(choices)
}

/// Discovers PNG and JPEG background image choices: `"none"`, any currently
/// configured path, and files in `config_dir` or `config_dir/backgrounds`.
pub fn background_image_choices(config: &Config, paths: Option<&Paths>) -> Vec<String> {
    let mut choices = vec!["none".to_owned()];
    if let Some(current) = config.window.background_image.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        choices.push(current.to_owned());
    }
    let Some(paths) = paths else { return choices };
    for (dir, prefix) in [(paths.config_dir.clone(), ""), (paths.config_dir.join("backgrounds"), "backgrounds/")] {
        let Ok(entries) = std::fs::read_dir(dir) else { continue };
        let mut names: Vec<String> = entries
            .filter_map(|entry| entry.ok().map(|e| e.path()))
            .filter(|path| {
                path.is_file()
                    && path
                        .extension()
                        .and_then(|ext| ext.to_str())
                        .is_some_and(|ext| matches!(ext.to_ascii_lowercase().as_str(), "png" | "jpg" | "jpeg"))
            })
            .filter_map(|path| path.file_name().map(|name| format!("{prefix}{}", name.to_string_lossy())))
            .collect();
        names.sort();
        for name in names {
            if !choices.contains(&name) {
                choices.push(name);
            }
        }
    }
    choices
}

/// All settings. `fonts` are the families offered for `font.family`, `max_fps` the
/// highest refresh rate of the connected monitors.
#[cfg(test)]
pub fn list(fonts: &[String], max_fps: Option<u32>) -> Vec<Setting> {
    list_with_images(fonts, max_fps, &["none".to_owned()])
}

/// All settings, including the choices offered for `window.background_image`.
pub fn list_with_images(fonts: &[String], max_fps: Option<u32>, images: &[String]) -> Vec<Setting> {
    let setting = |key, label, help, kind| Setting { key, label, help, kind };
    vec![
        setting(
            "font.family",
            "Font",
            "Font family for all text. Only monospaced fonts are listed.",
            Kind::Choice(fonts.to_vec()),
        ),
        setting("font.size", "Font size", "Size in points.", Kind::Float { min: 6.0, max: 40.0, step: 0.5 }),
        setting(
            "font.ligatures",
            "Ligatures",
            "Programming ligatures such as -> and != drawn as one glyph.",
            Kind::Bool,
        ),
        setting(
            "font.hinting",
            "Hinting",
            "Fit glyph outlines to the pixel grid. Auto hints on low density screens.",
            choice(&["auto", "on", "off"]),
        ),
        setting(
            "font.thicken",
            "Font thickening",
            "Extra outline weight, from 0 (original) to 1 (synthetic bold). \
             Cell spacing, color glyphs and box drawing stay unchanged.",
            Kind::Float { min: 0.0, max: 1.0, step: 0.05 },
        ),
        setting("font.bidi", "Right-to-left text", "Show Arabic and Hebrew in reading order.", Kind::Bool),
        setting(
            "window.opacity",
            "Opacity",
            "Background opacity. Below 1 the desktop shows through.",
            Kind::Float { min: 0.2, max: 1.0, step: 0.05 },
        ),
        setting(
            "window.blur",
            "Blur",
            "Blur what is behind a translucent window, where the compositor supports it.",
            Kind::Bool,
        ),
        setting(
            "window.vsync",
            "Display sync",
            "Wait for the display's refresh when presenting. Off, tron paces frames itself \
             and input never waits on the display.",
            Kind::Bool,
        ),
        setting(
            "window.padding_x",
            "Padding left and right",
            "Space between the window edge and the text, in pixels.",
            Kind::Integer { min: 0, max: 80, step: 2 },
        ),
        setting(
            "window.padding_y",
            "Padding top and bottom",
            "Space between the window edge and the text, in pixels.",
            Kind::Integer { min: 0, max: 80, step: 2 },
        ),
        setting(
            "window.secure_input_indicator",
            "Secure input badge",
            "Show a badge while a program turns off echo for a password prompt.",
            Kind::Bool,
        ),
        setting(
            "window.background_image",
            "Background image",
            "PNG or JPEG from backgrounds/, config dir, or config.toml.",
            Kind::Choice(images.to_vec()),
        ),
        setting(
            "window.background_image_opacity",
            "Background opacity",
            "Opacity of the background image from 0 to 1.",
            Kind::Float { min: 0.0, max: 1.0, step: 0.05 },
        ),
        setting(
            "window.background_image_fit",
            "Background fit",
            "How the background image fills the window.",
            choice(&["cover", "contain", "stretch"]),
        ),
        setting(
            "colors.minimum_contrast",
            "Minimum contrast",
            "Boost text contrast against its background (1 disables, 4.5 is AA).",
            Kind::Float { min: 1.0, max: 21.0, step: 0.5 },
        ),
        setting(
            "shader.animation",
            "Shader animation",
            "Auto animates shaders that read the time. Always and never override it.",
            choice(&["auto", "always", "never"]),
        ),
        setting(
            "shader.fps",
            "Animation frame rate",
            "Cap background animations to save power; capped, they also slow down without focus. \
             Output and cursor effects always use the display's rate.",
            fps_choices(max_fps),
        ),
        setting(
            "shader.pause_after",
            "Pause animations after",
            "Seconds without typing, mouse input or output before background animations pause. \
             0 never pauses them.",
            Kind::Integer { min: 0, max: 3600, step: 30 },
        ),
        setting(
            "cursor.shape",
            "Cursor shape",
            "Shape of the text cursor, unless an application sets one.",
            choice(&["block", "beam", "underline"]),
        ),
        setting(
            "cursor.blinking",
            "Cursor blinking",
            "App blinks when the application asks for it.",
            choice(&["app", "always", "never"]),
        ),
        setting(
            "scrollback.lines",
            "Scrollback",
            "Lines kept in history.",
            Kind::Integer { min: 0, max: 200_000, step: 1000 },
        ),
        setting(
            "scrollback.smooth",
            "Smooth scrolling",
            "Scroll by pixels instead of whole lines, easing the view into place.",
            Kind::Bool,
        ),
        setting(
            "scrollback.exit_marks",
            "Command exit marks",
            "Show a green or red tick in the margin for OSC 133 exit codes.",
            Kind::Bool,
        ),
        setting(
            "harness.fade_in",
            "Agent text fade-in",
            "Fade in new text written by a coding agent. Typed text shows at once.",
            Kind::Bool,
        ),
        setting(
            "harness.notify",
            "Agent finish notify",
            "Notify when a coding agent exits while the window is unfocused.",
            Kind::Bool,
        ),
        setting(
            "selection.copy_on_select",
            "Copy on select",
            "Selected text goes to the primary selection, pasted with a middle click.",
            Kind::Bool,
        ),
        setting(
            "bell.mode",
            "Bell",
            "What happens on a terminal bell.",
            choice(&["none", "visual", "attention", "both"]),
        ),
        setting(
            "notifications.mode",
            "Notifications",
            "Desktop notifications from applications.",
            choice(&["never", "unfocused", "always"]),
        ),
        setting(
            "startup",
            "Startup screen",
            "When this screen opens. tron --startup always opens it.",
            choice(&[FIRST_LAUNCH, EVERY_LAUNCH, NEVER]),
        ),
        setting(
            "startup_animations",
            "Startup animations",
            "Animate this screen. Turn off for reduced motion.",
            Kind::Bool,
        ),
    ]
}

/// Lower case name of a config enum value, such as `Attention` → `attention`.
fn name(value: impl std::fmt::Debug) -> toml::Value {
    toml::Value::String(format!("{value:?}").to_lowercase())
}

/// Widens an `f32` through its shortest decimal representation so values such as
/// `0.8` do not pick up binary widening noise in the UI or saved diffs.
fn clean_f32(value: f32) -> f64 {
    if !value.is_finite() || value == 0.0 {
        return 0.0;
    }
    value.to_string().parse().expect("a finite displayed f32 is a valid f64")
}

/// Values of every setting in a configuration.
pub fn read(config: &Config) -> BTreeMap<&'static str, toml::Value> {
    use toml::Value::{Boolean, Float, Integer, String};
    let startup = match config.startup {
        None => FIRST_LAUNCH,
        Some(true) => EVERY_LAUNCH,
        Some(false) => NEVER,
    };
    BTreeMap::from([
        ("font.family", String(config.font.family.clone())),
        ("font.size", Float(clean_f32(config.font.size))),
        ("font.ligatures", Boolean(config.font.ligatures)),
        ("font.hinting", name(config.font.hinting)),
        ("font.thicken", Float(clean_f32(config.font.thicken))),
        ("font.bidi", Boolean(config.font.bidi)),
        ("window.opacity", Float((f64::from(config.window.opacity) * 100.0).round() / 100.0)),
        ("window.blur", Boolean(config.window.blur)),
        ("window.vsync", Boolean(config.window.vsync)),
        ("window.padding_x", Integer(i64::from(config.window.padding_x))),
        ("window.padding_y", Integer(i64::from(config.window.padding_y))),
        ("window.secure_input_indicator", Boolean(config.window.secure_input_indicator)),
        (
            "window.background_image",
            String(
                config
                    .window
                    .background_image
                    .clone()
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| "none".to_owned()),
            ),
        ),
        ("window.background_image_opacity", Float(clean_f32(config.window.background_image_opacity.clamp(0.0, 1.0)))),
        ("window.background_image_fit", name(config.window.background_image_fit)),
        ("colors.minimum_contrast", Float(clean_f32(config.colors.minimum_contrast.unwrap_or(1.0).max(1.0)))),
        ("shader.animation", name(config.shader.animation)),
        (
            "shader.fps",
            String(if config.shader.fps == 0 { DISPLAY_RATE.to_owned() } else { config.shader.fps.to_string() }),
        ),
        ("shader.pause_after", Integer(i64::from(config.shader.pause_after))),
        ("cursor.shape", name(config.cursor.shape)),
        ("cursor.blinking", name(config.cursor.blinking)),
        ("scrollback.lines", Integer(config.scrollback.lines as i64)),
        ("scrollback.smooth", Boolean(config.scrollback.smooth)),
        ("scrollback.exit_marks", Boolean(config.scrollback.exit_marks)),
        ("harness.fade_in", Boolean(config.harness.fade_in)),
        ("harness.notify", Boolean(config.harness.notify)),
        ("selection.copy_on_select", Boolean(config.selection.copy_on_select)),
        ("bell.mode", name(config.bell.mode)),
        ("notifications.mode", name(config.notifications.mode)),
        ("startup", String(startup.to_owned())),
        ("startup_animations", Boolean(config.startup_animations.unwrap_or(true))),
    ])
}

/// The next value of `setting` after `value`, `delta` steps away. Choices wrap around.
pub fn step(setting: &Setting, value: &toml::Value, delta: isize) -> toml::Value {
    match (&setting.kind, value) {
        (Kind::Bool, toml::Value::Boolean(on)) => toml::Value::Boolean(if delta == 0 { *on } else { !on }),
        (Kind::Choice(values), toml::Value::String(current)) if !values.is_empty() => {
            let index = values.iter().position(|v| v == current).map_or(0, |i| i as isize + delta);
            toml::Value::String(values[index.rem_euclid(values.len() as isize) as usize].clone())
        }
        (Kind::Float { min, max, step }, toml::Value::Float(current)) => {
            if delta == 0 {
                let clamped = current.clamp(*min, *max);
                return toml::Value::Float(if clamped == 0.0 { 0.0 } else { clamped });
            }
            let steps = current / step;
            let nearest = steps.round();
            let target = if (steps - nearest).abs() < 1e-6 {
                nearest + delta as f64
            } else if delta > 0 {
                steps.ceil() + (delta - 1) as f64
            } else {
                steps.floor() + (delta + 1) as f64
            };
            let next = ((target * step).clamp(*min, *max) * 1000.0).round() / 1000.0;
            toml::Value::Float(if next == 0.0 { 0.0 } else { next })
        }
        (Kind::Integer { min, max, step }, toml::Value::Integer(current)) => {
            let next = (current / step + delta as i64) * step;
            toml::Value::Integer(next.clamp(*min, *max))
        }
        _ => value.clone(),
    }
}

/// How a value reads on screen.
pub fn display(value: &toml::Value) -> String {
    match value {
        toml::Value::Boolean(true) => "on".to_owned(),
        toml::Value::Boolean(false) => "off".to_owned(),
        toml::Value::String(text) => text.clone(),
        toml::Value::Float(number) => {
            let text = format!("{number:.4}");
            let trimmed = text.trim_end_matches('0').trim_end_matches('.');
            if trimmed == "-0" { "0".to_owned() } else { trimmed.to_owned() }
        }
        toml::Value::Integer(number) => number.to_string(),
        toml::Value::Array(items) => {
            if items.is_empty() {
                "none".to_owned()
            } else {
                items.iter().map(display).collect::<Vec<_>>().join(", ")
            }
        }
        other => other.to_string(),
    }
}

/// Choices made on the startup screen.
#[derive(Clone, Debug, PartialEq)]
pub struct Choices {
    pub theme: String,
    pub shaders: Vec<String>,
    pub settings: BTreeMap<&'static str, toml::Value>,
    pub harness_themes: BTreeMap<String, String>,
    pub harness_shaders: BTreeMap<String, Vec<String>>,
}

impl Choices {
    pub fn from_config(config: &Config) -> Self {
        Self {
            theme: config.theme.clone().unwrap_or_else(|| "tron".to_owned()),
            shaders: config.shader.files.clone(),
            settings: read(config),
            harness_themes: config.harness.themes.clone(),
            harness_shaders: config.harness.shaders.clone(),
        }
    }

    /// Every configuration key with its value, as it would be written.
    fn entries(&self) -> Vec<(&str, toml::Value)> {
        let files = self.shaders.iter().map(|file| toml::Value::String(file.clone())).collect();
        let mut entries =
            vec![("theme", toml::Value::String(self.theme.clone())), ("shader.files", toml::Value::Array(files))];
        entries.extend(self.settings.iter().map(|(key, value)| (*key, value.clone())));
        entries
    }

    /// The TOML tron previews. `theme` and `shaders` replace the chosen ones.
    pub fn overlay(&self, theme: &str, shaders: &[String]) -> String {
        let mut table = toml::Table::new();
        let preview = Choices {
            theme: theme.to_owned(),
            shaders: shaders.to_vec(),
            settings: self.settings.clone(),
            harness_themes: BTreeMap::new(),
            harness_shaders: BTreeMap::new(),
        };
        for (key, value) in preview.entries() {
            // The startup keys do nothing while the screen is open.
            if let (false, Some(value)) = (key.starts_with("startup"), config_value(key, &value)) {
                insert_path(&mut table, key, value);
            }
        }
        toml::to_string(&table).unwrap_or_default()
    }

    /// What differs from `saved`, as (label, old, new) for display.
    pub fn changes(&self, saved: &Choices, settings: &[Setting]) -> Vec<(String, String, String)> {
        let label = |key: &str| match key {
            "theme" => "Theme".to_owned(),
            "shader.files" => "Shaders".to_owned(),
            key => settings.iter().find(|s| s.key == key).map_or(key.to_owned(), |s| s.label.to_owned()),
        };
        let mut changes: Vec<(String, String, String)> = saved
            .entries()
            .into_iter()
            .zip(self.entries())
            .filter(|((_, old), (_, new))| old != new)
            .map(|((key, old), (_, new))| (label(key), display(&old), display(&new)))
            .collect();
        for name in all_map_keys(&saved.harness_themes, &self.harness_themes) {
            let old = saved.harness_themes.get(&name);
            let new = self.harness_themes.get(&name);
            if old != new {
                changes.push((
                    format!("{name} theme"),
                    old.cloned().unwrap_or_else(|| "default".to_owned()),
                    new.cloned().unwrap_or_else(|| "default".to_owned()),
                ));
            }
        }
        for name in all_map_keys(&saved.harness_shaders, &self.harness_shaders) {
            let old = saved.harness_shaders.get(&name);
            let new = self.harness_shaders.get(&name);
            if old != new {
                let show = |list: Option<&Vec<String>>| match list {
                    None => "default".to_owned(),
                    Some(items) if items.is_empty() => "none".to_owned(),
                    Some(items) => items.join(", "),
                };
                changes.push((format!("{name} shaders"), show(old), show(new)));
            }
        }
        changes
    }

    /// Writes the values that differ from `saved` to `config.toml`, keeping
    /// everything else in the file, comments included.
    pub fn save(&self, saved: &Choices, paths: &Paths) -> io::Result<()> {
        let text = match std::fs::read_to_string(&paths.config_file) {
            Ok(text) => text,
            Err(error) if error.kind() == io::ErrorKind::NotFound => String::new(),
            Err(error) => return Err(error),
        };
        let mut document: toml_edit::DocumentMut =
            text.parse().map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
        for ((key, old), (_, new)) in saved.entries().into_iter().zip(self.entries()) {
            if old == new {
                continue;
            }
            let item = config_value(key, &new)
                .and_then(|value| value.to_string().parse::<toml_edit::Value>().ok())
                .map(toml_edit::Item::Value);
            set_path(&mut document, key, item);
        }
        for name in all_map_keys(&saved.harness_themes, &self.harness_themes) {
            let old = saved.harness_themes.get(&name);
            let new = self.harness_themes.get(&name);
            if old != new {
                let item = new.map(|theme| toml_edit::value(theme.as_str()));
                set_nested_value(&mut document, &["harness", "themes"], &name, item);
            }
        }
        for name in all_map_keys(&saved.harness_shaders, &self.harness_shaders) {
            let old = saved.harness_shaders.get(&name);
            let new = self.harness_shaders.get(&name);
            if old != new {
                let item = new.map(|list| {
                    let value = toml::Value::Array(list.iter().map(|s| toml::Value::String(s.clone())).collect());
                    toml_edit::Item::Value(
                        value.to_string().parse::<toml_edit::Value>().expect("valid TOML string array"),
                    )
                });
                set_nested_value(&mut document, &["harness", "shaders"], &name, item);
            }
        }
        std::fs::create_dir_all(&paths.config_dir)?;
        let temporary = paths.config_file.with_extension("toml.tmp");
        std::fs::write(&temporary, document.to_string())?;
        std::fs::rename(&temporary, &paths.config_file)
    }
}

fn all_map_keys<V>(a: &BTreeMap<String, V>, b: &BTreeMap<String, V>) -> Vec<String> {
    let mut keys: Vec<String> = a.keys().chain(b.keys()).cloned().collect();
    keys.sort();
    keys.dedup();
    keys
}

/// Sets or removes `leaf` inside a nested table path without splitting `leaf` on dots.
fn set_nested_value(document: &mut toml_edit::DocumentMut, tables: &[&str], leaf: &str, item: Option<toml_edit::Item>) {
    let mut table: &mut dyn toml_edit::TableLike = document.as_table_mut();
    for part in tables {
        if !table.contains_key(part) {
            if item.is_none() {
                return;
            }
            table.insert(part, toml_edit::table());
        }
        table = match table.get_mut(part).and_then(toml_edit::Item::as_table_like_mut) {
            Some(nested) => nested,
            None => return,
        };
    }
    match item {
        Some(item) => {
            table.insert(leaf, item);
        }
        None => {
            table.remove(leaf);
        }
    }
}

/// The value written for a setting, `None` to remove the key.
fn config_value(key: &str, value: &toml::Value) -> Option<toml::Value> {
    match (key, value) {
        ("startup", toml::Value::String(text)) => match text.as_str() {
            EVERY_LAUNCH => Some(toml::Value::Boolean(true)),
            NEVER => Some(toml::Value::Boolean(false)),
            _ => None,
        },
        // The display rate is the default: no key.
        ("shader.fps", toml::Value::String(text)) => text.parse::<i64>().ok().map(toml::Value::Integer),
        // Minimum contrast 1.0 disables boosting: no key.
        ("colors.minimum_contrast", toml::Value::Float(ratio)) if *ratio <= 1.0 => None,
        // "none" removes the background image override.
        ("window.background_image", toml::Value::String(text)) if text == "none" => None,
        _ => Some(value.clone()),
    }
}

fn insert_path(table: &mut toml::Table, key: &str, value: toml::Value) {
    match key.split_once('.') {
        Some((head, rest)) => {
            let entry = table.entry(head).or_insert_with(|| toml::Value::Table(toml::Table::new()));
            if let toml::Value::Table(nested) = entry {
                insert_path(nested, rest, value);
            }
        }
        None => {
            table.insert(key.to_owned(), value);
        }
    }
}

/// Sets or, with `None`, removes a dotted key, creating tables on the way.
fn set_path(document: &mut toml_edit::DocumentMut, key: &str, item: Option<toml_edit::Item>) {
    if !key.contains('.') {
        match item {
            Some(item) => insert_top_level(document, key, item),
            None => {
                document.as_table_mut().remove(key);
            }
        }
        return;
    }
    let mut parts: Vec<&str> = key.split('.').collect();
    let Some(last) = parts.pop() else { return };
    let mut table: &mut dyn toml_edit::TableLike = document.as_table_mut();
    for part in parts {
        if !table.contains_key(part) {
            if item.is_none() {
                return;
            }
            table.insert(part, toml_edit::table());
        }
        table = match table.get_mut(part).and_then(toml_edit::Item::as_table_like_mut) {
            Some(nested) => nested,
            None => return,
        };
    }
    match item {
        Some(item) => {
            table.insert(last, item);
        }
        None => {
            table.remove(last);
        }
    }
}

/// Inserts a top-level value. The first one in a file that has only tables would be
/// written above the file's leading comments, which belong to its first table. It
/// takes those comments over instead, so it sits below them, next to its commented example.
fn insert_top_level(document: &mut toml_edit::DocumentMut, key: &str, item: toml_edit::Item) {
    let root = document.as_table_mut();
    let first_value = !root.iter().any(|(_, item)| item.is_value());
    root.insert(key, item);
    if !first_value {
        return;
    }
    let first_table =
        root.iter().filter_map(|(name, item)| Some((item.as_table()?.position()?, name.to_owned()))).min();
    let Some((_, name)) = first_table else { return };
    let Some(table) = root.get_mut(&name).and_then(toml_edit::Item::as_table_mut) else { return };
    let Some(prefix) = table.decor().prefix().and_then(|prefix| prefix.as_str()).map(|prefix| {
        // No blank line between the comments and the value.
        format!("{}\n", prefix.trim_end_matches('\n'))
    }) else {
        return;
    };
    table.decor_mut().set_prefix("\n");
    if let Some(mut key) = root.key_mut(key) {
        key.leaf_decor_mut().set_prefix(prefix);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_paths(name: &str) -> Paths {
        let dir = std::env::temp_dir().join(format!("tron-settings-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        Paths::with_dirs(dir.clone(), dir.join("data"))
    }

    #[test]
    fn values_step_within_their_kind() {
        let settings = list(&["monospace".into(), "Iosevka".into()], Some(60));
        let find = |key| settings.iter().find(|s| s.key == key).unwrap();
        let size = find("font.size");
        assert_eq!(step(size, &toml::Value::Float(12.0), 1), toml::Value::Float(12.5));
        assert_eq!(step(size, &toml::Value::Float(40.0), 3), toml::Value::Float(40.0));
        let opacity = find("window.opacity");
        assert_eq!(step(opacity, &toml::Value::Float(0.95), 1), toml::Value::Float(1.0));
        assert_eq!(step(find("font.ligatures"), &toml::Value::Boolean(true), 1), toml::Value::Boolean(false));
        let shape = find("cursor.shape");
        assert_eq!(step(shape, &toml::Value::String("block".into()), -1), toml::Value::String("underline".into()));
        assert_eq!(
            step(find("font.family"), &toml::Value::String("Iosevka".into()), 1),
            toml::Value::String("monospace".into())
        );
        assert_eq!(step(find("scrollback.lines"), &toml::Value::Integer(10_000), -1), toml::Value::Integer(9_000));
        let fps = find("shader.fps");
        assert_eq!(fps.kind, choice(&[DISPLAY_RATE, "60", "30", "15"]), "up to the fastest monitor");
        assert_eq!(step(fps, &toml::Value::String(DISPLAY_RATE.into()), 2), toml::Value::String("30".into()));
        assert_eq!(fps_choices(Some(100)), choice(&[DISPLAY_RATE, "100", "90", "75", "60", "30", "15"]));
        assert_eq!(display(&toml::Value::Float(0.85)), "0.85");
        assert_eq!(display(&toml::Value::Float(12.0)), "12");
    }

    #[test]
    fn font_thickening_steps_and_previews_without_rounding_drift() {
        let settings = list(&[], None);
        let index = settings.iter().position(|s| s.key == "font.thicken").unwrap();
        let setting = &settings[index];
        assert_eq!(settings[index - 1].key, "font.hinting");
        assert_eq!(setting.label, "Font thickening");
        assert_eq!(setting.kind, Kind::Float { min: 0.0, max: 1.0, step: 0.05 });
        assert_eq!(read(&Config::default())[setting.key], toml::Value::Float(0.0));
        assert_eq!(step(setting, &toml::Value::Float(0.0), -1), toml::Value::Float(0.0));
        assert_eq!(step(setting, &toml::Value::Float(1.0), 1), toml::Value::Float(1.0));
        for i in 0..=20 {
            let expected = toml::Value::Float(f64::from(i) / 20.0);
            assert_eq!(step(setting, &toml::Value::Float(0.0), i as isize), expected);
            let mut choices = Choices::from_config(&Config::default());
            choices.settings.insert(setting.key, expected.clone());
            let config = Config::parse(&choices.overlay("tron", &[])).unwrap();
            assert_eq!(read(&config)[setting.key], expected);
            assert!(Choices::from_config(&config).changes(&choices, &settings).is_empty());
        }
        let custom = Config::parse("[font]\nthicken = 0.1234").unwrap();
        assert_eq!(read(&custom)[setting.key], toml::Value::Float(0.1234));
        assert_eq!(display(&read(&custom)[setting.key]), "0.1234");
        assert_eq!(display(&toml::Value::Float(-0.0)), "0");
        // Stepping from a custom off-grid value lands on the adjacent grid step in either direction.
        assert_eq!(step(setting, &toml::Value::Float(0.1234), 1), toml::Value::Float(0.15));
        assert_eq!(step(setting, &toml::Value::Float(0.1234), -1), toml::Value::Float(0.1));
        assert_eq!(step(setting, &toml::Value::Float(0.126), 1), toml::Value::Float(0.15));
        assert_eq!(step(setting, &toml::Value::Float(0.126), -1), toml::Value::Float(0.1));
        assert_eq!(step(setting, &toml::Value::Float(0.1234), 0), toml::Value::Float(0.1234));
    }

    #[test]
    fn font_thickening_saves_and_reloads_without_changing_other_settings() {
        for (name, initial) in [("unset", ""), ("set", "thicken = 0.75\n")] {
            let paths = temp_paths(&format!("thicken-{name}"));
            std::fs::create_dir_all(&paths.config_dir).unwrap();
            std::fs::write(&paths.config_file, format!("# my settings\n[font]\nsize = 12.0 # keep size\n{initial}"))
                .unwrap();
            let mut saved = Choices::from_config(&Config::load(&paths).unwrap());
            for strength in [0.8, 1.0, 0.0] {
                let mut choices = saved.clone();
                choices.settings.insert("font.thicken", toml::Value::Float(strength));
                choices.save(&saved, &paths).unwrap();
                let text = std::fs::read_to_string(&paths.config_file).unwrap();
                assert!(text.starts_with("# my settings\n"), "{text}");
                assert!(text.contains("size = 12.0 # keep size"), "{text}");
                let written = Config::load(&paths).unwrap();
                assert_eq!(written.font.thicken, strength as f32);
                let loaded = Choices::from_config(&written);
                assert_eq!(loaded, choices);
                assert!(loaded.changes(&choices, &list(&[], None)).is_empty());
                saved = loaded;
            }
            std::fs::remove_dir_all(&paths.config_dir).unwrap();
        }
    }

    #[test]
    fn overlay_holds_every_previewable_value() {
        let mut choices = Choices::from_config(&Config::default());
        choices.settings.insert("font.size", toml::Value::Float(16.5));
        choices.settings.insert("startup", toml::Value::String(NEVER.into()));
        choices.settings.insert("shader.fps", toml::Value::String("30".into()));
        choices.settings.insert("shader.animation", toml::Value::String("always".into()));
        let text = choices.overlay("nord", &["crt.wgsl".into()]);
        let config: Config = toml::from_str(&text).unwrap();
        assert_eq!((config.theme.as_deref(), config.font.size), (Some("nord"), 16.5));
        assert_eq!(config.shader.files, ["crt.wgsl"]);
        assert_eq!(config.shader.fps, 30);
        assert_eq!(config.shader.animation, tron_config::Animation::Always);
        choices.settings.insert("shader.fps", toml::Value::String(DISPLAY_RATE.into()));
        let config: Config = toml::from_str(&choices.overlay("nord", &[])).unwrap();
        assert_eq!(config.shader.fps, 0, "the display rate writes no key");
        assert_eq!(config.startup, None, "startup is not previewed");
    }

    #[test]
    fn saving_into_the_example_config_keeps_its_header_and_comments() {
        let paths = temp_paths("example");
        assert!(paths.create_config().unwrap());
        assert!(!paths.create_config().unwrap(), "an existing file stays");
        let config = Config::load(&paths).unwrap();
        let saved = Choices::from_config(&config);
        let mut choices = saved.clone();
        choices.theme = "nord".into();
        choices.shaders = vec!["crt.wgsl".into(), "bloom.wgsl".into()];
        choices.settings.insert("font.size", toml::Value::Float(14.0));
        choices.save(&saved, &paths).unwrap();
        let text = std::fs::read_to_string(&paths.config_file).unwrap();
        assert!(text.starts_with("# tron configuration."), "{text}");
        assert!(text.contains("# theme = \"tron-light\"\ntheme = \"nord\"\n\n[font]"), "{text}");
        assert!(text.contains("# Theme from themes/<name>.toml"), "{text}");
        let written = Config::load(&paths).unwrap();
        assert_eq!(Choices::from_config(&written), choices);
    }

    #[test]
    fn saving_changes_keeps_the_rest_of_the_file() {
        let paths = temp_paths("save");
        std::fs::create_dir_all(&paths.config_dir).unwrap();
        std::fs::write(&paths.config_file, "# my settings\n[font]\nfamily = \"Iosevka\" # favorite\nsize = 12.0\n")
            .unwrap();
        let config = Config::load(&paths).unwrap();
        let saved = Choices::from_config(&config);
        let mut choices = saved.clone();
        choices.theme = "dracula".into();
        choices.shaders = vec!["bloom.wgsl".into()];
        choices.settings.insert("font.size", toml::Value::Float(14.0));
        choices.settings.insert("window.opacity", toml::Value::Float(0.9));
        choices.settings.insert("startup", toml::Value::String(NEVER.into()));
        let changes = choices.changes(&saved, &list(&[], None));
        assert!(changes.contains(&("Font size".into(), "12".into(), "14".into())), "{changes:?}");
        assert_eq!(changes.len(), 5, "{changes:?}");

        choices.save(&saved, &paths).unwrap();
        let text = std::fs::read_to_string(&paths.config_file).unwrap();
        assert!(text.contains("# my settings") && text.contains("# favorite"), "{text}");
        let written = Config::load(&paths).unwrap();
        assert_eq!(Choices::from_config(&written), choices);
        assert_eq!(written.startup, Some(false));

        // Back to the first launch default removes the key again.
        let mut again = choices.clone();
        again.settings.insert("startup", toml::Value::String(FIRST_LAUNCH.into()));
        again.save(&choices, &paths).unwrap();
        assert_eq!(Config::load(&paths).unwrap().startup, None);
        let _ = std::fs::remove_dir_all(&paths.config_dir);
    }

    #[test]
    fn harness_fade_in_defaults_off_and_saves_without_changing_other_settings() {
        let paths = temp_paths("harness-fade-in");
        std::fs::create_dir_all(&paths.config_dir).unwrap();
        std::fs::write(&paths.config_file, "# my settings\n[harness]\nfade_in_ms = 200 # keep ms\n").unwrap();
        let saved = Choices::from_config(&Config::load(&paths).unwrap());
        assert_eq!(saved.settings["harness.fade_in"], toml::Value::Boolean(false));
        assert_eq!(display(&saved.settings["harness.fade_in"]), "off");

        let mut choices = saved.clone();
        choices.settings.insert("harness.fade_in", toml::Value::Boolean(true));
        let preview = Config::parse(&choices.overlay("tron", &[])).unwrap();
        assert!(preview.harness.fade_in);
        choices.save(&saved, &paths).unwrap();

        let text = std::fs::read_to_string(&paths.config_file).unwrap();
        assert!(text.starts_with("# my settings\n"), "{text}");
        assert!(text.contains("fade_in_ms = 200 # keep ms"), "{text}");
        let written = Config::load(&paths).unwrap();
        assert!(written.harness.fade_in);
        assert_eq!(written.harness.fade_in_ms, 200);
        assert_eq!(Choices::from_config(&written), choices);
        let _ = std::fs::remove_dir_all(&paths.config_dir);
    }

    #[test]
    fn harness_theme_and_shader_overrides_save_and_clear_with_comments_intact() {
        let paths = temp_paths("harness-overrides");
        std::fs::create_dir_all(&paths.config_dir).unwrap();
        std::fs::write(&paths.config_file, "# keep comment\n[harness]\nnotify = true # keep notify\n").unwrap();
        let saved = Choices::from_config(&Config::load(&paths).unwrap());
        let mut choices = saved.clone();
        choices.harness_themes.insert("cursor-agent".into(), "nord".into());
        choices.harness_shaders.insert("agy".into(), vec!["crt.wgsl".into(), "bloom.wgsl".into()]);
        choices.save(&saved, &paths).unwrap();

        let text = std::fs::read_to_string(&paths.config_file).unwrap();
        assert!(text.starts_with("# keep comment\n"), "{text}");
        assert!(text.contains("notify = true # keep notify"), "{text}");
        let loaded = Config::load(&paths).unwrap();
        assert_eq!(loaded.harness.themes.get("cursor-agent").map(String::as_str), Some("nord"));
        assert_eq!(
            loaded.harness.shaders.get("agy").map(Vec::as_slice),
            Some(&["crt.wgsl".to_owned(), "bloom.wgsl".to_owned()][..])
        );

        let mut cleared = Choices::from_config(&loaded);
        cleared.harness_themes.remove("cursor-agent");
        cleared.harness_shaders.remove("agy");
        cleared.save(&Choices::from_config(&loaded), &paths).unwrap();
        let reloaded = Config::load(&paths).unwrap();
        assert!(reloaded.harness.themes.is_empty());
        assert!(reloaded.harness.shaders.is_empty());
        let _ = std::fs::remove_dir_all(&paths.config_dir);
    }

    #[test]
    fn background_image_settings_discover_files_and_clear_on_none() {
        let paths = temp_paths("bg-image");
        let bg_dir = paths.config_dir.join("backgrounds");
        std::fs::create_dir_all(&bg_dir).unwrap();
        std::fs::write(bg_dir.join("wall.png"), b"").unwrap();
        std::fs::write(bg_dir.join("ignore.txt"), b"").unwrap();
        let config = Config::parse("[window]\nbackground_image = \"~/custom.jpg\"\nbackground_image_opacity = 0.5\nbackground_image_fit = \"contain\"").unwrap();
        let images = background_image_choices(&config, Some(&paths));
        assert_eq!(images, vec!["none", "~/custom.jpg", "backgrounds/wall.png"]);

        let settings = list_with_images(&["monospace".into()], None, &images);
        let mut choices = Choices::from_config(&config);
        assert_eq!(choices.settings["window.background_image"], toml::Value::String("~/custom.jpg".into()));
        assert_eq!(choices.settings["window.background_image_fit"], toml::Value::String("contain".into()));
        choices.settings.insert("window.background_image", toml::Value::String("none".into()));
        let overlay = Config::parse(&choices.overlay("tron", &[])).unwrap();
        assert!(overlay.window.background_image.is_none());
        assert!(settings.iter().any(|s| s.key == "window.background_image_opacity"));
        let _ = std::fs::remove_dir_all(&paths.config_dir);
    }
}
