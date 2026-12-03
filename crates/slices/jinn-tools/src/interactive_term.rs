//! `interactive_term` built-in tool — spawns an interactive program in a PTY.
//!
//! Each call is **blocking**: it asks the term actor (via [`jinn_term_msg::TermHandle`]) to spawn
//! the command and waits for the screen to settle (quiet window capped at
//! `max_wait`), then returns the rendered screen. The session persists in
//! the coordinator across calls; drive it with `interactive_term_send` and
//! clean up with `interactive_term_kill`.
//!
//! Unlike every other tool child, this one runs **with** a controlling
//! terminal (a PTY) — the deliberate inverse of the bash tool's isolation.

use std::time::Duration;

use futures::FutureExt;

use crate::tool_types::ToolContext;
use jinn_core_types::ToolCallId;
use jinn_core_types::tool_types::{ToolCall, ToolDefinition, ToolResult};
use jinn_preferences_config::schemas::term::InteractiveTermPrefs;
use jinn_term_msg::DEFAULT_PTY_SIZE;
use jinn_term_msg::command::SpawnTermOutcome;

use super::BoxedToolFuture;
use jinn_tools_msg::truncation::{DEFAULT_MAX_BYTES, DEFAULT_MAX_LINES, truncate_tail};

/// Identifies the tool call for streaming output (watchdog keepalive).
#[derive(Debug, Clone)]
pub struct StreamCtx {
    /// The chat session running the tool call.
    pub session_id: jinn_core_types::SessionId,
    /// The turn the tool call belongs to.
    pub turn: jinn_core_types::turn_identity::TurnToken,
    /// The tool call the deltas are attributed to.
    pub tool_call_id: jinn_core_types::ToolCallId,
}

/// Shared tool-call parsing across the three interactive-term tools.
pub(crate) mod parse {
    use serde_json::Value;

    /// The failure a call receives when it carries `max_duration_secs`.
    ///
    /// The name is advertised as a reserved argument for every tool, so an
    /// agent reaches for it here to make the call wait. An interactive
    /// program is meant to outlive its calls; nothing is killed at any
    /// limit, so the argument cannot apply. The notice says so and names the
    /// right tool for waiting.
    pub const MAX_DURATION_NOT_APPLICABLE: &str = "Interactive sessions run indefinitely until manually terminated; max_duration_secs does not apply. If you want to wait for the interactive session, use a bash sleep in your next tool call";

    /// Whether a tool call's arguments carry the reserved `max_duration_secs`
    /// key, whatever its value.
    ///
    /// Malformed JSON or a non-object root reads as absent, so the call
    /// proceeds to the tool's own validation, which already reports it.
    #[must_use]
    pub fn has_max_duration_secs(raw: &str) -> bool {
        let Ok(v) = serde_json::from_str::<Value>(raw) else {
            return false;
        };
        v.get("max_duration_secs").is_some()
    }

    /// The per-call settle cap from `settle_time_ms`, when the call supplies
    /// a usable one.
    ///
    /// Returns `None` when the key is absent, is `0`, is not a whole number,
    /// or the JSON is malformed — each means "use the configured default".
    /// Only this key is read: `max_duration_secs` and the legacy `timeout`
    /// are kill-timer names on other tools and never reach a settle wait.
    #[must_use]
    pub fn settle_time_ms(raw: &str) -> Option<u64> {
        let v: Value = serde_json::from_str(raw).ok()?;
        v.get("settle_time_ms")
            .and_then(Value::as_u64)
            .filter(|ms| *ms > 0)
    }

    /// Extracts a string field from the tool-call JSON.
    #[must_use]
    pub fn string_field(raw: &str, field: &str) -> Option<String> {
        let v: Value = serde_json::from_str(raw).ok()?;
        v.get(field)
            .and_then(Value::as_str)
            .map(str::to_owned)
            .filter(|s| !s.is_empty())
    }

