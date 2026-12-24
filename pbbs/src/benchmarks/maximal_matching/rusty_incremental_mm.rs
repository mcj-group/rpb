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

use crate::DefInt;
use crate::{graph::EdgeArray};

#[path="../../common/spec_for.rs"] mod spec_for;

use spec_for::{SpecFor, Reservation};


pub fn maximal_matching(ea: &EdgeArray) -> Vec<DefInt> {
    let mut t = crate::time_loop::diagnostics::PhaseTimer::new();
    let n = std::cmp::max(ea.num_rows, ea.num_cols);
    let m = ea.non_zeros;
    let rs: Vec<Reservation> = (0..n)
        .into_par_iter()
        .map(|_| Reservation::new())
        .collect();

    let mut flags: Vec<_> = (0..n).into_par_iter().map(|_| false).collect();
    let matched = spec_for::PhaseArray::new(&mut flags);
    let reserve = |i: usize| -> bool {
        let (u, v) = (ea[i].u as usize, ea[i].v as usize);
        // SAFETY: The previous commit has joined. Reserve only reads flags.
        if unsafe { matched.read(u) || matched.read(v) } || u == v { return false; }
        rs[u].reserve(i as u32);
        rs[v].reserve(i as u32);
        true
    };

    let commit = |i: usize| -> bool {
        let (u, v) = (ea[i].u as usize, ea[i].v as usize);
        let i = i as u32;
        if rs[v].check(i) {
            rs[v].reset();
            if rs[u].check(i) {
                // SAFETY: Only the winner at both endpoints writes. Resetting
                // a reservation cannot grant it to another edge this round.
                unsafe {
                    matched.update(u, |flag| *flag = true);
                    matched.update(v, |flag| *flag = true);
                }
                return true;
            }
        }
        else if rs[u].check(i) { rs[u].reset(); }
        return false;
    };

    t.next("init");
    (0..m).spec_for(
        reserve,
        commit,
        10,
    ).unwrap();

    t.next("speculative_for");
    let flags: Vec<_> = rs.par_iter().map(|r| r.reserved()).collect();
    let mut matching_idx = vec![];
    parlay::primitives::pack_by(|i| rs[i].get(), &flags, &mut matching_idx);

    t.next("pack");
    crate::time_loop::diagnostics::progress("matches", matching_idx.len());
    matching_idx
}
