//! Provider registry - holds all parsed provider configs.
//!
//! [`ProviderRegistry`] is constructed from a [`ProvidersConfig`] and expands
//! each provider block's `models` list into per-model [`ResolvedProvider`]
//! entries stored in a `HashMap<ProviderId, ResolvedProvider>` for O(1) lookup.
//! Validation runs at construction time so that downstream code can trust
//! the registry contents.
//!
//! API key availability is checked against an [`ApiKeys`] store that is
//! populated once at application startup. The registry never touches the
//! environment directly.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use error_stack::{Report, ResultExt as _};
use jinn_provider::{Backend, LlmService, LlmServiceError, LlmServiceFactory, ReasoningEffort};

use super::SampleLlmServiceFactory;
use super::api_keys::ApiKeys;
use super::config::{AliasEntry, ConfigError, EndpointDefault, ProviderEntry, ProvidersConfig};
use super::generic_factory::{Credential, GenericLlmServiceFactory};
use super::provider_id::ProviderId;
use super::resolved_provider::ResolvedProvider;

/// A provider block the registry did not load, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkippedProvider {
    /// The block's name in `providers.toml`.
    pub name: String,
    /// The `backend` string it was written with.
    pub backend: String,
}

/// Registry of configured providers.
///
/// Holds the parsed [`ProvidersConfig`] (for persistence) and the expanded
/// per-model [`ResolvedProvider`] entries (for lookup, availability, and
/// factory creation). Constructed via [`ProviderRegistry::from_config`].
#[derive(Debug, Clone)]
pub struct ProviderRegistry {
    /// The original config (for persistence - `config()`, `config_snapshot()`).
    config: ProvidersConfig,
    /// Expanded per-model entries, indexed by `ProviderId`.
    resolved_map: HashMap<ProviderId, ResolvedProvider>,
    resolved_list: Vec<ResolvedProvider>,
    /// The provider blocks this registry loaded. A block whose `backend`
    /// does not parse, or that fails validation, is absent: it was skipped
    /// with a warning so the rest of the file still loads. `merge_cache`
    /// consults this set, so a cache entry for a skipped block never
    /// becomes a provider.
    loaded: HashSet<String>,
    /// Blocks whose backend did not parse, kept so startup can name them.
    skipped: Vec<SkippedProvider>,
    /// Test-only injected factory returned by [`create_factory`](Self::create_factory)
    /// before any provider resolution, so the real per-request path exercises a
    /// scripted fake instead of erroring on the (empty in tests) registry.
    /// `None` in production. See [`with_factory_override`](Self::with_factory_override).
    factory_override: Option<FactoryOverride>,
}

