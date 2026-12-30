//! Graphics 3D (`G3`) protocol v0 state: APC parsing, asset storage, quotas,
//! cell-anchored viewport placements, live updates, and scrollback lifecycle.
//!
//! Framing: `ESC _ G3<key=value,...>[;<base64-payload>] ESC \`
//!
//! Keeps `tron-core` dependency-free of 3D mesh decoders and GPU APIs: this
//! module validates wire envelopes, binary glTF 2.0 headers, and memory quotas,
//! while `tron-3d` decodes meshes and renders visible placements lazily on the GPU.

use std::sync::Arc;

use base64::Engine;
use foldhash::{HashMap, HashMapExt};

use crate::graphics::{self, BASE64, Context, Outcome};

/// Default CPU asset storage quota (256 MiB).
const DEFAULT_QUOTA: usize = 256 * 1024 * 1024;
/// Maximum single transfer or decompressed asset size (64 MiB).
const MAX_TRANSFER: usize = 64 * 1024 * 1024;
/// Maximum `a=u` live update JSON payload size (4 MiB).
const MAX_UPDATE_PAYLOAD: usize = 4 * 1024 * 1024;
/// Default placement width in terminal columns when `c=` is omitted.
const DEFAULT_COLS: u32 = 40;
/// Default placement height in terminal rows when `r=` is omitted.
const DEFAULT_ROWS: u32 = 16;

/// Supported 3D asset container formats.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub enum AssetFormat {
    /// Binary glTF 2.0 (`.glb`).
    #[default]
    Glb,
    /// Binary or ASCII STL triangle mesh (`.stl`).
    Stl,
    /// ASCII or binary PLY triangle mesh / point cloud (`.ply`).
    Ply,
    /// Local zero-copy external GPU surface handle registered over `$TRON_SURFACE_SOCK` (`f=ext,t=e`).
    External,
}

/// Shading preset for a 3D viewport placement.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub enum ShadingMode {
    #[default]
    Pbr,
    Matcap,
    Wireframe,
    Normals,
    Unlit,
}

/// Pointer/keyboard interaction ownership for a 3D placement.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub enum InteractionMode {
    /// Terminal handles 120 fps orbit/pan/zoom locally.
    #[default]
    Local,
    /// Display-only; input passes through to the terminal/TUI.
    None,
    /// Forward 3D interaction/camera/pick events to the application.
    App,
}

/// Clear background of a 3D viewport.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub enum ViewportBackground {
    /// Alpha-blended directly onto the terminal cells behind it.
    #[default]
    Transparent,
    /// Solid or translucent RGBA sRGB bytes.
    Color([u8; 4]),
}

/// Pointer cursor hint for a 3D viewport (`cur=` / `cur_drag=`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum ViewportCursor {
    /// Terminal default (`grab` on hover / `grabbing` on drag when `in=local`).
    #[default]
    Auto,
    /// Explicit CSS / X11 cursor name (e.g. `crosshair`, `pointer`, `move`, `default`, `text`).
    Named(String),
}

/// Camera specification sent via `cam=`.
#[derive(Copy, Clone, Debug, Default, PartialEq)]
pub enum CameraSpec {
    /// Automatically frame the asset's bounding sphere from a 3/4 view.
    #[default]
    Auto,
    /// Explicit orbit camera parameters (degrees and world units).
    Orbit { yaw_deg: f32, pitch_deg: f32, distance: f32, target: [f32; 3], fov_deg: f32 },
}

/// Animation playback mode sent via `anim=` / `t_anim=`.
#[derive(Copy, Clone, Debug, PartialEq)]
pub enum AnimationMode {
    Paused(f32),
    Play { clip: u32 },
}

impl Default for AnimationMode {
    fn default() -> Self {
        Self::Paused(0.0)
    }
}

/// A loaded 3D asset held in terminal state.
#[derive(Clone, Debug)]
pub struct Scene3dAsset {
    pub id: u32,
    pub format: AssetFormat,
    /// Raw validated asset bytes (cheaply cloned into [`crate::Snapshot`] via `Arc`).
    pub bytes: Arc<[u8]>,
    /// Incremented whenever asset `id` is replaced in place.
    pub generation: u64,
    /// Allocated anonymously via `a=T` without an explicit `i=`; evicted once unplaced.
    anonymous: bool,
}

impl Scene3dAsset {
    pub fn byte_len(&self) -> usize {
        self.bytes.len()
    }

    /// Returns the opaque handle string when `self.format == AssetFormat::External`.
    pub fn external_handle(&self) -> Option<&str> {
        (self.format == AssetFormat::External).then(|| std::str::from_utf8(&self.bytes).ok()).flatten()
    }
}

/// A cell-anchored 3D viewport placement in scrollback or on the alternate screen.
#[derive(Clone, Debug, PartialEq)]
pub struct Scene3dPlacement {
    pub asset_id: u32,
    pub placement_id: u32,
    /// Absolute line of the top edge.
    pub line: i64,
    pub col: usize,
    /// Viewport size in terminal cells.
    pub cols: u32,
    pub rows: u32,
    /// Sub-cell pixel offset inside the top-left cell.
    pub offset_x: u32,
    pub offset_y: u32,
    /// Kitty-compatible z-index (`< BELOW_BACKGROUND_Z` below bg, `< 0` below text, `>= 0` above text).
    pub z: i32,
    pub alt_screen: bool,
    pub virtual_placement: bool,
    pub shading: ShadingMode,
    pub background: ViewportBackground,
    pub interaction: InteractionMode,
    pub cursor: ViewportCursor,
    pub drag_cursor: ViewportCursor,
    pub camera: CameraSpec,
    pub animation: AnimationMode,
    pub pick: bool,
    /// Incremented on every `a=u` mutation affecting this placement.
    pub update_generation: u64,
    /// Latest optional JSON mutation payload from `a=u`.
    pub update_payload: Option<Arc<str>>,
}

