# Tron Professional 3D Platform Plan (v0.7+ Roadmap)

> **Status:** Planning Specification (Post-v0.6 Baseline)
> **Scope:** Turning Tron's v0.6 Graphics 3D (`G3`) foundation (`tron-core`, `tron-3d`, `tron-render`, `libtron`, `libtron-c`, `libtron-wasm`, `$TRON_SURFACE_SOCK`) into a fast, reliable, full-featured professional 3D workstation platform inside the terminal, paired with `g3d` as a standalone CLI/TUI/ecosystem repository.

### Repository Boundary (`tron-terminal` vs. `g3d`)

- **`tron-terminal` (this repo):** Terminal emulator, embeddable `libtron` / `libtron-c` / `libtron-wasm` engine, `G3` protocol state machine (`tron-core`), the `tron-3d` library (asset decoders, lazy `wgpu` PBR/point-cloud renderer, `$TRON_SURFACE_SOCK` zero-copy server/client), and the Settings/config UX (`tron-config`, `tron-startup`). Owns **Phases 3.5, 4, 5, 6, 7, 8.1, and 9**.
- **`g3d` (separate standalone repo):** End-user `g3d` CLI (`show`, `demo`, `--watch`, `inspect`, `gallery`, `diff`, `update`, `clear`, `probe`), the full `ratatui` 3D inspector TUI, Blender live-viewport add-on, `g3d` / `tron3d` Python SDK (NumPy/PyTorch/Open3D/ROS2), and external engine demos. Depends on `tron-3d` with `default-features = false, features = ["decode", "external"]` (zero `wgpu` dependency). Owns **Phases 8.2, 8.3, and 8.4**.

---

## 1. Definition of Professional 3D Readiness

"Professional 3D support" means a gamedev artist, CAD engineer, robotics researcher, or Blender user can open real production assets, interact with them at native display refresh rates, inspect materials and geometry accurately, and drive live external engines inside Tron without leaving their terminal workflow or hitting visual, memory, or framerate cliffs.

### Non-Negotiable Engineering SLAs

Every phase in this plan must preserve Tron's core speed and safety guarantees:

| Metric | Target SLA | Verification Gate |
|---|---|---|
| Cold terminal launch (no 3D active) | ~5 ms (0 ms 3D overhead) | `cargo xtask bench startup` |
| Headless VT parser throughput | >= 550 MiB/s ASCII, >= 330 MiB/s SGR | `cargo xtask bench headless` |
| Idle 2D cell frame build (100x30) | < 250 ns | `cargo xtask bench cells` |
| Maximized 4K `U=1` hover `hit_test` | < 500 ns (O(1) cached bounds) | Criterion micro-bench |
| 1M-triangle `pick=1` raycast | < 1 ms (BVH accelerated) | Criterion micro-bench |
| 50 MB / 1M-tri asset load | 0 dropped UI frames (async decode) | Integration latency test |
| Maximized 4K 3D viewport frame time | <= 4 ms GPU (120 Hz capable) | GPU timestamp / frame budget test |
| Code quality & safety | Zero `#[allow(dead_code)]`, zero bare `.unwrap()`, zero panics on adversarial inputs | `clippy -D warnings`, libFuzzer, GPU tests |

---

## 2. Current v0.6 Baseline vs. Professional Target

