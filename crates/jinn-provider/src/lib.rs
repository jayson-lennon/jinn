//! LLM provider abstraction - streaming chat completions and model discovery.
//!
//! Defines the [`LlmService`] trait for streaming LLM responses and
//! [`LlmServiceFactory`] for creating per-call service instances.
//! Includes test doubles (fake, sample, no-providers) for use in tests.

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

mod backend;
pub mod bearer;
mod decision;
mod fake;
mod input_modalities;
mod no_providers;
mod openai_compat;
pub mod openai_responses;
mod output_modalities;
mod retry;
mod sample;
mod service;
mod stream_event;

pub use decision::fake::{FakeDecisionService, FakeDecisionServiceFactory, RecordedDecision};
pub use decision::openrouter::{
    OpenRouterDecisionFactory, OpenRouterDecisionService, decisions_url,
};
pub use decision::{
    DecisionError, DecisionReply, DecisionRequest, DecisionService, DecisionServiceFactory,
};

pub use backend::{Backend, BackendError};
pub use bearer::{Bearer, BearerToken};
pub use fake::{FakeLlmServiceFactory, HungStreamFactory, ScriptedResponse, TOOL_LOOP_TRIGGER};
pub use input_modalities::{InputModalities, Modality, input_modalities_from_listing};
pub use jinn_core_types::attachment::Attachment;
pub use jinn_core_types::llm_message::LlmMessage;
pub use jinn_core_types::reasoning::ReasoningEffort;
pub use jinn_core_types::tool_types::{ServerToolType, ToolCall, ToolDefinition, ToolResult};
pub use jinn_core_types::url_citation::UrlCitation;
pub use openai_compat::models_listing::{
    OrModelsError, RawArchitecture, RawModel, RawPricing, fetch_models as fetch_models_listing,
    is_text_output, parse_price as parse_listing_price,
};
pub use output_modalities::{OutputModalities, OutputModality};

/// The tool-choice constraint a request can carry, in provider terms.
///
/// Converted from `jinn_inference_msg::ToolChoiceKind` at the dispatch
/// boundary; `None` keeps tool definitions in the request while the API
/// layer forbids calls (prefix-cache continuity for the handoff recap).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolChoice {
    /// The provider default (`auto`).
    Auto,
    /// Tools defined, calls forbidden.
    None,
}
pub use no_providers::NoProvidersAvailableFactory;
pub use openai_compat::{
    EndpointInfo, OpenAiCompatibleFactory, OpenAiCompatibleService, PricingOverride,
    ProviderConfig, history_to_wire_json, list_endpoints, list_endpoints_default_client,
};
pub use sample::SampleLlmServiceFactory;
pub use service::{
    ChatStream, LlmService, LlmServiceError, LlmServiceFactory, ProviderMessage, ToolStream,
    http_error_is_deterministic, provider_error_message, provider_message,
    stream_error_is_retryable,
};
pub use stream_event::{StopReason, StreamEvent, StreamUsage};

pub use retry::{NoOpOnRetry, OnRetry, RetryConfig, RetryingLlmService};

/// Rich model metadata returned by provider model listing endpoints.
///
/// Each provider's `list_models` returns a `Vec<ModelInfo>`. The `context_length`
/// is populated when the provider returns it (e.g. OpenRouter's `context_length`,
/// Anthropic's `context_window`, Google's `inputTokenLimit`). It is `None` when
/// the provider does not supply it or the field is missing/null.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ModelInfo {
    /// The model identifier (e.g. `"openai/gpt-4"`, `"claude-sonnet-4-20250514"`).
    pub id: String,
    /// Maximum context length in tokens, if the provider reports it.
    pub context_length: Option<u32>,
    /// Input modalities the model accepts. A listing that publishes
    /// `architecture.input_modalities` sets them exactly as named (through
    /// [`input_modalities_from_listing`]); models.dev may add the image bit;
    /// a `providers.toml` `model_info` row replaces them outright.
    /// Defaults to text-only for legacy caches lacking the field.
    #[serde(default = "InputModalities::text")]
    pub input_modalities: InputModalities,
    /// Output modalities the model produces: text, or typed decision
    /// answers — exactly what the listing named, nothing inferred. A model
    /// marked with the decisions modality is a decision model — a separate
    /// kind from a chat model, listed by its own picker and excluded from
    /// the chat model picker and the model market. An empty set means the
    /// model's output is unknown, and it belongs to no picker.
    ///
    /// The serde default is text, and only for a cache entry written
    /// before the field existed: that cache held only chat models, so the
    /// absence there is knowledge. A listing that names nothing is not
    /// this case — it deserializes to empty.
    #[serde(default = "OutputModalities::text")]
    pub output_modalities: OutputModalities,
}

impl ModelInfo {
    /// A chat model's metadata: text-only input and output.
    ///
    /// The one constructor the provider listing paths share, so adding a
    /// later field is a one-place change rather than a sweep of literals.
    #[must_use]
    pub fn text_model(id: String, context_length: Option<u32>) -> Self {
        Self {
            id,
            context_length,
            input_modalities: InputModalities::text(),
            output_modalities: OutputModalities::text(),
        }
    }
}

#[cfg(test)]
mod fake_tests;
