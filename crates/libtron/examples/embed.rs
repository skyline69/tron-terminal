//! Minimal standalone embedder demonstrating `libtron` without `crates/tron`.
//!
//! Spawns a live PTY command via [`libtron::Session`], waits for output, renders
//! the terminal snapshot into an offscreen `wgpu::TextureView` via
//! [`libtron::TerminalRenderer`], and optionally saves a PNG screenshot if an
//! output path is passed as the first argument.
//!
//! Run:
//! ```sh
//! cargo run -p libtron --features pty,render --example embed -- /tmp/libtron-embed.png
//! ```

use std::fs::File;
use std::io::BufWriter;
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use libtron::session::WakeCallback;
use libtron::{FontSystem, Gpu, Session, Snapshot, SpawnOptions, TerminalRenderer, Theme};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let output_path = std::env::args_os().nth(1).map(PathBuf::from);

    let mut fonts = FontSystem::new("monospace", 14.0, 1.0)?;
    let metrics = fonts.metrics();
    let (cols, rows) = (64usize, 12usize);
    let padding = [12.0f32, 12.0];
    let width = cols as u32 * metrics.width + (padding[0] as u32) * 2;
    let height = rows as u32 * metrics.height + (padding[1] as u32) * 2;

    let woke = Arc::new((Mutex::new(false), Condvar::new()));
    let signal = woke.clone();
    let on_wake: WakeCallback = Arc::new(move || {
        if let Ok(mut ready) = signal.0.lock() {
            *ready = true;
            signal.1.notify_all();
        }
    });

    let options = SpawnOptions {
        program: Some("/bin/sh".into()),
        args: vec![
            "-c".into(),
            "printf '\\033[1;36mlibtron\\033[0m standalone embed example\\r\\n\\033[32mOK\\033[0m  grid=%sx%s\\r\\n' 64 12"
                .into(),
        ],
        term: "xterm-256color".into(),
        ..SpawnOptions::default()
    };

    let session = Session::spawn(
        cols,
        rows,
        1_000,
        (metrics.width.min(u32::from(u16::MAX)) as u16, metrics.height.min(u32::from(u16::MAX)) as u16),
        &options,
        on_wake,
    )?;

    let deadline = Instant::now() + Duration::from_secs(5);
    while !session.exited() && Instant::now() < deadline {
        let ready = woke.0.lock().map_err(|_| std::io::Error::other("wake mutex poisoned"))?;
        let remaining = deadline.saturating_duration_since(Instant::now());
        let (mut guard, _) = woke
            .1
            .wait_timeout(ready, remaining.min(Duration::from_millis(50)))
            .map_err(|_| std::io::Error::other("wake condvar poisoned"))?;
        *guard = false;
    }

    let mut snapshot = Snapshot::default();
    session.snapshot(&mut snapshot);

    let gpu = pollster::block_on(Gpu::new())?;
    let format = wgpu::TextureFormat::Rgba8Unorm;
    let mut renderer = TerminalRenderer::new(gpu.clone(), format, width, height, metrics, padding, Theme::default());
    renderer.prepare(&snapshot, &mut fonts, true);

    let (_, _, device, queue) = gpu.handles();
    let target = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("libtron embed target"),
        size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let view = target.create_view(&wgpu::TextureViewDescriptor::default());

    let padded_row = (width * 4).next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
    let readback = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("libtron embed readback"),
        size: u64::from(padded_row * height),
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });

    let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("embed frame") });
    renderer.render_to_view(&mut encoder, &view, None);
    encoder.copy_texture_to_buffer(
        target.as_image_copy(),
        wgpu::TexelCopyBufferInfo {
            buffer: &readback,
            layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(padded_row), rows_per_image: None },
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
    let mapped = readback.slice(..).get_mapped_range()?;

    let stats = renderer.stats();
    println!(
        "rendered {}x{} ({:?}) via {} ({}): {} quads, {} glyphs",
        width, height, format, stats.adapter, stats.backend, stats.quads.0, stats.glyphs
    );

    if let Some(path) = output_path {
        let mut rgba = Vec::with_capacity((width * height * 4) as usize);
        for row in mapped.chunks(padded_row as usize).take(height as usize) {
            rgba.extend_from_slice(&row[..(width * 4) as usize]);
        }
        let file = File::create(&path)?;
        let mut png = png::Encoder::new(BufWriter::new(file), width, height);
        png.set_color(png::ColorType::Rgba);
        png.set_depth(png::BitDepth::Eight);
        let mut writer = png.write_header()?;
        writer.write_image_data(&rgba)?;
        println!("wrote {}", path.display());
    }

    Ok(())
}
