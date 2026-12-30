// 3D viewport shaders for `tron-3d`:
// - Solid mesh pass: PBR (GGX + 3-point studio lighting), Matcap, Normals, Unlit, Wireframe silhouette
// - Line pass: portable wireframe edges and `a=u` debug primitives (lines/boxes)

struct FrameUniforms {
    view_proj: mat4x4<f32>,
    view: mat4x4<f32>,
    eye: vec4<f32>,
    shading_mode: u32, // 0=pbr, 1=matcap, 2=wireframe-fill, 3=normals, 4=unlit
    _pad0: u32,
    _pad1: u32,
    _pad2: u32,
};

struct DrawUniforms {
    model: mat4x4<f32>,
    base_color: vec4<f32>,
    emissive: vec4<f32>, // rgb + metallic in w
    params: vec4<f32>,   // x = roughness, y = has_texture
};

@group(0) @binding(0) var<uniform> frame: FrameUniforms;
@group(1) @binding(0) var<uniform> draw: DrawUniforms;
@group(1) @binding(1) var base_tex: texture_2d<f32>;
@group(1) @binding(2) var base_sampler: sampler;

struct VertexIn {
    @location(0) position: vec3<f32>,
    @location(1) normal: vec3<f32>,
    @location(2) uv: vec2<f32>,
    @location(3) color: vec4<f32>,
};

struct VertexOut {
    @builtin(position) clip_pos: vec4<f32>,
    @location(0) world_pos: vec3<f32>,
    @location(1) world_normal: vec3<f32>,
    @location(2) view_normal: vec3<f32>,
    @location(3) uv: vec2<f32>,
    @location(4) color: vec4<f32>,
};

@vertex
fn vs_mesh(v: VertexIn) -> VertexOut {
    let world = draw.model * vec4<f32>(v.position, 1.0);
    let m3 = mat3x3<f32>(draw.model[0].xyz, draw.model[1].xyz, draw.model[2].xyz);
    let world_n = normalize(m3 * v.normal);
    let v3 = mat3x3<f32>(frame.view[0].xyz, frame.view[1].xyz, frame.view[2].xyz);
    let view_n = normalize(v3 * world_n);

    var out: VertexOut;
    out.clip_pos = frame.view_proj * world;
    out.world_pos = world.xyz;
    out.world_normal = world_n;
    out.view_normal = view_n;
    out.uv = v.uv;
    out.color = v.color;
    return out;
}

fn srgb_to_linear(c: vec3<f32>) -> vec3<f32> {
    return pow(max(c, vec3<f32>(0.0)), vec3<f32>(2.2));
}

fn linear_to_srgb(c: vec3<f32>) -> vec3<f32> {
    return pow(clamp(c, vec3<f32>(0.0), vec3<f32>(1.0)), vec3<f32>(1.0 / 2.2));
}

fn eval_light(
    n: vec3<f32>,
    v: vec3<f32>,
    l: vec3<f32>,
    radiance: vec3<f32>,
    albedo: vec3<f32>,
    metallic: f32,
    roughness: f32,
) -> vec3<f32> {
    let ndotl = max(dot(n, l), 0.0);
    if (ndotl <= 0.0) {
        return vec3<f32>(0.0);
    }
    let h = normalize(v + l);
    let ndoth = max(dot(n, h), 0.0);
    let ndotv = max(dot(n, v), 0.001);
    let hdotv = max(dot(h, v), 0.0);

    let f0 = mix(vec3<f32>(0.04), albedo, metallic);
    let fresnel = f0 + (vec3<f32>(1.0) - f0) * pow(1.0 - hdotv, 5.0);

    let a = roughness * roughness;
    let a2 = a * a;
    let denom = ndoth * ndoth * (a2 - 1.0) + 1.0;
    let d = a2 / (3.14159265 * denom * denom + 0.0001);

    let k = (roughness + 1.0) * (roughness + 1.0) / 8.0;
    let g_v = ndotv / (ndotv * (1.0 - k) + k);
    let g_l = ndotl / (ndotl * (1.0 - k) + k);
    let g = g_v * g_l;

    let spec = (d * g * fresnel) / (4.0 * ndotv * ndotl + 0.001);
    let kd = (vec3<f32>(1.0) - fresnel) * (1.0 - metallic);
    let diff = kd * albedo / 3.14159265;
    return (diff + spec) * radiance * ndotl;
}

