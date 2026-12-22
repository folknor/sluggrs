// Bitmap quad shader for raster glyph fallback (emoji, bitmap fonts).
// Shares the Params uniform layout with sluggrs (group 0).

struct Params {
    screen_size: vec2<f32>,
    scroll_offset: vec2<f32>,
}

@group(0) @binding(0) var<uniform> params: Params;
@group(1) @binding(0) var atlas_tex: texture_2d<f32>;

// Fractional positions are multiples of 1/256 pixel. Scale by the reciprocal:
// WGSL does not promise an exact division, even by a power of two.
const STEPS: f32 = 256.0;
const STEP: f32 = 0.00390625;

struct Instance {
    @location(0) placement: vec2<i32>,
    @location(1) size: vec2<u32>,
    @location(2) atlas_origin: vec2<u32>,
    @location(3) color: vec4<f32>,
    @location(4) depth: f32,
}

struct VsOut {
    @builtin(position) pos: vec4<f32>,
    // Offset from the quad's top left corner.
    @location(0) local: vec2<f32>,
    @location(1) @interpolate(flat) phase: vec2<f32>,
    @location(2) @interpolate(flat) size: vec2<i32>,
    @location(3) @interpolate(flat) atlas_origin: vec2<i32>,
    @location(4) @interpolate(flat) color: vec4<f32>,
}

@vertex
fn vs_main(inst: Instance, @builtin(vertex_index) vid: u32) -> VsOut {
    // Must match split_scroll in raster_text.rs, which culls with it.
    let steps = round(params.scroll_offset * STEPS);
    let whole = floor(steps * STEP);
    let phase = (steps - whole * STEPS) * STEP;

    // A fractional position spills onto one more pixel. Covering whole
    // pixels leaves edge attenuation to the filter, also under MSAA.
    let size = vec2<i32>(inst.size);
    let extent = size + select(vec2<i32>(0), vec2<i32>(1), phase > vec2<f32>(0.0));
    let corner = vec2<i32>(i32(vid & 1u), i32((vid >> 1u) & 1u)) * extent;
    let screen = vec2<f32>(inst.placement + vec2<i32>(whole) + corner);
    let ndc = vec2<f32>(
        screen.x / params.screen_size.x * 2.0 - 1.0,
        -(screen.y / params.screen_size.y * 2.0 - 1.0),
    );

    var out: VsOut;
    out.pos = vec4<f32>(ndc, inst.depth, 1.0);
    out.local = vec2<f32>(corner);
    out.phase = phase;
    out.size = size;
    out.atlas_origin = vec2<i32>(inst.atlas_origin);
    out.color = inst.color;
    return out;
}

// The bitmap is transparent outside its own texels, wherever it is packed.
fn texel(p: vec2<i32>, size: vec2<i32>, origin: vec2<i32>) -> vec4<f32> {
    if any(p < vec2<i32>(0)) || any(p >= size) {
        return vec4<f32>(0.0);
    }
    return textureLoad(atlas_tex, origin + p, 0);
}

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    // Filter by hand. The atlas position only selects texels here, so it
    // cannot affect the weights as it would in a normalized coordinate.
    // Rounding absorbs interpolation error when a renderer pixel is one
    // framebuffer pixel, making whole-pixel positions hit single texels.
    let sample = round((in.local - in.phase - 0.5) * STEPS) * STEP;
    let base = floor(sample);
    let weight = sample - base;
    let p = vec2<i32>(base);
    // Without fractional scroll or scaling, no pixel needs its neighbors.
    if all(weight == vec2<f32>(0.0)) {
        return texel(p, in.size, in.atlas_origin) * in.color;
    }
    let top = mix(
        texel(p, in.size, in.atlas_origin),
        texel(p + vec2<i32>(1, 0), in.size, in.atlas_origin),
        weight.x,
    );
    let bottom = mix(
        texel(p + vec2<i32>(0, 1), in.size, in.atlas_origin),
        texel(p + vec2<i32>(1, 1), in.size, in.atlas_origin),
        weight.x,
    );
    // Texels are premultiplied alpha (color emoji) or expanded masks
    // (white * alpha). The color tints masks and fades color glyphs.
    return mix(top, bottom, weight.y) * in.color;
}
