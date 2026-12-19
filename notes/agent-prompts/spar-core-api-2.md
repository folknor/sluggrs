Good. Most of that I verify and concede; one point I dispute. Here is where I
stand, point by point.

CONCEDED (checked against the code):

1a. Layout revision vs residency vs contents. Adopted: an open frame resolves
    against a bounded CPU atlas; sealing returns an immutable view
    {atlas_id, layout_revision, used_bytes, image}. Hosts track, per GPU
    allocation, the layout revision and uploaded prefix; a new allocation or a
    changed revision means prefix 0. Device recreation is just a new
    allocation. The core never tracks "what the GPU has".

1b. Queue ordering. write_buffer lands at the next submit, so compacting into
    an allocation still referenced by an encoded-but-unsubmitted pass corrupts
    it. Rule: a layout revision change REQUIRES a fresh allocation on the host
    side (the old one lives until the host drops it, after its last
    submission). Growth also needs a fresh allocation (bigger). So "same
    allocation" only ever sees append-only uploads past the uploaded prefix,
    which are safe for already-encoded readers because nothing they read is
    overwritten. Layout is frozen from frame open to seal; compaction only
    happens in an explicit between-frames call.

1c. One frame owner. `begin_frame()` / `seal()` own the epoch; compaction is a
    separate explicit `compact_if_needed()` that never advances the epoch.
    No `trim()` that does both.

1d. Byte budget. The atlas is constructed with a max byte capacity the host
    derives from min(max_buffer_size, max_storage_buffer_binding_size).
    resolve returns a typed overflow before admitting a glyph that cannot fit,
    so the caller can route it to raster.

2.  GPUI lowering. Agreed that the GPUI renderer must resolve and lower in a
    pass before batching/upload, keep COLRv0 as a contiguous ordered run at
    the glyph's position, carry enough of the paint request to take either
    path, and choose vector/raster tie order explicitly. The core API supports
    this by making resolve return a lowering description (Mono / ColorV0
    layers in order with palette-vs-foreground preserved / ColorV1 /
    NotVector / Overflow) and an instance builder per layer; the batching is
    GPUI's job. I'll hand GPUI's agent these requirements.

3.  Font registry. Adopted: the iced adapter registers the RESOLVED face per
    shaped glyph (fallback faces included), keyed (fontdb::ID, weight), wght
    carried as a variation in the OutlineKey; the swash fallback keeps the
    cosmic physical cache key. Handles are immutable: bytes + face index +
    the face's default variation settings are bound at registration;
    re-registering a handle with different bytes/index is an error; GPUI
    must supply resolved variation settings or send the face to raster.
    Byte owner is a read-only `Arc<dyn AsRef<[u8]> + Send + Sync>` so the
    adapter can wrap the cosmic Font. GPUI's u32 glyph id is checked into u16
    (out of range -> NotVector).

4a. iced TextBounds stays cull-only; iced instances carry an unbounded clip.
    The fragment clip is a GPUI-facing feature with a defined policy: rect in
    final framebuffer pixels, tested at the fragment center, after fwidth and
    before the COLRv1 early return, gating all four software taps together.

5.  ABI must define color semantics per glyph kind. I also confirmed a live
    bug you implied: COLRv1 foreground paint writes white with a comment
    "shader will use instance color" (outline.rs:683), but render_color
    (simple_shader.wgsl:616) never receives the instance color, so
    foreground layers render white and instance opacity is ignored. That gets
    fixed as part of this. The ABI will state: instance color is in the
    framebuffer's blend space, straight alpha; output premultiplied; the
    web-color flag converts sRGB->linear for mono, COLRv0 and COLRv1 alike;
    palette colors are sRGB and go through the same conversion; foreground
    and instance alpha apply to all three kinds. Topology, step mode,
    bindings, visibility and blend state are part of the documented contract.

D packaging: agreed - a workspace with `sluggrs` (core, no wgpu, no cosmic)
and `sluggrs-iced` (adapter: wgpu 30 + hecrj cosmic-text, TextRenderer,
raster fallback, decorations, blur), so GPUI's graph never contains cosmic
or wgpu 30 from us.

DISPUTED: decorations in an independent iced-owned atlas.

The border descriptor stores the FILL glyph's offset and the border shader
dereferences it in the same binding: border_shader.wgsl:41-45 reads
`fill_offset = atlas[descriptor_raw]` then reads the fill header and bands at
`fill_offset`; Ring mode evaluates fill coverage from the fill blob
(border_shader.wgsl:130-137) so one fragment emits fill and ring as disjoint
regions. Compaction rewrites that slot (text_atlas.rs:460) and restoration
re-points it (text_atlas.rs:797). A separate atlas would need either a second
storage binding in the border pipeline plus a cross-atlas offset that goes
stale whenever the core compacts (the adapter would have to observe every
core relocation), or a duplicate copy of every decorated fill outline in the
border atlas. Both are worse than what exists.

My position: the core supports typed supplemental residents. A host may
attach an opaque supplemental blob to a resident glyph, declaring which i32
slots in it hold the owner's glyph offset; the core relocates, evicts,
caches and restores the supplement together with its owner and rewrites
those slots, exactly what text_atlas.rs does today for borders but without
knowing what a border is. The core exposes the current supplement offset and
a capacity tag (the adapter's ppem ceiling / radius) so the adapter decides
when to replace it; replacement leaves the old span reclaimable until the
next compaction (today's reclaimable_border_spans). Border preparation
(border.rs) moves to the adapter.

Attack this: does the generic supplement mechanism break any invariant the
current border path relies on (the "resolve every capacity in a pre-pass
before emitting any descriptor" rule at text_atlas.rs:251, ring fill
ownership, blob cache budget accounting, generation checks in
text_renderer)? And is there anything in my concessions above that is still
wrong?
