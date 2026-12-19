# WORK

Generalize text borders into ordered text decorations: outline-only
(hollow) text, hard offset shadows, and blurred shadows.

## Status

- DONE: the blob-capacity prerequisite (font-unit capacities, aggregated
  independently, resolved once per key, lookup-only emission).
- DONE: the decoration list and hard offset shadows. `TextArea` carries
  `decorations: &[TextDecoration { color, spread, offset }]`; all of an
  area's decorations share one instance range with a per-draw uniform;
  order is back-to-front like CSS; culling uses directional extents.
- DONE: outline-only (hollow) text. `DecorationMode::Ring` emits the
  ring and the fill from one fragment as a disjoint partition, with the
  covered glyphs withheld from the normal pipeline and draw runs that
  preserve mono/COLR order.
- DONE: blurred shadows. `TextDecoration::blur` above zero routes the
  decoration through a mask render, a separable Gaussian, and a tinted
  composite. `prepare` now takes `&mut CommandEncoder` and CALLERS MUST
  SUBMIT IT - preparing into one encoder and rendering into another
  silently drops every blur pass.
- TODO: the iced fork constructs `TextArea` without the decorations field
  and has not compiled against sluggrs HEAD since the border feature
  landed. It needs `decorations: &[]`.

Do NOT run cargo or brokkr; the orchestrator runs all builds, tests, and
formatting. Read and write code only. Do not commit. Do not touch
`repos/`, `.review.toml`, or markdown files other than this one.

## Background

`TextArea` currently carries `Option<TextBorder { color, width }>`. The
border is drawn as a solid dilated underlay of each eligible monochrome
vector glyph, in border color, before that area's fills; see the shipped
design notes in git history for the blob and certification details.

We are adding the three text-decoration features CSS authors actually
use, in this order:

1. Outline-only (hollow) text: a fill that does not paint, so only the
   outline shows. The CSS `-webkit-text-fill-color` effect.
2. Hard offset shadow: color plus `dx`/`dy`, no blur.
3. Blurred shadow: the real CSS `text-shadow`.

Deps stay pinned (wgpu 29, skrifa 0.40, cosmic-text 0.19). Pre-1.0:
breaking the public surface, including the iced-facing `prepare`
signature, is acceptable where it is the right shape.

## Prerequisite bug: border blob capacity aggregation

`text_renderer.rs` builds `border_requirements: FxHashMap<GlyphKey,
(f32, f32)>` by maximizing ppem and pixel radius INDEPENDENTLY and then
resolving that pair. `text_atlas::resolve_border_blob` derives
`required_units = wanted_bucket * units_per_em / ppem`, so pairing the
maximum ppem with the maximum pixel radius yields the SMALLEST unit
radius. A glyph appearing in one frame at two bordered sizes therefore
gets a pre-pass blob that is under-provisioned for the smaller size.

Emission then calls `resolve_border_glyph` again per instance at that
instance's real ppem, the `grid_radius_units` check fails, and the blob
is rebuilt - the same-frame supersession the pre-pass comment says it
exists to prevent.

Consequence, stated precisely: each emitted instance still receives a
descriptor that satisfied its own request at emission time, and replaced
blobs stay resident in retained texels, so no undersized grid is ever
sampled and outlines do not truncate. The damage is repeated
preparation, duplicate atlas storage, rebuilds recurring every frame,
and premature `AtlasFull`.

Fix, and do this FIRST because the decoration work builds on it:

- Aggregate two independent capacities per `GlyphKey`: the maximum ppem
  needed for boundary accuracy, and the maximum required radius IN FONT
  UNITS for distance queries (fold the existing pixel-radius bucketing
  into the unit-radius computation, or drop that redundant metadata
  consistently).
- Resolve once per key from those two independent capacities. The blob
  builder must accept them independently instead of deriving both from
  one `(ppem, radius_px)` pair.
- Emission becomes lookup-only. Delete the per-instance re-resolution at
  the three call sites.
- One blob per key is sufficient: a boundary refined at the maximum ppem
  is valid at every lower ppem, and a grid covering the maximum unit
  radius covers every smaller query. Replacement is growth-only -
  preserve existing capacities.

## Agreed design

Settled by spar; do not relitigate the mechanism. Correctness gaps in
the mechanism are still worth raising.

### Two execution kinds, not one primitive

