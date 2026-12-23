//! Cross-section configuration checks — rules spanning several
//! `jinn.toml` sections at once.
//!
//! A [`jinn_config::Configurable`] section check validates one table in
//! isolation. Some configurations are only wrong as a *whole*: the
//! values agree section-by-section yet the relationship between them
//! silently disables a feature. Those rules live here, registered as
//! raw checks on the configuration layer ([`jinn_config::ConfigLayer::register_raw_check`])
//! so they run at launch validation and on every validated live reload,
//! in registration order, beside the per-section checks.
//!
//! Kernel-free, like the rest of this crate: a check reads only the
//! section schemas beside it.

use std::sync::Arc;

use jinn_config::{ConfigLayer, ConfigSectionError, Configurable as _, SectionCheck};

use crate::schemas::{
    AutoPruneConfig, ContextCurationConfig, ContinuationConfig, HandoffCompactionConfig,
};

/// The umbrella table both checked sections live under.
const CONTEXT_CURATION_KEY: &str = "context_curation";

/// Fails when the selected compaction strategy fires at or below the
/// pruner accumulation threshold — the configuration that silently
/// disables every auto-pruner.
///
/// A strategy clears context at a model-request boundary once its
/// accumulated work reaches its trigger; the pruners' buffered mutations
/// flush only when the accumulation threshold is crossed. A trigger at or
/// below the threshold means the clear always wins the race, so the pruners
/// never accumulate enough to flush and their prunes never reach the model.
///
/// Only the strategy `[context_curation]` selects is checked. The other
/// section is never read by the gate, so its trigger may sit anywhere —
/// including below the threshold — without disabling anything. Within the
/// selected section, an unset trigger is a pass: the gate never fires
/// unbounded, so it races nothing.
///
/// # Errors
///
/// Returns [`ConfigSectionError::Invalid`] carrying the guidance
/// message, keyed to the offending section, when the selected trigger
/// meets or passes the threshold.
pub fn check_pruner_headroom(
    curation: &ContextCurationConfig,
    handoff: &HandoffCompactionConfig,
    continuation: &ContinuationConfig,
    accumulation_threshold_tokens: u32,
) -> Result<(), ConfigSectionError> {
    let Some((strategy, trigger)) = curation.selected_trigger(handoff, continuation) else {
        return Ok(());
    };
    if trigger <= accumulation_threshold_tokens {
        return Err(ConfigSectionError::Invalid {
            key: strategy.section_key(),
            detail: format!(
                "context pruners are disabled if the selected compaction strategy's trigger is \
                 less than accumulation threshold (workset_trigger_tokens = {trigger}, \
                 accumulation_threshold_tokens = {accumulation_threshold_tokens})"
            ),
        });
    }
    Ok(())
}

/// The raw check registered on the layer: reads the umbrella's own
/// `strategy` key and the three child sections out of the
/// `context_curation` table, absent children defaulting.
///
/// Registered after [`AutoPruneConfig`] in
/// [`crate::registration::register_all_sections`], so a malformed child
/// table is reported by its own per-section check before this cross-check
/// runs — including the umbrella's own `strategy` key, which is a
/// registered section of its own.
#[must_use]
pub fn pruner_headroom_check() -> SectionCheck {
    Arc::new(|table: &toml::Table| {
        let curation = ContextCurationConfig::from_table(table)?;
        let handoff = match child_section(table, HandoffCompactionConfig::KEY)? {
            Some(child) => HandoffCompactionConfig::from_table(&child)?,
            None => HandoffCompactionConfig::default(),
        };
        let continuation = match child_section(table, ContinuationConfig::KEY)? {
            Some(child) => ContinuationConfig::from_table(&child)?,
            None => ContinuationConfig::default(),
        };
        let auto_prune = match child_section(table, AutoPruneConfig::KEY)? {
            Some(child) => AutoPruneConfig::from_table(&child)?,
            None => AutoPruneConfig::default(),
        };
        check_pruner_headroom(
            &curation,
            &handoff,
            &continuation,
            auto_prune.accumulation_threshold_tokens,
        )
    })
}

