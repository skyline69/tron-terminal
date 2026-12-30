//! GPU renderer.
//!
//! A frame is drawn in up to five steps inside one render pass: images below
//! cell backgrounds, backgrounds and cursor, images below text, text and
//! decorations, images above text. With user shaders configured, the pass
//! renders into a texture that the shader chain then processes.
//!
//! Cell instances are cached per row and rebuilt only for damaged rows. Each row
//! has its own slot in the GPU buffer and only changed rows are written; the
//! slots form a ring, so a scroll moves the ring's start, not the instances.
//!
//! [`TerminalRenderer`] is surface-agnostic and renders directly into any caller
//! [`wgpu::TextureView`]. [`SurfaceRenderer`] (also aliased as [`Renderer`])
//! wraps [`TerminalRenderer`] with OS swapchain presentation for desktop windows.

mod atlas;
#[cfg(feature = "bench")]
#[doc(hidden)]
pub mod bench;
mod cells;
mod compile;
mod images;
mod post;

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Instant;

use tron_core::{Point, Progress, Snapshot};
use tron_font::{CellMetrics, FontSystem};

use cells::CellPipeline;
use compile::Compiler;
use images::{ImagePipeline, Layer};
use post::{Layouts, PostChain, PostUniforms};

pub use images::{
    BackgroundImageData, BackgroundImageFit, ViewportKey, ViewportNamespace, ViewportPlacement, ViewportTexture,
};
pub use post::PostShader;

/// Effects shown only while tron's startup screen runs.
const STARTUP_SHADER: &str = include_str!("startup.wgsl");
/// Compiler chain ids.
const USER_CHAIN: usize = 0;
const STARTUP_CHAIN: usize = 1;

/// What [`TerminalRenderer::poll_shaders`] / [`SurfaceRenderer::poll_shaders`] installed.
#[derive(Debug, Default)]
pub struct InstalledShaders {
    /// A shader chain changed, so the window needs a redraw.
    pub any: bool,
    /// Compile errors of the user's chain, when that chain changed.
    pub user_errors: Option<Vec<String>>,
}

#[derive(Debug, thiserror::Error)]
pub enum RenderError {
    #[error("failed to create surface: {0}")]
    Surface(#[from] wgpu::CreateSurfaceError),
    #[error("no compatible GPU adapter: {0}")]
    Adapter(#[from] wgpu::RequestAdapterError),
    #[error("failed to create GPU device: {0}")]
    Device(#[from] wgpu::RequestDeviceError),
    #[error("the window surface is not supported by the GPU adapter")]
    Unsupported,
}

/// Colors the terminal palette does not cover. sRGB bytes.
#[derive(Clone, Debug, PartialEq)]
pub struct Theme {
    pub cursor_text: Option<[u8; 3]>,
    pub selection_background: [u8; 3],
    pub selection_foreground: Option<[u8; 3]>,
    /// Opacity of the default background.
    pub opacity: f32,
    /// Opacity of the default background while unfocused.
    pub unfocused_opacity: f32,
    /// Content dimming blended toward background while unfocused (0.0 to 0.8).
    pub unfocused_dim: f32,
    /// Draw bold text in ANSI colors 0-7 with the bright variant.
    pub bold_is_bright: bool,
    /// Minimum WCAG contrast ratio between foreground and background (1.0 disables).
    pub minimum_contrast: f32,
}

impl Default for Theme {
    fn default() -> Self {
        Self {
            cursor_text: None,
            selection_background: [0x1f, 0x4a, 0x6b],
            selection_foreground: None,
            opacity: 1.0,
            unfocused_opacity: 1.0,
            unfocused_dim: 0.0,
            bold_is_bright: false,
            minimum_contrast: 1.0,
        }
    }
}

/// Text drawn above the terminal, such as the search bar or IME preedit.
#[derive(Clone, Debug, PartialEq)]
pub struct Overlay {
    /// Viewport position of the first character.
    pub row: usize,
    pub col: usize,
    pub text: String,
    pub fg: [u8; 3],
    pub bg: [u8; 3],
    /// When true, the overlay leaves the pixels behind it untouched instead of painting `bg`.
    pub transparent: bool,
    pub underline: bool,
}

/// A thin glowing line sweeping from `center` to both sides of the window, in
/// physical pixels: two mirrored streaks whose heads are `head` from the center,
/// each with a tail `tail` long that fades out. Parts beyond the window are cut off.
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct GlowLine {
    pub center: f32,
    pub head: f32,
    pub tail: f32,
    pub top: f32,
    /// Height of the bright line, and of the glow under it.
    pub thickness: f32,
    pub glow: f32,
    pub color: [u8; 3],
}

/// A thin bright line with a glow under it, from `left` to `right`, in physical
/// pixels. Brightness runs from `brightness[0]` at the left end to `brightness[1]`
/// at the right, so a streak can have a bright head and a fading tail.
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct Streak {
    pub left: f32,
    pub right: f32,
    pub top: f32,
    pub thickness: f32,
    pub glow: f32,
    pub brightness: [f32; 2],
    pub color: [u8; 3],
    pub alpha: f32,
}

/// The thumb of an overlay scrollbar (macOS style), in physical pixels.
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct Scrollbar {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    pub color: [u8; 3],
    /// Opacity from 0 to 1, lowered while it fades out.
    pub alpha: f32,
}

/// Cells to underline because the pointer hovers a link.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LinkHighlight {
    pub start: Point,
    pub end: Point,
    /// OSC 8 link id. When set, every cell with this id is highlighted.
    pub id: Option<u16>,
}

impl LinkHighlight {
    fn contains(&self, line: i64, col: usize, link: u16) -> bool {
        if let Some(id) = self.id {
            return link == id;
        }
        let point = Point::new(line, col);
        self.start <= point && point <= self.end
    }
}

/// An initialized GPU device, not yet bound to a window.
pub struct Gpu {
    instance: wgpu::Instance,
    adapter: wgpu::Adapter,
    device: wgpu::Device,
    queue: wgpu::Queue,
    pipeline_cache: Option<PipelineCacheFile>,
    /// Set when the device is lost. Shared by every renderer on the device,
    /// since the device has one lost callback.
    device_lost: Option<Arc<AtomicBool>>,
    /// Speculatively compiled `Bgra8Unorm` cell pipeline and post layouts built
    /// off the main thread during `gpu-init`.
    prebuilt: Option<(cells::PrebuiltCells, Layouts)>,
}

impl Clone for Gpu {
    fn clone(&self) -> Self {
        Self {
            instance: self.instance.clone(),
            adapter: self.adapter.clone(),
            device: self.device.clone(),
            queue: self.queue.clone(),
            pipeline_cache: self.pipeline_cache.clone(),
            device_lost: self.device_lost.clone(),
            prebuilt: None,
        }
    }
}

/// Hints macOS to schedule the current thread on efficiency or performance cores.
#[cfg(target_os = "macos")]
pub(crate) fn set_thread_qos(qos_class: u32) {
    unsafe extern "C" {
        fn pthread_set_qos_class_self_np(qos_class: u32, relative_priority: std::ffi::c_int) -> std::ffi::c_int;
    }
    // SAFETY: `pthread_set_qos_class_self_np` operates only on the calling thread.
    let _ = unsafe { pthread_set_qos_class_self_np(qos_class, 0) };
}

#[cfg(not(target_os = "macos"))]
pub(crate) fn set_thread_qos(_qos_class: u32) {}

/// `QOS_CLASS_UTILITY` from `<sys/qos.h>`: schedules work on Apple Silicon E-cores.
pub(crate) const QOS_UTILITY: u32 = 0x11;
/// `QOS_CLASS_BACKGROUND` from `<sys/qos.h>`: lowest-priority maintenance work.
pub(crate) const QOS_BACKGROUND: u32 = 0x09;

/// Compiled pipelines kept on disk, so later launches skip shader compilation.
#[derive(Clone)]
struct PipelineCacheFile {
    cache: wgpu::PipelineCache,
    path: PathBuf,
    /// Whether an existing cache file was loaded from disk at startup.
    loaded_from_disk: bool,
    /// Size of the data last loaded or saved, to skip redundant disk writes.
    saved_len: Arc<AtomicUsize>,
    /// The last save, which holds the cache and with it the device.
    saving: Arc<std::sync::Mutex<Option<std::thread::JoinHandle<()>>>>,
}

impl PipelineCacheFile {
    fn open(device: &wgpu::Device, info: &wgpu::AdapterInfo) -> Option<Self> {
        let key = wgpu::util::pipeline_cache_key(info)?;
        let dir = std::env::var_os("XDG_CACHE_HOME")
            .map(PathBuf::from)
            .filter(|dir| dir.is_absolute())
            .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".cache")))?
            .join("tron");
        let path = dir.join(key);
        let data = std::fs::read(&path).ok();
        let loaded_from_disk = data.as_ref().is_some_and(|d| !d.is_empty());
        // SAFETY: the data was written by `save` from `PipelineCache::get_data` for an
        // adapter with the same cache key; wgpu and the driver validate its header,
        // and `fallback` starts an empty cache when it does not match.
        let cache = unsafe {
            device.create_pipeline_cache(&wgpu::PipelineCacheDescriptor {
                label: Some("tron pipelines"),
                data: data.as_deref(),
                fallback: true,
            })
        };
        Some(Self {
            cache,
            path,
            loaded_from_disk,
            saved_len: Arc::new(AtomicUsize::new(data.map_or(0, |d| d.len()))),
            saving: Arc::new(std::sync::Mutex::new(None)),
        })
    }

    /// Writes the cache on a background thread when it grew.
    fn save(&mut self) {
        // One save at a time: both write the same temporary file.
        self.wait();
        let (cache, path, saved_len) = (self.cache.clone(), self.path.clone(), self.saved_len.clone());
        let spawned = std::thread::Builder::new().name("pipeline-cache".into()).spawn(move || {
            set_thread_qos(QOS_BACKGROUND);
            let Some(data) = cache.get_data() else { return };
            if data.len() == saved_len.load(Ordering::Acquire) {
                return;
            }
            let write = || -> std::io::Result<()> {
                if let Some(dir) = path.parent() {
                    std::fs::create_dir_all(dir)?;
                }
                let temp = path.with_extension("tmp");
                std::fs::write(&temp, &data)?;
                std::fs::rename(&temp, &path)
            };
            match write() {
                Ok(()) => {
                    saved_len.store(data.len(), Ordering::Release);
                    log::debug!("saved pipeline cache to {}", path.display());
                }
                Err(error) => log::debug!("cannot save pipeline cache: {error}"),
            }
        });
        match spawned {
            Ok(thread) => {
                if let Ok(mut guard) = self.saving.lock() {
                    *guard = Some(thread);
                }
            }
            Err(error) => log::debug!("cannot save pipeline cache: {error}"),
        }
    }

    fn wait(&mut self) {
        let handle = self.saving.lock().ok().and_then(|mut g| g.take());
        if let Some(thread) = handle {
            let _ = thread.join();
        }
    }
}

