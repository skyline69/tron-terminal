//! Hybrid `ratatui` + Graphics 3D (`G3`) interactive scene inspector.
//!
//! Demonstrates the full bidirectional `G3` TUI platform:
//! - `U=1` Kitty Unicode placeholder cells clipping a live 120 fps GPU 3D viewport
//!   inside a `ratatui` center pane
//! - `pick=1` 3D raycast clicking: click any mesh in 3D to select it in the left scene tree
//! - `in=app` camera telemetry (`e=cam`) updating live in the right inspector
//! - `a=u` live JSON mutations (toggle node visibility, nudge transforms, debug bounding boxes,
//!   switch shading presets, switch live hover cursors)
//!
//! Run inside a Tron window:
//! ```sh
//! cargo run -p tron-3d --example inspector_tui
//! # Or inspect any Blender `.glb` export:
//! cargo run -p tron-3d --example inspector_tui -- path/to/scene.glb
//! ```

use std::collections::HashMap;
use std::fs;
use std::io::{self, Read, Write};
use std::os::fd::AsFd;
use std::path::PathBuf;

use ratatui::buffer::Buffer;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, List, ListItem, Paragraph, Widget};
use rustix::event::{PollFd, PollFlags, poll};
use rustix::termios::{OptionalActions, Termios, tcgetattr, tcgetwinsize, tcsetattr};
use tron_3d::{
    CamEvent, DeleteSelector, G3Event, PickEvent, PlaceOptions, UpdateOptions, build_inspector_demo_glb, decode_glb,
    encode_delete, encode_place, encode_transmit_and_place_inline, encode_update, parse_g3_event, placeholder_cell_str,
    placeholder_fg_rgb,
};
use tron_core::{InteractionMode, PLACEHOLDER, ShadingMode, ViewportBackground, ViewportCursor};

const ASSET_ID: u32 = 1;
const PLACEMENT_ID: u32 = 0;

struct RawTerminalGuard {
    original: Termios,
}

impl RawTerminalGuard {
    fn enter() -> io::Result<Self> {
        let stdin = io::stdin();
        let original = tcgetattr(stdin.as_fd()).map_err(io::Error::from)?;
        let mut raw = original.clone();
        raw.make_raw();
        tcsetattr(stdin.as_fd(), OptionalActions::Now, &raw).map_err(io::Error::from)?;
        let mut out = io::stdout().lock();
        out.write_all(b"\x1b[?1049h\x1b[?25l\x1b[2J")?;
        out.flush()?;
        Ok(Self { original })
    }
}

impl Drop for RawTerminalGuard {
    fn drop(&mut self) {
        let mut out = io::stdout().lock();
        let _ = out.write_all(&encode_delete(DeleteSelector::Asset(ASSET_ID), 2));
        let _ = out.write_all(b"\x1b[?25h\x1b[?1049l");
        let _ = out.flush();
        let stdin = io::stdin();
        let _ = tcsetattr(stdin.as_fd(), OptionalActions::Now, &self.original);
    }
}

struct NodeEntry {
    index: usize,
    name: String,
    visible: bool,
    offset_x: f32,
}

struct InspectorApp {
    title: String,
    nodes: Vec<NodeEntry>,
    selected: usize,
    shading: ShadingMode,
    cursor_idx: usize,
    show_bounds: bool,
    bounds_min: [f32; 3],
    bounds_max: [f32; 3],
    last_pick: Option<PickEvent>,
    last_cam: Option<CamEvent>,
    viewport_size: (u32, u32),
    prev_buf: Option<Buffer>,
}

const CURSORS: [&str; 4] = ["grab", "crosshair", "pointer", "move"];

