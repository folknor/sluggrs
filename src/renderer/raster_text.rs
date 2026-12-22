//! Raster fallback for non-vector glyphs (emoji, bitmap fonts).
//!
//! Shared GPU resources (pipeline, atlas texture, glyph cache) live on
//! `RasterState`, owned by `TextAtlas`. Per-frame instance data lives on
//! `TextRenderer`, which draws using the shared resources.

use std::{
    collections::{HashMap, HashSet},
    hash::Hash,
};

use crate::renderer::input::{RasterImage, RasterPlacement, RasterResult, TextHost};
use std::mem;

use wgpu::{
    BindGroup, BindGroupLayout, Buffer, DepthStencilState, Device, MultisampleState, Queue,
    RenderPass, RenderPipeline, TextureFormat,
};

const SHADER_SOURCE: &str = include_str!("raster_text.wgsl");
const INITIAL_ATLAS_SIZE: u32 = 1024;

/// Per-instance vertex data for a raster glyph quad.
#[repr(C)]
#[derive(Copy, Clone, Debug, bytemuck::Pod, bytemuck::Zeroable)]
pub(crate) struct RasterVertex {
    pub screen_pos: [f32; 2],
    pub screen_size: [f32; 2],
    pub atlas_pos: [f32; 2],
    pub atlas_size: [f32; 2],
    pub color: [f32; 4],
    pub depth: f32,
}

/// Data collected during the vector glyph loop for non-vector glyphs.
pub(crate) struct NonVectorGlyph<K> {
    pub area: usize,
    pub before: u32,
    pub placement: RasterPlacement<K>,
    pub color: [f32; 4],
    pub depth: f32,
    pub clip_bounds: [i32; 4],
}

/// Consecutive visible bitmaps inserted before a vector instance (or at
/// the end of an area). Adjacent areas can share the same vector offset
/// but must stay on opposite sides of the later area's underlays.
pub(crate) struct RasterRun {
    pub area: usize,
    pub before: u32,
    pub range: std::ops::Range<u32>,
}

/// Cached atlas location and placement for a rasterized glyph.
#[derive(Copy, Clone)]
struct CachedGlyph {
    atlas_x: u16,
    atlas_y: u16,
    atlas_w: u16,
    atlas_h: u16,
    placement_left: i32,
    placement_top: i32,
    is_color: bool,
}

/// Simple row-packing atlas allocator.
struct RowPacker {
    width: u32,
    height: u32,
    cursor_x: u32,
    cursor_y: u32,
    row_height: u32,
}

impl RowPacker {
    fn new(width: u32, height: u32) -> Self {
        Self {
            width,
            height,
            cursor_x: 0,
            cursor_y: 0,
            row_height: 0,
        }
    }

    fn allocate(&mut self, w: u32, h: u32) -> Option<(u16, u16)> {
        if w == 0 || h == 0 || w > self.width {
            return None;
        }
        // 1px gutter between glyphs prevents bilinear filter bleeding
        let padded_w = w + 1;
        let padded_h = h + 1;
        if self.cursor_x + padded_w > self.width {
            self.cursor_y += self.row_height;
            self.cursor_x = 0;
            self.row_height = 0;
        }
        if self.cursor_y + padded_h > self.height {
            return None;
        }
        let pos = (self.cursor_x as u16, self.cursor_y as u16);
        self.cursor_x += padded_w;
        self.row_height = self.row_height.max(padded_h);
        Some(pos)
    }

    fn reset(&mut self, width: u32, height: u32) {
        self.width = width;
        self.height = height;
        self.cursor_x = 0;
        self.cursor_y = 0;
        self.row_height = 0;
    }
}

/// Shared raster GPU resources, owned by `TextAtlas`.
pub(crate) struct RasterState<K> {
    device: Device,
    pipeline: RenderPipeline,
    atlas_texture: wgpu::Texture,
    atlas_view: wgpu::TextureView,
    bind_group_layout: BindGroupLayout,
    bind_group: BindGroup,
    atlas_size: u32,
    packer: RowPacker,
    glyph_cache: HashMap<K, CachedGlyph>,
    frame_used: HashSet<K>,
    generation: u64,
}