impl ProviderRegistry {
    /// Creates a registry from a parsed config, validating correctness.
    ///
    /// # Validation
    ///
    /// - No empty models lists among loaded blocks.
    /// - No duplicate expanded IDs (`{name}/{model}`) among loaded blocks.
    /// - A block whose backend string does not parse (and is not `"sample"`)
    ///   is **skipped** with a warning; the rest of the file loads.
    /// - An `openai-compat` block names a `base_url`; the adapter has none.
    ///   A block without one is a validation error naming the block.
    /// - `model_info` ids are unique within their provider. An id that is not in the
    ///   provider's `models` list is allowed and has no effect.
    /// - All alias targets refer to expanded IDs of loaded blocks.
    ///
    /// Provider-name duplicates are structurally impossible: providers are a
    /// map keyed by name, and TOML rejects duplicate table keys at parse time.
    ///
    /// # Errors
    ///
    /// Returns [`ConfigError::Validation`] if any check fails.
    pub fn from_config(mut config: ProvidersConfig) -> Result<Self, Report<ConfigError>> {
        // A file written by an older jinn names backends it no longer ships.
        crate::legacy::translate(&mut config);

        // Check model_info ids are unique per provider.
        validate_model_info(&config)?;

        // Decide which blocks load; an unknown backend skips its block.
        let loaded: HashSet<String> = config
            .providers
            .iter()
            .filter(|(name, entry)| block_loads(name, entry))
            .map(|(name, _)| name.clone())
            .collect();
        let skipped = skipped_blocks(&config, &loaded);

        validate_loaded_blocks(&config, &loaded)?;

        // Expand into per-model entries and check for duplicate IDs.
        let mut resolved_map: HashMap<ProviderId, ResolvedProvider> = HashMap::new();
        let mut resolved_list: Vec<ResolvedProvider> = Vec::new();

        for (name, entry) in &config.providers {
            if !loaded.contains(name) {
                continue;
            }
            for model in &entry.models {
                let id = ProviderId::new(format!("{name}/{model}"));
                if resolved_map.contains_key(&id) {
                    return Err(Report::new(ConfigError::Validation))
                        .attach(format!("duplicate expanded provider ID: {id}"));
                }
                let resolved = expand_entry(&id, name, entry, model, false);
                resolved_list.push(resolved.clone());
                resolved_map.insert(id, resolved);
            }
        }

        // Check alias targets exist in expanded set.
        for alias in &config.aliases {
            let target_id = ProviderId::new(alias.target.clone());
            if !resolved_map.contains_key(&target_id) {
                return Err(Report::new(ConfigError::Validation)).attach(format!(
                    "alias '{}' targets unknown provider '{}'",
                    alias.name, alias.target
                ));
            }
        }

        Ok(Self {
            config,
            resolved_map,
            resolved_list,
            loaded,
            skipped,
            factory_override: None,
        })
    }

    /// The blocks that did not load, in file order.
    #[must_use]
    pub fn skipped(&self) -> &[SkippedProvider] {
        &self.skipped
    }

    /// Inject a shared factory returned by [`create_factory`](Self::create_factory)
    /// regardless of provider id. Intended for e2e/test worlds that need the
    /// real per-request resolution path to yield a scripted fake. Production
    /// never calls this.
    #[must_use]
    pub fn with_factory_override(self, factory: Arc<dyn LlmServiceFactory>) -> Self {
        Self {
            factory_override: Some(FactoryOverride(factory)),
            ..self
        }
    }

    /// Returns the test-injected factory override, if any. Used by
    /// [`ProviderRegistryService::replace`](super::registry_service::ProviderRegistryService::replace)
    /// to carry the override across startup swaps so it survives the init actor's
    /// rebuild-from-config.
    pub(crate) fn factory_override(&self) -> Option<FactoryOverride> {
        self.factory_override.clone()
    }

    /// Restores a test-injected factory override previously captured via
    /// [`factory_override`](Self::factory_override). Used by
    /// [`ProviderRegistryService::replace`](super::registry_service::ProviderRegistryService::replace)
    /// to carry the override across startup swaps.
    pub(crate) fn set_factory_override(&mut self, factory: Option<FactoryOverride>) {
        self.factory_override = factory;
    }

    /// Returns a reference to the underlying config (for persistence).
    #[must_use]
    pub fn config(&self) -> &ProvidersConfig {
        &self.config
    }

    /// Updates the default provider in the config (for persistence on switch).
    pub fn set_default_provider(&mut self, name: Option<String>) {
        self.config.default_provider = name;
    }

    /// Replaces the endpoint row for `model` with `tag`, removing any row
    /// already there.
    ///
    /// The in-memory half of a picker save: the caller persists the same
    /// change through [`ConfigStorage`](crate::ConfigStorage) first, then
    /// writes it back here so the running process and the file agree.
    pub fn set_endpoint_default(&mut self, model: &str, tag: &str) {
        upsert_endpoint_default(&mut self.config.endpoint_defaults, model, tag);
    }

    /// Drops the endpoint row for `model`, if it has one.
    ///
    /// The in-memory half of choosing auto-route: with no row for the model,
    /// dispatch stops forcing an upstream.
    pub fn clear_endpoint_default(&mut self, model: &str) {
        self.config
            .endpoint_defaults
            .retain(|row| row.model != model);
    }

