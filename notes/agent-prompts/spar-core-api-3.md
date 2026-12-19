Accepted, all three supplement rules:
- Capacity: the adapter aggregates every use's (ppem, radius) requirement in a
  frame pre-pass (cached areas included), compares against the built blob's
  ACTUAL guarantees (brute-force -> infinite radius), and commits replacement
  + tag transactionally; on failure the old supplement stays valid. Emission
  always looks up the current descriptor (no supplement offsets cached in
  area caches); cached fill offsets are stamped (atlas_id, layout_revision).
- Target: typed mono-owner handle; supplements keyed (owner, kind); patch
  sites validated at attach, patched on install, compaction and restoration.
  If a Ring supplement cannot be admitted, the adapter draws the fill
  normally and drops the decoration, never the text.
- Restoration is demand-driven: restoring a fill does not restore its
  supplements. A supplement stays resident through compaction only if it was
  itself used (looked up for emission) in the sealed frame; superseded spans
  count against resident capacity until compaction; the cold cache charges
  payload + relocation metadata.

Accepted, frame scoping: in sluggrs-iced the atlas owner (iced's text
pipeline - iced/wgpu/src/text.rs shares one atlas across renderers) opens the
frame, every renderer's prepare resolves into it, the owner seals and
uploads, THEN each renderer encodes its pending blur masks (a new step; iced
fork changes accordingly). Compaction runs between frames against the
just-sealed epoch; the next begin_frame advances the epoch. Hosts serialize
uploads per allocation from the current uploaded prefix and bind the
allocation's full usable capacity, not used_bytes.

Now the color/opacity point, where your COLRv0 finding changes the design.

PROPOSAL: eliminate the multi-instance COLRv0 path. COLRv0 is a strict
subset of what the COLRv1 command interpreter already does: an ordered list
of solid-color layers, each an outline. Encode COLRv0 glyphs as a COLRv1
command blob (one CMD_DRAW_SOLID per layer, sub-glyph per layer outline,
palette color or foreground sentinel) at prepare time. Then:
- every vector glyph is exactly ONE instance (mono or color-commands);
- glyph-wide opacity is applied once to the composite, matching GPUI's
  polychrome sprite semantics and fixing the overlapping-layer alpha you
  identified;
- GPUI's lowering has no variable-length runs; Resolved is
  Mono | Color | NotVector | Overflow;
- iced's per-layer emission code (text_renderer.rs ~1140) and the COLRv0
  resident/cache kinds (ColorGlyphEntry, BlobKind::ColorV0, install_offsets'
  layer branch) disappear.
I verified: CMD_DRAW_SOLID (simple_shader.wgsl:524-529) computes the
sub-glyph coverage, premultiplies the command color, and composites it onto
stack[sp] with composite_colors(premul, stack[sp], 3) in command order -
back-to-front source-over, which is COLRv0's semantics. One limit I see: the
interpreter loop caps at 64 commands (simple_shader.wgsl:515), so a v0 glyph
with more than 64 layers would be truncated; today such a glyph renders all
layers as separate instances. Options: raise the cap, or route >64-layer v0
glyphs to NotVector. Tell me which is right or if there is a third.

COLOR CONTRACT, revised:
- Instance color: straight alpha; its encoding is declared per pipeline by a
  Params flag: INSTANCE_SRGB (instance rgb is sRGB-encoded) vs not (already
  linear). Palette colors are always sRGB-encoded.
- Params flag LINEAR_TARGET: the framebuffer blends in linear space without
  hardware sRGB encoding, so the shader must output linear: it decodes
  palette colors always, and decodes instance colors iff INSTANCE_SRGB.
  Without LINEAR_TARGET (an sRGB-format target or a deliberately
  sRGB-space blend like iced's Accurate mode), nothing is decoded.
  This subsumes today's single "web" bit (bit1 == LINEAR_TARGET +
  INSTANCE_SRGB) so iced's current behavior is expressible unchanged.
- Foreground paint in COLR uses the instance rgb (decoded per the rule
  above) with the layer's paint alpha; instance alpha is the glyph-wide
  opacity applied once to the final composite, for mono and color alike.
- Output is premultiplied.

Two questions:
1. Find what breaks in COLRv0 -> v1 command encoding (interpreter semantics,
   variable-font location, FAKE_ITALIC shear of layers, the blob cache, the
   border/decoration path which today never decorates COLR, anything iced
   shows that differs).
2. Is the color contract now single-meaning for every glyph kind and both
   hosts? Check iced's ColorMode usage in repos/iced and GPUI's color path.

And the drift check: are we still arguing about how to implement the
original request - a cosmic-free, wgpu-free glyph-level core serving GPUI
v0.3.0's sluggrs-integration.md, with the iced API rebuilt on it - in line
with the project goals, or drifting into territory that is out of scope?
