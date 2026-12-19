All three accepted and folded in:
1. Raster: no shader-side texel decode. Color bitmaps keep today's exact
   representation (Rgba8UnormSrgb, premultiplied upload, hardware decode on
   sample); mask glyphs use coverage times the adapter's already-decoded
   paint.
2. Your rule: cached streams replay (owner, kind) requirements, never
   concrete descriptors; selection happens after the atlas-wide pre-pass for
   every stream; border instances are rebuilt; only final selections mark
   use; superseded descriptors are never drawn and are reclaimable.
3. cmd_texels is the whole encoded program size; instruction = 2-texel
   header + payload; the validator walks complete instructions and ends
   exactly at cmd_texels; separate limits for instruction count, stack
   depth, stops per gradient and total encoded size.

Re-read notes/core-api-design.md once more. Anything still wrong? If not,
say plainly that you agree, and that the only remaining disagreements (if
any) are about scope or appetite rather than correctness.
