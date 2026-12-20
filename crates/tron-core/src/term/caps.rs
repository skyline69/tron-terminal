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

/// Terminfo capabilities reported through XTGETTCAP. Empty strings are booleans
/// or marker string capabilities (like `Rect` and `Nobr`).
pub(super) fn capability(name: &str) -> Option<&'static str> {
    Some(match name {
        "TN" | "name" => "xterm-tron",
        "Co" | "colors" => "256",
        "RGB" => "8/8/8",
        "Tc" => "",
        "Sxl" => "",
        "XT" => "",
        "XF" => "",
        "AX" => "",
        "Esgr" => "",
        "Iscrl" => "",
        "Rect" => "",
        "Nobr" => "",
        "E3" => "\x1b[3J",
        "Smulx" => "\x1b[4:%p1%dm",
        "Setulc" => "\x1b[58:2::%p1%{65536}%/%d:%p1%{256}%/%{255}%&%d:%p1%{255}%&%dm",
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
        "Hls" => "\x1b]8;%?%p1%l%tid=%p1%s%;;%p2%s\x1b\\",
        "Spb" => "\x1b]9;4;%p1%d;%p2%d\x07",
        "Spt" => "\x1b]22;%p1%s\x07",
        "Swd" => "\x1b]7;",
        "tsl" => "\x1b]0;",
        "fsl" => "\x07",
        "Ss" => "\x1b[%p1%d q",
        "Se" => "\x1b[0 q",
        "Sync" => "\x1b[?2026%?%p1%{1}%-%tl%eh%;",
        "Cmg" => "\x1b[%i%p1%d;%p2%ds",
        "Clmg" => "\x1b[s",
        "Dsmg" => "\x1b[?69l",
        "Enmg" => "\x1b[?69h",
        "Eneks" => "\x1b[>4;2m",
        "Dseks" => "\x1b[>4m",
        "Enesc" => "\x1b[?7727h",
        "Dsesc" => "\x1b[?7727l",
        "Enbp" => "\x1b[?2004h",
        "Dsbp" => "\x1b[?2004l",
        "Enfcs" => "\x1b[?1004h",
        "Dsfcs" => "\x1b[?1004l",
        "indn" => "\x1b[%p1%dS",
        "rin" => "\x1b[%p1%dT",
        "BE" => "\x1b[?2004h",
        "BD" => "\x1b[?2004l",
        "PS" => "\x1b[200~",
        "PE" => "\x1b[201~",
        "XM" => "\x1b[?1006;1000%?%p1%{1}%=%th%el%;",
        "xm" => "\x1b[<%i%p3%d;%p1%d;%p2%d;%?%p4%tM%em%;",
        "kmous" => "\x1b[<",
        "fe" => "\x1b[?1004h",
        "fd" => "\x1b[?1004l",
        "kxIN" => "\x1b[I",
        "kxOUT" => "\x1b[O",
        "smkx" => "\x1b[?1h\x1b=",
        "rmkx" => "\x1b[?1l\x1b>",
        "kbs" => "\x7f",
        "kcbt" => "\x1b[Z",
        "kdch1" => "\x1b[3~",
        "khome" => "\x1bOH",
        "kend" => "\x1bOF",
        "kich1" => "\x1b[2~",
        "kpp" => "\x1b[5~",
        "knp" => "\x1b[6~",
        "kf1" => "\x1bOP",
        "kf2" => "\x1bOQ",
        "kf3" => "\x1bOR",
        "kf4" => "\x1bOS",
        "kf5" => "\x1b[15~",
        "kf6" => "\x1b[17~",
        "kf7" => "\x1b[18~",
        "kf8" => "\x1b[19~",
        "kf9" => "\x1b[20~",
        "kf10" => "\x1b[21~",
        "kf11" => "\x1b[23~",
        "kf12" => "\x1b[24~",
        _ => return None,
    })
}

pub(super) fn parse_number(bytes: &[u8]) -> Option<usize> {
    std::str::from_utf8(bytes).ok()?.parse().ok()
}
