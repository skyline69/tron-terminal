//! `tron-3d`: Tron 3D (`T3`) wire-protocol encoder, binary glTF 2.0 decoder,
//! orbit camera math, and lazy `wgpu` 3D viewport renderer.
//!
//! Feature flags:
//! - Default (`decode`, `render`): full decoder + GPU viewport renderer.
//! - `default-features = false`: zero-GPU wire protocol encoder + camera math
//!   for CLIs and TUIs (`ratatui`, scripts).
//! - `decode`: binary glTF 2.0 (`.glb`) parser and procedural demo generator.
//! - `render`: lazy `wgpu` 3D viewport renderer (`Scene3dRenderer`).
//! - `cli`: builds the `t3d` command-line tool.

pub mod math;
pub mod protocol;

#[cfg(feature = "decode")]
pub mod glb;

#[cfg(feature = "render")]
pub mod render;

pub use math::OrbitCamera;
pub use protocol::{
    CamEvent, DeleteSelector, PickEvent, PlaceOptions, T3Event, UpdateOptions, encode_cam_event, encode_delete,
    encode_load_file, encode_load_inline, encode_pick_event, encode_place, encode_query,
    encode_transmit_and_place_file, encode_transmit_and_place_inline, encode_update, parse_t3_event,
    placeholder_cell_str, placeholder_fg_rgb, placeholder_ul_rgb,
};

#[cfg(feature = "decode")]
pub use glb::{
    DecodeError, DecodedMaterial, DecodedMesh, DecodedNode, DecodedPrimitive, DecodedScene, Vertex3d, build_demo_glb,
    build_inspector_demo_glb, decode_glb,
};

#[cfg(feature = "render")]
pub use render::{HitViewport, PickResult, Scene3dRenderer, ViewportSink};
