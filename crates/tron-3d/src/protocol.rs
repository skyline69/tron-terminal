//! Wire-protocol encoder for the Tron 3D (`T3`) v0 protocol.
//!
//! Zero GPU dependencies: CLIs, TUIs (`ratatui`), and scripts can depend on
//! `tron-3d` with `default-features = false` to emit `ESC _ T3 ... ESC \` sequences.

use std::fmt::Write as _;
use std::path::Path;

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use tron_core::{CameraSpec, InteractionMode, ShadingMode, ViewportBackground, ViewportCursor};

/// Maximum encoded base64 payload bytes per chunk in `t=d` inline transfers.
const INLINE_CHUNK_B64: usize = 4096;

/// Options controlling how a 3D asset is placed into the terminal grid.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PlaceOptions {
    /// Width in terminal columns (`0` = terminal default, typically 40).
    pub cols: u32,
    /// Height in terminal rows (`0` = terminal default, typically 16).
    pub rows: u32,
    /// Sub-cell X pixel offset.
    pub offset_x: u32,
    /// Sub-cell Y pixel offset.
    pub offset_y: u32,
    /// Kitty-compatible z-index layer.
    pub z: i32,
    /// `true` keeps the cursor in place (TUI mode); `false` advances past the viewport (CLI scrollback).
    pub no_cursor_move: bool,
    /// `true` creates a virtual placement for Unicode placeholder cells (`U+10EEEE`).
    pub placeholder: bool,
    pub shading: ShadingMode,
    pub background: ViewportBackground,
    pub interaction: InteractionMode,
    pub cursor: ViewportCursor,
    pub drag_cursor: ViewportCursor,
    pub camera: CameraSpec,
    /// Response suppression: `0` = all, `1` = errors only, `2` = silent.
    pub quiet: u8,
}

/// Selector for `a=d` delete commands.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum DeleteSelector {
    /// Delete asset `id` and all its placements (`d=i`).
    Asset(u32),
    /// Delete a specific placement `(asset_id, placement_id)` (`d=p`).
    Placement { asset_id: u32, placement_id: u32 },
    /// Delete all visible placements on the active screen (`d=a`).
    ActiveScreen,
    /// Delete all placements and assets (`d=A`).
    All,
    /// Delete placements intersecting the cursor (`d=c`).
    AtCursor,
    /// Delete placements intersecting 1-based viewport row `row` (`d=y`).
    Row(u32),
}

/// Encodes a capability probe (`a=q`) followed by `DA1` (`ESC [ c`) so terminals
/// that do not implement `T3` respond immediately to `DA1` without hanging.
pub fn encode_query(id: u32) -> Vec<u8> {
    if id > 0 { format!("\x1b_T3a=q,i={id}\x1b\\\x1b[c").into_bytes() } else { b"\x1b_T3a=q\x1b\\\x1b[c".to_vec() }
}

/// Encodes a `t=f` file load (`a=l`) for a local `.glb` path.
pub fn encode_load_file(asset_id: u32, path: &Path, quiet: u8) -> Vec<u8> {
    let encoded_path = BASE64.encode(path.as_os_str().as_encoded_bytes());
    let mut header = format!("a=l,i={asset_id},f=glb,t=f");
    if quiet > 0 {
        let _ = write!(header, ",q={quiet}");
    }
    format!("\x1b_T3{header};{encoded_path}\x1b\\").into_bytes()
}

/// Encodes a `t=d` inline chunked load (`a=l`) for `.glb` bytes (works over SSH).
pub fn encode_load_inline(asset_id: u32, glb: &[u8], compress: bool, quiet: u8) -> Vec<u8> {
    let mut first_header = format!("a=l,i={asset_id},f=glb,t=d");
    if compress {
        first_header.push_str(",o=z");
    }
    if quiet > 0 {
        let _ = write!(first_header, ",q={quiet}");
    }
    encode_chunked_payload(&first_header, glb, compress, quiet)
}

/// Encodes a standalone placement (`a=p`) for a previously loaded asset.
pub fn encode_place(asset_id: u32, placement_id: u32, opts: &PlaceOptions) -> Vec<u8> {
    let mut header = format!("a=p,i={asset_id}");
    if placement_id > 0 {
        let _ = write!(header, ",p={placement_id}");
    }
    append_place_options(&mut header, opts);
    format!("\x1b_T3{header}\x1b\\").into_bytes()
}

