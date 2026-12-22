/*
Portions derived from the Slug HLSL reference shaders.

MIT License

Copyright (c) 2017 Eric Lengyel

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
*/

// Core vector fill shader for axis-aligned screen-space glyph instances.
// The vertex stage pads each quad by half a framebuffer pixel, plus the
// outer sample offset when small-size supersampling is active.
// Transform-aware dilation would require extending the current instance ABI.

struct Params {
    screen_size: vec2<f32>,
    scroll_offset: vec2<f32>,
    flags: u32,       // bit 0: small-size supersampling and mono stem darkening
    enhanced_contrast: f32,
    gamma_ratios: vec4<f32>,
}

@group(0) @binding(0) var<uniform> params: Params;
const INV_UNITS: f32 = 0.25; // 1.0 / 4.0 units_per_em
// Universal per-glyph header size in packed texels. Must match
// GLYPH_HEADER_TEXELS in atlas.rs (and the demo's standalone copy).
// Layout: em_rect (2 texels raw f32), band_transform (2 texels raw f32),
// packed band maxima + reserved (1 texel).
const GLYPH_HEADER_TEXELS: u32 = 5u;
// Packed storage: each i32 holds two i16 values. A logical "texel" of 4 i16
// values occupies 2 consecutive i32 elements. Texel addressing: element index
// = texel_offset * 2. Halves bandwidth vs the old array<vec4<i32>> layout.
@group(1) @binding(0) var<storage, read> atlas: array<i32>;

/// Unpack two signed i16 values from a packed i32: low 16 bits, high 16 bits.
fn unpack_lo(v: i32) -> i32 { return (v << 16) >> 16; }
fn unpack_hi(v: i32) -> i32 { return v >> 16; }

/// Read a packed texel (4 i16 values) from 2 consecutive i32 elements.
fn read_texel(idx: u32) -> vec4<i32> {
    let base = idx * 2u;
    let ab = atlas[base];
    let cd = atlas[base + 1u];
    return vec4<i32>(unpack_lo(ab), unpack_hi(ab), unpack_lo(cd), unpack_hi(cd));
}

// Curve endpoints and band counts occupy just the first word of a texel.
fn read_pair(idx: u32) -> vec2<i32> {
    let ab = atlas[idx * 2u];
    return vec2<i32>(unpack_lo(ab), unpack_hi(ab));
}

/// Read a raw i32 directly from the flat buffer (for unpacked color data).
fn read_raw(idx: u32) -> i32 { return atlas[idx]; }

/// Read 4 raw (non-packed) i32 values as a vec4.
/// Color commands and data are stored unpacked: each old "texel" of 4 i32
/// values occupies 4 consecutive slots in the flat buffer (2 packed texels).
fn read_raw4(base: u32) -> vec4<i32> {
    return vec4<i32>(atlas[base], atlas[base + 1u], atlas[base + 2u], atlas[base + 3u]);
}

// Per-instance data for a glyph
struct GlyphInstance {
    // Screen-space position and size of the glyph quad
    @location(0) screen_rect: vec4<f32>,     // x, y, width, height
    @location(1) color: vec4<f32>,
    @location(2) glyph: vec2<u32>, // header offset, command texel count
    @location(3) depth_ppem: vec2<f32>,
    @location(4) clip: vec4<f32>,
}

struct VertexOutput {
    @builtin(position) position: vec4<f32>,
    @location(0) color: vec4<f32>,
    @location(1) texcoord: vec2<f32>,               // em-space coordinates
    @location(2) @interpolate(flat) banding: vec4<f32>,
    @location(3) @interpolate(flat) glyph: vec4<i32>,
    @location(4) @interpolate(flat) pixels_per_em: vec2<f32>,
    @location(5) @interpolate(flat) clip: vec4<f32>,
}

// A filtered tap reaches half a pixel beyond its sample location.
// Keep the outer taps inside the quad as well as the centre sample.
const SMALL_TAP_OFFSET = 1.0 / 3.0;

fn small_size_aa(ppem: f32) -> bool {
    return (params.flags & 1u) != 0u && ppem < 16.0;
}

fn fill_padding(ppem: f32) -> f32 {
    return select(0.5, 0.5 + SMALL_TAP_OFFSET, small_size_aa(ppem));
}

