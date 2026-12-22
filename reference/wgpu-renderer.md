# Wgpu text renderer and cosmic facade

The additive `wgpu` feature provides the neutral wgpu 30 renderer at
`sluggrs::renderer`. It owns the GPU cache,
atlas, renderer, viewport, decorations and raster texture. Its input uses
`TextHost`, `TextArea` and RGBA8 `Color`. The [core contract](core-api.md)
covers the underlying atlas and frame protocol.

The production dependency on wgpu 30 disables its default features and
enables `std` and `wgsl`, matching iced's bare renderer. The host selects
GPU backends. The standalone GPU test sweep enables Vulkan explicitly.
docs.rs enables the renderer feature so the published API docs cover both
the core and renderer.

`sluggrs-cosmic` adapts cosmic-text buffers and fonts to the renderer and
provides the cryoglyph-shaped interface used by iced's `wgpu/src/text.rs`.
Its workspace package is private. The iced fork migration targets this
dependency under the local name `sluggrs`:

```toml
sluggrs = { package = "sluggrs-cosmic", git = "https://github.com/folknor/sluggrs.git", rev = "..." }
```

Before constructing a `Cache`, iced checks the adapter for both
`wgpu::DownlevelFlags::VERTEX_STORAGE` and `FRAGMENT_STORAGE`, and that the
device enables at least one storage buffer per shader stage with room for a
nonempty atlas. Otherwise it selects the raster renderer.

## Host input

An area carries placement, scale, cull bounds, default color, ordered
decorations and an optional `SourceIdentity`. Equal source ID and revision
promise identical ordered runs, glyphs, styles, metadata and layout
coordinates, including source scroll. Reusing an ID for new content requires
a new revision. The renderer retains descriptors by source ID and occurrence
within the submitted frame and compares the revision inside that slot. Area
submission order controls drawing. Anonymous areas rebuild their descriptors
on every prepare and still have ordered prepared slots.

Run top, run height, baseline and glyph positions use finite layout pixels.
Glyph y is relative to the run baseline and increases downward. Run and
glyph coverage bounds are source-relative and must conservatively include
ink from every possible rendering path, including raster bearings. Unknown
bounds keep the run or glyph eligible. A host can certify that the visibility
test yields a contiguous run range to enable an early exit. The cosmic
facade reports unknown coverage because its line metrics cannot bound every
vector and raster glyph.

A retained descriptor stays in area-local coordinates and carries metadata.
Prepare applies the current placement, viewport scroll, clipping, paint
and decoration envelope to both fresh and retained descriptors. Atlas
generation and provider stamp changes invalidate retained descriptors.
Replay and border planning use the current prepared stream and its fill,
supplement and raster dependencies. They work for anonymous areas too.

Prepare calls the depth mapper once per logical glyph that passes the
conservative coverage test, in current area, run and glyph order. Unknown
glyph coverage survives this test. The actual vector or raster quad can
still be culled. Raster placement reuses the mapped depth, and Ring, shadow
and mask draws reuse the depth of their fill. Replay keeps the stream's
already resolved depths. Vector upload reuse compares the resulting instance
streams.

## Decoration order and coverage

Each area draws its underlays before its fills. Fills follow run and glyph
order across monochrome vectors, COLR and raster fallback. Ring supplies
the fill for each covered glyph at its position in that order. COLR and
raster glyphs remain undecorated. The renderer batches adjacent compatible
fills and preserves the same ordering on replay. Depth and stencil tests
still apply.

The first decoration paints on top. The renderer walks the list in
reverse, keeping filtered and solid underlays in the same sequence.
For a Ring, the renderer selects a combined fill and border draw at the
glyph's normal position in the fill order. A valid list has at most one
Ring, first, with zero offset and zero blur. A blurred shadow also requires
zero spread.

For fill coverage `f` and outer coverage `o`, Ring assigns `f` to the fill
and `max(o - f, 0)` to the ring. It multiplies each by its paint alpha and
adds the premultiplied contributions in one fragment. Stem darkening can
raise `f` above `o`, hence the clamp. With opaque paints and `o >= f`,
drawing the ring and then the fill separately would lose `f * (o - f)`
coverage. A Solid underlay instead covers the whole outer shape. Its
combined opaque coverage is `f + o * (1 - f)`, which can exceed `o` at
narrow borders where both coverages are partial.

