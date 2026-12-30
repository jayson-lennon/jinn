//! Per-model endpoint detail — the market's slice of
//! `GET /api/v1/models/{id}/endpoints`.
//!
//! The market performs no fetch: the model catalog fetch actor owns the
//! request and publishes `OpenRouterEndpointsFetched`, which the
//! `OpenRouterActor` consumes. This module re-exports the endpoint type
//! under a market-local name so the actor reads one vocabulary and the
//! `-msg` row conversion lives beside it.
//!
//! Percentile p50s come back `None` without an API key: the detail pane
//! renders `—`, and nothing here treats that as an error.
pub use jinn_provider::EndpointInfo as MarketEndpointInfo;
