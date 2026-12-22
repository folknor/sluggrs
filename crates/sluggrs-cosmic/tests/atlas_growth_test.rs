#[path = "../../../tests/common/mod.rs"]
mod common;

use cosmic_text::{Attrs, Buffer, Family, FontSystem, Metrics, Shaping};
use sluggrs_cosmic::{
    Cache, Color, ColorMode, Resolution, SwashCache, TextArea, TextAtlas, TextBounds, TextRenderer,
    Viewport,
};

const SIZE: [u32; 2] = [800, 128];
const INITIAL_CAPACITY: u32 = 4096;
const REFERENCE_CAPACITY: u32 = 131_072;

#[test]
#[ignore = "Requires GPU or software renderer (wgpu adapter)"]
fn mixed_cjk_atlas_growth_matches_preallocated_render() {
    let (device, queue) = common::create_test_device();
    let cache = Cache::new(&device);
    let mut viewport = Viewport::new(&device, &cache);
    let [width, height] = SIZE;
    viewport.update(&queue, Resolution { width, height });

    // Noto Serif SC subset from the wgpu-font-renderer repository at
    // 831beb37d2a6fc5e366d4acb6d23876df367ed44, under the SIL OFL.
    let fonts: [(&str, &[u8]); 3] = [
        (
            "Noto Serif SC",
            include_bytes!("fixtures/NotoSerifSC-Subset.otf"),
        ),
        (
            "Inter Variable",
            include_bytes!("../../../examples/fonts/InterVariable.ttf"),
        ),
        (
            "Roboto",
            include_bytes!("../../../examples/fonts/Roboto-Regular.ttf"),
        ),
    ];
    let mut db = cosmic_text::fontdb::Database::new();
    for (_, bytes) in fonts {
        db.load_font_data(bytes.to_vec());
    }
    let mut font_system = FontSystem::new_with_locale_and_db("en-US".to_string(), db);
    let mut swash = SwashCache::new();
    let mut buffer = Buffer::new(&mut font_system, Metrics::new(24.0, 32.0));
    let mut draw = |atlas: &mut TextAtlas, renderer: &mut TextRenderer, lines: [&str; 3]| {
        let spans = lines
            .into_iter()
            .zip(fonts)
            .map(|(line, (family, _))| (line, Attrs::new().family(Family::Name(family))));
        buffer.set_rich_text(spans, &Attrs::new(), Shaping::Advanced, None);
        buffer.shape_until_scroll(&mut font_system, false);
        let mut glyph_count = 0;
        for (run, (family, _)) in buffer.layout_runs().zip(fonts) {
            for glyph in run.glyphs {
                let face = font_system.db().face(glyph.font_id).expect("shaped face");
                assert!(face.families.iter().any(|(name, _)| name == family));
                assert_ne!(glyph.glyph_id, 0, "missing glyph in {family}");
                glyph_count += 1;
            }
        }
        assert_eq!(
            glyph_count,
            lines
                .iter()
                .map(|line| line.trim_end().chars().count())
                .sum::<usize>(),
            "every fixture character must be shaped",
        );

        let mut encoder = device.create_command_encoder(&Default::default());
        renderer
            .prepare(
                &device,
                &queue,
                &mut encoder,
                &mut font_system,
                atlas,
                &viewport,
                [TextArea {
                    buffer: &buffer,
                    left: 0.0,
                    top: 0.0,
                    scale: 1.0,
                    bounds: TextBounds {
                        left: 0,
                        top: 0,
                        right: width as i32,
                        bottom: height as i32,
                    },
                    default_color: Color::rgb(255, 255, 255),
                    decorations: &[],
                }],
                &mut swash,
            )
            .expect("prepare mixed-font text");
        assert_eq!(renderer.prepared_instances().len(), glyph_count);
        assert_eq!(atlas.glyph_count(), glyph_count);
        common::render_bgra(&device, &queue, encoder, SIZE, 1, |pass| {
            renderer
                .render(atlas, &viewport, pass)
                .expect("render mixed-font text");
        })
    };

    let create_atlas = |capacity| {
        let mut atlas = TextAtlas::with_initial_buffer_capacity(
            &device,
            &cache,
            wgpu::TextureFormat::Bgra8UnormSrgb,
            ColorMode::Accurate,
            capacity,
        );
        let renderer =
            TextRenderer::new(&mut atlas, &device, wgpu::MultisampleState::default(), None);
        (atlas, renderer)
    };
    let (mut atlas, mut renderer) = create_atlas(INITIAL_CAPACITY);
    let seed = draw(&mut atlas, &mut renderer, ["龍\n", "A\n", "A"]);
    assert!(seed.iter().any(|pixel| pixel[3] > 0));
    assert!(atlas.buffer_elements_used() <= INITIAL_CAPACITY);
    let generation = atlas.generation();

    let mixed = [
        "龍鬱齉直接从轮廓渲染字形文本\n",
        "ABCDEFGHIJKLMNOPQRSTUVWXYZ\n",
        "ABCDEFGHIJKLMNOPQRSTUVWXYZ",
    ];
    let grown = draw(&mut atlas, &mut renderer, mixed);
    assert!(atlas.buffer_elements_used() > INITIAL_CAPACITY);
    assert_eq!(atlas.generation(), generation);

    let (mut reference, mut reference_renderer) = create_atlas(REFERENCE_CAPACITY);
    let expected = draw(&mut reference, &mut reference_renderer, mixed);
    assert!(reference.buffer_elements_used() <= REFERENCE_CAPACITY);
    assert!(grown == expected, "growth changed the mixed-font pixels");
}
