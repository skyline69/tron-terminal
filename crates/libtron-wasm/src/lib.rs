//! WebAssembly (`wasm32-unknown-unknown`) & WebGPU-ready bindings for `libtron`.
//!
//! Exposes Tron's VT parser, cell grid, incremental damage tracking, flat
//! GPU-uploadable cell buffer (`packed_cells()`), keyboard/mouse encoders, and
//! Graphics 3D (`G3`) viewport metadata for browser WebGPU terminals.

use libtron::input::{Key, KeyEvent, KeyLocation, KeyModes, KeyState, Mods, NamedKey, PhysicalKey};
use libtron::{
    Color, ColorKind, CursorShape, Flags, InteractionMode, Modes, Palette, Parser, ShadingMode, Snapshot, Terminal,
    mouse,
};
use serde::Serialize;
use tron_3d::{G3Event, parse_g3_event};
use wasm_bindgen::prelude::*;

#[derive(Serialize)]
struct JsScene3dPlacement {
    asset_id: u32,
    placement_id: u32,
    line: i64,
    col: usize,
    cols: u32,
    rows: u32,
    z: i32,
    shading: &'static str,
    interaction: &'static str,
    alt_screen: bool,
    virtual_placement: bool,
    pick: bool,
}

#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
enum JsG3Event {
    Pick {
        asset_id: u32,
        placement_id: u32,
        button: u8,
        node_index: usize,
        node_name: Option<String>,
        world_pos: [f32; 3],
        world_normal: [f32; 3],
    },
    Cam {
        asset_id: u32,
        placement_id: u32,
        yaw_deg: f32,
        pitch_deg: f32,
        distance: f32,
        target: [f32; 3],
        fov_deg: f32,
    },
}

/// Browser / WebAssembly handle combining `Terminal`, `Parser`, and reusable `Snapshot`.
#[wasm_bindgen]
pub struct WasmTerminal {
    term: Terminal,
    parser: Parser,
    snapshot: Snapshot,
}

#[wasm_bindgen]
impl WasmTerminal {
    #[wasm_bindgen(constructor)]
    pub fn new(cols: usize, rows: usize, scrollback: usize) -> Self {
        let mut term = Terminal::new(cols.max(1), rows.max(1), scrollback);
        let mut snapshot = Snapshot::default();
        term.snapshot(&mut snapshot);
        Self { term, parser: Parser::new(), snapshot }
    }

    /// Feeds raw VT / UTF-8 / Kitty / G3 bytes into the parser.
    pub fn advance(&mut self, bytes: &[u8]) {
        self.parser.advance(&mut self.term, bytes);
    }

    /// Resizes the terminal grid and reflows scrollback lines.
    pub fn resize(&mut self, cols: usize, rows: usize) {
        self.term.resize(cols.max(1), rows.max(1));
    }

    /// Sets physical cell pixel dimensions used for Kitty graphics & `G3` placements.
    pub fn set_cell_pixels(&mut self, width: u32, height: u32) {
        self.term.set_cell_pixels(width, height);
    }

    /// Captures the next incremental viewport snapshot.
    pub fn snapshot(&mut self) {
        self.term.snapshot(&mut self.snapshot);
    }

    /// Drains queued terminal response bytes (`DA1`, `G3a=q`, etc.).
    pub fn take_responses(&mut self) -> Vec<u8> {
        self.term.take_responses().unwrap_or_default()
    }

    pub fn cols(&self) -> usize {
        self.snapshot.cols
    }

    pub fn rows(&self) -> usize {
        self.snapshot.rows()
    }

    pub fn top_line(&self) -> i64 {
        self.snapshot.top_line
    }

    pub fn alt_screen(&self) -> bool {
        self.snapshot.alt_screen
    }

    pub fn modes_bits(&self) -> u32 {
        self.term.modes().bits()
    }

    pub fn title(&self) -> String {
        self.term.title().to_owned()
    }

    pub fn cursor_row(&self) -> usize {
        self.snapshot.cursor().row
    }

    pub fn cursor_col(&self) -> usize {
        self.snapshot.cursor().col
    }

    pub fn cursor_visible(&self) -> bool {
        self.snapshot.cursor().visible
    }

    /// `0 = Block`, `1 = Beam`, `2 = Underline`.
    pub fn cursor_shape(&self) -> u8 {
        match self.snapshot.cursor().shape {
            CursorShape::Block => 0,
            CursorShape::Beam => 1,
            CursorShape::Underline => 2,
        }
    }

    /// Per-row damage flags (`1` if row changed since previous snapshot, else `0`).
    pub fn damaged_rows(&self) -> Vec<u8> {
        self.snapshot.damaged.iter().map(|&d| u8::from(d)).collect()
    }

