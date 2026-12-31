//! The applets slice — saved agent-built artifacts, served verbatim.
//!
//! Where the canvas slice serves one artifact per session with reload
//! and telemetry injection, this slice is the durable home: an agent
//! (per the `jinn-usage` skill's applet reference) copies an artifact
//! directory into `~/.local/share/jinn/applets/<id>/`, and the user reopens
//! it any time from the `<leader>sa` picker. The routes are static-only —
//! **no script injection of any kind** — and ride the web UI's own
//! listener, so an applet and the `/vendor/` libraries it references
//! resolve on one origin.
//!
//! Units, by module:
//!
//! - [`server`] — the routes the web UI mounts: `/applets/` is the
//!   barebones `Index of /applets/` listing of saved applets,
//!   `/applets/<id>/…` is read fresh from disk on every request. No
//!   `/ws`, no `/metrics`, no watcher, no vendor route of its own (the
//!   web UI's `/vendor/` answers on the same origin).
//! - [`catalog_fs`] — the on-disk catalog's reader/writer (`applets.json`
//!   scan and write-through) and the index page builder, shared by the
//!   store actor and the server.
//! - [`server_actor`] — the serving announcer: reads the web UI's origin
//!   from the slot the web UI fills on bind, answers the store actor's
//!   ensure ask with it, and republishes the serving fact on a wake.
//! - [`store_actor`] — owns the on-disk catalog (`applets.json`) and the
//!   applets directory: rescans on [`jinn_applets_msg::RescanApplets`], writes
//!   through rename and delete, and republishes the reconciled catalog.
//!   The open path (ensure + browser launch) also lives here, since
//!   route actions are synchronous.
//! - [`picker_republisher_actor`] — mirrors the store actor's catalog
//!   facts into the picker cell and folds the server actor's serving
//!   facts into its footer.
//! - [`picker_routes`] — the picker's overlay, scope, and key rows.
//! - [`picker_actions`] — the picker's route actions.
//! - [`picker_render`] — the picker's rendering.
//! - [`rename_popup`] — the input-capturing rename popup, the
//!   session-rename shape.
//! - [`browser`] — the URL builder and the per-platform launcher
//!   command resolution (`xdg-open`/`open`/`cmd /c start`).
//!
//! What this slice deliberately is not: a canvas replacement (no
//! injection, no watcher), a session library member (disjoint code), and
//! not a marketplace of manifests (an applet is a directory of files).

use std::sync::Arc;

pub mod browser;
pub mod catalog_fs;
pub mod picker_actions;
pub mod picker_render;
pub mod picker_republisher_actor;
pub mod picker_routes;
pub mod rename_popup;
pub mod server;
pub mod server_actor;
pub mod store_actor;

pub use jinn_applets_msg::{
    AppletEntry, AppletsCatalog, applets_catalog_slot, applets_picker_scope, applets_picker_slot,
    applets_rename_scope,
};
pub use picker_routes::{APPLETS_PICKER_BINDINGS, attach_applets_picker_rows};
pub use picker_routes::{register_applets_picker_enter_hook, register_applets_picker_input_hook};
pub use rename_popup::rename_scope;
pub use server_actor::AppletsServerActor;
pub use store_actor::AppletsStoreActor;

use jinn_slices::SliceHost;

