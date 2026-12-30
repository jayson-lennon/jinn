//! The turn coordinator actor (trouper port) — the one owner of a turn's
//! lifecycle.
//!
//! Every message that can start, resume, retry, register work into, or end
//! a turn arrives here, and every `SendToLlmProvider`, `TurnCompleted`, and
//! synthesized `StreamCompleted(Canceled)` leaves from here. The actor is
//! deliberately thin: each concern is one module under [`handlers`], and
//! this file is the subscription table that routes a message to it.
//!
//! # State ownership
//!
//! The coordinator owns the per-session lifecycle flags ([`turns::TurnStates`])
//! and the ledger's write side. It reads `State` — the session aggregate's
//! phase projection, in-flight-stream stamp, history tail, work size — and
//! writes only the two projections that mirror its own decisions: the
//! phase (`Streaming` on a mint, `Idle` on a settle) and the stamp a mint
//! arms. It never writes a chat entry; that is a command to the session
//! actor.

use trouper::actor::{ActorPath, MsgHandler, ServiceActor};
use trouper::context::MsgCtx;
use trouper::registry::RegistryError;
use trouper::system::ActorSystem;

use jinn_inference_msg::{CancelTurn, StreamCompleted};
use jinn_kernel::common::actor_deps::BusPublish;
use jinn_kernel::common::services::Services;
use jinn_kernel::common::services::bus_service::BusService;
use jinn_kernel::common::state::State;
use jinn_session_msg::{GiveUpProviderRetries, RetryStalledSession, SessionPhaseChanged};
use jinn_tools_msg::ToolExecutionCompleted;
use jinn_turn_coordinator_msg::{DispatchPrepared, EntryLanded, HistoryFolded, RegisterToolBatch};

use jinn_core_types::turn_identity::TurnToken;

use crate::turns::TurnStates;

/// The coordinator's static trouper path.
pub const COORDINATOR_PATH: &str = "turn-coordinator";

/// The coordinator's mailbox capacity.
///
/// Every stream completion and tool result for every session lands here.
/// A full mailbox would stall a settle; Block policy backpressures the
/// publisher rather than dropping the terminal fact.
pub const COORDINATOR_MAILBOX_CAPACITY: usize = 65_536;

/// The turn coordinator.
pub struct CoordinatorActor {
    /// Shared application state, read for the phase projection, the stamp,
    /// the history tail, and the work size.
    pub state: State,
    /// Runtime services: the bus, the turn ledger, config, paths, cells.
    pub services: Services,
    /// The per-session lifecycle flags.
    pub turns: TurnStates,
    /// The handoff recap prompt: the launch copy, re-read at point of use
    /// with this as the last-good fallback.
    pub handoff_prompt: String,
    /// Continuations staged and receipted, waiting on the session actor's
    /// footer reply before they send. Keyed by session and turn so a
    /// footer for a settled turn finds nothing to send.
    pub pending_sends: parking_lot::Mutex<
        std::collections::HashMap<
            (jinn_core_types::SessionId, TurnToken),
            crate::handlers::dispatch::Staged,
        >,
    >,
    /// Dispatches staged until the session actor's land of the turn's user
    /// entry lands: assembly reads history from `State`, and the land is
    /// the session actor's write on its own mailbox, so a dispatch that
    /// assembled on the publish's next line could read a history without
    /// the turn's own message. Keyed by session and turn so a land for a
    /// settled turn finds nothing to dispatch.
    pub pending_lands: parking_lot::Mutex<
        std::collections::HashMap<
            (jinn_core_types::SessionId, TurnToken),
            jinn_kernel::common::turn_ledger::TurnGrant,
        >,
    >,
    /// Settles staged until the session actor's history fold lands: the
    /// `End` settle reads the history tail for the outcome, and the
    /// `Cancel` settle clears the stream generation the fold finalizes
    /// against, so both wait on `HistoryFolded`. Keyed by session and turn
    /// so a fold for a settled turn finds nothing to settle.
    pub pending_settles: parking_lot::Mutex<
        std::collections::HashMap<
            (jinn_core_types::SessionId, TurnToken),
            jinn_kernel::common::turn_ledger::Next,
        >,
    >,
}

