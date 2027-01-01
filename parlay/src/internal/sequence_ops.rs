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
use enhanced_rayon::prelude::*;

pub fn copy_chunks<T: Copy + Send + Sync>(src: &[T], dst: &mut [T]) {
    assert_eq!(src.len(), dst.len());
    let chunk = (1024 * std::mem::size_of::<usize>() / std::mem::size_of::<T>().max(1)).max(1);
    dst.par_chunks_mut(chunk)
        .zip(src.par_chunks(chunk))
        .with_gran(1)
        .for_each(|(to, from)| to.copy_from_slice(from));
}

/// Generate one value per task index with explicit loop granularity.
pub fn tabulate_grained<T, F>(n: usize, grain: usize, f: F) -> Vec<T>
where
    T: Send + Sync,
    F: Fn(usize) -> T + Send + Sync,
{
    let mut out = Vec::<T>::with_capacity(n);
    out.spare_capacity_mut()[..n].par_iter_mut().enumerate()
        .with_gran(grain)
        .for_each(|(i, slot)| { slot.write(f(i)); });
    // SAFETY: All n tasks joined and each initialized its own slot.
    unsafe { out.set_len(n); }
    out
}

static _LOG_BLOCK_SIZE: usize = 10;
pub static _BLOCK_SIZE: usize = 1 << _LOG_BLOCK_SIZE;

#[inline]
pub fn num_blocks(n: usize, block_size: usize) -> usize {
    if n == 0 {
        0
    } else {
        1 + (n - 1) / block_size
    }
}

/// reduce array `arr` using a binary associative operator `op` in serial
pub fn reduce_serial<T, F>(arr: &[T], op: F) -> T where
    T: Default + Copy,
    F: Fn(T, T) -> T,
{
    let mut r = T::default();
    arr.iter().for_each(|x| r = op(r, *x));
    r
}

/// Reduce a nonempty indexed sequence, matching Parlay's block sizes.
/// Starting from the first item preserves the leftmost winner on ties.
pub fn reduce_by<T, G, F>(n: usize, get: G, op: F) -> T
where
    T: Copy + Send + Sync,
    G: Fn(usize) -> T + Sync + Send,
    F: Fn(T, T) -> T + Sync + Send,
{
    assert!(n != 0);
    let block_size = _BLOCK_SIZE.max(4 * (n as f64).sqrt().ceil() as usize);
    let blocks = num_blocks(n, block_size);
    let block = |i: usize| {
        let start = i * block_size;
        (start..n.min(start + block_size)).map(&get).reduce(&op).unwrap()
    };
    if blocks == 1 { return block(0); }
    let sums = tabulate_grained(blocks, 1, block);
    reduce_nonempty(&sums, op)
}

// Use a slice for recursive calls so the generator type stops changing.
fn reduce_nonempty<T, F>(arr: &[T], op: F) -> T
where
    T: Copy + Send + Sync,
    F: Fn(T, T) -> T + Sync + Send,
{
    reduce_by(arr.len(), |i| arr[i], op)
}

pub fn reduce<T, F>(arr: &[T], op: F) -> T
where
    T: Default + Copy + Send + Sync,
    F: Fn(T, T) -> T + Sync + Send,
{
    if arr.is_empty() { T::default() } else { reduce_nonempty(arr, op) }
}

/// scan operation on `arr` using a binary associative operator `op` in serial
pub fn scan_serial<T, F>(
    inp: &[T],
    out: &mut [T],
    offset: T,
    inclusive: bool,
    op: F
) -> T where
    T: Copy + Clone,
    F: Fn(T, T) -> T,
{
    let mut r = offset;
    if inclusive {
        inp
            .iter()
            .zip(out.iter_mut())
            .for_each(|(x, y)| {
                r = op(r, *x);
                *y = r;
            });
    } else {
        inp
            .iter()
            .zip(out.iter_mut())
            .for_each(|(x, y)| {
                let t = *x;
                *y = r;
                r = op(r, t);
            });
    }
    r
}

/// scan operation on `arr` using a binary associative operator `op` in serial
/// this version is inplace and uses the same array for input and output
pub fn scan_serial_inplace<T, F>(
    inp: &mut [T],
    offset: T,
    inclusive: bool,
    op: F
) -> T where
    T: Copy + Clone,
    F: Fn(T, T) -> T,
{
    let mut sum = offset;
    for x in inp {
        let prev = sum;
        sum = op(prev, *x);
        *x = if inclusive { sum } else { prev };
    }
    sum
}

// Compute the starting offset of each block before writing any output.
fn scan_block_offsets<T, F>(inp: &[T], op: &F) -> (Vec<T>, T)
where
    T: Default + Copy + Send + Sync,
    F: Fn(T, T) -> T + Clone + Send + Sync,
{
    let mut sums = tabulate_grained(num_blocks(inp.len(), _BLOCK_SIZE), 1, |i| {
        let start = i * _BLOCK_SIZE;
        reduce_serial(&inp[start..inp.len().min(start + _BLOCK_SIZE)], op.clone())
    });
    let total = scan_serial_inplace(&mut sums, T::default(), false, op.clone());
    (sums, total)
}

/// scan operation on `arr` using a binary associative operator `op` in parallel
pub fn scan_<T, F>(inp: &[T], out: &mut [T], inclusive: bool, op: F) -> T
where
    T: Default + Send + Sync + Clone + Copy,
    F: Fn(T, T) -> T + Clone + Send + Sync,
{
    let n = inp.len();
    let l = num_blocks(n, _BLOCK_SIZE);

    // if the array is small, do it sequentially
    if l <= 2 {
        return scan_serial(inp, out, T::default(), inclusive, op);
    }

    let (sums, blk_offset) = scan_block_offsets(inp, &op);

    // scan each block in parallel with its offset
    (inp.par_chunks(_BLOCK_SIZE), out.par_chunks_mut(_BLOCK_SIZE), sums)
        .into_par_iter()
        .with_gran(1)
        .for_each(|(in_chunk, l_out, sum)| {
            scan_serial(in_chunk, l_out, sum, inclusive, op.clone());
        });

    blk_offset
}

/// in-place scan operation on `arr`
/// using a binary associative operator `op` in parallel
pub fn scan_inplace<T, F>(inp: &mut [T], inclusive: bool, op: F) -> T
where
    T: Default + Send + Sync + Clone + Copy,
    F: Fn(T, T) -> T + Clone + Send + Sync,
{
    if num_blocks(inp.len(), _BLOCK_SIZE) <= 2 {
        return scan_serial_inplace(inp, T::default(), inclusive, op);
    }

    let (sums, total) = scan_block_offsets(inp, &op);
    inp.par_chunks_mut(_BLOCK_SIZE)
        .zip(sums.par_iter())
        .with_gran(1)
        .for_each(|(chunk, &offset)| {
            scan_serial_inplace(chunk, offset, inclusive, op.clone());
        });
    total
}

/// Counts the number of elements in `arr` that are true in serial
pub fn sum_bool_serial(arr: &[bool]) -> usize {
    let mut r = 0;
    let n = arr.len();
    let mut i = 0;
    while i < n { r += arr[i] as usize; i+=1; }

    r
}