    /// Trimmed plain UTF-8 text of viewport `row`.
    pub fn row_text(&self, row: usize) -> String {
        let Some(grid_row) = self.snapshot.rows.get(row) else {
            return String::new();
        };
        let end = grid_row.occupied().min(grid_row.cells.len());
        let mut out = String::with_capacity(end);
        for (col, cell) in grid_row.cells[..end].iter().enumerate() {
            if cell.flags.contains(Flags::WIDE_SPACER) {
                continue;
            }
            out.push(if cell.ch == '\0' { ' ' } else { cell.ch });
            if cell.flags.contains(Flags::GRAPHEME)
                && let Some(extra) = grid_row.combining(col)
            {
                out.push_str(extra);
            }
        }
        out.trim_end_matches(' ').to_owned()
    }

    /// Packs the entire viewport grid into a flat WebGPU-ready `Uint32Array` buffer
    /// (`4 u32`s per cell: `[codepoint, fg_rgba_packed, bg_rgba_packed, flags | (ext << 16)]`)
    /// suitable for direct upload via `GPUQueue.writeBuffer`.
    pub fn packed_cells(&self) -> Vec<u32> {
        let cols = self.snapshot.cols;
        let rows = self.snapshot.rows();
        let mut buf = Vec::with_capacity(cols.saturating_mul(rows).saturating_mul(4));
        let palette = &self.snapshot.palette;
        for grid_row in &self.snapshot.rows {
            for col in 0..cols {
                let cell = grid_row.cells.get(col).copied().unwrap_or_default();
                let ch = if cell.ch == '\0' { ' ' } else { cell.ch };
                let fg = pack_color(cell.fg, palette, true);
                let bg = pack_color(cell.bg, palette, false);
                let meta = u32::from(cell.flags.bits()) | (u32::from(cell.extended) << 16);
                buf.extend_from_slice(&[ch as u32, fg, bg, meta]);
            }
        }
        buf
    }

    /// Serializes active Graphics 3D (`G3`) viewport placements as JSON for browser WebGPU rendering.
    pub fn scene3d_placements_json(&self) -> String {
        let items: Vec<JsScene3dPlacement> = self
            .snapshot
            .scene3d_placements
            .iter()
            .map(|p| JsScene3dPlacement {
                asset_id: p.asset_id,
                placement_id: p.placement_id,
                line: p.line,
                col: p.col,
                cols: p.cols,
                rows: p.rows,
                z: p.z,
                shading: match p.shading {
                    ShadingMode::Pbr => "pbr",
                    ShadingMode::Matcap => "matcap",
                    ShadingMode::Wireframe => "wireframe",
                    ShadingMode::Normals => "normals",
                    ShadingMode::Unlit => "unlit",
                },
                interaction: match p.interaction {
                    InteractionMode::Local => "local",
                    InteractionMode::None => "none",
                    InteractionMode::App => "app",
                },
                alt_screen: p.alt_screen,
                virtual_placement: p.virtual_placement,
                pick: p.pick,
            })
            .collect();
        serde_json::to_string(&items).unwrap_or_else(|_| "[]".to_owned())
    }

    /// Encodes a mouse event for sending back to a WebSocket PTY backend.
    #[allow(clippy::too_many_arguments)]
    pub fn encode_mouse(
        &self,
        button_code: u8,
        pressed: bool,
        motion: bool,
        row: usize,
        col: usize,
        mods_bits: u8,
        sgr: bool,
    ) -> Vec<u8> {
        mouse::encode(button_code, pressed, motion, row, col, mods_from_bits(mods_bits), sgr).unwrap_or_default()
    }

    /// Encodes a DOM keyboard event (`key` string + modifiers + active modes) into VT bytes.
    pub fn encode_key(&self, key: &str, mods_bits: u8, pressed: bool, repeat: bool, kitty_flags: u8) -> Vec<u8> {
        let (logical_key, text) = match key {
            "Escape" => (Key::Named(NamedKey::Escape), None),
            "Enter" => (Key::Named(NamedKey::Enter), None),
            "Tab" => (Key::Named(NamedKey::Tab), None),
            "Backspace" => (Key::Named(NamedKey::Backspace), None),
            "Insert" => (Key::Named(NamedKey::Insert), None),
            "Delete" => (Key::Named(NamedKey::Delete), None),
            "ArrowLeft" => (Key::Named(NamedKey::ArrowLeft), None),
            "ArrowRight" => (Key::Named(NamedKey::ArrowRight), None),
            "ArrowUp" => (Key::Named(NamedKey::ArrowUp), None),
            "ArrowDown" => (Key::Named(NamedKey::ArrowDown), None),
            "PageUp" => (Key::Named(NamedKey::PageUp), None),
            "PageDown" => (Key::Named(NamedKey::PageDown), None),
            "Home" => (Key::Named(NamedKey::Home), None),
            "End" => (Key::Named(NamedKey::End), None),
            "F1" => (Key::Named(NamedKey::F1), None),
            "F2" => (Key::Named(NamedKey::F2), None),
            "F3" => (Key::Named(NamedKey::F3), None),
            "F4" => (Key::Named(NamedKey::F4), None),
            "F5" => (Key::Named(NamedKey::F5), None),
            "F6" => (Key::Named(NamedKey::F6), None),
            "F7" => (Key::Named(NamedKey::F7), None),
            "F8" => (Key::Named(NamedKey::F8), None),
            "F9" => (Key::Named(NamedKey::F9), None),
            "F10" => (Key::Named(NamedKey::F10), None),
            "F11" => (Key::Named(NamedKey::F11), None),
            "F12" => (Key::Named(NamedKey::F12), None),
            other => (Key::Character(other.to_owned()), Some(other.to_owned())),
        };
        let event = KeyEvent {
            physical_key: PhysicalKey::Unidentified,
            logical_key: logical_key.clone(),
            key_without_modifiers: logical_key,
            text,
            location: KeyLocation::Standard,
            state: if pressed { KeyState::Pressed } else { KeyState::Released },
            repeat,
        };
        let term_modes = self.term.modes();
        let key_modes = KeyModes {
            app_cursor: term_modes.contains(Modes::APP_CURSOR),
            app_keypad: term_modes.contains(Modes::APP_KEYPAD),
            app_escape: term_modes.contains(Modes::APP_ESCAPE),
            kitty_flags,
            modify_other_keys: 0,
        };
        libtron::input::encode(&event, mods_from_bits(mods_bits), key_modes).unwrap_or_default()
    }
}

