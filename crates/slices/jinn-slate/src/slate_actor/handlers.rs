//! The slate actor's three handlers: the serve ask, a session becoming
//! active, and a session leaving the live map.
//!
//! Every serve runs the same sequence — validate the file, read the web
//! UI's origin, arm the watcher, install the record, answer — whether it
//! is a session's first slate, a swap of its current one, or a bound
//! slate brought back on activation. The watcher is armed before the
//! record is installed so a browser that loads the page before the watch
//! exists cannot miss the first edit.
//!
//! A tool serve additionally binds the artifact to the session durably
//! (through the store), so activation can bring it back; an activation
//! does not re-bind, only re-serves. A bound file that has vanished
//! since clears the binding rather than leaving a route that 404s.

use std::path::Path;

use jinn_kernel::protocol::system::ActiveSessionChanged;
use jinn_session_msg::SessionRemoved;
use jinn_session_store_msg::SetSessionSlate;
use jinn_slate_msg::{SLATE_ROUTE_PREFIX, SlateCommand, SlateRecord, SlateServeOutcome};
use marked_path::MarkedPathAccess as _;
use trouper::context::MsgCtx;

use crate::errors::SlateServeError;
use crate::slate_actor::SlateActor;

/// Handles a serve ask: validate, arm, install, bind, answer.
pub(crate) fn handle_serve(actor: &mut SlateActor, msg: &SlateCommand, ctx: &mut MsgCtx<'_>) {
    match serve(actor, msg) {
        Ok((url, artifact)) => {
            // The binding outlives the registry entry: it is what lets a
            // later activation bring this slate back without the tool.
            // The store owns the session map, so it is asked, not written.
            ctx.publish(SetSessionSlate {
                session_id: msg.session_id.clone(),
                artifact: Some(artifact.to_string()),
            });
            ctx.reply(SlateServeOutcome::served(url, artifact.as_path()));
        }
        Err(sentence) => ctx.reply(SlateServeOutcome::refused(sentence)),
    }
}

/// Handles a session becoming active: bring its bound slate back.
pub(crate) fn handle_activated(
    actor: &mut SlateActor,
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
        ctx.publish(SetSessionSlate {
            session_id: msg.session_id.clone(),
            artifact: None,
        });
        return;
    }
    let ask = SlateCommand {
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
        "a bound slate could not be re-served on activation: {sentence}"
    );
}

/// Handles a session leaving the live map: forget its slate.
pub(crate) fn handle_removed(actor: &mut SlateActor, msg: &SessionRemoved) {
    actor.uninstall(&msg.session_id);
}

/// The validated artifact: canonical, absolute, classic-spelled.
type Validated = marked_path::MarkedPathBuf<marked_path::Absolute>;

/// One serve end to end. Synchronous: the watcher establishes without
/// awaiting, and the reply is the caller's.
fn serve(actor: &mut SlateActor, msg: &SlateCommand) -> Result<(String, Validated), String> {
    let artifact = validate(Path::new(msg.path.as_str()))?;

    // The web UI's origin must be known: without it there is no URL to
    // answer with, and the refusal names the fix.
    let Some(base) = actor.webui_base() else {
        return Err(refusal(
            &SlateServeError::NoWebUiBind,
            "the web UI has not bound a listener, so there is no origin to serve a slate on",
        ));
    };

    let (reload_tx, watcher) = arm_watcher(&artifact)?;

    actor.install(
        msg.session_id.clone(),
        SlateRecord {
            artifact: artifact.clone(),
            reload_tx,
        },
        watcher,
    );

    // The URL is the web UI's origin plus the session's route: the same
    // path the web UI's own router answers.
    Ok((
        format!("{base}{SLATE_ROUTE_PREFIX}/{}", msg.session_id),
        artifact,
    ))
}

/// Arms the directory watcher on the artifact's parent, before the record
/// is installed, so the page's first connect subscribes to a signal that
/// already watches. A dead watcher means no live reload, never a wrong
/// render: the slate still serves, with the slot empty.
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
            &SlateServeError::ArtifactRead,
            "the artifact has no parent directory to watch",
        ));
    };
    let (reload_tx, _reload_rx) = tokio::sync::broadcast::channel(16);
    let watcher = match jinn_canvas::watcher::establish(dir.as_path(), reload_tx.clone()) {
        Ok(watcher) => Some(watcher),
        Err(report) => {
            tracing::warn!("slate watcher establishment failed: {report}");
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
            &SlateServeError::ArtifactMissing,
            &format!(
                "the artifact must be an existing HTML file: {}",
                path.display()
            ),
        ));
    }
    // Canonicalize through the helper the canvas server uses — the
    // watcher parent and the file read see the classic spelling a user
    // recognizes, and the typed path strips the Windows verbatim prefix.
    jinn_canvas::server::canonical_artifact(path).map_err(|e| {
        refusal(
            &SlateServeError::ArtifactRead,
            &format!(
                "failed to resolve the artifact path: {} ({e})",
                path.display()
            ),
        )
    })
}

/// The failure sentence: the cause, then the fix.
fn refusal(error: &SlateServeError, detail: &str) -> String {
    format!("{detail}. {}", error.fix())
}
