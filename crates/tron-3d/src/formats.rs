//! Decoders for additional 3D formats beyond glTF 2.0:
//! - Binary & ASCII STL triangle meshes (`.stl` — CAD / 3D printing)
//! - ASCII & binary (little/big endian) PLY triangle meshes and point clouds (`.ply` — LiDAR / scans)

use tron_core::AssetFormat;

use crate::glb::{
    DecodeError, DecodedMaterial, DecodedMesh, DecodedNode, DecodedPointCloud, DecodedPrimitive, DecodedScene,
    MAX_TRIANGLES, Point3d, Vertex3d, decode_glb,
};
use crate::math::{MAT4_IDENTITY, Vec3, vec3_cross, vec3_len, vec3_normalize, vec3_sub};

/// Maximum points accepted in a single `.ply` point cloud.
pub const MAX_POINTS: usize = 4_000_000;

/// Dispatches decoding by [`AssetFormat`].
pub fn decode_asset(format: AssetFormat, bytes: &[u8]) -> Result<DecodedScene, DecodeError> {
    match format {
        AssetFormat::Glb => decode_glb(bytes),
        AssetFormat::Stl => decode_stl(bytes),
        AssetFormat::Ply => decode_ply(bytes),
        AssetFormat::External => Err(DecodeError::InvalidHeader),
    }
}

/// Decodes a binary or ASCII STL file into a [`DecodedScene`].
pub fn decode_stl(bytes: &[u8]) -> Result<DecodedScene, DecodeError> {
    if bytes.len() < 15 {
        return Err(DecodeError::InvalidHeader);
    }
    // Prefer exact binary STL match first (many binary STLs begin with "solid" in their 80-byte comment).
    if bytes.len() >= 84 {
        let tri_count = u32::from_le_bytes([bytes[80], bytes[81], bytes[82], bytes[83]]) as usize;
        if let Some(expected) = tri_count.checked_mul(50).and_then(|n| n.checked_add(84))
            && expected == bytes.len()
        {
            return decode_stl_binary(bytes, tri_count);
        }
    }
    decode_stl_ascii(bytes)
}

fn decode_stl_binary(bytes: &[u8], tri_count: usize) -> Result<DecodedScene, DecodeError> {
    if tri_count > MAX_TRIANGLES {
        return Err(DecodeError::LimitExceeded("STL triangle count exceeds 2M limit"));
    }
    let mut vertices = Vec::with_capacity(tri_count * 3);
    let mut indices = Vec::with_capacity(tri_count * 3);
    for t in 0..tri_count {
        let base = 84 + t * 50;
        let rec = &bytes[base..base + 50];
        let mut n = read_f32x3_le(&rec[0..12]);
        let v0 = read_f32x3_le(&rec[12..24]);
        let v1 = read_f32x3_le(&rec[24..36]);
        let v2 = read_f32x3_le(&rec[36..48]);
        if vec3_len(n) < 1e-6 {
            n = vec3_normalize(vec3_cross(vec3_sub(v1, v0), vec3_sub(v2, v0)));
        } else {
            n = vec3_normalize(n);
        }
        let start = vertices.len() as u32;
        for pos in [v0, v1, v2] {
            vertices.push(Vertex3d { position: pos, normal: n, uv: [0.0, 0.0], color: [1.0, 1.0, 1.0, 1.0] });
        }
        indices.extend_from_slice(&[start, start + 1, start + 2]);
    }
    Ok(wrap_single_mesh_scene("STL_Mesh", vertices, indices))
}

