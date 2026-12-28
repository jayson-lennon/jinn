//! The OpenAI Responses wire.
//!
//! [`ResponsesService`] implements [`LlmService`] against `POST {base}/responses`:
//! [`request`] maps the assembled prompt onto `instructions` plus `input`
//! items, [`response`] turns the typed stream events back into
//! [`StreamEvent`]s, and [`models`] reads the account's model listing.

pub mod models;
pub mod request;
pub mod response;
#[cfg(test)]
mod response_tests;
pub mod service;

pub use service::ResponsesFactory;
