//! Cell pipeline: backgrounds, shaped text, decorations, selection and cursor,
//! all drawn as instances of one quad.

use foldhash::HashMap;
use std::mem::size_of;
use std::ops::Range;
use std::time::Instant;

use bytemuck::{Pod, Zeroable};
use tron_core::{
    Cell, Color, ColorKind, CursorShape, Extended, Flags, LineSize, Modes, PLACEHOLDER, Palette, Row, SelectionRange,
    Snapshot, TextSize,
};
use tron_font::{CellMetrics, FontSystem, GlyphFormat, GlyphKey, ShapedGlyph, Style};
use unicode_width::UnicodeWidthChar;

use crate::atlas::Atlas;
use crate::{GlowLine, LinkHighlight, Overlay, Scrollbar, Streak, Theme};

const INITIAL_MASK_ATLAS_SIZE: u32 = 512;
const INITIAL_COLOR_ATLAS_SIZE: u32 = 256;
const SHAPE_CACHE_LIMIT: usize = 2_048;
const JUMP_PULSE_MS: u32 = 260;

const KIND_SOLID: u32 = 0;
const KIND_MASK: u32 = 1;
const KIND_COLOR: u32 = 2;
const KIND_CURLY: u32 = 3;
const KIND_ROUNDED: u32 = 4;
const KIND_GLOW: u32 = 5;
const KIND_FADE: u32 = 6;
const KIND_DASHED: u32 = 7;

#[repr(C)]
#[derive(Copy, Clone, Pod, Zeroable, PartialEq)]
struct Instance {
    pos: [f32; 2],
    size: [f32; 2],
    uv: [f32; 4],
    /// Unorm16x4 color (65535 = 1.0), bit-exact for both 8-bit non-sRGB and linear sRGB.
    color: [u16; 4],
    kind: u32,
    /// Glyphs: the clock in milliseconds when the glyph appeared, to fade it in.
    /// 0 for glyphs shown at once.
    born: u32,
}

const INSTANCE_ATTRIBUTES: [wgpu::VertexAttribute; 6] = wgpu::vertex_attr_array![
    0 => Float32x2,
    1 => Float32x2,
    2 => Float32x4,
    3 => Unorm16x4,
    4 => Uint32,
    5 => Uint32,
];

#[inline]
fn pack_color(color: [f32; 4]) -> [u16; 4] {
    color.map(|c| (c.clamp(0.0, 1.0) * 65535.0 + 0.5) as u16)
}

#[inline]
fn pack_rgb(color: [u8; 3], alpha: u16, srgb: bool) -> [u16; 4] {
    static LINEAR_U16: std::sync::LazyLock<[u16; 256]> =
        std::sync::LazyLock::new(|| std::array::from_fn(|c| (channel(c as u8, true) * 65535.0 + 0.5) as u16));
    if srgb {
        [LINEAR_U16[usize::from(color[0])], LINEAR_U16[usize::from(color[1])], LINEAR_U16[usize::from(color[2])], alpha]
    } else {
        [u16::from(color[0]) * 257, u16::from(color[1]) * 257, u16::from(color[2]) * 257, alpha]
    }
}

#[repr(C)]
#[derive(Copy, Clone, Pod, Zeroable)]
struct Uniforms {
    viewport: [f32; 4],
    cursor_rect: [f32; 4],
    cursor_text: [f32; 4],
    /// Top padding, cell height and smooth scroll offset in pixels: where rows go.
    grid: [f32; 4],
    /// Ring position of row 0, the number of rows, the clock in milliseconds and
    /// how long glyphs fade in. See [`Slots`].
    ring: [u32; 4],
}

#[derive(Copy, Clone, Debug)]
struct JumpPulse {
    start_ms: u32,
    line: i64,
    cols: Option<(usize, usize)>,
}

/// Where instances live in the GPU buffer.
///
/// Every row has a slot of fixed size for its backgrounds and one for its
/// foregrounds, so a changed row is written in place and nothing else moves.
/// Slot 0 holds the row above the viewport while smooth scrolling; slots 1.. are
/// the screen rows as a ring, so a scroll moves the ring's start instead of
/// any instances. Row instances are relative to the row top and the shader
/// places them from their slot. Room a row does not use holds empty quads.
/// The cursor and what is drawn above the text follow, with absolute positions.
#[derive(Copy, Clone, Default, PartialEq, Debug)]
struct Slots {
    /// Slots in each of the two regions: one per row, plus the overscan row.
    count: usize,
    background: usize,
    foreground: usize,
    cursor: usize,
    above: usize,
}

impl Slots {
    /// A layout for `count` slots holding at least the given numbers of quads.
    /// Room grows immediately when needed, and shrinks when `allow_shrink` is true
    /// (after sustained low usage or row count changes) so temporary spikes do not
    /// permanently inflate GPU vertex fetch.
    fn fit(
        self,
        count: usize,
        background: usize,
        foreground: usize,
        cursor: usize,
        above: usize,
        allow_shrink: bool,
    ) -> Self {
        let room = |need: usize, min: usize, current: usize| {
            let wanted = need.next_power_of_two().max(min);
            if self.count == count && current >= need && (!allow_shrink || current <= wanted * 2) {
                current
            } else {
                wanted
            }
        };
        Self {
            count,
            background: room(background, 16, self.background),
            foreground: room(foreground, 16, self.foreground),
            cursor: room(cursor, 8, self.cursor),
            above: room(above, 64, self.above),
        }
    }

    fn background_start(self) -> usize {
        0
    }

    fn foreground_start(self) -> usize {
        self.count * self.background
    }

    fn cursor_start(self) -> usize {
        self.count * (self.background + self.foreground)
    }

    fn above_start(self) -> usize {
        self.cursor_start() + self.cursor
    }

    fn len(self) -> usize {
        self.above_start() + self.above
    }
}

/// One of the two kinds of row slots.
#[derive(Copy, Clone)]
enum Region {
    Background,
    Foreground,
}

#[derive(Copy, Clone, PartialEq, Eq, Hash)]
enum GlyphSource {
    Font(GlyphKey, GlyphScale),
    Sprite(char, GlyphScale),
}

/// Horizontal and vertical glyph scale in sixteenths, part of the glyph cache key.
#[derive(Copy, Clone, PartialEq, Eq, Hash, Debug)]
struct GlyphScale {
    x: u16,
    y: u16,
}

impl GlyphScale {
    const ONE: Self = Self { x: 16, y: 16 };

    fn new(x: f32, y: f32) -> Self {
        let sixteenths = |v: f32| (v * 16.0).round().clamp(1.0, f32::from(u16::MAX)) as u16;
        Self { x: sixteenths(x), y: sixteenths(y) }
    }

    fn factors(self) -> (f32, f32) {
        (f32::from(self.x) / 16.0, f32::from(self.y) / 16.0)
    }
}

/// Where a row's cells are drawn: stretched on double size lines and reordered
/// when the row holds right-to-left text.
struct RowLayout {
    padding: f32,
    /// Width of one column on screen.
    cell_width: f32,
    cell_height: f32,
    scale_x: f32,
    scale_y: f32,
    /// Added to glyph positions. The bottom half of double height text draws the lower half.
    glyph_shift: f32,
    /// Glyphs are cut at the row edges (double height halves).
    clipped: bool,
    /// Columns drawn: half the row on double size lines.
    cols: usize,
    /// Screen column and direction of every column, for rows with right-to-left text.
    bidi: Option<(Vec<usize>, Vec<bool>)>,
}

impl RowLayout {
    fn new(row: &Row, padding: f32, cell_w: f32, cell_h: f32, bidi: bool) -> Self {
        let (scale_x, scale_y, glyph_shift) = match row.line_size {
            LineSize::Single => (1.0, 1.0, 0.0),
            LineSize::DoubleWidth => (2.0, 1.0, 0.0),
            LineSize::DoubleHeightTop => (2.0, 2.0, 0.0),
            LineSize::DoubleHeightBottom => (2.0, 2.0, -cell_h),
        };
        let cols = if row.line_size == LineSize::Single { row.cells.len() } else { (row.cells.len() / 2).max(1) };
        Self {
            padding,
            cell_width: cell_w * scale_x,
            cell_height: cell_h,
            scale_x,
            scale_y,
            glyph_shift,
            clipped: scale_y > 1.0,
            cols,
            bidi: if bidi { bidi_order(row, cols) } else { None },
        }
    }

    fn left(&self, x: usize) -> f32 {
        let column = self.bidi.as_ref().map_or(x, |(visual, _)| visual[x]);
        self.padding + column as f32 * self.cell_width
    }

    fn is_rtl(&self, x: usize) -> bool {
        self.bidi.as_ref().is_some_and(|(_, rtl)| rtl[x])
    }

    fn glyph_scale(&self) -> GlyphScale {
        GlyphScale::new(self.scale_x, self.scale_y)
    }

    fn push_glyph(&self, out: &mut Vec<Instance>, instance: Instance) {
        if !self.clipped {
            out.push(instance);
        } else if let Some(clipped) = clip_vertical(instance, 0.0, self.cell_height) {
            out.push(clipped);
        }
    }
}

/// Box-drawing vertical separators that divide tmux split panes so BiDi
/// reordering stays isolated inside each pane.
#[inline]
fn is_pane_separator(ch: char) -> bool {
    matches!(ch, '│' | '┃' | '║' | '┆' | '┇' | '┊' | '┋' | '╎' | '╏' | '▏' | '▕')
}

/// Screen order of a row with right-to-left characters, by the Unicode
/// bidirectional algorithm with a left-to-right paragraph: the screen column and
/// direction of each column. `None` when the row has no right-to-left text.
/// Segments separated by vertical box-drawing borders (such as tmux split
/// panes) are reordered independently so RTL text never crosses pane borders.
fn bidi_order(row: &Row, cols: usize) -> Option<(Vec<usize>, Vec<bool>)> {
    let cells = &row.cells[..cols];
    if !cells.iter().any(|cell| is_rtl_char(cell.ch)) {
        return None;
    }
    let mut visual: Vec<usize> = (0..cols).collect();
    let mut rtl = vec![false; cols];
    let mut seg_start = 0;
    while seg_start < cols {
        if is_pane_separator(cells[seg_start].ch) {
            seg_start += 1;
            continue;
        }
        let mut seg_end = seg_start;
        while seg_end < cols && !is_pane_separator(cells[seg_end].ch) {
            seg_end += 1;
        }
        let seg = &cells[seg_start..seg_end];
        if seg.iter().any(|cell| is_rtl_char(cell.ch)) {
            let mut text = String::with_capacity(seg.len());
            let mut units = Vec::with_capacity(seg.len());
            for (rel_x, cell) in seg.iter().enumerate() {
                let x = seg_start + rel_x;
                if cell.flags.contains(Flags::WIDE_SPACER) && rel_x > 0 && seg[rel_x - 1].flags.contains(Flags::WIDE) {
                    continue;
                }
                text.push(if cell.ch == '\0' || cell.ch.is_control() { ' ' } else { cell.ch });
                units.push((x, if cell.flags.contains(Flags::WIDE) { 2 } else { 1 }));
            }
            let info = unicode_bidi::BidiInfo::new(&text, Some(unicode_bidi::Level::ltr()));
            if let Some(paragraph) = info.paragraphs.first() {
                let levels = info.reordered_levels_per_char(paragraph, paragraph.range.clone());
                if levels.len() == units.len() {
                    let mut column = seg_start;
                    for index in unicode_bidi::BidiInfo::reorder_visual(&levels) {
                        let (x, width) = units[index];
                        for offset in 0..width.min(seg_end - x) {
                            visual[x + offset] = column + offset;
                            rtl[x + offset] = levels[index].is_rtl();
                        }
                        column += width;
                    }
                }
            }
        }
        seg_start = seg_end;
    }
    Some((visual, rtl))
}

/// Characters of right-to-left scripts: Hebrew, Arabic, Syriac, Thaana, NKo and others.
#[inline]
fn is_rtl_char(ch: char) -> bool {
    ch >= '\u{590}'
        && matches!(u32::from(ch), 0x0590..=0x08FF | 0xFB1D..=0xFDFF | 0xFE70..=0xFEFF | 0x1_0800..=0x1_0FFF | 0x1_E800..=0x1_EFFF)
}

/// Cuts a quad to the rows between `top` and `bottom`, adjusting its texture coordinates.
fn clip_vertical(instance: Instance, top: f32, bottom: f32) -> Option<Instance> {
    let (start, end) = (instance.pos[1], instance.pos[1] + instance.size[1]);
    let (clip_start, clip_end) = (start.max(top), end.min(bottom));
    if clip_end <= clip_start {
        return None;
    }
    let texels = (instance.uv[3] - instance.uv[1]) / instance.size[1];
    let mut clipped = instance;
    clipped.pos[1] = clip_start;
    clipped.size[1] = clip_end - clip_start;
    if instance.kind != KIND_SOLID {
        clipped.uv[1] = instance.uv[1] + (clip_start - start) * texels;
        clipped.uv[3] = instance.uv[1] + (clip_end - start) * texels;
    }
    Some(clipped)
}

/// Cuts the quads from `start` on to the band between `top` and `bottom`, dropping
/// those outside it.
fn clip_range(frame: &mut Vec<Instance>, start: usize, top: f32, bottom: f32) {
    let mut index = start;
    for position in start..frame.len() {
        if let Some(clipped) = clip_vertical(frame[position], top, bottom) {
            frame[index] = clipped;
            index += 1;
        }
    }
    frame.truncate(index);
}

/// Whether the other cells of a scaled text block starting at `x` are still in place on this row.
fn multicell_intact(row: &Row, x: usize, size: &TextSize, colors: &ColorContext<'_>) -> bool {
    (1..size.cells().0).all(|dx| {
        row.cells.get(x + dx).is_some_and(|cell| {
            colors.extended(cell.extended).size.is_some_and(|s| usize::from(s.dx) == dx && s.dy == 0)
        })
    })
}

#[derive(Copy, Clone)]
struct GlyphEntry {
    format: GlyphFormat,
    x: u32,
    y: u32,
    width: u32,
    height: u32,
    left: i32,
    top: i32,
}

#[derive(Default, PartialEq)]
struct RowInstances {
    background: Vec<Instance>,
    foreground: Vec<Instance>,
}

/// Text collected for one shaping call: same face and style, no gaps.
#[derive(Default)]
struct Run {
    active: bool,
    face: u32,
    style: Option<Style>,
    text: String,
    /// Byte offset in `text`, column, cell width.
    cells: Vec<(u32, usize, u8)>,
    /// The cursor sits on the last cell. The next cell starts a new run so
    /// ligatures never span the cursor.
    split_after: bool,
    /// Shaped right to left.
    rtl: bool,
}

