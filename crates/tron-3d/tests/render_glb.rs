//! End-to-end GPU test for the Graphics 3D (`G3`) pipeline:
//! `tron_3d::encode_transmit_and_place_inline(build_demo_glb())`
//! -> `tron_core::Parser` / `Terminal`
//! -> `Snapshot`
//! -> `tron_3d::Scene3dRenderer`
//! -> `tron_render::TerminalRenderer::render_to_view`
//! -> GPU pixel readback verifying 3D geometry & interactive camera orbit.

use tron_3d::{PlaceOptions, Scene3dRenderer, build_demo_glb, encode_transmit_and_place_inline};
use tron_core::{Parser, ShadingMode, Snapshot, Terminal, ViewportBackground};
use tron_font::FontSystem;
use tron_render::{Gpu, TerminalRenderer, Theme};

fn render_readback(
    gpu: &Gpu,
    renderer: &mut TerminalRenderer,
    width: u32,
    height: u32,
) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
    let (_, _, device, queue) = gpu.handles();
    let target = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("tron3d test target"),
        size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let view = target.create_view(&wgpu::TextureViewDescriptor::default());
    let padded = (width * 4).next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
    let readback = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("tron3d readback"),
        size: u64::from(padded * height),
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("tron3d test") });
    renderer.render_to_view(&mut encoder, &view, None);
    encoder.copy_texture_to_buffer(
        target.as_image_copy(),
        wgpu::TexelCopyBufferInfo {
            buffer: &readback,
            layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(padded), rows_per_image: None },
        },
        wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
    );
    queue.submit([encoder.finish()]);

    let (tx, rx) = std::sync::mpsc::channel();
    readback.slice(..).map_async(wgpu::MapMode::Read, move |r| {
        let _ = tx.send(r);
    });
    device.poll(wgpu::PollType::wait_indefinitely())?;
    rx.recv()??;
    let mapped = readback.slice(..).get_mapped_range()?;
    let mut out = Vec::with_capacity((width * height * 4) as usize);
    for row in mapped.chunks(padded as usize).take(height as usize) {
        out.extend_from_slice(&row[..(width * 4) as usize]);
    }
    Ok(out)
}

#[test]
fn g3_glb_renders_into_terminal_viewport_and_orbits_cleanly() -> Result<(), Box<dyn std::error::Error>> {
    let Ok(mut fonts) = FontSystem::new("monospace", 12.0, 1.0) else {
        eprintln!("skipped: no monospace font");
        return Ok(());
    };
    let Ok(gpu) = pollster::block_on(Gpu::new()) else {
        eprintln!("skipped: no GPU");
        return Ok(());
    };

    let metrics = fonts.metrics();
    let (cols, rows) = (40usize, 18usize);
    let width = cols as u32 * metrics.width;
    let height = rows as u32 * metrics.height;

    let mut term = Terminal::new(cols, rows, 100);
    term.set_cell_pixels(metrics.width, metrics.height);
    let mut parser = Parser::new();

    // Hide cursor and place the procedural torus knot `.glb` inline via G3 protocol.
    parser.advance(&mut term, b"\x1b[?25l");
    let glb = build_demo_glb();
    let opts = PlaceOptions {
        cols: 32,
        rows: 14,
        shading: ShadingMode::Pbr,
        background: ViewportBackground::Transparent,
        ..PlaceOptions::default()
    };
    let seq = encode_transmit_and_place_inline(1, 0, &glb, true, &opts);
    parser.advance(&mut term, &seq);

    let mut snapshot = Snapshot::default();
    term.snapshot(&mut snapshot);
    assert_eq!(snapshot.scene3d_placements.len(), 1);

    let mut renderer = TerminalRenderer::new(
        gpu.clone(),
        wgpu::TextureFormat::Rgba8Unorm,
        width,
        height,
        metrics,
        [0.0, 0.0],
        Theme::default(),
    );
    renderer.set_center_grid(false);

    let mut scene3d = Scene3dRenderer::new(gpu.clone());
    assert!(scene3d.sync_and_render(&snapshot, metrics, &mut renderer));
    renderer.prepare(&snapshot, &mut fonts, true);
    let frame_a = render_readback(&gpu, &mut renderer, width, height)?;

    // Count lit non-background pixels inside the 3D viewport area.
    let bg = snapshot.palette.background;
    let lit_pixels = frame_a
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|px| {
            let dr = i32::from(px[0]) - i32::from(bg[0]);
            let dg = i32::from(px[1]) - i32::from(bg[1]);
            let db = i32::from(px[2]) - i32::from(bg[2]);
            dr.abs() + dg.abs() + db.abs() > 40
        })
        .count();
    assert!(lit_pixels > 500, "expected rendered 3D torus knot pixels, only saw {lit_pixels}");

    // Second render with unchanged camera must skip the 3D pass (idle caching).
    assert!(!scene3d.sync_and_render(&snapshot, metrics, &mut renderer));

    // Orbit the camera and verify the rendered pixels actually change.
    assert!(scene3d.orbit((1, 0), 90.0, 35.0));
    assert!(scene3d.sync_and_render(&snapshot, metrics, &mut renderer));
    renderer.prepare(&snapshot, &mut fonts, true);
    let frame_b = render_readback(&gpu, &mut renderer, width, height)?;
    assert_ne!(frame_a, frame_b, "orbiting camera must change rendered 3D viewport pixels");

    // Switch to portable wireframe mode and verify it renders cleanly too.
    assert!(scene3d.set_shading((1, 0), ShadingMode::Wireframe));
    assert!(scene3d.sync_and_render(&snapshot, metrics, &mut renderer));
    renderer.prepare(&snapshot, &mut fonts, true);
    let frame_wire = render_readback(&gpu, &mut renderer, width, height)?;
    assert_ne!(frame_b, frame_wire, "switching to wireframe must change rendered pixels");

    Ok(())
}

