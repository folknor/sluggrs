use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};

use rustc_hash::FxHashMap;
use skrifa::setting::VariationSetting;

use crate::{
    FontError, FontKey, OutlineKey,
    band::{BandScratch, CurveLocation},
    blob_cache::{
        BlobCacheStats, BlobKind, CachedBlob, CachedColorLayer, GlyphBlobCache, ResidentBlob,
        select_within_budget,
    },
    font::{Font, FontData},
    glyph::{ColorGlyphEntry, ColorGlyphLayer, ColorV1GlyphEntry, GlyphEntry},
    outline::{ColorGlyphInfo, GlyphOutline, extract_color_info, extract_outline},
    prep::{PrepScratch, prepare_mono},
    prepare::apply_italic_shear,
};

const GLYPH_HEADER_TEXELS: u32 = 5;
const BYTES_PER_TEXEL: u64 = 8;
const BLOB_CACHE_BUDGET: usize = 4 * 1024 * 1024;
static NEXT_ATLAS_ID: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Debug)]
pub enum ColorEntry {
    Layers(ColorGlyphEntry),
    Commands(ColorV1GlyphEntry),
}

#[derive(Clone, Debug)]
pub enum Resolved {
    Mono(GlyphEntry),
    Color(ColorEntry),
    NotVector,
    Overflow,
}

#[derive(Clone, Debug)]
pub struct MonoOwner {
    atlas_id: u64,
    key: OutlineKey,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct SupplementKind(pub u32);

#[derive(Clone, Copy, Debug)]
pub struct Supplement<T> {
    pub offset: u32,
    pub capacity: T,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SupplementError {
    InvalidOwner,
    InvalidPayload,
    Overflow,
}

struct ResidentSupplement<T> {
    descriptor: Supplement<T>,
    len: u32,
    patches: Box<[usize]>,
    used_epoch: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Admission {
    Unsupported,
    Overflow,
}

pub struct SealedFrame<'a> {
    pub atlas_id: u64,
    pub layout_revision: u64,
    pub used_bytes: u64,
    pub image: &'a [u8],
}

pub struct Atlas<T: Copy = ()> {
    id: u64,
    generation: u64,
    epoch: u64,
    open: bool,
    initial_capacity: u32,
    max_buffer_capacity: u32,
    buffer_cursor: u32,
    buffer_data: Vec<i32>,
    fonts: FxHashMap<FontKey, Font>,
    entries: FxHashMap<OutlineKey, (Resolved, u64)>,
    resident_blobs: FxHashMap<OutlineKey, ResidentBlob>,
    supplements: FxHashMap<OutlineKey, FxHashMap<SupplementKind, ResidentSupplement<T>>>,
    blob_cache: GlyphBlobCache,
    scratch_band_entries: Vec<i16>,
    band_scratch: BandScratch,
    prep_scratch: PrepScratch,
    shortfall: Option<u32>,
}

impl<T: Copy> Atlas<T> {
    pub fn new(max_bytes: u64) -> Self {
        Self::with_initial_capacity(max_bytes, 1024 * 1024)
    }

    pub fn with_initial_capacity(max_bytes: u64, initial_bytes: u64) -> Self {
        // Shader offsets use signed i32, including the multiplication by two.
        let max_buffer_capacity = (max_bytes / BYTES_PER_TEXEL).min(i32::MAX as u64 / 2) as u32;
        Self {
            id: NEXT_ATLAS_ID.fetch_add(1, Ordering::Relaxed),
            generation: 0,
            epoch: 0,
            open: false,
            initial_capacity: (initial_bytes / BYTES_PER_TEXEL)
                .clamp(1, u64::from(max_buffer_capacity.max(1)))
                as u32,
            max_buffer_capacity,
            buffer_cursor: 0,
            buffer_data: Vec::new(),
            fonts: FxHashMap::default(),
            entries: FxHashMap::default(),
            resident_blobs: FxHashMap::default(),
            supplements: FxHashMap::default(),
            blob_cache: GlyphBlobCache::new(BLOB_CACHE_BUDGET),
            scratch_band_entries: Vec::new(),
            band_scratch: BandScratch::default(),
            prep_scratch: PrepScratch::default(),
            shortfall: None,
        }
    }

    /// The caller must provide stable bytes for the lifetime of registration.
    pub fn register_font(
        &mut self,
        key: FontKey,
        data: Arc<dyn AsRef<[u8]> + Send + Sync>,
        face_index: u32,
    ) -> Result<(), FontError> {
        if let Some(font) = self.fonts.get(&key) {
            let existing = font.data.as_ref().as_ref();
            let incoming = data.as_ref().as_ref();
            return if font.face_index == face_index && std::ptr::eq(existing, incoming) {
                Ok(())
            } else {
                Err(FontError::ConflictingRegistration)
            };
        }
        self.fonts.insert(key, Font::new(data, face_index)?);
        Ok(())
    }

