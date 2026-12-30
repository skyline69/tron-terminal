//! Strict, bounded binary glTF 2.0 (`.glb`) decoder and procedural demo generator.
//!
//! Designed for untrusted terminal payloads: every count, buffer offset, stride,
//! texture dimension, and node hierarchy depth is checked before allocation.

use std::io::Cursor;

use serde::Deserialize;

use crate::math::{
    MAT4_IDENTITY, Mat4, Quat, Vec3, mat4_from_trs, mat4_mul, mat4_transform_point, quat_slerp, vec3_cross, vec3_len,
    vec3_lerp, vec3_normalize, vec3_sub,
};

/// Security caps matching `docs/protocol-3d.md`.
pub const MAX_TRIANGLES: usize = 2_000_000;
pub const MAX_TEXTURE_DIM: u32 = 4_096;
pub const MAX_NODES: usize = 16_384;
pub const MAX_MESHES: usize = 4_096;
pub const MAX_MATERIALS: usize = 1_024;
const MAX_NODE_DEPTH: usize = 64;

const GLB_MAGIC: &[u8; 4] = b"glTF";
const CHUNK_JSON: u32 = 0x4E4F_534A;
const CHUNK_BIN: u32 = 0x004E_4942;

#[derive(Debug, thiserror::Error)]
pub enum DecodeError {
    #[error("GLB container truncated or invalid header")]
    InvalidHeader,
    #[error("unsupported GLB version {0} (expected 2)")]
    UnsupportedVersion(u32),
    #[error("missing JSON chunk in GLB")]
    MissingJson,
    #[error("invalid glTF JSON: {0}")]
    InvalidJson(#[from] serde_json::Error),
    #[error("asset exceeds security limit: {0}")]
    LimitExceeded(&'static str),
    #[error("invalid buffer or accessor bounds: {0}")]
    InvalidAccessor(&'static str),
    #[error("failed to decode embedded image: {0}")]
    ImageDecode(String),
}

/// GPU-ready vertex layout shared between decoder and renderer.
#[repr(C)]
#[derive(Copy, Clone, Debug, PartialEq)]
#[cfg_attr(feature = "render", derive(bytemuck::Pod, bytemuck::Zeroable))]
pub struct Vertex3d {
    pub position: [f32; 3],
    pub normal: [f32; 3],
    pub uv: [f32; 2],
    pub color: [f32; 4],
}

#[derive(Clone, Debug)]
pub struct DecodedPrimitive {
    pub vertices: Vec<Vertex3d>,
    pub indices: Vec<u32>,
    pub material: Option<usize>,
}

#[derive(Clone, Debug)]
pub struct DecodedMesh {
    pub primitives: Vec<DecodedPrimitive>,
}

#[derive(Clone, Debug)]
pub struct DecodedMaterial {
    pub base_color: [f32; 4],
    pub metallic: f32,
    pub roughness: f32,
    pub emissive: [f32; 3],
    pub base_color_texture: Option<usize>,
    pub double_sided: bool,
}

impl Default for DecodedMaterial {
    fn default() -> Self {
        Self {
            base_color: [0.82, 0.85, 0.90, 1.0],
            metallic: 0.15,
            roughness: 0.55,
            emissive: [0.0, 0.0, 0.0],
            base_color_texture: None,
            double_sided: false,
        }
    }
}

#[derive(Clone, Debug)]
pub struct DecodedTexture {
    pub width: u32,
    pub height: u32,
    /// Straight RGBA8 pixels.
    pub rgba: Vec<u8>,
}

/// GPU-ready point splat layout for `.ply` point clouds.
#[repr(C)]
#[derive(Copy, Clone, Debug, PartialEq)]
#[cfg_attr(feature = "render", derive(bytemuck::Pod, bytemuck::Zeroable))]
pub struct Point3d {
    pub position: [f32; 3],
    pub color: [f32; 4],
}

#[derive(Clone, Debug)]
pub struct DecodedPointCloud {
    pub name: String,
    pub points: Vec<Point3d>,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum AnimInterpolation {
    Step,
    Linear,
}

#[derive(Clone, Debug)]
pub enum AnimationValues {
    Translation(Vec<Vec3>),
    Rotation(Vec<Quat>),
    Scale(Vec<Vec3>),
}

#[derive(Clone, Debug)]
pub struct AnimationChannel {
    pub node: usize,
    pub interpolation: AnimInterpolation,
    pub times: Vec<f32>,
    pub values: AnimationValues,
}

#[derive(Clone, Debug)]
pub struct DecodedAnimation {
    pub name: Option<String>,
    pub duration: f32,
    pub channels: Vec<AnimationChannel>,
}

#[derive(Clone, Debug)]
pub struct DecodedNode {
    pub name: Option<String>,
    pub mesh: Option<usize>,
    pub children: Vec<usize>,
    pub translation: Vec3,
    pub rotation: Quat,
    pub scale: Vec3,
    pub local_transform: Mat4,
    pub world_transform: Mat4,
}

#[derive(Clone, Debug)]
pub struct DecodedScene {
    pub nodes: Vec<DecodedNode>,
    pub root_nodes: Vec<usize>,
    pub meshes: Vec<DecodedMesh>,
    pub point_clouds: Vec<DecodedPointCloud>,
    pub materials: Vec<DecodedMaterial>,
    pub textures: Vec<DecodedTexture>,
    pub animations: Vec<DecodedAnimation>,
    pub bounds_center: Vec3,
    pub bounds_radius: f32,
}

impl DecodedScene {
    /// Evaluates animation `clip_idx` at `time_secs` (wrapping cleanly by duration),
    /// returning per-node local transforms for all nodes.
    pub fn sample_animation_locals(&self, clip_idx: usize, time_secs: f32) -> Vec<Mat4> {
        let Some(anim) = self.animations.get(clip_idx) else {
            return self.nodes.iter().map(|n| n.local_transform).collect();
        };
        let t = if anim.duration > 1e-5 { time_secs.rem_euclid(anim.duration) } else { 0.0 };
        let mut trs: Vec<(Vec3, Quat, Vec3, bool)> =
            self.nodes.iter().map(|n| (n.translation, n.rotation, n.scale, false)).collect();
        for ch in &anim.channels {
            let Some(slot) = trs.get_mut(ch.node) else { continue };
            if ch.times.is_empty() {
                continue;
            }
            let (i0, i1, alpha) = find_keyframe(&ch.times, t, ch.interpolation);
            match &ch.values {
                AnimationValues::Translation(vals) => {
                    if let (Some(&a), Some(&b)) = (vals.get(i0), vals.get(i1)) {
                        slot.0 = vec3_lerp(a, b, alpha);
                        slot.3 = true;
                    }
                }
                AnimationValues::Rotation(vals) => {
                    if let (Some(&a), Some(&b)) = (vals.get(i0), vals.get(i1)) {
                        slot.1 = quat_slerp(a, b, alpha);
                        slot.3 = true;
                    }
                }
                AnimationValues::Scale(vals) => {
                    if let (Some(&a), Some(&b)) = (vals.get(i0), vals.get(i1)) {
                        slot.2 = vec3_lerp(a, b, alpha);
                        slot.3 = true;
                    }
                }
            }
        }
        self.nodes
            .iter()
            .zip(trs)
            .map(
                |(node, (tr, rot, sc, touched))| {
                    if touched { mat4_from_trs(tr, rot, sc) } else { node.local_transform }
                },
            )
            .collect()
    }
}

fn find_keyframe(times: &[f32], t: f32, interp: AnimInterpolation) -> (usize, usize, f32) {
    if times.len() <= 1 || t <= times[0] {
        return (0, 0, 0.0);
    }
    let last = times.len() - 1;
    if t >= times[last] {
        return (last, last, 0.0);
    }
    let next = times.partition_point(|&k| k <= t).clamp(1, last);
    let prev = next - 1;
    if interp == AnimInterpolation::Step {
        return (prev, prev, 0.0);
    }
    let span = (times[next] - times[prev]).max(1e-6);
    (prev, next, ((t - times[prev]) / span).clamp(0.0, 1.0))
}

/// Decodes a binary glTF 2.0 (`.glb`) buffer into GPU-ready meshes, materials,
/// textures, and scene hierarchy.
pub fn decode_glb(bytes: &[u8]) -> Result<DecodedScene, DecodeError> {
    if bytes.len() < 12 || &bytes[0..4] != GLB_MAGIC {
        return Err(DecodeError::InvalidHeader);
    }
    let version = read_u32_le(bytes, 4)?;
    if version != 2 {
        return Err(DecodeError::UnsupportedVersion(version));
    }
    let declared_len = read_u32_le(bytes, 8)? as usize;
    if declared_len < 12 || declared_len > bytes.len() {
        return Err(DecodeError::InvalidHeader);
    }

    let mut json_chunk: Option<&[u8]> = None;
    let mut bin_chunk: &[u8] = &[];
    let mut offset = 12usize;
    while offset + 8 <= declared_len {
        let chunk_len = read_u32_le(bytes, offset)? as usize;
        let chunk_type = read_u32_le(bytes, offset + 4)?;
        let start = offset + 8;
        let end = start.checked_add(chunk_len).ok_or(DecodeError::InvalidHeader)?;
        if end > declared_len {
            return Err(DecodeError::InvalidHeader);
        }
        match chunk_type {
            CHUNK_JSON if json_chunk.is_none() => json_chunk = Some(&bytes[start..end]),
            CHUNK_BIN if bin_chunk.is_empty() => bin_chunk = &bytes[start..end],
            _ => {}
        }
        offset = end;
    }

    let json_bytes = json_chunk.ok_or(DecodeError::MissingJson)?;
    let doc: GltfDoc = serde_json::from_slice(json_bytes)?;

    if doc.nodes.len() > MAX_NODES {
        return Err(DecodeError::LimitExceeded("too many nodes"));
    }
    if doc.meshes.len() > MAX_MESHES {
        return Err(DecodeError::LimitExceeded("too many meshes"));
    }
    if doc.materials.len() > MAX_MATERIALS {
        return Err(DecodeError::LimitExceeded("too many materials"));
    }

    let textures = decode_images(&doc, bin_chunk)?;
    let materials = doc
        .materials
        .iter()
        .map(|m| {
            let pbr = m.pbr_metallic_roughness.as_ref();
            let base_color_texture = pbr
                .and_then(|p| p.base_color_texture.as_ref())
                .and_then(|t| doc.textures.get(t.index))
                .and_then(|t| t.source)
                .filter(|&img_idx| img_idx < textures.len());
            DecodedMaterial {
                base_color: pbr.and_then(|p| p.base_color_factor).unwrap_or([1.0, 1.0, 1.0, 1.0]),
                metallic: pbr.and_then(|p| p.metallic_factor).unwrap_or(1.0).clamp(0.0, 1.0),
                roughness: pbr.and_then(|p| p.roughness_factor).unwrap_or(1.0).clamp(0.04, 1.0),
                emissive: m.emissive_factor.unwrap_or([0.0, 0.0, 0.0]),
                base_color_texture,
                double_sided: m.double_sided.unwrap_or(false),
            }
        })
        .collect::<Vec<_>>();

    let mut total_triangles = 0usize;
    let mut meshes = Vec::with_capacity(doc.meshes.len());
    for mesh in &doc.meshes {
        let mut primitives = Vec::with_capacity(mesh.primitives.len());
        for prim in &mesh.primitives {
            // Mode 4 = TRIANGLES (the default in glTF 2.0).
            if prim.mode.unwrap_or(4) != 4 {
                continue;
            }
            let Some(&pos_acc) = prim.attributes.get("POSITION") else {
                continue;
            };
            let positions = read_vec3_f32(&doc, bin_chunk, pos_acc)?;
            if positions.is_empty() {
                continue;
            }
            let normals = match prim.attributes.get("NORMAL") {
                Some(&idx) => Some(read_vec3_f32(&doc, bin_chunk, idx)?),
                None => None,
            };
            let uvs = match prim.attributes.get("TEXCOORD_0") {
                Some(&idx) => Some(read_vec2_f32(&doc, bin_chunk, idx)?),
                None => None,
            };
            let colors = match prim.attributes.get("COLOR_0") {
                Some(&idx) => Some(read_color_rgba(&doc, bin_chunk, idx)?),
                None => None,
            };

            let indices = match prim.indices {
                Some(idx) => read_indices(&doc, bin_chunk, idx, positions.len())?,
                None => (0..positions.len() as u32).collect(),
            };
            let tri_count = indices.len() / 3;
            total_triangles = total_triangles.saturating_add(tri_count);
            if total_triangles > MAX_TRIANGLES {
                return Err(DecodeError::LimitExceeded("triangle count exceeds 2M limit"));
            }

            let mut vertices = Vec::with_capacity(positions.len());
            for (i, &position) in positions.iter().enumerate() {
                vertices.push(Vertex3d {
                    position,
                    normal: normals.as_ref().and_then(|n| n.get(i).copied()).unwrap_or([0.0, 0.0, 0.0]),
                    uv: uvs.as_ref().and_then(|u| u.get(i).copied()).unwrap_or([0.0, 0.0]),
                    color: colors.as_ref().and_then(|c| c.get(i).copied()).unwrap_or([1.0, 1.0, 1.0, 1.0]),
                });
            }
            if normals.is_none() {
                compute_vertex_normals(&mut vertices, &indices);
            }
            let material = prim.material.filter(|&idx| idx < materials.len());
            primitives.push(DecodedPrimitive { vertices, indices, material });
        }
        meshes.push(DecodedMesh { primitives });
    }

    let mut nodes: Vec<DecodedNode> = doc
        .nodes
        .iter()
        .map(|n| {
            let translation = n.translation.unwrap_or([0.0, 0.0, 0.0]);
            let rotation = n.rotation.unwrap_or([0.0, 0.0, 0.0, 1.0]);
            let scale = n.scale.unwrap_or([1.0, 1.0, 1.0]);
            let local_transform = if let Some(m) = n.matrix {
                [
                    [m[0], m[1], m[2], m[3]],
                    [m[4], m[5], m[6], m[7]],
                    [m[8], m[9], m[10], m[11]],
                    [m[12], m[13], m[14], m[15]],
                ]
            } else {
                mat4_from_trs(translation, rotation, scale)
            };
            DecodedNode {
                name: n.name.clone(),
                mesh: n.mesh.filter(|&idx| idx < meshes.len()),
                children: n.children.iter().copied().filter(|&c| c < doc.nodes.len()).collect(),
                translation,
                rotation,
                scale,
                local_transform,
                world_transform: MAT4_IDENTITY,
            }
        })
        .collect();

    let root_nodes: Vec<usize> = if let Some(scene) = doc.scenes.get(doc.scene.unwrap_or(0)) {
        scene.nodes.iter().copied().filter(|&n| n < nodes.len()).collect()
    } else if !nodes.is_empty() {
        let mut has_parent = vec![false; nodes.len()];
        for node in &nodes {
            for &child in &node.children {
                has_parent[child] = true;
            }
        }
        (0..nodes.len()).filter(|&i| !has_parent[i]).collect()
    } else {
        // Asset has meshes without scene/node graph: create synthetic root nodes per mesh.
        for mesh_idx in 0..meshes.len() {
            nodes.push(DecodedNode {
                name: None,
                mesh: Some(mesh_idx),
                children: Vec::new(),
                translation: [0.0, 0.0, 0.0],
                rotation: [0.0, 0.0, 0.0, 1.0],
                scale: [1.0, 1.0, 1.0],
                local_transform: MAT4_IDENTITY,
                world_transform: MAT4_IDENTITY,
            });
        }
        (0..nodes.len()).collect()
    };

    for &root in &root_nodes {
        propagate_transforms(&mut nodes, root, MAT4_IDENTITY, 0);
    }

    let animations = decode_animations(&doc, bin_chunk, nodes.len())?;
    let (bounds_center, bounds_radius) = compute_scene_bounds(&nodes, &meshes);

    Ok(DecodedScene {
        nodes,
        root_nodes,
        meshes,
        point_clouds: Vec::new(),
        materials,
        textures,
        animations,
        bounds_center,
        bounds_radius,
    })
}

fn propagate_transforms(nodes: &mut [DecodedNode], index: usize, parent_world: Mat4, depth: usize) {
    if depth >= MAX_NODE_DEPTH || index >= nodes.len() {
        return;
    }
    let world = mat4_mul(parent_world, nodes[index].local_transform);
    nodes[index].world_transform = world;
    let children = nodes[index].children.clone();
    for child in children {
        propagate_transforms(nodes, child, world, depth + 1);
    }
}

fn compute_scene_bounds(nodes: &[DecodedNode], meshes: &[DecodedMesh]) -> (Vec3, f32) {
    let mut min = [f32::INFINITY; 3];
    let mut max = [f32::NEG_INFINITY; 3];
    let mut any = false;
    for node in nodes {
        let Some(mesh_idx) = node.mesh else { continue };
        let Some(mesh) = meshes.get(mesh_idx) else { continue };
        for prim in &mesh.primitives {
            for v in &prim.vertices {
                let p = mat4_transform_point(node.world_transform, v.position);
                if p.iter().all(|c| c.is_finite()) {
                    any = true;
                    for axis in 0..3 {
                        min[axis] = min[axis].min(p[axis]);
                        max[axis] = max[axis].max(p[axis]);
                    }
                }
            }
        }
    }
    if !any {
        return ([0.0, 0.0, 0.0], 1.0);
    }
    let center = [(min[0] + max[0]) * 0.5, (min[1] + max[1]) * 0.5, (min[2] + max[2]) * 0.5];
    let half = [(max[0] - min[0]) * 0.5, (max[1] - min[1]) * 0.5, (max[2] - min[2]) * 0.5];
    let radius = vec3_len(half).max(0.05);
    (center, radius)
}

fn compute_vertex_normals(vertices: &mut [Vertex3d], indices: &[u32]) {
    for tri in indices.as_chunks::<3>().0 {
        let (i0, i1, i2) = (tri[0] as usize, tri[1] as usize, tri[2] as usize);
        if i0 >= vertices.len() || i1 >= vertices.len() || i2 >= vertices.len() {
            continue;
        }
        let e1 = vec3_sub(vertices[i1].position, vertices[i0].position);
        let e2 = vec3_sub(vertices[i2].position, vertices[i0].position);
        let n = vec3_cross(e1, e2);
        for &idx in &[i0, i1, i2] {
            vertices[idx].normal[0] += n[0];
            vertices[idx].normal[1] += n[1];
            vertices[idx].normal[2] += n[2];
        }
    }
    for v in vertices {
        v.normal = vec3_normalize(v.normal);
    }
}

fn decode_images(doc: &GltfDoc, bin: &[u8]) -> Result<Vec<DecodedTexture>, DecodeError> {
    let mut out = Vec::with_capacity(doc.images.len());
    for img in &doc.images {
        let Some(bv_idx) = img.buffer_view else {
            out.push(DecodedTexture { width: 1, height: 1, rgba: vec![255, 255, 255, 255] });
            continue;
        };
        let slice = buffer_view_slice(doc, bin, bv_idx)?;
        let mime = img.mime_type.as_deref().unwrap_or("");
        let decoded = if mime == "image/png" || slice.starts_with(&[0x89, b'P', b'N', b'G']) {
            decode_png_rgba(slice)?
        } else if mime == "image/jpeg" || slice.starts_with(&[0xFF, 0xD8]) {
            decode_jpeg_rgba(slice)?
        } else {
            DecodedTexture { width: 1, height: 1, rgba: vec![255, 255, 255, 255] }
        };
        out.push(decoded);
    }
    Ok(out)
}

fn decode_png_rgba(data: &[u8]) -> Result<DecodedTexture, DecodeError> {
    let mut decoder = png::Decoder::new(Cursor::new(data));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info().map_err(|e| DecodeError::ImageDecode(e.to_string()))?;
    let info = reader.info();
    if info.width > MAX_TEXTURE_DIM || info.height > MAX_TEXTURE_DIM {
        return Err(DecodeError::LimitExceeded("texture exceeds 4096x4096"));
    }
    let buf_size = reader.output_buffer_size().ok_or(DecodeError::LimitExceeded("png buffer overflow"))?;
    let mut buf = vec![0u8; buf_size];
    let frame = reader.next_frame(&mut buf).map_err(|e| DecodeError::ImageDecode(e.to_string()))?;
    buf.truncate(frame.line_size * frame.height as usize);
    let rgba = match frame.color_type {
        png::ColorType::Rgba => buf,
        png::ColorType::Rgb => {
            let mut out = Vec::with_capacity((frame.width * frame.height * 4) as usize);
            for p in buf.as_chunks::<3>().0 {
                out.extend_from_slice(&[p[0], p[1], p[2], 255]);
            }
            out
        }
        png::ColorType::GrayscaleAlpha => {
            let mut out = Vec::with_capacity((frame.width * frame.height * 4) as usize);
            for p in buf.as_chunks::<2>().0 {
                out.extend_from_slice(&[p[0], p[0], p[0], p[1]]);
            }
            out
        }
        png::ColorType::Grayscale => {
            let mut out = Vec::with_capacity((frame.width * frame.height * 4) as usize);
            for &g in &buf {
                out.extend_from_slice(&[g, g, g, 255]);
            }
            out
        }
        png::ColorType::Indexed => return Err(DecodeError::ImageDecode("unexpanded indexed PNG".into())),
    };
    Ok(DecodedTexture { width: frame.width, height: frame.height, rgba })
}

fn decode_jpeg_rgba(data: &[u8]) -> Result<DecodedTexture, DecodeError> {
    let mut decoder = zune_jpeg::JpegDecoder::new(Cursor::new(data));
    decoder.decode_headers().map_err(|e| DecodeError::ImageDecode(format!("{e:?}")))?;
    let (w, h) = decoder.dimensions().ok_or_else(|| DecodeError::ImageDecode("missing JPEG dimensions".into()))?;
    if w as u32 > MAX_TEXTURE_DIM || h as u32 > MAX_TEXTURE_DIM {
        return Err(DecodeError::LimitExceeded("JPEG texture exceeds 4096x4096"));
    }
    let rgb = decoder.decode().map_err(|e| DecodeError::ImageDecode(format!("{e:?}")))?;
    let mut rgba = Vec::with_capacity(w * h * 4);
    for p in rgb.as_chunks::<3>().0 {
        rgba.extend_from_slice(&[p[0], p[1], p[2], 255]);
    }
    Ok(DecodedTexture { width: w as u32, height: h as u32, rgba })
}

fn buffer_view_slice<'a>(doc: &GltfDoc, bin: &'a [u8], bv_idx: usize) -> Result<&'a [u8], DecodeError> {
    let bv = doc.buffer_views.get(bv_idx).ok_or(DecodeError::InvalidAccessor("bufferView out of range"))?;
    let start = bv.byte_offset.unwrap_or(0);
    let end = start.checked_add(bv.byte_length).ok_or(DecodeError::InvalidAccessor("bufferView overflow"))?;
    bin.get(start..end).ok_or(DecodeError::InvalidAccessor("bufferView exceeds BIN chunk"))
}

fn accessor_slice<'a>(
    doc: &GltfDoc,
    bin: &'a [u8],
    acc_idx: usize,
    elem_size: usize,
) -> Result<(&'a [u8], usize, usize), DecodeError> {
    let acc = doc.accessors.get(acc_idx).ok_or(DecodeError::InvalidAccessor("accessor out of range"))?;
    let bv_idx = acc.buffer_view.ok_or(DecodeError::InvalidAccessor("sparse/empty accessor unsupported"))?;
    let bv = doc.buffer_views.get(bv_idx).ok_or(DecodeError::InvalidAccessor("bufferView out of range"))?;
    let view = buffer_view_slice(doc, bin, bv_idx)?;
    let offset = acc.byte_offset.unwrap_or(0);
    let stride = bv.byte_stride.unwrap_or(elem_size);
    if stride < elem_size {
        return Err(DecodeError::InvalidAccessor("byteStride smaller than element"));
    }
    if acc.count > 0 {
        let last_end = offset
            .checked_add((acc.count - 1).checked_mul(stride).ok_or(DecodeError::InvalidAccessor("stride overflow"))?)
            .and_then(|o| o.checked_add(elem_size))
            .ok_or(DecodeError::InvalidAccessor("accessor bounds overflow"))?;
        if last_end > view.len() {
            return Err(DecodeError::InvalidAccessor("accessor exceeds bufferView"));
        }
    }
    Ok((&view[offset..], acc.count, stride))
}

fn read_vec3_f32(doc: &GltfDoc, bin: &[u8], acc_idx: usize) -> Result<Vec<[f32; 3]>, DecodeError> {
    let acc = doc.accessors.get(acc_idx).ok_or(DecodeError::InvalidAccessor("accessor out of range"))?;
    if acc.component_type != 5126 || acc.kind != "VEC3" {
        return Err(DecodeError::InvalidAccessor("expected VEC3 f32 accessor"));
    }
    let (data, count, stride) = accessor_slice(doc, bin, acc_idx, 12)?;
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let b = &data[i * stride..i * stride + 12];
        out.push([
            f32::from_le_bytes([b[0], b[1], b[2], b[3]]),
            f32::from_le_bytes([b[4], b[5], b[6], b[7]]),
            f32::from_le_bytes([b[8], b[9], b[10], b[11]]),
        ]);
    }
    Ok(out)
}