    /// Merges runtime-discovered models from the model cache into the registry.
    ///
    /// For each cached model that isn't already in the registry (static entries win
    /// on collision), creates a `ResolvedProvider` with `is_remote: true` by looking
    /// up the provider block's backend, API key settings, etc. A cached model for
    /// a block the registry skipped is ignored, so a stale block cannot come
    /// back through the cache.
    pub fn merge_cache(&mut self, cache: &super::ModelCache) {
        for (provider_name, models) in &cache.entries {
            if !self.loaded.contains(provider_name) {
                continue;
            }
            let Some(entry) = self.config.providers.get(provider_name) else {
                continue;
            };

            for model_info in models {
                let id = ProviderId::new(format!("{provider_name}/{}", model_info.id));
                if self.resolved_map.contains_key(&id) {
                    continue; // Static entry wins.
                }

                // Precedence: per-model config > block config > API-discovered value.
                let per_model = entry
                    .model_info
                    .iter()
                    .find(|info| info.id == model_info.id);
                let context_length = per_model
                    .and_then(|info| info.context_length)
                    .or(entry.context_length)
                    .or(model_info.context_length);

                let resolved = ResolvedProvider {
                    id: id.clone(),
                    name: provider_name.clone(),
                    model: model_info.id.clone(),
                    backend: entry.backend.clone(),
                    base_url: entry.base_url.clone(),
                    api_key_env: entry.api_key_env.clone(),
                    account: entry.account.clone(),
                    requires_key: entry.requires_key,
                    extra_body: per_model
                        .and_then(|info| info.extra_body.clone())
                        .or_else(|| entry.extra_body.clone()),
                    is_remote: true,
                    context_length,
                };
                self.resolved_map.insert(id.clone(), resolved.clone());
                self.resolved_list.push(resolved);
            }
        }
    }

    /// Returns all expanded (per-model) providers.
    #[must_use]
    pub fn providers(&self) -> &[ResolvedProvider] {
        &self.resolved_list
    }

    /// Returns all configured aliases.
    #[must_use]
    pub fn aliases(&self) -> &[AliasEntry] {
        &self.config.aliases
    }

    /// Whether the named provider block loaded. `false` for a block the
    /// registry skipped (unknown backend) or for a name not in the file.
    #[must_use]
    pub fn is_loaded(&self, name: &str) -> bool {
        self.loaded.contains(name)
    }

    /// Looks up a resolved provider by ID.
    #[must_use]
    pub fn get(&self, id: &ProviderId) -> Option<&ResolvedProvider> {
        self.resolved_map.get(id)
    }

    /// Resolves an alias name to its target resolved provider.
    #[must_use]
    pub fn resolve_alias<S>(&self, alias_name: S) -> Option<&ResolvedProvider>
    where
        S: AsRef<str>,
    {
        let alias_name = alias_name.as_ref();
        let alias = self.config.aliases.iter().find(|a| a.name == alias_name)?;
        self.get(&ProviderId::new(alias.target.clone()))
    }

    /// Checks whether a provider is available given the resolved API keys.
    ///
    /// Keyless providers are always available. Key-required providers are
    /// available only if their env var has a non-empty value in `api_keys`.
    #[must_use]
    pub fn is_available(&self, id: &ProviderId, api_keys: &ApiKeys) -> bool {
        let Some(resolved) = self.get(id) else {
            return false;
        };
        resolved_is_available(resolved, api_keys)
    }

    /// Returns all providers that are currently available given the resolved keys.
    #[must_use]
    pub fn available_providers(&self, api_keys: &ApiKeys) -> Vec<&ResolvedProvider> {
        self.resolved_list
            .iter()
            .filter(|p| resolved_is_available(p, api_keys))
            .collect()
    }

    /// Returns all providers that are currently unavailable (missing API key).
    #[must_use]
    pub fn unavailable_providers(&self, api_keys: &ApiKeys) -> Vec<&ResolvedProvider> {
        self.resolved_list
            .iter()
            .filter(|p| !resolved_is_available(p, api_keys))
            .collect()
    }

