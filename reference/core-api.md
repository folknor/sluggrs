# Sluggrs core contract

## Packages

The workspace publishes one package, `sluggrs`. Its unconditional core owns
fonts, glyph preparation, the CPU atlas image, the frame protocol, instance
construction, the WGSL and the GPU ABI. Its production dependencies with
default features disabled are skrifa, bytemuck, rustc-hash and hotpath.

The additive `wgpu` feature exposes `sluggrs::renderer`, the neutral wgpu 30
renderer. GPUI uses `sluggrs` with `default-features = false` and owns every
GPU object with its wgpu 31. A dependency graph that also enables the
renderer still exposes the same wgpu-independent core API.

The unpublished `sluggrs-cosmic` workspace member supplies the iced fork's
cosmic-text facade via a Git dependency. See the
[renderer and facade contract](wgpu-renderer.md).

## Fonts

The default `Atlas<()>` is `Send` and can be shared through a mutex.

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
- The wgpu renderer maps its host face IDs to core `FontKey` values and
  builds outline identity from each glyph's effective variations and
  synthetic italic setting. The cosmic facade derives those inputs from
  the resolved fallback face and shaping flags.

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
  again (and may succeed) in a later frame. An unregistered font returns
  uncached `NotVector`. Resolving outside an open frame panics.
- `seal() -> SealedFrame<'_> { atlas_id, layout_revision, used_bytes,
  image: &[u8] }`. A view BORROWING the atlas: the borrow ends before the
  next `begin_frame`/`compact_if_needed` (both take `&mut self`), so the host
  stages its upload while the view is alive.
- A prepared draw may bind an allocation only if the atlas id and layout
  revision match AND the allocation's uploaded prefix covers every span the
  draw references. The sealed frame's `used_bytes` is the conservative
  bound for draws built from that frame. Entries expose offsets without
  lengths, so hosts using the public entry API use the full prefix.
  Hosts track the layout revision and uploaded prefix per GPU allocation.
  A fresh allocation or a changed revision uploads from 0.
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
  trims. Growth eligibility uses the core's rounded capacity heuristic
  independently of the host's allocation policy.
- For hosts with main and group atlases, use one explicit frame per atlas.
  Standalone immediate prepare keeps a borrowed checkpoint per renderer
  until trim, so callers sharing the legacy usage epoch retain their
  existing semantics. Explicit and standalone prepare use the same border
  planning and emission.
- A resolved color entry exposes one command span for either COLR format.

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
  The fill cold-cache charge counts its packed atlas payload.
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

## Wgpu renderer frame sequencing

For each atlas using the explicit frame API:

1. `begin_frame`.
2. Every renderer sharing the atlas resolves its fills into the open frame.
   A renderer reusing a prepared stream without prepare must replay its
   recorded dependency list into the open frame:
   fill keys and the (owner, kind) supplement REQUIREMENTS it needs - never
   concrete descriptor offsets. If the atlas compacted since the stream was
   built, the stream is invalid and the renderer must prepare again (render
   returns `RemovedFromAtlas` until it does).
3. Border pre-pass across all renderers of the atlas, cached and fresh
   alike: aggregate requirements, admit replacements transactionally.
4. Descriptor selection AFTER the pre-pass, for every stream including
   cached ones: each decorated instance takes the current (owner, kind)
   descriptor, and its border instances are rebuilt (cached streams cache
   fill instances only). Only these final selections mark supplements used, so
   a superseded descriptor is never selected for a new draw and is
   reclaimable at compaction. An earlier sealed draw may still use its
   original descriptor: the old span stays intact within the layout
   revision, and the host keeps the allocation it references alive.
5. `seal`, upload per the allocation rules.
6. Encode pending raster copies in record order and each renderer's blur
   masks (they read the uploaded atlas). Submit in atlas order before
   dependent draws. Later frames can reuse copies even if a draw is skipped.
7. Draw, then trim the sealed epoch before beginning the next frame. Replay
   retries overflowed keys for pressure accounting and then requires a fresh
   prepare. Unavailable faces or raster images also require a fresh prepare.

## Glyph kinds and instances

- Every vector glyph is exactly one instance.
- Mono: the existing fill path.
- Color: COLRv0 and COLRv1 share one command blob format. COLRv0 layers are
  extracted with the resolved face and variation location, sheared per
  outline for synthetic italic, and encoded as ordered `DRAW_SOLID`
  commands; union bounds computed after shear. Missing layer outlines are
  skipped. Zero drawable layers produces `NotVector`.
- Admission validates command count and stack depth against explicit limits
  (separate limits for flat v0 programs and general v1); a program over
  limit is `NotVector`. The shader runs to the validated command end.
- Semantic validation too: the encoder rejects (-> `NotVector`) any COLRv1
  paint graph it cannot represent faithfully - explicit glyph clips, clip
  boxes unless every affected quantized outline is contained in the box
  space, unsupported composite modes and unsupported paint types. Before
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
  supersample blend below 16 ppem for mono and color alike. At 8 ppem
  and below, only the four offset taps contribute. Above 8 ppem the
  center weight rises smoothly to one at 16 ppem. With bit 0 clear,
  only the center is sampled. Stem darkening is mono-only and also
  gated by bit 0. For color the filtering is
  PER LAYER: each DRAW's coverage is supersampled and blended by ppem first,
  then composited source-over in command order. Glyph opacity is applied
  once after compositing.

