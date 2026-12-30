//! Terminal state: applies parsed escape sequences to the screen.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use bitflags::bitflags;
use unicode_width::UnicodeWidthChar;

use base64::Engine;

use crate::cell::{Cell, Color, Extended, ExtendedTable, Flags, TextSize};

/// Monotonic timestamp helper that avoids `std::time::Instant::now()` runtime traps
/// on `wasm32-unknown-unknown` targets.
#[inline]
pub(crate) fn now_instant() -> Option<Instant> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        Some(Instant::now())
    }
    #[cfg(target_arch = "wasm32")]
    {
        None
    }
}
use crate::graphics::{self, Graphics, InlineImageArgs};
use crate::grid::{Grid, LineSize};
use crate::palette::{Palette, format_color_spec, parse_color_spec};
use crate::parser::{Groups, Params, Perform};
use crate::scene3d::Scene3d;
use crate::selection::{Point, Selection, SelectionRange};

mod caps;
use caps::{capability, decode_hex, decode_osc52, parse_number};

/// How long synchronized output (mode 2026) may hold back rendering.
const SYNC_TIMEOUT: Duration = Duration::from_millis(1000);
/// Most shell prompts remembered for jumping between them.
const MAX_COMMAND_MARKS: usize = 4096;
/// Most OSC 8 hyperlinks kept before evicting oldest entries.
const MAX_HYPERLINKS: usize = 8192;
/// Longest notification title or body kept, in bytes.
const MAX_NOTIFICATION_TEXT: usize = 4096;
/// Largest iTerm2 multipart image, base64 encoded.
const MAX_INLINE_IMAGE: usize = 64 * 1024 * 1024;

bitflags! {
    /// Terminal modes set through SM/RM and DECSET/DECRST.
    #[derive(Copy, Clone, PartialEq, Eq, Debug)]
    pub struct Modes: u32 {
        const AUTOWRAP              = 1 << 0;
        const ORIGIN                = 1 << 1;
        const INSERT                = 1 << 2;
        const LINEFEED_NEWLINE      = 1 << 3;
        const CURSOR_VISIBLE        = 1 << 4;
        const APP_CURSOR            = 1 << 5;
        const APP_KEYPAD            = 1 << 6;
        const BRACKETED_PASTE       = 1 << 7;
        const FOCUS_EVENTS          = 1 << 8;
        const MOUSE_X10             = 1 << 9;
        const MOUSE_NORMAL          = 1 << 10;
        const MOUSE_BUTTON          = 1 << 11;
        const MOUSE_ANY             = 1 << 12;
        const MOUSE_SGR             = 1 << 13;
        const ALT_SCREEN            = 1 << 14;
        const SYNC_OUTPUT           = 1 << 15;
        const REVERSE_VIDEO         = 1 << 16;
        const CURSOR_BLINK          = 1 << 17;
        const ALTERNATE_SCROLL      = 1 << 18;
        /// Report dark/light color scheme changes (mode 2031).
        const COLOR_SCHEME_UPDATES  = 1 << 19;
        /// SGR mouse reports carry pixel positions instead of cells (mode 1016).
        const MOUSE_SGR_PIXELS      = 1 << 20;
        /// Width is measured per grapheme cluster instead of per code point (mode 2027).
        const GRAPHEME_CLUSTERS     = 1 << 21;
        /// DECCOLM (mode 3) may switch between 80 and 132 columns (mode 40).
        const ALLOW_COLUMN_SWITCH   = 1 << 22;
        /// Left and right scroll margins may be set with DECSLRM (mode 69).
        const DECLRMM               = 1 << 23;
        /// Application escape key mode (mintty/tmux mode 7727: Escape sends `ESC O [`).
        const APP_ESCAPE            = 1 << 24;
        /// Sixel display mode (DECSDM, mode 80): disables Sixel scrolling.
        const SIXEL_DISPLAY         = 1 << 25;
        /// Sixel private color registers (mode 1070): each Sixel gets its own palette.
        const SIXEL_PRIVATE_PALETTE = 1 << 26;
        /// Sixel leaves the cursor to the right of the image (mode 8452).
        const SIXEL_CURSOR_RIGHT    = 1 << 27;
        /// DECCARA/DECRARA operate on a rectangle instead of a stream (DECSACE).
        const RECT_ATTR_SCOPE       = 1 << 28;

        const MOUSE_TRACKING = Self::MOUSE_X10.bits()
            | Self::MOUSE_NORMAL.bits()
            | Self::MOUSE_BUTTON.bits()
            | Self::MOUSE_ANY.bits();
    }
}

#[derive(Copy, Clone, PartialEq, Eq, Debug, Default)]
pub enum CursorShape {
    #[default]
    Block,
    Underline,
    Beam,
}

/// Cursor as the renderer needs it.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub struct CursorState {
    pub row: usize,
    pub col: usize,
    pub visible: bool,
    pub shape: CursorShape,
    pub blinking: bool,
}

/// A hyperlink target set with OSC 8.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hyperlink {
    pub id: Option<String>,
    pub uri: String,
}

/// A link under the pointer: an OSC 8 hyperlink, a detected URL or a file reference.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LinkMatch {
    pub uri: String,
    /// Inclusive cell range.
    pub start: Point,
    pub end: Point,
    /// Set for OSC 8 links: every cell with this id belongs to the link.
    pub id: Option<u16>,
    /// Set for detected `path:line[:col]` file references.
    pub file: Option<crate::text::FileLink>,
}

enum DcsRequest {
    Decrqss(Vec<u8>),
    Xtgettcap(Vec<u8>),
    Sixel(Box<crate::sixel::SixelDecoder>),
    /// tmux control mode (`DCS 1000 p` .. `ST`), line-buffered.
    TmuxControl(Vec<u8>),
}

/// Program status state reported via `OSC 7501` (tmux 3.9+ `programstatus`).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum ProgramState {
    Clear,
    Idle,
    Working,
    Done,
    Blocked,
    Error,
}

/// Structured program status reported via `OSC 7501`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProgramStatus {
    pub state: ProgramState,
    pub kind: Option<String>,
    pub app: Option<String>,
    pub msg: Option<String>,
}

/// Something the application embedding the terminal must act on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TermEvent {
    Bell,
    /// OSC 52 write.
    ClipboardStore {
        primary: bool,
        text: String,
    },
    /// OSC 52 read. Reply with [`Terminal::clipboard_reply`].
    ClipboardLoad {
        primary: bool,
        target: String,
        terminator: &'static str,
    },
    /// A desktop notification (OSC 9, OSC 777 or OSC 99).
    Notification {
        title: String,
        body: String,
        /// When the application wants it shown. `None` leaves it to the user's settings.
        when: Option<NotifyWhen>,
    },
    /// DECCOLM switched the screen width. The window should resize to fit.
    ColumnsChanged(usize),
    /// A progress report (`OSC 9 ; 4`), or [`Progress::Hidden`] once it ends.
    Progress(Progress),
    /// The application asked for a mouse pointer shape (`OSC 22`), by CSS or X
    /// cursor name. Empty for the default.
    PointerShape(String),
    /// Structured program status (`OSC 7501`, tmux 3.9+ `programstatus`).
    ProgramStatus(ProgramStatus),
    /// Focus reporting (`DECSET 1004`) was just enabled: send an initial focus report.
    FocusEventsEnabled,
    /// tmux entered control mode (`DCS 1000 p`).
    TmuxControlEnter,
    /// One line received inside tmux control mode.
    TmuxControlLine(Vec<u8>),
    /// tmux exited control mode (`ST`).
    TmuxControlExit,
    /// A command from tron's startup screen (`OSC 7777 ; token ; payload`).
    /// The application must check the token.
    StartupScreen {
        token: String,
        payload: String,
    },
}

/// The state of a task an application reports with `OSC 9 ; 4 ; state ; percent`,
/// ConEmu's progress sequence. Percentages are 0 to 100.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub enum Progress {
    /// No task, or it ended (state 0).
    #[default]
    Hidden,
    /// Running, this far along (state 1).
    Normal(u8),
    /// Failed (state 2), with how far it got when the application says.
    Error(Option<u8>),
    /// Running for an unknown time (state 3).
    Indeterminate,
    /// Paused or waiting (state 4), with how far it got when the application says.
    Paused(Option<u8>),
}

impl Progress {
    /// Parses the parameters after `OSC 9 ; 4`. Unknown states are `None`.
    fn parse(state: Option<&[u8]>, percent: Option<&[u8]>) -> Option<Self> {
        let percent = percent
            .and_then(|p| std::str::from_utf8(p).ok())
            .and_then(|p| p.trim().parse::<u32>().ok())
            .map(|p| p.min(100) as u8);
        Some(match state.unwrap_or(b"0") {
            b"0" | b"" => Self::Hidden,
            b"1" => Self::Normal(percent.unwrap_or(0)),
            b"2" => Self::Error(percent),
            b"3" => Self::Indeterminate,
            b"4" => Self::Paused(percent),
            _ => return None,
        })
    }
}

/// When a notification should be shown (kitty's `o` key).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum NotifyWhen {
    Always,
    /// Only when the window does not have focus.
    Unfocused,
    /// Only when the window is not visible.
    Invisible,
}

/// A shell prompt and the output of the command run from it, from OSC 133 marks.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct CommandMark {
    /// Absolute line where the prompt starts.
    pub prompt: i64,
    /// First line of output, once the command started.
    pub output_start: Option<i64>,
    /// Last line of output, once the command finished. Below `output_start`
    /// when the command printed nothing.
    pub output_end: Option<i64>,
    /// Exit code reported by `OSC 133;D;<code>`, if present.
    pub exit_code: Option<i32>,
}

/// A kitty notification (OSC 99) being received in chunks.
#[derive(Default)]
struct PendingNotification {
    id: String,
    title: String,
    body: String,
    when: Option<NotifyWhen>,
}

#[derive(Copy, Clone, PartialEq, Eq, Debug, Default)]
enum Charset {
    #[default]
    Ascii,
    Uk,
    DecSpecial,
}

#[derive(Copy, Clone, Debug, Default)]
struct Cursor {
    row: usize,
    col: usize,
    /// Template for newly written cells: colors and attributes.
    pen: Cell,
    /// The last column was written. The next printable character wraps first.
    pending_wrap: bool,
    underline_color: Color,
    /// Current hyperlink id, 0 for none.
    link: u16,
    /// Extended attributes index for `link` with no other attributes.
    link_extended: u16,
}

#[derive(Copy, Clone, Debug)]
struct SavedCursor {
    cursor: Cursor,
    origin: bool,
    charsets: [Charset; 4],
    active_charset: usize,
}

const PRIMARY: usize = 0;
const ALTERNATE: usize = 1;

/// What the parser saw, for the inspector. Counting costs an increment per
/// sequence; the unhandled list is only filled while a window inspects.
#[derive(Clone, Debug, Default)]
pub struct Stats {
    pub printed: u64,
    pub controls: u64,
    pub csi: u64,
    pub esc: u64,
    pub osc: u64,
    pub dcs: u64,
    pub apc: u64,
    pub unhandled: u64,
    /// Sequences the terminal ignores, newest last, with how often each arrived.
    pub unhandled_recent: VecDeque<(String, u64)>,
}

/// Unhandled sequences kept for the inspector.
const UNHANDLED_KEPT: usize = 32;

pub struct Terminal {
    // Hot parsing fields grouped into the first cache lines.
    cursor: Cursor,
    grids: [Grid; 2],
    active: usize,
    modes: Modes,
    scroll_top: usize,
    scroll_bottom: usize,
    scroll_left: usize,
    scroll_right: usize,
    active_charset: usize,
    /// Single-shift charset override (`SS2`/`SS3`), consumed by the next printed char.
    single_shift: Option<usize>,
    charsets: [Charset; 4],
    /// East Asian ambiguous-width character width (`1` or `2`).
    ambiguous_width: u8,
    /// Scaled text (OSC 66) was written, so writes must check for it.
    multicell: bool,
    /// True while inside [`crate::Parser::advance`], enabling deferred bottom-row clears.
    defer_clear: bool,
    /// Pending unzeroed leading slice `[pending_clear_start..pending_clear_end)` on the
    /// bottom row of the active screen (always empty outside `Parser::advance`).
    pending_clear_start: usize,
    pending_clear_end: usize,
    /// Cell that combining characters attach to.
    last_cluster: Option<(usize, usize)>,
    /// Last printed grapheme cluster base char for `REP` (`CSI Ps b`), cleared by controls/escapes.
    last_char: Option<char>,
    last_was_zwj: bool,
    /// True when the last character in `last_cluster` was an Indic virama (GB9c).
    last_was_virama: bool,
    /// Combining/joined tail of `last_char` (reused allocation, empty in the ASCII/BMP fast path).
    last_grapheme_extra: String,
    stats: Stats,
    /// A window shows the inspector: sequences it ignores are kept by name.
    inspecting: bool,

    // Warm/cold terminal state.
    saved: [Option<SavedCursor>; 2],
    tabs: Vec<bool>,
    default_cursor_shape: CursorShape,
    default_cursor_blink: bool,
    cursor_shape: CursorShape,
    /// True if `CSI ?25l` hid the cursor since the previous snapshot.
    cursor_hidden_in_frame: bool,
    title: String,
    title_dirty: bool,
    responses: Vec<u8>,
    events: Vec<TermEvent>,
    sync_started: Option<Instant>,
    /// Set when `SYNC_TIMEOUT` expires without clearing `Modes::SYNC_OUTPUT`.
    sync_timed_out: bool,
    /// Set whenever `CSI ?2026l` ends a synchronized output block.
    sync_ended: bool,
    /// Shared Sixel color palette when `SIXEL_PRIVATE_PALETTE` (`?1070`) is off.
    sixel_shared_palette: Option<Vec<[u8; 3]>>,
    max_scrollback: usize,
    default_palette: Box<Palette>,
    palette: Box<Palette>,
    palette_generation: u64,
    graphics: Graphics,
    scene3d: Scene3d,
    cell_pixels: (u32, u32),
    selection: Option<Selection>,
    word_separators: String,
    cwd: Option<String>,
    /// Hostname reported with `cwd` (OSC 7 `file://host/path`), if any.
    cwd_host: Option<String>,
    /// Absolute line where the shell's current prompt starts (OSC 133;A),
    /// cleared when a command runs (OSC 133;C or D).
    prompt_line: Option<i64>,
    /// Absolute line and column where the prompt ends (`OSC 133;B`).
    prompt_end: Option<(i64, usize)>,
    /// Whether the active prompt advertised `click_events=1` in `OSC 133;A`.
    prompt_click: bool,
    /// Prompts and command output on the primary screen, oldest first.
    marks: VecDeque<CommandMark>,
    notification: Option<PendingNotification>,
    /// A progress report is shown: a new prompt or a reset hides it.
    progress_shown: bool,
    /// A mouse pointer shape (`OSC 22`) is set: leaving the alternate screen or a reset clears it.
    pointer_shape_set: bool,
    /// OSC 22 pointer shape stack (`>name` pushes, `<` pops).
    pointer_stack: Vec<String>,
    /// iTerm2 image arriving with `MultipartFile`, still base64 encoded.
    multipart_image: Option<(InlineImageArgs, Vec<u8>)>,
    /// Kitty keyboard protocol flag stacks for the primary and alternate screen.
    keyboard: [Vec<u8>; 2],
    /// xterm `modifyOtherKeys` level (`CSI > 4 ; level m`), 0 when off.
    modify_other_keys: u8,
    dcs: Option<DcsRequest>,
    /// Hyperlink table indexed by `id - 1` (slot `None` = freed for reuse).
    links: Vec<Option<Hyperlink>>,
    /// Order in which hyperlink slots were allocated, for FIFO eviction at `MAX_HYPERLINKS`.
    link_order: VecDeque<u16>,
    /// Deduplication map for explicit `id=` hyperlinks only (anonymous links are never merged).
    link_ids: foldhash::HashMap<(String, String), u16>,
    title_stack: Vec<String>,
    extended: ExtendedTable,
}

impl Terminal {
    pub fn new(cols: usize, rows: usize, max_scrollback: usize) -> Self {
        let cols = cols.max(1);
        let rows = rows.max(1);
        Self {
            grids: [Grid::new(cols, rows, max_scrollback), Grid::new(cols, rows, 0)],
            active: PRIMARY,
            cursor: Cursor::default(),
            saved: [None, None],
            scroll_top: 0,
            scroll_bottom: rows - 1,
            scroll_left: 0,
            scroll_right: cols - 1,
            modes: Modes::AUTOWRAP
                | Modes::CURSOR_VISIBLE
                | Modes::ALTERNATE_SCROLL
                | Modes::GRAPHEME_CLUSTERS
                | Modes::SIXEL_PRIVATE_PALETTE,
            tabs: default_tabs(cols),
            charsets: [Charset::Ascii; 4],
            active_charset: 0,
            single_shift: None,
            default_cursor_shape: CursorShape::Block,
            default_cursor_blink: false,
            cursor_shape: CursorShape::Block,
            cursor_hidden_in_frame: false,
            title: String::new(),
            title_dirty: false,
            responses: Vec::new(),
            events: Vec::new(),
            last_char: None,
            last_grapheme_extra: String::new(),
            last_cluster: None,
            last_was_zwj: false,
            last_was_virama: false,
            sync_started: None,
            sync_timed_out: false,
            sync_ended: false,
            ambiguous_width: 1,
            multicell: false,
            defer_clear: false,
            pending_clear_start: 0,
            pending_clear_end: 0,
            sixel_shared_palette: None,
            max_scrollback,
            default_palette: Box::new(Palette::default()),
            palette: Box::new(Palette::default()),
            palette_generation: 0,
            graphics: Graphics::new(),
            scene3d: Scene3d::new(),
            cell_pixels: (8, 16),
            selection: None,
            word_separators: ",│`|:\"'()[]{}<>".to_owned(),
            cwd: None,
            cwd_host: None,
            prompt_line: None,
            prompt_end: None,
            prompt_click: false,
            marks: VecDeque::new(),
            notification: None,
            progress_shown: false,
            pointer_shape_set: false,
            pointer_stack: Vec::new(),
            multipart_image: None,
            keyboard: [Vec::new(), Vec::new()],
            modify_other_keys: 0,
            dcs: None,
            links: Vec::new(),
            link_order: VecDeque::new(),
            link_ids: foldhash::HashMap::default(),
            title_stack: Vec::new(),
            extended: ExtendedTable::new(),
            stats: Stats::default(),
            inspecting: false,
        }
    }

    #[inline]
    pub fn cols(&self) -> usize {
        self.grids[self.active].cols()
    }

    #[inline]
    pub fn rows(&self) -> usize {
        self.grids[self.active].rows()
    }

    /// The screen currently shown (primary or alternate).
    pub fn grid(&self) -> &Grid {
        &self.grids[self.active]
    }

    pub fn grid_mut(&mut self) -> &mut Grid {
        &mut self.grids[self.active]
    }

    pub fn modes(&self) -> Modes {
        self.modes
    }

    pub fn is_alt_screen(&self) -> bool {
        self.active == ALTERNATE
    }

    pub fn cursor(&self) -> CursorState {
        CursorState {
            row: self.cursor.row,
            col: self.cursor.col,
            visible: self.modes.contains(Modes::CURSOR_VISIBLE),
            shape: self.cursor_shape,
            blinking: self.modes.contains(Modes::CURSOR_BLINK),
        }
    }

    pub fn set_default_cursor_shape(&mut self, shape: CursorShape) {
        if self.cursor_shape == self.default_cursor_shape {
            self.cursor_shape = shape;
        }
        self.default_cursor_shape = shape;
    }

    /// Sets the default blinking state restored by `DECSCUSR 0` (`CSI 0 q`).
    pub fn set_default_cursor_blink(&mut self, blinking: bool) {
        self.default_cursor_blink = blinking;
    }

    /// Sets the cell width (`1` or `2`) for East Asian ambiguous-width characters.
    pub fn set_ambiguous_width(&mut self, width: u8) {
        self.ambiguous_width = if width == 2 { 2 } else { 1 };
    }

    pub fn title(&self) -> &str {
        &self.title
    }

    /// What the parser saw since this terminal started.
    pub fn stats(&self) -> &Stats {
        &self.stats
    }

    /// Keeps the sequences the terminal ignores by name, for the inspector.
    pub fn set_inspecting(&mut self, inspecting: bool) {
        self.inspecting = inspecting;
        if !inspecting {
            self.stats.unhandled_recent.clear();
        }
    }

    /// Counts a sequence the terminal does not carry out, and keeps its name
    /// while a window inspects.
    fn unhandled(&mut self, sequence: std::fmt::Arguments<'_>) {
        self.stats.unhandled += 1;
        log::debug!("unhandled {sequence}");
        if !self.inspecting {
            return;
        }
        let text = format!("{sequence}");
        let recent = &mut self.stats.unhandled_recent;
        if let Some(position) = recent.iter().position(|(seen, _)| *seen == text) {
            let (text, count) = recent.remove(position).unwrap_or((text, 0));
            recent.push_back((text, count + 1));
            return;
        }
        if recent.len() == UNHANDLED_KEPT {
            recent.pop_front();
        }
        recent.push_back((text, 1));
    }

    /// Returns the title if it changed since the last call.
    pub fn take_title(&mut self) -> Option<String> {
        std::mem::take(&mut self.title_dirty).then(|| self.title.clone())
    }

    /// Bytes the terminal wants to send back to the application (DSR, DA, ...).
    pub fn take_responses(&mut self) -> Option<Vec<u8>> {
        (!self.responses.is_empty()).then(|| std::mem::take(&mut self.responses))
    }

