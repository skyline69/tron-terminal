// Draws every terminal element as an instanced quad: solid rectangles
// (backgrounds, cursor, decorations), coverage masks (text) and color bitmaps
// (emoji).
//
// Row quads are relative to their row's top. Bits 4..16 of `kind_slot_born`
// hold the slot they were written to: 0 for quads placed in absolute pixels,
// 1 for the row above the viewport, 2 and up for the screen rows as a ring
// that starts at `u.ring.x`. A scroll moves the ring instead of the quads.

struct Uniforms {
    // xy: surface size in pixels.
    viewport: vec4<f32>,
    // Block cursor rectangle in pixels (min xy, max xy). Text inside uses cursor_text.
    cursor_rect: vec4<f32>,
    cursor_text: vec4<f32>,
    // Top padding, cell height, smooth scroll offset, left padding.
    grid: vec4<f32>,
    // Ring position of row 0, number of rows, clock in milliseconds (mod 65536),
    // and how long glyphs fade in.
    ring: vec4<u32>,
};

@group(0) @binding(0) var<uniform> u: Uniforms;
@group(0) @binding(1) var mask_atlas: texture_2d<f32>;
@group(0) @binding(2) var color_atlas: texture_2d<f32>;

const KIND_SOLID: u32 = 0u;
const KIND_MASK: u32 = 1u;
const KIND_COLOR: u32 = 2u;
const KIND_CURLY: u32 = 3u;
const KIND_ROUNDED: u32 = 4u;
const KIND_GLOW: u32 = 5u;
const KIND_FADE: u32 = 6u;
const KIND_DASHED: u32 = 7u;
// Internal vertex-to-fragment fast path: KIND_MASK with cursor overlap already resolved.
const KIND_MASK_RESOLVED: u32 = 8u;

struct Instance {
    @location(0) pos: vec2<f32>,
    @location(1) size: vec2<f32>,
    // Packed per-kind parameters (atlas origin, fixed-point decoration metrics, or f32 radius).
    @location(2) params: u32,
    @location(3) color: vec4<f32>,
    // Bits 0..4: kind, bits 4..16: slot, bits 16..32: born clock (0 = no fade).
    @location(4) kind_slot_born: u32,
};

struct VertexOut {
    @builtin(position) position: vec4<f32>,
    // Per-kind interpolated coordinate: atlas texel uv, local quad position, or ramp/fade.
    @location(0) coord: vec2<f32>,
    @location(1) @interpolate(flat) color: vec4<f32>,
    // Per-kind flat float parameters (box half-size, period/amplitude, thickness/glow, dash/period).
    @location(2) @interpolate(flat) extra: vec2<f32>,
    @location(3) @interpolate(flat) kind: u32,
    @location(4) @interpolate(flat) params: u32,
};

@vertex
fn vs_main(@builtin(vertex_index) index: u32, inst: Instance) -> VertexOut {
    // Triangle strip corners: (0,0) (1,0) (0,1) (1,1).
    let corner = vec2<f32>(f32(index & 1u), f32((index >> 1u) & 1u));
    let raw_kind = inst.kind_slot_born & 0xfu;
    let slot = (inst.kind_slot_born >> 4u) & 0xfffu;
    let born = inst.kind_slot_born >> 16u;

    var pos = inst.pos;
    if slot == 1u {
        pos.x += u.grid.w;
        pos.y += (u.grid.x + u.grid.z) - u.grid.y;
    } else if slot >= 2u {
        pos.x += u.grid.w;
        let raw = (slot - 2u) + u.ring.y - u.ring.x;
        let row = f32(select(raw, raw - u.ring.y, raw >= u.ring.y));
        pos.y += (u.grid.x + row * u.grid.y) + u.grid.z;
    }
    let pixel = pos + corner * inst.size;
    let ndc = pixel / u.viewport.xy * vec2<f32>(2.0, -2.0) + vec2<f32>(-1.0, 1.0);

    var fade = 1.0;
    if born != 0u && u.ring.w != 0u {
        // 16-bit wrapping subtraction: clock mod 65536 ms.
        let age = (u.ring.z - born) & 0xffffu;
        let t = clamp(f32(age) / f32(u.ring.w), 0.0, 1.0);
        // Eased out: most of the glyph shows early, the rest settles in.
        fade = 1.0 - (1.0 - t) * (1.0 - t);
    }

    var out: VertexOut;
    out.position = vec4<f32>(ndc, 0.0, 1.0);
    out.coord = corner * inst.size;
    out.color = inst.color;
    out.extra = vec2<f32>(0.0, 0.0);
    out.kind = raw_kind;
    out.params = inst.params;

    switch raw_kind {
        case KIND_MASK: {
            let origin = vec2<f32>(f32(inst.params & 0xffffu), f32(inst.params >> 16u));
            out.coord = origin + corner * inst.size;
            let qmax = pos + inst.size;
            let outside = qmax.x <= u.cursor_rect.x || pos.x >= u.cursor_rect.z
                || qmax.y <= u.cursor_rect.y || pos.y >= u.cursor_rect.w;
            if outside {
                out.kind = KIND_MASK_RESOLVED;
                out.color.a = inst.color.a * fade;
            } else {
                let inside = pos.x >= u.cursor_rect.x && qmax.x <= u.cursor_rect.z
                    && pos.y >= u.cursor_rect.y && qmax.y <= u.cursor_rect.w;
                if inside {
                    out.kind = KIND_MASK_RESOLVED;
                    out.color = vec4<f32>(u.cursor_text.rgb, u.cursor_text.a * fade);
                } else {
                    // Straddles cursor boundary: pass fade in extra.x for per-fragment test.
                    out.extra.x = fade;
                }
            }
        }
        case KIND_COLOR: {
            let origin = vec2<f32>(f32(inst.params & 0xffffu), f32(inst.params >> 16u));
            out.coord = origin + corner * inst.size;
            out.color.a = fade;
        }
        case KIND_CURLY: {
            let period = max(f32(inst.params & 0xfffu) / 16.0, 1.0);
            let amplitude = f32((inst.params >> 12u) & 0x3ffu) / 16.0;
            let thickness = max(f32(inst.params >> 22u) / 16.0, 1.0);
            out.coord = vec2<f32>(corner.x * inst.size.x, (corner.y - 0.5) * inst.size.y);
            out.extra = vec2<f32>(period, amplitude);
            out.params = bitcast<u32>(thickness);
        }
        case KIND_ROUNDED: {
            out.coord = (corner - vec2<f32>(0.5, 0.5)) * inst.size;
            out.extra = inst.size * 0.5;
        }
        case KIND_GLOW: {
            let left_b = f32(inst.params & 0xffu) / 255.0;
            let right_b = f32((inst.params >> 8u) & 0xffu) / 255.0;
            let thickness = max(f32(inst.params >> 16u) / 16.0, 1.0);
            let glow = max(inst.size.y - thickness, 1.0);
            out.coord = vec2<f32>(mix(left_b, right_b, corner.x), corner.y * inst.size.y);
            out.extra = vec2<f32>(thickness, glow);
        }
        case KIND_FADE: {
            let from_s = f32(inst.params & 0xffffu) / 65535.0;
            let to_s = f32(inst.params >> 16u) / 65535.0;
            out.coord = vec2<f32>(0.0, mix(from_s, to_s, corner.y));
        }
        case KIND_DASHED: {
            let dash = f32(inst.params & 0xffffu) / 16.0;
            let period = max(f32(inst.params >> 16u) / 16.0, 1.0);
            out.extra = vec2<f32>(dash, period);
        }
        default: {}
    }
    return out;
}

