use std::fs;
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

use std::fmt::Debug;
use std::str::FromStr;
use num_traits::Float;
use rayon::prelude::*;
use rayon::str::ParallelString;

use crate::common::io::read_file_to_vec;
use crate::common::geometry::*;


const HEADER_TRI: &str = "pbbs_triangles";

pub fn read_points2d_from_file<T>(fname: &str) -> Vec<Point2d<T>>
where
    T: Float + FromStr + Send,
    <T as std::str::FromStr>::Err: Debug
{
    read_file_to_vec(fname, "pbbs_sequencePoint2d")
}

pub fn read_points3d_from_file<T>(fname: &str) -> Vec<Point3d<T>>
where
    T: Float + FromStr + Send,
    <T as std::str::FromStr>::Err: Debug
{
    read_file_to_vec(fname, "pbbs_sequencePoint3d")
}

pub fn read_triangles_from_file<P>(fname: &str, offset: usize) -> Triangles<Point2d<P>>
where
    P: Float + FromStr + Send,
    <P as std::str::FromStr>::Err: Debug + Send
{
    let w = fs::read_to_string(fname)
        .expect("cannot read input triangles's file");
    let words: Vec<_> = w.par_split_whitespace().filter(|s| !s.is_empty()).collect();
    assert_eq!(words.first().copied(), Some(HEADER_TRI));
    let n: usize = words[1].parse().expect("invalid point count");
    let m: usize = words[2].parse().expect("invalid triangle count");
    let (points, triangles) = words[3..].split_at(n.checked_mul(2).unwrap());
    assert_eq!(triangles.len(), m.checked_mul(3).unwrap());
    let pnts = points.par_chunks(2)
        .map(|pair| Point2d::new(
            pair[0].parse().expect("invalid x coordinate"),
            pair[1].parse().expect("invalid y coordinate"),
        ))
        .collect();
    let offset = i32::try_from(offset).unwrap();
    let tris = triangles.par_chunks(3).map(|face| {
        [0, 1, 2].map(|i| {
            let id = face[i].parse::<i32>().unwrap().checked_sub(offset).unwrap();
            assert!((id as usize) < n, "invalid vertex index");
            id
        })
    }).collect();

    Triangles::new(pnts, tris)
}

pub fn write_triangles_to_file<P, F>(tris: &Triangles<P>, fname: F)
where
    P: ToString + Sync,
    F: AsRef<std::path::Path>,
{
    let (n, m) = (tris.num_points(), tris.num_triangles());
    let ps: Vec<_> = tris.p
        .par_iter()
        .map(|p| p.to_string())
        .collect();
    let ts: Vec<_> = tris.t
        .par_iter()
        .map(|t| format!("{} {} {}", t[0], t[1], t[2]) )
        .collect();
    fs::write(
        fname,
        format!(
            "{}\n{}\n{}\n{}\n{}",
            HEADER_TRI, n, m, ps.join("\n"),
            ts.join("\n")
        )
    ).expect("cannot write to output");
}
