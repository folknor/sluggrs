#![allow(clippy::unwrap_used)]
//! GPU timing of the raster fallback shader.
//!
//! Tiles an offscreen 1080p target with synthetic bitmap glyphs, several
//! layers deep, and times the render pass with timestamp queries. Frames
//! alternate between whole-pixel and fractional scroll, so that GPU clock
//! changes affect both alike.
//!
//! Run with `brokkr bench bitmap`.

use std::time::Instant;

use sluggrs::renderer::{
    Cache, Color, Face, Glyph, RasterImage, RasterPlacement, RasterResult, RasterStamp, Resolution,
    Run, TextArea, TextAtlas, TextBounds, TextHost, TextRenderer, Viewport,
};

const WIDTH: u32 = 1920;
const HEIGHT: u32 = 1080;
const SIZE: u32 = 64;
const LAYERS: u32 = 8;
const DISTINCT: usize = 32;
const WARMUP_FRAMES: usize = 50;
const BENCH_FRAMES: usize = 300;
/// Whole-pixel and fractional scroll. Both offsets cover the same tiles.
const SCROLLS: [f32; 2] = [0.0, 0.25];

/// Lays out a grid of bitmaps and draws a translucent pattern into each.
struct Host;

impl TextHost for Host {
    type Source = ();
    type RasterToken = u32;
    type ImageKey = usize;

    fn visit_runs(&mut self, (): &(), visit: &mut dyn FnMut(Run<u32>)) {
        let tiles = WIDTH.div_ceil(SIZE) * HEIGHT.div_ceil(SIZE) * LAYERS;
        visit(Run {
            top: 0.0,
            height: HEIGHT as f32,
            baseline: 0.0,
            coverage: None,
            glyphs: (0..tiles)
                .map(|tile| Glyph {
                    face: 0,
                    // Beyond the outline ID range, so always a bitmap.
                    id: u32::from(u16::MAX) + 1,
                    variations: Some(Default::default()),
                    synthetic_italic: false,
                    position: [0.0, 0.0],
                    size: SIZE as f32,
                    color: None,
                    metadata: 0,
                    coverage: None,
                    raster_token: tile,
                })
                .collect(),
        });
    }

    fn face(&mut self, _: u64) -> Option<Face> {
        None
    }

    fn raster_placement(
        &mut self,
        tile: &u32,
        _: [f32; 2],
        _: f32,
        _: f32,
    ) -> Option<RasterPlacement<usize>> {
        let columns = WIDTH.div_ceil(SIZE);
        let rows = HEIGHT.div_ceil(SIZE);
        Some(RasterPlacement {
            key: *tile as usize % DISTINCT,
            origin: [
                (tile % columns * SIZE) as i32,
                (tile / columns % rows * SIZE) as i32,
            ],
        })
    }

    fn raster_image(&mut self, key: &usize) -> RasterResult {
        let pixels = (0..SIZE * SIZE)
            .flat_map(|i| {
                let value = ((i % SIZE) ^ (i / SIZE)) as u8;
                [value, value / 2, *key as u8, 128]
            })
            .collect();
        RasterResult::Image(RasterImage {
            size: [SIZE; 2],
            bearing: [0, 0],
            stride: SIZE as usize * 4,
            color: true,
            pixels,
        })
    }
}

