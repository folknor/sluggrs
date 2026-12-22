// Public modules for the neutral wgpu renderer
pub mod gpu_cache;
pub mod text_atlas;
pub mod text_renderer;
pub mod types;
pub mod viewport;

// Low-level modules - public for custom renderers (like the demo) but
// not part of the stable iced integration API. Internal representations
// may change.
pub(crate) mod blur;
pub mod border;
pub mod input;
pub(crate) mod raster_text;

use crate::SIMPLE_SHADER_WGSL;

// Public renderer and host input types
pub use gpu_cache::Cache;
pub use input::{
    Color, Face, FontBytes, Glyph, RasterImage, RasterPlacement, RasterResult, RasterStamp, Run,
    SourceIdentity, TextHost,
};
pub use text_atlas::TextAtlas;
pub use text_renderer::TextRenderer;
pub use types::{
    ColorMode, DecorationError, DecorationMode, PrepareError, RenderError, Resolution, TextArea,
    TextBounds, TextDecoration, validate_decorations,
};
pub use viewport::Viewport;

// Shader sources
pub(crate) const BLUR_SHADER_WGSL: &str = include_str!("blur_shader.wgsl");
pub(crate) const SHADOW_SHADER_WGSL: &str = include_str!("shadow_shader.wgsl");
// Both decoration pipelines use the same fill functions and border entry points.
pub(crate) static BORDER_SHADER_WGSL: std::sync::LazyLock<String> =
    std::sync::LazyLock::new(|| {
        [SIMPLE_SHADER_WGSL, "\n", include_str!("border_shader.wgsl")].concat()
    });
