//! Font discovery, fallback and glyph rasterization.
//!
//! Discovery and fallback use `fontique` (reads the system fontconfig setup on
//! Linux). Shaping uses `harfrust`, which gives ligatures and combining marks.
//! Rasterization uses `swash`. Box drawing and block characters are drawn by
//! [`sprite`] so they join seamlessly. On macOS, characters no configured or
//! generic family covers fall back to the font Core Text picks.

#[cfg(target_os = "macos")]
mod core_text;
pub mod sprite;

use foldhash::HashMap;
#[cfg(target_os = "macos")]
use foldhash::HashSet;
use std::str::FromStr;
use std::sync::Arc;
#[cfg(not(target_os = "macos"))]
use std::sync::OnceLock;

use fontique::{
    Attributes, Blob, Collection, CollectionOptions, FamilyId, FontStyle, FontWeight, FontWidth, GenericFamily,
    QueryFamily, QueryStatus, SourceCache, Synthesis,
};
#[cfg(not(target_os = "macos"))]
use fontique::{FallbackKey, Script};
use swash::proxy::CharmapProxy;
use swash::scale::image::{Content, Image as SwashImage};
use swash::scale::{Render, ScaleContext, Source, StrikeWith};
use swash::zeno::{Angle, Format, Transform};
use swash::{CacheKey, FontRef};

/// Shared Linux fontconfig collection so multiple windows reuse one system font scan,
/// and cold startup can warm it on a background thread alongside GPU initialization.
#[cfg(not(target_os = "macos"))]
static SHARED_COLLECTION: OnceLock<Collection> = OnceLock::new();

#[cfg(not(target_os = "macos"))]
fn shared_linux_collection() -> Collection {
    SHARED_COLLECTION.get_or_init(|| Collection::new(CollectionOptions { shared: true, system_fonts: true })).clone()
}

/// Pre-initializes the shared system font collection on platforms that scan
/// fontconfig at startup. No-op on macOS (which resolves families lazily via Core Text).
pub fn warm_system_fonts() {
    #[cfg(not(target_os = "macos"))]
    {
        let _ =
            SHARED_COLLECTION.get_or_init(|| Collection::new(CollectionOptions { shared: true, system_fonts: true }));
    }
}

#[derive(Debug, thiserror::Error)]
pub enum FontError {
    #[error("no usable font found for family `{0}`")]
    NotFound(String),
}

/// When glyph outlines are hinted to the pixel grid.
#[derive(Copy, Clone, PartialEq, Eq, Debug, Default)]
pub enum Hinting {
    /// Hint when the scale factor is below 1.5.
    #[default]
    Auto,
    On,
    Off,
}

#[derive(Copy, Clone, PartialEq, Eq, Hash, Debug)]
pub enum Style {
    Regular = 0,
    Bold = 1,
    Italic = 2,
    BoldItalic = 3,
}

impl Style {
    pub fn new(bold: bool, italic: bool) -> Self {
        match (bold, italic) {
            (false, false) => Self::Regular,
            (true, false) => Self::Bold,
            (false, true) => Self::Italic,
            (true, true) => Self::BoldItalic,
        }
    }

    fn attributes(self) -> Attributes {
        let bold = matches!(self, Self::Bold | Self::BoldItalic);
        let italic = matches!(self, Self::Italic | Self::BoldItalic);
        Attributes::new(
            FontWidth::NORMAL,
            if italic { FontStyle::Italic } else { FontStyle::Normal },
            if bold { FontWeight::BOLD } else { FontWeight::NORMAL },
        )
    }
}

/// A glyph in a loaded face.
#[derive(Copy, Clone, PartialEq, Eq, Hash, Debug)]
pub struct GlyphKey {
    pub face: u32,
    pub glyph: u16,
}

/// Cell geometry in physical pixels. Positions are measured from the cell top.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub struct CellMetrics {
    pub width: u32,
    pub height: u32,
    pub baseline: u32,
    pub underline_position: u32,
    pub underline_thickness: u32,
    pub strikeout_position: u32,
}

#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum GlyphFormat {
    /// 8-bit coverage mask.
    Mask,
    /// 32-bit RGBA, straight alpha.
    Color,
}

#[derive(Clone, Debug)]
pub struct RasterizedGlyph {
    pub format: GlyphFormat,
    pub width: u32,
    pub height: u32,
    /// Horizontal offset from the cell origin.
    pub left: i32,
    /// Distance from the baseline to the top edge of the bitmap.
    pub top: i32,
    pub data: Vec<u8>,
}

/// Borrowed view of a rasterized glyph backed by [`FontSystem`]'s scratch buffers,
/// avoiding per-glyph heap allocations when staging straight into a texture atlas.
#[derive(Copy, Clone, Debug)]
pub struct RasterizedGlyphRef<'a> {
    pub format: GlyphFormat,
    pub width: u32,
    pub height: u32,
    pub left: i32,
    pub top: i32,
    pub data: &'a [u8],
}

/// Precomputed direct ASCII lookup table for one primary style (`0x20..=0x7f`).
#[derive(Clone, Debug)]
pub struct AsciiTable {
    /// Primary face ID this table was built for.
    pub face: u32,
    /// Glyph key for printable ASCII byte `b` at index `(b - 0x20)` when 1-char
    /// shaping produces a single glyph with zero `(x_offset, y_offset)`.
    pub glyphs: [Option<GlyphKey>; 96],
    /// Bit `b` is set iff printable ASCII byte `b` (`0x21..=0x7e`) is safe to render
    /// directly in multi-character runs without HarfBuzz shaping.
    pub safe_mask: u128,
}

impl AsciiTable {
    #[inline]
    pub fn glyph(&self, byte: u8) -> Option<GlyphKey> {
        let idx = byte.checked_sub(0x20)? as usize;
        *self.glyphs.get(idx)?
    }

    #[inline]
    pub fn is_run_safe(&self, byte: u8) -> bool {
        byte < 128 && (self.safe_mask & (1u128 << byte)) != 0
    }
}

/// A glyph produced by shaping.
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct ShapedGlyph {
    pub glyph: GlyphKey,
    /// Byte offset in the shaped text of the first character this glyph belongs to.
    pub cluster: u32,
    pub x_offset: f32,
    pub y_offset: f32,
    pub x_advance: f32,
}

/// Identity of a loaded face, including synthesis and variations.
#[derive(Clone, PartialEq, Eq, Hash)]
struct FaceId {
    blob: u64,
    index: u32,
    embolden: bool,
    skew: u32,
    variations: Vec<([u8; 4], u32)>,
}

struct Face {
    blob: Blob<u8>,
    index: u32,
    offset: u32,
    key: CacheKey,
    charmap: CharmapProxy,
    embolden: bool,
    skew: Option<f32>,
    /// Variable font axis values: matcher choices merged with user settings.
    variations: Vec<([u8; 4], f32)>,
    /// The face at its variation location, built on first shape. Holds the shaper's layout cache.
    shaper: Option<harfrust::Font>,
    /// Shaping plans by direction, script and language. Building one costs more
    /// than shaping a line of text with it.
    plans: Vec<harfrust::ShapePlan>,
    #[cfg(target_os = "macos")]
    path: Option<std::path::PathBuf>,
    #[cfg(target_os = "macos")]
    core_text: core_text::CoreTextFace,
}

impl Face {
    fn font_ref(&self) -> FontRef<'_> {
        FontRef { data: self.blob.data(), offset: self.offset, key: self.key }
    }

    #[inline]
    fn map_char(&self, ch: char) -> u16 {
        self.charmap.materialize(&self.font_ref()).map(ch)
    }
}

