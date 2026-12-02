//! `POST /decide` — one decision-model call, answered when the provider does.
//!
//! Where [`crate::run`] builds a session and waits for a turn, a decision
//! call has no session to build: it resolves a model, asks a decision
//! service the request's typed questions, and answers with the answers.
//! Nothing is created, nothing is published, and the route holds no state
//! of its own.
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

use std::collections::BTreeMap;

use error_stack::{Report, ResultExt as _};
use jinn_core_types::decision::{DecisionAnswer, DecisionQuestion, DecisionState};
use jinn_kernel::common::provider_resolution::registry_model_name_resolver;
use jinn_kernel::common::state::State;
use jinn_provider::{DecisionRequest, DecisionService, OpenRouterDecisionService, ProviderConfig};
use jinn_provider_config::ProviderId;
use serde::{Deserialize, Serialize};

use crate::run::RunCtx;

/// The request body of `POST /decide`.
///
/// `state` and `questions` are required; `model` is optional and defaults
/// to the picked decision model.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DecideRequest {
    /// The decision model's id, in `{provider}/{model}` form. `None` uses
    /// the picked decision model.
    #[serde(default)]
    pub model: Option<String>,
    /// The state the questions are about, passed to the model verbatim.
    pub state: DecisionState,
    /// The questions, keyed by the name the answers are keyed by.
    pub questions: BTreeMap<String, DecisionQuestion>,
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
/// Every refusal is a client error: the request named something the
/// instance does not have, or named no model and none is picked. A
/// provider failure is a 502: the instance is up, the upstream is not.
#[derive(Debug, wherror::Error)]
#[error(debug)]
pub enum DecideError {
    /// No model on the request and none picked. The sentence is the chat
    /// path's help sentence, naming the `<leader>sd` picker.
    NoModel,
    /// The model is not an expanded `provider/model` id and not an alias.
    UnknownModel(String),
    /// The model's provider is not OpenRouter, the one decision wire.
    NotOpenRouter(String),
    /// The provider's API key is not resolved for this instance.
    NoApiKey(String),
    /// The decision service failed to answer: transport, provider, or
    /// decode. The original report rides the chain.
    Service,
}

impl DecideError {
    /// The HTTP status this failure maps to. A refusal is the client's;
    /// a failed upstream is a gateway error.
    #[must_use]
    pub const fn status(&self) -> u16 {
        match self {
            Self::NoModel | Self::UnknownModel(_) | Self::NotOpenRouter(_) | Self::NoApiKey(_) => {
                400
            }
            Self::Service => 502,
        }
    }
}

/// The error sentence a failure's JSON body carries.
///
/// A [`DecideError::Service`] failure names the decision service's own
/// attachments, so the client reads the provider's sentence rather than a
/// bare "failed".
#[must_use]
pub fn sentence(report: &Report<DecideError>) -> String {
    match report.current_context() {
        DecideError::NoModel => NO_MODEL_SENTENCE.to_owned(),
        DecideError::UnknownModel(model) => format!(
            "unknown model `{model}`: not an expanded provider/model id and not a configured alias"
        ),
        DecideError::NotOpenRouter(model) => format!(
            "model `{model}` is not on OpenRouter, and decision calls are served by OpenRouter"
        ),
        DecideError::NoApiKey(provider) => format!(
            "no API key is set for provider `{provider}`: set the key its providers.toml entry names"
        ),
        DecideError::Service => {
            let mut sentence = "decision provider failed".to_owned();
            for frame in report.frames() {
                if let error_stack::FrameKind::Attachment(error_stack::AttachmentKind::Printable(
                    printable,
                )) = frame.kind()
                {
                    sentence.push_str(": ");
                    sentence.push_str(&printable.to_string());
                }
            }
            sentence
        }
    }
}

/// The sentence for a decision call with no model anywhere: the chat path's
/// help sentence, adapted to name the decision picker.
const NO_MODEL_SENTENCE: &str = "No decision model is picked. To get started:\n\
    \n\
    1. Open the decision model picker (press <leader>sd)\n\
    2. Select a decision model\n\
    \n\
    Or name a model on the call: jinn.llm.decide{ model = \"openrouter/typesafe/jev-1.14\", ... }";

/// The help sentence a no-model refusal answers with, exposed so the Luau
/// capability's tests and the skill can quote the one wording.
#[must_use]
pub fn no_model_sentence() -> &'static str {
    NO_MODEL_SENTENCE
}

/// `POST /decide`'s handler body, separate from the axum wrapper so the
/// route tests drive it without a listener.
///
/// `run` carries the services the call resolves against (registry, keys,
/// HTTP client); `state` carries the live app state the picked model is
/// read from. A refused request answers `Err`; a 200 carries one answer per
/// question key.
///
/// # Errors
///
/// Returns a [`DecideError`] report when no model is named or picked, when
/// the model is unknown or off OpenRouter, when its key is missing, or when
/// the decision service fails.
pub async fn handle_decide(
    run: &RunCtx,
    state: &State,
    request: &DecideRequest,
) -> Result<DecideResponse, Report<DecideError>> {
    let model = resolve_model(run, state, request)?;
    let service = build_service(run, &model)?;
    let reply = service
        .decide(&DecisionRequest {
            model: model.clone(),
            state: request.state.clone(),
            questions: request.questions.clone(),
        })
        .await
        .change_context(DecideError::Service)?;
    Ok(DecideResponse {
        answers: reply.answers,
        model: reply.model,
    })
}

/// Which model answers: the request's, else the picked one, else none.
fn resolve_model(
    run: &RunCtx,
    state: &State,
    request: &DecideRequest,
) -> Result<String, Report<DecideError>> {
    let named = match &request.model {
        Some(model) => model.clone(),
        None => picked_decision_model(state).ok_or(DecideError::NoModel)?,
    };
    let resolver = registry_model_name_resolver(&run.services.provider_registry);
    let canonical = resolver
        .resolve(&named)
        .ok_or(DecideError::UnknownModel(named.clone()))?;
    Ok(canonical)
}

/// The picked decision model, read from the live app state — the same
/// `AppStateFile` the `UpdateAppState` command writes, never the file.
fn picked_decision_model(state: &State) -> Option<String> {
    state.read().frontend.app_state.decision_model.clone()
}

/// Build the one decision wire for a resolved model: OpenRouter's, keyed by
/// the provider's configured API key.
///
/// The decisions URL derives from the provider's base URL, which falls back
/// to OpenRouter's default when the entry names none.
fn build_service(
    run: &RunCtx,
    model: &str,
) -> Result<OpenRouterDecisionService, Report<DecideError>> {
    let registry = &run.services.provider_registry;
    let provider = registry
        .get(&ProviderId::new(model.to_owned()))
        .ok_or(DecideError::UnknownModel(model.to_owned()))?;
    if provider.backend != "openrouter" {
        return Err(Report::new(DecideError::NotOpenRouter(model.to_owned())));
    }
    let api_key = provider
        .api_key_env
        .as_deref()
        .and_then(|env| run.services.api_keys.get(env))
        .ok_or(DecideError::NoApiKey(provider.name.clone()))?;
    let base_url = provider
        .base_url
        .clone()
        .unwrap_or_else(|| ProviderConfig::openrouter().default_base_url.to_owned());
    Ok(OpenRouterDecisionService::with_client(
        run.http.clone(),
        &base_url,
        api_key,
    ))
}
