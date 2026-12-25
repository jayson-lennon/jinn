//! Tests for the continuation gate: fire shape, where the triggering
//! request lands, clear invariants, re-fire guard, and precedence over the
//! handoff gate.

#![allow(
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "test code"
)]

use crate::session_actor::SessionPersistenceActor;
use crate::session_actor::handlers::handoff_dispatch::HandoffBoundary;
use jinn_context_assembly_msg::ContextOverrideChanged;
use jinn_core_types::ChangeSource;
use jinn_core_types::ChatEntry;
use jinn_core_types::ContextOverride;
use jinn_core_types::PinPosition;
use jinn_kernel::common::app_state::AppState;
use jinn_kernel::protocol::ChatEntryKind;
use jinn_preferences_config::schemas::ContinuationConfig;
use jinn_preferences_config::schemas::HandoffCompactionConfig;

/// Builds a recording-bus actor with `strategy = "continuation"` and the
/// given work-token trigger; the handoff section is given a trigger only
/// when asked, and is never the strategy in these tests.
async fn continuation_actor(
    trigger: usize,
    handoff_trigger: Option<usize>,
) -> (
    SessionPersistenceActor,
    jinn_kernel::common::services::BusAudit,
) {
    let (bus, audit) = jinn_kernel::common::services::BusService::new_recording();
    let services = jinn_kernel::common::services::Services::new_fake_with_bus(bus.clone()).await;
    services
        .config
        .put(&jinn_preferences_config::schemas::ContextCurationConfig {
            strategy: jinn_preferences_config::schemas::ContextCurationStrategy::Continuation,
        })
        .expect("test config update");
    services
        .config
        .put(&ContinuationConfig {
            workset_trigger_tokens: Some(trigger),
        })
        .expect("test config update");
    if let Some(handoff_trigger) = handoff_trigger {
        services
            .config
            .put(&HandoffCompactionConfig {
                workset_trigger_tokens: Some(handoff_trigger),
            })
            .expect("test config update");
    }
    crate::session_actor::helpers::ensure_context_assembly(&services.trouper_system);
    (actor_with_services(services), audit)
}

/// A recording-bus actor over already-configured `services`: the same
/// state, ledger, and hook runner every gate test uses.
fn actor_with_services(
    services: jinn_kernel::common::services::Services,
) -> SessionPersistenceActor {
    let state = jinn_kernel::common::state::State::new(AppState::default_with_scope_focus());
    {
        let session_id = state.read().session.active_session_id().clone();
        let _ = services.turn_ledger.mint(
            &session_id,
            jinn_kernel::common::turn_ledger::MintKind::FreshTurn,
        );
    }
    SessionPersistenceActor {
        state,
        services,
        counter: jinn_llm_support::token_estimator::TiktokenCounter::o200k_base(),
        token_cache: jinn_token_count_msg::HistoryWorkerChatEntryTokenCache::default(),
        image_converter: crate::session_actor::helpers::test_image_converter(),
        handoff_prompt: "recap prompt".to_owned(),
        holds: crate::session_actor::hooks::Holds::default(),
        hook_runner: std::sync::Arc::new(crate::session_actor::hooks::ProcessHookRunner::new(
            "bash".to_owned(),
        )),
    }
}

fn set_context_size(
    actor: &SessionPersistenceActor,
    session_id: &jinn_core_types::SessionId,
    size: u32,
) {
    actor.state.with_session(|view| {
        view.session
            .map()
            .get_or_create(session_id)
            .set_context_sizes(size, 0);
    });
}

/// Two plain entries around a top pin — the shape every test clears.
fn seed_history(actor: &SessionPersistenceActor, session_id: &jinn_core_types::SessionId) {
    let mut pinned = ChatEntry::user("pinned constraint");
    pinned.pin_position = Some(PinPosition::Top);
    actor.state.with_session(|view| {
        let session = view.session.map().get_or_create(session_id);
        session.push_entry(ChatEntry::user("first question"));
        session.push_entry(pinned);
        session.push_entry(ChatEntry::assistant("an answer"));
    });
}

