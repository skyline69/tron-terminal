//! Lazy `wgpu` 3D viewport renderer bridging `tron-core`'s `T3` state to
//! `tron-render`'s [`ViewportTexture`] slots.
//!
//! Allocates **zero** GPU pipelines, buffers, or depth textures until the first
//! visible [`Scene3dPlacement`] arrives, preserving Tron's 5 ms cold startup.

use std::collections::HashMap as StdHashMap;
use std::mem::size_of;
#[cfg(unix)]
use std::sync::Arc;
use std::time::Instant;

use bytemuck::{Pod, Zeroable};
use foldhash::{HashMap, HashMapExt};
use serde::Deserialize;
use tron_core::{
    AnimationMode, AssetFormat, Flags, InteractionMode, PLACEHOLDER, Scene3dAsset, Scene3dPlacement, ShadingMode,
    Snapshot, ViewportBackground, ViewportCursor, placeholder_cell,
};
use tron_font::CellMetrics;
use tron_render::{
    Gpu, SurfaceRenderer, TerminalRenderer, ViewportKey, ViewportNamespace, ViewportPlacement, ViewportTexture,
};

#[cfg(unix)]
use crate::external::{ExternalSurfaceRegistry, ImportedExternalSurface};
use crate::formats::decode_asset;
use crate::glb::{DecodedMaterial, DecodedScene, Point3d, Vertex3d};
use crate::math::{
    MAT4_IDENTITY, Mat4, OrbitCamera, Vec3, mat4_from_trs, mat4_inverse, mat4_look_at_rh, mat4_mul,
    mat4_perspective_rh, mat4_transform_dir, mat4_transform_point, ray_aabb_intersect, ray_triangle_intersect,
    unproject_ray, vec3_add, vec3_len, vec3_normalize, vec3_scale, vec3_sub,
};

/// Maximum resolution along either axis for a single 3D viewport render target.
const MAX_VIEWPORT_DIM: u32 = 2048;
/// Maximum number of concurrent live GPU 3D render targets kept warm (LRU).
const MAX_ACTIVE_VIEWPORTS: usize = 8;
/// Maximum total GPU mesh/texture memory kept live across cached assets (128 MiB).
const MAX_GPU_ASSET_BYTES: usize = 128 * 1024 * 1024;
/// Maximum debug primitives parsed from a single `a=u` update payload.
const MAX_DEBUG_PRIMITIVES: usize = 65_536;

/// Target interface implemented by both [`TerminalRenderer`] and [`SurfaceRenderer`]
/// so [`Scene3dRenderer`] works identically for embedded and desktop windows.
pub trait ViewportSink {
    fn bind_viewport_texture(&mut self, key: ViewportKey, texture: Option<ViewportTexture>) -> bool;
    fn set_3d_placements(&mut self, placements: Vec<ViewportPlacement>) -> bool;
}

impl ViewportSink for TerminalRenderer {
    fn bind_viewport_texture(&mut self, key: ViewportKey, texture: Option<ViewportTexture>) -> bool {
        self.set_viewport_texture(key, texture)
    }

    fn set_3d_placements(&mut self, placements: Vec<ViewportPlacement>) -> bool {
        self.set_viewport_placements(placements)
    }
}

impl ViewportSink for SurfaceRenderer {
    fn bind_viewport_texture(&mut self, key: ViewportKey, texture: Option<ViewportTexture>) -> bool {
        self.set_viewport_texture(key, texture)
    }

    fn set_3d_placements(&mut self, placements: Vec<ViewportPlacement>) -> bool {
        self.set_viewport_placements(placements)
    }
}

/// Result of pointer hit-testing against visible 3D viewports.
#[derive(Clone, Debug, PartialEq)]
pub struct HitViewport {
    pub asset_id: u32,
    pub placement_id: u32,
    pub interaction: InteractionMode,
    pub pick: bool,
    pub cursor: ViewportCursor,
    pub drag_cursor: ViewportCursor,
    /// Clipped visible pixel rectangle `[x, y, width, height]`.
    pub pixel_rect: [f32; 4],
    /// Full unclipped viewport pixel rectangle `[x, y, width, height]` (used for raycasting).
    pub full_pixel_rect: [f32; 4],
}

/// Closest mesh triangle hit returned by [`Scene3dRenderer::pick`].
#[derive(Clone, Debug, PartialEq)]
pub struct PickResult {
    pub asset_id: u32,
    pub placement_id: u32,
    pub node_index: usize,
    pub node_name: Option<String>,
    pub world_pos: [f32; 3],
    pub world_normal: [f32; 3],
    pub distance: f32,
}

impl HitViewport {
    pub fn key(&self) -> (u32, u32) {
        (self.asset_id, self.placement_id)
    }
}

#[repr(C)]
#[derive(Copy, Clone, Pod, Zeroable)]
struct FrameUniforms {
    view_proj: [[f32; 4]; 4],
    view: [[f32; 4]; 4],
    eye: [f32; 4],
    shading_mode: u32,
    _pad: [u32; 3],
}

#[repr(C)]
#[derive(Copy, Clone, Pod, Zeroable)]
struct DrawUniforms {
    model: [[f32; 4]; 4],
    base_color: [f32; 4],
    emissive: [f32; 4], // rgb + metallic in w
    params: [f32; 4],   // x = roughness, y = has_texture
}

#[repr(C)]
#[derive(Copy, Clone, Pod, Zeroable)]
struct LineVertex {
    position: [f32; 3],
    color: [f32; 4],
}

const MESH_ATTRS: [wgpu::VertexAttribute; 4] = wgpu::vertex_attr_array![
    0 => Float32x3,
    1 => Float32x3,
    2 => Float32x2,
    3 => Float32x4,
];

const LINE_ATTRS: [wgpu::VertexAttribute; 2] = wgpu::vertex_attr_array![
    0 => Float32x3,
    1 => Float32x4,
];

const POINT_ATTRS: [wgpu::VertexAttribute; 2] = wgpu::vertex_attr_array![
    0 => Float32x3,
    1 => Float32x4,
];

struct Gpu3dPipelines {
    sample_count: u32,
    frame_layout: wgpu::BindGroupLayout,
    draw_layout: wgpu::BindGroupLayout,
    mesh_pipeline_cull: wgpu::RenderPipeline,
    mesh_pipeline_double_sided: wgpu::RenderPipeline,
    line_pipeline: wgpu::RenderPipeline,
    point_pipeline: wgpu::RenderPipeline,
    sampler: wgpu::Sampler,
    white_view: wgpu::TextureView,
}

