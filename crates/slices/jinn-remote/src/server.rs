//! The axum control surface — six routes over loopback HTTP.
//!
//! [`router`] builds the application; [`ServerShared`] is the state the
//! handlers reach through axum's `State` extractor: the live session
//! state, the bus, this instance's identity for `/health`, and the run
//! context `/run` builds sessions from.
//!
//! Delivery logic lives in [`crate::delivery`], run logic in
//! [`crate::run`], and export logic in [`crate::export`]; the handlers here
//! are the HTTP layer only — parse the request, call it, map the outcome.

use axum::Json;
use axum::Router;
use axum::extract::State as AxumState;
use axum::http::StatusCode;
use axum::routing::get;
use axum::routing::post;
use jinn_kernel::State;
use jinn_remote_msg::EndpointsResponse;
use jinn_remote_msg::ErrorBody;
use jinn_remote_msg::ExportRequest;
use jinn_remote_msg::ExportResponse;
use jinn_remote_msg::HealthResponse;
use jinn_remote_msg::RunRequest;
use jinn_remote_msg::RunResponse;
use jinn_remote_msg::SendAck;
use jinn_remote_msg::SendRequest;
use jinn_remote_msg::SessionInfo;
use jinn_remote_msg::SessionsResponse;
use jinn_slices::bus::BusService;

use crate::decide::{DecideRequest, DecideResponse};
use crate::run::RunCtx;

/// The state every handler shares.
#[derive(Clone)]
pub struct ServerShared {
    /// The live session registry and this process's app state.
    state: State,
    /// The message fabric, for delivery publications.
    bus: BusService,
    /// This instance's pid (reported by `/health`).
    pid: u32,
    /// The bound port (reported by `/health`).
    port: u16,
    /// The serving binary's version (reported by `/health`).
    version: String,
    /// What `/run` builds a session from: the same state and bus plus
    /// the config, services, and persona catalog.
    run: RunCtx,
}

impl ServerShared {
    #[must_use]
    pub fn new(
        state: State,
        bus: BusService,
        pid: u32,
        port: u16,
        version: String,
        run: RunCtx,
    ) -> Self {
        Self {
            state,
            bus,
            pid,
            port,
            version,
            run,
        }
    }

    /// The same shared state over a re-read run context — what a rebind
    /// hands the rebuilt server.
    #[must_use]
    pub fn with_run_ctx(mut self, run: RunCtx) -> Self {
        self.run = run;
        self
    }
}

/// Builds the control surface's routes.
pub fn router(shared: ServerShared) -> Router {
    Router::new()
        .route("/health", get(health))
        .route("/sessions", get(sessions))
        .route("/endpoints", get(endpoints))
        .route("/send", post(send))
        .route("/run", post(run))
        .route("/decide", post(decide))
        .route("/export", post(export))
        .with_state(shared)
}

/// `GET /health` — instance identity.
async fn health(AxumState(shared): AxumState<ServerShared>) -> Json<HealthResponse> {
    Json(HealthResponse {
        pid: shared.pid,
        version: shared.version,
        port: shared.port,
    })
}

/// `GET /sessions` — the live in-memory sessions.
async fn sessions(AxumState(shared): AxumState<ServerShared>) -> Json<SessionsResponse> {
    let guard = shared.state.read();
    let sessions = guard
        .session
        .iter()
        .map(|(id, session)| SessionInfo {
            id: id.to_string(),
            title: session.title().map(ToOwned::to_owned),
            phase: session.phase().as_str().to_owned(),
            bot: session.is_bot(),
        })
        .collect();
    Json(SessionsResponse { sessions })
}

/// The one error shape every refusal on this surface answers with.
fn bad_request(sentence: impl Into<String>) -> (StatusCode, Json<ErrorBody>) {
    (
        StatusCode::BAD_REQUEST,
        Json(ErrorBody {
            error: sentence.into(),
        }),
    )
}

