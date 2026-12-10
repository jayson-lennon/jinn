//! The profile picker's identity: its dynamic scopes and its cell slot key.
//!
//! Lives in the `-msg` crate beside the state it names, like every sibling
//! picker: any slice can ask "is the profile picker open?" or resolve the
//! cell without depending on the implementation crate.

use jinn_slices::SliceScopeId;
use jinn_slices::SlotKey;

/// How many rows the result pane measured, set by the render pass.
///
/// Paging needs a real row count: `SelectionState`'s `max_visible`
/// argument decides whether the scroll window follows the cursor, so a
/// constant would let the highlight walk off-screen.
pub const RESULTS_VIEWPORT_FALLBACK: usize = 20;

/// The profile picker's dynamic scope (input-capturing: the filter is text).
#[must_use]
pub fn profile_picker_scope() -> SliceScopeId {
    SliceScopeId::new("profile", "picker")
}

/// The name popup's dynamic scope (input-capturing), pushed on `<c-s>`
/// from the picker — the session-rename shape.
#[must_use]
pub fn profile_name_scope() -> SliceScopeId {
    SliceScopeId::new("profile", "name")
}

/// The profile picker's cell key, minted by the shared cell catalog.
#[must_use]
pub fn profile_picker_slot() -> SlotKey {
    SlotKey::builtin("profile", "picker")
}