#[rstest::rstest]
#[tokio::test]
async fn fire_pushes_marker_sets_flag_and_lands_the_replaced_request_after_it() {
    // Given a continuation-enabled actor past its trigger.
    let (actor, _audit) = continuation_actor(600, None).await;
    let session_id = actor.state.read().session.active_session_id().clone();
    seed_history(&actor, &session_id);
    set_context_size(&actor, &session_id, 700);
    let ask = ChatEntry::user("the pending ask");

    // When the gate runs at an idle-direct boundary with that request to land.
    let marker = actor
        .continuation_marker_if_gated(&session_id, HandoffBoundary::IdleDirect, Some(ask.clone()))
        .await;

    // Then a marker came back, the flag is set, the request is in history
    // directly after the marker, the queue is empty, and the loop-owed flag
    // is not — this is not mid-loop.
    let marker = marker.expect("gate should fire");
    assert!(matches!(marker.kind, ChatEntryKind::Continuation { .. }));
    let state = actor.state.read();
    let session = state.session(&session_id);
    assert!(session.is_continuation_pending());
    assert!(!session.continuation_loop_owed());
    let history = session.history();
    assert_eq!(history.last().map(|e| e.id.clone()), Some(ask.id.clone()));
    assert_eq!(
        history.iter().rev().nth(1).map(|e| e.id.clone()),
        Some(marker.id.clone()),
        "the marker sits directly before the landed request"
    );
    assert_eq!(session.queue_len(), 0, "nothing waits at the queue front");
}

#[rstest::rstest]
#[tokio::test]
async fn a_fire_leaves_the_progress_guard_armed_under_the_landed_request() {
    // Given a fire at an idle-direct boundary that landed a user request.
    let (actor, _audit) = continuation_actor(600, None).await;
    let session_id = actor.state.read().session.active_session_id().clone();
    seed_history(&actor, &session_id);
    set_context_size(&actor, &session_id, 700);
    let _ = actor
        .continuation_marker_if_gated(
            &session_id,
            HandoffBoundary::IdleDirect,
            Some(ChatEntry::user("the pending ask")),
        )
        .await
        .expect("gate should fire");

    // When the prompt's turn has settled (the pending flag cleared) and an
    // honest recalc still reads past the trigger.
    actor.state.with_session(|view| {
        let session = view.session.map().get_or_create(&session_id);
        session.end_continuation();
        session.set_context_sizes(900, 0);
    });

    // Then the gate refuses — the landed request is the work the clear was
    // made for, not new work since it, so it must not re-arm the fire line.
    let refired = actor
        .continuation_marker_if_gated(&session_id, HandoffBoundary::IdleDirect, None)
        .await
        .is_some();
    assert!(!refired, "the landed request must not re-arm the gate");
}

#[rstest::rstest]
#[tokio::test]
async fn a_landed_request_is_in_context_with_the_marker() {
    // Given a fire at an idle-direct boundary that landed a user request.
    let (actor, _audit) = continuation_actor(600, None).await;
    let session_id = actor.state.read().session.active_session_id().clone();
    seed_history(&actor, &session_id);
    set_context_size(&actor, &session_id, 700);
    let ask = ChatEntry::user("the pending ask");

    // When the gate runs.
    let _ = actor
        .continuation_marker_if_gated(&session_id, HandoffBoundary::IdleDirect, Some(ask.clone()))
        .await
        .expect("gate should fire");

    // Then the landed request is in context — the clear ran before it
    // landed, so it is not among the entries the clear excluded.
    let state = actor.state.read();
    let landed = state
        .session(&session_id)
        .history()
        .iter()
        .find(|e| e.id == ask.id)
        .expect("the request landed");
    assert!(landed.is_in_context());
}

#[rstest::rstest]
#[tokio::test]
async fn fire_leaves_only_the_pin_in_context_and_appends_the_marker() {
    // Given a fire over three seeded entries.
    let (actor, _audit) = continuation_actor(600, None).await;
    let session_id = actor.state.read().session.active_session_id().clone();
    seed_history(&actor, &session_id);
    let before: Vec<_> = actor
        .state
        .read()
        .session(&session_id)
        .history()
        .iter()
        .map(|e| e.id.clone())
        .collect();
    set_context_size(&actor, &session_id, 700);

    // When the gate runs.
    let marker = actor
        .continuation_marker_if_gated(&session_id, HandoffBoundary::IdleDirect, None)
        .await
        .expect("gate should fire");

    // Then nothing was removed, the marker is appended, and exactly the
    // pin and the marker are in context.
    let state = actor.state.read();
    let history = state.session(&session_id).history();
    assert_eq!(history.len(), before.len() + 1);
    assert_eq!(
        history[..before.len()]
            .iter()
            .map(|e| e.id.clone())
            .collect::<Vec<_>>(),
        before
    );
    assert_eq!(
        history.last().map(|e| e.id.clone()),
        Some(marker.id.clone())
    );
    let in_context: Vec<_> = history.iter().filter(|e| e.is_in_context()).collect();
    assert_eq!(in_context.len(), 2, "the pin and the marker");
    assert!(in_context[0].is_pinned());
    assert_eq!(in_context[1].id, marker.id);
}

