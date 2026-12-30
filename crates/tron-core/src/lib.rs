//! Terminal emulation core: escape sequence parser, screen grid, selection,
//! images and terminal state.
//!
//! This crate has no knowledge of windows, fonts, GPUs or processes, so it can
//! be tested and benchmarked headless.

pub mod cell;
pub mod graphics;
pub mod grid;
pub mod input;
pub mod mouse;
pub mod palette;
pub mod parser;
pub mod scene3d;
pub mod selection;
pub mod sixel;
pub mod snapshot;
pub mod term;
pub mod text;

pub use cell::{Cell, Color, ColorKind, Extended, ExtendedTable, Flags, TextSize};
pub use graphics::{Graphics, Image, PLACEHOLDER, PlaceholderCell, Placement, placeholder_cell, placeholder_diacritic};
pub use grid::{Grid, LineSize, Row, RowRef};
pub use palette::Palette;
pub use parser::{Params, Parser, Perform};
pub use scene3d::{
    AnimationMode, AssetFormat, CameraSpec, InteractionMode, Scene3d, Scene3dAsset, Scene3dPlacement, ShadingMode,
    ViewportBackground, ViewportCursor,
};
pub use selection::{Point, Selection, SelectionKind, SelectionRange};
pub use snapshot::Snapshot;
pub use term::{
    CommandMark, CursorShape, CursorState, Hyperlink, LinkMatch, Modes, NotifyWhen, ProgramState, ProgramStatus,
    Progress, Stats, TermEvent, Terminal,
};
pub use text::{FileLink, SearchCase, SearchMatch, SearchMatcher, SearchOptions};