/// Colors needed to resolve cells.
struct ColorContext<'a> {
    palette: &'a Palette,
    theme: &'a Theme,
    reverse: bool,
    srgb: bool,
    blink_off: bool,
    selection: Option<SelectionRange>,
    extended: &'a [Extended],
}

impl ColorContext<'_> {
    #[inline]
    fn extended(&self, id: u16) -> &Extended {
        self.extended.get(usize::from(id)).unwrap_or(&Extended::DEFAULT)
    }

    fn rgba(&self, color: [u8; 3]) -> [f32; 4] {
        to_rgba(color, self.srgb)
    }

    #[inline]
    fn rgba_u16(&self, color: [u8; 3]) -> [u16; 4] {
        pack_rgb(color, u16::MAX, self.srgb)
    }

    /// Foreground color and, when it differs from the window background, background color.
    #[inline]
    fn cell(&self, cell: &Cell, selected: bool) -> ([u16; 4], Option<[u16; 4]>) {
        let palette = self.palette;
        let fg_color = match cell.fg.kind() {
            ColorKind::Indexed(i) if i < 8 && self.theme.bold_is_bright && cell.flags.contains(Flags::BOLD) => {
                Color::indexed(i + 8)
            }
            _ => cell.fg,
        };
        let mut fg = palette.resolve(fg_color, palette.foreground);
        let mut bg = palette.resolve(cell.bg, palette.background);
        let inverse = cell.flags.contains(Flags::INVERSE) != self.reverse;
        if inverse {
            std::mem::swap(&mut fg, &mut bg);
        }
        if cell.flags.contains(Flags::DIM) {
            fg = fg.map(|c| (u16::from(c) * 2 / 3) as u8);
        }
        let mut show_background = inverse || !cell.bg.is_default();
        if selected {
            bg = self.theme.selection_background;
            show_background = true;
            if let Some(color) = self.theme.selection_foreground {
                fg = color;
            }
        }
        if self.theme.minimum_contrast > 1.0 && !cell.flags.contains(Flags::HIDDEN) {
            fg = ensure_contrast(fg, bg, self.theme.minimum_contrast);
        }
        let alpha = if cell.flags.contains(Flags::BLINK) && self.blink_off { 13107 } else { u16::MAX };
        let fg_rgba = pack_rgb(fg, alpha, self.srgb);
        (fg_rgba, show_background.then(|| self.rgba_u16(bg)))
    }
}

/// Relative luminance (WCAG 2.x) of an sRGB color.
fn luminance(color: [u8; 3]) -> f32 {
    let linear = to_rgba(color, true);
    0.2126 * linear[0] + 0.7152 * linear[1] + 0.0722 * linear[2]
}

fn contrast_ratio(l1: f32, l2: f32) -> f32 {
    let (light, dark) = if l1 >= l2 { (l1, l2) } else { (l2, l1) };
    (light + 0.05) / (dark + 0.05)
}

fn linear_to_srgb_byte(v: f32) -> u8 {
    let v = v.clamp(0.0, 1.0);
    let srgb = if v <= 0.0031308 { v * 12.92 } else { 1.055 * v.powf(1.0 / 2.4) - 0.055 };
    (srgb * 255.0).round().clamp(0.0, 255.0) as u8
}

/// Nudges `fg` toward white or black in linear RGB until its WCAG contrast
/// ratio against `bg` reaches at least `min_ratio`.
pub fn ensure_contrast(fg: [u8; 3], bg: [u8; 3], min_ratio: f32) -> [u8; 3] {
    if min_ratio <= 1.0 {
        return fg;
    }
    let bg_l = luminance(bg);
    let fg_l = luminance(fg);
    if contrast_ratio(fg_l, bg_l) >= min_ratio {
        return fg;
    }
    let toward_white = contrast_ratio(1.0, bg_l) >= contrast_ratio(0.0, bg_l);
    let target = if toward_white { 1.0f32 } else { 0.0f32 };
    let fg_lin = to_rgba(fg, true);
    let (mut lo, mut hi) = (0.0f32, 1.0f32);
    let mut best = [target as u8 * 255; 3];
    for _ in 0..8 {
        let mid = (lo + hi) * 0.5;
        let cand = [
            linear_to_srgb_byte(fg_lin[0] + (target - fg_lin[0]) * mid),
            linear_to_srgb_byte(fg_lin[1] + (target - fg_lin[1]) * mid),
            linear_to_srgb_byte(fg_lin[2] + (target - fg_lin[2]) * mid),
        ];
        if contrast_ratio(luminance(cand), bg_l) >= min_ratio {
            best = cand;
            hi = mid;
        } else {
            lo = mid;
        }
    }
    best
}

pub fn to_rgba(color: [u8; 3], srgb: bool) -> [f32; 4] {
    // Every cell's colors pass through here; three `powf` per color showed up
    // as a large part of building a row.
    static LINEAR: std::sync::LazyLock<[f32; 256]> =
        std::sync::LazyLock::new(|| std::array::from_fn(|c| channel(c as u8, true)));
    let channel = |c: u8| if srgb { LINEAR[usize::from(c)] } else { channel(c, false) };
    [channel(color[0]), channel(color[1]), channel(color[2]), 1.0]
}

/// One color channel as the shader expects it: linear for an sRGB surface.
fn channel(c: u8, srgb: bool) -> f32 {
    let v = f32::from(c) / 255.0;
    if !srgb {
        v
    } else if v <= 0.04045 {
        v / 12.92
    } else {
        ((v + 0.055) / 1.055).powf(2.4)
    }
}

pub struct CellPipeline {
    pipeline: wgpu::RenderPipeline,
    bind_group_layout: wgpu::BindGroupLayout,
    bind_group: wgpu::BindGroup,
    uniform_buffer: wgpu::Buffer,
    instance_buffer: wgpu::Buffer,
    instance_buffer_cap: usize,
    mask_atlas: Atlas,
    color_atlas: Atlas,
    max_atlas_size: u32,
    atlas_full: Option<GlyphFormat>,
    glyphs: HashMap<GlyphSource, Option<GlyphEntry>>,
    /// Direct ASCII atlas lookup tables per primary style, synced with `FontSystem::ascii_generation`.
    ascii_generation: u64,
    ascii_entries: [[Option<GlyphEntry>; 96]; 4],
    /// Two-generation shaping cache to avoid cliff-evicting hot runs on streaming output.
    shape_cache: HashMap<u32, HashMap<String, Vec<ShapedGlyph>>>,
    shape_cache_prev: HashMap<u32, HashMap<String, Vec<ShapedGlyph>>>,
    shape_cache_len: usize,
    rows: Vec<RowInstances>,
    /// Instances of the row above the viewport, drawn while the grid is scrolled
    /// by part of a line.
    overscan: RowInstances,
    /// Content hash of the currently cached `overscan` row.
    overscan_key: Option<u64>,
    /// How far down the grid is drawn, in pixels, between none and one cell:
    /// smooth scrolling sits the viewport between two lines.
    scroll_offset: f32,
    /// Where the instances live in the GPU buffer.
    layout: Slots,
    /// Consecutive frames where row slot capacity far exceeded actual usage.
    shrink_frames: u32,
    /// Total background quads across all rows in the current frame (0 skips bg row draws).
    row_bg_quads: usize,
    /// The layout changed: every slot must be written to its new offset.
    relayout: bool,
    /// Ring position of row 0: row `y` is drawn from slot `1 + (y + ring) % rows`.
    ring: usize,
    /// Slots whose instances changed since the last upload.
    dirty: Vec<bool>,
    /// The overscan slot holds the row above the viewport.
    overscan_shown: bool,
    /// Smooth scroll offset of the frame: zero unless the overscan row shows.
    scroll: f32,
    /// A row built this frame, swapped with the one it replaces when they differ.
    spare: RowInstances,
    /// Cursor quads, and quads above the text: overlays, scrollbar, glow line, flash.
    cursor_quads: Vec<Instance>,
    above: Vec<Instance>,
    /// What was last written to the GPU besides the row slots.
    uploaded_cursor: Vec<Instance>,
    uploaded_above: Vec<Instance>,
    uploaded_uniforms: Uniforms,
    /// Quads in the frame, and how many of them are backgrounds and cursor.
    counts: (usize, usize),
    scratch: Vec<Instance>,
    uniforms: Uniforms,
    metrics: CellMetrics,
    padding: [f32; 2],
    full_rebuild: bool,
    last_cursor: Option<(usize, usize)>,
    selection: Option<SelectionRange>,
    palette_generation: u64,
    reverse: bool,
    blink_epoch: Instant,
    text_blink_off: bool,
    has_blinking_cells: bool,
    /// Per-row cache of whether any cell in that row carries `Flags::BLINK`.
    row_blinks: Vec<bool>,
    cursor_rect: [f32; 4],
    cursor_hidden: bool,
    cursor_alpha: f32,
    cursor_smooth_ms: u32,
    cursor_beam_width: f32,
    cursor_underline_height: f32,
    cursor_snap: bool,
    cursor_snap_scroll: bool,
    cursor_was_hidden: bool,
    cursor_last_cell: Option<(usize, usize)>,
    last_prompt_line: Option<i64>,
    cursor_draw_base: Option<[f32; 4]>,
    cursor_anim: Option<(u32, [f32; 4], [f32; 4])>,
    last_cursor_shape: Option<CursorShape>,
    link_highlight: Option<LinkHighlight>,
    /// Instances of recently built rows, keyed by row content, reused when content scrolls.
    row_cache: HashMap<u64, RowInstances>,
    clear_row_cache: bool,
    overlays: Vec<Overlay>,
    scrollbar: Option<Scrollbar>,
    glow_line: Option<GlowLine>,
    progress_bar: Vec<Streak>,
    /// Strength of the fades at the top and bottom edges of the grid, 0 to 1.
    edge_fade: [f32; 2],
    exit_marks: bool,
    command_dividers: bool,
    command_highlight: bool,
    search_highlights: Vec<SelectionRange>,
    search_current: Option<SelectionRange>,
    jump_pulse: Option<JumpPulse>,
    secure_input: bool,
    /// Card rectangle `(top_row, left_col, width_cells, height_cells)` for backdrop & padlock.
    secure_card: Option<(usize, usize, usize, usize)>,
    overlay_instances: RowInstances,
    bidi: bool,
    flash: f32,
    /// How long new glyphs fade in, in milliseconds. 0 shows them at once.
    fade_in: u32,
    /// Whether glyphs that appear in the next frames fade in.
    fade_allowed: bool,
    /// Milliseconds since the renderer started, set before building and drawing.
    clock: u32,
    /// The clock when the last glyph that fades in appeared.
    last_birth: Option<u32>,
    /// The grid showed history in the last frame.
    was_scrolled_back: bool,
    /// Glyphs of a row before it changed, by position and atlas place, with when they appeared.
    births: HashMap<[u32; 6], u32>,
    /// Columns of a row that showed a glyph before it changed.
    occupied: Vec<bool>,
    // Scratch buffers reused across rows.
    foreground: Vec<[u16; 4]>,
    run: Run,
    shaped: Vec<ShapedGlyph>,
    /// Cached cursor row BiDi visual column to avoid re-running BiDi on idle/blink frames.
    cursor_bidi_cache: Option<(u64, Option<Vec<usize>>)>,
}

