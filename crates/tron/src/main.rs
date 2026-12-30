//! tron: a GPU accelerated terminal emulator.

mod accessibility;
mod cli;
mod clipboard;
mod harness;
mod helpers;
mod launcher;
#[cfg(target_os = "macos")]
mod macos;
mod menu;
mod panel;
mod terminfo;
mod tmux_control;
mod update;

use std::cell::OnceCell;
use std::collections::{HashMap, VecDeque};
use std::fs::File;
use std::io::{self, Read};
use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::Context;
use libtron::winit_adapter::{input, mouse};
use parking_lot::{Mutex, MutexGuard};
use winit::application::ApplicationHandler;
use winit::cursor::CursorIcon;
use winit::data_transfer::{DataTransferId, TypeHint, TypedData};
use winit::dpi::{LogicalSize, PhysicalPosition, PhysicalSize};
use winit::event::{
    ButtonSource, ElementState, Ime, KeyEvent, MouseButton, MouseScrollDelta, StartCause, TouchPhase, WindowEvent,
};
use winit::event_loop::{ActiveEventLoop, AsyncRequestSerial, ControlFlow, DndAction, EventLoop, EventLoopProxy};
use winit::keyboard::{Key, ModifiersState, NamedKey};
use winit::window::{
    ImeCapabilities, ImeEnableRequest, ImeRequest, ImeRequestData, Theme as WindowTheme, UserAttentionType, Window,
    WindowAttributes, WindowId,
};

use tron_config::{
    Action, Animation, Bell, BindKey, Binding, Blinking, Config, KeyCombo, NotifyMode, Osc52, Paths, Watcher,
};
use tron_core::{
    CursorShape, FileLink, InteractionMode, LinkMatch, Modes, NotifyWhen, Palette, Parser, Progress, SearchCase,
    SearchMatch, SearchMatcher, SearchOptions, Selection, SelectionKind, SelectionRange, ShadingMode, Snapshot,
    TermEvent, Terminal, ViewportCursor,
};
use tron_font::FontSystem;
use tron_inspect::Inspector;
use tron_pty::{Pty, PtyPipe, SpawnOptions, SyncHandoff};
use tron_render::{
    BackgroundImageData, BackgroundImageFit, GlowLine, Gpu, LinkHighlight, Overlay, PostShader, Renderer, Scrollbar,
    Streak, Theme,
};

use clipboard::Clipboard;
use helpers::*;

/// Delay before re-checking a frame held back by synchronized output.
const SYNC_POLL: Duration = Duration::from_millis(8);
/// Brief wait on a vsync frame for an in-flight `?2026h ... ?2026l` block to close.
const SYNC_WAIT: Duration = Duration::from_millis(3);
/// Maximum time the parser waits at a `?2026l` boundary for the UI to snapshot.
const SYNC_HANDOFF_CAP: Duration = Duration::from_millis(4);
/// Window to coalesce multi-chunk shell/tmux/ssh redraws without delaying 1-2 byte key echo.
const PTY_COALESCE: Duration = Duration::from_millis(3);
const PTY_COALESCE_CAP: Duration = Duration::from_millis(8);
/// Suppress cursor glide after submit/reset keys so prompt redraws snap cleanly across ssh/tmux.
const CURSOR_SNAP_AFTER_SUBMIT: Duration = Duration::from_millis(250);
/// Delay before retrying a frame skipped because the GPU was still busy.
const GPU_BUSY_POLL: Duration = Duration::from_millis(2);
/// Maximum time between clicks of a double or triple click.
const MULTI_CLICK: Duration = Duration::from_millis(400);
/// Debug aid: a token accepted for startup screen commands in any session.
const DEBUG_STARTUP_TOKEN_ENV: &str = "TRON_DEBUG_STARTUP_TOKEN";
/// Longest the startup screen's shader may run without being turned off.
/// The startup screen sends a keepalive every second; this long without one ends its shader.
const STARTUP_SHADER_IDLE: Duration = Duration::from_secs(5);
/// How long configuration errors stay on screen.
const CONFIG_ERROR_TIME: Duration = Duration::from_secs(15);
/// Duration of the visual bell flash.
const FLASH: Duration = Duration::from_millis(150);
/// Frame rate of continuous shader animations while the window has no focus.
pub(crate) const UNFOCUSED_FPS: u32 = 10;
/// Cap on continuous shader animations under macOS Low Power Mode or serious thermal state.
pub(crate) const LOW_POWER_FPS: u32 = 15;

#[cfg(target_os = "macos")]
fn power_state() -> PowerState {
    macos::power_state()
}

#[cfg(not(target_os = "macos"))]
fn power_state() -> PowerState {
    PowerState::Normal
}
/// How long the overlay scrollbar stays after scrolling stops, and how long it fades.
const SCROLLBAR_VISIBLE: Duration = Duration::from_millis(900);
const SCROLLBAR_FADE: Duration = Duration::from_millis(250);
/// How long the fades at the grid's top and bottom edges take to come and go.
const EDGE_FADE: Duration = Duration::from_millis(180);
/// How often the shell's directory is read for the folder icon beside the title.
#[cfg(target_os = "macos")]
const REPRESENTED_DIRECTORY_POLL: Duration = Duration::from_millis(500);
/// Minimum interval between `tcgetattr` password-prompt checks during continuous output.
const PASSWORD_PROMPT_POLL: Duration = Duration::from_millis(150);
/// Target batch size drained per lock acquisition by the non-blocking PTY reader.
const PTY_DRAIN_TARGET: usize = 32 << 10;
/// Most bytes read from the pty that may wait for the parser. Past this the
/// reader stops reading, so the shell's writes block instead of piling up
/// output that Ctrl+C could no longer stop.
const INBOX_LIMIT: usize = 1 << 20;
/// Most bytes parsed while holding the terminal lock, so a frame never waits
/// long for its snapshot.
const PARSE_SLICE: usize = 64 << 10;
/// Link schemes opened on Ctrl+click.
const LINK_SCHEMES: [&str; 9] =
    ["http://", "https://", "file://", "mailto:", "ftp://", "sftp://", "ssh://", "git://", "gemini://"];

use cli::Cli;

fn main() -> anyhow::Result<()> {
    env_logger::Builder::new()
        .format_timestamp_millis()
        .filter_level(log::LevelFilter::Warn)
        .parse_env(env_logger::Env::default())
        .init();
    let cli = Cli::parse_fast();
    match &cli.subcommand {
        Some(cli::Command::Completions { shell }) => {
            cli::print_completions(*shell);
            return Ok(());
        }
        Some(cli::Command::StartupScreen { shell }) => tron_startup::run(shell),
        Some(cli::Command::Update { check, to, force, archive }) => {
            return update::run(update::UpdateOptions {
                check: *check,
                to: to.clone(),
                force: *force,
                archive: archive.clone(),
            });
        }
        // Tab commands such as `tron settings` open the startup screen below.
        _ => {}
    }
    // Inside a tron window the startup screen takes over that window instead of opening another.
    if (cli.startup || cli.startup_tab().is_some()) && tron_startup::inside_tron() {
        let config = Paths::discover().and_then(|paths| Config::load(&paths).ok()).unwrap_or_default();
        return Ok(tron_startup::run_here(config.startup_animations != Some(false), cli.startup_tab())?);
    }
    let gpu = thread::Builder::new()
        .name("gpu-init".into())
        .spawn(|| {
            #[cfg(target_os = "macos")]
            macos::set_thread_qos(macos::ThreadQos::UserInitiated);
            pollster::block_on(Gpu::new())
        })
        .ok();
    let paths = match (Paths::discover(), &cli.config_dir) {
        (Some(paths), Some(dir)) => Some(Paths::with_dirs(dir.clone(), paths.data_dir)),
        (None, Some(dir)) => Some(Paths::with_dirs(dir.clone(), dir.join("data"))),
        (paths, None) => paths,
    };
    match &paths {
        None => log::warn!("no home directory found, using the default configuration"),
        Some(paths) => match paths.create_config() {
            Ok(true) => log::info!("wrote {}", paths.config_file.display()),
            Ok(false) => {}
            Err(error) => log::warn!("cannot write {}: {error}", paths.config_file.display()),
        },
    }
    let mut config_error = None;
    let config = match paths.as_ref().map(Config::load) {
        Some(Ok(config)) => config,
        Some(Err(error)) => {
            log::error!("{error}");
            config_error = Some(error.to_string());
            Config::default()
        }
        None => Config::default(),
    };

    let marker_exists = paths.as_ref().is_none_or(|p| p.data_dir.join(cli::STARTUP_MARKER).exists());
    let show_startup = cli.show_startup(&config, marker_exists, std::env::var_os("TRON_SCREENSHOT").is_some());
    let startup_token = random_token();

    // Start the shell immediately while the event loop, window, fonts, and GPU
    // finish initializing in parallel so the prompt (or `-e` command) is ready
    // Local zero-copy GPU surface server (`$TRON_SURFACE_SOCK` + `$TRON_SURFACE_TOKEN`).
    let external_surface_dirty = Arc::new(AtomicBool::new(false));
    let external_wake = WakeProxy::unbound();
    let external_surfaces = libtron::ExternalSurfaceServer::start(Arc::new({
        let dirty = external_surface_dirty.clone();
        let wake = external_wake.clone();
        move || {
            if !dirty.swap(true, Ordering::AcqRel) {
                wake.wake_up();
            }
        }
    }))
    .map_err(|error| log::warn!("external GPU surfaces disabled: {error}"))
    .ok();
    let ext_env = external_surfaces.as_ref().map(|s| (s.socket_path(), s.token()));

    // before the first frame.
    let pre_spawned = if !show_startup {
        let initial_launch =
            Launch { command: cli.command.clone(), cwd: cli.working_directory.clone(), startup: false, tab: None };
        let cols = usize::from(config.window.columns).max(1);
        let rows = usize::from(config.window.rows).max(1);
        let options = build_spawn_options(&config, paths.as_ref(), &initial_launch, None, &startup_token, ext_env);
        let wake_proxy = WakeProxy::unbound();
        match Pty::spawn(
            &options,
            tron_pty::WindowSize { cols: cols as u16, rows: rows as u16, cell_width: 0, cell_height: 0 },
        ) {
            Ok(pty) => {
                let mut term = Terminal::new(cols, rows, config.scrollback.lines);
                seed_terminal_config(&mut term, &config, paths.as_ref());
                term.scene3d_mut().set_external_surfaces(external_surfaces.is_some());
                let shared = Arc::new(Shared::new(term));
                match (pty.writer(), pty.reader()) {
                    (Ok(writer), Ok(reader)) => match spawn_writer(writer, shared.clone()) {
                        Ok(input) => {
                            if spawn_reader(reader, shared.clone(), wake_proxy.clone(), input.clone()).is_ok() {
                                Some((PreSpawned { pty, shared, input, cols, rows }, wake_proxy))
                            } else {
                                None
                            }
                        }
                        Err(_) => None,
                    },
                    _ => None,
                }
            }
            Err(error) => {
                log::debug!("early shell spawn deferred to create_session: {error}");
                None
            }
        }
    } else {
        None
    };

    let event_loop = EventLoop::new().context("failed to create event loop")?;
    let proxy = event_loop.create_proxy();
    external_wake.bind(proxy.clone());
    let pre_spawned = pre_spawned.map(|(pre, wake_proxy)| {
        wake_proxy.bind(proxy.clone());
        if pre.shared.wake_pending.load(Ordering::Acquire) || pre.shared.exited.load(Ordering::Acquire) {
            proxy.wake_up();
        }
        pre
    });
    #[cfg(target_os = "macos")]
    {
        macos::install_notification_proxy(proxy.clone());
        macos::install_power_observer(proxy.clone());
    }
    let update_found = Arc::new(Mutex::new(None));
    let config_dirty = Arc::new(AtomicBool::new(false));

    event_loop.run_app(Box::new(App {
        cli,
        paths,
        config,
        config_error,
        show_startup,
        startup_token,
        preview: None,
        proxy,
        config_dirty,
        external_surfaces,
        external_surface_dirty,
        _watcher: None,
        post_first_frame_done: false,
        gpu,
        pre_spawned,
        sessions: HashMap::new(),
        active: None,
        max_fps: None,
        update_found,
        update_notice: None,
    }))?;
    Ok(())
}

/// Event-loop wake handle that can be handed to `pty-reader`/`pty-parser` before
/// `EventLoop::new()` returns, then bound once the event loop exists.
#[derive(Clone)]
struct WakeProxy(Arc<OnceLock<EventLoopProxy>>);

impl WakeProxy {
    fn unbound() -> Self {
        Self(Arc::new(OnceLock::new()))
    }

    fn bound(proxy: EventLoopProxy) -> Self {
        let slot = Arc::new(OnceLock::new());
        let _ = slot.set(proxy);
        Self(slot)
    }

    fn bind(&self, proxy: EventLoopProxy) {
        let _ = self.0.set(proxy);
    }

    fn wake_up(&self) {
        if let Some(proxy) = self.0.get() {
            proxy.wake_up();
        }
    }
}

/// First window's PTY spawned early in `main()` before `EventLoop::new()`.
struct PreSpawned {
    pty: Pty,
    shared: Arc<Shared>,
    input: mpsc::Sender<Vec<u8>>,
    cols: usize,
    rows: usize,
}

/// Applies static `config` defaults (palette, cursor, ambiguous width, image
/// limits) to a pre-spawned `Terminal` before `pty-reader` begins parsing so
/// early `OSC 10/11` probes or image transfers see the configured settings.
fn seed_terminal_config(term: &mut Terminal, config: &Config, paths: Option<&Paths>) {
    if let Ok(colors) = config.colors_for(config.active_theme(None), paths) {
        let palette = Palette::from_ansi(
            colors.foreground.to_array(),
            colors.background.to_array(),
            colors.cursor.to_array(),
            colors.ansi(),
        );
        term.set_default_palette(palette);
    }
    term.set_word_separators(&config.selection.word_separators);
    term.set_default_cursor_shape(match config.cursor.shape {
        tron_config::CursorShape::Block => CursorShape::Block,
        tron_config::CursorShape::Beam => CursorShape::Beam,
        tron_config::CursorShape::Underline => CursorShape::Underline,
    });
    term.set_default_cursor_blink(config.cursor.blinking == tron_config::Blinking::Always);
    term.set_ambiguous_width(config.font.ambiguous_width);
    let limit = config.images.memory_limit as usize * 1024 * 1024;
    term.graphics_mut().set_limits(limit, config.images.file_transfer);
    term.scene3d_mut().set_limits(limit, config.images.file_transfer);
}

/// Pads an atomic field onto its own cache line so hot producer/consumer
/// counters (`pty-reader`, `pty-writer`, `pty-parser`, UI) never false-share.
#[repr(align(64))]
struct CachePadded<T>(T);

impl<T> Deref for CachePadded<T> {
    type Target = T;

    #[inline]
    fn deref(&self) -> &T {
        &self.0
    }
}

struct Shared {
    term: Mutex<Terminal>,
    /// Set by the reader when it woke the event loop and the wake is unhandled.
    wake_pending: AtomicBool,
    exited: AtomicBool,
    /// Set on interactive typing keys so small keystroke echoes skip the coalesce sleep.
    fast_wake: AtomicBool,
    /// Set while the UI thread is waiting to lock `term` for a frame snapshot so
    /// the parser hands off the mutex fairly instead of barging under output floods.
    ui_waiting: AtomicBool,
    /// Set by `pty-parser` whenever `term.has_events()` is true so `proxy_wake_up`
    /// avoids locking `term` on pure output wakes with no queued events.
    events_pending: AtomicBool,
    /// Latest `term.modes().bits()` published by `pty-parser` for lock-free UI reads.
    modes_bits: AtomicU32,
    /// Bytes read from and written to the shell, isolated on dedicated cache lines.
    read_bytes: CachePadded<AtomicU64>,
    written_bytes: CachePadded<AtomicU64>,
    sync: SyncHandoff,
}

impl Shared {
    fn new(term: Terminal) -> Self {
        let modes_bits = term.modes().bits();
        Self {
            term: Mutex::new(term),
            wake_pending: AtomicBool::new(false),
            exited: AtomicBool::new(false),
            fast_wake: AtomicBool::new(false),
            ui_waiting: AtomicBool::new(false),
            events_pending: AtomicBool::new(false),
            modes_bits: AtomicU32::new(modes_bits),
            read_bytes: CachePadded(AtomicU64::new(0)),
            written_bytes: CachePadded(AtomicU64::new(0)),
            sync: SyncHandoff::default(),
        }
    }
}

/// What a new window runs.
#[derive(Default)]
struct Launch {
    /// A program instead of the shell (`tron -e`).
    command: Option<Vec<String>>,
    cwd: Option<PathBuf>,
    /// The startup screen runs before the shell, on `tab` when given.
    startup: bool,
    tab: Option<&'static str>,
}

/// Something a window asks the `App` to do, from its command palette.
enum AppRequest {
    ReloadConfig,
    OpenSettings,
    /// Open the inspector window for this window, or close the open one.
    ToggleInspector,
    /// A button on the update notice was clicked.
    Update(panel::NoticeButton),
}

/// A window's shell, set aside while another program such as Settings… runs in its place.
struct Suspended {
    pty: Pty,
    shared: Arc<Shared>,
    input: mpsc::Sender<Vec<u8>>,
    app_pointer: Option<CursorIcon>,
}

/// Where a window's terminal is and how its cells are laid out, for Look Up.
#[cfg(target_os = "macos")]
struct LookUpTarget(std::cell::RefCell<LookUpLayout>);

#[cfg(target_os = "macos")]
struct LookUpLayout {
    shared: Arc<Shared>,
    /// Top left of the cell grid in physical pixels.
    origin: [f32; 2],
    metrics: tron_font::CellMetrics,
    grid: (usize, usize),
    scale_factor: f64,
    font_family: String,
    font_size: f32,
}

#[cfg(target_os = "macos")]
impl macos::WordAt for LookUpTarget {
    fn word_at(&self, x: f64, y: f64) -> Option<macos::LookUpWord> {
        let layout = self.0.borrow();
        let (width, height) = (f64::from(layout.metrics.width), f64::from(layout.metrics.height));
        let [left, top] = layout.origin.map(f64::from);
        let col = ((x * layout.scale_factor - left) / width).floor();
        let row = ((y * layout.scale_factor - top) / height).floor();
        let (cols, rows) = layout.grid;
        if col < 0.0 || row < 0.0 || col >= cols as f64 || row >= rows as f64 {
            return None;
        }
        let (text, start) = layout.shared.term.lock().word_at(row as usize, col as usize)?;
        Some(macos::LookUpWord {
            text,
            baseline: (
                (left + start as f64 * width) / layout.scale_factor,
                (top + row * height + f64::from(layout.metrics.baseline)) / layout.scale_factor,
            ),
            font_family: layout.font_family.clone(),
            font_size: f64::from(layout.font_size),
        })
    }
}

struct App {
    cli: Cli,
    paths: Option<Paths>,
    config: Config,
    /// Why the configuration file could not be loaded at startup.
    config_error: Option<String>,
    /// Run the startup screen before the shell.
    show_startup: bool,
    /// Secret the startup screen sends with its commands.
    startup_token: String,
    /// TOML the startup screen is previewing on top of `config`.
    preview: Option<String>,
    proxy: EventLoopProxy,
    config_dirty: Arc<AtomicBool>,
    external_surfaces: Option<libtron::ExternalSurfaceServer>,
    external_surface_dirty: Arc<AtomicBool>,
    _watcher: Option<Watcher>,
    /// True once deferred post-first-frame tasks (config watcher, update check, font warm) started.
    post_first_frame_done: bool,
    /// GPU initialization started at launch, joined when the window exists.
    gpu: Option<thread::JoinHandle<Result<Gpu, tron_render::RenderError>>>,
    /// First window's shell pre-spawned in `main()` before `EventLoop::new()`.
    pre_spawned: Option<PreSpawned>,
    /// Every window runs in this one process, so macOS shows one app in the Dock.
    sessions: HashMap<WindowId, Session>,
    /// The window menu commands act on: the one focused last.
    active: Option<WindowId>,
    /// Highest refresh rate of the connected monitors, for the startup screen's frame rate choices.
    max_fps: Option<u32>,
    /// A newer release, once the update check found one.
    update_found: Arc<Mutex<Option<String>>>,
    /// The newer release every window tells about, until the notice is dismissed.
    update_notice: Option<String>,
}

/// Config values the event handlers need.
#[derive(Clone)]
struct Settings {
    title: String,
    /// Name of the theme in the configuration, for the inspector.
    theme: String,
    ligatures: bool,
    bidi: bool,
    padding: (u16, u16),
    font_size: f32,
    scroll_multiplier: f32,
    /// `[scrollback] smooth`: scroll by pixels instead of whole lines.
    smooth_scroll: bool,
    /// `[scrollback] smooth_ms`: how long a smooth scroll takes to settle.
    scroll_settle: Duration,
    /// `[scrollback] fade_edges`: fade text out where history continues past an edge.
    fade_edges: bool,
    copy_on_select: bool,
    osc52: Osc52,
    close_on_exit: bool,
    bell: Bell,
    blinking: Blinking,
    blink_interval: Duration,
    cursor_smooth_ms: u32,
    fade_blink: bool,
    cursor_beam_width: Option<u16>,
    cursor_underline_height: Option<u16>,
    open_command: String,
    link_editor: Option<String>,
    notify_mode: NotifyMode,
    notify_command: String,
    /// `[window] progress_bar`: draw the progress programs report.
    progress_bar: bool,
    /// `[window] secure_input_indicator`: show a badge while echo is off for a password prompt.
    secure_input_indicator: bool,
    #[cfg(target_os = "macos")]
    option_as_alt: tron_config::OptionAsAlt,
}

impl Settings {
    fn new(config: &Config) -> Self {
        Self {
            title: config.window.title.clone(),
            theme: config.theme.clone().unwrap_or_else(|| "tron".to_owned()),
            ligatures: config.font.ligatures,
            bidi: config.font.bidi,
            padding: (config.window.padding_x, config.window.padding_y),
            font_size: config.font.size,
            scroll_multiplier: config.scrollback.multiplier,
            smooth_scroll: config.scrollback.smooth,
            scroll_settle: Duration::from_millis(config.scrollback.smooth_ms),
            fade_edges: config.scrollback.fade_edges,
            copy_on_select: config.selection.copy_on_select,
            osc52: config.clipboard.osc52,
            close_on_exit: config.window.close_on_exit,
            bell: config.bell.mode,
            blinking: config.cursor.blinking,
            blink_interval: Duration::from_millis(config.cursor.blink_interval_ms.max(50)),
            cursor_smooth_ms: if config.cursor.smooth { config.cursor.smooth_ms.min(500) as u32 } else { 0 },
            fade_blink: config.cursor.fade_blink,
            cursor_beam_width: config.cursor.beam_width,
            cursor_underline_height: config.cursor.underline_height,
            open_command: config.links.open_command.clone(),
            link_editor: config.links.editor.clone(),
            notify_mode: config.notifications.mode,
            notify_command: config.notifications.command.clone(),
            progress_bar: config.window.progress_bar,
            secure_input_indicator: config.window.secure_input_indicator,
            #[cfg(target_os = "macos")]
            option_as_alt: config.window.option_as_alt,
        }
    }
}

/// What the startup screen asked for with its config preview.
enum PreviewRequest {
    /// Apply this TOML over the configuration, without saving it.
    Show(String),
    /// Go back to the saved configuration.
    Restore,
    /// Keep what was saved to disk and stop previewing.
    Commit,
}

#[derive(Default)]
struct HintState {
    hints: Vec<(String, LinkMatch)>,
    prefix: String,
    top_line: i64,
}

#[derive(Default)]
struct SearchState {
    query: String,
    current: Option<SearchMatch>,
    regex: bool,
    case: SearchCase,
    invalid_regex: bool,
    match_count: usize,
    matcher: Option<SearchMatcher>,
    /// `(top_line, rows, cols)` of the last computed visible-match scan.
    cached_view: Option<(i64, usize, usize)>,
    /// Set whenever query, options, or current match changes.
    dirty: bool,
}

impl SearchState {
    fn options(&self) -> SearchOptions {
        SearchOptions { regex: self.regex, case: self.case }
    }

    fn rebuild_matcher(&mut self) {
        self.dirty = true;
        self.cached_view = None;
        match SearchMatcher::compile(&self.query, self.options()) {
            Ok(matcher) => {
                self.matcher = matcher;
                self.invalid_regex = false;
            }
            Err(_) => {
                self.matcher = None;
                self.invalid_regex = true;
            }
        }
    }
}

#[derive(Default)]
struct MouseState {
    position: (f64, f64),
    /// Button codes currently held while reporting to the application.
    buttons: Vec<u8>,
    last_cell: Option<(usize, usize)>,
    /// Last position reported in SGR-Pixels mode.
    last_pixel: Option<(u32, u32)>,
    /// Time, cell and count of the last left click.
    click: Option<(Instant, usize, usize, u8)>,
    selecting: bool,
    /// A single click that has not been dragged. Released without a drag, it clears the selection.
    pending_click: bool,
}

/// A drag and drop operation over the window.
struct DropState {
    id: DataTransferId,
    /// Data was requested from the source.
    requested: bool,
    /// Text to insert, once received.
    text: Option<String>,
    dropped: bool,
}

/// A requested shader chain: (name, source) per shader and the animation mode.
type AppliedShaders = (Vec<(String, String)>, Option<bool>);

/// Identity of a configured background image: `(raw_path, opacity_bits, fit)`.
type BackgroundImageKey = (String, u32, tron_config::BackgroundImageFit);
/// Decoded wallpaper delivered from the background decode thread.
type BgImageResult = (BackgroundImageKey, PathBuf, Result<(u32, u32, Vec<u8>), String>);

fn font_config_key(config: &Config) -> String {
    format!("{:?} {} {}", config.font, config.window.padding_x, config.window.padding_y)
}

fn configure_fonts(fonts: &mut FontSystem, config: &Config) {
    fonts.set_fallback(&config.font.fallback);
    fonts.set_features(&config.font.shaping_features());
    fonts.set_style_families(
        config.font.bold_family.as_deref(),
        config.font.italic_family.as_deref(),
        config.font.bold_italic_family.as_deref(),
    );
    let variations: Vec<(String, f32)> =
        config.font.variations.iter().map(|(tag, value)| (tag.clone(), *value)).collect();
    fonts.set_variations(&variations);
    fonts.set_thicken(config.font.thicken);
    fonts.set_hinting(match config.font.hinting {
        tron_config::Hinting::Auto => tron_font::Hinting::Auto,
        tron_config::Hinting::On => tron_font::Hinting::On,
        tron_config::Hinting::Off => tron_font::Hinting::Off,
    });
    fonts.set_cell_scale(config.font.adjust_cell_width, config.font.adjust_cell_height);
}

/// An overlay scrollbar in the macOS style: shown while scrolling, faded out after,
/// wider while the pointer is over it, and draggable.
struct ScrollbarState {
    /// Drawn on macOS, and elsewhere with `TRON_SCROLLBAR=1`.
    enabled: bool,
    /// When scrolling last showed it.
    shown_at: Option<Instant>,
    hovered: bool,
    /// While the thumb is dragged: where the pointer holds it, from the thumb's top.
    grab: Option<f32>,
    /// Thumb top and height, and track top and bottom, of the last frame.
    thumb: Option<(f32, f32)>,
    track: (f32, f32),
    scrollback: usize,
    offset: usize,
    visible: bool,
}

impl ScrollbarState {
    fn new() -> Self {
        Self {
            enabled: cfg!(target_os = "macos") || std::env::var_os("TRON_SCROLLBAR").is_some_and(|value| value == "1"),
            shown_at: None,
            hovered: false,
            grab: None,
            thumb: None,
            track: (0.0, 0.0),
            scrollback: 0,
            offset: 0,
            visible: false,
        }
    }
}

/// Pixel-precise scrolling: the viewport eases toward where the input asked for
/// instead of jumping a whole line at a time. Off unless `[scrollback] smooth` is set.
#[derive(Default)]
struct SmoothScroll {
    /// Where the viewport is, in lines of history above the bottom.
    position: f32,
    /// Where it is heading.
    target: f32,
    /// The whole-line offset this animation last gave the grid, so scrolling the
    /// terminal does itself (output, search, prompt jumps) is told apart from it.
    applied: usize,
    /// When the animation last advanced.
    stepped_at: Option<Instant>,
}