impl BusPublish for CoordinatorActor {
    fn bus(&self) -> &BusService {
        &self.services.bus
    }
}

impl ServiceActor for CoordinatorActor {
    #[expect(
        clippy::unused_async_trait_impl,
        reason = "trait contract: init is never called (spawn uses init_with)"
    )]
    async fn init(_args: &trouper::json::Json) -> Result<Self, error_stack::Report<RegistryError>> {
        Err(
            error_stack::IntoReport::into_report(RegistryError::InvalidSpec)
                .attach("CoordinatorActor is spawned via init_with"),
        )
    }
}

/// The coordinator's construction dependencies.
#[derive(Clone)]
pub struct CoordinatorActorDeps {
    /// The shared state and services.
    pub deps: jinn_kernel::common::actor_deps::ActorDeps,
    /// The shared session aggregate.
    pub state: State,
    /// The handoff recap prompt, loaded at launch.
    pub handoff_prompt: String,
}

impl CoordinatorActor {
    /// Spawns the actor at its static path. Live on return: the
    /// subscription table below is the readiness point.
    ///
    /// `handoff_prompt` is the launch copy of the recap prompt — the
    /// last-good fallback the point-of-use reload falls back to.
    ///
    /// # Panics
    ///
    /// Panics if the path is already taken — a wiring bug at composition.
    #[expect(
        clippy::needless_pass_by_value,
        reason = "port convention: spawn takes owned deps and clones into init_with"
    )]
    pub fn spawn(
        system: &ActorSystem,
        state: State,
        services: Services,
        handoff_prompt: String,
    ) -> ActorPath {
        trouper::builder::spawn_service_builder::<Self>(system)
            .at(ActorPath::new(COORDINATOR_PATH))
            .init_with({
                let state = state.clone();
                let services = services.clone();
                move || {
                    let state = state.clone();
                    let services = services.clone();
                    let handoff_prompt = handoff_prompt.clone();
                    Box::pin(async move {
                        Ok(Self {
                            state,
                            services,
                            turns: TurnStates::default(),
                            handoff_prompt,
                            pending_sends: parking_lot::Mutex::default(),
                            pending_lands: parking_lot::Mutex::default(),
                            pending_settles: parking_lot::Mutex::default(),
                        })
                    })
                }
            })
            // Turn starts and resumes: the session actor's prepared hand-off.
            .handles::<DispatchPrepared>()
            // Turn ends.
            .handles::<CancelTurn>()
            // Work facts.
            .handles::<StreamCompleted>()
            .handles::<HistoryFolded>()
            .handles::<EntryLanded>()
            .handles::<ToolExecutionCompleted>()
            .handles::<RegisterToolBatch>()
            // Watchdog controls.
            .handles::<RetryStalledSession>()
            .handles::<GiveUpProviderRetries>()
            // The idle projection's own echo: the queue drain's trigger.
            .handles::<SessionPhaseChanged>()
            // The continuation's pre-dispatch history step answers with
            // the footer its request carries.
            .handles::<jinn_turn_coordinator_msg::ContinuationFooter>()
            // The continuation's history step and any fired gate answer
            // with these; the continuation stages on them.
            .handles::<jinn_turn_coordinator_msg::ContinuationPrepared>()
            .handles::<jinn_turn_coordinator_msg::GateLanded>()
            .handles::<jinn_turn_coordinator_msg::RewindApplied>()
            .mailbox(
                COORDINATOR_MAILBOX_CAPACITY,
                trouper::inbox::OverloadPolicy::Block,
            )
            .start()
    }
}

// ---------------------------------------------------------------------------
// Subscription table — one delegation per handled message.
// ---------------------------------------------------------------------------

impl MsgHandler<DispatchPrepared> for CoordinatorActor {
    /// The session actor landed a turn's history and asks for its dispatch.
    async fn handle(&mut self, msg: &DispatchPrepared, _ctx: &mut MsgCtx<'_>) {
        self.on_dispatch_prepared(msg).await;
    }
}

