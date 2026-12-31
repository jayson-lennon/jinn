#![allow(
    clippy::expect_used,
    clippy::panic,
    clippy::unreachable,
    clippy::indexing_slicing,
    reason = "test code"
)]

use std::collections::BTreeMap;
use std::sync::Arc;

use super::registry::*;
use crate::api_keys::ApiKeys;
use crate::config::{AliasEntry, EndpointDefault, ModelInfoEntry, ProviderEntry, ProvidersConfig};
use crate::provider_id::ProviderId;
use marked_path::MarkedPathAccess as _;

/// A one-provider map.
fn one(name: &str, entry: ProviderEntry) -> BTreeMap<String, ProviderEntry> {
    BTreeMap::from([(name.to_owned(), entry)])
}

/// A two-provider map.
fn two(a: (&str, ProviderEntry), b: (&str, ProviderEntry)) -> BTreeMap<String, ProviderEntry> {
    BTreeMap::from([(a.0.to_owned(), a.1), (b.0.to_owned(), b.1)])
}

fn make_config(
    providers: BTreeMap<String, ProviderEntry>,
    aliases: Vec<AliasEntry>,
    default_provider: Option<&str>,
) -> ProvidersConfig {
    ProvidersConfig {
        providers,
        aliases,
        default_provider: default_provider.map(String::from),
        endpoint_defaults: Vec::new(),
    }
}

fn ollama_entry() -> ProviderEntry {
    ProviderEntry {
        model_info: Vec::new(),
        backend: "openai-compat".to_owned(),
        models: vec!["llama3".to_owned()],
        base_url: Some("http://localhost:11434".to_owned()),
        api_key_env: None,
        account: None,
        requires_key: false,
        extra_body: None,
        context_length: None,
    }
}

fn openrouter_entry() -> ProviderEntry {
    ProviderEntry {
        model_info: Vec::new(),
        backend: "openrouter".to_owned(),
        models: vec!["gpt-4".to_owned()],
        base_url: None,
        api_key_env: Some("OPENROUTER_API_KEY".to_owned()),
        account: None,
        requires_key: true,
        extra_body: None,
        context_length: None,
    }
}

#[rstest::rstest]
fn rejects_unknown_alias_target() {
    // Given a config with an alias pointing to a non-existent expanded ID.
    let config = make_config(
        one("ollama", ollama_entry()),
        vec![AliasEntry {
            name: "fast".to_owned(),
            target: "nonexistent/model".to_owned(),
        }],
        None,
    );

    // When building the registry.
    let result = ProviderRegistry::from_config(config);

    // Then it fails with a validation error.
    assert!(result.is_err());
}

#[rstest::rstest]
#[case("anthropic")]
#[case("google")]
#[case("not-a-real-backend")]
fn unknown_backend_skips_its_block_and_loads_the_rest(#[case] backend: &str) {
    // Given a config with one stale block beside two that load.
    let stale = ProviderEntry {
        backend: backend.to_owned(),
        models: vec!["x".to_owned()],
        ..ollama_entry()
    };
    let config = make_config(
        two(("stale", stale), ("ollama", ollama_entry())),
        vec![],
        None,
    );
    let openrouter = openrouter_entry();

    // When building the registry.
    let registry = ProviderRegistry::from_config(ProvidersConfig {
        providers: {
            let mut providers = config.providers;
            providers.insert("openrouter".to_owned(), openrouter);
            providers
        },
        aliases: config.aliases,
        default_provider: config.default_provider,
        endpoint_defaults: config.endpoint_defaults,
    });

    // Then the registry loads and holds only the two live blocks' models.
    let registry = registry.expect("stale block does not fail the registry");
    let ids: Vec<&str> = registry.providers().iter().map(|p| p.id.as_str()).collect();
    assert!(ids.contains(&"ollama/llama3"), "live block loaded: {ids:?}");
    assert!(
        ids.contains(&"openrouter/gpt-4"),
        "live block loaded: {ids:?}"
    );
    assert!(
        !ids.iter().any(|id| id.starts_with("stale/")),
        "stale block skipped: {ids:?}"
    );
}

#[rstest::rstest]
fn alias_to_a_skipped_block_is_a_validation_error() {
    // Given an alias whose target is a block skipped for an unknown backend.
    let stale = ProviderEntry {
        backend: "anthropic".to_owned(),
        models: vec!["x".to_owned()],
        ..ollama_entry()
    };
    let config = make_config(
        one("stale", stale),
        vec![AliasEntry {
            name: "claude".to_owned(),
            target: "stale/x".to_owned(),
        }],
        None,
    );

    // When building the registry.
    let result = ProviderRegistry::from_config(config);

    // Then it fails with a validation error.
    assert!(result.is_err());
}

#[rstest::rstest]
#[case("openai")]
#[case("zai")]
#[case("ollama")]
#[case("lmstudio")]
#[case("deepseek")]
fn a_backend_the_older_jinn_wrote_is_kept_not_skipped(#[case] backend: &str) {
    // Given a block on a backend the old enum wrote, with no base_url, beside
    // a block nobody has heard of.
    let legacy = ProviderEntry {
        backend: backend.to_owned(),
        base_url: None,
        ..ollama_entry()
    };
    let stale = ProviderEntry {
        backend: "not-a-real-backend".to_owned(),
        ..ollama_entry()
    };
    let providers = two(("legacy", legacy), ("stale", stale))
        .into_iter()
        .chain([("openrouter".to_owned(), openrouter_entry())])
        .collect();

    // When building the registry.
    let registry = ProviderRegistry::from_config(make_config(providers, vec![], None))
        .expect("one stale block does not fail the registry");

    // Then the legacy block loads and only the unknown one is skipped.
    let ids: Vec<&str> = registry.providers().iter().map(|p| p.id.as_str()).collect();
    assert!(ids.contains(&"legacy/llama3"), "{backend} kept: {ids:?}");
    let skipped: Vec<&str> = registry.skipped().iter().map(|s| s.name.as_str()).collect();
    assert_eq!(skipped, ["stale"]);
}

#[rstest::rstest]
fn openai_compat_without_base_url_is_a_validation_error() {
    // Given an openai-compat block with no base_url.
    let addressless = ProviderEntry {
        base_url: None,
        ..ollama_entry()
    };
    let config = make_config(one("addressless", addressless), vec![], None);

    // When building the registry.
    let result = ProviderRegistry::from_config(config);

    // Then it fails naming the block and the missing field.
    let rendered = format!("{:?}", result.expect_err("addressless block is rejected"));
    assert!(
        rendered.contains("addressless"),
        "names the block: {rendered}"
    );
    assert!(rendered.contains("base_url"), "names the field: {rendered}");
}

