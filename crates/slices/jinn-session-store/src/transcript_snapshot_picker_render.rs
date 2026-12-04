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

//! The transcript-snapshot picker's overlay rendering and geometry.
//!
//! A flat list over the shared selection widget, drawn from the slice's own
//! cell. No filter and no preview: the rows are a handful of one-line
//! snapshots, so the popup is the plain list and two footers.

use jinn_session_store_msg::{TranscriptSnapshotPickerState, transcript_snapshot_picker_slot};
use jinn_slices::RenderFacts;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::Line;

/// The popup rect for the snapshot picker: the shared selection-widget popup.
#[must_use]
pub fn transcript_snapshot_picker_overlay_rect(area: &Rect) -> Option<Rect> {
    Some(jinn_selection_widget::compute_popup_rect(*area))
}

/// The snapshot picker's palette: chrome unthemed, accents from the theme.
#[must_use]
pub fn transcript_snapshot_picker_palette(theme: &jinn_theme::Theme) -> jinn_picker::Palette {
    jinn_picker::Palette {
        border: ratatui::style::Color::DarkGray,
        filter_text: ratatui::style::Color::White,
        separator: ratatui::style::Color::DarkGray,
        footer: ratatui::style::Color::DarkGray,
        highlight_bg: ratatui::style::Color::DarkGray,
        muted_text: theme.muted_text,
        accent_action: theme.border_unfocused,
        popup_title: theme.popup_title,
        primary_text: theme.primary_text,
    }
}

/// The picker's declared binds, in footer order.
///
/// Sourced from the rows the slice actually attaches; the footer can never
/// advertise a key the picker does not bind.
#[must_use]
pub fn transcript_snapshot_picker_binds() -> Vec<jinn_picker::BindRow> {
    crate::transcript_snapshot_picker_routes::TRANSCRIPT_SNAPSHOT_PICKER_BINDINGS
        .iter()
        .map(|(notation, label)| jinn_picker::BindRow {
            notation,
            label,
            category_hint: "input",
        })
        .collect()
}

/// Draws the snapshot picker for one frame.
pub fn render_transcript_snapshot_picker(frame: &mut Frame<'_>, area: Rect, facts: &RenderFacts) {
    let Some(cell) = facts.slices.reader(&transcript_snapshot_picker_slot()) else {
        return;
    };

    // The guard must end before the write-back below: `TypedCell` wraps a
    // non-reentrant lock, so writing while the read guard is held would
    // deadlock the render thread.
    let layout = {
        let guard = cell.read();
        let state: &TranscriptSnapshotPickerState = &guard;
        transcript_snapshot_picker_widget(state, &facts.theme).render(frame, area)
    };

    // Write back what the widget actually solved, for the navigation keys,
    // which need a real row count to keep the highlight on screen.
    cell.update(|state: &mut TranscriptSnapshotPickerState| {
        state.results_viewport = usize::from(layout.inner.height);
    });
}

/// Assembles the picker's widget: title, status and keybind footers, and
/// palette, from the cell's state and the live theme.
///
/// Both the render pass and the render tests build through this helper, so
/// a test's second construction is identical to what the frame drew.
pub(crate) fn transcript_snapshot_picker_widget<'a>(
    state: &'a TranscriptSnapshotPickerState,
    theme: &jinn_theme::Theme,
) -> jinn_selection_widget::SelectionWidget<
    'a,
    jinn_picker::PickerEntry<jinn_session_store_msg::SessionSummary>,
> {
    let palette = transcript_snapshot_picker_palette(theme);
    let binds = transcript_snapshot_picker_binds();
    let keybind = jinn_picker::keybind_line(&binds, jinn_picker::Tail::Standard, &palette);
    let footers = vec![snapshot_status(state, theme), Line::from(keybind.0)];
    jinn_selection_widget::SelectionWidget::new(&state.selection)
        .title(Line::from(" Transcript snapshots "))
        .title_style(Style::default().fg(theme.popup_title))
        .footers(footers)
        .colors(palette.selection_colors())
}

/// The picker's status line: how many snapshots the session took, and which
/// one the highlight is on — or that there are none.
fn snapshot_status(
    state: &TranscriptSnapshotPickerState,
    theme: &jinn_theme::Theme,
) -> Line<'static> {
    let total = state.selection.filtered_count();
    if total == 0 {
        return Line::from(
            crate::transcript_snapshot_picker_actions::NO_SNAPSHOTS_MARKER.to_owned(),
        )
        .style(Style::default().fg(theme.muted_text));
    }
    let index = state.selection.selection().saturating_add(1);
    Line::from(format!("snapshot {index} of {total} (newest first)"))
        .style(Style::default().fg(theme.muted_text))
}
