use rayon::prelude::*;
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

use num_traits::PrimInt;
use enhanced_rayon::prelude::*;

use std::mem::MaybeUninit;
use crate::internal::sequence_ops::*;


/* -------------------- Pack -------------------- */
fn pack_serial_at<T, F>(arr_f: F, flags: impl Iterator<Item = bool>, dest: &mut [MaybeUninit<T>])
where
    T: Copy,
    F: Fn(usize) -> T,
{
    let mut k = 0;
    for (i, selected) in flags.enumerate() {
        if selected {
            dest[k].write(arr_f(i));
            k += 1;
        }
    }
    assert_eq!(k, dest.len());
}

pub fn pack_serial<T, F>(arr_f: F, flags:&[bool], dest: &mut Vec<T>)
where
    T: Copy + Clone,
    F: Fn(usize) -> T,
{
    let m = sum_bool_serial(flags);
    *dest = Vec::with_capacity(m);
    pack_serial_at(arr_f, flags.iter().copied(), &mut dest.spare_capacity_mut()[..m]);
    // SAFETY: pack_serial_at filled the entire slice.
    unsafe { dest.set_len(m); }
}

/// Pack selected values in order, evaluating the generator only for set flags.
pub fn pack_by<T, F>(arr_f: F, flags:&[bool], dest: &mut Vec<T>)
where
    T: Copy + Clone + Send + Sync,
    F: Fn(usize) -> T + Send + Sync,
{
    let n = flags.len();
    let bls = _BLOCK_SIZE;
    let block_no =  num_blocks(n, bls);
    if block_no <= 1 {
        pack_serial(arr_f, flags, dest);
        return;
    }

    let sums = flags.par_chunks(bls).map(sum_bool_serial).collect();
    pack_from_counts(arr_f, flags, |&flag| flag, sums, dest);
}

/// Read flags directly from their backing storage after all writers have joined.
/// The predicate must give the same answer during counting and packing.
pub fn pack_index_by<T, B, P>(flags: &[B], selected: P, dest: &mut Vec<T>)
where
    T: PrimInt + Send + Sync,
    B: Sync,
    P: Fn(&B) -> bool + Send + Sync,
{
    let sums = flags.par_chunks(_BLOCK_SIZE)
        .map(|block| block.iter().filter(|flag| selected(flag)).count())
        .collect();
    let index = |i| T::from(i).expect("pack_index_by: invalid conversion");
    pack_from_counts(index, flags, selected, sums, dest);
}

fn pack_from_counts<T, B, F, P>(
    arr_f: F, flags: &[B], selected: P, mut sums: Vec<usize>, dest: &mut Vec<T>,
) where
    T: Copy + Send + Sync,
    B: Sync,
    F: Fn(usize) -> T + Send + Sync,
    P: Fn(&B) -> bool + Send + Sync,
{
    let bls = _BLOCK_SIZE;
    let m = scan_inplace(&mut sums, false, |a, b| a + b);

    *dest = Vec::with_capacity(m);
    if m == 0 { return; }

    dest.spare_capacity_mut()[..m]
        .par_ind_chunks_mut(&sums)
        .zip(flags.par_chunks(bls))
        .enumerate()
        .for_each(|(i, (out_chunk, flag_chunk))| {
            let s = i * bls;
            let arr_slice_f = |i| arr_f(s + i);
            pack_serial_at(arr_slice_f, flag_chunk.iter().map(&selected), out_chunk);
        });
    // SAFETY: The scanned counts partition 0..m into fully written chunks.
    unsafe { dest.set_len(m); }
}

pub fn pack<T>(arr: &[T], flags:&[bool], dest: &mut Vec<T>)
where
    T: Copy + Send + Sync + Clone
{
    if arr.len() > 0 {
        let arr_f = |i| arr[i];
        pack_by(arr_f, flags, dest);
    } else { *dest = vec![]; }
}


pub fn pack_index<T>(flags: &[bool], dest: &mut Vec<T>)
where
    T: Copy + Send + Sync + Clone + PrimInt
{
    let arr_f = |i| T::from(i).expect("pack_index: invalid conversion");
    pack_by(arr_f, flags, dest);
}