impl SmoothScroll {
    /// Whether the viewport has not arrived yet.
    fn animating(&self) -> bool {
        self.position != self.target
    }
}

/// Text fading out at the top and bottom edges where history continues past them.
/// Off on the alternate screen, where full screen programs own every row.
#[derive(Default)]
struct EdgeFade {
    /// Strength at the top and bottom edges, 0 to 1.
    strength: [f32; 2],
    /// When the animation last advanced, while it runs.
    stepped_at: Option<Instant>,
}

impl EdgeFade {
    /// Moves the strengths toward `target`. Returns whether they have not arrived yet.
    fn step(&mut self, now: Instant, target: [bool; 2]) -> bool {
        let elapsed = self.stepped_at.map_or(Duration::ZERO, |at| now.saturating_duration_since(at));
        let step = elapsed.as_secs_f32() / EDGE_FADE.as_secs_f32();
        let mut moving = false;
        for (strength, on) in self.strength.iter_mut().zip(target) {
            let goal = if on { 1.0 } else { 0.0 };
            *strength = if goal > *strength { (*strength + step).min(goal) } else { (*strength - step).max(goal) };
            moving |= *strength != goal;
        }
        self.stepped_at = moving.then_some(now);
        moving
    }
}

/// How long the harness line takes to sweep from the center out past both sides.
const HARNESS_SWEEP: Duration = Duration::from_millis(1100);

/// The glowing line that sweeps from the center of the top edge to both sides
/// when a coding agent harness starts.
struct HarnessLine {
    /// The running harness.
    harness: Option<harness::Harness>,
    color: [u8; 3],
    /// When the sweep started, while it runs.
    started_at: Option<Instant>,
}

impl HarnessLine {
    fn new() -> Self {
        Self { harness: None, color: [0; 3], started_at: None }
    }
}

/// How quickly the progress bar follows a change.
const PROGRESS_EASE: Duration = Duration::from_millis(150);
/// Output this soon after a key press is taken for the echo of typing, and
/// shows at once instead of fading in.
const TYPING_ECHO: Duration = Duration::from_millis(300);
/// How long the indeterminate progress sweep takes to cross the window.
const PROGRESS_SWEEP: Duration = Duration::from_millis(1600);

/// The progress bar as drawn now.
struct ProgressBar {
    /// The fraction drawn, easing towards the reported one.
    shown: f32,
    /// Opacity, easing in when progress shows and out when it ends.
    alpha: f32,
    /// The last progress shown, drawn while the bar fades out.
    last: Progress,
    stepped_at: Option<Instant>,
    /// When the indeterminate sweep started.
    since: Instant,
}

/// How far an eased value moves towards its target in `elapsed`.
fn ease(elapsed: Duration, over: Duration) -> f32 {
    1.0 - (-elapsed.as_secs_f32() / over.as_secs_f32()).exp()
}

/// Where the heads of a sweep are after `elapsed`, as a distance from the center:
/// they start at the center and ease out until the tails, `tail` long, have left
/// a window whose sides are `half` from the center. `None` once the sweep is over.
fn sweep_head(elapsed: Duration, half: f32, tail: f32) -> Option<f32> {
    let t = elapsed.as_secs_f32() / HARNESS_SWEEP.as_secs_f32();
    (t < 1.0).then(|| (1.0 - (1.0 - t).powi(2)) * (half + tail))
}

#[derive(Clone)]
enum ClipboardTarget {
    Paste,
    Osc52 { target: String, terminator: &'static str },
}

#[derive(Copy, Clone, Debug)]
struct Viewport3dDrag {
    key: (u32, u32),
    pan: bool,
    last: (f64, f64),
    moved_px: f32,
    button: u8,
    pick: bool,
    interaction: InteractionMode,
    cursor: CursorIcon,
}

#[derive(Default)]
struct Viewport3dState {
    focused: Option<(u32, u32)>,
    drag: Option<Viewport3dDrag>,
    last_click: Option<((u32, u32), Instant)>,
    last_cam_emit: Option<Instant>,
}

struct Session {
    // Declared before `window`: it must be dropped before the Wayland display.
    clipboard: OnceCell<Clipboard>,
    clipboard_requests: VecDeque<ClipboardTarget>,
    clipboard_pending: Option<(AsyncRequestSerial, ClipboardTarget)>,
    accessibility: Option<accessibility::Accessibility>,
    /// True once non-essential startup work (icon, accessibility, clipboard, harness watcher) ran after Frame 1.
    post_first_frame_done: bool,
    drop: Option<DropState>,
    window: Arc<dyn Window>,
    proxy: EventLoopProxy,
    renderer: Renderer,
    scene3d: libtron::Scene3dRenderer,
    external_surfaces: Option<Arc<libtron::ExternalSurfaceRegistry>>,
    viewport3d: Viewport3dState,
    fonts: FontSystem,
    font_family: String,
    shared: Arc<Shared>,
    pty: Pty,
    input: mpsc::Sender<Vec<u8>>,
    settings: Settings,
    /// Token accepted for startup screen commands, from this window's processes.
    startup_token: Option<String>,
    /// When the startup screen last sent a command while its shader runs, and how
    /// many prompt marks existed when the shader was turned on.
    startup_shader: Option<(Instant, usize)>,
    /// A config preview change from the startup screen, carried out by the `App`.
    preview_request: Option<PreviewRequest>,
    /// Font settings last applied, to skip rebuilding glyphs when they did not change.
    applied_font: String,
    /// Shader chain last compiled, with its animation mode and compile errors.
    applied_shaders: Option<AppliedShaders>,
    /// Compile errors of the installed shader chain.
    shader_errors: Vec<String>,
    /// Configuration problems besides shader compile errors, from the last apply.
    config_problems: Vec<String>,
    /// Every available shader was sent to be compiled ahead of use.
    shaders_warmed: bool,
    /// A screenshot waits for the next presented frame, then tron exits.
    capture_requested: bool,
    /// When the next frame is due, kept on a fixed cadence while animating.
    next_frame: Instant,
    /// Window transparency, blur and material last set.
    applied_translucency: Option<(bool, bool, tron_config::BlurMaterial)>,
    /// System light/dark appearance last reported by the OS.
    system_theme: Option<WindowTheme>,
    /// Configuration problems shown at the top of the window, and until when.
    config_errors: Vec<String>,
    config_errors_until: Option<Instant>,
    modifiers: ModifiersState,
    /// Hyper is held. winit's modifier state does not include it.
    hyper: bool,
    /// Left and right Option keys held.
    #[cfg(target_os = "macos")]
    option_keys: (bool, bool),
    mouse: MouseState,
    /// Mouse pointer shape currently set on the window.
    pointer_icon: CursorIcon,
    /// Pointer shape the application asked for while it reads the mouse (OSC 22).
    app_pointer: Option<CursorIcon>,
    bindings: Vec<Binding>,
    search: Option<SearchState>,
    palette: Option<panel::PaletteState>,
    hints: Option<HintState>,
    /// Something only the `App` can do, asked for from the command palette.
    app_request: Option<AppRequest>,
    /// The newer release the update notice tells about, while it shows.
    update_notice: Option<String>,
    /// The update notice's button under the pointer.
    notice_hover: Option<panel::NoticeButton>,
    /// Uncommitted IME text.
    preedit: Option<String>,
    hovered_link: Option<LinkMatch>,
    /// Last `(row, col, top_line)` checked by `update_hover`, to skip redundant `stat()`/`cwd()` calls.
    hover_cell: Option<(usize, usize, i64)>,
    blink_epoch: Instant,
    flash_until: Option<Instant>,
    /// The shell exited but the window stays open.
    exited: bool,
    ime_area: Option<[f32; 4]>,
    /// Physical pixels at the top covered by window decorations, see [`top_inset`].
    top_inset: f32,
    /// `[shader] fps`: frame rate cap of continuous animations, 0 for none.
    animation_fps: u32,
    /// `[shader] pause_after`: continuous animations pause after this long without
    /// input or output. `None` never pauses them.
    pause_after: Option<Duration>,
    /// Last key press, mouse event, focus gain or program output.
    last_activity: Instant,
    /// The window is hidden, minimized or covered: animations stop.
    occluded: bool,
    scrollbar: ScrollbarState,
    /// Which coding agent harness the shell runs, found on a thread.
    harness_watch: Arc<harness::Watch>,
    harness_line: HarnessLine,
    harness_config: tron_config::HarnessConfig,
    harness_turn: harness::TurnState,
    harness_read_bytes: u64,
    harness_notify_at: Option<Instant>,
    /// Whether the last harness-watch poll saw a remote command (`ssh`, `mosh`, `docker`, ...).
    harness_remote: bool,
    /// Structured program status reported via `OSC 7501` (tmux 3.9+ `programstatus`).
    program_status: Option<tron_core::ProgramStatus>,
    /// Active native `tmux -CC` control-mode controller (`DCS 1000 p`).
    tmux_control: Option<tmux_control::TmuxControl>,
    /// Whether the terminal is waiting for hidden line input (password prompt).
    password_prompt: bool,
    /// Last `tcgetattr` password-prompt check on output wakes (throttled under floods).
    last_password_check: Instant,
    /// Animated expansion (0.0..=1.0) of the secure input glow bar.
    secure_line_span: f32,
    /// Active transition `(started_at, start_span, expanding)`.
    secure_line_anim: Option<(Instant, f32, bool)>,
    /// Background image last loaded: `(path, opacity_bits, fit)`.
    applied_background_image: Option<BackgroundImageKey>,
    /// Background image currently being decoded on a worker thread.
    bg_image_pending: Option<BackgroundImageKey>,
    bg_image_rx: Option<mpsc::Receiver<BgImageResult>>,
    /// The progress the program reports, and its bar.
    progress: Progress,
    progress_bar: ProgressBar,
    /// The last key press, after which output is taken for its echo.
    last_key: Option<Instant>,
    /// Until when cursor glide is suppressed after Enter/Ctrl+C/Ctrl+D/Ctrl+L.
    cursor_snap_until: Option<Instant>,
    /// The folder shown beside the title, and when the shell's directory was last read.
    #[cfg(target_os = "macos")]
    represented_directory: (Option<PathBuf>, Instant),
    /// True after PTY output or shell restore so idle windows skip `proc_pidinfo` polling.
    #[cfg(target_os = "macos")]
    represented_directory_dirty: bool,
    #[cfg(target_os = "macos")]
    look_up: std::rc::Rc<LookUpTarget>,
    /// Hardware vsync driver on macOS 14+ (`NSView.displayLink`).
    #[cfg(target_os = "macos")]
    display_link: Option<macos::DisplayLink>,
    /// Next `redraw()` was triggered by a hardware `CADisplayLink` tick.
    display_link_tick: bool,
    /// The title a program set, none when it was never set or set empty.
    program_title: Option<String>,
    /// When this window needs the event loop to wake it next.
    wake_at: Option<Instant>,
    /// A window this one asked for, opened by the `App`.
    window_request: Option<Launch>,
    /// The shell, while Settings… runs in its place.
    suspended: Option<Suspended>,
    /// `TRON_TRACE_LATENCY`: log the time from a key press to the frame showing its effect.
    trace_latency: bool,
    pending_key: Option<Instant>,
    focused: bool,
    scale_factor: f64,
    font_size: f32,
    frame_interval: Duration,
    last_frame: Instant,
    snapshot: Snapshot,
    /// Debug aid: `TRON_SCREENSHOT=path` saves a frame after `TRON_SCREENSHOT_DELAY_MS` and exits.
    screenshot: Option<(std::path::PathBuf, Instant)>,
    scroll_accumulator: f32,
    scroll_x_accumulator: f32,
    last_wheel_report: Option<Instant>,
    /// Last `(cols, rows, cell_width, cell_height)` sent via `TIOCSWINSZ`.
    last_pty_size: (usize, usize, u32, u32),
    /// Latest surface size from `SurfaceResized`, applied once per drawn frame
    /// so rapid interactive resizes do not thrash the swapchain or PTY.
    pending_size: Option<PhysicalSize<u32>>,
    /// True on Wayland, where `pre_present_notify` gates redraws on frame callbacks.
    wayland: bool,
    smooth: SmoothScroll,
    edge_fade: EdgeFade,
    /// The inspector window following this one, while it is open.
    inspector: Option<Inspector>,
    /// When the inspector's next frame is due.
    inspector_wake: Option<Instant>,
    /// When the last frames were drawn and how long each took, in milliseconds.
    frame_times: VecDeque<(Instant, f32)>,
    /// Milliseconds between the last frames, to learn the display's rate from.
    frame_gaps: VecDeque<f32>,
    /// The last frame asked for the next one at once, so the gap to it is the
    /// display's pace and not a timer's.
    paced_by_display: bool,
    /// One frame of the fastest monitor, which the learned rate starts from again
    /// every so often in case the window was moved to a faster display.
    fastest_frame: Duration,
    /// When the rate was last learned from the fastest monitor's frame again.
    probed_at: Instant,
    /// Bytes read per inspector frame, and the counters the last sample was
    /// measured against.
    read_samples: VecDeque<f32>,
    io_mark: (u64, u64, Instant),
    /// Recent key presses, kept while the inspector is open.
    keys: VecDeque<tron_inspect::KeyRecord>,
    /// When the window opened, shown by the inspector.
    opened_at: Instant,
}

impl Drop for Session {
    fn drop(&mut self) {
        self.harness_watch.stop();
    }
}

impl App {
    fn create_session(&mut self, event_loop: &dyn ActiveEventLoop, launch: Launch) -> anyhow::Result<Session> {
        self.max_fps = max_refresh_rate(event_loop);
        let config = &self.config;
        let started = Instant::now();
        let mut fonts = FontSystem::new(&config.font.family, config.font.size, 1.0)?;
        configure_fonts(&mut fonts, config);
        log::debug!("startup: fonts loaded after {:?}", started.elapsed());
        let metrics = fonts.metrics();
        let logical = LogicalSize::new(
            u32::from(config.window.columns) * metrics.width + 2 * u32::from(config.window.padding_x),
            u32::from(config.window.rows) * metrics.height + 2 * u32::from(config.window.padding_y),
        );
        let attributes = WindowAttributes::default()
            .with_title(config.window.title.clone())
            .with_surface_size(logical)
            .with_transparent(config.window.opacity < 1.0)
            .with_decorations(config.window.decorations);
        #[cfg(target_os = "macos")]
        let attributes = macos::window_attributes(attributes, config.window.option_as_alt);
        #[cfg(not(target_os = "macos"))]
        let attributes = with_app_id(attributes, event_loop);
        let window: Arc<dyn Window> = Arc::from(event_loop.create_window(attributes)?);
        window.set_cursor(CursorIcon::Text.into());
        log::debug!("startup: window created after {:?}", started.elapsed());

        let scale_factor = window.scale_factor();
        fonts.set_size(config.font.size, scale_factor);
        let inset = top_inset(window.as_ref());
        let mut size = window.surface_size();
        if inset > 0.0 {
            // Content under a macOS title bar: grow the window so the configured rows still fit.
            let taller = PhysicalSize::new(size.width, size.height + inset.ceil() as u32);
            size = window.request_surface_size(taller.into()).unwrap_or(taller);
        }
        let settings = Settings::new(config);
        let window_padding = padding(settings.padding, scale_factor);

        // Adopt the shell pre-spawned in `main()`, or start one for subsequent windows.
        let metrics = fonts.metrics();
        let cols = ((size.width as f32 - 2.0 * window_padding[0]) / metrics.width as f32).max(1.0) as usize;
        let rows = ((size.height as f32 - 2.0 * window_padding[1] - inset) / metrics.height as f32).max(1.0) as usize;
        let (pty, shared, input) = if !launch.startup
            && let Some(pre) = self.pre_spawned.take()
        {
            {
                let mut term = pre.shared.term.lock();
                term.set_cell_pixels(metrics.width, metrics.height);
                if (cols, rows) != (pre.cols, pre.rows) {
                    term.resize(cols, rows);
                }
            }
            let _ = pre.pty.resize(window_size(cols, rows, metrics));
            (pre.pty, pre.shared, pre.input)
        } else {
            let mut term = Terminal::new(cols, rows, config.scrollback.lines);
            // Images sent before the first frame must be sized with the real cell size.
            term.set_cell_pixels(metrics.width, metrics.height);
            term.scene3d_mut().set_external_surfaces(self.external_surfaces.is_some());
            let pty = Pty::spawn(&self.spawn_options(&launch), window_size(cols, rows, metrics))?;
            let shared = Arc::new(Shared::new(term));
            let input = spawn_writer(pty.writer()?, shared.clone())?;
            spawn_reader(pty.reader()?, shared.clone(), WakeProxy::bound(self.proxy.clone()), input.clone())?;
            (pty, shared, input)
        };
        // Harness process watcher is spawned right after Frame 1 in `finish_first_frame()`.
        let harness_watch = Arc::new(harness::Watch::default());
        harness_watch.set_names(harness::names(&config.harness));
        log::debug!("startup: shell ready after {:?}", started.elapsed());

        let theme = Theme {
            opacity: config.window.opacity.clamp(0.0, 1.0),
            unfocused_opacity: config.window.unfocused_opacity.clamp(0.1, 1.0),
            unfocused_dim: config.window.unfocused_dim.clamp(0.0, 0.8),
            ..Theme::default()
        };
        // Later windows share the first window's GPU instead of opening their own.
        let preloaded = self
            .gpu
            .take()
            .and_then(|handle| handle.join().ok())
            .or_else(|| self.sessions.values().next().map(|session| Ok(session.renderer.gpu())));
        let renderer = match preloaded {
            Some(Ok(gpu)) => {
                Renderer::with_gpu(gpu, window.clone(), size.width, size.height, metrics, window_padding, theme.clone())
            }
            Some(Err(error)) => Err(error),
            None => Err(tron_render::RenderError::Unsupported),
        };
        let mut renderer = match renderer {
            Ok(renderer) => renderer,
            Err(error) => {
                log::debug!("preloaded GPU unusable ({error}), initializing again");
                pollster::block_on(Renderer::new(
                    window.clone(),
                    size.width,
                    size.height,
                    metrics,
                    window_padding,
                    theme,
                ))?
            }
        };
        renderer.set_center_grid(config.window.center_grid);
        renderer.set_padding(window_padding, inset);
        log::debug!("startup: renderer ready after {:?}", started.elapsed());
        let proxy = self.proxy.clone();
        renderer.set_shader_notify(move || proxy.wake_up());

        let ime = ImeEnableRequest::new(
            ImeCapabilities::new().with_cursor_area(),
            ImeRequestData::default()
                .with_cursor_area(PhysicalPosition::new(0.0, 0.0).into(), PhysicalSize::new(1.0, 1.0).into()),
        );
        if let Some(request) = ime
            && let Err(error) = window.request_ime_update(ImeRequest::Enable(request))
        {
            log::debug!("IME unavailable: {error}");
        }

        #[cfg(target_os = "macos")]
        let look_up = std::rc::Rc::new(LookUpTarget(std::cell::RefCell::new(LookUpLayout {
            shared: shared.clone(),
            origin: renderer.content_origin(),
            metrics,
            grid: (cols, rows),
            scale_factor,
            font_family: config.font.family.clone(),
            font_size: config.font.size,
        })));
        #[cfg(target_os = "macos")]
        let display_link = macos::DisplayLink::new(window.as_ref(), window_key(window.id()), self.proxy.clone());
        let fastest_frame = frame_interval(window.as_ref(), self.max_fps);
        let system_theme = window.theme();
        let external_registry = self.external_surfaces.as_ref().map(libtron::ExternalSurfaceServer::registry);
        let mut scene3d = libtron::Scene3dRenderer::new(renderer.gpu());
        if let Some(ref reg) = external_registry {
            scene3d.set_external_surfaces(reg.clone());
        }
        let mut session = Session {
            clipboard: OnceCell::new(),
            clipboard_requests: VecDeque::new(),
            clipboard_pending: None,
            accessibility: None,
            post_first_frame_done: false,
            drop: None,
            frame_interval: fastest_frame,
            last_frame: Instant::now() - Duration::from_secs(1),
            snapshot: Snapshot::default(),
            screenshot: None,
            window,
            proxy: self.proxy.clone(),
            scene3d,
            external_surfaces: external_registry,
            viewport3d: Viewport3dState::default(),
            renderer,
            fonts,
            font_family: config.font.family.clone(),
            shared,
            pty,
            input,
            settings,
            modifiers: ModifiersState::empty(),
            hyper: false,
            #[cfg(target_os = "macos")]
            option_keys: (false, false),
            mouse: MouseState::default(),
            pointer_icon: CursorIcon::Text,
            app_pointer: None,
            bindings: Vec::new(),
            search: None,
            palette: None,
            hints: None,
            app_request: None,
            update_notice: None,
            notice_hover: None,
            preedit: None,
            hovered_link: None,
            hover_cell: None,
            blink_epoch: Instant::now(),
            flash_until: None,
            exited: false,
            ime_area: None,
            top_inset: inset,
            animation_fps: config.shader.fps,
            pause_after: pause_after(config.shader.pause_after),
            last_activity: Instant::now(),
            occluded: false,
            scrollbar: ScrollbarState::new(),
            harness_watch,
            harness_line: HarnessLine::new(),
            harness_config: config.harness.clone(),
            harness_turn: harness::TurnState::default(),
            harness_read_bytes: 0,
            harness_notify_at: None,
            harness_remote: false,
            program_status: None,
            tmux_control: None,
            password_prompt: false,
            last_password_check: Instant::now() - PASSWORD_PROMPT_POLL,
            secure_line_span: 0.0,
            secure_line_anim: None,
            applied_background_image: None,
            bg_image_pending: None,
            bg_image_rx: None,
            progress: Progress::Hidden,
            progress_bar: ProgressBar {
                shown: 0.0,
                alpha: 0.0,
                last: Progress::Hidden,
                stepped_at: None,
                since: Instant::now(),
            },
            last_key: None,
            cursor_snap_until: None,
            #[cfg(target_os = "macos")]
            represented_directory: (None, Instant::now() - REPRESENTED_DIRECTORY_POLL),
            #[cfg(target_os = "macos")]
            represented_directory_dirty: true,
            #[cfg(target_os = "macos")]
            look_up,
            #[cfg(target_os = "macos")]
            display_link,
            display_link_tick: false,
            program_title: None,
            wake_at: None,
            window_request: None,
            suspended: None,
            trace_latency: std::env::var_os("TRON_TRACE_LATENCY").is_some(),
            pending_key: None,
            focused: true,
            scale_factor,
            font_size: config.font.size,
            scroll_accumulator: 0.0,
            scroll_x_accumulator: 0.0,
            last_wheel_report: None,
            last_pty_size: (cols, rows, metrics.width, metrics.height),
            pending_size: None,
            wayland: is_wayland(event_loop),
            smooth: SmoothScroll::default(),
            edge_fade: EdgeFade::default(),
            inspector: None,
            inspector_wake: None,
            frame_times: VecDeque::new(),
            frame_gaps: VecDeque::new(),
            paced_by_display: false,
            fastest_frame,
            probed_at: Instant::now(),
            read_samples: VecDeque::new(),
            io_mark: (0, 0, Instant::now()),
            keys: VecDeque::new(),
            opened_at: Instant::now(),
            config_errors: Vec::new(),
            config_errors_until: None,
            startup_token: Some(
                std::env::var(DEBUG_STARTUP_TOKEN_ENV)
                    .ok()
                    .filter(|t| !t.is_empty())
                    .unwrap_or_else(|| self.startup_token.clone()),
            ),
            startup_shader: None,
            preview_request: None,
            applied_font: font_config_key(config),
            applied_shaders: None,
            shader_errors: Vec::new(),
            config_problems: Vec::new(),
            shaders_warmed: false,
            capture_requested: false,
            next_frame: Instant::now(),
            applied_translucency: None,
            system_theme,
        };
        session.apply_config_inner(config, self.paths.as_ref(), true);
        #[cfg(target_os = "macos")]
        {
            let target: std::rc::Rc<dyn macos::WordAt> = session.look_up.clone();
            macos::install_look_up(session.window.as_ref(), &target);
        }
        if let Some(error) = self.config_error.take() {
            session.show_config_errors(vec![error]);
        }
        if let Some(path) = std::env::var_os("TRON_SCREENSHOT")
            && self.sessions.is_empty()
        {
            let delay = std::env::var("TRON_SCREENSHOT_DELAY_MS").ok().and_then(|v| v.parse().ok()).unwrap_or(1500);
            if session.renderer.enable_capture() {
                session.screenshot = Some((path.into(), Instant::now() + Duration::from_millis(delay)));
            }
        }
        Ok(session)
    }

    fn spawn_options(&self, launch: &Launch) -> SpawnOptions {
        let ext_env = self.external_surfaces.as_ref().map(|s| (s.socket_path(), s.token()));
        build_spawn_options(&self.config, self.paths.as_ref(), launch, self.max_fps, &self.startup_token, ext_env)
    }

    /// Runs deferred app-wide startup work (config hot-reload watcher, update
    /// check, and background Linux fontconfig warming) right after Frame 1.
    fn finish_first_frame(&mut self) {
        self.post_first_frame_done = true;
        #[cfg(not(target_os = "macos"))]
        let _ = thread::Builder::new().name("font-init".into()).spawn(|| {
            thread::sleep(Duration::from_millis(800));
            tron_font::warm_system_fonts();
        });
        if self._watcher.is_none()
            && let Some(paths) = &self.paths
        {
            let dirty = self.config_dirty.clone();
            let proxy = self.proxy.clone();
            self._watcher = Watcher::new(paths, move || {
                if !dirty.swap(true, Ordering::AcqRel) {
                    proxy.wake_up();
                }
            })
            .map_err(|error| log::warn!("config hot reload disabled: {error}"))
            .ok();
        }
        if self.config.updates.check
            && std::env::var_os("TRON_SCREENSHOT").is_none()
            && let Some(data_dir) = self.paths.as_ref().map(|paths| paths.data_dir.clone())
        {
            let (found, proxy) = (self.update_found.clone(), self.proxy.clone());
            let spawned = thread::Builder::new().name("update-check".into()).spawn(move || {
                #[cfg(target_os = "macos")]
                macos::set_thread_qos(macos::ThreadQos::Background);
                if let Some(version) = update::newer_release(&data_dir) {
                    log::info!("tron {version} is out");
                    *found.lock() = Some(version);
                    proxy.wake_up();
                }
            });
            if let Err(error) = spawned {
                log::warn!("cannot check for updates: {error}");
            }
        }
    }

