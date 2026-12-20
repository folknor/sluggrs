//! Integration tests for TextAtlas trim() semantics and storage-buffer growth invariants.
//!
//! These tests require a wgpu Device and Queue (GPU or software renderer).
//! They are marked #[ignore] because CI environments may lack GPU/software
//! rendering support. Run manually with:
//!
//!     cargo test --test atlas_lifecycle_test -- --ignored --nocapture

use cosmic_text::{Attrs, Buffer, FontSystem, Metrics, Shaping};
use sluggrs_cosmic::{
    Cache, ColorMode, RenderError, Resolution, SwashCache, TextArea, TextAtlas, TextBounds,
    TextRenderer, Viewport,
};

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn create_test_device() -> (wgpu::Device, wgpu::Queue) {
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
    let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
        power_preference: wgpu::PowerPreference::LowPower,
        compatible_surface: None,
        force_fallback_adapter: true,
        apply_limit_buckets: false,
    }))
    .expect("Failed to find adapter - this test requires a GPU or software renderer");

    pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default()))
        .expect("Failed to create device")
}

/// Set up the full rendering pipeline objects needed to exercise TextAtlas
/// through the public TextRenderer::prepare API.
struct TestHarness {
    device: wgpu::Device,
    queue: wgpu::Queue,
    cache: Cache,
    atlas: TextAtlas,
    renderer: TextRenderer,
    viewport: Viewport,
    font_system: FontSystem,
    swash_cache: SwashCache,
}

impl TestHarness {
    fn new() -> Self {
        Self::with_initial_buffer_capacity(131_072)
    }

    /// Harness with a deterministic FontSystem built only from bundled fonts
    /// (no host font discovery), for tests whose glyph routing must not
    /// depend on the machine (e.g. COLRv0 emoji restoration).
    fn with_bundled_fonts(initial_buffer_capacity: u32, fonts: &[&[u8]]) -> Self {
        let mut harness = Self::with_initial_buffer_capacity(initial_buffer_capacity);
        let mut db = cosmic_text::fontdb::Database::new();
        for data in fonts {
            db.load_font_data(data.to_vec());
        }
        harness.font_system = FontSystem::new_with_locale_and_db("en-US".to_string(), db);
        harness
    }

    fn with_initial_buffer_capacity(initial_buffer_capacity: u32) -> Self {
        let (device, queue) = create_test_device();
        let cache = Cache::new(&device);
        let format = wgpu::TextureFormat::Bgra8UnormSrgb;
        let mut atlas = TextAtlas::with_initial_buffer_capacity(
            &device,
            &cache,
            format,
            ColorMode::Accurate,
            initial_buffer_capacity,
        );
        let renderer =
            TextRenderer::new(&mut atlas, &device, wgpu::MultisampleState::default(), None);
        let mut viewport = Viewport::new(&device, &cache);
        viewport.update(
            &queue,
            Resolution {
                width: 800,
                height: 600,
            },
        );
        let font_system = FontSystem::new();
        let swash_cache = SwashCache::new();

        Self {
            device,
            queue,
            cache,
            atlas,
            renderer,
            viewport,
            font_system,
            swash_cache,
        }
    }

    /// Prepare a text area containing the given string. Returns Ok(()) on success.
    /// This drives glyph extraction, outline preparation, and atlas upload
    /// through the public TextRenderer::prepare path.
    fn prepare_text(&mut self, text: &str) -> Result<(), sluggrs_cosmic::PrepareError> {
        let metrics = Metrics::new(24.0, 30.0);
        let mut buffer = Buffer::new(&mut self.font_system, metrics);
        buffer.set_text(text, &Attrs::new(), Shaping::Advanced, None);
        buffer.shape_until_scroll(&mut self.font_system, false);

        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor { label: None });

        let text_area = TextArea {
            buffer: &buffer,
            left: 0.0,
            top: 0.0,
            scale: 1.0,
            bounds: TextBounds {
                left: 0,
                top: 0,
                right: 800,
                bottom: 600,
            },
            default_color: cosmic_text::Color::rgb(0, 0, 0),
            decorations: &[],
        };

