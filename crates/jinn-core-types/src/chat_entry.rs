//! Conversation data model for the chat log.
//!
//! Each [`ChatEntry`] records a timed message from the user,
//! the system, or an actor.

use serde::{Deserialize, Serialize};

use super::tool_result_status::ToolResultStatus;
use crate::SessionId;

use super::chat_entry_id::ChatEntryId;

/// Where a pinned entry should appear in the assembled prompt.
///
/// Entries with a pin position are never discarded by prompt assembly strategies
/// (sliding window, token budget, compaction). The position controls *where*
/// they appear in the final assembled prompt.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PinPosition {
    /// Always appear at the very beginning of the assembled prompt.
    Top,
    /// Always appear just before the most recent message.
    Bottom,
    /// Stay at this entry's original position in history.
    Relative,
}

impl std::fmt::Display for PinPosition {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Top => write!(f, "TOP"),
            Self::Bottom => write!(f, "BOTTOM"),
            Self::Relative => write!(f, "RELATIVE"),
        }
    }
}

impl From<crate::tool_types::ToolResultPinPosition> for PinPosition {
    fn from(pos: crate::tool_types::ToolResultPinPosition) -> Self {
        match pos {
            crate::tool_types::ToolResultPinPosition::Top => Self::Top,
            crate::tool_types::ToolResultPinPosition::Bottom => Self::Bottom,
            crate::tool_types::ToolResultPinPosition::Relative => Self::Relative,
        }
    }
}

use super::context_override::ContextOverride;

/// Who initiated a change to a [`ChatEntry`]'s `context_override`.
///
/// Recorded on every [`ContextChangeEvent`] so the audit trail can answer
/// "why is this entry currently excluded?".
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ChangeSource {
    /// The user (via the `x` key toggle or sweep).
    User,
    /// A background history worker (compaction or one of the auto-prune workers).
    ///
    /// `name` matches the worker's `HistoryWorker::name` so adding a new worker
    /// requires zero changes here.
    Worker { name: String },
    /// An internal session-actor sweep that isn't a worker (e.g. dangling-tool-call cleanup).
    Internal { label: String },
}

/// The worker names whose exclude is a compaction: the context is folded or
/// cleared and rebuilt from a recap or the transcript, not trimmed.
const COMPACTION_WORKERS: [&str; 3] = ["compaction", "handoff-compaction", "continuation"];

impl ChangeSource {
    /// Whether this source is a compaction writer — the handoff fold, the
    /// background compaction, or the continuation clear.
    ///
    /// A compaction clears the context and rebuilds it, so it outranks a
    /// soft pin: a user's force-include holds an entry against the
    /// auto-pruners, which trim, and nothing more. An actual pin still
    /// outranks a compaction. Matched by worker name because that is what
    /// `ChangeSource::Worker` carries.
    #[must_use]
    pub fn is_compaction(&self) -> bool {
        matches!(self, Self::Worker { name } if COMPACTION_WORKERS.contains(&name.as_str()))
    }
}

/// A single recorded change to a [`ChatEntry`]'s `context_override`.
///
/// Held in [`ChatEntry::context_history`]. Append-only; never mutated once recorded.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ContextChangeEvent {
    /// The override value before this change.
    pub from: ContextOverride,
    /// The override value after this change.
    pub to: ContextOverride,
    /// Who initiated the change.
    pub source: ChangeSource,
    /// When the change was applied.
    pub timestamp: jiff::Timestamp,
}

/// Per-`@path` token resolution outcome for a user entry.
///
// Recorded after `@path` resolution runs so the chat render can color each
// token by outcome (green = attached, red = degraded) and so re-expansion
// leaves degraded tokens as literal text. Empty (default) for plain-text
// messages and all non-`User` kinds.
//
// OWNER: session-actor (set once during enqueue resolution).
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct AttachmentOutcome {
    /// `@path` tokens that attached successfully as images.
    ///
    /// Each entry pairs the literal token body (as the user typed it, e.g.
    /// `img.png`, `~/photo.png`, `/abs/x.heic`) with the absolute path that
    /// was resolved and attached. The literal is the render-time key into the
    /// display text; the absolute path is what actually got attached.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attached: Vec<ResolvedToken>,
    /// `@path` tokens that degraded (missing file or not a recognized image).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub degraded: Vec<ResolvedToken>,
}

/// A resolved `@path` token: the literal text the user typed, paired with the
/// absolute path it resolved to.
///
// Resolution happens exactly once at enqueue; the render layer reads this
// frozen result and never touches the filesystem or the session cwd/home.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ResolvedToken {
    /// The literal token body as it appears in the display text (after the `@`).
    pub raw: String,
    /// The absolute path the token resolved to at enqueue time.
    pub abs: marked_path::MarkedPathBuf<marked_path::Absolute>,
}

impl AttachmentOutcome {
    /// Whether both outcome sets are empty (no resolution ran, or plain text).
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.attached.is_empty() && self.degraded.is_empty()
    }
}

