//! Test-only assembly service — the cross-compilation bridge for unit tests.
//!
//! `cargo test` compiles this crate twice: once as the `--cfg test` unit-test
//! binary and once as the plain rlib that downstream slices link against.
//! Trouper dispatches asks by lending the payload's live value, matched by
//! `TypeId` — so the real `context-assembly` service (compiled into the
//! plain rlib's copy of `AssembleContext`) can never recognize a request
//! built from the test binary's type. Under 0.8's erased-`Json` asks the
//! two copies were invisible; 0.9's live-value fabric exposes them.
//!
//! The stub closes the gap: it handles THIS compilation's `AssembleContext`
//! and delegates to the slice's real, pure `assemble`, so unit tests
//! exercise the genuine assembly pipeline over a same-typed ask. The
//! plain-rlib service keeps production behavior (single compilation there).

use error_stack::Report;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use trouper::actor::{ActorPath, MsgHandler, ServiceActor};
use trouper::context::MsgCtx;
use trouper::registry::RegistryError;

use jinn_context_assembly_msg::{AssembleContext, AssembledResponse};

/// The path the stub registers at — identical to the slice service's, so
/// test callers need no special addressing.
pub(crate) const CONTEXT_ASSEMBLY_TEST_PATH: &str = "context-assembly";

/// The test stub: same contract as the slice's service, bound to this
/// compilation of the message types, counting every ask it receives.
///
/// `AssembleContext` is a trouper ask, not a bus message, so a bus recorder
/// never sees it. The counter is per stub instance — one per spawned system —
/// so tests running in parallel never read each other's asks.
pub(crate) struct TestAssemblyService {
    ask_count: Arc<AtomicUsize>,
    /// When set, every ask parks here until the test releases it — the
    /// lever a debounce test uses to land an event *during* a recalculation.
    hold: Option<Arc<tokio::sync::Semaphore>>,
    /// When set, every ask sleeps this long before answering — a slow
    /// consumer, the shape that exposes a publisher to backpressure.
    park_for: Option<std::time::Duration>,
}

/// How a spawned stub answers: instantly, held until released, or after a
/// fixed park. One variant per [`spawn`](spawn), [`spawn_held`], and
/// [`spawn_slow`].
struct StubPace {
    hold: Option<Arc<tokio::sync::Semaphore>>,
    park_for: Option<std::time::Duration>,
}

impl StubPace {
    fn instant() -> Self {
        Self {
            hold: None,
            park_for: None,
        }
    }
}

impl ServiceActor for TestAssemblyService {
    #[expect(
        clippy::unused_async_trait_impl,
        reason = "stateless service: spawn uses init_with to inject the counter"
    )]
    async fn init(_args: &trouper::json::Json) -> Result<Self, Report<RegistryError>> {
        Err(
            error_stack::IntoReport::into_report(RegistryError::InvalidSpec)
                .attach("TestAssemblyService is spawned via init_with"),
        )
    }
}

impl MsgHandler<AssembleContext> for TestAssemblyService {
    async fn handle(&mut self, msg: &AssembleContext, ctx: &mut MsgCtx<'_>) {
        self.ask_count.fetch_add(1, Ordering::SeqCst);
        if let Some(park_for) = self.park_for {
            tokio::time::sleep(park_for).await;
        }
        if let Some(hold) = &self.hold {
            hold.acquire()
                .await
                .expect("hold semaphore is never closed")
                .forget();
        }
        // The serde seam: every domain type in the ask is duplicated by
        // the two compilations, so the inputs cross in wire form — the
        // slice crate (singly compiled) deserializes into ITS types and
        // returns only wire-safe values.
        let inputs = serde_json::to_value(&msg.inputs).unwrap_or(serde_json::Value::Null);
        let prompt = crate::assemble::assemble_erased(inputs).ok();
        let Some(prompt) = prompt else {
            tracing::error!("assembly test bridge: inputs failed to roundtrip");
            return;
        };
        ctx.reply(AssembledResponse {
            session_id: prompt.session_id.clone(),
            prompt,
        });
    }
}

/// Spawns the stub at the service's canonical path.
///
/// Returns the path and the stub's ask counter — the number of
/// `AssembleContext` asks it has received — for tests that drive a
/// debouncing caller against it.
///
/// Idempotent at test scope via the same once-only path invariant the slice
/// service relies on: a duplicate registration panics, which the caller may
/// tolerate (`ensure` variants swallow it).
pub(crate) fn spawn(system: &trouper::system::ActorSystem) -> (ActorPath, Arc<AtomicUsize>) {
    spawn_inner(system, StubPace::instant())
}

/// Like [`spawn`], but every ask parks until the returned [`AssemblyHold`]
/// releases it — the lever a test uses to land an event while a recalculation
/// is in flight.
pub(crate) fn spawn_held(
    system: &trouper::system::ActorSystem,
) -> (ActorPath, Arc<AtomicUsize>, AssemblyHold) {
    let hold = AssemblyHold::new();
    let (path, ask_count) = spawn_inner(
        system,
        StubPace {
            hold: Some(Arc::clone(&hold.semaphore)),
            park_for: None,
        },
    );
    (path, ask_count, hold)
}

/// Like [`spawn`], but every ask sleeps `park_for` before answering — a slow
/// consumer. A publisher whose inbox blocks on this stub will park for that
/// long per message once the stub falls behind; one with an unbounded inbox
/// will not notice.
pub(crate) fn spawn_slow(
    system: &trouper::system::ActorSystem,
    park_for: std::time::Duration,
) -> (ActorPath, Arc<AtomicUsize>) {
    spawn_inner(
        system,
        StubPace {
            hold: None,
            park_for: Some(park_for),
        },
    )
}

/// A test's handle on a held stub: lets parked asks through, one permit each.
pub(crate) struct AssemblyHold {
    semaphore: Arc<tokio::sync::Semaphore>,
}

impl AssemblyHold {
    fn new() -> Self {
        Self {
            semaphore: Arc::new(tokio::sync::Semaphore::new(0)),
        }
    }

    /// Lets every ask parked so far through.
    ///
    /// A test parks at most a few asks, so a small grant clears them all
    /// without approaching the semaphore's `MAX_PERMITS`.
    pub(crate) fn release_all(&self) {
        self.semaphore.add_permits(64);
    }
}

fn spawn_inner(
    system: &trouper::system::ActorSystem,
    pace: StubPace,
) -> (ActorPath, Arc<AtomicUsize>) {
    let StubPace { hold, park_for } = pace;
    let ask_count = Arc::new(AtomicUsize::new(0));
    let injected = Arc::clone(&ask_count);
    let path = trouper::builder::spawn_service_builder::<TestAssemblyService>(system)
        .at(ActorPath::new(CONTEXT_ASSEMBLY_TEST_PATH))
        .init_with(move || {
            let ask_count = Arc::clone(&injected);
            Box::pin(async move {
                Ok(TestAssemblyService {
                    ask_count,
                    hold,
                    park_for,
                })
            })
        })
        .handles::<AssembleContext>()
        .emits::<AssembledResponse>()
        .mailbox(64, trouper::inbox::OverloadPolicy::Block)
        .start();
    (path, ask_count)
}
