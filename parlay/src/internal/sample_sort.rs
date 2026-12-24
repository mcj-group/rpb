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

use rayon::prelude::*;
use enhanced_rayon::prelude::*;

use num_traits::PrimInt;
use crate::Sequence;
use crate::utilities::{log2_up, hash64};
use crate::internal::{quick_sort, bucket_sort};
use crate::internal::transpose::transpose_buckets;
use crate::internal::merge_sort::as_uninit_slice_mut;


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

// Keep an in-place input borrowed only until its blocks have been copied.
enum Buffers<'a, T, S: ?Sized = [T]> {
    InPlace(&'a mut [T]),
    Separate(&'a S, &'a mut [MaybeUninit<T>]),
}

impl<T: Copy, S: Sequence<Item = T> + ?Sized> Sequence for Buffers<'_, T, S> {
    type Item = T;

    fn len(&self) -> usize {
        match self {
            Self::InPlace(a) => a.len(),
            Self::Separate(_, out) => out.len(),
        }
    }

    #[inline]
    fn at(&self, i: usize) -> T {
        match self {
            Self::InPlace(a) => a[i],
            Self::Separate(src, _) => src.at(i),
        }
    }
}

impl<'a, T: Copy, S: ?Sized> Buffers<'a, T, S> {
    fn destination(self) -> &'a mut [MaybeUninit<T>] {
        match self {
            // SAFETY: Transposition only writes valid copies, even on unwind.
            Self::InPlace(a) => unsafe { as_uninit_slice_mut(a) },
            Self::Separate(_, out) => out,
        }
    }
}

fn copy_block<'a, T: Copy>(
    src: &(impl Sequence<Item = T> + ?Sized),
    start: usize,
    dest: &'a mut [MaybeUninit<T>],
) -> &'a mut [T] {
    for (i, slot) in dest.iter_mut().enumerate() {
        slot.write(src.at(start + i));
    }
    // SAFETY: Each slot was written once before exposing the block.
    unsafe { dest.assume_init_mut() }
}

pub fn sample_sorted<T, F>(
    inp: &(impl Sequence<Item = T> + Sync + ?Sized), less: F, stable: bool,
) -> Vec<T>
where
    T: Copy + Send + Sync,
    F: Fn(T, T) -> bool + Copy + Send + Sync,
{
    let n = inp.len();
    let mut out = Vec::with_capacity(n);
    sample_sort_dispatch(Buffers::Separate(inp, &mut out.spare_capacity_mut()[..n]), less, stable);
    // SAFETY: Either the small-input copy or the transpose filled all slots.
    unsafe { out.set_len(n); }
    out
}

pub fn sample_sort<T, F>(
    inp: &(impl Sequence<Item = T> + Sync + ?Sized), out: &mut [T], less: F, stable: bool,
)
where
    T: Copy + Send + Sync,
    F: Fn(T, T) -> bool + Copy + Send + Sync,
{
    assert_eq!(inp.len(), out.len());
    // SAFETY: The sort never replaces an initialized slot with uninitialized data.
    let dest = unsafe { as_uninit_slice_mut(out) };
    sample_sort_dispatch(Buffers::Separate(inp, dest), less, stable);
}

pub fn sample_sort_inplace<T, F>(arr: &mut [T], less: F, stable: bool)
where
    T: Copy + Send + Sync,
    F: Fn(T, T) -> bool + Copy + Send + Sync,
{
    sample_sort_dispatch(Buffers::<T>::InPlace(arr), less, stable);
}

fn sample_sort_dispatch<T, F>(
    buffers: Buffers<'_, T, impl Sequence<Item = T> + Sync + ?Sized>, less: F, stable: bool,
)
where
    T: Copy + Send + Sync,
    F: Fn(T, T) -> bool + Copy + Send + Sync,
{
    if buffers.len() < u32::MAX as usize {
        sample_sort_::<u32, _, _>(buffers, less, stable);
    } else {
        sample_sort_::<usize, _, _>(buffers, less, stable);
    }
}

fn sample_sort_<C, T, F>(
    buffers: Buffers<'_, T, impl Sequence<Item = T> + Sync + ?Sized>, less: F, stable: bool,
)
where
    C: PrimInt + Default + Send + Sync,
    T: Copy + Send + Sync,
    F: Fn(T, T) -> bool + Copy + Send + Sync,
{
    let n = buffers.len();
    if n < QUICKSORT_THRESHOLD {
        let out = match buffers {
            Buffers::InPlace(a) => a,
            Buffers::Separate(src, dest) => copy_block(src, 0, dest),
        };
        seq_sort_inplace(out, less, stable);
    } else {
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
            .map(|i| buffers.at(hash64(i) as usize % n))
            .collect();
        quick_sort(&mut sample_set, less);
        let pivots: Vec<T> = (0..num_buckets-1)
            .map(|i| sample_set[i * OVER_SAMPLE])
            .collect();

        // As in Parlay, copy each block just before sorting and counting it.
        let mut tmp = Vec::<T>::with_capacity(n);
        let mut counts = Vec::<C>::with_capacity(m + 1);
        assert_eq!(n.div_ceil(block_size), num_blocks);
        tmp.spare_capacity_mut()[..n]
            .par_chunks_mut(block_size)
            .zip(counts.spare_capacity_mut()[..m].par_chunks_mut(num_buckets))
            .enumerate()
            .for_each(|(i, (dest, row))| {
                let block = copy_block(&buffers, i * block_size, dest);
                seq_sort_inplace(block, less, stable);
                row.fill(MaybeUninit::new(C::zero()));
                // SAFETY: Every counter in this row starts at zero.
                get_bucket_counts(block, &pivots, unsafe { row.assume_init_mut() }, less);
            });
        // SAFETY: Both iterators have one chunk per block. Each task
        // initialized its entire input copy and the corresponding count row.
        unsafe {
            tmp.set_len(n);
            counts.set_len(m);
        }
        counts.push(C::zero());

        // move data from blocks to buckets
        let mut bucket_offsets = Vec::<usize>::new();
        let out = buffers.destination();
        // SAFETY: Each row counts precisely its block. The dispatch above
        // selects a count type wide enough for their sum, including n.
        unsafe {
            transpose_buckets(
                &tmp, out, &mut counts, &mut bucket_offsets,
                n, block_size, num_blocks, num_buckets,
            );
        }

        // SAFETY: The scanned bucket ranges cover 0..n and all workers joined.
        let out = unsafe { out.assume_init_mut() };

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