#[test]
fn u1_virtual_placeholder_clips_and_raycast_picks_named_node() -> Result<(), Box<dyn std::error::Error>> {
    use tron_3d::{build_inspector_demo_glb, placeholder_cell_str, placeholder_fg_rgb};
    use tron_core::InteractionMode;

    let Ok(mut fonts) = FontSystem::new("monospace", 12.0, 1.0) else {
        eprintln!("skipped: no monospace font");
        return Ok(());
    };
    let Ok(gpu) = pollster::block_on(Gpu::new()) else {
        eprintln!("skipped: no GPU");
        return Ok(());
    };

    let metrics = fonts.metrics();
    let (cols, rows) = (40usize, 18usize);
    let width = cols as u32 * metrics.width;
    let height = rows as u32 * metrics.height;

    let mut term = Terminal::new(cols, rows, 100);
    term.set_cell_pixels(metrics.width, metrics.height);
    let mut parser = Parser::new();

    // Load multi-node demo scene as a `U=1` virtual placement (24x12 logical cells) with `pick=1`.
    parser.advance(&mut term, b"\x1b[?25l");
    let glb = build_inspector_demo_glb();
    let opts = PlaceOptions {
        cols: 24,
        rows: 12,
        no_cursor_move: true,
        placeholder: true,
        shading: ShadingMode::Pbr,
        background: ViewportBackground::Transparent,
        interaction: InteractionMode::App,
        pick: true,
        ..PlaceOptions::default()
    };
    let seq = encode_transmit_and_place_inline(2, 1, &glb, true, &opts);
    parser.advance(&mut term, &seq);

    // Paint placeholder cells only in screen cols 6..30, rows 3..15 (clipped TUI pane!).
    let (r, g, b) = placeholder_fg_rgb(2);
    let mut paint = String::new();
    for tile_r in 0..12u32 {
        paint.push_str(&format!("\x1b[{};{}H\x1b[38;2;{r};{g};{b}m\x1b[58:2::0:0:1m", 3 + tile_r + 1, 6 + 1));
        for tile_c in 0..24u32 {
            if let Some(cell) = placeholder_cell_str(2, tile_r, tile_c) {
                paint.push_str(&cell);
            }
        }
    }
    paint.push_str("\x1b[0m");
    parser.advance(&mut term, paint.as_bytes());

    let mut snapshot = Snapshot::default();
    term.snapshot(&mut snapshot);

    let mut renderer = TerminalRenderer::new(
        gpu.clone(),
        wgpu::TextureFormat::Rgba8Unorm,
        width,
        height,
        metrics,
        [0.0, 0.0],
        Theme::default(),
    );
    renderer.set_center_grid(false);

    let mut scene3d = Scene3dRenderer::new(gpu.clone());
    assert!(scene3d.sync_and_render(&snapshot, metrics, &mut renderer));
    renderer.prepare(&snapshot, &mut fonts, true);
    // 24x12 = 288 U=1 placeholder cells must coalesce into 1 single GPU quad!
    assert_eq!(renderer.stats().image_quads, 1, "contiguous U=1 viewport should coalesce into 1 quad");
    let pixels = render_readback(&gpu, &mut renderer, width, height)?;

    // Center of the clipped virtual pane (screen col 18, row 9).
    let cx = f64::from(18 * metrics.width + metrics.width / 2);
    let cy = f64::from(9 * metrics.height + metrics.height / 2);
    let hit = scene3d
        .hit_test(&snapshot, cx, cy, metrics, [0.0, 0.0], 0.0)
        .ok_or("expected hit_test to find U=1 virtual placement")?;
    assert_eq!(hit.key(), (2, 1));
    assert!(hit.pick);

    // Outside the clipped pane (col 1, row 1) must NOT hit!
    let miss =
        scene3d.hit_test(&snapshot, f64::from(metrics.width), f64::from(metrics.height), metrics, [0.0, 0.0], 0.0);
    assert!(miss.is_none());

    // Raycast across the center of the scene and verify we hit a named node (e.g. TorusKnot).
    let mut picked = None;
    for dy in [-12.0, -6.0, 0.0, 6.0, 12.0] {
        for dx in [-12.0, -6.0, 0.0, 6.0, 12.0] {
            if let Some(res) = scene3d.pick(&hit, cx + dx, cy + dy) {
                picked = Some(res);
                break;
            }
        }
        if picked.is_some() {
            break;
        }
    }
    let res = picked.ok_or("expected raycast pick to intersect TorusKnot/OrbitRing near viewport center")?;
    assert!(res.node_name.is_some(), "expected named node hit, got {res:?}");

    // Verify rendered pixels appeared inside the virtual pane and stayed clear in corner (col 0, row 0).
    let bg = snapshot.palette.background;
    let corner_px = &pixels[0..4];
    assert_eq!(corner_px[..3], bg, "corner outside U=1 pane must remain untouched background");

    // Punch a 4x2 modal cutout in the middle of the U=1 pane and verify coalescing produces 4 quads (top/left/right/bottom).
    parser.advance(&mut term, b"\x1b[8;16H    \x1b[9;16H    ");
    term.snapshot(&mut snapshot);
    let _ = scene3d.sync_and_render(&snapshot, metrics, &mut renderer);
    renderer.prepare(&snapshot, &mut fonts, true);
    assert_eq!(renderer.stats().image_quads, 4, "U=1 viewport with interior cutout should coalesce into 4 quads");
    Ok(())
}

