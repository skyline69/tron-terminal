//! Local zero-copy external GPU surfaces (`$TRON_SURFACE_SOCK` + `$TRON_SURFACE_TOKEN`).
//!
//! Enables local native processes (Blender Cycles/Eevee bridges, Bevy, Godot,
//! CUDA/PyTorch visualizers) to share GPU textures directly with Tron over a
//! private Unix domain socket (`0o600`), then position/layer/clip them in-band
//! via `ESC _ G3a=T,i=<id>,f=ext,t=e;<b64-handle> ESC \`.
//!
//! Supported backing transports:
//! - **Linux `DMA-BUF`**: zero-copy GPU memory fd over `SCM_RIGHTS`, imported via
//!   `wgpu::hal::api::Vulkan` (`VK_EXT_external_memory_dma_buf`).
//! - **macOS `IOSurface`**: zero-copy `IOSurfaceID`, imported via
//!   `wgpu::hal::api::Metal` (`MTLDevice::newTextureWithDescriptor:iosurface:plane:`).
//! - **POSIX `SHM`**: portable shared-memory fd over `SCM_RIGHTS` (`mmap`), giving
//!   zero-PTY-overhead frame streaming on every Unix platform and GPU backend.

use std::io::{self, Read, Write};
use std::mem::MaybeUninit;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use rustix::fs::{Mode, ftruncate};
use rustix::io::{IoSlice, IoSliceMut};
use rustix::net::{
    RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, SendAncillaryBuffer, SendAncillaryMessage, SendFlags,
    recvmsg, sendmsg,
};
use rustix::shm;
use serde::{Deserialize, Serialize};

/// Environment variable pointing local child processes at Tron's surface socket.
pub const SURFACE_SOCK_ENV: &str = "TRON_SURFACE_SOCK";
/// Environment variable holding the per-instance capability token required on `$TRON_SURFACE_SOCK`.
pub const SURFACE_TOKEN_ENV: &str = "TRON_SURFACE_TOKEN";
/// Maximum width or height accepted for an external surface.
pub const MAX_EXTERNAL_DIM: u32 = 4096;
/// Maximum JSON request/response frame size on the surface socket.
const MAX_FRAME_JSON_BYTES: usize = 64 * 1024;

static NEXT_SHM_SEQ: AtomicU64 = AtomicU64::new(1);

