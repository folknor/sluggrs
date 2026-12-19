use std::sync::Arc;

use rustc_hash::FxHashMap;
use skrifa::MetadataProvider;
use sluggrs::{
    Atlas, BlobCacheStats, ColorEntry, FontKey, OutlineKey, Resolved, SupplementKind, VariationKey,
};
use wgpu::{
    BindGroup, Buffer, CommandEncoder, DepthStencilState, Device, MultisampleState, Queue,
    RenderPass, RenderPipeline, TextureFormat,
};

use crate::glyph_cache::{
    COLOR_V1_VECTOR_GLYPH, COLOR_VECTOR_GLYPH, ColorGlyphEntry, ColorV1GlyphEntry, GlyphEntry,
    GlyphKey, NON_VECTOR_GLYPH,
};
use crate::gpu_cache::Cache;
use crate::raster_text::{NonVectorGlyph, RasterState, RasterVertex};
use crate::text_renderer::{BorderCapacity as BorderRequirement, TextRenderer};
use crate::types::ColorMode;
use crate::viewport::Viewport;

const INITIAL_BUFFER_CAPACITY: u32 = 131_072;
const BORDER: SupplementKind = SupplementKind(0);

#[derive(Clone, Copy)]
struct BorderCapacity {
    ppem: f32,
    radius_units: f32,
}

impl BorderCapacity {
    fn covers(self, ppem: f32, radius_units: f32) -> bool {
        self.ppem >= ppem && self.radius_units >= radius_units
    }
}

struct CosmicFont(Arc<cosmic_text::Font>);

