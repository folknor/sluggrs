//! GPU acceptance using only neutral layout descriptors and host providers.

mod common;

use std::{collections::HashMap, sync::Arc};

use sluggrs::outline;
use sluggrs::renderer::{
    Cache, Color, Face, Glyph, RasterImage, RasterPlacement, RasterResult, RasterStamp, Resolution,
    Run, SourceIdentity, TextArea, TextAtlas, TextBounds, TextDecoration, TextHost, TextRenderer,
    Viewport,
};

const FONT: &[u8] = include_bytes!("../examples/fonts/InterVariable.ttf");
const ID: SourceIdentity = SourceIdentity {
    source_id: 7,
    revision: 0,
};

#[derive(Clone, Copy)]
struct Seed {
    id: u32,
    metadata: usize,
}

#[derive(Default)]
struct Host {
    ready: bool,
    empty_image: Option<usize>,
    one_shot_image: Option<usize>,
    one_shot_images: bool,
    /// One opaque mask pixel with a chosen allocation capacity in bytes.
    mask_capacities: HashMap<usize, usize>,
    /// Solid alpha masks with no bearings, by key.
    solid_masks: HashMap<usize, ([u32; 2], u8)>,
    /// Premultiplied RGBA8 images with no bearings, by key.
    images: HashMap<usize, ([u32; 2], Vec<[u8; 4]>)>,
    walks: usize,
    image_requests: Vec<usize>,
    origins: Vec<[i32; 2]>,
}

impl TextHost for Host {
    type Source = [Seed];
    type RasterToken = usize;
    type ImageKey = usize;

    fn visit_runs(&mut self, source: &[Seed], visit: &mut dyn FnMut(Run<usize>)) {
        self.walks += 1;
        visit(Run {
            top: -4.0,
            height: 38.0,
            baseline: 30.0,
            coverage: None,
            glyphs: source
                .iter()
                .map(|seed| Glyph {
                    face: 0,
                    id: seed.id,
                    variations: Some(Default::default()),
                    synthetic_italic: false,
                    position: [seed.metadata as f32 * 30.0, 2.0],
                    size: 24.0,
                    color: (seed.id > u32::from(u16::MAX)).then(|| Color::rgb(255, 0, 0)),
                    metadata: seed.metadata,
                    coverage: None,
                    raster_token: seed.metadata,
                })
                .collect(),
        });
    }

    fn face(&mut self, _: u64) -> Option<Face> {
        self.ready.then(|| Face {
            bytes: Arc::new(FONT),
            index: 0,
            default_variations: Default::default(),
        })
    }

    fn raster_placement(
        &mut self,
        token: &usize,
        origin: [f32; 2],
        scale: f32,
        baseline: f32,
    ) -> Option<RasterPlacement<usize>> {
        let origin = [
            origin[0].round() as i32,
            (origin[1] + baseline * scale).round() as i32,
        ];
        self.origins.push(origin);
        Some(RasterPlacement {
            key: *token,
            origin,
        })
    }

    fn raster_image(&mut self, key: &usize) -> RasterResult {
        let repeated = (self.one_shot_images || self.one_shot_image == Some(*key))
            && self.image_requests.contains(key);
        self.image_requests.push(*key);
        if repeated {
            return RasterResult::Unavailable;
        }
        if self.empty_image == Some(*key) {
            return RasterResult::Empty;
        }
        if let Some(&capacity) = self.mask_capacities.get(key) {
            let mut pixels = Vec::with_capacity(capacity);
            pixels.push(255);
            return RasterResult::Image(RasterImage {
                size: [1, 1],
                bearing: [0, 0],
                stride: 1,
                color: false,
                pixels,
            });
        }
        if let Some(&([width, height], alpha)) = self.solid_masks.get(key) {
            return RasterResult::Image(RasterImage {
                size: [width, height],
                bearing: [0, 0],
                stride: width as usize,
                color: false,
                pixels: vec![alpha; (width * height) as usize],
            });
        }
        if let Some((size, pixels)) = self.images.get(key) {
            return RasterResult::Image(RasterImage {
                size: *size,
                bearing: [0, 0],
                stride: size[0] as usize * 4,
                color: true,
                pixels: pixels.concat(),
            });
        }
        RasterResult::Image(RasterImage {
            size: [700, 700],
            bearing: [-3, 20],
            stride: 700,
            color: false,
            pixels: vec![255; 700 * 700],
        })
    }
}

struct Fixture {
    device: wgpu::Device,
    queue: wgpu::Queue,
    atlas: TextAtlas<usize>,
    renderer: TextRenderer<usize, usize>,
    viewport: Viewport,
    samples: u32,
}

impl Fixture {
    fn new() -> Self {
        Self::with_limit(wgpu::Limits::default().max_texture_dimension_2d)
    }

    fn with_limit(limit: u32) -> Self {
        Self::with_options(limit, wgpu::MultisampleState::default())
    }

    fn with_options(limit: u32, multisample: wgpu::MultisampleState) -> Self {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            force_fallback_adapter: true,
            ..Default::default()
        }))
        .expect("GPU fixture adapter");
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            required_limits: wgpu::Limits {
                max_texture_dimension_2d: limit,
                ..Default::default()
            },
            ..Default::default()
        }))
        .expect("GPU fixture device");
        let cache = Cache::new(&device);
        let mut atlas =
            TextAtlas::new(&device, &queue, &cache, wgpu::TextureFormat::Bgra8UnormSrgb);
        let renderer = TextRenderer::new(&mut atlas, &device, multisample, None);
        let mut viewport = Viewport::new(&device, &cache);
        viewport.update(
            &queue,
            Resolution {
                width: 800,
                height: 800,
            },
        );
        Self {
            device,
            queue,
            atlas,
            renderer,
            viewport,
            samples: multisample.count,
        }
    }

    fn record<'a>(
        &mut self,
        host: &mut Host,
        areas: impl IntoIterator<Item = TextArea<'a, [Seed]>>,
        depth: impl FnMut(usize) -> f32,
    ) {
        self.renderer
            .record_with_depth(
                &self.queue,
                host,
                &mut self.atlas,
                &self.viewport,
                areas,
                depth,
            )
            .expect("record neutral text");
    }

    fn finish(&mut self) {
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        self.atlas.finish_frame(
            &self.device,
            &self.queue,
            &mut encoder,
            [&mut self.renderer],
        );
        self.queue.submit([encoder.finish()]);
        self.atlas.trim();
    }
}

fn area(source: &[Seed], identity: Option<SourceIdentity>, left: f32) -> TextArea<'_, [Seed]> {
    TextArea {
        source,
        identity,
        left,
        top: 0.0,
        scale: 1.0,
        bounds: TextBounds {
            left: 0,
            top: 0,
            right: 800,
            bottom: 800,
        },
        default_color: Color::rgb(255, 255, 255),
        decorations: &[],
    }
}

fn seed(character: char, metadata: usize) -> Seed {
    Seed {
        id: u32::from(outline::char_to_glyph_id(FONT, 0, character).expect("fixture glyph")),
        metadata,
    }
}

