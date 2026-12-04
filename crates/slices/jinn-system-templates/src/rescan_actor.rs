//! The system-templates rescan actor.
//!
//! The config-watch slice publishes `ResourcesChanged` when the config dir
//! changes on disk; this actor rescans the template directory and
//! republishes the catalog. The session actor's handler owns the cell
//! update and the session rewrites, exactly as the persona rescan does.

use marked_path::Absolute;
use marked_path::MarkedPathBuf;
use trouper::actor::MsgHandler;
use trouper::actor::ServiceActor;
use trouper::builder::spawn_service_builder;
use trouper::context::MsgCtx;
use trouper::prelude::ActorPath;
use trouper::registry::RegistryError;
use trouper::system::ActorSystem;

use jinn_kernel::common::services::Services;
use jinn_system_templates_msg::SystemTemplatesLoaded;

pub const SYSTEM_TEMPLATES_RESCAN_PATH: &str = "system-templates-rescan-actor";

pub struct SystemTemplatesRescanActor {
    /// Runtime services — the templates dir comes from the shared paths.
    services: Services,
}

impl ServiceActor for SystemTemplatesRescanActor {
    #[expect(
        clippy::unused_async_trait_impl,
        reason = "trait contract: init is never called (spawn uses init_with)"
    )]
    async fn init(_args: &trouper::json::Json) -> Result<Self, error_stack::Report<RegistryError>> {
        // Never called: the spawn helper injects services via `init_with`.
        Err(
            error_stack::IntoReport::into_report(RegistryError::InvalidSpec)
                .attach("SystemTemplatesRescanActor is spawned via init_with"),
        )
    }
}

impl SystemTemplatesRescanActor {
    /// Spawns the actor at its static path, subscribing to
    /// `ResourcesChanged` and emitting `SystemTemplatesLoaded`.
    pub fn spawn(system: &ActorSystem, services: Services) -> ActorPath {
        spawn_service_builder::<Self>(system)
            .at(ActorPath::new(SYSTEM_TEMPLATES_RESCAN_PATH))
            .init_with({
                move || {
                    let services = services.clone();
                    Box::pin(async move { Ok(Self { services }) })
                }
            })
            .handles::<jinn_boot_msg::ResourcesChanged>()
            .emits::<SystemTemplatesLoaded>()
            .start()
    }

    /// Re-scans the template directory and republishes the catalog.
    fn rescan_and_publish(&self) -> SystemTemplatesLoaded {
        let dir: MarkedPathBuf<Absolute> = self.services.paths.system_templates_dir();
        SystemTemplatesLoaded {
            templates: crate::scan::scan(&dir),
            error: None,
        }
    }
}

impl MsgHandler<jinn_boot_msg::ResourcesChanged> for SystemTemplatesRescanActor {
    async fn handle(&mut self, _msg: &jinn_boot_msg::ResourcesChanged, ctx: &mut MsgCtx<'_>) {
        // The event carries no payload, so this rescans on every resource
        // change; the rescan is cheap and idempotent when this directory
        // is not the one that changed.
        ctx.publish(self.rescan_and_publish());
    }
}
