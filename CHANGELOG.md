# Changelog

All notable changes to this project are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and the project
adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## Unreleased

### Fixed

- Glyph fills and outlines now agree at band boundaries. Diagonal edges
  retain the same antialiasing coverage when mirrored.
- Subpixel stems keep their fill when decorated with a ring, and small
  glyphs have room for the outer antialiasing samples.
- Raster fallback uses each renderer's multisample and depth/stencil
  settings when several renderers share an atlas.
- A full raster atlas can reclaim stale entries. A frame missing bitmaps
  because the atlas is full now requires fresh preparation before reuse.
  Bitmaps larger than the device texture limit are skipped for good.
- Offscreen bitmap glyphs no longer take atlas space, and are rasterized
  once instead of on every prepare.
- Bitmap glyphs at fractional scroll offsets keep both edges, and look the
  same wherever they are packed in the atlas.
- Wide blurred shadows split into tiles that fit the device texture limit.
- The wgpu renderer now draws raster fallback glyphs in submission order.
  Previously, a bitmap could cover later vector text and its decorations,
  even across text areas in the same renderer.

## [0.1.0] - 2026-12-20

Initial release.

[0.1.0]: https://github.com/folknor/sluggrs/releases/tag/v0.1.0
