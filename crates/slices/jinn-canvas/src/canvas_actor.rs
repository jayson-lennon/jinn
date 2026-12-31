//! The canvas actor — the one writer of which artifact is each session's
//! canvas, and the one drainer of each session's metric buffer.
//!
//! A canvas belongs to exactly one session. The `canvas` tool asks this
//! actor, through [`CanvasCommand`], to serve an artifact for the calling
//! session; the actor validates the file, arms a directory watcher on its
//! parent so every edit under it reloads the page, records the artifact
//! in the shared [`CanvasRegistry`], and answers with the page's URL on
//! the web UI's listener. A second serve for the same session swaps the
//! artifact and the watcher on the live record; a serve for another
//! session touches nothing about the first.
//!
//! The registry is the seam to the web UI: the actor is its only writer
//! of records, the web UI's `/canvas/<id>` routes are its readers, and
//! neither names the other's internals. One exception is deliberate — the
//! web UI's metrics route pushes into a record's buffer, and this actor's
//! drain takes everything out — because the route has no session of its
//! own to route through, and the drain is the session-turn path's.
//!
//! A serve also binds the artifact to the session durably — through the
//! store actor, which owns the session map — so the page comes back on
//! its own: when the session next becomes active, this actor reads the
//! binding and serves again with no second tool call. The binding is
//! dropped only when the session leaves the live map (archived); losing
//! active status keeps it. The web UI's origin is not known when this
//! actor spawns (the web UI binds later in boot), so it arrives through
//! a `OnceLock` the web UI fills once it has; a serve that lands before
//! then is refused with a sentence naming the fix.
//!
//! The tool layer and the session-turn enqueue path reach the actor
//! through the [`CanvasServerHandle`] minted in [`canvas_server_handle`];
//! the actor-side implementation bounds each ask, so a wedged actor
//! yields a transport error rather than hanging the caller.

mod handlers;

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Duration;

use jinn_canvas_msg::{
    CanvasCommand, CanvasMetricsDrainOutcome, CanvasRecord, CanvasRegistry, CanvasServeOutcome,
    CanvasServeTransportError, CanvasServerHandle, DrainCanvasMetrics,
};
use jinn_kernel::common::state::State;
use jinn_kernel::protocol::system::ActiveSessionChanged;
use jinn_session_msg::SessionRemoved;
use jinn_session_store_msg::{SESSION_CANVAS_BLOB_KEY, SetSessionCanvas};
use parking_lot::Mutex;
use trouper::actor::ActorPath;
use trouper::actor::{MsgHandler, ServiceActor};
use trouper::context::MsgCtx;
use trouper::registry::RegistryError;
use trouper::system::ActorSystem;

/// The actor's registered path segment.
pub const CANVAS_ACTOR_NAME: &str = "canvas";

/// The outer bound on an ask's round trip. The actor answers every
/// command (success or a real refusal), so reaching this bound means the
/// actor never processed the ask — reported as a transport failure,
/// never a domain one.
pub(crate) const ASK_TIMEOUT: Duration = Duration::from_secs(15);

/// The canvas actor: owns the watchers and the registry.
pub struct CanvasActor {
    /// The per-session record every serve writes and the web UI reads.
    registry: CanvasRegistry,
    /// One live directory watcher per served session. Held here, not in
    /// the registry, because dropping one unregisters its watch: a
    /// re-serve drops the old watcher by replacing the entry, and a
    /// dead session's watcher is dropped with the map entry.
    watchers: HashMap<jinn_core_types::SessionId, Option<Arc<notify::RecommendedWatcher>>>,
    /// The web UI's origin (`http://host:port`), filled by the web UI
    /// once its listener binds. `None` until then.
    webui_base: Arc<std::sync::OnceLock<String>>,
    /// The shared state, read on every activation to find the session's
    /// durable canvas binding. Read only: the store actor owns the map.
    state: State,
}

