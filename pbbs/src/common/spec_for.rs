use std::ops::Range;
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

use std::cmp::{min, max};
use std::sync::atomic::AtomicU32;
use rayon::prelude::*;
use parlay::utilities::write_min;
use std::sync::atomic::Ordering::SeqCst;



/// Storage shared by speculative callbacks. Reserve and commit run in
/// separate phases. Callers must establish disjointness within each phase.
pub(super) struct PhaseArray<'a, T> {
    ptr: *mut T,
    len: usize,
    _borrow: std::marker::PhantomData<&'a mut [T]>,
}

// SAFETY: The exclusive borrow lasts through the callbacks and all access
// requires a separate proof of non-conflict for the selected element.
unsafe impl<T: Send + Sync> Sync for PhaseArray<'_, T> {}

impl<'a, T: Copy> PhaseArray<'a, T> {
    pub(super) fn new(data: &'a mut [T]) -> Self {
        Self { ptr: data.as_mut_ptr(), len: data.len(), _borrow: std::marker::PhantomData }
    }

    /// SAFETY: No worker can write this element during the read.
    pub(super) unsafe fn read(&self, i: usize) -> T {
        assert!(i < self.len);
        unsafe { self.ptr.add(i).read() }
    }

    /// SAFETY: The caller has exclusive access to this element for the callback.
    pub(super) unsafe fn update<R>(&self, i: usize, f: impl FnOnce(&mut T) -> R) -> R {
        assert!(i < self.len);
        unsafe { f(&mut *self.ptr.add(i)) }
    }
}

pub struct Reservation(AtomicU32);

impl Reservation {
    const MAX_IDX: u32 = u32::MAX;

    pub fn new() -> Self {
        Self(AtomicU32::new(Self::MAX_IDX))
    }

    pub const fn max_idx() -> u32 {
        u32::MAX
    }

    pub fn get(&self) -> u32 {
        self.0.load(SeqCst)
    }

    pub fn reserve(&self, i: u32) -> bool {
        write_min(&self.0, i)
    }

    pub fn reserved(&self) -> bool {
        self.0.load(SeqCst) < Self::MAX_IDX
    }

    pub fn reset(&self) {
        self.0.store(Self::MAX_IDX, SeqCst)
    }

    pub fn check(&self, i: u32) -> bool {
        self.0.load(SeqCst) == i
    }

    pub fn check_reset(&self, i: u32) -> bool {
        if self.0.load(SeqCst) == i {
            self.0.store(Self::MAX_IDX, SeqCst); true
        } else {
            false
        }
    }
}

pub trait SpecFor<T, F> {
    fn spec_for(
        &self,
        reserve: T,
        commit: F,
        granularity: usize,
    ) -> Result<usize, String> where
        T: Fn(usize) -> bool + Send + Sync,
        F: Fn(usize) -> bool + Send + Sync;
}

impl<T, F> SpecFor<T, F> for Range<usize> {
    fn spec_for(
        &self,
        reserve: T,
        commit: F,
        granularity: usize,
    ) -> Result<usize, String> where
        T: Fn(usize) -> bool + Send + Sync,
        F: Fn(usize) -> bool + Send + Sync,
    {
        // initialization:
        let (s, e) = (self.start, self.end);
        // u32::MAX is the unreserved sentinel, so all IDs must be smaller.
        if e > u32::MAX as usize {
            return Err("speculative range exceeds 32-bit IDs".to_string());
        }
        let max_tries = 100 + 200 * granularity;
        let max_round_size = (e - s) / granularity + 1;
        let mut current_round_size = (max_round_size / 4).max(1);
        let (
            mut round,
            mut number_keep,
            mut total_processed,
            mut number_done
        ) = (0usize, 0usize, 0usize, s);

        let mut i_hold = Vec::<u32>::new();
        let mut idxs = Vec::<u32>::with_capacity(max_round_size);
        let mut keep = Vec::<bool>::with_capacity(max_round_size);

        // main loop:
        while number_done < e {
            if round > max_tries {
                return Err("too many iterations.".to_string());
            } else { round += 1; }
            let size = min(current_round_size, e - number_done);
            total_processed += size;

            // Reuse the allocation, initializing only this round's active prefix.
            idxs.clear();
            keep.clear();
            idxs.spare_capacity_mut()[..size]
                .par_iter_mut()
                .zip(keep.spare_capacity_mut()[..size].par_iter_mut())
                .enumerate()
                .for_each(|(i, (ii, ki))| {
                    let idx = if i < number_keep { i_hold[i] }
                        else { (number_done + i) as u32 };
                    ii.write(idx);
                    ki.write(reserve(idx as usize));
                });

            // SAFETY: Reserve wrote both slots at every index in 0..size.
            unsafe {
                idxs.set_len(size);
                keep.set_len(size);
            }

            // commit
            keep
                .par_iter_mut()
                .enumerate()
                .for_each(|(i, ki)| {
                    if *ki { *ki = !commit(idxs[i] as usize); }
                });

            // keep iterations that failed for next round
            parlay::primitives::pack(&idxs, &keep, &mut i_hold);
            number_keep = i_hold.len();
            number_done = number_done + size - number_keep;

            // adjust round size based on the number of failed attempts
            let retry_ratio = f64::from(number_keep as f32 / size as f32);
            if retry_ratio > 0.2 {
                current_round_size = max(
                    current_round_size / 2,
                    max(max_round_size/64 + 1, number_keep)
                );
            } else if retry_ratio < 0.1 {
                current_round_size = min(
                    current_round_size * 2,
                    max_round_size
                );
            }
        }
        Ok(total_processed)
    }
}

