//! Pure helper utilities shared by `main` and unit tests.

use std::collections::VecDeque;
use std::fs::File;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use tron_config::{BindKey, Paths};
use tron_core::Modes;
use tron_font::CellMetrics;
use tron_pty::{Pty, WindowSize};
use winit::cursor::CursorIcon;
use winit::data_transfer::{TypeHint, TypedData};
use winit::event::{ElementState, KeyEvent};
use winit::event_loop::ActiveEventLoop;
use winit::icon::{Icon, RgbaIcon};
use winit::keyboard::{Key, KeyCode, KeyLocation, ModifiersState, NamedKey, PhysicalKey};
#[cfg(not(target_os = "macos"))]
use winit::window::WindowAttributes;
#[cfg(target_os = "macos")]
use winit::window::WindowId;
use winit::window::{Theme as WindowTheme, Window};

use crate::{LOW_POWER_FPS, UNFOCUSED_FPS};

/// A press of `key` with no modifiers, as winit would report it, for bindings
/// that send a key.
pub(crate) fn unmodified_key(key: &BindKey) -> Option<KeyEvent> {
    let (logical, physical, text) = match key {
        BindKey::Char(c) => (Key::Character(c.to_string().into()), KeyCode::Space, Some(c.to_string())),
        BindKey::Named(name) => {
            let (named, code) = match name.as_str() {
                "enter" => (NamedKey::Enter, KeyCode::Enter),
                "tab" => (NamedKey::Tab, KeyCode::Tab),
                "backspace" => (NamedKey::Backspace, KeyCode::Backspace),
                "escape" => (NamedKey::Escape, KeyCode::Escape),
                "insert" => (NamedKey::Insert, KeyCode::Insert),
                "delete" => (NamedKey::Delete, KeyCode::Delete),
                "home" => (NamedKey::Home, KeyCode::Home),
                "end" => (NamedKey::End, KeyCode::End),
                "page_up" => (NamedKey::PageUp, KeyCode::PageUp),
                "page_down" => (NamedKey::PageDown, KeyCode::PageDown),
                "up" => (NamedKey::ArrowUp, KeyCode::ArrowUp),
                "down" => (NamedKey::ArrowDown, KeyCode::ArrowDown),
                "left" => (NamedKey::ArrowLeft, KeyCode::ArrowLeft),
                "right" => (NamedKey::ArrowRight, KeyCode::ArrowRight),
                _ => return None,
            };
            (Key::Named(named), code, None)
        }
    };
    Some(KeyEvent {
        physical_key: PhysicalKey::Code(physical),
        logical_key: logical.clone(),
        text: text.as_deref().map(Into::into),
        location: KeyLocation::Standard,
        state: ElementState::Pressed,
        repeat: false,
        text_with_all_modifiers: text.as_deref().map(Into::into),
        key_without_modifiers: logical,
    })
}

pub(crate) fn bind_key(key: &Key) -> Option<BindKey> {
    match key {
        Key::Character(text) => {
            let mut chars = text.chars();
            let c = chars.next()?;
            chars.next().is_none().then(|| BindKey::Char(c.to_lowercase().next().unwrap_or(c)))
        }
        Key::Named(named) => {
            let function = match named {
                NamedKey::F1 => Some(1),
                NamedKey::F2 => Some(2),
                NamedKey::F3 => Some(3),
                NamedKey::F4 => Some(4),
                NamedKey::F5 => Some(5),
                NamedKey::F6 => Some(6),
                NamedKey::F7 => Some(7),
                NamedKey::F8 => Some(8),
                NamedKey::F9 => Some(9),
                NamedKey::F10 => Some(10),
                NamedKey::F11 => Some(11),
                NamedKey::F12 => Some(12),
                _ => None,
            };
            if let Some(n) = function {
                return Some(BindKey::Named(format!("f{n}")));
            }
            let name = match named {
                NamedKey::Enter => "enter",
                NamedKey::Tab => "tab",
                NamedKey::Backspace => "backspace",
                NamedKey::Escape => "escape",
                NamedKey::Insert => "insert",
                NamedKey::Delete => "delete",
                NamedKey::Home => "home",
                NamedKey::End => "end",
                NamedKey::PageUp => "page_up",
                NamedKey::PageDown => "page_down",
                NamedKey::ArrowUp => "up",
                NamedKey::ArrowDown => "down",
                NamedKey::ArrowLeft => "left",
                NamedKey::ArrowRight => "right",
                _ => return None,
            };
            Some(BindKey::Named(name.to_owned()))
        }
        _ => None,
    }
}

/// Text inserted for dropped data: shell-quoted file paths, or plain text.
pub(crate) fn dropped_text(value: &dyn TypedData) -> Option<String> {
    match value.type_().hint() {
        Some(TypeHint::UriList) => {
            let uris = value.try_as_uris().ok()?;
            let items = match uris.iter().map(|uri| file_uri_path(uri)).collect::<Option<Vec<_>>>() {
                Some(paths) if !paths.is_empty() => paths,
                _ => uris,
            };
            Some(items.iter().map(|item| shell_quote(item)).collect::<Vec<_>>().join(" "))
        }
        _ => value.try_as_string().ok(),
    }
}

#[cfg(target_os = "macos")]
pub(crate) fn window_key(id: WindowId) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    id.hash(&mut hasher);
    hasher.finish()
}