    /// Returns the configured default provider ID, if set and valid.
    #[must_use]
    pub fn default_provider_id(&self) -> Option<ProviderId> {
        let name = self.config.default_provider.as_ref()?;
        let id = ProviderId::new(name.clone());
        self.get(&id).is_some().then_some(id)
    }

    /// Creates an `LlmServiceFactory` for the given provider.
    ///
    /// For the special `"sample"` backend, returns [`SampleLlmServiceFactory`].
    /// For all other backends, returns [`GenericLlmServiceFactory`] with the
    /// resolved API key from `api_keys`.
    ///
    /// # Errors
    ///
    /// Returns [`LlmServiceError::Config`] if the provider is not found or
    /// the factory cannot be built. Returns [`LlmServiceError::ApiKey`] if
    /// a key-required provider is missing its key.
    pub fn create_factory(
        &self,
        id: &ProviderId,
        api_keys: &ApiKeys,
        reasoning: Option<ReasoningEffort>,
        endpoint_tag: Option<&str>,
    ) -> Result<Box<dyn LlmServiceFactory>, Report<LlmServiceError>> {
        // Test-injected override: return a clone of the scripted fake before
        // attempting provider resolution. Production never sets this (`None`).
        if let Some(override_factory) = &self.factory_override {
            return Ok(Box::new(FactoryOverride(override_factory.0.clone())));
        }
        let resolved = self.get(id).ok_or_else(|| {
            Report::new(LlmServiceError::Config).attach(format!("unknown provider: {id}"))
        })?;
        self.create_factory_from_resolved(resolved, api_keys, reasoning, endpoint_tag)
    }

    /// Creates a factory from a statically resolved provider entry.
    #[expect(clippy::unused_self, reason = "called via self from create_factory")]
    fn create_factory_from_resolved(
        &self,
        resolved: &ResolvedProvider,
        api_keys: &ApiKeys,
        reasoning: Option<ReasoningEffort>,
        endpoint_tag: Option<&str>,
    ) -> Result<Box<dyn LlmServiceFactory>, Report<LlmServiceError>> {
        if resolved.backend == "sample" {
            let factory: Box<dyn LlmServiceFactory> = Box::new(SampleLlmServiceFactory);
            return Ok(factory);
        }

        let backend: Backend = resolved
            .backend
            .parse()
            .change_context(LlmServiceError::Config)
            .attach(format!(
                "invalid backend '{}' for provider '{}'",
                resolved.backend, resolved.name
            ))?;

        // Resolve the credential: a sign-in backend holds a token source
        // it asks at send time; every other backend holds an API key.
        let credential =
            if resolved.backend == SIGN_IN_BACKEND {
                let label = resolved.account.as_deref().unwrap_or("");
                Credential::SignIn(api_keys.token_source(OAUTH_PROVIDER, label).ok_or_else(
                    || {
                        Report::new(LlmServiceError::Config).attach(format!(
                            "provider '{}' signs in, but no sign-in store is open",
                            resolved.name
                        ))
                    },
                )?)
            } else if resolved.requires_key {
                let env_var = resolved.api_key_env.as_deref().unwrap_or("");
                Credential::ApiKey(api_keys.get(env_var).map(String::from))
            } else {
                Credential::ApiKey(Some("dummy-key".to_owned()))
            };

        // When the backend is OpenRouter and a routing endpoint is seeded,
        // force that single upstream so every turn of the session lands on the
        // same prefix cache. `allow_fallbacks = false` is the whole point: it
        // is what keeps the cache warm. Other backends ignore `endpoint_tag`.
        let extra_body = if backend == Backend::OpenRouter {
            merge_endpoint_override(resolved.extra_body.as_ref(), endpoint_tag)
        } else {
            resolved.extra_body.clone()
        };

        let factory = GenericLlmServiceFactory::new(
            resolved.name.clone(),
            backend,
            resolved.model.clone(),
            resolved.base_url.clone(),
            credential,
            extra_body,
            reasoning,
        );

        Ok(Box::new(factory))
    }
}