/// Encodes a combined transmit-and-place (`a=T`) using a local file path (`t=f`).
pub fn encode_transmit_and_place_file(asset_id: u32, placement_id: u32, path: &Path, opts: &PlaceOptions) -> Vec<u8> {
    let encoded_path = BASE64.encode(path.as_os_str().as_encoded_bytes());
    let mut header = String::from("a=T,f=glb,t=f");
    if asset_id > 0 {
        let _ = write!(header, ",i={asset_id}");
    }
    if placement_id > 0 {
        let _ = write!(header, ",p={placement_id}");
    }
    append_place_options(&mut header, opts);
    format!("\x1b_T3{header};{encoded_path}\x1b\\").into_bytes()
}

/// Encodes a combined transmit-and-place (`a=T`) using chunked inline base64 (`t=d`).
pub fn encode_transmit_and_place_inline(
    asset_id: u32,
    placement_id: u32,
    glb: &[u8],
    compress: bool,
    opts: &PlaceOptions,
) -> Vec<u8> {
    let mut header = String::from("a=T,f=glb,t=d");
    if asset_id > 0 {
        let _ = write!(header, ",i={asset_id}");
    }
    if placement_id > 0 {
        let _ = write!(header, ",p={placement_id}");
    }
    if compress {
        header.push_str(",o=z");
    }
    append_place_options(&mut header, opts);
    encode_chunked_payload(&header, glb, compress, opts.quiet)
}

/// Parameters for a live scene update (`a=u`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct UpdateOptions<'a> {
    pub placement_id: Option<u32>,
    pub shading: Option<ShadingMode>,
    pub cursor: Option<ViewportCursor>,
    pub drag_cursor: Option<ViewportCursor>,
    pub camera: Option<CameraSpec>,
    pub json_payload: Option<&'a str>,
    pub quiet: u8,
}

/// Encodes a live scene update (`a=u`) for scalar parameters and/or a JSON mutation payload.
pub fn encode_update(asset_id: u32, opts: &UpdateOptions<'_>) -> Vec<u8> {
    let mut header = format!("a=u,i={asset_id}");
    if let Some(p) = opts.placement_id {
        let _ = write!(header, ",p={p}");
    }
    if let Some(s) = opts.shading {
        let _ = write!(header, ",s={}", shading_str(s));
    }
    if let Some(ref cur) = opts.cursor {
        let _ = write!(header, ",cur={}", cursor_str(cur));
    }
    if let Some(ref cur_drag) = opts.drag_cursor {
        let _ = write!(header, ",cur_drag={}", cursor_str(cur_drag));
    }
    if let Some(cam) = opts.camera {
        let _ = write!(header, ",cam={}", format_camera(cam));
    }
    if opts.quiet > 0 {
        let _ = write!(header, ",q={}", opts.quiet);
    }
    match opts.json_payload {
        Some(json) => {
            let b64 = BASE64.encode(json.as_bytes());
            format!("\x1b_T3{header};{b64}\x1b\\").into_bytes()
        }
        None => format!("\x1b_T3{header}\x1b\\").into_bytes(),
    }
}

/// Encodes a delete command (`a=d`).
pub fn encode_delete(selector: DeleteSelector, quiet: u8) -> Vec<u8> {
    let mut header = String::from("a=d");
    match selector {
        DeleteSelector::Asset(id) => {
            let _ = write!(header, ",d=i,i={id}");
        }
        DeleteSelector::Placement { asset_id, placement_id } => {
            let _ = write!(header, ",d=p,i={asset_id},p={placement_id}");
        }
        DeleteSelector::ActiveScreen => header.push_str(",d=a"),
        DeleteSelector::All => header.push_str(",d=A"),
        DeleteSelector::AtCursor => header.push_str(",d=c"),
        DeleteSelector::Row(row) => {
            let _ = write!(header, ",d=y,y={row}");
        }
    }
    if quiet > 0 {
        let _ = write!(header, ",q={quiet}");
    }
    format!("\x1b_T3{header}\x1b\\").into_bytes()
}

