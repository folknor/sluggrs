// wgpu's backend type graph (Global -> Hub -> Registry -> RwLock -> Storage ->
// ...) nests deeper than the default limit of 128, so auto-trait resolution for
// anything holding a wgpu resource (e.g. `gpu_cache::Inner: Send`) overflows.
#![recursion_limit = "256"]

// Public API modules - stable interface matching cryoglyph
pub mod gpu_cache;
pub mod text_atlas;
pub mod text_renderer;
pub mod types;
pub mod viewport;

// Low-level modules - public for custom renderers (like the demo) but
// not part of the stable iced integration API. Internal representations
// may change.
pub(crate) mod blob_cache;
pub(crate) mod blur;
pub mod border;
pub mod glyph_cache;
pub(crate) mod raster_text;

pub use sluggrs::{
    ASSEMBLED_SIMPLE_SHADER_WGSL, GlyphInstance, SIMPLE_SHADER_WGSL, band, outline, prep, prepare,
};

// Public API - matches cryoglyph's interface for iced integration
#[doc(hidden)]
pub use blob_cache::BlobCacheStats;
pub use glyph_cache::GlyphKey;
pub use gpu_cache::Cache;
pub use text_atlas::TextAtlas;
pub use text_renderer::TextRenderer;
pub use types::{
    ColorMode, DecorationError, DecorationMode, PrepareError, RenderError, Resolution, TextArea,
    TextBounds, TextDecoration, validate_decorations,
};
pub use viewport::Viewport;

// Re-export cosmic_text types that iced's text.rs uses via cryoglyph
pub use cosmic_text::{self, Buffer, CacheKey, Color, FontSystem, SwashCache};

// Shader sources
pub(crate) const BLUR_SHADER_WGSL: &str = include_str!("blur_shader.wgsl");
pub(crate) const SHADOW_SHADER_WGSL: &str = include_str!("shadow_shader.wgsl");
// Both decoration pipelines use the same fill functions and border entry points.
pub(crate) static BORDER_SHADER_WGSL: std::sync::LazyLock<String> =
    std::sync::LazyLock::new(|| {
        [SIMPLE_SHADER_WGSL, "\n", include_str!("border_shader.wgsl")].concat()
    });

#[cfg(test)]
mod shader_tests {
    /// A zero-spread decoration is specified to reproduce the glyph shape
    /// exactly, which holds only if both vertex shaders map screen pixels to
    /// em space identically. The denominator is the place they can silently
    /// disagree: clamping to one pixel versus guarding the raw dimension
    /// near zero differ for any glyph dimension between 0 and 1 px, and the
    /// divergence appears only on sub-pixel glyphs that no ordinary scene
    /// renders.
    #[test]
    fn both_vertex_shaders_use_the_same_ems_per_pixel_denominator() {
        const DENOMINATOR: &str = "em_size / max(instance.screen_rect.zw, vec2<f32>(1.0, 1.0))";
        assert!(
            super::SIMPLE_SHADER_WGSL.contains(DENOMINATOR),
            "fill vertex shader changed its screen-to-em mapping"
        );
        assert!(
            include_str!("border_shader.wgsl").contains(DENOMINATOR),
            "decoration vertex shader must match the fill's screen-to-em mapping"
        );
    }
}
