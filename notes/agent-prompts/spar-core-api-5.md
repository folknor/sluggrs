All six accepted and folded into notes/core-api-design.md:
1. iced mapping is now an explicit compatibility mapping following iced's
   ColorMode (never the attachment format); Accurate passes foreground and
   palette through as today; Web decodes every adapter-supplied color on the
   CPU with the exact EOTF, sets DECODE_PALETTE, the border shader's own
   bit-1 decode is removed, and the raster shader decodes bitmap texels
   under the same flag. Intended pixel changes are listed.
2. New "iced frame sequencing" section: per atlas (main and group atlases),
   cached streams replay their dependency list (fill keys + exact supplement
   descriptors) into the open frame; compaction invalidates streams and
   forces re-prepare; planning lookups do not count as use.
3. SealedFrame borrows the atlas (borrow ends before the next &mut call);
   a draw binds an allocation only if id + revision match AND the uploaded
   prefix covers its max referenced end; Overflow is never cached.
4. COLRv1 semantic validation (clip boxes, multiple clips, modes, paint
   types -> NotVector), structural validation before publish, and the field
   renamed cmd_texels with its unit.
5. Bit 0 SMALL_SIZE_AA covers supersampling for mono and color, darkening
   mono only; color filtering is per layer, then composited, then glyph
   opacity once.
6. Stable-bytes requirement, checked OutlineKey and VariationKey
   constructors (u16 narrowing, one coordinate per tag, duplicates and
   non-finite values rejected).

Re-read the note. Is anything still wrong or contradictory? If not, say so
plainly.
