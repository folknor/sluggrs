//! Exhaustive small atlases measure heuristic losses without assuming a row
//! layout, a sorting policy, or that even the best partial layout is unique.

use super::RowPacker;
use super::planner::{Request, Score, replacement};

// A one-texel extension to the right and bottom reserves the gutter. Give
// the board the same extension so a glyph can touch either texture edge.
// The largest extended board here is 7x7. Coordinates are integer texels, no rotation.
fn footprint(side: u32, [w, h]: [u32; 2], x: u32, y: u32) -> u64 {
    assert!(x + w <= side && y + h <= side);
    let row = ((1_u64 << (w + 1)) - 1) << x;
    (y..=y + h).fold(0, |bits, r| bits | (row << (r * (side + 1))))
}

// Fixing the order costs nothing when every legal origin and the option
// to skip each glyph are explored. All requests here have one visible use.
fn optimum(side: u32, sizes: &[[u32; 2]], occupied: u64) -> usize {
    let Some((&[w, h], rest)) = sizes.split_first() else {
        return 0;
    };
    let mut best = 0;
    for y in 0..=side - h {
        for x in 0..=side - w {
            let bits = footprint(side, [w, h], x, y);
            if occupied & bits == 0 {
                best = best.max(1 + optimum(side, rest, occupied | bits));
                if best == sizes.len() {
                    return best;
                }
            }
        }
    }
    if best < rest.len() {
        best = best.max(optimum(side, rest, occupied));
    }
    best
}

fn planned<const N: usize>(side: u32, sizes: [[u32; 2]; N]) -> usize {
    let requests = sizes.map(|size| Request {
        size,
        uses: 1,
        resident: false,
    });
    let mut packer = RowPacker::new(side, side);
    let mut slots = sizes.map(|[w, h]| packer.allocate(w, h));
    let mut score = Score::default();
    for (request, slot) in requests.iter().zip(slots) {
        if slot.is_some() {
            score.include(request);
        }
    }
    if let Some(first) = slots.iter().position(Option::is_none)
        && let Some(plan) = replacement(side, side, &requests, score, first)
    {
        assert!(plan.score > score);
        slots.copy_from_slice(&plan.slots);
        score = plan.score;
    }
    let mut occupied = 0;
    let mut count = 0;
    for (size, slot) in sizes.into_iter().zip(slots) {
        if let Some((x, y)) = slot {
            let bits = footprint(side, size, x.into(), y.into());
            assert_eq!(bits & occupied, 0, "overlap in {sizes:?}");
            occupied |= bits;
            count += 1;
        }
    }
    assert_eq!((score.keys, score.uses), (count, count));
    count
}

fn audit<const N: usize>(side: u32, max_extent: u32) {
    // Ordered streams, including repeated dimensions with distinct keys.
    let cases = max_extent.pow(2 * N as u32);
    let mut feasible = 0;
    let mut missed = 0;
    let mut partial_losses = 0;

    for mut code in 0..cases {
        let sizes: [[u32; 2]; N] = std::array::from_fn(|_| {
            let size = [1 + code % max_extent, 1 + code / max_extent % max_extent];
            code /= max_extent * max_extent;
            size
        });
        let exact = optimum(side, &sizes, 0);
        let actual = planned(side, sizes);
        assert!(actual <= exact, "{sizes:?}");
        if exact < N {
            partial_losses += usize::from(actual < exact);
            continue;
        }
        feasible += 1;
        if actual < N {
            if missed == 0 {
                println!("first feasible miss side={side} sizes={sizes:?} placed={actual}");
            }
            missed += 1;
        }
    }
    println!(
        "packing_quality side={side} n={N} cases={cases} feasible={feasible} missed={missed} suboptimal_partial={partial_losses}"
    );
    assert!(feasible > 0 && feasible < cases);
    assert_eq!((missed, partial_losses), (0, 0));
}

#[test]
fn exhaustive_packing_quality() {
    // A full-height glyph beside two stacked narrow ones, and a case
    // where skipping the leading full board is necessary for the optimum.
    assert_eq!(optimum(5, &[[3, 5], [1, 2], [1, 2]], 0), 3);
    assert_eq!(optimum(5, &[[5, 5], [2, 5], [2, 5]], 0), 2);
    assert_eq!(optimum(5, &[[3, 5], [2, 5]], 0), 1);
    audit::<3>(5, 5);
    audit::<4>(5, 3);
}

#[test]
fn larger_packing_sample() {
    // Beyond the bounded corner search, compare a reproducible sample
    // to the same independent optimum. Include both full and partial fits.
    let mut seed = 0xf814_a936_u32;
    let mut extent = || {
        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        1 + (seed >> 30)
    };
    let mut feasible = 0;
    let mut missed = 0;
    let mut partial = 0;
    for _ in 0..1024 {
        let sizes: [[u32; 2]; 5] = std::array::from_fn(|_| [extent(), extent()]);
        let exact = optimum(6, &sizes, 0);
        let actual = planned(6, sizes);
        assert!(actual <= exact);
        if exact == sizes.len() {
            feasible += 1;
            missed += usize::from(actual < exact);
        } else {
            partial += usize::from(actual < exact);
        }
    }
    assert_eq!((missed, partial), (0, 0));
    println!(
        "five images on 6x6: feasible={feasible} missed={missed} suboptimal_partial={partial}"
    );
}