    /// Copies what the renderer needs into `snapshot` and clears damage.
    /// Only rows damaged since the last snapshot are copied.
    pub fn snapshot(&mut self, snapshot: &mut crate::Snapshot) {
        let selection = self.selection_range();
        let grid = &self.grids[self.active];
        let rows = grid.rows();
        let cols = grid.cols();
        let resized = snapshot.rows.len() != rows || snapshot.cols != cols;
        let same_grid = !resized && snapshot.alt_screen == (self.active == ALTERNATE);
        let display_offset = grid.display_offset();
        let scrolled = grid.scrolled();
        let at_bottom = same_grid && snapshot.display_offset == 0 && display_offset == 0;

        let mut shift = 0usize;
        let mut region_shift: Option<(usize, usize, isize)> = None;
        let mut full = !same_grid || grid.is_full_damage();
        let mut viewport_delta: i64 = 0;

        if !full {
            if at_bottom {
                let follows =
                    scrolled > 0 && scrolled < rows && grid.viewport_line(0) - snapshot.top_line == scrolled as i64;
                if follows {
                    shift = scrolled;
                } else if scrolled > 0 {
                    full = true;
                } else {
                    region_shift = grid.region_scrolled().filter(|&(top, bottom, delta)| {
                        top < bottom && bottom < rows && delta != 0 && delta.unsigned_abs() < bottom + 1 - top
                    });
                }
            } else {
                // Viewport is (or was) scrolled into scrollback: rotate cached rows
                // by the viewport top-line delta so only newly exposed or mutated
                // active-screen rows are copied.
                viewport_delta = grid.viewport_line(0) - snapshot.top_line;
                let abs_delta = viewport_delta.unsigned_abs();
                if abs_delta >= rows as u64 {
                    full = true;
                } else if viewport_delta > 0 {
                    shift = abs_delta as usize;
                } else if viewport_delta < 0 {
                    region_shift = Some((0, rows - 1, viewport_delta as isize));
                }
            }
        }

        snapshot.shift = shift;
        snapshot.region_shift = region_shift;
        snapshot.cursor_hidden_in_frame = std::mem::take(&mut self.cursor_hidden_in_frame);
        snapshot.scroll_left = self.scroll_left;
        snapshot.rows.resize_with(rows, || crate::grid::Row::new(0));
        snapshot.rows.rotate_left(snapshot.shift);
        if let Some((top, bottom, delta)) = region_shift {
            let n = delta.unsigned_abs();
            if delta > 0 {
                snapshot.rows[top..=bottom].rotate_left(n);
            } else {
                snapshot.rows[top..=bottom].rotate_right(n);
            }
        }
        snapshot.damaged.resize(rows, false);
        let top_line = grid.viewport_line(0);
        if full {
            for y in 0..rows {
                snapshot.damaged[y] = true;
                snapshot.rows[y].copy_from_ref_padded(grid.visible_row(y), cols);
            }
        } else if at_bottom {
            for y in 0..rows {
                let damaged = grid.is_screen_row_damaged(y);
                snapshot.damaged[y] = damaged;
                if damaged {
                    snapshot.rows[y].copy_from_ref_padded(grid.visible_row(y), cols);
                }
            }
        } else {
            // Lines strictly older than `live_since` were already in scrollback at
            // the previous snapshot and are immutable.
            let live_since = grid.screen_line(0) - scrolled as i64;
            let exposed_down = if viewport_delta > 0 { viewport_delta as usize } else { 0 };
            let exposed_up = if viewport_delta < 0 { (-viewport_delta) as usize } else { 0 };
            for y in 0..rows {
                let newly_exposed =
                    (exposed_down > 0 && y >= rows - exposed_down) || (exposed_up > 0 && y < exposed_up);
                let line_num = top_line + y as i64;
                let live_damaged = if line_num < live_since {
                    false
                } else if scrolled > 0 {
                    true
                } else {
                    grid.is_screen_row_damaged(y - display_offset)
                };
                let damaged = newly_exposed || live_damaged;
                snapshot.damaged[y] = damaged;
                if damaged {
                    snapshot.rows[y].copy_from_ref_padded(grid.visible_row(y), cols);
                }
            }
        }
        match grid.overscan_row().filter(|_| snapshot.want_overscan) {
            Some(row) => {
                let mut overscan = snapshot.overscan.take().unwrap_or_else(|| crate::grid::Row::new(0));
                overscan.copy_from_ref_padded(row, cols);
                snapshot.overscan = Some(overscan);
            }
            None => snapshot.overscan = None,
        }
        snapshot.cols = cols;
        snapshot.top_line = top_line;
        snapshot.display_offset = display_offset;
        snapshot.cursor = Some(self.cursor());
        snapshot.modes = Some(self.modes);
        snapshot.alt_screen = self.active == ALTERNATE;
        if snapshot.palette_generation != self.palette_generation {
            snapshot.palette = *self.palette;
            snapshot.palette_generation = self.palette_generation;
        }
        let known = snapshot.extended.len().min(self.extended.entries().len());
        snapshot.extended.truncate(known);
        snapshot.extended.extend_from_slice(&self.extended.entries()[known..]);
        snapshot.selection = selection;
        snapshot.exit_marks.clear();
        snapshot.command_marks.clear();
        snapshot.prompt_line = if self.active == PRIMARY { self.prompt_line } else { None };
        snapshot.prompt_drawing = self.active == PRIMARY && self.prompt_line.is_some() && self.prompt_end.is_none();
        if self.active == PRIMARY {
            let first = snapshot.top_line - 1;
            let last = snapshot.top_line + rows as i64 - 1;
            let cursor_line = grid.screen_line(self.cursor.row);
            for mark in self.marks.iter().rev() {
                let block_end = mark.output_end.unwrap_or(cursor_line);
                if block_end < first && mark.prompt < first {
                    break;
                }
                if mark.prompt <= last {
                    snapshot.command_marks.push(*mark);
                    if mark.prompt >= first
                        && let Some(code) = mark.exit_code
                    {
                        snapshot.exit_marks.push((mark.prompt, code));
                    }
                }
            }
        }
        snapshot.next_frame_due = if self.graphics.images().is_empty() {
            None
        } else {
            now_instant().and_then(|now| self.graphics.tick(now))
        };
        if snapshot.graphics_generation != self.graphics.generation() {
            snapshot.graphics_generation = self.graphics.generation();
            snapshot.placements.clear();
            snapshot.placements.extend_from_slice(self.graphics.placements());
            snapshot.images.clear();
            snapshot.images.extend(self.graphics.images().iter().map(|(id, image)| (*id, image.clone())));
        }
        if snapshot.scene3d_generation != self.scene3d.generation() {
            snapshot.scene3d_generation = self.scene3d.generation();
            snapshot.scene3d_placements.clear();
            snapshot.scene3d_placements.extend_from_slice(self.scene3d.placements());
            snapshot.scene3d_assets.clear();
            snapshot.scene3d_assets.extend(self.scene3d.assets().iter().map(|(id, asset)| (*id, asset.clone())));
        }
        self.grids[self.active].clear_damage();
    }

    /// Active kitty keyboard protocol flags.
    pub fn keyboard_flags(&self) -> u8 {
        self.keyboard[self.active].last().copied().unwrap_or(0)
    }

    /// Active xterm `modifyOtherKeys` level (0, 1 or 2).
    pub fn modify_other_keys(&self) -> u8 {
        self.modify_other_keys
    }

    /// Extended attributes of a cell, from its `extended` index.
    #[inline]
    pub fn extended(&self, id: u16) -> &Extended {
        self.extended.get(id)
    }

    /// Target of hyperlink `id` from [`Extended::link`].
    pub fn hyperlink(&self, id: u16) -> Option<&Hyperlink> {
        id.checked_sub(1).and_then(|i| self.links.get(usize::from(i))?.as_ref())
    }

    /// The link at an absolute cell position: OSC 8 hyperlinks first, then URLs,
    /// then `path:line[:col]` file references.
    pub fn link_at(&self, point: Point) -> Option<LinkMatch> {
        let grid = self.grid();
        let logical = crate::text::LogicalLine::at(grid, point.line)?;
        let row = grid.line(point.line)?;
        let link = self.extended.get(row.cells.get(point.col)?.extended).link;
        if let Some(target) = self.hyperlink(link) {
            let same = |p: &Point| {
                grid.line(p.line)
                    .and_then(|r| r.cells.get(p.col))
                    .is_some_and(|c| self.extended.get(c.extended).link == link)
            };
            let index = logical.points.iter().position(|p| *p >= point)?;
            let mut first = index;
            while first > 0 && same(&logical.points[first - 1]) {
                first -= 1;
            }
            let mut last = index;
            while last + 1 < logical.points.len() && same(&logical.points[last + 1]) {
                last += 1;
            }
            return Some(LinkMatch {
                uri: target.uri.clone(),
                start: logical.points[first],
                end: logical.points[last],
                id: Some(link),
                file: None,
            });
        }
        if let Some((first, last)) = logical.url_at(point) {
            return Some(LinkMatch {
                uri: logical.text(first, last),
                start: logical.points[first],
                end: logical.points[last],
                id: None,
                file: None,
            });
        }
        let (first, last, file) = logical.file_link_at(point)?;
        Some(LinkMatch {
            uri: logical.text(first, last),
            start: logical.points[first],
            end: logical.points[last],
            id: None,
            file: Some(file),
        })
    }

    /// All OSC 8 hyperlinks, detected URLs and `path:line[:col]` file references
    /// whose start lies inside the current viewport, in reading order.
    pub fn visible_links(&self) -> Vec<LinkMatch> {
        let grid = self.grid();
        let top = grid.viewport_line(0);
        let bottom = top + grid.rows().saturating_sub(1) as i64;
        let mut results = Vec::new();
        let mut line = top;
        while line <= bottom {
            let Some(logical) = crate::text::LogicalLine::at(grid, line) else { break };
            let mut occupied: Vec<(usize, usize)> = Vec::new();

            // OSC 8 hyperlink runs.
            let mut idx = 0;
            while idx < logical.points.len() {
                let p = logical.points[idx];
                let link_id = grid
                    .line(p.line)
                    .and_then(|r| r.cells.get(p.col))
                    .map_or(0, |c| self.extended.get(c.extended).link);
                if let Some(target) = self.hyperlink(link_id) {
                    let start_idx = idx;
                    while idx + 1 < logical.points.len() {
                        let next_p = logical.points[idx + 1];
                        let next_id = grid
                            .line(next_p.line)
                            .and_then(|r| r.cells.get(next_p.col))
                            .map_or(0, |c| self.extended.get(c.extended).link);
                        if next_id != link_id {
                            break;
                        }
                        idx += 1;
                    }
                    let start = logical.points[start_idx];
                    let end = logical.points[idx];
                    if start.line >= top && start.line <= bottom {
                        results.push(LinkMatch { uri: target.uri.clone(), start, end, id: Some(link_id), file: None });
                        occupied.push((start_idx, idx));
                    }
                }
                idx += 1;
            }

            let overlaps =
                |occupied: &[(usize, usize)], a: usize, b: usize| occupied.iter().any(|&(oa, ob)| a <= ob && b >= oa);

            for (first, last) in logical.all_urls() {
                if overlaps(&occupied, first, last) {
                    continue;
                }
                let start = logical.points[first];
                if start.line >= top && start.line <= bottom {
                    results.push(LinkMatch {
                        uri: logical.text(first, last),
                        start,
                        end: logical.points[last],
                        id: None,
                        file: None,
                    });
                    occupied.push((first, last));
                }
            }

            for (first, last, file) in logical.all_file_links() {
                if overlaps(&occupied, first, last) {
                    continue;
                }
                let start = logical.points[first];
                if start.line >= top && start.line <= bottom {
                    results.push(LinkMatch {
                        uri: logical.text(first, last),
                        start,
                        end: logical.points[last],
                        id: None,
                        file: Some(file),
                    });
                    occupied.push((first, last));
                }
            }

            line = logical.last + 1;
        }
        results.sort_by_key(|m| (m.start.line, m.start.col));
        results
    }

    /// Searches the screen and scrollback. See [`crate::text::search`].
    pub fn search(&self, query: &str, from: Option<Point>, backwards: bool) -> Option<crate::SearchMatch> {
        self.search_with(query, from, backwards, crate::SearchOptions::default()).ok().flatten()
    }

    /// Searches the screen and scrollback with `options`.
    pub fn search_with(
        &self,
        query: &str,
        from: Option<Point>,
        backwards: bool,
        options: crate::SearchOptions,
    ) -> Result<Option<crate::SearchMatch>, String> {
        let grid = self.grid();
        let from = from.unwrap_or(Point::new(grid.last_line(), grid.cols().saturating_sub(1)));
        crate::text::search_with(grid, query, from, backwards, options)
    }

    /// Finds every match visible in the current viewport.
    pub fn search_visible(
        &self,
        query: &str,
        options: crate::SearchOptions,
    ) -> Result<Vec<crate::SearchMatch>, String> {
        let grid = self.grid();
        let first = grid.viewport_line(0);
        let last = first + grid.rows().saturating_sub(1) as i64;
        crate::text::search_in_range(grid, query, first, last, options)
    }

    /// Searches the screen and scrollback with a pre-compiled [`crate::SearchMatcher`].
    pub fn search_with_matcher(
        &self,
        matcher: &crate::SearchMatcher,
        from: Option<Point>,
        backwards: bool,
    ) -> Option<crate::SearchMatch> {
        let grid = self.grid();
        let from = from.unwrap_or(Point::new(grid.last_line(), grid.cols().saturating_sub(1)));
        crate::text::search_with_matcher(grid, matcher, from, backwards)
    }

    /// Finds every match visible in the current viewport using a pre-compiled [`crate::SearchMatcher`].
    pub fn search_visible_matcher(&self, matcher: &crate::SearchMatcher) -> Vec<crate::SearchMatch> {
        let grid = self.grid();
        let first = grid.viewport_line(0);
        let last = first + grid.rows().saturating_sub(1) as i64;
        crate::text::search_in_range_matcher(grid, matcher, first, last)
    }

    /// Scrolls the viewport to show absolute line `line`.
    pub fn scroll_to_line(&mut self, line: i64) {
        self.grids[self.active].scroll_to_line(line);
    }

    fn graphics_context(&self) -> graphics::Context {
        let grid = &self.grids[self.active];
        graphics::Context {
            cursor_line: grid.screen_line(self.cursor.row),
            cursor_col: self.cursor.col,
            screen_top: grid.screen_line(0),
            rows: grid.rows(),
            cols: grid.cols(),
            cell_width: self.cell_pixels.0,
            cell_height: self.cell_pixels.1,
            alt_screen: self.active == ALTERNATE,
        }
    }

    /// Whether the background color counts as dark, for color scheme reports.
    fn is_dark(&self) -> bool {
        let [r, g, b] = self.palette.background.map(f32::from);
        0.2126 * r + 0.7152 * g + 0.0722 * b < 128.0
    }

    fn intern_link(&mut self, id: Option<String>, uri: String) -> u16 {
        // Explicit `id=` links deduplicate on `(id, uri)`; anonymous links
        // (`id == None`) always get a distinct id per OSC 8 and tmux `hyperlinks.c`.
        if let Some(ref explicit_id) = id {
            let key = (explicit_id.clone(), uri.clone());
            if let Some(&link) = self.link_ids.get(&key) {
                return link;
            }
        }
        let slot = if self.links.len() < MAX_HYPERLINKS {
            self.links.push(None);
            self.links.len() as u16
        } else if let Some(oldest) = self.link_order.pop_front() {
            if let Some(Some(prev)) = self.links.get_mut(usize::from(oldest - 1))
                && let Some(prev_id) = prev.id.take()
            {
                self.link_ids.remove(&(prev_id, std::mem::take(&mut prev.uri)));
            }
            oldest
        } else {
            return 0;
        };
        if let Some(ref explicit_id) = id {
            self.link_ids.insert((explicit_id.clone(), uri.clone()), slot);
        }
        self.links[usize::from(slot - 1)] = Some(Hyperlink { id, uri });
        self.link_order.push_back(slot);
        slot
    }

    /// Shell integration marks (OSC 133): A/N/P prompt start, B/I prompt end, C command start, D command end.
    fn shell_mark(&mut self, kind: Option<u8>, rest: &[&[u8]]) {
        if self.active != PRIMARY {
            return;
        }
        let line = self.grids[PRIMARY].screen_line(self.cursor.row);
        let param_value = |key: &[u8]| -> Option<&[u8]> {
            rest.iter().find_map(|part| {
                part.split(|&b| b == b':').find_map(|kv| kv.strip_prefix(key).and_then(|v| v.strip_prefix(b"=")))
            })
        };
        match kind {
            Some(b'A' | b'N' | b'P') => {
                // Secondary/continuation prompts (`k=s` / `k=c`) do not start a new command mark.
                if matches!(param_value(b"k"), Some(b"s" | b"c")) {
                    return;
                }
                // The shell is back: whatever reported progress has ended, maybe without saying so.
                self.set_progress(Progress::Hidden);
                self.prompt_line = Some(line);
                self.prompt_end = None;
                self.prompt_click = param_value(b"click_events") == Some(b"1");
                // A prompt redrawn in place, or after the screen was cleared, replaces later marks.
                while self.marks.back().is_some_and(|m| m.prompt >= line) {
                    self.marks.pop_back();
                }
                if self.marks.len() == MAX_COMMAND_MARKS {
                    self.marks.pop_front();
                }
                self.marks.push_back(CommandMark {
                    prompt: line,
                    output_start: None,
                    output_end: None,
                    exit_code: None,
                });
            }
            Some(b'B' | b'I') => {
                self.prompt_end = Some((line, self.cursor.col));
            }
            Some(b'C') => {
                let _ = param_value(b"cmdline_url");
                self.prompt_line = None;
                self.prompt_end = None;
                self.prompt_click = false;
                if let Some(mark) = self.marks.back_mut()
                    && mark.output_start.is_none()
                {
                    mark.output_start = Some(line);
                }
            }
            Some(b'D') => {
                self.prompt_line = None;
                self.prompt_end = None;
                self.prompt_click = false;
                if let Some(mark) = self.marks.back_mut() {
                    if mark.exit_code.is_none() {
                        mark.exit_code = rest
                            .first()
                            .and_then(|bytes| std::str::from_utf8(bytes).ok())
                            .and_then(|text| text.parse::<i32>().ok());
                    }
                    if let (Some(start), None) = (mark.output_start, mark.output_end) {
                        let end = if self.cursor.col == 0 { line - 1 } else { line };
                        mark.output_end = Some(end.max(start - 1));
                    }
                }
            }
            _ => {}
        }
    }

    /// Relative horizontal cursor offset when clicking inside an active prompt
    /// that opted into `click_events=1` via `OSC 133;A`.
    pub fn prompt_click_delta(&self, line: i64, col: usize) -> Option<isize> {
        if self.active != PRIMARY || !self.prompt_click {
            return None;
        }
        let (pline, pcol) = self.prompt_end?;
        let grid = &self.grids[PRIMARY];
        let cursor_line = grid.screen_line(self.cursor.row);
        if line != pline || cursor_line != pline || col < pcol || self.cursor.col < pcol {
            return None;
        }
        let max_col = grid.line(pline)?.content_len().max(self.cursor.col);
        let target = col.min(max_col);
        let delta = target as isize - self.cursor.col as isize;
        (delta != 0).then_some(delta)
    }

    /// Prompts and command output marked by the shell, oldest first.
    pub fn command_marks(&self) -> impl DoubleEndedIterator<Item = &CommandMark> {
        self.marks.iter()
    }

    /// Absolute line number of the top viewport row.
    pub fn top_line(&self) -> i64 {
        self.grids[self.active].viewport_line(0)
    }

    /// Scrolls the viewport so the previous or next prompt is at the top.
    /// Past the last prompt, it scrolls to the bottom. Returns whether it scrolled.
    pub fn scroll_to_prompt(&mut self, previous: bool) -> bool {
        if self.active != PRIMARY {
            return false;
        }
        let grid = &mut self.grids[PRIMARY];
        let (top, oldest) = (grid.viewport_line(0), grid.oldest_line());
        let mut prompts = self.marks.iter().map(|m| m.prompt).filter(|&line| line >= oldest);
        let target = if previous { prompts.rfind(|&line| line < top) } else { prompts.find(|&line| line > top) };
        match target {
            Some(line) => grid.scroll_to_top(line),
            None if !previous => grid.reset_display_offset(),
            None => return false,
        }
        true
    }

    /// First and last cell of a command's output: the command whose output
    /// includes `line`, or with `None` the latest command that printed something.
    pub fn command_output(&self, line: Option<i64>) -> Option<(Point, Point)> {
        if self.active != PRIMARY {
            return None;
        }
        let grid = &self.grids[PRIMARY];
        let cursor_line = grid.screen_line(self.cursor.row);
        let running_end = if self.cursor.col == 0 { cursor_line - 1 } else { cursor_line };
        let range = |mark: &CommandMark| {
            let start = mark.output_start?.max(grid.oldest_line());
            let end = mark.output_end.unwrap_or(running_end);
            (end >= start).then_some((start, end))
        };
        let (start, end) = match line {
            Some(line) => self.marks.iter().rev().filter_map(range).find(|&(s, e)| (s..=e).contains(&line))?,
            None => self.marks.iter().rev().filter(|m| m.output_end.is_some()).find_map(range)?,
        };
        Some((Point::new(start, 0), Point::new(end, grid.cols() - 1)))
    }

    fn set_progress(&mut self, progress: Progress) {
        let shown = progress != Progress::Hidden;
        if shown || self.progress_shown {
            self.events.push(TermEvent::Progress(progress));
        }
        self.progress_shown = shown;
    }

    fn notify(&mut self, title: String, body: String, when: Option<NotifyWhen>) {
        let clean = |text: String| {
            let mut text: String = text.chars().filter(|c| !c.is_control()).collect();
            if text.len() > MAX_NOTIFICATION_TEXT {
                let end = (0..=MAX_NOTIFICATION_TEXT).rev().find(|&i| text.is_char_boundary(i)).unwrap_or(0);
                text.truncate(end);
            }
            text
        };
        let (title, body) = (clean(title), clean(body));
        if title.is_empty() && body.is_empty() {
            return;
        }
        // A notification needs a title; a lone body becomes the title.
        let (title, body) = if title.is_empty() { (body, String::new()) } else { (title, body) };
        self.events.push(TermEvent::Notification { title, body, when });
    }

