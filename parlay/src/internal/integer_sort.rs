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

use crate::{DefInt, maybe_uninit_vec};
use crate::utilities::log2_up;
use crate::internal::counting_sort::{count_sort, seq_count_sort_};

const RADIX: usize = 8;
const MAX_BUCKETS: usize = 1 << RADIX;


fn seq_radix_sort_<T: Copy, F: Fn(T) -> DefInt>(
    inp: &mut [T],
    out: &mut [T],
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
        let mut counts = [0; MAX_BUCKETS + 1];
        let round_bits = RADIX.min(bits);
        let num_buckets = 1 << round_bits;
        let mask = num_buckets - 1;

        if swapped {
            let keys: Vec<_> = (0..n)
                .map(|i| (g(out[i]) >> bit_offset) & mask)
                .collect();
            seq_count_sort_(out, inp, &keys, &mut counts, num_buckets as usize);
        }
        else {
            let keys: Vec<_> = (0..n)
                .map(|i| (g(inp[i]) >> bit_offset) & mask)
                .collect();
            seq_count_sort_(inp, out, &keys, &mut counts, num_buckets as usize);
        }

        bits = bits - round_bits;
        bit_offset = bit_offset + round_bits;
        swapped = !swapped;
    }

    if swapped && inplace { inp.copy_from_slice(out); }
    else if !swapped && !inplace { out.copy_from_slice(inp); }
}


pub fn seq_radix_sort<T: Copy, F: Fn(T) -> DefInt>(
    inp: &[T],
    out: &mut [T],
    tmp: &mut [T],
    g: &F,
    key_bits: usize
) {
    let odd = ((key_bits - 1) / RADIX) & 1 == 1;
    if odd {
        if tmp.as_ptr() != inp.as_ptr() { tmp.copy_from_slice(inp); }
        seq_radix_sort_(tmp, out, g, key_bits, false)
    } else {
        if out.as_ptr() != inp.as_ptr() { out.copy_from_slice(inp); }
        seq_radix_sort_(out, tmp, g, key_bits, true)
    }
}

fn integer_sort_r<const IN_PLACE: bool, T, F>(
    original: Option<&[T]>,
    out: &mut [T],
    tmp: &mut [T],
    g: &F,
    key_bits: usize,
    num_buckets: usize,
    parallelism: f32
) -> Vec<DefInt> where
    F: Fn(T) -> DefInt + Sync + Send,
    T: Copy + Send + Sync,
{
    debug_assert!(!IN_PLACE || original.is_none());
    let inp = original.unwrap_or(tmp);
    let n = inp.len();
    let cache_per_thread = 1000000usize;
    let sz = 2 * size_of::<T>() * n / cache_per_thread;
    let base_bits = if sz > 0 { log2_up(sz) } else { 0 };
    // keep between 8 and 13
    let base_bits = 8.max(13.min(base_bits));
    let return_offsets = num_buckets > 0;

    if key_bits == 0 {
        if !IN_PLACE { out.copy_from_slice(inp); }
        if !return_offsets { return vec![]; }
        let mut offsets = vec![n as DefInt; num_buckets + 1];
        offsets[0] = 0;
        return offsets;
    }
    // sequential sort for small inputs or small parallelism
    else if (n < 1 << 17 || parallelism < 0.0001) && !return_offsets {
        if let Some(src) = original {
            seq_radix_sort(src, out, tmp, g, key_bits);
        } else {
            seq_radix_sort_(tmp, out, g, key_bits, IN_PLACE);
        }
        return vec![];
    }
    // single parallel count sort for few bits
    else if key_bits <= base_bits {
        let mask = (1 << key_bits) - 1;
        let get_bits: Vec<_> = inp
            .into_par_iter()
            .map(|&i| g(i) & mask)
            .collect();
        let num_bkts = if num_buckets == 0 {1 << key_bits} else {num_buckets};

        let (offsets, one_bucket) = count_sort(inp, out, &get_bits, num_bkts, parallelism);
        if IN_PLACE && !one_bucket {
            tmp.copy_from_slice(out);
        }

        if return_offsets {return offsets;} else {return vec![]};
    }
    else { // recursive case:
        let bits = 8;
        let shift_bits = key_bits - bits;
        let num_outer_buckets = 1usize << bits;
        let num_inner_buckets =
            if return_offsets { 1usize << shift_bits } else { 0 };
        let mask = num_outer_buckets as DefInt - 1;
        let f = |i: usize| { (g(inp[i]) >> shift_bits) & mask };
        let get_bits = (0..n).into_par_iter().map(f).collect::<Vec<_>>();

        let (offsets, one_bucket) = count_sort(
            inp, out, &get_bits, num_outer_buckets, parallelism);
        drop(get_bits);

        // A skipped scatter leaves both buffer roles unchanged.
        if one_bucket {
            return integer_sort_r::<IN_PLACE, _, _>(
                original, out, tmp, g, shift_bits, 0, parallelism);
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
                let r = if IN_PLACE {
                    integer_sort_r::<false, _, _>(None, tc, oc, g, shift_bits, buckets, share)
                } else {
                    integer_sort_r::<true, _, _>(None, tc, oc, g, shift_bits, buckets, share)
                };

                if return_offsets {
                    for (io, ri) in ioc.iter_mut().zip(r) {
                        *io = start + ri;
                    }
                }
            });

        return inner_offsets;
    }
}

pub fn integer_sort_<T, F>(
    inp: &[T],
    out: &mut [T],
    tmp: &mut [T],
    get_key: &F,
    mut bits: usize,
    num_buckets: usize
) -> Vec<DefInt> where
    F: Fn(T) -> DefInt + Sync + Send,
    T: Copy + Send + Sync,
{
    if inp.is_empty() {
        return if num_buckets == 0 { vec![] } else { vec![0; num_buckets + 1] };
    }
    if bits == 0 {
        bits = log2_up(
            inp
                .par_iter()
                .map(|&k| get_key(k) as DefInt)
                .max()
                .unwrap() as usize
            + 1
            );
    }
    integer_sort_r::<false, _, _>(Some(inp), out, tmp, get_key, bits, num_buckets, 1.0)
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
    if inp.len() == 0 {
        *out = vec![];
    } else {
        let mut tmp = maybe_uninit_vec![inp[0]; inp.len()];
        *out = maybe_uninit_vec![inp[0]; inp.len()];
        integer_sort_(inp, out, &mut tmp, get_key, bits, 0);
    }
}
