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
//! - **What the profile carries applies, exactly as carried.** Model,
//!   persona, and system template always apply, because a save always
//!   writes them. The tool, skill, and MCP lists apply as exact lists: an
//!   empty one replaces the session's list with an empty one, so a profile
//!   with no MCP servers leaves the session with none.
//! - **What the profile does not carry is left alone.** A hand-written
//!   entry with no effort does not clear the session's, and one with no
//!   endpoint route leaves the session's route in place. Clearing to
//!   "unconfigured" could strand a session; leaving it is the safe move.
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
//!
//! A load also records the profile's name on the session, persisted with
//! it. That is what a surface shows as the session's profile: the last one
//! loaded, kept until another is loaded, whatever was changed by hand in
//! between.

use jinn_core_types::ChatEntry;
use jinn_mcp_msg::McpEnablementChanged;
use jinn_persona_msg::missing_compaction_block_message;
use jinn_preferences_config::schemas::ProfileEntryConfig;
use jinn_provider_selection_msg::ProviderSwitch;
use jinn_session_msg::MarkSessionInteracted;
use jinn_session_state::ChatSessionState;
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

/// The messages a profile load must publish, typed and in order.
///
/// The load's synchronous writes land on the session before this exists;
/// these are the ones that belong to actors. Each surface publishes them
/// its own way — the terminal through its route result, the web through
/// its typed bus — so the list lives here once.
#[derive(Debug, Clone)]
pub struct LoadMessages {
    /// Switches the session's model, written by the provider actor.
    pub model_switch: ProviderSwitch,
    /// Switches the session's system template, written by the session actor.
    pub template_switch: SetSystemTemplate,
    /// The full enabled MCP set, so the coordinator starts and stops servers
    /// to match. Always published: an empty set is a change too.
    pub mcp_enablement: McpEnablementChanged,
    /// Persists the session with its new settings and its profile name.
    pub persist: MarkSessionInteracted,
}

impl LoadMessages {
    /// The same messages as a route result, for a surface that returns one.
    #[must_use]
    pub fn into_route_result(self) -> IntentResult {
        IntentResult::new_message(self.model_switch)
            .with_message(self.template_switch)
            .with_message(self.mcp_enablement)
            .with_message(self.persist)
    }
}