impl Gpu3dPipelines {
    fn new(adapter: &wgpu::Adapter, device: &wgpu::Device, queue: &wgpu::Queue) -> Self {
        let color_x4 = adapter
            .get_texture_format_features(wgpu::TextureFormat::Rgba8Unorm)
            .flags
            .contains(wgpu::TextureFormatFeatureFlags::MULTISAMPLE_X4);
        let depth_x4 = adapter
            .get_texture_format_features(wgpu::TextureFormat::Depth24Plus)
            .flags
            .contains(wgpu::TextureFormatFeatureFlags::MULTISAMPLE_X4);
        let sample_count = if color_x4 && depth_x4 { 4 } else { 1 };
        let multisample = wgpu::MultisampleState { count: sample_count, mask: !0, alpha_to_coverage_enabled: false };
        let shader = device.create_shader_module(wgpu::include_wgsl!("scene3d.wgsl"));

        let frame_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("tron3d frame uniforms"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            }],
        });

        let draw_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("tron3d draw uniforms"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });

        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("tron3d pipeline layout"),
            bind_group_layouts: &[Some(&frame_layout), Some(&draw_layout)],
            immediate_size: 0,
        });

        let make_mesh_pipeline = |cull_mode: Option<wgpu::Face>, label: &str| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(label),
                layout: Some(&layout),
                vertex: wgpu::VertexState {
                    module: &shader,
                    entry_point: Some("vs_mesh"),
                    compilation_options: Default::default(),
                    buffers: &[Some(wgpu::VertexBufferLayout {
                        array_stride: size_of::<Vertex3d>() as u64,
                        step_mode: wgpu::VertexStepMode::Vertex,
                        attributes: &MESH_ATTRS,
                    })],
                },
                primitive: wgpu::PrimitiveState {
                    topology: wgpu::PrimitiveTopology::TriangleList,
                    front_face: wgpu::FrontFace::Ccw,
                    cull_mode,
                    ..Default::default()
                },
                depth_stencil: Some(wgpu::DepthStencilState {
                    format: wgpu::TextureFormat::Depth24Plus,
                    depth_write_enabled: Some(true),
                    depth_compare: Some(wgpu::CompareFunction::Less),
                    stencil: Default::default(),
                    bias: Default::default(),
                }),
                multisample,
                fragment: Some(wgpu::FragmentState {
                    module: &shader,
                    entry_point: Some("fs_mesh"),
                    compilation_options: Default::default(),
                    targets: &[Some(wgpu::ColorTargetState {
                        format: wgpu::TextureFormat::Rgba8Unorm,
                        blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                }),
                multiview_mask: None,
                cache: None,
            })
        };

        let mesh_pipeline_cull = make_mesh_pipeline(Some(wgpu::Face::Back), "tron3d mesh cull");
        let mesh_pipeline_double_sided = make_mesh_pipeline(None, "tron3d mesh double-sided");

        let line_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("tron3d lines"),
            layout: Some(&layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_line"),
                compilation_options: Default::default(),
                buffers: &[Some(wgpu::VertexBufferLayout {
                    array_stride: size_of::<LineVertex>() as u64,
                    step_mode: wgpu::VertexStepMode::Vertex,
                    attributes: &LINE_ATTRS,
                })],
            },
            primitive: wgpu::PrimitiveState { topology: wgpu::PrimitiveTopology::LineList, ..Default::default() },
            depth_stencil: Some(wgpu::DepthStencilState {
                format: wgpu::TextureFormat::Depth24Plus,
                depth_write_enabled: Some(false),
                depth_compare: Some(wgpu::CompareFunction::LessEqual),
                stencil: Default::default(),
                bias: Default::default(),
            }),
            multisample,
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_line"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format: wgpu::TextureFormat::Rgba8Unorm,
                    blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            multiview_mask: None,
            cache: None,
        });

        let point_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("tron3d point cloud"),
            layout: Some(&layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_point"),
                compilation_options: Default::default(),
                buffers: &[Some(wgpu::VertexBufferLayout {
                    array_stride: size_of::<Point3d>() as u64,
                    step_mode: wgpu::VertexStepMode::Instance,
                    attributes: &POINT_ATTRS,
                })],
            },
            primitive: wgpu::PrimitiveState { topology: wgpu::PrimitiveTopology::TriangleStrip, ..Default::default() },
            depth_stencil: Some(wgpu::DepthStencilState {
                format: wgpu::TextureFormat::Depth24Plus,
                depth_write_enabled: Some(true),
                depth_compare: Some(wgpu::CompareFunction::Less),
                stencil: Default::default(),
                bias: Default::default(),
            }),
            multisample,
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_point"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format: wgpu::TextureFormat::Rgba8Unorm,
                    blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            multiview_mask: None,
            cache: None,
        });

        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("tron3d sampler"),
            address_mode_u: wgpu::AddressMode::Repeat,
            address_mode_v: wgpu::AddressMode::Repeat,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });

        let white_tex = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("tron3d fallback white"),
            size: wgpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &white_tex,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            &[255, 255, 255, 255],
            wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(4), rows_per_image: Some(1) },
            wgpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 1 },
        );
        let white_view = white_tex.create_view(&wgpu::TextureViewDescriptor::default());

        Self {
            sample_count,
            frame_layout,
            draw_layout,
            mesh_pipeline_cull,
            mesh_pipeline_double_sided,
            line_pipeline,
            point_pipeline,
            sampler,
            white_view,
        }
    }
}

struct GpuPrimitive {
    vertex_buffer: wgpu::Buffer,
    index_buffer: wgpu::Buffer,
    index_count: u32,
    wire_buffer: Option<wgpu::Buffer>,
    wire_vertex_count: u32,
    material: DecodedMaterial,
    has_texture: bool,
    draw_buffer: wgpu::Buffer,
    draw_bind_group: wgpu::BindGroup,
}

struct GpuMesh {
    primitives: Vec<GpuPrimitive>,
}

struct GpuPointCloud {
    buffer: wgpu::Buffer,
    count: u32,
}

struct GpuAsset {
    generation: u64,
    scene: DecodedScene,
    meshes: Vec<GpuMesh>,
    point_clouds: Vec<GpuPointCloud>,
    gpu_bytes: usize,
    last_used_tick: u64,
}

impl GpuAsset {
    fn from_asset(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        pipes: &Gpu3dPipelines,
        asset: &Scene3dAsset,
        tick: u64,
    ) -> Option<Self> {
        let scene = match decode_asset(asset.format, &asset.bytes) {
            Ok(s) => s,
            Err(error) => {
                log::warn!("tron-3d: failed to decode asset {}: {error}", asset.id);
                return None;
            }
        };

        let mut gpu_bytes = 0usize;
        let mut tex_views = Vec::with_capacity(scene.textures.len());
        for tex in &scene.textures {
            let gpu_tex = device.create_texture(&wgpu::TextureDescriptor {
                label: Some("tron3d material tex"),
                size: wgpu::Extent3d { width: tex.width.max(1), height: tex.height.max(1), depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8Unorm,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            });
            if !tex.rgba.is_empty() && tex.width > 0 && tex.height > 0 {
                queue.write_texture(
                    wgpu::TexelCopyTextureInfo {
                        texture: &gpu_tex,
                        mip_level: 0,
                        origin: wgpu::Origin3d::ZERO,
                        aspect: wgpu::TextureAspect::All,
                    },
                    &tex.rgba,
                    wgpu::TexelCopyBufferLayout {
                        offset: 0,
                        bytes_per_row: Some(4 * tex.width),
                        rows_per_image: Some(tex.height),
                    },
                    wgpu::Extent3d { width: tex.width, height: tex.height, depth_or_array_layers: 1 },
                );
                gpu_bytes = gpu_bytes.saturating_add(tex.rgba.len());
            }
            tex_views.push(gpu_tex.create_view(&wgpu::TextureViewDescriptor::default()));
        }

        let mut meshes = Vec::with_capacity(scene.meshes.len());
        for mesh in &scene.meshes {
            let mut primitives = Vec::with_capacity(mesh.primitives.len());
            for prim in &mesh.primitives {
                if prim.vertices.is_empty() || prim.indices.is_empty() {
                    continue;
                }
                let vb_bytes = bytemuck::cast_slice(&prim.vertices);
                let ib_bytes = bytemuck::cast_slice(&prim.indices);
                let vertex_buffer = device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("tron3d vertices"),
                    size: vb_bytes.len() as u64,
                    usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                });
                queue.write_buffer(&vertex_buffer, 0, vb_bytes);

                let index_buffer = device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("tron3d indices"),
                    size: ib_bytes.len() as u64,
                    usage: wgpu::BufferUsages::INDEX | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                });
                queue.write_buffer(&index_buffer, 0, ib_bytes);

                gpu_bytes = gpu_bytes.saturating_add(vb_bytes.len()).saturating_add(ib_bytes.len());

                let material = prim.material.and_then(|idx| scene.materials.get(idx)).cloned().unwrap_or_default();
                let tex_view =
                    material.base_color_texture.and_then(|idx| tex_views.get(idx)).unwrap_or(&pipes.white_view);
                let has_texture = material.base_color_texture.is_some();

