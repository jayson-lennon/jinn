//! Inference crossing contracts.
//!
//! The EXPORT surface of the inference slice: the dispatch commands that
//! start or end a provider stream and the stream events the actor
//! emits while driving one. Owned by the producing slice (§1 rule 5 —
//! remove the inference actor and these messages have no producer).
//!
//! Kernel publishers of the commands: the queue actor's dispatch bodies
//! (user turns, tool-loop continuations, resume turns) and the stall
//! re-dispatch; the intent handler's cancel arm and the external
//! coordinator's mirrored cancel request. Kernel consumers of the
//! events: the session actor's stream/tool folds and that coordinator's
//! stream mirror (string-based wire).
//!
//! [`CancelTurn`] in `cancel` is the single command for ending a turn, and
//! [`AbortStream`] is the deliberate exception: it stops a stream *without*
//! ending the turn, which is what a rule intercept needs.
//!
//! The stream-phase tool events (`ToolUseStarted`/`ToolCallReceived`/
//! `ToolCallStreaming`) are *also* published by the inference actor but
//! live in `jinn-tools-msg`, so the tools crate does not depend on this one.
//!
//! [`StreamActivity`] is the crate's liveness contract: one event, published
//! on every non-terminal provider event, with no payload beyond the session
//! (no `index`, no `dispatched_at`, no content). Consumers that supervise a
//! stream subscribe to it *instead of* enumerating the content-bearing
//! events, so a new provider event variant is covered by construction rather
//! than by remembering to add a subscription. It is a *separate* event from
//! [`StreamToken`], not a replacement: rendering still consumes tokens.

mod cancel;

pub use cancel::CancelTurn;

use jinn_core_types::SessionId;
use jinn_core_types::llm_message::LlmMessage;
use jinn_core_types::tool_types::ToolCall;
use jinn_core_types::tool_types::ToolDefinition;
use jinn_slices::SystemPrompt;
use serde::{Deserialize, Serialize};

/// Stop a stream because a rule matched it, without ending the turn.
///
/// Distinct from [`CancelTurn`]: that one *ends* the turn and reports it
/// as cancelled, while this one only tears the provider stream down. The
/// stream task cannot abort itself — `JoinHandle::abort` panics when called
/// from inside the aborted task — so it publishes this and returns, and the
/// actor performs the teardown it owns (tombstone, pending tool batches, task
/// handle, session record).
///
/// The actor's reply is a `StreamCompleted(RuleIntercept)`, published by the
/// stream task itself, so no competing `Canceled` completion is emitted.
#[derive(Debug, Clone, Serialize, Deserialize, trouper::schema::Command)]
#[schema(description = "Stop the current stream for a session without ending the turn.")]
pub struct AbortStream {
    /// The session whose stream should be torn down.
    pub session_id: SessionId,
    /// The dispatch being aborted, so a stale abort cannot tear down the
    /// stream that resumed after it.
    ///
    /// The stream task that publishes this has already returned by the time
    /// the actor handles it, and the resumed turn's own dispatch is armed by
    /// the time the bus delivers it — so without this stamp an abort that
    /// arrives late would abort the resumed stream instead of the finished
    /// one, and the session would lose both.
    pub dispatched_at: jiff::Timestamp,
}
impl jinn_slices::BusMessage for AbortStream {}

