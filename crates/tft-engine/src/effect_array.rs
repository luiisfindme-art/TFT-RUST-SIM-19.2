//! The room of an ability system's effect array, which decides whether an effect added is in the array at once or waits
//! (asc.rs AscN::take_place):
//! - an application holds the container's lock, and its effect goes to the array's end only while there is room; else it
//!   waits in the pending list;
//! - as the outermost lock goes those that wait and still stand are appended, the array growing when it is full (`grown`);
//!   one that went meanwhile never had a place, so no effect moves for it. Then the places left open are closed from the
//!   last to the first, with no change of the room;
//! - a removal that held no lock before it closes its place itself and may give room back (`shrunk`).

/// Bytes an effect takes
const EFFECT: usize = 0x368;
/// The allocator's page
const PAGE: usize = 4096;
/// The allocator's small sizes, from the first that an effect array can ask for
const SMALL: [usize; 23] = [
    1024, 1168, 1360, 1536, 1632, 1744, 2048, 2448, 2720, 3072, 3264, 4096, 4768, 5120, 5456, 5728, 6144, 7168, 8192, 9552, 10240, 12288, 14336,
];

/// What the allocator gives for `bytes`
fn given(bytes: usize) -> usize {
    SMALL.iter().copied().find(|s| *s >= bytes).unwrap_or_else(|| bytes.div_ceil(PAGE) * PAGE)
}

/// The room of a full array of `max` as it takes one more
pub fn grown(max: usize) -> usize {
    let n = max + 1;
    let ask = if max == 0 { 4 } else { n + 3 * n / 8 + 16 };
    given(ask * EFFECT) / EFFECT
}

/// The room of an array of `max` after a removal that leaves `num`: given back when more than 64 places stand open, or all
/// of them
pub fn shrunk(num: usize, max: usize) -> usize {
    if num == 0 {
        return 0;
    }
    let open = max.saturating_sub(num);
    if open > 64 {
        given(num * EFFECT) / EFFECT
    } else {
        max
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_room_grows_and_shrinks_by_the_allocators_sizes() {
        let steps: Vec<usize> = std::iter::successors(Some(0), |m| Some(grown(*m))).take(6).collect();
        assert_eq!(steps, [0, 4, 23, 51, 89, 140]);
        assert_eq!((shrunk(76, 140), shrunk(75, 140), shrunk(54, 140)), (140, 75, 56));
        assert_eq!(grown(56), 98);
        assert_eq!((shrunk(0, 4), shrunk(1, 4)), (0, 4));
    }
}