impl MsgHandler<jinn_turn_coordinator_msg::ContinuationPrepared> for CoordinatorActor {
    async fn handle(
        &mut self,
        msg: &jinn_turn_coordinator_msg::ContinuationPrepared,
        _ctx: &mut MsgCtx<'_>,
    ) {
        self.on_continuation_prepared(msg).await;
    }
}

impl MsgHandler<jinn_turn_coordinator_msg::GateLanded> for CoordinatorActor {
    async fn handle(&mut self, msg: &jinn_turn_coordinator_msg::GateLanded, _ctx: &mut MsgCtx<'_>) {
        self.on_gate_landed(msg).await;
    }
}

impl MsgHandler<jinn_turn_coordinator_msg::RewindApplied> for CoordinatorActor {
    async fn handle(
        &mut self,
        msg: &jinn_turn_coordinator_msg::RewindApplied,
        _ctx: &mut MsgCtx<'_>,
    ) {
        self.on_rewind_applied(msg).await;
    }
}

impl MsgHandler<jinn_turn_coordinator_msg::ContinuationFooter> for CoordinatorActor {
    async fn handle(
        &mut self,
        msg: &jinn_turn_coordinator_msg::ContinuationFooter,
        _ctx: &mut MsgCtx<'_>,
    ) {
        self.on_continuation_footer(msg).await;
    }
}

impl MsgHandler<SessionPhaseChanged> for CoordinatorActor {
    /// An `→ Idle` transition drains the session's queued work: steering
    /// first, then the turn queue.
    async fn handle(&mut self, msg: &SessionPhaseChanged, _ctx: &mut MsgCtx<'_>) {
        self.on_session_phase_changed(msg).await;
    }
}

impl MsgHandler<CancelTurn> for CoordinatorActor {
    async fn handle(&mut self, msg: &CancelTurn, _ctx: &mut MsgCtx<'_>) {
        self.on_cancel_turn(msg).await;
    }
}

impl MsgHandler<StreamCompleted> for CoordinatorActor {
    async fn handle(&mut self, msg: &StreamCompleted, _ctx: &mut MsgCtx<'_>) {
        self.on_stream_completed(msg).await;
    }
}

impl MsgHandler<ToolExecutionCompleted> for CoordinatorActor {
    async fn handle(&mut self, msg: &ToolExecutionCompleted, _ctx: &mut MsgCtx<'_>) {
        self.on_tool_execution_completed(&msg.session_id, &msg.result.tool_call_id)
            .await;
    }
}

impl MsgHandler<HistoryFolded> for CoordinatorActor {
    async fn handle(&mut self, msg: &HistoryFolded, _ctx: &mut MsgCtx<'_>) {
        self.on_history_folded(msg).await;
    }
}

impl MsgHandler<EntryLanded> for CoordinatorActor {
    async fn handle(&mut self, msg: &EntryLanded, _ctx: &mut MsgCtx<'_>) {
        self.on_entry_landed(msg).await;
    }
}

impl MsgHandler<RegisterToolBatch> for CoordinatorActor {
    async fn handle(&mut self, msg: &RegisterToolBatch, _ctx: &mut MsgCtx<'_>) {
        self.on_register_tool_batch(msg).await;
    }
}

impl MsgHandler<RetryStalledSession> for CoordinatorActor {
    async fn handle(&mut self, msg: &RetryStalledSession, _ctx: &mut MsgCtx<'_>) {
        self.on_retry_stalled_session(msg).await;
    }
}

impl MsgHandler<GiveUpProviderRetries> for CoordinatorActor {
    async fn handle(&mut self, msg: &GiveUpProviderRetries, _ctx: &mut MsgCtx<'_>) {
        self.on_give_up_provider_retries(msg).await;
    }
}

/// The in-process surface the session actor's tests drive.
///
/// The session-turn crate holds most of the turn's behavioral contract
/// tests, and a turn is now settled by this actor. Under the
/// `test-support` feature those tests construct the coordinator in
/// process on the same `Services` (and so the same ledger) as the
/// session actor, call a handler directly, and hand the session actor
/// the commands the handler published, read back from the recording
/// bus audit — which is what the bus would have delivered.
#[cfg(feature = "test-support")]
pub mod test_support {
    use super::CoordinatorActor;
    use jinn_core_types::turn_identity::TurnToken;

