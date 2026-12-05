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

//! The transcript-snapshot picker's route rows and input hook.
//!
//! `<leader>sS` in the normal scope opens the picker over the active Freehand
//! session: it publishes the load and pushes the picker's scope in one
//! result, so the rows land in the cell after the scope is already up. The
//! picker binds in its own scope. It has no filter to type into, but it
//! still registers an input hook — the composition keymap only synthesizes
//! the scope's editing keys when a hook is registered, and without them the
//! terminal would beep on a stray keystroke instead of ignoring it.

use jinn_session_store_msg::{
    LoadTranscriptSnapshots, TranscriptSnapshotPickerState, transcript_snapshot_picker_scope,
};
use jinn_slices::KeyRoutes;
use jinn_slices::RouteId;
use jinn_slices::RouteResult as IntentResult;
use jinn_slices::cell::TypedCell;
use jinn_slices::route::BindSite;
use jinn_slices::route::EditIntent;
use jinn_slices::route::InputHook;
use jinn_slices::route::RouteOutcome;
use jinn_slices::route::RouteRow;
use jinn_slices::route::ScopeSignal;
use std::sync::Arc;

use crate::transcript_snapshot_picker_actions;

/// The picker's cell — the single home for everything it shows.
pub type TranscriptSnapshotPickerCell = TypedCell<TranscriptSnapshotPickerState>;

/// The picker's rows as data: the keys it binds, in footer order.
pub const TRANSCRIPT_SNAPSHOT_PICKER_BINDINGS: &[(&str, &str)] =
    &[("<esc>", "close"), ("<enter>", "open snapshot")];

/// The kernel's application state behind an [`jinn_slices::route::ActionCtx`].
fn app<'a>(
    ctx: &'a mut jinn_slices::route::ActionCtx<'_>,
) -> Option<&'a mut jinn_kernel::AppState> {
    ctx.state
        .as_any_mut()?
        .downcast_mut::<jinn_kernel::AppState>()
}

