//! C99 ABI bindings for `libtron`.
//!
//! Matches `include/libtron.h` exactly. Every `extern "C"` entrypoint validates
//! pointers and wraps execution in [`std::panic::catch_unwind`] so panics never
//! unwind across the FFI boundary.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr;

use libtron::input::{Key, KeyEvent, KeyLocation, KeyModes, KeyState, Mods, NamedKey, PhysicalKey};
use libtron::{Color, ColorKind, CursorShape, InteractionMode, Modes, Parser, ShadingMode, Snapshot, Terminal, mouse};

/// ABI version returned by [`tron_abi_version`] and defined as `TRON_ABI_VERSION` in `libtron.h`.
pub const TRON_ABI_VERSION: u32 = 1;

#[repr(C)]
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum TronStatus {
    Ok = 0,
    ErrNull = 1,
    ErrInvalidArg = 2,
    ErrOutOfRange = 3,
    ErrPanic = 4,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct TronBytes {
    pub ptr: *mut u8,
    pub len: usize,
    pub cap: usize,
}

impl TronBytes {
    const EMPTY: Self = Self { ptr: ptr::null_mut(), len: 0, cap: 0 };

    fn from_vec(mut v: Vec<u8>) -> Self {
        if v.is_empty() {
            return Self::EMPTY;
        }
        let ptr = v.as_mut_ptr();
        let len = v.len();
        let cap = v.capacity();
        std::mem::forget(v);
        Self { ptr, len, cap }
    }
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct TronColor {
    pub kind: u8,
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

impl From<Color> for TronColor {
    fn from(color: Color) -> Self {
        match color.kind() {
            ColorKind::Default => Self { kind: 0, r: 0, g: 0, b: 0 },
            ColorKind::Indexed(idx) => Self { kind: 1, r: idx, g: 0, b: 0 },
            ColorKind::Rgb(r, g, b) => Self { kind: 2, r, g, b },
        }
    }
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct TronCell {
    pub codepoint: u32,
    pub fg: TronColor,
    pub bg: TronColor,
    pub flags: u16,
    pub extended: u16,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct TronCursor {
    pub row: usize,
    pub col: usize,
    pub shape: u8,
    pub visible: bool,
    pub blinking: bool,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct TronScene3dPlacement {
    pub asset_id: u32,
    pub placement_id: u32,
    pub line: i64,
    pub col: usize,
    pub cols: u32,
    pub rows: u32,
    pub z: i32,
    pub shading: u8,
    pub interaction: u8,
    pub alt_screen: bool,
    pub virtual_placement: bool,
    pub pick: bool,
}

/// Opaque C handle owning a headless [`Terminal`] and [`Parser`].
pub struct TronTerminal {
    term: Terminal,
    parser: Parser,
}

/// Opaque C handle owning a reusable [`Snapshot`].
pub struct TronSnapshot {
    snapshot: Snapshot,
}

fn guard_status(f: impl FnOnce() -> TronStatus) -> TronStatus {
    catch_unwind(AssertUnwindSafe(f)).unwrap_or(TronStatus::ErrPanic)
}

#[unsafe(no_mangle)]
pub extern "C" fn tron_abi_version() -> u32 {
    TRON_ABI_VERSION
}

/// Releases a [`TronBytes`] buffer returned by a `libtron-c` function.
///
/// # Safety
/// `bytes` must have been returned by a `libtron-c` API (or be zero-initialized)
/// and must not be freed more than once.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tron_bytes_free(bytes: TronBytes) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        if !bytes.ptr.is_null() && bytes.cap > 0 {
            // SAFETY: pointer, length, and capacity came directly from `TronBytes::from_vec`.
            let _ = unsafe { Vec::from_raw_parts(bytes.ptr, bytes.len, bytes.cap) };
        }
    }));
}

#[unsafe(no_mangle)]
pub extern "C" fn tron_terminal_new(cols: usize, rows: usize, scrollback: usize) -> *mut TronTerminal {
    catch_unwind(AssertUnwindSafe(|| {
        let term = Terminal::new(cols.max(1), rows.max(1), scrollback);
        Box::into_raw(Box::new(TronTerminal { term, parser: Parser::new() }))
    }))
    .unwrap_or(ptr::null_mut())
}

/// Destroys a [`TronTerminal`] handle created by [`tron_terminal_new`].
///
/// # Safety
/// `term` must be NULL or a valid pointer previously returned by [`tron_terminal_new`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tron_terminal_free(term: *mut TronTerminal) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        if !term.is_null() {
            // SAFETY: `term` came from `Box::into_raw` in `tron_terminal_new`.
            let _ = unsafe { Box::from_raw(term) };
        }
    }));
}