/// Sets `rows[model]` to `tag`, replacing any row already keyed by `model`.
fn upsert_endpoint_default(rows: &mut Vec<EndpointDefault>, model: &str, tag: &str) {
    match rows.iter_mut().find(|row| row.model == model) {
        Some(row) => tag.clone_into(&mut row.tag),
        None => rows.push(EndpointDefault {
            model: model.to_owned(),
            tag: tag.to_owned(),
        }),
    }
}

/// Merges a seeded OpenRouter routing endpoint into a provider's `extra_body`.
///
/// When `tag` is `Some`, injects `provider: { order: [tag], allow_fallbacks: false }`
/// without clobbering other keys. A `provider` key already present in `extra_body` is
/// overwritten in full (the seeded endpoint wins over any user-configured routing).
/// When `tag` is `None`, returns the existing `extra_body` untouched (auto-route).
fn merge_endpoint_override(
    existing: Option<&serde_json::Value>,
    tag: Option<&str>,
) -> Option<serde_json::Value> {
    let Some(tag) = tag else {
        return existing.cloned();
    };

    // Clone the existing map, or start fresh if there is none.
    let mut map = match existing {
        Some(serde_json::Value::Object(m)) => m.clone(),
        _ => serde_json::Map::new(),
    };

    map.insert(
        "provider".to_owned(),
        serde_json::json!({ "order": [tag], "allow_fallbacks": false }),
    );
    Some(serde_json::Value::Object(map))
}

/// The blocks that did not load, with the backend each was written with.
fn skipped_blocks(config: &ProvidersConfig, loaded: &HashSet<String>) -> Vec<SkippedProvider> {
    config
        .providers
        .iter()
        .filter(|(name, _)| !loaded.contains(*name))
        .map(|(name, entry)| SkippedProvider {
            name: name.clone(),
            backend: entry.backend.clone(),
        })
        .collect()
}

/// Whether one provider block loads; logs the reason when it does not.
fn block_loads(name: &str, entry: &ProviderEntry) -> bool {
    if entry.backend != "sample" && entry.backend.parse::<Backend>().is_err() {
        tracing::warn!(
            provider = name,
            backend = %entry.backend,
            "skipping provider block: unknown backend (edit providers.toml)"
        );
        return false;
    }
    true
}

/// Whether a block may carry an empty `models` list and fill from discovery.
///
/// Only the Responses backend: its listing names what the key can call, and
/// the chat builder needs no placeholder model to ask. Every other backend
/// needs a model id to build its listing request.
fn allows_empty_models(backend: &str) -> bool {
    backend == "openai-api" || backend == "openai-sub"
}

/// Checks each loaded block on its own: a non-empty models list unless the
/// backend fills it by discovery, and a `base_url` for the generic adapter,
/// which has no address of its own.
///
/// # Errors
///
/// Returns [`ConfigError::Validation`] naming the first block that fails.
/// The request fields OpenAI's subscription route refuses. An `openai-sub`
/// block whose `extra_body` names one fails to load: the route would reject
/// every request, and the user should learn that at startup.
pub const SUBSCRIPTION_FORBIDDEN_BODY_KEYS: &[&str] = &[
    "temperature",
    "top_p",
    "max_output_tokens",
    "metadata",
    "user",
    "truncation",
    "previous_response_id",
    "conversation",
    "background",
    "prompt",
    "moderation",
    "parallel_tool_calls",
    "safety_identifier",
    "prompt_cache_retention",
    "max_tool_calls",
    "service_tier",
];

/// The backend that authenticates by sign-in.
pub const SIGN_IN_BACKEND: &str = "openai-sub";

