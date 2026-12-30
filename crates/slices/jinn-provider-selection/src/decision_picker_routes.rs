// Copyright (C) 2026 Jayson Lennon
//
// This program is free software: you can redistribute it and/or modify
// it under the terms of the GNU Affero General Public License as
// published by the Free Software Foundation, either version 3 of the
// License, or (at your option) any later version.
//
// This program is distributed in the hope that it will be useful,
// but WITHOUT ANY WARRANTY; without even the implied warranty of
// MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the
// GNU Affero General Public License for more details.
//
// You should have received a copy of the GNU Affero General Public License
// along with this program.  If not, see <https://www.gnu.org/licenses/>.

//! The decision-model picker's route rows and input hook.
//!
//! Every key the decision-model picker responds to is a [`RouteRow`] this
//! slice attaches itself, mirroring the reasoning picker's: the kernel
//! contributes no keybind, no scope variant, and no picker identifier.
//!
//! The opener binds in the `Normal` static scope rather than the picker's
//! own: a key that opens the picker cannot live inside the scope it opens.

use std::sync::Arc;

use jinn_kernel::ChatEntry;
use jinn_model_market_msg::RefreshScoresForce;
use jinn_preferences_config::protocol::app_state_command::{AppStateUpdate, UpdateAppState};
use jinn_provider_selection_msg::decision::DecisionPickerState;
use jinn_provider_selection_msg::decision::decision_picker_scope;
use jinn_provider_selection_msg::provider_state_slot;
use jinn_provider_selection_msg::{ForceRefreshCatalog, ProviderCell};
use jinn_session_msg::MarkSessionInteracted;
use jinn_slices::KeyRoutes;
use jinn_slices::RouteId;
use jinn_slices::RouteResult as IntentResult;
use jinn_slices::cell::TypedCell;
use jinn_slices::route::{
    ActionCtx, ActionFn, BindSite, EditIntent, InputHook, RouteOutcome, RouteRow, ScopeSignal,
};

use crate::decision_picker_actions;

/// The picker's cell — the single home for everything it shows.
type DecisionPickerCell = TypedCell<DecisionPickerState>;

/// The picker's rows as data: the keys it binds, in footer order.
///
/// The footer renders from this, and a test asserts every entry is a key the
/// picker actually binds — a footer advertising a dead key is a bug.
pub const DECISION_PICKER_BINDINGS: &[(&str, &str)] = &[
    ("<c-r>", "refresh"),
    ("<enter>", "session"),
    ("<c-enter>", "seed+session"),
    ("<esc>", "cancel"),
];

/// The kernel's application state behind an [`ActionCtx`].
///
/// The open and confirm actions must change app state, so they downcast.
/// When the state is not the kernel's (a test double), the caller gets
/// `None` and the action declines rather than panicking.
fn app<'a>(ctx: &'a mut ActionCtx<'_>) -> Option<&'a mut jinn_kernel::AppState> {
    ctx.state
        .as_any_mut()?
        .downcast_mut::<jinn_kernel::AppState>()
}

/// Wraps a picker action in an [`ActionFn`], handing it both the dispatch
/// context and the cell.
fn action<F>(cell: &DecisionPickerCell, f: F) -> ActionFn
where
    F: Fn(&mut ActionCtx<'_>, &DecisionPickerCell) -> IntentResult + Send + Sync + 'static,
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
        scope: decision_picker_scope(),
        key,
        category,
        site: BindSite::OwnScope,
        feature: "provider-selection",
        outcome: RouteOutcome::Action {
            action: route_id,
            display,
            run,
        },
    }
}

