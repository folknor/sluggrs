//! GPU-side shader benchmark using wgpu timestamp queries.
//!
//! Times complete offscreen render passes including the clear. Keep the
//! original single line at 16 ppem and compare dense text around both
//! small-size AA thresholds across shader revisions.
//!
//! Run with `brokkr bench gpu`.

use cosmic_text::{Attrs, Buffer, FontSystem, Metrics, Shaping};
use sluggrs_cosmic::{
    Cache, ColorMode, Resolution, SwashCache, TextArea, TextAtlas, TextBounds, TextRenderer,
    Viewport,
};

const WIDTH: u32 = 1920;
const HEIGHT: u32 = 1080;
const WARMUP_FRAMES: u32 = 5;
const BENCH_FRAMES: u32 = 50;
const DENSE_ROWS: u32 = 52;
const CASES: [(&str, f32, u32); 6] = [
    ("gpu", 16.0, 1),
    ("gpu_6ppem", 6.0, DENSE_ROWS),
    ("gpu_8ppem", 8.0, DENSE_ROWS),
    ("gpu_8_25ppem", 8.25, DENSE_ROWS),
    ("gpu_15_75ppem", 15.75, DENSE_ROWS),
    ("gpu_16ppem", 16.0, DENSE_ROWS),
];

fn main() {
    env_logger::init();

    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
    let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
        power_preference: wgpu::PowerPreference::HighPerformance,
        compatible_surface: None,
        force_fallback_adapter: false,
        apply_limit_buckets: false,
    }))
    .expect("No suitable GPU adapter found");

    let adapter_name = adapter.get_info().name;
    eprintln!("adapter={adapter_name}");

    let has_timestamps = adapter.features().contains(wgpu::Features::TIMESTAMP_QUERY);

    if !has_timestamps {
        eprintln!("ERROR: adapter does not support TIMESTAMP_QUERY - cannot measure GPU time");
        std::process::exit(1);
    }

    let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        label: Some("gpu_bench"),
        required_features: wgpu::Features::TIMESTAMP_QUERY,
        ..Default::default()
    }))
    .expect("Failed to create device");

    let timestamp_period = queue.get_timestamp_period();
    assert!(timestamp_period.is_finite() && timestamp_period > 0.0);

    // Offscreen render target
    let format = wgpu::TextureFormat::Bgra8UnormSrgb;
    let target_texture = device.create_texture(&wgpu::TextureDescriptor {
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
    });
    let target_view = target_texture.create_view(&wgpu::TextureViewDescriptor::default());

    // Timestamp infrastructure: query set, resolve buffer, readback buffer
    let query_set = device.create_query_set(&wgpu::QuerySetDescriptor {
        label: Some("timestamps"),
        ty: wgpu::QueryType::Timestamp,
        count: 2,
    });
    let resolve_buf = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("ts resolve"),
        size: 16, // two u64 timestamps
        usage: wgpu::BufferUsages::QUERY_RESOLVE | wgpu::BufferUsages::COPY_SRC,
        mapped_at_creation: false,
    });
    let readback_buf = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("ts readback"),
        size: 16,
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });

    // Set up sluggrs pipeline
    let cache = Cache::new(&device);
    let mut atlas =
        TextAtlas::with_color_mode(&device, &queue, &cache, format, ColorMode::Accurate);
    let mut viewport = Viewport::new(&device, &cache);
    viewport.update(
        &queue,
        Resolution {
            width: WIDTH,
            height: HEIGHT,
        },
    );

    let mut font_system = FontSystem::new();
    let mut swash_cache = SwashCache::new();

    // Prepare text
    let text = concat!(
        "The quick brown fox jumps over the lazy dog. ",
        "ABCDEFGHIJKLMNOPQRSTUVWXYZ abcdefghijklmnopqrstuvwxyz ",
        "0123456789 !@#$%^&*()_+-=[]{}|;':\",./<>? ",
        "Pack my box with five dozen liquor jugs. ",
        "How vexingly quick daft zebras jump! ",
        "Sphinx of black quartz, judge my vow.",
    );

    let metrics = Metrics::new(16.0, 20.0);
    let mut buffer = Buffer::new(&mut font_system, metrics);
    buffer.set_text(text, &Attrs::new(), Shaping::Advanced, None);
    buffer.shape_until_scroll(&mut font_system, false);

    // Shape once and vary the physical ppem with the area scale. Each
    // stream has its own instance buffer and uses the same glyph outlines.
    let mut encoder = device.create_command_encoder(&Default::default());
    let mut streams = CASES.map(|(label, ppem, rows)| {
        let mut renderer =
            TextRenderer::new(&mut atlas, &device, wgpu::MultisampleState::default(), None);
        let areas = (0..rows).map(|row| TextArea {
            buffer: &buffer,
            left: 10.0,
            top: 10.0 + 20.0 * row as f32,
            scale: ppem / 16.0,
            bounds: TextBounds {
                left: 0,
                top: 0,
                right: WIDTH as i32,
                bottom: HEIGHT as i32,
            },
            default_color: cosmic_text::Color::rgb(255, 255, 255),
            decorations: &[],
        });
        renderer
            .prepare(
                &device,
                &queue,
                &mut encoder,
                &mut font_system,
                &mut atlas,
                &viewport,
                areas,
                &mut swash_cache,
            )
            .expect("prepare failed");
        (label, renderer, Vec::with_capacity(BENCH_FRAMES as usize))
    });
    queue.submit([encoder.finish()]);

    assert!(atlas.glyph_count() > 0, "expected vector glyphs");
    eprintln!("glyphs={}", atlas.glyph_count());
    eprintln!("dense_rows={DENSE_ROWS}");
    eprintln!("warmup_frames={WARMUP_FRAMES}");
    eprintln!("bench_frames={BENCH_FRAMES}");
    eprintln!("resolution={WIDTH}x{HEIGHT}");

    // Self-reported wall, the elapsed_ms KV bench/example.lua requires:
    // warmup + benchmark frame loops.
    let measured_start = std::time::Instant::now();

    // Interleave the cases so all see the same warmup and clock changes.
    for frame in 0..WARMUP_FRAMES + BENCH_FRAMES {
        for (_, renderer, samples) in &mut streams {
            render_frame(
                &device,
                &queue,
                renderer,
                &atlas,
                &viewport,
                &target_view,
                &query_set,
                &resolve_buf,
                &readback_buf,
            );
            let us = read_timestamp_us(&device, &readback_buf, timestamp_period);
            if frame >= WARMUP_FRAMES
                && let Some(us) = us
            {
                samples.push(us);
            }
        }
    }
    let elapsed_ms = measured_start.elapsed().as_secs_f64() * 1000.0;
    for (label, _, samples) in &mut streams {
        report(label, samples);
    }
    eprintln!("elapsed_ms={elapsed_ms:.3}");
}

