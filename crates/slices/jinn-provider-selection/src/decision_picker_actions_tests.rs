//! `build_decision_entries` over the cache's modality tags: a decision
//! model is listed, a chat model and an unknown one are not.

#![allow(clippy::expect_used, clippy::panic, reason = "test code")]

use std::collections::HashMap;

use jinn_provider::OutputModality;
use jinn_provider_config::{ModelCache, ModelInfo};
use jinn_theme::default_theme;

use super::build_decision_entries;

/// A cache holding one chat model, one decision model, and one whose
/// output is unknown, so the picker must pick out exactly the decision one.
fn cache_with_three_kinds() -> ModelCache {
    let mut decision = ModelInfo::text_model("typesafe/jev-1.14".to_owned(), None);
    decision.output_modalities.insert(OutputModality::Decisions);
    let mut unknown = ModelInfo::text_model("mystery".to_owned(), None);
    unknown.output_modalities = jinn_provider::OutputModalities::empty();
    ModelCache {
        entries: HashMap::from([(
            "openrouter".to_owned(),
            vec![
                ModelInfo::text_model("gpt-4".to_owned(), None),
                decision,
                unknown,
            ],
        )]),
        last_updated_at: None,
    }
}

#[rstest::rstest]
fn a_decision_model_is_listed() {
    // Given a cache holding one decision model among chat and unknown ones.
    let cache = cache_with_three_kinds();

    // When building the picker's rows.
    let entries = build_decision_entries(Some(&cache), None, None, &default_theme());

    // Then the decision model is a row.
    assert!(
        entries
            .iter()
            .any(|e| e.id == "openrouter/typesafe/jev-1.14"),
        "a decision model is listed"
    );
}

#[rstest::rstest]
fn a_chat_model_is_not_listed() {
    // Given a cache holding a chat model beside a decision one.
    let cache = cache_with_three_kinds();

    // When building the picker's rows.
    let entries = build_decision_entries(Some(&cache), None, None, &default_theme());

    // Then the chat model is not a row.
    assert!(
        !entries.iter().any(|e| e.id == "openrouter/gpt-4"),
        "a chat model is never a decision row"
    );
}

#[rstest::rstest]
fn an_unknown_model_is_not_listed() {
    // Given a cache holding a model whose output modality is unknown.
    let cache = cache_with_three_kinds();

    // When building the picker's rows.
    let entries = build_decision_entries(Some(&cache), None, None, &default_theme());

    // Then the unknown model is not a row — unknown is not decisions.
    assert!(
        !entries.iter().any(|e| e.id == "openrouter/mystery"),
        "a model nobody can place is never a decision row"
    );
}
