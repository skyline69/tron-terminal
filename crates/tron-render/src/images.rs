//! Images and offscreen/external GPU viewports: Kitty graphics protocol
//! placements, Unicode placeholders, Sixel, and cell-anchored [`ViewportTexture`]
//! slots (used by `tron-3d` and external GPU surfaces).

use std::mem::size_of;

use bytemuck::{Pod, Zeroable};
use foldhash::HashMap;
use tron_core::graphics::{BELOW_BACKGROUND_Z, PLACEHOLDER, placeholder_cell};
use tron_core::{Flags, Image, Snapshot};
use tron_font::CellMetrics;

#[repr(C)]
#[derive(Copy, Clone, Pod, Zeroable, PartialEq)]
struct ImageInstance {
    pos: [f32; 2],
    size: [f32; 2],
    uv: [f32; 4],
}

const ATTRIBUTES: [wgpu::VertexAttribute; 3] = wgpu::vertex_attr_array![
    0 => Float32x2,
    1 => Float32x2,
    2 => Float32x4,
];

/// Where images and GPU viewports are drawn relative to cells.
#[derive(Copy, Clone)]
pub enum Layer {
    BelowBackground = 0,
    BelowText = 1,
    AboveText = 2,
}

/// Namespace distinguishing different producers of [`ViewportTexture`] slots.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum ViewportNamespace {
    /// Rendered by `tron-3d` (`G3` protocol).
    Scene3d,
    /// Imported external zero-copy GPU surface (`DMA-BUF` / `IOSurface`).
    External,
}

/// Identifies a cell-anchored GPU viewport slot.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct ViewportKey {
    pub namespace: ViewportNamespace,
    pub asset_id: u32,
    pub placement_id: u32,
}

/// A cell-anchored rectangle for an offscreen or external GPU texture.
#[derive(Clone, Debug, PartialEq)]
pub struct ViewportPlacement {
    pub key: ViewportKey,
    /// Absolute line of the top edge (same coordinate space as `Snapshot::top_line`).
    pub line: i64,
    pub col: usize,
    /// Size in terminal cells.
    pub cols: u32,
    pub rows: u32,
    /// Sub-cell pixel offset inside the top-left cell.
    pub offset_x: u32,
    pub offset_y: u32,
    /// Kitty-compatible z-index (`< BELOW_BACKGROUND_Z` below bg, `< 0` below text, `>= 0` above text).
    pub z: i32,
    /// True when this placement lives on the alternate screen.
    pub alt_screen: bool,
    /// When true, drawn only where Kitty Unicode placeholder cells (`U+10EEEE`) reference it.
    pub virtual_placement: bool,
    /// Normalized UV rectangle `[u0, v0, u1, v1]` (typically `[0.0, 0.0, 1.0, 1.0]`).
    pub uv: [f32; 4],
}

/// A GPU texture bound into a [`ViewportKey`] slot.
///
/// Textures are composited with premultiplied alpha blending.
pub struct ViewportTexture {
    pub view: wgpu::TextureView,
    pub size: [u32; 2],
    /// Monotonically increasing revision; unchanged `(generation, size)` skips bind-group rebuilds.
    pub generation: u64,
}

/// How a background image is fitted to the viewport.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub enum BackgroundImageFit {
    #[default]
    Cover,
    Contain,
    Stretch,
}

/// Decoded background image pixels (un-premultiplied RGBA8) and display options.
pub struct BackgroundImageData {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
    pub opacity: f32,
    pub fit: BackgroundImageFit,
}

struct BackgroundImage {
    size: (u32, u32),
    fit: BackgroundImageFit,
    bind_group: wgpu::BindGroup,
    buffer: wgpu::Buffer,
}