| Area | v0.6 Today (Implemented) | Professional Target (This Plan) |
|---|---|---|
| **PBR & Lighting** | `baseColorTexture`, metallic/roughness scalars, fixed 3-point studio rig, Reinhard tone map | Full glTF 2.0 PBR: normal/roughness-metallic/AO/emissive maps, MikkTSpace tangents, HDRI IBL reflections, ACES / PBR Neutral tone map, soft ground shadows, SSAO |
| **Transparency** | Premultiplied alpha blending (unsorted) | Full `OPAQUE`, `MASK` (`alphaCutoff`), and depth-sorted `BLEND` primitives |
| **Geometry & Compression** | Uncompressed `.glb`, `.stl`, `.ply` (meshes + point clouds up to 4M pts) | Skeletal skinning, morph targets, `EXT_meshopt_compression`, `KHR_mesh_quantization`, KTX2 textures, `.fbx` (`ufbx`), `.obj`+`.mtl`, `.gltf` external buffers, `.pcd`, optional `.usdz` |
| **Decoding & Threading** | Synchronous decode on first render | Async worker decode + staged GPU upload with live progress placeholder (0 UI stalls) |
| **Viewport & CAD UX** | Perspective orbit/pan/zoom + inertia, 5 shading modes, custom cursors | Orthographic toggle, Numpad CAD views, infinite ground grid, XYZ orientation gizmo, Z-up/Y-up toggle, section/clip planes, unit/dimension HUD, ruler |
| **Picking & Manipulation** | Linear triangle raycast (`pick=1`) | BVH-accelerated mesh + point-cloud picking, node outline highlight, interactive 3D Translate/Rotate/Scale gizmos (`e=xform`) |
| **Rendering Pipeline** | Separate 3D command submit, 4x MSAA, static frame cache | Shared `CommandEncoder` pass, frustum culling, uniform ring buffer, dynamic drag scaling, point-cloud octree LOD + 3D Gaussian Splatting |
| **External GPU Surfaces** | `$TRON_SURFACE_SOCK` (`DMA-BUF`, `IOSurface`, `SHM`) | Explicit sync fences (`sync_file` / `MTLSharedEvent`), double-buffered tear-free swapchain, true zero-copy Blender viewport bridge |
| **Ecosystem & Tooling** | `ratatui` example, Blender `.glb` live script, C99 & WASM crates (`g3d` split into standalone repo) | Standalone `g3d` CLI (`--watch`, `inspect`, `gallery`, `diff`), Python SDK (PyTorch/NumPy/Open3D/ROS2), zero-copy Blender add-on, Bevy/wgpu adapters |
| **Settings & Configuration** | Flat 31-row Settings list, no `/` search, no `[scene3d]` config section, hardcoded `LowPower` GPU | Categorized Settings UI with left rail, live `/` search across labels/keys/descriptions, dedicated `3D & Graphics` (`[scene3d]`) section + selectable GPU adapter (`auto` / `high-performance` / specific GPU) |
| **Quality Assurance** | 4 GPU tests + 1 fuzz target | Automated Khronos `glTF-Sample-Assets` visual SSIM suite + full protocol & decoder fuzzing |

---

## 3. Phased Implementation Plan

### Phase 3.5: Categorized Settings UI, `/` Search & `[scene3d]` Config (v0.6 Polish)

**Goal:** Make Tron's settings fast to navigate as features grow and give users live, discoverable controls for the 3D subsystem before v0.6 ships.

#### 3.5.1 `[scene3d]` Config Section (`crates/tron-config/src/lib.rs`, `examples/config.toml`, `crates/tron/src/main.rs`, `crates/tron-3d/src/render.rs`)
- Add `pub scene3d: Scene3dConfig` to `Config` alongside `images: ImageConfig` (preserving `#[serde(default, deny_unknown_fields)]` and comment-preserving TOML writes):
  - `enabled` (`bool`, default `true`): Enable or disable `G3` 3D protocol handling and `a=q` capability advertisement.
  - `msaa` (`4x` | `off`, default `4x`): Anti-aliasing sample count for 3D viewports.
  - `inertia` (`bool`, default `true`): Smooth camera coasting after releasing an orbit drag.
  - `max_resolution` (`512` | `1024` | `1536` | `2048`, default `2048`): Cap per-viewport GPU render target size to protect VRAM on high-DPI displays.
  - `memory_limit` (`64..=2048` MiB, default `256` MiB): Asset cache quota for `G3` scenes.
  - `external_surfaces` (`bool`, default `true`): Expose `$TRON_SURFACE_SOCK` (`DMA-BUF` / `IOSurface` / `SHM`) and advertise `ext=1`.
  - `file_transfer` (`bool`, default `true`): Allow local `t=f` / `t=s` 3D asset transfers (mirroring `images.file_transfer`).
- Apply `[scene3d]` changes live on config reload without restarting Tron, rebuilding 3D targets lazily only when a 3D viewport is active (preserving 0 ms startup overhead when unused).

