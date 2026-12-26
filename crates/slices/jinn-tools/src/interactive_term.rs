//! `interactive_term` built-in tool — the PTY interactive-terminal interface.
//!
//! One tool, four actions:
//!
//! - `spawn` starts a program in a pseudo-terminal, replacing this session's
//!   previous one, and returns the settled screen.
//! - `send` types text, presses named keys, or both, then returns the settled
//!   screen. A call with none of `text`, `keys`, or `enter` is a **snapshot**.
//! - `snapshot` writes nothing to the PTY and returns the current screen after
//!   a settle wait.
//! - `kill` terminates the whole process group and returns the final screen,
//!   a transcript tail, and the exit summary. It stays idempotent on an
//!   already-exited terminal.
//!
//! Every action is **blocking** in the sense that it asks the term actor (via
//! [`jinn_term_msg::TermHandle`]) and waits for the screen to settle (quiet
//! window capped by `[term] settle_max_wait_ms`). The program itself outlives
//! every call; the session persists in the coordinator between calls.
//!
//! **Letting a program run is `wait_secs`.** A call carrying it holds for
//! that long before its screen is taken, so one call does the
//! start-it-and-come-back-later job. The wait has no ceiling and no timer of
//! its own, so a call's result never depends on how long it waited: a
//! ten-minute wait returns what a five-second wait returns for the same
//! terminal. The wait runs here, in the tool's own task, never inside the
//! terminal actor: the actor serves every session's terminal from one
//! mailbox, and a long wait there would hold them all. While it waits the
//! tool polls the terminal's liveness, so a program that exits or a user who
//! takes control ends the wait early.
//!
//! Every action targets the **calling chat session's** terminal — there is no
//! model-facing terminal id and no cross-session addressing. An agent input
//! while the user holds control is refused and the call **fails** with only the
//! wait notice and no screen.
//!
//! Unlike every other tool child, this one runs **with** a controlling
//! terminal (a PTY) — the deliberate inverse of the bash tool's isolation.

use std::time::Duration;

#[cfg(test)]
use std::cell::Cell;

use futures::FutureExt;

use crate::tool_types::ToolContext;
use jinn_core_types::ToolCallId;
use jinn_core_types::tool_types::{ToolCall, ToolDefinition, ToolResult};
use jinn_term_msg::command::{
    KillTermOutcome, KilledPrevious, SendTermOutcome, SpawnTermOutcome, TermLivenessOutcome,
    TermScreen,
};
use jinn_term_msg::{DEFAULT_PTY_SIZE, TermHandle};
use jinn_term_msg::{TermAskError, TermExitInfo};

use super::BoxedToolFuture;
use jinn_tools_msg::notices::USER_HAS_CONTROL_NOTICE;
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

/// The four operations the tool offers, and the value of its `action` field.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    /// Start a program in the session's PTY.
    Spawn,
    /// Type text or press named keys, then return the settled screen.
    Send,
    /// Return the current screen without writing anything to the PTY.
    Snapshot,
    /// Terminate the session's PTY process group.
    Kill,
}

impl Action {
    /// The four values the schema advertises, in the order the failure names them.
    pub const VALUES: [&'static str; 4] = ["spawn", "send", "snapshot", "kill"];

    /// Reads the `action` field from the call's arguments.
    ///
    /// `None` when the key is absent or names no known action; the caller
    /// reports it before the coordinator is consulted.
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match parse::string_field(raw, "action")?.as_str() {
            "spawn" => Some(Self::Spawn),
            "send" => Some(Self::Send),
            "snapshot" => Some(Self::Snapshot),
            "kill" => Some(Self::Kill),
            _ => None,
        }
    }

    /// The failure text an unknown or missing `action` receives.
    #[must_use]
    pub fn unknown_action_notice() -> String {
        format!(
            "missing or unknown `action`; expected one of {}",
            Self::VALUES
                .iter()
                .map(|v| format!("`{v}`"))
                .collect::<Vec<_>>()
                .join(", ")
        )
    }
}

/// Shared tool-call parsing across the terminal tool's actions.
pub(crate) mod parse {
    use serde_json::Value;