// Extend the same affine map over the padding of every glyph quad.
// The scale comes from the actual extent even for stems narrower than
// one pixel. Clamping it to a pixel changes fwidth as padding changes.
fn glyph_texcoord(
    em_rect: vec4<f32>, screen_size: vec2<f32>, corner: vec2<f32>, dilation: f32,
) -> vec2<f32> {
    let base = vec2<f32>(
        mix(em_rect.x, em_rect.z, corner.x),
        mix(em_rect.w, em_rect.y, corner.y),
    );
    let em_size = em_rect.zw - em_rect.xy;
    let ems_per_pixel = em_size / max(screen_size, vec2<f32>(1.0 / 65536.0));
    let normal = corner * 2.0 - 1.0;
    return base + vec2<f32>(normal.x, -normal.y) * ems_per_pixel * dilation;
}

@vertex
fn vs_main(instance: GlyphInstance, @builtin(vertex_index) vid: u32) -> VertexOutput {
    var output: VertexOutput;

    // Generate quad corners from vertex index (0..3 as triangle strip)
    let corner = vec2<f32>(
        f32(vid & 1u),        // 0, 1, 0, 1
        f32((vid >> 1u) & 1u) // 0, 0, 1, 1
    );

    // Outward normal for this corner: (-1,-1), (1,-1), (-1,1), (1,1)
    let normal = corner * 2.0 - 1.0;

    // Undilated screen-space position
    let base_pos = instance.screen_rect.xy + corner * instance.screen_rect.zw;

    let dilation = fill_padding(instance.depth_ppem.y);
    let screen_pos = base_pos + params.scroll_offset + normal * dilation;

    // Convert to NDC: [0, screen_size] → [-1, 1], flip Y
    let ndc = vec2<f32>(
        screen_pos.x / params.screen_size.x * 2.0 - 1.0,
        -(screen_pos.y / params.screen_size.y * 2.0 - 1.0),
    );

    output.position = vec4<f32>(ndc, instance.depth_ppem.x, 1.0);

    let header_raw = instance.glyph.x * 2u;
    let em_rect = vec4<f32>(
        bitcast<f32>(atlas[header_raw]), bitcast<f32>(atlas[header_raw + 1u]),
        bitcast<f32>(atlas[header_raw + 2u]), bitcast<f32>(atlas[header_raw + 3u]),
    );
    let band_transform = vec4<f32>(
        bitcast<f32>(atlas[header_raw + 4u]), bitcast<f32>(atlas[header_raw + 5u]),
        bitcast<f32>(atlas[header_raw + 6u]), bitcast<f32>(atlas[header_raw + 7u]),
    );
    let band_max = read_pair(instance.glyph.x + GLYPH_HEADER_TEXELS - 1u);

    output.texcoord = glyph_texcoord(em_rect, instance.screen_rect.zw, corner, dilation);
    output.banding = band_transform;
    output.glyph = vec4<i32>(
        i32(instance.glyph.x + GLYPH_HEADER_TEXELS),
        band_max.x,
        band_max.y,
        i32(instance.glyph.y),
    );
    output.color = instance.color;
    output.pixels_per_em = vec2<f32>(instance.depth_ppem.y, instance.depth_ppem.y);

    output.clip = instance.clip;
    return output;
}

// --- Fragment shader: full Slug curve evaluation ---

fn calc_root_code(y1: f32, y2: f32, y3: f32) -> u32 {
    // Comparison-based sign extraction. The Slug reference uses
    // bitcast(y) >> 31 (sign bit extraction) which is faster on NVIDIA
    // but treats -0.0 as negative. On Intel Arc, intermediate calculations
    // can produce -0.0 where NVIDIA produces +0.0, causing wrong root
    // eligibility and rendering artifacts (unfilled regions). The select()
    // version handles -0.0 correctly per IEEE 754 (not less than zero).
    let s1 = select(0u, 1u, y1 < 0.0);
    let s2 = select(0u, 1u, y2 < 0.0);
    let s3 = select(0u, 1u, y3 < 0.0);
    let shift = s1 | (s2 << 1u) | (s3 << 2u);
    return (0x2E74u >> shift) & 0x0101u;
}

