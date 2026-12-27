// Copyright (C) 2026 Jayson Lennon
//
// This program is free software: you can redistribute it and/or modify
// it under the terms of the GNU Affero General Public License as
// published by the Free Software Foundation, either version 3 of the
// License, or (at your option) any later version.
//
// This program is distributed in the hope that it will be useful,
// but WITHOUT ANY WARRANTY; without even the implied warranty of
// MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the
// GNU Affero General Public License for more details.
//
// You should have received a copy of the GNU Affero General Public License
// along with this program.  If not, see <https://www.gnu.org/licenses/>.

//! Queue-actor tests — ported struct-direct from the kernel suite, plus
//! `DispatchTurn` coverage. Each test constructs the actor directly
//! (`Services::new_fake_with_bus` + `BusAudit`), calls the plain handler
//! method, and asserts on state or the recorded bus traffic.
//!
//! Every dispatch asks the phase actor for admission before publishing, so
//! the helpers spawn the real one (`jinn_session_turn::phase_actor`) on the
//! same bus and state — production composition spawns it before any
//! publisher runs.

#![allow(
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::panic,
    reason = "test code"
)]

use super::QueueActor;
use jinn_chat_input_msg::ChatEntrySubmitted;
use jinn_core_types::SessionId;
use jinn_inference_msg::{SendToLlmProvider, StreamOrigin};
use jinn_kernel::common::app_state::AppState;
use jinn_kernel::common::services::Services;
use jinn_kernel::common::services::bus_service::BusAudit;
use jinn_kernel::common::state::State;
use jinn_kernel::common::turn_ledger::MintKind;
use jinn_kernel::protocol::ChatEntry;
use jinn_kernel::{ProviderEntry, ProvidersConfig};
use jinn_session_msg::SessionPhaseChanged;
use jinn_session_msg::SettleUndispatchedTurn;
use jinn_session_store_msg::PersistSession;
use jinn_slices::PhaseView;
use jinn_turn_dispatch_msg::DispatchTurn;
use jinn_turn_dispatch_msg::QueueItem;
use marked_path::MarkedPathAccess as _;

/// The model the endpoint-pin tests configure, as a full provider id.
const PINNED_MODEL: &str = "openrouter/anthropic/claude-sonnet-4";
const OTHER_MODEL: &str = "openrouter/openai/gpt-oss-120b";

async fn create_actor() -> (QueueActor, State, BusAudit) {
    let (bus, audit) = jinn_kernel::BusService::new_recording();
    let services = Services::new_fake_with_bus(bus.clone()).await;
    let _ = jinn_context_assembly::service::ensure_spawned(&services.trouper_system);
    let state = State::new(AppState::default_with_scope_focus());
    // Admission is the ledger — no phase-actor round-trip exists to answer
    // asks. The fused projection publishes the machine edge onto the same
    // bus the audit records.
    (
        QueueActor {
            state: state.clone(),
            services,
        },
        state,
        audit,
    )
}

fn session_id() -> SessionId {
    SessionId::new()
}

/// Mints a live turn generation through the real phase actor — the shape
/// the session actor's dispatch paths produce (enqueue-resume mints
/// `FreshTurn`) before the queue actor's prepared/resume bodies ask to
/// join it. Without this, a `ResumeTurn`/`ToolContinuation` admission is
/// refused under the new policy and the dispatch publishes nothing.
fn mint_live_generation(services: &Services, sid: &SessionId) {
    let minted = services.turn_ledger.mint(sid, MintKind::FreshTurn);
    assert!(
        minted.is_some(),
        "a fresh mint is always admitted on an idle session"
    );
}

// ── SessionPhaseChanged → Idle trigger ────────────────────────────────

#[rstest::rstest]
#[tokio::test]
async fn idle_transition_dispatches_user_message() {
    // Given a session with a queued user message.
    let (actor, state, audit) = create_actor().await;
    let sid = session_id();
    {
        let mut state = state.write();
        let session = state.session_mut_or_create(&sid);
        session.enqueue(QueueItem::UserMessage(Box::new(ChatEntry::user("hello"))));
    }

    // When receiving SessionPhaseChanged → Idle.
    let msg = SessionPhaseChanged {
        session_id: sid.clone(),
        old_phase: PhaseView::Working,
        new_phase: PhaseView::Idle,
        at: jiff::Timestamp::now(),
    };
    actor.handle_session_phase_changed(&msg).await;

    // Then SendToLlmProvider was published.
    let sends: Vec<SendToLlmProvider> = audit.of_type::<SendToLlmProvider>();
    assert_eq!(sends.len(), 1);
    // And ChatEntrySubmitted was published.
    let submitted: Vec<ChatEntrySubmitted> = audit.of_type::<ChatEntrySubmitted>();
    assert_eq!(submitted.len(), 1);
    // And PersistSession was published.
    let persists: Vec<PersistSession> = audit.of_type::<PersistSession>();
    assert_eq!(persists.len(), 1);
}

#[rstest::rstest]
#[tokio::test]
async fn idle_transition_dispatches_tool_continuation() {
    // Given a session with a queued tool continuation.
    let (actor, state, audit) = create_actor().await;
    let sid = session_id();
    {
        let mut state = state.write();
        let session = state.session_mut_or_create(&sid);
        session.enqueue(QueueItem::ToolContinuation);
    }
    mint_live_generation(&actor.services, &sid);

    // When receiving SessionPhaseChanged → Idle.
    let msg = SessionPhaseChanged {
        session_id: sid.clone(),
        old_phase: PhaseView::Working,
        new_phase: PhaseView::Idle,
        at: jiff::Timestamp::now(),
    };
    actor.handle_session_phase_changed(&msg).await;

    // Then SendToLlmProvider was published.
    let sends: Vec<SendToLlmProvider> = audit.of_type::<SendToLlmProvider>();
    assert_eq!(sends.len(), 1);
    // And ChatEntrySubmitted was NOT published (tool continuations don't emit it).
    let submitted: Vec<ChatEntrySubmitted> = audit.of_type::<ChatEntrySubmitted>();
    assert!(submitted.is_empty());
}

#[rstest::rstest]
#[tokio::test]
async fn non_idle_transition_does_nothing() {
    // Given a session with a queued message.
    let (actor, state, audit) = create_actor().await;
    let sid = session_id();
    {
        let mut state = state.write();
        let session = state.session_mut_or_create(&sid);
        session.enqueue(QueueItem::UserMessage(Box::new(ChatEntry::user("hello"))));
    }

    // When receiving SessionPhaseChanged → Sending (not Idle).
    let msg = SessionPhaseChanged {
        session_id: sid.clone(),
        old_phase: PhaseView::Idle,
        new_phase: PhaseView::Working,
        at: jiff::Timestamp::now(),
    };
    actor.handle_session_phase_changed(&msg).await;

    // Then nothing was published.
    assert!(audit.of_type::<SendToLlmProvider>().is_empty());
}

#[rstest::rstest]
#[tokio::test]
async fn idle_transition_with_empty_queue_does_nothing() {
    // Given a session with nothing queued.
    let (actor, _state, audit) = create_actor().await;
    let sid = session_id();

    // When receiving SessionPhaseChanged → Idle.
    let msg = SessionPhaseChanged {
        session_id: sid,
        old_phase: PhaseView::Working,
        new_phase: PhaseView::Idle,
        at: jiff::Timestamp::now(),
    };
    actor.handle_session_phase_changed(&msg).await;

    // Then nothing was published.
    assert!(audit.of_type::<SendToLlmProvider>().is_empty());
}

#[rstest::rstest]
#[tokio::test]
async fn idle_with_empty_queue_and_steering_dispatches_steering() {
    // Given a session with a steering fragment and an empty queue.
    let (actor, state, audit) = create_actor().await;
    let sid = session_id();
    {
        let mut state = state.write();
        let session = state.session_mut_or_create(&sid);
        session.steering_buffer_mut().push_fragment("stay focused");
    }

    // When receiving SessionPhaseChanged -> Idle.
    let msg = SessionPhaseChanged {
        session_id: sid.clone(),
        old_phase: PhaseView::Streaming,
        new_phase: PhaseView::Idle,
        at: jiff::Timestamp::now(),
    };
    actor.handle_session_phase_changed(&msg).await;

    // Then SendToLlmProvider was published.
    let sends: Vec<SendToLlmProvider> = audit.of_type::<SendToLlmProvider>();
    assert_eq!(sends.len(), 1);
    // And the drained steering entry is in history.
    let state = state.read();
    let session = state.session(&sid);
    let has_steering = session.history().iter().any(|e| {
        matches!(
            &e.kind,
            jinn_kernel::protocol::ChatEntryKind::User { expanded, .. } if expanded == "stay focused"
        )
    });
    assert!(
        has_steering,
        "drained steering entry must appear in history; history = {:?}",
        session.history()
    );
}

#[rstest::rstest]
#[tokio::test]
async fn idle_with_empty_queue_and_empty_steering_does_nothing() {
    // Given a session with nothing queued and no steering fragment.
    let (actor, _state, audit) = create_actor().await;
    let sid = session_id();

    // When receiving SessionPhaseChanged -> Idle.
    let msg = SessionPhaseChanged {
        session_id: sid,
        old_phase: PhaseView::Streaming,
        new_phase: PhaseView::Idle,
        at: jiff::Timestamp::now(),
    };
    actor.handle_session_phase_changed(&msg).await;

    // Then nothing was published.
    assert!(
        audit.of_type::<SendToLlmProvider>().is_empty(),
        "empty queue and steering must not dispatch"
    );
}