/// Command to send conversation context to the LLM provider.
///
/// Emitted by the dispatch layer when a turn becomes sendable.
/// Carries the assembled system prompt and the conversation history as
/// pre-converted messages; the message array never contains system content.
#[derive(Debug, Clone, Serialize, Deserialize, trouper::schema::Command)]
#[schema(description = "Send assembled conversation context to the LLM for streaming.")]
pub struct SendToLlmProvider {
    /// The session this request belongs to.
    pub session_id: SessionId,
    /// The full conversation history, converted to LLM messages.
    pub messages: Vec<LlmMessage>,
    /// The assembled system prompt for this request.
    #[serde(default)]
    pub system_prompt: SystemPrompt,
    /// Tool definitions available for the LLM to call.
    #[serde(default)]
    pub tool_definitions: Vec<ToolDefinition>,
    /// Optional provider override for per-message routing (future).
    /// Currently always `None` - uses the active provider.
    #[serde(default)]
    pub provider_id: Option<String>,
    /// Estimated token count of all messages + tool schemas.
    #[serde(default)]
    pub estimated_tokens: u32,
    /// The concrete model ID that will handle this request.
    /// Set by the dispatch layer after resolving alloys.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_used: Option<String>,
    /// Resolved reasoning effort for this request (session override
    /// merged with the global default). `None` means send no effort
    /// field (provider default).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<jinn_core_types::ReasoningEffort>,
    /// Pinned OpenRouter routing endpoint tag, for prefix-cache affinity.
    ///
    /// Populated only for a `Single` model whose profile has an endpoint pin;
    /// the dispatch layer leaves this `None` for alloys (the pin is
    /// model-specific and incoherent across a rotating set). The factory gates
    /// this further: it is only injected when the resolved backend is
    /// OpenRouter. Legacy sessions without a pin deserialize to `None`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint_tag: Option<String>,
    /// When this request was dispatched to the LLM.
    pub dispatched_at: jiff::Timestamp,
    /// Whether this request was user-initiated or an automatic tool-loop
    /// continuation. The inference actor drops `ToolContinuation` requests
    /// while a session is tombstoned by a cancel.
    #[serde(default)]
    pub origin: StreamOrigin,
    /// The turn this dispatch belongs to, minted by the turn ledger.
    ///
    /// Zero is the unset value: a message that deserialized without the
    /// field defaults to it, and the ledger refuses it against every live
    /// turn — exactly the admission a straggler deserves.
    #[serde(default)]
    pub turn: jinn_core_types::turn_identity::TurnToken,
    /// The stream this dispatch starts, minted alongside `turn`.
    #[serde(default)]
    pub stream: jinn_core_types::turn_identity::StreamId,
    /// The tool-choice constraint for this request. `None` (the
    /// default) sends no field: every provider applies its own default
    /// (`auto`), which is today's behavior byte-for-byte. The handoff
    /// compaction turn sends `NoneChoice` — tools stay defined (prefix
    /// continuity) but the API layer forbids calls.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_choice: Option<ToolChoiceKind>,
}

/// The tool-choice constraint a dispatch can request, across providers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub enum ToolChoiceKind {
    /// No constraint: the provider default (`auto`). The default, and
    /// today's behavior.
    #[default]
    Auto,
    /// Tools stay defined but calling them is forbidden. The handoff
    /// compaction recap request's constraint.
    None,
}

impl jinn_slices::BusMessage for SendToLlmProvider {}

/// Where an LLM request originated, from the tool loop's perspective.
///
/// The inference actor uses this to enforce the cancel tombstone: after
/// [`CancelTurn`], further `ToolContinuation` requests are dropped until the
/// next `User` request clears it. This closes the race where a cancel lands
/// while a tool-loop continuation is already in flight — without the gate, the
/// continuation re-dispatches a stream the user (or the tool-call watchdog)
/// just cancelled.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum StreamOrigin {
    /// A user-initiated turn (submitted message, queue drain, retry).
    #[default]
    User,
    /// The automatic continuation dispatched after a tool batch completes.
    ToolContinuation,
}

impl jinn_slices::BusMessage for StreamOrigin {}

/// Why the stream completed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StreamCompletedReason {
    /// The stream finished normally (all tokens received).
    Finished,
    /// The stream was cancelled by the user.
    Canceled,
    /// The stream stopped because the model requested tool use.
    ToolUse,
    /// The stream failed due to a provider error.
    Error,
    /// A stream rule matched the output before it was published.
    ///
    /// Distinct from [`StreamCompletedReason::Canceled`] because the two
    /// abort for opposite reasons and every consumer must be able to tell
    /// them apart: a cancel is the user ending the turn, an intercept is the
    /// harness correcting the model mid-sentence so it can continue on its
    /// own. A consumer that reads an intercept as a cancel would end the
    /// turn; one that reads a cancel as an intercept would retry it.
    RuleIntercept,
    /// The repetition detector matched the output: the stream stopped
    /// because the model was repeating itself verbatim.
    ///
    /// Distinct from [`StreamCompletedReason::Canceled`] (the user ended
    /// the turn) and from [`StreamCompletedReason::RuleIntercept`]
    /// (guidance was injected and read by the model): a loop is retried
    /// *silently* — the model is never told it looped — so consumers that
    /// would surface guidance on an intercept must not on this reason.
    RepetitionLoop,
}

