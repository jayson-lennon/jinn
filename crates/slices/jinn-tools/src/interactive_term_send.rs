//! `interactive_term_send` built-in tool — sends input to this session's own
//! terminal.
//!
//! All of `text`, `keys`, and `enter` are optional: a call with none of them
//! is a **pure screen sync** (the actor re-drains briefly and returns the
//! current screen without writing anything to the PTY). While the user holds
//! control (takeover), input is refused and the call **fails** with just the
//! wait notice — no screen is returned (the user's terminal is theirs to
//! read); the notice instructs the model to stop and wait.
//!
//! Each call blocks until the screen settles, then returns the updated
//! rendered screen. The tool always targets the **calling chat session's**
//! terminal (resolved from the tool context) — there is no cross-session
//! addressing.

use std::time::Duration;

use futures::FutureExt;

use crate::interactive_term::StreamCtx;
use crate::tool_types::ToolContext;
use jinn_core_types::ToolCallId;
use jinn_core_types::tool_types::{ToolCall, ToolDefinition, ToolResult};
use jinn_term_msg::TermExitInfo;
use jinn_term_msg::command::{SendTermOutcome, TermScreen};

use super::BoxedToolFuture;
use super::interactive_term::{failure_result, parse, success_result};
use jinn_tools_msg::notices::USER_HAS_CONTROL_NOTICE;

/// Defensive outer bound on the ask; mirrors the spawn tool.
const ASK_MARGIN: Duration = Duration::from_secs(5);

/// Returns the tool definition for the `interactive_term_send` built-in tool.
pub fn definition() -> ToolDefinition {
    ToolDefinition {
        name: "interactive_term_send".to_owned(),
        description: "Send input to this session's running `interactive_term` terminal: type text, \
            press named keys, or both — then receive the updated rendered screen. \
            \
            Named keys: \"enter\", \"esc\", \"tab\", \"backspace\", \"delete\", \"up\", \"down\", \
            \"left\", \"right\", \"home\", \"end\", \"pageup\", \"pagedown\", \"ctrl+<letter>\" \
            (e.g. \"ctrl+c\"), \"alt+<key>\", or any single character. \
            \
            BLOCKING: returns after the screen output settles. If the user has taken control of \
            the terminal, your input is NOT delivered — the result tells you to stop and wait."
            .to_owned(),
        prompt_snippet: Some(
            "Send text/keys to this session's interactive_term terminal and get the updated screen"
                .to_owned(),
        ),
        prompt_guidelines: vec![
            "After typing text, include \"enter\": true or the keys entry \"enter\" — text alone does not submit.".to_owned(),
            "Snapshot anytime: call with NO arguments to re-render and read the current screen without sending input (useful for polling progress).".to_owned(),
            "If the result says the user has control, STOP and wait for the user to hand the terminal back.".to_owned(),
        ],
        parameters: serde_json::json!({
            "type": "object",
            "properties": {
                "text": {
                    "type": "string",
                    "description": "Text to type verbatim (optional)"
                },
                "keys": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "Named keys to press in order, e.g. [\"ctrl+c\"], [\"up\", \"enter\"] (optional)"
                },
                "enter": {
                    "type": "boolean",
                    "description": "Press enter after the text/keys (optional, default false)"
                },
                "settle_time_ms": {
                    "type": "number",
                    "description": "The screen is returned when its output settles (stops changing), or when this many milliseconds have elapsed, whichever comes first. This is NOT a way to sleep and wait. Omit it or pass 0 for the default of 3000 (configured by [term] settle_max_wait_ms)."
                }
            },
            "required": []
        }),
        server_tool_type: None,
    }
}