/// A single entry in the chat history.

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatEntry {
    /// Unique identifier for this entry.
    pub id: ChatEntryId,
    /// Timing data for this entry.
    pub timing: crate::entry_timing::EntryTiming,
    /// What kind of entry this is.
    pub kind: ChatEntryKind,
    /// Whether this entry is pinned to the context, and where.
    ///
    /// Pinned entries are never discarded by prompt assembly strategies.
    /// `None` (default) means the entry is not pinned.
    ///
    /// OWNER: context-actor (individual mutations via PinChatEntry/UnpinChatEntry),
    ///        session-actor (atomic bulk restore during SessionLoadCompleted via restore_history).
    #[serde(default)]
    pub pin_position: Option<PinPosition>,
    /// User-controlled override for whether this entry is included in LLM context.
    ///
    /// Tri-state: `Default` follows the kind-level rule, `ForcedInclude` forces the
    /// entry into context regardless of kind default, `ForcedExclude` forces it out.
    ///
    /// Pin overrides this field: if an entry is both pinned and `ForcedExclude`,
    /// it is still included in prompt assembly.
    ///
    /// OWNER: compaction-actor (sets `ForcedExclude` during compaction),
    ///        user (via `x` key toggle in `toggle_entry_ignored`, or the `r`
    ///        key reset).
    #[serde(default)]
    pub context_override: ContextOverride,

    /// Append-only audit log of every change to this entry's `context_override`.
    ///
    /// Empty for newly-created entries; populated by [`Self::apply_context_override`].
    /// Old persisted entries lacking this field load as an empty Vec via
    /// `#[serde(default)]` - no schema migration is required.
    #[serde(default)]
    pub context_history: Vec<ContextChangeEvent>,

    /// Estimated token count of this entry's content (tiktoken, o200k_base).
    ///
    /// Content-derived and context-independent: it does NOT change when the
    /// entry is excluded from LLM context. `None` means not yet computed; the
    /// token count actor fills it in memory and the next session persist saves
    /// it. Persisted in `entries.token_count` (v25).
    ///
    /// OWNER comment: token-count-actor (fills `None` counts),
    ///        session-actor (bulk DB restore via `restore_history`).
    #[serde(default)]
    pub token_count: Option<u32>,

    /// The concrete model that produced this entry: the response-reported
    /// model when the stream completed normally, the requested model
    /// otherwise. `None` for entries that never came from a provider stream
    /// (user, system, error, tool results) and for entries created before
    /// attribution existed.
    ///
    /// Persisted in `entries.model_used` (v29).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_used: Option<String>,

    /// The model requested at dispatch for the generation that produced this
    /// entry. Never overridden by the response, so the audit popup can show
    /// when the two differed (e.g. `openrouter/auto` routing).
    ///
    /// Persisted in `entries.model_requested` (v29).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_requested: Option<String>,
}

/// Marks an [`ChatEntryKind::Error`] the harness addresses to the model: an
/// edit to the Freehand transcript was refused. The projection reads it to
/// emit the text bare instead of the user-pinned framing.
pub const TRANSCRIPT_REJECTED_PREFIX: &str = "transcript.json rejected: ";

/// The kind of chat entry.
#[derive(Debug, Clone, PartialEq)]
pub enum ChatEntryKind {
    /// A message typed by the user.
    ///
    /// `display` is what the user typed (shown in the UI, used for session titles).
    /// `expanded` is the token-expanded text (sent to the LLM).
    /// When no prompt tokens are present, both fields are identical.
    User {
        display: String,
        expanded: String,
        attachments: Vec<crate::attachment::Attachment>,
        outcome: AttachmentOutcome,
    },
    /// A system-generated message (status updates, etc.).
    System(String),
    /// An error message displayed prominently (e.g., stream cancelled).
    Error(String),
    /// A response from an AI assistant.
    Assistant(String),
    /// A message from an actor, identified by source name.
    Actor {
        /// The name of the actor that produced this entry.
        source: String,
        /// The message text.
        text: String,
    },
    /// Reasoning/thinking content extracted from the LLM response.
    ///
    /// Displayed in the chat log but excluded from context assembly.
    /// Models like DeepSeek-R1 and Qwen3 embed reasoning in `<think>` tags;
    /// the `reasoning-parser` crate extracts it during streaming.
    Thinking(String),
    /// A tool call requested by the LLM.
    ToolCall {
        /// Unique ID assigned by the LLM provider.
        id: crate::ToolCallId,
        /// The function name.
        name: String,
        /// The JSON arguments string.
        arguments: String,
        /// The child session this call spawned (`spawn_subagent` tool only; `None`
        /// otherwise). Persisted with the entry so the link survives
        /// restarts; serde-defaulted so pre-link sessions round-trip.
        child_session: Option<SessionId>,
        /// The provider reasoning item that preceded this call, when the
        /// backend returned one. Only the backend that issued it reads it;
        /// it is replayed verbatim ahead of this call on the next request.
        /// Its bytes are persisted in `entry_blobs`, never in this entry's
        /// JSON, which carries only whether it is present.
        reasoning_item: Option<crate::reasoning_item::ReasoningItem>,
    },
    /// The result of executing a tool call.
    ToolResult {
        /// The ID of the tool call this result is for.
        id: crate::ToolCallId,
        /// The function name.
        name: String,
        /// The output content.
        content: String,
        /// Execution status (pending, success, or failure).
        status: ToolResultStatus,
        /// Full untruncated content, if truncation occurred.
        full_content: Option<String>,
        /// Truncation metadata, if truncation occurred.
        truncation: Option<crate::tool_types::TruncationMeta>,
        /// Where this entry should appear in the assembled prompt. `None` (default)
        /// means the entry participates in normal history compaction/trimming.
        pin_position: Option<PinPosition>,
        /// Render-time hint: the pending output was an alert (e.g. a bot
        /// challenge awaiting a human solve). Cleared on finalize. The
        /// custom serde impls write it as `"is_alert"` and default it to
        /// `false` for old persisted sessions.
        is_alert: bool,
        /// Non-text attachments the tool produced (e.g. images returned by
        /// `read_image`). Empty for plain-text results.
        attachments: Vec<crate::attachment::Attachment>,
    },

