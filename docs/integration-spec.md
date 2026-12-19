# sluggrs Integration Spec: Replacing cryoglyph in iced

## Overview

Replace cryoglyph (bitmap atlas text renderer) with sluggrs-iced (GPU curve
evaluation) in iced's wgpu backend. The integration point is a single file:
`iced/wgpu/src/text.rs` (~650 lines).

## Blockers (resolve before implementation)

### Blocker 1: Font byte access

**Status**: Largely resolved - needs a confirming spike.

`prepare()` needs raw font bytes for skrifa outline extraction.
cosmic_text provides viable paths:

- `FontSystem::db()` returns the `fontdb::Database`
- `Font::data()` exposes raw bytes (`repos/cosmic-text/src/font/mod.rs:114`)
- `FontSystem::get_font(font_id)` returns a `Font` with `.data()` access

The remaining question is the cleanest extraction path: whether to use
`FontSystem::get_font(id).data()` directly or reach into fontdb. The spike
should produce a standalone test that:

1. Creates a `FontSystem`, loads a font
2. Shapes text to get `LayoutGlyph`s with font_id + glyph_id
3. Extracts raw bytes via the chosen API path
4. Passes those bytes to `skrifa::FontRef::new()` + `extract_outline()`
5. Produces a valid `GlyphOutline`

### Blocker 2: Glyph cache key

The glyph cache key must uniquely identify a glyph's outline geometry.
`(font_id, glyph_id)` alone is NOT sufficient. cosmic_text's shaping
pipeline includes additional outline-affecting state:

- **font_weight** (`LayoutGlyph::font_weight`): Affects outline selection
  in variable fonts. SwashCache uses this when producing outlines
  (`repos/cosmic-text/src/swash.rs:88`).
- **cache_key_flags** (`LayoutGlyph::cache_key_flags`): Includes
  `FAKE_ITALIC` which affects outline generation via a shear transform.
- **Variation coordinates**: For variable fonts with axes beyond weight
  (width, optical size, etc.), the specific instance affects outlines.

The key must capture all of these:

```rust
#[derive(Hash, Eq, PartialEq, Clone, Copy)]
pub struct GlyphKey {
    /// cosmic_text font identifier - uniquely identifies the face
    /// within the font database, including collection index
    font_id: cosmic_text::fontdb::ID,
    /// Glyph index within the font
    glyph_id: u16,
    /// Font weight used during shaping - affects outline selection
    /// in variable fonts
    font_weight: u16,
    /// Flags that affect outline generation (e.g. FAKE_ITALIC)
    cache_key_flags: cosmic_text::CacheKeyFlags,
}
```

**Note on FAKE_ITALIC**: If `cache_key_flags` includes FAKE_ITALIC,
sluggrs must apply the same shear transform that SwashCache applies.
This may need to happen during outline extraction or as a post-process
on the extracted curves. The spike should determine whether skrifa
handles this or if we need to apply it ourselves.

**Note on variation coordinates**: `font_weight` covers the weight axis,
which is the most common variable font axis. If cosmic_text exposes
additional variation state at layout time, it should be included in the
key. The spike should enumerate what's available on `LayoutGlyph` and
`Font`.

**Important**: The cache key deliberately excludes size, position, and
subpixel offset. Outlines are resolution-independent - vertex attributes
handle the per-instance transform. This is the core architectural advantage
over cryoglyph's `CacheKey` which includes physical position.

### Blocker 3: Non-vector glyph fallback

Slug cannot render bitmap glyphs (color emoji, bitmap-only fonts).
Silently skipping these produces user-visible missing text and is not
acceptable at any phase.

**Hybrid rendering is required before swapping the dependency in iced.**
This is not a polish item - iced's `State::prepare` and `render` assume
the renderer handles all text (`text.rs:304`, `text.rs:374`). A renderer
that drops glyphs will break real applications.

**Strategy**: Detect non-vector glyphs (no outline from skrifa) during
prepare and route them to a bitmap fallback path.

Options for the bitmap path:

1. **Embedded cryoglyph**: sluggrs depends on cryoglyph as a library
   and delegates non-vector glyphs to it. Heavy dependency but zero
   new bitmap code. Two draw calls per text batch.

