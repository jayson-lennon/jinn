//! The coordinator and the session actor on one real bus.
//!
//! Every test here spawns both actors the way composition does and drives
//! the turn from its entry message to its observable end: a request on the
//! wire, a completed turn, an idle edge, a history settle. Nothing asserts
//! only that a hand-off was published — the hand-off's consumer is on
//! another mailbox, and only the end shows the message survived the hop.
#![allow(clippy::expect_used, clippy::panic, clippy::too_many_lines)]

use std::time::Duration;

use jinn_cell_catalog::register_all_cells;
use jinn_core_types::turn_identity::TurnToken;
use jinn_core_types::{ChatEntry, SessionId};
use jinn_inference_msg::SendToLlmProvider;
use jinn_kernel::common::actor_deps::ActorDeps;
use jinn_kernel::common::services::Services;
use jinn_kernel::{AppState, State};
use jinn_llm_support::token_estimator::TiktokenCounter;
use jinn_session_msg::{SessionPhaseChanged, TurnCompleted, TurnOutcome};
use jinn_session_turn::session_actor::SessionPersistenceActorDeps;
use jinn_testutil::bus_harness::{Recorder, TestHarness, await_recorded};
use jinn_token_count_msg::HistoryWorkerChatEntryTokenCache;
use jinn_turn_coordinator::coordinator_actor::CoordinatorActor;
use jinn_turn_coordinator_msg::{DispatchPrepared, PreparedKind, SettleTurnHistory};

const WAIT: Duration = Duration::from_secs(10);
/// Long enough for a message the actors would answer at once to have
/// landed: an assertion of absence waits this and then reads the recorder.
const QUIET: Duration = Duration::from_millis(250);

/// Both turn actors on one harness bus, with the recorders a lifecycle
/// assertion reads. The fake provider answers every stream at once, so a
/// test that needs a `StreamCompleted` publishes one itself with the
/// grant's identity — the inference actor is the one producer the harness
/// leaves out, because its reply is the test's to script.
struct Bus {
    harness: TestHarness,
    state: State,
    session_id: SessionId,
    sends: Recorder<SendToLlmProvider>,
    completed: Recorder<TurnCompleted>,
    settles: Recorder<SettleTurnHistory>,
    phases: Recorder<SessionPhaseChanged>,
}

impl Bus {
    /// An idle session with both actors spawned. Production order: the
    /// session actor handles the coordinator's commands, so it exists
    /// before the coordinator can publish one.
    async fn new() -> Self {
        let harness = TestHarness::new().await;
        let services = Services::new_fake_with_bus(harness.bus()).await;
        let state = State::new(AppState::default_with_scope_focus());
        let session_id = {
            let mut guard = state.write();
            let _ = guard.active_session_mut();
            guard.session.active_session_id().clone()
        };
        register_all_cells(&services.slices);
        let _ = jinn_context_assembly::service::ensure_spawned(&services.trouper_system);

        jinn_session_turn::session_actor::SessionPersistenceActor::spawn(
            harness.system(),
            SessionPersistenceActorDeps {
                deps: ActorDeps {
                    services: services.clone(),
                },
                state: state.clone(),
                counter: TiktokenCounter::o200k_base(),
                token_cache: HistoryWorkerChatEntryTokenCache::default(),
                image_converter:
                    jinn_llm_support::image_convert::ImageConverterService::unavailable(),
                hook_runner: None,
            },
        );
        CoordinatorActor::spawn(harness.system(), state.clone(), services, String::new());

        let sends = harness.spawn_recorder::<SendToLlmProvider>().await;
        let completed = harness.spawn_recorder::<TurnCompleted>().await;
        let settles = harness.spawn_recorder::<SettleTurnHistory>().await;
        let phases = harness.spawn_recorder::<SessionPhaseChanged>().await;
        Self {
            harness,
            state,
            session_id,
            sends,
            completed,
            settles,
            phases,
        }
    }

    /// The one request the turn sent, and the recorder is empty after.
    async fn one_send(&self) -> SendToLlmProvider {
        let [sent] = await_recorded(&self.sends, 1, WAIT)
            .await
            .try_into()
            .expect("exactly one provider request");
        sent
    }

    /// The one terminal outcome the turn reached.
    async fn one_completion(&self) -> TurnOutcome {
        let [done] = await_recorded(&self.completed, 1, WAIT)
            .await
            .try_into()
            .expect("exactly one TurnCompleted");
        done.outcome
    }

    /// The session's phase as the renderer reads it.
    fn phase(&self) -> jinn_slices::PhaseView {
        self.state
            .read()
            .session
            .get(&self.session_id)
            .expect("the session exists")
            .phase()
    }

    fn history(&self) -> Vec<ChatEntry> {
        self.state
            .read()
            .session
            .get(&self.session_id)
            .expect("the session exists")
            .history()
            .to_vec()
    }
}

/// The user-role texts a request carries on the wire.
fn user_texts(sent: &SendToLlmProvider) -> Vec<String> {
    sent.messages
        .iter()
        .filter_map(|m| match m {
            jinn_core_types::LlmMessage::User { content, .. } => Some(content.clone()),
            _ => None,
        })
        .collect()
}

