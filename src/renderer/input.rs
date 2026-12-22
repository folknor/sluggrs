//! Host input for the wgpu renderer.

use std::{hash::Hash, sync::Arc};

use crate::VariationKey;

/// Identifies an ordered layout snapshot. Change the revision whenever any
/// layout input or source scroll changes, including when reusing an ID.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SourceIdentity {
    pub source_id: u64,
    pub revision: u64,
}

/// Identifies a raster provider and its current image-key namespace.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RasterStamp {
    pub namespace: u64,
    pub generation: u64,
}

/// Straight RGBA8 paint.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Color(pub [u8; 4]);

impl Color {
    pub const fn rgb(r: u8, g: u8, b: u8) -> Self {
        Self::rgba(r, g, b, 255)
    }

    pub const fn rgba(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self([r, g, b, a])
    }
}

pub type FontBytes = Arc<dyn AsRef<[u8]> + Send + Sync>;

/// Immutable bytes and collection index for a face in one atlas namespace.
pub struct Face {
    pub bytes: FontBytes,
    pub index: u32,
    pub default_variations: VariationKey,
}

/// A glyph in layout pixels, with y increasing down from its run baseline.
pub struct Glyph<T> {
    pub face: u64,
    pub id: u32,
    /// Effective coordinates. Missing coordinates indicate a temporarily
    /// unresolved face and make this area ineligible for retention.
    pub variations: Option<VariationKey>,
    pub synthetic_italic: bool,
    pub position: [f32; 2],
    pub size: f32,
    pub color: Option<Color>,
    pub metadata: usize,
    /// Conservative coverage in source coordinates (left, top, right,
    /// bottom), across vector and raster representations. Unknown coverage
    /// survives logical culling and receives a depth before quad culling.
    pub coverage: Option<[f32; 4]>,
    pub raster_token: T,
}

pub struct Run<T> {
    pub top: f32,
    pub height: f32,
    pub baseline: f32,
    /// Conservative coverage in source coordinates, including raster ink.
    pub coverage: Option<[f32; 4]>,
    pub glyphs: Vec<Glyph<T>>,
}

/// A host raster request. Placement excludes the renderer's viewport scroll.
pub struct RasterPlacement<K> {
    pub key: K,
    pub origin: [i32; 2],
}

/// Pixel data for the renderer's sRGB texture. Color pixels are RGBA8 with
/// premultiplied RGB in the encoded space. Masks contain one coverage byte
/// per pixel. Rows are ordered top to bottom.
pub struct RasterImage {
    pub size: [u32; 2],
    pub bearing: [i32; 2],
    pub stride: usize,
    pub color: bool,
    pub pixels: Vec<u8>,
}

pub enum RasterResult {
    Image(RasterImage),
    /// The key has no ink. This is definitive until the raster stamp
    /// changes, as is an image with a zero dimension.
    Empty,
    /// The image cannot be produced now. The renderer asks again on the
    /// next prepare and refuses to replay the stream until then.
    Unavailable,
}

/// Host-side layout and glyph production. Face IDs and raster keys must
/// identify immutable content within their atlas and provider namespaces.
pub trait TextHost {
    type Source: ?Sized;
    type RasterToken;
    type ImageKey: Clone + Eq + Hash;

    fn visit_runs(&mut self, source: &Self::Source, visit: &mut dyn FnMut(Run<Self::RasterToken>));
    /// Certifies that the conservative visibility test, including decoration
    /// reach, yields one contiguous range of runs for this source.
    fn contiguous_visibility(&self, _source: &Self::Source) -> bool {
        false
    }

    fn face(&mut self, id: u64) -> Option<Face>;
    fn raster_placement(
        &mut self,
        token: &Self::RasterToken,
        origin: [f32; 2],
        scale: f32,
        baseline: f32,
    ) -> Option<RasterPlacement<Self::ImageKey>>;
    fn raster_image(&mut self, key: &Self::ImageKey) -> RasterResult;
}