/// Computes `(pos, size, uv)` for fitting an image of `(img_w, img_h)` into `(vp_w, vp_h)`.
pub fn background_image_quad(
    img: (u32, u32),
    viewport: [f32; 2],
    fit: BackgroundImageFit,
) -> ([f32; 2], [f32; 2], [f32; 4]) {
    let (iw, ih) = (img.0.max(1) as f32, img.1.max(1) as f32);
    let (vw, vh) = (viewport[0].max(1.0), viewport[1].max(1.0));
    match fit {
        BackgroundImageFit::Stretch => ([0.0, 0.0], [vw, vh], [0.0, 0.0, 1.0, 1.0]),
        BackgroundImageFit::Contain => {
            let scale = (vw / iw).min(vh / ih);
            let (w, h) = (iw * scale, ih * scale);
            ([(vw - w) * 0.5, (vh - h) * 0.5], [w, h], [0.0, 0.0, 1.0, 1.0])
        }
        BackgroundImageFit::Cover => {
            let img_aspect = iw / ih;
            let vp_aspect = vw / vh;
            let uv = if img_aspect > vp_aspect {
                let half = (vp_aspect / img_aspect) * 0.5;
                [0.5 - half, 0.0, 0.5 + half, 1.0]
            } else {
                let half = (img_aspect / vp_aspect) * 0.5;
                [0.0, 0.5 - half, 1.0, 0.5 + half]
            };
            ([0.0, 0.0], [vw, vh], uv)
        }
    }
}

struct GpuImage {
    generation: u64,
    size: (u32, u32),
    texture: wgpu::Texture,
    bind_group: wgpu::BindGroup,
}

struct GpuViewportTexture {
    generation: u64,
    size: [u32; 2],
    bind_group: wgpu::BindGroup,
}

#[derive(Copy, Clone, PartialEq, Eq)]
enum QuadSource {
    Image(u32),
    Viewport(ViewportKey),
}

#[derive(Copy, Clone, PartialEq, Eq)]
struct PreparedKey {
    graphics_generation: u64,
    viewport_generation: u64,
    top_line: i64,
    alt_screen: bool,
    cell_size: [u32; 2],
    padding_bits: [u32; 2],
    rows: usize,
}

pub struct ImagePipeline {
    pipeline: wgpu::RenderPipeline,
    texture_layout: wgpu::BindGroupLayout,
    uniform_bind_group: wgpu::BindGroup,
    uniforms: wgpu::Buffer,
    sampler: wgpu::Sampler,
    textures: HashMap<u32, GpuImage>,
    viewport_textures: HashMap<ViewportKey, GpuViewportTexture>,
    viewport_placements: Vec<ViewportPlacement>,
    viewport_generation: u64,
    instances: Vec<ImageInstance>,
    uploaded_instances: Vec<ImageInstance>,
    uploaded_viewport: Option<[f32; 2]>,
    uploaded_bg: Option<([f32; 2], u64)>,
    last_prepared: Option<PreparedKey>,
    layers: [Vec<(QuadSource, u32)>; 3],
    buffer: wgpu::Buffer,
    capacity: usize,
    scratch: Vec<u8>,
    background: Option<BackgroundImage>,
    background_generation: u64,
    textures_updated: bool,
}

fn layer_for_z(z: i32) -> Layer {
    if z < BELOW_BACKGROUND_Z {
        Layer::BelowBackground
    } else if z < 0 {
        Layer::BelowText
    } else {
        Layer::AboveText
    }
}