/// Feeds `len` raw bytes from `bytes` into `term`.
///
/// # Safety
/// `term` must be a valid [`TronTerminal`] pointer, and if `len > 0`, `bytes` must
/// point to at least `len` readable bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tron_terminal_advance(term: *mut TronTerminal, bytes: *const u8, len: usize) -> TronStatus {
    guard_status(|| {
        if term.is_null() || (len > 0 && bytes.is_null()) {
            return TronStatus::ErrNull;
        }
        // SAFETY: checked non-null above; caller guarantees exclusive mutable access.
        let handle = unsafe { &mut *term };
        let slice = if len == 0 {
            &[]
        } else {
            // SAFETY: checked non-null and readable for `len` bytes per contract.
            unsafe { std::slice::from_raw_parts(bytes, len) }
        };
        handle.parser.advance(&mut handle.term, slice);
        TronStatus::Ok
    })
}

/// Resizes `term` to `cols` x `rows`.
///
/// # Safety
/// `term` must be a valid [`TronTerminal`] pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tron_terminal_resize(term: *mut TronTerminal, cols: usize, rows: usize) -> TronStatus {
    guard_status(|| {
        if term.is_null() {
            return TronStatus::ErrNull;
        }
        if cols == 0 || rows == 0 {
            return TronStatus::ErrInvalidArg;
        }
        // SAFETY: checked non-null above.
        let handle = unsafe { &mut *term };
        handle.term.resize(cols, rows);
        TronStatus::Ok
    })
}

/// Sets cell pixel dimensions used for Kitty graphics & `G3` viewports.
///
/// # Safety
/// `term` must be a valid [`TronTerminal`] pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tron_terminal_set_cell_pixels(term: *mut TronTerminal, width: u32, height: u32) -> TronStatus {
    guard_status(|| {
        if term.is_null() {
            return TronStatus::ErrNull;
        }
        // SAFETY: checked non-null above.
        let handle = unsafe { &mut *term };
        handle.term.set_cell_pixels(width, height);
        TronStatus::Ok
    })
}

/// Configures `G3` 3D memory quota and local file / external surface permissions.
///
/// # Safety
/// `term` must be a valid [`TronTerminal`] pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tron_terminal_set_scene3d_limits(
    term: *mut TronTerminal,
    quota_bytes: usize,
    allow_files: bool,
    allow_external: bool,
) -> TronStatus {
    guard_status(|| {
        if term.is_null() {
            return TronStatus::ErrNull;
        }
        // SAFETY: checked non-null above.
        let handle = unsafe { &mut *term };
        let s3d = handle.term.scene3d_mut();
        s3d.set_limits(quota_bytes, allow_files);
        s3d.set_external_surfaces(allow_external);
        TronStatus::Ok
    })
}

/// Drains queued terminal response bytes into `*out`.
///
/// # Safety
/// `term` and `out` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tron_terminal_take_responses(term: *mut TronTerminal, out: *mut TronBytes) -> TronStatus {
    guard_status(|| {
        if term.is_null() || out.is_null() {
            return TronStatus::ErrNull;
        }
        // SAFETY: checked non-null above.
        let handle = unsafe { &mut *term };
        let bytes = handle.term.take_responses().unwrap_or_default();
        // SAFETY: `out` is non-null and writable per contract.
        unsafe { *out = TronBytes::from_vec(bytes) };
        TronStatus::Ok
    })
}

/// Copies the current UTF-8 terminal title into `*out`.
///
/// # Safety
/// `term` and `out` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tron_terminal_title(term: *const TronTerminal, out: *mut TronBytes) -> TronStatus {
    guard_status(|| {
        if term.is_null() || out.is_null() {
            return TronStatus::ErrNull;
        }
        // SAFETY: checked non-null above.
        let handle = unsafe { &*term };
        let title = handle.term.title().as_bytes().to_vec();
        // SAFETY: `out` is non-null and writable per contract.
        unsafe { *out = TronBytes::from_vec(title) };
        TronStatus::Ok
    })
}

