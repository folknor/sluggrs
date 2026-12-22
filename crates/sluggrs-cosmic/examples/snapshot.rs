//! Visual snapshot target for brokkr integration.
//!
//! Contract (brokkr src/sluggrs/cmd.rs):
//! - invoked with cwd = project root, release profile, default features
//! - argv: --id <id> --output <abs> --width <n> --height <n>,
//!   then --font <abs> repeated, then --optional-font <abs> repeated
//! - writes a PNG at --output and a JSON receipt at <output>.receipt.json
//! - prints exactly one stdout line starting with `{`:
//!   with string fields adapter and backend
//! - exits 0 on success; nonzero records an ERROR row with the first
//!   stderr line surfaced
//!
//! Fonts come only from argv: the FontSystem is built from an empty fontdb
//! plus the given files, never from host font discovery, so snapshots are
//! reproducible across machines.

use std::fmt::Write as _;
use std::fs;
use std::io::{self, BufWriter, Read};
use std::time::Duration;

use cosmic_text::{Attrs, Buffer, Color, Family, FontSystem, Metrics, Shaping, Weight};
use sluggrs_cosmic::{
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
        // Inspect the bottom of '&' and lower-left bowl of 'a' for gaps.
        // Repeating the pair samples different fractional glyph origins.
        "bold-joins" => Some(
            [12.0, 16.0, 24.0, 32.0, 48.0, 64.0, 96.0, 144.0, 256.0]
                .into_iter()
                .map(|size| Block::new(inter, size, "&a &a &a &a").weight(Weight::BOLD))
                .collect(),
        ),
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

// Linux can inspect the pinned inode without opening it for I/O.
#[cfg(target_os = "linux")]
fn open_font(path: &str) -> io::Result<fs::File> {
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::OpenOptionsExt;

    const O_PATH: i32 = 0o10000000;
    let inode = fs::OpenOptions::new()
        .read(true)
        .custom_flags(O_PATH)
        .open(path)?;
    require_regular(&inode.metadata()?)?;
    fs::File::open(format!("/proc/self/fd/{}", inode.as_raw_fd()))
}

#[cfg(all(unix, not(target_os = "linux")))]
fn open_font(path: &str) -> io::Result<fs::File> {
    use std::os::unix::fs::OpenOptionsExt;

    // O_NONBLOCK differs between the BSD family and System V.
    #[cfg(any(
        target_vendor = "apple",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly"
    ))]
    const O_NONBLOCK: i32 = 0x4;
    #[cfg(any(target_os = "illumos", target_os = "solaris"))]
    const O_NONBLOCK: i32 = 0x80;
    #[cfg(target_os = "android")]
    const O_NONBLOCK: i32 = 0x800;
    #[cfg(not(any(
        target_vendor = "apple",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly",
        target_os = "illumos",
        target_os = "solaris",
        target_os = "android"
    )))]
    return Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "safe font open unavailable",
    ));
    #[cfg(any(
        target_vendor = "apple",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly",
        target_os = "illumos",
        target_os = "solaris",
        target_os = "android"
    ))]
    {
        require_regular(&fs::metadata(path)?)?;
        fs::OpenOptions::new()
            .read(true)
            .custom_flags(O_NONBLOCK)
            .open(path)
    }
}

#[cfg(not(unix))]
fn open_font(path: &str) -> io::Result<fs::File> {
    require_regular(&fs::metadata(path)?)?;
    fs::File::open(path)
}

fn require_regular(metadata: &fs::Metadata) -> io::Result<()> {
    if metadata.is_file() {
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "not a regular file",
        ))
    }
}

fn read_font(path: &str) -> io::Result<Vec<u8>> {
    let mut file = open_font(path)?;
    require_regular(&file.metadata()?)?;
    let mut data = Vec::new();
    file.read_to_end(&mut data)?;
    Ok(data)
}

fn json_string(value: &str) -> String {
    let mut encoded = String::from("\"");
    for ch in value.chars() {
        match ch {
            '"' => encoded.push_str("\\\""),
            '\\' => encoded.push_str("\\\\"),
            '\0'..='\u{1f}' => {
                let _ = write!(encoded, "\\u{:04x}", u32::from(ch));
            }
            _ => encoded.push(ch),
        }
    }
    encoded.push('"');
    encoded
}

fn adapter_json(info: &wgpu::AdapterInfo) -> String {
    let backend = format!("{:?}", info.backend);
    format!(
        r#"{{"adapter":{},"backend":{},"vendor":{},"device":{},"driver":{},"driver_info":{}}}"#,
        json_string(&info.name),
        json_string(&backend),
        info.vendor,
        info.device,
        json_string(&info.driver),
        json_string(&info.driver_info),
    )
}