    use crate::handlers::dispatch::Dispatch;
    use crate::turns::TurnStates;
    use jinn_inference_msg::{CancelTurn, StreamCompleted};
    use jinn_kernel::common::services::Services;
    use jinn_kernel::common::state::State;
    use jinn_session_msg::{GiveUpProviderRetries, RetryStalledSession, SessionPhaseChanged};
    use jinn_tools_msg::ToolExecutionCompleted;
    use jinn_turn_coordinator_msg::DispatchPrepared;
    use jinn_turn_coordinator_msg::RegisterToolBatch;

    impl CoordinatorActor {
        /// A coordinator over the given state and services, holding no
        /// per-session flags and the empty recap prompt.
        #[must_use]
        pub fn for_test(state: State, services: Services) -> Self {
            Self {
                state,
                services,
                turns: TurnStates::default(),
                handoff_prompt: String::new(),
                pending_sends: parking_lot::Mutex::default(),
                pending_lands: parking_lot::Mutex::default(),
                pending_settles: parking_lot::Mutex::default(),
            }
        }

        /// [`super::CoordinatorActor::on_cancel_turn`] for an in-process test.
        /// Routes one bus message to the coordinator the way its
        /// `MsgHandler` impls would, for an in-process test that runs the
        /// two-actor world by hand. Returns whether the type is handled.
        pub async fn test_handle(&self, msg: &(dyn std::any::Any + Send)) -> bool {
            macro_rules! route {
                ($($t:ty => |$s:ident, $m:ident| $call:expr),* $(,)?) => {
                    $(if let Some($m) = msg.downcast_ref::<$t>() { let $s = self; $call.await; return true; })*
                };
            }
            route!(
                jinn_turn_coordinator_msg::DispatchPrepared => |s, m| s.on_dispatch_prepared(m),
                CancelTurn => |s, m| s.on_cancel_turn(m),
                StreamCompleted => |s, m| s.on_stream_completed(m),
                jinn_turn_coordinator_msg::HistoryFolded => |s, m| s.on_history_folded(m),
                jinn_turn_coordinator_msg::EntryLanded => |s, m| s.on_entry_landed(m),
                ToolExecutionCompleted => |s, m| s.on_tool_execution_completed(&m.session_id, &m.result.tool_call_id),
                RegisterToolBatch => |s, m| s.on_register_tool_batch(m),
                RetryStalledSession => |s, m| s.on_retry_stalled_session(m),
                GiveUpProviderRetries => |s, m| s.on_give_up_provider_retries(m),
                SessionPhaseChanged => |s, m| s.on_session_phase_changed(m),
                jinn_turn_coordinator_msg::ContinuationFooter => |s, m| s.on_continuation_footer(m),
                jinn_turn_coordinator_msg::ContinuationPrepared => |s, m| s.on_continuation_prepared(m),
                jinn_turn_coordinator_msg::GateLanded => |s, m| s.on_gate_landed(m),
            );
            false
        }

        pub async fn test_cancel_turn(&self, msg: &CancelTurn) {
            self.on_cancel_turn(msg).await;
        }

        /// [`super::CoordinatorActor::on_stream_completed`] for an in-process test.
        pub async fn test_stream_completed(&self, event: &StreamCompleted) {
            self.on_stream_completed(event).await;
        }

        /// [`super::CoordinatorActor::on_retry_stalled_session`] for an in-process test.
        pub async fn test_retry_stalled_session(&self, msg: &RetryStalledSession) {
            self.on_retry_stalled_session(msg).await;
        }

        /// [`super::CoordinatorActor::on_give_up_provider_retries`] for an in-process test.
        pub async fn test_give_up_provider_retries(&self, msg: &GiveUpProviderRetries) {
            self.on_give_up_provider_retries(msg).await;
        }

