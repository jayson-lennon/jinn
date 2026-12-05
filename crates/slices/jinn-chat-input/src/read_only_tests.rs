//! A read-only session — a decision record or a transcript snapshot — refuses
//! a submit with a transient line, and the input draws as a record rather
//! than a prompt.

#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    reason = "test code"
)]

use jinn_core_types::chat_entry::ChatEntry;
use jinn_kernel::AppState;
use jinn_kernel::protocol::ChatEntryKind;
use jinn_session_msg::SessionOrigin;

/// The active session as a decision record: automated, its first entry a
/// `decide` tool call.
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

/// The active session as a transcript snapshot: a `SelfEdit` child of some
/// live session, holding that session's history as it stood before a rewrite.
fn snapshot_state() -> AppState {
    let mut state = AppState::default();
    state
        .active_session_mut()
        .set_origin(SessionOrigin::SelfEdit);
    state
        .active_session_mut()
        .push_entry(ChatEntry::user("the pre-edit message"));
    state
}

/// The transient entries on the active session.
fn transient_texts(state: &AppState) -> Vec<String> {
    state
        .active_session()
        .history()
        .iter()
        .filter_map(|e| match &e.kind {
            ChatEntryKind::Transient(text) => Some(text.clone()),
            _ => None,
        })
        .collect()
}

#[rstest::rstest]
#[test]
fn a_submit_on_a_decision_record_pushes_one_transient_line() {
    // Given a decision record.
    let mut state = decision_record_state();

    // When submitting.
    let _ =
        crate::intent::handle_submit_message(&mut state, &jinn_config::testutil::config_layer(""));

    // Then exactly one transient line was pushed, saying why.
    let lines = transient_texts(&state);
    assert_eq!(
        lines,
        vec!["This session is read-only. Fork from a message to continue it.".to_owned()]
    );
}

#[rstest::rstest]
#[test]
fn a_submit_on_a_decision_record_publishes_nothing() {
    // Given a decision record.
    let mut state = decision_record_state();

    // When submitting.
    let result =
        crate::intent::handle_submit_message(&mut state, &jinn_config::testutil::config_layer(""));

    // Then the result carries no message: no turn is started.
    assert!(result.messages.is_empty());
}

#[rstest::rstest]
#[test]
fn a_decision_record_leaves_no_user_entry_after_a_submit() {
    // Given a decision record with one `decide` entry.
    let mut state = decision_record_state();
    let before = state.active_session().history().len();

    // When submitting.
    let _ =
        crate::intent::handle_submit_message(&mut state, &jinn_config::testutil::config_layer(""));

    // Then the only entry added is the transient — no user entry.
    let entries: Vec<&ChatEntryKind> = state
        .active_session()
        .history()
        .iter()
        .map(|e| &e.kind)
        .collect();
    assert_eq!(entries.len(), before + 1);
    assert!(matches!(entries.last(), Some(ChatEntryKind::Transient(_))));
}

#[rstest::rstest]
#[test]
fn the_input_of_a_decision_record_draws_as_read_only() {
    // Given a decision record, rendered into a test backend whose cursor
    // sits at a sentinel position: a read-only draw never moves it.
    let state = decision_record_state();
    let mut terminal =
        ratatui::Terminal::new(ratatui::backend::TestBackend::new(40, 3)).expect("terminal");
    let sentinel = ratatui::layout::Position::new(39, 2);
    terminal.set_cursor_position(sentinel);
    let slices = jinn_slices::Slices::new();
    let overlay_views = jinn_slices::OverlayViews::<jinn_slices::RenderFacts>::new();
    let ctx = jinn_kernel::common::render_ctx::RenderCtx::new_with_default_config(
        &state,
        &slices,
        &overlay_views,
    );

    // When painting the input.
    terminal
        .draw(|frame| crate::element::paint(frame, frame.area(), &ctx))
        .expect("draw");

    // Then the buffer reads `read-only`, and the cursor was left
    // where it was: the read-only draw places none.
    let buffer = terminal.backend().buffer().clone();
    let text: String = (0..buffer.area.height)
        .map(|y| {
            (0..buffer.area.width)
                .map(|x| buffer[(x, y)].symbol())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert!(text.contains("read-only"), "buffer: {text}");
    assert_eq!(
        terminal.get_cursor_position().expect("cursor position"),
        sentinel
    );
}

#[rstest::rstest]
#[test]
fn a_submit_on_a_snapshot_pushes_the_fork_path_line() {
    // Given a transcript snapshot as the active session.
    let mut state = snapshot_state();

    // When submitting.
    let _ =
        crate::intent::handle_submit_message(&mut state, &jinn_config::testutil::config_layer(""));

    // Then exactly one transient line was pushed, naming the way forward.
    let lines = transient_texts(&state);
    assert_eq!(
        lines,
        vec!["This session is read-only. Fork from a message to continue it.".to_owned()]
    );
}

#[rstest::rstest]
#[test]
fn submit_validation_refuses_a_snapshot_as_read_only() {
    // Given a transcript snapshot as the active session.
    let state = snapshot_state();

    // When validating a submit.
    let result = crate::validator::validate_submit_message(&state);

    // Then it is refused as read-only, whatever the buffer holds.
    assert!(matches!(
        result,
        Err(crate::validator::SubmitMessageError::ReadOnly)
    ));
}

#[rstest::rstest]
#[test]
fn the_input_of_a_snapshot_draws_read_only() {
    // Given a transcript snapshot as the active session, rendered the way
    // the decision-record test renders one.
    let state = snapshot_state();
    let mut terminal =
        ratatui::Terminal::new(ratatui::backend::TestBackend::new(40, 3)).expect("terminal");
    let slices = jinn_slices::Slices::new();
    let overlay_views = jinn_slices::OverlayViews::<jinn_slices::RenderFacts>::new();
    let ctx = jinn_kernel::common::render_ctx::RenderCtx::new_with_default_config(
        &state,
        &slices,
        &overlay_views,
    );

    // When painting the input.
    terminal
        .draw(|frame| crate::element::paint(frame, frame.area(), &ctx))
        .expect("draw");

    // Then it is the read-only line, not a prompt.
    let buffer = terminal.backend().buffer().clone();
    let text: String = (0..buffer.area.height)
        .map(|y| {
            (0..buffer.area.width)
                .map(|x| buffer[(x, y)].symbol())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert!(text.contains("read-only"), "buffer: {text}");
}
