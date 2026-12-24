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

use std::sync::atomic::{AtomicU8, Ordering::Relaxed};
use rayon::prelude::*;

use crate::graph::Graph;
#[path="../../common/spec_for.rs"] mod spec_for;
use spec_for::StatefulSpecFor;


// As in MISstep, each speculative slot holds two single-word references.
#[repr(C)]
#[derive(Clone)]
struct MISState<'a> {
    flag: u8,
    flags: &'a Vec<AtomicU8>,
    graph: &'a Graph,
}

pub fn maximal_independent_set(g: &Graph) -> Vec<AtomicU8> {
    let flags = (0..g.n).into_par_iter().map(|_| AtomicU8::new(0)).collect();
    let reserve = |i: usize, s: &mut MISState| {
        s.flag = 1;
        let v = s.graph.index(i);
        for j in 0..v.degree {
            let ngh = v.neighbors[j] as usize;
            if ngh < i {
                match s.flags[ngh].load(Relaxed) {
                    1 => { s.flag = 2; break; }
                    0 => s.flag = 0,
                    _ => {}
                }
            }
        }
        true
    };
    let commit = |i: usize, s: &mut MISState| {
        s.flags[i].store(s.flag, Relaxed);
        s.flag > 0
    };

    let state = MISState { flag: 0, flags: &flags, graph: g };
    (0..g.n).stateful_spec_for(reserve, commit, state, 20)
        .expect("failed speculative for");
    flags
}