impl CellPipeline {
    pub fn new(
        device: &wgpu::Device,
        format: wgpu::TextureFormat,
        metrics: CellMetrics,
        padding: [f32; 2],
        cache: Option<&wgpu::PipelineCache>,
    ) -> Self {
        let shader = device.create_shader_module(wgpu::include_wgsl!("cells.wgsl"));
        let texture_entry = |binding| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Texture {
                sample_type: wgpu::TextureSampleType::Float { filterable: false },
                view_dimension: wgpu::TextureViewDimension::D2,
                multisampled: false,
            },
            count: None,
        };
        let bind_group_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("cells"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                texture_entry(1),
                texture_entry(2),
            ],
        });
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("cells"),
            bind_group_layouts: &[Some(&bind_group_layout)],
            immediate_size: 0,
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("cells"),
            layout: Some(&layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_main"),
                compilation_options: Default::default(),
                buffers: &[Some(wgpu::VertexBufferLayout {
                    array_stride: size_of::<Instance>() as u64,
                    step_mode: wgpu::VertexStepMode::Instance,
                    attributes: &INSTANCE_ATTRIBUTES,
                })],
            },
            primitive: wgpu::PrimitiveState { topology: wgpu::PrimitiveTopology::TriangleStrip, ..Default::default() },
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_main"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            multiview_mask: None,
            cache,
        });
        let uniform_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("cell uniforms"),
            size: size_of::<Uniforms>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let mask_atlas = Atlas::new(device, "mask atlas", wgpu::TextureFormat::R8Unorm, INITIAL_MASK_ATLAS_SIZE);
        let color_atlas = Atlas::new(device, "color atlas", wgpu::TextureFormat::Rgba8Unorm, INITIAL_COLOR_ATLAS_SIZE);
        let bind_group = create_bind_group(device, &bind_group_layout, &uniform_buffer, &mask_atlas, &color_atlas);
        Self {
            pipeline,
            bind_group_layout,
            bind_group,
            uniform_buffer,
            instance_buffer: create_instance_buffer(device, 0),
            instance_buffer_cap: 1,
            mask_atlas,
            color_atlas,
            max_atlas_size: device.limits().max_texture_dimension_2d.min(8192),
            atlas_full: None,
            glyphs: HashMap::default(),
            ascii_generation: 0,
            ascii_entries: [[None; 96]; 4],
            shape_cache: HashMap::default(),
            shape_cache_prev: HashMap::default(),
            shape_cache_len: 0,
            rows: Vec::new(),
            overscan: RowInstances::default(),
            overscan_key: None,
            scroll_offset: 0.0,
            layout: Slots::default(),
            shrink_frames: 0,
            row_bg_quads: 0,
            relayout: false,
            ring: 0,
            dirty: Vec::new(),
            overscan_shown: false,
            scroll: 0.0,
            spare: RowInstances::default(),
            cursor_quads: Vec::new(),
            above: Vec::new(),
            uploaded_cursor: Vec::new(),
            uploaded_above: Vec::new(),
            uploaded_uniforms: Uniforms::zeroed(),
            counts: (0, 0),
            scratch: Vec::new(),
            uniforms: Uniforms::zeroed(),
            metrics,
            padding,
            full_rebuild: true,
            last_cursor: None,
            selection: None,
            palette_generation: u64::MAX,
            reverse: false,
            blink_epoch: Instant::now(),
            text_blink_off: false,
            has_blinking_cells: false,
            row_blinks: Vec::new(),
            cursor_rect: [0.0; 4],
            cursor_hidden: false,
            cursor_alpha: 1.0,
            cursor_smooth_ms: 0,
            cursor_beam_width: 0.0,
            cursor_underline_height: 0.0,
            cursor_snap: true,
            cursor_snap_scroll: false,
            cursor_was_hidden: true,
            cursor_last_cell: None,
            last_prompt_line: None,
            cursor_draw_base: None,
            cursor_anim: None,
            last_cursor_shape: None,
            link_highlight: None,
            row_cache: HashMap::default(),
            clear_row_cache: false,
            overlays: Vec::new(),
            scrollbar: None,
            glow_line: None,
            progress_bar: Vec::new(),
            edge_fade: [0.0; 2],
            exit_marks: true,
            command_dividers: false,
            command_highlight: true,
            search_highlights: Vec::new(),
            search_current: None,
            jump_pulse: None,
            secure_input: false,
            secure_card: None,
            overlay_instances: RowInstances::default(),
            bidi: true,
            flash: 0.0,
            fade_in: 0,
            fade_allowed: false,
            clock: 1,
            last_birth: None,
            was_scrolled_back: false,
            births: HashMap::default(),
            occupied: Vec::new(),
            foreground: Vec::new(),
            run: Run::default(),
            shaped: Vec::new(),
            cursor_bidi_cache: None,
        }
    }

    pub fn metrics(&self) -> CellMetrics {
        self.metrics
    }

    pub fn padding(&self) -> [f32; 2] {
        self.padding
    }

    /// Moves the grid without touching the glyph or row caches: both `padding[0]`
    /// and `padding[1]` are applied in the vertex shader via `u.grid`.
    pub fn set_padding(&mut self, padding: [f32; 2]) {
        self.padding = padding;
    }

    /// Cursor rectangle of the last frame in pixels: x, y, width, height.
    pub fn cursor_rect(&self) -> [f32; 4] {
        self.cursor_rect
    }

    /// Draws the grid `pixels` lower, between none and one cell down, for a
    /// viewport scrolled by part of a line.
    pub fn set_scroll_offset(&mut self, pixels: f32) {
        self.scroll_offset = pixels.clamp(0.0, self.metrics.height as f32);
    }

    pub fn scroll_offset(&self) -> f32 {
        self.scroll_offset
    }

    pub fn set_metrics(&mut self, device: &wgpu::Device, metrics: CellMetrics, padding: [f32; 2]) {
        self.metrics = metrics;
        self.padding = padding;
        self.glyphs.clear();
        self.ascii_entries = [[None; 96]; 4];
        self.shape_cache.clear();
        self.shape_cache_prev.clear();
        self.shape_cache_len = 0;
        self.overscan_key = None;
        self.cursor_bidi_cache = None;
        let (mask, color) = (self.mask_atlas.size(), self.color_atlas.size());
        self.mask_atlas.reset(device, mask);
        self.color_atlas.reset(device, color);
        self.rebind(device);
        self.full_rebuild = true;
        self.clear_row_cache = true;
    }

    /// Releases transient row and shaping caches when the window is occluded.
    pub fn trim_caches(&mut self) {
        self.row_cache.clear();
        self.row_cache.shrink_to_fit();
        self.shape_cache.clear();
        self.shape_cache.shrink_to_fit();
        self.shape_cache_prev.clear();
        self.shape_cache_prev.shrink_to_fit();
        self.shape_cache_len = 0;
        self.overscan_key = None;
        self.cursor_bidi_cache = None;
    }

    pub fn invalidate(&mut self) {
        self.full_rebuild = true;
        self.clear_row_cache = true;
        self.overscan_key = None;
        self.cursor_bidi_cache = None;
    }

    pub fn set_cursor_hidden(&mut self, hidden: bool) {
        self.cursor_hidden = hidden;
    }

    pub fn set_cursor_alpha(&mut self, alpha: f32) {
        self.cursor_alpha = alpha.clamp(0.0, 1.0);
    }

    pub fn set_cursor_style(&mut self, smooth_ms: u32, beam_width: f32, underline_height: f32) {
        self.cursor_smooth_ms = smooth_ms;
        self.cursor_beam_width = beam_width.max(0.0);
        self.cursor_underline_height = underline_height.max(0.0);
        if smooth_ms == 0 {
            self.cursor_anim = None;
        }
    }

    pub fn set_cursor_snap(&mut self, snap: bool) {
        self.cursor_snap = snap;
    }

    pub fn is_animating(&self) -> bool {
        self.cursor_anim.is_some() || self.jump_pulse.is_some()
    }

    /// Next instant SGR blink (`5`/`6`) toggles visibility, if any visible cell blinks.
    pub fn next_blink_wake(&self, now: Instant) -> Option<Instant> {
        if !self.has_blinking_cells {
            return None;
        }
        const BLINK_MS: u128 = 530;
        let phase = now.saturating_duration_since(self.blink_epoch).as_millis() / BLINK_MS;
        Some(self.blink_epoch + std::time::Duration::from_millis(((phase + 1) * BLINK_MS) as u64))
    }

    pub fn set_link_highlight(&mut self, highlight: Option<LinkHighlight>) {
        if highlight != self.link_highlight {
            self.link_highlight = highlight;
            self.full_rebuild = true;
        }
    }

    pub fn set_overlays(&mut self, overlays: Vec<Overlay>) {
        self.overlays = overlays;
    }

    /// Reorders rows with right-to-left text for display (Unicode bidirectional algorithm).
    pub fn set_bidi(&mut self, enabled: bool) {
        if enabled != self.bidi {
            self.bidi = enabled;
            self.invalidate();
        }
    }

    pub fn set_flash(&mut self, strength: f32) {
        self.flash = strength.clamp(0.0, 1.0);
    }

    pub fn set_scrollbar(&mut self, scrollbar: Option<Scrollbar>) {
        self.scrollbar = scrollbar;
    }

    pub fn set_glow_line(&mut self, line: Option<GlowLine>) {
        self.glow_line = line;
    }

    pub fn set_progress_bar(&mut self, streaks: &[Streak]) {
        self.progress_bar.clear();
        self.progress_bar.extend_from_slice(streaks);
    }

    /// Glyphs that appear fade in over `ms` milliseconds while `allowed`.
    pub fn set_fade_in(&mut self, ms: u32, allowed: bool) {
        self.fade_in = ms;
        self.fade_allowed = allowed && ms > 0;
    }

    /// Sets the clock new glyphs are stamped with and fades are drawn at.
    pub fn set_clock(&mut self, ms: u32) {
        // 0 marks glyphs that do not fade.
        self.clock = ms.max(1);
    }

    /// Whether a glyph is still fading in.
    pub fn is_fading(&self) -> bool {
        self.last_birth.is_some_and(|born| self.clock.wrapping_sub(born) < self.fade_in)
    }

    /// The clock the shader draws fades at. Once every fade is over it stays put,
    /// so frames that change nothing else upload nothing.
    fn fade_clock(&self) -> u32 {
        match self.last_birth {
            Some(born) if self.is_fading() => self.clock.max(born),
            Some(born) => born.wrapping_add(self.fade_in),
            None => 0,
        }
    }

    pub fn set_edge_fade(&mut self, top: f32, bottom: f32) {
        self.edge_fade = [top.clamp(0.0, 1.0), bottom.clamp(0.0, 1.0)];
    }

    pub fn set_exit_marks(&mut self, enabled: bool) {
        self.exit_marks = enabled;
    }

    pub fn set_command_dividers(&mut self, enabled: bool) {
        self.command_dividers = enabled;
    }

    pub fn set_command_highlight(&mut self, enabled: bool) {
        self.command_highlight = enabled;
    }

    pub fn set_search_highlights(&mut self, highlights: Vec<SelectionRange>, current: Option<SelectionRange>) {
        self.search_highlights = highlights;
        self.search_current = current;
    }

    pub fn trigger_jump_pulse(&mut self, line: i64, cols: Option<(usize, usize)>) {
        self.jump_pulse = Some(JumpPulse { start_ms: self.clock, line, cols });
    }

    /// Shows the secure input cursor tint and optional card `(row, col, width, height)`.
    pub fn set_secure_input(&mut self, active: bool, card: Option<(usize, usize, usize, usize)>) {
        self.secure_input = active;
        self.secure_card = if active { card } else { None };
    }

    fn rebind(&mut self, device: &wgpu::Device) {
        self.bind_group = create_bind_group(
            device,
            &self.bind_group_layout,
            &self.uniform_buffer,
            &self.mask_atlas,
            &self.color_atlas,
        );
    }

    #[allow(clippy::too_many_arguments)]
    pub fn prepare(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        snapshot: &Snapshot,
        fonts: &mut FontSystem,
        theme: &Theme,
        focused: bool,
        srgb: bool,
        viewport: [f32; 2],
    ) {
        self.follow_shift(snapshot);
        for _ in 0..4 {
            self.atlas_full = None;
            self.build(device, queue, snapshot, fonts, theme, focused, srgb, viewport);
            let Some(format) = self.atlas_full else { break };
            self.reset_full_atlas(device, format);
        }
    }

    /// Moves row instances with rows the snapshot says scrolled, so only the
    /// rows that changed are built again. Handles full-screen scrolls (both up
    /// and down in history) in O(1) via ring rotation, and partial vertical
    /// `DECSTBM` scroll regions (such as tmux above its status bar).
    fn follow_shift(&mut self, snapshot: &Snapshot) {
        if self.rows.len() != snapshot.rows() || self.full_rebuild {
            return;
        }
        let rows = self.rows.len();
        let shift = snapshot.shift;
        if shift > 0 {
            self.rows.rotate_left(shift);
            if self.row_blinks.len() == rows {
                self.row_blinks.rotate_left(shift);
            }
            self.ring = (self.ring + shift) % rows;
            // The row the cursor was drawn in moved too, or left the screen.
            self.last_cursor = self.last_cursor.and_then(|(row, col)| Some((row.checked_sub(shift)?, col)));
            self.cursor_snap_scroll = true;
            return;
        }
        if let Some((top, bottom, delta)) = snapshot.region_shift
            && delta != 0
            && top < bottom
            && bottom < rows
        {
            let rshift = delta.unsigned_abs();
            if rshift >= bottom + 1 - top {
                return;
            }
            // Full-screen downward shift (e.g. scrolling up into history): rotate the GPU
            // ring backwards so unchanged rows need zero GPU re-uploads.
            if top == 0 && bottom + 1 == rows && delta < 0 {
                self.rows.rotate_right(rshift);
                if self.row_blinks.len() == rows {
                    self.row_blinks.rotate_right(rshift);
                }
                self.ring = (self.ring + rows - rshift) % rows;
                self.last_cursor = shift_cursor_in_region(self.last_cursor, top, bottom, delta);
                self.cursor_snap_scroll = true;
                return;
            }
            if delta > 0 {
                self.rows[top..=bottom].rotate_left(rshift);
                if self.row_blinks.len() == rows {
                    self.row_blinks[top..=bottom].rotate_left(rshift);
                }
            } else {
                self.rows[top..=bottom].rotate_right(rshift);
                if self.row_blinks.len() == rows {
                    self.row_blinks[top..=bottom].rotate_right(rshift);
                }
            }
            // Existing row instances moved to new screen rows without re-shaping;
            // mark their GPU slots dirty so they upload at their new positions.
            let dirty_len = self.dirty.len();
            for y in top..=bottom {
                let slot = self.slot(y);
                if slot < dirty_len {
                    self.dirty[slot] = true;
                }
            }
            self.last_cursor = shift_cursor_in_region(self.last_cursor, top, bottom, delta);
            self.cursor_snap_scroll = true;
        }
    }

    /// Fallback only when an atlas already reached `max_atlas_size` and cannot grow further.
    fn reset_full_atlas(&mut self, device: &wgpu::Device, format: GlyphFormat) {
        let max = self.max_atlas_size;
        let atlas = match format {
            GlyphFormat::Mask => &mut self.mask_atlas,
            GlyphFormat::Color => &mut self.color_atlas,
        };
        let size = (atlas.size() * 2).min(max);
        log::debug!("{format:?} atlas full at max size, resetting at {size}px");
        atlas.reset(device, size);
        self.glyphs.retain(|_, entry| entry.is_none_or(|e| e.format != format));
        if format == GlyphFormat::Mask {
            self.ascii_entries = [[None; 96]; 4];
        }
        self.overscan_key = None;
        self.rebind(device);
        self.full_rebuild = true;
        self.clear_row_cache = true;
    }

    #[allow(clippy::too_many_arguments)]
    fn build(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        snapshot: &Snapshot,
        fonts: &mut FontSystem,
        theme: &Theme,
        focused: bool,
        srgb: bool,
        viewport: [f32; 2],
    ) {
        let ascii_gen = fonts.ascii_generation();
        if ascii_gen != self.ascii_generation {
            self.ascii_generation = ascii_gen;
            self.ascii_entries = [[None; 96]; 4];
        }
        let rows = snapshot.rows();
        if self.rows.len() != rows {
            self.rows.resize_with(rows, RowInstances::default);
            self.row_blinks.resize(rows, false);
            self.ring = 0;
            self.full_rebuild = true;
        }
        if self.row_blinks.len() != rows {
            self.row_blinks.resize(rows, false);
        }
        self.dirty.resize(rows + 1, false);
        if snapshot.palette_generation != self.palette_generation {
            self.palette_generation = snapshot.palette_generation;
            self.full_rebuild = true;
            self.clear_row_cache = true;
            self.overscan_key = None;
        }
        if snapshot.selection != self.selection {
            self.selection = snapshot.selection;
            self.full_rebuild = true;
        }
        let reverse = snapshot.modes().contains(Modes::REVERSE_VIDEO);
        if reverse != self.reverse {
            self.reverse = reverse;
            self.full_rebuild = true;
            self.clear_row_cache = true;
            self.overscan_key = None;
        }
        let cursor = snapshot.cursor();
        let cursor_cell = (cursor.visible && snapshot.display_offset == 0).then_some((cursor.row, cursor.col));
        let moved = cursor_cell != self.last_cursor;
        let (old_row, new_row) = (self.last_cursor.map(|c| c.0), cursor_cell.map(|c| c.0));

        let blink_off = (self.blink_epoch.elapsed().as_millis() / 530) % 2 == 1;
        let blink_toggled = blink_off != self.text_blink_off;
        self.text_blink_off = blink_off;
        let mut any_blink = false;

        let colors = ColorContext {
            palette: &snapshot.palette,
            theme,
            reverse,
            srgb,
            blink_off,
            selection: snapshot.selection,
            extended: &snapshot.extended,
        };
        if self.clear_row_cache || self.row_cache.len() > rows * 2 + 64 {
            self.row_cache.clear();
            self.clear_row_cache = false;
        }
        // Text streaming in fades in. Not when everything is drawn again, nor when the
        // view scrolls through history, nor for screenfuls of output arriving at once.
        let scrolled_back = snapshot.display_offset != 0;
        let damaged = snapshot.damaged.iter().filter(|&&damaged| damaged).count();
        let fade = self.fade_allowed
            && !self.full_rebuild
            && !scrolled_back
            && !self.was_scrolled_back
            && damaged * 2 <= rows
            && snapshot.shift * 2 < rows
            && snapshot.region_shift.is_none_or(|(_, _, d)| d.unsigned_abs() * 2 < rows);
        // On forward live scrolling, newly printed lines rarely repeat; skipping `row_cache`
        // insertion avoids cloning two Vecs per scrolled line only to wipe the cache moments later.
        let streaming = snapshot.shift > 0 && !scrolled_back;
        self.was_scrolled_back = scrolled_back;
        for y in 0..rows {
            let row = &snapshot.rows[y];
            let row_blinks = if self.full_rebuild || snapshot.damaged[y] {
                let end = row.occupied().min(row.cells.len());
                let blinks = row.cells[..end].iter().any(|c| c.flags.contains(Flags::BLINK));
                self.row_blinks[y] = blinks;
                blinks
            } else {
                self.row_blinks[y]
            };
            any_blink |= row_blinks;
            let cursor_row = moved && (Some(y) == old_row || Some(y) == new_row);
            if !(self.full_rebuild || snapshot.damaged[y] || cursor_row || (row_blinks && blink_toggled)) {
                continue;
            }
            let line = snapshot.line(y);
            let cursor_col = cursor_cell.filter(|c| c.0 == y).map(|c| c.1);
            // Rows touched by a selection, link highlight, or SGR blink depend on more than their cells.
            let highlighted = row_blinks
                || snapshot.selection.is_some_and(|s| (s.start.line..=s.end.line).contains(&line))
                || self
                    .link_highlight
                    .as_ref()
                    .is_some_and(|h| h.id.is_some() || (h.start.line..=h.end.line).contains(&line));
            let key = (!highlighted && !streaming).then(|| row_key(row, cursor_col));
            let mut instances = std::mem::take(&mut self.spare);
            if let Some(cached) = key.and_then(|k| self.row_cache.get(&k)) {
                // Scrolled content: same cells as a row built earlier, reuse its instances.
                instances.background.clone_from(&cached.background);
                instances.foreground.clone_from(&cached.foreground);
            } else {
                instances.background.clear();
                instances.foreground.clear();
                self.build_row(device, queue, row, line, cursor_col, &colors, fonts, &mut instances);
                if let Some(key) = key {
                    let copy = RowInstances {
                        background: instances.background.clone(),
                        foreground: instances.foreground.clone(),
                    };
                    self.row_cache.insert(key, copy);
                }
            }
            if fade {
                self.stamp_births(&mut instances.foreground, y);
            }
            // A row built the same as before keeps its slot as it is.
            if instances != self.rows[y] {
                std::mem::swap(&mut self.rows[y], &mut instances);
                let slot = self.slot(y);
                self.dirty[slot] = true;
            }
            self.spare = instances;
        }
        self.has_blinking_cells = any_blink;
        self.full_rebuild = false;
        self.last_cursor = cursor_cell;

        // The row above the viewport shows through while the grid sits between two lines.
        // GPU scissor clipping handles smooth-scroll edges, so the overscan slot only rebuilds
        // and uploads when its row content actually changes.
        let scroll = if snapshot.overscan.is_some() { self.scroll_offset } else { 0.0 };
        if let Some(row) = &snapshot.overscan {
            let key = row_key(row, None);
            if self.overscan_key != Some(key) {
                let mut instances = std::mem::take(&mut self.overscan);
                if let Some(cached) = self.row_cache.get(&key) {
                    instances.background.clone_from(&cached.background);
                    instances.foreground.clone_from(&cached.foreground);
                } else {
                    instances.background.clear();
                    instances.foreground.clear();
                    self.build_row(device, queue, row, snapshot.overscan_line(), None, &colors, fonts, &mut instances);
                    self.row_cache.insert(
                        key,
                        RowInstances {
                            background: instances.background.clone(),
                            foreground: instances.foreground.clone(),
                        },
                    );
                }
                self.overscan = instances;
                self.overscan_key = Some(key);
                self.dirty[0] = true;
            }
        } else if self.overscan_key.is_some() {
            self.overscan.background.clear();
            self.overscan.foreground.clear();
            self.overscan_key = None;
            self.dirty[0] = true;
        }

        let cell_h = self.metrics.height as f32;
        let padding_top = self.padding[1];
        let (top, bottom) = (padding_top, padding_top + rows as f32 * cell_h);
        let row_offset = |y: usize| padding_top + (y as f32 * cell_h) + scroll;
        self.scroll = scroll;
        if (scroll > 0.0) != self.overscan_shown {
            self.overscan_shown = scroll > 0.0;
            if self.overscan_shown {
                self.dirty[0] = true;
            }
        }

        self.cursor_quads.clear();
        let top_line = snapshot.top_line;
        let last_line = top_line + rows as i64 - 1;
        let cell_w = self.metrics.width as f32;
        let left = self.padding[0];
        let grid_width = snapshot.cols as f32 * cell_w;

        if !snapshot.alt_screen && snapshot.cols > 0 && !snapshot.command_marks.is_empty() {
            if self.command_highlight
                && let Some(sel) = snapshot.selection
                && (self.search_highlights.is_empty() || sel.start.line != sel.end.line)
                && let Some(mark) = snapshot.command_marks.iter().find(|mark| {
                    let block_end = mark.output_end.unwrap_or(last_line);
                    sel.start.line <= block_end && sel.end.line >= mark.prompt
                })
            {
                let block_end = mark.output_end.unwrap_or(last_line);
                let first = mark.prompt.max(top_line);
                let last = block_end.min(last_line);
                if last >= first {
                    let y = top + (first - top_line) as f32 * cell_h + scroll;
                    let height = (last - first + 1) as f32 * cell_h;
                    let mut tint = colors.rgba(colors.palette.foreground);
                    tint[3] = 0.045;
                    self.cursor_quads.push(rounded(left, y, grid_width, height, 4.0, pack_color(tint)));
                }
            }
            if self.command_dividers {
                let mut divider = colors.rgba(colors.palette.foreground);
                divider[3] = 0.07;
                for (i, mark) in snapshot.command_marks.iter().enumerate() {
                    if !should_draw_command_divider(
                        mark.prompt,
                        snapshot.command_marks.get(i + 1).map(|m| m.prompt),
                        top_line,
                        last_line,
                    ) {
                        continue;
                    }
                    let y = (top + (mark.prompt - top_line) as f32 * cell_h + scroll).round() - 1.0;
                    self.cursor_quads.push(solid(left, y, grid_width, 1.0, pack_color(divider)));
                }
            }
        }

        if !self.search_highlights.is_empty() && snapshot.cols > 0 {
            let max_col = snapshot.cols - 1;
            let pad_x = (cell_w * 0.12).min(2.0);
            let pad_y = (cell_h * 0.08).min(1.5);
            let pill_h = (cell_h - 2.0 * pad_y).max(1.0);
            let radius = (pill_h * 0.35).min(5.0);
            for range in &self.search_highlights {
                let is_current = self.search_current == Some(*range);
                let mut color = colors.rgba(colors.palette.colors[11]);
                color[3] = if is_current { 0.52 } else { 0.26 };
                let packed = pack_color(color);
                let first = range.start.line.max(top_line);
                let last = range.end.line.min(last_line);
                for line in first..=last {
                    let y = top + (line - top_line) as f32 * cell_h + scroll + pad_y;
                    let c0 = if line == range.start.line { range.start.col.min(max_col) } else { 0 };
                    let c1 = if line == range.end.line { range.end.col.min(max_col) } else { max_col };
                    if c1 >= c0 {
                        let x = left + c0 as f32 * cell_w - pad_x;
                        let width = (c1 - c0 + 1) as f32 * cell_w + 2.0 * pad_x;
                        self.cursor_quads.push(rounded(x, y, width, pill_h, radius, packed));
                    }
                }
            }
        }
        if let Some(pulse) = self.jump_pulse {
            let elapsed = self.clock.wrapping_sub(pulse.start_ms);
            if elapsed >= JUMP_PULSE_MS {
                self.jump_pulse = None;
            } else if snapshot.cols > 0 && (top_line..=last_line).contains(&pulse.line) {
                let t = elapsed as f32 / JUMP_PULSE_MS as f32;
                let mut color = colors.rgba(colors.palette.cursor);
                color[3] = (1.0 - t) * (1.0 - t) * 0.30;
                let y = top + (pulse.line - top_line) as f32 * cell_h + scroll;
                let (x, width) = match pulse.cols {
                    Some((c0, c1)) => {
                        let max_col = snapshot.cols - 1;
                        let (c0, c1) = (c0.min(max_col), c1.min(max_col));
                        let pad = (cell_w * 0.25).min(4.0);
                        (left + c0 as f32 * cell_w - pad, (c1.saturating_sub(c0) + 1) as f32 * cell_w + 2.0 * pad)
                    }
                    None => (left, grid_width),
                };
                self.cursor_quads.push(rounded(x, y, width, cell_h, (cell_h * 0.25).min(6.0), pack_color(color)));
            }
        }
        let cursor_rect = self.push_cursor(snapshot, &colors, focused);
        if scroll > 0.0 {
            clip_range(&mut self.cursor_quads, 0, top, bottom);
        }

        self.above.clear();
        if self.exit_marks && !snapshot.exit_marks.is_empty() && !snapshot.alt_screen {
            let width = (self.padding[0] * 0.4).clamp(2.0, 4.0);
            let x = (self.padding[0] * 0.25).clamp(0.0, (self.padding[0] - width).max(0.0));
            let mark_height = (cell_h * 0.72).max(2.0);
            let mark_inset = (cell_h - mark_height) * 0.5;
            let top_line = snapshot.top_line;
            let start_idx = self.above.len();
            for &(line, code) in &snapshot.exit_marks {
                let row = line - top_line;
                if row < -1 || row >= rows as i64 {
                    continue;
                }
                let y = top + row as f32 * cell_h + scroll + mark_inset;
                let mut color = colors.rgba(colors.palette.colors[if code == 0 { 2 } else { 1 }]);
                color[3] = if code == 0 { 0.8 } else { 0.95 };
                self.above.push(solid(x, y, width, mark_height, pack_color(color)));
            }
            if scroll > 0.0 {
                clip_range(&mut self.above, start_idx, top, bottom);
            }
        }
        let pad_x = self.padding[0];
        let shifted = |instance: &Instance, offset: f32| Instance {
            pos: [instance.pos[0] + pad_x, instance.pos[1] + offset],
            ..*instance
        };
        // Text cut off at an edge fades into the background there. Drawn before the
        // overlays and the scrollbar, which stay sharp.
        let [fade_top, fade_bottom] = self.edge_fade;
        let fade_color = colors.rgba(colors.palette.background);
        let active_opacity = if focused { theme.opacity } else { theme.unfocused_opacity };
        let fade_color = pack_color([fade_color[0], fade_color[1], fade_color[2], active_opacity.clamp(0.0, 1.0)]);
        let fade_height = cell_h.min(bottom - top);
        let fade = |y: f32, from: f32, to: f32| Instance {
            pos: [0.0, y],
            size: [viewport[0], fade_height],
            uv: [0.0, from, 0.0, to],
            color: fade_color,
            kind: KIND_FADE,
            born: 0,
        };
        if fade_top > 0.0 && fade_height > 0.0 {
            self.above.push(fade(top, fade_top, 0.0));
        }
        if fade_bottom > 0.0 && fade_height > 0.0 {
            self.above.push(fade(bottom - fade_height, 0.0, fade_bottom));
        }
        if !focused && theme.unfocused_dim > 0.0 {
            let mut dim = colors.rgba(colors.palette.background);
            dim[3] = theme.unfocused_dim.clamp(0.0, 0.8);
            self.above.push(solid(0.0, 0.0, viewport[0], viewport[1], pack_color(dim)));
        }
        if let Some((card_row, card_col, card_w, card_h)) = self.secure_card
            && card_row + card_h <= rows
        {
            // Inset to the centerline of the rounded border so no dark square corners stick out.
            let cell_w = self.metrics.width as f32;
            let x = self.padding[0] + (card_col as f32 + 0.45) * cell_w;
            let y = top + (card_row as f32 + 0.45) * cell_h;
            let w = (card_w as f32 - 0.9) * cell_w;
            let h = (card_h as f32 - 0.9) * cell_h;
            let mut tint = colors.rgba(colors.palette.background);
            tint[3] = 0.82;
            self.above.push(solid(x, y, w.max(0.0), h.max(0.0), pack_color(tint)));
        }
        // Overlays (search bar, IME preedit) are drawn above the terminal text.
        if !self.overlays.is_empty() {
            let overlays = std::mem::take(&mut self.overlays);
            let mut instances = std::mem::take(&mut self.overlay_instances);
            for overlay in &overlays {
                if overlay.row >= rows {
                    continue;
                }
                instances.background.clear();
                instances.foreground.clear();
                let row = overlay_row(overlay, snapshot.cols);
                self.build_row(device, queue, &row, i64::MIN, None, &colors, fonts, &mut instances);
                let offset = row_offset(overlay.row);
                self.above.extend(instances.background.iter().chain(&instances.foreground).map(|i| shifted(i, offset)));
            }
            self.overlay_instances = instances;
            self.overlays = overlays;
        }
        if let Some(bar) = self.scrollbar {
            let [r, g, b, _] = colors.rgba(bar.color);
            self.above.push(Instance {
                pos: [bar.x, bar.y],
                size: [bar.width, bar.height],
                // Corner radius, then the size the shader measures the rounded box in.
                uv: [bar.width / 2.0, 0.0, bar.width, bar.height],
                color: pack_color([r, g, b, bar.alpha]),
                kind: KIND_ROUNDED,
                born: 0,
            });
        }
        if let Some(line) = self.glow_line {
            let [r, g, b, _] = colors.rgba(line.color);
            let color = pack_color([r, g, b, 1.0]);
            let tail = line.tail.max(1.0);
            // Brightness at a distance from the center: 0 where the tail ends, 1 at the head.
            let brightness = |distance: f32| (distance - (line.head - tail)) / tail;
            let height = line.thickness + line.glow;
            let streak = |left: f32, right: f32, left_brightness: f32, right_brightness: f32| Instance {
                pos: [left, line.top],
                size: [right - left, height],
                // The shader runs from one brightness to the other across the streak.
                uv: [left_brightness, line.thickness, right_brightness, line.glow],
                color,
                kind: KIND_GLOW,
                born: 0,
            };
            let near = (line.head - tail).max(0.0);
            let right_far = line.head.min(viewport[0] - line.center);
            if right_far > near {
                self.above.push(streak(
                    line.center + near,
                    line.center + right_far,
                    brightness(near),
                    brightness(right_far),
                ));
            }
            let left_far = line.head.min(line.center);
            if left_far > near {
                self.above.push(streak(
                    line.center - left_far,
                    line.center - near,
                    brightness(left_far),
                    brightness(near),
                ));
            }
        }
        for streak in &self.progress_bar {
            let [r, g, b, _] = colors.rgba(streak.color);
            let (left, right) = (streak.left.max(0.0), streak.right.min(viewport[0]));
            if right > left && streak.alpha > 0.0 {
                self.above.push(Instance {
                    pos: [left, streak.top],
                    size: [right - left, streak.thickness + streak.glow],
                    uv: [streak.brightness[0], streak.thickness, streak.brightness[1], streak.glow],
                    color: pack_color([r, g, b, streak.alpha.min(1.0)]),
                    kind: KIND_GLOW,
                    born: 0,
                });
            }
        }
        if let Some((card_row, card_col, card_w, _)) = self.secure_card
            && card_row + 1 < rows
        {
            let cell_w = self.metrics.width as f32;
            let cx = if card_w <= 6 {
                self.padding[0] + (card_col as f32 + card_w as f32 * 0.5) * cell_w
            } else {
                self.padding[0] + (card_col as f32 + 1.85) * cell_w
            };
            let y = top + (card_row + 1) as f32 * cell_h;
            let lock_color = colors.rgba_u16([0x2e, 0xcc, 0x71]);
            let s = (cell_h * 0.68).max(8.0);
            let cy = y + cell_h * 0.5;
            let bw = (s * 0.78).round().max(6.0);
            let bh = (s * 0.50).round().max(5.0);
            let body_top = cy - bh * 0.14;
            let sh = (s * 0.36).round().max(3.0);
            let sw = (bw * 0.64).round().max(4.0);
            let st = (s * 0.14).round().max(1.5);
            // Shackle (U arch above body).
            self.above.push(solid(cx - sw * 0.5, body_top - sh, sw, st, lock_color));
            self.above.push(solid(cx - sw * 0.5, body_top - sh, st, sh, lock_color));
            self.above.push(solid(cx + sw * 0.5 - st, body_top - sh, st, sh, lock_color));
            // Padlock body built around an open keyhole so transparent windows show through.
            let kw = (st * 1.25).max(1.5);
            let kh = (bh * 0.44).max(2.0);
            let bx = cx - bw * 0.5;
            let hole_x = cx - kw * 0.5;
            let hole_y = body_top + (bh - kh) * 0.5;
            let top_h = (hole_y - body_top).max(0.0);
            let bot_y = hole_y + kh;
            let bot_h = (body_top + bh - bot_y).max(0.0);
            let side_w = (hole_x - bx).max(0.0);
            self.above.push(solid(bx, body_top, bw, top_h, lock_color));
            self.above.push(solid(bx, bot_y, bw, bot_h, lock_color));
            self.above.push(solid(bx, hole_y, side_w, kh, lock_color));
            self.above.push(solid(hole_x + kw, hole_y, side_w, kh, lock_color));
        }
        if self.flash > 0.0 {
            self.above.push(solid(0.0, 0.0, viewport[0], viewport[1], pack_color([1.0, 1.0, 1.0, self.flash * 0.18])));
        }

        let overscan = if self.overscan_shown { Some(&self.overscan) } else { None };
        let longest = |region: fn(&RowInstances) -> &Vec<Instance>| {
            self.rows.iter().chain(overscan).map(|r| region(r).len()).max().unwrap_or(0)
        };
        let (backgrounds, foregrounds) = (longest(|r| &r.background), longest(|r| &r.foreground));
        let oversized = self.layout.background > backgrounds.next_power_of_two().max(16) * 2
            || self.layout.foreground > foregrounds.next_power_of_two().max(16) * 2;
        if oversized {
            self.shrink_frames = self.shrink_frames.saturating_add(1);
        } else {
            self.shrink_frames = 0;
        }
        let allow_shrink = self.shrink_frames >= 60;
        let layout = self.layout.fit(
            rows + 1,
            backgrounds,
            foregrounds,
            self.cursor_quads.len(),
            self.above.len(),
            allow_shrink,
        );
        if layout != self.layout {
            self.layout = layout;
            self.relayout = true;
            self.shrink_frames = 0;
        }
        let sum = |region: fn(&RowInstances) -> &Vec<Instance>| {
            self.rows.iter().chain(overscan).map(|r| region(r).len()).sum::<usize>()
        };
        self.row_bg_quads = sum(|r| &r.background);
        let behind = self.row_bg_quads + self.cursor_quads.len();
        self.counts = (behind + sum(|r| &r.foreground) + self.above.len(), behind);

        let cursor_text = theme.cursor_text.unwrap_or(colors.palette.background);
        self.uniforms = Uniforms {
            viewport: [viewport[0], viewport[1], 0.0, 0.0],
            cursor_rect,
            cursor_text: colors.rgba(cursor_text),
            grid: [padding_top, cell_h, scroll, self.padding[0]],
            ring: [self.ring as u32, rows as u32, 0, self.fade_in],
        };
    }

    /// Gives the glyphs of row `y`'s new instances the time they appeared: that of
    /// the same glyph in the same place before, else now when they appear in a
    /// column that was empty. Glyphs replacing others, like a spinner or a counter,
    /// or text that moved, show at once.
    fn stamp_births(&mut self, foreground: &mut [Instance], y: usize) {
        let is_glyph = |instance: &Instance| matches!(instance.kind, KIND_MASK | KIND_COLOR);
        let key = |i: &Instance| [i.pos[0], i.pos[1], i.uv[0], i.uv[1], i.uv[2], i.uv[3]].map(f32::to_bits);
        let cell_w = self.metrics.width.max(1) as f32;
        let column = |i: &Instance| ((i.pos[0] + i.size[0] * 0.5) / cell_w).max(0.0) as usize;
        self.births.clear();
        self.occupied.fill(false);
        for old in self.rows[y].foreground.iter().filter(|i| is_glyph(i)) {
            self.births.insert(key(old), old.born);
            let col = column(old);
            if col >= self.occupied.len() {
                self.occupied.resize(col + 1, false);
            }
            self.occupied[col] = true;
        }
        for instance in foreground.iter_mut().filter(|i| is_glyph(i)) {
            instance.born = match self.births.get(&key(instance)) {
                Some(&born) => born,
                None if self.occupied.get(column(instance)).copied().unwrap_or(false) => 0,
                None => {
                    self.last_birth = Some(self.clock);
                    self.clock
                }
            };
        }
    }

    /// Slot of row `y`.
    fn slot(&self, y: usize) -> usize {
        ring_slot(self.rows.len(), self.ring, y)
    }

    /// Appends the quads of `slot` in `region`, packed with the slot number and
    /// padded with empty quads. Smooth-scroll clipping is handled by the GPU scissor rect.
    fn fill_slot(&self, region: Region, slot: usize, out: &mut Vec<Instance>) {
        let rows = self.rows.len();
        let instances = match slot {
            0 => &self.overscan,
            _ => {
                let y = (slot - 1 + rows - self.ring) % rows;
                &self.rows[y]
            }
        };
        let (instances, room) = match region {
            Region::Background => (&instances.background, self.layout.background),
            Region::Foreground => (&instances.foreground, self.layout.foreground),
        };
        let start = out.len();
        let pack = |instance: Instance| Instance { kind: instance.kind | ((slot as u32 + 1) << 8), ..instance };
        if slot != 0 || self.overscan_shown {
            out.extend(instances.iter().copied().map(pack));
        }
        out.resize(start + room, Instance::zeroed());
    }

    #[allow(clippy::too_many_arguments)]
    fn build_row(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        row: &Row,
        line: i64,
        cursor_col: Option<usize>,
        colors: &ColorContext<'_>,
        fonts: &mut FontSystem,
        out: &mut RowInstances,
    ) {
        let m = self.metrics;
        let (cell_w, cell_h) = (m.width as f32, m.height as f32);
        // Positions are relative to `(padding[0], row_top)`; the vertex shader adds `u.grid.w`.
        let top = 0.0;
        let layout = RowLayout::new(row, 0.0, cell_w, cell_h, self.bidi);
        let cols = layout.cols;

        let line_selected = colors.selection.is_some_and(|s| (s.start.line..=s.end.line).contains(&line));
        let line_linked =
            self.link_highlight.as_ref().is_some_and(|h| h.id.is_some() || (h.start.line..=h.end.line).contains(&line));
        let active_cols = if colors.reverse || line_selected || line_linked { cols } else { row.occupied().min(cols) };
        if active_cols == 0 {
            return;
        }

        // Backgrounds, decorations and per-cell text colors.
        let mut foreground = std::mem::take(&mut self.foreground);
        foreground.clear();
        foreground.resize(active_cols, [0; 4]);
        for (x, cell) in row.cells[..active_cols].iter().enumerate() {
            if !colors.reverse && !line_selected && !line_linked && *cell == Cell::BLANK {
                continue;
            }
            let selected = line_selected && colors.selection.is_some_and(|s| s.contains(line, x));
            let (fg, bg) = colors.cell(cell, selected);
            foreground[x] = fg;
            let trailing_half =
                cell.flags.contains(Flags::WIDE_SPACER) && x > 0 && row.cells[x - 1].flags.contains(Flags::WIDE);
            if trailing_half {
                continue;
            }
            let left = layout.left(x);
            let width = if cell.flags.contains(Flags::WIDE) { 2.0 } else { 1.0 } * layout.cell_width;
            if let Some(bg) = bg {
                match out.background.last_mut() {
                    Some(last) if last.color == bg && (last.pos[0] + last.size[0] - left).abs() < 0.5 => {
                        last.size[0] += width;
                    }
                    _ => out.background.push(solid(left, top, width, cell_h, bg)),
                }
            }
            if !cell.flags.contains(Flags::HIDDEN) {
                let linked = line_linked
                    && self
                        .link_highlight
                        .as_ref()
                        .is_some_and(|h| h.contains(line, x, colors.extended(cell.extended).link));
                if linked || cell.flags.intersects(Flags::ANY_UNDERLINE | Flags::STRIKETHROUGH | Flags::OVERLINE) {
                    let start = out.foreground.len();
                    self.push_decorations(cell, colors, fg, left, top, width, linked, &layout, out);
                    if layout.clipped {
                        clip_range(&mut out.foreground, start, top, top + cell_h);
                    }
                }
            }
        }

        // Text, with a direct ASCII fast path bypassing HarfBuzz for non-ligature runs.
        let simple_layout = layout.bidi.is_none() && layout.scale_x == 1.0 && layout.scale_y == 1.0;
        let baseline = top + layout.glyph_shift + m.baseline as f32 * layout.scale_y;
        let mut run = std::mem::take(&mut self.run);
        run.active = false;
        run.text.clear();
        run.cells.clear();
        let mut x = 0;
        while x < active_cols {
            let cell = &row.cells[x];
            let has_extra = cell.flags.contains(Flags::GRAPHEME);
            if cell.flags.intersects(Flags::WIDE_SPACER | Flags::HIDDEN)
                || (cell.is_empty() && !has_extra)
                || cell.ch == PLACEHOLDER
            {
                if run.active {
                    self.flush_run(device, queue, &mut run, top, &foreground, &layout, fonts, out);
                }
                x += 1;
                continue;
            }
            let style = Style::new(cell.flags.contains(Flags::BOLD), cell.flags.contains(Flags::ITALIC));
            let cell_has_size = cell.extended != 0 && colors.extended(cell.extended).size.is_some();

            // Direct ASCII fast path: bypasses `face_for`, UTF-8 run building, `shape_cache`,
            // HarfBuzz, cluster binary search, and `glyphs` HashMap lookup.
            if simple_layout
                && !run.active
                && !has_extra
                && !cell_has_size
                && !cell.flags.contains(Flags::WIDE)
                && (0x21..=0x7e).contains(&u32::from(cell.ch))
            {
                let mut end = x + 1;
                if cursor_col != Some(x) {
                    while end < active_cols {
                        if cursor_col == Some(end) {
                            break;
                        }
                        let next = &row.cells[end];
                        let next_style =
                            Style::new(next.flags.contains(Flags::BOLD), next.flags.contains(Flags::ITALIC));
                        if next_style != style
                            || next.flags.intersects(Flags::GRAPHEME | Flags::WIDE | Flags::WIDE_SPACER | Flags::HIDDEN)
                            || !(0x21..=0x7e).contains(&u32::from(next.ch))
                            || (next.extended != 0 && colors.extended(next.extended).size.is_some())
                        {
                            break;
                        }
                        end += 1;
                    }
                }
                // Only use the fast path if the run ends at a boundary (space, style/cursor
                // change, or end of row), never splitting an ASCII prefix from adjacent Unicode.
                let clean_end = end == active_cols || cursor_col == Some(x) || cursor_col == Some(end) || {
                    let next = &row.cells[end];
                    next.is_empty()
                        || next.flags.intersects(Flags::WIDE_SPACER | Flags::HIDDEN)
                        || next.ch == PLACEHOLDER
                        || Style::new(next.flags.contains(Flags::BOLD), next.flags.contains(Flags::ITALIC)) != style
                        || tron_font::sprite::is_sprite(next.ch)
                };
                if clean_end {
                    let style_idx = style as usize;
                    let direct_ok = {
                        let table = fonts.ascii_table(style);
                        if end == x + 1 {
                            table.glyph(cell.ch as u8).is_some()
                        } else {
                            row.cells[x..end].iter().all(|c| table.is_run_safe(c.ch as u8))
                        }
                    };
                    if direct_ok {
                        for (col, c) in row.cells[x..end].iter().enumerate().map(|(i, c)| (x + i, c)) {
                            let b = c.ch as u8;
                            let idx = (b - 0x20) as usize;
                            let entry = match self.ascii_entries[style_idx][idx] {
                                Some(entry) => Some(entry),
                                None => {
                                    let key = fonts.ascii_table(style).glyph(b);
                                    if let Some(key) = key {
                                        let loaded =
                                            self.glyph(device, queue, GlyphSource::Font(key, GlyphScale::ONE), fonts);
                                        if let Some(entry) = loaded {
                                            self.ascii_entries[style_idx][idx] = Some(entry);
                                        }
                                        loaded
                                    } else {
                                        None
                                    }
                                }
                            };
                            if let Some(entry) = entry {
                                let left = col as f32 * cell_w + entry.left as f32;
                                let y = baseline - entry.top as f32;
                                out.foreground.push(glyph_instance(&entry, left, y, foreground[col]));
                            }
                        }
                        x = end;
                        continue;
                    }
                }
            }

            let width = if cell.flags.contains(Flags::WIDE) { 2 } else { 1 };
            if cell_has_size
                && let Some(size) = colors.extended(cell.extended).size
                && (size.dx, size.dy) == (0, 0)
                && multicell_intact(row, x, &size, colors)
            {
                if run.active {
                    self.flush_run(device, queue, &mut run, top, &foreground, &layout, fonts, out);
                }
                self.draw_multicell(device, queue, row, x, size, style, foreground[x], &layout, fonts, out);
                x += size.cells().0.max(1);
                continue;
            }
            if !has_extra && tron_font::sprite::is_sprite(cell.ch) {
                if run.active {
                    self.flush_run(device, queue, &mut run, top, &foreground, &layout, fonts, out);
                }
                if let Some(glyph) =
                    self.glyph(device, queue, GlyphSource::Sprite(cell.ch, layout.glyph_scale()), fonts)
                {
                    let y = top + layout.glyph_shift + m.baseline as f32 * layout.scale_y - glyph.top as f32;
                    layout.push_glyph(&mut out.foreground, glyph_instance(&glyph, layout.left(x), y, foreground[x]));
                }
                x += width;
                continue;
            }
            let face = if has_extra {
                fonts.face_for_cluster(cell.ch, row.combining(x), style)
            } else {
                fonts.face_for(cell.ch, style)
            };
            let rtl = layout.is_rtl(x);
            let at_cursor = cursor_col == Some(x);
            if run.active
                && (run.face != face || run.style != Some(style) || run.rtl != rtl || at_cursor || run.split_after)
            {
                self.flush_run(device, queue, &mut run, top, &foreground, &layout, fonts, out);
            }
            if !run.active {
                run.active = true;
                run.face = face;
                run.style = Some(style);
                run.rtl = rtl;
            }
            run.cells.push((run.text.len() as u32, x, width as u8));
            row.push_cell_text(x, &mut run.text);
            run.split_after = at_cursor;
            x += width;
        }
        if run.active {
            self.flush_run(device, queue, &mut run, top, &foreground, &layout, fonts, out);
        }
        self.run = run;
        self.foreground = foreground;
    }

    #[allow(clippy::too_many_arguments)]
    fn flush_run(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        run: &mut Run,
        top: f32,
        foreground: &[[u16; 4]],
        layout: &RowLayout,
        fonts: &mut FontSystem,
        out: &mut RowInstances,
    ) {
        if !run.active {
            return;
        }
        run.active = false;
        run.split_after = false;
        let shaped = self.shape(fonts, run.face, &run.text, run.rtl);
        let baseline = top + layout.glyph_shift + self.metrics.baseline as f32 * layout.scale_y;
        let scale = layout.glyph_scale();
        let mut cluster = u32::MAX;
        let mut pen = 0.0;
        let mut cell_hint = 0usize;
        for glyph in &shaped {
            if glyph.cluster != cluster {
                cluster = glyph.cluster;
                pen = 0.0;
            }
            let index = if !run.rtl {
                while cell_hint + 1 < run.cells.len() && run.cells[cell_hint + 1].0 <= glyph.cluster {
                    cell_hint += 1;
                }
                if run.cells[cell_hint].0 == glyph.cluster {
                    cell_hint
                } else {
                    match run.cells.binary_search_by_key(&glyph.cluster, |c| c.0) {
                        Ok(i) => i,
                        Err(i) => i.saturating_sub(1),
                    }
                }
            } else {
                match run.cells.binary_search_by_key(&glyph.cluster, |c| c.0) {
                    Ok(i) => i,
                    Err(i) => i.saturating_sub(1),
                }
            };
            let (_, col, width) = run.cells[index];
            if let Some(entry) = self.glyph(device, queue, GlyphSource::Font(glyph.glyph, scale), fonts) {
                let cell_left = layout.left(col);
                let left = match entry.format {
                    GlyphFormat::Mask => cell_left + pen + glyph.x_offset * layout.scale_x + entry.left as f32,
                    // Center color glyphs (emoji) in their cells.
                    GlyphFormat::Color => {
                        cell_left + ((f32::from(width) * layout.cell_width - entry.width as f32) / 2.0).floor()
                    }
                };
                let y = baseline - glyph.y_offset * layout.scale_y - entry.top as f32;
                layout.push_glyph(&mut out.foreground, glyph_instance(&entry, left, y, foreground[col]));
            }
            pen += glyph.x_advance * layout.scale_x;
        }
        self.shaped = shaped;
        run.text.clear();
        run.cells.clear();
    }

    /// Draws a block of scaled text (kitty text sizing) whose top left cell is `x`.
    #[allow(clippy::too_many_arguments)]
    fn draw_multicell(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        row: &Row,
        x: usize,
        size: TextSize,
        style: Style,
        color: [u16; 4],
        layout: &RowLayout,
        fonts: &mut FontSystem,
        out: &mut RowInstances,
    ) {
        let m = self.metrics;
        let scale = size.font_scale();
        let (block_cols, block_rows) = size.cells();
        let block_w = block_cols as f32 * layout.cell_width;
        let block_h = block_rows as f32 * m.height as f32;
        let mut text = String::new();
        row.push_cell_text(x, &mut text);
        let face = fonts.face_for_cluster(row.cells[x].ch, row.combining(x), style);
        let shaped = self.shape(fonts, face, &text, false);
        let advance = shaped.iter().map(|g| g.x_advance).sum::<f32>() * scale;
        let (spare_w, spare_h) = ((block_w - advance).max(0.0), (block_h - scale * m.height as f32).max(0.0));
        let offset_x = match size.horizontal {
            1 => spare_w,
            2 => spare_w / 2.0,
            _ => 0.0,
        };
        let offset_y = match size.vertical {
            1 => spare_h,
            2 => spare_h / 2.0,
            _ => 0.0,
        };
        let origin = layout.left(x) + offset_x;
        let baseline = offset_y + m.baseline as f32 * scale;
        let glyph_scale = GlyphScale::new(scale, scale);
        let mut pen = 0.0;
        for glyph in &shaped {
            if let Some(entry) = self.glyph(device, queue, GlyphSource::Font(glyph.glyph, glyph_scale), fonts) {
                let left = match entry.format {
                    GlyphFormat::Mask => origin + pen + glyph.x_offset * scale + entry.left as f32,
                    GlyphFormat::Color => origin + ((block_w - entry.width as f32) / 2.0).floor(),
                };
                let y = baseline - glyph.y_offset * scale - entry.top as f32;
                out.foreground.push(glyph_instance(&entry, left, y, color));
            }
            pen += glyph.x_advance * scale;
        }
        self.shaped = shaped;
    }

    fn shape(&mut self, fonts: &mut FontSystem, face: u32, text: &str, rtl: bool) -> Vec<ShapedGlyph> {
        let mut shaped = std::mem::take(&mut self.shaped);
        shaped.clear();
        // Faces are numbered from zero; the top bit marks right-to-left shaping.
        let key = face | u32::from(rtl) << 31;
        if let Some(cached) = self.shape_cache.get(&key).and_then(|cache| cache.get(text)) {
            shaped.extend_from_slice(cached);
            return shaped;
        }
        if let Some(cached) = self.shape_cache_prev.get(&key).and_then(|cache| cache.get(text)) {
            shaped.extend_from_slice(cached);
            // Promote hot entries from the previous generation into the active generation.
            if self.shape_cache_len < SHAPE_CACHE_LIMIT {
                self.shape_cache.entry(key).or_default().insert(text.to_owned(), shaped.clone());
                self.shape_cache_len += 1;
            }
            return shaped;
        }
        fonts.shape_directional(face, text, rtl, &mut shaped);
        if self.shape_cache_len >= SHAPE_CACHE_LIMIT {
            // Two-generation rotation keeps hot entries warm instead of cliff-evicting everything.
            self.shape_cache_prev = std::mem::take(&mut self.shape_cache);
            self.shape_cache_len = 0;
        }
        self.shape_cache.entry(key).or_default().insert(text.to_owned(), shaped.clone());
        self.shape_cache_len += 1;
        shaped
    }

    #[allow(clippy::too_many_arguments)]
    fn push_decorations(
        &self,
        cell: &Cell,
        colors: &ColorContext<'_>,
        fg: [u16; 4],
        left: f32,
        top: f32,
        width: f32,
        linked: bool,
        layout: &RowLayout,
        out: &mut RowInstances,
    ) {
        let m = self.metrics;
        let scale = layout.scale_y;
        // Double height halves draw the part of a two row tall line that falls in this row.
        let origin = top + layout.glyph_shift;
        let at = |position: u32| origin + position as f32 * scale;
        let thickness = (m.underline_thickness as f32 * scale).max(1.0);
        let flags = cell.flags;
        if flags.intersects(Flags::ANY_UNDERLINE) {
            let underline_color = colors.extended(cell.extended).underline_color;
            let color = if underline_color.is_default() {
                fg
            } else {
                colors.rgba_u16(colors.palette.resolve(underline_color, colors.palette.foreground))
            };
            let y = at(m.underline_position);
            if flags.contains(Flags::DOUBLE_UNDERLINE) {
                let second =
                    if y + 3.0 * thickness <= at(m.height) { y + 2.0 * thickness } else { y - 2.0 * thickness };
                push_merged_decoration(&mut out.foreground, solid(left, y, width, thickness, color));
                push_merged_decoration(&mut out.foreground, solid(left, second, width, thickness, color));
            } else if flags.intersects(Flags::DOTTED_UNDERLINE | Flags::DASHED_UNDERLINE) {
                let dash =
                    if flags.contains(Flags::DOTTED_UNDERLINE) { thickness } else { (layout.cell_width / 3.0).ceil() };
                push_merged_decoration(
                    &mut out.foreground,
                    Instance {
                        pos: [left, y],
                        size: [width, thickness],
                        uv: [dash, dash * 2.0, 0.0, 0.0],
                        color,
                        kind: KIND_DASHED,
                        born: 0,
                    },
                );
            } else if flags.contains(Flags::CURLY_UNDERLINE) {
                let amplitude = (thickness * 1.25).max(1.5);
                let band = 2.0 * (amplitude + thickness) + 2.0;
                push_merged_decoration(
                    &mut out.foreground,
                    Instance {
                        pos: [left, y + thickness / 2.0 - band / 2.0],
                        size: [width, band],
                        uv: [layout.cell_width, amplitude, thickness.max(1.0), band],
                        color,
                        kind: KIND_CURLY,
                        born: 0,
                    },
                );
            } else {
                push_merged_decoration(&mut out.foreground, solid(left, y, width, thickness, color));
            }
        } else if linked {
            push_merged_decoration(&mut out.foreground, solid(left, at(m.underline_position), width, thickness, fg));
        }
        if flags.contains(Flags::STRIKETHROUGH) {
            push_merged_decoration(&mut out.foreground, solid(left, at(m.strikeout_position), width, thickness, fg));
        }
        if flags.contains(Flags::OVERLINE) {
            push_merged_decoration(&mut out.foreground, solid(left, origin, width, thickness, fg));
        }
    }

    /// Adds cursor quads to the frame. Returns the block cursor rectangle for the shader.
    fn push_cursor(&mut self, snapshot: &Snapshot, colors: &ColorContext<'_>, focused: bool) -> [f32; 4] {
        const NONE: [f32; 4] = [-1.0, -1.0, -1.0, -1.0];
        self.cursor_rect = [0.0; 4];
        let cursor = snapshot.cursor();
        if !cursor.visible
            || snapshot.display_offset != 0
            || cursor.row >= snapshot.rows()
            || cursor.col >= snapshot.cols
        {
            self.cursor_anim = None;
            self.cursor_was_hidden = true;
            self.cursor_snap_scroll = false;
            self.last_prompt_line = snapshot.prompt_line;
            return NONE;
        }
        let m = self.metrics;
        let (cell_w, cell_h) = (m.width as f32, m.height as f32);
        let row = &snapshot.rows[cursor.row];
        let scale_x = if row.line_size == LineSize::Single { 1.0 } else { 2.0 };
        let row_cols = if row.line_size == LineSize::Single { row.cells.len() } else { (row.cells.len() / 2).max(1) };
        let col = cursor.col.min(row_cols - 1);
        let cell_width = cell_w * scale_x;
        let visual_col = if self.bidi {
            let scan_end = row.occupied().min(row_cols);
            if row.cells[..scan_end].iter().any(|c| is_rtl_char(c.ch)) {
                let key = row_key(row, None);
                if self.cursor_bidi_cache.as_ref().is_none_or(|(k, _)| *k != key) {
                    let visual = bidi_order(row, row_cols).map(|(v, _)| v);
                    self.cursor_bidi_cache = Some((key, visual));
                }
                self.cursor_bidi_cache
                    .as_ref()
                    .and_then(|(_, v)| v.as_ref())
                    .and_then(|v| v.get(col).copied())
                    .unwrap_or(col)
            } else {
                col
            }
        } else {
            col
        };
        let wide = row.cells.get(col).is_some_and(|c| c.flags.contains(Flags::WIDE));
        let width = if wide { 2.0 } else { 1.0 } * cell_width;
        let tx = self.padding[0] + visual_col as f32 * cell_width;
        let ty = self.padding[1] + cursor.row as f32 * cell_h;
        let target = [tx, ty, width, cell_h];
        self.cursor_rect = [tx, ty + self.scroll_offset, width, cell_h];

        let row_damaged = snapshot.damaged.get(cursor.row).copied().unwrap_or(false);
        let damaged_rows = snapshot.damaged.iter().filter(|&&d| d).count();
        let snap = should_snap_cursor(
            self.cursor_snap,
            self.cursor_smooth_ms,
            self.cursor_snap_scroll,
            self.cursor_was_hidden || snapshot.cursor_hidden_in_frame,
            snapshot.prompt_drawing,
            self.last_prompt_line != snapshot.prompt_line,
            self.last_cursor_shape.is_some_and(|shape| shape != cursor.shape),
            damaged_rows,
            row_damaged,
            snapshot.scroll_left,
            self.cursor_last_cell,
            (cursor.row, col),
        );
        let [gx, base_y, gw, gh] = self.glide_cursor(target, snap);
        self.last_cursor_shape = Some(cursor.shape);
        self.last_prompt_line = snapshot.prompt_line;
        self.cursor_last_cell = Some((cursor.row, col));
        self.cursor_was_hidden = false;
        self.cursor_snap_scroll = false;
        let gy = base_y + self.scroll_offset;

        // An overlay such as the command palette covers the cursor's cell: the cursor
        // would paint over it and recolor its text.
        let covered = self.overlays.iter().any(|overlay| {
            let span: usize = overlay.text.chars().map(|c| c.width().unwrap_or(0)).sum();
            overlay.row == cursor.row && (overlay.col..overlay.col + span).contains(&col)
        });
        if self.cursor_hidden || covered || self.cursor_alpha <= 0.001 {
            return NONE;
        }
        let cursor_rgb = if self.secure_input { [0x2e, 0xcc, 0x71] } else { colors.palette.cursor };
        let mut color = colors.rgba(cursor_rgb);
        color[3] *= self.cursor_alpha;
        let packed_cursor = pack_color(color);
        let stroke = (m.underline_thickness as f32).max((cell_h / 16.0).round()).max(1.0);
        let beam_w = if self.cursor_beam_width > 0.0 { self.cursor_beam_width } else { stroke.max(2.0) };
        let underline_h = if self.cursor_underline_height > 0.0 { self.cursor_underline_height } else { stroke * 2.0 };

        if !focused {
            let alpha_outline = colors.rgba_u16(cursor_rgb);
            self.cursor_quads.extend_from_slice(&[
                solid(gx, gy, gw, stroke, alpha_outline),
                solid(gx, gy + gh - stroke, gw, stroke, alpha_outline),
                solid(gx, gy, stroke, gh, alpha_outline),
                solid(gx + gw - stroke, gy, stroke, gh, alpha_outline),
            ]);
            return NONE;
        }
        match cursor.shape {
            CursorShape::Block => {
                self.cursor_quads.push(solid(gx, gy, gw, gh, packed_cursor));
                if self.cursor_alpha >= 0.45 { [gx, gy, gx + gw, gy + gh] } else { NONE }
            }
            CursorShape::Beam => {
                self.cursor_quads.push(solid(gx, gy, beam_w.min(gw), gh, packed_cursor));
                NONE
            }
            CursorShape::Underline => {
                let h = underline_h.min(gh);
                self.cursor_quads.push(solid(gx, gy + gh - h, gw, h, packed_cursor));
                NONE
            }
        }
    }

    /// Interpolates the cursor cell rectangle toward `target` using cubic ease-out.
    fn glide_cursor(&mut self, target: [f32; 4], snap: bool) -> [f32; 4] {
        let current = self.eval_cursor_anim();
        if snap {
            self.cursor_anim = None;
            self.cursor_draw_base = Some(target);
            return target;
        }
        if self.cursor_draw_base != Some(target) {
            let from = current.or(self.cursor_draw_base);
            self.cursor_draw_base = Some(target);
            self.cursor_anim = from.filter(|prev| *prev != target).map(|prev| (self.clock, prev, target));
        }
        self.eval_cursor_anim().unwrap_or(target)
    }

    fn eval_cursor_anim(&mut self) -> Option<[f32; 4]> {
        let (start, from, to) = self.cursor_anim?;
        let duration = self.cursor_smooth_ms.max(1) as f32;
        let elapsed = self.clock.wrapping_sub(start) as f32;
        if elapsed >= duration {
            self.cursor_anim = None;
            return Some(to);
        }
        let t = (elapsed / duration).clamp(0.0, 1.0);
        let ease = 1.0 - (1.0 - t) * (1.0 - t) * (1.0 - t);
        Some(std::array::from_fn(|i| from[i] + (to[i] - from[i]) * ease))
    }

    fn glyph(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        source: GlyphSource,
        fonts: &mut FontSystem,
    ) -> Option<GlyphEntry> {
        if let Some(entry) = self.glyphs.get(&source) {
            return *entry;
        }
        let max_atlas = self.max_atlas_size;
        let entry = match source {
            GlyphSource::Font(key, scale) => {
                let (sx, sy) = scale.factors();
                let glyph = fonts.rasterize_scaled_ref(key, sx, sy);
                match glyph {
                    Some(g) if g.width > 0 && g.height > 0 => {
                        let format = g.format;
                        let (gw, gh, left, top, data) = (g.width, g.height, g.left, g.top, g.data);
                        self.stage_atlas_glyph(device, queue, format, max_atlas, gw, gh, left, top, data)?
                    }
                    _ => None,
                }
            }
            GlyphSource::Sprite(ch, scale) => {
                let (sx, sy) = scale.factors();
                match fonts.sprite_scaled(ch, sx, sy) {
                    Some(g) if g.width > 0 && g.height > 0 => self.stage_atlas_glyph(
                        device, queue, g.format, max_atlas, g.width, g.height, g.left, g.top, &g.data,
                    )?,
                    _ => None,
                }
            }
        };
        self.glyphs.insert(source, entry);
        entry
    }

    /// Allocates and stages a glyph into the matching atlas, growing the atlas
    /// non-destructively via GPU copy when space runs out below `max_atlas`.
    /// Returns `None` only if the atlas is already at `max_atlas` and needs a full reset.
    #[allow(clippy::too_many_arguments)]
    fn stage_atlas_glyph(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        format: GlyphFormat,
        max_atlas: u32,
        width: u32,
        height: u32,
        left: i32,
        top: i32,
        data: &[u8],
    ) -> Option<Option<GlyphEntry>> {
        let mut rebind = false;
        let pos = {
            let atlas = match format {
                GlyphFormat::Mask => &mut self.mask_atlas,
                GlyphFormat::Color => &mut self.color_atlas,
            };
            let mut allocated = atlas.allocate(width, height);
            while allocated.is_none() && atlas.size() < max_atlas {
                let next = (atlas.size() * 2).min(max_atlas);
                log::debug!("{format:?} atlas full, growing non-destructively to {next}px");
                atlas.grow(device, queue, next);
                rebind = true;
                allocated = atlas.allocate(width, height);
            }
            if let Some((x, y)) = allocated {
                atlas.stage(x, y, width, height, data);
                Some((x, y))
            } else {
                None
            }
        };
        if rebind {
            self.rebind(device);
        }
        let Some((x, y)) = pos else {
            self.atlas_full = Some(format);
            return None;
        };
        Some(Some(GlyphEntry { format, x, y, width, height, left, top }))
    }

    /// Writes what changed to the GPU. Returns whether anything did.
    pub fn upload(&mut self, device: &wgpu::Device, queue: &wgpu::Queue) -> bool {
        let mut changed = self.mask_atlas.flush(queue) | self.color_atlas.flush(queue);
        let layout = self.layout;
        let relayout = std::mem::take(&mut self.relayout);
        if relayout {
            let need = layout.len().max(1);
            if need > self.instance_buffer_cap || self.instance_buffer_cap > need.max(1024) * 4 {
                self.instance_buffer = create_instance_buffer(device, need);
                self.instance_buffer_cap = need;
            }
            self.dirty.fill(true);
        }
        let write = |queue: &wgpu::Queue, buffer: &wgpu::Buffer, at: usize, instances: &[Instance]| {
            queue.write_buffer(buffer, (at * size_of::<Instance>()) as u64, bytemuck::cast_slice(instances));
        };
        changed |= relayout;
        let mut scratch = std::mem::take(&mut self.scratch);
        for (region, start, room) in [
            (Region::Background, layout.background_start(), layout.background),
            (Region::Foreground, layout.foreground_start(), layout.foreground),
        ] {
            // Neighboring changed slots, such as every row after a resize, go in one write.
            let mut slot = 0;
            while slot < self.dirty.len() {
                if !self.dirty[slot] {
                    slot += 1;
                    continue;
                }
                let first = slot;
                scratch.clear();
                while slot < self.dirty.len() && self.dirty[slot] {
                    self.fill_slot(region, slot, &mut scratch);
                    slot += 1;
                }
                write(queue, &self.instance_buffer, start + first * room, &scratch);
                changed = true;
            }
        }
        self.scratch = scratch;
        self.dirty.fill(false);
        for (quads, uploaded, start, room) in [
            (&self.cursor_quads, &mut self.uploaded_cursor, layout.cursor_start(), layout.cursor),
            (&self.above, &mut self.uploaded_above, layout.above_start(), layout.above),
        ] {
            if relayout || quads != uploaded {
                // Only as many quads as there are now get drawn; no padding needed.
                debug_assert!(quads.len() <= room);
                if !quads.is_empty() {
                    write(queue, &self.instance_buffer, start, quads);
                }
                uploaded.clone_from(quads);
                changed = true;
            }
        }
        self.uniforms.ring[2] = self.fade_clock();
        if bytemuck::bytes_of(&self.uniforms) != bytemuck::bytes_of(&self.uploaded_uniforms) {
            queue.write_buffer(&self.uniform_buffer, 0, bytemuck::bytes_of(&self.uniforms));
            self.uploaded_uniforms = self.uniforms;
            changed = true;
        }
        changed
    }

    /// Quads in the prepared frame, and how many of them are backgrounds and cursor.
    pub fn instances(&self) -> (usize, usize) {
        self.counts
    }

    /// Size and rows taken of the mask and the color atlas.
    pub fn atlases(&self) -> [(u32, u32); 2] {
        [(self.mask_atlas.size(), self.mask_atlas.used_rows()), (self.color_atlas.size(), self.color_atlas.used_rows())]
    }

    /// Rasterized glyphs, cached shaped runs and cached rows.
    pub fn caches(&self) -> (usize, usize, usize) {
        (self.glyphs.len(), self.shape_cache_len, self.row_cache.len())
    }

    /// Draws cell backgrounds and the cursor.
    pub fn draw_backgrounds(&self, pass: &mut wgpu::RenderPass<'_>) {
        let layout = self.layout;
        let mut bound = false;
        if self.row_bg_quads > 0 {
            self.draw_rows(pass, layout.background_start(), layout.background, &mut bound);
        }
        let start = layout.cursor_start();
        self.draw(pass, start..start + self.uploaded_cursor.len(), &mut bound);
    }

    /// Draws text, decorations and what lies above them.
    pub fn draw_text(&self, pass: &mut wgpu::RenderPass<'_>) {
        let layout = self.layout;
        let mut bound = false;
        self.draw_rows(pass, layout.foreground_start(), layout.foreground, &mut bound);
        let start = layout.above_start();
        self.draw(pass, start..start + self.uploaded_above.len(), &mut bound);
    }

    /// Draws the row slots of one region top to bottom: the overscan row, then
    /// the ring from row 0, which may wrap around the end of the slots.
    fn draw_rows(&self, pass: &mut wgpu::RenderPass<'_>, start: usize, room: usize, bound: &mut bool) {
        let rows = self.layout.count.saturating_sub(1);
        if rows == 0 || rows != self.rows.len() {
            return;
        }
        let vp_w = self.uniforms.viewport[0].max(0.0) as u32;
        let vp_h = self.uniforms.viewport[1].max(0.0) as u32;
        let scissored = if self.scroll > 0.0 && vp_w > 0 && vp_h > 0 {
            let y0 = (self.padding[1].round().max(0.0) as u32).min(vp_h);
            let y1 = ((self.padding[1] + rows as f32 * self.metrics.height as f32).round().max(0.0) as u32).min(vp_h);
            if y1 <= y0 {
                return;
            }
            pass.set_scissor_rect(0, y0, vp_w, y1 - y0);
            true
        } else {
            false
        };
        let slots = |first: usize, end: usize| start + first * room..start + end * room;
        if self.overscan_shown {
            self.draw(pass, slots(0, 1), bound);
        }
        self.draw(pass, slots(1 + self.ring, 1 + rows), bound);
        self.draw(pass, slots(1, 1 + self.ring), bound);
        if scissored {
            pass.set_scissor_rect(0, 0, vp_w, vp_h);
        }
    }

    fn draw(&self, pass: &mut wgpu::RenderPass<'_>, range: Range<usize>, bound: &mut bool) {
        if range.is_empty() {
            return;
        }
        if !*bound {
            pass.set_pipeline(&self.pipeline);
            pass.set_bind_group(0, &self.bind_group, &[]);
            pass.set_vertex_buffer(0, self.instance_buffer.slice(..));
            *bound = true;
        }
        pass.draw(0..4, range.start as u32..range.end as u32);
    }
}

