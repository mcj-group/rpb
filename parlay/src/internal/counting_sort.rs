use std::mem::{size_of, MaybeUninit};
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
use rayon::prelude::*;
use num_traits::cast::ToPrimitive;

use crate::{DefInt, Sequence};
use crate::internal::sequence_ops::scan_inplace;

const SEQ_THRESHOLD: usize = 8192;

// Limit each scatter to the ranges computed during counting. A delayed key
// may use interior mutability, so even a safe Fn can change between passes.
const KEY_CHANGED: &str = "counting sort: bucket exceeded its count";

fn seq_count_<F: ToPrimitive>(
    keys: &(impl Sequence<Item = F> + ?Sized),
    range: std::ops::Range<usize>,
    counts: &mut [DefInt],
) {
    for i in range {
        counts[keys.at(i).to_usize().unwrap()] += 1;
    }
}

/// # Safety
/// Each offset must address a disjoint writable range of the given count.
/// All ranges must stay valid for the duration of this block's scatter.
unsafe fn seq_write_<T: Copy, F: ToPrimitive>(
    inp: &(impl Sequence<Item = T> + ?Sized),
    keys: &(impl Sequence<Item = F> + ?Sized),
    range: std::ops::Range<usize>,
    offsets: &[usize],
    counts: &[DefInt],
) {
    let mut buckets: Vec<_> = offsets.iter().zip(counts).map(|(&ptr, &len)| {
        // SAFETY: The caller partitions the output by block and bucket.
        unsafe { std::slice::from_raw_parts_mut(ptr as *mut MaybeUninit<T>, len as usize) }
    }).collect();
    for i in range {
        let k = keys.at(i).to_usize().unwrap();
        let slot = buckets[k].split_off_first_mut().expect(KEY_CHANGED);
        // Match Parlay's 64-byte lookahead on the target architecture.
        #[cfg(target_arch = "x86_64")]
        {
            use std::arch::x86_64::{_mm_prefetch, _MM_HINT_T0};
            let next = slot.as_mut_ptr().cast::<i8>().wrapping_add(64);
            // SAFETY: SSE is baseline on x86-64. This is a non-faulting hint,
            // with no Rust dereference of the lookahead address.
            unsafe { _mm_prefetch(next, _MM_HINT_T0); }
        }
        slot.write(inp.at(i));
    }
}

// Both scratch slices have one entry per bucket. The caller zeroes starts.
pub(crate) fn seq_count_sort_<T: Copy, F: ToPrimitive>(
    inp: &(impl Sequence<Item = T> + ?Sized),
    out: &mut [MaybeUninit<T>],
    keys: &(impl Sequence<Item = F> + ?Sized),
    starts: &mut [DefInt],
    ends: &mut [DefInt],
) {
    let n = out.len();
    assert_eq!(starts.len(), ends.len());
    seq_count_(keys, 0..n, starts);
    let mut sum = 0;
    for (start, end) in starts.iter_mut().zip(ends.iter_mut()) {
        let count = *start;
        *start = sum;
        sum += count;
        *end = sum;
    }

    // Fill downwards in reverse input order to keep the radix pass stable.
    for i in (0..n).rev() {
        let k = keys.at(i).to_usize().unwrap();
        assert!(ends[k] > starts[k], "{}", KEY_CHANGED);
        ends[k] -= 1;
        out[ends[k] as usize].write(inp.at(i));
    }
}

pub fn seq_count_sort<T: Copy, F: ToPrimitive>(
    inp: &(impl Sequence<Item = T> + ?Sized),
    out: &mut [MaybeUninit<T>],
    keys: &(impl Sequence<Item = F> + ?Sized),
    num_buckets: usize,
) -> Vec<DefInt> {
    let n = out.len();
    assert_eq!(inp.len(), n);
    assert_eq!(keys.len(), n);
    assert!(n <= DefInt::MAX as usize);
    let mut offsets = vec![0; num_buckets + 1];
    let mut ends = vec![0; num_buckets];
    seq_count_sort_(inp, out, keys, &mut offsets[..num_buckets], &mut ends);
    offsets[num_buckets] = n as DefInt;
    offsets
}

