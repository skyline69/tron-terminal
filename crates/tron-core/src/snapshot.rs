//! A copy of the state the renderer needs, taken under the terminal lock.
//!
//! Building a frame (shaping, rasterizing) is slow compared to copying the few
//! rows that changed. Rendering from a snapshot lets the pty reader keep
//! parsing while the frame is built.

use foldhash::HashMap;

use crate::cell::Extended;
use crate::graphics::{Image, Placement};
use crate::grid::Row;
use crate::palette::Palette;
use crate::scene3d::{Scene3dAsset, Scene3dPlacement};
use crate::selection::SelectionRange;
use crate::term::{CommandMark, CursorState, Modes};

#[derive(Default)]
pub struct Snapshot {
    /// Rows as seen through the viewport. Only damaged rows are refreshed.
    pub rows: Vec<Row>,
    /// Rows that changed since the previous snapshot.
    pub damaged: Vec<bool>,
    /// Rows the viewport moved up by since the previous snapshot: what was row
    /// `y + shift` then is row `y` now. Rows that only moved are not damaged.
    pub shift: usize,
    /// Partial full-width scroll region `(top, bottom, delta)` since the
    /// previous snapshot (e.g. tmux's `DECSTBM` above its status bar).
    /// Positive `delta` scrolls up; negative `delta` scrolls down.
    pub region_shift: Option<(usize, usize, isize)>,
    /// True if the cursor was hidden (`CSI ?25l`) at any point since the previous snapshot.
    pub cursor_hidden_in_frame: bool,
    /// Active left scroll margin (0 unless `DECSLRM` is set), for split-pane cursor snapping.
    pub scroll_left: usize,
    pub cols: usize,
    /// Absolute line number of the top viewport row.
    pub top_line: i64,
    pub display_offset: usize,
    /// Asks for the row above the viewport in the next snapshot. Smooth scrolling
    /// sets it while the viewport sits between two lines.
    pub want_overscan: bool,
    /// Row above the top viewport row, copied when `want_overscan` is set and
    /// history holds one.
    pub overscan: Option<Row>,
    pub cursor: Option<CursorState>,
    pub modes: Option<Modes>,
    pub alt_screen: bool,
    pub palette: Palette,
    pub palette_generation: u64,
    /// Copy of the terminal's [`crate::ExtendedTable`] entries.
    pub extended: Vec<Extended>,
    pub selection: Option<SelectionRange>,
    /// Completed OSC 133 command exit marks visible in the viewport: `(prompt_line, exit_code)`.
    pub exit_marks: Vec<(i64, i32)>,
    /// OSC 133 command marks overlapping the viewport (including running or unexited prompts).
    pub command_marks: Vec<CommandMark>,
    /// Active prompt start line (`OSC 133;A` until `C`/`D`), if the shell is at a prompt.
    pub prompt_line: Option<i64>,
    /// True while the shell is drawing its prompt (between `OSC 133;A` and `OSC 133;B`).
    pub prompt_drawing: bool,
    pub graphics_generation: u64,
    pub placements: Vec<Placement>,
    pub images: HashMap<u32, Image>,
    pub scene3d_generation: u64,
    pub scene3d_placements: Vec<Scene3dPlacement>,
    pub scene3d_assets: HashMap<u32, Scene3dAsset>,
    /// When the next animation frame is due, if an image is animating.
    pub next_frame_due: Option<std::time::Instant>,
}

impl Snapshot {
    pub fn rows(&self) -> usize {
        self.rows.len()
    }

    /// Absolute line number of viewport row `row`.
    pub fn line(&self, row: usize) -> i64 {
        self.top_line + row as i64
    }

    /// Absolute line number of the overscan row.
    pub fn overscan_line(&self) -> i64 {
        self.top_line - 1
    }

    /// Extended attributes of a cell.
    #[inline]
    pub fn extended(&self, id: u16) -> &Extended {
        self.extended.get(usize::from(id)).unwrap_or(&Extended::DEFAULT)
    }

    pub fn cursor(&self) -> CursorState {
        self.cursor.unwrap_or(CursorState {
            row: 0,
            col: 0,
            visible: false,
            shape: crate::term::CursorShape::Block,
            blinking: false,
        })
    }

    pub fn modes(&self) -> Modes {
        self.modes.unwrap_or(Modes::empty())
    }
}
