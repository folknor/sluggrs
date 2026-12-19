# sluggrs core API redesign

Status: design settled with the codex sparring partner (no remaining
correctness disagreement). Transient note; the settled contract moves to
`reference/` when implemented.

Goal: serve GPUI v0.3.0's glyph-level request
(`/home/folk/Programs/gpui/docs/sluggrs-integration.md`) and the iced fork
(wgpu 30, hecrj cosmic-text, cannot move) from one codebase.

## Packages

Cargo workspace:

- `sluggrs` - the core. No wgpu, no cosmic-text. skrifa, bytemuck, rustc-hash,
  log, hotpath. Owns fonts, glyph preparation, the CPU atlas image, the
  frame protocol, instance construction, the WGSL and the documented GPU ABI.
- `sluggrs-iced` - the iced adapter. wgpu 30 + hecrj cosmic-text. Today's
  `TextRenderer` / `TextAtlas` / `TextArea` / `Viewport` / `Cache` API,
  the swash raster fallback, decorations (border prep, border shader,
  ring, shadow, blur), and the wgpu objects. The iced fork depends on this.

GPUI depends on `sluggrs` only and owns every GPU object with its wgpu 31.

## Fonts

- `FontKey(u64)`: caller-chosen, scoped to one `Atlas`.
- `Atlas::register_font(key, data: Arc<dyn AsRef<[u8]> + Send + Sync>,
  face_index: u32) -> Result<(), FontError>`. Idempotent for identical
  (bytes pointer/len, face_index); conflicting re-registration is an error;
  replacement uses a fresh key. units_per_em and COLR presence read once.
  The bytes must be stable for the registration's lifetime (every
  `as_ref()` returns the same contents); cached metadata and outlines rely
  on it. Documented requirement on the caller.
- `OutlineKey { font: FontKey, glyph_id: u16, variations: VariationKey,
  synthetic_italic: bool }`, built only through checked constructors:
  `OutlineKey::new(font, glyph_id: u32, ...) -> Option<Self>` rejects ids
  wider than u16 before `resolve` (GPUI routes those to raster).
  `VariationKey::new(&[(Tag, f32)]) -> Result<Self, VariationError>`: sorted
  by tag, exactly one coordinate per axis tag (duplicates are an error),
  values converted to 16.16 with rounding; non-finite or out-of-range values
  are an error. Empty for static faces. GPUI must supply the face's resolved
  variation settings or send the glyph to raster.
- iced adapter: registers the resolved face per shaped glyph, keyed
  (fontdb::ID, weight) -> FontKey, fallback faces included, wrapping the
  cosmic `Font` as the byte owner; weight -> `wght` variation when the
  registered face has that axis, otherwise an empty variation key;
  FAKE_ITALIC -> synthetic_italic. The swash fallback keeps the cosmic
  physical cache key.

## Atlas and frame protocol

- `Atlas::new(max_bytes)`: the host derives max_bytes from
  min(max_buffer_size, max_storage_buffer_binding_size).
- `begin_frame()` advances the usage epoch. Layout is frozen from
  `begin_frame` to `seal`.
- `resolve(&OutlineKey) -> Resolved` during an open frame:
  `Mono(GlyphEntry) | Color(ColorEntry) | NotVector | Overflow`.
  Resident hits are a hash lookup. A miss restores from the cold cache or
  extracts and appends. `Overflow` is returned before admitting a glyph that
  cannot fit, so the host can route it to raster.
- `Overflow` is transient: it is never cached, so the same key resolves
  again (and may succeed) in a later frame.
- `seal() -> SealedFrame<'_> { atlas_id, layout_revision, used_bytes,
  image: &[u8] }`. A view BORROWING the atlas: the borrow ends before the
  next `begin_frame`/`compact_if_needed` (both take `&mut self`), so the host
  stages its upload while the view is alive. No snapshot copy.