        self.renderer.prepare(
            &self.device,
            &self.queue,
            &mut encoder,
            &mut self.font_system,
            &mut self.atlas,
            &self.viewport,
            [text_area],
            &mut self.swash_cache,
        )
    }

    fn render(&self, atlas: &TextAtlas) -> Result<(), RenderError> {
        let target = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("atlas lifecycle render target"),
            size: wgpu::Extent3d {
                width: 800,
                height: 600,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Bgra8UnormSrgb,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        });
        let view = target.create_view(&wgpu::TextureViewDescriptor::default());
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("atlas lifecycle render encoder"),
            });
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("atlas lifecycle render pass"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &view,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                    store: wgpu::StoreOp::Store,
                },
                depth_slice: None,
            })],
            ..Default::default()
        });
        self.renderer.render(atlas, &self.viewport, &mut pass)
    }
}

#[test]
#[ignore = "Requires GPU or software renderer (wgpu adapter)"]
fn explicit_frame_plans_shared_borders_and_replays_cached_streams() {
    use sluggrs_cosmic::TextDecoration;

    let mut h = TestHarness::with_bundled_fonts(
        131_072,
        &[include_bytes!("../../../examples/fonts/InterVariable.ttf")],
    );
    let mut second = TextRenderer::new(
        &mut h.atlas,
        &h.device,
        wgpu::MultisampleState::default(),
        None,
    );
    let mut buffer = Buffer::new(&mut h.font_system, Metrics::new(24.0, 30.0));
    buffer.set_text("A", &Attrs::new(), Shaping::Advanced, None);
    buffer.shape_until_scroll(&mut h.font_system, false);
    let color = cosmic_text::Color::rgb(255, 255, 255);
    let narrow = [TextDecoration::outline(color, 1.0)];
    let wide = [TextDecoration::outline(color, 9.0)];
    let area = |decorations| TextArea {
        buffer: &buffer,
        left: 0.0,
        top: 0.0,
        scale: 1.0,
        bounds: TextBounds {
            left: 0,
            top: 0,
            right: 800,
            bottom: 600,
        },
        default_color: color,
        decorations,
    };

    let mut encoder = h.device.create_command_encoder(&Default::default());
    h.atlas.begin_frame();
    for (renderer, decoration) in [(&mut h.renderer, &narrow[..]), (&mut second, &wide[..])] {
        renderer
            .record_with_depth(
                &h.queue,
                &mut h.font_system,
                &mut h.atlas,
                &h.viewport,
                [area(decoration)],
                |_| 0.0,
            )
            .expect("record fill");
    }
    assert!(!h.renderer.prepared_instances().is_empty());
    assert_eq!(h.render(&h.atlas), Err(RenderError::RemovedFromAtlas));
    h.atlas.finish_frame(
        &h.device,
        &h.queue,
        &mut encoder,
        [&mut h.renderer, &mut second],
    );
    assert_eq!(h.render(&h.atlas), Ok(()));
    let shared_size = h.atlas.buffer_elements_used();

    let mut reference = TextAtlas::new(
        &h.device,
        &h.queue,
        &h.cache,
        wgpu::TextureFormat::Bgra8UnormSrgb,
    );
    let mut reference_renderer = TextRenderer::new(
        &mut reference,
        &h.device,
        wgpu::MultisampleState::default(),
        None,
    );
    reference_renderer
        .prepare(
            &h.device,
            &h.queue,
            &mut encoder,
            &mut h.font_system,
            &mut reference,
            &h.viewport,
            [area(&wide)],
            &mut h.swash_cache,
        )
        .expect("prepare widest use alone");
    assert_eq!(shared_size, reference.buffer_elements_used());

    h.atlas.trim();
    h.atlas.begin_frame();
    h.renderer
        .replay(&mut h.atlas, &h.viewport)
        .expect("replay narrow stream");
    second
        .replay(&mut h.atlas, &h.viewport)
        .expect("replay wide stream");
    h.atlas.finish_frame(
        &h.device,
        &h.queue,
        &mut encoder,
        [&mut h.renderer, &mut second],
    );
    assert_eq!(shared_size, h.atlas.buffer_elements_used());
    assert_eq!(h.render(&h.atlas), Ok(()));
}

