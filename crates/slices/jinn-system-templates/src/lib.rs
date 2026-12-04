//! The system-templates slice: the template catalog, self-edit detection,
//! and the picker that selects a template for a session.
//!
//! The system prompt is a template over eight optional string slots; which
//! template renders is a per-session choice stored as the session's
//! `system_template` name. This slice scans `system-templates/`, records
//! for each template whether it emits the self-edit slot, and answers the
//! one question every behavioral site asks — does this session self-edit? —
//! from the in-memory template, on demand, never from a stored flag.
//!
//! It contributes two cells (the catalog and the picker's state), one actor
//! (the rescan on resource change), and the picker's overlay and routes.

pub mod picker_actions;
pub mod picker_render;
mod picker_routes;
pub mod rescan_actor;
pub mod scan;
pub mod session;

#[cfg(test)]
mod picker_tests;
#[cfg(test)]
mod rescan_actor_tests;

use jinn_slices::SliceHost;
use jinn_system_templates_msg::SystemTemplates;

pub use jinn_system_templates_msg::{
    DEFAULT_SYSTEM_TEMPLATE, SetSystemTemplate, SystemTemplate, SystemTemplatesLoaded,
    system_template_picker_scope, system_template_picker_slot, system_templates_slot,
};

/// A cell the cell catalog was expected to register is absent.
#[derive(Debug, wherror::Error)]
#[error(debug)]
pub struct SystemTemplatesActivateError;

/// Activates the slice: scans the template directory and fills the catalog
/// cell. The session actor and the assembler resolve the cell afterwards.
///
/// # Errors
///
/// Returns an error when the cell catalog did not register the
/// system-templates cell, which it does before any slice activates.
pub fn activate(
    host: &mut SliceHost<'_, jinn_slices::RenderFacts>,
    templates_dir: &marked_path::MarkedPathBuf<marked_path::Absolute>,
) -> Result<SystemTemplates, error_stack::Report<SystemTemplatesActivateError>> {
    let scanned = SystemTemplates::new(scan::scan(templates_dir));
    let cell = template_cell_from(host.slices()).ok_or_else(|| {
        error_stack::Report::new(SystemTemplatesActivateError)
            .attach("the system-templates catalog cell is not registered")
    })?;
    cell.update(|slot| *slot = scanned.clone());
    Ok(scanned)
}

/// Activates the picker: its overlay, its rows, its filter's input hook, and
/// the scope-enter hook that seeds the menu from the catalog.
///
/// # Errors
///
/// Returns an error when the cell catalog did not register the picker's
/// state cell, which it does before any slice activates.
pub fn activate_picker(
    host: &mut SliceHost<'_, jinn_slices::RenderFacts>,
) -> Result<(), error_stack::Report<SystemTemplatesActivateError>> {
    let cell = picker_cell_from(host.slices()).ok_or_else(|| {
        error_stack::Report::new(SystemTemplatesActivateError)
            .attach("the system-template picker cell is not registered")
    })?;
    let scope = system_template_picker_scope();

    host.register_overlay(
        scope.clone(),
        std::sync::Arc::new(picker_render::picker_overlay_rect),
    );
    host.register_overlay_selectable(&scope);
    host.register_overlay_slot(scope.clone(), system_template_picker_slot());
    host.register_overlay_view(scope, std::sync::Arc::new(picker_render::render_picker));

    picker_routes::attach_rows(host.key_routes(), &cell);
    picker_routes::register_input_hook(host.key_routes(), &cell);
    picker_routes::register_enter_hook(host.key_routes(), &cell);
    Ok(())
}

/// The catalog cell. `None` until the cell catalog has registered the
/// system-templates slot, which it does before any slice activates.
#[must_use]
pub fn template_cell_from(
    slices: &jinn_slices::Slices,
) -> Option<jinn_slices::cell::TypedCell<SystemTemplates>> {
    slices.reader::<SystemTemplates>(&system_templates_slot())
}

/// The picker cell. `None` until the cell catalog has registered the
/// system-template picker slot, which it does before any slice activates.
#[must_use]
pub fn picker_cell_from(
    slices: &jinn_slices::Slices,
) -> Option<jinn_slices::cell::TypedCell<jinn_system_templates_msg::SystemTemplatePickerState>> {
    slices.reader(&system_template_picker_slot())
}
