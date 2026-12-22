#![allow(dead_code)]

use sluggrs::GlyphInstance;
use wgpu::util::DeviceExt;

use sluggrs::Params;

pub fn create_test_device() -> (wgpu::Device, wgpu::Queue) {
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
    let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
        power_preference: wgpu::PowerPreference::LowPower,
        compatible_surface: None,
        force_fallback_adapter: true,
        apply_limit_buckets: false,
    }))
    .expect("Failed to find adapter - this test requires a GPU or software renderer");

    pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default()))
        .expect("Failed to create device")
}

pub fn render_coverage(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    entry_point: &str,
    source: String,
    glyph_data: &[i32],
) -> f32 {
    render_coverage_with_flags(device, queue, entry_point, source, glyph_data, 0)
}

pub fn render_coverage_with_flags(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    entry_point: &str,
    source: String,
    glyph_data: &[i32],
    flags: u32,
) -> f32 {
    let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("GPU regression shader"),
        source: wgpu::ShaderSource::Wgsl(source.into()),
    });
    let params_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("GPU regression params layout"),
        entries: &[wgpu::BindGroupLayoutEntry {
            binding: 0,
            visibility: wgpu::ShaderStages::VERTEX | wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Buffer {
                ty: wgpu::BufferBindingType::Uniform,
                has_dynamic_offset: false,
                min_binding_size: None,
            },
            count: None,
        }],
    });
    let glyph_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("GPU regression glyph layout"),
        entries: &[wgpu::BindGroupLayoutEntry {
            binding: 0,
            visibility: wgpu::ShaderStages::VERTEX | wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Buffer {
                ty: wgpu::BufferBindingType::Storage { read_only: true },
                has_dynamic_offset: false,
                min_binding_size: None,
            },
            count: None,
        }],
    });
    let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("GPU regression pipeline layout"),
        bind_group_layouts: &[Some(&params_bgl), Some(&glyph_bgl)],
        immediate_size: 0,
    });
    let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("GPU regression pipeline"),
        layout: Some(&pipeline_layout),
        vertex: wgpu::VertexState {
            module: &shader,
            entry_point: Some("vs_main"),
            buffers: &[Some(wgpu::VertexBufferLayout {
                array_stride: std::mem::size_of::<GlyphInstance>() as u64,
                step_mode: wgpu::VertexStepMode::Instance,
                attributes: &[
                    wgpu::VertexAttribute {
                        format: wgpu::VertexFormat::Float32x4,
                        offset: 0,
                        shader_location: 0,
                    },
                    wgpu::VertexAttribute {
                        format: wgpu::VertexFormat::Float32x4,
                        offset: 16,
                        shader_location: 1,
                    },
                    wgpu::VertexAttribute {
                        format: wgpu::VertexFormat::Uint32x2,
                        offset: 32,
                        shader_location: 2,
                    },
                    wgpu::VertexAttribute {
                        format: wgpu::VertexFormat::Float32x2,
                        offset: 40,
                        shader_location: 3,
                    },
                    wgpu::VertexAttribute {
                        format: wgpu::VertexFormat::Float32x4,
                        offset: 48,
                        shader_location: 4,
                    },
                ],
            })],
            compilation_options: wgpu::PipelineCompilationOptions::default(),
        },
        fragment: Some(wgpu::FragmentState {
            module: &shader,
            entry_point: Some(entry_point),
            targets: &[Some(wgpu::ColorTargetState {
                format: wgpu::TextureFormat::Bgra8UnormSrgb,
                blend: None,
                write_mask: wgpu::ColorWrites::ALL,
            })],
            compilation_options: wgpu::PipelineCompilationOptions::default(),
        }),
        primitive: wgpu::PrimitiveState {
            topology: wgpu::PrimitiveTopology::TriangleStrip,
            strip_index_format: None,
            front_face: wgpu::FrontFace::Ccw,
            cull_mode: None,
            unclipped_depth: false,
            polygon_mode: wgpu::PolygonMode::Fill,
            conservative: false,
        },
        depth_stencil: None,
        multisample: wgpu::MultisampleState::default(),
        multiview_mask: None,
        cache: None,
    });

    let params_buffer = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
        label: Some("GPU regression params"),
        contents: bytemuck::bytes_of(&Params {
            screen_size: [1.0, 1.0],
            scroll_offset: [0.0, 0.0],
            flags,
            ..Params::default()
        }),
        usage: wgpu::BufferUsages::UNIFORM,
    });
    let glyph_buffer = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
        label: Some("GPU regression glyph data"),
        contents: bytemuck::cast_slice(glyph_data),
        usage: wgpu::BufferUsages::STORAGE,
    });
    let instance_buffer = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
        label: Some("GPU regression instance"),
        contents: bytemuck::bytes_of(&GlyphInstance {
            screen_rect: [0.0, 0.0, 1.0, 1.0],
            color: [1.0; 4],
            glyph_offset: 0,
            cmd_texels: 0,
            clip: sluggrs::UNBOUNDED_CLIP,
            depth: 0.0,
            ppem: 200.0,
        }),
        usage: wgpu::BufferUsages::VERTEX,
    });
    let params_bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("GPU regression params bind group"),
        layout: &params_bgl,
        entries: &[wgpu::BindGroupEntry {
            binding: 0,
            resource: params_buffer.as_entire_binding(),
        }],
    });
    let glyph_bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("GPU regression glyph bind group"),
        layout: &glyph_bgl,
        entries: &[wgpu::BindGroupEntry {
            binding: 0,
            resource: glyph_buffer.as_entire_binding(),
        }],
    });

    let encoder = device.create_command_encoder(&Default::default());
    let pixels = render_bgra(device, queue, encoder, [1, 1], 1, |pass| {
        pass.set_pipeline(&pipeline);
        pass.set_bind_group(0, &params_bg, &[]);
        pass.set_bind_group(1, &glyph_bg, &[]);
        pass.set_vertex_buffer(0, instance_buffer.slice(..));
        pass.draw(0..4, 0..1);
    });
    f32::from(pixels[0][3]) / 255.0
}

