//! Central section registration — the launch-time fail-fast gate's roster.
//!
//! [`ConfigLayer::validate`] walks the sections registered on it, so a
//! section that is never registered is silently unvalidated: a
//! malformed table boots to a running app that quietly reads defaults.
//! This module is the single exhaustive roster, called from composition
//! before the validate call.
//!
//! Registration order is error order. `validate` fails on the *first*
//! malformed section in registration order, so sections are listed in the
//! order they appear in the shipped `default_jinn.toml` and a user is
//! told about the section nearest the top of their file.

use jinn_config::ConfigLayer;

use crate::schemas::{
    AppletsConfig, AutoPruneConfig, BrowserConfig, CanvasConfig, ChatLogConfig,
    ContextCurationConfig, ContinuationConfig, CwdSelectorConfig, DictationConfig, DiscordConfig,
    FuzzyToolCallWatchdogConfig, GraphicsConfig, HandoffCompactionConfig, InteractiveTermPrefs,
    MaintenanceConfig, McpServersConfig, MinimapConfig, ProviderErrorWatchdogConfig, RemoteConfig,
    RepeatToolCallWatchdogConfig, RequestRetryConfig, ShellConfig, SkillsConfig,
    StallWatchdogConfig, StreamRuleWatchdogConfig, StuckLoopWatchdogConfig, ToolCallWatchdogConfig,
    ToolsConfig, WebSearchConfig, WebUi2Config,
};

/// Registers every `jinn.toml` section that can be validated at launch.
///
/// A section absent from this roster is never checked, so adding a new
/// section type without adding it here is a silent hole rather than a
/// compile error. Keep the list exhaustive.
///
/// # Not every section is registered
///
/// [`jinn_config::ConfigList`] sections are deliberately absent.
/// `ConfigLayer::register` is bound to `Configurable`, which supplies
/// `from_table`; `ConfigList` has no equivalent and an absent list has
/// no `Default` for a check to layer over. So these four sections are
/// read on demand and are *not* fail-fast validated:
///
/// - `project` — [`crate::schemas::ProjectConfig`]
/// - `session_lifecycle` — [`crate::schemas::SessionLifecycle`]
/// - `stream_rules.entry` — [`crate::schemas::StreamRuleConfig`]
/// - `watchdog.stream_rules` — [`crate::schemas::StreamRuleWatchdogConfig`]
///
/// The removed `stream_rules.max_interrupts` budget is deliberately absent
/// from this roster: nothing registers it, so no code path can write it back
/// into a user's file. It is read for migration only.
/// - `tools.bash_command_policy` — [`crate::schemas::LegacyCommandPolicyRule`],
///   read only to migrate an older file into stream rules
///
/// Closing that gap means changing the `ConfigList` trait in
/// `jinn-config`, which is out of scope for centralizing the schemas.
/// Until then a malformed list section surfaces at first read rather
/// than at launch.
pub fn register_all_sections(config: &ConfigLayer) {
    config.register::<ToolsConfig>();
    config.register::<ChatLogConfig>();
    config.register::<GraphicsConfig>();
    config.register::<SkillsConfig>();
    config.register::<WebUi2Config>();
    config.register::<CanvasConfig>();
    config.register::<AppletsConfig>();
    config.register::<BrowserConfig>();
    config.register::<RemoteConfig>();
    config.register::<ContextCurationConfig>();
    config.register::<HandoffCompactionConfig>();
    config.register::<ContinuationConfig>();
    config.register::<RequestRetryConfig>();
    config.register::<WebSearchConfig>();
    config.register::<CwdSelectorConfig>();
    config.register::<DictationConfig>();
    config.register::<MinimapConfig>();
    config.register::<StallWatchdogConfig>();
    config.register::<ToolCallWatchdogConfig>();
    config.register::<StuckLoopWatchdogConfig>();
    config.register::<RepeatToolCallWatchdogConfig>();
    config.register::<FuzzyToolCallWatchdogConfig>();
    config.register::<StreamRuleWatchdogConfig>();
    config.register::<ProviderErrorWatchdogConfig>();
    config.register::<AutoPruneConfig>();
    // The cross-section checks run last in the umbrella they read, so a
    // malformed child table is reported by its own section first and a
    // cross-section rejection is about values, not shapes.
    crate::cross_checks::register_cross_checks(config);
    config.register::<InteractiveTermPrefs>();
    config.register::<ShellConfig>();
    config.register::<McpServersConfig>();
    config.register::<DiscordConfig>();
    config.register::<MaintenanceConfig>();
}