    /// The failure a call receives when it carries `max_duration_secs`.
    ///
    /// The name is advertised as a reserved argument for every tool, so an
    /// agent reaches for it here to make the call wait. An interactive
    /// program is meant to outlive its calls; nothing is killed at any
    /// limit, so the argument cannot apply. The notice says so and names the
    /// argument that does wait.
    pub const MAX_DURATION_NOT_APPLICABLE: &str = "Interactive sessions run indefinitely until manually terminated; max_duration_secs does not apply. To let the program run before reading its screen, pass wait_secs.";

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

    /// How long the call lets the program run before its screen is taken,
    /// from `wait_secs`, when the call supplies a usable one.
    ///
    /// Returns `None` when the key is absent, is `0`, is not a whole number,
    /// or the JSON is malformed — each means "take the screen now". Only
    /// this key is read: `max_duration_secs` and the legacy `timeout` are
    /// kill-timer names on other tools and never lengthen a call.
    #[must_use]
    pub fn wait_secs(raw: &str) -> Option<super::WaitSecs> {
        let v: Value = serde_json::from_str(raw).ok()?;
        v.get("wait_secs")
            .and_then(Value::as_u64)
            .filter(|secs| *secs > 0)
            .map(super::WaitSecs)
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

/// Returns the tool definition for the `interactive_term` built-in tool.
pub fn definition() -> ToolDefinition {
    ToolDefinition {
        name: "interactive_term".to_owned(),
        description: "Drive a program (vim, psql, ssh, htop, a REPL) running in this session's \
            pseudo-terminal. `action` selects the operation. `spawn` starts `command` (replacing \
            this session's previous terminal, which is killed and reported) and returns the \
            settled screen. `send` types `text`, presses `keys`, or both, and returns the settled \
            screen. `snapshot` writes nothing and returns the current screen. `wait_secs` on any of \
            those three lets the program run that long first, ending early if it exits. `kill` \
            terminates the \
            whole process group and returns the final screen, a transcript tail, and the exit \
            code — safe on an already-exited terminal. Every action BLOCKS until the screen output \
            settles (quiet window, capped) and returns the rendered screen, not raw bytes. The \
            program keeps running after the call returns. Each chat session has at most one \
            terminal."
            .to_owned(),
        prompt_snippet: Some(
            "Spawn and drive an interactive TUI program (vim, psql, ssh, REPLs) in a PTY; returns the rendered screen"
                .to_owned(),
        ),
        prompt_guidelines: vec![
            r#"Prefer `bash` for one-shot commands; use this only when the program runs for a long time, needs a full-screen TUI, cursor addressing, or incremental input.
Do NOT add shell redirections, pipes, or grep to the `command` (e.g. "htop | grep foo" or "psql > out.txt") — the tool returns the rendered SCREEN, so piped/redirected output is silently lost. Run the command bare; filter nothing.
After typing text with `send`, include "enter": true or the keys entry "enter" — text alone does not submit.
To let a program run and come back to it later, pass `wait_secs` (for example on a `snapshot`): the call holds that long, less if the program exits or the user takes control, then returns the screen. Use it instead of sleeping in `bash`.
Snapshot the terminal at any time with `action: "snapshot"`: it writes nothing and returns the current screen.
The user may take over the terminal from the TUI. If a call reports the user has control, stop and wait — the screen will be delivered to you when they hand it back.
Kill the session with `action: "kill"` when finished so no processes are left running; a repeat kill is safe and returns the recorded final state."#
                .to_owned(),
        ],
        parameters: serde_json::json!({
            "type": "object",
            "properties": {
                "action": {
                    "type": "string",
                    "enum": ["spawn", "send", "snapshot", "kill"],
                    "description": "The operation: `spawn` starts `command`; `send` types `text`/`keys`/`enter`; `snapshot` returns the screen without writing; `kill` terminates the process group."
                },
                "command": {
                    "type": "string",
                    "description": "The interactive command to run (e.g. \"vim notes.txt\", \"psql -d mydb\"). Required for `spawn`."
                },
                "text": {
                    "type": "string",
                    "description": "For `send`: text to type verbatim (optional)"
                },
                "keys": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "For `send`: named keys to press in order, e.g. [\"ctrl+c\"], [\"up\", \"enter\"] (optional)"
                },
                "enter": {
                    "type": "boolean",
                    "description": "For `send`: press enter after the text/keys (optional, default false)"
                },
                "wait_secs": {
                    "type": "number",
                    "description": "How many seconds to let the program run before this call takes its screen. Use it to wait for a long-running program and read its progress in one call. The wait ends early if the program exits (the result then carries the exit code)."
                }
            },
            "required": ["action"]
        }),
        server_tool_type: None,
    }
}

/// Everything `execute` needs once the call has been validated.
struct Prepared {
    tool_call_id: ToolCallId,
    tool_name: String,
    action: Action,
    chat_session_id: jinn_core_types::SessionId,
    /// Present for `spawn` only.
    command: Option<String>,
    coordinator: std::sync::Arc<dyn TermHandle>,
    /// How long the call lets the program run first; `None` takes the screen
    /// as soon as it settles.
    wait: Option<WaitSecs>,
    /// `send` input; empty for every other action.
    text: Option<String>,
    keys: Vec<String>,
    enter: bool,
    size: (u16, u16),
    cwd: marked_path::MarkedPathBuf<marked_path::Absolute>,
    bus: Option<jinn_kernel::common::services::bus_service::BusService>,
    stream_ctx: Option<StreamCtx>,
}

/// Executes the `interactive_term` built-in tool.
pub fn execute(call: ToolCall, ctx: ToolContext) -> BoxedToolFuture {
    let prepared = match prepare(call, ctx) {
        Ok(prepared) => prepared,
        Err(result) => return futures::future::ready(*result).boxed(),
    };

    async move {
        let Prepared {
            tool_call_id,
            tool_name,
            action,
            chat_session_id,
            command,
            coordinator,
            wait,
            text,
            keys,
            enter,
            size,
            cwd,
            bus,
            stream_ctx,
        } = prepared;

        // One heartbeat covers the whole call, so a wait and the settle
        // after it read as one live tool call to the stall watchdog.
        let call = Call {
            tool_call_id: &tool_call_id,
            tool_name: &tool_name,
            coordinator: &coordinator,
            bus,
            stream_ctx,
        };
        match action {
            Action::Kill => call.kill(chat_session_id).await,
            Action::Spawn => {
                // `prepare` rejects a spawn without a command, so this is Some.
                let Some(command) = command else {
                    return failure_result(
                        &tool_call_id,
                        &tool_name,
                        "missing required `command` argument for `action: \"spawn\"`",
                    );
                };
                call.spawn(chat_session_id, command, cwd, size, wait).await
            }
            Action::Send | Action::Snapshot => {
                call.send(chat_session_id, text, keys, enter, wait).await
            }
        }
    }
    .boxed()
}

/// Validates the call and gathers every input the chosen action needs.
///
/// The order is part of the contract: `max_duration_secs` is refused first (no
/// session lookup, no action parsing, no coordinator check), an unknown action
/// next, the chat-session requirement next, then the spawn command, and the
/// coordinator handle last. Every failure is returned before any PTY write.
fn prepare(call: ToolCall, ctx: ToolContext) -> Result<Prepared, Box<ToolResult>> {
    let tool_call_id = call.id;
    let tool_name = call.name;

    // `max_duration_secs` cannot apply here: an interactive program outlives
    // its calls and nothing is killed at any limit. Refused before anything
    // else — before the action is parsed and before the coordinator is asked.
    if parse::has_max_duration_secs(&call.arguments) {
        return Err(Box::new(failure_result(
            &tool_call_id,
            &tool_name,
            parse::MAX_DURATION_NOT_APPLICABLE,
        )));
    }

    // The action decides everything downstream, and an unknown one must fail
    // before the coordinator is consulted.
    let Some(action) = Action::parse(&call.arguments) else {
        return Err(Box::new(failure_result(
            &tool_call_id,
            &tool_name,
            &Action::unknown_action_notice(),
        )));
    };

    // Every live terminal must be reachable by the user (overlay toggle key +
    // sidebar symbol), which requires a chat-session anchor. Spawning outside
    // a session context is rejected with an explanatory error. Validated
    // before the coordinator lookup so a rejected call never depends on
    // wiring availability.
    let Some(chat_session_id) = ctx.session_id.clone() else {
        return Err(Box::new(failure_result(
            &tool_call_id,
            &tool_name,
            "interactive_term requires a chat session context (none is active). \
             Run this tool from within a conversation session so the terminal \
             can be linked to it and shown in the TUI.",
        )));
    };

    // Spawn needs a command. The other actions take no required argument.
    let command = if action == Action::Spawn {
        match parse::string_field(&call.arguments, "command") {
            Some(command) => Some(command),
            None => {
                return Err(Box::new(failure_result(
                    &tool_call_id,
                    &tool_name,
                    "missing required `command` argument for `action: \"spawn\"`",
                )));
            }
        }
    } else {
        None
    };

    let Some(coordinator) = ctx.interactive_term.clone() else {
        return Err(Box::new(failure_result(
            &tool_call_id,
            &tool_name,
            "interactive-term coordinator is unavailable (this should only happen in tests)",
        )));
    };

    // `kill` ends a program, so letting it run first is never what the
    // caller meant; the other three take a wait.
    let wait = match action {
        Action::Kill => None,
        _ => parse::wait_secs(&call.arguments),
    };

    // Input for `send`; `snapshot` and the rest send nothing.
    let (text, keys, enter) = if action == Action::Send {
        (
            parse::string_field(&call.arguments, "text"),
            parse::keys_field(&call.arguments, "keys"),
            parse::bool_field(&call.arguments, "enter"),
        )
    } else {
        (None, Vec::new(), false)
    };

    // Stream context so the wait and the settle emit deltas attributed to
    // this tool call (watchdog keepalive). `kill` neither waits nor settles,
    // and does not beat.
    let stream_ctx = match action {
        Action::Spawn | Action::Send | Action::Snapshot => {
            ctx.session_id.clone().map(|session_id| StreamCtx {
                session_id,
                turn: ctx.turn,
                tool_call_id: tool_call_id.clone(),
            })
        }
        Action::Kill => None,
    };

    Ok(Prepared {
        tool_call_id,
        tool_name,
        action,
        chat_session_id,
        command,
        coordinator,
        wait,
        text,
        keys,
        enter,
        size: spawn_size(&ctx),
        cwd: ctx.cwd,
        bus: ctx.bus,
        stream_ctx,
    })
}

/// The PTY grid to spawn with: the overlay's inner rect once known (WYSIWYG),
/// the VT100 default before the first frame.
///
/// Never zero — vt100 panics on a 0-row grid (`last_layout_size` is (0, 0)
/// until the overlay's first frame).
fn spawn_size(ctx: &ToolContext) -> (u16, u16) {
    ctx.state
        .as_ref()
        .and_then(|state| {
            state
                .read()
                .term_tabs()
                .map(|cell| cell.read().spawn_size())
        })
        .unwrap_or(DEFAULT_PTY_SIZE)
}

/// How long a call lets the program run before taking its screen.
///
/// Whole seconds, as the schema's `wait_secs` names them; a wrapped type so a
/// seconds value cannot be handed to an API that takes a [`Duration`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WaitSecs(u64);

impl WaitSecs {
    /// The wait in whole seconds, as the schema names them.
    #[must_use]
    pub fn secs(self) -> u64 {
        self.0
    }

