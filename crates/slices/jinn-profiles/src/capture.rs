//! Capturing a live session as a saved profile.
//!
//! One conversion, in one direction: the session as it stands right now to
//! the `[[profile.entry]]` that describes it. Whatever a save leaves out is
//! exactly what a load leaves alone, so the pairing with `apply` is what
//! makes a profile honest — see `apply` for the other half.
//!
//! Tools, skills, and MCP servers are captured as **exact lists of what the
//! session has enabled**. Tools and skills become allow lists, whichever
//! mode the session's own filter is in and including when it has none: a
//! session is normally configured by *denying* a few names, and that shape
//! does not survive being saved. A tool that appears after the save would be
//! permitted by a deny list and withheld by an allow list, and the latter is
//! the one a profile means. The cost is stated rather than hidden — a skill
//! installed next month is not in a profile saved today, and the user
//! re-saves to add it. The MCP list is every server the session has enabled,
//! started or not.

use std::collections::BTreeSet;

use jinn_app_state::AppState;
use jinn_core_types::{FilterMode, NameFilter};
use jinn_preferences_config::schemas::ProfileEntryConfig;
use jinn_session_state::ChatSessionState;

/// Why a session cannot be saved as a profile.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CaptureRefusal {
    /// The session's model is the no-provider placeholder.
    ///
    /// A profile always carries its model, so saving from a session without
    /// one would write the placeholder into `jinn.toml` and load it onto
    /// whatever session received the profile — a session that could not
    /// send a message until a model was picked by hand.
    NoModel,
}

impl CaptureRefusal {
    /// The sentence the name popup shows for this refusal.
    #[must_use]
    pub fn message(&self) -> &'static str {
        match self {
            Self::NoModel => "This session has no model to save — pick a model first.",
        }
    }
}

/// Everything the capture reads about a session, gathered before the
/// conversion so the conversion itself is a pure function of data.
///
/// The tool and skill catalogs are not on the session: which tools exist
/// is the registry's business (MCP tools come and go as servers connect),
/// and which skills exist is the discovery scan's. A caller snapshots both
/// and hands them in, so the capture never reaches into a cell.
#[derive(Debug, Clone)]
pub struct CaptureSource<'a> {
    /// The session being saved.
    pub session: &'a ChatSessionState,
    /// Every tool the session's registry offers it, by name.
    ///
    /// Owned, not borrowed: this is a snapshot taken under the registry
    /// cell's read guard, and it has to outlive that guard.
    pub tool_names: BTreeSet<String>,
    /// Every skill the session has discovered, by name.
    pub skill_names: BTreeSet<String>,
}

/// Builds the profile entry that describes `source`'s session right now.
///
/// # Errors
///
/// Returns [`CaptureRefusal::NoModel`] when the session's model is the
/// no-provider placeholder. Nothing is written on a refusal.
pub fn capture(source: &CaptureSource<'_>) -> Result<ProfileEntryConfig, CaptureRefusal> {
    let session = source.session;
    let profile = session.profile();

    if profile.model.is_no_provider() {
        return Err(CaptureRefusal::NoModel);
    }

    Ok(ProfileEntryConfig {
        // Left for the caller to fill: the name is the user's decision.
        name: String::new(),
        // Always carried. The session always has these three, so a profile
        // that omitted one would load with whatever the loading session
        // already had.
        model: Some(profile.model.clone()),
        persona_name: Some(profile.persona_name.clone()),
        system_template: Some(profile.system_template.clone()),
        // Always carried, whatever filter the session has — including none,
        // which is the common case and the one a new session is in. A
        // session with no filter permits everything it has, and recording
        // that as "nothing to carry" would leave the next tool that appears
        // enabled on a profile-loaded session. The allow list names what the
        // session has right now, and no more.
        tool_filter: Some(enabled_allow_list(&source.tool_names, |name| {
            session.is_tool_enabled(name)
        })),
        skill_filter: Some(enabled_allow_list(&source.skill_names, |name| {
            session.is_skill_enabled(name)
        })),
        // Every server the session has enabled, whether or not it started:
        // the session records what the user turned on, not what connected.
        enabled_mcp_servers: session.enabled_mcp_servers().clone(),
        endpoint: session.endpoint_override().map(str::to_owned),
        reasoning_effort: profile.reasoning_effort,
    })
}

/// The names a session currently permits, as an allow list.
///
/// Always an allow list, whichever mode the session's own filter is in —
/// including no filter at all. A session is normally configured by denying a
/// few names, and that shape does not survive a save: a tool that appears
/// later would be permitted by the deny list and withheld by the allow list.
/// The allow list is the whole point of a profile: what the session had at
/// save time, and no more.
///
/// A session that permits nothing is captured as an allow list naming
/// nothing, which withholds every name. It must not collapse into "not
/// carried", which would mean the opposite — leave the loading session's
/// filter alone.
fn enabled_allow_list(catalog: &BTreeSet<String>, is_enabled: impl Fn(&str) -> bool) -> NameFilter {
    NameFilter {
        mode: FilterMode::Allow,
        names: catalog
            .iter()
            .filter(|name| is_enabled(name))
            .cloned()
            .collect::<BTreeSet<_>>(),
    }
}

