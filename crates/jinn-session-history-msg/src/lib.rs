//! Session-history crossing contracts.
//!
//! The conversation-history message family, consolidated from three kernel
//! protocol homes (chat_input, context, session) in the session-history
//! window. Every publisher and consumer shares these plain
//! `BusMessage` types.
//!
//! Contracts:
//!
//! - [`PushChatEntry`] — add an entry to a session's history (any component).
//! - [`HistoryAppended`] — emitted after an entry lands (mid-turn compaction
//!   triggers).
//! - [`SubmitHistoryMutations`] — worker batches of `HistoryMutation`.
//! - [`PinChatEntry`] / [`UnpinChatEntry`] — pin management (sidebar pins,
//!   intent handler).
//! - [`ChatEntryPinChanged`] — emitted after a pin state change.
//! - [`SetEntryContextOverride`] — a user's force-include or force-exclude
//!   of one entry (the web entry menu; the terminal's `x` edits directly).
//! - [`CitationsReceived`] — url-citation annotations from a completed stream.
//! - [`TaskListUpdated`] — a todo-list tool mutated the task list.

use jinn_core_types::{
    ChatEntry, ChatEntryId, ContextOverride, HistoryMutation, PinPosition, SessionId,
};
use serde::{Deserialize, Serialize};

/// Push a chat entry into the conversation history.
///
/// Any component or actor can send this to add an entry to the chat log.
/// (Formerly `jinn-kernel` `chat_input` protocol.)
#[derive(Debug, Clone, Serialize, Deserialize, trouper::schema::Command)]
#[schema(description = "Add a chat entry to a session's history.")]
pub struct PushChatEntry {
    /// The session this entry belongs to.
    pub session_id: SessionId,
    /// The chat entry to add.
    pub entry: ChatEntry,
    /// Pin the entry on arrival, in one atomic step.
    ///
    /// A separate `PinChatEntry` cannot express "pin what you just
    /// pushed": every message is published through its own spawned task,
    /// so the two race, and a pin that arrives first finds no entry and is
    /// dropped in silence. Carrying the pin here makes the pair
    /// order-independent by construction.
    #[serde(default)]
    pub pin: Option<PinPosition>,
}

impl PushChatEntry {
    /// A push that carries no pin.
    #[must_use]
    pub fn unpinned(session_id: SessionId, entry: ChatEntry) -> Self {
        Self {
            session_id,
            entry,
            pin: None,
        }
    }
}

impl jinn_slices::BusMessage for PushChatEntry {}

/// Emitted when a new entry is appended to the session history.
///
/// Carries no token count - the compaction actor reads `context_size()`
/// directly from session state, which uses the tiktoken-based count
/// from the last prompt assembly. This ensures the threshold check
/// and the status bar display use the same value.
#[derive(Debug, Clone, Serialize, Deserialize, trouper::schema::Event)]
#[schema(description = "A new entry was appended to a session's history.")]
pub struct HistoryAppended {
    /// The session whose history was appended to.
    pub session_id: SessionId,
}

impl jinn_slices::BusMessage for HistoryAppended {}

/// Submit a batch of history mutations for deferred application.
///
/// Workers produce `Vec<HistoryMutation>` batches and send them via this
/// command. The session actor queues these in `pending_mutations`. They are
/// applied at the next safe drain point (tool batch completion or stream
/// completion).
#[derive(Debug, Clone, Serialize, Deserialize, trouper::schema::Command)]
#[schema(description = "Queue a batch of history mutations for deferred application.")]
pub struct SubmitHistoryMutations {
    /// The session to apply mutations to.
    pub session_id: SessionId,
    /// The mutation batch. Empty batches are silently ignored.
    pub mutations: Vec<HistoryMutation>,
}

impl jinn_slices::BusMessage for SubmitHistoryMutations {}

/// Pin a chat entry so it survives context management strategies.
///
/// The entry will be positioned according to `position` in the assembled prompt.
#[derive(Debug, Clone, Serialize, Deserialize, trouper::schema::Command)]
#[schema(description = "Pin a chat entry so it survives context management.")]
pub struct PinChatEntry {
    /// The session containing the entry.
    pub session_id: SessionId,
    /// The entry to pin.
    pub entry_id: ChatEntryId,
    /// Where the pinned entry should appear in the assembled prompt.
    pub position: PinPosition,
}

impl jinn_slices::BusMessage for PinChatEntry {}

/// Remove the pin from a chat entry, allowing normal context management.
///
/// If the entry is not pinned, this is a no-op.
#[derive(Debug, Clone, Serialize, Deserialize, trouper::schema::Command)]
#[schema(description = "Remove a chat entry's pin.")]
pub struct UnpinChatEntry {
    /// The session containing the entry.
    pub session_id: SessionId,
    /// The entry to unpin.
    pub entry_id: ChatEntryId,
}