#[rstest::rstest]
fn empty_base_url_is_treated_as_missing_for_openai_compat() {
    // Given an openai-compat block whose base_url is the empty string.
    let addressless = ProviderEntry {
        base_url: Some(String::new()),
        ..ollama_entry()
    };
    let config = make_config(one("addressless", addressless), vec![], None);

    // When building the registry.
    let result = ProviderRegistry::from_config(config);

    // Then it fails naming the block.
    let rendered = format!("{:?}", result.expect_err("empty base_url is rejected"));
    assert!(
        rendered.contains("addressless"),
        "names the block: {rendered}"
    );
}

#[rstest::rstest]
fn rejects_empty_models_list() {
    // Given a config with a provider that has an empty models list.
    let empty = ProviderEntry {
        models: vec![],
        ..ollama_entry()
    };
    let config = make_config(one("empty", empty), vec![], None);

    // When building the registry.
    let result = ProviderRegistry::from_config(config);

    // Then it fails with a validation error.
    assert!(result.is_err());
}

#[rstest::rstest]
fn registry_has_two_entries() {
    // Given a config with one provider that has two models.
    let ollama = ProviderEntry {
        models: vec!["llama3".to_owned(), "mistral".to_owned()],
        ..ollama_entry()
    };
    let config = make_config(one("ollama", ollama), vec![], None);

    // When building the registry.
    let registry = ProviderRegistry::from_config(config).expect("registry");

    // Then two resolved entries exist.
    let providers = registry.providers();
    assert_eq!(providers.len(), 2);
}

#[rstest::rstest]
fn entries_have_correct_ids() {
    // Given a config with one provider that has two models.
    let ollama = ProviderEntry {
        models: vec!["llama3".to_owned(), "mistral".to_owned()],
        ..ollama_entry()
    };
    let config = make_config(one("ollama", ollama), vec![], None);

    // When building the registry.
    let registry = ProviderRegistry::from_config(config).expect("registry");

    // Then each has the correct expanded ID.
    let providers = registry.providers();
    assert_eq!(providers[0].id.as_str(), "ollama/llama3");
    assert_eq!(providers[0].name, "ollama");
    assert_eq!(providers[0].model, "llama3");

    assert_eq!(providers[1].id.as_str(), "ollama/mistral");
    assert_eq!(providers[1].name, "ollama");
    assert_eq!(providers[1].model, "mistral");
}

#[rstest::rstest]
fn entries_are_individually_lookupable() {
    // Given a config with one provider that has two models.
    let ollama = ProviderEntry {
        models: vec!["llama3".to_owned(), "mistral".to_owned()],
        ..ollama_entry()
    };
    let config = make_config(one("ollama", ollama), vec![], None);

    // When building the registry.
    let registry = ProviderRegistry::from_config(config).expect("registry");

    // Then both are individually look-up-able.
    assert!(
        registry
            .get(&ProviderId::new("ollama/llama3".to_owned()))
            .is_some()
    );
    assert!(
        registry
            .get(&ProviderId::new("ollama/mistral".to_owned()))
            .is_some()
    );
}

#[rstest::rstest]
fn is_available_returns_true_for_keyless_provider() {
    // Given a registry with a keyless provider (Ollama).
    let config = make_config(one("ollama", ollama_entry()), vec![], None);
    let registry = ProviderRegistry::from_config(config).expect("registry");
    let api_keys = ApiKeys::new();

    // When checking availability.
    // Then the keyless provider is always available.
    assert!(registry.is_available(&ProviderId::new("ollama/llama3".to_owned()), &api_keys));
}

#[rstest::rstest]
fn is_available_returns_true_when_key_resolved() {
    // Given a registry with a key-required provider and a resolved key.
    let config = make_config(one("openrouter", openrouter_entry()), vec![], None);
    let registry = ProviderRegistry::from_config(config).expect("registry");
    let mut api_keys = ApiKeys::new();
    api_keys.insert("OPENROUTER_API_KEY".to_owned(), "sk-test-value".to_owned());

    // When checking availability.
    // Then the provider is available.
    assert!(registry.is_available(&ProviderId::new("openrouter/gpt-4".to_owned()), &api_keys));
}

#[rstest::rstest]
fn is_available_returns_false_when_key_missing() {
    // Given a registry with a key-required provider and no resolved key.
    let config = make_config(one("openrouter", openrouter_entry()), vec![], None);
    let registry = ProviderRegistry::from_config(config).expect("registry");
    let api_keys = ApiKeys::new();

    // When checking availability.
    // Then the provider is unavailable.
    assert!(!registry.is_available(&ProviderId::new("openrouter/gpt-4".to_owned()), &api_keys));
}

#[rstest::rstest]
fn available_providers_filters_correctly() {
    // Given a registry with one keyless and one key-required provider (no key).
    let config = make_config(
        two(
            ("ollama", ollama_entry()),
            ("openrouter", openrouter_entry()),
        ),
        vec![],
        None,
    );
    let registry = ProviderRegistry::from_config(config).expect("registry");
    let api_keys = ApiKeys::new();

    // When asking for available providers.
    let available = registry.available_providers(&api_keys);

    // Then only the keyless provider is available.
    assert_eq!(available.len(), 1);
    assert_eq!(available[0].name, "ollama");
    assert_eq!(available[0].model, "llama3");
}

#[rstest::rstest]
fn resolve_alias_finds_target() {
    // Given a registry with an alias pointing to a full expanded ID.
    let config = make_config(
        one("ollama", ollama_entry()),
        vec![AliasEntry {
            name: "fast".to_owned(),
            target: "ollama/llama3".to_owned(),
        }],
        None,
    );
    let registry = ProviderRegistry::from_config(config).expect("registry");

    // When resolving the alias.
    let resolved = registry.resolve_alias("fast");

    // Then the target resolved provider is returned.
    assert!(resolved.is_some());
    let resolved = resolved.unwrap();
    assert_eq!(resolved.name, "ollama");
    assert_eq!(resolved.model, "llama3");
}

#[rstest::rstest]
fn resolve_alias_returns_none_for_unknown() {
    // Given a registry with no matching alias.
    let config = make_config(one("ollama", ollama_entry()), vec![], None);
    let registry = ProviderRegistry::from_config(config).expect("registry");

    // When resolving a nonexistent alias.
    // Then nothing is resolved.
    assert!(registry.resolve_alias("missing").is_none());
}

#[rstest::rstest]
fn create_factory_succeeds_for_sample_backend() {
    // Given a registry with a sample provider.
    let sample = ProviderEntry {
        backend: "sample".to_owned(),
        models: vec!["sample".to_owned()],
        ..ollama_entry()
    };
    let config = make_config(one("sample", sample), vec![], None);
    let registry = ProviderRegistry::from_config(config).expect("registry");
    let api_keys = ApiKeys::new();

    // When creating a factory.
    let factory = registry.create_factory(
        &ProviderId::new("sample/sample".to_owned()),
        &api_keys,
        None,
        None,
    );

    // Then it succeeds and returns a factory named "Sample".
    assert!(factory.is_ok());
    assert_eq!(factory.unwrap().name(), "Sample");
}

