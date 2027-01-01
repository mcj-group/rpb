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
use std::cmp::Ordering;
use std::sync::atomic::{AtomicPtr, Ordering::SeqCst};

/// A copyable address, not a borrow. Only unsafe code can access its target.
#[repr(transparent)]
#[derive(Clone, Copy)]
pub struct Ptr<T>(pub *mut T);

// SAFETY: Moving or sharing the address does not grant access to T.
unsafe impl<T: Send> Send for Ptr<T> {}
unsafe impl<T: Sync> Sync for Ptr<T> {}

impl<T> Default for Ptr<T> {
    fn default() -> Self {
        Self(std::ptr::null_mut())
    }
}

impl<T> Ptr<T> {
    pub fn ptr(&self) -> *mut T {
        self.0
    }
    pub fn is_null(&self) -> bool {
        self.0.is_null()
    }

    /// # Safety
    /// The index must be within the same allocation as the base pointer.
    pub unsafe fn at(&self, index: usize) -> Self {
        Self(unsafe { self.0.add(index) })
    }
}

pub trait HashHelper {
    type Entry: Copy + Send + Sync;
    type Key: Ord + Copy;
    fn hash(key: Self::Key) -> usize;

    /// # Safety
    /// The entry must be live and its key must be immutable.
    unsafe fn key(entry: Ptr<Self::Entry>) -> Self::Key;
}

/// Prioritized linear probing for mesh pointers. Insertion and lookup or
/// extraction are separate phases. A null slot denotes an empty entry.
pub struct HashTable<H: HashHelper> {
    slots: Vec<AtomicPtr<H::Entry>>,
}

impl<H: HashHelper> Clone for HashTable<H> {
    fn clone(&self) -> Self {
        let slots = self.slots.par_iter().map(|slot| AtomicPtr::new(slot.load(SeqCst))).collect();
        Self { slots }
    }
}

impl<H: HashHelper> HashTable<H> {
    pub fn new(size: usize, load: f64) -> Self {
        let m = (size as f64 * load) as usize + 100;
        let slots = (0..m)
            .into_par_iter()
            .map(|_| AtomicPtr::default())
            .collect();
        Self { slots }
    }

    fn next(&self, i: usize) -> usize {
        if i + 1 == self.slots.len() {
            0
        } else {
            i + 1
        }
    }

    /// # Safety
    /// Every inserted pointer must remain valid with an immutable key until
    /// the table is dropped. Concurrent inserts must satisfy this same rule.
    pub unsafe fn insert(&self, mut value: Ptr<H::Entry>) -> bool {
        let mut key = unsafe { H::key(value) };
        let mut i = H::hash(key) % self.slots.len();
        loop {
            let slot = &self.slots[i];
            let current = Ptr(slot.load(SeqCst));
            if !current.is_null() {
                let old = unsafe { H::key(current) };
                match key.cmp(&old) {
                    Ordering::Less => {
                        i = self.next(i);
                        continue;
                    }
                    Ordering::Equal => return false,
                    Ordering::Greater => {}
                }
            }
            if slot
                .compare_exchange(current.0, value.0, SeqCst, SeqCst)
                .is_ok()
            {
                if current.is_null() {
                    return true;
                }
                value = current;
                key = unsafe { H::key(value) };
                i = self.next(i);
            }
        }
    }

    pub fn find(&self, key: H::Key) -> Option<Ptr<H::Entry>> {
        let mut i = H::hash(key) % self.slots.len();
        loop {
            let current = Ptr(self.slots[i].load(SeqCst));
            if current.is_null() {
                return None;
            }
            // SAFETY: insert requires all keys to outlive the table.
            match key.cmp(&unsafe { H::key(current) }) {
                Ordering::Less => i = self.next(i),
                Ordering::Equal => return Some(current),
                Ordering::Greater => return None,
            }
        }
    }

    pub fn entries(&mut self) -> Vec<Ptr<H::Entry>> {
        crate::primitives::filter_map(
            &self.slots,
            |slot| !slot.load(SeqCst).is_null(),
            |slot| Ptr(slot.load(SeqCst)),
        )
    }
}
