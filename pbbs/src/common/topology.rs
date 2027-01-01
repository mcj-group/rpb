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

use crate::common::geometry::{angle, in_circle, Point2d};
use parlay::hash_table::Ptr;

pub type VertexPtr = Ptr<Vertex>;
pub type TriPtr = Ptr<Triangle>;

// Match the PBBS records. The owning vectors are never resized while linked.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Vertex {
    pub pt: Point2d<f64>,
    pub t: TriPtr,
    pub bad_t: TriPtr,
    pub id: i32,
    pub reserve: i32,
    _counter: usize,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct Triangle {
    pub ngh: [TriPtr; 3],
    pub vtx: [VertexPtr; 3],
    pub id: usize,
    pub initialized: bool,
    pub bad: u8,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct SimpleX {
    pub t: TriPtr,
    orientation: i32,
    pub boundary: bool,
}

impl Vertex {
    pub fn new(pt: Point2d<f64>, id: usize) -> Self {
        Self {
            pt,
            id: id.try_into().expect("vertex ID overflow"),
            reserve: -1,
            t: Ptr::default(),
            bad_t: Ptr::default(),
            _counter: 0,
        }
    }
}

// SAFETY for the mesh operations below: handles refer to initialized, linked
// records in the fixed allocations owned by refine_internal. Traversal runs
// during reserve, when links are immutable. Only a winner holding the entire
// cavity boundary may edit it, including back-links across boundary edges.
// Two edges of a neighboring triangle share a vertex, so separate winners
// cannot concurrently redirect different back-links of the same neighbor.
impl Triangle {
    pub unsafe fn points(t: TriPtr) -> [Point2d<f64>; 3] {
        unsafe { (*t.0).vtx.map(|v| (*v.0).pt) }
    }

    unsafe fn locate(t: TriPtr, neighbor: TriPtr) -> usize {
        unsafe { (*t.0).ngh }
            .iter()
            .position(|p| p.0 == neighbor.0)
            .expect("missing back-link")
    }

    unsafe fn update(t: TriPtr, old: TriPtr, new: TriPtr) {
        if !t.is_null() {
            unsafe {
                let i = Self::locate(t, old);
                (*t.0).ngh[i] = new;
            }
        }
    }
}

impl SimpleX {
    pub fn new(t: TriPtr, o: usize) -> Self {
        Self {
            t,
            orientation: o as i32,
            boundary: false,
        }
    }

    pub fn orientation(&self) -> usize {
        self.orientation as usize
    }

    pub fn is_triangle(&self) -> bool {
        !self.boundary
    }
    pub fn is_boundary(&self) -> bool {
        self.boundary
    }

    pub fn rotate(&self) -> Self {
        Self::new(self.t, (self.orientation() + 1) % 3)
    }

    pub unsafe fn across(&self) -> Self {
        unsafe {
            let to = (*self.t.0).ngh[self.orientation()];
            if to.is_null() {
                Self {
                    boundary: true,
                    ..*self
                }
            } else {
                Self::new(to, Triangle::locate(to, self.t))
            }
        }
    }

    pub unsafe fn first_vertex(&self) -> VertexPtr {
        unsafe { (*self.t.0).vtx[self.orientation()] }
    }

    pub unsafe fn in_circ(&self, p: Point2d<f64>) -> bool {
        if self.boundary {
            return false;
        }
        let [a, b, c] = unsafe { Triangle::points(self.t) };
        in_circle(a, b, c, p)
    }

    pub unsafe fn far_angle(&self) -> f64 {
        let p = unsafe { Triangle::points(self.t) };
        angle(
            p[(self.orientation() + 1) % 3],
            p[self.orientation()],
            p[(self.orientation() + 2) % 3],
        )
    }

    pub unsafe fn flip(&self) {
        unsafe {
            let s = self.across();
            let (t, st) = (self.t, s.t);
            let (o1, os1) = ((self.orientation() + 1) % 3, (s.orientation() + 1) % 3);
            let (t1, t2) = ((*t.0).ngh[o1], (*st.0).ngh[os1]);
            let (v1, v2) = ((*t.0).vtx[o1], (*st.0).vtx[os1]);
            (*self.first_vertex().0).t = st;
            (*t.0).vtx[self.orientation()] = v2;
            (*t.0).ngh[self.orientation()] = t2;
            Triangle::update(t2, st, t);
            (*t.0).ngh[o1] = st;
            (*s.first_vertex().0).t = t;
            (*st.0).vtx[s.orientation()] = v1;
            (*st.0).ngh[s.orientation()] = t1;
            Triangle::update(t1, t, st);
            (*st.0).ngh[os1] = t;
        }
    }

    pub unsafe fn split(&self, v: VertexPtr, a: TriPtr, b: TriPtr) {
        unsafe {
            let t = self.t;
            let [_, t2, t3] = (*t.0).ngh;
            let [v1, v2, v3] = (*t.0).vtx;
            (*v.0).t = t;
            (*t.0).ngh[1] = a;
            (*t.0).ngh[2] = b;
            (*t.0).vtx[1] = v;
            (*a.0).ngh = [t2, b, t];
            (*a.0).vtx = [v2, v, v1];
            (*b.0).ngh = [t3, t, a];
            (*b.0).vtx = [v3, v, v2];
            Triangle::update(t2, t, a);
            Triangle::update(t3, t, b);
            (*v2.0).t = a;
        }
    }

    pub unsafe fn split_boundary(&self, v: VertexPtr, a: TriPtr) {
        unsafe {
            let t = self.t;
            let (o1, o2) = ((self.orientation() + 1) % 3, (self.orientation() + 2) % 3);
            assert!(
                (*t.0).ngh[self.orientation()].is_null(),
                "expected boundary edge"
            );
            let t2 = (*t.0).ngh[o2];
            let (v1, v2) = ((*t.0).vtx[o1], (*t.0).vtx[o2]);
            (*v.0).t = t;
            (*t.0).ngh[o2] = a;
            (*t.0).vtx[o2] = v;
            (*a.0).ngh = [t2, Ptr::default(), t];
            (*a.0).vtx = [v2, v, v1];
            Triangle::update(t2, t, a);
            (*v2.0).t = t;
        }
    }
}
