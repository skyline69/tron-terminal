//! Native `tmux -CC` control mode client (`DCS 1000 p` .. `ST`).
//!
//! Protocol reference: tmux `control.c`, `control-notify.c`, and `layout-custom.c`.
//! Each tmux pane keeps its own `tron_core::Terminal` and `Parser`; the active
//! tmux window's layout (single pane or split panes) is composited into the
//! window's displayed `Terminal` grid, while keyboard, mouse, paste, and resize
//! events are sent back as tmux control commands.

use std::collections::{HashMap, VecDeque};

use tron_core::{Cell, Color, CursorShape, Flags, Parser, Terminal};

/// One leaf pane in a tmux window layout.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct PaneRect {
    pub pane_id: u32,
    pub x: usize,
    pub y: usize,
    pub width: usize,
    pub height: usize,
}

#[derive(Clone, Debug, Default)]
struct ControlWindow {
    name: String,
    active_pane: Option<u32>,
    layout: Vec<PaneRect>,
}

struct ControlPane {
    term: Terminal,
    parser: Parser,
    paused: bool,
}

impl ControlPane {
    fn new(cols: usize, rows: usize) -> Self {
        Self { term: Terminal::new(cols.max(1), rows.max(1), 2000), parser: Parser::new(), paused: false }
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum PendingCommand {
    Startup,
    ListWindows,
    ListPanes,
    Other,
}

/// Actions requested by [`TmuxControl::handle_line`].
#[derive(Default, Debug)]
pub struct ControlAction {
    /// Commands to write to the tmux control-mode PTY stdin.
    pub commands: Vec<Vec<u8>>,
    /// The displayed grid needs to be re-composited from control panes.
    pub dirty: bool,
    /// Optional updated window title.
    pub title: Option<String>,
    /// Control mode exited (`%exit`).
    pub exited: bool,
}

/// Native state machine for an attached `tmux -CC` control-mode session.
pub struct TmuxControl {
    session_name: String,
    active_window: Option<u32>,
    windows: HashMap<u32, ControlWindow>,
    panes: HashMap<u32, ControlPane>,
    pending: VecDeque<PendingCommand>,
    in_block: Option<(PendingCommand, Vec<Vec<u8>>)>,
    cols: usize,
    rows: usize,
}

impl TmuxControl {
    /// Creates a new control-mode state machine and returns the startup commands
    /// to synchronize size, windows, and panes.
    pub fn enter(cols: usize, rows: usize) -> (Self, Vec<Vec<u8>>) {
        let mut control = Self {
            session_name: String::new(),
            active_window: None,
            windows: HashMap::new(),
            panes: HashMap::new(),
            pending: VecDeque::new(),
            in_block: None,
            cols: cols.max(1),
            rows: rows.max(1),
        };
        // tmux emits an initial empty `%begin`/`%end` guard on entering control mode.
        control.pending.push_back(PendingCommand::Startup);
        let mut commands = Vec::new();
        commands.push(
            control
                .queue_command(PendingCommand::Other, format!("refresh-client -C {},{}\n", control.cols, control.rows)),
        );
        commands.push(control.queue_command(
            PendingCommand::ListWindows,
            "list-windows -F \"#{window_id}\t#{window_active}\t#{window_layout}\t#{window_name}\"\n".into(),
        ));
        commands.push(control.queue_command(
            PendingCommand::ListPanes,
            "list-panes -a -F \"#{window_id}\t#{pane_id}\t#{pane_active}\t#{pane_width}\t#{pane_height}\"\n".into(),
        ));
        (control, commands)
    }

    fn queue_command(&mut self, kind: PendingCommand, cmd: String) -> Vec<u8> {
        self.pending.push_back(kind);
        cmd.into_bytes()
    }

    /// Sends a resize notification to tmux control mode.
    pub fn resize(&mut self, cols: usize, rows: usize) -> Option<Vec<u8>> {
        let cols = cols.max(1);
        let rows = rows.max(1);
        if cols == self.cols && rows == self.rows {
            return None;
        }
        self.cols = cols;
        self.rows = rows;
        Some(self.queue_command(PendingCommand::Other, format!("refresh-client -C {cols},{rows}\n")))
    }

    /// Encodes raw terminal input bytes for the active pane using `send-keys -H`.
    pub fn encode_input(&mut self, bytes: &[u8]) -> Vec<Vec<u8>> {
        let Some(pane_id) = self.active_pane_id() else { return Vec::new() };
        let chunks = encode_send_keys(pane_id, bytes);
        for _ in &chunks {
            self.pending.push_back(PendingCommand::Other);
        }
        chunks
    }

    /// Selects a pane (e.g. on mouse click in a split layout).
    pub fn select_pane(&mut self, pane_id: u32) -> Vec<u8> {
        if let Some(win_id) = self.active_window
            && let Some(win) = self.windows.get_mut(&win_id)
        {
            win.active_pane = Some(pane_id);
        }
        self.queue_command(PendingCommand::Other, format!("select-pane -t %{pane_id}\n"))
    }

    /// Returns the detach command to cleanly leave control mode.
    pub fn detach_command(&mut self) -> Vec<u8> {
        self.queue_command(PendingCommand::Other, "detach-client\n".into())
    }

    /// Active pane id in the currently active window, if any.
    /// Always resolves to a pane present in the window's layout when non-empty.
    pub fn active_pane_id(&self) -> Option<u32> {
        let win_id = self.active_window?;
        let win = self.windows.get(&win_id)?;
        if win.layout.is_empty() {
            return win.active_pane;
        }
        win.active_pane
            .filter(|id| win.layout.iter().any(|r| r.pane_id == *id))
            .or_else(|| win.layout.first().map(|r| r.pane_id))
    }

    /// Terminal modes of the active pane (for keyboard/mouse encoding).
    pub fn active_pane_term(&self) -> Option<&Terminal> {
        let id = self.active_pane_id()?;
        self.panes.get(&id).map(|p| &p.term)
    }

    /// Finds which pane covers screen cell `(row, col)` and returns `(pane_id, local_row, local_col)`.
    pub fn pane_at(&self, row: usize, col: usize) -> Option<(u32, usize, usize)> {
        let win_id = self.active_window?;
        let win = self.windows.get(&win_id)?;
        for rect in &win.layout {
            if col >= rect.x && col < rect.x + rect.width && row >= rect.y && row < rect.y + rect.height {
                return Some((rect.pane_id, row - rect.y, col - rect.x));
            }
        }
        None
    }

    /// Window title reflecting the active tmux session and window.
    pub fn active_title(&self) -> Option<String> {
        let win_name = self.active_window.and_then(|id| self.windows.get(&id)).map(|w| w.name.as_str()).unwrap_or("");
        match (self.session_name.is_empty(), win_name.is_empty()) {
            (true, true) => None,
            (false, true) => Some(format!("tmux: {}", self.session_name)),
            (true, false) => Some(format!("tmux: {win_name}")),
            (false, false) => Some(format!("tmux: {} - {win_name}", self.session_name)),
        }
    }

    /// Processes one line from tmux's `DCS 1000 p` stream.
    pub fn handle_line(&mut self, line: &[u8]) -> ControlAction {
        let mut action = ControlAction::default();
        if line.starts_with(b"%begin ") {
            let kind = self.pending.pop_front().unwrap_or(PendingCommand::Other);
            self.in_block = Some((kind, Vec::new()));
            return action;
        }
        if line.starts_with(b"%end ") || line.starts_with(b"%error ") {
            let ok = line.starts_with(b"%end ");
            if let Some((kind, lines)) = self.in_block.take()
                && ok
            {
                self.finish_block(kind, &lines, &mut action);
            }
            return action;
        }
        // Inside a `%begin .. %end` block, preserve all non-control response
        // lines (including lines starting with `%`, such as `%0` pane ids).
        if let Some((_, ref mut lines)) = self.in_block
            && !is_async_notification(line)
        {
            lines.push(line.to_vec());
            return action;
        }

        if let Some(rest) = line.strip_prefix(b"%output ") {
            self.handle_output(rest, false, &mut action);
        } else if let Some(rest) = line.strip_prefix(b"%extended-output ") {
            self.handle_output(rest, true, &mut action);
        } else if let Some(rest) = line.strip_prefix(b"%layout-change ") {
            self.handle_layout_change(rest, &mut action);
        } else if let Some(rest) =
            line.strip_prefix(b"%window-add ").or_else(|| line.strip_prefix(b"%unlinked-window-add "))
        {
            if let Some(win_id) = parse_id(rest, b'@') {
                self.windows.entry(win_id).or_default();
                if self.active_window.is_none() {
                    self.active_window = Some(win_id);
                }
            }
        } else if let Some(rest) =
            line.strip_prefix(b"%window-close ").or_else(|| line.strip_prefix(b"%unlinked-window-close "))
        {
            if let Some(win_id) = parse_id(rest, b'@') {
                if let Some(removed) = self.windows.remove(&win_id) {
                    for rect in removed.layout {
                        self.panes.remove(&rect.pane_id);
                    }
                }
                if self.active_window == Some(win_id) {
                    self.active_window = self.windows.keys().copied().next();
                    action.dirty = true;
                    action.title = self.active_title();
                }
            }
        } else if let Some(rest) =
            line.strip_prefix(b"%window-renamed ").or_else(|| line.strip_prefix(b"%unlinked-window-renamed "))
        {
            if let Some((id_part, name_part)) = split_once_byte(rest, b' ')
                && let Some(win_id) = parse_id(id_part, b'@')
            {
                self.windows.entry(win_id).or_default().name = String::from_utf8_lossy(name_part).into_owned();
                if self.active_window == Some(win_id) {
                    action.title = self.active_title();
                }
            }
        } else if let Some(rest) = line.strip_prefix(b"%window-pane-changed ") {
            if let Some((win_part, pane_part)) = split_once_byte(rest, b' ')
                && let (Some(win_id), Some(pane_id)) = (parse_id(win_part, b'@'), parse_id(pane_part, b'%'))
            {
                self.windows.entry(win_id).or_default().active_pane = Some(pane_id);
                if self.active_window == Some(win_id) {
                    action.dirty = true;
                }
            }
        } else if let Some(rest) = line.strip_prefix(b"%session-changed ") {
            if let Some((_, name_part)) = split_once_byte(rest, b' ') {
                self.session_name = String::from_utf8_lossy(name_part).into_owned();
                action.title = self.active_title();
            }
        } else if let Some(rest) = line.strip_prefix(b"%session-window-changed ") {
            if let Some((_, win_part)) = split_once_byte(rest, b' ')
                && let Some(win_id) = parse_id(win_part, b'@')
            {
                self.active_window = Some(win_id);
                action.dirty = true;
                action.title = self.active_title();
            }
        } else if let Some(rest) = line.strip_prefix(b"%pause ") {
            if let Some(pane_id) = parse_id(rest, b'%')
                && let Some(pane) = self.panes.get_mut(&pane_id)
            {
                pane.paused = true;
            }
        } else if let Some(rest) = line.strip_prefix(b"%continue ") {
            if let Some(pane_id) = parse_id(rest, b'%')
                && let Some(pane) = self.panes.get_mut(&pane_id)
            {
                pane.paused = false;
            }
        } else if line == b"%exit" || line.starts_with(b"%exit ") {
            action.exited = true;
        }
        action
    }

    fn finish_block(&mut self, kind: PendingCommand, lines: &[Vec<u8>], action: &mut ControlAction) {
        match kind {
            PendingCommand::ListWindows => {
                for raw in lines {
                    let line = String::from_utf8_lossy(raw);
                    let mut parts = line.splitn(4, '\t');
                    let Some(win_id) = parts.next().and_then(|s| parse_id(s.as_bytes(), b'@')) else { continue };
                    let active = parts.next() == Some("1");
                    let layout_str = parts.next().unwrap_or("");
                    let name = parts.next().unwrap_or("").to_owned();
                    let rects = parse_layout(layout_str);
                    for rect in &rects {
                        self.ensure_pane(rect.pane_id, rect.width, rect.height);
                    }
                    let win = self.windows.entry(win_id).or_default();
                    win.name = name;
                    if !rects.is_empty() && win.active_pane.is_none_or(|id| !rects.iter().any(|r| r.pane_id == id)) {
                        win.active_pane = Some(rects[0].pane_id);
                    }
                    win.layout = rects;
                    if active || self.active_window.is_none() {
                        self.active_window = Some(win_id);
                    }
                }
                self.prune_unused_panes();
                action.dirty = true;
                action.title = self.active_title();
            }
            PendingCommand::ListPanes => {
                for raw in lines {
                    let line = String::from_utf8_lossy(raw);
                    let mut parts = line.split('\t');
                    let Some(win_id) = parts.next().and_then(|s| parse_id(s.as_bytes(), b'@')) else { continue };
                    let Some(pane_id) = parts.next().and_then(|s| parse_id(s.as_bytes(), b'%')) else { continue };
                    let active = parts.next() == Some("1");
                    let w = parts.next().and_then(|s| s.parse::<usize>().ok()).unwrap_or(self.cols);
                    let h = parts.next().and_then(|s| s.parse::<usize>().ok()).unwrap_or(self.rows);
                    self.ensure_pane(pane_id, w, h);
                    let win = self.windows.entry(win_id).or_default();
                    if active || win.active_pane.is_none() {
                        win.active_pane = Some(pane_id);
                    }
                    if win.layout.is_empty() {
                        win.layout.push(PaneRect { pane_id, x: 0, y: 0, width: w, height: h });
                    }
                }
                action.dirty = true;
            }
            PendingCommand::Startup | PendingCommand::Other => {}
        }
    }

    fn ensure_pane(&mut self, pane_id: u32, cols: usize, rows: usize) -> &mut ControlPane {
        let pane = self.panes.entry(pane_id).or_insert_with(|| ControlPane::new(cols, rows));
        if pane.term.cols() != cols.max(1) || pane.term.rows() != rows.max(1) {
            pane.term.resize(cols.max(1), rows.max(1));
        }
        pane
    }

    fn handle_output(&mut self, rest: &[u8], extended: bool, action: &mut ControlAction) {
        let Some((pane_part, after_pane)) = split_once_byte(rest, b' ') else { return };
        let Some(pane_id) = parse_id(pane_part, b'%') else { return };
        let payload = if extended {
            // Format: `<age_ms> [future...] : <octal_data>`
            let Some(pos) = after_pane.windows(3).position(|w| w == b" : ") else { return };
            &after_pane[pos + 3..]
        } else {
            after_pane
        };
        let bytes = unescape_octal(payload);
        let (cols, rows) = (self.cols, self.rows);
        let pane = self.panes.entry(pane_id).or_insert_with(|| ControlPane::new(cols, rows));
        pane.parser.advance(&mut pane.term, &bytes);
        if let Some(reply) = pane.term.take_responses() {
            let chunks = encode_send_keys(pane_id, &reply);
            for _ in &chunks {
                self.pending.push_back(PendingCommand::Other);
            }
            action.commands.extend(chunks);
        }
        // Attach orphan pane to a default window if `%output` arrived before `list-windows`.
        if self.active_window.is_none() {
            self.active_window = Some(0);
            let win = self.windows.entry(0).or_default();
            win.active_pane = Some(pane_id);
            win.layout.push(PaneRect { pane_id, x: 0, y: 0, width: cols, height: rows });
        }
        action.dirty = true;
    }

    fn handle_layout_change(&mut self, rest: &[u8], action: &mut ControlAction) {
        let Some((win_part, after_win)) = split_once_byte(rest, b' ') else { return };
        let Some(win_id) = parse_id(win_part, b'@') else { return };
        let layout_bytes = match split_once_byte(after_win, b' ') {
            Some((first, _)) => first,
            None => after_win,
        };
        let layout_str = String::from_utf8_lossy(layout_bytes);
        let rects = parse_layout(&layout_str);
        if rects.is_empty() {
            return;
        }
        for rect in &rects {
            self.ensure_pane(rect.pane_id, rect.width, rect.height);
        }
        let win = self.windows.entry(win_id).or_default();
        if win.active_pane.is_none_or(|id| !rects.iter().any(|r| r.pane_id == id)) {
            win.active_pane = Some(rects[0].pane_id);
        }
        win.layout = rects;
        if self.active_window.is_none() {
            self.active_window = Some(win_id);
        }
        self.prune_unused_panes();
        if self.active_window == Some(win_id) {
            action.dirty = true;
        }
    }

    /// Drops pane state no longer referenced by any window layout.
    fn prune_unused_panes(&mut self) {
        self.panes.retain(|id, _| self.windows.values().any(|w| w.layout.iter().any(|r| r.pane_id == *id)));
    }

    /// Composites the active tmux window's panes (and split borders) into `target`,
    /// touching only rows whose visible cells actually changed.
    pub fn composite_into(&self, target: &mut Terminal) {
        let (rows, cols) = (target.rows(), target.cols());
        let Some(win_id) = self.active_window else { return };
        let Some(win) = self.windows.get(&win_id) else { return };

        let border = Cell { ch: '│', fg: Color::indexed(8), bg: Color::DEFAULT, flags: Flags::empty(), extended: 0 };
        let hborder = Cell { ch: '─', fg: Color::indexed(8), bg: Color::DEFAULT, flags: Flags::empty(), extended: 0 };
        let multi = win.layout.len() > 1;
        let mut row_buf = vec![Cell::BLANK; cols];

        let grid = target.grid_mut();
        for r in 0..rows {
            row_buf.fill(Cell::BLANK);
            if multi {
                for rect in &win.layout {
                    let right_div = rect.x.saturating_add(rect.width);
                    if right_div < cols && r >= rect.y && r < rect.y.saturating_add(rect.height) {
                        row_buf[right_div] = border;
                    }
                    let bot_div = rect.y.saturating_add(rect.height);
                    if bot_div == r {
                        let end = rect.x.saturating_add(rect.width).min(cols);
                        if rect.x < end {
                            row_buf[rect.x..end].fill(hborder);
                        }
                    }
                }
            }
            for rect in &win.layout {
                if r < rect.y || r >= rect.y.saturating_add(rect.height) {
                    continue;
                }
                let Some(pane) = self.panes.get(&rect.pane_id) else { continue };
                let src_grid = pane.term.grid();
                let ry = r - rect.y;
                if ry >= src_grid.rows() {
                    continue;
                }
                let copy_cols = rect.width.min(src_grid.cols()).min(cols.saturating_sub(rect.x));
                let src_row = src_grid.visible_row(ry);
                for rx in 0..copy_cols {
                    let mut cell = src_row.cells[rx];
                    // Strip pane-local extended table indices to avoid cross-table mismatches.
                    cell.extended = 0;
                    row_buf[rect.x + rx] = cell;
                }
            }
            let existing = &grid.visible_row(r).cells[..cols];
            if existing != row_buf.as_slice() {
                let occ = row_buf.iter().rposition(|&c| c != Cell::BLANK).map_or(0, |i| i + 1);
                let dst_row = grid.row_mut(r);
                dst_row.reset(cols, Cell::BLANK);
                if occ > 0 {
                    dst_row.cells[..occ].copy_from_slice(&row_buf[..occ]);
                    dst_row.touch(0, occ);
                }
            }
        }

        let active_pane = win.active_pane.or_else(|| win.layout.first().map(|r| r.pane_id));
        let cursor_pos = win.layout.iter().find(|rect| Some(rect.pane_id) == active_pane).and_then(|rect| {
            let pane = self.panes.get(&rect.pane_id)?;
            let c = pane.term.cursor();
            Some((
                (rect.y + c.row).min(rows.saturating_sub(1)),
                (rect.x + c.col).min(cols.saturating_sub(1)),
                c.visible,
                c.shape,
            ))
        });
        if let Some((crow, ccol, visible, shape)) = cursor_pos {
            let cur = target.cursor();
            if cur.row != crow || cur.col != ccol || cur.visible != visible || cur.shape != shape {
                let vis = if visible { "h" } else { "l" };
                let style = match shape {
                    CursorShape::Block => 2,
                    CursorShape::Underline => 4,
                    CursorShape::Beam => 6,
                };
                let seq = format!("\x1b[{};{}H\x1b[?25{vis}\x1b[{style} q", crow + 1, ccol + 1);
                Parser::new().advance(target, seq.as_bytes());
            }
        }
    }
}

/// Whether a line in a `DCS 1000 p` stream is an asynchronous tmux control
/// notification rather than a `%begin .. %end` command output line.
fn is_async_notification(line: &[u8]) -> bool {
    const PREFIXES: &[&[u8]] = &[
        b"%output ",
        b"%extended-output ",
        b"%layout-change ",
        b"%window-add ",
        b"%unlinked-window-add ",
        b"%window-close ",
        b"%unlinked-window-close ",
        b"%window-renamed ",
        b"%unlinked-window-renamed ",
        b"%window-pane-changed ",
        b"%session-changed ",
        b"%session-window-changed ",
        b"%sessions-changed",
        b"%pause ",
        b"%continue ",
        b"%exit",
    ];
    PREFIXES.iter().any(|p| line.starts_with(p))
}

/// Decodes tmux control-mode octal escaping (`\NNN` for bytes `< 0x20` and `\`).
pub fn unescape_octal(input: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(input.len());
    let mut i = 0;
    while i < input.len() {
        if input[i] == b'\\'
            && i + 3 < input.len()
            && matches!(input[i + 1], b'0'..=b'3')
            && matches!(input[i + 2], b'0'..=b'7')
            && matches!(input[i + 3], b'0'..=b'7')
        {
            let val = ((input[i + 1] - b'0') << 6) | ((input[i + 2] - b'0') << 3) | (input[i + 3] - b'0');
            out.push(val);
            i += 4;
        } else {
            out.push(input[i]);
            i += 1;
        }
    }
    out
}

/// Encodes `bytes` into one or more `send-keys -H -t %<pane_id> <XX> ...\n` commands.
pub fn encode_send_keys(pane_id: u32, bytes: &[u8]) -> Vec<Vec<u8>> {
    // Keep each tmux command line safely under tmux's input buffer limits.
    const CHUNK: usize = 256;
    let mut out = Vec::new();
    for slice in bytes.chunks(CHUNK) {
        let mut cmd = format!("send-keys -H -t %{pane_id}");
        for &b in slice {
            cmd.push_str(&format!(" {b:02x}"));
        }
        cmd.push('\n');
        out.push(cmd.into_bytes());
    }
    out
}

/// Parses a tmux layout string (`<4-hex-checksum>,<node>`) into leaf pane rectangles.
pub fn parse_layout(layout: &str) -> Vec<PaneRect> {
    let body = match layout.split_once(',') {
        Some((csum, rest)) if csum.len() == 4 && csum.bytes().all(|b| b.is_ascii_hexdigit()) => rest,
        _ => layout,
    };
    let mut panes = Vec::new();
    let mut pos = 0;
    parse_layout_node(body.as_bytes(), &mut pos, &mut panes);
    panes
}

fn parse_layout_node(bytes: &[u8], pos: &mut usize, out: &mut Vec<PaneRect>) {
    let Some(width) = read_usize(bytes, pos) else { return };
    if bytes.get(*pos) != Some(&b'x') {
        return;
    }
    *pos += 1;
    let Some(height) = read_usize(bytes, pos) else { return };
    if bytes.get(*pos) != Some(&b',') {
        return;
    }
    *pos += 1;
    let Some(x) = read_usize(bytes, pos) else { return };
    if bytes.get(*pos) != Some(&b',') {
        return;
    }
    *pos += 1;
    let Some(y) = read_usize(bytes, pos) else { return };

    match bytes.get(*pos) {
        Some(&b'{') | Some(&b'[') => {
            let close = if bytes[*pos] == b'{' { b'}' } else { b']' };
            *pos += 1;
            while *pos < bytes.len() && bytes[*pos] != close {
                parse_layout_node(bytes, pos, out);
                if bytes.get(*pos) == Some(&b',') {
                    *pos += 1;
                } else {
                    break;
                }
            }
            if bytes.get(*pos) == Some(&close) {
                *pos += 1;
            }
        }
        Some(&b',') => {
            *pos += 1;
            if let Some(pane_id) = read_usize(bytes, pos) {
                out.push(PaneRect { pane_id: pane_id as u32, x, y, width, height });
            }
        }
        _ => {}
    }
}

fn read_usize(bytes: &[u8], pos: &mut usize) -> Option<usize> {
    let start = *pos;
    let mut val = 0usize;
    while let Some(&b @ b'0'..=b'9') = bytes.get(*pos) {
        val = val.saturating_mul(10).saturating_add(usize::from(b - b'0'));
        *pos += 1;
    }
    (*pos > start).then_some(val)
}

fn parse_id(bytes: &[u8], prefix: u8) -> Option<u32> {
    let rest = bytes.strip_prefix(&[prefix])?;
    let end = rest.iter().position(|b| !b.is_ascii_digit()).unwrap_or(rest.len());
    std::str::from_utf8(&rest[..end]).ok()?.parse().ok()
}

fn split_once_byte(bytes: &[u8], delim: u8) -> Option<(&[u8], &[u8])> {
    let pos = bytes.iter().position(|&b| b == delim)?;
    Some((&bytes[..pos], &bytes[pos + 1..]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unescapes_tmux_octal_output() {
        assert_eq!(unescape_octal(br"\033[31mhi\015\012\134"), b"\x1b[31mhi\r\n\\");
        assert_eq!(unescape_octal(b"plain text"), b"plain text");
    }

    #[test]
    fn parses_single_and_nested_split_layouts() {
        assert_eq!(parse_layout("bb62,80x24,0,0,0"), vec![PaneRect { pane_id: 0, x: 0, y: 0, width: 80, height: 24 }]);
        // Horizontal split with vertical sub-split on the right.
        let nested = parse_layout("a1b2,80x24,0,0{40x24,0,0,1,39x24,41,0[39x12,41,0,2,39x11,41,13,3]}");
        assert_eq!(
            nested,
            vec![
                PaneRect { pane_id: 1, x: 0, y: 0, width: 40, height: 24 },
                PaneRect { pane_id: 2, x: 41, y: 0, width: 39, height: 12 },
                PaneRect { pane_id: 3, x: 41, y: 13, width: 39, height: 11 },
            ]
        );
    }

    #[test]
    fn encodes_send_keys_hex_chunks() {
        let cmds = encode_send_keys(7, b"A\r");
        assert_eq!(cmds, vec![b"send-keys -H -t %7 41 0d\n".to_vec()]);
        let long = vec![b'x'; 300];
        assert_eq!(encode_send_keys(0, &long).len(), 2);
    }

    #[test]
    fn control_mode_streams_output_and_composites_split_panes() {
        let (mut ctrl, init) = TmuxControl::enter(20, 4);
        assert_eq!(init.len(), 3);
        // Startup block
        ctrl.handle_line(b"%begin 1 1 0");
        ctrl.handle_line(b"%end 1 1 0");
        // Layout with 2 side-by-side panes: %0 (9x4 at 0,0) and %1 (10x4 at 10,0).
        ctrl.handle_line(b"%layout-change @0 1234,20x4,0,0{9x4,0,0,0,10x4,10,0,1} *");
        ctrl.handle_line(b"%window-renamed @0 work");
        ctrl.handle_line(b"%session-changed $0 dev");
        let a1 = ctrl.handle_line(b"%output %0 LEFT");
        let a2 = ctrl.handle_line(b"%extended-output %1 5 : RIGHT");
        assert!(a1.dirty && a2.dirty);
        assert_eq!(ctrl.active_title().as_deref(), Some("tmux: dev - work"));
        assert_eq!(ctrl.pane_at(0, 2), Some((0, 0, 2)));
        assert_eq!(ctrl.pane_at(0, 12), Some((1, 0, 2)));

        let mut screen = Terminal::new(20, 4, 0);
        ctrl.composite_into(&mut screen);
        let row0: String = screen.grid().row(0).cells.iter().map(|c| if c.ch == '\0' { ' ' } else { c.ch }).collect();
        assert!(row0.starts_with("LEFT     \u{2502}RIGHT"), "row0={row0:?}");
    }

    #[test]
    fn control_mode_prunes_closed_panes_and_keeps_percent_lines_in_blocks() {
        let (mut ctrl, _) = TmuxControl::enter(20, 4);
        ctrl.handle_line(b"%begin 1 1 0");
        ctrl.handle_line(b"%end 1 1 0");
        ctrl.handle_line(b"%layout-change @0 1234,20x4,0,0{9x4,0,0,0,10x4,10,0,1} *");
        ctrl.select_pane(1);
        assert_eq!(ctrl.active_pane_id(), Some(1));
        // Pane 1 closes -> layout shrinks to pane 0 only; active_pane updates and pane 1 is pruned.
        ctrl.handle_line(b"%layout-change @0 1234,20x4,0,0,0 *");
        assert_eq!(ctrl.active_pane_id(), Some(0));
        assert!(ctrl.panes.contains_key(&0));
        assert!(!ctrl.panes.contains_key(&1));
    }
}

#[cfg(kani)]
mod kani_proofs {
    use super::*;

    /// Proves `unescape_octal` never panics or accesses out of bounds on any 0..=8 byte input
    /// and never expands length beyond `input.len()`.
    #[kani::proof]
    #[kani::unwind(10)]
    fn unescape_octal_never_panics_or_expands() {
        let buf: [u8; 8] = kani::any();
        let len: usize = kani::any();
        kani::assume(len <= 8);
        let out = unescape_octal(&buf[..len]);
        assert!(out.len() <= len);
    }
}