/// Hash of everything a row's instances depend on besides colors and fonts.
fn row_key(row: &Row, cursor_col: Option<usize>) -> u64 {
    use std::hash::{BuildHasher, Hash, Hasher};
    let mut hasher = foldhash::fast::FixedState::with_seed(0x7472_6f6e).build_hasher();
    // Hash the cells as one byte slice. Their derived `Hash` feeds every field
    // separately, several hasher rounds per cell instead of one per 16 bytes.
    // SAFETY: `Cell` is `repr(C)`, 16 bytes without padding (`cell_is_compact`), so every byte is initialized.
    let bytes = unsafe { std::slice::from_raw_parts(row.cells.as_ptr().cast::<u8>(), size_of_val(&row.cells[..])) };
    hasher.write(bytes);
    row.line_size.hash(&mut hasher);
    for (col, cell) in row.cells.iter().enumerate() {
        if cell.flags.contains(Flags::GRAPHEME) {
            col.hash(&mut hasher);
            row.combining(col).hash(&mut hasher);
        }
    }
    cursor_col.hash(&mut hasher);
    hasher.finish()
}

/// Lays out overlay text as a row of cells with explicit colors.
fn overlay_row(overlay: &Overlay, cols: usize) -> Row {
    let mut row = Row::new(cols);
    let [r, g, b] = overlay.fg;
    let fg = Color::rgb(r, g, b);
    let [r, g, b] = overlay.bg;
    let bg = if overlay.transparent { Color::DEFAULT } else { Color::rgb(r, g, b) };
    let base = if overlay.underline { Flags::UNDERLINE } else { Flags::empty() };
    let mut col = overlay.col;
    for c in overlay.text.chars() {
        let width = c.width().unwrap_or(0);
        if width == 0 {
            continue;
        }
        if col + width > cols {
            break;
        }
        let flags = if width == 2 { base | Flags::WIDE } else { base };
        row.cells[col] = Cell { ch: c, fg, bg, flags, ..Cell::BLANK };
        if width == 2 {
            row.cells[col + 1] = Cell { fg, bg, flags: base | Flags::WIDE_SPACER, ..Cell::BLANK };
        }
        col += width;
    }
    row.mark_occupied(col);
    row
}

