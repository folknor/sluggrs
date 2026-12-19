# sluggrs-iced: the iced adapter

`sluggrs-iced` replaces cryoglyph in iced's wgpu backend. The integration
point is iced's `wgpu/src/text.rs`. The adapter keeps cryoglyph's types
(`Cache`, `TextAtlas`, `TextRenderer`, `Viewport`, `TextArea`, `TextBounds`,
`Resolution`, `ColorMode`, `PrepareError`, `RenderError`) and re-exports the
cosmic-text types `text.rs` uses (`Buffer`, `Color`, `FontSystem`,
`SwashCache`). The core contract it builds on, including the frame
sequencing iced must follow, is [core-api.md](core-api.md).

## Dependency

iced depends on the `sluggrs-iced` package under the local name `sluggrs`,
so its imports stay `sluggrs::*`:

```toml
sluggrs = { package = "sluggrs-iced", git = "https://github.com/folknor/sluggrs.git", rev = "..." }
```

Before constructing a `Cache`, iced checks the adapter for both
`wgpu::DownlevelFlags::VERTEX_STORAGE` and `FRAGMENT_STORAGE`, and that the
device enables at least one storage buffer per shader stage with room for a
nonempty atlas. Otherwise it selects the raster renderer.

## Glyph identity

The adapter maps each shaped cosmic-text glyph onto a core outline key: the
resolved face (fallback faces included), the glyph id, the weight as a `wght`
variation, and `FAKE_ITALIC` as synthetic italic. The key deliberately
excludes size, position and subpixel offset. Outlines are
resolution-independent and the instance carries the per-glyph transform, so
one cached outline serves every size and position. This is the core
architectural difference from cryoglyph, whose `CacheKey` includes physical
position.

## Behavioral differences from cryoglyph

| Behavior | cryoglyph | sluggrs-iced | Consequence for `text.rs` |
|---|---|---|---|
| `SwashCache` | Rasterizes glyphs | Accepted, unused | None |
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
