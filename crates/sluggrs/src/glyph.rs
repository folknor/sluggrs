/// Cached location and metadata for a glyph in the GPU textures.
#[derive(Clone, Copy, Debug)]
pub struct GlyphEntry {
    /// Texel offset of this glyph's universal header in the atlas buffer.
    /// The payload begins five texels after this offset.
    pub glyph_offset: u32,
    /// Glyph bounding box in em-space.
    pub bounds: [f32; 4],
    /// Font units per em - avoids per-glyph font re-parse on warm path.
    pub units_per_em: f32,
    /// Frame epoch when this glyph was last used (for trim heuristic).
    #[doc(hidden)]
    pub last_used_epoch: u64,
}

/// Sentinel for glyphs that have no vector outline (emoji, bitmap fonts).
pub const NON_VECTOR_GLYPH: GlyphEntry = GlyphEntry {
    glyph_offset: u32::MAX,
    bounds: [0.0; 4],
    units_per_em: 1000.0,
    last_used_epoch: 0,
};

/// Sentinel for COLRv0 color glyphs - look up `color_glyphs` map for layers.
pub const COLOR_VECTOR_GLYPH: GlyphEntry = GlyphEntry {
    glyph_offset: u32::MAX - 1,
    bounds: [0.0; 4],
    units_per_em: 1000.0,
    last_used_epoch: 0,
};

/// A single layer in a COLRv0 color glyph.
#[derive(Clone, Debug)]
pub struct ColorGlyphLayer {
    pub entry: GlyphEntry,
    pub color: [f32; 4],
    /// True if this layer uses the foreground text color (palette_index 0xFFFF).
    pub use_foreground: bool,
}

/// A COLRv0 color glyph: multiple solid-colored layers composited back-to-front.
#[derive(Clone, Debug)]
pub struct ColorGlyphEntry {
    pub layers: Vec<ColorGlyphLayer>,
    pub units_per_em: f32,
}

/// A COLRv1 color glyph: command sequence interpreted by the fragment shader.
#[derive(Clone, Debug)]
pub struct ColorV1GlyphEntry {
    /// Offset of the universal header in the storage buffer.
    pub glyph_offset: u32,
    /// Number of command texels the shader iterates.
    pub cmd_texel_count: u32,
    /// Union of all sub-glyph bounds in em-space.
    pub bounds: [f32; 4],
    pub units_per_em: f32,
}

/// Sentinel for COLRv1 color glyphs - look up `color_v1_glyphs` map.
pub const COLOR_V1_VECTOR_GLYPH: GlyphEntry = GlyphEntry {
    glyph_offset: u32::MAX - 2,
    bounds: [0.0; 4],
    units_per_em: 1000.0,
    last_used_epoch: 0,
};

impl GlyphEntry {
    /// Construct a new GlyphEntry. Sets `last_used_epoch` to 0 (not yet used).
    pub fn new(glyph_offset: u32, bounds: [f32; 4], units_per_em: f32) -> Self {
        Self {
            glyph_offset,
            bounds,
            units_per_em,
            last_used_epoch: 0,
        }
    }

    pub fn is_non_vector(&self) -> bool {
        self.glyph_offset == u32::MAX
    }

    pub fn is_color_vector(&self) -> bool {
        self.glyph_offset == u32::MAX - 1
    }

    pub fn is_color_v1_vector(&self) -> bool {
        self.glyph_offset == u32::MAX - 2
    }
}