    /// A transient UI-only message (not sent to the LLM).
    ///
    /// Used for welcome messages, status notifications, and other ephemeral
    /// user-facing hints. Excluded from prompt assembly, token estimation,
    /// LLM context, and session persistence. Cannot be pinned.
    ///
    /// Contains markdown text rendered at display time by the chat log renderer.
    /// Supports markdown tables, inline formatting, and proper reflow on resize.
    Transient(String),
    /// A compaction summary entry created by the compaction actor.
    ///
    /// Contains a structured summary of previous conversation history
    /// generated by an LLM. Acts as a delimiter in the chat history -
    /// entries before a compaction that are not pinned or system messages
    /// are marked `ignored` and skipped during prompt assembly.
    ///
    /// Multiple compactions are carried forward as-is; each new compaction
    /// only summarizes entries between the previous compaction and now.
    Compaction {
        /// The LLM-generated structured summary text.
        summary: String,
        /// Estimated tokens in the compacted region before compaction.
        tokens_before: usize,
        /// Estimated tokens in the compaction summary (after compaction).
        tokens_after: usize,
        /// How many entries were compacted (marked as ignored).
        entries_compacted: usize,
        /// Which model was used to generate the summary.
        model_used: String,
    },
    /// Source citations attached to an assistant message (e.g. OpenRouter
    /// `url_citation` annotations).
    ///
    /// Display-only: rendered in the chat log as a grouped source list but
    /// excluded from LLM context assembly (`entries_to_messages`), token
    /// estimation, and compaction serialization. Persisted across session reload
    /// so citations survive a reopen.
    Annotation {
        /// The citations captured for this turn (one entry per search).
        citations: Vec<crate::url_citation::UrlCitation>,
    },
    /// Guidance injected by a fired stream rule, interrupting the turn in progress.
    ///
    /// Not user input and not model output: a stream rule matched an in-flight
    /// generation and the harness appended this to steer the next request. It
    /// is sent to the model as a user turn (that is the whole point — the model
    /// has to read the guidance for interception to work) but it renders on its
    /// own block so the user can tell harness steering apart from something
    /// they typed.
    ///
    /// Persisted so an interrupted turn still reads correctly after a reopen.
    RuleInterrupt {
        /// The name of the rule that fired.
        rule: String,
        /// The rendered guidance handed to the model.
        body: String,
    },
    /// A message one session sent another, shown in the target's transcript.
    ///
    /// Equivalent to a user message everywhere except rendering: the text is
    /// self-describing (the sender bakes the
    /// `[Message from session <id> (<title>)]: ` prefix into it at send
    /// time), so it enters LLM context as a user turn, is indexed, and is
    /// summarized like any user entry. The identity fields
    /// are kept for provenance; the transcript is the only consumer that
    /// renders the kind differently.
    Intersession {
        /// The session the message came from.
        source_session: crate::session_id::SessionId,
        /// The source's display name at send time, when it had one.
        source_name: Option<String>,
        /// The session the message was addressed to.
        target_session: crate::session_id::SessionId,
        /// The message text.
        text: String,
    },
    /// The harness cleared the context and asked the model to continue the
    /// session from its own transcript.
    ///
    /// Written once per context continuation, after every non-pinned entry
    /// has been excluded. It reaches the model as a plain user turn — the
    /// continuation prompt is the whole first request after the clear — and
    /// renders as its own block so the user can see where context was
    /// cleared. A marker, not a summary: nothing of the conversation is
    /// carried in it.
    Continuation {
        /// The continuation prompt the model received, verbatim.
        body: String,
        /// How many entries the clear took out of context.
        entries_excluded: usize,
    },
}

impl ChatEntry {
    /// Create a new user chat entry with the current timestamp.
    #[must_use]
    pub fn with_pin(mut self, position: PinPosition) -> Self {
        self.pin_position = Some(position);
        self
    }

    /// Set the context override on this entry, returning the modified entry.
    ///
    /// Used as a builder: `ChatEntry::user("hello").with_context_override(ContextOverride::ForcedExclude)`
    #[must_use]
    pub fn with_context_override(mut self, override_: ContextOverride) -> Self {
        self.context_override = override_;
        self
    }

    /// Set the ignored flag on this entry, returning the modified entry.
    ///
    /// Compatibility shim for `with_context_override`. Use that method instead.
    ///
    /// Used as a builder: `ChatEntry::user("hello").with_ignored(true)`
    #[must_use]
    pub fn with_ignored(mut self, ignored: bool) -> Self {
        self.context_override = if ignored {
            ContextOverride::ForcedExclude
        } else {
            ContextOverride::Default
        };
        self
    }

    /// Construct a `ChatEntry` with the given fields and `ContextOverride::Default`.
    ///
    /// For initial creation only. To change the override later (with audit), use
    /// [`Self::apply_context_override`]. To restore from persistence (no audit), use
    /// [`Self::restore_context_override`].
    #[must_use]
    pub fn new_with_kind(
        id: ChatEntryId,
        timing: crate::entry_timing::EntryTiming,
        kind: ChatEntryKind,
        pin_position: Option<PinPosition>,
    ) -> Self {
        Self {
            id,
            timing,
            kind,
            pin_position,
            context_override: ContextOverride::Default,
            context_history: Vec::new(),
            token_count: None,
            model_used: None,
            model_requested: None,
        }
    }
    /// Set the context override, recording a [`ContextChangeEvent`] if and only if
    /// the new value differs from the current one.
    ///
    /// This is the single audited path for changing `context_override`. All callers -
    /// user toggles, history workers, internal sweeps - must go through this method.
    ///
    /// # Returns
    ///
    /// `true` if a change was applied (event was appended). `false` if the new value
    /// matched the current value (no-op: no event, no field change).
    pub fn apply_context_override(
        &mut self,
        new_value: ContextOverride,
        source: ChangeSource,
    ) -> bool {
        if self.context_override == new_value {
            return false;
        }
        let event = ContextChangeEvent {
            from: self.context_override,
            to: new_value,
            source,
            timestamp: jiff::Timestamp::now(),
        };
        self.context_override = new_value;
        self.context_history.push(event);
        true
    }

    /// Sets the initial context override on this entry without recording an audit
    /// event. This is intended for use only at construction time or when restoring
    /// state from persistent storage. For any other change, use
    /// [`Self::apply_context_override`] so the change is recorded in
    /// [`Self::context_history`].
    ///
    /// # Why not just write the field?
    ///
    /// The field is intentionally private to force mutations through the audited
    /// setter (`apply_context_override`). This escape hatch exists solely for
    /// initial construction (compaction summary entries) and DB loading.
    pub fn restore_context_override(&mut self, value: ContextOverride) {
        // No audit event: this method exists for initial construction and DB
        // loading, where the `context_override` value reflects an already-applied
        // state (not a new transition).
        self.context_override = value;
    }

    /// Restores the persisted token count on this entry without recomputing it.
    ///
    /// This is intended for use only when restoring state from persistent
    /// storage: the stored count is a fact about the entry's (immutable)
    /// content, not a new transition. `None` (the column was NULL) leaves the
    /// field unset for the token count actor to fill.
    ///
    /// # Why not just write the field?
    ///
    /// The count is derived from entry content, so the only legitimate writers
    /// are the token count actor (compute) and DB loading (restore). Routing
    /// the restore path through a named method keeps those two apart.
    pub fn restore_token_count(&mut self, count: Option<u32>) {
        // No audit trail: DB-restore-only path, mirroring
        // `restore_context_override`.
        self.token_count = count;
    }

