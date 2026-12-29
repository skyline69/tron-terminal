//! Themes and shaders the startup screen offers, with what it needs to show them.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::OnceLock;

use tron_config::{BUILTIN_SHADERS, BUILTIN_THEMES, Colors, Config, Paths};

enum ThemeSource {
    Builtin(&'static str),
    Loaded(Colors),
}

pub struct Theme {
    pub name: String,
    pub builtin: bool,
    source: ThemeSource,
    colors: OnceLock<Colors>,
}

impl Theme {
    /// Theme colors, parsed lazily on first access for built-in themes.
    pub fn colors(&self) -> &Colors {
        self.colors.get_or_init(|| match &self.source {
            ThemeSource::Loaded(colors) => colors.clone(),
            ThemeSource::Builtin(text) => tron_config::parse_theme(text).unwrap_or_default(),
        })
    }
}

pub struct Shader {
    /// File name, as written in `[shader] files`.
    pub file: String,
    /// First comment line of the source.
    pub description: String,
    pub builtin: bool,
    pub motion: Motion,
}

/// When a shader makes tron redraw.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum Motion {
    /// It reads `tron.time` or `tron.frame`.
    EveryFrame,
    /// It reads the cursor change uniforms.
    AfterCursorMoves,
    /// Only when the terminal content changes.
    OnChanges,
}

pub struct Catalog {
    pub paths: Option<Paths>,
    /// The saved configuration, or the defaults when it cannot be read.
    pub config: Config,
    pub themes: Vec<Theme>,
    pub shaders: Vec<Shader>,
}

/// Installed monospaced font families, `monospace` first.
pub fn monospace_families() -> Vec<String> {
    let mut families = installed_monospace();
    families.sort_by_key(|family| family.to_lowercase());
    families.dedup();
    families.insert(0, "monospace".to_owned());
    families
}

/// Monospaced families from fontconfig.
#[cfg(not(target_os = "macos"))]
fn installed_monospace() -> Vec<String> {
    let output = std::process::Command::new("fc-list").args([":spacing=mono", "family"]).output();
    match output {
        Ok(output) if output.status.success() => String::from_utf8_lossy(&output.stdout)
            .lines()
            .filter_map(|line| line.split(',').next())
            .map(|family| family.trim().replace("\\-", "-"))
            .filter(|family| !family.is_empty())
            .collect(),
        _ => Vec::new(),
    }
}

/// Monospaced families from Core Text, which has no `fc-list`.
#[cfg(target_os = "macos")]
fn installed_monospace() -> Vec<String> {
    tron_font::monospace_families()
}

fn shader_metadata(source: Option<&str>) -> (Motion, String) {
    let motion = match source {
        Some(s) if s.contains("tron.cursor_change_time") || s.contains("tron.previous_cursor") => {
            Motion::AfterCursorMoves
        }
        Some(s) if s.contains("tron.time") || s.contains("tron.frame") => Motion::EveryFrame,
        _ => Motion::OnChanges,
    };
    let description = source
        .and_then(|s| s.lines().find_map(|line| line.trim().strip_prefix("//")))
        .map(|line| line.trim().to_owned())
        .unwrap_or_default();
    (motion, description)
}

impl Catalog {
    /// Reads the catalog for tron's configuration directory, as passed by tron.
    pub fn load() -> Self {
        let paths = match (std::env::var_os(crate::CONFIG_DIR_ENV), Paths::discover()) {
            (Some(dir), Some(found)) => Some(Paths::with_dirs(PathBuf::from(dir), found.data_dir)),
            (Some(dir), None) => Some(Paths::with_dirs(PathBuf::from(&dir), PathBuf::from(dir).join("data"))),
            (None, found) => found,
        };
        Self::for_paths(paths)
    }

