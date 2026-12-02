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

//! The decision-model picker's state, as a slice cell.

use jinn_slices::SlotKey;
use jinn_theme::Theme;

use super::DecisionModelEntry;

/// How many rows the result pane measured, set by the render pass.
///
/// Paging needs a real row count, exactly as the reasoning picker's does.
pub const RESULTS_VIEWPORT_FALLBACK: usize = 20;

/// The decision-model picker's per-open state.
#[derive(Debug)]
pub struct DecisionPickerState {
    /// The rows, the filter text, and the highlight.
    pub selection:
        jinn_selection_widget::SelectionState<jinn_picker::PickerEntry<DecisionModelEntry>>,
    /// How many result rows fit on screen, measured by the render pass.
    pub results_viewport: usize,
    /// The theme the rows were built with, so a repaint recolors them
    /// consistently.
    pub theme: Theme,
    /// The picked model's id the status line reports, seeded when the
    /// picker opens.
    ///
    /// The render pass cannot read app state, so the picker records what the
    /// status should say rather than resolving the pick again.
    pub active_name: Option<String>,
}

impl Default for DecisionPickerState {
    fn default() -> Self {
        Self {
            selection: jinn_selection_widget::SelectionState::new(),
            results_viewport: RESULTS_VIEWPORT_FALLBACK,
            theme: jinn_theme::default_theme(),
            active_name: None,
        }
    }
}

/// The cell key the decision-model picker registers at activation.
#[must_use]
pub fn decision_picker_slot() -> SlotKey {
    SlotKey::builtin("provider-selection", "decision-picker")
}