    fn reload_config(&mut self) {
        let Some(paths) = &self.paths else { return };
        match Config::load(paths) {
            Ok(config) => {
                log::info!("configuration reloaded");
                self.config = config;
                // A running preview stays on top of the reloaded file.
                let previewed =
                    self.preview.as_deref().and_then(|overlay| Config::with_overlay(Some(paths), overlay).ok());
                for session in self.sessions.values_mut() {
                    session.apply_config(previewed.as_ref().unwrap_or(&self.config), self.paths.as_ref());
                    if previewed.is_none() {
                        session.apply_appearance(&self.config, self.paths.as_ref());
                    }
                }
                if !self.config.updates.check {
                    self.set_update_notice(None);
                }
            }
            Err(error) => {
                log::error!("{error}");
                for session in self.sessions.values_mut() {
                    session.show_config_errors(vec![error.to_string()]);
                }
            }
        }
    }
}

impl App {
    /// Carries out a config preview request from the startup screen.
    fn preview(&mut self, request: PreviewRequest) {
        match request {
            PreviewRequest::Show(overlay) => match Config::with_overlay(self.paths.as_ref(), &overlay) {
                Ok(config) => {
                    let started = Instant::now();
                    let warm = config.shader.files != self.config.shader.files
                        || config.harness.shaders != self.config.harness.shaders;
                    for session in self.sessions.values_mut() {
                        if warm {
                            session.warm_shaders(self.paths.as_ref());
                        }
                        session.apply_config(&config, self.paths.as_ref());
                    }
                    log::debug!("preview applied in {:?}", started.elapsed());
                    self.preview = Some(overlay);
                }
                Err(error) => log::warn!("ignoring startup screen preview: {error}"),
            },
            PreviewRequest::Restore => {
                if self.preview.take().is_some() {
                    for session in self.sessions.values_mut() {
                        session.apply_config(&self.config, self.paths.as_ref());
                        session.apply_appearance(&self.config, self.paths.as_ref());
                    }
                }
            }
            PreviewRequest::Commit => {
                self.preview = None;
                self.reload_config();
            }
        }
    }
}

#[cfg(target_os = "macos")]
impl App {
    /// Carries out a command chosen from the menu bar, as its key binding would.
    fn run_menu_command(&mut self, command: menu::MenuCommand) {
        match command {
            menu::MenuCommand::Action(Action::ReloadConfig) => self.reload_config(),
            menu::MenuCommand::Action(action) => {
                let Some(session) = self.active.and_then(|id| self.sessions.get_mut(&id)) else { return };
                // While searching, Find moves to the next match like its key binding does.
                if action == Action::Search && session.search.is_some() {
                    session.search_step(true, false);
                } else {
                    session.run_action(action);
                }
            }
            menu::MenuCommand::OpenSettings => self.open_settings(),
            menu::MenuCommand::OpenUrl(url) => {
                if let Some(session) = self.active.and_then(|id| self.sessions.get(&id)) {
                    session.open_link(url);
                }
            }
        }
    }
}

impl App {
    /// Runs the startup screen's Settings tab in the active window, in place of its
    /// shell until it closes, as `tron settings` typed there does.
    fn open_settings(&mut self) {
        let Ok(exe) = std::env::current_exe() else { return };
        let mut options = self.spawn_options(&Launch::default());
        // tron itself, also in a Flatpak where the shell's command runs on the host.
        options.program = Some(exe.to_string_lossy().into_owned());
        options.args = vec!["settings".to_owned()];
        let Some(session) = self.active.and_then(|id| self.sessions.get_mut(&id)) else { return };
        if let Err(error) = session.run_in_place(&options, &self.proxy, &self.config, self.paths.as_ref()) {
            log::error!("cannot open settings: {error:#}");
        }
    }
}

impl ApplicationHandler for App {
    fn can_create_surfaces(&mut self, event_loop: &dyn ActiveEventLoop) {
        if !self.sessions.is_empty() {
            return;
        }
        let launch = Launch {
            command: self.cli.command.clone(),
            cwd: self.cli.working_directory.clone(),
            startup: self.show_startup,
            tab: self.cli.startup_tab(),
        };
        self.open_window(event_loop, launch);
    }

    fn new_events(&mut self, _event_loop: &dyn ActiveEventLoop, cause: StartCause) {
        if matches!(cause, StartCause::Init) {
            return;
        }
        let now = Instant::now();
        for session in self.sessions.values_mut() {
            if session.wake_at.is_some_and(|at| at <= now) {
                session.wake_at = None;
                session.window.request_redraw();
            }
            if session.inspector_wake.is_some_and(|at| at <= now)
                && let Some(inspector) = &session.inspector
            {
                session.inspector_wake = None;
                inspector.window().request_redraw();
            }
            if session.harness_notify_at.is_some_and(|at| at <= now) {
                session.harness_notify_at = None;
                if let Some(name) = session.harness_turn.poll_idle(now)
                    && session.harness_config.idle_notify
                    && session.harness_config.should_notify(&name)
                {
                    session.notify(&format!("{name} finished"), "Ready for input.", None);
                }
            }
        }
    }

    /// Sleeps until the earliest window needs to wake.
    fn about_to_wait(&mut self, event_loop: &dyn ActiveEventLoop) {
        let next = self
            .sessions
            .values()
            .flat_map(|session| [session.wake_at, session.inspector_wake, session.harness_notify_at])
            .flatten()
            .min();
        event_loop.set_control_flow(next.map_or(ControlFlow::Wait, ControlFlow::WaitUntil));
    }

    fn proxy_wake_up(&mut self, event_loop: &dyn ActiveEventLoop) {
        if self.config_dirty.swap(false, Ordering::AcqRel) {
            self.reload_config();
        }
        let found = self.update_found.lock().take();
        if let Some(version) = found {
            self.set_update_notice(Some(version));
        }
        #[cfg(target_os = "macos")]
        for command in menu::take_commands() {
            self.run_menu_command(command);
        }
        #[cfg(target_os = "macos")]
        for (raw, step_secs) in macos::take_display_link_ticks() {
            if let Some(session) = self.sessions.iter_mut().find_map(|(&id, s)| (window_key(id) == raw).then_some(s)) {
                if session.occluded {
                    session.set_display_link(DisplayLinkMode::Paused);
                } else {
                    if session.display_link_is_native()
                        && let Some(interval) = display_link_interval(step_secs)
                    {
                        session.frame_interval = interval;
                    }
                    session.display_link_tick = true;
                    session.window.request_redraw();
                }
            }
        }
        #[cfg(target_os = "macos")]
        if macos::take_power_state_changed() {
            for session in self.sessions.values() {
                if !session.occluded {
                    session.window.request_redraw();
                }
            }
        }
        #[cfg(target_os = "macos")]
        for raw in macos::take_activated_windows() {
            if let Some((&id, session)) = self.sessions.iter().find(|&(&id, _)| window_key(id) == raw) {
                self.active = Some(id);
                macos::activate_app();
                session.window.focus_window();
            }
        }
        let ext_dirty = self.external_surface_dirty.swap(false, Ordering::AcqRel);
        let mut closed = Vec::new();
        let mut previews = Vec::new();
        for (&id, session) in &mut self.sessions {
            // The program run in the shell's place ended: the shell comes back.
            let restored = session.suspended.is_some() && session.shared.exited.load(Ordering::Acquire);
            if restored {
                session.restore_shell(&self.config, self.paths.as_ref());
            }
            let output = session.shared.wake_pending.swap(false, Ordering::AcqRel);
            let shader_ready = session.poll_shaders();
            let bg_image_ready = session.poll_background_image();
            let harness_changed = session.harness_watch.take_changed();
            if harness_changed || restored {
                if session.update_harness() && self.preview.is_none() {
                    session.apply_appearance(&self.config, self.paths.as_ref());
                }
                let in_remote = session.harness_watch.in_remote();
                if session.harness_remote && !in_remote {
                    session.app_pointer = None;
                    let mut term = session.shared.term.lock();
                    if !is_local_host(term.cwd_host(), tron_pty::hostname()) {
                        term.clear_cwd();
                    }
                }
                session.harness_remote = in_remote;
            }
            let total_read = session.shared.read_bytes.load(Ordering::Relaxed);
            let read_delta = total_read.saturating_sub(session.harness_read_bytes);
            session.harness_read_bytes = total_read;
            if output || read_delta > 0 {
                session.harness_watch.poke();
                session.hover_cell = None;
            }
            #[cfg(target_os = "macos")]
            if output || read_delta > 0 {
                session.represented_directory_dirty = true;
            }
            if read_delta > 0 && session.harness_config.idle_notify {
                session.harness_notify_at = session.harness_turn.on_output(Instant::now(), read_delta);
            }
            let mut newly_exited = false;
            if !session.exited && session.shared.exited.load(Ordering::Acquire) {
                if session.settings.close_on_exit {
                    closed.push(id);
                    continue;
                }
                session.exited = true;
                newly_exited = true;
                let mut term = session.shared.term.lock();
                Parser::new().advance(&mut *term, b"\r\n\x1b[0;2m[process exited, press any key to close]\x1b[0m");
            }
            let a11y_initial =
                session.accessibility.as_ref().is_some_and(accessibility::Accessibility::has_pending_initial);
            let ext_surface_frame = ext_dirty
                && (session.scene3d.has_external_surfaces() || !session.snapshot.scene3d_placements.is_empty());
            if output || read_delta > 0 || newly_exited || restored || harness_changed {
                let now = Instant::now();
                if newly_exited || restored || now.duration_since(session.last_password_check) >= PASSWORD_PROMPT_POLL {
                    session.last_password_check = now;
                    session.update_password_prompt();
                }
                let events = if newly_exited || restored || session.shared.events_pending.swap(false, Ordering::AcqRel)
                {
                    session.shared.term.lock().take_events()
                } else {
                    Vec::new()
                };
                let modes = Modes::from_bits_truncate(session.shared.modes_bits.load(Ordering::Acquire));
                if !events.is_empty() {
                    let had_program_status = events.iter().any(|e| matches!(e, TermEvent::ProgramStatus(_)));
                    session.handle_events(events);
                    if had_program_status && session.update_harness() && self.preview.is_none() {
                        session.apply_appearance(&self.config, self.paths.as_ref());
                    }
                }
                session.update_pointer_icon(modes);
                if output {
                    session.note_activity();
                }
                if output || read_delta > 0 || newly_exited || restored || ext_surface_frame {
                    session.schedule_redraw();
                }
            } else if shader_ready || bg_image_ready || a11y_initial || ext_surface_frame {
                session.schedule_redraw();
            }
            previews.extend(session.preview_request.take());
        }
        for id in closed {
            self.close_window(event_loop, id);
        }
        for request in previews {
            self.preview(request);
        }
        self.open_requested_windows(event_loop);
    }

    fn window_event(&mut self, event_loop: &dyn ActiveEventLoop, id: WindowId, event: WindowEvent) {
        if self.inspector_event(id, &event) {
            return;
        }
        self.session_event(event_loop, id, event);
        self.open_requested_windows(event_loop);
    }
}

impl App {
    fn open_window(&mut self, event_loop: &dyn ActiveEventLoop, launch: Launch) {
        match self.create_session(event_loop, launch) {
            Ok(session) => {
                // Output or early exit may have arrived while the session was being created.
                let pending_early = session.shared.wake_pending.swap(false, Ordering::AcqRel)
                    || session.shared.exited.load(Ordering::Acquire);
                session.window.request_redraw();
                #[cfg(target_os = "macos")]
                if self.sessions.is_empty() {
                    menu::install(self.proxy.clone(), &session.bindings);
                }
                let id = session.window.id();
                self.active = Some(id);
                self.sessions.insert(id, session);
                if let Some(session) = self.sessions.get_mut(&id) {
                    session.set_update_notice(self.update_notice.clone());
                }
                if pending_early {
                    self.proxy.wake_up();
                }
            }
            Err(error) => {
                log::error!("{error:#}");
                if self.sessions.is_empty() {
                    event_loop.exit();
                }
            }
        }
    }

    /// Closes a window, and quits after the last one.
    fn close_window(&mut self, event_loop: &dyn ActiveEventLoop, id: WindowId) {
        if let Some(mut session) = self.sessions.remove(&id)
            && let Some(ctrl) = &mut session.tmux_control
        {
            let cmd = ctrl.detach_command();
            session.send(cmd);
        }
        if self.active == Some(id) {
            self.active = self.sessions.keys().next().copied();
        }
        if self.sessions.is_empty() {
            event_loop.exit();
        }
    }

    /// Carries out what windows asked the `App` for: windows opened with New
    /// Window, and commands from their command palettes.
    fn open_requested_windows(&mut self, event_loop: &dyn ActiveEventLoop) {
        for session in self.sessions.values_mut() {
            session.start_clipboard_read(event_loop);
        }
        let requests: Vec<Launch> =
            self.sessions.values_mut().filter_map(|session| session.window_request.take()).collect();
        let app_requests: Vec<(WindowId, AppRequest)> =
            self.sessions.iter_mut().filter_map(|(&id, session)| Some((id, session.app_request.take()?))).collect();
        for launch in requests {
            self.open_window(event_loop, launch);
        }
        for (id, request) in app_requests {
            match request {
                AppRequest::ReloadConfig => self.reload_config(),
                AppRequest::OpenSettings => {
                    self.active = Some(id);
                    self.open_settings();
                }
                AppRequest::ToggleInspector => self.toggle_inspector(event_loop, id),
                AppRequest::Update(button) => self.answer_update_notice(id, button),
            }
        }
    }

    /// Opens the inspector for window `id`, or closes the one it has open.
    fn toggle_inspector(&mut self, event_loop: &dyn ActiveEventLoop, id: WindowId) {
        let Some(session) = self.sessions.get_mut(&id) else { return };
        if session.inspector.take().is_some() {
            session.inspector_wake = None;
            session.shared.term.lock().set_inspecting(false);
            return;
        }
        let attributes = WindowAttributes::default()
            .with_title("tron inspector")
            .with_surface_size(LogicalSize::new(INSPECTOR_SIZE.0, INSPECTOR_SIZE.1))
            .with_window_icon(if cfg!(target_os = "macos") { None } else { window_icon() });
        #[cfg(not(target_os = "macos"))]
        let attributes = with_app_id(attributes, event_loop);
        let window = match event_loop.create_window(attributes) {
            Ok(window) => Arc::<dyn Window>::from(window),
            Err(error) => return log::error!("inspector window: {error}"),
        };
        match Inspector::new(&session.renderer.gpu(), window) {
            Ok(inspector) => {
                inspector.window().focus_window();
                session.shared.term.lock().set_inspecting(true);
                session.keys.clear();
                session.inspector = Some(inspector);
                session.draw_inspector();
            }
            Err(error) => log::error!("{error}"),
        }
    }

    /// Gives a window event to the inspector it belongs to. Returns whether one took it.
    fn inspector_event(&mut self, id: WindowId, event: &WindowEvent) -> bool {
        let owner = self
            .sessions
            .iter()
            .find(|(_, session)| session.inspector.as_ref().is_some_and(|inspector| inspector.id() == id))
            .map(|(&owner, _)| owner);
        let Some(session) = owner.and_then(|owner| self.sessions.get_mut(&owner)) else { return false };
        let Some(inspector) = &mut session.inspector else { return false };
        let outcome = inspector.window_event(event);
        if outcome.close {
            session.inspector = None;
            session.inspector_wake = None;
            session.shared.term.lock().set_inspecting(false);
            return true;
        }
        match event {
            WindowEvent::RedrawRequested => session.draw_inspector(),
            _ if outcome.redraw => inspector.window().request_redraw(),
            _ => {}
        }
        true
    }

    /// Shows the notice about a newer release in every window, or hides it.
    fn set_update_notice(&mut self, version: Option<String>) {
        for session in self.sessions.values_mut() {
            session.set_update_notice(version.clone());
        }
        self.update_notice = version;
    }

    /// Carries out the update notice button clicked in window `id`. Every button
    /// closes the notice in all windows until tron starts again.
    fn answer_update_notice(&mut self, id: WindowId, button: panel::NoticeButton) {
        let Some(version) = self.update_notice.clone() else { return };
        match button {
            panel::NoticeButton::Open => {
                if let Some(session) = self.sessions.get(&id) {
                    session.open_link(&update::release_url(&version));
                }
            }
            panel::NoticeButton::Close => {}
            panel::NoticeButton::Skip => {
                if let Some(paths) = &self.paths {
                    update::skip(&paths.data_dir, &version);
                }
            }
        }
        self.set_update_notice(None);
    }

    fn session_event(&mut self, event_loop: &dyn ActiveEventLoop, id: WindowId, event: WindowEvent) {
        let Some(session) = self.sessions.get_mut(&id) else { return };
        if matches!(
            event,
            WindowEvent::KeyboardInput { .. }
                | WindowEvent::Ime(_)
                | WindowEvent::MouseWheel { .. }
                | WindowEvent::PointerMoved { .. }
                | WindowEvent::PointerButton { .. }
                | WindowEvent::Focused(true)
        ) {
            session.note_activity();
        }
        match event {
            WindowEvent::CloseRequested => self.close_window(event_loop, id),
            WindowEvent::RedrawRequested => {
                let presented = session.redraw(event_loop);
                if presented && !session.post_first_frame_done {
                    session.finish_first_frame();
                }
                if let Some(request) = session.preview_request.take() {
                    self.preview(request);
                    return;
                }
                if presented && !self.post_first_frame_done {
                    self.finish_first_frame();
                }
                let Some(session) = self.sessions.get_mut(&id) else { return };
                if session.renderer.is_device_lost() {
                    let config = &self.config;
                    if let Err(error) = session.recreate_renderer(config, self.paths.as_ref(), &self.proxy) {
                        log::error!("cannot recover from GPU device loss: {error:#}");
                        self.close_window(event_loop, id);
                    }
                }
            }
            WindowEvent::SurfaceResized(size) => {
                session.pending_size = Some(size);
                session.window.request_redraw();
            }
            WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
                session.scale_factor = scale_factor;
                session.frame_interval = frame_interval(session.window.as_ref(), self.max_fps);
                session.frame_gaps.clear();
                session.update_top_inset();
                session.update_cursor_style();
                session.set_font_size(session.font_size);
            }
            WindowEvent::ThemeChanged(theme) => {
                session.system_theme = Some(theme);
                session.apply_appearance(&self.config, self.paths.as_ref());
            }
            WindowEvent::ModifiersChanged(modifiers) => {
                session.modifiers = modifiers.state();
                #[cfg(target_os = "macos")]
                {
                    session.option_keys = macos::option_keys(&modifiers);
                }
                session.hover_cell = None;
                session.update_hover();
            }
            WindowEvent::Occluded(occluded) => {
                session.occluded = occluded;
                session.harness_watch.set_occluded(occluded);
                session.renderer.set_occluded(occluded);
                if occluded {
                    session.set_display_link(DisplayLinkMode::Paused);
                } else {
                    session.window.request_redraw();
                }
            }
            WindowEvent::Focused(focused) => {
                // Screenshots show the window as it looks focused, even when the compositor gives no focus.
                let focused = focused || session.screenshot.is_some();
                let changed = focused != session.focused;
                session.focused = focused;
                if focused {
                    self.active = Some(id);
                    session.blink_epoch = Instant::now();
                } else {
                    session.mouse.buttons.clear();
                    if let Some(drag) = session.viewport3d.drag.take() {
                        session.scene3d.end_drag(drag.key);
                    }
                }
                if let Some(accessibility) = &mut session.accessibility {
                    accessibility.set_focused(focused);
                }
                if changed && session.shared.term.lock().modes().contains(Modes::FOCUS_EVENTS) {
                    session.send(if focused { b"\x1b[I".to_vec() } else { b"\x1b[O".to_vec() });
                }
                if changed {
                    session.sync_translucency(&self.config);
                }
                session.window.request_redraw();
            }
            WindowEvent::KeyboardInput { event, .. } => {
                let pressed = event.state == ElementState::Pressed;
                #[allow(deprecated)] // winit's xkb backend still reports Hyper_L/R as NamedKey::Hyper.
                if event.logical_key == Key::Named(NamedKey::Hyper) {
                    session.hyper = pressed;
                }
                if pressed {
                    if session.exited {
                        self.close_window(event_loop, id);
                        return;
                    }
                    session.blink_epoch = Instant::now();
                    session.last_key = Some(session.blink_epoch);
                    if session.trace_latency && session.pending_key.is_none() {
                        session.pending_key = Some(session.blink_epoch);
                    }
                    let action = session.binding_for(&event);
                    if action == Some(Action::ReloadConfig) {
                        self.reload_config();
                        return;
                    }
                    if session.palette.is_some() {
                        match action {
                            Some(Action::CommandPalette) => session.close_palette(),
                            _ => session.palette_key(&event),
                        }
                        return;
                    }
                    if session.hints.is_some() {
                        match action {
                            Some(Action::LinkHints) => session.close_hints(),
                            _ => session.hint_key(&event),
                        }
                        return;
                    }
                    if session.search.is_some() {
                        match action {
                            Some(Action::Search) => session.search_step(true, false),
                            _ => session.search_key(&event),
                        }
                        return;
                    }
                    if session.viewport3d_key(&event) {
                        return;
                    }
                    if let Some(action) = action {
                        session.note_key(&event, Some(action.clone()), None);
                        session.run_action(action);
                        return;
                    }
                } else if session.search.is_some() || session.palette.is_some() {
                    return;
                }
                let mods = input::mods_from_winit(session.key_modifiers(&event), session.hyper, false);
                let encoded = if let Some(pane_term) = session.tmux_control.as_ref().and_then(|c| c.active_pane_term())
                {
                    let key_modes = input::KeyModes {
                        app_cursor: pane_term.modes().contains(Modes::APP_CURSOR),
                        app_keypad: pane_term.modes().contains(Modes::APP_KEYPAD),
                        app_escape: pane_term.modes().contains(Modes::APP_ESCAPE),
                        kitty_flags: pane_term.keyboard_flags(),
                        modify_other_keys: pane_term.modify_other_keys(),
                    };
                    let bytes = input::encode(&event, mods, key_modes);
                    if pressed && bytes.is_some() {
                        session.prepare_input();
                    }
                    bytes
                } else {
                    // Acquire `term` once for both mode inspection and input preparation.
                    let mut cleared_selection = false;
                    let bytes = {
                        let mut term = session.shared.term.lock();
                        let key_modes = input::KeyModes {
                            app_cursor: term.modes().contains(Modes::APP_CURSOR),
                            app_keypad: term.modes().contains(Modes::APP_KEYPAD),
                            app_escape: term.modes().contains(Modes::APP_ESCAPE),
                            kitty_flags: term.keyboard_flags(),
                            modify_other_keys: term.modify_other_keys(),
                        };
                        let bytes = input::encode(&event, mods, key_modes);
                        if pressed && bytes.is_some() {
                            term.grid_mut().reset_display_offset();
                            if term.selection().is_some() {
                                term.set_selection(None);
                                cleared_selection = true;
                            }
                        }
                        bytes
                    };
                    if cleared_selection {
                        session.window.request_redraw();
                    }
                    bytes
                };
                if let Some(bytes) = encoded {
                    if pressed {
                        session.harness_watch.poke();
                        session.note_key(&event, None, Some(&bytes));
                        let is_submit = matches!(event.logical_key, Key::Named(NamedKey::Enter))
                            && !mods.shift
                            && !mods.alt
                            && !session.harness_watch.in_copy_mode();
                        let is_reset = is_cursor_reset_key(&event.logical_key, &bytes);
                        if is_reset {
                            session.cursor_snap_until = Some(session.blink_epoch + CURSOR_SNAP_AFTER_SUBMIT);
                        } else {
                            session.shared.fast_wake.store(true, Ordering::Release);
                        }
                        if session.settings.secure_input_indicator {
                            session.update_password_prompt();
                        }
                        session.harness_turn.on_key(session.blink_epoch, is_submit);
                        session.harness_notify_at = session.harness_turn.next_wake();
                    }
                    session.send_terminal_input(bytes);
                }
            }
            WindowEvent::Ime(Ime::Preedit(text, _)) => {
                session.preedit = (!text.is_empty()).then_some(text);
                session.update_overlays();
                session.window.request_redraw();
            }
            WindowEvent::Ime(Ime::Commit(text)) => {
                session.preedit = None;
                session.update_overlays();
                if session.palette.is_some() {
                    session.palette_text(&text);
                } else if session.search.is_some() {
                    session.search_text(&text);
                } else {
                    session.prepare_input();
                    session.harness_turn.on_key(Instant::now(), text.contains(['\r', '\n']));
                    session.harness_notify_at = session.harness_turn.next_wake();
                    session.send_terminal_input(text.into_bytes());
                }
            }
            WindowEvent::MouseWheel { delta, phase, .. } => {
                if phase == TouchPhase::Started {
                    session.scroll_accumulator = 0.0;
                    session.scroll_x_accumulator = 0.0;
                }
                let (raw_x, raw_y, dx, dy, precise) = match delta {
                    MouseScrollDelta::LineDelta(x, y) => (x, y, x, y, false),
                    MouseScrollDelta::PixelDelta(position) => {
                        let metrics = session.fonts.metrics();
                        let px = position.x as f32;
                        let py = position.y as f32;
                        (px, py, px / metrics.width as f32, py / metrics.height as f32, true)
                    }
                    _ => return,
                };
                log::trace!(
                    target: "tron::scroll",
                    "wheel phase={phase:?} precise={precise} px=({raw_x:.1},{raw_y:.1}) cells=({dx:.2},{dy:.2}) pos={:.2} target={:.2}",
                    session.smooth.position,
                    session.smooth.target,
                );
                // Compare physical deltas before dividing by non-square cell metrics so
                // diagonal vertical swipes are not misclassified as horizontal. Outside
                // mouse-reporting apps horizontal scroll is unused, so always keep `dy`.
                let modes = session.shared.term.lock().modes();
                let (dx, dy) = if session.mouse_reporting(modes) {
                    let (dom_x, dom_y) = dominant_scroll_axis(raw_x, raw_y);
                    (if dom_x == 0.0 { 0.0 } else { dx }, if dom_y == 0.0 { 0.0 } else { dy })
                } else {
                    (0.0, dy)
                };
                if dy != 0.0 && session.viewport3d_wheel(dy) {
                    return;
                }
                if dy != 0.0 {
                    session.scroll_x_accumulator = 0.0;
                    session.scroll(dy, precise);
                } else if dx != 0.0 {
                    session.scroll_accumulator = 0.0;
                    session.scroll_horizontal(dx, precise);
                }
            }
            WindowEvent::PointerMoved { position, .. } => session.pointer_moved(position.x, position.y),
            WindowEvent::DragEntered { id, .. } | WindowEvent::DragPosition { id, .. } => {
                session.drag_over(event_loop, id)
            }
            WindowEvent::DragDropped { id, .. } => session.drag_dropped(id),
            WindowEvent::DragLeft { id } => session.drag_left(id),
            WindowEvent::DataTransferReceived { id: transfer, serial, value } => {
                // Winit hands a clipboard read to the focused window, which
                // need not be the one that asked for it.
                if !self.sessions.values_mut().any(|session| session.clipboard_data(serial, value.as_ref()))
                    && let Some(session) = self.sessions.get_mut(&id)
                {
                    session.drag_data(transfer, value.as_ref());
                }
            }
            WindowEvent::PointerButton { state, position, button: ButtonSource::Mouse(button), .. } => {
                session.mouse.position = (position.x, position.y);
                session.pointer_button(state == ElementState::Pressed, button);
            }
            WindowEvent::PointerButton { state, position, button: ButtonSource::Unknown(code), .. } => {
                session.mouse.position = (position.x, position.y);
                if let Some(sgr_code) = mouse::extra_button_code(code) {
                    session.pointer_extra_button(state == ElementState::Pressed, sgr_code);
                }
            }
            _ => {}
        }
    }
}

impl Session {
    fn send(&self, bytes: Vec<u8>) {
        let _ = self.input.send(bytes);
    }

    /// Sends terminal input bytes to the PTY directly, or via `send-keys -H`
    /// when `tmux -CC` control mode is active.
    fn send_terminal_input(&mut self, bytes: Vec<u8>) {
        if let Some(ctrl) = &mut self.tmux_control {
            for cmd in ctrl.encode_input(&bytes) {
                self.send(cmd);
            }
        } else {
            self.send(bytes);
        }
    }

    /// The terminal modes that change how keys are encoded.
    fn key_modes(&self) -> input::KeyModes {
        if let Some(pane_term) = self.tmux_control.as_ref().and_then(|c| c.active_pane_term()) {
            return input::KeyModes {
                app_cursor: pane_term.modes().contains(Modes::APP_CURSOR),
                app_keypad: pane_term.modes().contains(Modes::APP_KEYPAD),
                app_escape: pane_term.modes().contains(Modes::APP_ESCAPE),
                kitty_flags: pane_term.keyboard_flags(),
                modify_other_keys: pane_term.modify_other_keys(),
            };
        }
        let term = self.shared.term.lock();
        input::KeyModes {
            app_cursor: term.modes().contains(Modes::APP_CURSOR),
            app_keypad: term.modes().contains(Modes::APP_KEYPAD),
            app_escape: term.modes().contains(Modes::APP_ESCAPE),
            kitty_flags: term.keyboard_flags(),
            modify_other_keys: term.modify_other_keys(),
        }
    }

    /// Modifiers for encoding keys.
    #[cfg(not(target_os = "macos"))]
    fn key_modifiers(&self, _event: &KeyEvent) -> ModifiersState {
        self.modifiers
    }

