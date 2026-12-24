//! Generic LLM service factory - works for any [`Backend`].
//!
//! [`GenericLlmServiceFactory`] stores a provider configuration and its
//! credential, and builds the backend's own factory from them: the
//! OpenAI-compatible one for OpenRouter and `openai-compat`, the Responses one
//! for the two OpenAI backends. The credential is a [`Credential`]: an API
//! key resolved from env vars, or the sign-in a subscription-backed service
//! asks for a token at request time.

use std::sync::Arc;

use error_stack::Report;

use jinn_provider::openai_responses::ResponsesFactory;
use jinn_provider::{
    Backend, LlmService, LlmServiceError, LlmServiceFactory, OpenAiCompatibleFactory,
    ProviderConfig, ReasoningEffort,
};

/// What a factory authenticates with: an API key resolved at startup, or
/// the sign-in a service asks for a token at send time.
#[derive(Debug, Clone)]
pub enum Credential {
    /// An API key, absent when the environment does not carry it.
    ApiKey(Option<String>),
    /// A signed-in account's token source.
    SignIn(Arc<jinn_auth::TokenSource>),
}

impl Credential {
    /// The bearer a Responses service sends.
    #[must_use]
    pub fn bearer(&self) -> jinn_provider::Bearer {
        match self {
            Self::ApiKey(key) => {
                jinn_provider::Bearer::Static(key.clone().unwrap_or_default())
            }
            Self::SignIn(source) => jinn_provider::Bearer::Resolved(Arc::new(SignInBearer(source.clone()))),
        }
    }
}

/// A [`jinn_auth::TokenSource`] as the [`jinn_provider::BearerToken`] the
/// services read: the one place a sign-in's send-time failure becomes an
/// [`LlmServiceError`].
#[derive(Debug, Clone)]
pub struct SignInBearer(pub Arc<jinn_auth::TokenSource>);

#[async_trait::async_trait]
impl jinn_provider::BearerToken for SignInBearer {
    async fn token(&self) -> Result<String, Report<LlmServiceError>> {
        self.0
            .token()
            .await
            .map(|secret| secret.expose().to_owned())
            .map_err(|report| {
                let error = match report.current_context() {
                    jinn_auth::TokenSourceError::NotSignedIn => LlmServiceError::SignInRequired,
                    jinn_auth::TokenSourceError::Lapsed => LlmServiceError::SignInLapsed,
                    jinn_auth::TokenSourceError::Transient | jinn_auth::TokenSourceError::Store => {
                        LlmServiceError::ApiKey
                    }
                };
                Report::new(error).attach(format!("{report:?}"))
            })
    }
}

/// Generic factory that builds an LLM service from a provider config.
///
/// Stores the backend, model, optional base URL, the credential, and
/// optional extra body parameters. The credential is provided at construction
/// time - environment access belongs at application startup, not in the factory.
#[derive(Debug)]
pub struct GenericLlmServiceFactory {
    /// Display name for this factory.
    name: String,
    /// Which LLM backend to use.
    backend: Backend,
    /// Model identifier.
    model: String,
    /// Base URL; required for the generic OpenAI-compatible backend, an
    /// override for OpenRouter.
    base_url: Option<String>,
    /// The credential the built service authenticates with.
    credential: Credential,
    /// Extra JSON body parameters for vendor-specific options.
    extra_body: Option<serde_json::Value>,
    /// Resolved reasoning effort (session-override merged).
    reasoning: Option<ReasoningEffort>,
}

impl GenericLlmServiceFactory {
    /// Create a new generic factory from resolved config values.
    #[must_use]
    pub fn new(
        name: String,
        backend: Backend,
        model: String,
        base_url: Option<String>,
        credential: Credential,
        extra_body: Option<serde_json::Value>,
        reasoning: Option<ReasoningEffort>,
    ) -> Self {
        Self {
            name,
            backend,
            model,
            base_url,
            credential,
            extra_body,
            reasoning,
        }
    }
}

impl LlmServiceFactory for GenericLlmServiceFactory {
    fn create(&self) -> Result<Box<dyn LlmService>, Report<LlmServiceError>> {
        let config = ProviderConfig::from(&self.backend);

        match self.backend {
            Backend::OpenAiApi | Backend::OpenAiSub => ResponsesFactory::new(
                config,
                self.model.clone(),
                self.base_url.clone(),
                self.credential.bearer(),
                self.extra_body.clone(),
                self.reasoning,
                self.name.clone(),
            )
            .create(),
            Backend::OpenRouter | Backend::OpenAiCompat => {
                // The compatible wire is reached by API key only; a sign-in
                // is refused here, where the factory is built.
                let Credential::ApiKey(key) = &self.credential else {
                    return Err(Report::new(LlmServiceError::Config).attach(format!(
                        "{}: backend {} takes an API key, not a sign-in",
                        self.name, self.backend
                    )));
                };
                OpenAiCompatibleFactory::new(
                    config,
                    self.model.clone(),
                    self.base_url.clone(),
                    key.clone().unwrap_or_default(),
                    self.extra_body.clone(),
                    self.reasoning,
                    self.name.clone(),
                )
                .create()
            }
        }
    }

    fn name(&self) -> &str {
        &self.name
    }
}

#[cfg(test)]
mod tests {
    #![allow(
        clippy::expect_used,
        clippy::panic,
        clippy::unreachable,
        clippy::indexing_slicing,
        reason = "test code"
    )]
    use super::*;

    #[rstest::rstest]
    #[case(Backend::OpenRouter)]
    #[case(Backend::OpenAiCompat)]
    #[case(Backend::OpenAiApi)]
    fn create_returns_error_when_no_key_for_keyed_backend(#[case] backend: Backend) {
        // Given a factory with no API key targeting a key-required backend.
        let factory = GenericLlmServiceFactory::new(
            "keyed".to_owned(),
            backend,
            "m".to_owned(),
            Some("http://localhost:1/v1".to_owned()),
            Credential::ApiKey(None),
            None,
            None,
        );

        // When creating the service.
        let result = factory.create();

        // Then it returns an error (a key-required backend fails without a key).
        assert!(result.is_err());
    }

    #[rstest::rstest]
    #[case(Backend::OpenRouter)]
    #[case(Backend::OpenAiCompat)]
    #[case(Backend::OpenAiApi)]
    fn create_builds_a_service_for_either_backend_with_a_key(#[case] backend: Backend) {
        // Given a factory with an API key and an address for either backend.
        let factory = GenericLlmServiceFactory::new(
            "keyed".to_owned(),
            backend,
            "m".to_owned(),
            Some("http://localhost:1/v1".to_owned()),
            Credential::ApiKey(Some("k".to_owned())),
            None,
            None,
        );

        // When creating the service.
        // Then it succeeds: no request is made until the stream opens.
        assert!(factory.create().is_ok());
    }
}
