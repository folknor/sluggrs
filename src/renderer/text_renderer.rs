use crate::GlyphInstance;
use crate::renderer::input::{Color, RasterStamp, Run, TextHost};
use crate::renderer::raster_text::{ImageMemory, NonVectorGlyph, RasterRun, RasterVertex};
use crate::renderer::text_atlas::TextAtlas;
use crate::renderer::types::{
    DecorationExtents, DecorationMode, PhysicalDecoration, PrepareError, RenderError, TextArea,
};
use crate::renderer::viewport::Viewport;
use crate::{OutlineKey, Resolved};
use std::hash::Hash;

use rustc_hash::FxHashMap;
use wgpu::util::DeviceExt;
use wgpu::{
    BindGroup, BindGroupDescriptor, BindGroupEntry, Buffer, BufferBinding, BufferDescriptor,
    BufferUsages, COPY_BUFFER_ALIGNMENT, CommandEncoder, DepthStencilState, Device,
    MultisampleState, Queue, RenderPass, RenderPipeline,
};

use crate::renderer::types::TextBounds;

#[doc(hidden)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct PrepareStats {
    pub direct_hits: usize,
    pub misses: usize,
}

struct RetainedArea<T> {
    revision: u64,
    atlas_generation: u64,
    raster_stamp: Option<RasterStamp>,
    runs: Vec<Run<T>>,
}

struct PreparedArea {
    bounds: [f32; 4],
    decorations: Vec<PhysicalDecoration>,
    instances: std::ops::Range<usize>,
    borders: Vec<Option<(OutlineKey, f32)>>,
}

/// Per-decoration-draw paint. 32 bytes, matching `BorderParams` in the
/// border shader; the stride is padded to the device's dynamic-offset
/// alignment at upload.
#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct BorderUniform {
    color: [f32; 4],
    spread: f32,
    /// Matches `MODE_RING` in the border shader: 0 Solid, 1 Ring.
    mode: u32,
    offset: [f32; 2],
}

impl BorderUniform {
    fn of(color: [f32; 4], decoration: &PhysicalDecoration) -> Self {
        Self {
            color,
            spread: decoration.spread,
            mode: match decoration.mode {
                DecorationMode::Solid => 0,
                DecorationMode::Ring => 1,
            },
            offset: decoration.offset,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DrawStream {
    Normal,
    Raster,
    Border,
    /// A pre-blurred shadow composited from its own texture. Carries an index
    /// into `blur_jobs` rather than an instance range.
    Shadow,
}

#[derive(Clone, Copy)]
enum DrawMode {
    Fill,
    /// Painted beneath a fill that another draw supplies; writes no depth or
    /// stencil.
    Underlay,
    /// A Ring run, whose fragment emits the fill itself and therefore keeps
    /// the caller's depth and stencil behaviour.
    RingFill,
}

struct OrderedDraw {
    stream: DrawStream,
    range: std::ops::Range<u32>,
    mode: DrawMode,
    uniform_offset: u32,
}

/// Ordinary fills can share a draw across area boundaries when nothing
/// paints between them. Ring fills have area-specific paint uniforms.
fn push_fill(draws: &mut Vec<OrderedDraw>, stream: DrawStream, range: std::ops::Range<u32>) {
    if range.is_empty() {
        return;
    }
    if let Some(last) = draws.last_mut()
        && last.stream == stream
        && last.range.end == range.start
    {
        last.range.end = range.end;
    } else {
        draws.push(OrderedDraw {
            stream,
            range,
            mode: DrawMode::Fill,
            uniform_offset: 0,
        });
    }
}

/// Render one area's glyph coverage into a mask, blur it, and build the
/// composite record.
///
/// The mask is rendered in MASK-LOCAL space: the params uniform gives it the
/// mask's own size as the screen, and a scroll offset shifted by the source
/// origin, so a glyph lands at the same place relative to the mask that it
/// occupies on screen. The decoration's offset is deliberately NOT applied
/// here - it moves the finished shadow at composite time, and applying it
/// twice would double it.
#[allow(clippy::too_many_arguments)]
fn encode_blur_job<K: Clone + Eq + Hash>(
    resources: &mut crate::renderer::blur::BlurResources,
    device: &Device,
    queue: &Queue,
    encoder: &mut CommandEncoder,
    atlas: &TextAtlas<K>,
    instances: &[GlyphInstance],
    geometry: crate::renderer::blur::BlurGeometry,
    color: [f32; 4],
    resolution: crate::renderer::types::Resolution,
    scroll: [f32; 2],
    flags: u32,
    depth: f32,
) -> crate::renderer::blur::BlurJob {
    debug_assert!(
        instances
            .iter()
            .all(|instance| instance.clip == crate::UNBOUNDED_CLIP)
    );
    let cache = atlas.cache();
    let (width, height) = geometry.source_size();

    let mask = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("sluggrs shadow mask"),
        size: wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: crate::renderer::blur::MASK_FORMAT,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
        view_formats: &[],
    });
    let mask_view = mask.create_view(&wgpu::TextureViewDescriptor::default());

    let state = cache.get_or_create_mask_pipeline(device);

    // Per-job buffers, never reused: rewriting a shared buffer before submit
    // would let an already-encoded pass observe a later job's values.
    // Mask-local space. `instance.screen_rect` is UNSCROLLED and vs_border
    // adds params.scroll_offset, while `geometry.source` was measured in
    // scrolled space by instance_bounds - so the viewport scroll has to be
    // carried here too, or the mask is displaced by exactly -scroll.
    let params = crate::renderer::gpu_cache::Params {
        screen_size: [width as f32, height as f32],
        scroll_offset: [
            scroll[0] - geometry.source[0],
            scroll[1] - geometry.source[1],
        ],
        flags,
        ..crate::renderer::gpu_cache::Params::default()
    };
    let params_buffer = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
        label: Some("sluggrs shadow mask params"),
        contents: bytemuck::bytes_of(&params),
        usage: BufferUsages::UNIFORM,
    });
    let params_group = cache.create_uniforms_bind_group(device, &params_buffer);

    let decoration = BorderUniform {
        color: [1.0, 1.0, 1.0, 1.0],
        spread: 0.0,
        mode: 0,
        offset: [0.0, 0.0],
    };
    let decoration_buffer = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
        label: Some("sluggrs shadow mask decoration"),
        contents: bytemuck::bytes_of(&decoration),
        usage: BufferUsages::UNIFORM,
    });
    let alignment = device.limits().min_uniform_buffer_offset_alignment as u64;
    let stride = 32u64.next_multiple_of(alignment.max(1));
    let decoration_group = device.create_bind_group(&BindGroupDescriptor {
        label: Some("sluggrs shadow mask decoration bind group"),
        layout: &state.uniforms_layout,
        entries: &[BindGroupEntry {
            binding: 0,
            resource: wgpu::BindingResource::Buffer(BufferBinding {
                buffer: &decoration_buffer,
                offset: 0,
                size: std::num::NonZeroU64::new(stride.min(decoration_buffer.size())),
            }),
        }],
    });

    // Only the instances at this job's depth: the composite draws one quad at
    // one depth, so a mask holding glyphs from another depth would place them
    // at the wrong one.
    let at_depth: Vec<GlyphInstance> = instances
        .iter()
        .filter(|instance| instance.depth.to_bits() == depth.to_bits())
        .copied()
        .collect();
    let vertex_buffer = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
        label: Some("sluggrs shadow mask vertices"),
        contents: bytemuck::cast_slice(&at_depth),
        usage: BufferUsages::VERTEX,
    });

    {
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("sluggrs shadow mask"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &mask_view,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                    store: wgpu::StoreOp::Store,
                },
                depth_slice: None,
            })],
            multiview_mask: None,
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
        });
        pass.set_pipeline(&state.pipeline);
        pass.set_bind_group(0, &params_group, &[]);
        pass.set_bind_group(1, atlas.bind_group(), &[]);
        pass.set_bind_group(2, &decoration_group, &[0]);
        pass.set_vertex_buffer(0, vertex_buffer.slice(..));
        pass.draw(0..4, 0..at_depth.len() as u32);
    }

    let (_horizontal, vertical) =
        crate::renderer::blur::encode_blur(resources, device, queue, encoder, &mask_view, geometry);

    crate::renderer::blur::finish_job(
        resources,
        device,
        queue,
        vertical,
        geometry,
        color,
        [resolution.width as f32, resolution.height as f32],
        depth,
    )
}

