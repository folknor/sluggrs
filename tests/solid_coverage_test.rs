//! Measure Solid source-over and Ring coverage on the same isolated glyphs.

mod common;

use sluggrs::outline;
use sluggrs::renderer::{
    Cache, Color, Face, Glyph, RasterPlacement, RasterResult, Resolution, Run, TextArea, TextAtlas,
    TextBounds, TextDecoration, TextHost, TextRenderer, Viewport,
};
use std::sync::Arc;

const FONT: &[u8] = include_bytes!("../examples/fonts/InterVariable.ttf");
const SIZES: [f32; 3] = [12.0, 24.0, 48.0];
const WIDTH: u32 = 1024;
const HEIGHT: u32 = 192;

struct Host;

impl TextHost for Host {
    type Source = ();
    type RasterToken = ();
    type ImageKey = ();

    fn visit_runs(&mut self, _: &(), visit: &mut dyn FnMut(Run<()>)) {
        for (row, size) in SIZES.into_iter().enumerate() {
            let mut glyphs = Vec::new();
            for c in ['I', 'V', 'a', 'O'] {
                let id = outline::char_to_glyph_id(FONT, 0, c).expect("Inter fixture glyph");
                for phase in [0.0, 0.25, 0.5, 0.75] {
                    glyphs.push(Glyph {
                        face: 0,
                        id: u32::from(id),
                        variations: Some(Default::default()),
                        synthetic_italic: false,
                        position: [glyphs.len() as f32 * 64.0 + 8.0 + phase, phase],
                        size,
                        color: None,
                        metadata: 0,
                        coverage: None,
                        raster_token: (),
                    });
                }
            }
            let top = row as f32 * 64.0;
            visit(Run {
                top,
                height: 64.0,
                baseline: top + 48.0,
                coverage: None,
                glyphs,
            });
        }
    }

    fn face(&mut self, _: u64) -> Option<Face> {
        Some(Face {
            bytes: Arc::new(FONT),
            index: 0,
            default_variations: Default::default(),
        })
    }

    fn raster_placement(
        &mut self,
        _: &(),
        _: [f32; 2],
        _: f32,
        _: f32,
    ) -> Option<RasterPlacement<()>> {
        None
    }

    fn raster_image(&mut self, _: &()) -> RasterResult {
        RasterResult::Unavailable
    }
}

#[test]
#[ignore = "Requires GPU or software renderer (wgpu adapter)"]
fn solid_underlay_coverage() {
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
    let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
        power_preference: wgpu::PowerPreference::HighPerformance,
        ..Default::default()
    }))
    .expect("coverage adapter");
    println!("solid_coverage adapter={}", adapter.get_info().name);
    let (device, queue) =
        pollster::block_on(adapter.request_device(&Default::default())).expect("coverage device");
    let cache = Cache::new(&device);
    let mut atlas = TextAtlas::new(&device, &queue, &cache, wgpu::TextureFormat::Bgra8UnormSrgb);
    let mut renderer = TextRenderer::new(&mut atlas, &device, Default::default(), None);
    let mut viewport = Viewport::new(&device, &cache);
    viewport.update(
        &queue,
        Resolution {
            width: WIDTH,
            height: HEIGHT,
        },
    );

    let mut draw = |alpha, decorations: &[TextDecoration]| {
        atlas.begin_frame();
        let area = TextArea {
            source: &(),
            identity: None,
            left: 0.0,
            top: 0.0,
            scale: 1.0,
            bounds: TextBounds {
                left: 0,
                top: 0,
                right: WIDTH as i32,
                bottom: HEIGHT as i32,
            },
            default_color: Color::rgba(255, 255, 255, alpha),
            decorations,
        };
        renderer
            .record_with_depth(&queue, &mut Host, &mut atlas, &viewport, [area], |_| 0.5)
            .expect("record coverage scene");
        let mut encoder = device.create_command_encoder(&Default::default());
        atlas.finish_frame(&device, &queue, &mut encoder, [&mut renderer]);
        let pixels = common::render_bgra(&device, &queue, encoder, [WIDTH, HEIGHT], 1, |pass| {
            renderer.render(&atlas, &viewport, pass).expect("render");
        });
        atlas.trim();
        pixels
    };

    // Alpha is linear even on the sRGB attachment. With transparent fill,
    // Solid shows the outer shape alone. Ring with opaque paints gives the
    // disjoint union max(f, o), including pixels where darkening raises f.
    let fill = draw(255, &[]);
    let white = Color::rgb(255, 255, 255);
    for spread in [0.125, 0.25, 0.5, 0.75, 1.0, 1.25, 1.5, 2.0] {
        let outline = [TextDecoration::outline(white, spread)];
        let outer = draw(0, &outline);
        let solid = draw(255, &outline);
        let ring = draw(255, &[TextDecoration::ring(white, spread)]);
        for (row, size) in SIZES.into_iter().enumerate() {
            let mut peak = 0;
            let mut peak_srgb = 0;
            let mut ring_error = 0;
            let mut count = 0;
            let start = row * 64 * WIDTH as usize;
            for i in start..start + 64 * WIDTH as usize {
                // Over black the white premultiplied RGB contribution is
                // the displayed intensity. Read it in encoded sRGB units.
                peak_srgb = peak_srgb.max(solid[i][0].saturating_sub(ring[i][0]));
                let f = u32::from(fill[i][3]);
                let o = u32::from(outer[i][3]);
                let s = u32::from(solid[i][3]);
                let r = u32::from(ring[i][3]);
                let expected = f + (o * (255 - f) + 127) / 255;
                assert!(
                    s.abs_diff(expected) <= 2,
                    "{size}px spread={spread} i={i} solid={s} expected={expected}"
                );
                ring_error = ring_error.max(r.abs_diff(f.max(o)));
                let excess = s.saturating_sub(f.max(o));
                peak = peak.max(excess);
                count += usize::from(excess > 2);
            }
            println!(
                "solid_coverage ppem={size} spread={spread} peak_u8={peak} peak_srgb={peak_srgb} pixels_gt2={count} ring_error_u8={ring_error}"
            );
            assert!(
                ring_error <= 2,
                "{size}px spread={spread} ring error={ring_error}"
            );
            if spread == 0.25 {
                assert!(peak > 2, "missing overlap witness at {size}px");
            }
        }
    }
}