#### 3.5.2 Categorized Settings Layout (`crates/tron-startup/src/settings.rs`, `crates/tron-startup/src/app.rs`)
- Replace the flat 31-row list with a two-column layout matching Tron's existing `Themes` and `Agents` tabs: a compact left category rail + right setting list with the help description footer below.
- Organize all settings into 8 clear categories:
  - `All`: every setting, grouped under subtle inline section headers
  - `Font & Text`: Font, font size, ligatures, hinting, font thickening, right-to-left text, minimum contrast
  - `Window & Background`: Opacity, blur, display sync, horizontal/vertical padding, secure input badge, background image/opacity/fit
  - `Shaders`: Shader animation, animation frame rate, pause animations after
  - `3D & Graphics`: GPU adapter selector (`auto` / `high-performance` / detected GPUs) and all `[scene3d]` controls above
  - `Cursor & Scroll`: Cursor shape, cursor blinking, scrollback, smooth scrolling, copy on select
  - `Shell & Agents`: Command exit marks, agent text fade-in, agent finish notify, bell, notifications
  - `Startup`: Startup screen, startup animations
- Support both keyboard (switch between category rail and settings list, arrow/`j`/`k` navigation, enter/left/right value editing) and mouse (click categories, click/edit rows, scroll wheel) while keeping instant live preview and comment-preserving saves.

#### 3.5.3 Live `/` Search on Settings (`crates/tron-startup/src/app.rs`)
- Wire `Tab::Settings` into `tron-startup`'s existing search infrastructure (`searchable(tab)`, `draw_search()`, `matches_query()`, `follow_search()`).
- Match search queries case-insensitively across setting label, category name, `config.toml` key (for example `scene3d.msaa`, `opacity`, `scrollback`), and help text.
- Automatically search across all categories regardless of the active category rail selection, showing a compact category label on matched rows and a clear empty state when no setting matches.

#### 3.5.4 GPU Adapter Selection (`crates/tron-config/src/lib.rs`, `crates/tron-render/src/lib.rs`, `crates/tron/src/main.rs`, `crates/tron-startup/src/settings.rs`)
- Replace the hardcoded `wgpu::PowerPreference::LowPower` in `Gpu::open` with a configurable `gpu` setting (surfaced in the `3D & Graphics` Settings category):
  - `auto` (default): Uses `wgpu::PowerPreference::LowPower` directly without enumerating adapters, preserving Tron's ~5 ms cold start and keeping sleeping laptop dGPUs off.
  - `low-power`: Explicitly prefers the integrated GPU (`PowerPreference::LowPower`).
  - `high-performance`: Prefers the discrete GPU (`PowerPreference::HighPerformance`) for heavy PBR, 4K 4x MSAA, point clouds, and zero-copy `$TRON_SURFACE_SOCK` (`DMA-BUF`) sharing with dGPU apps like Blender, Godot, Unity, or PyTorch.
  - `<adapter name>`: Matches a specific GPU adapter name (with clean fallback to `auto` plus a warning log if that GPU is unavailable, such as an unplugged eGPU).
- Keep a single shared `wgpu::Device` for both `tron-render` and `tron-3d` so 3D viewports composite directly into the terminal frame with zero cross-GPU copies.
- Enumerate available hardware adapters (`wgpu::Instance::enumerate_adapters`) lazily only when opening Settings or when a specific adapter name is configured, never during default `auto` startup.
- Show the currently active GPU (`Active: <adapter> (<backend>)`) and an `Applies on restart` note in the Settings description footer when changed.

---

### Phase 4: Full glTF 2.0 PBR, IBL, Shadows & Transparency (Look-Dev Grade)

**Goal:** Make any standard Blender, Substance, Unreal, or Khronos glTF 2.0 asset look accurate and production-grade out of the box.

#### 4.1 Complete glTF 2.0 Material & Texture Decoding (`crates/tron-3d/src/glb.rs`)
- Decode and store all core glTF 2.0 PBR textures and factors per material:
  - `baseColorTexture` + `baseColorFactor` (sRGB sampled, converted accurately in hardware via `Rgba8UnormSrgb`)
  - `metallicRoughnessTexture` (G = roughness, B = metallic)
  - `normalTexture` + `normalScale`
  - `occlusionTexture` + `occlusionStrength`
  - `emissiveTexture` + `emissiveFactor` + `KHR_materials_emissive_strength`
  - `alphaMode` (`Opaque`, `Mask { cutoff }`, `Blend`)
  - `KHR_materials_unlit`
  - `KHR_texture_transform` (UV offset, rotation, scale) and `TEXCOORD_0` / `TEXCOORD_1`