/// A finished stream for the request's turn and stream — the fact the
/// inference actor would publish, in the test's hand.
fn finished(
    sent: &SendToLlmProvider,
    session_id: &SessionId,
) -> jinn_inference_msg::StreamCompleted {
    jinn_inference_msg::StreamCompleted {
        session_id: session_id.clone(),
        reason: jinn_inference_msg::StreamCompletedReason::Finished,
        assistant_content: Some("a reply".to_owned()),
        tool_calls: None,
        cost: None,
        provider_completion_tokens: None,
        provider_prompt_tokens: None,
        cached_tokens: None,
        thinking_content: None,
        model_used: sent.model_used.clone(),
        dispatched_at: sent.dispatched_at,
        turn: sent.turn,
        stream: sent.stream,
        retryable: false,
    }
}

/// Seeds the session with one user entry so a resume has history to send.
fn seed_history(state: &State, session_id: &SessionId) {
    state.with_session(|view| {
        let session = view.session.map().get_or_create(session_id);
        session.push_entry(ChatEntry::user("earlier message"));
        session.push_entry(ChatEntry::assistant("earlier reply"));
    });
}

// ---- DispatchPrepared: the three kinds ----

#[rstest::rstest]
#[tokio::test]
async fn idle_direct_send_publishes_one_request_carrying_the_entry() {
    // Given an idle session with both turn actors on the bus.
    let bus = Bus::new().await;

    // When the session actor hands a fresh user turn to the coordinator and
    // answers the land.
    bus.harness
        .publish(DispatchPrepared {
            session_id: bus.session_id.clone(),
            turn: TurnToken::default(),
            kind: PreparedKind::FreshUser,
            entry: Some(ChatEntry::user("helloo")),
            held: None,
        })
        .await;

    // Then exactly one provider request goes out, and its wire messages
    // carry the user's text: the land landed before the assembly read.
    let sent = bus.one_send().await;
    assert_eq!(user_texts(&sent), vec!["helloo".to_owned()]);
    assert_eq!(bus.phase(), jinn_slices::PhaseView::Streaming);
}

#[rstest::rstest]
#[tokio::test]
async fn resume_publishes_one_request_over_the_standing_history() {
    // Given an idle session with history a resume will send.
    let bus = Bus::new().await;
    seed_history(&bus.state, &bus.session_id);

    // When the session actor hands a resume to the coordinator — a fresh
    // turn with no entry to land.
    bus.harness
        .publish(DispatchPrepared {
            session_id: bus.session_id.clone(),
            turn: TurnToken::default(),
            kind: PreparedKind::BareTurn,
            entry: None,
            held: None,
        })
        .await;

    // Then exactly one provider request goes out carrying that history,
    // and the session reads `Streaming` — a fresh mint, not a refused join.
    let sent = bus.one_send().await;
    assert_eq!(user_texts(&sent), vec!["earlier message".to_owned()]);
    assert_eq!(bus.phase(), jinn_slices::PhaseView::Streaming);
}

#[rstest::rstest]
#[tokio::test]
async fn fresh_user_without_an_entry_publishes_nothing() {
    // Given an idle session with both turn actors on the bus.
    let bus = Bus::new().await;

    // When a fresh user hand-off arrives carrying no entry — the shape a
    // dispatch racing a cancel produces.
    bus.harness
        .publish(DispatchPrepared {
            session_id: bus.session_id.clone(),
            turn: TurnToken::default(),
            kind: PreparedKind::FreshUser,
            entry: None,
            held: None,
        })
        .await;

    // Then nothing is published and the session stays `Idle`.
    tokio::time::sleep(QUIET).await;
    assert!(bus.sends.drain().is_empty(), "no request without an entry");
    assert_eq!(bus.phase(), jinn_slices::PhaseView::Idle);
}

// ---- the turn's end: Finished ----

#[rstest::rstest]
#[tokio::test]
async fn finished_stream_settles_succeeded_after_the_history_fold() {
    // Given a turn in flight whose request went out.
    let bus = Bus::new().await;
    bus.harness
        .publish(DispatchPrepared {
            session_id: bus.session_id.clone(),
            turn: TurnToken::default(),
            kind: PreparedKind::FreshUser,
            entry: Some(ChatEntry::user("helloo")),
            held: None,
        })
        .await;
    let sent = bus.one_send().await;

    // When the stream finishes.
    bus.harness.publish(finished(&sent, &bus.session_id)).await;

    // Then the turn completes `Succeeded` — the outcome read from a tail
    // the fold has reached — and the session is `Idle` again.
    assert_eq!(bus.one_completion().await, TurnOutcome::Succeeded);
    let phases = await_recorded(&bus.phases, 2, WAIT).await;
    assert_eq!(
        phases.last().map(|p| p.new_phase),
        Some(jinn_slices::PhaseView::Idle)
    );
    let history = bus.history();
    assert!(
        matches!(
            history.last().map(|e| &e.kind),
            Some(jinn_core_types::ChatEntryKind::Assistant { .. })
        ),
        "the assistant entry landed before the settle"
    );
}
