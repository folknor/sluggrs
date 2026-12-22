# Changelog

All notable changes to this project are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and the project
adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## Unreleased

### Fixed

- The wgpu renderer now draws raster fallback glyphs in submission order.
  Previously, a bitmap could cover later vector text and its decorations,
  even across text areas in the same renderer.

## [0.1.0] - 2026-12-20

Initial release.

[0.1.0]: https://github.com/folknor/sluggrs/releases/tag/v0.1.0
