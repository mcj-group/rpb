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

use crate::common::geometry::{min_angle_check, triangle_circumcenter, Point2d, Triangles};
use crate::common::topology::*;
use crate::common::topology_from_triangles::topology_from_triangles;
use crate::time_loop::diagnostics::{progress, PhaseTimer};
use parlay::hash_table::{HashHelper, HashTable, Ptr};
use parlay::primitives::{pack, pack_index};
use parlay::utilities::hash64;
use rayon::prelude::*;
use std::sync::atomic::{AtomicI32, Ordering::SeqCst};

type P = Point2d<f64>;

struct Qs {
    vertex_q: Vec<VertexPtr>,
    simplex_q: Vec<SimpleX>,
}

impl Qs {
    fn new() -> Self {
        Self {
            vertex_q: Vec::with_capacity(50),
            simplex_q: Vec::with_capacity(50),
        }
    }
}

struct HashTriangles;

impl HashHelper for HashTriangles {
    type Key = usize;
    type Entry = Triangle;
    unsafe fn key(t: TriPtr) -> usize {
        unsafe { (*t.0).id }
    }
    fn hash(id: usize) -> usize {
        hash64(id as u64) as usize
    }
}

type TriangleTable = HashTable<HashTriangles>;

// During reservation all workers traverse immutable topology. Only the
// reservation word on each existing vertex can change. Its address stays
// stable and all workers access that word atomically through the commit join.
unsafe fn find_cavity(t: SimpleX, p: P, q: &mut Qs) {
    unsafe {
        if t.in_circ(p) {
            q.simplex_q.push(t);
            let t = t.rotate();
            find_cavity(t.across(), p, q);
            q.vertex_q.push(t.first_vertex());
            find_cavity(t.rotate().across(), p, q);
        }
    }
}

unsafe fn reserve_for_insert(v: VertexPtr, mut t: SimpleX, q: &mut Qs) {
    unsafe {
        for _ in 0..3 {
            q.vertex_q.push(t.first_vertex());
            find_cavity(t.across(), (*v.0).pt, q);
            t = t.rotate();
        }
        for u in &q.vertex_q {
            let word = AtomicI32::from_ptr(&raw mut (*u.0).reserve);
            let id = (*v.0).id;
            let mut old = word.load(SeqCst);
            while old < id {
                match word.compare_exchange_weak(old, id, SeqCst, SeqCst) {
                    Ok(_) => break,
                    Err(actual) => old = actual,
                }
            }
        }
    }
}

#[inline]
unsafe fn skinny_tri(t: TriPtr) -> bool {
    let [a, b, c] = unsafe { Triangle::points(t) };
    min_angle_check(a, b, c, 30.0)
}

#[inline]
unsafe fn obtuse(t: &SimpleX) -> bool {
    let p = unsafe { Triangle::points(t.t) };
    let p0 = p[(t.orientation() + 1) % 3];
    (p[t.orientation()] - p0).dot(p[(t.orientation() + 2) % 3] - p0) < 0.0
}

#[inline]
unsafe fn circumcenter(t: &SimpleX) -> P {
    let p = unsafe { Triangle::points(t.t) };
    if t.is_triangle() {
        triangle_circumcenter(p[0], p[1], p[2])
    } else {
        let p0 = p[(t.orientation() + 2) % 3];
        p0 + (p[t.orientation()] - p0) / 2.0
    }
}

unsafe fn check_encroached(t: &mut SimpleX) {
    if t.is_boundary() {
        return;
    }
    for _ in 0..3 {
        if unsafe { t.across().is_boundary() && t.far_angle() > 45.0 } {
            t.boundary = true;
            return;
        }
        *t = t.rotate();
    }
}

// The pending vertex belongs exclusively to this iteration.
unsafe fn find_and_reserve_cavity(v: VertexPtr, t: &mut SimpleX, q: &mut Qs) -> bool {
    unsafe {
        *t = SimpleX::new((*v.0).bad_t, 0);
        assert!(!t.t.is_null());
        if (*t.t.0).bad == 0 {
            return false;
        }
        if obtuse(t) {
            *t = t.across();
        }
        while t.is_triangle() {
            let mut i = 0;
            while i < 2 {
                *t = t.rotate();
                if obtuse(t) {
                    *t = t.across();
                    break;
                }
                i += 1;
            }
            if i == 2 {
                break;
            }
        }
        check_encroached(t);
        (*v.0).pt = circumcenter(t);
        reserve_for_insert(v, *t, q);
    }
    true
}