    /// Extracts a bool field, defaulting to false.
    #[must_use]
    pub fn bool_field(raw: &str, field: &str) -> bool {
        let Ok(v) = serde_json::from_str::<Value>(raw) else {
            return false;
        };
        v.get(field).and_then(Value::as_bool).unwrap_or(false)
    }

    /// Extracts an array-of-strings field (empty when absent).
    #[must_use]
    pub fn keys_field(raw: &str, field: &str) -> Vec<String> {
        let Ok(v) = serde_json::from_str::<Value>(raw) else {
            return Vec::new();
        };
        v.get(field)
            .and_then(Value::as_array)
            .map_or_default(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
    }
}

/// Per-call settle cap (`settle_time_ms` maps onto it); the tool's own
/// defensive margin below is the only outer bound.
const SPAWN_ASK_MARGIN: Duration = Duration::from_secs(5);

/// The settle cap a call gets when it supplies no `settle_time_ms`: the
/// configured `[term] settle_max_wait_ms`, so one setting governs the default.
///
/// Read live from the context's config layer; an absent section falls back to
/// the schema's default (3000 ms).
pub(crate) fn default_settle_ms(ctx: &ToolContext) -> u64 {
    ctx.config.read::<InteractiveTermPrefs>().settle_max_wait_ms
}

/// Returns the tool definition for the `interactive_term` built-in tool.
pub fn definition() -> ToolDefinition {
    ToolDefinition {
        name: "interactive_term".to_owned(),
        description: "Spawn a program (vim, psql, ssh, htop, a REPL) in a pseudo-terminal and return \
            its rendered screen. BLOCKING: returns once the screen output settles (quiet window, \
            capped), so the result is the program's actual rendered state, not raw bytes. The \
            program keeps running after this returns. Each chat session has at most one terminal: \
            spawning again kills the previous program (unsaved work is lost) and reports it."
            .to_owned(),
        prompt_snippet: Some(
            "Spawn interactive TUI programs (vim, psql, ssh, REPLs) in a PTY; returns the rendered screen"
                .to_owned(),
        ),
        prompt_guidelines: vec![
            "Prefer `bash` for one-shot commands; use this only when the program runs for a long time, needs a full-screen TUI, cursor addressing, or incremental input.".to_owned(),
            "Do NOT add shell redirections, pipes, or grep to the interactive_term command (e.g. \"htop | grep foo\" or \"psql > out.txt\") — the tool returns the rendered SCREEN, so piped/redirected output is silently lost. Run the command bare; filter nothing.".to_owned(),
            "You can snapshot the terminal at any time: call interactive_term_send with NO arguments to re-render and read the current screen without sending input.".to_owned(),
            "Each call BLOCKS until screen output settles and returns the rendered screen — call interactive_term_send afterwards to type text or press named keys (\"enter\", \"tab\", \"ctrl+c\", \"up\").".to_owned(),
            "The spawned program keeps running between calls; its state (REPL variables, vim buffers) persists. Kill the session with interactive_term_kill when finished.".to_owned(),
            "The user may take over the terminal from the TUI. If interactive_term_send reports the user has control, stop and wait — the screen will be delivered to you when they hand it back.".to_owned(),
        ],
        parameters: serde_json::json!({
            "type": "object",
            "properties": {
                "command": {
                    "type": "string",
                    "description": "The interactive command to run (e.g. \"vim notes.txt\", \"psql -d mydb\")"
                },
                "settle_time_ms": {
                    "type": "number",
                    "description": "The screen is returned when its output settles (stops changing), or when this many milliseconds have elapsed, whichever comes first. This is NOT a way to sleep and wait. It exists so frequently-redrawing programs (like htop or a game) still return a readable screen, and so a slow-starting program can be given longer to draw. Raise it for slow starts; omit it or pass 0 for the default of 3000 (configured by [term] settle_max_wait_ms)."
                }
            },
            "required": ["command"]
        }),
        server_tool_type: None,
    }
}

/// Executes the `interactive_term` built-in tool.
pub fn execute(call: ToolCall, ctx: ToolContext) -> BoxedToolFuture {
    let tool_call_id = call.id;
    let tool_name = call.name;

    // `max_duration_secs` cannot apply here: an interactive program outlives
    // its calls and nothing is killed at any limit. Refused before anything
    // else so a refused call never reaches the coordinator.
    if parse::has_max_duration_secs(&call.arguments) {
        return failure_future(
            &tool_call_id,
            &tool_name,
            parse::MAX_DURATION_NOT_APPLICABLE,
        );
    }

    // Every live terminal must be reachable by the user (overlay toggle key +
    // sidebar symbol), which requires a chat-session anchor. Spawning outside
    // a session context is rejected with an explanatory error. Validated
    // before the coordinator lookup so a rejected call never depends on
    // wiring availability.
    let Some(chat_session_id) = ctx.session_id.clone() else {
        return failure_future(
            &tool_call_id,
            &tool_name,
            "interactive_term requires a chat session context (none is active). \
             Run this tool from within a conversation session so the terminal \
             can be linked to it and shown in the TUI.",
        );
    };

    let Some(command) = parse::string_field(&call.arguments, "command") else {
        return failure_future(
            &tool_call_id,
            &tool_name,
            "missing required `command` argument",
        );
    };
    // Settle cap: the call's `settle_time_ms`, else the configured default.
    // Resolved before `ctx` moves into the async block.
    let max_wait = parse::settle_time_ms(&call.arguments).map_or_else(
        || Duration::from_millis(default_settle_ms(&ctx)),
        Duration::from_millis,
    );

    let Some(coordinator) = ctx.interactive_term.clone() else {
        return failure_future(
            &tool_call_id,
            &tool_name,
            "interactive-term coordinator is unavailable (this should only happen in tests)",
        );
    };

    // Defensive outer bound: settle cap + margin so a dead coordinator can't
    // hang the tool loop (mirrors the restart_mcp_server shape).
    let ask_timeout = max_wait + SPAWN_ASK_MARGIN;

    // Spawn size: the overlay's inner rect once known (WYSIWYG); the VT100
    // default before the first frame. Never zero — vt100 panics on a 0-row
    // grid (`last_layout_size` is (0, 0) until the overlay's first frame).
    let size = ctx
        .state
        .as_ref()
        .and_then(|state| {
            state
                .read()
                .term_tabs()
                .map(|cell| cell.read().spawn_size())
        })
        .unwrap_or(DEFAULT_PTY_SIZE);

    // Stream context so the coordinator's settle wait emits deltas attributed
    // to this tool call (watchdog keepalive).
    let turn = ctx.turn;
    let stream_ctx = ctx.session_id.clone().map(|session_id| StreamCtx {
        session_id,
        turn,
        tool_call_id: tool_call_id.clone(),
    });

    async move {
        // The keepalive pacer publishes heartbeats while the ask blocks
        // on the settle wait.
        let ask_fut = coordinator.spawn_term(
            chat_session_id.clone(),
            command.clone(),
            ctx.cwd.clone(),
            size,
            max_wait,
        );
        let replied =
            super::interactive_term::with_keepalive(ctx.bus, stream_ctx, ask_timeout, ask_fut)
                .await;

        // `None` = the defensive outer bound elapsed without a reply.
        let Some(replied) = replied else {
            return failure_result(
                &tool_call_id,
                &tool_name,
                &format!(
                    "interactive_term timed out after {ask_timeout:?} with no reply from the coordinator."
                ),
            );
        };

        let replied = match replied {
            Ok(replied) => replied,
            Err(_send_err) => {
                return failure_result(
                    &tool_call_id,
                    &tool_name,
                    "interactive-term coordinator is unreachable (mailbox failure).",
                );
            }
        };

        match replied {
            SpawnTermOutcome::Started {
                screen,
                killed_previous,
            } => success_result(
                &tool_call_id,
                &tool_name,
                &screen.screen,
                screen.exited.as_ref(),
                killed_previous.as_ref(),
            ),
            SpawnTermOutcome::Failed(msg) => {
                failure_result(&tool_call_id, &tool_name, &format!("failed to spawn `{command}`: {msg}"))
            }
        }
    }
    .boxed()
}

pub(crate) fn failure_future(
    tool_call_id: &ToolCallId,
    tool_name: &str,
    msg: &str,
) -> std::pin::Pin<Box<dyn Future<Output = ToolResult> + Send>> {
    futures::future::ready(failure_result(tool_call_id, tool_name, msg)).boxed()
}

/// Builds a success [`ToolResult`] with the screen, exit info, and usage hints.
pub(crate) fn success_result(
    tool_call_id: &ToolCallId,
    tool_name: &str,
    screen: &str,
    exited: Option<&jinn_term_msg::TermExitInfo>,
    killed_previous: Option<&jinn_term_msg::command::KilledPrevious>,
) -> ToolResult {
    let exit_line =
        exited.map_or_default(|info| format!("\n\nThe program has {0}.", info.summary()));
    let kill_line = killed_previous.map_or_default(|killed| {
        format!(
            "\n\nNOTE: This session already had a live terminal, which was \
                 killed to start this one ({}).",
            killed.exited.summary()
        )
    });
    let body = format!("{screen}{exit_line}{kill_line}\n\n{}", usage_footer());
    let truncated = truncate_tail(&body, DEFAULT_MAX_LINES, DEFAULT_MAX_BYTES);
    let full_content = truncated.truncated.then_some(body);
    ToolResult {
        tool_call_id: tool_call_id.clone(),
        name: tool_name.to_owned(),
        content: truncated.content,
        success: true,
        full_content,
        truncation: truncated.meta,
        pin_position: None,
        attachments: Vec::new(),
    }
}

/// The usage footer appended to every interactive-term result.
pub(crate) fn usage_footer() -> String {
    "USAGE: send input with interactive_term_send; kill with interactive_term_kill. \
     Take a snapshot anytime with a no-argument interactive_term_send — do not \
     pipe or redirect output, the rendered screen IS the result."
        .to_owned()
}

/// Builds a failure [`ToolResult`].
pub(crate) fn failure_result(tool_call_id: &ToolCallId, tool_name: &str, msg: &str) -> ToolResult {
    ToolResult {
        tool_call_id: tool_call_id.clone(),
        name: tool_name.to_owned(),
        content: msg.to_owned(),
        success: false,
        full_content: None,
        truncation: None,
        pin_position: None,
        attachments: Vec::new(),
    }
}

/// Runs `ask_fut`, publishing a heartbeat [`ToolExecutionOutput`] every
/// second so the stall watchdog sees the interactive call as active.
///
/// This is the tool-layer counterpart of the bash tool's output streaming:
/// the keepalive must originate where `tool_call_id` lives (the tool), not in
/// the coordinator actor. The pacer is aborted when the ask completes.
/// Returns `None` when the ask exceeded `ask_timeout`.
pub(crate) async fn with_keepalive<F, T>(
    bus: Option<jinn_kernel::common::services::bus_service::BusService>,
    stream_ctx: Option<StreamCtx>,
    ask_timeout: Duration,
    ask_fut: F,
) -> Option<T>
where
    F: std::future::Future<Output = T>,
{
    let pacer = bus.zip(stream_ctx).map(|(bus, ctx)| {
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(Duration::from_secs(1));
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            // First tick fires immediately; skip it (the call just started).
            tick.tick().await;
            loop {
                tick.tick().await;
                bus.publish(jinn_tools_msg::ToolExecutionOutput {
                    session_id: ctx.session_id.clone(),
                    turn: ctx.turn,
                    tool_call_id: ctx.tool_call_id.clone(),
                    output: "…".to_owned(),
                    kind: jinn_tools_msg::ToolOutputKind::Normal,
                })
                .await;
            }
        })
    });
    let result = tokio::time::timeout(ask_timeout, ask_fut).await;
    if let Some(pacer) = &pacer {
        pacer.abort();
    }
    result.ok()
}