impl Drop for PipelineCacheFile {
    /// A save still running when `main` returns would release the device during
    /// the driver's exit handlers, like the shader compiler (see `compile.rs`).
    fn drop(&mut self) {
        if Arc::strong_count(&self.saving) == 1 {
            self.wait();
        }
    }
}

impl Gpu {
    /// The handles another pipeline, such as the inspector's or `tron-3d`, draws with.
    pub fn handles(&self) -> (&wgpu::Instance, &wgpu::Adapter, &wgpu::Device, &wgpu::Queue) {
        (&self.instance, &self.adapter, &self.device, &self.queue)
    }

    /// Wraps a `wgpu` instance/adapter/device/queue owned by an embedding
    /// application (e.g. an `egui`, Bevy, or multi-pane host).
    pub fn from_external(
        instance: wgpu::Instance,
        adapter: wgpu::Adapter,
        device: wgpu::Device,
        queue: wgpu::Queue,
    ) -> Self {
        Self { instance, adapter, device, queue, pipeline_cache: None, device_lost: None, prebuilt: None }
    }

    /// Opens the GPU. This is the slowest part of startup, so it can run on a
    /// background thread before the window exists.
    pub async fn new() -> Result<Self, RenderError> {
        Self::open(wgpu::InstanceDescriptor {
            backends: wgpu::Backends::PRIMARY,
            ..wgpu::InstanceDescriptor::new_without_display_handle()
        })
        .await
    }

    /// Opens the GPU for a window, falling back to OpenGL where the primary
    /// backends find no adapter, such as on a system without Vulkan drivers.
    /// OpenGL presents only on the display it was opened with, so it takes the
    /// window.
    pub async fn for_window(window: impl wgpu::wgt::WgpuHasDisplayHandle) -> Result<Self, RenderError> {
        match Self::new().await {
            Err(RenderError::Adapter(error)) => {
                log::warn!("no Vulkan adapter ({error}), trying OpenGL");
                Self::open(wgpu::InstanceDescriptor {
                    backends: wgpu::Backends::GL,
                    ..wgpu::InstanceDescriptor::new_with_display_handle(Box::new(window))
                })
                .await
            }
            other => other,
        }
    }

    async fn open(descriptor: wgpu::InstanceDescriptor) -> Result<Self, RenderError> {
        let started = Instant::now();
        let instance = wgpu::Instance::new(descriptor);
        let adapter = instance
            .request_adapter(&wgpu::RequestAdapterOptions {
                power_preference: wgpu::PowerPreference::LowPower,
                force_fallback_adapter: false,
                compatible_surface: None,
                apply_limit_buckets: false,
            })
            .await?;
        log::debug!("gpu init: instance and adapter after {:?}", started.elapsed());
        let info = adapter.get_info();
        log::info!("GPU: {} ({:?}, {})", info.name, info.backend, info.driver);
        let optional = wgpu::Features::PIPELINE_CACHE
            | wgpu::Features::VULKAN_EXTERNAL_MEMORY_FD
            | wgpu::Features::VULKAN_EXTERNAL_MEMORY_DMA_BUF;
        let required_features = adapter.features() & optional;
        let (device, queue) = adapter
            .request_device(&wgpu::DeviceDescriptor {
                label: Some("tron"),
                required_features,
                required_limits: wgpu::Limits::downlevel_defaults().using_resolution(adapter.limits()),
                experimental_features: wgpu::ExperimentalFeatures::disabled(),
                memory_hints: wgpu::MemoryHints::MemoryUsage,
                trace: wgpu::Trace::Off,
            })
            .await?;
        log::debug!("gpu init: device after {:?}", started.elapsed());
        let pipeline_cache = if required_features.contains(wgpu::Features::PIPELINE_CACHE) {
            PipelineCacheFile::open(&device, &info)
        } else {
            None
        };
        // Pre-compile the preferred `Bgra8Unorm` cell pipeline and post layouts on
        // this background thread while the main thread creates the window and loads fonts.
        let cache_ref = pipeline_cache.as_ref().map(|c| &c.cache);
        let prebuilt_format = wgpu::TextureFormat::Bgra8Unorm;
        let prebuilt = Some((
            CellPipeline::prebuild(&device, prebuilt_format, cache_ref),
            Layouts::new(&device, prebuilt_format, cache_ref),
        ));
        Ok(Self { instance, adapter, device, queue, pipeline_cache, device_lost: None, prebuilt })
    }
}

/// What the inspector shows about the renderer and the GPU.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RenderStats {
    pub backend: String,
    pub adapter: String,
    pub driver: String,
    pub format: String,
    pub present_mode: String,
    pub alpha_mode: String,
    pub surface: (u32, u32),
    /// Quads in the frame, and how many of them are backgrounds and the cursor.
    pub quads: (usize, usize),
    pub image_quads: usize,
    /// Size in pixels and rows taken of the mask and the color glyph atlas.
    pub atlases: [(u32, u32); 2],
    pub glyphs: usize,
    pub shaped_runs: usize,
    pub cached_rows: usize,
    /// Shader passes of the user's chain, and of the startup screen's.
    pub post_passes: usize,
    pub startup_passes: usize,
    pub animated: bool,
    pub device_lost: bool,
}

/// Everything besides the uploaded cells that the terminal drawn into a shader
/// chain's input texture depends on. While it stays the same, the texture is reused.
#[derive(Copy, Clone, PartialEq, Eq)]
struct TerminalKey {
    size: (u32, u32),
    /// Target revisions of the user and startup chains: installing a compiled chain
    /// or resizing replaces the input texture with an empty one.
    chains: (u64, u64),
    clear: [u64; 4],
    background_image: u64,
}

/// Everything besides the uploaded cells that a presented frame depends on while
/// no shader animates and no image is shown. While it stays the same, presenting
/// again would show the same pixels, and only make the compositor redraw the window.
#[derive(Copy, Clone, PartialEq, Eq)]
struct PresentedKey {
    size: (u32, u32),
    chains: (u64, u64),
    clear: [u64; 4],
    focused: bool,
    /// The progress, which shaders may read.
    progress: [u32; 2],
    background_image: u64,
}

struct StagedFrame {
    viewport: [f32; 2],
    clear: wgpu::Color,
    alpha: f32,
    progress: f32,
    progress_state: u32,
    bg_gen: u64,
    images_changed: bool,
    pending_change: bool,
}