pub struct FontSystem {
    collection: Collection,
    source_cache: SourceCache,
    family: String,
    faces: Vec<Face>,
    face_ids: HashMap<FaceId, u32>,
    primary: [u32; 4],
    /// Monotonically incremented whenever primary faces or shaping features change.
    ascii_generation: u64,
    /// Lazily built direct ASCII tables per primary style.
    ascii_tables: [Option<AsciiTable>; 4],
    glyphs: HashMap<(char, Style), Option<GlyphKey>>,
    /// Already-loaded fallback faces checked before touching fontique / Core Text.
    fallback_faces: [Vec<u32>; 4],
    /// Cached resolved family IDs for user-configured `self.fallback`.
    fallback_family_ids: Option<Vec<FamilyId>>,
    emoji_faces: HashMap<char, Option<u32>>,
    /// Cached primary emoji face so subsequent emoji hit `charmap` directly.
    primary_emoji_face: Option<Option<u32>>,
    fallback: Vec<String>,
    style_families: [Option<String>; 4],
    variations: Vec<([u8; 4], f32)>,
    hinting: Hinting,
    thicken: f32,
    cell_width_scale: f32,
    cell_height_scale: f32,
    size_pt: f32,
    scale_factor: f64,
    features: Vec<harfrust::Feature>,
    buffer: Option<harfrust::Buffer>,
    scaler: ScaleContext,
    raster_image: SwashImage,
    downscale_buf: Vec<u8>,
    size_px: f32,
    hint: bool,
    metrics: CellMetrics,
    #[cfg(target_os = "macos")]
    system_fallback: SystemFallback,
    #[cfg(target_os = "macos")]
    cg_rasterizer: core_text::CgRasterizer,
}

/// Faces found through Core Text, cached so it is not asked on every frame.
#[cfg(target_os = "macos")]
#[derive(Default)]
struct SystemFallback {
    /// Face per character, `None` when Core Text has nothing either.
    faces: HashMap<char, Option<u32>>,
    /// Font files registered with the collection, `None` when unreadable.
    files: HashMap<std::path::PathBuf, Option<FontFile>>,
    /// Source file path per registered `Blob` id, so Core Text opens by URL instead of copying bytes.
    blob_paths: HashMap<u64, std::path::PathBuf>,
    /// Configured family names Core Text did not find, to avoid repeated lookups.
    missing_families: HashSet<String>,
    /// Canonical family names resolved from aliases or case variants.
    family_aliases: HashMap<String, FamilyId>,
    /// Cached base `CTFont` for fallback queries.
    core_text: core_text::FallbackCache,
}

/// Read-only `MAP_PRIVATE` mapping of a font file so system fonts (including
/// 183 MB Apple Color Emoji) use clean shared pages with zero dirty heap RAM.
#[cfg(target_os = "macos")]
struct MappedFont {
    ptr: *mut std::ffi::c_void,
    len: usize,
}

#[cfg(target_os = "macos")]
// SAFETY: read-only private file mapping; bytes stay valid and immutable until `Drop`.
unsafe impl Send for MappedFont {}
#[cfg(target_os = "macos")]
// SAFETY: read-only private file mapping; bytes stay valid and immutable until `Drop`.
unsafe impl Sync for MappedFont {}

#[cfg(target_os = "macos")]
impl MappedFont {
    fn open(path: &std::path::Path) -> std::io::Result<Self> {
        use rustix::mm::{MapFlags, ProtFlags, mmap};
        let file = std::fs::File::open(path)?;
        let len = usize::try_from(file.metadata()?.len()).unwrap_or(0);
        if len == 0 {
            return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "empty font file"));
        }
        // SAFETY: mapping a read-only private view of an open file descriptor;
        // unmapped in `Drop`. System font files are immutable on macOS.
        let ptr = unsafe { mmap(std::ptr::null_mut(), len, ProtFlags::READ, MapFlags::PRIVATE, &file, 0) }
            .map_err(std::io::Error::from)?;
        Ok(Self { ptr, len })
    }
}

#[cfg(target_os = "macos")]
impl AsRef<[u8]> for MappedFont {
    fn as_ref(&self) -> &[u8] {
        // SAFETY: `self.ptr` is valid for `self.len` read-only bytes for the lifetime of `self`.
        unsafe { std::slice::from_raw_parts(self.ptr.cast::<u8>(), self.len) }
    }
}

#[cfg(target_os = "macos")]
impl Drop for MappedFont {
    fn drop(&mut self) {
        // SAFETY: `self.ptr` and `self.len` came directly from `rustix::mm::mmap`.
        unsafe {
            let _ = rustix::mm::munmap(self.ptr, self.len);
        }
    }
}

/// A font file registered with the collection.
#[cfg(target_os = "macos")]
#[derive(Clone)]
struct FontFile {
    blob: Blob<u8>,
    /// Indices of the faces in the file.
    indices: Vec<u32>,
}

impl FontSystem {
    /// Loads `family` at `size_pt` points for a display with `scale_factor`.
    pub fn new(family: &str, size_pt: f32, scale_factor: f64) -> Result<Self, FontError> {
        #[cfg(target_os = "macos")]
        let collection = Collection::new(CollectionOptions { shared: false, system_fonts: false });
        #[cfg(not(target_os = "macos"))]
        let collection = shared_linux_collection();
        let mut system = Self {
            collection,
            source_cache: SourceCache::default(),
            family: family.to_owned(),
            faces: Vec::new(),
            face_ids: HashMap::default(),
            primary: [0; 4],
            ascii_generation: 1,
            ascii_tables: [None, None, None, None],
            glyphs: HashMap::default(),
            fallback_faces: [Vec::new(), Vec::new(), Vec::new(), Vec::new()],
            fallback_family_ids: None,
            emoji_faces: HashMap::default(),
            primary_emoji_face: None,
            fallback: Vec::new(),
            style_families: [None, None, None, None],
            variations: Vec::new(),
            hinting: Hinting::Auto,
            thicken: 0.0,
            cell_width_scale: 1.0,
            cell_height_scale: 1.0,
            size_pt,
            scale_factor,
            features: Vec::new(),
            buffer: None,
            scaler: ScaleContext::with_max_entries(64),
            raster_image: SwashImage::new(),
            downscale_buf: Vec::new(),
            size_px: 0.0,
            hint: true,
            metrics: CellMetrics {
                width: 1,
                height: 1,
                baseline: 1,
                underline_position: 1,
                underline_thickness: 1,
                strikeout_position: 1,
            },
            #[cfg(target_os = "macos")]
            system_fallback: SystemFallback::default(),
            #[cfg(target_os = "macos")]
            cg_rasterizer: core_text::CgRasterizer::new(),
        };
        system.reload_faces()?;
        system.set_size(size_pt, scale_factor);
        log::info!("font `{family}` at {size_pt}pt, cell {}x{} px", system.metrics.width, system.metrics.height);
        Ok(system)
    }

    #[cfg(not(target_os = "macos"))]
    fn ensure_family(&mut self, name: &str) -> Option<FamilyId> {
        self.collection.family_id(name)
    }

