use rayon::prelude::*;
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


use parlay::Timer;
use parlay::primitives::pack_index;
use crate::{DefChar, DefInt, DefAtomInt, ORDER};
use crate::range_min::AtomU32RangeMin;

/// # Safety
/// sa must be the lexicographically sorted permutation of all positions in s.
pub unsafe fn lcp(s: &[DefChar], sa: &[DefInt]) -> Vec<DefInt> {
    let mut t = Timer::new("lcp"); //t.start();
    let mut len = 111;
    let n = sa.len();
    if n < 2 { return Vec::new(); }
    t.next("init");

    // compare first len characters of adjacent strings from SA.
    let mut values: Vec<_> = (0..n-1).into_par_iter().map(|i| {
        let left = sa[i] as usize;
        let right = sa[i + 1] as usize;
        let mut j = 0;
        let max_j = len.min(n - left);
        while j < max_j &&
            {
                #[cfg(feature = "mem_safe")]
                {
                    s[left + j] == s[right + j]
                }
                #[cfg(not(feature = "mem_safe"))]
                unsafe {
                    s.as_ptr().add(left + j).read() == s.as_ptr().add(right + j).read()
                }
            }
        { j+=1; }
        (if j < len { j } else { n }) as DefInt
    }).collect();

    t.next("head");

    // keep indices for which we do not yet know their LCP (i.e. LCP >= len)
    let mut remain = Vec::<usize>::new();
    pack_index(
        &values.par_iter().map(|&li| li as usize == n).collect::<Vec<bool>>(),
        &mut remain
    );
    t.next("pack");

    if remain.len() == 0 { return values; }

    // Every suffix position occurs once. No inverse entry is read until
    // the entire scatter has joined, and no entry changes after that.
    let mut isa = Vec::<DefInt>::with_capacity(n);
    let dst = isa.as_mut_ptr() as usize;
    sa.par_iter().enumerate().for_each(|(i, &pos)| {
        // SAFETY: The caller provides a permutation of 0..n.
        unsafe { (dst as *mut DefInt).add(pos as usize).write(i as DefInt); }
    });
    // SAFETY: The scatter wrote every slot exactly once.
    unsafe { isa.set_len(n); }
    t.next("inverse");

    // SAFETY: The integer and atomic representations have identical sizes
    // and alignment on supported targets. Only this view accesses the values
    // during doubling. Every query and update joins before returning values.
    const { assert!(align_of::<DefInt>() == align_of::<DefAtomInt>()); }
    let l = unsafe {
        std::slice::from_raw_parts(values.as_mut_ptr().cast::<DefAtomInt>(), values.len())
    };

    // repeatedly double len determining LCP by joining next len chars
    // invariant: before i^th round L contains correct LCPs less than len
    //            and n for the rest of them
    //            remain holds indices of the rest of them (i.e., LCP[i] >= len)
    //      after round, len = 2*len and invariant holds for the new len
    loop {
        // Queries may read other workers' updates. Both the old sentinel
        // and a newly resolved value are >= len, so either is valid here.
        let rq = AtomU32RangeMin::new(l, |a, b| a < b, 111);
        t.next("make range");

        remain = parlay::primitives::filter(&remain, |&i| {
            let left = sa[i] as usize;
            if left + len >= n {
                l[i].store(len as DefInt, ORDER);
                return false;
            }
            let i1 = isa[len + left];
            let i2 = isa[len + sa[i+1] as usize];
            let li = l[rq.query(i1, i2-1) as usize].load(ORDER);
            if (li as usize) < len {
                l[i].store(len as DefInt + li, ORDER);
                return false;
            }
            else { return true; }
        });
        t.next("filter");

        len *= 2;
        if remain.len() <= 0 { break; }
    }
    return values;
}
