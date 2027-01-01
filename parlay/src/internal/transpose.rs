use rayon::prelude::*;
use enhanced_rayon::prelude::*;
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


use std::marker::PhantomData;
use std::mem::MaybeUninit;
use num_traits::PrimInt;
use crate::utilities::log2_up;
use crate::internal::sequence_ops::scan_inplace;

const TRANS_THRESHHOLD: usize = 500;
const NON_CACHE_OBLIVIOUS_THRESHOLD: usize = 1 << 22;


#[inline(always)]
fn split(n: usize) -> usize { n / 2 }

// A transpose splits rectangles that need not be contiguous in memory.
// Keep the destination exclusively borrowed until all parallel writes finish.
struct Destination<'a, T> {
    ptr: *mut T,
    len: usize,
    _borrow: PhantomData<&'a mut [T]>,
}

// SAFETY: The only shared operation is an unsafe write whose caller must
// guarantee exclusive access to the specific slot. No references escape.
unsafe impl<T: Send> Sync for Destination<'_, T> {}

impl<'a, T: Copy> Destination<'a, T> {
    fn new(out: &'a mut [T]) -> Self {
        Self { ptr: out.as_mut_ptr(), len: out.len(), _borrow: PhantomData }
    }

    // SAFETY: The caller must own this in-bounds slot for the write.
    unsafe fn write(&self, index: usize, value: T) {
        debug_assert!(index < self.len);
        unsafe { self.ptr.add(index).write(value); }
    }
}

struct Transpose<'a, T> {
    a: &'a [T],
    b: Destination<'a, MaybeUninit<T>>,
}

impl<'a, T: Copy + Send + Sync> Transpose<'a, T>
{
    fn new(a: &'a [T], b: &'a mut [MaybeUninit<T>]) -> Self {
        Self { a, b: Destination::new(b) }
    }

    fn trans_r(
        &self,
        r_start: usize,
        r_count: usize,
        r_length: usize,
        c_start: usize,
        c_count: usize,
        c_length: usize
    ) {
        if c_count * r_count < TRANS_THRESHHOLD {
            for i in r_start..r_start+r_count {
                for j in c_start..c_start+c_count {
                    let value = self.a[i*r_length + j];
                    // SAFETY: The splits partition the input rectangle. Transposing
                    // (i, j) to (j, i) maps each cell to a distinct output slot.
                    unsafe { self.b.write(j*c_length + i, MaybeUninit::new(value)); }
                }
            }
        } else if c_count > r_count {
            let l1 = split(c_count);
            let l2 = c_count - l1;
            rayon::join(
                || self.trans_r(r_start, r_count, r_length, c_start, l1, c_length),
                || self.trans_r(r_start, r_count, r_length, c_start + l1, l2, c_length)
            );
        } else {
            let l1 = split(r_count);
            let l2 = r_count - l1;
            rayon::join(
                || self.trans_r(r_start, l1, r_length, c_start, c_count, c_length),
                || self.trans_r(r_start + l1, l2, r_length, c_start, c_count, c_length)
            );
        }
    }

    fn trans(&mut self, r_count: usize, c_count: usize) {
        let len = r_count.checked_mul(c_count).unwrap();
        assert_eq!(self.a.len(), len);
        assert_eq!(self.b.len, len);
        self.trans_r(0, r_count, c_count, 0, c_count, r_count);
    }
}

struct BlockTrans<'a, T, C> {
    a: &'a [T],
    b: Destination<'a, MaybeUninit<T>>,
    oa: &'a [C],
    ob: &'a [C],
}

impl<'a, T: Copy + Send + Sync, C: PrimInt + Sync> BlockTrans<'a, T, C>
{
    fn new(a: &'a [T], b: &'a mut [MaybeUninit<T>], oa: &'a [C], ob: &'a [C]) -> Self {
        Self { a, b: Destination::new(b), oa, ob }
    }

