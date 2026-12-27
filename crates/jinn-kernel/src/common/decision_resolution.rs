//! Decision-model resolution — the one path from a name to a wire.
//!
//! A decision call names a model or falls back to the picked one, and the
//! name must become two different strings: the registry's `provider/model`
//! id, which proves the model is configured, and the provider's **bare
//! slug**, which is what OpenRouter is asked for. The two differ by the
//! `providers.toml` table name, and that prefix is jinn's — OpenRouter
//! does not know it. Sending the prefixed id is the one way a picked-model
//! call fails with "model does not exist", so the conversion lives here,
//! once, and no caller performs it alone.
//!
//! [`DecisionHandle`] is what a caller holds: resolve-and-ask in one
//! method, so neither the `/decide` route nor the `decide` tool touches
//! the registry, the API keys, or an HTTP client. The kernel builds the
//! one production handle at boot and sets it on `Services`.

use std::collections::BTreeMap;

use error_stack::Report;
use jinn_core_types::SessionId;
use jinn_core_types::decision::{DecisionCall, DecisionQuestion, DecisionState};
use jinn_provider::DecisionReply;
use jinn_provider_config::ProviderId;
use wherror::Error;

use crate::common::services::Services;

/// The sentence for a decision call with no model anywhere: the chat path's
/// help sentence, adapted to name the decision picker.
///
/// Every no-model path — the route, the Lua capability, the tool — answers
/// with this one wording, so a user is taught the one way to fix it
/// wherever they meet the error.
pub const NO_MODEL_SENTENCE: &str = "No decision model is picked. To get started:\n\
    \n\
    1. Open the decision model picker (press <leader>sd)\n\
    2. Select a decision model\n\
    \n\
    Or name a model on the call: jinn.llm.decide{ model = \"openrouter/typesafe/jev-1.14\", ... }";

/// Why a decision call was refused before it reached a wire.
///
/// Each refusal is the client's: the request named something the instance
/// does not have, or named no model and none is picked.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum DecisionResolveError {
    /// No model on the request and none picked. The sentence is
    /// [`NO_MODEL_SENTENCE`].
    #[error("no decision model is picked")]
    NoModel,
    /// The name is not an expanded `provider/model` id and not an alias.
    #[error("unknown decision model")]
    UnknownModel(String),
    /// The model's provider is not OpenRouter, the one decision wire.
    #[error("model is not on OpenRouter")]
    NotOpenRouter(String),
    /// The provider's API key is not resolved for this instance.
    #[error("no API key is set for the model's provider")]
    NoApiKey(String),
    /// The decision wire failed: transport, provider, or decode. The
    /// original report rides the chain.
    #[error("decision provider failed")]
    Service,
}

impl DecisionResolveError {
    /// The one-sentence wording a refusal answers with.
    #[must_use]
    pub fn sentence(&self) -> String {
        match self {
            Self::NoModel => NO_MODEL_SENTENCE.to_owned(),
            Self::UnknownModel(model) => format!(
                "unknown model `{model}`: not an expanded provider/model id and not a configured alias"
            ),
            Self::NotOpenRouter(model) => format!(
                "model `{model}` is not on OpenRouter, and decision calls are served by OpenRouter"
            ),
            Self::NoApiKey(provider) => format!(
                "no API key is set for provider `{provider}`: set the key its providers.toml entry names"
            ),
            Self::Service => "decision provider failed".to_owned(),
        }
    }
}

/// The error sentence a failure carries, with the wire's own attachments
/// appended so the client reads the provider's sentence rather than a
/// bare "failed".
#[must_use]
pub fn sentence(report: &Report<DecisionResolveError>) -> String {
    let mut out = report.current_context().sentence();
    if matches!(report.current_context(), DecisionResolveError::Service) {
        for frame in report.frames() {
            if let error_stack::FrameKind::Attachment(error_stack::AttachmentKind::Printable(
                printable,
            )) = frame.kind()
            {
                out.push_str(": ");
                out.push_str(&printable.to_string());
            }
        }
    }
    out
}

/// A model the wire can be asked for: the registry id, which proves it is
/// configured, and the bare slug OpenRouter knows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedDecision {
    /// The registry's `provider/model` id.
    pub id: String,
    /// The provider's model slug, without jinn's table prefix.
    pub slug: String,
}

