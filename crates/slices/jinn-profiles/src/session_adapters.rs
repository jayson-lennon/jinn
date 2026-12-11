//! The terminal picker's bridge from [`AppState`] to the shared profile
//! operations.
//!
//! The capture, apply, and store rules live in this slice's contract crate,
//! where the web UI reaches them too. Those functions take a session and
//! plain values; only here does anything read the tool registry, the persona
//! catalog, or the active session off the application state.

use std::collections::BTreeSet;

use jinn_app_state::AppState;
use jinn_preferences_config::schemas::ProfileEntryConfig;
use jinn_slices::RouteResult;

use crate::{apply, capture};
use jinn_profiles_msg::ApplyRefusal;

/// Applies `entry` to the active session and returns the messages the load
/// must publish.
///
/// Resolves from the application state the two things the shared apply
/// takes as values — the active session, and whether the entry's persona
/// carries no `<compaction>` block. The block is read from the persona
/// catalog before the session is borrowed, because the catalog's cell guard
/// and the session write must not overlap.
///
/// # Errors
///
/// Returns [`ApplyRefusal::Incomplete`] when the entry is missing one of the
/// three keys every profile carries. Nothing is written on a refusal.
pub fn apply_to_active(
    state: &mut AppState,
    entry: &ProfileEntryConfig,
) -> Result<RouteResult, ApplyRefusal> {
    let persona = entry.persona_name.clone().unwrap_or_default();
    let blockless = state.persona_selection().is_some_and(|cell| {
        cell.read()
            .persona(&persona)
            .is_some_and(|persona| persona.handoff_prompt.is_empty())
    });
    let session = state.active_session_mut();
    apply::apply_to_active(session, entry, blockless)
        .map(jinn_profiles_msg::LoadMessages::into_route_result)
}

/// Why the active session cannot be saved, when it cannot.
///
/// The check `<c-s>` runs before opening the name popup, so the popup can
/// show the reason instead of taking a name it will refuse.
#[must_use]
pub fn refusal_for(state: &AppState) -> Option<&'static str> {
    capture::refusal_for(state.active_session())
}

/// Snapshots everything the capture needs about the active session.
///
/// The one place that knows where the catalogs live. The tool catalog is
/// the registry's view *for this session* — global tools plus whatever its
/// enabled MCP servers have registered — so a tool a disabled server
/// contributes is never offered and never captured.
///
/// The state carries no tool registry in a bare test state; the capture
/// then sees an empty tool catalog, which is an allow list naming nothing
/// rather than a guess.
#[must_use]
pub fn snapshot_source(state: &AppState) -> capture::CaptureSource<'_> {
    let session = state.active_session();
    let tool_names = state.tool_registry().map_or_default(|registry| {
        registry
            .read()
            .tools_for_session(session.session_id())
            .into_iter()
            .map(|def| def.name)
            .collect::<BTreeSet<_>>()
    });
    let skill_names = capture::skill_names_for(session);
    capture::CaptureSource {
        session,
        tool_names,
        skill_names,
    }
}
