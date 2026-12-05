//! `POST /decide` — one decision-model call, answered when the provider does.
//!
//! Where [`crate::run`] builds a session and waits for a turn, a decision
//! call has no turn to run: it resolves a model, asks a decision service
//! the request's typed questions, and answers with the answers. Each
//! finished call is recorded as an `Automated` session node under its
//! caller — see [`crate::decision_session`] — so the user can open it and
//! see what was asked, what answered, and what it cost; the route itself
//! holds no state of its own.
//!
//! **Model resolution** is the request's `model` when it names one, and
//! otherwise the picked decision model in `state.toml`. With neither, the
//! route refuses with the chat path's help sentence adapted to name the
//! one way to pick a model: the `<leader>sd` picker. A decision call never
//! falls back to the session's chat model — a chat model cannot answer a
//! typed question, and the provider's error for one is opaque.
//!
//! **One wire.** Decision calls are served by OpenRouter; a model on any
//! other provider is refused with a sentence that says so, rather than
//! sent somewhere that cannot answer.
//!
//! **Questions.** A question may leave its `type` unstated: the kind is
//! read from the shape of its `criteria`, so one JSON shape works here, in
//! the `decide` tool, and in `jinn.llm.decide`. A question that cannot be
//! read is refused with serde's own reason, prefixed with the question's
//! key — the body never reaches the provider.
//!
//! **The handle.** [`RemoteDecisionHandle`] is the one production
//! [`DecisionHandle`]: it owns the HTTP client, resolves the model through
//! the kernel's resolver, and asks OpenRouter. The slice sets it on
//! `Services.decision` at activation so the `decide` tool reaches the same
//! wire this route does — one resolver, two callers, and the bare slug
//! reaches the wire from both.

use std::collections::BTreeMap;
use std::sync::Arc;

use error_stack::{Report, ResultExt as _};
use jinn_core_types::decision::{DecisionAnswer, DecisionQuestion, DecisionState};
use jinn_core_types::{DecisionCall, QuestionMap, SessionId, ToolCallId};
use jinn_kernel::common::decision_resolution::{
    DecisionHandle, DecisionOutcome, DecisionResolveError, ResolvedDecision, resolve_decision_model,
};
use jinn_kernel::common::state::State;
use jinn_provider::{DecisionRequest, DecisionService, OpenRouterDecisionService, ProviderConfig};
use jinn_provider_config::ProviderId;
use serde::{Deserialize, Serialize};

/// The request body of `POST /decide`.
///
/// `state` and `questions` are required; `model` is optional and defaults
/// to the picked decision model. A question need not state its `type`: the
/// kind is read from the shape of its `criteria`, and a question that
/// cannot be read is refused naming its key.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DecideRequest {
    /// The decision model's id, in `{provider}/{model}` form. `None` uses
    /// the picked decision model.
    #[serde(default)]
    pub model: Option<String>,
    /// The state the questions are about, passed to the model verbatim.
    pub state: DecisionState,
    /// The questions, keyed by the name the answers are keyed by.
    pub questions: QuestionMap,
}

/// The 200 body of `POST /decide`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DecideResponse {
    /// One answer per question key. A refused question is a
    /// `{ type = "refusal" }` answer, never a number.
    pub answers: BTreeMap<String, DecisionAnswer>,
    /// The model that served the request, in `{provider}/{model}` form.
    pub model: String,
}

/// Why a `POST /decide` was refused or failed.
///
/// The route shares the kernel's [`DecisionResolveError`] with the `decide`
/// tool, so both answer a refusal with the same wording.
pub type DecideError = DecisionResolveError;

/// The HTTP status a failure maps to: a refusal is the client's, a failed
/// upstream is a gateway error.
#[must_use]
pub fn status(error: &DecideError) -> u16 {
    match error {
        DecideError::Service => 502,
        DecideError::NoModel
        | DecideError::UnknownModel(_)
        | DecideError::NotOpenRouter(_)
        | DecideError::NoApiKey(_) => 400,
    }
}

/// The help sentence a no-model refusal answers with, exposed so the Luau
/// capability's tests and the skill can quote the one wording.
#[must_use]
pub fn no_model_sentence() -> &'static str {
    jinn_kernel::common::decision_resolution::NO_MODEL_SENTENCE
}

/// The production [`DecisionHandle`]: resolves through `Services` with the
/// kernel's resolver and asks OpenRouter over the slice's HTTP client.
///
/// The wire is given the model's **bare slug** — never the registry's
/// `provider/model` id, whose prefix is jinn's table name and unknown to
/// OpenRouter.
pub struct RemoteDecisionHandle {
    services: jinn_kernel::Services,
    http: reqwest::Client,
    state: State,
    bus: jinn_slices::bus::BusService,
}

impl RemoteDecisionHandle {
    /// Builds the handle over `services`, the slice's HTTP client, and the
    /// live state and bus a finished call is recorded against.
    #[must_use]
    pub fn new(
        services: jinn_kernel::Services,
        http: reqwest::Client,
        state: State,
        bus: jinn_slices::bus::BusService,
    ) -> Arc<Self> {
        Arc::new(Self {
            services,
            http,
            state,
            bus,
        })
    }

