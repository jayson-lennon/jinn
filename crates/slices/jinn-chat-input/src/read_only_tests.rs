//! A read-only session — a decision record or a transcript snapshot — refuses
//! a submit with a transient line, refuses to enter insert mode with a status
//! hint, takes nothing into its draft, and draws as a record rather than a
//! prompt.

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
use jinn_slices::FocusScope;
use jinn_slices::route::ActionCtx;
use jinn_status_bar_msg::{StatusBarState, status_bar_slot};

/// The active session as a decision record: automated, its first entry a
/// `decide` tool call.
fn decision_record_state() -> AppState {
    let mut state = AppState::default_with_scope_focus();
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
    let mut state = AppState::default_with_scope_focus();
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

/// The active session as a `/run` node: automated, like a decision record,
/// but its first tool call is something else, so it stays typeable.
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

/// A registry carrying the status-bar cell, which a route row resolves
/// through the `ActionCtx` it is handed.
type Registry = jinn_slices::Slices;

/// Registers a status-bar cell on a fresh registry.
fn registry_with_status_bar() -> Registry {
    let slices = jinn_slices::Slices::new();
    let _cell = slices.register(status_bar_slot(), StatusBarState::default());
    slices
}

/// Dispatches the box's `enter-insert-mode` row — the one row `i` and
/// `<c-j>` both bind — the way the kernel dispatches any route row.
fn press_enter_insert(state: &mut AppState, slices: &Registry) -> jinn_slices::RouteResult {
    let routes = jinn_slices::KeyRoutes::new();
    crate::routes::attach_enter_insert_row(&routes);
    routes
        .action_for(
            &jinn_slices::DynamicIntent::new(
                jinn_chat_input_msg::chat_input_scope(),
                "enter-insert-mode",
                "type a message",
            ),
            ActionCtx {
                state,
                slices,
                config: jinn_config::empty_config_layer(),
                key_bytes: Vec::new(),
            },
        )
        .unwrap_or_else(|| panic!("the box binds an enter-insert-mode row"))
}

/// The hint the status bar on `slices` is showing, if any.
fn status_hint(slices: &Registry) -> Option<String> {
    slices
        .reader::<StatusBarState>(&status_bar_slot())?
        .read()
        .hint
        .clone()
}

#[rstest::rstest]
#[test]
fn i_on_a_read_only_session_stays_in_normal_mode() {
    // Given a decision record, viewed in normal mode.
    let mut state = decision_record_state();
    state.frontend.scope_swap_base(FocusScope::Normal);
    let slices = registry_with_status_bar();

    // When pressing the key that enters insert mode.
    press_enter_insert(&mut state, &slices);

    // Then the terminal is still in normal mode.
    assert_eq!(state.frontend.scope(), FocusScope::Normal);
}

#[rstest::rstest]
#[test]
fn i_on_a_read_only_session_shows_a_hint() {
    // Given a decision record, viewed in normal mode.
    let mut state = decision_record_state();
    state.frontend.scope_swap_base(FocusScope::Normal);
    let slices = registry_with_status_bar();

    // When pressing the key that enters insert mode.
    press_enter_insert(&mut state, &slices);

    // Then the status bar carries a hint naming the session read-only.
    let hint = status_hint(&slices);
    assert!(
        hint.as_deref()
            .is_some_and(|hint| hint.contains("read-only")),
        "the hint should name the session read-only, got {hint:?}"
    );
}

#[rstest::rstest]
#[test]
fn i_on_a_read_only_session_publishes_nothing() {
    // Given a decision record, viewed in normal mode.
    let mut state = decision_record_state();
    state.frontend.scope_swap_base(FocusScope::Normal);
    let slices = registry_with_status_bar();

    // When pressing the key that enters insert mode.
    let result = press_enter_insert(&mut state, &slices);

    // Then no message rides the result: nothing is dispatched.
    assert!(result.messages.is_empty());
}

#[rstest::rstest]
#[test]
fn i_on_a_typeable_session_still_enters_insert_mode() {
    // Given a `/run` node — automated, but not a record — in normal mode.
    let mut state = run_node_state();
    state.frontend.scope_swap_base(FocusScope::Normal);
    let slices = registry_with_status_bar();

    // When pressing the key that enters insert mode.
    press_enter_insert(&mut state, &slices);

    // Then insert mode is entered, exactly as on any other session.
    assert_eq!(state.frontend.scope(), FocusScope::Input);
}

#[rstest::rstest]
#[test]
fn i_on_a_typeable_session_shows_no_hint() {
    // Given a `/run` node in normal mode.
    let mut state = run_node_state();
    state.frontend.scope_swap_base(FocusScope::Normal);
    let slices = registry_with_status_bar();

    // When pressing the key that enters insert mode.
    press_enter_insert(&mut state, &slices);

    // Then no hint was raised: the press succeeded.
    assert_eq!(status_hint(&slices), None);
}

#[rstest::rstest]
#[test]
fn a_paste_leaves_a_read_only_sessions_draft_empty() {
    // Given a decision record with an empty draft.
    let mut state = decision_record_state();

    // When pasting text into the box.
    let _ = crate::intent::handle_paste_text("pasted text", &mut state);

    // Then the draft is still empty.
    let draft = state.with_active_input(|input| input.text().to_owned(), String::new);
    assert_eq!(draft, "");
}

#[rstest::rstest]
#[test]
fn a_typed_character_leaves_a_read_only_sessions_draft_empty() {
    // Given a decision record with an empty draft.
    let mut state = decision_record_state();

    // When a character reaches the box's insert handler.
    let _ = crate::intent::handle_insert_char('x', &mut state);

    // Then the draft is still empty.
    let draft = state.with_active_input(|input| input.text().to_owned(), String::new);
    assert_eq!(draft, "");
}
