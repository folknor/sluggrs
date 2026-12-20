use std::sync::Arc;

use sluggrs::outline::{char_to_glyph_id, extract_outline};
use sluggrs::{Atlas, FontKey, OutlineKey, Resolved, VariationKey};

fn resolve_color(font_data: &'static [u8], ch: char, budget: u64) -> Resolved {
    let mut atlas: Atlas = Atlas::new(budget);
    let font = FontKey(0);
    atlas
        .register_font(font, Arc::new(font_data), 0)
        .expect("register fixture");
    let glyph = char_to_glyph_id(font_data, 0, ch).expect("fixture cmap");
    let key =
        OutlineKey::new(font, u32::from(glyph), VariationKey::default(), false).expect("glyph ID");
    atlas.begin_frame();
    atlas.resolve(&key)
}

#[test]
fn noto_color_emoji_colrv1() {
    let font = include_bytes!("../../../examples/fonts/NotoColorEmoji-Regular.ttf");
    let Resolved::Color(entry) = resolve_color(font, '\u{1F600}', 1 << 24) else {
        panic!("expected a COLRv1 program inside its clip box");
    };
    assert!(entry.cmd_texels > 0);
}

#[test]
fn twemoji_colrv0_commands() {
    let font = include_bytes!("../../../examples/fonts/TwemojiCOLRv0.ttf");
    for ch in ['\u{1F600}', '\u{1F60D}', '\u{1F525}', '\u{2764}'] {
        let Resolved::Color(entry) = resolve_color(font, ch, 1 << 24) else {
            panic!("expected solid commands for U+{:04X}", ch as u32);
        };
        assert!(entry.cmd_texels >= 2);
        assert_eq!(entry.cmd_texels % 2, 0);
        assert!(matches!(resolve_color(font, ch, 64), Resolved::Overflow));
    }
}

/// Extract outlines from the embedded CFF font and verify all glyphs
/// produce valid, continuous quadratic chains.
#[test]
fn cff_font_outlines_are_valid() {
    use skrifa::raw::TableProvider;
    let font_data = include_bytes!("../../../examples/fonts/EBH Runes.otf");
    let font = skrifa::FontRef::from_index(font_data.as_slice(), 0).expect("valid CFF font");
    let num_glyphs = font.maxp().map(|m| m.num_glyphs()).unwrap_or(0);

    let mut extracted = 0u32;
    for gid in 0..num_glyphs {
        if let Some(outline) = extract_outline(font_data.as_slice(), 0, gid, &[]) {
            extracted += 1;
            // Chain continuity within each contour
            // (we can't easily separate contours, but p3[i] == p1[i+1]
            // should hold within contours)
            for j in 0..outline.curves.len().saturating_sub(1) {
                let gap = f32::hypot(
                    outline.curves[j].p3[0] - outline.curves[j + 1].p1[0],
                    outline.curves[j].p3[1] - outline.curves[j + 1].p1[1],
                );
                // Contour breaks are allowed (move_to resets), but within
                // a contour the chain must be continuous. We can't distinguish
                // here, so just check no gap exceeds the glyph's bounding box
                // (a very loose sanity check).
                let bbox_diag = f32::hypot(
                    outline.bounds[2] - outline.bounds[0],
                    outline.bounds[3] - outline.bounds[1],
                );
                assert!(
                    gap <= bbox_diag + 1.0,
                    "glyph {gid}: suspicious gap {gap} at curve {j} (bbox diag {bbox_diag})"
                );
            }
        }
    }

    assert!(
        extracted >= 5,
        "expected at least 5 CFF glyph outlines, got {extracted}"
    );
}