For a narrow, centered outline where fill and border must divide the edge
coverage, use Ring. Use Solid when the underlay should show through a
translucent fill or extend behind other glyphs in the area.

The `solid_underlay_coverage` GPU test renders isolated Inter `I V a O`
at 12, 24 and 48 ppem, with four quarter-pixel phases at each size. On an
RTX 3080 with a single-sampled BGRA8 sRGB target and opaque white paints,
the largest differences across the scene were as follows. Alpha compares
Solid with the larger of the separately rendered fill and outer coverages.
Intensity compares the encoded white-on-black result of Solid with Ring.
Both columns use 8-bit values.

| Physical spread (px) | Peak excess alpha | Peak excess sRGB intensity |
| ---: | ---: | ---: |
| 0.125 | 59 | 36 |
| 0.25 | 48 | 25 |
| 0.5 | 18 | 10 |
| 0.75 | 4 | 2 |
| 1 | 1 | 1 |
| 1.25, 1.5, 2 | 0 | 0 |

Ring matched the larger coverage at every sampled pixel. These measurements
do not establish a universal spread threshold. The fill and outer edge use
different coverage estimators.

Culling takes the largest reach in each direction. A decoration with
physical radius `r` and horizontal offset `dx` extends left by
`max(0, r - dx)` and right by `max(0, r + dx)`. The vertical rule uses
`dy`. A retained candidate still needs a separate capacity check for its
border geometry. Fill brightness affects stem darkening and therefore the
coverage used by the ring and shadow mask.

### Filtered shadows

A separable Gaussian filters a rendered area mask. This lets nearby stems
contribute to the same pixel, softens thin strokes and fills in counters
as sigma grows. A falloff based only on the nearest outline misses these
contributions. Submit the commands that build and filter the mask before
the draw that samples it, either earlier in the same command buffer or in
an earlier buffer. The renderer cannot detect a discarded command buffer.

Each composite quad has one depth. Separate masks preserve occlusion at
each glyph depth and composite in descending depth order. Overlapping
shadows from different depths blend source-over and can look darker than
one blur of the union.

A blurred shadow composites once per depth partition, split into tiles
when the mask including Gaussian support exceeds the device texture
limit. Composite rectangles meet without overlap. Source masks overlap
by the kernel margins with one more texel at internal edges for bilinear
sampling. Each tile stays on the original sampling grid. Preparation
returns `DecorationError::BlurTooLarge` if the clipped area would require
more than four tiles along either axis at the requested sigma. This bounds
allocation on devices whose texture limit is close to the kernel diameter.

## Face and raster providers

Face IDs refer to immutable font bytes and collection indices within one
atlas. The atlas allocates core `FontKey` values. Each glyph's effective
variations drive both extraction and outline identity. The renderer uses
those coordinates directly. Missing faces or unresolved effective
coordinates prevent retention and replay and are retried. Definitive
non-vector results can fall back to raster. Vector overflow remains
transient and forces fresh prepare. Replay retries failed vector appends
for atlas pressure accounting before refusing the stream.

The raster host supplies an owned glyph token, a typed image key and a bitmap
origin before bearings. The image provider is callable independently when
a key needs pixels. Its row stride is in bytes. Masks use one
linear coverage byte per pixel. Color images use sRGB-encoded premultiplied
RGBA8 compatible with the renderer's sRGB texture. A key must identify the
same pixels, dimensions, bearings and interpretation for its namespace
and generation. Empty and temporarily unavailable images are separate
results. Unavailable images force fresh prepare. With no provider stamp,
the renderer drops raster fallback glyphs.

The host records the current provider namespace and generation on the
atlas with `set_raster_stamp`. Changes invalidate raster replay and force
fresh production. Raster texture replacement also invalidates replay of
streams built against the old texture. A prepared draw owns the texture
binding used for its vertices. Viewport scroll shifts and clips the bitmap
after placement and leaves the host's subpixel quantization alone.

The renderer rounds scroll to 1/256 pixel for bitmaps and filters them
bilinearly over a transparent background. The quad covers whole pixels, so
at a fractional position it spans one more pixel per axis and the filter
alone attenuates the edges, also under MSAA. Culling uses the same extent.
The quad's pixels all go through the caller's depth and stencil state,
including those with only a partial contribution. The atlas position of a
bitmap never affects its pixels. The translation itself relies on one
renderer pixel being one framebuffer pixel. A host that scales `Resolution`
against its target gets bilinear magnification with edges cut at the quad,
and interpolation error can shift the weights of a partly clipped bitmap
thousands of pixels wide by one step. The shader reads one texel per pixel
at whole-pixel positions and four otherwise. The [performance
record](performance.md) has the measured cost.