struct ChunkedTransfer {
    control: Control,
    data: Vec<u8>,
}

/// Terminal-side `G3` protocol store and state machine.
pub struct Scene3d {
    assets: HashMap<u32, Scene3dAsset>,
    /// Insertion/replacement order for LRU eviction when the quota is exceeded.
    order: Vec<u32>,
    placements: Vec<Scene3dPlacement>,
    pending: Option<ChunkedTransfer>,
    next_id: u32,
    quota: usize,
    used: usize,
    allow_files: bool,
    allow_external: bool,
    generation: u64,
}

impl Default for Scene3d {
    fn default() -> Self {
        Self::new()
    }
}

impl Scene3d {
    pub fn new() -> Self {
        Self {
            assets: HashMap::new(),
            order: Vec::new(),
            placements: Vec::new(),
            pending: None,
            next_id: 1,
            quota: DEFAULT_QUOTA,
            used: 0,
            allow_files: true,
            allow_external: false,
            generation: 0,
        }
    }

    pub fn set_limits(&mut self, quota_bytes: usize, allow_files: bool) {
        self.quota = quota_bytes;
        self.allow_files = allow_files;
        self.evict_to_quota(0);
    }

    /// Enables or disables local zero-copy external GPU surfaces (`f=ext,t=e`) advertised via `ext=1`.
    pub fn set_external_surfaces(&mut self, allow: bool) {
        self.allow_external = allow;
    }

    pub fn assets(&self) -> &HashMap<u32, Scene3dAsset> {
        &self.assets
    }