2. **Minimal bitmap renderer**: Implement a stripped-down bitmap atlas
   (SwashCache rasterization + texture packing) for non-vector glyphs
   only. Lighter dependency, more code.

3. **Upstream cryoglyph in iced**: Keep cryoglyph in iced's workspace
   alongside sluggrs, use it as the fallback at the `text.rs` level.
   Avoids making sluggrs depend on cryoglyph.

Recommendation: Option 3 for initial integration (least coupling),
migrate to Option 2 when the integration is stable.

**Phase 1 minimum**: During the spike phase, rendering a visible
placeholder (missing-glyph box) for non-vector glyphs is acceptable
for development/testing. But the fallback must be implemented before
the iced dependency swap ships.

## API Surface

sluggrs must export the same public types that `text.rs` imports from
cryoglyph. The types are listed here with their cryoglyph behavior and
the sluggrs equivalent.

### Types (identical interface)

These types are simple and can match cryoglyph exactly:

| Type | Purpose | Notes |
|------|---------|-------|
| `Resolution` | `{ width: u32, height: u32 }` | Identical |
| `TextBounds` | `{ left, top, right, bottom: i32 }` | Identical |
| `TextArea<'a>` | `{ buffer, left, top, scale, bounds, default_color }` | Identical, references `cosmic_text::Buffer` |
| `PrepareError` | `enum { AtlasFull }` | Keep variant, even though our "atlas" is different |
| `RenderError` | `enum { RemovedFromAtlas, ScreenResolutionChanged }` | Keep variants for API compat |
| `ColorMode` | `enum { Accurate, Web }` | Selects the atlas's paint conversion policy |

### Types (different internals, same interface)

#### `Cache`

Cryoglyph: Holds shader module, sampler, bind group layouts, pipeline
layout, cached render pipelines. Shared across all atlases.

sluggrs: Same role - holds our Slug shader module, bind group layouts for
curve/band textures and params uniform, pipeline layout, cached pipelines.
No sampler needed (we use `textureLoad`, not `textureSample`).

```rust
pub struct Cache {
    shader: wgpu::ShaderModule,
    texture_layout: wgpu::BindGroupLayout,   // curve + band textures
    params_layout: wgpu::BindGroupLayout,     // screen resolution uniform
    pipeline_layout: wgpu::PipelineLayout,
    pipelines: Mutex<Vec<(TextureFormat, MultisampleState, Option<DepthStencilState>, RenderPipeline)>>,
}

impl Cache {
    pub fn new(device: &wgpu::Device) -> Self;
}
```

#### `Viewport`

Cryoglyph: Params buffer with screen resolution, bind group for the
uniform.

sluggrs: Identical structure and behavior. The shader uniform layout
matches (screen_size vec2 + padding).

```rust
pub struct Viewport {
    params_buffer: wgpu::Buffer,
    bind_group: wgpu::BindGroup,
}

impl Viewport {
    pub fn new(device: &wgpu::Device, cache: &Cache) -> Self;
    pub fn update(&mut self, queue: &wgpu::Queue, resolution: Resolution);
}
```

#### `TextAtlas`

Cryoglyph: Two bitmap atlas textures (color + mask), etagere packer, LRU
glyph cache keyed by `cosmic_text::CacheKey` (physical glyph position).

sluggrs stores curve and band data in one read-only GPU storage buffer.
The iced adapter maps each selected cosmic-text face and glyph onto a
core font and outline key. The outline key captures variations and synthetic
italic. Size and position affect instances while sharing the same outline.

For a mono glyph, `GlyphEntry` carries the texel offset of the five-texel
header, em-space bounds, and units per em. The CPU places a screen rectangle
from the glyph bounds and the shaped origin. The vertex shader reads bounds,
band transform, and band maxima from the header and passes
`glyph_offset + 5` as the payload base.

##### Atlas frame and trim

The core owns the CPU atlas. The adapter owns its GPU storage buffer and
bind group. For the main atlas and each group atlas used in a draw:

1. Call `TextAtlas::begin_frame` before recording or replaying any renderer.
2. Use `TextRenderer::record_with_depth` for fresh streams. Call
   `TextRenderer::replay` for retained streams that the host still considers
   valid for the current inputs. Replay re-marks fill dependencies and
   retries overflowed keys to account for append pressure. If it returns
   `RemovedFromAtlas`, record the renderer again in the same frame.
3. After all layers have recorded or replayed, call `TextAtlas::finish_frame`
   with every participating renderer. It combines border requirements once
   per glyph, selects current descriptors for all streams, seals and
   uploads the atlas, then encodes any blur masks. Submit that encoder
   before drawing or use the same encoder for both.
4. Draw and call `TextAtlas::trim` between frames. Trim may compact against
   the sealed usage epoch. Each group present in the draw follows the
   same sequence, including a group whose streams all replayed.

Upload appends the unuploaded image suffix. On growth or a layout revision
change, the adapter creates a new buffer and uploads the prefix from byte
zero. Rendering checks atlas identity, layout revision, upload coverage,
and completion of any pending record or replay. Layout compaction forces
fresh recording. Replay also requires a matching viewport and a current
raster allocation for streams with raster vertices. A recorded raster
stream keeps its matching binding alive through drawing even if another
renderer grows the raster atlas in the same frame.

Standalone `prepare` and `prepare_with_depth` still plan and upload a
single renderer immediately at a checkpoint in the shared legacy epoch.
`trim` closes that epoch. Finish and trim an explicit frame before using
standalone prepare on the same atlas.

#### `TextRenderer`

Cryoglyph: Collects `GlyphToRender` instances (pos, atlas UV, color, depth),
uploads vertex buffer, draws instanced triangle strips.

sluggrs: Collects 64-byte `GlyphInstance` instances (screen_rect, color,
glyph_offset, cmd_texels, depth, ppem, clip), uploads vertex buffer, draws instanced
triangle strips. The vertex format is different but the flow is the same.

```rust
pub struct TextRenderer {
    vertex_buffer: wgpu::Buffer,
    vertex_buffer_size: u64,
    pipeline: wgpu::RenderPipeline,
    instances: Vec<GlyphInstance>,
    instance_count: u32,
}

impl TextRenderer {
    pub fn new(atlas: &mut TextAtlas, device, multisample, depth_stencil) -> Self;

    pub fn prepare_with_depth<'a>(
        &mut self,
        device, queue, encoder, font_system,
        atlas: &mut TextAtlas,
        viewport: &Viewport,
        text_areas: impl IntoIterator<Item = TextArea<'a>>,
        cache: &mut SwashCache,  // accepted for API compat, not used
        metadata_to_depth: impl FnMut(usize) -> f32,
    ) -> Result<(), PrepareError>;

    pub fn prepare<'a>(
        &mut self,
        device, queue, encoder, font_system,
        atlas: &mut TextAtlas,
        viewport: &Viewport,
        text_areas: impl IntoIterator<Item = TextArea<'a>>,
        cache: &mut SwashCache,
    ) -> Result<(), PrepareError>;
    // Delegates to prepare_with_depth with zero_depth

    pub fn render(
        &self,
        atlas: &TextAtlas,
        viewport: &Viewport,
        pass: &mut wgpu::RenderPass<'_>,
    ) -> Result<(), RenderError>;
}
```

### Re-exports

cryoglyph re-exports most of `cosmic_text` for convenience. `text.rs` uses:

- `cosmic_text::Buffer` (via `cryoglyph::Buffer`)
- `cosmic_text::SwashCache` (via `cryoglyph::SwashCache`)
- `cosmic_text::Color` (via `cryoglyph::Color`)
- `cosmic_text::FontSystem` (via `cryoglyph::FontSystem`)

sluggrs must re-export these identically:

```rust
pub use cosmic_text::{
    self, Buffer, CacheKey, Color, FontSystem, SwashCache,
    // ... other types text.rs may reference transitively
};
```

## The prepare() Hot Path

This is where the real work happens. For each `TextArea`:

### 1. Walk layout runs

```
for run in buffer.layout_runs() {
    for glyph in run.glyphs {
        // process each glyph
    }
}
```

Same as cryoglyph - cosmic_text does the shaping/layout.

### 2. Classify and cache glyph

