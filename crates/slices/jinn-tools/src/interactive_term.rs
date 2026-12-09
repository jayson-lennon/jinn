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
//! window capped at `max_wait`). The program itself outlives every call; the
//! session persists in the coordinator between calls.
//!
//! Every action targets the **calling chat session's** terminal — there is no
//! model-facing terminal id and no cross-session addressing. An agent input
//! while the user holds control is refused and the call **fails** with only the
//! wait notice and no screen.
//!
//! Unlike every other tool child, this one runs **with** a controlling
//! terminal (a PTY) — the deliberate inverse of the bash tool's isolation.

use std::time::Duration;

use futures::FutureExt;

use crate::tool_types::ToolContext;
use jinn_core_types::ToolCallId;
use jinn_core_types::tool_types::{ToolCall, ToolDefinition, ToolResult};
use jinn_preferences_config::schemas::term::InteractiveTermPrefs;
use jinn_term_msg::TermExitInfo;
use jinn_term_msg::command::{
    KillTermOutcome, KilledPrevious, SendTermOutcome, SpawnTermOutcome, TermScreen,
};
use jinn_term_msg::{DEFAULT_PTY_SIZE, TermHandle};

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

/// Defensive margin over the settle cap for the spawn and send asks.
const ASK_MARGIN: Duration = Duration::from_secs(5);

