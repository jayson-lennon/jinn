//! Insert mode and a read-only session cannot coexist.
//!
//! A read-only session ([`ChatSessionState::is_read_only`]) is one a user
//! opens to read. Its input box draws a `read-only` line and takes no
//! cursor, so a terminal sitting in insert mode over one offers a box
//! that is not there. The keys refuse to enter insert mode on such a
//! session; this module is the other half — it ends insert mode whenever
//! a read-only session becomes the one on screen, however the switch was
//! made.

use crate::AppState;
use jinn_slices::FocusScope;

/// Leaves insert mode when the active session is read-only.
///
/// Nothing else changes: every other scope on the stack stays where it
/// is, and a typeable session is left untouched whatever mode it is in.
///
/// A switch can arrive with no keypress behind it — a fork finishing, a
/// session archived out from under the reader, a click in the web UI —
/// so the places that observe a switch call this rather than only the
/// handlers that caused one. It raises no hint: the correction is the
/// terminal catching up with what is already on screen, not an answer to
/// something the user just asked for.
pub fn leave_insert_for_read_only(state: &mut AppState) {
    if !state.active_session().is_read_only() {
        return;
    }
    match state.frontend.scope() {
        FocusScope::Input => state.frontend.scope_pop(),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::indexing_slicing, reason = "test code")]

    use super::*;
    use jinn_session_msg::SessionOrigin;

    /// The active session as a decision record: automated, its first entry
    /// a `decide` tool call.
    fn decision_record(state: &mut AppState) {
        state
            .active_session_mut()
            .set_origin(SessionOrigin::Automated);
        state
            .active_session_mut()
            .push_entry(jinn_core_types::ChatEntry::tool_call(
                "tc_1", "decide", "{}",
            ));
    }

    /// The active session as a `/run` node: automated too, but its first
    /// tool call is something else.
    fn run_node(state: &mut AppState) {
        state
            .active_session_mut()
            .set_origin(SessionOrigin::Automated);
        state
            .active_session_mut()
            .push_entry(jinn_core_types::ChatEntry::tool_call("tc_1", "bash", "{}"));
    }

    #[rstest::rstest]
    fn insert_mode_is_left_when_the_active_session_is_read_only() {
        // Given a decision record, viewed in insert mode.
        let mut state = AppState::default_with_scope_focus();
        decision_record(&mut state);
        state.frontend.scope_clear_overlays();
        state.frontend.scope_push(FocusScope::Input);

        // When the correction runs.
        leave_insert_for_read_only(&mut state);

        // Then the terminal is in normal mode, over a Normal base.
        assert_eq!(state.frontend.scope(), FocusScope::Normal);
        assert_eq!(state.frontend.scope_base(), FocusScope::Normal);
    }

    #[rstest::rstest]
    fn insert_mode_is_kept_when_the_active_session_is_typeable() {
        // Given a `/run` node, viewed in insert mode.
        let mut state = AppState::default_with_scope_focus();
        run_node(&mut state);
        state.frontend.scope_clear_overlays();
        state.frontend.scope_push(FocusScope::Input);

        // When the correction runs.
        leave_insert_for_read_only(&mut state);

        // Then the terminal is still in insert mode.
        assert_eq!(state.frontend.scope(), FocusScope::Input);
    }

    #[rstest::rstest]
    fn a_normal_scope_over_a_read_only_session_is_left_alone() {
        // Given a decision record, viewed in normal mode.
        let mut state = AppState::default_with_scope_focus();
        decision_record(&mut state);
        state.frontend.scope_swap_base(FocusScope::Normal);

        // When the correction runs.
        leave_insert_for_read_only(&mut state);

        // Then the scope stack is unchanged: there was nothing to correct.
        assert_eq!(state.frontend.scope(), FocusScope::Normal);
        assert_eq!(state.frontend.scope_base(), FocusScope::Normal);
    }

    #[rstest::rstest]
    fn an_open_picker_over_a_read_only_session_stays_open() {
        // Given a decision record with a picker pushed over a Normal base.
        let mut state = AppState::default_with_scope_focus();
        decision_record(&mut state);
        state.frontend.scope_swap_base(FocusScope::Normal);
        let picker = jinn_slices::SliceScopeId::navigation("test", "picker");
        state
            .frontend
            .scope_push(FocusScope::Dynamic(picker.clone()));

        // When the correction runs.
        leave_insert_for_read_only(&mut state);

        // Then the picker is still on top: only insert mode is corrected.
        assert_eq!(state.frontend.scope(), FocusScope::Dynamic(picker));
    }

    #[rstest::rstest]
    fn a_second_correction_over_the_same_session_changes_nothing() {
        // Given a decision record already corrected to normal mode.
        let mut state = AppState::default_with_scope_focus();
        decision_record(&mut state);
        state.frontend.scope_clear_overlays();
        state.frontend.scope_push(FocusScope::Input);
        leave_insert_for_read_only(&mut state);
        let depth_after_first = state.frontend.scope_len();

        // When the correction runs again, as it does on every frame.
        leave_insert_for_read_only(&mut state);

        // Then the stack is exactly as deep as the first correction left it.
        assert_eq!(state.frontend.scope_len(), depth_after_first);
    }

    #[rstest::rstest]
    fn an_insert_mode_that_would_be_the_only_scope_keeps_its_base() {
        // Given a decision record whose stack holds nothing but Input —
        // the shape a saved scope could arrive in.
        let mut state = AppState::default_with_scope_focus();
        decision_record(&mut state);
        state.frontend.scope_swap_base(FocusScope::Input);

        // When the correction runs.
        leave_insert_for_read_only(&mut state);

        // Then the stack still holds one scope rather than none.
        assert_eq!(state.frontend.scope_len(), 1);
    }
}