/// Attaches every row the decision-model picker owns.
///
/// The opener binds in the `Normal` static scope rather than the picker's own:
/// a key that opens the picker cannot live inside the scope it opens.
pub fn attach_decision_picker_rows(routes: &KeyRoutes, cell: &DecisionPickerCell) {
    routes.attach(RouteRow {
        route_id: RouteId::new("decision:open"),
        scope: decision_picker_scope(),
        key: "<leader>sd",
        category: "general",
        site: BindSite::StaticScopes(&["Normal"]),
        feature: "provider-selection",
        outcome: RouteOutcome::Action {
            action: "open-decision-picker",
            display: "search decision model",
            run: action(cell, open_decision_picker),
        },
    });

    routes.attach(row(
        "confirm-decision-picker",
        "<enter>",
        "general",
        "set this session's decision model to the highlighted one and close",
        action(cell, |ctx, cell| confirm_decision(ctx, cell, false)),
    ));
    routes.attach(row(
        "seed-and-session-decision-picker",
        "<c-enter>",
        "general",
        "set this session's decision model to the highlighted one and seed it for new sessions",
        action(cell, |ctx, cell| confirm_decision(ctx, cell, true)),
    ));
    routes.attach(row(
        "refresh-decision-picker",
        "<c-r>",
        "general",
        "refresh the model cache from OpenRouter",
        action(cell, refresh_models),
    ));
    routes.attach(row(
        "cancel-decision-picker",
        "<esc>",
        "general",
        "close without changing the picked decision model",
        action(cell, cancel_decision_picker),
    ));
    routes.attach(row(
        "clear-filter-or-leave-decision-picker",
        "<c-c>",
        "general",
        "clear the filter, or close when already empty",
        action(cell, clear_filter_or_leave),
    ));

    attach_navigation_rows(routes, cell);
}