#[rstest::rstest]
#[tokio::test]
async fn fire_excludes_under_the_continuation_worker() {
    // Given a fire over three seeded entries.
    let (actor, _audit) = continuation_actor(600, None).await;
    let session_id = actor.state.read().session.active_session_id().clone();
    seed_history(&actor, &session_id);
    set_context_size(&actor, &session_id, 700);
    let marker = actor
        .continuation_marker_if_gated(&session_id, HandoffBoundary::IdleDirect, None)
        .await
        .expect("gate should fire");

    // When reading each cleared entry's override and its latest change.
    let state = actor.state.read();
    let cleared: Vec<_> = state
        .session(&session_id)
        .history()
        .iter()
        .filter(|e| !e.is_pinned() && e.id != marker.id)
        .collect();

    // Then every one is excluded, and the exclude is worker-sourced —
    // the pin > user > worker precedence depends on it.
    assert_eq!(cleared.len(), 2);
    for entry in cleared {
        assert_eq!(entry.context_override(), ContextOverride::ForcedExclude);
        assert!(
            entry.context_history.iter().any(|event| matches!(
                &event.source,
                ChangeSource::Worker { name } if name == "continuation"
            )),
            "the exclude is worker-sourced"
        );
    }
}

#[rstest::rstest]
#[tokio::test]
async fn fire_invalidates_the_cached_size() {
    // Given a fire whose pre-clear size pair was 700/0.
    let (actor, _audit) = continuation_actor(600, None).await;
    let session_id = actor.state.read().session.active_session_id().clone();
    seed_history(&actor, &session_id);
    set_context_size(&actor, &session_id, 700);
    let _ = actor
        .continuation_marker_if_gated(&session_id, HandoffBoundary::IdleDirect, None)
        .await
        .expect("gate should fire");

    // When the size pair is read after the clear.
    // Then it is gone — the gate reads no work size until an honest recalc.
    assert_eq!(actor.state.read().session(&session_id).work_size(), None);
}

#[rstest::rstest]
#[tokio::test]
async fn fire_excludes_a_user_force_included_entry_but_keeps_a_pin() {
    // Given a loop the user force-included with `x` (a soft pin), a pinned
    // entry, and one plain entry — the shape of a session where `x` restored
    // a cancelled call a day before the clear.
    let (actor, _audit) = continuation_actor(600, None).await;
    let session_id = actor.state.read().session.active_session_id().clone();
    let (soft_id, pin_id, plain_id) = actor.state.with_session(|view| {
        let session = view.session.map().get_or_create(&session_id);
        session.push_entry(ChatEntry::user("run the batch"));
        let soft =
            ChatEntry::user("restored by x").with_context_override(ContextOverride::ForcedInclude);
        let pin = ChatEntry::user("pinned constraint").with_pin(PinPosition::Top);
        let plain = ChatEntry::assistant("an answer");
        let ids = (soft.id.clone(), pin.id.clone(), plain.id.clone());
        session.push_entry(soft);
        session.push_entry(pin);
        session.push_entry(plain);
        ids
    });
    set_context_size(&actor, &session_id, 700);

    // When the gate fires.
    let _ = actor
        .continuation_marker_if_gated(&session_id, HandoffBoundary::IdleDirect, None)
        .await
        .expect("gate should fire");

    // Then the soft pin and the plain entry are out of context, the pin stays.
    let history = actor.state.read().session(&session_id).history().to_vec();
    let by_id = |id: &jinn_core_types::ChatEntryId| {
        history
            .iter()
            .find(|e| e.id == *id)
            .map(ChatEntry::is_in_context)
    };
    assert_eq!(by_id(&soft_id), Some(false), "the soft pin is cleared");
    assert_eq!(by_id(&pin_id), Some(true), "the pin survives");
    assert_eq!(by_id(&plain_id), Some(false));
}

#[rstest::rstest]
#[tokio::test]
async fn gate_passes_below_the_trigger() {
    // Given a session reading 300 tokens against a 600-token trigger.
    let (actor, _audit) = continuation_actor(600, None).await;
    let session_id = actor.state.read().session.active_session_id().clone();
    seed_history(&actor, &session_id);
    set_context_size(&actor, &session_id, 300);

    // When the gate runs.
    let fired = actor
        .continuation_marker_if_gated(&session_id, HandoffBoundary::IdleDirect, None)
        .await
        .is_some();

    // Then nothing happened.
    assert!(!fired);
    let state = actor.state.read();
    let session = state.session(&session_id);
    assert!(!session.is_continuation_pending());
    assert_eq!(session.history().len(), 3);
    assert!(session.history().iter().all(ChatEntry::is_in_context));
}

#[rstest::rstest]
#[tokio::test]
async fn gate_passes_when_the_strategy_selects_handoff() {
    // Given a handoff-selected config whose continuation section carries a
    // trigger the work size far exceeds — inert, because unselected.
    let (actor, _audit) = continuation_actor(600, None).await;
    let session_id = actor.state.read().session.active_session_id().clone();
    actor
        .services
        .config
        .put(&jinn_preferences_config::schemas::ContextCurationConfig {
            strategy: jinn_preferences_config::schemas::ContextCurationStrategy::HandoffCompaction,
        })
        .expect("test config update");
    set_context_size(&actor, &session_id, 9_000);

    // When the gate runs.
    let fired = actor
        .continuation_marker_if_gated(&session_id, HandoffBoundary::IdleDirect, None)
        .await
        .is_some();

    // Then it passes — an unselected section observes nothing.
    assert!(!fired);
}