    /// Loads the font files for `name` through Core Text on first request so
    /// startup only reads the families tron actually uses.
    #[cfg(target_os = "macos")]
    fn ensure_family(&mut self, name: &str) -> Option<FamilyId> {
        if let Some(id) = self.collection.family_id(name) {
            return Some(id);
        }
        if let Some(&id) = self.system_fallback.family_aliases.get(name) {
            return Some(id);
        }
        if self.system_fallback.missing_families.contains(name) {
            return None;
        }
        let Some((canonical, paths)) = core_text::resolve_family(name) else {
            self.system_fallback.missing_families.insert(name.to_owned());
            return None;
        };
        for path in paths {
            self.ensure_font_file(&path);
        }
        let id = self.collection.family_id(name).or_else(|| self.collection.family_id(&canonical));
        match id {
            Some(id) => {
                self.system_fallback.family_aliases.insert(name.to_owned(), id);
                Some(id)
            }
            None => {
                self.system_fallback.missing_families.insert(name.to_owned());
                None
            }
        }
    }

    #[cfg(target_os = "macos")]
    fn ensure_font_file(&mut self, path: &std::path::Path) -> Option<FontFile> {
        if let Some(registered) = self.system_fallback.files.get(path) {
            return registered.clone();
        }
        let registered = self.register_font_file(path);
        self.system_fallback.files.insert(path.to_path_buf(), registered.clone());
        registered
    }