/// Attaches the four list-navigation rows.
///
/// They cannot be `StaticIntent` rows for the reason the reasoning picker's
/// cannot: composition's `static_intent` table knows no picker intents. So
/// the picker implements its own navigation.
fn attach_navigation_rows(routes: &KeyRoutes, cell: &DecisionPickerCell) {
    for (name, key, display, step) in [
        ("move-decision-picker-up", "<up>", "move up", Nav::Up),
        (
            "move-decision-picker-down",
            "<down>",
            "move down",
            Nav::Down,
        ),
        ("page-decision-picker-up", "<pgup>", "page up", Nav::PageUp),
        (
            "page-decision-picker-down",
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
///
/// The composition keymap turns this registration into the scope's
/// printable-character catch-all plus the editing keys, which is why typing in
/// the filter needs no rows of its own.
pub fn register_decision_picker_input_hook(routes: &KeyRoutes, cell: &DecisionPickerCell) {
    // The hook outlives this call, so it owns the cell rather than borrowing it.
    let owned = cell.clone();
    let hook: InputHook = Arc::new(move |intent: &EditIntent| {
        owned.update(|picker| match intent {
            EditIntent::InsertChar(ch) => picker.selection.insert_char(*ch),
            EditIntent::DeleteBackward | EditIntent::DeleteForward => {
                picker.selection.backspace();
            }
            EditIntent::CursorLeft => picker.selection.move_cursor_left(),
            EditIntent::CursorRight => picker.selection.move_cursor_right(),
            // The filter is a single-line box: home/end have no meaning here.
            EditIntent::CursorHome | EditIntent::CursorEnd => {}
            EditIntent::Paste(text) => picker.selection.insert_text(text),
        });
        Some(IntentResult::empty())
    });
    routes.register_input_hook(&decision_picker_scope(), hook);
}

// ── Actions ─────────────────────────────────────────────────────────────

/// Opens the picker from anywhere in the app.
///
/// Pushing the scope is enough: the render pass fills the rows from the
/// picker's own cell.
#[must_use]
pub fn open_from_scope(state: &mut jinn_kernel::AppState) -> IntentResult {
    state
        .frontend
        .scope_push(jinn_kernel::FocusScope::Dynamic(decision_picker_scope()));
    IntentResult::empty()
}

/// Opens the picker: fresh rows over the decision models the cache knows,
/// marking the picked one active, then push the picker's scope.
fn open_decision_picker(ctx: &mut ActionCtx<'_>, cell: &DecisionPickerCell) -> IntentResult {
    // The cache lives in the provider cell, written by the discovery actor;
    // read it through the registry so this action holds no second copy.
    // Read before the app-state borrow: both hang off the same context.
    let cache = ctx
        .slices
        .reader::<ProviderCell>(&provider_state_slot())
        .and_then(|cell| cell.read().model_cache.clone());
    let Some(state) = app(ctx) else {
        return IntentResult::empty();
    };
    let session = state
        .active_session()
        .decision_model_override()
        .map(ToOwned::to_owned);
    let seed = state.frontend.app_state.decision_model.clone();
    let theme = state.frontend.theme.clone();

    cell.update(|picker| {
        decision_picker_actions::open(
            picker,
            cache.as_ref(),
            session.as_deref(),
            seed.as_deref(),
            &theme,
        );
    });

    state
        .frontend
        .scope_push(jinn_kernel::FocusScope::Dynamic(decision_picker_scope()));
    IntentResult::empty()
}

/// Ctrl-R: force every model-catalog fetch, with a transient note
/// explaining the pause — the provider picker's refresh, on the picker
/// that lists decision models.
///
/// Ungated, exactly as the provider picker's is: the fetch runs over
/// every configured block. The actor re-seeds this picker's rows when
/// the new cache lands, so the open picker fills without being reopened.
fn refresh_models(ctx: &mut ActionCtx<'_>, _cell: &DecisionPickerCell) -> IntentResult {
    let Some(state) = app(ctx) else {
        return IntentResult::empty();
    };
    jinn_kernel::session_lifecycle::validator::validate_refresh_models(state);
    state
        .active_session_mut()
        .push_entry(ChatEntry::transient("Refreshing models..."));
    IntentResult::new_message(ForceRefreshCatalog {
        session_id: state.session.active_session_id().clone(),
    })
    .with_message(RefreshScoresForce)
}

/// Enter and Ctrl+Enter: write the session's decision model and close —
/// and, under `seed`, also make it the model every new session starts from.
///
/// The session's own override is what `decide` reads when a call names no
/// model, so writing it is the whole of `<enter>`: this conversation's
/// choice and nothing wider. The seed only matters for sessions without an
/// override and for sessions created later, so it is written only when the
/// user asked to seed. The seed write leads and the persist follows.
fn confirm_decision(
    ctx: &mut ActionCtx<'_>,
    cell: &DecisionPickerCell,
    seed: bool,
) -> IntentResult {
    let Some(state) = app(ctx) else {
        return IntentResult::empty();
    };
    // Snapshot the highlighted model out of the cell, then drop the guard
    // before writing app state.
    let model = {
        let guard = cell.read();
        decision_picker_actions::highlighted_model(&guard)
    };
    let Some(model) = model else {
        return IntentResult::empty();
    };
    let session_id = {
        state
            .active_session_mut()
            .set_decision_model_override(Some(model.clone()));
        state.session.active_session_id().clone()
    };

    let result = if seed {
        IntentResult::new_message(UpdateAppState {
            updates: vec![AppStateUpdate::SetDecisionModel(Some(model))],
        })
        .with_message(MarkSessionInteracted { session_id })
    } else {
        IntentResult::new_message(MarkSessionInteracted { session_id })
    };
    result.with_scope_signal(ScopeSignal::PopIf(decision_picker_scope()))
}

/// Escape: close without changing anything.
fn cancel_decision_picker(_ctx: &mut ActionCtx<'_>, _cell: &DecisionPickerCell) -> IntentResult {
    IntentResult::empty().with_scope_signal(ScopeSignal::PopIf(decision_picker_scope()))
}

/// Clears a non-empty filter, or closes the picker when the filter is empty.
fn clear_filter_or_leave(ctx: &mut ActionCtx<'_>, cell: &DecisionPickerCell) -> IntentResult {
    let mut leave = false;
    cell.update(|picker| {
        if picker.selection.filter().is_empty() {
            leave = true;
        } else {
            picker.selection.clear_filter();
        }
    });
    if leave {
        return cancel_decision_picker(ctx, cell);
    }
    IntentResult::empty()
}