#[rstest::rstest]
#[tokio::test]
async fn gate_passes_when_the_selected_section_has_no_trigger() {
    // Given a continuation-selected config whose continuation section
    // never had its fire line set, and a session far past any number.
    let (actor, _audit) = continuation_actor(600, None).await;
    let session_id = actor.state.read().session.active_session_id().clone();
    actor
        .services
        .config
        .put(&ContinuationConfig {
            workset_trigger_tokens: None,
        })
        .expect("test config update");
    set_context_size(&actor, &session_id, 9_000);

    // When the gate runs.
    let fired = actor
        .continuation_marker_if_gated(&session_id, HandoffBoundary::IdleDirect, None)
        .await
        .is_some();

    // Then it passes — the gate never fires unbounded.
    assert!(!fired);
}

#[rstest::rstest]
#[tokio::test]
async fn gate_refuses_a_second_fire_until_new_user_work_arrives() {
    // Given one fire, then an honest recalc that still reads past the trigger.
    let (actor, _audit) = continuation_actor(600, None).await;
    let session_id = actor.state.read().session.active_session_id().clone();
    seed_history(&actor, &session_id);
    set_context_size(&actor, &session_id, 700);
    let _ = actor
        .continuation_marker_if_gated(&session_id, HandoffBoundary::IdleDirect, None)
        .await
        .expect("first fire");
    actor.state.with_session(|view| {
        let session = view.session.map().get_or_create(&session_id);
        session.end_continuation();
        session.set_context_sizes(900, 0);
    });

    // When the gate runs again with no User or Intersession entry between.
    let refired = actor
        .continuation_marker_if_gated(&session_id, HandoffBoundary::IdleDirect, None)
        .await
        .is_some();

    // Then it refuses — a clear with nothing new would loop on the marker.
    assert!(!refired);
}

#[rstest::rstest]
#[tokio::test]
async fn a_user_entry_since_the_fire_re_arms_the_gate() {
    // Given one fire, a recalc past the trigger, and then a new user entry.
    let (actor, _audit) = continuation_actor(600, None).await;
    let session_id = actor.state.read().session.active_session_id().clone();
    seed_history(&actor, &session_id);
    set_context_size(&actor, &session_id, 700);
    let _ = actor
        .continuation_marker_if_gated(&session_id, HandoffBoundary::IdleDirect, None)
        .await
        .expect("first fire");
    actor.state.with_session(|view| {
        let session = view.session.map().get_or_create(&session_id);
        session.end_continuation();
        session.push_entry(ChatEntry::user("and another thing"));
        session.set_context_sizes(900, 0);
    });

    // When the gate runs.
    let fired = actor
        .continuation_marker_if_gated(&session_id, HandoffBoundary::IdleDirect, None)
        .await
        .is_some();

    // Then it fires again — the new user work is what makes a clear meaningful.
    assert!(fired);
}

#[rstest::rstest]
#[tokio::test]
async fn under_continuation_the_handoff_section_is_inert_whatever_its_trigger() {
    // Given a continuation-selected config whose handoff section carries a
    // trigger the work size passes — a section the gate must never read.
    let (actor, _audit) = continuation_actor(600, Some(600)).await;
    let session_id = actor.state.read().session.active_session_id().clone();
    seed_history(&actor, &session_id);
    set_context_size(&actor, &session_id, 700);

    // When the handoff gate runs.
    let nudge = actor.handoff_nudge_if_gated(&session_id, HandoffBoundary::IdleDirect, None);

    // Then it never fires: no nudge, no flag, no entry — the strategy is
    // not handoff, so the section's trigger does not exist to the gate.
    assert!(nudge.is_none(), "an unselected handoff must not fire");
    let state = actor.state.read();
    let session = state.session(&session_id);
    assert!(!session.is_handoff_pending());
    assert!(
        session
            .history()
            .iter()
            .all(|e| !matches!(e.kind, ChatEntryKind::RuleInterrupt { .. })),
        "no handoff nudge was pushed"
    );
}