/// Errors returned by external surface IPC and GPU import operations.
#[derive(Debug, thiserror::Error)]
pub enum ExternalSurfaceError {
    #[error("external surface I/O failed: {0}")]
    Io(#[from] io::Error),
    #[error("external surface JSON codec error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("missing environment variable `{0}`")]
    MissingEnv(&'static str),
    #[error("protocol error: {0}")]
    Protocol(String),
    #[error("surface server rejected request: {0}")]
    ServerError(String),
    #[error("unsupported GPU backend: {0}")]
    UnsupportedBackend(&'static str),
    #[error("failed to import external GPU surface: {0}")]
    ImportFailed(String),
}

/// Pixel format of an external surface (premultiplied alpha, unorm8 channels).
#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ExternalPixelFormat {
    Rgba8,
    Bgra8,
}

impl ExternalPixelFormat {
    #[cfg(feature = "render")]
    pub fn to_wgpu(self) -> wgpu::TextureFormat {
        match self {
            Self::Rgba8 => wgpu::TextureFormat::Rgba8Unorm,
            Self::Bgra8 => wgpu::TextureFormat::Bgra8Unorm,
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "lowercase")]
enum SurfaceRequest {
    Register {
        token: String,
        kind: SurfaceTransportKind,
        width: u32,
        height: u32,
        format: ExternalPixelFormat,
        #[serde(default)]
        stride: u64,
        #[serde(default)]
        offset: u64,
        #[serde(default)]
        modifier: u64,
        #[serde(default)]
        iosurface_id: u32,
        #[serde(default)]
        plane: u32,
    },
    Present {
        token: String,
        handle: String,
    },
    Unregister {
        token: String,
        handle: String,
    },
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum SurfaceTransportKind {
    DmaBuf,
    IoSurface,
    Shm,
}

#[derive(Serialize, Deserialize)]
struct SurfaceResponse {
    ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    handle: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    generation: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

/// Client for local producers (CLIs, Blender bridges, Bevy/PyTorch apps) to register
/// zero-copy GPU surfaces with Tron over `$TRON_SURFACE_SOCK`.
pub struct SurfaceClient {
    stream: UnixStream,
    token: String,
}

impl SurfaceClient {
    /// Connects using `$TRON_SURFACE_SOCK` and `$TRON_SURFACE_TOKEN` from the process environment.
    pub fn connect_env() -> Result<Self, ExternalSurfaceError> {
        let sock = std::env::var(SURFACE_SOCK_ENV).map_err(|_| ExternalSurfaceError::MissingEnv(SURFACE_SOCK_ENV))?;
        let token =
            std::env::var(SURFACE_TOKEN_ENV).map_err(|_| ExternalSurfaceError::MissingEnv(SURFACE_TOKEN_ENV))?;
        Self::connect(sock, token)
    }

    /// Connects explicitly to `socket_path` authenticating with `token`.
    pub fn connect(socket_path: impl AsRef<Path>, token: impl Into<String>) -> Result<Self, ExternalSurfaceError> {
        let stream = UnixStream::connect(socket_path)?;
        Ok(Self { stream, token: token.into() })
    }

    /// Registers a Linux `DMA-BUF` file descriptor and returns its opaque handle for `G3` `f=ext,t=e`.
    #[allow(clippy::too_many_arguments)]
    pub fn register_dmabuf(
        &mut self,
        fd: BorrowedFd<'_>,
        width: u32,
        height: u32,
        format: ExternalPixelFormat,
        stride: u64,
        offset: u64,
        modifier: u64,
    ) -> Result<String, ExternalSurfaceError> {
        let req = SurfaceRequest::Register {
            token: self.token.clone(),
            kind: SurfaceTransportKind::DmaBuf,
            width,
            height,
            format,
            stride,
            offset,
            modifier,
            iosurface_id: 0,
            plane: 0,
        };
        let resp = self.roundtrip(&req, Some(fd))?;
        resp.handle.ok_or_else(|| ExternalSurfaceError::Protocol("missing handle in response".into()))
    }

    /// Registers a macOS `IOSurfaceID` and returns its opaque handle for `G3` `f=ext,t=e`.
    pub fn register_iosurface(
        &mut self,
        iosurface_id: u32,
        width: u32,
        height: u32,
        format: ExternalPixelFormat,
        plane: u32,
    ) -> Result<String, ExternalSurfaceError> {
        let req = SurfaceRequest::Register {
            token: self.token.clone(),
            kind: SurfaceTransportKind::IoSurface,
            width,
            height,
            format,
            stride: 0,
            offset: 0,
            modifier: 0,
            iosurface_id,
            plane,
        };
        let resp = self.roundtrip(&req, None)?;
        resp.handle.ok_or_else(|| ExternalSurfaceError::Protocol("missing handle in response".into()))
    }

    /// Registers a POSIX shared-memory file descriptor containing premultiplied RGBA8/BGRA8 pixels.
    pub fn register_shm(
        &mut self,
        fd: BorrowedFd<'_>,
        width: u32,
        height: u32,
        format: ExternalPixelFormat,
        stride: u32,
        offset: u64,
    ) -> Result<String, ExternalSurfaceError> {
        let req = SurfaceRequest::Register {
            token: self.token.clone(),
            kind: SurfaceTransportKind::Shm,
            width,
            height,
            format,
            stride: u64::from(stride),
            offset,
            modifier: 0,
            iosurface_id: 0,
            plane: 0,
        };
        let resp = self.roundtrip(&req, Some(fd))?;
        resp.handle.ok_or_else(|| ExternalSurfaceError::Protocol("missing handle in response".into()))
    }

    /// Notifies Tron that a new frame is ready in the shared surface (zero PTY traffic).
    pub fn present(&mut self, handle: &str) -> Result<u64, ExternalSurfaceError> {
        let req = SurfaceRequest::Present { token: self.token.clone(), handle: handle.to_owned() };
        let resp = self.roundtrip(&req, None)?;
        Ok(resp.generation.unwrap_or(1))
    }

    /// Releases a previously registered external surface.
    pub fn unregister(&mut self, handle: &str) -> Result<(), ExternalSurfaceError> {
        let req = SurfaceRequest::Unregister { token: self.token.clone(), handle: handle.to_owned() };
        let _ = self.roundtrip(&req, None)?;
        Ok(())
    }

    fn roundtrip(
        &mut self,
        req: &SurfaceRequest,
        fd: Option<BorrowedFd<'_>>,
    ) -> Result<SurfaceResponse, ExternalSurfaceError> {
        let bytes = serde_json::to_vec(req)?;
        send_msg(&mut self.stream, &bytes, fd)?;
        let Some((reply_bytes, _)) = recv_msg(&self.stream)? else {
            return Err(ExternalSurfaceError::Protocol("server closed connection".into()));
        };
        let resp: SurfaceResponse = serde_json::from_slice(&reply_bytes)?;
        if !resp.ok {
            return Err(ExternalSurfaceError::ServerError(resp.error.unwrap_or_else(|| "request rejected".into())));
        }
        Ok(resp)
    }
}

/// Allocates an unlinked POSIX shared-memory file descriptor of `size` bytes,
/// suitable for passing to [`SurfaceClient::register_shm`].
pub fn create_shm_fd(size: usize) -> io::Result<OwnedFd> {
    let pid = std::process::id();
    let seq = NEXT_SHM_SEQ.fetch_add(1, Ordering::Relaxed);
    let name = format!("/tron-ext-{pid}-{seq}");
    let fd =
        shm::open(name.as_str(), shm::OFlags::CREATE | shm::OFlags::EXCL | shm::OFlags::RDWR, Mode::RUSR | Mode::WUSR)
            .map_err(io::Error::from)?;
    let _ = shm::unlink(name.as_str());
    ftruncate(&fd, size as u64).map_err(io::Error::from)?;
    Ok(fd)
}

fn send_msg(stream: &mut UnixStream, json: &[u8], fd: Option<BorrowedFd<'_>>) -> io::Result<()> {
    let len = u32::try_from(json.len()).map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "frame too large"))?;
    let mut framed = Vec::with_capacity(4 + json.len());
    framed.extend_from_slice(&len.to_le_bytes());
    framed.extend_from_slice(json);

    let Some(fd) = fd else {
        return stream.write_all(&framed);
    };

    let fds = [fd];
    let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
    let mut anc = SendAncillaryBuffer::new(&mut space);
    if !anc.push(SendAncillaryMessage::ScmRights(&fds)) {
        return Err(io::Error::other("failed to encode SCM_RIGHTS ancillary buffer"));
    }
    let iov = [IoSlice::new(&framed)];
    let written = sendmsg(stream.as_fd(), &iov, &mut anc, SendFlags::empty()).map_err(io::Error::from)?;
    if written == 0 {
        return Err(io::Error::new(io::ErrorKind::WriteZero, "failed to write surface frame"));
    }
    if written < framed.len() {
        stream.write_all(&framed[written..])?;
    }
    Ok(())
}

fn recv_msg(stream: &UnixStream) -> io::Result<Option<(Vec<u8>, Option<OwnedFd>)>> {
    let mut first = [0u8; 4096];
    let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(4))];
    let mut anc = RecvAncillaryBuffer::new(&mut space);
    let n = {
        let mut iov = [IoSliceMut::new(&mut first)];
        let res = recvmsg(stream.as_fd(), &mut iov, &mut anc, RecvFlags::empty()).map_err(io::Error::from)?;
        res.bytes
    };
    if n == 0 {
        return Ok(None);
    }

    let mut received_fd = None;
    for msg in anc.drain() {
        if let RecvAncillaryMessage::ScmRights(fds) = msg {
            for fd in fds {
                if received_fd.is_none() {
                    received_fd = Some(fd);
                }
            }
        }
    }

    let mut buf = Vec::with_capacity(n.max(4));
    buf.extend_from_slice(&first[..n]);
    let mut reader = stream;
    while buf.len() < 4 {
        let mut rem = [0u8; 4];
        let need = 4 - buf.len();
        reader.read_exact(&mut rem[..need])?;
        buf.extend_from_slice(&rem[..need]);
    }
    let payload_len = u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]) as usize;
    if payload_len == 0 || payload_len > MAX_FRAME_JSON_BYTES {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "invalid surface message length"));
    }
    let total = 4 + payload_len;
    if buf.len() < total {
        let start = buf.len();
        buf.resize(total, 0);
        reader.read_exact(&mut buf[start..total])?;
    }
    buf.truncate(total);
    let payload = buf.split_off(4);
    Ok(Some((payload, received_fd)))
}

