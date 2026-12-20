//! Color table used to resolve SGR colors. Applications can change it with OSC 4/10/11/12.

use crate::cell::{Color, ColorKind};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Palette {
    pub colors: [[u8; 3]; 256],
    pub foreground: [u8; 3],
    pub background: [u8; 3],
    pub cursor: [u8; 3],
}

impl Default for Palette {
    fn default() -> Self {
        const ANSI: [[u8; 3]; 16] = [
            [0, 0, 0],
            [205, 0, 0],
            [0, 205, 0],
            [205, 205, 0],
            [0, 0, 238],
            [205, 0, 205],
            [0, 205, 205],
            [229, 229, 229],
            [127, 127, 127],
            [255, 0, 0],
            [0, 255, 0],
            [255, 255, 0],
            [92, 92, 255],
            [255, 0, 255],
            [0, 255, 255],
            [255, 255, 255],
        ];
        Self::from_ansi([229, 229, 229], [0, 0, 0], [229, 229, 229], ANSI)
    }
}

impl Palette {
    /// Builds the xterm 256 color table from the 16 ANSI colors.
    pub fn from_ansi(foreground: [u8; 3], background: [u8; 3], cursor: [u8; 3], ansi: [[u8; 3]; 16]) -> Self {
        let mut colors = [[0u8; 3]; 256];
        colors[..16].copy_from_slice(&ansi);
        const STEPS: [u8; 6] = [0, 95, 135, 175, 215, 255];
        for i in 0..216 {
            colors[16 + i] = [STEPS[i / 36], STEPS[(i / 6) % 6], STEPS[i % 6]];
        }
        for i in 0..24 {
            let v = 8 + 10 * i as u8;
            colors[232 + i] = [v, v, v];
        }
        Self { colors, foreground, background, cursor }
    }

    #[inline]
    pub fn resolve(&self, color: Color, default: [u8; 3]) -> [u8; 3] {
        match color.kind() {
            ColorKind::Default => default,
            ColorKind::Indexed(i) => self.colors[usize::from(i)],
            ColorKind::Rgb(r, g, b) => [r, g, b],
        }
    }
}

/// Parses X11 color specs: `rgb:r/g/b` (1 to 4 hex digits per channel),
/// `#rgb`/`#rrggbb`/`#rrrgggbbb`/`#rrrrggggbbbb`, `rgbi:r/g/b`, `cmy:c/m/y`,
/// `cmyk:c/m/y/k`, and standard X11 named colors (including `gray0`..`gray100`).
pub fn parse_color_spec(spec: &[u8]) -> Option<[u8; 3]> {
    let spec = std::str::from_utf8(spec).ok()?.trim();
    if let Some(rest) = spec.strip_prefix("rgb:").or_else(|| spec.strip_prefix("RGB:")) {
        let mut channels = rest.split('/');
        let mut out = [0u8; 3];
        for slot in &mut out {
            let part = channels.next()?;
            if part.is_empty() || part.len() > 4 {
                return None;
            }
            let value = u32::from_str_radix(part, 16).ok()?;
            let max = (1u32 << (4 * part.len())) - 1;
            *slot = (value * 255 / max) as u8;
        }
        return channels.next().is_none().then_some(out);
    }
    if let Some(rest) = spec.strip_prefix("rgbi:") {
        let mut channels = rest.split('/');
        let r = parse_unit_float(channels.next()?)?;
        let g = parse_unit_float(channels.next()?)?;
        let b = parse_unit_float(channels.next()?)?;
        return channels.next().is_none().then_some([
            (r * 255.0).round() as u8,
            (g * 255.0).round() as u8,
            (b * 255.0).round() as u8,
        ]);
    }
    if let Some(rest) = spec.strip_prefix("cmy:") {
        let mut channels = rest.split('/');
        let c = parse_unit_float(channels.next()?)?;
        let m = parse_unit_float(channels.next()?)?;
        let y = parse_unit_float(channels.next()?)?;
        return channels.next().is_none().then_some([
            ((1.0 - c) * 255.0).round() as u8,
            ((1.0 - m) * 255.0).round() as u8,
            ((1.0 - y) * 255.0).round() as u8,
        ]);
    }
    if let Some(rest) = spec.strip_prefix("cmyk:") {
        let mut channels = rest.split('/');
        let c = parse_unit_float(channels.next()?)?;
        let m = parse_unit_float(channels.next()?)?;
        let y = parse_unit_float(channels.next()?)?;
        let k = parse_unit_float(channels.next()?)?;
        return channels.next().is_none().then_some([
            ((1.0 - c) * (1.0 - k) * 255.0).round() as u8,
            ((1.0 - m) * (1.0 - k) * 255.0).round() as u8,
            ((1.0 - y) * (1.0 - k) * 255.0).round() as u8,
        ]);
    }
    if let Some(hex) = spec.strip_prefix('#') {
        return parse_hex_color(hex.as_bytes());
    }
    parse_x11_name(spec)
}