                let draw_buffer = device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("tron3d draw uniform"),
                    size: size_of::<DrawUniforms>() as u64,
                    usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                });
                let draw_bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some("tron3d draw bg"),
                    layout: &pipes.draw_layout,
                    entries: &[
                        wgpu::BindGroupEntry { binding: 0, resource: draw_buffer.as_entire_binding() },
                        wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(tex_view) },
                        wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::Sampler(&pipes.sampler) },
                    ],
                });

                primitives.push(GpuPrimitive {
                    vertex_buffer,
                    index_buffer,
                    index_count: prim.indices.len() as u32,
                    wire_buffer: None,
                    wire_vertex_count: 0,
                    material,
                    has_texture,
                    draw_buffer,
                    draw_bind_group,
                });
            }
            meshes.push(GpuMesh { primitives });
        }

        let mut point_clouds = Vec::with_capacity(scene.point_clouds.len());
        for cloud in &scene.point_clouds {
            if cloud.points.is_empty() {
                continue;
            }
            let bytes = bytemuck::cast_slice(&cloud.points);
            let buffer = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("tron3d point cloud"),
                size: bytes.len() as u64,
                usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            queue.write_buffer(&buffer, 0, bytes);
            gpu_bytes = gpu_bytes.saturating_add(bytes.len());
            point_clouds.push(GpuPointCloud { buffer, count: cloud.points.len() as u32 });
        }

        Some(Self { generation: asset.generation, scene, meshes, point_clouds, gpu_bytes, last_used_tick: tick })
    }

    /// Lazily builds portable line-list vertices for wireframe shading only if wireframe is requested.
    fn ensure_wireframes(&mut self, device: &wgpu::Device, queue: &wgpu::Queue) {
        for (mesh_idx, gpu_mesh) in self.meshes.iter_mut().enumerate() {
            let Some(decoded_mesh) = self.scene.meshes.get(mesh_idx) else { continue };
            for (prim_idx, gpu_prim) in gpu_mesh.primitives.iter_mut().enumerate() {
                if gpu_prim.wire_buffer.is_some() {
                    continue;
                }
                let Some(decoded_prim) = decoded_mesh.primitives.get(prim_idx) else { continue };
                let color = [0.31, 0.84, 1.0, 0.92];
                let mut lines = Vec::with_capacity(decoded_prim.indices.len() * 2);
                for tri in decoded_prim.indices.as_chunks::<3>().0 {
                    let Some(v0) = decoded_prim.vertices.get(tri[0] as usize) else { continue };
                    let Some(v1) = decoded_prim.vertices.get(tri[1] as usize) else { continue };
                    let Some(v2) = decoded_prim.vertices.get(tri[2] as usize) else { continue };
                    lines.push(LineVertex { position: v0.position, color });
                    lines.push(LineVertex { position: v1.position, color });
                    lines.push(LineVertex { position: v1.position, color });
                    lines.push(LineVertex { position: v2.position, color });
                    lines.push(LineVertex { position: v2.position, color });
                    lines.push(LineVertex { position: v0.position, color });
                }
                if lines.is_empty() {
                    continue;
                }
                let bytes = bytemuck::cast_slice(&lines);
                let buf = device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("tron3d wireframe"),
                    size: bytes.len() as u64,
                    usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                });
                queue.write_buffer(&buf, 0, bytes);
                gpu_prim.wire_vertex_count = lines.len() as u32;
                gpu_prim.wire_buffer = Some(buf);
                self.gpu_bytes = self.gpu_bytes.saturating_add(bytes.len());
            }
        }
    }
}

#[derive(Copy, Clone, PartialEq, Eq)]
struct RenderCacheKey {
    asset_generation: u64,
    update_generation: u64,
    camera_bits: [u32; 7],
    anim_key: Option<(u32, u32)>,
    shading: ShadingMode,
    background: ViewportBackground,
    pixel_size: [u32; 2],
}

struct ViewportEntry {
    camera: OrbitCamera,
    default_center: Vec3,
    default_radius: f32,
    dragging: bool,
    last_animation: AnimationMode,
    anim_time: f32,
    active_anim_sample: Option<(usize, f32)>,
    shading_override: Option<ShadingMode>,
    last_update_generation: u64,
    parsed_update: Option<SceneUpdate>,
    color_view: Option<wgpu::TextureView>,
    msaa_color_view: Option<wgpu::TextureView>,
    depth_view: Option<wgpu::TextureView>,
    size: [u32; 2],
    frame_buffer: wgpu::Buffer,
    frame_bind_group: wgpu::BindGroup,
    debug_draw_buffer: wgpu::Buffer,
    debug_draw_bind_group: wgpu::BindGroup,
    point_draw_buffer: wgpu::Buffer,
    point_draw_bind_group: wgpu::BindGroup,
    last_rendered: Option<RenderCacheKey>,
    texture_generation: u64,
    last_used_tick: u64,
}

impl ViewportEntry {
    fn new(
        device: &wgpu::Device,
        pipes: &Gpu3dPipelines,
        camera: OrbitCamera,
        center: Vec3,
        radius: f32,
        animation: AnimationMode,
        tick: u64,
    ) -> Self {
        let frame_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("tron3d frame uniform"),
            size: size_of::<FrameUniforms>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let frame_bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("tron3d frame bg"),
            layout: &pipes.frame_layout,
            entries: &[wgpu::BindGroupEntry { binding: 0, resource: frame_buffer.as_entire_binding() }],
        });
        let debug_draw_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("tron3d debug draw uniform"),
            size: size_of::<DrawUniforms>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let debug_draw_bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("tron3d debug draw bg"),
            layout: &pipes.draw_layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: debug_draw_buffer.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&pipes.white_view) },
                wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::Sampler(&pipes.sampler) },
            ],
        });
        let point_draw_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("tron3d point draw uniform"),
            size: size_of::<DrawUniforms>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let point_draw_bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("tron3d point draw bg"),
            layout: &pipes.draw_layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: point_draw_buffer.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&pipes.white_view) },
                wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::Sampler(&pipes.sampler) },
            ],
        });
        let anim_time = match animation {
            AnimationMode::Paused(t) => t,
            AnimationMode::Play { .. } => 0.0,
        };
        Self {
            camera,
            default_center: center,
            default_radius: radius,
            dragging: false,
            last_animation: animation,
            anim_time,
            active_anim_sample: None,
            shading_override: None,
            last_update_generation: 0,
            parsed_update: None,
            color_view: None,
            msaa_color_view: None,
            depth_view: None,
            size: [0, 0],
            frame_buffer,
            frame_bind_group,
            debug_draw_buffer,
            debug_draw_bind_group,
            point_draw_buffer,
            point_draw_bind_group,
            last_rendered: None,
            texture_generation: 0,
            last_used_tick: tick,
        }
    }

    fn ensure_targets(&mut self, device: &wgpu::Device, size: [u32; 2], sample_count: u32) -> bool {
        let msaa_ok = sample_count <= 1 || self.msaa_color_view.is_some();
        if self.size == size && self.color_view.is_some() && self.depth_view.is_some() && msaa_ok {
            return false;
        }
        let extent = wgpu::Extent3d { width: size[0], height: size[1], depth_or_array_layers: 1 };
        let color = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("tron3d viewport color"),
            size: extent,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        self.msaa_color_view = (sample_count > 1).then(|| {
            let msaa = device.create_texture(&wgpu::TextureDescriptor {
                label: Some("tron3d viewport msaa"),
                size: extent,
                mip_level_count: 1,
                sample_count,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8Unorm,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
                view_formats: &[],
            });
            msaa.create_view(&wgpu::TextureViewDescriptor::default())
        });
        let depth = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("tron3d viewport depth"),
            size: extent,
            mip_level_count: 1,
            sample_count,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Depth24Plus,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        });
        self.color_view = Some(color.create_view(&wgpu::TextureViewDescriptor::default()));
        self.depth_view = Some(depth.create_view(&wgpu::TextureViewDescriptor::default()));
        self.size = size;
        self.last_rendered = None;
        true
    }
}

#[derive(Deserialize, Default)]
struct SceneUpdate {
    camera: Option<CameraOverride>,
    #[serde(default)]
    transforms: StdHashMap<String, TransformOverride>,
    #[serde(default)]
    visibility: StdHashMap<String, bool>,
    debug: Option<DebugOverlay>,
}

#[derive(Deserialize)]
struct CameraOverride {
    pos: [f32; 3],
    target: [f32; 3],
    #[serde(default = "default_up")]
    up: [f32; 3],
    #[serde(default = "default_fov")]
    fov_deg: f32,
}

fn default_up() -> [f32; 3] {
    [0.0, 1.0, 0.0]
}

fn default_fov() -> f32 {
    40.0
}

#[derive(Deserialize)]
struct TransformOverride {
    t: Option<[f32; 3]>,
    r: Option<[f32; 4]>,
    s: Option<[f32; 3]>,
}

#[derive(Deserialize, Default)]
struct DebugOverlay {
    #[serde(default)]
    lines: Vec<DebugLine>,
    #[serde(default)]
    boxes: Vec<DebugBox>,
}

#[derive(Deserialize)]
struct DebugLine {
    a: [f32; 3],
    b: [f32; 3],
    #[serde(default = "default_debug_rgba")]
    rgba: [u8; 4],
}

#[derive(Deserialize)]
struct DebugBox {
    min: [f32; 3],
    max: [f32; 3],
    #[serde(default = "default_debug_rgba")]
    rgba: [u8; 4],
}

fn default_debug_rgba() -> [u8; 4] {
    [80, 220, 255, 255]
}

#[derive(Copy, Clone, PartialEq, Eq)]
struct VirtualBoundsKey {
    scene3d_generation: u64,
    top_line: i64,
    alt_screen: bool,
    rows: usize,
    cols: usize,
}

