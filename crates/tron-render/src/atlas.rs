//! Glyph texture atlas with shelf packing and batched dirty-rect GPU uploads.

const PADDING: u32 = 1;
/// Maximum atlas byte size that keeps a lazy CPU shadow buffer for dirty-rect
/// batching. Larger atlases (such as a multi-megapixel color emoji atlas) stage
/// only newly added glyphs per frame and free the staging buffer on flush.
const MAX_SHADOW_BYTES: usize = 1024 * 1024;

struct Shelf {
    y: u32,
    height: u32,
    x: u32,
}

struct PendingGlyph {
    x: u32,
    y: u32,
    width: u32,
    height: u32,
    start: usize,
    end: usize,
}

pub struct Atlas {
    label: &'static str,
    format: wgpu::TextureFormat,
    bytes_per_pixel: u32,
    size: u32,
    shelves: Vec<Shelf>,
    next_y: u32,
    /// CPU backing grown lazily up to `next_y` rows for atlases within
    /// [`MAX_SHADOW_BYTES`] so multiple glyphs coalesce into one upload per frame.
    pixels: Vec<u8>,
    /// Dirty bounding box `(x0, y0, x1, y1)` inside `pixels` awaiting GPU upload.
    dirty: Option<(u32, u32, u32, u32)>,
    /// Per-frame staging queue used when the atlas exceeds [`MAX_SHADOW_BYTES`].
    pending: Vec<PendingGlyph>,
    pending_bytes: Vec<u8>,
    texture: wgpu::Texture,
    pub view: wgpu::TextureView,
}

impl Atlas {
    pub fn new(device: &wgpu::Device, label: &'static str, format: wgpu::TextureFormat, size: u32) -> Self {
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some(label),
            size: wgpu::Extent3d { width: size, height: size, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        let bytes_per_pixel = format.block_copy_size(None).unwrap_or(1);
        Self {
            label,
            format,
            bytes_per_pixel,
            size,
            shelves: Vec::new(),
            next_y: 0,
            pixels: Vec::new(),
            dirty: None,
            pending: Vec::new(),
            pending_bytes: Vec::new(),
            texture,
            view,
        }
    }

    fn uses_shadow(&self) -> bool {
        (self.size as usize).saturating_mul(self.size as usize).saturating_mul(self.bytes_per_pixel as usize)
            <= MAX_SHADOW_BYTES
    }

    pub fn size(&self) -> u32 {
        self.size
    }

    /// Rows of the texture the shelves have taken.
    pub fn used_rows(&self) -> u32 {
        self.next_y
    }

    /// Replaces the texture with an empty one of `size`.
    pub fn reset(&mut self, device: &wgpu::Device, size: u32) {
        *self = Self::new(device, self.label, self.format, size);
    }

    /// Grows the atlas texture to `new_size` via a GPU copy, preserving all
    /// packed glyph coordinates and shelves with zero re-rasterization.
    pub fn grow(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, new_size: u32) {
        debug_assert!(new_size > self.size);
        self.flush(queue);
        let old_size = self.size;
        let used_rows = self.next_y.min(old_size);
        let new_texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some(self.label),
            size: wgpu::Extent3d { width: new_size, height: new_size, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: self.format,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        if used_rows > 0 {
            let mut encoder =
                device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("atlas grow") });
            encoder.copy_texture_to_texture(
                self.texture.as_image_copy(),
                new_texture.as_image_copy(),
                wgpu::Extent3d { width: old_size, height: used_rows, depth_or_array_layers: 1 },
            );
            queue.submit([encoder.finish()]);
        }
        let new_view = new_texture.create_view(&wgpu::TextureViewDescriptor::default());
        self.texture = new_texture;
        self.view = new_view;
        self.size = new_size;
        if self.uses_shadow() {
            if !self.pixels.is_empty() {
                let bpp = self.bytes_per_pixel as usize;
                let old_stride = old_size as usize * bpp;
                let new_stride = new_size as usize * bpp;
                let rows = (self.pixels.len() / old_stride).min(used_rows as usize);
                let mut resized = vec![0u8; rows * new_stride];
                for y in 0..rows {
                    resized[y * new_stride..y * new_stride + old_stride]
                        .copy_from_slice(&self.pixels[y * old_stride..(y + 1) * old_stride]);
                }
                self.pixels = resized;
            }
        } else {
            self.pixels = Vec::new();
        }
    }