    /// Modifiers for encoding keys. Option keys not configured as Alt compose
    /// characters, which are sent as they are, except with keys where Option
    /// composes nothing, such as Backspace: Option+Backspace deletes a word.
    #[cfg(target_os = "macos")]
    fn key_modifiers(&self, event: &KeyEvent) -> ModifiersState {
        let mut modifiers = self.modifiers;
        if !macos::option_is_alt(self.settings.option_as_alt, self.option_keys)
            && input::option_composes(&event.logical_key)
        {
            modifiers.remove(ModifiersState::ALT);
        }
        modifiers
    }

    /// The modifier held to open links: Ctrl, or Command on macOS where Ctrl+click is a right click.
    fn link_modifier(&self) -> bool {
        #[cfg(not(target_os = "macos"))]
        return self.modifiers.control_key();
        #[cfg(target_os = "macos")]
        return self.modifiers.meta_key();
    }

    /// Scrolls back to the prompt and clears the selection before sending typed input.
    fn prepare_input(&mut self) {
        let mut term = self.shared.term.lock();
        term.grid_mut().reset_display_offset();
        if term.selection().is_some() {
            term.set_selection(None);
            drop(term);
            self.window.request_redraw();
        }
    }

    fn apply_config(&mut self, config: &Config, paths: Option<&Paths>) {
        self.apply_config_inner(config, paths, false);
    }

    fn apply_config_inner(&mut self, config: &Config, paths: Option<&Paths>, initial: bool) {
        if !initial {
            self.settings = Settings::new(config);
            // Smooth scrolling starts from wherever the viewport stands now.
            let offset = self.shared.term.lock().grid().display_offset();
            self.smooth =
                SmoothScroll { position: offset as f32, target: offset as f32, applied: offset, stepped_at: None };
            self.animation_fps = config.shader.fps;
            self.pause_after = pause_after(config.shader.pause_after);
            self.harness_watch.set_names(harness::names(&config.harness));
            self.harness_config = config.harness.clone();
        }
        self.note_activity();
        self.harness_turn.set_idle_timeout(config.harness.idle_timeout());
        if !config.harness.idle_notify {
            self.harness_notify_at = None;
        }
        if let Some(found) = &self.harness_line.harness {
            self.harness_line.color = harness::color(&found.name, &config.harness).unwrap_or(self.harness_line.color);
        }
        let mut problems = Vec::new();
        let (bindings, errors) = config.bindings();
        for error in errors {
            problems.push(format!("keybindings: {error}"));
        }
        self.bindings = bindings;
        #[cfg(target_os = "macos")]
        menu::update(&self.bindings);

        // Font changes rebuild the glyph atlases, which is slow. Previews that only
        // change colors or shaders, like browsing themes, keep them.
        if !initial {
            let font_key = font_config_key(config);
            if font_key != self.applied_font {
                self.applied_font = font_key;
                self.apply_font_config(config, &mut problems);
            }
        }
        self.renderer.set_bidi(config.font.bidi);
        self.renderer.set_vsync(config.window.vsync);
        if !initial {
            self.renderer.set_center_grid(config.window.center_grid);
        }
        self.renderer.set_exit_marks(config.scrollback.exit_marks);
        self.renderer.set_command_dividers(config.scrollback.command_dividers);
        self.renderer.set_command_highlight(config.scrollback.command_highlight);
        self.update_cursor_style();
        self.apply_background_image(config, paths, &mut problems);
        self.apply_theme_and_shaders(config, paths, &mut problems, false);

        self.sync_translucency(config);
        #[cfg(target_os = "macos")]
        macos::set_option_as_alt(self.window.as_ref(), config.window.option_as_alt);

        {
            let mut term = self.shared.term.lock();
            term.set_scrollback_limit(config.scrollback.lines);
            term.set_word_separators(&config.selection.word_separators);
            term.set_default_cursor_shape(match config.cursor.shape {
                tron_config::CursorShape::Block => CursorShape::Block,
                tron_config::CursorShape::Beam => CursorShape::Beam,
                tron_config::CursorShape::Underline => CursorShape::Underline,
            });
            term.set_default_cursor_blink(config.cursor.blinking == tron_config::Blinking::Always);
            term.set_ambiguous_width(config.font.ambiguous_width);
            let limit = config.images.memory_limit as usize * 1024 * 1024;
            term.graphics_mut().set_limits(limit, config.images.file_transfer);
            term.grid_mut().damage_all();
        }
        self.config_problems = problems.clone();
        problems.extend(self.shader_errors.iter().cloned());
        if !initial || !problems.is_empty() {
            self.show_config_errors(problems);
        }
        if !initial {
            self.window.request_redraw();
        }
    }

    fn apply_appearance(&mut self, config: &Config, paths: Option<&Paths>) {
        let mut problems = Vec::new();
        self.apply_theme_and_shaders(config, paths, &mut problems, true);
        if !problems.is_empty() {
            self.show_config_errors(problems);
        }
        self.window.request_redraw();
    }

    fn apply_theme_and_shaders(
        &mut self,
        config: &Config,
        paths: Option<&Paths>,
        problems: &mut Vec<String>,
        use_harness_overrides: bool,
    ) {
        let harness_name =
            if use_harness_overrides { self.harness_line.harness.as_ref().map(|h| h.name.as_str()) } else { None };
        let system_dark = self.system_theme.map(|t| t == WindowTheme::Dark);
        let theme_name = harness_name
            .and_then(|name| config.harness.themes.get(name).map(String::as_str))
            .or_else(|| config.active_theme(system_dark));
        match config.colors_for(theme_name, paths) {
            Ok(colors) => {
                let palette = Palette::from_ansi(
                    colors.foreground.to_array(),
                    colors.background.to_array(),
                    colors.cursor.to_array(),
                    colors.ansi(),
                );
                let reply = {
                    let mut term = self.shared.term.lock();
                    term.set_default_palette(palette);
                    term.take_responses()
                };
                if let Some(reply) = reply {
                    self.send(reply);
                }
                self.window.set_theme(Some(window_theme(colors.background.to_array())));
                self.renderer.set_theme(Theme {
                    cursor_text: colors.cursor_text.map(|c| c.to_array()),
                    selection_background: colors.selection_background.to_array(),
                    selection_foreground: colors.selection_foreground.map(|c| c.to_array()),
                    opacity: config.window.opacity.clamp(0.0, 1.0),
                    unfocused_opacity: config.window.unfocused_opacity.clamp(0.1, 1.0),
                    unfocused_dim: config.window.unfocused_dim.clamp(0.0, 0.8),
                    bold_is_bright: colors.bold_is_bright,
                    minimum_contrast: colors.minimum_contrast,
                });
            }
            Err(error) => problems.push(error.to_string()),
        }

        let shader_files =
            harness_name.and_then(|name| config.harness.shaders.get(name)).unwrap_or(&config.shader.files);
        let shaders: Vec<PostShader> = config
            .shader_sources_for(shader_files, paths)
            .into_iter()
            .filter_map(|source| match source {
                Ok(source) => Some(PostShader { name: source.name, source: source.source }),
                Err(error) => {
                    problems.push(error.to_string());
                    None
                }
            })
            .collect();
        let animation = match config.shader.animation {
            Animation::Auto => None,
            Animation::Always => Some(true),
            Animation::Never => Some(false),
        };
        let chain: Vec<(String, String)> = shaders.iter().map(|s| (s.name.clone(), s.source.clone())).collect();
        if self
            .applied_shaders
            .as_ref()
            .is_none_or(|(applied, applied_animation)| *applied != chain || *applied_animation != animation)
        {
            self.renderer.set_shaders(&shaders, animation);
            self.applied_shaders = Some((chain, animation));
        }
    }

    fn apply_background_image(&mut self, config: &Config, paths: Option<&Paths>, problems: &mut Vec<String>) {
        let Some(raw_path) = config.window.background_image.as_deref().map(str::trim).filter(|s| !s.is_empty()) else {
            self.bg_image_pending = None;
            self.bg_image_rx = None;
            if self.applied_background_image.take().is_some() {
                self.renderer.set_background_image(None);
            }
            return;
        };
        let opacity = config.window.background_image_opacity.clamp(0.0, 1.0);
        let fit = config.window.background_image_fit;
        let key = (raw_path.to_owned(), opacity.to_bits(), fit);
        if self.applied_background_image.as_ref() == Some(&key) || self.bg_image_pending.as_ref() == Some(&key) {
            return;
        }
        let path = resolve_config_path(raw_path, paths);
        // Synchronous decode for deterministic screenshot tests; background thread otherwise
        // so cold startup does not block the first frame on decoding large PNG/JPEG files.
        if std::env::var_os("TRON_SCREENSHOT").is_some() {
            self.bg_image_pending = None;
            self.bg_image_rx = None;
            match std::fs::read(&path)
                .map_err(|e| e.to_string())
                .and_then(|bytes| tron_core::graphics::decode_image_bytes(&bytes).map_err(|e| e.to_string()))
            {
                Ok((width, height, rgba)) => {
                    self.install_background_image(key, width, height, rgba);
                }
                Err(error) => {
                    problems.push(format!("background_image {}: {error}", path.display()));
                    self.renderer.set_background_image(None);
                    self.applied_background_image = None;
                }
            }
            return;
        }
        let (tx, rx) = mpsc::channel();
        self.bg_image_pending = Some(key.clone());
        self.bg_image_rx = Some(rx);
        let proxy = self.proxy.clone();
        let spawned = thread::Builder::new().name("bg-image".into()).spawn(move || {
            let result = std::fs::read(&path)
                .map_err(|e| e.to_string())
                .and_then(|bytes| tron_core::graphics::decode_image_bytes(&bytes).map_err(|e| e.to_string()));
            let _ = tx.send((key, path, result));
            proxy.wake_up();
        });
        if let Err(error) = spawned {
            log::warn!("cannot spawn background image decoder: {error}");
            self.bg_image_pending = None;
            self.bg_image_rx = None;
        }
    }

    fn install_background_image(&mut self, key: BackgroundImageKey, width: u32, height: u32, rgba: Vec<u8>) {
        let opacity = f32::from_bits(key.1);
        let render_fit = match key.2 {
            tron_config::BackgroundImageFit::Cover => BackgroundImageFit::Cover,
            tron_config::BackgroundImageFit::Contain => BackgroundImageFit::Contain,
            tron_config::BackgroundImageFit::Stretch => BackgroundImageFit::Stretch,
        };
        self.renderer.set_background_image(Some(BackgroundImageData { width, height, rgba, opacity, fit: render_fit }));
        self.applied_background_image = Some(key);
    }

    /// Installs a background image decoded on the worker thread. Returns whether
    /// anything changed and a redraw should be scheduled.
    fn poll_background_image(&mut self) -> bool {
        let Some(rx) = &self.bg_image_rx else { return false };
        match rx.try_recv() {
            Ok((key, path, result)) => {
                self.bg_image_rx = None;
                if self.bg_image_pending.as_ref() != Some(&key) {
                    return false;
                }
                self.bg_image_pending = None;
                match result {
                    Ok((width, height, rgba)) => {
                        self.install_background_image(key, width, height, rgba);
                        true
                    }
                    Err(error) => {
                        self.renderer.set_background_image(None);
                        self.applied_background_image = None;
                        let mut problems = self.config_problems.clone();
                        problems.push(format!("background_image {}: {error}", path.display()));
                        problems.extend(self.shader_errors.iter().cloned());
                        self.show_config_errors(problems);
                        true
                    }
                }
            }
            Err(mpsc::TryRecvError::Empty) => false,
            Err(mpsc::TryRecvError::Disconnected) => {
                self.bg_image_rx = None;
                self.bg_image_pending = None;
                false
            }
        }
    }

    /// Installs shaders compiled in the background and shows their errors.
    fn poll_shaders(&mut self) -> bool {
        let installed = self.renderer.poll_shaders();
        if !installed.any {
            return false;
        }
        if let Some(errors) = installed.user_errors {
            self.shader_errors = errors;
            let mut problems = self.config_problems.clone();
            problems.extend(self.shader_errors.iter().cloned());
            if problems != self.config_errors {
                self.show_config_errors(problems);
            }
        }
        self.window.request_redraw();
        true
    }

    /// Compiles every available shader in the background once, so switching
    /// between them on the startup screen does not wait for the GPU compiler.
    fn warm_shaders(&mut self, paths: Option<&Paths>) {
        if std::mem::replace(&mut self.shaders_warmed, true) {
            return;
        }
        let files = tron_config::shader_names(paths);
        let config = Config { shader: tron_config::ShaderConfig { files, ..Default::default() }, ..Config::default() };
        let shaders = config
            .shader_sources(paths)
            .into_iter()
            .flatten()
            .map(|source| PostShader { name: source.name, source: source.source })
            .collect();
        self.renderer.warm_shaders(shaders);
    }

    /// Loads the fonts, features and size from `config`.
    fn apply_font_config(&mut self, config: &Config, problems: &mut Vec<String>) {
        if config.font.family != self.font_family {
            match FontSystem::new(&config.font.family, config.font.size, self.scale_factor) {
                Ok(fonts) => {
                    self.fonts = fonts;
                    self.font_family = config.font.family.clone();
                }
                Err(error) => problems.push(error.to_string()),
            }
        }
        configure_fonts(&mut self.fonts, config);
        self.set_font_size(config.font.size);
    }

    fn update_cursor_style(&mut self) {
        let scale = self.scale_factor as f32;
        let beam_w = self.settings.cursor_beam_width.map_or(0.0, |w| (f32::from(w.max(1)) * scale).round().max(1.0));
        let underline_h =
            self.settings.cursor_underline_height.map_or(0.0, |h| (f32::from(h.max(1)) * scale).round().max(1.0));
        self.renderer.set_cursor_style(self.settings.cursor_smooth_ms, beam_w, underline_h);
    }

    /// Logs configuration problems and shows them at the top of the window for a while.    /// An empty list removes earlier ones.
    fn show_config_errors(&mut self, errors: Vec<String>) {
        for error in &errors {
            log::error!("{error}");
        }
        self.config_errors_until = (!errors.is_empty()).then(|| Instant::now() + CONFIG_ERROR_TIME);
        self.config_errors = errors;
        self.update_overlays();
        self.window.request_redraw();
    }

    /// Commands from the startup screen, accepted only with its token: `shader=on`,
    /// `shader=off`, `scene=<n>` and `params=<x>:<y>:<z>:<w>`, separated by commas.
    fn startup_command(&mut self, token: &str, payload: &str) {
        if self.startup_token.as_deref() != Some(token) {
            log::debug!("ignoring a startup screen command without the right token");
            return;
        }
        let (mut scene, mut params) = self.renderer.startup_params();
        if let Some((last, _)) = &mut self.startup_shader {
            *last = Instant::now();
        }
        for command in payload.split(',') {
            match command {
                "alive" => continue,
                "restore" => {
                    self.preview_request = Some(PreviewRequest::Restore);
                    continue;
                }
                "commit" => {
                    self.preview_request = Some(PreviewRequest::Commit);
                    continue;
                }
                _ => {}
            }
            match command.split_once('=') {
                Some(("preview", encoded)) => {
                    use base64::Engine;
                    match base64::engine::general_purpose::STANDARD.decode(encoded).map(String::from_utf8) {
                        Ok(Ok(toml)) => self.preview_request = Some(PreviewRequest::Show(toml)),
                        _ => log::debug!("startup screen sent an undecodable preview"),
                    }
                }
                Some(("shader", "on")) => {
                    if self.renderer.set_startup_shader(true) && self.startup_shader.is_none() {
                        let marks = self.shared.term.lock().command_marks().count();
                        self.startup_shader = Some((Instant::now(), marks));
                    }
                }
                Some(("shader", "off")) => {
                    self.renderer.set_startup_shader(false);
                    self.startup_shader = None;
                }
                Some(("scene", value)) => scene = value.parse().unwrap_or(scene),
                Some(("params", values)) => {
                    for (slot, value) in params.iter_mut().zip(values.split(':')) {
                        if let Ok(value) = value.parse::<f32>()
                            && value.is_finite()
                        {
                            *slot = value.clamp(-100.0, 100.0);
                        }
                    }
                }
                _ => log::debug!("unknown startup screen command {command:?}"),
            }
        }
        self.renderer.set_startup_params(scene, params);
        self.window.request_redraw();
    }

    /// Shows a desktop notification when the user's settings and the application allow it.
    fn notify(&self, title: &str, body: &str, when: Option<NotifyWhen>) {
        let focused_ok = match (self.settings.notify_mode, when) {
            (NotifyMode::Never, _) => return,
            (NotifyMode::Always, None | Some(NotifyWhen::Always)) => true,
            _ => false,
        };
        // Visibility is not known, so "invisible" counts as unfocused.
        if self.focused && !focused_ok {
            return;
        }
        #[cfg(not(target_os = "macos"))]
        {
            let mut command = Command::new(&self.settings.notify_command);
            command.args(["--app-name", "tron", "--", title, body]);
            spawn_detached(command);
        }
        #[cfg(target_os = "macos")]
        if let Some(command) =
            macos::notify(&self.settings.notify_command, title, body, Some(window_key(self.window.id())))
        {
            spawn_detached(command);
        }
    }

    /// Output of the command at the top of a scrolled view, or of the last command.
    fn command_output(&self) -> Option<(tron_core::Point, tron_core::Point)> {
        let term = self.shared.term.lock();
        let grid = term.grid();
        if grid.display_offset() > 0 {
            let top = grid.viewport_line(0);
            // After jumping to a prompt, the top row is the prompt and output starts below it.
            term.command_output(Some(top)).or_else(|| term.command_output(Some(top + 1)))
        } else {
            term.command_output(None)
        }
    }

    fn handle_events(&mut self, events: Vec<TermEvent>) {
        let mut tmux_dirty = false;
        for event in events {
            match event {
                TermEvent::Bell => {
                    if matches!(self.settings.bell, Bell::Attention | Bell::Both) && !self.focused {
                        self.window.request_user_attention(Some(UserAttentionType::Informational));
                    }
                    if matches!(self.settings.bell, Bell::Visual | Bell::Both) {
                        self.flash_until = Some(Instant::now() + FLASH);
                    }
                    if !self.focused {
                        let recent_key = self.last_key.is_some_and(|at| at.elapsed() < Duration::from_millis(500));
                        if let Some(name) = self.harness_turn.on_bell(Instant::now(), recent_key)
                            && self.harness_config.should_notify(&name)
                        {
                            self.harness_notify_at = None;
                            self.notify(&format!("{name} needs attention"), "Waiting in the terminal.", None);
                        }
                    }
                }
                TermEvent::ClipboardStore { primary, text } => {
                    if self.settings.osc52 != Osc52::Disabled {
                        self.clipboard().store(primary, text);
                    }
                }
                TermEvent::ClipboardLoad { primary, target, terminator } => {
                    if self.settings.osc52 == Osc52::CopyPaste {
                        if self.clipboard().needs_event_loop(primary) {
                            self.clipboard_requests.push_back(ClipboardTarget::Osc52 { target, terminator });
                            continue;
                        }
                        let text = self.clipboard().load(primary).unwrap_or_default();
                        let reply = {
                            let mut term = self.shared.term.lock();
                            term.clipboard_reply(&target, &text, terminator);
                            term.take_responses()
                        };
                        if let Some(reply) = reply {
                            self.send(reply);
                        }
                    } else {
                        // Reply empty so tmux cancels its 5s clipboard query timeout
                        // immediately without exposing clipboard contents.
                        let reply = {
                            let mut term = self.shared.term.lock();
                            term.clipboard_reply(&target, "", terminator);
                            term.take_responses()
                        };
                        if let Some(reply) = reply {
                            self.send(reply);
                        }
                    }
                }
                TermEvent::Notification { title, body, when } => {
                    self.harness_turn.on_explicit_notification();
                    self.harness_notify_at = None;
                    self.notify(&title, &body, when);
                }
                TermEvent::Progress(progress) => {
                    let was_active = self.progress != Progress::Hidden;
                    self.progress = progress;
                    self.renderer.set_progress(progress);
                    if was_active
                        && progress == Progress::Hidden
                        && let Some(name) = self.harness_turn.on_progress_done()
                        && self.harness_config.should_notify(&name)
                    {
                        self.harness_notify_at = None;
                        self.notify(&format!("{name} finished"), "Ready for input.", None);
                    }
                }
                TermEvent::FocusEventsEnabled => {
                    self.send(if self.focused { b"\x1b[I".to_vec() } else { b"\x1b[O".to_vec() });
                }
                TermEvent::ProgramStatus(status) => self.handle_program_status(status),
                TermEvent::TmuxControlEnter => {
                    let (cols, rows) = self.renderer.grid_size();
                    let (ctrl, commands) = tmux_control::TmuxControl::enter(cols, rows);
                    self.tmux_control = Some(ctrl);
                    for cmd in commands {
                        self.send(cmd);
                    }
                }
                TermEvent::TmuxControlLine(line) => {
                    let action = self.tmux_control.as_mut().map(|ctrl| ctrl.handle_line(&line));
                    if let Some(action) = action {
                        for cmd in action.commands {
                            self.send(cmd);
                        }
                        if let Some(title) = action.title {
                            self.program_title = Some(title.clone());
                            self.window.set_title(&title);
                        }
                        if action.exited {
                            self.tmux_control = None;
                            tmux_dirty = false;
                        } else if action.dirty {
                            tmux_dirty = true;
                        }
                    }
                }
                TermEvent::TmuxControlExit => {
                    self.tmux_control = None;
                    tmux_dirty = false;
                    self.window.request_redraw();
                }
                TermEvent::StartupScreen { token, payload } => self.startup_command(&token, &payload),
                TermEvent::PointerShape(name) => self.app_pointer = pointer_icon(&name),
                TermEvent::ColumnsChanged(cols) => {
                    // DECCOLM: resize the window to fit the new width, keeping the height.
                    let metrics = self.fonts.metrics();
                    let padding = padding(self.settings.padding, self.scale_factor);
                    let width = cols as f32 * metrics.width as f32 + 2.0 * padding[0];
                    let height = self.window.surface_size().height;
                    let _ = self.window.request_surface_size(PhysicalSize::new(width.ceil() as u32, height).into());
                }
            }
        }
        if tmux_dirty && let Some(ctrl) = &self.tmux_control {
            let mut term = self.shared.term.lock();
            ctrl.composite_into(&mut term);
            drop(term);
            self.window.request_redraw();
        }
    }

    /// Restarts the time until continuous animations pause, and resumes them.
    fn note_activity(&mut self) {
        let now = Instant::now();
        let paused = self.animations_paused(now);
        self.last_activity = now;
        if paused {
            self.window.request_redraw();
        }
    }

    fn animations_paused(&self, now: Instant) -> bool {
        power_state() == PowerState::Pause
            || self.pause_after.is_some_and(|after| now.duration_since(self.last_activity) >= after)
    }

    fn has_display_link(&self) -> bool {
        #[cfg(target_os = "macos")]
        {
            self.display_link.is_some()
        }
        #[cfg(not(target_os = "macos"))]
        {
            false
        }
    }

    #[cfg(target_os = "macos")]
    fn display_link_is_native(&self) -> bool {
        matches!(self.display_link.as_ref().map(macos::DisplayLink::mode), Some(DisplayLinkMode::Native(_)))
    }

    fn set_display_link(&mut self, mode: DisplayLinkMode) {
        #[cfg(target_os = "macos")]
        if let Some(link) = &mut self.display_link {
            link.set_mode(mode);
        }
        #[cfg(not(target_os = "macos"))]
        let _ = mode;
    }

    fn native_display_link_mode(&self) -> DisplayLinkMode {
        let max_hz = (1.0 / self.fastest_frame.as_secs_f64()).round().clamp(120.0, 240.0) as f32;
        DisplayLinkMode::Native(max_hz)
    }

    /// Redraws at most once per display refresh. Output that arrives faster is
    /// batched into the next frame instead of rendering every chunk.
    fn schedule_redraw(&mut self) {
        if Instant::now() >= self.next_frame {
            self.paced_by_display = true;
            self.window.request_redraw();
        } else if self.has_display_link() {
            self.set_display_link(self.native_display_link_mode());
        } else {
            self.wake_at = Some(self.wake_at.map_or(self.next_frame, |at| at.min(self.next_frame)));
        }
    }

    /// Completes deferred per-window setup (window icon, accessibility, clipboard,
    /// harness watcher) immediately after the first frame is presented.
    fn finish_first_frame(&mut self) {
        self.post_first_frame_done = true;
        #[cfg(not(target_os = "macos"))]
        if let Some(icon) = window_icon() {
            self.window.set_window_icon(Some(icon));
        }
        let _ = self.clipboard();
        if self.accessibility.is_none() && std::env::var_os("TRON_ACCESSIBILITY").is_none_or(|v| v != "0") {
            self.accessibility = accessibility::Accessibility::new(self.proxy.clone(), self.window.as_ref());
        }
        // In a Flatpak the shell's processes are on the host, out of sight.
        if !tron_pty::in_flatpak()
            && let Some(tty) = self.pty.tty_path()
        {
            let io_shared = self.shared.clone();
            harness::spawn(tty, self.pty.child_id(), &self.harness_watch, self.proxy.clone(), move || {
                io_shared
                    .read_bytes
                    .load(Ordering::Relaxed)
                    .wrapping_add(io_shared.written_bytes.load(Ordering::Relaxed))
            });
        }
    }

    fn clipboard(&self) -> &Clipboard {
        self.clipboard.get_or_init(|| Clipboard::new(self.window.as_ref()))
    }

