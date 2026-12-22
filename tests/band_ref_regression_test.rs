//! GPU regression tests for band membership, curve bounds and ray direction.

use sluggrs::{
    SIMPLE_SHADER_WGSL,
    outline::{GlyphOutline, QuadCurve},
    prep::{PrepScratch, prepare_mono},
};

mod common;

#[derive(Copy, Clone)]
enum Variant {
    Optimized,
    NoPrecheck,
    HNonStrict,
    VNonStrict,
}

fn glyph_data(outline: &GlyphOutline, bands: u32) -> Vec<i32> {
    let mut scratch = PrepScratch::default();
    let prepared = prepare_mono(outline, bands, bands, 5.0, &mut scratch)
        .expect("synthetic outline must fit the packed i16 representation");
    let mut data = vec![
        prepared.bounds[0].to_bits() as i32,
        prepared.bounds[1].to_bits() as i32,
        prepared.bounds[2].to_bits() as i32,
        prepared.bounds[3].to_bits() as i32,
        prepared.band_transform[0].to_bits() as i32,
        prepared.band_transform[1].to_bits() as i32,
        prepared.band_transform[2].to_bits() as i32,
        prepared.band_transform[3].to_bits() as i32,
        sluggrs::prep::pack_i16_pair(
            (prepared.band_count_x - 1) as i16,
            (prepared.band_count_y - 1) as i16,
        ),
        0,
    ];
    data.extend_from_slice(&prepared.blob_data);
    data
}

fn shader_source(variant: Variant) -> String {
    let horizontal = "        if f32(curve_ref.y) > render_coord_q.y || f32(curve_ref.z) < render_coord_q.y { continue; }\n";
    let vertical = "        if f32(curve_ref.y) > render_coord_q.x || f32(curve_ref.z) < render_coord_q.x { continue; }\n";
    assert_eq!(
        SIMPLE_SHADER_WGSL.matches(horizontal).count(),
        1,
        "horizontal precheck patch must match exactly one loop"
    );
    assert_eq!(
        SIMPLE_SHADER_WGSL.matches(vertical).count(),
        1,
        "vertical precheck patch must match exactly one loop"
    );

    // The equality witnesses sit in the half-pixel AA falloff band just past
    // the curve endpoint (3, 2), where coverage comes from a single ray and
    // the max-bound equality (curve_ref.z == render_coord_q) decides whether
    // that ray sees the curve at all: (3.125, 2.0) reads 96/255 through the
    // horizontal ray and 0 if it is wrongly skipped; (3.0, 1.625) reads
    // 223/255 through the vertical ray and 0 if skipped. The other axis is
    // strictly outside its range at both samples, so the opposite mutation
    // cannot change them. Only the max bound has observable equality
    // semantics: at exact MIN equality every perpendicular delta is >= 0,
    // which can never form a mixed sign pattern in calc_root_code, so the
    // strict `>` on curve_ref.y is defensive and untestable by construction.
    let source = match variant {
        Variant::Optimized => SIMPLE_SHADER_WGSL.to_owned(),
        Variant::NoPrecheck => SIMPLE_SHADER_WGSL.replace(horizontal, "").replace(vertical, ""),
        Variant::HNonStrict => SIMPLE_SHADER_WGSL.replace(
            horizontal,
            "        if f32(curve_ref.y) >= render_coord_q.y || f32(curve_ref.z) <= render_coord_q.y { continue; }\n",
        ),
        Variant::VNonStrict => SIMPLE_SHADER_WGSL.replace(
            vertical,
            "        if f32(curve_ref.y) >= render_coord_q.x || f32(curve_ref.z) <= render_coord_q.x { continue; }\n",
        ),
    };
    format!(
        "{source}\n\
@fragment\n\
fn fs_band_h_outside(input: VertexOutput) -> @location(0) vec4<f32> {{\n\
    let coverage = render_single(vec2<f32>(3.0, 3.0), vec2<f32>(1.0, 1.0), input.banding, u32(input.glyph.x), input.glyph.yz);\n\
    return vec4<f32>(coverage);\n\
}}\n\
@fragment\n\
fn fs_band_v_outside(input: VertexOutput) -> @location(0) vec4<f32> {{\n\
    let coverage = render_single(vec2<f32>(4.0, 2.0), vec2<f32>(1.0, 1.0), input.banding, u32(input.glyph.x), input.glyph.yz);\n\
    return vec4<f32>(coverage);\n\
}}\n\
@fragment\n\
fn fs_band_h_eq(input: VertexOutput) -> @location(0) vec4<f32> {{\n\
    let coverage = render_single(vec2<f32>(3.125, 2.0), vec2<f32>(1.0, 1.0), input.banding, u32(input.glyph.x), input.glyph.yz);\n\
    return vec4<f32>(coverage);\n\
}}\n\
@fragment\n\
fn fs_band_v_eq(input: VertexOutput) -> @location(0) vec4<f32> {{\n\
    let coverage = render_single(vec2<f32>(3.0, 1.625), vec2<f32>(1.0, 1.0), input.banding, u32(input.glyph.x), input.glyph.yz);\n\
    return vec4<f32>(coverage);\n\
}}\n"
    )
}