- Decode `TANGENT` (`VEC4` f32) vertex attribute into `Vertex3d`; when absent on meshes with a `normalTexture`, compute smooth MikkTSpace-compatible tangents during decode so normal maps never render flat or inverted.
- Honor glTF sampler filters and wrap modes (`REPEAT`, `CLAMP_TO_EDGE`, `MIRRORED_REPEAT`) plus automatic GPU mipmap generation (`mip_level_count > 1`) via a lightweight compute/blit mip chain to eliminate texture shimmering on angled surfaces.

#### 4.2 Image-Based Lighting (IBL) & Tone Mapping (`crates/tron-3d/src/scene3d.wgsl`, `crates/tron-3d/src/ibl.rs`)
- Add a lazy `IblRig` initialized once on first PBR scene (zero startup cost):
  - Generate a compact 2D BRDF integration LUT (`128x128` `Rg16Float`) via compute shader on startup of the 3D subsystem.
  - Ship 3 built-in procedural HDR studio environments (`studio`, `outdoor`, `neutral`, selectable via `env=` in `G3` protocol) prefiltered into a diffuse irradiance cubemap (`32x32x6`) and mip-chained specular prefiltered cubemap (`128x128x6`).
  - Allow loading user `.hdr` (Radiance RGBE) environment maps via `a=l,f=hdr` or `g3d show --env studio.hdr`.
- Upgrade fragment shading in `scene3d.wgsl`:
  - Tangent-space normal mapping with handedness (`tangent.w`) and two-sided normal flip.
  - Split-sum GGX IBL specular + diffuse irradiance + AO + emissive.
  - Switch tone mapping from basic Reinhard to **Khronos PBR Neutral** (default, preserves true material colors for asset QA) with optional **ACES Filmic** preset.

#### 4.3 Shadows & Proper Alpha Sorting (`crates/tron-3d/src/render.rs`)
- Add a lazy single-light directional shadow map (`1024x1024` `Depth32Float`) tightly fitted to the visible scene's bounding sphere, sampled with 4-tap rotated Poisson PCF in `fs_mesh`.
- Add an optional ground shadow catcher plane (invisible except where shadows fall) so floating models sit convincingly on transparent terminal backgrounds.
- Split draw submission into two ordered passes:
  1. **Opaque & Alpha-Mask pass** (depth write ON, `discard` when `alpha < cutoff`).
  2. **Alpha-Blend pass** (depth write OFF, primitives sorted back-to-front by view-space bounding centroid).

#### 4.4 Protocol Additions (`crates/tron-core/src/scene3d.rs`, `crates/tron-3d/src/protocol.rs`)
- Add optional placement/update keys: `env=studio|outdoor|neutral|none`, `tonemap=neutral|aces`, `shadows=0|1`, `exposure=<f32>`.

---

### Phase 5: Production Geometry, Skinning, Morph Targets, Formats & Async Loading

**Goal:** Open real studio exports (rigged characters, CAD assemblies, robotics clouds, compressed web/game assets) without ever freezing the terminal.

#### 5.1 Skeletal Skinning & Morph Targets (`crates/tron-3d/src/glb.rs`, `scene3d.wgsl`, `render.rs`)
- Parse glTF `skins` (`joints`, `inverseBindMatrices`, `skeleton`) and per-vertex `JOINTS_0` (`u16x4`) + `WEIGHTS_0` (`f32x4`).
- Evaluate joint matrices from animated node world transforms into a per-viewport `storage` buffer (`array<mat4x4<f32>>`) and apply linear blend skinning in `vs_mesh`.
- Parse glTF primitive `targets` (morph deltas for `POSITION` and `NORMAL`) and animation `weights` channels; blend active morph targets on GPU via a compact morph delta storage buffer or CPU/compute pre-pass for high-target meshes.

#### 5.2 Compressed glTF & Industry Formats (`crates/tron-3d/src/formats.rs`)
- **glTF extensions:**
  - `KHR_mesh_quantization` (normalized `i8`/`u8`/`i16`/`u16` positions, normals, UVs).
  - `EXT_meshopt_compression` (pure-Rust bounded decoder; very common in modern Blender/glTF-Transform pipelines).
  - Optional `ktx2` feature for GPU-compressed Basis Universal textures (BC7 on desktop, ASTC on Apple Silicon).
- **Autodesk FBX `.fbx` (`f=fbx`, via `ufbx`):**
  - Covers Unity, Unreal, Maya, and Mixamo assets (binary and ASCII FBX 6.1-7.7) using the MIT/public-domain `ufbx` loader (the same loader Godot 4.3+ adopted).
  - Extracts meshes, smoothing/normals, UVs, PBR materials (including embedded or sandboxed sibling textures), node hierarchies, skeletal skinning (`clusters` / `deformers`), and animation stacks cleanly into `DecodedScene` under strict triangle/node/memory caps.