    pub fn begin_frame(&mut self) {
        assert!(!self.open, "atlas frame already open");
        self.epoch = self.epoch.checked_add(1).expect("atlas epoch");
        self.open = true;
        self.shortfall = None;
    }

    pub fn seal(&mut self) -> SealedFrame<'_> {
        assert!(self.open, "atlas frame is closed");
        self.open = false;
        self.image()
    }

    /// Borrow the append-only prefix for immediate adapter prepares, which
    /// upload individually while sharing a usage epoch through trim.
    /// Explicit atlas frames upload from `seal` after all streams emit.
    #[doc(hidden)]
    pub fn checkpoint(&self) -> SealedFrame<'_> {
        assert!(self.open, "atlas frame is closed");
        self.image()
    }

    fn image(&self) -> SealedFrame<'_> {
        SealedFrame {
            atlas_id: self.id,
            layout_revision: self.generation,
            used_bytes: u64::from(self.buffer_cursor) * BYTES_PER_TEXEL,
            image: bytemuck::cast_slice(&self.buffer_data),
        }
    }

    pub fn id(&self) -> u64 {
        self.id
    }
    pub fn layout_revision(&self) -> u64 {
        self.generation
    }
    pub fn used_texels(&self) -> u32 {
        self.buffer_cursor
    }
    pub fn glyph_count(&self) -> usize {
        self.entries.len()
    }
    pub fn blob_cache_stats(&self) -> BlobCacheStats {
        self.blob_cache.stats()
    }

    pub fn get(&self, key: &OutlineKey) -> Option<&Resolved> {
        self.entries.get(key).map(|(entry, _)| entry)
    }

    pub fn mark_used(&mut self, key: &OutlineKey) -> Option<&Resolved> {
        assert!(self.open, "atlas frame is closed");
        let (entry, epoch) = self.entries.get_mut(key)?;
        *epoch = self.epoch;
        Some(entry)
    }

    pub fn resolve(&mut self, key: &OutlineKey) -> Resolved {
        if let Some(entry) = self.mark_used(key) {
            return entry.clone();
        }
        let entry = if let Some(texel_len) = self.blob_cache.texel_len(key) {
            if let Ok(end) = self.checked_buffer_end(texel_len) {
                let blob = self.blob_cache.take(key).expect("cache entry checked");
                let start = self.buffer_cursor;
                self.buffer_data.extend_from_slice(&blob.data);
                self.buffer_cursor = end;
                self.blob_cache
                    .add_repopulated_bytes(u64::from(texel_len) * BYTES_PER_TEXEL);
                let entry = entry_at(start, &blob.kind);
                self.resident_blobs.insert(
                    key.clone(),
                    ResidentBlob {
                        start_texel: start,
                        texel_len,
                        kind: blob.kind,
                    },
                );
                entry
            } else {
                Resolved::Overflow
            }
        } else {
            match self.extract(key) {
                Ok(entry) => entry,
                Err(Admission::Unsupported) => Resolved::NotVector,
                Err(Admission::Overflow) => Resolved::Overflow,
            }
        };
        if !matches!(entry, Resolved::Overflow) && self.fonts.contains_key(&key.font) {
            self.entries
                .insert(key.clone(), (entry.clone(), self.epoch));
        }
        entry
    }

    fn extract(&mut self, key: &OutlineKey) -> Result<Resolved, Admission> {
        let Some(font) = self.fonts.get(&key.font) else {
            return Ok(Resolved::NotVector);
        };
        let data: FontData = Arc::clone(&font.data);
        let (face, units, has_colr) = (font.face_index, font.units_per_em, font.has_colr);
        let data = data.as_ref().as_ref();
        let settings = key.variations.settings();
        match has_colr
            .then(|| extract_color_info(data, face, key.glyph_id, &settings))
            .flatten()
        {
            Some(ColorGlyphInfo::V0Layers(layers)) => self.upload_colr_v0_layers(
                data,
                face,
                units,
                &settings,
                &layers,
                key.synthetic_italic,
                key,
            ),
            Some(ColorGlyphInfo::V1(mut program)) => self
                .upload_color_v1(key, &mut program, units)
                .map(|entry| Resolved::Color(ColorEntry::Commands(entry))),
            None => {
                let Some(outline) = self.outline(key) else {
                    return Ok(Resolved::NotVector);
                };
                let count = band_count_for_curves(outline.curves.len());
                let Some(prepared) =
                    prepare_mono(&outline, count, count, units, &mut self.prep_scratch)
                else {
                    return Ok(Resolved::NotVector);
                };
                self.commit_mono(key, &prepared).map(Resolved::Mono)
            }
        }
    }

    #[doc(hidden)]
    pub fn outline(&self, key: &OutlineKey) -> Option<GlyphOutline> {
        let font = self.fonts.get(&key.font)?;
        let mut outline = extract_outline(
            font.data.as_ref().as_ref(),
            font.face_index,
            key.glyph_id,
            &key.variations.settings(),
        )?;
        if key.synthetic_italic {
            apply_italic_shear(&mut outline);
        }
        Some(outline)
    }

    pub fn mono_owner(&self, key: &OutlineKey) -> Option<MonoOwner> {
        matches!(self.get(key), Some(Resolved::Mono(_))).then(|| MonoOwner {
            atlas_id: self.id,
            key: key.clone(),
        })
    }

    pub fn supplement(&self, owner: &MonoOwner, kind: SupplementKind) -> Option<Supplement<T>> {
        if owner.atlas_id != self.id {
            return None;
        }
        Some(self.supplements.get(&owner.key)?.get(&kind)?.descriptor)
    }

    pub fn use_supplement(
        &mut self,
        owner: &MonoOwner,
        kind: SupplementKind,
    ) -> Option<Supplement<T>> {
        assert!(self.open, "atlas frame is closed");
        if owner.atlas_id != self.id {
            return None;
        }
        let supplement = self.supplements.get_mut(&owner.key)?.get_mut(&kind)?;
        supplement.used_epoch = self.epoch;
        self.mark_used(&owner.key);
        self.supplement(owner, kind)
    }

    /// Attach packed texels. Patch sites are i32 indices within the payload.
    pub fn attach_supplement(
        &mut self,
        owner: &MonoOwner,
        kind: SupplementKind,
        payload: &[i32],
        patches: &[usize],
        capacity: T,
    ) -> Result<Supplement<T>, SupplementError> {
        assert!(self.open, "atlas frame is closed");
        let Some(Resolved::Mono(entry)) =
            self.get(&owner.key).filter(|_| owner.atlas_id == self.id)
        else {
            return Err(SupplementError::InvalidOwner);
        };
        let fill = entry.glyph_offset;
        if payload.is_empty()
            || payload.len() % 2 != 0
            || patches.iter().any(|&index| index >= payload.len())
        {
            return Err(SupplementError::InvalidPayload);
        }
        let len = u32::try_from(payload.len() / 2).map_err(|_| SupplementError::Overflow)?;
        let end = self
            .checked_buffer_end(len)
            .map_err(|_| SupplementError::Overflow)?;
        let descriptor = Supplement {
            offset: self.buffer_cursor,
            capacity,
        };
        let start = self.buffer_data.len();
        self.buffer_data.extend_from_slice(payload);
        for &index in patches {
            self.buffer_data[start + index] = fill as i32;
        }
        self.buffer_cursor = end;
        self.supplements
            .entry(owner.key.clone())
            .or_default()
            .insert(
                kind,
                ResidentSupplement {
                    descriptor,
                    len,
                    patches: patches.into(),
                    used_epoch: 0,
                },
            );
        Ok(descriptor)
    }

    fn checked_buffer_end(&mut self, len: u32) -> Result<u32, Admission> {
        let required = u64::from(self.buffer_cursor) + u64::from(len);
        if required <= u64::from(self.max_buffer_capacity) {
            return Ok(required as u32);
        }
        // A host budget limits admission independently of glyph support.
        // Compaction can only help when the blob fits in an empty atlas.
        if len <= self.max_buffer_capacity {
            let shortfall = (required - u64::from(self.max_buffer_capacity)) as u32;
            self.shortfall = Some(self.shortfall.map_or(shortfall, |old| old.min(shortfall)));
        }
        Err(Admission::Overflow)
    }

    pub fn compact_if_needed(&mut self) -> bool {
        assert!(!self.open, "cannot compact an open atlas frame");
        let live = self
            .entries
            .values()
            .filter(|(_, epoch)| *epoch == self.epoch)
            .count();
        let capacity = self
            .buffer_cursor
            .next_power_of_two()
            .min(self.max_buffer_capacity)
            .max(self.initial_capacity);
        let growth =
            capacity >= self.initial_capacity.saturating_mul(4) && live < self.entries.len() / 4;
        let pressure = self.shortfall.is_some_and(|shortfall| {
            let live_fills: u32 = self
                .resident_blobs
                .iter()
                .filter(|(key, _)| self.entries[*key].1 == self.epoch)
                .map(|(_, blob)| blob.texel_len)
                .sum();
            let live_supplements: u32 = self
                .supplements
                .values()
                .flat_map(|group| group.values())
                .filter(|supplement| supplement.used_epoch == self.epoch)
                .map(|supplement| supplement.len)
                .sum();
            self.buffer_cursor - live_fills - live_supplements >= shortfall
        });
        if growth || pressure {
            self.compact();
            self.shortfall = None;
            true
        } else {
            false
        }
    }

    fn compact(&mut self) {
        let old = std::mem::take(&mut self.buffer_data);
        let mut residents: Vec<_> = self.resident_blobs.drain().collect();
        residents.sort_unstable_by_key(|(_, blob)| blob.start_texel);
        let mut candidates = Vec::new();
        let mut metadata = Vec::new();
        for (key, mut blob) in residents {
            let (entry, epoch) = &mut self.entries.get_mut(&key).expect("resident entry");
            let data = span(&old, blob.start_texel, blob.texel_len);
            if *epoch != self.epoch {
                metadata.push((
                    *epoch,
                    std::mem::size_of_val(data) + relocation_bytes(&blob.kind),
                ));
                candidates.push((key, ColdSource::Resident(blob, *epoch)));
                continue;
            }
            blob.start_texel = (self.buffer_data.len() / 2) as u32;
            self.buffer_data.extend_from_slice(data);
            *entry = entry_at(blob.start_texel, &blob.kind);
            if let Some(group) = self.supplements.get_mut(&key) {
                group.retain(|_, supplement| {
                    if supplement.used_epoch != self.epoch {
                        return false;
                    }
                    let start = self.buffer_data.len();
                    self.buffer_data.extend_from_slice(span(
                        &old,
                        supplement.descriptor.offset,
                        supplement.len,
                    ));
                    for &patch in &supplement.patches {
                        self.buffer_data[start + patch] = blob.start_texel as i32;
                    }
                    supplement.descriptor.offset = (start / 2) as u32;
                    true
                });
            }
            self.resident_blobs.insert(key, blob);
        }
        self.entries.retain(|_, (_, epoch)| *epoch == self.epoch);
        self.supplements
            .retain(|key, group| self.resident_blobs.contains_key(key) && !group.is_empty());
        for (key, blob) in self.blob_cache.drain() {
            metadata.push((
                blob.last_used_epoch,
                std::mem::size_of_val(blob.data.as_ref()) + relocation_bytes(&blob.kind),
            ));
            candidates.push((key, ColdSource::Cached(blob)));
        }
        let (selected, evictions, drops) =
            select_within_budget(&metadata, self.blob_cache.budget());
        let mut candidates: Vec<_> = candidates.into_iter().map(Some).collect();
        let kept = selected
            .into_iter()
            .map(|index| {
                let (key, source) = candidates[index].take().expect("unique candidate");
                let blob = match source {
                    ColdSource::Resident(blob, last_used_epoch) => CachedBlob {
                        data: span(&old, blob.start_texel, blob.texel_len).into(),
                        kind: blob.kind,
                        last_used_epoch,
                    },
                    ColdSource::Cached(blob) => blob,
                };
                (key, blob)
            })
            .collect();
        self.blob_cache.replace_entries(kept, evictions, drops);
        self.buffer_cursor = (self.buffer_data.len() / 2) as u32;
        self.generation = self.generation.checked_add(1).expect("atlas revision");
    }
    #[allow(clippy::too_many_arguments)]
    fn upload_colr_v0_layers(
        &mut self,
        font_data: &[u8],
        face_index: u32,
        units_per_em: f32,
        location: &[VariationSetting],
        layers: &[crate::outline::ColorLayer],
        fake_italic: bool,
        key: &OutlineKey,
    ) -> Result<Resolved, Admission> {
        let mut prepared_layers = Vec::with_capacity(layers.len());
        for layer in layers {
            let Some(mut outline) =
                extract_outline(font_data, face_index, layer.glyph_id, location)
            else {
                continue;
            };
            if fake_italic {
                apply_italic_shear(&mut outline);
            }
            let band_count = band_count_for_curves(outline.curves.len());
            let prepared = prepare_mono(
                &outline,
                band_count,
                band_count,
                units_per_em,
                &mut self.prep_scratch,
            );
            prepared_layers.push((prepared, layer.color, layer.use_foreground));
        }
        if prepared_layers.is_empty() {
            return Ok(Resolved::NotVector);
        }
        let entry = self.commit_color_v0(key, &prepared_layers, units_per_em)?;
        Ok(Resolved::Color(ColorEntry::Layers(entry)))
    }

    /// Commit a CPU-prepared mono glyph blob to the atlas storage buffer.
    /// Pure write side: appends a universal header then `prepared.blob_data`.
    #[hotpath::measure]
    fn commit_mono(
        &mut self,
        key: &OutlineKey,
        prepared: &crate::prep::PreparedMono,
    ) -> Result<GlyphEntry, Admission> {
        if prepared.blob_size > 65535 {
            return Err(Admission::Unsupported);
        }

        let glyph_offset = self.buffer_cursor;
        let total_size = GLYPH_HEADER_TEXELS
            .checked_add(prepared.blob_size)
            .ok_or(Admission::Unsupported)?;
        let new_end = self.checked_buffer_end(total_size)?;

        self.buffer_data.extend_from_slice(&encode_glyph_header(
            prepared.bounds,
            prepared.band_transform,
            prepared.band_count_x.saturating_sub(1),
            prepared.band_count_y.saturating_sub(1),
        ));
        self.buffer_data.extend_from_slice(&prepared.blob_data);
        self.buffer_cursor = new_end;

        let entry = GlyphEntry {
            glyph_offset,
            bounds: prepared.bounds,
            units_per_em: prepared.units_per_em,
            last_used_epoch: 0,
        };
        self.resident_blobs.insert(
            key.clone(),
            ResidentBlob {
                start_texel: glyph_offset,
                texel_len: total_size,
                kind: BlobKind::Mono {
                    bounds: prepared.bounds,
                    units_per_em: prepared.units_per_em,
                },
            },
        );
        Ok(entry)
    }

    /// Upload a COLRv1 color glyph command blob.
    ///
    /// Layout: [header] [commands...] [sub_glyph_0: header + bands + curves] [sub_glyph_1: ...] ...
    /// Sub-glyph header (3 texels): band_max (packed) + band_transform (4 raw i32).
    /// Command DRAW opcodes reference sub-glyphs by command-payload-relative
    /// texel offset (relative to the first command texel, after the header).
    ///
    /// COLRv1 commands and headers store raw i32 values (not i16-packed) since
    /// they contain bitcast f32 and packed color data that uses full i32 range.
    /// Each raw `[i32; 4]` occupies 2 packed texels (4 i32 slots).
    /// Band and curve data within sub-glyphs are i16-packed as usual.
    fn upload_color_v1(
        &mut self,
        key: &OutlineKey,
        v1: &mut crate::outline::ColorV1Data,
        units_per_em: f32,
    ) -> Result<ColorV1GlyphEntry, Admission> {
        // Phase 1: build each sub-glyph's blob (header + bands + curves).
        struct SubGlyphBlob {
            /// Header: 3 packed texels (6 i32 slots).
            /// [0-1]: band_max_x, band_max_y (packed i16 pair + padding)
            /// [2-5]: band_transform (4 raw i32, bitcast f32)
            header: [i32; 6],
            band_entries_packed: Vec<i32>, // 2 i32 per texel (packed i16 pairs)
            curve_texels: Vec<[i32; 4]>,   // intermediate; packed at append time
        }

        // Commands occupy 2 packed texels each (4 raw i32 values per command)
        let cmd_texel_count = u32::try_from(v1.commands.len())
            .ok()
            .and_then(|count| count.checked_mul(2))
            .ok_or(Admission::Unsupported)?;
        let mut sub_blobs: Vec<SubGlyphBlob> = Vec::with_capacity(v1.sub_glyphs.len());
        let mut union_bounds = [f32::MAX, f32::MAX, f32::MIN, f32::MIN];

        for sub in &v1.sub_glyphs {
            let outline = &sub.outline;
            let num_curves =
                u32::try_from(outline.curves.len()).map_err(|_| Admission::Unsupported)?;

            // Union bounds
            union_bounds[0] = union_bounds[0].min(outline.bounds[0]);
            union_bounds[1] = union_bounds[1].min(outline.bounds[1]);
            union_bounds[2] = union_bounds[2].max(outline.bounds[2]);
            union_bounds[3] = union_bounds[3].max(outline.bounds[3]);

            // Build curve texels
            let q = |v: f32| -> i32 { (v * 4.0).round() as i32 };
            let curve_capacity = usize::try_from(num_curves)
                .ok()
                .and_then(|count| count.checked_mul(2))
                .ok_or(Admission::Unsupported)?;
            let mut curve_texels = Vec::with_capacity(curve_capacity);
            let mut curve_locations = Vec::with_capacity(
                usize::try_from(num_curves).map_err(|_| Admission::Unsupported)?,
            );

            for (i, curve) in outline.curves.iter().enumerate() {
                let is_continuation = i > 0 && curve.p1 == outline.curves[i - 1].p3;
                if is_continuation {
                    let last: &mut [i32; 4] = curve_texels.last_mut().expect("continuation");
                    last[2] = q(curve.p2[0]);
                    last[3] = q(curve.p2[1]);
                } else {
                    curve_texels.push([
                        q(curve.p1[0]),
                        q(curve.p1[1]),
                        q(curve.p2[0]),
                        q(curve.p2[1]),
                    ]);
                }
                curve_locations.push(CurveLocation {
                    offset: u32::try_from(curve_texels.len())
                        .ok()
                        .and_then(|length| length.checked_sub(1))
                        .ok_or(Admission::Unsupported)?,
                });
                curve_texels.push([q(curve.p3[0]), q(curve.p3[1]), 0, 0]);
            }

            let band_count_x = (num_curves).clamp(1, 16);
            let band_count_y = band_count_x;
            let band_data = crate::band::build_bands(
                outline,
                &curve_locations,
                band_count_x,
                band_count_y,
                self.scratch_band_entries.split_off(0),
                &mut self.band_scratch,
            );
            self.scratch_band_entries = band_data.entries;

            let (band_chunks, _) = self.scratch_band_entries.as_chunks::<4>();
            let band_entries_packed: Vec<i32> = band_chunks
                .iter()
                .flat_map(|c| [pack_i16_pair(c[0], c[1]), pack_i16_pair(c[2], c[3])])
                .collect();

            let bt = band_data.band_transform;
            // Sub-glyph header: 3 packed texels (6 i32 slots).
            let header: [i32; 6] = [
                // Texel 0: band_max (packed i16 pair) + padding
                pack_i16_pair(
                    band_count_x.saturating_sub(1) as i16,
                    band_count_y.saturating_sub(1) as i16,
                ),
                0, // padding
                // Texels 1-2: band_transform as raw i32 (bitcast f32)
                f32::to_bits(bt[0]) as i32,
                f32::to_bits(bt[1]) as i32,
                f32::to_bits(bt[2]) as i32,
                f32::to_bits(bt[3]) as i32,
            ];

            sub_blobs.push(SubGlyphBlob {
                header,
                band_entries_packed,
                curve_texels,
            });
        }

        // Phase 2: compute sub-glyph offsets within the blob.
        // Blob layout: [commands (2 texels each)] [sub0: header(3) + bands + curves] [sub1: ...]
        let mut offset = cmd_texel_count;
        for (i, blob) in sub_blobs.iter().enumerate() {
            v1.sub_glyphs[i].blob_offset = offset;
            // header(3 texels) + bands (already in texel units) + curves
            let band_texels = u32::try_from(blob.band_entries_packed.len())
                .map_err(|_| Admission::Unsupported)?
                / 2;
            let curve_texels =
                u32::try_from(blob.curve_texels.len()).map_err(|_| Admission::Unsupported)?;
            offset = offset
                .checked_add(3)
                .and_then(|value| value.checked_add(band_texels))
                .and_then(|value| value.checked_add(curve_texels))
                .ok_or(Admission::Unsupported)?;
        }
        let total_blob_size = offset;

        // Phase 3: fixup command sub-glyph indices → command-payload-relative offsets.
        for cmd in &mut v1.commands {
            let opcode = cmd[0];
            if opcode == crate::outline::CMD_DRAW_SOLID
                || opcode == crate::outline::CMD_DRAW_GRADIENT
            {
                let sub_idx = cmd[1] as usize;
                if sub_idx < v1.sub_glyphs.len() {
                    cmd[1] = i32::try_from(v1.sub_glyphs[sub_idx].blob_offset)
                        .map_err(|_| Admission::Unsupported)?;
                }
            }
        }

        // Phase 4: validate capacity and append to CPU storage.
        let glyph_offset = self.buffer_cursor;
        let total_size = GLYPH_HEADER_TEXELS
            .checked_add(total_blob_size)
            .ok_or(Admission::Unsupported)?;
        let new_end = self.checked_buffer_end(total_size)?;

        self.buffer_data
            .extend_from_slice(&encode_glyph_header(union_bounds, [0.0; 4], 0, 0));
        // Append commands: each [i32; 4] command → 4 raw i32 values (2 packed texels)
        for cmd in &v1.commands {
            self.buffer_data.extend_from_slice(cmd);
        }
        // Append sub-glyph blobs
        for blob in &sub_blobs {
            self.buffer_data.extend_from_slice(&blob.header);
            self.buffer_data
                .extend_from_slice(&blob.band_entries_packed);
            // Pack curve texels
            for v in &blob.curve_texels {
                self.buffer_data
                    .push(pack_i16_pair(v[0] as i16, v[1] as i16));
                self.buffer_data
                    .push(pack_i16_pair(v[2] as i16, v[3] as i16));
            }
        }

        self.buffer_cursor = new_end;

        let entry = ColorV1GlyphEntry {
            glyph_offset,
            cmd_texel_count,
            bounds: union_bounds,
            units_per_em,
        };
        self.resident_blobs.insert(
            key.clone(),
            ResidentBlob {
                start_texel: glyph_offset,
                texel_len: total_size,
                kind: BlobKind::ColorV1 {
                    bounds: union_bounds,
                    units_per_em,
                    cmd_texel_count,
                },
            },
        );
        Ok(entry)
    }

    fn commit_color_v0(
        &mut self,
        key: &OutlineKey,
        layers: &[(Option<crate::prep::PreparedMono>, [f32; 4], bool)],
        units_per_em: f32,
    ) -> Result<ColorGlyphEntry, Admission> {
        if layers.iter().any(|(prepared, _, _)| {
            prepared
                .as_ref()
                .is_some_and(|prepared| prepared.blob_size > 65535)
        }) {
            return Err(Admission::Unsupported);
        }
        let total = layers
            .iter()
            .try_fold(0_u32, |size, (prepared, _, _)| {
                prepared.as_ref().map_or(Some(size), |prepared| {
                    GLYPH_HEADER_TEXELS
                        .checked_add(prepared.blob_size)
                        .and_then(|part| size.checked_add(part))
                })
            })
            .ok_or(Admission::Unsupported)?;
        if total == 0 {
            return Err(Admission::Unsupported);
        }
        let new_end = self.checked_buffer_end(total)?;
        let start = self.buffer_cursor;
        let mut cached_layers = Vec::with_capacity(layers.len());
        let mut installed_layers = Vec::with_capacity(layers.len());
        for (prepared, color, use_foreground) in layers {
            if let Some(prepared) = prepared {
                let relative = self.buffer_cursor - start;
                self.buffer_data.extend_from_slice(&encode_glyph_header(
                    prepared.bounds,
                    prepared.band_transform,
                    prepared.band_count_x.saturating_sub(1),
                    prepared.band_count_y.saturating_sub(1),
                ));
                self.buffer_data.extend_from_slice(&prepared.blob_data);
                self.buffer_cursor += GLYPH_HEADER_TEXELS + prepared.blob_size;
                cached_layers.push(CachedColorLayer {
                    offset: Some(relative),
                    bounds: prepared.bounds,
                    color: *color,
                    use_foreground: *use_foreground,
                });
                installed_layers.push(ColorGlyphLayer {
                    entry: GlyphEntry::new(start + relative, prepared.bounds, units_per_em),
                    color: *color,
                    use_foreground: *use_foreground,
                });
            } else {
                cached_layers.push(CachedColorLayer {
                    offset: None,
                    bounds: [0.0; 4],
                    color: *color,
                    use_foreground: *use_foreground,
                });
                installed_layers.push(ColorGlyphLayer {
                    entry: crate::glyph::NON_VECTOR_GLYPH,
                    color: *color,
                    use_foreground: *use_foreground,
                });
            }
        }
        self.buffer_cursor = new_end;
        let kind = BlobKind::ColorV0 {
            units_per_em,
            layers: cached_layers.into_boxed_slice(),
        };
        self.resident_blobs.insert(
            key.clone(),
            ResidentBlob {
                start_texel: start,
                texel_len: total,
                kind,
            },
        );
        Ok(ColorGlyphEntry {
            layers: installed_layers,
            units_per_em,
        })
    }
}

