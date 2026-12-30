//! `libtron` — the embeddable terminal emulation and GPU rendering engine
//! powering `tron`.
//!
//! Feature flags let embedders pull in only the layers they need:
//! - Default (no features): headless VT parser, grid, scrollback, reflow,
//!   selection, search, Kitty/Sixel graphics state, and keyboard/mouse encoders.
//! - `pty`: POSIX PTY management, verified [`PtyPipe`] / [`SyncHandoff`]
//!   primitives, and the managed [`Session`] runner.
//! - `font`: HarfBuzz (`harfrust`) font shaping, fallback, and box-drawing sprites.
//! - `render`: surface-agnostic `wgpu` [`TerminalRenderer`] (renders into any
//!   `wgpu::TextureView` with [`ViewportTexture`] slots) and [`SurfaceRenderer`].
//! - `winit`: thin adapters converting `winit` keyboard/mouse events into
//!   [`input`] and [`mouse`] types.

pub use tron_core as core;
pub use tron_core::{
    AnimationMode, AssetFormat, CameraSpec, Cell, Color, ColorKind, CommandMark, CursorShape, CursorState, Extended,
    ExtendedTable, FileLink, Flags, Graphics, Grid, Hyperlink, Image, InteractionMode, LineSize, LinkMatch, Modes,
    NotifyWhen, PLACEHOLDER, Palette, Params, Parser, Perform, PlaceholderCell, Placement, Point, ProgramState,
    ProgramStatus, Progress, Row, RowRef, Scene3d, Scene3dAsset, Scene3dPlacement, SearchCase, SearchMatch,
    SearchMatcher, SearchOptions, Selection, SelectionKind, SelectionRange, ShadingMode, Snapshot, Stats, TermEvent,
    Terminal, TextSize, ViewportBackground, ViewportCursor, input, mouse, placeholder_cell, placeholder_diacritic,
};

#[cfg(feature = "pty")]
pub mod session;

#[cfg(feature = "pty")]
pub use session::{Session, SessionError};

#[cfg(feature = "pty")]
pub use tron_pty as pty;

#[cfg(feature = "pty")]
pub use tron_pty::{Pty, PtyError, PtyPipe, SpawnOptions, SyncHandoff, WindowSize};

#[cfg(feature = "font")]
pub use tron_font as font;

#[cfg(feature = "font")]
pub use tron_font::{CellMetrics, FontError, FontSystem, Hinting};

#[cfg(feature = "render")]
pub use tron_render as render;

#[cfg(feature = "render")]
pub use tron_render::{
    BackgroundImageData, BackgroundImageFit, GlowLine, Gpu, InstalledShaders, LinkHighlight, Overlay, PostShader,
    RenderError, RenderStats, Renderer, Scrollbar, Streak, SurfaceRenderer, TerminalRenderer, Theme, ViewportKey,
    ViewportNamespace, ViewportPlacement, ViewportTexture,
};

#[cfg(feature = "3d")]
pub use tron_3d as scene3d;

#[cfg(feature = "3d")]
pub use tron_3d::{
    CamEvent, DeleteSelector, HitViewport, OrbitCamera, PickEvent, PickResult, PlaceOptions, Scene3dRenderer, T3Event,
    UpdateOptions, ViewportSink, encode_cam_event, encode_load_external, encode_load_inline_format, encode_pick_event,
    encode_transmit_and_place_external, encode_transmit_and_place_inline_format, format_from_path, parse_t3_event,
    placeholder_cell_str, placeholder_fg_rgb, placeholder_ul_rgb,
};

#[cfg(all(unix, feature = "3d"))]
pub use tron_3d::{
    ExternalPixelFormat, ExternalSurfaceError, ExternalSurfaceRegistry, ExternalSurfaceServer, SURFACE_SOCK_ENV,
    SURFACE_TOKEN_ENV, SurfaceClient, create_shm_fd,
};

#[cfg(feature = "winit")]
pub mod winit_adapter;