    pub fn placements(&self) -> &[Scene3dPlacement] {
        &self.placements
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// Processes a `G3` APC payload (everything after `ESC _ G3` and before `ST`).
    pub fn handle(&mut self, payload: &[u8], ctx: &Context) -> Outcome {
        let (header, body) = match payload.iter().position(|&b| b == b';') {
            Some(pos) => (&payload[..pos], &payload[pos + 1..]),
            None => (payload, &[][..]),
        };

        let control = match Control::parse(header) {
            Ok(c) => c,
            Err(err) => return error_outcome(0, 0, 0, 0, &err),
        };

        // Continue an in-flight chunked `t=d` transfer.
        if let Some(mut transfer) = self.pending.take() {
            let chunk = match decode_base64(body) {
                Ok(bytes) => bytes,
                Err(err) => {
                    return error_outcome(
                        transfer.control.action,
                        transfer.control.id,
                        transfer.control.placement,
                        control.quiet.max(transfer.control.quiet),
                        &err,
                    );
                }
            };
            if transfer.data.len().saturating_add(chunk.len()) > MAX_TRANSFER {
                return error_outcome(
                    transfer.control.action,
                    transfer.control.id,
                    transfer.control.placement,
                    control.quiet.max(transfer.control.quiet),
                    "ETOOBIG:transfer exceeds 64 MiB limit",
                );
            }
            transfer.data.extend_from_slice(&chunk);
            if control.more {
                self.pending = Some(transfer);
                return Outcome::default();
            }
            return self.finish_load(transfer.control, transfer.data, ctx);
        }

        match control.action {
            b'q' => self.handle_query(&control),
            b'l' | b'T' => self.handle_load(control, body, ctx),
            b'p' => self.handle_place(&control, ctx),
            b'u' => self.handle_update(&control, body),
            b'd' => self.handle_delete(&control, ctx),
            _ => error_outcome(control.action, control.id, control.placement, control.quiet, "EINVAL:unknown action"),
        }
    }

    fn handle_query(&self, control: &Control) -> Outcome {
        if control.quiet >= 2 {
            return Outcome::default();
        }
        let mut resp = String::from("\x1b_G3a=q");
        if control.id > 0 {
            resp.push_str(&format!(",i={}", control.id));
        }
        let (fmt, ext) = if self.allow_external { ("glb+stl+ply+ext", 1) } else { ("glb+stl+ply", 0) };
        resp.push_str(&format!(",v=0,fmt={fmt},ext={ext},pick=1,max_mem={};OK\x1b\\", self.quota));
        Outcome { response: Some(resp.into_bytes()), cursor_advance: None }
    }

    fn handle_load(&mut self, control: Control, body: &[u8], ctx: &Context) -> Outcome {
        if control.action == b'l' && control.id == 0 {
            return error_outcome(control.action, 0, control.placement, control.quiet, "EINVAL:load requires i=<id>");
        }
        let raw = match control.medium {
            b'd' => {
                let decoded = match decode_base64(body) {
                    Ok(bytes) => bytes,
                    Err(err) => {
                        return error_outcome(control.action, control.id, control.placement, control.quiet, &err);
                    }
                };
                if decoded.len() > MAX_TRANSFER {
                    return error_outcome(
                        control.action,
                        control.id,
                        control.placement,
                        control.quiet,
                        "ETOOBIG:transfer exceeds 64 MiB limit",
                    );
                }
                if control.more {
                    self.pending = Some(ChunkedTransfer { control, data: decoded });
                    return Outcome::default();
                }
                decoded
            }
            b'f' | b't' => {
                if !self.allow_files {
                    return error_outcome(
                        control.action,
                        control.id,
                        control.placement,
                        control.quiet,
                        "EPERM:file transfer disabled",
                    );
                }
                let path = match decode_utf8_base64(body) {
                    Ok(p) => p,
                    Err(err) => {
                        return error_outcome(control.action, control.id, control.placement, control.quiet, &err);
                    }
                };
                let unlink = (control.medium == b't').then_some("tron-3d");
                match graphics::read_file_checked(&path, control.offset, control.size, MAX_TRANSFER, unlink) {
                    Ok(bytes) => bytes,
                    Err(err) => {
                        return error_outcome(control.action, control.id, control.placement, control.quiet, &err);
                    }
                }
            }
            b's' => {
                if !self.allow_files {
                    return error_outcome(
                        control.action,
                        control.id,
                        control.placement,
                        control.quiet,
                        "EPERM:shared memory transfer disabled",
                    );
                }
                let name = match decode_utf8_base64(body) {
                    Ok(n) => n,
                    Err(err) => {
                        return error_outcome(control.action, control.id, control.placement, control.quiet, &err);
                    }
                };
                match graphics::read_shared_memory_checked(&name, control.offset, control.size, MAX_TRANSFER) {
                    Ok(bytes) => bytes,
                    Err(err) => {
                        return error_outcome(control.action, control.id, control.placement, control.quiet, &err);
                    }
                }
            }
            b'e' => {
                if !self.allow_external {
                    return error_outcome(
                        control.action,
                        control.id,
                        control.placement,
                        control.quiet,
                        "EPERM:external GPU surfaces are unavailable",
                    );
                }
                if control.format != AssetFormat::External {
                    return error_outcome(
                        control.action,
                        control.id,
                        control.placement,
                        control.quiet,
                        "EINVAL:medium t=e requires f=ext",
                    );
                }
                match decode_utf8_base64(body) {
                    Ok(handle) => handle.into_bytes(),
                    Err(err) => {
                        return error_outcome(control.action, control.id, control.placement, control.quiet, &err);
                    }
                }
            }
            _ => {
                return error_outcome(
                    control.action,
                    control.id,
                    control.placement,
                    control.quiet,
                    "EINVAL:unknown medium",
                );
            }
        };
        self.finish_load(control, raw, ctx)
    }

    fn finish_load(&mut self, control: Control, raw: Vec<u8>, ctx: &Context) -> Outcome {
        let bytes = if control.compressed {
            match miniz_oxide::inflate::decompress_to_vec_zlib_with_limit(&raw, MAX_TRANSFER) {
                Ok(data) => data,
                Err(_) => {
                    return error_outcome(
                        control.action,
                        control.id,
                        control.placement,
                        control.quiet,
                        "EBADFORMAT:invalid or oversized zlib payload",
                    );
                }
            }
        } else {
            raw
        };

        if let Err(err) = validate_asset(control.format, &bytes) {
            return error_outcome(control.action, control.id, control.placement, control.quiet, err);
        }

        if self.quota > 0 && bytes.len() > self.quota {
            return error_outcome(
                control.action,
                control.id,
                control.placement,
                control.quiet,
                "ENOMEM:asset exceeds memory quota",
            );
        }

        let anonymous = control.id == 0;
        let id = if anonymous { self.allocate_id() } else { control.id };
        let prev_gen = if let Some(old) = self.assets.remove(&id) {
            self.used = self.used.saturating_sub(old.byte_len());
            self.order.retain(|&other| other != id);
            old.generation
        } else {
            0
        };

        self.evict_to_quota(bytes.len());
        self.used = self.used.saturating_add(bytes.len());
        self.order.push(id);
        self.assets.insert(
            id,
            Scene3dAsset {
                id,
                format: control.format,
                bytes: Arc::from(bytes),
                generation: prev_gen.wrapping_add(1),
                anonymous,
            },
        );
        self.bump();

        if control.action == b'T' {
            let mut place_ctrl = control;
            place_ctrl.id = id;
            return self.handle_place(&place_ctrl, ctx);
        }
        ok_outcome(control.action, id, control.placement, control.quiet, None)
    }

    fn handle_place(&mut self, control: &Control, ctx: &Context) -> Outcome {
        if control.id == 0 || !self.assets.contains_key(&control.id) {
            return error_outcome(
                control.action,
                control.id,
                control.placement,
                control.quiet,
                "ENOENT:asset id not found",
            );
        }
        let cols = if control.cols > 0 {
            control.cols.min(ctx.cols.max(1) as u32)
        } else {
            DEFAULT_COLS.min(ctx.cols.max(1) as u32)
        };
        let rows = if control.rows > 0 {
            control.rows.min(ctx.rows.max(1) as u32)
        } else {
            DEFAULT_ROWS.min(ctx.rows.max(1) as u32)
        };

        let new_placement = Scene3dPlacement {
            asset_id: control.id,
            placement_id: control.placement,
            line: ctx.cursor_line,
            col: ctx.cursor_col,
            cols,
            rows,
            offset_x: control.offset_x,
            offset_y: control.offset_y,
            z: control.z,
            alt_screen: ctx.alt_screen,
            virtual_placement: control.placeholder,
            shading: control.shading.unwrap_or_default(),
            background: control.background.unwrap_or_default(),
            interaction: control.interaction.unwrap_or_default(),
            cursor: control.cursor.clone().unwrap_or_default(),
            drag_cursor: control.drag_cursor.clone().unwrap_or_default(),
            camera: control.camera.unwrap_or_default(),
            animation: control.animation.unwrap_or_default(),
            pick: control.pick.unwrap_or(false),
            update_generation: 0,
            update_payload: None,
        };

        if let Some(existing) = self
            .placements
            .iter_mut()
            .find(|p| p.asset_id == control.id && p.placement_id == control.placement && p.alt_screen == ctx.alt_screen)
        {
            let prev_gen = existing.update_generation;
            let prev_payload = existing.update_payload.clone();
            *existing = new_placement;
            existing.update_generation = prev_gen.wrapping_add(1);
            existing.update_payload = prev_payload;
        } else {
            self.placements.push(new_placement);
        }
        self.bump();

        let cursor_advance = (!control.no_cursor_move && !control.placeholder).then_some((cols, rows));
        ok_outcome(control.action, control.id, control.placement, control.quiet, cursor_advance)
    }

    fn handle_update(&mut self, control: &Control, body: &[u8]) -> Outcome {
        if control.id == 0 {
            return error_outcome(control.action, 0, control.placement, control.quiet, "EINVAL:update requires i=<id>");
        }
        let payload = if body.is_empty() {
            None
        } else {
            let text = match decode_utf8_base64(body) {
                Ok(t) => t,
                Err(err) => return error_outcome(control.action, control.id, control.placement, control.quiet, &err),
            };
            if text.len() > MAX_UPDATE_PAYLOAD {
                return error_outcome(
                    control.action,
                    control.id,
                    control.placement,
                    control.quiet,
                    "ETOOBIG:update payload exceeds 4 MiB limit",
                );
            }
            Some(Arc::<str>::from(text))
        };

        let mut matched = false;
        for placement in &mut self.placements {
            if placement.asset_id != control.id {
                continue;
            }
            if control.has_placement && placement.placement_id != control.placement {
                continue;
            }
            matched = true;
            if let Some(shading) = control.shading {
                placement.shading = shading;
            }
            if let Some(bg) = control.background {
                placement.background = bg;
            }
            if let Some(interaction) = control.interaction {
                placement.interaction = interaction;
            }
            if let Some(ref cursor) = control.cursor {
                placement.cursor = cursor.clone();
            }
            if let Some(ref drag_cursor) = control.drag_cursor {
                placement.drag_cursor = drag_cursor.clone();
            }
            if let Some(camera) = control.camera {
                placement.camera = camera;
            }
            if let Some(anim) = control.animation {
                placement.animation = anim;
            }
            if let Some(t) = control.anim_time {
                placement.animation = AnimationMode::Paused(t);
            }
            if let Some(pick) = control.pick {
                placement.pick = pick;
            }
            if control.cols > 0 {
                placement.cols = control.cols;
            }
            if control.rows > 0 {
                placement.rows = control.rows;
            }
            if control.has_z {
                placement.z = control.z;
            }
            if let Some(ref json) = payload {
                placement.update_payload = Some(json.clone());
            }
            placement.update_generation = placement.update_generation.wrapping_add(1);
        }

        if !matched {
            return error_outcome(
                control.action,
                control.id,
                control.placement,
                control.quiet,
                "ENOENT:no matching placement",
            );
        }
        self.bump();
        ok_outcome(control.action, control.id, control.placement, control.quiet, None)
    }

    fn handle_delete(&mut self, control: &Control, ctx: &Context) -> Outcome {
        let before_placements = self.placements.len();
        let before_assets = self.assets.len();
        match control.delete {
            b'i' => {
                self.placements.retain(|p| p.asset_id != control.id);
                self.remove_asset(control.id);
            }
            b'p' => {
                self.placements.retain(|p| !(p.asset_id == control.id && p.placement_id == control.placement));
                self.gc_anonymous_assets();
            }
            b'a' => {
                self.placements.retain(|p| p.alt_screen != ctx.alt_screen);
                self.gc_anonymous_assets();
            }
            b'A' => {
                self.placements.clear();
                self.assets.clear();
                self.order.clear();
                self.used = 0;
            }
            b'c' => {
                self.placements.retain(|p| {
                    p.alt_screen != ctx.alt_screen
                        || ctx.cursor_line < p.line
                        || ctx.cursor_line >= p.line + i64::from(p.rows)
                        || ctx.cursor_col < p.col
                        || ctx.cursor_col >= p.col + p.cols as usize
                });
                self.gc_anonymous_assets();
            }
            b'y' => {
                let target_line = ctx.screen_top + i64::from(control.y.saturating_sub(1));
                self.placements.retain(|p| {
                    p.alt_screen != ctx.alt_screen || target_line < p.line || target_line >= p.line + i64::from(p.rows)
                });
                self.gc_anonymous_assets();
            }
            _ => {
                return error_outcome(
                    control.action,
                    control.id,
                    control.placement,
                    control.quiet,
                    "EINVAL:unknown delete selector",
                );
            }
        }
        if self.placements.len() != before_placements || self.assets.len() != before_assets {
            self.bump();
        }
        ok_outcome(control.action, control.id, control.placement, control.quiet, None)
    }

    pub fn remap_lines(&mut self, map: impl Fn(i64) -> Option<i64>) {
        if self.placements.is_empty() {
            return;
        }
        let mut changed = false;
        self.placements.retain_mut(|p| {
            if p.alt_screen || p.virtual_placement {
                return true;
            }
            match map(p.line) {
                Some(new_line) => {
                    if new_line != p.line {
                        p.line = new_line;
                        changed = true;
                    }
                    true
                }
                None => {
                    changed = true;
                    false
                }
            }
        });
        if changed {
            self.gc_anonymous_assets();
            self.bump();
        }
    }

    pub fn prune(&mut self, oldest_line: i64, alt_screen: bool) {
        if self.placements.is_empty() {
            return;
        }
        let before = self.placements.len();
        self.placements
            .retain(|p| p.alt_screen != alt_screen || p.virtual_placement || p.line + i64::from(p.rows) > oldest_line);
        if self.placements.len() != before {
            self.gc_anonymous_assets();
            self.bump();
        }
    }

    pub fn scroll_region(&mut self, top: i64, bottom: i64, cols: std::ops::Range<usize>, delta: i64, alt_screen: bool) {
        if self.placements.is_empty() || delta == 0 {
            return;
        }
        let mut changed = false;
        self.placements.retain_mut(|p| {
            if p.alt_screen != alt_screen || p.virtual_placement {
                return true;
            }
            let p_end = p.line + i64::from(p.rows) - 1;
            let p_col_end = p.col + p.cols as usize;
            if p.line < top || p_end > bottom || p.col < cols.start || p_col_end > cols.end {
                return true;
            }
            let next_line = p.line + delta;
            let next_end = next_line + i64::from(p.rows) - 1;
            if next_end < top || next_line > bottom {
                changed = true;
                false
            } else {
                p.line = next_line;
                changed = true;
                true
            }
        });
        if changed {
            self.gc_anonymous_assets();
            self.bump();
        }
    }

    pub fn clear_screen(&mut self, screen_top: i64, rows: usize, alt_screen: bool) {
        if self.placements.is_empty() {
            return;
        }
        let screen_bottom = screen_top + rows as i64;
        let before = self.placements.len();
        self.placements.retain(|p| {
            p.alt_screen != alt_screen
                || p.virtual_placement
                || p.line + i64::from(p.rows) <= screen_top
                || p.line >= screen_bottom
        });
        if self.placements.len() != before {
            self.gc_anonymous_assets();
            self.bump();
        }
    }

    pub fn clear_alt_screen(&mut self) {
        if self.placements.is_empty() {
            return;
        }
        let before = self.placements.len();
        self.placements.retain(|p| !p.alt_screen);
        if self.placements.len() != before {
            self.gc_anonymous_assets();
            self.bump();
        }
    }

    pub fn clear(&mut self) {
        if self.placements.is_empty() && self.assets.is_empty() && self.pending.is_none() {
            return;
        }
        self.placements.clear();
        self.assets.clear();
        self.order.clear();
        self.pending = None;
        self.used = 0;
        self.bump();
    }

    fn allocate_id(&mut self) -> u32 {
        loop {
            let id = self.next_id;
            self.next_id = self.next_id.wrapping_add(1).max(1);
            if !self.assets.contains_key(&id) {
                return id;
            }
        }
    }

    fn remove_asset(&mut self, id: u32) {
        if let Some(asset) = self.assets.remove(&id) {
            self.used = self.used.saturating_sub(asset.byte_len());
            self.order.retain(|&other| other != id);
        }
    }

    fn gc_anonymous_assets(&mut self) {
        let mut stale = Vec::new();
        for (&id, asset) in &self.assets {
            if asset.anonymous && !self.placements.iter().any(|p| p.asset_id == id) {
                stale.push(id);
            }
        }
        for id in stale {
            self.remove_asset(id);
        }
    }

    fn evict_to_quota(&mut self, incoming: usize) {
        if self.quota == 0 {
            return;
        }
        while self.used.saturating_add(incoming) > self.quota && !self.order.is_empty() {
            let oldest = self.order.remove(0);
            if let Some(asset) = self.assets.remove(&oldest) {
                self.used = self.used.saturating_sub(asset.byte_len());
                self.placements.retain(|p| p.asset_id != oldest);
            }
        }
    }

    fn bump(&mut self) {
        self.generation = self.generation.wrapping_add(1);
    }
}

/// Validates binary/text container framing synchronously in `tron-core`.
fn validate_asset(format: AssetFormat, bytes: &[u8]) -> Result<(), &'static str> {
    match format {
        AssetFormat::Glb => {
            if bytes.len() < 12 {
                return Err("EBADFORMAT:glb payload shorter than 12-byte header");
            }
            if &bytes[0..4] != b"glTF" {
                return Err("EBADFORMAT:invalid glb magic");
            }
            let version = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
            if version != 2 {
                return Err("EBADFORMAT:unsupported glb version (expected 2)");
            }
            let length = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]) as usize;
            if length < 12 || length > bytes.len() {
                return Err("EBADFORMAT:glb length exceeds payload");
            }
            Ok(())
        }
        AssetFormat::Stl => {
            if bytes.len() < 15 {
                return Err("EBADFORMAT:stl payload too short");
            }
            // Binary STL: 80-byte header + u32 count + count * 50 bytes.
            if bytes.len() >= 84 {
                let tri_count = u32::from_le_bytes([bytes[80], bytes[81], bytes[82], bytes[83]]) as usize;
                if let Some(expected) = tri_count.checked_mul(50).and_then(|n| n.checked_add(84))
                    && expected == bytes.len()
                    && tri_count <= 2_000_000
                {
                    return Ok(());
                }
            }
            // ASCII STL starts with "solid" and contains "facet" or "endsolid".
            let trimmed = bytes.iter().position(|b| !b.is_ascii_whitespace()).map_or(bytes, |i| &bytes[i..]);
            if trimmed.starts_with(b"solid")
                && (trimmed.windows(5).any(|w| w == b"facet") || trimmed.windows(8).any(|w| w == b"endsolid"))
            {
                return Ok(());
            }
            Err("EBADFORMAT:invalid binary or ASCII STL payload")
        }
        AssetFormat::Ply => {
            if !(bytes.starts_with(b"ply\n") || bytes.starts_with(b"ply\r\n")) {
                return Err("EBADFORMAT:invalid PLY magic");
            }
            let header_cap = bytes.len().min(64 * 1024);
            if !bytes[..header_cap].windows(10).any(|w| w == b"end_header") {
                return Err("EBADFORMAT:missing PLY end_header");
            }
            Ok(())
        }
        AssetFormat::External => {
            if bytes.is_empty()
                || bytes.len() > 128
                || !bytes.iter().all(|b| b.is_ascii_alphanumeric() || *b == b'-' || *b == b'_')
            {
                return Err("EINVAL:invalid external surface handle");
            }
            Ok(())
        }
    }
}