/// Parses `#rgb`, `#rrggbb`, `#rrrgggbbb`, `#rrrrggggbbbb` (without leading `#`).
/// Operates directly on raw bytes so non-ASCII input can never panic on UTF-8 char boundaries.
fn parse_hex_color(hex: &[u8]) -> Option<[u8; 3]> {
    if hex.is_empty() || !hex.len().is_multiple_of(3) || hex.len() > 12 {
        return None;
    }
    let digits = hex.len() / 3;
    let mut out = [0u8; 3];
    for (i, slot) in out.iter_mut().enumerate() {
        let mut value = 0u32;
        for &b in &hex[i * digits..(i + 1) * digits] {
            let nibble = match b {
                b'0'..=b'9' => u32::from(b - b'0'),
                b'a'..=b'f' => u32::from(b - b'a' + 10),
                b'A'..=b'F' => u32::from(b - b'A' + 10),
                _ => return None,
            };
            value = (value << 4) | nibble;
        }
        *slot = if digits == 1 { (value * 17) as u8 } else { (value >> (4 * digits - 8)) as u8 };
    }
    Some(out)
}

fn parse_unit_float(s: &str) -> Option<f32> {
    let v: f32 = s.parse().ok()?;
    (v.is_finite() && (0.0..=1.0).contains(&v)).then_some(v)
}

fn parse_x11_name(spec: &str) -> Option<[u8; 3]> {
    if spec.is_empty() || spec.len() > 32 {
        return None;
    }
    let mut normalized = [0u8; 32];
    let mut len = 0;
    for b in spec.bytes() {
        if b.is_ascii_whitespace() || b == b'_' || b == b'-' {
            continue;
        }
        if !b.is_ascii_alphanumeric() {
            return None;
        }
        normalized[len] = b.to_ascii_lowercase();
        len += 1;
    }
    let name = std::str::from_utf8(&normalized[..len]).ok()?;
    if let Some(rest) = name.strip_prefix("gray").or_else(|| name.strip_prefix("grey"))
        && !rest.is_empty()
        && let Ok(pct) = rest.parse::<u32>()
        && pct <= 100
    {
        let v = ((pct * 255 + 50) / 100) as u8;
        return Some([v, v, v]);
    }
    X11_COLORS.binary_search_by_key(&name, |&(n, _)| n).ok().map(|idx| X11_COLORS[idx].1)
}