/// Whether an OSC 7 hostname refers to this machine.
pub(crate) fn is_local_host(host: Option<&str>, local_hostname: Option<&str>) -> bool {
    let Some(host) = host.filter(|h| !h.is_empty()) else { return true };
    if host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    let Some(local) = local_hostname.filter(|h| !h.is_empty()) else { return false };
    let host_short = host.split('.').next().unwrap_or(host);
    let local_short = local.split('.').next().unwrap_or(local);
    host.eq_ignore_ascii_case(local) || host_short.eq_ignore_ascii_case(local_short)
}

/// Local path of a `file:` URI with an empty or `localhost` host, `%XX`
/// escapes decoded. `None` for other URIs.
pub(crate) fn file_uri_path(uri: &str) -> Option<String> {
    let rest = uri.strip_prefix("file://")?;
    let path = rest.strip_prefix("localhost").unwrap_or(rest);
    path.starts_with('/').then(|| percent_decode(path))
}

/// Quotes `text` for POSIX shells: single quotes, with `'` written as `'\''`.
pub(crate) fn save_temp_png(bytes: &[u8]) -> io::Result<PathBuf> {
    use std::os::unix::fs::OpenOptionsExt;
    use std::time::{SystemTime, UNIX_EPOCH};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis();
    let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
    let path = std::env::temp_dir().join(format!("tron-paste-{stamp}-{seq}.png"));
    let mut file = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&path)?;
    file.write_all(bytes)?;
    Ok(path)
}

pub(crate) fn shell_quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', "'\\''"))
}

/// Pointer for a CSS cursor name, or one of the common X cursor names. `None`
/// for the default or unknown names.
pub(crate) fn pointer_icon(name: &str) -> Option<CursorIcon> {
    let css = match name {
        "left_ptr" | "arrow" | "top_left_arrow" => "default",
        "hand" | "hand1" | "hand2" | "pointing_hand" => "pointer",
        "xterm" | "ibeam" => "text",
        "watch" => "wait",
        "fleur" => "move",
        "sb_h_double_arrow" => "ew-resize",
        "sb_v_double_arrow" => "ns-resize",
        other => other,
    };
    css.parse().ok()
}

/// A random hex token from the kernel, or from the clock when that fails.
pub(crate) fn random_token() -> String {
    let mut bytes = [0u8; 16];
    if File::open("/dev/urandom").and_then(|mut file| file.read_exact(&mut bytes)).is_err() {
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
        bytes = (nanos ^ u128::from(std::process::id()) << 64).to_le_bytes();
    }
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// How a clicked `path:line[:col]` file link should be launched.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum EditorLaunch {
    /// GUI editor or OS opener spawned detached.
    Detached(Vec<String>),
    /// Terminal editor opened in a new tron window.
    Terminal(Vec<String>),
}

/// Resolves a file link path to an absolute path, expanding `~/` and joining
/// relative paths onto `cwd`. Returns `None` when a relative or `~/` path has no base.
pub(crate) fn resolve_file_path(raw: &str, cwd: Option<&Path>, home: Option<&Path>) -> Option<PathBuf> {
    if let Some(rest) = raw.strip_prefix("~/") {
        return Some(home?.join(rest));
    }
    let path = Path::new(raw);
    if path.is_absolute() { Some(path.to_path_buf()) } else { Some(cwd?.join(path)) }
}

/// Splits a command string into argv words, honoring single quotes, double quotes
/// and backslash escapes outside single quotes.
pub(crate) fn split_command_words(input: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut current = String::new();
    let mut in_word = false;
    let mut quote = None;
    let mut chars = input.chars().peekable();
    while let Some(c) = chars.next() {
        match quote {
            Some('\'') => {
                if c == '\'' {
                    quote = None;
                } else {
                    current.push(c);
                }
            }
            Some('"') => {
                if c == '"' {
                    quote = None;
                } else if c == '\\'
                    && matches!(chars.peek(), Some('"' | '\\'))
                    && let Some(escaped) = chars.next()
                {
                    current.push(escaped);
                } else {
                    current.push(c);
                }
            }
            Some(_) => unreachable!(),
            None => match c {
                '\'' | '"' => {
                    quote = Some(c);
                    in_word = true;
                }
                '\\' => {
                    if let Some(escaped) = chars.next() {
                        current.push(escaped);
                        in_word = true;
                    }
                }
                c if c.is_ascii_whitespace() => {
                    if in_word {
                        words.push(std::mem::take(&mut current));
                        in_word = false;
                    }
                }
                _ => {
                    current.push(c);
                    in_word = true;
                }
            },
        }
    }
    if in_word {
        words.push(current);
    }
    words
}

