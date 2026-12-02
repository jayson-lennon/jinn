//! The prune actor — evaluates the enabled auto-prune strategies.
//!
//! A trouper [`ServiceActor`] subscribed to the slice's
//! `jinn.context-curation` topic (fed by the kernel bridge's forward
//! routes). On each `HistoryAppended` it takes a brief read lock, clones
//! the session history into an `Arc<[ChatEntry]>`, then evaluates each
//! strategy outside any lock and publishes every non-empty mutation batch
//! as `SubmitHistoryMutations`. Each strategy's scan runs on the blocking
//! pool ([`run_worker_off_runtime`]) so the regex passes over a long
//! history never hold the async worker this actor shares.
//!
//! Per-strategy enablement is a construction-time decision: the wiring
//! helper builds the worker list from user preferences, so a disabled
//! strategy never reaches this actor.

use std::collections::HashSet;
use std::sync::Arc;

use trouper::actor::ActorPath;
use trouper::actor::{MsgHandler, ServiceActor};
use trouper::context::MsgCtx;
use trouper::registry::RegistryError;
use trouper::system::ActorSystem;

use jinn_core_types::HistoryMutation;
use jinn_core_types::{ChatEntry, SessionId};
use jinn_kernel::common::actor_deps::BusPublish;
use jinn_kernel::common::services::Services;
use jinn_kernel::common::services::bus_service::BusService;
use jinn_kernel::common::state::State;
use jinn_session_history_msg::{HistoryAppended, SubmitHistoryMutations};

use crate::worker::HistoryWorker;

/// The prune actor's static path.
pub const PRUNE_PATH: &str = "context-curation-prune";

/// Evaluates the enabled auto-prune strategies on history snapshots.
pub struct PruneActor {
    /// Shared application state (snapshot reads).
    state: State,
    /// Application-wide runtime services (bus publish).
    services: Services,
    /// The strategies, shared so each scan can run on the blocking pool
    /// with its own `Arc` clone rather than a borrow of this actor.
    workers: Vec<Arc<dyn HistoryWorker>>,
    /// Sessions currently being evaluated — skips a re-trigger while one
    /// snapshot's strategies are still running.
    in_flight: HashSet<SessionId>,
}

impl ServiceActor for PruneActor {
    #[expect(
        clippy::unused_async_trait_impl,
        reason = "trait contract: init is never called (spawn uses init_with)"
    )]
    async fn init(_args: &trouper::json::Json) -> Result<Self, error_stack::Report<RegistryError>> {
        // Never called: the spawn helper injects state and workers via
        // `init_with`.
        Err(
            error_stack::IntoReport::into_report(RegistryError::InvalidSpec)
                .attach("PruneActor is spawned via init_with"),
        )
    }
}

impl BusPublish for PruneActor {
    fn bus(&self) -> &BusService {
        &self.services.bus
    }
}

impl PruneActor {
    /// Spawns the actor at its static path. The caller subscribes the
    /// returned path to the context-curation topic (composition's
    /// `SliceHost::subscribe_service`) — subscribe is the readiness
    /// point, so it must follow this call before any publish.
    pub fn spawn(
        system: &ActorSystem,
        state: State,
        services: Services,
        workers: Vec<Box<dyn HistoryWorker>>,
    ) -> ActorPath {
        trouper::builder::spawn_service_builder::<Self>(system)
            .at(ActorPath::new(PRUNE_PATH))
            .init_with({
                move || {
                    let state = state.clone();
                    let services = services.clone();
                    Box::pin(async move {
                        Ok(Self {
                            state,
                            services,
                            workers: workers.into_iter().map(Arc::from).collect(),
                            in_flight: HashSet::new(),
                        })
                    })
                }
            })
            .handles::<HistoryAppended>()
            // Unbounded: `HistoryAppended` is fanned out by the session
            // actor, which awaits each publish — a Block inbox here would
            // park the session actor once the queue filled. The actor's
            // own `in_flight` guard already collapses a backlog to one
            // evaluation per session.
            .mailbox_unbounded()
            .start()
    }

    /// Handle `HistoryAppended` — snapshot the history, run the
    /// strategies, publish their mutation batches.
    pub async fn handle_history_appended(&mut self, payload: &HistoryAppended) {
        if self.workers.is_empty() {
            return;
        }
        // Skip if this session's strategies are still evaluating.
        if self.in_flight.contains(&payload.session_id) {
            tracing::debug!(
                session_id = %payload.session_id,
                "prune evaluation already in flight, skipping"
            );
            return;
        }

        // Brief read lock → clone history into Arc → drop lock.
        let history: Arc<[ChatEntry]> = {
            let state = self.state.read();
            let Some(session) = state.session.get(&payload.session_id) else {
                tracing::debug!(
                    session_id = %payload.session_id,
                    "session not found, skipping prune evaluation"
                );
                return;
            };
            Arc::from(session.history().to_vec())
        };

        self.in_flight.insert(payload.session_id.clone());
        for worker in &self.workers {
            tracing::debug!(
                worker = worker.name(),
                session_id = %payload.session_id,
                entries = history.len(),
                "evaluating history snapshot"
            );
            let mutations = run_worker_off_runtime(
                Arc::clone(worker),
                &payload.session_id,
                Arc::clone(&history),
            )
            .await;
            if mutations.is_empty() {
                continue;
            }
            tracing::debug!(
                worker = worker.name(),
                session_id = %payload.session_id,
                count = mutations.len(),
                "prune strategy produced mutations"
            );
            self.publish_mutations(&payload.session_id, mutations).await;
        }
        self.in_flight.remove(&payload.session_id);
    }

    async fn publish_mutations(&self, session_id: &SessionId, mutations: Vec<HistoryMutation>) {
        self.publish(SubmitHistoryMutations {
            session_id: session_id.clone(),
            mutations,
        })
        .await;
    }
}

/// Runs one worker's `evaluate` on the blocking pool.
///
/// `evaluate` is `#[async_trait]`, but no shipped worker awaits anything —
/// each is a live config read followed by a synchronous scan. The future is
/// driven to completion on a private current-thread runtime inside
/// `spawn_blocking`, so the scan occupies a blocking thread rather than the
/// async worker the actor runs on. A runtime that fails to build, or a
/// worker that panics, yields no mutations: the actor treats it as an empty
/// pass, exactly as a strategy that found nothing.
async fn run_worker_off_runtime(
    worker: Arc<dyn HistoryWorker>,
    session_id: &SessionId,
    history: Arc<[ChatEntry]>,
) -> Vec<HistoryMutation> {
    let session_id = session_id.clone();
    tokio::task::spawn_blocking(move || {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_or_else(
                |_| Vec::new(),
                |runtime| runtime.block_on(worker.evaluate(&session_id, history)),
            )
    })
    .await
    .unwrap_or_default()
}

impl MsgHandler<HistoryAppended> for PruneActor {
    async fn handle(&mut self, msg: &HistoryAppended, _ctx: &mut MsgCtx<'_>) {
        self.handle_history_appended(msg).await;
    }
}

#[cfg(test)]
mod prune_actor_tests;
