//! Cosmic-text compatibility facade for the Slug renderer.

use std::{
    ops::{Deref, DerefMut},
    sync::Arc,
};

use cosmic_text::{CacheKeyFlags, LayoutGlyph, SwashContent, fontdb};
use rustc_hash::FxHashMap;
use skrifa::{MetadataProvider, Tag};
use sluggrs::VariationKey;
use sluggrs::renderer;
use swash::scale::Source;
use wgpu::{CommandEncoder, DepthStencilState, Device, MultisampleState, Queue, TextureFormat};

pub mod glyph_cache;

pub use cosmic_text::{self, Buffer, CacheKey, Color, FontSystem, SwashCache};
pub use glyph_cache::GlyphKey;
pub use renderer::{
    Cache, ColorMode, DecorationError, DecorationMode, PrepareError, RenderError, Resolution,
    SourceIdentity, TextBounds, Viewport, border,
};
pub use sluggrs::{
    BlobCacheStats, GlyphInstance, SIMPLE_SHADER_WGSL, band, outline, prep, prepare,
};

pub mod text_renderer {
    pub use crate::TextRenderer;
    pub use sluggrs::renderer::text_renderer::PrepareStats;
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TextDecoration {
    pub color: Color,
    pub spread: f32,
    pub offset: [f32; 2],
    pub blur: f32,
    pub mode: DecorationMode,
}

impl TextDecoration {
    pub fn outline(color: Color, width: f32) -> Self {
        Self::new(color, width, [0.0; 2], 0.0, DecorationMode::Solid)
    }

    pub fn shadow(color: Color, dx: f32, dy: f32) -> Self {
        Self::new(color, 0.0, [dx, dy], 0.0, DecorationMode::Solid)
    }

    pub fn blurred_shadow(color: Color, dx: f32, dy: f32, sigma: f32) -> Self {
        Self::new(color, 0.0, [dx, dy], sigma, DecorationMode::Solid)
    }

    pub fn ring(color: Color, width: f32) -> Self {
        Self::new(color, width, [0.0; 2], 0.0, DecorationMode::Ring)
    }

    fn new(color: Color, spread: f32, offset: [f32; 2], blur: f32, mode: DecorationMode) -> Self {
        Self {
            color,
            spread,
            offset,
            blur,
            mode,
        }
    }

    fn neutral(self) -> renderer::TextDecoration {
        renderer::TextDecoration {
            color: neutral_color(self.color),
            spread: self.spread,
            offset: self.offset,
            blur: self.blur,
            mode: self.mode,
        }
    }
}

pub fn validate_decorations(decorations: &[TextDecoration]) -> Result<(), DecorationError> {
    renderer::validate_decorations(
        &decorations
            .iter()
            .copied()
            .map(TextDecoration::neutral)
            .collect::<Vec<_>>(),
    )
}

fn neutral_color(color: Color) -> renderer::Color {
    renderer::Color::rgba(color.r(), color.g(), color.b(), color.a())
}

#[derive(Clone, Copy)]
pub struct TextArea<'a> {
    pub buffer: &'a Buffer,
    pub left: f32,
    pub top: f32,
    pub scale: f32,
    pub bounds: TextBounds,
    pub default_color: Color,
    pub decorations: &'a [TextDecoration],
}

#[derive(Default)]
struct Faces {
    ids: FxHashMap<fontdb::ID, u64>,
    faces: Vec<fontdb::ID>,
    weight_axes: FxHashMap<fontdb::ID, bool>,
}

pub struct TextAtlas {
    renderer: renderer::TextAtlas<CacheKey>,
    faces: Faces,
}

impl TextAtlas {
    pub fn new(device: &Device, queue: &Queue, cache: &Cache, format: TextureFormat) -> Self {
        Self::from_renderer(renderer::TextAtlas::new(device, queue, cache, format))
    }

    pub fn with_color_mode(
        device: &Device,
        queue: &Queue,
        cache: &Cache,
        format: TextureFormat,
        mode: ColorMode,
    ) -> Self {
        Self::from_renderer(renderer::TextAtlas::with_color_mode(
            device, queue, cache, format, mode,
        ))
    }