impl InspectorApp {
    fn send_update(&self, out: &mut impl Write) -> io::Result<()> {
        let mut visibility: HashMap<String, bool> = HashMap::new();
        let mut transforms: HashMap<String, serde_json::Value> = HashMap::new();
        for n in &self.nodes {
            visibility.insert(n.name.clone(), n.visible);
            if n.offset_x.abs() > 1e-4 {
                transforms.insert(n.name.clone(), serde_json::json!({ "t": [n.offset_x, 0.0, 0.0] }));
            }
        }
        let debug = if self.show_bounds {
            serde_json::json!({
                "boxes": [{
                    "min": self.bounds_min,
                    "max": self.bounds_max,
                    "rgba": [79, 214, 255, 220]
                }]
            })
        } else {
            serde_json::json!({ "boxes": [] })
        };
        let json = serde_json::json!({
            "visibility": visibility,
            "transforms": transforms,
            "debug": debug,
        })
        .to_string();
        let opts = UpdateOptions {
            placement_id: Some(PLACEMENT_ID),
            shading: Some(self.shading),
            cursor: Some(ViewportCursor::Named(CURSORS[self.cursor_idx].to_owned())),
            json_payload: Some(&json),
            quiet: 2,
            ..UpdateOptions::default()
        };
        out.write_all(&encode_update(ASSET_ID, &opts))
    }

