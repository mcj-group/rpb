use std::mem::swap;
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

use crate::{DefIntS, DefInt};
use crate::graph::EdgeArray;
use crate::time_loop::diagnostics::PhaseTimer;

#[path="../../common/spec_for.rs"] mod spec_for;
use spec_for::{Reservation, StatefulSpecFor};

use crate::union_find::AtomicUnionFind;


// Match the two endpoints and three single-word references in unionFindStep.
#[repr(C)]
#[derive(Clone)]
struct SFState<'a> {
    u: DefIntS,
    v: DefIntS,
    edges: &'a EdgeArray,
    reservations: &'a Vec<Reservation>,
    uf: &'a AtomicUnionFind,
}

pub fn spanning_forest(ea: &EdgeArray) -> Vec<u32> {
    let timer = PhaseTimer::new();
    let m = ea.non_zeros;
    let n = ea.num_rows;

    let uf = AtomicUnionFind::new(n);

    let rs: Vec<Reservation> = (0..n)
        .into_par_iter()
        .map(|_| Reservation::new())
        .collect();

    let reserve = |i: usize, s: &mut SFState| -> bool {
        let e = &s.edges[i];

        s.u = s.uf.find(e.u as i32);
        s.v = s.uf.find(e.v as i32);

        if s.u > s.v { swap(&mut s.u, &mut s.v); }

        if s.u != s.v {
            s.reservations[s.v as usize].reserve(i as DefInt);
            true
        } else { false }
    };

    let commit = |i: usize, s: &mut SFState| -> bool {
        if s.reservations[s.v as usize].check(i as DefInt) {
            s.uf.link(s.v, s.u);
            true
        } else { false }
    };

    (0..m).stateful_spec_for(
        reserve,
        commit,
        SFState { u: 0, v: 0, edges: ea, reservations: &rs, uf: &uf },
        100,
        Some(timer),
    ).expect("failed speculative for");

    let mut filter_timer = PhaseTimer::new();
    let forest = parlay::primitives::filter_map(&rs, Reservation::reserved, Reservation::get);
    filter_timer.next("filter_map");
    forest
}