        /// [`super::CoordinatorActor::settle`] for an in-process test.
        pub async fn test_settle(
            &self,
            session_id: &jinn_core_types::SessionId,
            turn: TurnToken,
            next: jinn_kernel::common::turn_ledger::Next,
        ) {
            self.settle_now(session_id, turn, next).await;
        }

        /// [`super::CoordinatorActor::continue_tool_loop`] for an in-process test.
        pub async fn test_continue_tool_loop(
            &self,
            session_id: &jinn_core_types::SessionId,
            turn: TurnToken,
        ) {
            self.continue_tool_loop(session_id, turn).await;
        }

        /// [`super::CoordinatorActor::dispatch`] for an in-process test.
        pub async fn test_dispatch(
            &self,
            session_id: &jinn_core_types::SessionId,
            dispatch: Dispatch,
        ) {
            self.dispatch(session_id, dispatch).await;
        }

        /// [`super::CoordinatorActor::on_dispatch_prepared`] for an in-process test.
        pub async fn test_dispatch_prepared(&self, msg: &DispatchPrepared) {
            self.on_dispatch_prepared(msg).await;
        }

        /// Writes a per-session lifecycle flag the way a gate's fire would,
        /// for a test that starts mid-flight.
        pub fn test_set_flag<F>(&self, session_id: &jinn_core_types::SessionId, f: F)
        where
            F: FnOnce(&mut crate::turns::TurnFlags),
        {
            self.turns.with(session_id, f);
        }

        /// Reads a per-session lifecycle flag, for a test's assertion.
        pub fn test_flag<F, R>(&self, session_id: &jinn_core_types::SessionId, f: F) -> R
        where
            F: FnOnce(&crate::turns::TurnFlags) -> R,
        {
            f(&self.turns.get(session_id))
        }

        /// [`super::CoordinatorActor::on_continuation_footer`] for an in-process test.
        pub async fn test_continuation_footer(
            &self,
            msg: &jinn_turn_coordinator_msg::ContinuationFooter,
        ) {
            self.on_continuation_footer(msg).await;
        }

        /// [`super::CoordinatorActor::defer_provider_error_settle`] for an in-process test:
        /// whether the retryable error is held for the watchdog.
        pub fn test_defer_provider_error_settle(&self, event: &StreamCompleted) -> bool {
            self.defer_provider_error_settle(event)
        }

        /// [`super::CoordinatorActor::on_tool_execution_completed`] for an in-process test.
        pub async fn test_tool_execution_completed(
            &self,
            session_id: &jinn_core_types::SessionId,
            tool_call_id: &jinn_core_types::ToolCallId,
        ) {
            self.on_tool_execution_completed(session_id, tool_call_id)
                .await;
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::panic, reason = "test assertions")]
    use super::CoordinatorActor;
    use jinn_core_types::turn_identity::TurnToken;
    use jinn_core_types::{ChatEntry, SessionId};
    use jinn_inference_msg::SendToLlmProvider;
    use jinn_kernel::common::bus::HarnessServices;
    use jinn_slices::PhaseView;
    use jinn_testutil::bus_harness::{TestHarness, await_recorded};
    use jinn_turn_coordinator_msg::{
        DispatchPrepared, EntryLanded, LandUserEntry, PreparedKind, RegisterToolBatch,
    };

