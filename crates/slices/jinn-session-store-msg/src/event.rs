//! Session-store events published after live-state transitions complete.

use jinn_core_types::SessionId;
use serde::{Deserialize, Serialize};

/// Emitted after a session is fully initialized and inserted into live state.
#[derive(Debug, Clone, Serialize, Deserialize, trouper::schema::Event)]
#[schema(description = "A session was loaded, initialized, and inserted into state.")]
pub struct SessionLoadCompleted {
    /// The fully initialized session's ID.
    pub session_id: SessionId,
}

impl SessionLoadCompleted {
    /// Returns the completed session ID.
    pub fn session_id(&self) -> &SessionId {
        &self.session_id
    }
}

impl jinn_slices::BusMessage for SessionLoadCompleted {}

/// Emitted once when startup hydration of the unarchived sessions ends.
///
/// Published strictly after the session map's hydration flag is cleared, on
/// every path that clears it: every saved session landed, there were none to
/// load, or the summary read failed. A push-only surface (the the web UI rail)
/// cannot read that flag the way the terminal's every-tick render does, so
/// this event is how it learns the loading indicator must come down.
#[derive(Debug, Clone, Serialize, Deserialize, trouper::schema::Event)]
#[schema(description = "Startup hydration of the unarchived sessions ended.")]
pub struct StartupHydrationFinished;

impl jinn_slices::BusMessage for StartupHydrationFinished {}

/// Emitted after the session picker's cell is written with the store's rows.
///
/// Published strictly after the cell write, on every path that writes it.
/// The terminal re-reads that cell on every frame and needs no announcement;
/// a push-only surface — the web UI's Archive picker — cannot, so this event
/// is how it learns fresh rows are there to be read.
#[derive(Debug, Clone, Serialize, Deserialize, trouper::schema::Event)]
#[schema(description = "The session picker's rows were written from the store.")]
pub struct SessionPickerEntriesLoaded;

impl jinn_slices::BusMessage for SessionPickerEntriesLoaded {}

/// The transcript-snapshot picker's rows were written from the store.
///
/// Like [`SessionPickerEntriesLoaded`], a bare announcement: the rows are in
/// the picker's cell, and a push-only surface learns through this event that
/// they are fresh.
#[derive(Debug, Clone, Serialize, Deserialize, trouper::schema::Event)]
#[schema(description = "The transcript-snapshot picker's rows were written from the store.")]
pub struct TranscriptSnapshotsLoaded;

impl jinn_slices::BusMessage for TranscriptSnapshotsLoaded {}

/// The set of transcript snapshots in the store changed: one was saved, or
/// some were deleted or archived.
///
/// A fact the writer that knows publishes — the session actor after a
/// snapshot save, the prune actor after a delete batch, the store after an
/// archive — and the store actor handles by refreshing the counts cell.
#[derive(Debug, Clone, Serialize, Deserialize, trouper::schema::Event)]
#[schema(description = "The store's set of transcript snapshots changed.")]
pub struct TranscriptSnapshotsChanged;

impl jinn_slices::BusMessage for TranscriptSnapshotsChanged {}

/// The transcript-snapshot counts cell was replaced from the store.
#[derive(Debug, Clone, Serialize, Deserialize, trouper::schema::Event)]
#[schema(description = "The transcript-snapshot counts were written from the store.")]
pub struct TranscriptSnapshotCountsLoaded;

impl jinn_slices::BusMessage for TranscriptSnapshotCountsLoaded {}

/// Emitted after a session's library membership changes.
///
/// Library membership is a durable flag on the session, so this event tells
/// consumers (the sidebar's Sessions and Library sections) that their view of
/// which sessions are members — and therefore which appear in which list — is
/// stale.
#[derive(Debug, Clone, Serialize, Deserialize, trouper::schema::Event)]
#[schema(description = "A session's library membership changed.")]
pub struct SessionLibraryMembershipChanged {
    /// The session whose membership changed.
    pub session_id: SessionId,
    /// The session's new membership state.
    pub in_library: bool,
}

impl jinn_slices::BusMessage for SessionLibraryMembershipChanged {}

/// A session's canvas binding changed — set to an artifact, swapped for
/// another, or cleared.
///
/// Published by the store actor once the binding is both in the session map
/// and persisted, so a consumer that reads the blob on this fact sees the
/// durable value.
#[derive(Debug, Clone, Serialize, Deserialize, trouper::schema::Event)]
#[schema(description = "A session's canvas artifact binding changed.")]
pub struct SessionCanvasChanged {
    /// The session whose binding changed.
    pub session_id: SessionId,
    /// The artifact now bound, or `None` when the binding was cleared.
    pub artifact: Option<String>,
}

