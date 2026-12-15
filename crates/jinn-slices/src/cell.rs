//! TypedCell — a shared, per-slice storage cell.
//!
//! A [`TypedCell`] is the write handle minted by
//! [`Slices::register`](super::slices::Slices::register). It wraps an
//! `Arc<RwLock<T>>` so every clone — owner, renderer, or router —
//! observes the same payload, while mutation stays closure-scoped: no
//! `&mut T` ever escapes, so a render thread can never observe a
//! half-applied update.

use std::sync::Arc;

use parking_lot::{RwLock, RwLockReadGuard};

/// A typed handle to one render slice's payload.
///
/// There is deliberately no way to obtain `&mut T` from outside this
/// module's constructor call chain: owners mutate through
/// [`update`](Self::update), readers snapshot through
/// [`read`](Self::read). Holding a guard across an `.await` is the one
/// misuse the type cannot prevent — treat it as forbidden.
#[derive(derive_more::Debug)]
pub struct TypedCell<T>
where
    T: Send + Sync + 'static,
{
    #[debug("TypedCell<{}>", std::any::type_name::<T>())]
    inner: Arc<RwLock<T>>,
}

impl<T> Clone for TypedCell<T>
where
    T: Send + Sync + 'static,
{
    fn clone(&self) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
        }
    }
}

impl<T> TypedCell<T>
where
    T: Send + Sync + 'static,
{
    pub(super) fn new(value: T) -> Self {
        Self {
            inner: Arc::new(RwLock::new(value)),
        }
    }

    /// Applies `f` to the payload under the write lock.
    ///
    /// This is the only mutation path. The closure runs to completion
    /// before the lock is released, so each `update` is atomic to readers.
    /// Every cell is render state, so a completed update marks the screen
    /// stale; the flag coalesces, so the frame it wakes is never more than
    /// one per draw slot however many updates land inside it.
    pub fn update<F, R>(&self, f: F) -> R
    where
        R: Sized,
        F: FnOnce(&mut T) -> R,
    {
        let mut guard = self.inner.write();
        let result = f(&mut guard);
        drop(guard);
        crate::redraw::mark_dirty();
        result
    }

    /// Snapshots the payload for reading.
    ///
    /// The guard borrows the cell's lock: drop it before awaiting.
    pub fn read(&self) -> RwLockReadGuard<'_, T> {
        self.inner.read()
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, reason = "test code")]

    use super::*;
    use crate::redraw;

    #[rstest::rstest]
    fn a_cell_update_marks_the_screen_stale() {
        // Given no chrome ring pending, and a cell.
        let chrome = [redraw::Target::Chrome];
        let _ = redraw::take_rings(&chrome);
        let cell = TypedCell::new(0_u32);

        // When the cell is updated.
        cell.update(|n| *n = 1);

        // Then a chrome ring is pending, so the next draw slot owes a frame.
        assert_eq!(redraw::take_rings(&chrome), 1);
    }
}
