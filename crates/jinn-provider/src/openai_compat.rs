//! OpenAI-compatible provider implementation.
//!
//! Implements streaming chat completions and model listing for any
//! provider that uses the OpenAI chat completions format. Each backend
//! is configured via a [`ProviderConfig`] that provides base URL, custom
//! headers, and endpoint paths.

mod citations;
mod endpoints;
mod factory;
mod models;
pub mod models_listing;
mod provider_config;
mod reasoning_body;
mod request;
mod response;
pub(crate) use response::deterministic_error_type;
mod service;
pub mod sse;
mod usage;

pub use endpoints::{EndpointInfo, PricingOverride, list_endpoints, list_endpoints_default_client};
pub use factory::OpenAiCompatibleFactory;
pub use provider_config::ProviderConfig;
pub use request::history_to_wire_json;
pub use service::OpenAiCompatibleService;