    /// Kitty desktop notifications: <https://sw.kovidgoyal.net/kitty/desktop-notifications/>
    fn kitty_notification(&mut self, metadata: &[u8], payload: &[u8], terminator: &str) {
        let mut id = String::new();
        let mut done = true;
        let mut kind: &[u8] = b"title";
        let mut encoded = false;
        let mut when = None;
        for pair in metadata.split(|&b| b == b':') {
            let [key, b'=', value @ ..] = pair else { continue };
            match key {
                b'i' => {
                    id = value
                        .iter()
                        .filter(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'+' | b'.'))
                        .map(|&b| char::from(b))
                        .take(64)
                        .collect();
                }
                b'd' => done = value != b"0",
                b'p' => kind = value,
                b'e' => encoded = value == b"1",
                b'o' => {
                    when = match value {
                        b"always" => Some(NotifyWhen::Always),
                        b"unfocused" => Some(NotifyWhen::Unfocused),
                        b"invisible" => Some(NotifyWhen::Invisible),
                        _ => None,
                    }
                }
                _ => {}
            }
        }
        if kind == b"?" {
            let reply = format!("\x1b]99;i={id}:p=?;p=title,body:o=always,unfocused,invisible{terminator}");
            self.respond(reply.as_bytes());
            return;
        }
        let text = if encoded {
            match base64::engine::general_purpose::STANDARD.decode(payload) {
                Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
                Err(_) => return,
            }
        } else {
            String::from_utf8_lossy(payload).into_owned()
        };
        let pending = match &mut self.notification {
            Some(pending) if pending.id == id => pending,
            slot => slot.insert(PendingNotification { id, ..PendingNotification::default() }),
        };
        if when.is_some() {
            pending.when = when;
        }
        let target = match kind {
            b"title" => &mut pending.title,
            b"body" => &mut pending.body,
            _ => return,
        };
        if target.len() + text.len() <= MAX_NOTIFICATION_TEXT {
            target.push_str(&text);
        }
        if done && let Some(pending) = self.notification.take() {
            self.notify(pending.title, pending.body, pending.when);
        }
    }

    /// iTerm2 inline images: `File=args:data`, or `MultipartFile=args`, `FilePart=data`... `FileEnd`.
    fn iterm2(&mut self, command: &[u8]) {
        if let Some(rest) = command.strip_prefix(b"File=") {
            if let Some(colon) = memchr::memchr(b':', rest) {
                self.inline_image(&InlineImageArgs::parse(&rest[..colon]), &rest[colon + 1..]);
            }
        } else if let Some(args) = command.strip_prefix(b"MultipartFile=") {
            self.multipart_image = Some((InlineImageArgs::parse(args), Vec::new()));
        } else if let Some(part) = command.strip_prefix(b"FilePart=") {
            if let Some((_, data)) = &mut self.multipart_image {
                if data.len() + part.len() > MAX_INLINE_IMAGE {
                    self.multipart_image = None;
                } else {
                    data.extend_from_slice(part);
                }
            }
        } else if command == b"FileEnd"
            && let Some((args, data)) = self.multipart_image.take()
        {
            self.inline_image(&args, &data);
        }
    }

    fn inline_image(&mut self, args: &InlineImageArgs, encoded: &[u8]) {
        if !args.inline {
            return;
        }
        let Ok(data) = graphics::BASE64.decode(encoded) else {
            log::debug!("inline image: bad base64");
            return;
        };
        let ctx = self.graphics_context();
        match self.graphics.add_inline_image(&data, args, &ctx) {
            // Like kitty: the cursor ends on the image's last row, after its right edge.
            Ok((cols, rows)) => {
                for _ in 1..rows {
                    self.linefeed();
                }
                self.cursor.col = (self.cursor.col + cols as usize).min(self.cols() - 1);
                self.cursor.pending_wrap = false;
            }
            Err(error) => log::debug!("inline image: {error}"),
        }
    }

    fn decrqss(&mut self, request: &[u8]) {
        let reply = match request {
            b" q" => {
                let blinking = self.modes.contains(Modes::CURSOR_BLINK);
                let style = match (self.cursor_shape, blinking) {
                    (CursorShape::Block, true) => 1,
                    (CursorShape::Block, false) => 2,
                    (CursorShape::Underline, true) => 3,
                    (CursorShape::Underline, false) => 4,
                    (CursorShape::Beam, true) => 5,
                    (CursorShape::Beam, false) => 6,
                };
                Some(format!("{style} q"))
            }
            b"r" => Some(format!("{};{}r", self.scroll_top + 1, self.scroll_bottom + 1)),
            b"s" if self.modes.contains(Modes::DECLRMM) => {
                Some(format!("{};{}s", self.scroll_left + 1, self.scroll_right + 1))
            }
            b"m" => {
                let pen = self.cursor.pen;
                let mut attrs = vec!["0".to_string()];
                for (flag, code) in [
                    (Flags::BOLD, "1"),
                    (Flags::DIM, "2"),
                    (Flags::ITALIC, "3"),
                    (Flags::UNDERLINE, "4"),
                    (Flags::DOUBLE_UNDERLINE, "4:2"),
                    (Flags::CURLY_UNDERLINE, "4:3"),
                    (Flags::DOTTED_UNDERLINE, "4:4"),
                    (Flags::DASHED_UNDERLINE, "4:5"),
                    (Flags::BLINK, "5"),
                    (Flags::INVERSE, "7"),
                    (Flags::HIDDEN, "8"),
                    (Flags::STRIKETHROUGH, "9"),
                    (Flags::OVERLINE, "53"),
                ] {
                    if pen.flags.contains(flag) {
                        attrs.push(code.into());
                    }
                }
                for (color, base) in [(pen.fg, 38), (pen.bg, 48), (self.cursor.underline_color, 58)] {
                    match color.kind() {
                        crate::ColorKind::Indexed(i) => attrs.push(format!("{base}:5:{i}")),
                        crate::ColorKind::Rgb(r, g, b) => attrs.push(format!("{base}:2::{r}:{g}:{b}")),
                        crate::ColorKind::Default => {}
                    }
                }
                Some(format!("{}m", attrs.join(";")))
            }
            _ => None,
        };
        match reply {
            Some(reply) => self.respond(format!("\x1bP1$r{reply}\x1b\\").as_bytes()),
            None => self.respond(b"\x1bP0$r\x1b\\"),
        }
    }

    fn xtgettcap(&mut self, request: &[u8]) {
        for hex in request.split(|&b| b == b';') {
            let name = decode_hex(hex).and_then(|bytes| String::from_utf8(bytes).ok());
            let hex = String::from_utf8_lossy(hex).into_owned();
            match name.as_deref().and_then(capability) {
                Some("") => self.respond(format!("\x1bP1+r{hex}\x1b\\").as_bytes()),
                Some(value) => {
                    let encoded: String = value.bytes().map(|b| format!("{b:02X}")).collect();
                    self.respond(format!("\x1bP1+r{hex}={encoded}\x1b\\").as_bytes());
                }
                None => self.respond(format!("\x1bP0+r{hex}\x1b\\").as_bytes()),
            }
        }
    }

    /// Events for the embedding application, oldest first.
    #[inline]
    pub fn has_events(&self) -> bool {
        !self.events.is_empty()
    }

    pub fn take_events(&mut self) -> Vec<TermEvent> {
        std::mem::take(&mut self.events)
    }

    /// Answers an OSC 52 clipboard read, echoing the requested target.
    pub fn clipboard_reply(&mut self, target: &str, text: &str, terminator: &str) {
        let encoded = base64::engine::general_purpose::STANDARD.encode(text);
        self.respond(format!("\x1b]52;{target};{encoded}{terminator}").as_bytes());
    }

    pub fn set_scrollback_limit(&mut self, lines: usize) {
        self.max_scrollback = lines;
        self.grids[PRIMARY].set_max_scrollback(lines);
    }

    /// Current colors, including changes made by applications.
    pub fn palette(&self) -> &Palette {
        &self.palette
    }

    /// Changes whenever [`Terminal::palette`] changes.
    pub fn palette_generation(&self) -> u64 {
        self.palette_generation
    }

    /// Sets the configured colors. Application overrides are discarded.
    pub fn set_default_palette(&mut self, palette: Palette) {
        let was_dark = self.is_dark();
        *self.default_palette = palette;
        *self.palette = palette;
        self.palette_generation += 1;
        if self.modes.contains(Modes::COLOR_SCHEME_UPDATES) && self.is_dark() != was_dark {
            let scheme = if self.is_dark() { 1 } else { 2 };
            self.respond(format!("\x1b[?997;{scheme}n").as_bytes());
        }
    }

    pub fn graphics(&self) -> &Graphics {
        &self.graphics
    }

    pub fn graphics_mut(&mut self) -> &mut Graphics {
        &mut self.graphics
    }

    pub fn scene3d(&self) -> &Scene3d {
        &self.scene3d
    }

    pub fn scene3d_mut(&mut self) -> &mut Scene3d {
        &mut self.scene3d
    }

    /// Cell size in pixels, used to size images.
    pub fn set_cell_pixels(&mut self, width: u32, height: u32) {
        self.cell_pixels = (width.max(1), height.max(1));
    }

    /// Working directory reported by the shell (OSC 7).
    pub fn cwd(&self) -> Option<&str> {
        self.cwd.as_deref()
    }

    /// Hostname reported alongside [`Terminal::cwd`] (OSC 7), when non-empty.
    pub fn cwd_host(&self) -> Option<&str> {
        self.cwd_host.as_deref()
    }

    /// Clears the stored `OSC 7` working directory and hostname.
    pub fn clear_cwd(&mut self) {
        self.cwd = None;
        self.cwd_host = None;
    }

    pub fn set_word_separators(&mut self, separators: &str) {
        self.word_separators = separators.to_owned();
    }

    /// Absolute position of a viewport cell.
    pub fn viewport_point(&self, row: usize, col: usize) -> Point {
        let grid = self.grid();
        Point::new(grid.viewport_line(row.min(grid.rows() - 1)), col.min(grid.cols() - 1))
    }

    pub fn selection(&self) -> Option<&Selection> {
        self.selection.as_ref()
    }

    pub fn set_selection(&mut self, selection: Option<Selection>) {
        self.selection = selection;
    }

    pub fn update_selection(&mut self, point: Point) {
        if let Some(selection) = &mut self.selection {
            selection.update(point);
        }
    }

    pub fn selection_range(&self) -> Option<SelectionRange> {
        self.selection.as_ref()?.range(self.grid(), &self.word_separators)
    }

    /// The word at a viewport cell, as a double click selects it, and the column it
    /// starts at. None on blank cells and for words that start on an earlier line.
    pub fn word_at(&self, row: usize, col: usize) -> Option<(String, usize)> {
        let point = self.viewport_point(row, col);
        let range = Selection::new(crate::SelectionKind::Word, point).range(self.grid(), &self.word_separators)?;
        let text = range.text(self.grid());
        let word = text.trim();
        (!word.is_empty() && range.start.line == point.line).then(|| (word.to_owned(), range.start.col))
    }

    pub fn selection_text(&self) -> Option<String> {
        let text = self.selection_range()?.text(self.grid());
        (!text.is_empty()).then_some(text)
    }

    /// True while synchronized output holds back rendering. Expires on its own
    /// without clearing `Modes::SYNC_OUTPUT` so `DECRQM ?2026$p` stays accurate.
    pub fn sync_blocked(&mut self) -> bool {
        if self.sync_timed_out {
            return false;
        }
        match self.sync_started {
            Some(start) if start.elapsed() < SYNC_TIMEOUT => true,
            Some(_) => {
                self.sync_timed_out = true;
                false
            }
            None => false,
        }
    }

    /// Returns whether a synchronized output block (`CSI ?2026l`) ended since the last call.
    pub fn take_sync_ended(&mut self) -> bool {
        std::mem::take(&mut self.sync_ended)
    }

    /// Scrolls the viewport through history. Positive `delta` goes back in time.
    pub fn scroll_display(&mut self, delta: isize) {
        self.grids[self.active].scroll_display(delta);
    }

    pub fn resize(&mut self, cols: usize, rows: usize) {
        let cols = cols.max(1);
        let rows = rows.max(1);
        if cols == self.cols() && rows == self.rows() {
            return;
        }
        // Shells that mark their prompt redraw it after SIGWINCH from where they
        // expect it to start, clearing to the end of the screen first. Keep the
        // cursor there relative to the prompt start. The reflowed prompt stays
        // visible until the shell's redraw replaces it, so it does not flicker.
        // Only a width change rewraps the prompt, and shells such as fish only
        // redraw on width changes. A height-only resize keeps the prompt as is.
        let prompt = if cols != self.cols() { self.prompt_redraw_start() } else { None };
        for index in [PRIMARY, ALTERNATE] {
            let reflow = index == PRIMARY;
            if index == self.active {
                if let (Some((prompt_row, below)), PRIMARY) = (prompt, index) {
                    let (mut row, _) = self.grids[index].resize(cols, rows, (prompt_row, 0), reflow);
                    // The cursor stays below the prompt start, as far as the new height allows.
                    let below = below.min(rows - 1);
                    let excess = (row + below).saturating_sub(rows - 1);
                    if excess > 0 {
                        self.grids[index].scroll_up(0, rows - 1, excess, Cell::BLANK, true);
                        row -= excess;
                    }
                    self.cursor.row = row + below;
                    self.cursor.col = 0;
                    self.prompt_line = Some(self.grids[index].screen_line(row));
                    continue;
                }
                let position = (self.cursor.row, self.cursor.col);
                (self.cursor.row, self.cursor.col) = self.grids[index].resize(cols, rows, position, reflow);
            } else {
                let position = self.saved[index].map_or((0, 0), |s| (s.cursor.row, s.cursor.col));
                let (row, col) = self.grids[index].resize(cols, rows, position, reflow);
                if let Some(saved) = &mut self.saved[index] {
                    (saved.cursor.row, saved.cursor.col) = (row, col);
                }
            }
        }
        // Reflow renumbers lines: keep images, marks and the selection with their text.
        let line_map = self.grids[PRIMARY].take_line_map();
        if let Some(map) = &line_map {
            self.graphics.remap_lines(|line| map.map(line));
            if !self.scene3d.placements().is_empty() {
                self.scene3d.remap_lines(|line| map.map(line));
            }
            if prompt.is_none() {
                self.prompt_line = self.prompt_line.and_then(|line| map.map(line));
            }
            self.marks.retain_mut(|mark| {
                let Some(prompt) = map.map(mark.prompt) else { return false };
                mark.prompt = prompt;
                mark.output_start = mark.output_start.and_then(|line| map.map(line));
                mark.output_end = mark.output_end.and_then(|line| map.map(line));
                true
            });
        }
        if prompt.is_some()
            && let (Some(line), Some(mark)) = (self.prompt_line, self.marks.back_mut())
            && mark.output_start.is_none()
        {
            mark.prompt = line;
        }
        for saved in self.saved.iter_mut().flatten() {
            saved.cursor.col = saved.cursor.col.min(cols - 1);
            saved.cursor.row = saved.cursor.row.min(rows - 1);
        }
        self.selection = match self.selection.take() {
            Some(mut selection) if self.active == PRIMARY => {
                let map_point = |point: Point| match &line_map {
                    Some(map) => map.map_point(point.line, point.col).map(|(line, col)| Point::new(line, col)),
                    None => Some(Point::new(point.line, point.col.min(cols - 1))),
                };
                match (map_point(selection.anchor), map_point(selection.head)) {
                    (Some(anchor), Some(head)) => {
                        selection.anchor = anchor;
                        selection.head = head;
                        Some(selection)
                    }
                    _ => None,
                }
            }
            _ => None,
        };
        self.cursor.pending_wrap = false;
        self.scroll_top = 0;
        self.scroll_bottom = rows - 1;
        self.scroll_left = 0;
        self.scroll_right = cols - 1;
        self.tabs = default_tabs(cols);
    }

    /// Screen row of the prompt start and the cursor's distance below it, when
    /// the shell is showing a marked prompt that is fully on screen.
    fn prompt_redraw_start(&self) -> Option<(usize, usize)> {
        if self.active != PRIMARY {
            return None;
        }
        let line = self.prompt_line?;
        let grid = &self.grids[PRIMARY];
        let top = grid.screen_line(0);
        let cursor_line = grid.screen_line(self.cursor.row);
        if line < top || line > cursor_line {
            return None;
        }
        let row = (line - top) as usize;
        Some((row, self.cursor.row - row))
    }

    // ----- cursor movement ------------------------------------------------

    #[inline]
    fn has_h_margins(&self) -> bool {
        self.scroll_left > 0 || self.scroll_right + 1 < self.cols()
    }

    fn goto(&mut self, row: usize, col: usize) {
        let (row_min, row_max, col_min, col_max) = if self.modes.contains(Modes::ORIGIN) {
            (self.scroll_top, self.scroll_bottom, self.scroll_left, self.scroll_right)
        } else {
            (0, self.rows() - 1, 0, self.cols() - 1)
        };
        self.cursor.row = (row_min + row).min(row_max);
        let limit = self.line_cols(self.cursor.row) - 1;
        self.cursor.col = (col_min + col).min(col_max.min(limit));
        self.cursor.pending_wrap = false;
    }

    /// Columns usable on screen row `row`: half the screen on double size lines.
    #[inline]
    fn line_cols(&self, row: usize) -> usize {
        let grid = &self.grids[self.active];
        match grid.row(row).line_size {
            LineSize::Single => grid.cols(),
            _ => (grid.cols() / 2).max(1),
        }
    }

    fn clamp_cursor_to_line(&mut self) {
        let cols = self.line_cols(self.cursor.row);
        if self.cursor.col >= cols {
            self.cursor.col = cols - 1;
        }
    }

    fn move_up(&mut self, n: usize) {
        let top = if self.cursor.row >= self.scroll_top { self.scroll_top } else { 0 };
        self.cursor.row = self.cursor.row.saturating_sub(n).max(top);
        self.cursor.pending_wrap = false;
    }

    fn move_down(&mut self, n: usize) {
        let bottom = if self.cursor.row <= self.scroll_bottom { self.scroll_bottom } else { self.rows() - 1 };
        self.cursor.row = (self.cursor.row + n).min(bottom);
        self.cursor.pending_wrap = false;
    }

    fn move_right(&mut self, n: usize) {
        let line_max = self.line_cols(self.cursor.row) - 1;
        let right = if self.cursor.col <= self.scroll_right { self.scroll_right.min(line_max) } else { line_max };
        self.cursor.col = (self.cursor.col + n).min(right);
        self.cursor.pending_wrap = false;
    }

    fn move_left(&mut self, n: usize) {
        let left = if self.cursor.col >= self.scroll_left { self.scroll_left } else { 0 };
        self.cursor.col = self.cursor.col.saturating_sub(n).max(left);
        self.cursor.pending_wrap = false;
    }

    fn tab_forward(&mut self, n: usize) {
        let line_cols = self.line_cols(self.cursor.row);
        let limit = if self.has_h_margins() && self.cursor.col <= self.scroll_right {
            (self.scroll_right + 1).min(line_cols)
        } else {
            line_cols
        };
        for _ in 0..n {
            let next = (self.cursor.col + 1..limit).find(|&c| self.tabs[c]);
            self.cursor.col = next.unwrap_or(limit - 1);
        }
        self.cursor.pending_wrap = false;
    }

    fn tab_back(&mut self, n: usize) {
        let left = if self.has_h_margins() && self.cursor.col >= self.scroll_left { self.scroll_left } else { 0 };
        for _ in 0..n {
            let prev = (left..self.cursor.col).rev().find(|&c| self.tabs[c]);
            self.cursor.col = prev.unwrap_or(left);
        }
        self.cursor.pending_wrap = false;
    }

    fn linefeed(&mut self) {
        self.linefeed_inner(false);
    }

    #[inline]
    fn linefeed_inner(&mut self, defer: bool) {
        self.cursor.pending_wrap = false;
        let in_h = (self.scroll_left..=self.scroll_right).contains(&self.cursor.col);
        if self.cursor.row == self.scroll_bottom && in_h {
            self.scroll_up_inner(1, defer);
        } else if self.cursor.row + 1 < self.rows() {
            self.cursor.row += 1;
        }
    }

    fn reverse_index(&mut self) {
        self.cursor.pending_wrap = false;
        let in_h = (self.scroll_left..=self.scroll_right).contains(&self.cursor.col);
        if self.cursor.row == self.scroll_top && in_h {
            self.scroll_down(1);
        } else if self.cursor.row > 0 {
            self.cursor.row -= 1;
        }
    }

    fn wrap(&mut self) {
        if self.has_h_margins() && self.cursor.col == self.scroll_right {
            self.cursor.col = self.scroll_left;
            self.linefeed();
            return;
        }
        let row = self.cursor.row;
        self.grids[self.active].row_mut(row).wrapped = true;
        self.cursor.col = 0;
        self.linefeed();
    }

    fn blank(&self) -> Cell {
        Cell::erased(&self.cursor.pen)
    }

    /// Removes Sixel and inline images under cells that are written or erased,
    /// as xterm does. tmux relies on it when it redraws a window over an image.
    #[inline]
    fn erase_images(&mut self, rows: std::ops::Range<usize>, cols: std::ops::Range<usize>) {
        if !self.graphics.placements().is_empty() {
            self.erase_images_slow(rows, cols);
        }
    }

    #[cold]
    #[inline(never)]
    fn erase_images_slow(&mut self, rows: std::ops::Range<usize>, cols: std::ops::Range<usize>) {
        let top = self.grids[self.active].screen_line(0);
        let lines = top + rows.start as i64..top + rows.end as i64;
        self.graphics.erase_cells(lines, cols, self.active == ALTERNATE, self.cell_pixels);
    }

    #[inline(always)]
    fn flush_pending_clear(&mut self) {
        if self.pending_clear_start < self.pending_clear_end {
            self.flush_pending_clear_slow();
        }
    }

    #[cold]
    #[inline(never)]
    fn flush_pending_clear_slow(&mut self) {
        let start = self.pending_clear_start;
        let end = self.pending_clear_end;
        self.pending_clear_start = 0;
        self.pending_clear_end = 0;
        self.grids[self.active].clear_bottom_range(start, end);
    }

    fn scroll_up(&mut self, n: usize) {
        self.scroll_up_inner(n, false);
    }

    fn scroll_up_inner(&mut self, n: usize, defer: bool) {
        self.flush_pending_clear();
        let blank = self.blank();
        let full_screen = self.scroll_top == 0 && self.scroll_bottom + 1 == self.rows() && !self.has_h_margins();
        if full_screen && n == 1 {
            let save = self.active == PRIMARY;
            let grid = &mut self.grids[self.active];
            let stale_end = grid.scroll_up_one_fast(blank, save, defer);
            if stale_end > 0 {
                self.pending_clear_start = 0;
                self.pending_clear_end = stale_end;
            }
            if !self.graphics.placements().is_empty() {
                let oldest = grid.oldest_line();
                self.graphics.prune(oldest, self.active == ALTERNATE);
            }
            if !self.scene3d.placements().is_empty() {
                let oldest = grid.oldest_line();
                self.scene3d.prune(oldest, self.active == ALTERNATE);
            }
            if save && !self.marks.is_empty() {
                let oldest = self.grids[self.active].oldest_line();
                while self.marks.front().is_some_and(|m| m.prompt.max(m.output_end.unwrap_or(m.prompt)) < oldest) {
                    self.marks.pop_front();
                }
            }
            return;
        }
        if !full_screen {
            let top = self.grids[self.active].screen_line(self.scroll_top);
            let bottom = self.grids[self.active].screen_line(self.scroll_bottom);
            let clamped = n.min(self.scroll_bottom + 1 - self.scroll_top);
            self.graphics.scroll_region(
                top,
                bottom,
                self.scroll_left..self.scroll_right + 1,
                -(clamped as i64),
                self.active == ALTERNATE,
            );
            if !self.scene3d.placements().is_empty() {
                self.scene3d.scroll_region(
                    top,
                    bottom,
                    self.scroll_left..self.scroll_right + 1,
                    -(clamped as i64),
                    self.active == ALTERNATE,
                );
            }
        }
        if self.has_h_margins() {
            self.grids[self.active].scroll_up_region(
                self.scroll_top,
                self.scroll_bottom,
                self.scroll_left,
                self.scroll_right,
                n,
                blank,
            );
            return;
        }
        let save = self.active == PRIMARY;
        let grid = &mut self.grids[self.active];
        grid.scroll_up(self.scroll_top, self.scroll_bottom, n, blank, save);
        if !self.graphics.placements().is_empty() {
            let oldest = grid.oldest_line();
            self.graphics.prune(oldest, self.active == ALTERNATE);
        }
        if save && !self.marks.is_empty() {
            let oldest = self.grids[self.active].oldest_line();
            while self.marks.front().is_some_and(|m| m.prompt.max(m.output_end.unwrap_or(m.prompt)) < oldest) {
                self.marks.pop_front();
            }
        }
    }

    fn scroll_down(&mut self, n: usize) {
        let blank = self.blank();
        let top = self.grids[self.active].screen_line(self.scroll_top);
        let bottom = self.grids[self.active].screen_line(self.scroll_bottom);
        let clamped = n.min(self.scroll_bottom + 1 - self.scroll_top);
        self.graphics.scroll_region(
            top,
            bottom,
            self.scroll_left..self.scroll_right + 1,
            clamped as i64,
            self.active == ALTERNATE,
        );
        if !self.scene3d.placements().is_empty() {
            self.scene3d.scroll_region(
                top,
                bottom,
                self.scroll_left..self.scroll_right + 1,
                clamped as i64,
                self.active == ALTERNATE,
            );
        }
        if self.has_h_margins() {
            self.grids[self.active].scroll_down_region(
                self.scroll_top,
                self.scroll_bottom,
                self.scroll_left,
                self.scroll_right,
                n,
                blank,
            );
            return;
        }
        self.grids[self.active].scroll_down(self.scroll_top, self.scroll_bottom, n, blank);
    }

    // ----- writing ------------------------------------------------------------

    fn translate(&mut self, c: char) -> char {
        let slot = self.single_shift.take().unwrap_or(self.active_charset);
        match self.charsets[slot] {
            Charset::Ascii => c,
            Charset::Uk => {
                if c == '#' {
                    '£'
                } else {
                    c
                }
            }
            Charset::DecSpecial => match c {
                '_' => ' ',
                '`' => '◆',
                'a' => '▒',
                'b' => '␉',
                'c' => '␌',
                'd' => '␍',
                'e' => '␊',
                'f' => '°',
                'g' => '±',
                'h' => '␤',
                'i' => '␋',
                'j' => '┘',
                'k' => '┐',
                'l' => '┌',
                'm' => '└',
                'n' => '┼',
                'o' => '⎺',
                'p' => '⎻',
                'q' => '─',
                'r' => '⎼',
                's' => '⎽',
                't' => '├',
                'u' => '┤',
                'v' => '┴',
                'w' => '┬',
                'x' => '│',
                'y' => '≤',
                'z' => '≥',
                '{' => 'π',
                '|' => '≠',
                '}' => '£',
                '~' => '·',
                _ => c,
            },
        }
    }

    /// Whether a printable character continues the previous cluster: after ZWJ,
    /// as the second regional indicator of a flag, as a skin-tone modifier on an
    /// emoji base, as Hangul Jamo composition, or as an Indic GB9c conjunct.
    fn joins_cluster(&self, c: char) -> bool {
        if !self.modes.contains(Modes::GRAPHEME_CLUSTERS) {
            return false;
        }
        let Some((row, col)) = self.last_cluster else { return false };
        if self.last_was_zwj && !c.is_ascii() {
            return true;
        }
        if is_regional_indicator(c) && self.pending_regional_indicator() {
            return true;
        }
        if is_skin_tone_modifier(c) && self.last_cluster_base(row, col).is_some_and(is_emoji_modifier_base) {
            return true;
        }
        if is_hangul_jamo_extend(c) && self.last_cluster_base(row, col).is_some_and(is_hangul_jamo_base) {
            return true;
        }
        if self.last_was_virama && is_indic_consonant(c) {
            return true;
        }
        false
    }

    fn last_cluster_base(&self, row: usize, col: usize) -> Option<char> {
        let grid = &self.grids[self.active];
        if row >= grid.rows() || col >= grid.cols() {
            return None;
        }
        Some(grid.row(row).cells[col].ch)
    }

    /// Whether the last written cell holds a lone regional indicator (first half of a flag).
    fn pending_regional_indicator(&self) -> bool {
        let Some((row, col)) = self.last_cluster else { return false };
        let grid = &self.grids[self.active];
        if row >= grid.rows() || col >= grid.cols() {
            return false;
        }
        let cell = grid.row(row).cells[col];
        is_regional_indicator(cell.ch) && !cell.flags.intersects(Flags::GRAPHEME | Flags::WIDE)
    }

    /// Adds a zero width or joined character to the previous cell.
    fn append_to_cluster(&mut self, c: char) {
        let Some((row, col)) = self.last_cluster else {
            self.last_was_zwj = false;
            self.last_was_virama = false;
            return;
        };
        let line_cols = self.line_cols(row);
        let cols = if self.has_h_margins() && col <= self.scroll_right {
            (self.scroll_right + 1).min(line_cols)
        } else {
            line_cols
        };
        if row >= self.rows() || col >= cols {
            return;
        }
        if self.last_char.is_some() {
            self.last_grapheme_extra.push(c);
        }
        let base_ch = self.grids[self.active].row(row).cells[col].ch;
        let is_wide = self.grids[self.active].row(row).cells[col].flags.contains(Flags::WIDE);

        // VS15 (`U+FE0E`) requests text (narrow) presentation for an emoji-wide cell.
        if c == '\u{FE0E}' && self.modes.contains(Modes::GRAPHEME_CLUSTERS) && is_wide && is_vs16_emoji_base(base_ch) {
            let line = self.grids[self.active].row_mut(row);
            line.push_combining(col, c);
            line.cells[col].flags.remove(Flags::WIDE);
            if col + 1 < cols && line.cells[col + 1].flags.contains(Flags::WIDE_SPACER) {
                line.cells[col + 1] = Cell { ch: '\0', flags: Flags::empty(), ..line.cells[col + 1] };
            }
            if self.cursor.row == row
                && (self.cursor.col == col + 2
                    || (self.cursor.col == cols - 1 && self.cursor.pending_wrap && col + 2 == cols))
            {
                self.cursor.col = col + 1;
                self.cursor.pending_wrap = false;
            }
            self.last_was_zwj = false;
            self.last_was_virama = false;
            return;
        }

        let want_widen = self.modes.contains(Modes::GRAPHEME_CLUSTERS)
            && !is_wide
            && ((c == '\u{FE0F}' && is_vs16_emoji_base(base_ch))
                || is_regional_indicator(c)
                || is_skin_tone_modifier(c));

        // Widening at the last column with autowrap moves the 2-cell cluster
        // to the start of the next line (matching tmux `screen-write.c:3398`).
        if want_widen && col + 1 >= cols && self.modes.contains(Modes::AUTOWRAP) && cols >= 2 {
            let saved_cell = self.grids[self.active].row(row).cells[col];
            let mut extra = self.grids[self.active].row(row).combining(col).map(str::to_owned).unwrap_or_default();
            extra.push(c);
            let blank = self.blank();
            self.grids[self.active].erase(row, col..cols, blank);
            self.cursor.row = row;
            self.cursor.col = cols - 1;
            self.wrap();
            let (new_row, new_col) = (self.cursor.row, self.cursor.col);
            self.erase_images(new_row..new_row + 1, new_col..new_col + 2);
            let line = self.grids[self.active].row_mut(new_row);
            repair_wide(line, new_col, 2);
            line.touch(new_col, new_col + 2);
            line.cells[new_col] = Cell { flags: saved_cell.flags | Flags::WIDE | Flags::GRAPHEME, ..saved_cell };
            for ch in extra.chars() {
                line.push_combining(new_col, ch);
            }
            line.cells[new_col + 1] =
                Cell { ch: '\0', flags: (saved_cell.flags - Flags::CONTENT_MASK) | Flags::WIDE_SPACER, ..saved_cell };
            self.last_cluster = Some((new_row, new_col));
            if new_col + 2 >= cols {
                self.cursor.col = cols - 1;
                self.cursor.pending_wrap = true;
            } else {
                self.cursor.col = new_col + 2;
                self.cursor.pending_wrap = false;
            }
            self.last_was_zwj = c == '\u{200D}';
            self.last_was_virama = is_indic_virama(c);
            return;
        }

        let line = self.grids[self.active].row_mut(row);
        let widen = want_widen && col + 1 < cols;
        line.push_combining(col, c);
        if widen {
            if col + 2 < cols && line.cells[col + 1].flags.contains(Flags::WIDE) {
                line.cells[col + 2].flags.remove(Flags::CONTENT_MASK);
                line.cells[col + 2].ch = '\0';
            }
            let base = line.cells[col];
            line.cells[col].flags.insert(Flags::WIDE);
            line.touch(col + 1, col + 2);
            line.cells[col + 1] =
                Cell { ch: '\0', flags: (base.flags - Flags::CONTENT_MASK) | Flags::WIDE_SPACER, ..base };
            if self.cursor.row == row && self.cursor.col == col + 1 && !self.cursor.pending_wrap {
                if col + 2 >= cols {
                    self.cursor.col = cols - 1;
                    self.cursor.pending_wrap = true;
                } else {
                    self.cursor.col = col + 2;
                }
            }
        }
        self.last_was_zwj = c == '\u{200D}';
        self.last_was_virama = is_indic_virama(c);
    }

    fn write_char(&mut self, c: char, width: usize) {
        if width > self.cols() {
            return;
        }
        let autowrap = self.modes.contains(Modes::AUTOWRAP);
        if self.cursor.pending_wrap && autowrap {
            self.wrap();
        }
        let line_cols = self.line_cols(self.cursor.row);
        let cols = if self.has_h_margins() && self.cursor.col <= self.scroll_right {
            (self.scroll_right + 1).min(line_cols)
        } else {
            line_cols
        };
        if width > cols {
            return;
        }
        self.clamp_cursor_to_line();
        if width == 2 && self.cursor.col + 1 >= cols {
            if autowrap {
                let (row, col) = (self.cursor.row, self.cursor.col);
                let blank = self.blank();
                let in_h_margin = self.has_h_margins() && col == self.scroll_right;
                let grid = &mut self.grids[self.active];
                grid.erase(row, col..cols, blank);
                if cols == grid.cols() && !in_h_margin {
                    let line = grid.row_mut(row);
                    line.touch(cols - 1, cols);
                    line.cells[cols - 1].flags.insert(Flags::WIDE_SPACER);
                }
                self.wrap();
            } else {
                self.cursor.col = cols - 2;
            }
        }

        let (row, col) = (self.cursor.row, self.cursor.col);
        self.erase_images(row..row + 1, col..col + width);
        if self.modes.contains(Modes::INSERT) {
            self.insert_blanks(width);
        }
        if self.multicell {
            self.clear_multicells(row, col, width);
        }

        let pen = self.cursor.pen;
        let line = self.grids[self.active].row_mut(row);
        repair_wide(line, col, width);
        line.touch(col, col + width);
        if width == 2 {
            line.cells[col] = Cell { ch: c, flags: pen.flags | Flags::WIDE, ..pen };
            line.cells[col + 1] = Cell { ch: '\0', flags: pen.flags | Flags::WIDE_SPACER, ..pen };
        } else {
            line.cells[col] = Cell { ch: c, ..pen };
        }
        self.last_cluster = Some((row, col));
        self.last_was_zwj = false;

        if col + width >= cols {
            self.cursor.col = cols - 1;
            self.cursor.pending_wrap = true;
        } else {
            self.cursor.col = col + width;
            self.cursor.pending_wrap = false;
        }
    }

    /// Clears scaled text blocks (OSC 66) that overlap `width` cells at `row`, `col`.
    fn clear_multicells(&mut self, row: usize, col: usize, width: usize) {
        let grid = &self.grids[self.active];
        let (rows, cols) = (grid.rows(), grid.cols());
        let blocks: Vec<(usize, usize, TextSize)> = (col..(col + width).min(cols))
            .filter_map(|x| {
                let size = self.extended.get(grid.row(row).cells[x].extended).size?;
                Some((row.checked_sub(usize::from(size.dy))?, x.checked_sub(usize::from(size.dx))?, size))
            })
            .collect();
        for (top, left, size) in blocks {
            let (block_cols, block_rows) = size.cells();
            for y in top..(top + block_rows).min(rows) {
                let line = self.grids[self.active].row_mut(y);
                for cell in &mut line.cells[left..(left + block_cols).min(cols)] {
                    let extended = *self.extended.get(cell.extended);
                    if extended.size.is_some() {
                        cell.extended = self.extended.intern(Extended { size: None, ..extended });
                        cell.ch = '\0';
                        cell.flags.remove(Flags::CONTENT_MASK);
                    }
                }
                line.touch(left, left + 1);
            }
        }
    }

    /// Kitty text sizing: <https://sw.kovidgoyal.net/kitty/text-sizing-protocol/>
    fn text_sizing(&mut self, metadata: &[u8], text: &[u8]) {
        let mut size =
            TextSize { scale: 1, width: 0, numerator: 0, denominator: 0, vertical: 0, horizontal: 0, dx: 0, dy: 0 };
        for pair in metadata.split(|&b| b == b':') {
            let [key, b'=', value @ ..] = pair else { continue };
            let Some(number) = parse_number(value) else { continue };
            match key {
                b's' => size.scale = number.clamp(1, 7) as u8,
                b'w' => size.width = number.min(7) as u8,
                b'n' => size.numerator = number.min(15) as u8,
                b'd' => size.denominator = number.min(15) as u8,
                b'v' => size.vertical = number.min(2) as u8,
                b'h' => size.horizontal = number.min(2) as u8,
                _ => {}
            }
        }
        let text = String::from_utf8_lossy(&text[..text.len().min(4096)]);
        let text: String = text.chars().filter(|c| !c.is_control()).collect();
        let fractional = size.numerator > 0 && size.denominator > size.numerator;
        if size.scale == 1 && size.width == 0 && !fractional {
            for c in text.chars() {
                self.print(c);
            }
            return;
        }
        if size.width > 0 {
            self.write_multicell(&text, size);
            return;
        }
        // Without a width, every grapheme gets its own block, as wide as the grapheme.
        let mut clusters: Vec<(String, u8)> = Vec::new();
        let mut after_joiner = false;
        for c in text.chars() {
            let width = char_width(c, self.ambiguous_width).unwrap_or(0) as u8;
            let flag_pair = is_regional_indicator(c)
                && clusters.last().is_some_and(|(s, _)| s.chars().count() == 1 && s.starts_with(is_regional_indicator));
            match clusters.last_mut() {
                Some((cluster, cluster_width)) if after_joiner || width == 0 || flag_pair => {
                    cluster.push(c);
                    if c == '\u{FE0F}' || flag_pair {
                        *cluster_width = 2;
                    }
                }
                _ => clusters.push((c.to_string(), width.max(1))),
            }
            after_joiner = c == '\u{200D}';
        }
        for (cluster, width) in clusters {
            self.write_multicell(&cluster, TextSize { width, ..size });
        }
    }

    /// Writes `text` into one block of `size.scale * size.width` columns and `size.scale` rows.
    fn write_multicell(&mut self, text: &str, size: TextSize) {
        let mut chars = text.chars();
        let Some(first) = chars.next() else { return };
        let (block_cols, block_rows) = size.cells();
        let (rows, cols) = (self.rows(), self.cols());
        let (top, bottom) = if self.in_scroll_region() { (self.scroll_top, self.scroll_bottom) } else { (0, rows - 1) };
        if block_cols > cols || block_rows > bottom + 1 - top {
            return;
        }
        let autowrap = self.modes.contains(Modes::AUTOWRAP);
        if self.cursor.pending_wrap && autowrap {
            self.wrap();
        }
        if self.cursor.col + block_cols > cols {
            if autowrap {
                self.wrap();
            } else {
                self.cursor.col = cols - block_cols;
            }
        }
        let overflow = (self.cursor.row + block_rows).saturating_sub(bottom + 1);
        if overflow > 0 {
            self.scroll_up(overflow);
            self.cursor.row -= overflow;
        }
        let (row, col) = (self.cursor.row, self.cursor.col);
        self.multicell = true;
        let pen = self.cursor.pen;
        let attributes = *self.extended.get(pen.extended);
        for dy in 0..block_rows {
            self.clear_multicells(row + dy, col, block_cols);
            for dx in 0..block_cols {
                let part = TextSize { dx: dx as u8, dy: dy as u8, ..size };
                let extended = self.extended.intern(Extended { size: Some(part), ..attributes });
                let line = self.grids[self.active].row_mut(row + dy);
                repair_wide(line, col + dx, 1);
                line.touch(col + dx, col + dx + 1);
                line.cells[col + dx] = if (dx, dy) == (0, 0) {
                    Cell { ch: first, extended, ..pen }
                } else {
                    Cell { ch: '\0', flags: pen.flags | Flags::WIDE_SPACER, extended, ..pen }
                };
            }
        }
        let line = self.grids[self.active].row_mut(row);
        for c in chars {
            line.push_combining(col, c);
        }
        self.last_cluster = None;
        self.last_char = None;
        self.last_grapheme_extra.clear();
        if col + block_cols >= cols {
            self.cursor.col = cols - 1;
            self.cursor.pending_wrap = true;
        } else {
            self.cursor.col = col + block_cols;
            self.cursor.pending_wrap = false;
        }
    }

    fn insert_blanks(&mut self, n: usize) {
        let (row, col) = (self.cursor.row, self.cursor.col);
        let right = if self.has_h_margins() && col >= self.scroll_left && col <= self.scroll_right {
            self.scroll_right
        } else {
            self.cols() - 1
        };
        self.erase_images(row..row + 1, col..right + 1);
        let blank = self.blank();
        self.grids[self.active].row_mut(row).insert_cells_in(col, right, n, blank);
        self.cursor.pending_wrap = false;
    }

    fn delete_chars(&mut self, n: usize) {
        let (row, col) = (self.cursor.row, self.cursor.col);
        let right = if self.has_h_margins() && col >= self.scroll_left && col <= self.scroll_right {
            self.scroll_right
        } else {
            self.cols() - 1
        };
        let blank = self.blank();
        self.erase_images(row..row + 1, col..right + 1);
        self.grids[self.active].row_mut(row).delete_cells_in(col, right, n, blank);
        self.cursor.pending_wrap = false;
    }

    fn erase_display(&mut self, mode: u16) {
        let blank = self.blank();
        let (rows, cols) = (self.rows(), self.cols());
        let (row, col) = (self.cursor.row, self.cursor.col);
        match mode {
            0 => {
                self.erase_images(row..row + 1, col..cols);
                self.erase_images(row + 1..rows, 0..cols);
            }
            1 => {
                self.erase_images(0..row, 0..cols);
                self.erase_images(row..row + 1, 0..col + 1);
            }
            _ => {}
        }
        let grid = &mut self.grids[self.active];
        match mode {
            0 => {
                grid.erase(row, col..cols, blank);
                for r in row + 1..rows {
                    grid.erase_row(r, blank);
                }
            }
            1 => {
                for r in 0..row {
                    grid.erase_row(r, blank);
                }
                grid.erase(row, 0..col + 1, blank);
            }
            2 => {
                for r in 0..rows {
                    grid.erase_row(r, blank);
                }
                let top = grid.screen_line(0);
                self.graphics.clear_screen(top, rows, self.active == ALTERNATE);
                if !self.scene3d.placements().is_empty() {
                    self.scene3d.clear_screen(top, rows, self.active == ALTERNATE);
                }
            }
            3 => {
                grid.clear_scrollback();
                let oldest = grid.oldest_line();
                self.graphics.prune(oldest, self.active == ALTERNATE);
                if !self.scene3d.placements().is_empty() {
                    self.scene3d.prune(oldest, self.active == ALTERNATE);
                }
                self.selection = None;
            }
            _ => {}
        }
    }

    fn erase_line(&mut self, mode: u16) {
        let blank = self.blank();
        let cols = self.cols();
        let (row, col) = (self.cursor.row, self.cursor.col);
        let range = match mode {
            0 => col..cols,
            1 => 0..col + 1,
            2 => 0..cols,
            _ => return,
        };
        self.erase_images(row..row + 1, range.clone());
        self.grids[self.active].erase(row, range, blank);
    }

    fn in_scroll_region(&self) -> bool {
        (self.scroll_top..=self.scroll_bottom).contains(&self.cursor.row)
            && (self.scroll_left..=self.scroll_right).contains(&self.cursor.col)
    }

    fn insert_lines(&mut self, n: usize) {
        if !self.in_scroll_region() {
            return;
        }
        let blank = self.blank();
        let (row, bottom) = (self.cursor.row, self.scroll_bottom);
        let (left, right) = (self.scroll_left, self.scroll_right);
        self.erase_images(row..bottom + 1, left..right + 1);
        self.grids[self.active].scroll_down_region(row, bottom, left, right, n, blank);
        self.cursor.col = left;
        self.cursor.pending_wrap = false;
    }

    fn delete_lines(&mut self, n: usize) {
        if !self.in_scroll_region() {
            return;
        }
        let blank = self.blank();
        let (row, bottom) = (self.cursor.row, self.scroll_bottom);
        let (left, right) = (self.scroll_left, self.scroll_right);
        self.erase_images(row..bottom + 1, left..right + 1);
        self.grids[self.active].scroll_up_region(row, bottom, left, right, n, blank);
        self.cursor.col = left;
        self.cursor.pending_wrap = false;
    }

    /// Resolves `(top, left, bottom, right)` rectangle coordinates for VT420 rect ops.
    fn rect_bounds(&self, params: &Params, offset: usize) -> Option<(usize, usize, usize, usize)> {
        let (rows, cols) = (self.rows(), self.cols());
        let (row_off, col_off, max_row, max_col) = if self.modes.contains(Modes::ORIGIN) {
            (self.scroll_top, self.scroll_left, self.scroll_bottom, self.scroll_right)
        } else {
            (0, 0, rows - 1, cols - 1)
        };
        let top = (row_off + params.get_or(offset, 1) as usize - 1).min(max_row);
        let left = (col_off + params.get_or(offset + 1, 1) as usize - 1).min(max_col);
        let bottom = (row_off + params.get_or(offset + 2, (max_row - row_off + 1) as u16) as usize - 1).min(max_row);
        let right = (col_off + params.get_or(offset + 3, (max_col - col_off + 1) as u16) as usize - 1).min(max_col);
        (top <= bottom && left <= right).then_some((top, left, bottom, right))
    }

    /// Fill rectangular area (DECFRA, `CSI Pc ; Pt ; Pl ; Pb ; Pr $ x`).
    fn fill_rect(&mut self, params: &Params) {
        let code = params.raw(0).unwrap_or(0);
        let ch = match code {
            0 => ' ',
            0x20..=0x7e | 0xa0..=0xff => char::from(code as u8),
            _ => return,
        };
        let Some((top, left, bottom, right)) = self.rect_bounds(params, 1) else { return };
        let cols = self.cols();
        self.erase_images(top..bottom + 1, left..right + 1);
        if self.multicell {
            for r in top..=bottom {
                self.clear_multicells(r, left, right + 1 - left);
            }
        }
        let fill =
            if ch == ' ' && self.cursor.pen == Cell::BLANK { Cell::BLANK } else { Cell { ch, ..self.cursor.pen } };
        let grid = &mut self.grids[self.active];
        for r in top..=bottom {
            let line = grid.row_mut(r);
            repair_wide(line, left, right + 1 - left);
            line.touch(left, right + 1);
            line.cells[left..=right].fill(fill);
            if right + 1 == cols {
                line.wrapped = false;
            }
        }
    }

    /// Erase rectangular area (DECERA `$ z` / DECSERA `$ {`).
    fn erase_rect(&mut self, params: &Params) {
        let Some((top, left, bottom, right)) = self.rect_bounds(params, 0) else { return };
        self.erase_images(top..bottom + 1, left..right + 1);
        if self.multicell {
            for r in top..=bottom {
                self.clear_multicells(r, left, right + 1 - left);
            }
        }
        let blank = self.blank();
        for r in top..=bottom {
            self.grids[self.active].erase(r, left..right + 1, blank);
        }
    }

    /// Copy rectangular area (DECCRA, `CSI Pts;Pls;Pbs;Prs;Pps;Ptd;Pld;Ppd $ v`).
    fn copy_rect(&mut self, params: &Params) {
        let Some((src_top, src_left, src_bottom, src_right)) = self.rect_bounds(params, 0) else { return };
        let (rows, cols) = (self.rows(), self.cols());
        let (row_off, col_off, max_row, max_col) = if self.modes.contains(Modes::ORIGIN) {
            (self.scroll_top, self.scroll_left, self.scroll_bottom, self.scroll_right)
        } else {
            (0, 0, rows - 1, cols - 1)
        };
        let dst_top = (row_off + params.get_or(5, 1) as usize - 1).min(max_row);
        let dst_left = (col_off + params.get_or(6, 1) as usize - 1).min(max_col);
        let height = (src_bottom - src_top + 1).min(max_row - dst_top + 1);
        let width = (src_right - src_left + 1).min(max_col - dst_left + 1);
        if height == 0 || width == 0 {
            return;
        }
        let captured: Vec<Vec<Cell>> = (src_top..src_top + height)
            .map(|r| self.grids[self.active].row(r).cells[src_left..src_left + width].to_vec())
            .collect();
        self.erase_images(dst_top..dst_top + height, dst_left..dst_left + width);
        let grid = &mut self.grids[self.active];
        for (dy, mut cells) in captured.into_iter().enumerate() {
            if let Some(first) = cells.first_mut()
                && first.flags.contains(Flags::WIDE_SPACER)
            {
                *first = Cell::BLANK;
            }
            if let Some(last) = cells.last_mut()
                && last.flags.contains(Flags::WIDE)
            {
                *last = Cell::BLANK;
            }
            if cells.last().is_some_and(|c| c.flags.contains(Flags::WIDE_SPACER))
                && (cells.len() < 2 || !cells[cells.len() - 2].flags.contains(Flags::WIDE))
            {
                *cells.last_mut().expect("non-empty") = Cell::BLANK;
            }
            let line = grid.row_mut(dst_top + dy);
            repair_wide(line, dst_left, width);
            line.touch(dst_left, dst_left + width);
            line.cells[dst_left..dst_left + width].copy_from_slice(&cells);
        }
    }

    /// Change/Reverse attributes in rectangular area (DECCARA `$ r` / DECRARA `$ t`).
    fn modify_rect_attrs(&mut self, params: &Params, reverse: bool) {
        let Some((top, left, bottom, right)) = self.rect_bounds(params, 0) else { return };
        let attrs: Vec<u16> = params.groups().skip(4).map(|g| g[0]).collect();
        let rect_mode = self.modes.contains(Modes::RECT_ATTR_SCOPE);
        let cols = self.cols();
        let grid = &mut self.grids[self.active];
        for r in top..=bottom {
            let start = if rect_mode || r == top { left } else { 0 };
            let end = if rect_mode || r == bottom { right } else { cols - 1 };
            let line = grid.row_mut(r);
            line.mark_occupied(end + 1);
            for cell in &mut line.cells[start..=end] {
                for &attr in &attrs {
                    if reverse {
                        match attr {
                            0 => cell.flags.toggle(Flags::BOLD | Flags::UNDERLINE | Flags::BLINK | Flags::INVERSE),
                            1 => cell.flags.toggle(Flags::BOLD),
                            4 => cell.flags.toggle(Flags::UNDERLINE),
                            5 => cell.flags.toggle(Flags::BLINK),
                            7 => cell.flags.toggle(Flags::INVERSE),
                            _ => {}
                        }
                    } else {
                        match attr {
                            0 => cell.flags.remove(Flags::BOLD | Flags::UNDERLINE | Flags::BLINK | Flags::INVERSE),
                            1 => cell.flags.insert(Flags::BOLD),
                            4 => cell.flags.insert(Flags::UNDERLINE),
                            5 => cell.flags.insert(Flags::BLINK),
                            7 => cell.flags.insert(Flags::INVERSE),
                            22 => cell.flags.remove(Flags::BOLD),
                            24 => cell.flags.remove(Flags::ANY_UNDERLINE),
                            25 => cell.flags.remove(Flags::BLINK),
                            27 => cell.flags.remove(Flags::INVERSE),
                            _ => {}
                        }
                    }
                }
            }
        }
    }

    /// Request checksum of rectangular area (DECRQCRA, `CSI Pid;Pp;Pt;Pl;Pb;Pr * y`).
    fn rect_checksum(&mut self, params: &Params) {
        let pid = params.raw(0).unwrap_or(0);
        let mut sum: u16 = 0;
        if let Some((top, left, bottom, right)) = self.rect_bounds(params, 2) {
            let grid = &self.grids[self.active];
            for r in top..=bottom {
                let row = grid.row(r);
                for cell in &row.cells[left..=right] {
                    let ch = if cell.ch == '\0' { ' ' } else { cell.ch };
                    sum = sum.wrapping_add(u32::from(ch) as u16);
                }
            }
        }
        self.respond(format!("\x1bP{pid}!~{sum:04X}\x1b\\").as_bytes());
    }

    // ----- state save / restore -----------------------------------------------

    fn save_cursor(&mut self) {
        self.saved[self.active] = Some(SavedCursor {
            cursor: self.cursor,
            origin: self.modes.contains(Modes::ORIGIN),
            charsets: self.charsets,
            active_charset: self.active_charset,
        });
    }

    fn restore_cursor(&mut self) {
        match self.saved[self.active] {
            Some(saved) => {
                self.cursor = saved.cursor;
                self.cursor.row = self.cursor.row.min(self.rows() - 1);
                self.cursor.col = self.cursor.col.min(self.cols() - 1);
                self.modes.set(Modes::ORIGIN, saved.origin);
                self.charsets = saved.charsets;
                self.active_charset = saved.active_charset;
            }
            None => {
                self.cursor = Cursor::default();
                self.modes.remove(Modes::ORIGIN);
            }
        }
    }

    fn switch_screen(&mut self, alternate: bool, clear: bool) {
        let target = if alternate { ALTERNATE } else { PRIMARY };
        if target != self.active {
            self.active = target;
            self.modes.set(Modes::ALT_SCREEN, alternate);
            self.scroll_top = 0;
            self.scroll_bottom = self.rows() - 1;
            self.scroll_left = 0;
            self.scroll_right = self.cols() - 1;
            self.grids[target].damage_all();
            self.selection = None;
            if !alternate {
                self.graphics.clear_alt_screen();
                if !self.scene3d.placements().is_empty() {
                    self.scene3d.clear_alt_screen();
                }
                self.keyboard[ALTERNATE].clear();
                self.pointer_stack.clear();
                if self.pointer_shape_set {
                    self.pointer_shape_set = false;
                    self.events.push(TermEvent::PointerShape(String::new()));
                }
            }
        }
        if clear && alternate {
            let (rows, cols) = (self.rows(), self.cols());
            let blank = self.blank();
            for r in 0..rows {
                self.grids[ALTERNATE].erase(r, 0..cols, blank);
            }
        }
    }

    /// Soft terminal reset (DECSTR, `CSI ! p`): resets modes, margins,
    /// charsets, pen, keyboard protocol stack, and saved cursor without
    /// clearing the screen or history.
    fn soft_reset(&mut self) {
        self.modes.insert(Modes::AUTOWRAP | Modes::CURSOR_VISIBLE | Modes::SIXEL_PRIVATE_PALETTE);
        self.modes.remove(
            Modes::ORIGIN
                | Modes::INSERT
                | Modes::APP_CURSOR
                | Modes::APP_KEYPAD
                | Modes::APP_ESCAPE
                | Modes::LINEFEED_NEWLINE
                | Modes::CURSOR_BLINK
                | Modes::DECLRMM
                | Modes::SIXEL_DISPLAY
                | Modes::SIXEL_CURSOR_RIGHT
                | Modes::RECT_ATTR_SCOPE,
        );
        self.scroll_top = 0;
        self.scroll_bottom = self.rows() - 1;
        self.scroll_left = 0;
        self.scroll_right = self.cols() - 1;
        self.charsets = [Charset::Ascii; 4];
        self.active_charset = 0;
        self.single_shift = None;
        self.cursor.pen = Cell::BLANK;
        self.cursor.underline_color = Color::DEFAULT;
        self.cursor.link = 0;
        self.cursor.link_extended = 0;
        self.cursor.pending_wrap = false;
        self.cursor_shape = self.default_cursor_shape;
        self.modes.set(Modes::CURSOR_BLINK, self.default_cursor_blink);
        self.saved[self.active] = None;
        self.keyboard[self.active].clear();
        self.modify_other_keys = 0;
    }

    fn reset(&mut self) {
        let title = std::mem::take(&mut self.title);
        let shape = self.default_cursor_shape;
        let blink = self.default_cursor_blink;
        let ambiguous_width = self.ambiguous_width;
        let palette = *self.default_palette;
        let generation = self.palette_generation + 1;
        let cell_pixels = self.cell_pixels;
        let separators = std::mem::take(&mut self.word_separators);
        // Snapshots keep a copy of the table, so indexes must stay valid.
        let extended = std::mem::take(&mut self.extended);
        let events = std::mem::take(&mut self.events);
        let progress_shown = self.progress_shown;
        let pointer_shape_set = self.pointer_shape_set;
        *self = Self::new(self.cols(), self.rows(), self.max_scrollback);
        self.events = events;
        if progress_shown {
            self.events.push(TermEvent::Progress(Progress::Hidden));
        }
        if pointer_shape_set {
            self.events.push(TermEvent::PointerShape(String::new()));
        }
        self.extended = extended;
        self.default_cursor_shape = shape;
        self.default_cursor_blink = blink;
        self.cursor_shape = shape;
        self.modes.set(Modes::CURSOR_BLINK, blink);
        self.ambiguous_width = ambiguous_width;
        self.title = title;
        *self.default_palette = palette;
        *self.palette = palette;
        self.palette_generation = generation;
        self.cell_pixels = cell_pixels;
        self.word_separators = separators;
    }

    // ----- modes ----------------------------------------------------------------

    fn set_ansi_mode(&mut self, mode: u16, on: bool) {
        match mode {
            4 => self.modes.set(Modes::INSERT, on),
            20 => self.modes.set(Modes::LINEFEED_NEWLINE, on),
            // ANSI mode 34: cursor very visible (normal vs very visible); accepted silently.
            34 => {}
            _ => self.unhandled(format_args!("ANSI mode {mode}")),
        }
    }

    fn ansi_mode_state(&self, mode: u16) -> u8 {
        match mode {
            4 => {
                if self.modes.contains(Modes::INSERT) {
                    1
                } else {
                    2
                }
            }
            20 => {
                if self.modes.contains(Modes::LINEFEED_NEWLINE) {
                    1
                } else {
                    2
                }
            }
            34 => 2,
            _ => 0,
        }
    }

    fn set_dec_mode(&mut self, mode: u16, on: bool) {
        match mode {
            1 => self.modes.set(Modes::APP_CURSOR, on),
            // DECCOLM: with mode 40 the screen switches to 132 or 80 columns and
            // the application is asked to resize the window. Either way, like
            // xterm, the screen is cleared, margins reset and the cursor homed.
            3 => {
                let cols = if on { 132 } else { 80 };
                if self.modes.contains(Modes::ALLOW_COLUMN_SWITCH) && cols != self.cols() {
                    let rows = self.rows();
                    self.resize(cols, rows);
                    self.events.push(TermEvent::ColumnsChanged(cols));
                }
                self.erase_display(2);
                self.scroll_top = 0;
                self.scroll_bottom = self.rows() - 1;
                self.scroll_left = 0;
                self.scroll_right = self.cols() - 1;
                self.goto(0, 0);
            }
            5 => {
                self.modes.set(Modes::REVERSE_VIDEO, on);
                self.grids[self.active].damage_all();
            }
            6 => {
                self.modes.set(Modes::ORIGIN, on);
                self.goto(0, 0);
            }
            7 => self.modes.set(Modes::AUTOWRAP, on),
            12 => self.modes.set(Modes::CURSOR_BLINK, on),
            25 => {
                if !on {
                    self.cursor_hidden_in_frame = true;
                }
                self.modes.set(Modes::CURSOR_VISIBLE, on);
            }
            80 => self.modes.set(Modes::SIXEL_DISPLAY, on),
            9 | 1000 | 1002 | 1003 => {
                let flag = match mode {
                    9 => Modes::MOUSE_X10,
                    1000 => Modes::MOUSE_NORMAL,
                    1002 => Modes::MOUSE_BUTTON,
                    _ => Modes::MOUSE_ANY,
                };
                if on {
                    self.modes.remove(Modes::MOUSE_TRACKING);
                    self.modes.insert(flag);
                } else {
                    self.modes.remove(flag);
                }
            }
            1004 => {
                let was_on = self.modes.contains(Modes::FOCUS_EVENTS);
                self.modes.set(Modes::FOCUS_EVENTS, on);
                if on && !was_on {
                    self.events.push(TermEvent::FocusEventsEnabled);
                }
            }
            // UTF-8 mouse encoding (mode 1005): tmux always resets it on attach/detach.
            1005 => {}
            1006 => self.modes.set(Modes::MOUSE_SGR, on),
            1016 => self.modes.set(Modes::MOUSE_SGR_PIXELS, on),
            1070 => self.modes.set(Modes::SIXEL_PRIVATE_PALETTE, on),
            2027 => self.modes.set(Modes::GRAPHEME_CLUSTERS, on),
            40 => self.modes.set(Modes::ALLOW_COLUMN_SWITCH, on),
            69 => {
                self.modes.set(Modes::DECLRMM, on);
                if !on {
                    self.scroll_left = 0;
                    self.scroll_right = self.cols() - 1;
                }
            }
            1007 => self.modes.set(Modes::ALTERNATE_SCROLL, on),
            47 | 1047 => self.switch_screen(on, mode == 1047 && on),
            1048 => {
                if on {
                    self.save_cursor();
                } else {
                    self.restore_cursor();
                }
            }
            1049 => {
                if on {
                    self.save_cursor();
                    self.switch_screen(true, true);
                } else {
                    self.switch_screen(false, false);
                    self.restore_cursor();
                }
            }
            2004 => self.modes.set(Modes::BRACKETED_PASTE, on),
            2031 => self.modes.set(Modes::COLOR_SCHEME_UPDATES, on),
            2026 => {
                let was_on = self.modes.contains(Modes::SYNC_OUTPUT);
                self.modes.set(Modes::SYNC_OUTPUT, on);
                self.sync_started = if on { now_instant() } else { None };
                self.sync_timed_out = false;
                if was_on && !on {
                    self.sync_ended = true;
                }
            }
            7727 => self.modes.set(Modes::APP_ESCAPE, on),
            8452 => self.modes.set(Modes::SIXEL_CURSOR_RIGHT, on),
            _ => self.unhandled(format_args!("DEC mode ?{mode}")),
        }
    }

    /// DECRQM reply state for a DEC private mode: 0=unrecognized, 1=set,
    /// 2=reset, 3=permanently set, 4=permanently reset.
    fn dec_mode_reply_state(&self, mode: u16) -> u8 {
        match mode {
            3 => {
                if !self.modes.contains(Modes::ALLOW_COLUMN_SWITCH) {
                    return 4;
                }
                return if self.cols() == 132 { 1 } else { 2 };
            }
            1005 => return 4,
            1048 => return if self.saved[self.active].is_some() { 1 } else { 2 },
            _ => {}
        }
        let flag = match mode {
            1 => Modes::APP_CURSOR,
            5 => Modes::REVERSE_VIDEO,
            6 => Modes::ORIGIN,
            7 => Modes::AUTOWRAP,
            12 => Modes::CURSOR_BLINK,
            25 => Modes::CURSOR_VISIBLE,
            80 => Modes::SIXEL_DISPLAY,
            9 => Modes::MOUSE_X10,
            1000 => Modes::MOUSE_NORMAL,
            1002 => Modes::MOUSE_BUTTON,
            1003 => Modes::MOUSE_ANY,
            1004 => Modes::FOCUS_EVENTS,
            1006 => Modes::MOUSE_SGR,
            1016 => Modes::MOUSE_SGR_PIXELS,
            1007 => Modes::ALTERNATE_SCROLL,
            1070 => Modes::SIXEL_PRIVATE_PALETTE,
            2027 => Modes::GRAPHEME_CLUSTERS,
            40 => Modes::ALLOW_COLUMN_SWITCH,
            69 => Modes::DECLRMM,
            47 | 1047 | 1049 => Modes::ALT_SCREEN,
            2004 => Modes::BRACKETED_PASTE,
            2026 => Modes::SYNC_OUTPUT,
            2031 => Modes::COLOR_SCHEME_UPDATES,
            7727 => Modes::APP_ESCAPE,
            8452 => Modes::SIXEL_CURSOR_RIGHT,
            _ => return 0,
        };
        if self.modes.contains(flag) { 1 } else { 2 }
    }

    fn sgr(&mut self, params: &Params) {
        let plain = self.cursor.link_extended;
        if params.is_empty() {
            self.cursor.pen = Cell { extended: plain, ..Cell::BLANK };
            self.cursor.underline_color = Color::DEFAULT;
            return;
        }
        let mut pen = self.cursor.pen;
        let mut underline_color = self.cursor.underline_color;
        let mut extended_changed = false;
        if let Some(values) = params.plain_values() {
            let mut idx = 0;
            while idx < values.len() {
                match values[idx] {
                    0 => {
                        pen = Cell { extended: plain, ..Cell::BLANK };
                        if !underline_color.is_default() {
                            underline_color = Color::DEFAULT;
                            extended_changed = true;
                        }
                    }
                    1 => pen.flags.insert(Flags::BOLD),
                    2 => pen.flags.insert(Flags::DIM),
                    3 => pen.flags.insert(Flags::ITALIC),
                    4 => {
                        pen.flags.remove(Flags::ANY_UNDERLINE);
                        pen.flags.insert(Flags::UNDERLINE);
                    }
                    5 | 6 => pen.flags.insert(Flags::BLINK),
                    7 => pen.flags.insert(Flags::INVERSE),
                    8 => pen.flags.insert(Flags::HIDDEN),
                    9 => pen.flags.insert(Flags::STRIKETHROUGH),
                    21 => {
                        pen.flags.remove(Flags::ANY_UNDERLINE);
                        pen.flags.insert(Flags::DOUBLE_UNDERLINE);
                    }
                    22 => pen.flags.remove(Flags::BOLD | Flags::DIM),
                    23 => pen.flags.remove(Flags::ITALIC),
                    24 => pen.flags.remove(Flags::ANY_UNDERLINE),
                    25 => pen.flags.remove(Flags::BLINK),
                    27 => pen.flags.remove(Flags::INVERSE),
                    28 => pen.flags.remove(Flags::HIDDEN),
                    29 => pen.flags.remove(Flags::STRIKETHROUGH),
                    n @ 30..=37 => pen.fg = Color::indexed((n - 30) as u8),
                    code @ (38 | 48 | 58) => {
                        let color = match values.get(idx + 1).copied() {
                            Some(5) => {
                                idx += 2;
                                values.get(idx).map(|&c| Color::indexed(c.min(255) as u8))
                            }
                            Some(2) => {
                                let color = values.get(idx + 4).map(|&b| {
                                    Color::rgb(
                                        values[idx + 2].min(255) as u8,
                                        values[idx + 3].min(255) as u8,
                                        b.min(255) as u8,
                                    )
                                });
                                idx = (idx + 4).min(values.len());
                                color
                            }
                            Some(_) => {
                                idx += 1;
                                None
                            }
                            None => None,
                        };
                        if let Some(color) = color {
                            match code {
                                38 => pen.fg = color,
                                48 => pen.bg = color,
                                _ => {
                                    underline_color = color;
                                    extended_changed = true;
                                }
                            }
                        }
                    }
                    39 => pen.fg = Color::DEFAULT,
                    n @ 40..=47 => pen.bg = Color::indexed((n - 40) as u8),
                    49 => pen.bg = Color::DEFAULT,
                    53 => pen.flags.insert(Flags::OVERLINE),
                    55 => pen.flags.remove(Flags::OVERLINE),
                    59 => {
                        if !underline_color.is_default() {
                            underline_color = Color::DEFAULT;
                            extended_changed = true;
                        }
                    }
                    n @ 90..=97 => pen.fg = Color::indexed((n - 90 + 8) as u8),
                    n @ 100..=107 => pen.bg = Color::indexed((n - 100 + 8) as u8),
                    n => self.unhandled(format_args!("SGR {n}")),
                }
                idx += 1;
            }
        } else {
            let mut groups = params.groups();
            while let Some(group) = groups.next() {
                match group[0] {
                    0 => {
                        pen = Cell { extended: plain, ..Cell::BLANK };
                        if !underline_color.is_default() {
                            underline_color = Color::DEFAULT;
                            extended_changed = true;
                        }
                    }
                    1 => pen.flags.insert(Flags::BOLD),
                    2 => pen.flags.insert(Flags::DIM),
                    3 => pen.flags.insert(Flags::ITALIC),
                    4 => {
                        if group.len() <= 2 {
                            match group.get(1).copied().unwrap_or(1) {
                                0 => pen.flags.remove(Flags::ANY_UNDERLINE),
                                1 => {
                                    pen.flags.remove(Flags::ANY_UNDERLINE);
                                    pen.flags.insert(Flags::UNDERLINE);
                                }
                                2 => {
                                    pen.flags.remove(Flags::ANY_UNDERLINE);
                                    pen.flags.insert(Flags::DOUBLE_UNDERLINE);
                                }
                                3 => {
                                    pen.flags.remove(Flags::ANY_UNDERLINE);
                                    pen.flags.insert(Flags::CURLY_UNDERLINE);
                                }
                                4 => {
                                    pen.flags.remove(Flags::ANY_UNDERLINE);
                                    pen.flags.insert(Flags::DOTTED_UNDERLINE);
                                }
                                5 => {
                                    pen.flags.remove(Flags::ANY_UNDERLINE);
                                    pen.flags.insert(Flags::DASHED_UNDERLINE);
                                }
                                _ => {}
                            }
                        }
                    }
                    5 | 6 => pen.flags.insert(Flags::BLINK),
                    7 => pen.flags.insert(Flags::INVERSE),
                    8 => pen.flags.insert(Flags::HIDDEN),
                    9 => pen.flags.insert(Flags::STRIKETHROUGH),
                    21 => {
                        pen.flags.remove(Flags::ANY_UNDERLINE);
                        pen.flags.insert(Flags::DOUBLE_UNDERLINE);
                    }
                    22 => pen.flags.remove(Flags::BOLD | Flags::DIM),
                    23 => pen.flags.remove(Flags::ITALIC),
                    24 => pen.flags.remove(Flags::ANY_UNDERLINE),
                    25 => pen.flags.remove(Flags::BLINK),
                    27 => pen.flags.remove(Flags::INVERSE),
                    28 => pen.flags.remove(Flags::HIDDEN),
                    29 => pen.flags.remove(Flags::STRIKETHROUGH),
                    n @ 30..=37 => pen.fg = Color::indexed((n - 30) as u8),
                    38 | 48 | 58 => {
                        if let Some(color) = extended_color(group, &mut groups) {
                            match group[0] {
                                38 => pen.fg = color,
                                48 => pen.bg = color,
                                _ => {
                                    underline_color = color;
                                    extended_changed = true;
                                }
                            }
                        }
                    }
                    39 => pen.fg = Color::DEFAULT,
                    n @ 40..=47 => pen.bg = Color::indexed((n - 40) as u8),
                    49 => pen.bg = Color::DEFAULT,
                    53 => pen.flags.insert(Flags::OVERLINE),
                    55 => pen.flags.remove(Flags::OVERLINE),
                    59 => {
                        if !underline_color.is_default() {
                            underline_color = Color::DEFAULT;
                            extended_changed = true;
                        }
                    }
                    n @ 90..=97 => pen.fg = Color::indexed((n - 90 + 8) as u8),
                    n @ 100..=107 => pen.bg = Color::indexed((n - 100 + 8) as u8),
                    n => self.unhandled(format_args!("SGR {n}")),
                }
            }
        }
        self.cursor.pen = pen;
        if extended_changed {
            self.cursor.underline_color = underline_color;
            if underline_color.is_default() {
                self.cursor.pen.extended = plain;
            } else {
                self.update_pen_extended();
            }
        }
    }

    /// Transactional single-pass SGR fast path for `ESC [ <params> m`.
    /// `rest` starts immediately after `ESC [`. Mutates only locals until the
    /// final `'m'` is reached; returns `None` with zero side effects on any
    /// non-SGR, truncated, or uncommon form so `fast_csi_general` handles it identically.
    #[inline(always)]
    fn apply_sgr_raw(&mut self, rest: &[u8]) -> Option<usize> {
        let &first = rest.first()?;
        let plain = self.cursor.link_extended;
        if first == b'm' {
            self.cursor.pen = Cell { extended: plain, ..Cell::BLANK };
            self.cursor.underline_color = Color::DEFAULT;
            self.stats.csi += 1;
            self.last_cluster = None;
            self.last_was_zwj = false;
            self.last_was_virama = false;
            self.last_char = None;
            if !self.last_grapheme_extra.is_empty() {
                self.last_grapheme_extra.clear();
            }
            return Some(1);
        }
        if first == b'0' && rest.get(1) == Some(&b'm') {
            self.cursor.pen = Cell { extended: plain, ..Cell::BLANK };
            self.cursor.underline_color = Color::DEFAULT;
            self.stats.csi += 1;
            self.last_cluster = None;
            self.last_was_zwj = false;
            self.last_was_virama = false;
            self.last_char = None;
            if !self.last_grapheme_extra.is_empty() {
                self.last_grapheme_extra.clear();
            }
            return Some(2);
        }
        if !matches!(first, b'0'..=b'9' | b';' | b':') {
            return None;
        }

        let mut pen = self.cursor.pen;
        let mut underline_color = self.cursor.underline_color;
        let mut extended_changed = false;
        let mut unhandled_count = 0u64;
        let mut param_count = 0usize;
        let mut pos = 0usize;
        let len = rest.len();

        loop {
            let (code, sep) = parse_sgr_num(rest, &mut pos);
            param_count += 1;
            if param_count > crate::parser::MAX_PARAMS {
                return None;
            }
            if sep == b':' {
                if code != 4 || pos >= len || !rest[pos].is_ascii_digit() {
                    return None;
                }
                let (style, next_sep) = parse_sgr_num(rest, &mut pos);
                param_count += 1;
                if param_count > crate::parser::MAX_PARAMS || (next_sep != b';' && next_sep != b'm') {
                    return None;
                }
                match style {
                    0 => pen.flags.remove(Flags::ANY_UNDERLINE),
                    1 => {
                        pen.flags.remove(Flags::ANY_UNDERLINE);
                        pen.flags.insert(Flags::UNDERLINE);
                    }
                    2 => {
                        pen.flags.remove(Flags::ANY_UNDERLINE);
                        pen.flags.insert(Flags::DOUBLE_UNDERLINE);
                    }
                    3 => {
                        pen.flags.remove(Flags::ANY_UNDERLINE);
                        pen.flags.insert(Flags::CURLY_UNDERLINE);
                    }
                    4 => {
                        pen.flags.remove(Flags::ANY_UNDERLINE);
                        pen.flags.insert(Flags::DOTTED_UNDERLINE);
                    }
                    5 => {
                        pen.flags.remove(Flags::ANY_UNDERLINE);
                        pen.flags.insert(Flags::DASHED_UNDERLINE);
                    }
                    _ => {}
                }
                if next_sep == b'm' {
                    break;
                }
                // Trailing `;m` falls back to general SGR so trailing 0 param is handled identically.
                if pos >= len || rest[pos] == b'm' {
                    return None;
                }
                continue;
            }
            if sep != b';' && sep != b'm' {
                return None;
            }
            let mut end_sep = sep;
            match code {
                0 => {
                    pen = Cell { extended: plain, ..Cell::BLANK };
                    if !underline_color.is_default() {
                        underline_color = Color::DEFAULT;
                        extended_changed = true;
                    }
                }
                1 => pen.flags.insert(Flags::BOLD),
                2 => pen.flags.insert(Flags::DIM),
                3 => pen.flags.insert(Flags::ITALIC),
                4 => {
                    pen.flags.remove(Flags::ANY_UNDERLINE);
                    pen.flags.insert(Flags::UNDERLINE);
                }
                5 | 6 => pen.flags.insert(Flags::BLINK),
                7 => pen.flags.insert(Flags::INVERSE),
                8 => pen.flags.insert(Flags::HIDDEN),
                9 => pen.flags.insert(Flags::STRIKETHROUGH),
                21 => {
                    pen.flags.remove(Flags::ANY_UNDERLINE);
                    pen.flags.insert(Flags::DOUBLE_UNDERLINE);
                }
                22 => pen.flags.remove(Flags::BOLD | Flags::DIM),
                23 => pen.flags.remove(Flags::ITALIC),
                24 => pen.flags.remove(Flags::ANY_UNDERLINE),
                25 => pen.flags.remove(Flags::BLINK),
                27 => pen.flags.remove(Flags::INVERSE),
                28 => pen.flags.remove(Flags::HIDDEN),
                29 => pen.flags.remove(Flags::STRIKETHROUGH),
                n @ 30..=37 => pen.fg = Color::indexed((n - 30) as u8),
                code @ (38 | 48 | 58) => {
                    if end_sep == b';' {
                        if pos >= len || rest[pos] == b'm' {
                            return None;
                        }
                        let (mode, mode_sep) = parse_sgr_num(rest, &mut pos);
                        param_count += 1;
                        if param_count > crate::parser::MAX_PARAMS || (mode_sep != b';' && mode_sep != b'm') {
                            return None;
                        }
                        end_sep = mode_sep;
                        let color = match mode {
                            5 if end_sep == b';' => {
                                if pos >= len || rest[pos] == b'm' {
                                    return None;
                                }
                                let (c, c_sep) = parse_sgr_num(rest, &mut pos);
                                param_count += 1;
                                if param_count > crate::parser::MAX_PARAMS || (c_sep != b';' && c_sep != b'm') {
                                    return None;
                                }
                                end_sep = c_sep;
                                Some(Color::indexed(c.min(255) as u8))
                            }
                            2 if end_sep == b';' => {
                                let mut rgb = [0u16; 3];
                                let mut got = 0usize;
                                while got < 3 && end_sep == b';' {
                                    if pos >= len || rest[pos] == b'm' {
                                        return None;
                                    }
                                    let (v, v_sep) = parse_sgr_num(rest, &mut pos);
                                    param_count += 1;
                                    if param_count > crate::parser::MAX_PARAMS || (v_sep != b';' && v_sep != b'm') {
                                        return None;
                                    }
                                    rgb[got] = v;
                                    got += 1;
                                    end_sep = v_sep;
                                }
                                if got == 3 {
                                    Some(Color::rgb(
                                        rgb[0].min(255) as u8,
                                        rgb[1].min(255) as u8,
                                        rgb[2].min(255) as u8,
                                    ))
                                } else {
                                    None
                                }
                            }
                            _ => None,
                        };
                        if let Some(color) = color {
                            match code {
                                38 => pen.fg = color,
                                48 => pen.bg = color,
                                _ => {
                                    underline_color = color;
                                    extended_changed = true;
                                }
                            }
                        }
                    }
                }
                39 => pen.fg = Color::DEFAULT,
                n @ 40..=47 => pen.bg = Color::indexed((n - 40) as u8),
                49 => pen.bg = Color::DEFAULT,
                53 => pen.flags.insert(Flags::OVERLINE),
                55 => pen.flags.remove(Flags::OVERLINE),
                59 => {
                    if !underline_color.is_default() {
                        underline_color = Color::DEFAULT;
                        extended_changed = true;
                    }
                }
                n @ 90..=97 => pen.fg = Color::indexed((n - 90 + 8) as u8),
                n @ 100..=107 => pen.bg = Color::indexed((n - 100 + 8) as u8),
                _ => {
                    if self.inspecting {
                        return None;
                    }
                    unhandled_count += 1;
                }
            }
            if end_sep == b'm' {
                break;
            }
            if pos >= len || rest[pos] == b'm' {
                return None;
            }
        }

        self.cursor.pen = pen;
        if extended_changed {
            self.cursor.underline_color = underline_color;
            if underline_color.is_default() {
                self.cursor.pen.extended = plain;
            } else {
                self.update_pen_extended();
            }
        }
        self.stats.csi += 1;
        self.stats.unhandled += unhandled_count;
        self.last_cluster = None;
        self.last_was_zwj = false;
        self.last_was_virama = false;
        self.last_char = None;
        if !self.last_grapheme_extra.is_empty() {
            self.last_grapheme_extra.clear();
        }
        Some(pos)
    }

    /// Recomputes the pen's extended attributes index after its link or underline color changed.
    fn update_pen_extended(&mut self) {
        let cursor = &mut self.cursor;
        cursor.link_extended = self.extended.intern(Extended { link: cursor.link, ..Extended::DEFAULT });
        cursor.pen.extended = if cursor.underline_color.is_default() {
            cursor.link_extended
        } else {
            self.extended.intern(Extended { underline_color: cursor.underline_color, link: cursor.link, size: None })
        };
    }

    fn respond(&mut self, bytes: &[u8]) {
        self.responses.extend_from_slice(bytes);
    }

    /// Emits `CSI ? 997 ; {1|2} n` when mode 2031 is active and luminance flipped.
    fn maybe_report_theme_change(&mut self, was_dark: bool) {
        if self.modes.contains(Modes::COLOR_SCHEME_UPDATES) && self.is_dark() != was_dark {
            let scheme = if self.is_dark() { 1 } else { 2 };
            self.respond(format!("\x1b[?997;{scheme}n").as_bytes());
        }
    }

    /// Sets the current working directory from an `OSC 7` URI or `OSC 9;9` path.
    fn set_cwd_uri(&mut self, raw: &[u8]) {
        let uri = String::from_utf8_lossy(raw);
        if uri.is_empty() {
            self.cwd = None;
            self.cwd_host = None;
        } else if let Some(rest) = uri.strip_prefix("file://") {
            if let Some(i) = rest.find('/') {
                let host = &rest[..i];
                self.cwd_host = (!host.is_empty()).then(|| host.to_owned());
                self.cwd = Some(rest[i..].to_owned());
            } else {
                self.cwd = None;
                self.cwd_host = None;
            }
        } else if uri.starts_with('/') {
            self.cwd_host = None;
            self.cwd = Some(uri.into_owned());
        }
    }

    /// Handles `OSC 22` pointer shape commands: bare `<name>`, `""`, `=name`,
    /// `>name` (push), `<` (pop), and `?name,...` (query).
    fn pointer_shape_osc(&mut self, raw: &[u8], terminator: &str) {
        let Ok(spec) = std::str::from_utf8(raw) else { return };
        if let Some(query) = spec.strip_prefix('?') {
            let results: Vec<&str> =
                query.split(',').map(|name| if is_known_pointer_shape(name) { "1" } else { "0" }).collect();
            self.respond(format!("\x1b]22;{}{terminator}", results.join(",")).as_bytes());
            return;
        }
        if spec == "<" {
            let popped = self.pointer_stack.pop().unwrap_or_default();
            self.pointer_shape_set = !popped.is_empty();
            self.events.push(TermEvent::PointerShape(popped));
            return;
        }
        if let Some(pushed) = spec.strip_prefix('>') {
            if pushed.len() <= 64 {
                if self.pointer_stack.len() < 32 {
                    let prev = self.pointer_stack.last().cloned().unwrap_or_default();
                    self.pointer_stack.push(prev);
                }
                self.pointer_shape_set = !pushed.is_empty();
                self.events.push(TermEvent::PointerShape(pushed.to_owned()));
            }
            return;
        }
        let name = spec.strip_prefix('=').unwrap_or(spec);
        if name.len() <= 64 {
            self.pointer_shape_set = !name.is_empty();
            self.events.push(TermEvent::PointerShape(name.to_owned()));
        }
    }

    /// Handles `OSC 7501` program status (tmux 3.9+ `programstatus`).
    fn program_status_osc(&mut self, body: &[u8]) {
        if body == b"?" {
            self.respond(b"\x1b]7501;?\x1b\\");
            return;
        }
        let mut state = None;
        let mut kind = None;
        let mut app = None;
        let mut msg = None;
        for part in body.split(|&b| b == b':') {
            let Some(eq) = memchr::memchr(b'=', part) else { continue };
            let key = &part[..eq];
            let val = &part[eq + 1..];
            match key {
                b"state" => {
                    state = match val {
                        b"clear" => Some(ProgramState::Clear),
                        b"idle" => Some(ProgramState::Idle),
                        b"working" => Some(ProgramState::Working),
                        b"done" => Some(ProgramState::Done),
                        b"blocked" => Some(ProgramState::Blocked),
                        b"error" => Some(ProgramState::Error),
                        _ => None,
                    };
                }
                b"kind" => {
                    if !val.is_empty() && val.len() <= 64 {
                        kind = Some(String::from_utf8_lossy(val).into_owned());
                    }
                }
                b"app" => {
                    if !val.is_empty() && val.len() <= 128 {
                        app = Some(String::from_utf8_lossy(val).into_owned());
                    }
                }
                b"msg" => {
                    if !val.is_empty()
                        && let Ok(decoded) = graphics::BASE64.decode(val)
                    {
                        let text: String = String::from_utf8_lossy(&decoded)
                            .chars()
                            .filter(|c| !c.is_control())
                            .take(MAX_NOTIFICATION_TEXT)
                            .collect();
                        if !text.is_empty() {
                            msg = Some(text);
                        }
                    }
                }
                _ => {}
            }
        }
        if let Some(state) = state {
            self.events.push(TermEvent::ProgramStatus(ProgramStatus { state, kind, app, msg }));
        }
    }
}

