//! Export crossing contracts.
//!
//! The EXPORT surface of the export slice: the command that asks the slice to
//! write a session to a file, and the events it publishes once the attempt is
//! over. The chat-input slice's `/export` slash command depends on this crate
//! to construct the command; the export slice's actor consumes it over the
//! `jinn.export` trouper topic; the remote slice's `POST /export` publishes
//! the same command and awaits one of the two events.
//!
//! Two pure helpers live here as well, because two slices need them and a
//! slice may not depend on another slice's implementation crate:
//!
//! - [`path`] — the destination rules (default-name ladder, `~`, relative
//!   paths). The one copy; the export slice re-exports it.
//! - [`lookup`] — "where is this session's working directory", answered from
//!   live state first and the session store second.
//!
//! The export format trait, the document model, and the renderers stay
//! internal to the `jinn-export` slice.

pub mod lookup;
pub mod path;

pub use jinn_core_types::SessionId;

use marked_path::{Absolute, MarkedPathBuf};
use serde::{Deserialize, Serialize};

/// Ask the export slice to write a session to a file.
///
/// Published by the `/export` slash command. The `path` is what the user
/// typed, resolved against the session's working directory by the export
/// actor: an empty path selects a default filename, an absolute path is used
/// as given, and a relative path is joined onto the session's cwd. The
/// format is chosen from the resolved path's extension.
///
/// The actor snapshots the session under the state read lock, releases it,
/// then renders and writes on a blocking worker. Success pushes a transient
/// chat notice naming the written file and publishes [`ExportCompleted`];
/// failure pushes an `Error` chat entry on the session.
#[derive(Debug, Clone, Serialize, Deserialize, trouper::schema::Command)]
#[schema(description = "Ask the export slice to write a session to a file.")]
pub struct ExportSessionToFile {
    /// The session to export.
    pub session_id: SessionId,
    /// Destination path, as typed. Empty means "pick a default filename".
    pub path: MarkedPathBuf<Absolute>,
}

impl jinn_slices::BusMessage for ExportSessionToFile {}

/// The export slice finished writing a session to disk.
///
/// Broadcast after a successful write so interested parties (a status hint,
/// a test) can react without polling the filesystem. Failures do not publish
/// this; they surface as an `Error` chat entry on the target session instead,
/// which the user can see without a subscriber.
#[derive(Debug, Clone, Serialize, Deserialize, trouper::schema::Event)]
#[schema(description = "The export slice finished writing a session to disk.")]
pub struct ExportCompleted {
    /// The session that was exported.
    pub session_id: SessionId,
    /// The path the document was written to.
    pub path: MarkedPathBuf<Absolute>,
}

impl jinn_slices::BusMessage for ExportCompleted {}

/// Why an export attempt produced no file.
///
/// Carried on [`ExportFailed`] so a caller that is not reading the chat can
/// map the outcome to its own answer without parsing a sentence. The
/// vocabulary mirrors the export slice's write-error enum, one variant each.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExportFailureReason {
    /// No loaded session and no stored session carries the id.
    UnknownSession,
    /// The destination's extension names no renderer.
    UnsupportedExtension,
    /// The destination argument could not be resolved to a path.
    ResolvePath,
    /// The rendered file could not be written.
    Write,
    /// The blocking worker panicked before producing a result.
    WorkerPanicked,
}

/// The export slice attempted a session and wrote no file.
///
/// Published beside the `Error` chat entry the user sees, so a party that
/// asked over the bus — `POST /export` — gets an answer it can await.
/// [`ExportCompleted`] and this event are mutually exclusive: exactly one
/// is published per `ExportSessionToFile`.
#[derive(Debug, Clone, Serialize, Deserialize, trouper::schema::Event)]
#[schema(description = "The export slice failed to write a session to a file.")]
pub struct ExportFailed {
    /// The session that was to be exported.
    pub session_id: SessionId,
    /// Which stage failed.
    pub reason: ExportFailureReason,
    /// The human-readable sentence, the same text the chat entry carries.
    pub sentence: String,
}

