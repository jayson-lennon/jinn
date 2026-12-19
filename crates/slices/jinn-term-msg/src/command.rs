//! Request messages the coordinator actor answers.

use serde::{Deserialize, Serialize};
use std::sync::Arc;

use jinn_core_types::SessionId;
use jinn_slices::BusMessage;

use crate::TermExitInfo;
use marked_path::{Absolute, MarkedPathBuf};

/// Who may send input to the session right now.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum ControlHolder {
    /// The agent (tool calls) may send input.
    #[default]
    Agent,
    /// The user took over from the terminal tab; agent input is refused.
    User,
}

/// Outcome of a settle wait for a spawn or send.
#[derive(Debug, Clone, Serialize, Deserialize, trouper::schema::Event)]
#[schema(description = "A settled terminal screen capture.")]
pub struct TermScreen {
    /// The rendered screen (plain text, trailing blank rows trimmed).
    pub screen: String,
    /// Set when the process exited during (or before) this call.
    pub exited: Option<TermExitInfo>,
}

/// Spawn a new interactive session running `command`.
///
/// One terminal per chat session: a spawn for a session that already has a
/// live terminal kills the old one first (reported in the outcome). The
/// terminal overlay and sidebar symbol are keyed by this chat session id —
/// it *is* the terminal's identity; there is no separate term id.
#[derive(Debug, Clone, Serialize, Deserialize, trouper::schema::Command)]
#[schema(description = "Spawn an interactive pty session for a chat session.")]
pub struct SpawnTerm {
    /// The chat session that owns this terminal.
    pub chat_session_id: SessionId,
    /// Shell command to run (passed to `bash -c`).
    pub command: String,
    /// Working directory for the child.
    pub cwd: MarkedPathBuf<Absolute>,
    /// Requested pty size (rows, cols).
    pub size: (u16, u16),
}

/// Outcome of a [`SpawnTerm`] request.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum SpawnTermOutcome {
    /// Session created; screen captured after the initial settle.
    Started {
        /// The post-settle screen.
        screen: TermScreen,
        /// Set when this spawn killed the chat session's previous terminal —
        /// the caller must surface it so the agent knows the old program died.
        killed_previous: Option<KilledPrevious>,
    },
    /// The command failed to spawn (e.g. binary not found).
    Failed(String),
}

/// What happened to a chat session's previous terminal when a new one took
/// its place (one terminal per chat session).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, trouper::schema::Event)]
#[schema(description = "The replaced terminal's exit info.")]
pub struct KilledPrevious {
    /// Captured exit info from the kill.
    pub exited: TermExitInfo,
}

/// Send input to a session and wait for the screen to settle.
#[derive(Debug, Clone, Serialize, Deserialize, trouper::schema::Command)]
#[schema(description = "Send text/keys to a session's pty and wait for settle.")]
pub struct SendTermInput {
    /// The chat session whose terminal receives the input.
    pub chat_session_id: SessionId,
    /// Verbatim text to type (`None` = don't type text).
    pub text: Option<String>,
    /// Named keys to press, in order.
    pub keys: Vec<String>,
    /// Whether to press enter after text/keys.
    pub enter: bool,
}

/// Outcome of a [`SendTermInput`] request.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum SendTermOutcome {
    /// Input written; screen settled.
    Sent(TermScreen),
    /// The user holds control — nothing was written; no screen is returned
    /// (the user's terminal is theirs to read). The caller must fail the
    /// tool call with the wait notice.
    UserHasControl,
    /// The session id is unknown.
    UnknownSession,
    /// The session already exited; screen plus captured exit info.
    Exited(TermScreen),
}

/// Kill a session (its whole process group) and collect the final state.
#[derive(Debug, Clone, Serialize, Deserialize, trouper::schema::Command)]
#[schema(description = "Kill a chat session's pty process group.")]
pub struct KillTerm {
    /// The chat session whose terminal is killed.
    pub chat_session_id: SessionId,
}

/// Outcome of a [`KillTerm`] request.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum KillTermOutcome {
    /// The session was killed (or had already exited — kill is idempotent).
    Killed {
        /// Final rendered screen.
        screen: String,
        /// Transcript tail (sequence of observed screens).
        transcript_tail: String,
        /// Captured exit info.
        exited: TermExitInfo,
    },
    /// The session id is unknown.
    UnknownSession,
}

/// Ask whether a chat session's terminal is still running.
///
/// Answered from the coordinator's own map, with no settle wait, so it is
/// cheap to poll while a caller lets a program run on its own.
#[derive(Debug, Clone, Serialize, Deserialize, trouper::schema::Command)]
#[schema(description = "Ask whether a chat session's terminal is still running.")]
pub struct TermLiveness {
    /// The chat session whose terminal is asked about.
    pub chat_session_id: SessionId,
}

/// Outcome of a [`TermLiveness`] ask.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum TermLivenessOutcome {
    /// The program is running and the agent may still send it input.
    #[default]
    Running,
    /// The program is running, but the user holds control of the terminal.
    UserHasControl,
    /// The program exited, or this session never had a terminal.
    Exited,
}