    fn families(&mut self, include_monospace_fallback: bool) -> Vec<QueryFamily<'static>> {
        let generic = match self.family.to_ascii_lowercase().as_str() {
            "monospace" | "mono" => Some(GenericFamily::Monospace),
            "sans-serif" | "sans" => Some(GenericFamily::SansSerif),
            "serif" => Some(GenericFamily::Serif),
            _ => None,
        };
        let mut families = Vec::with_capacity(3);
        match generic {
            Some(GenericFamily::Monospace) => {
                self.push_monospace(&mut families);
                return families;
            }
            Some(generic) => self.push_generic(&mut families, generic),
            None => {
                let family = self.family.clone();
                if let Some(id) = self.ensure_family(&family) {
                    families.push(QueryFamily::Id(id));
                } else {
                    log::warn!("font family `{}` not found, using monospace", self.family);
                }
            }
        }
        if include_monospace_fallback || families.is_empty() {
            self.push_monospace(&mut families);
        }
        families
    }

    #[cfg(not(target_os = "macos"))]
    fn push_generic(&mut self, families: &mut Vec<QueryFamily<'static>>, generic: GenericFamily) {
        families.push(QueryFamily::Generic(generic));
    }

    #[cfg(target_os = "macos")]
    fn push_generic(&mut self, families: &mut Vec<QueryFamily<'static>>, generic: GenericFamily) {
        let names: &[&str] = match generic {
            GenericFamily::SansSerif => &["Helvetica", "Helvetica Neue"],
            GenericFamily::Serif => &["Times", "Times New Roman"],
            GenericFamily::Emoji => &["Apple Color Emoji"],
            _ => &["Menlo", "Courier"],
        };
        for name in names {
            if let Some(id) = self.ensure_family(name) {
                families.push(QueryFamily::Id(id));
                return;
            }
        }
    }

    /// The system monospace family.
    #[cfg(not(target_os = "macos"))]
    fn push_monospace(&mut self, families: &mut Vec<QueryFamily<'static>>) {
        families.push(QueryFamily::Generic(GenericFamily::Monospace));
    }

    /// The system monospace family. fontique resolves it to Courier on macOS,
    /// where terminals use Menlo.
    #[cfg(target_os = "macos")]
    fn push_monospace(&mut self, families: &mut Vec<QueryFamily<'static>>) {
        if let Some(id) = self.ensure_family("Menlo") {
            families.push(QueryFamily::Id(id));
        } else if let Some(id) = self.ensure_family("Courier") {
            families.push(QueryFamily::Id(id));
        }
    }

    /// Resolves the primary face of each style from the configured families.
    fn reload_faces(&mut self) -> Result<(), FontError> {
        // Resolve the configured family once without eagerly loading Menlo on macOS
        // unless the configured family fails to match a style.
        let base_families = self.families(false);
        for style in [Style::Regular, Style::Bold, Style::Italic, Style::BoldItalic] {
            let mut families = Vec::with_capacity(base_families.len() + 1);
            if let Some(name) = self.style_families[style as usize].clone() {
                match self.ensure_family(&name) {
                    Some(id) => families.push(QueryFamily::Id(id)),
                    None => log::warn!("font family `{name}` not found"),
                }
            }
            families.extend_from_slice(&base_families);
            let face = self
                .query(&families, style, None)
                .or_else(|| {
                    let mut mono = Vec::with_capacity(1);
                    self.push_monospace(&mut mono);
                    self.query(&mono, style, None)
                })
                .ok_or_else(|| FontError::NotFound(self.family.clone()))?;
            self.primary[style as usize] = face;
        }
        self.glyphs.clear();
        for list in &mut self.fallback_faces {
            list.clear();
        }
        self.fallback_family_ids = None;
        self.emoji_faces.clear();
        self.primary_emoji_face = None;
        self.invalidate_ascii_tables();
        #[cfg(target_os = "macos")]
        self.system_fallback.faces.clear();
        Ok(())
    }

    fn invalidate_ascii_tables(&mut self) {
        self.ascii_tables = [None, None, None, None];
        self.ascii_generation = self.ascii_generation.wrapping_add(1).max(1);
    }

    /// Generation counter for the direct ASCII glyph tables; increments when primary
    /// faces or OpenType shaping features change.
    #[inline]
    pub fn ascii_generation(&self) -> u64 {
        self.ascii_generation
    }

    /// Returns (building lazily) the direct ASCII glyph table for `style`.
    pub fn ascii_table(&mut self, style: Style) -> &AsciiTable {
        let idx = style as usize;
        if self.ascii_tables[idx].is_none() {
            let table = self.build_ascii_table(style);
            self.ascii_tables[idx] = Some(table);
        }
        self.ascii_tables[idx].as_ref().expect("just populated")
    }

    fn build_ascii_table(&mut self, style: Style) -> AsciiTable {
        let face = self.primary[style as usize];
        let has_sub = {
            let font = self.faces[face as usize].font_ref();
            font.table(swash::tag_from_bytes(b"GSUB")).is_some() || font.table(swash::tag_from_bytes(b"morx")).is_some()
        };
        let disables = |tag: &[u8; 4]| {
            let tag = harfrust::Tag::new(tag);
            self.features.iter().any(|f| f.tag == tag && f.value == 0)
        };
        let has_enabled_custom = self.features.iter().any(|f| f.value != 0);
        let ligatures_off = disables(b"calt") && disables(b"liga") && disables(b"dlig") && !has_enabled_custom;

        let mut glyphs = [None; 96];
        let mut shaped = Vec::new();
        for b in 0x21u8..=0x7eu8 {
            let idx = (b - 0x20) as usize;
            if has_sub {
                let buf = [b];
                let text = std::str::from_utf8(&buf).expect("ASCII");
                self.shape_directional(face, text, false, &mut shaped);
                if shaped.len() == 1
                    && shaped[0].glyph.glyph != 0
                    && shaped[0].x_offset == 0.0
                    && shaped[0].y_offset == 0.0
                {
                    glyphs[idx] = Some(shaped[0].glyph);
                }
            } else {
                glyphs[idx] = self.map(face, b as char);
            }
        }

        let mut safe_mask = 0u128;
        if !has_sub || ligatures_off {
            for b in 0x21u8..=0x7eu8 {
                if glyphs[(b - 0x20) as usize].is_some() {
                    safe_mask |= 1u128 << b;
                }
            }
        } else {
            let alpha_lig = !self.probe_ascii_direct(face, &glyphs, "fi fl ff ffi ffl", &mut shaped);
            let www_lig = !self.probe_ascii_direct(face, &glyphs, "www", &mut shaped);
            let hex_lig = !self.probe_ascii_direct(face, &glyphs, "0x1a 0X1A", &mut shaped);
            for b in 0x21u8..=0x7eu8 {
                if !b.is_ascii_alphanumeric() || glyphs[(b - 0x20) as usize].is_none() {
                    continue;
                }
                if alpha_lig && matches!(b, b'f' | b'i' | b'l') {
                    continue;
                }
                if www_lig && matches!(b, b'w' | b'W') {
                    continue;
                }
                if hex_lig && matches!(b, b'0' | b'x' | b'X') {
                    continue;
                }
                safe_mask |= 1u128 << b;
            }
        }

        AsciiTable { face, glyphs, safe_mask }
    }

    fn probe_ascii_direct(
        &mut self,
        face: u32,
        glyphs: &[Option<GlyphKey>; 96],
        sample: &str,
        out: &mut Vec<ShapedGlyph>,
    ) -> bool {
        for word in sample.split(' ') {
            self.shape_directional(face, word, false, out);
            if out.len() != word.len() {
                return false;
            }
            for (g, &b) in out.iter().zip(word.as_bytes()) {
                let expected = glyphs[(b - 0x20) as usize];
                if Some(g.glyph) != expected || g.x_offset != 0.0 || g.y_offset != 0.0 {
                    return false;
                }
            }
        }
        true
    }

    /// Families for bold, italic and bold italic. `None` uses the main family.
    pub fn set_style_families(&mut self, bold: Option<&str>, italic: Option<&str>, bold_italic: Option<&str>) {
        let families = [None, bold.map(String::from), italic.map(String::from), bold_italic.map(String::from)];
        if families != self.style_families {
            self.style_families = families;
            if let Err(error) = self.reload_faces() {
                log::error!("{error}");
            }
        }
    }

    /// Variable font axis values such as `("wght", 450.0)`. Invalid tags are skipped.
    pub fn set_variations(&mut self, variations: &[(String, f32)]) {
        let parsed: Vec<([u8; 4], f32)> = variations
            .iter()
            .filter_map(|(tag, value)| match <[u8; 4]>::try_from(tag.as_bytes()) {
                Ok(tag) => Some((tag, *value)),
                Err(_) => {
                    log::warn!("invalid font variation axis `{tag}`");
                    None
                }
            })
            .collect();
        if parsed != self.variations {
            self.variations = parsed;
            if let Err(error) = self.reload_faces() {
                log::error!("{error}");
            }
            self.set_size(self.size_pt, self.scale_factor);
        }
    }

    pub fn set_hinting(&mut self, hinting: Hinting) {
        if hinting != self.hinting {
            self.hinting = hinting;
            self.set_size(self.size_pt, self.scale_factor);
        }
    }

    /// Extra outline weight as a fraction of synthetic bold, clamped to 0..=1.
    /// Non-finite values disable thickening. Does not change shaping or cell metrics.
    /// Callers must invalidate cached glyph bitmaps after changing this setting.
    pub fn set_thicken(&mut self, strength: f32) {
        let clamped = if strength.is_finite() { strength.clamp(0.0, 1.0) } else { 0.0 };
        self.thicken = if clamped == 0.0 { 0.0 } else { clamped };
    }

    /// Families tried before system fallback for characters the main font lacks.
    pub fn set_fallback(&mut self, families: &[String]) {
        // Clearing re-rasterizes every glyph, so a config reload that keeps the list keeps them.
        if self.fallback != families {
            self.fallback = families.to_vec();
            self.glyphs.clear();
            for list in &mut self.fallback_faces {
                list.clear();
            }
            self.fallback_family_ids = None;
        }
    }

    /// OpenType features such as `"-calt"` or `"ss01"`. Invalid entries are logged and skipped.
    pub fn set_features(&mut self, features: &[String]) {
        let parsed: Vec<harfrust::Feature> = features
            .iter()
            .filter_map(|f| match harfrust::Feature::from_str(f) {
                Ok(feature) => Some(feature),
                Err(_) => {
                    log::warn!("invalid font feature `{f}`");
                    None
                }
            })
            .collect();
        if parsed == self.features {
            return;
        }
        self.features = parsed;
        // Plans and ASCII fast-path tables depend on the active features.
        for face in &mut self.faces {
            face.plans.clear();
        }
        self.invalidate_ascii_tables();
    }

    /// Multipliers applied to the font's natural cell width and line height.
    /// Non-finite values fall back to `1.0`.
    pub fn set_cell_scale(&mut self, width: f32, height: f32) {
        let width = if width.is_finite() { width.clamp(0.5, 2.0) } else { 1.0 };
        let height = if height.is_finite() { height.clamp(0.5, 3.0) } else { 1.0 };
        self.cell_width_scale = width;
        self.cell_height_scale = height;
        self.metrics = compute_metrics(
            &self.faces[self.primary[0] as usize],
            self.size_px,
            self.cell_width_scale,
            self.cell_height_scale,
        );
    }

    pub fn set_size(&mut self, size_pt: f32, scale_factor: f64) {
        // Points at 96 DPI, scaled for the output.
        self.size_pt = size_pt;
        self.scale_factor = scale_factor;
        self.size_px = size_pt * scale_factor as f32 * 96.0 / 72.0;
        self.hint = match self.hinting {
            Hinting::Auto => scale_factor < 1.5,
            Hinting::On => true,
            Hinting::Off => false,
        };
        self.metrics = compute_metrics(
            &self.faces[self.primary[0] as usize],
            self.size_px,
            self.cell_width_scale,
            self.cell_height_scale,
        );
    }

    pub fn size_px(&self) -> f32 {
        self.size_px
    }

    pub fn metrics(&self) -> CellMetrics {
        self.metrics
    }

    /// Finds a glyph for `ch`, falling back to other fonts when needed.
    pub fn glyph(&mut self, ch: char, style: Style) -> Option<GlyphKey> {
        if let Some(&cached) = self.glyphs.get(&(ch, style)) {
            return cached;
        }
        let primary = self.primary[style as usize];
        let found = self.map(primary, ch).or_else(|| {
            // Fast path: check already-loaded fallback faces before touching fontique / Core Text.
            if self.fallback.is_empty() {
                for &face in &self.fallback_faces[style as usize] {
                    if let Some(key) = self.map(face, ch) {
                        return Some(key);
                    }
                }
            }
            let fallback_ids = self.resolved_fallback_ids();
            let mut families = Vec::with_capacity(fallback_ids.len() + 6);
            for id in fallback_ids {
                families.push(QueryFamily::Id(id));
            }
            // When user fallbacks exist, check them first; if none covers `ch`, check
            // already-loaded system fallback faces before full system fallback queries.
            if !families.is_empty() {
                if let Some(face) = self.query(&families, style, Some(ch)) {
                    return self.map(face, ch);
                }
                for &face in &self.fallback_faces[style as usize] {
                    if let Some(key) = self.map(face, ch) {
                        return Some(key);
                    }
                }
            }
            families.extend(self.families(true));
            #[cfg(not(target_os = "macos"))]
            families.extend([
                QueryFamily::Generic(GenericFamily::SansSerif),
                QueryFamily::Generic(GenericFamily::Emoji),
                QueryFamily::Generic(GenericFamily::Serif),
            ]);
            let face = self.query(&families, style, Some(ch)).or_else(|| self.system_fallback_face(ch))?;
            if face != primary && !self.fallback_faces[style as usize].contains(&face) {
                self.fallback_faces[style as usize].push(face);
            }
            self.map(face, ch)
        });
        self.glyphs.insert((ch, style), found);
        found
    }

    fn resolved_fallback_ids(&mut self) -> Vec<FamilyId> {
        if let Some(ids) = &self.fallback_family_ids {
            return ids.clone();
        }
        let mut ids = Vec::with_capacity(self.fallback.len());
        for name in self.fallback.clone() {
            if let Some(id) = self.ensure_family(&name) {
                ids.push(id);
            }
        }
        self.fallback_family_ids = Some(ids.clone());
        ids
    }

    /// Face used to render `ch` in `style`, after fallback.
    pub fn face_for(&mut self, ch: char, style: Style) -> u32 {
        self.glyph(ch, style).map_or(self.primary[style as usize], |key| key.face)
    }

    /// Face for a grapheme cluster. An emoji variation selector (U+FE0F)
    /// selects a color emoji font even when the text font has the character.
    /// Without an emoji glyph the cluster takes the regular fallback.
    pub fn face_for_cluster(&mut self, base: char, combining: Option<&str>, style: Style) -> u32 {
        if combining.is_some_and(|c| c.contains('\u{FE0F}'))
            && let Some(face) = self.emoji_face(base)
        {
            return face;
        }
        self.face_for(base, style)
    }

    fn emoji_face(&mut self, ch: char) -> Option<u32> {
        if let Some(&face) = self.emoji_faces.get(&ch) {
            return face;
        }
        let face = if let Some(cached_emoji) = self.primary_emoji_face {
            cached_emoji.filter(|&f| self.map(f, ch).is_some())
        } else {
            #[cfg(target_os = "macos")]
            let primary = self
                .ensure_family("Apple Color Emoji")
                .and_then(|id| self.query(&[QueryFamily::Id(id)], Style::Regular, None));
            #[cfg(not(target_os = "macos"))]
            let primary = self.query(&[QueryFamily::Generic(GenericFamily::Emoji)], Style::Regular, None);
            self.primary_emoji_face = Some(primary);
            primary.filter(|&f| self.map(f, ch).is_some())
        };
        let face = face.or_else(|| {
            #[cfg(target_os = "macos")]
            {
                self.ensure_family("Apple Color Emoji")
                    .and_then(|id| self.query(&[QueryFamily::Id(id)], Style::Regular, Some(ch)))
            }
            #[cfg(not(target_os = "macos"))]
            {
                self.query(&[QueryFamily::Generic(GenericFamily::Emoji)], Style::Regular, Some(ch))
            }
        });
        self.emoji_faces.insert(ch, face);
        face
    }

    /// Shapes `text` with `face`. Clusters are byte offsets into `text`.
    pub fn shape(&mut self, face: u32, text: &str, out: &mut Vec<ShapedGlyph>) {
        self.shape_directional(face, text, false, out);
    }

    /// Shapes `text` left to right, or right to left for `rtl`. Glyphs come out in
    /// visual order (left to right on screen) either way.
    pub fn shape_directional(&mut self, face: u32, text: &str, rtl: bool, out: &mut Vec<ShapedGlyph>) {
        out.clear();
        let size_px = self.size_px;
        let Face { blob, index, shaper, variations, plans, .. } = &mut self.faces[face as usize];
        if shaper.is_none() {
            let data: Arc<dyn AsRef<[u8]> + Send + Sync> = Arc::new(blob.clone());
            let Some(font) = harfrust::Font::new(data, *index) else { return };
            let variations = variations.iter().map(|(tag, value)| (harfrust::Tag::new(tag), *value));
            *shaper = Some(font.instance_builder().variations(variations).build());
        }
        let Some(font) = shaper else { return };
        let shaper = harfrust::ShaperFont::new(font);
        let mut buffer = self.buffer.take().unwrap_or_default();
        buffer.push_str(text);
        buffer.set_direction(if rtl { harfrust::Direction::RightToLeft } else { harfrust::Direction::LeftToRight });
        buffer.guess_segment_properties();
        let matches = |plan: &harfrust::ShapePlan| {
            plan.direction() == buffer.direction()
                && plan.script() == buffer.script()
                && plan.language() == buffer.language()
        };
        let plan = match plans.iter().position(matches) {
            Some(found) => found,
            None => {
                let (direction, script, language) = (buffer.direction(), buffer.script(), buffer.language());
                plans.push(harfrust::ShapePlan::new(font, direction, script, language, &self.features));
                plans.len() - 1
            }
        };
        let options = harfrust::ShapeOptions::new().features(&self.features).plan(Some(&plans[plan]));
        if harfrust::shape(&shaper, &mut buffer, options).is_ok() {
            let scale = size_px / shaper.units_per_em().max(1) as f32;
            out.extend(buffer.glyph_infos().iter().zip(buffer.glyph_positions()).map(|(info, pos)| ShapedGlyph {
                glyph: GlyphKey { face, glyph: info.glyph_id as u16 },
                cluster: info.cluster,
                x_offset: pos.x_offset as f32 * scale,
                y_offset: pos.y_offset as f32 * scale,
                x_advance: pos.x_advance as f32 * scale,
            }));
        }
        buffer.clear();
        self.buffer = Some(buffer);
    }

    /// Draws a box drawing, block or Powerline character to fit the cell.
    pub fn sprite(&self, ch: char) -> Option<RasterizedGlyph> {
        self.sprite_scaled(ch, 1.0, 1.0)
    }

    /// Draws a sprite for a cell stretched by `scale_x` and `scale_y`.
    pub fn sprite_scaled(&self, ch: char, scale_x: f32, scale_y: f32) -> Option<RasterizedGlyph> {
        let m = self.metrics;
        let scaled = |v: u32, s: f32| ((v as f32 * s).round() as u32).max(1);
        sprite::render(
            ch,
            scaled(m.width, scale_x),
            scaled(m.height, scale_y),
            scaled(m.baseline, scale_y),
            scaled(m.underline_thickness, scale_y.min(scale_x)),
        )
    }

    #[inline]
    fn map(&self, face: u32, ch: char) -> Option<GlyphKey> {
        let glyph = self.faces[face as usize].map_char(ch);
        (glyph != 0).then_some(GlyphKey { face, glyph })
    }

    #[cfg(not(target_os = "macos"))]
    fn script_of(&mut self, ch: char) -> Script {
        let mut buffer = self.buffer.take().unwrap_or_default();
        buffer.clear();
        buffer.push(ch.into(), 0);
        buffer.guess_segment_properties();
        let script = Script::from_bytes(buffer.script().unwrap_or(harfrust::Script::UNKNOWN).tag().to_be_bytes());
        buffer.clear();
        self.buffer = Some(buffer);
        script
    }

    fn query(&mut self, families: &[QueryFamily<'_>], style: Style, ch: Option<char>) -> Option<u32> {
        #[cfg(not(target_os = "macos"))]
        let fallback_script = ch.map(|c| self.script_of(c));
        let mut found: Option<(Blob<u8>, u32, Synthesis)> = None;
        let mut query = self.collection.query(&mut self.source_cache);
        query.set_families(families.iter().copied());
        query.set_attributes(style.attributes());
        // After the families, the system's fallback fonts for the character's
        // script. On macOS, Core Text handles fallback directly.
        #[cfg(not(target_os = "macos"))]
        if let Some(script) = fallback_script {
            query.set_fallbacks(FallbackKey::new(script, None));
        }
        query.matches_with(|font| {
            if let Some(ch) = ch {
                let covered =
                    font.in_unicode_range(ch) && font.charmap().is_some_and(|cm| cm.map(ch).is_some_and(|g| g != 0));
                if !covered {
                    return QueryStatus::Continue;
                }
            }
            found = Some((font.blob.clone(), font.index, font.synthesis));
            QueryStatus::Stop
        });
        drop(query);
        let (blob, index, synthesis) = found?;
        self.intern_face(blob, index, synthesis)
    }

    /// Other systems have no fallback beyond fontique's.
    #[cfg(not(target_os = "macos"))]
    fn system_fallback_face(&mut self, _ch: char) -> Option<u32> {
        None
    }

    /// Face of the font Core Text falls back to for `ch`. fontique's script
    /// fallback misses symbols, whose script is Common.
    #[cfg(target_os = "macos")]
    fn system_fallback_face(&mut self, ch: char) -> Option<u32> {
        if let Some(&face) = self.system_fallback.faces.get(&ch) {
            return face;
        }
        let face = self.find_system_fallback_face(ch);
        self.system_fallback.faces.insert(ch, face);
        face
    }

    #[cfg(target_os = "macos")]
    fn find_system_fallback_face(&mut self, ch: char) -> Option<u32> {
        let base = if self.collection.family_id(&self.family).is_some()
            || self.system_fallback.family_aliases.contains_key(&self.family)
        {
            self.family.clone()
        } else {
            "Menlo".into()
        };
        let font = self.system_fallback.core_text.font_for(&base, ch)?;
        if let Some(id) = self.ensure_family(&font.family)
            && let Some(face) = self.query(&[QueryFamily::Id(id)], Style::Regular, Some(ch))
        {
            return Some(face);
        }
        // Private families such as ".SF NS Symbols" are often missing from the
        // collection, so load the file Core Text uses.
        if let Some(path) = font.path
            && let Some(FontFile { blob, indices }) = self.ensure_font_file(&path)
            && let Some(index) = indices.into_iter().find(|&index| {
                FontRef::from_index(blob.data(), index as usize).is_some_and(|f| f.charmap().map(ch) != 0)
            })
            && let Some(face) = self.intern_face(blob, index, Synthesis::default())
        {
            return Some(face);
        }
        // Core Text found a font, but `fontique`/`swash` could not load it (for
        // example PingFangUI's Apple `hvgl` outlines). Fall back to TrueType/CFF
        // system fonts that cover CJK and broad Unicode.
        for family in ["Heiti SC", "Heiti TC", "Hiragino Sans", "Arial Unicode MS"] {
            if let Some(id) = self.ensure_family(family)
                && let Some(face) = self.query(&[QueryFamily::Id(id)], Style::Regular, Some(ch))
            {
                return Some(face);
            }
        }
        None
    }

    /// Maps a font file read-only and adds its faces to the collection.
    #[cfg(target_os = "macos")]
    fn register_font_file(&mut self, path: &std::path::Path) -> Option<FontFile> {
        let mapped = match MappedFont::open(path) {
            Ok(mapped) => mapped,
            Err(error) => {
                log::warn!("cannot map font `{}`: {error}", path.display());
                return None;
            }
        };
        let blob = Blob::new(Arc::new(mapped));
        self.system_fallback.blob_paths.insert(blob.id(), path.to_path_buf());
        let fonts = self.collection.register_fonts(blob.clone(), None);
        let indices = fonts.into_iter().flat_map(|(_, fonts)| fonts).map(|font| font.index()).collect();
        Some(FontFile { blob, indices })
    }

    fn intern_face(&mut self, blob: Blob<u8>, index: u32, synthesis: Synthesis) -> Option<u32> {
        let embolden = synthesis.embolden();
        let skew = synthesis.skew();
        let has_synth_vars = synthesis.variation_settings().next().is_some();
        let (variations, id_variations) = if !has_synth_vars && self.variations.is_empty() {
            (Vec::new(), Vec::new())
        } else {
            // Axes chosen by the font matcher (for example wght for bold) win over user settings.
            let mut variations: Vec<([u8; 4], f32)> =
                synthesis.variation_settings().map(|(tag, value)| (tag.to_bytes(), value)).collect();
            for (tag, value) in &self.variations {
                if !variations.iter().any(|(t, _)| t == tag) {
                    variations.push((*tag, *value));
                }
            }
            let id_variations = variations.iter().map(|(tag, value)| (*tag, value.to_bits())).collect();
            (variations, id_variations)
        };
        let id =
            FaceId { blob: blob.id(), index, embolden, skew: skew.unwrap_or(0.0).to_bits(), variations: id_variations };
        if let Some(&face) = self.face_ids.get(&id) {
            return Some(face);
        }
        let font = FontRef::from_index(blob.data(), index as usize)?;
        let (offset, key, charmap) = (font.offset, font.key, CharmapProxy::from_font(&font));
        let face = self.faces.len() as u32;
        #[cfg(target_os = "macos")]
        let path = self.system_fallback.blob_paths.get(&blob.id()).cloned();
        self.faces.push(Face {
            blob,
            index,
            offset,
            key,
            charmap,
            embolden,
            skew,
            variations,
            shaper: None,
            plans: Vec::new(),
            #[cfg(target_os = "macos")]
            path,
            #[cfg(target_os = "macos")]
            core_text: core_text::CoreTextFace::default(),
        });
        self.face_ids.insert(id, face);
        Some(face)
    }

    pub fn rasterize(&mut self, key: GlyphKey) -> Option<RasterizedGlyph> {
        self.rasterize_scaled(key, 1.0, 1.0)
    }

    /// Rasterizes a glyph into internal scratch buffers and returns a borrowed view,
    /// avoiding per-glyph `Vec<u8>` allocations on the atlas upload path.
    pub fn rasterize_scaled_ref(
        &mut self,
        key: GlyphKey,
        scale_x: f32,
        scale_y: f32,
    ) -> Option<RasterizedGlyphRef<'_>> {
        #[cfg(target_os = "macos")]
        let meta = {
            let face = &mut self.faces[key.face as usize];
            self.cg_rasterizer
                .rasterize(
                    &mut face.core_text,
                    face.path.as_deref(),
                    face.blob.data(),
                    face.index,
                    &face.variations,
                    key.glyph,
                    self.size_px,
                    scale_x,
                    scale_y,
                    face.skew,
                    face.embolden,
                    self.thicken,
                )
                .map(|glyph| {
                    let target = (self.metrics.height as f32 * scale_y).round() as u32;
                    if glyph.format == GlyphFormat::Color && glyph.height > target && glyph.height > 0 {
                        let (dw, dh, left, top) = downscale_into(
                            &glyph.data,
                            glyph.width,
                            glyph.height,
                            glyph.left,
                            glyph.top,
                            target as f32 / glyph.height as f32,
                            &mut self.downscale_buf,
                        );
                        (GlyphFormat::Color, dw, dh, left, top, true)
                    } else {
                        self.downscale_buf = glyph.data;
                        (glyph.format, glyph.width, glyph.height, glyph.left, glyph.top, true)
                    }
                })
        };
        #[cfg(not(target_os = "macos"))]
        let meta: Option<(GlyphFormat, u32, u32, i32, i32, bool)> = None;
        let (format, width, height, left, top, use_downscale) = match meta {
            Some(m) => m,
            None => {
                let face = &self.faces[key.face as usize];
                let size_px = self.size_px * scale_y;
                let mut scaler = self
                    .scaler
                    .builder(face.font_ref())
                    .size(size_px)
                    .hint(self.hint)
                    .variations(face.variations.iter().map(|(tag, value)| (swash::tag_from_bytes(tag), *value)))
                    .build();
                let mut render = Render::new(&[
                    Source::ColorOutline(0),
                    Source::ColorBitmap(StrikeWith::BestFit),
                    Source::Outline,
                    Source::Bitmap(StrikeWith::BestFit),
                ]);
                render.format(Format::Alpha);
                let factor = if face.embolden { 1.0 } else { 0.0 } + self.thicken;
                let strength = factor * (size_px / 32.0);
                if strength > 0.0 {
                    render.embolden(strength);
                }
                let stretch = scale_x / scale_y;
                let skew = face.skew.map(|degrees| Transform::skew(Angle::from_degrees(degrees), Angle::ZERO));
                let transform = match (skew, (stretch - 1.0).abs() > f32::EPSILON) {
                    (Some(skew), true) => Some(skew.then_scale(stretch, 1.0)),
                    (Some(skew), false) => Some(skew),
                    (None, true) => Some(Transform::scale(stretch, 1.0)),
                    (None, false) => None,
                };
                render.transform(transform);
                self.raster_image.clear();
                if !render.render_into(&mut scaler, key.glyph, &mut self.raster_image) {
                    return None;
                }
                let format = match self.raster_image.content {
                    Content::Color => GlyphFormat::Color,
                    _ => GlyphFormat::Mask,
                };
                let p = self.raster_image.placement;
                let target = (self.metrics.height as f32 * scale_y).round() as u32;
                if format == GlyphFormat::Color && p.height > target && p.height > 0 {
                    let (dw, dh, left, top) = downscale_into(
                        &self.raster_image.data,
                        p.width,
                        p.height,
                        p.left,
                        p.top,
                        target as f32 / p.height as f32,
                        &mut self.downscale_buf,
                    );
                    (GlyphFormat::Color, dw, dh, left, top, true)
                } else {
                    (format, p.width, p.height, p.left, p.top, false)
                }
            }
        };
        let data = if use_downscale { &self.downscale_buf } else { &self.raster_image.data };
        Some(RasterizedGlyphRef { format, width, height, left, top, data })
    }

    /// Rasterizes a glyph drawn `scale_y` times the font size and additionally
    /// stretched horizontally so its width grows by `scale_x` (double width lines).
    pub fn rasterize_scaled(&mut self, key: GlyphKey, scale_x: f32, scale_y: f32) -> Option<RasterizedGlyph> {
        let view = self.rasterize_scaled_ref(key, scale_x, scale_y)?;
        Some(RasterizedGlyph {
            format: view.format,
            width: view.width,
            height: view.height,
            left: view.left,
            top: view.top,
            data: view.data.to_vec(),
        })
    }
}