/// Sorted lowercase X11 / CSS named colors.
const X11_COLORS: &[(&str, [u8; 3])] = &[
    ("aliceblue", [240, 248, 255]),
    ("antiquewhite", [250, 235, 215]),
    ("aqua", [0, 255, 255]),
    ("aquamarine", [127, 255, 212]),
    ("azure", [240, 255, 255]),
    ("beige", [245, 245, 220]),
    ("bisque", [255, 228, 196]),
    ("black", [0, 0, 0]),
    ("blanchedalmond", [255, 235, 205]),
    ("blue", [0, 0, 255]),
    ("blueviolet", [138, 43, 226]),
    ("brown", [165, 42, 42]),
    ("burlywood", [222, 184, 135]),
    ("cadetblue", [95, 158, 160]),
    ("chartreuse", [127, 255, 0]),
    ("chocolate", [210, 105, 30]),
    ("coral", [255, 127, 80]),
    ("cornflowerblue", [100, 149, 237]),
    ("cornsilk", [255, 248, 220]),
    ("crimson", [220, 20, 60]),
    ("cyan", [0, 255, 255]),
    ("darkblue", [0, 0, 139]),
    ("darkcyan", [0, 139, 139]),
    ("darkgoldenrod", [184, 134, 11]),
    ("darkgray", [169, 169, 169]),
    ("darkgreen", [0, 100, 0]),
    ("darkgrey", [169, 169, 169]),
    ("darkkhaki", [189, 183, 107]),
    ("darkmagenta", [139, 0, 139]),
    ("darkolivegreen", [85, 107, 47]),
    ("darkorange", [255, 140, 0]),
    ("darkorchid", [153, 50, 204]),
    ("darkred", [139, 0, 0]),
    ("darksalmon", [233, 150, 122]),
    ("darkseagreen", [143, 188, 143]),
    ("darkslateblue", [72, 61, 139]),
    ("darkslategray", [47, 79, 79]),
    ("darkslategrey", [47, 79, 79]),
    ("darkturquoise", [0, 206, 209]),
    ("darkviolet", [148, 0, 211]),
    ("deeppink", [255, 20, 147]),
    ("deepskyblue", [0, 191, 255]),
    ("dimgray", [105, 105, 105]),
    ("dimgrey", [105, 105, 105]),
    ("dodgerblue", [30, 144, 255]),
    ("firebrick", [178, 34, 34]),
    ("floralwhite", [255, 250, 240]),
    ("forestgreen", [34, 139, 34]),
    ("fuchsia", [255, 0, 255]),
    ("gainsboro", [220, 220, 220]),
    ("ghostwhite", [248, 248, 255]),
    ("gold", [255, 215, 0]),
    ("goldenrod", [218, 165, 32]),
    ("gray", [190, 190, 190]),
    ("green", [0, 255, 0]),
    ("greenyellow", [173, 255, 47]),
    ("grey", [190, 190, 190]),
    ("honeydew", [240, 255, 240]),
    ("hotpink", [255, 105, 180]),
    ("indianred", [205, 92, 92]),
    ("indigo", [75, 0, 130]),
    ("ivory", [255, 255, 240]),
    ("khaki", [240, 230, 140]),
    ("lavender", [230, 230, 250]),
    ("lavenderblush", [255, 240, 245]),
    ("lawngreen", [124, 252, 0]),
    ("lemonchiffon", [255, 250, 205]),
    ("lightblue", [173, 216, 230]),
    ("lightcoral", [240, 128, 128]),
    ("lightcyan", [224, 255, 255]),
    ("lightgoldenrodyellow", [250, 250, 210]),
    ("lightgray", [211, 211, 211]),
    ("lightgreen", [144, 238, 144]),
    ("lightgrey", [211, 211, 211]),
    ("lightpink", [255, 182, 193]),
    ("lightsalmon", [255, 160, 122]),
    ("lightseagreen", [32, 178, 170]),
    ("lightskyblue", [135, 206, 250]),
    ("lightslategray", [119, 136, 153]),
    ("lightslategrey", [119, 136, 153]),
    ("lightsteelblue", [176, 196, 222]),
    ("lightyellow", [255, 255, 224]),
    ("lime", [0, 255, 0]),
    ("limegreen", [50, 205, 50]),
    ("linen", [250, 240, 230]),
    ("magenta", [255, 0, 255]),
    ("maroon", [176, 48, 96]),
    ("mediumaquamarine", [102, 205, 170]),
    ("mediumblue", [0, 0, 205]),
    ("mediumorchid", [186, 85, 211]),
    ("mediumpurple", [147, 112, 219]),
    ("mediumseagreen", [60, 179, 113]),
    ("mediumslateblue", [123, 104, 238]),
    ("mediumspringgreen", [0, 250, 154]),
    ("mediumturquoise", [72, 209, 204]),
    ("mediumvioletred", [199, 21, 133]),
    ("midnightblue", [25, 25, 112]),
    ("mintcream", [245, 255, 250]),
    ("mistyrose", [255, 228, 225]),
    ("moccasin", [255, 228, 181]),
    ("navajowhite", [255, 222, 173]),
    ("navy", [0, 0, 128]),
    ("oldlace", [253, 245, 230]),
    ("olive", [128, 128, 0]),
    ("olivedrab", [107, 142, 35]),
    ("orange", [255, 165, 0]),
    ("orangered", [255, 69, 0]),
    ("orchid", [218, 112, 214]),
    ("palegoldenrod", [238, 232, 170]),
    ("palegreen", [152, 251, 152]),
    ("paleturquoise", [175, 238, 238]),
    ("palevioletred", [219, 112, 147]),
    ("papayawhip", [255, 239, 213]),
    ("peachpuff", [255, 218, 185]),
    ("peru", [205, 133, 63]),
    ("pink", [255, 192, 203]),
    ("plum", [221, 160, 221]),
    ("powderblue", [176, 224, 230]),
    ("purple", [160, 32, 240]),
    ("rebeccapurple", [102, 51, 153]),
    ("red", [255, 0, 0]),
    ("rosybrown", [188, 143, 143]),
    ("royalblue", [65, 105, 225]),
    ("saddlebrown", [139, 69, 19]),
    ("salmon", [250, 128, 114]),
    ("sandybrown", [244, 164, 96]),
    ("seagreen", [46, 139, 87]),
    ("seashell", [255, 245, 238]),
    ("sienna", [160, 82, 45]),
    ("silver", [192, 192, 192]),
    ("skyblue", [135, 206, 235]),
    ("slateblue", [106, 90, 205]),
    ("slategray", [112, 128, 144]),
    ("slategrey", [112, 128, 144]),
    ("snow", [255, 250, 250]),
    ("springgreen", [0, 255, 127]),
    ("steelblue", [70, 130, 180]),
    ("tan", [210, 180, 140]),
    ("teal", [0, 128, 128]),
    ("thistle", [216, 191, 216]),
    ("tomato", [255, 99, 71]),
    ("turquoise", [64, 224, 208]),
    ("violet", [238, 130, 238]),
    ("wheat", [245, 222, 179]),
    ("white", [255, 255, 255]),
    ("whitesmoke", [245, 245, 245]),
    ("yellow", [255, 255, 0]),
    ("yellowgreen", [154, 205, 50]),
];

