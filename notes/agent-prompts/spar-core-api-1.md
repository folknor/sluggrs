You are a sparring partner on an architecture decision in sluggrs (this repo, a
GPU Slug-algorithm text renderer). Read-only: reason and inspect, do not edit.
Your job is to find what is WRONG with the position below - correctness gaps,
broken invariants, cases a design mishandles, callers I missed - and to argue
for a rival shape if you think it is better. Do not approve; attack.

## The frame (settled, do not relitigate)

- Pre-1.0. Breaking public and internal API is acceptable. Aggressive internal
  rewrites are welcome if the payoff is real.
- Minimal change, incremental migration, staging, "measure first", and
  preserving existing structure or abstractions are NOT values here. Do not
  argue for something smaller because it is smaller. Argue correctness.
- Unlimited engineering time.

## The problem

sluggrs today has one consumer, an iced fork (`repos/iced`, see
`wgpu/src/text.rs`), through a cryoglyph-shaped API:
`TextRenderer::prepare(&Device, &Queue, &mut CommandEncoder, &mut FontSystem,
&mut TextAtlas, &Viewport, TextArea..., &mut SwashCache)` + `render(&TextAtlas,
&Viewport, &mut RenderPass)`. TextArea carries a `cosmic_text::Buffer`.

A second consumer is coming: GPUI v0.3.0 (`research/gpui`). Its request is
`/home/folk/Programs/gpui/docs/sluggrs-integration.md` - read it in full. In
short: GPUI paints glyphs one by one (`FontId`, `GlyphId`, origin, size,
color, content-mask clip), never has cosmic-text types, records its own render
pass with z-ordered batches, replays cached scene primitives across frames,
and wants a glyph-level API: caller-owned font keys, a cosmic-free glyph key,
resolve/flush without a renderer-owned pass, per-instance clip rects, stable
offsets within a frame.

Hard version constraints (not negotiable):
- iced fork: wgpu 30 and cosmic-text from git `hecrj/cosmic-text` rev
  6adc236. It cannot move; it tracks upstream iced.
- GPUI v0.3.0: wgpu 31.0.1. Its Linux text system uses crates.io cosmic-text
  0.19 privately; none of it crosses into the glyph API.
- wgpu types (Device, RenderPass, TextureFormat...) differ between 30 and 31,
  so any sluggrs type or fn signature mentioning wgpu binds to one major.
- An experiment pointing sluggrs at wgpu 31 + crates cosmic-text 0.19 failed
  only on three `TextureDescriptor` sites missing the new
  `texture_binding_view_dimension` field; nothing else broke in the library.

Facts I established in the code (verify any you rely on):
- Cosmic-text-free already: `outline.rs` (skrifa extraction, COLR info),
  `prep.rs`, `prepare.rs`, `band.rs`, `border.rs`, `blob_cache.rs`.
- Cosmic-coupled: `glyph_cache.rs` (`GlyphKey` = fontdb::ID + weight +
  CacheKeyFlags), `text_atlas.rs` (`resolve_glyph` gets bytes via
  `FontSystem::get_font`, owns a SwashCache and the raster fallback state),
  `text_renderer.rs` (walks Buffer layout runs), `types.rs` (TextArea,
  decorations use cosmic Color), `raster_text.rs` (swash raster fallback).
- The atlas is ONE storage buffer of packed i32 (`@group(1) var<storage, read>
  atlas`), read in BOTH the vertex shader (glyph header) and fragment shader.
  CPU keeps `buffer_data: Vec<i32>`; `flush_uploads` grows the GPU buffer
  (new buffer + new bind group, full re-upload from cursor 0) and
  `write_buffer`s the dirty tail. Offsets survive growth. Only `trim()`
  compacts (moves offsets, bumps `generation`), and trim also advances the
  frame epoch.
- Glyph kinds: mono vector (one instance), COLRv0 (several layer instances,
  each with its own color or "use foreground"), COLRv1 (ONE instance; the
  fragment shader interprets a command list, `cmd_texel_count != 0`), and
  non-vector (bitmap/emoji -> raster fallback).
- `GlyphInstance` is 48 bytes: screen_rect, color, glyph_offset,
  cmd_texel_count, depth, ppem. Group 0 is a `Params` uniform (screen_size,
  scroll_offset, flags: bit0 MSAA+stem darkening, bit1 web/linear color mode).
  Output is premultiplied alpha. There is no per-pixel clip today; TextBounds
  only culls whole glyphs.