/// A filtered decoration queued during instance emission, encoded once the
/// atlas storage buffer has been flushed.
struct PendingBlur {
    instances: std::ops::Range<u32>,
    geometry: crate::renderer::blur::BlurGeometry,
    color: [f32; 4],
    /// The mask is built from only the instances at this depth, and the
    /// composite is drawn at it.
    depth: f32,
}

/// The distinct depths present among these instances, farthest first.
///
/// A composite quad carries one depth, so a blurred shadow is built once per
/// depth. Compared by bit pattern: these are copied verbatim from what the
/// caller's `metadata_to_depth` produced, never arithmetic results.
///
/// # Known limitation
///
/// Partitioning is what lets each shadow be occluded at its glyphs' own
/// depth, but it is not the same picture as blurring the union. Where two
/// partitions' shadows overlap on screen they composite source-over, giving
/// `a + b(1-a)` rather than the single blur of the combined mask that CSS
/// `text-shadow` specifies, so the overlap reads darker. One quad cannot do
/// both, and occlusion was judged the more visible of the two errors. The
/// case needs an area whose glyphs carry different metadata AND whose
/// shadows overlap; sorting farthest-first at least makes the result
/// deterministic instead of dependent on glyph order.
fn distinct_depths(instances: &[GlyphInstance]) -> Vec<f32> {
    let mut depths: Vec<f32> = Vec::new();
    for instance in instances {
        if !depths
            .iter()
            .any(|seen| seen.to_bits() == instance.depth.to_bits())
        {
            depths.push(instance.depth);
        }
    }
    depths.sort_by(|a, b| b.partial_cmp(a).unwrap_or(std::cmp::Ordering::Equal));
    depths
}

/// Union of the rects of the instances at one depth, in scrolled screen
/// space, or `None` when none of them is at that depth.
fn instance_bounds_at_depth(
    instances: &[GlyphInstance],
    scroll: [f32; 2],
    depth: f32,
    flags: u32,
) -> Option<[f32; 4]> {
    let mut bounds: Option<[f32; 4]> = None;
    for instance in instances {
        if instance.depth.to_bits() != depth.to_bits() {
            continue;
        }
        let [x, y, w, h] = instance.screen_rect;
        // Match fill_padding in the shader, including the outer small-size taps.
        let aa = if flags & crate::SMALL_SIZE_AA != 0 && instance.ppem < 16.0 {
            DECORATION_AA + 1.0 / 3.0
        } else {
            DECORATION_AA
        };
        let rect = [
            x + scroll[0] - aa,
            y + scroll[1] - aa,
            x + scroll[0] + w + aa,
            y + scroll[1] + h + aa,
        ];
        bounds = Some(match bounds {
            None => rect,
            Some(b) => [
                b[0].min(rect[0]),
                b[1].min(rect[1]),
                b[2].max(rect[2]),
                b[3].max(rect[3]),
            ],
        });
    }
    bounds
}

/// Merge visible bitmap runs with the area's vector fills after its underlays.
/// Ring owns the fill for covered glyphs, which advance both the normal index
/// and the packed border index. Uncovered glyphs only advance the former.
fn push_area_fills(
    draws: &mut Vec<OrderedDraw>,
    vectors: std::ops::Range<u32>,
    mut border: u32,
    ring: Option<(u32, &[bool])>,
    rasters: &[RasterRun],
) {
    let mut normal = vectors.start;
    for run in rasters.iter().map(Some).chain(std::iter::once(None)) {
        let end = run.map_or(vectors.end, |r| r.before);
        if let Some((uniform_offset, covered)) = ring {
            let span = (normal - vectors.start) as usize..(end - vectors.start) as usize;
            for group in covered[span].chunk_by(|a, b| a == b) {
                let len = group.len() as u32;
                if group[0] {
                    draws.push(OrderedDraw {
                        stream: DrawStream::Border,
                        range: border..border + len,
                        mode: DrawMode::RingFill,
                        uniform_offset,
                    });
                    border += len;
                } else {
                    push_fill(draws, DrawStream::Normal, normal..normal + len);
                }
                normal += len;
            }
        } else {
            push_fill(draws, DrawStream::Normal, normal..end);
            normal = end;
        }
        if let Some(run) = run {
            push_fill(draws, DrawStream::Raster, run.range.clone());
        }
    }
}

/// Half-width in physical pixels of the analytic border's coverage ramp.
/// Small-size fill taps can extend further. The fill culling slack covers
/// them, and the mask bounds account for them in instance_bounds_at_depth.
pub(crate) const DECORATION_AA: f32 = 0.5;

/// The largest distance-query radius any of these decorations needs, or
/// `None` when there is nothing to draw. Offset is excluded on purpose.
fn widest_spread(decorations: &[PhysicalDecoration]) -> Option<f32> {
    decorations
        .iter()
        .map(|d| d.spread + DECORATION_AA)
        .fold(None, |acc: Option<f32>, r| {
            Some(acc.map_or(r, |a| a.max(r)))
        })
}

/// The two independent capacities one border blob must satisfy across
/// every use of its glyph in a frame.
#[derive(Clone, Copy, Default)]
pub(crate) struct BorderCapacity {
    /// Largest ppem the glyph is drawn at, bounding boundary accuracy.
    pub(crate) ppem: f32,
    /// Largest distance-query radius in FONT UNITS. A pixel radius cannot
    /// be compared across ppems, which is the whole point of this type.
    pub(crate) radius_units: f32,
}

impl BorderCapacity {
    /// Fold in one use of the glyph: `radius_px` at `ppem`, given the
    /// glyph's units-per-em.
    fn extend(&mut self, ppem: f32, radius_px: f32, units_per_em: f32) {
        self.ppem = self.ppem.max(ppem);
        let units = radius_px * units_per_em / ppem.max(f32::MIN_POSITIVE);
        self.radius_units = self.radius_units.max(units);
    }
}

fn instance_stream_unchanged(current: &[GlyphInstance], previous: &[GlyphInstance]) -> bool {
    bytemuck::cast_slice::<_, u8>(current) == bytemuck::cast_slice::<_, u8>(previous)
}

#[derive(Clone, Copy, PartialEq)]
struct FrameView {
    resolution: crate::renderer::types::Resolution,
    scroll: [f32; 2],
    flags: u32,
}

impl From<&Viewport> for FrameView {
    fn from(viewport: &Viewport) -> Self {
        Self {
            resolution: viewport.resolution(),
            scroll: viewport.scroll_offset(),
            flags: viewport.flags(),
        }
    }
}