enum ColdSource {
    Resident(ResidentBlob, u64),
    Cached(CachedBlob),
}

fn span(image: &[i32], offset: u32, len: u32) -> &[i32] {
    let start = offset as usize * 2;
    &image[start..start + len as usize * 2]
}

pub(crate) fn relocation_bytes(kind: &BlobKind) -> usize {
    match kind {
        BlobKind::ColorV0 { layers, .. } => std::mem::size_of_val(layers.as_ref()),
        _ => 0,
    }
}

fn entry_at(start: u32, kind: &BlobKind) -> Resolved {
    match kind {
        BlobKind::Mono {
            bounds,
            units_per_em,
        } => Resolved::Mono(GlyphEntry::new(start, *bounds, *units_per_em)),
        BlobKind::ColorV1 {
            bounds,
            units_per_em,
            cmd_texel_count,
        } => Resolved::Color(ColorEntry::Commands(ColorV1GlyphEntry {
            glyph_offset: start,
            bounds: *bounds,
            units_per_em: *units_per_em,
            cmd_texel_count: *cmd_texel_count,
        })),
        BlobKind::ColorV0 {
            units_per_em,
            layers,
        } => Resolved::Color(ColorEntry::Layers(ColorGlyphEntry {
            units_per_em: *units_per_em,
            layers: layers
                .iter()
                .map(|layer| ColorGlyphLayer {
                    entry: layer
                        .offset
                        .map_or(crate::glyph::NON_VECTOR_GLYPH, |offset| {
                            GlyphEntry::new(start + offset, layer.bounds, *units_per_em)
                        }),
                    color: layer.color,
                    use_foreground: layer.use_foreground,
                })
                .collect(),
        })),
    }
}

