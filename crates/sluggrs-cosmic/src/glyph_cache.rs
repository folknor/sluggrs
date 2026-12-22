use rustc_hash::FxHashMap;
use std::hash::{Hash, Hasher};

/// Cache key for a glyph's outline geometry.
///
/// Captures everything that affects outline shape. Deliberately excludes
/// size, position, and subpixel offset - outlines are resolution-independent.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub struct GlyphKey {
    pub font_id: cosmic_text::fontdb::ID,
    pub glyph_id: u16,
    pub font_weight: u16,
    pub cache_key_flags: cosmic_text::CacheKeyFlags,
}

impl Hash for GlyphKey {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.font_id.hash(state);
        self.glyph_id.hash(state);
        self.font_weight.hash(state);
        self.cache_key_flags.bits().hash(state);
    }
}

impl GlyphKey {
    pub fn from_layout_glyph(glyph: &cosmic_text::LayoutGlyph) -> Self {
        Self {
            font_id: glyph.font_id,
            glyph_id: glyph.glyph_id,
            font_weight: glyph.font_weight.0,
            cache_key_flags: glyph.cache_key_flags,
        }
    }
}

pub use sluggrs::glyph::*;

/// The glyph cache maps GlyphKey → GlyphEntry, with per-frame usage tracking
/// via epoch counter (no HashSet).
pub struct GlyphMap {
    map: FxHashMap<GlyphKey, GlyphEntry>,
    current_epoch: u64,
    frame_used: usize,
}

impl Default for GlyphMap {
    fn default() -> Self {
        Self {
            map: FxHashMap::default(),
            current_epoch: 1,
            frame_used: 0,
        }
    }
}

impl GlyphMap {
    pub fn new() -> Self {
        Self::default()
    }

    /// Look up a glyph and mark it used this frame. Single hash.
    /// Returns a copy of the entry (GlyphEntry is Copy).
    pub fn get_and_mark_used(&mut self, key: &GlyphKey) -> Option<GlyphEntry> {
        let entry = self.map.get_mut(key)?;
        if entry.last_used_epoch != self.current_epoch {
            entry.last_used_epoch = self.current_epoch;
            self.frame_used += 1;
        }
        Some(*entry)
    }

    /// Insert or replace an entry and mark its key used once this frame.
    pub fn insert_and_mark_used(&mut self, key: GlyphKey, mut entry: GlyphEntry) -> GlyphEntry {
        entry.last_used_epoch = self.current_epoch;
        let previous = self.map.insert(key, entry);
        if previous.is_none_or(|old| old.last_used_epoch != self.current_epoch) {
            self.frame_used += 1;
        }
        entry
    }

    pub fn clear(&mut self) {
        self.map.clear();
        self.frame_used = 0;
    }

    pub fn len(&self) -> usize {
        self.map.len()
    }

    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    /// Read-only lookup. Does NOT mark the glyph as used this frame.
    pub fn get(&self, key: &GlyphKey) -> Option<GlyphEntry> {
        self.map.get(key).copied()
    }

    pub fn contains_key(&self, key: &GlyphKey) -> bool {
        self.map.contains_key(key)
    }

    /// Advance to the next frame. Resets per-frame usage counter.
    pub fn next_frame(&mut self) {
        self.frame_used = 0;
        self.current_epoch = self.current_epoch.wrapping_add(1);
        // Epoch 0 is the sentinel "never used" value
        if self.current_epoch == 0 {
            self.current_epoch = 1;
            for entry in self.map.values_mut() {
                entry.last_used_epoch = 0;
            }
        }
    }

    /// Number of glyphs used this frame.
    pub fn in_use_count(&self) -> usize {
        self.frame_used
    }
}