/// Parses `38;5;n`, `38;2;r;g;b` and their colon forms. Always advances `rest`
/// past the discriminator and arguments in semicolon form so truncated sequences
/// never bleed into subsequent SGR attributes.
fn extended_color(group: &[u16], rest: &mut Groups<'_>) -> Option<Color> {
    if group.len() > 1 {
        return match group[1] {
            5 => {
                let &n = group.get(2)?;
                Some(if n > 255 { Color::DEFAULT } else { Color::indexed(n as u8) })
            }
            2 => {
                let values = &group[2..];
                let rgb = match values.len() {
                    3 => values,
                    // Trailing colon `38:2:r:g:b:` leaves `[r, g, b, 0]` when `r != 0`;
                    // `38:2::r:g:b` has empty colorspace `0` at index 0.
                    4 if values[0] != 0 && values[3] == 0 => &values[0..3],
                    n if n >= 4 => &values[1..4],
                    _ => return None,
                };
                if rgb[0] > 255 || rgb[1] > 255 || rgb[2] > 255 {
                    return None;
                }
                Some(Color::rgb(rgb[0] as u8, rgb[1] as u8, rgb[2] as u8))
            }
            _ => None,
        };
    }
    let kind = rest.next()?[0];
    match kind {
        5 => {
            let n = rest.next()?[0];
            Some(if n > 255 { Color::DEFAULT } else { Color::indexed(n as u8) })
        }
        2 => {
            let r = rest.next()?[0];
            let g = rest.next()?[0];
            let b = rest.next()?[0];
            if r > 255 || g > 255 || b > 255 {
                return None;
            }
            Some(Color::rgb(r as u8, g as u8, b as u8))
        }
        _ => None,
    }
}