fn validate_loaded_blocks(
    config: &ProvidersConfig,
    loaded: &HashSet<String>,
) -> Result<(), Report<ConfigError>> {
    for (name, entry) in config
        .providers
        .iter()
        .filter(|(name, _)| loaded.contains(*name))
    {
        if entry.models.is_empty() && !allows_empty_models(&entry.backend) {
            return Err(Report::new(ConfigError::Validation))
                .attach(format!("provider '{name}' has an empty models list"));
        }
        if entry.backend == SIGN_IN_BACKEND {
            if entry
                .account
                .as_deref()
                .map(str::trim)
                .is_none_or(str::is_empty)
            {
                return Err(Report::new(ConfigError::Validation)).attach(format!(
                    "provider '{name}' uses backend '{SIGN_IN_BACKEND}' and needs account = \"<label>\" naming a signed-in account"
                ));
            }
            if entry.api_key_env.is_some() {
                return Err(Report::new(ConfigError::Validation)).attach(format!(
                    "provider '{name}' uses backend '{SIGN_IN_BACKEND}', which signs in rather than reads an API key: remove api_key_env"
                ));
            }
            let extra_body: Option<(&str, &serde_json::Value)> =
                entry.extra_body.as_ref().map(|b| ("extra_body", b));
            let per_model = entry.model_info.iter().filter_map(|info| {
                info.extra_body
                    .as_ref()
                    .map(|b| ("model_info extra_body", b))
            });
            let bodies = extra_body.into_iter().chain(per_model);
            for (where_, body) in bodies {
                let serde_json::Value::Object(map) = body else {
                    continue;
                };
                if let Some(key) = map
                    .keys()
                    .find(|k| SUBSCRIPTION_FORBIDDEN_BODY_KEYS.contains(&k.as_str()))
                {
                    return Err(Report::new(ConfigError::Validation)).attach(format!(
                        "provider '{name}' uses backend '{SIGN_IN_BACKEND}', whose route rejects `{key}`: remove it from {where_}"
                    ));
                }
            }
        }
        if entry.account.is_some() && entry.backend != SIGN_IN_BACKEND {
            return Err(Report::new(ConfigError::Validation)).attach(format!(
                "provider '{name}' sets account, but only backend '{SIGN_IN_BACKEND}' signs in: use api_key_env"
            ));
        }
        if entry.backend == "openai-compat" && entry.base_url.as_deref().is_none_or(str::is_empty) {
            return Err(Report::new(ConfigError::Validation)).attach(format!(
                "provider '{name}' uses backend 'openai-compat' and needs base_url"
            ));
        }
    }
    Ok(())
}

/// Checks a single resolved provider's availability against resolved keys.
fn resolved_is_available(resolved: &ResolvedProvider, api_keys: &ApiKeys) -> bool {
    if resolved.backend == SIGN_IN_BACKEND {
        return resolved
            .account
            .as_deref()
            .is_some_and(|label| api_keys.is_signed_in(OAUTH_PROVIDER, label));
    }
    if !resolved.requires_key {
        return true;
    }
    let Some(ref env_var) = resolved.api_key_env else {
        return false;
    };
    api_keys.is_set(env_var)
}

/// The sign-in provider an `openai-sub` block authenticates with.
pub const OAUTH_PROVIDER: &str = "openai";

/// Validates that `model_info` ids are unique within their provider.
///
/// An entry whose id is not in the provider's `models` list is allowed: it is
/// kept in the config and simply has no effect, because the registry only ever
/// looks a `model_info` entry up by a model id that `models` lists.
fn validate_model_info(config: &ProvidersConfig) -> Result<(), Report<ConfigError>> {
    for (name, entry) in &config.providers {
        let mut seen_info_ids = HashSet::new();
        for info in &entry.model_info {
            if !seen_info_ids.insert(&info.id) {
                return Err(Report::new(ConfigError::Validation)).attach(format!(
                    "duplicate model_info id '{}' in provider '{}'",
                    info.id, name
                ));
            }
        }
    }
    Ok(())
}

