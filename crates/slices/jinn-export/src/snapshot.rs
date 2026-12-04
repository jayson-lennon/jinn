//! The snapshot an export renders, for any known session.
//!
//! One rule with two sources, asked in order: live state first (a loaded
//! session is captured under the read lock at one consistent revision), then
//! the session store (an unloaded or archived one is only on disk). This is
//! the export actor's own lookup — the render needs the whole snapshot, not
//! just the cwd the contract crate's `session_cwd` answers.
//!
//! Reading the store does not insert the session into live state, does not
//! activate it, and does not touch its archive flag: an archived session
//! renders straight from the loaded snapshot and stays archived.

use error_stack::Report;
use jinn_core_types::SessionId;
use jinn_export_msg::lookup::LookupError;
use jinn_kernel::Services;
use jinn_kernel::State;
use jinn_session_state::SessionSnapshot;

/// The snapshot of the session `session_id` names, for rendering.
///
/// Live state answers first; a session not in memory is read from the store.
/// The state read guard is taken, read, and dropped before the store is
/// reached, never held across the await.
///
/// # Errors
///
/// Returns [`LookupError::UnknownSession`] when neither source knows the id,
/// and [`LookupError::Store`] when the store read fails.
pub async fn snapshot(
    services: &Services,
    state: &State,
    session_id: &SessionId,
) -> Result<SessionSnapshot, Report<LookupError>> {
    {
        let guard = state.read();
        if let Some(session) = guard.session.get(session_id) {
            return Ok(session.capture_snapshot());
        }
    }
    services
        .session_store
        .load_session(session_id)
        .await
        .map_err(|report| Report::new(LookupError::Store(report)))
        .and_then(|snapshot| {
            snapshot.ok_or_else(|| Report::new(LookupError::UnknownSession(session_id.clone())))
        })
}