fn read_vec2_f32(doc: &GltfDoc, bin: &[u8], acc_idx: usize) -> Result<Vec<[f32; 2]>, DecodeError> {
    let acc = doc.accessors.get(acc_idx).ok_or(DecodeError::InvalidAccessor("accessor out of range"))?;
    if acc.component_type != 5126 || acc.kind != "VEC2" {
        return Err(DecodeError::InvalidAccessor("expected VEC2 f32 accessor"));
    }
    let (data, count, stride) = accessor_slice(doc, bin, acc_idx, 8)?;
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let b = &data[i * stride..i * stride + 8];
        out.push([f32::from_le_bytes([b[0], b[1], b[2], b[3]]), f32::from_le_bytes([b[4], b[5], b[6], b[7]])]);
    }
    Ok(out)
}

fn read_color_rgba(doc: &GltfDoc, bin: &[u8], acc_idx: usize) -> Result<Vec<[f32; 4]>, DecodeError> {
    let acc = doc.accessors.get(acc_idx).ok_or(DecodeError::InvalidAccessor("accessor out of range"))?;
    let comps = match acc.kind.as_str() {
        "VEC3" => 3usize,
        "VEC4" => 4usize,
        _ => return Err(DecodeError::InvalidAccessor("COLOR_0 must be VEC3 or VEC4")),
    };
    let comp_bytes = match acc.component_type {
        5121 => 1usize, // UNSIGNED_BYTE
        5123 => 2usize, // UNSIGNED_SHORT
        5126 => 4usize, // FLOAT
        _ => return Err(DecodeError::InvalidAccessor("unsupported COLOR_0 componentType")),
    };
    let (data, count, stride) = accessor_slice(doc, bin, acc_idx, comps * comp_bytes)?;
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let b = &data[i * stride..];
        let mut c = [1.0f32; 4];
        for (k, slot) in c.iter_mut().take(comps).enumerate() {
            *slot = match acc.component_type {
                5121 => f32::from(b[k]) / 255.0,
                5123 => f32::from(u16::from_le_bytes([b[k * 2], b[k * 2 + 1]])) / 65535.0,
                5126 => f32::from_le_bytes([b[k * 4], b[k * 4 + 1], b[k * 4 + 2], b[k * 4 + 3]]),
                _ => 1.0,
            };
        }
        out.push(c);
    }
    Ok(out)
}