    pub fn with_initial_buffer_capacity(
        device: &Device,
        cache: &Cache,
        format: TextureFormat,
        mode: ColorMode,
        capacity: u32,
    ) -> Self {
        Self::from_renderer(renderer::TextAtlas::with_initial_buffer_capacity(
            device, cache, format, mode, capacity,
        ))
    }

    fn from_renderer(mut renderer: renderer::TextAtlas<CacheKey>) -> Self {
        renderer.set_raster_stamp(Some(renderer::RasterStamp {
            namespace: 0,
            generation: 0,
        }));
        Self {
            renderer,
            faces: Faces::default(),
        }
    }

    /// Submit these commands in atlas order before dependent draws, even
    /// when skipping this draw. Later frames may reuse copied bitmap pixels.
    pub fn finish_frame<'a>(
        &mut self,
        device: &Device,
        queue: &Queue,
        encoder: &mut CommandEncoder,
        renderers: impl IntoIterator<Item = &'a mut TextRenderer>,
    ) {
        self.renderer.finish_frame(
            device,
            queue,
            encoder,
            renderers.into_iter().map(|renderer| &mut renderer.renderer),
        );
    }
}

impl Deref for TextAtlas {
    type Target = renderer::TextAtlas<CacheKey>;

    fn deref(&self) -> &Self::Target {
        &self.renderer
    }
}

impl DerefMut for TextAtlas {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.renderer
    }
}

pub struct TextRenderer {
    renderer: renderer::TextRenderer<LayoutGlyph, CacheKey>,
    swash: SwashCache,
}

impl Deref for TextRenderer {
    type Target = renderer::TextRenderer<LayoutGlyph, CacheKey>;

    fn deref(&self) -> &Self::Target {
        &self.renderer
    }
}

impl DerefMut for TextRenderer {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.renderer
    }
}

impl TextRenderer {
    pub fn new(
        atlas: &mut TextAtlas,
        device: &Device,
        multisample: MultisampleState,
        depth: Option<DepthStencilState>,
    ) -> Self {
        Self {
            renderer: renderer::TextRenderer::new(&mut atlas.renderer, device, multisample, depth),
            swash: SwashCache::new(),
        }
    }

    /// Submit these commands in atlas order before dependent draws, even
    /// when skipping this draw. Later frames may reuse copied bitmap pixels.
    #[allow(clippy::too_many_arguments)]
    pub fn prepare<'a>(
        &mut self,
        device: &Device,
        queue: &Queue,
        encoder: &mut CommandEncoder,
        fonts: &mut FontSystem,
        atlas: &mut TextAtlas,
        viewport: &Viewport,
        areas: impl IntoIterator<Item = TextArea<'a>>,
        swash: &mut SwashCache,
    ) -> Result<(), PrepareError> {
        self.prepare_with_depth(
            device,
            queue,
            encoder,
            fonts,
            atlas,
            viewport,
            areas,
            swash,
            |_| 0.0,
        )
    }

    /// Submit these commands in atlas order before dependent draws, even
    /// when skipping this draw. Later frames may reuse copied bitmap pixels.
    #[allow(clippy::too_many_arguments)]
    pub fn prepare_with_depth<'a>(
        &mut self,
        device: &Device,
        queue: &Queue,
        encoder: &mut CommandEncoder,
        fonts: &mut FontSystem,
        atlas: &mut TextAtlas,
        viewport: &Viewport,
        areas: impl IntoIterator<Item = TextArea<'a>>,
        swash: &mut SwashCache,
        depth: impl FnMut(usize) -> f32,
    ) -> Result<(), PrepareError> {
        self.prepare_with_identities(
            device,
            queue,
            encoder,
            fonts,
            atlas,
            viewport,
            areas.into_iter().map(|area| (area, None)),
            swash,
            depth,
        )
    }

    /// Submit these commands in atlas order before dependent draws, even
    /// when skipping this draw. Later frames may reuse copied bitmap pixels.
    #[allow(clippy::too_many_arguments)]
    pub fn prepare_with_identities<'a>(
        &mut self,
        device: &Device,
        queue: &Queue,
        encoder: &mut CommandEncoder,
        fonts: &mut FontSystem,
        atlas: &mut TextAtlas,
        viewport: &Viewport,
        areas: impl IntoIterator<Item = (TextArea<'a>, Option<SourceIdentity>)>,
        swash: &mut SwashCache,
        depth: impl FnMut(usize) -> f32,
    ) -> Result<(), PrepareError> {
        let areas = convert_areas(areas);
        let mut host = CosmicHost {
            fonts,
            swash,
            faces: &mut atlas.faces,
        };
        self.renderer.prepare_with_depth(
            device,
            queue,
            encoder,
            &mut host,
            &mut atlas.renderer,
            viewport,
            areas.iter().map(neutral_area),
            depth,
        )
    }

    pub fn record_with_depth<'a>(
        &mut self,
        queue: &Queue,
        fonts: &mut FontSystem,
        atlas: &mut TextAtlas,
        viewport: &Viewport,
        areas: impl IntoIterator<Item = TextArea<'a>>,
        depth: impl FnMut(usize) -> f32,
    ) -> Result<(), PrepareError> {
        self.record_with_identities(
            queue,
            fonts,
            atlas,
            viewport,
            areas.into_iter().map(|area| (area, None)),
            depth,
        )
    }

    pub fn record_with_identities<'a>(
        &mut self,
        queue: &Queue,
        fonts: &mut FontSystem,
        atlas: &mut TextAtlas,
        viewport: &Viewport,
        areas: impl IntoIterator<Item = (TextArea<'a>, Option<SourceIdentity>)>,
        depth: impl FnMut(usize) -> f32,
    ) -> Result<(), PrepareError> {
        let areas = convert_areas(areas);
        let mut host = CosmicHost {
            fonts,
            swash: &mut self.swash,
            faces: &mut atlas.faces,
        };
        self.renderer.record_with_depth(
            queue,
            &mut host,
            &mut atlas.renderer,
            viewport,
            areas.iter().map(neutral_area),
            depth,
        )
    }
}

