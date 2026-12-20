# One published sluggrs crate

Status: design settled with the codex sparring partner (session
01a290aa-3ae7-71a3-8a7f-5e30066b3cc3; no remaining correctness
disagreement). Transient note; the settled contract
moves into `reference/core-api.md` and `reference/wgpu-renderer.md` as items land.

Goal: sluggrs publishable on crates.io as one package, serving GPUI (core
only, wgpu 31, owns its GPU objects) and the iced fork (wgpu 30, hecrj
cosmic-text git rev, cannot move off either).

## Packages

- **`sluggrs`** (published). The core is unconditional: no wgpu, no
  cosmic-text, no swash. The optional, purely additive feature `wgpu` adds
  the renderer as a module on wgpu 30 with `default-features = false` and
  explicit backend features matching iced's production contract. The promise
  to GPUI is a wgpu-independent core API, not dependency isolation in a mixed
  graph (a graph with both consumers compiles the renderer; nothing breaks).
  docs.rs builds with `features = ["wgpu"]`.
- **`sluggrs-cosmic`** (workspace member, `publish = false`). Depends on
  `sluggrs` with `wgpu` and on the hecrj cosmic-text git rev. Holds the
  reference cosmic glue (Buffer -> area source, FontSystem -> face provider,
  the raster provider built on cosmic's own `LayoutGlyph::physical` and
  `SwashCache`) and every cosmic-backed example, bench, snapshot target and
  integration test. The iced fork depends on it by git rev, so the glue is
  not part of the fork's patch on top of iced.
- Dev-dependency naming: the core acceptance example's wgpu 31 is a renamed
  dev-dependency (`wgpu31 = { package = "wgpu", version = "31" }`).

## Renderer input

### Areas and retention

- An area carries placement, scale, bounds, default color (sluggrs's own
  `Color`), ordered decorations, and an OPTIONAL retention identity
  `(source_id, revision)`.
- Contract: equal `(source_id, revision)` guarantees the same ordered runs,
  glyphs, styles, metadata and layout coordinate state, including the
  source's internal scroll. A reusable `source_id` must change revision on
  reuse. Without an identity the area always takes the miss path. This
  closes bz sluggrs#8 (dead Buffer address reuse).
- Retained slot key: `(source_id, occurrence)`; revision is compared inside
  the slot, so a continuously edited source replaces its entry instead of
  accumulating revisions. Areas without identity still get a per-frame slot
  for ordered decoration emission.
- Every reuse is still validated against the current area inputs (atlas
  generation and residency, resolution, scale, bounds, default color,
  placement class, decoration envelope). Submission order is independent of
  cache identity.
- An area with any unresolved face is never reusable (or reuse is validated
  against a face-provider availability generation), so a temporary font
  failure is retried. Missing face, definitive non-vector, and atlas
  overflow are distinct classifications; overflow is reconsidered on a later
  prepare.
- No negative caching anywhere for a missing face: neither the retained area
  nor the atlas's face lookup or outline registration may record an
  unresolved face as a result (today `resolve_glyph` can insert `None` into
  the atlas key map; that goes).

### Prepared streams and replay

- Prepared-frame state is separate from the optional layout cache. Every
  prepared stream, with or without retention identity, records its own
  current-frame dependency list (fill keys, supplement requirements, raster
  keys) for atlas residency, border planning and replay.
- `replay` reuses a previously prepared stream as is, including its resolved
  depths, and checks dependencies from that stream. A stream that had
  retryable producer failures (missing face, unavailable image, overflow)
  is not replayable: it requires a fresh prepare. Recovered overflow forcing
  a fresh prepare is kept.

### Runs

- The source exposes ordered run views lazily: line top, line height and
  baseline in documented coordinates. All positions, line tops and
  baselines are signed finite values (cosmic subtracts internal scroll from
  line top, so negative values are real).
- Each run carries conservative coverage bounds (ink of every glyph in it,
  raster bearings included), or declares them unknown. Run-level culling and
  the early exit use the coverage bounds plus decoration extents; a run with
  unknown bounds is never rejected at run level and is culled per glyph.
  The early exit requires runs ordered so that the conservative visibility
  test yields a contiguous range. (Today's line-box cull can drop ink that
  reaches into the clip from a rejected line; this fixes it.)