#[test]
#[ignore = "Requires GPU or software renderer (wgpu adapter)"]
fn roles_of_identity_depth_and_replay_are_independent() {
    let mut gpu = Fixture::new();
    let mut host = Host::default();
    let a = [seed('A', 1)];
    let b = [seed('B', 2)];
    gpu.atlas.begin_frame();
    gpu.record(&mut host, [area(&a, Some(ID), 0.0)], |_| 0.0);
    assert!(gpu.renderer.prepared_instances().is_empty());
    gpu.finish();

    gpu.atlas.begin_frame();
    assert!(gpu.renderer.replay(&mut gpu.atlas, &gpu.viewport).is_err());
    host.ready = true;
    gpu.record(
        &mut host,
        [area(&a, Some(ID), 0.0), area(&a, Some(ID), 50.0)],
        |_| 0.25,
    );
    let cold = gpu.renderer.prepared_instances().to_vec();
    assert_eq!(cold.len(), 2);
    assert_eq!(host.walks, 3);
    gpu.finish();

    gpu.atlas.begin_frame();
    let mut depths = Vec::new();
    gpu.record(
        &mut host,
        [area(&a, Some(ID), 50.0), area(&a, Some(ID), 0.0)],
        |meta| {
            depths.push(meta);
            0.75
        },
    );
    let warm = gpu.renderer.prepared_instances();
    assert_eq!(warm[0].screen_rect, cold[1].screen_rect);
    assert_eq!(warm[1].screen_rect, cold[0].screen_rect);
    assert_eq!(depths, [1, 1]);
    assert!(warm.iter().all(|instance| instance.depth == 0.75));
    assert_eq!(host.walks, 3);
    gpu.finish();

    gpu.atlas.begin_frame();
    gpu.renderer
        .replay(&mut gpu.atlas, &gpu.viewport)
        .expect("replay keeps resolved depths");
    assert_eq!(gpu.renderer.prepared_instances()[0].depth, 0.75);
    gpu.finish();

    gpu.atlas.begin_frame();
    let replacement = SourceIdentity { revision: 1, ..ID };
    gpu.record(
        &mut host,
        [area(&b, Some(replacement), 0.0), area(&a, None, 50.0)],
        |_| 0.5,
    );
    let current = gpu.renderer.prepared_instances();
    assert_ne!(current[0].glyph_offset, cold[0].glyph_offset);
    assert_eq!(current[1].glyph_offset, cold[0].glyph_offset);
    assert_eq!(host.walks, 5);
    gpu.finish();

    gpu.atlas.begin_frame();
    gpu.renderer
        .replay(&mut gpu.atlas, &gpu.viewport)
        .expect("anonymous areas also replay");
    gpu.finish();
}

#[test]
#[ignore = "Requires GPU or software renderer (wgpu adapter)"]
fn raster_growth_does_not_remap_depth_and_stamp_invalidates_replay() {
    let mut gpu = Fixture::new();
    let mut host = Host {
        ready: true,
        ..Default::default()
    };
    let invalid = u32::from(u16::MAX) + 1;
    let source = [
        seed('A', 1),
        Seed {
            id: invalid,
            metadata: 2,
        },
        Seed {
            id: invalid,
            metadata: 3,
        },
    ];
    let stamp = RasterStamp {
        namespace: 1,
        generation: 0,
    };
    gpu.atlas.set_raster_stamp(Some(stamp));
    gpu.atlas.begin_frame();
    let mut callback = Vec::new();
    gpu.record(&mut host, [area(&source, Some(ID), 10.0)], |meta| {
        callback.push(meta);
        0.5
    });
    assert_eq!(callback, [1, 2, 3]);
    assert_eq!(host.image_requests, [2, 3], "growth reuses resolved pixels");
    assert_eq!(host.origins, [[10, 30]; 2]);
    gpu.finish();

    gpu.atlas.begin_frame();
    gpu.renderer
        .replay(&mut gpu.atlas, &gpu.viewport)
        .expect("live raster keys replay");
    gpu.finish();

    gpu.atlas.set_raster_stamp(Some(RasterStamp {
        generation: 1,
        ..stamp
    }));
    gpu.atlas.begin_frame();
    assert!(gpu.renderer.replay(&mut gpu.atlas, &gpu.viewport).is_err());
    gpu.record(&mut host, [area(&source, Some(ID), 45.0)], |_| 0.5);
    assert_eq!(&host.origins[2..], &[[45, 30]; 2]);
    gpu.finish();
}

fn render_frame(gpu: &mut Fixture) -> Vec<[u8; 4]> {
    let mut encoder = gpu.device.create_command_encoder(&Default::default());
    gpu.atlas
        .finish_frame(&gpu.device, &gpu.queue, &mut encoder, [&mut gpu.renderer]);
    let Resolution { width, height } = gpu.viewport.resolution();
    let pixels = common::render_bgra(
        &gpu.device,
        &gpu.queue,
        encoder,
        [width, height],
        gpu.samples,
        |pass| {
            gpu.renderer
                .render(&gpu.atlas, &gpu.viewport, pass)
                .expect("render");
        },
    );
    gpu.atlas.trim();
    pixels
}

// The opaque red fallback covers the H. Only white vector paint contributes green.
fn visible_white(gpu: &mut Fixture) -> usize {
    let pixels = render_frame(gpu);
    assert!(pixels.iter().any(|p| p[2] == 255));
    pixels.iter().filter(|p| p[1] > 128).count()
}

fn mask(metadata: usize) -> Seed {
    Seed {
        id: u32::from(u16::MAX) + 1,
        metadata,
    }
}

#[test]
#[ignore = "Requires GPU or software renderer (wgpu adapter)"]
fn raster_pipeline_matches_each_renderer_on_a_shared_atlas() {
    let mut gpu = Fixture::with_options(
        2048,
        wgpu::MultisampleState {
            count: 4,
            ..Default::default()
        },
    );
    // The first renderer has already initialized the atlas for 4x MSAA.
    // Render a mixed stream into a single-sampled target with a second one.
    gpu.renderer = TextRenderer::new(
        &mut gpu.atlas,
        &gpu.device,
        wgpu::MultisampleState::default(),
        None,
    );
    gpu.samples = 1;
    let mut host = Host {
        ready: true,
        ..Default::default()
    };
    gpu.atlas.set_raster_stamp(Some(RasterStamp {
        namespace: 1,
        generation: 0,
    }));
    gpu.atlas.begin_frame();
    gpu.record(
        &mut host,
        [area(&[seed('H', 0), mask(1)], None, 10.0)],
        |_| 0.5,
    );
    assert_eq!(visible_white(&mut gpu), 0);
}

#[test]
#[ignore = "Requires GPU or software renderer (wgpu adapter)"]
fn raster_at_limit_reclaims_old_entries_and_retries_incomplete_streams() {
    let mut gpu = Fixture::with_limit(2048);
    let mut host = Host {
        ready: true,
        ..Default::default()
    };
    gpu.atlas.set_raster_stamp(Some(RasterStamp {
        namespace: 1,
        generation: 0,
    }));
    let masks = [mask(1), mask(2), mask(3), mask(4), mask(5)];

    // Only four 700px masks can fit. A fifth alone should replace the old
    // texture, draw on this very frame, and replay from the new texture.
    gpu.atlas.begin_frame();
    gpu.record(&mut host, [area(&masks[..4], None, 10.0)], |_| 0.5);
    gpu.finish();
    gpu.atlas.begin_frame();
    host.image_requests.clear();
    gpu.record(&mut host, [area(&masks[4..], None, 10.0)], |_| 0.5);
    assert_eq!(host.image_requests, [5], "repack must keep the new image");
    assert_eq!(visible_white(&mut gpu), 0);
    gpu.atlas.begin_frame();
    gpu.renderer
        .replay(&mut gpu.atlas, &gpu.viewport)
        .expect("repacked stream replays");
    assert_eq!(visible_white(&mut gpu), 0);

    // A stream larger than the texture must terminate and refuse replay.
    gpu.atlas.begin_frame();
    gpu.record(&mut host, [area(&masks, None, 10.0)], |_| 0.5);
    gpu.finish();
    gpu.atlas.begin_frame();
    assert!(gpu.renderer.replay(&mut gpu.atlas, &gpu.viewport).is_err());
    gpu.record(&mut host, [area(&masks[..4], None, 10.0)], |_| 0.5);
    assert_eq!(visible_white(&mut gpu), 0);
    gpu.atlas.begin_frame();
    gpu.renderer
        .replay(&mut gpu.atlas, &gpu.viewport)
        .expect("recovered stream replays");
    gpu.finish();
}