fn solve_horiz_poly(a: vec2<f32>, b: vec2<f32>, p1: vec2<f32>) -> vec2<f32> {
    let ra = 1.0 / a.y;
    let rb = 0.5 / b.y;
    let d = sqrt(max(b.y * b.y - a.y * p1.y, 0.0));
    var t1 = (b.y - d) * ra;
    var t2 = (b.y + d) * ra;

    if a.y == 0.0 {
        let lin = p1.y * rb;
        t1 = lin;
        t2 = lin;
    }

    return vec2<f32>(
        (a.x * t1 - b.x * 2.0) * t1 + p1.x,
        (a.x * t2 - b.x * 2.0) * t2 + p1.x,
    );
}

fn solve_vert_poly(a: vec2<f32>, b: vec2<f32>, p1: vec2<f32>) -> vec2<f32> {
    let ra = 1.0 / a.x;
    let rb = 0.5 / b.x;
    let d = sqrt(max(b.x * b.x - a.x * p1.x, 0.0));
    var t1 = (b.x - d) * ra;
    var t2 = (b.x + d) * ra;

    if a.x == 0.0 {
        let lin = p1.x * rb;
        t1 = lin;
        t2 = lin;
    }

    return vec2<f32>(
        (a.y * t1 - b.y * 2.0) * t1 + p1.y,
        (a.y * t2 - b.y * 2.0) * t2 + p1.y,
    );
}

/// Decode an i16-stored offset: recover the original u16 value via mask.
fn decode_offset(v: i32) -> u32 {
    return u32(v) & 0xFFFFu;
}

/// Evaluate Slug coverage at a single sample point.
fn render_single(
    render_coord: vec2<f32>,
    pixels_per_em: vec2<f32>,
    band_transform: vec4<f32>,
    glyph_base: u32,
    band_max: vec2<i32>,
) -> f32 {
    let render_coord_q = render_coord * 4.0;
    let band_index = clamp(
        vec2<i32>(render_coord * band_transform.xy + band_transform.zw),
        vec2<i32>(0, 0),
        band_max,
    );

    // --- Horizontal ray casting (direction-aware) ---
    var xcov = 0.0;
    var xwgt = 0.0;

    let hband_data = read_texel(glyph_base + u32(band_index.y));
    let h_split = f32(hband_data.w) * INV_UNITS;
    let h_left_ray = render_coord.x < h_split;
    let h_data_offset = decode_offset(select(hband_data.y, hband_data.z, h_left_ray));

    for (var ci = 0u; ci < u32(hband_data.x); ci++) {
        let curve_ref = read_texel(glyph_base + h_data_offset + ci);
        let wq = (f32(curve_ref.w) * INV_UNITS - render_coord.x) * pixels_per_em.x;
        if h_left_ray {
            if wq > 0.5 { break; }
        } else {
            if wq < -0.5 { break; }
        }
        if f32(curve_ref.y) > render_coord_q.y || f32(curve_ref.z) < render_coord_q.y { continue; }
        let curve_offset = decode_offset(curve_ref.x);
        let raw12 = read_texel(glyph_base + curve_offset);
        let raw3 = read_pair(glyph_base + curve_offset + 1u);
        let q12 = vec4<f32>(raw12) * INV_UNITS;
        let q3 = vec2<f32>(raw3) * INV_UNITS;
        let p12 = q12 - vec4<f32>(render_coord, render_coord);
        let p3 = q3 - render_coord;

        let code = calc_root_code(p12.y, p12.w, p3.y);
        if code != 0u {
            let a = q12.xy - q12.zw * 2.0 + q3;
            let b = q12.xy - q12.zw;
            let r = solve_horiz_poly(a, b, p12.xy) * pixels_per_em.x;

            if (code & 1u) != 0u {
                let cov = select(r.x + 0.5, 0.5 - r.x, h_left_ray);
                xcov += clamp(cov, 0.0, 1.0);
                xwgt = max(xwgt, clamp(1.0 - abs(r.x) * 2.0, 0.0, 1.0));
            }
            if code > 1u {
                let cov = select(r.y + 0.5, 0.5 - r.y, h_left_ray);
                xcov -= clamp(cov, 0.0, 1.0);
                xwgt = max(xwgt, clamp(1.0 - abs(r.y) * 2.0, 0.0, 1.0));
            }
        }
    }

    // --- Vertical ray casting (direction-aware) ---
    var ycov = 0.0;
    var ywgt = 0.0;

    let vband_data = read_texel(glyph_base + u32(band_max.y + 1 + band_index.x));
    let v_split = f32(vband_data.w) * INV_UNITS;
    let v_left_ray = render_coord.y < v_split;
    let v_data_offset = decode_offset(select(vband_data.y, vband_data.z, v_left_ray));

    for (var ci = 0u; ci < u32(vband_data.x); ci++) {
        let curve_ref = read_texel(glyph_base + v_data_offset + ci);
        let wq = (f32(curve_ref.w) * INV_UNITS - render_coord.y) * pixels_per_em.y;
        if v_left_ray {
            if wq > 0.5 { break; }
        } else {
            if wq < -0.5 { break; }
        }
        if f32(curve_ref.y) > render_coord_q.x || f32(curve_ref.z) < render_coord_q.x { continue; }
        let curve_offset = decode_offset(curve_ref.x);
        let raw12 = read_texel(glyph_base + curve_offset);
        let raw3 = read_pair(glyph_base + curve_offset + 1u);
        let q12 = vec4<f32>(raw12) * INV_UNITS;
        let q3 = vec2<f32>(raw3) * INV_UNITS;
        let p12 = q12 - vec4<f32>(render_coord, render_coord);
        let p3 = q3 - render_coord;

        let code = calc_root_code(p12.x, p12.z, p3.x);
        if code != 0u {
            let a = q12.xy - q12.zw * 2.0 + q3;
            let b = q12.xy - q12.zw;
            let r = solve_vert_poly(a, b, p12.xy) * pixels_per_em.y;

            if (code & 1u) != 0u {
                let cov = select(r.x + 0.5, 0.5 - r.x, v_left_ray);
                ycov -= clamp(cov, 0.0, 1.0);
                ywgt = max(ywgt, clamp(1.0 - abs(r.x) * 2.0, 0.0, 1.0));
            }
            if code > 1u {
                let cov = select(r.y + 0.5, 0.5 - r.y, v_left_ray);
                ycov += clamp(cov, 0.0, 1.0);
                ywgt = max(ywgt, clamp(1.0 - abs(r.y) * 2.0, 0.0, 1.0));
            }
        }
    }

    // Reversing a ray reverses its signed winding on a closed contour.
    // Give both axes the same orientation before combining partial coverage.
    xcov = select(xcov, -xcov, h_left_ray);
    ycov = select(ycov, -ycov, v_left_ray);

    // Combine coverage (original Slug formula)
    let combined = abs(xcov * xwgt + ycov * ywgt) / max(xwgt + ywgt, 1.0 / 65536.0);
    let fallback = min(abs(xcov), abs(ycov));
    return clamp(max(combined, fallback), 0.0, 1.0);
}