    fn render(&mut self, width: u16, height: u16, out: &mut impl Write) -> io::Result<()> {
        let area = Rect::new(0, 0, width.max(40), height.max(12));
        let mut buf = Buffer::empty(area);

        let cols = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Length(24), Constraint::Min(20), Constraint::Length(30)])
            .split(area);

        let vp_inner = Block::default().borders(Borders::ALL).inner(cols[1]);
        let vp_cols = u32::from(vp_inner.width.max(1));
        let vp_rows = u32::from(vp_inner.height.max(1));
        if (vp_cols, vp_rows) != self.viewport_size {
            self.viewport_size = (vp_cols, vp_rows);
            let opts = PlaceOptions {
                cols: vp_cols,
                rows: vp_rows,
                no_cursor_move: true,
                placeholder: true,
                shading: self.shading,
                background: ViewportBackground::Transparent,
                interaction: InteractionMode::App,
                cursor: ViewportCursor::Named(CURSORS[self.cursor_idx].to_owned()),
                pick: true,
                quiet: 2,
                ..PlaceOptions::default()
            };
            out.write_all(&encode_place(ASSET_ID, PLACEMENT_ID, &opts))?;
            self.send_update(out)?;
        }

        // Left: Scene Graph
        let items: Vec<ListItem<'_>> = self
            .nodes
            .iter()
            .enumerate()
            .map(|(i, n)| {
                let marker = if i == self.selected { "▸ " } else { "  " };
                let vis = if n.visible { "[x]" } else { "[ ]" };
                let style = if i == self.selected {
                    Style::default().fg(Color::Rgb(79, 214, 255)).add_modifier(Modifier::BOLD)
                } else if !n.visible {
                    Style::default().fg(Color::DarkGray)
                } else {
                    Style::default().fg(Color::White)
                };
                ListItem::new(Line::from(Span::styled(format!("{marker}{vis} {}", n.name), style)))
            })
            .collect();
        List::new(items)
            .block(
                Block::default()
                    .title(format!(" Scene ({}) ", self.nodes.len()))
                    .borders(Borders::ALL)
                    .border_style(Style::default().fg(Color::Rgb(79, 214, 255))),
            )
            .render(cols[0], &mut buf);

        // Center: 3D Viewport frame (inner cells carry U+10EEEE placeholders)
        Block::default()
            .title(format!(" {} · U=1 · pick=1 ", self.title))
            .borders(Borders::ALL)
            .border_style(Style::default().fg(Color::Rgb(255, 79, 216)))
            .render(cols[1], &mut buf);

        let (fg_r, fg_g, fg_b) = placeholder_fg_rgb(ASSET_ID);
        let placeholder_cont = PLACEHOLDER.to_string();
        for r in 0..vp_inner.height {
            for c in 0..vp_inner.width {
                let Some(cell) = buf.cell_mut((vp_inner.x + c, vp_inner.y + r)) else { continue };
                if c == 0 {
                    // Only the first cell of each row carries row/col diacritics; subsequent cells
                    // on the same row use bare `U+10EEEE` continuation cells per the Kitty spec.
                    if let Some(sym) = placeholder_cell_str(ASSET_ID, u32::from(r), 0) {
                        cell.set_symbol(&sym);
                    }
                } else {
                    cell.set_symbol(&placeholder_cont);
                }
                cell.set_fg(Color::Rgb(fg_r, fg_g, fg_b));
            }
        }

        // Right: Inspector & Telemetry
        let shading_label = match self.shading {
            ShadingMode::Pbr => "PBR (1)",
            ShadingMode::Matcap => "Matcap (2)",
            ShadingMode::Wireframe => "Wireframe (3)",
            ShadingMode::Normals => "Normals (4)",
            ShadingMode::Unlit => "Unlit (5)",
        };
        let pick_lines = match &self.last_pick {
            Some(p) => vec![
                Line::from(format!("Node: {}", p.node_name.as_deref().unwrap_or("<unnamed>"))),
                Line::from(format!("Pos:  {:.2}, {:.2}, {:.2}", p.world_pos[0], p.world_pos[1], p.world_pos[2])),
            ],
            None => vec![Line::from(Span::styled("Click a mesh in 3D!", Style::default().fg(Color::DarkGray)))],
        };
        let cam_line = match self.last_cam {
            Some(c) => Line::from(format!("yaw {:.0}° pitch {:.0}° d={:.2}", c.yaw_deg, c.pitch_deg, c.distance)),
            None => Line::from(Span::styled("Drag 3D viewport to orbit", Style::default().fg(Color::DarkGray))),
        };
        let mut info = vec![
            Line::from(Span::styled(
                "Shading",
                Style::default().fg(Color::Rgb(79, 214, 255)).add_modifier(Modifier::BOLD),
            )),
            Line::from(format!("  {shading_label}")),
            Line::from(""),
            Line::from(Span::styled(
                "Cursor Tool",
                Style::default().fg(Color::Rgb(79, 214, 255)).add_modifier(Modifier::BOLD),
            )),
            Line::from(format!("  {} (press c)", CURSORS[self.cursor_idx])),
            Line::from(format!("  Bounds box: {} (b)", if self.show_bounds { "ON" } else { "off" })),
            Line::from(""),
            Line::from(Span::styled(
                "Last 3D Pick",
                Style::default().fg(Color::Rgb(255, 79, 216)).add_modifier(Modifier::BOLD),
            )),
        ];
        info.extend(pick_lines);
        info.push(Line::from(""));
        info.push(Line::from(Span::styled(
            "Camera (e=cam)",
            Style::default().fg(Color::Rgb(79, 214, 255)).add_modifier(Modifier::BOLD),
        )));
        info.push(cam_line);
        info.push(Line::from(""));
        info.push(Line::from(Span::styled("Keys", Style::default().fg(Color::Yellow))));
        info.push(Line::from(" ↑/↓  select node"));
        info.push(Line::from(" v    toggle visibility"));
        info.push(Line::from(" h/l  nudge node X"));
        info.push(Line::from(" 1-5  shading preset"));
        info.push(Line::from(" b/c  bounds / cursor"));
        info.push(Line::from(" q    quit"));

        Paragraph::new(info)
            .block(
                Block::default()
                    .title(" Inspector ")
                    .borders(Borders::ALL)
                    .border_style(Style::default().fg(Color::Rgb(79, 214, 255))),
            )
            .render(cols[2], &mut buf);

        flush_buffer_ansi(&buf, self.prev_buf.as_ref(), out)?;
        self.prev_buf = Some(buf);
        out.flush()
    }
}