impl ServiceActor for CanvasActor {
    // Never called: spawned via `init_with` (typed deps cannot ride
    // JSON args). The `async` signature is the trait's.
    #[expect(
        clippy::unused_async_trait_impl,
        reason = "the ServiceActor trait's init is async by definition; this actor spawns via init_with and init is a hard error"
    )]
    async fn init(_args: &trouper::json::Json) -> Result<Self, error_stack::Report<RegistryError>> {
        Err(error_stack::Report::new(RegistryError::InvalidSpec)
            .attach("CanvasActor spawns via init_with"))
    }
}

/// Dependencies for [`CanvasActor`].
#[derive(Clone)]
pub struct CanvasActorDeps {
    /// The registry the actor writes and the web UI reads. Minted once
    /// at activation, cloned into the actor, and handed to the web UI
    /// through the same activation's `set_registry`.
    pub registry: CanvasRegistry,
    /// The slot the web UI fills with its origin once bound; the actor
    /// reads it on every serve.
    pub webui_base: Arc<std::sync::OnceLock<String>>,
    /// The shared state, for reading a session's binding on activation.
    pub state: State,
}

impl CanvasActor {
    /// Spawns the actor at `canvas`.
    ///
    /// The spawn handshake is the readiness point: once it returns, the
    /// actor's `CanvasCommand` subscription is live and a serve ask can
    /// never race the mailbox.
    pub fn spawn(system: &ActorSystem, deps: &CanvasActorDeps) -> ActorPath {
        let path = ActorPath::new(CANVAS_ACTOR_NAME);
        trouper::builder::spawn_service_builder::<Self>(system)
            .at(path.clone())
            .init_with({
                let deps = deps.clone();
                move || {
                    Box::pin(async move {
                        Ok(Self {
                            registry: deps.registry,
                            watchers: HashMap::new(),
                            webui_base: deps.webui_base,
                            state: deps.state,
                        })
                    })
                }
            })
            .handles::<CanvasCommand>()
            // The session-turn enqueue path's drain, per session.
            .handles::<DrainCanvasMetrics>()
            // Every activation is a chance to bring a bound canvas back.
            .handles::<ActiveSessionChanged>()
            // A session leaving the live map takes its canvas with it.
            .handles::<SessionRemoved>()
            .emits::<CanvasServeOutcome>()
            .emits::<CanvasMetricsDrainOutcome>()
            // The binding is written through the store, never here.
            .emits::<SetSessionCanvas>()
            .mailbox(16, trouper::inbox::OverloadPolicy::Block)
            .start()
    }

    /// The registry this actor writes — the handle the web UI reads.
    #[must_use]
    pub fn registry(&self) -> &CanvasRegistry {
        &self.registry
    }

    /// A fresh, empty metrics buffer: a session's first canvas starts
    /// with nothing queued.
    pub(crate) fn fresh_metrics() -> Arc<Mutex<VecDeque<jinn_canvas_msg::CanvasMetricEvent>>> {
        Arc::new(Mutex::new(VecDeque::new()))
    }

    /// The web UI's origin, when the web UI has bound one.
    pub(crate) fn webui_base(&self) -> Option<String> {
        self.webui_base.get().cloned()
    }

    /// Records a session's canvas: the registry entry and the watcher
    /// that keeps its reload signal firing. A previous entry's watcher
    /// is dropped by the replacement, which unregisters its watch.
    pub(crate) fn install(
        &mut self,
        session_id: jinn_core_types::SessionId,
        record: CanvasRecord,
        watcher: Option<Arc<notify::RecommendedWatcher>>,
    ) {
        self.registry.insert(session_id.clone(), record);
        self.watchers.insert(session_id, watcher);
    }

    /// Forgets a session's canvas: the registry entry and the watcher
    /// both go, so nothing reloads and no route answers for it.
    pub(crate) fn uninstall(&mut self, session_id: &jinn_core_types::SessionId) {
        self.registry.remove(session_id);
        self.watchers.remove(session_id);
    }

