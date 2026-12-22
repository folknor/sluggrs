# TODO

## Frame submission

- [ ] **Unenforced encoder contract** - dropping preparation commands
  can lose a blurred shadow or leave copied bitmap slots uninitialized
  on later cache hits. Submission remains the host's responsibility.
- [x] **Encoder regression coverage** - GPU pixels and replay checked
  after a submitted prepare with no draw and across a provider stamp
  change before finish. Unused spare images expire at the next repack.
  See [bitmap placement and replay](../reference/wgpu-renderer.md#bitmap-placement-and-replay).

## Decorations (outline, shadow, ring, blur)

The [renderer reference](../reference/wgpu-renderer.md) describes the
depth and narrow-border trade-offs and the required mask submission order.

- [x] **Solid underlay overlap** - measured in `solid_underlay_coverage`.
  Peak excess at 0.25 px was 48/255 alpha. Use Ring for a disjoint edge.
  Solid retains its source-over behavior.
- [Parked] WGSL `select` does not short-circuit, so the blur's
  zero-extension still issues a texture fetch for every out-of-domain tap
  and discards it. A cost, not a fault.

## Raster fallback atlas

- [x] **Raster placement planner** - the three known counterexamples
  draw completely and replay with one-shot images. The planner preserves
  better partial placements across sizes and keeps the binding on ties.
  See [bitmap placement and replay](../reference/wgpu-renderer.md#bitmap-placement-and-replay).
- [x] **Avoid re-decoding resident images during growth** - copy retained
  rectangles on the caller's encoder, including relocated images and
  spills with a slot. Preserve inactive streams when the expanded layout
  fits. Chained growth and immediate repacking pass one-shot pixel tests.
- [x] **Keep fitting alternating sets through trim** - reset an oversized
  atlas after two consecutive light frames on the same texture. Alternating
  one and seven 600x600 masks over five frames now takes eight requests
  instead of 16. The GPU test checks pixels, replay and reclamation after
  a second light frame. Over 11 switches after seeding key 0, requests
  fell from 46 to seven.
- [x] **Check mask upload cost after the trim fix** - expanding one row
  of texels at a time brought all four workload medians below the original
  baseline. See [trim and upload measurements](../reference/performance.md#raster-trim-and-mask-uploads-2026-12-22).
- [x] **Reuse spare slots at the size limit** - ten masks competing for
  nine slots went from 55 to 15 requests over 11 measured switches.
  See [raster measurements](../reference/performance.md#raster-texture-copies-and-spare-slots-2026-12-22).
- [x] **Measure spare images** - individual copies helped returning
  600 px masks but cost more than reloading cheap 32 and 96 px masks.
- [x] **Combine adjacent raster copies** - returning masks at 32, 96
  and 600 px beat disabled retention through queue completion in all
  eight pairs. See [spare raster slots](../reference/performance.md#spare-raster-slots).
- [ ] **Limit speculative copies on low reuse** - disjoint streams paid
  3-8% for unused copies. Measure mixed sizes and shuffled order before
  tuning the policy. Check the cost of missing a return after a gap.
- [Parked] Bitmap edges under a scaled `Resolution` (the demos' zoom) are cut
  at the quad, so a 1/256 px scroll step across a whole pixel can add or
  remove a visible edge pixel. Fixing it means computing filter support in
  framebuffer space, which needs the host's actual transform.
- [ ] **Renderers can evict each other at the size limit** - when the
  bitmaps of two renderers sharing an atlas fit separately but not together,
  each switch can still allocate a full-size texture. Evaluate multiple
  pages only if the remaining churn warrants the extra memory.

## CPU - Cold path

The historical cold prepare timings include per-call encoder creation.
Use a fresh baseline for `render`, `email` and `email2` after `9bf1372`.

### Additional cold-path items

- [x] ~~**Split prepare_with_depth into two passes**~~ done in `f28ac87`
  (three-pass split: classify areas -> resolve misses -> emit instances).
  Mono prep/commit seam (`prep::prepare_mono`, `text_atlas::commit_mono`)
  added in `e98d6d1`. Misses are now deduped before resolution.

## GPU - Shader

Baseline: 11us headless / 71us windowed (RTX 3080, 92 glyphs). Windowed
dominated by compositor/surface, not text math.

### Profiling infrastructure (do first)

- [ ] **RenderDoc inspection** - capture a frame via Vulkan backend
  (`WGPU_BACKEND=vulkan`), verify early-exit is triggering, check per-pixel
  loop iteration counts. The `renderdoc` crate provides programmatic
  capture.

### Optimization targets

- [x] **Small-size supersampling** - skipping the zero-weight center at
  8 ppem and below saved about 20% at 6 and 8 ppem. Edge coverage passed
  on both sides of the blend thresholds with AA on and off.
  See [small text coverage](../reference/performance.md#small-text-coverage).

- [x] Audited the WGSL curve loops. Each fill ray reads one packed
  reference, then three words of control points only after the range tests.
  The driver may already have eliminated unused loads.
- [ ] Profile divergence at the exact-zero linear fallback on GPU hardware
  with shader profiling tools.

### Correctness / reference sync

- [x] Compared with the local Slug HLSL checkout at `e8c5f6d`. Sign bits
  differ from comparisons for negative zero. Keep the comparison and test
  all eight root codes on the GPU. The reference transforms dilation with
  the MVP matrix. Our axis-aligned quads use half a pixel plus the active
  tap offset. General transforms remain a separate project.

### Not worth pursuing

- Compute shader rewrite - fundamentally different architecture, not
  compatible with render-pass integration
- Zero dilation for large text (48ppem+) - rejected: the AA support band
  outside the glyph boundary is half a pixel in *screen* space at every
  ppem (an outside sample at distance d < 0.5px carries 0.5 - d coverage),
  so killing dilation clips valid AA at tangential extrema regardless of
  size. Harfbuzz dilates unconditionally. **deep review**

## Architecture

- [ ] **iced wrapper does not expose scroll offset** - sluggrs exposes
  `Viewport::set_scroll_offset`, but the iced wrapper never calls it, so iced
  rendering always uses `[0,0]`. **wgpu, arch review**

## Future / Long-term

- [x] ~~**Parallel cold glyph processing (rayon)**~~ - tried, doesn't pay
  off. Per-glyph prep is ~13us (extract_outline + build_bands + pack); rayon
  thread-pool init + coordination overhead exceeds the win even for the
  email2 workload (367 distinct misses): cold went 4.6ms -> 11.5ms with
  `par_iter().map_init`. Mono prep+commit seam (`prep::prepare_mono`,
  `text_atlas::commit_mono`) was kept since it's parallel-ready, but the
  parallel iteration was reverted. Worth revisiting if individual glyphs
  get more expensive (analytical AA prep, larger bands).


### Harfbuzz divergences remaining

- [ ] **Jacobian-based vertex dilation** - full MVP-aware half-pixel
  expansion. Only needed for rotation/non-uniform scaling. Harfbuzz:
  `hb-gpu-vertex.wgsl`. **hb review**

## Polish

- [x] Mixed CJK and Latin atlas growth matches a preallocated atlas in
  `mixed_cjk_atlas_growth_matches_preallocated_render`.
- [x] Bold `&` and `a` artifacts did not reproduce in `bold-joins` on an
  RTX 3080 with Inter Bold at nine sizes from 12 to 256 px. The original
  report did not specify the exact size.

### Parked

- [ ] Color multiplication - `/ 255.0` -> `* INV_255`. Cleanup, not priority.