    fn redraw(&mut self, event_loop: &dyn ActiveEventLoop) -> bool {
        // Mouse motion, hover and other input can ask for frames faster than the
        // display shows them. One that comes clearly early waits for its turn.
        let now = Instant::now();
        let from_display_link = std::mem::take(&mut self.display_link_tick);
        // On Wayland (`pre_present_notify`) and macOS 14+ (`CADisplayLink`),
        // hardware vsync already paces redraws so they commit immediately.
        let bypass_pacing = (self.wayland && self.pending_size.is_some()) || from_display_link;
        if !bypass_pacing && too_early(now, self.next_frame, self.frame_interval) {
            log::trace!(
                target: "tron::scroll",
                "redraw early wait={:.2}ms",
                self.next_frame.saturating_duration_since(now).as_secs_f64() * 1000.0,
            );
            if self.has_display_link() {
                self.set_display_link(self.native_display_link_mode());
            } else {
                self.wake_at = Some(self.wake_at.map_or(self.next_frame, |at| at.min(self.next_frame)));
            }
            return false;
        }
        // Skip locking the terminal and rebuilding/staging cells when the GPU
        // has not finished the previous frame yet.
        if self.pending_size.is_none() && !self.capture_requested && self.renderer.is_gpu_busy() {
            let retry = now + GPU_BUSY_POLL;
            self.wake_at = Some(self.wake_at.map_or(retry, |at| at.min(retry)));
            return false;
        }
        self.apply_pending_resize();
        #[cfg(target_os = "macos")]
        {
            self.update_represented_directory();
            self.update_look_up();
        }
        let scroll_wake;
        let alt_screen;
        let pending_title;
        {
            let mut waited_sync = false;
            self.shared.ui_waiting.store(true, Ordering::Release);
            let mut term = self.shared.term.lock();
            self.shared.ui_waiting.store(false, Ordering::Release);
            if term.sync_blocked() {
                drop(term);
                waited_sync = true;
                self.shared.sync.begin_wait();
                self.shared.ui_waiting.store(true, Ordering::Release);
                let mut retry = self.shared.term.lock();
                self.shared.ui_waiting.store(false, Ordering::Release);
                if retry.sync_blocked() {
                    drop(retry);
                    self.shared.sync.wait_for_boundary(SYNC_WAIT);
                    self.shared.ui_waiting.store(true, Ordering::Release);
                    retry = self.shared.term.lock();
                    self.shared.ui_waiting.store(false, Ordering::Release);
                    if retry.sync_blocked() {
                        drop(retry);
                        self.shared.sync.finish_wait();
                        self.wake_at = Some(Instant::now() + SYNC_POLL);
                        return false;
                    }
                }
                term = retry;
            }
            // Moves the viewport before the snapshot is taken, under the same lock
            // so smooth scrolling and snapshot capture are atomic.
            scroll_wake = Self::step_smooth_scroll_locked(
                &mut self.smooth,
                &self.settings,
                &mut self.snapshot,
                &mut self.renderer,
                self.frame_interval,
                &mut term,
                now,
            );
            pending_title = term.take_title();
            term.snapshot(&mut self.snapshot);
            let grid = term.grid();
            let (scrollback, offset) = (grid.scrollback_len(), grid.display_offset());
            // Scrolling through history shows the scrollbar; output growing the history
            // under a scrolled view moves the offset too, but by as much as the history.
            let bar = &mut self.scrollbar;
            if bar.enabled && offset != bar.offset && offset.abs_diff(bar.offset) != scrollback.abs_diff(bar.scrollback)
            {
                bar.shown_at = Some(Instant::now());
            }
            (bar.scrollback, bar.offset) = (scrollback, offset);
            alt_screen = term.is_alt_screen();
            // The startup screen's shader ends when the shell shows its first prompt,
            // or when the screen stopped sending commands without turning it off.
            if let Some((since, marks)) = self.startup_shader
                && (since.elapsed() > STARTUP_SHADER_IDLE || term.command_marks().count() > marks)
            {
                self.startup_shader = None;
                self.renderer.set_startup_shader(false);
                self.preview_request = Some(PreviewRequest::Restore);
            }
            drop(term);
            if waited_sync {
                self.shared.sync.finish_wait();
            }
        }
        if let Some(title) = pending_title {
            self.program_title = (!title.is_empty()).then_some(title);
            self.window.set_title(&window_title(
                self.program_title.as_deref(),
                self.title_directory(),
                std::env::home_dir().as_deref(),
                &self.settings.title,
            ));
        }
        let has_display_link = self.has_display_link();
        let frame_interval = self.frame_interval;
        let mut want_native_vsync = false;
        let mut next_wake: Option<Instant> = None;
        let mut schedule = |at: Instant, vsync_capable: bool| {
            if vsync_capable && has_display_link && at <= now + frame_interval {
                want_native_vsync = true;
            } else {
                next_wake = Some(next_wake.map_or(at, |n| n.min(at)));
            }
        };
        if let Some(due) = scroll_wake {
            schedule(due, true);
        }

        // Cursor blinking.
        let blinking = self.focused
            && match self.settings.blinking {
                Blinking::App => self.snapshot.cursor().blinking,
                Blinking::Always => true,
                Blinking::Never => false,
            };
        let interval = self.settings.blink_interval;
        if blinking && self.settings.fade_blink {
            let elapsed = now.duration_since(self.blink_epoch);
            let alpha = fade_blink_alpha(elapsed, interval);
            self.renderer.set_cursor_hidden(false);
            self.renderer.set_cursor_alpha(alpha);
            if !self.occluded {
                let (delay, vsync) = fade_blink_next_wake(elapsed, interval, frame_interval);
                schedule(now + delay, vsync);
            }
        } else {
            let phase = now.duration_since(self.blink_epoch).as_millis() / interval.as_millis().max(1);
            self.renderer.set_cursor_alpha(1.0);
            self.renderer.set_cursor_hidden(blinking && phase % 2 == 1);
            if blinking {
                schedule(self.blink_epoch + interval * (phase as u32 + 1), false);
            }
        }

        // Configuration errors disappear after a while.
        match self.config_errors_until {
            Some(until) if until <= now => {
                self.config_errors.clear();
                self.config_errors_until = None;
                self.update_overlays();
            }
            Some(until) => schedule(until, false),
            None => {}
        }

        // Visual bell.
        match self.flash_until {
            Some(until) if until > now => {
                self.renderer.set_flash(until.duration_since(now).as_secs_f32() / FLASH.as_secs_f32());
                schedule(now + frame_interval, true);
            }
            Some(_) => {
                self.flash_until = None;
                self.renderer.set_flash(0.0);
            }
            None => {}
        }

        // Animated images.
        if let Some(due) = self.snapshot.next_frame_due {
            schedule(due.max(now + Duration::from_millis(1)), false);
        }

        if let Some(due) = self.update_scrollbar(now, self.snapshot.rows()) {
            schedule(due, true);
        }
        if self.update_edge_fade(now, alt_screen) {
            schedule(now + frame_interval, true);
        }
        if let Some(due) = self.update_harness_line(now) {
            schedule(due, true);
        }
        if let Some(due) = self.update_progress(now) {
            schedule(due, true);
        }
        if let Some(search) = &self.search {
            let view = (self.snapshot.top_line, self.snapshot.rows(), self.snapshot.cols);
            if search.dirty
                || search.cached_view != Some(view)
                || self.snapshot.region_shift.is_some()
                || self.snapshot.damaged.iter().any(|&damaged| damaged)
            {
                self.update_search_highlights();
            }
        }

        let snap_cursor = self.cursor_snap_until.is_some_and(|until| now < until);
        if !snap_cursor {
            self.cursor_snap_until = None;
        }
        self.renderer.set_cursor_snap_forced(snap_cursor);

        // Built without the lock, so the reader keeps parsing meanwhile.
        let t_prep = Instant::now();
        self.scene3d.tick(&self.snapshot, now);
        self.scene3d.sync_and_render(&self.snapshot, self.fonts.metrics(), &mut self.renderer);
        self.renderer.prepare(&self.snapshot, &mut self.fonts, self.focused);
        let prep_ms = t_prep.elapsed().as_secs_f64() * 1000.0;
        if let Some(due) = self.renderer.next_blink_wake(now) {
            schedule(due, false);
        }
        let capture_now = self.screenshot.as_ref().is_some_and(|(_, due)| now >= *due);
        if capture_now && let Some((path, _)) = self.screenshot.take() {
            self.renderer.capture_next_frame(path);
            self.capture_requested = true;
        }
        let t_rend = Instant::now();
        let presented = self.renderer.render(|| self.window.pre_present_notify());
        let rend_ms = t_rend.elapsed().as_secs_f64() * 1000.0;
        if !presented {
            schedule(now + GPU_BUSY_POLL, false);
        }
        let drawn = Instant::now();
        log::trace!(
            target: "tron::scroll",
            "redraw presented={presented} total={:.2}ms prep={prep_ms:.2}ms rend={rend_ms:.2}ms pos={:.2} target={:.2} off={}",
            drawn.duration_since(now).as_secs_f64() * 1000.0,
            self.smooth.position,
            self.smooth.target,
            self.scrollbar.offset,
        );
        // Gaps while the window rests are not frame times; they would dwarf the graph.
        let interval = drawn.duration_since(self.last_frame).as_secs_f32() * 1000.0;
        if self.inspector.is_some() && interval < IDLE_FRAME_MS {
            if self.frame_times.len() == INSPECT_SAMPLES {
                self.frame_times.pop_front();
            }
            self.frame_times.push_back((drawn, interval));
        }
        // Only frames the display paced say anything about its rate; a frame a timer
        // asked for, such as an animation held to `[shader] fps`, says nothing.
        if presented && std::mem::take(&mut self.paced_by_display) {
            self.learn_frame_interval(interval);
        }
        self.last_frame = drawn;
        // The next frame is due one interval after this one was, so timer slop does
        // not add up to a lower frame rate. Early or late frames restart the cadence.
        // When a frame was skipped (`!presented`), keep `next_frame` as-is so the
        // `GPU_BUSY_POLL` retry is not immediately rejected as `too_early`.
        if presented {
            self.next_frame = match now.checked_duration_since(self.next_frame) {
                Some(late) if late < self.frame_interval => self.next_frame + self.frame_interval,
                _ => now + self.frame_interval,
            };
        }
        if let Some(pressed) = self.pending_key
            && presented
            && self.snapshot.damaged.iter().any(|&damaged| damaged)
        {
            log::info!(
                "latency: key press to presented frame {:.2} ms",
                (self.last_frame - pressed).as_secs_f64() * 1000.0
            );
            self.pending_key = None;
        }
        self.update_ime_area();
        let scroll_offset = self.renderer_scroll_offset();
        if let Some(accessibility) = &mut self.accessibility {
            let metrics = self.fonts.metrics();
            let [pad_x, pad_y] = self.renderer.content_origin();
            let layout = accessibility::Layout {
                cell_width: f64::from(metrics.width),
                cell_height: f64::from(metrics.height),
                padding: [f64::from(pad_x), f64::from(pad_y) + f64::from(scroll_offset)],
            };
            if let Some(due) = accessibility.update(&self.snapshot, layout) {
                schedule(due, false);
            }
        }

        // The capture is saved with the next presented frame, which a busy GPU can delay.
        if self.capture_requested && presented {
            event_loop.exit();
            return true;
        }
        if let Some((_, due)) = &self.screenshot {
            schedule(*due, false);
        }
        // Animations stop while nobody can see them. Cursor effects and the startup
        // screen keep the display's rate; backgrounds run at `[shader] fps`.
        let ambient = self.renderer.has_ambient_animation() && !self.animations_paused(now);
        let ambient_interval = animation_interval(self.animation_fps, self.focused, power_state(), self.frame_interval);
        let smooth_anim = self.renderer.has_smooth_animation() || self.scene3d.needs_animation(&self.snapshot);
        if has_display_link {
            let mode = choose_display_link_mode(
                self.occluded,
                want_native_vsync || smooth_anim,
                ambient,
                ambient_interval,
                self.frame_interval,
                self.fastest_frame,
            );
            self.set_display_link(mode);
        } else if !self.occluded {
            if smooth_anim || (ambient && ambient_interval <= self.frame_interval) {
                // The next frame is asked for now, not on a timer: the compositor
                // hands it over when the display is ready, and a timer that fires
                // just after it would wait for the one after that.
                self.paced_by_display = true;
                self.window.request_redraw();
            } else if ambient {
                schedule(self.last_frame + ambient_interval, false);
            }
        }
        self.wake_at = next_wake;
        presented
    }

    /// Tells the input method where the cursor is, so its popup appears there.
    fn update_ime_area(&mut self) {
        let rect = self.renderer.cursor_rect();
        if rect[2] <= 0.0 || self.ime_area == Some(rect) {
            return;
        }
        self.ime_area = Some(rect);
        let data = ImeRequestData::default().with_cursor_area(
            PhysicalPosition::new(f64::from(rect[0]), f64::from(rect[1])).into(),
            PhysicalSize::new(f64::from(rect[2]), f64::from(rect[3])).into(),
        );
        if let Err(error) = self.window.request_ime_update(ImeRequest::Update(data)) {
            log::trace!("IME update failed: {error}");
        }
    }

    /// Follows the height of a title bar drawn over the content, which changes in full screen.
    fn update_top_inset(&mut self) {
        let inset = top_inset(self.window.as_ref());
        if inset != self.top_inset {
            self.top_inset = inset;
            self.renderer.set_padding(padding(self.settings.padding, self.scale_factor), inset);
        }
    }

    /// Applies the latest coalesced surface resize once right before drawing.
    fn apply_pending_resize(&mut self) {
        let Some(size) = self.pending_size.take() else { return };
        self.renderer.resize(size.width, size.height);
        self.update_top_inset();
        self.resize_grid_now();
    }

    fn resize_grid(&mut self) {
        self.resize_grid_now();
        self.window.request_redraw();
    }

    fn resize_grid_now(&mut self) {
        let (cols, rows) = self.renderer.grid_size();
        let metrics = self.fonts.metrics();
        let changed = {
            let mut term = self.shared.term.lock();
            let changed = term.cols() != cols || term.rows() != rows;
            term.resize(cols, rows);
            changed
        };
        let pty_size = (cols, rows, metrics.width, metrics.height);
        if pty_size != self.last_pty_size {
            self.last_pty_size = pty_size;
            if let Err(error) = self.pty.resize(window_size(cols, rows, metrics)) {
                log::warn!("failed to resize pty: {error}");
            }
        }
        if let Some(ctrl) = &mut self.tmux_control {
            if let Some(cmd) = ctrl.resize(cols, rows) {
                let _ = self.input.send(cmd);
            }
            let mut term = self.shared.term.lock();
            ctrl.composite_into(&mut term);
        }
        // The Find box, command palette, update notice, hints, debug label and secure indicator sit at the right edge.
        if changed && self.hints.is_some() {
            self.close_hints();
        }
        if changed
            && (cfg!(debug_assertions)
                || self.password_prompt
                || self.search.is_some()
                || self.palette.is_some()
                || self.update_notice.is_some())
        {
            self.update_overlays();
        }
    }

    fn set_font_size(&mut self, size: f32) {
        self.font_size = size.clamp(4.0, 96.0);
        self.fonts.set_size(self.font_size, self.scale_factor);
        let metrics = self.fonts.metrics();
        self.renderer.set_metrics(metrics, padding(self.settings.padding, self.scale_factor));
        self.shared.term.lock().set_cell_pixels(metrics.width, metrics.height);
        self.resize_grid();
    }

    /// Action bound to a key event, if any.
    fn binding_for(&self, event: &KeyEvent) -> Option<Action> {
        let mods = self.modifiers;
        let combo = |shift: bool, key: BindKey| KeyCombo {
            ctrl: mods.control_key(),
            shift,
            alt: mods.alt_key(),
            super_key: mods.meta_key(),
            key,
        };
        let base = bind_key(&event.key_without_modifiers);
        let logical = bind_key(&event.logical_key);
        let mut candidates = Vec::with_capacity(3);
        if let Some(base) = &base {
            candidates.push(combo(mods.shift_key(), base.clone()));
        }
        if let Some(logical) = logical {
            candidates.push(combo(mods.shift_key(), logical.clone()));
            // Shifted symbols such as `+` also match bindings written without shift.
            if base.as_ref() != Some(&logical) {
                candidates.push(combo(false, logical));
            }
        }
        candidates.iter().find_map(|c| self.bindings.iter().find(|b| &b.combo == c).map(|b| b.action.clone()))
    }

    fn run_action(&mut self, action: Action) {
        match action {
            Action::Copy => self.copy_selection(false),
            Action::Paste => self.paste_from(false),
            Action::PasteSelection => self.paste_from(true),
            Action::IncreaseFontSize => self.set_font_size(self.font_size + 1.0),
            Action::DecreaseFontSize => self.set_font_size(self.font_size - 1.0),
            Action::ResetFontSize => self.set_font_size(self.settings.font_size),
            Action::ScrollLineUp => self.scroll_history(1.0),
            Action::ScrollLineDown => self.scroll_history(-1.0),
            Action::ScrollPageUp | Action::ScrollPageDown => {
                let page = self.shared.term.lock().rows() as f32;
                self.scroll_history(if action == Action::ScrollPageUp { page } else { -page });
            }
            Action::ScrollToTop => self.scroll_history(f32::from(u16::MAX) * 1000.0),
            Action::ScrollToBottom if self.settings.smooth_scroll => self.scroll_smooth(-self.smooth.target),
            Action::ScrollToBottom => {
                self.shared.term.lock().grid_mut().reset_display_offset();
                self.window.request_redraw();
            }
            Action::ClearScrollback => {
                self.shared.term.lock().grid_mut().clear_scrollback();
                self.window.request_redraw();
            }
            Action::Search => {
                self.palette = None;
                self.hints = None;
                self.search = Some(SearchState::default());
                self.update_overlays();
                self.window.request_redraw();
            }
            Action::LinkHints => self.open_hints(),
            Action::CommandPalette => {
                self.search = None;
                self.hints = None;
                self.renderer.set_search_highlights(Vec::new(), None);
                self.palette = Some(panel::PaletteState::default());
                self.update_overlays();
                self.window.request_redraw();
            }
            Action::NewWindow => self.new_window(),
            Action::Inspector => self.app_request = Some(AppRequest::ToggleInspector),
            Action::SendText(text) => {
                self.prepare_input();
                self.send(text.into_bytes());
            }
            Action::SendKey(key) => {
                let modes = self.key_modes();
                if let Some(bytes) =
                    unmodified_key(&key).and_then(|event| input::encode(&event, input::Mods::default(), modes))
                {
                    self.prepare_input();
                    self.send(bytes);
                }
            }
            Action::ScrollToPreviousPrompt | Action::ScrollToNextPrompt => {
                let target = {
                    let mut term = self.shared.term.lock();
                    term.scroll_to_prompt(action == Action::ScrollToPreviousPrompt).then(|| term.top_line())
                };
                if let Some(line) = target {
                    self.renderer.trigger_jump_pulse(line, None);
                }
                self.window.request_redraw();
            }
            Action::SelectCommandOutput | Action::CopyCommandOutput => {
                let Some((start, end)) = self.command_output() else { return };
                let text = {
                    let mut term = self.shared.term.lock();
                    term.set_selection(Some(Selection { kind: SelectionKind::Simple, anchor: start, head: end }));
                    term.scroll_to_line(start.line);
                    term.selection_text()
                };
                if let Some(text) = text {
                    if action == Action::CopyCommandOutput {
                        self.clipboard().store(false, text);
                    } else if self.settings.copy_on_select {
                        self.clipboard().store(true, text);
                    }
                }
                self.window.request_redraw();
            }
            Action::ReloadConfig | Action::None => {}
        }
    }

    fn open_hints(&mut self) {
        self.palette = None;
        self.search = None;
        self.renderer.set_search_highlights(Vec::new(), None);
        let (candidates, top_line) = {
            let term = self.shared.term.lock();
            (term.visible_links(), term.grid().viewport_line(0))
        };
        let links: Vec<LinkMatch> = candidates
            .into_iter()
            .filter(|link| link.file.as_ref().is_none_or(|file| self.resolve_file_link(file).is_some()))
            .collect();
        if links.is_empty() {
            self.hints = None;
            self.update_overlays();
            self.window.request_redraw();
            return;
        }
        let labels = panel::hint_labels(links.len());
        let hints = labels.into_iter().zip(links).collect();
        self.hints = Some(HintState { hints, prefix: String::new(), top_line });
        self.update_overlays();
        self.window.request_redraw();
    }

    fn close_hints(&mut self) {
        self.hints = None;
        self.update_overlays();
        self.window.request_redraw();
    }

    fn hint_key(&mut self, event: &KeyEvent) {
        let Some(state) = &mut self.hints else { return };
        match &event.logical_key {
            Key::Named(NamedKey::Escape) => {
                self.close_hints();
            }
            Key::Named(NamedKey::Backspace) => {
                state.prefix.pop();
                self.update_overlays();
                self.window.request_redraw();
            }
            Key::Character(ch) => {
                let copy = self.modifiers.shift_key() || ch.chars().any(char::is_uppercase);
                let lower = ch.to_lowercase();
                if lower.chars().count() != 1 || !lower.chars().all(|c| c.is_ascii_lowercase()) {
                    return;
                }
                let next = format!("{}{lower}", state.prefix);
                if let Some((_, link)) = state.hints.iter().find(|(label, _)| label == &next).cloned() {
                    self.hints = None;
                    self.update_overlays();
                    self.window.request_redraw();
                    if copy {
                        self.clipboard().store(false, link.uri);
                    } else if let Some(file) = link.file {
                        self.open_file_link(&file);
                    } else {
                        self.open_link(&link.uri);
                    }
                    return;
                }
                if state.hints.iter().any(|(label, _)| label.starts_with(&next)) {
                    state.prefix = next;
                    self.update_overlays();
                    self.window.request_redraw();
                } else {
                    self.close_hints();
                }
            }
            _ => {}
        }
    }

    fn search_key(&mut self, event: &KeyEvent) {
        let Some(search) = &mut self.search else { return };
        match &event.logical_key {
            Key::Named(NamedKey::Escape) => {
                self.search = None;
                self.renderer.set_search_highlights(Vec::new(), None);
                self.shared.term.lock().set_selection(None);
                self.update_overlays();
                self.window.request_redraw();
            }
            Key::Named(NamedKey::Enter) => {
                let backwards = !self.modifiers.shift_key();
                self.search_step(backwards, false);
            }
            Key::Named(NamedKey::Backspace) => {
                search.query.pop();
                self.search_step(true, true);
            }
            Key::Character(ch)
                if (self.modifiers.alt_key() || self.modifiers.control_key()) && ch.eq_ignore_ascii_case("r") =>
            {
                search.regex = !search.regex;
                self.search_step(true, true);
            }
            Key::Character(ch) if self.modifiers.alt_key() && ch.eq_ignore_ascii_case("c") => {
                search.case = match search.case {
                    SearchCase::Smart => SearchCase::Sensitive,
                    SearchCase::Sensitive => SearchCase::Insensitive,
                    SearchCase::Insensitive => SearchCase::Smart,
                };
                self.search_step(true, true);
            }
            _ => {
                if let Some(text) = event.text.clone()
                    && !self.modifiers.control_key()
                    && !self.modifiers.alt_key()
                {
                    self.search_text(&text);
                }
            }
        }
    }

    fn palette_key(&mut self, event: &KeyEvent) {
        let rows = self.renderer.grid_size().1;
        let Some(palette) = &mut self.palette else { return };
        match &event.logical_key {
            Key::Named(NamedKey::Escape) => return self.close_palette(),
            Key::Named(NamedKey::Enter) => return self.run_palette_item(),
            Key::Named(NamedKey::ArrowUp) => palette.move_selection(-1, rows),
            Key::Named(NamedKey::ArrowDown | NamedKey::Tab) => palette.move_selection(1, rows),
            Key::Named(NamedKey::Backspace) => palette.pop_char(),
            _ => match event.text.clone() {
                Some(text) if !self.modifiers.control_key() && !self.modifiers.meta_key() => palette.push_text(&text),
                _ => return,
            },
        }
        self.update_overlays();
        self.window.request_redraw();
    }

    fn palette_text(&mut self, text: &str) {
        if let Some(palette) = &mut self.palette {
            palette.push_text(text);
            self.update_overlays();
            self.window.request_redraw();
        }
    }

    fn close_palette(&mut self) {
        self.palette = None;
        self.update_overlays();
        self.window.request_redraw();
        // The hand shown over a command would stay until the pointer moves.
        let modes = self.shared.term.lock().modes();
        self.update_pointer_icon(modes);
    }

    fn set_update_notice(&mut self, version: Option<String>) {
        if version == self.update_notice {
            return;
        }
        self.update_notice = version;
        self.notice_hover = None;
        self.update_overlays();
        self.window.request_redraw();
        let modes = self.shared.term.lock().modes();
        self.update_pointer_icon(modes);
    }

    /// What the pointer is over on the search box, or `None` while it is closed.
    fn search_hit(&self) -> Option<panel::SearchHit> {
        let search = self.search.as_ref()?;
        let (row, col) = self.renderer.cell_at(self.mouse.position.0, self.mouse.position.1);
        let (cols, rows) = self.renderer.grid_size();
        Some(panel::search_hit(search.case, cols, rows, row, col)).filter(|&hit| hit != panel::SearchHit::Outside)
    }

    /// What the pointer is over on the update notice, or `None` while it is hidden.
    fn notice_hit(&self) -> Option<panel::NoticeHit> {
        let version = self.update_notice.as_deref()?;
        let (row, col) = self.renderer.cell_at(self.mouse.position.0, self.mouse.position.1);
        let (cols, rows) = self.renderer.grid_size();
        Some(panel::notice_hit(version, cols, rows, row, col)).filter(|&hit| hit != panel::NoticeHit::Outside)
    }

    /// What the pointer is over on the command palette, or `None` while it is closed.
    fn palette_hit(&self) -> Option<panel::PaletteHit> {
        let palette = self.palette.as_ref()?;
        let (row, col) = self.renderer.cell_at(self.mouse.position.0, self.mouse.position.1);
        let (cols, rows) = self.renderer.grid_size();
        Some(panel::palette_hit(palette, cols, rows, row, col))
    }

    /// Closes the command palette and runs the highlighted command.
    fn run_palette_item(&mut self) {
        let item = self.palette.as_ref().and_then(panel::PaletteState::selected_item);
        self.close_palette();
        let Some(item) = item else { return };
        match item.command() {
            menu::MenuCommand::Action(Action::ReloadConfig) => self.app_request = Some(AppRequest::ReloadConfig),
            menu::MenuCommand::Action(action) => self.run_action(action),
            menu::MenuCommand::OpenSettings => self.app_request = Some(AppRequest::OpenSettings),
            menu::MenuCommand::OpenUrl(url) => self.open_link(url),
        }
    }

    fn search_text(&mut self, text: &str) {
        if let Some(search) = &mut self.search {
            search.query.extend(text.chars().filter(|c| !c.is_control()));
            self.search_step(true, true);
        }
    }

    /// Moves to the next match. `restart` searches again from the bottom after the query changed.
    fn search_step(&mut self, backwards: bool, restart: bool) {
        let Some(search) = &mut self.search else { return };
        if restart || (search.matcher.is_none() && !search.query.is_empty() && !search.invalid_regex) {
            search.rebuild_matcher();
        } else {
            search.dirty = true;
        }
        {
            let mut term = self.shared.term.lock();
            let from = if restart { None } else { search.current.map(|m| m.start) };
            search.current =
                search.matcher.as_ref().and_then(|matcher| term.search_with_matcher(matcher, from, backwards));
            match search.current {
                Some(found) => {
                    term.set_selection(Some(Selection {
                        kind: SelectionKind::Simple,
                        anchor: found.start,
                        head: found.end,
                    }));
                    term.scroll_to_line(found.start.line);
                }
                None => term.set_selection(None),
            }
        }
        if let Some(found) = self.search.as_ref().and_then(|s| s.current) {
            let cols = (found.start.line == found.end.line).then_some((found.start.col, found.end.col));
            self.renderer.trigger_jump_pulse(found.start.line, cols);
        }
        self.update_search_highlights();
        self.update_overlays();
        self.window.request_redraw();
    }

    fn update_search_highlights(&mut self) {
        let Some(search) = &mut self.search else {
            self.renderer.set_search_highlights(Vec::new(), None);
            return;
        };
        let Some(matcher) = search.matcher.as_ref() else {
            search.match_count = 0;
            search.dirty = false;
            search.cached_view = None;
            self.renderer.set_search_highlights(Vec::new(), None);
            return;
        };
        let (highlights, view) = {
            let term = self.shared.term.lock();
            let grid = term.grid();
            (term.search_visible_matcher(matcher), (grid.viewport_line(0), term.rows(), term.cols()))
        };
        let current = search.current.map(|m| SelectionRange { start: m.start, end: m.end, block: false });
        let count = highlights.len();
        search.cached_view = Some(view);
        search.dirty = false;
        if count != search.match_count {
            search.match_count = count;
            self.update_overlays();
        }
        let ranges =
            highlights.into_iter().map(|m| SelectionRange { start: m.start, end: m.end, block: false }).collect();
        self.renderer.set_search_highlights(ranges, current);
    }

