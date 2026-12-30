//! Demonstrates Phase 3.3 zero-PTY local GPU surface streaming into a running Tron
//! window via `$TRON_SURFACE_SOCK` + `$TRON_SURFACE_TOKEN` and `G3` `f=ext,t=e`.
//!
//! Run inside Tron:
//! ```sh
//! cargo run -p tron-3d --features external --example external_surface
//! ```

#[cfg(unix)]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    use std::io::{self, Write};
    use std::os::fd::AsFd;
    use std::thread;
    use std::time::{Duration, Instant};

    use rustix::mm::{MapFlags, ProtFlags, mmap, munmap};
    use tron_3d::external::{ExternalPixelFormat, SurfaceClient, create_shm_fd};
    use tron_3d::{DeleteSelector, PlaceOptions, encode_delete, encode_transmit_and_place_external};
    use tron_core::InteractionMode;

    const W: u32 = 320;
    const H: u32 = 200;
    const STRIDE: u32 = W * 4;
    const BYTES: usize = (STRIDE * H) as usize;

    let mut client = SurfaceClient::connect_env()?;
    let fd = create_shm_fd(BYTES)?;
    // SAFETY: `fd` is freshly created and sized to `BYTES` bytes.
    let ptr =
        unsafe { mmap(std::ptr::null_mut(), BYTES, ProtFlags::READ | ProtFlags::WRITE, MapFlags::SHARED, &fd, 0) }
            .map_err(io::Error::from)?;
    let handle = client.register_shm(fd.as_fd(), W, H, ExternalPixelFormat::Rgba8, STRIDE, 0)?;

    // Place once in-band via G3 (`f=ext,t=e`). Every subsequent frame streams over
    // shared memory with zero PTY bytes!
    let opts =
        PlaceOptions { cols: 44, rows: 16, interaction: InteractionMode::None, quiet: 1, ..PlaceOptions::default() };
    let mut stdout = io::stdout().lock();
    stdout.write_all(&encode_transmit_and_place_external(77, 0, &handle, &opts))?;
    stdout.write_all(b"\nStreaming 120 frames via $TRON_SURFACE_SOCK (0 PTY bytes/frame)...\n")?;
    stdout.flush()?;

    let start = Instant::now();
    for _ in 0..120 {
        let t = start.elapsed().as_secs_f32();
        // SAFETY: `ptr` is valid for `BYTES` writable bytes until `munmap` below.
        let pixels = unsafe { std::slice::from_raw_parts_mut(ptr.cast::<u8>(), BYTES) };
        for y in 0..H {
            let fy = y as f32 / H as f32;
            for x in 0..W {
                let fx = x as f32 / W as f32;
                let wave = ((fx * 8.0 + t * 3.0).sin() + (fy * 6.0 - t * 2.3).cos()) * 0.5 + 0.5;
                let r = (30.0 + 185.0 * wave) as u8;
                let g = (190.0 - 110.0 * fx + 55.0 * (t + fy * 4.0).sin().abs()) as u8;
                let b = (210.0 + 45.0 * (1.0 - wave)) as u8;
                let idx = (y * STRIDE + x * 4) as usize;
                pixels[idx] = r;
                pixels[idx + 1] = g;
                pixels[idx + 2] = b;
                pixels[idx + 3] = 255;
            }
        }
        client.present(&handle)?;
        thread::sleep(Duration::from_millis(16));
    }

    let _ = client.unregister(&handle);
    let _ = stdout.write_all(&encode_delete(DeleteSelector::Asset(77), 1));
    let _ = stdout.flush();
    // SAFETY: `ptr` and `BYTES` match the `mmap` call above.
    let _ = unsafe { munmap(ptr, BYTES) };
    Ok(())
}

#[cfg(not(unix))]
fn main() {
    eprintln!("external_surface requires a Unix platform");
}