/// Lazy GPU 3D viewport engine.
///
/// Constructing [`Scene3dRenderer::new`] performs zero GPU allocations. Pipelines
/// and buffers are created on demand when the first visible `T3` placement appears.
pub struct Scene3dRenderer {
    gpu: Gpu,
    pipelines: Option<Gpu3dPipelines>,
    assets: HashMap<u32, GpuAsset>,
    viewports: HashMap<(u32, u32), ViewportEntry>,
    virtual_bounds: HashMap<(u32, u32), VirtualBounds>,
    virtual_bounds_key: Option<VirtualBoundsKey>,
    #[cfg(unix)]
    external_registry: Option<Arc<ExternalSurfaceRegistry>>,
    #[cfg(unix)]
    external_textures: HashMap<String, Option<ImportedExternalSurface>>,
    active_keys: Vec<ViewportKey>,
    tick: u64,
    last_tick: Option<Instant>,
}

impl Scene3dRenderer {
    pub fn new(gpu: Gpu) -> Self {
        Self {
            gpu,
            pipelines: None,
            assets: HashMap::new(),
            viewports: HashMap::new(),
            virtual_bounds: HashMap::new(),
            virtual_bounds_key: None,
            #[cfg(unix)]
            external_registry: None,
            #[cfg(unix)]
            external_textures: HashMap::new(),
            active_keys: Vec::new(),
            tick: 0,
            last_tick: None,
        }
    }

    /// Attaches a local [`ExternalSurfaceRegistry`] (`$TRON_SURFACE_SOCK`) so `f=ext,t=e`
    /// placements import and composite directly through `tron-render`'s `External` viewport slots.
    #[cfg(unix)]
    pub fn set_external_surfaces(&mut self, registry: Arc<ExternalSurfaceRegistry>) {
        self.external_registry = Some(registry);
    }

    /// True if any external GPU surface placement is currently visible in this renderer.
    pub fn has_external_surfaces(&self) -> bool {
        self.active_keys.iter().any(|k| k.namespace == ViewportNamespace::External)
    }

    /// Marks the start of a pointer drag on `key`, stopping any coasting inertia.
    pub fn begin_drag(&mut self, key: (u32, u32)) {
        if let Some(entry) = self.viewports.get_mut(&key) {
            entry.dragging = true;
            entry.camera.stop_inertia();
        }
    }

    /// Marks the end of a pointer drag on `key`, releasing smooth orbit inertia if moving.
    pub fn end_drag(&mut self, key: (u32, u32)) {
        if let Some(entry) = self.viewports.get_mut(&key) {
            entry.dragging = false;
        }
    }

    /// Advances active glTF keyframe animations and smooth orbit camera inertia.
    ///
    /// Returns `true` if any visible viewport needs a re-render on this frame.
    pub fn tick(&mut self, snapshot: &Snapshot, now: Instant) -> bool {
        let dt = self
            .last_tick
            .map_or(1.0 / 60.0, |prev| now.saturating_duration_since(prev).as_secs_f32())
            .clamp(0.0, 0.05);
        self.last_tick = Some(now);
        if self.viewports.is_empty() {
            return false;
        }

        let mut changed = false;
        for entry in self.viewports.values_mut() {
            if !entry.dragging && entry.camera.has_inertia() && entry.camera.step_inertia(dt) {
                changed = true;
            }
        }

        for p in &snapshot.scene3d_placements {
            let AnimationMode::Play { clip } = p.animation else { continue };
            let render_key = ViewportKey {
                namespace: ViewportNamespace::Scene3d,
                asset_id: p.asset_id,
                placement_id: p.placement_id,
            };
            if !self.active_keys.contains(&render_key) {
                continue;
            }
            let Some(gpu_asset) = self.assets.get(&p.asset_id) else { continue };
            if gpu_asset.scene.animations.get(clip as usize).is_none_or(|a| a.duration <= 1e-5) {
                continue;
            }
            if let Some(entry) = self.viewports.get_mut(&(p.asset_id, p.placement_id)) {
                entry.anim_time += dt;
                entry.active_anim_sample = Some((clip as usize, entry.anim_time));
                changed = true;
            }
        }

        changed
    }

    /// True if any visible 3D viewport is actively animating (glTF clip or orbit inertia).
    pub fn needs_animation(&self, snapshot: &Snapshot) -> bool {
        if self.viewports.values().any(|e| !e.dragging && e.camera.has_inertia()) {
            return true;
        }
        snapshot.scene3d_placements.iter().any(|p| {
            let AnimationMode::Play { clip } = p.animation else { return false };
            let render_key = ViewportKey {
                namespace: ViewportNamespace::Scene3d,
                asset_id: p.asset_id,
                placement_id: p.placement_id,
            };
            self.active_keys.contains(&render_key)
                && self
                    .assets
                    .get(&p.asset_id)
                    .and_then(|a| a.scene.animations.get(clip as usize))
                    .is_some_and(|a| a.duration > 1e-5)
        })
    }

    /// Active MSAA sample count once the lazy 3D GPU pipelines have been initialized (`4` or `1`).
    pub fn msaa_sample_count(&self) -> Option<u32> {
        self.pipelines.as_ref().map(|p| p.sample_count)
    }

    /// True if any 3D viewport placement is currently active in `snapshot`.
    pub fn has_scenes(snapshot: &Snapshot) -> bool {
        !snapshot.scene3d_placements.is_empty()
    }

    /// Hit-tests physical window pixel `(x, y)` against visible 3D placements
    /// (both direct grid placements and `U=1` Unicode placeholder tiles),
    /// returning the topmost matching placement (highest `z`).
    pub fn hit_test(
        &self,
        snapshot: &Snapshot,
        x: f64,
        y: f64,
        metrics: CellMetrics,
        content_origin: [f32; 2],
        scroll_offset: f32,
    ) -> Option<HitViewport> {
        if snapshot.scene3d_placements.is_empty() {
            return None;
        }
        let (cell_w, cell_h) = (metrics.width as f32, metrics.height as f32);
        let top = snapshot.top_line;
        let rows = snapshot.rows() as i64;
        let (px, py) = (x as f32, y as f32);
        let mut best: Option<(i32, HitViewport)> = None;

        for p in &snapshot.scene3d_placements {
            if p.virtual_placement
                || p.alt_screen != snapshot.alt_screen
                || p.line + i64::from(p.rows) <= top
                || p.line >= top + rows
            {
                continue;
            }
            let rx = content_origin[0] + p.col as f32 * cell_w + p.offset_x as f32;
            let ry = content_origin[1] + scroll_offset + (p.line - top) as f32 * cell_h + p.offset_y as f32;
            let rw = (p.cols as f32 * cell_w - p.offset_x as f32).max(0.0);
            let rh = (p.rows as f32 * cell_h - p.offset_y as f32).max(0.0);
            if px >= rx && px <= rx + rw && py >= ry && py <= ry + rh && best.as_ref().is_none_or(|(z, _)| p.z >= *z) {
                let rect = [rx, ry, rw, rh];
                best = Some((
                    p.z,
                    HitViewport {
                        asset_id: p.asset_id,
                        placement_id: p.placement_id,
                        interaction: p.interaction,
                        pick: p.pick,
                        cursor: p.cursor.clone(),
                        drag_cursor: p.drag_cursor.clone(),
                        pixel_rect: rect,
                        full_pixel_rect: rect,
                    },
                ));
            }
        }

        // Also check `U=1` virtual placements visible through Unicode placeholder cells,
        // using cached bounds from `sync_and_render` (O(1) on pointer move) when available.
        if snapshot.scene3d_placements.iter().any(|p| p.virtual_placement) {
            let fallback;
            let virtual_bounds = if self.virtual_bounds_key.is_some() {
                &self.virtual_bounds
            } else {
                fallback = scan_virtual_placements(snapshot);
                &fallback
            };
            for p in &snapshot.scene3d_placements {
                if !p.virtual_placement {
                    continue;
                }
                let Some(bounds) = virtual_bounds.get(&(p.asset_id, p.placement_id)) else {
                    continue;
                };
                let rx = content_origin[0] + bounds.min_x as f32 * cell_w;
                let ry = content_origin[1] + scroll_offset + bounds.min_y as f32 * cell_h;
                let rw = ((bounds.max_x - bounds.min_x + 1) as f32) * cell_w;
                let rh = ((bounds.max_y - bounds.min_y + 1) as f32) * cell_h;
                if px >= rx
                    && px <= rx + rw
                    && py >= ry
                    && py <= ry + rh
                    && best.as_ref().is_none_or(|(z, _)| p.z >= *z)
                {
                    let full_x = content_origin[0] + bounds.origin_x as f32 * cell_w;
                    let full_y = content_origin[1] + scroll_offset + bounds.origin_y as f32 * cell_h;
                    let full_w = (p.cols.max(1) as f32) * cell_w;
                    let full_h = (p.rows.max(1) as f32) * cell_h;
                    best = Some((
                        p.z,
                        HitViewport {
                            asset_id: p.asset_id,
                            placement_id: p.placement_id,
                            interaction: p.interaction,
                            pick: p.pick,
                            cursor: p.cursor.clone(),
                            drag_cursor: p.drag_cursor.clone(),
                            pixel_rect: [rx, ry, rw, rh],
                            full_pixel_rect: [full_x, full_y, full_w, full_h],
                        },
                    ));
                }
            }
        }

        best.map(|(_, hit)| hit)
    }