struct ConvertedArea<'a> {
    area: TextArea<'a>,
    identity: Option<SourceIdentity>,
    decorations: Vec<renderer::TextDecoration>,
}

fn convert_areas<'a>(
    areas: impl IntoIterator<Item = (TextArea<'a>, Option<SourceIdentity>)>,
) -> Vec<ConvertedArea<'a>> {
    areas
        .into_iter()
        .map(|(area, identity)| ConvertedArea {
            area,
            identity,
            decorations: area
                .decorations
                .iter()
                .copied()
                .map(TextDecoration::neutral)
                .collect(),
        })
        .collect()
}

fn neutral_area<'a>(converted: &'a ConvertedArea<'_>) -> renderer::TextArea<'a, Buffer> {
    let area = converted.area;
    renderer::TextArea {
        source: area.buffer,
        identity: converted.identity,
        left: area.left,
        top: area.top,
        scale: area.scale,
        bounds: area.bounds,
        default_color: neutral_color(area.default_color),
        decorations: &converted.decorations,
    }
}

struct CosmicHost<'a> {
    fonts: &'a mut FontSystem,
    swash: &'a mut SwashCache,
    faces: &'a mut Faces,
}

fn vector_position(glyph: &LayoutGlyph) -> [f32; 2] {
    // Match LayoutGlyph::physical before scaling and pixel quantization.
    [
        glyph.x + glyph.font_size * glyph.x_offset,
        glyph.y - glyph.font_size * glyph.y_offset,
    ]
}

