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
    /// Top left corner before scroll, modulo 2^32. The shader's addition
    /// wraps too, so every position that is visible comes out right.
    pub placement: [i32; 2],
    pub size: [u16; 2],
    pub atlas_origin: [u16; 2],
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
    /// The bitmap's corner before scroll, or `None` if it is clipped.
    fn visible_placement(
        &self,
        size: [u32; 2],
        bearing: [i32; 2],
        scroll: [f32; 2],
    ) -> Option<[i32; 2]> {
        let [x, y] = self.placement.origin.map(i64::from);
        let placement = [x + i64::from(bearing[0]), y - i64::from(bearing[1])];
        raster_visible(placement, size, scroll, self.clip_bounds)
            .then_some(placement.map(|v| v as i32))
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

/// Link each placement to the next one with the same image key. The
/// stream length terminates each chain. Only the links survive this pass,
/// so a stream of distinct keys needs no per-key vector allocations.
fn next_occurrences<K: Eq + Hash>(glyphs: &[NonVectorGlyph<K>]) -> Vec<usize> {
    let mut heads = FxHashMap::default();
    let mut next = vec![glyphs.len(); glyphs.len()];
    for (i, glyph) in glyphs.iter().enumerate().rev() {
        if let Some(later) = heads.insert(&glyph.placement.key, i) {
            next[i] = later;
        }
    }
    next
}

/// What a renderer knows about an image without having it in the atlas.
#[derive(Copy, Clone, Debug, PartialEq)]
enum ImageState {
    /// Empty, or too large for any texture on this device.
    Never,
    /// Resolved but omitted for lack of space. Plan with metrics alone
    /// until the key has a slot, then ask the host for its pixels.
    Unplaced {
        size: [u32; 2],
        bearing: [i32; 2],
        color: bool,
    },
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
    carried: bool,
}

mod planner;
use planner::{Request, Score, Slot};

#[cfg(test)]
mod packing_tests;
#[cfg(test)]
mod quality_tests;

/// Simple row-packing atlas allocator.
#[derive(Clone)]
struct RowPacker {
    // A square atlas packed in columns keeps its cursor in transposed space.
    columns: bool,
    width: u32,
    height: u32,
    cursor_x: u32,
    cursor_y: u32,
    row_height: u32,
}

impl RowPacker {
    fn new(width: u32, height: u32) -> Self {
        Self {
            columns: false,
            width,
            height,
            cursor_x: 0,
            cursor_y: 0,
            row_height: 0,
        }
    }

    fn allocate(&mut self, w: u32, h: u32) -> Option<(u16, u16)> {
        if self.columns {
            self.allocate_row(h, w).map(|(x, y)| (y, x))
        } else {
            self.allocate_row(w, h)
        }
    }

    fn allocate_row(&mut self, w: u32, h: u32) -> Option<(u16, u16)> {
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
        *self = Self::new(width, height);
    }
}

// Separate budgets let a clipped key release its reservation on first
// visible use even while we compare layouts. The first miss that cannot
// append is kept independently, since it may only be available once.
const STAGING_BYTES: usize = 16 * 1024 * 1024;

struct Image<'a, K> {
    key: &'a K,
    bearing: [i32; 2],
    color: bool,
    append: Option<Slot>,
    pixels: Option<RasterImage>,
}

impl<K> Image<'_, K> {
    fn unplaced(&self, size: [u32; 2]) -> ImageState {
        ImageState::Unplaced {
            size,
            bearing: self.bearing,
            color: self.color,
        }
    }

    fn cached(&self, size: [u32; 2], (x, y): Slot) -> CachedGlyph {
        CachedGlyph {
            atlas_x: x,
            atlas_y: y,
            atlas_w: size[0] as u16,
            atlas_h: size[1] as u16,
            placement_left: self.bearing[0],
            placement_top: self.bearing[1],
            is_color: self.color,
            carried: false,
        }
    }
}

fn upload(queue: &Queue, texture: &wgpu::Texture, (x, y): Slot, image: &RasterImage) {
    let [w, h] = image.size;
    queue.write_texture(
        wgpu::TexelCopyTextureInfo {
            texture,
            mip_level: 0,
            origin: wgpu::Origin3d {
                x: x.into(),
                y: y.into(),
                z: 0,
            },
            aspect: wgpu::TextureAspect::All,
        },
        &to_rgba(image),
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
}

struct Replacement<'a, K> {
    requests: &'a [Request],
    images: &'a [Image<'a, K>],
    plan: planner::Plan,
    append: Score,
    remaining: usize,
}