/// Determine the band count for a glyph based on its curve complexity.
/// Matches harfbuzz: 1:1 up to a cap of 16 bands.
fn band_count_for_curves(num_curves: usize) -> u32 {
    (num_curves as u32).clamp(1, 16)
}

/// Encode a universal 5-texel glyph header. Float values retain their exact
/// bits because the vertex shader reads these raw i32 slots and bitcasts them.
fn encode_glyph_header(
    bounds: [f32; 4],
    band_transform: [f32; 4],
    band_max_x: u32,
    band_max_y: u32,
) -> [i32; 10] {
    [
        bounds[0].to_bits() as i32,
        bounds[1].to_bits() as i32,
        bounds[2].to_bits() as i32,
        bounds[3].to_bits() as i32,
        band_transform[0].to_bits() as i32,
        band_transform[1].to_bits() as i32,
        band_transform[2].to_bits() as i32,
        band_transform[3].to_bits() as i32,
        pack_i16_pair(band_max_x as i16, band_max_y as i16),
        0,
    ]
}

/// Pack two i16 values into a single i32.
/// Layout: low 16 bits = first value, high 16 bits = second value.
/// Matches the shader's `unpack_lo/unpack_hi` extraction.
fn pack_i16_pair(a: i16, b: i16) -> i32 {
    (a as u16 as u32 | ((b as u16 as u32) << 16)) as i32
}