fn read_indices(doc: &GltfDoc, bin: &[u8], acc_idx: usize, vertex_count: usize) -> Result<Vec<u32>, DecodeError> {
    let acc = doc.accessors.get(acc_idx).ok_or(DecodeError::InvalidAccessor("index accessor out of range"))?;
    if acc.kind != "SCALAR" {
        return Err(DecodeError::InvalidAccessor("indices must be SCALAR"));
    }
    let elem = match acc.component_type {
        5121 => 1usize,
        5123 => 2usize,
        5125 => 4usize,
        _ => return Err(DecodeError::InvalidAccessor("unsupported index componentType")),
    };
    let (data, count, stride) = accessor_slice(doc, bin, acc_idx, elem)?;
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let b = &data[i * stride..];
        let idx = match acc.component_type {
            5121 => u32::from(b[0]),
            5123 => u32::from(u16::from_le_bytes([b[0], b[1]])),
            5125 => u32::from_le_bytes([b[0], b[1], b[2], b[3]]),
            _ => 0,
        };
        if idx as usize >= vertex_count {
            return Err(DecodeError::InvalidAccessor("vertex index out of bounds"));
        }
        out.push(idx);
    }
    Ok(out)
}

fn read_scalar_f32(doc: &GltfDoc, bin: &[u8], acc_idx: usize) -> Result<Vec<f32>, DecodeError> {
    let acc = doc.accessors.get(acc_idx).ok_or(DecodeError::InvalidAccessor("accessor out of range"))?;
    if acc.component_type != 5126 || acc.kind != "SCALAR" {
        return Err(DecodeError::InvalidAccessor("expected SCALAR f32 accessor"));
    }
    let (data, count, stride) = accessor_slice(doc, bin, acc_idx, 4)?;
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let b = &data[i * stride..i * stride + 4];
        out.push(f32::from_le_bytes([b[0], b[1], b[2], b[3]]));
    }
    Ok(out)
}