#[rstest::rstest]
fn create_factory_succeeds_for_keyless_openai_backend() {
    // Given a registry with an LMStudio-like provider (OpenAI backend, no key required).
    let lmstudio = ProviderEntry {
        backend: "openai-compat".to_owned(),
        models: vec!["local-model".to_owned()],
        base_url: Some("http://localhost:1234/v1".to_owned()),
        ..ollama_entry()
    };
    let config = make_config(one("lmstudio", lmstudio), vec![], None);
    let registry = ProviderRegistry::from_config(config).expect("registry");
    let api_keys = ApiKeys::new();

    // When creating a factory with no API keys resolved.
    // Note: create() only builds the provider struct - no network request is made.
    let factory = registry.create_factory(
        &ProviderId::new("lmstudio/local-model".to_owned()),
        &api_keys,
        None,
        None,
    );

    // Then it succeeds (dummy key is substituted for keyless providers).
    assert!(factory.is_ok());
}

#[rstest::rstest]
fn default_provider_id_returns_configured() {
    // Given a config with a default provider.
    let config = make_config(one("ollama", ollama_entry()), vec![], Some("ollama/llama3"));
    let registry = ProviderRegistry::from_config(config).expect("registry");

    // When asking for the default.
    let id = registry.default_provider_id();

    // Then the configured ID is returned.
    assert_eq!(id.as_ref().map(ProviderId::as_str), Some("ollama/llama3"));
}

#[rstest::rstest]
fn default_provider_id_returns_none_when_unset() {
    // Given a config with no default provider.
    let config = make_config(one("ollama", ollama_entry()), vec![], None);
    let registry = ProviderRegistry::from_config(config).expect("registry");

    // When asking for the default.
    // Then there is no default.
    assert!(registry.default_provider_id().is_none());
}

#[rstest::rstest]
fn default_provider_id_returns_none_for_invalid_target() {
    // Given a config with a default that doesn't match any expanded ID.
    let config = make_config(one("ollama", ollama_entry()), vec![], Some("ollama"));
    let registry = ProviderRegistry::from_config(config).expect("registry");

    // When asking for the default.
    // Then None is returned (old-style name no longer valid).
    assert!(registry.default_provider_id().is_none());
}

#[rstest::rstest]
fn set_default_provider_updates_config() {
    // Given a registry with a provider.
    let config = make_config(one("ollama", ollama_entry()), vec![], None);
    let mut registry = ProviderRegistry::from_config(config).expect("registry");

    // When setting the default provider.
    registry.set_default_provider(Some("ollama/llama3".to_owned()));

    // Then default_provider_id returns the updated value.
    let id = registry.default_provider_id();
    assert_eq!(id.as_ref().map(ProviderId::as_str), Some("ollama/llama3"));
}

#[rstest::rstest]
fn set_default_provider_clears_when_none() {
    // Given a registry with a default provider.
    let config = make_config(one("ollama", ollama_entry()), vec![], Some("ollama/llama3"));
    let mut registry = ProviderRegistry::from_config(config).expect("registry");
    assert!(registry.default_provider_id().is_some());

    // When clearing the default provider.
    registry.set_default_provider(None);

    // Then default_provider_id returns None.
    assert!(registry.default_provider_id().is_none());
}

#[rstest::rstest]
fn config_accessor_returns_config() {
    // Given a registry with providers.
    let config = make_config(
        two(
            ("ollama", ollama_entry()),
            ("openrouter", openrouter_entry()),
        ),
        vec![],
        Some("ollama/llama3"),
    );
    let registry = ProviderRegistry::from_config(config).expect("registry");

    // When accessing the config.
    let config = registry.config();

    // Then it has the expected provider blocks and default.
    assert_eq!(config.providers.len(), 2);
    assert_eq!(config.default_provider.as_deref(), Some("ollama/llama3"));
}

#[rstest::rstest]
fn create_factory_for_model_succeeds_for_known_provider() {
    // Given a registry with ollama.
    let config = make_config(one("ollama", ollama_entry()), vec![], None);
    let mut registry = ProviderRegistry::from_config(config).expect("registry");
    let api_keys = ApiKeys::new();

    // And a cache with a remote model.
    let mut cache_entries = std::collections::HashMap::new();
    cache_entries.insert(
        "ollama".to_owned(),
        vec![crate::ModelInfo {
            id: "mistral".to_owned(),
            context_length: None,
            input_modalities: crate::InputModalities::text(),
            output_modalities: crate::OutputModalities::text(),
        }],
    );
    let cache = crate::ModelCache {
        entries: cache_entries,
        last_updated_at: None,
    };
    registry.merge_cache(&cache);

    // When creating a factory for the remote model.
    let factory = registry.create_factory(
        &ProviderId::new("ollama/mistral".to_owned()),
        &api_keys,
        None,
        None,
    );

    // Then it succeeds.
    assert!(factory.is_ok());
    assert_eq!(factory.unwrap().name(), "ollama");
}

#[rstest::rstest]
fn create_factory_fails_for_unknown_provider_after_merge() {
    // Given a registry with ollama.
    let config = make_config(one("ollama", ollama_entry()), vec![], None);
    let registry = ProviderRegistry::from_config(config).expect("registry");
    let api_keys = ApiKeys::new();

    // When creating a factory for an unknown provider (no cache merged).
    let factory = registry.create_factory(
        &ProviderId::new("unknown/model".to_owned()),
        &api_keys,
        None,
        None,
    );

    // Then it fails.
    assert!(factory.is_err());
}

#[rstest::rstest]
fn create_factory_succeeds_for_merged_remote_model() {
    // Given a registry with an LMStudio-like provider that has "local-model" as a
    // static placeholder, and a cache with a runtime-discovered model.
    let lmstudio = ProviderEntry {
        backend: "openai-compat".to_owned(),
        models: vec!["local-model".to_owned()],
        base_url: Some("http://localhost:1234/v1".to_owned()),
        ..ollama_entry()
    };
    let config = make_config(one("lmstudio", lmstudio), vec![], None);
    let mut registry = ProviderRegistry::from_config(config).expect("registry");
    let api_keys = ApiKeys::new();

    let mut cache_entries = std::collections::HashMap::new();
    cache_entries.insert(
        "lmstudio".to_owned(),
        vec![crate::ModelInfo {
            id: "my-real-model".to_owned(),
            context_length: None,
            input_modalities: crate::InputModalities::text(),
            output_modalities: crate::OutputModalities::text(),
        }],
    );
    let cache = crate::ModelCache {
        entries: cache_entries,
        last_updated_at: None,
    };
    registry.merge_cache(&cache);

    // When creating a factory for the merged remote model.
    let factory = registry.create_factory(
        &ProviderId::new("lmstudio/my-real-model".to_owned()),
        &api_keys,
        None,
        None,
    );

    // Then it succeeds (merged into registry).
    assert!(factory.is_ok());
    assert_eq!(factory.unwrap().name(), "lmstudio");
}

