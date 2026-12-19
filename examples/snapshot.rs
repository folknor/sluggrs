#![allow(clippy::unwrap_used)]
//! Visual snapshot target for brokkr integration.
//!
//! Contract (brokkr src/sluggrs/cmd.rs):
//! - invoked with cwd = project root, release profile, default features
//! - argv: --id <id> --output <abs> --width <n> --height <n>,
//!   then --font <abs> repeated, then --optional-font <abs> repeated
//! - writes a PNG at --output
//! - prints exactly one stdout line starting with `{`:
//!   {"adapter":"...","backend":"..."}
//! - exits 0 on success; nonzero records an ERROR row with the first
//!   stderr line surfaced
//!
//! Fonts come only from argv: the FontSystem is built from an empty fontdb
//! plus the given files, never from host font discovery, so snapshots are
//! reproducible across machines.

use std::fs;
use std::io::BufWriter;

use cosmic_text::{Attrs, Buffer, Color, Family, FontSystem, Metrics, Shaping, Weight};
use sluggrs::{
    Cache, ColorMode, DecorationMode, Resolution, SwashCache, TextArea, TextAtlas, TextBounds,
    TextDecoration, TextRenderer, Viewport,
};

const MARGIN: f32 = 24.0;
const GAP: f32 = 12.0;

struct Args {
    id: String,
    output: String,
    width: u32,
    height: u32,
    fonts: Vec<String>,
    optional_fonts: Vec<String>,
}

fn parse_args() -> Result<Args, String> {
    let mut id = None;
    let mut output = None;
    let mut width = None;
    let mut height = None;
    let mut fonts = Vec::new();
    let mut optional_fonts = Vec::new();

    let mut argv = std::env::args().skip(1);
    while let Some(flag) = argv.next() {
        let mut value = || {
            argv.next()
                .ok_or_else(|| format!("missing value for {flag}"))
        };
        match flag.as_str() {
            "--id" => id = Some(value()?),
            "--output" => output = Some(value()?),
            "--width" => width = Some(value()?.parse::<u32>().map_err(|e| e.to_string())?),
            "--height" => height = Some(value()?.parse::<u32>().map_err(|e| e.to_string())?),
            "--font" => fonts.push(value()?),
            "--optional-font" => optional_fonts.push(value()?),
            other => return Err(format!("unknown argument: {other}")),
        }
    }

    Ok(Args {
        id: id.ok_or("missing --id")?,
        output: output.ok_or("missing --output")?,
        width: width.ok_or("missing --width")?,
        height: height.ok_or("missing --height")?,
        fonts,
        optional_fonts,
    })
}

// -- Scene definitions ------------------------------------------------------

struct Block {
    family: Family<'static>,
    weight: Weight,
    size: f32,
    color: Color,
    text: &'static str,
    decorations: Vec<TextDecoration>,
}

impl Block {
    fn new(family: Family<'static>, size: f32, text: &'static str) -> Self {
        Self {
            family,
            weight: Weight::NORMAL,
            size,
            color: Color::rgb(255, 255, 255),
            text,
            decorations: Vec::new(),
        }
    }

    fn weight(mut self, weight: Weight) -> Self {
        self.weight = weight;
        self
    }

    fn color(mut self, color: Color) -> Self {
        self.color = color;
        self
    }

    fn decorate(mut self, decorations: Vec<TextDecoration>) -> Self {
        self.decorations = decorations;
        self
    }
}

const PANGRAM: &str = "Sphinx of black quartz, judge my vow. 0123456789";

