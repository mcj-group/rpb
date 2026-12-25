use std::cmp::max;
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

use std::fs;

use rayon::prelude::*;

use parlay::verbose_println;
use crate::DefInt;
use super::io::read_file_to_vec;
use super::graph::*;

const ADJ_GRAPH_HEADER: &str = "AdjacencyGraph";

pub fn read_graph_from_file(fname: &str) -> Graph {
    let text = fs::read_to_string(fname).expect("cannot read adjacency graph");
    let (header, text) = text.split_once('\n').expect("missing graph header");
    assert_eq!(header.trim(), ADJ_GRAPH_HEADER);
    let (n, text) = text.split_once('\n').expect("missing vertex count");
    let (m, data) = text.split_once('\n').expect("missing edge count");
    let n: usize = n.trim().parse().expect("invalid vertex count");
    let m: usize = m.trim().parse().expect("invalid edge count");
    let end = DefInt::try_from(m).expect("graph offsets must fit in 32 bits");

    // Locate the CSR boundary without keeping a vector of all input tokens.
    let split = if n == 0 { 0 } else {
        data.match_indices('\n').nth(n - 1).map_or(data.len(), |(i, _)| i + 1)
    };
    let (offset_text, edge_text) = data.split_at(split);
    let offsets: Vec<DefInt> = offset_text.par_lines()
        .map(|line| line.trim().parse().expect("invalid graph offset"))
        .chain((0u32..1).into_par_iter().map(|_| end))
        .collect();
    let edges: Vec<DefInt> = edge_text.par_lines().map(|line| {
        let v: DefInt = line.trim().parse().expect("invalid neighbor");
        assert!((v as usize) < n, "neighbor out of bounds");
        v
    }).collect();
    assert_eq!(offsets.len(), n + 1, "wrong number of offsets");
    assert_eq!(edges.len(), m, "wrong number of edges");
    assert_eq!(offsets[0], 0);
    assert!(offsets.is_sorted(), "invalid CSR offsets");
    Graph { offsets, edges, degrees: vec![], n, m }
}

pub fn read_edge_array_from_file(fname: &str) -> EdgeArray {
    let mut ea = EdgeArray {
        es: vec![],
        num_rows: 0,
        num_cols: 0,
        non_zeros: 0,
    };

    verbose_println!("reading file...");
    ea.es = read_file_to_vec(fname, "EdgeArray");
    let n = ea.es.len();

    verbose_println!("finding_max...");
    let max = (&ea.es)
        .into_par_iter()
        .cloned()
        .reduce(
            || Edge::new(0, 0),
            |a, b| Edge::new(a.u.max(b.u), a.v.max(b.v)
        ));
    let rm = max.u.max(max.v) as usize + 1;

    ea.non_zeros = n;
    ea.num_rows = rm;
    ea.num_cols = rm;

    verbose_println!("done.");
    ea
}

pub fn read_wgh_edge_array_from_file(fname: &str) -> WghEdgeArray {
    let es: Vec<WghEdge> = read_file_to_vec(fname, "WeightedEdgeArray");

    let m = es
        .par_iter()
        .cloned()
        .reduce(
            || WghEdge::new(0, 0, 0.0),
            |a, b| WghEdge::new(max(a.u, b.u), max(a.v, b.v), 0.0)
        );

    println!("extracted graph n={} m={}", max(m.u, m.v) as usize + 1, es.len());

    WghEdgeArray::new(es, max(m.u, m.v) as usize + 1)
}
