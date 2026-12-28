//! Per-backend configuration shared by the OpenAI-wire adapters.
//!
//! Each [`Backend`] variant maps to a [`ProviderConfig`]: OpenRouter with
//! its default address and attribution headers, the generic OpenAI-compatible
//! adapter with no address of its own, and the Responses adapter with
//! OpenAI's address as its default. A provider block on `openai-compat`
//! names its `base_url`; that is what makes a provider.

use crate::Backend;

/// Static configuration for an OpenAI-compatible backend.
///
/// Constructed via [`ProviderConfig::from`] or the per-backend constructors.
#[derive(Debug, Clone)]
pub struct ProviderConfig {
    /// The backend this configuration describes.
    pub backend: Backend,
    /// Human-readable provider name (for error messages and logging).
    pub name: &'static str,
    /// Default base URL for API requests (trailing slash). Empty for the
    /// generic adapter, whose provider block must supply `base_url`.
    pub default_base_url: &'static str,
    /// Chat completions endpoint path relative to base URL.
    pub chat_endpoint: &'static str,
    /// Models endpoint path relative to base URL.
    pub models_endpoint: &'static str,
    /// Custom HTTP headers to send with every request.
    pub custom_headers: Vec<(String, String)>,
}

impl From<&Backend> for ProviderConfig {
    fn from(backend: &Backend) -> Self {
        match backend {
            Backend::OpenRouter => Self::openrouter(),
            Backend::OpenAiCompat => Self::openai_compat(),
            Backend::OpenAiApi => Self::openai_api(),
            Backend::OpenAiSub => Self::openai_sub(),
        }
    }
}

impl ProviderConfig {
    /// Static configuration for the OpenRouter backend, including app
    /// attribution headers that identify jinn on openrouter.ai.
    #[must_use]
    pub fn openrouter() -> Self {
        Self {
            backend: Backend::OpenRouter,
            name: "OpenRouter",
            default_base_url: "https://openrouter.ai/api/v1/",
            chat_endpoint: "chat/completions",
            models_endpoint: "models",
            custom_headers: vec![
                (
                    "X-OpenRouter-Experimental-Metadata".to_owned(),
                    "enabled".to_owned(),
                ),
                (
                    "HTTP-Referer".to_owned(),
                    "https://jaysonlennon.dev".to_owned(),
                ),
                ("X-OpenRouter-Title".to_owned(), "jinn".to_owned()),
                ("X-OpenRouter-Categories".to_owned(), "cli-agent".to_owned()),
            ],
        }
    }

    /// The generic OpenAI-compatible adapter: the wire every such API
    /// speaks, and no address. The provider block's `base_url` is required.
    #[must_use]
    pub fn openai_compat() -> Self {
        Self {
            backend: Backend::OpenAiCompat,
            name: "OpenAI-compatible",
            default_base_url: "",
            chat_endpoint: "chat/completions",
            models_endpoint: "models",
            custom_headers: vec![],
        }
    }

    /// The Responses adapter: OpenAI's address by default, and the one
    /// endpoint it posts to. `base_url` on the provider block serves any
    /// vendor that speaks the same wire.
    /// OpenAI's Responses API on an API key.
    #[must_use]
    pub fn openai_api() -> Self {
        Self {
            backend: Backend::OpenAiApi,
            name: "OpenAI",
            default_base_url: "https://api.openai.com/v1/",
            chat_endpoint: "responses",
            models_endpoint: "models",
            custom_headers: vec![],
        }
    }

    /// OpenAI's Responses API on a Sign in with ChatGPT subscription. The
    /// address is fixed: the subscription route exists only at OpenAI.
    #[must_use]
    pub fn openai_sub() -> Self {
        Self {
            backend: Backend::OpenAiSub,
            name: "OpenAI (ChatGPT plan)",
            default_base_url: "https://api.openai.com/v1/",
            chat_endpoint: "responses",
            models_endpoint: "models",
            custom_headers: vec![],
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::indexing_slicing, reason = "test code")]
    use super::*;

    #[rstest::rstest]
    fn openrouter_config_includes_experimental_metadata_header() {
        // Given the OpenRouter provider config.
        let config = ProviderConfig::openrouter();

        // When scanning its custom headers for the experimental metadata header.
        let has_metadata_header = config
            .custom_headers
            .iter()
            .any(|(k, v)| k == "X-OpenRouter-Experimental-Metadata" && v == "enabled");

        // Then the header is present and enabled.
        assert!(
            has_metadata_header,
            "OpenRouter config should include experimental metadata header"
        );
    }

    #[rstest::rstest]
    #[case("HTTP-Referer", "https://jaysonlennon.dev")]
    #[case("X-OpenRouter-Title", "jinn")]
    #[case("X-OpenRouter-Categories", "cli-agent")]
    fn openrouter_config_includes_attribution_header(#[case] header: &str, #[case] value: &str) {
        // Given the OpenRouter provider config.
        let config = ProviderConfig::openrouter();

        // When looking up the attribution header.
        let found = config
            .custom_headers
            .iter()
            .find(|(k, _)| k == header)
            .map(|(_, v)| v.as_str());

        // Then it is present with the exact attributed value.
        assert_eq!(found, Some(value), "missing or wrong value for {header}");
    }

    #[rstest::rstest]
    fn openai_compat_config_carries_no_attribution_headers() {
        // Given the generic OpenAI-compatible provider config.
        let config = ProviderConfig::openai_compat();

        // When scanning its custom headers for attribution headers.
        let has_attribution = config.custom_headers.iter().any(|(k, _)| {
            k == "HTTP-Referer" || k == "X-OpenRouter-Title" || k == "X-OpenRouter-Categories"
        });

        // Then none are present.
        assert!(
            !has_attribution,
            "{} config should not carry OpenRouter attribution headers",
            config.name
        );
    }

    #[rstest::rstest]
    fn openai_compat_config_has_no_default_address() {
        // Given the generic OpenAI-compatible provider config.
        let config = ProviderConfig::openai_compat();

        // When reading its default base URL.
        // Then it is empty: the provider block must supply `base_url`.
        assert_eq!(config.default_base_url, "");
    }

    #[rstest::rstest]
    #[case(Backend::OpenRouter, "OpenRouter", "https://openrouter.ai/api/v1/")]
    #[case(Backend::OpenAiCompat, "OpenAI-compatible", "")]
    #[case(Backend::OpenAiApi, "OpenAI", "https://api.openai.com/v1/")]
    #[case(
        Backend::OpenAiSub,
        "OpenAI (ChatGPT plan)",
        "https://api.openai.com/v1/"
    )]
    fn backend_maps_to_correct_config(
        #[case] backend: Backend,
        #[case] expected_name: &str,
        #[case] expected_url: &str,
    ) {
        // Given a backend.
        // When mapping it to a provider config.
        let config = ProviderConfig::from(&backend);

        // Then the config carries the backend, the expected name, and base URL.
        assert_eq!(config.backend, backend);
        assert_eq!(config.name, expected_name);
        assert_eq!(config.default_base_url, expected_url);
    }
}