    /// Returns the active [`OrbitCamera`] for a live viewport placement, if initialized.
    pub fn camera(&self, key: (u32, u32)) -> Option<OrbitCamera> {
        self.viewports.get(&key).map(|e| e.camera)
    }

    /// Casts a ray from window pixel `(x, y)` into the 3D scene of `hit` and returns
    /// the closest intersected visible mesh node in world coordinates.
    pub fn pick(&self, hit: &HitViewport, x: f64, y: f64) -> Option<PickResult> {
        let [fx, fy, fw, fh] = hit.full_pixel_rect;
        if fw <= 1.0 || fh <= 1.0 {
            return None;
        }
        let key = hit.key();
        let entry = self.viewports.get(&key)?;
        let gpu_asset = self.assets.get(&hit.asset_id)?;
        let aspect = fw / fh;
        let (view_proj, _, _) = if let Some(cam_ov) = entry.parsed_update.as_ref().and_then(|u| u.camera.as_ref()) {
            let v = mat4_look_at_rh(cam_ov.pos, cam_ov.target, cam_ov.up);
            let p = mat4_perspective_rh(cam_ov.fov_deg.clamp(5.0, 150.0).to_radians(), aspect, 0.01, 2000.0);
            (mat4_mul(p, v), v, cam_ov.pos)
        } else {
            entry.camera.matrices(aspect)
        };
        let inv_vp = mat4_inverse(view_proj)?;
        let ndc_x = ((x as f32 - fx) / fw) * 2.0 - 1.0;
        let ndc_y = 1.0 - ((y as f32 - fy) / fh) * 2.0;
        let (ray_origin, ray_dir) = unproject_ray(inv_vp, ndc_x, ndc_y)?;

        let world_transforms =
            compute_effective_transforms(&gpu_asset.scene, entry.active_anim_sample, entry.parsed_update.as_ref());
        let mut closest: Option<PickResult> = None;

        for (node_idx, node) in gpu_asset.scene.nodes.iter().enumerate() {
            let Some(mesh_idx) = node.mesh else { continue };
            if let Some(upd) = entry.parsed_update.as_ref() {
                let hidden = node
                    .name
                    .as_deref()
                    .and_then(|n| upd.visibility.get(n))
                    .or_else(|| upd.visibility.get(&format!("#{node_idx}")))
                    .is_some_and(|&vis| !vis);
                if hidden {
                    continue;
                }
            }
            let Some(decoded_mesh) = gpu_asset.scene.meshes.get(mesh_idx) else { continue };
            let model = world_transforms.get(node_idx).copied().unwrap_or(node.world_transform);
            let Some(inv_model) = mat4_inverse(model) else { continue };

            // Transform ray once into local mesh space.
            let local_origin = mat4_transform_point(inv_model, ray_origin);
            let local_end = mat4_transform_point(inv_model, vec3_add(ray_origin, ray_dir));
            let local_dir = vec3_normalize(vec3_sub(local_end, local_origin));

            for prim in &decoded_mesh.primitives {
                if prim.vertices.is_empty() || prim.indices.len() < 3 {
                    continue;
                }
                let (mut bmin, mut bmax) = ([f32::INFINITY; 3], [f32::NEG_INFINITY; 3]);
                for v in &prim.vertices {
                    for axis in 0..3 {
                        bmin[axis] = bmin[axis].min(v.position[axis]);
                        bmax[axis] = bmax[axis].max(v.position[axis]);
                    }
                }
                if ray_aabb_intersect(local_origin, local_dir, bmin, bmax).is_none() {
                    continue;
                }
                for tri in prim.indices.as_chunks::<3>().0 {
                    let (Some(v0), Some(v1), Some(v2)) = (
                        prim.vertices.get(tri[0] as usize),
                        prim.vertices.get(tri[1] as usize),
                        prim.vertices.get(tri[2] as usize),
                    ) else {
                        continue;
                    };
                    if let Some((t_local, local_normal)) =
                        ray_triangle_intersect(local_origin, local_dir, v0.position, v1.position, v2.position)
                    {
                        let local_hit = vec3_add(local_origin, vec3_scale(local_dir, t_local));
                        let world_pos = mat4_transform_point(model, local_hit);
                        let world_dist = vec3_len(vec3_sub(world_pos, ray_origin));
                        if closest.as_ref().is_none_or(|c| world_dist < c.distance) {
                            let world_normal = vec3_normalize(mat4_transform_dir(model, local_normal));
                            closest = Some(PickResult {
                                asset_id: hit.asset_id,
                                placement_id: hit.placement_id,
                                node_index: node_idx,
                                node_name: node.name.clone(),
                                world_pos,
                                world_normal,
                                distance: world_dist,
                            });
                        }
                    }
                }
            }
        }
        closest
    }

    pub fn orbit(&mut self, key: (u32, u32), dx: f32, dy: f32) -> bool {
        let Some(entry) = self.viewports.get_mut(&key) else { return false };
        entry.camera.orbit(dx, dy);
        true
    }

    pub fn pan(&mut self, key: (u32, u32), dx: f32, dy: f32) -> bool {
        let Some(entry) = self.viewports.get_mut(&key) else { return false };
        let h = entry.size[1].max(1) as f32;
        entry.camera.pan(dx, dy, h);
        true
    }

    pub fn zoom(&mut self, key: (u32, u32), delta: f32) -> bool {
        let Some(entry) = self.viewports.get_mut(&key) else { return false };
        entry.camera.zoom(delta);
        true
    }

    pub fn reset_camera(&mut self, key: (u32, u32)) -> bool {
        let Some(entry) = self.viewports.get_mut(&key) else { return false };
        entry.camera = OrbitCamera::fit_sphere(entry.default_center, entry.default_radius);
        true
    }

    pub fn set_shading(&mut self, key: (u32, u32), mode: ShadingMode) -> bool {
        let Some(entry) = self.viewports.get_mut(&key) else { return false };
        if entry.shading_override == Some(mode) {
            return false;
        }
        entry.shading_override = Some(mode);
        true
    }

    pub fn cycle_shading(&mut self, key: (u32, u32)) -> Option<ShadingMode> {
        let entry = self.viewports.get_mut(&key)?;
        let next = match entry.shading_override.unwrap_or(ShadingMode::Pbr) {
            ShadingMode::Pbr => ShadingMode::Matcap,
            ShadingMode::Matcap => ShadingMode::Wireframe,
            ShadingMode::Wireframe => ShadingMode::Normals,
            ShadingMode::Normals => ShadingMode::Unlit,
            ShadingMode::Unlit => ShadingMode::Pbr,
        };
        entry.shading_override = Some(next);
        Some(next)
    }