#[rstest::rstest]
#[tokio::test]
async fn under_handoff_the_continuation_section_is_inert_whatever_its_trigger() {
    // Given a handoff-selected config whose continuation section carries a
    // trigger the work size passes — a section the gate must never read.
    let (bus, _audit) = jinn_kernel::common::services::BusService::new_recording();
    let services = jinn_kernel::common::services::Services::new_fake_with_bus(bus.clone()).await;
    services
        .config
        .put(&jinn_preferences_config::schemas::ContextCurationConfig {
            strategy: jinn_preferences_config::schemas::ContextCurationStrategy::HandoffCompaction,
        })
        .expect("test config update");
    services
        .config
        .put(&HandoffCompactionConfig {
            workset_trigger_tokens: Some(600),
        })
        .expect("test config update");
    services
        .config
        .put(&ContinuationConfig {
            workset_trigger_tokens: Some(600),
        })
        .expect("test config update");
    crate::session_actor::helpers::ensure_context_assembly(&services.trouper_system);
    let actor = actor_with_services(services);
    let session_id = actor.state.read().session.active_session_id().clone();
    seed_history(&actor, &session_id);
    set_context_size(&actor, &session_id, 700);

    // When the continuation gate runs.
    let marker = actor
        .continuation_marker_if_gated(&session_id, HandoffBoundary::IdleDirect, None)
        .await;

    // Then it never fires — and the handoff's own gate still does, so the
    // pass is the selector's doing and not a broken fixture.
    assert!(marker.is_none(), "an unselected continuation must not fire");
    let nudge = actor.handoff_nudge_if_gated(&session_id, HandoffBoundary::IdleDirect, None);
    assert!(
        nudge.is_some(),
        "the selected handoff must fire on the same inputs"
    );
}

#[rstest::rstest]
#[tokio::test]
async fn mid_loop_fire_records_the_owed_continuation_and_holds_nothing() {
    // Given a fire at a mid-loop boundary.
    let (actor, _audit) = continuation_actor(600, None).await;
    let session_id = actor.state.read().session.active_session_id().clone();
    seed_history(&actor, &session_id);
    set_context_size(&actor, &session_id, 700);

    // When the gate runs mid-loop with nothing held.
    let marker = actor
        .continuation_marker_if_gated(&session_id, HandoffBoundary::MidLoop, None)
        .await;

    // Then the loop-owed flag is set and the queue is untouched — this
    // continuation itself is the dispatch that follows.
    assert!(marker.is_some());
    let state = actor.state.read();
    let session = state.session(&session_id);
    assert!(session.is_continuation_pending());
    assert!(session.continuation_loop_owed());
    assert_eq!(session.queue_len(), 0);
}

#[rstest::rstest]
#[tokio::test]
async fn a_pending_continuation_passes_its_own_gate() {
    // Given a fire already in flight and a size still far past the trigger.
    let (actor, _audit) = continuation_actor(600, None).await;
    let session_id = actor.state.read().session.active_session_id().clone();
    seed_history(&actor, &session_id);
    set_context_size(&actor, &session_id, 700);
    let _ = actor
        .continuation_marker_if_gated(&session_id, HandoffBoundary::IdleDirect, None)
        .await
        .expect("first fire");
    set_context_size(&actor, &session_id, 9_000);

    // When the gate runs again while pending.
    let refired = actor
        .continuation_marker_if_gated(&session_id, HandoffBoundary::IdleDirect, None)
        .await
        .is_some();

    // Then the prompt's own dispatch does not re-trigger the gate, and
    // exactly one marker exists.
    assert!(!refired);
    assert_eq!(
        actor
            .state
            .read()
            .session(&session_id)
            .history()
            .iter()
            .filter(|e| matches!(e.kind, ChatEntryKind::Continuation { .. }))
            .count(),
        1
    );
}

#[rstest::rstest]
#[tokio::test]
async fn fire_announces_every_cleared_entry_on_the_bus() {
    // Given a fire over two plain entries and one pin.
    let (actor, audit) = continuation_actor(600, None).await;
    let session_id = actor.state.read().session.active_session_id().clone();
    seed_history(&actor, &session_id);
    set_context_size(&actor, &session_id, 700);

    // When the gate runs.
    let _ = actor
        .continuation_marker_if_gated(&session_id, HandoffBoundary::IdleDirect, None)
        .await
        .expect("gate should fire");

    // Then one override-changed event per cleared entry was published —
    // the pin is not announced, because it did not change.
    assert_eq!(audit.of_type::<ContextOverrideChanged>().len(), 2);
}

#[rstest::rstest]
#[tokio::test]
async fn marker_names_how_many_entries_the_clear_took() {
    // Given a fire over two plain entries and one pin.
    let (actor, _audit) = continuation_actor(600, None).await;
    let session_id = actor.state.read().session.active_session_id().clone();
    seed_history(&actor, &session_id);
    set_context_size(&actor, &session_id, 700);

    // When the gate runs.
    let marker = actor
        .continuation_marker_if_gated(&session_id, HandoffBoundary::IdleDirect, None)
        .await
        .expect("gate should fire");

    // Then the marker's count is the number actually excluded.
    let ChatEntryKind::Continuation {
        entries_excluded, ..
    } = marker.kind
    else {
        panic!("expected a continuation marker");
    };
    assert_eq!(entries_excluded, 2);
}