impl<K: Clone + Eq + Hash> RasterState<K> {
    pub fn new(
        device: &Device,
        format: TextureFormat,
        uniforms_layout: &wgpu::BindGroupLayout,
        depth_stencil: Option<DepthStencilState>,
        multisample: MultisampleState,
    ) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("raster text shader"),
            source: wgpu::ShaderSource::Wgsl(SHADER_SOURCE.into()),
        });

        let bind_group_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("raster text bgl"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        multisampled: false,
                        view_dimension: wgpu::TextureViewDimension::D2,
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });

        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("raster text pipeline layout"),
            bind_group_layouts: &[Some(uniforms_layout), Some(&bind_group_layout)],
            immediate_size: 0,
        });

        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("raster text pipeline"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_main"),
                buffers: &[Some(wgpu::VertexBufferLayout {
                    array_stride: mem::size_of::<RasterVertex>() as u64,
                    step_mode: wgpu::VertexStepMode::Instance,
                    attributes: &[
                        wgpu::VertexAttribute {
                            format: wgpu::VertexFormat::Float32x2,
                            offset: 0,
                            shader_location: 0,
                        },
                        wgpu::VertexAttribute {
                            format: wgpu::VertexFormat::Float32x2,
                            offset: 8,
                            shader_location: 1,
                        },
                        wgpu::VertexAttribute {
                            format: wgpu::VertexFormat::Float32x2,
                            offset: 16,
                            shader_location: 2,
                        },
                        wgpu::VertexAttribute {
                            format: wgpu::VertexFormat::Float32x2,
                            offset: 24,
                            shader_location: 3,
                        },
                        wgpu::VertexAttribute {
                            format: wgpu::VertexFormat::Float32x4,
                            offset: 32,
                            shader_location: 4,
                        },
                        wgpu::VertexAttribute {
                            format: wgpu::VertexFormat::Float32,
                            offset: 48,
                            shader_location: 5,
                        },
                    ],
                })],
                compilation_options: wgpu::PipelineCompilationOptions::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_main"),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::default(),
                })],
                compilation_options: wgpu::PipelineCompilationOptions::default(),
            }),
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleStrip,
                ..Default::default()
            },
            depth_stencil,
            multisample,
            multiview_mask: None,
            cache: None,
        });

        let atlas_texture = create_atlas_texture(device, INITIAL_ATLAS_SIZE);
        let atlas_view = atlas_texture.create_view(&wgpu::TextureViewDescriptor::default());
        let sampler = create_sampler(device);
        let bind_group = create_bind_group(device, &bind_group_layout, &atlas_view, &sampler);

        Self {
            pipeline,
            device: device.clone(),
            atlas_texture,
            atlas_view,
            bind_group_layout,
            bind_group,
            atlas_size: INITIAL_ATLAS_SIZE,
            packer: RowPacker::new(INITIAL_ATLAS_SIZE, INITIAL_ATLAS_SIZE),
            glyph_cache: HashMap::new(),
            frame_used: HashSet::new(),
            generation: 0,
        }
    }

    /// Rasterize non-vector glyphs and return per-instance vertex data.
    /// The atlas texture is shared; the returned instances reference positions in it.
    pub fn rasterize_glyphs(
        &mut self,
        queue: &Queue,
        host: &mut impl TextHost<ImageKey = K>,
        glyphs: &[NonVectorGlyph<K>],
        scroll: [f32; 2],
        runs: &mut Vec<RasterRun>,
    ) -> (Vec<RasterVertex>, Vec<K>, bool) {
        let mut instances = Vec::new();
        let mut keys = Vec::new();
        let mut unavailable = false;

        'restart: loop {
            runs.clear();
            instances.clear();
            keys.clear();
            let mut grew = false;

            for nv in glyphs {
                let key = &nv.placement.key;
                let cached = if let Some(&cached) = self.glyph_cache.get(key) {
                    cached
                } else {
                    let image = match host.raster_image(key) {
                        RasterResult::Image(image) => image,
                        RasterResult::Empty => continue,
                        RasterResult::Unavailable => {
                            unavailable = true;
                            continue;
                        }
                    };
                    let [w, h] = image.size;
                    let Some(rgba_data) = to_rgba(&image) else {
                        unavailable = true;
                        continue;
                    };
                    if w == 0 || h == 0 {
                        continue;
                    }

                    let (ax, ay) = match self.packer.allocate(w, h) {
                        Some(pos) => pos,
                        None => {
                            if !self.grow_atlas() {
                                log::warn!("Raster atlas exhausted, dropping glyph");
                                continue;
                            }
                            grew = true;
                            match self.packer.allocate(w, h) {
                                Some(pos) => pos,
                                None => continue,
                            }
                        }
                    };

                    queue.write_texture(
                        wgpu::TexelCopyTextureInfo {
                            texture: &self.atlas_texture,
                            mip_level: 0,
                            origin: wgpu::Origin3d {
                                x: ax as u32,
                                y: ay as u32,
                                z: 0,
                            },
                            aspect: wgpu::TextureAspect::All,
                        },
                        &rgba_data,
                        wgpu::TexelCopyBufferLayout {
                            offset: 0,
                            bytes_per_row: Some(w * 4),
                            rows_per_image: None,
                        },
                        wgpu::Extent3d {
                            width: w,
                            height: h,
                            depth_or_array_layers: 1,
                        },
                    );

                    let is_color = image.color;
                    let cached = CachedGlyph {
                        atlas_x: ax,
                        atlas_y: ay,
                        atlas_w: w as u16,
                        atlas_h: h as u16,
                        placement_left: image.bearing[0],
                        placement_top: image.bearing[1],
                        is_color,
                    };
                    let _ = self.glyph_cache.insert(key.clone(), cached);
                    cached
                };

                let x = nv.placement.origin[0] as f32 + cached.placement_left as f32;
                let y = nv.placement.origin[1] as f32 - cached.placement_top as f32;

                // Cull against clip bounds
                let w_f = cached.atlas_w as f32;
                let h_f = cached.atlas_h as f32;
                if !raster_rect_visible([x, y, w_f, h_f], scroll, nv.clip_bounds) {
                    continue;
                }

                let color = if cached.is_color {
                    // Color emoji: vertex color is alpha-only tint
                    let a = nv.color[3];
                    [a, a, a, a]
                } else {
                    // Mask glyph: vertex color is premultiplied RGBA
                    let [r, g, b, a] = nv.color;
                    [r * a, g * a, b * a, a]
                };

                let atlas_f = self.atlas_size as f32;
                // Only emitted vertices consume indices. A restart rebuilds
                // these ranges alongside the vertices, without revisiting layout.
                let index = instances.len() as u32;
                if let Some(last) = runs.last_mut()
                    && last.area == nv.area
                    && last.before == nv.before
                {
                    last.range.end += 1;
                } else {
                    runs.push(RasterRun {
                        area: nv.area,
                        before: nv.before,
                        range: index..index + 1,
                    });
                }
                keys.push(key.clone());
                instances.push(RasterVertex {
                    screen_pos: [x, y],
                    screen_size: [w_f, h_f],
                    atlas_pos: [
                        cached.atlas_x as f32 / atlas_f,
                        cached.atlas_y as f32 / atlas_f,
                    ],
                    atlas_size: [w_f / atlas_f, h_f / atlas_f],
                    color,
                    depth: nv.depth,
                });
            }

            if grew {
                continue 'restart;
            }
            break;
        }

        self.frame_used.extend(keys.iter().cloned());
        (instances, keys, unavailable)
    }

    pub fn bind_group(&self) -> &BindGroup {
        &self.bind_group
    }

    /// Set the raster pipeline and atlas bind group, then draw from the
    /// caller's vertex buffer.
    pub fn render_pass(
        &self,
        viewport_bind_group: &BindGroup,
        binding: &BindGroup,
        pass: &mut RenderPass<'_>,
        vertex_buffer: &Buffer,
        range: std::ops::Range<u32>,
    ) {
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, viewport_bind_group, &[]);
        pass.set_bind_group(1, binding, &[]);
        pass.set_vertex_buffer(0, vertex_buffer.slice(..));
        pass.draw(0..4, range);
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn mark_used(&mut self, keys: &[K]) -> bool {
        if !keys.iter().all(|key| self.glyph_cache.contains_key(key)) {
            return false;
        }
        self.frame_used.extend(keys.iter().cloned());
        true
    }

    pub fn trim(&mut self) {
        if self.frame_used.len() < self.glyph_cache.len() / 4
            && self.atlas_size > INITIAL_ATLAS_SIZE
        {
            self.reset();
        }
        self.frame_used.clear();
    }

    pub fn reset(&mut self) {
        self.replace_texture(INITIAL_ATLAS_SIZE);
    }

    fn grow_atlas(&mut self) -> bool {
        let max_dim = self.device.limits().max_texture_dimension_2d;
        let new_size = (self.atlas_size * 2).min(max_dim);
        if new_size == self.atlas_size {
            log::error!("Raster atlas at device max {max_dim}, cannot grow");
            return false;
        }
        self.replace_texture(new_size);
        true
    }

    fn replace_texture(&mut self, new_size: u32) {
        self.generation += 1;
        self.frame_used.clear();
        self.atlas_size = new_size;
        self.atlas_texture = create_atlas_texture(&self.device, new_size);
        self.atlas_view = self
            .atlas_texture
            .create_view(&wgpu::TextureViewDescriptor::default());
        let sampler = create_sampler(&self.device);
        self.bind_group = create_bind_group(
            &self.device,
            &self.bind_group_layout,
            &self.atlas_view,
            &sampler,
        );
        self.packer.reset(new_size, new_size);
        self.glyph_cache.clear();
    }
}