#[cfg(test)]
mod tests {
    use super::StreamCtx;
    use std::time::Duration;

    #[rstest::rstest]
    #[tokio::test]
    async fn keepalive_publishes_heartbeats_during_long_ask() {
        // Given a recording bus and a stream context.
        let (bus, audit) = jinn_kernel::common::services::bus_service::BusService::new_recording();
        let ctx = Some(StreamCtx {
            session_id: jinn_core_types::SessionId::new(),
            turn: crate::tool_types::test_turn(),
            tool_call_id: "call-1".into(),
        });

        // When wrapping an ask that takes longer than two heartbeat ticks.
        let result = super::with_keepalive(
            Some(bus),
            ctx,
            Duration::from_secs(10),
            // wall-clock-under-test: the heartbeat interval is the subject —
            // the test asserts that heartbeats were published over a span
            // of real time.
            tokio::time::sleep(Duration::from_millis(2500)),
        )
        .await;

        // Then the ask result passes through.
        assert!(result.is_some());
        // And the watchdog saw at least two heartbeat outputs.
        let beats = audit.of_type::<jinn_tools_msg::ToolExecutionOutput>();
        assert!(
            beats.len() >= 2,
            "expected >=2 heartbeats over 2.5s, got {}",
            beats.len()
        );
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn keepalive_without_session_publishes_nothing() {
        // Given a recording bus and no stream context (no chat session).
        let (bus, audit) = jinn_kernel::common::services::bus_service::BusService::new_recording();

        // When wrapping the same long ask.
        let result = super::with_keepalive(
            Some(bus),
            None,
            Duration::from_secs(10),
            // wall-clock-under-test: as above — the span over which no
            // heartbeat should appear is the subject.
            tokio::time::sleep(Duration::from_millis(1500)),
        )
        .await;

        // Then the ask result passes through.
        assert!(result.is_some());
        // And no heartbeat was published.
        assert!(
            audit
                .of_type::<jinn_tools_msg::ToolExecutionOutput>()
                .is_empty()
        );
    }
}

#[cfg(test)]
mod guidance_tests {
    #![allow(clippy::expect_used, reason = "test code")]
    use super::*;

