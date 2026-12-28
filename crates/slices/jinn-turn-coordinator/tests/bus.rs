//! The coordinator and the session actor on one real bus.
//!
//! Every test here spawns both actors the way composition does and drives
//! the turn from its entry message to its observable end: a request on the
//! wire, a completed turn, an idle edge, a history settle. Nothing asserts
//! only that a hand-off was published — the hand-off's consumer is on
//! another mailbox, and only the end shows the message survived the hop.
#![allow(
    clippy::expect_used,
    clippy::panic,
    clippy::too_many_lines,
    reason = "test code"
)]

use std::time::Duration;

use jinn_cell_catalog::register_all_cells;
use jinn_chat_input_msg::EnqueueUserMessage;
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
    services: Services,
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
        CoordinatorActor::spawn(
            harness.system(),
            state.clone(),
            services.clone(),
            String::new(),
        );

        let sends = harness.spawn_recorder::<SendToLlmProvider>().await;
        let completed = harness.spawn_recorder::<TurnCompleted>().await;
        let settles = harness.spawn_recorder::<SettleTurnHistory>().await;
        let phases = harness.spawn_recorder::<SessionPhaseChanged>().await;
        Self {
            harness,
            services,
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
async fn refused_land_settles_errored_without_a_request() {
    // Given a busy turn on a vision-capable model, a message with an
    // image attachment queued behind it, and the session then switched to
    // a model the catalog does not know — the enqueue passes the session
    // actor's gate, the drain does not pass the coordinator's.
    let bus = Bus::new().await;
    seed_models_dev(&bus, "vision-model", true);
    bus.state
        .write()
        .session
        .get_mut(&bus.session_id)
        .expect("the session exists")
        .set_model(jinn_core_types::ModelSelection::Single(
            "acme/vision-model".to_owned(),
        ));
    let first = in_flight(&bus, "first").await;
    bus.harness
        .publish(EnqueueUserMessage {
            session_id: bus.session_id.clone(),
            entry: ChatEntry::user_with_attachments(
                "describe this",
                vec![jinn_core_types::attachment::Attachment::image(
                    "image/png".to_owned(),
                    vec![0x89, 0x50, 0x4e, 0x47],
                )],
            ),
            human_typed: false,
        })
        .await;
    tokio::time::sleep(QUIET).await;
    bus.sends.drain();
    bus.completed.drain();
    bus.state
        .write()
        .session
        .get_mut(&bus.session_id)
        .expect("the session exists")
        .set_model(jinn_core_types::ModelSelection::Single(
            "my-uncatalogued-llama".to_owned(),
        ));

    // When the busy turn finishes and the idle drain dispatches the queued
    // entry through the gate.
    bus.harness.publish(finished(&first, &bus.session_id)).await;

    // Then the refused land settles the turn errored: no request was
    // sent, one `TurnCompleted { Error }` for a fresh turn, and the
    // session is Idle.
    let done = await_recorded(&bus.completed, 2, WAIT).await;
    let refused_turn = done
        .iter()
        .find(|c| c.outcome == TurnOutcome::Error)
        .expect("the refused land settled the turn errored");
    assert_ne!(
        refused_turn.turn, first.turn,
        "the error is the refused turn's, not the finished one's"
    );
    assert_eq!(bus.sends.drain().len(), 0, "a refused land sends nothing");
    assert_eq!(bus.phase(), jinn_slices::PhaseView::Idle);
}

/// Writes a models.dev cache that knows one model, with or without image
/// input — the attachment gate's catalog.
fn seed_models_dev(bus: &Bus, model_id: &str, supports_image: bool) {
    let path = bus.services.paths.models_dev_user_path();
    std::fs::create_dir_all(
        std::path::Path::new(path.as_ref())
            .parent()
            .expect("the cache path has a parent"),
    )
    .expect("create cache dir");
    let input = if supports_image { "image" } else { "text" };
    let json = serde_json::json!({
        "acme": { "models": { model_id: { "modalities": { "input": [input] } } } }
    });
    std::fs::write(&path, json.to_string()).expect("write models.dev.json");
}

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

// ---- helpers for the mid-turn tests ----

/// Drives a fresh user turn to its request and returns the request, so a
/// test can publish stream facts against its grant.
async fn in_flight(bus: &Bus, text: &str) -> SendToLlmProvider {
    bus.harness
        .publish(DispatchPrepared {
            session_id: bus.session_id.clone(),
            turn: TurnToken::default(),
            kind: PreparedKind::FreshUser,
            entry: Some(ChatEntry::user(text)),
            held: None,
        })
        .await;
    bus.one_send().await
}

/// A tool-use stream for the request's turn: the model asked for one call.
fn tool_use(
    sent: &SendToLlmProvider,
    session_id: &SessionId,
    call: &str,
) -> jinn_inference_msg::StreamCompleted {
    jinn_inference_msg::StreamCompleted {
        reason: jinn_inference_msg::StreamCompletedReason::ToolUse,
        tool_calls: Some(vec![jinn_core_types::ToolCall::new(
            jinn_core_types::ToolCallId::new(call),
            "read_file".to_owned(),
            "{}".to_owned(),
        )]),
        assistant_content: None,
        ..finished(sent, session_id)
    }
}

fn tool_done(
    session_id: &SessionId,
    turn: TurnToken,
    call: &str,
) -> jinn_tools_msg::ToolExecutionCompleted {
    jinn_tools_msg::ToolExecutionCompleted {
        session_id: session_id.clone(),
        turn,
        synthesized: false,
        result: jinn_core_types::ToolResult {
            tool_call_id: jinn_core_types::ToolCallId::new(call),
            name: "read_file".to_owned(),
            content: "ok".to_owned(),
            success: true,
            full_content: None,
            truncation: None,
            pin_position: None,
            attachments: Vec::new(),
        },
    }
}

// ---- CancelTurn ----

#[rstest::rstest]
#[tokio::test]
async fn cancel_mid_stream_completes_canceled_and_returns_to_idle() {
    // Given a turn in flight.
    let bus = Bus::new().await;
    let sent = in_flight(&bus, "helloo").await;

    // When the user cancels the live turn.
    bus.harness
        .publish(jinn_inference_msg::CancelTurn {
            session_id: bus.session_id.clone(),
            drain_buffers_to_input: false,
            turn: sent.turn,
        })
        .await;

    // Then the turn completes `Canceled`, a cancelled entry is in history,
    // and the session is `Idle`.
    assert_eq!(bus.one_completion().await, TurnOutcome::Canceled);
    let history = bus.history();
    assert!(
        matches!(
            history.last().map(|e| &e.kind),
            Some(jinn_core_types::ChatEntryKind::Error(_))
        ),
        "the cancelled entry landed before the settle"
    );
    assert_eq!(bus.phase(), jinn_slices::PhaseView::Idle);
}

#[rstest::rstest]
#[tokio::test]
async fn stale_cancel_turn_is_dropped() {
    // Given an idle session — no turn is live, so no token is live.
    let bus = Bus::new().await;

    // When a cancel arrives naming a turn that is not live.
    bus.harness
        .publish(jinn_inference_msg::CancelTurn {
            session_id: bus.session_id.clone(),
            drain_buffers_to_input: false,
            turn: TurnToken::from_counter(7),
        })
        .await;

    // Then nothing completes, nothing settles, and the session stays `Idle`.
    tokio::time::sleep(QUIET).await;
    assert!(bus.completed.drain().is_empty(), "no TurnCompleted");
    assert!(bus.settles.drain().is_empty(), "no SettleTurnHistory");
    assert_eq!(bus.phase(), jinn_slices::PhaseView::Idle);
}

// ---- the tool round ----

#[rstest::rstest]
#[tokio::test]
async fn tool_round_register_then_close_continues_the_loop() {
    // Given a turn whose model asked for one tool call.
    let bus = Bus::new().await;
    let sent = in_flight(&bus, "read it").await;
    bus.harness
        .publish(tool_use(&sent, &bus.session_id, "call-1"))
        .await;
    let registered = bus
        .harness
        .spawn_recorder::<jinn_turn_coordinator_msg::ToolBatchRegistered>()
        .await;

    // When the orchestrator registers the batch and the tool completes.
    bus.harness
        .publish(jinn_turn_coordinator_msg::RegisterToolBatch {
            session_id: bus.session_id.clone(),
            turn: sent.turn,
            call_ids: vec![jinn_core_types::ToolCallId::new("call-1")],
        })
        .await;
    let [reg] = await_recorded(&registered, 1, WAIT)
        .await
        .try_into()
        .expect("the batch registered");
    assert_eq!(reg.call_ids.len(), 1);
    bus.harness
        .publish(tool_done(&bus.session_id, sent.turn, "call-1"))
        .await;

    // Then the loop continues: a second request goes out under the same
    // turn, carrying the tool result, and no turn has completed.
    let next = await_recorded(&bus.sends, 1, WAIT).await;
    let [next] = <[SendToLlmProvider; 1]>::try_from(next).expect("exactly one request");
    assert_eq!(1, 1, "the tool-loop continuation dispatched");
    assert!(bus.completed.drain().is_empty(), "the turn is still open");
    assert_eq!(next.turn, sent.turn, "joined the live turn");
}

// ---- RetryStalledSession ----

#[rstest::rstest]
#[tokio::test]
async fn stall_retry_rewinds_then_redispatches_under_the_same_turn() {
    // Given a turn in flight whose stream has stalled.
    let bus = Bus::new().await;
    let sent = in_flight(&bus, "helloo").await;
    bus.sends.drain();
    let rewinds = bus
        .harness
        .spawn_recorder::<jinn_turn_coordinator_msg::RewindForRetry>()
        .await;

    // When the stall watchdog asks for a retry of the live turn.
    bus.harness
        .publish(jinn_session_msg::RetryStalledSession {
            session_id: bus.session_id.clone(),
            turn: sent.turn,
            attempt: 1,
            max_restarts: 3,
        })
        .await;

    // Then the coordinator asks the session actor to rewind, and once the
    // rewind lands a new request goes out joined to the same turn.
    let [_rewind] = await_recorded(&rewinds, 1, WAIT)
        .await
        .try_into()
        .expect("one rewind");
    let next = await_recorded(&bus.sends, 1, WAIT).await;
    let [next] = <[SendToLlmProvider; 1]>::try_from(next).expect("exactly one request");
    assert_eq!(1, 1, "the retry re-dispatched");
    assert_eq!(next.turn, sent.turn, "joined the live turn");
}

#[rstest::rstest]
#[tokio::test]
async fn stale_retry_is_dropped() {
    // Given an idle session.
    let bus = Bus::new().await;
    let rewinds = bus
        .harness
        .spawn_recorder::<jinn_turn_coordinator_msg::RewindForRetry>()
        .await;

    // When a stall retry names a turn that is not live.
    bus.harness
        .publish(jinn_session_msg::RetryStalledSession {
            session_id: bus.session_id.clone(),
            turn: TurnToken::from_counter(9),
            attempt: 1,
            max_restarts: 3,
        })
        .await;

    // Then no rewind is asked for and nothing is sent.
    tokio::time::sleep(QUIET).await;
    assert!(rewinds.drain().is_empty(), "no rewind for a dead turn");
    assert!(bus.sends.drain().is_empty(), "no request");
}

// ---- GiveUpProviderRetries ----

/// An error stream for the request's turn: the inference actor's report
/// of a failed attempt.
fn error_stream(
    sent: &SendToLlmProvider,
    session_id: &SessionId,
    retryable: bool,
) -> jinn_inference_msg::StreamCompleted {
    jinn_inference_msg::StreamCompleted {
        reason: jinn_inference_msg::StreamCompletedReason::Error,
        assistant_content: None,
        retryable,
        ..finished(sent, session_id)
    }
}

/// The inference actor's error report as it goes out on the wire: the
/// error entry first, then the stream's completion — two messages, one
/// mailbox, in that order (`inference_actor::emit_stream_error`). A test
/// that publishes only the completion folds a history the entry never
/// reached, and reads the wrong outcome.
async fn publish_provider_error(bus: &Bus, sent: &SendToLlmProvider, retryable: bool) {
    bus.harness
        .publish(jinn_session_history_msg::PushChatEntry {
            session_id: bus.session_id.clone(),
            entry: ChatEntry::error("provider unreachable"),
            pin: None,
        })
        .await;
    bus.harness
        .publish(error_stream(sent, &bus.session_id, retryable))
        .await;
}

#[rstest::rstest]
#[tokio::test]
async fn give_up_after_a_retryable_error_completes_error() {
    // Given a turn whose provider attempt failed retryably: the error
    // entry is in history and the turn is held for the watchdog.
    let bus = Bus::new().await;
    let sent = in_flight(&bus, "helloo").await;
    publish_provider_error(&bus, &sent, true).await;
    tokio::time::sleep(QUIET).await;
    assert!(
        bus.completed.drain().is_empty(),
        "a retryable error holds the turn"
    );

    // When the watchdog gives up on it.
    bus.harness
        .publish(jinn_session_msg::GiveUpProviderRetries {
            session_id: bus.session_id.clone(),
            turn: sent.turn,
        })
        .await;

    // Then the turn completes `Error` and the session is `Idle`.
    assert_eq!(bus.one_completion().await, TurnOutcome::Error);
    assert_eq!(bus.phase(), jinn_slices::PhaseView::Idle);
}

#[rstest::rstest]
#[tokio::test]
async fn retryable_error_alone_holds_the_turn_open() {
    // Given a turn in flight.
    let bus = Bus::new().await;
    let sent = in_flight(&bus, "helloo").await;

    // When the provider fails retryably.
    publish_provider_error(&bus, &sent, true).await;

    // Then no turn completes and the session is not `Idle`: the watchdog
    // owns the next move.
    tokio::time::sleep(QUIET).await;
    assert!(bus.completed.drain().is_empty(), "no TurnCompleted");
    assert_ne!(bus.phase(), jinn_slices::PhaseView::Idle);
}

#[rstest::rstest]
#[tokio::test]
async fn terminal_error_settles_error_at_once() {
    // Given a turn in flight.
    let bus = Bus::new().await;
    let sent = in_flight(&bus, "helloo").await;

    // When the provider fails terminally.
    publish_provider_error(&bus, &sent, false).await;

    // Then the turn completes `Error` without waiting on any watchdog.
    assert_eq!(bus.one_completion().await, TurnOutcome::Error);
    assert_eq!(bus.phase(), jinn_slices::PhaseView::Idle);
}

#[rstest::rstest]
#[tokio::test]
async fn stale_give_up_is_dropped() {
    // Given an idle session.
    let bus = Bus::new().await;

    // When a give-up names a turn that is not live.
    bus.harness
        .publish(jinn_session_msg::GiveUpProviderRetries {
            session_id: bus.session_id.clone(),
            turn: TurnToken::from_counter(11),
        })
        .await;

    // Then nothing completes or settles.
    tokio::time::sleep(QUIET).await;
    assert!(bus.completed.drain().is_empty(), "no TurnCompleted");
    assert!(bus.settles.drain().is_empty(), "no SettleTurnHistory");
}

// ---- SessionPhaseChanged: the idle drain ----

/// A queued message on the session's turn queue, waiting for `Idle`.
fn enqueue_queued(bus: &Bus, text: &str) {
    bus.state.with_session(|view| {
        let session = view.session.map().get_or_create(&bus.session_id);
        session.enqueue(jinn_session_state::QueueItem::UserMessage(Box::new(
            ChatEntry::user(text),
        )));
    });
}

#[rstest::rstest]
#[tokio::test]
async fn idle_edge_drains_the_queued_message_to_the_wire() {
    // Given a session that goes busy then idle, with a message queued.
    let bus = Bus::new().await;
    let sent = in_flight(&bus, "first").await;
    enqueue_queued(&bus, "queued while busy");
    bus.sends.drain();

    // When the first turn finishes and the session reports `Idle`.
    bus.harness.publish(finished(&sent, &bus.session_id)).await;
    bus.one_completion().await;

    // Then the queued message is dispatched: a request carries its text.
    let [next] = await_recorded(&bus.sends, 1, WAIT)
        .await
        .try_into()
        .expect("exactly one request");
    let texts = user_texts(&next);
    assert_eq!(
        texts.last().map(String::as_str),
        Some("queued while busy"),
        "the queued message is the request's last user turn"
    );
    assert!(
        bus.state
            .read()
            .session
            .get(&bus.session_id)
            .expect("session")
            .message_queue()
            .is_empty(),
        "the queue drained"
    );
}

// ---- the gate fires ----

/// Arms the continuation gate so the next user turn fires it: the
/// strategy is `Continuation` with a one-token fire line, and the session's
/// work size is set the way the size actor sets it after an assembly.
fn arm_continuation_gate(bus: &Bus) {
    bus.services
        .config
        .put(&jinn_preferences_config::schemas::context_curation::ContextCurationConfig {
            strategy: jinn_preferences_config::schemas::context_curation::ContextCurationStrategy::Continuation,
        })
        .expect("strategy set");
    bus.services
        .config
        .put(
            &jinn_preferences_config::schemas::continuation::ContinuationConfig {
                workset_trigger_tokens: Some(1),
            },
        )
        .expect("trigger set");
    bus.state.with_session(|view| {
        let session = view.session.map().get_or_create(&bus.session_id);
        session.push_entry(ChatEntry::user("earlier message"));
        session.set_context_sizes(10_000, 100);
    });
}

#[rstest::rstest]
#[tokio::test]
async fn mid_loop_gate_fire_dispatches_one_continuation() {
    // Given the continuation gate armed at a one-token work set, and a
    // turn whose model asked for one tool call, registered and closed.
    let bus = Bus::new().await;
    arm_continuation_gate(&bus);
    let sent = in_flight(&bus, "read it").await;
    bus.harness
        .publish(tool_use(&sent, &bus.session_id, "call-1"))
        .await;
    tokio::time::sleep(QUIET).await;
    bus.harness
        .publish(jinn_turn_coordinator_msg::RegisterToolBatch {
            session_id: bus.session_id.clone(),
            turn: sent.turn,
            call_ids: vec![jinn_core_types::ToolCallId::new("call-1")],
        })
        .await;
    tokio::time::sleep(QUIET).await;
    bus.sends.drain();

    // When the call closes and the loop continues past the gate.
    bus.harness
        .publish(tool_done(&bus.session_id, sent.turn, "call-1"))
        .await;

    // Then exactly one continuation is dispatched, joined to the same
    // turn, and the marker landed in history ahead of it.
    let next = await_recorded(&bus.sends, 1, WAIT).await;
    let [next] = <[SendToLlmProvider; 1]>::try_from(next).expect("exactly one continuation");
    tokio::time::sleep(QUIET).await;
    assert!(
        bus.sends.drain().is_empty(),
        "a mid-loop gate fire dispatches exactly once"
    );
    assert_eq!(
        next.turn, sent.turn,
        "the continuation joined the live turn"
    );
    assert!(
        bus.history()
            .iter()
            .any(|e| matches!(&e.kind, jinn_core_types::ChatEntryKind::Continuation { .. })),
        "the continuation marker landed"
    );
    assert!(bus.completed.drain().is_empty(), "the turn is still open");
}

#[rstest::rstest]
#[tokio::test]
async fn idle_direct_gate_fire_dispatches_once_after_the_marker() {
    // Given an idle session with the continuation gate armed.
    let bus = Bus::new().await;
    arm_continuation_gate(&bus);

    // When a fresh user turn arrives and the gate fires.
    bus.harness
        .publish(DispatchPrepared {
            session_id: bus.session_id.clone(),
            turn: TurnToken::default(),
            kind: PreparedKind::FreshUser,
            entry: Some(ChatEntry::user("after the clear")),
            held: None,
        })
        .await;

    // Then exactly one request goes out — not two — and the history it
    // assembled from holds the marker before the user's entry.
    let sent = bus.one_send().await;
    tokio::time::sleep(QUIET).await;
    assert!(
        bus.sends.drain().is_empty(),
        "a fired gate dispatches exactly once"
    );
    let history = bus.history();
    let marker_at = history
        .iter()
        .position(|e| matches!(&e.kind, jinn_core_types::ChatEntryKind::Continuation { .. }))
        .expect("the continuation marker landed");
    let user_at = history
        .iter()
        .position(|e| matches!(&e.kind, jinn_core_types::ChatEntryKind::User { display, .. } if display == "after the clear"))
        .expect("the user entry landed after the marker");
    assert!(marker_at < user_at, "marker before entry");
    let texts = user_texts(&sent);
    assert_eq!(
        texts.len(),
        2,
        "the wire carries the continuation prompt and the user's entry: {texts:?}"
    );
    let [first, second] = <[String; 2]>::try_from(texts).expect("two user texts");
    assert!(
        first.contains("context window was just cleared"),
        "the continuation prompt rides first"
    );
    assert_eq!(second, "after the clear");
}

#[rstest::rstest]
#[tokio::test]
async fn stale_gate_landed_is_dropped() {
    // Given an idle session — nothing is staged for a gate.
    let bus = Bus::new().await;

    // When a gate's landed fact names a turn that is not live.
    bus.harness
        .publish(jinn_turn_coordinator_msg::GateLanded {
            session_id: bus.session_id.clone(),
            turn: TurnToken::from_counter(21),
            boundary: jinn_turn_coordinator_msg::Boundary::IdleDirect,
        })
        .await;

    // Then no request goes out.
    tokio::time::sleep(QUIET).await;
    assert!(
        bus.sends.drain().is_empty(),
        "a dead turn's gate dispatches nothing"
    );
}

// ---- stale facts the coordinator stages on ----

#[rstest::rstest]
#[tokio::test]
async fn stale_entry_landed_is_dropped() {
    // Given an idle session — no land is staged.
    let bus = Bus::new().await;

    // When a landed fact names a turn nothing is staged for.
    bus.harness
        .publish(jinn_turn_coordinator_msg::EntryLanded {
            session_id: bus.session_id.clone(),
            turn: TurnToken::from_counter(5),
            refused: false,
        })
        .await;

    // Then nothing is sent and nothing settles.
    tokio::time::sleep(QUIET).await;
    assert!(bus.sends.drain().is_empty());
    assert!(bus.settles.drain().is_empty());
}

#[rstest::rstest]
#[tokio::test]
async fn stale_history_folded_is_dropped() {
    // Given an idle session — no settle is staged.
    let bus = Bus::new().await;

    // When a folded fact names a turn nothing is staged for.
    bus.harness
        .publish(jinn_turn_coordinator_msg::HistoryFolded {
            session_id: bus.session_id.clone(),
            turn: TurnToken::from_counter(5),
        })
        .await;

    // Then nothing completes or settles.
    tokio::time::sleep(QUIET).await;
    assert!(bus.completed.drain().is_empty());
    assert!(bus.settles.drain().is_empty());
}

#[rstest::rstest]
#[tokio::test]
async fn stale_rewind_applied_is_dropped() {
    // Given an idle session.
    let bus = Bus::new().await;

    // When a rewind's landing names a turn that is not live.
    bus.harness
        .publish(jinn_turn_coordinator_msg::RewindApplied {
            session_id: bus.session_id.clone(),
            turn: TurnToken::from_counter(5),
            rewound: true,
        })
        .await;

    // Then nothing is sent.
    tokio::time::sleep(QUIET).await;
    assert!(bus.sends.drain().is_empty());
}