#[cfg(test)]
mod tests {
    use super::*;
    use skrifa::{FontRef, MetadataProvider};

    #[test]
    fn glyph_header_preserves_float_bits_and_packs_maxima() {
        let header = encode_glyph_header(
            [-0.0, f32::NAN, 3.5, -4.25],
            [1.0, -2.0, 0.25, f32::INFINITY],
            12,
            255,
        );
        assert_eq!(header[0] as u32, (-0.0f32).to_bits());
        assert_eq!(header[1] as u32, f32::NAN.to_bits());
        assert_eq!(header[2] as u32, 3.5f32.to_bits());
        assert_eq!(header[3] as u32, (-4.25f32).to_bits());
        assert_eq!(header[4] as u32, 1.0f32.to_bits());
        assert_eq!(header[5] as u32, (-2.0f32).to_bits());
        assert_eq!(header[6] as u32, 0.25f32.to_bits());
        assert_eq!(header[7] as u32, f32::INFINITY.to_bits());
        assert_eq!(header[8] as u32, 12 | (255 << 16));
        assert_eq!(header[9], 0);
    }
    #[test]
    fn atlas_capacity_rejects_limit_misses() {
        let mut atlas = Atlas::<()>::new(800);
        atlas.buffer_cursor = 100;
        assert_eq!(atlas.checked_buffer_end(1), Err(Admission::Overflow));
        assert_eq!(atlas.shortfall, Some(1));
        assert_eq!(atlas.checked_buffer_end(u32::MAX), Err(Admission::Overflow));
        assert_eq!(atlas.buffer_cursor, 100);
    }