#[test]
#[ignore = "Requires GPU or software renderer (wgpu adapter)"]
fn render_rejects_different_atlas_and_accepts_constructor_atlas() {
    let mut h = TestHarness::with_bundled_fonts(
        131_072,
        &[include_bytes!("../../../examples/fonts/InterVariable.ttf")],
    );
    h.prepare_text("paired vector text")
        .expect("prepare with atlas A should succeed");
    assert!(
        !h.renderer.prepared_instances().is_empty(),
        "pairing test needs at least one prepared vector instance"
    );
    let atlas_b = TextAtlas::with_initial_buffer_capacity(
        &h.device,
        &h.cache,
        wgpu::TextureFormat::Bgra8UnormSrgb,
        ColorMode::Accurate,
        131_072,
    );

    assert_eq!(h.render(&atlas_b), Err(RenderError::RemovedFromAtlas));
    assert_eq!(h.render(&h.atlas), Ok(()));
}

#[test]
#[ignore = "Requires GPU or software renderer (wgpu adapter)"]
fn prepare_rejects_different_atlas_than_constructor() {
    let mut h = TestHarness::with_bundled_fonts(
        131_072,
        &[include_bytes!("../../../examples/fonts/InterVariable.ttf")],
    );
    let mut atlas_b = TextAtlas::with_initial_buffer_capacity(
        &h.device,
        &h.cache,
        wgpu::TextureFormat::Bgra8UnormSrgb,
        ColorMode::Accurate,
        131_072,
    );
    let mut buffer = Buffer::new(&mut h.font_system, Metrics::new(24.0, 30.0));
    buffer.set_text("paired vector text", &Attrs::new(), Shaping::Advanced, None);
    buffer.shape_until_scroll(&mut h.font_system, false);
    let mut encoder = h
        .device
        .create_command_encoder(&wgpu::CommandEncoderDescriptor { label: None });
    let text_area = TextArea {
        buffer: &buffer,
        left: 0.0,
        top: 0.0,
        scale: 1.0,
        bounds: TextBounds {
            left: 0,
            top: 0,
            right: 800,
            bottom: 600,
        },
        default_color: cosmic_text::Color::rgb(0, 0, 0),
        decorations: &[],
    };

    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        h.renderer.prepare(
            &h.device,
            &h.queue,
            &mut encoder,
            &mut h.font_system,
            &mut atlas_b,
            &h.viewport,
            [text_area],
            &mut h.swash_cache,
        )
    }));
    let payload = result.expect_err("prepare with atlas B must panic");
    let message = payload
        .downcast_ref::<String>()
        .map(String::as_str)
        .or_else(|| payload.downcast_ref::<&str>().copied())
        .unwrap_or("");
    assert!(
        message.contains("TextAtlas used to construct"),
        "unexpected panic message: {message}"
    );

    // The assertion fires before any state mutation, so the renderer must
    // remain fully usable with its constructor atlas.
    h.prepare_text("paired vector text")
        .expect("prepare with the constructor atlas must still succeed");
    assert!(
        !h.renderer.prepared_instances().is_empty(),
        "recovery prepare should emit vector instances"
    );
}