fn read_vec4_f32(doc: &GltfDoc, bin: &[u8], acc_idx: usize) -> Result<Vec<[f32; 4]>, DecodeError> {
    let acc = doc.accessors.get(acc_idx).ok_or(DecodeError::InvalidAccessor("accessor out of range"))?;
    if acc.component_type != 5126 || acc.kind != "VEC4" {
        return Err(DecodeError::InvalidAccessor("expected VEC4 f32 accessor"));
    }
    let (data, count, stride) = accessor_slice(doc, bin, acc_idx, 16)?;
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let b = &data[i * stride..i * stride + 16];
        out.push([
            f32::from_le_bytes([b[0], b[1], b[2], b[3]]),
            f32::from_le_bytes([b[4], b[5], b[6], b[7]]),
            f32::from_le_bytes([b[8], b[9], b[10], b[11]]),
            f32::from_le_bytes([b[12], b[13], b[14], b[15]]),
        ]);
    }
    Ok(out)
}

fn decode_animations(doc: &GltfDoc, bin: &[u8], node_count: usize) -> Result<Vec<DecodedAnimation>, DecodeError> {
    let mut animations = Vec::with_capacity(doc.animations.len());
    for anim in &doc.animations {
        let mut channels = Vec::new();
        let mut duration = 0.0f32;
        for ch in &anim.channels {
            let Some(node) = ch.target.node.filter(|&n| n < node_count) else { continue };
            let Some(sampler) = anim.samplers.get(ch.sampler) else { continue };
            let times = read_scalar_f32(doc, bin, sampler.input)?;
            if let Some(&last) = times.last()
                && last.is_finite()
            {
                duration = duration.max(last);
            }
            let interpolation = match sampler.interpolation.as_deref() {
                Some("STEP") => AnimInterpolation::Step,
                _ => AnimInterpolation::Linear,
            };
            let is_cubic = sampler.interpolation.as_deref() == Some("CUBICSPLINE");
            let values = match ch.target.path.as_str() {
                "translation" => {
                    let raw = read_vec3_f32(doc, bin, sampler.output)?;
                    let vals = if is_cubic { raw.chunks(3).filter_map(|c| c.get(1).copied()).collect() } else { raw };
                    AnimationValues::Translation(vals)
                }
                "rotation" => {
                    let raw = read_vec4_f32(doc, bin, sampler.output)?;
                    let vals = if is_cubic { raw.chunks(3).filter_map(|c| c.get(1).copied()).collect() } else { raw };
                    AnimationValues::Rotation(vals)
                }
                "scale" => {
                    let raw = read_vec3_f32(doc, bin, sampler.output)?;
                    let vals = if is_cubic { raw.chunks(3).filter_map(|c| c.get(1).copied()).collect() } else { raw };
                    AnimationValues::Scale(vals)
                }
                _ => continue,
            };
            channels.push(AnimationChannel { node, interpolation, times, values });
        }
        animations.push(DecodedAnimation { name: anim.name.clone(), duration, channels });
    }
    Ok(animations)
}

