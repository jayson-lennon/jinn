#![allow(
    clippy::expect_used,
    clippy::panic,
    clippy::unreachable,
    clippy::indexing_slicing,
    reason = "test code"
)]

use std::collections::BTreeMap;

use crate::api_keys::ApiKeys;
use crate::api_keys_service::ApiKeysService;
use crate::config::ProviderEntry;
use crate::config::ProvidersConfig;
use crate::registry_service::ProviderRegistryService;

/// A keyless Ollama entry on the generic adapter.
fn ollama_entry() -> ProviderEntry {
    ProviderEntry {
        backend: "openai-compat".to_owned(),
        models: vec!["llama3".to_owned()],
        base_url: Some("http://localhost:11434/v1".to_owned()),
        api_key_env: None,
        account: None,
        requires_key: false,
        extra_body: None,
        context_length: None,
        model_info: Vec::new(),
    }
}

/// A key-required openrouter entry.
fn openrouter_entry() -> ProviderEntry {
    ProviderEntry {
        backend: "openrouter".to_owned(),
        models: vec!["gpt-4".to_owned()],
        base_url: None,
        api_key_env: Some("OPENROUTER_API_KEY".to_owned()),
        account: None,
        requires_key: true,
        extra_body: None,
        context_length: None,
        model_info: Vec::new(),
    }
}

#[rstest::rstest]
fn clone_sees_same_providers() {
    // Given a service with one provider.
    let config = ProvidersConfig {
        providers: BTreeMap::from([("ollama".to_owned(), ollama_entry())]),
        aliases: vec![],
        default_provider: None,
        endpoint_defaults: vec![],
    };
    let registry = crate::registry::ProviderRegistry::from_config(config).expect("registry");
    let service = ProviderRegistryService::new(registry);
    let clone = service.clone();

    // When reading from both.
    let original_providers = service.providers();
    let cloned_providers = clone.providers();

    // Then both see the same data.
    assert_eq!(original_providers.len(), 1);
    assert_eq!(cloned_providers.len(), 1);
    assert_eq!(original_providers[0].name, "ollama");
    assert_eq!(cloned_providers[0].name, "ollama");
}

/// Helper: build a service with an ollama (keyless) and openrouter (key-required) provider.
fn service_with_providers() -> ProviderRegistryService {
    let config = ProvidersConfig {
        providers: BTreeMap::from([
            ("ollama".to_owned(), ollama_entry()),
            ("openrouter".to_owned(), openrouter_entry()),
        ]),
        aliases: vec![crate::config::AliasEntry {
            name: "fast".to_owned(),
            target: "ollama/llama3".to_owned(),
        }],
        default_provider: None,
        endpoint_defaults: vec![],
    };
    let registry = crate::registry::ProviderRegistry::from_config(config).expect("registry");
    ProviderRegistryService::new(registry)
}

#[rstest::rstest]
fn providers_returns_first_model() {
    // Given a service with two providers.
    let service = service_with_providers();

    // When calling providers().
    let providers = service.providers();

    // Then the first expanded provider is returned.
    assert_eq!(providers.len(), 2);
    assert_eq!(providers[0].name, "ollama");
    assert_eq!(providers[0].model, "llama3");
}

#[rstest::rstest]
fn providers_returns_second_model() {
    // Given a service with two providers.
    let service = service_with_providers();

    // When calling providers().
    let providers = service.providers();

    // Then the second expanded provider is returned.
    assert_eq!(providers.len(), 2);
    assert_eq!(providers[1].name, "openrouter");
    assert_eq!(providers[1].model, "gpt-4");
}

#[rstest::rstest]
fn aliases_delegates_to_registry() {
    // Given a service with one alias.
    let service = service_with_providers();

    // When calling aliases().
    let aliases = service.aliases();

    // Then the alias is returned.
    assert_eq!(aliases.len(), 1);
    assert_eq!(aliases[0].name, "fast");
    assert_eq!(aliases[0].target, "ollama/llama3");
}