pub(super) fn count_sort_with_skip<T, F>(
    inp: &(impl Sequence<Item = T> + Sync + ?Sized),
    out: &mut [MaybeUninit<T>],
    keys: &(impl Sequence<Item = F> + Sync + ?Sized),
    num_buckets: usize,
    _parallelism: f32,
    skip_if_one: bool,
) -> (Vec<DefInt>, bool) where
    T: Copy + Send + Sync,
    F: ToPrimitive,
{
    let n = out.len();
    assert_eq!(inp.len(), n);
    assert_eq!(keys.len(), n);
    assert!(n <= DefInt::MAX as usize);
    if n == 0 { return (vec![], false); }
    let num_threads = rayon::current_num_threads();

    let num_blocks = 1 + n * size_of::<T>() / 5000.max(num_buckets * 500);

    if n < SEQ_THRESHOLD || num_blocks == 1 || num_threads == 1 {
        return (seq_count_sort(inp, out, keys, num_buckets), false);
    }

    let block_size = n.div_ceil(num_blocks);
    // Rounding up block_size can leave fewer chunks than requested.
    let num_blocks = n.div_ceil(block_size);
    let m = num_blocks.checked_mul(num_buckets).unwrap();
    let mut counts = Vec::<DefInt>::with_capacity(m);

    counts.spare_capacity_mut()[..m]
        .par_chunks_mut(num_buckets)
        .enumerate()
        .with_gran(1)
        .for_each(|(block, row)| {
            let start = block * block_size;
            // Count locally to avoid false sharing between adjacent rows.
            let mut local = vec![0; num_buckets];
            seq_count_(keys, start..n.min(start + block_size), &mut local);
            for (slot, count) in row.iter_mut().zip(local) {
                slot.write(count);
            }
        });
    // SAFETY: Each block initialized one full, disjoint row.
    unsafe { counts.set_len(m); }

    // Parlay schedules bucket reductions and offset columns at the same grain.
    let bucket_grain = 1 + 1024 / num_blocks;
    let mut bucket_offsets = Vec::<DefInt>::with_capacity(num_buckets + 1);
    bucket_offsets.spare_capacity_mut()[..num_buckets]
        .par_iter_mut()
        .enumerate()
        .with_gran(bucket_grain)
        .for_each(|(i, slot)| {
            let mut v = 0;
            for j in 0..num_blocks { v += counts[j * num_buckets + i]; }
            slot.write(v);
        });
    // SAFETY: Each bucket wrote its total before the join.
    unsafe { bucket_offsets.set_len(num_buckets); }
    bucket_offsets.push(0);

    // Only callers that can keep using the input may skip the scatter.
    let one_bucket = skip_if_one && bucket_offsets[..num_buckets].contains(&(n as DefInt));

    // scan (prefix sum) on offsets array
    let _t = scan_inplace(&mut bucket_offsets, false, |a, b| a + b);
    debug_assert_eq!(_t as usize, n);

    if one_bucket { return (bucket_offsets, true); }

    // calculate destination offsets
    let mut dest_offsets = Vec::<usize>::with_capacity(m);
    let dst = dest_offsets.as_mut_ptr() as usize;
    let out_base = out.as_mut_ptr() as usize;

    bucket_offsets[..num_buckets]
        .par_iter()
        .enumerate()
        .with_gran(bucket_grain)
        .for_each(|(i, bo)| {
            let mut v = out_base + *bo as usize * size_of::<T>();
            for j in 0..num_blocks {
                let idx = j * num_buckets + i;
                // SAFETY: Each iteration owns column i, and idx is below m.
                unsafe { (dst as *mut usize).add(idx).write(v); }
                v += counts[idx] as usize * size_of::<T>();
            }
        });
    // SAFETY: All columns have finished, including entries with zero counts.
    unsafe { dest_offsets.set_len(m); }

    // Each block consumes exactly as many slots as it counted. Checking
    // each bucket's capacity therefore also guarantees full initialization.
    dest_offsets.par_chunks(num_buckets)
        .zip(counts.par_chunks(num_buckets))
        .enumerate()
        .with_gran(1)
        .for_each(|(block, (offsets, row))| {
            let start = block * block_size;
            let range = start..n.min(start + block_size);
            // SAFETY: Prefix sums give each (block, bucket) a disjoint
            // range in out, sized by the corresponding entry in row.
            unsafe { seq_write_(inp, keys, range, offsets, row); }
        });

    return (bucket_offsets, false);
}

/// Always scatter, including when all keys belong to one bucket.
/// A completed scatter initializes every slot in `out`.
pub fn count_sort<T, F>(
    inp: &(impl Sequence<Item = T> + Sync + ?Sized),
    out: &mut [MaybeUninit<T>],
    keys: &(impl Sequence<Item = F> + Sync + ?Sized),
    num_buckets: usize,
    parallelism: f32
) -> (Vec<DefInt>, bool) where
    T: Copy + Send + Sync,
    F: ToPrimitive,
{
    count_sort_with_skip(inp, out, keys, num_buckets, parallelism, false)
}