/// Coalesces horizontally adjacent decorations with identical style/geometry.
#[inline]
fn push_merged_decoration(out: &mut Vec<Instance>, inst: Instance) {
    let check_from = out.len().saturating_sub(4);
    for prev in &mut out[check_from..] {
        if prev.kind == inst.kind
            && prev.color == inst.color
            && prev.pos[1] == inst.pos[1]
            && prev.size[1] == inst.size[1]
            && prev.uv == inst.uv
            && (prev.pos[0] + prev.size[0] - inst.pos[0]).abs() < 0.5
        {
            prev.size[0] += inst.size[0];
            return;
        }
    }
    out.push(inst);
}

fn glyph_instance(entry: &GlyphEntry, left: f32, top: f32, color: [u16; 4]) -> Instance {
    Instance {
        pos: [left.round(), top.round()],
        size: [entry.width as f32, entry.height as f32],
        uv: [entry.x as f32, entry.y as f32, (entry.x + entry.width) as f32, (entry.y + entry.height) as f32],
        color,
        kind: match entry.format {
            GlyphFormat::Mask => KIND_MASK,
            GlyphFormat::Color => KIND_COLOR,
        },
        born: 0,
    }
}

/// Decides whether the cursor must snap immediately instead of gliding.
#[allow(clippy::too_many_arguments)]
fn should_snap_cursor(
    forced: bool,
    smooth_ms: u32,
    scrolled: bool,
    was_hidden: bool,
    prompt_drawing: bool,
    prompt_changed: bool,
    shape_changed: bool,
    damaged_rows: usize,
    row_damaged: bool,
    scroll_left: usize,
    prev_cell: Option<(usize, usize)>,
    cell: (usize, usize),
) -> bool {
    if forced
        || smooth_ms == 0
        || scrolled
        || was_hidden
        || prompt_drawing
        || prompt_changed
        || shape_changed
        || damaged_rows >= 3
    {
        return true;
    }
    prev_cell.is_some_and(|(prev_row, prev_col)| {
        let row_changed = prev_row != cell.0;
        let col_delta = cell.1.abs_diff(prev_col);
        let at_line_start = cell.1 == 0 || (scroll_left > 0 && cell.1 == scroll_left);
        // Line wrap/newline to col 0 or left margin (`scroll_left` in right-hand tmux splits),
        // diagonal pane-switch jump (row and col both jump), or burst rewrite on the cursor row.
        (row_changed && at_line_start) || (row_changed && col_delta > 2) || (row_damaged && col_delta > 2)
    })
}