/// A text renderer that uses the Slug algorithm to render text into an
/// existing render pass.
pub struct TextRenderer<T = (), K = ()> {
    vertex_buffer: Buffer,
    vertex_buffer_size: u64,
    pipeline: RenderPipeline,
    instances: Vec<GlyphInstance>,
    border_instances: Vec<GlyphInstance>,
    border_vertex_buffer: Option<Buffer>,
    border_vertex_buffer_size: u64,
    border_uniform_buffer: Option<Buffer>,
    border_uniform_bind_group: Option<BindGroup>,
    border_uniform_stride: u64,
    border_pipeline: Option<RenderPipeline>,
    /// The fill-owning variant, used for a Ring run. Keeps the caller's depth
    /// and stencil state, because that draw supplies the glyph's fill.
    ring_pipeline: Option<RenderPipeline>,
    /// Blur pipelines and sampler, created on first filtered decoration so a
    /// caller that never blurs pays nothing.
    blur: Option<crate::renderer::blur::BlurResources>,
    /// Composite pipeline for the surface format, resolved during prepare so
    /// render does not need the device.
    shadow_pipeline: Option<RenderPipeline>,
    /// This frame's blurred shadows. Rebuilt every prepare: a blurred result
    /// depends on the whole area mask, so an ordinary glyph-cache hit does
    /// not establish that a previous one is still valid.
    blur_jobs: Vec<crate::renderer::blur::BlurJob>,
    max_texture_dimension: u32,
    multisample: MultisampleState,
    depth_stencil: Option<DepthStencilState>,
    draws: Vec<OrderedDraw>,
    glyphs_to_render: u32,
    retained: FxHashMap<(u64, usize), RetainedArea<T>>,
    last_prepare_stats: PrepareStats,
    /// Atlas generation at last prepare() - detects trim(reset) between prepare and render.
    prepared_atlas_generation: u64,
    prepared_uploaded_bytes: u64,
    recorded_frame: Option<u64>,
    pending_emission: bool,
    frame_view: Option<FrameView>,
    prepared_areas: Vec<PreparedArea>,
    fill_keys: Vec<OutlineKey>,
    overflowed: Vec<OutlineKey>,
    raster_keys: Vec<K>,
    raster_stamp: Option<RasterStamp>,
    raster_generation: Option<u64>,
    retryable_failure: bool,
    pending_blurs: Vec<PendingBlur>,
    // Raster vertices use UVs normalized for the texture that produced them.
    raster_bind_group: Option<BindGroup>,
    /// Atlas identity recorded at construction; instance offsets cannot cross atlas instances.
    atlas_id: u64,
    // Raster fallback: per-frame instances drawn using TextAtlas's shared raster resources
    raster_pipeline: RenderPipeline,
    raster_instances: Vec<RasterVertex>,
    raster_vertex_buffer: Buffer,
    raster_vertex_buffer_size: u64,
    raster_runs: Vec<RasterRun>,
    raster_memory: ImageMemory<K>,
}