    /// Finds space for a `width` x `height` bitmap.
    pub fn allocate(&mut self, width: u32, height: u32) -> Option<(u32, u32)> {
        let (w, h) = (width + PADDING, height + PADDING);
        if w > self.size || h > self.size {
            return None;
        }
        let size = self.size;
        let best = self
            .shelves
            .iter_mut()
            .filter(|s| s.height >= h && s.height <= h + h / 2 + 2 && s.x + w <= size)
            .min_by_key(|s| s.height);
        if let Some(shelf) = best {
            let position = (shelf.x, shelf.y);
            shelf.x += w;
            return Some(position);
        }
        if self.next_y + h > self.size {
            return None;
        }
        let position = (0, self.next_y);
        self.shelves.push(Shelf { y: self.next_y, height: h, x: w });
        self.next_y += h;
        Some(position)
    }

    /// Stages a glyph bitmap for batched upload in [`Self::flush`].
    pub fn stage(&mut self, x: u32, y: u32, width: u32, height: u32, data: &[u8]) {
        if width == 0 || height == 0 {
            return;
        }
        if self.uses_shadow() {
            stage_into(&mut self.pixels, &mut self.dirty, self.size, self.bytes_per_pixel, x, y, width, height, data);
        } else {
            let start = self.pending_bytes.len();
            self.pending_bytes.extend_from_slice(data);
            let end = self.pending_bytes.len();
            self.pending.push(PendingGlyph { x, y, width, height, start, end });
        }
    }

    /// Whether any glyph bitmaps are staged for upload.
    #[inline]
    pub fn is_dirty(&self) -> bool {
        self.dirty.is_some() || !self.pending.is_empty()
    }

    /// Uploads all staged glyphs. Returns whether anything was uploaded.
    pub fn flush(&mut self, queue: &wgpu::Queue) -> bool {
        if let Some((x0, y0, x1, y1)) = self.dirty.take() {
            let bpp = self.bytes_per_pixel;
            let stride = self.size * bpp;
            let start = (y0 * stride + x0 * bpp) as usize;
            queue.write_texture(
                wgpu::TexelCopyTextureInfo {
                    texture: &self.texture,
                    mip_level: 0,
                    origin: wgpu::Origin3d { x: x0, y: y0, z: 0 },
                    aspect: wgpu::TextureAspect::All,
                },
                &self.pixels[start..],
                wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(stride), rows_per_image: None },
                wgpu::Extent3d { width: x1 - x0, height: y1 - y0, depth_or_array_layers: 1 },
            );
            return true;
        }
        if self.pending.is_empty() {
            return false;
        }
        let bpp = self.bytes_per_pixel;
        for glyph in self.pending.drain(..) {
            queue.write_texture(
                wgpu::TexelCopyTextureInfo {
                    texture: &self.texture,
                    mip_level: 0,
                    origin: wgpu::Origin3d { x: glyph.x, y: glyph.y, z: 0 },
                    aspect: wgpu::TextureAspect::All,
                },
                &self.pending_bytes[glyph.start..glyph.end],
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(glyph.width * bpp),
                    rows_per_image: Some(glyph.height),
                },
                wgpu::Extent3d { width: glyph.width, height: glyph.height, depth_or_array_layers: 1 },
            );
        }
        self.pending_bytes.clear();
        if self.pending_bytes.capacity() > 64 * 1024 {
            self.pending_bytes.shrink_to_fit();
        }
        true
    }
}

#[allow(clippy::too_many_arguments)]
fn stage_into(
    pixels: &mut Vec<u8>,
    dirty: &mut Option<(u32, u32, u32, u32)>,
    size: u32,
    bpp: u32,
    x: u32,
    y: u32,
    width: u32,
    height: u32,
    data: &[u8],
) {
    if width == 0 || height == 0 {
        return;
    }
    let bpp = bpp as usize;
    let stride = size as usize * bpp;
    let src_row = width as usize * bpp;
    let required = (y + height) as usize * stride;
    if pixels.len() < required {
        pixels.resize(required, 0);
    }
    for row in 0..height as usize {
        let dst = (y as usize + row) * stride + x as usize * bpp;
        let src = row * src_row;
        pixels[dst..dst + src_row].copy_from_slice(&data[src..src + src_row]);
    }
    let rect = (x, y, x + width, y + height);
    *dirty = Some(match *dirty {
        Some((x0, y0, x1, y1)) => (x0.min(rect.0), y0.min(rect.1), x1.max(rect.2), y1.max(rect.3)),
        None => rect,
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stage_into_unions_dirty_bounds_and_packs_rows() {
        let mut pixels = Vec::new();
        let mut dirty = None;
        stage_into(&mut pixels, &mut dirty, 16, 1, 2, 1, 3, 2, &[0xAA; 6]);
        stage_into(&mut pixels, &mut dirty, 16, 1, 8, 4, 4, 3, &[0x55; 12]);
        assert_eq!(dirty, Some((2, 1, 12, 7)));
        assert_eq!(pixels[16 + 2], 0xAA);
        assert_eq!(pixels[4 * 16 + 8], 0x55);
        assert_eq!(pixels[0], 0);
    }
}
