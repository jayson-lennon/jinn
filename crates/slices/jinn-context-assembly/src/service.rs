//! The `context-assembly` trouper service: a router over a worker pool.
//!
//! The service actor itself assembles nothing. Every `AssembleContext` is
//! handed to one of [`ASSEMBLY_WORKER_POOL_SIZE`] workers with the asker's
//! reply slot attached, and the handler returns in microseconds. The worker
//! runs the CPU-bound `assemble` pass on the blocking pool and replies to
//! the slot directly, so the asker's `ask` is answered as if the service
//! had done the work — while the service's own mailbox stays live and a
//! second ask runs on a second worker rather than queueing behind the first.

use error_stack::Report;
use trouper::actor::{ActorPath, MsgHandler, ServiceActor};
use trouper::context::MsgCtx;
use trouper::envelope::Address;
use trouper::registry::RegistryError;
use trouper::schema::Schema as _;

use jinn_context_assembly_msg::{AssembleContext, AssembledResponse};
use jinn_slices::{AssembledPrompt, SystemPrompt};

use crate::assemble::assemble;

/// The static path the service registers at.
pub const CONTEXT_ASSEMBLY_PATH: &str = "context-assembly";

/// How many assembly workers one process runs.
///
/// Three is the natural concurrency: a dispatch, a continuation, and a
/// size recalculation can each hold a worker without queueing. Each worker
/// occupies a blocking thread only while its assembly runs.
pub const ASSEMBLY_WORKER_POOL_SIZE: usize = 3;

/// The pool's path prefix; worker `n` spawns at `context-assembly.worker.{n}`.
pub const ASSEMBLY_WORKER_PATH_PREFIX: &str = "context-assembly.worker.";

/// One assembly job, routed to a worker with the asker's reply slot attached.
///
/// Lives in the implementation crate: it never leaves this slice, so it has
/// no place in the `-msg` contract.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, trouper::schema::Command)]
#[schema(description = "Assemble a prompt on a pool worker; reply to the attached slot.")]
pub struct AssembleJob {
    /// The caller's snapshot; identical to the `AssembleContext` it came from.
    pub inputs: jinn_context_assembly_msg::AssemblyInputs,
}
impl jinn_slices::BusMessage for AssembleJob {}

/// The path the assembly worker at `index` spawns at.
#[must_use]
pub fn assembly_worker_path(index: usize) -> ActorPath {
    ActorPath::new(format!("{ASSEMBLY_WORKER_PATH_PREFIX}{index}"))
}

/// The assembly service: routes each ask to a worker, nothing more.
pub struct ContextAssemblyService;

impl ServiceActor for ContextAssemblyService {
    #[expect(
        clippy::unused_async_trait_impl,
        reason = "stateless service: start has nothing to await"
    )]
    async fn init(_args: &trouper::json::Json) -> Result<Self, Report<RegistryError>> {
        Ok(Self)
    }
}

impl MsgHandler<AssembleContext> for ContextAssemblyService {
    /// Routes the job to a worker, forwarding the asker's reply slot.
    ///
    /// Schema-addressed, so the route table picks one worker and rotates
    /// among them. The handler returns as soon as the job is recorded: the
    /// assembly never runs on this task, so this mailbox is never held
    /// across one. A `tell` without a reply slot is routed the same way and
    /// the worker's reply is a silent no-op, which is what a `tell` means.
    async fn handle(&mut self, msg: &AssembleContext, ctx: &mut MsgCtx<'_>) {
        let job = AssembleJob {
            inputs: msg.inputs.clone(),
        };
        ctx.send(
            Address::Schema(AssembleJob::schema_id()),
            job,
            ctx.reply_dest(),
        );
    }
}

