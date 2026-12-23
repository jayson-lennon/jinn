//! `ContextCurationConfig` tests — the selector's default, its TOML
//! spelling, and which trigger it resolves.

#![allow(clippy::expect_used, reason = "test code")]

use jinn_config::Configurable as _;

use super::{ContextCurationConfig, ContextCurationStrategy};
use crate::schemas::{ContinuationConfig, HandoffCompactionConfig};

fn handoff(tokens: usize) -> HandoffCompactionConfig {
    HandoffCompactionConfig {
        workset_trigger_tokens: Some(tokens),
    }
}

fn continuation(tokens: usize) -> ContinuationConfig {
    ContinuationConfig {
        workset_trigger_tokens: Some(tokens),
    }
}

#[rstest::rstest]
#[test]
fn default_strategy_is_handoff_compaction() {
    // Given the default umbrella.
    // Then the selector is handoff — an absent key keeps today's behavior.
    assert_eq!(
        ContextCurationConfig::default().strategy,
        ContextCurationStrategy::HandoffCompaction
    );
}

#[rstest::rstest]
#[test]
fn strategy_reads_both_spellings_and_rejects_a_typo() {
    // Given documents naming each strategy.
    let handoff = jinn_config::testutil::config_layer(
        "[context_curation]\nstrategy = \"handoff_compaction\"\n",
    );
    let continuation =
        jinn_config::testutil::config_layer("[context_curation]\nstrategy = \"continuation\"\n");

    // When reading the umbrella.
    // Then each spelling parses to its variant.
    assert_eq!(
        handoff
            .get::<ContextCurationConfig>()
            .expect("reads")
            .strategy,
        ContextCurationStrategy::HandoffCompaction
    );
    assert_eq!(
        continuation
            .get::<ContextCurationConfig>()
            .expect("reads")
            .strategy,
        ContextCurationStrategy::Continuation
    );

    // And a misspelling is a validation error, not a silent default.
    let typo = jinn_config::testutil::config_layer("[context_curation]\nstrategy = \"handof\"\n");
    assert!(typo.get::<ContextCurationConfig>().is_err());
}

#[rstest::rstest]
#[test]
fn handoff_selection_resolves_the_handoff_trigger_and_ignores_continuation() {
    // Given a handoff-selected umbrella whose continuation trigger is far smaller.
    let curation = ContextCurationConfig {
        strategy: ContextCurationStrategy::HandoffCompaction,
    };

    // When resolving the fire line.
    let resolved = curation.selected_trigger(&handoff(200_000), &continuation(10));

    // Then the handoff's line is the one that fires.
    assert_eq!(
        resolved,
        Some((ContextCurationStrategy::HandoffCompaction, 200_000))
    );
}

#[rstest::rstest]
#[test]
fn continuation_selection_resolves_the_continuation_trigger_and_ignores_handoff() {
    // Given a continuation-selected umbrella whose handoff trigger is far smaller.
    let curation = ContextCurationConfig {
        strategy: ContextCurationStrategy::Continuation,
    };

    // When resolving the fire line.
    let resolved = curation.selected_trigger(&handoff(10), &continuation(300_000));

    // Then the continuation's line is the one that fires.
    assert_eq!(
        resolved,
        Some((ContextCurationStrategy::Continuation, 300_000))
    );
}

#[rstest::rstest]
#[test]
fn an_untriggered_selected_section_resolves_to_no_fire() {
    // Given a continuation-selected umbrella whose continuation section carries no trigger.
    let curation = ContextCurationConfig {
        strategy: ContextCurationStrategy::Continuation,
    };

    // When resolving the fire line.
    // Then nothing fires — the gate never fires unbounded, and the
    // handoff's trigger does not stand in for the selected section's.
    assert_eq!(
        curation.selected_trigger(&handoff(200_000), &ContinuationConfig::default()),
        None
    );
}

#[rstest::rstest]
#[test]
fn section_key_names_the_section_the_strategy_reads() {
    // Given each strategy.
    // Then its section key is that strategy's own table.
    assert_eq!(
        ContextCurationStrategy::HandoffCompaction.section_key(),
        HandoffCompactionConfig::KEY
    );
    assert_eq!(
        ContextCurationStrategy::Continuation.section_key(),
        ContinuationConfig::KEY
    );
}