impl renderer::TextHost for CosmicHost<'_> {
    type Source = Buffer;
    type RasterToken = LayoutGlyph;
    type ImageKey = CacheKey;

    fn visit_runs(&mut self, source: &Buffer, visit: &mut dyn FnMut(renderer::Run<LayoutGlyph>)) {
        for run in source.layout_runs() {
            let glyphs = run
                .glyphs
                .iter()
                .map(|glyph| {
                    let face = *self.faces.ids.entry(glyph.font_id).or_insert_with(|| {
                        let id = self.faces.faces.len() as u64;
                        self.faces.faces.push(glyph.font_id);
                        id
                    });
                    let axis = Tag::new(b"wght");
                    let has_weight =
                        self.faces
                            .weight_axes
                            .get(&glyph.font_id)
                            .copied()
                            .or_else(|| {
                                let has_weight = self.fonts.db().with_face_data(
                                    glyph.font_id,
                                    |bytes, index| {
                                        let face =
                                            skrifa::FontRef::from_index(bytes, index).ok()?;
                                        Some(face.axes().get_by_tag(axis).is_some())
                                    },
                                )??;
                                self.faces.weight_axes.insert(glyph.font_id, has_weight);
                                Some(has_weight)
                            });
                    let variations = has_weight.and_then(|has_weight| {
                        if has_weight {
                            VariationKey::new(&[(axis, f32::from(glyph.font_weight.0))]).ok()
                        } else {
                            Some(VariationKey::default())
                        }
                    });
                    renderer::Glyph {
                        face,
                        id: u32::from(glyph.glyph_id),
                        variations,
                        synthetic_italic: glyph
                            .cache_key_flags
                            .contains(CacheKeyFlags::FAKE_ITALIC),
                        position: vector_position(glyph),
                        size: glyph.font_size,
                        color: glyph.color_opt.map(neutral_color),
                        metadata: glyph.metadata,
                        coverage: None,
                        raster_token: glyph.clone(),
                    }
                })
                .collect();
            visit(renderer::Run {
                top: run.line_top,
                height: run.line_height,
                baseline: run.line_y,
                coverage: None,
                glyphs,
            });
        }
    }

    fn face(&mut self, id: u64) -> Option<renderer::Face> {
        let id = *self.faces.faces.get(id as usize)?;
        let (source, index) = self.fonts.db().face_source(id)?;
        let bytes: renderer::FontBytes = match source {
            fontdb::Source::Binary(bytes) | fontdb::Source::SharedFile(_, bytes) => bytes,
            fontdb::Source::File(path) => Arc::new(std::fs::read(path).ok()?),
        };
        Some(renderer::Face {
            bytes,
            index,
            default_variations: VariationKey::default(),
        })
    }

    fn raster_placement(
        &mut self,
        glyph: &LayoutGlyph,
        origin: [f32; 2],
        scale: f32,
        baseline: f32,
    ) -> Option<renderer::RasterPlacement<CacheKey>> {
        let physical = glyph.physical((origin[0], origin[1]), scale);
        Some(renderer::RasterPlacement {
            key: physical.cache_key,
            origin: [
                physical.x,
                physical.y.saturating_add((baseline * scale).round() as i32),
            ],
        })
    }

    fn raster_image(&mut self, key: &CacheKey) -> renderer::RasterResult {
        let Some(image) = self.swash.get_image_uncached(self.fonts, *key) else {
            // Swash does not distinguish empty ink from a failed request.
            // Retrying preserves recovery, including across replayed uploads.
            return renderer::RasterResult::Unavailable;
        };
        if image.placement.width == 0 || image.placement.height == 0 {
            return renderer::RasterResult::Empty;
        }
        renderer::RasterResult::Image(convert_raster_image(image))
    }
}

