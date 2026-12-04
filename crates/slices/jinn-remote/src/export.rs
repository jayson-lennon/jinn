//! `POST /export` — one known session, written to one file on this instance.
//!
//! The route asks the export slice to do the work: it publishes the same
//! [`ExportSessionToFile`] the chat's `/export` publishes and awaits exactly
//! one of the slice's two outcome events. Nothing about rendering, formats,
//! or path rules lives here — the export slice owns the write, and the
//! contract crate owns the destination rules and the "where is this
//! session's cwd" lookup this route needs to resolve a relative destination.
//!
//! The flow, and why it is in this order:
//!
//! 1. Validate the session id and find the session's cwd — live state first,
//!    then the store, so an archived session answers without being activated.
//!    An unknown id is a 404 before anything is published.
//! 2. Resolve the destination from the request's path against that cwd. The
//!    command's path is always a concrete absolute file path; "no path" is
//!    this route's vocabulary and resolves to the default name here.
//! 3. Spawn the outcome listener, **then** publish the command. The
//!    subscription must exist before the export actor can answer.
//! 4. Await the outcome under a bounded deadline. A failure event carries
//!    the stage that failed, which maps to the HTTP status without parsing
//!    the sentence; the sentence itself rides to the caller as the body.
//!
//! A listener whose channel closed (the handler's future was dropped — the
//! client went away) stops itself on the next bus traffic, the way `/run`'s
//! completion listener does.

use std::sync::atomic::{AtomicU64, Ordering};

use jinn_core_types::SessionId;
use jinn_export_msg::lookup::LookupError;
use jinn_export_msg::path::ResolvePathError;
use jinn_export_msg::{ExportCompleted, ExportFailed, ExportFailureReason, ExportSessionToFile};
use jinn_kernel::Services;
use jinn_remote_msg::ExportRequest;
use jinn_remote_msg::ExportResponse;
use jinn_slices::bus::BusService;
use trouper::actor::ActorPath;
use trouper::actor::MsgHandler;
use trouper::actor::ServiceActor;
use trouper::context::MsgCtx;
use trouper::registry::RegistryError;
use wherror::Error;

/// The one wait budget for an export. Generous for a large session (the
/// renderer base64-encodes every attached image), bounded so a reply that
/// never comes cannot hang a `curl`.
pub const EXPORT_WAIT: core::time::Duration = core::time::Duration::from_secs(120);

/// Why a `POST /export` was refused or failed.
///
/// Every variant knows its HTTP status and its one-sentence body, so the
/// handler is a single map.
#[derive(Debug, Error)]
pub enum ExportError {
    /// The request's `session_id` is not a UUID.
    #[error("session_id is not a valid session id")]
    BadSessionId,
    /// No loaded session and no stored session carries the id.
    #[error("no session with id {0}")]
    UnknownSession(SessionId),
    /// The session store could not be read while looking the session up.
    #[error("cannot read the session store: {0}")]
    Store(String),
    /// The destination could not be resolved against the session's cwd.
    #[error("{0}")]
    ResolvePath(String),
    /// The export slice refused or failed after the command was published.
    #[error("{sentence}")]
    Actor {
        /// Which stage failed.
        reason: ExportFailureReason,
        /// The export slice's own sentence.
        sentence: String,
    },
    /// The outcome listener died without an answer.
    #[error("the export's outcome listener terminated before it answered")]
    ListenerGone,
    /// No outcome arrived before the wait budget ran out.
    #[error("the export did not answer within {} seconds", EXPORT_WAIT.as_secs())]
    TimedOut,
}

impl ExportError {
    /// The HTTP status this refusal or failure maps to.
    #[must_use]
    pub const fn status(&self) -> u16 {
        match self {
            // Malformed request: the client's.
            Self::BadSessionId | Self::ResolvePath(_) => 400,
            // A well-formed request naming a session that does not exist.
            Self::UnknownSession(_) => 404,
            // The export slice refused the destination the client named.
            Self::Actor { reason, .. } => match reason {
                ExportFailureReason::UnknownSession => 404,
                ExportFailureReason::UnsupportedExtension | ExportFailureReason::ResolvePath => 400,
                ExportFailureReason::Write | ExportFailureReason::WorkerPanicked => 500,
            },
            // Everything else is the instance's own trouble.
            Self::Store(_) | Self::ListenerGone | Self::TimedOut => 500,
        }
    }

    /// The error sentence the JSON body carries.
    #[must_use]
    pub fn sentence(&self) -> String {
        self.to_string()
    }
}

/// How the awaited export ended, as the listener forwards it.
#[derive(Debug)]
pub enum ExportOutcome {
    /// The file was written; carries its path.
    Completed(String),
    /// The export slice failed; carries the stage and the sentence.
    Failed(ExportFailureReason, String),
}

/// Dependencies for spawning an [`ExportOutcomeListenerActor`].
#[derive(Debug)]
pub struct ExportOutcomeListenerDeps {
    /// The system to spawn onto (the same fabric `bus` publishes through).
    pub system: trouper::system::ActorSystem,
    /// The session whose outcome is awaited.
    pub session_id: SessionId,
    /// Sender half of the outcome channel; forwarded on the first outcome
    /// event for `session_id`.
    pub outcome: tokio::sync::oneshot::Sender<ExportOutcome>,
}

/// A one-shot actor that awaits one export's outcome.
///
/// Subscribes to both outcome events, forwards the first one that names its
/// session, and stops itself — whichever event it was. A closed channel is
/// the abort path, noticed on the next bus traffic.
#[derive(Debug)]
pub struct ExportOutcomeListenerActor {
    session_id: SessionId,
    outcome: Option<tokio::sync::oneshot::Sender<ExportOutcome>>,
}