fn is_known_pointer_shape(name: &str) -> bool {
    matches!(
        name,
        "" | "default"
            | "left_ptr"
            | "arrow"
            | "text"
            | "xterm"
            | "ibeam"
            | "pointer"
            | "hand"
            | "hand1"
            | "hand2"
            | "grab"
            | "grabbing"
            | "crosshair"
            | "cross"
            | "tcross"
            | "move"
            | "fleur"
            | "all-scroll"
            | "wait"
            | "watch"
            | "progress"
            | "help"
            | "question_arrow"
            | "not-allowed"
            | "no-drop"
            | "cell"
            | "plus"
            | "vertical-text"
            | "alias"
            | "copy"
            | "context-menu"
            | "col-resize"
            | "ew-resize"
            | "sb_h_double_arrow"
            | "row-resize"
            | "ns-resize"
            | "sb_v_double_arrow"
            | "n-resize"
            | "s-resize"
            | "e-resize"
            | "w-resize"
            | "ne-resize"
            | "nw-resize"
            | "se-resize"
            | "sw-resize"
            | "nesw-resize"
            | "nwse-resize"
            | "zoom-in"
            | "zoom-out"
            | "none"
    )
}

fn default_tabs(cols: usize) -> Vec<bool> {
    (0..cols).map(|c| c % 8 == 0).collect()
}