/// Draw a prompt divider only when the row is strictly inside the viewport and
/// not immediately beneath another single-line empty prompt.
fn should_draw_command_divider(prompt: i64, prev_prompt: Option<i64>, top_line: i64, last_line: i64) -> bool {
    prompt > top_line && prompt <= last_line && prev_prompt.is_none_or(|prev| prompt > prev + 1)
}

fn solid(x: f32, y: f32, width: f32, height: f32, color: [u16; 4]) -> Instance {
    Instance { pos: [x, y], size: [width, height], uv: [0.0; 4], color, kind: KIND_SOLID, born: 0 }
}

fn rounded(x: f32, y: f32, width: f32, height: f32, radius: f32, color: [u16; 4]) -> Instance {
    let radius = radius.max(0.0).min(width.max(0.0) * 0.5).min(height.max(0.0) * 0.5);
    Instance {
        pos: [x, y],
        size: [width, height],
        uv: [radius, 0.0, width, height],
        color,
        kind: KIND_ROUNDED,
        born: 0,
    }
}

fn create_instance_buffer(device: &wgpu::Device, capacity: usize) -> wgpu::Buffer {
    device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("cell instances"),
        size: (capacity.max(1) * size_of::<Instance>()) as u64,
        usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    })
}

fn create_bind_group(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    uniforms: &wgpu::Buffer,
    mask: &Atlas,
    color: &Atlas,
) -> wgpu::BindGroup {
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("cells"),
        layout,
        entries: &[
            wgpu::BindGroupEntry { binding: 0, resource: uniforms.as_entire_binding() },
            wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&mask.view) },
            wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::TextureView(&color.view) },
        ],
    })
}