#[rstest::rstest]
fn create_factory_for_static_model_still_works() {
    // Given a registry with a keyless provider.
    let config = make_config(one("ollama", ollama_entry()), vec![], None);
    let registry = ProviderRegistry::from_config(config).expect("registry");
    let api_keys = ApiKeys::new();

    // When creating a factory for the statically configured model.
    let factory = registry.create_factory(
        &ProviderId::new("ollama/llama3".to_owned()),
        &api_keys,
        None,
        None,
    );

    // Then it succeeds (unchanged behavior).
    assert!(factory.is_ok());
    assert_eq!(factory.unwrap().name(), "ollama");
}

#[rstest::rstest]
fn create_factory_succeeds_for_merged_model_with_slashes() {
    // Given a registry with an OpenRouter-like provider whose models contain slashes,
    // and a cache with a remote model.
    let openrouter = ProviderEntry {
        models: vec!["openai/gpt-4".to_owned()],
        ..openrouter_entry()
    };
    let config = make_config(one("openrouter", openrouter), vec![], None);
    let mut registry = ProviderRegistry::from_config(config).expect("registry");
    let mut api_keys = ApiKeys::new();
    api_keys.insert("OPENROUTER_API_KEY".to_owned(), "sk-test".to_owned());

    let mut cache_entries = std::collections::HashMap::new();
    cache_entries.insert(
        "openrouter".to_owned(),
        vec![crate::ModelInfo {
            id: "anthropic/claude-sonnet-4".to_owned(),
            context_length: None,
            input_modalities: crate::InputModalities::text(),
            output_modalities: crate::OutputModalities::text(),
        }],
    );
    let cache = crate::ModelCache {
        entries: cache_entries,
        last_updated_at: None,
    };
    registry.merge_cache(&cache);

    // When creating a factory for the merged remote model with a slash in the name.
    let factory = registry.create_factory(
        &ProviderId::new("openrouter/anthropic/claude-sonnet-4".to_owned()),
        &api_keys,
        None,
        None,
    );

    // Then it succeeds.
    assert!(factory.is_ok());
    assert_eq!(factory.unwrap().name(), "openrouter");
}

#[rstest::rstest]
fn registry_propagates_extra_body_to_resolved_provider() {
    // Given a config with extra_body.
    let zai = ProviderEntry {
        // Use the ollama base to avoid a key requirement.
        models: vec!["glm-5.1".to_owned()],
        extra_body: Some(serde_json::json!({"enable_thinking": true, "tool_stream": true})),
        ..ollama_entry()
    };
    let config = make_config(one("zai", zai), vec![], None);

    // When building the registry.
    let registry = ProviderRegistry::from_config(config).expect("registry");

    // Then the resolved provider carries the extra_body.
    let resolved = registry
        .get(&ProviderId::new("zai/glm-5.1".to_owned()))
        .expect("resolved");
    let extra = resolved.extra_body.as_ref().expect("extra_body");
    assert_eq!(extra["enable_thinking"], true);
    assert_eq!(extra["tool_stream"], true);
}

#[rstest::rstest]
fn registry_propagates_none_extra_body_when_absent() {
    // Given a config without extra_body.
    let config = make_config(one("ollama", ollama_entry()), vec![], None);

    // When building the registry.
    let registry = ProviderRegistry::from_config(config).expect("registry");

    // Then the resolved provider has None for extra_body.
    let resolved = registry
        .get(&ProviderId::new("ollama/llama3".to_owned()))
        .expect("resolved");
    assert!(resolved.extra_body.is_none());
}

#[rstest::rstest]
fn merge_cache_adds_remote_entries() {
    // Given a registry with ollama (static: llama3).
    let config = make_config(one("ollama", ollama_entry()), vec![], None);
    let mut registry = ProviderRegistry::from_config(config).expect("registry");

    let mut cache_entries = std::collections::HashMap::new();
    cache_entries.insert(
        "ollama".to_owned(),
        vec![crate::ModelInfo {
            id: "mistral".to_owned(),
            context_length: None,
            input_modalities: crate::InputModalities::text(),
            output_modalities: crate::OutputModalities::text(),
        }],
    );
    let cache = crate::ModelCache {
        entries: cache_entries,
        last_updated_at: None,
    };

    // When merging the cache.
    registry.merge_cache(&cache);

    // Then the remote model is in the registry.
    assert_eq!(registry.providers().len(), 2);
    let remote = registry
        .get(&ProviderId::new("ollama/mistral".to_owned()))
        .expect("remote entry");
    assert!(remote.is_remote);
    assert_eq!(remote.model, "mistral");
}

#[rstest::rstest]
fn merge_cache_static_wins_on_collision() {
    // Given a registry with ollama (static: llama3).
    let config = make_config(one("ollama", ollama_entry()), vec![], None);
    let mut registry = ProviderRegistry::from_config(config).expect("registry");

    let mut cache_entries = std::collections::HashMap::new();
    cache_entries.insert(
        "ollama".to_owned(),
        vec![crate::ModelInfo {
            id: "llama3".to_owned(),
            context_length: None,
            input_modalities: crate::InputModalities::text(),
            output_modalities: crate::OutputModalities::text(),
        }],
    );
    let cache = crate::ModelCache {
        entries: cache_entries,
        last_updated_at: None,
    };

    // When merging a cache that has the same model as a static entry.
    registry.merge_cache(&cache);

    // Then the static entry wins (is_remote is still false).
    assert_eq!(registry.providers().len(), 1);
    let entry = registry
        .get(&ProviderId::new("ollama/llama3".to_owned()))
        .expect("entry");
    assert!(!entry.is_remote);
}

#[rstest::rstest]
fn merge_cache_sets_is_remote_true() {
    // Given a registry with ollama.
    let config = make_config(one("ollama", ollama_entry()), vec![], None);
    let mut registry = ProviderRegistry::from_config(config).expect("registry");

    let mut cache_entries = std::collections::HashMap::new();
    cache_entries.insert(
        "ollama".to_owned(),
        vec![crate::ModelInfo {
            id: "deepseek-v3".to_owned(),
            context_length: None,
            input_modalities: crate::InputModalities::text(),
            output_modalities: crate::OutputModalities::text(),
        }],
    );
    let cache = crate::ModelCache {
        entries: cache_entries,
        last_updated_at: None,
    };

    // When merging.
    registry.merge_cache(&cache);

    // Then static entries have is_remote=false, cached have is_remote=true.
    let static_entry = registry
        .get(&ProviderId::new("ollama/llama3".to_owned()))
        .expect("static");
    assert!(!static_entry.is_remote);

    let remote_entry = registry
        .get(&ProviderId::new("ollama/deepseek-v3".to_owned()))
        .expect("remote");
    assert!(remote_entry.is_remote);
}

