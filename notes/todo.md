# TODO

## iced fork (branch `sluggrs` on `folknor/iced`)

Cleanup opportunities in `wgpu/src/text.rs` - cryoglyph heritage and dual-pipeline leftovers.

- [ ] **Arc\<RwLock\<TextAtlas\>\> friction** - write-locked during prepare, read-locked during render. RwLockReadGuard dies before RenderPass<'a>. Had to hoist lock to lib.rs + Pipeline::atlas() accessor. Cleaner with a callback pattern or pre-locked render context.
- [ ] **Lazy raster vertex buffer** - Storage creates per-TextRenderer vertex + raster buffers. Most groups never see a non-vector glyph. Allocate raster buffer on first use.
- [ ] **Dead SwashCache allocation** - atlas owns a persistent one now, but iced still creates one per frame for the `_cache` API param (ignored). Goes away with the API cleanup below.
- [ ] **Inline prepare() free function** - thin wrapper that just calls renderer.prepare(). Existed for the old raster.prepare() call. Inline at its two call sites (State::prepare, Storage::prepare).
- [ ] **Shared shift-or-invalidate** - vector and raster cache-hit paths both do integer-delta adjustments, duplicated. Vector adjusts screen_rect[0..1], raster adjusts physical.x/y. Unify.
- [ ] **Remove unused `_encoder` and `_cache` params** - thread through 4 functions, never used. Cryoglyph API compat.
- [ ] **Verify the buffer redraw lifecycle** - sluggrs' retained TextArea
  cache requires `buffer.redraw() == false` to hit, but iced's cached
  buffers (`graphics/src/text/cache.rs:45`) are never `set_redraw(false)`
  after shaping, so retained reuse may never engage in production iced.
  Verify and fix in the fork; the sluggrs-side occurrence-keyed cache
  (shipped) only pays off once this is enabled. **deep review**
- [ ] **Decorations field** - the fork constructed `TextArea` without
  `decorations` when the decorations feature landed; it needs
  `decorations: &[]`. Check whether that still holds at the fork's current
  pin; otherwise it is folded into the iced#1 migration (explicit frame
  sequencing, `package = "sluggrs-iced"`).

## Decorations (outline, shadow, ring, blur)

Shipped. The open holes and recorded trade-offs:

- [ ] **Blur across depths** - a filtered shadow over an area whose glyphs
  sit at DIFFERENT depths is split into one mask per depth, so each is
  occluded at its own depth. Where two partitions' shadows overlap on
  screen they composite source-over and read darker than a single blur of
  the combined mask would. One composite quad carries one depth, so both
  properties cannot hold; occlusion was judged the more visible error.
  Partitions are ordered farthest-first so the result is deterministic.
- [ ] **Unenforced encoder contract** - a caller who submits a different
  encoder than the one blur masks were encoded into gets silently empty
  shadows and no error.
- [ ] **Solid underlay overlap at narrow borders** - the solid underlay is
  not an exact disjoint partition where BOTH coverages are partial:
  `f + o(1-f)` can exceed `o`. Under an idealized shared distance ramp,
  `spread >= 1` physical pixel guarantees `o = 1` wherever `f > 0`, but
  that bound does not transfer strictly to the shipped shaders (analytic
  ray coverage plus extra samples on one side, approximate Euclidean
  boundary distance on the other). The artifact concentrates at narrow
  borders; the ideal threshold is one physical pixel times
  `TextArea::scale`.
- [Parked] WGSL `select` does not short-circuit, so the blur's
  zero-extension still issues a texture fetch for every out-of-domain tap
  and discards it. A cost, not a fault.

Design rationale worth moving to `reference/` when the decorations get a
reference doc (verify each point against the code first):

- Blur is a true convolution (mask render + separable Gaussian at area
  granularity), not a distance-field falloff. An SDF falloff is a feathered
  dilation: counters (`e`, `a`, `8`, `@`) don't haze shut, thin stems keep
  peak opacity, concavities (`V`, `W`, `M`) don't accumulate, and kerned
  glyphs don't blur as one mask. A Gaussian-shaped falloff over nearest
  distance does not fix this.
