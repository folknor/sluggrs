//! CPU prepare and process memory under repeated raster atlas pressure.
//!
//! Run with `brokkr bench raster-pressure`. The device limits the atlas to
//! 2048x2048. The stream requests 64 visible 600x600 masks, of which only
//! nine fit with gutters. After every prepare, submit and drain the queue.
//! Separate workloads measure incremental growth and alternating layouts on
//! a shared atlas with a deterministic per-pixel provider. No draw pass is
//! needed to exercise raster staging and texture uploads.

use std::{
    ops::Range,
    sync::Arc,
    time::{Duration, Instant},
};

use sluggrs::renderer::{
    Cache, Color, Face, Glyph, RasterImage, RasterPlacement, RasterResult, RasterStamp, Resolution,
    Run, TextArea, TextAtlas, TextBounds, TextHost, TextRenderer, Viewport,
};

const ATLAS_LIMIT: u32 = 2048;
const MASK_SIZE: u32 = 600;
const DISTINCT: usize = 64;
const FRAMES: usize = 12;
const VIEW_SIZE: u32 = 800;

#[derive(Default)]
struct Host {
    requests: usize,
    expensive: bool,
    size: u32,
}

impl TextHost for Host {
    type Source = Range<usize>;
    type RasterToken = usize;
    type ImageKey = usize;

    fn visit_runs(&mut self, keys: &Range<usize>, visit: &mut dyn FnMut(Run<usize>)) {
        visit(Run {
            top: 0.0,
            height: self.size as f32,
            baseline: 0.0,
            coverage: None,
            glyphs: keys
                .clone()
                .map(|key| Glyph {
                    face: 0,
                    id: u32::from(u16::MAX) + 1,
                    variations: Some(Default::default()),
                    synthetic_italic: false,
                    position: [0.0; 2],
                    size: self.size as f32,
                    color: None,
                    metadata: key,
                    coverage: None,
                    raster_token: key,
                })
                .collect(),
        });
    }

    fn face(&mut self, _: u64) -> Option<Face> {
        Some(Face {
            bytes: Arc::new(include_bytes!("../../../examples/fonts/InterVariable.ttf")),
            index: 0,
            default_variations: Default::default(),
        })
    }

    fn raster_placement(
        &mut self,
        key: &usize,
        _: [f32; 2],
        _: f32,
        _: f32,
    ) -> Option<RasterPlacement<usize>> {
        Some(RasterPlacement {
            key: *key,
            origin: [(key % 8 * 20) as i32, (key / 8 % 8 * 20) as i32],
        })
    }

    fn raster_image(&mut self, key: &usize) -> RasterResult {
        self.requests += 1;
        let pixel_count = (self.size * self.size) as usize;
        let pixels = if self.expensive {
            (0..pixel_count)
                .scan(*key as u32 + 1, |state, _| {
                    // Stateful integer mixing models a repeatable decode cost.
                    *state ^= *state << 13;
                    *state ^= *state >> 17;
                    *state ^= *state << 5;
                    Some((*state >> 24) as u8)
                })
                .collect()
        } else {
            vec![128 + (*key % 64) as u8; pixel_count]
        };
        RasterResult::Image(RasterImage {
            size: [self.size; 2],
            bearing: [0; 2],
            stride: self.size as usize,
            color: false,
            pixels,
        })
    }
}

#[derive(Clone, Copy, Default)]
struct Memory {
    rss_kib: u64,
    hwm_kib: u64,
}

impl Memory {
    fn read() -> Option<Self> {
        let status = std::fs::read_to_string("/proc/self/status").ok()?;
        let kib = |field| -> Option<u64> {
            status
                .lines()
                .find_map(|line| line.strip_prefix(field))?
                .split_whitespace()
                .next()?
                .parse()
                .ok()
        };
        Some(Self {
            rss_kib: kib("VmRSS:")?,
            hwm_kib: kib("VmHWM:")?,
        })
    }

    fn max(self, other: Self) -> Self {
        Self {
            rss_kib: self.rss_kib.max(other.rss_kib),
            hwm_kib: self.hwm_kib.max(other.hwm_kib),
        }
    }

    fn report(self, phase: &str) {
        eprintln!("{phase}_rss_kib={}", self.rss_kib);
        eprintln!("{phase}_hwm_kib={}", self.hwm_kib);
    }
}

#[cfg(feature = "hotpath-alloc")]
#[path = "support/alloc.rs"]
mod alloc;