/// Surface-agnostic GPU terminal renderer.
///
/// Renders terminal cells, Kitty/Sixel images, [`ViewportTexture`] slots, and
/// optional WGSL post-processing shaders into any caller-owned [`wgpu::TextureView`].
pub struct TerminalRenderer {
    instance: wgpu::Instance,
    adapter: wgpu::Adapter,
    device: wgpu::Device,
    queue: wgpu::Queue,
    format: wgpu::TextureFormat,
    width: u32,
    height: u32,
    srgb_output: bool,
    cells: CellPipeline,
    /// Space above the top padding covered by window decorations, such as a
    /// transparent macOS title bar. The cells' padding includes it at the top only.
    top_inset: f32,
    /// Configured physical padding without `top_inset` or grid centering offset.
    base_padding: [f32; 2],
    /// Split remainder pixels evenly across opposite edges around the cell grid.
    center_grid: bool,
    /// Temporary snap override after submit/reset keys.
    cursor_snap_forced: bool,
    /// What the terminal was last drawn into a shader chain's input texture with,
    /// see [`TerminalKey`]. `None` when it was drawn to the surface.
    drawn_terminal: Option<TerminalKey>,
    /// Lazily initialized on first Kitty/Sixel/background/viewport image use to speed up cold startup.
    images: Option<ImagePipeline>,
    post: PostChain,
    /// The startup screen's own chain, after the user's shaders.
    startup: PostChain,
    startup_scene: u32,
    startup_params: [f32; 4],
    startup_frame: u32,
    theme: Theme,
    background: [u8; 3],
    focused: bool,
    started: Instant,
    post_frame: u32,
    /// Cursor rectangle of the last rendered frame and the one before its last change.
    cursor: [f32; 4],
    previous_cursor: [f32; 4],
    /// Seconds since `started` when the cursor rectangle last changed.
    cursor_change_time: f32,
    /// Whether a frame drawn once cursor shaders finished animating is presented:
    /// the effect's last image, which stays until the cursor moves again.
    cursor_settled: bool,
    /// Value of `time` when the target or cell size last changed.
    resized_at: f32,
    pipeline_cache: Option<PipelineCacheFile>,
    device_lost: Arc<AtomicBool>,
    compiler: Compiler,
    /// The startup screen's shader was requested.
    startup_enabled: bool,
    progress: Progress,
}

impl TerminalRenderer {
    /// Creates a surface-agnostic renderer targeting textures of `format`.
    /// `padding` is in physical pixels.
    pub fn new(
        gpu: Gpu,
        format: wgpu::TextureFormat,
        width: u32,
        height: u32,
        metrics: CellMetrics,
        padding: [f32; 2],
        theme: Theme,
    ) -> Self {
        let started = Instant::now();
        let (width, height) = (width.max(1), height.max(1));
        let Gpu { instance, adapter, device, queue, mut pipeline_cache, device_lost, prebuilt } = gpu;
        let cache = pipeline_cache.as_ref().map(|c| &c.cache);
        let device_lost = device_lost.unwrap_or_else(|| {
            let lost = Arc::new(AtomicBool::new(false));
            let flag = lost.clone();
            device.set_device_lost_callback(move |reason, message| {
                log::error!("GPU device lost ({reason:?}): {message}");
                flag.store(true, Ordering::Release);
            });
            lost
        });

        let effective = centered_padding(width, height, metrics, padding, 0.0, true);
        let (cells, layouts) = match prebuilt {
            Some((pre_cells, pre_layouts)) if pre_cells.format == format => {
                (CellPipeline::from_prebuilt(&device, pre_cells, metrics, effective), pre_layouts)
            }
            _ => (CellPipeline::new(&device, format, metrics, effective, cache), Layouts::new(&device, format, cache)),
        };
        log::debug!("gpu init: cell pipeline after {:?}", started.elapsed());
        let post = PostChain::new(&device, &layouts);
        let startup = PostChain::new(&device, &layouts);
        let compiler = Compiler::new(device.clone(), layouts);
        log::debug!("gpu init: post chain after {:?}", started.elapsed());
        if let Some(cache) = &mut pipeline_cache
            && !cache.loaded_from_disk
        {
            cache.save();
        }

        Self {
            top_inset: 0.0,
            base_padding: padding,
            center_grid: true,
            cursor_snap_forced: false,
            drawn_terminal: None,
            srgb_output: format.is_srgb(),
            instance,
            adapter,
            device,
            queue,
            format,
            width,
            height,
            cells,
            images: None,
            post,
            startup,
            startup_scene: 0,
            startup_params: [0.0; 4],
            startup_frame: 0,
            theme,
            background: [0; 3],
            focused: true,
            started: Instant::now(),
            post_frame: 0,
            cursor: [0.0; 4],
            previous_cursor: [0.0; 4],
            cursor_change_time: -1.0e6,
            cursor_settled: true,
            resized_at: -1.0e6,
            pipeline_cache,
            device_lost,
            compiler,
            startup_enabled: false,
            progress: Progress::Hidden,
        }
    }

    /// Returns a shareable handle to this renderer's GPU device.
    pub fn gpu(&self) -> Gpu {
        Gpu {
            instance: self.instance.clone(),
            adapter: self.adapter.clone(),
            device: self.device.clone(),
            queue: self.queue.clone(),
            pipeline_cache: self.pipeline_cache.clone(),
            device_lost: Some(self.device_lost.clone()),
            prebuilt: None,
        }
    }

    pub fn format(&self) -> wgpu::TextureFormat {
        self.format
    }

    pub fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    fn ensure_images(&mut self) -> &mut ImagePipeline {
        let device = &self.device;
        let format = self.format;
        let cache = self.pipeline_cache.as_ref().map(|c| &c.cache);
        self.images.get_or_insert_with(|| ImagePipeline::new(device, format, cache))
    }

    /// Binds or removes an offscreen/external GPU texture (e.g. from `tron-3d`
    /// or `DMA-BUF`/`IOSurface`) for a [`ViewportKey`] slot.
    pub fn set_viewport_texture(&mut self, key: ViewportKey, texture: Option<ViewportTexture>) -> bool {
        if texture.is_none() && self.images.is_none() {
            return false;
        }
        let device = self.device.clone();
        let changed = self.ensure_images().set_viewport_texture(&device, key, texture);
        if changed {
            self.drawn_terminal = None;
        }
        changed
    }

    /// Updates the cell-anchored placements for offscreen/external GPU textures.
    pub fn set_viewport_placements(&mut self, placements: Vec<ViewportPlacement>) -> bool {
        if placements.is_empty() && self.images.is_none() {
            return false;
        }
        let changed = self.ensure_images().set_viewport_placements(placements);
        if changed {
            self.drawn_terminal = None;
        }
        changed
    }

    pub fn stats(&self) -> RenderStats {
        self.stats_with_surface("Offscreen", "PreMultiplied")
    }

    fn stats_with_surface(&self, present_mode: &str, alpha_mode: &str) -> RenderStats {
        let info = self.adapter.get_info();
        RenderStats {
            backend: info.backend.to_string(),
            adapter: info.name.clone(),
            driver: match info.driver_info.is_empty() {
                true => info.driver.clone(),
                false => format!("{} ({})", info.driver, info.driver_info),
            },
            format: format!("{:?}", self.format),
            present_mode: present_mode.to_owned(),
            alpha_mode: alpha_mode.to_owned(),
            surface: (self.width, self.height),
            quads: self.cells.instances(),
            image_quads: self.images.as_ref().map_or(0, ImagePipeline::instances),
            atlases: self.cells.atlases(),
            glyphs: self.cells.caches().0,
            shaped_runs: self.cells.caches().1,
            cached_rows: self.cells.caches().2,
            post_passes: self.post.passes(),
            startup_passes: self.startup.passes(),
            animated: self.is_animated(),
            device_lost: self.is_device_lost(),
        }
    }

    pub fn is_device_lost(&self) -> bool {
        self.device_lost.load(Ordering::Acquire)
    }

    /// Cursor rectangle of the last frame in pixels: x, y, width, height.
    pub fn cursor_rect(&self) -> [f32; 4] {
        self.cells.cursor_rect()
    }

    /// Hides the cursor, for blinking.
    pub fn set_cursor_hidden(&mut self, hidden: bool) {
        self.cells.set_cursor_hidden(hidden);
    }

    pub fn set_cursor_alpha(&mut self, alpha: f32) {
        self.cells.set_cursor_alpha(alpha);
    }

    pub fn set_cursor_style(&mut self, smooth_ms: u32, beam_width: f32, underline_height: f32) {
        self.cells.set_cursor_style(smooth_ms, beam_width, underline_height);
    }

    pub fn set_cursor_snap_forced(&mut self, forced: bool) {
        self.cursor_snap_forced = forced;
    }

    pub fn set_center_grid(&mut self, enabled: bool) {
        if enabled != self.center_grid {
            self.center_grid = enabled;
            self.cells.set_padding(self.effective_padding(self.cells.metrics()));
        }
    }

    /// Physical pixel origin of cell `(0, 0)` including `top_inset` and grid centering.
    pub fn content_origin(&self) -> [f32; 2] {
        self.cells.padding()
    }

    pub fn set_link_highlight(&mut self, highlight: Option<LinkHighlight>) {
        self.cells.set_link_highlight(highlight);
    }

