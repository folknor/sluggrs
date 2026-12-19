# sluggrs

GPU vector text rendering with the [Slug algorithm](https://terathon.com/blog/decade-slug.html). Glyph outlines are uploaded to the GPU as quadratic Bezier curves, and the fragment shader evaluates them per pixel to compute coverage. There is no bitmap atlas for vector glyphs: one cached outline serves every size.

<div align="center">
<img src="docs/public/sluggrs.png" alt="sluggrs screenshot" />
<p><em>sluggrs rendering multilingual text in <a href="https://github.com/folknor/ratatoskr">ratatoskr</a> via this <a href="https://github.com/folknor/iced/tree/sluggrs">iced fork</a></em></p>
</div>

Built with LLMs. See [LLM.md](LLM.md).

## Packages

The repository is a Cargo workspace with two packages:

- **`sluggrs`** (`crates/sluggrs`) - the core. It depends on neither wgpu nor cosmic-text. It owns font registration, glyph outline extraction, band building, the CPU-side glyph atlas and its per-frame protocol, instance construction, and the WGSL shader. The GPU side is a documented contract, not wgpu objects: the host creates and owns every buffer, bind group and pipeline, so the core works with whatever wgpu version the host uses.
- **`sluggrs-iced`** (the root package) - a drop-in replacement for [cryoglyph](https://github.com/iced-rs/cryoglyph) in [iced](https://github.com/iced-rs/iced)'s wgpu text pipeline, built on the core. It keeps cryoglyph's API (`Cache`, `TextAtlas`, `TextRenderer`, `Viewport`, `TextArea`) on wgpu 30 and cosmic-text, and adds the raster fallback for bitmap glyphs and the text decorations (outline, ring, shadow, blurred shadow).

The two current consumers are an [iced fork](https://github.com/folknor/iced/tree/sluggrs), which depends on `sluggrs-iced`, and [GPUI](https://github.com/zed-industries/gpui), whose wgpu renderer uses the core directly on its own wgpu.

## Using the core

A host registers fonts under keys of its choosing, then for each frame:

1. `begin_frame()`
2. `resolve(&OutlineKey)` for each glyph it draws, which returns a vector glyph entry, `NotVector` (draw it some other way), or `Overflow` (the atlas byte budget is full this frame)
3. builds one 64-byte `GlyphInstance` per vector glyph, each with its own clip rect
4. `seal()`, which returns the atlas image to upload into a storage buffer the host owns
5. draws with the core's shader, then calls `compact_if_needed()` between frames

[`reference/core-api.md`](reference/core-api.md) is the binding contract: the frame protocol, buffer and upload rules, instance layout, color contract and GPU ABI. [`crates/sluggrs/examples/core_atlas.rs`](crates/sluggrs/examples/core_atlas.rs) is a complete host in one file, with no cosmic-text: it registers a font, lays out glyphs, resolves and seals, uploads into its own buffer, and draws into its own pass with two clip rects.

## Features

- Outlines from TrueType and CFF/OpenType fonts via [skrifa](https://github.com/googlefonts/fontations), with cubic-to-quadratic subdivision for CFF
- Variable font coordinates and synthetic italic in the glyph key
- Color glyphs: COLRv0 and COLRv1 both compile to one validated command program per glyph, drawn as a single instance. Paint graphs the shader cannot reproduce exactly fall back to the host's raster path
- Band acceleration structure for per-pixel curve lookup
- Small-size supersampling and stem darkening, plus an optional contrast and gamma coverage step
- Per-instance clipping in framebuffer pixels
- A bounded atlas with pressure-based compaction and a CPU cache for evicted glyphs
- In `sluggrs-iced`: retained per-area caches that skip the glyph loop and the upload for unchanged text, raster fallback for bitmap glyphs, and text decorations

## Performance

Measured on an RTX 3080 at 1920x1080 with an email-client workload (5 text areas, about 8000 glyph instances, about 160 distinct glyphs, mixed 10-20 px sizes, sans-serif and monospace), through the iced API, before the core/adapter split:

- **Static text:** prepare takes about 5 µs per frame, because the retained cache skips the glyph loop and the upload. Fragment shading takes about 100 µs.
- **Scrolling:** about 36 µs per frame. Cached instances are moved and re-culled without touching font data.
- **New text:** about 2 ms for 160 distinct glyphs, or about 13 µs per glyph for extraction, banding and upload.
- **Memory:** about 4.8 KB of storage buffer per distinct glyph, shared by all sizes.

## Development

Builds, tests, benchmarks and visual snapshots all run through `brokkr`. See [AGENTS.md](AGENTS.md).

## Acknowledgements

- [Eric Lengyel](https://terathon.com/) for the Slug algorithm, the [JCGT paper](http://jcgt.org/published/0006/02/02/), and dedicating the [patent](https://terathon.com/blog/decade-slug.html) to the public domain
- [Slug reference shaders](https://github.com/EricLengyel/Slug) (MIT license), from whose HLSL the WGSL here is translated
- [iced](https://github.com/iced-rs/iced) and [cryoglyph](https://github.com/iced-rs/cryoglyph) / [glyphon](https://github.com/grovesNL/glyphon) for the text rendering API `sluggrs-iced` targets
- [cosmic-text](https://github.com/pop-os/cosmic-text) for shaping, layout and the font system in the iced adapter
- [skrifa](https://github.com/googlefonts/fontations), part of Google Fonts' fontations, for outline extraction

## License

MIT OR Apache-2.0 OR Zlib
