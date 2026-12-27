//! Session and model intent validators.
//!
//! Validators for model refresh and session creation. Both are infallible
//! today: discovery runs over every configured provider block, and nothing
//! prevents a session from being created. They stay as named functions so
//! a precondition has one place to land when one exists.

use crate::app_state::AppState;

/// Validates the RefreshModels intent.
///
/// Always succeeds — there is no session state discovery cannot run under.
/// Discovery iterates every configured provider block rather than the
/// session's selected model, so a session with no model selected — a fresh
/// `openai-api` or `openai-sub` block whose `models` list is still empty —
/// is exactly the state that needs it. (The validator once refused the
/// `__no_provider__` placeholder there, which made discovery unreachable
/// from the one state that needed it.)
pub fn validate_refresh_models(_state: &AppState) {
    // No validation needed.
}

/// Validates the SessionNew intent.
///
/// Always succeeds - there are currently no conditions that prevent session creation.
pub fn validate_session_new(_state: &AppState) {
    // No validation needed.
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
    use super::*;
    use jinn_core_types::model_selection::ModelSelection;

    #[rstest::rstest]
    fn refresh_models_succeeds_with_a_selected_model() {
        // Given a state with a configured provider.
        let mut state = AppState::default_with_scope_focus();
        state
            .active_session_mut()
            .set_model(ModelSelection::Single("ollama".to_owned()));

        // When validating refresh models.
        // Then it succeeds (no panic, no rejection).
        validate_refresh_models(&state);
    }

    #[rstest::rstest]
    fn refresh_models_succeeds_with_no_model_selected() {
        // Given a state with the default no-provider ID: a fresh block
        // before any model is picked.
        let state = AppState::default_with_scope_focus();

        // When validating refresh models.
        // Then it succeeds: discovery is the way that state gets a model.
        validate_refresh_models(&state);
    }

    #[rstest::rstest]
    fn session_new_succeeds_when_no_picker_active() {
        // Given a state with no active picker.
        let state = AppState::default_with_scope_focus();

        // When validating session new.
        validate_session_new(&state);

        // Then validation passes (no panic, no rejection).
    }

    #[rstest::rstest]
    fn session_new_succeeds_when_picker_active() {
        // Given a state with an active picker.
        let state = AppState::default_with_scope_focus();
        state.frontend.scope_push(jinn_slices::FocusScope::Dynamic(
            jinn_project_msg::project_picker_scope(),
        ));

        // When validating session new.
        validate_session_new(&state);

        // Then validation passes (picker is allowed).
    }
}