/// Streaming response completed for a session.
#[derive(Debug, Clone, Serialize, Deserialize, trouper::schema::Event)]
#[schema(description = "A provider stream reached its terminal boundary for a session.")]
pub struct StreamCompleted {
    /// The session whose stream completed.
    pub session_id: SessionId,
    /// Why the stream completed.
    pub reason: StreamCompletedReason,
    /// Accumulated text content from the assistant response (populated when reason is `ToolUse`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assistant_content: Option<String>,
    /// Tool calls requested by the assistant (populated when reason is `ToolUse`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_calls: Option<Vec<ToolCall>>,
    /// Cost in USD reported by the provider for this request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost: Option<f64>,
    /// Provider-reported completion token count (includes thinking/reasoning tokens).
    ///
    /// When present, this is used directly as `tokens_received` instead of local
    /// counting, because it matches the provider's billing exactly.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_completion_tokens: Option<u64>,
    /// Provider-reported prompt token count for this request.
    ///
    /// When present, the session ledger records this alongside the pre-send
    /// local estimate (`tokens_sent`); the estimate is never overwritten.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_prompt_tokens: Option<u64>,
    /// Provider-reported count of prompt tokens served from a cache
    /// (`usage.prompt_tokens_details.cached_tokens`).
    ///
    /// OpenAI-compat only (e.g. OpenRouter); `None` when the provider did not
    /// report cache details (e.g. a cancelled turn).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cached_tokens: Option<u64>,
    /// Accumulated thinking/reasoning content for local token counting fallback.
    ///
    /// Populated when the stream produced reasoning tokens and the provider did
    /// not report `completion_tokens`. Used by the local counter to include
    /// thinking tokens in `tokens_received`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking_content: Option<String>,
    /// The concrete model ID that handled this request.
    ///
    /// For alloys, this is the resolved model that was picked for this particular
    /// request. For single-model sessions, this is the model itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_used: Option<String>,
    /// When the original LLM request was dispatched.
    pub dispatched_at: jiff::Timestamp,
    /// The turn this completion belongs to, as minted by the turn ledger.
    ///
    /// Zero is the unset serde default; see `SendToLlmProvider.turn`.
    #[serde(default)]
    pub turn: jinn_core_types::turn_identity::TurnToken,
    /// The stream this completion retires.
    #[serde(default)]
    pub stream: jinn_core_types::turn_identity::StreamId,
    /// Whether a watchdog may retry this failed generation. `false` for
    /// config, auth, and deterministic provider errors; `true` for
    /// transient ones. Serde default `false` keeps old wire messages inert.
    #[serde(default)]
    pub retryable: bool,
}

impl jinn_slices::BusMessage for StreamCompleted {}

/// A non-terminal provider stream event arrived, so the stream is alive.
///
/// Published by the inference actor on every non-terminal event from an
/// in-flight provider stream — text, reasoning, tool-call construction, and
/// citations alike. Carries no payload beyond the session: a supervisor needs
/// only the fact of liveness, and supervision is per-stream, never per
/// content block.
///
/// This is deliberately a *separate* event from [`StreamToken`], which
/// carries the token for rendering. Tokens are one of several kinds of
/// forward progress a stream makes; a supervisor that watched only tokens
/// would read a tool call being constructed — deltas streaming in for
/// minutes — as silence. The inference actor owns this contract so that a
/// new provider event variant is covered by construction rather than by
/// remembering to add a subscription.
#[derive(Debug, Clone, Serialize, Deserialize, trouper::schema::Event)]
#[schema(description = "A non-terminal provider stream event arrived; the stream is alive.")]
pub struct StreamActivity {
    /// The session whose stream is producing events.
    pub session_id: SessionId,
}

impl jinn_slices::BusMessage for StreamActivity {}

/// A single token from a streaming LLM response.
///
/// Emitted by the inference actor during streaming. Handlers append
/// the token to the active session's assistant entry.
#[derive(Debug, Clone, Serialize, Deserialize, trouper::schema::Event)]
#[schema(description = "A fragment of streamed text or thinking content from the LLM.")]
pub struct StreamToken {
    /// The session this token belongs to.
    pub session_id: SessionId,
    /// The zero-based index of this token in the stream.
    pub index: usize,
    /// The token text.
    pub token: String,
    /// Whether this token contains reasoning/thinking content.
    ///
    /// When `true`, the session actor routes this token to the `Thinking`
    /// chat entry instead of the `Assistant` entry.
    #[serde(default)]
    pub is_thinking: bool,
    /// When the original LLM request was dispatched.
    pub dispatched_at: jiff::Timestamp,
    /// The turn this token belongs to, as the dispatch minted it.
    ///
    /// The highest-volume message on the bus carries identity too, so a
    /// consumer can refuse a straggler from a swapped-out stream without
    /// reading the phase. Defaults to zero on a legacy wire.
    #[serde(default)]
    pub turn: jinn_core_types::turn_identity::TurnToken,
}