    /// Restores the persisted model stamps on this entry without overriding
    /// either.
    ///
    /// This is intended for use only when restoring state from persistent
    /// storage: both values are facts recorded when the entry was created,
    /// not new transitions. `None` (the column was NULL) leaves the field
    /// unset — permanent for entries created before attribution existed.
    ///
    /// # Why not just write the field?
    ///
    /// `model_used` has exactly two legitimate writers — entry creation
    /// (stamped from the dispatching generation) and the completion-time
    /// override from the response-reported model — plus this restore path.
    /// Routing the restore through a named method keeps it distinct from all
    /// three.
    pub fn restore_model_used(&mut self, model: Option<String>) {
        // No audit trail: DB-restore-only path, mirroring
        // `restore_token_count`.
        self.model_used = model;
    }

    /// Restores the persisted requested-model stamp on this entry.
    ///
    /// Restore-only like [`Self::restore_model_used`]; see that method for
    /// why the write path is named.
    pub fn restore_model_requested(&mut self, model: Option<String>) {
        // No audit trail: DB-restore-only path.
        self.model_requested = model;
    }
    /// Read-only access to the current context override.
    ///
    /// Use this when you need to inspect the override without changing it. When
    /// changing it, use [`Self::apply_context_override`] so the change is audited.
    #[must_use]
    pub fn context_override(&self) -> ContextOverride {
        self.context_override
    }

    /// Whether this entry is pinned to the context.
    pub fn is_pinned(&self) -> bool {
        self.pin_position.is_some()
    }

    /// Whether this entry will be included in the assembled LLM prompt.
    ///
    /// Single source of truth. All consumers (assembly, gutter, minimap,
    /// token estimator, visual items) must use this method.
    ///
    /// Priority: pin > context_override > non-context defaults > kind default.
    #[must_use]
    pub fn is_in_context(&self) -> bool {
        if self.is_pinned() {
            return true;
        }
        match self.context_override() {
            ContextOverride::ForcedInclude => true,
            ContextOverride::ForcedExclude => false,
            ContextOverride::Default => {
                // Certain entries are excluded by default even though their
                // *kind* is included by default. They carry no useful context
                // and should not split contiguous hidden blocks.
                if self.is_empty_assistant() || self.is_pending_tool_result() {
                    return false;
                }
                self.kind.is_included_by_default()
            }
        }
    }

    /// Whether this entry has been forced out of context.
    ///
    /// Equivalent to `context_override == ForcedExclude`.
    ///
    /// Prefer `is_in_context()` or `context_override` directly.
    #[must_use]
    pub fn ignored(&self) -> bool {
        self.context_override() == ContextOverride::ForcedExclude
    }

    /// Whether an auto-pruner should suppress a `ForcedExclude` mutation for
    /// this entry.
    ///
    /// Returns `true` when `context_override` is either `ForcedInclude` (user
    /// or system explicitly kept the entry in context) or `ForcedExclude`
    /// (already excluded — emitting again would be a no-op duplicate). Returns
    /// `false` for `ContextOverride::Default`.
    ///
    /// This is the **auto-pruner suppression predicate**: every worker in
    /// `feat::auto_prune_worker` should consult this helper at the
    /// mutation-emission step.
    ///
    /// # Relation to other protection
    ///
    /// Pin protection (`is_pinned()`) is a **separate, older layer** and is
    /// *not* folded in here. Auto-pruners that already check `is_pinned()`
    /// continue to do so independently. The two layers compose: a pinned entry
    /// is also typically not a prune candidate (filtered earlier), but even if
    /// one reaches the emission step, both checks apply.
    #[must_use]
    pub fn is_protected_from_prune(&self) -> bool {
        matches!(
            self.context_override,
            ContextOverride::ForcedInclude | ContextOverride::ForcedExclude
        )
    }

    /// Whether this entry's most recent context change was a user-initiated
    /// `ForcedExclude`.
    ///
    /// Used by `apply_mutations` to prevent workers from re-including entries
    /// the user has explicitly excluded via the `x` key or an x-sweep.
    ///
    /// Returns `false` when `context_history` is empty (freshly constructed
    /// entries, or old data predating the audit trail feature).
    ///
    /// # Semantics
    ///
    /// Only the **most recent** audit event is consulted. If the user excluded
    /// an entry but later toggled it back to `Default`, the guard does not
    /// block re-inclusion.
    #[must_use]
    pub fn is_user_force_excluded(&self) -> bool {
        self.context_history.last().is_some_and(|event| {
            event.to == ContextOverride::ForcedExclude && event.source == ChangeSource::User
        })
    }

    /// Whether this entry is a compaction summary.
    ///
    /// Compaction entries act as delimiters in the chat history. They are
    /// never included in subsequent compaction ranges.
    #[must_use]
    pub fn is_compaction(&self) -> bool {
        matches!(self.kind, ChatEntryKind::Compaction { .. })
    }

    /// Whether this entry is a Sources (annotation) entry.
    #[must_use]
    pub fn is_annotation(&self) -> bool {
        matches!(self.kind, ChatEntryKind::Annotation { .. })
    }

    /// Whether this entry is a user message.
    #[must_use]
    pub fn is_user(&self) -> bool {
        matches!(self.kind, ChatEntryKind::User { .. })
    }

    /// Whether this entry is an Assistant entry with empty text.
    ///
    /// Empty assistant entries are created when the LLM responds with tool
    /// calls but no text. They must remain in history for correct
    /// `entries_to_messages` behavior (tool calls attach to the preceding
    /// assistant message), but should be hidden from the UI.
    #[must_use]
    pub fn is_empty_assistant(&self) -> bool {
        matches!(&self.kind, ChatEntryKind::Assistant(text) if text.is_empty())
    }