impl<K> Replacement<'_, K> {
    /// Delay texture allocation until reloads finish or the visible staging
    /// budget fills. Stream any excess directly to the private texture since
    /// the host may only be able to supply those pixels once.
    fn upload<T>(
        &self,
        mut fetch: impl FnMut(&K) -> RasterResult,
        mut create: impl FnMut() -> T,
        mut upload: impl FnMut(&T, usize, Slot, &RasterImage),
    ) -> Option<T> {
        let mut texture = None;
        let mut write = |i, pos, data: &RasterImage| {
            upload(texture.get_or_insert_with(&mut create), i, pos, data);
        };
        let mut remaining = self.remaining;
        let mut possible = self.plan.score;
        let mut pending = Vec::new();
        for (i, &slot) in self.plan.slots.iter().enumerate() {
            let Some(pos) = slot else { continue };
            let image = &self.images[i];
            if image.pixels.is_some() || image.append.is_some() {
                continue;
            }
            let request = &self.requests[i];
            match fetch(image.key) {
                RasterResult::Image(data)
                    if data.size == request.size
                        && data.bearing == image.bearing
                        && data.color == image.color
                        && has_valid_layout(&data) =>
                {
                    let bytes = data.pixels.capacity();
                    if bytes <= remaining {
                        remaining -= bytes;
                        pending.push((i, pos, data));
                    } else {
                        write(i, pos, &data);
                    }
                }
                _ => {
                    possible.uses -= request.uses;
                    possible.keys -= 1;
                    possible.resident -= usize::from(request.resident);
                    if possible <= self.append {
                        return None;
                    }
                }
            }
        }
        for (i, pos, data) in pending {
            write(i, pos, &data);
        }
        for (i, &slot) in self.plan.slots.iter().enumerate() {
            if let (Some(pos), Some(data)) = (slot, &self.images[i].pixels) {
                write(i, pos, data);
            }
        }
        // A winning layout may consist entirely of GPU copies.
        Some(texture.unwrap_or_else(create))
    }

    // Prefer extending the existing layout when it can still place every
    // visible key. This also keeps inactive renderers' images resident.
    fn extend_layout(&mut self, append: &RowPacker) -> bool {
        let size = self.plan.packer.width;
        if size <= append.width || self.plan.score.keys != self.images.len() {
            return false;
        }
        let mut grown = append.clone();
        grown.width = size;
        grown.height = size;
        let mut slots = Vec::with_capacity(self.images.len());
        for (request, image) in self.requests.iter().zip(self.images) {
            let [w, h] = request.size;
            let Some(pos) = image.append.or_else(|| grown.allocate(w, h)) else {
                return false;
            };
            slots.push(Some(pos));
        }
        self.plan.slots = slots;
        self.plan.packer = grown;
        true
    }
}

type CopyRegion = (Slot, Slot, [u32; 2]);

// Consecutive slots may move together. Only span the one-pixel gutter
// shared by both layouts, never a hole that might contain a fresh upload.
fn add_copy(regions: &mut Vec<CopyRegion>, src: Slot, dst: Slot, size: [u32; 2]) {
    if let Some((old_src, old_dst, extent)) = regions.last_mut() {
        let adjacent = |a: u16, b: u16, length: u32| u32::from(a) + length + 1 == u32::from(b);
        if extent[1] == size[1]
            && old_src.1 == src.1
            && old_dst.1 == dst.1
            && adjacent(old_src.0, src.0, extent[0])
            && adjacent(old_dst.0, dst.0, extent[0])
        {
            extent[0] += size[0] + 1;
            return;
        }
        if extent[0] == size[0]
            && old_src.0 == src.0
            && old_dst.0 == dst.0
            && adjacent(old_src.1, src.1, extent[1])
            && adjacent(old_dst.1, dst.1, extent[1])
        {
            extent[1] += size[1] + 1;
            return;
        }
    }
    regions.push((src, dst, size));
}

struct AtlasCopies {
    source: wgpu::Texture,
    destination: wgpu::Texture,
    regions: Vec<CopyRegion>,
}