/// Stem darkening: thicken thin stems at small sizes.
/// Gamma curve with brightness-dependent exponent, no-op above 48ppem.
fn darken(coverage: f32, brightness: f32, ppem: f32) -> f32 {
    return pow(coverage,
        mix(pow(2.0, brightness - 0.5), 1.0, smoothstep(8.0, 48.0, ppem)));
}

// ── COLRv1 color glyph support ──────────────────────────────────────────

// Command opcodes (must match CMD_* constants in outline.rs)
const CMD_PUSH_GROUP: i32 = 1;
const CMD_DRAW_SOLID: i32 = 2;
const CMD_DRAW_GRADIENT: i32 = 3;
const CMD_POP_GROUP: i32 = 4;

// Read a fixed-point value from two i16-in-i32 fields (integer + fractional).
fn read_fixed(integer: i32, fractional: i32) -> f32 {
    return f32(integer) + f32(fractional) / f32(1 << 15);
}

// Unpack RGBA from two packed i32 values [R_G, B_A].
fn unpack_color(rg: i32, ba: i32, foreground: vec3<f32>) -> vec4<f32> {
    let rgu = u32(rg) & 0xFFFFu;
    let bau = u32(ba) & 0xFFFFu;
    let color = vec4<f32>(
        f32(rgu >> 8u) / 255.0,
        f32(rgu & 0xFFu) / 255.0,
        f32(bau >> 8u) / 255.0,
        f32(bau & 0xFFu) / 255.0,
    );
    if (rg & 0x10000) != 0 { return vec4<f32>(foreground, color.a); }
    if (params.flags & 2u) != 0u {
        let rgb = color.rgb;
        let linear = select(rgb / 12.92, pow((rgb + 0.055) / 1.055, vec3<f32>(2.4)), rgb > vec3<f32>(0.04045));
        return vec4<f32>(linear, color.a);
    }
    return color;
}

