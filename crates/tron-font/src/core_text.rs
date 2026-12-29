//! System font discovery, fallback, and Core Graphics glyph rasterization on macOS.
//!
//! Resolving configured families on demand through Core Text avoids scanning
//! and parsing hundreds of unused system font files at startup. Rasterizing
//! glyphs via `CTFontDrawGlyphs` into reused `CGBitmapContext` buffers provides
//! native macOS font smoothing and `sbix` color emoji rendering.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::ptr::{self, NonNull};

use objc2_core_foundation::{
    CFArray, CFData, CFDictionary, CFNumber, CFRange, CFRetained, CFString, CFType, CFURL, CGAffineTransform, CGPoint,
    CGRect,
};
use objc2_core_graphics::{
    CGBitmapContextCreate, CGColorSpace, CGContext, CGImageAlphaInfo, CGImageByteOrderInfo, CGTextDrawingMode,
    kCGColorSpaceSRGB,
};
use objc2_core_text::{
    CTFont, CTFontCollection, CTFontDescriptor, CTFontManagerCreateFontDescriptorsFromData,
    CTFontManagerCreateFontDescriptorsFromURL, CTFontOrientation, CTFontSymbolicTraits, kCTFontFamilyNameAttribute,
    kCTFontSymbolicTrait, kCTFontTraitsAttribute, kCTFontURLAttribute, kCTFontVariationAttribute,
};

use crate::{GlyphFormat, RasterizedGlyph};

/// Initial backing dimension (pixels) for the reused Core Graphics scratch contexts.
const INITIAL_CONTEXT_DIM: usize = 128;

/// A font Core Text draws a character with.
pub(crate) struct SystemFont {
    pub family: String,
    /// The font file, when the font lives in one.
    pub path: Option<PathBuf>,
}

/// Resolves a font family name (exact, case-insensitive, or PostScript name)
/// to its canonical family name and the font files belonging to it.
pub(crate) fn resolve_family(name: &str) -> Option<(String, Vec<PathBuf>)> {
    let paths = descriptor_paths_for_family(name);
    if !paths.is_empty() {
        return Some((name.to_owned(), paths));
    }
    // Fall back to `CTFont::with_name` for PostScript names or case variants,
    // accepting it only when Core Text actually matched what was asked for.
    let cf_name = CFString::from_str(name);
    // SAFETY: a null matrix means the identity transform.
    let font = unsafe { CTFont::with_name(&cf_name, 12.0, ptr::null()) };
    // SAFETY: `font` is a valid Core Text font.
    let (family, post_script) = unsafe { (font.family_name().to_string(), font.post_script_name().to_string()) };
    if !family.eq_ignore_ascii_case(name) && !post_script.eq_ignore_ascii_case(name) {
        return None;
    }
    let mut paths = descriptor_paths_for_family(&family);
    if paths.is_empty() {
        // SAFETY: `font` is valid and `kCTFontURLAttribute` is a Core Text constant.
        if let Some(path) = unsafe { font.attribute(kCTFontURLAttribute) }
            .and_then(|url| url.downcast::<CFURL>().ok())
            .and_then(|url| url.to_file_path())
        {
            paths.push(path);
        }
    }
    (!paths.is_empty()).then_some((family, paths))
}

fn descriptor_paths_for_family(family: &str) -> Vec<PathBuf> {
    let cf_family = CFString::from_str(family);
    // SAFETY: `kCTFontFamilyNameAttribute` is a Core Text constant.
    let attrs =
        CFDictionary::<CFString, CFString>::from_slices(&[unsafe { kCTFontFamilyNameAttribute }], &[&*cf_family]);
    // SAFETY: `attrs` maps a Core Text attribute key to a `CFString`.
    let desc = unsafe { CTFontDescriptor::with_attributes(attrs.as_opaque()) };
    // SAFETY: `desc` is a valid descriptor; `None` matches all attributes on it.
    let Some(matches) = (unsafe { desc.matching_font_descriptors(None) }) else {
        return Vec::new();
    };
    // SAFETY: `CTFontDescriptorCreateMatchingFontDescriptors` returns an array of `CTFontDescriptor`.
    let descriptors: CFRetained<CFArray<CTFontDescriptor>> = unsafe { CFRetained::cast_unchecked(matches) };
    let mut seen = HashSet::new();
    let mut paths = Vec::new();
    for descriptor in descriptors.iter() {
        // SAFETY: `descriptor` is valid and `kCTFontURLAttribute` is a Core Text constant.
        let Some(path) = unsafe { descriptor.attribute(kCTFontURLAttribute) }
            .and_then(|url| url.downcast::<CFURL>().ok())
            .and_then(|url| url.to_file_path())
        else {
            continue;
        };
        if seen.insert(path.clone()) {
            paths.push(path);
        }
    }
    paths
}

