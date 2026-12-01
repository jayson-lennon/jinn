//! Tests for the prune actor: snapshot → strategy evaluation → mutation
//! publish, plus the in-flight skip and empty-worker short-circuit.

#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    reason = "test code"
)]

use std::sync::Arc;

use super::PruneActor;
use async_trait::async_trait;
use jinn_core_types::HistoryMutation;
use jinn_core_types::{ChangeSource, ChatEntry, ChatEntryKind, ContextOverride, SessionId};
use jinn_kernel::common::app_state::AppState;
use jinn_kernel::common::services::Services;
use jinn_kernel::common::services::bus_service::BusAudit;
use jinn_kernel::common::state::State;
use jinn_session_history_msg::{HistoryAppended, SubmitHistoryMutations};

use crate::worker::HistoryWorker;

// ── Test workers ─────────────────────────────────────────────────────

/// A test worker that marks all User entries beyond the first 3 as excluded.
struct TruncateOldUserEntries;

#[async_trait]
impl HistoryWorker for TruncateOldUserEntries {
    fn name(&self) -> &'static str {
        "test-truncate-old-user"
    }

    async fn evaluate(
        &self,
        _session_id: &SessionId,
        history: Arc<[ChatEntry]>,
    ) -> Vec<HistoryMutation> {
        let user_entries: Vec<_> = history
            .iter()
            .filter(|e| matches!(e.kind, ChatEntryKind::User { .. }))
            .collect();

        if user_entries.len() <= 3 {
            return vec![];
        }

        // Mark all but last 3 user entries as excluded.
        let to_exclude = user_entries.len() - 3;
        user_entries[..to_exclude]
            .iter()
            .map(|e| HistoryMutation::SetContextOverride {
                entry_id: e.id.clone(),
                value: ContextOverride::ForcedExclude,
                source: ChangeSource::Internal {
                    label: "test".into(),
                },
            })
            .collect()
    }
}

/// A test worker that always produces an empty result.
struct NoOpWorker;

#[async_trait]
impl HistoryWorker for NoOpWorker {
    fn name(&self) -> &'static str {
        "test-noop"
    }

    async fn evaluate(
        &self,
        _session_id: &SessionId,
        _history: Arc<[ChatEntry]>,
    ) -> Vec<HistoryMutation> {
        vec![]
    }
}

/// A test worker that records the thread its `evaluate` body ran on.
struct ThreadRecordingWorker {
    ran_on: Arc<std::sync::Mutex<Option<std::thread::ThreadId>>>,
}

#[async_trait]
impl HistoryWorker for ThreadRecordingWorker {
    fn name(&self) -> &'static str {
        "test-thread-recording"
    }

    async fn evaluate(
        &self,
        _session_id: &SessionId,
        _history: Arc<[ChatEntry]>,
    ) -> Vec<HistoryMutation> {
        *self.ran_on.lock().expect("thread recorder lock") = Some(std::thread::current().id());
        vec![]
    }
}

/// A test worker that counts its runs and produces nothing.
struct RunCountingWorker {
    runs: Arc<std::sync::atomic::AtomicUsize>,
}

#[async_trait]
impl HistoryWorker for RunCountingWorker {
    fn name(&self) -> &'static str {
        "test-run-counting"
    }

    async fn evaluate(
        &self,
        _session_id: &SessionId,
        _history: Arc<[ChatEntry]>,
    ) -> Vec<HistoryMutation> {
        self.runs.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        vec![]
    }
}

// ── Test helpers ─────────────────────────────────────────────────────

async fn create_actor(workers: Vec<Box<dyn HistoryWorker>>) -> (PruneActor, State, BusAudit) {
    let (bus, audit) = jinn_kernel::BusService::new_recording();
    let services = Services::new_fake_with_bus(bus).await;
    let state = State::new(AppState::default_with_scope_focus());
    (
        PruneActor {
            state: state.clone(),
            services,
            workers: workers.into_iter().map(Arc::from).collect(),
            in_flight: std::collections::HashSet::new(),
        },
        state,
        audit,
    )
}

fn appended_event(session_id: &SessionId) -> HistoryAppended {
    HistoryAppended {
        session_id: session_id.clone(),
    }
}

// ── Strategy-contract tests (ported from the kernel pipeline suite) ──

#[rstest::rstest]
#[test]
fn worker_produces_mutations_for_long_history() {
    // Given 5 user entries and a worker that keeps the last 3.
    let entries: Vec<ChatEntry> = (0..5)
        .map(|i| ChatEntry::user(format!("msg {i}")))
        .collect();
    let worker = TruncateOldUserEntries;

    // When evaluating the history.
    let mutations = {
        let rt = tokio::runtime::Runtime::new().expect("runtime");
        rt.block_on(async { worker.evaluate(&SessionId::new(), Arc::from(entries)).await })
    };

    // Then 5 entries - 3 kept = 2 excluded.
    assert_eq!(mutations.len(), 2);
    // And every mutation is a ForcedExclude.
    for m in &mutations {
        if let HistoryMutation::SetContextOverride { value, .. } = m {
            assert!(matches!(value, ContextOverride::ForcedExclude));
        } else {
            panic!("expected SetContextOverride mutation");
        }
    }
}

#[rstest::rstest]
#[test]
fn worker_produces_no_mutations_for_short_history() {
    // Given 3 user entries and a worker that keeps the last 3.
    let entries: Vec<ChatEntry> = (0..3)
        .map(|i| ChatEntry::user(format!("msg {i}")))
        .collect();
    let worker = TruncateOldUserEntries;

    // When evaluating the history.
    let mutations = {
        let rt = tokio::runtime::Runtime::new().expect("runtime");
        rt.block_on(async { worker.evaluate(&SessionId::new(), Arc::from(entries)).await })
    };

    // Then no entry is old enough to be excluded.
    assert!(mutations.is_empty());
}