/// Returns active terminal mode bits (or 0 if `term` is NULL).
///
/// # Safety
/// `term` must be NULL or a valid [`TronTerminal`] pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tron_terminal_modes(term: *const TronTerminal) -> u32 {
    catch_unwind(AssertUnwindSafe(|| {
        if term.is_null() {
            return 0;
        }
        // SAFETY: checked non-null above.
        let handle = unsafe { &*term };
        handle.term.modes().bits()
    }))
    .unwrap_or(0)
}

/// Returns true if `term` is currently on the alternate screen buffer.
///
/// # Safety
/// `term` must be NULL or a valid [`TronTerminal`] pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tron_terminal_is_alt_screen(term: *const TronTerminal) -> bool {
    catch_unwind(AssertUnwindSafe(|| {
        if term.is_null() {
            return false;
        }
        // SAFETY: checked non-null above.
        let handle = unsafe { &*term };
        handle.term.is_alt_screen()
    }))
    .unwrap_or(false)
}

#[unsafe(no_mangle)]
pub extern "C" fn tron_snapshot_new() -> *mut TronSnapshot {
    catch_unwind(AssertUnwindSafe(|| Box::into_raw(Box::new(TronSnapshot { snapshot: Snapshot::default() }))))
        .unwrap_or(ptr::null_mut())
}

/// Destroys a [`TronSnapshot`] created by [`tron_snapshot_new`].
///
/// # Safety
/// `snap` must be NULL or a valid pointer previously returned by [`tron_snapshot_new`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tron_snapshot_free(snap: *mut TronSnapshot) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        if !snap.is_null() {
            // SAFETY: `snap` came from `Box::into_raw` in `tron_snapshot_new`.
            let _ = unsafe { Box::from_raw(snap) };
        }
    }));
}

/// Captures an incremental viewport snapshot from `term` into `snap`.
///
/// # Safety
/// `term` and `snap` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tron_terminal_snapshot(term: *mut TronTerminal, snap: *mut TronSnapshot) -> TronStatus {
    guard_status(|| {
        if term.is_null() || snap.is_null() {
            return TronStatus::ErrNull;
        }
        // SAFETY: checked non-null above.
        let t = unsafe { &mut *term };
        let s = unsafe { &mut *snap };
        t.term.snapshot(&mut s.snapshot);
        TronStatus::Ok
    })
}

/// Returns the column count of `snap` (or 0 if NULL).
///
/// # Safety
/// `snap` must be NULL or a valid [`TronSnapshot`] pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tron_snapshot_cols(snap: *const TronSnapshot) -> usize {
    catch_unwind(AssertUnwindSafe(|| if snap.is_null() { 0 } else { unsafe { &*snap }.snapshot.cols })).unwrap_or(0)
}

/// Returns the row count of `snap` (or 0 if NULL).
///
/// # Safety
/// `snap` must be NULL or a valid [`TronSnapshot`] pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tron_snapshot_rows(snap: *const TronSnapshot) -> usize {
    catch_unwind(AssertUnwindSafe(|| if snap.is_null() { 0 } else { unsafe { &*snap }.snapshot.rows() })).unwrap_or(0)
}

/// Returns the absolute top line number of `snap` (or 0 if NULL).
///
/// # Safety
/// `snap` must be NULL or a valid [`TronSnapshot`] pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tron_snapshot_top_line(snap: *const TronSnapshot) -> i64 {
    catch_unwind(AssertUnwindSafe(|| if snap.is_null() { 0 } else { unsafe { &*snap }.snapshot.top_line })).unwrap_or(0)
}

/// Returns true if viewport `row` changed since the previous snapshot.
///
/// # Safety
/// `snap` must be NULL or a valid [`TronSnapshot`] pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tron_snapshot_row_damaged(snap: *const TronSnapshot, row: usize) -> bool {
    catch_unwind(AssertUnwindSafe(|| {
        if snap.is_null() {
            return false;
        }
        // SAFETY: checked non-null above.
        let s = unsafe { &*snap };
        s.snapshot.damaged.get(row).copied().unwrap_or(false)
    }))
    .unwrap_or(false)
}

/// Writes the snapshot cursor state into `*out`.
///
/// # Safety
/// `snap` and `out` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tron_snapshot_cursor(snap: *const TronSnapshot, out: *mut TronCursor) -> TronStatus {
    guard_status(|| {
        if snap.is_null() || out.is_null() {
            return TronStatus::ErrNull;
        }
        // SAFETY: checked non-null above.
        let cursor = unsafe { &*snap }.snapshot.cursor();
        let shape = match cursor.shape {
            CursorShape::Block => 0,
            CursorShape::Beam => 1,
            CursorShape::Underline => 2,
        };
        // SAFETY: `out` is non-null and writable per contract.
        unsafe {
            *out = TronCursor {
                row: cursor.row,
                col: cursor.col,
                shape,
                visible: cursor.visible,
                blinking: cursor.blinking,
            };
        }
        TronStatus::Ok
    })
}