fn filtered_coverage(
    coord: vec2<f32>, pixels_per_em: vec2<f32>, band_transform: vec4<f32>,
    base: u32, band_max: vec2<i32>, ems_per_pixel: vec2<f32>, ppem: f32,
) -> f32 {
    let supersample = small_size_aa(ppem);
    // Below the blend interval only the four offset taps contribute.
    var center = 0.0;
    if !supersample || ppem > 8.0 {
        center = render_single(coord, pixels_per_em, band_transform, base, band_max);
    }
    if !supersample {
        return center;
    }
    let d = ems_per_pixel * SMALL_TAP_OFFSET;
    let taps = 0.25 * (
        render_single(coord + vec2<f32>(-d.x, -d.y), pixels_per_em, band_transform, base, band_max) +
        render_single(coord + vec2<f32>( d.x, -d.y), pixels_per_em, band_transform, base, band_max) +
        render_single(coord + vec2<f32>(-d.x,  d.y), pixels_per_em, band_transform, base, band_max) +
        render_single(coord + vec2<f32>( d.x,  d.y), pixels_per_em, band_transform, base, band_max)
    );
    return mix(center, taps, 1.0 - smoothstep(8.0, 16.0, ppem));
}

// Evaluate coverage for a sub-glyph whose header is at blob_base + sub_offset.
// Sub-glyph header layout (3 packed texels = 6 i32 slots):
//   texel 0: band_max_x, band_max_y (packed i16 pair) + padding
//   texels 1-2: band_transform (4 raw i32, bitcast f32)
fn render_sub_glyph(
    render_coord: vec2<f32>,
    pixels_per_em: vec2<f32>,
    blob_base: u32,
    sub_offset: u32,
    ems_per_pixel: vec2<f32>,
    ppem: f32,
) -> f32 {
    let header_base = blob_base + sub_offset;
    let band_max = read_pair(header_base);
    // band_transform is 4 raw i32 values at i32 indices (header_base + 1) * 2 + 2
    // They span texels 1-2 as raw (non-packed) i32 data.
    let raw_base = header_base * 2u + 2u; // skip texel 0 (2 i32s)
    let band_transform = vec4<f32>(
        bitcast<f32>(read_raw(raw_base)),
        bitcast<f32>(read_raw(raw_base + 1u)),
        bitcast<f32>(read_raw(raw_base + 2u)),
        bitcast<f32>(read_raw(raw_base + 3u)),
    );
    // Sub-glyph band+curve data starts right after the 3-texel header
    let sub_glyph_base = header_base + 3u;
    return filtered_coverage(render_coord, pixels_per_em, band_transform, sub_glyph_base, band_max, ems_per_pixel, ppem);
}

// Porter-Duff and blend mode compositing.
// mode values match skrifa::color::CompositeMode enum order.
fn composite_colors(src: vec4<f32>, dst: vec4<f32>, mode: i32) -> vec4<f32> {
    // All inputs/outputs are premultiplied alpha.
    let sa = src.a;
    let da = dst.a;
    switch mode {
        // 0: Clear
        case 0: { return vec4<f32>(0.0); }
        // 1: Source
        case 1: { return src; }
        // 2: Destination
        case 2: { return dst; }
        // 3: SourceOver (default)
        case 3: { return src + dst * (1.0 - sa); }
        // 4: DestinationOver
        case 4: { return dst + src * (1.0 - da); }
        // 5: SourceIn
        case 5: { return src * da; }
        // 6: DestinationIn
        case 6: { return dst * sa; }
        // 7: SourceOut
        case 7: { return src * (1.0 - da); }
        // 8: DestinationOut
        case 8: { return dst * (1.0 - sa); }
        // 9: SourceAtop
        case 9: { return src * da + dst * (1.0 - sa); }
        // 10: DestinationAtop
        case 10: { return dst * sa + src * (1.0 - da); }
        // 11: Xor
        case 11: { return src * (1.0 - da) + dst * (1.0 - sa); }
        // 12: Plus (Lighter)
        case 12: { return min(src + dst, vec4<f32>(1.0)); }
        // 13: Screen
        case 13: { return src + dst - src * dst; }
        // 23: Multiply
        case 23: { return src * dst + src * (1.0 - da) + dst * (1.0 - sa); }
        // Admission rejects unknown modes.
        default: { return vec4<f32>(0.0); }
    }
}