#[cfg(feature = "render")]
mod host {
    use std::collections::HashMap;
    use std::ffi::c_void;
    use std::fs::{self, File};
    use std::io::{self, Read};
    use std::os::fd::OwnedFd;
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
    use std::thread::{self, JoinHandle};

    use parking_lot::Mutex;
    use rustix::event::{PollFd, PollFlags, poll};
    use rustix::fs::{Mode, chmod, fstat};
    use rustix::mm::{MapFlags, ProtFlags, mmap, munmap};
    use rustix::pipe::pipe;

    use super::{
        ExternalPixelFormat, ExternalSurfaceError, MAX_EXTERNAL_DIM, SurfaceRequest, SurfaceResponse,
        SurfaceTransportKind, recv_msg, send_msg,
    };

    const MAX_LIVE_SURFACES: usize = 32;
    const MAX_SHM_BYTES: usize = 64 * 1024 * 1024;
    const MAX_CONNECTIONS: usize = 16;

    static NEXT_SOCK_SEQ: AtomicU64 = AtomicU64::new(1);

    /// Read-only `mmap` backing for a POSIX shared-memory external surface.
    struct ShmMapping {
        ptr: *mut c_void,
        len: usize,
        _fd: OwnedFd,
    }

    // SAFETY: `ShmMapping` exposes strictly read-only (`PROT_READ`) access synchronized
    // through `ExternalSurfaceRegistry`'s mutex and unmaps cleanly in `Drop`.
    unsafe impl Send for ShmMapping {}
    unsafe impl Sync for ShmMapping {}

    impl ShmMapping {
        fn from_fd(fd: OwnedFd, min_len: usize) -> Result<Self, ExternalSurfaceError> {
            if min_len == 0 || min_len > MAX_SHM_BYTES {
                return Err(ExternalSurfaceError::Protocol("shm surface size out of bounds".into()));
            }
            let stat = fstat(&fd).map_err(io::Error::from)?;
            let file_len = usize::try_from(stat.st_size).unwrap_or(0);
            if file_len < min_len {
                return Err(ExternalSurfaceError::Protocol(format!(
                    "shm fd is smaller than declared surface ({file_len} < {min_len})"
                )));
            }
            // SAFETY: `fd` is an open descriptor of at least `min_len` bytes, mapped read-only.
            let ptr = unsafe { mmap(std::ptr::null_mut(), min_len, ProtFlags::READ, MapFlags::SHARED, &fd, 0) }
                .map_err(io::Error::from)?;
            Ok(Self { ptr, len: min_len, _fd: fd })
        }