fn report(label: &str, samples: &mut [f64]) {
    let n = samples.len();
    assert!(n > 0, "no valid GPU timestamps for {label}");
    samples.sort_unstable_by(f64::total_cmp);
    let median = (samples[(n - 1) / 2] + samples[n / 2]) * 0.5;
    let p95 = samples[(n * 95).div_ceil(100) - 1];
    let avg = samples.iter().sum::<f64>() / n as f64;
    eprintln!("{label}_samples={n}");
    eprintln!("{label}_min_us={:.3}", samples[0]);
    eprintln!("{label}_median_us={median:.3}");
    eprintln!("{label}_avg_us={avg:.3}");
    eprintln!("{label}_p95_us={p95:.3}");
    eprintln!("{label}_max_us={:.3}", samples[n - 1]);
}

#[allow(clippy::too_many_arguments)]
fn render_frame(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    renderer: &TextRenderer,
    atlas: &TextAtlas,
    viewport: &Viewport,
    target_view: &wgpu::TextureView,
    query_set: &wgpu::QuerySet,
    resolve_buf: &wgpu::Buffer,
    readback_buf: &wgpu::Buffer,
) {
    let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
        label: Some("bench encoder"),
    });

    let timestamp_writes = Some(wgpu::RenderPassTimestampWrites {
        query_set,
        beginning_of_pass_write_index: Some(0),
        end_of_pass_write_index: Some(1),
    });

    {
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("bench pass"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: target_view,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                    store: wgpu::StoreOp::Store,
                },
                depth_slice: None,
            })],
            depth_stencil_attachment: None,
            timestamp_writes,
            occlusion_query_set: None,
            multiview_mask: None,
        });

        renderer
            .render(atlas, viewport, &mut pass)
            .expect("render failed");
    }

    encoder.resolve_query_set(query_set, 0..2, resolve_buf, 0);
    encoder.copy_buffer_to_buffer(resolve_buf, 0, readback_buf, 0, 16);
    queue.submit(std::iter::once(encoder.finish()));
}

fn read_timestamp_us(
    device: &wgpu::Device,
    readback_buf: &wgpu::Buffer,
    timestamp_period: f32,
) -> Option<f64> {
    let slice = readback_buf.slice(..);
    slice.map_async(wgpu::MapMode::Read, |result| {
        result.expect("timestamp readback");
    });
    device
        .poll(wgpu::PollType::Wait {
            submission_index: None,
            timeout: None,
        })
        .expect("GPU wait");

    let data = slice.get_mapped_range().expect("mapped timestamps");
    let timestamps: &[u64] = bytemuck::cast_slice(&data);
    let begin = timestamps[0];
    let end = timestamps[1];
    drop(data);
    readback_buf.unmap();

    if end <= begin {
        return None;
    }

    let ticks = (end - begin) as f64;
    let ns = ticks * timestamp_period as f64;
    Some(ns / 1000.0) // convert to microseconds
}