fn main() {
    env_logger::init();

    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
    let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
        power_preference: wgpu::PowerPreference::HighPerformance,
        ..Default::default()
    }))
    .expect("No suitable GPU adapter found");
    eprintln!("adapter={}", adapter.get_info().name);
    let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        label: Some("bitmap_bench"),
        required_features: wgpu::Features::TIMESTAMP_QUERY,
        ..Default::default()
    }))
    .expect("TIMESTAMP_QUERY device");

    let format = wgpu::TextureFormat::Bgra8UnormSrgb;
    let target = device
        .create_texture(&wgpu::TextureDescriptor {
            label: Some("bench target"),
            size: wgpu::Extent3d {
                width: WIDTH,
                height: HEIGHT,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        })
        .create_view(&wgpu::TextureViewDescriptor::default());
    let queries = device.create_query_set(&wgpu::QuerySetDescriptor {
        label: Some("timestamps"),
        ty: wgpu::QueryType::Timestamp,
        count: 2,
    });
    let buffer = |usage| {
        device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("timestamps"),
            size: 16,
            usage,
            mapped_at_creation: false,
        })
    };
    let resolve = buffer(wgpu::BufferUsages::QUERY_RESOLVE | wgpu::BufferUsages::COPY_SRC);
    let readback = buffer(wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ);

    let cache = Cache::new(&device);
    let mut atlas = TextAtlas::<usize>::new(&device, &queue, &cache, format);
    atlas.set_raster_stamp(Some(RasterStamp {
        namespace: 0,
        generation: 0,
    }));
    // One prepared stream per scroll offset, sharing the packed bitmaps.
    let streams = SCROLLS.map(|scroll| {
        let mut viewport = Viewport::new(&device, &cache);
        viewport.update(
            &queue,
            Resolution {
                width: WIDTH,
                height: HEIGHT,
            },
        );
        viewport.set_scroll_offset(&queue, [scroll; 2]);
        let mut renderer =
            TextRenderer::new(&mut atlas, &device, wgpu::MultisampleState::default(), None);
        let mut encoder = device.create_command_encoder(&Default::default());
        renderer
            .prepare(
                &device,
                &queue,
                &mut encoder,
                &mut Host,
                &mut atlas,
                &viewport,
                [TextArea {
                    source: &(),
                    identity: None,
                    left: 0.0,
                    top: 0.0,
                    scale: 1.0,
                    bounds: TextBounds::default(),
                    default_color: Color::rgb(255, 255, 255),
                    decorations: &[],
                }],
            )
            .expect("prepare failed");
        queue.submit([encoder.finish()]);
        (viewport, renderer)
    });

    let started = Instant::now();
    let mut times: [Vec<f64>; 2] = Default::default();
    for frame in 0..WARMUP_FRAMES + BENCH_FRAMES {
        for ((viewport, renderer), times) in streams.iter().zip(&mut times) {
            let mut encoder = device.create_command_encoder(&Default::default());
            {
                let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("bench pass"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &target,
                        resolve_target: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                            store: wgpu::StoreOp::Store,
                        },
                        depth_slice: None,
                    })],
                    timestamp_writes: Some(wgpu::RenderPassTimestampWrites {
                        query_set: &queries,
                        beginning_of_pass_write_index: Some(0),
                        end_of_pass_write_index: Some(1),
                    }),
                    ..Default::default()
                });
                renderer
                    .render(&atlas, viewport, &mut pass)
                    .expect("render failed");
            }
            encoder.resolve_query_set(&queries, 0..2, &resolve, 0);
            encoder.copy_buffer_to_buffer(&resolve, 0, &readback, 0, 16);
            queue.submit([encoder.finish()]);

            readback.slice(..).map_async(wgpu::MapMode::Read, |result| {
                result.expect("timestamp readback");
            });
            device
                .poll(wgpu::PollType::Wait {
                    submission_index: None,
                    timeout: None,
                })
                .expect("GPU wait");
            let ticks = {
                let data = readback.slice(..).get_mapped_range().unwrap();
                let stamps: &[u64] = bytemuck::cast_slice(&data);
                stamps[1].saturating_sub(stamps[0])
            };
            readback.unmap();
            if frame >= WARMUP_FRAMES && ticks > 0 {
                times.push(ticks as f64 * f64::from(queue.get_timestamp_period()) / 1000.0);
            }
        }
    }
    eprintln!("elapsed_ms={:.3}", started.elapsed().as_secs_f64() * 1000.0);

    eprintln!("bench_frames={BENCH_FRAMES}");
    eprintln!("layers={LAYERS}");
    for (name, times) in ["whole", "fractional"].iter().zip(&mut times) {
        assert!(!times.is_empty(), "no valid GPU timestamps");
        times.sort_unstable_by(f64::total_cmp);
        eprintln!("gpu_{name}_min_us={:.1}", times[0]);
        eprintln!("gpu_{name}_median_us={:.1}", times[times.len() / 2]);
        eprintln!("gpu_{name}_p95_us={:.1}", times[times.len() * 95 / 100]);
    }
}