@fragment
fn fs_mesh(in: VertexOut, @builtin(front_facing) front_facing: bool) -> @location(0) vec4<f32> {
    var n = normalize(in.world_normal);
    var vn = normalize(in.view_normal);
    if (!front_facing) {
        n = -n;
        vn = -vn;
    }

    let tex = textureSample(base_tex, base_sampler, in.uv);
    let base_rgba = draw.base_color * in.color * select(vec4<f32>(1.0), tex, draw.params.y > 0.5);
    let alpha = clamp(base_rgba.a, 0.0, 1.0);

    var rgb: vec3<f32>;
    if (frame.shading_mode == 0u) {
        // PBR: 3-point studio rig (warm key, cool cyan rim, subtle hemisphere ambient).
        let albedo = srgb_to_linear(base_rgba.rgb);
        let metallic = clamp(draw.emissive.w, 0.0, 1.0);
        let roughness = clamp(draw.params.x, 0.06, 1.0);
        let v = normalize(frame.eye.xyz - in.world_pos);

        let key_dir = normalize(vec3<f32>(0.6, 0.8, 0.55));
        let fill_dir = normalize(vec3<f32>(-0.7, 0.25, 0.5));
        let rim_dir = normalize(vec3<f32>(-0.2, 0.6, -0.85));

        var lit = vec3<f32>(0.0);
        lit += eval_light(n, v, key_dir, vec3<f32>(2.4, 2.32, 2.2), albedo, metallic, roughness);
        lit += eval_light(n, v, fill_dir, vec3<f32>(0.65, 0.82, 1.05), albedo, metallic, roughness);
        lit += eval_light(n, v, rim_dir, vec3<f32>(0.55, 1.15, 1.35), albedo, metallic, roughness);

        let hemi = mix(vec3<f32>(0.06, 0.07, 0.10), vec3<f32>(0.22, 0.26, 0.34), n.y * 0.5 + 0.5);
        lit += hemi * albedo * (1.0 - 0.5 * metallic) + draw.emissive.rgb;

        // Filmic Reinhard tone map + sRGB encode.
        let mapped = lit / (lit + vec3<f32>(1.0));
        rgb = linear_to_srgb(mapped);
    } else if (frame.shading_mode == 1u) {
        // Studio ceramic/clay matcap from view-space normal.
        let key = max(dot(vn, normalize(vec3<f32>(0.35, 0.55, 0.76))), 0.0);
        let spec = pow(max(dot(vn, normalize(vec3<f32>(0.25, 0.45, 0.86))), 0.0), 28.0);
        let rim = pow(1.0 - max(vn.z, 0.0), 2.5);
        let clay = mix(vec3<f32>(0.18, 0.14, 0.13), vec3<f32>(0.88, 0.76, 0.68), key);
        rgb = clamp(clay + vec3<f32>(0.32) * spec + vec3<f32>(0.14, 0.22, 0.28) * rim, vec3<f32>(0.0), vec3<f32>(1.0));
    } else if (frame.shading_mode == 2u) {
        // Subtle dark translucent depth fill behind portable wireframe lines.
        let rim = pow(1.0 - max(abs(vn.z), 0.0), 2.0);
        rgb = mix(vec3<f32>(0.04, 0.08, 0.12), vec3<f32>(0.12, 0.42, 0.52), rim);
        let fill_a = 0.55 * alpha;
        return vec4<f32>(rgb * fill_a, fill_a);
    } else if (frame.shading_mode == 3u) {
        // World-space normal visualization.
        rgb = n * 0.5 + vec3<f32>(0.5);
    } else {
        // Unlit base color.
        rgb = base_rgba.rgb;
    }

    // Premultiplied alpha to match `tron-render`'s image compositor.
    return vec4<f32>(rgb * alpha, alpha);
}

// --- Portable line / wireframe / debug-primitive pipeline ---

struct LineIn {
    @location(0) position: vec3<f32>,
    @location(1) color: vec4<f32>,
};

struct LineOut {
    @builtin(position) clip_pos: vec4<f32>,
    @location(0) color: vec4<f32>,
};

@vertex
fn vs_line(v: LineIn) -> LineOut {
    var out: LineOut;
    // Slight depth bias towards the camera so wireframe overlays cleanly over the depth fill.
    var pos = frame.view_proj * draw.model * vec4<f32>(v.position, 1.0);
    pos.z = max(pos.z - 0.0002 * pos.w, 0.0);
    out.clip_pos = pos;
    out.color = v.color;
    return out;
}

@fragment
fn fs_line(in: LineOut) -> @location(0) vec4<f32> {
    let a = clamp(in.color.a, 0.0, 1.0);
    return vec4<f32>(in.color.rgb * a, a);
}

// --- Instanced screen-space circular point splats for `.ply` point clouds ---

struct PointIn {
    @location(0) position: vec3<f32>,
    @location(1) color: vec4<f32>,
};

struct PointOut {
    @builtin(position) clip_pos: vec4<f32>,
    @location(0) color: vec4<f32>,
    @location(1) quad_uv: vec2<f32>,
};

@vertex
fn vs_point(@builtin(vertex_index) corner_idx: u32, p: PointIn) -> PointOut {
    let corner = vec2<f32>(
        select(-1.0, 1.0, (corner_idx & 1u) != 0u),
        select(-1.0, 1.0, ((corner_idx >> 1u) & 1u) != 0u),
    );
    var clip = frame.view_proj * vec4<f32>(p.position, 1.0);
    // Viewport size encoded in draw.params.xy (pixels); splat radius ~2.5 px.
    let radius_ndc = (vec2<f32>(5.0, 5.0) / max(draw.params.xy, vec2<f32>(1.0))) * clip.w;
    clip.x += corner.x * radius_ndc.x;
    clip.y += corner.y * radius_ndc.y;

    var out: PointOut;
    out.clip_pos = clip;
    out.color = p.color;
    out.quad_uv = corner;
    return out;
}

@fragment
fn fs_point(in: PointOut) -> @location(0) vec4<f32> {
    let d2 = dot(in.quad_uv, in.quad_uv);
    if (d2 > 1.0) {
        discard;
    }
    let edge = smoothstep(1.0, 0.55, d2);
    let a = clamp(in.color.a * edge, 0.0, 1.0);
    return vec4<f32>(in.color.rgb * a, a);
}