A signed-distance field supports morphological effects (dilation,
erosion, rings) but NOT convolution. A Gaussian shadow is a convolution
of the glyph mask; a falloff over nearest-boundary distance is a
feathered dilation and differs visibly on real glyphs: counters in `e`,
`a`, `8`, `@` haze shut under a true blur but not under an SDF; thin
stems and small punctuation lose peak opacity under a true blur and do
not under an SDF; energy accumulates in the concavities of `V`, `W`,
`M`; and tightly kerned or overlapping glyphs blur as one combined mask
rather than as independent per-glyph shadows. Substituting a
Gaussian-shaped falloff `exp(-d^2/2s^2)` does not fix this - it is still
a function of one nearest distance, not an integral over coverage.

So the decoration list holds two kinds of entry:

- **Analytic decorations** (solid dilation, hard offset shadow, ring),
  which reuse the existing border blob and border pipeline.
- **Filtered shadows** (blur), which are a mask-render plus separable
  blur at AREA granularity.

### API shape (`types.rs`)

`TextArea` carries an ordered decoration list replacing
`Option<TextBorder>`. Analytic entries carry `{ color, offset: [f32; 2],
spread: f32, mode: Solid | Ring }`; filtered entries carry
`{ color, offset: [f32; 2], sigma: f32 }`.

- Today's border is `{ Solid, offset 0, spread: width }` and must render
  unchanged.
- Widths, offsets and sigma are LOGICAL pixels, multiplied by
  `TextArea::scale` exactly once on the CPU, validated on the physical
  result (non-finite, negative => that decoration is dropped).
- **Order is back-to-front, matching CSS**: the FIRST entry in a CSS
  `text-shadow` list paints on TOP of later ones. Define the list
  explicitly so authors do not get the reverse of what they expect.
- Negative `spread` (erosion) is NOT supported in this pass. Reject it
  in validation rather than leaving it to the dilation formula, which
  only handles positive growth and would need different quad
  construction.
- Fill color semantics must be stated explicitly: whether it overrides
  per-glyph rich-text colors, only replaces `default_color`, recolors
  `use_foreground` COLR layers, or applies to monochrome vector glyphs
  only. A transparent fill cannot make a COLRv1 emoji hollow and the
  ring path cannot decorate one.

### Hollow text: one combined fragment, not two draws

Ring coverage subtracted from outer coverage does NOT compose correctly
under source-over. With `o` outer, `f` fill, ring `r = o - f`, drawn
ring-then-fill, the composite alpha is `f + (o-f)(1-f) = o - f(o-f)`,
which equals `o` only when `f = 0` or `f = o`. At an inner edge with
`o = 1, f = 0.5` it gives `0.75`: a coverage deficit. Exactness in `f`
moves the error, it does not remove it.

A compensated two-draw form exists (underlay alpha
`q = b(o-f)/(1-a*f)`, then fill at `a*f`) and is algebraically valid,
but it makes the underlay depend on the specific fill that follows it,
and the area-wide underlay phase lets another glyph's fill intervene.
Rejected.

**Therefore**: ring and fill are emitted by ONE fragment that computes
both contributions and returns the disjoint partition

```
premultiplied rgb = fill_rgb * a*f + ring_rgb * b*(o-f)
alpha             = a*f + b*(o-f)
```

and the ordinary fill draw OMITS those glyphs. This supports translucent
fill rather than refusing it. Requirements:

- The border module already concatenates the whole normal shader
  (`lib.rs`), so `render_single` and the banding helpers are compiled in
  and reachable - no shared-source refactor needed. What is missing is
  that `vs_border` does not emit the fill-side varyings and `fs_border`
  never calls the evaluator.
- Matching the fill's coverage means matching its whole policy: the
  extra sampling below 16 ppem and the brightness-dependent stem
  darkening below 48 ppem, with fill color as an input.
- There is a real coordinate mismatch to reproduce: `vs_main` divides
  its half-pixel UV expansion by `max(screen_rect.zw, 1)` while
  `vs_border` divides by the actual dimensions with a near-zero guard,
  so sub-pixel glyph dimensions get different interpolated coordinates
  and derivatives.
- `f <= o` is NOT guaranteed at small spread with stem darkening. Apply
  an explicit nesting rule `effective_outer = max(sdf_outer, f)`,
  accepting that it can enlarge the effective outer edge.
- For an OPAQUE fill the shipped solid underlay is already exactly
  right; Ring is only required for zero-alpha or translucent fills.
- A zero-alpha normal draw should be omitted rather than emitted, since
  zero color output does not disable depth or stencil side effects.

### Ring mode: the settled execution model

Ring is a per-decoration mode alongside Solid. A Ring decoration's draw
emits BOTH the ring and the fill for the mono glyphs it covers, as the
disjoint partition above, and those glyphs are then omitted from the
ordinary fill draw.