- Ring (hollow text) emits ring and fill from ONE fragment as a disjoint
  partition (`rgb = fill*a*f + ring*b*(o-f)`, `alpha = a*f + b*(o-f)`), and
  the covered glyphs are omitted from the normal draw by pipeline
  selection, not by paint. Ring-then-fill under source-over gives
  `o - f(o-f)`, a coverage deficit at inner edges.
- Ring constraints, each rejected at validation: at most one Ring per area,
  Ring offset must be `[0, 0]`, and Ring must be the topmost decoration.
- Draw order is by RUNS (COLR run, mono run, ...), never by category:
  reordering glyphs is observable through overlap and depth/stencil.
- Decoration lists are back-to-front like CSS `text-shadow`: the first
  entry paints on top.
- Culling uses directional extents per decoration (`left = max(0, r - dx)`
  and so on), never a scalar margin; candidate-envelope validity and
  blob-capacity validity are separate checks; fill color affects coverage
  through stem darkening, so it is not paint-only for caching.


## Raster fallback atlas

Deferred from the clipped-bitmap fix after a design spar. The examples were
worked out by hand against `RowPacker` and the restart loop in
`src/renderer/raster_text.rs`; none has a test yet.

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
- [ ] **Edge pixels depend on atlas position** - at fractional scroll, a
  glyph packed against the texture border clamps to its edge texel, while
  one packed elsewhere filters into the transparent gutter (coverage 1
  versus 0.75 at a 0.25 px offset). Any repack can move a glyph between the
  two. Fix in `raster_text.wgsl` by making the exterior transparent
  everywhere: interpolate the local texel coordinate `u` with origin and
  size `n` passed flat, sample at `clamp(u, 0.5, n - 0.5)`, and multiply by
  `clamp(min(u, n - u) + 0.5, 0, 1)` for each axis. That equals bilinear
  filtering against a transparent border, down to one-texel glyphs. Test
  1x1, 1xN, Nx1, masks and translucent color at fractional scroll.
- [ ] **Renderers can evict each other at the size limit** - when the
  bitmaps of two renderers sharing an atlas fit separately but not together,
  each prepare repacks and discards the other's. The output is right, but
  every frame allocates a full-size texture and rasterizes again. Needs
  multiple atlas pages.
- [ ] **Clipped then visible in one cold prepare** - a key whose first
  occurrence is clipped is requested again for a visible one. If the host
  cannot produce it the second time, the glyph is missing until the next
  prepare, which replay refusal forces. Indexing occurrences by key would
  avoid it.
- [ ] **core-api.md describes iced as using explicit frames** - the inspected
  fork copy still calls `prepare` and renders cached uploads directly. Check
  against the fork's current state when the iced#1 migration lands.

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

- [ ] Texture fetch audit - verify no redundant loads in curve inner loop
- [ ] Branch divergence assessment - `abs(a.y) < 0.25` warp divergence
  between linear and quadratic paths. Confirm with Nsight/RGP if available.

### Correctness / reference sync

- [ ] **Diff against Slug reference** - check for upstream changes since
  translation. Key areas:
  - CalcRootCode: reference uses bitwise sign extraction (`asuint(y) >> 31`,
    single LOP3 on NVIDIA). Ours uses `select()`. Verify naga SPIR-V
    equivalence or switch to bitcast.
  - Dilation: reference uses dynamic vertex-shader dilation via inverse
    Jacobian. We use fixed 0.5px - compare quality and performance.

### Not worth pursuing

- Band split (dual-sort) - Lengyel removed it; hurts small text
- Supersampling - removed from reference; dilation handles it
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

- [ ] Texture growth stress test with CJK, mixed fonts
- [ ] **Unverified bold glyph artifacts** - a bottom artifact on bold `&`
  and a bottom-left one on bold `a` were reported before the CPU line
  perturbation was removed and the solver reworked, and never followed up.
  Check whether they still reproduce (a `brokkr visual` scene with bold
  `&` and `a`).

### Parked

- [ ] Color multiplication - `/ 255.0` → `* INV_255`. Cleanup, not priority.