fn packing_fixture(limit: u32) -> Fixture {
    let mut gpu = Fixture::with_limit(limit);
    gpu.atlas.set_raster_stamp(Some(RasterStamp {
        namespace: 1,
        generation: 0,
    }));
    gpu
}

fn packing_host(sizes: &[[u32; 2]]) -> Host {
    Host {
        ready: true,
        solid_masks: sizes
            .iter()
            .enumerate()
            .map(|(key, &size)| (key, (size, packing_alpha(key))))
            .collect(),
        ..Default::default()
    }
}

fn packing_alpha(key: usize) -> u8 {
    48 + 20 * key as u8
}

fn packing_area(seed: &Seed, lane: usize) -> TextArea<'_, [Seed]> {
    // Earlier images start lower, and later images start farther right.
    // The top-left pixels of each image therefore remain isolated.
    TextArea {
        top: (80 - lane * 8) as f32,
        ..area(std::slice::from_ref(seed), None, (lane * 8) as f32)
    }
}

fn record_packing(gpu: &mut Fixture, host: &mut Host, seeds: &[Seed]) {
    gpu.atlas.begin_frame();
    gpu.record(
        host,
        seeds
            .iter()
            .enumerate()
            .map(|(lane, seed)| packing_area(seed, lane)),
        |_| 0.5,
    );
}

fn assert_packing_pixels(pixels: &[[u8; 4]], expected: &[u8]) {
    for (lane, &alpha) in expected.iter().enumerate() {
        let x = lane * 8 + 4;
        let y = 30 + 80 - lane * 8 + 4;
        assert_eq!(pixels[y * 800 + x][3], alpha, "lane {lane}");
    }
}

#[test]
#[ignore = "Requires GPU or software renderer (wgpu adapter)"]
fn raster_growth_chains_copies_before_finish_and_preserves_prepared_bindings() {
    let mut gpu = packing_fixture(3072);
    let mut host = packing_host(&[[700, 700], [1200, 1200], [2200, 512]]);
    host.one_shot_images = true;
    let mut first = TextRenderer::new(&mut gpu.atlas, &gpu.device, Default::default(), None);
    let mut second = TextRenderer::new(&mut gpu.atlas, &gpu.device, Default::default(), None);
    let [a, b, c] = [mask(0), mask(1), mask(2)];

    // No submit between records. A is written to the initial texture,
    // copied twice, and B is copied from the intermediate texture. Each
    // renderer must still draw from its own binding after the last growth.
    gpu.atlas.begin_frame();
    first
        .record_with_depth(
            &gpu.queue,
            &mut host,
            &mut gpu.atlas,
            &gpu.viewport,
            [packing_area(&a, 0)],
            |_| 0.5,
        )
        .expect("record at 1024");
    second
        .record_with_depth(
            &gpu.queue,
            &mut host,
            &mut gpu.atlas,
            &gpu.viewport,
            [packing_area(&b, 1), packing_area(&a, 2)],
            |_| 0.5,
        )
        .expect("grow to 2048");
    gpu.record(
        &mut host,
        [
            packing_area(&c, 3),
            packing_area(&b, 4),
            packing_area(&a, 5),
        ],
        |_| 0.5,
    );
    let mut encoder = gpu.device.create_command_encoder(&Default::default());
    // Finish order must not determine copy order.
    gpu.atlas.finish_frame(
        &gpu.device,
        &gpu.queue,
        &mut encoder,
        [&mut gpu.renderer, &mut second, &mut first],
    );
    let pixels = common::render_bgra(&gpu.device, &gpu.queue, encoder, [800, 800], 1, |pass| {
        for renderer in [&first, &second, &gpu.renderer] {
            renderer
                .render(&gpu.atlas, &gpu.viewport, pass)
                .expect("render");
        }
    });
    gpu.atlas.trim();
    assert_packing_pixels(&pixels, &[0, 1, 0, 2, 1, 0].map(packing_alpha));
    assert_eq!(host.image_requests, [0, 1, 2]);

    gpu.atlas.begin_frame();
    assert!(first.replay(&mut gpu.atlas, &gpu.viewport).is_err());
    assert!(second.replay(&mut gpu.atlas, &gpu.viewport).is_err());
    gpu.renderer
        .replay(&mut gpu.atlas, &gpu.viewport)
        .expect("latest binding contains all three keys");
    assert_packing_pixels(
        &render_frame(&mut gpu),
        &[
            0,
            0,
            0,
            packing_alpha(2),
            packing_alpha(1),
            packing_alpha(0),
        ],
    );
}

#[test]
#[ignore = "Requires GPU or software renderer (wgpu adapter)"]
fn raster_replay_uses_copies_submitted_without_a_draw() {
    let mut gpu = packing_fixture(2048);
    let mut host = packing_host(&[[700, 700]; 2]);
    host.one_shot_images = true;
    record_packing(&mut gpu, &mut host, &[mask(0)]);
    gpu.finish();

    // The growth frame submits just its finish encoder. Its copied
    // pixels are first sampled by a later frame, after trim and replay.
    record_packing(&mut gpu, &mut host, &[mask(0), mask(1)]);
    gpu.finish();
    gpu.atlas.begin_frame();
    gpu.renderer
        .replay(&mut gpu.atlas, &gpu.viewport)
        .expect("submitted copies survive a skipped draw");
    assert_packing_pixels(&render_frame(&mut gpu), &[0, 1].map(packing_alpha));
    assert_eq!(host.image_requests, [0, 1]);
}

#[test]
#[ignore = "Requires GPU or software renderer (wgpu adapter)"]
fn raster_stamp_change_before_finish_preserves_pending_copies() {
    let mut gpu = packing_fixture(2048);
    let mut host = packing_host(&[[700, 700]; 2]);
    host.one_shot_images = true;
    record_packing(&mut gpu, &mut host, &[mask(0)]);
    gpu.finish();

    // Growth queues the old key 0 for copying into the second texture.
    // Retire both textures before that copy is encoded. The new provider
    // uses the same key with different pixels in the third texture.
    record_packing(&mut gpu, &mut host, &[mask(0), mask(1)]);
    gpu.atlas.set_raster_stamp(Some(RasterStamp {
        namespace: 1,
        generation: 1,
    }));
    let mut fresh = packing_host(&[[700, 700]]);
    fresh.solid_masks.insert(0, ([700, 700], 220));
    let mut current = TextRenderer::new(&mut gpu.atlas, &gpu.device, Default::default(), None);
    current
        .record_with_depth(
            &gpu.queue,
            &mut fresh,
            &mut gpu.atlas,
            &gpu.viewport,
            [packing_area(&mask(0), 2)],
            |_| 0.5,
        )
        .expect("record after stamp change");
    let mut encoder = gpu.device.create_command_encoder(&Default::default());
    gpu.atlas.finish_frame(
        &gpu.device,
        &gpu.queue,
        &mut encoder,
        [&mut gpu.renderer, &mut current],
    );
    let pixels = common::render_bgra(&gpu.device, &gpu.queue, encoder, [800, 800], 1, |pass| {
        for renderer in [&gpu.renderer, &current] {
            renderer
                .render(&gpu.atlas, &gpu.viewport, pass)
                .expect("render both providers");
        }
    });
    gpu.atlas.trim();
    assert_packing_pixels(&pixels, &[packing_alpha(0), packing_alpha(1), 220]);
    assert_eq!(host.image_requests, [0, 1]);
    assert_eq!(fresh.image_requests, [0]);

    gpu.atlas.begin_frame();
    assert!(gpu.renderer.replay(&mut gpu.atlas, &gpu.viewport).is_err());
    gpu.renderer = current;
    gpu.renderer
        .replay(&mut gpu.atlas, &gpu.viewport)
        .expect("only the new provider can replay");
    assert_packing_pixels(&render_frame(&mut gpu), &[0, 0, 220]);
}