fn coverage(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    data: &[i32],
    entry: &str,
    variant: Variant,
) -> f32 {
    common::render_coverage(device, queue, entry, shader_source(variant), data)
}

#[test]
#[ignore = "Requires GPU or software renderer (wgpu adapter)"]
fn curve_ref_perpendicular_bounds_match_baseline() {
    let (device, queue) = common::create_test_device();
    let outline = GlyphOutline {
        curves: vec![QuadCurve {
            p1: [-2.0, -2.0],
            p2: [0.0, 0.0],
            p3: [3.0, 2.0],
        }],
        bounds: [-2.0, -2.0, 3.0, 2.0],
    };
    let data = glyph_data(&outline, 1);
    let tolerance = 1.0 / 255.0;

    for entry in [
        "fs_band_h_outside",
        "fs_band_v_outside",
        "fs_band_h_eq",
        "fs_band_v_eq",
    ] {
        let optimized = coverage(&device, &queue, &data, entry, Variant::Optimized);
        let baseline = coverage(&device, &queue, &data, entry, Variant::NoPrecheck);
        assert!(
            (optimized - baseline).abs() <= tolerance,
            "{entry}: optimized coverage {optimized} differs from baseline {baseline}"
        );
    }

    let h_baseline = coverage(&device, &queue, &data, "fs_band_h_eq", Variant::NoPrecheck);
    let h_non_strict = coverage(&device, &queue, &data, "fs_band_h_eq", Variant::HNonStrict);
    let h_other_axis = coverage(&device, &queue, &data, "fs_band_h_eq", Variant::VNonStrict);
    assert!(
        h_baseline >= 10.0 / 255.0,
        "horizontal equality baseline coverage {h_baseline} is too small"
    );
    assert!(
        (h_non_strict - h_baseline).abs() > 8.0 / 255.0,
        "horizontal non-strict mutation did not change coverage: {h_non_strict} vs {h_baseline}"
    );
    assert!(
        (h_other_axis - h_baseline).abs() <= tolerance,
        "vertical mutation affected horizontal equality witness: {h_other_axis} vs {h_baseline}"
    );

    let v_baseline = coverage(&device, &queue, &data, "fs_band_v_eq", Variant::NoPrecheck);
    let v_non_strict = coverage(&device, &queue, &data, "fs_band_v_eq", Variant::VNonStrict);
    let v_other_axis = coverage(&device, &queue, &data, "fs_band_v_eq", Variant::HNonStrict);
    assert!(
        v_baseline >= 10.0 / 255.0,
        "vertical equality baseline coverage {v_baseline} is too small"
    );
    assert!(
        (v_non_strict - v_baseline).abs() > 8.0 / 255.0,
        "vertical non-strict mutation did not change coverage: {v_non_strict} vs {v_baseline}"
    );
    assert!(
        (v_other_axis - v_baseline).abs() <= tolerance,
        "horizontal mutation affected vertical equality witness: {v_other_axis} vs {v_baseline}"
    );
}

fn polygon(vertices: &[[f32; 2]], bounds: [f32; 4]) -> GlyphOutline {
    GlyphOutline {
        bounds,
        curves: vertices
            .windows(2)
            .map(|pair| QuadCurve {
                p1: pair[0],
                p2: pair[0],
                p3: pair[1],
            })
            .collect(),
    }
}

#[test]
#[ignore = "Requires GPU or software renderer (wgpu adapter)"]
fn small_size_coverage_matches_the_edge_filter_across_both_thresholds() {
    let (device, queue) = common::create_test_device();
    let square = polygon(
        &[
            [0.0, 0.0],
            [10.0, 0.0],
            [10.0, 10.0],
            [0.0, 10.0],
            [0.0, 0.0],
        ],
        [0.0, 0.0, 10.0, 10.0],
    );
    let data = glyph_data(&square, 4);
    // Half a pixel outside the right edge, the center and both outer
    // taps have zero coverage. The inner two each cover one third.
    let source = format!(
        r"{SIMPLE_SHADER_WGSL}
@fragment
fn fs_small_edge(input: VertexOutput) -> @location(0) vec4<f32> {{
    let sizes = array(6.0f, 7.75f, 8.0f, 8.25f, 12.0f, 15.75f, 16.0f, 16.25f);
    for (var i = 0u; i < 8u; i++) {{
        let size = sizes[i];
        let actual = filtered_coverage(vec2<f32>(10.5, 5.0), vec2<f32>(1.0),
            input.banding, u32(input.glyph.x), input.glyph.yz, vec2<f32>(1.0), size);
        let expected = select(0.0, (1.0 - smoothstep(8.0, 16.0, size)) / 6.0,
            (params.flags & 1u) != 0u);
        let inside = filtered_coverage(vec2<f32>(9.5, 5.0), vec2<f32>(1.0),
            input.banding, u32(input.glyph.x), input.glyph.yz, vec2<f32>(1.0), size);
        if !(abs(actual - expected) < 0.00001 && abs(inside - (1.0 - expected)) < 0.00001) {{
            return vec4<f32>(f32(i) / 8.0);
        }}
    }}
    return vec4<f32>(1.0);
}}"
    );
    for flags in [0, sluggrs::SMALL_SIZE_AA] {
        let result = common::render_coverage_with_flags(
            &device,
            &queue,
            "fs_small_edge",
            source.clone(),
            &data,
            flags,
        );
        assert!(
            result > 0.99,
            "flags {flags}, failed size index {}",
            (result * 8.0).round()
        );
    }
}