#[test]
#[ignore = "Requires GPU or software renderer (wgpu adapter)"]
fn render_rejects_compacted_generation_until_reprepared() {
    let mut h = TestHarness::with_initial_buffer_capacity(256);
    h.prepare_text(concat!(
        "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789",
        "!@#$%^&*()_+-=[]{}|;':\",./<>?",
        "\u{00C0}\u{00C1}\u{00C2}\u{00C3}\u{00C4}\u{00C5}\u{00C6}\u{00C7}",
        "\u{00C8}\u{00C9}\u{00CA}\u{00CB}\u{00CC}\u{00CD}\u{00CE}\u{00CF}",
    ))
    .expect("prepare set A should succeed");
    h.atlas.trim();
    h.prepare_text("42").expect("prepare set B should succeed");
    let generation = h.atlas.generation();
    h.atlas.trim();
    assert_ne!(
        h.atlas.generation(),
        generation,
        "compaction should change generation"
    );
    assert_eq!(h.render(&h.atlas), Err(RenderError::RemovedFromAtlas));
    h.prepare_text("42").expect("re-prepare should succeed");
    assert_eq!(h.render(&h.atlas), Ok(()));
}

// ---------------------------------------------------------------------------
// Test 1: trim() retains cached glyphs
// ---------------------------------------------------------------------------

#[test]
#[ignore = "Requires GPU or software renderer (wgpu adapter)"]
fn trim_retains_cached_glyphs() {
    let mut h = TestHarness::new();

    // Upload glyphs for "Hello" into the atlas
    h.prepare_text("Hello")
        .expect("First prepare should succeed");

    // Trim the atlas - since trim() is documented to retain cached data,
    // subsequent prepare of the same text should still succeed without
    // needing to re-extract outlines.
    h.atlas.trim();

    // Prepare the same text again. If trim() had cleared the glyph cache,
    // this would still work (re-extraction), but we verify it does not panic
    // and succeeds cleanly.
    h.prepare_text("Hello")
        .expect("Prepare after trim() should succeed");

    // Prepare different text that shares some glyphs with the first batch
    // ("l" and "o" overlap with "Hello"). This exercises the cache-hit path
    // for previously uploaded glyphs that survived trim().
    h.prepare_text("lo world")
        .expect("Prepare with overlapping glyphs after trim() should succeed");
}

// ---------------------------------------------------------------------------
// Test 2: Storage-buffer growth preserves offsets (observable via stable rendering)
// ---------------------------------------------------------------------------

#[test]
#[ignore = "Requires GPU or software renderer (wgpu adapter)"]
fn buffer_growth_preserves_offsets() {
    let mut h = TestHarness::with_initial_buffer_capacity(256);

    // Upload a batch of glyphs that will be cached
    h.prepare_text("ABCDEFGHIJ")
        .expect("Initial prepare should succeed");
    let generation_before_growth = h.atlas.generation();

    // Now upload a large number of distinct glyphs to force storage-buffer growth.
    // The test uses a 256-texel initial buffer.
    // Each glyph uses ~2 texels per curve and typical glyphs have 10-40 curves,
    // so ~20-80 texels per glyph. The distinct glyphs below overflow the
    // small initial buffer.
    //
    // We use a wide variety of Unicode characters to maximize distinct glyph IDs.
    // The system font should cover basic Latin, extended Latin, and common symbols.
    let growth_text = concat!(
        "ABCDEFGHIJKLMNOPQRSTUVWXYZ",
        "abcdefghijklmnopqrstuvwxyz",
        "0123456789",
        "!@#$%^&*()_+-=[]{}|;':\",./<>?",
        // Extended Latin characters (if the system font supports them)
        "\u{00C0}\u{00C1}\u{00C2}\u{00C3}\u{00C4}\u{00C5}\u{00C6}\u{00C7}",
        "\u{00C8}\u{00C9}\u{00CA}\u{00CB}\u{00CC}\u{00CD}\u{00CE}\u{00CF}",
        "\u{00D0}\u{00D1}\u{00D2}\u{00D3}\u{00D4}\u{00D5}\u{00D6}\u{00D8}",
        "\u{00D9}\u{00DA}\u{00DB}\u{00DC}\u{00DD}\u{00DE}\u{00DF}",
        "\u{00E0}\u{00E1}\u{00E2}\u{00E3}\u{00E4}\u{00E5}\u{00E6}\u{00E7}",
        "\u{00E8}\u{00E9}\u{00EA}\u{00EB}\u{00EC}\u{00ED}\u{00EE}\u{00EF}",
        "\u{00F0}\u{00F1}\u{00F2}\u{00F3}\u{00F4}\u{00F5}\u{00F6}\u{00F8}",
        "\u{00F9}\u{00FA}\u{00FB}\u{00FC}\u{00FD}\u{00FE}\u{00FF}",
    );

    h.prepare_text(growth_text)
        .expect("Growth prepare should succeed");

    // Deferred growth must not bump the generation: glyph offsets stay
    // valid, and a bump here would make an immediate render() fail with
    // RemovedFromAtlas.
    assert_eq!(
        h.atlas.generation(),
        generation_before_growth,
        "buffer growth must not increment the atlas generation"
    );

    // Now re-prepare the original text. If buffer growth had corrupted the
    // earlier glyph entries (e.g. stale glyph_offset pointing into a destroyed
    // buffer), this would produce incorrect GlyphInstances or panic.
    // The atlas caches entries by GlyphKey, so previously uploaded glyphs
    // should still reference valid offsets after growth because the complete
    // CPU-side data copy is flushed into the replacement buffer.
    h.prepare_text("ABCDEFGHIJ")
        .expect("Re-prepare after growth should succeed");
}