/// CPU-side visibility test for a raster quad. Scroll is added here (the
/// shader adds the same uniform to the emitted, unscrolled `screen_pos`),
/// while `clip_bounds` stays in fixed screen coordinates.
fn raster_rect_visible(rect: [f32; 4], scroll: [f32; 2], clip_bounds: [i32; 4]) -> bool {
    let [x, y, width, height] = rect;
    let x = x + scroll[0];
    let y = y + scroll[1];
    !(x + width < clip_bounds[0] as f32
        || x > clip_bounds[2] as f32
        || y + height < clip_bounds[1] as f32
        || y > clip_bounds[3] as f32)
}

fn create_atlas_texture(device: &Device, size: u32) -> wgpu::Texture {
    device.create_texture(&wgpu::TextureDescriptor {
        label: Some("raster text atlas"),
        size: wgpu::Extent3d {
            width: size,
            height: size,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8UnormSrgb,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    })
}

fn create_sampler(device: &Device) -> wgpu::Sampler {
    device.create_sampler(&wgpu::SamplerDescriptor {
        label: Some("raster text sampler"),
        mag_filter: wgpu::FilterMode::Linear,
        min_filter: wgpu::FilterMode::Linear,
        ..Default::default()
    })
}

fn create_bind_group(
    device: &Device,
    layout: &BindGroupLayout,
    view: &wgpu::TextureView,
    sampler: &wgpu::Sampler,
) -> BindGroup {
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("raster text bind group"),
        layout,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(view),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::Sampler(sampler),
            },
        ],
    })
}