impl jinn_slices::BusMessage for SessionCanvasChanged {}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

    use super::{
        SessionCanvasChanged, SessionLibraryMembershipChanged, SessionLoadCompleted,
        SessionPickerEntriesLoaded, StartupHydrationFinished, TranscriptSnapshotCountsLoaded,
        TranscriptSnapshotsChanged, TranscriptSnapshotsLoaded,
    };
    use jinn_core_types::SessionId;

    #[rstest::rstest]
    #[test]
    fn session_canvas_changed_round_trips() {
        // Given a binding set to an artifact, and one cleared.
        let set = SessionCanvasChanged {
            session_id: SessionId::new(),
            artifact: Some("/srv/page.html".to_owned()),
        };
        let cleared = SessionCanvasChanged {
            session_id: SessionId::new(),
            artifact: None,
        };

        // When each is serialized and deserialized.
        let set_json = serde_json::to_string(&set).unwrap();
        let restored_set: SessionCanvasChanged = serde_json::from_str(&set_json).unwrap();
        let cleared_json = serde_json::to_string(&cleared).unwrap();
        let restored_cleared: SessionCanvasChanged = serde_json::from_str(&cleared_json).unwrap();

        // Then each reads back as itself, and a cleared binding is `null`
        // on the wire rather than an absent key.
        assert_eq!(restored_set.artifact.as_deref(), Some("/srv/page.html"));
        assert!(restored_cleared.artifact.is_none());
        assert!(cleared_json.contains("\"artifact\":null"));
    }

    #[rstest::rstest]
    #[test]
    fn startup_hydration_finished_round_trips() {
        // Given the field-less event.
        let event = StartupHydrationFinished;

        // When it is serialized and deserialized.
        let json = serde_json::to_string(&event).unwrap();
        let restored: StartupHydrationFinished = serde_json::from_str(&json).unwrap();

        // Then the wire form is the bare unit, and it reads back as the event.
        assert_eq!(json, "null");
        let _: StartupHydrationFinished = restored;
    }

    #[rstest::rstest]
    #[test]
    fn transcript_snapshots_loaded_round_trips() {
        // Given the field-less event.
        let event = TranscriptSnapshotsLoaded;

        // When it is serialized and deserialized.
        let json = serde_json::to_string(&event).unwrap();
        let restored: TranscriptSnapshotsLoaded = serde_json::from_str(&json).unwrap();

        // Then the wire form is the bare unit, and it reads back as the event.
        assert_eq!(json, "null");
        let _: TranscriptSnapshotsLoaded = restored;
    }

    #[rstest::rstest]
    #[test]
    fn transcript_snapshots_changed_round_trips() {
        // Given the field-less event.
        let event = TranscriptSnapshotsChanged;

        // When it is serialized and deserialized.
        let json = serde_json::to_string(&event).unwrap();
        let restored: TranscriptSnapshotsChanged = serde_json::from_str(&json).unwrap();

        // Then the wire form is the bare unit, and it reads back as the event.
        assert_eq!(json, "null");
        let _: TranscriptSnapshotsChanged = restored;
    }

    #[rstest::rstest]
    #[test]
    fn transcript_snapshot_counts_loaded_round_trips() {
        // Given the field-less event.
        let event = TranscriptSnapshotCountsLoaded;

        // When it is serialized and deserialized.
        let json = serde_json::to_string(&event).unwrap();
        let restored: TranscriptSnapshotCountsLoaded = serde_json::from_str(&json).unwrap();

        // Then the wire form is the bare unit, and it reads back as the event.
        assert_eq!(json, "null");
        let _: TranscriptSnapshotCountsLoaded = restored;
    }

    #[rstest::rstest]
    #[test]
    fn session_picker_entries_loaded_round_trips() {
        // Given the field-less event.
        let event = SessionPickerEntriesLoaded;

        // When it is serialized and deserialized.
        let json = serde_json::to_string(&event).unwrap();
        let restored: SessionPickerEntriesLoaded = serde_json::from_str(&json).unwrap();

        // Then the wire form is the bare unit, and it reads back as the event.
        assert_eq!(json, "null");
        let _: SessionPickerEntriesLoaded = restored;
    }

    #[rstest::rstest]
    #[test]
    fn load_completed_roundtrips_session_id() {
        // Given a fully initialized session id.
        let event = SessionLoadCompleted {
            session_id: SessionId::new(),
        };

        // When serializing and deserializing the event.
        let json = serde_json::to_string(&event).unwrap();
        let restored: SessionLoadCompleted = serde_json::from_str(&json).unwrap();

        // Then the id survives unchanged.
        assert_eq!(restored.session_id, event.session_id);
    }

    #[rstest::rstest]
    #[test]
    fn library_membership_changed_roundtrips() {
        // Given a membership-change event.
        let event = SessionLibraryMembershipChanged {
            session_id: SessionId::new(),
            in_library: true,
        };

        // When serializing and deserializing the event.
        let json = serde_json::to_string(&event).unwrap();
        let restored: SessionLibraryMembershipChanged = serde_json::from_str(&json).unwrap();

        // Then both fields survive unchanged.
        assert_eq!(restored.session_id, event.session_id);
        assert!(restored.in_library);
    }
}
