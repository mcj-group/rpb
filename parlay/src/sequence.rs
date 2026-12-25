//! Read-only, indexed sequences. Delayed elements are recomputed on each access.

/// An indexed source that returns items by value.
pub trait Sequence {
    type Item;

    fn len(&self) -> usize;

    fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Returns the item at `i`. Panics if the index is out of bounds.
    fn at(&self, i: usize) -> Self::Item;
}

impl<T: Copy> Sequence for [T] {
    type Item = T;

    fn len(&self) -> usize {
        self.len()
    }

    #[inline]
    fn at(&self, i: usize) -> T {
        self[i]
    }
}

impl<T: Copy> Sequence for Vec<T> {
    type Item = T;

    fn len(&self) -> usize {
        self.len()
    }

    #[inline]
    fn at(&self, i: usize) -> T {
        self[i]
    }
}

impl<T: Copy, const N: usize> Sequence for [T; N] {
    type Item = T;

    fn len(&self) -> usize {
        N
    }

    #[inline]
    fn at(&self, i: usize) -> T {
        self[i]
    }
}

/// A sequence represented by its length and an index function.
#[derive(Clone, Copy)]
pub struct DelayedSequence<F> {
    len: usize,
    f: F,
}

/// Generates `f(0), ..., f(len - 1)` on demand, without allocating a buffer.
/// Algorithms may access an index more than once or in parallel.
pub fn delayed_tabulate<T, F: Fn(usize) -> T>(len: usize, f: F) -> DelayedSequence<F> {
    DelayedSequence { len, f }
}

impl<T, F: Fn(usize) -> T> Sequence for DelayedSequence<F> {
    type Item = T;

    fn len(&self) -> usize {
        self.len
    }

    // Inline the key generator in both counting and scatter loops.
    #[inline(always)]
    fn at(&self, i: usize) -> T {
        assert!(i < self.len);
        (self.f)(i)
    }
}

impl<T, F: Fn(usize) -> T> DelayedSequence<F> {
    pub fn iter(&self) -> impl DoubleEndedIterator<Item = T> + ExactSizeIterator + '_ {
        (0..self.len).map(&self.f)
    }
}
