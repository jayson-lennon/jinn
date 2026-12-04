//! Per-session model, persona, and policy selection.

use serde::{Deserialize, Serialize};

use crate::{ModelSelection, NO_PROVIDER_ID, NameFilter, ReasoningEffort};

/// Default persona name used when none is explicitly set.
pub const DEFAULT_PERSONA_NAME: &str = "coding-assistant";

/// Serde default for legacy sessions that do not contain a persona name.
fn default_persona_name() -> String {
    DEFAULT_PERSONA_NAME.to_owned()
}

/// Per-session model and persona selection.
///
/// A routing endpoint is deliberately absent: seeding one is a property of
/// the model, not of the session, so it lives in `providers.toml` as a
/// `[[endpoint_defaults]]` row. See `jinn_provider_config::EndpointDefault`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionProfile {
    /// The model selection for this session, either a single model or an alloy.
    pub model: ModelSelection,
    /// The persona name for this session.
    #[serde(default = "default_persona_name")]
    pub persona_name: String,
    /// Which tools this session may use.
    ///
    /// **Frozen**: copied from `jinn.toml` at session creation and never
    /// re-read — a live config edit does not move this filter, and the
    /// tools picker is the live-session control.
    ///
    /// Absent means no filter: a new session starts unrestricted and an
    /// older session's missing key leaves it so. A session saved before this
    /// key existed deserializes to `None` — and so an older session's
    /// blocklist stops applying. That is the same "a stale document reads as
    /// a fresh install" stance the bot entry and the umbrella layout
    /// take.
    ///
    /// Present with no names is not absent: it is an allow list over nothing,
    /// which permits nothing. See [`NameFilter`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_filter: Option<NameFilter>,
    /// Which skills this session may load.
    ///
    /// **Frozen**: copied from `jinn.toml` at session creation and never
    /// re-read — a live config edit does not move this filter, and the
    /// skills picker is the live-session control.
    ///
    /// Replaces the former `disabled_skills` set, with the same migration
    /// story as [`Self::tool_filter`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skill_filter: Option<NameFilter>,
    /// Reasoning effort selected when this session was created.
    #[serde(default)]
    pub reasoning_effort: Option<ReasoningEffort>,
    /// The system template the session's prompt renders from, by file stem.
    ///
    /// The template alone decides what rides in the prompt and whether the
    /// session self-edits: a session on a template that emits the self-edit
    /// slot writes `transcript.json`, adopts edits, and rides the status
    /// footer; a session on any other template does none of that. Nothing
    /// about self-editing is stored here — the answer is derived from the
    /// in-memory template every time a reader asks.
    ///
    /// A session saved before this key existed deserializes to the default
    /// template, and a session on the default writes no key at all.
    #[serde(
        default = "default_system_template",
        skip_serializing_if = "is_default_system_template"
    )]
    pub system_template: String,
}

/// The template every session starts on and falls back to.
pub const DEFAULT_SYSTEM_TEMPLATE: &str = "_behavioral";

fn default_system_template() -> String {
    DEFAULT_SYSTEM_TEMPLATE.to_owned()
}

fn is_default_system_template(name: &str) -> bool {
    name == DEFAULT_SYSTEM_TEMPLATE
}

impl Default for SessionProfile {
    fn default() -> Self {
        Self {
            model: ModelSelection::Single(NO_PROVIDER_ID.to_owned()),
            persona_name: DEFAULT_PERSONA_NAME.to_owned(),
            tool_filter: None,
            skill_filter: None,
            reasoning_effort: None,
            system_template: default_system_template(),
        }
    }
}

impl SessionProfile {
    /// Creates a profile seeded with a single configured model.
    #[must_use]
    pub fn from_config(model: String) -> Self {
        Self::from_model_selection(ModelSelection::Single(model))
    }

    /// Creates a profile from a model selection.
    #[must_use]
    pub fn from_model_selection(model: ModelSelection) -> Self {
        Self {
            model,
            ..Self::default()
        }
    }