/// Parses one SGR decimal parameter starting at `*pos`, advancing past its
/// trailing `;` or `:` separator and returning `(value, separator_byte_or_0)`.
#[inline(always)]
fn parse_sgr_num(raw: &[u8], pos: &mut usize) -> (u16, u8) {
    let mut val: u32 = 0;
    let mut i = *pos;
    let len = raw.len();
    while i < len {
        let b = raw[i];
        if b.is_ascii_digit() {
            val = (val * 10 + u32::from(b - b'0')).min(u32::from(u16::MAX));
            i += 1;
        } else {
            *pos = i + 1;
            return (val as u16, b);
        }
    }
    *pos = i;
    (val as u16, 0)
}

/// Writes one cell per byte: a copy of `pen` holding that ASCII character.
#[inline]
fn fill_ascii(cells: &mut [Cell], bytes: &[u8], pen: Cell) {
    debug_assert_eq!(cells.len(), bytes.len());
    #[cfg(all(target_arch = "x86_64", not(miri), not(kani)))]
    {
        if bytes.len() >= 16 && std::arch::is_x86_feature_detected!("avx2") {
            // SAFETY: AVX2 verified at runtime, `cells.len() == bytes.len()`.
            unsafe { fill_ascii_avx2(cells, bytes, pen) };
            return;
        }
        // SAFETY: SSE2 is part of the x86_64 baseline.
        unsafe { fill_ascii_sse2(cells, bytes, pen) };
    }
    #[cfg(not(all(target_arch = "x86_64", not(miri), not(kani))))]
    {
        fill_ascii_scalar(cells, bytes, pen);
    }
}

#[cfg(not(all(target_arch = "x86_64", not(miri), not(kani))))]
#[inline]
fn fill_ascii_scalar(cells: &mut [Cell], bytes: &[u8], pen: Cell) {
    #[cfg(target_endian = "little")]
    {
        // SAFETY: `Cell` is `repr(C)`, 16 bytes without padding, and starts with
        // `ch`, so as a little endian `u128` the character is in the low 32 bits.
        let template = unsafe { std::mem::transmute::<Cell, u128>(Cell { ch: '\0', ..pen }) };
        for (cell, &b) in cells.iter_mut().zip(bytes) {
            // SAFETY: the same layout, with an ASCII byte as the character.
            *cell = unsafe { std::mem::transmute::<u128, Cell>(template | u128::from(b)) };
        }
    }
    #[cfg(not(target_endian = "little"))]
    for (cell, &b) in cells.iter_mut().zip(bytes) {
        *cell = Cell { ch: b as char, ..pen };
    }
}

#[cfg(all(target_arch = "x86_64", not(miri), not(kani)))]
#[target_feature(enable = "avx2")]
unsafe fn fill_ascii_avx2(cells: &mut [Cell], bytes: &[u8], pen: Cell) {
    use std::arch::x86_64::{
        __m128i, __m256i, _mm_loadu_si128, _mm256_broadcastsi128_si256, _mm256_loadu_si256, _mm256_or_si256,
        _mm256_shuffle_epi8, _mm256_storeu_si256,
    };

    #[repr(align(32))]
    struct Masks([[i8; 32]; 8]);
    const MASKS: Masks = Masks([
        [
            0, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, 1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1,
            -1, -1, -1, -1, -1,
        ],
        [
            2, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, 3, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1,
            -1, -1, -1, -1, -1,
        ],
        [
            4, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, 5, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1,
            -1, -1, -1, -1, -1,
        ],
        [
            6, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, 7, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1,
            -1, -1, -1, -1, -1,
        ],
        [
            8, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, 9, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1,
            -1, -1, -1, -1, -1,
        ],
        [
            10, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, 11, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1,
            -1, -1, -1, -1, -1,
        ],
        [
            12, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, 13, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1,
            -1, -1, -1, -1, -1,
        ],
        [
            14, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, 15, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1,
            -1, -1, -1, -1, -1,
        ],
    ]);

    let tpl = Cell { ch: '\0', ..pen };
    // SAFETY: `tpl` is 16 bytes, `MASKS` rows are 32 bytes, all indices stay in bounds.
    unsafe {
        let tpl128 = _mm_loadu_si128((&tpl as *const Cell).cast::<__m128i>());
        let tpl256 = _mm256_broadcastsi128_si256(tpl128);
        let m0 = _mm256_loadu_si256(MASKS.0[0].as_ptr().cast::<__m256i>());
        let m1 = _mm256_loadu_si256(MASKS.0[1].as_ptr().cast::<__m256i>());
        let m2 = _mm256_loadu_si256(MASKS.0[2].as_ptr().cast::<__m256i>());
        let m3 = _mm256_loadu_si256(MASKS.0[3].as_ptr().cast::<__m256i>());
        let m4 = _mm256_loadu_si256(MASKS.0[4].as_ptr().cast::<__m256i>());
        let m5 = _mm256_loadu_si256(MASKS.0[5].as_ptr().cast::<__m256i>());
        let m6 = _mm256_loadu_si256(MASKS.0[6].as_ptr().cast::<__m256i>());
        let m7 = _mm256_loadu_si256(MASKS.0[7].as_ptr().cast::<__m256i>());

        let len = bytes.len();
        let src = bytes.as_ptr();
        let dst = cells.as_mut_ptr();
        let mut i = 0;
        while i + 16 <= len {
            let chunk = _mm_loadu_si128(src.add(i).cast::<__m128i>());
            let dup = _mm256_broadcastsi128_si256(chunk);
            _mm256_storeu_si256(dst.add(i).cast(), _mm256_or_si256(tpl256, _mm256_shuffle_epi8(dup, m0)));
            _mm256_storeu_si256(dst.add(i + 2).cast(), _mm256_or_si256(tpl256, _mm256_shuffle_epi8(dup, m1)));
            _mm256_storeu_si256(dst.add(i + 4).cast(), _mm256_or_si256(tpl256, _mm256_shuffle_epi8(dup, m2)));
            _mm256_storeu_si256(dst.add(i + 6).cast(), _mm256_or_si256(tpl256, _mm256_shuffle_epi8(dup, m3)));
            _mm256_storeu_si256(dst.add(i + 8).cast(), _mm256_or_si256(tpl256, _mm256_shuffle_epi8(dup, m4)));
            _mm256_storeu_si256(dst.add(i + 10).cast(), _mm256_or_si256(tpl256, _mm256_shuffle_epi8(dup, m5)));
            _mm256_storeu_si256(dst.add(i + 12).cast(), _mm256_or_si256(tpl256, _mm256_shuffle_epi8(dup, m6)));
            _mm256_storeu_si256(dst.add(i + 14).cast(), _mm256_or_si256(tpl256, _mm256_shuffle_epi8(dup, m7)));
            i += 16;
        }
        if i < len {
            fill_ascii_sse2(&mut cells[i..], &bytes[i..], pen);
        }
    }
}

#[cfg(all(target_arch = "x86_64", not(miri), not(kani)))]
#[inline]
unsafe fn fill_ascii_sse2(cells: &mut [Cell], bytes: &[u8], pen: Cell) {
    use std::arch::x86_64::{__m128i, _mm_cvtsi32_si128, _mm_loadu_si128, _mm_or_si128, _mm_storeu_si128};
    let tpl = Cell { ch: '\0', ..pen };
    // SAFETY: SSE2 baseline, `cells.len() == bytes.len()`, ASCII bytes are valid `char`s.
    unsafe {
        let tpl128 = _mm_loadu_si128((&tpl as *const Cell).cast::<__m128i>());
        let dst = cells.as_mut_ptr();
        for (i, &b) in bytes.iter().enumerate() {
            let v = _mm_or_si128(tpl128, _mm_cvtsi32_si128(i32::from(b)));
            _mm_storeu_si128(dst.add(i).cast(), v);
        }
    }
}

/// Clears the other half of wide characters cut by writing `width` cells at `col`.
#[inline]
fn repair_wide(line: &mut crate::grid::Row, col: usize, width: usize) {
    let cols = line.cells.len();
    if col > 0 && line.cells[col].flags.contains(Flags::WIDE_SPACER) && line.cells[col - 1].flags.contains(Flags::WIDE)
    {
        let cell = &mut line.cells[col - 1];
        cell.ch = '\0';
        cell.flags.remove(Flags::CONTENT_MASK);
    }
    let end = col + width - 1;
    if end + 1 < cols && line.cells[end].flags.contains(Flags::WIDE) {
        let cell = &mut line.cells[end + 1];
        cell.ch = '\0';
        cell.flags.remove(Flags::CONTENT_MASK);
    }
}

/// Display width with fast paths for the most common ranges.
#[inline(always)]
fn char_width(c: char, ambiguous_width: u8) -> Option<usize> {
    match u32::from(c) {
        0x20..=0x7e => Some(1),
        // Soft hyphen, Hangul Filler (tmux screen-write.c:3325), and Emoji Tag characters.
        0x00ad | 0x3164 | 0xe0020..=0xe007f => Some(0),
        // Latin-1/Extended, Box Drawing, Block Elements, Braille (all width 1 when ambiguous=1).
        0xa0..=0x2ff | 0x2500..=0x259f | 0x2800..=0x28ff if ambiguous_width == 1 => Some(1),
        0x4e00..=0x9fff => Some(2),
        _ if ambiguous_width == 2 => c.width_cjk(),
        _ => c.width(),
    }
}