    /// The wait as a duration.
    #[must_use]
    fn duration(self) -> Duration {
        Duration::from_secs(self.0)
    }
}

/// How often a wait checks the terminal, so an exit or a takeover ends it
/// within this much rather than at the wait's full length.
const WAIT_POLL: Duration = Duration::from_millis(250);

/// Everything one tool call shares across its actions: the identities the
/// result carries, the coordinator, and the heartbeat's destinations.
struct Call<'a> {
    tool_call_id: &'a ToolCallId,
    tool_name: &'a str,
    coordinator: &'a std::sync::Arc<dyn TermHandle>,
    bus: Option<jinn_kernel::common::services::bus_service::BusService>,
    stream_ctx: Option<StreamCtx>,
}

impl Call<'_> {
    /// Runs `action: spawn`.
    ///
    /// The program is started first, under the ordinary settle: there is
    /// nothing to poll before it exists, and a command that fails to start
    /// is reported at once instead of after the wait. A wait then lets it
    /// run, and a second ask takes the screen it reached. One heartbeat
    /// covers the start, the wait, and the screen ask.
    async fn spawn(
        &self,
        chat_session_id: jinn_core_types::SessionId,
        command: String,
        cwd: marked_path::MarkedPathBuf<marked_path::Absolute>,
        size: (u16, u16),
        wait: Option<WaitSecs>,
    ) -> ToolResult {
        let heartbeat = Heartbeat::start(self.bus.clone(), self.stream_ctx.clone());
        let started = under_settle_bound(self.coordinator.spawn_term(
            chat_session_id.clone(),
            command.clone(),
            cwd,
            size,
        ))
        .await;
        let started = match started {
            AskOutcome::Replied(started) => started,
            AskOutcome::Unreachable => return self.failure(COORDINATOR_UNREACHABLE),
            AskOutcome::TimedOut => return self.failure(&format!(
                "interactive_term timed out with no reply from the coordinator while spawning `{command}`."
            )),
        };
        match started {
            Err(_) => return self.failure(COORDINATOR_UNREACHABLE),
            Ok(SpawnTermOutcome::Failed(msg)) => {
                return self.failure(&format!("failed to spawn `{command}`: {msg}"));
            }
            Ok(SpawnTermOutcome::Started { .. }) => {}
        }
        self.wait_then_screen(heartbeat, chat_session_id, None, Vec::new(), false, wait)
            .await
    }

    /// Runs `action: send`, or `action: snapshot` when it carries no input.
    async fn send(
        &self,
        chat_session_id: jinn_core_types::SessionId,
        text: Option<String>,
        keys: Vec<String>,
        enter: bool,
        wait: Option<WaitSecs>,
    ) -> ToolResult {
        let heartbeat = Heartbeat::start(self.bus.clone(), self.stream_ctx.clone());
        self.wait_then_screen(heartbeat, chat_session_id, text, keys, enter, wait)
            .await
    }

    /// Lets the program run for `wait`, then takes the settled screen.
    ///
    /// The wait ends early once the terminal is no longer the agent's to
    /// read — the program exited, or the user took control — and the screen
    /// ask that follows reports which: an exit summary, or the wait notice.
    ///
    /// `heartbeat` was started by the caller and lives until this returns,
    /// so it covers the wait as well as the ask. Only the screen ask is
    /// under the settle bound: a wait is the caller's chosen hold, not a
    /// settle, and no timer runs across it.
    async fn wait_then_screen(
        &self,
        heartbeat: Heartbeat,
        chat_session_id: jinn_core_types::SessionId,
        text: Option<String>,
        keys: Vec<String>,
        enter: bool,
        wait: Option<WaitSecs>,
    ) -> ToolResult {
        if let Some(wait) = wait {
            self.wait_for_term(&chat_session_id, wait).await;
        }
        let asked = under_settle_bound(self.coordinator.send_input(
            chat_session_id.clone(),
            text,
            keys,
            enter,
        ))
        .await;
        drop(heartbeat);
        match asked {
            AskOutcome::Unreachable | AskOutcome::Replied(Err(_)) => {
                self.failure(COORDINATOR_UNREACHABLE)
            }
            AskOutcome::TimedOut => {
                self.failure("interactive_term timed out with no reply from the coordinator.")
            }
            AskOutcome::Replied(Ok(SendTermOutcome::Sent(screen))) => self.screen(&screen, None),
            AskOutcome::Replied(Ok(SendTermOutcome::UserHasControl)) => {
                self.failure(USER_HAS_CONTROL_NOTICE)
            }
            AskOutcome::Replied(Ok(SendTermOutcome::UnknownSession)) => {
                self.failure(NO_LIVE_TERMINAL)
            }
            AskOutcome::Replied(Ok(SendTermOutcome::Exited(screen))) => {
                let mut result = self.screen(&screen, None);
                result.content = format!(
                    "The session has already {}.\n\n{}",
                    exit_summary(screen.exited.as_ref()),
                    result.content
                );
                result
            }
        }
    }

    /// Holds for `wait`, checking the terminal between short sleeps so an
    /// exit or a takeover ends the hold early.
    ///
    /// A liveness poll that cannot be answered is not fatal: the screen ask
    /// after the wait reports the terminal's real state, so the hold simply
    /// runs its full length.
    async fn wait_for_term(&self, chat: &jinn_core_types::SessionId, wait: WaitSecs) {
        let deadline = tokio::time::Instant::now() + wait.duration();
        while let Some(left) = deadline.checked_duration_since(tokio::time::Instant::now()) {
            tokio::time::sleep(left.min(WAIT_POLL)).await;
            let polled = self
                .coordinator
                .term_liveness(chat.clone())
                .await
                .is_ok_and(|liveness| liveness == TermLivenessOutcome::Running);
            if !polled {
                break;
            }
        }
    }

    /// Runs `action: kill`: terminates the process group and reports the
    /// final state. No wait applies and no heartbeat — killing neither waits
    /// nor settles, and it is bounded flatly.
    async fn kill(&self, chat_session_id: jinn_core_types::SessionId) -> ToolResult {
        let outcome = tokio::time::timeout(
            KILL_ASK_TIMEOUT,
            self.coordinator.kill_term(chat_session_id),
        )
        .await;

        let replied = match outcome {
            Ok(Ok(replied)) => replied,
            Ok(Err(_send_err)) => return self.failure(COORDINATOR_UNREACHABLE),
            Err(_) => {
                return self
                    .failure("interactive_term timed out with no reply from the coordinator.");
            }
        };

        match replied {
            KillTermOutcome::Killed {
                screen,
                transcript_tail,
                exited,
            } => {
                let body = {
                    let mut body = format!(
                        "Session terminated ({summary}).\n\n\
                         == FINAL SCREEN ==\n{screen}\n",
                        summary = exited.summary(),
                    );
                    if !transcript_tail.trim().is_empty() {
                        body.push_str("\n== TRANSCRIPT TAIL ==\n");
                        body.push_str(&transcript_tail);
                        body.push('\n');
                    }
                    body.push_str(
                        "\nSession closed. Spawn a new one with interactive_term if needed.",
                    );
                    body
                };
                ToolResult {
                    tool_call_id: self.tool_call_id.clone(),
                    name: self.tool_name.to_owned(),
                    content: body,
                    success: true,
                    full_content: None,
                    truncation: None,
                    pin_position: None,
                    attachments: Vec::new(),
                }
            }
            KillTermOutcome::UnknownSession => self.failure(NO_LIVE_TERMINAL),
        }
    }

    /// Formats a settled screen as this call's success result.
    fn screen(&self, screen: &TermScreen, killed_previous: Option<&KilledPrevious>) -> ToolResult {
        success_result(
            self.tool_call_id,
            self.tool_name,
            &screen.screen,
            screen.exited.as_ref(),
            killed_previous,
        )
    }

    /// Builds this call's failure result.
    fn failure(&self, msg: &str) -> ToolResult {
        failure_result(self.tool_call_id, self.tool_name, msg)
    }
}