// Interpolate along a color line (gradient color stops).
// Stops are encoded as raw i32 quads: [offset_int, offset_frac, R_G_packed, B_A_packed]
// raw_base is the raw i32 offset; each stop occupies 4 raw i32 values.
fn evaluate_color_line(raw_base: u32, num_stops: i32, t: f32, foreground: vec3<f32>) -> vec4<f32> {
    if num_stops <= 0 { return vec4<f32>(0.0, 0.0, 0.0, 1.0); }
    if num_stops == 1 {
        let s = read_raw4(raw_base);
        return unpack_color(s.z, s.w, foreground);
    }
    // Clamp t to [first_stop, last_stop]
    let first = read_raw4(raw_base);
    let last = read_raw4(raw_base + u32(num_stops - 1) * 4u);
    let t_first = read_fixed(first.x, first.y);
    let t_last = read_fixed(last.x, last.y);
    let tc = clamp(t, t_first, t_last);

    // Find the two stops surrounding tc
    var c0 = unpack_color(first.z, first.w, foreground);
    var c1 = c0;
    var t0 = t_first;
    var t1 = t_first;
    for (var i = 1; i < num_stops; i++) {
        let s = read_raw4(raw_base + u32(i) * 4u);
        t1 = read_fixed(s.x, s.y);
        c1 = unpack_color(s.z, s.w, foreground);
        if t1 >= tc { break; }
        c0 = c1;
        t0 = t1;
    }
    let range = t1 - t0;
    if range < 1e-6 { return c1; }
    let frac = (tc - t0) / range;
    return mix(c0, c1, frac);
}

// Evaluate linear gradient: project point onto line p0→p1, return parameter t.
fn eval_linear_gradient(p0: vec2<f32>, p1: vec2<f32>, uv: vec2<f32>) -> f32 {
    let d = p1 - p0;
    let len_sq = dot(d, d);
    if len_sq < 1e-12 { return 0.0; }
    return dot(uv - p0, d) / len_sq;
}

// Solve |uv - (c0 + t * cd)|^2 = (r0 + t * rd)^2.
// Return (t, has_solution). A point outside the cone is unpainted.
fn eval_radial_gradient(c0: vec2<f32>, r0: f32, c1: vec2<f32>, r1: f32, uv: vec2<f32>) -> vec2<f32> {
    let cd = c1 - c0;
    let rd = r1 - r0;
    let pd = uv - c0;
    let cd_sq = dot(cd, cd);
    let a = cd_sq - rd * rd;
    let b = dot(pd, cd) + r0 * rd;
    let c = dot(pd, pd) - r0 * r0;

    if abs(a) <= 1e-6 * (cd_sq + rd * rd) {
        if b == 0.0 { return vec2<f32>(0.0); }
        let t = c / (2.0 * b);
        return vec2<f32>(t, select(0.0, 1.0, r0 + t * rd >= 0.0));
    }
    let disc = b * b - a * c;
    if disc < 0.0 { return vec2<f32>(0.0); }
    let sq = sqrt(disc);
    let q = b + select(-sq, sq, b >= 0.0);
    var roots = vec2<f32>(b / a);
    if q != 0.0 { roots = vec2<f32>(q / a, c / q); }
    let hi = max(roots.x, roots.y);
    let lo = min(roots.x, roots.y);
    if r0 + hi * rd >= 0.0 { return vec2<f32>(hi, 1.0); }
    return vec2<f32>(lo, select(0.0, 1.0, r0 + lo * rd >= 0.0));
}

// Evaluate sweep (conical) gradient.
fn eval_sweep_gradient(center: vec2<f32>, start_angle: f32, end_angle: f32, uv: vec2<f32>) -> f32 {
    let d = uv - center;
    var angle = atan2(-d.y, d.x); // clockwise, matching COLRv1 spec
    // Normalize to degrees 0..360
    angle = angle * (180.0 / 3.14159265359);
    if angle < 0.0 { angle += 360.0; }
    let range = end_angle - start_angle;
    if abs(range) < 1e-6 { return 0.0; }
    return (angle - start_angle) / range;
}