#[rstest::rstest]
fn get_returns_entry_for_known_provider() {
    // Given a service with providers.
    let service = service_with_providers();

    // When looking up a known provider by full expanded ID.
    let entry = service.get(&crate::provider_id::ProviderId::new(
        "ollama/llama3".to_owned(),
    ));

    // Then the resolved provider is returned with the correct name and model.
    assert!(entry.is_some());
    let entry = entry.unwrap();
    assert_eq!(entry.name, "ollama");
    assert_eq!(entry.model, "llama3");
}

#[rstest::rstest]
fn get_returns_none_for_unknown() {
    // Given a service with providers.
    let service = service_with_providers();

    // When looking up an unknown provider.
    let entry = service.get(&crate::provider_id::ProviderId::new(
        "nonexistent/model".to_owned(),
    ));

    // Then None is returned.
    assert!(entry.is_none());
}

#[rstest::rstest]
fn is_available_delegates_to_registry() {
    // Given a service with a keyless provider.
    let service = service_with_providers();
    let api_keys = crate::api_keys::ApiKeys::new();

    // When checking availability of the keyless provider.
    let id = crate::provider_id::ProviderId::new("ollama/llama3".to_owned());

    // Then it is available.
    assert!(service.is_available(&id, &api_keys));
}

#[rstest::rstest]
fn resolve_alias_delegates_to_registry() {
    // Given a service with an alias.
    let service = service_with_providers();

    // When resolving the alias.
    let resolved = service.resolve_alias("fast");

    // Then the target resolved provider is returned.
    assert!(resolved.is_some());
    let resolved = resolved.unwrap();
    assert_eq!(resolved.name, "ollama");
    assert_eq!(resolved.model, "llama3");
}

#[rstest::rstest]
fn default_provider_id_delegates_to_registry() {
    // Given a service with a configured default provider.
    let config = ProvidersConfig {
        providers: BTreeMap::from([("ollama".to_owned(), ollama_entry())]),
        aliases: vec![],
        default_provider: Some("ollama/llama3".to_owned()),
        endpoint_defaults: vec![],
    };
    let registry = crate::registry::ProviderRegistry::from_config(config).expect("registry");
    let service = ProviderRegistryService::new(registry);

    // When asking for the default provider.
    let id = service.default_provider_id();

    // Then the configured default is returned.
    assert!(id.is_some());
    assert_eq!(
        id.as_ref().map(crate::provider_id::ProviderId::as_str),
        Some("ollama/llama3")
    );
}

#[rstest::rstest]
fn create_factory_delegates_to_registry() {
    // Given a service with a sample provider.
    let sample = ProviderEntry {
        backend: "sample".to_owned(),
        models: vec!["sample".to_owned()],
        ..ollama_entry()
    };
    let config = ProvidersConfig {
        providers: BTreeMap::from([("sample".to_owned(), sample)]),
        aliases: vec![],
        default_provider: None,
        endpoint_defaults: vec![],
    };
    let registry = crate::registry::ProviderRegistry::from_config(config).expect("registry");
    let service = ProviderRegistryService::new(registry);
    let api_keys = crate::api_keys::ApiKeys::new();

    // When creating a factory via the service.
    let id = crate::provider_id::ProviderId::new("sample/sample".to_owned());
    let factory = service.create_factory(&id, &api_keys, None, None);

    // Then it succeeds and returns a factory named "Sample".
    assert!(factory.is_ok());
    assert_eq!(factory.unwrap().name(), "Sample");
}

#[rstest::rstest]
fn set_default_provider_updates_via_service() {
    // Given a service with a provider.
    let service = service_with_providers();

    // When setting the default provider.
    service.set_default_provider(Some("ollama/llama3".to_owned()));

    // Then default_provider_id returns the updated value.
    let id = service.default_provider_id();
    assert!(id.is_some());
    assert_eq!(
        id.as_ref().map(crate::provider_id::ProviderId::as_str),
        Some("ollama/llama3")
    );
}