/// Resolve a decision model name to what the wire needs.
///
/// `requested` wins when present; otherwise `picked` — the calling session's
/// own decision model when it has one, else the seed; otherwise the call
/// is refused with [`DecisionResolveError::NoModel`]. The name resolves
/// through the registry (an expanded id, or an alias), and the model must
/// sit on OpenRouter — the one decision wire — with its API key resolved.
///
/// # Errors
///
/// Returns [`DecisionResolveError::NoModel`] when nothing names a model,
/// [`DecisionResolveError::UnknownModel`] when the name is not in the
/// registry, [`DecisionResolveError::NotOpenRouter`] when the model sits
/// elsewhere, and [`DecisionResolveError::NoApiKey`] when the provider's
/// key is unset.
pub fn resolve_decision_model<S: AsRef<str>>(
    services: &Services,
    requested: Option<S>,
    picked: Option<String>,
) -> Result<ResolvedDecision, Report<DecisionResolveError>> {
    let Some(named) = requested.map(|s| s.as_ref().to_owned()).or(picked) else {
        return Err(Report::new(DecisionResolveError::NoModel));
    };
    let (id, provider) = services
        .provider_registry
        .get(&ProviderId::new(named.clone()))
        .map(|p| (p.id.to_string(), p))
        .or_else(|| {
            services
                .provider_registry
                .resolve_alias(&named)
                .map(|p| (p.id.to_string(), p.clone()))
        })
        .ok_or(DecisionResolveError::UnknownModel(named))?;
    if provider.backend != "openrouter" {
        return Err(Report::new(DecisionResolveError::NotOpenRouter(id)));
    }
    if provider
        .api_key_env
        .as_deref()
        .is_none_or(|env| services.api_keys.get(env).is_none())
    {
        return Err(Report::new(DecisionResolveError::NoApiKey(
            provider.name.clone(),
        )));
    }
    Ok(ResolvedDecision {
        id,
        slug: provider.model,
    })
}

/// A decision call that was answered: the reply, and the registry model it
/// resolved to. The resolved id rides along so the caller can record which
/// configured model served the call without ever touching the registry.
#[derive(Debug, Clone)]
pub struct DecisionOutcome {
    /// The provider's reply.
    pub reply: DecisionReply,
    /// The registry's `provider/model` id the call resolved to.
    pub resolved: ResolvedDecision,
}

/// The one thing a caller can do with a decision model: ask it questions.
///
/// The handle owns the registry lookup, the key, and the HTTP client. A
/// caller names a model (or not) and reads answers; it never sees a key.
/// Built once at boot and set on `Services.decision`.
#[async_trait::async_trait]
pub trait DecisionHandle: Send + Sync {
    /// Returns a human-readable name for this handle, for debugging.
    fn name(&self) -> &'static str;

    /// Asks `questions` about `state`, answered by `requested` when it
    /// names a model and otherwise by the picked `decision_model`.
    ///
    /// Every question key comes back: one the provider declines or omits
    /// decodes to a `Refusal` answer, never to a number.
    ///
    /// # Errors
    ///
    /// Returns a [`DecisionResolveError`] report when no model is named or
    /// picked, when the model is unknown or off OpenRouter, when its key is
    /// unset, or when the wire fails.
    async fn decide(
        &self,
        requested: Option<&str>,
        picked: Option<&str>,
        state: &DecisionState,
        questions: &BTreeMap<String, DecisionQuestion>,
    ) -> Result<DecisionOutcome, Report<DecisionResolveError>>;

    /// Records a finished call as a session node under `caller` — top-level
    /// when `None` — and returns the node's id. The node holds the request,
    /// the answers, the model, the latency, the tokens, and the cost, so a
    /// user can open the call and see what happened.
    ///
    /// A `Tool`-sourced call is linked to the `ToolCall` entry the
    /// orchestrator already recorded on the caller, by `tool_call_id`; it
    /// never pushes a second pair.
    async fn record(
        &self,
        call: &DecisionCall,
        caller: Option<SessionId>,
        tool_call_id: Option<&jinn_core_types::ToolCallId>,
    ) -> SessionId;
}