fn decode_stl_ascii(bytes: &[u8]) -> Result<DecodedScene, DecodeError> {
    let text = std::str::from_utf8(bytes).map_err(|_| DecodeError::InvalidHeader)?;
    let mut vertices = Vec::new();
    let mut indices = Vec::new();
    let mut current_normal: Vec3 = [0.0, 0.0, 0.0];
    let mut tri_verts: Vec<Vec3> = Vec::with_capacity(3);
    let mut tri_count = 0usize;

    for raw_line in text.lines() {
        let line = raw_line.trim();
        if let Some(rest) = line.strip_prefix("facet normal") {
            let nums: Vec<f32> = rest.split_whitespace().filter_map(|s| s.parse().ok()).collect();
            current_normal = if nums.len() >= 3 { [nums[0], nums[1], nums[2]] } else { [0.0, 0.0, 0.0] };
            tri_verts.clear();
        } else if let Some(rest) = line.strip_prefix("vertex") {
            let nums: Vec<f32> = rest.split_whitespace().filter_map(|s| s.parse().ok()).collect();
            if nums.len() >= 3 && nums[..3].iter().all(|v| v.is_finite()) {
                tri_verts.push([nums[0], nums[1], nums[2]]);
            }
        } else if line.starts_with("endfacet") && tri_verts.len() >= 3 {
            tri_count += 1;
            if tri_count > MAX_TRIANGLES {
                return Err(DecodeError::LimitExceeded("STL triangle count exceeds 2M limit"));
            }
            let (v0, v1, v2) = (tri_verts[0], tri_verts[1], tri_verts[2]);
            let n = if vec3_len(current_normal) < 1e-6 {
                vec3_normalize(vec3_cross(vec3_sub(v1, v0), vec3_sub(v2, v0)))
            } else {
                vec3_normalize(current_normal)
            };
            let start = vertices.len() as u32;
            for pos in [v0, v1, v2] {
                vertices.push(Vertex3d { position: pos, normal: n, uv: [0.0, 0.0], color: [1.0, 1.0, 1.0, 1.0] });
            }
            indices.extend_from_slice(&[start, start + 1, start + 2]);
            tri_verts.clear();
        }
    }

    if vertices.is_empty() {
        return Err(DecodeError::InvalidHeader);
    }
    Ok(wrap_single_mesh_scene("STL_Mesh", vertices, indices))
}

#[derive(Copy, Clone, PartialEq, Eq)]
enum PlyEncoding {
    Ascii,
    BinaryLe,
    BinaryBe,
}

#[derive(Copy, Clone)]
enum PlyScalar {
    I8,
    U8,
    I16,
    U16,
    I32,
    U32,
    F32,
    F64,
}

impl PlyScalar {
    fn parse(s: &str) -> Option<Self> {
        match s {
            "char" | "int8" => Some(Self::I8),
            "uchar" | "uint8" => Some(Self::U8),
            "short" | "int16" => Some(Self::I16),
            "ushort" | "uint16" => Some(Self::U16),
            "int" | "int32" => Some(Self::I32),
            "uint" | "uint32" => Some(Self::U32),
            "float" | "float32" => Some(Self::F32),
            "double" | "float64" => Some(Self::F64),
            _ => None,
        }
    }

    fn size(self) -> usize {
        match self {
            Self::I8 | Self::U8 => 1,
            Self::I16 | Self::U16 => 2,
            Self::I32 | Self::U32 | Self::F32 => 4,
            Self::F64 => 8,
        }
    }

    fn read_f32(self, bytes: &[u8], be: bool) -> Result<(f32, usize), DecodeError> {
        let sz = self.size();
        let b = bytes.get(..sz).ok_or(DecodeError::InvalidAccessor("truncated PLY binary data"))?;
        let val = match self {
            Self::I8 => f32::from(b[0] as i8),
            Self::U8 => f32::from(b[0]),
            Self::I16 => {
                f32::from(if be { i16::from_be_bytes([b[0], b[1]]) } else { i16::from_le_bytes([b[0], b[1]]) })
            }
            Self::U16 => {
                f32::from(if be { u16::from_be_bytes([b[0], b[1]]) } else { u16::from_le_bytes([b[0], b[1]]) })
            }
            Self::I32 => {
                (if be {
                    i32::from_be_bytes([b[0], b[1], b[2], b[3]])
                } else {
                    i32::from_le_bytes([b[0], b[1], b[2], b[3]])
                }) as f32
            }
            Self::U32 => {
                (if be {
                    u32::from_be_bytes([b[0], b[1], b[2], b[3]])
                } else {
                    u32::from_le_bytes([b[0], b[1], b[2], b[3]])
                }) as f32
            }
            Self::F32 => {
                if be {
                    f32::from_be_bytes([b[0], b[1], b[2], b[3]])
                } else {
                    f32::from_le_bytes([b[0], b[1], b[2], b[3]])
                }
            }
            Self::F64 => {
                let arr = [b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]];
                (if be { f64::from_be_bytes(arr) } else { f64::from_le_bytes(arr) }) as f32
            }
        };
        Ok((val, sz))
    }

    fn read_usize(self, bytes: &[u8], be: bool) -> Result<(usize, usize), DecodeError> {
        let (v, sz) = self.read_f32(bytes, be)?;
        if !v.is_finite() || v < 0.0 {
            return Err(DecodeError::InvalidAccessor("negative PLY index"));
        }
        Ok((v as usize, sz))
    }
}

