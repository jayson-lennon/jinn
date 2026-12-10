//! The name popup — the input-capturing scope behind `<c-s>`.
//!
//! The session-rename shape: a centered overlay rendering the in-progress
//! name from the picker cell, an input hook that serves the editing intents
//! while the popup's scope is focused, and three rows (`<enter>` confirm,
//! `<esc>` cancel, `<c-c>` clear-or-leave). A fourth line under the input is
//! the status line, where a refusal or a failed write is said.
//!
//! The popup's state lives on the picker cell ([`ProfilePickerState`]'s
//! `name_input`) rather than a second cell: the popup is the picker's own
//! affordance, and one cell per surface keeps the render path
//! single-registry.
//!
//! `<enter>` writes the profile to `jinn.toml` right here. A route action is
//! synchronous and the configuration layer is in reach, so the save needs no
//! actor — the same path the project-add popup and the bot properties popup
//! take. The write either lands whole or changes nothing.

use std::sync::Arc;

use jinn_app_state::AppState;
use jinn_profiles_msg::{ProfilePickerState, profile_name_scope, profile_picker_slot};
use jinn_slices::RenderFacts;
use jinn_slices::RouteId;
use jinn_slices::RouteResult as IntentResult;
use jinn_slices::ScopeSignal;
use jinn_slices::cell::TypedCell;
use jinn_slices::route::{
    ActionCtx, ActionFn, BindSite, EditIntent, InputHook, RouteOutcome, RouteRow,
};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph};

use crate::{capture, picker_actions, store};

/// Horizontal padding fraction for the name popup (20% each side) — the
/// session-rename geometry.
const POPUP_H_PAD_FRAC: f32 = 0.20;
/// Minimum popup width in cells.
const POPUP_MIN_WIDTH: u16 = 30;

/// Computes the centered name popup rectangle: the session-rename geometry
/// with one more row for the status line.
#[must_use]
pub fn name_popup_rect(area: Rect) -> Rect {
    let popup_width = ((f32::from(area.width) * (1.0 - 2.0 * POPUP_H_PAD_FRAC)).ceil() as u16)
        .max(POPUP_MIN_WIDTH)
        .min(area.width);
    // border(2) + input(1) + status(1)
    let popup_height = 4u16.min(area.height);

    #[expect(clippy::integer_division, reason = "cell positions are integers")]
    let popup_x = area.width.saturating_sub(popup_width) / 2;
    #[expect(clippy::integer_division, reason = "cell positions are integers")]
    let popup_y = area.height.saturating_sub(popup_height) / 3;

    Rect::new(popup_x, popup_y, popup_width, popup_height)
}

/// The overlay-rect function registered on the slice host.
#[must_use]
pub fn name_overlay_rect(area: &Rect) -> Option<Rect> {
    Some(name_popup_rect(*area))
}

/// The status line under the input: a refusal or a failed write in the
/// error color, a hint to type a name otherwise.
///
/// A pure function of the popup's state, so the render pass and the tests
/// build the same line.
#[must_use]
pub fn status_line(state: &ProfilePickerState, theme: &jinn_theme::Theme) -> Line<'static> {
    match &state.refusal {
        Some(reason) => Line::from(Span::styled(
            reason.clone(),
            Style::default().fg(theme.error_text),
        )),
        None => Line::from(Span::styled(
            "type a name for this session's settings",
            Style::default().fg(theme.muted_text),
        )),
    }
}

/// The overlay view: draws the name popup into `area`, reading the edit
/// state from the picker cell.
pub fn render_name_overlay(frame: &mut Frame<'_>, area: Rect, ctx: &RenderFacts) {
    let Some(cell) = ctx
        .slices
        .reader::<ProfilePickerState>(&profile_picker_slot())
    else {
        return;
    };
    let state = cell.read();
    draw(
        frame,
        area,
        &state.name_input.input,
        state.name_input.cursor_pos,
        status_line(&state, &ctx.theme),
        &ctx.theme,
    );
}

