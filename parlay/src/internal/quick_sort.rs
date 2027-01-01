use std::mem::size_of;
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


const SERIAL_QS_TR: usize = 1 << 8;


fn base_case<T>(inp: &[T]) -> bool {
    let n = inp.len();
    let large = size_of::<*const T>() > 8;
    if large { n < 16 } else { n < 24 }
}

// An explicit Copy temporary avoids stack traffic for u128 suffix keys.
#[inline(always)]
#[allow(clippy::manual_swap)]
fn copy_swap<T: Copy>(a: &mut [T], i: usize, j: usize) {
    let tmp = a[i];
    a[i] = a[j];
    a[j] = tmp;
}

/// Simple serial insertion sort
pub(crate) fn insertion_sort<T, F>(inp: &mut [T], less: F)
where
    T: Copy,
    F: Fn(T, T) -> bool,
{
    for i in 1..inp.len() {
        let mut j = i;
        while j > 0 && less(inp[j], inp[j-1]) {
            copy_swap(inp, j, j - 1);
            j-=1;
        }
    }
}

/// Sorts five sampled elements and puts them at the front.
fn sort5<T, F>(inp: &mut [T], less: F)
where
    T: Copy,
    F: Fn(T, T) -> bool,
{
    let size = 5;
    for i in 0..size {
        let j = i + crate::utilities::hash64(i as u64) as usize % (inp.len() - i);
        copy_swap(inp, i, j);
    }
    insertion_sort(&mut inp[..size], less);
}

/// Dual-pivot partition. Picks two pivots from the input A
/// and then divides it into three parts:
///   [x < p1), [p1 <= x <= p2], (p2 < x]
fn split3<T, F>(inp: &mut [T], less: F) -> (usize, usize, bool)
where
    T: Copy,
    F: Fn(T, T) -> bool + Copy,
{
    let n = inp.len();
    sort5(inp, less);
    let _inp_ptr = inp.as_ptr() as usize;

    // Use A[1] and A[3] as the pivots. Move them to
    // the front so that A[0] and A[1] are the pivots
    copy_swap(inp, 0, 1);
    copy_swap(inp, 1, 3);
    let (p1, p2) = (inp[0], inp[1]);
    let pivots_equal = !less(p1, p2);

    // set up initial invariants
    let mut li = 2;
    let mut ri = n - 1;
    while less(inp[li], p1) { li+=1 };
    while less(p2, inp[ri]) { ri-=1 };
    let mut mi = li;

    // invariants:
    //  below li is less than p1,
    //  above ri is greater than p2
    //  between li and mi are between p1 and p2 inclusive
    //  between mi and ri are unprocessed
    while mi <= ri {
        if less(inp[mi], p1) {
            copy_swap(inp, mi, li);
            li+=1;
        } else if less(p2, inp[mi]) {
            copy_swap(inp, mi, ri);
            if less(inp[mi], p1) {
                copy_swap(inp, li, mi);
                li+=1;
            }
            ri-=1;
            while less(p2, inp[ri]) { ri-=1; }
        }
        mi+=1;
    }

    // Swap the pivots into position
    li-=2;
    copy_swap(inp, 1, li + 1);
    copy_swap(inp, 0, li);
    copy_swap(inp, li + 1, ri);
    (li, mi, pivots_equal)
}

/// Serial quick sort
pub fn quick_sort_serial<T, F>(inp: &mut [T], less: F)
where
    T: Copy,
    F: Fn(T, T) -> bool + Copy,
{
    let mut n = inp.len();
    while !base_case(&inp[..n]) {
        let (l, m, mid_eq) = split3(&mut inp[..n], less);
        if !mid_eq {
            quick_sort_serial(&mut inp[l+1..m], less)
        };
        quick_sort_serial(&mut inp[m..n], less);
        n = l;
    }

    insertion_sort(&mut inp[..n], less);
}

/// Parallel quick sort
pub fn quick_sort<T, F>(inp: &mut [T], less: F)
where
    T: Copy + Send + Sync,
    F: Fn(T, T) -> bool + Copy + Send + Sync,
{
    // serial sort for small inputs
    if inp.len() < SERIAL_QS_TR {
        quick_sort_serial(inp, less);
    } else {  // parallel sort for large enough inputs
        let (l, m, mid_eq) = split3(inp, less);

        let (l_inp, t1) = inp.split_at_mut(l);
        let (t2, r_inp) = t1.split_at_mut(m-l);
        let m_inp = &mut t2[1..];

        let left = || quick_sort(l_inp, less);
        let mid = || quick_sort(m_inp, less);
        let right = || quick_sort(r_inp, less);

        if mid_eq {
            rayon::join(left, right);
        } else {
            let left_mid = || rayon::join(left, mid);
            rayon::join(left_mid, right);
        }
    }
}