#[test]
#[ignore = "Requires GPU or software renderer (wgpu adapter)"]
fn raster_prepare_copies_one_shot_pixels_on_repack_and_growth() {
    // The resident starts at x=501. The new 600px image cannot fit on
    // either side without relocating it in a fixed 1024px texture.
    for (limit, width) in [(1024, 600), (2048, 1200)] {
        let mut gpu = packing_fixture(limit);
        let mut host = packing_host(&[[500, 700], [400, 700], [width, 700]]);
        host.one_shot_images = true;
        let [stale, resident, new] = [mask(0), mask(1), mask(2)];
        for (left, right) in [(&stale, &resident), (&resident, &new)] {
            let mut encoder = gpu.device.create_command_encoder(&Default::default());
            gpu.renderer
                .prepare(
                    &gpu.device,
                    &gpu.queue,
                    &mut encoder,
                    &mut host,
                    &mut gpu.atlas,
                    &gpu.viewport,
                    [packing_area(left, 0), packing_area(right, 1)],
                )
                .expect("prepare bitmap pair");
            let pixels =
                common::render_bgra(&gpu.device, &gpu.queue, encoder, [800, 800], 1, |pass| {
                    gpu.renderer
                        .render(&gpu.atlas, &gpu.viewport, pass)
                        .expect("render");
                });
            gpu.atlas.trim();
            assert_packing_pixels(
                &pixels,
                &[packing_alpha(left.metadata), packing_alpha(right.metadata)],
            );
        }
        assert_eq!(host.image_requests, [0, 1, 2]);
    }
}

#[test]
#[ignore = "Requires GPU or software renderer (wgpu adapter)"]
fn raster_packing_grows_to_accommodate_alternating_streams() {
    let mut gpu = packing_fixture(2048);
    let mut host = packing_host(&[[700, 700]; 2]);
    for key in [0, 1, 0, 1, 0, 1] {
        record_packing(&mut gpu, &mut host, &[mask(key)]);
        assert_packing_pixels(&render_frame(&mut gpu), &[packing_alpha(key)]);
    }
    assert_eq!(host.image_requests, [0, 1]);
}

#[test]
#[ignore = "Requires GPU or software renderer (wgpu adapter)"]
fn raster_trim_tolerates_alternating_load_then_reclaims_after_two_light_frames() {
    let mut gpu = packing_fixture(2048);
    let mut host = packing_host(&[[600, 600]; 8]);
    // Eight masks fit, but the singleton uses less than a quarter of them.
    for keys in [0..1, 1..8, 0..1, 1..8, 0..1] {
        let seeds: Vec<_> = keys.clone().map(mask).collect();
        record_packing(&mut gpu, &mut host, &seeds);
        let expected: Vec<_> = keys.map(packing_alpha).collect();
        assert_packing_pixels(&render_frame(&mut gpu), &expected);
    }
    assert_eq!(host.image_requests, (0..8).collect::<Vec<_>>());

    gpu.atlas.begin_frame();
    gpu.renderer
        .replay(&mut gpu.atlas, &gpu.viewport)
        .expect("first light frame retains the binding");
    assert_packing_pixels(&render_frame(&mut gpu), &[packing_alpha(0)]);

    gpu.atlas.begin_frame();
    assert!(gpu.renderer.replay(&mut gpu.atlas, &gpu.viewport).is_err());
    host.image_requests.clear();
    gpu.record(&mut host, [packing_area(&mask(0), 0)], |_| 0.5);
    assert_packing_pixels(&render_frame(&mut gpu), &[packing_alpha(0)]);
    assert_eq!(host.image_requests, [0]);
}

#[test]
#[ignore = "Requires GPU or software renderer (wgpu adapter)"]
fn raster_packing_reuses_spare_slots_at_the_size_limit() {
    let mut gpu = packing_fixture(2048);
    let mut host = packing_host(&[[600, 600]; 10]);
    // Nine slots. After seeding both streams only one image per switch
    // should need a new upload, with four coming from spare slots.
    for (start, requests) in [(0, 5), (5, 5), (0, 1), (5, 1), (0, 1)] {
        let keys = start..start + 5;
        host.image_requests.clear();
        record_packing(
            &mut gpu,
            &mut host,
            &keys.clone().map(mask).collect::<Vec<_>>(),
        );
        assert_packing_pixels(
            &render_frame(&mut gpu),
            &keys.map(packing_alpha).collect::<Vec<_>>(),
        );
        assert_eq!(host.image_requests.len(), requests);
    }
}

#[test]
#[ignore = "Requires GPU or software renderer (wgpu adapter)"]
fn raster_unused_spare_expires_on_the_next_repack() {
    // Each wide image forces a repack. Only the narrow key 0 fits the
    // remaining space, so it has no competition for the spare slot.
    for use_spare in [false, true] {
        let mut gpu = packing_fixture(1024);
        let mut host = packing_host(&[[300, 700], [700, 700], [700, 700], [700, 700]]);
        record_packing(&mut gpu, &mut host, &[mask(0), mask(1)]);
        gpu.finish();
        record_packing(&mut gpu, &mut host, &[mask(2)]);
        gpu.finish();
        if use_spare {
            record_packing(&mut gpu, &mut host, &[mask(0)]);
            assert_packing_pixels(&render_frame(&mut gpu), &[packing_alpha(0)]);
        }
        assert_eq!(host.image_requests, [0, 1, 2]);
        record_packing(&mut gpu, &mut host, &[mask(3)]);
        gpu.finish();
        record_packing(&mut gpu, &mut host, &[mask(0)]);
        assert_packing_pixels(&render_frame(&mut gpu), &[packing_alpha(0)]);
        if use_spare {
            assert_eq!(host.image_requests, [0, 1, 2, 3]);
        } else {
            assert_eq!(host.image_requests, [0, 1, 2, 3, 0]);
        }
    }
}