/// Draws the popup chrome, the input line, and the status line.
fn draw(
    frame: &mut Frame<'_>,
    popup_area: Rect,
    input_text: &str,
    input_cursor: usize,
    status: Line<'_>,
    theme: &jinn_theme::Theme,
) {
    let title = Line::from(Span::styled(
        " Save profile ",
        Style::default().fg(theme.popup_title),
    ));
    let block = Block::default()
        .title(title)
        .borders(Borders::ALL)
        .border_style(Style::default().fg(theme.border_unfocused));

    frame.render_widget(Clear, popup_area);
    frame.render_widget(block, popup_area);

    let inner = Rect {
        x: popup_area.x + 1,
        y: popup_area.y + 1,
        width: popup_area.width.saturating_sub(2),
        height: popup_area.height.saturating_sub(2),
    };
    if inner.width == 0 || inner.height == 0 {
        return;
    }

    let prefix = Span::styled("> ", Style::default().fg(theme.focus_accent));
    let input_line = Line::from(vec![prefix, Span::raw(input_text)]);
    frame.render_widget(
        Paragraph::new(input_line),
        Rect::new(inner.x, inner.y, inner.width, 1),
    );

    let grapheme_count = {
        use unicode_segmentation::UnicodeSegmentation as _;
        input_text
            .get(..input_cursor)
            .map_or(0, |s| s.graphemes(true).count())
    };
    let cursor_x = (2u16 + grapheme_count as u16).min(inner.width.saturating_sub(1));
    frame.set_cursor_position((inner.x.saturating_add(cursor_x), inner.y));

    if inner.height >= 2 {
        frame.render_widget(
            Paragraph::new(status),
            Rect::new(inner.x, inner.y + 1, inner.width, 1),
        );
    }
}

/// Attaches the name popup's rows and its input hook, on its own scope.
pub fn attach_name_rows(routes: &jinn_slices::KeyRoutes, picker: &TypedCell<ProfilePickerState>) {
    let cell = picker.clone();
    routes.attach(RouteRow {
        route_id: RouteId::new("profile-name-confirm"),
        scope: profile_name_scope(),
        key: "<enter>",
        category: "input",
        site: BindSite::OwnScope,
        feature: "profile",
        outcome: RouteOutcome::Action {
            action: "profile-name-confirm",
            display: "save the profile under this name",
            run: ActionFn::new(move |ctx| confirm_save(ctx, &cell)),
        },
    });

    let cell = picker.clone();
    routes.attach(RouteRow {
        route_id: RouteId::new("profile-name-cancel"),
        scope: profile_name_scope(),
        key: "<esc>",
        category: "general",
        site: BindSite::OwnScope,
        feature: "profile",
        outcome: RouteOutcome::Action {
            action: "profile-name-cancel",
            display: "close without saving",
            run: ActionFn::new(move |_ctx| cancel(&cell)),
        },
    });

    let cell = picker.clone();
    routes.attach(RouteRow {
        route_id: RouteId::new("profile-name-clear-or-leave"),
        scope: profile_name_scope(),
        key: "<c-c>",
        category: "input",
        site: BindSite::OwnScope,
        feature: "profile",
        outcome: RouteOutcome::Action {
            action: "profile-name-clear-or-leave",
            display: "clear the name, or leave when already empty",
            run: ActionFn::new(move |_ctx| clear_or_leave(&cell)),
        },
    });

    // The popup's input hook: the editing intents write the popup's
    // LineInput while its scope is focused. An edit also clears a refusal —
    // it was about the name as it stood.
    let hook_cell = picker.clone();
    let hook: InputHook = Arc::new(move |intent: &EditIntent| {
        hook_cell.update(|state| {
            match intent {
                EditIntent::InsertChar(ch) => state.name_input.insert_char(*ch),
                EditIntent::DeleteBackward => state.name_input.delete(),
                EditIntent::DeleteForward => state.name_input.delete_forward(),
                EditIntent::CursorLeft => state.name_input.cursor_left(),
                EditIntent::CursorRight => state.name_input.cursor_right(),
                EditIntent::CursorHome => state.name_input.cursor_home(),
                EditIntent::CursorEnd => state.name_input.cursor_end(),
                EditIntent::Paste(text) => state.name_input.paste(text),
            }
            // A no-model refusal is about the session, not the name: editing
            // the name does not fix it, so the sentence stays.
            if state.refusal.as_deref() != Some(capture::CaptureRefusal::NoModel.message()) {
                state.refusal = None;
            }
        });
        Some(IntentResult::empty())
    });
    routes.register_input_hook(&profile_name_scope(), hook);
}

