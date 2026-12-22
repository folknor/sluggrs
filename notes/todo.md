# TODO

## Decorations (outline, shadow, ring, blur)

The [renderer reference](../reference/wgpu-renderer.md) describes the
depth and narrow-border trade-offs and the required mask submission order.

- [ ] **Unenforced encoder contract** - dropping the mask commands silently
  loses the shadow. Enforcing submission would require host API changes.
- [x] **Solid underlay overlap** - measured in `solid_underlay_coverage`.
  Peak excess at 0.25 px was 48/255 alpha. Use Ring for a disjoint edge.
  Solid retains its source-over behavior.
- [Parked] WGSL `select` does not short-circuit, so the blur's
  zero-extension still issues a texture fetch for every out-of-domain tap
  and discards it. A cost, not a fault.

## Raster fallback atlas

The CPU tests in `renderer::raster_text::packing_tests` verify the layouts
and exercise the competing allocation orders with `RowPacker`. They model
the growth restart order. A future packing change should also verify
complete draws and replay through the renderer.

- [ ] **Packing drops bitmaps that would fit** - the packer keeps one open
  row, and growth packs the image that triggered it before restarting in
  paint order. Once the texture is at its maximum and every packed entry
  belongs to the visible stream, repacking is not attempted, so the loss
  repeats on every prepare. Sizes are width x height in paint order:
  - Max 2048, starting at 1024: 900x100, 1200x700, 800x1500 loses the
    third. Paint order in an empty texture fits all three.
  - Swapping the first two heights (900x700, 1200x100, 800x1500) works
    today and fails in paint order. Reordering growth alone only trades one
    case for the other.
  - Max 1024: 600x510, 600x509, 400x508, 400x507 fits as two rows, but
    tallest-first with a single open row loses the last. First-fit over all
    open rows, tallest first, handles it.

  Direction: separate resolving images from placing them, simulate
  placements on a copy of the packer, then commit one. Constraints found:
  - Keep the best partial candidate across all sizes. One 2048x2048 plus
    nine 256x256 places nine at 1024 and one at 2048.
  - Score partial candidates by visible occurrences, then distinct keys,
    then residency. Replace the texture only for a strictly better score,
    so a stream that never fits does not churn.
  - Bound the pixels held between resolving and placing. A thousand
    distinct 700x700 images is about 2 GB of RGBA.
- [ ] **Growth decodes the visible prefix again** - copying the old texture
  into the larger one on the GPU would keep every slot valid. Pending
  `write_texture` calls flush ahead of a submit, so the order works out even
  with the caller's encoder still open. But submitting inside `record` can
  run completion callbacks synchronously while iced holds its atlas and
  font-system locks, so the caller should control that submission.
- [Parked] Bitmap edges under a scaled `Resolution` (the demos' zoom) are cut
  at the quad, so a 1/256 px scroll step across a whole pixel can add or
  remove a visible edge pixel. Fixing it means computing filter support in
  framebuffer space, which needs the host's actual transform.
- [ ] **Renderers can evict each other at the size limit** - when the
  bitmaps of two renderers sharing an atlas fit separately but not together,
  each prepare repacks and discards the other's. The output is right, but
  every frame allocates a full-size texture and rasterizes again. Needs
  multiple atlas pages.

## CPU - Cold path

Baseline: 92 glyphs, ~1.8ms cold prepare on RTX 3080.
Mixed-locale baseline: 364 glyphs, ~4.6ms cold prepare (`brokkr bench email2`).

### Additional cold-path items

- [x] ~~**Split prepare_with_depth into two passes**~~ done in `f28ac87`
  (three-pass split: classify areas → resolve misses → emit instances).
  Mono prep/commit seam (`prep::prepare_mono`, `text_atlas::commit_mono`)
  added in `e98d6d1`. Misses are now deduped before resolution.

## GPU - Shader

Baseline: 11µs headless / 71µs windowed (RTX 3080, 92 glyphs). Windowed
dominated by compositor/surface, not text math.

### Profiling infrastructure (do first)

- [ ] **RenderDoc inspection** - capture a frame via Vulkan backend
  (`WGPU_BACKEND=vulkan`), verify early-exit is triggering, check per-pixel
  loop iteration counts. The `renderdoc` crate provides programmatic
  capture.

### Optimization targets

- [ ] **Analytical AA / reduce 5x MSAA** - below 16ppem, shader runs
  `render_single` 5 times (full curve evaluation each). Biggest GPU cost
  at small text sizes. Evaluate curve intersection once and compute
  coverage analytically, or reduce to 2 samples. Up to 3-4x GPU at small
  ppem. Large effort.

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
  off. Per-glyph prep is ~13µs (extract_outline + build_bands + pack); rayon
  thread-pool init + coordination overhead exceeds the win even for the
  email2 workload (367 distinct misses): cold went 4.6ms → 11.5ms with
  `par_iter().map_init`. Mono prep+commit seam (`prep::prepare_mono`,
  `text_atlas::commit_mono`) was kept since it's parallel-ready, but the
  parallel iteration was reverted. Worth revisiting if individual glyphs
  get more expensive (analytical AA prep, larger bands).


### Harfbuzz divergences remaining

- [ ] **Jacobian-based vertex dilation** - full MVP-aware half-pixel
  expansion. Only needed for rotation/non-uniform scaling. Harfbuzz:
  `hb-gpu-vertex.wgsl:49-81`. **hb review**

## Polish

- [x] Mixed CJK and Latin atlas growth matches a preallocated atlas in
  `mixed_cjk_atlas_growth_matches_preallocated_render`.
- [x] Bold `&` and `a` artifacts did not reproduce in `bold-joins` on an
  RTX 3080 with Inter Bold at nine sizes from 12 to 256 px. The original
  report did not specify the exact size.

### Parked

- [ ] Color multiplication - `/ 255.0` → `* INV_255`. Cleanup, not priority.