impl ImagePipeline {
    pub fn new(device: &wgpu::Device, format: wgpu::TextureFormat, cache: Option<&wgpu::PipelineCache>) -> Self {
        let shader = device.create_shader_module(wgpu::include_wgsl!("image.wgsl"));
        let uniform_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("image uniforms"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            }],
        });
        let texture_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("image texture"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("images"),
            bind_group_layouts: &[Some(&uniform_layout), Some(&texture_layout)],
            immediate_size: 0,
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("images"),
            layout: Some(&layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_main"),
                compilation_options: Default::default(),
                buffers: &[Some(wgpu::VertexBufferLayout {
                    array_stride: size_of::<ImageInstance>() as u64,
                    step_mode: wgpu::VertexStepMode::Instance,
                    attributes: &ATTRIBUTES,
                })],
            },
            primitive: wgpu::PrimitiveState { topology: wgpu::PrimitiveTopology::TriangleStrip, ..Default::default() },
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_main"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            multiview_mask: None,
            cache,
        });
        let uniforms = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("image uniforms"),
            size: 16,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let uniform_bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("image uniforms"),
            layout: &uniform_layout,
            entries: &[wgpu::BindGroupEntry { binding: 0, resource: uniforms.as_entire_binding() }],
        });
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("images"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let capacity = 16;
        Self {
            pipeline,
            texture_layout,
            uniform_bind_group,
            uniforms,
            sampler,
            textures: HashMap::default(),
            viewport_textures: HashMap::default(),
            viewport_placements: Vec::new(),
            viewport_generation: 0,
            instances: Vec::new(),
            uploaded_instances: Vec::new(),
            uploaded_viewport: None,
            uploaded_bg: None,
            last_prepared: None,
            layers: Default::default(),
            buffer: create_buffer(device, capacity),
            capacity,
            scratch: Vec::new(),
            background: None,
            background_generation: 0,
            textures_updated: false,
        }
    }

    pub fn background_generation(&self) -> u64 {
        self.background_generation
    }

    /// Binds or removes an offscreen/external GPU texture for `key`.
    /// Returns true if the bound texture changed.
    pub fn set_viewport_texture(
        &mut self,
        device: &wgpu::Device,
        key: ViewportKey,
        texture: Option<ViewportTexture>,
    ) -> bool {
        match texture {
            Some(tex) => {
                if self
                    .viewport_textures
                    .get(&key)
                    .is_some_and(|g| g.generation == tex.generation && g.size == tex.size)
                {
                    return false;
                }
                let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some("viewport texture"),
                    layout: &self.texture_layout,
                    entries: &[
                        wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&tex.view) },
                        wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(&self.sampler) },
                    ],
                });
                let existed = self
                    .viewport_textures
                    .insert(key, GpuViewportTexture { generation: tex.generation, size: tex.size, bind_group })
                    .is_some();
                // Only invalidate cached placement quads when a key enters the map; pixel-only
                // updates to an existing key just mark `textures_updated` without rescanning cells.
                if !existed {
                    self.viewport_generation = self.viewport_generation.wrapping_add(1);
                }
                self.textures_updated = true;
                true
            }
            None => {
                if self.viewport_textures.remove(&key).is_some() {
                    self.viewport_generation = self.viewport_generation.wrapping_add(1);
                    self.textures_updated = true;
                    true
                } else {
                    false
                }
            }
        }
    }

    /// Replaces the list of cell-anchored GPU viewport placements.
    /// Returns true if placements changed.
    pub fn set_viewport_placements(&mut self, placements: Vec<ViewportPlacement>) -> bool {
        if self.viewport_placements == placements {
            return false;
        }
        self.viewport_placements = placements;
        self.viewport_generation = self.viewport_generation.wrapping_add(1);
        true
    }

    pub fn set_background(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        data: Option<BackgroundImageData>,
        srgb: bool,
    ) {
        self.background_generation = self.background_generation.wrapping_add(1);
        let Some(data) = data.filter(|d| d.width > 0 && d.height > 0 && d.opacity > 0.0) else {
            self.background = None;
            return;
        };
        let expected = data.width as usize * data.height as usize * 4;
        if data.rgba.len() != expected {
            log::warn!("ignoring background image with mismatched pixel buffer");
            self.background = None;
            return;
        }
        let opacity = data.opacity.clamp(0.0, 1.0);
        let chunks = data.rgba.as_chunks::<4>().0;
        let mut pixels = Vec::with_capacity(chunks.len() * 4);
        for p in chunks {
            let a = (f32::from(p[3]) * opacity).round().clamp(0.0, 255.0) as u16;
            let scale = |c: u8| ((u16::from(c) * a + 127) / 255) as u8;
            pixels.extend_from_slice(&[scale(p[0]), scale(p[1]), scale(p[2]), a as u8]);
        }
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("background image"),
            size: wgpu::Extent3d { width: data.width, height: data.height, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: if srgb { wgpu::TextureFormat::Rgba8UnormSrgb } else { wgpu::TextureFormat::Rgba8Unorm },
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            &pixels,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(4 * data.width),
                rows_per_image: Some(data.height),
            },
            wgpu::Extent3d { width: data.width, height: data.height, depth_or_array_layers: 1 },
        );
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("background image"),
            layout: &self.texture_layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&view) },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(&self.sampler) },
            ],
        });
        let buffer = create_buffer(device, 1);
        self.background = Some(BackgroundImage { size: (data.width, data.height), fit: data.fit, bind_group, buffer });
    }

    /// Computes visible placements and uploads new or changed images.
    pub fn prepare(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        snapshot: &Snapshot,
        metrics: CellMetrics,
        padding: [f32; 2],
        srgb: bool,
    ) {
        let has_virtual = snapshot.placements.iter().any(|p| p.virtual_placement)
            || self.viewport_placements.iter().any(|vp| vp.virtual_placement);
        let any_damaged = has_virtual && snapshot.damaged.iter().any(|&d| d);
        let prep_key = PreparedKey {
            graphics_generation: snapshot.graphics_generation,
            viewport_generation: self.viewport_generation,
            top_line: snapshot.top_line,
            alt_screen: snapshot.alt_screen,
            cell_size: [metrics.width, metrics.height],
            padding_bits: [padding[0].to_bits(), padding[1].to_bits()],
            rows: snapshot.rows(),
        };
        if !any_damaged && self.last_prepared == Some(prep_key) {
            return;
        }
        self.last_prepared = Some(prep_key);
        self.instances.clear();
        for layer in &mut self.layers {
            layer.clear();
        }
        let images = &snapshot.images;
        self.textures.retain(|id, _| images.contains_key(id));
        if snapshot.placements.is_empty() && self.viewport_placements.is_empty() {
            return;
        }
        let (cell_w, cell_h) = (metrics.width as f32, metrics.height as f32);

        // Placements drawn at a grid position (both Kitty/Sixel 2D images and GPU viewports),
        // ordered deterministically by z-index across both sources.
        let top = snapshot.top_line;
        let rows = snapshot.rows() as i64;
        enum GridQuad<'a> {
            Image(&'a tron_core::Placement),
            Viewport(usize),
        }
        let mut grid_quads: Vec<(i32, u8, u32, u32, GridQuad<'_>)> = Vec::new();
        for p in &snapshot.placements {
            if !p.virtual_placement
                && p.alt_screen == snapshot.alt_screen
                && p.line + i64::from(p.rows) > top
                && p.line < top + rows
            {
                grid_quads.push((p.z, 0, p.image_id, p.placement_id, GridQuad::Image(p)));
            }
        }
        for (idx, vp) in self.viewport_placements.iter().enumerate() {
            if !vp.virtual_placement
                && vp.alt_screen == snapshot.alt_screen
                && vp.line + i64::from(vp.rows) > top
                && vp.line < top + rows
                && self.viewport_textures.contains_key(&vp.key)
            {
                grid_quads.push((vp.z, 1, vp.key.asset_id, vp.key.placement_id, GridQuad::Viewport(idx)));
            }
        }
        grid_quads.sort_by_key(|&(z, kind, asset_id, placement_id, _)| (z, kind, asset_id, placement_id));
        for (_, _, _, _, quad) in grid_quads {
            match quad {
                GridQuad::Image(placement) => {
                    let Some(image) = images.get(&placement.image_id) else { continue };
                    self.ensure_texture(device, queue, image, srgb);
                    let [sx, sy, sw, sh] = placement.source;
                    let (width, height) = if let Some([w, h]) = placement.pixel_size {
                        (w as f32, h as f32)
                    } else if placement.scaled {
                        (
                            placement.cols as f32 * cell_w - placement.offset_x as f32,
                            placement.rows as f32 * cell_h - placement.offset_y as f32,
                        )
                    } else {
                        (sw as f32, sh as f32)
                    };
                    let row = (placement.line - top) as f32;
                    let (iw, ih) = (image.width.max(1) as f32, image.height.max(1) as f32);
                    self.push(
                        layer_for_z(placement.z),
                        QuadSource::Image(image.id),
                        ImageInstance {
                            pos: [
                                padding[0] + placement.col as f32 * cell_w + placement.offset_x as f32,
                                padding[1] + row * cell_h + placement.offset_y as f32,
                            ],
                            size: [width, height],
                            uv: [sx as f32 / iw, sy as f32 / ih, (sx + sw) as f32 / iw, (sy + sh) as f32 / ih],
                        },
                    );
                }
                GridQuad::Viewport(idx) => {
                    let (line, col, cols, rows, offset_x, offset_y, z, key, uv) = {
                        let vp = &self.viewport_placements[idx];
                        (vp.line, vp.col, vp.cols, vp.rows, vp.offset_x, vp.offset_y, vp.z, vp.key, vp.uv)
                    };
                    let row = (line - top) as f32;
                    let width = (cols as f32 * cell_w - offset_x as f32).max(0.0);
                    let height = (rows as f32 * cell_h - offset_y as f32).max(0.0);
                    if width <= 0.0 || height <= 0.0 {
                        continue;
                    }
                    self.push(
                        layer_for_z(z),
                        QuadSource::Viewport(key),
                        ImageInstance {
                            pos: [
                                padding[0] + col as f32 * cell_w + offset_x as f32,
                                padding[1] + row * cell_h + offset_y as f32,
                            ],
                            size: [width, height],
                            uv,
                        },
                    );
                }
            }
        }

        // Unicode placeholders: each cell shows one tile of a virtual placement.
        // Contiguous `U=1` GPU viewport tiles are coalesced both horizontally and vertically
        // into maximal rectangles (so a 160x60 viewport emits 1 quad instead of 9,600 quads).
        if !has_virtual {
            return;
        }
        struct ActiveVpRect {
            vp_idx: usize,
            x_start: usize,
            x_end: usize,
            tile_col_start: u32,
            tile_row: u32,
            inst_idx: usize,
        }
        let mut prev_vp_rects: Vec<ActiveVpRect> = Vec::new();
        let mut curr_vp_rects: Vec<ActiveVpRect> = Vec::new();

        for (y, row) in snapshot.rows.iter().enumerate() {
            curr_vp_rects.clear();
            let mut previous = None;
            let mut open_vp: Option<(usize, usize, usize, u32, u32)> = None;
            let end = row.occupied().min(row.cells.len());

            let flush_vp_run = |open: &mut Option<(usize, usize, usize, u32, u32)>,
                                prev_rects: &[ActiveVpRect],
                                curr_rects: &mut Vec<ActiveVpRect>,
                                this: &mut Self| {
                let Some((vp_idx, x_start, x_end, tile_col_start, tile_row)) = open.take() else {
                    return;
                };
                let vp = &this.viewport_placements[vp_idx];
                let (vp_cols, vp_rows) = (vp.cols.max(1), vp.rows.max(1));
                let [bu0, bv0, bu1, bv1] = vp.uv;
                let v1 = bv0 + ((tile_row + 1) as f32 / vp_rows as f32) * (bv1 - bv0);

                if let Some(prev) = prev_rects.iter().find(|r| {
                    r.vp_idx == vp_idx
                        && r.x_start == x_start
                        && r.x_end == x_end
                        && r.tile_col_start == tile_col_start
                        && r.tile_row + 1 == tile_row
                }) {
                    this.instances[prev.inst_idx].size[1] += cell_h;
                    this.instances[prev.inst_idx].uv[3] = v1;
                    curr_rects.push(ActiveVpRect {
                        vp_idx,
                        x_start,
                        x_end,
                        tile_col_start,
                        tile_row,
                        inst_idx: prev.inst_idx,
                    });
                    return;
                }

                let span_cols = (x_end - x_start) as u32;
                let u0 = bu0 + (tile_col_start as f32 / vp_cols as f32) * (bu1 - bu0);
                let u1 = bu0 + ((tile_col_start + span_cols) as f32 / vp_cols as f32) * (bu1 - bu0);
                let v0 = bv0 + (tile_row as f32 / vp_rows as f32) * (bv1 - bv0);
                let (layer, key) = (layer_for_z(vp.z), vp.key);
                let inst_idx = this.instances.len();
                this.push(
                    layer,
                    QuadSource::Viewport(key),
                    ImageInstance {
                        pos: [padding[0] + x_start as f32 * cell_w, padding[1] + y as f32 * cell_h],
                        size: [span_cols as f32 * cell_w, cell_h],
                        uv: [u0, v0, u1, v1],
                    },
                );
                curr_rects.push(ActiveVpRect { vp_idx, x_start, x_end, tile_col_start, tile_row, inst_idx });
            };

            for (x, cell) in row.cells[..end].iter().enumerate() {
                if cell.ch != PLACEHOLDER {
                    flush_vp_run(&mut open_vp, &prev_vp_rects, &mut curr_vp_rects, self);
                    previous = None;
                    continue;
                }
                let underline_color = snapshot.extended(cell.extended).underline_color;
                let combining = cell.flags.contains(Flags::GRAPHEME).then(|| row.combining(x)).flatten();
                let Some(tile) = placeholder_cell(cell, underline_color, combining, previous) else {
                    flush_vp_run(&mut open_vp, &prev_vp_rects, &mut curr_vp_rects, self);
                    previous = None;
                    continue;
                };
                previous = Some(tile);
                if let Some(image) = images.get(&tile.image_id) {
                    flush_vp_run(&mut open_vp, &prev_vp_rects, &mut curr_vp_rects, self);
                    let Some(placement) = snapshot
                        .placements
                        .iter()
                        .find(|p| {
                            p.virtual_placement && p.image_id == tile.image_id && p.placement_id == tile.placement_id
                        })
                        .or_else(|| {
                            (tile.placement_id == 0)
                                .then(|| {
                                    snapshot
                                        .placements
                                        .iter()
                                        .find(|p| p.virtual_placement && p.image_id == tile.image_id)
                                })
                                .flatten()
                        })
                    else {
                        continue;
                    };
                    // Fit the image into the placement's cell box, centered, keeping its aspect ratio.
                    let [sx, sy, sw, sh] = placement.source;
                    let box_w = placement.cols as f32 * cell_w;
                    let box_h = placement.rows as f32 * cell_h;
                    let scale = (box_w / sw.max(1) as f32).min(box_h / sh.max(1) as f32);
                    let (fit_w, fit_h) = (sw as f32 * scale, sh as f32 * scale);
                    let (origin_x, origin_y) = ((box_w - fit_w) / 2.0, (box_h - fit_h) / 2.0);
                    let (cell_x, cell_y) = (tile.col as f32 * cell_w, tile.row as f32 * cell_h);
                    let x0 = cell_x.max(origin_x);
                    let y0 = cell_y.max(origin_y);
                    let x1 = (cell_x + cell_w).min(origin_x + fit_w);
                    let y1 = (cell_y + cell_h).min(origin_y + fit_h);
                    if x0 >= x1 || y0 >= y1 {
                        continue;
                    }
                    self.ensure_texture(device, queue, image, srgb);
                    let (iw, ih) = (image.width.max(1) as f32, image.height.max(1) as f32);
                    let u = |px: f32| (sx as f32 + (px - origin_x) / scale) / iw;
                    let v = |py: f32| (sy as f32 + (py - origin_y) / scale) / ih;
                    self.push(
                        Layer::AboveText,
                        QuadSource::Image(image.id),
                        ImageInstance {
                            pos: [
                                padding[0] + x as f32 * cell_w + (x0 - cell_x),
                                padding[1] + y as f32 * cell_h + (y0 - cell_y),
                            ],
                            size: [x1 - x0, y1 - y0],
                            uv: [u(x0), v(y0), u(x1), v(y1)],
                        },
                    );
                } else if let Some(vp_idx) = self
                    .viewport_placements
                    .iter()
                    .position(|vp| {
                        vp.virtual_placement
                            && vp.key.asset_id == tile.image_id
                            && vp.key.placement_id == tile.placement_id
                    })
                    .or_else(|| {
                        (tile.placement_id == 0)
                            .then(|| {
                                self.viewport_placements
                                    .iter()
                                    .position(|vp| vp.virtual_placement && vp.key.asset_id == tile.image_id)
                            })
                            .flatten()
                    })
                    .filter(|&idx| self.viewport_textures.contains_key(&self.viewport_placements[idx].key))
                {
                    let vp = &self.viewport_placements[vp_idx];
                    let (vp_cols, vp_rows) = (vp.cols.max(1), vp.rows.max(1));
                    if tile.col >= vp_cols || tile.row >= vp_rows {
                        flush_vp_run(&mut open_vp, &prev_vp_rects, &mut curr_vp_rects, self);
                        continue;
                    }
                    if let Some((o_vp, o_xs, o_xe, o_tc, o_tr)) = open_vp
                        && o_vp == vp_idx
                        && o_xe == x
                        && o_tr == tile.row
                        && o_tc + (o_xe - o_xs) as u32 == tile.col
                    {
                        open_vp = Some((o_vp, o_xs, x + 1, o_tc, o_tr));
                    } else {
                        flush_vp_run(&mut open_vp, &prev_vp_rects, &mut curr_vp_rects, self);
                        open_vp = Some((vp_idx, x, x + 1, tile.col, tile.row));
                    }
                } else {
                    flush_vp_run(&mut open_vp, &prev_vp_rects, &mut curr_vp_rects, self);
                }
            }
            flush_vp_run(&mut open_vp, &prev_vp_rects, &mut curr_vp_rects, self);
            std::mem::swap(&mut prev_vp_rects, &mut curr_vp_rects);
        }
    }

    fn push(&mut self, layer: Layer, source: QuadSource, instance: ImageInstance) {
        self.layers[layer as usize].push((source, self.instances.len() as u32));
        self.instances.push(instance);
    }

    /// Uploads an image, reusing its texture when only the pixels changed (video frames).
    fn ensure_texture(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, image: &Image, srgb: bool) {
        let size = (image.width, image.height);
        let reuse = match self.textures.get(&image.id) {
            Some(gpu) if gpu.generation == image.generation => return,
            Some(gpu) => gpu.size == size,
            None => false,
        };
        if !reuse {
            let texture = device.create_texture(&wgpu::TextureDescriptor {
                label: Some("image"),
                size: wgpu::Extent3d { width: image.width, height: image.height, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: if srgb { wgpu::TextureFormat::Rgba8UnormSrgb } else { wgpu::TextureFormat::Rgba8Unorm },
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            });
            let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
            let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("image"),
                layout: &self.texture_layout,
                entries: &[
                    wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&view) },
                    wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(&self.sampler) },
                ],
            });
            self.textures.insert(image.id, GpuImage { generation: 0, size, texture, bind_group });
        }
        // Textures hold premultiplied alpha. Opaque images need no conversion.
        let pixels: &[u8] = if image.opaque {
            &image.rgba
        } else {
            let chunks = image.rgba.as_chunks::<4>().0;
            self.scratch.clear();
            self.scratch.reserve(chunks.len() * 4);
            for p in chunks {
                let a = u16::from(p[3]);
                let scale = |c: u8| ((u16::from(c) * a + 127) / 255) as u8;
                self.scratch.extend_from_slice(&[scale(p[0]), scale(p[1]), scale(p[2]), p[3]]);
            }
            &self.scratch
        };
        let gpu = self.textures.get_mut(&image.id).expect("texture inserted above");
        queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &gpu.texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            pixels,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(4 * image.width),
                rows_per_image: Some(image.height),
            },
            wgpu::Extent3d { width: image.width, height: image.height, depth_or_array_layers: 1 },
        );
        gpu.generation = image.generation;
        self.textures_updated = true;
    }

    /// Image and viewport quads in the prepared frame.
    pub fn instances(&self) -> usize {
        self.instances.len()
    }

    /// Uploads changed image uniforms/instances to the GPU. Returns whether anything changed.
    pub fn upload_instances(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, viewport: [f32; 2]) -> bool {
        let mut changed = std::mem::take(&mut self.textures_updated);
        if (!self.instances.is_empty() || self.background.is_some()) && self.uploaded_viewport != Some(viewport) {
            queue.write_buffer(&self.uniforms, 0, bytemuck::cast_slice(&[viewport[0], viewport[1], 0.0, 0.0]));
            self.uploaded_viewport = Some(viewport);
            changed = true;
        }
        if let Some(bg) = &self.background {
            let key = (viewport, self.background_generation);
            if self.uploaded_bg != Some(key) {
                let (pos, size, uv) = background_image_quad(bg.size, viewport, bg.fit);
                let instance = ImageInstance { pos, size, uv };
                queue.write_buffer(&bg.buffer, 0, bytemuck::bytes_of(&instance));
                self.uploaded_bg = Some(key);
                changed = true;
            }
        } else if self.uploaded_bg.is_some() {
            self.uploaded_bg = None;
            changed = true;
        }
        if self.instances != self.uploaded_instances {
            if !self.instances.is_empty() {
                if self.instances.len() > self.capacity {
                    self.capacity = self.instances.len().next_power_of_two();
                    self.buffer = create_buffer(device, self.capacity);
                }
                queue.write_buffer(&self.buffer, 0, bytemuck::cast_slice(&self.instances));
            }
            self.uploaded_instances.clone_from(&self.instances);
            changed = true;
        }
        changed
    }

    pub fn draw_background(&self, pass: &mut wgpu::RenderPass<'_>) {
        let Some(bg) = &self.background else { return };
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, &self.uniform_bind_group, &[]);
        pass.set_bind_group(1, &bg.bind_group, &[]);
        pass.set_vertex_buffer(0, bg.buffer.slice(..));
        pass.draw(0..4, 0..1);
    }

    pub fn draw(&self, pass: &mut wgpu::RenderPass<'_>, layer: Layer) {
        let items = &self.layers[layer as usize];
        if items.is_empty() {
            return;
        }
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, &self.uniform_bind_group, &[]);
        pass.set_vertex_buffer(0, self.buffer.slice(..));
        let mut start = 0;
        // Consecutive instances of the same image or viewport share one draw call.
        while start < items.len() {
            let source = items[start].0;
            let mut end = start + 1;
            while end < items.len() && items[end].0 == source && items[end].1 == items[end - 1].1 + 1 {
                end += 1;
            }
            let bind_group = match source {
                QuadSource::Image(id) => self.textures.get(&id).map(|g| &g.bind_group),
                QuadSource::Viewport(key) => self.viewport_textures.get(&key).map(|g| &g.bind_group),
            };
            if let Some(bind_group) = bind_group {
                pass.set_bind_group(1, bind_group, &[]);
                pass.draw(0..4, items[start].1..items[end - 1].1 + 1);
            }
            start = end;
        }
    }
}

fn create_buffer(device: &wgpu::Device, capacity: usize) -> wgpu::Buffer {
    device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("image instances"),
        size: (capacity * size_of::<ImageInstance>()) as u64,
        usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn background_image_quad_handles_fit_modes() {
        let (pos, size, uv) = background_image_quad((200, 100), [100.0, 100.0], BackgroundImageFit::Cover);
        assert_eq!((pos, size), ([0.0, 0.0], [100.0, 100.0]));
        assert!((uv[0] - 0.25).abs() < 1e-4 && (uv[2] - 0.75).abs() < 1e-4);

        let (pos, size, uv) = background_image_quad((200, 100), [100.0, 100.0], BackgroundImageFit::Contain);
        assert_eq!((pos, size, uv), ([0.0, 25.0], [100.0, 50.0], [0.0, 0.0, 1.0, 1.0]));

        let (pos, size, uv) = background_image_quad((200, 100), [100.0, 100.0], BackgroundImageFit::Stretch);
        assert_eq!((pos, size, uv), ([0.0, 0.0], [100.0, 100.0], [0.0, 0.0, 1.0, 1.0]));
    }
}
