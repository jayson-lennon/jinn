//! The context-assembly slice — a stateless assembly service.
//!
//! Assembling a system prompt + conversation messages is a PURE
//! function of the caller-provided [`jinn_context_assembly_msg::AssemblyInputs`]: the
//! service never reads `AppState`. The kernel's queue/session dispatch
//! paths snapshot the session state they can see, send an
//! `AssembleContext` message to the `context-assembly` trouper actor,
//! and receive an `AssembledResponse` reply.

//! # Assembly Pipeline
//!
//! Chat history is assembled into LLM-ready messages through these stages:
//!
//! 1. **Pin splitting** - entries are separated into TOP pins, BOTTOM pins,
//!    and working history based on pin position.
//! 2. **Compaction** - if the working history exceeds the session's token budget,
//!    entries are trimmed newest-to-oldest (preserving pinned entries); compaction
//!    summaries ride in the working history as ordinary messages.
//! 3. **System prompt construction** - the system prompt is composed from
//!    dedicated per-section builders in fixed order:
//!    - Persona body
//!    - Project context files
//!    - Tool context block
//!    - Skills block (`<available_skills>` XML catalog)
//!    - Current date
//!    - Working directory
//!
//!    Sections with no content are omitted entirely.
//! 4. **Message ordering** - the final array is pure conversation history:
//!    `[TOP pins] -> [compacted working history] -> [BOTTOM pins] -> [last message]`.
//!    The system prompt travels separately from the assembled messages.

#![cfg_attr(
    test,
    allow(
        clippy::expect_used,
        clippy::panic,
        reason = "test assertions on infallible registration"
    )
)]

pub mod assemble;
pub mod render;
pub mod self_edit_contract;
pub mod slots;

#[cfg(test)]
pub(crate) mod assembly_test_bridge;
pub mod inputs;
pub mod inputs_snapshot;
pub mod service;
pub mod size_actor;

/// Installs the slice's actors on a trouper system: spawns the stateless
/// assembly service and the context-size actor (whose `.subscribe`
/// declarations are the readiness point).
///
/// Split from composition so tests (and any composition that owns a bare
/// [`trouper::system::ActorSystem`]) can wire the actor fabric without
/// the kernel's `Services`.
///
/// # Panics
///
/// Panics if the size actor cannot spawn — a broken actor
/// system, not a caller bug.
pub fn install_actors(
    system: &trouper::system::ActorSystem,
    state: jinn_kernel::common::state::State,
    services: &jinn_kernel::Services,
) {
    let _ = service::spawn(system);
    // The pool after the router: the router's schema-addressed send resolves
    // its target at delivery time, so a job sent before any worker exists
    // would dead-letter — and no ask can arrive during activation.
    let _pool = service::spawn_workers(system);
    let _path = size_actor::ContextSizeActor::spawn(system, state, services.clone());
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The one test that exercises the production boot path. Every other
    /// test in this crate installs a stub or the test pool seam; this one
    /// calls `install_actors` — the only entry composition uses — and asks
    /// the assembly service the way a dispatch does. If the router cannot
    /// reach its pool through the real wiring, this is where it shows.
    #[rstest::rstest]
    #[tokio::test]
    async fn the_production_boot_answers_an_assembly_ask() {
        // Given the slice installed the way composition installs it, and a
        // session a dispatch could assemble.
        let services = jinn_kernel::Services::new_fake().await;
        let state = jinn_kernel::common::state::State::new(
            jinn_kernel::common::app_state::AppState::default(),
        );
        install_actors(&services.trouper_system, state.clone(), &services);
        let session_id = jinn_core_types::SessionId::new();
        let inputs = {
            state.with_session(|view| {
                let _ = view.session.map().get_or_create(&session_id);
            });
            let guard = state.read();
            crate::inputs_snapshot::build_assembly_inputs(&guard, &session_id)
        };

        // When a dispatch asks the assembly service for that session.
        let started = std::time::Instant::now();
        let reply = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            services.trouper_system.ask(
                trouper::actor::ActorPath::new(service::CONTEXT_ASSEMBLY_PATH),
                jinn_context_assembly_msg::AssembleContext { inputs },
                std::time::Duration::from_secs(5),
            ),
        )
        .await;

        // Then an answer arrives promptly — through the router, off a worker.
        let reply = reply.expect("the ask must not hang: the pool is unreachable");
        let decoded: jinn_context_assembly_msg::AssembledResponse = reply
            .expect("the ask resolves")
            .decode()
            .expect("reply decodes");
        assert_eq!(decoded.prompt.session_id, session_id);
        assert!(started.elapsed() < std::time::Duration::from_secs(4));
    }
}