#[cfg(test)]
mod tests {
    #![allow(
        clippy::expect_used,
        clippy::panic,
        reason = "test assertions need expect/panic to state what went wrong"
    )]
    use jinn_config::{ConfigSectionError, testutil::config_layer};

    use super::register_all_sections;

    #[rstest::rstest]
    #[test]
    fn malformed_registered_section_fails_validation_naming_the_section() {
        // Given a document whose auto_prune token threshold is given a string.
        let config =
            config_layer("[context_curation.auto_prune]\naccumulation_threshold_tokens = \"x\"");

        // When the roster is registered and the layer validated.
        register_all_sections(&config);
        let result = config.validate();

        // Then validation fails naming the offending section.
        let Err(error) = result else {
            panic!("expected a malformed-section error, got Ok");
        };
        assert!(matches!(
            error,
            ConfigSectionError::Malformed { key, .. } if key == "context_curation.auto_prune"
        ));
    }

    #[rstest::rstest]
    #[test]
    fn a_pre_change_config_with_removed_prune_blocks_still_validates() {
        // Given a document still carrying the five retired
        // `[context_curation.auto_prune.*]` blocks a user wrote before they
        // were removed, each with its own tuning keys.
        let config = config_layer(
            r#"
            [context_curation.auto_prune]
            accumulation_threshold_tokens = 170000

            [context_curation.auto_prune.edit_read]
            enabled = true
            min_age = 100

            [context_curation.auto_prune.read_edit]
            enabled = true
            threshold = 2
            min_age = 80

            [context_curation.auto_prune.broken_edit]
            enabled = true
            min_age = 30

            [context_curation.auto_prune.double_edit]
            enabled = true
            max_file_edits = 2
            min_age = 40

            [context_curation.auto_prune.consecutive_reads]
            enabled = true
            keep_last = 5
            min_age = 120
            "#,
        );

        // When the roster is registered and the layer validated.
        register_all_sections(&config);
        let result = config.validate();

        // Then unknown sub-tables are ignored: the file parses and launches.
        assert!(
            result.is_ok(),
            "a config with retired prune blocks must still validate: {result:?}"
        );
    }

    #[rstest::rstest]
    #[test]
    fn malformed_optional_field_in_a_later_section_is_rejected() {
        // Given a document whose tools optional output cap is given a string.
        let config = config_layer("[tools]\nmax_output_lines = \"lots\"");

        // When the roster is registered and the layer validated.
        register_all_sections(&config);
        let result = config.validate();

        // Then validation fails naming the section holding the field.
        assert!(matches!(
            result,
            Err(ConfigSectionError::Malformed { key, .. }) if key == "tools"
        ));
    }

    #[rstest::rstest]
    #[test]
    fn malformed_non_table_segment_fails_validation() {
        // Given a document where a key segment on the section path is a scalar.
        let config = config_layer("[context_curation]\nauto_prune = 3");

        // When the roster is registered and the layer validated.
        register_all_sections(&config);
        let result = config.validate();

        // Then validation fails, so the shape of the path is checked too.
        assert!(matches!(
            result,
            Err(ConfigSectionError::NotATable { key, .. }) if key == "context_curation.auto_prune"
        ));
    }

    #[rstest::rstest]
    #[test]
    fn absent_sections_validate_cleanly() {
        // Given a document that declares none of the registered sections.
        let config = config_layer("");

        // When the roster is registered and the layer validated.
        register_all_sections(&config);
        let result = config.validate();

        // Then validation passes, since an absent section is not an error.
        assert!(result.is_ok());
    }

    #[rstest::rstest]
    #[test]
    fn cross_section_violation_fails_launch_validation() {
        // Given a document whose enabled handoff trigger sits below the
        // accumulation threshold.
        let config = config_layer(
            "[context_curation.handoff_compaction]\nworkset_trigger_tokens = 100000\n",
        );

        // When the roster is registered and the layer validated.
        register_all_sections(&config);
        let result = config.validate();

        // Then validation fails with the cross-section complaint.
        let Err(error) = result else {
            panic!("expected the cross-section check to reject");
        };
        let ConfigSectionError::Invalid { key, detail } = error else {
            panic!("expected Invalid, got {error:?}");
        };
        assert_eq!(key, "context_curation.handoff_compaction");
        assert!(
            detail.contains("context pruners are disabled"),
            "the guidance message must reach the user: {detail}"
        );
    }

    #[rstest::rstest]
    #[test]
    fn cross_section_check_passes_an_unselected_handoff() {
        // Given a document whose strategy selects continuation, leaving
        // the handoff at a violating value that nothing reads.
        let config = config_layer(
            "[context_curation]\nstrategy = \"continuation\"\n\n[context_curation.continuation]\nworkset_trigger_tokens = 300000\n\n[context_curation.handoff_compaction]\nworkset_trigger_tokens = 100000\n",
        );

        // When the roster is registered and the layer validated.
        register_all_sections(&config);
        let result = config.validate();

        // Then validation passes — an unselected strategy is inert, per the schema's contract.
        assert!(
            result.is_ok(),
            "an unselected handoff must not block launch"
        );
    }

    #[rstest::rstest]
    #[test]
    fn first_malformed_section_in_document_order_is_reported() {
        // Given a document malformed in two registered sections.
        let config = config_layer(
            "[chat_log]\nmin_collapse_count = \"x\"\n\
             [context_curation.auto_prune]\naccumulation_threshold_tokens = \"x\"",
        );

        // When the roster is registered and the layer validated.
        register_all_sections(&config);
        let result = config.validate();

        // Then the earlier section in document order is the one reported.
        assert!(matches!(
            result,
            Err(ConfigSectionError::Malformed { key, .. }) if key == "chat_log"
        ));
    }
}