    pub fn for_paths(paths: Option<Paths>) -> Self {
        let builtin_themes: HashMap<&str, &'static str> = BUILTIN_THEMES.iter().copied().collect();
        let mut user_theme_files: HashMap<String, PathBuf> = HashMap::new();
        let mut user_theme_names: Vec<String> = Vec::new();
        if let Some(entries) = paths.as_ref().and_then(|p| std::fs::read_dir(&p.themes_dir).ok()) {
            for path in entries.filter_map(|e| e.ok().map(|e| e.path())) {
                if path.extension().is_some_and(|e| e == "toml")
                    && let Some(stem) = path.file_stem().map(|s| s.to_string_lossy().into_owned())
                {
                    user_theme_names.push(stem.clone());
                    user_theme_files.insert(stem, path);
                }
            }
            user_theme_names.sort();
            user_theme_names.dedup();
        }

        let mut themes = Vec::with_capacity(BUILTIN_THEMES.len() + user_theme_names.len());
        let mut seen_themes: HashSet<&str> = HashSet::with_capacity(BUILTIN_THEMES.len());
        for &(name, text) in BUILTIN_THEMES {
            if !seen_themes.insert(name) {
                continue;
            }
            if let Some(path) = user_theme_files.get(name) {
                let Ok(file_text) = std::fs::read_to_string(path) else { continue };
                let Ok(colors) = tron_config::parse_theme(&file_text) else { continue };
                themes.push(Theme {
                    name: name.to_owned(),
                    builtin: true,
                    source: ThemeSource::Loaded(colors),
                    colors: OnceLock::new(),
                });
            } else {
                themes.push(Theme {
                    name: name.to_owned(),
                    builtin: true,
                    source: ThemeSource::Builtin(text),
                    colors: OnceLock::new(),
                });
            }
        }
        for name in user_theme_names {
            if builtin_themes.contains_key(name.as_str()) {
                continue;
            }
            let Some(path) = user_theme_files.get(&name) else { continue };
            let Ok(file_text) = std::fs::read_to_string(path) else { continue };
            let Ok(colors) = tron_config::parse_theme(&file_text) else { continue };
            themes.push(Theme { name, builtin: false, source: ThemeSource::Loaded(colors), colors: OnceLock::new() });
        }

        let builtin_shaders: HashMap<&str, &'static str> = BUILTIN_SHADERS.iter().copied().collect();
        let mut user_shader_files: HashMap<String, PathBuf> = HashMap::new();
        let mut user_shader_names: Vec<String> = Vec::new();
        if let Some(entries) = paths.as_ref().and_then(|p| std::fs::read_dir(&p.shaders_dir).ok()) {
            for path in entries.filter_map(|e| e.ok().map(|e| e.path())) {
                if path.extension().is_some_and(|e| e == "wgsl")
                    && let Some(stem) = path.file_stem().map(|s| format!("{}.wgsl", s.to_string_lossy()))
                {
                    user_shader_names.push(stem.clone());
                    user_shader_files.insert(stem, path);
                }
            }
            user_shader_names.sort();
            user_shader_names.dedup();
        }

        let mut shaders = Vec::with_capacity(BUILTIN_SHADERS.len() + user_shader_names.len());
        let mut seen_shaders: HashSet<&str> = HashSet::with_capacity(BUILTIN_SHADERS.len());
        for &(file, builtin_src) in BUILTIN_SHADERS {
            if !seen_shaders.insert(file) {
                continue;
            }
            if let Some(path) = user_shader_files.get(file) {
                let source = std::fs::read_to_string(path).ok();
                let (motion, description) = shader_metadata(source.as_deref());
                shaders.push(Shader { file: file.to_owned(), description, builtin: false, motion });
            } else {
                let (motion, description) = shader_metadata(Some(builtin_src));
                shaders.push(Shader { file: file.to_owned(), description, builtin: true, motion });
            }
        }
        for file in user_shader_names {
            if builtin_shaders.contains_key(file.as_str()) {
                continue;
            }
            let source = user_shader_files.get(&file).and_then(|p| std::fs::read_to_string(p).ok());
            let (motion, description) = shader_metadata(source.as_deref());
            shaders.push(Shader { file, description, builtin: false, motion });
        }

        let config = paths.as_ref().and_then(|p| Config::load(p).ok()).unwrap_or_default();
        Self { paths, config, themes, shaders }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_builtin_and_user_themes_and_shaders() {
        let dir = std::env::temp_dir().join(format!("tron-catalog-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let paths = Paths::with_dirs(dir.clone(), dir.join("data"));
        std::fs::create_dir_all(&paths.themes_dir).unwrap();
        std::fs::create_dir_all(&paths.shaders_dir).unwrap();
        std::fs::write(paths.themes_dir.join("paper.toml"), "background = \"#ffffff\"").unwrap();
        std::fs::write(paths.shaders_dir.join("wobble.wgsl"), "// Wobbles.\nfn shade() {}").unwrap();
        let catalog = Catalog::for_paths(Some(paths));
        let paper = catalog.themes.iter().find(|t| t.name == "paper").unwrap();
        assert!(!paper.builtin && paper.colors().background.to_array() == [255, 255, 255]);
        assert!(catalog.themes.iter().any(|t| t.name == "dracula" && t.builtin));
        let crt = catalog.shaders.iter().find(|s| s.file == "crt.wgsl").unwrap();
        assert!(crt.builtin && crt.description.starts_with("CRT look"));
        assert_eq!(catalog.shaders.last().map(|s| s.description.as_str()), Some("Wobbles."));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
