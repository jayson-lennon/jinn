//! The picker's routes: the direct open, the in-picker keys, the filter's
//! input hook, and the scope-enter hook that seeds the menu.

use std::sync::Arc;

use jinn_slices::KeyRoutes;
use jinn_slices::RouteId;
use jinn_slices::RouteResult as IntentResult;
use jinn_slices::cell::TypedCell;
use jinn_slices::route::{
    ActionCtx, ActionFn, BindSite, EditIntent, InputHook, RouteOutcome, RouteRow, ScopeEnterHook,
    ScopeSignal,
};
use jinn_system_templates_msg::{
    SetSystemTemplate, SystemTemplatePickerState, SystemTemplates, system_template_picker_scope,
    system_templates_slot,
};

use crate::picker_actions;

type PickerCell = TypedCell<SystemTemplatePickerState>;

pub const PICKER_BINDINGS: &[(&str, &str)] = &[("<enter>", "select"), ("<esc>", "cancel")];

fn app<'a>(ctx: &'a mut ActionCtx<'_>) -> Option<&'a mut jinn_app_state::AppState> {
    ctx.state
        .as_any_mut()?
        .downcast_mut::<jinn_app_state::AppState>()
}

fn action<F>(cell: &PickerCell, f: F) -> ActionFn
where
    F: Fn(&mut ActionCtx<'_>, &PickerCell) -> IntentResult + Send + Sync + 'static,
{
    let cell = cell.clone();
    ActionFn::new(move |mut ctx| f(&mut ctx, &cell))
}

fn row(
    route_id: &'static str,
    key: &'static str,
    category: &'static str,
    display: &'static str,
    run: ActionFn,
) -> RouteRow {
    RouteRow {
        route_id: RouteId::new(route_id),
        scope: system_template_picker_scope(),
        key,
        category,
        site: BindSite::OwnScope,
        feature: "system-template",
        outcome: RouteOutcome::Action {
            action: route_id,
            display,
            run,
        },
    }
}

pub fn attach_rows(routes: &KeyRoutes, cell: &PickerCell) {
    routes.attach(RouteRow {
        route_id: RouteId::new("system-template:open"),
        scope: system_template_picker_scope(),
        key: "<leader>sY",
        category: "general",
        site: BindSite::StaticScopes(&["Normal"]),
        feature: "system-template",
        outcome: RouteOutcome::Action {
            action: "open-system-template-picker",
            display: "choose a system template",
            run: action(cell, open_picker),
        },
    });

    routes.attach(row(
        "confirm-system-template-picker",
        "<enter>",
        "general",
        "render this session's prompt from the highlighted template and close",
        action(cell, confirm),
    ));
    routes.attach(row(
        "cancel-system-template-picker",
        "<esc>",
        "general",
        "close without changing the template",
        action(cell, cancel),
    ));
    routes.attach(row(
        "clear-filter-or-leave-system-template-picker",
        "<c-c>",
        "general",
        "clear the filter, or close when already empty",
        action(cell, clear_filter_or_leave),
    ));

    attach_navigation_rows(routes, cell);
}

fn attach_navigation_rows(routes: &KeyRoutes, cell: &PickerCell) {
    for (name, key, display, step) in [
        ("move-system-template-picker-up", "<up>", "move up", Nav::Up),
        (
            "move-system-template-picker-down",
            "<down>",
            "move down",
            Nav::Down,
        ),
        (
            "page-system-template-picker-up",
            "<pgup>",
            "page up",
            Nav::PageUp,
        ),
        (
            "page-system-template-picker-down",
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

pub fn register_input_hook(routes: &KeyRoutes, cell: &PickerCell) {
    let owned = cell.clone();
    let hook: InputHook = Arc::new(move |intent: &EditIntent| {
        owned.update(|picker| match intent {
            EditIntent::InsertChar(ch) => picker.selection.insert_char(*ch),
            EditIntent::DeleteBackward | EditIntent::DeleteForward => {
                picker.selection.backspace();
            }
            EditIntent::CursorLeft => picker.selection.move_cursor_left(),
            EditIntent::CursorRight => picker.selection.move_cursor_right(),
            EditIntent::CursorHome | EditIntent::CursorEnd => {}
            EditIntent::Paste(text) => picker.selection.insert_text(text),
        });
        Some(IntentResult::empty())
    });
    routes.register_input_hook(&system_template_picker_scope(), hook);
}

pub fn register_enter_hook(routes: &KeyRoutes, cell: &PickerCell) {
    let owned = cell.clone();
    let hook: ScopeEnterHook = Arc::new(move |mut ctx: ActionCtx<'_>| {
        let (theme, active) = app(&mut ctx).map_or_else(
            || (jinn_theme::default_theme(), None),
            |state| {
                (
                    state.frontend.theme.clone(),
                    Some(state.active_session().profile().system_template.clone()),
                )
            },
        );
        // Snapshot the catalog before touching the picker: the two cells'
        // guards must not overlap.
        let templates = ctx
            .slices
            .reader::<SystemTemplates>(&system_templates_slot())
            .map_or_else(Vec::new, |cell| cell.read().templates.clone());
        owned.update(|picker| picker_actions::open(picker, &templates, active.as_deref(), &theme));
    });
    routes.register_scope_enter_hook(&system_template_picker_scope(), hook);
}

fn open_picker(_ctx: &mut ActionCtx<'_>, _cell: &PickerCell) -> IntentResult {
    IntentResult::empty().with_scope_signal(ScopeSignal::Push(system_template_picker_scope()))
}

fn confirm(ctx: &mut ActionCtx<'_>, cell: &PickerCell) -> IntentResult {
    let Some(name) = cell
        .read()
        .selection
        .selected_item()
        .map(|item| item.entry().name.clone())
    else {
        return IntentResult::empty();
    };
    let Some(state) = app(ctx) else {
        return IntentResult::empty();
    };
    let session_id = state.session.active_session_id().clone();

    // The switch runs through the session actor, never from here: switching
    // away from a self-editing template must revert a pending edit under the
    // same write lock as adoption.
    IntentResult::new_message(SetSystemTemplate { session_id, name })
        .with_scope_signal(ScopeSignal::PopIf(system_template_picker_scope()))
}

fn cancel(_ctx: &mut ActionCtx<'_>, _cell: &PickerCell) -> IntentResult {
    IntentResult::empty().with_scope_signal(ScopeSignal::PopIf(system_template_picker_scope()))
}

fn clear_filter_or_leave(ctx: &mut ActionCtx<'_>, cell: &PickerCell) -> IntentResult {
    let mut leave = false;
    cell.update(|picker| {
        if picker.selection.filter().is_empty() {
            leave = true;
        } else {
            picker.selection.clear_filter();
        }
    });
    if leave {
        return cancel(ctx, cell);
    }
    IntentResult::empty()
}