/// Builds the command to open `path` at `line` (and optional `col`) with `editor`,
/// or falls back to `open_command` with the bare file path when no editor is set.
pub(crate) fn file_editor_command(
    editor: Option<&str>,
    open_command: &str,
    path: &Path,
    line: u32,
    col: Option<u32>,
) -> EditorLaunch {
    let path_str = path.to_string_lossy().into_owned();
    let Some(mut words) = editor.map(split_command_words).filter(|w| !w.is_empty()) else {
        return EditorLaunch::Detached(vec![open_command.to_owned(), path_str]);
    };
    let name =
        Path::new(&words[0]).file_name().and_then(|n| n.to_str()).map(str::to_ascii_lowercase).unwrap_or_default();
    let is_tui = matches!(
        name.as_str(),
        "vi" | "vim" | "nvim" | "nano" | "hx" | "helix" | "micro" | "kak" | "joe" | "jed" | "pico" | "mg" | "fresh"
    ) || (name == "emacs"
        && words[1..].iter().any(|a| matches!(a.as_str(), "-nw" | "--no-window-system")))
        || (name == "emacsclient" && words[1..].iter().any(|a| matches!(a.as_str(), "-t" | "-nw" | "--tty")));

    let has_template = words[1..].iter().any(|a| a.contains("{path}") || a.contains("{line}") || a.contains("{col}"));
    if has_template {
        let line_s = line.to_string();
        let col_s = col.unwrap_or(1).to_string();
        let mut had_path = false;
        for arg in &mut words[1..] {
            if arg.contains("{path}") {
                had_path = true;
            }
            *arg = arg.replace("{path}", &path_str).replace("{line}", &line_s).replace("{col}", &col_s);
        }
        if !had_path {
            words.push(path_str);
        }
    } else {
        let colon = match col {
            Some(c) => format!("{path_str}:{line}:{c}"),
            None => format!("{path_str}:{line}"),
        };
        match name.as_str() {
            "code" | "code-insiders" | "codium" | "cursor" | "windsurf" | "antigravity" => {
                if !words[1..].iter().any(|a| matches!(a.as_str(), "--goto" | "-g")) {
                    words.push("--goto".into());
                }
                words.push(colon);
            }
            "zed" | "zeditor" | "subl" | "sublime_text" | "mate" | "fleet" | "hx" | "helix" | "micro" | "fresh" => {
                words.push(colon);
            }
            "nvim" | "vim" | "gvim" | "mvim" | "neovide" => {
                words.push(match col {
                    Some(c) => format!("+call cursor({line},{c})"),
                    None => format!("+{line}"),
                });
                words.push("--".into());
                words.push(path_str);
            }
            "vi" | "joe" | "jed" | "pico" | "mg" => {
                words.push(format!("+{line}"));
                words.push(path_str);
            }
            "nano" => {
                words.push(match col {
                    Some(c) => format!("+{line},{c}"),
                    None => format!("+{line}"),
                });
                words.push("--".into());
                words.push(path_str);
            }
            "kak" => {
                words.push(match col {
                    Some(c) => format!("+{line}:{c}"),
                    None => format!("+{line}"),
                });
                words.push("--".into());
                words.push(path_str);
            }
            "emacs" | "emacsclient" => {
                words.push(match col {
                    Some(c) => format!("+{line}:{c}"),
                    None => format!("+{line}"),
                });
                words.push(path_str);
            }
            "kate" => {
                words.push("-l".into());
                words.push(line.to_string());
                if let Some(c) = col {
                    words.push("-c".into());
                    words.push(c.to_string());
                }
                words.push(path_str);
            }
            "idea" | "goland" | "pycharm" | "rustrover" | "clion" | "webstorm" | "rubymine" | "phpstorm" | "rider"
            | "datagrip" | "studio" => {
                words.push("--line".into());
                words.push(line.to_string());
                if let Some(c) = col {
                    words.push("--column".into());
                    words.push(c.to_string());
                }
                words.push(path_str);
            }
            _ => words.push(path_str),
        }
    }
    if is_tui { EditorLaunch::Terminal(words) } else { EditorLaunch::Detached(words) }
}

/// Runs a program without waiting for it, reaping it on a helper thread.
pub(crate) fn spawn_detached(mut command: Command) {
    command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    match command.spawn() {
        Ok(mut child) => {
            thread::spawn(move || {
                let _ = child.wait();
            });
        }
        Err(error) => log::error!("failed to run {:?}: {error}", command.get_program()),
    }
}

/// Whether the event loop runs natively on Wayland, where `pre_present_notify`
/// paces redraws to the compositor's frame callback.
#[cfg(not(target_os = "macos"))]
pub(crate) fn is_wayland(event_loop: &dyn ActiveEventLoop) -> bool {
    use winit::platform::wayland::ActiveEventLoopExtWayland;
    event_loop.is_wayland()
}

#[cfg(target_os = "macos")]
pub(crate) fn is_wayland(_event_loop: &dyn ActiveEventLoop) -> bool {
    false
}

/// Names the window after the desktop entry (Wayland app id, X11 `WM_CLASS`), so
/// launchers, task bars and desktop search match windows to it and show its icon.
#[cfg(not(target_os = "macos"))]
pub(crate) fn with_app_id(attributes: WindowAttributes, event_loop: &dyn ActiveEventLoop) -> WindowAttributes {
    use winit::platform::wayland::{ActiveEventLoopExtWayland, WindowAttributesWayland};
    use winit::platform::x11::{ActiveEventLoopExtX11, WindowAttributesX11};
    const APP_ID: &str = "dev.tron.Terminal";
    if event_loop.is_wayland() {
        attributes.with_platform_attributes(Box::new(WindowAttributesWayland::default().with_name(APP_ID, "tron")))
    } else if event_loop.is_x11() {
        attributes.with_platform_attributes(Box::new(WindowAttributesX11::default().with_name(APP_ID, "tron")))
    } else {
        attributes
    }
}