- A prepared draw may bind an allocation only if the atlas id and layout
  revision match AND the allocation's uploaded prefix covers every span the
  draw references (each prepared draw records its max referenced end). A
  revision match alone does not prove upload completeness. A draw may use the
  full used prefix at prepare as a conservative bound. Hosts track, per GPU allocation, the layout revision and
  uploaded prefix; a fresh allocation or a changed revision uploads from 0.
  A layout revision change (compaction) or a capacity increase beyond the
  allocation requires a fresh allocation; the old one lives until the host
  drops it after its last submission. Same-allocation uploads are
  append-only past the uploaded prefix, serialized per allocation. The
  binding covers the allocation's usable capacity, not used_bytes.
- `compact_if_needed()` runs between frames against the just-sealed epoch;
  bumps layout_revision when it compacts; never advances the epoch. It
  retains the growth-based eligibility rule and also compacts under pressure
  when reclaimable space covers the smallest append shortfall in the epoch.
  A changing working set near the limit can trigger compaction on successive
  trims.
- iced uses the explicit frame API for the main and group atlases.
  Standalone immediate prepare keeps a borrowed checkpoint per renderer
  until trim, so callers sharing the legacy usage epoch retain their
  existing semantics. Explicit and standalone prepare use the same border
  planning and emission.
- Until core-5, a resolved color entry exposes either COLRv0 layer entries
  or a COLRv1 command span.

## Supplements (decorations)

- The core stores opaque supplemental blobs attached to a typed mono-owner
  handle, keyed (owner, kind), with declared i32 patch sites holding the
  owner's fill header offset. Patch sites validated at attach, rewritten on
  install and compaction.
- Replacement is transactional with a capacity tag; on failure the old
  supplement stays valid. Superseded spans count as resident until
  compaction.
- A supplement survives compaction only if it was looked up for emission in
  the sealed frame. Restoring a fill does not restore its supplements.
  The fill cold-cache charge includes its payload and relocation metadata.
- The adapter owns border geometry and capacity policy: a per-frame pre-pass
  aggregates every use's (ppem, radius), compares to the built blob's actual
  guarantees, then emission always looks up the current descriptor. If a Ring
  supplement cannot be admitted the fill is drawn normally and the
  decoration dropped. After a failed replacement, emission only selects the
  old descriptor for uses that fit its recorded capacities.
- Color glyphs never yield a mono-owner handle and are never decorated.
- Lookups made during capacity planning do NOT count as emission use; only
  descriptor selection for an instance that is actually emitted marks a
  supplement used.

## iced frame sequencing (sluggrs-iced)