fn is_regional_indicator(c: char) -> bool {
    ('\u{1F1E6}'..='\u{1F1FF}').contains(&c)
}

fn is_skin_tone_modifier(c: char) -> bool {
    ('\u{1F3FB}'..='\u{1F3FF}').contains(&c)
}

fn is_emoji_modifier_base(c: char) -> bool {
    matches!(
        u32::from(c),
        0x261D | 0x26F9 | 0x270A..=0x270D | 0x1F385 | 0x1F3C2..=0x1F3C4 | 0x1F3C7
            | 0x1F3CA..=0x1F3CC | 0x1F442..=0x1F443 | 0x1F446..=0x1F450 | 0x1F466..=0x1F478
            | 0x1F47C | 0x1F481..=0x1F483 | 0x1F485..=0x1F487 | 0x1F48F | 0x1F491 | 0x1F4AA
            | 0x1F574..=0x1F575 | 0x1F57A | 0x1F590 | 0x1F595..=0x1F596 | 0x1F645..=0x1F647
            | 0x1F64B..=0x1F64F | 0x1F6A3 | 0x1F6B4..=0x1F6B6 | 0x1F6C0 | 0x1F6CC
            | 0x1F90C | 0x1F90F | 0x1F918..=0x1F91F | 0x1F926 | 0x1F930..=0x1F939
            | 0x1F93C..=0x1F93E | 0x1F977 | 0x1F9B5..=0x1F9B6 | 0x1F9B8..=0x1F9B9
            | 0x1F9BB | 0x1F9CD..=0x1F9CF | 0x1F9D1..=0x1F9DD | 0x1FAC3..=0x1FAC5
            | 0x1FAF0..=0x1FAF8
    )
}

fn is_vs16_emoji_base(c: char) -> bool {
    matches!(
        u32::from(c),
        0x0023 | 0x002A | 0x0030..=0x0039 | 0x00A9 | 0x00AE | 0x203C..=0x3299 | 0x1F000..=0x1FAFF
    )
}

fn is_hangul_jamo_base(c: char) -> bool {
    matches!(u32::from(c), 0x1100..=0x115F | 0xA960..=0xA97C)
}

fn is_hangul_jamo_extend(c: char) -> bool {
    matches!(u32::from(c), 0x1160..=0x11FF | 0xD7B0..=0xD7C6 | 0xD7CB..=0xD7FB)
}

fn is_indic_virama(c: char) -> bool {
    matches!(u32::from(c), 0x094D | 0x09CD | 0x0A4D | 0x0ACD | 0x0B4D | 0x0BCD | 0x0C4D | 0x0CCD | 0x0D4D | 0x0DCA)
}

fn is_indic_consonant(c: char) -> bool {
    matches!(
        u32::from(c),
        0x0915..=0x0939 | 0x0995..=0x09B9 | 0x0A15..=0x0A39 | 0x0A95..=0x0AB9
            | 0x0B15..=0x0B39 | 0x0B95..=0x0BB9 | 0x0C15..=0x0C39 | 0x0C95..=0x0CB9
            | 0x0D15..=0x0D3A | 0x0D9A..=0x0DC6
    )
}

/// Two-level deduplicated 2-bit width + cluster-safety lookup table for all
/// BMP codepoints (`0x0000..=0xFFFF`). Fits in ~3.5 KiB of L1D cache.
///
/// Encoding per codepoint:
/// - `0`: slow path (control, width 0, surrogate, Hangul Jamo extend, Indic virama)
/// - `1`: always width 1 and cluster-safe
/// - `2`: always width 2 and cluster-safe
/// - `3`: ambiguous (`1` when `ambiguous_width == 1`, `2` when `2`) and cluster-safe
#[cfg(not(kani))]
struct BmpWidthTable {
    stage1: [u8; 256],
    stage2: Vec<[u8; 64]>,
}

#[cfg(not(kani))]
impl BmpWidthTable {
    fn build() -> Self {
        let mut stage1 = [0u8; 256];
        let mut stage2: Vec<[u8; 64]> = Vec::new();
        for hi in 0..256u32 {
            let mut page = [0u8; 64];
            for lo in 0..256u32 {
                let cp = (hi << 8) | lo;
                let cls: u8 = match char::from_u32(cp) {
                    Some(c) if !is_hangul_jamo_extend(c) && !is_indic_virama(c) => {
                        match (char_width(c, 1), char_width(c, 2)) {
                            (Some(1), Some(1)) => 1,
                            (Some(2), Some(2)) => 2,
                            (Some(1), Some(2)) => 3,
                            _ => 0,
                        }
                    }
                    _ => 0,
                };
                page[(lo >> 2) as usize] |= cls << ((lo & 3) * 2);
            }
            if let Some(idx) = stage2.iter().position(|p| *p == page) {
                stage1[hi as usize] = idx as u8;
            } else {
                stage1[hi as usize] = stage2.len() as u8;
                stage2.push(page);
            }
        }
        Self { stage1, stage2 }
    }

    #[inline(always)]
    fn class(&self, cp: u32) -> u8 {
        debug_assert!(cp < 0x1_0000);
        let page = self.stage1[(cp >> 8) as usize] as usize;
        let lo = (cp & 0xff) as usize;
        // SAFETY: `stage1` stores valid indices into `stage2`; `lo >> 2 < 64`.
        unsafe { (*self.stage2.get_unchecked(page).get_unchecked(lo >> 2) >> ((lo & 3) * 2)) & 3 }
    }
}

#[cfg(not(kani))]
static BMP_WIDTH: std::sync::LazyLock<BmpWidthTable> = std::sync::LazyLock::new(BmpWidthTable::build);

#[inline(always)]
fn bmp_fast_width(cp: u32, amb: u8) -> usize {
    #[cfg(not(kani))]
    {
        let cls = BMP_WIDTH.class(cp);
        if cls == 3 { usize::from(amb) } else { usize::from(cls) }
    }
    #[cfg(kani)]
    {
        let Some(c) = char::from_u32(cp) else { return 0 };
        if is_hangul_jamo_extend(c) || is_indic_virama(c) {
            return 0;
        }
        char_width(c, amb).unwrap_or(0)
    }
}

impl Perform for Terminal {
    #[inline]
    fn begin_advance(&mut self) {
        self.defer_clear = true;
    }

    #[inline]
    fn finish_advance(&mut self) {
        self.flush_pending_clear();
        self.defer_clear = false;
    }

    fn print(&mut self, c: char) {
        self.flush_pending_clear();
        self.stats.printed += 1;
        let c = self.translate(c);
        let Some(width) = char_width(c, self.ambiguous_width) else { return };
        if width == 0 || self.joins_cluster(c) {
            self.append_to_cluster(c);
            return;
        }
        self.last_char = Some(c);
        if !self.last_grapheme_extra.is_empty() {
            self.last_grapheme_extra.clear();
        }
        self.last_was_virama = false;
        self.write_char(c, width);
    }

    fn print_ascii(&mut self, bytes: &[u8]) {
        if self.single_shift.is_some()
            || self.charsets[self.active_charset] != Charset::Ascii
            || self.modes.contains(Modes::INSERT)
            || self.has_h_margins()
        {
            self.flush_pending_clear();
            for &b in bytes {
                self.print(b as char);
            }
            return;
        }
        let cols = self.cols();
        let rows = self.rows();
        let autowrap = self.modes.contains(Modes::AUTOWRAP);
        let mut rest = bytes;
        while !rest.is_empty() {
            if self.cursor.pending_wrap && autowrap {
                self.wrap();
            }
            let (row, col) = (self.cursor.row, self.cursor.col);
            let pending_active = self.pending_clear_start < self.pending_clear_end;
            let pending_match =
                pending_active && !self.cursor.pending_wrap && row + 1 == rows && col == self.pending_clear_start;
            if pending_active && !pending_match {
                self.flush_pending_clear();
            }
            let chunk = if self.cursor.pending_wrap {
                // No auto-wrap: everything lands on the last column, the last byte wins.
                let last = &rest[rest.len() - 1..];
                rest = &[];
                last
            } else {
                let n = (cols - col).min(rest.len());
                let (head, tail) = rest.split_at(n);
                rest = tail;
                head
            };
            let n = chunk.len();
            let end = col + n;
            if self.multicell {
                self.flush_pending_clear();
                self.clear_multicells(row, col, n);
            }
            if !self.graphics.placements().is_empty() {
                self.erase_images_slow(row..row + 1, col..end);
            }
            let pen = self.cursor.pen;
            let line = self.grids[self.active].row_mut(row);
            if line.line_size != LineSize::Single {
                self.flush_pending_clear();
                for &b in chunk.iter().chain(rest.iter()) {
                    self.print(char::from(b));
                }
                return;
            }
            let prev_occ = line.occupied();
            if !pending_match && col < prev_occ {
                repair_wide(line, col, n);
            }
            line.touch(col, end);
            fill_ascii(&mut line.cells[col..end], chunk, pen);
            if pending_match {
                self.pending_clear_start = end.min(self.pending_clear_end);
            }
            self.stats.printed += n as u64;
            self.last_cluster = Some((row, col + n - 1));
            if end >= cols {
                self.cursor.col = cols - 1;
                self.cursor.pending_wrap = true;
            } else {
                self.cursor.col = end;
            }
        }
        self.last_char = bytes.last().map(|&b| char::from(b));
        if !self.last_grapheme_extra.is_empty() {
            self.last_grapheme_extra.clear();
        }
        self.last_was_zwj = false;
        self.last_was_virama = false;
    }

    fn print_utf8(&mut self, bytes: &[u8]) -> usize {
        if self.single_shift.is_some()
            || self.charsets[self.active_charset] != Charset::Ascii
            || self.modes.contains(Modes::INSERT)
            || self.has_h_margins()
            || !self.modes.contains(Modes::AUTOWRAP)
            || self.cursor.pending_wrap
            || (self.last_was_zwj && self.last_cluster.is_some())
            || (self.last_was_virama && self.last_cluster.is_some())
            || self.multicell
        {
            return 0;
        }
        let cols = self.cols();
        let rows = self.rows();
        let (row, start) = (self.cursor.row, self.cursor.col);
        let pending_active = self.pending_clear_start < self.pending_clear_end;
        let pending_match = pending_active && row + 1 == rows && start == self.pending_clear_start;
        if pending_active && !pending_match {
            self.flush_pending_clear();
        }
        let amb = self.ambiguous_width;
        let pen = self.cursor.pen;
        let wide_pen = Cell { flags: pen.flags | Flags::WIDE, ..pen };
        let spacer_cell = Cell { ch: '\0', flags: pen.flags | Flags::WIDE_SPACER, ..pen };

        let line = self.grids[self.active].row_mut(row);
        if line.line_size != LineSize::Single {
            return 0;
        }
        let prev_occ = line.occupied();
        let clean_from = if pending_match { start } else { prev_occ };
        let cells = &mut line.cells[..cols];
        let len = bytes.len();
        let mut pos = 0usize;
        let mut col = start;
        let mut printed_chars = 0u64;
        let mut last: Option<(char, usize)> = None;

        while pos < len && col < cols {
            let b0 = bytes[pos];
            if b0 < 0x80 {
                if b0 < 0x20 || b0 == 0x7f {
                    break;
                }
                if col < clean_from && cells[col].flags.intersects(Flags::CONTENT_MASK) {
                    break;
                }
                let c = char::from(b0);
                cells[col] = Cell { ch: c, ..pen };
                last = Some((c, col));
                col += 1;
                pos += 1;
                printed_chars += 1;
                continue;
            }
            let (cp, step) = if (0xC2..=0xDF).contains(&b0) {
                if pos + 1 >= len {
                    break;
                }
                let b1 = bytes[pos + 1];
                if (b1 & 0xC0) != 0x80 {
                    break;
                }
                (((u32::from(b0) & 0x1F) << 6) | (u32::from(b1) & 0x3F), 2)
            } else if (0xE0..=0xEF).contains(&b0) {
                if pos + 2 >= len {
                    break;
                }
                let b1 = bytes[pos + 1];
                let b2 = bytes[pos + 2];
                let b1_ok = match b0 {
                    0xE0 => (0xA0..=0xBF).contains(&b1),
                    0xED => (0x80..=0x9F).contains(&b1),
                    _ => (0x80..=0xBF).contains(&b1),
                };
                if !b1_ok || (b2 & 0xC0) != 0x80 {
                    break;
                }
                (((u32::from(b0) & 0x0F) << 12) | ((u32::from(b1) & 0x3F) << 6) | (u32::from(b2) & 0x3F), 3)
            } else {
                break;
            };

            let width = bmp_fast_width(cp, amb);
            if width == 0 || col + width > cols {
                break;
            }
            if col < clean_from
                && (cells[col].flags.intersects(Flags::CONTENT_MASK)
                    || (width == 2 && cells[col + 1].flags.intersects(Flags::CONTENT_MASK)))
            {
                break;
            }
            // SAFETY: RFC 3629 byte checks above guarantee a valid Unicode scalar value.
            let c = unsafe { char::from_u32_unchecked(cp) };
            if width == 2 {
                cells[col] = Cell { ch: c, ..wide_pen };
                cells[col + 1] = spacer_cell;
            } else {
                cells[col] = Cell { ch: c, ..pen };
            }
            last = Some((c, col));
            col += width;
            pos += step;
            printed_chars += 1;
        }

        if let Some((c, cluster_col)) = last {
            line.touch(start, col);
            if pending_match {
                self.pending_clear_start = col.min(self.pending_clear_end);
            }
            self.stats.printed += printed_chars;
            if !self.graphics.placements().is_empty() {
                self.erase_images_slow(row..row + 1, start..col);
            }
            self.last_cluster = Some((row, cluster_col));
            self.last_char = Some(c);
            if !self.last_grapheme_extra.is_empty() {
                self.last_grapheme_extra.clear();
            }
            self.last_was_zwj = false;
            self.last_was_virama = false;
            if col >= cols {
                self.cursor.col = cols - 1;
                self.cursor.pending_wrap = true;
            } else {
                self.cursor.col = col;
            }
            pos
        } else {
            0
        }
    }

    fn print_str(&mut self, text: &str) {
        if self.single_shift.is_some()
            || self.charsets[self.active_charset] != Charset::Ascii
            || self.modes.contains(Modes::INSERT)
            || self.has_h_margins()
        {
            self.flush_pending_clear();
            for c in text.chars() {
                self.print(c);
            }
            return;
        }
        let cols = self.cols();
        let rows = self.rows();
        let autowrap = self.modes.contains(Modes::AUTOWRAP);
        let amb = self.ambiguous_width;
        let mut chars = text.chars();
        let mut next = chars.next();
        while let Some(first) = next {
            if autowrap
                && !self.cursor.pending_wrap
                && !(self.last_was_zwj && self.last_cluster.is_some())
                && !(self.last_was_virama && self.last_cluster.is_some())
                && !self.multicell
            {
                let (row, start) = (self.cursor.row, self.cursor.col);
                let pending_active = self.pending_clear_start < self.pending_clear_end;
                let pending_match = pending_active && row + 1 == rows && start == self.pending_clear_start;
                if pending_active && !pending_match {
                    self.flush_pending_clear();
                }
                let pen = self.cursor.pen;
                let wide_pen = Cell { flags: pen.flags | Flags::WIDE, ..pen };
                let spacer_cell = Cell { ch: '\0', flags: pen.flags | Flags::WIDE_SPACER, ..pen };
                let line = self.grids[self.active].row_mut(row);
                if line.line_size == LineSize::Single {
                    let prev_occ = line.occupied();
                    let clean_from = if pending_match { start } else { prev_occ };
                    let cells = &mut line.cells[..cols];
                    let mut col = start;
                    let mut current = Some(first);
                    let mut last = None;
                    let mut printed_chars = 0u64;
                    while let Some(c) = current {
                        let cp = u32::from(c);
                        let width = if cp < 0x1_0000 {
                            let w = bmp_fast_width(cp, amb);
                            if w == 0 {
                                break;
                            }
                            w
                        } else {
                            match char_width(c, amb) {
                                Some(width @ 1..=2) if !is_regional_indicator(c) && !is_skin_tone_modifier(c) => width,
                                _ => break,
                            }
                        };
                        if col + width > cols
                            || (col < clean_from
                                && (cells[col].flags.intersects(Flags::CONTENT_MASK)
                                    || (width == 2 && cells[col + 1].flags.intersects(Flags::CONTENT_MASK))))
                        {
                            break;
                        }
                        if width == 2 {
                            cells[col] = Cell { ch: c, ..wide_pen };
                            cells[col + 1] = spacer_cell;
                        } else {
                            cells[col] = Cell { ch: c, ..pen };
                        }
                        last = Some((c, col));
                        col += width;
                        printed_chars += 1;
                        current = chars.next();
                        if col >= cols {
                            break;
                        }
                    }
                    if let Some((c, cluster_col)) = last {
                        line.touch(start, col);
                        if pending_match {
                            self.pending_clear_start = col.min(self.pending_clear_end);
                        }
                        self.stats.printed += printed_chars;
                        if !self.graphics.placements().is_empty() {
                            self.erase_images_slow(row..row + 1, start..col);
                        }
                        self.last_cluster = Some((row, cluster_col));
                        self.last_char = Some(c);
                        if !self.last_grapheme_extra.is_empty() {
                            self.last_grapheme_extra.clear();
                        }
                        self.last_was_zwj = false;
                        self.last_was_virama = false;
                        if col >= cols {
                            self.cursor.col = cols - 1;
                            self.cursor.pending_wrap = true;
                        } else {
                            self.cursor.col = col;
                        }
                        next = current;
                        continue;
                    }
                }
            }

            // General path for one character.
            self.flush_pending_clear();
            let c = first;
            next = chars.next();
            let width = match char_width(c, amb) {
                Some(width @ 1..=2) => width,
                _ => {
                    self.print(c);
                    continue;
                }
            };
            if self.joins_cluster(c) {
                self.append_to_cluster(c);
                continue;
            }
            self.last_char = Some(c);
            if !self.last_grapheme_extra.is_empty() {
                self.last_grapheme_extra.clear();
            }
            self.last_was_virama = false;
            self.write_char(c, width);
        }
    }

    fn execute(&mut self, byte: u8) {
        self.stats.controls += 1;
        self.last_cluster = None;
        self.last_char = None;
        if !self.last_grapheme_extra.is_empty() {
            self.last_grapheme_extra.clear();
        }
        self.last_was_zwj = false;
        self.last_was_virama = false;
        if byte == 0x0d {
            self.cursor.col = if self.cursor.col >= self.scroll_left { self.scroll_left } else { 0 };
            self.cursor.pending_wrap = false;
            return;
        }
        self.flush_pending_clear();
        match byte {
            0x07 => self.events.push(TermEvent::Bell),
            0x08 => self.move_left(1),
            0x09 => self.tab_forward(1),
            0x0a..=0x0c => {
                self.linefeed_inner(self.defer_clear);
                if self.modes.contains(Modes::LINEFEED_NEWLINE) {
                    self.cursor.col = if self.cursor.col >= self.scroll_left { self.scroll_left } else { 0 };
                }
            }
            0x0e => self.active_charset = 1,
            0x0f => self.active_charset = 0,
            _ => {}
        }
    }

    #[inline]
    fn crlf(&mut self) {
        self.stats.controls += 2;
        self.last_cluster = None;
        self.last_char = None;
        if !self.last_grapheme_extra.is_empty() {
            self.last_grapheme_extra.clear();
        }
        self.last_was_zwj = false;
        self.last_was_virama = false;
        self.cursor.col = if self.cursor.col >= self.scroll_left { self.scroll_left } else { 0 };
        self.cursor.pending_wrap = false;
        self.flush_pending_clear();
        self.linefeed_inner(self.defer_clear);
    }

    #[inline(always)]
    fn csi_sgr_raw(&mut self, rest: &[u8]) -> Option<usize> {
        self.apply_sgr_raw(rest)
    }

