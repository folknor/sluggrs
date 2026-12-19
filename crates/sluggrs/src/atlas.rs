use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};

use rustc_hash::FxHashMap;

use crate::{
    FontError, FontKey, OutlineKey,
    blob_cache::{
        BlobCacheStats, BlobKind, CachedBlob, GlyphBlobCache, ResidentBlob, select_within_budget,
    },
    font::{Font, FontData},
    glyph::{ColorEntry, GlyphEntry},
    outline::{self, ColorProgram, GlyphOutline, extract_outline},
    prep::{PrepScratch, prepare_mono},
    prepare::apply_italic_shear,
};

const GLYPH_HEADER_TEXELS: u32 = 5;
const BYTES_PER_TEXEL: u64 = 8;
const BLOB_CACHE_BUDGET: usize = 4 * 1024 * 1024;
static NEXT_ATLAS_ID: AtomicU64 = AtomicU64::new(1);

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
        if has_colr {
            match outline::encode_color(data, face, key.glyph_id, &settings, key.synthetic_italic) {
                Ok(Some(program)) => {
                    return self.upload_color(key, program, units).map(Resolved::Color);
                }
                Err(()) => return Err(Admission::Unsupported),
                Ok(None) => {}
            }
        }
        let Some(outline) = self.outline(key) else {
            return Ok(Resolved::NotVector);
        };
        let count = band_count_for_curves(outline.curves.len());
        let Some(prepared) = prepare_mono(&outline, count, count, units, &mut self.prep_scratch)
        else {
            return Ok(Resolved::NotVector);
        };
        self.commit_mono(key, &prepared).map(Resolved::Mono)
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
                metadata.push((*epoch, std::mem::size_of_val(data)));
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
                std::mem::size_of_val(blob.data.as_ref()),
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

    /// Upload a color glyph command blob.
    ///
    /// Layout: [header] [commands...] [sub_glyph_0: header + bands + curves] [sub_glyph_1: ...] ...
    /// Sub-glyph header (3 texels): band_max (packed) + band_transform (4 raw i32).
    /// Command DRAW opcodes reference sub-glyphs by command-payload-relative
    /// texel offset (relative to the first command texel, after the header).
    ///
    /// Color commands and headers store raw i32 values (not i16-packed) since
    /// they contain bitcast f32 and packed color data that uses full i32 range.
    /// Each raw `[i32; 4]` occupies 2 packed texels (4 i32 slots).
    /// Band and curve data within sub-glyphs are i16-packed as usual.
    fn upload_color(
        &mut self,
        key: &OutlineKey,
        mut program: ColorProgram,
        units_per_em: f32,
    ) -> Result<ColorEntry, Admission> {
        let draw_sites = validate_color(&program).ok_or(Admission::Unsupported)?;
        let cmd_texels = program.commands.len() as u32 * 2;
        let mut bounds = [f32::MAX, f32::MAX, f32::MIN, f32::MIN];
        let mut sub_data = Vec::new();
        let mut offsets = Vec::with_capacity(program.outlines.len());

        for outline in &program.outlines {
            let bands = band_count_for_curves(outline.curves.len());
            let prepared =
                prepare_mono(outline, bands, bands, units_per_em, &mut self.prep_scratch)
                    .filter(|prepared| prepared.blob_size <= u16::MAX.into())
                    .ok_or(Admission::Unsupported)?;
            bounds[0] = bounds[0].min(prepared.bounds[0]);
            bounds[1] = bounds[1].min(prepared.bounds[1]);
            bounds[2] = bounds[2].max(prepared.bounds[2]);
            bounds[3] = bounds[3].max(prepared.bounds[3]);

            let offset = i32::try_from(cmd_texels as usize + sub_data.len() / 2)
                .map_err(|_| Admission::Unsupported)?;
            offsets.push(offset);
            sub_data.extend_from_slice(&[
                crate::prep::pack_i16_pair(
                    (prepared.band_count_x - 1) as i16,
                    (prepared.band_count_y - 1) as i16,
                ),
                0,
            ]);
            sub_data.extend(prepared.band_transform.map(|value| value.to_bits() as i32));
            sub_data.extend(prepared.blob_data);
        }

        for site in draw_sites {
            let header = &mut program.commands[site];
            header[1] = offsets[header[1] as usize];
        }

        let start = self.buffer_cursor;
        let total = u32::try_from(sub_data.len() / 2)
            .ok()
            .and_then(|sub_texels| sub_texels.checked_add(cmd_texels + GLYPH_HEADER_TEXELS))
            .ok_or(Admission::Unsupported)?;
        let end = self.checked_buffer_end(total)?;
        self.buffer_data
            .extend_from_slice(&encode_glyph_header(bounds, [0.0; 4], 0, 0));
        self.buffer_data
            .extend(program.commands.into_iter().flatten());
        self.buffer_data.extend(sub_data);
        self.buffer_cursor = end;

        self.resident_blobs.insert(
            key.clone(),
            ResidentBlob {
                start_texel: start,
                texel_len: total,
                kind: BlobKind::Color {
                    bounds,
                    units_per_em,
                    cmd_texels,
                },
            },
        );
        Ok(ColorEntry {
            glyph_offset: start,
            bounds,
            units_per_em,
            cmd_texels,
        })
    }
}

