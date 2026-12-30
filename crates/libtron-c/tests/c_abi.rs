//! End-to-end FFI verification of `libtron-c` (`include/libtron.h`).

use std::ptr;

use libtron_c::{
    TRON_ABI_VERSION, TronBytes, TronCell, TronCursor, TronScene3dPlacement, TronStatus, tron_abi_version,
    tron_bytes_free, tron_encode_key, tron_encode_mouse, tron_snapshot_cell, tron_snapshot_cols, tron_snapshot_cursor,
    tron_snapshot_free, tron_snapshot_new, tron_snapshot_row_damaged, tron_snapshot_row_text, tron_snapshot_rows,
    tron_snapshot_scene3d_count, tron_snapshot_scene3d_placement, tron_snapshot_top_line, tron_terminal_advance,
    tron_terminal_free, tron_terminal_is_alt_screen, tron_terminal_modes, tron_terminal_new, tron_terminal_resize,
    tron_terminal_set_cell_pixels, tron_terminal_set_scene3d_limits, tron_terminal_snapshot,
    tron_terminal_take_responses, tron_terminal_title,
};
use tron_3d::{PlaceOptions, build_demo_glb, encode_transmit_and_place_inline};

fn bytes_to_vec(bytes: TronBytes) -> Vec<u8> {
    if bytes.ptr.is_null() || bytes.len == 0 {
        // SAFETY: safe to pass empty/null `TronBytes` to `tron_bytes_free`.
        unsafe { tron_bytes_free(bytes) };
        return Vec::new();
    }
    // SAFETY: `bytes.ptr` is valid for `bytes.len` bytes until freed below.
    let copy = unsafe { std::slice::from_raw_parts(bytes.ptr, bytes.len) }.to_vec();
    // SAFETY: freeing owned `TronBytes` once.
    unsafe { tron_bytes_free(bytes) };
    copy
}

