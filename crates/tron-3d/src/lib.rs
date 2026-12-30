//! `tron-3d`: Graphics 3D (`G3`) wire-protocol encoder, binary glTF 2.0 / STL / PLY
//! decoders, orbit camera math, and lazy `wgpu` 3D viewport renderer.
//!
//! Feature flags:
//! - Default (`decode`, `render`): full decoder + GPU viewport renderer.
//! - `default-features = false`: zero-GPU wire protocol encoder + camera math
//!   for CLIs and TUIs (`g3d`, `ratatui`, scripts).
//! - `decode`: binary glTF 2.0 (`.glb`), `.stl`, and `.ply` parsers + procedural demos.
//! - `external`: local zero-copy GPU surface IPC client (`$TRON_SURFACE_SOCK`).
//! - `render`: lazy `wgpu` 3D viewport renderer (`Scene3dRenderer`) and surface server.

pub mod math;
pub mod protocol;

#[cfg(feature = "decode")]
pub mod formats;

#[cfg(feature = "decode")]
pub mod glb;

#[cfg(all(unix, feature = "external"))]
pub mod external;

#[cfg(feature = "render")]
pub mod render;

pub use math::OrbitCamera;
pub use protocol::{
    CamEvent, DeleteSelector, G3Event, PickEvent, PlaceOptions, UpdateOptions, encode_cam_event, encode_delete,
    encode_load_external, encode_load_file, encode_load_inline, encode_load_inline_format, encode_pick_event,
    encode_place, encode_query, encode_transmit_and_place_external, encode_transmit_and_place_file,
    encode_transmit_and_place_inline, encode_transmit_and_place_inline_format, encode_update, format_from_path,
    parse_g3_event, placeholder_cell_str, placeholder_fg_rgb, placeholder_ul_rgb,
};

#[cfg(all(unix, feature = "external"))]
pub use external::{
    ExternalPixelFormat, ExternalSurfaceError, MAX_EXTERNAL_DIM, SURFACE_SOCK_ENV, SURFACE_TOKEN_ENV, SurfaceClient,
    create_shm_fd,
};

#[cfg(all(unix, feature = "render"))]
pub use external::{ExternalSurfaceRegistry, ExternalSurfaceServer};

#[cfg(feature = "decode")]
pub use formats::{MAX_POINTS, build_demo_ply_cloud, build_demo_stl, decode_asset, decode_ply, decode_stl};

#[cfg(feature = "decode")]
pub use glb::{
    AnimInterpolation, AnimationChannel, AnimationValues, DecodeError, DecodedAnimation, DecodedMaterial, DecodedMesh,
    DecodedNode, DecodedPointCloud, DecodedPrimitive, DecodedScene, Point3d, Vertex3d, build_demo_glb,
    build_inspector_demo_glb, decode_glb,
};

#[cfg(feature = "render")]
pub use render::{HitViewport, PickResult, Scene3dRenderer, ViewportSink};
