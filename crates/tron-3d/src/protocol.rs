//! Wire-protocol encoder for the Graphics 3D (`G3`) v0 protocol.
//!
//! Zero GPU dependencies: CLIs (`g3d`), TUIs (`ratatui`), and scripts can depend on
//! `tron-3d` with `default-features = false` to emit `ESC _ G3 ... ESC \` sequences.

use std::fmt::Write as _;
use std::path::Path;

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use tron_core::{
    AnimationMode, AssetFormat, CameraSpec, InteractionMode, PLACEHOLDER, ShadingMode, ViewportBackground,
    ViewportCursor, placeholder_diacritic,
};

use crate::math::OrbitCamera;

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
    /// Animation playback mode (`anim=play`, `anim=play:<clip>`, or paused).
    pub animation: AnimationMode,
    /// Enable 3D raycast pick event reporting (`pick=1`).
    pub pick: bool,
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
/// that do not implement `G3` respond immediately to `DA1` without hanging.
pub fn encode_query(id: u32) -> Vec<u8> {
    if id > 0 { format!("\x1b_G3a=q,i={id}\x1b\\\x1b[c").into_bytes() } else { b"\x1b_G3a=q\x1b\\\x1b[c".to_vec() }
}

/// Infers [`AssetFormat`] from a file path extension (defaults to [`AssetFormat::Glb`]).
pub fn format_from_path(path: &Path) -> AssetFormat {
    match path.extension().and_then(|e| e.to_str()).map(str::to_ascii_lowercase).as_deref() {
        Some("stl") => AssetFormat::Stl,
        Some("ply") => AssetFormat::Ply,
        _ => AssetFormat::Glb,
    }
}

fn format_str(fmt: AssetFormat) -> &'static str {
    match fmt {
        AssetFormat::Glb => "glb",
        AssetFormat::Stl => "stl",
        AssetFormat::Ply => "ply",
        AssetFormat::External => "ext",
    }
}

/// Encodes an external local GPU surface registration (`a=l,f=ext,t=e;<b64-handle>`).
pub fn encode_load_external(asset_id: u32, handle: &str, quiet: u8) -> Vec<u8> {
    let encoded = BASE64.encode(handle.as_bytes());
    let mut header = format!("a=l,i={asset_id},f=ext,t=e");
    if quiet > 0 {
        let _ = write!(header, ",q={quiet}");
    }
    format!("\x1b_G3{header};{encoded}\x1b\\").into_bytes()
}

/// Encodes a combined external local GPU surface registration and placement (`a=T,f=ext,t=e;<b64-handle>`).
pub fn encode_transmit_and_place_external(
    asset_id: u32,
    placement_id: u32,
    handle: &str,
    opts: &PlaceOptions,
) -> Vec<u8> {
    let encoded = BASE64.encode(handle.as_bytes());
    let mut header = String::from("a=T,f=ext,t=e");
    if asset_id > 0 {
        let _ = write!(header, ",i={asset_id}");
    }
    if placement_id > 0 {
        let _ = write!(header, ",p={placement_id}");
    }
    append_place_options(&mut header, opts);
    format!("\x1b_G3{header};{encoded}\x1b\\").into_bytes()
}

/// Encodes a `t=f` file load (`a=l`) for a local `.glb`/`.stl`/`.ply` path.
pub fn encode_load_file(asset_id: u32, path: &Path, quiet: u8) -> Vec<u8> {
    let fmt = format_str(format_from_path(path));
    let encoded_path = BASE64.encode(path.as_os_str().as_encoded_bytes());
    let mut header = format!("a=l,i={asset_id},f={fmt},t=f");
    if quiet > 0 {
        let _ = write!(header, ",q={quiet}");
    }
    format!("\x1b_G3{header};{encoded_path}\x1b\\").into_bytes()
}

/// Encodes a `t=d` inline chunked load (`a=l`) for `.glb` bytes (works over SSH).
pub fn encode_load_inline(asset_id: u32, glb: &[u8], compress: bool, quiet: u8) -> Vec<u8> {
    encode_load_inline_format(asset_id, AssetFormat::Glb, glb, compress, quiet)
}