fn decode_base64(input: &[u8]) -> Result<Vec<u8>, String> {
    if input.is_empty() {
        return Ok(Vec::new());
    }
    BASE64.decode(input).map_err(|e| format!("EINVAL:invalid base64: {e}"))
}

fn decode_utf8_base64(input: &[u8]) -> Result<String, String> {
    let bytes = decode_base64(input)?;
    String::from_utf8(bytes).map_err(|_| "EINVAL:payload is not valid UTF-8".into())
}

fn ok_outcome(action: u8, id: u32, placement: u32, quiet: u32, cursor_advance: Option<(u32, u32)>) -> Outcome {
    if quiet >= 1 {
        return Outcome { response: None, cursor_advance };
    }
    let response = format_response(action, id, placement, "OK");
    Outcome { response: Some(response), cursor_advance }
}

fn error_outcome(action: u8, id: u32, placement: u32, quiet: u32, message: &str) -> Outcome {
    if quiet >= 2 {
        return Outcome::default();
    }
    Outcome { response: Some(format_response(action, id, placement, message)), cursor_advance: None }
}

fn format_response(action: u8, id: u32, placement: u32, status: &str) -> Vec<u8> {
    let mut out = String::from("\x1b_G3");
    let mut sep = false;
    if action != 0 {
        out.push_str("a=");
        out.push(action as char);
        sep = true;
    }
    if id > 0 {
        if sep {
            out.push(',');
        }
        out.push_str(&format!("i={id}"));
        sep = true;
    }
    if placement > 0 {
        if sep {
            out.push(',');
        }
        out.push_str(&format!("p={placement}"));
    }
    out.push(';');
    out.push_str(status);
    out.push_str("\x1b\\");
    out.into_bytes()
}

