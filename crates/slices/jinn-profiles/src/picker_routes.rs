//! The profile picker's route rows and input hook.
//!
//! Every key the picker responds to is a [`RouteRow`] this slice attaches;
//! the kernel contributes no keybind, no scope variant, and no picker
//! identifier. The opener binds in the static `Normal` scope — a key that
//! opens the picker cannot live inside the scope it opens — and every other
//! key binds in the picker's own scope.
//!
//! The filter is an *input hook* rather than rows, because `RouteRow` has no
//! catch-all variant. Registering the hook makes the composition keymap
//! synthesize the printable-character catch-all and the editing keys for
//! this scope, which is why typing keeps working and why `<c-s>` and `<c-d>`
//! are modified keys: a bare `s` or `d` is a filter character.
//!
//! `<leader>sP` opens this picker. `<leader>sp` — lowercase — stays the
//! project picker's.

use std::sync::Arc;

use jinn_app_state::AppState;
use jinn_profiles_msg::{ProfilePickerState, profile_name_scope, profile_picker_scope};
use jinn_slices::KeyRoutes;
use jinn_slices::RouteId;
use jinn_slices::RouteResult as IntentResult;
use jinn_slices::cell::TypedCell;
use jinn_slices::route::{
    ActionCtx, ActionFn, BindSite, EditIntent, InputHook, RouteOutcome, RouteRow, ScopeEnterHook,
    ScopeSignal,
};

use crate::{apply, picker_actions, store};

/// The picker's cell — the single home for everything it shows.
pub type ProfilePickerCell = TypedCell<ProfilePickerState>;

/// The picker's rows as data: the keys it binds, in footer order.
///
/// The footer renders from this, and a test asserts every entry is a key the
/// picker actually binds — a footer advertising a dead key is a bug.
pub const PROFILE_PICKER_BINDINGS: &[(&str, &str)] = &[
    ("<enter>", "load"),
    ("<c-s>", "save session as profile"),
    ("<c-d>", "delete"),
    ("<esc>", "close"),
];

/// Every key the picker binds in its own scope, for the wiring test.
#[must_use]
pub fn bound_keys() -> Vec<&'static str> {
    PROFILE_PICKER_BINDINGS
        .iter()
        .map(|(key, _)| *key)
        .collect()
}

/// The kernel's application state behind an [`ActionCtx`].
///
/// When the state is not the kernel's (a test double), an action declines
/// rather than panicking.
fn app<'a>(ctx: &'a mut ActionCtx<'_>) -> Option<&'a mut AppState> {
    ctx.state.as_any_mut()?.downcast_mut::<AppState>()
}