```rust
let key = GlyphKey {
    font_id: glyph.font_id,
    glyph_id: glyph.glyph_id,
    font_weight: glyph.font_weight,
    cache_key_flags: glyph.cache_key_flags,
};

if !atlas.glyph_cache.contains_key(&key) {
    let font_data = font_system.get_font(glyph.font_id)?.data();
    match extract_outline(font_data, glyph.glyph_id) {
        Some(outline) => {
            let gpu_outline = prepare_outline(&outline);
            let bands = build_bands(&gpu_outline, ...);
            atlas.upload_glyph(device, queue, &gpu_outline, &bands);
        }
        None => {
            // Non-vector glyph (emoji, bitmap font).
            // Route to bitmap fallback (see Blocker 3).
            atlas.mark_non_vector(key);
        }
    }
}
```

### 3. Build vertex instance

For each visible vector glyph, compute from `GlyphEntry`:

- **screen_rect**: `entry.bounds` scaled by `font_size / units_per_em`,
  positioned by cosmic_text layout (glyph.x, run.line_y) + TextArea
  (left, top, scale)
- **glyph_offset**: `entry.glyph_offset`; bounds and band constants are decoded
  from the atlas header in the vertex shader.
- **color**: `glyph.color_opt.unwrap_or(text_area.default_color)`
- **depth**: from `metadata_to_depth(glyph.metadata)`

### 4. Upload and draw

Upload instance buffer via staging belt (same pattern as cryoglyph).
Set pipeline, bind groups (atlas storage buffer + viewport uniform), vertex
buffer. Draw instanced triangle strips: 4 vertices × instance_count.