fn flush_buffer_ansi(buf: &Buffer, prev: Option<&Buffer>, out: &mut impl Write) -> io::Result<()> {
    let diff = prev.filter(|p| p.area == buf.area);
    let mut frame = String::with_capacity(if diff.is_some() {
        512
    } else {
        buf.area.width as usize * buf.area.height as usize * 6
    });
    frame.push_str("\x1b[?2026h");
    let mut last_fg: Option<Color> = None;
    let mut last_bold = false;
    let mut cursor_pos: Option<(u16, u16)> = None;
    for y in 0..buf.area.height {
        for x in 0..buf.area.width {
            let Some(cell) = buf.cell((x, y)) else { continue };
            if let Some(prev_buf) = diff
                && prev_buf.cell((x, y)) == Some(cell)
            {
                continue;
            }
            if cursor_pos != Some((x, y)) {
                frame.push_str(&format!("\x1b[{};{}H", y + 1, x + 1));
            }
            let bold = cell.modifier.contains(Modifier::BOLD);
            if bold != last_bold {
                frame.push_str(if bold { "\x1b[1m" } else { "\x1b[22m" });
                last_bold = bold;
            }
            if last_fg != Some(cell.fg) {
                match cell.fg {
                    Color::Rgb(r, g, b) => frame.push_str(&format!("\x1b[38;2;{r};{g};{b}m")),
                    Color::Yellow => frame.push_str("\x1b[33m"),
                    Color::DarkGray => frame.push_str("\x1b[90m"),
                    Color::White => frame.push_str("\x1b[37m"),
                    _ => frame.push_str("\x1b[39m"),
                }
                last_fg = Some(cell.fg);
            }
            frame.push_str(cell.symbol());
            cursor_pos = Some((x + 1, y));
        }
    }
    if cursor_pos.is_none() {
        return Ok(());
    }
    frame.push_str("\x1b[0m\x1b[?2026l");
    out.write_all(frame.as_bytes())
}

