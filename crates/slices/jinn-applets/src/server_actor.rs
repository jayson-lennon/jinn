//! The applets serving actor — the one authority on whether applets are
//! reachable, and from where.
//!
//! Applets serve from the web UI's own router, so this actor binds
//! nothing: the serving phase is the web UI's. The web UI's origin
//! arrives through a `OnceLock` it fills once its listener has bound —
//! the same seam the canvas actor reads — and until then every answer is
//! the offline fact. The store actor asks an [`EnsureServing`] on every
//! open (the reply is the origin to build the applet's URL from); the
//! picker's opener publishes a
//! [`WakeAppletsServer`](jinn_applets_msg::WakeAppletsServer) on every
//! open of the picker, and the actor answers a wake by republishing the
//! fact as it stands, so a fresh picker always sees the live address.

mod handlers;

use trouper::actor::ActorPath;
use trouper::actor::{MsgHandler, ServiceActor};
use trouper::context::MsgCtx;
use trouper::registry::RegistryError;
use trouper::system::ActorSystem;

/// The actor's registered path segment.
pub const APPLETS_ACTOR_NAME: &str = "applets-server";

/// The internal command the store actor sends on an applet open: ask
/// for the origin applets serve from.
///
/// Rides the actor's mailbox as an ask — the reply is the web UI's
/// origin, or the offline refusal. Not a bus schema: it is
/// actor-internal, between the two actors of one slice.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, trouper::schema::Command)]
#[schema(description = "Ask for the origin applets serve from.")]
pub struct EnsureServing;

impl jinn_slices::BusMessage for EnsureServing {}

/// The ask's reply: the web UI's origin once it has bound, the offline
/// refusal before.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, trouper::schema::Event)]
#[schema(description = "Reply to an EnsureServing ask.")]
pub struct EnsureServingOutcome {
    /// Whether applets are reachable.
    pub ok: bool,
    /// The web UI's `http://host:port`. Empty while offline.
    pub origin: String,
    /// The failure sentence on refusal, empty on success.
    pub error: String,
}

impl EnsureServingOutcome {
    /// The success outcome, carrying the origin.
    #[must_use]
    pub fn serving(origin: &str) -> Self {
        Self {
            ok: true,
            origin: origin.to_owned(),
            error: String::new(),
        }
    }

    /// The offline outcome, carrying the sentence.
    #[must_use]
    pub fn offline(error: String) -> Self {
        Self {
            ok: false,
            origin: String::new(),
            error,
        }
    }
}

impl jinn_slices::BusMessage for EnsureServingOutcome {}

/// The applets serving actor.
pub struct AppletsServerActor {
    /// The web UI's origin (`http://host:port`), filled by the web UI
    /// once its listener binds. `None` until then.
    webui_base: std::sync::Arc<std::sync::OnceLock<String>>,
    /// The bus, for the serving fact.
    bus: jinn_slices::bus::BusService,
}

impl ServiceActor for AppletsServerActor {
    // Never called: spawned via `init_with` (typed deps cannot ride
    // JSON args).
    #[expect(
        clippy::unused_async_trait_impl,
        reason = "the ServiceActor trait's init is async by definition; this actor spawns via init_with and init is a hard error"
    )]
    async fn init(_args: &trouper::json::Json) -> Result<Self, error_stack::Report<RegistryError>> {
        Err(error_stack::Report::new(RegistryError::InvalidSpec)
            .attach("AppletsServerActor spawns via init_with"))
    }
}

/// Dependencies for [`AppletsServerActor`].
#[derive(Clone)]
pub struct AppletsServerActorDeps {
    /// The slot the web UI fills with its origin once bound; the actor
    /// reads it on every ask and wake.
    pub webui_base: std::sync::Arc<std::sync::OnceLock<String>>,
    /// The bus, for the serving fact.
    pub bus: jinn_slices::bus::BusService,
}

impl AppletsServerActor {
    /// Spawns the actor.
    pub fn spawn(system: &ActorSystem, deps: &AppletsServerActorDeps) -> ActorPath {
        let path = ActorPath::new(APPLETS_ACTOR_NAME);
        trouper::builder::spawn_service_builder::<Self>(system)
            .at(path.clone())
            .init_with({
                let deps = deps.clone();
                move || {
                    Box::pin(async move {
                        Ok(Self {
                            webui_base: deps.webui_base,
                            bus: deps.bus,
                        })
                    })
                }
            })
            .handles::<EnsureServing>()
            // The picker's opener wakes the actor on every open, so the
            // picker's status line reflects the web UI's live phase.
            .handles::<jinn_applets_msg::WakeAppletsServer>()
            .emits::<EnsureServingOutcome>()
            // Every serving transition announces the fact so the picker's
            // footer can never strand on a dead address.
            .emits::<jinn_applets_msg::AppletsServingChanged>()
            .start()
    }

    /// The web UI's origin, when the web UI has bound one.
    pub(crate) fn webui_base(&self) -> Option<String> {
        self.webui_base.get().cloned()
    }

    /// Announces the serving phase on the bus: the web UI's origin once
    /// it has bound, the offline fact before.
    pub(crate) async fn publish_serving(&self, origin: Option<&str>) {
        let (serving, origin) = match origin {
            Some(origin) => (true, origin.to_owned()),
            None => (false, String::new()),
        };
        self.bus
            .publish(jinn_applets_msg::AppletsServingChanged { serving, origin })
            .await;
    }
}

impl MsgHandler<EnsureServing> for AppletsServerActor {
    async fn handle(&mut self, msg: &EnsureServing, ctx: &mut MsgCtx<'_>) {
        handlers::handle_ensure_serving(self, msg, ctx);
    }
}

// A picker wake: republish the phase. Idempotent by design — the picker
// publishes one on every open, and a wake never changes anything.
impl MsgHandler<jinn_applets_msg::WakeAppletsServer> for AppletsServerActor {
    async fn handle(&mut self, _msg: &jinn_applets_msg::WakeAppletsServer, _ctx: &mut MsgCtx<'_>) {
        handlers::handle_wake(self).await;
    }
}