#[rstest::rstest]
#[tokio::test]
async fn idle_with_both_buffers_dispatches_steering_first_and_keeps_queue() {
    // Given a session with BOTH a queued user message and a steering fragment.
    let (actor, state, audit, sid) = {
        let (actor, state, audit) = create_actor().await;
        let sid = session_id();
        {
            let mut state = state.write();
            let session = state.session_mut_or_create(&sid);
            session.enqueue(QueueItem::UserMessage(Box::new(ChatEntry::user(
                "queued msg",
            ))));
            session.steering_buffer_mut().push_fragment("stay focused");
        }

        (actor, state, audit, sid)
    };

    // When receiving SessionPhaseChanged -> Idle.
    actor
        .handle_session_phase_changed(&SessionPhaseChanged {
            session_id: sid.clone(),
            old_phase: PhaseView::Streaming,
            new_phase: PhaseView::Idle,
            at: jiff::Timestamp::now(),
        })
        .await;

    // Then the steering entry won the idle slot: it is the submitted user
    // message and the single dispatched turn.
    let submitted: Vec<ChatEntrySubmitted> = audit.of_type::<ChatEntrySubmitted>();
    assert_eq!(submitted.len(), 1, "exactly one turn dispatched");
    let dispatched = match &submitted.first().expect("one submission").entry.kind {
        jinn_kernel::protocol::ChatEntryKind::User { expanded, .. } => expanded.as_str(),
        other => panic!("expected a user entry dispatch, got {other:?}"),
    };
    assert_eq!(
        dispatched, "stay focused",
        "steering must win the idle slot over the queue"
    );
    // And the steering entry is in history.
    let state = state.read();
    let session = state.session(&sid);
    let has_steering = session.history().iter().any(|e| {
        matches!(
            &e.kind,
            jinn_kernel::protocol::ChatEntryKind::User { expanded, .. } if expanded == "stay focused"
        )
    });
    assert!(
        has_steering,
        "dispatched steering entry must appear in history; history = {:?}",
        session.history()
    );
    // And the queued item is still queued (waits for the next idle slot).
    assert_eq!(
        session.queue_len(),
        1,
        "queued item must stay queued while steering dispatches"
    );
    // And the steering buffer was drained (not orphaned).
    assert!(
        session.steering_buffer().is_empty(),
        "steering must be dispatched, not left buffered"
    );
}