/// Executes the `interactive_term_send` built-in tool.
pub fn execute(call: ToolCall, ctx: ToolContext) -> BoxedToolFuture {
    let tool_call_id = call.id;
    let tool_name = call.name;

    // `max_duration_secs` cannot apply here: an interactive program outlives
    // its calls and nothing is killed at any limit. Refused before anything
    // else so a refused call never reaches the coordinator.
    if parse::has_max_duration_secs(&call.arguments) {
        return super::interactive_term::failure_future(
            &tool_call_id,
            &tool_name,
            parse::MAX_DURATION_NOT_APPLICABLE,
        );
    }

    // Target: the calling chat session's own terminal. There is no
    // model-facing session argument — cross-session addressing cannot happen.
    let Some(chat_session_id) = ctx.session_id.clone() else {
        return super::interactive_term::failure_future(
            &tool_call_id,
            &tool_name,
            "interactive_term_send requires a chat session context (none is active). \
             Spawn a terminal with interactive_term from within a conversation session first.",
        );
    };

    // Settle cap: the call's `settle_time_ms`, else the configured default.
    // Resolved while `ctx` is still whole, before the coordinator handle is
    // moved out of it.
    let max_wait = parse::settle_time_ms(&call.arguments).map_or_else(
        || Duration::from_millis(super::interactive_term::default_settle_ms(&ctx)),
        Duration::from_millis,
    );

    let Some(coordinator) = ctx.interactive_term else {
        return super::interactive_term::failure_future(
            &tool_call_id,
            &tool_name,
            "interactive-term coordinator is unavailable (this should only happen in tests)",
        );
    };

    let text = parse::string_field(&call.arguments, "text");
    let keys = parse::keys_field(&call.arguments, "keys");
    let enter = parse::bool_field(&call.arguments, "enter");
    let ask_timeout = max_wait + ASK_MARGIN;

    // Stream context for the settle wait's delta events (watchdog keepalive).
    let turn = ctx.turn;
    let stream_ctx = ctx.session_id.clone().map(|session_id| StreamCtx {
        session_id,
        turn,
        tool_call_id: tool_call_id.clone(),
    });

    async move {
        // `AskRequest` needs `.send()` to become a future; the keepalive
        // pacer publishes heartbeats while the ask blocks on the settle wait.
        let ask_fut = coordinator.send_input(
            chat_session_id.clone(),
            text.clone(),
            keys.clone(),
            enter,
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
                    "interactive_term_send timed out after {ask_timeout:?} with no reply from the coordinator."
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
            SendTermOutcome::Sent(screen) => success_result(
                &tool_call_id,
                &tool_name,
                &screen.screen,
                screen.exited.as_ref(),
                None,
            ),
            SendTermOutcome::UserHasControl => failure_result(
                &tool_call_id,
                &tool_name,
                USER_HAS_CONTROL_NOTICE,
            ),
            SendTermOutcome::UnknownSession => failure_result(
                &tool_call_id,
                &tool_name,
                "no live terminal for this session — spawn one with interactive_term.",
            ),
            SendTermOutcome::Exited(screen) => format_exited(&tool_call_id, &tool_name, &screen),
        }
    }
    .boxed()
}

/// Formats the already-exited outcome: exit summary ahead of the screen.
fn format_exited(tool_call_id: &ToolCallId, tool_name: &str, screen: &TermScreen) -> ToolResult {
    let code = screen
        .exited
        .as_ref()
        .map_or_else(|| "exited".to_owned(), TermExitInfo::summary);
    let mut result = success_result(
        tool_call_id,
        tool_name,
        &screen.screen,
        screen.exited.as_ref(),
        None,
    );
    result.content = format!("The session has already {code}.\n\n{}", result.content);
    result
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
        for rule in ["SNAPSHOT", "Never pipe or redirect", "check on progress"] {
            assert!(!d.contains(rule), "description still carries {rule:?}: {d}");
        }
    }

    #[rstest::rstest]
    #[case("include \"enter\": true")]
    #[case("call with NO arguments to re-render")]
    #[case("user has control, STOP and wait")]
    fn guidelines_hold_every_rule(#[case] rule: &str) {
        // Given the tool's definition.
        // When reading the guidelines.
        // Then each behavioral rule appears exactly once.
        let n = guidelines().iter().filter(|g| g.contains(rule)).count();
        assert_eq!(n, 1, "{rule:?} appears {n} times in {:?}", guidelines());
    }
}