    /// A coordinator on a harness bus with the assembly service it asks.
    async fn spawn_coordinator(harness: &TestHarness) -> jinn_kernel::State {
        let services = harness.services().await;
        let _ = jinn_context_assembly::service::ensure_spawned(&services.trouper_system);
        let state = jinn_kernel::State::new(jinn_kernel::AppState::default_with_scope_focus());
        CoordinatorActor::spawn(harness.system(), state.clone(), services, String::new());
        state
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn fresh_user_dispatch_mints_then_waits_for_the_land_before_sending() {
        // Given an idle session and a coordinator on the bus, with the
        // session actor absent — the land it hands off has no answerer.
        let harness = TestHarness::new().await;
        let state = spawn_coordinator(&harness).await;
        let session_id: SessionId = {
            let mut guard = state.write();
            let _ = guard.active_session_mut();
            guard.session.active_session_id().clone()
        };
        let sends = harness.spawn_recorder::<SendToLlmProvider>().await;
        let lands = harness.spawn_recorder::<LandUserEntry>().await;

        // When a fresh user turn is handed off for dispatch.
        harness
            .bus()
            .publish(DispatchPrepared {
                session_id: session_id.clone(),
                turn: TurnToken::default(),
                kind: PreparedKind::FreshUser,
                entry: Some(ChatEntry::user("hello")),
                held: None,
            })
            .await;

        // Then the entry was handed to the session actor, and the session
        // reads `Streaming` — the mint's projection.
        let [landed] = await_recorded(&lands, 1, std::time::Duration::from_secs(10))
            .await
            .try_into()
            .expect("the entry was handed to the session actor once");
        let phase = state
            .read()
            .session
            .get(&session_id)
            .map(jinn_kernel::ChatSessionState::phase);
        assert_eq!(phase, Some(PhaseView::Streaming), "the mint's projection");
        // And no provider request exists: the dispatch waits on the land.
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        assert!(
            sends.drain().is_empty(),
            "no provider request before the entry lands"
        );

        // When the session actor answers that the entry has landed.
        harness
            .bus()
            .publish(EntryLanded {
                session_id: session_id.clone(),
                turn: landed.turn,
                refused: false,
            })
            .await;

        // Then exactly one provider request follows.
        let sent = await_recorded(&sends, 1, std::time::Duration::from_secs(10)).await;
        assert_eq!(sent.len(), 1, "exactly one provider request after the land");
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn fresh_user_dispatch_without_an_entry_mints_nothing() {
        // Given a coordinator and an idle session.
        let harness = TestHarness::new().await;
        let state = spawn_coordinator(&harness).await;
        let session_id: SessionId = {
            let mut guard = state.write();
            let _ = guard.active_session_mut();
            guard.session.active_session_id().clone()
        };
        let sends = harness.spawn_recorder::<SendToLlmProvider>().await;

        // When a fresh user handoff carries no entry.
        harness
            .bus()
            .publish(DispatchPrepared {
                session_id: session_id.clone(),
                turn: TurnToken::default(),
                kind: PreparedKind::FreshUser,
                entry: None,
                held: None,
            })
            .await;
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;

        // Then nothing was sent and the session stays `Idle`.
        assert!(
            sends.drain().is_empty(),
            "no provider request without an entry"
        );
        assert_eq!(
            state
                .read()
                .session
                .get(&session_id)
                .map(jinn_kernel::ChatSessionState::phase),
            Some(PhaseView::Idle),
            "a handoff with nothing to send mints no turn"
        );
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn register_tool_batch_answers_registered_for_a_live_turn() {
        // Given a coordinator over a session with a minted, undispatched turn.
        let harness = TestHarness::new().await;
        let services = harness.services().await;
        let _ = jinn_context_assembly::service::ensure_spawned(&services.trouper_system);
        let state = jinn_kernel::State::new(jinn_kernel::AppState::default_with_scope_focus());
        CoordinatorActor::spawn(
            harness.system(),
            state.clone(),
            services.clone(),
            String::new(),
        );
        let session_id: SessionId = {
            let mut guard = state.write();
            let _ = guard.active_session_mut();
            guard.session.active_session_id().clone()
        };
        let _grant = services
            .turn_ledger
            .mint(
                &session_id,
                jinn_kernel::common::turn_ledger::MintKind::FreshTurn,
            )
            .expect("fixture mint");
        let turn = services.turn_ledger.live(&session_id).expect("live").turn;
        let answers = harness.spawn_recorder::<RegisterToolBatch>().await;

        // When the orchestrator asks to register one call.
        harness
            .bus()
            .publish(RegisterToolBatch {
                session_id: session_id.clone(),
                turn,
                call_ids: vec!["tc-1".into()],
            })
            .await;
        let _ = await_recorded(&answers, 1, std::time::Duration::from_secs(5)).await;

        // Then the call is open on the ledger.
        assert_eq!(
            services
                .turn_ledger
                .open_calls(&session_id)
                .map(|c| c.len()),
            Some(1),
            "the call registered as open work"
        );
    }
}
