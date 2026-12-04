//! Lightweight session metadata and archived tree projections.

use jiff::Timestamp;
use jinn_core_types::SessionId;
use jinn_core_types::WorkingInterval;
use serde::{Deserialize, Serialize};

use crate::SessionState;
use marked_path::{Absolute, MarkedPathBuf};

/// Lightweight metadata used to build a session index without full history.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionSummary {
    /// Unique identifier for this session.
    pub session_id: SessionId,
    /// Human-readable title.
    #[serde(default = "default_title")]
    pub title: String,
    /// When this session was last modified.
    pub updated_at: Timestamp,
    /// When this session was created.
    #[serde(default = "default_timestamp")]
    pub created_at: Timestamp,
    /// Whether this session is loaded in memory or archived.
    #[serde(default = "default_session_state")]
    pub session_state: SessionState,
    /// Whether this session belongs to the sidebar's Library section.
    ///
    /// Membership is orthogonal to `session_state`: a member stays listed in
    /// the Library whether loaded or archived.
    #[serde(default)]
    pub in_library: bool,
    /// Whether the session is a bot (`origin == Bot`).
    ///
    /// Persisted alongside the other scalar columns so the library-members
    /// query can serve it without parsing the metadata blob the origin lives
    /// in; the Library section tints bot members with the bots color.
    #[serde(default)]
    pub is_bot: bool,
    /// Whether the session is a transcript snapshot (`origin == SelfEdit`).
    ///
    /// Snapshots are hidden rows: they are reachable only through the live
    /// session's `gs` picker, so the surfaces that enumerate the store —
    /// the archive picker, the Library, and the model's session search —
    /// drop them. Tree closure, pruning, and teardown still see them, since
    /// archiving a session takes its snapshots and a stale one must be
    /// prunable.
    #[serde(default)]
    pub is_snapshot: bool,
    /// Parent session ID, or `None` for a root session.
    #[serde(default)]
    pub parent_session: Option<SessionId>,
    /// Project directory associated with this session.
    #[serde(default)]
    pub project: Option<MarkedPathBuf<Absolute>>,
}

fn default_title() -> String {
    "Untitled Session".to_owned()
}

fn default_timestamp() -> Timestamp {
    Timestamp::now()
}

fn default_session_state() -> SessionState {
    SessionState::Loaded
}

/// A lightweight snapshot of an archived session's aggregate statistics.
#[derive(Debug, Clone)]
pub struct FrozenTreeNode {
    /// The archived session's ID.
    pub session_id: SessionId,
    /// Parent session ID, or `None` for a root session.
    pub parent_session_id: Option<SessionId>,
    /// Total tokens sent across requests in this session.
    pub total_sent: u64,
    /// Total tokens received across responses in this session.
    pub total_received: u64,
    /// Total cost in USD across requests in this session.
    pub total_cost: f64,
    /// Total user-message turns in this session.
    pub total_turns: u32,
    /// Effective sent total.
    pub effective_sent: u64,
    /// Sum of provider-reported prompt-token counts.
    pub measured_sent: u64,
    /// Sum of provider-reported cache-hit counts.
    pub cached_total: u64,
    /// The archived session's wall-clock working intervals.
    ///
    /// Carried on the frozen node so archiving a member does not shrink the
    /// tree's working time: the aggregate unions members' intervals, and a
    /// node that dropped them would take its share with it.
    pub working_intervals: Vec<WorkingInterval>,
}

#[cfg(test)]
mod tests {
    #![allow(
        clippy::expect_used,
        clippy::panic,
        clippy::unreachable,
        clippy::indexing_slicing,
        reason = "test code"
    )]

    use super::*;

    #[rstest::rstest]
    fn summary_defaults_missing_legacy_fields() {
        // Given summary JSON without optional legacy fields.
        let json = r#"{"session_id":"00000000-0000-0000-0000-000000000001","updated_at":"2024-01-01T00:00:00Z"}"#;

        // When deserialized.
        let summary: SessionSummary = serde_json::from_str(json).expect("deserialize");

        // Then all optional fields receive their compatibility defaults.
        assert_eq!(summary.title, "Untitled Session");
        assert_eq!(summary.session_state, SessionState::Loaded);
        assert!(!summary.in_library);
        assert!(summary.parent_session.is_none());
        assert!(summary.project.is_none());
    }

    #[rstest::rstest]
    fn summary_roundtrips_project_metadata() {
        // Given a summary with project and parent metadata.
        let session_id = SessionId::new();
        let parent_id = SessionId::new();
        let project_dir = jinn_testutil::tempdir();
        let project = project_dir
            .path
            .join("repo")
            .expect("temp root joins a bare name");
        let summary = SessionSummary {
            session_id: session_id.clone(),
            title: "Child".to_owned(),
            updated_at: Timestamp::UNIX_EPOCH,
            created_at: Timestamp::UNIX_EPOCH,
            session_state: SessionState::Loaded,
            in_library: false,
            is_bot: false,
            is_snapshot: false,
            parent_session: Some(parent_id.clone()),
            project: Some(project.clone()),
        };

        // When serialized and deserialized.
        let json = serde_json::to_string(&summary).expect("serialize");
        let restored: SessionSummary = serde_json::from_str(&json).expect("deserialize");

        // Then the complete projection survives.
        assert_eq!(restored.session_id, session_id);
        assert_eq!(restored.parent_session, Some(parent_id));
        assert_eq!(restored.project, Some(project));
        assert_eq!(restored.title, "Child");
    }
}