fn encode_chunked_payload(first_header: &str, data: &[u8], compress: bool, quiet: u8) -> Vec<u8> {
    let payload_bytes = if compress { miniz_oxide::deflate::compress_to_vec_zlib(data, 6) } else { data.to_vec() };
    let b64 = BASE64.encode(&payload_bytes);
    if b64.len() <= INLINE_CHUNK_B64 {
        return format!("\x1b_T3{first_header};{b64}\x1b\\").into_bytes();
    }
    let mut out = Vec::with_capacity(b64.len() + 256);
    let mut offset = 0usize;
    let mut first = true;
    while offset < b64.len() {
        let end = (offset + INLINE_CHUNK_B64).min(b64.len());
        let more = u8::from(end < b64.len());
        let chunk = &b64[offset..end];
        out.extend_from_slice(b"\x1b_T3");
        if first {
            out.extend_from_slice(first_header.as_bytes());
            out.extend_from_slice(b",m=");
            out.push(b'0' + more);
            first = false;
        } else {
            out.extend_from_slice(b"m=");
            out.push(b'0' + more);
            if quiet > 0 {
                out.extend_from_slice(format!(",q={quiet}").as_bytes());
            }
        }
        out.push(b';');
        out.extend_from_slice(chunk.as_bytes());
        out.extend_from_slice(b"\x1b\\");
        offset = end;
    }
    out
}

fn append_place_options(header: &mut String, opts: &PlaceOptions) {
    if opts.cols > 0 {
        let _ = write!(header, ",c={}", opts.cols);
    }
    if opts.rows > 0 {
        let _ = write!(header, ",r={}", opts.rows);
    }
    if opts.offset_x > 0 {
        let _ = write!(header, ",X={}", opts.offset_x);
    }
    if opts.offset_y > 0 {
        let _ = write!(header, ",Y={}", opts.offset_y);
    }
    if opts.z != 0 {
        let _ = write!(header, ",z={}", opts.z);
    }
    if opts.no_cursor_move {
        header.push_str(",C=1");
    }
    if opts.placeholder {
        header.push_str(",U=1");
    }
    if opts.shading != ShadingMode::Pbr {
        let _ = write!(header, ",s={}", shading_str(opts.shading));
    }
    match opts.background {
        ViewportBackground::Transparent => {}
        ViewportBackground::Color([r, g, b, 255]) => {
            let _ = write!(header, ",bg={r:02x}{g:02x}{b:02x}");
        }
        ViewportBackground::Color([r, g, b, a]) => {
            let _ = write!(header, ",bg={r:02x}{g:02x}{b:02x}{a:02x}");
        }
    }
    match opts.interaction {
        InteractionMode::Local => {}
        InteractionMode::None => header.push_str(",in=none"),
        InteractionMode::App => header.push_str(",in=app"),
    }
    if let ViewportCursor::Named(ref name) = opts.cursor {
        let _ = write!(header, ",cur={name}");
    }
    if let ViewportCursor::Named(ref name) = opts.drag_cursor {
        let _ = write!(header, ",cur_drag={name}");
    }
    if opts.camera != CameraSpec::Auto {
        let _ = write!(header, ",cam={}", format_camera(opts.camera));
    }
    if opts.quiet > 0 {
        let _ = write!(header, ",q={}", opts.quiet);
    }
}

fn cursor_str(cursor: &ViewportCursor) -> &str {
    match cursor {
        ViewportCursor::Auto => "auto",
        ViewportCursor::Named(name) => name.as_str(),
    }
}

fn shading_str(mode: ShadingMode) -> &'static str {
    match mode {
        ShadingMode::Pbr => "pbr",
        ShadingMode::Matcap => "matcap",
        ShadingMode::Wireframe => "wireframe",
        ShadingMode::Normals => "normals",
        ShadingMode::Unlit => "unlit",
    }
}

fn format_camera(cam: CameraSpec) -> String {
    match cam {
        CameraSpec::Auto => "auto".to_owned(),
        CameraSpec::Orbit { yaw_deg, pitch_deg, distance, target, fov_deg } => {
            format!(
                "{yaw_deg:.3}:{pitch_deg:.3}:{distance:.4}:{:.4}:{:.4}:{:.4}:{fov_deg:.2}",
                target[0], target[1], target[2]
            )
        }
    }
}