/// Counts the `Continuation` entries in the session's history.
fn continuation_count(
    actor: &SessionPersistenceActor,
    session_id: &jinn_core_types::SessionId,
) -> usize {
    actor
        .state
        .read()
        .session(session_id)
        .history()
        .iter()
        .filter(|e| matches!(e.kind, ChatEntryKind::Continuation { .. }))
        .count()
}

#[rstest::rstest]
#[tokio::test]
async fn idle_direct_fire_through_enqueue_leaves_exactly_one_marker_in_history() {
    // Given a continuation-enabled actor past its trigger.
    let (actor, _audit) = continuation_actor(600, None).await;
    let session_id = actor.state.read().session.active_session_id().clone();
    seed_history(&actor, &session_id);
    set_context_size(&actor, &session_id, 700);

    // When a user message is enqueued on the idle session and the gate
    // fires in its place.
    actor
        .handle_enqueue_user_message(&jinn_chat_input_msg::EnqueueUserMessage {
            session_id: session_id.clone(),
            entry: ChatEntry::user("the ask"),
            human_typed: true,
        })
        .await;

    // Then exactly one continuation marker is in history — the one the
    // gate pushed — and no entry id appears twice.
    let state = actor.state.read();
    let session = state.session(&session_id);
    let markers = session
        .history()
        .iter()
        .filter(|e| matches!(e.kind, ChatEntryKind::Continuation { .. }))
        .count();
    assert_eq!(markers, 1, "the idle caller must not re-push the marker");
    let ids: std::collections::HashSet<_> = session.history().iter().map(|e| &e.id).collect();
    assert_eq!(
        ids.len(),
        session.history().len(),
        "every entry id appears once"
    );
}

#[rstest::rstest]
#[tokio::test]
async fn idle_direct_fire_lands_the_message_directly_after_the_marker() {
    // Given a continuation-enabled actor past its trigger.
    let (actor, _audit) = continuation_actor(600, None).await;
    let session_id = actor.state.read().session.active_session_id().clone();
    seed_history(&actor, &session_id);
    set_context_size(&actor, &session_id, 700);

    // When a user message is enqueued on the idle session and the gate
    // fires in its place.
    actor
        .handle_enqueue_user_message(&jinn_chat_input_msg::EnqueueUserMessage {
            session_id: session_id.clone(),
            entry: ChatEntry::user("the ask"),
            human_typed: true,
        })
        .await;

    // Then the transcript ends marker, message: the message is the history
    // entry directly after the Context cleared marker, with nothing between.
    let history = actor.state.read().session(&session_id).history().to_vec();
    let continuation = history
        .iter()
        .rposition(|e| matches!(e.kind, ChatEntryKind::Continuation { .. }))
        .expect("continuation marker");
    let message = history
        .iter()
        .rposition(
            |e| matches!(&e.kind, ChatEntryKind::User { display, .. } if display == "the ask"),
        )
        .expect("the landed message");
    assert_eq!(message, continuation + 1);
    assert_eq!(message, history.len() - 1, "nothing follows the message");
}

#[rstest::rstest]
#[tokio::test]
async fn idle_direct_fire_parks_nothing_in_the_turn_queue() {
    // Given a continuation-enabled actor past its trigger.
    let (actor, _audit) = continuation_actor(600, None).await;
    let session_id = actor.state.read().session.active_session_id().clone();
    seed_history(&actor, &session_id);
    set_context_size(&actor, &session_id, 700);

    // When a user message is enqueued on the idle session and the gate
    // fires in its place.
    actor
        .handle_enqueue_user_message(&jinn_chat_input_msg::EnqueueUserMessage {
            session_id: session_id.clone(),
            entry: ChatEntry::user("the ask"),
            human_typed: true,
        })
        .await;

    // Then the turn queue is empty — the message landed in history, so no
    // second dispatch of it can follow the continuation's turn.
    assert_eq!(
        actor.state.read().session(&session_id).queue_len(),
        0,
        "the triggering message must not wait in the turn queue"
    );
}

#[rstest::rstest]
#[tokio::test]
async fn idle_direct_fire_publishes_exactly_one_dispatch() {
    // Given a continuation-enabled actor past its trigger.
    let (actor, audit) = continuation_actor(600, None).await;
    let session_id = actor.state.read().session.active_session_id().clone();
    seed_history(&actor, &session_id);
    set_context_size(&actor, &session_id, 700);

    // When a user message is enqueued on the idle session and the gate
    // fires in its place.
    actor
        .handle_enqueue_user_message(&jinn_chat_input_msg::EnqueueUserMessage {
            session_id: session_id.clone(),
            entry: ChatEntry::user("the ask"),
            human_typed: true,
        })
        .await;

    // Then one turn was handed off — the continuation's, with the message
    // riding in its request rather than as a dispatch of its own.
    assert_eq!(
        audit
            .of_type::<jinn_turn_dispatch_msg::DispatchTurn>()
            .len(),
        1
    );
}

