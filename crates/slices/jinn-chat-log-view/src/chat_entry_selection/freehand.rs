//! Freehand toggle intent — `gmf` / `gmb` switch the active session between
//! Freehand mode and behavioral mode.
//!
//! The flag is the session actor's to flip and persist, so this module only
//! resolves the active session and publishes [`SetFreehand`]; the status
//! hint that announces the switch is pushed by the row's closure, which is
//! the one place that holds the slices registry.

use jinn_kernel::AppState;
use jinn_session_history_msg::SetFreehand;
use jinn_slices::RouteResult;

/// The hint shown after switching to Freehand mode.
pub const FREEHAND_HINT: &str = "Freehand mode";

/// The hint shown after switching back to behavioral mode.
pub const BEHAVIORAL_HINT: &str = "behavioral mode";

/// Publishes the switch to Freehand mode for the active session.
pub fn handle_freehand_on(state: &mut AppState) -> RouteResult {
    publish_set_freehand(state, true)
}

/// Publishes the switch to behavioral mode for the active session.
pub fn handle_freehand_off(state: &mut AppState) -> RouteResult {
    publish_set_freehand(state, false)
}

fn publish_set_freehand(state: &AppState, enabled: bool) -> RouteResult {
    let session_id = state.active_session().session_id().clone();
    RouteResult::new_message(SetFreehand {
        session_id,
        enabled,
    })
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
    use std::sync::Mutex;

    use jinn_slices::route_publish::PublishSink;

    use super::*;

    /// A publish sink that keeps every payload published through it.
    #[derive(Default)]
    struct RecordingSink {
        published: Mutex<Vec<serde_json::Value>>,
    }

    impl PublishSink for RecordingSink {
        fn publish_schema(
            &self,
            _schema_id: trouper::schema::SchemaId,
            payload: serde_json::Value,
            _name: &'static str,
        ) {
            self.published.lock().expect("sink lock").push(payload);
        }
    }

    /// Decodes the one `SetFreehand` the result publishes.
    ///
    /// # Panics
    ///
    /// Panics when no `SetFreehand` was published or it does not decode — a
    /// fixture bug the test must not paper over.
    #[expect(
        clippy::expect_used,
        reason = "test helper: a missing or malformed command is a fixture bug, expect is the failure channel"
    )]
    fn set_freehand_in(result: RouteResult) -> SetFreehand {
        let sink = RecordingSink::default();
        for closure in result.messages {
            closure(&sink);
        }
        let published = sink.published.lock().expect("sink lock");
        let payload = published.first().expect("one published message");
        serde_json::from_value(payload.clone()).expect("decodes as SetFreehand")
    }

    #[rstest::rstest]
    #[test]
    fn freehand_on_publishes_set_freehand_enabled() {
        // Given an active session.
        let mut state = AppState::default_with_scope_focus();

        // When handling the `gmf` action.
        let result = handle_freehand_on(&mut state);

        // Then the published command enables Freehand mode.
        assert!(set_freehand_in(result).enabled);
    }

    #[rstest::rstest]
    #[test]
    fn freehand_off_publishes_set_freehand_disabled() {
        // Given an active session.
        let mut state = AppState::default_with_scope_focus();

        // When handling the `gmb` action.
        let result = handle_freehand_off(&mut state);

        // Then the published command disables Freehand mode.
        assert!(!set_freehand_in(result).enabled);
    }

    #[rstest::rstest]
    #[test]
    fn freehand_toggle_targets_the_active_session() {
        // Given an active session.
        let mut state = AppState::default_with_scope_focus();
        let active = state.active_session().session_id().clone();

        // When handling the `gmf` action.
        let result = handle_freehand_on(&mut state);

        // Then the command addresses that session.
        assert_eq!(set_freehand_in(result).session_id, active);
    }

    #[rstest::rstest]
    #[test]
    fn freehand_toggle_publishes_exactly_one_message() {
        // Given an active session.
        let mut state = AppState::default_with_scope_focus();

        // When handling the `gmf` action.
        let result = handle_freehand_on(&mut state);

        // Then only the mode command is published — no persistence, which the
        // session actor owns.
        assert_eq!(result.message_names, ["SetFreehand"]);
    }
}