fn sha256(data: &[u8]) -> String {
    const ROUND: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut state = [
        0x6a09e667_u32,
        0xbb67ae85,
        0x3c6ef372,
        0xa54ff53a,
        0x510e527f,
        0x9b05688c,
        0x1f83d9ab,
        0x5be0cd19,
    ];

    let (blocks, remainder) = data.as_chunks::<64>();
    // Leave eight bytes at the end for the original message length in bits.
    let mut padding = [0; 128];
    padding[..remainder.len()].copy_from_slice(remainder);
    padding[remainder.len()] = 0x80;
    let padded_len = if remainder.len() < 56 { 64 } else { 128 };
    let bit_len = (data.len() as u64).wrapping_mul(8);
    padding[padded_len - 8..padded_len].copy_from_slice(&bit_len.to_be_bytes());
    let (final_blocks, _) = padding[..padded_len].as_chunks::<64>();

    for block in blocks.iter().chain(final_blocks) {
        let mut words = [0_u32; 64];
        let (input_words, _) = block.as_chunks::<4>();
        for (word, bytes) in words.iter_mut().zip(input_words) {
            *word = u32::from_be_bytes(*bytes);
        }
        for i in 16..64 {
            let x = words[i - 15];
            let y = words[i - 2];
            let sigma0 = x.rotate_right(7) ^ x.rotate_right(18) ^ (x >> 3);
            let sigma1 = y.rotate_right(17) ^ y.rotate_right(19) ^ (y >> 10);
            words[i] = words[i - 16]
                .wrapping_add(sigma0)
                .wrapping_add(words[i - 7])
                .wrapping_add(sigma1);
        }

        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = state;
        for (constant, word) in ROUND.into_iter().zip(words) {
            let sum1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let choose = (e & f) ^ (!e & g);
            let t1 = h
                .wrapping_add(sum1)
                .wrapping_add(choose)
                .wrapping_add(constant)
                .wrapping_add(word);
            let sum0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let majority = (a & b) ^ (a & c) ^ (b & c);
            let t2 = sum0.wrapping_add(majority);
            [a, b, c, d, e, f, g, h] = [t1.wrapping_add(t2), a, b, c, d.wrapping_add(t1), e, f, g];
        }
        for (word, update) in state.iter_mut().zip([a, b, c, d, e, f, g, h]) {
            *word = word.wrapping_add(update);
        }
    }

    let mut digest = String::with_capacity(64);
    for word in state {
        let _ = write!(digest, "{word:08x}");
    }
    digest
}