/// Parses an inbound `G3` APC event (`e=pick` or `e=cam`) into JSON for JS/TS apps.
#[wasm_bindgen]
pub fn parse_g3_event_json(bytes: &[u8]) -> Option<String> {
    let ev = match parse_g3_event(bytes)? {
        G3Event::Pick(p) => JsG3Event::Pick {
            asset_id: p.asset_id,
            placement_id: p.placement_id,
            button: p.button,
            node_index: p.node_index,
            node_name: p.node_name,
            world_pos: p.world_pos,
            world_normal: p.world_normal,
        },
        G3Event::Cam(c) => JsG3Event::Cam {
            asset_id: c.asset_id,
            placement_id: c.placement_id,
            yaw_deg: c.yaw_deg,
            pitch_deg: c.pitch_deg,
            distance: c.distance,
            target: c.target,
            fov_deg: c.fov_deg,
        },
    };
    serde_json::to_string(&ev).ok()
}

fn pack_color(color: Color, palette: &Palette, is_fg: bool) -> u32 {
    let (r, g, b, a): (u8, u8, u8, u8) = match color.kind() {
        ColorKind::Default => {
            let rgb = if is_fg { palette.foreground } else { palette.background };
            (rgb[0], rgb[1], rgb[2], if is_fg { 255 } else { 0 })
        }
        ColorKind::Indexed(idx) => {
            let rgb = palette.colors[usize::from(idx)];
            (rgb[0], rgb[1], rgb[2], 255)
        }
        ColorKind::Rgb(r, g, b) => (r, g, b, 255),
    };
    u32::from(r) | (u32::from(g) << 8) | (u32::from(b) << 16) | (u32::from(a) << 24)
}

fn mods_from_bits(bits: u8) -> Mods {
    Mods {
        shift: (bits & (1 << 0)) != 0,
        alt: (bits & (1 << 1)) != 0,
        ctrl: (bits & (1 << 2)) != 0,
        super_key: (bits & (1 << 3)) != 0,
        hyper: (bits & (1 << 4)) != 0,
        meta: (bits & (1 << 5)) != 0,
    }
}

#[cfg(test)]
mod tests {
    use tron_3d::{PlaceOptions, build_demo_glb, encode_transmit_and_place_inline};

    use super::*;

    #[test]
    fn wasm_terminal_packs_webgpu_cells_and_scene3d_placements() {
        let mut term = WasmTerminal::new(40, 12, 100);
        term.set_cell_pixels(8, 16);
        term.advance(b"\x1b]2;WebGPU Tron\x07\x1b[38;2;255;80;160mWASM!\x1b[0m");
        let glb = build_demo_glb();
        let opts = PlaceOptions { cols: 20, rows: 8, pick: true, ..PlaceOptions::default() };
        term.advance(&encode_transmit_and_place_inline(3, 1, &glb, true, &opts));
        term.snapshot();

        assert_eq!(term.title(), "WebGPU Tron");
        assert_eq!(term.row_text(0), "WASM!");
        assert_eq!(term.damaged_rows()[0], 1);

        let packed = term.packed_cells();
        assert_eq!(packed.len(), 40 * 12 * 4);
        assert_eq!(packed[0], u32::from('W'));
        assert_eq!(packed[1], 255u32 | (80u32 << 8) | (160u32 << 16) | (255u32 << 24));

        let placements = term.scene3d_placements_json();
        assert!(placements.contains("\"asset_id\":3"));
        assert!(placements.contains("\"pick\":true"));

        assert_eq!(term.encode_key("ArrowUp", 0, true, false, 0), b"\x1b[A");
        assert_eq!(term.encode_mouse(0, true, false, 2, 5, 0, true), b"\x1b[<0;6;3M");
    }
}
