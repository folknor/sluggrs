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

/// Sentinel for color glyphs - look up the command entry.
pub const COLOR_VECTOR_GLYPH: GlyphEntry = GlyphEntry {
    glyph_offset: u32::MAX - 1,
    bounds: [0.0; 4],
    units_per_em: 1000.0,
    last_used_epoch: 0,
};

/// A color glyph: command sequence interpreted by the fragment shader.
#[derive(Clone, Debug)]
pub struct ColorEntry {
    /// Offset of the universal header in the storage buffer.
    pub glyph_offset: u32,
    /// Number of command texels the shader iterates.
    pub cmd_texels: u32,
    /// Union of all sub-glyph bounds in em-space.
    pub bounds: [f32; 4],
    pub units_per_em: f32,
}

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
}
