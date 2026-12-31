//! The canvas actor's four handlers: the serve ask, the metrics drain, a
//! session becoming active, and a session leaving the live map.
//!
//! Every serve runs the same sequence — validate the file, read the web
//! UI's origin, arm the watcher, install the record, answer — whether it
//! is a session's first canvas, a swap of its current one, or a bound
//! canvas brought back on activation. The watcher is armed before the
//! record is installed so a browser that loads the page before the watch
//! exists cannot miss the first edit.
//!
//! A tool serve additionally binds the artifact to the session durably
//! (through the store), so activation can bring it back; an activation
//! does not re-bind, only re-serves. A bound file that has vanished
//! since clears the binding rather than leaving a route that 404s.

use std::path::Path;

use jinn_canvas_msg::{
    CANVAS_ROUTE_PREFIX, CanvasCommand, CanvasMetricsDrainOutcome, CanvasRecord,
    CanvasServeOutcome, DrainCanvasMetrics,
};
use jinn_kernel::protocol::system::ActiveSessionChanged;
use jinn_session_msg::SessionRemoved;
use jinn_session_store_msg::SetSessionCanvas;
use marked_path::MarkedPathAccess as _;
use trouper::context::MsgCtx;

use crate::canvas_actor::CanvasActor;
use crate::errors::CanvasServeError;

/// Handles a serve ask: validate, arm, install, bind, answer.
pub(crate) fn handle_serve(actor: &mut CanvasActor, msg: &CanvasCommand, ctx: &mut MsgCtx<'_>) {
    match serve(actor, msg) {
        Ok((url, artifact)) => {
            // The binding outlives the registry entry: it is what lets a
            // later activation bring this canvas back without the tool.
            // The store owns the session map, so it is asked, not written.
            ctx.publish(SetSessionCanvas {
                session_id: msg.session_id.clone(),
                artifact: Some(artifact.to_string()),
            });
            ctx.reply(CanvasServeOutcome::served(url, artifact.as_path()));
        }
        Err(sentence) => ctx.reply(CanvasServeOutcome::refused(sentence)),
    }
}

/// Handles a session becoming active: bring its bound canvas back.
pub(crate) fn handle_activated(
    actor: &mut CanvasActor,
    msg: &ActiveSessionChanged,
    ctx: &mut MsgCtx<'_>,
) {
    let Some(path) = actor.bound_artifact(&msg.session_id) else {
        return;
    };
    // Already serving this exact file: nothing to do, and re-arming the
    // watcher would only drop a live one.
    if actor
        .registry()
        .get(&msg.session_id)
        .is_some_and(|record| record.artifact.to_string() == path)
    {
        return;
    }
    if !Path::new(&path).is_file() {
        // The bound file is gone. Clear the binding so the dash stops
        // offering a page that cannot load; nothing is served.
        ctx.publish(SetSessionCanvas {
            session_id: msg.session_id.clone(),
            artifact: None,
        });
        return;
    }
    let ask = CanvasCommand {
        session_id: msg.session_id.clone(),
        path: path.clone(),
    };
    let Err(sentence) = serve(actor, &ask) else {
        return;
    };
    // A refusal here is not the user's to answer (no tool call is
    // waiting); it is logged, and the binding stays for a later attempt.
    tracing::warn!(
        session_id = %msg.session_id,
        "a bound canvas could not be re-served on activation: {sentence}"
    );
}

/// Handles a session leaving the live map: forget its canvas.
pub(crate) fn handle_removed(actor: &mut CanvasActor, msg: &SessionRemoved) {
    actor.uninstall(&msg.session_id);
}

/// Handles a drain ask: that session's buffered events, oldest first,
/// and nothing else's. A session with no canvas is the empty outcome.
pub(crate) fn handle_drain(
    actor: &mut CanvasActor,
    msg: &DrainCanvasMetrics,
    ctx: &mut MsgCtx<'_>,
) {
    let events = actor
        .registry()
        .get(&msg.session_id)
        .map(|record| record.drain_metrics())
        .unwrap_or_default();
    ctx.reply(CanvasMetricsDrainOutcome { events });
}

/// The validated artifact: canonical, absolute, classic-spelled.
type Validated = marked_path::MarkedPathBuf<marked_path::Absolute>;

/// One serve end to end. Synchronous: the watcher establishes without
/// awaiting, and the reply is the caller's.
fn serve(actor: &mut CanvasActor, msg: &CanvasCommand) -> Result<(String, Validated), String> {
    let artifact = validate(Path::new(msg.path.as_str()))?;

    // The web UI's origin must be known: without it there is no URL to
    // answer with, and the refusal names the fix.
    let Some(base) = actor.webui_base() else {
        return Err(refusal(
            &CanvasServeError::NoWebUiBind,
            "the web UI has not bound a listener, so there is no origin to serve a canvas on",
        ));
    };

    // A swap keeps whatever clicks the session's pages have posted and
    // the agent has not yet read: the buffer rides the old record.
    let metrics = actor
        .registry()
        .get(&msg.session_id)
        .map_or_else(CanvasActor::fresh_metrics, |record| record.metrics);

    let (reload_tx, watcher) = arm_watcher(&artifact)?;

    actor.install(
        msg.session_id.clone(),
        CanvasRecord {
            artifact: artifact.clone(),
            reload_tx,
            metrics,
        },
        watcher,
    );

    // The URL is the web UI's origin plus the session's route: the same
    // path the web UI's own router answers.
    Ok((
        format!("{base}{CANVAS_ROUTE_PREFIX}/{}", msg.session_id),
        artifact,
    ))
}

/// Arms the directory watcher on the artifact's parent, before the record
/// is installed, so the page's first connect subscribes to a signal that
/// already watches. A dead watcher means no live reload, never a wrong
/// render: the canvas still serves, with the slot empty.
fn arm_watcher(
    artifact: &Validated,
) -> Result<
    (
        tokio::sync::broadcast::Sender<()>,
        Option<std::sync::Arc<notify::RecommendedWatcher>>,
    ),
    String,
> {
    let Some(dir) = artifact.parent() else {
        return Err(refusal(
            &CanvasServeError::ArtifactRead,
            "the artifact has no parent directory to watch",
        ));
    };
    let (reload_tx, _reload_rx) = tokio::sync::broadcast::channel(16);
    let watcher = match crate::watcher::establish(dir.as_path(), reload_tx.clone()) {
        Ok(watcher) => Some(watcher),
        Err(report) => {
            tracing::warn!("canvas watcher establishment failed: {report}");
            None
        }
    };
    Ok((reload_tx, watcher))
}

/// Validates the artifact (exists, canonicalizes). Pure checks — no
/// actor state touched.
fn validate(path: &Path) -> Result<Validated, String> {
    if !path.is_file() {
        return Err(refusal(
            &CanvasServeError::ArtifactMissing,
            &format!(
                "the artifact must be an existing HTML file: {}",
                path.display()
            ),
        ));
    }
    // Canonicalize so the watcher parent and the file read see the
    // classic spelling a user recognizes, and the typed path strips the
    // Windows verbatim prefix.
    crate::server::canonical_artifact(path).map_err(|e| {
        refusal(
            &CanvasServeError::ArtifactRead,
            &format!(
                "failed to resolve the artifact path: {} ({e})",
                path.display()
            ),
        )
    })
}

/// The failure sentence: the cause, then the fix.
fn refusal(error: &CanvasServeError, detail: &str) -> String {
    format!("{detail}. {}", error.fix())
}