use crate::time_loop::diagnostics::{progress, PhaseTimer};

pub trait StatefulSpecFor<T, F, S> {
    fn stateful_spec_for(
        &self,
        reserve: T,
        commit: F,
        state: S,
        granularity: usize,
        timer: Option<PhaseTimer>,
    ) -> Result<usize, String>
    where
        T: Fn(usize, &mut S) -> bool + Send + Sync,
        F: Fn(usize, &mut S) -> bool + Send + Sync,
        S: Clone + Send + Sync;
}

impl<T, F, S> StatefulSpecFor<T, F, S> for Range<usize> {
    fn stateful_spec_for(
        &self,
        reserve: T,
        commit: F,
        _st: S,
        granularity: usize,
        mut timer: Option<PhaseTimer>,
    ) -> Result<usize, String>
    where
        T: Fn(usize, &mut S)->bool + Send + Sync,
        F: Fn(usize, &mut S)->bool + Send + Sync,
        S: Clone + Send + Sync,
    {
        // initialization:
        let (s, e) = (self.start, self.end);
        // u32::MAX is the unreserved sentinel, so all IDs must be smaller.
        if e > u32::MAX as usize {
            return Err("speculative range exceeds 32-bit IDs".to_string());
        }
        let max_tries = 100 + 200 * granularity;
        let max_round_size = (e-s) / granularity + 1;
        let mut current_round_size = (max_round_size / 4).max(1);
        let (
            mut round,
            mut number_keep,
            mut total_processed,
            mut number_done
        ) = (0usize, 0usize, 0usize, s);

        let mut i_hold = Vec::<u32>::new();
        let mut idxs = Vec::<u32>::with_capacity(max_round_size);
        let mut keep = Vec::<bool>::with_capacity(max_round_size);
        let mut state: Vec<_> = (0..max_round_size).into_par_iter()
            .map(|_| _st.clone()).collect();

        if let Some(t) = &mut timer { t.next("initialization"); }
        // main loop:
        while number_done < e {
            if round > max_tries {
                return Err("too many iterations.".to_string());
            } else { round += 1; }
            let size = min(current_round_size, e - number_done);
            total_processed += size;

            // Reuse the allocation, initializing only this round's active prefix.
            idxs.clear();
            keep.clear();
            (
                &mut idxs.spare_capacity_mut()[..size],
                &mut keep.spare_capacity_mut()[..size],
                &mut state[..size]
            )
                .into_par_iter()
                .enumerate()
                .for_each(
                    |(i, (ii, ki, si))| {
                        let idx = if i < number_keep { i_hold[i] }
                            else { (number_done + i) as u32 };
                        ii.write(idx);
                        ki.write(reserve(idx as usize, si));
                    });

            // SAFETY: Reserve wrote both slots at every index in 0..size.
            unsafe {
                idxs.set_len(size);
                keep.set_len(size);
            }

            if let Some(t) = &mut timer { t.next("reserve"); }
            // commit
            (
                &mut keep[..],
                &mut state[..size]
            )
                .into_par_iter()
                .enumerate()
                .for_each(
                    |(i, (ki, si))| {
                        if *ki { *ki = !commit(idxs[i] as usize, si); }
                    });

            if let Some(t) = &mut timer { t.next("commit"); }
            // keep iterations that failed for next round
            parlay::primitives::pack(&idxs, &keep, &mut i_hold);
            if let Some(t) = &mut timer { t.next("pack"); }
            number_keep = i_hold.len();
            if timer.is_some() {
                progress("round_size", size);
                progress("round_retries", number_keep);
            }
            number_done = number_done + size - number_keep;

            // adjust round size based on number of failed attempts
            let retry_ratio = f64::from(number_keep as f32 / size as f32);
            if retry_ratio > 0.2 {
                current_round_size = max(
                    current_round_size / 2,
                    max(max_round_size/64 + 1, number_keep)
                );
            } else if retry_ratio < 0.1 {
                current_round_size = min(
                    current_round_size * 2,
                    max_round_size
                );
            }
        }

        if timer.is_some() {
            progress("rounds", round);
            progress("processed", total_processed);
            progress("retries", total_processed - (e - s));
        }
        Ok(total_processed)
    }
}