/// Registers [`pruner_headroom_check`] on the layer under the
/// `context_curation` umbrella.
///
/// The one call a composition makes to opt into the cross-section rules
/// here; [`crate::registration::register_all_sections`] invokes it after
/// the per-section roster.
pub fn register_cross_checks(config: &ConfigLayer) {
    config.register_raw_check(CONTEXT_CURATION_KEY, pruner_headroom_check());
}

/// Resolves a child section's table out of its umbrella, `None` when
/// absent at any depth.
///
/// `key` is the child's full dotted key; only its leaf segment is walked
/// here, since the umbrella table is already in hand.
fn child_section(
    umbrella: &toml::Table,
    key: &'static str,
) -> Result<Option<toml::Table>, ConfigSectionError> {
    let leaf = key.rsplit('.').next().unwrap_or(key);
    let Some(item) = umbrella.get(leaf) else {
        return Ok(None);
    };
    let Some(table) = item.as_table() else {
        return Err(ConfigSectionError::NotATable {
            key,
            segment: leaf.to_owned(),
        });
    };
    Ok(Some(table.clone()))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::panic, reason = "test code")]

    use super::*;
    use crate::schemas::ContextCurationStrategy;

    fn handoff(trigger: Option<u32>) -> HandoffCompactionConfig {
        HandoffCompactionConfig {
            workset_trigger_tokens: trigger
                .map(|tokens| usize::try_from(tokens).unwrap_or(usize::MAX)),
        }
    }

    fn continuation(trigger: Option<u32>) -> ContinuationConfig {
        ContinuationConfig {
            workset_trigger_tokens: trigger
                .map(|tokens| usize::try_from(tokens).unwrap_or(usize::MAX)),
        }
    }

    fn curation(strategy: ContextCurationStrategy) -> ContextCurationConfig {
        ContextCurationConfig { strategy }
    }

    #[rstest::rstest]
    #[test]
    fn check_passes_when_the_selected_section_has_no_trigger() {
        // Given a handoff-selected umbrella whose handoff trigger is unset.
        let curation = curation(ContextCurationStrategy::HandoffCompaction);

        // When checking headroom against any threshold.
        let result = check_pruner_headroom(&curation, &handoff(None), &continuation(None), 150_000);

        // Then the check passes — the gate never fires unbounded.
        assert!(result.is_ok(), "an unset trigger never fires");
    }

    #[rstest::rstest]
    #[test]
    fn check_rejects_a_selected_trigger_below_the_threshold() {
        // Given a handoff-selected umbrella with a trigger under the threshold.
        let curation = curation(ContextCurationStrategy::HandoffCompaction);
        let threshold = crate::schemas::auto_prune::DEFAULT_ACCUMULATION_THRESHOLD_TOKENS;

        // When checking headroom.
        let result = check_pruner_headroom(
            &curation,
            &handoff(Some(100_000)),
            &continuation(None),
            threshold,
        );

        // Then the failure is keyed to the selected section and names both values.
        let Err(ConfigSectionError::Invalid { key, detail }) = result else {
            panic!("expected the cross-section check to reject");
        };
        assert_eq!(key, HandoffCompactionConfig::KEY);
        assert!(
            detail.contains("context pruners are disabled"),
            "the guidance message must name the consequence: {detail}"
        );
        assert!(
            detail.contains("100000") && detail.contains("170000"),
            "the message must name both values: {detail}"
        );
    }

    #[rstest::rstest]
    #[test]
    fn check_rejects_a_selected_trigger_equal_to_the_threshold() {
        // Given a continuation-selected umbrella whose trigger equals the threshold.
        let curation = curation(ContextCurationStrategy::Continuation);

        // When checking headroom against that same threshold.
        let result = check_pruner_headroom(
            &curation,
            &handoff(None),
            &continuation(Some(150_000)),
            150_000,
        );

        // Then the check fails — equal values still starve the pruners —
        // keyed to the continuation section.
        let Err(ConfigSectionError::Invalid { key, .. }) = result else {
            panic!("expected the cross-section check to reject");
        };
        assert_eq!(key, ContinuationConfig::KEY);
    }

    #[rstest::rstest]
    #[test]
    fn check_passes_when_the_selected_trigger_exceeds_the_threshold() {
        // Given a continuation-selected umbrella with a trigger above the threshold.
        let curation = curation(ContextCurationStrategy::Continuation);

        // When checking headroom against the default threshold.
        let result = check_pruner_headroom(
            &curation,
            &handoff(None),
            &continuation(Some(160_000)),
            150_000,
        );

        // Then the check passes — the pruners get headroom to flush.
        assert!(result.is_ok(), "headroom above the threshold is healthy");
    }

    #[rstest::rstest]
    #[test]
    fn check_ignores_an_unselected_sections_violating_trigger() {
        // Given a handoff-selected umbrella whose continuation trigger
        // would violate — but the gate never reads that section.
        let curation = curation(ContextCurationStrategy::HandoffCompaction);

        // When checking headroom.
        let result = check_pruner_headroom(
            &curation,
            &handoff(Some(300_000)),
            &continuation(Some(1)),
            150_000,
        );

        // Then the check passes — an unselected section races nothing.
        assert!(
            result.is_ok(),
            "only the selected strategy's trigger is checked"
        );
    }

    fn umbrella(body: &str) -> toml::Table {
        let doc: toml::Table = toml::from_str(body).expect("test TOML parses");
        doc.get("context_curation")
            .and_then(toml::Value::as_table)
            .cloned()
            .unwrap_or_default()
    }

    #[rstest::rstest]
    #[test]
    fn raw_check_defaults_to_handoff_when_the_strategy_key_is_absent() {
        // Given an umbrella with a violating handoff trigger and no strategy key.
        let table =
            umbrella("[context_curation.handoff_compaction]\nworkset_trigger_tokens = 100000\n");

        // When the raw check runs on it.
        let result = pruner_headroom_check()(&table);

        // Then the default selection is handoff, and its trigger is rejected.
        let Err(ConfigSectionError::Invalid { key, .. }) = result else {
            panic!("expected the default-selected handoff trigger to be rejected");
        };
        assert_eq!(key, HandoffCompactionConfig::KEY);
    }

    #[rstest::rstest]
    #[test]
    fn raw_check_passes_an_empty_umbrella() {
        // Given an umbrella table with no children and no strategy key.
        let table = umbrella("[context_curation]\nother_key = 1\n");

        // When the raw check runs on it.
        let result = pruner_headroom_check()(&table);

        // Then everything defaults and nothing fires.
        assert!(result.is_ok(), "defaults are consistent by construction");
    }

    #[rstest::rstest]
    #[test]
    fn raw_check_reads_a_written_threshold() {
        // Given an umbrella whose auto_prune child raises the threshold to
        // the selected trigger — a violation the default threshold alone
        // would not produce.
        let table = umbrella(
            "[context_curation]\nstrategy = \"continuation\"\n\n[context_curation.continuation]\nworkset_trigger_tokens = 100000\n\n[context_curation.auto_prune]\naccumulation_threshold_tokens = 100000\n",
        );

        // When the raw check runs on it.
        let result = pruner_headroom_check()(&table);

        // Then the written threshold is what the check compares.
        assert!(
            matches!(result, Err(ConfigSectionError::Invalid { .. })),
            "the written threshold must participate in the check"
        );
    }

    #[rstest::rstest]
    #[test]
    fn raw_check_passes_a_threshold_below_the_selected_trigger() {
        // Given an umbrella whose threshold sits below the selected trigger.
        let table = umbrella(
            "[context_curation]\nstrategy = \"continuation\"\n\n[context_curation.continuation]\nworkset_trigger_tokens = 100000\n\n[context_curation.auto_prune]\naccumulation_threshold_tokens = 90000\n",
        );

        // When the raw check runs on it.
        let result = pruner_headroom_check()(&table);

        // Then the configuration as a whole validates.
        assert!(result.is_ok(), "headroom below the trigger is healthy");
    }

    #[rstest::rstest]
    #[test]
    fn raw_check_ignores_the_unselected_handoff_when_continuation_is_selected() {
        // Given a continuation-selected umbrella whose handoff trigger violates.
        let table = umbrella(
            "[context_curation]\nstrategy = \"continuation\"\n\n[context_curation.handoff_compaction]\nworkset_trigger_tokens = 100000\n\n[context_curation.continuation]\nworkset_trigger_tokens = 300000\n",
        );

        // When the raw check runs on it.
        let result = pruner_headroom_check()(&table);

        // Then it passes — the handoff section is inert under this selection.
        assert!(
            result.is_ok(),
            "an unselected strategy's trigger is not checked"
        );
    }
}