### Bitmap placement and replay

Each renderer selects a raster pipeline for its multisample and depth/stencil
settings. The texture and packed image cache remain shared. The renderer
resolves dimensions and bearings, counts visible occurrences per key, and
tries to append new keys in first-visible order on a copy of the allocator.
After packing, it emits vertices in original paint order with the original
area, tint and depth of each occurrence. A fully resident stream skips
planning.

If any append fails, the renderer compares that partial layout with fresh
layouts at the current size and larger sizes up to the device limit. It tries
paint order, the growth trigger first, tallest first with reuse of earlier
rows, widest first with reuse of earlier columns, most occurrences first and
smallest area first. Columns transpose the allocation coordinates only.
For up to six keys, if those passes miss a full layout, the planner tries
up to 512 placements per size at corners of already placed rectangles.
It considers both doubling and the size required by each successive growth
trigger. A full grid of equal-size images with equal use counts needs no
search if it already reaches the device limit's capacity. The search can
still miss feasible layouts.

The score counts visible occurrences, then distinct visible keys, then
previously resident keys among those placed. A tie preserves the current
texture. Among fresh layouts the first best score wins, searching smaller
sizes first. When a same-size replacement would evict other keys, the
renderer grows the texture if possible so alternating streams can share it.
When the expanded allocator can fit every visible key, it retains all
existing slots, including images used only by other renderers. Otherwise
the winning layout can relocate or evict keys.

When repacking at the device limit, a complete visible layout can use
spare slots to keep other streams' images. The renderer tries old slots
in top-to-bottom, left-to-right order and copies at most one extra image
per visible key. An image kept this way must be drawn again to qualify
for another spare slot. Partial layouts reserve all space for visible work.

The renderer copies retained rectangles directly between textures, including
images already uploaded into unused append slots. Consecutive rectangles
can share a copy if they line up along a full edge with a one-pixel gutter
in both layouts. A copy can include that gutter but never crosses a wider
gap that could contain a fresh upload. A chain of replacements retains both
ends of each copy until encoding in record order, independent of renderer
finish order. Earlier draws keep their bindings. A replacement invalidates
replay against the previous generation.

Both immediate prepare and `finish_frame` encode copies on the caller's
encoder. Submit these commands in atlas order before dependent draws, even
if the current draw is skipped or has no blur. Later cache hits can depend
on these copies. Queue writes precede the copies at submission. Recording
never submits or waits on the queue.

A replacement must still beat append after any failed pixel requests.
The renderer uses remaining staging space to check reloads before
allocating a texture. As soon as the best possible score can no longer win,
it abandons the replacement. A reload that spills beyond that space can
still force an allocation before a later failure. Only installation changes
the binding and generation. A partial draw
refuses replay so a later prepare can retry.

A clipped first occurrence can defer pixels until the first visible use.
The renderer holds up to 16 MiB of deferred pixel buffers or one larger
image alone. A separate 16 MiB budget holds newly visible pixels during
planning. Both charge buffer capacity. The first image that fails to append
is held separately even if it exceeds the budget. Beyond the visible budget
the renderer can upload directly to unused append slots. Only selected
images without staged pixels or a source slot need another provider call.
The renderer validates their dimensions, bearings, format and row layout
before uploading them. The budgets exclude temporary conversion buffers,
GPU resources and queued writes. A tightly packed color image uploads
directly from its provider buffer. Mask expansion uses a table of all 256
premultiplied white texels with sRGB-encoded RGB and linear alpha.

A renderer remembers the size, bearings and format of images omitted for
space. On the next prepare it retries placement from those metrics. If
there is still no append slot, it requests pixels only when a replacement
layout selects the key. Provider failures remain retryable.

Each renderer remembers the size and bearings of its clipped images, and
which images are empty or exceed the device texture limit. A glyph that
stays offscreen is therefore produced once and then culled without a
request. If all occurrences are clipped, becoming visible in a later prepare costs
another request unless the image is already resident.
This memory survives texture replacement, ends with the provider stamp and
is bounded by the size of the renderer's stream without relying on `trim`.
Empty and oversized images are settled results. They do not block replay,
since preparing again could not draw them.

