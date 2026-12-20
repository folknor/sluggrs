//! GPU acceptance using only neutral layout descriptors and host providers.

use std::sync::Arc;

use sluggrs::outline;
use sluggrs::renderer::{
    Cache, Color, Face, Glyph, RasterImage, RasterPlacement, RasterResult, RasterStamp, Resolution,
    Run, SourceIdentity, TextArea, TextAtlas, TextBounds, TextHost, TextRenderer, Viewport,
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
                    color: None,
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
        self.image_requests.push(*key);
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
}

impl Fixture {
    fn new() -> Self {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            force_fallback_adapter: true,
            ..Default::default()
        }))
        .expect("GPU fixture adapter");
        let (device, queue) =
            pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default()))
                .expect("GPU fixture device");
        let cache = Cache::new(&device);
        let mut atlas =
            TextAtlas::new(&device, &queue, &cache, wgpu::TextureFormat::Bgra8UnormSrgb);
        let renderer =
            TextRenderer::new(&mut atlas, &device, wgpu::MultisampleState::default(), None);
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
    assert!(
        host.image_requests.len() > 2,
        "raster growth must restart packing"
    );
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
