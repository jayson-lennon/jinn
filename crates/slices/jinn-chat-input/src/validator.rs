//! Chat input intent validators.
//!
//! Validators for message submission and autocomplete confirmation.

use jinn_kernel::AppState;
use wherror::Error;

/// Errors from validating a SubmitMessage intent.
#[derive(Debug, Error)]
#[error(debug)]
pub enum SubmitMessageError {
    /// The input buffer is empty.
    EmptyBuffer,
    /// The active session is the record of a decision call, which has no
    /// conversation to continue. The handler answers with a transient line
    /// saying so, rather than silently doing nothing.
    ReadOnlyRecord,
}

/// Validates the SubmitMessage intent.
///
/// Returns an error if the active session is a decision record, or the
/// input buffer is empty.
///
/// # Errors
///
/// Returns [`SubmitMessageError::ReadOnlyRecord`] on a decision record and
/// [`SubmitMessageError::EmptyBuffer`] when the buffer is empty.
pub fn validate_submit_message(state: &AppState) -> Result<(), SubmitMessageError> {
    if state.active_session().is_decision_record() {
        return Err(SubmitMessageError::ReadOnlyRecord);
    }
    if state
        .active_session()
        .with_input(jinn_chat_input_msg::ChatInputBoxState::is_empty, || true)
    {
        return Err(SubmitMessageError::EmptyBuffer);
    }
    Ok(())
}

/// Errors from validating an AutocompleteConfirm intent.
#[derive(Debug, Error)]
#[error(debug)]
pub enum AutocompleteConfirmError {
    /// No autocomplete session is active.
    NotActive,
}

/// Validates the AutocompleteConfirm intent.
///
/// Returns an error if no autocomplete session is active.
///
/// # Errors
///
/// Returns an error if no autocomplete session is active.
pub fn validate_autocomplete_confirm(state: &AppState) -> Result<(), AutocompleteConfirmError> {
    if state
        .active_session()
        .with_input(|i| i.autocomplete().is_none(), || true)
    {
        return Err(AutocompleteConfirmError::NotActive);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::indexing_slicing, reason = "test code")]

    use super::*;
    use jinn_core_types::chat_entry::ChatEntry;
    use jinn_session_msg::SessionOrigin;

    /// The active session as a decision record: automated, its first entry
    /// a `decide` tool call.
    fn decision_record_state() -> AppState {
        let mut state = AppState::default();
        state
            .active_session_mut()
            .set_origin(SessionOrigin::Automated);
        state
            .active_session_mut()
            .push_entry(ChatEntry::tool_call("tc_1", "decide", "{}"));
        state
    }

    /// The active session as a `/run` node: automated, its first entry a
    /// tool call for something other than `decide`.
    fn run_node_state() -> AppState {
        let mut state = AppState::default_with_scope_focus();
        state
            .active_session_mut()
            .set_origin(SessionOrigin::Automated);
        state
            .active_session_mut()
            .push_entry(ChatEntry::tool_call("tc_1", "bash", "{}"));
        state
    }

    fn type_into(state: &mut AppState, text: &str) {
        state.update_active_input(|i| i.insert_text(text));
    }

    #[rstest::rstest]
    #[test]
    fn submit_is_refused_on_a_decision_record() {
        // Given a decision record with text typed into it.
        let mut state = decision_record_state();
        type_into(&mut state, "hello?");

        // When validating a submit.
        let result = validate_submit_message(&state);

        // Then it is refused as read-only, not as empty.
        assert!(matches!(result, Err(SubmitMessageError::ReadOnlyRecord)));
    }

    #[rstest::rstest]
    #[test]
    fn submit_passes_on_a_run_node() {
        // Given a `/run` node — also automated — with text typed into it.
        let mut state = run_node_state();
        type_into(&mut state, "hello");

        // When validating a submit.
        let result = validate_submit_message(&state);

        // Then it passes: the origin alone does not make a session read-only.
        assert!(result.is_ok());
    }

    #[rstest::rstest]
    #[test]
    fn submit_passes_on_a_normal_session() {
        // Given a chat session with text typed into it, its input cell
        // attached so the draft is readable.
        let mut state = AppState::default_with_scope_focus();
        type_into(&mut state, "hello");

        // When validating a submit.
        let result = validate_submit_message(&state);

        // Then it passes.
        assert!(result.is_ok());
    }

    #[rstest::rstest]
    #[test]
    fn a_decision_record_is_refused_even_with_an_empty_buffer() {
        // Given a decision record with nothing typed.
        let state = decision_record_state();

        // When validating a submit.
        let result = validate_submit_message(&state);

        // Then the refusal names the record, so the handler can say why.
        assert!(matches!(result, Err(SubmitMessageError::ReadOnlyRecord)));
    }
}
