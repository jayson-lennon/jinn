//! The system-template picker's state, as a slice cell.
//!
//! The picker is owned by the system-templates slice: this payload is its
//! only home. Nothing else holds a second copy, so the menu cannot show one
//! catalog while another is written.

use jinn_slices::SlotKey;
use jinn_theme::Theme;

/// How many rows the result pane measured, set by the render pass.
///
/// Paging needs a real row count so the scroll window follows the cursor.
pub const RESULTS_VIEWPORT_FALLBACK: usize = 20;

/// The system-template picker's per-open state.
#[derive(Debug)]
pub struct SystemTemplatePickerState {
    /// The rows, the filter text, and the highlight.
    pub selection:
        jinn_selection_widget::SelectionState<jinn_picker::PickerEntry<SystemTemplateEntry>>,
    /// How many result rows fit on screen, measured by the render pass.
    pub results_viewport: usize,
    /// The theme the rows were built with, so a repaint recolors them
    /// consistently.
    pub theme: Theme,
    /// The active session's template name as it stood when the picker opened.
    pub session_name: Option<String>,
    /// The seed template name as it stood when the picker opened, so the
    /// `★` row can be rendered without reading app state on every repaint.
    pub seed_name: Option<String>,
}

impl Default for SystemTemplatePickerState {
    fn default() -> Self {
        Self {
            selection: jinn_selection_widget::SelectionState::new(),
            results_viewport: RESULTS_VIEWPORT_FALLBACK,
            theme: jinn_theme::default_theme(),
            session_name: None,
            seed_name: None,
        }
    }
}

/// One picker row: a template's name, its description, and whether it
/// self-edits.
#[derive(Debug, Clone)]
pub struct SystemTemplateEntry {
    /// The template's name — its frontmatter `name`.
    pub name: String,
    /// The template's frontmatter description, shown after the name.
    pub description: String,
    /// Whether a session on this template self-edits.
    pub self_edit: bool,
    /// Whether this row is the seed new sessions start on.
    pub is_seed: bool,
    /// Whether this row is the active session's template.
    pub is_active: bool,
    /// The theme the row renders with.
    pub theme: Theme,
}

/// The cell key the system-template picker registers at activation.
#[must_use]
pub fn system_template_picker_slot() -> SlotKey {
    SlotKey::builtin("system-template", "picker")
}