### Band and coverage invariants

The index covers the packed quarter-unit control points, including maxima
on band boundaries. It covers both fused and separate multiply-add
rounding for the shader's band transform. A point queries one band per
axis, so a shared endpoint can safely appear in adjacent bands. The
root test decides which segment contributes. Both winding sums use the
same orientation before the shader combines their weighted coverage.

The vertex shader extends the screen-to-font mapping over the padding
without clamping a subpixel stem to one pixel. Padding is half a pixel
for a single sample. With small-size supersampling active below 16 ppem,
the outer samples add another third of a pixel on each side.

## GlyphInstance (64 bytes)

| Location | Byte offset | Format | Fields |
| --- | --- | --- | --- |
| 0 | 0 | Float32x4 | screen_rect (x, y, width, height) |
| 1 | 16 | Float32x4 | color (straight RGBA) |
| 2 | 32 | Uint32x2 | glyph_offset, cmd_texels |
| 3 | 40 | Float32x2 | depth, ppem |
| 4 | 48 | Float32x4 | clip (left, top, right, bottom) |

`glyph_offset` and `cmd_texels` are in packed atlas texels of eight
bytes each. `cmd_texels = 0` selects mono rendering.
Depth is clip-space z with w = 1 and must be in [0, 1].

- Clip: final framebuffer pixels, tested at the fragment center after
  `fwidth`, before the color branch, gating all software taps together.
  The rectangle is half-open, `[left, right) x [top, bottom)`. Scroll
  moves the quad while the clip stays fixed in framebuffer coordinates.
  "Unbounded" = `UNBOUNDED_CLIP` (finite bounds at -1e30 and 1e30). iced instances are unbounded;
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
  coverage and paint alpha are applied.
- Instance alpha is glyph-wide opacity: one final multiply of the completed
  premultiplied composite, all four channels, for mono and color alike.
- Output is premultiplied; hosts must use premultiplied blend factors.
- The iced adapter follows iced's ColorMode across attachment formats.
  - Accurate passes foreground numbers through as cosmic RGBA8 / 255
    and uses palette values as encoded in the font.
  - Web decodes fill foreground, ring and border paint, shadow and blur
    composite colors, and raster vertex colors on the CPU with the exact
    sRGB EOTF. It also sets DECODE_PALETTE for the font palette. The border
    shader consumes the decoded paint directly.
  - Raster masks multiply coverage by the adapter-supplied paint. In both
    modes, color bitmaps use a premultiplied Rgba8UnormSrgb texture, with
    decoding handled by texture sampling.
- GPUI: sprite path passes HSL->RGB numbers straight with no decode, so
  GPUI uses sRGB working space, DECODE_PALETTE off, foreground numbers as
  GPUI's sprite shader computes them, and premultiplied blend.

## GPU ABI (documented data, no wgpu types)

- `SIMPLE_SHADER_WGSL` and entry points (`vs_main`, `fs_main`), triangle strip,
  4 vertices per instance, instance step mode.
- Use the instance attribute table above with a 64-byte stride.
- Group 0 binding 0: the 48-byte `Params` uniform, vertex + fragment
  visibility. Screen size and scroll offset are at 0 and 8, flags at 16,
  enhanced contrast at 20, and gamma ratios at 32. Bit 0 controls
  SMALL_SIZE_AA for mono and color coverage, bit 1
  controls DECODE_PALETTE, and bit 2 enables GPUI contrast/gamma and
  replaces mono stem darkening while leaving supersampling under bit 0.
- Group 1 binding 0: read-only storage buffer (`array<i32>`), vertex +
  fragment. Upload the sealed image verbatim. The core owns its internal
  encoding.
- The host checks for one readable storage buffer in both the vertex and
  fragment stages before creating the vector pipeline. In wgpu, check
  `VERTEX_STORAGE | FRAGMENT_STORAGE` on the adapter's downlevel flags.
  The enabled device limits must permit at least one storage buffer per
  stage and provide a nonzero usable atlas budget. With wgpu 31, check the
  vertex and fragment limits as well as the common per-stage limit.
  Hosts use raster when this requirement fails. In iced, the fork owns
  adapter selection and routing before constructing `sluggrs::renderer::Cache`,
  which receives the device only.
- Blend: premultiplied alpha. Sample count: any; the shader is
  sample-count agnostic.

## GPUI integration

- Resolve and lower in a pass before batching and upload; route
  `NotVector` / `Overflow` to sprites; choose vector/raster tie order at
  equal scene order explicitly; carry enough of the paint request in the
  replayable primitive to take either path.
- Seal once per frame after all resolves, then upload per the allocation
  rules, then draw.

## Standalone acceptance

Run `brokkr run --debug core_atlas` from the workspace root. The example
uses the core with wgpu 31, maps characters and advances with skrifa,
uploads a sealed atlas into its own buffer, and renders two clipped copies
of the text. It reads the offscreen target back and checks for coverage in
both rectangles and for paint escaping either rectangle.