// ---------------------------------------------------------------------------
// Test 3: Multiple trim cycles don't corrupt state
// ---------------------------------------------------------------------------

#[test]
#[ignore = "Requires GPU or software renderer (wgpu adapter)"]
fn multiple_trim_cycles_stable() {
    let mut h = TestHarness::new();

    // Simulate multiple frame cycles where trim() is called each frame
    for i in 0..5 {
        let text = match i % 3 {
            0 => "Frame zero text",
            1 => "Different frame one",
            _ => "Yet another frame",
        };

        h.prepare_text(text)
            .unwrap_or_else(|_| panic!("Prepare at cycle {i} should succeed"));
        h.atlas.trim();
    }

    // Final prepare after several trim cycles should still work
    h.prepare_text("Final text after many trims")
        .expect("Final prepare should succeed");
}

// ---------------------------------------------------------------------------
// Test 4: trim() on empty atlas is safe
// ---------------------------------------------------------------------------

#[test]
#[ignore = "Requires GPU or software renderer (wgpu adapter)"]
fn trim_empty_atlas_is_safe() {
    let mut h = TestHarness::new();

    // Trim before any glyphs have been uploaded
    h.atlas.trim();

    // Atlas should still be usable after trimming empty state
    h.prepare_text("Works after empty trim")
        .expect("Prepare after trimming empty atlas should succeed");
}

// ---------------------------------------------------------------------------
// Test 5: Growth + trim interleaved
// ---------------------------------------------------------------------------

#[test]
#[ignore = "Requires GPU or software renderer (wgpu adapter)"]
fn growth_then_trim_then_more_glyphs() {
    // Small initial capacity so this glyph count actually forces growth.
    let mut h = TestHarness::with_initial_buffer_capacity(256);

    // Force storage-buffer growth with many distinct glyphs.
    let many_chars: String = ('A'..='z').collect();
    h.prepare_text(&many_chars)
        .expect("Initial large prepare should succeed");

    // Trim
    h.atlas.trim();

    // Add more glyphs (these may land in the grown buffer)
    h.prepare_text("0123456789!@#$%")
        .expect("Prepare after growth+trim should succeed");

    // Trim again
    h.atlas.trim();

    // Verify everything still works
    h.prepare_text("Final check")
        .expect("Final prepare should succeed");
}

// ---------------------------------------------------------------------------
// Test 6: trim() does not reset when the buffer has not grown
// ---------------------------------------------------------------------------

