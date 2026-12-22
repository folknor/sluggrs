//! Raster fallback for non-vector glyphs (emoji, bitmap fonts).
//!
//! Shared GPU resources (pipelines, atlas texture, glyph cache) live on
//! `RasterState`, owned by `TextAtlas`. Per-frame instance data lives on
//! `TextRenderer`, which draws using the shared resources.

use std::{
    collections::{HashMap, HashSet},
    hash::Hash,
};

use crate::renderer::input::{RasterImage, RasterPlacement, RasterResult, TextHost};
use rustc_hash::FxHashMap;
use std::mem;

use wgpu::{
    BindGroup, BindGroupLayout, DepthStencilState, Device, MultisampleState, Queue, RenderPipeline,
    TextureFormat,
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

impl<K> NonVectorGlyph<K> {
    fn visible_rect(
        &self,
        size: [u32; 2],
        bearing: [i32; 2],
        scroll: [f32; 2],
    ) -> Option<[f32; 4]> {
        let rect = [
            self.placement.origin[0] as f32 + bearing[0] as f32,
            self.placement.origin[1] as f32 - bearing[1] as f32,
            size[0] as f32,
            size[1] as f32,
        ];
        raster_rect_visible(rect, scroll, self.clip_bounds).then_some(rect)
    }
}

/// Consecutive visible bitmaps inserted before a vector instance (or at
/// the end of an area). Adjacent areas can share the same vector offset
/// but must stay on opposite sides of the later area's underlays.
pub(crate) struct RasterRun {
    pub area: usize,
    pub before: u32,
    pub range: std::ops::Range<u32>,
}

/// What a renderer knows about an image without having it in the atlas.
#[derive(Copy, Clone, Debug, PartialEq)]
enum ImageState {
    /// Empty, or too large for any texture on this device.
    Never,
    /// Has ink, but was outside the clip when last placed.
    Clipped { size: [u32; 2], bearing: [i32; 2] },
}

/// Images one renderer has resolved but not packed, so that a glyph that
/// stays offscreen is produced once and culled from its metrics after that.
/// Owned per renderer so streams sharing an atlas cannot evict each other.
/// Valid until the raster stamp changes, regardless of texture replacement.
pub(crate) struct ImageMemory<K> {
    entries: FxHashMap<K, (u64, ImageState)>,
    record: u64,
    touched: usize,
}

impl<K> Default for ImageMemory<K> {
    fn default() -> Self {
        Self {
            entries: FxHashMap::default(),
            record: 0,
            touched: 0,
        }
    }
}

impl<K: Clone + Eq + Hash> ImageMemory<K> {
    const FLOOR: usize = 1024;
    /// Hosts may key images by quarter-pixel phase. A stream scrolling
    /// horizontally then cycles through four disjoint sets of keys.
    const PHASES: usize = 4;

    pub fn clear(&mut self) {
        self.entries.clear();
    }

    fn begin_record(&mut self) {
        self.record += 1;
        self.touched = 0;
    }

    fn recall(&mut self, key: &K) -> Option<ImageState> {
        let (seen, state) = self.entries.get_mut(key)?;
        if *seen != self.record {
            *seen = self.record;
            self.touched += 1;
        }
        Some(*state)
    }

    fn learn(&mut self, key: &K, state: ImageState) {
        let previous = self.entries.insert(key.clone(), (self.record, state));
        if previous.is_none_or(|(seen, _)| seen != self.record) {
            self.touched += 1;
        }
    }

    /// Bound the memory by the size of the stream. This cannot wait for
    /// atlas trim, which hosts may skip while they keep preparing.
    fn end_record(&mut self) {
        if self.entries.len() > Self::FLOOR.max(Self::PHASES * self.touched) {
            let record = self.record;
            self.entries.retain(|_, (seen, _)| *seen == record);
        }
    }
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
        if w == 0 || h == 0 || w > self.width || h > self.height {
            return None;
        }
        // Leave a one-pixel gutter between glyphs. The texture edge itself
        // needs no padding, so a device-sized image fits an empty texture.
        let (x, y, row_height) = if self.cursor_x + w > self.width {
            (0, self.cursor_y + self.row_height, 0)
        } else {
            (self.cursor_x, self.cursor_y, self.row_height)
        };
        if y + h > self.height {
            return None;
        }
        self.cursor_x = x + w + 1;
        self.cursor_y = y;
        self.row_height = row_height.max(h + 1);
        Some((x as u16, y as u16))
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
    shader: wgpu::ShaderModule,
    pipeline_layout: wgpu::PipelineLayout,
    pipelines: Vec<(MultisampleState, Option<DepthStencilState>, RenderPipeline)>,
    atlas_texture: wgpu::Texture,
    atlas_view: wgpu::TextureView,
    bind_group_layout: BindGroupLayout,
    bind_group: BindGroup,
    atlas_size: u32,
    max_size: u32,
    packer: RowPacker,
    glyph_cache: HashMap<K, CachedGlyph>,
    frame_used: HashSet<K>,
    generation: u64,
}

impl<K: Clone + Eq + Hash> RasterState<K> {
    pub fn new(device: &Device, uniforms_layout: &wgpu::BindGroupLayout) -> Self {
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

        let max_size = device
            .limits()
            .max_texture_dimension_2d
            .min(u32::from(u16::MAX));
        let atlas_size = INITIAL_ATLAS_SIZE.min(max_size);
        let atlas_texture = create_atlas_texture(device, atlas_size);
        let atlas_view = atlas_texture.create_view(&wgpu::TextureViewDescriptor::default());
        let sampler = create_sampler(device);
        let bind_group = create_bind_group(device, &bind_group_layout, &atlas_view, &sampler);

        Self {
            shader,
            pipeline_layout,
            pipelines: Vec::new(),
            device: device.clone(),
            atlas_texture,
            atlas_view,
            bind_group_layout,
            bind_group,
            atlas_size,
            max_size,
            packer: RowPacker::new(atlas_size, atlas_size),
            glyph_cache: HashMap::new(),
            frame_used: HashSet::new(),
            generation: 0,
        }
    }

    /// Format is fixed by the owning atlas. Each renderer chooses its own
    /// sample count, sample mask and depth/stencil behavior.
    pub fn get_or_create_pipeline(
        &mut self,
        format: TextureFormat,
        multisample: MultisampleState,
        depth_stencil: Option<DepthStencilState>,
    ) -> RenderPipeline {
        if let Some((_, _, pipeline)) = self
            .pipelines
            .iter()
            .find(|(ms, ds, _)| *ms == multisample && *ds == depth_stencil)
        {
            return pipeline.clone();
        }
        let device = &self.device;
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("raster text pipeline"),
            layout: Some(&self.pipeline_layout),
            vertex: wgpu::VertexState {
                module: &self.shader,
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
                module: &self.shader,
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
            depth_stencil: depth_stencil.clone(),
            multisample,
            multiview_mask: None,
            cache: None,
        });

        self.pipelines
            .push((multisample, depth_stencil, pipeline.clone()));
        pipeline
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
        memory: &mut ImageMemory<K>,
    ) -> (Vec<RasterVertex>, Vec<K>, bool) {
        let mut instances = Vec::new();
        let mut keys = Vec::new();
        memory.begin_record();
        // The image that triggered a repack. The host may be unable to
        // produce it a second time.
        let mut held: Option<(&K, RasterImage)> = None;
        // Only entries predating this stream can be reclaimed. Growth or a
        // single repack discards all of them, even if this stream cannot fit.
        let mut may_repack = !self.glyph_cache.is_empty();

        'restart: loop {
            runs.clear();
            instances.clear();
            keys.clear();
            let mut unavailable = false;

            for nv in glyphs {
                let key = &nv.placement.key;
                let (cached, [x, y, w_f, h_f]) = if let Some(&cached) = self.glyph_cache.get(key) {
                    let size = [cached.atlas_w.into(), cached.atlas_h.into()];
                    let bearing = [cached.placement_left, cached.placement_top];
                    let Some(rect) = nv.visible_rect(size, bearing, scroll) else {
                        // The texture may be replaced before the next lookup.
                        memory.learn(key, ImageState::Clipped { size, bearing });
                        continue;
                    };
                    (cached, rect)
                } else {
                    match memory.recall(key) {
                        Some(ImageState::Never) => continue,
                        Some(ImageState::Clipped { size, bearing })
                            if nv.visible_rect(size, bearing, scroll).is_none() =>
                        {
                            continue;
                        }
                        _ => {}
                    }
                    let image = match held.take_if(|(held_key, _)| *held_key == key) {
                        Some((_, image)) => image,
                        None => match host.raster_image(key) {
                            RasterResult::Image(image) => image,
                            RasterResult::Empty => {
                                memory.learn(key, ImageState::Never);
                                continue;
                            }
                            RasterResult::Unavailable => {
                                unavailable = true;
                                continue;
                            }
                        },
                    };
                    let [w, h] = image.size;
                    if w == 0 || h == 0 {
                        memory.learn(key, ImageState::Never);
                        continue;
                    }
                    if !has_valid_layout(&image) {
                        unavailable = true;
                        continue;
                    }
                    // The limit is fixed for the device, so preparing again
                    // cannot help and the stream may replay without it.
                    if w.max(h) > self.max_size {
                        log::warn!("Raster glyph {w}x{h} exceeds the atlas size limit");
                        memory.learn(key, ImageState::Never);
                        continue;
                    }
                    let clipped = ImageState::Clipped {
                        size: image.size,
                        bearing: image.bearing,
                    };
                    // The host can supply unknown coverage. Once we have the
                    // bearings, cull before a clipped image takes atlas space.
                    let Some(rect) = nv.visible_rect(image.size, image.bearing, scroll) else {
                        memory.learn(key, clipped);
                        continue;
                    };

                    let mut grew = false;
                    let (ax, ay) = match self.packer.allocate(w, h) {
                        Some(pos) => pos,
                        None if self.atlas_size < self.max_size => {
                            let size = (self.atlas_size * 2).max(w).max(h).min(self.max_size);
                            self.replace_texture(size);
                            may_repack = false;
                            grew = true;
                            self.packer
                                .allocate(w, h)
                                .expect("image fits fresh texture")
                        }
                        None => {
                            if may_repack {
                                may_repack = false;
                                // Only the visible prefix has claimed space in
                                // this stream. A cached candidate may be clipped.
                                let used: HashSet<_> = keys.iter().collect();
                                if used.len() < self.glyph_cache.len() {
                                    // Already prepared renderers keep the old binding.
                                    self.replace_texture(self.atlas_size);
                                    // Let clipped occurrences of this key pass
                                    // without consuming the held pixels.
                                    memory.learn(key, clipped);
                                    held = Some((key, image));
                                    continue 'restart;
                                }
                            }
                            // Even an empty stream must refuse replay if packing
                            // dropped a glyph. A later record can reclaim space.
                            log::warn!("Raster atlas exhausted, dropping glyph");
                            unavailable = true;
                            continue;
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
                        &to_rgba(&image),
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
                    if grew {
                        continue 'restart;
                    }
                    (cached, rect)
                };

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

            self.frame_used.extend(keys.iter().cloned());
            memory.end_record();
            return (instances, keys, unavailable);
        }
    }

    pub fn bind_group(&self) -> &BindGroup {
        &self.bind_group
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
        self.replace_texture(INITIAL_ATLAS_SIZE.min(self.max_size));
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
/// while `clip_bounds` stays in fixed screen coordinates. The quad has no
/// padding, so it must share a positive area with the clip to draw anything.
fn raster_rect_visible(rect: [f32; 4], scroll: [f32; 2], clip_bounds: [i32; 4]) -> bool {
    let [x, y, width, height] = rect;
    // Add in the shader's order so both round alike.
    let overlaps = |start: f32, size: f32, scroll: f32, low: i32, high: i32| {
        (start + scroll).max(low as f32) < (start + size + scroll).min(high as f32)
    };
    overlaps(x, width, scroll[0], clip_bounds[0], clip_bounds[2])
        && overlaps(y, height, scroll[1], clip_bounds[1], clip_bounds[3])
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

fn row_bytes(image: &RasterImage) -> Option<usize> {
    (image.size[0] as usize).checked_mul(if image.color { 4 } else { 1 })
}

/// Whether a nonempty image's pixels cover every row it declares.
fn has_valid_layout(image: &RasterImage) -> bool {
    let needed = row_bytes(image)
        .filter(|&row| row <= image.stride)
        .and_then(|row| {
            (image.size[1] as usize - 1)
                .checked_mul(image.stride)?
                .checked_add(row)
        });
    needed.is_some_and(|needed| needed <= image.pixels.len())
}

/// Expand an image that passed `has_valid_layout`.
fn to_rgba(image: &RasterImage) -> Vec<u8> {
    let row_bytes = row_bytes(image).expect("validated layout");
    let mut data = Vec::new();
    for row in 0..image.size[1] as usize {
        let start = row * image.stride;
        let pixels = &image.pixels[start..start + row_bytes];
        if image.color {
            data.extend_from_slice(pixels);
        } else {
            for &alpha in pixels {
                let srgb = linear_to_srgb(alpha);
                data.extend_from_slice(&[srgb, srgb, srgb, alpha]);
            }
        }
    }
    data
}

#[cfg(test)]
mod tests {
    use super::{ImageMemory, ImageState, RowPacker, raster_rect_visible};

    #[test]
    fn exact_fit_needs_no_trailing_gutter_and_failed_allocations_consume_nothing() {
        let mut packer = RowPacker::new(10, 10);
        assert_eq!(packer.allocate(4, 10), Some((0, 0)));
        assert_eq!(packer.allocate(6, 10), None);
        assert_eq!(packer.allocate(5, 10), Some((5, 0)));
        assert_eq!(packer.allocate(1, 1), None);
        packer.reset(10, 10);
        assert_eq!(packer.allocate(10, 10), Some((0, 0)));
    }

    #[test]
    fn raster_culling_applies_scroll_to_position_not_clip() {
        let rect = [100.0, 100.0, 10.0, 10.0];
        let clip = [0, 0, 50, 50];
        // Off-clip without scroll, brought into view by negative scroll.
        assert!(!raster_rect_visible(rect, [0.0, 0.0], clip));
        assert!(raster_rect_visible(rect, [-60.0, -60.0], clip));
        // Pushed out the other side by enough scroll.
        assert!(!raster_rect_visible(rect, [-111.0, -60.0], clip));
        // Touching an edge covers nothing. A fraction inside it does.
        assert!(!raster_rect_visible(rect, [-110.0, -60.0], clip));
        assert!(raster_rect_visible(rect, [-109.75, -60.0], clip));
        assert!(!raster_rect_visible(rect, [-50.0, -60.0], clip));
        assert!(raster_rect_visible(rect, [-50.25, -60.0], clip));
        // Empty and inverted clips hide everything.
        assert!(!raster_rect_visible(rect, [0.0, 0.0], [105, 0, 105, 200]));
        assert!(!raster_rect_visible(rect, [0.0, 0.0], [108, 0, 102, 200]));
    }

    fn record(memory: &mut ImageMemory<usize>, keys: std::ops::Range<usize>) -> usize {
        let mut misses = 0;
        memory.begin_record();
        for key in keys {
            if memory.recall(&key).is_none() {
                misses += 1;
                memory.learn(&key, ImageState::Never);
            }
        }
        memory.end_record();
        misses
    }

    #[test]
    fn image_memory_covers_a_stream_cycling_through_subpixel_phases() {
        // One key more per phase than the floor alone would accommodate.
        let mut memory = ImageMemory::default();
        let phase = |i: usize| i * 257..(i + 1) * 257;
        for i in 0..4 {
            assert_eq!(record(&mut memory, phase(i)), 257);
        }
        for i in 0..4 {
            assert_eq!(record(&mut memory, phase(i)), 0);
        }
    }

    #[test]
    fn image_memory_is_bounded_by_the_stream_without_trim() {
        let mut memory = ImageMemory::default();
        for i in 0..100 {
            record(&mut memory, i * 100..(i + 1) * 100);
            assert!(memory.entries.len() <= 1024);
        }
        // A stream larger than the floor keeps its own entries.
        assert_eq!(record(&mut memory, 50_000..55_000), 5_000);
        assert_eq!(record(&mut memory, 50_000..55_000), 0);
    }
}