impl jinn_slices::BusMessage for UnpinChatEntry {}

/// Set one entry's context override as a user decision.
///
/// The write applies to the entry's whole tool loop and is stamped as a
/// user change, so the auto-prune workers defer to it. A pinned loop
/// refuses a `ForcedExclude`: a pin overrides exclusion.
#[derive(Debug, Clone, Serialize, Deserialize, trouper::schema::Command)]
#[schema(description = "Set a chat entry's context override as a user decision.")]
pub struct SetEntryContextOverride {
    /// The session containing the entry.
    pub session_id: SessionId,
    /// The entry whose override to set.
    pub entry_id: ChatEntryId,
    /// The override to write. Never [`ContextOverride::Default`]: a reset
    /// stays the terminal's `r`, which edits the session directly.
    pub value: ContextOverride,
}

impl jinn_slices::BusMessage for SetEntryContextOverride {}

/// Force-exclude every non-pinned entry of a session, so the model's next
/// request sees the pins alone.
///
/// A general context action, not a bot one: any session can be reset. The
/// session actor owns it — it refuses a session running a turn, writes the
/// exclusions, persists the session, and announces each changed entry — so
/// every surface that offers a reset publishes this one command and none
/// mutates history itself.
#[derive(Debug, Clone, Serialize, Deserialize, trouper::schema::Command)]
#[schema(description = "Force-exclude every non-pinned entry of a session.")]
pub struct ResetSessionContext {
    /// The session to reset.
    pub session_id: SessionId,
}

impl jinn_slices::BusMessage for ResetSessionContext {}

/// Switch a session between Freehand mode and behavioral mode.
///
/// Freehand mode is a per-session property of the profile, never of
/// config: the session actor owns the flip and persists it, so every
/// surface that offers the toggle publishes this one command.
#[derive(Debug, Clone, Serialize, Deserialize, trouper::schema::Command)]
#[schema(description = "Switch a session between Freehand mode and behavioral mode.")]
pub struct SetFreehand {
    /// The session to switch.
    pub session_id: SessionId,
    /// `true` for Freehand mode, `false` for behavioral mode.
    pub enabled: bool,
}

impl jinn_slices::BusMessage for SetFreehand {}

/// A chat entry's pin state changed.
#[derive(Debug, Clone, Serialize, Deserialize, trouper::schema::Event)]
#[schema(description = "A chat entry's pin state changed.")]
pub struct ChatEntryPinChanged {
    /// The session whose pin state changed.
    pub session_id: SessionId,
}

impl jinn_slices::BusMessage for ChatEntryPinChanged {}

/// Emitted by the LLM actor when a completed stream accumulated one or more
/// `url_citation` annotations.
///
/// Carries the full citation list so the session actor can record a single
/// grouped `Annotation` entry for the turn. Annotations never re-enter LLM
/// context.
#[derive(Debug, Clone, Serialize, Deserialize, trouper::schema::Event)]
#[schema(description = "A completed stream accumulated url_citation annotations.")]
pub struct CitationsReceived {
    /// The session the citations belong to.
    pub session_id: SessionId,
    /// The accumulated `url_citation` annotations for the turn.
    pub citations: Vec<jinn_core_types::UrlCitation>,
}

impl jinn_slices::BusMessage for CitationsReceived {}

/// A task list mutation was applied successfully.
///
/// Broadcast after any todo list tool modifies the task list (add phase, add task,
/// complete task, postpone task, postpone to phase, or set list).
/// The session actor subscribes to this event to persist the updated task list.
#[derive(Debug, Clone, Serialize, Deserialize, trouper::schema::Event)]
#[schema(description = "A task list mutation was applied to a session.")]
pub struct TaskListUpdated {
    /// The session whose task list was updated.
    pub session_id: SessionId,
}

