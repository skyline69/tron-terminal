//! Terminfo capability replies (`XTGETTCAP`) and small decoding helpers.

use base64::Engine;

use crate::graphics;

pub(super) fn decode_hex(hex: &[u8]) -> Option<Vec<u8>> {
    if !hex.len().is_multiple_of(2) {
        return None;
    }
    hex.chunks(2).map(|pair| u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok()).collect()
}

pub(super) fn decode_osc52(data: &[u8]) -> Result<Vec<u8>, base64::DecodeError> {
    if data.iter().any(u8::is_ascii_whitespace) {
        let compact: Vec<u8> = data.iter().copied().filter(|b| !b.is_ascii_whitespace()).collect();
        graphics::BASE64.decode(compact)
    } else {
        graphics::BASE64.decode(data)
    }
}

/// Terminfo capabilities reported through XTGETTCAP. Empty strings are booleans.
pub(super) fn capability(name: &str) -> Option<&'static str> {
    Some(match name {
        "TN" | "name" => "xterm-tron",
        "Co" | "colors" => "256",
        "RGB" => "8/8/8",
        "Tc" => "",
        "Sxl" => "",
        "XF" => "",
        "Smulx" => "\x1b[4:%p1%dm",
        "Setulc" => "\x1b[58:2::%p1%{65536}%/%d:%p1%{256}%/%{255}%&%d:%p1%{255}%&%d%;m",
        "Setulc1" => "\x1b[58:5:%p1%dm",
        "ol" => "\x1b[59m",
        "smxx" => "\x1b[9m",
        "rmxx" => "\x1b[29m",
        "Smol" => "\x1b[53m",
        "setrgbf" => "\x1b[38:2::%p1%d:%p2%d:%p3%dm",
        "setrgbb" => "\x1b[48:2::%p1%d:%p2%d:%p3%dm",
        "Ms" => "\x1b]52;%p1%s;%p2%s\x07",
        "Cs" => "\x1b]12;%p1%s\x07",
        "Cr" => "\x1b]112\x07",
        "Hls" => "\x1b]8;%p1%s;%p2%s\x1b\\",
        "Spb" => "\x1b]9;4;%p1%d;%p2%d\x07",
        "Ss" => "\x1b[%p1%d q",
        "Se" => "\x1b[0 q",
        "Sync" => "\x1b[?2026%?%p1%{1}%-%tl%eh%;",
        "Cmg" => "\x1b[%i%p1%d;%p2%ds",
        "Clmg" => "\x1b[s",
        "Dsmg" => "\x1b[?69l",
        "Enmg" => "\x1b[?69h",
        "Rect" => "",
        "Eneks" => "\x1b[>4;2m",
        "Dseks" => "\x1b[>4m",
        "indn" => "\x1b[%p1%dS",
        "rin" => "\x1b[%p1%dT",
        "BE" => "\x1b[?2004h",
        "BD" => "\x1b[?2004l",
        "PS" => "\x1b[200~",
        "PE" => "\x1b[201~",
        "fe" => "\x1b[?1004h",
        "fd" => "\x1b[?1004l",
        "kxIN" => "\x1b[I",
        "kxOUT" => "\x1b[O",
        "kbs" => "\x7f",
        _ => return None,
    })
}

pub(super) fn parse_number(bytes: &[u8]) -> Option<usize> {
    std::str::from_utf8(bytes).ok()?.parse().ok()
}