/// Decodes `%XX` escapes in paths reported through OSC 7 or dropped as `file:` URIs.
pub(crate) fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Some(value) =
                std::str::from_utf8(&bytes[i + 1..i + 3]).ok().and_then(|h| u8::from_str_radix(h, 16).ok())
        {
            out.push(value);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub(crate) fn resolve_config_path(raw: &str, paths: Option<&Paths>) -> PathBuf {
    if let Some(rest) = raw.strip_prefix("~/")
        && let Some(home) = std::env::var_os("HOME")
    {
        return PathBuf::from(home).join(rest);
    }
    let path = PathBuf::from(raw);
    match paths {
        Some(paths) if path.is_relative() => paths.config_dir.join(path),
        _ => path,
    }
}

/// Light or dark window decorations for a background color, so the title text
/// contrasts with the terminal drawn under a transparent title bar.
pub(crate) fn window_theme([r, g, b]: [u8; 3]) -> WindowTheme {
    let luma = 0.299 * f32::from(r) + 0.587 * f32::from(g) + 0.114 * f32::from(b);
    if luma < 128.0 { WindowTheme::Dark } else { WindowTheme::Light }
}

/// Physical pixels at the top of the surface covered by window decorations: the
/// transparent macOS title bar (see `macos::window_attributes`), zero elsewhere
/// and in full screen.
pub(crate) fn top_inset(window: &dyn Window) -> f32 {
    window.safe_area().top as f32
}

pub(crate) fn padding(padding: (u16, u16), scale_factor: f64) -> [f32; 2] {
    let scale = scale_factor as f32;
    [f32::from(padding.0) * scale, f32::from(padding.1) * scale]
}

/// Smooth blink opacity over a `2 * interval` cycle: holds solid, eases down,
/// rests briefly hidden, then eases back up.
pub(crate) fn fade_blink_alpha(elapsed: Duration, interval: Duration) -> f32 {
    let half = interval.as_secs_f32().max(0.05);
    let cycle = half * 2.0;
    let phase = (elapsed.as_secs_f32() % cycle) / cycle;
    let smooth = |t: f32| {
        let t = t.clamp(0.0, 1.0);
        t * t * (3.0 - 2.0 * t)
    };
    if phase < 0.4 {
        1.0
    } else if phase < 0.7 {
        1.0 - smooth((phase - 0.4) / 0.3)
    } else if phase < 0.8 {
        0.0
    } else {
        smooth((phase - 0.8) / 0.2)
    }
}

/// Time until the smooth blink opacity changes again, and whether it is currently
/// mid-transition (requiring vsync cadence) rather than resting on a flat hold.
pub(crate) fn fade_blink_next_wake(
    elapsed: Duration,
    interval: Duration,
    frame_interval: Duration,
) -> (Duration, bool) {
    // Exact integer nanoseconds: avoids float remainder drift and `from_secs_f64` edge cases.
    // Cycle is `2 * half` where `half = max(interval, 50 ms)`.
    // Hold solid: `[0, 0.4 * cycle)`, fade down: `[0.4, 0.7)`,
    // hold hidden: `[0.7, 0.8)`, fade up: `[0.8, 1.0)`.
    let half_ns = interval.as_nanos().max(50_000_000);
    let cycle_ns = half_ns.saturating_mul(2);
    let pos_ns = elapsed.as_nanos() % cycle_ns;
    // Compare `pos * 10` against `4 * cycle`, `7 * cycle`, `8 * cycle` to avoid division rounding.
    let solid_end = (cycle_ns / 10).saturating_mul(4);
    let fade_down_end = (cycle_ns / 10).saturating_mul(7);
    let hidden_end = (cycle_ns / 10).saturating_mul(8);
    let remaining_ns = if pos_ns < solid_end {
        solid_end - pos_ns
    } else if pos_ns < fade_down_end {
        return (frame_interval, true);
    } else if pos_ns < hidden_end {
        hidden_end - pos_ns
    } else {
        return (frame_interval, true);
    };
    let until_fade = Duration::from_nanos(remaining_ns.min(u128::from(u64::MAX)) as u64);
    let delay = until_fade.max(frame_interval);
    (delay, delay <= frame_interval)
}

/// Returns true for keys that typically submit a command or clear/reset the prompt.
pub(crate) fn is_cursor_reset_key(key: &Key, bytes: &[u8]) -> bool {
    matches!(key, Key::Named(NamedKey::Enter)) || matches!(bytes, [0x03] | [0x04] | [0x0c])
}

/// Coalesce multi-byte redraws and CR/LF sequences, while letting 1-2 byte key
/// echoes wake the renderer immediately.
pub(crate) fn should_coalesce_pty(batch: &[u8]) -> bool {
    batch.len() >= 3 || batch.iter().any(|&b| b == b'\r' || b == b'\n')
}

/// Cell heights of trackpad scroll (`PixelDelta`) per discrete mouse-wheel report.
/// Mouse-tracking apps (tmux, vim, less) scroll 3-5 lines per wheel click, so
/// dividing by 3 matches native scroll speed and avoids flooding the PTY.
pub(crate) const MOUSE_WHEEL_PIXEL_DIVISOR: f32 = 3.0;

/// Maximum discrete mouse-wheel reports emitted from a single wheel event.
/// Kept at 1 so tmux's libevent loop flushes `tty->out` between scroll steps
/// instead of stacking multiple redraws past `TTY_BLOCK_START`.
pub(crate) const MAX_MOUSE_WHEEL_BURST: usize = 1;

/// Minimum spacing between precise (trackpad) mouse-wheel reports sent to
/// mouse-tracking apps. 60 Hz displays (~16.6 ms) emit every frame (300 lines/s
/// in tmux), while 120 Hz trackpads and back-to-back finger/momentum transitions
/// never double-fire into tmux's `TTY_BLOCK_START` threshold.
pub(crate) const MOUSE_WHEEL_MIN_INTERVAL: Duration = Duration::from_millis(12);

/// Returns whether a mouse-wheel report should be emitted now. Discrete notched
/// wheels always emit; precise trackpad streams apply closed-loop backpressure
/// while the app holds synchronized output (`?2026h`) and pace to at most one
/// report per [`MOUSE_WHEEL_MIN_INTERVAL`].
pub(crate) fn can_emit_mouse_wheel(
    precise: bool,
    sync_blocked: bool,
    last_sent: Option<Instant>,
    now: Instant,
) -> bool {
    if !precise {
        return true;
    }
    if sync_blocked {
        return false;
    }
    last_sent.is_none_or(|at| now.saturating_duration_since(at) >= MOUSE_WHEEL_MIN_INTERVAL)
}

/// Locks diagonal scroll deltas (such as macOS trackpad jitter) to the dominant
/// axis so vertical swipes never emit spurious horizontal wheel events.
pub(crate) fn dominant_scroll_axis(dx: f32, dy: f32) -> (f32, f32) {
    if dy.abs() >= dx.abs() { (0.0, dy) } else { (dx, 0.0) }
}

/// Accumulates scroll `delta` into whole discrete wheel ticks for mouse-tracking
/// apps, scaling trackpad pixel deltas to notch units, resetting on direction
/// reversal, and capping per-event bursts to [`MAX_MOUSE_WHEEL_BURST`].
/// Returns `(direction_sign, count)` where `direction_sign` is `+1` or `-1`.
pub(crate) fn accumulate_mouse_wheel(accumulator: &mut f32, delta: f32, precise: bool) -> Option<(i8, usize)> {
    let scaled = if precise { delta / MOUSE_WHEEL_PIXEL_DIVISOR } else { delta };
    if scaled == 0.0 {
        return None;
    }
    if (*accumulator > 0.0 && scaled < 0.0) || (*accumulator < 0.0 && scaled > 0.0) {
        *accumulator = 0.0;
    }
    *accumulator += scaled;
    let whole = accumulator.trunc();
    *accumulator -= whole;
    if whole == 0.0 {
        return None;
    }
    let dir = if whole > 0.0 { 1 } else { -1 };
    let count = (whole.abs() as usize).min(MAX_MOUSE_WHEEL_BURST);
    Some((dir, count))
}

/// `[shader] pause_after` in seconds, 0 for never.
pub(crate) fn pause_after(seconds: u32) -> Option<Duration> {
    (seconds > 0).then(|| Duration::from_secs(u64::from(seconds)))
}

/// System power and thermal throttling policy for continuous animations.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
#[allow(dead_code)]
pub(crate) enum PowerState {
    #[default]
    Normal,
    /// Low Power Mode or serious thermal pressure: cap ambient animations.
    Conserve,
    /// Critical thermal pressure: pause ambient animations.
    Pause,
}

/// Desired `CADisplayLink` cadence for a macOS window.
#[derive(Copy, Clone, Debug, Default, PartialEq)]
pub(crate) enum DisplayLinkMode {
    /// No continuous frames needed; link stays paused so macOS can enter App Nap.
    #[default]
    Paused,
    /// Hardware vsync at the display's native rate, requesting up to `max_hz`.
    Native(f32),
    /// Fixed lower cadence in Hz (ambient shaders, unfocused, or Low Power Mode).
    Rate(f32),
}

/// Converts a `CADisplayLink` frame step (`targetTimestamp - timestamp`, in seconds)
/// into a display frame interval when it falls within [`FRAME_GAP_RANGE`].
#[allow(dead_code)]
pub(crate) fn display_link_interval(step_secs: f64) -> Option<Duration> {
    if !step_secs.is_finite() || step_secs <= 0.0 {
        return None;
    }
    let ms = (step_secs * 1000.0) as f32;
    FRAME_GAP_RANGE.contains(&ms).then(|| Duration::from_secs_f64(step_secs))
}

/// Picks the `CADisplayLink` mode after a frame finishes rendering.
#[allow(dead_code)]
pub(crate) fn choose_display_link_mode(
    occluded: bool,
    want_native: bool,
    ambient: bool,
    ambient_interval: Duration,
    frame_interval: Duration,
    fastest_frame: Duration,
) -> DisplayLinkMode {
    if occluded {
        return DisplayLinkMode::Paused;
    }
    if want_native || (ambient && ambient_interval <= frame_interval) {
        let max_hz = (1.0 / fastest_frame.as_secs_f64()).round().clamp(120.0, 240.0) as f32;
        DisplayLinkMode::Native(max_hz)
    } else if ambient {
        let hz = (1.0 / ambient_interval.as_secs_f64()).round().clamp(1.0, 240.0) as f32;
        DisplayLinkMode::Rate(hz)
    } else {
        DisplayLinkMode::Paused
    }
}

/// Time between frames of continuous shader animations: the display's rate for
/// `fps` 0, otherwise `fps` frames per second, capped by [`LOW_POWER_FPS`] under
/// power/thermal conservation and [`UNFOCUSED_FPS`] without focus, and never
/// faster than the display.
pub(crate) fn animation_interval(fps: u32, focused: bool, power: PowerState, frame_interval: Duration) -> Duration {
    let fps = match (fps, power) {
        (0, PowerState::Conserve) => LOW_POWER_FPS,
        (0, _) => return frame_interval,
        (fps, PowerState::Conserve) => fps.min(LOW_POWER_FPS),
        (fps, _) => fps,
    };
    let fps = if focused { fps } else { fps.min(UNFOCUSED_FPS) };
    Duration::from_secs_f64(1.0 / f64::from(fps)).max(frame_interval)
}

/// The overlay scrollbar thumb's top and height for a track from `track.0` to
/// `track.1`: as tall as the visible share of the history, at least `min_height`,
/// and at the bottom when the view shows the newest lines. `None` without history.
/// The window title: the one a program set, else `directory` with the home
/// directory written as `~`, else `default`, the `title` setting.
pub(crate) fn window_title(
    program: Option<&str>,
    directory: Option<&Path>,
    home: Option<&Path>,
    default: &str,
) -> String {
    if let Some(title) = program {
        return title.to_owned();
    }
    let Some(directory) = directory else { return default.to_owned() };
    match home.and_then(|home| directory.strip_prefix(home).ok()) {
        Some(rest) if rest.as_os_str().is_empty() => "~".to_owned(),
        Some(rest) => format!("~/{}", rest.display()),
        None => directory.display().to_string(),
    }
}

/// How much of the distance left a smooth scroll covers in `elapsed` seconds, when
/// it settles in `settle`. The same share of what is left every second, so the ease
/// looks the same at any frame rate; five time constants land within a percent of
/// the target. A settle time of zero follows the input without easing.
pub(crate) fn ease_step(elapsed: f32, settle: f32) -> f32 {
    if settle <= 0.0 || elapsed <= 0.0 {
        return 1.0;
    }
    (1.0 - (-elapsed * 5.0 / settle).exp()).clamp(0.0, 1.0)
}

/// Default size of the inspector window in logical pixels.
pub(crate) const INSPECTOR_SIZE: (u32, u32) = (1000, 720);

/// How many frame and throughput samples the inspector graphs keep.
pub(crate) const INSPECT_SAMPLES: usize = tron_inspect::HISTORY;

/// How long one throughput sample covers, whatever rate the window draws at.
pub(crate) const INSPECT_SAMPLE: Duration = Duration::from_millis(100);

/// How many key presses the inspector lists.
pub(crate) const INSPECT_KEYS: usize = 24;

/// Longer than this between frames is the window resting, not a slow frame.
pub(crate) const IDLE_FRAME_MS: f32 = 250.0;

pub(crate) fn push_sample(samples: &mut VecDeque<f32>, value: f32) {
    if samples.len() == INSPECT_SAMPLES {
        samples.pop_front();
    }
    samples.push_back(value);
}

pub(crate) fn push_key(keys: &mut VecDeque<tron_inspect::KeyRecord>, key: tron_inspect::KeyRecord) {
    if keys.len() == INSPECT_KEYS {
        keys.pop_front();
    }
    keys.push_back(key);
}

/// Modifier keys held, as a binding would be written.
pub(crate) fn held_modifiers(modifiers: ModifiersState, hyper: bool) -> String {
    let held = [
        (modifiers.control_key(), "ctrl"),
        (modifiers.alt_key(), "alt"),
        (modifiers.shift_key(), "shift"),
        (modifiers.meta_key(), "super"),
        (hyper, "hyper"),
    ];
    held.iter().filter(|(held, _)| *held).map(|(_, name)| *name).collect::<Vec<_>>().join("+")
}

/// Bytes as they would be written in a configuration file.
pub(crate) fn escape_bytes(bytes: &[u8]) -> String {
    bytes
        .iter()
        .map(|&byte| match byte {
            0x1b => "\\e".to_owned(),
            b'\r' => "\\r".to_owned(),
            b'\n' => "\\n".to_owned(),
            b'\t' => "\\t".to_owned(),
            0x20..=0x7e => (byte as char).to_string(),
            _ => format!("\\x{byte:02x}"),
        })
        .collect()
}

/// What the application reads of the mouse.
pub(crate) fn mouse_reporting_name(modes: Modes) -> &'static str {
    match modes {
        _ if modes.contains(Modes::MOUSE_ANY) => "any event",
        _ if modes.contains(Modes::MOUSE_BUTTON) => "buttons and drags",
        _ if modes.contains(Modes::MOUSE_NORMAL) => "buttons",
        _ if modes.contains(Modes::MOUSE_X10) => "presses (X10)",
        _ => "off",
    }
}