    pub fn set_overlays(&mut self, overlays: Vec<Overlay>) {
        self.cells.set_overlays(overlays);
    }

    /// Reorders right-to-left text for display. On by default.
    pub fn set_bidi(&mut self, enabled: bool) {
        self.cells.set_bidi(enabled);
    }

    /// Visual bell flash strength for the next frame, 0 to 1.
    pub fn set_flash(&mut self, strength: f32) {
        self.cells.set_flash(strength);
    }

    /// Overlay scrollbar thumb drawn above the terminal, `None` to hide it.
    pub fn set_scrollbar(&mut self, scrollbar: Option<Scrollbar>) {
        self.cells.set_scrollbar(scrollbar);
    }

    /// Glowing line drawn above the terminal, `None` to hide it.
    pub fn set_glow_line(&mut self, line: Option<GlowLine>) {
        self.cells.set_glow_line(line);
    }

    /// Streaks of the progress bar drawn above the terminal, none to hide it.
    pub fn set_progress_bar(&mut self, streaks: &[Streak]) {
        self.cells.set_progress_bar(streaks);
    }

    /// Glyphs that appear in the next frames fade in over `ms` milliseconds while
    /// `allowed`, except when much of the screen changes at once.
    pub fn set_fade_in(&mut self, ms: u32, allowed: bool) {
        self.cells.set_fade_in(ms, allowed);
    }

    /// The progress a program reports, for shaders.
    pub fn set_progress(&mut self, progress: Progress) {
        self.progress = progress;
    }

    fn progress_uniforms(&self) -> (f32, u32) {
        let (state, value) = match self.progress {
            Progress::Hidden => (0, None),
            Progress::Normal(value) => (1, Some(value)),
            Progress::Error(value) => (2, value),
            Progress::Indeterminate => (3, None),
            Progress::Paused(value) => (4, value),
        };
        (f32::from(value.unwrap_or(0)) / 100.0, state)
    }

    fn clock_ms(&self) -> u32 {
        // Wraps after 49 days; fades compare clock values with wrapping subtraction.
        self.started.elapsed().as_millis() as u32
    }

    /// How strongly text fades out at the top and bottom edges of the grid, 0 to 1
    /// each, for content cut off there.
    pub fn set_edge_fade(&mut self, top: f32, bottom: f32) {
        self.cells.set_edge_fade(top, bottom);
    }

    pub fn set_exit_marks(&mut self, enabled: bool) {
        self.cells.set_exit_marks(enabled);
    }

    pub fn set_command_dividers(&mut self, enabled: bool) {
        self.cells.set_command_dividers(enabled);
    }

    pub fn set_command_highlight(&mut self, enabled: bool) {
        self.cells.set_command_highlight(enabled);
    }

    pub fn set_search_highlights(
        &mut self,
        highlights: Vec<tron_core::SelectionRange>,
        current: Option<tron_core::SelectionRange>,
    ) {
        self.cells.set_search_highlights(highlights, current);
    }

    pub fn trigger_jump_pulse(&mut self, line: i64, cols: Option<(usize, usize)>) {
        self.cells.trigger_jump_pulse(line, cols);
    }

    pub fn set_secure_input(&mut self, active: bool, card: Option<(usize, usize, usize, usize)>) {
        self.cells.set_secure_input(active, card);
    }

    pub fn set_background_image(&mut self, image: Option<BackgroundImageData>) {
        if image.is_none() && self.images.is_none() {
            return;
        }
        let device = self.device.clone();
        let queue = self.queue.clone();
        let srgb = self.srgb_output;
        self.ensure_images().set_background(&device, &queue, image, srgb);
        self.drawn_terminal = None;
    }

    /// Releases transient GPU render targets and CPU row/shape caches while
    /// hidden, reclaiming VRAM and heap RAM.
    pub fn set_occluded(&mut self, occluded: bool) {
        if occluded {
            self.post.release_targets();
            self.startup.release_targets();
            self.cells.trim_caches();
            self.drawn_terminal = None;
        }
    }

    /// Resizes the logical render target in physical pixels. Returns whether the size changed.
    pub fn resize(&mut self, width: u32, height: u32) -> bool {
        let (width, height) = (width.max(1), height.max(1));
        if width == self.width && height == self.height {
            return false;
        }
        let old_grid = self.grid_size();
        self.resized_at = self.started.elapsed().as_secs_f32();
        self.width = width;
        self.height = height;
        self.cells.set_padding(self.effective_padding(self.cells.metrics()));
        // Sub-cell pixel changes move the grid via `u.grid` without rebuilding rows or
        // wiping `row_cache`; post/startup targets resize lazily on the next render.
        if self.grid_size() != old_grid {
            self.cells.invalidate();
        }
        true
    }

    fn effective_padding(&self, metrics: CellMetrics) -> [f32; 2] {
        centered_padding(self.width, self.height, metrics, self.base_padding, self.top_inset, self.center_grid)
    }

    /// Grid size in cells that fits the current render target.
    pub fn grid_size(&self) -> (usize, usize) {
        let m = self.cells.metrics();
        let usable_w = (self.width as f32 - 2.0 * self.base_padding[0]).max(0.0);
        let usable_h = (self.height as f32 - 2.0 * self.base_padding[1] - self.top_inset).max(0.0);
        (((usable_w / m.width as f32) as usize).max(1), ((usable_h / m.height as f32) as usize).max(1))
    }

    /// Sets the padding around the grid, and the extra space at the top covered by
    /// window decorations. Both in physical pixels.
    pub fn set_padding(&mut self, padding: [f32; 2], top_inset: f32) {
        self.base_padding = padding;
        self.top_inset = top_inset;
        self.cells.set_padding(self.effective_padding(self.cells.metrics()));
    }

    /// Viewport cell under a pixel position, clamped to the grid.
    pub fn cell_at(&self, x: f64, y: f64) -> (usize, usize) {
        let m = self.cells.metrics();
        let padding = self.cells.padding();
        let (cols, rows) = self.grid_size();
        let col = ((x as f32 - padding[0]) / m.width as f32).max(0.0) as usize;
        let row = ((y as f32 - padding[1] - self.cells.scroll_offset()) / m.height as f32).max(0.0) as usize;
        (row.min(rows - 1), col.min(cols - 1))
    }

    /// Draws the grid `pixels` lower, between none and one cell down, so the
    /// viewport can sit between two lines. The snapshot then needs its overscan row.
    pub fn set_scroll_offset(&mut self, pixels: f32) {
        self.cells.set_scroll_offset(pixels);
    }

    /// Height of one cell in physical pixels.
    pub fn cell_height(&self) -> f32 {
        self.cells.metrics().height as f32
    }

    /// Call after the font size, font or scale factor changed.
    pub fn set_metrics(&mut self, metrics: CellMetrics, padding: [f32; 2]) {
        self.base_padding = padding;
        let effective = self.effective_padding(metrics);
        self.cells.set_metrics(&self.device, metrics, effective);
        self.resized_at = self.started.elapsed().as_secs_f32();
    }

    /// Colors and opacity the renderer draws with.
    pub fn theme(&self) -> &Theme {
        &self.theme
    }

    pub fn set_theme(&mut self, theme: Theme) -> bool {
        if theme != self.theme {
            self.theme = theme;
            self.cells.invalidate();
            true
        } else {
            false
        }
    }

    /// Replaces the post-processing chain once its shaders compiled in the
    /// background; see [`Self::poll_shaders`]. The current chain keeps drawing
    /// until then. `animation`: `Some(true)` always redraw, `Some(false)` never, `None` auto.
    pub fn set_shaders(&mut self, shaders: &[PostShader], animation: Option<bool>) {
        self.post.resize(&self.device, self.width, self.height);
        self.post.request(&self.device, &self.compiler, USER_CHAIN, shaders, animation);
    }

    /// Loads or unloads the startup screen's shader. Loading finishes in the background.
    pub fn set_startup_shader(&mut self, enabled: bool) -> bool {
        if enabled == self.startup_enabled {
            return enabled;
        }
        self.startup_enabled = enabled;
        let shaders: Vec<PostShader> = if enabled {
            vec![PostShader { name: "startup".into(), source: STARTUP_SHADER.into() }]
        } else {
            Vec::new()
        };
        self.startup.resize(&self.device, self.width, self.height);
        self.startup.request(&self.device, &self.compiler, STARTUP_CHAIN, &shaders, Some(true));
        enabled
    }

    /// Called from the compiler thread when compiled shaders are ready for
    /// [`Self::poll_shaders`].
    pub fn set_shader_notify(&self, notify: impl Fn() + Send + 'static) {
        self.compiler.set_notify(notify);
    }

    /// Compiles shaders in the background ahead of use, so they switch instantly later.
    pub fn warm_shaders(&self, shaders: Vec<PostShader>) {
        self.compiler.warm(shaders);
    }