#[test]
#[ignore = "Requires GPU or software renderer (wgpu adapter)"]
fn trim_does_not_reset_without_buffer_growth() {
    let mut h = TestHarness::new();

    // Upload a small number of glyphs - not enough to trigger buffer growth.
    h.prepare_text("Hi").expect("Prepare should succeed");

    let glyph_count_before = h.atlas.glyph_count();
    assert!(glyph_count_before > 0);

    // Trim with no glyphs marked as in-use (we didn't call prepare again
    // after the last trim). Even though in_use < cached / 2, the buffer has
    // not reached the reset threshold, so no reset should happen.
    h.atlas.trim();

    // Glyphs should still be cached
    assert_eq!(
        h.atlas.glyph_count(),
        glyph_count_before,
        "trim() should not evict when the buffer has not grown"
    );
}

// ---------------------------------------------------------------------------
// Test 7: trim() compacts when the buffer grew and working set shifted
// ---------------------------------------------------------------------------

#[test]
#[ignore = "Requires GPU or software renderer (wgpu adapter)"]
fn trim_compacts_when_buffer_grew_and_working_set_shifted() {
    let mut h = TestHarness::with_initial_buffer_capacity(256);

    // Upload enough distinct glyphs to force storage-buffer growth.
    let many_chars = concat!(
        "ABCDEFGHIJKLMNOPQRSTUVWXYZ",
        "abcdefghijklmnopqrstuvwxyz",
        "0123456789",
        "!@#$%^&*()_+-=[]{}|;':\",./<>?",
        "\u{00C0}\u{00C1}\u{00C2}\u{00C3}\u{00C4}\u{00C5}\u{00C6}\u{00C7}",
        "\u{00C8}\u{00C9}\u{00CA}\u{00CB}\u{00CC}\u{00CD}\u{00CE}\u{00CF}",
        "\u{00D0}\u{00D1}\u{00D2}\u{00D3}\u{00D4}\u{00D5}\u{00D6}\u{00D8}",
        "\u{00D9}\u{00DA}\u{00DB}\u{00DC}\u{00DD}\u{00DE}\u{00DF}",
        "\u{00E0}\u{00E1}\u{00E2}\u{00E3}\u{00E4}\u{00E5}\u{00E6}\u{00E7}",
        "\u{00E8}\u{00E9}\u{00EA}\u{00EB}\u{00EC}\u{00ED}\u{00EE}\u{00EF}",
    );
    h.prepare_text(many_chars)
        .expect("Growth prepare should succeed");

    let cached_after_growth = h.atlas.glyph_count();
    assert!(cached_after_growth > 50, "Should have cached many glyphs");

    // Advance the frame epoch. Without this, the growth prepare and the
    // small prepare below land in the same epoch, every glyph still counts
    // as in-use at trim time, and reset legitimately refuses to fire. This
    // trim itself must not reset: all glyphs are in use.
    h.atlas.trim();
    assert_eq!(
        h.atlas.glyph_count(),
        cached_after_growth,
        "trim() with a fully in-use working set should retain"
    );

    // Now prepare only a small subset - the working set has shifted.
    // This marks only a few glyphs as in-use.
    h.prepare_text("AB").expect("Small prepare should succeed");

    // Trim: buffer reached its growth threshold + in_use < cached / 4 → compact.
    h.atlas.trim();

    // The current working set remains resident while inactive blobs move to
    // the side cache.
    assert!(
        h.atlas.glyph_count() > 0,
        "current-frame glyphs survive compaction"
    );
    assert!(
        h.atlas.buffer_elements_used() > 0,
        "live glyph data remains in the atlas"
    );

    // The atlas remains usable after generation invalidation.
    h.prepare_text("AB")
        .expect("Prepare after reset should succeed");
    assert!(
        h.atlas.glyph_count() > 0,
        "Glyphs should be re-uploaded after reset"
    );
}

// ---------------------------------------------------------------------------
// Test 8: trim() does not reset when working set is stable
// ---------------------------------------------------------------------------