/// Expands one provider entry + model into a resolved, per-model provider.
fn expand_entry(
    id: &ProviderId,
    name: &str,
    entry: &ProviderEntry,
    model: &str,
    is_remote: bool,
) -> ResolvedProvider {
    let per_model = entry.model_info.iter().find(|info| info.id == model);
    ResolvedProvider {
        id: id.clone(),
        name: name.to_owned(),
        model: model.to_owned(),
        backend: entry.backend.clone(),
        base_url: entry.base_url.clone(),
        api_key_env: entry.api_key_env.clone(),
        account: entry.account.clone(),
        requires_key: entry.requires_key,
        extra_body: per_model
            .and_then(|info| info.extra_body.clone())
            .or_else(|| entry.extra_body.clone()),
        is_remote,
        context_length: per_model
            .and_then(|info| info.context_length)
            .or(entry.context_length),
    }
}

/// Wraps a shared factory so an `Arc<dyn LlmServiceFactory>` can be returned
/// as a `Box<dyn LlmServiceFactory>` (the trait method's return type) while
/// keeping the underlying shared state (e.g. an `Arc<Mutex<...>>` queue) common
/// across all clones.
///
/// Used by the e2e harness to inject a scripted fake behind the real per-request
/// factory resolution path.
#[derive(Debug, Clone)]
pub(crate) struct FactoryOverride(Arc<dyn LlmServiceFactory>);

impl LlmServiceFactory for FactoryOverride {
    fn create(&self) -> Result<Box<dyn LlmService>, Report<LlmServiceError>> {
        self.0.create()
    }

    fn name(&self) -> &str {
        self.0.name()
    }
}

#[cfg(test)]
mod tests {
    #![allow(
        clippy::expect_used,
        clippy::panic,
        clippy::indexing_slicing,
        reason = "test code"
    )]
    use super::merge_endpoint_override;
    use serde_json::json;

    #[rstest::rstest]
    fn endpoint_pin_injects_provider_order_and_disables_fallbacks() {
        // Given a seeded OpenRouter endpoint tag and no existing extra_body.
        // When merging the override.
        let merged = merge_endpoint_override(None, Some("anthropic"));

        // Then the provider object routes to a single upstream with no fallbacks.
        let merged = merged.expect("merged extra_body");
        let provider = merged.get("provider").expect("provider key present");
        assert_eq!(provider["order"], json!(["anthropic"]));
        assert_eq!(provider["allow_fallbacks"], json!(false));
    }

    #[rstest::rstest]
    fn endpoint_pin_preserves_other_extra_body_keys() {
        // Given an existing extra_body with an unrelated vendor key.
        let existing = json!({ "enable_thinking": true });

        // When merging a seeded endpoint.
        let merged = merge_endpoint_override(Some(&existing), Some("azure"));

        // Then the existing key survives untouched alongside the new provider key.
        let map = merged.expect("merged extra_body");
        assert_eq!(map["enable_thinking"], json!(true));
        assert!(map.get("provider").is_some());
    }

    #[rstest::rstest]
    fn endpoint_pin_overwrites_a_prior_provider_key() {
        // Given an existing provider key from config (auto-route / fallbacks on).
        let existing = json!({ "provider": { "order": ["openai"], "allow_fallbacks": true } });

        // When merging a seeded endpoint that should win.
        let merged = merge_endpoint_override(Some(&existing), Some("anthropic"));

        // Then the seeded endpoint fully replaces the prior provider object.
        let provider = merged.expect("merged extra_body")["provider"].clone();
        assert_eq!(provider["order"], json!(["anthropic"]));
        assert_eq!(provider["allow_fallbacks"], json!(false));
    }

    #[rstest::rstest]
    fn no_pin_returns_existing_extra_body_untouched() {
        // Given an existing extra_body and no seeded tag (auto-route).
        let existing = json!({ "enable_thinking": true });

        // When merging with no tag.
        let merged = merge_endpoint_override(Some(&existing), None);

        // Then the result is the existing body unchanged with no provider key.
        assert_eq!(merged, Some(existing.clone()));
        assert!(merged.expect("merged").get("provider").is_none());
    }

    #[rstest::rstest]
    fn no_pin_and_no_existing_body_is_none() {
        // Given no existing extra_body and no pin.
        // When merging.
        // Then the result stays None (nothing to send).
        assert_eq!(merge_endpoint_override(None, None), None);
    }
}
