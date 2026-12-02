//! The run's discovery settle gate.
//!
//! `SessionCreated` starts the run session's discovery: the context-files
//! scan, the skills scan, the prompt-template scan, and the MCP server
//! actors for its enabled set. The prompt dispatches once those have had a
//! bounded chance to land, so the first prompt is complete. The gate only
//! *delays* — it never fails the run.
//!
//! This is a local port of the `spawn_subagent` tool's settle listener:
//! that one lives in the tools slice's implementation crate, which a leaf
//! slice cannot depend on. The ledger semantics are identical — the three
//! scans must arrive and every expected MCP server must reach `Running` or
//! `Dead`; `Starting` is in-flight and never settles.

use std::collections::BTreeSet;
use std::time::Duration;

use jinn_core_types::SessionId;
use jinn_mcp_msg::McpConnectionStatus;
use jinn_mcp_msg::McpServerStatus;
use jinn_session_init_msg::ContextFilesLoaded;
use jinn_session_init_msg::PromptTemplatesLoaded;
use jinn_skills_msg::SkillsLoaded;
use trouper::actor::ActorPath;
use trouper::actor::MsgHandler;
use trouper::actor::ServiceActor;
use trouper::context::MsgCtx;
use trouper::registry::RegistryError;
use trouper::system::ActorSystem;

/// A one-shot actor that awaits a single run session's discovery quorum.
#[derive(Debug)]
struct RunSettleListenerActor {
    run_id: SessionId,
    /// Servers still awaiting a terminal status; shrinks to empty.
    pending_servers: BTreeSet<String>,
    settled: Option<tokio::sync::oneshot::Sender<()>>,
    context_files_done: bool,
    skills_done: bool,
    prompt_templates_done: bool,
}

impl ServiceActor for RunSettleListenerActor {
    #[expect(
        clippy::unused_async_trait_impl,
        reason = "ServiceActor::init is async by trait contract; this impl never awaits"
    )]
    async fn init(_args: &trouper::json::Json) -> Result<Self, error_stack::Report<RegistryError>> {
        Err(error_stack::Report::new(RegistryError::InvalidSpec)
            .attach("RunSettleListenerActor spawns via init_with"))
    }
}

impl RunSettleListenerActor {
    /// Spawns the listener; returns once its four subscriptions are live.
    fn spawn(
        system: &ActorSystem,
        run_id: &SessionId,
        expected_servers: &BTreeSet<String>,
        settled: tokio::sync::oneshot::Sender<()>,
    ) -> ActorPath {
        use std::sync::atomic::{AtomicU64, Ordering};
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let path = ActorPath::new(format!(
            "jinn.remote.run-settle-listener.{}",
            SEQ.fetch_add(1, Ordering::SeqCst)
        ));
        trouper::builder::spawn_service_builder::<Self>(system)
            .at(path.clone())
            .init_with({
                let run_id = run_id.clone();
                let pending_servers = expected_servers.clone();
                move || {
                    let run_id = run_id.clone();
                    Box::pin(async move {
                        Ok(Self {
                            run_id,
                            pending_servers,
                            settled: Some(settled),
                            context_files_done: false,
                            skills_done: false,
                            prompt_templates_done: false,
                        })
                    })
                }
            })
            .handles::<ContextFilesLoaded>()
            .handles::<SkillsLoaded>()
            .handles::<PromptTemplatesLoaded>()
            .handles::<McpServerStatus>()
            .mailbox(64, trouper::inbox::OverloadPolicy::Block)
            .start();
        path
    }

    /// Abort path: the awaiting `/run` future was dropped, closing the
    /// channel. Nothing left to signal — stop listening.
    fn aborted(&self, ctx: &mut MsgCtx<'_>) -> bool {
        let closed = self
            .settled
            .as_ref()
            .is_none_or(tokio::sync::oneshot::Sender::is_closed);
        if closed {
            ctx.stop_self();
        }
        closed
    }

    /// Settles when every ledger entry is resolved.
    fn check(&mut self, ctx: &mut MsgCtx<'_>) {
        let quorum_met = self.context_files_done
            && self.skills_done
            && self.prompt_templates_done
            && self.pending_servers.is_empty();
        if quorum_met {
            if let Some(settled) = self.settled.take() {
                let _ = settled.send(());
            }
            ctx.stop_self();
        }
    }
}

impl MsgHandler<ContextFilesLoaded> for RunSettleListenerActor {
    async fn handle(&mut self, msg: &ContextFilesLoaded, ctx: &mut MsgCtx<'_>) {
        if self.aborted(ctx) || msg.session_id != self.run_id {
            return;
        }
        self.context_files_done = true;
        self.check(ctx);
    }
}

impl MsgHandler<SkillsLoaded> for RunSettleListenerActor {
    async fn handle(&mut self, msg: &SkillsLoaded, ctx: &mut MsgCtx<'_>) {
        if self.aborted(ctx) || msg.session_id != self.run_id {
            return;
        }
        self.skills_done = true;
        self.check(ctx);
    }
}

impl MsgHandler<PromptTemplatesLoaded> for RunSettleListenerActor {
    async fn handle(&mut self, msg: &PromptTemplatesLoaded, ctx: &mut MsgCtx<'_>) {
        if self.aborted(ctx) || msg.session_id != self.run_id {
            return;
        }
        self.prompt_templates_done = true;
        self.check(ctx);
    }
}

impl MsgHandler<McpServerStatus> for RunSettleListenerActor {
    async fn handle(&mut self, msg: &McpServerStatus, ctx: &mut MsgCtx<'_>) {
        if self.aborted(ctx) || msg.session_id != self.run_id {
            return;
        }
        if matches!(
            msg.status,
            McpConnectionStatus::Running | McpConnectionStatus::Dead
        ) {
            self.pending_servers.remove(&msg.server);
        }
        self.check(ctx);
    }
}

/// Waits until the run's discovery quorum settles, or `budget` expires —
/// whichever comes first. Either way the caller proceeds to dispatch.
///
/// Spawned *before* `SessionCreated` would be too early to matter and
/// *after* it would race the scans; the caller publishes `SessionCreated`
/// first and this immediately after, which is the `spawn_subagent` order
/// and the one the scan workers' publish timing tolerates.
pub(crate) async fn await_discovery_settlement(
    system: &ActorSystem,
    run_id: &SessionId,
    expected_servers: &BTreeSet<String>,
    budget: Duration,
) {
    let (settled_tx, settled_rx) = tokio::sync::oneshot::channel();
    let listener = RunSettleListenerActor::spawn(system, run_id, expected_servers, settled_tx);
    // Ok(quorum met) or Err(budget elapsed): both proceed. On expiry the
    // receiver drops with this future and the listener notices the closed
    // channel on its next event.
    let _ = tokio::time::timeout(budget, settled_rx).await;
    // Stop a listener that lingered past the budget. Idempotent: it
    // already self-stopped on quorum.
    system.stop(&listener).await;
}