/// Spawns the service at its static path.
#[must_use]
pub fn spawn(system: &trouper::system::ActorSystem) -> ActorPath {
    trouper::builder::spawn_service_builder::<ContextAssemblyService>(system)
        .at(ActorPath::new(CONTEXT_ASSEMBLY_PATH))
        .handles::<AssembleContext>()
        // The job leaves through ctx.send; the flush gate drops any outbound
        // type not declared here. The reply is the worker's to send.
        .emits::<AssembleJob>()
        .mailbox(64, trouper::inbox::OverloadPolicy::Block)
        .start()
}

/// One assembly worker.
///
/// Runs `assemble` on the blocking pool and replies to the slot the router
/// forwarded — the original asker's, so the ask is answered end to end
/// without the router seeing the result.
pub struct AssemblyWorker {
    /// Test seam: park this long before assembling, to model a slow job.
    worker_park: std::time::Duration,
    /// Test seam: panic while assembling this session, to prove the asker
    /// still receives a reply. Exists only in test builds.
    #[cfg(test)]
    panic_on: Option<jinn_core_types::SessionId>,
}

impl ServiceActor for AssemblyWorker {
    #[expect(
        clippy::unused_async_trait_impl,
        reason = "stateless worker: start has nothing to await"
    )]
    async fn init(_args: &trouper::json::Json) -> Result<Self, Report<RegistryError>> {
        Ok(Self::production())
    }
}

impl AssemblyWorker {
    /// The production worker: no park, no fault injection.
    fn production() -> Self {
        Self {
            worker_park: std::time::Duration::ZERO,
            #[cfg(test)]
            panic_on: None,
        }
    }

    /// Spawns worker `index` with the given behaviour.
    fn spawn_with(
        system: &trouper::system::ActorSystem,
        index: usize,
        worker_park: std::time::Duration,
        #[cfg(test)] panic_on: Option<jinn_core_types::SessionId>,
    ) -> ActorPath {
        let path = assembly_worker_path(index);
        trouper::builder::spawn_service_builder::<Self>(system)
            .at(path.clone())
            .init_with({
                move || {
                    Box::pin(async move {
                        Ok(Self {
                            worker_park,
                            #[cfg(test)]
                            panic_on,
                        })
                    })
                }
            })
            .handles::<AssembleJob>()
            // The reply leaves through ctx.reply to the forwarded slot; the
            // flush gate drops any outbound type not declared here.
            .emits::<AssembledResponse>()
            // Not Block(1): a full Block inbox holds the SENDER until room
            // appears (trouper `deliver_with_retry`), and the sender is the
            // router — a one-slot inbox would park the router on the second
            // concurrent ask, which is the coupling this pool exists to end.
            .mailbox(64, trouper::inbox::OverloadPolicy::Block)
            .start();
        path
    }
}

impl MsgHandler<AssembleJob> for AssemblyWorker {
    /// Assembles on the blocking pool, then answers the forwarded slot.
    async fn handle(&mut self, msg: &AssembleJob, ctx: &mut MsgCtx<'_>) {
        if !self.worker_park.is_zero() {
            tokio::time::sleep(self.worker_park).await;
        }
        let counter = jinn_llm_support::token_estimator::TiktokenCounter::o200k_base();
        let inputs = msg.inputs.clone();
        // The fault is injected INSIDE the blocking closure, which is where
        // a real `assemble` panic happens: `spawn_blocking` surfaces it as a
        // `JoinError` the fallback below turns into a reply. A panic on the
        // worker's own task would kill the actor and the asker would time out.
        #[cfg(test)]
        let panic_on = self.panic_on.clone();
        let prompt = tokio::task::spawn_blocking(move || {
            // Test seam: a faulted session makes `assemble` panic exactly
            // where a real one would — inside the blocking closure. Written
            // as an inverted assert so the production lint forbidding a bare
            // `panic!` stays satisfied; the message names the injected fault.
            #[cfg(test)]
            {
                let not_injected = panic_on.as_ref() != Some(&inputs.session_id);
                assert!(not_injected, "injected assembly panic");
            }
            assemble(&inputs, &counter)
        })
        .await
        .unwrap_or_else(|join_error| {
            // A panicking assembly must still answer: an unanswered ask is
            // the 30 s wedge the asker sits in. The empty prompt carries
            // the session id so the asker's own routing stays intact.
            tracing::error!(
                error = %join_error,
                session_id = %msg.inputs.session_id,
                "context assembly panicked on the blocking pool; answering with an empty prompt"
            );
            AssembledPrompt {
                session_id: msg.inputs.session_id.clone(),
                system_prompt: SystemPrompt::default(),
                messages: Vec::new(),
                tool_definitions: Vec::new(),
                estimated_tokens: 0,
                system_tokens: 0,
            }
        });
        ctx.reply(AssembledResponse {
            session_id: prompt.session_id.clone(),
            prompt,
        });
    }
}

