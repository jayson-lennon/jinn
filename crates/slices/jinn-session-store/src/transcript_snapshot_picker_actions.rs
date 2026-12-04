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

//! The transcript-snapshot picker's row construction and reads.
//!
//! Rows are [`SessionSummary`]s the store already shaped for a list. The
//! picker has no filter, so the search hook is the row's own text: it is
//! never called, and exists only because every picker row carries one.

use jinn_picker::PickerEntry;
use jinn_picker::PickerItemHooks;
use jinn_picker::make_items_with_hooks;
use jinn_session_store_msg::SessionSummary;
use jinn_session_store_msg::TranscriptSnapshotPickerState;
use ratatui::text::Line;

/// The text shown when a session has taken no snapshots.
pub const NO_SNAPSHOTS_MARKER: &str = "no snapshots: the model has not rewritten this context";

/// Builds the picker's rows from the store's snapshots, newest first.
///
/// The store returns them in that order, so the rows keep it: a picker reads
/// top-down, and the newest rewrite belongs on the first row.
#[must_use]
pub fn build_rows(snapshots: &[SessionSummary]) -> Vec<PickerEntry<SessionSummary>> {
    make_items_with_hooks(
        snapshots.to_vec(),
        PickerItemHooks::new()
            .row(snapshot_row)
            .search(|snapshot: &SessionSummary| snapshot.title.clone()),
    )
}

/// One row: the snapshot's title, then when it was taken.
fn snapshot_row(snapshot: &SessionSummary, ctx: &jinn_picker::RowCtx<'_>) -> Line<'static> {
    let base = if ctx.is_selected {
        ratatui::style::Style::default().add_modifier(ratatui::style::Modifier::REVERSED)
    } else {
        ratatui::style::Style::default()
    };
    let taken = snapshot.created_at.to_string();
    Line::from(vec![
        ratatui::text::Span::styled(snapshot.title.clone(), base),
        ratatui::text::Span::styled(
            format!("  {taken}"),
            base.fg(ratatui::style::Color::DarkGray),
        ),
    ])
}

/// The highlighted snapshot, if any row is highlighted.
#[must_use]
pub fn highlighted(state: &TranscriptSnapshotPickerState) -> Option<jinn_core_types::SessionId> {
    state
        .selection
        .selected_item()
        .map(|item| item.entry().session_id.clone())
}