/// `GET /endpoints`'s query string.
#[derive(Debug, Clone, serde::Deserialize)]
struct EndpointsQuery {
    model: String,
}

/// `GET /endpoints?model=<id>` — the routing tags a model can be sent
/// through, and the seeded one. An unknown model answers the JSON error
/// body with a 400; a lookup failure answers 400 naming the source, so a
/// client never mistakes an unreadable list for an empty one.
async fn endpoints(
    AxumState(shared): AxumState<ServerShared>,
    axum::extract::Query(query): axum::extract::Query<EndpointsQuery>,
) -> Result<Json<EndpointsResponse>, (StatusCode, Json<ErrorBody>)> {
    let model = query.model.trim();
    if model.is_empty() {
        return Err(bad_request("model must be named"));
    }
    let resolved = jinn_kernel::common::provider_resolution::registry_model_name_resolver(
        &shared.run.services.provider_registry,
    )
    .resolve(model)
    .ok_or_else(|| bad_request(format!("unknown model `{model}`")))?;
    let tags = shared
        .run
        .endpoint_tags(&resolved)
        .await
        .map_err(|why| bad_request(format!("could not list `{model}`'s endpoints: {why}")))?;
    Ok(Json(EndpointsResponse {
        model: resolved.clone(),
        pinned: shared
            .run
            .services
            .provider_registry
            .pinned_endpoint_tag(&resolved),
        endpoints: tags,
    }))
}