    /// The artifact a session's durable binding names, when the session
    /// is loaded and carries one. A read of the session map, which the
    /// store actor owns; this actor never writes it.
    pub(crate) fn bound_artifact(&self, session_id: &jinn_core_types::SessionId) -> Option<String> {
        let guard = self.state.read();
        let session = guard.session.get(session_id)?;
        let value = session.blobs().get(SESSION_CANVAS_BLOB_KEY)?;
        Some(value.get("artifact")?.as_str()?.to_owned())
    }
}

impl MsgHandler<CanvasCommand> for CanvasActor {
    async fn handle(&mut self, msg: &CanvasCommand, ctx: &mut MsgCtx<'_>) {
        handlers::handle_serve(self, msg, ctx);
    }
}

impl MsgHandler<DrainCanvasMetrics> for CanvasActor {
    async fn handle(&mut self, msg: &DrainCanvasMetrics, ctx: &mut MsgCtx<'_>) {
        handlers::handle_drain(self, msg, ctx);
    }
}

impl MsgHandler<ActiveSessionChanged> for CanvasActor {
    async fn handle(&mut self, msg: &ActiveSessionChanged, ctx: &mut MsgCtx<'_>) {
        handlers::handle_activated(self, msg, ctx);
    }
}

impl MsgHandler<SessionRemoved> for CanvasActor {
    async fn handle(&mut self, msg: &SessionRemoved, _ctx: &mut MsgCtx<'_>) {
        handlers::handle_removed(self, msg);
    }
}

/// Mints the tool-facing handle from the spawned actor's path.
///
/// Composition calls this after the spawn handshake and stores the
/// result in `Services.canvas_server`; an unset handle keeps the
/// `canvas` tool's graceful-error path and the enqueue path's
/// no-block path.
#[must_use]
pub fn canvas_server_handle(
    system: ActorSystem,
    actor_path: ActorPath,
) -> Arc<dyn CanvasServerHandle> {
    struct Impl(ActorSystem, ActorPath);

    #[async_trait::async_trait]
    impl CanvasServerHandle for Impl {
        async fn serve(
            &self,
            session_id: jinn_core_types::SessionId,
            path: String,
        ) -> Result<CanvasServeOutcome, CanvasServeTransportError> {
            // Outer bound so a wedged actor yields Timeout instead of
            // hanging the tool caller. The trouper ask has its own
            // mandatory timeout; this outer timeout wraps the whole
            // round trip and stays the authoritative bound.
            match tokio::time::timeout(
                ASK_TIMEOUT,
                self.0.ask(
                    self.1.clone(),
                    CanvasCommand { session_id, path },
                    ASK_TIMEOUT,
                ),
            )
            .await
            {
                Ok(Ok(value)) => Ok(value.decode::<CanvasServeOutcome>().unwrap_or_else(|_| {
                    CanvasServeOutcome::refused(
                        "the canvas actor's reply did not decode".to_owned(),
                    )
                })),
                Ok(Err(_report)) => Err(CanvasServeTransportError::Mailbox),
                Err(_) => Err(CanvasServeTransportError::Timeout),
            }
        }

        async fn drain_metrics(
            &self,
            session_id: jinn_core_types::SessionId,
        ) -> Result<CanvasMetricsDrainOutcome, CanvasServeTransportError> {
            match tokio::time::timeout(
                ASK_TIMEOUT,
                self.0.ask(
                    self.1.clone(),
                    DrainCanvasMetrics { session_id },
                    ASK_TIMEOUT,
                ),
            )
            .await
            {
                Ok(Ok(value)) => Ok(value
                    .decode::<CanvasMetricsDrainOutcome>()
                    .unwrap_or_else(|_| CanvasMetricsDrainOutcome::empty())),
                Ok(Err(_report)) => Err(CanvasServeTransportError::Mailbox),
                Err(_) => Err(CanvasServeTransportError::Timeout),
            }
        }
    }

    Arc::new(Impl(system, actor_path))
}

use std::collections::HashMap;
