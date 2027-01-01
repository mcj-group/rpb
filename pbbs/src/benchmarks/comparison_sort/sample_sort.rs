// ============================================================================
// This code is part of RPB.
// ----------------------------------------------------------------------------
// MIT License
//
// Copyright (c) 2023-present Javad Abdi, Mark C. Jeffrey
//
// Permission is hereby granted, free of charge, to any person obtaining a copy
// of this software and associated documentation files (the "Software"), to deal
// in the Software without restriction, including without limitation the rights
// to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
// copies of the Software, and to permit persons to whom the Software is
// furnished to do so, subject to the following conditions:
//
// The above copyright notice and this permission notice shall be included in all
// copies or substantial portions of the Software.
//
// THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
// IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
// FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
// AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
// LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
// OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
// SOFTWARE.
// ============================================================================

use enhanced_rayon::prelude::*;
use parlay::internal::{counting_sort::count_sort, sequence_ops::tabulate_grained};
use parlay::internal::sequence_ops::copy_chunks;
use parlay::utilities::{hash64, log2_up};
use rayon::prelude::*;
use std::cmp::Ordering;

fn sample_index(i: usize, n: usize) -> usize {
    let range = n as u64;
    let mut state = hash64((i as u64 + 1) * 0x7fff_ffff);
    loop {
        state = hash64(state);
        let product = u128::from(state) * u128::from(range);
        let low = product as u64;
        if low >= range || low >= range.wrapping_neg() % range {
            return (product >> 64) as usize;
        }
    }
}

fn heap_order<T: Copy>(tree: &mut [T], root: usize, pivots: &[T]) {
    let mid = pivots.len() / 2;
    tree[root] = pivots[mid];
    if mid > 0 {
        heap_order(tree, 2 * root + 1, &pivots[..mid]);
        heap_order(tree, 2 * root + 2, &pivots[mid + 1..]);
    }
}

fn ignore_phase(_: &'static str) {}

fn sort_level<T, F>(
    input: Option<&[T]>,
    out: &mut [T],
    less: F,
    stable: bool,
    level: usize,
    mut phase: impl FnMut(&'static str),
) where
    T: Copy + Default + Send + Sync,
    F: Fn(T, T) -> bool + Copy + Send + Sync,
{
    let n = out.len();
    let compare = |a: &T, b: &T| {
        if less(*a, *b) {
            Ordering::Less
        } else if less(*b, *a) {
            Ordering::Greater
        } else {
            Ordering::Equal
        }
    };
    if n <= 1024 || level > 2 {
        if let Some(src) = input {
            copy_chunks(src, out);
        }
        if stable {
            out.sort_by(compare);
        } else if std::mem::size_of::<T>() > 8 {
            parlay::internal::quick_sort(out, less);
        } else {
            out.sort_unstable_by(compare);
        }
        phase("sequential_sort");
        return;
    }

    let src = input.unwrap_or(out);
    let bits = (log2_up(n) - 10 + 1).min(if level == 1 { 10 } else { 8 });
    let buckets = 1 << bits;
    let mut samples = tabulate_grained(buckets * 8, 1000, |i| src[sample_index(i, n)]);
    samples.sort_unstable_by(compare);
    let pivots = tabulate_grained(buckets - 1, 1000, |i| samples[(i + 1) * 8]);
    phase("sample_pivots");

    let duplicates = pivots.windows(2).any(|p| !less(p[0], p[1]));
    let mut tree = vec![T::default(); pivots.len()];
    heap_order(&mut tree, 0, &pivots);
    let ids = tabulate_grained(n, 1000, |i| {
        let mut j = 0;
        for _ in 0..bits {
            j = 2 * j + 1 + usize::from(less(tree[j], src[i]));
        }
        let b = j - tree.len();
        (b + usize::from(duplicates && b < pivots.len() && !less(src[i], pivots[b]))) as u16
    });
    phase("bucket_ids");

    let mut keys = Vec::<T>::with_capacity(n);
    let (offsets, _) = count_sort(src, &mut keys.spare_capacity_mut()[..n], &ids, buckets, 1.0);
    // SAFETY: count_sort fills all n slots, including single-bucket inputs.
    unsafe {
        keys.set_len(n);
    }
    phase("count_sort");

    out.par_ind_chunks_mut(&offsets[..buckets])
        .enumerate()
        .with_gran(1)
        .for_each(|(i, chunk)| {
            if chunk.is_empty() {
                return;
            }
            let src = &keys[offsets[i] as usize..offsets[i + 1] as usize];
            if i == 0 || i == buckets - 1 || less(pivots[i - 1], pivots[i]) {
                sort_level(Some(src), chunk, less, stable, level + 1, ignore_phase);
            } else {
                copy_chunks(src, chunk);
            }
        });
    phase("sort_buckets");
}

pub fn comp_sort<T, F>(inp: &mut [T], less: F, stable: bool)
where
    T: Copy + Default + Send + Sync,
    F: Fn(T, T) -> bool + Copy + Send + Sync,
{
    let mut timer = crate::time_loop::diagnostics::PhaseTimer::new();
    sort_level(None, inp, less, stable, 1, |label| timer.next(label));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pbbs_sample_positions() {
        let positions = [0, 1, 2, 7, 8, 127, 8191].map(|i| sample_index(i, 1_000_000));
        assert_eq!(
            positions,
            [372604, 692920, 810286, 531138, 941052, 976977, 277258]
        );
    }

    #[test]
    fn sample_sort_boundaries_and_duplicates() {
        for n in [0, 1, 1024, 1025, 2048, 8193, 131073] {
            for distinct in [1, 7, 100003] {
                let mut data: Vec<_> = (0..n).map(|i| (i * 7919 % distinct) as i32).collect();
                let mut expected = data.clone();
                expected.sort_unstable();
                comp_sort(&mut data, |x, y| x < y, false);
                assert_eq!(data, expected);
            }
        }
    }
}