    /// Rebuilds the search box, command palette, config error and IME preedit overlays.
    fn update_overlays(&mut self) {
        let mut overlays = Vec::new();
        let (rows, cols, palette, cursor) = {
            let term = self.shared.term.lock();
            (term.rows(), term.cols(), *term.palette(), term.cursor())
        };
        let mut secure_card = None;
        if cfg!(debug_assertions)
            && let Some(label) = panel::debug_mode_overlay(cols, rows)
        {
            overlays.push(label);
        }
        let show_secure_card = self.settings.secure_input_indicator
            && self.password_prompt
            && self.search.is_none()
            && self.palette.is_none();
        if show_secure_card {
            let has_notice = self.update_notice.is_some();
            let err_rows = self.config_errors.len().min(4);
            let placement = {
                let term = self.shared.term.lock();
                let grid = term.grid();
                let score_fn = |top: usize, left: usize, width: usize, height: usize| {
                    let mut occupied = 0usize;
                    if cursor.row >= top && cursor.row < top + height && cursor.col >= left && cursor.col < left + width
                    {
                        occupied += 1000;
                    }
                    if has_notice && top > rows / 2 && left > cols / 2 {
                        occupied += 1000;
                    }
                    if top < err_rows {
                        occupied += 1000;
                    }
                    for r in top..(top + height).min(rows) {
                        let row = grid.visible_row(r);
                        for c in left..(left + width).min(cols) {
                            if row.cells.get(c).is_some_and(|cell| cell.ch != ' ' && cell.ch != '\0') {
                                occupied += 1;
                            }
                        }
                    }
                    occupied
                };
                panel::secure_input_overlay(cols, rows, &palette, score_fn)
            };
            if let Some((card, (row, col, width))) = placement {
                overlays.extend(card);
                secure_card = Some((row, col, width, panel::SECURE_CARD_HEIGHT));
            }
        }
        self.renderer.set_secure_input(self.settings.secure_input_indicator && self.password_prompt, secure_card);
        if let Some(search) = &self.search {
            let status_owned;
            let status = if search.query.is_empty() {
                " alt+r regex  alt+c case  esc close "
            } else if search.invalid_regex {
                " invalid regex "
            } else if search.current.is_none() {
                " no matches "
            } else if search.match_count > 1 {
                status_owned = format!(" {} visible  ⏎ older  ⇧⏎ newer ", search.match_count);
                &status_owned
            } else {
                " ⏎ older  ⇧⏎ newer  esc close "
            };
            overlays.extend(panel::search_overlays_with(
                &search.query,
                status,
                search.regex,
                search.case,
                cols,
                rows,
                &palette,
            ));
        }
        if let Some(version) = &self.update_notice {
            overlays.extend(panel::notice_overlays(version, self.notice_hover, cols, rows, &palette));
        }
        if let Some(state) = &self.palette {
            overlays.extend(panel::palette_overlays(state, &self.bindings, cols, rows, &palette));
        }
        if let Some(hints) = &self.hints {
            overlays.extend(panel::hint_overlays(&hints.hints, &hints.prefix, cols, rows, hints.top_line, &palette));
        }
        const SHOWN_ERRORS: usize = 4;
        for (row, error) in self.config_errors.iter().take(SHOWN_ERRORS).enumerate() {
            let first_line = error.lines().next().unwrap_or_default();
            let more = if row + 1 == SHOWN_ERRORS && self.config_errors.len() > SHOWN_ERRORS {
                " (more in the log)"
            } else {
                ""
            };
            overlays.push(Overlay {
                row,
                col: 0,
                text: format!(" config: {first_line}{more} "),
                fg: [0xff, 0xff, 0xff],
                bg: [0xb0, 0x30, 0x40],
                transparent: false,
                underline: false,
            });
        }
        if let Some(preedit) = &self.preedit {
            overlays.push(Overlay {
                row: cursor.row,
                col: cursor.col,
                text: preedit.clone(),
                fg: palette.foreground,
                bg: palette.background,
                transparent: false,
                underline: true,
            });
        }
        self.renderer.set_overlays(overlays);
    }

    /// Whether the shell's last OSC 7 report came from a remote host.
    fn cwd_is_remote(&self) -> bool {
        let shared = self.suspended.as_ref().map_or(&self.shared, |shell| &shell.shared);
        let term = shared.term.lock();
        !is_local_host(term.cwd_host(), tron_pty::hostname())
    }

    /// The shell's working directory: reported through OSC 7 when from this host,
    /// else read from the shell process, since shells without integration do not report it.
    fn working_directory(&self) -> Option<PathBuf> {
        let (shared, pty) = match &self.suspended {
            Some(shell) => (&shell.shared, &shell.pty),
            None => (&self.shared, &self.pty),
        };
        let reported = {
            let term = shared.term.lock();
            is_local_host(term.cwd_host(), tron_pty::hostname())
                .then(|| term.cwd().map(percent_decode).map(PathBuf::from))
                .flatten()
        };
        reported.or_else(|| pty.cwd()).filter(|path| path.is_dir())
    }

    /// Runs `options` in this window in place of its shell, which keeps running
    /// out of sight and comes back when the program exits.
    fn run_in_place(
        &mut self,
        options: &SpawnOptions,
        proxy: &EventLoopProxy,
        config: &Config,
        paths: Option<&Paths>,
    ) -> anyhow::Result<()> {
        if self.suspended.is_some() || self.exited {
            return Ok(());
        }
        let (cols, rows) = self.renderer.grid_size();
        let metrics = self.fonts.metrics();
        let mut term = Terminal::new(cols, rows, 0);
        term.set_cell_pixels(metrics.width, metrics.height);
        term.scene3d_mut().set_external_surfaces(self.external_surfaces.is_some());
        let pty = Pty::spawn(options, window_size(cols, rows, metrics))?;
        let shared = Arc::new(Shared::new(term));
        let input = spawn_writer(pty.writer()?, shared.clone())?;
        spawn_reader(pty.reader()?, shared.clone(), WakeProxy::bound(proxy.clone()), input.clone())?;
        // A delayed clipboard result belongs to the terminal that requested it.
        self.clipboard_requests.clear();
        self.clipboard_pending = None;
        self.harness_read_bytes = 0;
        self.harness_turn.set_harness(None);
        self.harness_notify_at = None;
        self.suspended = Some(Suspended {
            pty: std::mem::replace(&mut self.pty, pty),
            shared: std::mem::replace(&mut self.shared, shared),
            input: std::mem::replace(&mut self.input, input),
            app_pointer: self.app_pointer.take(),
        });
        self.hovered_link = None;
        self.hover_cell = None;
        self.search = None;
        // Every row of the new terminal is drawn, not only the ones it changes.
        self.snapshot = Snapshot::default();
        // A new terminal starts with the built-in colors: give it the theme and settings.
        self.apply_config(config, paths);
        self.update_pointer_icon(Modes::empty());
        Ok(())
    }

    /// Brings the shell back after the program run in its place exited. Settings
    /// changed there applied to that program's terminal, so the shell's gets them now.
    fn restore_shell(&mut self, config: &Config, paths: Option<&Paths>) {
        let Some(shell) = self.suspended.take() else { return };
        self.clipboard_requests.clear();
        self.clipboard_pending = None;
        self.pty = shell.pty;
        self.shared = shell.shared;
        self.input = shell.input;
        self.app_pointer = shell.app_pointer;
        self.hovered_link = None;
        self.hover_cell = None;
        self.harness_read_bytes = self.shared.read_bytes.load(Ordering::Relaxed);
        self.harness_turn.set_harness(None);
        self.harness_notify_at = None;
        self.search = None;
        self.snapshot = Snapshot::default();
        self.apply_config(config, paths);
        // The window may have been resized meanwhile.
        self.apply_pending_resize();
        self.resize_grid();
        self.program_title = None;
        let home = std::env::home_dir();
        self.window.set_title(&window_title(None, self.title_directory(), home.as_deref(), &self.settings.title));
        let modes = self.shared.term.lock().modes();
        self.update_pointer_icon(modes);
    }

    /// Gives Look Up the current terminal and cell layout.
    #[cfg(target_os = "macos")]
    fn update_look_up(&self) {
        let mut layout = self.look_up.0.borrow_mut();
        if !Arc::ptr_eq(&layout.shared, &self.shared) {
            layout.shared = self.shared.clone();
        }
        layout.origin = self.renderer.content_origin();
        layout.metrics = self.fonts.metrics();
        layout.grid = self.renderer.grid_size();
        layout.scale_factor = self.scale_factor;
        if layout.font_family != self.font_family {
            layout.font_family.clone_from(&self.font_family);
        }
        layout.font_size = self.font_size;
    }

    /// Applies window transparency and backdrop blur for the effective focused/unfocused opacity
    /// so macOS WindowServer skips backdrop blending and blur whenever the window is currently opaque.
    fn sync_translucency(&mut self, config: &Config) {
        let effective = if self.focused { config.window.opacity } else { config.window.unfocused_opacity };
        let translucent = effective < 1.0 && self.renderer.supports_transparency();
        let blur = translucent && config.window.blur;
        let blur_material = config.window.blur_material;
        if self.applied_translucency != Some((translucent, blur, blur_material)) {
            self.applied_translucency = Some((translucent, blur, blur_material));
            self.window.set_transparent(translucent);
            self.window.set_blur(blur);
            #[cfg(target_os = "macos")]
            macos::set_blur_material(self.window.as_ref(), blur_material);
        }
    }

    /// Follows the shell's directory with the folder icon beside the title.
    #[cfg(target_os = "macos")]
    fn update_represented_directory(&mut self) {
        if !self.represented_directory_dirty || self.represented_directory.1.elapsed() < REPRESENTED_DIRECTORY_POLL {
            return;
        }
        self.represented_directory_dirty = false;
        self.represented_directory.1 = Instant::now();
        let directory = self.working_directory();
        if directory != self.represented_directory.0 {
            macos::set_represented_directory(self.window.as_ref(), directory.as_deref());
            self.represented_directory.0 = directory;
            if self.program_title.is_none() {
                let home = std::env::home_dir();
                self.window.set_title(&window_title(
                    None,
                    self.title_directory(),
                    home.as_deref(),
                    &self.settings.title,
                ));
            }
        }
    }

    /// The folder a window without a program title is named after: the shell's
    /// directory on macOS, beside its folder icon, and none elsewhere.
    fn title_directory(&self) -> Option<&Path> {
        #[cfg(target_os = "macos")]
        return self.represented_directory.0.as_deref();
        #[cfg(not(target_os = "macos"))]
        None
    }

    /// Asks for a window in the shell's directory, opened in this process.
    fn new_window(&mut self) {
        self.window_request = Some(Launch { cwd: self.working_directory(), ..Launch::default() });
    }

    fn open_link(&self, uri: &str) {
        let lower = uri.to_ascii_lowercase();
        if !LINK_SCHEMES.iter().any(|scheme| lower.starts_with(scheme)) {
            log::warn!("not opening link with unsupported scheme: {uri}");
            return;
        }
        let mut command = Command::new(&self.settings.open_command);
        command.arg(uri);
        spawn_detached(command);
    }

    fn resolve_file_link(&self, file: &FileLink) -> Option<PathBuf> {
        let path = if file.path.starts_with("~/") {
            resolve_file_path(&file.path, None, std::env::home_dir().as_deref())?
        } else if Path::new(&file.path).is_absolute() {
            PathBuf::from(&file.path)
        } else if self.cwd_is_remote() {
            return None;
        } else {
            resolve_file_path(&file.path, self.working_directory().as_deref(), None)?
        };
        path.is_file().then_some(path)
    }

    fn open_file_link(&mut self, file: &FileLink) {
        let Some(path) = self.resolve_file_link(file) else {
            log::warn!("file link does not exist: {}", file.path);
            return;
        };
        let configured = self.settings.link_editor.as_deref().map(str::trim).filter(|s| !s.is_empty());
        let env_editor = if configured.is_none() {
            ["VISUAL", "EDITOR"]
                .into_iter()
                .find_map(|key| std::env::var(key).ok().map(|v| v.trim().to_owned()).filter(|v| !v.is_empty()))
        } else {
            None
        };
        let editor = configured.or(env_editor.as_deref());
        let cwd = self.working_directory();
        match file_editor_command(editor, &self.settings.open_command, &path, file.line, file.col) {
            EditorLaunch::Detached(argv) => {
                let Some((program, args)) = argv.split_first() else { return };
                let mut command = Command::new(program);
                command.args(args);
                if let Some(dir) = cwd {
                    command.current_dir(dir);
                }
                spawn_detached(command);
            }
            EditorLaunch::Terminal(argv) => {
                self.window_request = Some(Launch { command: Some(argv), cwd, ..Launch::default() });
            }
        }
    }

    /// Underlines the link under the pointer while Ctrl is held.
    fn update_hover(&mut self) {
        let modes = self.shared.term.lock().modes();
        self.update_hover_with_modes(modes);
    }

    fn update_hover_with_modes(&mut self, modes: Modes) {
        let link = if self.link_modifier() && !self.mouse_reporting(modes) {
            let (row, col) = self.renderer.cell_at(self.mouse.position.0, self.mouse.position.1);
            let candidate = {
                let term = self.shared.term.lock();
                let top_line = term.grid().viewport_line(0);
                if self.hover_cell == Some((row, col, top_line)) {
                    drop(term);
                    self.update_pointer_icon(modes);
                    return;
                }
                self.hover_cell = Some((row, col, top_line));
                term.link_at(term.viewport_point(row, col))
            };
            if candidate == self.hovered_link {
                candidate
            } else {
                candidate.filter(|link| link.file.as_ref().is_none_or(|file| self.resolve_file_link(file).is_some()))
            }
        } else {
            self.hover_cell = None;
            None
        };
        if link != self.hovered_link {
            self.renderer.set_link_highlight(link.as_ref().map(|l| LinkHighlight {
                start: l.start,
                end: l.end,
                id: l.id,
            }));
            self.hovered_link = link;
            self.window.request_redraw();
        }
        self.update_pointer_icon(modes);
    }

    /// Creates a new renderer after the GPU device was lost.
    fn recreate_renderer(
        &mut self,
        config: &Config,
        paths: Option<&Paths>,
        proxy: &EventLoopProxy,
    ) -> anyhow::Result<()> {
        let size = self.window.surface_size();
        let theme = Theme {
            opacity: config.window.opacity.clamp(0.0, 1.0),
            unfocused_opacity: config.window.unfocused_opacity.clamp(0.1, 1.0),
            unfocused_dim: config.window.unfocused_dim.clamp(0.0, 0.8),
            ..Theme::default()
        };
        let metrics = self.fonts.metrics();
        let padding = padding(self.settings.padding, self.scale_factor);
        self.renderer =
            pollster::block_on(Renderer::new(self.window.clone(), size.width, size.height, metrics, padding, theme))?;
        self.scene3d = libtron::Scene3dRenderer::new(self.renderer.gpu());
        if let Some(ref reg) = self.external_surfaces {
            self.scene3d.set_external_surfaces(reg.clone());
        }
        self.viewport3d = Viewport3dState::default();
        self.pending_size = None;
        self.renderer.set_center_grid(config.window.center_grid);
        self.renderer.set_padding(padding, self.top_inset);
        self.resize_grid_now();
        let proxy = proxy.clone();
        self.renderer.set_shader_notify(move || proxy.wake_up());
        // The new renderer has no pipelines: request the shaders again.
        self.applied_shaders = None;
        self.shaders_warmed = false;
        self.apply_config(config, paths);
        log::warn!("renderer recreated after GPU device loss");
        Ok(())
    }

    fn copy_selection(&self, primary: bool) {
        if let Some(text) = self.shared.term.lock().selection_text() {
            self.clipboard().store(primary, text);
        }
    }

    fn paste_from(&mut self, primary: bool) {
        if self.clipboard().needs_event_loop(primary) {
            self.clipboard_requests.push_back(ClipboardTarget::Paste);
            return;
        }
        match self.clipboard().load(primary) {
            Some(text) if !text.is_empty() => self.paste(&text),
            _ if !primary => self.try_paste_image(),
            _ => {}
        }
    }

    fn try_paste_image(&mut self) {
        let Some(png) = self.clipboard().load_image_png() else { return };
        match save_temp_png(&png) {
            Ok(path) => {
                let quoted = shell_quote(&path.to_string_lossy());
                self.paste(&quoted);
            }
            Err(error) => log::warn!("failed to save pasted clipboard image: {error}"),
        }
    }

    /// Keep reads ordered, including repeated paste keys and OSC 52 queries.
    fn start_clipboard_read(&mut self, event_loop: &dyn ActiveEventLoop) {
        while self.clipboard_pending.is_none() {
            let Some(target) = self.clipboard_requests.pop_front() else { break };
            match clipboard::request_text(event_loop) {
                Ok(serial) => self.clipboard_pending = Some((serial, target)),
                Err(error) => {
                    log::debug!("clipboard read failed: {error}");
                    self.finish_clipboard_read(target, None);
                }
            }
        }
    }

    fn clipboard_data(&mut self, serial: AsyncRequestSerial, value: &dyn TypedData) -> bool {
        let Some((pending, _)) = self.clipboard_pending else { return false };
        if serial != pending {
            return false;
        }
        let (_, target) = self.clipboard_pending.take().unwrap();
        let text = value.try_as_string().map_err(|error| log::debug!("clipboard read failed: {error}")).ok();
        self.finish_clipboard_read(target, text);
        true
    }

    fn finish_clipboard_read(&mut self, target: ClipboardTarget, text: Option<String>) {
        match target {
            ClipboardTarget::Paste => match text {
                Some(text) if !text.is_empty() => self.paste(&text),
                _ => self.try_paste_image(),
            },
            ClipboardTarget::Osc52 { target, terminator } => {
                let payload =
                    if self.settings.osc52 == Osc52::CopyPaste { text.as_deref().unwrap_or_default() } else { "" };
                let reply = {
                    let mut term = self.shared.term.lock();
                    term.clipboard_reply(&target, payload, terminator);
                    term.take_responses()
                };
                if let Some(reply) = reply {
                    self.send(reply);
                }
            }
        }
    }

    fn paste(&mut self, text: &str) {
        let bracketed = self.shared.term.lock().modes().contains(Modes::BRACKETED_PASTE);
        let normalized = text.replace("\r\n", "\r").replace('\n', "\r");
        let bytes = if bracketed {
            let safe = sanitize_bracketed_paste(&normalized);
            let mut bytes = Vec::with_capacity(safe.len() + 12);
            bytes.extend_from_slice(b"\x1b[200~");
            bytes.extend_from_slice(safe.as_bytes());
            bytes.extend_from_slice(b"\x1b[201~");
            bytes
        } else {
            normalized.into_bytes()
        };
        if !bracketed && text.contains(['\r', '\n']) {
            self.harness_turn.on_key(Instant::now(), true);
            self.harness_notify_at = self.harness_turn.next_wake();
        }
        self.prepare_input();
        self.send_terminal_input(bytes);
    }

    /// Accepts a drag over the window and asks for its data early: Wayland
    /// ends the transfer as soon as the drop happens.
    fn drag_over(&mut self, event_loop: &dyn ActiveEventLoop, id: DataTransferId) {
        if self.drop.as_ref().is_none_or(|drop| drop.id != id) {
            self.drop = Some(DropState { id, requested: false, text: None, dropped: false });
        }
        if let Err(error) = event_loop.set_valid_dnd_actions(id, &[DndAction::Copy]) {
            log::debug!("cannot accept drag: {error}");
        }
        let Some(drop) = &mut self.drop else { return };
        if drop.requested {
            return;
        }
        drop.requested = [TypeHint::UriList, TypeHint::Plaintext]
            .iter()
            .any(|hint| event_loop.fetch_data_transfer(id, hint).is_ok());
    }

    fn drag_data(&mut self, id: DataTransferId, value: &dyn TypedData) {
        let Some(drop) = self.drop.as_mut().filter(|drop| drop.id == id) else { return };
        if drop.text.is_none() {
            drop.text = dropped_text(value);
        }
        if drop.dropped {
            self.finish_drop();
        }
    }

    fn drag_dropped(&mut self, id: DataTransferId) {
        let Some(drop) = self.drop.as_mut().filter(|drop| drop.id == id) else { return };
        drop.dropped = true;
        if drop.text.is_some() {
            self.finish_drop();
        }
    }

    fn drag_left(&mut self, id: DataTransferId) {
        // Wayland also reports leaving after a drop, before the data arrives.
        if self.drop.as_ref().is_some_and(|drop| drop.id == id && !drop.dropped) {
            self.drop = None;
        }
    }

    fn finish_drop(&mut self) {
        if let Some(text) = self.drop.take().and_then(|drop| drop.text)
            && !text.is_empty()
        {
            self.paste(&text);
            self.window.request_redraw();
        }
    }

    /// Whether `y` (physical pixels) lies in a title bar drawn over the content (macOS).
    fn in_title_bar(&self, y: f64) -> bool {
        y < f64::from(self.top_inset)
    }

    /// Arrow over the title bar and while the application receives mouse events,
    /// I-beam while the mouse selects text (including Shift held over a
    /// mouse-reporting app).
    fn update_pointer_icon(&mut self, modes: Modes) {
        if !modes.intersects(Modes::MOUSE_TRACKING) {
            self.mouse.buttons.clear();
        }
        // A hand over the commands and buttons of tron's own boxes, an arrow over the rest of them.
        let palette = self.palette_hit().filter(|&hit| hit != panel::PaletteHit::Outside);
        let over_palette = palette.is_some();
        let search = self.search_hit();
        let notice = self.notice_hit();
        let icon = if let Some(drag) = self.viewport3d.drag {
            drag.cursor
        } else if matches!(palette, Some(panel::PaletteHit::Entry(_)))
            || matches!(search, Some(panel::SearchHit::Regex | panel::SearchHit::Case))
            || (!over_palette && matches!(notice, Some(panel::NoticeHit::Button(_))))
        {
            CursorIcon::Pointer
        } else if self.in_title_bar(self.mouse.position.1)
            || self.scrollbar.hovered
            || over_palette
            || search.is_some()
            || notice.is_some()
        {
            CursorIcon::Default
        } else if self.hovered_link.is_some() {
            CursorIcon::Pointer
        } else if let Some(cursor) = self.viewport3d_hover_cursor() {
            cursor
        } else if self.mouse_reporting(modes) {
            self.app_pointer.unwrap_or(CursorIcon::Default)
        } else {
            self.app_pointer.unwrap_or(CursorIcon::Text)
        };
        if icon != self.pointer_icon {
            self.pointer_icon = icon;
            self.window.set_cursor(icon.into());
        }
    }

    /// Encodes a mouse report in the format the application selected.
    fn mouse_report(
        &self,
        modes: Modes,
        code: u8,
        pressed: bool,
        motion: bool,
        row: usize,
        col: usize,
    ) -> Option<Vec<u8>> {
        // X10 mode (DECSET 9): press only, no modifiers, no motion, no wheel.
        if modes.contains(Modes::MOUSE_X10)
            && !modes.intersects(Modes::MOUSE_NORMAL | Modes::MOUSE_BUTTON | Modes::MOUSE_ANY)
        {
            if !pressed || motion || code >= 3 {
                return None;
            }
            return mouse::encode(code, true, false, row, col, ModifiersState::empty(), false);
        }
        if modes.contains(Modes::MOUSE_SGR_PIXELS) {
            let (x, y) = self.grid_pixel(self.mouse.position.0, self.mouse.position.1);
            return mouse::encode_pixels(code, pressed, motion, x, y, self.modifiers);
        }
        mouse::encode(code, pressed, motion, row, col, self.modifiers, modes.contains(Modes::MOUSE_SGR))
    }

    /// Pointer position in pixels from the top left of the cell grid, clamped to the grid.
    fn grid_pixel(&self, x: f64, y: f64) -> (u32, u32) {
        let [pad_x, pad_y] = self.renderer.content_origin();
        let metrics = self.fonts.metrics();
        let (cols, rows) = self.renderer.grid_size();
        let width = (cols as u32 * metrics.width).max(1) - 1;
        let height = (rows as u32 * metrics.height).max(1) - 1;
        let clamp = |value: f64, pad: f32, max: u32| (value as f32 - pad).max(0.0).min(max as f32) as u32;
        (clamp(x, pad_x, width), clamp(y, pad_y, height))
    }

    fn mouse_reporting(&self, modes: Modes) -> bool {
        modes.intersects(Modes::MOUSE_TRACKING) && !self.modifiers.shift_key()
    }

    fn hit_3d_viewport(&self, x: f64, y: f64) -> Option<libtron::HitViewport> {
        if self.snapshot.scene3d_placements.is_empty() {
            return None;
        }
        self.scene3d.hit_test(
            &self.snapshot,
            x,
            y,
            self.fonts.metrics(),
            self.renderer.content_origin(),
            self.renderer_scroll_offset(),
        )
    }

    fn viewport3d_hover_cursor(&self) -> Option<CursorIcon> {
        if self.modifiers.shift_key() {
            return None;
        }
        let hit = self.hit_3d_viewport(self.mouse.position.0, self.mouse.position.1)?;
        match &hit.cursor {
            ViewportCursor::Named(name) => pointer_icon(name),
            ViewportCursor::Auto if hit.interaction != InteractionMode::None => Some(CursorIcon::Grab),
            ViewportCursor::Auto => None,
        }
    }

    fn resolve_drag_cursor(cursor: &ViewportCursor) -> CursorIcon {
        match cursor {
            ViewportCursor::Named(name) => pointer_icon(name).unwrap_or(CursorIcon::Grabbing),
            ViewportCursor::Auto => CursorIcon::Grabbing,
        }
    }

    fn emit_viewport3d_cam(&mut self, key: (u32, u32), force: bool) {
        let now = Instant::now();
        if !force
            && self.viewport3d.last_cam_emit.is_some_and(|last| now.duration_since(last) < Duration::from_millis(16))
        {
            return;
        }
        if let Some(cam) = self.scene3d.camera(key) {
            self.viewport3d.last_cam_emit = Some(now);
            self.send(libtron::encode_cam_event(key.0, key.1, &cam));
        }
    }

    fn emit_viewport3d_pick(&mut self, hit: &libtron::HitViewport, x: f64, y: f64, button: u8) {
        if let Some(res) = self.scene3d.pick(hit, x, y) {
            let ev = libtron::PickEvent {
                asset_id: res.asset_id,
                placement_id: res.placement_id,
                button,
                node_index: res.node_index,
                node_name: res.node_name,
                world_pos: res.world_pos,
                world_normal: res.world_normal,
            };
            self.send(libtron::encode_pick_event(&ev));
        }
    }

    fn viewport3d_button(&mut self, pressed: bool, button: MouseButton) -> bool {
        if !pressed {
            if let Some(drag) = self.viewport3d.drag.take() {
                self.scene3d.end_drag(drag.key);
                if drag.pick && drag.moved_px < 4.0 {
                    let (x, y) = self.mouse.position;
                    if let Some(hit) = self.hit_3d_viewport(x, y)
                        && hit.key() == drag.key
                    {
                        self.emit_viewport3d_pick(&hit, x, y, drag.button);
                    }
                }
                if drag.interaction == InteractionMode::App && drag.moved_px >= 4.0 {
                    self.emit_viewport3d_cam(drag.key, true);
                }
                let modes = self.shared.term.lock().modes();
                self.update_pointer_icon(modes);
                if self.scene3d.needs_animation(&self.snapshot) {
                    self.schedule_redraw();
                }
                return true;
            }
            return false;
        }
        if self.modifiers.shift_key() {
            return false;
        }
        let (x, y) = self.mouse.position;
        let Some(hit) = self.hit_3d_viewport(x, y) else {
            self.viewport3d.focused = None;
            return false;
        };
        if hit.interaction == InteractionMode::None {
            return false;
        }
        let key = hit.key();
        let drag_cursor = Self::resolve_drag_cursor(&hit.drag_cursor);
        let btn_code = match button {
            MouseButton::Left => 0u8,
            MouseButton::Middle => 1,
            MouseButton::Right => 2,
            _ => return false,
        };
        match button {
            MouseButton::Left => {
                self.viewport3d.focused = Some(key);
                let now = Instant::now();
                let is_double = self
                    .viewport3d
                    .last_click
                    .is_some_and(|(prev_key, at)| prev_key == key && now.duration_since(at) <= MULTI_CLICK);
                if is_double {
                    self.viewport3d.last_click = None;
                    if self.scene3d.reset_camera(key) {
                        if hit.interaction == InteractionMode::App {
                            self.emit_viewport3d_cam(key, true);
                        }
                        self.schedule_redraw();
                    }
                    return true;
                }
                self.viewport3d.last_click = Some((key, now));
                self.scene3d.begin_drag(key);
                self.viewport3d.drag = Some(Viewport3dDrag {
                    key,
                    pan: self.modifiers.alt_key(),
                    last: (x, y),
                    moved_px: 0.0,
                    button: btn_code,
                    pick: hit.pick,
                    interaction: hit.interaction,
                    cursor: drag_cursor,
                });
                let modes = self.shared.term.lock().modes();
                self.update_pointer_icon(modes);
                true
            }
            MouseButton::Middle => {
                self.viewport3d.focused = Some(key);
                self.scene3d.begin_drag(key);
                self.viewport3d.drag = Some(Viewport3dDrag {
                    key,
                    pan: true,
                    last: (x, y),
                    moved_px: 0.0,
                    button: btn_code,
                    pick: hit.pick,
                    interaction: hit.interaction,
                    cursor: drag_cursor,
                });
                let modes = self.shared.term.lock().modes();
                self.update_pointer_icon(modes);
                true
            }
            MouseButton::Right if hit.pick && hit.interaction == InteractionMode::App => {
                self.viewport3d.focused = Some(key);
                self.emit_viewport3d_pick(&hit, x, y, btn_code);
                true
            }
            _ => false,
        }
    }

