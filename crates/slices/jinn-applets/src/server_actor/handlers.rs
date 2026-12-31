//! Message handlers for [`AppletsServerActor`] — the two asks that read
//! the web UI's phase.
//!
//! Both read the same `OnceLock` the web UI fills on bind, so an open
//! and a picker wake can never disagree about where applets live.

use trouper::context::MsgCtx;

use crate::server_actor::{AppletsServerActor, EnsureServing};

/// Handles an ensure ask: the web UI's origin, or the offline refusal.
///
/// No fact is published: the phase did not change, and the picker's
/// footer already holds whatever the web UI last announced.
pub(crate) fn handle_ensure_serving(
    actor: &mut AppletsServerActor,
    _msg: &EnsureServing,
    ctx: &mut MsgCtx<'_>,
) {
    match actor.webui_base() {
        Some(origin) => ctx.reply(crate::server_actor::EnsureServingOutcome::serving(&origin)),
        None => ctx.reply(crate::server_actor::EnsureServingOutcome::offline(
            "the web UI has not bound a listener yet, so applets are not reachable; \
             open the applets picker again once it has"
                .to_owned(),
        )),
    }
}

/// Handles a picker wake: republish the phase as it stands, so a fresh
/// picker sees the live address whether or not the web UI has bound.
pub(crate) async fn handle_wake(actor: &mut AppletsServerActor) {
    let origin = actor.webui_base();
    actor.publish_serving(origin.as_deref()).await;
}