/// Evaluate the predicate once while counting each block, then map survivors.
pub fn filter_map<A, T, P, F>(input: &[A], predicate: P, map: F) -> Vec<T>
where
    A: Sync,
    T: Copy + Send + Sync,
    P: Fn(&A) -> bool + Send + Sync,
    F: Fn(&A) -> T + Send + Sync,
{
    let n = input.len();
    let mut flags = Vec::<bool>::with_capacity(n);
    let sums = flags.spare_capacity_mut()[..n].par_chunks_mut(_BLOCK_SIZE)
        .zip(input.par_chunks(_BLOCK_SIZE))
        .map(|(flags, block)| {
            let mut count = 0;
            for (slot, item) in flags.iter_mut().zip(block) {
                let keep = predicate(item);
                slot.write(keep);
                count += keep as usize;
            }
            count
        }).collect();
    // SAFETY: The paired chunks have equal lengths and each flag was written.
    unsafe { flags.set_len(n); }
    let mut out = Vec::new();
    pack_from_counts(|i| map(&input[i]), &flags, |&flag| flag, sums, &mut out);
    out
}

// non copy version of pack:
// =========================
unsafe fn nc_pack_serial_at<T, F>(arr_f: F, flags:&[bool], dest: &mut [T])
where
    F: Fn(usize, *mut T),
{
    let mut k = 0;
    for i in 0..flags.len() {
        if flags[i] {
            arr_f(i, &mut dest[k]);
            k += 1;
        }
    }
}

pub unsafe fn nc_pack_serial<T, F>(arr_f: F, flags:&[bool], dest: &mut Vec<T>)
where
    F: Fn(usize, *mut T),
{
    let m = sum_bool_serial(flags);
    *dest = Vec::with_capacity(m);
    dest.set_len(m);
    nc_pack_serial_at(arr_f, flags, dest);
}

unsafe fn nc_pack_helper<T, F>(arr_f: F, flags:&[bool], dest: &mut Vec<T>)
where
    T: Send + Sync,
    F: Fn(usize, *mut T) + Send + Sync,
{
    let n = flags.len();
    let bls = _BLOCK_SIZE;
    let block_no =  num_blocks(n, bls);
    if block_no == 1 { nc_pack_serial(arr_f, flags, dest); return; }

    let mut sums: Vec<usize> = flags
        .par_chunks(bls)
        .map(|chunk| sum_bool_serial(chunk))
        .collect();
    let m = scan_inplace(&mut sums, false, |a, b| a + b);

    *dest = Vec::with_capacity(m);
    dest.set_len(m);

    dest
        .par_ind_chunks_mut(&sums)
        .zip(flags.par_chunks(bls))
        .enumerate()
        .for_each(|(i, (out_chunk, flag_chunk))| {
            let s = i * bls;
            let arr_slice_f = |i, d| arr_f(s + i, d);
            nc_pack_serial_at(arr_slice_f, flag_chunk, out_chunk);
        });
}

pub unsafe fn nc_pack<T>(arr: &[T], flags:&[bool], dest: &mut Vec<T>)
where
    T: Send + Sync
{
    if arr.len() == 0 { *dest = vec![]; }
    else {
        let arr_f = |i, d: *mut T| {std::ptr::copy(&arr[i] as *const T, d, 1)};
        nc_pack_helper(arr_f, flags, dest);
    }
}

/* -------------------- Flatten -------------------- */

pub fn flatten<T>(arr: &[&Vec<T>], dest: &mut Vec<T>)
where
    T: Copy + Send + Sync,
{
    let n = arr.len();
    let mut offsets: Vec<_> = (0..n).into_par_iter().map(|i| arr[i].len()).collect();
    let len = scan_inplace(&mut offsets, false, |a, b| a + b);

    *dest = Vec::with_capacity(len);
    if len == 0 { return; }
    dest.spare_capacity_mut()[..len]
        .par_ind_chunks_mut(&offsets)
        .zip(arr.par_iter())
        .for_each(|(out_chunk, a)| {
            assert_eq!(out_chunk.len(), a.len());
            (*a, out_chunk)
                .into_par_iter()
                .with_gran(1024)
                .for_each(|(ai, oi)| { oi.write(*ai); });
        });
    // SAFETY: The scanned lengths cover 0..len and every chunk was copied.
    unsafe { dest.set_len(len); }
}

pub fn flatten_by_val<T>(arr: &[Vec<T>], dest: &mut Vec<T>) where
    T: Copy + Send + Sync,
{
    let ref_arr: Vec<_> = arr.iter().map(|a| a).collect();
    flatten(&ref_arr, dest);
}
