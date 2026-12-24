//! Generic LLM service factory - works for any [`Backend`].
//!
//! [`GenericLlmServiceFactory`] stores a provider configuration and a resolved
//! API key, and builds the backend's own factory from them: the
//! OpenAI-compatible one for OpenRouter and `openai-compat`, the Responses one
//! for the two OpenAI backends. The credential is provided at construction
//! time: an API key resolved from env vars, or the sign-in store a
//! subscription-backed service reads its token from at request time.

use error_stack::Report;

use jinn_provider::openai_responses::ResponsesFactory;
use jinn_provider::{
    Backend, LlmService, LlmServiceError, LlmServiceFactory, OpenAiCompatibleFactory,
    ProviderConfig, ReasoningEffort,
};

/// Generic factory that builds an LLM service from a provider config.
///
/// Stores the backend, model, optional base URL, a resolved API key,
/// and optional extra body parameters. The key is provided at construction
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
    /// Resolved API key. `None` means no key was provided.
    /// Will cause build failure for backends that require a key.
    api_key: Option<String>,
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
        api_key: Option<String>,
        extra_body: Option<serde_json::Value>,
        reasoning: Option<ReasoningEffort>,
    ) -> Self {
        Self {
            name,
            backend,
            model,
            base_url,
            api_key,
            extra_body,
            reasoning,
        }
    }
}

impl LlmServiceFactory for GenericLlmServiceFactory {
    fn create(&self) -> Result<Box<dyn LlmService>, Report<LlmServiceError>> {
        let api_key = self.api_key.clone().unwrap_or_default();
        let config = ProviderConfig::from(&self.backend);

        match self.backend {
            Backend::OpenAiApi | Backend::OpenAiSub => ResponsesFactory::new(
                config,
                self.model.clone(),
                self.base_url.clone(),
                api_key,
                self.extra_body.clone(),
                self.reasoning,
                self.name.clone(),
            )
            .create(),
            Backend::OpenRouter | Backend::OpenAiCompat => OpenAiCompatibleFactory::new(
                config,
                self.model.clone(),
                self.base_url.clone(),
                api_key,
                self.extra_body.clone(),
                self.reasoning,
                self.name.clone(),
            )
            .create(),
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
    #[case(Backend::OpenAiSub)]
    fn create_returns_error_when_no_key_for_keyed_backend(#[case] backend: Backend) {
        // Given a factory with no API key targeting a key-required backend.
        let factory = GenericLlmServiceFactory::new(
            "keyed".to_owned(),
            backend,
            "m".to_owned(),
            Some("http://localhost:1/v1".to_owned()),
            None,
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
            Some("k".to_owned()),
            None,
            None,
        );

        // When creating the service.
        // Then it succeeds: no request is made until the stream opens.
        assert!(factory.create().is_ok());
    }
}