- Decorations (outline/ring/shadow/blurred shadow, `border.rs`,
  `border_shader.wgsl`, `blur.rs`) hang off the same atlas (border blobs keyed
  by GlyphKey) and are an iced-facing feature; GPUI did not ask for them.

## Candidate shapes

A. One crate, mutually exclusive features `iced` / `gpui`. Each selects a wgpu
   major via renamed optional deps (`wgpu30`, `wgpu31`) aliased at the crate
   root with `extern crate ... as wgpu`; `iced` also pulls cosmic-text and the
   cryoglyph adapter. A glyph-level core with wgpu-owning helpers (atlas
   buffer, bind group, pipeline builder) is shared source compiled against
   whichever wgpu is on. compile_error! if both or neither.
   + GPUI gets ready-made GPU helpers. - Exclusive features (Cargo warns
   against them; --all-features fails; a downstream graph that somehow enables
   both breaks); cfgs at version differences; one build can never test both.

B. Workspace: `sluggrs-core` (no wgpu, no cosmic), plus the wgpu glue compiled
   twice into `sluggrs-wgpu30` / `sluggrs-wgpu31` (shared source via `#[path]`
   or include), plus the iced adapter on the wgpu30 one.
   + No exclusive features, both buildable together. - Duplicated compilation
   units by include trickery; cfgs still at version differences.

C. (MY POSITION) sluggrs's core becomes wgpu-free AND cosmic-free: it owns the
   font registry (`register_font(FontKey, Arc<bytes>, face_index)`), the
   `OutlineKey`-keyed glyph cache and LRU, outline/band/blob preparation, the
   CPU atlas image, compaction, and instance construction (including COLRv0
   layer expansion and a 64-byte instance with a clip rect checked in the
   fragment shader). It exposes the GPU contract as DATA, not wgpu objects:
   the WGSL source(s) and entry points, the Pod instance type and its
   attribute offsets/formats, the `Params` uniform layout, the required
   capacity and the dirty byte range to upload each frame, an atlas identity
   that changes when the host must recreate its buffer/bind group (growth or
   compaction), and the capability requirement (storage buffers readable in
   vertex and fragment stages) as a documented check the host performs.
   The host owns every wgpu object. The current iced API (TextRenderer,
   TextArea, raster fallback, decorations, blur) stays in sluggrs behind an
   `iced` feature that adds wgpu 30 + the hecrj cosmic-text, reimplemented on
   the core: cosmic glyphs map to OutlineKeys (fontdb::ID+weight -> FontKey
   registered on first sight from FontSystem bytes; FAKE_ITALIC ->
   synthetic_italic; weight -> wght variation). GPUI depends on sluggrs with
   no features and builds its own buffer/pipeline with wgpu 31 inside its own
   batching.
   Why I prefer C: it removes the version problem instead of managing it -
   sluggrs's core never names wgpu, so there is no exclusivity and no cfg at
   all; the only wgpu-binding code is the iced adapter, which is wgpu 30 only.
   It also matches what GPUI actually wants (it owns the pass, the z-order and
   the instance buffer). Cost I accept: GPUI writes ~a pipeline + buffer of
   glue itself, and the GPU contract becomes a documented ABI that hosts must
   honor (bind group indices, instance layout).

## What I want from you

Find the flaws in C, or argue A or B (or a D) is correct. Specifically probe:
1. Can a wgpu-free core really express everything a host needs, correctly?
   E.g. the atlas growth/compaction handoff (when must the host recreate its
   buffer; is "full re-upload after growth" expressible as a dirty range),
   frame-scoped offset validity for GPUI's draw-time resolve, COLRv0 layer
   expansion order, the decorations' dependence on atlas internals.
2. Does moving the font registry into sluggrs (FontKey + bytes) break anything
   iced relies on today (variable fonts, weights, face indices, fallback)?
3. Is a fragment-shader clip with a 64-byte instance correct for iced and
   GPUI (scroll offset, half-pixel dilation, MSAA sample positions, the
   border/ring/shadow pipelines that reuse GlyphInstance)?
4. Anything else that makes C wrong.

Answer with concrete file/line evidence.