#[derive(Clone, Debug)]
struct Control {
    action: u8,
    format: AssetFormat,
    medium: u8,
    id: u32,
    placement: u32,
    has_placement: bool,
    cols: u32,
    rows: u32,
    offset_x: u32,
    offset_y: u32,
    z: i32,
    has_z: bool,
    no_cursor_move: bool,
    placeholder: bool,
    compressed: bool,
    size: usize,
    offset: usize,
    more: bool,
    quiet: u32,
    delete: u8,
    y: u32,
    shading: Option<ShadingMode>,
    background: Option<ViewportBackground>,
    interaction: Option<InteractionMode>,
    cursor: Option<ViewportCursor>,
    drag_cursor: Option<ViewportCursor>,
    camera: Option<CameraSpec>,
    animation: Option<AnimationMode>,
    anim_time: Option<f32>,
    pick: Option<bool>,
}

impl Default for Control {
    fn default() -> Self {
        Self {
            action: b'T',
            format: AssetFormat::Glb,
            medium: b'd',
            id: 0,
            placement: 0,
            has_placement: false,
            cols: 0,
            rows: 0,
            offset_x: 0,
            offset_y: 0,
            z: 0,
            has_z: false,
            no_cursor_move: false,
            placeholder: false,
            compressed: false,
            size: 0,
            offset: 0,
            more: false,
            quiet: 0,
            delete: b'a',
            y: 1,
            shading: None,
            background: None,
            interaction: None,
            cursor: None,
            drag_cursor: None,
            camera: None,
            animation: None,
            anim_time: None,
            pick: None,
        }
    }
}

