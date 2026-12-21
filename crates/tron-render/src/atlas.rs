//! Glyph texture atlas with shelf packing and batched dirty-rect GPU uploads.

const PADDING: u32 = 1;

struct Shelf {
    y: u32,
    height: u32,
    x: u32,
}

pub struct Atlas {
    label: &'static str,
    format: wgpu::TextureFormat,
    bytes_per_pixel: u32,
    size: u32,
    shelves: Vec<Shelf>,
    next_y: u32,
    /// CPU backing grown lazily up to `next_y` rows so multiple newly rasterized
    /// glyphs coalesce into one `queue.write_texture` call per frame.
    pixels: Vec<u8>,
    /// Dirty bounding box `(x0, y0, x1, y1)` awaiting GPU upload.
    dirty: Option<(u32, u32, u32, u32)>,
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
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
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
            texture,
            view,
        }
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

    /// Stages a glyph bitmap into the CPU shadow buffer for batched upload in [`Self::flush`].
    pub fn stage(&mut self, x: u32, y: u32, width: u32, height: u32, data: &[u8]) {
        stage_into(&mut self.pixels, &mut self.dirty, self.size, self.bytes_per_pixel, x, y, width, height, data);
    }

    /// Uploads all staged glyphs in a single dirty-rectangle `write_texture` call.
    /// Returns whether anything was uploaded.
    pub fn flush(&mut self, queue: &wgpu::Queue) -> bool {
        let Some((x0, y0, x1, y1)) = self.dirty.take() else {
            return false;
        };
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
