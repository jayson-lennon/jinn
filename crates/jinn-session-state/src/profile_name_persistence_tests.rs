//! Persistence tests for a session's profile name: the field survives the
//! snapshot roundtrip, reads as absent on blobs written before it existed,
//! and is not written at all while a session names no profile.

#![allow(clippy::expect_used, reason = "test code")]

use crate::ChatSessionState;
use crate::snapshot::SessionSnapshotMetadata;

/// Metadata from a real session capture, so the test exercises the same
/// construction production does.
fn metadata() -> SessionSnapshotMetadata {
    ChatSessionState::new().capture_snapshot().metadata
}

#[rstest::rstest]
fn the_profile_name_rides_the_session_core_roundtrip() {
    // Given a live session that names the profile it was loaded from.
    let mut session = ChatSessionState::new();
    session.set_profile_name(Some("review".to_owned()));

    // When capturing a snapshot and rebuilding core from it.
    let snapshot = session.capture_snapshot();
    let restored = crate::SessionCore::from(snapshot.metadata);

    // Then the restored session still names the profile.
    assert_eq!(restored.storage.profile_name, Some("review".to_owned()));
}

#[rstest::rstest]
fn pre_profile_metadata_loads_with_no_profile_name() {
    // Given metadata JSON written before the profile name existed.
    let mut value = serde_json::to_value(metadata()).expect("serialize");
    let value = value.as_object_mut().expect("object").clone();
    assert!(!value.contains_key("profile_name"));

    // When deserializing.
    let loaded: SessionSnapshotMetadata =
        serde_json::from_value(serde_json::Value::Object(value)).expect("pre-name metadata");

    // Then the load succeeds with no name, rather than failing.
    assert_eq!(loaded.profile_name, None);
}

#[rstest::rstest]
fn a_session_naming_no_profile_omits_the_key_entirely() {
    // Given a session that has never had a profile loaded onto it.
    let metadata = metadata();
    assert_eq!(metadata.profile_name, None);

    // When serializing.
    let json = serde_json::to_string(&metadata).expect("serialize");

    // Then the key is omitted, so a blob is byte-identical to one written
    // before the profile name existed.
    assert!(!json.contains("profile_name"));
}

#[rstest::rstest]
fn setting_no_name_forgets_the_profile() {
    // Given a session that names a profile.
    let mut session = ChatSessionState::new();
    session.set_profile_name(Some("review".to_owned()));

    // When the name is cleared.
    session.set_profile_name(None);

    // Then the session names none.
    assert_eq!(session.profile_name(), None);
}
