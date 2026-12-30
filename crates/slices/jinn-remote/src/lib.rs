//! The remote slice — the external control surface of a running jinn.
//!
//! A live instance serves an unauthenticated loopback HTTP API (`/health`,
//! `/sessions`, `/endpoints`, `/send`, `/run`, `/decide`, `/export`) bound per
//! the `[remote]` config section,
//! and registers itself in an instance-registry file under the state dir
//! so the `jinn remote` CLI (or plain `curl`) can find it.
//!
//! Two delivery shapes, one rule each. `/send` is strictly delivery: it
//! reuses the two tested chat-input paths (queue → `EnqueueUserMessage`,
//! steer → `SubmitSteeringMessage`, a steer aimed at an idle session
//! falling back to queue) and refuses bot targets, because a raw send
//! would bypass `tell_session`'s bot composition. `/run` is the one
//! external path that creates a session: a fresh session built from the
//! request's profile, never active, run to completion, answered with its
//! last text, and archived.
//!
//! Units, by module:
//!
//! - [`delivery`] — `/send`: validate → route → publish; text is
//!   delivered verbatim, with no added attribution.
//! - [`run`] — `/run`: build the session, dispatch, await, answer,
//!   archive.
//! - [`run_listener_actor`] — the one-shot `TurnCompleted` listener
//!   the wait rides on.
//! - [`export`] — `/export`: find the session by id, publish the export
//!   slice's command, await its outcome, answer with the written path.
//! - [`settle`] — the run's discovery settle gate.
//! - [`server`] — the axum routes and the shared handler state.
//! - [`remote_actor`] — the listener actor: bind, registry write, serve
//!   task, best-effort deregistration.
//!
//! The `jinn remote` CLI client lives in the binary crate
//! (`src/remote_cli.rs`), not here: it needs no slice infrastructure,
//! only the `-msg` contract and the registry file.

pub mod decide;
pub mod decision_session;
pub mod delivery;
mod endpoint_reply;
pub mod export;
pub mod remote_actor;
pub mod run;
pub mod run_listener_actor;
pub mod server;
mod settle;

#[cfg(test)]
mod decide_tests;

#[cfg(test)]
mod remote_tests;

#[cfg(test)]
mod run_tests;

use error_stack::ResultExt as _;
use jinn_kernel::Services;
use jinn_kernel::State;
use jinn_persona_msg::Personas;
use jinn_persona_msg::personas_slot;
use jinn_slices::SliceHost;

/// Why remote activation failed.
#[derive(Debug, wherror::Error)]
#[error(debug)]
pub enum RemoteActivationError {
    /// The `[remote]` section failed to read, the bind failed to parse,
    /// the listener could not bind, or the registry write failed.
    #[error(debug)]
    Startup,
}

/// Installs the listener actor: bind → registry → serve.
///
/// Activation is fail-fast, mirroring canvas: a broken bind cannot
/// serve anything, so the failure aborts launch where it is visible
/// instead of starting an instance nothing can reach.
///
/// `config` is the same `jinn.toml` layer every slice receives — the
/// bind is read here, at activation, and re-read on every config
/// reload: a changed bind hot-rebinds (the control surface is
/// stateless HTTP) and rewrites the instance registry so `jinn remote`
/// discovery stays truthful. `services` feeds `/run`: the provider
/// registry resolves the request's model, the paths give the run its
/// home, the actor system hosts the completion listener. The function
/// is async because the bind and the registry write are; composition's
/// `activate_all` already runs on the actor runtime.
///
/// # Errors
///
/// Returns [`RemoteActivationError`] when the `[remote]` section is
/// unreadable, the bind is unparseable or not loopback, the port is
/// taken, or the registry file cannot be written.
///
/// # Panics
///
/// Panics if the cell catalog has not registered the persona slot —
/// `/run` could not validate a persona name and would be serving a
/// surface that pretends to.
#[expect(
    clippy::expect_used,
    reason = "bootstrap assertion: broken slice wiring must abort launch, not continue degraded"
)]
pub async fn activate(
    host: &mut SliceHost<'_, jinn_slices::RenderFacts>,
    config: &jinn_config::ConfigLayer,
    services: &Services,
    bus: jinn_slices::bus::BusService,
    state: State,
    registry_path: marked_path::MarkedPathBuf<marked_path::Absolute>,
) -> Result<(), error_stack::Report<RemoteActivationError>> {
    let remote_config = config
        .get::<jinn_preferences_config::schemas::RemoteConfig>()
        .change_context(RemoteActivationError::Startup)
        .attach("failed to read the [remote] config section")?;
    let bind = remote_config
        .parse_bind()
        .map_err(|report| report.change_context(RemoteActivationError::Startup))?;

    // Loopback only, no exceptions — the control surface has no
    // authentication, so it must not listen on an exposed interface.
    if !bind.ip().is_loopback() {
        return Err(
            error_stack::Report::new(RemoteActivationError::Startup).attach(format!(
                "the configured [remote] bind {bind} is not a loopback address; \
                 the control surface has no authentication"
            )),
        );
    }

    let personas = host
        .slices()
        .reader::<Personas>(&personas_slot())
        .expect("the cell catalog registers the persona slot before any slice activates");
    let run = run::RunCtx::new(
        state.clone(),
        config.clone(),
        services.clone(),
        personas,
        bus.clone(),
    );
    // The one production decision handle: the `/decide` route and the
    // `decide` tool both reach OpenRouter through it. Set before the
    // listener spawns so no request can arrive first.
    {
        let handle = decide::RemoteDecisionHandle::new(
            services.clone(),
            reqwest::Client::new(),
            state.clone(),
            bus.clone(),
        );
        let _ = services.decision.set(handle);
    }

    let system: trouper::system::ActorSystem = host.system().clone();
    let deps = remote_actor::RemoteListenerActorDeps {
        bind,
        config: config.clone(),
        state,
        bus,
        registry_path,
        pid: std::process::id(),
        version: env!("CARGO_PKG_VERSION").to_owned(),
        run,
        remote_port: services.remote_port.clone(),
    };
    remote_actor::RemoteListenerActor::spawn(&system, &deps)
        .await
        .change_context(RemoteActivationError::Startup)
        .attach("failed to spawn the remote listener actor")?;
    Ok(())
}
