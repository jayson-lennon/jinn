//! The OpenRouter models listing, as the market reads it.
//!
//! A thin adapter over [`jinn_provider::openai_compat::models_listing`]:
//! the fetch and the listing types live in the provider crate beside
//! `list_endpoints`, because the model-catalog fetch actor — not this
//! slice — performs the request. This module re-exports them under the
//! names the market's row builder and tests already use, so the market
//! reads one vocabulary.

pub use jinn_provider::RawArchitecture;
pub use jinn_provider::RawModel;
pub use jinn_provider::RawPricing;
pub use jinn_provider::is_text_output;
pub use jinn_provider::parse_listing_price as parse_price;