/// Formats a color as an X11 `rgb:rrrr/gggg/bbbb` spec.
pub fn format_color_spec(color: [u8; 3]) -> String {
    let [r, g, b] = color.map(|c| u16::from(c) * 257);
    format!("rgb:{r:04x}/{g:04x}/{b:04x}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_color_specs() {
        assert_eq!(parse_color_spec(b"rgb:ff/80/00"), Some([255, 128, 0]));
        assert_eq!(parse_color_spec(b"rgb:ffff/0000/8080"), Some([255, 0, 128]));
        assert_eq!(parse_color_spec(b"rgb:f/0/8"), Some([255, 0, 136]));
        assert_eq!(parse_color_spec(b"#ff8000"), Some([255, 128, 0]));
        assert_eq!(parse_color_spec(b"#f80"), Some([255, 136, 0]));
        assert_eq!(parse_color_spec(b"red"), Some([255, 0, 0]));
        assert_eq!(parse_color_spec(b"Dark Slate Gray"), Some([47, 79, 79]));
        assert_eq!(parse_color_spec(b"gray50"), Some([128, 128, 128]));
        assert_eq!(parse_color_spec(b"cmy:0/1/1"), Some([255, 0, 0]));
        assert_eq!(parse_color_spec(b"cmyk:0/1/1/0.5"), Some([128, 0, 0]));
        assert_eq!(parse_color_spec(b"notacolor"), None);
        // Non-ASCII UTF-8 after `#` with byte length divisible by 3 must not panic on char boundary slice.
        assert_eq!(parse_color_spec("#éa".as_bytes()), None);
        assert_eq!(format_color_spec([255, 0, 128]), "rgb:ffff/0000/8080");
        assert!(X11_COLORS.windows(2).all(|w| w[0].0 < w[1].0));
    }
}

#[cfg(kani)]
mod kani_proofs {
    use super::*;

    /// Proves `parse_hex_color` never panics or overflows on ANY arbitrary 0..=12 byte input.
    #[kani::proof]
    #[kani::unwind(16)]
    fn parse_hex_color_never_panics() {
        let buf: [u8; 12] = kani::any();
        let len: usize = kani::any();
        kani::assume(len <= 12);
        let _ = parse_hex_color(&buf[..len]);
    }
}