/// `POST /send` — deliver text into a live session.
///
/// Body parse failures and domain refusals both answer with the JSON
/// error body; a refusal's status comes from the error's own mapping.
async fn send(
    AxumState(shared): AxumState<ServerShared>,
    request: Result<Json<SendRequest>, axum::extract::rejection::JsonRejection>,
) -> Result<Json<SendAck>, (StatusCode, Json<ErrorBody>)> {
    let Json(request) = request.map_err(|rejection| {
        (
            StatusCode::BAD_REQUEST,
            Json(ErrorBody {
                error: format!("malformed request body: {rejection}"),
            }),
        )
    })?;
    match crate::delivery::handle_send(&shared.state, &shared.bus, &request).await {
        Ok(ack) => Ok(Json(ack)),
        Err(error) => {
            let status =
                StatusCode::from_u16(error.status()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
            Err((
                status,
                Json(ErrorBody {
                    error: error.sentence(),
                }),
            ))
        }
    }
}

/// `POST /export` — one known session, written to one file on this
/// instance.
///
/// The file lands on the instance's disk; the body names its absolute path.
/// An unknown session is a 404, a destination the export slice refuses (an
/// extension with no renderer) a 400, and a failed write a 500 — each
/// carrying the export slice's own sentence.
async fn export(
    AxumState(shared): AxumState<ServerShared>,
    request: Result<Json<ExportRequest>, axum::extract::rejection::JsonRejection>,
) -> Result<Json<ExportResponse>, (StatusCode, Json<ErrorBody>)> {
    let Json(request) = request.map_err(|rejection| {
        (
            StatusCode::BAD_REQUEST,
            Json(ErrorBody {
                error: format!("malformed request body: {rejection}"),
            }),
        )
    })?;
    match crate::export::handle_export(&shared.run.services, &shared.state, &shared.bus, &request)
        .await
    {
        Ok(reply) => Ok(Json(reply)),
        Err(error) => {
            let status =
                StatusCode::from_u16(error.status()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
            Err((
                status,
                Json(ErrorBody {
                    error: error.sentence(),
                }),
            ))
        }
    }
}

/// `POST /run` — one provider request, answered when its turn ends.
///
/// A refused request answers 400 with the refusal's sentence. A run
/// whose deadline passed answers 504 with whatever the session had
/// produced and `outcome: canceled`; the body is still a `RunResponse`,
/// so a client reads one shape on every outcome.
async fn run(
    AxumState(shared): AxumState<ServerShared>,
    headers: axum::http::HeaderMap,
    request: Result<Json<RunRequest>, axum::extract::rejection::JsonRejection>,
) -> Result<(StatusCode, Json<RunResponse>), (StatusCode, Json<ErrorBody>)> {
    let Json(request) = request.map_err(|rejection| {
        (
            StatusCode::BAD_REQUEST,
            Json(ErrorBody {
                error: format!("malformed request body: {rejection}"),
            }),
        )
    })?;
    // The calling session, when a jinn session launched the caller. The
    // header is ambient metadata the Luau host stamps from the bash tool's
    // `JINN_SESSION_ID`; a missing or malformed value is simply no caller,
    // never a refusal — the request body is what `/run` validates.
    let caller = caller_session(&headers);
    match crate::run::handle_run(&shared.run, &request, caller).await {
        Ok(reply) => {
            let status = if reply.timed_out {
                StatusCode::GATEWAY_TIMEOUT
            } else {
                StatusCode::OK
            };
            Ok((status, Json(reply.response)))
        }
        Err(error) => {
            let status =
                StatusCode::from_u16(error.status()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
            Err((
                status,
                Json(ErrorBody {
                    error: error.sentence(),
                }),
            ))
        }
    }
}

/// `POST /decide` — one decision-model call, answered when the provider does.
///
/// A refused request answers 400 with the refusal's sentence; a failed
/// upstream answers 502 with the provider's. The body is `ErrorBody` either
/// way, so a client reads one shape on every failure — the same one `/run`
/// answers with.
async fn decide(
    AxumState(shared): AxumState<ServerShared>,
    headers: axum::http::HeaderMap,
    request: Result<Json<DecideRequest>, axum::extract::rejection::JsonRejection>,
) -> Result<(StatusCode, Json<DecideResponse>), (StatusCode, Json<ErrorBody>)> {
    let Json(request) = request.map_err(|rejection| {
        (
            StatusCode::BAD_REQUEST,
            Json(ErrorBody {
                error: format!("malformed request body: {rejection}"),
            }),
        )
    })?;
    // Set by `activate` before the listener spawns, so unset here means
    // the slice booted out of order — a 503, never a panic on a request.
    let handle = shared.run.services.decision.get().cloned().ok_or_else(|| {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(ErrorBody {
                error: "the decision handle is not set".to_owned(),
            }),
        )
    })?;
    // The session a jinn session's script names, so the call's node nests
    // under it — the same header `/run` parents its session to.
    let caller = caller_session(&headers);
    match crate::decide::handle_decide(handle.as_ref(), &shared.state, &request, caller).await {
        Ok(response) => Ok((StatusCode::OK, Json(response))),
        Err(report) => {
            let status = StatusCode::from_u16(crate::decide::status(report.current_context()))
                .unwrap_or(StatusCode::BAD_REQUEST);
            Err((
                status,
                Json(ErrorBody {
                    error: jinn_kernel::common::decision_resolution::sentence(&report),
                }),
            ))
        }
    }
}

/// The header a jinn session's script carries, naming that session: the
/// Luau host's `http` capability stamps it from the bash tool's
/// `JINN_SESSION_ID`, and `/run` parents the session it creates to it.
///
/// A string twin of `jinn_luau::caps::SESSION_HEADER`, not a shared
/// constant: the Luau crate is a dev-dependency here (the sample-script
/// integration test runs it), and the two slices share no crate above
/// `jinn-common` for one `&str`. The integration test drives the real
/// producer through to this consumer, which is what keeps them agreed.
const SESSION_HEADER: &str = "X-Jinn-Session";

/// The session the request's `X-Jinn-Session` header names, if it names a
/// well-formed id at all.
fn caller_session(headers: &axum::http::HeaderMap) -> Option<jinn_core_types::SessionId> {
    headers
        .get(SESSION_HEADER)
        .and_then(|value| value.to_str().ok())
        .and_then(jinn_core_types::SessionId::try_from_string)
}