    #[test]
    fn overflow_retries_after_compaction_and_relocates_only_emitted_supplements() {
        let bytes: &[u8] = include_bytes!("../../../examples/fonts/InterVariable.ttf");
        let font = FontRef::new(bytes).expect("fixture face");
        let key = |character| {
            let id = font.charmap().map(character).expect("fixture glyph");
            OutlineKey::new(FontKey(0), id.to_u32(), Default::default(), false).expect("glyph key")
        };
        let (a, b) = (key('A'), key('B'));
        let mut probe = Atlas::<u32>::new(1 << 20);
        probe
            .register_font(FontKey(0), Arc::new(bytes), 0)
            .expect("font");
        probe.begin_frame();
        assert!(matches!(probe.resolve(&a), Resolved::Mono(_)));
        let a_bytes = probe.checkpoint().used_bytes;
        assert!(matches!(probe.resolve(&b), Resolved::Mono(_)));
        let b_bytes = probe.checkpoint().used_bytes - a_bytes;

        let mut atlas = Atlas::<u32>::new(a_bytes + b_bytes + 16);
        atlas
            .register_font(FontKey(0), Arc::new(bytes), 0)
            .expect("font");
        atlas.begin_frame();
        assert!(matches!(atlas.resolve(&a), Resolved::Mono(_)));
        assert!(matches!(atlas.resolve(&b), Resolved::Mono(_)));
        let owner = atlas.mono_owner(&b).expect("mono owner");
        let keep = SupplementKind(0);
        let discard = SupplementKind(1);
        atlas
            .attach_supplement(&owner, keep, &[0, 0], &[0], 1)
            .expect("supplement");
        atlas
            .attach_supplement(&owner, discard, &[0, 0], &[0], 1)
            .expect("supplement");
        atlas.seal();

        atlas.begin_frame();
        assert!(atlas.use_supplement(&owner, keep).is_some());
        assert_eq!(
            atlas
                .attach_supplement(&owner, keep, &[0; 4], &[0], 2)
                .expect_err("replacement exceeds budget"),
            SupplementError::Overflow
        );
        assert_eq!(
            atlas
                .supplement(&owner, keep)
                .expect("old supplement")
                .capacity,
            1
        );
        atlas.seal();
        assert!(atlas.compact_if_needed());
        atlas.begin_frame();
        assert!(atlas.supplement(&owner, discard).is_none());
        let offset = atlas
            .supplement(&owner, keep)
            .expect("kept supplement")
            .offset;
        let image: &[i32] = bytemuck::cast_slice(atlas.checkpoint().image);
        assert_eq!(image[offset as usize * 2], 0);
        assert!(matches!(atlas.resolve(&a), Resolved::Mono(_)));
        assert_eq!(atlas.blob_cache_stats().hits, 1);
    }
}