#[cfg(test)]
mod tests {
    #![allow(
        clippy::expect_used,
        clippy::indexing_slicing,
        clippy::panic,
        reason = "test assertions"
    )]
    use std::collections::BTreeMap;

    use jinn_provider_config::{AliasEntry, ProviderEntry, ProvidersConfig};

    use super::{DecisionResolveError, ResolvedDecision, resolve_decision_model, sentence};
    use crate::common::services::Services;

    /// A config with one OpenRouter provider, one model, and an alias to it.
    fn openrouter_config() -> ProvidersConfig {
        let entry = ProviderEntry {
            model_info: Vec::new(),
            backend: "openrouter".to_owned(),
            models: vec!["typesafe/jev-1.14".to_owned()],
            base_url: None,
            api_key_env: Some("TEST_OPENROUTER_KEY".to_owned()),
            account: None,
            requires_key: true,
            extra_body: None,
            context_length: None,
        };
        ProvidersConfig {
            providers: BTreeMap::from([("openrouter".to_owned(), entry)]),
            aliases: vec![AliasEntry {
                name: "jev".to_owned(),
                target: "openrouter/typesafe/jev-1.14".to_owned(),
            }],
            default_provider: None,
            endpoint_defaults: Vec::new(),
        }
    }

    /// Services over the OpenRouter config. `with_key` decides whether the
    /// provider's API key resolves.
    async fn services(with_key: bool) -> Services {
        let registry = jinn_provider_config::ProviderRegistry::from_config(openrouter_config())
            .expect("registry builds");
        let keys = {
            let mut keys = jinn_provider_config::ApiKeys::default();
            if with_key {
                keys.insert("TEST_OPENROUTER_KEY".to_owned(), "k".to_owned());
            }
            keys
        };
        let mut services = Services::new_fake().await;
        services.provider_registry = jinn_provider_config::ProviderRegistryService::new(registry);
        services.api_keys = jinn_provider_config::ApiKeysService::new(keys);
        services
    }

    /// The picked model the tests resolve.
    const PICKED: &str = "openrouter/typesafe/jev-1.14";

    #[rstest::rstest]
    #[tokio::test]
    async fn requested_model_wins_over_the_picked_one() {
        // Given a picked model and a requested one that differ.
        let services = services(true).await;

        // When resolving with both.
        let resolved =
            resolve_decision_model(&services, Some("jev"), Some("openrouter/other".to_owned()))
                .expect("the requested alias resolves");

        // Then the requested model is the one resolved.
        assert_eq!(resolved.id, "openrouter/typesafe/jev-1.14");
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn the_slug_is_the_bare_model_without_the_table_prefix() {
        // Given a picked model.
        let services = services(true).await;

        // When resolving it.
        let resolved: ResolvedDecision =
            resolve_decision_model(&services, None::<&str>, Some(PICKED.to_owned()))
                .expect("resolves");

        // Then the slug OpenRouter is asked for carries no table prefix.
        assert_eq!(resolved.slug, "typesafe/jev-1.14");
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn the_picked_model_is_used_when_none_is_requested() {
        // Given a picked model and no requested one.
        let services = services(true).await;

        // When resolving.
        let resolved = resolve_decision_model(&services, None::<&str>, Some(PICKED.to_owned()))
            .expect("resolves");

        // Then the picked model's id is the one resolved.
        assert_eq!(resolved.id, "openrouter/typesafe/jev-1.14");
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn no_requested_and_no_picked_model_is_refused_as_no_model() {
        // Given a model configured but nothing picked and nothing requested.
        let services = services(true).await;

        // When resolving with neither.
        let result = resolve_decision_model(&services, None::<&str>, None);

        // Then the refusal is NoModel.
        assert!(matches!(
            result,
            Err(ref r) if *r.current_context() == DecisionResolveError::NoModel
        ));
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn an_unknown_name_is_refused_as_unknown_model() {
        // Given services with no such model.
        let services = services(true).await;

        // When resolving a name the registry does not hold.
        let result = resolve_decision_model(&services, Some("openrouter/nope"), None);

        // Then the refusal is UnknownModel.
        assert!(matches!(
            result,
            Err(ref r) if matches!(*r.current_context(), DecisionResolveError::UnknownModel(_))
        ));
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn a_bare_slug_without_its_table_is_refused_as_unknown() {
        // Given services keyed under the openrouter table.
        let services = services(true).await;

        // When resolving the slug alone, as a hand-edited state.toml holds.
        let result = resolve_decision_model(&services, Some("typesafe/jev-1.14"), None);

        // Then the registry does not know it.
        assert!(matches!(
            result,
            Err(ref r) if matches!(*r.current_context(), DecisionResolveError::UnknownModel(_))
        ));
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn a_missing_api_key_is_refused_as_no_api_key() {
        // Given services whose provider's key is unset.
        let services = services(false).await;

        // When resolving the picked model.
        let result = resolve_decision_model(&services, None::<&str>, Some(PICKED.to_owned()));

        // Then the refusal is NoApiKey.
        assert!(matches!(
            result,
            Err(ref r) if matches!(*r.current_context(), DecisionResolveError::NoApiKey(_))
        ));
    }

    #[rstest::rstest]
    #[test]
    fn the_no_model_sentence_names_the_decision_picker() {
        // Given the NoModel refusal.
        let error = DecisionResolveError::NoModel;

        // When reading its sentence.
        let sentence = error.sentence();

        // Then it names the picker's chord.
        assert!(sentence.contains("<leader>sd"));
    }

    #[rstest::rstest]
    #[test]
    fn a_failed_wire_sentence_carries_the_providers_own_words() {
        // Given a Service failure with the provider's sentence attached.
        let report = error_stack::Report::new(DecisionResolveError::Service)
            .attach("decisions HTTP 400 Bad Request");

        // When reading its sentence.
        let sentence = sentence(&report);

        // Then the provider's words ride along.
        assert!(sentence.contains("decisions HTTP 400 Bad Request"));
    }
}
