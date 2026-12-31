//! Unreal's unstable sort, for every list the game sorts where keys can tie.

/// Unreal's unstable sort (Algo::Sort, an introsort): a stack of ranges with depth 2 x logf(n) (truncated); a range
/// of 8 or fewer is sorted by moving its greatest to its end (the first greatest by `less(max, item)`), a larger one
/// is partitioned around its middle element (swapped to the front: items not after it go left, items after it right),
/// the smaller half sorted first; at depth 0 a heap sort. Ties come out in the order this leaves them.
pub fn ue_sort<T>(a: &mut [T], mut less: impl FnMut(&T, &T) -> bool) {
    let n = a.len();
    if n < 2 {
        return;
    }
    fn sift_down<T>(a: &mut [T], mut i: usize, count: usize, less: &mut impl FnMut(&T, &T) -> bool) {
        // with the reversed predicate (a max-heap for `less`)
        loop {
            let l = 2 * i + 1;
            if l >= count {
                break;
            }
            let r = l + 1;
            let mut c = l;
            if r < count {
                c = if less(&a[r], &a[l]) { l } else { r };
            }
            if !less(&a[i], &a[c]) {
                break;
            }
            a.swap(c, i);
            i = c;
        }
    }
    let mut stack: Vec<(usize, usize, u32)> = vec![(0, n - 1, ((n as f32).ln() * 2.0) as u32)];
    while let Some(top) = stack.pop() {
        let (mut min, mut max, mut depth) = top;
        loop {
            let count = max - min + 1;
            if depth == 0 {
                let h = &mut a[min..=max];
                if count >= 2 {
                    let mut i = (count - 2) / 2 + 1;
                    while i > 0 {
                        i -= 1;
                        sift_down(h, i, count, &mut less);
                    }
                    let mut k = count - 1;
                    while k > 0 {
                        h.swap(0, k);
                        sift_down(h, 0, k, &mut less);
                        k -= 1;
                    }
                }
                break;
            }
            if count <= 8 {
                let mut hi = max;
                while hi > min {
                    let mut m = min;
                    for it in min + 1..=hi {
                        if less(&a[m], &a[it]) {
                            m = it;
                        }
                    }
                    a.swap(m, hi);
                    hi -= 1;
                }
                break;
            }
            a.swap(min + count / 2, min);
            let (mut lo, mut up) = (min, max + 1);
            loop {
                lo += 1;
                while lo <= max && !less(&a[min], &a[lo]) {
                    lo += 1;
                }
                up -= 1;
                while up > min && !less(&a[up], &a[min]) {
                    up -= 1;
                }
                if lo > up {
                    break;
                }
                a.swap(lo, up);
            }
            a.swap(min, up);
            depth -= 1;
            if up as isize - 1 - min as isize >= max as isize - lo as isize {
                if min + 1 < up {
                    stack.push((min, up - 1, depth));
                }
                if max > lo {
                    min = lo;
                    continue;
                }
            } else {
                if max > lo {
                    stack.push((lo, max, depth));
                }
                if min + 1 < up {
                    max = up - 1;
                    continue;
                }
            }
            break;
        }
    }
}

#[cfg(test)]
mod ue_sort_tests {
    use super::ue_sort;

    /// Every length comes out sorted (small ranges, partitions, and the heap sort past the depth), with no item lost.
    #[test]
    fn ue_sort_orders_every_length() {
        let mut seed = 12345u64;
        for n in 0..200usize {
            let mut v: Vec<(u32, usize)> = (0..n)
                .map(|i| {
                    seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                    (((seed >> 33) % 7) as u32, i)
                })
                .collect();
            ue_sort(&mut v, |a, b| a.0 < b.0);
            assert!(v.windows(2).all(|w| w[0].0 <= w[1].0), "length {n}");
            let mut ids: Vec<usize> = v.iter().map(|x| x.1).collect();
            ids.sort();
            assert_eq!(ids, (0..n).collect::<Vec<_>>());
        }
    }
}
