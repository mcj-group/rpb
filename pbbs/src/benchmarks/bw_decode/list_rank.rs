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

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize};
use num_traits::PrimInt;
use rayon::prelude::*;
use enhanced_rayon::prelude::*;

use crate::{DefChar, DefInt, ORDER};
#[cfg(feature = "sng_ind_atomic")]
use crate::DefAtomInt;
use parlay::{delayed_tabulate, Timer};
use parlay::random::Random;
use parlay::primitives::{pack_index, flatten};
use parlay::internal::counting_sort::count_sort;
use parlay::internal::sequence_ops::tabulate_grained;

// Use atomic accesses only while marking. Multiple samples of the same
// position store the same tagged value, so no read-modify-write is needed.
trait LinkIndex: PrimInt + Send + Sync {
    /// SAFETY: ptr must point to a live, atomically aligned next field.
    /// All concurrent accesses to that field must use this operation.
    unsafe fn mark(ptr: *mut Self, n: Self) -> Self;
}

macro_rules! link_index {
    ($int:ty, $atomic:ty) => {
        impl LinkIndex for $int {
            unsafe fn mark(ptr: *mut Self, n: Self) -> Self {
                const { assert!(align_of::<$int>() >= align_of::<$atomic>()); }
                let next = unsafe { <$atomic>::from_ptr(ptr) };
                let old = next.load(ORDER);
                if old < n { next.store(old + n, ORDER); }
                old
            }
        }
    };
}

link_index!(u32, AtomicU32);
link_index!(usize, AtomicUsize);

fn bw_decode_<I: LinkIndex>(s: &[DefChar]) -> Vec<DefChar> {
    let mut t = Timer::new("bw");
    // t.start();
    let n = s.len();

    #[derive(Clone, Copy)]
    struct Link<I> { next: I, c: DefChar }

    // sort character, returning original locations in sorted order
    let lnks = delayed_tabulate(n, |i| Link { next: I::from(i).unwrap(), c: s[i] });
    let mut links = Vec::<Link<I>>::with_capacity(n);
    let (_, skipped) = count_sort(&lnks, &mut links.spare_capacity_mut()[..n], s, 256, 1.0);
    assert!(!skipped);
    // SAFETY: The completed scatter initialized all n links.
    unsafe { links.set_len(n); }
    t.next("count sort");

    // break lists into blocks
    let block_size = 5000;

    // pick a set of about n/block_size locations as heads
    // head_flags are set to true for heads
    // links that point to a head are set to their original position + n
    // the overall first character is made to be a head
    let r = Random::new(0);
    let mut head_flags: Vec<bool> = (0..n).into_par_iter().map(|_| false).collect();
    let start = links[0].next.to_usize().unwrap();
    let tag = I::from(n).unwrap();
    head_flags[start] = true;
    links[0].next = links[0].next + tag;

    let base = links.as_mut_ptr() as usize;
    let flags = head_flags.as_mut_ptr() as usize;
    (0..n / block_size + 2).into_par_iter()
        .with_gran(1000)
        .for_each(|i| {
            let j = r.ith_rand(i as u64) as usize % n;
            // SAFETY: j is in bounds, the allocation stays fixed, and only
            // atomic field accesses occur until the parallel loop joins.
            let old = unsafe {
                let ptr = (base as *mut Link<I>).add(j);
                I::mark(&raw mut (*ptr).next, tag)
            };
            if old < tag {
                // SAFETY: The untagged link is a position in 0..n. Only
                // atomic accesses to the flags occur until marking joins.
                unsafe {
                    let flag = (flags as *mut bool).add(old.to_usize().unwrap());
                    AtomicBool::from_ptr(flag).store(true, ORDER);
                }
            }
        });
    t.next("set next");

    let mut heads: Vec<DefInt> = vec![];
    pack_index(&head_flags, &mut heads);
    t.next("pack index");

    // map over each head and follow the list until reaching the next head
    // as following the list, add characters to a buffer
    // at the end return the buffer trimmed to fit the substring exactly
    // also return pointer to the next head
    let blocks = tabulate_grained(heads.len(), 1, |i| {
        let cur_head = heads[i];
        let buffer_len = block_size * 30;
        let mut buffer = Vec::with_capacity(buffer_len);
        let mut pos = cur_head as usize;
        loop {
            let ln = links[pos];
            buffer.push(ln.c);
            if buffer.len() == buffer_len {
                panic!("ran out of buffer space in bw decode");
            }
            pos = ln.next.to_usize().unwrap();

            if pos >= n { break; }
        }
        let trimmed: Vec<_> = buffer.par_iter().cloned().collect();
        (trimmed, pos % n)
    });
    t.next("follow pointers");

    // location in heads for each head in s
    #[cfg(feature = "sng_ind_atomic")]
    let location_in_heads: Vec<DefAtomInt>
        = (0..n).into_par_iter().map(|_| DefAtomInt::default()).collect();
    #[cfg(not(feature = "sng_ind_atomic"))]
    let mut location_in_heads = Box::<[DefInt]>::new_uninit_slice(n);

    let mut pos = start;
    let mut ordered_blocks = Vec::with_capacity(heads.len());
    #[cfg(feature = "sng_ind_atomic")]
    {
        let m = heads.len();
        (0..m).into_par_iter().for_each(|i| {
            location_in_heads[heads[i] as usize].store(i as DefInt, ORDER);
        });
        t.next("link heads");

        // start at first block and follow next pointers
        // putting each into ordered_blocks
        for _ in 0..m {
            let j = location_in_heads[pos].load(ORDER) as usize;
            ordered_blocks.push(&blocks[j].0);
            pos = blocks[j].1;
        }
        t.next("order heads");
    }
    #[cfg(not(feature = "sng_ind_atomic"))]
    {
        let m = heads.len();
        // pack_index emits strictly increasing positions, so each chunk
        // starts at a distinct head and contains at least one slot.
        location_in_heads
            .par_ind_chunks_mut(&heads)
            .enumerate()
            .for_each(|(i, chunk)| {
                chunk[0].write(i as DefInt);
            });
        t.next("link heads");

        // start at first block and follow next pointers
        // putting each into ordered_blocks
        for _ in 0..m {
            assert!(head_flags[pos], "block points to a non-head position");
            // SAFETY: Every flagged position was packed and initialized above.
            let j = unsafe { location_in_heads[pos].assume_init() } as usize;
            ordered_blocks.push(&blocks[j].0);
            pos = blocks[j].1;
        }
        t.next("order heads");
    }

    // flatten ordered blocks into final string
    let mut res = vec![];
    flatten(&ordered_blocks, &mut res);
    t.next("flatten");

    // drop the first character, which is a null character
    res.pop().unwrap();
    res
}

pub fn bw_decode(s: &[DefChar]) -> Vec<DefChar> {
    if s.len() >= 1 << 32 {
        panic!("current implementation can't handle an input this big.");
    }
    if s.is_empty() { return Vec::new(); }
    // The tagged pointer may be as large as 2*n - 1.
    if s.len() >= 1 << 31 { bw_decode_::<usize>(s) } else { bw_decode_::<u32>(s) }
}