    fn viewport3d_moved(&mut self, x: f64, y: f64) -> bool {
        let Some(mut drag) = self.viewport3d.drag else {
            return false;
        };
        let dx = (x - drag.last.0) as f32;
        let dy = (y - drag.last.1) as f32;
        drag.moved_px += (dx * dx + dy * dy).sqrt();
        drag.last = (x, y);
        self.viewport3d.drag = Some(drag);
        let changed = if drag.pan { self.scene3d.pan(drag.key, dx, dy) } else { self.scene3d.orbit(drag.key, dx, dy) };
        if changed {
            if drag.interaction == InteractionMode::App {
                self.emit_viewport3d_cam(drag.key, false);
            }
            self.schedule_redraw();
        }
        true
    }

    fn viewport3d_wheel(&mut self, dy: f32) -> bool {
        let (x, y) = self.mouse.position;
        let Some(hit) = self.hit_3d_viewport(x, y) else {
            return false;
        };
        if hit.interaction == InteractionMode::None {
            return false;
        }
        // In scrollback, bare wheel scrolls history unless this viewport is focused or Ctrl is held.
        let zoom_allowed =
            self.snapshot.alt_screen || self.viewport3d.focused == Some(hit.key()) || self.modifiers.control_key();
        if !zoom_allowed {
            return false;
        }
        if self.scene3d.zoom(hit.key(), dy) {
            if hit.interaction == InteractionMode::App {
                self.emit_viewport3d_cam(hit.key(), false);
            }
            self.schedule_redraw();
        }
        true
    }

    fn viewport3d_key(&mut self, event: &KeyEvent) -> bool {
        let Some(key) = self.viewport3d.focused else {
            return false;
        };
        if self.modifiers.control_key() || self.modifiers.alt_key() || self.modifiers.meta_key() {
            self.viewport3d.focused = None;
            return false;
        }
        match &event.logical_key {
            Key::Named(NamedKey::Escape) => {
                self.viewport3d.focused = None;
                true
            }
            Key::Character(ch) => {
                let changed = match ch.as_str() {
                    "w" | "W" => self.scene3d.set_shading(key, ShadingMode::Wireframe),
                    "n" | "N" => self.scene3d.set_shading(key, ShadingMode::Normals),
                    "m" | "M" => self.scene3d.set_shading(key, ShadingMode::Matcap),
                    "p" | "P" => self.scene3d.set_shading(key, ShadingMode::Pbr),
                    "u" | "U" => self.scene3d.set_shading(key, ShadingMode::Unlit),
                    "r" | "R" => self.scene3d.reset_camera(key),
                    _ => {
                        self.viewport3d.focused = None;
                        return false;
                    }
                };
                if changed {
                    self.schedule_redraw();
                }
                true
            }
            _ => {
                self.viewport3d.focused = None;
                false
            }
        }
    }

    fn pointer_button(&mut self, pressed: bool, button: MouseButton) {
        // The command palette takes clicks on it, before an application reading the
        // mouse sees them. Clicking a command runs it; clicking elsewhere closes it.
        if let Some(hit) = self.palette_hit() {
            match hit {
                panel::PaletteHit::Entry(index) if pressed && button == MouseButton::Left => {
                    if let Some(palette) = &mut self.palette {
                        palette.selected = index;
                    }
                    self.run_palette_item();
                }
                panel::PaletteHit::Outside if pressed => self.close_palette(),
                _ => {}
            }
            return;
        }
        // The search box toggle pills take left clicks on them.
        if let Some(hit) = self.search_hit() {
            if pressed && button == MouseButton::Left {
                match hit {
                    panel::SearchHit::Regex => {
                        if let Some(search) = &mut self.search {
                            search.regex = !search.regex;
                        }
                        self.search_step(true, true);
                    }
                    panel::SearchHit::Case => {
                        if let Some(search) = &mut self.search {
                            search.case = match search.case {
                                SearchCase::Smart => SearchCase::Sensitive,
                                SearchCase::Sensitive => SearchCase::Insensitive,
                                SearchCase::Insensitive => SearchCase::Smart,
                            };
                        }
                        self.search_step(true, true);
                    }
                    panel::SearchHit::Inside | panel::SearchHit::Outside => {}
                }
            }
            return;
        }
        // The update notice takes clicks on it too. Its buttons act on release.
        if let Some(hit) = self.notice_hit() {
            if let panel::NoticeHit::Button(clicked) = hit
                && !pressed
                && button == MouseButton::Left
            {
                self.app_request = Some(AppRequest::Update(clicked));
            }
            return;
        }
        if button == MouseButton::Left {
            if !pressed && self.scrollbar.grab.take().is_some() {
                self.scrollbar.shown_at = Some(Instant::now());
                return;
            }
            if pressed && self.over_scrollbar(self.mouse.position.0) {
                if let Some((top, height)) = self.scrollbar.thumb {
                    // Grabbing the thumb keeps where it was held; clicking beside it centers it there.
                    let y = self.mouse.position.1 as f32;
                    self.scrollbar.grab = Some(if (top..top + height).contains(&y) { y - top } else { height / 2.0 });
                    self.drag_scrollbar(self.mouse.position.1);
                }
                return;
            }
        }
        if self.viewport3d_button(pressed, button) {
            return;
        }
        // Clicks on the title bar move the window; they select nothing.
        if pressed && self.in_title_bar(self.mouse.position.1) {
            return;
        }
        if pressed
            && button == MouseButton::Left
            && self.link_modifier()
            && let Some(link) = self.hovered_link.clone()
        {
            match &link.file {
                Some(file) => self.open_file_link(file),
                None => self.open_link(&link.uri),
            }
            return;
        }
        let (x, y) = self.mouse.position;
        let (row, col) = self.renderer.cell_at(x, y);
        // In native `tmux -CC` control mode, left-clicking another split pane focuses it.
        if pressed
            && button == MouseButton::Left
            && let Some(ctrl) = &mut self.tmux_control
            && let Some((pane_id, _, _)) = ctrl.pane_at(row, col)
            && ctrl.active_pane_id() != Some(pane_id)
        {
            let cmd = ctrl.select_pane(pane_id);
            let mut term = self.shared.term.lock();
            ctrl.composite_into(&mut term);
            drop(term);
            self.send(cmd);
            self.window.request_redraw();
            return;
        }
        let modes = self.shared.term.lock().modes();
        // If a button was pressed while mouse reporting was active, always
        // deliver its release and clear held state even if Shift was pressed mid-drag.
        if !pressed
            && let Some(code) = mouse::button_code(button)
            && let Some(pos) = self.mouse.buttons.iter().position(|&b| b == code)
        {
            self.mouse.buttons.remove(pos);
            if modes.intersects(Modes::MOUSE_TRACKING)
                && let Some(bytes) = self.mouse_report(modes, code, false, false, row, col)
            {
                self.send(bytes);
            }
            self.mouse.last_cell = Some((row, col));
            self.mouse.last_pixel = Some(self.grid_pixel(x, y));
            return;
        }
        if self.mouse_reporting(modes) {
            let Some(code) = mouse::button_code(button) else { return };
            if pressed && !self.mouse.buttons.contains(&code) {
                self.mouse.buttons.push(code);
            }
            if let Some(bytes) = self.mouse_report(modes, code, pressed, false, row, col) {
                self.send(bytes);
            }
            self.mouse.last_cell = Some((row, col));
            self.mouse.last_pixel = Some(self.grid_pixel(x, y));
            return;
        }

        // A right click or Control-click opens the context menu, for this window.
        #[cfg(target_os = "macos")]
        if pressed && (button == MouseButton::Right || (button == MouseButton::Left && self.modifiers.control_key())) {
            self.window.focus_window();
            let has_selection = self.shared.term.lock().selection_text().is_some();
            menu::show_context_menu(self.window.as_ref(), self.mouse.position, has_selection);
            return;
        }

        match (button, pressed) {
            (MouseButton::Left, true) => {
                let now = Instant::now();
                let count = match self.mouse.click {
                    Some((time, r, c, n)) if now - time < MULTI_CLICK && (r, c) == (row, col) => n % 3 + 1,
                    _ => 1,
                };
                self.mouse.click = Some((now, row, col, count));
                let mut term = self.shared.term.lock();
                let point = term.viewport_point(row, col);
                if self.modifiers.shift_key() && term.selection().is_some() {
                    term.update_selection(point);
                    self.mouse.pending_click = false;
                } else {
                    let kind = match count {
                        1 if self.modifiers.alt_key() => SelectionKind::Block,
                        1 => SelectionKind::Simple,
                        2 => SelectionKind::Word,
                        _ => SelectionKind::Line,
                    };
                    term.set_selection(Some(Selection::new(kind, point)));
                    self.mouse.pending_click = count == 1;
                }
                self.mouse.selecting = true;
                drop(term);
                self.window.request_redraw();
            }
            (MouseButton::Left, false) => {
                self.mouse.selecting = false;
                let (text, prompt_move) = {
                    let mut term = self.shared.term.lock();
                    if self.mouse.pending_click {
                        term.set_selection(None);
                        let point = term.viewport_point(row, col);
                        let delta = term.prompt_click_delta(point.line, point.col);
                        let app_cursor = term.modes().contains(Modes::APP_CURSOR);
                        (None, delta.map(|d| (d, app_cursor)))
                    } else {
                        (term.selection_text(), None)
                    }
                };
                if let Some((delta, app_cursor)) = prompt_move {
                    let seq: &[u8] = match (delta < 0, app_cursor) {
                        (true, true) => b"\x1bOD",
                        (true, false) => b"\x1b[D",
                        (false, true) => b"\x1bOC",
                        (false, false) => b"\x1b[C",
                    };
                    self.send(seq.repeat(delta.unsigned_abs()));
                } else if let Some(text) = text
                    && self.settings.copy_on_select
                {
                    self.clipboard().store(true, text);
                }
                self.window.request_redraw();
            }
            (MouseButton::Middle, true) => self.paste_from(true),
            _ => {}
        }
    }

    fn pointer_extra_button(&mut self, pressed: bool, code: u8) {
        let (x, y) = self.mouse.position;
        let (row, col) = self.renderer.cell_at(x, y);
        let modes = self.shared.term.lock().modes();
        if !pressed {
            if let Some(pos) = self.mouse.buttons.iter().position(|&b| b == code) {
                self.mouse.buttons.remove(pos);
                if modes.intersects(Modes::MOUSE_TRACKING)
                    && let Some(bytes) = self.mouse_report(modes, code, false, false, row, col)
                {
                    self.send(bytes);
                }
            }
            return;
        }
        if self.mouse_reporting(modes) {
            if !self.mouse.buttons.contains(&code) {
                self.mouse.buttons.push(code);
            }
            if let Some(bytes) = self.mouse_report(modes, code, true, false, row, col) {
                self.send(bytes);
            }
            self.mouse.last_cell = Some((row, col));
            self.mouse.last_pixel = Some(self.grid_pixel(x, y));
        }
    }

    fn pointer_moved(&mut self, x: f64, y: f64) {
        self.mouse.position = (x, y);
        if self.viewport3d_moved(x, y) {
            return;
        }
        if self.scrollbar.grab.is_some() {
            self.drag_scrollbar(y);
            return;
        }
        // Over the command palette, the pointer highlights the command under it.
        if let Some(hit) = self.palette_hit() {
            if let panel::PaletteHit::Entry(index) = hit
                && let Some(palette) = &mut self.palette
                && palette.selected != index
            {
                palette.selected = index;
                self.update_overlays();
                self.schedule_redraw();
            }
            let modes = self.shared.term.lock().modes();
            self.update_pointer_icon(modes);
            if hit != panel::PaletteHit::Outside {
                return;
            }
        }
        // Over the update notice, the pointer highlights the button under it.
        if self.update_notice.is_some() {
            let hit = self.notice_hit();
            let hover = match hit {
                Some(panel::NoticeHit::Button(button)) => Some(button),
                _ => None,
            };
            if hover != self.notice_hover {
                self.notice_hover = hover;
                self.update_overlays();
                self.schedule_redraw();
            }
            let modes = self.shared.term.lock().modes();
            self.update_pointer_icon(modes);
            if hit.is_some() {
                return;
            }
        }
        let hovered = self.over_scrollbar(x);
        if hovered != self.scrollbar.hovered {
            self.scrollbar.hovered = hovered;
            if !hovered {
                // Fades out after the pointer leaves, as after scrolling.
                self.scrollbar.shown_at = Some(Instant::now());
            }
            self.schedule_redraw();
        }
        if hovered {
            let modes = self.shared.term.lock().modes();
            self.update_pointer_icon(modes);
            return;
        }
        let modes = self.shared.term.lock().modes();
        if self.link_modifier() || self.hovered_link.is_some() {
            self.update_hover_with_modes(modes);
        }
        if !self.snapshot.scene3d_placements.is_empty()
            || !matches!(self.pointer_icon, CursorIcon::Text | CursorIcon::Default)
        {
            self.update_pointer_icon(modes);
        }
        let (row, col) = self.renderer.cell_at(x, y);
        if self.top_inset > 0.0 {
            // Arrow over the title bar, the usual pointer below it.
            self.update_pointer_icon(modes);
            if self.in_title_bar(y) && !self.mouse.selecting {
                return;
            }
        }
        if self.mouse_reporting(modes) {
            let report = modes.contains(Modes::MOUSE_ANY)
                || (modes.contains(Modes::MOUSE_BUTTON) && !self.mouse.buttons.is_empty());
            let pixels = modes.contains(Modes::MOUSE_SGR_PIXELS);
            let pixel = self.grid_pixel(x, y);
            let moved =
                if pixels { self.mouse.last_pixel != Some(pixel) } else { self.mouse.last_cell != Some((row, col)) };
            if report && moved {
                let code = self.mouse.buttons.first().copied().unwrap_or(mouse::NO_BUTTON);
                if let Some(bytes) = self.mouse_report(modes, code, true, true, row, col) {
                    self.send(bytes);
                }
            }
            self.mouse.last_cell = Some((row, col));
            self.mouse.last_pixel = Some(pixel);
            return;
        }
        if !self.mouse.selecting {
            return;
        }
        let edge = f64::from(self.renderer.content_origin()[1]);
        let height = f64::from(self.renderer.size().1);
        let mut term = self.shared.term.lock();
        if y < edge {
            term.scroll_display(1);
        } else if y > height - edge {
            term.scroll_display(-1);
        }
        let point = term.viewport_point(row, col);
        if term.selection().is_some_and(|s| s.head != point) {
            self.mouse.pending_click = false;
            term.update_selection(point);
        }
        drop(term);
        self.schedule_redraw();
    }

    /// Wheel input: reports to the application, sends arrows on the alternate
    /// screen, or scrolls history.
    fn scroll(&mut self, delta: f32, precise: bool) {
        if self.hints.is_some() {
            self.close_hints();
        }
        let over_palette = self.palette_hit().is_some_and(|hit| hit != panel::PaletteHit::Outside);
        let (modes, alt_screen, sync_blocked) = {
            let mut term = self.shared.term.lock();
            (term.modes(), term.is_alt_screen(), term.sync_blocked())
        };
        let reporting = self.mouse_reporting(modes);

        if reporting && !over_palette {
            let Some((dir, count)) = accumulate_mouse_wheel(&mut self.scroll_accumulator, delta, precise) else {
                return;
            };
            let now = Instant::now();
            if !can_emit_mouse_wheel(precise, sync_blocked, self.last_wheel_report, now) {
                return;
            }
            let (row, col) = self.renderer.cell_at(self.mouse.position.0, self.mouse.position.1);
            let code = if dir > 0 { mouse::WHEEL_UP } else { mouse::WHEEL_DOWN };
            if let Some(bytes) = self.mouse_report(modes, code, true, false, row, col) {
                self.send(bytes.repeat(count));
                self.last_wheel_report = Some(now);
            }
            return;
        }

        let lines = if precise { delta } else { delta * self.settings.scroll_multiplier };

        // History scrolls by pixels when smooth scrolling is on; the list of the
        // command palette and the alternate screen step by lines.
        if self.settings.smooth_scroll && !over_palette && !alt_screen {
            self.scroll_accumulator = 0.0;
            self.show_scrollbar();
            self.scroll_smooth(lines);
            return;
        }

        self.scroll_accumulator += lines;
        let whole = self.scroll_accumulator.trunc();
        self.scroll_accumulator -= whole;
        if whole == 0.0 {
            return;
        }
        // The wheel over the command palette scrolls its list.
        if over_palette {
            let rows = self.renderer.grid_size().1;
            if let Some(palette) = &mut self.palette {
                palette.scroll(-(whole as isize), rows);
            }
            self.update_overlays();
            self.window.request_redraw();
            return;
        }
        let count = whole.abs() as usize;

        if alt_screen {
            if modes.contains(Modes::ALTERNATE_SCROLL) {
                let key: &[u8] = match (whole > 0.0, modes.contains(Modes::APP_CURSOR)) {
                    (true, true) => b"\x1bOA",
                    (true, false) => b"\x1b[A",
                    (false, true) => b"\x1bOB",
                    (false, false) => b"\x1b[B",
                };
                self.send(key.repeat(count));
            }
        } else {
            self.show_scrollbar();
            self.scroll_history(whole);
        }
    }

    /// Horizontal wheel input: reports SGR buttons 6/7 (codes 66/67) to mouse-tracking apps.
    fn scroll_horizontal(&mut self, delta: f32, precise: bool) {
        let (modes, sync_blocked) = {
            let mut term = self.shared.term.lock();
            (term.modes(), term.sync_blocked())
        };
        if !self.mouse_reporting(modes) {
            self.scroll_x_accumulator = 0.0;
            return;
        }
        let Some((dir, count)) = accumulate_mouse_wheel(&mut self.scroll_x_accumulator, delta, precise) else {
            return;
        };
        let now = Instant::now();
        if !can_emit_mouse_wheel(precise, sync_blocked, self.last_wheel_report, now) {
            return;
        }
        let (row, col) = self.renderer.cell_at(self.mouse.position.0, self.mouse.position.1);
        let code = if dir > 0 { mouse::WHEEL_LEFT } else { mouse::WHEEL_RIGHT };
        if let Some(bytes) = self.mouse_report(modes, code, true, false, row, col) {
            self.send(bytes.repeat(count));
            self.last_wheel_report = Some(now);
        }
    }

    /// Shows the overlay scrollbar, which fades out again after a moment.
    fn show_scrollbar(&mut self) {
        if self.scrollbar.enabled {
            self.scrollbar.shown_at = Some(Instant::now());
            self.window.request_redraw();
        }
    }

    /// Whether the pointer at `x` is over a visible overlay scrollbar.
    fn over_scrollbar(&self, x: f64) -> bool {
        let zone = 16.0 * self.scale_factor as f32;
        self.scrollbar.visible && x as f32 >= self.renderer.size().0 as f32 - zone
    }

    /// Lays out the overlay scrollbar for the frame and fades it. Returns when it
    /// needs the next frame.
    fn update_scrollbar(&mut self, now: Instant, rows: usize) -> Option<Instant> {
        if !self.scrollbar.enabled {
            return None;
        }
        let scale = self.scale_factor as f32;
        let (width, height) = self.renderer.size();
        let margin = 3.0 * scale;
        let track = (self.top_inset + margin, height as f32 - margin);
        let offset = match self.settings.smooth_scroll {
            true => self.smooth.position,
            false => self.scrollbar.offset as f32,
        };
        let thumb = scrollbar_thumb(track, rows, self.scrollbar.scrollback, offset, 24.0 * scale);
        let active = self.scrollbar.hovered || self.scrollbar.grab.is_some();
        let (alpha, wake) = match self.scrollbar.shown_at {
            _ if active => (1.0, None),
            Some(at) => match now.duration_since(at) {
                elapsed if elapsed < SCROLLBAR_VISIBLE => (1.0, Some(at + SCROLLBAR_VISIBLE)),
                elapsed if elapsed < SCROLLBAR_VISIBLE + SCROLLBAR_FADE => {
                    let faded = (elapsed - SCROLLBAR_VISIBLE).as_secs_f32() / SCROLLBAR_FADE.as_secs_f32();
                    (1.0 - faded, Some(now + self.frame_interval))
                }
                _ => {
                    self.scrollbar.shown_at = None;
                    (0.0, None)
                }
            },
            None => (0.0, None),
        };
        self.scrollbar.track = track;
        self.scrollbar.thumb = thumb;
        self.scrollbar.visible = alpha > 0.0 && thumb.is_some();
        let bar = thumb.filter(|_| alpha > 0.0).map(|(top, thumb_height)| {
            let bar_width = if active { 11.0 } else { 7.0 } * scale;
            let color = match window_theme(self.snapshot.palette.background) {
                WindowTheme::Dark => [255, 255, 255],
                WindowTheme::Light => [0, 0, 0],
            };
            Scrollbar {
                x: width as f32 - bar_width - margin,
                y: top,
                width: bar_width,
                height: thumb_height,
                color,
                alpha: alpha * 0.55,
            }
        });
        self.renderer.set_scrollbar(bar);
        wake
    }

    /// Fades text out at the top edge while history continues above the view, and
    /// at the bottom while the view is scrolled back. Returns whether the fades are
    /// still easing and need another frame.
    fn update_edge_fade(&mut self, now: Instant, alt_screen: bool) -> bool {
        // Full screen programs draw their own bars at the edges: no fade, and none
        // easing out over them either.
        if !self.settings.fade_edges || alt_screen {
            self.edge_fade = EdgeFade::default();
            self.renderer.set_edge_fade(0.0, 0.0);
            return false;
        }
        let position = match self.settings.smooth_scroll {
            true => self.smooth.position,
            false => self.scrollbar.offset as f32,
        };
        let above = (self.scrollbar.scrollback as f32) > position;
        let below = position > 0.0;
        let moving = self.edge_fade.step(now, [above, below]);
        let [top, bottom] = self.edge_fade.strength;
        self.renderer.set_edge_fade(top, bottom);
        moving
    }

    /// Handles structured program status (`OSC 7501`, tmux 3.9+ `programstatus`),
    /// providing native agent state across local, popup, and SSH tmux sessions.
    fn handle_program_status(&mut self, status: tron_core::ProgramStatus) {
        use tron_core::ProgramState;

        if status.state == ProgramState::Clear {
            self.program_status = None;
            return;
        }
        let name = status
            .app
            .clone()
            .or_else(|| self.harness_line.harness.as_ref().map(|h| h.name.clone()))
            .unwrap_or_else(|| "Agent".to_owned());
        let state = status.state;
        let kind = status.kind.clone();
        let msg = status.msg.clone();
        self.program_status = Some(status);
        match state {
            ProgramState::Working => {
                self.harness_turn.on_key(Instant::now(), true);
                self.harness_notify_at = None;
            }
            ProgramState::Idle => {
                self.harness_turn.on_explicit_notification();
                self.harness_notify_at = None;
            }
            ProgramState::Done => {
                let already = self.harness_turn.was_notified();
                self.harness_turn.on_explicit_notification();
                self.harness_notify_at = None;
                if !already && self.harness_config.should_notify(&name) {
                    let body = msg.as_deref().unwrap_or("Ready for input.");
                    self.notify(&format!("{name} finished"), body, None);
                }
            }
            ProgramState::Blocked => {
                self.harness_turn.on_explicit_notification();
                self.harness_notify_at = None;
                if self.harness_config.should_notify(&name) {
                    let title = match kind.as_deref() {
                        Some(k) => format!("{name} needs {k}"),
                        None => format!("{name} needs input"),
                    };
                    let body = msg.as_deref().unwrap_or("Waiting in the terminal.");
                    self.notify(&title, body, None);
                }
            }
            ProgramState::Error => {
                self.harness_turn.on_explicit_notification();
                self.harness_notify_at = None;
                if self.harness_config.should_notify(&name) {
                    let body = msg.as_deref().unwrap_or("Reported an error.");
                    self.notify(&format!("{name} error"), body, None);
                }
            }
            ProgramState::Clear => {}
        }
    }

    /// Synthesizes a harness identity from `OSC 7501` `programstatus` when local
    /// process inspection cannot see inside remote SSH tmux or `display-popup`.
    fn program_status_harness(&self) -> Option<harness::Harness> {
        let status = self.program_status.as_ref()?;
        let app = status.app.as_deref()?;
        let names = harness::names(&self.harness_config);
        let matched = harness::identify(&[app.to_owned()], &names).unwrap_or_else(|| app.to_owned());
        Some(harness::Harness { name: matched, group: 0, starting: true })
    }

    /// Starts the harness line's sweep when a coding agent harness starts, notifies
    /// when its process exits while unfocused (ignoring pane switches and detaches),
    /// and returns whether the active harness name changed.
    fn update_harness(&mut self) -> bool {
        let found = self.harness_watch.found().or_else(|| self.program_status_harness());
        if found == self.harness_line.harness {
            return false;
        }
        let prev_name = self.harness_line.harness.as_ref().map(|h| h.name.clone());
        let next_name = found.as_ref().map(|h| h.name.clone());
        if let Some(prev) = &self.harness_line.harness
            && found.is_none()
            && self.harness_config.should_notify(&prev.name)
            && !self.harness_turn.was_notified()
            && !tron_pty::process_group_alive(prev.group)
        {
            self.notify(&format!("{} finished", prev.name), "Returned to the shell.", None);
        }
        if let Some(prev) = &self.harness_line.harness
            && found.as_ref().is_none_or(|next| next.name != prev.name || next.group != prev.group)
        {
            // Clear a pointer shape left behind by a harness inside tmux, where
            // tmux keeps mouse tracking enabled and does not reset OSC 22.
            self.app_pointer = None;
        }
        if prev_name != next_name {
            self.harness_turn.set_harness(next_name.as_deref());
            self.harness_notify_at = None;
            // Sync read counter so initial startup redraws do not count as a finished turn.
            self.harness_read_bytes = self.shared.read_bytes.load(Ordering::Relaxed);
        }
        if let Some(found) = &found
            && found.starting
            && let Some(color) = harness::color(&found.name, &self.harness_config)
        {
            self.harness_line.color = color;
            self.harness_line.started_at = Some(Instant::now());
            self.window.request_redraw();
        }
        self.harness_line.harness = found;
        prev_name != next_name
    }

    /// Updates the secure input indicator when the terminal toggles canonical no-echo mode.
    fn update_password_prompt(&mut self) {
        let active = self.settings.secure_input_indicator && self.pty.password_prompt();
        if active != self.password_prompt {
            self.password_prompt = active;
            self.update_overlays();
            self.window.request_redraw();
        }
    }

    /// Draws the harness line's sweep. Returns when the next frame is due while it runs.
    fn update_harness_line(&mut self, now: Instant) -> Option<Instant> {
        let width = self.renderer.size().0 as f32;
        let scale = self.scale_factor as f32;
        let tail = (width * 0.3).max(48.0 * scale);
        let head = self
            .harness_line
            .started_at
            .filter(|_| self.harness_config.line)
            .and_then(|started| sweep_head(now.saturating_duration_since(started), width / 2.0, tail));
        if head.is_none() {
            self.harness_line.started_at = None;
        }
        self.renderer.set_glow_line(head.map(|head| GlowLine {
            center: width / 2.0,
            head,
            tail,
            top: 0.0,
            thickness: (1.5 * scale).max(1.0),
            glow: 12.0 * scale,
            color: self.harness_line.color,
        }));
        head.map(|_| now + self.frame_interval)
    }

    /// The color of the harness running in the window, for the progress bar.
    fn harness_color(&self) -> Option<[u8; 3]> {
        let found = self.harness_line.harness.as_ref()?;
        harness::color(&found.name, &self.harness_config)
    }

