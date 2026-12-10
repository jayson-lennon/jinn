//! Loading a saved profile onto the active session.
//!
//! The other half of `capture`. A profile entry is applied to a session
//! through the same paths its own pickers use, so a loaded session behaves
//! exactly like one configured by hand:
//!
//! - **Model, persona, and system template always apply.** A session always
//!   has all three, so a profile that skipped one would leave the loading
//!   session's own in place — a "reviewer" profile that kept whatever
//!   persona the session happened to be on.
//! - **Every other setting applies only when the profile carries it.** A
//!   profile without an effort does not clear the session's, and one without
//!   an MCP set does not disconnect its servers. Clearing to "unconfigured"
//!   could strand a session; leaving it is the safe move.
//! - **The endpoint route is the one exception, and only across a model
//!   change.** A route is a choice made *for a model*, and a session's own
//!   route wins over every model's seeded one. A profile that switches the
//!   model and carries no route therefore clears the session's: left in
//!   place it would send the new model through a tag chosen for another.
//!   The session then follows the new model's seed, which is its working
//!   state. A profile that keeps the model, or carries a route of its own,
//!   follows the ordinary rule.
//!
//! The model switch and the template switch are published as commands
//! rather than written straight onto the session, because each command's
//! actor owns a side effect a direct write would skip: the provider actor
//! writes the session's model where every dispatch reads it, and the
//! session actor reverts a pending transcript edit when a session leaves
//! self-editing.
//!
//! Nothing here writes a seed. Loading a profile is this session's choice
//! and nothing wider, the same way every picker's plain `<enter>` is.

use jinn_core_types::ChatEntry;
use jinn_mcp_msg::McpEnablementChanged;
use jinn_persona_msg::missing_compaction_block_message;
use jinn_preferences_config::schemas::ProfileEntryConfig;
use jinn_provider_selection_msg::ProviderSwitch;
use jinn_session_msg::MarkSessionInteracted;
use jinn_slices::RouteResult as IntentResult;
use jinn_system_templates_msg::SetSystemTemplate;

/// Why a profile could not be loaded onto a session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApplyRefusal {
    /// The entry is missing its model, persona, or system template.
    ///
    /// A save always writes all three, so this is a hand-written entry. It
    /// is refused rather than partly loaded: applying the rest would be a
    /// load that silently did less than it appears to.
    Incomplete,
}

