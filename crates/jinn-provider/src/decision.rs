//! The decision service — one typed question round per call.
//!
//! A [`DecisionService`] answers a map of named [`DecisionQuestion`]s about a
//! state value and returns a map of named [`DecisionAnswer`]s, keyed by the
//! question the caller wrote. It is a separate abstraction from
//! [`LlmService`](crate::LlmService): a decision model returns calibrated
//! probabilities, not a stream of prose, so neither can stand in for the
//! other.
//!
//! Exactly one wire implementation exists — OpenRouter's Decisions API
//! ([`OpenRouterDecisionService`]) — because that is the only decision
//! endpoint jinn speaks. [`FakeDecisionService`] stands in for it under test.
//! The whole wire decode lives in [`wire`], so a change to the alpha
//! endpoint's shape is a one-file edit.

use std::collections::BTreeMap;

use error_stack::Report;
use wherror::Error;

pub mod fake;
pub mod openrouter;
pub mod wire;

pub use jinn_core_types::{
    DecisionAnswer, DecisionQuestion, DecisionState, DecisionUsage,
};

/// Why a decision call failed.
///
/// Unit variants — the original error rides in the `Report` chain through
/// `.attach`, so the caller can read the provider's own sentence.
#[derive(Debug, Clone, Error)]
pub enum DecisionError {
    /// The request could not be built or sent.
    #[error("decision request failed")]
    Request,
    /// The provider answered with a non-success status.
    #[error("decision provider error")]
    Provider,
    /// The provider's answer could not be decoded into decision answers.
    #[error("decision response could not be decoded")]
    Decode,
}

/// What a decision call needs: the model to ask, the state to judge, and
/// the questions to put.
#[derive(Debug, Clone)]
pub struct DecisionRequest {
    /// The decision model's id, as the provider names it.
    pub model: String,
    /// The state the questions are about, passed through verbatim.
    pub state: DecisionState,
    /// The questions, keyed by the name the answers will be keyed by.
    pub questions: BTreeMap<String, DecisionQuestion>,
}

/// The provider's answer to one decision request.
#[derive(Debug, Clone)]
pub struct DecisionReply {
    /// One answer per question key the provider answered. A key the
    /// provider declined, or omitted, is a [`DecisionAnswer::Refusal`].
    pub answers: BTreeMap<String, DecisionAnswer>,
    /// The model that served the request, as the provider reports it.
    pub model: String,
    /// What the call consumed, when the provider reported it. `None` means
    /// the reply carried no `usage` block — unknown, never free.
    pub usage: Option<DecisionUsage>,
}

/// A service that answers typed questions with calibrated probabilities.
///
/// Use [`DecisionServiceFactory`] to create instances.
#[async_trait::async_trait]
pub trait DecisionService: Send + Sync {
    /// Returns a human-readable name for this service, for debugging.
    fn name(&self) -> &'static str;

    /// Asks every question in `request` about its state, in one call.
    ///
    /// Every question key comes back in the reply: a question the provider
    /// declined or omitted decodes to [`DecisionAnswer::Refusal`], never to
    /// a number.
    ///
    /// # Errors
    ///
    /// Returns [`DecisionError::Request`] when the request cannot be sent,
    /// [`DecisionError::Provider`] on a non-success status, and
    /// [`DecisionError::Decode`] when a successful body does not match the
    /// documented decision response shape.
    async fn decide(
        &self,
        request: &DecisionRequest,
    ) -> Result<DecisionReply, Report<DecisionError>>;
}

/// Factory for creating [`DecisionService`] instances.
///
/// Each call to [`create`](DecisionServiceFactory::create) produces a fresh
/// service. The factory is `Clone + Send + Sync` — wrap in `Arc` for sharing.
pub trait DecisionServiceFactory: Send + Sync + std::fmt::Debug {
    /// Create a new decision service instance.
    ///
    /// # Errors
    ///
    /// Returns an error if the factory fails to create a service.
    fn create(&self) -> Result<Box<dyn DecisionService>, Report<DecisionError>>;

    /// Returns a human-readable name for this factory.
    fn name(&self) -> &'static str;
}