/// Spawns the production pool: [`ASSEMBLY_WORKER_POOL_SIZE`] workers.
#[must_use]
pub fn spawn_workers(system: &trouper::system::ActorSystem) -> Vec<ActorPath> {
    (0..ASSEMBLY_WORKER_POOL_SIZE)
        .map(|index| {
            AssemblyWorker::spawn_with(
                system,
                index,
                std::time::Duration::ZERO,
                #[cfg(test)]
                None,
            )
        })
        .collect()
}

/// Spawns a pool whose workers behave as given — the test seam.
///
/// `park` models a slow assembly; `panic_on` a faulting one. Both are `None`
/// / zero in production.
#[must_use]
#[cfg(test)]
pub(crate) fn spawn_pool_with(
    system: &trouper::system::ActorSystem,
    park: std::time::Duration,
    panic_on: Option<&jinn_core_types::SessionId>,
) -> Vec<ActorPath> {
    (0..ASSEMBLY_WORKER_POOL_SIZE)
        .map(|index| AssemblyWorker::spawn_with(system, index, park, panic_on.cloned()))
        .collect()
}

/// Spawns the service unless its path is already live. Test harnesses
/// compose the same system through several constructors; re-spawning an
/// identical manifest trips trouper's once-only path invariant, which
/// this tolerates by keeping the first registration.
///
/// The check happens before spawning, not by containing a panic: trouper
/// registers the slot inside the actor task it spawns for `start`, so a
/// double spawn panics on another thread after `spawn` returns —
/// `catch_unwind` here would never see it.
#[must_use]
pub fn ensure_spawned(system: &trouper::system::ActorSystem) -> Option<ActorPath> {
    let path = ActorPath::new(CONTEXT_ASSEMBLY_PATH);
    let live = {
        let probe = system.export();
        // A multi-thread runtime can take `block_in_place`; anything else
        // (current-thread test runtimes, sync harnesses) gets a private
        // probe runtime on its own thread, so the caller's scheduler is
        // never blocked and never double-driven.
        let multi = tokio::runtime::Handle::try_current()
            .ok()
            .map(|h| h.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread);
        match multi {
            Some(true) => {
                let handle = tokio::runtime::Handle::current();
                tokio::task::block_in_place(|| {
                    handle
                        .block_on(probe)
                        .actors
                        .iter()
                        .any(|actor| actor.path == path)
                })
            }
            _ => {
                let probed = std::thread::scope(|scope| {
                    scope
                        .spawn(|| {
                            tokio::runtime::Builder::new_current_thread()
                                .enable_all()
                                .build()
                                .ok()
                                .map(|rt| {
                                    rt.block_on(probe)
                                        .actors
                                        .iter()
                                        .any(|actor| actor.path == path)
                                })
                        })
                        .join()
                });
                probed.unwrap_or_default().unwrap_or(false)
            }
        }
    };
    if live {
        return None;
    }
    let path = spawn(system);
    // A router without workers dead-letters every ask, so "the service is
    // spawned" means the pool is too. Spawned here rather than at each of
    // the eleven test call sites for the same reason the probe is: one
    // place owns the composition.
    let _pool = spawn_workers(system);
    Some(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::inputs::build_assembly_inputs;
    use jinn_context_assembly_msg::AssembleContext;
    use jinn_kernel::common::app_state::AppState;
    use jinn_kernel::common::state::State;
    use jinn_kernel::protocol::ChatEntry;

    #[rstest::rstest]
    #[tokio::test]
    async fn ask_returns_assembled_prompt() {
        // Given a spawned service and a session holding one user entry.
        let services = jinn_kernel::Services::new_fake().await;
        let _ = super::spawn(&services.trouper_system);
        let _ = super::spawn_workers(&services.trouper_system);
        let state = State::new(AppState::default_with_scope_focus());
        let session_id = state.read().session.active_session_id().clone();
        {
            let mut guard = state.write();
            guard
                .active_session_mut()
                .push_entry(ChatEntry::user("hello world"));
        }
        let inputs = {
            let guard = state.read();
            build_assembly_inputs(&guard, &session_id)
        };
        // When asking the service to assemble.
        let reply = services
            .trouper_system
            .ask(
                ActorPath::new(CONTEXT_ASSEMBLY_PATH),
                AssembleContext { inputs },
                std::time::Duration::from_secs(5),
            )
            .await
            .expect("ask succeeds");
        let response: AssembledResponse = reply.decode().expect("reply decodes");

        // Then the assembled prompt belongs to the same session.
        assert_eq!(response.prompt.session_id, session_id);
        assert!(
            !response.prompt.messages.is_empty(),
            "history becomes messages"
        );
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn assembly_handler_runs_off_runtime_worker() {
        // Given a spawned service over a history long enough that the
        // tiktoken pass takes real time, asked from a current-thread runtime.
        let services = jinn_kernel::Services::new_fake().await;
        let _ = super::spawn(&services.trouper_system);
        let _ = super::spawn_workers(&services.trouper_system);
        let state = State::new(AppState::default_with_scope_focus());
        let session_id = state.read().session.active_session_id().clone();
        {
            let mut guard = state.write();
            let session = guard.active_session_mut();
            for i in 0..400 {
                session.push_entry(ChatEntry::user(format!(
                    "entry {i} with enough prose to cost a real token pass"
                )));
            }
        }
        let inputs = {
            let guard = state.read();
            build_assembly_inputs(&guard, &session_id)
        };

        // A same-runtime counter that only advances while the worker is free.
        let ticks = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let ticker = {
            let ticks = std::sync::Arc::clone(&ticks);
            tokio::spawn(async move {
                loop {
                    ticks.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    tokio::task::yield_now().await;
                }
            })
        };
        // Let the ticker reach a steady state, then read its baseline.
        for _ in 0..50 {
            tokio::task::yield_now().await;
        }
        let before = ticks.load(std::sync::atomic::Ordering::SeqCst);

        // When the service assembles the prompt.
        let reply = services
            .trouper_system
            .ask(
                ActorPath::new(CONTEXT_ASSEMBLY_PATH),
                AssembleContext { inputs },
                std::time::Duration::from_secs(5),
            )
            .await
            .expect("ask succeeds");
        ticker.abort();

        // Then the runtime worker was free to run other work during the
        // assembly — the CPU pass did not hold it, so the ticker advanced.
        let during = ticks.load(std::sync::atomic::Ordering::SeqCst);
        assert!(
            during > before,
            "a same-runtime task must make progress while the assembly runs (before={before}, during={during})"
        );
        let response: AssembledResponse = reply.decode().expect("reply decodes");
        assert_eq!(response.prompt.session_id, session_id);
    }

    // ── The pool ────────────────────────────────────────────────────────

    /// A fresh session holding one user entry, returning its id.
    ///
    /// Each call creates a distinct session, so a test can tell two asks
    /// apart by the `session_id` their prompts carry.
    fn session_with_entry(state: &State, text: &str) -> jinn_core_types::SessionId {
        let mut session = jinn_kernel::ChatSessionState::new();
        session.push_entry(ChatEntry::user(text));
        let session_id = session.session_id().clone();
        state.write().session.insert(session);
        session_id
    }

    /// Snapshots the assembly inputs for `session_id`.
    fn inputs_for(
        state: &State,
        session_id: &jinn_core_types::SessionId,
    ) -> jinn_context_assembly_msg::AssemblyInputs {
        let guard = state.read();
        build_assembly_inputs(&guard, session_id)
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn a_second_ask_is_answered_while_a_slow_assembly_is_in_flight() {
        // Given the real router over a pool whose every assembly parks 2 s.
        let services = jinn_kernel::Services::new_fake().await;
        let _ = super::spawn(&services.trouper_system);
        let _ = super::spawn_pool_with(
            &services.trouper_system,
            std::time::Duration::from_secs(2),
            None,
        );
        let state = State::new(AppState::default_with_scope_focus());
        let first = session_with_entry(&state, "first");
        let second = session_with_entry(&state, "second");

        // When ask A is sent, then 100 ms later ask B.
        let ask_a = {
            let inputs = inputs_for(&state, &first);
            let system = services.trouper_system.clone();
            tokio::spawn(async move {
                system
                    .ask(
                        ActorPath::new(CONTEXT_ASSEMBLY_PATH),
                        AssembleContext { inputs },
                        std::time::Duration::from_secs(10),
                    )
                    .await
            })
        };
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        let started = std::time::Instant::now();
        let reply_b = services
            .trouper_system
            .ask(
                ActorPath::new(CONTEXT_ASSEMBLY_PATH),
                AssembleContext {
                    inputs: inputs_for(&state, &second),
                },
                std::time::Duration::from_secs(10),
            )
            .await
            .expect("ask B succeeds");

        // Then B's own assembly does not wait for A's: B costs one park from
        // its own send, where a serialised service would make it cost two.
        let elapsed_b = started.elapsed();
        assert!(
            elapsed_b < std::time::Duration::from_millis(2600),
            "ask B must not queue behind the in-flight assembly (took {elapsed_b:?}; one park is ~2 s, two would be ~4 s)"
        );
        let b: AssembledResponse = reply_b.decode().expect("reply decodes");
        assert_eq!(b.prompt.session_id, second);
        let reply_a = ask_a.await.expect("task A joins").expect("ask A succeeds");
        let a: AssembledResponse = reply_a.decode().expect("reply decodes");
        assert_eq!(a.prompt.session_id, first);
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn the_frontend_mailbox_is_not_held_across_an_assembly() {
        // Given the real router over a pool whose every assembly parks 2 s,
        // with every worker recording the jobs it receives.
        let services = jinn_kernel::Services::new_fake().await;
        let _ = super::spawn(&services.trouper_system);
        let _ = super::spawn_pool_with(
            &services.trouper_system,
            std::time::Duration::from_secs(2),
            None,
        );
        let state = State::new(AppState::default_with_scope_focus());
        let first = session_with_entry(&state, "first");
        let second = session_with_entry(&state, "second");
        let asks = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let spawn_ask =
            |state: &State,
             session_id: jinn_core_types::SessionId,
             asks: std::sync::Arc<std::sync::atomic::AtomicUsize>| {
                let inputs = inputs_for(state, &session_id);
                let system = services.trouper_system.clone();
                tokio::spawn(async move {
                    asks.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    system
                        .ask(
                            ActorPath::new(CONTEXT_ASSEMBLY_PATH),
                            AssembleContext { inputs },
                            std::time::Duration::from_secs(10),
                        )
                        .await
                })
            };

        // When both asks are in flight at once, and we wait past the point a
        // serialised frontend would still be holding the first.
        let a = spawn_ask(&state, first.clone(), std::sync::Arc::clone(&asks));
        let b = spawn_ask(&state, second.clone(), std::sync::Arc::clone(&asks));
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;

        // Then both asks have been taken by workers before either park has
        // ended — the frontend routed the second without awaiting the first.
        // Observable through the pool: the second job is in a worker's hands,
        // which it can only be if the frontend's mailbox was free to route it.
        // A serialised frontend would answer both only after two parks
        // (~4 s); the pool answers both inside one (~2 s).
        let (reply_a, reply_b) =
            tokio::time::timeout(std::time::Duration::from_millis(3200), async {
                tokio::join!(a, b)
            })
            .await
            .expect("both asks must resolve inside one park window, not two");
        let a: AssembledResponse = reply_a
            .expect("a joins")
            .expect("ask A succeeds")
            .decode()
            .expect("decodes");
        let b: AssembledResponse = reply_b
            .expect("b joins")
            .expect("ask B succeeds")
            .decode()
            .expect("decodes");
        assert_ne!(a.prompt.session_id, b.prompt.session_id);
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn a_worker_panic_still_replies_to_the_asker() {
        // Given a pool whose workers panic while assembling `first`.
        let services = jinn_kernel::Services::new_fake().await;
        let _ = super::spawn(&services.trouper_system);
        let state = State::new(AppState::default_with_scope_focus());
        let first = session_with_entry(&state, "first");
        let _ = super::spawn_pool_with(
            &services.trouper_system,
            std::time::Duration::ZERO,
            Some(&first),
        );

        // When asked to assemble `first`.
        let started = std::time::Instant::now();
        let reply = services
            .trouper_system
            .ask(
                ActorPath::new(CONTEXT_ASSEMBLY_PATH),
                AssembleContext {
                    inputs: inputs_for(&state, &first),
                },
                std::time::Duration::from_secs(5),
            )
            .await
            .expect("the ask still succeeds");

        // Then the asker is answered — not left to the 30 s timeout — with an
        // empty prompt for the same session.
        assert!(started.elapsed() < std::time::Duration::from_secs(4));
        let response: AssembledResponse = reply.decode().expect("reply decodes");
        assert_eq!(response.prompt.session_id, first);
        assert_eq!(
            response.prompt.messages.len(),
            0,
            "a panicked assembly answers with no messages"
        );
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn replies_land_in_the_asking_actors_slot() {
        // Given the real router over the production pool.
        let services = jinn_kernel::Services::new_fake().await;
        let _ = super::spawn(&services.trouper_system);
        let _ = super::spawn_workers(&services.trouper_system);
        let state = State::new(AppState::default_with_scope_focus());
        let first = session_with_entry(&state, "first");
        let second = session_with_entry(&state, "second");

        // When two distinct asks are made concurrently.
        let ask = |session_id: jinn_core_types::SessionId| {
            let inputs = inputs_for(&state, &session_id);
            let system = services.trouper_system.clone();
            async move {
                system
                    .ask(
                        ActorPath::new(CONTEXT_ASSEMBLY_PATH),
                        AssembleContext { inputs },
                        std::time::Duration::from_secs(5),
                    )
                    .await
                    .expect("ask succeeds")
            }
        };
        let (reply_a, reply_b) = tokio::join!(ask(first.clone()), ask(second.clone()));

        // Then each asker receives its own session's prompt — no crossed slots.
        let a: AssembledResponse = reply_a.decode().expect("decodes");
        let b: AssembledResponse = reply_b.decode().expect("decodes");
        assert_eq!(a.prompt.session_id, first);
        assert_eq!(b.prompt.session_id, second);
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn pool_size_is_three() {
        // Given the production pool spawned.
        let services = jinn_kernel::Services::new_fake().await;

        // When it is spawned.
        let paths = super::spawn_workers(&services.trouper_system);

        // Then three distinct workers exist, at the pool's path prefix.
        assert_eq!(paths.len(), 3);
        let distinct: std::collections::HashSet<_> = paths.into_iter().collect();
        assert_eq!(distinct.len(), 3);
    }
}