fn convert_raster_image(mut image: cosmic_text::SwashImage) -> renderer::RasterImage {
    let color = matches!(image.content, SwashContent::Color);
    // Swash composites COLR layers into premultiplied RGBA. Decoded PNG
    // strikes still have straight RGB and need premultiplication here.
    if color && matches!(image.source, Source::ColorBitmap(_)) {
        for pixel in image.data.as_chunks_mut::<4>().0 {
            let alpha = f32::from(pixel[3]) / 255.0;
            for channel in &mut pixel[..3] {
                *channel = (f32::from(*channel) * alpha) as u8;
            }
        }
    }
    renderer::RasterImage {
        size: [image.placement.width, image.placement.height],
        bearing: [image.placement.left, image.placement.top],
        stride: image.placement.width as usize * if color { 4 } else { 1 },
        color,
        pixels: image.data,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cosmic_text::{Attrs, Family, Metrics, Shaping};
    use renderer::TextHost;

    #[test]
    fn raster_fallback_preserves_premultiplied_colr_edges() {
        let bytes = include_bytes!("../../../examples/fonts/TwemojiCOLRv0.ttf");
        let mut db = fontdb::Database::new();
        db.load_font_data(bytes.to_vec());
        let id = db.faces().next().expect("Twemoji face").id;
        let glyph = outline::char_to_glyph_id(bytes, 0, '\u{1F600}').expect("grinning face");
        let (key, _, _) = CacheKey::new(
            id,
            glyph,
            32.0,
            (0.0, 0.0),
            fontdb::Weight::NORMAL,
            CacheKeyFlags::empty(),
        );
        let mut fonts = FontSystem::new_with_locale_and_db("en-US".into(), db);
        let mut swash = SwashCache::new();
        let raw = swash
            .get_image_uncached(&mut fonts, key)
            .expect("COLR image");
        assert!(matches!(raw.source, Source::ColorOutline(_)));
        let pixels = raw.data.as_chunks::<4>().0;
        let edge = pixels
            .iter()
            .position(|pixel| (1..255).contains(&pixel[3]) && pixel[0] > 0)
            .expect("partially covered color pixel");

        let mut host = CosmicHost {
            fonts: &mut fonts,
            swash: &mut swash,
            faces: &mut Faces::default(),
        };
        let renderer::RasterResult::Image(image) = host.raster_image(&key) else {
            panic!("expected a rasterized color glyph");
        };
        assert!(image.color);
        assert_eq!(image.pixels.as_chunks::<4>().0[edge], pixels[edge]);
    }

    #[test]
    fn raster_fallback_premultiplies_color_bitmaps() {
        let image = cosmic_text::SwashImage {
            source: Source::ColorBitmap(swash::scale::StrikeWith::BestFit),
            content: SwashContent::Color,
            placement: cosmic_text::Placement {
                width: 1,
                height: 1,
                ..Default::default()
            },
            data: vec![255, 128, 64, 128],
        };
        assert_eq!(convert_raster_image(image).pixels, [128, 64, 32, 128]);
    }

    #[test]
    fn shaped_mark_vector_and_raster_positions_agree() {
        let mut db = fontdb::Database::new();
        db.load_font_data(include_bytes!("../../../examples/fonts/InterVariable.ttf").to_vec());
        let mut fonts = FontSystem::new_with_locale_and_db("en-US".into(), db);
        let mut buffer = Buffer::new(&mut fonts, Metrics::new(32.0, 41.0));
        buffer.set_text(
            "x\u{0301}\u{0307}",
            &Attrs::new().family(Family::Name("Inter")),
            Shaping::Advanced,
            None,
        );
        buffer.shape_until_scroll(&mut fonts, false);

        let mut swash = SwashCache::new();
        let mut faces = Faces::default();
        let mut host = CosmicHost {
            fonts: &mut fonts,
            swash: &mut swash,
            faces: &mut faces,
        };
        let mut runs = Vec::new();
        host.visit_runs(&buffer, &mut |run| runs.push(run));
        assert_eq!(runs.len(), 1);
        let run = &runs[0];
        let mark = run
            .glyphs
            .iter()
            .find(|glyph| glyph.raster_token.x_offset != 0.0 && glyph.raster_token.y_offset > 0.0)
            .expect("Inter must shape a mark with both offsets and an upward shift");
        assert!(mark.position[1] < run.glyphs[0].position[1]);

        let mut glyph = mark.raster_token.clone();
        glyph.x = 10.0;
        glyph.y = 4.0;
        glyph.font_size = 32.0;
        glyph.x_offset = -0.25;
        glyph.y_offset = 0.5;
        assert_eq!(vector_position(&glyph), [2.0, -12.0]);

        for scale in [1.0, 1.5, 2.0] {
            for origin in [[8.375, 70.625], [-40.375, -70.625]] {
                let [x, y] = mark.position;
                let vector_x = origin[0] + x * scale;
                let vector_y = origin[1] + (run.baseline + y) * scale;
                let raster = host
                    .raster_placement(&mark.raster_token, origin, scale, run.baseline)
                    .expect("a shaped glyph has raster placement");
                let raster_x = raster.origin[0] as f32 + raster.key.x_bin.as_float();
                let raster_y = raster.origin[1] as f32;
                assert!((vector_x - raster_x).abs() <= 0.125 + 0.0001);
                assert!((vector_y - raster_y).abs() <= 1.5 + 0.0001);
            }
        }
    }
}
