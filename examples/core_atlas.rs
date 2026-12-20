//! Render two clipped copies of a text run using the core and wgpu 31.

use std::{error::Error, sync::Arc, time::Duration};

use skrifa::{
    FontRef, MetadataProvider,
    instance::{LocationRef, Size},
};
use sluggrs::{Atlas, FontKey, GlyphInstance, OutlineKey, Params, VariationKey, glyph_instance};
use wgpu::util::DeviceExt;
use wgpu31 as wgpu;

const FONT: &[u8] = include_bytes!("fonts/InterVariable.ttf");
const WIDTH: u32 = 256;
const HEIGHT: u32 = 96;
const ROW_BYTES: u32 = WIDTH * 4;
const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;
const CLIPS: [[f32; 4]; 2] = [[20.5, 28.5, 81.5, 61.5], [81.5, 32.5, 139.5, 66.5]];
const COLORS: [[f32; 4]; 2] = [[1., 0., 0., 0.5], [0., 1., 0., 0.5]];

fn place_text(atlas: &mut Atlas) -> Result<Vec<GlyphInstance>, Box<dyn Error>> {
    let font = FontRef::new(FONT).map_err(|error| format!("invalid font: {error:?}"))?;
    let key = FontKey(1);
    atlas
        .register_font(key, Arc::new(FONT), 0)
        .map_err(|error| format!("font registration failed: {error:?}"))?;

    let ppem = 64.;
    let metrics = font.glyph_metrics(Size::new(ppem), LocationRef::default());
    let charmap = font.charmap();
    let mut pen_x = 10.;
    let mut instances = Vec::new();
    for ch in "Slug".chars() {
        let glyph = charmap.map(ch).ok_or("missing character")?;
        let outline = OutlineKey::new(key, glyph.to_u32(), VariationKey::default(), false)
            .ok_or("glyph ID is too wide")?;
        let entry = atlas.resolve(&outline);
        for (clip, color) in CLIPS.into_iter().zip(COLORS) {
            let instance = glyph_instance(&entry, [pen_x, 67.], ppem, color, clip, 0.)
                .ok_or_else(|| format!("expected a vector glyph for {ch:?}, got {entry:?}"))?;
            instances.push(instance);
        }
        pen_x += metrics.advance_width(glyph).ok_or("missing advance")?;
    }
    Ok(instances)
}

fn pipeline(device: &wgpu::Device) -> wgpu::RenderPipeline {
    let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("Slug core"),
        source: wgpu::ShaderSource::Wgsl(sluggrs::SIMPLE_SHADER_WGSL.into()),
    });
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("standalone Slug"),
        // For one pipeline the inferred layouts implement the shader's
        // binding contract. Get these layouts from the resulting pipeline.
        layout: None,
        vertex: wgpu::VertexState {
            module: &shader,
            entry_point: Some("vs_main"),
            compilation_options: Default::default(),
            buffers: &[Some(wgpu::VertexBufferLayout {
                array_stride: size_of::<GlyphInstance>() as u64,
                step_mode: wgpu::VertexStepMode::Instance,
                attributes: &wgpu::vertex_attr_array![
                    0 => Float32x4, 1 => Float32x4, 2 => Uint32x2,
                    3 => Float32x2, 4 => Float32x4
                ],
            })],
        },
        primitive: wgpu::PrimitiveState {
            topology: wgpu::PrimitiveTopology::TriangleStrip,
            ..Default::default()
        },
        depth_stencil: None,
        multisample: Default::default(),
        fragment: Some(wgpu::FragmentState {
            module: &shader,
            entry_point: Some("fs_main"),
            compilation_options: Default::default(),
            targets: &[Some(wgpu::ColorTargetState {
                format: FORMAT,
                blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                write_mask: wgpu::ColorWrites::ALL,
            })],
        }),
        multiview_mask: None,
        cache: None,
    })
}

fn verify_pixels(bytes: &[u8]) -> Result<[usize; 2], Box<dyn Error>> {
    let mut counts = [0; 2];
    for (index, &[red, green, blue, alpha]) in bytes.as_chunks::<4>().0.iter().enumerate() {
        if [red, green, blue, alpha] == [0; 4] {
            continue;
        }
        let x = (index % WIDTH as usize) as f32 + 0.5;
        let y = (index / WIDTH as usize) as f32 + 0.5;
        let clip = CLIPS.iter().position(|&[left, top, right, bottom]| {
            left <= x && x < right && top <= y && y < bottom
        });
        let Some(clip) = clip else {
            return Err(format!("paint outside both clips at ({x}, {y})").into());
        };
        let expected = if clip == 0 {
            [alpha, 0, 0]
        } else {
            [0, alpha, 0]
        };
        if [red, green, blue] != expected || alpha == 0 || alpha > 128 {
            let rgba = [red, green, blue, alpha];
            return Err(format!("unexpected paint at ({x}, {y}): {rgba:?}").into());
        }
        counts[clip] += 1;
    }
    if counts.contains(&0) {
        return Err(format!("expected coverage in both clips, got {counts:?}").into());
    }
    Ok(counts)
}

