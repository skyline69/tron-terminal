//! Fuzzes Sixel DCS decoding (`SixelDecoder`) with arbitrary parameters and bytes.
#![no_main]

use libfuzzer_sys::fuzz_target;
use tron_core::sixel::SixelDecoder;
use tron_core::{Params, Parser, Terminal};

fuzz_target!(|data: &[u8]| {
    if data.len() < 3 {
        return;
    }
    let mut decoder = SixelDecoder::new(&Params::default());
    for &b in &data[3..] {
        decoder.put(b);
    }
    let _ = decoder.finish([0, 0, 0]);

    let mut term = Terminal::new(20, 10, 50);
    term.set_cell_pixels(8, 16);
    let mut parser = Parser::new();
    let header = format!("\x1bP{};{};{}q", data[0] % 10, data[1] % 3, data[2] % 10);
    parser.advance(&mut term, header.as_bytes());
    parser.advance(&mut term, &data[3..]);
    parser.advance(&mut term, b"\x1b\\");
});