fn compute_metrics(face: &Face, px: f32, width_scale: f32, height_scale: f32) -> CellMetrics {
    let font = face.font_ref();
    let metrics = font.metrics(&[]).scale(px);
    let glyph_metrics = font.glyph_metrics(&[]).scale(px);
    let charmap = font.charmap();
    let advance = ['M', '0', ' ']
        .into_iter()
        .map(|c| charmap.map(c))
        .find(|&g| g != 0)
        .map(|g| glyph_metrics.advance_width(g))
        .unwrap_or(metrics.average_width);

    let ascent = metrics.ascent.round();
    let descent = metrics.descent.abs().round();
    let leading = metrics.leading.max(0.0).round();
    let base_width = advance.round().max(1.0);
    let base_height = (ascent + descent + leading).max(1.0);
    let width = (base_width * width_scale).round().max(1.0);
    let height = (base_height * height_scale).round().max(1.0);
    let extra_height = height - base_height;
    let baseline = (ascent + (leading / 2.0).floor() + extra_height * 0.5).round().clamp(0.0, height);
    let thickness = metrics.stroke_size.round().max(1.0);
    let max_pos = (height - thickness).max(0.0);
    let underline = (baseline - metrics.underline_offset).round().clamp(0.0, max_pos);
    let strikeout_offset =
        if metrics.strikeout_offset > 0.0 { metrics.strikeout_offset } else { metrics.x_height / 2.0 };
    let strikeout = (baseline - strikeout_offset).round().clamp(0.0, max_pos);

    CellMetrics {
        width: width as u32,
        height: height as u32,
        baseline: baseline as u32,
        underline_position: underline as u32,
        underline_thickness: thickness as u32,
        strikeout_position: strikeout as u32,
    }
}

