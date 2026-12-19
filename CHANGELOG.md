# Changelog

All notable changes to this project are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and the project
adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html). Both
workspace packages, `sluggrs` and `sluggrs-iced`, share one version.

## [0.1.0] - 2026-12-20

First release.

### `sluggrs` (core)

No dependency on wgpu or cosmic-text. The host owns every GPU object; the
GPU side is a documented contract in `reference/core-api.md`.

- Font registration under caller-chosen `FontKey`s, with font bytes the host
  shares rather than copies.
- `OutlineKey` glyph keys carrying variable-font coordinates (`VariationKey`)
  and synthetic italic, built through checked constructors.
- Outline extraction from TrueType and CFF/OpenType fonts via skrifa,
  including font collections and variable fonts, with cubic-to-quadratic
  conversion for CFF outlines.
- Band acceleration structure for per-pixel curve lookup.
- CPU-side glyph `Atlas` with a per-frame protocol: `begin_frame`, `resolve`,
  `seal`, and `compact_if_needed` between frames. `resolve` returns a vector
  entry, `NotVector` for glyphs the host should draw another way, or a
  retryable `Overflow` when the frame's byte budget is full.
- Sealed frames carry an atlas identity and layout revision, so hosts can
  track uploads per GPU allocation.
- Pressure-based compaction with a bounded CPU cache for evicted glyphs.
- Supplemental blobs attached to a glyph, relocated with it on compaction
  and restoration (used by the iced adapter's decorations).
- Color glyphs: COLRv0 and COLRv1 both compile to one validated command
  program per glyph, drawn as a single instance, with foreground paint,
  gradients, transforms and compositing. Paint graphs the shader cannot
  reproduce exactly are reported as `NotVector`.
- 64-byte `GlyphInstance` with a per-instance clip rect in framebuffer
  pixels.
- WGSL fill shader with the full Slug curve evaluation, small-size
  supersampling, stem darkening, an optional contrast and gamma coverage
  step, palette decoding into a linear working space, and premultiplied
  output.
- `Atlas` is `Send`, so hosts can share it behind a lock.
- `core_atlas` example: a complete host on wgpu 31 with no cosmic-text,
  drawing into its own pass with two clip rects.

### `sluggrs-iced` (iced adapter)

A drop-in replacement for cryoglyph in iced's wgpu text pipeline, built on
the core, on wgpu 30 and cosmic-text (pinned to the same git revision as
iced).

- cryoglyph-compatible API: `Cache`, `TextAtlas`, `TextRenderer`, `Viewport`,
  `TextArea`, `TextBounds`, `Resolution`.
- Explicit atlas-wide frame sequencing (`begin_frame`, `record_with_depth`
  or `replay`, `finish_frame`) alongside the immediate `prepare` API.
- Retained per-area caches keyed by buffer and occurrence: unchanged text
  skips both the glyph loop and the upload, and scrolled text is re-culled
  without touching font data.
- Raster fallback for bitmap glyphs.
- Accurate and Web color modes matching iced's color handling.
- Text decorations: outlines, offset shadows, Ring mode (hollow text), and
  blurred shadows, in paint order.
- Examples: `demo`, `demo2` (viewport scroll and MSAA), `decorations`, and
  the benchmark and snapshot targets driven by brokkr.

[0.1.0]: https://github.com/folknor/sluggrs/releases/tag/v0.1.0
