//! The slate actor — the one writer of which artifact is each session's
//! slate.
//!
//! A slate belongs to exactly one session. The `slate` tool asks this
//! actor, through [`SlateCommand`], to serve an artifact for the calling
//! session; the actor validates the file, arms a directory watcher on its
//! parent so every edit under it reloads the page, records the artifact
//! in the shared [`SlateRegistry`], and answers with the page's URL on
//! the web UI's listener. A second serve for the same session swaps the
//! artifact and the watcher on the live record; a serve for another
//! session touches nothing about the first.
//!
//! The registry is the seam to the web UI: the actor is its only writer,
//! the web UI's `/slate/<id>` routes are its readers, and neither names
//! the other's internals.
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
//! The tool layer reaches the actor through the [`SlateServerHandle`]
//! minted in [`slate_server_handle`]; the actor-side implementation
//! bounds the ask, so a wedged actor yields a transport error rather
//! than hanging the caller.

mod handlers;

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use jinn_kernel::common::state::State;
use jinn_kernel::protocol::system::ActiveSessionChanged;
use jinn_session_msg::SessionRemoved;
use jinn_session_store_msg::SESSION_SLATE_BLOB_KEY;
use jinn_session_store_msg::SetSessionSlate;
use jinn_slate_msg::SlateCommand;
use jinn_slate_msg::SlateRegistry;
use jinn_slate_msg::SlateServeOutcome;
use jinn_slate_msg::SlateServeTransportError;
use jinn_slate_msg::SlateServerHandle;
use trouper::actor::ActorPath;
use trouper::actor::{MsgHandler, ServiceActor};
use trouper::context::MsgCtx;
use trouper::registry::RegistryError;
use trouper::system::ActorSystem;

/// The actor's registered path segment.
pub const SLATE_ACTOR_NAME: &str = "slate";

/// The outer bound on a serve round trip. The actor answers every
/// command (success or a real refusal), so reaching this bound means the
/// actor never processed the ask — reported as a transport failure,
/// never a domain one.
pub(crate) const SERVE_ASK_TIMEOUT: Duration = Duration::from_secs(15);

/// The slate actor: owns the watchers and the registry.
pub struct SlateActor {
    /// The per-session record every serve writes and the web UI reads.
    registry: SlateRegistry,
    /// One live directory watcher per served session. Held here, not in
    /// the registry, because dropping one unregisters its watch: a
    /// re-serve drops the old watcher by replacing the entry, and a
    /// dead session's watcher is dropped with the map entry.
    watchers: HashMap<jinn_core_types::SessionId, Option<Arc<notify::RecommendedWatcher>>>,
    /// The web UI's origin (`http://host:port`), filled by the web UI
    /// once its listener binds. `None` until then.
    webui_base: Arc<std::sync::OnceLock<String>>,
    /// The shared state, read on every activation to find the session's
    /// durable slate binding. Read only: the store actor owns the map.
    state: State,
}

impl ServiceActor for SlateActor {
    // Never called: spawned via `init_with` (typed deps cannot ride
    // JSON args). The `async` signature is the trait's.
    #[expect(
        clippy::unused_async_trait_impl,
        reason = "the ServiceActor trait's init is async by definition; this actor spawns via init_with and init is a hard error"
    )]
    async fn init(_args: &trouper::json::Json) -> Result<Self, error_stack::Report<RegistryError>> {
        Err(error_stack::Report::new(RegistryError::InvalidSpec)
            .attach("SlateActor spawns via init_with"))
    }
}

/// Dependencies for [`SlateActor`].
#[derive(Clone)]
pub struct SlateActorDeps {
    /// The registry the actor writes and the web UI reads. Minted once
    /// at activation, cloned into the actor, and handed to the web UI
    /// through the same activation's `set_registry`.
    pub registry: SlateRegistry,
    /// The slot the web UI fills with its origin once bound; the actor
    /// reads it on every serve.
    pub webui_base: Arc<std::sync::OnceLock<String>>,
    /// The shared state, for reading a session's binding on activation.
    pub state: State,
}

