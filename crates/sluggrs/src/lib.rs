//! Glyph outline extraction, preparation, and the vector shader ABI.

mod atlas;
mod blob_cache;
pub mod glyph;
pub use atlas::{
    Atlas, MonoOwner, Resolved, SealedFrame, Supplement, SupplementError, SupplementKind,
};
pub use blob_cache::BlobCacheStats;
pub use glyph::ColorEntry;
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
    /// Straight foreground in the blend working space. Alpha is glyph opacity.
    pub color: [f32; 4],
    pub glyph_offset: u32,
    pub cmd_texels: u32,
    pub depth: f32,
    pub ppem: f32,
    /// Final framebuffer bounds: left, top, right, bottom.
    pub clip: [f32; 4],
}

/// Place a vector glyph at a baseline in screen pixels.
/// Both COLR formats use one instance.
pub fn glyph_instance(
    entry: &Resolved,
    baseline_origin: [f32; 2],
    ppem: f32,
    color: [f32; 4],
    clip: [f32; 4],
    depth: f32,
) -> Option<GlyphInstance> {
    let (bounds, units_per_em, glyph_offset, cmd_texels) = match entry {
        Resolved::Mono(entry) => (entry.bounds, entry.units_per_em, entry.glyph_offset, 0),
        Resolved::Color(entry) => (
            entry.bounds,
            entry.units_per_em,
            entry.glyph_offset,
            entry.cmd_texels,
        ),
        _ => return None,
    };
    let [min_x, min_y, max_x, max_y] = bounds;
    let scale = ppem / units_per_em;
    Some(GlyphInstance {
        screen_rect: [
            baseline_origin[0] + min_x * scale,
            baseline_origin[1] - max_y * scale,
            (max_x - min_x) * scale,
            (max_y - min_y) * scale,
        ],
        color,
        glyph_offset,
        cmd_texels,
        depth,
        ppem,
        clip,
    })
}

pub const UNBOUNDED_CLIP: [f32; 4] = [-1e30, -1e30, 1e30, 1e30];
/// Enable small-size supersampling and mono stem darkening.
pub const SMALL_SIZE_AA: u32 = 1;
/// Decode COLR palette colors into linear RGB before compositing.
pub const DECODE_PALETTE: u32 = 2;
/// Apply grayscale contrast and gamma to mono coverage in place of stem darkening.
pub const COVERAGE_CONTRAST_GAMMA: u32 = 4;

/// Group 0, binding 0 of the simple shader. Flags default to disabled.
#[repr(C, align(16))]
#[derive(Clone, Copy, Debug, Default, bytemuck::Pod, bytemuck::Zeroable)]
pub struct Params {
    pub screen_size: [f32; 2],
    pub scroll_offset: [f32; 2],
    pub flags: u32,
    pub enhanced_contrast: f32,
    #[doc(hidden)]
    pub padding: [u32; 2],
    pub gamma_ratios: [f32; 4],
}

const _: () = assert!(std::mem::size_of::<Params>() == 48);

// Hosts share the default atlas across threads through a mutex.
const _: fn() = {
    fn require_send<T: Send>() {}
    require_send::<Atlas>
};

const _: () = assert!(std::mem::size_of::<GlyphInstance>() == 64);

#[cfg(test)]
mod glyph_instance_tests {
    use super::{GlyphInstance, Params};
    use std::mem::{offset_of, size_of};

    #[test]
    fn glyph_instance_abi() {
        assert_eq!(size_of::<GlyphInstance>(), 64);
        assert_eq!(offset_of!(GlyphInstance, screen_rect), 0);
        assert_eq!(offset_of!(GlyphInstance, color), 16);
        assert_eq!(offset_of!(GlyphInstance, glyph_offset), 32);
        assert_eq!(offset_of!(GlyphInstance, cmd_texels), 36);
        assert_eq!(offset_of!(GlyphInstance, depth), 40);
        assert_eq!(offset_of!(GlyphInstance, ppem), 44);
        assert_eq!(offset_of!(GlyphInstance, clip), 48);
    }

    #[test]
    fn params_abi() {
        assert_eq!(size_of::<Params>(), 48);
        assert_eq!(offset_of!(Params, scroll_offset), 8);
        assert_eq!(offset_of!(Params, flags), 16);
        assert_eq!(offset_of!(Params, enhanced_contrast), 20);
        assert_eq!(offset_of!(Params, gamma_ratios), 32);
    }

    #[test]
    fn assembled_normal_shader_is_byte_identical() {
        assert_eq!(
            super::ASSEMBLED_SIMPLE_SHADER_WGSL,
            super::SIMPLE_SHADER_WGSL
        );
    }
}