fn main() -> Result<(), Box<dyn Error>> {
    let gpu = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
    let adapter = pollster::block_on(gpu.request_adapter(&wgpu::RequestAdapterOptions::default()))?;
    let storage = wgpu::DownlevelFlags::VERTEX_STORAGE | wgpu::DownlevelFlags::FRAGMENT_STORAGE;
    if !adapter.get_downlevel_capabilities().flags.contains(storage) {
        return Err("adapter must support read-only storage in vertex and fragment shaders".into());
    }
    let (device, queue) =
        pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default()))?;
    let limits = device.limits();
    let max_bytes = limits
        .max_buffer_size
        .min(limits.max_storage_buffer_binding_size);
    if limits.max_storage_buffers_per_shader_stage == 0
        || limits.max_storage_buffers_in_vertex_stage == 0
        || limits.max_storage_buffers_in_fragment_stage == 0
        || max_bytes < 8
    {
        return Err("device limits do not permit a Slug atlas in both shader stages".into());
    }

    let mut atlas = Atlas::new(max_bytes);
    atlas.begin_frame();
    let glyphs = place_text(&mut atlas)?;
    let frame = atlas.seal();
    let storage_buffer = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("sealed atlas"),
        size: frame.used_bytes,
        usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    queue.write_buffer(&storage_buffer, 0, frame.image);

    let params = Params {
        screen_size: [WIDTH as f32, HEIGHT as f32],
        ..Default::default()
    };
    let uniforms = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
        label: Some("Slug params"),
        contents: bytemuck::bytes_of(&params),
        usage: wgpu::BufferUsages::UNIFORM,
    });
    let instances = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
        label: Some("glyph instances"),
        contents: bytemuck::cast_slice(&glyphs),
        usage: wgpu::BufferUsages::VERTEX,
    });

    let pipeline = pipeline(&device);
    let groups = [&uniforms, &storage_buffer]
        .into_iter()
        .enumerate()
        .map(|(group, buffer)| {
            device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: None,
                layout: &pipeline.get_bind_group_layout(group as u32),
                entries: &[wgpu::BindGroupEntry {
                    binding: 0,
                    resource: buffer.as_entire_binding(),
                }],
            })
        })
        .collect::<Vec<_>>();

    let size = wgpu::Extent3d {
        width: WIDTH,
        height: HEIGHT,
        depth_or_array_layers: 1,
    };
    let target = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("offscreen text"),
        size,
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: FORMAT,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
        texture_binding_view_dimension: None,
    });
    let view = target.create_view(&Default::default());
    let readback = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("clip readback"),
        size: u64::from(ROW_BYTES * HEIGHT),
        usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });

    let mut encoder = device.create_command_encoder(&Default::default());
    {
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                    store: wgpu::StoreOp::Store,
                },
            })],
            ..Default::default()
        });
        pass.set_pipeline(&pipeline);
        for (index, group) in groups.iter().enumerate() {
            pass.set_bind_group(index as u32, group, &[]);
        }
        pass.set_vertex_buffer(0, instances.slice(..));
        pass.draw(0..4, 0..glyphs.len() as u32);
    }
    encoder.copy_texture_to_buffer(
        target.as_image_copy(),
        wgpu::TexelCopyBufferInfo {
            buffer: &readback,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(ROW_BYTES),
                rows_per_image: Some(HEIGHT),
            },
        },
        size,
    );
    let submission = queue
        .submit([encoder.finish()])
        .ok_or("render submission failed")?;
    let (tx, rx) = std::sync::mpsc::channel();
    let slice = readback.slice(..);
    slice.map_async(wgpu::MapMode::Read, move |result| {
        let _ = tx.send(result);
    });
    let timeout = Duration::from_secs(30);
    device.poll(wgpu::PollType::Wait {
        submission_index: Some(submission),
        timeout: Some(timeout),
    })?;
    rx.recv_timeout(timeout)??;
    let pixels = slice.get_mapped_range()?;
    let counts = verify_pixels(&pixels)?;
    println!("Verified clipped coverage in {counts:?} pixels");
    Ok(())
}
