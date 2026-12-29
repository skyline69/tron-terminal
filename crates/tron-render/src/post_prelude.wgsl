// tron post-processing prelude. User shaders are appended below and must define:
//
//     fn shade(uv: vec2<f32>, frag_coord: vec2<f32>) -> vec4<f32>
//
// `uv` runs from (0, 0) at the top left to (1, 1). `frag_coord` is in pixels.
// Read the rendered terminal with `terminal(uv)`, a blurred copy with
// `terminal_blur(uv, radius)` and the final output of the previous frame with
// `previous(uv)`. Output premultiplied alpha.
//
// Alpha: many shaders are written for opaque windows and return alpha 1. The
// output alpha is kept at most at the input's alpha, rising above it only as far
// as the brightest color channel needs, so a translucent window stays translucent
// while a shader runs.
//
// Redraws: shaders that read `tron.time` or `tron.frame` redraw every frame.
// Shaders that read `tron.cursor_change_time` or `tron.previous_cursor` redraw
// after each cursor move for the seconds they declare with
//
//     const TRON_CURSOR_DURATION: f32 = 0.2;
//
// or for one second without it. The shader's image must not change after that.
// Shaders that read `tron.progress` or `tron.progress_state` redraw while a
// program reports progress, at `[shader] fps`. Their image must not change while
// no progress shows.

struct TronUniforms {
    // Surface size in pixels.
    resolution: vec2<f32>,
    // Seconds since tron started.
    time: f32,
    // Frames rendered since the shader chain was loaded.
    frame: u32,
    // Cursor rectangle in pixels: x, y, width, height. Zero size when hidden.
    cursor: vec4<f32>,
    // Cell size in pixels.
    cell_size: vec2<f32>,
    // 1.0 when the window has focus.
    focused: f32,
    _padding: f32,
    // Background color, premultiplied.
    background: vec4<f32>,
    // Cursor rectangle before the last cursor change, same format as `cursor`.
    previous_cursor: vec4<f32>,
    // Value of `time` when the cursor rectangle last changed.
    cursor_change_time: f32,
    // Startup screen scene and parameters. Zero for user shaders.
    scene: u32,
    // Progress a program reports with OSC 9;4, from 0 to 1.
    progress: f32,
    // 0 no progress, 1 running, 2 failed, 3 running for an unknown time, 4 paused.
    progress_state: u32,
    params: vec4<f32>,
};

@group(0) @binding(0) var<uniform> tron: TronUniforms;
@group(0) @binding(1) var terminal_texture: texture_2d<f32>;
@group(0) @binding(2) var terminal_sampler: sampler;
@group(0) @binding(3) var previous_texture: texture_2d<f32>;

fn terminal(uv: vec2<f32>) -> vec4<f32> {
    return textureSampleLevel(terminal_texture, terminal_sampler, uv, 0.0);
}

// The terminal blurred over about `radius` pixels, at least two. It samples
// smaller copies of the terminal, made once per frame for shaders that call it, so
// a wide glow costs a few samples instead of a loop over the neighborhood.
//
// A shader that defines `fn blur_source(color: vec4<f32>) -> vec4<f32>` blurs what
// it returns for each pixel instead, like only the bright parts for a bloom.
fn terminal_blur(uv: vec2<f32>, radius: f32) -> vec4<f32> {
    let levels = f32(textureNumLevels(terminal_texture));
    let lod = clamp(log2(max(radius, 2.0)), 1.0, max(levels - 1.0, 1.0));
    let offset = 0.5 * pow(2.0, lod) / vec2<f32>(textureDimensions(terminal_texture));
    return (textureSampleLevel(terminal_texture, terminal_sampler, uv + offset, lod)
        + textureSampleLevel(terminal_texture, terminal_sampler, uv - offset, lod)
        + textureSampleLevel(terminal_texture, terminal_sampler, uv + vec2<f32>(offset.x, -offset.y), lod)
        + textureSampleLevel(terminal_texture, terminal_sampler, uv + vec2<f32>(-offset.x, offset.y), lod)) * 0.25;
}

// The final image of the previous frame, after all shaders. Transparent on the
// first frame and after a resize.
fn previous(uv: vec2<f32>) -> vec4<f32> {
    return textureSampleLevel(previous_texture, terminal_sampler, uv, 0.0);
}

struct TronVertexOut {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn tron_vs(@builtin(vertex_index) index: u32) -> TronVertexOut {
    // One triangle covering the screen.
    let uv = vec2<f32>(f32((index << 1u) & 2u), f32(index & 2u));
    var out: TronVertexOut;
    out.position = vec4<f32>(uv * vec2<f32>(2.0, -2.0) + vec2<f32>(-1.0, 1.0), 0.0, 1.0);
    out.uv = uv;
    return out;
}

@fragment
fn tron_fs(v: TronVertexOut) -> @location(0) vec4<f32> {
    let color = shade(v.uv, v.position.xy);
    var alpha = min(color.a, 1.0);
    if tron.background.a < 1.0 {
        let input = terminal(v.uv).a;
        alpha = min(color.a, max(input, max(color.r, max(color.g, color.b))));
    }
    return vec4<f32>(min(color.rgb, vec3<f32>(alpha)), alpha);
}

// ---- user shader ----