/// The modes the inspector lists, with what each one does.
pub(crate) fn modes_report(modes: Modes) -> Vec<tron_inspect::Mode> {
    const LISTED: &[(Modes, &str, &str)] = &[
        (Modes::AUTOWRAP, "autowrap", "Text continues on the next line at the right edge (DECAWM)"),
        (Modes::ORIGIN, "origin", "Cursor addressing is relative to the scroll region (DECOM)"),
        (Modes::INSERT, "insert", "Printed characters push the rest of the line right (IRM)"),
        (Modes::LINEFEED_NEWLINE, "newline", "A line feed also returns to column one (LNM)"),
        (Modes::CURSOR_VISIBLE, "cursor", "The cursor is shown (DECTCEM)"),
        (Modes::CURSOR_BLINK, "cursor blink", "The application asked the cursor to blink"),
        (Modes::APP_CURSOR, "app cursor", "Arrow keys send application sequences (DECCKM)"),
        (Modes::APP_KEYPAD, "app keypad", "The keypad sends application sequences (DECNKM)"),
        (Modes::BRACKETED_PASTE, "bracketed paste", "Pasted text is wrapped in markers"),
        (Modes::FOCUS_EVENTS, "focus events", "Focus and blur are reported to the application"),
        (Modes::ALTERNATE_SCROLL, "alternate scroll", "The wheel sends arrow keys on the alternate screen"),
        (Modes::MOUSE_SGR, "mouse SGR", "Mouse reports use the SGR encoding (1006)"),
        (Modes::MOUSE_SGR_PIXELS, "mouse pixels", "Mouse reports carry pixels instead of cells (1016)"),
        (Modes::SYNC_OUTPUT, "synchronized", "Output is held until the application ends the update (2026)"),
        (Modes::REVERSE_VIDEO, "reverse video", "Foreground and background are swapped (DECSCNM)"),
        (Modes::GRAPHEME_CLUSTERS, "grapheme clusters", "Width is measured per cluster (2027)"),
        (Modes::COLOR_SCHEME_UPDATES, "color scheme", "Light and dark changes are reported (2031)"),
        (Modes::ALLOW_COLUMN_SWITCH, "column switch", "DECCOLM may change the column count (40)"),
    ];
    LISTED.iter().map(|&(flag, name, help)| tron_inspect::Mode { name, help, on: modes.contains(flag) }).collect()
}