/// Box filter downscale for RGBA glyph bitmaps into a reused buffer.
fn downscale_into(
    src: &[u8],
    width: u32,
    height: u32,
    left: i32,
    top: i32,
    scale: f32,
    out: &mut Vec<u8>,
) -> (u32, u32, i32, i32) {
    let (sw, sh) = (width as usize, height as usize);
    let dw = ((sw as f32 * scale).round() as usize).max(1);
    let dh = ((sh as f32 * scale).round() as usize).max(1);
    out.clear();
    out.resize(dw * dh * 4, 0);
    for dy in 0..dh {
        let y0 = dy * sh / dh;
        let y1 = ((dy + 1) * sh / dh).max(y0 + 1).min(sh);
        for dx in 0..dw {
            let x0 = dx * sw / dw;
            let x1 = ((dx + 1) * sw / dw).max(x0 + 1).min(sw);
            let mut sum = [0u32; 4];
            let mut count = 0;
            for y in y0..y1 {
                for x in x0..x1 {
                    let i = (y * sw + x) * 4;
                    let a = u32::from(src[i + 3]);
                    // Weight color by alpha so transparent pixels do not darken edges.
                    for (c, s) in sum.iter_mut().take(3).enumerate() {
                        *s += u32::from(src[i + c]) * a;
                    }
                    sum[3] += a;
                    count += 1;
                }
            }
            let o = (dy * dw + dx) * 4;
            for c in 0..3 {
                out[o + c] = sum[c].checked_div(sum[3]).unwrap_or(0) as u8;
            }
            out[o + 3] = (sum[3] / count) as u8;
        }
    }
    (dw as u32, dh as u32, (left as f32 * scale).round() as i32, (top as f32 * scale).round() as i32)
}