/// How a coordinator ask under the heartbeat concluded.
enum AskOutcome<T> {
    /// The coordinator replied.
    Replied(Result<T, TermAskError>),
    /// The coordinator's mailbox is closed.
    Unreachable,
    /// The defensive outer bound elapsed without a reply.
    TimedOut,
}

/// The outer bound on one settling ask at the tool: the settle is bounded by
/// the configured `[term] settle_max_wait_ms` inside the actor, and the
/// transport below adds its own margin from the same setting, so this is the
/// last-resort bound for a coordinator that has stopped replying altogether.
///
/// It bounds the ask alone, never a `wait_secs` hold: a wait is unbounded by
/// design, and the heartbeat is what keeps a long one reading as live.
///
/// Tests shorten it through [`SettleAskTimeoutForTest`], so a wait that
/// outlives the bound is provable inside the per-test budget.
const SETTLING_ASK_TIMEOUT: Duration = Duration::from_secs(75);

/// The bound [`under_settle_bound`] applies to one ask.
///
/// The production value is [`SETTLING_ASK_TIMEOUT`]. Under `cfg(test)` a
/// test may shorten it, so "no timer spans the wait" is provable with a
/// wait longer than the bound, without a test that itself runs for 75
/// seconds.
#[must_use]
fn settle_ask_timeout() -> Duration {
    #[cfg(not(test))]
    {
        SETTLING_ASK_TIMEOUT
    }
    #[cfg(test)]
    {
        TEST_SETTLE_ASK_TIMEOUT.with(Cell::get)
    }
}