/// Shared raster GPU resources, owned by `TextAtlas`.
pub(crate) struct RasterState<K> {
    device: Device,
    shader: wgpu::ShaderModule,
    pipeline_layout: wgpu::PipelineLayout,
    pipelines: Vec<(MultisampleState, Option<DepthStencilState>, RenderPipeline)>,
    atlas_texture: wgpu::Texture,
    pending_copies: Vec<AtlasCopies>,
    atlas_view: wgpu::TextureView,
    bind_group_layout: BindGroupLayout,
    bind_group: BindGroup,
    atlas_size: u32,
    max_size: u32,
    packer: RowPacker,
    glyph_cache: HashMap<K, CachedGlyph>,
    frame_used: HashSet<K>,
    trim_pending: bool,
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
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    multisampled: false,
                    view_dimension: wgpu::TextureViewDimension::D2,
                    sample_type: wgpu::TextureSampleType::Float { filterable: false },
                },
                count: None,
            }],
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
        let bind_group = create_bind_group(device, &bind_group_layout, &atlas_view);

        Self {
            shader,
            pipeline_layout,
            pipelines: Vec::new(),
            device: device.clone(),
            atlas_texture,
            pending_copies: Vec::new(),
            atlas_view,
            bind_group_layout,
            bind_group,
            atlas_size,
            max_size,
            packer: RowPacker::new(atlas_size, atlas_size),
            glyph_cache: HashMap::new(),
            frame_used: HashSet::new(),
            trim_pending: false,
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
                            format: wgpu::VertexFormat::Sint32x2,
                            offset: 0,
                            shader_location: 0,
                        },
                        wgpu::VertexAttribute {
                            format: wgpu::VertexFormat::Uint16x2,
                            offset: 8,
                            shader_location: 1,
                        },
                        wgpu::VertexAttribute {
                            format: wgpu::VertexFormat::Uint16x2,
                            offset: 12,
                            shader_location: 2,
                        },
                        wgpu::VertexAttribute {
                            format: wgpu::VertexFormat::Float32x4,
                            offset: 16,
                            shader_location: 3,
                        },
                        wgpu::VertexAttribute {
                            format: wgpu::VertexFormat::Float32,
                            offset: 32,
                            shader_location: 4,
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
        memory.begin_record();
        let unavailable = if glyphs
            .iter()
            .all(|nv| self.glyph_cache.contains_key(&nv.placement.key))
        {
            false
        } else {
            self.prepare_images(queue, host, glyphs, scroll, memory)
        };
        let mut instances = Vec::new();
        let mut keys = Vec::new();
        runs.clear();
        // Placement can reorder uploads. Walk the original stream to keep
        // area boundaries, vector interleaving, tint and depth unchanged.
        for nv in glyphs {
            let key = &nv.placement.key;
            let Some(cached) = self.glyph_cache.get_mut(key) else {
                continue;
            };
            let size = [cached.atlas_w.into(), cached.atlas_h.into()];
            let bearing = [cached.placement_left, cached.placement_top];
            let Some(placement) = nv.visible_placement(size, bearing, scroll) else {
                memory.learn(key, ImageState::Clipped { size, bearing });
                continue;
            };
            if cached.carried {
                cached.carried = false;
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
                placement,
                size: [cached.atlas_w, cached.atlas_h],
                atlas_origin: [cached.atlas_x, cached.atlas_y],
                color,
                depth: nv.depth,
            });
        }

        self.frame_used.extend(keys.iter().cloned());
        memory.end_record();
        (instances, keys, unavailable)
    }

    fn prepare_images(
        &mut self,
        queue: &Queue,
        host: &mut impl TextHost<ImageKey = K>,
        glyphs: &[NonVectorGlyph<K>],
        scroll: [f32; 2],
        memory: &mut ImageMemory<K>,
    ) -> bool {
        let mut deferred: FxHashMap<&K, RasterImage> = FxHashMap::default();
        let mut deferred_bytes = 0usize;
        let mut occurrences = None;
        let mut staged = 0usize;
        let mut append = self.packer.clone();
        let mut trigger = None;
        let mut requests: Vec<Request> = Vec::new();
        let mut images: Vec<Image<'_, K>> = Vec::new();
        let mut indices: FxHashMap<&K, Option<usize>> = FxHashMap::default();
        let mut unavailable = false;

        for (i, nv) in glyphs.iter().enumerate() {
            let key = &nv.placement.key;
            if let Some(&known) = indices.get(key) {
                let Some(index) = known else { continue };
                let request = &mut requests[index];
                if nv
                    .visible_placement(request.size, images[index].bearing, scroll)
                    .is_some()
                {
                    request.uses += 1;
                }
                continue;
            }
            let resident = self.glyph_cache.get(key);
            let previous = if resident.is_none() {
                memory.recall(key)
            } else {
                None
            };
            let (size, info) = if let Some(cached) = resident {
                let size = [cached.atlas_w.into(), cached.atlas_h.into()];
                let bearing = [cached.placement_left, cached.placement_top];
                if nv.visible_placement(size, bearing, scroll).is_none() {
                    memory.learn(key, ImageState::Clipped { size, bearing });
                    continue;
                }
                (
                    size,
                    Image {
                        key,
                        bearing,
                        color: cached.is_color,
                        append: Some((cached.atlas_x, cached.atlas_y)),
                        pixels: None,
                    },
                )
            } else if let Some(ImageState::Unplaced {
                size,
                bearing,
                color,
            }) = previous
                && append.clone().allocate(size[0], size[1]).is_none()
            {
                if nv.visible_placement(size, bearing, scroll).is_none() {
                    continue;
                }
                trigger.get_or_insert(images.len());
                (
                    size,
                    Image {
                        key,
                        bearing,
                        color,
                        append: None,
                        pixels: None,
                    },
                )
            } else {
                match previous {
                    Some(ImageState::Never) => continue,
                    Some(
                        ImageState::Clipped { size, bearing }
                        | ImageState::Unplaced { size, bearing, .. },
                    ) if nv.visible_placement(size, bearing, scroll).is_none() => {
                        continue;
                    }
                    _ => {}
                }
                let image = match deferred.remove(key) {
                    Some(image) => {
                        deferred_bytes -= image.pixels.capacity();
                        image
                    }
                    None => match host.raster_image(key) {
                        RasterResult::Image(image) => image,
                        RasterResult::Empty => {
                            memory.learn(key, ImageState::Never);
                            continue;
                        }
                        RasterResult::Unavailable => {
                            indices.insert(key, None);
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
                    indices.insert(key, None);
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
                if nv
                    .visible_placement(image.size, image.bearing, scroll)
                    .is_none()
                {
                    memory.learn(key, clipped);
                    let bytes = image.pixels.capacity();
                    if !deferred.is_empty() && bytes > STAGING_BYTES.saturating_sub(deferred_bytes)
                    {
                        continue;
                    }
                    let next = occurrences.get_or_insert_with(|| next_occurrences(glyphs));
                    let mut later = next[i];
                    while let Some(other) = glyphs.get(later) {
                        if other
                            .visible_placement(image.size, image.bearing, scroll)
                            .is_some()
                        {
                            deferred_bytes += bytes;
                            deferred.insert(key, image);
                            break;
                        }
                        later = next[later];
                    }
                    continue;
                }

                let slot = append.allocate(w, h);
                let bytes = image.pixels.capacity();
                let bearing = image.bearing;
                let color = image.color;
                let pixels = if slot.is_none() && trigger.is_none() {
                    trigger = Some(images.len());
                    Some(image)
                } else if bytes <= STAGING_BYTES - staged {
                    staged += bytes;
                    Some(image)
                } else {
                    // Spill only into unused space, never overwriting a live
                    // slot. Only spills without a slot may need a second fetch.
                    if let Some(pos) = slot {
                        upload(queue, &self.atlas_texture, pos, &image);
                    }
                    None
                };
                (
                    [w, h],
                    Image {
                        key,
                        bearing,
                        color,
                        append: slot,
                        pixels,
                    },
                )
            };
            indices.insert(key, Some(images.len()));
            requests.push(Request {
                size,
                uses: 1,
                resident: resident.is_some(),
            });
            images.push(info);
        }

        if let Some(first) = trigger {
            let mut score = Score::default();
            for (request, image) in requests.iter().zip(&images) {
                if image.append.is_some() {
                    score.include(request);
                }
            }
            if let Some(plan) =
                planner::replacement(self.atlas_size, self.max_size, &requests, score, first)
                && let Some(placed) = self.install_plan(
                    queue,
                    host,
                    &append,
                    Replacement {
                        requests: &requests,
                        images: &images,
                        append: score,
                        plan,
                        remaining: STAGING_BYTES - staged,
                    },
                )
            {
                if placed < requests.len() {
                    for (request, image) in requests.iter().zip(&images) {
                        if !self.glyph_cache.contains_key(image.key) {
                            memory.learn(image.key, image.unplaced(request.size));
                        }
                    }
                }
                return unavailable || placed < requests.len();
            }
        }
        self.packer = append;
        for (request, image) in requests.iter().zip(images) {
            if request.resident {
                continue;
            }
            if let Some(pos) = image.append {
                if let Some(pixels) = &image.pixels {
                    upload(queue, &self.atlas_texture, pos, pixels);
                }
                self.glyph_cache
                    .insert(image.key.clone(), image.cached(request.size, pos));
            } else {
                memory.learn(image.key, image.unplaced(request.size));
            }
        }
        unavailable || trigger.is_some()
    }

    // A replacement has a private binding until it actually beats append.
    fn install_plan(
        &mut self,
        queue: &Queue,
        host: &mut impl TextHost<ImageKey = K>,
        append: &RowPacker,
        mut replacement: Replacement<'_, K>,
    ) -> Option<usize> {
        let plan = &mut replacement.plan;
        // A same-size repack that evicts other streams can make them evict
        // us in turn. Keep the old growth policy in that case. The proposed
        // slots stay valid and the open row gains the extra width.
        if plan.packer.width == self.atlas_size
            && replacement.append.resident < self.glyph_cache.len()
        {
            let size = (self.atlas_size * 2).min(self.max_size);
            plan.packer.width = size;
            plan.packer.height = size;
        }
        let preserve = replacement.extend_layout(append);
        let mut cache = HashMap::new();
        let texture = replacement.upload(
            |key| host.raster_image(key),
            || create_atlas_texture(&self.device, replacement.plan.packer.width),
            |target, i, pos, pixels| {
                upload(queue, target, pos, pixels);
                let image = &replacement.images[i];
                cache.insert(
                    image.key.clone(),
                    image.cached(replacement.requests[i].size, pos),
                );
            },
        )?;
        let mut regions = Vec::new();
        for (i, &slot) in replacement.plan.slots.iter().enumerate() {
            let image = &replacement.images[i];
            // A slot with no staged pixels is either resident or a spill
            // already written into the old texture's unused space.
            if let (Some(src), Some(dst), None) = (image.append, slot, &image.pixels) {
                let size = replacement.requests[i].size;
                add_copy(&mut regions, src, dst, size);
                cache.insert(image.key.clone(), image.cached(size, dst));
            }
        }
        let placed = cache.len();
        if preserve {
            for (key, glyph) in &self.glyph_cache {
                if !cache.contains_key(key) {
                    let pos = (glyph.atlas_x, glyph.atlas_y);
                    add_copy(
                        &mut regions,
                        pos,
                        pos,
                        [glyph.atlas_w.into(), glyph.atlas_h.into()],
                    );
                }
            }
            self.glyph_cache.extend(cache);
        } else {
            // At the size limit, two alternating streams may just exceed
            // capacity. Spend at most one extra copy per visible key on
            // spare slots. An unused image gets only one such reprieve.
            if self.atlas_size == self.max_size && placed == replacement.images.len() {
                self.fill_spare_slots(&mut replacement.plan.packer, &mut cache, &mut regions);
            }
            self.glyph_cache = cache;
        }
        if !regions.is_empty() {
            self.pending_copies.push(AtlasCopies {
                source: self.atlas_texture.clone(),
                destination: texture.clone(),
                regions,
            });
        }
        self.install_texture(texture);
        self.packer = replacement.plan.packer;
        Some(placed)
    }

    fn fill_spare_slots(
        &self,
        packer: &mut RowPacker,
        cache: &mut HashMap<K, CachedGlyph>,
        regions: &mut Vec<CopyRegion>,
    ) {
        let mut spare: Vec<_> = self
            .glyph_cache
            .iter()
            .filter(|(key, glyph)| !glyph.carried && !cache.contains_key(*key))
            .collect();
        spare.sort_unstable_by_key(|(_, glyph)| (glyph.atlas_y, glyph.atlas_x));
        let limit = cache.len() * 2;
        for (key, &glyph) in spare {
            let mut glyph = glyph;
            let size = [glyph.atlas_w.into(), glyph.atlas_h.into()];
            if let Some(pos) = packer.allocate(size[0], size[1]) {
                add_copy(regions, (glyph.atlas_x, glyph.atlas_y), pos, size);
                (glyph.atlas_x, glyph.atlas_y) = pos;
                glyph.carried = true;
                cache.insert(key.clone(), glyph);
                if cache.len() == limit {
                    break;
                }
            }
        }
    }

    // Record order matters for A -> B -> C, even if renderers finish in
    // reverse order or a stamp change has since retired the binding.
    pub(super) fn encode_copies(&mut self, encoder: &mut wgpu::CommandEncoder) {
        for batch in self.pending_copies.drain(..) {
            for ((sx, sy), (dx, dy), [width, height]) in batch.regions {
                let mut src = batch.source.as_image_copy();
                src.origin.x = sx.into();
                src.origin.y = sy.into();
                let mut dst = batch.destination.as_image_copy();
                dst.origin.x = dx.into();
                dst.origin.y = dy.into();
                encoder.copy_texture_to_texture(
                    src,
                    dst,
                    wgpu::Extent3d {
                        width,
                        height,
                        depth_or_array_layers: 1,
                    },
                );
            }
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
        // A light frame may just be the smaller of two alternating streams.
        let light = self.atlas_size > INITIAL_ATLAS_SIZE
            && self.frame_used.len() < self.glyph_cache.len() / 4;
        if light && self.trim_pending {
            self.reset();
        } else {
            self.trim_pending = light;
            self.frame_used.clear();
        }
    }

    pub fn reset(&mut self) {
        self.replace_texture(INITIAL_ATLAS_SIZE.min(self.max_size));
    }

    fn replace_texture(&mut self, new_size: u32) {
        self.install_texture(create_atlas_texture(&self.device, new_size));
        self.packer.reset(new_size, new_size);
        self.glyph_cache.clear();
    }

    fn install_texture(&mut self, texture: wgpu::Texture) {
        self.generation += 1;
        self.trim_pending = false;
        self.frame_used.clear();
        self.atlas_size = texture.width();
        self.atlas_texture = texture;
        self.atlas_view = self
            .atlas_texture
            .create_view(&wgpu::TextureViewDescriptor::default());
        self.bind_group =
            create_bind_group(&self.device, &self.bind_group_layout, &self.atlas_view);
    }
}

/// Split scroll into whole pixels and a phase in [0, 1), rounded to 1/256
/// pixel. Every operation is exact after the rounding, so the vertex shader
/// arrives at the same values from the same uniform.
fn split_scroll(scroll: f32) -> (f32, f32) {
    let steps = (scroll * 256.0).round_ties_even();
    let whole = (steps * 0.00390625).floor();
    (whole, (steps - whole * 256.0) * 0.00390625)
}

/// CPU-side visibility test for a raster quad, on the whole pixels that the
/// shader covers. `placement` excludes scroll, while `clip_bounds` stays in
/// fixed screen coordinates. Sharing only an edge with the clip draws nothing.
fn raster_visible(
    placement: [i64; 2],
    size: [u32; 2],
    scroll: [f32; 2],
    clip_bounds: [i32; 4],
) -> bool {
    (0..2).all(|axis| {
        let (whole, phase) = split_scroll(scroll[axis]);
        // The shader needs the whole part as an i32. This also rejects NaN.
        if !(-2_147_483_648.0..2_147_483_648.0).contains(&whole) {
            return false;
        }
        let start = placement[axis] + whole as i64;
        let end = start + i64::from(size[axis]) + i64::from(phase > 0.0);
        start.max(clip_bounds[axis].into()) < end.min(clip_bounds[axis + 2].into())
    })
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
        usage: wgpu::TextureUsages::TEXTURE_BINDING
            | wgpu::TextureUsages::COPY_DST
            | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    })
}

fn create_bind_group(
    device: &Device,
    layout: &BindGroupLayout,
    view: &wgpu::TextureView,
) -> BindGroup {
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("raster text bind group"),
        layout,
        entries: &[wgpu::BindGroupEntry {
            binding: 0,
            resource: wgpu::BindingResource::TextureView(view),
        }],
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

/// The texture decodes RGB from sRGB while alpha stays linear. Every mask
/// has the same 256 possible premultiplied white texels.
static MASK_PIXELS: std::sync::LazyLock<[[u8; 4]; 256]> = std::sync::LazyLock::new(|| {
    std::array::from_fn(|index| {
        let alpha = index as u8;
        let srgb = linear_to_srgb(alpha);
        [srgb, srgb, srgb, alpha]
    })
});

/// Expand an image that passed `has_valid_layout`.
fn to_rgba(image: &RasterImage) -> std::borrow::Cow<'_, [u8]> {
    let row_bytes = row_bytes(image).expect("validated layout");
    let height = image.size[1] as usize;
    if image.color && image.stride == row_bytes {
        return std::borrow::Cow::Borrowed(&image.pixels[..row_bytes * height]);
    }
    let rows = image.pixels.chunks(image.stride).take(height);
    if !image.color {
        let table = &*MASK_PIXELS;
        let mut texels = Vec::with_capacity(row_bytes * height);
        for row in rows {
            texels.extend(
                row[..row_bytes]
                    .iter()
                    .map(|&alpha| table[usize::from(alpha)]),
            );
        }
        return std::borrow::Cow::Owned(texels.into_flattened());
    }
    let mut data = Vec::with_capacity(row_bytes * height);
    for row in rows {
        data.extend_from_slice(&row[..row_bytes]);
    }
    std::borrow::Cow::Owned(data)
}

#[cfg(test)]
mod tests {
    use super::{ImageMemory, ImageState, RowPacker, raster_visible, split_scroll};

    #[test]
    fn raster_copies_only_join_matching_runs_in_both_textures() {
        use super::add_copy;

        let mut regions = Vec::new();
        add_copy(&mut regions, (0, 2), (7, 8), [3, 4]);
        add_copy(&mut regions, (4, 2), (11, 8), [2, 4]);
        add_copy(&mut regions, (7, 2), (14, 8), [5, 4]);
        assert_eq!(regions, [((0, 2), (7, 8), [12, 4])]);
        add_copy(&mut regions, (0, 7), (7, 13), [12, 2]);
        assert_eq!(regions, [((0, 2), (7, 8), [12, 7])]);

        for (src, dst, size) in [
            ((13, 2), (21, 8), [2, 7]),  // destination gap
            ((14, 2), (20, 8), [2, 7]),  // source gap
            ((13, 2), (20, 8), [2, 6]),  // different heights
            ((13, 2), (20, 9), [2, 7]),  // shifted destination
            ((0, 10), (7, 16), [11, 2]), // different widths
        ] {
            let mut separate = regions.clone();
            add_copy(&mut separate, src, dst, size);
            assert_eq!(separate, [regions[0], (src, dst, size)]);
        }
    }

    #[test]
    fn uploads_preserve_all_mask_values_and_skip_row_padding() {
        let mut mask = super::RasterImage {
            size: [128, 2],
            stride: 130,
            bearing: [0, 0],
            color: false,
            pixels: (0..128).chain([42, 42]).chain(128..=255).collect(),
        };
        let expected: Vec<u8> = (0..=255)
            .flat_map(|a| {
                let v = super::linear_to_srgb(a);
                [v, v, v, a]
            })
            .collect();
        assert_eq!(super::to_rgba(&mask).as_ref(), expected);
        mask.color = true;
        mask.size = [32, 2];
        let color: Vec<u8> = (0..=255).collect();
        assert_eq!(super::to_rgba(&mask).as_ref(), color);
        mask.pixels = color;
        mask.stride = 128;
        assert_eq!(super::to_rgba(&mask).as_ptr(), mask.pixels.as_ptr());
    }

    #[test]
    fn failed_reloads_avoid_texture_allocation_until_the_staging_budget_spills() {
        use super::{Image, RasterImage, RasterResult, Replacement, Request, Score, planner};

        let pixel = || RasterImage {
            size: [1, 1],
            bearing: [0, 0],
            stride: 1,
            color: false,
            pixels: vec![255],
        };
        // Two unstaged keys and one staged trigger. Losing either reload
        // ties the score of a competing two-key layout.
        let keys = [0, 1, 2];
        let requests = keys.map(|_| Request {
            size: [1, 1],
            uses: 1,
            resident: false,
        });
        let images = keys.each_ref().map(|key| Image {
            key,
            bearing: [0, 0],
            color: false,
            append: None,
            pixels: (*key == 0).then(pixel),
        });
        let mut append = Score::default();
        append.include(&requests[1]);
        append.include(&requests[2]);
        let plan = planner::replacement(3, 6, &requests, append, 0).expect("three slots");
        let mut replacement = Replacement {
            requests: &requests,
            images: &images,
            plan,
            append,
            remaining: 1,
        };
        let mut allocations = 0;
        // First reload fits exactly, second fails. Retrying must cost no
        // texture until the provider recovers. With zero spare bytes even
        // the first reload has to be written immediately.
        for (remaining, ready, expected_allocations) in [
            (1, false, 0),
            (1, false, 0),
            (1, true, 1),
            (0, false, 2),
            (0, true, 3),
        ] {
            replacement.remaining = remaining;
            let mut fetched = Vec::new();
            let mut written = Vec::new();
            let texture = replacement.upload(
                |&key| {
                    fetched.push(key);
                    if key == 2 && !ready {
                        RasterResult::Unavailable
                    } else {
                        RasterResult::Image(pixel())
                    }
                },
                || allocations += 1,
                |_, i, _, _| written.push(i),
            );
            assert_eq!(fetched, [1, 2]);
            assert_eq!(allocations, expected_allocations);
            assert_eq!(texture.is_some(), ready);
            if ready {
                written.sort_unstable();
                assert_eq!(written, [0, 1, 2]);
            } else if remaining == 0 {
                assert_eq!(written, [1]);
            } else {
                assert!(written.is_empty());
            }
        }
    }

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
        let visible = |scroll, clip| raster_visible([100, 100], [10, 10], scroll, clip);
        let clip = [0, 0, 50, 50];
        // Off-clip without scroll, brought into view by negative scroll.
        assert!(!visible([0.0, 0.0], clip));
        assert!(visible([-60.0, -60.0], clip));
        // Pushed out the other side by enough scroll.
        assert!(!visible([-111.0, -60.0], clip));
        // Touching an edge covers nothing. A fraction inside it does.
        assert!(!visible([-110.0, -60.0], clip));
        assert!(visible([-109.75, -60.0], clip));
        assert!(!visible([-50.0, -60.0], clip));
        assert!(visible([-50.25, -60.0], clip));
        // Empty and inverted clips hide everything.
        assert!(!visible([0.0, 0.0], [105, 0, 105, 200]));
        assert!(!visible([0.0, 0.0], [108, 0, 102, 200]));
        assert!(!visible([f32::NAN, 0.0], [0, 0, 200, 200]));
        assert!(!visible([f32::INFINITY, 0.0], [0, 0, 200, 200]));
    }

    #[test]
    fn raster_culling_keeps_small_positions_from_large_terms() {
        let clip = [0, 0, 50, 50];
        let far = 1_i64 << 24;
        let scroll = [-(far as f32), 0.0];
        assert!(raster_visible([far, 0], [1, 1], scroll, clip));
        assert!(!raster_visible([far - 1, 0], [1, 1], scroll, clip));
        // Less than half a step does not reach the clip, half a pixel does.
        let left = [-1024, 0];
        assert!(!raster_visible(
            left,
            [1024, 1],
            [2.0_f32.powi(-16), 0.0],
            clip
        ));
        assert!(raster_visible(left, [1024, 1], [0.5, 0.0], clip));
    }

    #[test]
    fn scroll_splits_into_whole_pixels_and_a_nonnegative_phase() {
        for (scroll, whole, phase) in [
            (0.0, 0.0, 0.0),
            (3.0, 3.0, 0.0),
            (-3.0, -3.0, 0.0),
            (0.25, 0.0, 0.25),
            (-0.25, -1.0, 0.75),
            (-1e-10, 0.0, 0.0),
            // Ties go to the even step on both sides of zero.
            (1.0 / 512.0, 0.0, 0.0),
            (-1.0 / 512.0, 0.0, 0.0),
            (3.0 / 512.0, 0.0, 2.0 / 256.0),
            (-3.0 / 512.0, -1.0, 254.0 / 256.0),
            (511.0 / 512.0, 1.0, 0.0),
            (16_777_216.0, 16_777_216.0, 0.0),
        ] {
            assert_eq!(split_scroll(scroll), (whole, phase), "scroll {scroll}");
        }
    }

    #[test]
    fn occurrence_links_skip_unrelated_keys_and_end_at_stream_length() {
        let glyphs = [1, 2, 1, 1, 3, 2].map(|key| super::NonVectorGlyph {
            area: 0,
            before: 0,
            placement: super::RasterPlacement {
                key,
                origin: [0; 2],
            },
            color: [1.0; 4],
            depth: 0.0,
            clip_bounds: [0; 4],
        });
        assert_eq!(super::next_occurrences(&glyphs), [2, 5, 3, 6, 6, 6]);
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
