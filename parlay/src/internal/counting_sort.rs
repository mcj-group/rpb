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

use rayon;
use rayon::prelude::*;
use num_traits::cast::ToPrimitive;

use crate::DefInt;
use crate::internal::sequence_ops::scan_inplace;

const SEQ_THRESHOLD: usize = 8192;

// The raw scatter relies on a key converting to the same index during
// counting and writing. An arbitrary ToPrimitive implementation can change.
mod key {
    pub trait BucketKey: num_traits::ToPrimitive + Sync {}
    impl BucketKey for u8 {}
    impl BucketKey for u16 {}
    impl BucketKey for u32 {}
    impl BucketKey for u64 {}
    impl BucketKey for u128 {}
    impl BucketKey for usize {}
    impl BucketKey for i8 {}
    impl BucketKey for i16 {}
    impl BucketKey for i32 {}
    impl BucketKey for i64 {}
    impl BucketKey for i128 {}
    impl BucketKey for isize {}
}


// Accumulate into a zeroed row.
fn seq_count_<F: ToPrimitive>(keys: &[F], counts: &mut [DefInt]) {
    for key in keys {
        counts[key.to_usize().unwrap()] += 1;
    }
}

/// # Safety
/// Each offset must start an exclusive writable range large enough for
/// this block's occurrences of the corresponding key.
unsafe fn seq_write_<T: Copy, F: key::BucketKey>(
    inp: &[T],
    keys: &[F],
    offsets: &[usize],
) {
    let mut local_offsets = offsets.to_vec();
    inp
        .iter()
        .zip(keys.iter())
        .for_each(|(i, k)| {
            let k = k.to_usize().unwrap();
            // SAFETY: Advance once per occurrence in the reserved range.
            unsafe { (local_offsets[k] as *mut T).write(*i); }
            local_offsets[k] += size_of::<T>();
        });
}

fn seq_write_down_<T: Copy, F: ToPrimitive>(
    inp: &[T],
    out: &mut [MaybeUninit<T>],
    keys: &[F],
    offsets: &mut [DefInt]
) {
    // Offsets point at the end of each bucket and are filled downwards, so
    // traverse the input backwards to keep the sort stable (required by LSD
    // radix sort).
    inp
        .iter()
        .zip(keys.iter())
        .rev()
        .for_each(|(i, k)| {
            let k = k.to_usize().unwrap();
            offsets[k] -= 1;
            out[offsets[k] as usize].write(*i);
        });
}

// The caller supplies zeroed counts for this pass.
pub(crate) fn seq_count_sort_<T: Copy, F: ToPrimitive>(
    inp: &[T],
    out: &mut [MaybeUninit<T>],
    keys: &[F],
    counts: &mut [DefInt],
    num_buckets: usize
) {
    seq_count_(&keys[..inp.len()], &mut counts[..num_buckets]);

    // generate offsets
    let mut s = 0;
    counts[..num_buckets]
        .iter_mut()
        .for_each(|c| {
            s += *c;
            *c = s;
        });

    // send to destination
    seq_write_down_(inp, out, keys, counts);
}

pub fn seq_count_sort<T: Copy, F: ToPrimitive>(
    inp: &[T],
    out: &mut [MaybeUninit<T>],
    keys: &[F],
    num_buckets: usize
) -> Vec<DefInt>
{
    assert_eq!(inp.len(), out.len());
    assert_eq!(inp.len(), keys.len());
    assert!(inp.len() <= DefInt::MAX as usize);
    let mut counts = vec![0; num_buckets + 1];
    seq_count_sort_(inp, out, keys, &mut counts, num_buckets);
    counts[num_buckets] = inp.len() as DefInt;
    return counts;
}

pub(super) fn count_sort_with_skip<T, F>(
    inp: &[T],
    out: &mut [MaybeUninit<T>],
    keys: &[F],
    num_buckets: usize,
    _parallelism: f32,
    skip_if_one: bool,
) -> (Vec<DefInt>, bool) where
    T: Copy + Send + Sync,
    F: key::BucketKey,
{
    let n = inp.len();
    assert_eq!(inp.len(), out.len());
    assert_eq!(inp.len(), keys.len());
    assert!(inp.len() <= DefInt::MAX as usize);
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
        .zip(keys[..n].par_chunks(block_size))
        .for_each(|(row, keys_chunk)| {
            // Count locally to avoid false sharing between adjacent rows.
            let mut local = vec![0; num_buckets];
            seq_count_(keys_chunk, &mut local);
            for (slot, count) in row.iter_mut().zip(local) {
                slot.write(count);
            }
        });
    // SAFETY: Each key chunk initialized one full, disjoint row.
    unsafe { counts.set_len(m); }

    // Aggregate block counts, including a trailing zero for the scan.
    let mut bucket_offsets: Vec<DefInt> = (0..num_buckets + 1)
        .into_par_iter()
        .map(|i| {
            if i == num_buckets { return 0; }
            let mut v = 0;
            for j in 0..num_blocks { v += counts[j * num_buckets + i]; }
            v
        }).collect();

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

    // write the results in destination
    inp
        .par_chunks(block_size)
        .zip(keys.par_chunks(block_size))
        .zip(dest_offsets.par_chunks(num_buckets))
        .for_each(|((inp_chunk, keys_chunk), dest_chunk)| {
            // SAFETY: Prefix sums reserve a disjoint range for every
            // (block, bucket) pair using exactly these keys.
            unsafe { seq_write_(inp_chunk, keys_chunk, dest_chunk); }
        });

    return (bucket_offsets, false);
}

/// Always scatter, including when all keys belong to one bucket.
/// A completed scatter initializes every slot in `out`.
pub fn count_sort<T, F>(
    inp: &[T],
    out: &mut [MaybeUninit<T>],
    keys: &[F],
    num_buckets: usize,
    parallelism: f32
) -> (Vec<DefInt>, bool) where
    T: Copy + Send + Sync,
    F: key::BucketKey,
{
    count_sort_with_skip(inp, out, keys, num_buckets, parallelism, false)
}
