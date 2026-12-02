//! Service wrapper for the provider registry.
//!
//! Wraps [`ProviderRegistry`] in a shared, cheap-to-clone container.
//! All clones of [`ProviderRegistryService`] share the same underlying
//! registry via `Arc<RwLock<...>>`. Callers that need multiple operations
//! should use [`read`](Self::read) to acquire a guard and work with
//! `&ProviderRegistry` directly.

use std::sync::Arc;

use error_stack::Report;
use parking_lot::RwLock;
use parking_lot::RwLockReadGuard;

use jinn_provider::{LlmServiceError, LlmServiceFactory, ReasoningEffort};

use super::api_keys::ApiKeys;
use super::api_keys_service::ApiKeysService;
use super::config::{AliasEntry, ProvidersConfig};
use super::endpoint_default;
use super::provider_id::ProviderId;
use super::registry::ProviderRegistry;
use super::resolved_provider::ResolvedProvider;

/// Shared service wrapper for the provider registry.
///
/// Wraps `ProviderRegistry` in an `Arc<RwLock<...>>` so that all clones
/// share the same data. Cloning is cheap - only an Arc refcount bump.
///
/// Follows the project's service wrapper pattern.
#[derive(Debug, Clone)]
pub struct ProviderRegistryService {
    /// The wrapped registry, protected by an [`RwLock`] for shared access.
    inner: Arc<RwLock<ProviderRegistry>>,
}

impl ProviderRegistryService {
    /// Creates a new service wrapper around the given registry.
    #[must_use]
    pub fn new(registry: ProviderRegistry) -> Self {
        Self {
            inner: Arc::new(RwLock::new(registry)),
        }
    }

