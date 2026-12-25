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

use parlay::primitives::pack_index;
use parlay::internal::sample_sort_inplace;
use crate::{DefInt, DefIntS};
use crate::graph::WghEdgeArray;
use crate::union_find::AtomicUnionFind;

#[path="../../common/spec_for.rs"] mod spec_for;
use spec_for::{SpecFor, Reservation};


pub fn minimum_spanning_forest(wea: &mut WghEdgeArray, dest: &mut Vec<DefInt>) {
    let mut t = crate::time_loop::diagnostics::PhaseTimer::new();

    let m = wea.m;
    let n = wea.n;
    let mut idxs: Vec<_> = (0..m)
        .into_par_iter()
        .map(|i| i as DefInt)
        .collect();
    t.next("create_indices");

    let cmp = |i: DefInt, j: DefInt| {
        let (i, j) = (i as usize, j as usize);
        if wea[i].w == wea[j].w { i < j }
        else { wea[i].w < wea[j].w }
    };
    sample_sort_inplace(&mut idxs, cmp, false);
    t.next("sort");

    let uf = AtomicUnionFind::new(n);
    let mut msf_flags: Vec<_> = (0..m).into_par_iter().map(|_| false).collect();
    let selected = spec_for::PhaseArray::new(&mut msf_flags);
    let rs: Vec<_> = (0..n).into_par_iter().map(|_| Reservation::new()).collect();
    let edges = spec_for::PhaseArray::new(&mut wea.es);
    t.next("init");

    let reserve = |i: usize| {
        // SAFETY: Retry IDs are a subset of the previous active range.
        // Fresh IDs start after that range, so each edge has one owner.
        // idxs is a permutation. Priority remains the sorted position i.
        let (u, v) = unsafe {
            edges.update(idxs[i] as usize, |e| {
                e.u = uf.find(e.u as DefIntS) as DefInt;
                e.v = uf.find(e.v as DefIntS) as DefInt;
                (e.u, e.v)
            })
        };
        if u == v { return false; }
        rs[v as usize].reserve(i as DefInt);
        rs[u as usize].reserve(i as DefInt);
        true
    };

    let commit = |i: usize| {
        // SAFETY: All endpoint writes finished before this read-only phase.
        let id = idxs[i] as usize;
        let e = unsafe { edges.read(id) };
        let (u, v) = (e.u, e.v);
        if rs[v as usize].check(i as DefInt) {
            rs[u as usize].check_reset(i as DefInt);
            uf.link(v as DefIntS, u as DefIntS);
        } else if rs[u as usize].check(i as DefInt) {
            uf.link(u as DefIntS, v as DefIntS);
        } else {
            return false;
        }
        // SAFETY: Each active edge has a distinct original ID. Packing
        // reads the flags only after the final commit has joined.
        unsafe { selected.update(id, |flag| *flag = true); }
        true
    };

    (0..m).spec_for(reserve, commit, 20).expect("failed speculative for");
    t.next("speculative_for");
    pack_index(&msf_flags, dest);
    t.next("pack");
}
