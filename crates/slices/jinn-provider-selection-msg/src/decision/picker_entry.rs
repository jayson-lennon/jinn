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

//! Decision-model picker entry type and rendering.

use jinn_picker::RowCtx;
use jinn_picker::picker_style::dim_style;
use jinn_selection_widget::highlight_text_with_bg;
use jinn_theme::Theme;
use ratatui::style::Style;
use ratatui::text::{Line, Span};

/// A decision model ready for display in the picker.
///
/// Carries the expanded model id so the confirm handler can write it back
/// without re-reading the row.
#[derive(Debug, Clone)]
pub struct DecisionModelEntry {
    /// The expanded model id, e.g. `openrouter/typesafe/jev-1.14`.
    pub id: String,
    /// Human-readable display name (the model's own name, e.g. `jev-1.14`).
    pub name: String,
    /// Short human description (the provider the model is served by).
    pub description: String,
    /// Whether this is the session's own decision model.
    pub is_active: bool,
    /// Whether this is the seed: the decision model every new session starts from.
    pub is_seed: bool,
    /// Theme for rendering.
    pub theme: Theme,
}

/// Renders one decision-model row through the picker framework's row hook.
///
/// The single renderer both the picker and any future reader supply, so
/// filtering, selection, and highlight rendering cannot drift.
pub fn decision_row(entry: &DecisionModelEntry, ctx: &RowCtx<'_>) -> Line<'static> {
    // The seed/session marker cells: `★` on the seed model, `●` on the one
    // this session uses. Two fixed columns, blank when a fact does not hold.
    let (seed_marker, active_marker) =
        jinn_picker::picker_style::picker_markers(entry.is_seed, entry.is_active, &entry.theme);

    let name_style = if ctx.is_selected {
        Style::default()
            .fg(entry.theme.primary_text)
            .bg(entry.theme.picker_selected_bg)
    } else {
        Style::default()
    };

    let desc_style = dim_style(ctx.is_selected, &entry.theme);

    let name_spans = if ctx.match_ranges.is_empty() {
        vec![Span::styled(format!("{}  ", entry.name), name_style)]
    } else {
        let mut spans = highlight_text_with_bg(
            &entry.name,
            name_style,
            ctx.match_ranges,
            entry.theme.picker_highlight_bg,
        );
        spans.push(Span::styled("  ".to_owned(), name_style));
        spans
    };

    let mut all_spans = vec![seed_marker, active_marker];
    all_spans.extend(name_spans);
    all_spans.push(Span::styled(entry.description.clone(), desc_style));
    Line::from(all_spans)
}

impl jinn_selection_widget::TreeItem for DecisionModelEntry {
    fn id(&self) -> &str {
        &self.id
    }

    fn parent_id(&self) -> Option<&str> {
        None
    }

    fn display_label(&self) -> &str {
        &self.name
    }

    fn render_row(&self, _is_selected: bool) -> ratatui::text::Line<'static> {
        // Rows render through the picker's row hook via PickerEntry; this
        // impl only supplies tree structure (id/parent_id) and filter text.
        ratatui::text::Line::raw(self.display_label().to_owned())
    }

    fn render_row_with_highlight(
        &self,
        _is_selected: bool,
        _match_indices: &[std::ops::Range<usize>],
    ) -> ratatui::text::Line<'static> {
        ratatui::text::Line::raw(self.display_label().to_owned())
    }
}
