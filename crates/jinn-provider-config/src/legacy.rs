//! Translation for backend names jinn itself wrote before the generic adapter.
//!
//! Until the adapter collapsed to `openrouter` and `openai-compat`, every
//! provider was a backend of its own name and carried its default address in
//! code. A `providers.toml` written by that jinn — the shipped default, or a
//! user's edits of it — names those backends. This module is the one place
//! that remembers them, so such a file loads as it always did: the backend
//! becomes `openai-compat`, and a block with no `base_url` gets the address
//! the old variant supplied.
//!
//! Anthropic and Google are deliberately absent: they had adapters, not
//! addresses, so there is nothing to translate them to. Their blocks are
//! skipped like any unknown backend and named in the startup notice.

use crate::config::ProvidersConfig;

/// A backend name the old enum accepted, with the address its variant carried.
struct LegacyBackend {
    name: &'static str,
    base_url: &'static str,
}

/// Every backend the old enum accepted that speaks the OpenAI-compatible wire.
const LEGACY_BACKENDS: &[LegacyBackend] = &[
    LegacyBackend {
        name: "openai",
        base_url: "https://api.openai.com/v1/",
    },
    LegacyBackend {
        name: "zai",
        base_url: "https://api.z.ai/api/coding/paas/v4/",
    },
    LegacyBackend {
        name: "deepseek",
        base_url: "https://api.deepseek.com/",
    },
    LegacyBackend {
        name: "groq",
        base_url: "https://api.groq.com/openai/v1/",
    },
    LegacyBackend {
        name: "xai",
        base_url: "https://api.x.ai/v1/",
    },
    LegacyBackend {
        name: "mistral",
        base_url: "https://api.mistral.ai/v1/",
    },
    LegacyBackend {
        name: "cohere",
        base_url: "https://api.cohere.ai/v2/",
    },
    LegacyBackend {
        name: "huggingface",
        base_url: "https://api-inference.huggingface.co/v1/",
    },
    LegacyBackend {
        name: "lmstudio",
        base_url: "http://localhost:1234/v1/",
    },
    LegacyBackend {
        name: "phind",
        base_url: "https://https.api.phind.com/v1/",
    },
    LegacyBackend {
        name: "ollama",
        base_url: "http://localhost:11434/v1/",
    },
    LegacyBackend {
        name: "elevenlabs",
        base_url: "https://api.elevenlabs.io/v1/",
    },
    LegacyBackend {
        name: "azure-openai",
        base_url: "https://api.openai.com/v1/",
    },
];

/// Rewrites every block whose backend is a name the old enum wrote.
///
/// Returns the names of the blocks it rewrote, in file order.
pub(crate) fn translate(config: &mut ProvidersConfig) -> Vec<String> {
    config
        .providers
        .iter_mut()
        .filter_map(|(name, entry)| {
            let legacy = LEGACY_BACKENDS.iter().find(|l| l.name == entry.backend)?;
            entry.backend = String::from("openai-compat");
            if entry.base_url.as_deref().is_none_or(str::is_empty) {
                entry.base_url = Some(legacy.base_url.to_owned());
            }
            Some(name.clone())
        })
        .collect()
}

#[cfg(test)]
mod tests {
    #![expect(
        clippy::expect_used,
        reason = "test code asserts with expect for clear failure messages"
    )]
    use super::translate;
    use crate::config::ProviderEntry;
    use std::collections::BTreeMap;

    fn entry(backend: &str, base_url: Option<&str>) -> ProviderEntry {
        ProviderEntry {
            model_info: Vec::new(),
            backend: backend.to_owned(),
            models: vec!["m".to_owned()],
            base_url: base_url.map(str::to_owned),
            api_key_env: None,
            account: None,
            requires_key: false,
            extra_body: None,
            context_length: None,
        }
    }

    /// The one entry a `config_with` fixture holds.
    fn only_entry(config: &crate::config::ProvidersConfig) -> &ProviderEntry {
        config
            .providers
            .values()
            .next()
            .expect("a config_with fixture holds one entry")
    }

    fn config_with(name: &str, entry: ProviderEntry) -> crate::config::ProvidersConfig {
        crate::config::ProvidersConfig {
            providers: BTreeMap::from([(name.to_owned(), entry)]),
            aliases: Vec::new(),
            default_provider: None,
            endpoint_defaults: Vec::new(),
        }
    }

    #[rstest::rstest]
    #[case::zai("zai", "https://api.z.ai/api/coding/paas/v4/")]
    #[case::ollama("ollama", "http://localhost:11434/v1/")]
    #[case::lmstudio("lmstudio", "http://localhost:1234/v1/")]
    #[case::deepseek("deepseek", "https://api.deepseek.com/")]
    fn legacy_backend_becomes_openai_compat_with_its_old_address(
        #[case] backend: &str,
        #[case] expected_url: &str,
    ) {
        // Given a block on a backend the old enum wrote, with no base_url.
        let mut config = config_with("p", entry(backend, None));

        // When translating.
        translate(&mut config);

        // Then the block is on the generic adapter at its old address.
        let entry = only_entry(&config);
        assert_eq!(entry.backend, "openai-compat");
        assert_eq!(entry.base_url.as_deref(), Some(expected_url));
    }

    #[rstest::rstest]
    #[test]
    fn a_users_own_base_url_is_kept() {
        // Given a legacy block whose base_url the user overrode.
        let mut config = config_with(
            "llamacpp",
            entry("openai", Some("http://127.0.0.1:8089/v1")),
        );

        // When translating.
        translate(&mut config);

        // Then the user's address survives verbatim.
        assert_eq!(
            only_entry(&config).base_url.as_deref(),
            Some("http://127.0.0.1:8089/v1")
        );
    }

    #[rstest::rstest]
    #[test]
    fn a_block_already_on_a_current_backend_is_untouched() {
        // Given a block already written for the generic adapter.
        let mut config = config_with(
            "acme",
            entry("openai-compat", Some("https://acme.example/v1")),
        );

        // When translating.
        let rewritten = translate(&mut config);

        // Then nothing changed and nothing is reported.
        assert_eq!(rewritten, Vec::<String>::new());
        assert_eq!(
            only_entry(&config).base_url.as_deref(),
            Some("https://acme.example/v1")
        );
    }

    #[rstest::rstest]
    #[test]
    fn anthropic_is_not_translated() {
        // Given a block on a backend that had an adapter, not an address.
        let mut config = config_with("anthropic", entry("anthropic", None));

        // When translating.
        let rewritten = translate(&mut config);

        // Then it is left as written, to be skipped by name.
        assert_eq!(rewritten, Vec::<String>::new());
        assert_eq!(only_entry(&config).backend, "anthropic");
    }
}