#[test]
#[ignore = "Requires GPU or software renderer (wgpu adapter)"]
fn trim_does_not_reset_when_working_set_stable() {
    let mut h = TestHarness::with_initial_buffer_capacity(256);

    // Upload enough to trigger storage-buffer growth.
    let many_chars = concat!(
        "ABCDEFGHIJKLMNOPQRSTUVWXYZ",
        "abcdefghijklmnopqrstuvwxyz",
        "0123456789",
        "!@#$%^&*()_+-=[]{}|;':\",./<>?",
        "\u{00C0}\u{00C1}\u{00C2}\u{00C3}\u{00C4}\u{00C5}\u{00C6}\u{00C7}",
        "\u{00C8}\u{00C9}\u{00CA}\u{00CB}\u{00CC}\u{00CD}\u{00CE}\u{00CF}",
        "\u{00D0}\u{00D1}\u{00D2}\u{00D3}\u{00D4}\u{00D5}\u{00D6}\u{00D8}",
        "\u{00D9}\u{00DA}\u{00DB}\u{00DC}\u{00DD}\u{00DE}\u{00DF}",
        "\u{00E0}\u{00E1}\u{00E2}\u{00E3}\u{00E4}\u{00E5}\u{00E6}\u{00E7}",
        "\u{00E8}\u{00E9}\u{00EA}\u{00EB}\u{00EC}\u{00ED}\u{00EE}\u{00EF}",
    );
    h.prepare_text(many_chars)
        .expect("Growth prepare should succeed");

    let cached_after_growth = h.atlas.glyph_count();

    // Prepare the SAME text again - all glyphs are in-use
    h.prepare_text(many_chars)
        .expect("Repeat prepare should succeed");

    // Trim: buffer grew, but in_use >= cached / 2 → should NOT reset.
    h.atlas.trim();

    assert_eq!(
        h.atlas.glyph_count(),
        cached_after_growth,
        "trim() should not evict when working set is stable (all glyphs in use)"
    );
}

// ---------------------------------------------------------------------------
// Test 9: COLRv0 color glyphs survive compaction via the blob cache
// ---------------------------------------------------------------------------

#[test]
#[ignore = "Requires GPU or software renderer (wgpu adapter)"]
fn colr_v0_glyphs_restore_from_blob_cache_after_compaction() {
    // Bundled fonts only, so emoji route to Twemoji COLRv0 deterministically.
    let mut h = TestHarness::with_bundled_fonts(
        256,
        &[
            include_bytes!("../../../examples/fonts/InterVariable.ttf"),
            include_bytes!("../../../examples/fonts/TwemojiCOLRv0.ttf"),
        ],
    );

    // Set A: color emoji plus enough letters that set B is under a quarter
    // of the cached population at compaction time. Emoji as escapes:
    // grinning face, party popper, pizza, red heart, fire.
    let set_a = concat!(
        "\u{1F600}\u{1F389}\u{1F355}\u{2764}\u{1F525} ",
        "ABCDEFGHIJKLMNOPQRSTUVWXYZ abcdefghijklmnopqrstuvwxyz",
    );
    h.prepare_text(set_a).expect("prepare A should succeed");
    h.atlas.trim(); // epoch advance; A fully in use, no compaction

    h.prepare_text("42").expect("prepare B should succeed");
    let generation = h.atlas.generation();
    h.atlas.trim(); // A inactive now: compaction moves it to the blob cache
    assert_ne!(
        h.atlas.generation(),
        generation,
        "compaction should have fired (grown atlas, tiny working set)"
    );
    let hits_before = h.atlas.blob_cache_stats().hits;

    // Re-preparing A must restore emoji (COLRv0 groups) and letters from
    // the blob cache instead of re-extracting outlines.
    h.prepare_text(set_a).expect("repopulate A should succeed");
    let stats = h.atlas.blob_cache_stats();
    assert!(
        stats.hits > hits_before,
        "repopulating A should hit the blob cache (hits {} -> {})",
        hits_before,
        stats.hits,
    );
}