#[rstest::rstest]
#[tokio::test]
async fn idle_direct_fire_announces_the_landed_message_once() {
    // Given a continuation-enabled actor past its trigger.
    let (actor, audit) = continuation_actor(600, None).await;
    let session_id = actor.state.read().session.active_session_id().clone();
    seed_history(&actor, &session_id);
    set_context_size(&actor, &session_id, 700);

    // When a user message is enqueued on the idle session and the gate
    // fires in its place.
    actor
        .handle_enqueue_user_message(&jinn_chat_input_msg::EnqueueUserMessage {
            session_id: session_id.clone(),
            entry: ChatEntry::user("the ask"),
            human_typed: true,
        })
        .await;

    // Then exactly one ChatEntrySubmitted carried the marker — the landed
    // message is announced with the history append, never as a dispatch of
    // its own.
    let submitted: Vec<_> = audit
        .of_type::<jinn_chat_input_msg::ChatEntrySubmitted>()
        .into_iter()
        .filter(|event| matches!(event.entry.kind, ChatEntryKind::Continuation { .. }))
        .collect();
    assert_eq!(submitted.len(), 1);
    let user_submits = audit
        .of_type::<jinn_chat_input_msg::ChatEntrySubmitted>()
        .into_iter()
        .filter(|event| matches!(event.entry.kind, ChatEntryKind::User { .. }))
        .count();
    assert_eq!(
        user_submits, 0,
        "the landed message is not a submitted dispatch"
    );
}

#[rstest::rstest]
#[tokio::test]
async fn idle_direct_fire_settles_with_no_second_dispatch_of_the_message() {
    // Given a continuation fire caused by a user message on an idle session.
    let (actor, audit) = continuation_actor(600, None).await;
    let session_id = actor.state.read().session.active_session_id().clone();
    seed_history(&actor, &session_id);
    set_context_size(&actor, &session_id, 700);
    actor
        .handle_enqueue_user_message(&jinn_chat_input_msg::EnqueueUserMessage {
            session_id: session_id.clone(),
            entry: ChatEntry::user("the ask"),
            human_typed: true,
        })
        .await;
    let live = actor
        .services
        .turn_ledger
        .live(&session_id)
        .expect("the continuation's turn is live");

    // When the continuation prompt's stream finishes and the turn settles.
    actor
        .on_stream_completed(&jinn_inference_msg::StreamCompleted {
            model_used: None,
            session_id: session_id.clone(),
            reason: jinn_inference_msg::StreamCompletedReason::Finished,
            assistant_content: Some("Picking up where we left off.".to_owned()),
            tool_calls: None,
            cost: None,
            provider_completion_tokens: None,
            provider_prompt_tokens: None,
            cached_tokens: None,
            thinking_content: None,
            dispatched_at: jiff::Timestamp::now(),
            turn: live.turn,
            stream: live.stream.unwrap_or_default(),
            retryable: false,
        })
        .await;

    // Then the session is Idle, the pending flag is clear, and the turn
    // queue is empty — the idle drain that follows finds nothing to
    // dispatch, so the message rides only in the continuation's request.
    let state = actor.state.read();
    let session = state.session(&session_id);
    assert_eq!(session.phase(), jinn_slices::PhaseView::Idle);
    assert!(!session.is_continuation_pending());
    assert_eq!(session.queue_len(), 0);
    drop(state);
    assert_eq!(
        audit
            .of_type::<jinn_turn_dispatch_msg::DispatchTurn>()
            .len(),
        1,
        "exactly the continuation's dispatch was handed off"
    );
}

