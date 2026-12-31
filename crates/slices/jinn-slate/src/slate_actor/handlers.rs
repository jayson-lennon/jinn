//! The slate actor's one handler: the serve ask.
//!
//! Every serve runs the same sequence — validate the file, read the web
//! UI's origin, arm the watcher, install the record, answer — whether it
//! is a session's first slate or a swap of its current one. The watcher
//! is armed before the record is installed so a browser that loads the
//! page before the watch exists cannot miss the first edit.

use std::path::Path;

use jinn_slate_msg::{SLATE_ROUTE_PREFIX, SlateCommand, SlateRecord, SlateServeOutcome};
use marked_path::MarkedPathAccess as _;
use trouper::context::MsgCtx;

use crate::errors::SlateServeError;
use crate::slate_actor::SlateActor;

/// Handles a serve ask: validate, arm, install, answer.
pub(crate) fn handle_serve(actor: &mut SlateActor, msg: &SlateCommand, ctx: &mut MsgCtx<'_>) {
    match serve(actor, msg) {
        Ok((url, artifact)) => {
            ctx.reply(SlateServeOutcome::served(url, artifact.as_path()));
        }
        Err(sentence) => ctx.reply(SlateServeOutcome::refused(sentence)),
    }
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