impl Control {
    fn parse(header: &[u8]) -> Result<Self, String> {
        let text = std::str::from_utf8(header).map_err(|_| "EINVAL:control header is not UTF-8".to_owned())?;
        let mut ctrl = Self::default();
        if text.is_empty() {
            return Ok(ctrl);
        }
        for pair in text.split(',') {
            if pair.is_empty() {
                continue;
            }
            let Some((key, val)) = pair.split_once('=') else {
                return Err(format!("EINVAL:malformed control pair `{pair}`"));
            };
            match key {
                "a" => {
                    let b = val.as_bytes();
                    if b.len() != 1 {
                        return Err("EINVAL:action must be 1 byte".into());
                    }
                    ctrl.action = b[0];
                }
                "f" => match val {
                    "glb" => ctrl.format = AssetFormat::Glb,
                    "stl" => ctrl.format = AssetFormat::Stl,
                    "ply" => ctrl.format = AssetFormat::Ply,
                    "ext" => ctrl.format = AssetFormat::External,
                    other => return Err(format!("EUNSUPPORTED:unsupported format `{other}`")),
                },
                "t" => {
                    let b = val.as_bytes();
                    if b.len() != 1 {
                        return Err("EINVAL:medium must be 1 byte".into());
                    }
                    ctrl.medium = b[0];
                }
                "i" => ctrl.id = val.parse().map_err(|_| "EINVAL:invalid i".to_owned())?,
                "p" => {
                    ctrl.placement = val.parse().map_err(|_| "EINVAL:invalid p".to_owned())?;
                    ctrl.has_placement = true;
                }
                "c" => ctrl.cols = val.parse().map_err(|_| "EINVAL:invalid c".to_owned())?,
                "r" => ctrl.rows = val.parse().map_err(|_| "EINVAL:invalid r".to_owned())?,
                "X" => ctrl.offset_x = val.parse().map_err(|_| "EINVAL:invalid X".to_owned())?,
                "Y" => ctrl.offset_y = val.parse().map_err(|_| "EINVAL:invalid Y".to_owned())?,
                "z" => {
                    ctrl.z = val.parse().map_err(|_| "EINVAL:invalid z".to_owned())?;
                    ctrl.has_z = true;
                }
                "C" => ctrl.no_cursor_move = val == "1",
                "U" => ctrl.placeholder = val == "1",
                "o" => match val {
                    "z" => ctrl.compressed = true,
                    other => return Err(format!("EUNSUPPORTED:unknown compression `{other}`")),
                },
                "S" => ctrl.size = val.parse().map_err(|_| "EINVAL:invalid S".to_owned())?,
                "O" => ctrl.offset = val.parse().map_err(|_| "EINVAL:invalid O".to_owned())?,
                "m" => ctrl.more = val == "1",
                "q" => ctrl.quiet = val.parse().map_err(|_| "EINVAL:invalid q".to_owned())?,
                "d" => {
                    let b = val.as_bytes();
                    if b.len() != 1 {
                        return Err("EINVAL:delete selector must be 1 byte".into());
                    }
                    ctrl.delete = b[0];
                }
                "y" => ctrl.y = val.parse().map_err(|_| "EINVAL:invalid y".to_owned())?,
                "s" => {
                    ctrl.shading = Some(match val {
                        "pbr" => ShadingMode::Pbr,
                        "matcap" => ShadingMode::Matcap,
                        "wireframe" => ShadingMode::Wireframe,
                        "normals" => ShadingMode::Normals,
                        "unlit" => ShadingMode::Unlit,
                        other => return Err(format!("EINVAL:unknown shading mode `{other}`")),
                    });
                }
                "bg" => ctrl.background = Some(parse_background(val)?),
                "in" => {
                    ctrl.interaction = Some(match val {
                        "local" => InteractionMode::Local,
                        "none" => InteractionMode::None,
                        "app" => InteractionMode::App,
                        other => return Err(format!("EINVAL:unknown interaction mode `{other}`")),
                    });
                }
                "cur" => ctrl.cursor = Some(parse_cursor(val)?),
                "cur_drag" => ctrl.drag_cursor = Some(parse_cursor(val)?),
                "cam" => ctrl.camera = Some(parse_camera(val)?),
                "anim" => ctrl.animation = Some(parse_animation(val)?),
                "t_anim" => {
                    let t: f32 = val.parse().map_err(|_| "EINVAL:invalid t_anim".to_owned())?;
                    if !t.is_finite() {
                        return Err("EINVAL:non-finite t_anim".into());
                    }
                    ctrl.anim_time = Some(t);
                }
                "pick" => ctrl.pick = Some(val == "1"),
                // Forward compatibility: ignore unknown keys.
                _ => {}
            }
        }
        Ok(ctrl)
    }
}