#[test]
fn c_abi_full_lifecycle_cells_t3_and_encoders() {
    assert_eq!(tron_abi_version(), TRON_ABI_VERSION);

    // Null-safety checks across APIs.
    // SAFETY: explicitly exercising NULL pointer rejection.
    unsafe {
        assert_eq!(tron_terminal_advance(ptr::null_mut(), ptr::null(), 0), TronStatus::ErrNull);
        assert_eq!(tron_terminal_resize(ptr::null_mut(), 80, 24), TronStatus::ErrNull);
        assert_eq!(tron_terminal_modes(ptr::null()), 0);
        assert!(!tron_terminal_is_alt_screen(ptr::null()));
        assert_eq!(tron_snapshot_cols(ptr::null()), 0);
        assert_eq!(tron_snapshot_rows(ptr::null()), 0);
        assert_eq!(tron_snapshot_top_line(ptr::null()), 0);
        assert!(!tron_snapshot_row_damaged(ptr::null(), 0));
        tron_terminal_free(ptr::null_mut());
        tron_snapshot_free(ptr::null_mut());
    }

    let term = tron_terminal_new(60, 20, 100);
    assert!(!term.is_null());
    let snap = tron_snapshot_new();
    assert!(!snap.is_null());

    // SAFETY: `term` and `snap` are freshly allocated valid handles.
    unsafe {
        assert_eq!(tron_terminal_resize(term, 0, 10), TronStatus::ErrInvalidArg);
        assert_eq!(tron_terminal_set_cell_pixels(term, 8, 16), TronStatus::Ok);
        assert_eq!(tron_terminal_set_scene3d_limits(term, 32 * 1024 * 1024, false, true), TronStatus::Ok);

        let stream = b"\x1b]2;C-ABI Title\x07\x1b[1;38;2;12;200;250mTron\x1b[0m\x1b_T3a=q,i=5\x1b\\";
        assert_eq!(tron_terminal_advance(term, stream.as_ptr(), stream.len()), TronStatus::Ok);

        let mut title_raw = TronBytes { ptr: ptr::null_mut(), len: 0, cap: 0 };
        assert_eq!(tron_terminal_title(term, &mut title_raw), TronStatus::Ok);
        assert_eq!(bytes_to_vec(title_raw), b"C-ABI Title");

        let mut resp_raw = TronBytes { ptr: ptr::null_mut(), len: 0, cap: 0 };
        assert_eq!(tron_terminal_take_responses(term, &mut resp_raw), TronStatus::Ok);
        let resp = String::from_utf8_lossy(&bytes_to_vec(resp_raw)).into_owned();
        assert!(resp.contains("ext=1"), "expected ext=1 in T3 query reply, got {resp:?}");

        // Place a real `.glb` 3D scene via T3 protocol and verify C-ABI placement inspection.
        let glb = build_demo_glb();
        let opts = PlaceOptions { cols: 24, rows: 10, pick: true, ..PlaceOptions::default() };
        let t3_seq = encode_transmit_and_place_inline(7, 2, &glb, true, &opts);
        assert_eq!(tron_terminal_advance(term, t3_seq.as_ptr(), t3_seq.len()), TronStatus::Ok);

        assert_eq!(tron_terminal_snapshot(term, snap), TronStatus::Ok);
        assert_eq!(tron_snapshot_cols(snap), 60);
        assert_eq!(tron_snapshot_rows(snap), 20);
        assert!(tron_snapshot_row_damaged(snap, 0));

        let mut cell = TronCell::default();
        assert_eq!(tron_snapshot_cell(snap, 0, 0, &mut cell), TronStatus::Ok);
        assert_eq!(cell.codepoint, u32::from('T'));
        assert_eq!(cell.fg.kind, 2); // RGB
        assert_eq!((cell.fg.r, cell.fg.g, cell.fg.b), (12, 200, 250));
        assert_ne!(cell.flags & 1, 0); // BOLD
        assert_eq!(tron_snapshot_cell(snap, 99, 0, &mut cell), TronStatus::ErrOutOfRange);

        let mut row0_raw = TronBytes { ptr: ptr::null_mut(), len: 0, cap: 0 };
        assert_eq!(tron_snapshot_row_text(snap, 0, &mut row0_raw), TronStatus::Ok);
        assert_eq!(bytes_to_vec(row0_raw), b"Tron");

        let mut cursor = TronCursor::default();
        assert_eq!(tron_snapshot_cursor(snap, &mut cursor), TronStatus::Ok);
        assert!(cursor.visible);

        assert_eq!(tron_snapshot_scene3d_count(snap), 1);
        let mut placement = TronScene3dPlacement::default();
        assert_eq!(tron_snapshot_scene3d_placement(snap, 0, &mut placement), TronStatus::Ok);
        assert_eq!(placement.asset_id, 7);
        assert_eq!(placement.placement_id, 2);
        assert_eq!((placement.cols, placement.rows), (24, 10));
        assert!(placement.pick);
        assert_eq!(tron_snapshot_scene3d_placement(snap, 1, &mut placement), TronStatus::ErrOutOfRange);

        // Mouse & keyboard encoders.
        let mut m_raw = TronBytes { ptr: ptr::null_mut(), len: 0, cap: 0 };
        assert_eq!(tron_encode_mouse(0, true, false, 4, 9, 0, true, &mut m_raw), TronStatus::Ok);
        assert_eq!(bytes_to_vec(m_raw), b"\x1b[<0;10;5M");

        let mut k_raw = TronBytes { ptr: ptr::null_mut(), len: 0, cap: 0 };
        assert_eq!(tron_encode_key(9, ptr::null(), 0, 0, true, false, 0, 0, &mut k_raw), TronStatus::Ok); // ArrowUp
        assert_eq!(bytes_to_vec(k_raw), b"\x1b[A");

        assert_eq!(tron_terminal_resize(term, 80, 30), TronStatus::Ok);
        assert_eq!(tron_terminal_snapshot(term, snap), TronStatus::Ok);
        assert_eq!(tron_snapshot_cols(snap), 80);
        assert_eq!(tron_snapshot_rows(snap), 30);

        tron_snapshot_free(snap);
        tron_terminal_free(term);
    }
}