impl SlateActor {
    /// Spawns the actor at `slate`.
    ///
    /// The spawn handshake is the readiness point: once it returns, the
    /// actor's `SlateCommand` subscription is live and a serve ask can
    /// never race the mailbox.
    pub fn spawn(system: &ActorSystem, deps: &SlateActorDeps) -> ActorPath {
        let path = ActorPath::new(SLATE_ACTOR_NAME);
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
            .handles::<SlateCommand>()
            // Every activation is a chance to bring a bound slate back.
            .handles::<ActiveSessionChanged>()
            // A session leaving the live map takes its slate with it.
            .handles::<SessionRemoved>()
            .emits::<SlateServeOutcome>()
            // The binding is written through the store, never here.
            .emits::<SetSessionSlate>()
            .mailbox(16, trouper::inbox::OverloadPolicy::Block)
            .start()
    }

    /// The registry this actor writes — the handle the web UI reads.
    #[must_use]
    pub fn registry(&self) -> &SlateRegistry {
        &self.registry
    }

    /// The web UI's origin, when the web UI has bound one.
    pub(crate) fn webui_base(&self) -> Option<String> {
        self.webui_base.get().cloned()
    }

    /// Records a session's slate: the registry entry and the watcher
    /// that keeps its reload signal firing. A previous entry's watcher
    /// is dropped by the replacement, which unregisters its watch.
    pub(crate) fn install(
        &mut self,
        session_id: jinn_core_types::SessionId,
        record: jinn_slate_msg::SlateRecord,
        watcher: Option<Arc<notify::RecommendedWatcher>>,
    ) {
        self.registry.insert(session_id.clone(), record);
        self.watchers.insert(session_id, watcher);
    }

    /// Forgets a session's slate: the registry entry and the watcher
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
        let value = session.blobs().get(SESSION_SLATE_BLOB_KEY)?;
        Some(value.get("artifact")?.as_str()?.to_owned())
    }
}

impl MsgHandler<SlateCommand> for SlateActor {
    async fn handle(&mut self, msg: &SlateCommand, ctx: &mut MsgCtx<'_>) {
        handlers::handle_serve(self, msg, ctx);
    }
}

impl MsgHandler<ActiveSessionChanged> for SlateActor {
    async fn handle(&mut self, msg: &ActiveSessionChanged, ctx: &mut MsgCtx<'_>) {
        handlers::handle_activated(self, msg, ctx);
    }
}

impl MsgHandler<SessionRemoved> for SlateActor {
    async fn handle(&mut self, msg: &SessionRemoved, _ctx: &mut MsgCtx<'_>) {
        handlers::handle_removed(self, msg);
    }
}

/// Mints the tool-facing handle from the spawned actor's path.
///
/// Composition calls this after the spawn handshake and stores the
/// result in `Services.slate_server`; an unset handle keeps the `slate`
/// tool's graceful-error path.
#[must_use]
pub fn slate_server_handle(
    system: ActorSystem,
    actor_path: ActorPath,
) -> Arc<dyn SlateServerHandle> {
    struct Impl(ActorSystem, ActorPath);

    #[async_trait::async_trait]
    impl SlateServerHandle for Impl {
        async fn serve(
            &self,
            session_id: jinn_core_types::SessionId,
            path: String,
        ) -> Result<SlateServeOutcome, SlateServeTransportError> {
            // Outer bound so a wedged actor yields Timeout instead of
            // hanging the tool caller. The trouper ask has its own
            // mandatory timeout; this outer timeout wraps the whole
            // round trip and stays the authoritative bound.
            match tokio::time::timeout(
                SERVE_ASK_TIMEOUT,
                self.0.ask(
                    self.1.clone(),
                    SlateCommand { session_id, path },
                    SERVE_ASK_TIMEOUT,
                ),
            )
            .await
            {
                Ok(Ok(value)) => Ok(value.decode::<SlateServeOutcome>().unwrap_or_else(|_| {
                    SlateServeOutcome::refused("the slate actor's reply did not decode".to_owned())
                })),
                Ok(Err(_report)) => Err(SlateServeTransportError::Mailbox),
                Err(_) => Err(SlateServeTransportError::Timeout),
            }
        }
    }

    Arc::new(Impl(system, actor_path))
}