/// Encodes a `t=d` inline chunked load (`a=l`) with explicit [`AssetFormat`].
pub fn encode_load_inline_format(
    asset_id: u32,
    format: AssetFormat,
    data: &[u8],
    compress: bool,
    quiet: u8,
) -> Vec<u8> {
    let fmt = format_str(format);
    let mut first_header = format!("a=l,i={asset_id},f={fmt},t=d");
    if compress {
        first_header.push_str(",o=z");
    }
    if quiet > 0 {
        let _ = write!(first_header, ",q={quiet}");
    }
    encode_chunked_payload(&first_header, data, compress, quiet)
}

/// Encodes a standalone placement (`a=p`) for a previously loaded asset.
pub fn encode_place(asset_id: u32, placement_id: u32, opts: &PlaceOptions) -> Vec<u8> {
    let mut header = format!("a=p,i={asset_id}");
    if placement_id > 0 {
        let _ = write!(header, ",p={placement_id}");
    }
    append_place_options(&mut header, opts);
    format!("\x1b_G3{header}\x1b\\").into_bytes()
}

/// Encodes a combined transmit-and-place (`a=T`) using a local file path (`t=f`).
pub fn encode_transmit_and_place_file(asset_id: u32, placement_id: u32, path: &Path, opts: &PlaceOptions) -> Vec<u8> {
    let fmt = format_str(format_from_path(path));
    let encoded_path = BASE64.encode(path.as_os_str().as_encoded_bytes());
    let mut header = format!("a=T,f={fmt},t=f");
    if asset_id > 0 {
        let _ = write!(header, ",i={asset_id}");
    }
    if placement_id > 0 {
        let _ = write!(header, ",p={placement_id}");
    }
    append_place_options(&mut header, opts);
    format!("\x1b_G3{header};{encoded_path}\x1b\\").into_bytes()
}

/// Encodes a combined transmit-and-place (`a=T`) using chunked inline base64 (`t=d`) for `.glb`.
pub fn encode_transmit_and_place_inline(
    asset_id: u32,
    placement_id: u32,
    glb: &[u8],
    compress: bool,
    opts: &PlaceOptions,
) -> Vec<u8> {
    encode_transmit_and_place_inline_format(asset_id, placement_id, AssetFormat::Glb, glb, compress, opts)
}

/// Encodes a combined transmit-and-place (`a=T`) using chunked inline base64 (`t=d`) with explicit [`AssetFormat`].
pub fn encode_transmit_and_place_inline_format(
    asset_id: u32,
    placement_id: u32,
    format: AssetFormat,
    data: &[u8],
    compress: bool,
    opts: &PlaceOptions,
) -> Vec<u8> {
    let fmt = format_str(format);
    let mut header = format!("a=T,f={fmt},t=d");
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
    encode_chunked_payload(&header, data, compress, opts.quiet)
}

/// Parameters for a live scene update (`a=u`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct UpdateOptions<'a> {
    pub placement_id: Option<u32>,
    pub shading: Option<ShadingMode>,
    pub cursor: Option<ViewportCursor>,
    pub drag_cursor: Option<ViewportCursor>,
    pub camera: Option<CameraSpec>,
    pub animation: Option<AnimationMode>,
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
    if let Some(anim) = opts.animation {
        match anim {
            AnimationMode::Paused(t) if t > 0.0 => {
                let _ = write!(header, ",anim=pause,t_anim={t:.4}");
            }
            AnimationMode::Paused(_) => header.push_str(",anim=pause"),
            AnimationMode::Play { clip: 0 } => header.push_str(",anim=play"),
            AnimationMode::Play { clip } => {
                let _ = write!(header, ",anim=play:{clip}");
            }
        }
    }
    if opts.quiet > 0 {
        let _ = write!(header, ",q={}", opts.quiet);
    }
    match opts.json_payload {
        Some(json) => {
            let b64 = BASE64.encode(json.as_bytes());
            format!("\x1b_G3{header};{b64}\x1b\\").into_bytes()
        }
        None => format!("\x1b_G3{header}\x1b\\").into_bytes(),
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
    format!("\x1b_G3{header}\x1b\\").into_bytes()
}