Three API constraints, each because the execution model cannot render
the alternative correctly. Reject at validation, do not silently
tolerate:

- **At most one Ring per area.** Two Rings would each emit the fill, and
  the fill would composite twice.
- **Ring requires `offset == [0, 0]`.** One fragment cannot emit a ring
  at one screen position and a fill at another. Supporting an offset
  Ring would need a quad covering the union of fill and ring support,
  separate fill and ring coordinates (or undoing the offset in em
  units), and derivatives that still match `vs_main`.
- **Ring must be the topmost decoration**, i.e. first in the
  back-to-front list. If a lower Ring owned the fill, a later Solid
  decoration would paint over that fill.

**Ordering is by RUNS, not by category.** Partitioning an area into
"all mono" then "all COLR" reorders glyphs, and that is observable:
quads overlap through negative letter spacing, explicit glyph offsets,
combining marks, fallback shaping, overhanging bounds, glyphs sharing
coordinates, and simply through overlapping antialiasing fringes. It
can also change depth/stencil results, since the normal pipeline
inherits caller-provided depth/stencil state. So emit an
order-preserving sequence of runs - COLR run, combined mono run, COLR
run, ... - coalescing adjacent instances of the same execution kind.
The cached instance list stays canonical and glyph-ordered; execution
kind is metadata over it.

**Suppression must be by draw selection, not by paint.** A zero-alpha
fill does not make the normal draw a no-op: the pipeline still performs
caller depth writes and stencil operations on covered fragments. For a
partially transparent fill, drawing twice gives `x + x(1-x)` rather than
`x`, and even an opaque fill is doubled along its antialiased fringe
where coverage is fractional. Discarding inside `fs_main` has the same
depth/stencil hazard. Select the pipeline instead.

**Mode is draw topology, not geometry.** Solid -> Ring at equal spread
and offset leaves the culling envelope, the distance-query radius, the
boundary accuracy requirement and the border descriptor all unchanged,
so it is not a geometry miss and forces no blob rebuild. But it is not
paint either: it changes which pipeline supplies the fill, which normal
instances are omitted, and which runs are emitted. Rebuild the ordered
draw plan on a mode change; keep the cached instance list canonical so
the two concepts do not get conflated.

**What the combined fragment must reproduce**, so its `f` equals what
the normal pipeline would have produced for the same fragment. From
`vs_main`: the fill glyph header via the descriptor's `fill_offset`,
`em_rect`, `band_transform`, `band_max`, the fill data base
(`fill_offset + GLYPH_HEADER_TEXELS`), instance color, stable instance
ppem, and the same `em_size / max(screen_rect.zw, vec2(1.0))` mapping.
From `fs_main`: `ems_per_pixel = max(fwidth(render_coord), 1/65536)`;
mask `band_max.y` with `0x00FF`; `render_single` for the center sample;
below 16 ppem the four diagonal samples at `d = ems_per_pixel / 3`
averaged and blended by `smoothstep(16, 8, ppem)`; below 48 ppem
`darken(coverage, brightness, ppem)` with brightness from the
UNCONVERTED fill RGB; and the Web-mode `pow(rgb, 2.2)` conversion,
which the ring paint needs too. All of it is reachable - the border
module concatenates the whole normal shader.

### Offset shadows

- Offset MUST NOT enter the blob radius requirement. It translates the
  quad; it does not change which glyph-space boundary is nearest. The
  radius requirement stays `spread + AA support`.
- `vs_border` currently dilates by exactly `width_px + 0.5`. The quad
  dilation and texcoord expansion must use the decoration's COMPLETE
  finite support or the fragment falloff is clipped at the quad edge.
- Because border instances carry the same `screen_rect` as the fill and
  dilate in the vertex shader, moving offset and dilation into the
  per-draw uniform lets ALL analytic decorations of an area draw the
  SAME instance range with only a uniform rebind. Do not duplicate the
  instance stream per decoration.

### Blur: encoding phase

There is currently nowhere to encode blur passes: `prepare_with_depth`
takes `&CommandEncoder` (immutable, unused) and `render` takes
`&mut RenderPass`. A pass cannot begin on a shared encoder, nor inside
an active pass.

**Change `prepare` and `prepare_with_depth` to take
`&mut CommandEncoder`**, and encode the mask and blur passes there,
after preparation and resource uploads complete. `render` then
composites the prepared shadow texture inside the caller's pass. This
keeps the existing division (preparation produces what rendering
consumes) and leaves submission ordering with the caller. Creating a
private encoder inside `prepare` is possible but forfeits that ordering
against unsubmitted caller work; rejected.