    /// Whether this is a ToolResult that never completed (Pending status).
    ///
    /// Pending results are created when a tool call starts but never
    /// receives a success or failure status. They carry incomplete data
    /// and should be treated as out-of-context.
    #[must_use]
    pub fn is_pending_tool_result(&self) -> bool {
        matches!(
            &self.kind,
            ChatEntryKind::ToolResult {
                status: ToolResultStatus::Pending,
                ..
            }
        )
    }

    /// The pin position, if this entry is pinned.
    pub fn pin_position(&self) -> Option<PinPosition> {
        self.pin_position
    }

    /// Returns a static string identifying the entry kind.
    ///
    /// Used to identify entry types without matching on the enum.
    #[must_use]
    pub fn kind_str(&self) -> &'static str {
        match self.kind {
            ChatEntryKind::User { .. } => "user",
            ChatEntryKind::System(..) => "system",
            ChatEntryKind::Error(..) => "error",
            ChatEntryKind::Assistant(..) => "assistant",
            ChatEntryKind::Actor { .. } => "actor",
            ChatEntryKind::Thinking(..) => "thinking",
            ChatEntryKind::ToolCall { .. } => "tool_call",
            ChatEntryKind::ToolResult { .. } => "tool_result",

            ChatEntryKind::Transient(..) => "transient",
            ChatEntryKind::Compaction { .. } => "compaction",
            ChatEntryKind::Annotation { .. } => "annotation",
            ChatEntryKind::RuleInterrupt { .. } => "rule_interrupt",
            ChatEntryKind::Intersession { .. } => "intersession",
            ChatEntryKind::Continuation { .. } => "continuation",
        }
    }

    /// Returns the text content of this entry.
    ///
    /// Returns the primary text for each variant. For `Table`, returns
    /// the plain-text representation. For `ToolCall` and `ToolResult`,
    /// returns a formatted summary.
    #[must_use]
    pub fn text(&self) -> String {
        match &self.kind {
            ChatEntryKind::User { display, .. } => display.clone(),
            ChatEntryKind::System(t)
            | ChatEntryKind::Error(t)
            | ChatEntryKind::Assistant(t)
            | ChatEntryKind::Thinking(t) => t.clone(),
            ChatEntryKind::Transient(s) => s.clone(),
            ChatEntryKind::Actor { text, .. } | ChatEntryKind::Intersession { text, .. } => {
                text.clone()
            }
            ChatEntryKind::ToolCall {
                name, arguments, ..
            } => {
                format!("{name}: {arguments}")
            }
            ChatEntryKind::ToolResult { name, content, .. } => {
                format!("{name}: {content}")
            }

            ChatEntryKind::Compaction { summary, .. } => summary.clone(),
            ChatEntryKind::Annotation { citations } => citations
                .iter()
                .map(|c| c.title.clone())
                .collect::<Vec<_>>()
                .join(", "),
            ChatEntryKind::RuleInterrupt { rule, body } => {
                format!("{rule}: {body}")
            }
            ChatEntryKind::Continuation { body, .. } => body.clone(),
        }
    }

    /// Returns the clipboard text for yanking this entry.
    ///
    /// Unlike [`Self::text`], tool entries yield their raw payload: a tool
    /// result yields the untruncated output (`full_content` when present)
    /// without the tool-name prefix, and a tool call yields the raw JSON
    /// arguments. ANSI escape sequences are stripped so the clipboard
    /// carries clean text (e.g. JSON that `jq` can parse directly).
    #[must_use]
    pub fn yank_text(&self) -> String {
        let text = match &self.kind {
            ChatEntryKind::ToolCall { arguments, .. } => arguments.clone(),
            ChatEntryKind::ToolResult {
                content,
                full_content,
                ..
            } => full_content.clone().unwrap_or_else(|| content.clone()),
            _ => self.text(),
        };
        strip_ansi_escapes::strip_str(&text)
    }

    /// Compute a cheap fingerprint of this entry's visual content.
    ///
    /// Two entries with the same visual content produce the same fingerprint.
    /// Used by the line count cache to detect content changes without re-rendering.
    /// The fingerprint changes when text content or entry kind changes.
    #[must_use]
    pub fn content_fingerprint(&self) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        // Hash the kind discriminant + content.
        std::mem::discriminant(&self.kind).hash(&mut hasher);
        match &self.kind {
            ChatEntryKind::User { display, .. } => display.hash(&mut hasher),
            ChatEntryKind::System(t)
            | ChatEntryKind::Error(t)
            | ChatEntryKind::Assistant(t)
            | ChatEntryKind::Thinking(t) => t.hash(&mut hasher),
            ChatEntryKind::Transient(s) => s.hash(&mut hasher),
            ChatEntryKind::Actor { text, .. } => text.hash(&mut hasher),
            ChatEntryKind::ToolCall {
                name, arguments, ..
            } => {
                name.hash(&mut hasher);
                arguments.hash(&mut hasher);
            }
            ChatEntryKind::ToolResult {
                name,
                content,
                status,
                truncation,
                attachments,
                ..
            } => {
                name.hash(&mut hasher);
                status.hash(&mut hasher);
                content.hash(&mut hasher);
                // Include truncation presence so the line count cache
                // invalidates when the indicator line is added or removed.
                truncation.is_some().hash(&mut hasher);
                // Same for attachment placeholders (e.g. images from
                // `read_image`), which render as an extra line.
                attachments.len().hash(&mut hasher);
            }

            ChatEntryKind::Compaction {
                summary,
                tokens_after,
                entries_compacted,
                model_used,
                ..
            } => {
                summary.hash(&mut hasher);
                tokens_after.hash(&mut hasher);
                entries_compacted.hash(&mut hasher);
                model_used.hash(&mut hasher);
            }
            ChatEntryKind::Annotation { citations } => {
                citations.len().hash(&mut hasher);
                for c in citations {
                    c.url.hash(&mut hasher);
                    c.title.hash(&mut hasher);
                }
            }
            ChatEntryKind::RuleInterrupt { rule, body } => {
                rule.hash(&mut hasher);
                body.hash(&mut hasher);
            }
            ChatEntryKind::Intersession {
                source_session,
                source_name,
                target_session,
                text,
            } => {
                source_session.hash(&mut hasher);
                source_name.hash(&mut hasher);
                target_session.hash(&mut hasher);
                text.hash(&mut hasher);
            }
            ChatEntryKind::Continuation {
                body,
                entries_excluded,
            } => {
                body.hash(&mut hasher);
                entries_excluded.hash(&mut hasher);
            }
        }
        hasher.finish()
    }

    /// A cheap O(1) summary of everything [`Self::content_fingerprint`] reads.
    ///
    /// Callers that check for content changes on a hot path use this to skip
    /// the full hash: when the signature is unchanged, the entry's text is
    /// almost certainly unchanged too. It reads only field lengths and `Copy`
    /// scalars, so its cost does not grow with the size of the content.
    ///
    /// Every field hashed by [`Self::content_fingerprint`] must be represented
    /// here, or a change to that field would stop invalidating caches. Two
    /// entries whose content differs but whose signature matches are possible
    /// (a same-length content swap) — that is the accepted cost of not hashing.
    #[must_use]
    pub fn content_signature(&self) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        std::mem::discriminant(&self.kind).hash(&mut hasher);
        match &self.kind {
            ChatEntryKind::User { display, .. } => display.len().hash(&mut hasher),
            ChatEntryKind::System(t)
            | ChatEntryKind::Error(t)
            | ChatEntryKind::Assistant(t)
            | ChatEntryKind::Thinking(t) => t.len().hash(&mut hasher),
            ChatEntryKind::Transient(s) => s.len().hash(&mut hasher),
            ChatEntryKind::Actor { text, .. } => text.len().hash(&mut hasher),
            ChatEntryKind::ToolCall {
                name, arguments, ..
            } => {
                name.len().hash(&mut hasher);
                arguments.len().hash(&mut hasher);
            }
            ChatEntryKind::ToolResult {
                name,
                content,
                status,
                truncation,
                attachments,
                ..
            } => {
                name.len().hash(&mut hasher);
                status.hash(&mut hasher);
                content.len().hash(&mut hasher);
                truncation.is_some().hash(&mut hasher);
                attachments.len().hash(&mut hasher);
            }
            ChatEntryKind::Compaction {
                summary,
                tokens_after,
                entries_compacted,
                model_used,
                ..
            } => {
                summary.len().hash(&mut hasher);
                tokens_after.hash(&mut hasher);
                entries_compacted.hash(&mut hasher);
                model_used.len().hash(&mut hasher);
            }
            ChatEntryKind::Annotation { citations } => {
                citations.len().hash(&mut hasher);
                for c in citations {
                    c.url.len().hash(&mut hasher);
                    c.title.len().hash(&mut hasher);
                }
            }
            ChatEntryKind::RuleInterrupt { rule, body } => {
                rule.len().hash(&mut hasher);
                body.len().hash(&mut hasher);
            }
            ChatEntryKind::Intersession {
                source_name, text, ..
            } => {
                source_name.is_some().hash(&mut hasher);
                text.len().hash(&mut hasher);
            }
            ChatEntryKind::Continuation {
                body,
                entries_excluded,
            } => {
                body.len().hash(&mut hasher);
                entries_excluded.hash(&mut hasher);
            }
        }
        hasher.finish()
    }
}