    /// Returns a read guard to the underlying registry.
    ///
    /// Use this when you need to make multiple calls without
    /// repeated locking (e.g., `filtered_entries`).
    pub fn read(&self) -> RwLockReadGuard<'_, ProviderRegistry> {
        self.inner.read()
    }

    /// Returns all expanded (per-model) providers.
    ///
    /// Acquires a read guard and clones the resolved provider list.
    /// Acceptable for small datasets (typically 2–10 entries).
    #[must_use]
    pub fn providers(&self) -> Vec<ResolvedProvider> {
        self.read().providers().to_vec()
    }

    /// Returns all configured aliases.
    ///
    /// Acquires a read guard and clones the alias list.
    #[must_use]
    pub fn aliases(&self) -> Vec<AliasEntry> {
        self.read().aliases().to_vec()
    }

    /// Looks up a resolved provider by ID.
    ///
    /// Acquires a read guard and clones the entry if found.
    #[must_use]
    pub fn get(&self, id: &ProviderId) -> Option<ResolvedProvider> {
        self.read().get(id).cloned()
    }

    /// Checks whether a provider is available given the resolved API keys.
    #[must_use]
    pub fn is_available(&self, id: &ProviderId, api_keys: &ApiKeys) -> bool {
        self.read().is_available(id, api_keys)
    }

    /// Resolves an alias name to its target resolved provider.
    ///
    /// Acquires a read guard and clones the target entry if found.
    #[must_use]
    pub fn resolve_alias<S>(&self, alias_name: S) -> Option<ResolvedProvider>
    where
        S: AsRef<str>,
    {
        self.read().resolve_alias(alias_name.as_ref()).cloned()
    }

    /// Returns the configured default provider ID, if set and valid.
    #[must_use]
    pub fn default_provider_id(&self) -> Option<ProviderId> {
        self.read().default_provider_id()
    }

    /// Creates an `LlmServiceFactory` for the given provider.
    ///
    /// Acquires a read guard and delegates to the underlying registry.
    ///
    /// # Errors
    ///
    /// Returns an error if the provider is not found or the factory
    /// cannot be built.
    pub fn create_factory(
        &self,
        id: &ProviderId,
        api_keys: &ApiKeys,
        reasoning: Option<ReasoningEffort>,
        endpoint_tag: Option<&str>,
    ) -> Result<Box<dyn LlmServiceFactory>, Report<LlmServiceError>> {
        self.read()
            .create_factory(id, api_keys, reasoning, endpoint_tag)
    }

    /// Merges runtime-discovered models from the model cache into the registry.
    ///
    /// Acquires a write guard. For each cached model not already present,
    /// creates a `ResolvedProvider` with `is_remote: true`.
    pub fn merge_cache(&self, cache: &super::ModelCache) {
        self.inner.write().merge_cache(cache);
    }

    /// Replaces the entire registry contents.
    ///
    /// Used during startup when the init actor builds the registry
    /// from `providers.toml` and needs to swap it into the service.
    pub fn replace(&self, registry: ProviderRegistry) {
        let mut guard = self.inner.write();
        // Carry the test-injected factory override across the swap so it
        // survives the init actor's rebuild-from-config at startup.
        let preserved = guard.factory_override();
        *guard = registry;
        guard.set_factory_override(preserved);
    }

    /// Updates the default provider in the config.
    pub fn set_default_provider(&self, name: Option<String>) {
        self.inner.write().set_default_provider(name);
    }

    /// Pins `tag` as the routing endpoint for `model`, replacing any pin.
    ///
    /// Callers persist the same change through
    /// [`ConfigStorageService::save`](crate::ConfigStorageService::save) first,
    /// then write it back here — disk before memory, so a failed save cannot
    /// leave the run and the file disagreeing.
    pub fn set_endpoint_default(&self, model: &str, tag: &str) {
        self.inner.write().set_endpoint_default(model, tag);
    }

    /// Clears the routing endpoint pin for `model`, if it has one.
    pub fn clear_endpoint_default(&self, model: &str) {
        self.inner.write().clear_endpoint_default(model);
    }

    /// Returns the routing tag pinned for `model`, or `None` to auto-route.
    ///
    /// The read side of [`set_endpoint_default`](Self::set_endpoint_default),
    /// consulted by every dispatch path before building an LLM factory.
    #[must_use]
    pub fn pinned_endpoint_tag(&self, model: &str) -> Option<String> {
        endpoint_default::pinned_tag(self.inner.read().config(), model)
    }

    /// The routing tags `model` can be sent through, from the provider's
    /// live endpoint list — the same request the model picker reads.
    ///
    /// The model id is `author/slug` to the provider; a leading
    /// `openrouter/` is stripped. The base URL is the OpenRouter row's
    /// `base_url` when the user set one, the provider's default otherwise —
    /// the same resolution the market actor makes. A model whose provider
    /// is not OpenRouter answers an empty list: that provider has no
    /// routing tags, and the caller decides what an empty list means.
    ///
    /// The client is the caller's: this crate never builds one.
    ///
    /// # Errors
    ///
    /// Returns the provider crate's [`LlmServiceError`] report when the
    /// request or its parse fails.
    pub async fn list_endpoint_tags(
        &self,
        client: &reqwest::Client,
        api_keys: &ApiKeysService,
        model: &str,
    ) -> Result<Vec<String>, Report<LlmServiceError>> {
        let openrouter = self
            .inner
            .read()
            .get(&ProviderId::new("openrouter".to_owned()))
            .cloned();
        let Some(openrouter) = openrouter else {
            return Ok(Vec::new());
        };
        let listing_id = model.strip_prefix("openrouter/").unwrap_or(model);
        let api_key = api_keys.get("OPENROUTER_API_KEY");
        let base_url = openrouter
            .base_url
            .clone()
            .filter(|url| !url.is_empty())
            .unwrap_or_else(|| {
                jinn_provider::ProviderConfig::openrouter()
                    .default_base_url
                    .to_owned()
            });
        let endpoints = jinn_provider::list_endpoints(
            client,
            &base_url,
            listing_id,
            api_key.as_deref().unwrap_or_default(),
            &[],
        )
        .await?;
        Ok(endpoints.into_iter().map(|endpoint| endpoint.tag).collect())
    }

    /// Returns a snapshot of the current config for persistence.
    ///
    /// Acquires a read guard and clones the config. The caller
    /// passes this to [`ConfigStorageService::save`](crate::ConfigStorageService::save).
    #[must_use]
    pub fn config_snapshot(&self) -> ProvidersConfig {
        self.inner.read().config().clone()
    }
}