/// Walk complete instructions before assigning sub-outline offsets. A
/// gradient's data words can have the same values as draw opcodes.
fn validate_color(program: &ColorProgram) -> Option<Vec<usize>> {
    use outline::{CMD_DRAW_GRADIENT, CMD_DRAW_SOLID, CMD_POP_GROUP, CMD_PUSH_GROUP};

    if program.commands.len() > 2048 / 2 {
        return None;
    }
    let mut sites = Vec::new();
    let mut cursor = 0;
    let mut depth = 0;
    let mut instructions = 0;
    let limit = if program.flat { 256 } else { 64 };

    while cursor < program.commands.len() {
        instructions += 1;
        let [opcode, operand, gradient, stops] = program.commands[cursor];
        if instructions > limit || (program.flat && opcode != CMD_DRAW_SOLID) {
            return None;
        }
        let payload = match opcode {
            CMD_PUSH_GROUP if depth < 7 => {
                depth += 1;
                0
            }
            CMD_POP_GROUP if depth > 0 && outline::supported_mode(operand) => {
                depth -= 1;
                0
            }
            CMD_DRAW_SOLID | CMD_DRAW_GRADIENT => {
                if operand as usize >= program.outlines.len() {
                    return None;
                }
                sites.push(cursor);
                match (opcode, gradient, stops) {
                    (CMD_DRAW_SOLID, _, _) => 0,
                    (CMD_DRAW_GRADIENT, 0 | 2, 1..=16) => 5 + stops as usize,
                    (CMD_DRAW_GRADIENT, 1, 1..=16) => 6 + stops as usize,
                    _ => return None,
                }
            }
            _ => return None,
        };
        cursor += 1 + payload;
    }
    (cursor == program.commands.len() && depth == 0 && !sites.is_empty()).then_some(sites)
}

enum ColdSource {
    Resident(ResidentBlob, u64),
    Cached(CachedBlob),
}

fn span(image: &[i32], offset: u32, len: u32) -> &[i32] {
    let start = offset as usize * 2;
    &image[start..start + len as usize * 2]
}

fn entry_at(start: u32, kind: &BlobKind) -> Resolved {
    match kind {
        BlobKind::Mono {
            bounds,
            units_per_em,
        } => Resolved::Mono(GlyphEntry::new(start, *bounds, *units_per_em)),
        BlobKind::Color {
            bounds,
            units_per_em,
            cmd_texels,
        } => Resolved::Color(ColorEntry {
            glyph_offset: start,
            bounds: *bounds,
            units_per_em: *units_per_em,
            cmd_texels: *cmd_texels,
        }),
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
    fn color_validator_walks_instructions_and_skips_gradient_data() {
        use crate::outline::{CMD_DRAW_GRADIENT, CMD_DRAW_SOLID, CMD_POP_GROUP, CMD_PUSH_GROUP};

        let mut program = super::ColorProgram {
            commands: vec![[CMD_DRAW_GRADIENT, 0, 0, 1]],
            outlines: vec![crate::outline::GlyphOutline {
                bounds: [0.0; 4],
                curves: Vec::new(),
            }],
            flat: false,
        };
        // Payload words can look like opcodes, including an out-of-range
        // draw operand. Only instruction headers carry relocations.
        program.commands.extend([[CMD_DRAW_SOLID, 999, 0, 0]; 6]);
        program.commands.push([CMD_DRAW_SOLID, 0, 0, 0]);
        assert_eq!(super::validate_color(&program), Some(vec![0, 7]));
        program.commands[0][3] = 3;
        assert_eq!(super::validate_color(&program), None);

        program.commands = vec![[CMD_PUSH_GROUP, 0, 0, 0]; 7];
        program.commands.push([CMD_DRAW_SOLID, 0, 0, 0]);
        program.commands.extend([[CMD_POP_GROUP, 23, 0, 0]; 7]);
        assert!(super::validate_color(&program).is_some());
        program.commands[14][1] = 14;
        assert!(super::validate_color(&program).is_none());

        program.commands = vec![[CMD_DRAW_SOLID, 0, 0, 0]; 64];
        assert!(super::validate_color(&program).is_some());
        program.commands.push([CMD_DRAW_SOLID, 0, 0, 0]);
        assert!(super::validate_color(&program).is_none());
        program.flat = true;
        program.commands.resize(256, [CMD_DRAW_SOLID, 0, 0, 0]);
        assert!(super::validate_color(&program).is_some());
        program.commands.push([CMD_DRAW_SOLID, 0, 0, 0]);
        assert!(super::validate_color(&program).is_none());
    }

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