enum PlyProp {
    Scalar { name: String, ty: PlyScalar },
    List { name: String, count_ty: PlyScalar, item_ty: PlyScalar },
}

struct PlyElement {
    name: String,
    count: usize,
    props: Vec<PlyProp>,
}

/// Decodes an ASCII or binary PLY mesh or point cloud into a [`DecodedScene`].
pub fn decode_ply(bytes: &[u8]) -> Result<DecodedScene, DecodeError> {
    if !(bytes.starts_with(b"ply\n") || bytes.starts_with(b"ply\r\n")) {
        return Err(DecodeError::InvalidHeader);
    }
    let header_end = find_ply_header_end(bytes).ok_or(DecodeError::InvalidHeader)?;
    let header_text = std::str::from_utf8(&bytes[..header_end]).map_err(|_| DecodeError::InvalidHeader)?;
    let body = &bytes[header_end..];

    let mut encoding = PlyEncoding::Ascii;
    let mut elements: Vec<PlyElement> = Vec::new();
    for raw_line in header_text.lines() {
        let line = raw_line.trim();
        let parts: Vec<&str> = line.split_whitespace().collect();
        match parts.as_slice() {
            ["format", "ascii", ..] => encoding = PlyEncoding::Ascii,
            ["format", "binary_little_endian", ..] => encoding = PlyEncoding::BinaryLe,
            ["format", "binary_big_endian", ..] => encoding = PlyEncoding::BinaryBe,
            ["element", name, count_s] => {
                let count: usize = count_s.parse().map_err(|_| DecodeError::InvalidHeader)?;
                elements.push(PlyElement { name: (*name).to_owned(), count, props: Vec::new() });
            }
            ["property", "list", count_ty_s, item_ty_s, name] => {
                if let Some(el) = elements.last_mut() {
                    let count_ty = PlyScalar::parse(count_ty_s).ok_or(DecodeError::InvalidHeader)?;
                    let item_ty = PlyScalar::parse(item_ty_s).ok_or(DecodeError::InvalidHeader)?;
                    el.props.push(PlyProp::List { name: (*name).to_owned(), count_ty, item_ty });
                }
            }
            ["property", ty_s, name] => {
                if let Some(el) = elements.last_mut() {
                    let ty = PlyScalar::parse(ty_s).ok_or(DecodeError::InvalidHeader)?;
                    el.props.push(PlyProp::Scalar { name: (*name).to_owned(), ty });
                }
            }
            _ => {}
        }
    }

    let mut vertices: Vec<Vertex3d> = Vec::new();
    let mut has_normals = false;
    let mut indices: Vec<u32> = Vec::new();

    match encoding {
        PlyEncoding::Ascii => {
            let body_text = std::str::from_utf8(body).map_err(|_| DecodeError::InvalidHeader)?;
            let mut lines = body_text.lines().filter(|l| !l.trim().is_empty());
            for el in &elements {
                if el.name == "vertex" {
                    if el.count > MAX_POINTS {
                        return Err(DecodeError::LimitExceeded("PLY vertex count exceeds 4M limit"));
                    }
                    vertices.reserve(el.count);
                    for _ in 0..el.count {
                        let line = lines.next().ok_or(DecodeError::InvalidAccessor("truncated PLY ASCII vertices"))?;
                        let tokens: Vec<&str> = line.split_whitespace().collect();
                        let mut v = Vertex3d {
                            position: [0.0; 3],
                            normal: [0.0; 3],
                            uv: [0.0; 2],
                            color: [0.85, 0.90, 0.95, 1.0],
                        };
                        for (pi, prop) in el.props.iter().enumerate() {
                            if let PlyProp::Scalar { name, ty } = prop
                                && let Some(tok) = tokens.get(pi)
                                && let Ok(val) = tok.parse::<f32>()
                            {
                                assign_ply_vertex_prop(&mut v, name, *ty, val, &mut has_normals);
                            }
                        }
                        vertices.push(v);
                    }
                } else if el.name == "face" {
                    if el.count > MAX_TRIANGLES {
                        return Err(DecodeError::LimitExceeded("PLY face count exceeds 2M limit"));
                    }
                    for _ in 0..el.count {
                        let line = lines.next().ok_or(DecodeError::InvalidAccessor("truncated PLY ASCII faces"))?;
                        let nums: Vec<usize> = line.split_whitespace().filter_map(|s| s.parse().ok()).collect();
                        if let Some(&n) = nums.first()
                            && n >= 3
                            && nums.len() > n
                        {
                            let face_idx = &nums[1..1 + n];
                            append_fan_triangles(face_idx, vertices.len(), &mut indices)?;
                        }
                    }
                } else {
                    for _ in 0..el.count {
                        let _ = lines.next();
                    }
                }
            }
        }
        PlyEncoding::BinaryLe | PlyEncoding::BinaryBe => {
            let be = encoding == PlyEncoding::BinaryBe;
            let mut off = 0usize;
            for el in &elements {
                if el.name == "vertex" {
                    if el.count > MAX_POINTS {
                        return Err(DecodeError::LimitExceeded("PLY vertex count exceeds 4M limit"));
                    }
                    vertices.reserve(el.count);
                    for _ in 0..el.count {
                        let mut v = Vertex3d {
                            position: [0.0; 3],
                            normal: [0.0; 3],
                            uv: [0.0; 2],
                            color: [0.85, 0.90, 0.95, 1.0],
                        };
                        for prop in &el.props {
                            match prop {
                                PlyProp::Scalar { name, ty } => {
                                    let (val, sz) = ty.read_f32(&body[off..], be)?;
                                    off += sz;
                                    assign_ply_vertex_prop(&mut v, name, *ty, val, &mut has_normals);
                                }
                                PlyProp::List { count_ty, item_ty, .. } => {
                                    let (cnt, sz) = count_ty.read_usize(&body[off..], be)?;
                                    off += sz;
                                    let skip = cnt
                                        .checked_mul(item_ty.size())
                                        .ok_or(DecodeError::InvalidAccessor("PLY list overflow"))?;
                                    if off + skip > body.len() {
                                        return Err(DecodeError::InvalidAccessor("truncated PLY list"));
                                    }
                                    off += skip;
                                }
                            }
                        }
                        vertices.push(v);
                    }
                } else if el.name == "face" {
                    if el.count > MAX_TRIANGLES {
                        return Err(DecodeError::LimitExceeded("PLY face count exceeds 2M limit"));
                    }
                    for _ in 0..el.count {
                        for prop in &el.props {
                            match prop {
                                PlyProp::List { name, count_ty, item_ty } => {
                                    let (cnt, sz) = count_ty.read_usize(&body[off..], be)?;
                                    off += sz;
                                    if cnt > 1024 {
                                        return Err(DecodeError::LimitExceeded("PLY polygon too large"));
                                    }
                                    let mut face_idx = Vec::with_capacity(cnt);
                                    for _ in 0..cnt {
                                        let (idx, isz) = item_ty.read_usize(&body[off..], be)?;
                                        off += isz;
                                        face_idx.push(idx);
                                    }
                                    if name == "vertex_indices" || name == "vertex_index" {
                                        append_fan_triangles(&face_idx, vertices.len(), &mut indices)?;
                                    }
                                }
                                PlyProp::Scalar { ty, .. } => {
                                    let (_, sz) = ty.read_f32(&body[off..], be)?;
                                    off += sz;
                                }
                            }
                        }
                    }
                } else {
                    for _ in 0..el.count {
                        for prop in &el.props {
                            match prop {
                                PlyProp::Scalar { ty, .. } => {
                                    let (_, sz) = ty.read_f32(&body[off..], be)?;
                                    off += sz;
                                }
                                PlyProp::List { count_ty, item_ty, .. } => {
                                    let (cnt, sz) = count_ty.read_usize(&body[off..], be)?;
                                    off += sz;
                                    let skip = cnt
                                        .checked_mul(item_ty.size())
                                        .ok_or(DecodeError::InvalidAccessor("PLY list overflow"))?;
                                    if off + skip > body.len() {
                                        return Err(DecodeError::InvalidAccessor("truncated PLY element"));
                                    }
                                    off += skip;
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    if vertices.is_empty() {
        return Err(DecodeError::InvalidHeader);
    }

    // If the PLY has faces, emit a triangle mesh; otherwise emit a point cloud!
    if !indices.is_empty() {
        if !has_normals {
            for tri in indices.as_chunks::<3>().0 {
                let (i0, i1, i2) = (tri[0] as usize, tri[1] as usize, tri[2] as usize);
                let n = vec3_cross(
                    vec3_sub(vertices[i1].position, vertices[i0].position),
                    vec3_sub(vertices[i2].position, vertices[i0].position),
                );
                for idx in [i0, i1, i2] {
                    vertices[idx].normal[0] += n[0];
                    vertices[idx].normal[1] += n[1];
                    vertices[idx].normal[2] += n[2];
                }
            }
            for v in &mut vertices {
                v.normal = vec3_normalize(v.normal);
            }
        }
        Ok(wrap_single_mesh_scene("PLY_Mesh", vertices, indices))
    } else {
        let mut min = [f32::INFINITY; 3];
        let mut max = [f32::NEG_INFINITY; 3];
        let mut points = Vec::with_capacity(vertices.len());
        for v in &vertices {
            if v.position.iter().all(|c| c.is_finite()) {
                for axis in 0..3 {
                    min[axis] = min[axis].min(v.position[axis]);
                    max[axis] = max[axis].max(v.position[axis]);
                }
                points.push(Point3d { position: v.position, color: v.color });
            }
        }
        let center = if points.is_empty() {
            [0.0; 3]
        } else {
            [(min[0] + max[0]) * 0.5, (min[1] + max[1]) * 0.5, (min[2] + max[2]) * 0.5]
        };
        let half = if points.is_empty() {
            [1.0; 3]
        } else {
            [(max[0] - min[0]) * 0.5, (max[1] - min[1]) * 0.5, (max[2] - min[2]) * 0.5]
        };
        let radius = vec3_len(half).max(0.05);
        Ok(DecodedScene {
            nodes: Vec::new(),
            root_nodes: Vec::new(),
            meshes: Vec::new(),
            point_clouds: vec![DecodedPointCloud { name: "PLY_PointCloud".into(), points }],
            materials: Vec::new(),
            textures: Vec::new(),
            animations: Vec::new(),
            bounds_center: center,
            bounds_radius: radius,
        })
    }
}

fn assign_ply_vertex_prop(v: &mut Vertex3d, name: &str, ty: PlyScalar, val: f32, has_normals: &mut bool) {
    let color_val = match ty {
        PlyScalar::U8 => (val / 255.0).clamp(0.0, 1.0),
        PlyScalar::U16 => (val / 65535.0).clamp(0.0, 1.0),
        _ => val.clamp(0.0, 1.0),
    };
    match name {
        "x" => v.position[0] = val,
        "y" => v.position[1] = val,
        "z" => v.position[2] = val,
        "nx" => {
            v.normal[0] = val;
            *has_normals = true;
        }
        "ny" => {
            v.normal[1] = val;
            *has_normals = true;
        }
        "nz" => {
            v.normal[2] = val;
            *has_normals = true;
        }
        "red" | "r" => v.color[0] = color_val,
        "green" | "g" => v.color[1] = color_val,
        "blue" | "b" => v.color[2] = color_val,
        "alpha" | "a" => v.color[3] = color_val,
        _ => {}
    }
}

fn append_fan_triangles(face: &[usize], vertex_count: usize, out: &mut Vec<u32>) -> Result<(), DecodeError> {
    if face.len() < 3 {
        return Ok(());
    }
    let a = face[0];
    if a >= vertex_count {
        return Err(DecodeError::InvalidAccessor("PLY face index out of range"));
    }
    for pair in face[1..].windows(2) {
        let (b, c) = (pair[0], pair[1]);
        if b >= vertex_count || c >= vertex_count {
            return Err(DecodeError::InvalidAccessor("PLY face index out of range"));
        }
        if out.len() / 3 >= MAX_TRIANGLES {
            return Err(DecodeError::LimitExceeded("PLY triangle count exceeds 2M limit"));
        }
        out.extend_from_slice(&[a as u32, b as u32, c as u32]);
    }
    Ok(())
}

fn find_ply_header_end(bytes: &[u8]) -> Option<usize> {
    let cap = bytes.len().min(64 * 1024);
    let mut off = 0usize;
    while off < cap {
        let line_end = bytes[off..cap].iter().position(|&b| b == b'\n').map(|p| off + p + 1)?;
        let line = std::str::from_utf8(&bytes[off..line_end]).ok()?.trim();
        if line == "end_header" {
            return Some(line_end);
        }
        off = line_end;
    }
    None
}

fn wrap_single_mesh_scene(name: &str, vertices: Vec<Vertex3d>, indices: Vec<u32>) -> DecodedScene {
    let mut min = [f32::INFINITY; 3];
    let mut max = [f32::NEG_INFINITY; 3];
    let mut any = false;
    for v in &vertices {
        if v.position.iter().all(|c| c.is_finite()) {
            any = true;
            for axis in 0..3 {
                min[axis] = min[axis].min(v.position[axis]);
                max[axis] = max[axis].max(v.position[axis]);
            }
        }
    }
    let (center, radius) = if any {
        let c = [(min[0] + max[0]) * 0.5, (min[1] + max[1]) * 0.5, (min[2] + max[2]) * 0.5];
        let h = [(max[0] - min[0]) * 0.5, (max[1] - min[1]) * 0.5, (max[2] - min[2]) * 0.5];
        (c, vec3_len(h).max(0.05))
    } else {
        ([0.0; 3], 1.0)
    };
    let material = DecodedMaterial { double_sided: true, ..DecodedMaterial::default() };
    DecodedScene {
        nodes: vec![DecodedNode {
            name: Some(name.to_owned()),
            mesh: Some(0),
            children: Vec::new(),
            translation: [0.0, 0.0, 0.0],
            rotation: [0.0, 0.0, 0.0, 1.0],
            scale: [1.0, 1.0, 1.0],
            local_transform: MAT4_IDENTITY,
            world_transform: MAT4_IDENTITY,
        }],
        root_nodes: vec![0],
        meshes: vec![DecodedMesh { primitives: vec![DecodedPrimitive { vertices, indices, material: Some(0) }] }],
        point_clouds: Vec::new(),
        materials: vec![material],
        textures: Vec::new(),
        animations: Vec::new(),
        bounds_center: center,
        bounds_radius: radius,
    }
}

fn read_f32x3_le(b: &[u8]) -> [f32; 3] {
    [
        f32::from_le_bytes([b[0], b[1], b[2], b[3]]),
        f32::from_le_bytes([b[4], b[5], b[6], b[7]]),
        f32::from_le_bytes([b[8], b[9], b[10], b[11]]),
    ]
}

/// Generates a colorful 3D double-helix spiral galaxy point cloud in binary PLY format
/// for `t3d demo --format ply` and GPU tests.
pub fn build_demo_ply_cloud() -> Vec<u8> {
    const COUNT: usize = 6000;
    let header = format!(
        "ply\nformat binary_little_endian 1.0\nelement vertex {COUNT}\nproperty float x\nproperty float y\nproperty float z\nproperty uchar red\nproperty uchar green\nproperty uchar blue\nend_header\n"
    );
    let mut out = Vec::with_capacity(header.len() + COUNT * 15);
    out.extend_from_slice(header.as_bytes());
    for i in 0..COUNT {
        let f = i as f32 / COUNT as f32;
        let arm = if i % 2 == 0 { 0.0 } else { std::f32::consts::PI };
        let angle = f * std::f32::consts::TAU * 3.5 + arm;
        let radius = 0.25 + f * 1.9;
        let jitter = ((i.wrapping_mul(2654435761) & 0xff) as f32 / 255.0 - 0.5) * 0.22;
        let x = radius * angle.cos() + jitter * 0.5;
        let z = radius * angle.sin() - jitter * 0.5;
        let y = (angle * 0.5).sin() * 0.28 + jitter;
        let r = (60.0 + f * 195.0).clamp(0.0, 255.0) as u8;
        let g = (230.0 - f * 150.0).clamp(0.0, 255.0) as u8;
        let b = 255u8;
        out.extend_from_slice(&x.to_le_bytes());
        out.extend_from_slice(&y.to_le_bytes());
        out.extend_from_slice(&z.to_le_bytes());
        out.extend_from_slice(&[r, g, b]);
    }
    out
}

/// Generates a binary STL octahedron for `t3d demo --format stl` and tests.
pub fn build_demo_stl() -> Vec<u8> {
    let pts: [Vec3; 6] =
        [[0.0, 1.0, 0.0], [1.0, 0.0, 0.0], [0.0, 0.0, 1.0], [-1.0, 0.0, 0.0], [0.0, 0.0, -1.0], [0.0, -1.0, 0.0]];
    const FACES: [[usize; 3]; 8] =
        [[0, 2, 1], [0, 3, 2], [0, 4, 3], [0, 1, 4], [5, 1, 2], [5, 2, 3], [5, 3, 4], [5, 4, 1]];
    let mut out = vec![0u8; 80];
    let label = b"tron-3d binary STL demo";
    out[..label.len()].copy_from_slice(label);
    out.extend_from_slice(&(FACES.len() as u32).to_le_bytes());
    for [a, b, c] in FACES {
        let (va, vb, vc) = (pts[a], pts[b], pts[c]);
        let n = vec3_normalize(vec3_cross(vec3_sub(vb, va), vec3_sub(vc, va)));
        for v in [n, va, vb, vc] {
            for comp in v {
                out.extend_from_slice(&comp.to_le_bytes());
            }
        }
        out.extend_from_slice(&0u16.to_le_bytes());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn binary_and_ascii_stl_decode_cleanly() -> Result<(), DecodeError> {
        let bin = build_demo_stl();
        let scene = decode_stl(&bin)?;
        assert_eq!(scene.meshes.len(), 1);
        assert_eq!(scene.meshes[0].primitives[0].indices.len(), 24);

        let ascii = b"solid tri\nfacet normal 0 0 1\nouter loop\nvertex 0 0 0\nvertex 1 0 0\nvertex 0 1 0\nendloop\nendfacet\nendsolid tri\n";
        let asc_scene = decode_stl(ascii)?;
        assert_eq!(asc_scene.meshes[0].primitives[0].indices.len(), 3);
        Ok(())
    }

    #[test]
    fn binary_ply_point_cloud_and_ascii_ply_mesh_decode_cleanly() -> Result<(), DecodeError> {
        let cloud = build_demo_ply_cloud();
        let cloud_scene = decode_ply(&cloud)?;
        assert_eq!(cloud_scene.point_clouds.len(), 1);
        assert_eq!(cloud_scene.point_clouds[0].points.len(), 6000);

        let ascii_mesh = b"ply\nformat ascii 1.0\nelement vertex 3\nproperty float x\nproperty float y\nproperty float z\nelement face 1\nproperty list uchar int vertex_indices\nend_header\n0 0 0\n1 0 0\n0 1 0\n3 0 1 2\n";
        let mesh_scene = decode_ply(ascii_mesh)?;
        assert_eq!(mesh_scene.meshes.len(), 1);
        assert_eq!(mesh_scene.meshes[0].primitives[0].indices, vec![0, 1, 2]);
        Ok(())
    }
}