    /// Draws the progress bar and decides whether new text fades in. Returns when
    /// the next frame is due.
    fn update_progress(&mut self, now: Instant) -> Option<Instant> {
        let mut due: Option<Instant> = None;
        let mut wake = |at: Instant| due = Some(due.map_or(at, |d| d.min(at)));
        let paused = self.animations_paused(now);
        let ambient = now + animation_interval(self.animation_fps, self.focused, power_state(), self.frame_interval);
        let smooth = now + self.frame_interval;
        let palette = &self.snapshot.palette;
        let accent = self.harness_color().unwrap_or(palette.colors[12]);

        // The progress bar eases in, follows the reported fraction, and eases out.
        let bar = &mut self.progress_bar;
        let elapsed = bar.stepped_at.map_or(Duration::ZERO, |at| now.saturating_duration_since(at));
        let k = ease(elapsed, PROGRESS_EASE);
        bar.stepped_at = Some(now);
        let shown = self.settings.progress_bar && self.progress != Progress::Hidden;
        if shown {
            if bar.alpha < 0.01 {
                bar.shown = 0.0;
            }
            if self.progress == Progress::Indeterminate && bar.last != Progress::Indeterminate {
                bar.since = now;
            }
            bar.last = self.progress;
        }
        let fraction = |value: Option<u8>, allow_zero_full: bool| match value {
            None => 1.0,
            Some(0) if allow_zero_full => 1.0,
            Some(v) => f32::from(v) / 100.0,
        };
        let target = match bar.last {
            Progress::Normal(value) => fraction(Some(value), false),
            Progress::Error(value) | Progress::Paused(value) => fraction(value, true),
            Progress::Hidden | Progress::Indeterminate => bar.shown,
        };
        let alpha = if shown { 1.0 } else { 0.0 };
        bar.shown += (target - bar.shown) * k;
        bar.alpha += (alpha - bar.alpha) * k;
        if (target - bar.shown).abs() > 0.001 || (alpha - bar.alpha).abs() > 0.01 {
            wake(smooth);
        } else {
            (bar.shown, bar.alpha) = (target, alpha);
        }
        let width = self.renderer.size().0 as f32;
        let scale = self.scale_factor as f32;
        let streak = |left: f32, right: f32, brightness: [f32; 2], color: [u8; 3]| Streak {
            left,
            right,
            top: self.top_inset,
            thickness: (2.0 * scale).max(1.0),
            glow: 6.0 * scale,
            brightness,
            color,
            alpha: bar.alpha,
        };
        let streaks = match bar.last {
            _ if bar.alpha <= 0.0 => None,
            Progress::Indeterminate => {
                let length = width * 0.25;
                let phase = now.saturating_duration_since(bar.since).as_secs_f32() / PROGRESS_SWEEP.as_secs_f32();
                let head = phase.fract() * (width + length);
                if !paused {
                    wake(ambient);
                }
                Some(streak(head - length, head, [0.0, 1.0], accent))
            }
            Progress::Normal(_) => Some(streak(0.0, width * bar.shown, [0.3, 1.0], accent)),
            Progress::Error(_) => Some(streak(0.0, width * bar.shown, [1.0, 1.0], palette.colors[9])),
            Progress::Paused(_) => Some(streak(0.0, width * bar.shown, [1.0, 1.0], palette.colors[11])),
            Progress::Hidden => None,
        };
        let mut bar_streaks: Vec<Streak> = streaks.into_iter().collect();
        let secure_active = self.settings.secure_input_indicator && self.password_prompt;
        let secure_target = if secure_active { 1.0 } else { 0.0 };
        if paused {
            self.secure_line_span = secure_target;
            self.secure_line_anim = None;
        } else {
            let needs_start = match self.secure_line_anim {
                Some((_, _, expanding)) => expanding != secure_active,
                None => (self.secure_line_span - secure_target).abs() > 0.001,
            };
            if needs_start {
                self.secure_line_anim = Some((now, self.secure_line_span, secure_active));
            }
            if let Some((started_at, start_span, expanding)) = self.secure_line_anim {
                let duration = if expanding { Duration::from_millis(360) } else { Duration::from_millis(260) };
                let t = (now.saturating_duration_since(started_at).as_secs_f32() / duration.as_secs_f32()).min(1.0);
                let eased = 1.0 - (1.0 - t).powi(3);
                self.secure_line_span = start_span + (secure_target - start_span) * eased;
                if t >= 1.0 {
                    self.secure_line_span = secure_target;
                    self.secure_line_anim = None;
                } else {
                    wake(smooth);
                }
            }
        }
        if self.secure_line_span > 0.002 {
            let phase = (now.saturating_duration_since(self.opened_at).as_secs_f32() * 2.2).sin() * 0.5 + 0.5;
            let pulse = if paused { 0.85 } else { 0.65 + 0.30 * phase };
            if secure_active && !paused {
                wake(ambient);
            }
            let center = width * 0.5;
            let half = center * self.secure_line_span;
            let alpha =
                if self.secure_line_anim.is_some() { (self.secure_line_span * 1.4).min(1.0) * pulse } else { pulse };
            bar_streaks.push(Streak {
                left: center - half,
                right: center + half,
                top: self.top_inset,
                thickness: (2.0 * scale).max(1.0),
                glow: 8.0 * scale,
                brightness: [1.0, 1.0],
                color: panel::SECURE_COLOR,
                alpha,
            });
        }
        self.renderer.set_progress_bar(&bar_streaks);

        // Text the harness writes fades in when enabled, but not what typing echoes.
        let typing = self.last_key.is_some_and(|at| now.saturating_duration_since(at) < TYPING_ECHO);
        let fade_in = if self.harness_config.fade_in { self.harness_config.fade_in_ms.min(2000) as u32 } else { 0 };
        self.renderer.set_fade_in(fade_in, self.harness_line.harness.is_some() && !typing);
        due
    }

    /// Takes the gap to the previous frame, and follows the display's rate once
    /// enough frames have been drawn one after another.
    fn learn_frame_interval(&mut self, gap_ms: f32) {
        // A window moved to a faster display would never see a shorter gap while
        // the learned rate caps it, so the fastest monitor's frame is tried again
        // now and then and kept only if the frames that follow are that quick.
        if self.probed_at.elapsed() > FRAME_PROBE && self.frame_interval > self.fastest_frame {
            self.probed_at = Instant::now();
            self.frame_interval = self.fastest_frame;
            self.frame_gaps.clear();
            return;
        }
        if self.frame_gaps.len() == FRAME_GAPS {
            self.frame_gaps.pop_front();
        }
        self.frame_gaps.push_back(gap_ms);
        let Some(measured) = learned_frame_interval(&self.frame_gaps) else { return };
        // No display here is quicker than the quickest monitor, whatever a pair of
        // frames delivered together suggests, and the window's own pacing can only
        // make the gaps longer. So the measurement is read as "which display", not
        // as a rate of its own, and it has to differ clearly to be believed.
        let measured = measured.max(self.fastest_frame);
        let changed = measured > self.frame_interval.mul_f32(SLOWER_DISPLAY)
            || measured.mul_f32(SLOWER_DISPLAY) < self.frame_interval;
        if changed {
            log::debug!("display draws a frame every {:.2} ms", measured.as_secs_f32() * 1000.0);
            self.frame_interval = measured;
        }
    }

    /// Draws the inspector window, with fresh readings unless it is paused.
    fn draw_inspector(&mut self) {
        let wanted = self.inspector.as_ref().is_some_and(Inspector::wants_report);
        let report = wanted.then(|| self.inspect_report());
        let Some(inspector) = &mut self.inspector else { return };
        self.inspector_wake = Some(inspector.draw(report));
        if let Some(text) = inspector.take_copied() {
            self.clipboard().store(false, text);
        }
    }

    /// Everything the inspector shows, read once per its frames.
    fn inspect_report(&mut self) -> tron_inspect::Report {
        use tron_inspect as inspect;

        let now = Instant::now();
        let (read, written) =
            (self.shared.read_bytes.load(Ordering::Relaxed), self.shared.written_bytes.load(Ordering::Relaxed));
        let (last_read, last_written, marked) = self.io_mark;
        let elapsed = now.duration_since(marked).as_secs_f64().max(1e-3);
        let (read_rate, write_rate) = ((read - last_read) as f64 / elapsed, (written - last_written) as f64 / elapsed);
        // Input can draw the window faster than the readings move, so samples are
        // taken on a cadence of their own: one bar is one span of time, not one frame.
        if now.duration_since(marked) >= INSPECT_SAMPLE {
            push_sample(&mut self.read_samples, read_rate as f32);
            self.io_mark = (read, written, now);
        }
        let io = inspect::Io {
            read,
            written,
            read_rate,
            write_rate,
            read_history: self.read_samples.iter().copied().collect(),
        };

        let metrics = self.fonts.metrics();
        let (cols, rows) = self.renderer.grid_size();
        let [pad_x, pad_y] = padding(self.settings.padding, self.scale_factor);
        let term = self.shared.term.lock();
        let modes = term.modes();
        let cursor = term.cursor();
        let grid = term.grid();
        let (scrollback, offset) = (grid.scrollback_len(), grid.display_offset());
        let selection = term.selection_range().map(|range| {
            format!(
                "line {} col {} to line {} col {}",
                range.start.line, range.start.col, range.end.line, range.end.col
            )
        });
        let report = inspect::Report {
            session: inspect::SessionInfo {
                title: self.settings.title.clone(),
                program_title: self.program_title.clone(),
                shell: foreground_command(&self.pty),
                pid: Some(self.pty.child_id()),
                tty: self.pty.tty_path().map(|path| path.display().to_string()),
                working_directory: match (term.cwd_host(), term.cwd()) {
                    (Some(host), Some(path)) if !is_local_host(Some(host), tron_pty::hostname()) => {
                        Some(format!("{host}:{path}"))
                    }
                    (_, path) => path.map(str::to_owned),
                },
                harness: self.harness_line.harness.as_ref().map(|found| found.name.clone()),
                uptime: now.duration_since(self.opened_at),
                exited: self.exited,
            },
            grid: inspect::GridInfo {
                cols,
                rows,
                cell: (metrics.width, metrics.height),
                surface: self.renderer.size(),
                scale: self.scale_factor,
                padding: (pad_x, pad_y),
                scrollback,
                scrollback_limit: grid.max_scrollback(),
                top_line: grid.viewport_line(0),
                bottom_line: grid.viewport_line(rows.saturating_sub(1)),
                offset: match self.settings.smooth_scroll {
                    true => self.smooth.position,
                    false => offset as f32,
                },
                alt_screen: term.is_alt_screen(),
                selection,
                marks: term.command_marks().count(),
                images: self.snapshot.placements.len(),
                mouse: inspect::Mouse {
                    position: self.mouse.position,
                    cell: self.renderer.cell_at(self.mouse.position.0, self.mouse.position.1),
                    reporting: mouse_reporting_name(modes),
                    hovered_link: self.hovered_link.as_ref().map(|link| link.uri.clone()),
                },
            },
            cursor: inspect::CursorInfo {
                row: cursor.row,
                col: cursor.col,
                shape: match cursor.shape {
                    CursorShape::Block => "block",
                    CursorShape::Beam => "beam",
                    CursorShape::Underline => "underline",
                },
                visible: cursor.visible,
                blinking: cursor.blinking,
                keyboard_flags: term.keyboard_flags(),
            },
            modes: modes_report(modes),
            parser: term.stats().clone(),
            io,
            render: self.renderer.stats(),
            frames: inspect::Frames {
                // The rate of the last second only: a window that drew quickly a
                // minute ago is not drawing quickly now.
                fps: frame_rate(&self.frame_times, now),
                last_ms: self.frame_times.back().map_or(0.0, |&(_, ms)| ms),
                since_last: now.duration_since(self.last_frame).as_secs_f32(),
                target_ms: self.frame_interval.as_secs_f32() * 1000.0,
                history: self.frame_times.iter().map(|&(_, ms)| ms).collect(),
                animated: self.renderer.is_animated(),
                animations_paused: self.animations_paused(now),
                occluded: self.occluded,
                focused: self.focused,
            },
            keys: self.keys.iter().cloned().collect(),
            input: inspect::InputState {
                modifiers: held_modifiers(self.modifiers, self.hyper),
                preedit: self.preedit.clone(),
                bindings: self.bindings.len(),
                search_open: self.search.is_some(),
                palette_open: self.palette.is_some(),
            },
            cursor_rect: self.renderer.cursor_rect(),
            font: inspect::FontInfo {
                family: self.font_family.clone(),
                size: self.font_size,
                cell: (metrics.width, metrics.height),
                baseline: metrics.baseline,
                ligatures: self.settings.ligatures,
                bidi: self.settings.bidi,
            },
            colors: {
                let palette = term.palette();
                let theme = self.renderer.theme();
                let mut ansi = [[0u8; 3]; 16];
                ansi.copy_from_slice(&palette.colors[..16]);
                inspect::Colors {
                    theme: self.settings.theme.clone(),
                    background: palette.background,
                    foreground: palette.foreground,
                    cursor: palette.cursor,
                    cursor_text: theme.cursor_text.unwrap_or(palette.background),
                    selection: theme.selection_background,
                    ansi,
                    opacity: theme.opacity,
                }
            },
            shaders: self
                .applied_shaders
                .as_ref()
                .map(|(chain, _)| {
                    let animated = self.renderer.has_ambient_animation();
                    chain.iter().map(|(name, _)| inspect::ShaderInfo { name: name.clone(), animated }).collect()
                })
                .unwrap_or_default(),
        };
        drop(term);
        report
    }

    /// Keeps a key press for the inspector's list, while one is open.
    fn note_key(&mut self, event: &KeyEvent, action: Option<Action>, bytes: Option<&[u8]>) {
        if self.inspector.is_none() {
            return;
        }
        let key = match &event.logical_key {
            Key::Named(named) => format!("{named:?}"),
            Key::Character(text) => text.to_string(),
            other => format!("{other:?}"),
        };
        push_key(
            &mut self.keys,
            tron_inspect::KeyRecord {
                key,
                mods: held_modifiers(self.modifiers, self.hyper),
                bytes: bytes.map(escape_bytes).unwrap_or_default(),
                action: action.map(|action| format!("{action:?}")),
            },
        );
    }

    /// Scrolls so the dragged scrollbar thumb follows the pointer.
    fn drag_scrollbar(&mut self, y: f64) {
        let (Some(grab), Some((_, height))) = (self.scrollbar.grab, self.scrollbar.thumb) else { return };
        let (top, bottom) = self.scrollbar.track;
        let range = (bottom - top - height).max(1.0);
        let position = ((y as f32 - grab - top) / range).clamp(0.0, 1.0);
        let target = ((1.0 - position) * self.scrollbar.scrollback as f32).round() as isize;
        let mut term = self.shared.term.lock();
        let current = term.grid().display_offset() as isize;
        term.scroll_display(target - current);
        drop(term);
        self.window.request_redraw();
    }

    fn scroll_history(&mut self, lines: f32) {
        if self.settings.smooth_scroll {
            self.scroll_smooth(lines);
            return;
        }
        self.shared.term.lock().scroll_display(lines as isize);
        self.window.request_redraw();
    }

    /// How far down the grid is drawn while the viewport sits between two lines.
    fn renderer_scroll_offset(&self) -> f32 {
        match self.settings.smooth_scroll {
            true => self.smooth.position.fract() * self.renderer.cell_height(),
            false => 0.0,
        }
    }

    /// Sends the viewport `lines` further into history, easing it into place.
    fn scroll_smooth(&mut self, lines: f32) {
        let max = self.shared.term.lock().grid().scrollback_len() as f32;
        self.smooth.target = (self.smooth.target + lines).clamp(0.0, max);
        self.window.request_redraw();
    }

    /// Advances smooth scrolling and moves the grid under it, leaving the part of a
    /// line the viewport sits between to the renderer. Returns when the next frame
    /// is due while it runs.
    fn step_smooth_scroll_locked(
        smooth: &mut SmoothScroll,
        settings: &Settings,
        snapshot: &mut Snapshot,
        renderer: &mut Renderer,
        frame_interval: Duration,
        term: &mut Terminal,
        now: Instant,
    ) -> Option<Instant> {
        let elapsed = smooth.stepped_at.map_or(0.0, |at| now.saturating_duration_since(at).as_secs_f32());
        smooth.stepped_at = Some(now);
        if !settings.smooth_scroll {
            snapshot.want_overscan = false;
            renderer.set_scroll_offset(0.0);
            return None;
        }
        let offset = term.grid().display_offset();
        // The terminal scrolled on its own: output under a scrolled view, a search
        // jump, a prompt jump or the scrollbar. Follow it without easing.
        if offset != smooth.applied {
            let moved = offset as f32 - smooth.applied as f32;
            smooth.position += moved;
            smooth.target += moved;
            smooth.applied = offset;
            // Back at the prompt, which sits on whole lines: drop the part of a line
            // the view rested between, it would leave a sliver of history on top.
            if offset == 0 {
                smooth.position = 0.0;
                smooth.target = 0.0;
            }
        }
        let max = term.grid().scrollback_len() as f32;
        smooth.target = smooth.target.clamp(0.0, max);
        smooth.position = smooth.position.clamp(0.0, max);

        let cell_height = renderer.cell_height().max(1.0);
        let step = ease_step(elapsed, settings.scroll_settle.as_secs_f32());
        smooth.position += (smooth.target - smooth.position) * step;
        // Less than a tenth of a pixel left is not worth another frame.
        if (smooth.target - smooth.position).abs() * cell_height < 0.1 {
            smooth.position = smooth.target;
        }

        let whole = smooth.position.floor();
        if whole as usize != smooth.applied {
            term.scroll_display(whole as isize - smooth.applied as isize);
            smooth.applied = term.grid().display_offset();
        }
        let fraction = smooth.position - whole;
        snapshot.want_overscan = fraction > 0.0;
        renderer.set_scroll_offset(fraction * cell_height);
        smooth.animating().then(|| now + frame_interval)
    }
}

fn spawn_writer(mut writer: File, shared: Arc<Shared>) -> io::Result<mpsc::Sender<Vec<u8>>> {
    let (sender, receiver) = mpsc::channel::<Vec<u8>>();
    thread::Builder::new().name("pty-writer".into()).spawn(move || {
        #[cfg(target_os = "macos")]
        macos::set_thread_qos(macos::ThreadQos::UserInteractive);
        for bytes in receiver {
            shared.written_bytes.fetch_add(bytes.len() as u64, Ordering::Relaxed);
            if let Err(error) = tron_pty::write_all_nonblocking(&mut writer, &bytes) {
                log::warn!("pty write failed: {error}");
                break;
            }
        }
    })?;
    Ok(sender)
}

/// Starts two threads: one reads the pty, the other parses what it read.
///
/// The kernel holds only about 4 KiB of pty output, and the shell's writes wait
/// while that is full. Reading without parsing in between frees it as soon as
/// possible; the parser takes everything that arrived meanwhile in one batch.
fn build_spawn_options(
    config: &Config,
    paths: Option<&Paths>,
    launch: &Launch,
    max_fps: Option<u32>,
    startup_token: &str,
    external_surface: Option<(&Path, &str)>,
) -> SpawnOptions {
    let shell = &config.shell;
    let (program, args) = match &launch.command {
        Some(command) => (Some(command[0].clone()), command[1..].to_vec()),
        None => (shell.program.clone(), shell.args.clone()),
    };
    let mut options = SpawnOptions {
        program,
        args,
        term: shell.term.clone(),
        cwd: launch.cwd.clone(),
        env: Vec::new(),
        remove_env: vec![DEBUG_STARTUP_TOKEN_ENV.into()],
    };
    let data_dir = paths.map(|p| p.data_dir.as_path());
    if options.term == "xterm-tron" && !terminfo::is_system_installed() {
        match data_dir.and_then(terminfo::install) {
            Some(dir) => options.env.push(("TERMINFO_DIRS".into(), terminfo::search_path(&dir))),
            None => {
                log::warn!("xterm-tron terminfo unavailable, using TERM=xterm-256color");
                options.term = "xterm-256color".into();
            }
        }
    }
    // `tron` in the shell runs this tron, `ssh` copies the terminfo entry to hosts,
    // and `tmux` resets the cursor to the configured one.
    if let Some(bin) = data_dir.and_then(|dir| launcher::install(dir, options.term == "xterm-tron")) {
        options.env.push(("PATH".into(), terminfo::path_with(&bin)));
    }
    options.env.extend(shell.env.iter().map(|(k, v)| (k.into(), v.into())));
    if let Some(fps) = max_fps {
        options.env.push((tron_startup::MAX_FPS_ENV.into(), fps.to_string().into()));
    }
    // Lets `tron --startup` in this window talk to it.
    options.env.push((tron_startup::TOKEN_ENV.into(), startup_token.into()));
    if let Some((sock, token)) = external_surface {
        options.env.push((libtron::SURFACE_SOCK_ENV.into(), sock.as_os_str().to_os_string()));
        options.env.push((libtron::SURFACE_TOKEN_ENV.into(), token.into()));
    }
    if let Some(paths) = paths {
        options.env.push((tron_startup::CONFIG_DIR_ENV.into(), paths.config_dir.clone().into()));
    }
    // In a Flatpak, shells and commands run on the host, where the user's tools are.
    // The startup screen below stays in the sandbox, where tron is.
    if tron_pty::in_flatpak() {
        let (program, args) = tron_pty::host_command(&options);
        options.program = Some(program);
        options.args = args;
    }
    if launch.startup
        && let Ok(exe) = std::env::current_exe()
    {
        // The startup screen runs first and then replaces itself with the shell.
        let program = options
            .program
            .take()
            .or_else(|| std::env::var("SHELL").ok().filter(|s| !s.is_empty()))
            .unwrap_or_else(|| "/bin/sh".to_owned());
        let mut args = vec!["startup-screen".to_owned(), "--".to_owned(), program];
        args.append(&mut options.args);
        options.args = args;
        options.program = Some(exe.to_string_lossy().into_owned());
        if let Some(paths) = paths {
            options.env.push((tron_startup::MARKER_ENV.into(), paths.data_dir.join(cli::STARTUP_MARKER).into()));
        }
        if config.startup_animations == Some(false) {
            options.env.push((tron_startup::ANIMATIONS_ENV.into(), "0".into()));
        }
        if let Some(tab) = launch.tab {
            options.env.push((tron_startup::TAB_ENV.into(), tab.into()));
        }
    }
    options
}

fn spawn_reader(
    reader: File,
    shared: Arc<Shared>,
    proxy: WakeProxy,
    responses: mpsc::Sender<Vec<u8>>,
) -> io::Result<()> {
    let pipe = Arc::new(PtyPipe::default());
    let parser_pipe = pipe.clone();
    let parser_shared = shared.clone();
    thread::Builder::new().name("pty-parser".into()).spawn(move || {
        #[cfg(target_os = "macos")]
        macos::set_thread_qos(macos::ThreadQos::UserInteractive);
        let (pipe, shared) = (parser_pipe, parser_shared);
        let mut parser = Parser::new();
        let mut batch = Vec::new();
        while pipe.take(&mut batch) {
            // Interactive typing echoes (e.g. fish/zsh syntax highlighting or vim
            // cursor updates) wake immediately without waiting through PTY_COALESCE.
            let interactive_echo = shared.fast_wake.load(Ordering::Relaxed)
                && shared.fast_wake.swap(false, Ordering::AcqRel)
                && batch.len() <= 256
                && !batch.contains(&b'\n');
            let should_coalesce = !interactive_echo && should_coalesce_pty(&batch);
            let mut deadline: Option<Instant> = None;
            loop {
                let mut saw_sync_end = false;
                let mut in_sync = false;
                for mut slice in batch.chunks(PARSE_SLICE) {
                    let mut yielded_before_parse = false;
                    while !slice.is_empty() {
                        let mut pause_for_ui = false;
                        let reply = {
                            let mut term = shared.term.lock();
                            let was_sync = term.sync_blocked();
                            if shared.sync.want_boundary() {
                                if !was_sync && !yielded_before_parse {
                                    // Already at a clean boundary; let the UI snapshot once before
                                    // parsing any following `?2026h` in this chunk.
                                    pause_for_ui = true;
                                } else if was_sync {
                                    // Stop right at the closing `?2026l` so the UI snapshots
                                    // a complete frame before any following `?2026h` starts.
                                    let mut off = 0;
                                    while off < slice.len() {
                                        let end = match slice[off..].iter().position(|&b| b == b'l') {
                                            Some(pos) => off + pos + 1,
                                            None => slice.len(),
                                        };
                                        parser.advance(&mut *term, &slice[off..end]);
                                        off = end;
                                        if !term.sync_blocked() {
                                            pause_for_ui = true;
                                            break;
                                        }
                                    }
                                    slice = &slice[off..];
                                } else {
                                    // Already yielded once and timed out: make forward progress.
                                    parser.advance(&mut *term, slice);
                                    slice = &[];
                                }
                            } else {
                                parser.advance(&mut *term, slice);
                                slice = &[];
                            }
                            in_sync = term.sync_blocked();
                            if term.take_sync_ended() || (was_sync && !in_sync) {
                                saw_sync_end = true;
                            }
                            shared.modes_bits.store(term.modes().bits(), Ordering::Release);
                            if term.has_events() {
                                shared.events_pending.store(true, Ordering::Release);
                            }
                            let reply = term.take_responses();
                            if shared.ui_waiting.load(Ordering::Acquire) {
                                MutexGuard::unlock_fair(term);
                            }
                            reply
                        };
                        if let Some(reply) = reply {
                            let _ = responses.send(reply);
                        }
                        if pause_for_ui && !shared.sync.yield_at_boundary(SYNC_HANDOFF_CAP) {
                            yielded_before_parse = true;
                        } else if shared.ui_waiting.load(Ordering::Acquire) {
                            thread::yield_now();
                        }
                    }
                }
                batch.clear();
                // Wake the UI immediately after a synchronized frame finishes instead of
                // sleeping and potentially swallowing the start of the next `?2026h`.
                if (!should_coalesce && !in_sync) || (saw_sync_end && !in_sync) {
                    break;
                }
                let now = Instant::now();
                let deadline = *deadline.get_or_insert(now + PTY_COALESCE_CAP);
                if now >= deadline {
                    break;
                }
                let wait = PTY_COALESCE.min(deadline - now);
                if !pipe.take_timeout(&mut batch, wait) {
                    break;
                }
            }
            if !shared.wake_pending.swap(true, Ordering::AcqRel) {
                proxy.wake_up();
            }
        }
        shared.exited.store(true, Ordering::Release);
        proxy.wake_up();
    })?;
    thread::Builder::new().name("pty-reader".into()).spawn(move || {
        #[cfg(target_os = "macos")]
        macos::set_thread_qos(macos::ThreadQos::UserInteractive);
        let mut source = tron_pty::ReadWaiter::new(reader);
        let mut buffer = vec![0u8; 1 << 16];
        loop {
            let mut len = 0usize;
            let mut eof = false;
            let mut blocked = false;
            match &mut source {
                Ok(waiter) => {
                    // Read first without an upfront wait syscall: during bulk output
                    // the PTY already has bytes waiting, so draining up to
                    // `PTY_DRAIN_TARGET` amortizes `inbox` locks and only sleeps in
                    // persistent `epoll`/`kqueue` after `read()` hits `WouldBlock`.
                    while len < PTY_DRAIN_TARGET {
                        match waiter.read(&mut buffer[len..]) {
                            Ok(0) => {
                                eof = true;
                                break;
                            }
                            Ok(n) => len += n,
                            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                                blocked = true;
                                break;
                            }
                            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                            Err(error) => {
                                if !tron_pty::is_closed_error(&error) {
                                    log::error!("pty read failed: {error}");
                                }
                                eof = true;
                                break;
                            }
                        }
                    }
                }
                Err((file, _)) => match file.read(&mut buffer) {
                    Ok(0) => eof = true,
                    Ok(n) => len = n,
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                    Err(error) => {
                        if !tron_pty::is_closed_error(&error) {
                            log::error!("pty read failed: {error}");
                        }
                        eof = true;
                    }
                },
            }
            if len > 0 {
                shared.read_bytes.fetch_add(len as u64, Ordering::Relaxed);
                pipe.push(&buffer[..len], INBOX_LIMIT);
            }
            if eof {
                break;
            }
            if blocked
                && let Ok(waiter) = &source
                && let Err(error) = waiter.wait_readable()
            {
                log::error!("pty wait failed: {error}");
                break;
            }
        }
        pipe.close();
    })?;
    Ok(())
}

/// Strips bracketed-paste delimiters via [`tron_core::input::sanitize_bracketed_paste`].
fn sanitize_bracketed_paste(text: &str) -> String {
    tron_core::input::sanitize_bracketed_paste(text)
}

#[cfg(test)]
mod tests;
