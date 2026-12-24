#[cfg(feature = "AW_safe")]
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

use std::sync::atomic::AtomicBool;
use rayon::prelude::*;
#[cfg(not(feature = "sng_ind_atomic"))]
use enhanced_rayon::prelude::*;

use crate::{DefChar, DefInt};
#[cfg(any(feature = "sng_ind_atomic", feature = "AW_safe"))]
use crate::{DefAtomInt, ORDER};
use parlay::Timer;
use parlay::random::Random;
use parlay::primitives::{pack_index, flatten};
use parlay::internal::counting_sort::count_sort;

fn bw_decode_(s: &[DefChar]) -> Vec<DefChar> {
    let mut t = Timer::new("bw");
    // t.start();
    let n = s.len();

    #[derive(Clone, Copy)]
    struct Link {next: DefInt, c: DefChar}

    // sort character, returning original locations in sorted order
    let lnks: Vec<Link> = (0..n)
        .into_par_iter()
        .map(|i| Link {next: i as DefInt, c: s[i]})
        .collect();
    t.next("making lnks");

    let mut links = Vec::<Link>::with_capacity(n);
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
    #[allow(unused_mut)]
    let mut head_flags: Vec<_>;
    let start = links[0].next as usize;
    links[0].next += n as DefInt;
    #[cfg(feature = "AW_safe")]
    {
        // make arrays atomics
        let atom_head_flags: Vec<_> = (0..n)
            .into_par_iter()
            .map(|_| AtomicBool::new(false))
            .collect();
        atom_head_flags[start].store(true, ORDER);
        let atom_link_n: Vec<_> = (&links)
            .into_par_iter()
            .map(|l| DefAtomInt::new(l.next))
            .collect();

        (0..(n/block_size+2))
            .into_par_iter()
            .for_each(|i| {
                let j = r.ith_rand(i as u64) as usize % n;
                let lnk = atom_link_n[j].load(ORDER);
                if (lnk as usize) < n {
                    atom_head_flags[lnk as usize].store(true, ORDER);
                    atom_link_n[j].store(lnk + n as DefInt, ORDER);
                }
            });

        // retrive arrays
        (&atom_link_n, &mut links)
            .into_par_iter()
            .for_each(|(n, l)| l.next = n.load(ORDER));
        head_flags = atom_head_flags
            .into_par_iter()
            .map(|ahf| ahf.into_inner())
            .collect();
    }
    #[cfg(not(feature = "AW_safe"))]
    {
        head_flags = (0..n).into_par_iter().map(|_| false).collect();
        head_flags[start] = true;
        (0..(n/block_size+2)).into_par_iter().for_each(|i| {
            let j = r.ith_rand(i as u64) as usize % n;
            let lnk = links[j].next;
            unsafe { if (lnk as usize) < n {
                (head_flags.as_ptr() as *mut bool).add(lnk as usize).write(true);
                (links.as_ptr() as *mut Link).add(j).as_mut().unwrap().next
                    = lnk + n as DefInt;
            }}
        });
    }
    t.next("set next");

    // indices of heads;
    let mut heads: Vec<DefInt> = vec![];
    pack_index(&head_flags, &mut heads);
    t.next("pack index");

    // map over each head and follow the list until reaching the next head
    // as following the list, add characters to a buffer
    // at the end return the buffer trimmed to fit the substring exactly
    // also return pointer to the next head
    let blocks: Vec<_> = heads.par_iter().map(|&cur_head| {
        let buffer_len = block_size * 30;
        let mut buffer = Vec::with_capacity(buffer_len);
        let mut pos = cur_head as usize;
        loop {
            let ln = links[pos];
            buffer.push(ln.c);
            if buffer.len() == buffer_len {
                panic!("ran out of buffer space in bw decode");
            }
            pos = ln.next as usize;

            if pos >= n { break; }
        }
        let trimmed = buffer.as_slice().to_vec();
        (trimmed, pos % n)
    }).collect();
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
    bw_decode_(s)
}
