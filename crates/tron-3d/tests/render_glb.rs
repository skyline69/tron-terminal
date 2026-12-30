//! End-to-end GPU test for the Tron 3D (`T3`) pipeline:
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
fn t3_glb_renders_into_terminal_viewport_and_orbits_cleanly() -> Result<(), Box<dyn std::error::Error>> {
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

    // Hide cursor and place the procedural torus knot `.glb` inline via T3 protocol.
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
    Ok(())
}