#[rstest::rstest]
fn merge_cache_ignores_unknown_provider() {
    // Given a registry with ollama.
    let config = make_config(one("ollama", ollama_entry()), vec![], None);
    let mut registry = ProviderRegistry::from_config(config).expect("registry");

    let mut cache_entries = std::collections::HashMap::new();
    cache_entries.insert(
        "unknown-provider".to_owned(),
        vec![crate::ModelInfo {
            id: "model".to_owned(),
            context_length: None,
            input_modalities: crate::InputModalities::text(),
            output_modalities: crate::OutputModalities::text(),
        }],
    );
    let cache = crate::ModelCache {
        entries: cache_entries,
        last_updated_at: None,
    };

    // When merging a cache with an unknown provider.
    registry.merge_cache(&cache);

    // Then no new entries are added.
    assert_eq!(registry.providers().len(), 1);
}

#[rstest::rstest]
fn merge_cache_ignores_a_skipped_block() {
    // Given a config whose "anthropic" block is skipped for an unknown backend,
    // beside a live block.
    let stale = ProviderEntry {
        backend: "anthropic".to_owned(),
        models: vec!["claude".to_owned()],
        ..ollama_entry()
    };
    let config = make_config(
        two(("anthropic", stale), ("ollama", ollama_entry())),
        vec![],
        None,
    );
    let mut registry = ProviderRegistry::from_config(config).expect("registry");

    let mut cache_entries = std::collections::HashMap::new();
    cache_entries.insert(
        "anthropic".to_owned(),
        vec![crate::ModelInfo {
            id: "claude-2".to_owned(),
            context_length: None,
            input_modalities: crate::InputModalities::text(),
            output_modalities: crate::OutputModalities::text(),
        }],
    );
    let cache = crate::ModelCache {
        entries: cache_entries,
        last_updated_at: None,
    };

    // When merging a cache that still lists the skipped block.
    registry.merge_cache(&cache);

    // Then no model from the skipped block enters the registry.
    assert!(
        !registry.providers().iter().any(|p| p.name == "anthropic"),
        "a skipped block must not come back through the cache"
    );
}

#[rstest::rstest]
fn unavailable_providers_returns_correct_entries() {
    // Given a registry with one keyless and one key-required provider (no key).
    let config = make_config(
        two(
            ("ollama", ollama_entry()),
            ("openrouter", openrouter_entry()),
        ),
        vec![],
        None,
    );
    let registry = ProviderRegistry::from_config(config).expect("registry");
    let api_keys = ApiKeys::new();

    // When asking for unavailable providers.
    let unavailable = registry.unavailable_providers(&api_keys);

    // Then only the key-required provider is in the unavailable list.
    assert_eq!(unavailable.len(), 1);
    assert_eq!(unavailable[0].name, "openrouter");
    assert_eq!(unavailable[0].model, "gpt-4");
}

#[rstest::rstest]
fn unavailable_providers_returns_empty_when_all_available() {
    // Given a registry with only keyless providers.
    let config = make_config(one("ollama", ollama_entry()), vec![], None);
    let registry = ProviderRegistry::from_config(config).expect("registry");
    let api_keys = ApiKeys::new();

    // When asking for unavailable providers.
    let unavailable = registry.unavailable_providers(&api_keys);

    // Then the list is empty (all are available).
    assert!(unavailable.is_empty());
}

fn model_info(
    id: &str,
    context_length: Option<u32>,
    modalities: Option<Vec<&str>>,
) -> crate::config::ModelInfoEntry {
    crate::config::ModelInfoEntry {
        id: id.to_owned(),
        context_length,
        input_modalities: modalities.map(|m| m.into_iter().map(String::from).collect::<Vec<_>>()),
        extra_body: None,
    }
}

#[rstest::rstest]
fn accepts_model_info_matching_configured_models() {
    // Given a provider whose model_info ids all appear in its models list.
    let entry = ProviderEntry {
        model_info: vec![model_info(
            "llama3",
            Some(8192),
            Some(vec!["text", "image"]),
        )],
        ..ollama_entry()
    };
    let config = make_config(one("ollama", entry), vec![], None);

    // When building the registry.

    // Then validation passes.
    assert!(ProviderRegistry::from_config(config).is_ok());
}

#[rstest::rstest]
fn accepts_model_info_id_not_in_models_list() {
    // Given a provider whose model_info references an unconfigured model.
    let entry = ProviderEntry {
        model_info: vec![model_info("llama4", None, None)],
        ..ollama_entry()
    };
    let config = make_config(one("ollama", entry), vec![], None);

    // When building the registry.
    let result = ProviderRegistry::from_config(config);

    // Then validation passes.
    assert!(result.is_ok());
}

#[rstest::rstest]
fn model_info_id_not_in_models_list_creates_no_registry_entry() {
    // Given a registry built with a model_info entry for an unconfigured model.
    let entry = ProviderEntry {
        model_info: vec![model_info("llama4", None, None)],
        ..ollama_entry()
    };
    let config = make_config(one("ollama", entry), vec![], None);
    let registry = ProviderRegistry::from_config(config).expect("registry builds");

    // When looking up the unconfigured model's expanded id.
    let orphan = registry.get(&ProviderId::new("ollama/llama4".to_owned()));

    // Then it resolves to nothing, because only `models` lists a model.
    assert!(orphan.is_none());
}

#[rstest::rstest]
fn listed_model_resolves_alongside_an_unconfigured_model_info_entry() {
    // Given a registry built with a model_info entry for an unconfigured model.
    let entry = ProviderEntry {
        model_info: vec![model_info("llama4", None, None)],
        ..ollama_entry()
    };
    let config = make_config(one("ollama", entry), vec![], None);
    let registry = ProviderRegistry::from_config(config).expect("registry builds");

    // When looking up a model that is in the models list.
    let listed = registry.get(&ProviderId::new("ollama/llama3".to_owned()));

    // Then it resolves.
    assert!(listed.is_some());
}

#[rstest::rstest]
fn rejects_duplicate_model_info_ids() {
    // Given a provider with two model_info entries for the same id.
    let entry = ProviderEntry {
        model_info: vec![
            model_info("llama3", Some(4096), None),
            model_info("llama3", Some(8192), None),
        ],
        ..ollama_entry()
    };
    let config = make_config(one("ollama", entry), vec![], None);

    // When building the registry.
    let result = ProviderRegistry::from_config(config);

    // Then validation fails.
    assert!(result.is_err());
}