/// Sample a closed polygon directly in font coordinates at one pixel per unit.
fn polygon_coverage(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    vertices: &[[f32; 2]],
    bounds: [f32; 4],
    [x, y]: [f32; 2],
) -> f32 {
    let outline = polygon(vertices, bounds);
    let data = glyph_data(&outline, outline.curves.len() as u32);
    let source = format!(
        r"{SIMPLE_SHADER_WGSL}
@fragment
fn fs_sample(input: VertexOutput) -> @location(0) vec4<f32> {{
    let coverage = render_single(vec2<f32>({x:?}, {y:?}), vec2<f32>(1.0),
        input.banding, u32(input.glyph.x), input.glyph.yz);
    return vec4<f32>(coverage);
}}"
    );
    common::render_coverage(device, queue, "fs_sample", source, &data)
}

#[test]
#[ignore = "Requires GPU or software renderer (wgpu adapter)"]
fn split_edge_on_band_boundary_keeps_full_interior_coverage() {
    let (device, queue) = common::create_test_device();
    // With five bands the right edge is split at the start of band 2.
    // Only the segment ending there contributes to the horizontal ray.
    let vertices = [
        [0.0, 0.0],
        [100.0, 0.0],
        [100.0, 40.0],
        [100.0, 100.0],
        [0.0, 100.0],
        [0.0, 0.0],
    ];
    let bounds = [0.0, 0.0, 100.0, 100.0];
    let horizontal = polygon_coverage(&device, &queue, &vertices, bounds, [75.0, 40.0]);
    let transposed = vertices.map(|[x, y]| [y, x]);
    let vertical = polygon_coverage(&device, &queue, &transposed, bounds, [40.0, 75.0]);
    assert!(
        horizontal > 0.99 && vertical > 0.99,
        "horizontal {horizontal}, vertical {vertical}"
    );
}

#[test]
#[ignore = "Requires GPU or software renderer (wgpu adapter)"]
fn border_winding_uses_the_packed_band_transform() {
    let (device, queue) = common::create_test_device();
    // The lower part of the right edge ends in band 2. Just below y=8,
    // (y + 292) * 5 / 500 rounds to 3 and skips that edge. The packed
    // multiply-add still selects band 2, even if the GPU fuses it.
    let vertices = [
        [0.0, -292.0],
        [100.0, -292.0],
        [100.0, 8.0],
        [100.0, 208.0],
        [0.0, 208.0],
        [0.0, -292.0],
    ];
    let outline = polygon(&vertices, [0.0, -292.0, 100.0, 208.0]);
    let mut data = glyph_data(&outline, 5);
    let descriptor = data.len() / 2;
    let border = sluggrs::renderer::border::prepare_border(&outline, 0, 1000.0, 20.0, 75.0)
        .expect("split rectangle must admit a border");
    data.extend_from_slice(&border.data);
    let border_shader = include_str!("../src/renderer/border_shader.wgsl");
    let below = 8.0_f32.next_down().to_bits();
    let source = format!(
        r"{SIMPLE_SHADER_WGSL}
{border_shader}
@fragment
fn fs_winding() -> @location(0) vec4<f32> {{
    let p = vec2<f32>(75.0, bitcast<f32>({below}u));
    let winding = border_winding(p, {descriptor}u);
    return vec4<f32>(f32(winding));
}}"
    );
    let coverage = common::render_coverage(&device, &queue, "fs_winding", source, &data);
    assert!(coverage > 0.99, "missing right-edge crossing");
}

#[test]
#[ignore = "Requires GPU or software renderer (wgpu adapter)"]
fn mirrored_edge_preserves_weighted_coverage() {
    let (device, queue) = common::create_test_device();
    let triangle = [[0.0, 0.0], [16.0, 0.0], [0.0, 8.0], [0.0, 0.0]];
    // The sample sits 0.25 px horizontally and 0.125 px vertically outside
    // the diagonal. Reflecting each axis exercises all four ray directions.
    let expected = (0.25 * 0.5 + 0.375 * 0.75) / (0.5 + 0.75);
    for flip_x in [false, true] {
        for flip_y in [false, true] {
            let reflect = |[x, y]: [f32; 2]| {
                [
                    if flip_x { 16.0 - x } else { x },
                    if flip_y { 8.0 - y } else { y },
                ]
            };
            let sample = reflect([4.0, 6.125]);
            let coverage = polygon_coverage(
                &device,
                &queue,
                &triangle.map(reflect),
                [0.0, 0.0, 16.0, 8.0],
                sample,
            );
            assert!(
                (coverage - expected).abs() < 1.0 / 255.0,
                "{sample:?} gave {coverage}, expected {expected}"
            );
        }
    }
}