    /// Installs shader chains that finished compiling.
    pub fn poll_shaders(&mut self) -> InstalledShaders {
        let mut installed = InstalledShaders::default();
        for compiled in self.compiler.take_results() {
            let id = compiled.chain;
            let chain = if id == STARTUP_CHAIN { &mut self.startup } else { &mut self.post };
            let Some(errors) = chain.apply(&self.device, compiled) else { continue };
            installed.any = true;
            if id == STARTUP_CHAIN {
                self.startup_frame = 0;
                for error in errors {
                    log::error!("{error}");
                }
            } else {
                self.post_frame = 0;
                installed.user_errors = Some(errors);
            }
            if let Some(cache) = &mut self.pipeline_cache {
                cache.save();
            }
        }
        installed
    }

    /// Scene and parameters for the startup screen's shader.
    pub fn set_startup_params(&mut self, scene: u32, params: [f32; 4]) {
        self.startup_scene = scene;
        self.startup_params = params;
    }

    pub fn startup_params(&self) -> (u32, [f32; 4]) {
        (self.startup_scene, self.startup_params)
    }

    /// Whether frames should be drawn continuously for shader animation.
    pub fn is_animated(&self) -> bool {
        self.has_ambient_animation() || self.has_smooth_animation()
    }

    /// Whether a user shader animates continuously, like a background. These
    /// animations can run below the display's refresh rate.
    pub fn has_ambient_animation(&self) -> bool {
        self.post.is_animated() || (self.post.uses_progress() && self.progress != Progress::Hidden)
    }

    /// Whether an animation needs every display frame: the startup screen's shader,
    /// a cursor shader until it drew its final image after the cursor moved, or
    /// glyphs fading in.
    pub fn has_smooth_animation(&self) -> bool {
        self.startup.is_animated()
            || (self.post.uses_cursor_motion() && !self.cursor_settled)
            || self.cells.is_fading()
            || self.cells.is_animating()
    }

    /// Next instant SGR blink (`5`/`6`) toggles visibility, if any visible cell blinks.
    pub fn next_blink_wake(&self, now: Instant) -> Option<Instant> {
        self.cells.next_blink_wake(now)
    }

    /// Builds the frame from a terminal snapshot.
    pub fn prepare(&mut self, snapshot: &Snapshot, fonts: &mut FontSystem, focused: bool) {
        let viewport = [self.width as f32, self.height as f32];
        self.focused = focused;
        self.background = snapshot.palette.background;
        self.cells.set_clock(self.clock_ms());
        let resized = self.started.elapsed().as_secs_f32() - self.resized_at < 0.3;
        self.cells.set_cursor_snap(resized || self.cursor_snap_forced);
        self.cells.prepare(
            &self.device,
            &self.queue,
            snapshot,
            fonts,
            &self.theme,
            focused,
            self.srgb_output,
            viewport,
        );
        if self.images.is_some() || !snapshot.placements.is_empty() {
            let padding = self.cells.padding();
            let metrics = self.cells.metrics();
            let scroll = self.cells.scroll_offset();
            let device = self.device.clone();
            let queue = self.queue.clone();
            let srgb = self.srgb_output;
            self.ensure_images().prepare(&device, &queue, snapshot, metrics, [padding[0], padding[1] + scroll], srgb);
        }
    }

    fn stage_frame(&mut self) -> StagedFrame {
        let viewport = [self.width as f32, self.height as f32];
        self.cells.set_clock(self.clock_ms());
        let cells_dirty = self.cells.has_pending_upload();
        let images_changed =
            self.images.as_mut().is_some_and(|images| images.upload_instances(&self.device, &self.queue, viewport));
        let pending_change = cells_dirty || images_changed;

        let background = cells::to_rgba(self.background, self.srgb_output);
        let alpha = if self.focused { self.theme.opacity } else { self.theme.unfocused_opacity }.clamp(0.0, 1.0);
        let clear = wgpu::Color {
            r: f64::from(background[0] * alpha),
            g: f64::from(background[1] * alpha),
            b: f64::from(background[2] * alpha),
            a: f64::from(alpha),
        };
        let (progress, progress_state) = self.progress_uniforms();
        let bg_gen = self.images.as_ref().map_or(0, ImagePipeline::background_generation);
        StagedFrame { viewport, clear, alpha, progress, progress_state, bg_gen, images_changed, pending_change }
    }

    fn encode_frame(
        &mut self,
        encoder: &mut wgpu::CommandEncoder,
        target_view: &wgpu::TextureView,
        copy_dst_texture: Option<&wgpu::Texture>,
        staged: &StagedFrame,
    ) {
        self.post.resize(&self.device, self.width, self.height);
        self.startup.resize(&self.device, self.width, self.height);
        let cells_changed = self.cells.upload(&self.device, &self.queue);
        let content_changed = cells_changed || staged.images_changed;
        // A shader chain keeps the rendered terminal in its input texture. When only an
        // animation moved, the shaders run on it again instead of every glyph being drawn.
        let chain = [&self.post, &self.startup].into_iter().find(|chain| chain.is_active());
        let key = chain.filter(|chain| chain.keeps_input()).map(|_| TerminalKey {
            size: (self.width, self.height),
            chains: (self.post.targets_revision(), self.startup.targets_revision()),
            clear: [staged.clear.r, staged.clear.g, staged.clear.b, staged.clear.a].map(f64::to_bits),
            background_image: staged.bg_gen,
        });
        let reuse = key.is_some() && key == self.drawn_terminal && !content_changed;
        self.drawn_terminal = key;
        if !reuse {
            let target = self.post.input_view().or(self.startup.input_view()).unwrap_or(target_view);
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("terminal"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: target,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations { load: wgpu::LoadOp::Clear(staged.clear), store: wgpu::StoreOp::Store },
                })],
                ..Default::default()
            });
            if let Some(images) = &self.images {
                images.draw_background(&mut pass);
                images.draw(&mut pass, Layer::BelowBackground);
            }
            self.cells.draw_backgrounds(&mut pass);
            if let Some(images) = &self.images {
                images.draw(&mut pass, Layer::BelowText);
            }
            self.cells.draw_text(&mut pass);
            if let Some(images) = &self.images {
                images.draw(&mut pass, Layer::AboveText);
            }
        }
        let time = self.started.elapsed().as_secs_f32();
        let cursor = self.cells.cursor_rect();
        if cursor != self.cursor {
            // The grid reflowing on a resize, and the shell redrawing its prompt right
            // after, move the cursor too. Cursor shaders should not fire for that.
            const RESIZE_QUIET: f32 = 0.3;
            if time - self.resized_at < RESIZE_QUIET {
                self.previous_cursor = cursor;
            } else {
                self.previous_cursor = self.cursor;
                self.cursor_change_time = time;
            }
            self.cursor = cursor;
        }
        self.cursor_settled = time - self.cursor_change_time >= self.post.cursor_duration();
        if self.post.is_active() || self.startup.is_active() {
            let m = self.cells.metrics();
            let mut uniforms = PostUniforms {
                resolution: staged.viewport,
                time,
                frame: self.post_frame,
                cursor,
                cell_size: [m.width as f32, m.height as f32],
                focused: if self.focused { 1.0 } else { 0.0 },
                _padding: 0.0,
                background: [
                    staged.clear.r as f32,
                    staged.clear.g as f32,
                    staged.clear.b as f32,
                    staged.clear.a as f32,
                ],
                previous_cursor: self.previous_cursor,
                cursor_change_time: self.cursor_change_time,
                scene: 0,
                progress: staged.progress,
                progress_state: staged.progress_state,
                params: [0.0; 4],
            };
            if self.post.is_active() {
                let to_target = !self.startup.is_active();
                let output = self.startup.input_view().unwrap_or(target_view);
                let copy_dst = to_target.then_some(copy_dst_texture).flatten();
                self.post.run(&self.queue, encoder, output, copy_dst, &uniforms, reuse);
                self.post_frame = self.post_frame.wrapping_add(1);
            }
            if self.startup.is_active() {
                let startup_reuse = !self.post.is_active() && reuse;
                uniforms.frame = self.startup_frame;
                uniforms.scene = self.startup_scene;
                uniforms.params = self.startup_params;
                self.startup.run(&self.queue, encoder, target_view, copy_dst_texture, &uniforms, startup_reuse);
                self.startup_frame = self.startup_frame.wrapping_add(1);
            }
        }
    }

    /// Encodes the prepared terminal frame (plus any active post-processing chain)
    /// into a caller-provided [`wgpu::TextureView`].
    ///
    /// Pass `copy_dst_texture` if the target texture has `COPY_DST` usage and a
    /// post-processing shader reads `previous(uv)` history directly from the target.
    pub fn render_to_view(
        &mut self,
        encoder: &mut wgpu::CommandEncoder,
        target: &wgpu::TextureView,
        copy_dst_texture: Option<&wgpu::Texture>,
    ) {
        let staged = self.stage_frame();
        self.encode_frame(encoder, target, copy_dst_texture, &staged);
    }
}