#[rstest::rstest]
fn static_expansion_per_model_context_length_beats_block_level() {
    // Given a provider with both block-level and per-model context lengths.
    let entry = ProviderEntry {
        model_info: vec![model_info("llama3", Some(8192), None)],
        context_length: Some(4096),
        ..ollama_entry()
    };
    let config = make_config(one("ollama", entry), vec![], None);

    // When building the registry.
    let registry = ProviderRegistry::from_config(config).expect("registry");

    // Then the per-model value wins for that model.
    let resolved = registry
        .get(&ProviderId::new("ollama/llama3".to_owned()))
        .expect("entry");
    assert_eq!(resolved.context_length, Some(8192));
}

#[rstest::rstest]
fn static_expansion_block_level_context_length_applies_without_override() {
    // Given a provider with block-level context length but no per-model entry.
    let entry = ProviderEntry {
        context_length: Some(4096),
        ..ollama_entry()
    };
    let config = make_config(one("ollama", entry), vec![], None);

    // When building the registry.
    let registry = ProviderRegistry::from_config(config).expect("registry");

    // Then the block-level value applies.
    let resolved = registry
        .get(&ProviderId::new("ollama/llama3".to_owned()))
        .expect("entry");
    assert_eq!(resolved.context_length, Some(4096));
}

#[rstest::rstest]
fn merge_cache_block_level_beats_api_value() {
    // Given a registry with a block-level context length.
    let entry = ProviderEntry {
        context_length: Some(4096),
        ..ollama_entry()
    };
    let config = make_config(one("ollama", entry), vec![], None);
    let mut registry = ProviderRegistry::from_config(config).expect("registry");

    let mut cache_entries = std::collections::HashMap::new();
    cache_entries.insert(
        "ollama".to_owned(),
        vec![crate::ModelInfo {
            id: "mistral".to_owned(),
            context_length: Some(32768),
            input_modalities: crate::InputModalities::text(),
            output_modalities: crate::OutputModalities::text(),
        }],
    );
    let cache = crate::ModelCache {
        entries: cache_entries,
        last_updated_at: None,
    };

    // When merging a cache whose API value differs.
    registry.merge_cache(&cache);

    // Then the block-level config value wins over the API value.
    let remote = registry
        .get(&ProviderId::new("ollama/mistral".to_owned()))
        .expect("remote entry");
    assert_eq!(remote.context_length, Some(4096));
}

#[rstest::rstest]
fn merge_cache_per_model_beats_api_and_block() {
    // Given a registry with per-model and block-level context lengths.
    let entry = ProviderEntry {
        model_info: vec![model_info("mistral", Some(16384), None)],
        context_length: Some(4096),
        models: vec!["llama3".to_owned(), "mistral".to_owned()],
        ..ollama_entry()
    };
    let config = make_config(one("ollama", entry), vec![], None);
    let mut registry = ProviderRegistry::from_config(config).expect("registry");

    let mut cache_entries = std::collections::HashMap::new();
    cache_entries.insert(
        "ollama".to_owned(),
        vec![crate::ModelInfo {
            id: "mistral".to_owned(),
            context_length: Some(32768),
            input_modalities: crate::InputModalities::text(),
            output_modalities: crate::OutputModalities::text(),
        }],
    );
    let cache = crate::ModelCache {
        entries: cache_entries,
        last_updated_at: None,
    };

    // When merging a cache whose API value differs from both config layers.
    registry.merge_cache(&cache);

    // Then the per-model config value wins.
    let remote = registry
        .get(&ProviderId::new("ollama/mistral".to_owned()))
        .expect("remote entry");
    assert_eq!(remote.context_length, Some(16384));
}

#[rstest::rstest]
fn merge_cache_per_model_extra_body_beats_block_level() {
    // Given a registry with per-model and block-level extra_body.
    let entry = ProviderEntry {
        model_info: vec![crate::config::ModelInfoEntry {
            id: "mistral".to_owned(),
            context_length: None,
            input_modalities: None,
            extra_body: Some(serde_json::json!({"per_model": true})),
        }],
        extra_body: Some(serde_json::json!({"block": true})),
        models: vec!["llama3".to_owned(), "mistral".to_owned()],
        ..ollama_entry()
    };
    let config = make_config(one("ollama", entry), vec![], None);
    let mut registry = ProviderRegistry::from_config(config).expect("registry");

    let mut cache_entries = std::collections::HashMap::new();
    cache_entries.insert(
        "ollama".to_owned(),
        vec![crate::ModelInfo {
            id: "mistral".to_owned(),
            context_length: None,
            input_modalities: crate::InputModalities::text(),
            output_modalities: crate::OutputModalities::text(),
        }],
    );
    let cache = crate::ModelCache {
        entries: cache_entries,
        last_updated_at: None,
    };

    // When merging the cache.
    registry.merge_cache(&cache);

    // Then the per-model extra_body wins for the overridden model.
    let remote = registry
        .get(&ProviderId::new("ollama/mistral".to_owned()))
        .expect("remote entry");
    assert_eq!(
        remote.extra_body.as_ref().expect("extra")["per_model"],
        true
    );
    // And the block-level extra_body still applies to the static model.
    let static_entry = registry
        .get(&ProviderId::new("ollama/llama3".to_owned()))
        .expect("static entry");
    assert_eq!(
        static_entry.extra_body.as_ref().expect("extra")["block"],
        true
    );
}

/// A registry whose config pins one model's endpoint.
fn registry_with_endpoint_pins(rows: Vec<EndpointDefault>) -> ProviderRegistry {
    let mut config = make_config(one("openrouter", openrouter_entry()), vec![], None);
    config.endpoint_defaults = rows;
    ProviderRegistry::from_config(config).expect("registry")
}

#[rstest::rstest]
fn set_endpoint_default_adds_a_row_for_an_unpinned_model() {
    // Given a registry with no endpoint pins.
    let mut registry = registry_with_endpoint_pins(vec![]);

    // When pinning a model.
    registry.set_endpoint_default("openrouter/anthropic/claude", "anthropic");

    // Then the held config carries the row.
    let row = crate::endpoint_default::endpoint_default_for(
        registry.config(),
        "openrouter/anthropic/claude",
    )
    .expect("row written");
    assert_eq!(row.tag, "anthropic");
}

#[rstest::rstest]
fn set_endpoint_default_replaces_the_row_for_the_same_model() {
    // Given a registry already pinning a model.
    let mut registry = registry_with_endpoint_pins(vec![EndpointDefault {
        model: "openrouter/anthropic/claude".to_owned(),
        tag: "anthropic".to_owned(),
    }]);

    // When pinning the same model to a different upstream.
    registry.set_endpoint_default("openrouter/anthropic/claude", "azure");

    // Then the row is replaced, not duplicated.
    let rows = &registry.config().endpoint_defaults;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].tag, "azure");
}