/// Why the active session cannot be saved, when it cannot.
///
/// The check `<c-s>` runs before opening the name popup, so the popup can
/// show the reason instead of taking a name it will refuse.
#[must_use]
pub fn refusal_for(state: &AppState) -> Option<&'static str> {
    state
        .active_session()
        .profile()
        .model
        .is_no_provider()
        .then_some(CaptureRefusal::NoModel.message())
}

/// Snapshots everything the capture needs about the active session.
///
/// The one place that knows where the catalogs live. The tool catalog is
/// the registry's view *for this session* — global tools plus whatever its
/// enabled MCP servers have registered — so a tool a disabled server
/// contributes is never offered and never captured.
///
/// Returns `None` when the state carries no tool registry (a bare test
/// state); the capture then sees an empty tool catalog, which is an allow
/// list naming nothing rather than a guess.
#[must_use]
pub fn snapshot_source(state: &AppState) -> CaptureSource<'_> {
    let session = state.active_session();
    let tool_names = state.tool_registry().map_or_default(|registry| {
        registry
            .read()
            .tools_for_session(session.session_id())
            .into_iter()
            .map(|def| def.name)
            .collect::<BTreeSet<_>>()
    });
    let skill_names = session
        .discovered_skills()
        .iter()
        .map(|skill| skill.name.clone())
        .collect::<BTreeSet<_>>();
    CaptureSource {
        session,
        tool_names,
        skill_names,
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::panic, reason = "test code")]

    use std::collections::BTreeSet;

    use jinn_core_types::{FilterMode, ModelSelection, NO_PROVIDER_ID, NameFilter};
    use jinn_session_state::ChatSessionState;

    use super::{CaptureRefusal, CaptureSource, capture};

    fn configured_session() -> ChatSessionState {
        ChatSessionState::new_with_profile(jinn_core_types::SessionProfile::from_config(
            "openrouter/a/dear".to_owned(),
        ))
    }

    fn source<'a>(
        session: &'a ChatSessionState,
        tools: &[&str],
        skills: &[&str],
    ) -> CaptureSource<'a> {
        CaptureSource {
            session,
            tool_names: tools.iter().map(|name| (*name).to_owned()).collect(),
            skill_names: skills.iter().map(|name| (*name).to_owned()).collect(),
        }
    }

    #[rstest::rstest]
    fn capture_always_carries_the_model_persona_and_template() {
        // Given a session on a specific model, persona, and template.
        let mut session = configured_session();
        session.set_persona_name("tutor".to_owned());
        session.profile_mut().system_template = "freehand".to_owned();

        // When capturing it.
        let entry = capture(&source(&session, &[], &[])).expect("captures");

        // Then all three are carried.
        assert_eq!(
            entry.model,
            Some(ModelSelection::Single("openrouter/a/dear".to_owned()))
        );
        assert_eq!(entry.persona_name.as_deref(), Some("tutor"));
        assert_eq!(entry.system_template.as_deref(), Some("freehand"));
    }

    #[rstest::rstest]
    fn a_session_with_no_model_is_refused() {
        // Given a session still on the no-provider placeholder.
        let session = ChatSessionState::new_with_profile(
            jinn_core_types::SessionProfile::from_config(NO_PROVIDER_ID.to_owned()),
        );

        // When capturing it.
        let result = capture(&source(&session, &[], &[]));

        // Then the save is refused, naming the reason.
        assert_eq!(result.err(), Some(CaptureRefusal::NoModel));
    }

    #[rstest::rstest]
    fn tools_are_captured_as_an_allow_list_of_the_enabled_ones() {
        // Given a session denying one of three tools.
        let mut session = configured_session();
        session.set_tool_filter(Some(NameFilter::deny(["canvas".to_owned()])));

        // When capturing it.
        let entry = capture(&source(&session, &["bash", "canvas", "session_fetch"], &[]))
            .expect("captures");

        // Then the profile allows the two enabled tools and no others.
        let filter = entry.tool_filter.expect("the session has a tool filter");
        assert_eq!(filter.mode, FilterMode::Allow);
        assert_eq!(
            filter.names.iter().collect::<Vec<_>>(),
            vec!["bash", "session_fetch"]
        );
        assert!(!filter.permits("canvas"));
        assert!(!filter.permits("a-tool-installed-later"));
    }

    #[rstest::rstest]
    fn a_session_with_no_tool_filter_is_captured_as_an_allow_list_of_all_its_tools() {
        // Given a session with no tool filter, which permits everything.
        let session = configured_session();

        // When capturing it.
        let entry = capture(&source(&session, &["bash", "canvas"], &[])).expect("captures");

        // Then the profile allows every tool the session has, and no others.
        let filter = entry.tool_filter.expect("tools are always captured");
        assert_eq!(filter.mode, FilterMode::Allow);
        assert_eq!(
            filter.names.iter().collect::<Vec<_>>(),
            vec!["bash", "canvas"]
        );
        assert!(!filter.permits("a-tool-installed-later"));
    }

    #[rstest::rstest]
    fn a_session_with_no_skill_filter_is_captured_as_an_allow_list_of_all_its_skills() {
        // Given a session with no skill filter, which permits everything.
        let session = configured_session();

        // When capturing it.
        let entry =
            capture(&source(&session, &[], &["jinn-usage", "web-coder"])).expect("captures");

        // Then the profile allows every skill the session has.
        let filter = entry.skill_filter.expect("skills are always captured");
        assert_eq!(filter.mode, FilterMode::Allow);
        assert_eq!(
            filter.names.iter().collect::<Vec<_>>(),
            vec!["jinn-usage", "web-coder"]
        );
    }

    #[rstest::rstest]
    fn a_session_with_no_mcp_servers_is_captured_with_an_empty_list() {
        // Given a session with no MCP server enabled.
        let session = configured_session();

        // When capturing it.
        let entry = capture(&source(&session, &[], &[])).expect("captures");

        // Then the profile's MCP list is present and empty.
        assert_eq!(entry.enabled_mcp_servers.len(), 0);
    }

    #[rstest::rstest]
    fn a_session_that_permits_no_tools_is_captured_as_an_empty_allow_list() {
        // Given a session whose allow list names nothing.
        let mut session = configured_session();
        session.set_tool_filter(Some(NameFilter {
            mode: FilterMode::Allow,
            names: BTreeSet::new(),
        }));

        // When capturing it.
        let entry = capture(&source(&session, &["bash"], &[])).expect("captures");

        // Then the profile's allow list is present and empty — not absent.
        let filter = entry.tool_filter.expect("present");
        assert_eq!(filter.mode, FilterMode::Allow);
        assert_eq!(filter.names.len(), 0);
    }

    #[rstest::rstest]
    fn skills_are_captured_as_an_allow_list_of_the_enabled_ones() {
        // Given a session denying one of two skills.
        let mut session = configured_session();
        session.set_skill_filter(Some(NameFilter::deny(["web-coder".to_owned()])));

        // When capturing it.
        let entry =
            capture(&source(&session, &[], &["jinn-usage", "web-coder"])).expect("captures");

        // Then the profile allows the enabled skill only.
        let filter = entry.skill_filter.expect("the session has a skill filter");
        assert_eq!(filter.mode, FilterMode::Allow);
        assert_eq!(filter.names.iter().collect::<Vec<_>>(), vec!["jinn-usage"]);
    }

    #[rstest::rstest]
    fn enabled_mcp_servers_are_captured_by_name() {
        // Given a session with two servers enabled.
        let mut session = configured_session();
        session.enable_mcp_server("parallel");
        session.enable_mcp_server("github");

        // When capturing it.
        let entry = capture(&source(&session, &[], &[])).expect("captures");

        // Then the profile names exactly those two.
        assert_eq!(
            entry.enabled_mcp_servers.iter().collect::<Vec<_>>(),
            vec!["github", "parallel"]
        );
    }

    #[rstest::rstest]
    fn endpoint_and_effort_are_carried_only_when_the_session_has_them() {
        // Given a session with neither an endpoint route nor an effort.
        let session = configured_session();

        // When capturing it.
        let entry = capture(&source(&session, &[], &[])).expect("captures");

        // Then neither key is carried.
        assert!(entry.endpoint.is_none());
        assert!(entry.reasoning_effort.is_none());
    }

    #[rstest::rstest]
    fn a_session_endpoint_route_and_effort_are_carried() {
        // Given a session routed through an endpoint at a set effort.
        let mut session = configured_session();
        session.set_endpoint_override(Some("anthropic".to_owned()));
        session.profile_mut().reasoning_effort = Some(jinn_core_types::ReasoningEffort::High);

        // When capturing it.
        let entry = capture(&source(&session, &[], &[])).expect("captures");

        // Then both are carried.
        assert_eq!(entry.endpoint.as_deref(), Some("anthropic"));
        assert_eq!(
            entry.reasoning_effort,
            Some(jinn_core_types::ReasoningEffort::High)
        );
    }

    #[rstest::rstest]
    fn an_enabled_server_is_captured_whether_or_not_it_started() {
        // Given a session with a server enabled. The session records only
        // that it was turned on; whether it connected is not part of it, so
        // a server that failed to start looks exactly like this.
        let mut session = configured_session();
        session.enable_mcp_server("flaky");

        // When capturing it.
        let entry = capture(&source(&session, &[], &[])).expect("captures");

        // Then the profile names it.
        assert_eq!(
            entry.enabled_mcp_servers.iter().collect::<Vec<_>>(),
            vec!["flaky"]
        );
    }

    #[rstest::rstest]
    fn the_decision_model_is_not_captured() {
        // Given a session with a decision model of its own.
        let mut session = configured_session();
        session.set_decision_model_override(Some("openrouter/a/dear".to_owned()));

        // When capturing it.
        let entry = capture(&source(&session, &[], &[])).expect("captures");

        // Then nothing in the serialized profile names it.
        let json = serde_json::to_string(&entry).expect("serializes");
        assert!(!json.contains("decision"), "{json}");
    }
}
