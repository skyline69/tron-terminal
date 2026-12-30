# Graphics 3D (`G3`) Protocol - v0 Specification

> **Status:** Phase 0 Draft (`v=0` experimental)
> **Scope:** An in-band terminal protocol for GPU-native 3D scenes and interactive viewports, designed to sit beside Kitty Graphics (`ESC _ G`) in `tron-core` and render lazily via `tron-3d` + `tron-render`.

---

## 1. Design Principles

1. **Kitty-idiomatic ergonomics:** Uses APC framing (`ESC _ G3 ... ESC \`), comma-separated `key=value` controls, base64 payloads, chunked transfers (`m=1`), quiet flags (`q=`), and Kitty-compatible `z`-index & Unicode placeholder clipping.
2. **Works everywhere a PTY goes:** In-band over local PTYs, SSH, and `tmux` (with `allow-passthrough on` / Unicode placeholders). Upload geometry once over SSH; orbit at 120 fps locally with zero network round-trips.
3. **Declarative & safe by construction:** Transmits scene assets, transforms, cameras, and debug primitives — **never** untrusted executable GPU shaders over stdout. Every resource is bounded by strict quotas and fuzz-tested.
4. **Zero cost when unused:** Terminals and embedders lazily allocate 3D GPU pipelines and depth textures only upon the first `G3` placement, keeping cold startup (~5 ms) and idle text frames (~194 ns) untouched.
5. **Two-tier future path:** v0 focuses on native glTF 2.0 (`.glb`) rendering + live updates in-band. The protocol reserves `t=e` (`f=ext`) so Phase 3 can attach local zero-copy GPU textures (`DMA-BUF` / `IOSurface` via `$TRON_SURFACE_SOCK`) to the exact same placement & layout model.

---

## 2. Wire Framing

Every command is an Application Program Command (APC):

```text
ESC _ G3<control-data>[;<payload>] ESC \
```

- **Introducer:** `0x1B 0x5F` (`ESC _`) followed immediately by ASCII `G3` with **no whitespace** before `<control-data>` (or around `;`), matching Kitty Graphics (`\e_G...`). Terminal parsers MUST match `G3` before `G` (Kitty control keys are always letters or `;`, never `3`).
- **Terminator:** `0x1B 0x5C` (`ST`). (`BEL` is not a valid APC terminator.)
- **Control data:** Comma-separated ASCII `key=value` pairs (e.g. `a=l,i=1,f=glb,t=f,q=1`).
  - Keys are case-sensitive ASCII identifiers (`[A-Za-z_][A-Za-z0-9_]*`).
  - Duplicate keys: last value wins.
  - Unknown keys: **ignored** for forward compatibility.
  - Malformed syntax or invalid values on known keys produce an error response (unless silenced by `q=2`).
- **Payload:** Optional, separated from `<control-data>` by a single `;`.
  - **Always standard Base64** (padding optional on decode, matching `tron-core/src/graphics.rs`). Base64 guarantees payloads never contain `ESC` or control bytes that break PTYs, SSH, or multiplexers.
  - Maximum single APC frame size follows `tron-core`'s `MAX_APC_LEN` (64 MiB); clients SHOULD chunk inline transfers (`t=d`) into `<= 4096` encoded bytes per APC for responsiveness and multiplexer compatibility.

### Responses (Terminal → Application)

```text
ESC _ G3<echo-keys>;<status> ESC \
```

- `<echo-keys>` echoes the request's `a`, `i`, and/or `p` (when present) plus capability keys for `a=q`.
- `<status>` is either `OK` or `<ERRCODE>:<short ascii message>`.
  - Standard error codes: `EINVAL`, `EUNSUPPORTED`, `EBADFORMAT`, `ENOENT`, `EPERM`, `ENOMEM`, `ETOOBIG`, `EIO`.
- **Quiet control (`q`):**
  - `q=0` *(default)*: send both `OK` and error responses.
  - `q=1`: send error responses only.
  - `q=2`: send no responses.

---

## 3. Capability Discovery (`a=q`)

An application SHOULD detect support before emitting 3D payloads by sending `a=q` immediately followed by a Primary Device Attributes request (`CSI c` / `ESC [ c`). If the terminal replies to `DA1` without first replying to `G3`, the terminal does not support `G3` and the app falls back immediately with zero timeout delay.

**Request:**
```text
ESC _ G3a=q,i=1 ESC \ ESC [ c
```

**Response (v0):**
```text
ESC _ G3a=q,i=1,v=0,fmt=glb+stl+ply+ext,ext=1,pick=1,max_mem=268435456;OK ESC \
```

| Response Key | Meaning |
|---|---|
| `v` | Protocol version (`0` = v0 draft, `1` = stable v1) |
| `fmt` | `+`-separated supported formats (`glb` in v0; future: `glb+stl+ply+splat`) |
| `ext` | `1` if local zero-copy external textures (`t=e` / `$TRON_SURFACE_SOCK`) are available, else `0` |
| `pick` | `1` if 3D raycast picking (`pick=1` events) is implemented, else `0` |
| `max_mem` | Asset memory budget in bytes for this terminal session |

`a=q` has no side effects, allocates no state, and does not move the cursor.

---

## 4. Verbs (v0)

| `a=` | Name | Summary |
|---|---|---|
| `q` | Query | Capability handshake |
| `l` | Load | Upload or replace a 3D asset (`i=<id>`) without placing it |
| `p` | Place | Anchor an asset (`i=<id>`) to a viewport placement (`p=<id>`) |
| `T` | Load & Place | Shorthand combining `a=l` and `a=p` in one sequence (mirrors Kitty `a=T`) |
| `u` | Update | Mutate camera, shading, animation, node transforms, or debug primitives on an existing scene/placement |
| `d` | Delete | Remove placements and/or free assets |

### 4.1 Load Asset (`a=l` or `a=T`)

| Key | Type | Default | Description |
|---|---|---|---|
| `i` | `u32` | `0` | Asset ID (`1..=u32::MAX`). `0`/omitted allocates a fresh ID (returned in response) for `a=T`, or errors with `EINVAL` for standalone `a=l`. Reusing an existing `i` replaces the asset in place, increments `generation`, and refreshes all placements referencing `i` without flicker. |
| `f` | enum | `glb` | Asset format. v0 requires `glb` (binary glTF 2.0). Reserved: `stl`, `ply`, `splat`, `raw`, `ext`. |
| `t` | enum | `d` | Transmission medium: `d` = direct inline base64, `f` = local file path (base64 UTF-8), `t` = temporary local file (read & unlink), `s` = POSIX shared memory name (read & unlink), `e` = external GPU texture handle *(reserved for Phase 3)*. |
| `o` | enum | *(none)* | Compression: `z` = RFC 1950 zlib compressed payload (applies to `d`, `f`, `t`, `s`). |
| `S` | `usize` | `0` | Optional byte length to read (for `t=f`, `t=t`, `t=s`; `0` = full file/object). |
| `O` | `usize` | `0` | Optional byte offset into file/shm object. |
| `m` | `0 \| 1` | `0` | Chunking flag (for `t=d`): `1` = more chunks follow, `0` = final chunk. Subsequent chunks for the same transfer only need `m=0\|1` (and optional `q=`). |
| `q` | `0\|1\|2` | `0` | Response suppression. |

**Validation on load:**
- For `f=glb`, `tron-core` validates the 12-byte glTF 2.0 binary header (`magic == b"glTF"`, `version == 2`, `length <= payload.len()`) immediately so malformed transfers return `EBADFORMAT` synchronously without waiting for GPU upload.
- `t=f`, `t=t`, and `t=s` are rejected with `EPERM` when `allow_files == false` (e.g., remote/sandboxed policy).
- `t=t` only unlinks regular files inside a temporary directory (`std::env::temp_dir()`, `/tmp`, `/dev/shm`) and refuses symlinks (matching Kitty's `t=t` safety rules in `crates/tron-core/src/graphics.rs`).

### 4.2 Place Viewport (`a=p` or `a=T`)

| Key | Type | Default | Description |
|---|---|---|---|
| `i` | `u32` | *(required)* | Asset ID to display. |
| `p` | `u32` | `0` | Placement ID. `(i, p)` uniquely identifies a placement; placing an existing `(i, p)` updates its geometry/options in place. |
| `c` | `u32` | `0` | Width in terminal columns (`0` = default `40`, clamped to terminal width; ignored for `U=1` virtual placements). |
| `r` | `u32` | `0` | Height in terminal rows (`0` = default `16`, clamped to viewport height; ignored for `U=1`). |
| `X`, `Y` | `u32` | `0` | Pixel offset inside the top-left anchor cell. |
| `z` | `i32` | `0` | Z-index layer, **identical to Kitty Graphics**: `z < i32::MIN / 2` draws below cell backgrounds; `z < 0` draws below text; `z >= 0` draws above text. |
| `C` | `0 \| 1` | `0` | Cursor movement policy: `0` = advance cursor below/after the placement (scrollback CLI mode, matching Kitty Graphics); `1` = do not move cursor (TUI mode). |
| `U` | `0 \| 1` | `0` | `1` = virtual placement displayed through Kitty Unicode placeholder cells (`U+10EEEE`) for TUI pane/split clipping and `tmux` compatibility. |
| `s` | enum | `pbr` | Shading mode: `pbr` (metallic-roughness + studio 3-point light), `matcap`, `wireframe`, `normals`, `unlit`. |
| `bg` | string | `transparent` | Viewport clear background: `transparent` (alpha-blended onto terminal cells) or `RRGGBB` / `RRGGBBAA` hex. |
| `in` | enum | `local` | Interaction mode: `local` (terminal handles orbit/pan/zoom directly), `none` (pass all pointer events to terminal/TUI), `app` (forward 3D interaction/camera/pick events to the app). |
| `cur` | string | `auto` | Hover pointer cursor CSS/X11 name (`auto` = `grab` when `in=local`, or explicit e.g. `crosshair`, `pointer`, `move`, `default`, `text`). |
| `cur_drag` | string | `auto` | Active drag pointer cursor CSS/X11 name (`auto` = `grabbing`). |
| `cam` | string | `auto` | Initial camera: `auto` (fits asset bounding sphere in a 3/4 view), or `yaw:pitch:dist:tx:ty:tz:fov` (degrees / world units). |
| `anim` | string | `0` | Animation playback: `off` / `0` (paused at t=0), `play` (loop clip 0), or `play:<clip_index>`. |
| `pick` | `0 \| 1` | `0` | Enable 3D raycast click reporting (Phase 3; v0 accepts and stores flag, reports `pick=0` in `a=q` until implemented). |

**Unicode Placeholder Namespace (`U=1`):**
`tron-core` already decodes `U+10EEEE` + combining diacritics in `crates/tron-core/src/graphics.rs` (`placeholder_cell`). To work through `tmux` and `ratatui` with zero multiplexer changes:
- Virtual 3D placements use the **same `U+10EEEE` cell encoding** (`fg` = asset ID low 24 bits, optional 3rd diacritic = MSB, `underline_color` = placement ID).
- Auto-allocated 3D asset IDs avoid colliding with active 2D Kitty image IDs; when resolving a placeholder cell, `tron-render` looks up 2D images first and falls back to 3D virtual placements (or vice versa if `G3` explicitly reserved the ID).

### 4.3 Update Live Scene (`a=u`)

Mutates an active asset or placement at up to display refresh rate without re-uploading geometry.

- **Target:** `i=<asset_id>` (applies to asset/all placements of `i`) and optional `p=<placement_id>` (targets one specific placement).
- **Fast scalar control keys (no payload required):**
  - `s=<mode>`, `bg=<spec>`, `in=<mode>`, `cur=<name>`, `cur_drag=<name>`, `cam=<...>`, `anim=<...>`, `t_anim=<f32>` (explicit animation time in seconds), `c=<cols>`, `r=<rows>`, `z=<i32>`, `pick=<0|1>`.
- **Optional structured payload (Base64 UTF-8 JSON in v0):**
  ```json
  {
    "camera": {
      "pos": [0.0, 2.0, 5.0],
      "target": [0.0, 0.5, 0.0],
      "up": [0.0, 1.0, 0.0],
      "fov_deg": 45.0
    },
    "transforms": {
      "Arm_L": { "t": [0.0, 1.2, 0.0], "r": [0.0, 0.38, 0.0, 0.92], "s": [1.0, 1.0, 1.0] }
    },
    "visibility": {
      "CollisionHull": false
    },
    "debug": {
      "clear": true,
      "lines": [
        { "a": [0, 0, 0], "b": [1, 0, 0], "rgba": [255, 64, 64, 255] }
      ],
      "boxes": [
        { "min": [-1, 0, -1], "max": [1, 2, 1], "rgba": [80, 220, 255, 200] }
      ],
      "points": [
        { "p": [0, 1, 0], "size": 4.0, "rgba": [255, 220, 64, 255] }
      ]
    }
  }
  ```
  - `transforms` keys match glTF node names (or `#<index>` for unnamed nodes); `r` is a unit quaternion `[x, y, z, w]`.
  - `debug` lets CLIs, physics/robotics loops, and unit tests overlay lines, bounding boxes, and point markers cleanly on top of (or without!) a mesh.

### 4.4 Delete (`a=d`)

Mirrors Kitty Graphics' `d=` selector:

| `d=` | Scope |
|---|---|
| `i` | Delete asset `i` and all placements referencing it (frees CPU + GPU memory) |
| `p` | Delete placement `(i, p)`; retain asset `i` in cache |
| `a` | Delete all visible placements on the active screen (scrollback or alt-screen); retain assets |
| `A` | Delete all placements **and** all assets across both screens (full GPU + CPU reset) |
| `c` | Delete placements intersecting the cursor cell |
| `y` | Delete placements intersecting viewport row `y` (1-based) |

---

## 5. Interaction & Input Semantics

### 5.1 Local Interaction (`in=local`, default)

When the pointer hits a visible `in=local` placement (and the user is not holding `Shift` to force text selection):

| Gesture | Action |
|---|---|
| Left-drag | Orbit camera around target |
| Middle-drag or `Shift`+Right-drag | Pan camera target |
| `Ctrl`+Wheel / trackpad pinch *(scrollback)* | Zoom camera (prevents scroll-trapping when scrolling terminal history!) |
| Wheel *(alt-screen, or when viewport is clicked/focused)* | Zoom camera |
| Double-click | Reset camera to initial/auto fit |
| Focus + `w` / `n` / `m` / `p` | Cycle wireframe / normals / matcap / PBR shading |

**Scrollback UX invariant:** Bare mouse-wheel scrolling over a 3D viewport in normal scrollback **MUST scroll the terminal history** unless the user has explicitly clicked/focused that viewport (with `Esc` or clicking outside unfocusing it) or holds `Ctrl`.

### 5.2 Application Events (`in=app` or `pick=1`, Terminal → App)

When enabled, the terminal emits APC event frames on stdin:

- **Pick event:**
  ```text
  ESC _ G3e=pick,i=1,p=1,btn=0,idx=0,node=<b64-node-name>,pos=1.25:-0.50:0.10,n=0.0:1.0:0.0 ESC \
  ```
- **Camera update (throttled to <= 60 Hz):**
  ```text
  ESC _ G3e=cam,i=1,p=1,cam=42.5:18.0:3.20:0.0:0.5:0.0:45.0 ESC \
  ```

---

## 6. Lifecycle, Resource Budgets & Security

### 6.1 Terminal State Lifecycle (`tron-core`)

`Scene3d` mirrors `Graphics` in `crates/tron-core/src/term.rs` and hooks into the exact same terminal transitions:
- **Reflow (`remap_lines`)**: Placements track absolute scrollback line numbers and move with reflowed lines.
- **Scrollback eviction (`prune`)**: Placements whose bottom edge falls before `oldest_line` are deleted; assets with zero remaining placements (and created anonymously via `a=T` without an explicit `i`) are garbage-collected.
- **Scroll regions / erase / clear**: `scroll_region`, `erase_cells`, `clear_screen`, `clear_alt_screen`, and `clear` mirror Kitty Graphics behavior.
- **Snapshot isolation:** `Terminal::snapshot` clones only cheap `Arc` asset handles and visible `Scene3dPlacement` metadata (gated by `scene3d_generation: u64`) under the terminal lock — zero decoding or GPU work happens under the lock.

### 6.2 GPU Memory & Idle-Frame Caching (`tron-3d` + `tron-render`)

1. **Lazy init:** `Scene3dRenderer` does not compile WGSL 3D shaders or allocate depth buffers until the first visible placement arrives.
2. **Static viewport caching:** Each visible placement renders into its own offscreen RGBA texture (sized to placement pixels, capped at `2048×2048`). When camera, animation time, asset generation, and placement size are unchanged, **zero 3D draw calls run** — `tron-render` simply composites the cached `ViewportTexture`.
3. **Active GPU cap & scrollback freezing:** At most `MAX_ACTIVE_3D_VIEWPORTS` (default `8`) and `MAX_GPU_3D_BYTES` (default `128 MiB`) remain live as GPU meshes + depth buffers (LRU by visibility & last interaction). When evicted or scrolled out of view:
   - Depth buffers are released immediately.
   - GPU vertex/index buffers are dropped; the last rendered color texture can be downscaled/kept as a frozen 2D thumbnail until scrolled back into view or clicked, at which point the mesh re-uploads lazily from `tron-core`'s asset store.

### 6.3 Security & Fuzzing Limits

Every untrusted input boundary is strictly capped:

| Resource | Default Cap |
|---|---|
| Single APC frame (`MAX_APC_LEN`) | 64 MiB |
| Total CPU asset quota (`set_limits`) | 256 MiB |
| Decompressed single asset (`o=z`) | 64 MiB |
| Triangles per asset | 2,000,000 |
| Embedded glTF texture dimension | 4096 × 4096 |
| glTF node / mesh / material count | 16,384 / 4,096 / 1,024 |
| Debug primitives per placement | 65,536 |
| Local file / shm reads (`t=f`, `t=t`, `t=s`) | Controlled by `allow_files` flag |

Phase 2 adds `fuzz/fuzz_targets/scene3d.rs` exercising APC parsing, chunking, quota eviction, and `.glb` decoding under libFuzzer.

---

## 7. Phase 3 Forward-Compatibility: Local Zero-Copy GPU Viewports (`t=e`)

v0 does not implement out-of-band GPU texture sharing, but reserves the exact protocol slot so Phase 3 requires **zero breaking changes**:

1. Local `tron` windows optionally expose `$TRON_SURFACE_SOCK` (Unix domain socket) and `$TRON_SURFACE_TOKEN` (per-window random capability token, never forwarded over SSH).
2. A local engine (Blender Cycles/Eevee bridge, Bevy, Godot, CUDA/PyTorch) authenticates on `$TRON_SURFACE_SOCK`, transfers a `DMA-BUF` fd (`SCM_RIGHTS` on Linux) or `IOSurfaceID` (macOS) + pixel format/size/sync fence, and receives an opaque handle ID.
3. The app registers it in-band with `ESC _ G3a=l,i=1,f=ext,t=e;<b64-handle> ESC \` and positions/layers/clips it using ordinary `a=p` (including `U=1` Unicode placeholders in TUIs!).
4. `tron-render` composites the imported `wgpu::TextureView` through the same `ViewportTexture` slot used by `tron-3d`.

---

## 8. Wire Examples (v0)

### 1. Capability check
```sh
printf '\e_G3a=q,i=1\e\\\e[c'
```

### 2. Display a local `.glb` inline in scrollback (48×20 cells, transparent background)
```sh
path_b64=$(printf '%s' '/tmp/suzanne.glb' | base64 -w0)
printf '\e_G3a=T,i=1,f=glb,t=f,c=48,r=20,s=pbr,bg=transparent,in=local;%s\e\\' "$path_b64"
```

### 3. Stream a live transform update (e.g. from Blender `bpy` or a simulation)
```sh
upd_b64=$(printf '%s' '{"transforms":{"Suzanne":{"r":[0,0.3827,0,0.9239]}}}' | base64 -w0)
printf '\e_G3a=u,i=1,p=0,q=1;%s\e\\' "$upd_b64"
```

### 4. Clean up
```sh
printf '\e_G3a=d,d=i,i=1,q=1\e\\'
```