#[test]
fn stl_mesh_ply_point_cloud_animation_msaa_and_inertia_render_cleanly() -> Result<(), Box<dyn std::error::Error>> {
    use std::time::{Duration, Instant};

    use tron_3d::{
        build_demo_ply_cloud, build_demo_stl, build_inspector_demo_glb, encode_transmit_and_place_inline_format,
    };
    use tron_core::{AnimationMode, AssetFormat};

    let Ok(mut fonts) = FontSystem::new("monospace", 12.0, 1.0) else {
        eprintln!("skipped: no monospace font");
        return Ok(());
    };
    let Ok(gpu) = pollster::block_on(Gpu::new()) else {
        eprintln!("skipped: no GPU");
        return Ok(());
    };

    let metrics = fonts.metrics();
    let (cols, rows) = (40usize, 18usize);
    let width = cols as u32 * metrics.width;
    let height = rows as u32 * metrics.height;

    let count_lit = |frame: &[u8], bg: [u8; 3]| -> usize {
        frame
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|px| {
                let dr = i32::from(px[0]) - i32::from(bg[0]);
                let dg = i32::from(px[1]) - i32::from(bg[1]);
                let db = i32::from(px[2]) - i32::from(bg[2]);
                dr.abs() + dg.abs() + db.abs() > 35
            })
            .count()
    };

    let mut renderer = TerminalRenderer::new(
        gpu.clone(),
        wgpu::TextureFormat::Rgba8Unorm,
        width,
        height,
        metrics,
        [0.0, 0.0],
        Theme::default(),
    );
    renderer.set_center_grid(false);
    let mut scene3d = Scene3dRenderer::new(gpu.clone());
    assert!(scene3d.msaa_sample_count().is_none(), "3D pipelines must stay lazy until first scene");

    // 1. Render a binary `.stl` mesh through G3.
    let mut term = Terminal::new(cols, rows, 100);
    term.set_cell_pixels(metrics.width, metrics.height);
    let mut parser = Parser::new();
    parser.advance(&mut term, b"\x1b[?25l");
    let stl = build_demo_stl();
    let opts = PlaceOptions { cols: 28, rows: 14, ..PlaceOptions::default() };
    let seq = encode_transmit_and_place_inline_format(10, 0, AssetFormat::Stl, &stl, true, &opts);
    parser.advance(&mut term, &seq);
    let mut snap = Snapshot::default();
    term.snapshot(&mut snap);
    assert!(scene3d.sync_and_render(&snap, metrics, &mut renderer));
    assert!(matches!(scene3d.msaa_sample_count(), Some(1 | 4)));
    renderer.prepare(&snap, &mut fonts, true);
    let stl_frame = render_readback(&gpu, &mut renderer, width, height)?;
    assert!(count_lit(&stl_frame, snap.palette.background) > 300, "expected lit STL pixels");

    // 2. Render a `.ply` point cloud through G3 (instanced circular point splats).
    parser.advance(&mut term, b"\x1b[2J\x1b[H");
    let ply = build_demo_ply_cloud();
    let seq = encode_transmit_and_place_inline_format(11, 0, AssetFormat::Ply, &ply, true, &opts);
    parser.advance(&mut term, &seq);
    term.snapshot(&mut snap);
    assert!(scene3d.sync_and_render(&snap, metrics, &mut renderer));
    renderer.prepare(&snap, &mut fonts, true);
    let ply_frame = render_readback(&gpu, &mut renderer, width, height)?;
    assert!(count_lit(&ply_frame, snap.palette.background) > 250, "expected lit PLY point splat pixels");

    // 3. Render an animated `.glb` (`anim=play`) and verify `tick()` advances frames + orbit inertia decays.
    parser.advance(&mut term, b"\x1b[2J\x1b[H");
    let glb = build_inspector_demo_glb();
    let anim_opts =
        PlaceOptions { cols: 28, rows: 14, animation: AnimationMode::Play { clip: 0 }, ..PlaceOptions::default() };
    let seq = encode_transmit_and_place_inline_format(12, 0, AssetFormat::Glb, &glb, true, &anim_opts);
    parser.advance(&mut term, &seq);
    term.snapshot(&mut snap);
    assert!(scene3d.sync_and_render(&snap, metrics, &mut renderer));
    assert!(scene3d.needs_animation(&snap), "anim=play scene should request continuous animation frames");
    renderer.prepare(&snap, &mut fonts, true);
    let anim_frame_0 = render_readback(&gpu, &mut renderer, width, height)?;

    // Advance animation by several ticks (300ms total) and verify rendered pixels move.
    let mut now = Instant::now();
    for _ in 0..10 {
        now += Duration::from_millis(30);
        assert!(scene3d.tick(&snap, now));
    }
    assert!(scene3d.sync_and_render(&snap, metrics, &mut renderer));
    renderer.prepare(&snap, &mut fonts, true);
    let anim_frame_1 = render_readback(&gpu, &mut renderer, width, height)?;
    assert_ne!(anim_frame_0, anim_frame_1, "anim=play should advance animated glTF meshes");

    // Test smooth orbit inertia: drag -> orbit -> release -> tick smoothly coasts camera.
    scene3d.begin_drag((12, 0));
    let yaw_before = scene3d.camera((12, 0)).ok_or("missing camera")?.yaw;
    scene3d.orbit((12, 0), 40.0, 12.0);
    let yaw_after_drag = scene3d.camera((12, 0)).ok_or("missing camera")?.yaw;
    assert_ne!(yaw_before, yaw_after_drag);
    scene3d.end_drag((12, 0));
    now += Duration::from_millis(16);
    assert!(scene3d.tick(&snap, now));
    let yaw_coasting = scene3d.camera((12, 0)).ok_or("missing camera")?.yaw;
    assert_ne!(yaw_after_drag, yaw_coasting, "released orbit drag should coast via inertia");

    Ok(())
}

