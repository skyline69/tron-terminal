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