- **Wavefront `.obj` + `.mtl` (`f=obj`):**
  - Fast streaming parser handling triangles, quads/n-gons (fan triangulation), smooth/flat normals, UVs, named groups/objects (mapped to pickable `DecodedNode`s), and sibling `.mtl` diffuse/specular/texture references (sandboxed to the `.obj` parent directory when `allow_files` is enabled).
- **Text `.gltf` (`f=gltf`):**
  - Support `.gltf` with embedded `data:` URI buffers and (when `t=f` and `allow_files` is true) local sibling `.bin`/image files strictly sandboxed inside the `.gltf` file's canonical directory (rejecting `..` and symlinks escaping that directory).
- **Robotics Point Cloud Data `.pcd` (`f=pcd`):**
  - ASCII, binary, and binary-compressed `.pcd` v0.7 decoding (`x/y/z`, `rgb/rgba`, `intensity` colormap) directly into `DecodedPointCloud` for ROS/ROS2/SLAM engineers.
- **Optional `.usdz` / `.usda` (`feature = "usd"`):**
  - Bounded `UsdGeomMesh` + `UsdPreviewSurface` extractor for Apple/VFX pipelines (zip-based `.usdz` reuses existing inflate/zip tooling).

#### 5.3 Non-Blocking Async Decode & Upload (`crates/tron-3d/src/loader.rs`)
- Move CPU parsing (`decode_asset`), tangent generation, BVH construction, and texture decoding off the UI thread onto a bounded worker pool (`1-2` background threads, spawned lazily on first asset).
- While an asset is decoding:
  - `Scene3dRenderer` displays a lightweight animated loading wireframe/spinner or keeps the previous generation visible during live reloads (zero flicker on `g3d --watch`).
  - Once ready, the worker invokes the host redraw wake callback (the same `WakeProxy` mechanism used by `$TRON_SURFACE_SOCK`), and the GPU thread uploads buffers cleanly across frames (chunking multi-megabyte uploads if needed to stay under 4 ms/frame).

---

### Phase 6: CAD / DCC Viewport Ergonomics, Camera Tools & Interactive Gizmos

**Goal:** Give engineers and artists the viewport controls they expect from Blender, FreeCAD, or Unity Scene View.

#### 6.1 Camera Projections & Standard Views (`crates/tron-3d/src/math.rs`, `render.rs`, `crates/tron/src/main.rs`)
- Add `CameraProjection::{Perspective { fov_deg }, Orthographic { half_height }}` to `OrbitCamera` and `CameraSpec` (`proj=persp|ortho`).
- Support smooth animated camera transitions (200 ms ease-out) for standard CAD views when a viewport is focused:
  - `1` / `Ctrl+1`: Front / Back
  - `3` / `Ctrl+3`: Right / Left
  - `7` / `Ctrl+7`: Top / Bottom
  - `5`: Toggle Perspective / Orthographic
  - `.` or `f`: Frame selected node (or whole scene)
  - `z`: Toggle Y-up (glTF/game) vs. Z-up (Blender/CAD/ROS)
- Turntable vs. Trackball orbit option (`orbit=turntable|trackball`), defaulting to turntable with clean pitch clamping and zero gimbal flip.

#### 6.2 Reference Grid, Orientation Gizmo & Section Planes (`crates/tron-3d/src/scene3d.wgsl`, `render.rs`)
- **Infinite anti-aliased ground grid:** Screen-space derivative (`fwidth`) shader quad on `Y = 0` (or `Z = 0` in Z-up mode) with metric minor/major subdivisions, red X / blue Z (or green Y) primary axes, and smooth horizon distance fade (`grid=1`).
- **3D Orientation Triad (Compass):** Small non-intrusive RGB XYZ axis gizmo rendered in the top-right corner of the 3D viewport; clicking an axis snaps the camera to that orthographic view (`gizmo=axes`).
- **Section / Clipping Planes:** Up to 6 clip planes (`clip_planes: [[nx, ny, nz, d], ...]`) passed via `a=u` JSON or protocol header, evaluated cleanly in `fs_mesh` so CAD/medical/architectural users can slice through assemblies in real time.