    fn description() -> String {
        definition().description
    }

    fn guidelines() -> Vec<String> {
        definition().prompt_guidelines
    }

    #[rstest::rstest]
    fn description_is_the_contract() {
        // Given the tool's definition.
        // When reading the description.
        // Then none of the behavioral rules live there.
        let d = description();
        for rule in [
            "Use this instead of `bash`",
            "do NOT append",
            "Run the command bare",
            "use `bash` instead",
            "SNAPSHOT",
        ] {
            assert!(!d.contains(rule), "description still carries {rule:?}: {d}");
        }
    }

    #[rstest::rstest]
    #[case("Prefer `bash` for one-shot commands")]
    #[case("Do NOT add shell redirections, pipes, or grep")]
    #[case("Run the command bare; filter nothing")]
    #[case("call interactive_term_send with NO arguments to re-render")]
    #[case("Each call BLOCKS until screen output settles")]
    #[case("Kill the session with interactive_term_kill")]
    #[case("the user has control, stop and wait")]
    fn guidelines_hold_every_rule(#[case] rule: &str) {
        // Given the tool's definition.
        // When reading the guidelines.
        // Then each behavioral rule appears exactly once.
        let n = guidelines().iter().filter(|g| g.contains(rule)).count();
        assert_eq!(n, 1, "{rule:?} appears {n} times in {:?}", guidelines());
    }
}