/// Installs the applets slice: the serving actor, the store actor, and
/// the picker plus its republisher.
///
/// The picker's cells are catalog-registered (block 0); this resolves
/// them. Applets serve from the web UI's router, so nothing binds here:
/// the serving actor reads the web UI's origin through the `OnceLock` it
/// returns — the slot composition hands to the web UI, which fills it
/// once its listener has bound — and the router it returns is the one
/// composition hands the web UI to mount on that same listener. The
/// store actor reads the catalog lazily
/// on the first `RescanApplets` (the picker's opener publishes one),
/// never at activation, and reads `[webui] kiosk_command` at each
/// kiosk open, so a reloaded section takes effect without a restart. The
/// kiosk profile dir arrives resolved — `AppPaths::kiosk_profile_dir()`
/// at composition — because path derivation is composition's job, not a
/// slice's.
///
/// # Panics
///
/// Panics when the shared cell catalog has not registered the applets
/// catalog or picker slots — a bootstrap-ordering bug (the catalog
/// block must run before this slice), which aborts launch by contract.
#[expect(
    clippy::expect_used,
    reason = "bootstrap assertion: broken slice wiring must abort launch, not continue degraded"
)]
pub fn activate(
    host: &mut SliceHost<'_, jinn_slices::RenderFacts>,
    config: &jinn_config::ConfigLayer,
    applets_dir: &marked_path::MarkedPathBuf<marked_path::Absolute>,
    kiosk_profile_dir: &marked_path::MarkedPathBuf<marked_path::Absolute>,
    bus: &jinn_slices::bus::BusService,
) -> (Arc<std::sync::OnceLock<String>>, axum::Router) {
    let system: trouper::system::ActorSystem = host.system().clone();
    // The slot the web UI fills with its origin once bound; the serving
    // actor reads it on every ask and wake.
    let webui_base: Arc<std::sync::OnceLock<String>> = Arc::default();

    // The catalog cell, resolved from the shared catalog (registered in
    // block 0): the store actor writes it, the republisher mirrors it,
    // the picker's enter hook and render read the picker cell only.
    let catalog_cell = host
        .slices()
        .reader::<jinn_applets_msg::AppletsCatalog>(&jinn_applets_msg::applets_catalog_slot())
        .expect("the cell catalog registers the applets catalog slot before any slice activates");
    let picker_cell = host
        .slices()
        .reader::<jinn_applets_msg::AppletsPickerState>(&jinn_applets_msg::applets_picker_slot())
        .expect("the cell catalog registers the applets picker slot before any slice activates");

    // The store actor: catalog and directory mutations, plus the two
    // open paths. Its command subscriptions are the readiness point.
    // The launcher is the production wrapper injected as the trait
    // object the handler calls; tests swap the backend through the
    // deps.
    let launcher: std::sync::Arc<dyn crate::browser::KioskLauncher> =
        std::sync::Arc::new(crate::browser::RealKioskLauncher);
    AppletsStoreActor::spawn(
        &system,
        &store_actor::AppletsStoreActorDeps {
            applets_dir: applets_dir.clone(),
            catalog_cell: catalog_cell.clone(),
            bus: bus.clone(),
            server_actor: trouper::actor::ActorPath::new(
                server_actor::APPLETS_ACTOR_NAME.to_owned(),
            ),
            config: config.clone(),
            kiosk_profile: kiosk_profile_dir.clone(),
            launcher,
        },
    );

    // The serving actor: the one authority on the web UI's phase. Spawned
    // after the store so the ensure path's target exists — though an ask
    // cannot precede an open, and no open precedes the picker, which
    // binds its rows below.
    AppletsServerActor::spawn(
        &system,
        &server_actor::AppletsServerActorDeps {
            webui_base: Arc::clone(&webui_base),
            bus: bus.clone(),
        },
    );

    // The picker: overlay, rows, hooks.
    picker_routes::activate_picker(host, &picker_cell);

    // The republisher: repaints the open picker (and mirrors the catalog
    // cell) when a store event lands, and folds the server actor's
    // serving facts into the picker cell — the in-place refresh of
    // pattern B. Subscriptions live on the actor's own spawn builder.
    picker_republisher_actor::AppletsPickerRepublisherActor::spawn(
        &system,
        &picker_republisher_actor::AppletsPickerRepublisherActorDeps {
            picker_cell,
            catalog_cell,
        },
    );

    // The routes the web UI mounts, over the same root the store scans.
    let routes = crate::server::router(Arc::new(crate::server::ServerShared::new(
        applets_dir.clone(),
    )));
    (webui_base, routes)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::panic, reason = "test code")]

    use std::sync::Arc;
    use std::time::Duration;

    use jinn_testutil::bus_harness::Recorder;

    /// Spawns the serving actor over a fresh origin slot on a harness bus
    /// that records the serving facts.
    async fn spawn_actor() -> (
        Arc<std::sync::OnceLock<String>>,
        Recorder<jinn_applets_msg::AppletsServingChanged>,
        jinn_testutil::bus_harness::TestHarness,
    ) {
        let harness = jinn_testutil::bus_harness::TestHarness::new().await;
        let facts = harness
            .spawn_recorder::<jinn_applets_msg::AppletsServingChanged>()
            .await;
        let webui_base: Arc<std::sync::OnceLock<String>> = Arc::default();
        super::server_actor::AppletsServerActor::spawn(
            &harness.system().clone(),
            &super::server_actor::AppletsServerActorDeps {
                webui_base: Arc::clone(&webui_base),
                bus: harness.bus(),
            },
        );
        (webui_base, facts, harness)
    }

    /// The one serving fact the recorder holds, awaited.
    async fn one_fact(
        recorder: &Recorder<jinn_applets_msg::AppletsServingChanged>,
    ) -> jinn_applets_msg::AppletsServingChanged {
        let facts: Vec<jinn_applets_msg::AppletsServingChanged> =
            jinn_testutil::bus_harness::await_recorded(recorder, 1, Duration::from_secs(2)).await;
        facts.into_iter().next().expect("one fact was published")
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn a_wake_before_the_web_ui_binds_publishes_the_offline_fact() {
        // Given a spawned actor whose web UI has not bound.
        let (_slot, recorder, harness) = spawn_actor().await;

        // When the picker wakes it.
        harness.publish(jinn_applets_msg::WakeAppletsServer).await;

        // Then the fact says offline, with no origin.
        let fact = one_fact(&recorder).await;
        assert!(!fact.serving);
        assert_eq!(fact.origin, "");
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn a_wake_after_the_web_ui_binds_publishes_its_origin() {
        // Given a spawned actor whose web UI has bound an origin.
        let (slot, recorder, harness) = spawn_actor().await;
        let _ = slot.set("http://127.0.0.1:41234".to_owned());

        // When the picker wakes it.
        harness.publish(jinn_applets_msg::WakeAppletsServer).await;

        // Then the fact says serving, carrying that origin.
        let fact = one_fact(&recorder).await;
        assert!(fact.serving);
        assert_eq!(fact.origin, "http://127.0.0.1:41234");
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn an_ensure_before_the_web_ui_binds_is_refused() {
        // Given a spawned actor whose web UI has not bound.
        let (_slot, _recorder, harness) = spawn_actor().await;
        let actor = trouper::actor::ActorPath::new(super::server_actor::APPLETS_ACTOR_NAME);

        // When the store asks for the origin.
        let reply = harness
            .system()
            .ask(
                actor,
                super::server_actor::EnsureServing,
                Duration::from_secs(2),
            )
            .await
            .expect("the actor answers");

        // Then the outcome is the offline refusal.
        let outcome: super::server_actor::EnsureServingOutcome = reply.decode().expect("decodes");
        assert!(!outcome.ok);
        assert_eq!(outcome.origin, "");
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn an_ensure_after_the_web_ui_binds_answers_its_origin() {
        // Given a spawned actor whose web UI has bound an origin.
        let (slot, _recorder, harness) = spawn_actor().await;
        let _ = slot.set("http://127.0.0.1:41234".to_owned());
        let actor = trouper::actor::ActorPath::new(super::server_actor::APPLETS_ACTOR_NAME);

        // When the store asks for the origin.
        let reply = harness
            .system()
            .ask(
                actor,
                super::server_actor::EnsureServing,
                Duration::from_secs(2),
            )
            .await
            .expect("the actor answers");

        // Then the outcome carries that origin.
        let outcome: super::server_actor::EnsureServingOutcome = reply.decode().expect("decodes");
        assert!(outcome.ok);
        assert_eq!(outcome.origin, "http://127.0.0.1:41234");
    }
}