/// Computes the GPU buffer slot (`1..=rows`) for visible row `y` in the ring buffer.
#[inline]
fn ring_slot(rows: usize, ring: usize, y: usize) -> usize {
    1 + (y + ring) % rows
}

/// Shifts a tracked cursor position across a partial vertical scroll region
/// `(top..=bottom, delta)` without underflow or overflow.
#[inline]
fn shift_cursor_in_region(
    cursor: Option<(usize, usize)>,
    top: usize,
    bottom: usize,
    delta: isize,
) -> Option<(usize, usize)> {
    let rshift = delta.unsigned_abs();
    cursor.and_then(|(row, col)| {
        if (top..=bottom).contains(&row) {
            if delta > 0 {
                row.checked_sub(rshift).filter(|&r| r >= top).map(|r| (r, col))
            } else {
                row.checked_add(rshift).filter(|&r| r <= bottom).map(|r| (r, col))
            }
        } else {
            Some((row, col))
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(text: &str) -> Row {
        let len = text.chars().count();
        let mut row = Row::new(len);
        for (cell, ch) in row.cells.iter_mut().zip(text.chars()) {
            cell.ch = ch;
        }
        row.mark_occupied(len);
        row
    }

    #[test]
    fn rows_hanging_over_the_grid_are_cut_at_its_edges() {
        let color = [u16::MAX; 4];
        let mut frame = vec![
            solid(0.0, 5.0, 10.0, 20.0, color),   // crosses the top
            solid(0.0, 30.0, 10.0, 20.0, color),  // inside
            solid(0.0, 90.0, 10.0, 20.0, color),  // crosses the bottom
            solid(0.0, 120.0, 10.0, 20.0, color), // past the bottom
        ];
        clip_range(&mut frame, 0, 10.0, 100.0);
        let bands: Vec<(f32, f32)> = frame.iter().map(|i| (i.pos[1], i.size[1])).collect();
        assert_eq!(bands, [(10.0, 15.0), (30.0, 20.0), (90.0, 10.0)]);
    }

    #[test]
    fn right_to_left_text_is_reversed_on_screen() {
        assert!(bidi_order(&row("plain text"), 10).is_none());
        // "ab אבג cd": the Hebrew word is drawn reversed, the rest keeps its place.
        let (visual, rtl) = bidi_order(&row("ab \u{5D0}\u{5D1}\u{5D2} cd"), 9).unwrap();
        assert_eq!(visual, [0, 1, 2, 5, 4, 3, 6, 7, 8]);
        assert_eq!(rtl, [false, false, false, true, true, true, false, false, false]);
        // Numbers after right-to-left text join its run: "ab 12 גבא" on screen.
        let (visual, _) = bidi_order(&row("ab \u{5D0}\u{5D1}\u{5D2} 12"), 9).unwrap();
        assert_eq!(visual, [0, 1, 2, 8, 7, 6, 5, 3, 4]);
    }

    #[test]
    fn double_size_lines_stretch_and_clip() {
        let mut double = row("abcdef");
        double.line_size = LineSize::DoubleHeightBottom;
        let layout = RowLayout::new(&double, 10.0, 8.0, 16.0, true);
        assert_eq!((layout.cols, layout.left(2), layout.glyph_shift), (3, 42.0, -16.0));
        let glyph = Instance {
            pos: [0.0, -10.0],
            size: [4.0, 20.0],
            uv: [0.0, 100.0, 4.0, 120.0],
            color: [u16::MAX; 4],
            kind: KIND_MASK,
            born: 0,
        };
        let clipped = clip_vertical(glyph, 0.0, 16.0).unwrap();
        assert_eq!((clipped.pos[1], clipped.size[1], clipped.uv[1], clipped.uv[3]), (0.0, 10.0, 110.0, 120.0));
        assert!(clip_vertical(glyph, 20.0, 36.0).is_none());
    }

    #[test]
    fn ensure_contrast_boosts_low_contrast_text() {
        let bg = [0x0a, 0x0e, 0x14];
        let dark_fg = [0x1b, 0x22, 0x30];
        let boosted = ensure_contrast(dark_fg, bg, 4.5);
        assert!(contrast_ratio(luminance(boosted), luminance(bg)) >= 4.5);
        let white = [0xff, 0xff, 0xff];
        assert_eq!(ensure_contrast(white, bg, 4.5), white);
    }

    #[test]
    fn rounded_clamps_radius_to_half_dimension() {
        let inst = rounded(4.0, 6.0, 12.0, 8.0, 10.0, [u16::MAX; 4]);
        assert_eq!(inst.kind, KIND_ROUNDED);
        assert_eq!(inst.uv, [4.0, 0.0, 12.0, 8.0]);
    }

    #[test]
    fn command_divider_skips_consecutive_empty_prompts() {
        assert!(!should_draw_command_divider(10, None, 10, 20));
        assert!(should_draw_command_divider(11, None, 10, 20));
        assert!(!should_draw_command_divider(12, Some(11), 10, 20));
        assert!(should_draw_command_divider(14, Some(11), 10, 20));
        assert!(!should_draw_command_divider(21, Some(11), 10, 20));
    }

    #[test]
    fn bidi_isolates_tmux_split_panes() {
        // RTL in the left pane must not reorder across the vertical `│` divider.
        let (visual, rtl) = bidi_order(&row("\u{5D0}\u{5D1}\u{5D2}\u{2502}abc"), 7).unwrap();
        assert_eq!(visual, [2, 1, 0, 3, 4, 5, 6]);
        assert_eq!(rtl, [true, true, true, false, false, false, false]);
    }

    #[test]
    fn cursor_snaps_on_tmux_scrolls_and_prompt_redraws() {
        let glide = |damaged_rows, row_damaged, scroll_left, prev, next| {
            should_snap_cursor(
                false,
                70,
                false,
                false,
                false,
                false,
                false,
                damaged_rows,
                row_damaged,
                scroll_left,
                prev,
                next,
            )
        };
        // Normal typing (1 col) and pure cursor motion (no row damage) keep gliding.
        assert!(!glide(1, true, 0, Some((10, 5)), (10, 6)));
        assert!(!glide(0, false, 0, Some((10, 27)), (10, 0)));
        assert!(!glide(0, false, 0, Some((10, 5)), (11, 5)));
        // tmux DECSTBM scroll region (shift == 0, >= 3 damaged rows) snaps.
        assert!(glide(3, true, 0, Some((20, 27)), (20, 27)));
        // Row change to col 0 or right-hand split left margin snaps.
        assert!(glide(1, false, 0, Some((10, 27)), (11, 0)));
        assert!(glide(1, false, 40, Some((10, 42)), (11, 40)));
        // Diagonal tmux pane-switch jump snaps even with minimal row damage.
        assert!(glide(1, false, 0, Some((10, 5)), (4, 50)));
        // Burst rewrite on the cursor row snaps.
        assert!(glide(1, true, 0, Some((10, 0)), (10, 27)));
    }

    #[test]
    fn row_key_hashes_bytes_without_ub() {
        let empty = Row::new(0);
        let a = row("hello");
        let mut b = row("hello");
        b.push_combining(1, '\u{0301}');
        assert_ne!(row_key(&empty, None), row_key(&a, None));
        assert_ne!(row_key(&a, None), row_key(&a, Some(0)));
        assert_ne!(row_key(&a, None), row_key(&b, None));
        assert_eq!(row_key(&a, Some(2)), row_key(&row("hello"), Some(2)));
    }
}

#[cfg(kani)]
mod kani_proofs {
    use super::*;

    /// Proves `shift_cursor_in_region` never panics or overflows for ANY
    /// `(row, col, top, bottom, delta)` and always preserves region bounds.
    #[kani::proof]
    fn shift_cursor_in_region_never_overflows() {
        let row: usize = kani::any();
        let col: usize = kani::any();
        let top: usize = kani::any();
        let bottom: usize = kani::any();
        let delta: isize = kani::any();
        kani::assume(top < bottom);
        if let Some((new_row, new_col)) = shift_cursor_in_region(Some((row, col)), top, bottom, delta) {
            assert_eq!(new_col, col);
            if (top..=bottom).contains(&row) {
                assert!((top..=bottom).contains(&new_row));
            } else {
                assert_eq!(new_row, row);
            }
        }
    }

    /// Proves `ring_slot` is in `1..=rows` and injective across visible rows `0..rows`.
    #[kani::proof]
    fn ring_slot_is_bijective_and_in_bounds() {
        let rows: usize = kani::any();
        let ring: usize = kani::any();
        let y1: usize = kani::any();
        let y2: usize = kani::any();
        kani::assume(rows > 0 && rows <= 512);
        kani::assume(ring < rows && y1 < rows && y2 < rows);
        let s1 = ring_slot(rows, ring, y1);
        let s2 = ring_slot(rows, ring, y2);
        assert!(s1 >= 1 && s1 <= rows);
        assert!(s2 >= 1 && s2 <= rows);
        if s1 == s2 {
            assert_eq!(y1, y2);
        }
    }

    /// Proves reverse GPU ring rotation preserves surviving slots on downward scroll,
    /// and branchless WGSL ring wrap equals `(y + ring) % rows` for all valid inputs.
    #[kani::proof]
    fn reverse_ring_rotation_and_wgsl_wrap_are_exact() {
        let rows: usize = kani::any();
        let ring: usize = kani::any();
        let shift: usize = kani::any();
        let y: usize = kani::any();
        kani::assume(rows > 0 && rows <= 512);
        kani::assume(ring < rows && shift < rows && y < rows);
        let raw = y + ring;
        let wrapped = if raw >= rows { raw - rows } else { raw };
        assert_eq!(wrapped, (y + ring) % rows);
        assert_eq!(1 + wrapped, ring_slot(rows, ring, y));
        let ring_down = (ring + rows - shift) % rows;
        if y >= shift {
            assert_eq!(ring_slot(rows, ring_down, y), ring_slot(rows, ring, y - shift));
        }
    }

    /// Proves packed UNORM16 color scaling never overflows and maps 0 -> 0 and 255 -> u16::MAX.
    #[kani::proof]
    fn pack_rgb_linear_is_exact() {
        let r: u8 = kani::any();
        let g: u8 = kani::any();
        let b: u8 = kani::any();
        let a: u16 = kani::any();
        let packed = pack_rgb([r, g, b], a, false);
        assert_eq!(packed[0], u16::from(r) * 257);
        assert_eq!(packed[1], u16::from(g) * 257);
        assert_eq!(packed[2], u16::from(b) * 257);
        assert_eq!(packed[3], a);
        if r == 255 {
            assert_eq!(packed[0], u16::MAX);
        }
    }
}