impl AsRef<[u8]> for CosmicFont {
    fn as_ref(&self) -> &[u8] {
        self.0.data()
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FrameState {
    Closed,
    Legacy,
    Collecting,
    Sealed,
}

pub struct TextAtlas {
    cache: Cache,
    device: Device,
    glyph_buffer: Buffer,
    bind_group: BindGroup,
    format: TextureFormat,
    color_mode: ColorMode,
    core: Atlas<BorderCapacity>,
    frame_state: FrameState,
    frame: u64,
    participants: usize,
    initial_buffer_capacity: u32,
    max_buffer_capacity: u32,
    buffer_capacity: u32,
    allocation_revision: u64,
    uploaded_bytes: u64,
    fonts: FxHashMap<(cosmic_text::fontdb::ID, u16), (FontKey, VariationKey)>,
    keys: FxHashMap<GlyphKey, Option<OutlineKey>>,
    raster: Option<RasterState>,
    swash_cache: cosmic_text::SwashCache,
}

impl TextAtlas {
    pub fn new(device: &Device, queue: &Queue, cache: &Cache, format: TextureFormat) -> Self {
        Self::with_color_mode(device, queue, cache, format, ColorMode::Accurate)
    }

    pub fn with_color_mode(
        device: &Device,
        _queue: &Queue,
        cache: &Cache,
        format: TextureFormat,
        color_mode: ColorMode,
    ) -> Self {
        Self::with_initial_buffer_capacity(
            device,
            cache,
            format,
            color_mode,
            INITIAL_BUFFER_CAPACITY,
        )
    }

    /// Construct an atlas with a caller-selected initial storage capacity.
    ///
    /// This exists for lifecycle tests that need to exercise growth without
    /// allocating a production-sized atlas.
    #[doc(hidden)]
    pub fn with_initial_buffer_capacity(
        device: &Device,
        cache: &Cache,
        format: TextureFormat,
        color_mode: ColorMode,
        initial_buffer_capacity: u32,
    ) -> Self {
        let max_buffer_capacity = max_buffer_capacity(device);
        // Zero would create a storage binding that fails wgpu validation and
        // a zero trim threshold; clamp to at least one texel.
        let initial_buffer_capacity = initial_buffer_capacity.clamp(1, max_buffer_capacity);
        let glyph_buffer = create_glyph_buffer(device, initial_buffer_capacity);
        let bind_group = cache.create_atlas_bind_group(device, &glyph_buffer);

        let core = Atlas::with_initial_capacity(
            u64::from(max_buffer_capacity) * BYTES_PER_TEXEL,
            u64::from(initial_buffer_capacity) * BYTES_PER_TEXEL,
        );
        Self {
            cache: cache.clone(),
            device: device.clone(),
            glyph_buffer,
            bind_group,
            format,
            color_mode,
            core,
            frame_state: FrameState::Closed,
            frame: 0,
            participants: 0,
            initial_buffer_capacity,
            max_buffer_capacity,
            buffer_capacity: initial_buffer_capacity,
            allocation_revision: 0,
            uploaded_bytes: 0,
            fonts: FxHashMap::default(),
            keys: FxHashMap::default(),
            raster: None,
            swash_cache: cosmic_text::SwashCache::new(),
        }
    }

    pub(crate) fn color_mode(&self) -> ColorMode {
        self.color_mode
    }

    pub(crate) fn paint(&self, mut color: [f32; 4]) -> [f32; 4] {
        if self.color_mode == ColorMode::Web {
            for channel in &mut color[..3] {
                *channel = if *channel <= 0.04045 {
                    *channel / 12.92
                } else {
                    ((*channel + 0.055) / 1.055).powf(2.4)
                };
            }
        }
        color
    }

    pub fn glyph_count(&self) -> usize {
        self.core.glyph_count()
    }
    pub fn generation(&self) -> u64 {
        self.core.layout_revision()
    }
    pub(crate) fn id(&self) -> u64 {
        self.core.id()
    }

    pub(crate) fn glyph_mark_used(&mut self, key: &GlyphKey) -> Option<GlyphEntry> {
        match self.keys.get(key)? {
            Some(key) => self.core.mark_used(key).map(adapter_entry),
            None => Some(NON_VECTOR_GLYPH),
        }
    }

    pub(crate) fn glyph(&self, key: &GlyphKey) -> Option<GlyphEntry> {
        match self.keys.get(key)? {
            Some(key) => self.core.get(key).map(adapter_entry),
            None => Some(NON_VECTOR_GLYPH),
        }
    }

    fn register_outline_key(
        &mut self,
        font_system: &mut cosmic_text::FontSystem,
        key: GlyphKey,
    ) -> Option<OutlineKey> {
        let font_ref = (key.font_id, key.font_weight);
        let (font, variations) = if let Some(registered) = self.fonts.get(&font_ref) {
            registered.clone()
        } else {
            let index = font_system
                .db()
                .face(key.font_id)
                .map_or(0, |face| face.index);
            let font = font_system.get_font(key.font_id, cosmic_text::Weight(key.font_weight))?;
            let axis = skrifa::Tag::new(b"wght");
            let face = skrifa::FontRef::from_index(font.data(), index).ok()?;
            let variations = if face.axes().get_by_tag(axis).is_some() {
                VariationKey::new(&[(axis, f32::from(key.font_weight))]).ok()?
            } else {
                VariationKey::default()
            };
            let id = FontKey(self.fonts.len() as u64);
            self.core
                .register_font(id, Arc::new(CosmicFont(font)), index)
                .ok()?;
            self.fonts.insert(font_ref, (id, variations.clone()));
            (id, variations)
        };
        OutlineKey::new(
            font,
            u32::from(key.glyph_id),
            variations,
            key.cache_key_flags
                .contains(cosmic_text::CacheKeyFlags::FAKE_ITALIC),
        )
    }

    pub(crate) fn resolve_glyph(
        &mut self,
        font_system: &mut cosmic_text::FontSystem,
        key: GlyphKey,
    ) -> bool {
        let outline = if let Some(outline) = self.keys.get(&key) {
            outline.clone()
        } else {
            let outline = self.register_outline_key(font_system, key);
            self.keys.insert(key, outline.clone());
            outline
        };
        outline.is_some_and(|outline| matches!(self.core.resolve(&outline), Resolved::Overflow))
    }

    pub(crate) fn retry_overflow(&mut self, key: &GlyphKey) -> bool {
        self.keys
            .get(key)
            .and_then(Option::as_ref)
            .is_some_and(|outline| matches!(self.core.resolve(outline), Resolved::Overflow))
    }

    pub(crate) fn plan_borders(&mut self, requirements: FxHashMap<GlyphKey, BorderRequirement>) {
        for (key, capacity) in requirements {
            self.resolve_border_glyph(key, capacity.ppem, capacity.radius_units);
        }
    }

    fn resolve_border_glyph(&mut self, key: GlyphKey, mut ppem: f32, mut radius_units: f32) {
        let Some(Some(key)) = self.keys.get(&key) else {
            return;
        };
        let Some(owner) = self.core.mono_owner(key) else {
            return;
        };
        if let Some(old) = self.core.supplement(&owner, BORDER) {
            if old.capacity.covers(ppem, radius_units) {
                return;
            }
            // The builder rounds twice the requested ppem up to a power of two.
            ppem = ppem.max(old.capacity.ppem / 2.0);
            if old.capacity.radius_units.is_finite() {
                radius_units = radius_units.max(old.capacity.radius_units);
            }
        }
        let Some(Resolved::Mono(entry)) = self.core.get(key) else {
            return;
        };
        let Some(outline) = self.core.outline(key) else {
            return;
        };
        let Ok(prepared) = crate::border::prepare_border(
            &outline,
            entry.glyph_offset,
            entry.units_per_em,
            ppem,
            radius_units,
        ) else {
            return;
        };
        let capacity = BorderCapacity {
            ppem: prepared.descriptor.ppem_ceiling,
            radius_units: prepared.descriptor.grid_radius_units,
        };
        let _ = self
            .core
            .attach_supplement(&owner, BORDER, &prepared.data, &[0], capacity);
    }

    pub(crate) fn border_descriptor(
        &mut self,
        key: &GlyphKey,
        ppem: f32,
        radius_px: f32,
        units_per_em: f32,
    ) -> Option<u32> {
        let owner = self.core.mono_owner(self.keys.get(key)?.as_ref()?)?;
        let descriptor = self.core.supplement(&owner, BORDER)?;
        if descriptor
            .capacity
            .covers(ppem, radius_px * units_per_em / ppem)
        {
            return self
                .core
                .use_supplement(&owner, BORDER)
                .map(|used| used.offset);
        }
        None
    }

    pub(crate) fn color_glyph(&self, key: &GlyphKey) -> Option<&ColorGlyphEntry> {
        match self.core.get(self.keys.get(key)?.as_ref()?)? {
            Resolved::Color(ColorEntry::Layers(entry)) => Some(entry),
            _ => None,
        }
    }

    pub(crate) fn color_v1_glyph(&self, key: &GlyphKey) -> Option<&ColorV1GlyphEntry> {
        match self.core.get(self.keys.get(key)?.as_ref()?)? {
            Resolved::Color(ColorEntry::Commands(entry)) => Some(entry),
            _ => None,
        }
    }

    pub(crate) fn bind_group(&self) -> &BindGroup {
        &self.bind_group
    }
    pub(crate) fn cache(&self) -> &Cache {
        &self.cache
    }
    pub(crate) fn format(&self) -> TextureFormat {
        self.format
    }
    pub fn buffer_elements_used(&self) -> u32 {
        self.core.used_texels()
    }
    #[doc(hidden)]
    pub fn blob_cache_stats(&self) -> BlobCacheStats {
        self.core.blob_cache_stats()
    }

    /// Start collecting all streams that will draw from this atlas.
    /// After finishing and drawing, call `trim` before starting another frame.
    pub fn begin_frame(&mut self) {
        assert!(
            self.frame_state == FrameState::Closed,
            "trim the previous atlas frame first"
        );
        self.core.begin_frame();
        self.frame = self.frame.checked_add(1).expect("atlas frame");
        self.frame_state = FrameState::Collecting;
    }

    pub(crate) fn begin_legacy(&mut self) {
        if self.frame_state == FrameState::Closed {
            self.core.begin_frame();
            self.frame_state = FrameState::Legacy;
        }
        assert!(
            self.frame_state == FrameState::Legacy,
            "legacy prepare cannot join an explicit atlas frame"
        );
    }

    pub(crate) fn collecting_frame(&self) -> u64 {
        assert!(
            self.frame_state == FrameState::Collecting,
            "begin the atlas frame first"
        );
        self.frame
    }

    pub(crate) fn add_participant(&mut self) {
        self.participants += 1;
    }

    pub(crate) fn remove_participant(&mut self) {
        self.participants -= 1;
    }

    /// Plan decorations across all recorded and replayed streams, upload the
    /// sealed atlas, and encode their blur passes. Submit the encoder before
    /// drawing. Supply each participating renderer exactly once.
    pub fn finish_frame<'r>(
        &mut self,
        device: &Device,
        queue: &Queue,
        encoder: &mut CommandEncoder,
        renderers: impl IntoIterator<Item = &'r mut TextRenderer>,
    ) {
        let frame = self.collecting_frame();
        let mut renderers: Vec<_> = renderers.into_iter().collect();
        assert_eq!(
            renderers.len(),
            self.participants,
            "include every recorded atlas renderer"
        );
        assert!(
            renderers
                .iter()
                .all(|renderer| renderer.is_recorded(self, frame)),
            "every atlas renderer must record or replay before finish"
        );
        let mut requirements = FxHashMap::default();
        for renderer in &renderers {
            renderer.border_requirements(self, &mut requirements);
        }
        self.plan_borders(requirements);
        for renderer in &mut renderers {
            renderer.emit(device, queue, self);
        }
        self.flush_uploads(queue, true);
        self.frame_state = FrameState::Sealed;
        self.participants = 0;
        for renderer in renderers {
            renderer.finish(device, queue, encoder, self);
        }
    }

    /// Reclaim space if needed after drawing. Legacy callers also close
    /// their shared usage epoch here.
    pub fn trim(&mut self) {
        match self.frame_state {
            FrameState::Closed => return,
            FrameState::Collecting => panic!("finish the atlas frame before trimming"),
            FrameState::Legacy => {
                self.core.seal();
            }
            FrameState::Sealed => {}
        }
        if self.core.compact_if_needed() {
            self.keys
                .retain(|_, key| key.as_ref().is_some_and(|key| self.core.get(key).is_some()));
        }
        self.frame_state = FrameState::Closed;
        if let Some(raster) = &mut self.raster {
            raster.trim();
        }
    }

    pub(crate) fn flush_uploads(&mut self, queue: &Queue, seal: bool) {
        let frame = if seal {
            self.core.seal()
        } else {
            self.core.checkpoint()
        };
        let required = (frame.used_bytes / BYTES_PER_TEXEL) as u32;
        if frame.layout_revision != self.allocation_revision || required > self.buffer_capacity {
            let base = if frame.layout_revision == self.allocation_revision {
                self.buffer_capacity
            } else {
                self.initial_buffer_capacity
            };
            let capacity = planned_buffer_capacity(base, required, self.max_buffer_capacity)
                .expect("validated atlas capacity");
            self.glyph_buffer = create_glyph_buffer(&self.device, capacity);
            self.bind_group = self
                .cache
                .create_atlas_bind_group(&self.device, &self.glyph_buffer);
            self.buffer_capacity = capacity;
            self.allocation_revision = frame.layout_revision;
            self.uploaded_bytes = 0;
        }
        if self.uploaded_bytes < frame.used_bytes {
            queue.write_buffer(
                &self.glyph_buffer,
                self.uploaded_bytes,
                &frame.image[self.uploaded_bytes as usize..],
            );
            self.uploaded_bytes = frame.used_bytes;
        }
    }

    pub(crate) fn covers(&self, revision: u64, uploaded_bytes: u64) -> bool {
        self.generation() == revision
            && self.allocation_revision == revision
            && self.uploaded_bytes >= uploaded_bytes
    }

    pub(crate) fn uploaded_bytes(&self) -> u64 {
        self.uploaded_bytes
    }

    /// Lazily initialize raster pipeline. Called from TextRenderer::new().
    pub(crate) fn init_raster(
        &mut self,
        device: &Device,
        depth_stencil: Option<DepthStencilState>,
        multisample: MultisampleState,
    ) {
        if self.raster.is_none() {
            self.raster = Some(RasterState::new(
                device,
                self.format,
                self.cache.uniforms_layout(),
                depth_stencil,
                multisample,
            ));
        }
    }

    /// Rasterize non-vector glyphs and return per-instance vertex data.
    pub(crate) fn rasterize_glyphs(
        &mut self,
        queue: &Queue,
        font_system: &mut cosmic_text::FontSystem,
        glyphs: &[NonVectorGlyph],
        scroll: [f32; 2],
    ) -> Vec<RasterVertex> {
        if glyphs.is_empty() {
            return Vec::new();
        }
        let raster = match &mut self.raster {
            Some(r) => r,
            None => return Vec::new(),
        };
        raster.rasterize_glyphs(queue, font_system, &mut self.swash_cache, glyphs, scroll)
    }

    pub(crate) fn raster_bind_group(&self) -> Option<&BindGroup> {
        self.raster.as_ref().map(RasterState::bind_group)
    }

    /// Set the raster pipeline and atlas bind group, then draw from the
    /// caller's vertex buffer.
    pub(crate) fn render_raster_pass(
        &self,
        viewport: &Viewport,
        binding: &BindGroup,
        pass: &mut RenderPass<'_>,
        vertex_buffer: &Buffer,
        count: u32,
    ) {
        if let Some(raster) = &self.raster {
            raster.render_pass(
                viewport.bind_group_for(self.color_mode),
                binding,
                pass,
                vertex_buffer,
                count,
            );
        }
    }

    pub(crate) fn get_or_create_pipeline(
        &self,
        device: &Device,
        multisample: MultisampleState,
        depth_stencil: Option<DepthStencilState>,
    ) -> RenderPipeline {
        self.cache
            .get_or_create_pipeline(device, self.format, multisample, depth_stencil)
    }

    pub(crate) fn get_or_create_border_pipeline(
        &self,
        device: &Device,
        multisample: MultisampleState,
        depth_stencil: Option<DepthStencilState>,
        fill_owning: bool,
    ) -> crate::gpu_cache::BorderPipelineState {
        self.cache.get_or_create_border_pipeline(
            device,
            self.format,
            multisample,
            depth_stencil,
            fill_owning,
        )
    }
}

fn adapter_entry(entry: &Resolved) -> GlyphEntry {
    match entry {
        Resolved::Mono(entry) => *entry,
        Resolved::Color(ColorEntry::Layers(_)) => COLOR_VECTOR_GLYPH,
        Resolved::Color(ColorEntry::Commands(_)) => COLOR_V1_VECTOR_GLYPH,
        Resolved::NotVector | Resolved::Overflow => NON_VECTOR_GLYPH,
    }
}

/// Bytes per texel in the packed layout: 2 i32 values = 8 bytes.
const BYTES_PER_TEXEL: u64 = 8;

fn max_buffer_capacity(device: &Device) -> u32 {
    let limits = device.limits();
    // A storage binding is constrained by both the binding-size limit and
    // the overall buffer-size limit; honor whichever is smaller.
    let max_bytes = limits
        .max_storage_buffer_binding_size
        .min(limits.max_buffer_size);
    let max_texels = max_bytes / BYTES_PER_TEXEL;
    max_texels.min(u64::from(u32::MAX)) as u32
}

/// Choose a single allocation that can hold `required_capacity` texels.
///
/// Kept independent of wgpu so the overflow and device-limit behavior can be
/// tested without a device.
fn planned_buffer_capacity(
    current_capacity: u32,
    required_capacity: u32,
    max_capacity: u32,
) -> Result<u32, crate::types::PrepareError> {
    if required_capacity > max_capacity {
        return Err(crate::types::PrepareError::AtlasFull);
    }

    let rounded = required_capacity
        .checked_next_power_of_two()
        .unwrap_or(max_capacity)
        .min(max_capacity);
    Ok(current_capacity.max(rounded).min(max_capacity))
}

fn create_glyph_buffer(device: &Device, capacity_texels: u32) -> wgpu::Buffer {
    device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("sluggrs glyph buffer"),
        size: capacity_texels as u64 * BYTES_PER_TEXEL,
        usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    })
}

#[cfg(test)]
mod tests {
    use super::planned_buffer_capacity;
    use crate::types::PrepareError;

    #[test]
    fn capacity_plan_rounds_up_once() {
        assert_eq!(planned_buffer_capacity(128, 129, 4096), Ok(256));
        assert_eq!(planned_buffer_capacity(128, 1025, 4096), Ok(2048));
    }

    #[test]
    fn capacity_plan_clamps_to_device_limit() {
        assert_eq!(planned_buffer_capacity(128, 3000, 3072), Ok(3072));
    }

    #[test]
    fn capacity_plan_rejects_limit_misses() {
        assert_eq!(
            planned_buffer_capacity(128, u32::MAX, u32::MAX - 1),
            Err(PrepareError::AtlasFull)
        );
        assert_eq!(
            planned_buffer_capacity(128, u32::MAX, u32::MAX),
            Ok(u32::MAX)
        );
    }
}