#[test]
#[ignore = "Requires GPU or software renderer (wgpu adapter)"]
fn raster_packing_draws_all_feasible_streams_with_one_shot_images() {
    for (limit, sizes) in [
        (2048, &[[900, 100], [1200, 700], [800, 1500]][..]),
        (2048, &[[900, 700], [1200, 100], [800, 1500]][..]),
        (1024, &[[600, 510], [600, 509], [400, 508], [400, 507]][..]),
        // Scaled versions of column and corner cases from the small-board
        // audit. Each side including its trailing gutter scales by 170.
        (1024, &[[679, 1019], [339, 509], [339, 509]][..]),
        (1024, &[[679, 339], [509, 509], [339, 339], [509, 339]][..]),
    ] {
        let mut gpu = packing_fixture(limit);
        let mut host = packing_host(sizes);
        host.one_shot_images = true;
        let seeds: Vec<_> = (0..sizes.len()).map(mask).collect();
        let expected: Vec<_> = (0..sizes.len()).map(packing_alpha).collect();

        record_packing(&mut gpu, &mut host, &seeds);
        host.image_requests.sort_unstable();
        assert_eq!(host.image_requests, (0..sizes.len()).collect::<Vec<_>>());
        let pixels = render_frame(&mut gpu);
        assert_packing_pixels(&pixels, &expected);

        gpu.atlas.begin_frame();
        gpu.renderer
            .replay(&mut gpu.atlas, &gpu.viewport)
            .expect("all feasible images must be resident");
        assert!(render_frame(&mut gpu) == pixels);
    }
}

#[test]
#[ignore = "Requires GPU or software renderer (wgpu adapter)"]
fn raster_packing_keeps_better_partial_atlas_without_replacement() {
    let mut gpu = packing_fixture(2048);
    let mut sizes = [[256, 256]; 10];
    sizes[0] = [2048, 2048];
    let mut host = packing_host(&sizes);
    let seeds: Vec<_> = (0..sizes.len()).map(mask).collect();
    let mut expected: Vec<_> = (0..sizes.len()).map(packing_alpha).collect();
    expected[0] = 0;
    record_packing(&mut gpu, &mut host, &seeds);
    let pixels = render_frame(&mut gpu);
    assert_packing_pixels(&pixels, &expected);

    // A second renderer keeps a complete stream referencing a resident key.
    // Replacing the texture during an equal-scoring retry would invalidate it.
    let mut observer = TextRenderer::new(
        &mut gpu.atlas,
        &gpu.device,
        wgpu::MultisampleState::default(),
        None,
    );
    std::mem::swap(&mut gpu.renderer, &mut observer);
    record_packing(&mut gpu, &mut host, &seeds[1..2]);
    gpu.finish();
    std::mem::swap(&mut gpu.renderer, &mut observer);

    for _ in 0..2 {
        gpu.atlas.begin_frame();
        assert!(gpu.renderer.replay(&mut gpu.atlas, &gpu.viewport).is_err());
        host.image_requests.clear();
        gpu.record(
            &mut host,
            seeds
                .iter()
                .enumerate()
                .map(|(lane, seed)| packing_area(seed, lane)),
            |_| 0.5,
        );
        assert!(
            host.image_requests.is_empty(),
            "metrics suffice to retry placement"
        );
        assert!(render_frame(&mut gpu) == pixels);

        std::mem::swap(&mut gpu.renderer, &mut observer);
        gpu.atlas.begin_frame();
        gpu.renderer
            .replay(&mut gpu.atlas, &gpu.viewport)
            .expect("equal scores must preserve resident bindings");
        gpu.finish();
        std::mem::swap(&mut gpu.renderer, &mut observer);
    }

    // When the stream changes the omitted image can win. A failed
    // production must leave it retryable on the next prepare.
    host.one_shot_image = Some(0);
    host.image_requests.push(0);
    record_packing(&mut gpu, &mut host, &seeds[..1]);
    assert_packing_pixels(&render_frame(&mut gpu), &[0]);
    gpu.atlas.begin_frame();
    assert!(gpu.renderer.replay(&mut gpu.atlas, &gpu.viewport).is_err());
    host.one_shot_image = None;
    gpu.record(&mut host, [packing_area(&seeds[0], 0)], |_| 0.5);
    assert_eq!(host.image_requests, [0, 0, 0]);
    assert_packing_pixels(&render_frame(&mut gpu), &[packing_alpha(0)]);
}

#[test]
#[ignore = "Requires GPU or software renderer (wgpu adapter)"]
fn raster_packing_prioritizes_visible_occurrences_over_distinct_keys() {
    let mut gpu = packing_fixture(1024);
    let mut host = packing_host(&[[256, 256], [256, 256], [1024, 1024]]);
    let seeds = [mask(0), mask(1), mask(2), mask(2), mask(2)];
    record_packing(&mut gpu, &mut host, &seeds);
    assert_packing_pixels(
        &render_frame(&mut gpu),
        &[0, 0, packing_alpha(2), packing_alpha(2), packing_alpha(2)],
    );
}

#[test]
#[ignore = "Requires GPU or software renderer (wgpu adapter)"]
fn oversized_raster_is_settled_until_the_provider_changes() {
    let mut gpu = Fixture::with_limit(512);
    let mut host = Host {
        ready: true,
        ..Default::default()
    };
    gpu.atlas.set_raster_stamp(Some(RasterStamp {
        namespace: 1,
        generation: 0,
    }));
    gpu.atlas.begin_frame();
    gpu.record(&mut host, [area(&[mask(1)], None, 10.0)], |_| 0.5);
    gpu.finish();
    // Preparing again cannot make it fit, so neither path should retry.
    gpu.atlas.begin_frame();
    gpu.renderer
        .replay(&mut gpu.atlas, &gpu.viewport)
        .expect("the stream is as complete as it can be");
    gpu.finish();
    gpu.atlas.begin_frame();
    gpu.record(&mut host, [area(&[mask(1)], None, 10.0)], |_| 0.5);
    gpu.finish();
    assert_eq!(host.image_requests, [1]);

    gpu.atlas.set_raster_stamp(Some(RasterStamp {
        namespace: 1,
        generation: 1,
    }));
    gpu.atlas.begin_frame();
    assert!(gpu.renderer.replay(&mut gpu.atlas, &gpu.viewport).is_err());
    gpu.record(&mut host, [area(&[mask(1)], None, 10.0)], |_| 0.5);
    gpu.finish();
    assert_eq!(host.image_requests, [1, 1]);
}

#[test]
#[ignore = "Requires GPU or software renderer (wgpu adapter)"]
fn clipped_then_visible_bitmap_uses_one_shot_image_in_paint_order() {
    let mut gpu = Fixture::with_limit(1024);
    let mut host = Host {
        ready: true,
        one_shot_image: Some(1),
        ..Default::default()
    };
    gpu.atlas.set_raster_stamp(Some(RasterStamp {
        namespace: 1,
        generation: 0,
    }));
    // The first mask touches the right clip edge. Only the last occurrence
    // draws, and it must cover the intervening white vector glyph.
    gpu.atlas.begin_frame();
    gpu.record(
        &mut host,
        [
            area(&[mask(1)], None, 803.0),
            area(&[seed('H', 2)], None, 10.0),
            area(&[mask(1)], None, 10.0),
        ],
        |_| 0.5,
    );
    assert_eq!(host.image_requests, [1]);
    assert_eq!(visible_white(&mut gpu), 0);

    gpu.atlas.begin_frame();
    gpu.renderer
        .replay(&mut gpu.atlas, &gpu.viewport)
        .expect("the visible occurrence was packed");
    assert_eq!(visible_white(&mut gpu), 0);
}