/// The command running in the window, the shell itself when nothing else runs.
pub(crate) fn foreground_command(pty: &Pty) -> String {
    let pid = tron_pty::terminal_foreground(pty.child_id()).unwrap_or_else(|| pty.child_id());
    tron_pty::process_args(pid)
        .filter(|args| !args.is_empty())
        .map(|args| args.join(" "))
        .unwrap_or_else(|| "shell".to_owned())
}

pub(crate) fn scrollbar_thumb(
    track: (f32, f32),
    rows: usize,
    scrollback: usize,
    offset: f32,
    min_height: f32,
) -> Option<(f32, f32)> {
    if scrollback == 0 {
        return None;
    }
    let length = (track.1 - track.0).max(0.0);
    let height = (length * rows as f32 / (rows + scrollback) as f32).max(min_height).min(length);
    let position = 1.0 - offset.clamp(0.0, scrollback as f32) / scrollback as f32;
    Some((track.0 + (length - height) * position, height))
}

/// Highest refresh rate any connected monitor supports, in hertz.
pub(crate) fn max_refresh_rate(event_loop: &dyn ActiveEventLoop) -> Option<u32> {
    event_loop
        .available_monitors()
        .flat_map(|monitor| monitor.video_modes().chain(monitor.current_video_mode()))
        .filter_map(|mode| mode.refresh_rate_millihertz())
        .map(|millihertz| millihertz.get().div_ceil(1000))
        .max()
}

