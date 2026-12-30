//! Integration test for surface-agnostic [`TerminalRenderer`] and
//! [`ViewportTexture`] compositing into a caller-owned `wgpu::TextureView`.

use tron_core::{Parser, Snapshot, Terminal};
use tron_font::FontSystem;
use tron_render::{Gpu, TerminalRenderer, Theme, ViewportKey, ViewportNamespace, ViewportPlacement, ViewportTexture};

#[test]
fn offscreen_terminal_renderer_composites_viewport_texture() -> Result<(), Box<dyn std::error::Error>> {
    let Ok(mut fonts) = FontSystem::new("monospace", 12.0, 1.0) else {
        eprintln!("skipped: no monospace font");
        return Ok(());
    };
    let Ok(base_gpu) = pollster::block_on(Gpu::new()) else {
        eprintln!("skipped: no GPU");
        return Ok(());
    };
    // Exercise `Gpu::from_external` using cloned handles.
    let (instance, adapter, device, queue) = base_gpu.handles();
    let gpu = Gpu::from_external(instance.clone(), adapter.clone(), device.clone(), queue.clone());
    let format = wgpu::TextureFormat::Rgba8Unorm;
    let metrics = fonts.metrics();
    let (cols, rows) = (20usize, 8usize);
    let width = cols as u32 * metrics.width;
    let height = rows as u32 * metrics.height;

    let mut renderer = TerminalRenderer::new(gpu.clone(), format, width, height, metrics, [0.0, 0.0], Theme::default());
    renderer.set_center_grid(false);

    let mut term = Terminal::new(cols, rows, 100);
    let mut parser = Parser::new();
    let mut snapshot = Snapshot::default();
    parser.advance(&mut term, b"\x1b[?25lhello world\r\n");
    term.snapshot(&mut snapshot);

    // Create a solid magenta external viewport texture (premultiplied RGBA).
    let (_, _, device, queue) = gpu.handles();
    let vp_tex = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("test viewport"),
        size: wgpu::Extent3d { width: 2, height: 2, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    let magenta: [u8; 16] = [255, 0, 255, 255, 255, 0, 255, 255, 255, 0, 255, 255, 255, 0, 255, 255];
    queue.write_texture(
        wgpu::TexelCopyTextureInfo {
            texture: &vp_tex,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        &magenta,
        wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(8), rows_per_image: Some(2) },
        wgpu::Extent3d { width: 2, height: 2, depth_or_array_layers: 1 },
    );
    let vp_view = vp_tex.create_view(&wgpu::TextureViewDescriptor::default());

    let key = ViewportKey { namespace: ViewportNamespace::Scene3d, asset_id: 1, placement_id: 0 };
    assert!(renderer.set_viewport_texture(key, Some(ViewportTexture { view: vp_view, size: [2, 2], generation: 1 })));
    assert!(renderer.set_viewport_placements(vec![ViewportPlacement {
        key,
        line: snapshot.top_line + 2,
        col: 4,
        cols: 6,
        rows: 3,
        offset_x: 0,
        offset_y: 0,
        z: 1,
        alt_screen: false,
        virtual_placement: false,
        uv: [0.0, 0.0, 1.0, 1.0],
    }]));

    renderer.prepare(&snapshot, &mut fonts, true);

    let target_tex = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("offscreen target"),
        size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let target_view = target_tex.create_view(&wgpu::TextureViewDescriptor::default());

    let padded = (width * 4).next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
    let readback = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("readback"),
        size: u64::from(padded * height),
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });

    let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("offscreen test") });
    renderer.render_to_view(&mut encoder, &target_view, None);
    encoder.copy_texture_to_buffer(
        target_tex.as_image_copy(),
        wgpu::TexelCopyBufferInfo {
            buffer: &readback,
            layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(padded), rows_per_image: None },
        },
        wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
    );
    queue.submit([encoder.finish()]);

    let (tx, rx) = std::sync::mpsc::channel();
    readback.slice(..).map_async(wgpu::MapMode::Read, move |res| {
        let _ = tx.send(res);
    });
    device.poll(wgpu::PollType::wait_indefinitely())?;
    rx.recv()??;
    let data = readback.slice(..).get_mapped_range()?;

    // Sample the center of the placed viewport (col 6, row 3).
    let sx = 6 * metrics.width + metrics.width / 2;
    let sy = 3 * metrics.height + metrics.height / 2;
    let off = (sy * padded + sx * 4) as usize;
    let pixel = &data[off..off + 4];
    assert_eq!(pixel, &[255, 0, 255, 255], "expected magenta viewport pixel at ({sx}, {sy}), got {pixel:?}");

    // Sample an untouched background cell outside the viewport (col 18, row 7).
    let bx = 18 * metrics.width + metrics.width / 2;
    let by = 7 * metrics.height + metrics.height / 2;
    let boff = (by * padded + bx * 4) as usize;
    let bg_pixel = &data[boff..boff + 4];
    assert_ne!(bg_pixel, &[255, 0, 255, 255], "background cell should not be magenta");
    Ok(())
}