#[test]
#[ignore = "Requires GPU or software renderer (wgpu adapter)"]
fn clipped_first_use_preserves_visible_bitmap_packing_order() {
    let mut gpu = Fixture::with_limit(1024);
    let mut host = Host {
        ready: true,
        one_shot_image: Some(1),
        ..Default::default()
    };
    // B and C fit side by side, with A below at y=601. Packing the
    // clipped A first would put C at y=601, where it cannot fit.
    for (key, size, color) in [
        (1, [600, 400], [255, 0, 0, 255]),
        (2, [400, 600], [0, 255, 0, 255]),
        (3, [600, 600], [0, 0, 255, 255]),
    ] {
        let pixels = vec![color; (size[0] * size[1]) as usize];
        host.images.insert(key, (size, pixels));
    }
    gpu.atlas.set_raster_stamp(Some(RasterStamp {
        namespace: 1,
        generation: 0,
    }));
    gpu.atlas.begin_frame();
    gpu.record(
        &mut host,
        [
            area(&[mask(1)], None, 800.0),
            area(&[mask(2)], None, 0.0),
            area(&[mask(3)], None, 200.0),
            area(&[mask(1)], None, 400.0),
        ],
        |_| 0.5,
    );
    assert_eq!(host.image_requests, [1, 2, 3]);
    let pixels = render_frame(&mut gpu);
    assert_eq!(pixels[100 * 800 + 100], [0, 255, 0, 255]);
    assert_eq!(pixels[100 * 800 + 300], [255, 0, 0, 255]);
    assert_eq!(pixels[100 * 800 + 500], [0, 0, 255, 255]);

    gpu.atlas.begin_frame();
    gpu.renderer
        .replay(&mut gpu.atlas, &gpu.viewport)
        .expect("all three visible bitmaps fit");
    assert!(render_frame(&mut gpu) == pixels);
}

const DEFERRED_LIMIT: usize = 16 * 1024 * 1024;

#[test]
#[ignore = "Requires GPU or software renderer (wgpu adapter)"]
fn raster_packing_bounds_visible_staging_and_pins_the_growth_trigger() {
    let mut gpu = packing_fixture(2048);
    let mut host = Host {
        ready: true,
        mask_capacities: HashMap::from([(0, DEFERRED_LIMIT), (1, 1)]),
        solid_masks: HashMap::from([(2, ([1024, 1024], 160)), (3, ([1023, 1024], 200))]),
        one_shot_image: Some(1),
        ..Default::default()
    };
    // The first pixel consumes the staging budget. The second spills to
    // an unused slot. Key 2 triggers growth, and key 3 has no append slot.
    record_packing(&mut gpu, &mut host, &[mask(0), mask(1), mask(2), mask(3)]);
    assert_eq!(host.image_requests, [0, 1, 2, 3, 3]);
    let pixels = render_frame(&mut gpu);
    for (lane, alpha) in [255, 255, 160, 200].into_iter().enumerate() {
        let x = lane * 8;
        let y = 110 - x;
        assert_eq!(pixels[y * 800 + x][3], alpha, "lane {lane}");
    }
    gpu.atlas.begin_frame();
    gpu.renderer
        .replay(&mut gpu.atlas, &gpu.viewport)
        .expect("all four images restored");
    assert!(render_frame(&mut gpu) == pixels);
}

#[test]
#[ignore = "Requires GPU or software renderer (wgpu adapter)"]
fn deferred_bitmaps_charge_capacity_and_release_it_at_first_visible_use() {
    let mut gpu = Fixture::with_limit(1024);
    let mut host = Host {
        ready: true,
        mask_capacities: HashMap::from([(1, DEFERRED_LIMIT - 1), (2, 1), (3, 1), (4, 1)]),
        ..Default::default()
    };
    gpu.atlas.set_raster_stamp(Some(RasterStamp {
        namespace: 1,
        generation: 0,
    }));
    // Key 2 fills the budget exactly. Key 3 exceeds it by one byte and
    // must be requested again. Drawing 2 frees a byte for key 4.
    gpu.atlas.begin_frame();
    gpu.record(
        &mut host,
        [
            area(&[mask(1), mask(2), mask(3)], None, 800.0),
            area(&[mask(2)], None, 20.0),
            area(&[mask(4)], None, 800.0),
            area(&[mask(3)], None, 30.0),
            area(&[mask(1)], None, 10.0),
            area(&[mask(4)], None, 40.0),
        ],
        |_| 0.5,
    );
    assert_eq!(host.image_requests, [1, 2, 3, 4, 3]);
    let pixels = render_frame(&mut gpu);
    for x in [10, 20, 30, 40] {
        assert_eq!(pixels[30 * 800 + x], [0, 0, 255, 255]);
    }
}

#[test]
#[ignore = "Requires GPU or software renderer (wgpu adapter)"]
fn oversized_deferred_bitmap_is_kept_alone_and_unavailable_fallback_blocks_replay() {
    let mut gpu = Fixture::with_limit(1024);
    let mut host = Host {
        ready: true,
        mask_capacities: HashMap::from([(1, DEFERRED_LIMIT + 1), (2, 1)]),
        one_shot_image: Some(2),
        ..Default::default()
    };
    gpu.atlas.set_raster_stamp(Some(RasterStamp {
        namespace: 1,
        generation: 0,
    }));
    gpu.atlas.begin_frame();
    gpu.record(
        &mut host,
        [
            area(&[mask(1), mask(2)], None, 800.0),
            area(&[mask(1)], None, 10.0),
            area(&[mask(2)], None, 20.0),
        ],
        |_| 0.5,
    );
    assert_eq!(host.image_requests, [1, 2, 2]);
    let pixels = render_frame(&mut gpu);
    assert_eq!(pixels[30 * 800 + 10], [0, 0, 255, 255]);
    assert_eq!(pixels[30 * 800 + 20][3], 0);

    gpu.atlas.begin_frame();
    assert!(gpu.renderer.replay(&mut gpu.atlas, &gpu.viewport).is_err());
    host.one_shot_image = None;
    gpu.record(
        &mut host,
        [area(&[mask(1)], None, 10.0), area(&[mask(2)], None, 20.0)],
        |_| 0.5,
    );
    assert_eq!(host.image_requests, [1, 2, 2, 2]);
    assert_eq!(render_frame(&mut gpu)[30 * 800 + 20], [0, 0, 255, 255]);
}

#[test]
#[ignore = "Requires GPU or software renderer (wgpu adapter)"]
fn repack_keeps_its_trigger_alongside_a_full_deferred_budget() {
    let mut gpu = Fixture::with_limit(1024);
    let mut host = Host {
        ready: true,
        mask_capacities: HashMap::from([(1, DEFERRED_LIMIT)]),
        one_shot_image: Some(2),
        ..Default::default()
    };
    gpu.atlas.set_raster_stamp(Some(RasterStamp {
        namespace: 1,
        generation: 0,
    }));
    // Leave a stale 700x700 slot. Key 2 needs a fresh texture while key 1
    // is still waiting for its visible placement.
    gpu.atlas.begin_frame();
    gpu.record(&mut host, [area(&[mask(0)], None, 10.0)], |_| 0.5);
    gpu.finish();
    gpu.atlas.begin_frame();
    gpu.record(
        &mut host,
        [
            area(&[mask(1)], None, 800.0),
            area(&[mask(2)], None, 10.0),
            area(&[mask(1)], None, 750.0),
        ],
        |_| 0.5,
    );
    assert_eq!(host.image_requests, [0, 1, 2]);
    let pixels = render_frame(&mut gpu);
    assert_eq!(pixels[30 * 800 + 10], [0, 0, 255, 255]);
    assert_eq!(pixels[30 * 800 + 750], [0, 0, 255, 255]);

    gpu.atlas.begin_frame();
    gpu.renderer
        .replay(&mut gpu.atlas, &gpu.viewport)
        .expect("both images survived repacking");
    gpu.finish();
}

