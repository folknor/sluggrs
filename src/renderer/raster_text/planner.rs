//! Placement is independent of emission order. All coordinates are proposals
//! until the renderer has the pixels needed to install a better layout.

use super::RowPacker;
use std::cmp::Reverse;

pub(super) type Slot = (u16, u16);

pub(super) struct Request {
    pub size: [u32; 2],
    pub uses: usize,
    pub resident: bool,
}

#[derive(Default, PartialEq, Eq, PartialOrd, Ord, Debug, Clone, Copy)]
pub(super) struct Score {
    pub uses: usize,
    pub keys: usize,
    pub resident: usize,
}

impl Score {
    pub fn include(&mut self, request: &Request) {
        self.uses += request.uses;
        self.keys += 1;
        self.resident += usize::from(request.resident);
    }
}

pub(super) struct Plan {
    pub packer: RowPacker,
    pub slots: Vec<Option<Slot>>,
    pub score: Score,
}

/// In the tallest-first pass every later image fits the height of a
/// closed row. Index the remaining widths by their subtree maximum so a
/// long stream of wide, shallow bitmaps cannot cause a quadratic scan.
struct ClosedRows {
    width: u32,
    tops: Vec<u32>,
    free: Vec<u32>,
}

impl ClosedRows {
    fn new(size: u32, count: usize) -> Self {
        // Even one-pixel rows need a gutter before the next row.
        let leaves = count.min(size.div_ceil(2) as usize).next_power_of_two();
        Self {
            width: size,
            tops: Vec::new(),
            free: vec![0; 2 * leaves],
        }
    }

    fn update(&mut self, mut node: usize, remaining: u32) {
        self.free[node] = remaining;
        while node > 1 {
            node /= 2;
            self.free[node] = self.free[node * 2].max(self.free[node * 2 + 1]);
        }
    }

    fn close(&mut self, (x, y): (u32, u32)) {
        if x < self.width {
            self.update(self.free.len() / 2 + self.tops.len(), self.width - x);
            self.tops.push(y);
        }
    }

    fn allocate(&mut self, w: u32) -> Option<Slot> {
        if self.free[1] < w {
            return None;
        }
        let leaves = self.free.len() / 2;
        let mut node = 1;
        while node < leaves {
            node *= 2;
            node += usize::from(self.free[node] < w);
        }
        let x = self.width - self.free[node];
        let y = self.tops[node - leaves];
        self.update(node, self.free[node].saturating_sub(w + 1));
        Some((x as u16, y as u16))
    }
}

impl Plan {
    fn simulate(size: u32, requests: &[Request], order: &[usize], first_fit: bool) -> Self {
        let mut packer = RowPacker::new(size, size);
        let mut slots = vec![None; requests.len()];
        let mut score = Score::default();
        let mut rows = first_fit.then(|| ClosedRows::new(size, order.len()));
        for &i in order {
            let request = &requests[i];
            let [w, h] = request.size;
            if w > size || h > size {
                continue;
            }
            let mut slot = rows.as_mut().and_then(|closed| closed.allocate(w));
            if slot.is_none() {
                let previous = (packer.cursor_x, packer.cursor_y);
                slot = packer.allocate(w, h);
                if packer.cursor_y != previous.1
                    && let Some(closed) = &mut rows
                {
                    closed.close(previous);
                }
            }
            if slot.is_some() {
                score.include(request);
                slots[i] = slot;
            }
        }
        Self {
            packer,
            slots,
            score,
        }
    }
}

/// A tie keeps the current binding, then the smaller of two new textures.
/// Try both historical growth orders, plus heuristics for full and partial
/// streams. This is a bounded set of candidates, not an optimal bin solver.
#[hotpath::measure]
pub(super) fn replacement(
    current: u32,
    limit: u32,
    requests: &[Request],
    append: Score,
    trigger: usize,
) -> Option<Plan> {
    if append.keys == requests.len() {
        return None;
    }
    let paint: Vec<_> = (0..requests.len()).collect();
    let mut trigger_first = paint.clone();
    trigger_first[..=trigger].rotate_right(1);
    let mut tallest = paint.clone();
    tallest.sort_unstable_by_key(|&i| (Reverse(requests[i].size[1]), i));
    let mut frequent = paint.clone();
    let area = |i: usize| {
        let [w, h] = requests[i].size;
        u64::from(w) * u64::from(h)
    };
    frequent.sort_unstable_by_key(|&i| (Reverse(requests[i].uses), area(i), i));
    let mut smallest = paint.clone();
    smallest.sort_unstable_by_key(|&i| (area(i), i));

    let mut best = None;
    let mut score = append;
    // Merge the ordinary doubling sequence with the previous allocator's
    // growth sizes. A large triggering image can require an intermediate
    // non-power-of-two texture, and the next failure can be a different key.
    let grow = |size: u32, index: usize| {
        let [w, h] = requests[index].size;
        (size * 2).max(w).max(h).min(limit)
    };
    let mut growth = grow(current, trigger);
    let mut doubling = current;
    let mut size = current;
    loop {
        let reserved = Plan::simulate(size, requests, &trigger_first, false);
        if size == growth
            && size < limit
            && let Some(next) = reserved.slots.iter().position(Option::is_none)
        {
            growth = grow(size, next);
            trigger_first.copy_from_slice(&paint);
            trigger_first[..=next].rotate_right(1);
        }
        let orders = [
            (&paint, false),
            (&tallest, true),
            (&frequent, false),
            (&smallest, false),
        ];
        for plan in std::iter::once(reserved).chain(
            orders
                .into_iter()
                .map(|(order, first_fit)| Plan::simulate(size, requests, order, first_fit)),
        ) {
            if plan.score > score {
                score = plan.score;
                best = Some(plan);
                if score.keys == requests.len() {
                    return best;
                }
            }
        }
        if size == limit {
            return best;
        }
        if size == doubling {
            doubling = (size * 2).min(limit);
        }
        size = doubling.min(growth);
    }
}

#[cfg(test)]
mod tests {
    use super::ClosedRows;

    #[test]
    fn width_index_matches_a_linear_first_fit_scan() {
        let mut rows = ClosedRows::new(1024, 300);
        let mut linear = Vec::new();
        for i in 0..300 {
            let row = (1 + (i * 571) % 1023, i * 3);
            rows.close(row);
            linear.push(row);
        }
        for i in 0..2048 {
            let w = 1 + (i * 127) % 700;
            let expected = linear
                .iter_mut()
                .find(|(x, _)| *x + w <= 1024)
                .map(|(x, y)| {
                    let slot = (*x as u16, *y as u16);
                    *x += w + 1;
                    slot
                });
            assert_eq!(rows.allocate(w), expected);
        }
    }
}