#[rstest::rstest]
#[tokio::test]
async fn queued_item_dispatches_after_steering_turn_completes() {
    // Given a session with BOTH a queued user message and a steering fragment.
    let (actor, state, audit) = create_actor().await;
    let sid = session_id();
    {
        let mut state = state.write();
        let session = state.session_mut_or_create(&sid);
        session.enqueue(QueueItem::UserMessage(Box::new(ChatEntry::user(
            "queued msg",
        ))));
        session.steering_buffer_mut().push_fragment("stay focused");
    }

    // When the idle slot opens (steering turn) and then opens again (the
    // steering turn completed).
    for _ in 0..2 {
        actor
            .handle_session_phase_changed(&SessionPhaseChanged {
                session_id: sid.clone(),
                old_phase: PhaseView::Streaming,
                new_phase: PhaseView::Idle,
                at: jiff::Timestamp::now(),
            })
            .await;
    }

    // Then the steering entry was submitted first and the queued message
    // second — each as its own turn, in that order.
    let submitted: Vec<ChatEntrySubmitted> = audit.of_type::<ChatEntrySubmitted>();
    let texts: Vec<&str> = submitted
        .iter()
        .filter_map(|s| match &s.entry.kind {
            jinn_kernel::protocol::ChatEntryKind::User { expanded, .. } => Some(expanded.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(
        texts,
        vec!["stay focused", "queued msg"],
        "steering dispatches first; the queued item dispatches at the next idle slot"
    );
    // And the queue is empty after both turns.
    let state = state.read();
    let session = state.session(&sid);
    assert!(session.message_queue().is_empty(), "queue fully consumed");
    // And the steering buffer is empty after both turns.
    assert!(
        session.steering_buffer().is_empty(),
        "steering buffer fully consumed"
    );
}

#[rstest::rstest]
#[tokio::test]
async fn idle_transition_publishes_idle_to_streaming_phase_change() {
    // Given a session in Idle with a queued user message.
    let (actor, state, audit) = create_actor().await;
    let sid = session_id();
    {
        let mut state = state.write();
        let session = state.session_mut_or_create(&sid);
        session.enqueue(QueueItem::UserMessage(Box::new(ChatEntry::user("hello"))));
    }

    // When receiving SessionPhaseChanged -> Idle.
    let msg = SessionPhaseChanged {
        session_id: sid,
        old_phase: PhaseView::Streaming,
        new_phase: PhaseView::Idle,
        at: jiff::Timestamp::now(),
    };
    actor.handle_session_phase_changed(&msg).await;

    // Then the Idle -> Streaming transition was published — fused into the
    // dispatch's admission mint; the queue actor publishes no phase event
    // of its own.
    let phases: Vec<SessionPhaseChanged> = audit.of_type::<SessionPhaseChanged>();
    let streaming = phases
        .iter()
        .find(|p| p.old_phase == PhaseView::Idle && p.new_phase == PhaseView::Streaming);
    assert!(
        streaming.is_some(),
        "Idle -> Streaming transition must be published, got: {phases:?}"
    );
}

// ── User-message dispatch body ────────────────────────────────────────

#[rstest::rstest]
#[tokio::test]
async fn dispatch_user_message_sets_title_on_first_message() {
    // Given a session with no title.
    let (actor, state, _audit) = create_actor().await;
    let sid = session_id();
    let entry = ChatEntry::user("first message here");

    // When dispatching the first user message.
    actor
        .dispatch_user_message(&sid, &entry, StreamOrigin::User)
        .await;

    // Then the session title was set to the first line.
    let state = state.read();
    let session = state.session(&sid);
    assert_eq!(session.title(), Some("first message here"));
}

#[rstest::rstest]
#[tokio::test]
async fn an_intersession_first_entry_leaves_an_untitled_session_untitled() {
    // Given a session with no title.
    let (actor, state, _audit) = create_actor().await;
    let sid = session_id();
    let entry = ChatEntry::intersession(
        SessionId::new(),
        None,
        sid.clone(),
        "[Message from session abc]: stage finished",
    );

    // When dispatching the intersession entry as the first message.
    actor
        .dispatch_user_message(&sid, &entry, StreamOrigin::User)
        .await;

    // Then the title stays unset — a stamped empty string would flip the
    // minting guard to `Some("")` and block every future title.
    let state = state.read();
    let session = state.session(&sid);
    assert_eq!(session.title(), None);
}

#[rstest::rstest]
#[tokio::test]
async fn a_later_user_message_still_mints_the_title_after_an_intersession_entry() {
    // Given a session whose first dispatch was an intersession entry.
    let (actor, state, _audit) = create_actor().await;
    let sid = session_id();
    let intersession = ChatEntry::intersession(
        SessionId::new(),
        None,
        sid.clone(),
        "[Message from session abc]: stage finished",
    );
    actor
        .dispatch_user_message(&sid, &intersession, StreamOrigin::User)
        .await;

    // When the user sends a real message.
    let entry = ChatEntry::user("the real first question");
    actor
        .dispatch_user_message(&sid, &entry, StreamOrigin::User)
        .await;

    // Then the title mints from that user message — the intersession
    // dispatch consumed no mint.
    let state = state.read();
    let session = state.session(&sid);
    assert_eq!(session.title(), Some("the real first question"));
}

#[rstest::rstest]
#[tokio::test]
async fn dispatch_user_message_does_not_overwrite_existing_title() {
    // Given a session with a title already set.
    let (actor, state, _audit) = create_actor().await;
    let sid = session_id();
    {
        let mut state = state.write();
        let session = state.session_mut_or_create(&sid);
        session.set_title("original title".to_owned());
    }
    let entry = ChatEntry::user("second message");

    // When dispatching a user message.
    actor
        .dispatch_user_message(&sid, &entry, StreamOrigin::User)
        .await;

    // Then the title is unchanged.
    let state = state.read();
    let session = state.session(&sid);
    assert_eq!(session.title(), Some("original title"));
}

#[rstest::rstest]
#[tokio::test]
async fn dispatch_user_message_transitions_to_streaming() {
    // Given a queue actor.
    let (actor, state, _audit) = create_actor().await;
    let sid = session_id();
    let entry = ChatEntry::user("hello");

    // When dispatching a user message.
    actor
        .dispatch_user_message(&sid, &entry, StreamOrigin::User)
        .await;

    // Then the session is in Streaming phase — the admission ask IS the
    // phase write now, and its fused edge lands on Streaming.
    let state = state.read();
    let session = state.session(&sid);
    assert_eq!(session.phase(), PhaseView::Streaming);
}

#[rstest::rstest]
#[tokio::test]
async fn dispatch_user_message_keeps_degraded_token_literal_through_re_expand() {
    // Given a resolved-but-queued entry carrying the degraded marker and a literal token.
    let (actor, state, _audit) = create_actor().await;
    let sid = session_id();
    let raw = jinn_testutil::volume_root()
        .join_all(["nonexistent", "whatever"])
        .expect("bare-name join keeps the root absolute");
    let raw = raw.as_path().to_string_lossy().into_owned();
    let token = format!("@{raw}");
    let mut entry = ChatEntry::user(format!("describe {token}"));
    // Simulate the post-resolution state: outcome set, expanded still containing the literal.
    if let jinn_kernel::protocol::ChatEntryKind::User { outcome, .. } = &mut entry.kind {
        outcome.degraded.push(jinn_kernel::protocol::ResolvedToken {
            raw: raw.clone(),
            abs: jinn_testutil::volume_root()
                .join_all(["nonexistent", "whatever"])
                .expect("bare-name join keeps the root absolute"),
        });
    }

    // When dispatching (which calls push_entry -> expand_user_entry, re-running the scan).
    actor
        .dispatch_user_message(&sid, &entry, StreamOrigin::User)
        .await;

    // Then the AI-facing expanded text keeps the literal token (no file:// revert).
    let state = state.read();
    let session = state.session(&sid);
    let expanded = session
        .history()
        .iter()
        .rev()
        .find_map(|e| match &e.kind {
            jinn_kernel::protocol::ChatEntryKind::User { expanded, .. } => Some(expanded.clone()),
            _ => None,
        })
        .expect("user entry");
    assert!(
        expanded.contains(token.as_str()),
        "queue drain must keep degraded token literal: {expanded}"
    );
    assert!(
        !expanded.contains("file://"),
        "queue drain must not revert to file://: {expanded}"
    );
}

/// The label every sign-in test's block names.
const ACCOUNT: &str = "me";

/// Points the services' registry at one `openai-sub` block serving `model`.
fn register_responses_model(services: &Services, model: &str) {
    let config = ProvidersConfig {
        providers: std::collections::BTreeMap::from([(
            "openai".to_owned(),
            ProviderEntry {
                model_info: Vec::new(),
                backend: "openai-sub".to_owned(),
                models: vec![model.to_owned()],
                base_url: None,
                api_key_env: None,
                account: Some(ACCOUNT.to_owned()),
                requires_key: false,
                extra_body: None,
                context_length: None,
            },
        )]),
        aliases: vec![],
        default_provider: None,
        endpoint_defaults: vec![],
    };
    services
        .provider_registry
        .replace(jinn_kernel::ProviderRegistry::from_config(config).expect("registry"));
}

/// Saves a signed-in account `ACCOUNT` into the services' sign-in store.
fn sign_in(services: &Services) {
    services
        .api_keys
        .read()
        .sign_in_store()
        .expect("the rig opens a store")
        .save(
            "openai",
            &jinn_auth::Account {
                label: ACCOUNT.to_owned(),
                client_id: "oaiapp_1".to_owned(),
                subject: "user_1".to_owned(),
                email: Some("me@example.com".to_owned()),
                id_token: jinn_auth::secret::Secret::new("idt".to_owned()),
                access_token: jinn_auth::secret::Secret::new("atk".to_owned()),
                refresh_token: jinn_auth::secret::Secret::new("rtk".to_owned()),
                expires_at: jiff::Timestamp::now().as_second() + 3600,
                saved_at: 1,
                scopes: vec!["openid".to_owned()],
            },
        )
        .expect("save");
}

/// Puts a self-editing `freehand` template into the state's template cell.
fn catalog_with_freehand(state: &State) {
    use jinn_system_templates_msg::{SystemTemplate, SystemTemplates, system_templates_slot};
    let slices = state
        .read()
        .frontend
        .slices()
        .expect("slices attached")
        .clone();
    let cell = slices
        .reader::<SystemTemplates>(&system_templates_slot())
        .expect("the catalog registers the template cell");
    cell.update(|slot| {
        slot.replace_templates(vec![SystemTemplate {
            name: "freehand".to_owned(),
            description: String::new(),
            source: String::new(),
            self_edit: true,
        }]);
    });
}

#[rstest::rstest]
#[tokio::test]
async fn dispatch_user_message_refuses_freehand_on_the_subscription_backend() {
    // Given a self-editing session whose model is on the Responses backend.
    let (actor, state, audit) = create_actor().await;
    register_responses_model(&actor.services, "gpt-5");
    sign_in(&actor.services);
    catalog_with_freehand(&state);
    let sid = session_id();
    {
        let mut state = state.write();
        let session = state.session_mut_or_create(&sid);
        session.profile_mut().model =
            jinn_core_types::model_selection::ModelSelection::Single("openai/gpt-5".to_owned());
        session.profile_mut().system_template = "freehand".to_owned();
    }

    // When dispatching a user message.
    actor
        .dispatch_user_message(
            &sid,
            &ChatEntry::user("edit my context"),
            StreamOrigin::User,
        )
        .await;

    // Then an Error entry naming the backend was pushed, and no request went out.
    let state = state.read();
    let session = state.session(&sid);
    let errors: Vec<&str> = session
        .history()
        .iter()
        .filter_map(|e| match &e.kind {
            jinn_kernel::protocol::ChatEntryKind::Error(text) => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert!(
        errors.iter().any(|t| t.contains("OpenAI Responses")),
        "the refusal names the backend: {errors:?}"
    );
    drop(state);
    assert!(
        audit.of_type::<SendToLlmProvider>().is_empty(),
        "no provider request is published"
    );
}

#[rstest::rstest]
#[tokio::test]
async fn dispatch_user_message_is_not_refused_on_the_chat_wire() {
    // Given a self-editing session whose model is on the Chat Completions wire.
    let (actor, state, audit) = create_actor().await;
    register_responses_model(&actor.services, "gpt-5");
    catalog_with_freehand(&state);
    let sid = session_id();
    {
        let mut state = state.write();
        let session = state.session_mut_or_create(&sid);
        session.profile_mut().model =
            jinn_core_types::model_selection::ModelSelection::Single("openai/gpt-5".to_owned());
        session.profile_mut().system_template = "freehand".to_owned();
    }
    // Put the model on the Chat Completions wire instead: a key backend,
    // so the sign-in account goes with the backend it belongs to.
    {
        let mut registry = actor.services.provider_registry.config_snapshot();
        let block = registry.providers.get_mut("openai").expect("the block");
        block.backend = "openai-compat".to_owned();
        block.account = None;
        block.base_url = Some("http://localhost:1/v1".to_owned());
        actor
            .services
            .provider_registry
            .replace(jinn_kernel::ProviderRegistry::from_config(registry).expect("registry"));
    }

    // When dispatching a user message.
    actor
        .dispatch_user_message(
            &sid,
            &ChatEntry::user("edit my context"),
            StreamOrigin::User,
        )
        .await;

    // Then no Error entry was pushed for the refusal, and a request went out.
    let has_refusal = {
        let state = state.read();
        state.session(&sid).history().iter().any(|e| {
            matches!(&e.kind, jinn_kernel::protocol::ChatEntryKind::Error(t) if t.contains("OpenAI Responses"))
        })
    };
    assert!(!has_refusal, "the chat wire is not refused");
    assert!(!audit.of_type::<SendToLlmProvider>().is_empty());
}

#[rstest::rstest]
#[tokio::test]
async fn dispatch_user_message_blocks_attachment_to_unknown_model() {
    // Given a queued entry carrying an image attachment and an unknown model.
    let (actor, state, audit) = create_actor().await;
    let sid = session_id();
    {
        let mut state = state.write();
        let session = state.session_mut_or_create(&sid);
        session.profile_mut().model = jinn_core_types::model_selection::ModelSelection::Single(
            "my-uncatalogued-llama".to_owned(),
        );
    }
    // Build an entry that already carries an attachment (as if resolved).
    let mut entry = ChatEntry::user("describe this");
    if let jinn_kernel::protocol::ChatEntryKind::User { attachments, .. } = &mut entry.kind {
        attachments.push(jinn_provider::Attachment::image(
            "image/png".to_owned(),
            vec![1, 2, 3],
        ));
    }

    // When dispatching (queue drain).
    actor
        .dispatch_user_message(&sid, &entry, StreamOrigin::User)
        .await;

    // Then an Error entry was pushed and no SendToLlmProvider was emitted
    // (the turn is blocked, not re-dispatched).
    let state = state.read();
    let session = state.session(&sid);
    let has_error = session
        .history()
        .iter()
        .any(|e| matches!(&e.kind, jinn_kernel::protocol::ChatEntryKind::Error(_)));
    assert!(
        has_error,
        "unknown model must block the attachment on drain"
    );
    drop(state);
    assert!(
        audit.of_type::<SendToLlmProvider>().is_empty(),
        "blocked attachment must not dispatch"
    );
}

#[rstest::rstest]
#[tokio::test]
async fn dispatch_user_message_provider_id_is_none_when_no_provider() {
    // Given a queue actor with no model selected.
    let (actor, _state, audit) = create_actor().await;
    let sid = session_id();
    let entry = ChatEntry::user("hello");

    // When dispatching a user message.
    actor
        .dispatch_user_message(&sid, &entry, StreamOrigin::User)
        .await;

    // Then SendToLlmProvider has provider_id = None.
    let sends: Vec<SendToLlmProvider> = audit.of_type::<SendToLlmProvider>();
    assert_eq!(sends.len(), 1);
    let send = sends.first().expect("one send");
    assert!(send.provider_id.is_none());
}

#[rstest::rstest]
#[tokio::test]
async fn dispatch_user_message_provider_id_is_some_when_model_set() {
    // Given a queue actor with a model selected.
    let (actor, state, audit) = create_actor().await;
    let sid = session_id();
    {
        let mut state = state.write();
        let session = state.session_mut_or_create(&sid);
        session.profile_mut().model = jinn_core_types::model_selection::ModelSelection::Single(
            "test-provider/test-model".to_owned(),
        );
    }
    let entry = ChatEntry::user("hello");

    // When dispatching a user message.
    actor
        .dispatch_user_message(&sid, &entry, StreamOrigin::User)
        .await;

    // Then SendToLlmProvider has provider_id = Some.
    let sends: Vec<SendToLlmProvider> = audit.of_type::<SendToLlmProvider>();
    assert_eq!(sends.len(), 1);
    let send = sends.first().expect("one send");
    assert!(send.provider_id.is_some());
}

#[rstest::rstest]
#[tokio::test]
async fn dispatch_user_message_does_not_absorb_steering_fragments() {
    // Given a session with steering fragments pending (submitted mid-turn by
    // the user) and a queued entry about to dispatch.
    let (actor, state, _audit) = create_actor().await;
    let sid = session_id();
    {
        let mut state = state.write();
        let session = state.session_mut_or_create(&sid);
        session.steering_buffer_mut().push_fragment("system note");
    }
    let entry = ChatEntry::user("hello");

    // When dispatching a user message from the queue.
    actor
        .dispatch_user_message(&sid, &entry, StreamOrigin::User)
        .await;

    // Then ONLY the queued entry was pushed — the steering fragment is NOT
    // co-injected into this turn's history push.
    let state = state.read();
    let session = state.session(&sid);
    assert_eq!(
        session.history().len(),
        1,
        "queued dispatch pushes exactly the queued entry; steering waits for the next idle slot"
    );
    // And the steering fragment is still buffered for its own turn.
    assert_eq!(
        session.steering_buffer().len(),
        1,
        "steering fragments must stay buffered, not absorbed into a queued dispatch"
    );
}

#[rstest::rstest]
#[tokio::test]
async fn dispatch_resume_does_not_absorb_steering_fragments() {
    // Given a session with steering fragments pending.
    let (actor, state, _audit) = create_actor().await;
    let sid = session_id();
    {
        let mut state = state.write();
        state
            .session_mut_or_create(&sid)
            .steering_buffer_mut()
            .push_fragment("system note");
    }
    // And a live generation, as the enqueue path mints before a queued
    // resume drains at the idle slot.
    mint_live_generation(&actor.services, &sid);

    // When dispatching a tool continuation (queued resume).
    actor.dispatch_resume(&sid, StreamOrigin::User).await;

    // Then no steering entry was pushed — the fragment stays buffered for
    // the next idle slot (it will steer the following turn).
    let state = state.read();
    let session = state.session(&sid);
    assert_eq!(
        session.steering_buffer().len(),
        1,
        "queued resume must not absorb steering fragments"
    );
    assert!(
        session.history().is_empty(),
        "resume pushes no steering entry; history = {:?}",
        session.history()
    );
}

#[rstest::rstest]
#[tokio::test]
async fn dispatch_user_message_assembles_via_service() {
    // Given a queue actor (the context-assembly service is spawned in the helper).
    let (actor, _state, audit) = create_actor().await;
    let sid = session_id();
    let entry = ChatEntry::user("hello");

    // When dispatching a user message.
    actor
        .dispatch_user_message(&sid, &entry, StreamOrigin::User)
        .await;

    // Then SendToLlmProvider carries the assembled system prompt (date
    // section is unconditional, so it proves assembly populated the field).
    let sends: Vec<SendToLlmProvider> = audit.of_type::<SendToLlmProvider>();
    assert_eq!(sends.len(), 1);
    let send = sends.first().expect("one send");
    let prompt = send
        .system_prompt
        .as_deref()
        .expect("system prompt assembled");
    assert!(
        prompt.contains("Current date:"),
        "dispatch system prompt should come from assembly, got: {prompt:?}"
    );
}

// ── Tool-continuation / resume body ──────────────────────────────────

#[rstest::rstest]
#[tokio::test]
async fn dispatch_resume_emits_send_to_llm_provider() {
    // Given a queue actor and a live generation (the enqueue path mints it
    // before a queued continuation drains at the idle slot).
    let (actor, _state, audit) = create_actor().await;
    let sid = session_id();
    mint_live_generation(&actor.services, &sid);

    // When dispatching a resume.
    actor.dispatch_resume(&sid, StreamOrigin::User).await;

    // Then SendToLlmProvider was published.
    let sends: Vec<SendToLlmProvider> = audit.of_type::<SendToLlmProvider>();
    assert_eq!(sends.len(), 1);
}

#[rstest::rstest]
#[tokio::test]
async fn dispatch_resume_leaves_history_unchanged() {
    // Given a session with existing history (prepared by the session actor).
    let (actor, state, _audit) = create_actor().await;
    let sid = session_id();
    {
        let mut state = state.write();
        let session = state.session_mut_or_create(&sid);
        session.push_entry(ChatEntry::user("earlier turn"));
    }
    // And a live generation, as the enqueue path mints before a queued
    // resume drains at the idle slot.
    mint_live_generation(&actor.services, &sid);

    // When dispatching a resume.
    actor.dispatch_resume(&sid, StreamOrigin::User).await;

    // Then the history is unchanged — a queued resume only re-sends the
    // current history (no entry push, no steering drain).
    let state = state.read();
    let session = state.session(&sid);
    assert_eq!(session.history().len(), 1);
}

#[rstest::rstest]
#[tokio::test]
async fn dispatch_resume_does_not_emit_chat_entry_submitted_or_persist() {
    // Given a queue actor and a live generation (the enqueue path mints it
    // before a queued continuation drains at the idle slot).
    let (actor, _state, audit) = create_actor().await;
    let sid = session_id();
    mint_live_generation(&actor.services, &sid);

    // When dispatching a resume.
    actor.dispatch_resume(&sid, StreamOrigin::User).await;

    // Then ChatEntrySubmitted was NOT published.
    assert!(audit.of_type::<ChatEntrySubmitted>().is_empty());
    // And PersistSession was NOT published.
    assert!(audit.of_type::<PersistSession>().is_empty());
}

// ── A continuation turn's request ──────────────────────────────────

/// Seeds a session the way a continuation fire leaves it: one prior entry
/// the clear excluded, the Context cleared marker carrying the prompt, and
/// the user message that caused the fire directly after it.
fn seed_continuation_fire(session: &mut jinn_kernel::ChatSessionState) {
    use jinn_core_types::ContextOverride;

    session.push_entry(
        ChatEntry::user("yesterday's question")
            .with_context_override(ContextOverride::ForcedExclude),
    );
    session.push_entry(ChatEntry::continuation(
        "Note to agent: Continue session abc. The context window was just cleared.",
        1,
    ));
    session.push_entry(ChatEntry::user("the new task"));
}

/// The text of every user turn in a published request, in request order.
fn user_texts(send: &SendToLlmProvider) -> Vec<&str> {
    send.messages
        .iter()
        .filter_map(|message| match message {
            jinn_core_types::LlmMessage::User { content, .. } => Some(content.as_str()),
            jinn_core_types::LlmMessage::Assistant { .. }
            | jinn_core_types::LlmMessage::Tool { .. } => None,
        })
        .collect()
}

#[rstest::rstest]
#[tokio::test]
async fn a_continuation_request_ends_with_the_marker_then_the_users_message() {
    // Given a continuation fire's history — a cleared entry, the marker, the
    // message — and a live turn the enqueue path minted for the marker.
    let (actor, state, audit) = create_actor().await;
    let sid = session_id();
    {
        let mut state = state.write();
        let session = state.session_mut_or_create(&sid);
        seed_continuation_fire(session);
    }
    mint_live_generation(&actor.services, &sid);

    // When the prepared continuation turn is dispatched.
    actor.dispatch_prepared(&sid).await;

    // Then the request's last user turn is the user's message, the marker's
    // prompt is the user turn directly before it, and the cleared entry is
    // nowhere in the request.
    let sends: Vec<SendToLlmProvider> = audit.of_type::<SendToLlmProvider>();
    assert_eq!(sends.len(), 1);
    let texts = user_texts(sends.first().expect("one send"));
    assert_eq!(
        texts.last().copied(),
        Some("the new task"),
        "the user's message is the request's last user turn: {texts:?}"
    );
    assert!(
        texts
            .iter()
            .rev()
            .nth(1)
            .is_some_and(|text| text.starts_with("Note to agent: Continue session")),
        "the marker's prompt is the user turn before it: {texts:?}"
    );
    assert!(
        texts
            .iter()
            .all(|text| !text.contains("yesterday's question")),
        "the cleared entry must not ride in the request: {texts:?}"
    );
}

#[rstest::rstest]
#[tokio::test]
async fn the_continuation_request_carries_the_users_message_once() {
    // Given a continuation fire's history and a live turn.
    let (actor, state, audit) = create_actor().await;
    let sid = session_id();
    {
        let mut state = state.write();
        let session = state.session_mut_or_create(&sid);
        seed_continuation_fire(session);
    }
    mint_live_generation(&actor.services, &sid);

    // When the prepared continuation turn is dispatched.
    actor.dispatch_prepared(&sid).await;

    // Then the user's message appears exactly once in the request.
    let sends: Vec<SendToLlmProvider> = audit.of_type::<SendToLlmProvider>();
    assert_eq!(sends.len(), 1);
    let count = user_texts(sends.first().expect("one send"))
        .iter()
        .filter(|text| **text == "the new task")
        .count();
    assert_eq!(count, 1);
}

// ── DispatchTurn command ─────────────────────────────────────────────

#[rstest::rstest]
#[tokio::test]
async fn dispatch_turn_publishes_send_to_llm_provider() {
    // Given a session whose prepared turn is ready (entry pushed by the
    // session actor before publishing, whose enqueue path minted the turn).
    let (actor, state, audit) = create_actor().await;
    let sid = session_id();
    {
        let mut state = state.write();
        let session = state.session_mut_or_create(&sid);
        session.push_entry(ChatEntry::user("already pushed"));
    }
    mint_live_generation(&actor.services, &sid);

    // When handling DispatchTurn.
    actor
        .handle_dispatch_turn(&DispatchTurn {
            session_id: sid.clone(),
        })
        .await;

    // Then SendToLlmProvider was published.
    let sends: Vec<SendToLlmProvider> = audit.of_type::<SendToLlmProvider>();
    assert_eq!(sends.len(), 1);
    // And PersistSession was published (prepared turns persist).
    let persists: Vec<PersistSession> = audit.of_type::<PersistSession>();
    assert_eq!(persists.len(), 1);
}

#[rstest::rstest]
#[tokio::test]
async fn dispatch_turn_publishes_none_effort_when_session_has_no_own_effort() {
    // Given a global default reasoning effort of High but a session with no
    // own effort. The global is consulted only at session creation, never at
    // request time — so the published effort is None (let the provider decide).
    let (actor, state, audit) = create_actor().await;
    let sid = session_id();
    {
        let mut state = state.write();
        state.session_mut_or_create(&sid);
    }
    mint_live_generation(&actor.services, &sid);
    {
        let mut app_state = actor.services.app_state_storage.read();
        app_state.reasoning_effort = Some(jinn_kernel::ReasoningEffort::High);
        actor
            .services
            .app_state_storage
            .save(&app_state)
            .expect("save global default");
    }

    // When handling DispatchTurn.
    actor
        .handle_dispatch_turn(&DispatchTurn {
            session_id: sid.clone(),
        })
        .await;

    // Then the published SendToLlmProvider carries no effort — the session
    // owns None and the global is not consulted at request time.
    let sends: Vec<SendToLlmProvider> = audit.of_type::<SendToLlmProvider>();
    assert_eq!(sends.len(), 1);
    let send = sends.first().expect("one send");
    assert_eq!(
        send.reasoning_effort, None,
        "session with no own effort resolves to None; global is not consulted"
    );
}

#[rstest::rstest]
#[tokio::test]
async fn dispatch_turn_publishes_sessions_own_reasoning_effort() {
    // Given a session with its own effort of Low (and a stale global of High
    // that must be ignored at request time).
    let (actor, state, audit) = create_actor().await;
    let sid = session_id();
    {
        let mut state = state.write();
        let session = state.session_mut_or_create(&sid);
        session.profile_mut().reasoning_effort = Some(jinn_kernel::ReasoningEffort::Low);
    }
    mint_live_generation(&actor.services, &sid);
    {
        let mut app_state = actor.services.app_state_storage.read();
        app_state.reasoning_effort = Some(jinn_kernel::ReasoningEffort::High);
        actor
            .services
            .app_state_storage
            .save(&app_state)
            .expect("save global default");
    }

    // When handling DispatchTurn.
    actor
        .handle_dispatch_turn(&DispatchTurn {
            session_id: sid.clone(),
        })
        .await;

    // Then the published SendToLlmProvider carries the session's own effort
    // (Low); the global is not consulted at request time.
    let sends: Vec<SendToLlmProvider> = audit.of_type::<SendToLlmProvider>();
    assert_eq!(sends.len(), 1);
    let send = sends.first().expect("one send");
    assert_eq!(
        send.reasoning_effort,
        Some(jinn_kernel::ReasoningEffort::Low),
        "session's own effort is published; global is ignored"
    );
}

#[rstest::rstest]
#[tokio::test]
async fn dispatch_turn_drains_steering_submitted_after_preparation() {
    // Given a prepared session (entry pushed kernel-side) with a steering
    // fragment submitted in the window between preparation and dispatch.
    let (actor, state, audit) = create_actor().await;
    let sid = session_id();
    {
        let mut state = state.write();
        let session = state.session_mut_or_create(&sid);
        session.push_entry(ChatEntry::user("prepared"));
        session.steering_buffer_mut().push_fragment("late note");
    }
    mint_live_generation(&actor.services, &sid);

    // When handling DispatchTurn.
    actor
        .handle_dispatch_turn(&DispatchTurn {
            session_id: sid.clone(),
        })
        .await;

    // Then the fragment was drained into history (before assembly).
    let state = state.read();
    let session = state.session(&sid);
    let has_late = session.history().iter().any(|e| {
        matches!(
            &e.kind,
            jinn_kernel::protocol::ChatEntryKind::User { expanded, .. } if expanded == "late note"
        )
    });
    assert!(has_late, "late steering fragment must make the turn");
    // And SendToLlmProvider was published.
    drop(state);
    assert_eq!(audit.of_type::<SendToLlmProvider>().len(), 1);
}

#[rstest::rstest]
#[tokio::test]
async fn dispatch_turn_transitions_to_streaming_and_records_token_record() {
    // Given a session whose prepared turn is ready and whose generation the
    // enqueue path minted before publishing DispatchTurn.
    let (actor, state, _audit) = create_actor().await;
    let sid = session_id();
    {
        let mut state = state.write();
        let session = state.session_mut_or_create(&sid);
        session.push_entry(ChatEntry::user("history"));
    }
    mint_live_generation(&actor.services, &sid);

    // When handling DispatchTurn.
    actor
        .handle_dispatch_turn(&DispatchTurn {
            session_id: sid.clone(),
        })
        .await;

    // Then the session is in Streaming phase — the admission ask IS the
    // phase write now.
    let state = state.read();
    let session = state.session(&sid);
    assert_eq!(session.phase(), PhaseView::Streaming);
    // And the outgoing token record was pushed with the resolved model.
    let ledger = session.token_ledger();
    assert_eq!(ledger.len(), 1, "exactly one outgoing record");
    let record = ledger.first().expect("one record");
    assert!(
        record.tokens_sent > 0,
        "the record carries the assembled prompt's estimate"
    );
}

#[rstest::rstest]
#[tokio::test]
async fn dispatch_turn_publishes_idle_to_streaming_phase_change() {
    // Given an Idle session whose prepared turn is ready and whose turn
    // the enqueue path minted before publishing DispatchTurn.
    let (actor, state, audit) = create_actor().await;
    let sid = session_id();
    {
        let mut state = state.write();
        let session = state.session_mut_or_create(&sid);
        session.push_entry(ChatEntry::user("history"));
    }
    {
        // The enqueue path's mint, fused with the machine edge exactly as
        // production's admission helper applies it.
        let _grant = jinn_kernel::common::turn_ledger::mint_dispatch(
            &actor.services,
            &state,
            &sid,
            MintKind::FreshTurn,
        )
        .await;
    }

    // When handling DispatchTurn.
    actor
        .handle_dispatch_turn(&DispatchTurn {
            session_id: sid.clone(),
        })
        .await;

    // Then the Idle -> Streaming transition was published at the enqueue
    // path's admission mint in the Given — fused into the ledger mint, no
    // phase-actor round-trip. The DispatchTurn admission itself joins the
    // live turn without a further event, and the queue actor publishes no
    // phase event of its own.
    let phases: Vec<SessionPhaseChanged> = audit.of_type::<SessionPhaseChanged>();
    let streaming = phases
        .iter()
        .find(|p| p.old_phase == PhaseView::Idle && p.new_phase == PhaseView::Streaming);
    assert!(
        streaming.is_some(),
        "Idle -> Streaming transition must be published, got: {phases:?}"
    );
    // And it is the only phase transition on the bus.
    assert_eq!(
        phases.len(),
        1,
        "no queue-actor phase events, got: {phases:?}"
    );
}

#[rstest::rstest]
#[tokio::test]
async fn dispatch_turn_preserves_round_robin_index_mutation() {
    // Given a session on an alloy with a round-robin strategy, and the
    // live generation the enqueue path mints before the queue receives
    // the prepared dispatch — without it the admission ask refuses, by
    // design (see `dispatch_turn_refused_when_no_generation_was_minted`).
    let (actor, state, audit) = create_actor().await;
    let sid = session_id();
    {
        let mut state = state.write();
        let session = state.session_mut_or_create(&sid);
        session.profile_mut().model = jinn_core_types::model_selection::ModelSelection::Alloy {
            models: vec!["p/a".to_owned(), "p/b".to_owned()],
            strategy: jinn_core_types::model_selection::AlloyStrategy::RoundRobin { index: 0 },
        };
    }
    mint_live_generation(&actor.services, &sid);

    // When handling DispatchTurn.
    actor
        .handle_dispatch_turn(&DispatchTurn {
            session_id: sid.clone(),
        })
        .await;

    // Then the published model_used is the alloy's first member and the
    // round-robin index advanced.
    let sends: Vec<SendToLlmProvider> = audit.of_type::<SendToLlmProvider>();
    assert_eq!(sends.len(), 1);
    assert_eq!(
        sends.first().expect("one send").model_used.as_deref(),
        Some("p/a")
    );
    drop(audit);
    let state = state.read();
    let session = state.session(&sid);
    match &session.profile().model {
        jinn_core_types::model_selection::ModelSelection::Alloy {
            strategy: jinn_core_types::model_selection::AlloyStrategy::RoundRobin { index },
            ..
        } => assert_eq!(*index, 1, "round-robin index must advance on resolve"),
        other => panic!("expected alloy round-robin, got {other:?}"),
    }
}

#[rstest::rstest]
#[tokio::test]
async fn dispatch_turn_refused_when_no_generation_was_minted() {
    // Given a Sending session with a queued item (busy-session sends wait
    // for Idle; DispatchTurn must not steal them) and NO live generation —
    // the DispatchTurn arrived without the enqueue path's mint behind it.
    let (actor, state, audit) = create_actor().await;
    let sid = session_id();
    {
        let mut state = state.write();
        let session = state.session_mut_or_create(&sid);
        session.push_entry(ChatEntry::user("prepared"));
        session.enqueue(QueueItem::UserMessage(Box::new(ChatEntry::user(
            "waiting for idle",
        ))));
        session.begin_sending();
    }

    // When handling DispatchTurn.
    actor
        .handle_dispatch_turn(&DispatchTurn {
            session_id: sid.clone(),
        })
        .await;

    // Then the admission ask refused the prepared turn (no live generation
    // behind it — the phase-flap fix), so nothing was published.
    let sends: Vec<SendToLlmProvider> = audit.of_type::<SendToLlmProvider>();
    assert!(
        sends.is_empty(),
        "a prepared dispatch with no minted generation is refused and publishes nothing"
    );
    // And the queued item is still queued.
    let state = state.read();
    let session = state.session(&sid);
    assert_eq!(session.queue_len(), 1, "queue must be untouched");
}

#[rstest::rstest]
#[tokio::test]
async fn dispatch_turn_with_assembly_failure_aborts_the_dispatch() {
    // Given a session whose assembly will fail (no service spawned).
    let (bus, audit) = jinn_kernel::BusService::new_recording();
    let services = Services::new_fake_with_bus(bus.clone()).await;
    let state = State::new(AppState::default_with_scope_focus());
    // NOTE: jinn_context_assembly::service::ensure_spawned deliberately
    // NOT called — that ask fails.
    let actor = QueueActor {
        state: state.clone(),
        services,
    };
    let sid = session_id();
    {
        let mut state = state.write();
        state.session_mut_or_create(&sid).begin_sending();
    }
    mint_live_generation(&actor.services, &sid);

    // When handling DispatchTurn.
    actor
        .handle_dispatch_turn(&DispatchTurn {
            session_id: sid.clone(),
        })
        .await;

    // Then no SendToLlmProvider was published.
    assert!(
        audit.of_type::<SendToLlmProvider>().is_empty(),
        "assembly failure must abort the dispatch"
    );
}

#[rstest::rstest]
#[tokio::test]
async fn dispatch_turn_with_assembly_failure_settles_the_turn_the_session_actor_minted() {
    // Given a session whose assembly will fail (no service spawned), with
    // the turn the session actor minted live behind it.
    let (bus, audit) = jinn_kernel::BusService::new_recording();
    let services = Services::new_fake_with_bus(bus.clone()).await;
    let state = State::new(AppState::default_with_scope_focus());
    let actor = QueueActor {
        state: state.clone(),
        services,
    };
    let sid = session_id();
    {
        let mut state = state.write();
        state.session_mut_or_create(&sid).begin_sending();
    }
    mint_live_generation(&actor.services, &sid);

    // When handling DispatchTurn.
    actor
        .handle_dispatch_turn(&DispatchTurn {
            session_id: sid.clone(),
        })
        .await;

    // Then the stranded turn is settled and handed to the session side.
    assert_eq!(actor.services.turn_ledger.view(&sid), PhaseView::Idle);
    assert_eq!(
        audit.of_type::<SettleUndispatchedTurn>().len(),
        1,
        "exactly one session-side settle"
    );
}

#[rstest::rstest]
#[tokio::test]
async fn dispatch_turn_refused_when_cancel_lands_mid_assemble() {
    // Given a live generation whose dispatch is admitted, then cancelled
    // while the queue actor is inside its assemble ask — the window the
    // stream-rule watchdog's trip lands in (the trip races the intercept's
    // own resume by construction, and the session actor processes the
    // cancel while the queue is assembling).
    let (actor, state, audit) = create_actor().await;
    let sid = session_id();
    {
        let mut state = state.write();
        state.session_mut_or_create(&sid).begin_sending();
    }
    mint_live_generation(&actor.services, &sid);

    // When the dispatch's first admission is followed by a turn-cancel
    // before the re-admission at publish: the cancel task is spawned
    // before the handler runs, and tokio polls it at the handler's await
    // points (its own admission ask, then the assemble round-trip), so it
    // delivers while the queue actor is mid-flight — after the first ask
    // admitted the turn. Either ask that observes the cancel refuses; the
    // property under test is that no publish survives it.
    let cancel_handle = {
        let services = actor.services.clone();
        let sid = sid.clone();
        tokio::spawn(async move {
            assert!(
                services.turn_ledger.begin_cancel(&sid).is_some(),
                "the cancel begins the drain"
            );
        })
    };

    actor
        .handle_dispatch_turn(&DispatchTurn {
            session_id: sid.clone(),
        })
        .await;

    cancel_handle.await.expect("cancel task joins");

    // Then the dispatch was refused: no provider request, and no persist —
    // the resumed turn of a cancelled generation never was.
    let sends: Vec<SendToLlmProvider> = audit.of_type::<SendToLlmProvider>();
    assert!(
        sends.is_empty(),
        "a cancel landing mid-assemble must refuse the prepared dispatch at publish, got {sends:?}"
    );
    assert!(audit.of_type::<PersistSession>().is_empty());
}

/// Mints a live turn for `sid` — the turn the queue actor joins at publish.
fn minted_generation_stamp(actor: &QueueActor, _state: &State, sid: &SessionId) -> jiff::Timestamp {
    let stamp = jiff::Timestamp::now();
    let minted = actor.services.turn_ledger.mint(sid, MintKind::FreshTurn);
    assert!(minted.is_some(), "fresh turn mints");
    stamp
}

#[rstest::rstest]
#[tokio::test]
async fn readmission_admits_when_generation_still_live() {
    // Given a live generation minted with a stamp.
    let (actor, state, _audit) = create_actor().await;
    let sid = session_id();
    let _stamp = minted_generation_stamp(&actor, &state, &sid);

    // When re-asking admission with the live turn still live (no cancel
    // between the mints — the healthy dispatch).
    let live = crate::dispatch::mint_for_dispatch(
        &actor.services,
        &sid,
        jinn_kernel::common::turn_ledger::MintKind::Resume,
    );

    // Then the re-admission admits: it is a fresh stream under the same
    // turn, not a second turn or a refusal.
    assert!(
        live.is_some(),
        "re-admission with no cancel must join the live turn"
    );
}

#[rstest::rstest]
#[tokio::test]
async fn readmission_refuses_after_cancel_kills_the_generation() {
    // Given a live generation minted with a stamp.
    let (actor, state, _audit) = create_actor().await;
    let sid = session_id();
    let _stamp = minted_generation_stamp(&actor, &state, &sid);

    // When a cancel lands (the watchdog's trip) and the re-ask follows.
    let cancelled = actor.services.turn_ledger.begin_cancel(&sid);
    assert!(cancelled.is_some(), "the cancel starts the drain");
    let dead = crate::dispatch::mint_for_dispatch(
        &actor.services,
        &sid,
        jinn_kernel::common::turn_ledger::MintKind::Resume,
    );

    // Then the re-admission refuses: the turn is draining, and this is
    // exactly what the queue actor's publish-site ask observes when the
    // cancel landed mid-assemble.
    assert!(
        dead.is_none(),
        "re-admission after a cancel must refuse the dead generation"
    );
}

#[rstest::rstest]
#[tokio::test]
async fn dispatch_turn_admitted_twice_publishes_once_when_no_cancel() {
    // Given a live generation and NO cancel: the re-admission ask must be
    // a no-op on the phase machine (already Streaming, stamp refreshed to
    // the same minted stamp) so the dispatch still publishes.
    let (actor, state, audit) = create_actor().await;
    let sid = session_id();
    {
        let mut state = state.write();
        state.session_mut_or_create(&sid).begin_sending();
    }
    mint_live_generation(&actor.services, &sid);

    // When handling DispatchTurn.
    actor
        .handle_dispatch_turn(&DispatchTurn {
            session_id: sid.clone(),
        })
        .await;

    // Then the dispatch published exactly one provider request.
    let sends: Vec<SendToLlmProvider> = audit.of_type::<SendToLlmProvider>();
    assert_eq!(
        sends.len(),
        1,
        "re-admission with no cancel must not suppress the dispatch"
    );
}

// ── Routing endpoint resolution ─────────────────────────────────────────

/// A services set whose provider config pins `model` to `tag`.
///
/// The pin lives in `providers.toml`, not in session state, so a dispatch
/// test sets it on the registry rather than on the session profile.
async fn services_pinning(model: &str, tag: Option<&str>) -> Services {
    let config = ProvidersConfig {
        providers: std::collections::BTreeMap::from([(
            "openrouter".to_owned(),
            ProviderEntry {
                model_info: Vec::new(),
                backend: "openrouter".to_owned(),
                models: vec![
                    "anthropic/claude-sonnet-4".to_owned(),
                    "openai/gpt-oss-120b".to_owned(),
                ],
                base_url: None,
                api_key_env: None,
                account: None,
                requires_key: false,
                extra_body: None,
                context_length: None,
            },
        )]),
        aliases: vec![],
        default_provider: None,
        endpoint_defaults: tag.map_or_default(|tag| {
            vec![jinn_kernel::EndpointDefault {
                model: model.to_owned(),
                tag: tag.to_owned(),
            }]
        }),
    };
    let (bus, _audit) = jinn_kernel::BusService::new_recording();
    let services = Services::new_fake_with_bus(bus).await;
    services
        .provider_registry
        .replace(jinn_kernel::ProviderRegistry::from_config(config).expect("registry"));
    services
}

/// Services whose registry seeds each of `seeds` as `(model, tag)`.
///
/// The fixture the one-seed `services_pinning` cannot express: two models
/// of one provider, each with its own row.
#[must_use]
async fn services_seeding(seeds: &[(&str, &str)]) -> Services {
    let config = ProvidersConfig {
        providers: std::collections::BTreeMap::from([(
            "openrouter".to_owned(),
            ProviderEntry {
                model_info: Vec::new(),
                backend: "openrouter".to_owned(),
                models: vec![
                    "anthropic/claude-sonnet-4".to_owned(),
                    "openai/gpt-oss-120b".to_owned(),
                ],
                base_url: None,
                api_key_env: None,
                account: None,
                requires_key: false,
                extra_body: None,
                context_length: None,
            },
        )]),
        aliases: vec![],
        default_provider: None,
        endpoint_defaults: seeds
            .iter()
            .map(|(model, tag)| jinn_kernel::EndpointDefault {
                model: (*model).to_owned(),
                tag: (*tag).to_owned(),
            })
            .collect(),
    };
    let (bus, _audit) = jinn_kernel::BusService::new_recording();
    let services = Services::new_fake_with_bus(bus).await;
    services
        .provider_registry
        .replace(jinn_kernel::ProviderRegistry::from_config(config).expect("registry"));
    services
}

/// A queue actor on `services`, with `sid`'s model set to `model`.
fn actor_on(services: Services, model: &str) -> (QueueActor, State, SessionId, BusAudit) {
    let (bus, audit) = jinn_kernel::BusService::new_recording();
    let mut services = services;
    services.bus = bus.clone();
    let _ = jinn_context_assembly::service::ensure_spawned(&services.trouper_system);
    let state = State::new(AppState::default_with_scope_focus());
    let sid = session_id();
    {
        let mut state = state.write();
        let session = state.session_mut_or_create(&sid);
        session.profile_mut().model =
            jinn_core_types::model_selection::ModelSelection::Single(model.to_owned());
    }
    (
        QueueActor {
            state: state.clone(),
            services,
        },
        state,
        sid,
        audit,
    )
}

/// Two models of one provider, each seeded to the other's endpoint tag, so a
/// seed read through anything the two share would return the wrong one.
const SEEDED_A: &str = "openrouter/anthropic/claude-sonnet-4";
const SEEDED_B: &str = "openrouter/openai/gpt-oss-120b";

#[rstest::rstest]
#[tokio::test]
#[case::model_a(SEEDED_A, "foo")]
#[case::model_b(SEEDED_B, "bar")]
async fn each_of_two_seeded_models_sends_its_own_seed(
    #[case] model: &'static str,
    #[case] tag: &'static str,
) {
    // Given both models seeded, each to the tag the other also serves.
    let services = services_seeding(&[(SEEDED_A, "foo"), (SEEDED_B, "bar")]).await;
    let (actor, _state, sid, audit) = actor_on(services, model);

    // When a session on this model dispatches.
    actor
        .dispatch_user_message(&sid, &ChatEntry::user("hello"), StreamOrigin::User)
        .await;

    // Then the request carries this model's seed and not the other's.
    let [send] = audit
        .of_type::<SendToLlmProvider>()
        .try_into()
        .expect("the dispatch published exactly one request");
    assert_eq!(send.endpoint_tag.as_deref(), Some(tag));
}

#[rstest::rstest]
#[tokio::test]
async fn dispatch_forces_the_endpoint_pinned_for_the_model() {
    // Given a provider config pinning the model to an upstream.
    let services = services_pinning(PINNED_MODEL, Some("anthropic")).await;
    let (actor, _state, sid, audit) = actor_on(services, PINNED_MODEL);

    // When dispatching a user message.
    actor
        .dispatch_user_message(&sid, &ChatEntry::user("hello"), StreamOrigin::User)
        .await;

    // Then the send carries the pinned routing tag.
    let sends: Vec<SendToLlmProvider> = audit.of_type::<SendToLlmProvider>();
    assert_eq!(
        sends.first().expect("one send").endpoint_tag.as_deref(),
        Some("anthropic")
    );
}

#[rstest::rstest]
#[tokio::test]
async fn dispatch_routes_through_the_sessions_endpoint_override_not_the_pin() {
    // Given a provider config pinning the model to one upstream, and a
    // session that asked for a different route.
    let services = services_pinning(PINNED_MODEL, Some("anthropic")).await;
    let (actor, state, sid, audit) = actor_on(services, PINNED_MODEL);
    state
        .write()
        .session_mut_or_create(&sid)
        .set_endpoint_override(Some("pearl-research/fp4".to_owned()));

    // When dispatching the session's first turn.
    actor
        .dispatch_user_message(&sid, &ChatEntry::user("hello"), StreamOrigin::User)
        .await;

    // Then the send carries the session's route, not the pin.
    let sends: Vec<SendToLlmProvider> = audit.of_type::<SendToLlmProvider>();
    assert_eq!(
        sends.first().expect("one send").endpoint_tag.as_deref(),
        Some("pearl-research/fp4"),
        "the first turn must honor the session's endpoint override"
    );
}

#[rstest::rstest]
#[tokio::test]
async fn dispatch_auto_routes_a_model_with_no_pinned_endpoint() {
    // Given a provider config with no endpoint pins.
    let services = services_pinning(PINNED_MODEL, None).await;
    let (actor, _state, sid, audit) = actor_on(services, PINNED_MODEL);

    // When dispatching a user message.
    actor
        .dispatch_user_message(&sid, &ChatEntry::user("hello"), StreamOrigin::User)
        .await;

    // Then the send forces no upstream, leaving OpenRouter to auto-route.
    let sends: Vec<SendToLlmProvider> = audit.of_type::<SendToLlmProvider>();
    assert!(
        sends.first().expect("one send").endpoint_tag.is_none(),
        "a model with no [[endpoint_defaults]] row must auto-route"
    );
}

/// A session on `OTHER_MODEL` that chose the route `tag` while it was on
/// `PINNED_MODEL`, as a model picker's confirm leaves it.
async fn routed_then_switched(tag: &str) -> (QueueActor, State, SessionId, BusAudit) {
    let (actor, state, sid, audit) =
        actor_on(services_pinning(PINNED_MODEL, None).await, PINNED_MODEL);
    {
        let mut state = state.write();
        let session = state.session.get_mut(&sid).expect("session");
        session.set_endpoint_override(Some(tag.to_owned()));
        session.set_model(jinn_core_types::model_selection::ModelSelection::Single(
            OTHER_MODEL.to_owned(),
        ));
    }
    (actor, state, sid, audit)
}

#[rstest::rstest]
#[tokio::test]
async fn a_route_chosen_on_another_model_is_not_sent_on_this_one() {
    // Given a registry seeding neither model, and a session that chose a
    // route on model A before switching to model B.
    let (actor, _state, sid, audit) = routed_then_switched("foo").await;

    // When B's turn is dispatched.
    actor
        .dispatch_user_message(&sid, &ChatEntry::user("hello"), StreamOrigin::User)
        .await;

    // Then the request names no routing tag: B follows its own seed, which
    // is auto-route here, and A's route stays A's.
    let sends: Vec<SendToLlmProvider> = audit.of_type::<SendToLlmProvider>();
    assert!(
        sends.first().expect("one send").endpoint_tag.is_none(),
        "a route chosen on another model must not be sent"
    );
}

#[rstest::rstest]
#[tokio::test]
async fn a_route_is_sent_again_once_the_session_returns_to_its_model() {
    // Given a session that chose a route on model A and switched to model B.
    let (actor, state, sid, audit) = routed_then_switched("foo").await;

    // When it switches back to A and A's turn is dispatched.
    state
        .write()
        .session
        .get_mut(&sid)
        .expect("session")
        .set_model(jinn_core_types::model_selection::ModelSelection::Single(
            PINNED_MODEL.to_owned(),
        ));
    actor
        .dispatch_user_message(&sid, &ChatEntry::user("hello"), StreamOrigin::User)
        .await;

    // Then the request carries the route chosen for A, with no seed involved.
    let sends: Vec<SendToLlmProvider> = audit.of_type::<SendToLlmProvider>();
    assert_eq!(
        sends.first().expect("one send").endpoint_tag.as_deref(),
        Some("foo")
    );
}

#[rstest::rstest]
#[tokio::test]
async fn dispatch_ignores_a_pin_keyed_to_a_different_model() {
    // Given a provider config pinning one model.
    let services = services_pinning("openrouter/some-other-model", Some("anthropic")).await;

    // And a session on a different model.
    let (actor, _state, sid, audit) = actor_on(services, PINNED_MODEL);

    // When dispatching a user message.
    actor
        .dispatch_user_message(&sid, &ChatEntry::user("hello"), StreamOrigin::User)
        .await;

    // Then no upstream is forced — the pin belongs to another model.
    let sends: Vec<SendToLlmProvider> = audit.of_type::<SendToLlmProvider>();
    assert!(
        sends.first().expect("one send").endpoint_tag.is_none(),
        "a pin keyed to another model must not apply"
    );
}

#[rstest::rstest]
#[tokio::test]
async fn dispatch_does_not_force_an_endpoint_for_an_alloy() {
    // Given a provider config pinning one model.
    let services = services_pinning(PINNED_MODEL, Some("anthropic")).await;
    let (bus, audit) = jinn_kernel::BusService::new_recording();
    let mut services = services;
    services.bus = bus.clone();
    let _ = jinn_context_assembly::service::ensure_spawned(&services.trouper_system);
    let state = State::new(AppState::default_with_scope_focus());
    let sid = session_id();
    {
        let mut state = state.write();
        let session = state.session_mut_or_create(&sid);
        session.profile_mut().model = jinn_core_types::model_selection::ModelSelection::Alloy {
            models: vec![PINNED_MODEL.to_owned()],
            strategy: jinn_core_types::AlloyStrategy::RoundRobin { index: 0 },
        };
    }
    let actor = QueueActor {
        state: state.clone(),
        services,
    };

    // When dispatching a user message.
    actor
        .dispatch_user_message(&sid, &ChatEntry::user("hello"), StreamOrigin::User)
        .await;

    // Then no upstream is forced — an alloy chooses its own routing.
    let sends: Vec<SendToLlmProvider> = audit.of_type::<SendToLlmProvider>();
    assert!(
        sends.first().expect("one send").endpoint_tag.is_none(),
        "an alloy must never have a pinned endpoint forced"
    );
}

#[rstest::rstest]
#[tokio::test]
async fn dispatch_user_message_refuses_a_sign_in_model_with_no_sign_in() {
    // Given a session on an openai-sub model, and nobody signed in.
    let (actor, state, audit) = create_actor().await;
    register_responses_model(&actor.services, "gpt-5");
    let sid = session_id();
    {
        let mut state = state.write();
        let session = state.session_mut_or_create(&sid);
        session.profile_mut().model =
            jinn_core_types::model_selection::ModelSelection::Single("openai/gpt-5".to_owned());
    }

    // When dispatching a user message.
    actor
        .dispatch_user_message(&sid, &ChatEntry::user("hello"), StreamOrigin::User)
        .await;

    // Then an Error entry names the fix, and no request went out.
    let errors = error_texts(&state, &sid);
    assert!(
        errors.iter().any(|t| t.contains("jinn auth login openai")),
        "the refusal names the fix: {errors:?}"
    );
    assert!(
        audit.of_type::<SendToLlmProvider>().is_empty(),
        "no provider request is published"
    );
}

#[rstest::rstest]
#[tokio::test]
async fn dispatch_user_message_sign_in_refusal_settles_the_minted_turn() {
    // Given a session on an openai-sub model, and nobody signed in.
    let (actor, state, audit) = create_actor().await;
    register_responses_model(&actor.services, "gpt-5");
    let sid = session_id();
    {
        let mut state = state.write();
        let session = state.session_mut_or_create(&sid);
        session.profile_mut().model =
            jinn_core_types::model_selection::ModelSelection::Single("openai/gpt-5".to_owned());
    }

    // When dispatching a user message.
    actor
        .dispatch_user_message(&sid, &ChatEntry::user("hello"), StreamOrigin::User)
        .await;

    // Then the ledger reads the turn as settled, and the session-side
    // settle was asked for — once, with no provider request.
    assert_eq!(actor.services.turn_ledger.view(&sid), PhaseView::Idle);
    assert_eq!(
        audit.of_type::<SettleUndispatchedTurn>().len(),
        1,
        "exactly one session-side settle"
    );
    assert!(
        audit.of_type::<SendToLlmProvider>().is_empty(),
        "no provider request is published"
    );
}

#[rstest::rstest]
#[tokio::test]
async fn dispatch_user_message_freehand_refusal_settles_the_minted_turn() {
    // Given a signed-in, self-editing session whose model is on the Responses backend.
    let (actor, state, audit) = create_actor().await;
    register_responses_model(&actor.services, "gpt-5");
    sign_in(&actor.services);
    catalog_with_freehand(&state);
    let sid = session_id();
    {
        let mut state = state.write();
        let session = state.session_mut_or_create(&sid);
        session.profile_mut().model =
            jinn_core_types::model_selection::ModelSelection::Single("openai/gpt-5".to_owned());
        session.profile_mut().system_template = "freehand".to_owned();
    }

    // When dispatching a user message.
    actor
        .dispatch_user_message(
            &sid,
            &ChatEntry::user("edit my context"),
            StreamOrigin::User,
        )
        .await;

    // Then the ledger reads the turn as settled, and the session-side
    // settle was asked for — once, with no provider request.
    assert_eq!(actor.services.turn_ledger.view(&sid), PhaseView::Idle);
    assert_eq!(
        audit.of_type::<SettleUndispatchedTurn>().len(),
        1,
        "exactly one session-side settle"
    );
    assert!(
        audit.of_type::<SendToLlmProvider>().is_empty(),
        "no provider request is published"
    );
}

#[rstest::rstest]
#[tokio::test]
async fn dispatch_turn_sign_in_refusal_settles_the_turn_the_session_actor_minted() {
    // Given a session on an openai-sub model nobody is signed in to, whose
    // turn the session actor already minted and handed over.
    let (actor, state, audit) = create_actor().await;
    register_responses_model(&actor.services, "gpt-5");
    let sid = session_id();
    {
        let mut state = state.write();
        let session = state.session_mut_or_create(&sid);
        session.profile_mut().model =
            jinn_core_types::model_selection::ModelSelection::Single("openai/gpt-5".to_owned());
        session.push_entry(ChatEntry::user("hello"));
    }
    mint_live_generation(&actor.services, &sid);
    assert_ne!(actor.services.turn_ledger.view(&sid), PhaseView::Idle);

    // When the queue actor dispatches the prepared turn.
    actor.dispatch_prepared(&sid).await;

    // Then the ledger reads the turn as settled, and the session-side
    // settle was asked for — once, with no provider request.
    assert_eq!(actor.services.turn_ledger.view(&sid), PhaseView::Idle);
    assert_eq!(
        audit.of_type::<SettleUndispatchedTurn>().len(),
        1,
        "exactly one session-side settle"
    );
    assert!(
        audit.of_type::<SendToLlmProvider>().is_empty(),
        "no provider request is published"
    );
}

#[rstest::rstest]
#[tokio::test]
async fn dispatch_user_message_is_not_refused_once_the_account_is_signed_in() {
    // Given a session on an openai-sub model, and its account signed in.
    let (actor, state, audit) = create_actor().await;
    register_responses_model(&actor.services, "gpt-5");
    sign_in(&actor.services);
    let sid = session_id();
    {
        let mut state = state.write();
        let session = state.session_mut_or_create(&sid);
        session.profile_mut().model =
            jinn_core_types::model_selection::ModelSelection::Single("openai/gpt-5".to_owned());
    }

    // When dispatching a user message.
    actor
        .dispatch_user_message(&sid, &ChatEntry::user("hello"), StreamOrigin::User)
        .await;

    // Then no sign-in error was pushed, and the request went out.
    let errors = error_texts(&state, &sid);
    assert!(
        !errors.iter().any(|t| t.contains("jinn auth login")),
        "no sign-in error: {errors:?}"
    );
    assert!(
        !audit.of_type::<SendToLlmProvider>().is_empty(),
        "the request is published"
    );
}

/// Every `Error` entry text in the session's history.
fn error_texts(state: &State, sid: &SessionId) -> Vec<String> {
    let state = state.read();
    state
        .session(sid)
        .history()
        .iter()
        .filter_map(|e| match &e.kind {
            jinn_kernel::protocol::ChatEntryKind::Error(text) => Some(text.clone()),
            _ => None,
        })
        .collect()
}