fn terminal_size() -> (u16, u16) {
    let stdout = io::stdout();
    match tcgetwinsize(stdout.as_fd()) {
        Ok(ws) if ws.ws_col > 0 && ws.ws_row > 0 => (ws.ws_col, ws.ws_row),
        _ => (100, 30),
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let path = std::env::args_os().nth(1).map(PathBuf::from);
    let (title, glb_bytes) = match path {
        Some(p) => {
            let name = p.file_name().and_then(|s| s.to_str()).unwrap_or("scene.glb").to_owned();
            (name, fs::read(&p)?)
        }
        None => ("Tron3D Inspector Demo".to_owned(), build_inspector_demo_glb()),
    };

    let decoded = decode_glb(&glb_bytes)?;
    let nodes: Vec<NodeEntry> = decoded
        .nodes
        .iter()
        .enumerate()
        .filter(|(_, n)| n.mesh.is_some())
        .map(|(idx, n)| NodeEntry {
            index: idx,
            name: n.name.clone().unwrap_or_else(|| format!("#{idx}")),
            visible: true,
            offset_x: 0.0,
        })
        .collect();
    let r = decoded.bounds_radius;
    let c = decoded.bounds_center;
    let mut app = InspectorApp {
        title,
        nodes,
        selected: 0,
        shading: ShadingMode::Pbr,
        cursor_idx: 0,
        show_bounds: false,
        bounds_min: [c[0] - r, c[1] - r, c[2] - r],
        bounds_max: [c[0] + r, c[1] + r, c[2] + r],
        last_pick: None,
        last_cam: None,
        viewport_size: (0, 0),
        prev_buf: None,
    };

    let _guard = RawTerminalGuard::enter()?;
    let (mut w, mut h) = terminal_size();

    {
        let mut out = io::stdout().lock();
        // Initial load + virtual placement (resized cleanly in first render).
        let init_opts = PlaceOptions {
            cols: 40,
            rows: 16,
            no_cursor_move: true,
            placeholder: true,
            shading: app.shading,
            background: ViewportBackground::Transparent,
            interaction: InteractionMode::App,
            cursor: ViewportCursor::Named(CURSORS[app.cursor_idx].to_owned()),
            pick: true,
            quiet: 2,
            ..PlaceOptions::default()
        };
        out.write_all(&encode_transmit_and_place_inline(ASSET_ID, PLACEMENT_ID, &glb_bytes, true, &init_opts))?;
        app.render(w, h, &mut out)?;
    }

    let stdin = io::stdin();
    let mut buf = [0u8; 4096];
    let mut pending = Vec::<u8>::new();

    loop {
        let mut pfd = [PollFd::new(&stdin, PollFlags::IN)];
        let ready = poll(&mut pfd, Some(&rustix::event::Timespec { tv_sec: 0, tv_nsec: 50_000_000 }))?;
        let (nw, nh) = terminal_size();
        let mut dirty = (nw, nh) != (w, h);
        w = nw;
        h = nh;

        if ready > 0 {
            let n = stdin.lock().read(&mut buf)?;
            if n == 0 {
                break;
            }
            pending.extend_from_slice(&buf[..n]);

            // Drain any complete `ESC _ G3 ... ESC \` events or key presses.
            while !pending.is_empty() {
                if pending.starts_with(b"\x1b_G3") {
                    if let Some(st) = pending.windows(2).position(|win| win == b"\x1b\\") {
                        let body = pending[4..st].to_vec();
                        pending.drain(..st + 2);
                        if let Some(ev) = parse_g3_event(&body) {
                            match ev {
                                G3Event::Pick(pick) => {
                                    if let Some(pos) = app.nodes.iter().position(|n| n.index == pick.node_index) {
                                        app.selected = pos;
                                    }
                                    app.last_pick = Some(pick);
                                    dirty = true;
                                }
                                G3Event::Cam(cam) => {
                                    app.last_cam = Some(cam);
                                    dirty = true;
                                }
                            }
                        }
                        continue;
                    }
                    // Wait for rest of APC frame.
                    break;
                }
                if pending.starts_with(b"\x1b[A") {
                    pending.drain(..3);
                    if !app.nodes.is_empty() {
                        app.selected = app.selected.saturating_sub(1);
                        dirty = true;
                    }
                    continue;
                }
                if pending.starts_with(b"\x1b[B") {
                    pending.drain(..3);
                    if !app.nodes.is_empty() {
                        app.selected = (app.selected + 1).min(app.nodes.len() - 1);
                        dirty = true;
                    }
                    continue;
                }
                if pending[0] == 0x1b && pending.len() < 4 {
                    break;
                }
                let b = pending.remove(0);
                let mut send_upd = false;
                match b {
                    b'q' | b'Q' | 0x03 => return Ok(()),
                    b'k' if !app.nodes.is_empty() => {
                        app.selected = app.selected.saturating_sub(1);
                        dirty = true;
                    }
                    b'j' if !app.nodes.is_empty() => {
                        app.selected = (app.selected + 1).min(app.nodes.len() - 1);
                        dirty = true;
                    }
                    b'v' => {
                        if let Some(node) = app.nodes.get_mut(app.selected) {
                            node.visible = !node.visible;
                            send_upd = true;
                            dirty = true;
                        }
                    }
                    b'h' => {
                        if let Some(node) = app.nodes.get_mut(app.selected) {
                            node.offset_x -= 0.2;
                            send_upd = true;
                            dirty = true;
                        }
                    }
                    b'l' => {
                        if let Some(node) = app.nodes.get_mut(app.selected) {
                            node.offset_x += 0.2;
                            send_upd = true;
                            dirty = true;
                        }
                    }
                    b'b' => {
                        app.show_bounds = !app.show_bounds;
                        send_upd = true;
                        dirty = true;
                    }
                    b'c' => {
                        app.cursor_idx = (app.cursor_idx + 1) % CURSORS.len();
                        send_upd = true;
                        dirty = true;
                    }
                    b'1' => {
                        app.shading = ShadingMode::Pbr;
                        send_upd = true;
                        dirty = true;
                    }
                    b'2' => {
                        app.shading = ShadingMode::Matcap;
                        send_upd = true;
                        dirty = true;
                    }
                    b'3' => {
                        app.shading = ShadingMode::Wireframe;
                        send_upd = true;
                        dirty = true;
                    }
                    b'4' => {
                        app.shading = ShadingMode::Normals;
                        send_upd = true;
                        dirty = true;
                    }
                    b'5' => {
                        app.shading = ShadingMode::Unlit;
                        send_upd = true;
                        dirty = true;
                    }
                    b'r' => {
                        for n in &mut app.nodes {
                            n.visible = true;
                            n.offset_x = 0.0;
                        }
                        send_upd = true;
                        dirty = true;
                    }
                    _ => {}
                }
                if send_upd {
                    let mut out = io::stdout().lock();
                    app.send_update(&mut out)?;
                    out.flush()?;
                }
            }
        }

        if dirty {
            let mut out = io::stdout().lock();
            app.render(w, h, &mut out)?;
        }
    }
    Ok(())
}