    /// Synchronizes `snapshot`'s 3D assets and visible placements, renders any
    /// dirty 3D viewports into offscreen textures, and binds them into `sink`.
    ///
    /// Returns `true` if any GPU 3D pass was rendered or placements changed.
    pub fn sync_and_render(&mut self, snapshot: &Snapshot, metrics: CellMetrics, sink: &mut impl ViewportSink) -> bool {
        if snapshot.scene3d_placements.is_empty() && self.active_keys.is_empty() {
            return false;
        }

        self.tick = self.tick.wrapping_add(1);
        let tick = self.tick;

        // Prune cached GPU assets that were removed from `tron-core`.
        self.assets.retain(|id, _| snapshot.scene3d_assets.contains_key(id));
        self.viewports.retain(|&(aid, pid), _| {
            snapshot.scene3d_placements.iter().any(|p| p.asset_id == aid && p.placement_id == pid)
        });

        let top = snapshot.top_line;
        let rows = snapshot.rows() as i64;
        let has_virtual = snapshot.scene3d_placements.iter().any(|p| p.virtual_placement);
        if has_virtual {
            let vb_key = VirtualBoundsKey {
                scene3d_generation: snapshot.scene3d_generation,
                top_line: top,
                alt_screen: snapshot.alt_screen,
                rows: snapshot.rows(),
                cols: snapshot.cols,
            };
            let any_damaged = snapshot.damaged.iter().any(|&d| d);
            if self.virtual_bounds_key != Some(vb_key) || any_damaged {
                self.virtual_bounds = scan_virtual_placements(snapshot);
                self.virtual_bounds_key = Some(vb_key);
            }
        } else {
            self.virtual_bounds.clear();
            self.virtual_bounds_key = None;
        }
        let visible: Vec<&Scene3dPlacement> = snapshot
            .scene3d_placements
            .iter()
            .filter(|p| {
                if p.virtual_placement {
                    self.virtual_bounds.contains_key(&(p.asset_id, p.placement_id))
                } else {
                    p.alt_screen == snapshot.alt_screen && p.line + i64::from(p.rows) > top && p.line < top + rows
                }
            })
            .collect();

        if visible.is_empty() {
            if !self.active_keys.is_empty() {
                for key in self.active_keys.drain(..) {
                    sink.bind_viewport_texture(key, None);
                }
                return sink.set_3d_placements(Vec::new());
            }
            return false;
        }

        let (_, adapter, device, queue) = self.gpu.handles();

        // Partition visible placements: external GPU surfaces (`f=ext,t=e`) bypass 3D mesh pipelines
        // completely so using zero-copy external textures does NOT even initialize 3D WGSL shaders!
        let mut has_mesh_scene = false;
        for p in &visible {
            let Some(asset) = snapshot.scene3d_assets.get(&p.asset_id) else { continue };
            if asset.format == AssetFormat::External {
                continue;
            }
            has_mesh_scene = true;
        }

        let pipes =
            has_mesh_scene.then(|| self.pipelines.get_or_insert_with(|| Gpu3dPipelines::new(adapter, device, queue)));

        // Decode & upload any new or replaced visible mesh/point-cloud assets.
        if let Some(pipes) = pipes.as_deref() {
            for p in &visible {
                let Some(asset) = snapshot.scene3d_assets.get(&p.asset_id) else { continue };
                if asset.format == AssetFormat::External {
                    continue;
                }
                let needs_upload = self.assets.get(&p.asset_id).is_none_or(|gpu| gpu.generation != asset.generation);
                if needs_upload {
                    if let Some(gpu_asset) = GpuAsset::from_asset(device, queue, pipes, asset, tick) {
                        self.assets.insert(p.asset_id, gpu_asset);
                    }
                } else if let Some(gpu_asset) = self.assets.get_mut(&p.asset_id) {
                    gpu_asset.last_used_tick = tick;
                }
            }
            evict_gpu_assets(&mut self.assets, tick);
        }

        let mut encoder: Option<wgpu::CommandEncoder> = None;
        let mut placements_out = Vec::with_capacity(visible.len());
        let mut new_active_keys = Vec::with_capacity(visible.len());
        let mut any_changed = false;

        #[cfg(unix)]
        let mut live_ext_handles: Vec<String> = Vec::new();

        for p in &visible {
            let Some(asset) = snapshot.scene3d_assets.get(&p.asset_id) else { continue };
            if asset.format == AssetFormat::External {
                #[cfg(unix)]
                if let (Some(registry), Some(handle)) = (self.external_registry.as_ref(), asset.external_handle()) {
                    live_ext_handles.push(handle.to_owned());
                    let slot = self.external_textures.entry(handle.to_owned()).or_insert(None);
                    match registry.sync_texture(handle, device, queue, slot) {
                        Ok(Some((view, size, generation))) => {
                            let render_key = ViewportKey {
                                namespace: ViewportNamespace::External,
                                asset_id: p.asset_id,
                                placement_id: p.placement_id,
                            };
                            any_changed |= sink
                                .bind_viewport_texture(render_key, Some(ViewportTexture { view, size, generation }));
                            new_active_keys.push(render_key);
                            placements_out.push(ViewportPlacement {
                                key: render_key,
                                line: p.line,
                                col: p.col,
                                cols: p.cols,
                                rows: p.rows,
                                offset_x: p.offset_x,
                                offset_y: p.offset_y,
                                z: p.z,
                                alt_screen: p.alt_screen,
                                virtual_placement: p.virtual_placement,
                                uv: [0.0, 0.0, 1.0, 1.0],
                            });
                        }
                        Ok(None) => {}
                        Err(err) => {
                            log::warn!("tron-3d: failed to import external surface `{handle}`: {err}");
                        }
                    }
                }
                continue;
            }

            let Some(pipes) = pipes.as_deref() else { continue };
            let Some(gpu_asset) = self.assets.get_mut(&p.asset_id) else { continue };
            let px_w = (p.cols.saturating_mul(metrics.width).saturating_sub(p.offset_x)).clamp(1, MAX_VIEWPORT_DIM);
            let px_h = (p.rows.saturating_mul(metrics.height).saturating_sub(p.offset_y)).clamp(1, MAX_VIEWPORT_DIM);
            let pixel_size = [px_w, px_h];

            let vp_key = (p.asset_id, p.placement_id);
            let center = gpu_asset.scene.bounds_center;
            let radius = gpu_asset.scene.bounds_radius;
            let entry = self.viewports.entry(vp_key).or_insert_with(|| {
                let cam = OrbitCamera::from_spec(p.camera, center, radius);
                ViewportEntry::new(device, pipes, cam, center, radius, p.animation, tick)
            });
            entry.last_used_tick = tick;
            entry.default_center = center;
            entry.default_radius = radius;

            if entry.last_animation != p.animation {
                entry.last_animation = p.animation;
                entry.anim_time = match p.animation {
                    AnimationMode::Paused(t) => t,
                    AnimationMode::Play { .. } => 0.0,
                };
            }
            let anim_sample = resolve_anim_sample(&gpu_asset.scene, p.animation, entry.anim_time);
            entry.active_anim_sample = anim_sample;

            // Parse new `a=u` JSON payload if update_generation advanced.
            if entry.last_update_generation != p.update_generation {
                entry.last_update_generation = p.update_generation;
                if let Some(ref json) = p.update_payload {
                    match serde_json::from_str::<SceneUpdate>(json) {
                        Ok(upd) => entry.parsed_update = Some(upd),
                        Err(err) => log::debug!("tron-3d: ignoring malformed a=u JSON: {err}"),
                    }
                }
                if p.camera != tron_core::CameraSpec::Auto {
                    entry.camera = OrbitCamera::from_spec(p.camera, center, radius);
                }
                // Clear local shading override when the app explicitly changes shading via a=u.
                entry.shading_override = None;
            }

            let shading = entry.shading_override.unwrap_or(p.shading);
            if shading == ShadingMode::Wireframe {
                gpu_asset.ensure_wireframes(device, queue);
            }

            entry.ensure_targets(device, pixel_size, pipes.sample_count);

            let cache_key = RenderCacheKey {
                asset_generation: gpu_asset.generation,
                update_generation: p.update_generation,
                camera_bits: entry.camera.cache_key(),
                anim_key: anim_sample.map(|(clip, t)| (clip as u32, t.to_bits())),
                shading,
                background: p.background,
                pixel_size,
            };

            if entry.last_rendered != Some(cache_key) {
                let enc = encoder.get_or_insert_with(|| {
                    device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("tron3d frame") })
                });
                encode_viewport_pass(device, queue, pipes, enc, gpu_asset, entry, shading, p.background);
                entry.last_rendered = Some(cache_key);
                entry.texture_generation = entry.texture_generation.wrapping_add(1).max(1);
                any_changed = true;
            }