impl Eq for ChatEntryKind {}

impl ChatEntryKind {
    /// Whether this entry kind is included in LLM context by default
    /// (before considering pin or user override).
    ///
    /// Kinds included by default: User, Assistant, ToolCall, ToolResult,
    /// Compaction, RuleInterrupt, Intersession, Continuation.
    ///
    /// Kinds excluded by default: Error, Thinking, Transient, System, Actor,
    /// Annotation.
    #[must_use]
    pub fn is_included_by_default(&self) -> bool {
        matches!(
            self,
            ChatEntryKind::User { .. }
                | ChatEntryKind::Assistant(..)
                | ChatEntryKind::ToolCall { .. }
                | ChatEntryKind::ToolResult { .. }
                | ChatEntryKind::Compaction { .. }
                | ChatEntryKind::RuleInterrupt { .. }
                | ChatEntryKind::Intersession { .. }
                | ChatEntryKind::Continuation { .. }
        )
    }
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

    fn fresh_user_entry() -> ChatEntry {
        ChatEntry::user("hello".to_owned())
    }

    #[rstest::rstest]
    #[test]
    fn apply_context_override_noop_returns_false() {
        // Given a fresh entry with an empty override history.
        let mut entry = fresh_user_entry();
        let initial_history_len = entry.context_history.len();

        // When applying the Default override.
        let changed = entry.apply_context_override(ContextOverride::Default, ChangeSource::User);

        // Then nothing changed.
        assert!(!changed);
        // And no history entry was recorded.
        assert_eq!(entry.context_history.len(), initial_history_len);
    }

    #[rstest::rstest]
    #[test]
    fn apply_context_override_records_event_with_correct_from_to_source() {
        // Given a fresh entry whose current override is Default.
        let mut entry = fresh_user_entry();

        // When applying the ForcedExclude override.
        let changed =
            entry.apply_context_override(ContextOverride::ForcedExclude, ChangeSource::User);

        // Then the change is reported.
        assert!(changed);
        // And exactly one event is recorded.
        assert_eq!(entry.context_history.len(), 1);
        let event = &entry.context_history[0];
        assert_eq!(event.from, ContextOverride::Default);
        assert_eq!(event.to, ContextOverride::ForcedExclude);
        assert_eq!(event.source, ChangeSource::User);
    }

    #[rstest::rstest]
    #[test]
    fn apply_context_override_preserves_order_with_monotonic_timestamps() {
        // Given a fresh entry to which three distinct overrides are applied.
        let mut entry = fresh_user_entry();

        // When the overrides are applied in sequence.
        entry.apply_context_override(ContextOverride::ForcedInclude, ChangeSource::User);
        // wall-clock-under-test: the timestamps are the subject of this
        // test — the sleep keeps the three events distinguishable so
        // "never go backwards" is a real check rather than a comparison
        // of one instant with itself.
        std::thread::sleep(std::time::Duration::from_millis(10));
        entry.apply_context_override(ContextOverride::ForcedExclude, ChangeSource::User);
        // wall-clock-under-test: as above.
        std::thread::sleep(std::time::Duration::from_millis(10));
        entry.apply_context_override(ContextOverride::Default, ChangeSource::User);

        // Then the events are kept in application order.
        assert_eq!(entry.context_history.len(), 3);
        // And their timestamps never go backwards.
        assert!(entry.context_history[0].timestamp <= entry.context_history[1].timestamp);
        assert!(entry.context_history[1].timestamp <= entry.context_history[2].timestamp);
        // And each records the override that was applied.
        assert_eq!(entry.context_history[0].to, ContextOverride::ForcedInclude);
        assert_eq!(entry.context_history[1].to, ContextOverride::ForcedExclude);
        assert_eq!(entry.context_history[2].to, ContextOverride::Default);
    }