/// Applies `entry` to `session` and returns the messages the load must
/// publish.
///
/// The synchronous writes — persona, filters, MCP set, endpoint, effort —
/// land on the session before this returns, and the session records the
/// profile's name. The model and template switches are returned as commands
/// for the actors that own them, and the session is marked interacted so
/// the store persists the result. The caller publishes what is returned.
///
/// `blockless` says whether `entry`'s persona carries no `<compaction>`
/// block. The caller reads that from the persona catalog before taking the
/// session, because the catalog's cell guard and the session write must not
/// overlap.
///
/// # Errors
///
/// Returns [`ApplyRefusal::Incomplete`] when the entry is missing one of the
/// three keys every profile carries. Nothing is written on a refusal.
pub fn apply_to_active(
    session: &mut ChatSessionState,
    entry: &ProfileEntryConfig,
    blockless: bool,
) -> Result<LoadMessages, ApplyRefusal> {
    let (Some(model), Some(persona), Some(template)) = (
        entry.model.clone(),
        entry.persona_name.clone(),
        entry.system_template.clone(),
    ) else {
        return Err(ApplyRefusal::Incomplete);
    };

    let session_id = session.session_id().clone();

    {
        session.set_persona_name(persona.clone());
        if let Some(filter) = &entry.tool_filter {
            session.set_tool_filter(Some(filter.clone()));
        }
        if let Some(filter) = &entry.skill_filter {
            session.set_skill_filter(Some(filter.clone()));
        }
        session.set_enabled_mcp_servers(entry.enabled_mcp_servers.clone());
        if let Some(effort) = entry.reasoning_effort {
            session.profile_mut().reasoning_effort = Some(effort);
        }
        if let Some(tag) = &entry.endpoint {
            session.set_endpoint_override(Some(tag.clone()));
        }
        // Last, under the same write: the session names the profile it was
        // just loaded from. A refusal above returns before any of this, so
        // a refused load leaves the previous name alone.
        session.set_profile_name(Some(entry.name.clone()));
    }

    let messages = LoadMessages {
        model_switch: ProviderSwitch {
            session_id: session_id.clone(),
            provider_id: model,
        },
        template_switch: SetSystemTemplate {
            session_id: session_id.clone(),
            name: template,
        },
        mcp_enablement: McpEnablementChanged {
            session_id: session_id.clone(),
            enabled: entry.enabled_mcp_servers.clone(),
        },
        persist: MarkSessionInteracted { session_id },
    };

    if blockless {
        session.push_entry(ChatEntry::error(missing_compaction_block_message(&persona)));
    }

    Ok(messages)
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

    /// A bare entry: the keys every profile carries, with empty tool, skill,
    /// and MCP lists, on the "dear" model.
    fn bare_entry() -> ProfileEntryConfig {
        ProfileEntryConfig {
            name: "bare".to_owned(),
            model: Some(ModelSelection::Single("openrouter/a/dear".to_owned())),
            persona_name: Some("tutor".to_owned()),
            system_template: Some("freehand".to_owned()),
            ..Default::default()
        }
    }

    /// A session on `model`.
    fn state_on(model: &str) -> jinn_session_state::ChatSessionState {
        let mut session = jinn_session_state::ChatSessionState::new();
        session.profile_mut().model = ModelSelection::Single(model.to_owned());
        session
    }

    /// Applies `entry` to `state`, with a persona that has a compaction
    /// block, and hands back what must be published.
    fn applied(
        state: &mut jinn_session_state::ChatSessionState,
        entry: &ProfileEntryConfig,
    ) -> super::LoadMessages {
        apply_to_active(state, entry, false).expect("applies")
    }

    #[rstest::rstest]
    fn applying_an_entry_always_switches_the_persona() {
        // Given a session on another persona, and an entry naming "tutor".
        let mut state = state_on("openrouter/a/dear");
        state.set_persona_name("coder".to_owned());

        // When the entry is applied.
        apply_to_active(&mut state, &bare_entry(), false).expect("applies");

        // Then the session's persona is the entry's.
        assert_eq!(state.profile().persona_name, "tutor");
    }

    #[rstest::rstest]
    fn a_carried_tool_filter_replaces_the_session_filter_whole() {
        // Given a session with no tool filter, and an entry carrying one.
        let mut state = state_on("openrouter/a/dear");

        // When the entry is applied.
        apply_to_active(&mut state, &full_entry(), false).expect("applies");

        // Then the session has exactly the entry's filter.
        let filter = state.tool_filter().expect("carried");
        assert_eq!(filter.mode, FilterMode::Allow);
        assert_eq!(filter.names.iter().collect::<Vec<_>>(), vec!["bash"]);
    }

    #[rstest::rstest]
    fn an_uncarried_tool_filter_leaves_the_session_filter_in_place() {
        // Given a session with a tool filter, and an entry carrying none.
        let mut state = state_on("openrouter/a/dear");
        state.set_tool_filter(Some(NameFilter::deny(["canvas".to_owned()])));

        // When the entry is applied.
        apply_to_active(&mut state, &bare_entry(), false).expect("applies");

        // Then the session still has its own filter.
        assert_eq!(
            state.tool_filter().map(|filter| filter.names.clone()),
            Some(BTreeSet::from(["canvas".to_owned()]))
        );
    }

    #[rstest::rstest]
    fn a_carried_mcp_set_replaces_the_session_set() {
        // Given a session with another server enabled, and an entry carrying one.
        let mut state = state_on("openrouter/a/dear");
        state.enable_mcp_server("github");

        // When the entry is applied.
        apply_to_active(&mut state, &full_entry(), false).expect("applies");

        // Then the session has exactly the entry's set.
        assert_eq!(
            state.enabled_mcp_servers().clone(),
            BTreeSet::from(["parallel".to_owned()])
        );
    }

    #[rstest::rstest]
    fn an_empty_mcp_list_turns_the_session_servers_off() {
        // Given a session with a server enabled, and an entry enabling none.
        let mut state = state_on("openrouter/a/dear");
        state.enable_mcp_server("github");

        // When the entry is applied.
        apply_to_active(&mut state, &bare_entry(), false).expect("applies");

        // Then the session has no server enabled.
        assert_eq!(state.enabled_mcp_servers().len(), 0);
    }

    #[rstest::rstest]
    fn a_carried_effort_replaces_the_session_effort() {
        // Given a session at low effort, and an entry at high.
        let mut state = state_on("openrouter/a/dear");
        state.profile_mut().reasoning_effort = Some(ReasoningEffort::Low);

        // When the entry is applied.
        apply_to_active(&mut state, &full_entry(), false).expect("applies");

        // Then the session is at the entry's effort.
        assert_eq!(
            state.profile().reasoning_effort,
            Some(ReasoningEffort::High)
        );
    }

    #[rstest::rstest]
    fn an_uncarried_effort_leaves_the_session_effort_in_place() {
        // Given a session at low effort, and an entry carrying none.
        let mut state = state_on("openrouter/a/dear");
        state.profile_mut().reasoning_effort = Some(ReasoningEffort::Low);

        // When the entry is applied.
        apply_to_active(&mut state, &bare_entry(), false).expect("applies");

        // Then the session is still at low.
        assert_eq!(state.profile().reasoning_effort, Some(ReasoningEffort::Low));
    }

    #[rstest::rstest]
    fn an_uncarried_endpoint_leaves_the_session_route_in_place() {
        // Given a session with a route.
        let mut state = state_on("openrouter/a/dear");
        state.set_endpoint_override(Some("openrouter".to_owned()));

        // When the entry is applied.
        apply_to_active(&mut state, &bare_entry(), false).expect("applies");

        // Then the session keeps its route.
        assert_eq!(state.endpoint_override(), Some("openrouter"));
    }

    #[rstest::rstest]
    fn an_uncarried_endpoint_leaves_the_route_in_place_across_a_model_change() {
        // Given a session with a route, on a model the entry does not name.
        let mut state = state_on("openrouter/a/other");
        state.set_endpoint_override(Some("openrouter".to_owned()));

        // When the entry is applied.
        apply_to_active(&mut state, &bare_entry(), false).expect("applies");

        // Then the session keeps its route.
        assert_eq!(state.endpoint_override(), Some("openrouter"));
    }

    #[rstest::rstest]
    fn the_template_is_published_as_a_command_and_never_written_directly() {
        // Given a session on another template.
        let mut state = state_on("openrouter/a/dear");
        state.profile_mut().system_template = "behavioral".to_owned();

        // When the entry is applied.
        let result = applied(&mut state, &bare_entry());

        // Then the switch is the entry's template, and the session still shows
        // the old one — the session actor owns that write.
        assert_eq!(result.template_switch.name, "freehand");
        assert_eq!(state.profile().system_template, "behavioral");
    }

    #[rstest::rstest]
    fn the_model_is_published_as_a_command() {
        // Given a session on another model.
        let mut state = state_on("openrouter/a/other");

        // When the entry is applied.
        let result = applied(&mut state, &bare_entry());

        // Then the switch is the entry's model.
        assert_eq!(
            result.model_switch.provider_id,
            ModelSelection::Single("openrouter/a/dear".to_owned())
        );
    }

    #[rstest::rstest]
    fn a_carried_mcp_set_is_published_so_the_servers_reconnect() {
        // Given an entry carrying an MCP set.
        let mut state = state_on("openrouter/a/dear");

        // When the entry is applied.
        let result = applied(&mut state, &full_entry());

        // Then the change is the entry's whole set.
        assert_eq!(
            result.mcp_enablement.enabled.iter().collect::<Vec<_>>(),
            vec!["parallel"]
        );
    }

    #[rstest::rstest]
    fn an_empty_mcp_list_is_published_so_the_servers_stop() {
        // Given an entry enabling no MCP server.
        let mut state = state_on("openrouter/a/dear");

        // When the entry is applied.
        let result = applied(&mut state, &bare_entry());

        // Then the change is published for an empty set too.
        assert!(result.mcp_enablement.enabled.is_empty());
    }

    #[rstest::rstest]
    fn an_entry_missing_its_model_is_refused_and_writes_nothing() {
        // Given an entry with no model, and a session on another persona.
        let mut state = state_on("openrouter/a/dear");
        state.set_persona_name("coder".to_owned());
        let entry = ProfileEntryConfig {
            name: "broken".to_owned(),
            persona_name: Some("tutor".to_owned()),
            system_template: Some("freehand".to_owned()),
            ..Default::default()
        };

        // When the entry is applied.
        let result = apply_to_active(&mut state, &entry, false);

        // Then it is refused, and the session is untouched.
        assert_eq!(result.err(), Some(ApplyRefusal::Incomplete));
        assert_eq!(state.profile().persona_name, "coder");
    }

    #[rstest::rstest]
    fn applying_marks_the_session_interacted() {
        // Given a session and an entry.
        let mut state = state_on("openrouter/a/dear");

        // When the entry is applied.
        let result = applied(&mut state, &bare_entry());

        // Then the persist names this session, so the store saves its new
        // settings.
        assert_eq!(result.persist.session_id, state.session_id().clone());
    }
}