/// Swapchain-backed window renderer wrapping [`TerminalRenderer`].
pub struct SurfaceRenderer {
    inner: TerminalRenderer,
    surface: wgpu::Surface<'static>,
    config: wgpu::SurfaceConfiguration,
    /// What the frame on screen was presented with. `None` when it is unknown, like
    /// after the surface was configured, which discards the presented contents.
    presented: Option<PresentedKey>,
    /// True on compositors that retain the last committed buffer (macOS Core Animation,
    /// Linux Wayland), allowing unchanged frames to skip presenting.
    keeps_presented_frame: bool,
    /// True when the surface supports `COPY_DST` for direct history blits.
    surface_copy_dst: bool,
    capture: Option<PathBuf>,
    /// Alpha modes the surface supports.
    alpha_modes: Vec<wgpu::CompositeAlphaMode>,
    /// Present modes the surface supports.
    present_modes: Vec<wgpu::PresentMode>,
    /// `[window] vsync`: wait for the display's refresh when presenting.
    vsync: bool,
    /// The GPU has not finished the last submitted frame.
    gpu_busy: Arc<AtomicBool>,
    /// Last `CAMetalLayer.isOpaque` value set dynamically for effective opacity.
    #[cfg(target_os = "macos")]
    layer_opaque: Option<bool>,
}

/// Backwards-compatible alias for [`SurfaceRenderer`].
pub type Renderer = SurfaceRenderer;

/// Runs `f` with the Metal layer behind a surface.
#[cfg(target_os = "macos")]
fn metal_layer(surface: &wgpu::Surface<'_>, f: impl FnOnce(&objc2_quartz_core::CAMetalLayer)) {
    // SAFETY: the layer is only configured here, never released or replaced.
    match unsafe { surface.as_hal::<wgpu::hal::api::Metal>() } {
        Some(surface) => f(&surface.render_layer().lock()),
        None => log::debug!("surface has no Metal layer"),
    }
}

/// Whether the window keeps showing the last presented frame until the next one.
/// Core Animation and Wayland compositors keep committed buffers; uncomposited
/// X11 servers do not and ask for a redraw when an uncovered window shows again.
fn keeps_presented_frame() -> bool {
    #[cfg(target_os = "macos")]
    {
        true
    }
    #[cfg(not(target_os = "macos"))]
    {
        std::env::var_os("WAYLAND_DISPLAY").is_some()
    }
}

/// Mailbox where available: frames are paced by tron, never blocking on vsync.
#[cfg(not(target_os = "macos"))]
fn unsynced_mode(modes: &[wgpu::PresentMode]) -> wgpu::PresentMode {
    if modes.contains(&wgpu::PresentMode::Mailbox) { wgpu::PresentMode::Mailbox } else { wgpu::PresentMode::Fifo }
}

/// Metal has no Mailbox. With Fifo, getting the next drawable blocks the main
/// thread until the display's next refresh, which stalls input and live resizing
/// by up to a frame. Immediate turns display sync off; windows still go through
/// the compositor, so frames do not tear, and tron paces them to the display.
#[cfg(target_os = "macos")]
fn unsynced_mode(modes: &[wgpu::PresentMode]) -> wgpu::PresentMode {
    if modes.contains(&wgpu::PresentMode::Immediate) { wgpu::PresentMode::Immediate } else { wgpu::PresentMode::Fifo }
}

/// `vsync`: Fifo, which every surface supports. Presenting then waits for the
/// display's next refresh, which caps the frame rate to it and never tears, at
/// the cost of blocking the main thread while it waits.
fn present_mode(modes: &[wgpu::PresentMode], vsync: bool) -> wgpu::PresentMode {
    match vsync {
        true if modes.contains(&wgpu::PresentMode::Fifo) => wgpu::PresentMode::Fifo,
        _ => unsynced_mode(modes),
    }
}

fn centered_padding(
    width: u32,
    height: u32,
    metrics: CellMetrics,
    base_padding: [f32; 2],
    top_inset: f32,
    center: bool,
) -> [f32; 2] {
    if !center {
        return [base_padding[0], base_padding[1] + top_inset];
    }
    let usable_w = (width as f32 - 2.0 * base_padding[0]).max(0.0);
    let usable_h = (height as f32 - 2.0 * base_padding[1] - top_inset).max(0.0);
    let cols = ((usable_w / metrics.width as f32) as usize).max(1);
    let rows = ((usable_h / metrics.height as f32) as usize).max(1);
    let extra_x = ((usable_w - cols as f32 * metrics.width as f32) * 0.5).max(0.0).floor();
    let extra_y = ((usable_h - rows as f32 * metrics.height as f32) * 0.5).max(0.0).floor();
    [base_padding[0] + extra_x, base_padding[1] + top_inset + extra_y]
}

/// Premultiplied output whenever possible, so opacity can change at runtime.
#[cfg(not(target_os = "macos"))]
fn alpha_mode(modes: &[wgpu::CompositeAlphaMode], _opacity: f32) -> wgpu::CompositeAlphaMode {
    [wgpu::CompositeAlphaMode::PreMultiplied, wgpu::CompositeAlphaMode::Opaque]
        .into_iter()
        .find(|mode| modes.contains(mode))
        .unwrap_or(modes[0])
}

/// Metal offers Opaque and PostMultiplied. PostMultiplied only marks the layer
/// non-opaque, and Core Animation composites it as premultiplied, which matches
/// the output. The window server has to blend non-opaque layers, so it is only
/// used while the background is translucent.
#[cfg(target_os = "macos")]
fn alpha_mode(modes: &[wgpu::CompositeAlphaMode], opacity: f32) -> wgpu::CompositeAlphaMode {
    if opacity < 1.0 && modes.contains(&wgpu::CompositeAlphaMode::PostMultiplied) {
        wgpu::CompositeAlphaMode::PostMultiplied
    } else {
        wgpu::CompositeAlphaMode::Opaque
    }
}

impl SurfaceRenderer {
    /// Creates a renderer for a window. `padding` is in physical pixels.
    pub async fn new(
        target: impl Into<wgpu::SurfaceTarget<'static>> + wgpu::wgt::WgpuHasDisplayHandle + Clone,
        width: u32,
        height: u32,
        metrics: CellMetrics,
        padding: [f32; 2],
        theme: Theme,
    ) -> Result<Self, RenderError> {
        let gpu = Gpu::for_window(target.clone()).await?;
        Self::with_gpu(gpu, target, width, height, metrics, padding, theme)
    }

    /// Creates a renderer from a GPU initialized earlier, typically on a
    /// background thread while the window was being created.
    pub fn with_gpu(
        gpu: Gpu,
        target: impl Into<wgpu::SurfaceTarget<'static>>,
        width: u32,
        height: u32,
        metrics: CellMetrics,
        padding: [f32; 2],
        theme: Theme,
    ) -> Result<Self, RenderError> {
        let started = Instant::now();
        let surface = gpu.instance.create_surface(target)?;
        if !gpu.adapter.is_surface_supported(&surface) {
            return Err(RenderError::Unsupported);
        }
        let caps = surface.get_capabilities(&gpu.adapter);
        // 8-bit non-sRGB output blends text in gamma space like most terminals,
        // which keeps glyph weight consistent across displays.
        let preferred = [wgpu::TextureFormat::Bgra8Unorm, wgpu::TextureFormat::Rgba8Unorm];
        let format = preferred
            .into_iter()
            .find(|f| caps.formats.contains(f))
            .or_else(|| caps.formats.iter().copied().find(|f| !f.is_srgb()))
            .or_else(|| caps.formats.first().copied())
            .ok_or(RenderError::Unsupported)?;
        log::info!("surface format {format:?}, available {:?}", caps.formats);
        let mut config =
            surface.get_default_config(&gpu.adapter, width.max(1), height.max(1)).ok_or(RenderError::Unsupported)?;
        config.format = format;
        config.view_formats.clear();
        let surface_copy_dst = caps.usages.contains(wgpu::TextureUsages::COPY_DST);
        if surface_copy_dst {
            config.usage |= wgpu::TextureUsages::COPY_DST;
        }
        config.present_mode = present_mode(&caps.present_modes, false);
        config.alpha_mode = alpha_mode(&caps.alpha_modes, theme.opacity.min(theme.unfocused_opacity));
        config.desired_maximum_frame_latency = 1;
        surface.configure(&gpu.device, &config);
        // While a window resizes, a frame of the old size stays at the top left
        // instead of being stretched over the new size.
        #[cfg(target_os = "macos")]
        metal_layer(&surface, |layer| {
            // SAFETY: a constant string defined by Core Animation.
            layer.setContentsGravity(unsafe { objc2_quartz_core::kCAGravityTopLeft });
        });
        log::debug!("gpu init: surface configured after {:?}", started.elapsed());

        let inner = TerminalRenderer::new(gpu, format, config.width, config.height, metrics, padding, theme);

        Ok(Self {
            inner,
            surface,
            config,
            presented: None,
            keeps_presented_frame: keeps_presented_frame(),
            surface_copy_dst,
            capture: None,
            alpha_modes: caps.alpha_modes,
            present_modes: caps.present_modes,
            vsync: false,
            gpu_busy: Arc::new(AtomicBool::new(false)),
            #[cfg(target_os = "macos")]
            layer_opaque: None,
        })
    }