// ── PruneActor behavior ──────────────────────────────────────────────

#[rstest::rstest]
#[tokio::test]
async fn prune_actor_publishes_submit_mutations_for_long_history() {
    // Given a prune actor with the truncate strategy and a session with 5 user entries.
    let (mut actor, state, audit) = create_actor(vec![Box::new(TruncateOldUserEntries)]).await;
    let sid = SessionId::new();
    {
        let mut guard = state.write();
        let session = guard.session_mut_or_create(&sid);
        for i in 0..5 {
            session
                .edit_history()
                .append(ChatEntry::user(format!("msg {i}")));
        }
    }

    // When handling HistoryAppended for that session.
    actor.handle_history_appended(&appended_event(&sid)).await;

    // Then SubmitHistoryMutations is published with 2 excludes.
    let submits: Vec<SubmitHistoryMutations> = audit.of_type::<SubmitHistoryMutations>();
    assert_eq!(submits.len(), 1);
    assert_eq!(submits.first().expect("one submit").mutations.len(), 2);
}

#[rstest::rstest]
#[tokio::test]
async fn prune_actor_publishes_nothing_for_short_history() {
    // Given a prune actor and a session with 2 user entries.
    let (mut actor, state, audit) = create_actor(vec![Box::new(TruncateOldUserEntries)]).await;
    let sid = SessionId::new();
    {
        let mut guard = state.write();
        let session = guard.session_mut_or_create(&sid);
        for i in 0..2 {
            session
                .edit_history()
                .append(ChatEntry::user(format!("msg {i}")));
        }
    }

    // When handling HistoryAppended for that session.
    actor.handle_history_appended(&appended_event(&sid)).await;

    // Then no SubmitHistoryMutations is published.
    let submits: Vec<SubmitHistoryMutations> = audit.of_type::<SubmitHistoryMutations>();
    assert!(submits.is_empty());
}

#[rstest::rstest]
#[tokio::test]
async fn noop_strategy_never_produces_mutations() {
    // Given a prune actor whose only strategy always returns empty.
    let (mut actor, _state, audit) = create_actor(vec![Box::new(NoOpWorker)]).await;
    let sid = SessionId::new();

    // When handling HistoryAppended.
    actor.handle_history_appended(&appended_event(&sid)).await;

    // Then no SubmitHistoryMutations is published.
    let submits: Vec<SubmitHistoryMutations> = audit.of_type::<SubmitHistoryMutations>();
    assert!(submits.is_empty());
}

#[rstest::rstest]
#[tokio::test]
async fn prune_actor_with_no_strategies_short_circuits() {
    // Given a prune actor with zero strategies (all disabled in config).
    let (mut actor, _state, audit) = create_actor(Vec::new()).await;
    let sid = SessionId::new();

    // When handling HistoryAppended.
    actor.handle_history_appended(&appended_event(&sid)).await;

    // Then no SubmitHistoryMutations is published.
    let submits: Vec<SubmitHistoryMutations> = audit.of_type::<SubmitHistoryMutations>();
    assert!(submits.is_empty());
}

#[rstest::rstest]
#[tokio::test]
async fn prune_actor_skips_evaluation_for_unknown_session() {
    // Given a prune actor and no session in state.
    let (mut actor, _state, audit) = create_actor(vec![Box::new(TruncateOldUserEntries)]).await;
    let sid = SessionId::new();

    // When handling HistoryAppended for the unknown session.
    actor.handle_history_appended(&appended_event(&sid)).await;

    // Then no SubmitHistoryMutations is published (snapshot found no session).
    let submits: Vec<SubmitHistoryMutations> = audit.of_type::<SubmitHistoryMutations>();
    assert!(submits.is_empty());
}

// ── Off-runtime evaluation ───────────────────────────────────────────

#[rstest::rstest]
#[tokio::test]
async fn prune_evaluate_runs_off_runtime_worker() {
    // Given a prune actor whose worker records the thread it runs on, and a
    // session with one entry.
    let ran_on = Arc::new(std::sync::Mutex::new(None));
    let (mut actor, state, _audit) = create_actor(vec![Box::new(ThreadRecordingWorker {
        ran_on: Arc::clone(&ran_on),
    })])
    .await;
    let sid = SessionId::new();
    state
        .write()
        .session_mut_or_create(&sid)
        .edit_history()
        .append(ChatEntry::user("one"));
    let runtime_thread = std::thread::current().id();

    // When the actor evaluates a history snapshot.
    actor.handle_history_appended(&appended_event(&sid)).await;

    // Then the evaluation ran on a different thread than the runtime worker.
    let ran_on = *ran_on.lock().expect("thread recorder lock");
    assert_ne!(
        ran_on,
        Some(runtime_thread),
        "the worker's evaluate must run on the blocking pool, not the runtime worker"
    );
}

#[rstest::rstest]
#[tokio::test]
async fn prune_in_flight_guard_still_skips_second_eval() {
    // Given a prune actor whose worker counts its runs, with the session
    // already marked in flight (the state a parked evaluation leaves behind).
    let runs = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let (mut actor, state, _audit) = create_actor(vec![Box::new(RunCountingWorker {
        runs: Arc::clone(&runs),
    })])
    .await;
    let sid = SessionId::new();
    state
        .write()
        .session_mut_or_create(&sid)
        .edit_history()
        .append(ChatEntry::user("one"));
    actor.in_flight.insert(sid.clone());

    // When a HistoryAppended for that session arrives.
    actor.handle_history_appended(&appended_event(&sid)).await;

    // Then the worker never ran: the in-flight guard absorbed the event.
    assert_eq!(
        runs.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "an evaluation already in flight must absorb a re-trigger"
    );
}