// Only a winner at every boundary vertex edits its cavity. A reset cannot
// grant a reservation to anyone else until the next round.
unsafe fn add_cavity(v: VertexPtr, t: SimpleX, q: &mut Qs, tt: &TriangleTable) -> bool {
    let mut won = true;
    unsafe {
        for u in &q.vertex_q {
            let word = AtomicI32::from_ptr(&raw mut (*u.0).reserve);
            if word.load(SeqCst) == (*v.0).id {
                word.store(-1, SeqCst);
            } else {
                won = false;
            }
        }
        if won {
            let a = (*v.0).t;
            let b = a.at(1);
            (*a.0).initialized = true;
            if t.is_boundary() {
                t.split_boundary(v, a);
            } else {
                (*b.0).initialized = true;
                t.split(v, a, b);
            }
            for simplex in &q.simplex_q {
                simplex.flip();
            }
            q.simplex_q.push(SimpleX::new(t.t, 0));
            q.simplex_q.push(SimpleX::new(a, 0));
            if !t.is_boundary() {
                q.simplex_q.push(SimpleX::new(b, 0));
            }

            for simplex in &q.simplex_q {
                let tri = simplex.t;
                (*tri.0).bad = skinny_tri(tri) as u8;
                if (*tri.0).bad != 0 {
                    tt.insert(tri);
                }
            }
            (*v.0).bad_t = Ptr::default();
        }
    }
    q.simplex_q.clear();
    q.vertex_q.clear();
    won
}

// *************************************************************
//    MAIN REFINEMENT LOOP
// *************************************************************

// Insert a set of vertices to refine the mesh
// TT is an initially empty table used to store all the bad
// triangles that are created when inserting vertices
/// # Safety
/// Each entry must point to a distinct pending vertex that stays allocated
/// throughout refinement. Only this batch may access those pending vertices.
unsafe fn add_refining_vertices(vs: &mut [VertexPtr], tt: &TriangleTable, vq: &mut [Qs]) -> usize {
    let n = vs.len();
    let size = n.min(vq.len());

    let mut t: Vec<_> = (0..size)
        .into_par_iter()
        .map(|_| SimpleX::default())
        .collect();
    let mut flags: Vec<_> = (0..size).into_par_iter().map(|_| false).collect();

    let mut top = n;
    let mut num_failed = 0;

    // process all vertices starting just below the top
    while top > 0 {
        let cnt = size.min(top);
        let offset = top - cnt;

        (
            &mut flags[..cnt],
            &mut vs[offset..top],
            &mut t[..cnt],
            &mut vq[..cnt],
        )
            .into_par_iter()
            .for_each(|(fj, vj, tj, vqj)| {
                // SAFETY: Each active entry names a distinct pending vertex.
                // Packing preserves that invariant. Stale copies above top are ignored.
                *fj = unsafe { find_and_reserve_cavity(*vj, tj, vqj) };
            });

        (
            &mut flags[..cnt],
            &mut vs[offset..top],
            &mut t[..cnt],
            &mut vq[..cnt],
        )
            .into_par_iter()
            .for_each(|(fj, vj, tj, vqj)| {
                // SAFETY: Reserve has joined and the active entries are unchanged.
                *fj = *fj && !unsafe { add_cavity(*vj, *tj, vqj, tt) };
            });

        // Pack the failed vertices back onto Q
        let mut remain = vec![];
        pack(&vs[offset..top], &flags[..cnt], &mut remain);
        vs[offset..offset + remain.len()]
            .par_iter_mut()
            .enumerate()
            .for_each(|(j, vj)| *vj = remain[j]);
        num_failed += remain.len();
        top = top - cnt + remain.len();
    }
    return num_failed;
}

// *************************************************************
//    DRIVER
// *************************************************************

static QSIZE: usize = 20000;