#[cfg(test)]
mod tests {
    #![allow(
        clippy::expect_used,
        clippy::panic,
        clippy::unwrap_used,
        reason = "test code"
    )]

    use super::*;
    use jinn_app_state::AppState;
    use jinn_kernel::TestServices;
    use jinn_session_state::ChatSessionState;
    use jinn_session_state::SessionStore;
    use jinn_session_state::SessionStoreError;
    use jinn_session_state::SessionStoreService;
    use jinn_testutil::tempdir;
    use marked_path::{Absolute, MarkedPathBuf};

    /// A store holding one optional snapshot and counting its reads and
    /// writes. Both counters are shared with the test, which keeps handles
    /// while the store itself moves into the `Services` container.
    #[derive(Default)]
    struct FakeStore {
        snapshot: parking_lot::Mutex<Option<SessionSnapshot>>,
        reads: std::sync::Arc<std::sync::atomic::AtomicUsize>,
        writes: std::sync::Arc<std::sync::atomic::AtomicUsize>,
        fail_reads: bool,
    }

    impl FakeStore {
        fn with(snapshot: SessionSnapshot) -> Self {
            Self {
                snapshot: parking_lot::Mutex::new(Some(snapshot)),
                ..Self::default()
            }
        }
    }

    #[async_trait::async_trait]
    impl SessionStore for FakeStore {
        fn name(&self) -> &'static str {
            "export-snapshot-fake"
        }

        async fn save(&self, _snapshot: &SessionSnapshot) -> Result<(), Report<SessionStoreError>> {
            self.writes
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(())
        }

        async fn set_archived(
            &self,
            _session_id: &SessionId,
            _archived: bool,
        ) -> Result<(), Report<SessionStoreError>> {
            self.writes
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(())
        }

        async fn load_session(
            &self,
            _session_id: &SessionId,
        ) -> Result<Option<SessionSnapshot>, Report<SessionStoreError>> {
            self.reads.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if self.fail_reads {
                return Err(Report::new(SessionStoreError));
            }
            Ok(self.snapshot.lock().clone())
        }

        async fn load_unarchived_summaries(
            &self,
        ) -> Result<Vec<jinn_session_store_msg::SessionSummary>, Report<SessionStoreError>>
        {
            Ok(Vec::new())
        }

        async fn dirty_session_ids(&self) -> Result<Vec<SessionId>, Report<SessionStoreError>> {
            Ok(Vec::new())
        }

        async fn load_summaries(
            &self,
        ) -> Result<Vec<jinn_session_store_msg::SessionSummary>, Report<SessionStoreError>>
        {
            Ok(Vec::new())
        }

        async fn delete(&self, _session_id: &SessionId) -> Result<(), Report<SessionStoreError>> {
            Ok(())
        }

        async fn fork(
            &self,
            _source_session_id: &SessionId,
            _at_ordinal: usize,
        ) -> Result<SessionId, Report<SessionStoreError>> {
            Ok(SessionId::new())
        }

        async fn set_archived_many(
            &self,
            _session_ids: &[SessionId],
            _archived: bool,
        ) -> Result<(), Report<SessionStoreError>> {
            Ok(())
        }

        async fn set_in_library(
            &self,
            _session_id: &SessionId,
            _in_library: bool,
        ) -> Result<(), Report<SessionStoreError>> {
            Ok(())
        }

        async fn reindex_session_chunk(
            &self,
            _session_id: &SessionId,
            _max_entries: usize,
        ) -> Result<bool, Report<SessionStoreError>> {
            Ok(false)
        }

        async fn pending_dirty_count(&self) -> Result<usize, Report<SessionStoreError>> {
            Ok(0)
        }

        async fn search(
            &self,
            _params: jinn_session_store_msg::SearchParams,
        ) -> Result<jinn_session_store_msg::SearchOutcome, Report<SessionStoreError>> {
            Err(Report::new(SessionStoreError))
        }

        async fn fetch_window(
            &self,
            _session_id: &SessionId,
            _anchor: &jinn_core_types::ChatEntryId,
            _context: usize,
        ) -> Result<Option<jinn_session_store_msg::TranscriptWindow>, Report<SessionStoreError>>
        {
            Ok(None)
        }

        async fn fetch_tail(
            &self,
            _session_id: &SessionId,
            _limit: usize,
        ) -> Result<Option<jinn_session_store_msg::TranscriptWindow>, Report<SessionStoreError>>
        {
            Ok(None)
        }

        async fn shutdown(&self) -> Result<(), Report<SessionStoreError>> {
            Ok(())
        }
    }

    /// A snapshot of a fresh session whose cwd is `dir`, holding one user
    /// entry so a test can tell a rendered snapshot from an empty one.
    fn stored_snapshot(dir: &MarkedPathBuf<Absolute>) -> SessionSnapshot {
        let mut session = ChatSessionState::new();
        session.set_cwd(dir.clone());
        session.capture_snapshot()
    }

    /// Services over the given fake store.
    fn services_over(store: FakeStore) -> Services {
        TestServices::builder()
            .session_store(SessionStoreService::new(std::sync::Arc::new(store)))
            .build()
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn loaded_session_is_captured_from_live_state_without_reading_the_store() {
        // Given a session loaded in live state.
        let dir = tempdir();
        let mut app = AppState::default();
        let mut session = ChatSessionState::new();
        session.set_cwd(dir.path.clone());
        let session_id = session.session_id().clone();
        app.session.insert(session);
        let store = FakeStore::default();
        let reads = std::sync::Arc::clone(&store.reads);
        let services = services_over(store);
        let state = State::new(app);

        // When taking the session's snapshot.
        let snapshot = snapshot(&services, &state, &session_id)
            .await
            .expect("snapshot");

        // Then the live session's cwd is in it.
        assert_eq!(snapshot.metadata.cwd, dir.path);
        // And the store was never read for it.
        assert_eq!(reads.load(std::sync::atomic::Ordering::SeqCst), 0);
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn unloaded_session_is_read_from_the_store() {
        // Given a session the store holds and live state does not.
        let dir = tempdir();
        let stored = stored_snapshot(&dir.path);
        let session_id = stored.session_id().clone();
        let services = services_over(FakeStore::with(stored));
        let state = State::new(AppState::default());

        // When taking the session's snapshot.
        let snapshot = snapshot(&services, &state, &session_id)
            .await
            .expect("snapshot");

        // Then the stored session's cwd is in it.
        assert_eq!(snapshot.metadata.cwd, dir.path);
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn a_stored_session_leaves_live_state_and_the_store_untouched() {
        // Given a session the store holds and live state does not.
        let dir = tempdir();
        let stored = stored_snapshot(&dir.path);
        let session_id = stored.session_id().clone();
        let store = FakeStore::with(stored);
        let writes = std::sync::Arc::clone(&store.writes);
        let services = services_over(store);
        let state = State::new(AppState::default());

        // When taking the session's snapshot.
        let _ = snapshot(&services, &state, &session_id).await;

        // Then live state still does not hold the session.
        assert!(state.read().session.get(&session_id).is_none());
        // And the store was written to by neither path.
        assert_eq!(writes.load(std::sync::atomic::Ordering::SeqCst), 0);
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn unknown_session_is_an_error_naming_it() {
        // Given an empty store and empty live state.
        let services = services_over(FakeStore::default());
        let state = State::new(AppState::default());
        let session_id = SessionId::new();

        // When taking an unknown session's snapshot.
        let result = snapshot(&services, &state, &session_id).await;

        // Then the error is UnknownSession for that id.
        let reason = result.expect_err("unknown session");
        assert!(
            matches!(
                reason.downcast_ref::<LookupError>(),
                Some(LookupError::UnknownSession(id)) if *id == session_id
            ),
            "was: {reason}"
        );
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn a_failed_store_read_is_a_store_error() {
        // Given a store whose reads fail, and live state without the session.
        let services = services_over(FakeStore {
            fail_reads: true,
            ..FakeStore::default()
        });
        let state = State::new(AppState::default());
        let session_id = SessionId::new();

        // When taking the session's snapshot.
        let result = snapshot(&services, &state, &session_id).await;

        // Then the error is Store, not UnknownSession.
        let reason = result.expect_err("store failure");
        assert!(matches!(
            reason.downcast_ref::<LookupError>(),
            Some(LookupError::Store(_))
        ));
    }
}