/// Installed monospace families queried from Core Text descriptor metadata,
/// without reading font files from disk.
pub(crate) fn monospace_families() -> Vec<String> {
    // SAFETY: `None` requests the default available font collection.
    let collection = unsafe { CTFontCollection::from_available_fonts(None) };
    // SAFETY: `collection` is valid.
    let Some(matches) = (unsafe { collection.matching_font_descriptors() }) else {
        return Vec::new();
    };
    // SAFETY: `CTFontCollectionCreateMatchingFontDescriptors` returns an array of `CTFontDescriptor`.
    let descriptors: CFRetained<CFArray<CTFontDescriptor>> = unsafe { CFRetained::cast_unchecked(matches) };
    let mut seen = HashSet::new();
    let mut families = Vec::new();
    for descriptor in descriptors.iter() {
        if !is_monospace_descriptor(&descriptor) {
            continue;
        }
        // SAFETY: `descriptor` is valid and `kCTFontFamilyNameAttribute` is a Core Text constant.
        let Some(family) = unsafe { descriptor.attribute(kCTFontFamilyNameAttribute) }
            .and_then(|value| value.downcast::<CFString>().ok())
            .map(|name| name.to_string())
        else {
            continue;
        };
        // Names starting with a dot are private system fonts.
        if !family.starts_with('.') && seen.insert(family.clone()) {
            families.push(family);
        }
    }
    families
}

fn is_monospace_descriptor(descriptor: &CTFontDescriptor) -> bool {
    // SAFETY: `descriptor` is valid and `kCTFontTraitsAttribute` is a Core Text constant.
    let Some(traits) =
        unsafe { descriptor.attribute(kCTFontTraitsAttribute) }.and_then(|value| value.downcast::<CFDictionary>().ok())
    else {
        return false;
    };
    // SAFETY: Core Text's traits dictionary maps `CFString` keys to `CFType` values.
    let traits: CFRetained<CFDictionary<CFString, CFType>> = unsafe { CFRetained::cast_unchecked(traits) };
    // SAFETY: `kCTFontSymbolicTrait` is a Core Text constant.
    let Some(symbolic) = traits.get(unsafe { kCTFontSymbolicTrait }).and_then(|v| v.downcast::<CFNumber>().ok()) else {
        return false;
    };
    let Some(bits) = symbolic.as_i64() else {
        return false;
    };
    (bits as u32) & CTFontSymbolicTraits::TraitMonoSpace.0 != 0
}

/// Per-face Core Text handle cached lazily for Core Graphics glyph rasterization.
#[derive(Default)]
pub(crate) struct CoreTextFace {
    /// Cached `CTFontDescriptor` for `(blob, index, variations)`. `Some(None)` marks failure.
    descriptor: Option<Option<CFRetained<CTFontDescriptor>>>,
    /// Cached `CTFont` and color-glyph trait for the most recent `(size_px, scale_x, scale_y, skew)`.
    font: Option<([u32; 4], CFRetained<CTFont>, bool)>,
}