/// Defensive outer bound on the kill ask. Killing is not a settle wait, so it
/// keeps its own flat bound rather than the settle cap's margin.
const KILL_ASK_TIMEOUT: Duration = Duration::from_secs(10);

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
        description: "Drive a program (vim, psql, ssh, htop, a REPL) running in this session's \
            pseudo-terminal. `action` selects the operation. `spawn` starts `command` (replacing \
            this session's previous terminal, which is killed and reported) and returns the \
            settled screen. `send` types `text`, presses `keys`, or both, and returns the settled \
            screen. `snapshot` writes nothing and returns the current screen. `kill` terminates the \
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
            "Prefer `bash` for one-shot commands; use this only when the program runs for a long time, needs a full-screen TUI, cursor addressing, or incremental input.".to_owned(),
            "Do NOT add shell redirections, pipes, or grep to the `command` (e.g. \"htop | grep foo\" or \"psql > out.txt\") — the tool returns the rendered SCREEN, so piped/redirected output is silently lost. Run the command bare; filter nothing.".to_owned(),
            "After typing text with `send`, include \"enter\": true or the keys entry \"enter\" — text alone does not submit.".to_owned(),
            "Snapshot the terminal at any time with `action: \"snapshot\"`: it writes nothing and returns the current screen, useful for polling progress.".to_owned(),
            "The user may take over the terminal from the TUI. If a call reports the user has control, stop and wait — the screen will be delivered to you when they hand it back.".to_owned(),
            "Kill the session with `action: \"kill\"` when finished so no processes are left running; a repeat kill is safe and returns the recorded final state.".to_owned(),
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
                "settle_time_ms": {
                    "type": "number",
                    "description": "The screen is returned when its output settles (stops changing), or when this many milliseconds have elapsed, whichever comes first. This is NOT a way to sleep and wait. It exists so frequently-redrawing programs (like htop or a game) still return a readable screen, and so a slow-starting program can be given longer to draw. Raise it for slow starts; omit it or pass 0 for the default of 3000 (configured by [term] settle_max_wait_ms)."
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
    max_wait: Duration,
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
            max_wait,
            text,
            keys,
            enter,
            size,
            cwd,
            bus,
            stream_ctx,
        } = prepared;
        match action {
            Action::Kill => {
                kill_action(&tool_call_id, &tool_name, &coordinator, chat_session_id).await
            }
            Action::Spawn => {
                // `prepare` rejects a spawn without a command, so this is Some.
                let Some(command) = command else {
                    return failure_result(
                        &tool_call_id,
                        &tool_name,
                        "missing required `command` argument for `action: \"spawn\"`",
                    );
                };
                spawn_action(
                    &tool_call_id,
                    &tool_name,
                    &coordinator,
                    SpawnArgs {
                        chat_session_id,
                        command,
                        cwd,
                        size,
                        max_wait,
                        bus,
                        stream_ctx,
                    },
                )
                .await
            }
            Action::Send | Action::Snapshot => {
                send_action(
                    &tool_call_id,
                    &tool_name,
                    &coordinator,
                    SendArgs {
                        chat_session_id,
                        text,
                        keys,
                        enter,
                        max_wait,
                        bus,
                        stream_ctx,
                    },
                )
                .await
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

    // Settle cap: the call's `settle_time_ms`, else the configured default.
    let max_wait = parse::settle_time_ms(&call.arguments).map_or_else(
        || Duration::from_millis(default_settle_ms(&ctx)),
        Duration::from_millis,
    );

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

    // Stream context so the settle wait emits deltas attributed to this tool
    // call (watchdog keepalive). `kill` does not settle and does not beat.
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
        max_wait,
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

/// The spawn ask's inputs, grouped so the action body stays readable.
struct SpawnArgs {
    chat_session_id: jinn_core_types::SessionId,
    command: String,
    cwd: marked_path::MarkedPathBuf<marked_path::Absolute>,
    size: (u16, u16),
    max_wait: Duration,
    bus: Option<jinn_kernel::common::services::bus_service::BusService>,
    stream_ctx: Option<StreamCtx>,
}

/// Runs `action: spawn`: asks the coordinator to start the command, then
/// formats the settled screen.
async fn spawn_action(
    tool_call_id: &ToolCallId,
    tool_name: &str,
    coordinator: &std::sync::Arc<dyn TermHandle>,
    args: SpawnArgs,
) -> ToolResult {
    let ask_timeout = args.max_wait + ASK_MARGIN;
    let ask_fut = coordinator.spawn_term(
        args.chat_session_id,
        args.command.clone(),
        args.cwd,
        args.size,
        args.max_wait,
    );
    let replied = with_keepalive(args.bus, args.stream_ctx, ask_timeout, ask_fut).await;

    // `None` = the defensive outer bound elapsed without a reply.
    let Some(replied) = replied else {
        return failure_result(
            tool_call_id,
            tool_name,
            &format!(
                "interactive_term timed out after {ask_timeout:?} with no reply from the coordinator."
            ),
        );
    };

    let replied = match replied {
        Ok(replied) => replied,
        Err(_send_err) => {
            return failure_result(
                tool_call_id,
                tool_name,
                "interactive-term coordinator is unreachable (mailbox failure).",
            );
        }
    };

    match replied {
        SpawnTermOutcome::Started {
            screen,
            killed_previous,
        } => success_result(
            tool_call_id,
            tool_name,
            &screen.screen,
            screen.exited.as_ref(),
            killed_previous.as_ref(),
        ),
        SpawnTermOutcome::Failed(msg) => failure_result(
            tool_call_id,
            tool_name,
            &format!("failed to spawn `{}`: {msg}", args.command),
        ),
    }
}

/// The send/snapshot ask's inputs.
struct SendArgs {
    chat_session_id: jinn_core_types::SessionId,
    text: Option<String>,
    keys: Vec<String>,
    enter: bool,
    max_wait: Duration,
    bus: Option<jinn_kernel::common::services::bus_service::BusService>,
    stream_ctx: Option<StreamCtx>,
}

/// Runs `action: send` or `action: snapshot`. A snapshot is a send with no
/// input, so it writes nothing to the PTY and only settles the screen.
async fn send_action(
    tool_call_id: &ToolCallId,
    tool_name: &str,
    coordinator: &std::sync::Arc<dyn TermHandle>,
    args: SendArgs,
) -> ToolResult {
    let ask_timeout = args.max_wait + ASK_MARGIN;
    let ask_fut = coordinator.send_input(
        args.chat_session_id,
        args.text,
        args.keys,
        args.enter,
        args.max_wait,
    );
    let replied = with_keepalive(args.bus, args.stream_ctx, ask_timeout, ask_fut).await;

    // `None` = the defensive outer bound elapsed without a reply.
    let Some(replied) = replied else {
        return failure_result(
            tool_call_id,
            tool_name,
            &format!(
                "interactive_term timed out after {ask_timeout:?} with no reply from the coordinator."
            ),
        );
    };

    let replied = match replied {
        Ok(replied) => replied,
        Err(_send_err) => {
            return failure_result(
                tool_call_id,
                tool_name,
                "interactive-term coordinator is unreachable (mailbox failure).",
            );
        }
    };

    match replied {
        SendTermOutcome::Sent(screen) => success_result(
            tool_call_id,
            tool_name,
            &screen.screen,
            screen.exited.as_ref(),
            None,
        ),
        SendTermOutcome::UserHasControl => {
            failure_result(tool_call_id, tool_name, USER_HAS_CONTROL_NOTICE)
        }
        SendTermOutcome::UnknownSession => failure_result(
            tool_call_id,
            tool_name,
            "no live terminal for this session — spawn one with interactive_term.",
        ),
        SendTermOutcome::Exited(screen) => format_exited(tool_call_id, tool_name, &screen),
    }
}

/// Runs `action: kill`: terminates the process group and reports the final
/// state. No heartbeat — killing does not settle, and it is bounded flatly.
async fn kill_action(
    tool_call_id: &ToolCallId,
    tool_name: &str,
    coordinator: &std::sync::Arc<dyn TermHandle>,
    chat_session_id: jinn_core_types::SessionId,
) -> ToolResult {
    let outcome =
        tokio::time::timeout(KILL_ASK_TIMEOUT, coordinator.kill_term(chat_session_id)).await;

    let replied = match outcome {
        Ok(Ok(replied)) => replied,
        Ok(Err(_send_err)) => {
            return failure_result(
                tool_call_id,
                tool_name,
                "interactive-term coordinator is unreachable (mailbox failure).",
            );
        }
        Err(_) => {
            return failure_result(
                tool_call_id,
                tool_name,
                "interactive_term timed out with no reply from the coordinator.",
            );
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
                body.push_str("\nSession closed. Spawn a new one with interactive_term if needed.");
                body
            };
            ToolResult {
                tool_call_id: tool_call_id.clone(),
                name: tool_name.to_owned(),
                content: body,
                success: true,
                full_content: None,
                truncation: None,
                pin_position: None,
                attachments: Vec::new(),
            }
        }
        KillTermOutcome::UnknownSession => failure_result(
            tool_call_id,
            tool_name,
            "no live terminal for this session — spawn one with interactive_term.",
        ),
    }
}

/// Formats the already-exited send outcome: exit summary ahead of the screen.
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
    "USAGE: send input with `action: \"send\"`; kill with `action: \"kill\"`. Take a snapshot \
     anytime with `action: \"snapshot\"` — do not pipe or redirect output, the rendered screen \
     IS the result."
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
    #[case("`action: \"snapshot\"`")]
    #[case("text alone does not submit")]
    #[case("`action: \"kill\"`")]
    #[case("the user has control, stop and wait")]
    fn guidelines_hold_every_rule(#[case] rule: &str) {
        // Given the tool's definition.
        // When reading the guidelines.
        // Then each behavioral rule appears exactly once.
        let n = guidelines().iter().filter(|g| g.contains(rule)).count();
        assert_eq!(n, 1, "{rule:?} appears {n} times in {:?}", guidelines());
    }
}
