//! Backend discriminator for LLM providers.
//!
//! Maps to provider configuration strings. A backend earns a variant by
//! having a wire of its own; every provider that is only an address on the
//! Chat Completions wire is an `openai-compat` block in `providers.toml`.

use wherror::Error;

/// Error type for invalid backend strings.
#[derive(Debug, Error)]
#[error("invalid backend")]
pub struct BackendError;

/// Supported LLM backend providers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Backend {
    /// OpenRouter: the OpenAI-compatible wire plus endpoint routing,
    /// decision models, and attribution headers.
    OpenRouter,
    /// Any OpenAI-compatible API reached at a `base_url` the provider
    /// block names. The adapter has no default address of its own.
    OpenAiCompat,
    /// The OpenAI Responses API on an API key: typed stream events, `input`
    /// items in place of `messages`, and reasoning items replayed between
    /// calls. OpenAI's address is the default and `base_url` serves any
    /// vendor on this wire.
    OpenAiApi,
    /// The OpenAI Responses API on a Sign in with ChatGPT subscription. The
    /// same wire as [`OpenAiApi`], authorized by a short-lived access token
    /// that jinn refreshes, and restricted to the fields the subscription
    /// route accepts.
    OpenAiSub,
}

impl std::str::FromStr for Backend {
    type Err = BackendError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_lowercase().as_str() {
            "openrouter" => Ok(Self::OpenRouter),
            "openai-compat" => Ok(Self::OpenAiCompat),
            "openai-api" => Ok(Self::OpenAiApi),
            "openai-sub" => Ok(Self::OpenAiSub),
            _ => Err(BackendError),
        }
    }
}

impl std::fmt::Display for Backend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::OpenRouter => write!(f, "openrouter"),
            Self::OpenAiCompat => write!(f, "openai-compat"),
            Self::OpenAiApi => write!(f, "openai-api"),
            Self::OpenAiSub => write!(f, "openai-sub"),
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::indexing_slicing, reason = "test code")]
    use super::*;

    #[rstest::rstest]
    #[case("openrouter", Backend::OpenRouter)]
    #[case("openai-compat", Backend::OpenAiCompat)]
    #[case("OpenRouter", Backend::OpenRouter)]
    #[case("OpenAI-Compat", Backend::OpenAiCompat)]
    #[case("openai-api", Backend::OpenAiApi)]
    #[case("openai-sub", Backend::OpenAiSub)]
    fn from_str_parses_known_backends(#[case] input: &str, #[case] expected: Backend) {
        // Given a known backend name.
        // When parsing the backend name.
        let parsed = input.parse::<Backend>();

        // Then it resolves to the expected backend.
        assert_eq!(parsed.unwrap(), expected);
    }

    #[rstest::rstest]
    #[case("anthropic")]
    #[case("google")]
    #[case("zai")]
    #[case("ollama")]
    #[case("lmstudio")]
    #[case("not-a-backend")]
    fn from_str_rejects_every_other_name(#[case] input: &str) {
        // Given a name that is not a known backend.
        // When parsing it.
        let parsed = input.parse::<Backend>();

        // Then parsing fails.
        assert!(parsed.is_err());
    }

    #[rstest::rstest]
    #[case(Backend::OpenRouter)]
    #[case(Backend::OpenAiCompat)]
    #[case(Backend::OpenAiApi)]
    #[case(Backend::OpenAiSub)]
    fn display_roundtrips(#[case] backend: Backend) {
        // Given a backend.
        // When displaying it and parsing the result back.
        let roundtripped = backend.to_string().parse::<Backend>();

        // Then the parsed backend is the original one.
        assert_eq!(roundtripped.unwrap(), backend);
    }
}
