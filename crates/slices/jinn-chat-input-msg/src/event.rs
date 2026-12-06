//! Events produced when a chat entry is added to the conversation.

use serde::{Deserialize, Serialize};

use jinn_core_types::{ChatEntry, SessionId};
use jinn_slices::BusMessage;

/// A chat entry was added to the conversation history.
#[derive(Debug, Clone, Serialize, Deserialize, trouper::schema::Event)]
#[schema(description = "A chat entry was added to the conversation history.")]
pub struct ChatEntrySubmitted {
    /// The session this entry belongs to.
    pub session_id: SessionId,
    /// The chat entry that was added.
    pub entry: ChatEntry,
}

impl BusMessage for ChatEntrySubmitted {}

/// A session's human-typed message is on hold: a `user_prompt_submit` hook
/// is running for it.
///
/// Published once when the hold starts. Until the matching
/// [`MessageHoldEnded`], the message is in no history, the session's phase
/// stays `Idle`, and no turn exists for it. A surface learns the hold
/// from this event and keeps no hook state of its own.
#[derive(Debug, Clone, Serialize, Deserialize, trouper::schema::Event)]
#[schema(description = "A user_prompt_submit hook is holding a session's message.")]
pub struct MessageHoldBegan {
    /// The session whose message is held.
    pub session_id: SessionId,
}

impl BusMessage for MessageHoldBegan {}

/// A session's message hold settled — the last hook replied, the hold was
/// cancelled, or a hook failed.
///
/// `error` is `Some` when nothing is sent: the message was aborted (a
/// hook said `continue: false`, a hook failed, or the user cancelled —
/// though a cancel carries no reason and pushes no history entry). A
/// surface that showed the held message clears it on this event.
#[derive(Debug, Clone, Serialize, Deserialize, trouper::schema::Event)]
#[schema(description = "A session's message hold settled.")]
pub struct MessageHoldEnded {
    /// The session whose hold settled.
    pub session_id: SessionId,
    /// Why nothing was sent, when nothing was.
    pub error: Option<String>,
}

impl BusMessage for MessageHoldEnded {}
