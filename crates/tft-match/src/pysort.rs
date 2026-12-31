//! A stable sort for short lists: the ordered run at the start is found, then a binary insertion sort takes in the
//! rest. The order of the comparisons is fixed, so a comparator that is not fully consistent has one defined result
//! too.

use std::cmp::Ordering;

pub fn sort_small<T: Clone>(v: &mut [T], mut cmp: impl FnMut(&T, &T) -> Ordering) {
    let n = v.len();
    if n < 2 {
        return;
    }
    // Long lists go the same way: for a consistent comparison every stable sort gives the same order.
    let mut lt = |a: &T, b: &T| cmp(a, b) == Ordering::Less;
    // a strictly descending run is reversed, otherwise the run is a non-descending one
    let mut run = 2usize;
    if lt(&v[1], &v[0]) {
        while run < n && lt(&v[run], &v[run - 1]) {
            run += 1;
        }
        v[..run].reverse();
    } else {
        while run < n && !lt(&v[run], &v[run - 1]) {
            run += 1;
        }
    }
    // binary insertion of the items after the run
    for start in run..n {
        let pivot = v[start].clone();
        let (mut l, mut r) = (0usize, start);
        while l < r {
            let p = l + ((r - l) >> 1);
            if lt(&pivot, &v[p]) {
                r = p;
            } else {
                l = p + 1;
            }
        }
        let mut k = start;
        while k > l {
            v[k] = v[k - 1].clone();
            k -= 1;
        }
        v[l] = pivot;
    }
}

#[cfg(test)]
mod tests {
    use super::sort_small;

    /// Lists of 64 and more items sort stably too (a target sort over many actors).
    #[test]
    fn long_lists_sort_stably() {
        for n in [63usize, 64, 65, 200] {
            let v: Vec<(u32, usize)> = (0..n).map(|i| (((i * 7919) % 13) as u32, i)).collect();
            let mut got = v.clone();
            sort_small(&mut got, |a, b| a.0.cmp(&b.0));
            let mut want = v.clone();
            want.sort_by_key(|x| x.0);
            assert_eq!(got, want, "n = {n}");
        }
    }
}