#[rstest::rstest]
fn set_endpoint_default_leaves_other_models_rows_untouched() {
    // Given a registry pinning two different models.
    let mut registry = registry_with_endpoint_pins(vec![
        EndpointDefault {
            model: "openrouter/anthropic/claude".to_owned(),
            tag: "anthropic".to_owned(),
        },
        EndpointDefault {
            model: "openrouter/openai/gpt-oss-120b".to_owned(),
            tag: "openai".to_owned(),
        },
    ]);

    // When re-pinning the first model.
    registry.set_endpoint_default("openrouter/anthropic/claude", "azure");

    // Then the second model's row is untouched.
    let other = crate::endpoint_default::endpoint_default_for(
        registry.config(),
        "openrouter/openai/gpt-oss-120b",
    )
    .expect("other row intact");
    assert_eq!(other.tag, "openai");
}

#[rstest::rstest]
fn clear_endpoint_default_removes_the_row_for_that_model() {
    // Given a registry pinning a model.
    let mut registry = registry_with_endpoint_pins(vec![EndpointDefault {
        model: "openrouter/anthropic/claude".to_owned(),
        tag: "anthropic".to_owned(),
    }]);

    // When clearing it (choosing auto-route).
    registry.clear_endpoint_default("openrouter/anthropic/claude");

    // Then the config has no row for that model.
    assert!(
        crate::endpoint_default::endpoint_default_for(
            registry.config(),
            "openrouter/anthropic/claude"
        )
        .is_none()
    );
}

#[rstest::rstest]
fn clear_endpoint_default_on_an_unpinned_model_is_a_no_op() {
    // Given a registry with no endpoint pins.
    let mut registry = registry_with_endpoint_pins(vec![]);

    // When clearing a model that has no pin.
    registry.clear_endpoint_default("openrouter/anthropic/claude");

    // Then nothing is added or removed.
    assert_eq!(
        registry.config().endpoint_defaults,
        [] as [EndpointDefault; 0]
    );
}

/// The `providers.toml` a user has before the generic adapter existed: every
/// block on a backend of its own name, exactly as jinn shipped it.
const PROVIDERS_V1: &str = include_str!("../tests/fixtures/providers_v1.toml");

/// The old default file with every marked example uncommented — the shape a
/// real user's `providers.toml` has after they follow the comments.
fn providers_v1_config() -> ProvidersConfig {
    let expanded = jinn_common::template_check::expand_marked_examples(PROVIDERS_V1);
    toml::from_str(&expanded).expect("the old default file parses")
}

#[rstest::rstest]
#[test]
fn a_file_from_an_older_jinn_keeps_its_openai_compatible_providers() {
    // Given the old default file: zai, ollama, lmstudio, openai, deepseek,
    // groq, xai, mistral, cohere, huggingface, phind, elevenlabs each on a
    // backend of their own name, with no base_url.
    // When building the registry.
    let registry =
        ProviderRegistry::from_config(providers_v1_config()).expect("the old default file loads");

    // Then every OpenAI-compatible block still has its models.
    let ids: Vec<&str> = registry.providers().iter().map(|p| p.id.as_str()).collect();
    for expected in [
        "zai/glm-4.5-air",
        "ollama/llama3",
        "lmstudio/local-model",
        "openai/gpt-4o",
        "deepseek/deepseek-chat",
        "groq/llama-3.3-70b-versatile",
        "xai/grok-3",
        "mistral/mistral-large-latest",
        "cohere/command-r-plus",
        "huggingface/meta-llama/Llama-3.3-70B-Instruct",
        "phind/Phind-70B",
        "elevenlabs/eleven-labs-model",
    ] {
        assert!(ids.contains(&expected), "{expected} missing: {ids:?}");
    }
}

#[rstest::rstest]
#[test]
fn a_file_from_an_older_jinn_restores_zais_address() {
    // Given the old default file, whose zai block names no base_url.
    // When building the registry.
    let registry =
        ProviderRegistry::from_config(providers_v1_config()).expect("the old default file loads");

    // Then zai is on the generic adapter at the address its variant carried.
    let zai = registry
        .get(&ProviderId::new("zai/glm-4.5-air".to_owned()))
        .expect("zai/glm-4.5-air is in the registry");
    assert_eq!(zai.backend, "openai-compat");
    assert_eq!(
        zai.base_url.as_deref(),
        Some("https://api.z.ai/api/coding/paas/v4/")
    );
}

#[rstest::rstest]
#[test]
fn a_file_from_an_older_jinn_names_the_blocks_it_skipped() {
    // Given the old default file, with anthropic and google blocks that have
    // no adapter to become.
    // When building the registry.
    let registry =
        ProviderRegistry::from_config(providers_v1_config()).expect("the old default file loads");

    // Then exactly those two are reported skipped, by name and backend.
    let skipped: Vec<(&str, &str)> = registry
        .skipped()
        .iter()
        .map(|s| (s.name.as_str(), s.backend.as_str()))
        .collect();
    assert_eq!(skipped, [("anthropic", "anthropic"), ("google", "google")]);
}

/// A sign-in block: the subscription backend, its account named, no key.
fn sub_entry() -> ProviderEntry {
    ProviderEntry {
        model_info: Vec::new(),
        backend: "openai-sub".to_owned(),
        models: Vec::new(),
        base_url: None,
        api_key_env: None,
        account: Some("me".to_owned()),
        requires_key: true,
        extra_body: None,
        context_length: None,
    }
}

#[rstest::rstest]
fn a_sign_in_block_without_an_account_is_rejected_naming_the_key() {
    // Given an openai-sub block that names no account.
    let entry = ProviderEntry {
        account: None,
        ..sub_entry()
    };

    // When building the registry.
    let result = ProviderRegistry::from_config(make_config(one("chatgpt", entry), vec![], None));

    // Then it fails naming the block and the key.
    let rendered = format!("{:?}", result.expect_err("account-less block is rejected"));
    assert!(rendered.contains("chatgpt"), "names the block: {rendered}");
    assert!(rendered.contains("account"), "names the key: {rendered}");
}

#[rstest::rstest]
#[case("")]
#[case("   ")]
fn a_sign_in_block_with_a_blank_account_is_rejected(#[case] label: &str) {
    // Given an openai-sub block whose account is blank.
    let entry = ProviderEntry {
        account: Some(label.to_owned()),
        ..sub_entry()
    };

    // When building the registry.
    let result = ProviderRegistry::from_config(make_config(one("chatgpt", entry), vec![], None));

    // Then it is rejected as if none were named.
    assert!(result.is_err());
}