    /// Builds the one decision wire for a resolved model: OpenRouter's,
    /// keyed by the provider's configured API key.
    ///
    /// The decisions URL derives from the provider's base URL, which falls
    /// back to OpenRouter's default when the entry names none.
    fn build_service(
        &self,
        resolved: &ResolvedDecision,
    ) -> Result<OpenRouterDecisionService, Report<DecisionResolveError>> {
        let provider = self
            .services
            .provider_registry
            .get(&ProviderId::new(resolved.id.clone()))
            .ok_or(DecisionResolveError::UnknownModel(resolved.id.clone()))?;
        let api_key = provider
            .api_key_env
            .as_deref()
            .and_then(|env| self.services.api_keys.get(env))
            .ok_or(DecisionResolveError::NoApiKey(provider.name.clone()))?;
        let base_url = provider
            .base_url
            .clone()
            .unwrap_or_else(|| ProviderConfig::openrouter().default_base_url.to_owned());
        Ok(OpenRouterDecisionService::with_client(
            self.http.clone(),
            &base_url,
            api_key,
        ))
    }
}

#[async_trait::async_trait]
impl DecisionHandle for RemoteDecisionHandle {
    fn name(&self) -> &'static str {
        "remote-decision-handle"
    }

    async fn decide(
        &self,
        requested: Option<&str>,
        picked: Option<&str>,
        state: &DecisionState,
        questions: &BTreeMap<String, DecisionQuestion>,
    ) -> Result<DecisionOutcome, Report<DecisionResolveError>> {
        let resolved =
            resolve_decision_model(&self.services, requested, picked.map(str::to_owned))?;
        let service = self.build_service(&resolved)?;
        let reply = service
            .decide(&DecisionRequest {
                model: resolved.slug.clone(),
                state: state.clone(),
                questions: questions.clone(),
            })
            .await
            .change_context(DecisionResolveError::Service)?;
        Ok(DecisionOutcome { reply, resolved })
    }

    async fn record(
        &self,
        call: &DecisionCall,
        caller: Option<SessionId>,
        tool_call_id: Option<&ToolCallId>,
    ) -> SessionId {
        // The node inherits its caller's cwd; a top-level one lands in the
        // launch directory, as any fresh session does.
        let cwd = caller
            .clone()
            .and_then(|id| self.state.read().session.get(&id).map(|s| s.cwd().clone()))
            .unwrap_or_else(jinn_session_state::default_cwd);
        crate::decision_session::seed_decision_session(
            &self.state,
            &self.bus,
            &cwd,
            call,
            caller,
            tool_call_id,
        )
        .await
    }
}

/// `POST /decide`'s handler body, separate from the axum wrapper so the
/// route tests drive it without a listener.
///
/// A finished call is recorded as a session node under `caller` — the
/// session the request's `X-Jinn-Session` header names, or top-level when
/// it names none — so the user can open the call and see what was asked,
/// what answered, and what it cost. A refused request answers `Err` and
/// records nothing; a 200 carries one answer per question key.
///
/// # Errors
///
/// Returns a [`DecideError`] report when no model is named or picked, when
/// the model is unknown or off OpenRouter, when its key is missing, or when
/// the decision service fails.
pub async fn handle_decide(
    handle: &dyn DecisionHandle,
    state: &State,
    request: &DecideRequest,
    caller: Option<SessionId>,
) -> Result<DecideResponse, Report<DecideError>> {
    let picked = picked_decision_model(state, caller.as_ref());
    let started = std::time::Instant::now();
    let outcome = handle
        .decide(
            request.model.as_deref(),
            picked.as_deref(),
            &request.state,
            &request.questions,
        )
        .await?;
    let call = DecisionCall {
        state: request.state.clone(),
        questions: request.questions.clone().into(),
        answers: outcome.reply.answers.clone(),
        served_model: outcome.reply.model.clone(),
        resolved_model: Some(outcome.resolved.id),
        usage: outcome.reply.usage,
        source: jinn_core_types::DecisionCallSource::Route,
        elapsed: started.elapsed(),
    };
    handle.record(&call, caller, None).await;
    Ok(DecideResponse {
        answers: outcome.reply.answers,
        model: outcome.reply.model,
    })
}

/// The decision model a request that names none uses: the calling
/// session's own override when it has one, otherwise the seed.
///
/// Read from the live app state — the same `AppStateFile` the
/// `UpdateAppState` command writes, never the file. A request with no
/// caller session, or one whose session is gone, resolves to the seed.
fn picked_decision_model(state: &State, caller: Option<&SessionId>) -> Option<String> {
    let guard = state.read();
    caller
        .and_then(|id| guard.session.get(id))
        .and_then(|session| session.decision_model_override())
        .map(ToOwned::to_owned)
        .or_else(|| guard.frontend.app_state.decision_model.clone())
}