impl BusMessage for SendTermKey {}

/// Resize a session's pty + emulator to the terminal overlay's inner rect.
///
/// Published by the render layer when the terminal overlay's inner rect
/// changes. Fire-and-forget; the actor clamps to sane bounds.
#[derive(Debug, Clone, Serialize, Deserialize, trouper::schema::Command)]
#[schema(description = "Resize a session's pty and emulator.")]
pub struct ResizeTerm {
    /// The chat session whose terminal resizes. `None` is a no-op (the
    /// render layer always names the active session; it never broadcasts).
    pub chat_session_id: Option<SessionId>,
    /// New size as `(rows, cols)`.
    pub size: (u16, u16),
}

impl BusMessage for ResizeTerm {}

/// Forward one key event's bytes to a chat session's pty (user control mode).
///
/// Fire-and-forget: keystrokes must not queue behind screen settle waits.
#[derive(Debug, Clone, Serialize, Deserialize, trouper::schema::Command)]
#[schema(description = "Forward one key event's bytes to a session's pty.")]
pub struct SendTermKey {
    /// The chat session whose terminal receives the bytes.
    pub chat_session_id: SessionId,
    /// Encoded key bytes to write.
    pub bytes: Vec<u8>,
}

impl BusMessage for SpawnTerm {}

impl BusMessage for SpawnTermOutcome {}

impl trouper::schema::Schema for SpawnTermOutcome {
    fn schema_def() -> trouper::schema::SchemaDef {
        trouper::schema::SchemaDef {
            name: "SpawnTermOutcome".to_owned(),
            kind: trouper::schema::SchemaKind::Event,
            fields: vec![],
            description: Some("Reply payload for the spawn ask.".to_owned()),
        }
    }
}

impl trouper::envelope::PayloadValue for SpawnTermOutcome {
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn field(&self, _name: &str) -> Option<String> {
        None
    }

    fn to_json_bytes(&self) -> Arc<[u8]> {
        trouper::envelope::payload_value_json_bytes(self)
    }

    fn clone_value(&self) -> Box<dyn trouper::envelope::PayloadValue> {
        Box::new(self.clone())
    }
}

impl BusMessage for KilledPrevious {}

impl BusMessage for SendTermInput {}

impl BusMessage for SendTermOutcome {}

impl trouper::schema::Schema for SendTermOutcome {
    fn schema_def() -> trouper::schema::SchemaDef {
        trouper::schema::SchemaDef {
            name: "SendTermOutcome".to_owned(),
            kind: trouper::schema::SchemaKind::Event,
            fields: vec![],
            description: Some("Reply payload for the send-input ask.".to_owned()),
        }
    }
}

impl trouper::envelope::PayloadValue for SendTermOutcome {
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn field(&self, _name: &str) -> Option<String> {
        None
    }

    fn to_json_bytes(&self) -> Arc<[u8]> {
        trouper::envelope::payload_value_json_bytes(self)
    }

    fn clone_value(&self) -> Box<dyn trouper::envelope::PayloadValue> {
        Box::new(self.clone())
    }
}

impl BusMessage for KillTerm {}

impl BusMessage for KillTermOutcome {}

impl BusMessage for TermLiveness {}

impl BusMessage for TermLivenessOutcome {}

impl trouper::schema::Schema for TermLivenessOutcome {
    fn schema_def() -> trouper::schema::SchemaDef {
        trouper::schema::SchemaDef {
            name: "TermLivenessOutcome".to_owned(),
            kind: trouper::schema::SchemaKind::Event,
            fields: vec![],
            description: Some("Reply payload for the liveness ask.".to_owned()),
        }
    }
}

impl trouper::envelope::PayloadValue for TermLivenessOutcome {
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn field(&self, _name: &str) -> Option<String> {
        None
    }

    fn to_json_bytes(&self) -> Arc<[u8]> {
        trouper::envelope::payload_value_json_bytes(self)
    }

    fn clone_value(&self) -> Box<dyn trouper::envelope::PayloadValue> {
        Box::new(*self)
    }
}

impl trouper::schema::Schema for KillTermOutcome {
    fn schema_def() -> trouper::schema::SchemaDef {
        trouper::schema::SchemaDef {
            name: "KillTermOutcome".to_owned(),
            kind: trouper::schema::SchemaKind::Event,
            fields: vec![],
            description: Some("Reply payload for the kill ask.".to_owned()),
        }
    }
}

impl trouper::envelope::PayloadValue for KillTermOutcome {
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn field(&self, _name: &str) -> Option<String> {
        None
    }

    fn to_json_bytes(&self) -> Arc<[u8]> {
        trouper::envelope::payload_value_json_bytes(self)
    }

    fn clone_value(&self) -> Box<dyn trouper::envelope::PayloadValue> {
        Box::new(self.clone())
    }
}

impl BusMessage for TermScreen {}
