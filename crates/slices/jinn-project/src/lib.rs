//! The project slice — the curated-project picker.
//!
//! Owns the project picker's dynamic scope, route rows, input hook, and
//! overlay rendering. Confirming a project starts a session there; removing
//! one persists through the configuration layer. Also owns the resolver seam
//! that decides which past sessions belong to a project.

pub mod project_picker_actions;
pub mod project_picker_render;
pub mod project_picker_routes;
#[cfg(test)]
mod project_picker_tests;
pub mod scope_resolver;

use jinn_slices::SliceHost;

pub use jinn_project_msg::project_picker_scope;
pub use jinn_project_msg::project_picker_slot;
pub use scope_resolver::ProjectScopeResolver;

/// Activates the project slice, registering the project picker.
///
/// Neither cell is minted here: the shared cell catalog
/// (`jinn_cell_catalog::register_all_cells`) registers every slice cell in
/// one place, so this resolves the handles the same way every other
/// consumer does.
///
/// # Panics
///
/// Panics if the catalog has not run — the overlays would otherwise
/// render against absent cells and paint nothing.
#[expect(
    clippy::expect_used,
    reason = "bootstrap assertion: broken slice wiring must abort launch, not continue degraded"
)]
pub fn activate(host: &mut SliceHost<'_, jinn_slices::RenderFacts>) -> ProjectCells {
    let picker = host
        .slices()
        .reader::<jinn_project_msg::ProjectPickerState>(&project_picker_slot())
        .expect("the cell catalog registers the project-picker slot before any slice activates");
    host.register_overlay(
        project_picker_scope(),
        std::sync::Arc::new(project_picker_render::project_picker_overlay_rect),
    );
    host.register_overlay_selectable(&project_picker_scope());
    host.register_overlay_slot(project_picker_scope(), project_picker_slot());
    host.register_overlay_view(
        project_picker_scope(),
        std::sync::Arc::new(project_picker_render::render_project_picker),
    );
    project_picker_routes::attach_project_picker_rows(host.key_routes(), &picker);
    project_picker_routes::register_project_picker_input_hook(host.key_routes(), &picker);
    ProjectCells {
        project_picker: picker,
    }
}

/// The cells this slice registers, so a sibling slice that must refresh an
/// open project menu can reach it without either naming the other's menu.
pub struct ProjectCells {
    /// The project picker's cell.
    pub project_picker: jinn_slices::cell::TypedCell<jinn_project_msg::ProjectPickerState>,
}