// ── Actions ─────────────────────────────────────────────────────────────

/// The kernel's application state behind an [`ActionCtx`].
fn app<'a>(ctx: &'a mut ActionCtx<'_>) -> Option<&'a mut AppState> {
    ctx.state.as_any_mut()?.downcast_mut::<AppState>()
}

/// `<enter>`: save the active session's settings under the typed name.
///
/// The profile is built from the session in memory and written beside the
/// profiles the picker already loaded, with an entry of the same name
/// replaced in place. Nothing is read from `jinn.toml` here.
///
/// A blank name is refused silently — no partial write, nothing on the
/// status line; the hint to type a name is already there. A session with no
/// model keeps its refusal: the popup stays open and says why. A failed
/// write leaves the popup open with the failure on the status line.
fn confirm_save(mut ctx: ActionCtx<'_>, cell: &TypedCell<ProfilePickerState>) -> IntentResult {
    let name = cell.read().name_input.input.trim().to_owned();
    if name.is_empty() {
        return IntentResult::empty();
    }
    let Some(state) = app(&mut ctx) else {
        return IntentResult::empty();
    };
    if let Some(reason) = capture::refusal_for(state) {
        cell.update(|picker| picker.refusal = Some(reason.to_owned()));
        return IntentResult::empty();
    }
    let entry = {
        let source = capture::snapshot_source(state);
        match capture::capture(&source) {
            Ok(entry) => jinn_preferences_config::schemas::ProfileEntryConfig { name, ..entry },
            Err(_) => return refuse(cell, capture::CaptureRefusal::NoModel.message()),
        }
    };
    // The picker's list, with the new profile added or its namesake
    // replaced, is what gets written. A picker that could not read the
    // list has nothing to carry the other profiles through, so it refuses.
    let Some(carried) = cell.read().list_with_saved(entry) else {
        return refuse(cell, store::WriteFailure::Unreadable.message());
    };
    match store::save(ctx.config, &carried) {
        Ok(()) => {}
        Err(failure) => return refuse(cell, failure.message()),
    }
    // The rows follow from the list that was just written, so the new
    // profile is a row the moment the popup closes.
    cell.update(|picker| {
        picker_actions::reload(picker, carried);
        picker.name_input = jinn_slices::LineInput::new();
        picker.refusal = None;
    });
    IntentResult::empty().with_scope_signal(ScopeSignal::PopIf(profile_name_scope()))
}

/// Puts `reason` on the status line and keeps the popup open.
fn refuse(cell: &TypedCell<ProfilePickerState>, reason: &str) -> IntentResult {
    cell.update(|picker| picker.refusal = Some(reason.to_owned()));
    IntentResult::empty()
}

/// `<esc>`: close the popup, discarding the name.
fn cancel(cell: &TypedCell<ProfilePickerState>) -> IntentResult {
    cell.update(|picker| {
        picker.name_input = jinn_slices::LineInput::new();
        picker.refusal = None;
    });
    IntentResult::empty().with_scope_signal(ScopeSignal::PopIf(profile_name_scope()))
}