/// Reads cell `(row, col)` from `snap` into `*out`.
///
/// # Safety
/// `snap` and `out` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tron_snapshot_cell(
    snap: *const TronSnapshot,
    row: usize,
    col: usize,
    out: *mut TronCell,
) -> TronStatus {
    guard_status(|| {
        if snap.is_null() || out.is_null() {
            return TronStatus::ErrNull;
        }
        // SAFETY: checked non-null above.
        let snapshot = unsafe { &(*snap).snapshot };
        let Some(grid_row) = snapshot.rows.get(row) else {
            return TronStatus::ErrOutOfRange;
        };
        let Some(cell) = grid_row.cells.get(col) else {
            return TronStatus::ErrOutOfRange;
        };
        let ch = if cell.ch == '\0' { ' ' } else { cell.ch };
        // SAFETY: `out` is non-null and writable per contract.
        unsafe {
            *out = TronCell {
                codepoint: ch as u32,
                fg: TronColor::from(cell.fg),
                bg: TronColor::from(cell.bg),
                flags: cell.flags.bits(),
                extended: cell.extended,
            };
        }
        TronStatus::Ok
    })
}

/// Extracts UTF-8 text of viewport `row` (trailing empty cells trimmed) into `*out`.
///
/// # Safety
/// `snap` and `out` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tron_snapshot_row_text(
    snap: *const TronSnapshot,
    row: usize,
    out: *mut TronBytes,
) -> TronStatus {
    guard_status(|| {
        if snap.is_null() || out.is_null() {
            return TronStatus::ErrNull;
        }
        // SAFETY: checked non-null above.
        let snapshot = unsafe { &(*snap).snapshot };
        let Some(grid_row) = snapshot.rows.get(row) else {
            return TronStatus::ErrOutOfRange;
        };
        let end = grid_row.occupied().min(grid_row.cells.len());
        let mut text = String::with_capacity(end);
        for (col, cell) in grid_row.cells[..end].iter().enumerate() {
            if cell.flags.contains(libtron::Flags::WIDE_SPACER) {
                continue;
            }
            text.push(if cell.ch == '\0' { ' ' } else { cell.ch });
            if cell.flags.contains(libtron::Flags::GRAPHEME)
                && let Some(extra) = grid_row.combining(col)
            {
                text.push_str(extra);
            }
        }
        let trimmed = text.trim_end_matches(' ').as_bytes().to_vec();
        // SAFETY: `out` is non-null and writable per contract.
        unsafe { *out = TronBytes::from_vec(trimmed) };
        TronStatus::Ok
    })
}

/// Returns the number of active Graphics 3D (`G3`) viewport placements in `snap`.
///
/// # Safety
/// `snap` must be NULL or a valid [`TronSnapshot`] pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tron_snapshot_scene3d_count(snap: *const TronSnapshot) -> usize {
    catch_unwind(AssertUnwindSafe(
        || {
            if snap.is_null() { 0 } else { unsafe { &*snap }.snapshot.scene3d_placements.len() }
        },
    ))
    .unwrap_or(0)
}

/// Reads `G3` placement `index` from `snap` into `*out`.
///
/// # Safety
/// `snap` and `out` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tron_snapshot_scene3d_placement(
    snap: *const TronSnapshot,
    index: usize,
    out: *mut TronScene3dPlacement,
) -> TronStatus {
    guard_status(|| {
        if snap.is_null() || out.is_null() {
            return TronStatus::ErrNull;
        }
        // SAFETY: checked non-null above.
        let snapshot = unsafe { &(*snap).snapshot };
        let Some(p) = snapshot.scene3d_placements.get(index) else {
            return TronStatus::ErrOutOfRange;
        };
        let shading = match p.shading {
            ShadingMode::Pbr => 0,
            ShadingMode::Matcap => 1,
            ShadingMode::Wireframe => 2,
            ShadingMode::Normals => 3,
            ShadingMode::Unlit => 4,
        };
        let interaction = match p.interaction {
            InteractionMode::Local => 0,
            InteractionMode::None => 1,
            InteractionMode::App => 2,
        };
        // SAFETY: `out` is non-null and writable per contract.
        unsafe {
            *out = TronScene3dPlacement {
                asset_id: p.asset_id,
                placement_id: p.placement_id,
                line: p.line,
                col: p.col,
                cols: p.cols,
                rows: p.rows,
                z: p.z,
                shading,
                interaction,
                alt_screen: p.alt_screen,
                virtual_placement: p.virtual_placement,
                pick: p.pick,
            };
        }
        TronStatus::Ok
    })
}