/// Draw offscreen and return tightly packed BGRA pixels in row order,
/// resolved from a multisampled attachment when `samples` is above one.
pub fn render_bgra(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    mut encoder: wgpu::CommandEncoder,
    [width, height]: [u32; 2],
    samples: u32,
    draw: impl FnOnce(&mut wgpu::RenderPass<'_>),
) -> Vec<[u8; 4]> {
    let stride = (width * 4).next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
    let attachment = |sample_count, usage| {
        device.create_texture(&wgpu::TextureDescriptor {
            label: Some("GPU regression target"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Bgra8UnormSrgb,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | usage,
            view_formats: &[],
        })
    };
    let target = attachment(1, wgpu::TextureUsages::COPY_SRC);
    let target_view = target.create_view(&wgpu::TextureViewDescriptor::default());
    let multisampled = (samples > 1).then(|| {
        attachment(samples, wgpu::TextureUsages::empty())
            .create_view(&wgpu::TextureViewDescriptor::default())
    });
    let readback = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("GPU regression readback"),
        size: u64::from(stride) * u64::from(height),
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    {
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("GPU regression pass"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: multisampled.as_ref().unwrap_or(&target_view),
                resolve_target: multisampled.as_ref().map(|_| &target_view),
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                    store: wgpu::StoreOp::Store,
                },
                depth_slice: None,
            })],
            ..Default::default()
        });
        draw(&mut pass);
    }
    encoder.copy_texture_to_buffer(
        target.as_image_copy(),
        wgpu::TexelCopyBufferInfo {
            buffer: &readback,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(stride),
                rows_per_image: Some(height),
            },
        },
        wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
    );
    queue.submit(std::iter::once(encoder.finish()));
    let (tx, rx) = std::sync::mpsc::channel();
    readback
        .slice(..)
        .map_async(wgpu::MapMode::Read, move |result| {
            tx.send(result).expect("readback receiver dropped");
        });
    device
        .poll(wgpu::PollType::Wait {
            submission_index: None,
            timeout: None,
        })
        .expect("GPU readback");
    rx.recv()
        .expect("readback sender dropped")
        .expect("readback map failed");
    let mapped = readback
        .slice(..)
        .get_mapped_range()
        .expect("readback buffer is mapped");
    mapped
        .chunks_exact(stride as usize)
        .flat_map(|row| row[..width as usize * 4].as_chunks::<4>().0.iter().copied())
        .collect()
}