// Thread-local because `#[tokio::test]` gives each test its own runtime
// thread: a shortened bound cannot leak from one test into another.
#[cfg(test)]
thread_local! {
    /// The per-thread settle bound a test sets.
    static TEST_SETTLE_ASK_TIMEOUT: Cell<Duration> = const { Cell::new(SETTLING_ASK_TIMEOUT) };
}

/// Shortens the settle bound for the rest of the enclosing test, restoring
/// the production value when dropped.
#[cfg(test)]
pub(crate) struct SettleAskTimeoutForTest(());

#[cfg(test)]
impl SettleAskTimeoutForTest {
    /// Makes [`under_settle_bound`] bound an ask at `timeout` until the
    /// returned guard is dropped.
    pub(crate) fn set(timeout: Duration) -> Self {
        TEST_SETTLE_ASK_TIMEOUT.with(|cell| cell.set(timeout));
        Self(())
    }
}

#[cfg(test)]
impl Drop for SettleAskTimeoutForTest {
    fn drop(&mut self) {
        TEST_SETTLE_ASK_TIMEOUT.with(|cell| cell.set(SETTLING_ASK_TIMEOUT));
    }
}

/// Defensive outer bound on the kill ask. Killing is not a settle wait, so it
/// keeps its own flat bound.
const KILL_ASK_TIMEOUT: Duration = Duration::from_secs(10);

