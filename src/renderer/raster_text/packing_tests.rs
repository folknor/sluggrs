//! Gutter-aware placement witnesses for the raster atlas packing limits.

use super::RowPacker;

use super::planner::{Request, Score, replacement};

#[test]
fn competing_layouts_place_every_image() {
    for (limit, sizes) in [
        (2048, &[[900, 100], [1200, 700], [800, 1500]][..]),
        (2048, &[[900, 700], [1200, 100], [800, 1500]][..]),
        (1024, &[[600, 510], [600, 509], [400, 508], [400, 507]][..]),
    ] {
        let mut packer = RowPacker::new(1024, 1024);
        let mut append = Score::default();
        let mut trigger = None;
        let mut requests = Vec::new();
        for &[w, h] in sizes {
            let request = Request {
                size: [w, h],
                uses: 1,
                resident: false,
            };
            if packer.allocate(w, h).is_some() {
                append.include(&request);
            } else {
                trigger.get_or_insert(requests.len());
            }
            requests.push(request);
        }
        let plan = replacement(
            1024,
            limit,
            &requests,
            append,
            trigger.expect("append fails"),
        )
        .expect("a better order exists");
        assert_eq!(plan.score.keys, sizes.len());
        assert!(plan.slots.iter().all(Option::is_some));
    }
}

#[test]
fn partial_layout_prioritizes_uses_then_keys_then_residency() {
    // A resident square fills the atlas. Two strips with a one-pixel
    // gutter can replace it, but a third strip cannot fit.
    let square = |uses| Request {
        size: [9, 9],
        uses,
        resident: true,
    };
    let strip = || Request {
        size: [4, 9],
        uses: 1,
        resident: false,
    };
    let resident = |uses| Score {
        uses,
        keys: 1,
        resident: 1,
    };
    for uses in [1, 2, 3] {
        let requests = [square(uses), strip(), strip(), strip()];
        let plan = replacement(9, 9, &requests, resident(uses), 1);
        if uses == 3 {
            assert!(plan.is_none(), "more keys cannot offset fewer uses");
        } else {
            let plan = plan.expect("two strips improve uses or distinct keys");
            assert_eq!(plan.score.uses, 2);
            assert_eq!(plan.score.keys, 2);
            assert_eq!(plan.score.resident, 0);
        }
    }
    let tied = [square(1), strip()];
    assert!(replacement(9, 9, &tied, resident(1), 1).is_none());
}

#[test]
fn seeded_layouts_preserve_gutters_scores_and_append_space() {
    let mut seed = 0x5eed_1234_u32;
    let mut sample = |limit: u32| {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        1 + (seed >> 8) % limit
    };
    for case in 0..512 {
        let current = 8 + sample(16);
        let limit = if case % 2 == 0 {
            current
        } else {
            current + sample(40)
        };
        let mut packer = RowPacker::new(current, current);
        let mut append = Score::default();
        let mut requests = Vec::new();
        let mut trigger = None;
        // Only a prefix can be resident. Failed allocations leave the
        // cursor available to smaller requests later in paint order.
        let prefix = sample(4);
        for index in 0..sample(24) {
            let width = sample(limit);
            let height = sample(limit);
            let fits = packer.allocate(width, height).is_some();
            let request = Request {
                size: [width, height],
                uses: sample(8) as usize,
                resident: index < prefix && trigger.is_none() && fits,
            };
            if fits {
                append.include(&request);
            } else {
                trigger.get_or_insert(requests.len());
            }
            requests.push(request);
        }
        let Some(trigger) = trigger else {
            assert!(replacement(current, limit, &requests, append, 0).is_none());
            continue;
        };
        let solve = || replacement(current, limit, &requests, append, trigger);
        let Some(mut plan) = solve() else {
            assert!(solve().is_none());
            continue;
        };
        let repeat = solve().expect("deterministic replacement");
        assert_eq!(plan.slots, repeat.slots);
        assert_eq!(plan.score, repeat.score);
        assert_eq!(plan.packer.width, repeat.packer.width);
        assert!(
            plan.score > append,
            "case {case} replaced a tied or better layout"
        );
        assert!(replacement(current, limit, &requests, plan.score, trigger).is_none());

        let size = plan.packer.width;
        assert!((current..=limit).contains(&size));
        assert_eq!(plan.packer.height, size);
        assert_eq!(plan.slots.len(), requests.len());
        // Mark texels including a trailing gutter, clipped at the
        // texture edge. Also check a future append to the open row.
        let mut occupied = vec![false; (size * size) as usize];
        let mut mark = |(x, y): (u16, u16), [w, h]: [u32; 2]| {
            let (x, y) = (u32::from(x), u32::from(y));
            assert!(x + w <= size && y + h <= size, "case {case}");
            for row in y..(y + h + 1).min(size) {
                for col in x..(x + w + 1).min(size) {
                    let cell = &mut occupied[(row * size + col) as usize];
                    assert!(!*cell, "case {case} overlap at ({col}, {row})");
                    *cell = true;
                }
            }
        };
        let mut actual = Score::default();
        for (request, slot) in requests.iter().zip(plan.slots) {
            if let Some(position) = slot {
                mark(position, request.size);
                actual.uses += request.uses;
                actual.keys += 1;
                actual.resident += usize::from(request.resident);
            }
        }
        assert_eq!(actual, plan.score, "case {case}");
        if let Some(position) = plan.packer.allocate(1, 1) {
            mark(position, [1, 1]);
        }
    }
}

#[test]
fn equal_use_and_key_counts_prefer_the_resident_subset() {
    // A stale entry and the resident strip fill the old atlas. Paint
    // order can pack both new strips, but loses the resident one.
    let requests = [4, 4, 3].map(|width| Request {
        size: [width, 9],
        uses: 1,
        resident: width == 3,
    });
    let append = Score {
        uses: 1,
        keys: 1,
        resident: 1,
    };
    let plan = replacement(9, 9, &requests, append, 0).expect("reclaim the stale entry");
    assert_eq!(plan.score.keys, 2);
    assert_eq!(plan.score.resident, 1);
    assert!(plan.slots[2].is_some());
}

#[test]
fn growth_tracks_each_trigger_and_its_required_dimension() {
    let requests = [[500, 1200], [1200, 900], [3200, 1400], [2600, 1800]].map(|size| Request {
        size,
        uses: 1,
        resident: false,
    });
    // A forces 2048, then C forces 4096. Reserving C first fits C+A
    // on the first row and B+D on the second. A first would strand D.
    let plan = replacement(1024, 4096, &requests, Score::default(), 0).expect("growth");
    assert_eq!(plan.score.keys, 4);
    let narrow = [Request {
        size: [4097, 1],
        uses: 1,
        resident: false,
    }];
    let plan = replacement(1024, 8192, &narrow, Score::default(), 0).expect("growth");
    assert_eq!(plan.packer.width, 4097);
}