#[cfg(unix)]
#[test]
fn external_gpu_surface_streams_live_frames_over_socket_with_zero_pty_bytes() -> Result<(), Box<dyn std::error::Error>>
{
    use std::os::fd::AsFd;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use rustix::mm::{MapFlags, ProtFlags, mmap, munmap};
    use tron_3d::{
        ExternalPixelFormat, ExternalSurfaceServer, SurfaceClient, create_shm_fd, encode_transmit_and_place_external,
    };

    let Ok(mut fonts) = FontSystem::new("monospace", 12.0, 1.0) else {
        eprintln!("skipped: no monospace font");
        return Ok(());
    };
    let Ok(gpu) = pollster::block_on(Gpu::new()) else {
        eprintln!("skipped: no GPU");
        return Ok(());
    };

    let wakes = Arc::new(AtomicUsize::new(0));
    let wakes_cb = wakes.clone();
    let server = ExternalSurfaceServer::start(Arc::new(move || {
        wakes_cb.fetch_add(1, Ordering::Relaxed);
    }))?;

    // Producer creates a 64x64 RGBA8 shared-memory surface and fills it solid bright cyan.
    const W: u32 = 64;
    const H: u32 = 64;
    const BYTES: usize = (W * H * 4) as usize;
    let fd = create_shm_fd(BYTES)?;
    // SAFETY: `fd` is freshly created with size `BYTES`.
    let ptr =
        unsafe { mmap(std::ptr::null_mut(), BYTES, ProtFlags::READ | ProtFlags::WRITE, MapFlags::SHARED, &fd, 0) }
            .map_err(std::io::Error::from)?;
    {
        // SAFETY: `ptr` maps `BYTES` writable bytes until `munmap` below.
        let pixels = unsafe { std::slice::from_raw_parts_mut(ptr.cast::<u8>(), BYTES) };
        for px in pixels.as_chunks_mut::<4>().0 {
            *px = [0, 230, 255, 255];
        }
    }

    let mut client = SurfaceClient::connect(server.socket_path(), server.token())?;
    let handle = client.register_shm(fd.as_fd(), W, H, ExternalPixelFormat::Rgba8, W * 4, 0)?;

    let metrics = fonts.metrics();
    let (cols, rows) = (32usize, 14usize);
    let width = cols as u32 * metrics.width;
    let height = rows as u32 * metrics.height;

    let mut term = Terminal::new(cols, rows, 100);
    term.set_cell_pixels(metrics.width, metrics.height);
    term.scene3d_mut().set_external_surfaces(true);
    let mut parser = Parser::new();
    parser.advance(&mut term, b"\x1b[?25l");
    let opts = PlaceOptions { cols: 20, rows: 10, ..PlaceOptions::default() };
    let seq = encode_transmit_and_place_external(42, 0, &handle, &opts);
    parser.advance(&mut term, &seq);

    let mut snap = Snapshot::default();
    term.snapshot(&mut snap);

    let mut renderer = TerminalRenderer::new(
        gpu.clone(),
        wgpu::TextureFormat::Rgba8Unorm,
        width,
        height,
        metrics,
        [0.0, 0.0],
        Theme::default(),
    );
    renderer.set_center_grid(false);

    let mut scene3d = Scene3dRenderer::new(gpu.clone());
    scene3d.set_external_surfaces(server.registry());

    assert!(scene3d.sync_and_render(&snap, metrics, &mut renderer));
    assert!(scene3d.has_external_surfaces());
    // External surfaces must NOT allocate 3D WGSL mesh pipelines unnecessarily!
    assert!(scene3d.msaa_sample_count().is_none(), "external surface alone should not spin up 3D mesh pipelines");
    renderer.prepare(&snap, &mut fonts, true);
    let frame_cyan = render_readback(&gpu, &mut renderer, width, height)?;

    // Center of the placed 20x10 viewport should be bright cyan (~[0, 230, 255]).
    let sample_x = (10 * metrics.width) as usize;
    let sample_y = (5 * metrics.height) as usize;
    let off = (sample_y * width as usize + sample_x) * 4;
    assert!(frame_cyan[off] < 20 && frame_cyan[off + 1] > 200 && frame_cyan[off + 2] > 230, "expected cyan pixel");

    // Mutate shared memory to bright magenta and call `present` — ZERO bytes sent to `parser`!
    {
        // SAFETY: `ptr` still maps `BYTES` writable bytes.
        let pixels = unsafe { std::slice::from_raw_parts_mut(ptr.cast::<u8>(), BYTES) };
        for px in pixels.as_chunks_mut::<4>().0 {
            *px = [255, 20, 210, 255];
        }
    }
    let gen2 = client.present(&handle)?;
    assert_eq!(gen2, 2);
    assert!(wakes.load(Ordering::Relaxed) >= 2);

    assert!(scene3d.sync_and_render(&snap, metrics, &mut renderer));
    renderer.prepare(&snap, &mut fonts, true);
    let frame_magenta = render_readback(&gpu, &mut renderer, width, height)?;
    assert!(
        frame_magenta[off] > 230 && frame_magenta[off + 1] < 40 && frame_magenta[off + 2] > 180,
        "expected live magenta update with zero PTY traffic, got {:?}",
        &frame_magenta[off..off + 4]
    );

    client.unregister(&handle)?;
    // SAFETY: matches the `mmap` call above.
    let _ = unsafe { munmap(ptr, BYTES) };
    Ok(())
}