- A glyph carries a host face id, glyph id, effective variations, synthetic
  italic, position, size, optional color, metadata, and an opaque locator
  into the current source snapshot for the raster provider.
- The glyph's effective variation settings are authoritative: they drive
  both outline extraction and outline identity. The host resolves face
  defaults into them; the face provider's default variations are not merged
  by the renderer.

### Depth

- Retained candidates store metadata, never resolved depth.
- `metadata_to_depth` (still `FnMut`) is called once per surviving logical
  fill glyph per prepare, hits included, in current area, run, glyph order,
  independent of whether the glyph renders as vector or raster and of hit
  versus miss (so a glyph switching to raster after overflow does not shift
  the sequence). That depth is reused for the glyph's Ring, shadow and mask
  draws, and is never mapped twice for one glyph across a raster atlas
  restart.
- Stream equality (whether a vertex upload is needed) is decided separately
  from layout cache validity, since a hit can change mapped depths.

### Fonts

- Host face ids are namespaced per renderer atlas and refer to the same
  immutable bytes and collection index for the life of cached entries. The
  atlas allocates the core `FontKey`.
- The face provider returns shared bytes, index and default variations for
  the resolved (fallback) face, or `None` for a missing face.

### Raster fallback (host-owned)

- For non-vector and overflowed glyphs the renderer calls the host raster
  provider with the glyph's locator, the area's placement, scale and
  baseline. Viewport scroll stays out of raster quantization; it shifts and
  clips the positioned bitmap, as today.
- Two independently callable operations: placement and key (integer bitmap
  origin before bearings, provider-scoped image key), and image production
  on a cache miss (pixels, dimensions, row layout, channel order, color
  encoding, alpha convention, bearings, mask or color). Production may be
  called again after raster atlas growth or eviction.
- Equal image keys guarantee identical image bytes, dimensions, bearings and
  interpretation for the life of cached entries. Temporarily unavailable and
  empty images are distinct.
- The raster provider's namespace and generation form a stamp the host
  records on the atlas whenever the provider changes (including from no
  provider to a provider). Every retained candidate and prepared stream
  stores the stamp it was built under. On a retained `prepare` hit AND on
  `replay`, a stamp mismatch rebuilds the raster requests from the current
  source (`replay` returns the not-replayable result, forcing a fresh
  prepare). `replay` reads the current stamp from the atlas it already
  takes, so its signature need not grow a provider argument.
- On a retained hit the locator must be valid for that revision, or the
  retained candidate holds an owned provider token.
- A host with no raster provider gets those glyphs dropped, documented.

### iced source identities

- Paragraph: a token owned by the layout snapshot, renewed on any
  layout-affecting mutation (Arc identity alone fails under make_mut).
- Cached text: a token on the resolved cache entry, renewed on replacement
  or layout mutation.
- Editor and raw `Arc<Buffer>`: `None` until they expose a sound token.

## Gates

- Core-only sweep (feature off) plus a resolved normal-dependency assertion
  that no wgpu reaches the core build.
- Renderer sweep (feature on) with an explicit standalone GPU backend for its
  own GPU tests, distinct from the production feature contract.
- `sluggrs-cosmic` sweep, its GPU tests, and the snapshot and bench targets
  re-pointed at their new binaries.
- Member check per package; rustdoc on both feature configurations.

## Tests

- The published crate keeps a small neutral fixture (no cosmic) exercising:
  identity and generation rejection, repeated occurrences and reordering,
  temporary face failure followed by recovery under the same revision,
  changing depth on a hit, and a deterministic raster provider across
  placement changes and raster atlas growth. The shader solver regression
  stays with the shader.
- `sluggrs-cosmic` holds cosmic-specific pixel parity, real-font raster
  fixtures and iced-style collection tests.

## Implementation items

Worked in order, one implementer each. Remove an item's entry once it
lands; delete this document when the last lands, its contract having moved
into `reference/`.

- **sc-2 One published crate.** Merge the cosmic-free renderer into the
  `sluggrs` crate behind the additive `wgpu` feature (wgpu 30,
  `default-features = false`, explicit backend features); `sluggrs-cosmic`
  switches its dependency and imports to it; `sluggrs-iced` goes away.
  Gates per the Gates section, docs.rs
  metadata, the renamed `wgpu31` dev-dependency, reference docs and
  CHANGELOG updated.