Iced must check for both `wgpu::DownlevelFlags::VERTEX_STORAGE` and
`wgpu::DownlevelFlags::FRAGMENT_STORAGE` on the adapter before creating a
`Cache`. The device must enable at least one storage buffer per shader
stage and provide enough capacity for a nonempty atlas. Select the raster
renderer when these requirements fail. See the
[core GPU contract](../reference/core-api.md#gpu-abi-documented-data-no-wgpu-types)
for the binding layout and upload rules.

## Changes to iced

Depend on the `sluggrs-iced` workspace package using the local dependency
name `sluggrs`. The alias preserves iced's Rust imports and the adapter
re-exports the integration types. The separate `sluggrs` package contains
the outline and shader primitives and can be built without wgpu or cosmic-text.

### `iced/Cargo.toml` (workspace)

```diff
-cryoglyph = { git = "https://github.com/iced-rs/cryoglyph.git", rev = "1d68895..." }
+sluggrs = { package = "sluggrs-iced", git = "https://github.com/folknor/sluggrs.git", rev = "..." }
```

### `iced/wgpu/Cargo.toml`

```diff
-cryoglyph.workspace = true
+sluggrs.workspace = true
```

### `iced/wgpu/src/text.rs`

This is NOT a mechanical find-replace. While the public type names match,
the semantic differences require targeted changes in `text.rs`.

#### Behavioral differences from cryoglyph

| Behavior | cryoglyph | sluggrs | text.rs impact |
|----------|-----------|---------|----------------|
| **Namespace** | `cryoglyph::*` | `sluggrs::*` | Mechanical rename |
| **SwashCache** | Rasterizes glyphs | Accepted, unused | No change needed; wasted alloc is negligible |
| **ColorMode** | Selects color conversion | Selects atlas paint conversion | See color policy below |
| **trim()** | Clears usage sets, retains atlas | Can compact a sealed usage epoch | Trim each atlas used in the draw |
| **Atlas invalidation** | Group version tracks some changes | Layout revision tracks compaction | Replay cached uploads and record again when replay fails, including singleton groups |
| **PrepareError::AtlasFull** | Bitmap atlas hit max texture size | Vector admission overflow uses raster fallback | Preserve handling of prepare errors |
| **Per-glyph clipping** | Crops glyph quads against TextBounds | Relies on scissor rect | See Clip Bounds section |
| **Depth metadata** | Mapped per glyph during prepare | Mapped per glyph during record | Pass the depth callback to `record_with_depth` |

Keep each batch's scissor rect and its renderer order. In iced, collect the
main atlas renderers across the layer prepare loop and track touched
uploads per group. A cached upload that reaches a different layer can
still reuse its record when the host's cache inputs and replay checks
agree. Finish the main atlas and each touched group after the layer
prepare loop, before encoding the draw. The cached branch must honor a
failed replay even when its group version, text version, and transform
still match.

## Clip Bounds

**Design decision**: sluggrs relies on the scissor rect for clipping,
not per-glyph clip testing.

cryoglyph clips individual glyph quads against `TextBounds` and adjusts
atlas UVs to crop partially visible glyphs. sluggrs renders full glyph
quads and depends on the scissor rect that `text.rs:397` sets via
`render_pass.set_scissor_rect(...)`.

This is valid because:
1. `State::render()` always sets a scissor rect before drawing
   (`text.rs:397`)
2. GPU scissor clipping is per-fragment and correctly clips glyph quads
3. Storage-based cached renders go through the same render pass with
   the same scissor

**Risk**: Oversized glyph quads increase fragment shader invocations
for pixels outside the visible area. For most text this is negligible
(quads are small). For pathological cases (huge glyphs with tight clip
bounds), this wastes GPU work. If this becomes measurable, add early-out
bounds checking in prepare() to skip fully off-screen glyphs.

**No UV adjustment needed**: Unlike cryoglyph, we don't need to crop
texture coordinates because our fragment shader evaluates curves
analytically - there are no UVs to adjust.

## Phasing

### Phase 0: Spike (pre-implementation)

Resolve Blockers 1 and 2 with working code:
- Extract a glyph outline from cosmic_text's font system via skrifa
- Determine the correct GlyphKey fields (font_weight, cache_key_flags,
  variation state)
- Handle FAKE_ITALIC if needed (shear transform on extracted curves)
- Produce a test that exercises the full path from `LayoutGlyph` to
  `GpuOutline`

### Phase A: API skeleton

Create the sluggrs API types with the correct signatures. Implement
trivial stubs (prepare does nothing, render draws nothing). Swap the
dependency in iced and verify it compiles and runs (with no visible text).

### Phase B: Outline extraction in prepare

Implement the font data access path. Extract outlines via skrifa in
prepare(). Build GpuOutline + bands. Upload to textures. Don't draw yet.
Verify glyph cache population with logging.

### Phase C: Vertex packing and rendering

Build GlyphInstance data from layout runs + cached glyph data. Upload
vertex buffer. Wire up the render pipeline with Slug shader. First
visual output.

### Phase D: Non-vector fallback

Implement Blocker 3 - bitmap fallback for emoji and non-vector glyphs.
This must be complete before the iced dependency swap ships.

### Phase E: Polish

Handle edge cases (empty buffers, zero-size glyphs, missing outlines).
Texture growth. Eviction under pressure. Performance tuning.


### Atlas color policy

The iced adapter takes its color mode from the atlas constructor. Accurate
passes tint and vector palette RGB through. Web uses the exact sRGB EOTF
for tint and vector palette RGB. This is the adapter's compatibility
policy and differs from cryoglyph's mode mapping. Vector stem darkening
uses the resulting RGB, which changes coverage for some colored Web text.

Bitmap uploads preserve their premultiplied representation in an
Rgba8UnormSrgb texture, so sampling decodes bitmap RGB in both modes.
The raster mask path uses the adapter's converted tint.

The vector instance clip uses final framebuffer pixels. The adapter uses
unbounded clips and keeps its existing TextBounds culling and host scissor.
The blur mask pass works in mask-local coordinates with unbounded clips.
Both COLR formats use one instance per glyph. Foreground paints use the
instance RGB, and instance alpha multiplies the completed premultiplied
result once. At small sizes, the optional supersample filter runs on each
draw's coverage before compositing.

The vector atlas admits at most 256 solid draws for COLRv0 and 64
instructions for COLRv1, with at most seven nested groups, 16 stops per
gradient, and 2048 packed command texels. A packed texel contains two
32-bit words. The encoder rejects explicit outline clips, clip boxes
whose containment it cannot establish, unsupported composite modes and
gradient extensions. Rejected programs and atlas capacity overflows
both route to the adapter's raster path. Color availability there
depends on the representations and formats supported by the rasterizer.