fn main() {
    let _guard = hotpath::HotpathGuardBuilder::new("sluggrs_cosmic::raster_pressure")
        .functions_limit(0)
        .build();
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
    let adapter = pollster::block_on(instance.request_adapter(&Default::default()))
        .expect("offscreen GPU adapter");
    eprintln!("adapter={}", adapter.get_info().name);
    let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        required_limits: wgpu::Limits {
            max_texture_dimension_2d: ATLAS_LIMIT,
            ..Default::default()
        },
        ..Default::default()
    }))
    .expect("offscreen GPU device");
    let cache = Cache::new(&device);
    let mut atlas =
        TextAtlas::<usize>::new(&device, &queue, &cache, wgpu::TextureFormat::Bgra8UnormSrgb);
    atlas.set_raster_stamp(Some(RasterStamp {
        namespace: 0,
        generation: 0,
    }));
    let mut viewport = Viewport::new(&device, &cache);
    viewport.update(
        &queue,
        Resolution {
            width: VIEW_SIZE,
            height: VIEW_SIZE,
        },
    );
    let mut renderer =
        TextRenderer::new(&mut atlas, &device, wgpu::MultisampleState::default(), None);
    let drain = |encoder: wgpu::CommandEncoder| {
        let submission = queue.submit([encoder.finish()]);
        device
            .poll(wgpu::PollType::Wait {
                submission_index: Some(submission),
                timeout: None,
            })
            .expect("drain raster uploads");
    };
    drain(device.create_command_encoder(&Default::default()));

    let baseline = Memory::read();
    let mut host = Host {
        size: MASK_SIZE,
        ..Default::default()
    };
    let mut warm_time = Duration::ZERO;
    let mut warm_before_submit = Memory::default();
    let mut warm_after_drain = Memory::default();
    let mut cold_requests = 0;
    let started = Instant::now();
    for frame in 0..FRAMES {
        atlas.begin_frame();
        assert!(
            frame == 0 || renderer.replay(&mut atlas, &viewport).is_err(),
            "the pressure stream should remain incomplete",
        );
        let mut encoder = device.create_command_encoder(&Default::default());
        let record_started = Instant::now();
        record(
            &queue,
            &mut host,
            &mut atlas,
            &mut renderer,
            &viewport,
            &(0..DISTINCT),
        );
        let record_time = record_started.elapsed();
        atlas.finish_frame(&device, &queue, &mut encoder, [&mut renderer]);
        let before_submit = Memory::read();
        drain(encoder);
        let after_drain = Memory::read();
        atlas.trim();

        if frame == 0 {
            cold_requests = host.requests;
            eprintln!("cold_record_us={:.2}", record_time.as_secs_f64() * 1e6);
            if let (Some(before), Some(after)) = (before_submit, after_drain) {
                before.report("cold_before_submit");
                after.report("cold_after_drain");
            }
        } else {
            warm_time += record_time;
            if let (Some(before), Some(after)) = (before_submit, after_drain) {
                warm_before_submit = warm_before_submit.max(before);
                warm_after_drain = warm_after_drain.max(after);
            }
        }
    }

    eprintln!(
        "pressure_elapsed_ms={:.2}",
        started.elapsed().as_secs_f64() * 1e3
    );
    eprintln!("atlas_limit={ATLAS_LIMIT}");
    eprintln!("mask_size={MASK_SIZE}");
    eprintln!("distinct_images={DISTINCT}");
    eprintln!("frames={FRAMES}");
    eprintln!("cold_image_requests={cold_requests}");
    eprintln!("warm_image_requests={}", host.requests - cold_requests);
    eprintln!(
        "warm_record_avg_us={:.2}",
        warm_time.as_secs_f64() * 1e6 / (FRAMES - 1) as f64
    );
    // RSS is sampled around each drain. The process high-water mark can also
    // capture short-lived CPU-side conversion or driver staging allocations.
    if let Some(baseline) = baseline {
        baseline.report("baseline");
        warm_before_submit.report("warm_max_before_submit");
        warm_after_drain.report("warm_max_after_drain");
    }

    let measure = |name: &str, frames: &[(usize, Range<usize>)], warmup, size, expensive| {
        // Reset between workloads while keeping device and pipeline caches warm.
        let mut atlas =
            TextAtlas::new(&device, &queue, &cache, wgpu::TextureFormat::Bgra8UnormSrgb);
        atlas.set_raster_stamp(Some(RasterStamp {
            namespace: 0,
            generation: 0,
        }));
        let mut renderers = [0, 1].map(|_| {
            TextRenderer::new(&mut atlas, &device, wgpu::MultisampleState::default(), None)
        });
        let mut host = Host {
            expensive,
            size,
            ..Default::default()
        };
        let mut requests = 0;
        let mut record_time = Duration::ZERO;
        let mut drained_time = Duration::ZERO;
        for (index, (renderer, keys)) in frames.iter().enumerate() {
            atlas.begin_frame();
            let mut encoder = device.create_command_encoder(&Default::default());
            let before_requests = host.requests;
            let started = Instant::now();
            let renderer = &mut renderers[*renderer];
            record(&queue, &mut host, &mut atlas, renderer, &viewport, keys);
            let record_elapsed = started.elapsed();
            atlas.finish_frame(&device, &queue, &mut encoder, [renderer]);
            drain(encoder);
            if index >= warmup {
                requests += host.requests - before_requests;
                record_time += record_elapsed;
                drained_time += started.elapsed();
            }
            atlas.trim();
        }
        let count = frames.len() - warmup;
        eprintln!("{name}_frames={count}");
        eprintln!("{name}_mask_size={size}");
        eprintln!("{name}_image_requests={requests}");
        eprintln!(
            "{name}_record_avg_us={:.2}",
            record_time.as_secs_f64() * 1e6 / count as f64
        );
        eprintln!(
            "{name}_drained_avg_us={:.2}",
            drained_time.as_secs_f64() * 1e6 / count as f64
        );
    };
    // One resident mask at 1024; three more force growth and all four fit.
    measure(
        "incremental_growth",
        &[(0, 0..1), (0, 0..4)],
        1,
        MASK_SIZE,
        true,
    );
    // The second renderer forces growth. Both sets can coexist at 2048.
    let shared_fit: Vec<_> = (0..6).flat_map(|_| [(0, 0..1), (1, 1..5)]).collect();
    measure("shared_fit", &shared_fit, 1, MASK_SIZE, true);
    // All eight fit. Each one-mask frame falls below the trim threshold.
    let shared_trim: Vec<_> = (0..6).flat_map(|_| [(0, 0..1), (1, 1..8)]).collect();
    measure("shared_trim", &shared_trim, 1, MASK_SIZE, true);
    // Each renderer fits, but their ten distinct masks cannot coexist.
    let shared_full: Vec<_> = (0..6).flat_map(|_| [(0, 0..5), (1, 5..10)]).collect();
    measure("shared_overflow", &shared_full, 1, MASK_SIZE, true);
    measure("spare_returning_600", &shared_full, 1, MASK_SIZE, false);

    // At 96px with gutters a 2048 atlas holds 441 masks. The two
    // renderers need 450 distinct masks in total, but only 225 each.
    let shared_small: Vec<_> = (0..6).flat_map(|_| [(0, 0..225), (1, 225..450)]).collect();
    measure("spare_returning_96", &shared_small, 1, 96, false);

    // At 32px the atlas holds 3844 masks. Stress per-copy overhead.
    let tiny: Vec<_> = (0..6)
        .flat_map(|_| [(0, 0..1950), (1, 1950..3900)])
        .collect();
    measure("spare_returning_32", &tiny, 1, 32, false);

    // Like shared_full, each frame needs five 600px slots. Every key is
    // new, so slot retention can never save a subsequent provider call.
    let disjoint: Vec<_> = (0..12)
        .map(|frame| (frame % 2, frame * 5..(frame + 1) * 5))
        .collect();
    measure("spare_disjoint_600", &disjoint, 1, MASK_SIZE, false);
    for (size, count) in [(96, 225), (32, 1950)] {
        let frames: Vec<_> = (0..12)
            .map(|frame| (frame % 2, frame * count..(frame + 1) * count))
            .collect();
        measure(&format!("spare_disjoint_{size}"), &frames, 1, size, false);
    }
    eprintln!("elapsed_ms={:.2}", started.elapsed().as_secs_f64() * 1e3);
}

fn record(
    queue: &wgpu::Queue,
    host: &mut Host,
    atlas: &mut TextAtlas<usize>,
    renderer: &mut TextRenderer<usize, usize>,
    viewport: &Viewport,
    keys: &Range<usize>,
) {
    renderer
        .record_with_depth(
            queue,
            host,
            atlas,
            viewport,
            [TextArea {
                source: keys,
                identity: None,
                left: 0.0,
                top: 0.0,
                scale: 1.0,
                bounds: TextBounds {
                    left: 0,
                    top: 0,
                    right: VIEW_SIZE as i32,
                    bottom: VIEW_SIZE as i32,
                },
                default_color: Color::rgb(255, 255, 255),
                decorations: &[],
            }],
            |_| 0.0,
        )
        .expect("record the pressure stream");
}
