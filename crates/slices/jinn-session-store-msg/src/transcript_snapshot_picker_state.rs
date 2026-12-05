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

//! The transcript-snapshot picker's identity and per-open state.
//!
//! A *flat* list — every row is a snapshot of one live session, so there is
//! no nesting to represent — over a plain [`SelectionState`], unlike the
//! session picker's tree. Opened from a Freehand session, it lists the
//! snapshots that session took before each rewrite of its transcript,
//! newest first, and opens one read-only.

use crate::SessionSummary;
use jinn_slices::SliceScopeId;
use jinn_slices::SlotKey;

/// Result rows assumed before the render pass has measured the real popup.
///
/// Matches the other pickers' pre-measurement fallback.
pub const RESULTS_VIEWPORT_FALLBACK: usize = 20;

/// The transcript-snapshot picker's dynamic scope.
#[must_use]
pub fn transcript_snapshot_picker_scope() -> SliceScopeId {
    SliceScopeId::new("session-store", "transcript-snapshot-picker")
}

/// The transcript-snapshot picker's per-open state.
#[derive(Debug, Default)]
pub struct TranscriptSnapshotPickerState {
    /// The rows and the highlight. No filter: the list is a handful of rows
    /// for one session, and typing to narrow it would only be a way to lose
    /// the rows.
    pub selection: jinn_selection_widget::SelectionState<jinn_picker::PickerEntry<SessionSummary>>,
    /// How many result rows fit on screen, measured by the render pass.
    pub results_viewport: usize,
}

impl TranscriptSnapshotPickerState {
    /// A picker with the pre-measurement viewport.
    #[must_use]
    pub fn new() -> Self {
        Self {
            results_viewport: RESULTS_VIEWPORT_FALLBACK,
            ..Self::default()
        }
    }
}

/// The cell key the transcript-snapshot picker registers at activation.
#[must_use]
pub fn transcript_snapshot_picker_slot() -> SlotKey {
    SlotKey::builtin("session-store", "transcript-snapshot-picker")
}

/// How many transcript snapshots each live session has, keyed by parent.
///
/// The sidebar's snapshot marker is a read of this cell while rows are
/// built, which cannot await the store; the store actor owns the cell and
/// replaces the whole map whenever the set of snapshots can have changed.
/// A session with no snapshots is absent, so the marker's question is one
/// lookup: `map.get(id).copied().unwrap_or(0) > 0`.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct TranscriptSnapshotCounts(
    pub std::collections::HashMap<jinn_core_types::SessionId, usize>,
);

impl TranscriptSnapshotCounts {
    /// How many snapshots the session has; `0` for a session with none.
    #[must_use]
    pub fn count_of(&self, session_id: &jinn_core_types::SessionId) -> usize {
        self.0.get(session_id).copied().unwrap_or(0)
    }
}

/// The cell key the transcript-snapshot counts register under.
#[must_use]
pub fn transcript_snapshot_counts_slot() -> SlotKey {
    SlotKey::builtin("session-store", "transcript-snapshot-counts")
}