const COORDINATOR_UNREACHABLE: &str =
    "interactive-term coordinator is unreachable (mailbox failure).";
const NO_LIVE_TERMINAL: &str =
    "no live terminal for this session — spawn one with interactive_term.";

/// The exit line for an already-exited session, as the result's lead.
fn exit_summary(exited: Option<&TermExitInfo>) -> String {
    exited.map_or_else(|| "exited".to_owned(), TermExitInfo::summary)
}
/// Runs one coordinator ask under [`settle_ask_timeout`], mapping the
/// transport outcome to the tool's three-way result.
///
/// This bounds an ask, and only an ask: nothing here reaches a `wait_secs`
/// hold, which runs unbounded before the ask is made.
async fn under_settle_bound<T, F>(ask: F) -> AskOutcome<T>
where
    F: std::future::Future<Output = Result<T, TermAskError>>,
{
    match tokio::time::timeout(settle_ask_timeout(), ask).await {
        Ok(Ok(replied)) => AskOutcome::Replied(Ok(replied)),
        Ok(Err(_)) => AskOutcome::Unreachable,
        Err(_) => AskOutcome::TimedOut,
    }
}

/// A running heartbeat: a [`ToolExecutionOutput`] every second, for as long
/// as this value lives, so a long interactive call reads as live to
/// everything watching the session.
///
/// This is the tool-layer counterpart of the bash tool's output streaming:
/// the keepalive must originate where `tool_call_id` lives (the tool), not in
/// the coordinator actor. One heartbeat spans a whole call — a spawn's
/// start, a `wait_secs` hold, and the screen ask after it — so its lifetime
/// is a call's, never a single ask's. A call with no bus or no stream context
/// gets none and runs bare.
struct Heartbeat(Option<tokio::task::JoinHandle<()>>);

