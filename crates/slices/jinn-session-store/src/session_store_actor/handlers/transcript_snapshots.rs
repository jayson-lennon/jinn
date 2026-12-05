//! Transcript-snapshot picker hydration from the store.
//!
//! A Freehand session's snapshots are child rows in SQLite, so the picker
//! cannot be filled synchronously the way an in-memory list can: the opener
//! publishes [`LoadTranscriptSnapshots`], this handler reads the store and
//! installs the rows into the picker's cell, and [`TranscriptSnapshotsLoaded`]
//! announces the write — the same shape as the session picker, for the same
//! push-only-surface reason.

use jinn_kernel::common::actor_deps::BusPublish;
use jinn_session_store_msg::{
    LoadTranscriptSnapshots, TranscriptSnapshotCounts, TranscriptSnapshotCountsLoaded,
    TranscriptSnapshotPickerState, TranscriptSnapshotsLoaded, transcript_snapshot_counts_slot,
    transcript_snapshot_picker_slot,
};

use crate::session_store_actor::SessionStoreActor;

impl SessionStoreActor {
    /// Loads a session's transcript snapshots into the snapshot picker, then
    /// announces the write.
    pub(crate) async fn handle_load_transcript_snapshots(&self, payload: &LoadTranscriptSnapshots) {
        let Some(cell) = self
            .services
            .slices
            .reader::<TranscriptSnapshotPickerState>(&transcript_snapshot_picker_slot())
        else {
            return;
        };
        let Ok(snapshots) = self
            .services
            .session_store
            .transcript_snapshots_of(&payload.session_id)
            .await
        else {
            cell.update(|picker| picker.selection.set_items(Vec::new()));
            self.publish(TranscriptSnapshotsLoaded).await;
            return;
        };
        // The store returns newest first; a picker reads top-down, so the
        // order is kept and nothing is reversed.
        let rows = crate::transcript_snapshot_picker_actions::build_rows(&snapshots);
        cell.update(|picker| picker.selection.set_items(rows));
        // Strictly after the cell write: a reader woken by the event sees
        // the fresh rows.
        self.publish(TranscriptSnapshotsLoaded).await;
    }
}

impl SessionStoreActor {
    /// Re-reads every live session's snapshot count from the store and
    /// replaces the counts cell with the whole map.
    ///
    /// One grouped query answers the sidebar's marker for every row, and a
    /// wholesale replace means no parent's count can go stale independently
    /// of the rest. Called at startup and after every write that can change
    /// the set of snapshots. A failed read leaves the cell as it was: the
    /// previous answer is better than none, and the next change re-reads.
    pub(crate) async fn refresh_transcript_snapshot_counts(&self) {
        let Some(cell) = self
            .services
            .slices
            .reader::<TranscriptSnapshotCounts>(&transcript_snapshot_counts_slot())
        else {
            return;
        };
        let Ok(counts) = self
            .services
            .session_store
            .transcript_snapshot_counts()
            .await
        else {
            return;
        };
        cell.update(|current| current.0 = counts);
        // Strictly after the cell write: a reader woken by the event sees
        // the fresh map.
        self.publish(TranscriptSnapshotCountsLoaded).await;
    }
}