/// One frame of the display the window is on. Wayland does not tell a surface
/// which output it is on until it is mapped, and winit reports none, so the
/// fastest connected monitor stands in: too fast only costs frames the
/// compositor drops, while too slow caps the window below its display.
/// [`Session::learn_frame_interval`] corrects it from the frames that follow.
pub(crate) fn frame_interval(window: &dyn Window, fastest: Option<u32>) -> Duration {
    let from_monitor = window
        .current_monitor()
        .and_then(|monitor| monitor.current_video_mode())
        .and_then(|mode| mode.refresh_rate_millihertz())
        .map(|mhz| Duration::from_secs_f64(1000.0 / f64::from(mhz.get())));
    let from_fastest = fastest.filter(|hertz| *hertz > 0).map(|hertz| Duration::from_secs_f64(1.0 / f64::from(hertz)));
    from_monitor.or(from_fastest).unwrap_or(Duration::from_micros(16_667))
}

/// Milliseconds between frames, from the shortest to the longest a display is
/// likely to have: 240 Hz to 24 Hz.
pub(crate) const FRAME_GAP_RANGE: std::ops::Range<f32> = 4.0..42.0;

/// Whether a frame asked for now would be drawn before the display can show it.
/// Half a frame of slack keeps the jitter of compositor-paced redraws from pushing
/// every other frame to the next display refresh, while a mouse reporting a
/// thousand times a second still waits its turn.
pub(crate) fn too_early(now: Instant, next_frame: Instant, interval: Duration) -> bool {
    next_frame.saturating_duration_since(now) > interval / 2
}

/// How far back the frame rate is measured: the frames of the last second.
pub(crate) const FRAME_RATE_WINDOW: Duration = Duration::from_secs(1);

/// The rate the window is drawing at, from the middle frame of the last second.
/// None while it drew nothing in that second.
///
/// The middle one, not the average: a window that wakes for one frame after
/// resting carries a gap far longer than the others, and an average of it drifts
/// down frame by frame as the quicker ones age out of the second.
pub(crate) fn frame_rate(frames: &VecDeque<(Instant, f32)>, now: Instant) -> Option<f32> {
    let mut recent: Vec<f32> = frames
        .iter()
        .filter(|(at, _)| now.saturating_duration_since(*at) <= FRAME_RATE_WINDOW)
        .map(|&(_, ms)| ms)
        .filter(|ms| *ms > 0.0)
        .collect();
    if recent.is_empty() {
        return None;
    }
    recent.sort_by(f32::total_cmp);
    Some(1000.0 / recent[recent.len() / 2])
}