fn linear_to_srgb(v: u8) -> u8 {
    let linear = v as f32 / 255.0;
    let srgb = if linear <= 0.0031308 {
        linear * 12.92
    } else {
        1.055 * linear.powf(1.0 / 2.4) - 0.055
    };
    (srgb * 255.0 + 0.5) as u8
}

fn to_rgba(image: &RasterImage) -> Option<Vec<u8>> {
    let [w, h] = image.size;
    let row_bytes = (w as usize).checked_mul(if image.color { 4 } else { 1 })?;
    if image.stride < row_bytes {
        return None;
    }
    let mut data = Vec::new();
    for row in 0..h as usize {
        let start = row.checked_mul(image.stride)?;
        let pixels = image.pixels.get(start..start.checked_add(row_bytes)?)?;
        if image.color {
            data.extend_from_slice(pixels);
        } else {
            for &alpha in pixels {
                let srgb = linear_to_srgb(alpha);
                data.extend_from_slice(&[srgb, srgb, srgb, alpha]);
            }
        }
    }
    Some(data)
}

#[cfg(test)]
mod tests {
    use super::raster_rect_visible;

    #[test]
    fn raster_culling_applies_scroll_to_position_not_clip() {
        let rect = [100.0, 100.0, 10.0, 10.0];
        let clip = [0, 0, 50, 50];
        // Off-clip without scroll, brought into view by negative scroll.
        assert!(!raster_rect_visible(rect, [0.0, 0.0], clip));
        assert!(raster_rect_visible(rect, [-60.0, -60.0], clip));
        // Pushed out the other side by enough scroll.
        assert!(!raster_rect_visible(rect, [-111.0, -60.0], clip));
        // Fractional scroll at the exact inclusive edge.
        assert!(raster_rect_visible(rect, [-110.0, -60.0], clip));
    }
}