Per atlas (iced's main atlas and every group atlas alike), per frame:

1. `begin_frame`.
2. Every renderer sharing the atlas resolves its fills into the open frame.
   A renderer whose prepared stream is reused WITHOUT prepare (iced's cached
   upload path) replays its recorded dependency list into the open frame:
   fill keys and the (owner, kind) supplement REQUIREMENTS it needs - never
   concrete descriptor offsets. If the atlas compacted since the stream was
   built, the stream is invalid and the renderer must prepare again (render
   returns `RemovedFromAtlas` until it does, as today).
3. Border pre-pass across all renderers of the atlas, cached and fresh
   alike: aggregate requirements, admit replacements transactionally.
4. Descriptor selection AFTER the pre-pass, for every stream including
   cached ones: each decorated instance takes the current (owner, kind)
   descriptor, and its border instances are rebuilt (cached streams cache
   fill instances only, as the direct-hit path already rebuilds border
   instances today). Only these final selections mark supplements used, so
   a superseded descriptor is never selected for a new draw and is
   reclaimable at compaction. An earlier sealed draw may still use its
   original descriptor: the old span stays intact within the layout
   revision, and the host keeps the allocation it references alive.
5. `seal`, upload per the allocation rules.
6. Each renderer encodes its pending blur masks (they read the uploaded
   atlas).
7. Draw, then trim the sealed epoch before beginning the next frame. Replay
   retries any overflowed keys so pressure can trigger compaction even
   in a frame where the host reused every stream.

## Glyph kinds and instances

- Every vector glyph is exactly one instance.
- Mono: the existing fill path.
- Color: COLRv0 and COLRv1 share one command blob format. COLRv0 layers are
  extracted with the resolved face and variation location, sheared per
  outline for synthetic italic, and encoded as ordered `DRAW_SOLID`
  commands; union bounds computed after shear. Missing layer outlines are
  skipped (today's behavior); zero drawable layers -> `NotVector`.
- Admission validation replaces the shader's silent 64-command cut: command
  count and stack depth are validated at upload against explicit limits
  (separate limits for flat v0 programs and general v1); a program over
  limit is `NotVector`. The shader runs to the validated command end.
- Semantic validation too: the encoder rejects (-> `NotVector`) any COLRv1
  paint graph it cannot represent faithfully - clip boxes, nested or
  multiple simultaneous clips (today it keeps one clip glyph and drops clip
  boxes), unsupported composite modes, unsupported paint types. Before
  publishing a blob it validates balanced push/pop, recognized opcodes and
  modes, and that every payload offset and span lies inside the blob.
- Unit: `cmd_texels` is the encoded size of the whole command program in
  PACKED atlas texels. An instruction is a 2-texel opcode header plus its
  payload (a gradient carries an inverse transform, gradient parameters and
  a variable-length stop array inside the span). The field is named for its
  unit in Rust and WGSL.
- The validator walks complete instructions and must end exactly at
  `cmd_texels`. Limits are separate: instruction count, stack depth, stops
  per gradient, and total encoded program size (bounding fragment work).
- Atlas pressure during color upload is `Overflow`, never folded into
  `NotVector`.
- Coverage policy for color: Params bit 0 (SMALL_SIZE_AA) enables the 4-tap
  supersample blend below 16 ppem for mono and color alike; stem darkening
  is mono-only and also gated by bit 0. For color the filtering is
  PER LAYER: each DRAW's coverage is supersampled and blended by ppem first,
  then composited source-over in command order - the closer match to the
  old COLRv0 draw sequence. Glyph opacity is still one final multiply.

## GlyphInstance (64 bytes)

screen_rect [f32;4], color [f32;4], glyph_offset u32, cmd_texels u32,
depth f32, ppem f32, clip [f32;4]. ABI test kept.

- Clip: final framebuffer pixels, tested at the fragment center after
  `fwidth`, before the color branch, gating all software taps together.
  "Unbounded" = [-inf, -inf, inf, inf]. iced instances are unbounded;
  iced's `TextBounds` keeps its cull-only meaning and iced's scissor.
  Border/ring instances carry the same clip as their fill.
- `glyph_instance(entry, baseline_origin, ppem, color, clip, depth)` builds
  one instance without GPU access.

## Color contract

- One working RGB space per pipeline: the space in which the pipeline blends
  (linear for an sRGB attachment or deliberate linear blending; sRGB-space
  for deliberate sRGB-space blending on a unorm target).
- The host supplies the instance (foreground) RGB already in the working
  space, straight alpha.
- Palette colors and gradient stops are sRGB-encoded in the font. Params flag
  `DECODE_PALETTE` decodes them with the exact sRGB EOTF into a linear
  working space; without it they pass through (sRGB working space).
- Gradient interpolation and the command stack composite in the working
  space, after paint decoding.
- Foreground paint (palette index 0xFFFF, including gradient stops) uses the
  instance RGB with the paint's own alpha. Palette RGB stays straight until
  coverage and paint alpha are applied (fixes today's v0 brush-alpha-on-RGB).
- Instance alpha is glyph-wide opacity: one final multiply of the completed
  premultiplied composite, all four channels, for mono and color alike.
- Output is premultiplied; hosts must use premultiplied blend factors.
- iced adapter mapping is a COMPATIBILITY mapping, not an instance of the
  working-space rule. iced picks the ColorMode (Accurate with gamma
  correction / sRGB attachment, Web with web-colors) and its compositor may
  fall back to another attachment format; the adapter follows iced's
  ColorMode and never inspects the format.
  - Accurate: foreground numbers pass through exactly as today (cosmic RGBA8
    / 255) and palette passes through undecoded - both deliberate
    compatibility exceptions preserving today's pixels.
  - Web: the adapter decodes every color it supplies on the CPU with the
    exact sRGB EOTF - fill foreground, Ring/border paint, shadow and blur
    composite colors, raster vertex colors - and sets DECODE_PALETTE.
    The border shader's own bit-1 decode of fill and ring RGB is removed
    (it would decode twice). Raster fallback: mask glyphs use coverage times
    the adapter-supplied (already decoded) paint, no bitmap decode. Color
    bitmaps keep exactly today's representation - an Rgba8UnormSrgb texture
    whose upload stores premultiplied texels and whose sampling hardware
    decodes - with no shader-side decode added (decoding again would
    double-decode premultiplied data).
  Intended pixel changes vs today, re-approved in the visual snapshots:
  Web mode uses the exact EOTF instead of pow(2.2) and decodes COLRv1
  palette (today undecoded); color glyphs gain the small-size supersample;
  COLRv1 foreground now uses the instance color (today white); COLRv0
  overlapping layers fade once.
- GPUI: sprite path passes HSL->RGB numbers straight with no decode, so
  GPUI uses sRGB working space, DECODE_PALETTE off, foreground numbers as
  GPUI's sprite shader computes them, and premultiplied blend.

## GPU ABI (documented data, no wgpu types)

- WGSL source(s) and entry points (`vs_main`, `fs_main`), triangle strip,
  4 vertices per instance, instance step mode.
- Instance attribute table: offsets and formats.
- Group 0 binding 0: `Params` uniform {screen_size, scroll_offset, flags},
  vertex + fragment visibility. flags: bit0 SMALL_SIZE_AA (supersample for
  mono and color, stem darkening for mono), bit1 DECODE_PALETTE.
- Group 1 binding 0: read-only storage buffer, vertex + fragment.
- Capability: storage buffers readable in vertex and fragment stages; the
  host checks and otherwise uses raster.
- Blend: premultiplied alpha. Sample count: any; the shader is
  sample-count agnostic.

## GPUI requirements handed back

- Resolve and lower in a pass before batching and upload; route
  `NotVector` / `Overflow` to sprites; choose vector/raster tie order at
  equal scene order explicitly; carry enough of the paint request in the
  replayable primitive to take either path.
- Seal once per frame after all resolves, then upload per the allocation
  rules, then draw.

## Implementation items

Worked in order, one implementer each, one green commit each. Remove an
item's entry here once it lands; delete this document when the last lands
(its settled contract having moved to `reference/` in core-6).

- **core-4 Instance and color contract.** 64-byte GlyphInstance with clip,
  the Params flags, COLRv1 foreground and opacity fix, border shader decode
  removal, iced compatibility mapping; visual snapshots re-approved.
  Also: an optional coverage contrast/gamma step for GPUI parity. GPUI's
  grayscale glyph path runs coverage through
  `apply_contrast_and_gamma_correction` with `GammaParams` (gamma ratios,
  enhanced contrast that responds to light-on-dark text) in
  `research/gpui/crates/gpui_renderer_wgpu/src/shaders.wgsl`; without it
  Slug text looks lighter and thinner than GPUI's raster text. The step acts
  on coverage inside `fs_main`, so a host cannot apply it from outside. Off
  by default, so iced's pixels are unchanged.
- **core-5 COLR unification.** COLRv0 as command blobs, admission and
  semantic validation, cmd_texels ABI, per-layer supersampling; snapshots
  re-approved.
- **core-6 GPU contract and acceptance.** The contract and ABI written to
  `reference/`, the capability requirement, and the acceptance example
  below. Also a compile-time guarantee that `sluggrs::Atlas` is `Send`:
  GPUI holds it as `Arc<Mutex<sluggrs::Atlas>>` shared by window and
  renderer (`/home/folk/Programs/gpui/docs/vector-glyphs.md`), and nothing
  asserts it today.

## Acceptance

A `sluggrs` core example with no cosmic-text and its own wgpu (dev-dep):
register a font from bytes, map chars with skrifa, place with advances,
resolve, seal, upload into a buffer it owns, draw two clip rects in a pass
it owns. Plus: the iced API rebuilt on the core with the existing tests,
visual snapshots (re-approved where the color/coverage changes are
intended) and the GPU-gated suite passing.