@fragment
fn fs_main(v: VertexOut) -> @location(0) vec4<f32> {
    switch v.kind {
        case KIND_MASK_RESOLVED: {
            let coverage = textureLoad(mask_atlas, vec2<i32>(v.coord), 0).r;
            let a = coverage * v.color.a;
            return vec4<f32>(v.color.rgb * a, a);
        }
        case KIND_MASK: {
            let coverage = textureLoad(mask_atlas, vec2<i32>(v.coord), 0).r;
            var color = v.color;
            let p = v.position.xy;
            if all(p >= u.cursor_rect.xy) && all(p < u.cursor_rect.zw) {
                color = u.cursor_text;
            }
            let a = coverage * color.a * v.extra.x;
            return vec4<f32>(color.rgb * a, a);
        }
        case KIND_CURLY: {
            let period = v.extra.x;
            let amplitude = v.extra.y;
            let thickness = bitcast<f32>(v.params);
            let angle = v.position.x * 6.2831853 / period;
            let wave = amplitude * sin(angle);
            let slope = amplitude * 6.2831853 / period * cos(angle);
            let distance = abs(v.coord.y - wave) / sqrt(1.0 + slope * slope);
            let a = clamp(thickness * 0.5 + 0.5 - distance, 0.0, 1.0) * v.color.a;
            return vec4<f32>(v.color.rgb * a, a);
        }
        case KIND_ROUNDED: {
            let radius = bitcast<f32>(v.params);
            let q = abs(v.coord) - v.extra + vec2<f32>(radius);
            let distance = length(max(q, vec2<f32>(0.0))) + min(max(q.x, q.y), 0.0) - radius;
            let a = clamp(0.5 - distance, 0.0, 1.0) * v.color.a;
            return vec4<f32>(v.color.rgb * a, a);
        }
        case KIND_GLOW: {
            let thickness = v.extra.x;
            let glow_h = v.extra.y;
            let line = clamp(thickness + 0.5 - v.coord.y, 0.0, 1.0);
            let below = clamp((v.coord.y - thickness) / glow_h, 0.0, 1.0);
            let glow = exp(-4.0 * below) * (1.0 - below) * 0.5;
            let ramp = clamp(v.coord.x, 0.0, 1.0);
            let a = clamp(line + glow, 0.0, 1.0) * ramp * ramp * v.color.a;
            let rgb = mix(v.color.rgb, vec3<f32>(1.0), line * ramp * 0.4);
            return vec4<f32>(rgb * a, a);
        }
        case KIND_FADE: {
            let t = clamp(v.coord.y, 0.0, 1.0);
            let a = t * t * (3.0 - 2.0 * t) * v.color.a;
            return vec4<f32>(v.color.rgb * a, a);
        }
        case KIND_DASHED: {
            let dash = v.extra.x;
            let period = v.extra.y;
            let phase = v.coord.x - floor(v.coord.x / period) * period;
            let a = select(0.0, v.color.a, phase < dash);
            return vec4<f32>(v.color.rgb * a, a);
        }
        case KIND_COLOR: {
            let texel = textureLoad(color_atlas, vec2<i32>(v.coord), 0);
            let a = texel.a * v.color.a;
            return vec4<f32>(texel.rgb * a, a);
        }
        default: {
            return vec4<f32>(v.color.rgb * v.color.a, v.color.a);
        }
    }
}