/// `<c-c>`: clear a non-empty name, or close the popup when it is empty.
fn clear_or_leave(cell: &TypedCell<ProfilePickerState>) -> IntentResult {
    let empty = cell.read().name_input.input.is_empty();
    if empty {
        return cancel(cell);
    }
    cell.update(|picker| picker.name_input = jinn_slices::LineInput::new());
    IntentResult::empty()
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::panic, reason = "test code")]

    use jinn_profiles_msg::ProfilePickerState;
    use jinn_theme::default_theme;
    use ratatui::layout::Rect;

    use super::{name_overlay_rect, name_popup_rect, status_line};

    /// The session-rename popup's rect, as the sidebar slice computes it.
    fn session_rename_rect(area: Rect) -> Rect {
        let width = ((f32::from(area.width) * 0.6).ceil() as u16)
            .max(30)
            .min(area.width);
        let height = 3u16.min(area.height);
        Rect::new(
            area.width.saturating_sub(width) / 2,
            area.height.saturating_sub(height) / 3,
            width,
            height,
        )
    }

    #[rstest::rstest]
    fn the_popup_sits_centered_within_the_area() {
        // Given a wide area.
        let area = Rect::new(0, 0, 100, 30);

        // When the popup rect is computed.
        let popup = name_popup_rect(area);

        // Then its margins differ by at most one cell, as the session-rename
        // popup's do.
        let left = popup.x;
        let right = area.width - popup.x - popup.width;
        assert!(left.abs_diff(right) <= 1, "left {left}, right {right}");
    }

    #[rstest::rstest]
    fn the_popup_uses_the_session_rename_width_and_horizontal_position() {
        // Given an area.
        let area = Rect::new(0, 0, 100, 30);

        // When the popup rect and the session-rename rect are computed.
        let popup = name_popup_rect(area);
        let rename = session_rename_rect(area);

        // Then they share the session-rename width and horizontal position.
        assert_eq!((popup.x, popup.width), (rename.x, rename.width));
    }

    #[rstest::rstest]
    fn the_popup_is_one_row_taller_than_the_session_rename_popup() {
        // Given an area.
        let area = Rect::new(0, 0, 100, 30);

        // When the popup rect and the session-rename rect are computed.
        let popup = name_popup_rect(area);
        let rename = session_rename_rect(area);

        // Then the popup is exactly one row taller: the status line's.
        assert_eq!(popup.height, rename.height + 1);
    }

    #[rstest::rstest]
    fn the_popup_is_four_rows_tall() {
        // Given a tall area.
        let area = Rect::new(0, 0, 100, 30);

        // When the popup rect is computed.
        let popup = name_popup_rect(area);

        // Then it is four rows: border, input, status, border.
        assert_eq!(popup.height, 4);
    }

    #[rstest::rstest]
    fn the_overlay_rect_function_yields_the_same_rect() {
        // Given an area.
        let area = Rect::new(0, 0, 80, 24);

        // When the registered overlay function is called.
        let popup = name_overlay_rect(&area);

        // Then it yields the popup rect.
        assert_eq!(popup, Some(name_popup_rect(area)));
    }

    #[rstest::rstest]
    fn an_empty_name_shows_the_type_a_name_hint() {
        // Given a popup with no refusal.
        let state = ProfilePickerState::default();

        // When the status line is built.
        let line = status_line(&state, &default_theme());

        // Then it is the hint.
        assert_eq!(line.to_string(), "type a name for this session's settings");
    }

    #[rstest::rstest]
    fn a_refusal_shows_on_the_status_line() {
        // Given a popup carrying a refusal.
        let state = ProfilePickerState {
            refusal: Some("no model".to_owned()),
            ..ProfilePickerState::default()
        };

        // When the status line is built.
        let line = status_line(&state, &default_theme());

        // Then it is the refusal's sentence.
        assert_eq!(line.to_string(), "no model");
    }

    #[rstest::rstest]
    fn the_refusal_is_drawn_in_the_error_color() {
        // Given a popup carrying a refusal.
        let state = ProfilePickerState {
            refusal: Some("no model".to_owned()),
            ..ProfilePickerState::default()
        };
        let theme = default_theme();

        // When the status line is built.
        let line = status_line(&state, &theme);

        // Then its span is the error color.
        let Some(span) = line.spans.first() else {
            panic!("the status line has a span");
        };
        assert_eq!(span.style.fg, Some(theme.error_text));
    }

    #[rstest::rstest]
    fn the_hint_is_drawn_in_the_muted_color() {
        // Given a popup with no refusal.
        let state = ProfilePickerState::default();
        let theme = default_theme();

        // When the status line is built.
        let line = status_line(&state, &theme);

        // Then its span is the muted color.
        let Some(span) = line.spans.first() else {
            panic!("the status line has a span");
        };
        assert_eq!(span.style.fg, Some(theme.muted_text));
    }
}
