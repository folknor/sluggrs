//! Gutter-aware placement witnesses for the raster atlas packing limits.

use super::RowPacker;

fn verify_layout<const N: usize>(size: u32, images: [[u32; 2]; N], positions: [[u32; 2]; N]) {
    for (index, ([w, h], [x, y])) in images.into_iter().zip(positions).enumerate() {
        assert!(
            x + w <= size && y + h <= size,
            "image {index} exceeds the atlas"
        );
        for ([other_w, other_h], [other_x, other_y]) in
            images.into_iter().zip(positions).take(index)
        {
            assert!(
                x + w < other_x
                    || other_x + other_w < x
                    || y + h < other_y
                    || other_y + other_h < y,
                "image {index} overlaps another image or its one-pixel gutter",
            );
        }
    }
}

fn missing_images<const N: usize>(
    size: u32,
    images: [[u32; 2]; N],
    order: [usize; N],
) -> Vec<usize> {
    let mut packer = RowPacker::new(size, size);
    let mut positions = [[0; 2]; N];
    let mut missing = Vec::new();
    for index in order {
        let [w, h] = images[index];
        if let Some((x, y)) = packer.allocate(w, h) {
            positions[index] = [u32::from(x), u32::from(y)];
        } else {
            missing.push(index);
        }
    }
    if missing.is_empty() {
        verify_layout(size, images, positions);
    }
    missing
}

fn check_known_loss(missing: &[usize], known_loss: usize) {
    if !missing.is_empty() {
        assert_eq!(missing, &[known_loss], "packing lost a different image");
        eprintln!("row packer could not place image {known_loss}");
    }
}

fn check_growth_trigger(images: [[u32; 2]; 3]) {
    let mut packer = RowPacker::new(1024, 1024);
    let [first, second, _] = images;
    assert!(packer.allocate(first[0], first[1]).is_some());
    assert!(
        packer.allocate(second[0], second[1]).is_none(),
        "the second image triggers growth",
    );
}

#[test]
fn triggering_image_first_can_lose_a_feasible_glyph() {
    let images = [[900, 100], [1200, 700], [800, 1500]];
    verify_layout(2048, images, [[0, 0], [0, 101], [1201, 101]]);
    check_growth_trigger(images);

    // rasterize_glyphs reserves a slot for the image that triggered growth,
    // then restarts the stream and reuses that slot as a cache hit.
    let missing = missing_images(2048, images, [1, 0, 2]);
    check_known_loss(&missing, 2);

    let missing = missing_images(2048, images, [0, 1, 2]);
    assert!(missing.is_empty(), "paint order fits these images");
}

#[test]
fn restarting_in_paint_order_can_lose_a_feasible_glyph() {
    let images = [[900, 700], [1200, 100], [800, 1500]];
    verify_layout(2048, images, [[0, 101], [0, 0], [901, 101]]);
    check_growth_trigger(images);

    let missing = missing_images(2048, images, [1, 0, 2]);
    assert!(missing.is_empty(), "trigger-first order fits these images");

    let missing = missing_images(2048, images, [0, 1, 2]);
    check_known_loss(&missing, 2);
}

#[test]
fn height_order_needs_access_to_earlier_rows() {
    let images = [[600, 510], [600, 509], [400, 508], [400, 507]];
    verify_layout(1024, images, [[0, 0], [0, 511], [601, 0], [601, 511]]);

    let missing = missing_images(1024, images, [0, 1, 2, 3]);
    check_known_loss(&missing, 3);

    let missing = missing_images(1024, images, [0, 2, 1, 3]);
    assert!(missing.is_empty(), "filling both rows fits these images");
}
