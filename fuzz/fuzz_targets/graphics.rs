//! Fuzzes Kitty graphics protocol APC commands, scrolling regions (`Iscrl`),
//! and cell erasures.
#![no_main]

use libfuzzer_sys::fuzz_target;
use tron_core::{Parser, Snapshot, Terminal};

fuzz_target!(|data: &[u8]| {
    let mut term = Terminal::new(20, 10, 50);
    term.set_cell_pixels(8, 16);
    let mut parser = Parser::new();
    let mut seq = Vec::with_capacity(data.len() + 6);
    seq.extend_from_slice(b"\x1b_G");
    seq.extend_from_slice(data);
    seq.extend_from_slice(b"\x1b\\");
    parser.advance(&mut term, &seq);
    // Exercise DECSTBM scrolling and partial erasure over any created placements.
    parser.advance(&mut term, b"\x1b[2;8r\x1b[2S\x1b[1T\x1b[3;3H\x1b[4X");
    let mut snap = Snapshot::default();
    term.snapshot(&mut snap);
});