impl jinn_slices::BusMessage for StreamToken {}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

    use super::*;

    #[rstest::rstest]
    #[test]
    fn send_to_llm_provider_roundtrips_through_json() {
        // Given a minimal SendToLlmProvider built via its serde shape.
        let original = SendToLlmProvider {
            session_id: SessionId::new(),
            messages: vec![LlmMessage::User {
                content: "hello".to_owned(),
                attachments: vec![],
            }],
            system_prompt: SystemPrompt::new("system".to_owned()),
            tool_definitions: vec![],
            provider_id: None,
            estimated_tokens: 10,
            model_used: Some("m".to_owned()),
            reasoning_effort: None,
            endpoint_tag: None,
            dispatched_at: jiff::Timestamp::from_second(0).unwrap(),
            origin: StreamOrigin::User,
            turn: jinn_core_types::turn_identity::TurnToken::from_counter(1),
            stream: jinn_core_types::turn_identity::StreamId::from_counter(1),
            tool_choice: None,
        };

        // When serializing and deserializing.
        let json = serde_json::to_string(&original).expect("serialize");
        let back: SendToLlmProvider = serde_json::from_str(&json).expect("deserialize");

        // Then it roundtrips.
        assert_eq!(back.session_id, original.session_id);
        assert_eq!(back.estimated_tokens, 10);
        assert_eq!(back.origin, StreamOrigin::User);
        // And the unconstrained choice roundtrips as None.
        assert_eq!(back.tool_choice, None);
    }

    #[rstest::rstest]
    #[test]
    fn tool_choice_none_roundtrips_through_omission() {
        // Given a payload deserialized from JSON with no tool_choice key —
        // the shape every pre-existing producer emits.
        let back: SendToLlmProvider = serde_json::from_str(&format!(
            r#"{{"session_id":"{}","messages":[],"dispatched_at":"2026-01-01T00:00:00Z"}}"#,
            SessionId::new()
        ))
        .expect("deserialize");

        // Then the choice defaults to the unconstrained Auto.
        assert_eq!(back.tool_choice, None);
    }

    #[rstest::rstest]
    #[test]
    fn stream_completed_reason_serializes_snake_case() {
        // Given each completion reason.
        // When serializing.
        // Then the wire form is snake_case.
        let json = serde_json::to_string(&StreamCompletedReason::ToolUse).expect("serialize");
        assert_eq!(json, r#""tool_use""#);
        let json = serde_json::to_string(&StreamCompletedReason::Canceled).expect("serialize");
        assert_eq!(json, r#""canceled""#);
        let json =
            serde_json::to_string(&StreamCompletedReason::RepetitionLoop).expect("serialize");
        assert_eq!(json, r#""repetition_loop""#);
    }

    #[rstest::rstest]
    #[test]
    fn stream_completed_defaults_optional_fields_on_deserialize() {
        // Given JSON for a StreamCompleted carrying only required fields.
        let json = format!(
            r#"{{"session_id":"{}","reason":"finished","dispatched_at":"1970-01-01T00:00:00Z"}}"#,
            SessionId::new()
        );

        // When deserializing.
        let back: StreamCompleted = serde_json::from_str(&json).expect("deserialize");

        // Then the optional fields default to None.
        assert_eq!(back.reason, StreamCompletedReason::Finished);
        assert!(back.assistant_content.is_none());
        assert!(back.tool_calls.is_none());
        assert!(back.cost.is_none());
        assert!(back.model_used.is_none());
        // And the retry stamp defaults to inert.
        assert!(!back.retryable);
    }

    #[rstest::rstest]
    #[test]
    fn stream_completed_defaults_retryable_false_for_old_wire_messages() {
        // Given JSON for a StreamCompleted shaped as before the retryable
        // field existed (an error completion from an older publisher).
        let json = format!(
            r#"{{"session_id":"{}","reason":"error","dispatched_at":"1970-01-01T00:00:00Z"}}"#,
            SessionId::new()
        );

        // When deserializing.
        let back: StreamCompleted = serde_json::from_str(&json).expect("deserialize");

        // Then the completion deserializes with retryable false, so the
        // watchdog treats it exactly as today's path does.
        assert_eq!(back.reason, StreamCompletedReason::Error);
        assert!(!back.retryable);
    }

    #[rstest::rstest]
    #[test]
    fn schemas_are_declared_for_every_crossing_message() {
        // Given the crossing messages.
        // When reading their schema ids.
        // Then each has a schema (compile-time proof of the impls).
        let _ = <CancelTurn as trouper::schema::Schema>::schema_id();
        let _ = <SendToLlmProvider as trouper::schema::Schema>::schema_id();
        let _ = <StreamActivity as trouper::schema::Schema>::schema_id();
        let _ = <StreamCompleted as trouper::schema::Schema>::schema_id();
        let _ = <StreamToken as trouper::schema::Schema>::schema_id();
    }
}