#[rstest::rstest]
fn config_snapshot_returns_current_config() {
    // Given a service with providers.
    let service = service_with_providers();

    // When modifying and taking a snapshot.
    service.set_default_provider(Some("ollama/llama3".to_owned()));
    let config = service.config_snapshot();

    // Then the snapshot reflects the change.
    assert_eq!(config.providers.len(), 2);
    assert_eq!(config.default_provider.as_deref(), Some("ollama/llama3"));
}

#[rstest::rstest]
fn is_available_returns_false_for_key_required_without_key() {
    // If is_available always returned true, the key-required provider would appear available.
    // Given a service whose key-required provider has no key.
    let service = service_with_providers();
    let api_keys = crate::api_keys::ApiKeys::new();
    let id = crate::provider_id::ProviderId::new("openrouter/gpt-4".to_owned());

    // When checking availability.
    // Then the provider is unavailable.
    assert!(!service.is_available(&id, &api_keys));
}

#[rstest::rstest]
fn merge_cache_actually_adds_entries_to_registry() {
    // If merge_cache were a no-op, the new model would not be available.
    // Given a service and a cache holding one new remote model.
    let service = service_with_providers();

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

    // When merging the cache into the service.
    service.merge_cache(&cache);

    // Then the merged model should be in the registry.
    let merged_id = crate::provider_id::ProviderId::new("ollama/mistral".to_owned());
    let entry = service.get(&merged_id);
    assert!(entry.is_some(), "merge_cache should add the remote model");
    assert!(entry.unwrap().is_remote);
}

#[rstest::rstest]
#[tokio::test]
async fn list_endpoint_tags_reads_the_models_own_row_and_asks_the_provider() {
    // Given a registry with one OpenRouter model, a key for it, and a
    // test server standing in for the provider.
    let mut server = mockito::Server::new_async().await;
    let mock = server
        .mock("GET", "/models/gpt-4/endpoints")
        .match_header("authorization", mockito::Matcher::Regex(r"(?i)^bearer sk-test$".to_owned()))
        .with_status(200)
        .with_header("content-type", "application/json")
        .with_body(
            r#"{"data":{"endpoints":[{"provider_name":"A","tag":"gmicloud/fp8"},{"provider_name":"B","tag":"pearl/flex"}]}}"#,
        )
        .create_async()
        .await;
    let mut entry = openrouter_entry();
    entry.base_url = Some(server.url());
    let config = ProvidersConfig {
        providers: BTreeMap::from([("openrouter".to_owned(), entry)]),
        aliases: vec![],
        default_provider: None,
        endpoint_defaults: vec![],
    };
    let service = ProviderRegistryService::new(
        crate::registry::ProviderRegistry::from_config(config).expect("registry"),
    );
    let keys = ApiKeysService::new(ApiKeys::new());
    keys.insert("OPENROUTER_API_KEY".to_owned(), "sk-test".to_owned());

    // When listing the tags for the model as `/run` names it.
    let tags = service
        .list_endpoint_tags(&reqwest::Client::new(), &keys, "openrouter/gpt-4")
        .await
        .expect("the list reads");

    // Then the provider was asked at the model's listing id with the
    // configured key, and the tags are the endpoint names in order.
    mock.assert_async().await;
    assert_eq!(tags, vec!["gmicloud/fp8", "pearl/flex"]);
}

#[rstest::rstest]
#[tokio::test]
async fn list_endpoint_tags_is_empty_for_a_model_on_another_provider() {
    // Given a registry whose one model is on a non-OpenRouter provider.
    let config = ProvidersConfig {
        providers: BTreeMap::from([("ollama".to_owned(), ollama_entry())]),
        aliases: vec![],
        default_provider: None,
        endpoint_defaults: vec![],
    };
    let service = ProviderRegistryService::new(
        crate::registry::ProviderRegistry::from_config(config).expect("registry"),
    );
    let keys = ApiKeysService::new(ApiKeys::new());

    // When listing its tags.
    let tags = service
        .list_endpoint_tags(&reqwest::Client::new(), &keys, "ollama/llama3")
        .await
        .expect("no request is made");

    // Then the list is empty, and nothing was asked over the network.
    assert_eq!(tags, Vec::<String>::new());
}