    #[rstest::rstest]
    #[test]
    fn serde_round_trip_preserves_context_history() {
        // Given an entry whose override history mixes User and Worker sources.
        let mut entry = fresh_user_entry();
        entry.apply_context_override(ContextOverride::ForcedExclude, ChangeSource::User);
        entry.apply_context_override(
            ContextOverride::ForcedInclude,
            ChangeSource::Worker {
                name: "test_worker".to_owned(),
            },
        );

        // When serializing and deserializing.
        let json = serde_json::to_string(&entry).expect("serialize");
        let loaded: ChatEntry = serde_json::from_str(&json).expect("deserialize");

        // Then both events survive the roundtrip.
        assert_eq!(loaded.context_history.len(), 2);
        // And each event keeps its from/to transition and source.
        assert_eq!(loaded.context_history[0].from, ContextOverride::Default);
        assert_eq!(loaded.context_history[0].to, ContextOverride::ForcedExclude);
        assert_eq!(loaded.context_history[0].source, ChangeSource::User);
        assert_eq!(
            loaded.context_history[1].source,
            ChangeSource::Worker {
                name: "test_worker".to_owned()
            }
        );
    }

    #[rstest::rstest]
    #[test]
    fn legacy_json_without_context_history_loads_to_empty() {
        // Given a real entry whose JSON has context_history stripped to
        // simulate legacy data.
        let mut entry = fresh_user_entry();
        entry.apply_context_override(ContextOverride::ForcedExclude, ChangeSource::User);
        let mut json = serde_json::to_value(&entry).expect("serialize");
        let obj = json.as_object_mut().expect("object");
        obj.remove("context_history");

        // When deserializing the legacy JSON.
        let loaded: ChatEntry = serde_json::from_value(json).expect("deserialize legacy");

        // Then the history loads empty.
        assert_eq!(
            loaded.context_history,
            [] as [crate::chat_entry::ContextChangeEvent; 0]
        );
        // The override itself is preserved.
        assert_eq!(loaded.context_override(), ContextOverride::ForcedExclude);
    }

    #[rstest::rstest]
    #[test]
    fn user_entry_with_attachments_roundtrips() {
        // Given a user entry with an image attachment.
        let mut entry = ChatEntry::user("describe this");
        entry.kind = ChatEntryKind::User {
            display: "describe this".to_owned(),
            expanded: "describe this".to_owned(),
            attachments: vec![crate::attachment::Attachment::image(
                "image/png".to_owned(),
                vec![1, 2, 3],
            )],
            outcome: AttachmentOutcome::default(),
        };

        // When serializing and deserializing.
        let json = serde_json::to_string(&entry).expect("serialize");
        let loaded: ChatEntry = serde_json::from_str(&json).expect("deserialize");

        // Then the attachment roundtrips.
        let ChatEntryKind::User { attachments, .. } = &loaded.kind else {
            panic!("expected User kind")
        };
        assert_eq!(attachments.len(), 1);
        assert!(attachments[0].is_image());
        assert_eq!(attachments[0].media_type(), "image/png");
        assert_eq!(attachments[0].data(), &[1, 2, 3]);
    }

    #[rstest::rstest]
    #[test]
    fn user_with_attachments_constructor_carries_images_and_text() {
        // Given an attachment and the typed message.
        let attachments = vec![crate::attachment::Attachment::image(
            "image/jpeg".to_owned(),
            vec![9, 8, 7],
        )];

        // When constructing the entry through the attachment constructor.
        let entry = ChatEntry::user_with_attachments("look at this", attachments);

        // Then the entry is a user entry carrying both the verbatim text
        // and the image.
        let ChatEntryKind::User {
            display,
            expanded,
            attachments,
            ..
        } = &entry.kind
        else {
            panic!("expected User kind")
        };
        assert_eq!(display, "look at this");
        assert_eq!(expanded, "look at this");
        assert_eq!(attachments.len(), 1);
        assert_eq!(attachments[0].media_type(), "image/jpeg");
    }

    #[rstest::rstest]
    #[test]
    fn user_constructor_matches_the_attachment_constructor_with_none() {
        // Given the same text through both constructors.
        let plain = ChatEntry::user("hello");
        let with_empty = ChatEntry::user_with_attachments("hello", Vec::new());

        // Then both produce user entries with the same text — `user` is
        // the attachment constructor at zero attachments.
        assert_eq!(plain.text(), with_empty.text());
        let (ChatEntryKind::User { .. }, ChatEntryKind::User { .. }) =
            (&plain.kind, &with_empty.kind)
        else {
            panic!("expected User kinds")
        };
    }

    fn tool_result_entry_with_attachments() -> ChatEntry {
        let mut entry = ChatEntry::user("placeholder");
        entry.kind = ChatEntryKind::ToolResult {
            id: crate::ToolCallId::from("call_1"),
            name: "read_image".to_owned(),
            content: "screenshot.png (image/png, 2 KiB)".to_owned(),
            status: ToolResultStatus::Success,
            full_content: None,
            truncation: None,
            pin_position: None,
            is_alert: false,
            attachments: vec![crate::attachment::Attachment::image(
                "image/png".to_owned(),
                vec![1, 2, 3],
            )],
        };
        entry
    }