#[test]
fn sha256_standard_vectors() {
    assert_eq!(
        sha256(b""),
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    );
    assert_eq!(
        sha256(b"abc"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    assert_eq!(
        sha256(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
        "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
    );
}

fn write_receipt(
    args: &Args,
    adapter: &str,
    available_adapters: &str,
    fonts: &[String],
) -> Result<(), String> {
    // Version 1 uses SHA-256 digests of the exact
    // buffers passed to fontdb. A missing buffer has a null digest.
    let receipt = format!(
        concat!(
            r#"{{"version":1,"digest_algorithm":"sha256","id":{},"width":{},"height":{},"#,
            r#""renderer":{},"available_adapters":[{}],"fonts":[{}]}}"#,
            "\n"
        ),
        json_string(&args.id),
        args.width,
        args.height,
        adapter,
        available_adapters,
        fonts.join(","),
    );
    let path = format!("{}.receipt.json", args.output);
    fs::write(&path, receipt).map_err(|e| format!("write receipt {path}: {e}"))
}

fn main() {
    if let Err(e) = run() {
        eprintln!("{e}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), String> {
    let args = parse_args().map_err(|e| format!("argument error: {e}"))?;
    let blocks = scene(&args.id).ok_or_else(|| format!("unknown snapshot id: {}", args.id))?;
    if args.width == 0 || args.height == 0 {
        return Err("snapshot width and height must be nonzero".into());
    }

    let mut db = cosmic_text::fontdb::Database::new();
    let mut fonts = Vec::new();
    let mut required_error = None;
    for (path, optional) in args
        .fonts
        .iter()
        .map(|path| (path, false))
        .chain(args.optional_fonts.iter().map(|path| (path, true)))
    {
        let (digest, failure) = match read_font(path) {
            Ok(data) => {
                let digest = sha256(&data);
                let source = cosmic_text::fontdb::Source::Binary(std::sync::Arc::new(data));
                let faces = db.load_font_source(source);
                let failure = faces.is_empty().then(|| "no usable font faces".to_string());
                (format!(r#""{digest}""#), failure)
            }
            Err(e) => ("null".to_string(), Some(e.to_string())),
        };
        let (status, error) = if let Some(e) = failure {
            let status = if optional {
                eprintln!("optional font skipped: {path}");
                "skipped"
            } else {
                required_error.get_or_insert_with(|| {
                    format!("required font could not be loaded: {path}: {e}")
                });
                "error"
            };
            (status, json_string(&e))
        } else {
            ("loaded", "null".to_string())
        };
        let path = json_string(path);
        fonts.push(format!(
            r#"{{"path":{path},"optional":{optional},"status":"{status}","digest":{digest},"error":{error}}}"#
        ));
    }
    if let Some(error) = required_error {
        return match write_receipt(&args, "null", "", &fonts) {
            Ok(()) => Err(error),
            Err(receipt_error) => Err(format!("{error}; {receipt_error}")),
        };
    }
    let mut font_system = FontSystem::new_with_locale_and_db("en-US".to_string(), db);

    // Preserve wgpu's high-performance selection for existing snapshots.
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
    let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
        power_preference: wgpu::PowerPreference::HighPerformance,
        compatible_surface: None,
        force_fallback_adapter: false,
        apply_limit_buckets: false,
    }))
    .map_err(|e| format!("No suitable GPU adapter found: {e}"))?;
    let renderer_info = adapter_json(&adapter.get_info());
    let available_adapters = pollster::block_on(instance.enumerate_adapters(wgpu::Backends::all()))
        .iter()
        .map(|adapter| adapter_json(&adapter.get_info()))
        .collect::<Vec<_>>()
        .join(",");

    let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        label: Some("sluggrs snapshot"),
        ..Default::default()
    }))
    .map_err(|e| format!("Failed to create device: {e}"))?;

    let limits = device.limits();
    if args.width.max(args.height) > limits.max_texture_dimension_2d
        || i32::try_from(args.width.max(args.height)).is_err()
    {
        return Err(format!(
            "snapshot dimensions {}x{} exceed the supported texture limit {}",
            args.width, args.height, limits.max_texture_dimension_2d
        ));
    }
    let unpadded_bytes_per_row = args
        .width
        .checked_mul(4)
        .ok_or("snapshot row size overflow")?;
    let alignment = wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
    let padded_bytes_per_row = unpadded_bytes_per_row
        .checked_next_multiple_of(alignment)
        .ok_or("snapshot padded row size overflow")?;
    let readback_size = u64::from(padded_bytes_per_row)
        .checked_mul(u64::from(args.height))
        .ok_or("snapshot readback size overflow")?;
    if readback_size > limits.max_buffer_size || readback_size > isize::MAX as u64 {
        return Err(format!(
            "snapshot readback size {readback_size} exceeds the supported buffer limit {}",
            limits.max_buffer_size.min(isize::MAX as u64)
        ));
    }
    let rgba_size = usize::try_from(u64::from(unpadded_bytes_per_row) * u64::from(args.height))
        .map_err(|_| "snapshot RGBA size overflow")?;
    let mut rgba = Vec::new();
    rgba.try_reserve_exact(rgba_size)
        .map_err(|e| format!("allocate snapshot RGBA buffer: {e}"))?;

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
        .map_err(|e| format!("prepare failed: {e:?}"))?;

    // Render and copy out.
    let readback = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("snapshot readback"),
        size: readback_size,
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
            .map_err(|e| format!("render failed: {e:?}"))?;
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
    let submission = queue.submit(std::iter::once(encoder.finish()));

    let (tx, rx) = std::sync::mpsc::channel();
    readback
        .slice(..)
        .map_async(wgpu::MapMode::Read, move |result| {
            let _ = tx.send(result);
        });
    const READBACK_TIMEOUT: Duration = Duration::from_secs(30);
    device
        .poll(wgpu::PollType::Wait {
            submission_index: Some(submission),
            timeout: Some(READBACK_TIMEOUT),
        })
        .map_err(|e| format!("snapshot readback submission wait failed: {e}"))?;
    rx.recv_timeout(READBACK_TIMEOUT)
        .map_err(|e| format!("snapshot readback map callback wait failed: {e}"))?
        .map_err(|e| format!("snapshot readback mapping failed: {e}"))?;

    // BGRA (padded rows) to RGBA. Alpha forced opaque: the comparison is
    // about color, and leftover blend alpha varies across drivers.
    let mapped = readback
        .slice(..)
        .get_mapped_range()
        .map_err(|e| format!("access snapshot readback: {e}"))?;
    for row in mapped.chunks_exact(padded_bytes_per_row as usize) {
        let row_data = &row[..unpadded_bytes_per_row as usize];
        let (pixels, _) = row_data.as_chunks::<4>();
        for px in pixels {
            rgba.extend_from_slice(&[px[2], px[1], px[0], 255]);
        }
    }
    drop(mapped);
    readback.unmap();

    let file = fs::File::create(&args.output).map_err(|e| format!("create snapshot PNG: {e}"))?;
    let mut encoder = png::Encoder::new(BufWriter::new(file), args.width, args.height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder
        .write_header()
        .map_err(|e| format!("write PNG header: {e}"))?;
    writer
        .write_image_data(&rgba)
        .map_err(|e| format!("write PNG pixels: {e}"))?;
    writer.finish().map_err(|e| format!("finish PNG: {e}"))?;

    write_receipt(&args, &renderer_info, &available_adapters, &fonts)?;
    // Exactly one stdout line, starting with `{`.
    println!("{renderer_info}");
    Ok(())
}