fn refine_internal(tris: &Triangles<P>, dest: &mut Triangles<P>) {
    let mut t = PhaseTimer::new();
    let expand_factor = 4;
    let n = tris.num_points();
    let m = tris.num_triangles();
    let extra_vertices = n
        .checked_mul(expand_factor)
        .expect("vertex capacity overflow");
    let total_vertices = n
        .checked_add(extra_vertices)
        .expect("vertex capacity overflow");
    assert!(total_vertices <= i32::MAX as usize);
    let total_triangles = m + 2 * extra_vertices;

    let (mut triangles, mut vertices) = topology_from_triangles(tris, extra_vertices);
    t.next("from_triangles");

    // Handles come from the base of each allocation, including the two
    // consecutive spare triangles owned by every new vertex. Neither vector
    // is resized or mutably reborrowed while its handles are in use.
    let tri_base = Ptr(triangles.as_mut_ptr());
    let vtx_base = Ptr(vertices.as_mut_ptr());
    (m..total_triangles).into_par_iter().for_each(|i| unsafe {
        (*tri_base.at(i).0).id = i;
    });
    let mut vs: Vec<_> = (0..extra_vertices)
        .into_par_iter()
        .map(|i| unsafe {
            let v = vtx_base.at(n + i);
            let mut vertex = Vertex::new(Point2d::default(), n + i);
            vertex.t = tri_base.at(m + 2 * i);
            v.0.write(vertex);
            v
        })
        .collect();
    t.next("initializing");

    let mut num_points = n;
    let mut num_triangs = m;
    let mut work_q = TriangleTable::new(num_triangs, 1.5);
    // Each iteration marks its own triangle. Table operations read only IDs.
    (0..m).into_par_iter().for_each(|i| unsafe {
        let ti = tri_base.at(i);
        if skinny_tri(ti) {
            (*ti.0).bad = 1;
            work_q.insert(ti);
        }
    });

    let mut vq: Vec<_> = (0..QSIZE).into_par_iter().map(|_| Qs::new()).collect();
    t.next("start");

    // Each iteration processes all bad triangles from the workQ while
    // adding new bad triangles to a new queue
    loop {
        let bad_tt = work_q.entries();

        // packs out triangles that are no longer bad
        let flags: Vec<_> = bad_tt
            .par_iter()
            .map(|tt| unsafe { (*tt.0).bad != 0 })
            .collect();
        let mut bad_t = vec![];
        pack(&bad_tt, &flags, &mut bad_t);
        let num_bad = bad_t.len();

        progress("numBad", num_bad);
        progress("queued", bad_tt.len());
        if num_bad == 0 {
            break;
        }
        if num_points + num_bad > total_vertices {
            panic!("ran out of vertices");
        }
        let offset = num_points - n;

        // allocate 1 vertex per bad triangle and assign triangle to it
        (&mut bad_t[..num_bad], &mut vs[offset..offset + num_bad])
            .into_par_iter()
            .for_each(|(bti, vi)| {
                // The work queue contains each triangle ID at most once.
                unsafe {
                    (*bti.0).bad = 2;
                }
                // SAFETY: This fresh range has one distinct vertex per bad triangle.
                unsafe {
                    (*vi.0).bad_t = *bti;
                }
            });

        // the new empty work queue
        work_q = TriangleTable::new(num_bad, 1.5);

        // SAFETY: Each round takes a fresh range of the fixed vertex allocation.
        // Retry packing in earlier rounds only touched entries below offset.
        unsafe {
            add_refining_vertices(&mut vs[offset..offset + num_bad], &work_q, &mut vq);
        }

        // push any bad triangles that were left untouched onto the Q
        (0..num_bad).into_par_iter().for_each(|i| {
            // The insertion batch has joined. The IDs remain immutable.
            unsafe {
                if (*bad_t[i].0).bad == 2 {
                    work_q.insert(bad_t[i]);
                }
            }
        });

        num_points += num_bad;
        num_triangs += 2 * num_bad;
    }
    t.next("refinement");
    progress("allocated_triangles", num_triangs);
    progress("vertex_capacity", vertices.len());
    progress("allocated_points", num_points);

    // Extract Vertices for result
    let flag: Vec<_> = vertices[..num_points]
        .par_iter()
        .map(|vi| vi.bad_t.is_null())
        .collect();

    let mut is: Vec<usize> = vec![];
    pack_index(&flag, &mut is);
    let n0 = is.len();
    let rp: Vec<_> = (0..n0)
        .into_par_iter()
        .map(|i| {
            // SAFETY: pack_index emits each retained vertex exactly once.
            unsafe {
                let v = vtx_base.at(is[i]);
                (*v.0).id = i as i32;
                (*v.0).pt
            }
        })
        .collect();
    progress("total_points", n0);

    // Extract Triangles for result
    let mut is: Vec<usize> = vec![];
    let flags: Vec<_> = triangles[0..num_triangs]
        .par_iter()
        .map(|ti| ti.initialized)
        .collect();
    pack_index(&flags, &mut is);

    let rt: Vec<_> = (0..is.len())
        .into_par_iter()
        .map(|i| {
            let t = triangles[is[i]];
            // SAFETY: Renumbering has joined and all referenced vertices are live.
            t.vtx.map(|v| unsafe { (*v.0).id })
        })
        .collect();

    progress("total_triangles", is.len());
    t.next("finish");
    *dest = Triangles::new(rp, rt);
}

pub fn refine(tris: &Triangles<P>, dest: &mut Triangles<P>) {
    refine_internal(tris, dest);
}