    /// Borrows the underlying surface-agnostic [`TerminalRenderer`].
    pub fn terminal(&self) -> &TerminalRenderer {
        &self.inner
    }

    /// Whether the surface can show a translucent background.
    pub fn supports_transparency(&self) -> bool {
        alpha_mode(&self.alpha_modes, 0.0) != wgpu::CompositeAlphaMode::Opaque
    }

    /// This renderer's GPU, for the renderer of another window. Windows share one
    /// instance and device: a second Vulkan instance torn down while the first
    /// lives crashes some drivers, and one device is lighter.
    pub fn gpu(&self) -> Gpu {
        self.inner.gpu()
    }

    /// True when the GPU has not yet completed the last submitted frame.
    pub fn is_gpu_busy(&self) -> bool {
        if !self.gpu_busy.load(Ordering::Acquire) {
            return false;
        }
        let _ = self.inner.device.poll(wgpu::PollType::Poll);
        self.gpu_busy.load(Ordering::Acquire)
    }

    /// A reading of the renderer and the GPU for the inspector.
    pub fn stats(&self) -> RenderStats {
        self.inner
            .stats_with_surface(&format!("{:?}", self.config.present_mode), &format!("{:?}", self.config.alpha_mode))
    }

    pub fn is_device_lost(&self) -> bool {
        self.inner.is_device_lost()
    }

    pub fn cursor_rect(&self) -> [f32; 4] {
        self.inner.cursor_rect()
    }

    pub fn set_cursor_hidden(&mut self, hidden: bool) {
        self.inner.set_cursor_hidden(hidden);
    }

    pub fn set_cursor_alpha(&mut self, alpha: f32) {
        self.inner.set_cursor_alpha(alpha);
    }

    pub fn set_cursor_style(&mut self, smooth_ms: u32, beam_width: f32, underline_height: f32) {
        self.inner.set_cursor_style(smooth_ms, beam_width, underline_height);
    }

    pub fn set_cursor_snap_forced(&mut self, forced: bool) {
        self.inner.set_cursor_snap_forced(forced);
    }

    pub fn set_center_grid(&mut self, enabled: bool) {
        self.inner.set_center_grid(enabled);
    }

    pub fn content_origin(&self) -> [f32; 2] {
        self.inner.content_origin()
    }

    pub fn set_link_highlight(&mut self, highlight: Option<LinkHighlight>) {
        self.inner.set_link_highlight(highlight);
    }

    pub fn set_overlays(&mut self, overlays: Vec<Overlay>) {
        self.inner.set_overlays(overlays);
    }

    pub fn set_bidi(&mut self, enabled: bool) {
        self.inner.set_bidi(enabled);
    }

    pub fn set_flash(&mut self, strength: f32) {
        self.inner.set_flash(strength);
    }

    pub fn set_scrollbar(&mut self, scrollbar: Option<Scrollbar>) {
        self.inner.set_scrollbar(scrollbar);
    }

    pub fn set_glow_line(&mut self, line: Option<GlowLine>) {
        self.inner.set_glow_line(line);
    }

    pub fn set_progress_bar(&mut self, streaks: &[Streak]) {
        self.inner.set_progress_bar(streaks);
    }

    pub fn set_fade_in(&mut self, ms: u32, allowed: bool) {
        self.inner.set_fade_in(ms, allowed);
    }

    pub fn set_progress(&mut self, progress: Progress) {
        self.inner.set_progress(progress);
    }

    pub fn set_edge_fade(&mut self, top: f32, bottom: f32) {
        self.inner.set_edge_fade(top, bottom);
    }

    pub fn set_exit_marks(&mut self, enabled: bool) {
        self.inner.set_exit_marks(enabled);
    }

    pub fn set_command_dividers(&mut self, enabled: bool) {
        self.inner.set_command_dividers(enabled);
    }

    pub fn set_command_highlight(&mut self, enabled: bool) {
        self.inner.set_command_highlight(enabled);
    }

    pub fn set_search_highlights(
        &mut self,
        highlights: Vec<tron_core::SelectionRange>,
        current: Option<tron_core::SelectionRange>,
    ) {
        self.inner.set_search_highlights(highlights, current);
    }

    pub fn trigger_jump_pulse(&mut self, line: i64, cols: Option<(usize, usize)>) {
        self.inner.trigger_jump_pulse(line, cols);
    }

    pub fn set_secure_input(&mut self, active: bool, card: Option<(usize, usize, usize, usize)>) {
        self.inner.set_secure_input(active, card);
    }

    pub fn set_viewport_texture(&mut self, key: ViewportKey, texture: Option<ViewportTexture>) -> bool {
        let changed = self.inner.set_viewport_texture(key, texture);
        if changed {
            self.presented = None;
        }
        changed
    }

    pub fn set_viewport_placements(&mut self, placements: Vec<ViewportPlacement>) -> bool {
        let changed = self.inner.set_viewport_placements(placements);
        if changed {
            self.presented = None;
        }
        changed
    }

    pub fn set_background_image(&mut self, image: Option<BackgroundImageData>) {
        if image.is_none() && self.inner.images.is_none() {
            return;
        }
        self.inner.set_background_image(image);
        self.presented = None;
    }

    /// Allows reading presented frames back. Returns false when the surface does not support it.
    pub fn enable_capture(&mut self) -> bool {
        self.config.usage |= wgpu::TextureUsages::COPY_SRC;
        self.configure_surface();
        true
    }

    /// Saves the next presented frame as a PNG file.
    pub fn capture_next_frame(&mut self, path: PathBuf) {
        self.capture = Some(path);
    }

    /// Releases transient GPU render targets and CPU row/shape caches while the
    /// window is occluded, reclaiming VRAM and heap RAM for background windows.
    pub fn set_occluded(&mut self, occluded: bool) {
        self.inner.set_occluded(occluded);
        if occluded {
            self.presented = None;
        }
    }

    pub fn resize(&mut self, width: u32, height: u32) {
        let (width, height) = (width.max(1), height.max(1));
        if width == self.config.width && height == self.config.height {
            return;
        }
        self.config.width = width;
        self.config.height = height;
        self.configure_surface();
        self.inner.resize(width, height);
    }

    fn configure_surface(&mut self) {
        self.surface.configure(&self.inner.device, &self.config);
        self.presented = None;
        #[cfg(target_os = "macos")]
        {
            self.layer_opaque = None;
        }
    }

    /// Updates `CAMetalLayer.opaque` without reconfiguring the surface so
    /// WindowServer uses the fast opaque compositor path whenever the current
    /// focused/unfocused opacity is 1.0.
    fn sync_layer_opacity(&mut self, alpha: f32) {
        #[cfg(target_os = "macos")]
        {
            let opaque = alpha >= 1.0;
            if self.layer_opaque != Some(opaque) {
                metal_layer(&self.surface, |layer| layer.setOpaque(opaque));
                self.layer_opaque = Some(opaque);
            }
        }
        #[cfg(not(target_os = "macos"))]
        let _ = alpha;
    }

    pub fn size(&self) -> (u32, u32) {
        self.inner.size()
    }

    pub fn grid_size(&self) -> (usize, usize) {
        self.inner.grid_size()
    }

    pub fn set_padding(&mut self, padding: [f32; 2], top_inset: f32) {
        self.inner.set_padding(padding, top_inset);
    }

    pub fn cell_at(&self, x: f64, y: f64) -> (usize, usize) {
        self.inner.cell_at(x, y)
    }

    pub fn set_scroll_offset(&mut self, pixels: f32) {
        self.inner.set_scroll_offset(pixels);
    }

    pub fn cell_height(&self) -> f32 {
        self.inner.cell_height()
    }

    pub fn set_metrics(&mut self, metrics: CellMetrics, padding: [f32; 2]) {
        self.inner.set_metrics(metrics, padding);
    }

    pub fn theme(&self) -> &Theme {
        self.inner.theme()
    }

    pub fn set_vsync(&mut self, vsync: bool) {
        if vsync == self.vsync {
            return;
        }
        self.vsync = vsync;
        let mode = present_mode(&self.present_modes, vsync);
        if mode != self.config.present_mode {
            self.config.present_mode = mode;
            self.configure_surface();
            log::debug!("present mode {mode:?}");
        }
    }

