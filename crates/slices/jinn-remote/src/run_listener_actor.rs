//! One-shot completion listener for a `POST /run` session.
//!
//! Bridges `TurnCompleted` bus traffic to the awaiting `/run` handler
//! through a oneshot channel. Spawned *before* the run's `SessionCreated`
//! is published so no completion can slip past the subscription. Forwards
//! the first **terminal** outcome for its session — `RuleIntercepted` and
//! `LoopRetried` arrive on the same event but rewind and re-dispatch the
//! turn rather than end it — and then stops itself.
//!
//! Modeled on the `spawn_subagent` tool's phase listener: the spawn call
//! is the readiness point, and a closed channel (the handler's future was
//! dropped) is the abort path, noticed on the next bus traffic.

use std::sync::atomic::{AtomicU64, Ordering};

use jinn_core_types::SessionId;
use jinn_session_msg::TurnCompleted;
use jinn_session_msg::TurnOutcome;
use jinn_slices::bus::BusService;
use trouper::actor::ActorPath;
use trouper::actor::MsgHandler;
use trouper::actor::ServiceActor;
use trouper::context::MsgCtx;
use trouper::registry::RegistryError;
use trouper::system::ActorSystem;

/// Dependencies for spawning a [`RunCompletionListenerActor`].
#[derive(Debug)]
pub struct RunCompletionListenerDeps {
    /// The system to spawn onto (the same fabric `bus` publishes through).
    pub system: ActorSystem,
    /// The bus to subscribe with.
    pub bus: BusService,
    /// The run session whose terminal outcome is awaited.
    pub run_id: SessionId,
    /// Sender half of the completion channel; forwarded on the first
    /// terminal `TurnCompleted` for `run_id`.
    pub completion: tokio::sync::oneshot::Sender<TurnOutcome>,
}

/// A one-shot actor that awaits a single run session's terminal
/// `TurnCompleted`. See the [module docs](self) for the lifecycle.
#[derive(Debug)]
pub struct RunCompletionListenerActor {
    run_id: SessionId,
    completion: Option<tokio::sync::oneshot::Sender<TurnOutcome>>,
}

impl ServiceActor for RunCompletionListenerActor {
    #[expect(
        clippy::unused_async_trait_impl,
        reason = "ServiceActor::init is async by trait contract; this impl never awaits"
    )]
    async fn init(_args: &trouper::json::Json) -> Result<Self, error_stack::Report<RegistryError>> {
        // Never called: spawned via `init_with` (typed deps cannot ride
        // JSON args).
        Err(error_stack::Report::new(RegistryError::InvalidSpec)
            .attach("RunCompletionListenerActor spawns via init_with"))
    }
}

impl RunCompletionListenerActor {
    /// Spawns the listener onto the trouper system.
    ///
    /// Returns only after the subscription is live: the `/run` handler
    /// publishes `SessionCreated` and the prompt only after this call,
    /// closing the event-ordering race.
    pub fn spawn(deps: RunCompletionListenerDeps) -> ActorPath {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let path = ActorPath::new(format!(
            "jinn.remote.run-completion-listener.{}",
            SEQ.fetch_add(1, Ordering::SeqCst)
        ));
        trouper::builder::spawn_service_builder::<Self>(&deps.system)
            .at(path.clone())
            .init_with({
                let run_id = deps.run_id.clone();
                let completion = deps.completion;
                move || {
                    let run_id = run_id.clone();
                    let completion = completion;
                    Box::pin(async move {
                        Ok(Self {
                            run_id,
                            completion: Some(completion),
                        })
                    })
                }
            })
            .handles::<TurnCompleted>()
            .mailbox(64, trouper::inbox::OverloadPolicy::Block)
            .start();
        // The declaration is the readiness point.
        path
    }
}

impl MsgHandler<TurnCompleted> for RunCompletionListenerActor {
    async fn handle(&mut self, msg: &TurnCompleted, ctx: &mut MsgCtx<'_>) {
        // Abort path: the awaiting handler's future was dropped (the HTTP
        // client vanished), closing the channel. Nothing left to signal —
        // stop listening. Bus traffic gives us the chance to notice.
        if self
            .completion
            .as_ref()
            .is_none_or(tokio::sync::oneshot::Sender::is_closed)
        {
            ctx.stop_self();
            return;
        }
        if msg.session_id != self.run_id || !msg.outcome.is_terminal() {
            return;
        }
        if let Some(completion) = self.completion.take() {
            let _ = completion.send(msg.outcome);
        }
        ctx.stop_self();
    }
}
