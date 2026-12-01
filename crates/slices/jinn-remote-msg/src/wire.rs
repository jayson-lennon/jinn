//! The HTTP wire payloads of the external control surface.
//!
//! These are the exact JSON shapes `POST /send`, `POST /run`,
//! `GET /sessions`, and `GET /health` exchange. They are plain data so
//! both clients — the `jinn remote` CLI and a bare `curl` — can be
//! written against the same types the server deserializes.

use jinn_core_types::NameFilter;
use jinn_core_types::ReasoningEffort;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

/// How an external message is delivered to its target session.
///
/// The caller decides explicitly; there is no phase-based auto routing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SendMode {
    /// Queue behind any in-flight turn — the ordinary delivery path.
    Queue,
    /// Steer the running turn at its next prompt-assembly boundary.
    /// A steer aimed at an idle session falls back to queue delivery;
    /// the ack reports that with `fell_back: true`.
    Steer,
}

/// What happened to an accepted send.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SendStatus {
    /// The text was queued onto the session's message queue.
    Queued,
    /// The text was appended to the session's steering buffer.
    Steered,
}

/// `POST /send` — deliver text into an existing live session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SendRequest {
    /// The target session's id, as a UUID string.
    pub session_id: String,
    /// The text to deliver.
    pub text: String,
    /// Queue or steer. Absent reads as [`SendMode::Queue`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<SendMode>,
}

/// The `POST /send` acknowledgement: the text was accepted onto the
/// delivery path. This is fire-and-forget — it does not wait for the
/// turn to start.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SendAck {
    /// Whether the text queued or steered.
    pub status: SendStatus,
    /// The session the text was delivered to (echoes the request).
    pub session_id: String,
    /// True when a `steer` request found its target idle and was
    /// delivered as an ordinary queue message instead.
    pub fell_back: bool,
}

/// One live session as `GET /sessions` reports it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionInfo {
    /// The session's id, as a UUID string.
    pub id: String,
    /// The session's title, when one has been set.
    pub title: Option<String>,
    /// The session's phase: `idle`, `streaming`, `working`, or
    /// `cancelling`.
    pub phase: String,
    /// Whether the session is a bot run. Bot targets are refused by
    /// `POST /send` in v1.
    pub bot: bool,
}

/// `GET /sessions` — the live in-memory sessions of this instance.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionsResponse {
    pub sessions: Vec<SessionInfo>,
}

/// `GET /health` — instance identity, so a client can confirm it is
/// talking to the instance it selected.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HealthResponse {
    /// The serving process's pid.
    pub pid: u32,
    /// The serving binary's version.
    pub version: String,
    /// The port the control surface actually bound (resolved from the
    /// configured port 0).
    pub port: u16,
}

/// The error body every non-2xx response carries.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ErrorBody {
    pub error: String,
}

/// The server-side wait for a `POST /run` when the request names none
/// and when the request's `timeout_secs` is `0`.
///
/// Ten minutes: long enough for a tool-heavy turn, short enough that a
/// stuck one frees the connection.
pub const DEFAULT_RUN_TIMEOUT_SECS: u64 = 600;

/// The longest server-side wait a `POST /run` may ask for.
pub const MAX_RUN_TIMEOUT_SECS: u64 = 3600;

/// The tools a `POST /run` session never has, whatever the request's
/// tool filter says.
///
/// Each of these only means something inside a session tree — a bot
/// reporting to its parent, a session spawning a child, a workflow
/// loading a bot file — and a run is a provider call, not a node in one.
/// Withholding them through the filter, rather than by name lookup at
/// call time, is what keeps the prompt and the dispatcher agreeing on
/// the same tool list.
pub const WITHHELD_TOOLS: &[&str] = &["conclude", "notify_parent", "spawn_subagent", "load_bot"];

/// Withholds every name in [`WITHHELD_TOOLS`] from `filter`, whichever
/// mode it is in.
///
/// `NameFilter::withhold` already does the right thing per mode — deny
/// inserts the name, allow drops every pattern covering it — so this is
/// the list applied through it, and the one place the list is applied.
#[must_use]
pub fn apply_withheld(mut filter: NameFilter) -> NameFilter {
    for name in WITHHELD_TOOLS {
        filter.withhold(name);
    }
    filter
}

/// Whether a `POST /run` request's tool filter permits `name`, after
/// the withheld list is applied. The one predicate the contract exposes
/// so a client can predict the server's gate without re-deriving it.
#[must_use]
pub fn run_tool_permits(filter: &NameFilter, name: &str) -> bool {
    !WITHHELD_TOOLS.contains(&name) && filter.permits(name)
}

/// `POST /run` — one provider request: a prompt run in a fresh session
/// built from the request's profile, answered when the turn ends.
///
/// Every optional field replaces what the instance would otherwise
/// supply: the tool and skill filters replace the configured `[tools]`
/// and `[skills]` defaults, `mcp` replaces the auto-enabled servers when
/// non-empty, `model` and `persona` replace the active session's. An
/// absent field is the configured default, never "nothing".
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunRequest {
    /// The prompt, run as the session's one user turn.
    pub prompt: String,
    /// The tools the run may use, as a `[tools.tool_filter]`-shaped
    /// filter. Absent reads as the configured default filter.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tools: Option<NameFilter>,
    /// The skills the run may load, as a `[skills.skill_filter]`-shaped
    /// filter. Absent reads as the configured default filter.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skills: Option<NameFilter>,
    /// The configured `[mcp.<name>]` servers to enable for the run. An
    /// empty set reads as the configured auto-enabled set.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub mcp: BTreeSet<String>,
    /// The model, as an expanded `provider/model` id or a configured
    /// alias. Absent inherits the active session's model.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// The routing endpoint tag the run's model must already pin. A pin
    /// is a per-model default in `providers.toml`, so this field can
    /// only confirm the pin, never set one; a tag the model does not
    /// pin is refused.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
    /// The persona name. Absent inherits the active session's persona.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub persona: Option<String>,
    /// The reasoning effort. Absent inherits the active session's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<ReasoningEffort>,
    /// How long the server holds the connection for the turn. `0` or
    /// absent reads as [`DEFAULT_RUN_TIMEOUT_SECS`]; above
    /// [`MAX_RUN_TIMEOUT_SECS`] is refused.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_secs: Option<u64>,
}