/// Encodes a mouse event (X10 or SGR) into `*out`.
///
/// # Safety
/// `out` must be a valid writable pointer.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn tron_encode_mouse(
    button_code: u8,
    pressed: bool,
    motion: bool,
    row: usize,
    col: usize,
    mods_bits: u8,
    sgr: bool,
    out: *mut TronBytes,
) -> TronStatus {
    guard_status(|| {
        if out.is_null() {
            return TronStatus::ErrNull;
        }
        let mods = mods_from_bits(mods_bits);
        let bytes = mouse::encode(button_code, pressed, motion, row, col, mods, sgr).unwrap_or_default();
        // SAFETY: `out` is non-null and writable per contract.
        unsafe { *out = TronBytes::from_vec(bytes) };
        TronStatus::Ok
    })
}

/// Encodes a keyboard event (legacy xterm or Kitty keyboard protocol) into `*out`.
///
/// # Safety
/// `out` must be a valid writable pointer; if `text_len > 0`, `text_utf8` must point
/// to `text_len` readable UTF-8 bytes.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn tron_encode_key(
    named_key: u32,
    text_utf8: *const u8,
    text_len: usize,
    mods_bits: u8,
    pressed: bool,
    repeat: bool,
    modes_bits: u32,
    kitty_flags: u8,
    out: *mut TronBytes,
) -> TronStatus {
    guard_status(|| {
        if out.is_null() || (text_len > 0 && text_utf8.is_null()) {
            return TronStatus::ErrNull;
        }
        let text = if text_len == 0 {
            None
        } else {
            // SAFETY: checked non-null and valid for `text_len` bytes per contract.
            let slice = unsafe { std::slice::from_raw_parts(text_utf8, text_len) };
            match std::str::from_utf8(slice) {
                Ok(s) => Some(s.to_owned()),
                Err(_) => return TronStatus::ErrInvalidArg,
            }
        };
        let logical_key = match named_key_from_u32(named_key) {
            Some(named) => Key::Named(named),
            None => match &text {
                Some(s) => Key::Character(s.clone()),
                None => Key::Unidentified,
            },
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
        let term_modes = Modes::from_bits_truncate(modes_bits);
        let key_modes = KeyModes {
            app_cursor: term_modes.contains(Modes::APP_CURSOR),
            app_keypad: term_modes.contains(Modes::APP_KEYPAD),
            app_escape: term_modes.contains(Modes::APP_ESCAPE),
            kitty_flags,
            modify_other_keys: 0,
        };
        let bytes = libtron::input::encode(&event, mods_from_bits(mods_bits), key_modes).unwrap_or_default();
        // SAFETY: `out` is non-null and writable per contract.
        unsafe { *out = TronBytes::from_vec(bytes) };
        TronStatus::Ok
    })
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

fn named_key_from_u32(code: u32) -> Option<NamedKey> {
    Some(match code {
        1 => NamedKey::Escape,
        2 => NamedKey::Enter,
        3 => NamedKey::Tab,
        4 => NamedKey::Backspace,
        5 => NamedKey::Insert,
        6 => NamedKey::Delete,
        7 => NamedKey::ArrowLeft,
        8 => NamedKey::ArrowRight,
        9 => NamedKey::ArrowUp,
        10 => NamedKey::ArrowDown,
        11 => NamedKey::PageUp,
        12 => NamedKey::PageDown,
        13 => NamedKey::Home,
        14 => NamedKey::End,
        15 => NamedKey::F1,
        16 => NamedKey::F2,
        17 => NamedKey::F3,
        18 => NamedKey::F4,
        19 => NamedKey::F5,
        20 => NamedKey::F6,
        21 => NamedKey::F7,
        22 => NamedKey::F8,
        23 => NamedKey::F9,
        24 => NamedKey::F10,
        25 => NamedKey::F11,
        26 => NamedKey::F12,
        _ => return None,
    })
}