impl jinn_slices::BusMessage for ExportFailed {}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

    use super::*;
    use jinn_testutil::volume_root;

    #[rstest::rstest]
    #[test]
    fn roundtrips_through_json() {
        // Given a command naming a session and a destination path.
        let dir = jinn_testutil::tempdir();
        let expected = dir
            .path
            .join("out.html")
            .expect("temp root joins a bare name");
        let session_id = SessionId::new();
        let cmd = ExportSessionToFile {
            session_id: session_id.clone(),
            path: expected.clone(),
        };

        // When serializing and deserializing.
        let json = serde_json::to_string(&cmd).expect("serialize");
        let back: ExportSessionToFile = serde_json::from_str(&json).expect("deserialize");

        // Then the roundtrip preserves both fields.
        assert_eq!(back.session_id, session_id);
        assert_eq!(back.path, expected);
    }

    #[rstest::rstest]
    #[test]
    fn deserializes_from_json_payload() {
        // Given a JSON payload shaped like a bridge relay's deserialized
        // body, naming an absolute path built from the volume root.
        let expected = volume_root()
            .join_all(["tmp", "notes", "session.md"])
            .expect("bare-name joins keep the base absolute");
        let payload = serde_json::json!({
            "session_id": "01933dc5-2b14-7e21-8f52-3d1d8f4e7f9a",
            "path": expected.to_string(),
        });

        // When deserializing into the command.
        let msg: ExportSessionToFile = serde_json::from_value(payload).unwrap();

        // Then the fields carry through.
        assert_eq!(
            msg.session_id.to_string(),
            "01933dc5-2b14-7e21-8f52-3d1d8f4e7f9a"
        );
        assert_eq!(msg.path, expected);
    }

    #[rstest::rstest]
    #[test]
    fn command_schema_def_carries_name_kind_and_fields() {
        // Given the command's schema definition.
        let schema = <ExportSessionToFile as trouper::schema::Schema>::schema_def();

        // When inspecting its name, kind, and fields.
        // Then it is a command named ExportSessionToFile with both fields.
        assert_eq!(schema.name, "ExportSessionToFile");
        assert!(matches!(schema.kind, trouper::schema::SchemaKind::Command));
        let names: Vec<&str> = schema.fields.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(names, vec!["session_id", "path"]);
    }

    #[rstest::rstest]
    #[case(ExportFailureReason::UnknownSession, "unknown_session")]
    #[case(ExportFailureReason::UnsupportedExtension, "unsupported_extension")]
    #[case(ExportFailureReason::ResolvePath, "resolve_path")]
    #[case(ExportFailureReason::Write, "write")]
    #[case(ExportFailureReason::WorkerPanicked, "worker_panicked")]
    fn failure_reason_roundtrips_through_json(
        #[case] reason: ExportFailureReason,
        #[case] spelling: &str,
    ) {
        // Given a failure event carrying the reason.
        let event = ExportFailed {
            session_id: SessionId::new(),
            reason,
            sentence: "no exporter for .txt (supported: .html, .htm, .md, .markdown)".to_owned(),
        };

        // When serializing it.
        let json = serde_json::to_value(&event).expect("serialize");

        // Then the reason is spelled as its snake_case name on the wire.
        assert_eq!(
            json.get("reason").and_then(serde_json::Value::as_str),
            Some(spelling)
        );
        // And it deserializes back to the same event.
        let back: ExportFailed = serde_json::from_value(json).expect("deserialize");
        assert_eq!(back.reason, reason);
        assert_eq!(back.session_id, event.session_id);
        assert_eq!(back.sentence, event.sentence);
    }

    #[rstest::rstest]
    #[test]
    fn failure_event_schema_def_is_an_event() {
        // Given the failure event's schema definition.
        let schema = <ExportFailed as trouper::schema::Schema>::schema_def();

        // When inspecting its name and kind.
        // Then it is an event named ExportFailed with all three fields.
        assert_eq!(schema.name, "ExportFailed");
        assert!(matches!(schema.kind, trouper::schema::SchemaKind::Event));
        let names: Vec<&str> = schema.fields.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(names, vec!["session_id", "reason", "sentence"]);
    }

    #[rstest::rstest]
    #[test]
    fn event_schema_def_is_an_event() {
        // Given the event's schema definition.
        let schema = <ExportCompleted as trouper::schema::Schema>::schema_def();

        // When inspecting its kind.
        // Then it is an event, not a command.
        assert_eq!(schema.name, "ExportCompleted");
        assert!(matches!(schema.kind, trouper::schema::SchemaKind::Event));
    }
}