impl ExportOutcomeListenerActor {
    /// Spawns the listener onto the trouper system.
    ///
    /// Returns only after the subscription is live, so the caller may
    /// publish the command afterwards without a race.
    pub fn spawn(deps: ExportOutcomeListenerDeps) -> ActorPath {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let path = ActorPath::new(format!(
            "jinn.remote.export-outcome-listener.{}",
            SEQ.fetch_add(1, Ordering::SeqCst)
        ));
        trouper::builder::spawn_service_builder::<Self>(&deps.system)
            .at(path.clone())
            .init_with({
                let session_id = deps.session_id;
                let outcome = deps.outcome;
                move || {
                    let session_id = session_id.clone();
                    let outcome = outcome;
                    Box::pin(async move {
                        Ok(Self {
                            session_id,
                            outcome: Some(outcome),
                        })
                    })
                }
            })
            .handles::<ExportCompleted>()
            .handles::<ExportFailed>()
            .mailbox(16, trouper::inbox::OverloadPolicy::Block)
            .start();
        // The declaration is the readiness point.
        path
    }

    /// Forwards `outcome` for this listener's session and stops.
    ///
    /// Returns early, without stopping, for another session's event: two
    /// exports at once each have their own listener on the same fabric.
    fn forward(&mut self, session_id: &SessionId, outcome: ExportOutcome, ctx: &mut MsgCtx<'_>) {
        if self
            .outcome
            .as_ref()
            .is_none_or(tokio::sync::oneshot::Sender::is_closed)
        {
            ctx.stop_self();
            return;
        }
        if session_id != &self.session_id {
            return;
        }
        if let Some(sender) = self.outcome.take() {
            let _ = sender.send(outcome);
        }
        ctx.stop_self();
    }
}

impl ServiceActor for ExportOutcomeListenerActor {
    #[expect(
        clippy::unused_async_trait_impl,
        reason = "ServiceActor::init is async by trait contract; this impl never awaits"
    )]
    async fn init(_args: &trouper::json::Json) -> Result<Self, error_stack::Report<RegistryError>> {
        // Never called: spawned via `init_with` (typed deps cannot ride
        // JSON args).
        Err(error_stack::Report::new(RegistryError::InvalidSpec)
            .attach("ExportOutcomeListenerActor spawns via init_with"))
    }
}

impl MsgHandler<ExportCompleted> for ExportOutcomeListenerActor {
    async fn handle(&mut self, msg: &ExportCompleted, ctx: &mut MsgCtx<'_>) {
        self.forward(
            &msg.session_id,
            ExportOutcome::Completed(msg.path.to_string()),
            ctx,
        );
    }
}

impl MsgHandler<ExportFailed> for ExportOutcomeListenerActor {
    async fn handle(&mut self, msg: &ExportFailed, ctx: &mut MsgCtx<'_>) {
        self.forward(
            &msg.session_id,
            ExportOutcome::Failed(msg.reason, msg.sentence.clone()),
            ctx,
        );
    }
}

/// Handles one `POST /export`.
///
/// The command is published only once the session is known and the
/// listener's subscription is live, so a request that is refused reaches no
/// actor and a request that is accepted cannot miss its answer.
///
/// # Errors
///
/// Returns [`ExportError`] for every refusal and failure; the caller maps it
/// to the HTTP response.
pub async fn handle_export(
    services: &Services,
    state: &jinn_kernel::State,
    bus: &BusService,
    request: &ExportRequest,
) -> Result<ExportResponse, ExportError> {
    let session_id =
        SessionId::try_from_string(&request.session_id).ok_or(ExportError::BadSessionId)?;
    let cwd = jinn_export_msg::lookup::session_cwd(services, state, &session_id)
        .await
        .map_err(|error| lookup_error(&error))?;
    let path = resolve_destination(request.path.as_deref(), &cwd)?;

    let (outcome, receiver) = tokio::sync::oneshot::channel();
    ExportOutcomeListenerActor::spawn(ExportOutcomeListenerDeps {
        system: services.trouper_system.clone(),
        session_id: session_id.clone(),
        outcome,
    });
    bus.publish(ExportSessionToFile {
        session_id: session_id.clone(),
        path,
    })
    .await;

    match tokio::time::timeout(EXPORT_WAIT, receiver).await {
        Ok(Ok(ExportOutcome::Completed(path))) => Ok(ExportResponse {
            session_id: session_id.to_string(),
            path,
        }),
        Ok(Ok(ExportOutcome::Failed(reason, sentence))) => {
            Err(ExportError::Actor { reason, sentence })
        }
        Ok(Err(_)) => Err(ExportError::ListenerGone),
        Err(_) => Err(ExportError::TimedOut),
    }
}

/// The lookup's failure, in this route's vocabulary.
fn lookup_error(error: &error_stack::Report<LookupError>) -> ExportError {
    match error.current_context() {
        LookupError::UnknownSession(id) => ExportError::UnknownSession(id.clone()),
        LookupError::Store(_) => ExportError::Store(error.to_string()),
    }
}

/// The destination for a wire request, through the contract's one copy of
/// the destination rules.
///
/// An absent path is the default name (the empty argument); anything else is
/// typed text the rules resolve — absolute verbatim, `~` expanded, relative
/// joined onto the session's cwd.
fn resolve_destination(
    path: Option<&str>,
    cwd: &marked_path::MarkedPathBuf<marked_path::Absolute>,
) -> Result<marked_path::MarkedPathBuf<marked_path::Absolute>, ExportError> {
    jinn_export_msg::path::resolve_export_path(path.unwrap_or(""), cwd)
        .map_err(|ResolvePathError { reason }| ExportError::ResolvePath(reason))
}