fn encode_chunked_payload(first_header: &str, data: &[u8], compress: bool, quiet: u8) -> Vec<u8> {
    let payload_bytes = if compress { miniz_oxide::deflate::compress_to_vec_zlib(data, 6) } else { data.to_vec() };
    let b64 = BASE64.encode(&payload_bytes);
    if b64.len() <= INLINE_CHUNK_B64 {
        return format!("\x1b_G3{first_header};{b64}\x1b\\").into_bytes();
    }
    let mut out = Vec::with_capacity(b64.len() + 256);
    let mut offset = 0usize;
    let mut first = true;
    while offset < b64.len() {
        let end = (offset + INLINE_CHUNK_B64).min(b64.len());
        let more = u8::from(end < b64.len());
        let chunk = &b64[offset..end];
        out.extend_from_slice(b"\x1b_G3");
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
    match opts.animation {
        AnimationMode::Paused(t) if t > 0.0 => {
            let _ = write!(header, ",t_anim={t:.4}");
        }
        AnimationMode::Paused(_) => {}
        AnimationMode::Play { clip: 0 } => header.push_str(",anim=play"),
        AnimationMode::Play { clip } => {
            let _ = write!(header, ",anim=play:{clip}");
        }
    }
    if opts.pick {
        header.push_str(",pick=1");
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

/// Foreground RGB encoding `asset_id`'s low 24 bits for Kitty `U+10EEEE` placeholder cells.
pub fn placeholder_fg_rgb(asset_id: u32) -> (u8, u8, u8) {
    (((asset_id >> 16) & 0xff) as u8, ((asset_id >> 8) & 0xff) as u8, (asset_id & 0xff) as u8)
}

/// Underline RGB encoding `placement_id`'s low 24 bits for Kitty `U+10EEEE` placeholder cells.
pub fn placeholder_ul_rgb(placement_id: u32) -> (u8, u8, u8) {
    (((placement_id >> 16) & 0xff) as u8, ((placement_id >> 8) & 0xff) as u8, (placement_id & 0xff) as u8)
}

/// Formats one Kitty Unicode placeholder cell (`U+10EEEE` + row/col/optional MSB diacritics)
/// suitable for writing into a `ratatui::buffer::Cell` or raw terminal output.
pub fn placeholder_cell_str(asset_id: u32, row: u32, col: u32) -> Option<String> {
    let row_d = placeholder_diacritic(row)?;
    let col_d = placeholder_diacritic(col)?;
    let mut s = String::with_capacity(12);
    s.push(PLACEHOLDER);
    s.push(row_d);
    s.push(col_d);
    let msb = asset_id >> 24;
    if msb > 0 {
        s.push(placeholder_diacritic(msb)?);
    }
    Some(s)
}

/// 3D raycast pick event emitted by the terminal (`ESC _ G3e=pick,... ESC \`).
#[derive(Clone, Debug, PartialEq)]
pub struct PickEvent {
    pub asset_id: u32,
    pub placement_id: u32,
    pub button: u8,
    pub node_index: usize,
    pub node_name: Option<String>,
    pub world_pos: [f32; 3],
    pub world_normal: [f32; 3],
}

/// Camera change event emitted by the terminal (`ESC _ G3e=cam,... ESC \`).
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct CamEvent {
    pub asset_id: u32,
    pub placement_id: u32,
    pub yaw_deg: f32,
    pub pitch_deg: f32,
    pub distance: f32,
    pub target: [f32; 3],
    pub fov_deg: f32,
}

/// Structured event received from the terminal on stdin (`ESC _ G3e=... ESC \`).
#[derive(Clone, Debug, PartialEq)]
pub enum G3Event {
    Pick(PickEvent),
    Cam(CamEvent),
}

/// Encodes a `G3` pick event (`e=pick`) to write back to the application PTY.
pub fn encode_pick_event(event: &PickEvent) -> Vec<u8> {
    let node_b64 = event.node_name.as_deref().map(|n| BASE64.encode(n.as_bytes())).unwrap_or_default();
    format!(
        "\x1b_G3e=pick,i={},p={},btn={},idx={},node={},pos={:.4}:{:.4}:{:.4},n={:.4}:{:.4}:{:.4}\x1b\\",
        event.asset_id,
        event.placement_id,
        event.button,
        event.node_index,
        node_b64,
        event.world_pos[0],
        event.world_pos[1],
        event.world_pos[2],
        event.world_normal[0],
        event.world_normal[1],
        event.world_normal[2],
    )
    .into_bytes()
}

/// Encodes a `G3` camera event (`e=cam`) to write back to the application PTY.
pub fn encode_cam_event(asset_id: u32, placement_id: u32, cam: &OrbitCamera) -> Vec<u8> {
    format!(
        "\x1b_G3e=cam,i={asset_id},p={placement_id},cam={:.3}:{:.3}:{:.4}:{:.4}:{:.4}:{:.4}:{:.2}\x1b\\",
        cam.yaw.to_degrees(),
        cam.pitch.to_degrees(),
        cam.distance,
        cam.target[0],
        cam.target[1],
        cam.target[2],
        cam.fov_y.to_degrees(),
    )
    .into_bytes()
}

/// Parses a `G3` event APC body (everything after `ESC _ G3` and before `ESC \`).
pub fn parse_g3_event(payload: &[u8]) -> Option<G3Event> {
    let text = std::str::from_utf8(payload).ok()?;
    let header = text.split(';').next()?;
    let mut kind: Option<&str> = None;
    let mut asset_id: u32 = 0;
    let mut placement_id: u32 = 0;
    let mut button: u8 = 0;
    let mut node_index: usize = 0;
    let mut node_name: Option<String> = None;
    let mut world_pos = [0.0f32; 3];
    let mut world_normal = [0.0f32, 1.0, 0.0];
    let mut cam_spec: Option<[f32; 7]> = None;

    for pair in header.split(',') {
        let (k, v) = pair.split_once('=')?;
        match k {
            "e" => kind = Some(v),
            "i" => asset_id = v.parse().ok()?,
            "p" => placement_id = v.parse().ok()?,
            "btn" => button = v.parse().ok()?,
            "idx" => node_index = v.parse().ok()?,
            "node" if !v.is_empty() => {
                let bytes = BASE64.decode(v).ok()?;
                node_name = String::from_utf8(bytes).ok();
            }
            "pos" => {
                let mut it = v.split(':').filter_map(|s| s.parse::<f32>().ok());
                world_pos = [it.next()?, it.next()?, it.next()?];
            }
            "n" => {
                let mut it = v.split(':').filter_map(|s| s.parse::<f32>().ok());
                world_normal = [it.next()?, it.next()?, it.next()?];
            }
            "cam" => {
                let mut it = v.split(':').filter_map(|s| s.parse::<f32>().ok());
                cam_spec = Some([it.next()?, it.next()?, it.next()?, it.next()?, it.next()?, it.next()?, it.next()?]);
            }
            _ => {}
        }
    }

    match kind? {
        "pick" => Some(G3Event::Pick(PickEvent {
            asset_id,
            placement_id,
            button,
            node_index,
            node_name,
            world_pos,
            world_normal,
        })),
        "cam" => {
            let c = cam_spec?;
            Some(G3Event::Cam(CamEvent {
                asset_id,
                placement_id,
                yaw_deg: c[0],
                pitch_deg: c[1],
                distance: c[2],
                target: [c[3], c[4], c[5]],
                fov_deg: c[6],
            }))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pick_and_cam_events_roundtrip() {
        let pick = PickEvent {
            asset_id: 2,
            placement_id: 1,
            button: 0,
            node_index: 3,
            node_name: Some("Beacon_A".into()),
            world_pos: [1.25, -0.5, 0.75],
            world_normal: [0.0, 1.0, 0.0],
        };
        let encoded = encode_pick_event(&pick);
        let inner = encoded.strip_prefix(b"\x1b_G3").and_then(|s| s.strip_suffix(b"\x1b\\")).unwrap_or(&[]);
        assert_eq!(parse_g3_event(inner), Some(G3Event::Pick(pick)));

        let cam = OrbitCamera::fit_sphere([0.0, 0.5, 0.0], 1.5);
        let encoded_cam = encode_cam_event(4, 2, &cam);
        let inner_cam = encoded_cam.strip_prefix(b"\x1b_G3").and_then(|s| s.strip_suffix(b"\x1b\\")).unwrap_or(&[]);
        let parsed = parse_g3_event(inner_cam);
        assert!(matches!(parsed, Some(G3Event::Cam(c)) if c.asset_id == 4 && c.placement_id == 2));
    }

    #[test]
    fn placeholder_cell_encodes_row_col_and_msb() {
        let cell = placeholder_cell_str(1, 0, 1);
        assert!(cell.is_some_and(|s| s.starts_with(PLACEHOLDER) && s.chars().count() == 3));
        let high_id = placeholder_cell_str((2u32 << 24) | 7, 3, 4);
        assert!(high_id.is_some_and(|s| s.chars().count() == 4));
    }
}