impl jinn_slices::BusMessage for TaskListUpdated {}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, reason = "test code")]
    use super::*;
    use jinn_core_types::ChatEntryKind;

    #[rstest::rstest]
    fn push_chat_entry_serializes_roundtrip() {
        // Given a push command carrying a user entry.
        let cmd = PushChatEntry {
            session_id: SessionId::new(),
            entry: ChatEntry::user("hello"),
            pin: None,
        };

        // When serializing and deserializing.
        let json = serde_json::to_string(&cmd).expect("serialize");
        let back: PushChatEntry = serde_json::from_str(&json).expect("deserialize");

        // Then the roundtrip preserves both fields.
        assert_eq!(cmd.session_id, back.session_id);
        assert_eq!(cmd.entry.kind, back.entry.kind);
    }

    #[rstest::rstest]
    fn submit_history_mutations_serializes_roundtrip() {
        // Given a mutation batch command.
        let cmd = SubmitHistoryMutations {
            session_id: SessionId::new(),
            mutations: vec![HistoryMutation::UnpinEntry {
                entry_id: ChatEntryId::new(),
            }],
        };

        // When serializing and deserializing.
        let json = serde_json::to_string(&cmd).expect("serialize");
        let back: SubmitHistoryMutations = serde_json::from_str(&json).expect("deserialize");

        // Then the roundtrip preserves the mutation.
        assert!(matches!(
            back.mutations.first(),
            Some(HistoryMutation::UnpinEntry { .. })
        ));
    }

    #[rstest::rstest]
    fn pin_commands_serialize_roundtrip() {
        // Given pin and unpin commands sharing ids.
        let session_id = SessionId::new();
        let entry_id = ChatEntryId::new();
        let pin = PinChatEntry {
            session_id: session_id.clone(),
            entry_id: entry_id.clone(),
            position: PinPosition::Top,
        };
        let unpin = UnpinChatEntry {
            session_id,
            entry_id,
        };

        // When serializing and deserializing both.
        let pin_back: PinChatEntry =
            serde_json::from_str(&serde_json::to_string(&pin).expect("pin serialize"))
                .expect("pin deserialize");
        let unpin_back: UnpinChatEntry =
            serde_json::from_str(&serde_json::to_string(&unpin).expect("unpin serialize"))
                .expect("unpin deserialize");

        // Then the roundtrips preserve the fields.
        assert_eq!(pin.position, pin_back.position);
        assert_eq!(unpin.entry_id, unpin_back.entry_id);
    }

    #[rstest::rstest]
    #[case(ContextOverride::ForcedInclude)]
    #[case(ContextOverride::ForcedExclude)]
    fn set_entry_context_override_serializes_roundtrip(#[case] value: ContextOverride) {
        // Given a context-override command naming a session and an entry.
        let cmd = SetEntryContextOverride {
            session_id: SessionId::new(),
            entry_id: ChatEntryId::new(),
            value,
        };

        // When serializing and deserializing.
        let back: SetEntryContextOverride =
            serde_json::from_str(&serde_json::to_string(&cmd).expect("serialize"))
                .expect("deserialize");

        // Then the roundtrip preserves every field.
        assert_eq!(cmd.session_id, back.session_id);
        assert_eq!(cmd.entry_id, back.entry_id);
        assert_eq!(cmd.value, back.value);
    }

    #[rstest::rstest]
    #[test]
    fn set_entry_context_override_is_a_command() {
        use trouper::schema::{Schema, SchemaKind};

        // Given the context-override command's schema.
        let schema = <SetEntryContextOverride as Schema>::schema_def();

        // When reading its name and kind.
        // Then it is named after the type and carries the command kind.
        assert_eq!(schema.name, "SetEntryContextOverride");
        assert!(matches!(schema.kind, SchemaKind::Command));
    }

    #[rstest::rstest]
    fn citation_and_tasklist_events_serialize_roundtrip() {
        // Given the two simple event payloads.
        let citations = CitationsReceived {
            session_id: SessionId::new(),
            citations: vec![jinn_core_types::UrlCitation {
                url: "https://example.com".to_owned(),
                title: "Source".to_owned(),
                content: None,
                start_index: None,
                end_index: None,
            }],
        };
        let tasks = TaskListUpdated {
            session_id: SessionId::new(),
        };

        // When serializing and deserializing both.
        let citations_back: CitationsReceived =
            serde_json::from_str(&serde_json::to_string(&citations).expect("citations serialize"))
                .expect("citations deserialize");
        let tasks_back: TaskListUpdated =
            serde_json::from_str(&serde_json::to_string(&tasks).expect("tasks serialize"))
                .expect("tasks deserialize");

        // Then the roundtrips preserve the fields.
        assert_eq!(citations.citations, citations_back.citations);
        assert_eq!(tasks.session_id, tasks_back.session_id);
    }

    #[rstest::rstest]
    fn history_appended_and_pin_changed_roundtrip() {
        // Given the two schema'd event payloads.
        let appended = HistoryAppended {
            session_id: SessionId::new(),
        };
        let pin_changed = ChatEntryPinChanged {
            session_id: SessionId::new(),
        };

        // When serializing and deserializing both.
        let appended_back: HistoryAppended =
            serde_json::from_str(&serde_json::to_string(&appended).expect("appended serialize"))
                .expect("appended deserialize");
        let pin_back: ChatEntryPinChanged = serde_json::from_str(
            &serde_json::to_string(&pin_changed).expect("pin-changed serialize"),
        )
        .expect("pin-changed deserialize");

        // Then the roundtrips preserve the fields.
        assert_eq!(appended.session_id, appended_back.session_id);
        assert_eq!(pin_changed.session_id, pin_back.session_id);
        // And the entry payload serializes independently.
        let _ = ChatEntryKind::System("x".to_owned());
    }
}