impl RunRequest {
    /// The server-side wait this request asks for, with `0` and absent
    /// both reading as the default.
    #[must_use]
    pub fn effective_timeout_secs(&self) -> u64 {
        match self.timeout_secs {
            Some(secs) if secs > 0 => secs,
            _ => DEFAULT_RUN_TIMEOUT_SECS,
        }
    }
}

/// How a `POST /run` turn ended, as the reply reports it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunOutcome {
    /// The turn ran to completion without an error entry.
    Succeeded,
    /// The turn ended with an error entry; `text` carries its message.
    Error,
    /// The turn was cancelled — by the server's deadline, or from a
    /// surface the user was looking at; `text` carries whatever the
    /// session had produced.
    Canceled,
}

/// The `POST /run` reply: the run's final text, how it ended, and the
/// session it ran in (findable in the Archive picker afterwards).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunResponse {
    /// The last history entry's text at the turn's end.
    pub text: String,
    /// How the turn ended.
    pub outcome: RunOutcome,
    /// The session the run executed in, as a UUID string.
    pub session_id: String,
}

#[cfg(test)]
mod tests {
    #![allow(
        clippy::expect_used,
        reason = "test assertions need expect to state what went wrong"
    )]

    use super::*;
    use jinn_core_types::FilterMode;

    #[rstest::rstest]
    #[test]
    fn run_request_json_round_trips() {
        // Given a request with every field set.
        let original = RunRequest {
            prompt: "summarize this".to_owned(),
            tools: Some(NameFilter::deny(["bash"])),
            skills: Some(NameFilter {
                mode: FilterMode::Allow,
                names: ["rust-programming".to_owned()].into_iter().collect(),
            }),
            mcp: ["github".to_owned()].into_iter().collect(),
            model: Some("openrouter/anthropic/claude-sonnet-4".to_owned()),
            endpoint: Some("anthropic".to_owned()),
            persona: Some("reviewer".to_owned()),
            reasoning_effort: Some(ReasoningEffort::High),
            timeout_secs: Some(120),
        };

        // When serializing then re-parsing.
        let raw = serde_json::to_string(&original).expect("serialize");
        let parsed: RunRequest = serde_json::from_str(&raw).expect("parse");

        // Then it equals the original.
        assert_eq!(parsed, original);
    }

    #[rstest::rstest]
    #[test]
    fn a_minimal_run_request_needs_only_a_prompt() {
        // Given a JSON body carrying nothing but a prompt.
        let raw = r#"{"prompt":"hello"}"#;

        // When parsing.
        let parsed: RunRequest = serde_json::from_str(raw).expect("parse");

        // Then every optional field is absent and the timeout reads as the default.
        assert!(parsed.tools.is_none());
        assert!(parsed.mcp.is_empty());
        assert_eq!(parsed.effective_timeout_secs(), DEFAULT_RUN_TIMEOUT_SECS);
    }

    #[rstest::rstest]
    #[test]
    fn apply_withheld_drops_the_four_from_an_allow_filter_and_keeps_the_rest() {
        // Given an allow filter naming the four withheld tools and two others.
        let filter = NameFilter {
            mode: FilterMode::Allow,
            names: [
                "conclude",
                "notify_parent",
                "spawn_subagent",
                "load_bot",
                "read",
                "grep",
            ]
            .into_iter()
            .map(ToOwned::to_owned)
            .collect(),
        };

        // When applying the withheld list.
        let filtered = apply_withheld(filter);

        // Then the four are withheld and the two others survive.
        assert!(!filtered.permits("conclude"));
        assert!(!filtered.permits("notify_parent"));
        assert!(!filtered.permits("spawn_subagent"));
        assert!(!filtered.permits("load_bot"));
        assert!(filtered.permits("read"));
        assert!(filtered.permits("grep"));
    }

    #[rstest::rstest]
    #[test]
    fn apply_withheld_inserts_the_four_into_a_deny_filter() {
        // Given a deny filter naming one unrelated tool.
        let filter = NameFilter::deny(["bash"]);

        // When applying the withheld list.
        let filtered = apply_withheld(filter);

        // Then the four are withheld alongside the original and everything else is permitted.
        assert!(!filtered.permits("conclude"));
        assert!(!filtered.permits("notify_parent"));
        assert!(!filtered.permits("spawn_subagent"));
        assert!(!filtered.permits("load_bot"));
        assert!(!filtered.permits("bash"));
        assert!(filtered.permits("read"));
    }

    #[rstest::rstest]
    #[test]
    fn apply_withheld_strips_a_glob_covering_a_withheld_name_in_allow_mode() {
        // Given an allow filter whose glob covers a withheld tool.
        let filter = NameFilter {
            mode: FilterMode::Allow,
            names: ["spawn_*".to_owned(), "read".to_owned()]
                .into_iter()
                .collect(),
        };

        // When applying the withheld list.
        let filtered = apply_withheld(filter);

        // Then the covering glob is gone — the withheld name cannot slip back through it.
        assert!(!filtered.permits("spawn_subagent"));
        assert!(filtered.permits("read"));
    }
}