fn parse_cursor(val: &str) -> Result<ViewportCursor, String> {
    if val == "auto" {
        return Ok(ViewportCursor::Auto);
    }
    if val.is_empty() || val.len() > 32 || !val.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') {
        return Err(format!("EINVAL:invalid cursor name `{val}`"));
    }
    Ok(ViewportCursor::Named(val.to_owned()))
}

fn parse_background(val: &str) -> Result<ViewportBackground, String> {
    if val == "transparent" {
        return Ok(ViewportBackground::Transparent);
    }
    let hex = val.strip_prefix('#').unwrap_or(val);
    let parse_byte = |s: &str| u8::from_str_radix(s, 16).map_err(|_| "EINVAL:invalid bg hex".to_owned());
    match hex.len() {
        6 => Ok(ViewportBackground::Color([
            parse_byte(&hex[0..2])?,
            parse_byte(&hex[2..4])?,
            parse_byte(&hex[4..6])?,
            255,
        ])),
        8 => Ok(ViewportBackground::Color([
            parse_byte(&hex[0..2])?,
            parse_byte(&hex[2..4])?,
            parse_byte(&hex[4..6])?,
            parse_byte(&hex[6..8])?,
        ])),
        _ => Err("EINVAL:bg must be `transparent`, RRGGBB, or RRGGBBAA".into()),
    }
}

fn parse_camera(val: &str) -> Result<CameraSpec, String> {
    if val == "auto" {
        return Ok(CameraSpec::Auto);
    }
    let nums: Result<Vec<f32>, _> = val.split(':').map(str::parse::<f32>).collect();
    let nums = nums.map_err(|_| "EINVAL:cam must be `auto` or yaw:pitch:dist:tx:ty:tz:fov".to_owned())?;
    if nums.len() != 7 || nums.iter().any(|v| !v.is_finite()) {
        return Err("EINVAL:cam expects 7 finite floats separated by `:`".into());
    }
    Ok(CameraSpec::Orbit {
        yaw_deg: nums[0],
        pitch_deg: nums[1],
        distance: nums[2].max(0.01),
        target: [nums[3], nums[4], nums[5]],
        fov_deg: nums[6].clamp(5.0, 150.0),
    })
}