    /// Creates a profile with all fields explicitly specified.
    #[must_use]
    pub fn new(
        model: ModelSelection,
        persona_name: String,
        tool_filter: Option<NameFilter>,
        skill_filter: Option<NameFilter>,
        reasoning_effort: Option<ReasoningEffort>,
        system_template: String,
    ) -> Self {
        Self {
            model,
            persona_name,
            tool_filter,
            skill_filter,
            reasoning_effort,
            system_template,
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(
        clippy::expect_used,
        clippy::panic,
        clippy::unreachable,
        clippy::indexing_slicing,
        reason = "test code"
    )]
    use std::collections::BTreeSet;
    use std::collections::HashSet;

    use crate::FilterMode;

    use super::*;

    #[rstest::rstest]
    fn default_has_no_provider() {
        // Given a default SessionProfile.
        let profile = SessionProfile::default();

        // When reading the profile's model.
        // Then it is Single(NO_PROVIDER_ID).
        assert_eq!(
            profile.model,
            ModelSelection::Single(NO_PROVIDER_ID.to_owned())
        );
    }

    #[rstest::rstest]
    fn from_config_seeds_model() {
        // Given a model.
        let profile = SessionProfile::from_config("ollama/llama3".to_owned());

        // When reading the profile's model.
        // Then the profile uses that model.
        assert_eq!(
            profile.model,
            ModelSelection::Single("ollama/llama3".to_owned())
        );
    }

    #[rstest::rstest]
    fn tool_filter_round_trips_through_serde() {
        // Given a profile withholding two tools by an MCP server prefix.
        let filter = NameFilter::deny(["mcp__github__*"].map(str::to_owned));
        let profile = SessionProfile::new(
            ModelSelection::Single("ollama/llama3".to_owned()),
            DEFAULT_PERSONA_NAME.to_owned(),
            Some(filter.clone()),
            None,
            None,
            DEFAULT_SYSTEM_TEMPLATE.to_owned(),
        );

        // When serialized and deserialized.
        let json = serde_json::to_string(&profile).expect("serialize");
        let restored: SessionProfile = serde_json::from_str(&json).expect("deserialize");

        // Then the filter survives, globs included.
        assert_eq!(restored.tool_filter, Some(filter));
    }

    #[rstest::rstest]
    fn skill_filter_round_trips_through_serde() {
        // Given a profile permitting only two skills.
        let filter = NameFilter {
            mode: FilterMode::Allow,
            names: HashSet::from(["a".to_owned(), "b".to_owned()])
                .into_iter()
                .collect(),
        };
        let profile = SessionProfile::new(
            ModelSelection::Single("ollama/llama3".to_owned()),
            DEFAULT_PERSONA_NAME.to_owned(),
            None,
            Some(filter.clone()),
            None,
            DEFAULT_SYSTEM_TEMPLATE.to_owned(),
        );

        // When serialized and deserialized.
        let json = serde_json::to_string(&profile).expect("serialize");
        let restored: SessionProfile = serde_json::from_str(&json).expect("deserialize");

        // Then the filter survives, mode included.
        assert_eq!(restored.skill_filter, Some(filter));
    }

    /// The point of carrying absence in the field: a present allow list over
    /// nothing is the only way to say "no tools at all", and it cannot be
    /// told apart from absence by the filter's contents alone.
    #[rstest::rstest]
    fn a_present_empty_allow_filter_round_trips_rather_than_being_dropped() {
        // Given a profile whose tool filter permits nothing.
        let filter = NameFilter {
            mode: FilterMode::Allow,
            names: BTreeSet::new(),
        };
        let profile = SessionProfile::new(
            ModelSelection::Single("ollama/llama3".to_owned()),
            DEFAULT_PERSONA_NAME.to_owned(),
            Some(filter.clone()),
            None,
            None,
            DEFAULT_SYSTEM_TEMPLATE.to_owned(),
        );

        // When serialized then deserialized.
        let json = serde_json::to_string(&profile).expect("serialize");
        let restored: SessionProfile = serde_json::from_str(&json).expect("deserialize");

        // Then the filter is still present, and still permits nothing.
        assert_eq!(restored.tool_filter, Some(filter));
        assert!(
            restored
                .tool_filter
                .as_ref()
                .is_some_and(|filter| !filter.permits("bash"))
        );
    }

    #[rstest::rstest]
    fn an_absent_filter_serializes_to_no_key_at_all() {
        // Given a default profile, which configures no filter.
        let profile = SessionProfile::default();

        // When serialized.
        let json = serde_json::to_string(&profile).expect("serialize");

        // Then neither key appears, so a user's file does not grow an empty
        // filter table on every save.
        assert!(!json.contains("tool_filter"), "written: {json}");
        assert!(!json.contains("skill_filter"), "written: {json}");
    }

    #[rstest::rstest]
    fn legacy_json_without_filters_permits_everything() {
        // Given JSON from a version before filters, carrying only the old keys.
        let json = r#"{"model":{"single":"ollama/llama3"},"persona_name":"coding-assistant","disabled_tools":["bash"],"disabled_skills":["web-search"]}"#;

        // When deserialized.
        let profile: SessionProfile = serde_json::from_str(json).expect("deserialize");

        // Then both filters are absent, so nothing is withheld: the old keys
        // are unknown. This is the accepted silent failure of the breaking
        // rename.
        assert!(profile.tool_filter.is_none());
        assert!(profile.skill_filter.is_none());
    }

    #[rstest::rstest]
    fn legacy_json_without_reasoning_effort_deserializes_to_none() {
        // Given JSON from an older version that lacks reasoning_effort.
        let json = r#"{"model":{"single":"ollama/llama3"},"persona_name":"coding-assistant"}"#;

        // When deserialized.
        let profile: SessionProfile = serde_json::from_str(json).expect("deserialize");

        // Then reasoning_effort is None.
        assert!(profile.reasoning_effort.is_none());
    }

    #[rstest::rstest]
    fn reasoning_effort_round_trips_through_serialization() {
        // Given a profile with a saved effort of High.
        let profile = SessionProfile {
            reasoning_effort: Some(ReasoningEffort::High),
            ..SessionProfile::from_config("ollama/llama3".to_owned())
        };

        // When serializing then deserializing.
        let json = serde_json::to_string(&profile).expect("serialize");
        let reloaded: SessionProfile = serde_json::from_str(&json).expect("deserialize");

        // Then the saved effort is preserved.
        assert_eq!(reloaded.reasoning_effort, Some(ReasoningEffort::High));
    }

    #[rstest::rstest]
    fn system_template_defaults_to_behavioral() {
        // Given a default profile.
        let profile = SessionProfile::default();

        // When reading the system template.
        // Then it is the behavioral template.
        assert_eq!(profile.system_template, DEFAULT_SYSTEM_TEMPLATE);
    }

    #[rstest::rstest]
    fn system_template_round_trips_through_serialization() {
        // Given a profile on a non-default template.
        let profile = SessionProfile {
            system_template: "_freehand".to_owned(),
            ..SessionProfile::from_config("ollama/llama3".to_owned())
        };

        // When serializing then deserializing.
        let json = serde_json::to_string(&profile).expect("serialize");
        let reloaded: SessionProfile = serde_json::from_str(&json).expect("deserialize");

        // Then the selection survives the round trip.
        assert_eq!(reloaded.system_template, "_freehand");
    }

    #[rstest::rstest]
    fn a_profile_stores_no_mode_besides_the_template_name() {
        // Given a profile on the self-editing template.
        let profile = SessionProfile {
            system_template: "_freehand".to_owned(),
            ..SessionProfile::from_config("ollama/llama3".to_owned())
        };

        // When serialized.
        let json = serde_json::to_string(&profile).expect("serialize");

        // Then no key names a mode — the only trace is the template name.
        // (`_freehand` is a template name, so the substring "freehand" can
        // legitimately appear; a *key* naming a mode is what must not.)
        assert!(json.contains("\"system_template\":\"_freehand\""), "{json}");
        assert!(!json.contains("\"freehand\":"), "{json}");
        assert!(!json.contains("\"self_edit\":"), "{json}");
        assert!(!json.contains("\"mode\":"), "{json}");
    }

    #[rstest::rstest]
    fn a_profile_carrying_a_stray_snapshot_count_still_loads() {
        // Given a profile persisted with a key a later version no longer reads.
        let json = serde_json::to_string(&SessionProfile::from_config("ollama/llama3".to_owned()))
            .expect("serialize");
        let mut value: serde_json::Value = serde_json::from_str(&json).expect("parse");
        value
            .as_object_mut()
            .expect("a profile is an object")
            .insert("snapshot_count".to_owned(), serde_json::Value::from(3));
        let legacy = value.to_string();

        // When deserialized.
        let profile: SessionProfile = serde_json::from_str(&legacy).expect("deserialize");

        // Then it loads, and the stray key is not written back.
        let rewritten = serde_json::to_string(&profile).expect("serialize");
        assert!(!rewritten.contains("snapshot_count"), "{rewritten}");
    }

    #[rstest::rstest]
    fn legacy_json_without_a_template_deserializes_to_the_default() {
        // Given JSON from a version before the template selection existed.
        let json = r#"{"model":{"single":"ollama/llama3"},"persona_name":"coding-assistant"}"#;

        // When deserializing.
        let profile: SessionProfile = serde_json::from_str(json).expect("deserialize");

        // Then it lands on the default template.
        assert_eq!(profile.system_template, DEFAULT_SYSTEM_TEMPLATE);
    }

    #[rstest::rstest]
    fn a_legacy_freehand_flag_is_ignored_and_not_written_back() {
        // Given a profile persisted with the retired Freehand flag.
        let json = r#"{"model":{"single":"ollama/llama3"},"persona_name":"coding-assistant","freehand":true}"#;

        // When deserialized.
        let profile: SessionProfile = serde_json::from_str(json).expect("deserialize");

        // Then it loads on the default template, and the retired key is dropped.
        assert_eq!(profile.system_template, DEFAULT_SYSTEM_TEMPLATE);
        let rewritten = serde_json::to_string(&profile).expect("serialize");
        assert!(!rewritten.contains("freehand"), "{rewritten}");
    }

    #[rstest::rstest]
    fn a_default_profile_configures_no_filter() {
        // Given a default profile.
        let profile = SessionProfile::default();

        // When reading its filters.
        // Then both are absent, which at a gate permits everything — an
        // unconfigured session behaves exactly as it did before filters
        // existed.
        assert!(profile.tool_filter.is_none());
        assert!(profile.skill_filter.is_none());
    }

    #[rstest::rstest]
    fn legacy_json_without_persona_uses_default() {
        // Given JSON from an older version that lacks persona_name.
        let json = r#"{"model":{"single":"ollama/llama3"}}"#;

        // When deserialized.
        let profile: SessionProfile = serde_json::from_str(json).expect("deserialize");

        // Then persona_name defaults to "coding-assistant".
        assert_eq!(profile.persona_name, DEFAULT_PERSONA_NAME);
    }

    #[rstest::rstest]
    fn legacy_json_with_removed_fields_is_ignored() {
        // Given legacy JSON carrying removed strategy fields.
        let json = r#"{"model":{"single":"ollama/llama3"},"strategy":"passthrough","persona_name":"coding-assistant","sliding_window_size":5}"#;

        // When deserialized.
        let profile: SessionProfile = serde_json::from_str(json).expect("deserialize");

        // Then known fields load normally.
        assert_eq!(
            profile.model,
            ModelSelection::Single("ollama/llama3".to_owned())
        );
        assert_eq!(profile.persona_name, DEFAULT_PERSONA_NAME);
    }

    #[rstest::rstest]
    fn legacy_json_carrying_a_stored_endpoint_still_deserializes() {
        // Given a stored session row from before the pin moved into
        // providers.toml — it still carries the per-session `endpoint` key.
        let json = r#"{"model":{"single":"openrouter/anthropic/claude"},"disabled_tools":[],"disabled_skills":[],"reasoning_effort":null,"endpoint":{"tag":"anthropic","provider_name":"Anthropic"}}"#;

        // When deserialized.
        let profile: SessionProfile = serde_json::from_str(json).expect("deserialize");

        // Then the row loads, with the removed key ignored and the model
        // intact — an old session must not become unloadable.
        assert_eq!(
            profile.model,
            ModelSelection::Single("openrouter/anthropic/claude".to_owned())
        );
    }

    #[rstest::rstest]
    fn a_reloaded_profile_does_not_carry_a_stored_endpoint_back() {
        // Given a legacy session row carrying a per-session endpoint.
        let json = r#"{"model":{"single":"openrouter/anthropic/claude"},"endpoint":{"tag":"anthropic","provider_name":"Anthropic"}}"#;
        let profile: SessionProfile = serde_json::from_str(json).expect("deserialize");

        // When serialized back out for persistence.
        let written = serde_json::to_string(&profile).expect("serialize");

        // Then the stale seed is gone — the routing choice now lives in
        // providers.toml, and rewriting it here would resurrect it.
        assert!(
            !written.contains("endpoint"),
            "the removed pin must not be written back: {written}"
        );
    }
}