            let render_key = ViewportKey {
                namespace: ViewportNamespace::Scene3d,
                asset_id: p.asset_id,
                placement_id: p.placement_id,
            };
            if let Some(ref view) = entry.color_view {
                any_changed |= sink.bind_viewport_texture(
                    render_key,
                    Some(ViewportTexture {
                        view: view.clone(),
                        size: pixel_size,
                        generation: entry.texture_generation,
                    }),
                );
                new_active_keys.push(render_key);
                placements_out.push(ViewportPlacement {
                    key: render_key,
                    line: p.line,
                    col: p.col,
                    cols: p.cols,
                    rows: p.rows,
                    offset_x: p.offset_x,
                    offset_y: p.offset_y,
                    z: p.z,
                    alt_screen: p.alt_screen,
                    virtual_placement: p.virtual_placement,
                    uv: [0.0, 0.0, 1.0, 1.0],
                });
            }
        }

        if let Some(enc) = encoder {
            queue.submit([enc.finish()]);
        }

        #[cfg(unix)]
        self.external_textures.retain(|handle, _| live_ext_handles.iter().any(|h| h == handle));

        // Unbind any previously bound keys no longer visible.
        for old_key in &self.active_keys {
            if !new_active_keys.contains(old_key) {
                any_changed |= sink.bind_viewport_texture(*old_key, None);
            }
        }
        self.active_keys = new_active_keys;
        any_changed |= sink.set_3d_placements(placements_out);

        // Enforce active viewport LRU cap (release depth textures on oldest offscreen entries).
        trim_viewport_targets(&mut self.viewports);

        any_changed
    }
}

#[allow(clippy::too_many_arguments)]
fn encode_viewport_pass(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    pipes: &Gpu3dPipelines,
    encoder: &mut wgpu::CommandEncoder,
    asset: &GpuAsset,
    entry: &ViewportEntry,
    shading: ShadingMode,
    background: ViewportBackground,
) {
    let (Some(color_view), Some(depth_view)) = (entry.color_view.as_ref(), entry.depth_view.as_ref()) else {
        return;
    };

    let aspect = entry.size[0].max(1) as f32 / entry.size[1].max(1) as f32;
    let (view_proj, view, eye) = if let Some(cam_ov) = entry.parsed_update.as_ref().and_then(|u| u.camera.as_ref()) {
        let v = mat4_look_at_rh(cam_ov.pos, cam_ov.target, cam_ov.up);
        let p = mat4_perspective_rh(cam_ov.fov_deg.clamp(5.0, 150.0).to_radians(), aspect, 0.01, 2000.0);
        (mat4_mul(p, v), v, cam_ov.pos)
    } else {
        entry.camera.matrices(aspect)
    };

    let mode_id = match shading {
        ShadingMode::Pbr => 0u32,
        ShadingMode::Matcap => 1,
        ShadingMode::Wireframe => 2,
        ShadingMode::Normals => 3,
        ShadingMode::Unlit => 4,
    };
    let frame_u =
        FrameUniforms { view_proj, view, eye: [eye[0], eye[1], eye[2], 1.0], shading_mode: mode_id, _pad: [0; 3] };
    queue.write_buffer(&entry.frame_buffer, 0, bytemuck::bytes_of(&frame_u));

    // Compute world transforms (applying glTF animation & optional `a=u` transform overrides).
    let world_transforms =
        compute_effective_transforms(&asset.scene, entry.active_anim_sample, entry.parsed_update.as_ref());

    if !asset.point_clouds.is_empty() {
        let point_draw_u = DrawUniforms {
            model: MAT4_IDENTITY,
            base_color: [1.0; 4],
            emissive: [0.0; 4],
            params: [entry.size[0].max(1) as f32, entry.size[1].max(1) as f32, 0.0, 0.0],
        };
        queue.write_buffer(&entry.point_draw_buffer, 0, bytemuck::bytes_of(&point_draw_u));
    }

    // Build optional `a=u` debug line buffer before beginning the pass.
    let debug_vb = entry.parsed_update.as_ref().and_then(|u| u.debug.as_ref()).and_then(|dbg| {
        let verts = build_debug_lines(dbg);
        if verts.is_empty() {
            return None;
        }
        let bytes = bytemuck::cast_slice(&verts);
        let buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("tron3d debug lines"),
            size: bytes.len() as u64,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        queue.write_buffer(&buf, 0, bytes);
        let draw_u = DrawUniforms {
            model: MAT4_IDENTITY,
            base_color: [1.0; 4],
            emissive: [0.0; 4],
            params: [0.5, 0.0, 0.0, 0.0],
        };
        queue.write_buffer(&entry.debug_draw_buffer, 0, bytemuck::bytes_of(&draw_u));
        Some((buf, verts.len() as u32))
    });

    // Stage draw uniforms per primitive for visible nodes.
    let mut draw_list: Vec<(usize, usize)> = Vec::new();
    for (node_idx, node) in asset.scene.nodes.iter().enumerate() {
        let Some(mesh_idx) = node.mesh else { continue };
        if let Some(upd) = entry.parsed_update.as_ref() {
            let hidden = node
                .name
                .as_deref()
                .and_then(|n| upd.visibility.get(n))
                .or_else(|| upd.visibility.get(&format!("#{node_idx}")))
                .is_some_and(|&vis| !vis);
            if hidden {
                continue;
            }
        }
        let Some(gpu_mesh) = asset.meshes.get(mesh_idx) else { continue };
        let model = world_transforms.get(node_idx).copied().unwrap_or(node.world_transform);
        for (prim_idx, prim) in gpu_mesh.primitives.iter().enumerate() {
            let draw_u = DrawUniforms {
                model,
                base_color: prim.material.base_color,
                emissive: [
                    prim.material.emissive[0],
                    prim.material.emissive[1],
                    prim.material.emissive[2],
                    prim.material.metallic,
                ],
                params: [prim.material.roughness, if prim.has_texture { 1.0 } else { 0.0 }, 0.0, 0.0],
            };
            queue.write_buffer(&prim.draw_buffer, 0, bytemuck::bytes_of(&draw_u));
            draw_list.push((mesh_idx, prim_idx));
        }
    }

    let clear = match background {
        ViewportBackground::Transparent => wgpu::Color::TRANSPARENT,
        ViewportBackground::Color([r, g, b, a]) => {
            let af = f64::from(a) / 255.0;
            wgpu::Color {
                r: (f64::from(r) / 255.0) * af,
                g: (f64::from(g) / 255.0) * af,
                b: (f64::from(b) / 255.0) * af,
                a: af,
            }
        }
    };

    let (target_view, resolve_target, color_store) = match entry.msaa_color_view.as_ref() {
        Some(msaa) => (msaa, Some(color_view), wgpu::StoreOp::Discard),
        None => (color_view, None, wgpu::StoreOp::Store),
    };

    let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
        label: Some("tron3d viewport"),
        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
            view: target_view,
            depth_slice: None,
            resolve_target,
            ops: wgpu::Operations { load: wgpu::LoadOp::Clear(clear), store: color_store },
        })],
        depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
            view: depth_view,
            depth_ops: Some(wgpu::Operations { load: wgpu::LoadOp::Clear(1.0), store: wgpu::StoreOp::Store }),
            stencil_ops: None,
        }),
        ..Default::default()
    });

    // 1. Solid mesh pass (in Wireframe mode this writes depth + dark translucent silhouette).
    for &(mesh_idx, prim_idx) in &draw_list {
        let prim = &asset.meshes[mesh_idx].primitives[prim_idx];
        let pipeline = if prim.material.double_sided || shading == ShadingMode::Wireframe {
            &pipes.mesh_pipeline_double_sided
        } else {
            &pipes.mesh_pipeline_cull
        };
        pass.set_pipeline(pipeline);
        pass.set_bind_group(0, &entry.frame_bind_group, &[]);
        pass.set_bind_group(1, &prim.draw_bind_group, &[]);
        pass.set_vertex_buffer(0, prim.vertex_buffer.slice(..));
        pass.set_index_buffer(prim.index_buffer.slice(..), wgpu::IndexFormat::Uint32);
        pass.draw_indexed(0..prim.index_count, 0, 0..1);
    }

    // 2. Point cloud splats (`.ply` clouds).
    if !asset.point_clouds.is_empty() {
        pass.set_pipeline(&pipes.point_pipeline);
        pass.set_bind_group(0, &entry.frame_bind_group, &[]);
        pass.set_bind_group(1, &entry.point_draw_bind_group, &[]);
        for cloud in &asset.point_clouds {
            pass.set_vertex_buffer(0, cloud.buffer.slice(..));
            pass.draw(0..4, 0..cloud.count);
        }
    }

    // 3. Portable wireframe overlay pass.
    if shading == ShadingMode::Wireframe {
        pass.set_pipeline(&pipes.line_pipeline);
        pass.set_bind_group(0, &entry.frame_bind_group, &[]);
        for &(mesh_idx, prim_idx) in &draw_list {
            let prim = &asset.meshes[mesh_idx].primitives[prim_idx];
            if let Some(ref wb) = prim.wire_buffer {
                pass.set_bind_group(1, &prim.draw_bind_group, &[]);
                pass.set_vertex_buffer(0, wb.slice(..));
                pass.draw(0..prim.wire_vertex_count, 0..1);
            }
        }
    }

    // 4. Optional `a=u` debug lines/boxes.
    if let Some((ref buf, count)) = debug_vb {
        pass.set_pipeline(&pipes.line_pipeline);
        pass.set_bind_group(0, &entry.frame_bind_group, &[]);
        pass.set_bind_group(1, &entry.debug_draw_bind_group, &[]);
        pass.set_vertex_buffer(0, buf.slice(..));
        pass.draw(0..count, 0..1);
    }
}

