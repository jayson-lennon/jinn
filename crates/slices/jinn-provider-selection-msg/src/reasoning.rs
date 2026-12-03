//! Reasoning effort — how hard a reasoning-capable model thinks before answering.
//!
//! This module re-exports the [`ReasoningEffort`] type
//! (defined in `jinn-core-types`, the foundational value-type crate) and
//! provides [`resolve_effort`], which surfaces a session's own effort.
//!
//! Effort is **session-owned**, mirroring model and persona selection: the last-used
//! `reasoning_effort` from `state.toml` is consulted **only at session creation** to
//! seed each session's `profile.reasoning_effort`. After that, the session's own value
//! is the sole source of truth at request and render time — it is never re-resolved
//! against the live global (which would leak one session's picker choice into every
//! other override-free session).
//!
//! The type lives in `jinn-core-types` so the provider request builder, the
//! preferences config crate, and the kernel can all reference it without
//! depending on each other. The picker entry lives here so the kernel
//! spec and this crate share one vocabulary without a kernel dependency.

use jinn_core_types::ReasoningEffort;

mod picker_entry;
mod picker_scope;
mod picker_state;

pub use picker_entry::{ReasoningEffortEntry, reasoning_row};
pub use picker_scope::reasoning_picker_scope;
pub use picker_state::{RESULTS_VIEWPORT_FALLBACK, ReasoningPickerState, reasoning_picker_slot};

/// Returns the session's own reasoning effort.
///
/// The effort is seeded from the global default at session creation and then
/// owned by the session. When the session's effort is `None`, `None` is
/// returned — meaning "send no effort field and let the provider decide"
/// (OpenRouter still requests reasoning tokens via `{ "enabled": true }`).
///
/// See the module docs for why the global is not consulted here.
#[must_use]
pub fn resolve_effort(session_effort: Option<ReasoningEffort>) -> Option<ReasoningEffort> {
    session_effort
}

/// The routing tag a turn goes through: the session's override when the
/// caller asked for a route, else the model's seed. An override wins for
/// every turn the session runs, so a config change underneath it — a
/// re-seeded default — cannot re-route a session that named its route.
///
/// Every dispatch path calls this with the session's endpoint override and
/// the registry's seeded tag; a path that reads the seed directly routes
/// around the session's choice.
#[must_use]
pub fn resolve_endpoint_tag(override_tag: Option<&str>, pinned: Option<String>) -> Option<String> {
    override_tag.map(str::to_owned).or(pinned)
}

#[cfg(test)]
mod tests_mod {
    #![allow(
        clippy::expect_used,
        clippy::panic,
        clippy::unreachable,
        clippy::indexing_slicing,
        reason = "test code"
    )]

    #[rstest::rstest]
    #[test]
    fn a_session_endpoint_override_wins_over_the_pin() {
        // Given a session override and a pin that disagree.
        let override_tag = Some("pearl/flex");
        let pinned = Some("gmicloud/fp8".to_owned());

        // When resolving the tag a turn goes through.
        let tag = super::resolve_endpoint_tag(override_tag, pinned);

        // Then the override wins.
        assert_eq!(tag.as_deref(), Some("pearl/flex"));
    }

    #[rstest::rstest]
    #[test]
    fn a_session_without_an_override_uses_the_pin() {
        // Given no override and a pin.
        // When resolving the tag.
        let tag = super::resolve_endpoint_tag(None, Some("gmicloud/fp8".to_owned()));

        // Then the pin decides.
        assert_eq!(tag.as_deref(), Some("gmicloud/fp8"));
    }

    #[rstest::rstest]
    #[test]
    fn a_session_with_neither_an_override_nor_a_pin_carries_no_tag() {
        // Given neither an override nor a pin.
        // When resolving the tag.
        let tag = super::resolve_endpoint_tag(None, None);

        // Then there is no tag to route by.
        assert!(tag.is_none());
    }

    use super::*;

    #[rstest::rstest]
    #[case(ReasoningEffort::Max, Some(ReasoningEffort::Max))]
    #[case(ReasoningEffort::Xhigh, Some(ReasoningEffort::Xhigh))]
    #[case(ReasoningEffort::High, Some(ReasoningEffort::High))]
    #[case(ReasoningEffort::Medium, Some(ReasoningEffort::Medium))]
    #[case(ReasoningEffort::Low, Some(ReasoningEffort::Low))]
    #[case(ReasoningEffort::Minimal, Some(ReasoningEffort::Minimal))]
    #[case(ReasoningEffort::None, Some(ReasoningEffort::None))]
    fn returns_the_sessions_own_effort(
        #[case] effort: ReasoningEffort,
        #[case] expected: Option<ReasoningEffort>,
    ) {
        // Given a session with its own effort.
        // When resolving.
        // Then the session's own effort is returned unchanged.
        assert_eq!(resolve_effort(Some(effort)), expected);
    }

    #[rstest::rstest]
    #[test]
    fn returns_none_when_session_has_no_effort() {
        // Given a session with no effort set.
        // When resolving.
        // Then None is returned (send no effort field; let the provider decide).
        assert_eq!(resolve_effort(None), None);
    }
}