        fn as_slice(&self) -> &[u8] {
            // SAFETY: `self.ptr` points to `self.len` readable bytes for the lifetime of `self`.
            unsafe { std::slice::from_raw_parts(self.ptr.cast::<u8>(), self.len) }
        }
    }

    impl Drop for ShmMapping {
        fn drop(&mut self) {
            // SAFETY: `self.ptr` and `self.len` came directly from `rustix::mm::mmap`.
            let _ = unsafe { munmap(self.ptr, self.len) };
        }
    }

    enum SurfaceBacking {
        #[cfg(target_os = "linux")]
        DmaBuf {
            fd: Option<OwnedFd>,
            stride: u64,
            offset: u64,
            modifier: u64,
        },
        #[cfg(target_os = "macos")]
        IoSurface {
            iosurface_id: u32,
            plane: u32,
        },
        Shm {
            mapping: ShmMapping,
            stride: u32,
            offset: usize,
        },
    }

    struct RegisteredSurface {
        width: u32,
        height: u32,
        format: ExternalPixelFormat,
        generation: u64,
        backing: SurfaceBacking,
    }

    /// Thread-safe registry bridging the `$TRON_SURFACE_SOCK` accept thread and the
    /// GPU render thread ([`crate::Scene3dRenderer`]).
    pub struct ExternalSurfaceRegistry {
        surfaces: Mutex<HashMap<String, RegisteredSurface>>,
        next_id: AtomicU64,
    }

    impl Default for ExternalSurfaceRegistry {
        fn default() -> Self {
            Self::new()
        }
    }

    impl ExternalSurfaceRegistry {
        pub fn new() -> Self {
            Self { surfaces: Mutex::new(HashMap::new()), next_id: AtomicU64::new(1) }
        }

        /// Number of currently registered external surfaces.
        pub fn len(&self) -> usize {
            self.surfaces.lock().len()
        }

        /// True if no external surfaces are currently registered.
        pub fn is_empty(&self) -> bool {
            self.surfaces.lock().is_empty()
        }

        fn insert(
            &self,
            width: u32,
            height: u32,
            format: ExternalPixelFormat,
            backing: SurfaceBacking,
        ) -> Result<(String, u64), ExternalSurfaceError> {
            let mut map = self.surfaces.lock();
            if map.len() >= MAX_LIVE_SURFACES {
                return Err(ExternalSurfaceError::ServerError("maximum live external surfaces reached".into()));
            }
            let seq = self.next_id.fetch_add(1, Ordering::Relaxed);
            let handle = format!("ext_{seq}");
            map.insert(handle.clone(), RegisteredSurface { width, height, format, generation: 1, backing });
            Ok((handle, 1))
        }

        fn bump_generation(&self, handle: &str) -> Result<u64, ExternalSurfaceError> {
            let mut map = self.surfaces.lock();
            let Some(surf) = map.get_mut(handle) else {
                return Err(ExternalSurfaceError::ServerError(format!("unknown surface handle `{handle}`")));
            };
            surf.generation = surf.generation.wrapping_add(1).max(1);
            Ok(surf.generation)
        }

        fn remove(&self, handle: &str) -> bool {
            self.surfaces.lock().remove(handle).is_some()
        }

        /// Lazily imports or refreshes `handle` into `slot` on the GPU thread and returns
        /// `(TextureView, [width, height], generation)` ready for `ViewportTexture` binding.
        pub fn sync_texture(
            &self,
            handle: &str,
            device: &wgpu::Device,
            queue: &wgpu::Queue,
            slot: &mut Option<ImportedExternalSurface>,
        ) -> Result<Option<(wgpu::TextureView, [u32; 2], u64)>, ExternalSurfaceError> {
            let mut map = self.surfaces.lock();
            let Some(surf) = map.get_mut(handle) else {
                *slot = None;
                return Ok(None);
            };

            let size = [surf.width, surf.height];
            if let Some(imported) = slot.as_mut() {
                if imported.uploaded_generation != surf.generation {
                    if let SurfaceBacking::Shm { mapping, stride, offset } = &surf.backing {
                        upload_shm_to_texture(queue, &imported.texture, mapping.as_slice(), *offset, *stride, size);
                    }
                    imported.uploaded_generation = surf.generation;
                }
                return Ok(Some((imported.view.clone(), imported.size, surf.generation)));
            }

            let texture = match &mut surf.backing {
                #[cfg(target_os = "linux")]
                SurfaceBacking::DmaBuf { fd, stride, offset, modifier } => {
                    let raw_fd = fd
                        .take()
                        .ok_or_else(|| ExternalSurfaceError::ImportFailed("DMA-BUF fd was already consumed".into()))?;
                    import_dmabuf_texture(
                        device,
                        raw_fd,
                        surf.width,
                        surf.height,
                        surf.format,
                        *stride,
                        *offset,
                        *modifier,
                    )?
                }
                #[cfg(target_os = "macos")]
                SurfaceBacking::IoSurface { iosurface_id, plane } => {
                    import_iosurface_texture(device, *iosurface_id, surf.width, surf.height, surf.format, *plane)?
                }
                SurfaceBacking::Shm { mapping, stride, offset } => {
                    let tex = device.create_texture(&wgpu::TextureDescriptor {
                        label: Some("tron3d external shm"),
                        size: wgpu::Extent3d { width: surf.width, height: surf.height, depth_or_array_layers: 1 },
                        mip_level_count: 1,
                        sample_count: 1,
                        dimension: wgpu::TextureDimension::D2,
                        format: surf.format.to_wgpu(),
                        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                        view_formats: &[],
                    });
                    upload_shm_to_texture(queue, &tex, mapping.as_slice(), *offset, *stride, size);
                    tex
                }
            };

            let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
            let generation = surf.generation;
            *slot =
                Some(ImportedExternalSurface { texture, view: view.clone(), size, uploaded_generation: generation });
            Ok(Some((view, size, generation)))
        }
    }

