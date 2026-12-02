//! The session-turn slice.
//!
//! This slice owns the one coordinated reducer that advances session turns:
//! enqueue, streaming, tool continuation, retry, context mutation, and
//! turn-path persistence. The implementation is activated on the shared actor
//! system at the established `session` path.

pub mod session_actor;

use session_actor::{SessionPersistenceActor, SessionPersistenceActorDeps};
use trouper::system::ActorSystem;

/// Activates the session-turn reducer at the shared static actor path.
///
/// The path is not returned: the actor is registered with the trouper
/// system for the life of the process, and nothing in composition reads
/// the address back.
///
/// # Panics
///
/// Panics if the reducer path is already occupied or its subscriptions fail.
/// Either condition is a composition error and must abort launch.
pub fn activate(system: &ActorSystem, deps: SessionPersistenceActorDeps) {
    // The cost worker is spawned from the session actor's own deps so the
    // two share one tokenizer and one cache — a cost the worker writes is a
    // hit the actor reads. Spawned first: the actor's first cold prune batch
    // may publish to it immediately.
    let cost_worker_deps = session_actor::token_cost_worker::TokenCostWorkerDeps {
        bus: deps.deps.services.bus.clone(),
        counter: deps.counter,
        token_cache: deps.token_cache.clone(),
    };
    let _cost_worker =
        session_actor::token_cost_worker::TokenCostWorker::spawn(system, &cost_worker_deps);
    let _session = SessionPersistenceActor::spawn(system, deps);
}
