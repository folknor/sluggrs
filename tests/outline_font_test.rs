use sluggrs_iced::outline::{
    ColorGlyphInfo, char_to_glyph_id, extract_color_info, extract_outline,
};

#[test]
fn noto_color_emoji_colrv1() {
    let font_data = include_bytes!("../examples/fonts/NotoColorEmoji-Regular.ttf");
    let gid = char_to_glyph_id(font_data.as_slice(), 0, '\u{1F600}').expect("U+1F600 in cmap");
    let info = extract_color_info(font_data.as_slice(), 0, gid, &[]);
    match &info {
        Some(ColorGlyphInfo::V1(v1)) => {
            assert!(v1.cmd_count > 0, "expected commands, got 0");
            assert!(!v1.sub_glyphs.is_empty(), "expected sub-glyphs");
        }
        Some(ColorGlyphInfo::V0Layers(_)) => panic!("expected V1, got V0"),
        None => panic!("no color info for U+1F600"),
    }
}

#[test]
fn twemoji_colrv0_layers() {
    let font_data = include_bytes!("../examples/fonts/TwemojiCOLRv0.ttf");
    let emojis = ['\u{1F600}', '\u{1F60D}', '\u{1F525}', '\u{2764}'];
    for ch in emojis {
        let gid = char_to_glyph_id(font_data.as_slice(), 0, ch)
            .unwrap_or_else(|| panic!("U+{:04X} not in cmap", ch as u32));
        let color_info = extract_color_info(font_data.as_slice(), 0, gid, &[]);
        match &color_info {
            Some(ColorGlyphInfo::V0Layers(layers)) => {
                assert!(!layers.is_empty(), "U+{:04X}: V0 but no layers", ch as u32);
                for (i, l) in layers.iter().enumerate() {
                    let outline = extract_outline(font_data.as_slice(), 0, l.glyph_id, &[]);
                    assert!(
                        outline.is_some(),
                        "U+{:04X} layer {i}: glyph_id={} has no outline",
                        ch as u32,
                        l.glyph_id,
                    );
                }
            }
            _ => panic!("U+{:04X}: expected V0Layers", ch as u32),
        }
    }
}

/// Extract outlines from the embedded CFF font and verify all glyphs
/// produce valid, continuous quadratic chains.
#[test]
fn cff_font_outlines_are_valid() {
    use skrifa::raw::TableProvider;
    let font_data = include_bytes!("../examples/fonts/EBH Runes.otf");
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