#[rstest::rstest]
fn a_sign_in_block_with_an_api_key_env_is_rejected() {
    // Given an openai-sub block that also names an API key.
    let entry = ProviderEntry {
        api_key_env: Some("OPENAI_API_KEY".to_owned()),
        ..sub_entry()
    };

    // When building the registry.
    let result = ProviderRegistry::from_config(make_config(one("chatgpt", entry), vec![], None));

    // Then it fails naming the key to remove.
    let rendered = format!("{:?}", result.expect_err("keyed sign-in block is rejected"));
    assert!(
        rendered.contains("api_key_env"),
        "names the field: {rendered}"
    );
}

#[rstest::rstest]
#[case("openai-api")]
#[case("openrouter")]
#[case("openai-compat")]
fn an_account_on_a_non_sign_in_backend_is_rejected(#[case] backend: &str) {
    // Given a block on an API-key backend that sets account.
    let entry = ProviderEntry {
        backend: backend.to_owned(),
        api_key_env: Some("SOME_KEY".to_owned()),
        base_url: Some("http://localhost:1/v1".to_owned()),
        models: vec!["m".to_owned()],
        ..sub_entry()
    };

    // When building the registry.
    let result = ProviderRegistry::from_config(make_config(one("p", entry), vec![], None));

    // Then it fails naming account.
    let rendered = format!(
        "{:?}",
        result.expect_err("account on a key backend is rejected")
    );
    assert!(rendered.contains("account"), "names the key: {rendered}");
}

#[rstest::rstest]
#[case("temperature")]
#[case("top_p")]
#[case("max_output_tokens")]
#[case("metadata")]
#[case("user")]
#[case("truncation")]
#[case("previous_response_id")]
#[case("conversation")]
#[case("background")]
#[case("prompt")]
#[case("moderation")]
#[case("parallel_tool_calls")]
#[case("safety_identifier")]
#[case("prompt_cache_retention")]
#[case("max_tool_calls")]
#[case("service_tier")]
fn a_sign_in_block_with_a_forbidden_body_key_is_rejected_naming_it(#[case] key: &str) {
    // Given an openai-sub block whose extra_body names a key the route rejects.
    let entry = ProviderEntry {
        extra_body: Some(serde_json::json!({ key: 1 })),
        ..sub_entry()
    };

    // When building the registry.
    let result = ProviderRegistry::from_config(make_config(one("chatgpt", entry), vec![], None));

    // Then it fails naming the block and the key.
    let rendered = format!("{:?}", result.expect_err("forbidden key is rejected"));
    assert!(rendered.contains("chatgpt"), "names the block: {rendered}");
    assert!(rendered.contains(key), "names the key: {rendered}");
}

#[rstest::rstest]
fn a_sign_in_block_with_a_forbidden_key_on_one_model_is_rejected_naming_the_model_table() {
    // Given an openai-sub block whose extra_body is clean but one model_info
    // row carries the forbidden key.
    let entry = ProviderEntry {
        models: vec!["gpt-5".to_owned()],
        model_info: vec![ModelInfoEntry {
            id: "gpt-5".to_owned(),
            context_length: None,
            input_modalities: None,
            extra_body: Some(serde_json::json!({ "temperature": 0.5 })),
        }],
        ..sub_entry()
    };

    // When building the registry.
    let result = ProviderRegistry::from_config(make_config(one("chatgpt", entry), vec![], None));

    // Then it fails naming the key and where it sits.
    let rendered = format!(
        "{:?}",
        result.expect_err("per-model forbidden key is rejected")
    );
    assert!(
        rendered.contains("temperature"),
        "names the key: {rendered}"
    );
    assert!(
        rendered.contains("model_info"),
        "names the table: {rendered}"
    );
}

#[rstest::rstest]
fn a_sign_in_block_with_an_allowed_body_key_loads() {
    // Given an openai-sub block whose extra_body names only allowed keys.
    let entry = ProviderEntry {
        models: vec!["gpt-5".to_owned()],
        extra_body: Some(serde_json::json!({ "reasoning": { "effort": "high" } })),
        ..sub_entry()
    };

    // When building the registry.
    let result = ProviderRegistry::from_config(make_config(one("chatgpt", entry), vec![], None));

    // Then it loads.
    assert!(result.is_ok());
}

#[rstest::rstest]
fn a_sign_in_block_is_unavailable_until_its_account_is_signed_in() {
    // Given a registry with an openai-sub block naming 'me', and nobody signed in.
    let dir = jinn_testutil::tempdir();
    let store = Arc::new(
        jinn_auth::CredentialStore::open_at(&dir.path.as_path().join("auth.json"))
            .expect("an absolute path"),
    );
    let keys = ApiKeys::new().with_sign_in_store(store.clone());
    let entry = ProviderEntry {
        models: vec!["gpt-5".to_owned()],
        ..sub_entry()
    };
    let registry = ProviderRegistry::from_config(make_config(one("chatgpt", entry), vec![], None))
        .expect("loads");

    // When checking availability.
    let id = registry.providers().first().expect("one model").id.clone();
    let before = registry.is_available(&id, &keys);

    // Then it is unavailable: nobody is signed in.
    assert!(!before);
}

#[rstest::rstest]
fn a_sign_in_block_is_available_once_its_account_is_signed_in() {
    // Given a registry with an openai-sub block naming 'me', and 'me' signed in.
    let dir = jinn_testutil::tempdir();
    let store = Arc::new(
        jinn_auth::CredentialStore::open_at(&dir.path.as_path().join("auth.json"))
            .expect("an absolute path"),
    );
    let keys = ApiKeys::new().with_sign_in_store(store.clone());
    let entry = ProviderEntry {
        models: vec!["gpt-5".to_owned()],
        ..sub_entry()
    };
    let registry = ProviderRegistry::from_config(make_config(one("chatgpt", entry), vec![], None))
        .expect("loads");
    store
        .save(
            "openai",
            &jinn_auth::Account {
                label: "me".to_owned(),
                client_id: "c".to_owned(),
                subject: "s".to_owned(),
                email: Some("me@example.com".to_owned()),
                id_token: jinn_auth::secret::Secret::new("i".to_owned()),
                access_token: jinn_auth::secret::Secret::new("a".to_owned()),
                refresh_token: jinn_auth::secret::Secret::new("r".to_owned()),
                expires_at: jiff::Timestamp::now().as_second() + 3600,
                saved_at: 1,
                scopes: vec!["openid".to_owned()],
            },
        )
        .expect("save");

    // When checking availability.
    let id = registry.providers().first().expect("one model").id.clone();
    let available = registry.is_available(&id, &keys);

    // Then it is available.
    assert!(available);
}
