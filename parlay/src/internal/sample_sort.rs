use std::mem::size_of;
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

use rayon::prelude::*;
use enhanced_rayon::prelude::*;

use num_traits::PrimInt;
use crate::utilities::{log2_up, hash64};
use crate::internal::{quick_sort, bucket_sort};
use crate::internal::transpose::transpose_buckets;


const QUICKSORT_THRESHOLD: usize = 16384;
const OVER_SAMPLE: usize = 8;


// The caller must provide zero-initialized counts.
fn get_bucket_counts<T, F, C: PrimInt>(
    arr: &[T],
    pivots: &[T],
    counts: &mut [C],
    less: F
) where
    T: Copy,
    F: Fn(T, T) -> bool + Copy,
{
    if arr.len() == 0 || pivots.len() == 0 { return; }
    let (mut ai, mut pi, mut ci) = (0, 0, 0);
    let (a_end, p_end, c_end) = (arr.len(), pivots.len(), counts.len());
    loop {
        while less(arr[ai], pivots[pi]) {
            debug_assert_ne!(ci, c_end);
            counts[ci] = counts[ci] + C::one();
            ai += 1; if ai == a_end { return; }
        }
        pi += 1; ci += 1;
        if pi == p_end { break; }
        if !less(pivots[pi-1], pivots[pi]) {
            while !less(pivots[pi], arr[ai]) {
                debug_assert_ne!(ci, c_end);
                counts[ci] = counts[ci] + C::one();
                ai += 1; if ai == a_end { return; }
            }
            pi += 1; ci += 1;
            if pi == p_end { break; }
        }
    }
    debug_assert_ne!(ci, c_end);
    counts[ci] = C::from(a_end - ai).unwrap();
}

fn seq_sort_inplace<T, F>(inp: &mut [T], less: F, stable: bool)
where
    T: Copy + Send + Sync,
    F: Fn(T, T) -> bool + Copy + Send + Sync,
{
    if size_of::<T>() > 8 {
        if !stable { quick_sort(inp, less); }
        else { bucket_sort(inp, less, true); }
    }
    else { bucket_sort(inp, less, stable); }
}

pub fn sample_sort<T, F>(inp: &[T], out: &mut [T], less: F, stable: bool)
where
    T: Copy + Send + Sync,
    F: Fn(T, T) -> bool + Copy + Send + Sync,
{
    assert_eq!(inp.len(), out.len());
    sample_sort_dispatch(Some(inp), out, less, stable);
}

pub fn sample_sort_inplace<T, F>(arr: &mut [T], less: F, stable: bool)
where
    T: Copy + Send + Sync,
    F: Fn(T, T) -> bool + Copy + Send + Sync,
{
    sample_sort_dispatch(None, arr, less, stable);
}

fn sample_sort_dispatch<T, F>(inp: Option<&[T]>, out: &mut [T], less: F, stable: bool)
where
    T: Copy + Send + Sync,
    F: Fn(T, T) -> bool + Copy + Send + Sync,
{
    if out.len() < u32::MAX as usize {
        sample_sort_::<u32, _, _>(inp, out, less, stable);
    } else {
        sample_sort_::<usize, _, _>(inp, out, less, stable);
    }
}

fn sample_sort_<C, T, F>(inp: Option<&[T]>, out: &mut [T], less: F, stable: bool)
where
    C: PrimInt + Default + Send + Sync,
    T: Copy + Send + Sync,
    F: Fn(T, T) -> bool + Copy + Send + Sync,
{
    let n = out.len();
    if n < QUICKSORT_THRESHOLD {
        if let Some(src) = inp { out.copy_from_slice(src); }
        seq_sort_inplace(out, less, stable);
    } else {
        // In-place sorting reads out only until the input copy is complete.
        let inp = inp.unwrap_or(&*out);
        let (bucket_quotient, block_quotient) =
            if size_of::<T>() > 8 { (3, 3) } else { (4, 4) };
        let sqrt = f64::sqrt(n as f64) as usize;
        let num_blocks = 1 << log2_up((sqrt / block_quotient) + 1);
        let block_size = ((n-1) / num_blocks) + 1;
        let num_buckets = (sqrt / bucket_quotient) + 1;
        let sample_set_size = num_buckets * OVER_SAMPLE;
        let m = num_blocks.checked_mul(num_buckets).unwrap();

        // generate and sort random samples
        let mut sample_set: Vec<_> = (0..sample_set_size as u64)
            .into_par_iter()
            .map(|i| inp[hash64(i) as usize % n])
            .collect();
        quick_sort(&mut sample_set, less);
        let pivots: Vec<T> = (0..num_buckets-1)
            .map(|i| sample_set[i * OVER_SAMPLE])
            .collect();

        let mut tmp: Vec<T> = (0..n)
            .into_par_iter()
            .map(|i| inp[i])
            .collect();
        let mut counts: Vec<C> = (0..m+1)
            .into_par_iter()
            .map(|_| C::zero())
            .collect();

        // sort each block and merge with samples to get counts for each bucket
        (
            (&mut tmp).par_chunks_mut(block_size),
            (&mut counts).par_chunks_mut(num_buckets)
        )
            .into_par_iter()
            .for_each(|(tmp, cnt)| {
                seq_sort_inplace(tmp, less, stable);
                get_bucket_counts(tmp, &pivots, cnt, less);
            });

        // move data from blocks to buckets
        let mut bucket_offsets = Vec::<usize>::new();
        // SAFETY: Each row counts precisely its block. The dispatch above
        // selects a count type wide enough for their sum, including n.
        unsafe {
            transpose_buckets(
                &tmp, out, &mut counts, &mut bucket_offsets,
                n, block_size, num_blocks, num_buckets,
            );
        }

        // sort within each bucket
        out
            .par_ind_chunks_mut(&bucket_offsets[..num_buckets])
            .enumerate()
            .for_each(|(i, out)| {
                if i==0 || i==num_buckets-1 || less(pivots[i-1], pivots[i]) {
                    seq_sort_inplace(out, less, stable);
                }
            });
    }
}
