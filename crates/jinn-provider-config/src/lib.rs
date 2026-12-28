//! LLM service abstraction - streaming chat completions.
//!
//! Defines the [`LlmService`] trait for streaming LLM responses and
//! [`LlmServiceFactory`] for creating per-call service instances.
//! Includes an `OpenRouter` implementation, a sample provider for UI testing,
//! and a generic factory that supports any backend via config.

/// Installs the process-wide rustls crypto provider (ring) in this crate's
/// test binary. reqwest is built with `rustls-no-provider` (see the workspace
/// `Cargo.toml`), so without a default provider every `reqwest::Client` panics
/// with "No provider set" at construction. Test binaries never run `main()`.
/// `install_default` errors on the second call; the result is deliberately
/// ignored.
#[cfg(test)]
#[ctor::ctor]
fn install_rustls_provider_for_tests() {
    let _ = rustls::crypto::ring::default_provider().install_default();
}

mod api_keys;
mod api_keys_service;
mod config;
mod config_storage;
mod endpoint_default;
mod generic_factory;
mod legacy;
mod model_cache;
mod models_dev;
mod models_dev_fetch;
mod provider_id;
mod registry;

mod registry_service;
#[cfg(test)]
mod registry_service_tests;
#[cfg(test)]
mod registry_tests;
mod resolved_provider;
mod retry;
mod service_wrapper;
#[cfg(test)]
mod template_validation_tests;

pub use api_keys::ApiKeys;
pub use api_keys_service::ApiKeysService;
pub use config::{
    AliasEntry, AlloyStrategy, ConfigError, EndpointDefault, InitProvidersError,
    InitProvidersOutcome, ModelInfoEntry, ProviderEntry, ProvidersConfig, config_path,
    create_default_config, init_default_providers_to, load_config, save_config,
};
pub use config_storage::{
    ConfigStorage, ConfigStorageService, FilesystemConfigStorage, InMemoryConfigStorage,
};
pub use endpoint_default::{endpoint_default_for, has_pin, pinned_tag};
pub use generic_factory::{Credential, GenericLlmServiceFactory, SignInBearer};
pub use jinn_provider::{
    ChatStream, FakeLlmServiceFactory, InputModalities, LlmService, LlmServiceError,
    LlmServiceFactory, Modality, ModelInfo, NoProvidersAvailableFactory, OutputModalities,
    OutputModality, SampleLlmServiceFactory, ScriptedResponse, StopReason, StreamEvent,
    TOOL_LOOP_TRIGGER, ToolStream,
};
pub use model_cache::{ModelCache, ModelCacheError, cache_path};
pub use models_dev::ModelsDevData;
pub use models_dev_fetch::{
    MODELS_DEV_URL, ModelsDevCounts, ModelsDevFetchError, fetch_models_dev,
};
pub use provider_id::ProviderId;
pub use registry::{
    OAUTH_PROVIDER, ProviderRegistry, SIGN_IN_BACKEND, SUBSCRIPTION_FORBIDDEN_BODY_KEYS,
    SkippedProvider,
};
pub use registry_service::ProviderRegistryService;
pub use resolved_provider::ResolvedProvider;
pub use retry::request_retry_to_provider_config;
pub use service_wrapper::LlmServiceFactoryService;
