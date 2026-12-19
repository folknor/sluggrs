use std::sync::Arc;

use skrifa::{FontRef, Tag, raw::TableProvider, setting::VariationSetting};

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct FontKey(pub u64);

#[derive(Clone, Debug, Default, Eq, Hash, PartialEq)]
pub struct VariationKey(Box<[(Tag, i32)]>);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum VariationError {
    InvalidCoordinate,
    DuplicateAxis,
}

impl VariationKey {
    pub fn new(settings: &[(Tag, f32)]) -> Result<Self, VariationError> {
        let mut values = Vec::with_capacity(settings.len());
        for &(tag, value) in settings {
            let fixed = (f64::from(value) * 65536.0).round();
            if !(f64::from(i32::MIN)..=f64::from(i32::MAX)).contains(&fixed) {
                return Err(VariationError::InvalidCoordinate);
            }
            values.push((tag, fixed as i32));
        }
        values.sort_unstable_by_key(|&(tag, _)| tag);
        if values.windows(2).any(|pair| pair[0].0 == pair[1].0) {
            return Err(VariationError::DuplicateAxis);
        }
        Ok(Self(values.into_boxed_slice()))
    }

    pub(crate) fn settings(&self) -> Vec<VariationSetting> {
        self.0
            .iter()
            .map(|&(tag, fixed)| VariationSetting::new(tag, fixed as f32 / 65536.0))
            .collect()
    }
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct OutlineKey {
    pub(crate) font: FontKey,
    pub(crate) glyph_id: u16,
    pub(crate) variations: VariationKey,
    pub(crate) synthetic_italic: bool,
}

impl OutlineKey {
    pub fn new(
        font: FontKey,
        glyph_id: u32,
        variations: VariationKey,
        synthetic_italic: bool,
    ) -> Option<Self> {
        Some(Self {
            font,
            glyph_id: u16::try_from(glyph_id).ok()?,
            variations,
            synthetic_italic,
        })
    }
}

pub(crate) type FontData = Arc<dyn AsRef<[u8]> + Send + Sync>;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FontError {
    InvalidFace,
    ConflictingRegistration,
}

pub(crate) struct Font {
    pub(crate) data: FontData,
    pub(crate) face_index: u32,
    pub(crate) units_per_em: f32,
    pub(crate) has_colr: bool,
}

impl Font {
    pub(crate) fn new(data: FontData, face_index: u32) -> Result<Self, FontError> {
        let font = FontRef::from_index(data.as_ref().as_ref(), face_index)
            .map_err(|_| FontError::InvalidFace)?;
        let units_per_em = font
            .head()
            .map_err(|_| FontError::InvalidFace)?
            .units_per_em();
        if units_per_em == 0 {
            return Err(FontError::InvalidFace);
        }
        let has_colr = font.colr().is_ok();
        Ok(Self {
            data,
            face_index,
            units_per_em: f32::from(units_per_em),
            has_colr,
        })
    }
}
