//! The session-profiles slice — saved session configurations, loadable by
//! name.
//!
//! A profile is a snapshot of one session's run configuration: the model,
//! endpoint route, persona, system template, reasoning effort, and which
//! tools, skills, and MCP servers are enabled. The user sets a session up
//! by hand once, saves it from the profile picker, and loads it onto any
//! session thereafter with one key. Profiles live in `jinn.toml` under
//! `[[profile.entry]]`, so they are neither hidden nor lost with a scratch
//! file.
//!
//! Units, by module:
//!
//! - [`capture`] — a live session to its saved entry. Tools and skills are
//!   captured as allow lists of what the session has enabled.
//! - [`apply`] — a saved entry onto the active session, through the same
//!   commands its own pickers publish.
//! - [`store`] — reading and writing the list in `jinn.toml`, through the
//!   comment-preserving configuration layer.
//! - [`picker_routes`] / [`picker_actions`] / [`picker_render`] — the
//!   `<leader>sP` picker: `<enter>` loads, `<c-d>` deletes, `<c-s>` saves.
//! - [`name_popup`] — the input-capturing popup that names a new profile.
//!
//! It contributes one cell (the picker's state, which also holds the name
//! popup's input) and no actor: every operation is a synchronous read or
//! write of state or of the configuration layer.
//!
//! What this slice deliberately is not: a default for new sessions (loading
//! never writes a seed), a seed itself, or a way to capture pins, context
//! files, or a session's project and working directory.

pub mod apply;
pub mod capture;
pub mod name_popup;
pub mod picker_actions;
pub mod picker_render;
pub mod picker_routes;
pub mod store;

#[cfg(test)]
mod profile_tests;

pub use jinn_profiles_msg::{profile_name_scope, profile_picker_scope, profile_picker_slot};

use jinn_slices::SliceHost;

/// Activates the profile picker: its overlay, its rows, its filter's input
/// hook, and the scope-enter hook that reads `jinn.toml` and builds the
/// rows. The name popup's overlay, rows, and input hook go on their own
/// scope.
///
/// The picker's cell is not minted here: the shared cell catalog registers
/// every slice cell in one place, before any slice activates, so this
/// resolves the handle the same way every other consumer does.
///
/// # Panics
///
/// Panics if the catalog has not run — the overlay would otherwise render
/// against an absent cell and paint nothing.
#[expect(
    clippy::expect_used,
    reason = "bootstrap assertion: broken slice wiring must abort launch, not continue degraded"
)]
pub fn activate(host: &mut SliceHost<'_, jinn_slices::RenderFacts>) {
    let cell = host
        .slices()
        .reader::<jinn_profiles_msg::ProfilePickerState>(&profile_picker_slot())
        .expect("the cell catalog registers the profile-picker slot before any slice activates");

    let scope = profile_picker_scope();
    host.register_overlay(
        scope.clone(),
        std::sync::Arc::new(picker_render::picker_overlay_rect),
    );
    host.register_overlay_selectable(&scope);
    host.register_overlay_slot(scope.clone(), profile_picker_slot());
    host.register_overlay_view(scope, std::sync::Arc::new(picker_render::render_picker));

    picker_routes::attach_picker_rows(host.key_routes(), &cell);
    picker_routes::register_input_hook(host.key_routes(), &cell);
    picker_routes::register_enter_hook(host.key_routes(), &cell);

    // The name popup: its own overlay and rows, on its own dynamic scope,
    // rendering from the picker's cell.
    let name = profile_name_scope();
    host.register_overlay(
        name.clone(),
        std::sync::Arc::new(name_popup::name_overlay_rect),
    );
    host.register_overlay_selectable(&name);
    host.register_overlay_slot(name.clone(), profile_picker_slot());
    host.register_overlay_view(name, std::sync::Arc::new(name_popup::render_name_overlay));
    name_popup::attach_name_rows(host.key_routes(), &cell);
}