/// How far the frames must differ before the window believes it was moved to
/// another display: 144 Hz to 120 Hz is 1.2, and jitter never reaches it.
pub(crate) const SLOWER_DISPLAY: f32 = 1.2;

/// How long the learned rate holds before the fastest monitor's is tried again.
/// A window that did not move is drawn a little ahead of its display for the
/// frames that takes, so this is rare.
pub(crate) const FRAME_PROBE: Duration = Duration::from_secs(30);

/// Gaps kept to learn the display's rate from, about a second of drawing.
pub(crate) const FRAME_GAPS: usize = 60;

/// The rate the window is really drawn at, from the quickest of the gaps between
/// its frames. Returns none until enough of them arrived.
///
/// Wayland delivers a redraw when the compositor is ready for the next frame, so
/// the gaps between frames drawn one after another are the display's, whichever
/// monitor the window was moved to. Gaps outside [`FRAME_GAP_RANGE`] are a window
/// that rested or a display slower than any of these, and are left out.
///
/// The tenth quickest, not the middle one: a window is never drawn faster than
/// the rate it learned, so every gap carries the slack of the frame before it.
/// Learning from the middle would add that slack to the rate each time and creep
/// toward drawing once a second.
pub(crate) fn learned_frame_interval(gaps: &VecDeque<f32>) -> Option<Duration> {
    let mut drawn: Vec<f32> = gaps.iter().copied().filter(|gap| FRAME_GAP_RANGE.contains(gap)).collect();
    if drawn.len() < FRAME_GAPS / 2 {
        return None;
    }
    drawn.sort_by(f32::total_cmp);
    Some(Duration::from_secs_f32(drawn[drawn.len() / 10] / 1000.0))
}

pub(crate) fn window_size(cols: usize, rows: usize, metrics: CellMetrics) -> WindowSize {
    let clamp = |v: usize| v.min(usize::from(u16::MAX)) as u16;
    WindowSize {
        cols: clamp(cols),
        rows: clamp(rows),
        cell_width: clamp(metrics.width as usize),
        cell_height: clamp(metrics.height as usize),
    }
}

/// The app icon, for compositors that take it from the window, like KDE Plasma
/// on Wayland and X11 window managers. Others find it through the desktop entry.
pub(crate) fn window_icon() -> Option<Icon> {
    static DECODED: std::sync::OnceLock<Option<(Vec<u8>, u32, u32)>> = std::sync::OnceLock::new();
    let (rgba, width, height) = DECODED
        .get_or_init(|| {
            const PNG: &[u8] = include_bytes!("../../../dist/dev.tron.Terminal.png");
            let mut reader = png::Decoder::new(std::io::Cursor::new(PNG)).read_info().ok()?;
            let mut rgba = vec![0; reader.output_buffer_size()?];
            let info = reader.next_frame(&mut rgba).ok()?;
            if info.color_type != png::ColorType::Rgba || info.bit_depth != png::BitDepth::Eight {
                return None;
            }
            rgba.truncate(info.buffer_size());
            Some((rgba, info.width, info.height))
        })
        .as_ref()?;
    RgbaIcon::new(rgba.clone(), *width, *height).ok().map(Icon::from)
}

#[cfg(kani)]
mod kani_proofs {
    use super::*;

    /// Proves `dominant_scroll_axis` never emits both axes simultaneously for any finite input.
    #[kani::proof]
    fn dominant_scroll_axis_is_orthogonal() {
        let dx: f32 = kani::any();
        let dy: f32 = kani::any();
        kani::assume(dx.is_finite() && dy.is_finite());
        let (ox, oy) = dominant_scroll_axis(dx, dy);
        assert!(ox == 0.0 || oy == 0.0);
    }

    /// Proves `accumulate_mouse_wheel` always caps burst count to `1..=MAX_MOUSE_WHEEL_BURST`.
    #[kani::proof]
    fn accumulate_mouse_wheel_is_bounded() {
        let mut acc: f32 = kani::any();
        let delta: f32 = kani::any();
        let precise: bool = kani::any();
        kani::assume(acc.is_finite() && acc.abs() < 1.0);
        kani::assume(delta.is_finite() && delta.abs() <= 1000.0);
        if let Some((dir, count)) = accumulate_mouse_wheel(&mut acc, delta, precise) {
            assert!(dir == 1 || dir == -1);
            assert!((1..=MAX_MOUSE_WHEEL_BURST).contains(&count));
        }
    }

    /// Proves `fade_blink_next_wake` never panics and always advances by at least `frame_interval`.
    #[kani::proof]
    fn fade_blink_next_wake_is_bounded_and_never_panics() {
        let elapsed_ms: u64 = kani::any();
        let interval_ms: u64 = kani::any();
        let frame_ms: u64 = kani::any();
        kani::assume(elapsed_ms <= 60_000);
        kani::assume((50..=5_000).contains(&interval_ms));
        kani::assume((1..=100).contains(&frame_ms));
        let frame = Duration::from_millis(frame_ms);
        let (delay, vsync) =
            fade_blink_next_wake(Duration::from_millis(elapsed_ms), Duration::from_millis(interval_ms), frame);
        assert!(delay >= frame);
        if delay > frame {
            assert!(!vsync);
        }
    }
}