// Read inverse transform matrix from 3 raw i32 quads (12 raw i32 values).
// raw_base is in raw i32 units.
fn read_inv_transform(raw_base: u32) -> mat3x3<f32> {
    let t0 = read_raw4(raw_base);
    let t1 = read_raw4(raw_base + 4u);
    let t2 = read_raw4(raw_base + 8u);
    return mat3x3<f32>(
        bitcast<f32>(t0.x), bitcast<f32>(t1.x), 0.0,
        bitcast<f32>(t0.z), bitcast<f32>(t1.z), 0.0,
        bitcast<f32>(t2.x), bitcast<f32>(t2.z), 1.0,
    );
}

// Main color command interpreter.
// blob_base and cmd_texels are in packed texel units. Color commands
// and auxiliary data are stored as raw i32 values (4 per old texel = 2
// packed texels). Sub-glyph offsets are in packed texel units.
fn render_color(
    render_coord: vec2<f32>,
    pixels_per_em: vec2<f32>,
    blob_base: u32,
    cmd_texels: u32,
    foreground: vec3<f32>,
    ems_per_pixel: vec2<f32>,
    ppem: f32,
) -> vec4<f32> {
    var stack: array<vec4<f32>, 8>;
    stack[0] = vec4<f32>(0.0);
    var sp: i32 = 0;

    // Raw i32 cursor: each packed texel = 2 raw i32s, each old texel = 4 raw i32s
    let raw_base = blob_base * 2u;
    var raw_cursor: u32 = raw_base;
    let raw_end = raw_base + cmd_texels * 2u;

    while raw_cursor < raw_end {
        let cmd = read_raw4(raw_cursor);
        raw_cursor += 4u; // each command = 4 raw i32 values

        switch cmd.x {
            case 1: { // CMD_PUSH_GROUP
                sp += 1;
                stack[sp] = vec4<f32>(0.0);
            }
            case 2: { // CMD_DRAW_SOLID
                let sub_offset = u32(cmd.y); // in packed texel units
                let draw_color = unpack_color(cmd.z, cmd.w, foreground);
                let coverage = render_sub_glyph(render_coord, pixels_per_em, blob_base, sub_offset, ems_per_pixel, ppem);
                let premul = vec4<f32>(draw_color.rgb * draw_color.a * coverage, draw_color.a * coverage);
                stack[sp] = composite_colors(premul, stack[sp], 3);
            }
            case 3: { // CMD_DRAW_GRADIENT
                let sub_offset = u32(cmd.y); // in packed texel units
                let gradient_type = cmd.z;
                let num_stops = cmd.w;

                // Read inverse transform (3 raw quads = 12 raw i32)
                let inv_mat = read_inv_transform(raw_cursor);
                raw_cursor += 12u;

                let uv = (inv_mat * vec3<f32>(render_coord, 1.0)).xy;

                var grad_t: f32 = 0.0;
                var paint_defined = true;

                switch gradient_type {
                    case 0: { // Linear
                        let g0 = read_raw4(raw_cursor);
                        let g1 = read_raw4(raw_cursor + 4u);
                        raw_cursor += 8u;
                        let p0 = vec2<f32>(read_fixed(g0.x, g0.y), read_fixed(g0.z, g0.w));
                        let p1 = vec2<f32>(read_fixed(g1.x, g1.y), read_fixed(g1.z, g1.w));
                        grad_t = eval_linear_gradient(p0, p1, uv);
                    }
                    case 1: { // Radial
                        let g0 = read_raw4(raw_cursor);
                        let g1 = read_raw4(raw_cursor + 4u);
                        let g2 = read_raw4(raw_cursor + 8u);
                        raw_cursor += 12u;
                        let c0 = vec2<f32>(read_fixed(g0.x, g0.y), read_fixed(g0.z, g0.w));
                        let r0 = read_fixed(g1.x, g1.y);
                        let c1x = read_fixed(g1.z, g1.w);
                        let c1y = read_fixed(g2.x, g2.y);
                        let r1 = read_fixed(g2.z, g2.w);
                        let radial = eval_radial_gradient(c0, r0, vec2<f32>(c1x, c1y), r1, uv);
                        grad_t = radial.x;
                        paint_defined = radial.y != 0.0;
                    }
                    case 2: { // Sweep
                        let g0 = read_raw4(raw_cursor);
                        let g1 = read_raw4(raw_cursor + 4u);
                        raw_cursor += 8u;
                        let center = vec2<f32>(read_fixed(g0.x, g0.y), read_fixed(g0.z, g0.w));
                        let start_a = read_fixed(g1.x, g1.y);
                        let end_a = read_fixed(g1.z, g1.w);
                        grad_t = eval_sweep_gradient(center, start_a, end_a, uv);
                    }
                    default: {}
                }

                // Color stops immediately follow gradient params
                let stops_base = raw_cursor;
                raw_cursor += u32(num_stops) * 4u;
                if !paint_defined { continue; }
                let grad_color = evaluate_color_line(stops_base, num_stops, grad_t, foreground);

                let coverage = render_sub_glyph(render_coord, pixels_per_em, blob_base, sub_offset, ems_per_pixel, ppem);
                let premul = vec4<f32>(grad_color.rgb * grad_color.a * coverage, grad_color.a * coverage);
                stack[sp] = composite_colors(premul, stack[sp], 3);
            }
            case 4: { // CMD_POP_GROUP
                let mode = cmd.y;
                let popped = stack[sp];
                sp -= 1;
                stack[sp] = composite_colors(popped, stack[sp], mode);
            }
            default: {}
        }
    }

    return stack[0];
}