fn parse_animation(val: &str) -> Result<AnimationMode, String> {
    match val {
        "0" | "off" | "pause" => Ok(AnimationMode::Paused(0.0)),
        "1" | "play" => Ok(AnimationMode::Play { clip: 0 }),
        other => {
            if let Some(clip) = other.strip_prefix("play:") {
                let idx: u32 = clip.parse().map_err(|_| "EINVAL:invalid animation clip index".to_owned())?;
                Ok(AnimationMode::Play { clip: idx })
            } else {
                Err(format!("EINVAL:invalid anim value `{other}`"))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ctx() -> Context {
        Context {
            cursor_line: 10,
            cursor_col: 2,
            screen_top: 10,
            rows: 30,
            cols: 80,
            cell_width: 8,
            cell_height: 16,
            alt_screen: false,
        }
    }

    fn minimal_glb() -> Vec<u8> {
        let mut padded_json = b"{\"asset\":{\"version\":\"2.0\"}}".to_vec();
        while !padded_json.len().is_multiple_of(4) {
            padded_json.push(b' ');
        }
        let total = (12 + 8 + padded_json.len()) as u32;
        let mut glb = Vec::with_capacity(total as usize);
        glb.extend_from_slice(b"glTF");
        glb.extend_from_slice(&2u32.to_le_bytes());
        glb.extend_from_slice(&total.to_le_bytes());
        glb.extend_from_slice(&(padded_json.len() as u32).to_le_bytes());
        glb.extend_from_slice(&0x4E4F_534Au32.to_le_bytes()); // JSON
        glb.extend_from_slice(&padded_json);
        glb
    }

    #[test]
    fn query_returns_capabilities_without_mutating_state() {
        let mut s = Scene3d::new();
        let out = s.handle(b"a=q,i=7", &ctx());
        assert_eq!(s.generation(), 0);
        assert!(out.cursor_advance.is_none());
        let resp = String::from_utf8(out.response.unwrap_or_default()).unwrap_or_default();
        assert!(resp.starts_with("\x1b_G3a=q,i=7,v=0,fmt=glb+stl+ply,ext=0,pick=1,max_mem="));
        assert!(resp.ends_with(";OK\x1b\\"));
    }

    #[test]
    fn chunked_load_place_update_and_delete_roundtrip() {
        let mut s = Scene3d::new();
        let glb = minimal_glb();
        let b64 = BASE64.encode(&glb);
        let mid = b64.len() / 2;

        // First chunk (m=1)
        let first = format!("a=T,i=3,f=glb,t=d,m=1,c=24,r=12,s=matcap,bg=112233;{}", &b64[..mid]);
        let o1 = s.handle(first.as_bytes(), &ctx());
        assert!(o1.response.is_none());
        assert!(s.placements().is_empty());

        // Final chunk (m=0)
        let second = format!("m=0;{}", &b64[mid..]);
        let o2 = s.handle(second.as_bytes(), &ctx());
        assert_eq!(o2.response.as_deref(), Some(&b"\x1b_G3a=T,i=3;OK\x1b\\"[..]));
        assert_eq!(o2.cursor_advance, Some((24, 12)));
        assert_eq!(s.assets().len(), 1);
        assert_eq!(s.placements().len(), 1);
        assert_eq!(s.placements()[0].shading, ShadingMode::Matcap);
        assert_eq!(s.placements()[0].background, ViewportBackground::Color([0x11, 0x22, 0x33, 0xff]));

        // Live update (`a=u`)
        let upd_json = BASE64.encode(r#"{"transforms":{"Cube":{"t":[1,2,3]}}}"#);
        let upd = format!("a=u,i=3,s=wireframe,cur=crosshair,cur_drag=move,cam=45:20:3.5:0:0:0:50;{upd_json}");
        let o3 = s.handle(upd.as_bytes(), &ctx());
        assert_eq!(o3.response.as_deref(), Some(&b"\x1b_G3a=u,i=3;OK\x1b\\"[..]));
        assert_eq!(s.placements()[0].shading, ShadingMode::Wireframe);
        assert_eq!(s.placements()[0].cursor, ViewportCursor::Named("crosshair".into()));
        assert_eq!(s.placements()[0].drag_cursor, ViewportCursor::Named("move".into()));
        assert_eq!(s.placements()[0].update_generation, 1);
        assert!(s.placements()[0].update_payload.as_deref().is_some_and(|j| j.contains("Cube")));

        // Delete asset (`a=d,d=i`)
        let o4 = s.handle(b"a=d,d=i,i=3", &ctx());
        assert_eq!(o4.response.as_deref(), Some(&b"\x1b_G3a=d,i=3;OK\x1b\\"[..]));
        assert!(s.placements().is_empty());
        assert!(s.assets().is_empty());
    }

    #[test]
    fn rejects_invalid_glb_magic_and_disallowed_file_transfers() {
        let mut s = Scene3d::new();
        let bad = format!("a=T,i=1,f=glb;{}", BASE64.encode(b"NOT_A_GLB_HEADER_1234"));
        let out = s.handle(bad.as_bytes(), &ctx());
        let resp = String::from_utf8(out.response.unwrap_or_default()).unwrap_or_default();
        assert!(resp.contains("EBADFORMAT"), "expected EBADFORMAT, got {resp:?}");
        assert!(s.assets().is_empty());

        s.set_limits(DEFAULT_QUOTA, false);
        let file_req = format!("a=T,i=2,f=glb,t=f;{}", BASE64.encode(b"/tmp/foo.glb"));
        let out = s.handle(file_req.as_bytes(), &ctx());
        let resp = String::from_utf8(out.response.unwrap_or_default()).unwrap_or_default();
        assert!(resp.contains("EPERM"), "expected EPERM, got {resp:?}");
    }

    #[test]
    fn anonymous_asset_is_gc_ed_when_pruned_from_scrollback() {
        let mut s = Scene3d::new();
        let req = format!("a=T,f=glb,c=10,r=4;{}", BASE64.encode(minimal_glb()));
        let out = s.handle(req.as_bytes(), &ctx());
        assert!(out.response.is_some());
        assert_eq!(s.assets().len(), 1);
        assert_eq!(s.placements().len(), 1);

        // Placement occupies lines 10..14; pruning at oldest=14 removes it and its anonymous asset.
        s.prune(14, false);
        assert!(s.placements().is_empty());
        assert!(s.assets().is_empty());
    }

    #[test]
    fn zlib_compressed_glb_loads_cleanly() {
        let mut s = Scene3d::new();
        let glb = minimal_glb();
        let compressed = miniz_oxide::deflate::compress_to_vec_zlib(&glb, 6);
        let req = format!("a=T,i=5,f=glb,o=z,c=16,r=8;{}", BASE64.encode(&compressed));
        let out = s.handle(req.as_bytes(), &ctx());
        assert_eq!(out.response.as_deref(), Some(&b"\x1b_G3a=T,i=5;OK\x1b\\"[..]));
        assert_eq!(s.assets().get(&5).map(|a| a.bytes.as_ref()), Some(glb.as_slice()));
    }

    #[test]
    fn external_surface_requires_opt_in_and_advertises_ext_capability() {
        let mut s = Scene3d::new();
        let ext = format!("a=T,i=9,f=ext,t=e;{}", BASE64.encode(b"ext_1"));
        let denied = s.handle(ext.as_bytes(), &ctx());
        let resp = String::from_utf8(denied.response.unwrap_or_default()).unwrap_or_default();
        assert!(resp.contains("EPERM"), "expected EPERM when external surfaces disabled, got {resp:?}");

        s.set_external_surfaces(true);
        let q = s.handle(b"a=q,i=2", &ctx());
        let q_resp = String::from_utf8(q.response.unwrap_or_default()).unwrap_or_default();
        assert!(q_resp.contains("fmt=glb+stl+ply+ext,ext=1"), "expected ext=1 capability, got {q_resp:?}");

        let ok = s.handle(ext.as_bytes(), &ctx());
        assert_eq!(ok.response.as_deref(), Some(&b"\x1b_G3a=T,i=9;OK\x1b\\"[..]));
        assert_eq!(s.assets().get(&9).and_then(Scene3dAsset::external_handle), Some("ext_1"));
    }
}