fn scene(id: &str) -> Option<Vec<Block>> {
    let inter = Family::Name("Inter Variable");
    let roboto = Family::Name("Roboto");
    match id {
        // Size sweep across the shader's regimes: MSAA blend below 16ppem,
        // plain single-sample midrange, darkening cutoff at 48ppem, large.
        "latin-sizes" => Some(vec![
            Block::new(inter, 8.0, PANGRAM),
            Block::new(roboto, 10.0, PANGRAM),
            Block::new(inter, 12.0, PANGRAM),
            Block::new(roboto, 14.0, PANGRAM),
            Block::new(inter, 18.0, PANGRAM),
            Block::new(roboto, 24.0, PANGRAM).weight(Weight::BOLD),
            Block::new(inter, 36.0, PANGRAM),
            Block::new(inter, 48.0, "Judge my vow, quick sphinx! 48px"),
            Block::new(roboto, 72.0, "Vexed zebras jump 72px"),
        ]),
        // Thin stems at small sizes, at several brightness levels: stem
        // darkening's gamma exponent depends on foreground brightness.
        "thin-stems" => Some(vec![
            Block::new(roboto, 10.0, PANGRAM).weight(Weight::THIN),
            Block::new(roboto, 12.0, PANGRAM).weight(Weight::THIN),
            Block::new(roboto, 14.0, PANGRAM).weight(Weight::THIN),
            Block::new(roboto, 20.0, PANGRAM).weight(Weight::THIN),
            Block::new(roboto, 12.0, PANGRAM)
                .weight(Weight::THIN)
                .color(Color::rgb(128, 128, 128)),
            Block::new(roboto, 12.0, PANGRAM)
                .weight(Weight::THIN)
                .color(Color::rgb(220, 140, 40)),
            Block::new(roboto, 12.0, PANGRAM).color(Color::rgb(128, 128, 128)),
            Block::new(roboto, 12.0, PANGRAM).color(Color::rgb(220, 140, 40)),
        ]),
        // COLRv0 (Twemoji) and COLRv1 (Noto) color emoji at three sizes.
        "emoji-colr" => Some(vec![
            Block::new(inter, 14.0, "COLRv0 Twemoji at 16 / 32 / 64:"),
            Block::new(Family::Name("Twemoji COLRv0"), 16.0, "😀🥶🎉🍕🚀❤️🔥👍"),
            Block::new(Family::Name("Twemoji COLRv0"), 32.0, "😀🥶🎉🍕🚀❤️🔥👍"),
            Block::new(Family::Name("Twemoji COLRv0"), 64.0, "😀🥶🎉🍕🚀❤️🔥👍"),
            Block::new(inter, 14.0, "COLRv1 Noto at 16 / 32 / 64:"),
            Block::new(Family::Name("Noto Color Emoji"), 16.0, "😀🥶🎉🍕🚀❤️🔥👍"),
            Block::new(Family::Name("Noto Color Emoji"), 32.0, "😀🥶🎉🍕🚀❤️🔥👍"),
            Block::new(Family::Name("Noto Color Emoji"), 64.0, "😀🥶🎉🍕🚀❤️🔥👍"),
        ]),
        // Unusual outlines (runes) and a ligature-heavy monospace face.
        "rune-mono" => Some(vec![
            Block::new(
                Family::Name("EBH Runes"),
                24.0,
                "ᚠᚢᚦᚨᚱᚲᚷᚹ ᚺᚾᛁᛃᛇᛈᛉᛊ ᛏᛒᛖᛗᛚᛜᛞᛟ",
            ),
            Block::new(Family::Name("EBH Runes"), 48.0, "ᚠᚢᚦᚨᚱᚲ ᛏᛒᛖᛗ"),
            Block::new(
                Family::Name("CaskaydiaCove Nerd Font"),
                12.0,
                "fn solve(a: f32) -> f32 { a != 0.0 && a >= 1.0 || a <= -1.0 } // => <= != ->",
            ),
            Block::new(
                Family::Name("CaskaydiaCove Nerd Font"),
                16.0,
                "fn solve(a: f32) -> f32 { a != 0.0 && a >= 1.0 || a <= -1.0 } // => <= != ->",
            ),
            Block::new(
                Family::Name("CaskaydiaCove Nerd Font"),
                24.0,
                "let band = curves[i] >> 2; // 0x2E74 & 0x0101",
            ),
        ]),
        // Decorations: outline, hard shadow, spread+offset together, and a
        // stack whose paint order is observable. The 9px line exercises the
        // small-size regime where a 1px outline can swallow the fill.
        //
        // Every decoration color here is SATURATED, never near-black: the
        // scene renders on a black background, so a black outline would be
        // invisible and the snapshot would witness nothing.
        "decorations" => {
            let gold = Color::rgb(242, 199, 51);
            let cyan = Color::rgb(102, 217, 230);
            let crimson = Color::rgb(196, 48, 64);
            let green = Color::rgb(96, 208, 128);
            Some(vec![
                Block::new(inter, 36.0, "outline 2px")
                    .weight(Weight::BOLD)
                    .decorate(vec![TextDecoration::outline(gold, 2.0)]),
                Block::new(inter, 36.0, "outline 0.5px, sub-pixel spread")
                    .weight(Weight::BOLD)
                    .decorate(vec![TextDecoration::outline(cyan, 0.5)]),
                Block::new(inter, 36.0, "hard shadow, no spread")
                    .weight(Weight::BOLD)
                    .decorate(vec![TextDecoration::shadow(crimson, 3.0, 3.0)]),
                Block::new(inter, 36.0, "shadow up and left")
                    .weight(Weight::BOLD)
                    .decorate(vec![TextDecoration::shadow(green, -3.0, -3.0)]),
                Block::new(inter, 36.0, "spread 2 plus offset 3")
                    .weight(Weight::BOLD)
                    .decorate(vec![TextDecoration {
                        color: gold,
                        spread: 2.0,
                        offset: [3.0, 3.0],
                        blur: 0.0,
                        mode: DecorationMode::Solid,
                    }]),
                // First entry paints on top, like CSS text-shadow: gold over
                // cyan over the furthest crimson.
                Block::new(inter, 40.0, "stacked: gold over cyan over crimson")
                    .weight(Weight::BOLD)
                    .decorate(vec![
                        TextDecoration::outline(gold, 1.5),
                        TextDecoration::shadow(cyan, 5.0, 5.0),
                        TextDecoration::shadow(crimson, 10.0, 10.0),
                    ]),
                Block::new(inter, 9.0, PANGRAM).decorate(vec![TextDecoration::outline(gold, 1.0)]),
                // Same glyphs at two sizes in one frame, both decorated:
                // the blob capacity must satisfy the SMALLER ppem, which
                // needs the larger radius in font units.
                Block::new(inter, 12.0, "shared glyphs across sizes")
                    .decorate(vec![TextDecoration::outline(cyan, 2.0)]),
                Block::new(inter, 48.0, "shared glyphs across sizes")
                    .decorate(vec![TextDecoration::outline(cyan, 2.0)]),
                // Undecorated reference: the zero-cost normal path.
                Block::new(inter, 36.0, "no decorations").weight(Weight::BOLD),
            ])
        }
        // Ring mode. A transparent fill under a Solid decoration would be a
        // solid fat glyph; under a Ring it is hollow, because the ring and
        // the fill are emitted as disjoint regions by one fragment.
        "ring" => {
            let gold = Color::rgb(242, 199, 51);
            let cyan = Color::rgb(102, 217, 230);
            let crimson = Color::rgb(196, 48, 64);
            let clear = Color::rgba(0, 0, 0, 0);
            let translucent = Color::rgba(255, 255, 255, 90);
            Some(vec![
                // The headline case: nothing painted where the fill is.
                Block::new(inter, 48.0, "hollow: ring over a clear fill")
                    .weight(Weight::BOLD)
                    .color(clear)
                    .decorate(vec![TextDecoration::ring(gold, 2.0)]),
                Block::new(inter, 48.0, "hollow, thin 1px ring")
                    .weight(Weight::BOLD)
                    .color(clear)
                    .decorate(vec![TextDecoration::ring(cyan, 1.0)]),
                // Ring with a visible fill: the two regions are disjoint, so
                // the seam between them must not darken or leave a gap.
                Block::new(inter, 48.0, "ring plus an opaque fill")
                    .weight(Weight::BOLD)
                    .decorate(vec![TextDecoration::ring(crimson, 2.5)]),
                // Translucent fill is the case a separate fill draw cannot
                // express at all: the backdrop shows through the counter
                // while the ring stays solid.
                Block::new(inter, 48.0, "ring plus a translucent fill")
                    .weight(Weight::BOLD)
                    .color(translucent)
                    .decorate(vec![TextDecoration::ring(gold, 2.5)]),
                // Ring above a shadow: the ring must be first in the list,
                // and the shadow must stay behind it.
                Block::new(inter, 48.0, "ring over a shadow")
                    .weight(Weight::BOLD)
                    .color(clear)
                    .decorate(vec![
                        TextDecoration::ring(cyan, 2.0),
                        TextDecoration::shadow(crimson, 6.0, 6.0),
                    ]),
                // Small sizes exercise the coverage policy the combined
                // fragment has to reproduce: extra sampling below 16 ppem and
                // brightness darkening below 48 ppem.
                Block::new(inter, 12.0, PANGRAM)
                    .color(clear)
                    .decorate(vec![TextDecoration::ring(gold, 1.0)]),
                Block::new(inter, 24.0, "ring at 24px")
                    .color(clear)
                    .decorate(vec![TextDecoration::ring(gold, 1.5)]),
                // Solid at the same width and a clear fill, for contrast:
                // this one SHOULD be a solid slab, not hollow.
                Block::new(inter, 48.0, "solid, clear fill: a slab")
                    .weight(Weight::BOLD)
                    .color(clear)
                    .decorate(vec![TextDecoration::outline(gold, 2.0)]),
            ])
        }
        // Blurred shadows. Unlike every other decoration these are a
        // convolution of the whole area mask, so touching glyphs blur into
        // one another and counters haze shut.
        "blur" => {
            let crimson = Color::rgb(196, 48, 64);
            let cyan = Color::rgb(102, 217, 230);
            let gold = Color::rgb(242, 199, 51);
            Some(vec![
                Block::new(inter, 48.0, "blur 2, offset (3, 3)")
                    .weight(Weight::BOLD)
                    .decorate(vec![TextDecoration::blurred_shadow(crimson, 3.0, 3.0, 2.0)]),
                Block::new(inter, 48.0, "blur 6, offset (4, 4)")
                    .weight(Weight::BOLD)
                    .decorate(vec![TextDecoration::blurred_shadow(crimson, 4.0, 4.0, 6.0)]),
                // A large sigma on small type is where an SDF feather looks
                // most obviously wrong: a real blur becomes a soft mass.
                Block::new(inter, 18.0, "blur 8 on small type")
                    .decorate(vec![TextDecoration::blurred_shadow(cyan, 0.0, 0.0, 8.0)]),
                // Zero offset: a glow centred on the glyph.
                Block::new(inter, 56.0, "centred glow")
                    .weight(Weight::BOLD)
                    .decorate(vec![TextDecoration::blurred_shadow(gold, 0.0, 0.0, 5.0)]),
                // Tight kerning and counters: the cases that separate a
                // convolution from a distance falloff.
                Block::new(inter, 40.0, "aeob88@@ lll rn rn")
                    .weight(Weight::BOLD)
                    .decorate(vec![TextDecoration::blurred_shadow(cyan, 0.0, 0.0, 3.0)]),
                // A blurred shadow behind a hard one: both kinds in one list.
                Block::new(inter, 44.0, "blurred behind hard")
                    .weight(Weight::BOLD)
                    .decorate(vec![
                        TextDecoration::shadow(gold, 2.0, 2.0),
                        TextDecoration::blurred_shadow(crimson, 8.0, 8.0, 4.0),
                    ]),
                Block::new(inter, 40.0, "no shadow").weight(Weight::BOLD),
            ])
        }
        _ => None,
    }
}

