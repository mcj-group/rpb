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

use crate::graph::Graph;
use crate::time_loop::diagnostics::PhaseTimer;
#[cfg(feature = "progress")]
use crate::time_loop::diagnostics::progress;
#[path="../../common/spec_for.rs"] mod spec_for;
use spec_for::StatefulSpecFor;


// As in MISstep, each speculative slot holds two single-word references.
#[repr(C)]
#[derive(Clone)]
struct MISState<'a> {
    flag: u8,
    flags: &'a spec_for::PhaseArray<'a, u8>,
    graph: &'a Graph,
}

pub fn maximal_independent_set(g: &Graph) -> Vec<u8> {
    let timer = PhaseTimer::new();
    let mut flags: Vec<u8> = (0..g.n).into_par_iter().map(|_| 0).collect();
    let view = spec_for::PhaseArray::new(&mut flags);
    // Only the separate progress build counts visits. Active IDs are unique
    // within a round, so there is no shared counter in the neighbor loop.
    #[cfg(feature = "progress")]
    let mut visits = vec![0usize; g.n];
    #[cfg(feature = "progress")]
    let counts = spec_for::PhaseArray::new(&mut visits);
    let reserve = |i: usize, s: &mut MISState| {
        s.flag = 1;
        let v = s.graph.index(i);
        #[cfg(feature = "progress")]
        let mut examined = 0;
        for j in 0..v.degree {
            #[cfg(feature = "progress")]
            { examined += 1; }
            let ngh = v.neighbors[j] as usize;
            if ngh < i {
                // SAFETY: All commits joined before the read-only reserve phase.
                match unsafe { s.flags.read(ngh) } {
                    1 => { s.flag = 2; break; }
                    0 => s.flag = 0,
                    _ => {}
                }
            }
        }
        #[cfg(feature = "progress")]
        // SAFETY: The only writer for vertex i in this reserve phase is this call.
        unsafe { counts.update(i, |n| *n += examined); }
        true
    };
    let commit = |i: usize, s: &mut MISState| {
        // SAFETY: Each active vertex ID occurs once and reserve has joined.
        unsafe { s.flags.update(i, |value| *value = s.flag); }
        s.flag > 0
    };

    let state = MISState { flag: 0, flags: &view, graph: g };
    (0..g.n).stateful_spec_for(reserve, commit, state, 20, Some(timer))
        .expect("failed speculative for");
    #[cfg(feature = "progress")]
    progress("neighbor_visits", visits.iter().sum());
    flags
}