    /// GPU-side imported handle held by [`crate::Scene3dRenderer`] for one external surface.
    pub struct ImportedExternalSurface {
        texture: wgpu::Texture,
        view: wgpu::TextureView,
        size: [u32; 2],
        uploaded_generation: u64,
    }

    fn upload_shm_to_texture(
        queue: &wgpu::Queue,
        texture: &wgpu::Texture,
        bytes: &[u8],
        offset: usize,
        stride: u32,
        size: [u32; 2],
    ) {
        let Some(data) = bytes.get(offset..) else { return };
        queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            data,
            wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(stride), rows_per_image: Some(size[1]) },
            wgpu::Extent3d { width: size[0], height: size[1], depth_or_array_layers: 1 },
        );
    }

    #[cfg(target_os = "linux")]
    #[allow(clippy::too_many_arguments)]
    fn import_dmabuf_texture(
        device: &wgpu::Device,
        fd: OwnedFd,
        width: u32,
        height: u32,
        format: ExternalPixelFormat,
        stride: u64,
        offset: u64,
        modifier: u64,
    ) -> Result<wgpu::Texture, ExternalSurfaceError> {
        let wgpu_fmt = format.to_wgpu();
        let extent = wgpu::Extent3d { width, height, depth_or_array_layers: 1 };
        let hal_desc = wgpu::hal::TextureDescriptor {
            label: Some("tron3d external dmabuf"),
            size: extent,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu_fmt,
            usage: wgpu::TextureUses::RESOURCE,
            memory_flags: wgpu::hal::MemoryFlags::empty(),
            view_formats: Vec::new(),
        };
        let wgpu_desc = wgpu::TextureDescriptor {
            label: Some("tron3d external dmabuf"),
            size: extent,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu_fmt,
            usage: wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        };
        // SAFETY: `as_hal::<Vulkan>()` returns `Some` only on Vulkan; `texture_from_dmabuf_fd`
        // validates `VULKAN_EXTERNAL_MEMORY_DMA_BUF` and takes ownership of `fd` only on success.
        let hal_tex = unsafe {
            let Some(vk_dev) = device.as_hal::<wgpu::hal::api::Vulkan>() else {
                return Err(ExternalSurfaceError::UnsupportedBackend("DMA-BUF requires the Vulkan backend"));
            };
            vk_dev
                .texture_from_dmabuf_fd(fd, &hal_desc, modifier, stride, offset)
                .map_err(|e| ExternalSurfaceError::ImportFailed(format!("Vulkan DMA-BUF import failed: {e:?}")))?
        };
        // SAFETY: `hal_tex` was created on this exact Vulkan device with matching `wgpu_desc`.
        Ok(unsafe {
            device.create_texture_from_hal::<wgpu::hal::api::Vulkan>(hal_tex, &wgpu_desc, wgpu::TextureUses::RESOURCE)
        })
    }

    #[cfg(target_os = "macos")]
    fn import_iosurface_texture(
        device: &wgpu::Device,
        iosurface_id: u32,
        width: u32,
        height: u32,
        format: ExternalPixelFormat,
        plane: u32,
    ) -> Result<wgpu::Texture, ExternalSurfaceError> {
        use objc2_io_surface::IOSurfaceRef;
        use objc2_metal::{
            MTLDevice, MTLPixelFormat, MTLStorageMode, MTLTextureDescriptor, MTLTextureType, MTLTextureUsage,
        };

        let iosurface = IOSurfaceRef::lookup(iosurface_id)
            .ok_or_else(|| ExternalSurfaceError::ImportFailed(format!("IOSurface {iosurface_id} not found")))?;
        let mtl_fmt = match format {
            ExternalPixelFormat::Rgba8 => MTLPixelFormat::RGBA8Unorm,
            ExternalPixelFormat::Bgra8 => MTLPixelFormat::BGRA8Unorm,
        };
        let wgpu_fmt = format.to_wgpu();
        let extent = wgpu::Extent3d { width, height, depth_or_array_layers: 1 };
        let wgpu_desc = wgpu::TextureDescriptor {
            label: Some("tron3d external iosurface"),
            size: extent,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu_fmt,
            usage: wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        };
        // SAFETY: `as_hal::<Metal>()` returns `Some` only on Metal; `iosurface` is retained by
        // the resulting `MTLTexture` until dropped by wgpu.
        let hal_tex = unsafe {
            let Some(mtl_dev) = device.as_hal::<wgpu::hal::api::Metal>() else {
                return Err(ExternalSurfaceError::UnsupportedBackend("IOSurface requires the Metal backend"));
            };
            let desc = MTLTextureDescriptor::texture2DDescriptorWithPixelFormat_width_height_mipmapped(
                mtl_fmt,
                width as usize,
                height as usize,
                false,
            );
            desc.setUsage(MTLTextureUsage::ShaderRead);
            desc.setStorageMode(MTLStorageMode::Shared);
            let raw_tex = mtl_dev
                .raw_device()
                .newTextureWithDescriptor_iosurface_plane(&desc, &iosurface, plane as usize)
                .ok_or_else(|| ExternalSurfaceError::ImportFailed("MTLDevice rejected IOSurface texture".into()))?;
            wgpu::hal::metal::Device::texture_from_raw(
                raw_tex,
                wgpu_fmt,
                MTLTextureType::Type2D,
                1,
                1,
                wgpu::hal::CopyExtent { width, height, depth: 1 },
                None,
            )
        };
        // SAFETY: `hal_tex` was created on this Metal device with matching `wgpu_desc`.
        Ok(unsafe {
            device.create_texture_from_hal::<wgpu::hal::api::Metal>(hal_tex, &wgpu_desc, wgpu::TextureUses::RESOURCE)
        })
    }

    /// Private local Unix-domain socket server (`$TRON_SURFACE_SOCK`) accepting
    /// authenticated GPU surface registrations and frame notifications.
    ///
    /// Spawns one blocking poll thread (0% idle CPU) and cleans up its socket file
    /// and thread cleanly on [`Drop`].
    pub struct ExternalSurfaceServer {
        socket_path: PathBuf,
        token: String,
        registry: Arc<ExternalSurfaceRegistry>,
        shutdown_tx: Option<OwnedFd>,
        thread: Option<JoinHandle<()>>,
    }

    impl ExternalSurfaceServer {
        /// Starts a private `0o600` local surface server. `on_frame` is invoked whenever
        /// a client registers, updates (`present`), or unregisters a surface.
        pub fn start(on_frame: Arc<dyn Fn() + Send + Sync>) -> Result<Self, ExternalSurfaceError> {
            let token = generate_token()?;
            let runtime_dir = std::env::var_os("XDG_RUNTIME_DIR")
                .map(PathBuf::from)
                .filter(|p| p.is_dir())
                .unwrap_or_else(std::env::temp_dir);
            let pid = std::process::id();
            let seq = NEXT_SOCK_SEQ.fetch_add(1, Ordering::Relaxed);
            let socket_path = runtime_dir.join(format!("tron-surface-{pid}-{seq}.sock"));
            let _ = fs::remove_file(&socket_path);

            let listener = UnixListener::bind(&socket_path)?;
            chmod(&socket_path, Mode::RUSR | Mode::WUSR).map_err(io::Error::from)?;
            listener.set_nonblocking(true)?;

            let (shutdown_rx, shutdown_tx) = pipe().map_err(io::Error::from)?;
            let registry = Arc::new(ExternalSurfaceRegistry::new());
            let reg_clone = registry.clone();
            let tok_clone = token.clone();

            let thread = thread::Builder::new().name("tron-surface-ipc".into()).spawn(move || {
                let active_conns = Arc::new(AtomicUsize::new(0));
                let mut poll_fds = [PollFd::new(&listener, PollFlags::IN), PollFd::new(&shutdown_rx, PollFlags::IN)];
                loop {
                    match poll(&mut poll_fds, None) {
                        Ok(_) => {}
                        Err(rustix::io::Errno::INTR) => continue,
                        Err(_) => break,
                    }
                    if !poll_fds[1].revents().is_empty() {
                        break;
                    }
                    if poll_fds[0].revents().contains(PollFlags::IN) {
                        while let Ok((stream, _)) = listener.accept() {
                            if active_conns.load(Ordering::Acquire) >= MAX_CONNECTIONS {
                                drop(stream);
                                continue;
                            }
                            let _ = stream.set_nonblocking(false);
                            let reg = reg_clone.clone();
                            let tok = tok_clone.clone();
                            let wake = on_frame.clone();
                            let conns = active_conns.clone();
                            conns.fetch_add(1, Ordering::AcqRel);
                            let _ = thread::Builder::new().name("tron-surface-client".into()).spawn(move || {
                                handle_client(stream, &tok, &reg, &wake);
                                conns.fetch_sub(1, Ordering::AcqRel);
                            });
                        }
                    }
                }
            })?;

            Ok(Self { socket_path, token, registry, shutdown_tx: Some(shutdown_tx), thread: Some(thread) })
        }

        pub fn socket_path(&self) -> &Path {
            &self.socket_path
        }

        pub fn token(&self) -> &str {
            &self.token
        }

        pub fn registry(&self) -> Arc<ExternalSurfaceRegistry> {
            self.registry.clone()
        }
    }

    impl Drop for ExternalSurfaceServer {
        fn drop(&mut self) {
            if let Some(tx) = self.shutdown_tx.take() {
                let _ = rustix::io::write(&tx, &[1u8]);
            }
            if let Some(handle) = self.thread.take() {
                let _ = handle.join();
            }
            let _ = fs::remove_file(&self.socket_path);
        }
    }

    fn handle_client(
        mut stream: UnixStream,
        expected_token: &str,
        registry: &ExternalSurfaceRegistry,
        on_frame: &Arc<dyn Fn() + Send + Sync>,
    ) {
        loop {
            let (payload, fd) = match recv_msg(&stream) {
                Ok(Some(msg)) => msg,
                Ok(None) | Err(_) => break,
            };
            let (resp, changed) = process_request(&payload, fd, expected_token, registry);
            let Ok(resp_bytes) = serde_json::to_vec(&resp) else { break };
            if send_msg(&mut stream, &resp_bytes, None).is_err() {
                break;
            }
            if changed {
                on_frame();
            }
        }
    }

    fn process_request(
        payload: &[u8],
        fd: Option<OwnedFd>,
        expected_token: &str,
        registry: &ExternalSurfaceRegistry,
    ) -> (SurfaceResponse, bool) {
        let req: SurfaceRequest = match serde_json::from_slice(payload) {
            Ok(r) => r,
            Err(err) => {
                return (
                    SurfaceResponse {
                        ok: false,
                        handle: None,
                        generation: None,
                        error: Some(format!("bad JSON: {err}")),
                    },
                    false,
                );
            }
        };
        let token = match &req {
            SurfaceRequest::Register { token, .. }
            | SurfaceRequest::Present { token, .. }
            | SurfaceRequest::Unregister { token, .. } => token.as_str(),
        };
        if !constant_time_eq(token.as_bytes(), expected_token.as_bytes()) {
            return (
                SurfaceResponse { ok: false, handle: None, generation: None, error: Some("unauthorized token".into()) },
                false,
            );
        }

        match req {
            SurfaceRequest::Register {
                kind,
                width,
                height,
                format,
                stride,
                offset,
                modifier,
                iosurface_id,
                plane,
                ..
            } => {
                if width == 0 || height == 0 || width > MAX_EXTERNAL_DIM || height > MAX_EXTERNAL_DIM {
                    return (
                        SurfaceResponse {
                            ok: false,
                            handle: None,
                            generation: None,
                            error: Some(format!("dimensions must be 1..={MAX_EXTERNAL_DIM}")),
                        },
                        false,
                    );
                }
                let min_stride = u64::from(width) * 4;
                let backing = match kind {
                    SurfaceTransportKind::DmaBuf => {
                        #[cfg(target_os = "linux")]
                        {
                            let Some(dmabuf_fd) = fd else {
                                return (
                                    SurfaceResponse {
                                        ok: false,
                                        handle: None,
                                        generation: None,
                                        error: Some("dmabuf registration requires an SCM_RIGHTS fd".into()),
                                    },
                                    false,
                                );
                            };
                            let eff_stride = if stride == 0 { min_stride } else { stride };
                            if eff_stride < min_stride {
                                return (
                                    SurfaceResponse {
                                        ok: false,
                                        handle: None,
                                        generation: None,
                                        error: Some("stride smaller than width * 4".into()),
                                    },
                                    false,
                                );
                            }
                            SurfaceBacking::DmaBuf { fd: Some(dmabuf_fd), stride: eff_stride, offset, modifier }
                        }
                        #[cfg(not(target_os = "linux"))]
                        {
                            let _ = (fd, modifier);
                            return (
                                SurfaceResponse {
                                    ok: false,
                                    handle: None,
                                    generation: None,
                                    error: Some("DMA-BUF is supported on Linux only".into()),
                                },
                                false,
                            );
                        }
                    }
                    SurfaceTransportKind::IoSurface => {
                        #[cfg(target_os = "macos")]
                        {
                            if iosurface_id == 0 {
                                return (
                                    SurfaceResponse {
                                        ok: false,
                                        handle: None,
                                        generation: None,
                                        error: Some("iosurface registration requires non-zero iosurface_id".into()),
                                    },
                                    false,
                                );
                            }
                            SurfaceBacking::IoSurface { iosurface_id, plane }
                        }
                        #[cfg(not(target_os = "macos"))]
                        {
                            let _ = (iosurface_id, plane);
                            return (
                                SurfaceResponse {
                                    ok: false,
                                    handle: None,
                                    generation: None,
                                    error: Some("IOSurface is supported on macOS only".into()),
                                },
                                false,
                            );
                        }
                    }
                    SurfaceTransportKind::Shm => {
                        let Some(shm_fd) = fd else {
                            return (
                                SurfaceResponse {
                                    ok: false,
                                    handle: None,
                                    generation: None,
                                    error: Some("shm registration requires an SCM_RIGHTS fd".into()),
                                },
                                false,
                            );
                        };
                        let eff_stride = if stride == 0 { min_stride } else { stride };
                        let Ok(stride_u32) = u32::try_from(eff_stride) else {
                            return (
                                SurfaceResponse {
                                    ok: false,
                                    handle: None,
                                    generation: None,
                                    error: Some("shm stride overflow".into()),
                                },
                                false,
                            );
                        };
                        if eff_stride < min_stride {
                            return (
                                SurfaceResponse {
                                    ok: false,
                                    handle: None,
                                    generation: None,
                                    error: Some("shm stride smaller than width * 4".into()),
                                },
                                false,
                            );
                        }
                        let Some(total_bytes) = offset
                            .checked_add(eff_stride.saturating_mul(u64::from(height)))
                            .and_then(|n| usize::try_from(n).ok())
                        else {
                            return (
                                SurfaceResponse {
                                    ok: false,
                                    handle: None,
                                    generation: None,
                                    error: Some("shm buffer size overflow".into()),
                                },
                                false,
                            );
                        };
                        let Ok(off_usize) = usize::try_from(offset) else {
                            return (
                                SurfaceResponse {
                                    ok: false,
                                    handle: None,
                                    generation: None,
                                    error: Some("shm offset overflow".into()),
                                },
                                false,
                            );
                        };
                        match ShmMapping::from_fd(shm_fd, total_bytes) {
                            Ok(mapping) => SurfaceBacking::Shm { mapping, stride: stride_u32, offset: off_usize },
                            Err(err) => {
                                return (
                                    SurfaceResponse {
                                        ok: false,
                                        handle: None,
                                        generation: None,
                                        error: Some(err.to_string()),
                                    },
                                    false,
                                );
                            }
                        }
                    }
                };
                match registry.insert(width, height, format, backing) {
                    Ok((handle, generation)) => (
                        SurfaceResponse { ok: true, handle: Some(handle), generation: Some(generation), error: None },
                        true,
                    ),
                    Err(err) => (
                        SurfaceResponse { ok: false, handle: None, generation: None, error: Some(err.to_string()) },
                        false,
                    ),
                }
            }
            SurfaceRequest::Present { handle, .. } => match registry.bump_generation(&handle) {
                Ok(generation) => (
                    SurfaceResponse { ok: true, handle: Some(handle), generation: Some(generation), error: None },
                    true,
                ),
                Err(err) => {
                    (SurfaceResponse { ok: false, handle: None, generation: None, error: Some(err.to_string()) }, false)
                }
            },
            SurfaceRequest::Unregister { handle, .. } => {
                let removed = registry.remove(&handle);
                (SurfaceResponse { ok: removed, handle: Some(handle), generation: None, error: None }, removed)
            }
        }
    }

    fn generate_token() -> io::Result<String> {
        let mut raw = [0u8; 16];
        let mut f = File::open("/dev/urandom")?;
        f.read_exact(&mut raw)?;
        let mut hex = String::with_capacity(32);
        for byte in raw {
            use std::fmt::Write as _;
            let _ = write!(hex, "{byte:02x}");
        }
        Ok(hex)
    }

    fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
        if a.len() != b.len() {
            return false;
        }
        let mut diff = 0u8;
        for (&x, &y) in a.iter().zip(b.iter()) {
            diff |= x ^ y;
        }
        diff == 0
    }
}