impl CoreTextFace {
    #[allow(clippy::too_many_arguments)]
    fn font(
        &mut self,
        path: Option<&Path>,
        data: &[u8],
        index: u32,
        variations: &[([u8; 4], f32)],
        size_px: f32,
        scale_x: f32,
        scale_y: f32,
        skew: Option<f32>,
    ) -> Option<(&CTFont, bool)> {
        let descriptor = self.descriptor.get_or_insert_with(|| descriptor_for_face(path, data, index, variations));
        let descriptor = descriptor.as_ref()?;
        let key = [size_px.to_bits(), scale_x.to_bits(), scale_y.to_bits(), skew.unwrap_or(0.0).to_bits()];
        let reuse = self.font.as_ref().is_some_and(|(cached, _, _)| *cached == key);
        if !reuse {
            let stretch = f64::from(scale_x / scale_y);
            let shear = skew.map_or(0.0, |deg| f64::from(deg).to_radians().tan());
            let has_matrix = (stretch - 1.0).abs() > 1e-6 || shear.abs() > 1e-6;
            let matrix = CGAffineTransform { a: stretch, b: 0.0, c: shear * stretch, d: 1.0, tx: 0.0, ty: 0.0 };
            let matrix_ptr = if has_matrix { ptr::from_ref(&matrix) } else { ptr::null() };
            // SAFETY: `descriptor` is valid and `matrix_ptr` is null or points to `matrix`.
            let ct_font = unsafe { CTFont::with_font_descriptor(descriptor, f64::from(size_px * scale_y), matrix_ptr) };
            // SAFETY: `ct_font` is a valid Core Text font.
            let is_color = unsafe { ct_font.symbolic_traits() }.contains(CTFontSymbolicTraits::TraitColorGlyphs);
            self.font = Some((key, ct_font, is_color));
        }
        self.font.as_ref().map(|(_, font, is_color)| (font.as_ref(), *is_color))
    }
}

fn descriptor_for_face(
    path: Option<&Path>,
    data: &[u8],
    index: u32,
    variations: &[([u8; 4], f32)],
) -> Option<CFRetained<CTFontDescriptor>> {
    // Prefer `CTFontManagerCreateFontDescriptorsFromURL` so macOS shares the
    // read-only system font mapping instead of copying multi-MB `.ttc` files
    // (e.g. 183 MB Apple Color Emoji) into dirty `CFData` heap buffers.
    let from_url = path.and_then(CFURL::from_file_path).and_then(|url| {
        // SAFETY: `url` is a valid file `CFURL`.
        let raw = unsafe { CTFontManagerCreateFontDescriptorsFromURL(&url) }?;
        // SAFETY: `CTFontManagerCreateFontDescriptorsFromURL` returns an array of `CTFontDescriptor`.
        let descriptors: CFRetained<CFArray<CTFontDescriptor>> = unsafe { CFRetained::cast_unchecked(raw) };
        descriptors.get(index as usize)
    });
    let desc = from_url.or_else(|| {
        let cf_data = CFData::from_bytes(data);
        // SAFETY: `cf_data` is a valid `CFData`.
        let raw = unsafe { CTFontManagerCreateFontDescriptorsFromData(&cf_data) };
        // SAFETY: `CTFontManagerCreateFontDescriptorsFromData` returns an array of `CTFontDescriptor`.
        let descriptors: CFRetained<CFArray<CTFontDescriptor>> = unsafe { CFRetained::cast_unchecked(raw) };
        descriptors.get(index as usize)
    })?;
    if variations.is_empty() {
        return Some(desc);
    }
    let keys: Vec<CFRetained<CFNumber>> =
        variations.iter().map(|(tag, _)| CFNumber::new_i32(u32::from_be_bytes(*tag) as i32)).collect();
    let vals: Vec<CFRetained<CFNumber>> =
        variations.iter().map(|(_, value)| CFNumber::new_f64(f64::from(*value))).collect();
    let key_refs: Vec<&CFNumber> = keys.iter().map(AsRef::as_ref).collect();
    let val_refs: Vec<&CFNumber> = vals.iter().map(AsRef::as_ref).collect();
    let var_dict = CFDictionary::<CFNumber, CFNumber>::from_slices(&key_refs, &val_refs);
    // SAFETY: `kCTFontVariationAttribute` is a Core Text constant.
    let attrs = CFDictionary::<CFString, CFDictionary>::from_slices(
        &[unsafe { kCTFontVariationAttribute }],
        &[var_dict.as_opaque()],
    );
    // SAFETY: `desc` and `attrs` are valid Core Text / Core Foundation objects.
    Some(unsafe { desc.copy_with_attributes(attrs.as_opaque()) })
}

struct ScratchContext {
    width: usize,
    height: usize,
    bpp: usize,
    /// Dropped before `buffer` is ever reallocated or dropped.
    context: Option<CFRetained<CGContext>>,
    buffer: Vec<u8>,
}

impl ScratchContext {
    fn new(bpp: usize) -> Self {
        Self { width: 0, height: 0, bpp, context: None, buffer: Vec::new() }
    }