impl<T, K: Clone + Eq + Hash> TextRenderer<T, K> {
    pub fn new(
        atlas: &mut TextAtlas<K>,
        device: &Device,
        multisample: MultisampleState,
        depth_stencil: Option<DepthStencilState>,
    ) -> Self {
        let vertex_buffer_size = next_copy_buffer_size(4096);
        let vertex_buffer = device.create_buffer(&BufferDescriptor {
            label: Some("sluggrs vertices"),
            size: vertex_buffer_size,
            usage: BufferUsages::VERTEX | BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let pipeline = atlas.get_or_create_pipeline(device, multisample, depth_stencil.clone());

        let raster_pipeline =
            atlas.get_or_create_raster_pipeline(device, depth_stencil.clone(), multisample);

        let raster_vertex_buffer_size = 4096u64;
        let raster_vertex_buffer = device.create_buffer(&BufferDescriptor {
            label: Some("sluggrs raster vertices"),
            size: raster_vertex_buffer_size,
            usage: BufferUsages::VERTEX | BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        Self {
            vertex_buffer,
            vertex_buffer_size,
            pipeline,
            instances: Vec::new(),
            border_instances: Vec::new(),
            border_vertex_buffer: None,
            border_vertex_buffer_size: 0,
            border_uniform_buffer: None,
            border_uniform_bind_group: None,
            border_uniform_stride: 0,
            border_pipeline: None,
            ring_pipeline: None,
            blur: None,
            shadow_pipeline: None,
            blur_jobs: Vec::new(),
            max_texture_dimension: device.limits().max_texture_dimension_2d,
            multisample,
            depth_stencil,
            draws: Vec::new(),
            glyphs_to_render: 0,
            retained: FxHashMap::default(),
            last_prepare_stats: PrepareStats::default(),
            prepared_atlas_generation: 0,
            prepared_uploaded_bytes: 0,
            recorded_frame: None,
            pending_emission: false,
            frame_view: None,
            prepared_areas: Vec::new(),
            fill_keys: Vec::new(),
            overflowed: Vec::new(),
            raster_keys: Vec::new(),
            raster_stamp: None,
            raster_generation: None,
            retryable_failure: false,
            pending_blurs: Vec::new(),
            raster_bind_group: None,
            atlas_id: atlas.id(),
            raster_pipeline,
            raster_instances: Vec::new(),
            raster_vertex_buffer,
            raster_vertex_buffer_size,
            raster_runs: Vec::new(),
            raster_memory: ImageMemory::default(),
        }
    }

    /// Prepare text areas for rendering, with per-glyph depth mapping.
    ///
    /// Prepares one stream immediately. Submit the raster copies and blur
    /// passes in preparation order before dependent draws, even when
    /// skipping this draw. Later prepares can reuse the copied pixels.
    /// Use the atlas frame API
    /// to plan and upload once for all renderers sharing an atlas.
    #[allow(clippy::too_many_arguments)]
    pub fn prepare_with_depth<'a, H: TextHost<RasterToken = T, ImageKey = K, Source: 'a>>(
        &mut self,
        device: &Device,
        queue: &Queue,
        encoder: &mut CommandEncoder,
        host: &mut H,
        atlas: &mut TextAtlas<K>,
        viewport: &Viewport,
        text_areas: impl IntoIterator<Item = TextArea<'a, H::Source>>,
        metadata_to_depth: impl FnMut(usize) -> f32,
    ) -> Result<(), PrepareError> {
        atlas.begin_legacy();
        self.record(queue, host, atlas, viewport, text_areas, metadata_to_depth)?;
        let mut requirements = FxHashMap::default();
        self.border_requirements(&mut requirements);
        atlas.plan_borders(requirements);
        self.emit(device, queue, atlas);
        atlas.flush_uploads(queue, encoder, false);
        self.finish(device, queue, encoder, atlas);
        Ok(())
    }

    /// Record a stream into an explicit atlas frame. Submit it to
    /// `TextAtlas::finish_frame` before rendering.
    #[allow(clippy::too_many_arguments)]
    pub fn record_with_depth<'a, H: TextHost<RasterToken = T, ImageKey = K, Source: 'a>>(
        &mut self,
        queue: &Queue,
        host: &mut H,
        atlas: &mut TextAtlas<K>,
        viewport: &Viewport,
        text_areas: impl IntoIterator<Item = TextArea<'a, H::Source>>,
        metadata_to_depth: impl FnMut(usize) -> f32,
    ) -> Result<(), PrepareError> {
        let frame = atlas.collecting_frame();
        if self.is_recorded(atlas, frame) {
            atlas.remove_participant();
        }
        self.record(queue, host, atlas, viewport, text_areas, metadata_to_depth)?;
        atlas.add_participant();
        self.recorded_frame = Some(frame);
        Ok(())
    }

    #[hotpath::measure]
    #[allow(clippy::too_many_arguments)] // keeps the caller's depth callback local
    fn record<'a, H: TextHost<RasterToken = T, ImageKey = K, Source: 'a>>(
        &mut self,
        queue: &Queue,
        host: &mut H,
        atlas: &mut TextAtlas<K>,
        viewport: &Viewport,
        text_areas: impl IntoIterator<Item = TextArea<'a, H::Source>>,
        mut metadata_to_depth: impl FnMut(usize) -> f32,
    ) -> Result<(), PrepareError> {
        assert_eq!(
            atlas.id(),
            self.atlas_id,
            "TextRenderer must be prepared with the TextAtlas used to construct it"
        );
        let previous_instances = std::mem::take(&mut self.instances);
        let previous_glyph_count = std::mem::take(&mut self.glyphs_to_render);
        self.recorded_frame = None;
        self.frame_view = None;
        self.prepared_areas.clear();
        self.fill_keys.clear();
        self.overflowed.clear();
        self.raster_keys.clear();
        self.retryable_failure = false;
        self.pending_emission = false;
        self.draws.clear();
        self.raster_runs.clear();

        let resolution = viewport.resolution();
        let scroll = viewport.scroll_offset();
        let atlas_generation = atlas.generation();
        let raster_stamp = atlas.raster_stamp();
        let mut occurrences = FxHashMap::<u64, usize>::default();
        let mut stats = PrepareStats::default();
        let mut raster = Vec::new();
        let mut resolved = FxHashMap::default();

        for area in text_areas {
            let decorations = area.physical_decorations()?;
            let bounds = clipped_bounds(area.bounds, resolution);
            let extent = bounds[2]
                .saturating_sub(bounds[0])
                .max(bounds[3].saturating_sub(bounds[1]))
                .max(0) as u32;
            for d in decorations.iter().filter(|d| d.is_filtered()) {
                let support = crate::renderer::types::blur_support(d.blur) as u32;
                crate::renderer::blur::tile_span(self.max_texture_dimension, support, extent)
                    .ok_or(crate::renderer::DecorationError::BlurTooLarge)?;
            }
            let extents = DecorationExtents::of(&decorations, DECORATION_AA);
            let origin = [area.left, area.top];
            let slot = area.identity.map(|identity| {
                let occurrence = occurrences.entry(identity.source_id).or_default();
                let key = (identity.source_id, *occurrence);
                *occurrence += 1;
                (key, identity.revision)
            });
            let retained = slot.and_then(|(key, revision)| {
                self.retained.remove(&key).filter(|area| {
                    area.revision == revision
                        && area.atlas_generation == atlas_generation
                        && area.raster_stamp == raster_stamp
                })
            });
            let runs = if let Some(retained) = retained {
                stats.direct_hits += 1;
                retained.runs
            } else {
                stats.misses += 1;
                let mut runs = Vec::new();
                host.visit_runs(area.source, &mut |run| runs.push(run));
                runs
            };

            let start = self.instances.len();
            let mut borders = Vec::new();
            let mut all_faces_available = runs
                .iter()
                .all(|run| run.glyphs.iter().all(|glyph| glyph.variations.is_some()));
            self.retryable_failure |= !all_faces_available;
            let contiguous = host.contiguous_visibility(area.source);
            let mut started_visible_range = false;
            for run in &runs {
                if !coverage_visible(run.coverage, origin, area.scale, scroll, bounds, extents) {
                    if contiguous && started_visible_range {
                        break;
                    }
                    continue;
                }
                started_visible_range = true;
                for glyph in &run.glyphs {
                    if !coverage_visible(
                        glyph.coverage,
                        origin,
                        area.scale,
                        scroll,
                        bounds,
                        extents,
                    ) {
                        continue;
                    }
                    let depth = metadata_to_depth(glyph.metadata);
                    let color =
                        atlas.paint(color_to_f32(glyph.color.unwrap_or(area.default_color)));
                    let font = glyph.variations.as_ref().and_then(|_| {
                        atlas
                            .font_key(glyph.face)
                            .or_else(|| atlas.register_face(glyph.face, host.face(glyph.face)?))
                    });
                    if font.is_none() {
                        all_faces_available = false;
                        self.retryable_failure = true;
                    }
                    let outline =
                        font.zip(glyph.variations.as_ref())
                            .and_then(|(font, variations)| {
                                OutlineKey::new(
                                    font,
                                    glyph.id,
                                    variations.clone(),
                                    glyph.synthetic_italic,
                                )
                            });
                    let entry = outline.as_ref().map(|key| {
                        resolved.entry(key.clone()).or_insert_with(|| {
                            let entry = atlas.resolve(key);
                            match entry {
                                Resolved::Overflow => self.overflowed.push(key.clone()),
                                Resolved::Mono(_) | Resolved::Color(_) => {
                                    self.fill_keys.push(key.clone());
                                }
                                Resolved::NotVector => {}
                            }
                            entry
                        })
                    });
                    let (glyph_offset, cmd_texels, units, rect) = match entry {
                        Some(Resolved::Mono(entry)) => {
                            (entry.glyph_offset, 0, entry.units_per_em, entry.bounds)
                        }
                        Some(Resolved::Color(entry)) => (
                            entry.glyph_offset,
                            entry.cmd_texels,
                            entry.units_per_em,
                            entry.bounds,
                        ),
                        _ => {
                            if raster_stamp.is_some()
                                && let Some(placement) = host.raster_placement(
                                    &glyph.raster_token,
                                    origin,
                                    area.scale,
                                    run.baseline,
                                )
                            {
                                raster.push(NonVectorGlyph {
                                    area: self.prepared_areas.len(),
                                    before: self.instances.len() as u32,
                                    placement,
                                    color,
                                    depth,
                                    clip_bounds: bounds,
                                });
                            }
                            continue;
                        }
                    };
                    let ppem = glyph.size * area.scale;
                    let scale = ppem / units;
                    let [min_x, min_y, max_x, max_y] = rect;
                    let x = area.left + glyph.position[0] * area.scale;
                    let y = area.top + (run.baseline + glyph.position[1]) * area.scale;
                    let screen_rect = [
                        x + min_x * scale,
                        y - max_y * scale,
                        (max_x - min_x) * scale,
                        (max_y - min_y) * scale,
                    ];
                    let mono = cmd_texels == 0;
                    let envelope = if mono {
                        extents
                    } else {
                        DecorationExtents::default()
                    };
                    if vector_rect_visible(screen_rect, scroll, bounds, envelope) {
                        self.instances.push(GlyphInstance {
                            screen_rect,
                            color,
                            glyph_offset,
                            cmd_texels,
                            clip: crate::UNBOUNDED_CLIP,
                            depth,
                            ppem,
                        });
                        borders.push(outline.filter(|_| mono).map(|key| (key, units)));
                    }
                }
            }
            if all_faces_available && let Some((key, revision)) = slot {
                self.retained.insert(
                    key,
                    RetainedArea {
                        revision,
                        atlas_generation,
                        raster_stamp,
                        runs,
                    },
                );
            }
            self.prepared_areas.push(PreparedArea {
                bounds: bounds.map(|value| value as f32),
                decorations,
                instances: start..self.instances.len(),
                borders,
            });
        }

        self.retained.retain(|(id, occurrence), _| {
            occurrences.get(id).is_some_and(|count| occurrence < count)
        });

        if self.raster_stamp != raster_stamp {
            self.raster_memory.clear();
        }
        let (raster_instances, raster_keys, unavailable) = atlas.rasterize_glyphs(
            queue,
            host,
            &raster,
            scroll,
            &mut self.raster_runs,
            &mut self.raster_memory,
        );
        self.retryable_failure |= unavailable || !self.overflowed.is_empty();
        self.raster_instances = raster_instances;
        self.raster_keys = raster_keys;
        self.raster_stamp = raster_stamp;
        self.raster_generation = atlas.raster_generation();
        self.raster_bind_group = if self.raster_instances.is_empty() {
            None
        } else {
            atlas.raster_bind_group().cloned()
        };
        if previous_glyph_count as usize == self.instances.len()
            && instance_stream_unchanged(&self.instances, &previous_instances)
        {
            self.glyphs_to_render = previous_glyph_count;
        }
        self.prepared_atlas_generation = atlas_generation;
        self.frame_view = Some(viewport.into());
        self.pending_emission = true;
        self.last_prepare_stats = stats;
        Ok(())
    }

    /// Replay the fill dependencies of a retained stream in the open frame.
    /// Record again if the atlas layout or viewport has changed.
    pub fn replay(
        &mut self,
        atlas: &mut TextAtlas<K>,
        viewport: &Viewport,
    ) -> Result<(), RenderError> {
        let frame = atlas.collecting_frame();
        if self.atlas_id != atlas.id()
            || self.prepared_atlas_generation != atlas.generation()
            || self.frame_view != Some(viewport.into())
        {
            return Err(RenderError::RemovedFromAtlas);
        }
        for key in &self.overflowed {
            atlas.resolve(key);
        }
        if self.retryable_failure
            || self.raster_stamp != atlas.raster_stamp()
            || (!self.raster_keys.is_empty() && self.raster_generation != atlas.raster_generation())
            || !atlas.mark_raster_used(&self.raster_keys)
            || self.fill_keys.iter().any(|key| !atlas.mark_used(key))
        {
            return Err(RenderError::RemovedFromAtlas);
        }
        if self.recorded_frame == Some(frame) {
            return Ok(());
        }
        atlas.add_participant();
        self.recorded_frame = Some(frame);
        self.pending_emission = true;
        Ok(())
    }

    pub(crate) fn is_recorded(&self, atlas: &TextAtlas<K>, frame: u64) -> bool {
        self.atlas_id == atlas.id() && self.recorded_frame == Some(frame) && self.pending_emission
    }

    pub(crate) fn border_requirements(
        &self,
        requirements: &mut FxHashMap<OutlineKey, BorderCapacity>,
    ) {
        for area in &self.prepared_areas {
            let Some(radius) = widest_spread(&area.decorations) else {
                continue;
            };
            for (instance, border) in self.instances[area.instances.clone()]
                .iter()
                .zip(&area.borders)
            {
                if let Some((key, units)) = border {
                    requirements.entry(key.clone()).or_default().extend(
                        instance.ppem,
                        radius,
                        *units,
                    );
                }
            }
        }
    }

    pub(crate) fn emit(&mut self, device: &Device, queue: &Queue, atlas: &mut TextAtlas<K>) {
        let FrameView { scroll, flags, .. } = self.frame_view.expect("recorded viewport");
        let previous_border_instances = std::mem::take(&mut self.border_instances);
        self.draws.clear();
        self.pending_blurs.clear();
        // An empty draw list selects the single vector draw in render().
        if self.raster_runs.is_empty()
            && self
                .prepared_areas
                .iter()
                .all(|area| area.decorations.is_empty())
        {
            return;
        }
        let mut border_uniforms = Vec::new();
        let mut rasters = self.raster_runs.as_slice();
        for (area_index, area) in self.prepared_areas.iter().enumerate() {
            let decorations = &area.decorations;
            let ring = decorations
                .first()
                .filter(|d| d.mode == DecorationMode::Ring)
                .copied();
            let normal_start = area.instances.start as u32;
            let normal_end = area.instances.end as u32;
            let border_start = self.border_instances.len() as u32;
            let mut decorated_for_runs = Vec::new();
            if let Some(radius) = widest_spread(decorations) {
                for (instance, border) in self.instances[area.instances.clone()]
                    .iter()
                    .zip(&area.borders)
                {
                    let descriptor = border.as_ref().and_then(|(key, units)| {
                        atlas.border_descriptor(key, instance.ppem, radius, *units)
                    });
                    if ring.is_some() {
                        decorated_for_runs.push(descriptor.is_some());
                    }
                    if let Some(glyph_offset) = descriptor {
                        self.border_instances.push(GlyphInstance {
                            glyph_offset,
                            ..*instance
                        });
                    }
                }
            }
            let border_end = self.border_instances.len() as u32;
            // Every decoration of this area draws the SAME instance range -
            // offset and dilation live in the uniform and are applied in the
            // vertex shader, so N decorations cost N uniform rebinds rather
            // than N copies of the instance stream.
            //
            // ONE traversal in reverse, emitting whichever kind each entry
            // is. The list is back-to-front like CSS text-shadow, so the
            // first entry paints on top and is encoded last. Walking the
            // filtered entries and the analytic ones as two separate groups
            // would reorder them relative to each other: [blur, solid] must
            // paint solid first, but two groups put the blur first.
            //
            // Every analytic decoration draws the SAME instance range -
            // offset and dilation live in the uniform and are applied in the
            // vertex shader - so N of them cost N uniform rebinds rather than
            // N copies of the instance stream.
            if border_end > border_start {
                // Index 0 is skipped when it is the ring: that one is emitted
                // below, interleaved with the COLR runs, so mono and COLR
                // glyphs keep their relative order at the fill stage.
                let analytic_end = decorations.len();
                let analytic_start = usize::from(ring.is_some());
                for decoration in decorations[analytic_start..analytic_end].iter().rev() {
                    if decoration.is_filtered() {
                        let instances =
                            &self.border_instances[border_start as usize..border_end as usize];
                        let support = crate::renderer::types::blur_support(decoration.blur);
                        // One composite quad carries one depth, so a mask
                        // spanning glyphs at different depths would have to
                        // pick one and be occluded wrongly for the rest.
                        // Partition instead: one job per distinct depth,
                        // which is a single job for the usual case where an
                        // area's glyphs share a depth.
                        for depth in distinct_depths(instances) {
                            let Some(glyph_bounds) =
                                instance_bounds_at_depth(instances, scroll, depth, flags)
                            else {
                                continue;
                            };
                            let Some(geometry) = crate::renderer::blur::BlurGeometry::new(
                                glyph_bounds,
                                area.bounds,
                                decoration.offset,
                                decoration.blur,
                                support,
                            ) else {
                                continue;
                            };
                            // Queued rather than encoded here: the atlas
                            // storage buffer is not flushed until after this
                            // pass, and the mask reads glyph data out of it.
                            for geometry in geometry.tiles(self.max_texture_dimension) {
                                self.draws.push(OrderedDraw {
                                    stream: DrawStream::Shadow,
                                    range: self.pending_blurs.len() as u32
                                        ..self.pending_blurs.len() as u32 + 1,
                                    mode: DrawMode::Underlay,
                                    uniform_offset: 0,
                                });
                                self.pending_blurs.push(PendingBlur {
                                    instances: border_start..border_end,
                                    geometry,
                                    color: atlas.paint(decoration.color),
                                    depth,
                                });
                            }
                        }
                    } else {
                        let uniform_offset = border_uniforms.len() as u32;
                        border_uniforms
                            .push(BorderUniform::of(atlas.paint(decoration.color), decoration));
                        self.draws.push(OrderedDraw {
                            stream: DrawStream::Border,
                            range: border_start..border_end,
                            mode: DrawMode::Underlay,
                            uniform_offset,
                        });
                    }
                }
            }

            let ring_fill = ring.map(|ring| {
                let offset = border_uniforms.len() as u32;
                border_uniforms.push(BorderUniform::of(atlas.paint(ring.color), &ring));
                (offset, decorated_for_runs.as_slice())
            });
            let count = rasters.iter().take_while(|r| r.area == area_index).count();
            let (area_rasters, remaining) = rasters.split_at(count);
            rasters = remaining;
            push_area_fills(
                &mut self.draws,
                normal_start..normal_end,
                border_start,
                ring_fill,
                area_rasters,
            );
        }
        debug_assert!(rasters.is_empty());

        self.upload_border_resources(
            device,
            queue,
            atlas,
            &border_uniforms,
            !instance_stream_unchanged(&self.border_instances, &previous_border_instances),
        );
    }

    pub(crate) fn finish(
        &mut self,
        device: &Device,
        queue: &Queue,
        encoder: &mut CommandEncoder,
        atlas: &TextAtlas<K>,
    ) {
        self.prepared_uploaded_bytes = atlas.uploaded_bytes();
        let FrameView {
            resolution,
            scroll,
            flags,
        } = self.frame_view.expect("recorded viewport");
        self.blur_jobs.clear();
        if !self.pending_blurs.is_empty() {
            let resources = self
                .blur
                .get_or_insert_with(|| crate::renderer::blur::BlurResources::new(device));
            self.shadow_pipeline = Some(
                resources
                    .shadow_pipeline(
                        device,
                        atlas.format(),
                        self.multisample,
                        self.depth_stencil.clone(),
                    )
                    .clone(),
            );
            for pending in self.pending_blurs.drain(..) {
                let instances = &self.border_instances
                    [pending.instances.start as usize..pending.instances.end as usize];
                self.blur_jobs.push(encode_blur_job(
                    resources,
                    device,
                    queue,
                    encoder,
                    atlas,
                    instances,
                    pending.geometry,
                    pending.color,
                    resolution,
                    scroll,
                    flags,
                    pending.depth,
                ));
            }
        }
        if self.glyphs_to_render as usize != self.instances.len() {
            self.upload_vertices(device, queue);
        }
        self.upload_raster_vertices(device, queue);
        self.pending_emission = false;
    }

    /// Upload the instance buffer to the GPU.
    fn upload_vertices(&mut self, device: &Device, queue: &Queue) {
        self.glyphs_to_render = self.instances.len() as u32;

        if self.instances.is_empty() {
            return;
        }

        let vertices_raw = bytemuck::cast_slice(&self.instances);

        if self.vertex_buffer_size >= vertices_raw.len() as u64 {
            queue.write_buffer(&self.vertex_buffer, 0, vertices_raw);
        } else {
            self.vertex_buffer.destroy();

            let new_size = next_copy_buffer_size(vertices_raw.len() as u64);
            self.vertex_buffer = device.create_buffer(&BufferDescriptor {
                label: Some("sluggrs vertices"),
                size: new_size,
                usage: BufferUsages::VERTEX | BufferUsages::COPY_DST,
                mapped_at_creation: true,
            });
            self.vertex_buffer
                .slice(..)
                .get_mapped_range_mut()
                .expect("vertex buffer was created with mapped_at_creation")
                .slice(..vertices_raw.len())
                .copy_from_slice(vertices_raw);
            self.vertex_buffer.unmap();
            self.vertex_buffer_size = new_size;
        }
    }

    fn upload_border_resources(
        &mut self,
        device: &Device,
        queue: &Queue,
        atlas: &TextAtlas<K>,
        uniforms: &[BorderUniform],
        upload_instances: bool,
    ) {
        if self.border_instances.is_empty() {
            return;
        }
        let raw = bytemuck::cast_slice(&self.border_instances);
        let mut recreated = false;
        if self.border_vertex_buffer_size < raw.len() as u64 {
            if let Some(buffer) = self.border_vertex_buffer.take() {
                buffer.destroy();
            }
            self.border_vertex_buffer_size = next_copy_buffer_size(raw.len() as u64);
            self.border_vertex_buffer = Some(device.create_buffer(&BufferDescriptor {
                label: Some("sluggrs border vertices"),
                size: self.border_vertex_buffer_size,
                usage: BufferUsages::VERTEX | BufferUsages::COPY_DST,
                mapped_at_creation: false,
            }));
            recreated = true;
        }
        if upload_instances || recreated {
            queue.write_buffer(
                self.border_vertex_buffer
                    .as_ref()
                    .expect("border vertex buffer"),
                0,
                raw,
            );
        }

        // Two variants of the same shader. An underlay must not write depth
        // or stencil - the fill above it owns those - while a Ring's fragment
        // IS the fill and must keep the caller's state verbatim.
        let state = atlas.get_or_create_border_pipeline(
            device,
            self.multisample,
            self.depth_stencil.clone(),
            false,
        );
        self.border_pipeline = Some(state.pipeline);
        self.ring_pipeline = Some(
            atlas
                .get_or_create_border_pipeline(
                    device,
                    self.multisample,
                    self.depth_stencil.clone(),
                    true,
                )
                .pipeline,
        );
        let alignment = u64::from(device.limits().min_uniform_buffer_offset_alignment);
        self.border_uniform_stride = 32u64.next_multiple_of(alignment.max(1));
        let required = self.border_uniform_stride * uniforms.len() as u64;
        let recreate = self
            .border_uniform_buffer
            .as_ref()
            .is_none_or(|buffer| buffer.size() < required);
        if recreate {
            let buffer = device.create_buffer(&BufferDescriptor {
                label: Some("sluggrs border uniforms"),
                size: required.max(32),
                usage: BufferUsages::UNIFORM | BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            let bind_group = device.create_bind_group(&BindGroupDescriptor {
                label: Some("sluggrs border uniforms bind group"),
                layout: &state.uniforms_layout,
                entries: &[BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::Buffer(BufferBinding {
                        buffer: &buffer,
                        offset: 0,
                        size: std::num::NonZeroU64::new(32),
                    }),
                }],
            });
            self.border_uniform_buffer = Some(buffer);
            self.border_uniform_bind_group = Some(bind_group);
        }
        let buffer = self
            .border_uniform_buffer
            .as_ref()
            .expect("border buffer created");
        for (index, uniform) in uniforms.iter().enumerate() {
            queue.write_buffer(
                buffer,
                self.border_uniform_stride * index as u64,
                bytemuck::bytes_of(uniform),
            );
        }
    }

    fn upload_raster_vertices(&mut self, device: &Device, queue: &Queue) {
        if self.raster_instances.is_empty() {
            return;
        }

        let data = bytemuck::cast_slice(&self.raster_instances);

        if self.raster_vertex_buffer_size >= data.len() as u64 {
            queue.write_buffer(&self.raster_vertex_buffer, 0, data);
        } else {
            self.raster_vertex_buffer.destroy();
            let new_size = (data.len() as u64).next_power_of_two().max(4096);
            self.raster_vertex_buffer = device.create_buffer(&BufferDescriptor {
                label: Some("sluggrs raster vertices"),
                size: new_size,
                usage: BufferUsages::VERTEX | BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            queue.write_buffer(&self.raster_vertex_buffer, 0, data);
            self.raster_vertex_buffer_size = new_size;
        }
    }

    /// Prepares all of the provided text areas for rendering. Submit the
    /// encoder as described in [`Self::prepare_with_depth`].
    #[allow(clippy::too_many_arguments)] // matches cryoglyph's API
    pub fn prepare<'a, H: TextHost<RasterToken = T, ImageKey = K, Source: 'a>>(
        &mut self,
        device: &Device,
        queue: &Queue,
        encoder: &mut CommandEncoder,
        host: &mut H,
        atlas: &mut TextAtlas<K>,
        viewport: &Viewport,
        text_areas: impl IntoIterator<Item = TextArea<'a, H::Source>>,
    ) -> Result<(), PrepareError> {
        self.prepare_with_depth(
            device, queue, encoder, host, atlas, viewport, text_areas, zero_depth,
        )
    }

    /// Renders all layouts that were previously provided to `prepare`.
    pub fn render(
        &self,
        atlas: &TextAtlas<K>,
        viewport: &Viewport,
        pass: &mut RenderPass<'_>,
    ) -> Result<(), RenderError> {
        if atlas.id() != self.atlas_id || self.pending_emission {
            return Err(RenderError::RemovedFromAtlas);
        }

        // Detect trim(compaction) between prepare() and render(): the atlas was
        // recreated so our instance buffer references stale glyph offsets.
        if !atlas.covers(self.prepared_atlas_generation, self.prepared_uploaded_bytes) {
            return Err(RenderError::RemovedFromAtlas);
        }

        if self.draws.is_empty() && self.glyphs_to_render > 0 {
            pass.set_pipeline(&self.pipeline);
            pass.set_bind_group(0, viewport.bind_group_for(atlas.color_mode()), &[]);
            pass.set_bind_group(1, atlas.bind_group(), &[]);
            pass.set_vertex_buffer(0, self.vertex_buffer.slice(..));
            pass.draw(0..4, 0..self.glyphs_to_render);
        } else if !self.draws.is_empty() {
            pass.set_bind_group(0, viewport.bind_group_for(atlas.color_mode()), &[]);
            pass.set_bind_group(1, atlas.bind_group(), &[]);
            for draw in &self.draws {
                match (draw.stream, draw.mode) {
                    (DrawStream::Border, mode @ (DrawMode::Underlay | DrawMode::RingFill)) => {
                        let pipeline = match mode {
                            DrawMode::RingFill => {
                                self.ring_pipeline.as_ref().expect("ring pipeline")
                            }
                            _ => self.border_pipeline.as_ref().expect("border pipeline"),
                        };
                        pass.set_pipeline(pipeline);
                        let offset =
                            (u64::from(draw.uniform_offset) * self.border_uniform_stride) as u32;
                        pass.set_bind_group(
                            2,
                            self.border_uniform_bind_group
                                .as_ref()
                                .expect("border bind group"),
                            &[offset],
                        );
                        pass.set_vertex_buffer(
                            0,
                            self.border_vertex_buffer
                                .as_ref()
                                .expect("border vertex buffer")
                                .slice(..),
                        );
                    }
                    (DrawStream::Normal, DrawMode::Fill) => {
                        pass.set_pipeline(&self.pipeline);
                        pass.set_vertex_buffer(0, self.vertex_buffer.slice(..));
                    }
                    (DrawStream::Raster, DrawMode::Fill) => {
                        pass.set_pipeline(&self.raster_pipeline);
                        pass.set_bind_group(
                            1,
                            self.raster_bind_group
                                .as_ref()
                                .expect("prepared raster binding"),
                            &[],
                        );
                        pass.set_vertex_buffer(0, self.raster_vertex_buffer.slice(..));
                        pass.draw(0..4, draw.range.clone());
                        pass.set_bind_group(1, atlas.bind_group(), &[]);
                        continue;
                    }
                    // A blurred shadow is already rendered into its own
                    // texture; compositing is one quad, not an instance run.
                    (DrawStream::Shadow, _) => {
                        let job = &self.blur_jobs[draw.range.start as usize];
                        let pipeline = self
                            .shadow_pipeline
                            .as_ref()
                            .expect("shadow pipeline created during prepare");
                        pass.set_pipeline(pipeline);
                        pass.set_bind_group(0, &job.bind_group, &[]);
                        pass.draw(0..4, 0..1);
                        // The composite borrows group 0 for its own layout;
                        // restore the shared bindings or the next glyph draw
                        // validates against the shadow's bind group.
                        pass.set_bind_group(0, viewport.bind_group_for(atlas.color_mode()), &[]);
                        pass.set_bind_group(1, atlas.bind_group(), &[]);
                        continue;
                    }
                    _ => unreachable!("draw stream and mode agree"),
                }
                pass.draw(0..4, draw.range.clone());
            }
        }

        Ok(())
    }

    pub fn trim(&mut self) {
        // Raster trim is handled by TextAtlas::trim()
    }

    /// Vector instances emitted by the last `prepare()` call.
    ///
    /// This exists for integration tests that assert placement without a
    /// render pass; it is not part of the stable API.
    #[doc(hidden)]
    pub fn prepared_instances(&self) -> &[GlyphInstance] {
        &self.instances
    }

    #[doc(hidden)]
    pub fn last_prepare_stats(&self) -> PrepareStats {
        self.last_prepare_stats
    }
}

fn clipped_bounds(bounds: TextBounds, resolution: crate::renderer::types::Resolution) -> [i32; 4] {
    [
        bounds.left.max(0),
        bounds.top.max(0),
        bounds.right.min(resolution.width as i32),
        bounds.bottom.min(resolution.height as i32),
    ]
}

/// A run whose own box is outside the bounds can still be needed: its
/// decorations reach further. `extents.top` widens the top edge and
/// `extents.bottom` the bottom, independently - a downward shadow must not
/// resurrect a run above the viewport.
fn coverage_visible(
    coverage: Option<[f32; 4]>,
    origin: [f32; 2],
    scale: f32,
    scroll: [f32; 2],
    bounds: [i32; 4],
    extents: DecorationExtents,
) -> bool {
    coverage.is_none_or(|[left, top, right, bottom]| {
        vector_rect_visible(
            [
                origin[0] + left * scale,
                origin[1] + top * scale,
                (right - left) * scale,
                (bottom - top) * scale,
            ],
            scroll,
            bounds,
            extents,
        )
    })
}

fn vector_rect_visible(
    screen_rect: [f32; 4],
    scroll: [f32; 2],
    bounds: [i32; 4],
    extents: DecorationExtents,
) -> bool {
    let [x, y, width, height] = screen_rect;
    let x = x + scroll[0];
    let y = y + scroll[1];
    // The extra pixel is the long-standing conservative slack on the fill
    // rect itself; decoration reach is added per side on top of it.
    const SLACK: f32 = 1.0;
    x + width + extents.right + SLACK >= bounds[0] as f32
        && x - extents.left - SLACK <= bounds[2] as f32
        && y + height + extents.bottom + SLACK >= bounds[1] as f32
        && y - extents.top - SLACK <= bounds[3] as f32
}

pub(crate) fn color_to_f32(color: Color) -> [f32; 4] {
    color.0.map(|channel| f32::from(channel) / 255.0)
}

fn next_copy_buffer_size(size: u64) -> u64 {
    let align_mask = COPY_BUFFER_ALIGNMENT - 1;
    ((size.next_power_of_two() + align_mask) & !align_mask).max(COPY_BUFFER_ALIGNMENT)
}

fn zero_depth(_: usize) -> f32 {
    0.0
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The aggregation bug this type exists to prevent: one glyph drawn at
    /// two sizes in one frame, same border width. The required grid radius
    /// in font units is radius_px * units_per_em / ppem, so the SMALLER
    /// ppem sets the larger requirement. Maximizing ppem and pixel radius
    /// separately and pairing them picks the largest ppem, which yields the
    /// smallest unit radius and under-provisions the small-size use.
    #[test]
    fn border_capacity_takes_unit_radius_from_the_smallest_ppem() {
        let mut capacity = BorderCapacity::default();
        capacity.extend(48.0, 4.5, 1000.0);
        capacity.extend(12.0, 4.5, 1000.0);

        assert_eq!(capacity.ppem, 48.0, "boundary accuracy follows max ppem");
        assert_eq!(
            capacity.radius_units, 375.0,
            "4.5px at 12ppem needs 375 units, not the 93.75 the 48ppem use needs"
        );
    }

    #[test]
    fn border_capacity_takes_the_widest_decoration_at_each_size() {
        let mut capacity = BorderCapacity::default();
        capacity.extend(24.0, 1.0, 2048.0);
        capacity.extend(24.0, 6.0, 2048.0);
        assert_eq!(capacity.radius_units, 512.0);
    }

    #[test]
    fn order_changed_direct_hit_stream_requires_upload() {
        let instance = |x| GlyphInstance {
            screen_rect: [x, 0.0, 1.0, 1.0],
            color: [1.0; 4],
            glyph_offset: 1,
            cmd_texels: 0,
            clip: crate::UNBOUNDED_CLIP,
            depth: 0.0,
            ppem: 12.0,
        };
        let previous = [instance(1.0), instance(2.0)];
        let reordered = [instance(2.0), instance(1.0)];
        let normal_may_skip = instance_stream_unchanged(&reordered, &previous);
        let border_may_skip = instance_stream_unchanged(&reordered, &previous);
        assert!(!normal_may_skip);
        assert!(!border_may_skip);
    }

    fn no_extents() -> DecorationExtents {
        DecorationExtents::default()
    }

    #[test]
    fn vector_culling_uses_scroll_and_one_pixel_margin() {
        let rect = [10.0, 10.0, 5.0, 5.0];
        let e = no_extents();
        assert!(vector_rect_visible(rect, [-16.0, 0.0], [0, 0, 10, 20], e));
        assert!(!vector_rect_visible(rect, [-16.1, 0.0], [0, 0, 10, 20], e));
        let right = DecorationExtents {
            right: 2.0,
            ..DecorationExtents::default()
        };
        assert!(vector_rect_visible(
            rect,
            [-18.0, 0.0],
            [0, 0, 10, 20],
            right
        ));
    }

    /// The rect is off the LEFT of the bounds, so only rightward reach can
    /// bring it back. Equal-magnitude leftward reach must not.
    #[test]
    fn vector_culling_extents_are_directional() {
        let rect = [10.0, 10.0, 5.0, 5.0];
        let bounds = [0, 0, 10, 20];
        let scroll = [-18.0, 0.0];
        let right = DecorationExtents {
            right: 2.0,
            ..DecorationExtents::default()
        };
        let left = DecorationExtents {
            left: 2.0,
            ..DecorationExtents::default()
        };
        assert!(vector_rect_visible(rect, scroll, bounds, right));
        assert!(!vector_rect_visible(rect, scroll, bounds, left));
    }

    #[test]
    fn mixed_runs_preserve_glyph_order_and_packed_ring_offsets() {
        use DrawStream::{Border, Normal, Raster};
        let mut draws = Vec::new();
        let covered = [true, true, false, true, false, false];
        let bitmap = RasterRun {
            area: 0,
            before: 6,
            range: 2..4,
        };
        push_area_fills(&mut draws, 5..11, 3, Some((7, &covered)), &[bitmap]);
        let shape: Vec<_> = draws
            .iter()
            .map(|d| (d.stream, d.range.clone(), d.uniform_offset))
            .collect();
        assert_eq!(
            shape,
            [
                (Border, 3..4, 7),
                (Raster, 2..4, 0),
                (Border, 4..5, 7),
                (Normal, 7..8, 0),
                (Border, 5..6, 7),
                (Normal, 9..11, 0),
            ]
        );
    }

    /// One composite quad carries one depth, so a mask spanning depths must
    /// be split rather than picking one and occluding the rest wrongly.
    #[test]
    fn masks_are_partitioned_by_depth() {
        let at = |depth: f32, x: f32| GlyphInstance {
            screen_rect: [x, 0.0, 4.0, 4.0],
            color: [1.0; 4],
            glyph_offset: 0,
            cmd_texels: 0,
            clip: crate::UNBOUNDED_CLIP,
            depth,
            ppem: 16.0,
        };
        let instances = [at(0.25, 0.0), at(0.75, 10.0), at(0.25, 20.0)];
        assert_eq!(
            distinct_depths(&instances),
            vec![0.75, 0.25],
            "farthest first, so the order does not depend on glyph order"
        );

        // Each partition's bounds cover only its own glyphs, grown by the
        // half pixel the mask is actually rasterised over.
        let aa = DECORATION_AA;
        let near = instance_bounds_at_depth(&instances, [0.0, 0.0], 0.25, 0).expect("has glyphs");
        assert_eq!(near, [-aa, -aa, 24.0 + aa, 4.0 + aa]);
        let far = instance_bounds_at_depth(&instances, [0.0, 0.0], 0.75, 0).expect("has glyphs");
        assert_eq!(far, [10.0 - aa, -aa, 14.0 + aa, 4.0 + aa]);

        let small = GlyphInstance {
            ppem: 8.0,
            ..instances[0]
        };
        let filtered = instance_bounds_at_depth(&[small], [0.0, 0.0], 0.25, crate::SMALL_SIZE_AA)
            .expect("filtered mask bounds");
        let pad = aa + 1.0 / 3.0;
        assert_eq!(filtered, [-pad, -pad, 4.0 + pad, 4.0 + pad]);
    }

    #[test]
    fn a_depth_with_no_glyphs_has_no_bounds() {
        let instance = GlyphInstance {
            screen_rect: [0.0, 0.0, 4.0, 4.0],
            color: [1.0; 4],
            glyph_offset: 0,
            cmd_texels: 0,
            clip: crate::UNBOUNDED_CLIP,
            depth: 0.5,
            ppem: 16.0,
        };
        assert!(instance_bounds_at_depth(&[instance], [0.0, 0.0], 0.9, 0).is_none());
    }

    #[test]
    fn compatible_fills_batch_across_area_boundaries() {
        let mut draws = Vec::new();
        push_area_fills(&mut draws, 0..0, 0, Some((0, &[])), &[]);
        assert!(draws.is_empty());
        push_area_fills(&mut draws, 0..3, 0, None, &[]);
        push_area_fills(&mut draws, 3..5, 0, Some((0, &[false, false])), &[]);
        assert_eq!(draws.len(), 1);
        assert_eq!(draws[0].range, 0..5);
        push_area_fills(&mut draws, 5..8, 0, Some((1, &[true; 3])), &[]);
        assert_eq!(draws.len(), 2);
        assert_eq!(draws[1].range, 0..3);
    }
}
