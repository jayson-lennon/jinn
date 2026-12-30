//! Commands that mutate the chat input buffer.
//!
//! Insertion, deletion, submission, and clearing of the text
//! the user is composing.

use marked_path::{Absolute, MarkedPathBuf};

use serde::{Deserialize, Serialize};

use jinn_core_types::turn_identity::TurnToken;
use jinn_core_types::{ChatEntry, SessionId};
use jinn_slices::BusMessage;

/// Enqueue a user message for processing by the message queue.
///
/// Submitted instead of directly pushing a chat entry when the queue is active.
#[derive(Debug, Clone, Serialize, Deserialize, trouper::schema::Command)]
#[schema(description = "Enqueue a fully built user entry for dispatch.")]
pub struct EnqueueUserMessage {
    /// The session this message belongs to.
    pub session_id: SessionId,
    /// The fully constructed user chat entry (with display/expanded text).
    pub entry: ChatEntry,
    /// `true` only when a human typed this message into a composer — the
    /// terminal's input box, the web UI's composer, or a Discord thread.
    /// It is what a `user_prompt_submit` hook keys on, so every
    /// machine-written publisher (a bot wake-up, a subagent prompt,
    /// `POST /run`, `/send`, `tell_session`, the terminal screen push, the
    /// workflow picker) leaves it `false` and is never hooked. Three sites
    /// set it; a grep for `EnqueueUserMessage::human(` and
    /// `human_typed: true` finds exactly those.
    #[serde(default)]
    pub human_typed: bool,
}

impl EnqueueUserMessage {
    /// A machine-written enqueue: no `user_prompt_submit` hook runs for it.
    #[must_use]
    pub fn machine(session_id: SessionId, entry: ChatEntry) -> Self {
        Self {
            session_id,
            entry,
            human_typed: false,
        }
    }

    /// A human-typed enqueue, marked so a `user_prompt_submit` hook runs.
    #[must_use]
    pub fn human(session_id: SessionId, entry: ChatEntry) -> Self {
        Self {
            session_id,
            entry,
            human_typed: true,
        }
    }
}

impl BusMessage for EnqueueUserMessage {}

#[cfg(test)]
mod human_typed_tests {
    #![allow(clippy::expect_used, reason = "test code")]

    use super::*;

    #[rstest::rstest]
    #[test]
    fn a_message_whose_wire_form_omits_the_mark_is_not_human_typed() {
        // Given the JSON of an enqueue the way every machine-written
        // publisher and every recorded fixture sends it: no `human_typed`
        // key at all.
        let sent = EnqueueUserMessage::human(SessionId::new(), ChatEntry::user("wake up"));
        let mut wire = serde_json::to_value(&sent).expect("serializes");
        wire.as_object_mut()
            .expect("an object")
            .remove("human_typed");

        // When it is read back.
        let msg: EnqueueUserMessage = serde_json::from_value(wire).expect("the wire parses");

        // Then it is not human-typed, so no hook runs for it.
        assert!(!msg.human_typed);
    }

    #[rstest::rstest]
    #[test]
    fn a_machine_enqueue_is_not_human_typed() {
        // Given a machine-written enqueue.
        let msg = EnqueueUserMessage::machine(SessionId::new(), ChatEntry::user("wake up"));

        // When reading its mark.
        // Then it is off.
        assert!(!msg.human_typed);
    }

    #[rstest::rstest]
    #[test]
    fn a_human_enqueue_is_human_typed() {
        // Given a human-typed enqueue.
        let msg = EnqueueUserMessage::human(SessionId::new(), ChatEntry::user("hello"));

        // When reading its mark.
        // Then it is on, and survives the round trip through the wire.
        assert!(msg.human_typed);
        let back: EnqueueUserMessage =
            serde_json::from_str(&serde_json::to_string(&msg).expect("serializes"))
                .expect("parses");
        assert!(back.human_typed);
    }
}

/// Cancel the message hold a session is in, if any.
///
/// Published by a surface's escape gesture (the terminal's input box in
/// its held state). The session actor kills the running hook child,
/// sends nothing, pushes no error entry, and gives the message back to
/// the composer as it was before the hold.
#[derive(Debug, Clone, Serialize, Deserialize, trouper::schema::Command)]
#[schema(description = "Cancel the message hold a session is in.")]
pub struct CancelMessageHold {
    /// The session whose hold to cancel.
    pub session_id: SessionId,
}

impl BusMessage for CancelMessageHold {}

/// Enqueue a manual resume for a session: re-assemble current history and
/// re-send to the provider. Adds no user message.
///
/// Submitted instead of pushing a fresh user entry when the user wants to
/// resume after an error or after restarting the app mid-stream.
#[derive(Debug, Clone, Serialize, Deserialize, trouper::schema::Command)]
#[schema(description = "Resume dispatching turns for an idle session.")]
pub struct EnqueueResumeTurn {
    /// The session to resume.
    pub session_id: SessionId,
    /// The turn being resumed, when the resume targets a live one.
    ///
    /// Zero — no turn — asks the coordinator to resume the session's live
    /// turn if there is one, which is what the user-facing resume means
    /// after an error or a restart.
    #[serde(default)]
    pub turn: TurnToken,
}

impl BusMessage for EnqueueResumeTurn {}

/// Append a fragment to a session's steering buffer.
///
/// Submitted when the user picks STEER mode and the LLM is currently
/// mid-turn (phase != Idle). Fragments accumulate FIFO and are drained
/// into a single `User` entry at the next prompt-assembly boundary.
///
/// If submitted while phase == Idle, the chat-input layer is responsible
/// for routing to [`EnqueueUserMessage`] instead.
///
/// See `jinn_session_state::steering_buffer::SteeringBuffer`.
#[derive(Debug, Clone, Serialize, Deserialize, trouper::schema::Command)]
#[schema(description = "Append a steering fragment to a busy session.")]
pub struct SubmitSteeringMessage {
    /// The session whose steering buffer to append to.
    pub session_id: SessionId,
    /// The raw user-typed text to buffer.
    pub text: String,
}

impl BusMessage for SubmitSteeringMessage {}

/// Command: list the directory at `path` (already resolved absolute) for the
/// active session's `@path` popup.
///
/// `request_id` is the staleness token. The actor writes its result only when
/// this matches `frontend.file_picker.expected_request_id`, so an earlier,
/// slow read cannot overwrite a newer one.
#[derive(Debug, Clone, Serialize, Deserialize, trouper::schema::Command)]
#[schema(description = "List a directory for the file picker popup.")]
pub struct ListDirectory {
    /// The session whose popup this listing is for.
    pub session_id: SessionId,
    /// Resolved absolute directory to list.
    pub path: MarkedPathBuf<Absolute>,
    /// Monotonic id tying this request to the expected reply slot.
    pub request_id: u64,
}

impl BusMessage for ListDirectory {}