impl Heartbeat {
    /// Starts the heartbeat, when there is somewhere for it to publish.
    fn start(
        bus: Option<jinn_kernel::common::services::bus_service::BusService>,
        stream_ctx: Option<StreamCtx>,
    ) -> Self {
        Self(bus.zip(stream_ctx).map(|(bus, ctx)| {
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
        }))
    }
}

impl Drop for Heartbeat {
    fn drop(&mut self) {
        if let Some(pacer) = &self.0 {
            pacer.abort();
        }
    }
}

/// Builds a success [`ToolResult`] with the screen, exit info, and usage hints.
pub(crate) fn success_result(
    tool_call_id: &ToolCallId,
    tool_name: &str,
    screen: &str,
    exited: Option<&TermExitInfo>,
    killed_previous: Option<&KilledPrevious>,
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

/// The usage footer appended to every spawn/send/snapshot result.
pub(crate) fn usage_footer() -> String {
    "USAGE: send input with `action: \"send\"`; kill with `action: \"kill\"`. To let the program \
     run and check it later, snapshot with `wait_secs`. Take a snapshot anytime with `action: \
     \"snapshot\"` — do not pipe or redirect output, the rendered screen IS the result."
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

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, reason = "test code")]
    use super::StreamCtx;
    use std::time::Duration;

    /// A stream context for a heartbeat to publish under.
    fn stream_ctx() -> StreamCtx {
        StreamCtx {
            session_id: jinn_core_types::SessionId::new(),
            turn: crate::tool_types::test_turn(),
            tool_call_id: "call-1".into(),
        }
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn heartbeat_publishes_for_as_long_as_it_lives() {
        // Given a recording bus and a stream context.
        let (bus, audit) = jinn_kernel::common::services::bus_service::BusService::new_recording();

        // When a heartbeat lives for longer than two ticks.
        // wall-clock-under-test: the heartbeat interval is the subject —
        // the test asserts that heartbeats were published over a span of
        // real time.
        let heartbeat = super::Heartbeat::start(Some(bus), Some(stream_ctx()));
        tokio::time::sleep(Duration::from_millis(2500)).await;
        drop(heartbeat);

        // Then the session saw at least two heartbeat outputs.
        let beats = audit.of_type::<jinn_tools_msg::ToolExecutionOutput>();
        assert!(
            beats.len() >= 2,
            "expected >=2 heartbeats over 2.5s, got {}",
            beats.len()
        );
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn heartbeat_without_a_session_publishes_nothing() {
        // Given a recording bus and no stream context (no chat session).
        let (bus, audit) = jinn_kernel::common::services::bus_service::BusService::new_recording();

        // When a heartbeat lives for longer than two ticks.
        // wall-clock-under-test: as above — the span over which no
        // heartbeat should appear is the subject.
        let heartbeat = super::Heartbeat::start(Some(bus), None);
        tokio::time::sleep(Duration::from_millis(1500)).await;
        drop(heartbeat);

        // Then no heartbeat was published.
        assert!(
            audit
                .of_type::<jinn_tools_msg::ToolExecutionOutput>()
                .is_empty()
        );
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn heartbeat_stops_when_the_call_ends() {
        // Given a heartbeat that has beaten at least once.
        let (bus, audit) = jinn_kernel::common::services::bus_service::BusService::new_recording();
        let heartbeat = super::Heartbeat::start(Some(bus), Some(stream_ctx()));
        tokio::time::sleep(Duration::from_millis(1500)).await;

        // When the call ends and a further tick's worth of time passes.
        drop(heartbeat);
        let beats_at_end = audit.of_type::<jinn_tools_msg::ToolExecutionOutput>().len();
        tokio::time::sleep(Duration::from_millis(1500)).await;

        // Then no further heartbeat was published.
        let beats_after = audit.of_type::<jinn_tools_msg::ToolExecutionOutput>().len();
        assert_eq!(beats_after, beats_at_end, "the pacer outlived its call");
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
    #[case("`action: \"snapshot\"`")]
    #[case("text alone does not submit")]
    #[case("`action: \"kill\"`")]
    #[case("the user has control, stop and wait")]
    #[case("pass `wait_secs`")]
    fn guidelines_hold_every_rule(#[case] rule: &str) {
        // Given the tool's definition.
        // When reading the guidelines.
        // Then each behavioral rule appears exactly once.
        let n = guidelines().iter().filter(|g| g.contains(rule)).count();
        assert_eq!(n, 1, "{rule:?} appears {n} times in {:?}", guidelines());
    }
}