    fn ensure(
        &mut self,
        min_w: usize,
        min_h: usize,
        color_space: &CGColorSpace,
        bitmap_info: u32,
    ) -> Option<(&CGContext, usize)> {
        if self.context.is_none() || self.width < min_w || self.height < min_h {
            // Release the old context BEFORE reallocating its backing buffer.
            self.context = None;
            let width = min_w.max(INITIAL_CONTEXT_DIM).next_power_of_two();
            let height = min_h.max(INITIAL_CONTEXT_DIM).next_power_of_two();
            self.buffer.resize(width * height * self.bpp, 0);
            // SAFETY: `self.buffer` stays pinned at this capacity for the lifetime of `context`
            // because `self.context` is always set to `None` before any resize or in `Drop`.
            let ctx = unsafe {
                CGBitmapContextCreate(
                    self.buffer.as_mut_ptr().cast(),
                    width,
                    height,
                    8,
                    width * self.bpp,
                    Some(color_space),
                    bitmap_info,
                )
            }?;
            CGContext::set_allows_antialiasing(Some(&ctx), true);
            CGContext::set_should_antialias(Some(&ctx), true);
            // Disable Core Graphics' automatic font-smoothing dilation so `Fill`
            // and `FillStroke` (used for `font.thicken` / synthetic bold) stay
            // strictly monotonic with no weight drop when thickening starts.
            CGContext::set_allows_font_smoothing(Some(&ctx), false);
            CGContext::set_should_smooth_fonts(Some(&ctx), false);
            CGContext::set_allows_font_subpixel_positioning(Some(&ctx), true);
            CGContext::set_should_subpixel_position_fonts(Some(&ctx), true);
            CGContext::set_allows_font_subpixel_quantization(Some(&ctx), false);
            CGContext::set_should_subpixel_quantize_fonts(Some(&ctx), false);
            if self.bpp == 1 {
                CGContext::set_gray_fill_color(Some(&ctx), 1.0, 1.0);
                CGContext::set_gray_stroke_color(Some(&ctx), 1.0, 1.0);
            }
            self.width = width;
            self.height = height;
            self.context = Some(ctx);
        }
        // Clear only the top `min_h` rows that the next glyph will draw into.
        let clear_bytes = min_h * self.width * self.bpp;
        self.buffer[..clear_bytes].fill(0);
        Some((self.context.as_deref()?, self.height))
    }
}

impl Drop for ScratchContext {
    fn drop(&mut self) {
        // Guarantee the CGContext releases its pointer to `self.buffer` before `self.buffer` drops.
        self.context = None;
    }
}

/// Reused Core Graphics contexts for rasterizing monochrome masks and color emoji.
pub(crate) struct CgRasterizer {
    gray_space: CFRetained<CGColorSpace>,
    rgb_space: CFRetained<CGColorSpace>,
    mask: ScratchContext,
    color: ScratchContext,
}