    fn trans_r(
        &self,
        r_start : usize,
        r_count : usize,
        r_length: usize,
        c_start : usize,
        c_count : usize,
        c_length: usize
    ) {
        if c_count * r_count < TRANS_THRESHHOLD * 16 {
            (r_start..r_start+r_count).into_par_iter().for_each(|i| {
                for j in c_start..c_start+c_count {
                    let index = i*r_length + j;
                    let sa = self.oa[index].to_usize().unwrap();
                    let sb = self.ob[j*c_length + i].to_usize().unwrap();
                    let len = self.oa[index + 1].to_usize().unwrap() - sa;
                    for k in 0..len {
                        // SAFETY: Each cell owns a disjoint destination range
                        // of this length from the scan of transposed counts.
                        unsafe { self.b.write(sb + k, MaybeUninit::new(self.a[sa + k])); }
                    }
                }
            });
        } else if c_count > r_count {
            let l1 = split(c_count);
            let l2 = c_count - l1;
            rayon::join(
                || self.trans_r(r_start, r_count, r_length, c_start, l1, c_length),
                || self.trans_r(r_start, r_count, r_length, c_start + l1, l2, c_length)
            );
        } else {
            let l1 = split(r_count);
            let l2 = r_count - l1;
            rayon::join(
                || self.trans_r(r_start, l1, r_length, c_start, c_count, c_length),
                || self.trans_r(r_start + l1, l2, r_length, c_start, c_count, c_length)
            );
        }
    }

    fn trans(&mut self, r_count: usize, c_count: usize) {
        self.trans_r(0, r_count, c_count, 0, c_count, r_count);
    }
}

/// Initialize all of `to` in bucket order.
///
/// # Safety
/// The counts must partition each input block into consecutive buckets.
/// C must be u32 or usize and represent all offsets up to n.
pub(super) unsafe fn transpose_buckets<T, C>(
    from: &[T],
    to: &mut [MaybeUninit<T>],
    counts: &mut [C],
    offsets: &mut Vec<usize>,
    n: usize,
    block_size: usize,
    num_blocks: usize,
    num_buckets: usize
) where
    T: Copy + Send + Sync,
    C: PrimInt + Default + Send + Sync,
{
    let m = num_buckets.checked_mul(num_blocks).unwrap();
    assert_eq!(from.len(), n);
    assert_eq!(to.len(), n);
    assert_eq!(counts.len(), m + 1);
    let end = C::from(n).unwrap();
    let mut dest_offsets: Vec<C>;

    // for smaller input do non-cache oblivious version
    if n < NON_CACHE_OBLIVIOUS_THRESHOLD
        || num_buckets <= 512
        || num_blocks <= 512
    {
        assert!(num_blocks.is_power_of_two());
        let block_bits = log2_up(num_blocks);
        let block_mask = num_blocks - 1;

        // determine the destination offsets
        dest_offsets = (0..m)
            .into_par_iter()
            .map(|i|
                counts[(i >> block_bits) + num_buckets * (i & block_mask)]
            ).collect();

        let sum = scan_inplace(&mut dest_offsets, false, |a, b| a + b);
        assert!(sum == end);

        // send each key to correct location within its bucket
        let dest = Destination::new(to);
        (0..num_blocks).into_par_iter()
            .with_gran(1)
            .for_each(|i| {
                let mut s_offset = i * block_size;
                for j in 0..num_buckets {
                    let mut d_offset = dest_offsets[i + num_blocks * j].to_usize().unwrap();
                    let len = counts[i * num_buckets + j].to_usize().unwrap();
                    for _ in 0..len {
                        // SAFETY: The exclusive scan assigns each cell its own range.
                        unsafe { dest.write(d_offset, MaybeUninit::new(from[s_offset])); }
                        d_offset+=1; s_offset+=1;
                    }
                }
            });
    } else {    // for larger input do cache efficient transpose
        dest_offsets = Vec::with_capacity(m);
        Transpose::new(&counts[..m], &mut dest_offsets.spare_capacity_mut()[..m])
            .trans(num_blocks, num_buckets);
        // SAFETY: The joined transpose wrote all m cells, including zero counts.
        unsafe { dest_offsets.set_len(m); }

        let total = scan_inplace(&mut dest_offsets, false, |a, b| a + b);
        let total2 = scan_inplace(counts, false, |a, b| a + b);
        assert!(total == end && total2 == end);

        counts[m] = end;

        BlockTrans::new(from, to, counts, &dest_offsets)
            .trans(num_blocks, num_buckets);
    }
    // return the bucket offsets, padded with n at the end
    *offsets = (0..num_buckets+1)
        .into_par_iter()
        .map(|i|
            if i == num_buckets { n } else { dest_offsets[i*num_blocks].to_usize().unwrap() }
        ).collect();
}
