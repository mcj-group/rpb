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

use crate::{delayed_tabulate, DefInt};
use crate::utilities::log2_up;
use crate::internal::counting_sort::{count_sort_with_skip, seq_count_sort_};

const RADIX: usize = 8;
const MAX_BUCKETS: usize = 1 << RADIX;

fn ignore_phase(_: &'static str) {}


// Match Parlay's uninitialized_relocate_n for contiguous, copyable keys.
fn copy_back<T: Copy + Send + Sync>(src: &[MaybeUninit<T>], dst: &mut [MaybeUninit<T>]) {
    let chunk = (1024 * size_of::<usize>() / size_of::<T>().max(1)).max(1);
    dst.par_chunks_mut(chunk)
        .zip(src.par_chunks(chunk))
        .with_gran(1)
        .for_each(|(to, from)| to.copy_from_slice(from));
}

/// # Safety
/// The slices must have equal lengths that fit in DefInt, and all slots
/// in `inp` must be initialized on entry.
unsafe fn seq_radix_sort_<T: Copy + Send + Sync, F: Fn(T) -> DefInt>(
    inp: &mut [MaybeUninit<T>],
    out: &mut [MaybeUninit<T>],
    g: &F,
    bits: usize,
    inplace: bool
) {
    let n = inp.len();
    if n == 0 { return; }
    let mut swapped = false;
    let mut bit_offset = 0;
    let mut bits = bits;
    while bits > 0 {
        let mut counts = [0; MAX_BUCKETS];
        let mut ends = [0; MAX_BUCKETS];
        let round_bits = RADIX.min(bits);
        let num_buckets = 1 << round_bits;
        let mask = num_buckets - 1;

        let (src, dst) = if swapped {
            (&*out, &mut *inp)
        } else {
            (&*inp, &mut *out)
        };
        // SAFETY: The caller initialized the first input. Each completed
        // digit pass initializes the entire source of the next pass.
        let src = unsafe { src.assume_init_ref() };
        let keys = delayed_tabulate(n, |i| (g(src[i]) >> bit_offset) & mask);
        let buckets = num_buckets as usize;
        seq_count_sort_(src, dst, &keys, &mut counts[..buckets], &mut ends[..buckets]);

        bits = bits - round_bits;
        bit_offset = bit_offset + round_bits;
        swapped = !swapped;
    }

    if swapped && inplace { copy_back(out, inp); }
    else if !swapped && !inplace { copy_back(inp, out); }
}


pub fn seq_radix_sort<T: Copy + Send + Sync, F: Fn(T) -> DefInt>(
    inp: &[T],
    out: &mut [MaybeUninit<T>],
    tmp: &mut [MaybeUninit<T>],
    g: &F,
    key_bits: usize
) {
    assert_eq!(inp.len(), out.len());
    assert_eq!(inp.len(), tmp.len());
    assert!(inp.len() <= DefInt::MAX as usize);
    let inplace = key_bits.div_ceil(RADIX) % 2 == 1;
    let (src, dst) = if inplace { (out, tmp) } else { (tmp, out) };
    src.write_copy_of_slice(inp);
    // SAFETY: The copy above initialized every slot in src.
    unsafe { seq_radix_sort_(src, dst, g, key_bits, inplace); }
}

/// # Safety
/// The slices must have equal lengths that fit in DefInt.
/// With no original input, `tmp` must contain the previous scatter's output.
/// On return the sorted range is in `tmp` if IN_PLACE and in `out` otherwise.
unsafe fn integer_sort_r<const IN_PLACE: bool, T, F>(
    original: Option<&[T]>,
    out: &mut [MaybeUninit<T>],
    tmp: &mut [MaybeUninit<T>],
    g: &F,
    key_bits: usize,
    num_buckets: usize,
    parallelism: f32,
    phase: &mut impl FnMut(&'static str),
) -> Vec<DefInt> where
    F: Fn(T) -> DefInt + Sync + Send,
    T: Copy + Send + Sync,
{
    debug_assert!(!IN_PLACE || original.is_none());
    let inp = match original {
        Some(src) => src,
        // SAFETY: Only recursive calls read tmp, after a completed scatter.
        None => unsafe { tmp.assume_init_ref() },
    };
    let n = inp.len();
    let cache_per_thread = 1000000usize;
    let sz = 2 * size_of::<T>() * n / cache_per_thread;
    let base_bits = if sz > 0 { log2_up(sz) } else { 0 };
    // keep between 8 and 13
    let base_bits = 8.max(13.min(base_bits));
    let return_offsets = num_buckets > 0;

    if key_bits == 0 {
        if !IN_PLACE { out.write_copy_of_slice(inp); }
        phase("copy");
        if !return_offsets { return vec![]; }
        let mut offsets = vec![n as DefInt; num_buckets + 1];
        offsets[0] = 0;
        return offsets;
    }
    // sequential sort for small inputs or small parallelism
    else if (n < 1 << 17 || parallelism < 0.0001) && !return_offsets {
        if let Some(src) = original {
            seq_radix_sort(src, out, tmp, g, key_bits);
        } else if !IN_PLACE && key_bits.div_ceil(RADIX) % 2 == 1 {
            copy_back(tmp, out);
            unsafe { seq_radix_sort_(out, tmp, g, key_bits, true); }
        } else {
            // SAFETY: With no original input, tmp is initialized on entry.
            unsafe { seq_radix_sort_(tmp, out, g, key_bits, IN_PLACE); }
        }
        phase("sequential_radix_sort");
        return vec![];
    }
    // single parallel count sort for few bits
    else if key_bits <= base_bits {
        let mask = (1 << key_bits) - 1;
        let get_bits = delayed_tabulate(n, |i| g(inp[i]) & mask);
        let num_bkts = if num_buckets == 0 {1 << key_bits} else {num_buckets};

        let (offsets, one_bucket) = count_sort_with_skip(
            inp, out, &get_bits, num_bkts, parallelism, IN_PLACE);
        if IN_PLACE && !one_bucket {
            copy_back(out, tmp);
        }

        phase("count_sort");
        if return_offsets {return offsets;} else {return vec![]};
    }
    else { // recursive case:
        let bits = 8;
        let shift_bits = key_bits - bits;
        let num_outer_buckets = 1usize << bits;
        let num_inner_buckets =
            if return_offsets { 1usize << shift_bits } else { 0 };
        let mask = num_outer_buckets as DefInt - 1;
        let get_bits = delayed_tabulate(n, |i| (g(inp[i]) >> shift_bits) & mask);

        let (offsets, one_bucket) = count_sort_with_skip(
            inp, out, &get_bits, num_outer_buckets, parallelism, !return_offsets);

        phase("count_sort");

        // A skipped scatter leaves both buffer roles unchanged.
        if one_bucket {
            // SAFETY: The same input remains initialized.
            return unsafe {
                integer_sort_r::<IN_PLACE, _, _>(original, out, tmp, g, shift_bits, 0, parallelism, phase)
            };
        }

        let mut inner_offsets =
            vec![0; if return_offsets { num_buckets + 1 } else { 0 }];
        if return_offsets { inner_offsets[num_buckets] = n as DefInt; }

        // Indirect chunks take bucket starts only, excluding the end sentinel.
        let mut helper_vec = [0; MAX_BUCKETS];
        let (starts, chunks) = if return_offsets {
            let count = num_buckets.div_ceil(num_inner_buckets);
            (&offsets[..count], inner_offsets[..num_buckets].par_chunks_mut(num_inner_buckets))
        } else {
            (&offsets[..num_outer_buckets], helper_vec.par_chunks_mut(1))
        };

        // Only the driver records time. Child sorts overlap until the loop joins.
        out.par_ind_chunks_mut(starts)
            .zip(chunks)
            .zip(tmp.par_ind_chunks_mut(starts))
            .zip(starts.par_iter())
            .with_gran(1)
            .for_each(|(((oc, ioc), tc), &start)| {
                if oc.is_empty() {
                    if return_offsets { ioc.fill(start); }
                    return;
                }

                // The scatter exchanged the buffers, so flip the child's destination.
                let share = parallelism * oc.len() as f32 / (n + 1) as f32;
                let buckets = if return_offsets { ioc.len() } else { 0 };
                // SAFETY: The scatter initialized all of out, including oc.
                let r = unsafe {
                    if IN_PLACE {
                        integer_sort_r::<false, _, _>(None, tc, oc, g, shift_bits, buckets, share, &mut ignore_phase)
                    } else {
                        integer_sort_r::<true, _, _>(None, tc, oc, g, shift_bits, buckets, share, &mut ignore_phase)
                    }
                };

                if return_offsets {
                    for (io, ri) in ioc.iter_mut().zip(r) {
                        *io = start + ri;
                    }
                }
            });

        phase("sort_buckets");
        return inner_offsets;
    }
}

/// Initializes all of `out`. Scratch in `tmp` may remain uninitialized.
pub fn integer_sort_<T, F>(
    inp: &[T],
    out: &mut [MaybeUninit<T>],
    tmp: &mut [MaybeUninit<T>],
    get_key: &F,
    bits: usize,
    num_buckets: usize
) -> Vec<DefInt> where
    F: Fn(T) -> DefInt + Sync + Send,
    T: Copy + Send + Sync,
{
    integer_sort_impl(inp, out, tmp, get_key, bits, num_buckets, &mut ignore_phase)
}

fn integer_sort_impl<T, F>(
    inp: &[T],
    out: &mut [MaybeUninit<T>],
    tmp: &mut [MaybeUninit<T>],
    get_key: &F,
    mut bits: usize,
    num_buckets: usize,
    phase: &mut impl FnMut(&'static str),
) -> Vec<DefInt> where
    F: Fn(T) -> DefInt + Sync + Send,
    T: Copy + Send + Sync,
{
    assert_eq!(inp.len(), out.len());
    assert_eq!(inp.len(), tmp.len());
    assert!(inp.len() <= DefInt::MAX as usize);
    if inp.is_empty() {
        phase("initialization");
        return if num_buckets == 0 { vec![] } else { vec![0; num_buckets + 1] };
    }
    if bits == 0 {
        let max_key = crate::internal::sequence_ops::reduce_by(
            inp.len(), |i| get_key(inp[i]) as usize, usize::max,
        );
        bits = log2_up(max_key + 1);
    }
    phase("initialization");
    // SAFETY: The root reads inp, so neither working buffer needs initial values.
    unsafe { integer_sort_r::<false, _, _>(Some(inp), out, tmp, get_key, bits, num_buckets, 1.0, phase) }
}

pub fn integer_sort<T, F>(
    inp: &[T],
    get_key: &F,
    bits: usize,
    out: &mut Vec<T>
) where
    F: Fn(T) -> DefInt + Sync + Send,
    T: Copy + Send + Sync,
{
    integer_sort_with_phases(inp, get_key, bits, out, ignore_phase)
}

pub fn integer_sort_with_phases<T, F>(
    inp: &[T],
    get_key: &F,
    bits: usize,
    out: &mut Vec<T>,
    mut phase: impl FnMut(&'static str),
) where
    F: Fn(T) -> DefInt + Sync + Send,
    T: Copy + Send + Sync,
{
    let n = inp.len();
    let mut tmp = Vec::<T>::with_capacity(n);
    *out = Vec::with_capacity(n);
    integer_sort_impl(
        inp,
        &mut out.spare_capacity_mut()[..n],
        &mut tmp.spare_capacity_mut()[..n],
        get_key,
        bits,
        0,
        &mut phase,
    );
    // SAFETY: The out-of-place sort initialized all n output slots.
    unsafe { out.set_len(n); }
}

#[cfg(test)]
mod radix_tests {
    use super::*;

    #[test]
    fn buffer_roles_across_recursive_passes() {
        for n in [17, 131071, 131072, 262144] {
            for bits in [8, 9, 16, 17, 24, 25, 32] {
                let keys: Vec<u32> = (0..n).map(|i: u32| {
                    ((i % 2) << 24 | (i / 2 % 256) << 16 | (i * 37 & 65535)) >> (32 - bits)
                }).collect();
                let mut expected = keys.clone();
                expected.sort_unstable();
                let mut out = Vec::new();
                integer_sort(&keys, &|k| k, bits, &mut out);
                assert_eq!(out, expected, "n={n}, bits={bits}");
            }
        }
    }
}
