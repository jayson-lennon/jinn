//! A held box — one whose message a hook is deciding on — draws the
//! message dimmed with a marker, ignores editing and submit, and gives
//! escape to the hold's cancel.

#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    reason = "test code"
)]

use jinn_chat_input_msg::ChatInputBoxState;
use jinn_kernel::AppState;

/// An `AppState` whose active session can read and write its input box.
fn state_with_input(text: &str) -> AppState {
    let mut state = AppState::default_with_scope_focus();
    {
        let slices = jinn_slices::Slices::new();
        jinn_cell_catalog::register_all_cells(&slices);
        state.session.attach_slices(slices);
    }
    state.update_active_input(|input| input.insert_text(text));
    state
}

/// The buffer as one string per row.
fn rendered(terminal: &ratatui::Terminal<ratatui::backend::TestBackend>) -> String {
    let buffer = terminal.backend().buffer().clone();
    (0..buffer.area.height)
        .map(|y| {
            (0..buffer.area.width)
                .map(|x| buffer[(x, y)].symbol())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn paint(state: &AppState, terminal: &mut ratatui::Terminal<ratatui::backend::TestBackend>) {
    let slices = jinn_slices::Slices::new();
    let overlay_views = jinn_slices::OverlayViews::<jinn_slices::RenderFacts>::new();
    let ctx = jinn_kernel::common::render_ctx::RenderCtx::new_with_default_config(
        state,
        &slices,
        &overlay_views,
    );
    terminal
        .draw(|frame| crate::element::paint(frame, frame.area(), &ctx))
        .expect("draw");
}

#[rstest::rstest]
#[test]
fn a_held_box_draws_its_message_dimmed() {
    // Given a box holding "review this" for a hook, in input mode.
    let mut state = state_with_input("");
    state.update_active_input(|input| input.begin_hold("review this"));
    state.frontend.scope_push(jinn_slices::FocusScope::Input);
    let mut terminal =
        ratatui::Terminal::new(ratatui::backend::TestBackend::new(50, 3)).expect("terminal");

    // When painting the input.
    paint(&state, &mut terminal);

    // Then the message is there, dimmed.
    let text = rendered(&terminal);
    assert!(text.contains("review this"), "buffer: {text}");
    let buffer = terminal.backend().buffer();
    let first = (0..buffer.area.width)
        .find(|x| buffer[(*x, 0)].symbol() == "r")
        .expect("the message's first grapheme");
    assert!(
        buffer[(first, 0)]
            .modifier
            .contains(ratatui::style::Modifier::DIM)
    );
}

#[rstest::rstest]
#[test]
fn a_held_box_wears_the_marker_beside_its_badge() {
    // Given a held box: two rows of message over a one-row bottom border.
    let mut state = state_with_input("");
    state.update_active_input(|input| input.begin_hold("review this"));
    state.frontend.scope_push(jinn_slices::FocusScope::Input);
    let mut terminal =
        ratatui::Terminal::new(ratatui::backend::TestBackend::new(50, 3)).expect("terminal");

    // When painting the input.
    paint(&state, &mut terminal);

    // Then the marker sits on the border row, right after the badge, and
    // on no message row.
    let text = rendered(&terminal);
    let rows: Vec<&str> = text.split('\n').collect();
    assert_eq!(rows.len(), 3, "buffer: {text}");
    assert!(
        rows[2].contains("[HOOK]  hook running"),
        "border row: {:?}",
        rows[2]
    );
    assert!(
        !rows[..2].iter().any(|row| row.contains("hook running")),
        "message rows: {:?}",
        &rows[..2]
    );
}

#[rstest::rstest]
#[test]
fn a_held_box_reads_hook_in_its_badge() {
    // Given a held box.
    let mut state = state_with_input("");
    state.update_active_input(|input| input.begin_hold("review this"));
    state.frontend.scope_push(jinn_slices::FocusScope::Input);
    let mut terminal =
        ratatui::Terminal::new(ratatui::backend::TestBackend::new(50, 3)).expect("terminal");

    // When painting the input.
    paint(&state, &mut terminal);

    // Then the badge reads HOOK.
    let text = rendered(&terminal);
    assert!(text.contains("[HOOK]"), "buffer: {text}");
}

/// The default theme's colors, read back from a painted held box so the
/// test asserts the theme keys in use rather than hard-coded RGB.
fn held_badge_colors(
    terminal: &ratatui::Terminal<ratatui::backend::TestBackend>,
) -> (ratatui::style::Color, ratatui::style::Color) {
    let buffer = terminal.backend().buffer();
    let mut cells = (0..buffer.area.width).map(|x| buffer[(x, 2)].clone());
    let badge = cells
        .by_ref()
        .find(|cell| cell.symbol() == "H")
        .expect("the H of HOOK on the border row");
    let marker = cells
        .find(|cell| cell.symbol() == "h")
        .expect("the h of hook running on the border row");
    (badge.fg, marker.fg)
}

#[rstest::rstest]
#[test]
fn a_held_box_wears_hook_in_the_success_color() {
    // Given a held box.
    let mut state = state_with_input("");
    state.update_active_input(|input| input.begin_hold("review this"));
    state.frontend.scope_push(jinn_slices::FocusScope::Input);
    let mut terminal =
        ratatui::Terminal::new(ratatui::backend::TestBackend::new(50, 3)).expect("terminal");

    // When painting the input.
    paint(&state, &mut terminal);

    // Then HOOK is green: the theme's `success`.
    let (badge, _) = held_badge_colors(&terminal);
    assert_eq!(badge, state.frontend.theme.success);
}

#[rstest::rstest]
#[test]
fn a_held_box_wears_the_marker_in_the_streaming_color() {
    // Given a held box.
    let mut state = state_with_input("");
    state.update_active_input(|input| input.begin_hold("review this"));
    state.frontend.scope_push(jinn_slices::FocusScope::Input);
    let mut terminal =
        ratatui::Terminal::new(ratatui::backend::TestBackend::new(50, 3)).expect("terminal");

    // When painting the input.
    paint(&state, &mut terminal);

    // Then "hook running" is cyan: the theme's `streaming`.
    let (_, marker) = held_badge_colors(&terminal);
    assert_eq!(marker, state.frontend.theme.streaming);
}

#[rstest::rstest]
#[test]
fn a_held_box_places_no_cursor() {
    // Given a held box, rendered into a backend whose cursor sits at a
    // sentinel: a held draw never moves it.
    let mut state = state_with_input("");
    state.update_active_input(|input| input.begin_hold("review this"));
    state.frontend.scope_push(jinn_slices::FocusScope::Input);
    let mut terminal =
        ratatui::Terminal::new(ratatui::backend::TestBackend::new(50, 3)).expect("terminal");
    let sentinel = ratatui::layout::Position::new(49, 2);
    terminal.set_cursor_position(sentinel);

    // When painting the input.
    paint(&state, &mut terminal);

    // Then the cursor stayed at the sentinel.
    assert_eq!(
        terminal.get_cursor_position().expect("cursor position"),
        sentinel
    );
}

#[rstest::rstest]
#[test]
fn escape_on_a_held_box_publishes_the_cancel_and_keeps_the_draft() {
    // Given a held box.
    let mut state = state_with_input("");
    state.update_active_input(|input| input.begin_hold("review this"));
    state.frontend.scope_push(jinn_slices::FocusScope::Input);

    // When pressing escape.
    let result = crate::intent::handle_enter_normal_mode(
        &mut state,
        &jinn_config::testutil::config_layer(""),
    );

    // Then the cancel is published, and the box is still held with its
    // draft: the session actor restores the composer when it cancels.
    assert_eq!(result.message_names, vec!["CancelMessageHold"]);
    assert!(state.with_active_input(ChatInputBoxState::is_held, || false));
    assert_eq!(
        state.with_active_input(|i| i.text().to_owned(), String::new),
        "review this"
    );
}

/// Runs `action` on the box's attached rows, the way the handler does
/// when the key bound to it is pressed, with `bytes` as its payload.
fn press(state: &mut AppState, action: &str, bytes: &[u8]) -> jinn_kernel::protocol::IntentResult {
    let routes = jinn_slices::KeyRoutes::new();
    crate::routes::attach_all(&routes);
    let slices = jinn_slices::Slices::new();
    let config = jinn_config::testutil::config_layer("");
    let intent =
        jinn_kernel::protocol::KernelIntent::Dynamic(jinn_slices::DynamicIntent::with_bytes(
            jinn_chat_input_msg::chat_input_scope(),
            action,
            action,
            bytes.to_vec(),
        ));
    jinn_kernel::IntentHandler::handle(&intent, state, &slices, &routes, &config)
}

#[rstest::rstest]
#[test]
fn enter_on_a_held_box_publishes_nothing() {
    // Given a held box.
    let mut state = state_with_input("");
    state.update_active_input(|input| input.begin_hold("review this"));

    // When pressing enter.
    let result = press(&mut state, "submit-message", &[]);

    // Then nothing is published: no message is sent.
    assert!(result.messages.is_empty());
}

#[rstest::rstest]
#[test]
fn typing_into_a_held_box_changes_nothing() {
    // Given a held box.
    let mut state = state_with_input("");
    state.update_active_input(|input| input.begin_hold("review this"));

    // When pressing a character.
    let result = press(&mut state, crate::routes::INSERT_CHAR_ACTION, b"x");

    // Then the held text is unchanged.
    assert!(result.messages.is_empty());
    assert_eq!(
        state.with_active_input(|i| i.text().to_owned(), String::new),
        "review this"
    );
}

#[rstest::rstest]
#[test]
fn backspace_on_a_held_box_changes_nothing() {
    // Given a held box.
    let mut state = state_with_input("");
    state.update_active_input(|input| input.begin_hold("review this"));

    // When pressing backspace.
    let result = press(&mut state, "delete-backward", &[]);

    // Then the held text is unchanged.
    assert!(result.messages.is_empty());
    assert_eq!(
        state.with_active_input(|i| i.text().to_owned(), String::new),
        "review this"
    );
}

#[rstest::rstest]
#[test]
fn an_unheld_box_submits_as_before() {
    // Given a box that holds nothing, holding "hello" as a plain draft.
    let mut state = state_with_input("hello");

    // When pressing enter.
    let result = press(&mut state, "submit-message", &[]);

    // Then the message is published.
    assert!(result.message_names.contains(&"EnqueueUserMessage"));
}