    fn csi_dispatch(&mut self, params: &Params, intermediates: &[u8], ignore: bool, action: u8) {
        self.stats.csi += 1;
        self.last_cluster = None;
        self.last_was_zwj = false;
        self.last_was_virama = false;
        if !(intermediates.is_empty() && action == b'b') {
            self.last_char = None;
            if !self.last_grapheme_extra.is_empty() {
                self.last_grapheme_extra.clear();
            }
        }
        if ignore {
            return;
        }
        if intermediates.is_empty() && action == b'm' {
            self.sgr(params);
            return;
        }
        self.flush_pending_clear();
        let n = |i: usize| params.get_or(i, 1) as usize;
        let mode = |i: usize| params.raw(i).unwrap_or(0);
        match (intermediates, action) {
            ([], b'@') => self.insert_blanks(n(0)),
            ([], b'A') => self.move_up(n(0)),
            ([], b'B' | b'e') => self.move_down(n(0)),
            ([], b'C' | b'a') => self.move_right(n(0)),
            ([], b'D') => self.move_left(n(0)),
            ([], b'E') => {
                self.move_down(n(0));
                self.cursor.col = if self.cursor.col >= self.scroll_left { self.scroll_left } else { 0 };
            }
            ([], b'F') => {
                self.move_up(n(0));
                self.cursor.col = if self.cursor.col >= self.scroll_left { self.scroll_left } else { 0 };
            }
            ([], b'G' | b'`') => {
                let (col_min, col_max) = if self.modes.contains(Modes::ORIGIN) {
                    (self.scroll_left, self.scroll_right)
                } else {
                    (0, self.cols() - 1)
                };
                let limit = (self.line_cols(self.cursor.row) - 1).min(col_max);
                self.cursor.col = (col_min + n(0) - 1).min(limit);
                self.cursor.pending_wrap = false;
            }
            ([], b'H' | b'f') => self.goto(n(0) - 1, n(1) - 1),
            ([], b'I') => self.tab_forward(n(0)),
            ([] | [b'?'], b'J') => self.erase_display(mode(0)),
            ([] | [b'?'], b'K') => self.erase_line(mode(0)),
            ([], b'L') => self.insert_lines(n(0)),
            ([], b'M') => self.delete_lines(n(0)),
            ([], b'P') => self.delete_chars(n(0)),
            ([], b'S') => self.scroll_up(n(0)),
            ([], b'T') if params.len() <= 1 => self.scroll_down(n(0)),
            ([], b'X') => {
                let (row, col) = (self.cursor.row, self.cursor.col);
                self.erase_images(row..row + 1, col..col + n(0));
                let blank = self.blank();
                self.grids[self.active].erase(row, col..col + n(0), blank);
            }
            ([], b'Z') => self.tab_back(n(0)),
            ([], b'b') => {
                if let Some(base) = self.last_char {
                    let count = n(0).min(u16::MAX as usize);
                    if self.last_grapheme_extra.is_empty() {
                        for _ in 0..count {
                            self.print(base);
                        }
                    } else {
                        let extra = self.last_grapheme_extra.clone();
                        for _ in 0..count {
                            self.print(base);
                            for c in extra.chars() {
                                self.print(c);
                            }
                        }
                    }
                }
            }
            // VT420 with Sixel (4), horizontal margins DECSLRM (21), ANSI color (22),
            // rectangular ops DECFRA (28), and OSC 52 clipboard (52).
            ([], b'c') if mode(0) == 0 => self.respond(b"\x1b[?64;4;21;22;28;52c"),
            ([b'?'], b'S') => {
                let item = mode(0);
                let reply = match (item, params.raw(1).unwrap_or(0)) {
                    (1, 1 | 2 | 4) => "\x1b[?1;0;1024S".to_string(),
                    (2, 1 | 2 | 4) => {
                        let (cell_w, cell_h) = self.cell_pixels;
                        let width = (self.cols() as u32 * cell_w).min(10000);
                        let height = (self.rows() as u32 * cell_h).min(10000);
                        format!("\x1b[?2;0;{width};{height}S")
                    }
                    _ => format!("\x1b[?{item};3;0S"),
                };
                self.respond(reply.as_bytes());
            }
            ([b'>'], b'c') if mode(0) == 0 => self.respond(b"\x1b[>41;10;0c"),
            ([b'='], b'c') if mode(0) == 0 => self.respond(b"\x1bP!|00000000\x1b\\"),
            ([], b'd') => {
                let (row_min, row_max) = if self.modes.contains(Modes::ORIGIN) {
                    (self.scroll_top, self.scroll_bottom)
                } else {
                    (0, self.rows() - 1)
                };
                self.cursor.row = (row_min + n(0) - 1).min(row_max);
                self.clamp_cursor_to_line();
                self.cursor.pending_wrap = false;
            }
            ([], b'g') => match mode(0) {
                0 => {
                    let col = self.cursor.col;
                    self.tabs[col] = false;
                }
                3 => self.tabs.fill(false),
                _ => {}
            },
            ([], b'h' | b'l') => {
                for group in params.groups() {
                    self.set_ansi_mode(group[0], action == b'h');
                }
            }
            ([b'?'], b'h' | b'l') => {
                for group in params.groups() {
                    self.set_dec_mode(group[0], action == b'h');
                }
            }
            ([], b'm') => self.sgr(params),
            ([b'>'], b'm') => {
                if params.is_empty() {
                    self.modify_other_keys = 0;
                } else if params.raw(0) == Some(4) {
                    let level = params.raw(1).unwrap_or(0);
                    if level <= 2 {
                        self.modify_other_keys = level as u8;
                    }
                }
            }
            ([b'>'], b'n') => {
                if params.is_empty() || params.raw(0) == Some(4) {
                    self.modify_other_keys = 0;
                }
            }
            ([b'?'], b'm') => {
                if params.raw(0) == Some(4) {
                    let level = self.modify_other_keys;
                    self.respond(format!("\x1b[>4;{level}m").as_bytes());
                }
            }
            ([], b'n') => match mode(0) {
                5 => self.respond(b"\x1b[0n"),
                6 => {
                    let (row_off, col_off) =
                        if self.modes.contains(Modes::ORIGIN) { (self.scroll_top, self.scroll_left) } else { (0, 0) };
                    let reply = format!(
                        "\x1b[{};{}R",
                        self.cursor.row.saturating_sub(row_off) + 1,
                        self.cursor.col.saturating_sub(col_off) + 1
                    );
                    self.respond(reply.as_bytes());
                }
                _ => {}
            },
            ([], b'r') => {
                let rows = self.rows();
                let top = n(0) - 1;
                let bottom = (params.get_or(1, rows as u16) as usize).min(rows) - 1;
                if top < bottom {
                    self.scroll_top = top;
                    self.scroll_bottom = bottom;
                    self.goto(0, 0);
                }
            }
            ([], b's') => {
                if self.modes.contains(Modes::DECLRMM) {
                    let cols = self.cols();
                    let left = (n(0) - 1).min(cols - 1);
                    let right = (params.get_or(1, cols as u16) as usize).clamp(1, cols) - 1;
                    if left < right {
                        self.scroll_left = left;
                        self.scroll_right = right;
                        self.goto(0, 0);
                    }
                } else {
                    self.save_cursor();
                }
            }
            ([b'$'], b'x') => self.fill_rect(params),
            ([b'$'], b'z' | b'{') => self.erase_rect(params),
            ([b'$'], b'v') => self.copy_rect(params),
            ([b'$'], b'r') => self.modify_rect_attrs(params, false),
            ([b'$'], b't') => self.modify_rect_attrs(params, true),
            ([b'*'], b'x') => match mode(0) {
                0 | 1 => self.modes.remove(Modes::RECT_ATTR_SCOPE),
                2 => self.modes.insert(Modes::RECT_ATTR_SCOPE),
                _ => {}
            },
            ([b'*'], b'y') => self.rect_checksum(params),
            ([], b'u') => self.restore_cursor(),
            ([b'?'], b'u') => {
                let flags = self.keyboard_flags();
                self.respond(format!("\x1b[?{flags}u").as_bytes());
            }
            ([b'>'], b'u') => {
                let stack = &mut self.keyboard[self.active];
                if stack.len() >= 16 {
                    stack.remove(0);
                }
                stack.push(mode(0) as u8 & 0x1f);
            }
            ([b'<'], b'u') => {
                let stack = &mut self.keyboard[self.active];
                stack.truncate(stack.len().saturating_sub(n(0)));
            }
            ([b'='], b'u') => {
                let flags = mode(0) as u8 & 0x1f;
                let how = params.get_or(1, 1);
                if matches!(how, 1..=3) {
                    let stack = &mut self.keyboard[self.active];
                    let current = stack.last().copied().unwrap_or(0);
                    let value = match how {
                        2 => current | flags,
                        3 => current & !flags,
                        _ => flags,
                    };
                    match stack.last_mut() {
                        Some(top) => *top = value,
                        None => stack.push(value),
                    }
                }
            }
            ([b'>'], b'q') if mode(0) == 0 => {
                self.respond(format!("\x1bP>|tron({})\x1b\\", env!("CARGO_PKG_VERSION")).as_bytes());
            }
            ([b'?'], b'n') => match mode(0) {
                6 => {
                    let (row_off, col_off) =
                        if self.modes.contains(Modes::ORIGIN) { (self.scroll_top, self.scroll_left) } else { (0, 0) };
                    let reply = format!(
                        "\x1b[?{};{}R",
                        self.cursor.row.saturating_sub(row_off) + 1,
                        self.cursor.col.saturating_sub(col_off) + 1
                    );
                    self.respond(reply.as_bytes());
                }
                996 => {
                    let scheme = if self.is_dark() { 1 } else { 2 };
                    self.respond(format!("\x1b[?997;{scheme}n").as_bytes());
                }
                _ => {}
            },
            ([], b't') => {
                let (cell_w, cell_h) = self.cell_pixels;
                let (rows, cols) = (self.rows() as u32, self.cols() as u32);
                let op = mode(0);
                let sub = params.raw(1).unwrap_or(0);
                match op {
                    14 => self.respond(format!("\x1b[4;{};{}t", rows * cell_h, cols * cell_w).as_bytes()),
                    15 => self.respond(format!("\x1b[5;{};{}t", rows * cell_h, cols * cell_w).as_bytes()),
                    16 => self.respond(format!("\x1b[6;{cell_h};{cell_w}t").as_bytes()),
                    18 => self.respond(format!("\x1b[8;{rows};{cols}t").as_bytes()),
                    19 => self.respond(format!("\x1b[9;{rows};{cols}t").as_bytes()),
                    // Push/pop window title (0 = both, 2 = window title; ignore 1 = icon title).
                    22 if sub == 0 || sub == 2 => {
                        if self.title_stack.len() < 32 {
                            self.title_stack.push(self.title.clone());
                        }
                    }
                    23 if sub == 0 || sub == 2 => {
                        if let Some(title) = self.title_stack.pop() {
                            self.title = title;
                            self.title_dirty = true;
                        }
                    }
                    _ => {}
                }
            }
            ([b' '], b'q') => {
                let (shape, blinking) = match mode(0) {
                    0 => (self.default_cursor_shape, self.default_cursor_blink),
                    1 => (CursorShape::Block, true),
                    2 => (CursorShape::Block, false),
                    3 => (CursorShape::Underline, true),
                    4 => (CursorShape::Underline, false),
                    5 => (CursorShape::Beam, true),
                    6 => (CursorShape::Beam, false),
                    _ => return,
                };
                self.cursor_shape = shape;
                self.modes.set(Modes::CURSOR_BLINK, blinking);
            }
            ([b'!'], b'p') => self.soft_reset(),
            ([b'$'], b'p') => {
                let m = mode(0);
                let state = self.ansi_mode_state(m);
                self.respond(format!("\x1b[{m};{state}$y").as_bytes());
            }
            ([b'?', b'$'], b'p') => {
                let m = mode(0);
                let state = self.dec_mode_reply_state(m);
                self.respond(format!("\x1b[?{m};{state}$y").as_bytes());
            }
            _ => self.unhandled(format_args!("CSI {} {}", String::from_utf8_lossy(intermediates), action as char)),
        }
    }

    fn esc_dispatch(&mut self, intermediates: &[u8], ignore: bool, byte: u8) {
        self.flush_pending_clear();
        self.stats.esc += 1;
        self.last_cluster = None;
        self.last_char = None;
        self.last_grapheme_extra.clear();
        self.last_was_zwj = false;
        self.last_was_virama = false;
        if ignore {
            return;
        }
        match (intermediates, byte) {
            ([], b'7') => self.save_cursor(),
            ([], b'8') => self.restore_cursor(),
            ([b'#'], b'8') => {
                let rows = self.rows();
                let fill = Cell { ch: 'E', ..Cell::BLANK };
                for r in 0..rows {
                    self.grids[self.active].erase_row(r, fill);
                }
                self.erase_images(0..rows, 0..self.cols());
            }
            ([b'#'], size @ b'3'..=b'6') => {
                let row = self.cursor.row;
                self.grids[self.active].row_mut(row).line_size = match size {
                    b'3' => LineSize::DoubleHeightTop,
                    b'4' => LineSize::DoubleHeightBottom,
                    b'6' => LineSize::DoubleWidth,
                    _ => LineSize::Single,
                };
                self.clamp_cursor_to_line();
            }
            ([], b'D') => self.linefeed(),
            ([], b'E') => {
                self.cursor.col = if self.cursor.col >= self.scroll_left { self.scroll_left } else { 0 };
                self.linefeed();
            }
            ([], b'H') => {
                let col = self.cursor.col;
                self.tabs[col] = true;
            }
            ([], b'M') => self.reverse_index(),
            ([], b'N') => self.single_shift = Some(2),
            ([], b'O') => self.single_shift = Some(3),
            ([], b'n') => self.active_charset = 2,
            ([], b'o') => self.active_charset = 3,
            ([], b'c') => self.reset(),
            ([], b'=') => self.modes.insert(Modes::APP_KEYPAD),
            ([], b'>') => self.modes.remove(Modes::APP_KEYPAD),
            ([slot @ (b'(' | b')' | b'*' | b'+')], set) => {
                let charset = match set {
                    b'0' => Charset::DecSpecial,
                    b'A' => Charset::Uk,
                    _ => Charset::Ascii,
                };
                let idx = match slot {
                    b'(' => 0,
                    b')' => 1,
                    b'*' => 2,
                    _ => 3,
                };
                self.charsets[idx] = charset;
            }
            ([], b'\\') => {}
            _ => self.unhandled(format_args!("ESC {} {}", String::from_utf8_lossy(intermediates), byte as char)),
        }
    }

    fn osc_dispatch(&mut self, params: &[&[u8]], bell_terminated: bool) {
        self.flush_pending_clear();
        self.stats.osc += 1;
        self.last_char = None;
        self.last_grapheme_extra.clear();
        let terminator = if bell_terminated { "\x07" } else { "\x1b\\" };
        match params {
            [b"0" | b"2", title @ ..] => {
                self.title = String::from_utf8_lossy(&title.join(&b';')).into_owned();
                self.title_dirty = true;
            }
            [b"4", pairs @ ..] => {
                for pair in pairs.as_chunks::<2>().0 {
                    let Some(index) = parse_number(pair[0]).filter(|&i| i < 256) else { continue };
                    if pair[1] == b"?" {
                        let spec = format_color_spec(self.palette.colors[index]);
                        self.respond(format!("\x1b]4;{index};{spec}{terminator}").as_bytes());
                    } else if let Some(color) = parse_color_spec(pair[1]) {
                        self.palette.colors[index] = color;
                        self.palette_generation += 1;
                    }
                }
            }
            [b"104"] => {
                self.palette.colors = self.default_palette.colors;
                self.palette_generation += 1;
            }
            [b"104", indices @ ..] => {
                for index in indices.iter().filter_map(|i| parse_number(i)).filter(|&i| i < 256) {
                    self.palette.colors[index] = self.default_palette.colors[index];
                }
                self.palette_generation += 1;
            }
            [kind @ (b"10" | b"11" | b"12"), specs @ ..] => {
                let was_dark = self.is_dark();
                let first = parse_number(kind).unwrap_or(10);
                for (offset, spec) in specs.iter().enumerate() {
                    let number = first + offset;
                    let slot = match number {
                        10 => &mut self.palette.foreground,
                        11 => &mut self.palette.background,
                        12 => &mut self.palette.cursor,
                        _ => break,
                    };
                    if *spec == b"?" {
                        let reply = format!("\x1b]{number};{}{terminator}", format_color_spec(*slot));
                        self.respond(reply.as_bytes());
                    } else if let Some(color) = parse_color_spec(spec) {
                        *slot = color;
                        self.palette_generation += 1;
                    }
                }
                self.maybe_report_theme_change(was_dark);
            }
            [b"110"] | [b"110", b""] => {
                self.palette.foreground = self.default_palette.foreground;
                self.palette_generation += 1;
            }
            [b"111"] | [b"111", b""] => {
                let was_dark = self.is_dark();
                self.palette.background = self.default_palette.background;
                self.palette_generation += 1;
                self.maybe_report_theme_change(was_dark);
            }
            [b"112"] | [b"112", b""] => {
                self.palette.cursor = self.default_palette.cursor;
                self.palette_generation += 1;
            }
            [b"52", target, data] => {
                let has_p = target.contains(&b'p');
                let has_c = target.contains(&b'c') || target.is_empty() || !has_p;
                let target_str = String::from_utf8_lossy(target).into_owned();
                if *data == b"?" {
                    self.events.push(TermEvent::ClipboardLoad {
                        primary: has_p && !target.contains(&b'c'),
                        target: if target_str.is_empty() { "c".into() } else { target_str },
                        terminator,
                    });
                } else if *data == b"!" {
                    if has_c {
                        self.events.push(TermEvent::ClipboardStore { primary: false, text: String::new() });
                    }
                    if has_p {
                        self.events.push(TermEvent::ClipboardStore { primary: true, text: String::new() });
                    }
                } else if let Ok(bytes) = decode_osc52(data) {
                    let text = String::from_utf8_lossy(&bytes).into_owned();
                    if has_c {
                        self.events.push(TermEvent::ClipboardStore { primary: false, text: text.clone() });
                    }
                    if has_p {
                        self.events.push(TermEvent::ClipboardStore { primary: true, text });
                    }
                }
            }
            [b"8", link_params, uri @ ..] => {
                let uri = uri.join(&b';');
                if uri.is_empty() || uri.len() > 4096 {
                    self.cursor.link = 0;
                } else {
                    let mut id: Option<String> = None;
                    let mut duplicate_id = false;
                    for p in link_params.split(|&b| b == b':') {
                        if let Some(val) = p.strip_prefix(b"id=") {
                            if id.is_some() {
                                duplicate_id = true;
                                break;
                            }
                            if !val.is_empty() {
                                id = Some(String::from_utf8_lossy(val).into_owned());
                            }
                        }
                    }
                    if duplicate_id {
                        self.cursor.link = 0;
                    } else {
                        let uri = String::from_utf8_lossy(&uri).into_owned();
                        self.cursor.link = self.intern_link(id, uri);
                    }
                }
                self.update_pen_extended();
            }
            [b"133", kind, rest @ ..] => self.shell_mark(kind.first().copied(), rest),
            // `OSC 9 ; 4 ; ...` is ConEmu's progress report, not a notification.
            [b"9", b"4", rest @ ..] => match Progress::parse(rest.first().copied(), rest.get(1).copied()) {
                Some(progress) => self.set_progress(progress),
                None => self.unhandled(format_args!("progress state {:?}", rest.first())),
            },
            // `OSC 9 ; 9 ; <path>` is ConEmu/Windows Terminal/tmux CWD reporting.
            [b"9", b"9", rest @ ..] => {
                let path = rest.join(&b';');
                self.set_cwd_uri(&path);
            }
            [b"9", rest @ ..] => {
                let body = String::from_utf8_lossy(&rest.join(&b';')).into_owned();
                self.notify(String::new(), body, None);
            }
            [b"777", b"notify", title, body @ ..] => {
                let title = String::from_utf8_lossy(title).into_owned();
                let body = String::from_utf8_lossy(&body.join(&b';')).into_owned();
                self.notify(title, body, None);
            }
            [b"99", metadata, payload @ ..] => self.kitty_notification(metadata, &payload.join(&b';'), terminator),
            [b"1337", rest @ ..] => self.iterm2(&rest.join(&b';')),
            [b"66", metadata, text @ ..] => self.text_sizing(metadata, &text.join(&b';')),
            [b"22"] => self.pointer_shape_osc(b"", terminator),
            [b"22", name] => self.pointer_shape_osc(name, terminator),
            [b"7501", rest @ ..] => self.program_status_osc(&rest.join(&b';')),
            [b"7777", token, payload @ ..] => self.events.push(TermEvent::StartupScreen {
                token: String::from_utf8_lossy(token).into_owned(),
                payload: String::from_utf8_lossy(&payload.join(&b';')).into_owned(),
            }),
            [b"7", uri @ ..] => self.set_cwd_uri(&uri.join(&b';')),
            [kind, ..] => self.unhandled(format_args!("OSC {}", String::from_utf8_lossy(kind))),
            [] => {}
        }
    }

    fn hook(&mut self, params: &Params, intermediates: &[u8], ignore: bool, action: u8) {
        self.flush_pending_clear();
        self.stats.dcs += 1;
        self.last_char = None;
        self.last_grapheme_extra.clear();
        self.dcs = match (intermediates, action, ignore) {
            ([b'$'], b'q', false) => Some(DcsRequest::Decrqss(Vec::new())),
            ([b'+'], b'q', false) => Some(DcsRequest::Xtgettcap(Vec::new())),
            ([], b'q', false) => {
                let shared = if self.modes.contains(Modes::SIXEL_PRIVATE_PALETTE) {
                    None
                } else {
                    self.sixel_shared_palette.as_deref()
                };
                Some(DcsRequest::Sixel(Box::new(crate::sixel::SixelDecoder::new_with_palette(params, shared))))
            }
            ([], b'p', false) if params.raw(0) == Some(1000) => {
                self.events.push(TermEvent::TmuxControlEnter);
                Some(DcsRequest::TmuxControl(Vec::new()))
            }
            _ => None,
        };
    }

    fn put(&mut self, byte: u8) {
        match &mut self.dcs {
            Some(DcsRequest::Decrqss(buffer) | DcsRequest::Xtgettcap(buffer)) if buffer.len() < 4096 => {
                buffer.push(byte)
            }
            Some(DcsRequest::Sixel(decoder)) => decoder.put(byte),
            Some(DcsRequest::TmuxControl(line)) => {
                if byte == b'\n' {
                    if line.last() == Some(&b'\r') {
                        line.pop();
                    }
                    let completed = std::mem::take(line);
                    self.events.push(TermEvent::TmuxControlLine(completed));
                } else if line.len() < 1024 * 1024 {
                    line.push(byte);
                }
            }
            _ => {}
        }
    }

    fn put_slice(&mut self, bytes: &[u8]) {
        match &mut self.dcs {
            Some(DcsRequest::Decrqss(buffer) | DcsRequest::Xtgettcap(buffer)) => {
                let room = 4096usize.saturating_sub(buffer.len());
                buffer.extend_from_slice(&bytes[..bytes.len().min(room)]);
            }
            Some(DcsRequest::Sixel(decoder)) => decoder.put_slice(bytes),
            Some(DcsRequest::TmuxControl(line)) => {
                let mut rest = bytes;
                while let Some(pos) = memchr::memchr(b'\n', rest) {
                    let part = &rest[..pos];
                    let room = (1024 * 1024usize).saturating_sub(line.len());
                    line.extend_from_slice(&part[..part.len().min(room)]);
                    if line.last() == Some(&b'\r') {
                        line.pop();
                    }
                    let completed = std::mem::take(line);
                    self.events.push(TermEvent::TmuxControlLine(completed));
                    rest = &rest[pos + 1..];
                }
                if !rest.is_empty() {
                    let room = (1024 * 1024usize).saturating_sub(line.len());
                    line.extend_from_slice(&rest[..rest.len().min(room)]);
                }
            }
            None => {}
        }
    }

    fn unhook_abort(&mut self) {
        if matches!(self.dcs.take(), Some(DcsRequest::TmuxControl(_))) {
            self.events.push(TermEvent::TmuxControlExit);
        }
    }

    fn unhook(&mut self) {
        self.flush_pending_clear();
        match self.dcs.take() {
            Some(DcsRequest::Decrqss(request)) => self.decrqss(&request),
            Some(DcsRequest::Xtgettcap(request)) => self.xtgettcap(&request),
            Some(DcsRequest::Sixel(decoder)) => {
                let trailing_newline = decoder.ended_with_newline();
                if !self.modes.contains(Modes::SIXEL_PRIVATE_PALETTE) {
                    self.sixel_shared_palette = Some(decoder.palette().to_vec());
                }
                if let Some((width, height, rgba)) = decoder.finish(self.palette.background) {
                    let mut ctx = self.graphics_context();
                    if self.modes.contains(Modes::SIXEL_DISPLAY) {
                        // DECSDM: Sixel starts at top-left without scrolling.
                        ctx.cursor_line = ctx.screen_top;
                        ctx.cursor_col = 0;
                    }
                    let (cols, rows) = self.graphics.add_image(width, height, rgba, &ctx);
                    if !self.modes.contains(Modes::SIXEL_DISPLAY) {
                        let col = self.cursor.col;
                        // Advance to the last row of the image (or the row below
                        // only when the Sixel stream ended with a trailing `-`).
                        let advances = if trailing_newline { rows } else { rows.saturating_sub(1) };
                        for _ in 0..advances {
                            self.linefeed();
                        }
                        if self.modes.contains(Modes::SIXEL_CURSOR_RIGHT) {
                            self.cursor.col = (col + cols as usize).min(self.cols() - 1);
                        } else {
                            self.cursor.col = col;
                        }
                    }
                }
            }
            Some(DcsRequest::TmuxControl(mut line)) => {
                if !line.is_empty() {
                    if line.last() == Some(&b'\r') {
                        line.pop();
                    }
                    self.events.push(TermEvent::TmuxControlLine(line));
                }
                self.events.push(TermEvent::TmuxControlExit);
            }
            None => {}
        }
    }

    fn apc_dispatch(&mut self, data: &[u8]) {
        self.flush_pending_clear();
        self.stats.apc += 1;
        self.last_char = None;
        self.last_grapheme_extra.clear();
        // Match `G3` before Kitty's `G` (Kitty control keys are ASCII letters or `;`, never `3`).
        let outcome = if let Some(payload) = data.strip_prefix(b"G3") {
            let ctx = self.graphics_context();
            self.scene3d.handle(payload, &ctx)
        } else if let Some(payload) = data.strip_prefix(b"G") {
            let ctx = self.graphics_context();
            self.graphics.handle(payload, &ctx)
        } else {
            return;
        };
        if let Some(response) = outcome.response {
            self.respond(&response);
        }
        if let Some((cols, rows)) = outcome.cursor_advance {
            for _ in 1..rows {
                self.linefeed();
            }
            self.cursor.col = (self.cursor.col + cols as usize).min(self.cols() - 1);
            self.cursor.pending_wrap = false;
        }
    }
}

#[cfg(test)]
mod tests;