#[test]
#[ignore = "Requires GPU or software renderer (wgpu adapter)"]
fn clipped_bitmaps_are_produced_once() {
    let mut gpu = Fixture::with_limit(1024);
    let mut host = Host {
        ready: true,
        ..Default::default()
    };
    gpu.atlas.set_raster_stamp(Some(RasterStamp {
        namespace: 1,
        generation: 0,
    }));
    for _ in 0..3 {
        gpu.atlas.begin_frame();
        gpu.record(&mut host, [area(&[mask(1)], None, 1200.0)], |_| 0.5);
        gpu.finish();
    }
    assert_eq!(host.image_requests, [1]);

    // Its pixels were not kept, so becoming visible costs one more request.
    gpu.atlas.begin_frame();
    gpu.record(&mut host, [area(&[mask(1)], None, 10.0)], |_| 0.5);
    assert_eq!(host.image_requests, [1, 1]);
    assert_eq!(visible_white(&mut gpu), 0);

    // Now it is packed. Clip it again and let another mask take the only
    // space. The repack and later records must cull it from memory.
    host.image_requests.clear();
    for _ in 0..2 {
        gpu.atlas.begin_frame();
        gpu.record(
            &mut host,
            [area(&[mask(1)], None, 1200.0), area(&[mask(2)], None, 10.0)],
            |_| 0.5,
        );
        assert_eq!(visible_white(&mut gpu), 0);
    }
    assert_eq!(host.image_requests, [2]);
}

#[test]
#[ignore = "Requires GPU or software renderer (wgpu adapter)"]
fn bitmaps_touching_the_clip_edge_take_no_atlas_space() {
    let mut gpu = Fixture::with_limit(1024);
    let mut host = Host {
        ready: true,
        ..Default::default()
    };
    gpu.atlas.set_raster_stamp(Some(RasterStamp {
        namespace: 1,
        generation: 0,
    }));
    // The bearing of -3 puts the first mask's left edge exactly at x=800.
    // Only one mask fits in the atlas.
    gpu.atlas.begin_frame();
    gpu.record(
        &mut host,
        [area(&[mask(1)], None, 803.0), area(&[mask(2)], None, 10.0)],
        |_| 0.5,
    );
    let pixels = render_frame(&mut gpu);
    assert_eq!(pixels[30 * 800 + 10], [0, 0, 255, 255]);
    gpu.atlas.begin_frame();
    gpu.renderer
        .replay(&mut gpu.atlas, &gpu.viewport)
        .expect("nothing visible is missing");
    gpu.finish();
}

#[test]
#[ignore = "Requires GPU or software renderer (wgpu adapter)"]
fn clipped_bitmaps_cannot_displace_visible_ones_at_capacity() {
    let mut gpu = Fixture::with_limit(1024);
    let mut host = Host {
        ready: true,
        ..Default::default()
    };
    gpu.atlas.set_raster_stamp(Some(RasterStamp {
        namespace: 1,
        generation: 0,
    }));
    // Only one mask fits. Move that cached mask offscreen and submit a
    // second clipped cache miss before the visible glyph.
    gpu.atlas.begin_frame();
    gpu.record(&mut host, [area(&[mask(1)], None, 10.0)], |_| 0.5);
    gpu.finish();
    gpu.atlas.begin_frame();
    gpu.record(
        &mut host,
        [
            area(&[mask(1), mask(2)], None, 1200.0),
            area(&[mask(3)], None, 10.0),
        ],
        |_| 0.5,
    );
    let pixels = render_frame(&mut gpu);
    assert_eq!(pixels[30 * 800 + 10], [0, 0, 255, 255]);
    gpu.atlas.begin_frame();
    gpu.renderer
        .replay(&mut gpu.atlas, &gpu.viewport)
        .expect("visible stream replays");
    gpu.finish();
}

/// Draw one bitmap at (10, 30) in a small viewport with the given scroll.
fn draw_bitmap(gpu: &mut Fixture, host: &mut Host, key: usize, scroll: [f32; 2]) -> Vec<[u8; 4]> {
    let resolution = Resolution {
        width: 64,
        height: 48,
    };
    gpu.viewport.update(&gpu.queue, resolution);
    gpu.viewport.set_scroll_offset(&gpu.queue, scroll);
    gpu.atlas.begin_frame();
    gpu.record(host, [area(&[mask(key)], None, 10.0)], |_| 0.5);
    render_frame(gpu)
}

#[test]
#[ignore = "Requires GPU or software renderer (wgpu adapter)"]
fn fractional_scroll_translates_bitmaps_over_transparency() {
    // Alpha for each texel. Every size has an edge on each side of the
    // filter, down to a single texel that is all edge.
    let images: [([u32; 2], &[u8]); 5] = [
        ([1, 1], &[255]),
        ([1, 3], &[255, 40, 200]),
        ([3, 1], &[255, 40, 200]),
        ([2, 2], &[255, 0, 90, 180]),
        ([4, 3], &[128; 12]),
    ];
    let mut host = Host {
        ready: true,
        ..Default::default()
    };
    for (key, (size, alpha)) in images.iter().enumerate() {
        let pixels = alpha.iter().map(|&a| [a; 4]).collect();
        host.images.insert(key, (*size, pixels));
    }
    for count in [1, 4] {
        let mut gpu = Fixture::with_options(
            1024,
            wgpu::MultisampleState {
                count,
                ..Default::default()
            },
        );
        gpu.atlas.set_raster_stamp(Some(RasterStamp {
            namespace: 1,
            generation: 0,
        }));
        for (key, (size, alpha)) in images.iter().enumerate() {
            for scroll in [
                [0.0, 0.0],
                [3.0, -2.0],
                [0.25, 0.0],
                [-0.25, 0.0],
                [0.0, 0.5],
                [0.25, -0.75],
                // The smallest and largest phase, where a tap is easily lost.
                [1.0 / 256.0, 0.0],
                [0.0, 255.0 / 256.0],
            ] {
                let actual = draw_bitmap(&mut gpu, &mut host, key, scroll);
                for (i, pixel) in actual.iter().enumerate() {
                    // Overlap of this pixel with each translated texel.
                    let [x, y] = [(i % 64) as f32, (i / 64) as f32];
                    let mut expected = 0.0;
                    for (t, &a) in alpha.iter().enumerate() {
                        let u = (t as u32 % size[0]) as f32 + 10.0 + scroll[0];
                        let v = (t as u32 / size[0]) as f32 + 30.0 + scroll[1];
                        let overlap =
                            (1.0 - (x - u).abs()).max(0.0) * (1.0 - (y - v).abs()).max(0.0);
                        expected += overlap * f32::from(a);
                    }
                    let got = f32::from(pixel[3]);
                    assert!(
                        (got - expected).abs() <= 1.0
                            && (expected > 0.0 || got == 0.0)
                            && (expected < 0.9 || got > 0.0),
                        "{count}x, image {key}, scroll {scroll:?}, pixel ({x}, {y}): \
                         alpha {got}, expected {expected}"
                    );
                }
            }
        }
    }
}

