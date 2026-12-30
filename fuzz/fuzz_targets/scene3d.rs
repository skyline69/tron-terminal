//! Fuzzes Graphics 3D (`G3`) protocol APC commands, scrollback pruning/scrolling,
//! and binary glTF 2.0 (`.glb`) decoding.
#![no_main]

use libfuzzer_sys::fuzz_target;
use tron_core::{Parser, Snapshot, Terminal};

fuzz_target!(|data: &[u8]| {
    // 1. Fuzz raw `.glb`, `.stl`, and `.ply` decoders directly against adversarial inputs.
    let _ = tron_3d::decode_glb(data);
    let _ = tron_3d::decode_stl(data);
    let _ = tron_3d::decode_ply(data);

    // 2. Fuzz `G3` APC protocol handling + scrollback lifecycle in `tron-core`.
    let mut term = Terminal::new(40, 16, 50);
    term.set_cell_pixels(8, 16);
    term.scene3d_mut().set_limits(4 * 1024 * 1024, false);
    let mut parser = Parser::new();
    let mut seq = Vec::with_capacity(data.len() + 8);
    seq.extend_from_slice(b"\x1b_G3");
    seq.extend_from_slice(data);
    seq.extend_from_slice(b"\x1b\\");
    parser.advance(&mut term, &seq);
    parser.advance(&mut term, b"\x1b[2;10r\x1b[2S\x1b[1T\x1b[2J");
    let mut snap = Snapshot::default();
    term.snapshot(&mut snap);
});