#### 6.3 BVH Picking, Selection Outlines & Interactive 3D Gizmos (`crates/tron-3d/src/bvh.rs`, `gizmo.rs`)
- **SAH / Midpoint BVH per mesh primitive:** Built during background decode in `tron-3d::bvh`. Reduces raycast `pick()` on a 2M-triangle scan from ~30 ms linear scan to **< 0.5 ms**.
- **Point-cloud picking:** Spatial hash / BVH picking against `DecodedPointCloud` returning the closest point index, world position, and color within a configurable screen-space pixel radius.
- **Selection highlight & measurement HUD:**
  - Highlight selected node(s) via `a=u` JSON (`"selected": ["NodeA"]`) using a subtle rim/outline tint or crisp wireframe overlay.
  - Optional point-to-point 3D ruler mode (`tool=measure`) displaying Euclidean distance + `dX/dY/dZ` in scene units.
- **Interactive Transform Gizmos (`gizmo=translate|rotate|scale`):**
  - Rendered on top of the selected node's pivot (depth-cleared mini-pass) with ray-cylinder / ray-torus handle hit testing.
  - Dragging a handle constrains movement to that axis/plane and streams live `ESC _ G3e=xform,i=...,node=...,t=...,r=...,s=... ESC \` events to the host TUI or Blender bridge.

---

### Phase 7: High-Scale Rendering Performance & 4K / 120 Hz Stability

**Goal:** Keep maximized 4K multi-viewport and multi-million-point scenes locked at 60-120 fps with low VRAM and battery impact.

#### 7.1 Single-Submit Frame Graph (`crates/tron-render/src/lib.rs`, `crates/tron-3d/src/render.rs`)
- Allow `Scene3dRenderer::encode_into(&mut self, encoder: &mut wgpu::CommandEncoder, ...)` so `tron-render` records 3D viewport render passes into the **same** `wgpu::CommandEncoder` right before the terminal compositing pass.
- Eliminates one full GPU `queue.submit` and driver synchronization fence on every animated or orbiting 3D frame.

#### 7.2 Draw-Call & Memory Optimization
- **Per-frame dynamic uniform ring buffer:** Replace per-primitive `queue.write_buffer(&prim.draw_buffer, ...)` with one tightly packed dynamic-offset uniform buffer (`has_dynamic_offset: true`), cutting per-frame uniform uploads on 500-node CAD assemblies from 500 calls down to 1 single write.
- **View-frustum culling:** Extract the 6 frustum planes from `view_proj` and skip off-camera nodes/primitives before issuing draws.
- **Dynamic interactive scaling (optional / automatic at >1.5 MP):** While actively dragging or resizing a huge (>1400x1000) 3D viewport, optionally render at 0.75x internal resolution (`sample_count = 1`) for locked 120 fps responsiveness, then automatically resolve a crisp 1.0x 4x MSAA frame ~80 ms after input settles.
- **Debounce resize allocations:** During continuous OS window-edge drag resizing, reuse the previous viewport render target (scaled via linear sampler) or round target allocations up to 128 px buckets so dragging the window border does not allocate/destroy 60 MB of MSAA VRAM 60 times per second.

#### 7.3 Massive Point Clouds & 3D Gaussian Splatting (`crates/tron-3d/src/splat.rs`)
- **Point-cloud LOD:** Build a Morton-order / octree pyramid during async load so 10M-50M point LiDAR scans render smoothly by drawing coarse levels during fast camera movement and progressively refining to full detail on rest.
- **3D Gaussian Splatting (`.splat` / 3DGS `.ply`):**
  - Detect standard 3DGS PLY properties (`f_dc_0..2`, `opacity`, `scale_0..2`, `rot_0..3`).
  - Implement GPU radix depth sort (or background worker sort on camera move) + covariance ellipse billboard shader so photogrammetry and neural rendering teams can inspect 3DGS captures natively inside Tron.

---

### Phase 8: Production External GPU Bridges & Standalone `g3d` Ecosystem

**Goal:** Harden Tron's zero-copy surface host (`tron-terminal`) and ship the standalone `g3d` CLI, Blender add-on, and Python SDK (`g3d` repo) for zero-friction workflows across Blender, ML/robotics, and native game engines.

#### 8.1 Zero-Copy Surface Synchronization Hardening (`tron-terminal`: `crates/tron-3d/src/external.rs`)
- Add explicit producer/consumer sync support to `$TRON_SURFACE_SOCK`:
  - **Linux:** Accept an optional `DMA-BUF` implicit/explicit sync-file fd (`sync_fd` via `SCM_RIGHTS`) on `present`, wait or import as a Vulkan timeline/binary semaphore, and support double/triple-buffered handle swaps (`swapchain` op) so producers never overwrite a buffer mid-scanout.
  - **macOS:** Support double-buffered `IOSurfaceID` ring swaps + optional `MTLSharedEvent` signaling for tear-free 120 Hz Metal compositing.
- Add `ext_caps` query over `$TRON_SURFACE_SOCK` so clients can ask Tron which Vulkan/Metal modifiers, pixel formats, and max dimensions the active GPU supports before allocating VRAM.

#### 8.2 True Live Zero-Copy Blender Add-on (`g3d` repo: `blender/`)
- Evolve [examples/blender/tron_live_preview.py](file:///home/skyline/Programming/tron-terminal/examples/blender/tron_live_preview.py) into an installable Blender 4.x+ add-on supporting two modes:
  1. **Native `G3` `.glb` Sync (local or SSH):** Debounced incremental scene/transform sync (`a=u` for transform-only edits at 60 Hz, `.glb` re-export only on topology/material edits).
  2. **Zero-Copy Viewport Mode (local Linux/macOS):** Renders Blender's offscreen GPU viewport (`gpu.types.GPUOffScreen` / Eevee / Workbench) directly into a shared `DMA-BUF` / `IOSurface` / `SHM` buffer over `$TRON_SURFACE_SOCK`, forwarding `G3` `e=cam`, `e=pick`, and `e=xform` events straight back into Blender's active scene!

#### 8.3 Python SDK (`g3d` repo: `python/`)
- Publishable, zero-heavy-dependency Python package (`uv` / `pyproject.toml`) speaking `G3` + `$TRON_SURFACE_SOCK`:
  - `g3d.show(path, ...)` for `.glb`/`.gltf`/`.fbx`/`.stl`/`.ply`/`.obj`/`.pcd`/`.blend`
  - `g3d.show_mesh(vertices, faces, colors=None)` directly from NumPy / PyTorch / Trimesh
  - `g3d.show_points(xyz, rgb=None)` directly from NumPy / PyTorch / Open3D (encodes fast binary `.ply` in memory)
  - `g3d.Surface(width, height)` context manager streaming live frames from PyTorch/CUDA/OpenCV/Matplotlib via `$TRON_SURFACE_SOCK` with zero PTY traffic
  - Async/sync event listener for `e=pick`, `e=cam`, and `e=xform`

#### 8.4 Standalone `g3d` CLI & Native Engine Adapters (`g3d` repo)
- Build the dedicated `g3d` CLI binary depending on `tron-3d` (`default-features = false, features = ["decode", "external"]`):
  - `g3d demo [--format glb|stl|ply] [--anim]`: instant procedural 3D test models.
  - `g3d show --watch <file>`: watches file + sibling `.mtl`/`.bin`/textures (and supports `.blend` via cached headless `blender -b` evaluation keyed by file hash/mtime, matching Godot/Unity) and hot-reloads in place while preserving the user's current camera angle!
  - `g3d inspect <file>`: full interactive `ratatui` TUI (`U=1` viewport + hierarchy + material/texture inspector + animation timeline scrubber + bounds/triangle/memory stats + grid/ortho/shadow toggles).
  - `g3d gallery <dir>`: browsable TUI grid/list of 3D assets in a directory with instant live preview.
  - `g3d diff <a.glb> <b.glb>`: synchronized dual-viewport (or overlay wireframe) geometry comparison with locked cameras.
- Add small example adapters for **Bevy** (headless render target -> `$TRON_SURFACE_SOCK`) and **C/C++** (`libtron-c` + `$TRON_SURFACE_SOCK` C header helper).

---

### Phase 9: Visual Conformance, Reliability, Security & Protocol Freeze

**Goal:** Guarantee zero regressions and predictable behavior across Linux (Vulkan/Wayland/X11), macOS (Metal), and WebGPU.

#### 9.1 Khronos glTF Visual Regression Suite
- Add an opt-in CI/local conformance test (`cargo xtask test-3d-conformance`) rendering canonical Khronos `glTF-Sample-Assets` offscreen and comparing against golden PNG baselines via perceptual SSIM (>= 0.99):
  - `DamagedHelmet` (PBR + normal + AO + emissive + IBL)
  - `MetalRoughSpheres` (full metallic/roughness calibration grid)
  - `NormalTangentMirrorTest` (MikkTSpace tangent handedness)
  - `AlphaBlendModeTest` (`OPAQUE` / `MASK` / `BLEND` sorting)
  - `RiggedSimple` (skeletal skinning + animation)
  - `MorphPrimitivesTest` (morph targets)

#### 9.2 Fuzzing & Hardening
- Extend `fuzz/fuzz_targets/scene3d.rs` and add dedicated fuzz targets for:
  - `.fbx` (`ufbx`), `.obj` / `.mtl`, `.pcd`, and `EXT_meshopt_compression` decoders
  - `$TRON_SURFACE_SOCK` binary framing + JSON request parser + malformed fd handling
  - `G3` `a=u` JSON mutation payloads (deeply nested JSON, NaN/Inf floats, invalid node refs)
- Enforce strict memory and resource caps across every new format (max joints, max morph targets, max textures, max decompressed meshopt bytes, max shadow/IBL VRAM).

#### 9.3 Automated Performance Gates (`xtask`)
- Add 3D benchmarks to `xtask`:
  - `bench 3d-bvh-pick`: 1M-triangle raycast latency (< 1 ms)
  - `bench 3d-u1-layout`: 200x60 `U=1` coalescing & `hit_test` latency (< 500 ns)
  - `bench 3d-decode`: `.glb` / `.fbx` / `.stl` / `.ply` / `.obj` throughput
- Run `cargo xtask bench startup` and `cargo xtask bench headless` on every release PR to prove 3D additions keep cold startup and text rendering completely untouched.

#### 9.4 `G3` Protocol v1.0 Freeze
- Finalize `G3` v1 specification (`v=1` in `a=q` capability reply with explicit feature tokens: `pbr=2`, `skin=1`, `morph=1`, `ortho=1`, `gizmo=1`, `clip=1`, `ext=1`, `pick=1`).
- Maintain strict backwards compatibility with `v=0` clients and unknown-key ignoring for forward compatibility.

---

## 4. Recommended Execution Order & Domain Tracks

```text
Phase 3.5 (Categorized Settings UI + `/` Search + `[scene3d]` Config + GPU Selection - v0.6 Polish)
   │
   └──► Phase 4 (Full PBR + IBL + Shadows + Alpha)
           │
           ├──► Phase 5 (Skinning + Morphs + FBX/OBJ/PCD/Meshopt + Async Loader)
           │       │
           │       └──► Phase 6 (CAD Grid/Ortho/Clip Planes + BVH Pick + 3D Gizmos)
           │               │
           │               └──► Phase 7 (Single-Submit Frame Graph + LOD + 3DGS)
           │
           └──► Phase 8 (Hardened Zero-Copy Sync + Standalone `g3d` CLI / Blender Bridge / Python SDK)
                   │
                   └──► Phase 9 (Khronos Visual Suite + Fuzzing + G3 v1.0 Freeze)