#[test]
#[ignore = "Requires GPU or software renderer (wgpu adapter)"]
fn bitmap_pixels_do_not_depend_on_atlas_position() {
    let glyph = vec![[255, 0, 0, 255], [0, 64, 0, 64], [0, 0, 255, 255]];
    // Drawn first, each of these moves the glyph somewhere else: flush with
    // the right edge, a row down, and into a texture that is not a power of
    // two wide.
    let fillers = [[1020, 1], [1023, 5], [1, 2500]];
    let new = || {
        let mut gpu = Fixture::new();
        gpu.atlas.set_raster_stamp(Some(RasterStamp {
            namespace: 1,
            generation: 0,
        }));
        gpu
    };
    let mut host = Host {
        ready: true,
        ..Default::default()
    };
    host.images.insert(0, ([3, 1], glyph));
    for (i, size) in fillers.iter().enumerate() {
        let pixels = vec![[255; 4]; (size[0] * size[1]) as usize];
        host.images.insert(i + 1, (*size, pixels));
    }
    for scroll in [
        [0.0, 0.0],
        [0.25, 0.0],
        [0.0, -0.375],
        [129.0 / 65536.0, 0.6],
        [255.0 / 256.0, 1.0 / 256.0],
    ] {
        let control = draw_bitmap(&mut new(), &mut host, 0, scroll);
        assert!(control.iter().any(|p| p[3] > 0));
        for (i, size) in fillers.iter().enumerate() {
            let mut gpu = new();
            draw_bitmap(&mut gpu, &mut host, i + 1, scroll);
            let moved = draw_bitmap(&mut gpu, &mut host, 0, scroll);
            assert!(control == moved, "scroll {scroll:?} after {size:?}");
        }
    }
}

#[test]
#[ignore = "Requires GPU or software renderer (wgpu adapter)"]
fn mixed_paint_order() {
    let mut gpu = Fixture::new();
    gpu.viewport.update(
        &gpu.queue,
        Resolution {
            width: 64,
            height: 48,
        },
    );
    let mut host = Host {
        ready: true,
        ..Default::default()
    };
    gpu.atlas.set_raster_stamp(Some(RasterStamp {
        namespace: 1,
        generation: 0,
    }));
    let v = seed('H', 0);
    let r = Seed {
        id: u32::from(u16::MAX) + 1,
        metadata: 1,
    };
    let white = Color::rgb(255, 255, 255);
    let outline = [TextDecoration::outline(white, 1.0)];
    let ring = [TextDecoration::ring(white, 1.0)];
    let blur = [TextDecoration::blurred_shadow(white, 12.0, 5.0, 1.0)];
    let mut plain = 0;
    for decorations in [&[][..], &outline, &ring, &blur] {
        let mut draw = |sources: &[&[Seed]]| {
            gpu.atlas.begin_frame();
            gpu.record(
                &mut host,
                sources.iter().map(|s| TextArea {
                    decorations,
                    ..area(s, None, 10.0)
                }),
                |_| 0.5,
            );
            let fresh = visible_white(&mut gpu);
            gpu.atlas.begin_frame();
            gpu.renderer
                .replay(&mut gpu.atlas, &gpu.viewport)
                .expect("replay");
            assert_eq!(visible_white(&mut gpu), fresh, "replay {decorations:?}");
            fresh
        };
        let control = draw(&[&[v]]);
        if decorations.is_empty() {
            assert!(control > 0);
            plain = control;
        } else {
            assert!(control > plain, "missing decoration {decorations:?}");
        }
        assert_eq!(draw(&[&[v], &[r]]), 0, "last area covers H");
        assert_eq!(
            draw(&[&[r], &[v]]),
            control,
            "last area paints H and its underlays"
        );
        assert_eq!(draw(&[&[v, r]]), 0, "last glyph covers H");
        // Underlays precede both fills. Ring owns the fill.
        let foreground = if decorations == ring { control } else { plain };
        assert_eq!(draw(&[&[r, v]]), foreground, "last glyph paints H");
        assert_eq!(draw(&[&[r, v, r, v]]), foreground, "alternating fills");
    }

    // The second distinct 700px mask forces atlas growth. Only that
    // mask should erase the right H, even with an empty image between runs.
    host.empty_image = Some(3);
    host.image_requests.clear();
    let right = seed('H', 1);
    let second = Seed { metadata: 2, ..r };
    let empty = Seed { metadata: 3, ..r };
    gpu.atlas.begin_frame();
    gpu.record(
        &mut host,
        [
            area(&[r, v, empty, right], None, 10.0),
            area(&[second], None, 40.0),
        ],
        |_| 0.5,
    );
    assert_eq!(
        host.image_requests,
        [3, 2],
        "growth copies the resident and asks for the empty image only once"
    );
    assert_eq!(visible_white(&mut gpu), plain);
    gpu.atlas.begin_frame();
    gpu.renderer
        .replay(&mut gpu.atlas, &gpu.viewport)
        .expect("replay after growth");
    assert_eq!(visible_white(&mut gpu), plain);
}

#[test]
#[ignore = "Requires GPU or software renderer (wgpu adapter)"]
fn ring_preserves_subpixel_stem_coverage() {
    let mut gpu = Fixture::new();
    let mut host = Host {
        ready: true,
        ..Default::default()
    };
    gpu.viewport.update(
        &gpu.queue,
        Resolution {
            width: 64,
            height: 48,
        },
    );
    for (hint, left) in [
        (false, 10.0),
        (true, 10.0),
        (true, 10.25),
        (true, 10.5),
        (true, 10.75),
    ] {
        gpu.viewport.set_msaa_hint(&gpu.queue, hint);
        let mut measure = |decorations: &[TextDecoration]| {
            gpu.atlas.begin_frame();
            gpu.record(
                &mut host,
                [TextArea {
                    scale: 0.2,
                    decorations,
                    ..area(&[seed('I', 0)], None, left)
                }],
                |_| 0.5,
            );
            render_frame(&mut gpu)
        };
        // Inter I at 4.8px is narrower than one pixel. Only the white fill
        // contributes green, regardless of how far the red ring extends.
        let plain = measure(&[]);
        let ring = measure(&[TextDecoration::ring(Color::rgb(255, 0, 0), 1.0)]);
        assert!(plain.iter().any(|p| p[1] > 0));
        for (a, b) in plain.iter().zip(ring) {
            assert!(
                a[1].abs_diff(b[1]) <= 1,
                "hint {hint}, x={left}: green changed from {a:?} to {b:?}"
            );
        }
    }
}

#[test]
#[ignore = "Requires GPU or software renderer (wgpu adapter)"]
fn full_width_shadow_matches_untiled_control_at_seam() {
    let draw = |limit| {
        let mut gpu = Fixture::with_limit(limit);
        gpu.viewport.update(
            &gpu.queue,
            Resolution {
                width: 2048,
                height: 64,
            },
        );
        let mut host = Host {
            ready: true,
            ..Default::default()
        };
        gpu.atlas.begin_frame();
        // The outer glyphs force a full-width mask. The middle one crosses
        // the tile boundary at x=1024. The shadow extends below the fill.
        gpu.record(
            &mut host,
            [TextArea {
                bounds: TextBounds {
                    left: 0,
                    top: 0,
                    right: 2048,
                    bottom: 64,
                },
                decorations: &[TextDecoration::blurred_shadow(
                    Color::rgb(255, 0, 0),
                    0.25,
                    12.5,
                    2.0,
                )],
                ..area(&[seed('H', 0), seed('H', 34), seed('H', 68)], None, 0.0)
            }],
            |_| 0.5,
        );
        render_frame(&mut gpu)
    };
    let control = draw(4096);
    let tiled = draw(2048);
    assert!(control[40 * 2048 + 1024][3] > 32, "shadow must cross seam");
    for (i, (a, b)) in control.iter().zip(tiled).enumerate() {
        assert!(
            a[3].abs_diff(b[3]) <= 2,
            "alpha at pixel {i}: {a:?} vs {b:?}"
        );
    }
}