    pub fn set_theme(&mut self, theme: Theme) {
        if theme != self.inner.theme {
            let alpha_mode = alpha_mode(&self.alpha_modes, theme.opacity.min(theme.unfocused_opacity));
            if alpha_mode != self.config.alpha_mode {
                self.config.alpha_mode = alpha_mode;
                self.configure_surface();
            }
            self.inner.set_theme(theme);
        }
    }

    pub fn set_shaders(&mut self, shaders: &[PostShader], animation: Option<bool>) {
        self.inner.set_shaders(shaders, animation);
    }

    pub fn set_startup_shader(&mut self, enabled: bool) -> bool {
        self.inner.set_startup_shader(enabled)
    }

    pub fn set_shader_notify(&self, notify: impl Fn() + Send + 'static) {
        self.inner.set_shader_notify(notify);
    }

    pub fn warm_shaders(&self, shaders: Vec<PostShader>) {
        self.inner.warm_shaders(shaders);
    }

    pub fn poll_shaders(&mut self) -> InstalledShaders {
        self.inner.poll_shaders()
    }

    pub fn set_startup_params(&mut self, scene: u32, params: [f32; 4]) {
        self.inner.set_startup_params(scene, params);
    }

    pub fn startup_params(&self) -> (u32, [f32; 4]) {
        self.inner.startup_params()
    }

    pub fn is_animated(&self) -> bool {
        self.inner.is_animated()
    }

    pub fn has_ambient_animation(&self) -> bool {
        self.inner.has_ambient_animation()
    }

    pub fn has_smooth_animation(&self) -> bool {
        self.inner.has_smooth_animation()
    }

    pub fn next_blink_wake(&self, now: Instant) -> Option<Instant> {
        self.inner.next_blink_wake(now)
    }

    pub fn prepare(&mut self, snapshot: &Snapshot, fonts: &mut FontSystem, focused: bool) {
        self.inner.prepare(snapshot, fonts, focused);
    }

    /// Presents the prepared frame. `pre_present` runs immediately before
    /// presenting to the surface, when a frame is actually committed (used by
    /// winit on Wayland to request the compositor's next frame callback).
    /// Returns false when no frame was presented, because the GPU is still
    /// drawing the previous one or the surface is not ready; call again
    /// shortly. A frame identical to the one on screen is not presented again,
    /// and counts as presented.
    pub fn render(&mut self, pre_present: impl FnOnce()) -> bool {
        let staged = self.inner.stage_frame();
        self.sync_layer_opacity(staged.alpha);
        let presented = PresentedKey {
            size: (self.config.width, self.config.height),
            chains: (self.inner.post.targets_revision(), self.inner.startup.targets_revision()),
            clear: [staged.clear.r, staged.clear.g, staged.clear.b, staged.clear.a].map(f64::to_bits),
            focused: self.inner.focused,
            progress: [staged.progress.to_bits(), staged.progress_state],
            background_image: staged.bg_gen,
        };
        // Programs like btop rewrite the screen with what it already shows. Every
        // present makes the window server composite the window again, which costs
        // far more GPU time than drawing the terminal.
        if self.keeps_presented_frame
            && !staged.pending_change
            && self.capture.is_none()
            && !self.inner.is_animated()
            && self.presented == Some(presented)
        {
            return true;
        }
        // An unfinished frame holds a drawable, and waiting for the next one would
        // block the event loop for as long as a heavy shader takes. Skip instead.
        let _ = self.inner.device.poll(wgpu::PollType::Poll);
        let frame = if self.gpu_busy.load(Ordering::Acquire) {
            None
        } else {
            match self.surface.get_current_texture() {
                wgpu::CurrentSurfaceTexture::Success(frame) => Some((frame, false)),
                wgpu::CurrentSurfaceTexture::Suboptimal(frame) => Some((frame, true)),
                wgpu::CurrentSurfaceTexture::Timeout | wgpu::CurrentSurfaceTexture::Occluded => None,
                wgpu::CurrentSurfaceTexture::Outdated | wgpu::CurrentSurfaceTexture::Lost => {
                    self.configure_surface();
                    None
                }
                wgpu::CurrentSurfaceTexture::Validation => {
                    log::error!("surface validation error");
                    None
                }
            }
        };
        let Some((frame, reconfigure)) = frame else {
            // Only invalidate cached terminal/presented state when new content was uploaded.
            if staged.images_changed {
                self.presented = None;
                self.inner.drawn_terminal = None;
            }
            return false;
        };
        let surface_view = frame.texture.create_view(&wgpu::TextureViewDescriptor::default());
        let mut encoder =
            self.inner.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("frame") });
        let copy_dst = self.surface_copy_dst.then_some(&frame.texture);
        self.inner.encode_frame(&mut encoder, &surface_view, copy_dst, &staged);
        let capture = self.capture.take().map(|path| {
            let (width, height) = (self.config.width, self.config.height);
            let align = wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
            let padded = (4 * width).div_ceil(align) * align;
            let buffer = self.inner.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("capture"),
                size: u64::from(padded) * u64::from(height),
                usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
                mapped_at_creation: false,
            });
            encoder.copy_texture_to_buffer(
                frame.texture.as_image_copy(),
                wgpu::TexelCopyBufferInfo {
                    buffer: &buffer,
                    layout: wgpu::TexelCopyBufferLayout {
                        offset: 0,
                        bytes_per_row: Some(padded),
                        rows_per_image: Some(height),
                    },
                },
                wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
            );
            (path, buffer, padded)
        });
        self.inner.queue.submit([encoder.finish()]);
        self.gpu_busy.store(true, Ordering::Release);
        let busy = self.gpu_busy.clone();
        self.inner.queue.on_submitted_work_done(move || busy.store(false, Ordering::Release));
        if let Some((path, buffer, padded)) = capture {
            match self.save_capture(&buffer, padded, &path) {
                Ok(()) => log::info!("saved frame to {}", path.display()),
                Err(error) => log::error!("frame capture failed: {error}"),
            }
        }
        pre_present();
        self.inner.queue.present(frame);
        self.presented = Some(presented);
        if reconfigure {
            self.configure_surface();
        }
        true
    }

    fn save_capture(&self, buffer: &wgpu::Buffer, padded_row: u32, path: &std::path::Path) -> Result<(), String> {
        let (width, height) = (self.config.width as usize, self.config.height as usize);
        let slice = buffer.slice(..);
        let (sender, receiver) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |result| {
            let _ = sender.send(result);
        });
        self.inner.device.poll(wgpu::PollType::wait_indefinitely()).map_err(|e| e.to_string())?;
        receiver.recv().map_err(|e| e.to_string())?.map_err(|e| e.to_string())?;
        let data = slice.get_mapped_range().map_err(|e| e.to_string())?;
        let format = self.config.format;
        let mut rgba = Vec::with_capacity(width * height * 4);
        for row in data.chunks(padded_row as usize).take(height) {
            for pixel in row[..width * 4].as_chunks::<4>().0 {
                // Alpha is kept, so captures of translucent windows show their opacity.
                let color = match format {
                    wgpu::TextureFormat::Bgra8Unorm | wgpu::TextureFormat::Bgra8UnormSrgb => {
                        [pixel[2], pixel[1], pixel[0], pixel[3]]
                    }
                    wgpu::TextureFormat::Rgba8Unorm | wgpu::TextureFormat::Rgba8UnormSrgb => *pixel,
                    wgpu::TextureFormat::Rgb10a2Unorm => {
                        let v = u32::from_le_bytes(*pixel);
                        [(v >> 2) as u8, (v >> 12) as u8, (v >> 22) as u8, ((v >> 30) * 85) as u8]
                    }
                    other => return Err(format!("capture does not support {other:?}")),
                };
                rgba.extend_from_slice(&color);
            }
        }
        let file = std::fs::File::create(path).map_err(|e| e.to_string())?;
        let mut encoder = png::Encoder::new(std::io::BufWriter::new(file), width as u32, height as u32);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().map_err(|e| e.to_string())?;
        writer.write_image_data(&rgba).map_err(|e| e.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn centered_padding_splits_remainder_evenly() {
        let metrics = CellMetrics {
            width: 10,
            height: 20,
            baseline: 16,
            underline_position: 18,
            underline_thickness: 1,
            strikeout_position: 10,
        };
        // Usable width 109 fits 10 cols (100px) -> 9px remainder -> +4px on each side.
        // Usable height 95 (after 30px top_inset + 20px padding) fits 4 rows (80px) -> 15px remainder -> +7px.
        assert_eq!(centered_padding(129, 145, metrics, [10.0, 10.0], 30.0, true), [14.0, 47.0]);
        assert_eq!(centered_padding(129, 145, metrics, [10.0, 10.0], 30.0, false), [10.0, 40.0]);
        // Never goes below base padding when the surface is smaller than one cell.
        assert_eq!(centered_padding(5, 5, metrics, [10.0, 10.0], 20.0, true), [10.0, 30.0]);
    }
}