```

### Pick-Your-Track Priority Guide

If you want maximum real-world impact fastest for a specific audience, prioritize in this order:

| Target Workflow | Fastest High-Impact Sequence |
|---|---|
| **Gamedev (Godot / Unity / Unreal / Blender)** | Phase 4 (PBR/IBL/Shadows/Alpha) -> Phase 5.1-5.2 (Skinning/Morphs + `.fbx` / `.gltf` / `.obj`) -> Phase 8.2 (Live Zero-Copy Blender Bridge) -> Phase 9.1 (Khronos Suite) |
| **CAD / Mechanical / 3D Printing** | Phase 6.1-6.2 (Ortho, Numpad Views, Grid, Clip Planes, Measurements) -> Phase 5.2 (`.obj` + Async Loader) -> Phase 6.3 (BVH Pick + Outlines) |
| **ML / Robotics / LiDAR / 3DGS** | Phase 8.3 (`g3d` Python SDK) -> Phase 5.2-5.3 (`.pcd` + Async Loader) -> Phase 7.3 (Point-Cloud LOD + 3D Gaussian Splatting) |
| **Custom TUI / IDE / Platform** | Phase 6.3 (Interactive 3D Gizmos + `e=xform`) -> Phase 7.1-7.2 (Single-Submit + Resize Bucketing) -> Phase 8.4 (`g3d inspect/watch/gallery`) |