/// Wraps a picker action in an [`ActionFn`], handing it the cell.
fn action<F>(cell: &ProfilePickerCell, f: F) -> ActionFn
where
    F: Fn(&mut ActionCtx<'_>, &ProfilePickerCell) -> IntentResult + Send + Sync + 'static,
{
    let cell = cell.clone();
    ActionFn::new(move |mut ctx| f(&mut ctx, &cell))
}

/// Builds an own-scope row bound to a slice action.
fn row(
    route_id: &'static str,
    key: &'static str,
    category: &'static str,
    display: &'static str,
    run: ActionFn,
) -> RouteRow {
    RouteRow {
        route_id: RouteId::new(route_id),
        scope: profile_picker_scope(),
        key,
        category,
        site: BindSite::OwnScope,
        feature: "profile",
        outcome: RouteOutcome::Action {
            action: route_id,
            display,
            run,
        },
    }
}

/// Attaches every row the profile picker owns.
pub fn attach_picker_rows(routes: &KeyRoutes, cell: &ProfilePickerCell) {
    routes.attach(RouteRow {
        route_id: RouteId::new("profile:open"),
        scope: profile_picker_scope(),
        key: "<leader>sP",
        category: "general",
        site: BindSite::StaticScopes(&["Normal"]),
        feature: "profile",
        outcome: RouteOutcome::Action {
            action: "open-profile-picker",
            display: "search session profiles",
            run: action(cell, open_picker),
        },
    });

    routes.attach(row(
        "load-highlighted-profile",
        "<enter>",
        "general",
        "load the highlighted profile onto this session and close",
        action(cell, load_profile),
    ));
    routes.attach(row(
        "save-session-as-profile",
        "<c-s>",
        "general",
        "save this session's settings as a profile",
        action(cell, begin_save),
    ));
    routes.attach(row(
        "delete-highlighted-profile",
        "<c-d>",
        "input",
        "delete the highlighted profile",
        action(cell, delete_profile),
    ));
    routes.attach(row(
        "cancel-profile-picker",
        "<esc>",
        "general",
        "close without changing this session",
        action(cell, cancel_picker),
    ));
    routes.attach(row(
        "new-session-from-profile-picker",
        "<c-n>",
        "general",
        "start a new session",
        action(cell, new_session),
    ));
    routes.attach(row(
        "clear-filter-or-leave-profile-picker",
        "<c-c>",
        "general",
        "clear the filter, or close when already empty",
        action(cell, clear_filter_or_leave),
    ));

    attach_navigation_rows(routes, cell);
}

/// Attaches the four list-navigation rows.
///
/// They cannot be `StaticIntent` rows: composition's `static_intent` table
/// knows only shared-chrome route ids, none of them picker intents, and a
/// row naming an unknown id is silently dropped with a warning.
fn attach_navigation_rows(routes: &KeyRoutes, cell: &ProfilePickerCell) {
    for (name, key, display, step) in [
        ("move-profile-picker-up", "<up>", "move up", Nav::Up),
        ("move-profile-picker-down", "<down>", "move down", Nav::Down),
        ("page-profile-picker-up", "<pgup>", "page up", Nav::PageUp),
        (
            "page-profile-picker-down",
            "<pgdn>",
            "page down",
            Nav::PageDown,
        ),
    ] {
        routes.attach(row(
            name,
            key,
            "navigation",
            display,
            action(cell, move |_ctx, cell| {
                cell.update(|picker| {
                    let viewport = picker.results_viewport;
                    match step {
                        Nav::Up => picker.selection.move_up(viewport),
                        Nav::Down => picker.selection.move_down(viewport),
                        Nav::PageUp => picker.selection.page_up(viewport),
                        Nav::PageDown => picker.selection.page_down(viewport),
                    }
                });
                IntentResult::empty()
            }),
        ));
    }
}

/// Which list-navigation key was pressed.
#[derive(Debug, Clone, Copy)]
enum Nav {
    /// `<up>` — one row.
    Up,
    /// `<down>` — one row.
    Down,
    /// `<pgup>` — half the visible window.
    PageUp,
    /// `<pgdn>` — half the visible window.
    PageDown,
}

/// Registers the picker's filter editing hook.
pub fn register_input_hook(routes: &KeyRoutes, cell: &ProfilePickerCell) {
    let owned = cell.clone();
    let hook: InputHook = Arc::new(move |intent: &EditIntent| {
        owned.update(|picker| match intent {
            EditIntent::InsertChar(ch) => picker.selection.insert_char(*ch),
            EditIntent::DeleteBackward | EditIntent::DeleteForward => picker.selection.backspace(),
            EditIntent::CursorLeft => picker.selection.move_cursor_left(),
            EditIntent::CursorRight => picker.selection.move_cursor_right(),
            // The filter is a single-line box: home/end have no meaning here.
            EditIntent::CursorHome | EditIntent::CursorEnd => {}
            EditIntent::Paste(text) => picker.selection.insert_text(text),
        });
        Some(IntentResult::empty())
    });
    routes.register_input_hook(&profile_picker_scope(), hook);
}

/// Registers the picker's scope-enter hook: the one place its rows are
/// built.
///
/// The saved profiles are read from `jinn.toml` here, on every open, so a
/// hand edit shows at the next `<leader>sP` without a restart. A document
/// that cannot be parsed opens an empty picker and says so in the session's
/// log — an empty list and an unreadable one look identical otherwise.
pub fn register_enter_hook(routes: &KeyRoutes, cell: &ProfilePickerCell) {
    let owned = cell.clone();
    let hook: ScopeEnterHook = Arc::new(move |mut ctx: ActionCtx<'_>| {
        let theme = app(&mut ctx).map_or_else(jinn_theme::default_theme, |state| {
            state.frontend.theme.clone()
        });
        let entries = store::read(ctx.config);
        let unreadable = entries.is_none();
        owned.update(|picker| picker_actions::open(picker, entries.as_deref(), &theme));
        if unreadable {
            ctx.state.push_session_error(store::unreadable_message());
        }
    });
    routes.register_scope_enter_hook(&profile_picker_scope(), hook);
}

// ── Actions ─────────────────────────────────────────────────────────────