fn read_u32_le(bytes: &[u8], offset: usize) -> Result<u32, DecodeError> {
    let slice = bytes.get(offset..offset + 4).ok_or(DecodeError::InvalidHeader)?;
    Ok(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

#[derive(Deserialize)]
struct GltfDoc {
    #[serde(default)]
    scene: Option<usize>,
    #[serde(default)]
    scenes: Vec<GltfScene>,
    #[serde(default)]
    nodes: Vec<GltfNode>,
    #[serde(default)]
    meshes: Vec<GltfMesh>,
    #[serde(default)]
    materials: Vec<GltfMaterial>,
    #[serde(default)]
    textures: Vec<GltfTexture>,
    #[serde(default)]
    images: Vec<GltfImage>,
    #[serde(default)]
    accessors: Vec<GltfAccessor>,
    #[serde(default, rename = "bufferViews")]
    buffer_views: Vec<GltfBufferView>,
    #[serde(default)]
    animations: Vec<GltfAnimation>,
}

#[derive(Deserialize)]
struct GltfAnimation {
    name: Option<String>,
    #[serde(default)]
    channels: Vec<GltfAnimationChannel>,
    #[serde(default)]
    samplers: Vec<GltfAnimationSampler>,
}

#[derive(Deserialize)]
struct GltfAnimationChannel {
    sampler: usize,
    target: GltfAnimationTarget,
}

#[derive(Deserialize)]
struct GltfAnimationTarget {
    node: Option<usize>,
    path: String,
}

#[derive(Deserialize)]
struct GltfAnimationSampler {
    input: usize,
    output: usize,
    interpolation: Option<String>,
}

#[derive(Deserialize)]
struct GltfScene {
    #[serde(default)]
    nodes: Vec<usize>,
}

#[derive(Deserialize)]
struct GltfNode {
    name: Option<String>,
    mesh: Option<usize>,
    #[serde(default)]
    children: Vec<usize>,
    matrix: Option<[f32; 16]>,
    translation: Option<[f32; 3]>,
    rotation: Option<[f32; 4]>,
    scale: Option<[f32; 3]>,
}

#[derive(Deserialize)]
struct GltfMesh {
    #[serde(default)]
    primitives: Vec<GltfPrimitive>,
}

#[derive(Deserialize)]
struct GltfPrimitive {
    attributes: std::collections::HashMap<String, usize>,
    indices: Option<usize>,
    material: Option<usize>,
    mode: Option<u32>,
}

#[derive(Deserialize)]
struct GltfMaterial {
    #[serde(rename = "pbrMetallicRoughness")]
    pbr_metallic_roughness: Option<GltfPbr>,
    #[serde(rename = "emissiveFactor")]
    emissive_factor: Option<[f32; 3]>,
    #[serde(rename = "doubleSided")]
    double_sided: Option<bool>,
}

#[derive(Deserialize)]
struct GltfPbr {
    #[serde(rename = "baseColorFactor")]
    base_color_factor: Option<[f32; 4]>,
    #[serde(rename = "metallicFactor")]
    metallic_factor: Option<f32>,
    #[serde(rename = "roughnessFactor")]
    roughness_factor: Option<f32>,
    #[serde(rename = "baseColorTexture")]
    base_color_texture: Option<GltfTextureInfo>,
}

#[derive(Deserialize)]
struct GltfTextureInfo {
    index: usize,
}

#[derive(Deserialize)]
struct GltfTexture {
    source: Option<usize>,
}

#[derive(Deserialize)]
struct GltfImage {
    #[serde(rename = "bufferView")]
    buffer_view: Option<usize>,
    #[serde(rename = "mimeType")]
    mime_type: Option<String>,
}

#[derive(Deserialize)]
struct GltfAccessor {
    #[serde(rename = "bufferView")]
    buffer_view: Option<usize>,
    #[serde(rename = "byteOffset")]
    byte_offset: Option<usize>,
    #[serde(rename = "componentType")]
    component_type: u32,
    count: usize,
    #[serde(rename = "type")]
    kind: String,
}

#[derive(Deserialize)]
struct GltfBufferView {
    #[serde(rename = "byteOffset")]
    byte_offset: Option<usize>,
    #[serde(rename = "byteLength")]
    byte_length: usize,
    #[serde(rename = "byteStride")]
    byte_stride: Option<usize>,
}

/// Generates a smooth-shaded, neon-gradient parametric (2, 3) torus knot `.glb`
/// for instant testing (`t3d demo`) and GPU integration tests.
pub fn build_demo_glb() -> Vec<u8> {
    const SEGMENTS: usize = 128;
    const SIDES: usize = 24;
    const TUBE_RADIUS: f32 = 0.28;

    let knot_pos = |t: f32| -> Vec3 {
        let p = 2.0 * t;
        let q = 3.0 * t;
        let r = 1.0 + 0.38 * q.cos();
        [r * p.cos(), r * p.sin(), 0.42 * q.sin()]
    };

    let mut positions: Vec<[f32; 3]> = Vec::with_capacity(SEGMENTS * SIDES);
    let mut normals: Vec<[f32; 3]> = Vec::with_capacity(SEGMENTS * SIDES);
    let mut colors: Vec<[f32; 4]> = Vec::with_capacity(SEGMENTS * SIDES);

    for i in 0..SEGMENTS {
        let u = i as f32 / SEGMENTS as f32;
        let t = u * std::f32::consts::TAU;
        let center = knot_pos(t);
        let next = knot_pos(t + 0.002);
        let prev = knot_pos(t - 0.002);
        let tangent = vec3_normalize(vec3_sub(next, prev));
        let normal_ref = vec3_normalize(center);
        let binormal = vec3_normalize(vec3_cross(tangent, normal_ref));
        let frame_n = vec3_cross(binormal, tangent);

        // Tron cyan -> magenta -> electric blue gradient around the knot.
        let wave = (t * 2.0).sin() * 0.5 + 0.5;
        let color = [0.18 + 0.78 * wave, 0.85 - 0.52 * wave, 1.0 - 0.12 * wave, 1.0];

        for j in 0..SIDES {
            let v = (j as f32 / SIDES as f32) * std::f32::consts::TAU;
            let (cv, sv) = (v.cos(), v.sin());
            let dir = [
                frame_n[0] * cv + binormal[0] * sv,
                frame_n[1] * cv + binormal[1] * sv,
                frame_n[2] * cv + binormal[2] * sv,
            ];
            let n = vec3_normalize(dir);
            positions.push([
                center[0] + n[0] * TUBE_RADIUS,
                center[1] + n[1] * TUBE_RADIUS,
                center[2] + n[2] * TUBE_RADIUS,
            ]);
            normals.push(n);
            colors.push(color);
        }
    }

    let mut indices: Vec<u32> = Vec::with_capacity(SEGMENTS * SIDES * 6);
    for i in 0..SEGMENTS {
        let ni = (i + 1) % SEGMENTS;
        for j in 0..SIDES {
            let nj = (j + 1) % SIDES;
            let a = (i * SIDES + j) as u32;
            let b = (ni * SIDES + j) as u32;
            let c = (ni * SIDES + nj) as u32;
            let d = (i * SIDES + nj) as u32;
            indices.extend_from_slice(&[a, b, c, a, c, d]);
        }
    }

    pack_single_mesh_glb("TronTorusKnot", &positions, &normals, &colors, &indices)
}

fn pack_single_mesh_glb(
    name: &str,
    positions: &[[f32; 3]],
    normals: &[[f32; 3]],
    colors: &[[f32; 4]],
    indices: &[u32],
) -> Vec<u8> {
    let mut min = [f32::INFINITY; 3];
    let mut max = [f32::NEG_INFINITY; 3];
    for p in positions {
        for k in 0..3 {
            min[k] = min[k].min(p[k]);
            max[k] = max[k].max(p[k]);
        }
    }

    let mut bin = Vec::new();
    let pos_off = bin.len();
    for p in positions {
        for c in p {
            bin.extend_from_slice(&c.to_le_bytes());
        }
    }
    let pos_len = bin.len() - pos_off;

    let norm_off = bin.len();
    for n in normals {
        for c in n {
            bin.extend_from_slice(&c.to_le_bytes());
        }
    }
    let norm_len = bin.len() - norm_off;

    let col_off = bin.len();
    for c in colors {
        for ch in c {
            bin.extend_from_slice(&ch.to_le_bytes());
        }
    }
    let col_len = bin.len() - col_off;

    let idx_off = bin.len();
    for &i in indices {
        bin.extend_from_slice(&i.to_le_bytes());
    }
    let idx_len = bin.len() - idx_off;
    while !bin.len().is_multiple_of(4) {
        bin.push(0);
    }

    let json = serde_json::json!({
        "asset": { "version": "2.0", "generator": "tron-3d" },
        "scene": 0,
        "scenes": [{ "nodes": [0] }],
        "nodes": [{ "name": name, "mesh": 0 }],
        "materials": [{
            "name": "TronDemo",
            "pbrMetallicRoughness": {
                "baseColorFactor": [1.0, 1.0, 1.0, 1.0],
                "metallicFactor": 0.35,
                "roughnessFactor": 0.28
            }
        }],
        "meshes": [{
            "name": name,
            "primitives": [{
                "attributes": { "POSITION": 0, "NORMAL": 1, "COLOR_0": 2 },
                "indices": 3,
                "material": 0
            }]
        }],
        "buffers": [{ "byteLength": bin.len() }],
        "bufferViews": [
            { "buffer": 0, "byteOffset": pos_off, "byteLength": pos_len, "target": 34962 },
            { "buffer": 0, "byteOffset": norm_off, "byteLength": norm_len, "target": 34962 },
            { "buffer": 0, "byteOffset": col_off, "byteLength": col_len, "target": 34962 },
            { "buffer": 0, "byteOffset": idx_off, "byteLength": idx_len, "target": 34963 }
        ],
        "accessors": [
            { "bufferView": 0, "componentType": 5126, "count": positions.len(), "type": "VEC3", "min": min, "max": max },
            { "bufferView": 1, "componentType": 5126, "count": normals.len(), "type": "VEC3" },
            { "bufferView": 2, "componentType": 5126, "count": colors.len(), "type": "VEC4" },
            { "bufferView": 3, "componentType": 5125, "count": indices.len(), "type": "SCALAR" }
        ]
    });

    let mut json_bytes = serde_json::to_vec(&json).unwrap_or_default();
    while !json_bytes.len().is_multiple_of(4) {
        json_bytes.push(b' ');
    }

    let total_len = (12 + 8 + json_bytes.len() + 8 + bin.len()) as u32;
    let mut glb = Vec::with_capacity(total_len as usize);
    glb.extend_from_slice(GLB_MAGIC);
    glb.extend_from_slice(&2u32.to_le_bytes());
    glb.extend_from_slice(&total_len.to_le_bytes());
    glb.extend_from_slice(&(json_bytes.len() as u32).to_le_bytes());
    glb.extend_from_slice(&CHUNK_JSON.to_le_bytes());
    glb.extend_from_slice(&json_bytes);
    glb.extend_from_slice(&(bin.len() as u32).to_le_bytes());
    glb.extend_from_slice(&CHUNK_BIN.to_le_bytes());
    glb.extend_from_slice(&bin);
    glb
}

/// Generates a multi-node 3D scene (`TorusKnot`, `OrbitRing`, `Beacon_A`, `Beacon_B`)
/// for testing 3D raycast picking and the `ratatui` hybrid 3D inspector.
pub fn build_inspector_demo_glb() -> Vec<u8> {
    let knot = build_torus_knot_mesh();
    let ring = build_ring_mesh(1.95, 0.06, 72, 12, [0.25, 0.92, 1.0, 1.0]);
    let beacon_a = build_octahedron_mesh(0.26, [1.0, 0.35, 0.78, 1.0]);
    let beacon_b = build_octahedron_mesh(0.26, [1.0, 0.82, 0.25, 1.0]);

    let meshes = [
        ("TorusKnot", knot, [0.0, 0.0, 0.0], [1.0, 1.0, 1.0, 1.0], 0.35, 0.26),
        ("OrbitRing", ring, [0.0, 0.0, 0.0], [1.0, 1.0, 1.0, 1.0], 0.65, 0.22),
        ("Beacon_A", beacon_a, [1.95, 0.22, 0.0], [1.0, 1.0, 1.0, 1.0], 0.45, 0.20),
        ("Beacon_B", beacon_b, [-1.95, -0.22, 0.0], [1.0, 1.0, 1.0, 1.0], 0.45, 0.20),
    ];

    let mut bin = Vec::new();
    let mut buffer_views = Vec::new();
    let mut accessors = Vec::new();
    let mut gltf_meshes = Vec::new();
    let mut gltf_materials = Vec::new();
    let mut gltf_nodes = Vec::new();

    for (idx, (name, (positions, normals, colors, indices), translation, base_color, metallic, roughness)) in
        meshes.into_iter().enumerate()
    {
        let mut min = [f32::INFINITY; 3];
        let mut max = [f32::NEG_INFINITY; 3];
        for p in &positions {
            for k in 0..3 {
                min[k] = min[k].min(p[k]);
                max[k] = max[k].max(p[k]);
            }
        }
        let pos_off = bin.len();
        for p in &positions {
            for c in p {
                bin.extend_from_slice(&c.to_le_bytes());
            }
        }
        let pos_len = bin.len() - pos_off;

        let norm_off = bin.len();
        for n in &normals {
            for c in n {
                bin.extend_from_slice(&c.to_le_bytes());
            }
        }
        let norm_len = bin.len() - norm_off;

        let col_off = bin.len();
        for c in &colors {
            for ch in c {
                bin.extend_from_slice(&ch.to_le_bytes());
            }
        }
        let col_len = bin.len() - col_off;

        let idx_off = bin.len();
        for &i in &indices {
            bin.extend_from_slice(&i.to_le_bytes());
        }
        let idx_len = bin.len() - idx_off;

        let bv_base = buffer_views.len();
        buffer_views
            .push(serde_json::json!({ "buffer": 0, "byteOffset": pos_off, "byteLength": pos_len, "target": 34962 }));
        buffer_views
            .push(serde_json::json!({ "buffer": 0, "byteOffset": norm_off, "byteLength": norm_len, "target": 34962 }));
        buffer_views
            .push(serde_json::json!({ "buffer": 0, "byteOffset": col_off, "byteLength": col_len, "target": 34962 }));
        buffer_views
            .push(serde_json::json!({ "buffer": 0, "byteOffset": idx_off, "byteLength": idx_len, "target": 34963 }));

        let acc_base = accessors.len();
        accessors.push(serde_json::json!({ "bufferView": bv_base, "componentType": 5126, "count": positions.len(), "type": "VEC3", "min": min, "max": max }));
        accessors.push(serde_json::json!({ "bufferView": bv_base + 1, "componentType": 5126, "count": normals.len(), "type": "VEC3" }));
        accessors.push(serde_json::json!({ "bufferView": bv_base + 2, "componentType": 5126, "count": colors.len(), "type": "VEC4" }));
        accessors.push(serde_json::json!({ "bufferView": bv_base + 3, "componentType": 5125, "count": indices.len(), "type": "SCALAR" }));

        gltf_materials.push(serde_json::json!({
            "name": name,
            "pbrMetallicRoughness": {
                "baseColorFactor": base_color,
                "metallicFactor": metallic,
                "roughnessFactor": roughness
            }
        }));
        gltf_meshes.push(serde_json::json!({
            "name": name,
            "primitives": [{
                "attributes": { "POSITION": acc_base, "NORMAL": acc_base + 1, "COLOR_0": acc_base + 2 },
                "indices": acc_base + 3,
                "material": idx
            }]
        }));
        gltf_nodes.push(serde_json::json!({
            "name": name,
            "mesh": idx,
            "translation": translation
        }));
    }

    // Add a looping 6-second glTF keyframe animation clip (`Orbit`) rotating
    // `TorusKnot` & `OrbitRing` and bobbing `Beacon_A` / `Beacon_B`.
    let times: [f32; 5] = [0.0, 1.5, 3.0, 4.5, 6.0];
    let half_s = std::f32::consts::FRAC_1_SQRT_2;
    let ring_rots: [[f32; 4]; 5] = [
        [0.0, 0.0, 0.0, 1.0],
        [0.0, half_s, 0.0, half_s],
        [0.0, 1.0, 0.0, 0.0],
        [0.0, -half_s, 0.0, half_s],
        [0.0, 0.0, 0.0, 1.0],
    ];
    let beacon_a_pos: [[f32; 3]; 5] =
        [[1.95, 0.22, 0.0], [0.0, 0.48, -1.95], [-1.95, 0.22, 0.0], [0.0, -0.04, 1.95], [1.95, 0.22, 0.0]];
    let beacon_b_pos: [[f32; 3]; 5] =
        [[-1.95, -0.22, 0.0], [0.0, -0.48, 1.95], [1.95, -0.22, 0.0], [0.0, 0.04, -1.95], [-1.95, -0.22, 0.0]];

    let time_off = bin.len();
    for t in times {
        bin.extend_from_slice(&t.to_le_bytes());
    }
    let time_len = bin.len() - time_off;

    let rot_off = bin.len();
    for q in ring_rots {
        for c in q {
            bin.extend_from_slice(&c.to_le_bytes());
        }
    }
    let rot_len = bin.len() - rot_off;

    let ba_off = bin.len();
    for p in beacon_a_pos {
        for c in p {
            bin.extend_from_slice(&c.to_le_bytes());
        }
    }
    let ba_len = bin.len() - ba_off;

    let bb_off = bin.len();
    for p in beacon_b_pos {
        for c in p {
            bin.extend_from_slice(&c.to_le_bytes());
        }
    }
    let bb_len = bin.len() - bb_off;

    let anim_bv = buffer_views.len();
    buffer_views.push(serde_json::json!({ "buffer": 0, "byteOffset": time_off, "byteLength": time_len }));
    buffer_views.push(serde_json::json!({ "buffer": 0, "byteOffset": rot_off, "byteLength": rot_len }));
    buffer_views.push(serde_json::json!({ "buffer": 0, "byteOffset": ba_off, "byteLength": ba_len }));
    buffer_views.push(serde_json::json!({ "buffer": 0, "byteOffset": bb_off, "byteLength": bb_len }));

    let anim_acc = accessors.len();
    accessors.push(serde_json::json!({ "bufferView": anim_bv, "componentType": 5126, "count": times.len(), "type": "SCALAR", "min": [0.0], "max": [6.0] }));
    accessors.push(serde_json::json!({ "bufferView": anim_bv + 1, "componentType": 5126, "count": ring_rots.len(), "type": "VEC4" }));
    accessors.push(serde_json::json!({ "bufferView": anim_bv + 2, "componentType": 5126, "count": beacon_a_pos.len(), "type": "VEC3" }));
    accessors.push(serde_json::json!({ "bufferView": anim_bv + 3, "componentType": 5126, "count": beacon_b_pos.len(), "type": "VEC3" }));

    while !bin.len().is_multiple_of(4) {
        bin.push(0);
    }

    let root_indices: Vec<usize> = (0..gltf_nodes.len()).collect();
    let json = serde_json::json!({
        "asset": { "version": "2.0", "generator": "tron-3d" },
        "scene": 0,
        "scenes": [{ "nodes": root_indices }],
        "nodes": gltf_nodes,
        "materials": gltf_materials,
        "meshes": gltf_meshes,
        "animations": [{
            "name": "Orbit",
            "samplers": [
                { "input": anim_acc, "output": anim_acc + 1, "interpolation": "LINEAR" },
                { "input": anim_acc, "output": anim_acc + 2, "interpolation": "LINEAR" },
                { "input": anim_acc, "output": anim_acc + 3, "interpolation": "LINEAR" }
            ],
            "channels": [
                { "sampler": 0, "target": { "node": 0, "path": "rotation" } },
                { "sampler": 0, "target": { "node": 1, "path": "rotation" } },
                { "sampler": 1, "target": { "node": 2, "path": "translation" } },
                { "sampler": 2, "target": { "node": 3, "path": "translation" } }
            ]
        }],
        "buffers": [{ "byteLength": bin.len() }],
        "bufferViews": buffer_views,
        "accessors": accessors
    });

    let mut json_bytes = serde_json::to_vec(&json).unwrap_or_default();
    while !json_bytes.len().is_multiple_of(4) {
        json_bytes.push(b' ');
    }
    let total_len = (12 + 8 + json_bytes.len() + 8 + bin.len()) as u32;
    let mut glb = Vec::with_capacity(total_len as usize);
    glb.extend_from_slice(GLB_MAGIC);
    glb.extend_from_slice(&2u32.to_le_bytes());
    glb.extend_from_slice(&total_len.to_le_bytes());
    glb.extend_from_slice(&(json_bytes.len() as u32).to_le_bytes());
    glb.extend_from_slice(&CHUNK_JSON.to_le_bytes());
    glb.extend_from_slice(&json_bytes);
    glb.extend_from_slice(&(bin.len() as u32).to_le_bytes());
    glb.extend_from_slice(&CHUNK_BIN.to_le_bytes());
    glb.extend_from_slice(&bin);
    glb
}

type RawMesh = (Vec<[f32; 3]>, Vec<[f32; 3]>, Vec<[f32; 4]>, Vec<u32>);

fn build_torus_knot_mesh() -> RawMesh {
    const SEGMENTS: usize = 96;
    const SIDES: usize = 20;
    const TUBE_RADIUS: f32 = 0.26;
    let knot_pos = |t: f32| -> Vec3 {
        let p = 2.0 * t;
        let q = 3.0 * t;
        let r = 0.95 + 0.34 * q.cos();
        [r * p.cos(), r * p.sin(), 0.38 * q.sin()]
    };
    let mut positions = Vec::with_capacity(SEGMENTS * SIDES);
    let mut normals = Vec::with_capacity(SEGMENTS * SIDES);
    let mut colors = Vec::with_capacity(SEGMENTS * SIDES);
    for i in 0..SEGMENTS {
        let t = (i as f32 / SEGMENTS as f32) * std::f32::consts::TAU;
        let center = knot_pos(t);
        let tangent = vec3_normalize(vec3_sub(knot_pos(t + 0.002), knot_pos(t - 0.002)));
        let binormal = vec3_normalize(vec3_cross(tangent, vec3_normalize(center)));
        let frame_n = vec3_cross(binormal, tangent);
        let wave = (t * 2.0).sin() * 0.5 + 0.5;
        let color = [0.18 + 0.78 * wave, 0.85 - 0.52 * wave, 1.0 - 0.12 * wave, 1.0];
        for j in 0..SIDES {
            let v = (j as f32 / SIDES as f32) * std::f32::consts::TAU;
            let n = vec3_normalize([
                frame_n[0] * v.cos() + binormal[0] * v.sin(),
                frame_n[1] * v.cos() + binormal[1] * v.sin(),
                frame_n[2] * v.cos() + binormal[2] * v.sin(),
            ]);
            positions.push([
                center[0] + n[0] * TUBE_RADIUS,
                center[1] + n[1] * TUBE_RADIUS,
                center[2] + n[2] * TUBE_RADIUS,
            ]);
            normals.push(n);
            colors.push(color);
        }
    }
    let mut indices = Vec::with_capacity(SEGMENTS * SIDES * 6);
    for i in 0..SEGMENTS {
        let ni = (i + 1) % SEGMENTS;
        for j in 0..SIDES {
            let nj = (j + 1) % SIDES;
            let (a, b, c, d) =
                ((i * SIDES + j) as u32, (ni * SIDES + j) as u32, (ni * SIDES + nj) as u32, (i * SIDES + nj) as u32);
            indices.extend_from_slice(&[a, b, c, a, c, d]);
        }
    }
    (positions, normals, colors, indices)
}

fn build_ring_mesh(major: f32, minor: f32, segs: usize, sides: usize, color: [f32; 4]) -> RawMesh {
    let mut positions = Vec::with_capacity(segs * sides);
    let mut normals = Vec::with_capacity(segs * sides);
    let mut colors = Vec::with_capacity(segs * sides);
    for i in 0..segs {
        let u = (i as f32 / segs as f32) * std::f32::consts::TAU;
        let (cu, su) = (u.cos(), u.sin());
        for j in 0..sides {
            let v = (j as f32 / sides as f32) * std::f32::consts::TAU;
            let (cv, sv) = (v.cos(), v.sin());
            let r = major + minor * cv;
            positions.push([r * cu, minor * sv, r * su]);
            normals.push(vec3_normalize([cv * cu, sv, cv * su]));
            colors.push(color);
        }
    }
    let mut indices = Vec::with_capacity(segs * sides * 6);
    for i in 0..segs {
        let ni = (i + 1) % segs;
        for j in 0..sides {
            let nj = (j + 1) % sides;
            let (a, b, c, d) =
                ((i * sides + j) as u32, (ni * sides + j) as u32, (ni * sides + nj) as u32, (i * sides + nj) as u32);
            indices.extend_from_slice(&[a, b, c, a, c, d]);
        }
    }
    (positions, normals, colors, indices)
}

fn build_octahedron_mesh(radius: f32, color: [f32; 4]) -> RawMesh {
    let pts = [
        [0.0, radius, 0.0],
        [radius, 0.0, 0.0],
        [0.0, 0.0, radius],
        [-radius, 0.0, 0.0],
        [0.0, 0.0, -radius],
        [0.0, -radius, 0.0],
    ];
    const FACES: [[usize; 3]; 8] =
        [[0, 2, 1], [0, 3, 2], [0, 4, 3], [0, 1, 4], [5, 1, 2], [5, 2, 3], [5, 3, 4], [5, 4, 1]];
    let mut positions = Vec::with_capacity(24);
    let mut normals = Vec::with_capacity(24);
    let mut colors = Vec::with_capacity(24);
    let mut indices = Vec::with_capacity(24);
    for [a, b, c] in FACES {
        let base = positions.len() as u32;
        let (va, vb, vc) = (pts[a], pts[b], pts[c]);
        let n = vec3_normalize(vec3_cross(vec3_sub(vb, va), vec3_sub(vc, va)));
        positions.extend_from_slice(&[va, vb, vc]);
        normals.extend_from_slice(&[n, n, n]);
        colors.extend_from_slice(&[color, color, color]);
        indices.extend_from_slice(&[base, base + 1, base + 2]);
    }
    (positions, normals, colors, indices)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn demo_glb_roundtrips_through_decoder() -> Result<(), DecodeError> {
        let glb = build_demo_glb();
        let scene = decode_glb(&glb)?;
        assert_eq!(scene.nodes.len(), 1);
        assert_eq!(scene.nodes[0].name.as_deref(), Some("TronTorusKnot"));
        assert_eq!(scene.meshes.len(), 1);
        assert!(!scene.meshes[0].primitives.is_empty());
        assert!(scene.bounds_radius > 0.5 && scene.bounds_radius < 3.0);
        Ok(())
    }

    #[test]
    fn rejects_truncated_and_bad_magic_glb() {
        assert!(matches!(decode_glb(b"short"), Err(DecodeError::InvalidHeader)));
        assert!(matches!(decode_glb(b"BAD!1234567890"), Err(DecodeError::InvalidHeader)));
    }

    #[test]
    fn inspector_demo_decodes_and_samples_keyframe_animation() -> Result<(), DecodeError> {
        let glb = build_inspector_demo_glb();
        let scene = decode_glb(&glb)?;
        assert_eq!(scene.animations.len(), 1);
        assert_eq!(scene.animations[0].name.as_deref(), Some("Orbit"));
        assert!((scene.animations[0].duration - 6.0).abs() < 1e-4);
        assert_eq!(scene.animations[0].channels.len(), 4);

        let locals_0 = scene.sample_animation_locals(0, 0.0);
        let locals_q = scene.sample_animation_locals(0, 1.5);
        assert_ne!(locals_0[0], locals_q[0], "TorusKnot rotation should advance at t=1.5s");
        assert!((locals_q[2][3][1] - 0.48).abs() < 1e-3, "Beacon_A translation should reach y=0.48");
        Ok(())
    }
}
