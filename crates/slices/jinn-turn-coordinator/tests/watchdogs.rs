//! A real watchdog beside the turn pair, on one bus.
//!
//! Each watchdog keeps its own budget and fires by session; the
//! coordinator accepts its action only when the token it carries names the
//! live turn. Only a spawned watchdog proves the stamp: the pure decision
//! tests return an action struct and never reach the bus. Each test here
//! arms a real turn, drives the watchdog past its threshold, and asserts
//! the coordinator acted — a retry re-dispatched, a cancel settled.
#![allow(
    clippy::expect_used,
    clippy::panic,
    clippy::too_many_lines,
    reason = "test code"
)]

use std::time::Duration;

use jinn_cell_catalog::register_all_cells;
use jinn_core_types::turn_identity::TurnToken;
use jinn_core_types::{ChatEntry, SessionId, ToolCallId, ToolResult};
use jinn_inference_msg::{CancelTurn, SendToLlmProvider, StreamCompleted, StreamCompletedReason};
use jinn_kernel::common::actor_deps::ActorDeps;
use jinn_kernel::common::services::Services;
use jinn_kernel::{AppState, State};
use jinn_llm_support::token_estimator::TiktokenCounter;
use jinn_session_msg::{RetryStalledSession, TurnCompleted, TurnOutcome};
use jinn_session_turn::session_actor::SessionPersistenceActorDeps;
use jinn_testutil::bus_harness::{Recorder, TestHarness, await_recorded};
use jinn_token_count_msg::HistoryWorkerChatEntryTokenCache;
use jinn_tools_msg::ToolExecutionCompleted;
use jinn_turn_coordinator::coordinator_actor::CoordinatorActor;
use jinn_turn_coordinator_msg::DispatchPrepared;
use trouper::schema::Schema;

const WAIT: Duration = Duration::from_secs(10);

/// The turn pair plus one watchdog the test names, and the recorders its
/// action is read through.
struct Bus {
    harness: TestHarness,
    services: Services,
    state: State,
    session_id: SessionId,
    sends: Recorder<SendToLlmProvider>,
    completed: Recorder<TurnCompleted>,
}

impl Bus {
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
        Self {
            harness,
            services,
            state,
            session_id,
            sends,
            completed,
        }
    }

    async fn publish<M>(&self, msg: M)
    where
        M: jinn_kernel::common::bus::BusMessage
            + Schema
            + serde::Serialize
            + Clone
            + Send
            + Sync
            + trouper::envelope::PayloadValue,
    {
        self.harness.publish(msg).await;
    }

    /// A turn in flight: the request is on the wire.
    async fn in_flight(&self, text: &str) -> SendToLlmProvider {
        self.publish(DispatchPrepared {
            session_id: self.session_id.clone(),
            turn: TurnToken::default(),
            kind: jinn_turn_coordinator_msg::PreparedKind::FreshUser,
            entry: Some(ChatEntry::user(text)),
            held: None,
        })
        .await;
        let [sent] = await_recorded(&self.sends, 1, WAIT)
            .await
            .try_into()
            .expect("one request");
        sent
    }

    async fn one_completion(&self) -> TurnOutcome {
        let [done] = await_recorded(&self.completed, 1, WAIT)
            .await
            .try_into()
            .expect("one TurnCompleted");
        done.outcome
    }
}