/// `<enter>`: load the highlighted profile onto the active session.
///
/// The entry is re-read from the live document rather than carried in the
/// cell: the cell holds a display row, and loading from a summary would be
/// loading from a rendering. An empty picker is a no-op.
fn load_profile(ctx: &mut ActionCtx<'_>, cell: &ProfilePickerCell) -> IntentResult {
    let Some(name) = cell.read().highlighted_name() else {
        return IntentResult::empty();
    };
    let Some(entries) = store::read(ctx.config) else {
        return unreadable(ctx);
    };
    let Some(entry) = entries.into_iter().find(|entry| entry.name == name) else {
        return IntentResult::empty();
    };
    let Some(state) = app(ctx) else {
        return IntentResult::empty();
    };
    match apply::apply_to_active(state, &entry) {
        Ok(result) => result.with_scope_signal(ScopeSignal::PopIf(profile_picker_scope())),
        Err(_) => IntentResult::empty(),
    }
}

/// `<c-s>`: open the name popup over an empty name.
///
/// A session with no model has nothing usable to save. The popup still
/// opens, so the reason is on the surface the user is looking at rather than
/// in a log behind it.
fn begin_save(ctx: &mut ActionCtx<'_>, cell: &ProfilePickerCell) -> IntentResult {
    let Some(state) = app(ctx) else {
        return IntentResult::empty();
    };
    let refusal = crate::capture::refusal_for(state).map(str::to_owned);
    cell.update(|picker| {
        picker.name_input = jinn_slices::LineInput::new();
        picker.refusal = refusal;
    });
    IntentResult::empty().with_scope_signal(ScopeSignal::Push(profile_name_scope()))
}

/// `<c-d>`: delete the highlighted profile.
///
/// The picker's own list, minus the profile, is what gets written, and it
/// becomes the picker's rows afterwards, so the profile is seen to go
/// without reading the document again.
fn delete_profile(ctx: &mut ActionCtx<'_>, cell: &ProfilePickerCell) -> IntentResult {
    let Some(name) = cell.read().highlighted_name() else {
        return IntentResult::empty();
    };
    let Some(carried) = cell.read().list_without(&name) else {
        return unreadable(ctx);
    };
    match store::delete(ctx.config, &carried) {
        Ok(()) => {
            cell.update(|picker| picker_actions::reload(picker, carried));
            IntentResult::empty()
        }
        Err(_) => write_failed(ctx, &store::WriteFailure::Unwritable),
    }
}

/// `<esc>`: close without changing anything.
fn cancel_picker(_ctx: &mut ActionCtx<'_>, _cell: &ProfilePickerCell) -> IntentResult {
    IntentResult::empty().with_scope_signal(ScopeSignal::PopIf(profile_picker_scope()))
}

/// Starts a new session, as the key does from any picker.
fn new_session(ctx: &mut ActionCtx<'_>, _cell: &ProfilePickerCell) -> IntentResult {
    let config = ctx.config;
    let Some(state) = app(ctx) else {
        return IntentResult::empty();
    };
    jinn_app_state::session_creation::intent::handle_session_new(state, config)
}

/// Clears a non-empty filter, or closes the picker when the filter is empty.
fn clear_filter_or_leave(ctx: &mut ActionCtx<'_>, cell: &ProfilePickerCell) -> IntentResult {
    let leave = cell.update(|picker| {
        if picker_actions::filter_is_empty(picker) {
            true
        } else {
            picker.selection.clear_filter();
            false
        }
    });
    if leave {
        return cancel_picker(ctx, cell);
    }
    IntentResult::empty()
}

/// The opener: request the transition, nothing else.
///
/// The scope-enter hook reads the document and builds the rows, so every
/// opener lands on the same fresh menu.
fn open_picker(_ctx: &mut ActionCtx<'_>, _cell: &ProfilePickerCell) -> IntentResult {
    IntentResult::empty().with_scope_signal(ScopeSignal::Push(profile_picker_scope()))
}

/// Reports an unreadable profile list in the session's log.
fn unreadable(ctx: &mut ActionCtx<'_>) -> IntentResult {
    ctx.state.push_session_error(store::unreadable_message());
    IntentResult::empty()
}

/// Reports a failed write in the session's log.
fn write_failed(ctx: &mut ActionCtx<'_>, failure: &store::WriteFailure) -> IntentResult {
    ctx.state.push_session_error(failure.message());
    IntentResult::empty()
}