For a raster texture larger than the initial 1024 square, `trim` resets
the cache after two consecutive light frames on the same texture. A frame
is light when the number of distinct keys used by recording and replay
is below the cached key count divided by four, rounded down. A busier
frame or a texture replacement clears the pending trim. This lets a small
stream alternate with a larger one without repeatedly discarding both.
A provider stamp change still resets the cache immediately.

The cosmic facade binds an atlas to one `FontSystem` and its database.
It maps fontdb IDs to renderer face IDs, derives `wght` when the face has
that axis and maps `FAKE_ITALIC` to synthetic italic. The facade keeps
cosmic's `LayoutGlyph::physical` and `SwashCache` for raster production.
Swash color outlines are already premultiplied. The facade only multiplies
straight bitmap RGB by alpha before handing it to the renderer.
Swash's ambiguous `None` is treated as unavailable so it can be retried.
Vector placement uses cosmic's continuous glyph position in layout
pixels: x plus the x shaping offset times the glyph font size, and y
minus the y shaping offset times the glyph font size. The renderer applies
the area scale and run baseline. Raster placement bins x to quarter
pixels, truncates device y toward zero for hinting, and adds the separately
rounded scaled baseline. This can shift the raster anchor by up to 0.125
pixel in x and about 1.5 pixels in y before accounting for glyph bearings
or raster hinting of the outline.

The legacy facade entry points submit anonymous areas. The identity-aware
entry points accept caller-owned snapshot tokens. Paragraph layout snapshots
and resolved cached text need tokens renewed on layout mutation or
replacement. An allocation address or Arc identity alone can be reused.
Raw buffers and editors can omit the identity until their host supplies a
layout token.

## Behavioral differences from cryoglyph

| Behavior | cryoglyph | sluggrs-cosmic | Consequence for `text.rs` |
|---|---|---|---|
| `SwashCache` | Rasterizes glyphs | Supplies fallback images | Pass the caller cache to immediate prepare |
| `ColorMode` | Selects color conversion | Selects the atlas's paint conversion | See Color policy |
| `trim()` | Clears usage sets, retains the atlas | May compact the sealed usage epoch | Trim each atlas used in the draw |
| Atlas invalidation | Group version tracks some changes | Layout revision tracks compaction | Replay cached uploads; record again when replay fails, singleton groups included |
| `PrepareError::AtlasFull` | Bitmap atlas hit the max texture size | Vector admission overflow goes to raster fallback | Keep handling prepare errors |
| Per-glyph clipping | Crops quads and UVs against `TextBounds` | Relies on the scissor rect | See Clipping |
| Depth metadata | Mapped per glyph during prepare | Mapped per glyph during record | Pass the depth callback to `record_with_depth` |

Host rules: keep each batch's scissor rect and its renderer order. Collect
the main atlas's renderers across the layer prepare loop and track touched
uploads per group. A cached upload that reaches a different layer can reuse
its record when the host's cache inputs and the replay checks agree. Finish
the main atlas and each touched group after the layer prepare loop, before
encoding the draw. The cached branch must honor a failed replay even when its
group version, text version and transform still match.

## Clipping

The adapter does not clip per glyph. It culls glyphs entirely outside
`TextBounds` and relies on the scissor rect the host sets before drawing;
its instances carry the unbounded clip. The scissor is per fragment, so it
clips partially visible glyphs exactly, and cached renders go through the
same pass with the same scissor. Unlike cryoglyph there are no texture
coordinates to crop: the fragment shader evaluates curves analytically.
Raster fallback follows the same rule. Its quads are not cropped to
`TextBounds` either, so a scissor wider than the bounds shows the rest of a
partially visible bitmap.

The cost is fragment work on the off-screen part of a partially visible
quad, which is negligible for ordinary text and only grows for very large
glyphs under tight clips.

## Color policy

The color mode is fixed when the atlas is constructed, and it is the
adapter's compatibility mapping, not an instance of the core's working-space
rule:

- **Accurate:** tint and vector palette RGB pass through unchanged.
- **Web:** tint and vector palette RGB are decoded with the exact sRGB EOTF.

Stem darkening uses the resulting RGB, so Web mode changes coverage for some
colored text. Bitmap glyphs keep their premultiplied representation in an
`Rgba8UnormSrgb` texture, so sampling decodes them in both modes; the raster
mask path uses the adapter's converted tint.