    #[rstest::rstest]
    #[test]
    fn tool_result_entry_with_attachments_roundtrips() {
        // Given a tool result entry carrying an image attachment.
        let entry = tool_result_entry_with_attachments();

        // When serializing and deserializing.
        let json = serde_json::to_string(&entry).expect("serialize");
        let loaded: ChatEntry = serde_json::from_str(&json).expect("deserialize");

        // Then the attachment roundtrips.
        let ChatEntryKind::ToolResult { attachments, .. } = &loaded.kind else {
            panic!("expected ToolResult kind")
        };
        assert_eq!(attachments.len(), 1);
        assert_eq!(attachments[0].media_type(), "image/png");
        assert_eq!(attachments[0].data(), &[1, 2, 3]);
    }

    #[rstest::rstest]
    #[test]
    fn tool_result_without_attachments_omits_the_field_in_json() {
        // Given a tool result entry with no attachments.
        let entry = {
            let mut e = tool_result_entry_with_attachments();
            if let ChatEntryKind::ToolResult { attachments, .. } = &mut e.kind {
                attachments.clear();
            }
            e
        };

        // When serializing.
        let json = serde_json::to_string(&entry).expect("serialize");

        // Then the attachments key is absent from the JSON.
        assert!(!json.contains("attachments"), "json was: {json}");
    }

    #[rstest::rstest]
    #[test]
    fn old_tool_result_json_without_attachments_loads_with_empty_attachments() {
        // Given a tool result entry serialized to JSON, then stripped of its
        // attachments key to simulate a session saved by an older version.
        let entry = tool_result_entry_with_attachments();
        let mut json = serde_json::to_value(&entry).expect("serialize");
        let kind = json
            .get_mut("kind")
            .and_then(|k| k.get_mut("ToolResult"))
            .and_then(|k| k.as_object_mut())
            .expect("kind object");
        kind.remove("attachments");

        // When deserializing the legacy JSON.
        let loaded: ChatEntry = serde_json::from_value(json).expect("deserialize legacy");

        // Then the entry loads with empty attachments.
        let ChatEntryKind::ToolResult { attachments, .. } = &loaded.kind else {
            panic!("expected ToolResult kind")
        };
        assert_eq!(
            attachments.as_slice(),
            [] as [crate::attachment::Attachment; 0]
        );
        // And the rest of the entry is preserved.
        assert_eq!(loaded.text(), entry.text());
    }

    #[rstest::rstest]
    #[test]
    fn old_success_bool_tool_result_json_loads_with_empty_attachments() {
        // Given oldest-format ToolResult JSON (success: bool, no status).
        let json = r#"{"ToolResult": {
            "id": "call_1",
            "name": "read",
            "content": "file contents",
            "success": true
        }}"#;

        // When deserializing.
        let kind: ChatEntryKind = serde_json::from_str(json).expect("deserialize old format");

        // Then it produces a success ToolResult with empty attachments.
        let ChatEntryKind::ToolResult {
            status,
            attachments,
            ..
        } = kind
        else {
            panic!("expected ToolResult kind")
        };
        assert_eq!(status, ToolResultStatus::Success);
        assert_eq!(
            attachments.as_slice(),
            [] as [crate::attachment::Attachment; 0]
        );
    }
}

#[cfg(test)]
mod intersession_tests {
    #![allow(clippy::expect_used, reason = "test code")]
    use super::*;

    #[rstest::rstest]
    #[test]
    fn intersession_entry_round_trips_through_serde_with_both_ids() {
        // Given an inter-session entry naming source and target.
        let source =
            crate::session_id::SessionId::try_from_string("aaaaaaa1-0000-0000-0000-00000000000a")
                .expect("fixed id");
        let target =
            crate::session_id::SessionId::try_from_string("bbbbbbb2-0000-0000-0000-00000000000b")
                .expect("fixed id");
        let entry = ChatEntry::intersession(
            source.clone(),
            Some("implementer".to_owned()),
            target.clone(),
            "stage finished",
        );

        // When serializing and deserializing.
        let json = serde_json::to_string(&entry).expect("serialize");
        let round: ChatEntry = serde_json::from_str(&json).expect("deserialize");

        // Then both ids, the name, and the text survive — and the tag is
        // the kind's own.
        assert!(json.contains("Intersession"), "tagged: {json}");
        assert_eq!(
            round.kind,
            ChatEntryKind::Intersession {
                source_session: source,
                source_name: Some("implementer".to_owned()),
                target_session: target,
                text: "stage finished".to_owned(),
            },
            "kind must round-trip",
        );
    }

    #[rstest::rstest]
    #[test]
    fn intersession_without_a_name_round_trips() {
        // Given an inter-session entry with an unnamed source.
        let source = crate::session_id::SessionId::new();
        let target = crate::session_id::SessionId::new();
        let entry = ChatEntry::intersession(source.clone(), None, target.clone(), "ping");

        // When serializing and deserializing.
        let json = serde_json::to_string(&entry).expect("serialize");
        let round: ChatEntry = serde_json::from_str(&json).expect("deserialize");

        // Then the absent name survives as absent.
        assert_eq!(
            round.kind,
            ChatEntryKind::Intersession {
                source_session: source,
                source_name: None,
                target_session: target,
                text: "ping".to_owned(),
            },
            "kind must round-trip",
        );
    }

    #[rstest::rstest]
    #[test]
    fn intersession_is_included_in_default_context() {
        // Given an inter-session entry.
        let entry = ChatEntry::intersession(
            crate::session_id::SessionId::new(),
            None,
            crate::session_id::SessionId::new(),
            "hello",
        );

        // When its default-context inclusion and prompt text are read.
        let included = entry.kind.is_included_by_default();
        let prompt = entry.prompt_text();

        // Then it is user-equivalent by default, and its prompt text is the
        // message itself (the sender bakes the attribution prefix in).
        assert!(included);
        assert_eq!(prompt, Some("hello"));
    }

    #[rstest::rstest]
    #[test]
    fn intersession_kind_str_is_intersession() {
        // Given an inter-session entry.
        let entry = ChatEntry::intersession(
            crate::session_id::SessionId::new(),
            None,
            crate::session_id::SessionId::new(),
            "hi",
        );

        // When its kind is read.
        let kind = entry.kind_str();

        // Then its kind string names the kind.
        assert_eq!(kind, "intersession");
    }
}
