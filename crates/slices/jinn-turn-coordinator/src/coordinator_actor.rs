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
use jinn_turn_coordinator_msg::{DispatchPrepared, RegisterToolBatch};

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
    pub(super) state: State,
    /// Runtime services: the bus, the turn ledger, config, paths, cells.
    pub(super) services: Services,
    /// The per-session lifecycle flags.
    pub(super) turns: TurnStates,
    /// The handoff recap prompt: the launch copy, re-read at point of use
    /// with this as the last-good fallback.
    pub(super) handoff_prompt: String,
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
        Err(error_stack::IntoReport::into_report(RegistryError::InvalidSpec).attach("CoordinatorActor is spawned via init_with"))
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
    pub fn spawn(system: &ActorSystem, state: State, services: Services, handoff_prompt: String) -> ActorPath {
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
                        Ok(Self { state, services, turns: TurnStates::default(), handoff_prompt })
                    })
                }
            })
            // Turn starts and resumes: the session actor's prepared hand-off.
            .handles::<DispatchPrepared>()
            // Turn ends.
            .handles::<CancelTurn>()
            // Work facts.
            .handles::<StreamCompleted>()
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
            .mailbox(COORDINATOR_MAILBOX_CAPACITY, trouper::inbox::OverloadPolicy::Block)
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

impl MsgHandler<jinn_turn_coordinator_msg::ContinuationFooter> for CoordinatorActor {
    async fn handle(&mut self, msg: &jinn_turn_coordinator_msg::ContinuationFooter, _ctx: &mut MsgCtx<'_>) {
        self.on_continuation_footer(msg).await;
    }
}

impl MsgHandler<SessionPhaseChanged> for CoordinatorActor {
    /// An `→ Idle` transition drains the session's queued work: steering
    /// first, then the turn queue.
    async fn handle(&mut self, msg: &SessionPhaseChanged, _ctx: &mut MsgCtx<'_>) {
        if msg.new_phase == jinn_slices::PhaseView::Idle {
            self.on_idle(&msg.session_id).await;
        }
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
        self.on_tool_execution_completed(&msg.session_id, &msg.result.tool_call_id).await;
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