The iced fork calls this surface and must be updated to match. It pins
sluggrs by git rev, so the rev must be bumped once this lands and is pushed.

Correctness details:

- Build the mask from every source glyph that can contribute THROUGH the
  kernel, including sources outside the area bounds. Clip the final
  shadow to the area bounds; clipping the source mask first cuts off
  contributions near the edge.
- A Gaussian has infinite support. Define an explicit finite-support
  cutoff proportional to sigma; culling, texture sizing, and allocation
  all derive from it.
- Intermediate textures and their inputs must stay valid until the
  encoded work executes; a second `prepare` before submission must not
  reuse that storage or overwrite those uniforms.
- Per-glyph blur is a DIFFERENT semantic and cannot silently substitute:
  independently blurred glyphs composited source-over do not equal a
  blur of the combined mask.

### Culling and the retained cache

- Culling needs DIRECTIONAL extents, not one scalar margin. For a
  decoration with offset `(dx, dy)` and support radius `r`:
  `left = max(0, r - dx)`, `right = max(0, r + dx)`,
  `top = max(0, r - dy)`, `bottom = max(0, r + dy)` (positive `dy`
  down), unioned component-wise across the list. A scalar
  `r + max(|dx|, |dy|)` is conservative but wrong as the cache
  invariant: flipping offset DIRECTION at constant magnitude reveals
  candidates on the opposite side.
- `run_is_visible` takes a symmetric vertical margin today and must take
  top and bottom extents separately; `vector_rect_visible` and
  `re_cull_vector_instances` need all four.
- Keep candidate-envelope validity and blob-capacity validity as
  SEPARATE checks. An unchanged envelope does not prove descriptor
  validity: a far-offset narrow decoration and a centered wide one can
  share an envelope while needing different grid radii. Conversely a
  changed envelope only forces a fresh walk when the retained candidates
  cannot prove coverage of the new envelope - a complete cache can be
  re-culled.
- Fill color is NOT paint-only. `fs_main` derives stem darkening from
  fill RGB brightness, so changing fill color can change COVERAGE, not
  just paint. Any cache path treating color as a uniform-only update is
  wrong.
- Decoration order and uniform order are part of the rebuilt draw
  metadata even when no vertex upload happens.
- Depth: analytic decoration draws test depth without writing. Multiple
  draws at one glyph depth interact with earlier area fills and
  caller-owned depth. A filtered-shadow composite has no unique
  source-glyph depth once masks overlap; state its depth semantic
  explicitly.

### Known pre-existing hole: the global raster tail

`render()` collects every area's raster-fallback glyphs and draws them
AFTER all vector draws, so area A's bitmap glyph already lands over area
B's fill. Decorations widen the consequences (area B's shadow cannot sit
beneath area B's raster glyph while respecting A/B order) but do not
create the bug. Fixing it means per-area raster ranges inside the same
ordered draw graph. If decorations stay monochrome-vector-only, say so
in the API docs; that still does not repair cross-area raster ordering.
Record it; do not silently rely on the current ordering.

## Recorded, not fixed

A filtered shadow over an area whose glyphs sit at DIFFERENT depths is
split into one mask per depth, so each is occluded at its own depth. That
is not the same picture as blurring the union: where two partitions'
shadows overlap on screen they composite source-over and read darker
than a single blur of the combined mask would. One composite quad
carries one depth, so the two properties cannot both hold; occlusion was
judged the more visible error. Partitions are ordered farthest-first so
the result is at least deterministic. Reaching it needs an area whose
glyphs carry different metadata and whose shadows overlap.

The `&mut CommandEncoder` contract is documented on `prepare` but not
enforced: a caller who submits a different encoder gets silently empty
shadows and no error.

WGSL `select` does not short-circuit, so the blur's zero-extension still
issues a texture fetch for every out-of-domain tap and discards it. A
cost, not a fault.


The solid underlay is not an exact disjoint partition where BOTH
coverages are partial: `f + o(1-f)` can exceed `o`. Under an idealized
shared distance ramp, `spread >= 1` physical pixel guarantees `o = 1`
wherever `f > 0` and the artifact vanishes. That bound does NOT transfer
strictly to the shipped shaders, which use analytic ray coverage plus
optional extra samples on one side and an approximate Euclidean boundary
distance on the other. The honest statement: the artifact is
concentrated at narrow borders and the ideal threshold is one physical
pixel, times `TextArea::scale`.
