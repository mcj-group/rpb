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

use crate::common::{
    geometry::{Point2d, Triangles},
    topology::{TriPtr, Triangle, Vertex},
};
use parlay::hash_table::{HashHelper, HashTable, Ptr};
use parlay::utilities::hash64;
use rayon::prelude::*;

type Edge = ((i32, i32), TriPtr);

struct HashEdges;

impl HashHelper for HashEdges {
    type Key = (i32, i32);
    type Entry = Edge;

    unsafe fn key(v: Ptr<Edge>) -> Self::Key {
        unsafe { (*v.0).0 }
    }

    fn hash((u, v): Self::Key) -> usize {
        hash64(u as u64).wrapping_add(hash64(v as u64).wrapping_mul(3)) as usize
    }
}

pub fn topology_from_triangles(
    tris: &Triangles<Point2d<f64>>,
    extra_points: usize,
) -> (Vec<Triangle>, Vec<Vertex>) {
    let (n, m) = (tris.num_points(), tris.num_triangles());
    let mut vs: Vec<_> = (0..n + extra_points)
        .into_par_iter()
        .map(|i| {
            if i < n {
                Vertex::new(tris.p[i], i)
            } else {
                Vertex::new(Point2d::default(), i)
            }
        })
        .collect();
    let mut triangs: Vec<_> = (0..m + 2 * extra_points)
        .into_par_iter()
        .map(|_| Triangle::default())
        .collect();
    let mut es: Vec<Edge> = (0..m * 3)
        .into_par_iter()
        .map(|_| Edge::default())
        .collect();
    let et = HashTable::<HashEdges>::new(m * 6, 1.5);
    let vertices = Ptr(vs.as_mut_ptr());
    let triangles = Ptr(triangs.as_mut_ptr());
    let edges = Ptr(es.as_mut_ptr());
    // SAFETY: Each worker owns one triangle and its three edge entries.
    // Edge keys are immutable after publication, and the table drops before es.
    (0..m).into_par_iter().for_each(|i| unsafe {
        let t = triangles.at(i);
        for j in 0..3 {
            let u = tris.t[i][j];
            let v = tris.t[i][(j + 1) % 3];
            assert!((u as usize) < n && (v as usize) < n);
            let edge = edges.at(3 * i + j);
            edge.0.write(((u, v), t));
            et.insert(edge);
            (*t.0).vtx[(j + 2) % 3] = vertices.at(u as usize);
        }
    });

    // SAFETY: The edge table is complete. Neighbor pointers are copied
    // without dereferencing another worker's triangle.
    (0..m).into_par_iter().for_each(|i| unsafe {
        let t = triangles.at(i);
        (*t.0).id = i;
        (*t.0).initialized = true;
        for j in 0..3 {
            let key = (tris.t[i][(j + 1) % 3], tris.t[i][j]);
            (*t.0).ngh[j] = et.find(key).map(|edge| (*edge.0).1).unwrap_or_default();
        }
    });
    (triangs, vs)
}