fn outside_clip(position: vec2<f32>, bounds: vec4<f32>) -> bool {
    return any(position < bounds.xy) || any(position >= bounds.zw);
}

fn mono_coverage(
    render_coord: vec2<f32>, ems_per_pixel: vec2<f32>, band_transform: vec4<f32>,
    glyph_data: vec4<i32>, ppem: f32, rgb: vec3<f32>,
) -> f32 {
    let pixels_per_em = 1.0 / ems_per_pixel;
    let glyph_base = u32(glyph_data.x);
    var band_max = glyph_data.yz;
    band_max.y &= 0x00FF;

    var coverage = filtered_coverage(render_coord, pixels_per_em, band_transform, glyph_base, band_max, ems_per_pixel, ppem);

    if (params.flags & 1u) != 0u {
        // Stem darkening: brightness-aware gamma for thin stems at small sizes.
        // No-op above 48ppem (exponent = 1.0), so skip the pow entirely.
        if ppem < 48.0 && (params.flags & 4u) == 0u {
            let brightness = dot(rgb, vec3<f32>(0.299, 0.587, 0.114));
            coverage = darken(coverage, brightness, ppem);
        }
    }

    if (params.flags & 4u) != 0u {
        let brightness = dot(rgb, vec3<f32>(0.30, 0.59, 0.11));
        let contrast = params.enhanced_contrast * saturate(4.0 * (0.75 - brightness));
        let a = coverage * (contrast + 1.0) / (coverage * contrast + 1.0);
        let g = params.gamma_ratios;
        coverage = a + a * (1.0 - a) * ((g.x * brightness + g.y) * a + g.z * brightness + g.w);
    }
    return coverage;
}

@fragment
fn fs_main(input: VertexOutput) -> @location(0) vec4<f32> {
    let render_coord = input.texcoord;
    let band_transform = input.banding;
    let glyph_data = input.glyph;

    // Per-pixel coverage needs the actual em-to-pixel ratio from fwidth
    let ems_per_pixel = max(fwidth(render_coord), vec2<f32>(1.0 / 65536.0));
    let pixels_per_em = 1.0 / ems_per_pixel;
    // Stable per-glyph ppem from instance data (for MSAA/darkening thresholds)
    let ppem = input.pixels_per_em.x;

    let glyph_base = u32(glyph_data.x);

    if outside_clip(input.position.xy, input.clip) { discard; }

    // A nonzero packed command span identifies a color glyph.
    if glyph_data.w != 0 {
        let cmd_texels = u32(glyph_data.w);
        return render_color(render_coord, pixels_per_em, glyph_base, cmd_texels, input.color.rgb, ems_per_pixel, ppem) * input.color.a;
    }

    let coverage = mono_coverage(render_coord, ems_per_pixel, band_transform, glyph_data, ppem, input.color.rgb);
    let alpha = input.color.a * coverage;
    return vec4<f32>(input.color.rgb * alpha, alpha);
}