impl CgRasterizer {
    pub(crate) fn new() -> Self {
        let gray_space = CGColorSpace::new_device_gray().expect("Core Graphics gray color space");
        // SAFETY: `kCGColorSpaceSRGB` is a Core Graphics constant.
        let rgb_space = CGColorSpace::with_name(Some(unsafe { kCGColorSpaceSRGB }))
            .or_else(CGColorSpace::new_device_rgb)
            .expect("Core Graphics RGB color space");
        Self { gray_space, rgb_space, mask: ScratchContext::new(1), color: ScratchContext::new(4) }
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn rasterize(
        &mut self,
        ct_face: &mut CoreTextFace,
        path: Option<&Path>,
        data: &[u8],
        index: u32,
        variations: &[([u8; 4], f32)],
        glyph_id: u16,
        size_px: f32,
        scale_x: f32,
        scale_y: f32,
        skew: Option<f32>,
        embolden: bool,
        thicken: f32,
    ) -> Option<RasterizedGlyph> {
        let (font, is_color) = ct_face.font(path, data, index, variations, size_px, scale_x, scale_y, skew)?;
        let mut glyph = glyph_id;
        let mut bounds = CGRect::ZERO;
        // SAFETY: `glyph` and `bounds` each point to 1 valid element.
        unsafe {
            font.bounding_rects_for_glyphs(
                CTFontOrientation::Default,
                NonNull::from(&mut glyph),
                ptr::from_mut(&mut bounds),
                1,
            );
        }
        if bounds.size.width <= 0.0 || bounds.size.height <= 0.0 {
            return None;
        }
        let factor = if is_color { 0.0 } else { (if embolden { 1.0 } else { 0.0 }) + thicken };
        let stroke_width = if factor > 0.0 { f64::from(factor * (size_px * scale_y) / 24.0) } else { 0.0 };
        let pad = (stroke_width * 0.5).ceil() as i32 + 2;
        let min_x = bounds.origin.x.floor() as i32 - pad;
        let min_y = bounds.origin.y.floor() as i32 - pad;
        let max_x = (bounds.origin.x + bounds.size.width).ceil() as i32 + pad;
        let max_y = (bounds.origin.y + bounds.size.height).ceil() as i32 + pad;
        let w = usize::try_from(max_x - min_x).ok()?;
        let h = usize::try_from(max_y - min_y).ok()?;
        if w == 0 || h == 0 {
            return None;
        }

        if is_color {
            let bitmap_info = CGImageAlphaInfo::PremultipliedLast.0 | CGImageByteOrderInfo::Order32Big.0;
            let (ctx, cap_h) = self.color.ensure(w, h, &self.rgb_space, bitmap_info)?;
            CGContext::set_text_drawing_mode(Some(ctx), CGTextDrawingMode::Fill);
            let mut pos = CGPoint::new(-f64::from(min_x), (cap_h - h) as f64 - f64::from(min_y));
            // SAFETY: `glyph` and `pos` each point to 1 element and `ctx` is a valid bitmap context.
            unsafe { font.draw_glyphs(NonNull::from(&mut glyph), NonNull::from(&mut pos), 1, ctx) };
            extract_color_bitmap(&self.color.buffer, self.color.width, w, h, min_x, max_y)
        } else {
            let (ctx, cap_h) = self.mask.ensure(w, h, &self.gray_space, CGImageAlphaInfo::None.0)?;
            if stroke_width > 0.0 {
                CGContext::set_line_width(Some(ctx), stroke_width);
                CGContext::set_text_drawing_mode(Some(ctx), CGTextDrawingMode::FillStroke);
            } else {
                CGContext::set_text_drawing_mode(Some(ctx), CGTextDrawingMode::Fill);
            }
            let mut pos = CGPoint::new(-f64::from(min_x), (cap_h - h) as f64 - f64::from(min_y));
            // SAFETY: `glyph` and `pos` each point to 1 element and `ctx` is a valid bitmap context.
            unsafe { font.draw_glyphs(NonNull::from(&mut glyph), NonNull::from(&mut pos), 1, ctx) };
            extract_mask_bitmap(&self.mask.buffer, self.mask.width, w, h, min_x, max_y)
        }
    }
}

/// Crops empty margin rows/columns out of the rendered grayscale glyph so the
/// texture atlas packs glyphs tightly.
fn extract_mask_bitmap(
    buf: &[u8],
    stride: usize,
    w: usize,
    h: usize,
    min_x: i32,
    max_y: i32,
) -> Option<RasterizedGlyph> {
    let (mut x0, mut y0, mut x1, mut y1) = (w, h, 0usize, 0usize);
    for y in 0..h {
        let row = &buf[y * stride..y * stride + w];
        for (x, &alpha) in row.iter().enumerate() {
            if alpha != 0 {
                x0 = x0.min(x);
                y0 = y0.min(y);
                x1 = x1.max(x + 1);
                y1 = y1.max(y + 1);
            }
        }
    }
    if x0 >= x1 || y0 >= y1 {
        return None;
    }
    let out_w = x1 - x0;
    let out_h = y1 - y0;
    let mut data = Vec::with_capacity(out_w * out_h);
    for y in y0..y1 {
        let row = y * stride;
        data.extend_from_slice(&buf[row + x0..row + x1]);
    }
    Some(RasterizedGlyph {
        format: GlyphFormat::Mask,
        width: out_w as u32,
        height: out_h as u32,
        left: min_x + x0 as i32,
        top: max_y - y0 as i32,
        data,
    })
}

/// Crops empty margin rows/columns and un-premultiplies RGBA so color glyphs
/// match [`GlyphFormat::Color`] (straight alpha).
fn extract_color_bitmap(
    buf: &[u8],
    stride_px: usize,
    w: usize,
    h: usize,
    min_x: i32,
    max_y: i32,
) -> Option<RasterizedGlyph> {
    let (mut x0, mut y0, mut x1, mut y1) = (w, h, 0usize, 0usize);
    for y in 0..h {
        let row = &buf[y * stride_px * 4..(y * stride_px + w) * 4];
        for (x, px) in row.as_chunks::<4>().0.iter().enumerate() {
            if px[3] != 0 {
                x0 = x0.min(x);
                y0 = y0.min(y);
                x1 = x1.max(x + 1);
                y1 = y1.max(y + 1);
            }
        }
    }
    if x0 >= x1 || y0 >= y1 {
        return None;
    }
    let out_w = x1 - x0;
    let out_h = y1 - y0;
    let mut data = Vec::with_capacity(out_w * out_h * 4);
    for y in y0..y1 {
        let start = (y * stride_px + x0) * 4;
        let end = (y * stride_px + x1) * 4;
        for px in buf[start..end].as_chunks::<4>().0 {
            let a = u16::from(px[3]);
            if a == 0 {
                data.extend_from_slice(&[0, 0, 0, 0]);
            } else if a == 255 {
                data.extend_from_slice(px);
            } else {
                let unpremul = |c: u8| (((u16::from(c) * 255 + a / 2) / a).min(255)) as u8;
                data.extend_from_slice(&[unpremul(px[0]), unpremul(px[1]), unpremul(px[2]), px[3]]);
            }
        }
    }
    Some(RasterizedGlyph {
        format: GlyphFormat::Color,
        width: out_w as u32,
        height: out_h as u32,
        left: min_x + x0 as i32,
        top: max_y - y0 as i32,
        data,
    })
}

/// Cached base `CTFont` handle so fallback lookups do not recreate it for every
/// missing character.
#[derive(Default)]
pub(crate) struct FallbackCache {
    base: Option<(String, CFRetained<CTFont>, String)>,
}

impl FallbackCache {
    /// The font Core Text would draw `ch` with when `base` lacks it. `None` when
    /// nothing better than `base` or the LastResort font covers it: LastResort
    /// glyphs are boxes too.
    pub(crate) fn font_for(&mut self, base: &str, ch: char) -> Option<SystemFont> {
        let (_, base_font, base_family) = match &self.base {
            Some((name, _, _)) if name == base => self.base.as_ref().expect("matched Some"),
            _ => {
                let name = CFString::from_str(base);
                // SAFETY: a null matrix means the identity transform.
                let font = unsafe { CTFont::with_name(&name, 12.0, ptr::null()) };
                // SAFETY: `font` is a valid Core Text font.
                let family = unsafe { font.family_name().to_string() };
                self.base.insert((base.to_owned(), font, family))
            }
        };
        let text = CFString::from_str(ch.encode_utf8(&mut [0; 4]));
        let range = CFRange { location: 0, length: text.length() };
        // SAFETY: the range covers exactly the string.
        let font = unsafe { base_font.for_string(&text, range) };
        // SAFETY: `font` is a valid Core Text font.
        let (post_script, family) = unsafe { (font.post_script_name().to_string(), font.family_name().to_string()) };
        if post_script == "LastResort" || family == *base_family {
            return None;
        }
        // SAFETY: the font is valid and the attribute key is a Core Text constant.
        let url = unsafe { font.attribute(kCTFontURLAttribute) };
        let path = url.and_then(|url| url.downcast::<CFURL>().ok()).and_then(|url| url.to_file_path());
        Some(SystemFont { family, path })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fallback_cache_reuses_base_font_across_queries() {
        let mut cache = FallbackCache::default();
        assert!(cache.font_for("Menlo", '\u{23F5}').is_some());
        assert_eq!(cache.base.as_ref().map(|(name, _, _)| name.as_str()), Some("Menlo"));
        assert!(cache.font_for("Menlo", '\u{23F5}').is_some());
        assert!(cache.font_for("Menlo", 'a').is_none());
    }

    #[test]
    fn resolves_menlo_and_lists_monospace_families() {
        let (name, paths) = resolve_family("Menlo").expect("Menlo installed on macOS");
        assert_eq!(name, "Menlo");
        assert!(!paths.is_empty());
        assert!(resolve_family("TronNonexistentFamilyXYZ").is_none());

        let mono = monospace_families();
        assert!(mono.iter().any(|f| f == "Menlo"), "monospace families should include Menlo: {mono:?}");
        assert!(mono.iter().all(|f| !f.starts_with('.')));
    }
}
