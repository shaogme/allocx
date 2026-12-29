use crate::{limits::CompileError, storage::Meter};
use core::cmp::Ordering;

fn sift<T>(
    a: &mut [T],
    mut i: usize,
    cmp: &mut impl FnMut(&T, &T, &mut Meter) -> Result<Ordering, CompileError>,
    meter: &mut Meter,
) -> Result<(), CompileError> {
    while i < a.len() / 2 {
        let mut child = 2 * i + 1;
        if child + 1 < a.len() && cmp(&a[child], &a[child + 1], meter)?.is_lt() {
            child += 1;
        }
        if !cmp(&a[i], &a[child], meter)?.is_lt() {
            break;
        }
        meter.tick(1)?;
        a.swap(i, child);
        i = child;
    }
    Ok(())
}

fn insertion_sort<T>(
    a: &mut [T],
    cmp: &mut impl FnMut(&T, &T, &mut Meter) -> Result<Ordering, CompileError>,
    meter: &mut Meter,
) -> Result<(), CompileError> {
    for i in 1..a.len() {
        let mut j = i;
        while j > 0 && cmp(&a[j], &a[j - 1], meter)?.is_lt() {
            meter.tick(1)?;
            a.swap(j - 1, j);
            j -= 1;
        }
    }
    Ok(())
}

pub(super) struct Sort;

impl Sort {
    pub(super) fn run<T>(
        a: &mut [T],
        mut cmp: impl FnMut(&T, &T, &mut Meter) -> Result<Ordering, CompileError>,
        meter: &mut Meter,
    ) -> Result<(), CompileError> {
        if a.len() <= 12 {
            insertion_sort(a, &mut cmp, meter)?;
        } else {
            // Already sorted or reverse-sorted Unicode ranges occur frequently. Charge
            // comparisons normally; the unsorted fallback remains bounded by O(n log n).
            let mut ascending = true;
            let mut descending = true;
            for pair in a.windows(2) {
                let order = cmp(&pair[0], &pair[1], meter)?;
                ascending &= !order.is_gt();
                descending &= !order.is_lt();
                if !ascending && !descending {
                    break;
                }
            }
            if ascending {
                return Ok(());
            }
            if descending {
                meter.tick(a.len() / 2)?;
                a.reverse();
                return Ok(());
            }
            for i in (0..a.len() / 2).rev() {
                sift(a, i, &mut cmp, meter)?;
            }
            for end in (1..a.len()).rev() {
                meter.tick(1)?;
                a.swap(0, end);
                sift(&mut a[..end], 0, &mut cmp, meter)?;
            }
        }
        Ok(())
    }
}