/// Applies `entry` to the active session of `state` and returns the
/// messages the load must publish.
///
/// The synchronous writes — persona, filters, MCP set, endpoint, effort —
/// land on the session before this returns. The model and template switches
/// are returned as commands for the actors that own them, and the session
/// is marked interacted so the store persists the result.
///
/// # Errors
///
/// Returns [`ApplyRefusal::Incomplete`] when the entry is missing one of the
/// three keys every profile carries. Nothing is written on a refusal.
pub fn apply_to_active(
    state: &mut jinn_app_state::AppState,
    entry: &ProfileEntryConfig,
) -> Result<IntentResult, ApplyRefusal> {
    let (Some(model), Some(persona), Some(template)) = (
        entry.model.clone(),
        entry.persona_name.clone(),
        entry.system_template.clone(),
    ) else {
        return Err(ApplyRefusal::Incomplete);
    };

    let session_id = state.active_session().session_id().clone();

    // A persona with no `<compaction>` block is a loud error, not a silent
    // downgrade — the same entry the persona picker pushes. Resolved before
    // the state borrow: the catalog read and the state write cannot overlap.
    let blockless = state.persona_selection().is_some_and(|cell| {
        cell.read()
            .persona(&persona)
            .is_some_and(|p| p.handoff_prompt.is_empty())
    });

    // Whether this load moves the session to a different model, decided
    // before the model command lands.
    let model_changes = state.active_session().profile().model != model;

    {
        let session = state.active_session_mut();
        session.set_persona_name(persona.clone());
        if let Some(filter) = &entry.tool_filter {
            session.set_tool_filter(Some(filter.clone()));
        }
        if let Some(filter) = &entry.skill_filter {
            session.set_skill_filter(Some(filter.clone()));
        }
        if !entry.enabled_mcp_servers.is_empty() {
            session.set_enabled_mcp_servers(entry.enabled_mcp_servers.clone());
        }
        if let Some(effort) = entry.reasoning_effort {
            session.profile_mut().reasoning_effort = Some(effort);
        }
        // The route: a carried one replaces the session's; none carried
        // across a model change clears it (see the module docs); otherwise
        // it stays, as every other optional setting does.
        match (&entry.endpoint, model_changes) {
            (Some(tag), _) => session.set_endpoint_override(Some(tag.clone())),
            (None, true) => session.set_endpoint_override(None),
            (None, false) => {}
        }
    }

    let mut result = IntentResult::new_message(ProviderSwitch {
        session_id: session_id.clone(),
        provider_id: model,
    })
    .with_message(SetSystemTemplate {
        session_id: session_id.clone(),
        name: template,
    });

    if !entry.enabled_mcp_servers.is_empty() {
        result = result.with_message(McpEnablementChanged {
            session_id: session_id.clone(),
            enabled: entry.enabled_mcp_servers.clone(),
        });
    }

    if blockless {
        state
            .active_session_mut()
            .push_entry(ChatEntry::error(missing_compaction_block_message(&persona)));
    }

    Ok(result.with_message(MarkSessionInteracted { session_id }))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::panic, reason = "test code")]

    use std::collections::BTreeSet;

    use jinn_core_types::{FilterMode, ModelSelection, NameFilter, ReasoningEffort};
    use jinn_preferences_config::schemas::ProfileEntryConfig;

    use super::{ApplyRefusal, apply_to_active};

    /// A complete entry: every optional key carried, on the "dear" model.
    fn full_entry() -> ProfileEntryConfig {
        ProfileEntryConfig {
            name: "review".to_owned(),
            model: Some(ModelSelection::Single("openrouter/a/dear".to_owned())),
            persona_name: Some("tutor".to_owned()),
            system_template: Some("freehand".to_owned()),
            tool_filter: Some(NameFilter {
                mode: FilterMode::Allow,
                names: BTreeSet::from(["bash".to_owned()]),
            }),
            skill_filter: None,
            enabled_mcp_servers: BTreeSet::from(["parallel".to_owned()]),
            endpoint: Some("anthropic".to_owned()),
            reasoning_effort: Some(ReasoningEffort::High),
        }
    }

    /// A bare entry: only the three keys every profile carries, on the
    /// "dear" model.
    fn bare_entry() -> ProfileEntryConfig {
        ProfileEntryConfig {
            name: "bare".to_owned(),
            model: Some(ModelSelection::Single("openrouter/a/dear".to_owned())),
            persona_name: Some("tutor".to_owned()),
            system_template: Some("freehand".to_owned()),
            ..Default::default()
        }
    }

    /// A state whose active session is on `model`.
    fn state_on(model: &str) -> jinn_app_state::AppState {
        let mut state = jinn_app_state::AppState::default_with_scope_focus();
        state.active_session_mut().profile_mut().model = ModelSelection::Single(model.to_owned());
        state
    }

    /// The names of every message a result publishes.
    fn published(result: &jinn_slices::RouteResult) -> Vec<&'static str> {
        result.message_names.clone()
    }

    #[rstest::rstest]
    fn applying_an_entry_always_switches_the_persona() {
        // Given a session on another persona, and an entry naming "tutor".
        let mut state = state_on("openrouter/a/dear");
        state
            .active_session_mut()
            .set_persona_name("coder".to_owned());

        // When the entry is applied.
        apply_to_active(&mut state, &bare_entry()).expect("applies");

        // Then the session's persona is the entry's.
        assert_eq!(state.active_session().profile().persona_name, "tutor");
    }

    #[rstest::rstest]
    fn a_carried_tool_filter_replaces_the_session_filter_whole() {
        // Given a session with no tool filter, and an entry carrying one.
        let mut state = state_on("openrouter/a/dear");

        // When the entry is applied.
        apply_to_active(&mut state, &full_entry()).expect("applies");

        // Then the session has exactly the entry's filter.
        let filter = state.active_session().tool_filter().expect("carried");
        assert_eq!(filter.mode, FilterMode::Allow);
        assert_eq!(filter.names.iter().collect::<Vec<_>>(), vec!["bash"]);
    }

    #[rstest::rstest]
    fn an_uncarried_tool_filter_leaves_the_session_filter_in_place() {
        // Given a session with a tool filter, and an entry carrying none.
        let mut state = state_on("openrouter/a/dear");
        state
            .active_session_mut()
            .set_tool_filter(Some(NameFilter::deny(["canvas".to_owned()])));

        // When the entry is applied.
        apply_to_active(&mut state, &bare_entry()).expect("applies");

        // Then the session still has its own filter.
        assert_eq!(
            state
                .active_session()
                .tool_filter()
                .map(|filter| filter.names.clone()),
            Some(BTreeSet::from(["canvas".to_owned()]))
        );
    }

    #[rstest::rstest]
    fn a_carried_mcp_set_replaces_the_session_set() {
        // Given a session with another server enabled, and an entry carrying one.
        let mut state = state_on("openrouter/a/dear");
        state.active_session_mut().enable_mcp_server("github");

        // When the entry is applied.
        apply_to_active(&mut state, &full_entry()).expect("applies");

        // Then the session has exactly the entry's set.
        assert_eq!(
            state.active_session().enabled_mcp_servers().clone(),
            BTreeSet::from(["parallel".to_owned()])
        );
    }

    #[rstest::rstest]
    fn an_uncarried_mcp_set_leaves_the_session_servers_enabled() {
        // Given a session with a server enabled, and an entry carrying none.
        let mut state = state_on("openrouter/a/dear");
        state.active_session_mut().enable_mcp_server("github");

        // When the entry is applied.
        apply_to_active(&mut state, &bare_entry()).expect("applies");

        // Then the session still has it enabled.
        assert!(
            state
                .active_session()
                .enabled_mcp_servers()
                .contains("github")
        );
    }

    #[rstest::rstest]
    fn a_carried_effort_replaces_the_session_effort() {
        // Given a session at low effort, and an entry at high.
        let mut state = state_on("openrouter/a/dear");
        state.active_session_mut().profile_mut().reasoning_effort = Some(ReasoningEffort::Low);

        // When the entry is applied.
        apply_to_active(&mut state, &full_entry()).expect("applies");

        // Then the session is at the entry's effort.
        assert_eq!(
            state.active_session().profile().reasoning_effort,
            Some(ReasoningEffort::High)
        );
    }

    #[rstest::rstest]
    fn an_uncarried_effort_leaves_the_session_effort_in_place() {
        // Given a session at low effort, and an entry carrying none.
        let mut state = state_on("openrouter/a/dear");
        state.active_session_mut().profile_mut().reasoning_effort = Some(ReasoningEffort::Low);

        // When the entry is applied.
        apply_to_active(&mut state, &bare_entry()).expect("applies");

        // Then the session is still at low.
        assert_eq!(
            state.active_session().profile().reasoning_effort,
            Some(ReasoningEffort::Low)
        );
    }

    #[rstest::rstest]
    fn an_uncarried_endpoint_leaves_the_session_route_in_place_when_the_model_stays() {
        // Given a session with a route, on the entry's own model.
        let mut state = state_on("openrouter/a/dear");
        state
            .active_session_mut()
            .set_endpoint_override(Some("openrouter".to_owned()));

        // When the entry is applied.
        apply_to_active(&mut state, &bare_entry()).expect("applies");

        // Then the session keeps its route.
        assert_eq!(
            state.active_session().endpoint_override(),
            Some("openrouter")
        );
    }

    #[rstest::rstest]
    fn an_uncarried_endpoint_clears_the_session_route_when_the_model_changes() {
        // Given a session with a route, on a model the entry does not name.
        let mut state = state_on("openrouter/a/other");
        state
            .active_session_mut()
            .set_endpoint_override(Some("openrouter".to_owned()));

        // When the entry is applied.
        apply_to_active(&mut state, &bare_entry()).expect("applies");

        // Then the session has no route: it follows the new model's seed.
        assert_eq!(state.active_session().endpoint_override(), None);
    }

    #[rstest::rstest]
    fn the_template_is_published_as_a_command_and_never_written_directly() {
        // Given a session on another template.
        let mut state = state_on("openrouter/a/dear");
        state.active_session_mut().profile_mut().system_template = "behavioral".to_owned();

        // When the entry is applied.
        let result = apply_to_active(&mut state, &bare_entry()).expect("applies");

        // Then the switch is published, and the session still shows the old
        // template — the session actor owns that write.
        assert!(published(&result).contains(&"SetSystemTemplate"));
        assert_eq!(
            state.active_session().profile().system_template,
            "behavioral"
        );
    }

    #[rstest::rstest]
    fn the_model_is_published_as_a_command() {
        // Given a session on another model.
        let mut state = state_on("openrouter/a/other");

        // When the entry is applied.
        let result = apply_to_active(&mut state, &bare_entry()).expect("applies");

        // Then the switch is published.
        assert!(published(&result).contains(&"ProviderSwitch"));
    }

    #[rstest::rstest]
    fn a_carried_mcp_set_is_published_so_the_servers_reconnect() {
        // Given an entry carrying an MCP set.
        let mut state = state_on("openrouter/a/dear");

        // When the entry is applied.
        let result = apply_to_active(&mut state, &full_entry()).expect("applies");

        // Then the change is published.
        assert!(published(&result).contains(&"McpEnablementChanged"));
    }

    #[rstest::rstest]
    fn an_uncarried_mcp_set_publishes_no_change() {
        // Given an entry carrying no MCP set.
        let mut state = state_on("openrouter/a/dear");

        // When the entry is applied.
        let result = apply_to_active(&mut state, &bare_entry()).expect("applies");

        // Then no MCP change is published.
        assert!(!published(&result).contains(&"McpEnablementChanged"));
    }

    #[rstest::rstest]
    fn an_entry_missing_its_model_is_refused_and_writes_nothing() {
        // Given an entry with no model, and a session on another persona.
        let mut state = state_on("openrouter/a/dear");
        state
            .active_session_mut()
            .set_persona_name("coder".to_owned());
        let entry = ProfileEntryConfig {
            name: "broken".to_owned(),
            persona_name: Some("tutor".to_owned()),
            system_template: Some("freehand".to_owned()),
            ..Default::default()
        };

        // When the entry is applied.
        let result = apply_to_active(&mut state, &entry);

        // Then it is refused, and the session is untouched.
        assert_eq!(result.err(), Some(ApplyRefusal::Incomplete));
        assert_eq!(state.active_session().profile().persona_name, "coder");
    }

    #[rstest::rstest]
    fn applying_marks_the_session_interacted() {
        // Given a session and an entry.
        let mut state = state_on("openrouter/a/dear");

        // When the entry is applied.
        let result = apply_to_active(&mut state, &bare_entry()).expect("applies");

        // Then the session is marked, so the store persists its new settings.
        assert!(published(&result).contains(&"MarkSessionInteracted"));
    }
}