fn completed(
    sent: &SendToLlmProvider,
    session_id: &SessionId,
    reason: StreamCompletedReason,
) -> StreamCompleted {
    StreamCompleted {
        session_id: session_id.clone(),
        reason,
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

fn tool_failed(turn: TurnToken, session_id: &SessionId, id: &str) -> ToolExecutionCompleted {
    ToolExecutionCompleted {
        session_id: session_id.clone(),
        turn,
        synthesized: false,
        result: ToolResult {
            tool_call_id: ToolCallId::new(id),
            name: "read_file".to_owned(),
            content: "boom".to_owned(),
            success: false,
            full_content: None,
            truncation: None,
            pin_position: None,
            attachments: Vec::new(),
        },
    }
}

/// The orchestrator's notice that a registered batch is running — what
/// the call-similarity watchdogs park a call's identity on. Production
/// publishes it after the coordinator's `ToolBatchRegistered`.
fn calls_dispatched(
    sent: &SendToLlmProvider,
    session_id: &SessionId,
    call: &str,
) -> jinn_tools_msg::ToolCallsDispatched {
    jinn_tools_msg::ToolCallsDispatched {
        session_id: session_id.clone(),
        turn: sent.turn,
        tool_calls: vec![jinn_core_types::ToolCall::new(
            ToolCallId::new(call),
            "read_file".to_owned(),
            "{}".to_owned(),
        )],
    }
}

/// A turn with one open tool call, so a completion can be reported
/// against the live turn's work set.
async fn turn_with_open_call(bus: &Bus, call: &str) -> SendToLlmProvider {
    let sent = bus.in_flight("go").await;
    let mut event = completed(&sent, &bus.session_id, StreamCompletedReason::ToolUse);
    event.tool_calls = Some(vec![jinn_core_types::ToolCall::new(
        ToolCallId::new(call),
        "read_file".to_owned(),
        "{}".to_owned(),
    )]);
    event.assistant_content = None;
    bus.publish(event).await;
    bus.publish(calls_dispatched(&sent, &bus.session_id, call))
        .await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    sent
}

// ---- tool_call: N failures on the live turn → CancelTurn stamped → Canceled ----

#[rstest::rstest]
#[tokio::test]
async fn tool_call_watchdog_cancel_settles_the_live_turn() {
    // Given a turn with an open call, and a tool-call watchdog with a
    // two-failure budget beside the turn pair.
    let bus = Bus::new().await;
    let sent = turn_with_open_call(&bus, "call-1").await;
    bus.services
        .config
        .put(
            &jinn_preferences_config::schemas::tool_call_watchdog::ToolCallWatchdogConfig {
                max_failures: 2,
            },
        )
        .expect("budget set");
    let cancels = bus.harness.spawn_recorder::<CancelTurn>().await;
    jinn_watchdog::tool_call_watchdog_actor::ToolCallWatchdogActor::spawn(
        bus.harness.system(),
        jinn_watchdog::tool_call_watchdog_actor::ToolCallWatchdogActorDeps {
            services: bus.services.clone(),
        },
    );
    tokio::time::sleep(Duration::from_millis(100)).await;

    // When the tool fails twice on the live turn.
    bus.publish(tool_failed(sent.turn, &bus.session_id, "call-1"))
        .await;
    bus.publish(tool_failed(sent.turn, &bus.session_id, "call-1"))
        .await;

    // Then the watchdog cancels naming the live turn, and the coordinator
    // — accepting the token — settles the turn `Canceled`.
    let [cancel] = await_recorded(&cancels, 1, WAIT)
        .await
        .try_into()
        .expect("the watchdog cancelled");
    assert_eq!(
        cancel.turn, sent.turn,
        "the cancel carries the live turn's token"
    );
    assert_eq!(bus.one_completion().await, TurnOutcome::Canceled);
}

// ---- stall: silence past the timeout → RetryStalledSession stamped → redispatch ----

#[rstest::rstest]
#[tokio::test]
async fn stall_watchdog_retry_redispatches_the_live_turn() {
    // Given a turn in flight with a one-second stall timeout, a 20ms tick,
    // and the stall watchdog beside the turn pair — nothing answers the
    // stream.
    let bus = Bus::new().await;
    bus.services
        .config
        .put(
            &jinn_preferences_config::schemas::stall_watchdog::StallWatchdogConfig {
                timeout_secs: 1,
                max_restarts: 3,
            },
        )
        .expect("stall config set");
    jinn_watchdog::stall_watchdog_actor::StallWatchdogActor::spawn(
        bus.harness.system(),
        jinn_watchdog::stall_watchdog_actor::StallWatchdogActorDeps {
            services: bus.services.clone(),
            tick_interval: Duration::from_millis(20),
        },
    );
    let sent = bus.in_flight("helloo").await;
    let retries = bus.harness.spawn_recorder::<RetryStalledSession>().await;
    bus.sends.drain();

    // When the stream stays silent past the timeout.
    // Then the watchdog asks for a retry naming the live turn, and the
    // coordinator — accepting the token — re-dispatches under that turn.
    let [retry] = await_recorded(&retries, 1, Duration::from_secs(5))
        .await
        .try_into()
        .expect("the watchdog asked for a retry");
    assert_eq!(
        retry.turn, sent.turn,
        "the retry carries the live turn's token"
    );
    let [next] = await_recorded(&bus.sends, 1, WAIT)
        .await
        .try_into()
        .expect("the coordinator re-dispatched");
    assert_eq!(next.turn, sent.turn);
}

// ---- provider_error: a retryable error → RetryStalledSession stamped → redispatch ----

#[rstest::rstest]
#[tokio::test]
async fn provider_error_watchdog_retry_redispatches_the_live_turn() {
    // Given a turn in flight and the provider-error watchdog beside the
    // turn pair with a near-zero first wait.
    let bus = Bus::new().await;
    jinn_watchdog::provider_error_watchdog_actor::ProviderErrorWatchdogActor::spawn(
        bus.harness.system(),
        jinn_watchdog::provider_error_watchdog_actor::ProviderErrorWatchdogActorDeps {
            services: bus.services.clone(),
            waits: vec![Duration::from_millis(10), Duration::from_secs(30)],
            tick_interval: Duration::from_millis(10),
        },
    );
    let sent = bus.in_flight("helloo").await;
    let retries = bus.harness.spawn_recorder::<RetryStalledSession>().await;
    bus.sends.drain();
    tokio::time::sleep(Duration::from_millis(100)).await;

    // When the provider fails retryably — the inference actor's pair.
    let mut event = completed(&sent, &bus.session_id, StreamCompletedReason::Error);
    event.assistant_content = None;
    event.retryable = true;
    bus.publish(jinn_session_history_msg::PushChatEntry {
        session_id: bus.session_id.clone(),
        entry: ChatEntry::error("provider unreachable"),
        pin: None,
    })
    .await;
    bus.publish(event).await;

    // Then the watchdog asks for a retry naming the live turn, and the
    // coordinator re-dispatches under it.
    let [retry] = await_recorded(&retries, 1, Duration::from_secs(5))
        .await
        .try_into()
        .expect("the watchdog asked for a retry");
    assert_eq!(retry.turn, sent.turn);
    let [next] = await_recorded(&bus.sends, 1, WAIT)
        .await
        .try_into()
        .expect("the coordinator re-dispatched");
    assert_eq!(next.turn, sent.turn);
}

// ---- stuck_loop: N repetition-loop completions → CancelTurn stamped → Canceled ----

#[rstest::rstest]
#[tokio::test]
async fn stuck_loop_watchdog_cancel_settles_the_live_turn() {
    // Given a stuck-loop watchdog with a two-failure budget.
    let bus = Bus::new().await;
    let cancels = bus.harness.spawn_recorder::<CancelTurn>().await;
    jinn_watchdog::stuck_loop_watchdog_actor::StuckLoopWatchdogActor::spawn(
        bus.harness.system(),
        jinn_watchdog::stuck_loop_watchdog_actor::StuckLoopWatchdogActorDeps {
            services: bus.services.clone(),
            max_failures: 2,
        },
    );
    let sent = bus.in_flight("helloo").await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    // Each loop completion re-opens the turn under a new stream; the
    // coordinator's rule-intercept path resumes it. Publish the second
    // attempt's completion against the live turn.
    bus.publish(completed(
        &sent,
        &bus.session_id,
        StreamCompletedReason::RepetitionLoop,
    ))
    .await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    let [resumed] = await_recorded(&bus.sends, 1, WAIT)
        .await
        .try_into()
        .expect("exactly one resumed request");
    let again = StreamCompleted {
        turn: resumed.turn,
        stream: resumed.stream,
        ..completed(
            &resumed,
            &bus.session_id,
            StreamCompletedReason::RepetitionLoop,
        )
    };
    bus.publish(again).await;

    // Then the watchdog cancels naming the live turn, and the coordinator
    // settles it `Canceled`.
    let [cancel] = await_recorded(&cancels, 1, WAIT)
        .await
        .try_into()
        .expect("the watchdog cancelled");
    assert_eq!(
        cancel.turn, sent.turn,
        "the cancel carries the live turn's token"
    );
    // The loop retries published non-terminal completions; the cancel's is
    // the terminal one.
    let done = await_recorded(&bus.completed, 1, WAIT).await;
    let terminal: Vec<_> = done
        .into_iter()
        .filter(|c| c.outcome.is_terminal())
        .collect::<Vec<_>>();
    let [terminal] =
        <[TurnCompleted; 1]>::try_from(terminal).expect("exactly one terminal completion");
    assert_eq!(terminal.outcome, TurnOutcome::Canceled);
}

// ---- stream_rule: N rule intercepts on the live turn → CancelTurn stamped → Canceled ----

#[rstest::rstest]
#[tokio::test]
async fn stream_rule_watchdog_cancel_settles_the_live_turn() {
    // Given a stream-rule watchdog with a one-intercept budget beside the
    // turn pair, and a turn in flight.
    let bus = Bus::new().await;
    bus.services
        .config
        .put(
            &jinn_preferences_config::schemas::stream_rule_watchdog::StreamRuleWatchdogConfig {
                max_failures: 1,
            },
        )
        .expect("budget set");
    jinn_watchdog::stream_rule_watchdog_actor::StreamRuleWatchdogActor::spawn(
        bus.harness.system(),
        jinn_watchdog::stream_rule_watchdog_actor::StreamRuleWatchdogActorDeps {
            services: bus.services.clone(),
        },
    );
    let cancels = bus.harness.spawn_recorder::<CancelTurn>().await;
    let sent = bus.in_flight("helloo").await;
    tokio::time::sleep(Duration::from_millis(100)).await;

    // When a rule interrupts the stream and the coordinator resumes the
    // turn under a new stream — the sequence the harness produces.
    bus.publish(completed(
        &sent,
        &bus.session_id,
        StreamCompletedReason::RuleIntercept,
    ))
    .await;
    bus.sends.drain();
    let [resumed] = await_recorded(&bus.sends, 1, WAIT)
        .await
        .try_into()
        .expect("exactly one resumed request");
    let again = StreamCompleted {
        turn: resumed.turn,
        stream: resumed.stream,
        ..completed(
            &resumed,
            &bus.session_id,
            StreamCompletedReason::RuleIntercept,
        )
    };
    // When a rule interrupts it again: past the budget.
    bus.publish(again).await;

    // Then the watchdog cancels naming the live turn, and the coordinator
    // settles it `Canceled`.
    let [cancel] = await_recorded(&cancels, 1, WAIT)
        .await
        .try_into()
        .expect("the watchdog cancelled");
    assert_eq!(
        cancel.turn, sent.turn,
        "the cancel carries the live turn's token"
    );
    let done = await_recorded(&bus.completed, 1, WAIT).await;
    let terminal: Vec<_> = done
        .into_iter()
        .filter(|c| c.outcome.is_terminal())
        .collect();
    let [terminal] =
        <[TurnCompleted; 1]>::try_from(terminal).expect("exactly one terminal completion");
    assert_eq!(terminal.outcome, TurnOutcome::Canceled);
}

// ---- repeat / fuzzy: the same call completed N times on one turn → CancelTurn ----

/// Drives one full repeat round so the watchdog's basis is set: the call
/// completes once. The next identical completion is the repeat.
async fn one_repeat_round(bus: &Bus, sent: &SendToLlmProvider, call: &str) -> SendToLlmProvider {
    let mut done = tool_failed(sent.turn, &bus.session_id, call);
    done.result.success = true;
    done.result.content = "ok".into();
    bus.publish(done).await;
    bus.sends.drain();
    let [next] = await_recorded(&bus.sends, 1, WAIT)
        .await
        .try_into()
        .expect("the loop continued");
    let mut ask = completed(&next, &bus.session_id, StreamCompletedReason::ToolUse);
    ask.tool_calls = Some(vec![jinn_core_types::ToolCall::new(
        ToolCallId::new(call),
        "read_file".to_owned(),
        "{}".to_owned(),
    )]);
    ask.assistant_content = None;
    bus.publish(ask).await;
    bus.publish(calls_dispatched(&next, &bus.session_id, call))
        .await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    next
}

#[rstest::rstest]
#[tokio::test]
async fn repeat_tool_call_watchdog_cancel_settles_the_live_turn() {
    // Given a repeat-tool-call watchdog with a one-repeat budget, and a
    // turn whose first round completes a call.
    let bus = Bus::new().await;
    bus.services
        .config
        .put(&jinn_preferences_config::schemas::repeat_tool_call_watchdog::RepeatToolCallWatchdogConfig {
            max_repeats: 1,
        })
        .expect("budget set");
    let cancels = bus.harness.spawn_recorder::<CancelTurn>().await;
    jinn_watchdog::repeat_tool_call_watchdog_actor::RepeatToolCallWatchdogActor::spawn(
        bus.harness.system(),
        jinn_watchdog::repeat_tool_call_watchdog_actor::RepeatToolCallWatchdogActorDeps {
            services: bus.services.clone(),
            state: bus.state.clone(),
        },
    );
    let sent = turn_with_open_call(&bus, "same-call").await;
    let next = one_repeat_round(&bus, &sent, "same-call").await;

    // When the model re-asks the same call and it completes the same way:
    // the first repeat nudges (a marker in history), and only a repeat
    // after the nudge is visible cancels — the watchdog's two-strike policy.
    let mut again = tool_failed(next.turn, &bus.session_id, "same-call");
    again.result.success = true;
    again.result.content = "ok".to_owned();
    bus.publish(again).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    let [third] = await_recorded(&bus.sends, 1, WAIT)
        .await
        .try_into()
        .expect("the loop continued past the nudge");
    let mut ask = completed(&third, &bus.session_id, StreamCompletedReason::ToolUse);
    ask.tool_calls = Some(vec![jinn_core_types::ToolCall::new(
        ToolCallId::new("same-call"),
        "read_file".to_owned(),
        "{}".to_owned(),
    )]);
    ask.assistant_content = None;
    bus.publish(ask).await;
    bus.publish(calls_dispatched(&third, &bus.session_id, "same-call"))
        .await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    let mut thrice = tool_failed(third.turn, &bus.session_id, "same-call");
    thrice.result.success = true;
    thrice.result.content = "ok".to_owned();
    bus.publish(thrice).await;

    // Then the watchdog cancels naming the live turn, and the coordinator
    // settles it `Canceled`.
    let [cancel] = await_recorded(&cancels, 1, WAIT)
        .await
        .try_into()
        .expect("the watchdog cancelled");
    assert_eq!(cancel.turn, sent.turn);
    let done = await_recorded(&bus.completed, 1, WAIT).await;
    let terminal: Vec<_> = done
        .into_iter()
        .filter(|c| c.outcome.is_terminal())
        .collect();
    let [terminal] =
        <[TurnCompleted; 1]>::try_from(terminal).expect("exactly one terminal completion");
    assert_eq!(terminal.outcome, TurnOutcome::Canceled);
}

// ---- fuzzy: near-identical calls completed N times on one turn → CancelTurn ----

#[rstest::rstest]
#[tokio::test]
async fn fuzzy_tool_call_watchdog_cancel_settles_the_live_turn() {
    // Given a fuzzy-call watchdog with a one-repeat budget, and a turn
    // whose first round completes a call.
    let bus = Bus::new().await;
    bus.services
        .config
        .put(&jinn_preferences_config::schemas::fuzzy_tool_call_watchdog::FuzzyToolCallWatchdogConfig {
            max_repeats: 1,
            similarity: 0.85,
            max_argument_chars: 120,
        })
        .expect("budget set");
    let cancels = bus.harness.spawn_recorder::<CancelTurn>().await;
    jinn_watchdog::fuzzy_tool_call_watchdog_actor::FuzzyToolCallWatchdogActor::spawn(
        bus.harness.system(),
        jinn_watchdog::fuzzy_tool_call_watchdog_actor::FuzzyToolCallWatchdogActorDeps {
            services: bus.services.clone(),
            state: bus.state.clone(),
        },
    );
    let sent = turn_with_open_call(&bus, "fuzzy-call").await;
    let next = one_repeat_round(&bus, &sent, "fuzzy-call").await;

    // When the model re-asks a near-identical call and it completes the
    // same way: nudge first, then — once the nudge is visible — cancel.
    let mut again = tool_failed(next.turn, &bus.session_id, "fuzzy-call");
    again.result.success = true;
    again.result.content = "ok".to_owned();
    bus.publish(again).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    let [third] = await_recorded(&bus.sends, 1, WAIT)
        .await
        .try_into()
        .expect("the loop continued past the nudge");
    let mut ask = completed(&third, &bus.session_id, StreamCompletedReason::ToolUse);
    ask.tool_calls = Some(vec![jinn_core_types::ToolCall::new(
        ToolCallId::new("fuzzy-call"),
        "read_file".to_owned(),
        "{}".to_owned(),
    )]);
    ask.assistant_content = None;
    bus.publish(ask).await;
    bus.publish(calls_dispatched(&third, &bus.session_id, "fuzzy-call"))
        .await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    let mut thrice = tool_failed(third.turn, &bus.session_id, "fuzzy-call");
    thrice.result.success = true;
    thrice.result.content = "ok".to_owned();
    bus.publish(thrice).await;

    // Then the watchdog cancels naming the live turn, and the coordinator
    // settles it `Canceled`.
    let [cancel] = await_recorded(&cancels, 1, WAIT)
        .await
        .try_into()
        .expect("the watchdog cancelled");
    assert_eq!(cancel.turn, sent.turn);
    let done = await_recorded(&bus.completed, 1, WAIT).await;
    let terminal: Vec<_> = done
        .into_iter()
        .filter(|c| c.outcome.is_terminal())
        .collect();
    let [terminal] =
        <[TurnCompleted; 1]>::try_from(terminal).expect("exactly one terminal completion");
    assert_eq!(terminal.outcome, TurnOutcome::Canceled);
}