#[cfg(feature = "render")]
pub use host::{ExternalSurfaceRegistry, ExternalSurfaceServer, ImportedExternalSurface};

#[cfg(all(test, feature = "render"))]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::AtomicUsize;

    use super::*;

    #[test]
    fn surface_server_authenticates_registers_shm_and_presents() -> Result<(), Box<dyn std::error::Error>> {
        let wakes = Arc::new(AtomicUsize::new(0));
        let wakes_cb = wakes.clone();
        let server = ExternalSurfaceServer::start(Arc::new(move || {
            wakes_cb.fetch_add(1, Ordering::Relaxed);
        }))?;

        // Wrong token must be rejected.
        let mut bad = SurfaceClient::connect(server.socket_path(), "wrong-token")?;
        let fd_bad = create_shm_fd(16 * 16 * 4)?;
        assert!(bad.register_shm(fd_bad.as_fd(), 16, 16, ExternalPixelFormat::Rgba8, 16 * 4, 0).is_err());

        // Valid token registers SHM surface via SCM_RIGHTS, presents, and unregisters cleanly.
        let mut client = SurfaceClient::connect(server.socket_path(), server.token())?;
        let fd = create_shm_fd(32 * 24 * 4)?;
        let handle = client.register_shm(fd.as_fd(), 32, 24, ExternalPixelFormat::Rgba8, 32 * 4, 0)?;
        assert_eq!(server.registry().len(), 1);
        let gen2 = client.present(&handle)?;
        assert_eq!(gen2, 2);
        client.unregister(&handle)?;
        assert!(server.registry().is_empty());
        assert!(wakes.load(Ordering::Relaxed) >= 3);
        Ok(())
    }
}