/// Installed families whose default face is monospaced, queried from Core Text
/// descriptor metadata without scanning or reading font files from disk.
#[cfg(target_os = "macos")]
pub fn monospace_families() -> Vec<String> {
    core_text::monospace_families()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loads_system_monospace_and_rasterizes() {
        let mut fonts = FontSystem::new("monospace", 12.0, 1.0).expect("a monospace font is installed");
        let m = fonts.metrics();
        assert!(m.width > 4 && m.height > m.width && m.baseline < m.height);
        let key = fonts.glyph('A', Style::Regular).expect("glyph for A");
        let glyph = fonts.rasterize(key).expect("rasterized A");
        assert_eq!(glyph.format, GlyphFormat::Mask);
        assert_eq!(glyph.data.len(), (glyph.width * glyph.height) as usize);
        assert!(fonts.glyph('中', Style::Regular).is_some() || fonts.glyph('λ', Style::Regular).is_some());
    }

    #[test]
    fn shapes_text_with_byte_clusters() {
        let mut fonts = FontSystem::new("monospace", 12.0, 1.0).unwrap();
        let face = fonts.face_for('a', Style::Regular);
        let mut out = Vec::new();
        fonts.shape(face, "aé=", &mut out);
        assert_eq!(out.first().map(|g| g.cluster), Some(0));
        assert_eq!(out.last().map(|g| g.cluster), Some(3));
        assert!(out.iter().all(|g| g.x_advance > 0.0));
        assert!(fonts.sprite('─').is_some());
        let rtl_face = fonts.face_for('a', Style::Regular);
        fonts.shape_directional(rtl_face, "ab", true, &mut out);
        assert_eq!(out.first().map(|g| g.cluster), Some(1), "right to left glyphs come in visual order");
    }

    fn assert_same_glyph(actual: &RasterizedGlyph, expected: &RasterizedGlyph) {
        assert_eq!(actual.format, expected.format);
        assert_eq!(
            (actual.width, actual.height, actual.left, actual.top),
            (expected.width, expected.height, expected.left, expected.top)
        );
        assert_eq!(actual.data, expected.data);
    }

    fn coverage(glyph: &RasterizedGlyph) -> u64 {
        assert_eq!(glyph.format, GlyphFormat::Mask);
        glyph.data.iter().map(|&alpha| u64::from(alpha)).sum()
    }

    #[test]
    fn thickening_changes_coverage_without_changing_layout() {
        for density in [1.0, 2.0] {
            for hinting in [Hinting::On, Hinting::Off] {
                let mut fonts = FontSystem::new("monospace", 12.0, density).unwrap();
                fonts.set_hinting(hinting);
                let metrics = fonts.metrics();
                let key = fonts.glyph('H', Style::Regular).unwrap();
                let sprite = fonts.sprite('─').unwrap();
                let mut before = Vec::new();
                fonts.shape(key.face, "H amburgefonstiv Il1| 0O8 Жизнь", &mut before);
                for (x, y) in [(1.0, 1.0), (2.0, 1.0), (2.0, 2.0)] {
                    fonts.set_thicken(0.0);
                    let normal = fonts.rasterize_scaled(key, x, y).unwrap();
                    fonts.set_thicken(0.25);
                    let thicker = fonts.rasterize_scaled(key, x, y).unwrap();
                    assert!(coverage(&thicker) > coverage(&normal));
                    assert_eq!(thicker.data.len(), (thicker.width * thicker.height) as usize);
                    assert_eq!(fonts.metrics(), metrics);
                    assert_same_glyph(&fonts.sprite('─').unwrap(), &sprite);
                    let mut after = Vec::new();
                    fonts.shape(key.face, "H amburgefonstiv Il1| 0O8 Жизнь", &mut after);
                    assert_eq!(before, after);
                    fonts.set_thicken(0.0);
                    assert_same_glyph(&fonts.rasterize_scaled(key, x, y).unwrap(), &normal);
                }
            }
        }
    }

    #[test]
    fn thickening_adds_to_synthetic_bold() {
        let mut fonts = FontSystem::new("monospace", 12.0, 1.0).unwrap();
        let key = fonts.glyph('H', Style::Regular).unwrap();
        // Force synthesis on the same face instead of depending on installed bold faces.
        fonts.faces[key.face as usize].embolden = true;
        let bold = fonts.rasterize(key).unwrap();
        fonts.set_thicken(0.25);
        let thicker_bold = fonts.rasterize(key).unwrap();
        assert!(coverage(&thicker_bold) > coverage(&bold));
        fonts.set_thicken(0.0);
        assert_same_glyph(&fonts.rasterize(key).unwrap(), &bold);
        fonts.faces[key.face as usize].embolden = false;
        fonts.set_thicken(1.0);
        assert_same_glyph(&fonts.rasterize(key).unwrap(), &bold);
    }

    #[test]
    fn zero_thickening_preserves_each_style() {
        let mut fonts = FontSystem::new("monospace", 12.0, 1.0).unwrap();
        for style in [Style::Regular, Style::Bold, Style::Italic, Style::BoldItalic] {
            let key = fonts.glyph('H', style).unwrap();
            let original = fonts.rasterize(key).unwrap();
            fonts.set_thicken(0.25);
            assert!(coverage(&fonts.rasterize(key).unwrap()) > coverage(&original));
            fonts.set_thicken(0.0);
            assert_same_glyph(&fonts.rasterize(key).unwrap(), &original);
        }
    }

    #[test]
    fn thickening_setter_bounds_direct_api_inputs() {
        let mut fonts = FontSystem::new("monospace", 12.0, 1.0).unwrap();
        for (input, expected) in [
            (0.25, 0.25_f32),
            (-0.0, 0.0),
            (-1.0, 0.0),
            (2.0, 1.0),
            (f32::NAN, 0.0),
            (f32::INFINITY, 0.0),
            (f32::NEG_INFINITY, 0.0),
        ] {
            fonts.set_thicken(input);
            assert_eq!(fonts.thicken.to_bits(), expected.to_bits());
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn thickening_leaves_color_emoji_unchanged() {
        let mut fonts = FontSystem::new("Apple Color Emoji", 12.0, 1.0).unwrap();
        let key = fonts.glyph('\u{1F600}', Style::Regular).expect("Apple Color Emoji has grinning face");
        let original = fonts.rasterize(key).unwrap();
        assert_eq!(original.format, GlyphFormat::Color);
        fonts.set_thicken(1.0);
        assert_same_glyph(&fonts.rasterize(key).unwrap(), &original);
    }

    #[test]
    fn scaled_glyphs_grow() {
        let mut fonts = FontSystem::new("monospace", 12.0, 1.0).unwrap();
        let key = fonts.glyph('M', Style::Regular).unwrap();
        let normal = fonts.rasterize(key).unwrap();
        let double = fonts.rasterize_scaled(key, 2.0, 2.0).unwrap();
        let wide = fonts.rasterize_scaled(key, 2.0, 1.0).unwrap();
        assert!(double.height >= normal.height * 2 - 2 && double.width >= normal.width * 2 - 2);
        assert!(wide.width >= normal.width * 2 - 2 && wide.height.abs_diff(normal.height) <= 1);
        assert_eq!(fonts.sprite_scaled('█', 2.0, 1.0).unwrap().width, fonts.metrics().width * 2);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn fallback_rasterizes_cjk_emoji_and_symbols() {
        let mut fonts = FontSystem::new("menlo", 12.0, 2.0).expect("case-insensitive Menlo");
        for ch in ['中', 'あ', 'λ', '⏵', '\u{1F525}'] {
            let key = fonts.glyph(ch, Style::Regular).unwrap_or_else(|| panic!("missing glyph for {ch:?}"));
            let bitmap = fonts.rasterize(key).unwrap_or_else(|| panic!("failed to rasterize {ch:?}"));
            assert!(bitmap.width > 0 && bitmap.height > 0, "empty bitmap for {ch:?}");
        }
        let heart = fonts.face_for_cluster('\u{2764}', Some("\u{FE0F}"), Style::Regular);
        assert_ne!(heart, fonts.primary[0], "U+FE0F selects Apple Color Emoji");
    }

    #[test]
    fn cell_scale_adjusts_metrics_and_handles_invalid_values() {
        let mut fonts = FontSystem::new("monospace", 12.0, 1.0).unwrap();
        let natural = fonts.metrics();
        fonts.set_cell_scale(1.25, 1.5);
        let scaled = fonts.metrics();
        assert!(scaled.width > natural.width);
        assert!(scaled.height > natural.height);
        assert!(scaled.baseline >= natural.baseline);
        fonts.set_cell_scale(f32::NAN, f32::INFINITY);
        assert_eq!(fonts.metrics(), natural);
    }
}
