//! Session identity vocabulary shared across session contracts.

use serde::{Deserialize, Serialize};

/// How a session came into being.
///
/// A session's place in the tree is represented separately by its parent ID and
/// fork ordinal; this enum records the kind of creation path.
///
/// Serializes as `"bot"`. The pre-rename spelling `"attendant"` still
/// deserializes, so sessions persisted before the rename load intact;
/// anything written back carries the new name.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionOrigin {
    /// Created by the user, including restart restoration of an existing session.
    #[default]
    User,
    /// Created by forking an existing session.
    Fork,
    /// Spawned as a child session by another session.
    Subagent,
    /// A peer session that references a parent and re-runs when the parent's
    /// turn completes. Inherits the parent's environment but never its
    /// conversation, and reports what it concludes back to the user.
    #[serde(alias = "attendant")]
    Bot,
    /// Created by a scripted `POST /run`: a one-shot provider call whose
    /// parent, when the caller was a session, is provenance only.
    ///
    /// Not the pre-v19 `is_automated` column: that flag was removed, and a
    /// row still carrying it loads as an ordinary user session. This is
    /// the origin enum's own kind, persisted inside the metadata blob.
    Automated,
    /// A snapshot a Freehand session takes of its own history just before
    /// the model's edit to `transcript.json` is adopted.
    ///
    /// A record of what the context was, never a session that runs: it is
    /// hidden from every listing and reachable only through the snapshot
    /// picker of the live session it is parented to.
    SelfEdit,
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

    use super::SessionOrigin;

    #[rstest::rstest]
    fn session_origin_defaults_to_user() {
        // Given no explicit origin.

        // When creating the default origin.
        let origin = SessionOrigin::default();

        // Then the session was created by the user.
        assert_eq!(origin, SessionOrigin::User);
    }

    #[rstest::rstest]
    #[case(SessionOrigin::User, "\"user\"")]
    #[case(SessionOrigin::Fork, "\"fork\"")]
    #[case(SessionOrigin::Subagent, "\"subagent\"")]
    #[case(SessionOrigin::Bot, "\"bot\"")]
    #[case(SessionOrigin::Automated, "\"automated\"")]
    #[case(SessionOrigin::SelfEdit, "\"self_edit\"")]
    fn session_origin_serializes_as_snake_case(
        #[case] origin: SessionOrigin,
        #[case] expected: &str,
    ) {
        // Given a session origin.

        // When serializing it.
        let json = serde_json::to_string(&origin).unwrap();

        // Then the JSON uses the snake_case variant name.
        assert_eq!(json, expected);
    }

    #[rstest::rstest]
    #[case("\"user\"", SessionOrigin::User)]
    #[case("\"fork\"", SessionOrigin::Fork)]
    #[case("\"subagent\"", SessionOrigin::Subagent)]
    #[case("\"bot\"", SessionOrigin::Bot)]
    #[case("\"automated\"", SessionOrigin::Automated)]
    #[case("\"self_edit\"", SessionOrigin::SelfEdit)]
    fn session_origin_deserializes_from_snake_case(
        #[case] raw: &str,
        #[case] expected: SessionOrigin,
    ) {
        // Given a persisted snake_case origin name.

        // When deserializing it.
        let origin: SessionOrigin = serde_json::from_str(raw).unwrap();

        // Then the expected origin is restored.
        assert_eq!(origin, expected);
    }

    #[rstest::rstest]
    fn a_metadata_blob_without_an_origin_still_loads_as_user() {
        // Given a metadata blob persisted before any origin was recorded.
        #[derive(serde::Deserialize)]
        struct Metadata {
            #[serde(default)]
            origin: SessionOrigin,
        }
        let raw = r#"{"title":"old session"}"#;

        // When the origin field is absent and the blob is read as defaulted.
        let metadata: Metadata = serde_json::from_str(raw).unwrap();

        // Then it loads intact as a user session.
        assert_eq!(metadata.origin, SessionOrigin::User);
    }

    #[rstest::rstest]
    #[case("\"attendant\"", SessionOrigin::Bot)]
    #[case("\"bot\"", SessionOrigin::Bot)]
    fn session_origin_deserializes_the_legacy_attendant_spelling_as_bot(
        #[case] raw: &str,
        #[case] expected: SessionOrigin,
    ) {
        // Given a persisted origin spelled the pre-rename way.

        // When deserializing it.
        let origin: SessionOrigin = serde_json::from_str(raw).unwrap();

        // Then it restores as a bot.
        assert_eq!(origin, expected);
    }
}
