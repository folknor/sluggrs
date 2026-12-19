//! Glyph outline extraction, preparation, and the vector shader ABI.

mod atlas;
mod blob_cache;
pub mod glyph;
pub use atlas::{
    Atlas, ColorEntry, MonoOwner, Resolved, SealedFrame, Supplement, SupplementError,
    SupplementKind,
};
pub use blob_cache::BlobCacheStats;
pub mod band;
mod font;
pub use font::{FontError, FontKey, OutlineKey, VariationError, VariationKey};
pub mod outline;
pub mod prep;
pub mod prepare;

pub const SIMPLE_SHADER_WGSL: &str = include_str!("simple_shader.wgsl");
/// Normal shader assembled from its source fragments. Kept separate from the
/// border module so the normal GPU path remains byte-for-byte stable.
pub const ASSEMBLED_SIMPLE_SHADER_WGSL: &str = concat!(include_str!("simple_shader.wgsl"));
// Full shader (with dilation) is not yet synced with simple_shader fixes.
// Kept internal until it's brought up to parity.
const _SHADER_WGSL: &str = include_str!("shader.wgsl");

/// Per-instance vertex data for a glyph (matches GlyphInstance in shader).
#[repr(C)]
#[derive(Copy, Clone, Debug, bytemuck::Pod, bytemuck::Zeroable)]
pub struct GlyphInstance {
    pub screen_rect: [f32; 4],
    pub color: [f32; 4],
    pub glyph_offset: u32,
    pub cmd_texel_count: u32,
    pub depth: f32,
    pub ppem: f32,
}

const _: () = assert!(std::mem::size_of::<GlyphInstance>() == 48);

#[cfg(test)]
mod glyph_instance_tests {
    use super::GlyphInstance;
    use std::mem::{offset_of, size_of};

    #[test]
    fn glyph_instance_abi() {
        assert_eq!(size_of::<GlyphInstance>(), 48);
        assert_eq!(offset_of!(GlyphInstance, screen_rect), 0);
        assert_eq!(offset_of!(GlyphInstance, color), 16);
        assert_eq!(offset_of!(GlyphInstance, glyph_offset), 32);
        assert_eq!(offset_of!(GlyphInstance, cmd_texel_count), 36);
        assert_eq!(offset_of!(GlyphInstance, depth), 40);
        assert_eq!(offset_of!(GlyphInstance, ppem), 44);
    }

    #[test]
    fn assembled_normal_shader_is_byte_identical() {
        assert_eq!(
            super::ASSEMBLED_SIMPLE_SHADER_WGSL,
            super::SIMPLE_SHADER_WGSL
        );
    }
}
