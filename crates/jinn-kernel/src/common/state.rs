//! Shared application state accessible from any thread.
//!
//! [`State`] wraps [`AppState`] into a single shared reference.
//! Read and write guards provide access without exposing synchronization details.

use std::sync::Arc;

use parking_lot::{RwLock, RwLockReadGuard, RwLockWriteGuard};

use super::app_state::AppState;

/// Shared application state accessible from any thread.
///
/// Wraps [`AppState`] so readers always see a consistent snapshot.
#[derive(Debug, Clone)]
pub struct State {
    /// The underlying shared, lock-protected application state.
    inner: Arc<RwLock<AppState>>,
    /// Which `State` this is: process-unique, stable across clones, so a
    /// consumer told "a state was written" can tell whether it was one it
    /// reads. Every `State::new` mints a fresh one; clones share it.
    id: StateId,
}

/// Which shared state a redraw ring names; see `jinn_slices::redraw::StateId`.
pub use jinn_slices::redraw::StateId;

/// Read guard for application data.
pub struct StateReadGuard<'a> {
    /// The underlying read lock guard.
    inner: RwLockReadGuard<'a, AppState>,
}

/// Write guard for application data.
pub struct StateWriteGuard<'a> {
    /// The underlying write lock guard.
    inner: RwLockWriteGuard<'a, AppState>,
    /// The `State` being written, for the redraw ring on drop.
    id: StateId,
}

impl State {
    /// Create a new State wrapping the given `AppState`.
    #[must_use]
    pub fn new(data: AppState) -> Self {
        Self {
            inner: Arc::new(RwLock::new(data)),
            id: StateId::mint(),
        }
    }

    /// This `State`'s identity, as the redraw doorbell names it.
    #[must_use]
    pub fn id(&self) -> StateId {
        self.id
    }

    /// Acquire a read lock on the state.
    pub fn read(&self) -> StateReadGuard<'_> {
        StateReadGuard {
            inner: self.inner.read(),
        }
    }

    /// Acquire a write lock on the state.
    pub fn write(&self) -> StateWriteGuard<'_> {
        StateWriteGuard {
            inner: self.inner.write(),
            id: self.id,
        }
    }

    /// Acquire a write lock for a named mutation projection.
    ///
    /// Sibling projection modules use this seam to split-borrow disjoint fields
    /// of [`AppState`] while preserving one shared write-lock acquisition. The
    /// guard is the same [`StateWriteGuard`] every write takes, so a write
    /// through this seam marks the screen stale exactly like any other.
    pub(in crate::common) fn write_lock(&self) -> StateWriteGuard<'_> {
        self.write()
    }

    /// Non-blocking read attempt — test/diagnostic only.
    ///
    /// Returns `None` if a writer holds the lock. Used by tests that must
    /// *observe* contention rather than merely reason about it.
    pub fn try_read(&self) -> Option<StateReadGuard<'_>> {
        self.inner.try_read().map(|inner| StateReadGuard { inner })
    }

    /// Non-blocking write attempt — test/diagnostic only.
    ///
    /// Returns `None` if any reader or writer holds the lock. Used by tests
    /// that must observe whether the write lock is free at a specific point
    /// in a flow (e.g. inside a store callback that only runs after a save's
    /// capture clone has resolved) without sampling a ratio.
    pub fn try_write(&self) -> Option<StateWriteGuard<'_>> {
        self.inner
            .try_write()
            .map(|inner| StateWriteGuard { inner, id: self.id })
    }
}

impl std::ops::Deref for StateReadGuard<'_> {
    type Target = AppState;

    fn deref(&self) -> &AppState {
        &self.inner
    }
}

impl std::ops::Deref for StateWriteGuard<'_> {
    type Target = AppState;

    fn deref(&self) -> &AppState {
        &self.inner
    }
}

impl std::ops::DerefMut for StateWriteGuard<'_> {
    fn deref_mut(&mut self) -> &mut AppState {
        &mut self.inner
    }
}

impl Drop for StateWriteGuard<'_> {
    /// Marks the screen stale once the write is complete.
    ///
    /// On drop rather than on deref: a single logical write reborrows
    /// `&mut AppState` many times, and each reborrow would be a false
    /// "changed". Dropping is the one moment the mutation is finished and
    /// visible, whatever path the writer took to get here — early return
    /// included. The flag coalesces, so a write that changed nothing costs a
    /// store, and the frame it wakes is one. The ring names the `State`
    /// written, so a consumer holding a different one ignores it.
    fn drop(&mut self) {
        jinn_slices::redraw::mark_dirty_from(jinn_slices::redraw::Target::State(self.id));
    }
}

#[cfg(test)]
mod tests {
    #![allow(
        clippy::expect_used,
        clippy::panic,
        clippy::unreachable,
        clippy::indexing_slicing,
        reason = "test code"
    )]
    use jinn_slices::redraw;

    use crate::protocol::ChatEntry;

    use super::*;

    #[rstest::rstest]
    fn state_read_returns_app_state() {
        // Given a State with a chat entry.
        let mut data = AppState::default();
        data.active_session_mut()
            .push_entry(ChatEntry::user("hello"));
        let state = State::new(data);

        // When reading.
        let guard = state.read();

        // Then the entry is visible.
        assert_eq!(guard.active_session().history().len(), 1);
    }

    #[rstest::rstest]
    fn state_write_allows_mutation() {
        // Given a State.
        let state = State::new(AppState::default());

        // When writing and pushing an entry.
        {
            let mut guard = state.write();
            guard
                .active_session_mut()
                .push_entry(ChatEntry::user("hello"));
        }

        // Then the entry appears on next read.
        let guard = state.read();
        assert_eq!(guard.active_session().history().len(), 1);
    }

    #[rstest::rstest]
    fn a_state_write_marks_the_screen_stale() {
        // Given a State with no pending ring.
        let state = State::new(AppState::default());
        let targets = [redraw::Target::State(state.id())];
        let _ = redraw::take_rings(&targets);

        // When a write completes.
        drop(state.write());

        // Then a ring for this State is pending, so the next draw slot
        // owes a frame.
        assert_eq!(redraw::take_rings(&targets), 1);
    }

    #[rstest::rstest]
    fn taking_the_ring_clears_it() {
        // Given a pending ring.
        let state = State::new(AppState::default());
        let targets = [redraw::Target::State(state.id())];
        drop(state.write());

        // When a consumer takes it.
        let _ = redraw::take_rings(&targets);

        // Then nothing is owed.
        assert_eq!(redraw::take_rings(&targets), 0);
    }

    #[rstest::rstest]
    fn state_is_cloneable() {
        // Given a State.
        let state = State::new(AppState::default());

        // When cloning.
        let clone = state.clone();

        // Then both clones point to the same underlying data.
        {
            let mut guard = clone.write();
            guard
                .active_session_mut()
                .push_entry(ChatEntry::user("shared"));
        }
        let guard = state.read();
        assert_eq!(guard.active_session().history().len(), 1);
    }
}