#[rstest::rstest]
#[tokio::test]
async fn the_settled_continuation_turn_does_not_re_fire_at_the_next_boundary() {
    // Given a continuation fire whose prompt turn has settled, then an honest
    // recalc that still reads past the trigger.
    let (actor, _audit) = continuation_actor(600, None).await;
    let session_id = actor.state.read().session.active_session_id().clone();
    seed_history(&actor, &session_id);
    set_context_size(&actor, &session_id, 700);
    actor
        .handle_enqueue_user_message(&jinn_chat_input_msg::EnqueueUserMessage {
            session_id: session_id.clone(),
            entry: ChatEntry::user("the ask"),
            human_typed: true,
        })
        .await;
    let live = actor
        .services
        .turn_ledger
        .live(&session_id)
        .expect("the continuation's turn is live");
    actor
        .on_stream_completed(&jinn_inference_msg::StreamCompleted {
            model_used: None,
            session_id: session_id.clone(),
            reason: jinn_inference_msg::StreamCompletedReason::Finished,
            assistant_content: Some("Ready.".to_owned()),
            tool_calls: None,
            cost: None,
            provider_completion_tokens: None,
            provider_prompt_tokens: None,
            cached_tokens: None,
            thinking_content: None,
            dispatched_at: jiff::Timestamp::now(),
            turn: live.turn,
            stream: live.stream.unwrap_or_default(),
            retryable: false,
        })
        .await;
    set_context_size(&actor, &session_id, 900);

    // When a resume is requested — a boundary with no new user work.
    actor
        .handle_enqueue_resume_turn(&jinn_chat_input_msg::EnqueueResumeTurn {
            session_id: session_id.clone(),
        })
        .await;

    // Then no second continuation fired: the marker count is unchanged.
    let markers = actor
        .state
        .read()
        .session(&session_id)
        .history()
        .iter()
        .filter(|e| matches!(e.kind, ChatEntryKind::Continuation { .. }))
        .count();
    assert_eq!(
        markers, 1,
        "a resume with no new user work must not re-fire"
    );
}

#[rstest::rstest]
#[tokio::test]
async fn resume_fire_through_enqueue_leaves_exactly_one_marker_in_history() {
    // Given a continuation-enabled actor past its trigger.
    let (actor, _audit) = continuation_actor(600, None).await;
    let session_id = actor.state.read().session.active_session_id().clone();
    seed_history(&actor, &session_id);
    set_context_size(&actor, &session_id, 700);

    // When a resume is enqueued on the idle session and the gate fires in
    // its place.
    actor
        .handle_enqueue_resume_turn(&jinn_chat_input_msg::EnqueueResumeTurn {
            session_id: session_id.clone(),
        })
        .await;

    // Then exactly one continuation marker is in history.
    assert_eq!(continuation_count(&actor, &session_id), 1);
}

#[rstest::rstest]
#[tokio::test]
async fn resume_fire_parks_nothing_in_the_turn_queue() {
    // Given a continuation-enabled actor past its trigger.
    let (actor, _audit) = continuation_actor(600, None).await;
    let session_id = actor.state.read().session.active_session_id().clone();
    seed_history(&actor, &session_id);
    set_context_size(&actor, &session_id, 700);

    // When a resume is enqueued on the idle session and the gate fires in
    // its place.
    actor
        .handle_enqueue_resume_turn(&jinn_chat_input_msg::EnqueueResumeTurn {
            session_id: session_id.clone(),
        })
        .await;

    // Then the turn queue is empty — the resume marker was never held, so
    // the continuation's turn cannot end in a second dispatch of it.
    assert_eq!(
        actor.state.read().session(&session_id).queue_len(),
        0,
        "a resume marker must not wait in the turn queue"
    );
}

#[rstest::rstest]
#[tokio::test]
async fn resume_fire_publishes_exactly_one_dispatch() {
    // Given a continuation-enabled actor past its trigger.
    let (actor, audit) = continuation_actor(600, None).await;
    let session_id = actor.state.read().session.active_session_id().clone();
    seed_history(&actor, &session_id);
    set_context_size(&actor, &session_id, 700);

    // When a resume is enqueued on the idle session and the gate fires in
    // its place.
    actor
        .handle_enqueue_resume_turn(&jinn_chat_input_msg::EnqueueResumeTurn {
            session_id: session_id.clone(),
        })
        .await;

    // Then one turn was handed off — the continuation's, with no second
    // dispatch waiting behind it.
    assert_eq!(
        audit
            .of_type::<jinn_turn_dispatch_msg::DispatchTurn>()
            .len(),
        1
    );
}

#[rstest::rstest]
#[tokio::test]
async fn resume_marker_lands_in_history_before_the_continuation_marker() {
    // Given a continuation-enabled actor past its trigger.
    let (actor, _audit) = continuation_actor(600, None).await;
    let session_id = actor.state.read().session.active_session_id().clone();
    seed_history(&actor, &session_id);
    set_context_size(&actor, &session_id, 700);

    // When a resume is enqueued on the idle session and the gate fires in
    // its place.
    actor
        .handle_enqueue_resume_turn(&jinn_chat_input_msg::EnqueueResumeTurn {
            session_id: session_id.clone(),
        })
        .await;

    // Then the transcript reads "resumed, then context cleared": the
    // resume marker sits immediately before the continuation marker.
    let history = actor.state.read().session(&session_id).history().to_vec();
    let resume = history
        .iter()
        .rposition(|e| matches!(e.kind, ChatEntryKind::System(_)))
        .expect("resume marker");
    let continuation = history
        .iter()
        .rposition(|e| matches!(e.kind, ChatEntryKind::Continuation { .. }))
        .expect("continuation marker");
    assert_eq!(resume + 1, continuation);
}
