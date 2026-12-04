//! Where a session's working directory is, for a caller resolving an export
//! destination.
//!
//! One question with two sources, asked in order: live state first (a loaded
//! session is already in memory, so the read lock alone answers), then the
//! session store (an unloaded or archived one is only on disk). The answer is
//! the **cwd and nothing else** — never a snapshot — so the lookup is cheap
//! for a large session and a caller that only needs to resolve a relative path
//! never pays for a render.
//!
//! Reading the store does not insert the session into live state, does not
//! activate it, and does not touch its archive flag: an archived session
//! answers the same as a live one, and stays archived.
//!
//! This module lives in the contract crate because two slices ask the
//! question — the export actor and the remote slice's `POST /export` — and a
//! slice may not depend on another slice's implementation crate.

use error_stack::Report;
use jinn_core_types::SessionId;
use jinn_kernel::State;
use jinn_session_state::SessionStoreError;
use marked_path::{Absolute, MarkedPathBuf};
use wherror::Error;

/// Why a session's cwd could not be found.
///
/// `UnknownSession` is the caller's "no such session" answer; `Store` is a
/// read that failed and says nothing either way about the session.
#[derive(Debug, Error)]
pub enum LookupError {
    /// Neither live state nor the store knows the session id.
    #[error("no session with id {0}")]
    UnknownSession(SessionId),
    /// The store read itself failed.
    #[error(debug)]
    Store(Report<SessionStoreError>),
}

/// The working directory of the session `session_id` names.
///
/// Live state answers first; a session not in memory is read from the store.
/// The state read guard is taken, read, and dropped before the store is
/// reached, never held across the await.
///
/// # Errors
///
/// Returns [`LookupError::UnknownSession`] when neither source knows the id,
/// and [`LookupError::Store`] when the store read fails.
pub async fn session_cwd(
    services: &jinn_kernel::Services,
    state: &State,
    session_id: &SessionId,
) -> Result<MarkedPathBuf<Absolute>, Report<LookupError>> {
    {
        let guard = state.read();
        if let Some(session) = guard.session.get(session_id) {
            return Ok(session.cwd().clone());
        }
    }
    services
        .session_store
        .load_session(session_id)
        .await
        .map_err(|report| Report::new(LookupError::Store(report)))
        .and_then(|snapshot| {
            snapshot.map_or_else(
                || Err(Report::new(LookupError::UnknownSession(session_id.clone()))),
                |snapshot| Ok(snapshot.metadata.cwd),
            )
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
    use jinn_kernel::Services;
    use jinn_kernel::TestServices;
    use jinn_session_state::ChatSessionState;
    use jinn_session_state::SessionSnapshot;
    use jinn_session_state::SessionStore;
    use jinn_session_state::SessionStoreService;
    use jinn_testutil::tempdir;

    /// A store holding one optional snapshot and counting its reads.
    ///
    /// The counter is shared with the test, which keeps a handle while the
    /// store itself moves into the `Services` container.
    #[derive(Default)]
    struct FakeStore {
        snapshot: parking_lot::Mutex<Option<SessionSnapshot>>,
        reads: std::sync::Arc<std::sync::atomic::AtomicUsize>,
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
            "export-lookup-fake"
        }

        async fn save(&self, _snapshot: &SessionSnapshot) -> Result<(), Report<SessionStoreError>> {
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

        async fn set_archived(
            &self,
            _session_id: &SessionId,
            _archived: bool,
        ) -> Result<(), Report<SessionStoreError>> {
            Ok(())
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

    /// A snapshot of a fresh session whose cwd is `dir`.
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
    async fn loaded_session_answers_from_live_state_without_reading_the_store() {
        // Given a session loaded in live state and a store that was never
        // asked anything.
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

        // When looking the session's cwd up.
        let cwd = session_cwd(&services, &state, &session_id)
            .await
            .expect("cwd");

        // Then the live cwd is the answer.
        assert_eq!(cwd, dir.path);
        // And the store was never read for it.
        assert_eq!(reads.load(std::sync::atomic::Ordering::SeqCst), 0);
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn unloaded_session_answers_from_the_store() {
        // Given a session the store holds and live state does not.
        let dir = tempdir();
        let snapshot = stored_snapshot(&dir.path);
        let session_id = snapshot.session_id().clone();
        let services = services_over(FakeStore::with(snapshot));
        let state = State::new(AppState::default());

        // When looking the session's cwd up.
        let cwd = session_cwd(&services, &state, &session_id)
            .await
            .expect("cwd");

        // Then the stored cwd is the answer.
        assert_eq!(cwd, dir.path);
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn unloaded_session_is_not_inserted_into_live_state() {
        // Given a session the store holds and live state does not.
        let dir = tempdir();
        let snapshot = stored_snapshot(&dir.path);
        let session_id = snapshot.session_id().clone();
        let services = services_over(FakeStore::with(snapshot));
        let state = State::new(AppState::default());

        // When looking the session's cwd up.
        let _ = session_cwd(&services, &state, &session_id).await;

        // Then live state still does not hold the session.
        assert!(state.read().session.get(&session_id).is_none());
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn unknown_session_is_an_error_naming_it() {
        // Given an empty store and empty live state.
        let services = services_over(FakeStore::default());
        let state = State::new(AppState::default());
        let session_id = SessionId::new();

        // When looking an unknown session's cwd up.
        let result = session_cwd(&services, &state, &session_id).await;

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

        // When looking the session's cwd up.
        let result = session_cwd(&services, &state, &session_id).await;

        // Then the error is Store, not UnknownSession — a failed read says
        // nothing about whether the session exists.
        let reason = result.expect_err("store failure");
        assert!(matches!(
            reason.downcast_ref::<LookupError>(),
            Some(LookupError::Store(_))
        ));
    }
}