/// Wraps a picker action in an [`jinn_slices::route::ActionFn`], handing it the cell.
fn action<F>(cell: &TranscriptSnapshotPickerCell, f: F) -> jinn_slices::route::ActionFn
where
    F: Fn(&mut jinn_slices::route::ActionCtx<'_>, &TranscriptSnapshotPickerCell) -> IntentResult
        + Send
        + Sync
        + 'static,
{
    let cell = cell.clone();
    jinn_slices::route::ActionFn::new(move |mut ctx| f(&mut ctx, &cell))
}

/// Builds an own-scope row bound to a slice action.
fn row(
    route_id: &'static str,
    key: &'static str,
    category: &'static str,
    display: &'static str,
    run: jinn_slices::route::ActionFn,
) -> RouteRow {
    RouteRow {
        route_id: RouteId::new(route_id),
        scope: transcript_snapshot_picker_scope(),
        key,
        category,
        site: BindSite::OwnScope,
        feature: "session-store",
        outcome: RouteOutcome::Action {
            action: route_id,
            display,
            run,
        },
    }
}

/// Attaches every row the snapshot picker owns: the `<leader>sS` opener in
/// the normal scope, and the picker's own close, navigate, and open rows.
pub fn attach_transcript_snapshot_picker_rows(
    routes: &KeyRoutes,
    cell: &TranscriptSnapshotPickerCell,
) {
    routes.attach(RouteRow {
        route_id: RouteId::new("transcript-snapshot-picker:open"),
        scope: transcript_snapshot_picker_scope(),
        key: "<leader>sS",
        category: "general",
        site: BindSite::StaticScopes(&["Normal"]),
        feature: "session-store",
        outcome: RouteOutcome::Action {
            action: "open-transcript-snapshot-picker",
            display: "view transcript snapshots",
            run: action(cell, open_picker),
        },
    });
    routes.attach(row(
        "transcript-snapshot-picker-leave",
        "<esc>",
        "general",
        "close the snapshots",
        action(cell, close_picker),
    ));
    routes.attach(row(
        "transcript-snapshot-picker-open",
        "<enter>",
        "general",
        "open the highlighted snapshot",
        action(cell, open_snapshot),
    ));
    attach_navigation_rows(routes, cell);
}

/// `<leader>sS`: load the active session's snapshots and open the picker over them.
///
/// Rows from a previous open are cleared, so the picker never shows another
/// session's snapshots while the load is in flight.
fn open_picker(
    ctx: &mut jinn_slices::route::ActionCtx<'_>,
    cell: &TranscriptSnapshotPickerCell,
) -> IntentResult {
    let Some(state) = app(ctx) else {
        return IntentResult::empty();
    };
    let session_id = state.session.active_session_id().clone();
    // `reset` only clears the filter and cursor; the rows themselves have to
    // go, or a session with no snapshots would show the previous one's.
    cell.update(|picker: &mut TranscriptSnapshotPickerState| {
        picker.selection.set_items(Vec::new());
    });
    IntentResult::new_message(LoadTranscriptSnapshots { session_id })
        .with_scope_signal(ScopeSignal::Push(transcript_snapshot_picker_scope()))
}

/// Escape: pop the picker.
fn close_picker(
    _ctx: &mut jinn_slices::route::ActionCtx<'_>,
    cell: &TranscriptSnapshotPickerCell,
) -> IntentResult {
    cell.update(|picker: &mut TranscriptSnapshotPickerState| {
        picker.selection.set_items(Vec::new());
    });
    IntentResult::empty().with_scope_signal(ScopeSignal::PopIf(transcript_snapshot_picker_scope()))
}

/// Enter: open the highlighted snapshot, read-only.
///
/// Nothing highlighted is a no-op: the list is empty while the store read is
/// in flight, and Enter in that window must not close the picker or switch
/// to a session the user never chose. A snapshot is a `SelfEdit` session, so
/// opening it through the one activation path lands on a session that
/// dispatches no turn and appears in no list.
fn open_snapshot(
    ctx: &mut jinn_slices::route::ActionCtx<'_>,
    cell: &TranscriptSnapshotPickerCell,
) -> IntentResult {
    let session_id = transcript_snapshot_picker_actions::highlighted(&cell.read());
    let Some(session_id) = session_id else {
        return IntentResult::empty();
    };
    let Some(state) = app(ctx) else {
        return IntentResult::empty();
    };
    jinn_chat_log_view::kernel_element::activate_session(
        state,
        session_id,
        IntentResult::empty()
            .with_scope_signal(ScopeSignal::PopIf(transcript_snapshot_picker_scope())),
    )
}

/// Attaches the four list-navigation rows.
///
/// They cannot be `StaticIntent` rows: composition's `static_intent` table
/// knows no picker intents, and a row naming an unknown id is dropped.
fn attach_navigation_rows(routes: &KeyRoutes, cell: &TranscriptSnapshotPickerCell) {
    for (name, key, display, step) in [
        (
            "move-transcript-snapshot-picker-up",
            "<up>",
            "move up",
            Nav::Up,
        ),
        (
            "move-transcript-snapshot-picker-down",
            "<down>",
            "move down",
            Nav::Down,
        ),
        (
            "page-transcript-snapshot-picker-up",
            "<pgup>",
            "page up",
            Nav::PageUp,
        ),
        (
            "page-transcript-snapshot-picker-down",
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
                cell.update(|picker: &mut TranscriptSnapshotPickerState| {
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
    Up,
    Down,
    PageUp,
    PageDown,
}

/// Registers the picker's input hook.
///
/// The picker has no filter, so every editing intent is a no-op; the hook
/// exists so the composition keymap synthesizes this scope's editing keys
/// and a stray keystroke is swallowed rather than falling through to the
/// scope beneath it.
pub fn register_transcript_snapshot_picker_input_hook(
    routes: &KeyRoutes,
    _cell: &TranscriptSnapshotPickerCell,
) {
    let hook: InputHook = Arc::new(|_intent: &EditIntent| Some(IntentResult::empty()));
    routes.register_input_hook(&transcript_snapshot_picker_scope(), hook);
}