fn resolve_anim_sample(scene: &DecodedScene, mode: AnimationMode, elapsed: f32) -> Option<(usize, f32)> {
    if scene.animations.is_empty() {
        return None;
    }
    match mode {
        AnimationMode::Play { clip } => scene.animations.get(clip as usize).map(|_| (clip as usize, elapsed)),
        AnimationMode::Paused(t) if t > 0.0 => Some((0, t)),
        AnimationMode::Paused(_) => None,
    }
}

fn compute_effective_transforms(
    scene: &DecodedScene,
    anim_sample: Option<(usize, f32)>,
    update: Option<&SceneUpdate>,
) -> Vec<Mat4> {
    let has_overrides = update.is_some_and(|u| !u.transforms.is_empty());
    if anim_sample.is_none() && !has_overrides {
        return scene.nodes.iter().map(|n| n.world_transform).collect();
    }
    let mut locals: Vec<Mat4> = match anim_sample {
        Some((clip, t)) => scene.sample_animation_locals(clip, t),
        None => scene.nodes.iter().map(|n| n.local_transform).collect(),
    };
    if let Some(upd) = update.filter(|u| !u.transforms.is_empty()) {
        for (idx, node) in scene.nodes.iter().enumerate() {
            let ov = node
                .name
                .as_deref()
                .and_then(|n| upd.transforms.get(n))
                .or_else(|| upd.transforms.get(&format!("#{idx}")));
            if let Some(tr) = ov {
                locals[idx] = mat4_from_trs(
                    tr.t.unwrap_or(node.translation),
                    tr.r.unwrap_or(node.rotation),
                    tr.s.unwrap_or(node.scale),
                );
            }
        }
    }
    let mut worlds = vec![MAT4_IDENTITY; scene.nodes.len()];
    fn walk(scene: &DecodedScene, locals: &[Mat4], worlds: &mut [Mat4], idx: usize, parent: Mat4, depth: usize) {
        if depth >= 64 || idx >= scene.nodes.len() {
            return;
        }
        let w = mat4_mul(parent, locals[idx]);
        worlds[idx] = w;
        for &child in &scene.nodes[idx].children {
            walk(scene, locals, worlds, child, w, depth + 1);
        }
    }
    for &root in &scene.root_nodes {
        walk(scene, &locals, &mut worlds, root, MAT4_IDENTITY, 0);
    }
    worlds
}

fn build_debug_lines(dbg: &DebugOverlay) -> Vec<LineVertex> {
    let mut out = Vec::new();
    let mut count = 0usize;
    for line in &dbg.lines {
        if count >= MAX_DEBUG_PRIMITIVES {
            break;
        }
        let color = rgba_u8_to_f32(line.rgba);
        out.push(LineVertex { position: line.a, color });
        out.push(LineVertex { position: line.b, color });
        count += 1;
    }
    for bx in &dbg.boxes {
        if count >= MAX_DEBUG_PRIMITIVES {
            break;
        }
        let color = rgba_u8_to_f32(bx.rgba);
        let [x0, y0, z0] = bx.min;
        let [x1, y1, z1] = bx.max;
        let corners = [
            [x0, y0, z0],
            [x1, y0, z0],
            [x1, y1, z0],
            [x0, y1, z0],
            [x0, y0, z1],
            [x1, y0, z1],
            [x1, y1, z1],
            [x0, y1, z1],
        ];
        const EDGES: [(usize, usize); 12] =
            [(0, 1), (1, 2), (2, 3), (3, 0), (4, 5), (5, 6), (6, 7), (7, 4), (0, 4), (1, 5), (2, 6), (3, 7)];
        for (a, b) in EDGES {
            out.push(LineVertex { position: corners[a], color });
            out.push(LineVertex { position: corners[b], color });
        }
        count += 1;
    }
    out
}

fn rgba_u8_to_f32(c: [u8; 4]) -> [f32; 4] {
    [f32::from(c[0]) / 255.0, f32::from(c[1]) / 255.0, f32::from(c[2]) / 255.0, f32::from(c[3]) / 255.0]
}

fn evict_gpu_assets(assets: &mut HashMap<u32, GpuAsset>, current_tick: u64) {
    let mut total: usize = assets.values().map(|a| a.gpu_bytes).sum();
    while total > MAX_GPU_ASSET_BYTES && assets.len() > 1 {
        let Some((&oldest_id, _)) =
            assets.iter().filter(|(_, a)| a.last_used_tick != current_tick).min_by_key(|(_, a)| a.last_used_tick)
        else {
            break;
        };
        if let Some(removed) = assets.remove(&oldest_id) {
            total = total.saturating_sub(removed.gpu_bytes);
        }
    }
}

struct VirtualBounds {
    min_x: usize,
    min_y: usize,
    max_x: usize,
    max_y: usize,
    /// Virtual grid origin `(0, 0)` in screen cell coordinates (may be negative when top/left is clipped).
    origin_x: i64,
    origin_y: i64,
}

fn scan_virtual_placements(snapshot: &Snapshot) -> HashMap<(u32, u32), VirtualBounds> {
    let mut out: HashMap<(u32, u32), VirtualBounds> = HashMap::new();
    for (y, row) in snapshot.rows.iter().enumerate() {
        let mut previous = None;
        let end = row.occupied().min(row.cells.len());
        for (x, cell) in row.cells[..end].iter().enumerate() {
            if cell.ch != PLACEHOLDER {
                previous = None;
                continue;
            }
            let underline_color = snapshot.extended(cell.extended).underline_color;
            let combining = cell.flags.contains(Flags::GRAPHEME).then(|| row.combining(x)).flatten();
            let Some(tile) = placeholder_cell(cell, underline_color, combining, previous) else {
                previous = None;
                continue;
            };
            previous = Some(tile);
            let Some(placement) = snapshot
                .scene3d_placements
                .iter()
                .find(|p| p.virtual_placement && p.asset_id == tile.image_id && p.placement_id == tile.placement_id)
                .or_else(|| {
                    (tile.placement_id == 0)
                        .then(|| {
                            snapshot
                                .scene3d_placements
                                .iter()
                                .find(|p| p.virtual_placement && p.asset_id == tile.image_id)
                        })
                        .flatten()
                })
            else {
                continue;
            };
            let key = (placement.asset_id, placement.placement_id);
            let origin_x = x as i64 - i64::from(tile.col);
            let origin_y = y as i64 - i64::from(tile.row);
            out.entry(key)
                .and_modify(|b| {
                    b.min_x = b.min_x.min(x);
                    b.min_y = b.min_y.min(y);
                    b.max_x = b.max_x.max(x);
                    b.max_y = b.max_y.max(y);
                })
                .or_insert(VirtualBounds { min_x: x, min_y: y, max_x: x, max_y: y, origin_x, origin_y });
        }
    }
    out
}

fn trim_viewport_targets(viewports: &mut HashMap<(u32, u32), ViewportEntry>) {
    let live: Vec<((u32, u32), u64)> =
        viewports.iter().filter(|(_, e)| e.depth_view.is_some()).map(|(&k, e)| (k, e.last_used_tick)).collect();
    if live.len() <= MAX_ACTIVE_VIEWPORTS {
        return;
    }
    let mut sorted = live;
    sorted.sort_by_key(|&(_, tick)| tick);
    let drop_count = sorted.len() - MAX_ACTIVE_VIEWPORTS;
    for (key, _) in sorted.into_iter().take(drop_count) {
        if let Some(entry) = viewports.get_mut(&key) {
            // Release MSAA & depth buffers and re-render lazily when scrolled back into view.
            entry.msaa_color_view = None;
            entry.depth_view = None;
        }
    }
}