// -- Main -------------------------------------------------------------------

fn main() {
    let args = match parse_args() {
        Ok(args) => args,
        Err(e) => {
            eprintln!("argument error: {e}");
            std::process::exit(1);
        }
    };

    let Some(blocks) = scene(&args.id) else {
        eprintln!("unknown snapshot id: {}", args.id);
        std::process::exit(1);
    };

    // Font system from exactly the argv-provided files.
    let mut db = cosmic_text::fontdb::Database::new();
    for path in &args.fonts {
        let Ok(data) = fs::read(path) else {
            eprintln!("required font not readable: {path}");
            std::process::exit(1);
        };
        db.load_font_data(data);
    }
    for path in &args.optional_fonts {
        match fs::read(path) {
            Ok(data) => db.load_font_data(data),
            Err(_) => eprintln!("optional font skipped: {path}"),
        }
    }
    let mut font_system = FontSystem::new_with_locale_and_db("en-US".to_string(), db);

    // Headless device, offscreen sRGB target with readback.
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
    let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
        power_preference: wgpu::PowerPreference::HighPerformance,
        compatible_surface: None,
        force_fallback_adapter: false,
        apply_limit_buckets: false,
    }))
    .expect("No suitable GPU adapter found");
    let info = adapter.get_info();

    let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        label: Some("sluggrs snapshot"),
        ..Default::default()
    }))
    .expect("Failed to create device");

    let format = wgpu::TextureFormat::Bgra8UnormSrgb;
    let target = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("snapshot target"),
        size: wgpu::Extent3d {
            width: args.width,
            height: args.height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let target_view = target.create_view(&wgpu::TextureViewDescriptor::default());

    let cache = Cache::new(&device);
    let mut atlas =
        TextAtlas::with_color_mode(&device, &queue, &cache, format, ColorMode::Accurate);
    let mut renderer =
        TextRenderer::new(&mut atlas, &device, wgpu::MultisampleState::default(), None);
    let mut viewport = Viewport::new(&device, &cache);
    viewport.update(
        &queue,
        Resolution {
            width: args.width,
            height: args.height,
        },
    );

    // Lay the blocks out top to bottom, wrapping at the target width.
    let usable_width = args.width as f32 - MARGIN * 2.0;
    let mut buffers: Vec<(Buffer, Color, f32, Vec<TextDecoration>)> = Vec::new();
    let mut cursor_y = MARGIN;
    for block in blocks {
        let line_height = (block.size * 1.3).ceil();
        let metrics = Metrics::new(block.size, line_height);
        let mut buffer = Buffer::new(&mut font_system, metrics);
        buffer.set_size(Some(usable_width), None);
        let attrs = Attrs::new().family(block.family).weight(block.weight);
        buffer.set_text(block.text, &attrs, Shaping::Advanced, None);
        buffer.shape_until_scroll(&mut font_system, false);

        let mut block_height = line_height;
        for run in buffer.layout_runs() {
            block_height = block_height.max(run.line_top + line_height);
        }
        // Decorations paint outside the text box, so a shadow reaching down
        // would otherwise overlap the next block and make the scene
        // unreadable. Reserve the furthest downward reach.
        let reach_down = block
            .decorations
            .iter()
            .map(|d| d.spread + d.offset[1].max(0.0))
            .fold(0.0_f32, f32::max);
        block_height += reach_down;

        buffers.push((buffer, block.color, cursor_y, block.decorations));
        cursor_y += block_height + GAP;
    }

    let bounds = TextBounds {
        left: 0,
        top: 0,
        right: args.width as i32,
        bottom: args.height as i32,
    };
    let areas: Vec<TextArea> = buffers
        .iter()
        .map(|(buffer, color, top, decorations)| TextArea {
            buffer,
            left: MARGIN,
            top: *top,
            scale: 1.0,
            bounds,
            default_color: *color,
            decorations,
        })
        .collect();

    let mut swash_cache = SwashCache::new();
    let mut encoder =
        device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: None });
    renderer
        .prepare(
            &device,
            &queue,
            &mut encoder,
            &mut font_system,
            &mut atlas,
            &viewport,
            areas,
            &mut swash_cache,
        )
        .expect("prepare failed");

    // Render and copy out.
    let unpadded_bytes_per_row = args.width * 4;
    let padded_bytes_per_row = (unpadded_bytes_per_row + 255) & !255;
    let readback = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("snapshot readback"),
        size: u64::from(padded_bytes_per_row) * u64::from(args.height),
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });

    // Reuse the encoder prepare() wrote into: it now carries the mask and
    // blur passes for any filtered decoration, and dropping it would discard
    // them, leaving every blurred shadow empty.
    {
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("snapshot pass"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &target_view,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                    store: wgpu::StoreOp::Store,
                },
                depth_slice: None,
            })],
            ..Default::default()
        });
        renderer
            .render(&atlas, &viewport, &mut pass)
            .expect("render failed");
    }
    encoder.copy_texture_to_buffer(
        target.as_image_copy(),
        wgpu::TexelCopyBufferInfo {
            buffer: &readback,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(padded_bytes_per_row),
                rows_per_image: Some(args.height),
            },
        },
        wgpu::Extent3d {
            width: args.width,
            height: args.height,
            depth_or_array_layers: 1,
        },
    );
    queue.submit(std::iter::once(encoder.finish()));

    let (tx, rx) = std::sync::mpsc::channel();
    readback
        .slice(..)
        .map_async(wgpu::MapMode::Read, move |result| {
            tx.send(result).unwrap();
        });
    let _ = device.poll(wgpu::PollType::Wait {
        submission_index: None,
        timeout: None,
    });
    rx.recv().unwrap().expect("readback map failed");

    // BGRA (padded rows) to RGBA. Alpha forced opaque: the comparison is
    // about color, and leftover blend alpha varies across drivers.
    let mapped = readback
        .slice(..)
        .get_mapped_range()
        .expect("readback buffer is mapped");
    let mut rgba = Vec::with_capacity((args.width * args.height * 4) as usize);
    for row in 0..args.height {
        let start = (row * padded_bytes_per_row) as usize;
        let row_data = &mapped[start..start + unpadded_bytes_per_row as usize];
        let (pixels, _) = row_data.as_chunks::<4>();
        for px in pixels {
            rgba.extend_from_slice(&[px[2], px[1], px[0], 255]);
        }
    }
    drop(mapped);
    readback.unmap();

    let file = fs::File::create(&args.output).expect("cannot create output file");
    let mut encoder = png::Encoder::new(BufWriter::new(file), args.width, args.height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header().expect("png header failed");
    writer.write_image_data(&rgba).expect("png write failed");
    writer.finish().expect("png finish failed");

    // Exactly one stdout line, starting with `{`.
    println!(
        "{{\"adapter\":\"{}\",\"backend\":\"{:?}\"}}",
        info.name, info.backend
    );
}
