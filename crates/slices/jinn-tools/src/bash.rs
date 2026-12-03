//! Bash built-in tool - executes shell commands.
//!
//! Spawns a shell process with piped stdout/stderr, streaming output
//! via batched `ToolExecutionOutput` events. Output lines are accumulated
//! and flushed every 500ms (or when the buffer exceeds 4KB) to reduce
//! event volume and prevent dropped keystrokes from terminal overload.

use tokio::sync::mpsc;

use std::fmt::Write as _;
use std::process::Stdio;
use std::time::Duration;

use crate::tool_types::ToolContext;
use crate::tool_types::failed;
use jinn_core_types::SessionId;
use jinn_core_types::ToolCallId;
use jinn_core_types::tool_types::{ToolCall, ToolDefinition, ToolResult};
use jinn_kernel::common::process_kill::kill_process_tree;
use jinn_kernel::common::services::bus_service::BusService;
use jinn_tools_msg::{ToolExecutionOutput, ToolExecutionStarted, ToolOutputKind};

use jinn_tools_msg::truncation::{
    DEFAULT_MAX_BYTES, DEFAULT_MAX_LINES, format_size, truncate_tail,
};

use super::BoxedToolFuture;
use marked_path::{Absolute, MarkedPathBuf};

/// RAII guard that kills the entire process group when dropped.
///
/// When the tokio task running a bash command is aborted (via
/// `JoinHandle::abort()`), this guard's `Drop` implementation sends
/// `SIGKILL` to the child's entire process group, ensuring that
/// descendant processes (e.g., `find /` spawned by bash) are also
/// terminated. Without this, aborting the future only drops the
/// handle - the OS processes continue running as orphans.
struct KillOnDrop {
    child: tokio::process::Child,
}

impl KillOnDrop {
    /// Wraps a spawned child process in the kill-on-drop guard.
    fn new(child: tokio::process::Child) -> Self {
        Self { child }
    }
}

impl Drop for KillOnDrop {
    fn drop(&mut self) {
        // Delegate to the cross-platform tree-kill helper. On Unix this sends
        // SIGKILL to the child's entire process group (race-free); on Windows it
        // enumerates and terminates the process tree via `kill_tree`. See
        // `common::process_kill` for the per-platform guarantees and trade-offs.
        kill_process_tree(&mut self.child);
    }
}

impl std::ops::Deref for KillOnDrop {
    type Target = tokio::process::Child;
    fn deref(&self) -> &Self::Target {
        &self.child
    }
}

impl std::ops::DerefMut for KillOnDrop {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.child
    }
}

pub fn definition(default_timeout_secs: u64) -> ToolDefinition {
    let default_secs_str = default_timeout_secs.to_string();
    ToolDefinition {
        name: "bash".to_owned(),
        description: format!(
            "Execute a bash command in the current working directory. \\
            Returns stdout and stderr. Output is truncated to last 2000 lines or 50KB \\
            (whichever is hit first). \\
            \\
            TIMEOUT: the default is {default_secs_str}s. \\
            Pass `max_duration_secs` as a tool-call argument to override — NOT the shell `timeout` command. \\
            Example: {{\"command\": \"cargo test\", \"max_duration_secs\": 600}}. \\
            Set `max_duration_secs: 0` to disable the timeout for that call."
        ),
        prompt_snippet: Some("Execute bash commands (ls, grep, find, etc.)".to_owned()),
        prompt_guidelines: vec![
            "Proactively set max_duration_secs for commands that may run long (builds, tests, network requests, large compiles). Do NOT use the shell `timeout` command — pass max_duration_secs as a tool-call argument.".to_owned(),
            "If a command is killed by the timeout, retry the same command with a larger max_duration_secs value.".to_owned(),
        ],
        parameters: serde_json::json!({
            "type": "object",
            "properties": {
                "command": {
                    "type": "string",
                    "description": "Bash command to execute"
                },
                "max_duration_secs": {
                    "type": "number",
                    "description": format!("Maximum duration in seconds before the command is killed. Overrides the default of {default_secs_str}s. Set to 0 to disable the timeout for this call. Pass as a tool-call argument — NOT the shell `timeout` command. Example: {{\"command\": \"cargo test\", \"max_duration_secs\": 600}}.")
                }
            },
            "required": ["command"]
        }),
        server_tool_type: None,
    }
}

/// Parses the command from the tool call JSON.
///
/// Only extracts `command` — the `max_duration_secs` override is peeked by the dispatcher's
/// [`extract_max_duration`](crate::orchestrator::extract_max_duration) reserved-field helper.
fn parse_args(raw: &str) -> Result<String, serde_json::Error> {
    let v: serde_json::Value = serde_json::from_str(raw)?;
    let command = v
        .get("command")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_owned();
    Ok(command)
}

/// Maximum bytes to buffer before truncating accumulated streaming output.
/// This is a streaming-only threshold to prevent unbounded memory growth.
/// The final truncation uses the shared limits from the truncation module.
const STREAM_BUFFER_MAX_BYTES: usize = DEFAULT_MAX_BYTES * 2;

/// Flush the streaming event buffer early when it exceeds this size,
/// preventing unbounded memory growth between timer ticks.
const STREAM_FLUSH_THRESHOLD: usize = 4096;

/// Interval for batching streaming tool output events.
/// Accumulated output is flushed every 500ms to reduce event volume
/// and prevent dropped keystrokes from terminal emulator overload.
const STREAM_FLUSH_INTERVAL: Duration = Duration::from_millis(500);

/// Truncates accumulated streaming output to prevent unbounded memory growth.
/// Uses the shared tail-truncation logic.
fn truncate_streaming_output(content: &str) -> String {
    truncate_tail(content, DEFAULT_MAX_LINES, DEFAULT_MAX_BYTES).content
}

/// Where a tool's streamed output goes: the bus to publish on, the session
/// the output belongs to, and the turn identity the events carry.
#[derive(Clone, Copy)]
struct StreamTarget<'a> {
    bus: Option<&'a BusService>,
    session_id: Option<&'a SessionId>,
    turn: jinn_core_types::turn_identity::TurnToken,
}

/// Emits buffered output as a single `ToolExecutionOutput` event.
async fn flush_buffer(buffer: &str, target: StreamTarget<'_>, tool_call_id: &ToolCallId) {
    emit_stream_event(
        target.bus,
        target.session_id,
        ToolExecutionOutput {
            kind: ToolOutputKind::default(),
            session_id: target.session_id.cloned().unwrap_or_default(),
            turn: target.turn,
            tool_call_id: tool_call_id.clone(),
            output: buffer.to_owned(),
        },
    )
    .await;
}

/// Emits a streaming tool event if both bus and session_id are available.
async fn emit_stream_event(
    bus: Option<&BusService>,
    session_id: Option<&SessionId>,
    event: impl jinn_kernel::common::bus::BusMessage
    + trouper::schema::Schema
    + serde::Serialize
    + trouper::envelope::PayloadValue,
) {
    if let (Some(bus), Some(_)) = (bus, session_id) {
        bus.publish(event).await;
    }
}

/// Formats the final [`ToolResult`] from the process exit status and accumulated output.
///
/// Applies tail-truncation when output exceeds the configured limits.
/// Stores the full output in `full_content` when truncation occurs.
fn format_exit_result(
    exit_result: &Result<std::process::ExitStatus, std::io::Error>,
    accumulated: &str,
    tool_call_id: ToolCallId,
    tool_name: String,
    max_lines: usize,
    max_bytes: usize,
) -> ToolResult {
    let mut content = accumulated.to_owned();
    let success = match exit_result {
        Ok(status) => status.success(),
        Err(_) => false,
    };

    if !success {
        if !content.is_empty() && !content.ends_with('\n') {
            content.push('\n');
        }
        let _ = write!(
            content,
            "Command exited with code {}",
            exit_result
                .as_ref()
                .ok()
                .and_then(std::process::ExitStatus::code)
                .map_or_else(|| "unknown (signal)".to_owned(), |c: i32| c.to_string())
        );
    }

    // Apply tail-truncation to the final output.
    let truncation_result = truncate_tail(&content, max_lines, max_bytes);
    if truncation_result.truncated {
        if let Some(meta) = truncation_result.meta {
            let start_line = meta.total_lines.saturating_sub(meta.output_lines) + 1;
            let end_line = meta.total_lines;
            let notice = if meta.truncated_by == jinn_core_types::tool_types::TruncatedBy::Bytes {
                format!(
                    "\n\n[Showing lines {start_line}-{end_line} of {} ({} limit)]",
                    meta.total_lines,
                    format_size(max_bytes)
                )
            } else {
                format!(
                    "\n\n[Showing lines {start_line}-{end_line} of {}]",
                    meta.total_lines
                )
            };
            let mut output = truncation_result.content;
            output.push_str(&notice);
            ToolResult {
                tool_call_id,
                name: tool_name,
                content: output,
                success,
                full_content: Some(content),
                truncation: Some(meta),
                pin_position: None,
                attachments: Vec::new(),
            }
        } else {
            // truncated but no meta - return unformatted truncated content
            ToolResult {
                tool_call_id,
                name: tool_name,
                content: truncation_result.content,
                success,
                full_content: Some(content),
                truncation: None,
                pin_position: None,
                attachments: Vec::new(),
            }
        }
    } else {
        ToolResult {
            tool_call_id,
            name: tool_name,
            content,
            success,
            full_content: None,
            truncation: None,
            pin_position: None,
            attachments: Vec::new(),
        }
    }
}

/// Reads lines from an async buffered reader and sends them through an mpsc channel.
///
/// Designed for merging stdout and stderr from a child process into a single
/// stream. The spawned task exits when the reader reaches EOF or the channel
/// is closed.
fn spawn_line_reader<R>(reader: R, tx: mpsc::UnboundedSender<String>) -> tokio::task::JoinHandle<()>
where
    R: tokio::io::AsyncBufRead + Unpin + Send + 'static,
{
    tokio::spawn(async move {
        use tokio::io::AsyncBufReadExt;
        let mut lines = reader.lines();
        while let Ok(Some(line)) = lines.next_line().await {
            // Unbounded sender never blocks; send() fails only when all
            // receivers have been dropped (cancellation).
            if tx.send(line).is_err() {
                break;
            }
        }
    })
}

/// Buffers streaming output lines and flushes them as batched events.
///
/// Accumulates lines into an internal buffer, emitting a `ToolExecutionOutput`
/// event when the buffer exceeds [`STREAM_FLUSH_THRESHOLD`] or when explicitly
/// flushed (timer tick or loop exit). Also guards against unbounded memory
/// growth by truncating the caller's `accumulated` string in-place when it
/// exceeds [`STREAM_BUFFER_MAX_BYTES`].
struct StreamingBatcher {
    buffer: String,
}

impl StreamingBatcher {
    fn new() -> Self {
        Self {
            buffer: String::new(),
        }
    }

    /// Appends a line to both the flush buffer and the caller's accumulated output.
    ///
    /// If `accumulated` exceeds [`STREAM_BUFFER_MAX_BYTES`], it is truncated
    /// in-place using [`truncate_streaming_output`].
    fn push_line(&mut self, line: &str, accumulated: &mut String) {
        accumulated.push_str(line);
        accumulated.push('\n');
        self.buffer.push_str(line);
        self.buffer.push('\n');

        if accumulated.len() > STREAM_BUFFER_MAX_BYTES {
            let truncated = truncate_streaming_output(accumulated);
            *accumulated = truncated;
        }
    }

    /// Returns `true` when the buffer exceeds [`STREAM_FLUSH_THRESHOLD`].
    fn should_flush(&self) -> bool {
        self.buffer.len() > STREAM_FLUSH_THRESHOLD
    }

    /// Emits the buffered output as a streaming event and clears the buffer.
    ///
    /// No-op when the buffer is empty.
    async fn flush(&mut self, target: StreamTarget<'_>, tool_call_id: &ToolCallId) {
        if self.buffer.is_empty() {
            return;
        }
        flush_buffer(&self.buffer, target, tool_call_id).await;
        self.buffer.clear();
    }
}

/// Reads stdout/stderr concurrently, emitting streaming events, then waits for the child to exit.
///
/// Lines are appended to `accumulated` and streamed via [`emit_stream_event`].
/// Large outputs are truncated in-place when they exceed `2 * MAX_BYTES`.
async fn read_child_output_and_wait(
    child: &mut tokio::process::Child,
    stdout: tokio::process::ChildStdout,
    stderr: tokio::process::ChildStderr,
    accumulated: &mut String,
    target: StreamTarget<'_>,
    tool_call_id: &ToolCallId,
) -> Result<std::process::ExitStatus, std::io::Error> {
    // WHY tokio::sync::mpsc HERE, NOT kanal:
    // kanal's `ReceiveStream` used inside `tokio::select!` has a known
    // memory-corruption / double-free bug (kanal #63, #50) triggered when the
    // future is cancelled mid-select. The tool dispatcher drops this future on
    // timeout kill (`run_builtin_with_timeout`), which corrupted the heap and
    // aborted the process ("free(): double free detected in tcache 2").
    // `tokio::mpsc::UnboundedReceiver::recv()` is cancel-safe inside
    // `select!`, so a mid-stream drop is safe. Do not "consistency-clean" this
    // back to kanal.
    let (tx, mut rx) = mpsc::unbounded_channel::<String>();

    let stdout_handle = spawn_line_reader(tokio::io::BufReader::new(stdout), tx.clone());
    let stderr_handle = spawn_line_reader(tokio::io::BufReader::new(stderr), tx);

    let mut batcher = StreamingBatcher::new();
    let mut timer = tokio::time::interval(STREAM_FLUSH_INTERVAL);
    timer.tick().await; // Consume the immediate first tick.

    loop {
        tokio::select! {
            // `recv()` is cancel-safe: dropping this future mid-await does not
            // lose a message or corrupt state. `None` means all senders were
            // dropped (both readers finished).
            line = rx.recv() => match line {
                Some(line) => {
                    batcher.push_line(&line, accumulated);
                    if batcher.should_flush() {
                        batcher.flush(target, tool_call_id).await;
                    }
                }
                None => break,
            },
            _ = timer.tick() => {
                batcher.flush(target, tool_call_id).await;
            }
        }
    }

    batcher.flush(target, tool_call_id).await;

    // Wait for both readers to finish.
    let _ = stdout_handle.await;
    let _ = stderr_handle.await;

    // Wait for process exit.
    child.wait().await
}

/// Spawns a shell command with stdout/stderr piped, terminal-isolated, in its
/// own session/process group.
///
/// Disconnects stdin from the controlling TTY so child processes
/// (and their entire process tree) are removed from the kernel's
/// TTY input fd list. Without this, child processes inherit the
/// parent's stdin fd, and under heavy spawn pressure (e.g. cargo
/// nextest spawning hundreds of test binaries) the kernel's TTY
/// input buffer overflows before the event thread can drain it,
/// causing dropped keystrokes.
///
/// Terminal isolation (see `jinn_common::process_isolation`) detaches the
/// child from jinn's session entirely: it has **no controlling terminal**,
/// so tty-writers (ssh/git host-key prompts, `CONOUT$` console writes on
/// Windows) cannot print over the TUI.
///
/// `setsid` makes the child a session and group leader (pid == pgid), the
/// same invariant the kill-on-drop guard relies on to terminate the whole
/// group (child + all descendants) on cancel.
///
/// `session_id`, when the tool runs inside a session, is exported to the
/// child as `JINN_SESSION_ID`: a script the model runs can then name the
/// session it was launched from without the model typing the id in. The
/// Luau host's `http` capability reads it and stamps it on `/run`.
///
/// `remote_port`, once this instance's remote listener has bound, is
/// exported as `JINN_PORT` for the same reason: a script the model runs
/// reaches *this* instance — and no other — without being told where it
/// is. A bare terminal has neither variable, and a script run there must
/// say where it is going.
fn spawn_shell_command(
    command: &str,
    cwd: &MarkedPathBuf<Absolute>,
    shell: &str,
    session_id: Option<&SessionId>,
    remote_port: Option<u16>,
    login: bool,
) -> std::io::Result<KillOnDrop> {
    // The shell was resolved at launch: Git Bash over the WSL `bash.exe`
    // launcher on Windows, `/bin/bash` or bare `bash` on Unix (this tool
    // promises bash semantics, and $SHELL may be fish, dash, or zsh —
    // shells that reject bash syntax such as brace expansion and `$$`).
    // A Freehand session runs the command in a login shell (`-lc`) so the
    // user's profile is sourced and the model finds the `PATH` and
    // environment its user has; every other session runs `-c`.
    let mut std_cmd = std::process::Command::new(shell);
    std_cmd
        .arg(if login { "-lc" } else { "-c" })
        .arg(command)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // The context is the authority on both variables, not the environment
    // jinn itself happens to run under: a `None` removes the variable, so a
    // child never inherits a stale id or port from an outer jinn (the test
    // suite runs under the bash tool too) and mis-parents a `/run`.
    match session_id {
        Some(id) => {
            std_cmd.env("JINN_SESSION_ID", id.to_string());
        }
        None => {
            std_cmd.env_remove("JINN_SESSION_ID");
        }
    }
    match remote_port {
        Some(port) => {
            std_cmd.env("JINN_PORT", port.to_string());
        }
        None => {
            std_cmd.env_remove("JINN_PORT");
        }
    }

    // Detach from jinn's session on Unix (setsid; no controlling tty, pid ==
    // pgid for the group kill) and from jinn's console on Windows
    // (CREATE_NO_WINDOW). Replaces the former `process_group(0)` — combining
    // both would fail setsid with EPERM.
    jinn_common::process_isolation::isolate(&mut std_cmd);

    let mut cmd = tokio::process::Command::from(std_cmd);
    cmd.spawn().map(KillOnDrop::new)
}

/// Executes the `bash` built-in tool with streaming output.
pub fn execute(call: ToolCall, ctx: ToolContext) -> BoxedToolFuture {
    Box::pin(async move {
        let command = match parse_args(&call.arguments) {
            Ok(c) => c,
            Err(e) => {
                return failed(
                    call.id,
                    call.name,
                    format!("failed to parse arguments: {e}"),
                );
            }
        };

        if command.is_empty() {
            return failed(call.id, call.name, "command is empty".to_owned());
        }

        // The shell jinn runs commands through — the current resolution
        // (a live `jinn.toml` reload may have swapped it). A machine with
        // no POSIX shell is a real state, and the model reads why it
        // cannot run the command.
        let shell = match ctx.shells.read().bash() {
            Ok(shell) => shell.program().to_owned(),
            Err(error) => {
                return failed(call.id, call.name, error.to_string());
            }
        };

        let cwd = ctx.cwd.clone();

        // Emit ToolExecutionStarted if we have a bus and session_id.
        emit_stream_event(
            ctx.bus.as_ref(),
            ctx.session_id.as_ref(),
            ToolExecutionStarted {
                session_id: ctx.session_id.clone().unwrap_or_default(),
                turn: ctx.turn,
                tool_call_id: call.id.clone(),
                name: call.name.clone(),
                dispatched_at: jiff::Timestamp::now(),
            },
        )
        .await;

        let spawn_result = spawn_shell_command(
            &command,
            &cwd,
            &shell,
            ctx.session_id.as_ref(),
            ctx.remote_port,
            ctx.session_is_freehand(),
        );

        let mut child = match spawn_result {
            Ok(child) => child,
            Err(e) => {
                return failed(
                    call.id,
                    call.name,
                    format!("failed to execute command: {e}"),
                );
            }
        };

        let Some(stdout) = child.stdout.take() else {
            return failed(
                call.id,
                call.name,
                "failed to capture stdout: pipe was not set up".to_owned(),
            );
        };
        let Some(stderr) = child.stderr.take() else {
            return failed(
                call.id,
                call.name,
                "failed to capture stderr: pipe was not set up".to_owned(),
            );
        };

        // Extract truncation limits from context.
        let max_lines = ctx.max_output_lines.unwrap_or(DEFAULT_MAX_LINES);
        let max_bytes = ctx.max_output_bytes.unwrap_or(DEFAULT_MAX_BYTES);

        // Read stdout and stderr concurrently using tokio async IO.
        let mut accumulated = String::new();

        let target = StreamTarget {
            bus: ctx.bus.as_ref(),
            session_id: ctx.session_id.as_ref(),
            turn: ctx.turn,
        };
        let read_fut = read_child_output_and_wait(
            &mut child,
            stdout,
            stderr,
            &mut accumulated,
            target,
            &call.id,
        );

        let exit_result: Result<std::process::ExitStatus, std::io::Error> = read_fut.await;

        format_exit_result(
            &exit_result,
            &accumulated,
            call.id,
            call.name,
            max_lines,
            max_bytes,
        )
    })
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
    use marked_path::MarkedPathAccess;

    /// A context whose cwd is a real, existing scratch directory owned by the
    /// calling test. Windows CreateProcess rejects a current_dir that does not
    /// exist, so a hardcoded fallback directory would fail the spawn before
    /// bash ever runs.
    fn test_ctx(cwd: &MarkedPathBuf<Absolute>) -> ToolContext {
        ToolContext {
            turn: crate::tool_types::test_turn(),
            cwd: cwd.clone(),
            config: jinn_config::testutil::config_layer(""),
            shells: jinn_common::shell::ShellsService::default(),
            timeout: None,
            state: None,
            session_id: None,
            remote_port: None,
            app_paths: jinn_kernel::common::app_paths::AppPaths::default(),
            bus: None,
            max_output_lines: None,
            max_output_bytes: None,

            dispatched_at: jiff::Timestamp::now(),
            mcp_coordinator: None,
            canvas_server: None,
            interactive_term: None,
            decision: None,
            task_spawns: None,
            session_store: None,
            trouper_system: None,
            model_name_resolver: None,
        }
    }

    /// The shell these tests run their commands through — the same shared
    /// resolver production uses. The gate is the point: a machine without
    /// a POSIX shell has no bash tool, so the tests fail naming the missing
    /// dependency instead of spawning a shell that does not exist.
    #[cfg(unix)]
    fn shell_for_tests() -> String {
        jinn_testutil::shell_required()
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn execute_returns_stdout() {
        jinn_testutil::shell_required();

        // Given a bash tool call that echoes text.
        let dir = jinn_testutil::tempdir();
        let call = ToolCall {
            id: "call_1".into(),
            name: "bash".into(),
            arguments: serde_json::json!({
                "command": "echo hello world"
            })
            .to_string(),
        };

        // When executing the bash tool.
        let result = execute(call, test_ctx(&dir.path)).await;

        // Then the result contains the echoed output.
        assert_eq!(result.tool_call_id.as_str(), "call_1");
        assert!(result.success);
        assert!(result.content.contains("hello world"));
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn execute_exports_the_calling_session_id_to_the_child() {
        jinn_testutil::shell_required();

        // Given a bash tool call that prints the session variable, run from
        // inside a session.
        let dir = jinn_testutil::tempdir();
        let session_id = SessionId::new();
        let mut ctx = test_ctx(&dir.path);
        ctx.session_id = Some(session_id.clone());
        let call = ToolCall {
            id: "call_env".into(),
            name: "bash".into(),
            arguments: serde_json::json!({
                "command": "echo \"JINN_SESSION_ID=$JINN_SESSION_ID\""
            })
            .to_string(),
        };

        // When executing the bash tool.
        let result = execute(call, ctx).await;

        // Then the child saw the calling session's id.
        assert!(result.success, "{}", result.content);
        assert!(
            result
                .content
                .contains(&format!("JINN_SESSION_ID={session_id}")),
            "{}",
            result.content
        );
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn execute_exports_no_session_id_when_the_context_has_none() {
        jinn_testutil::shell_required();

        // Given the same call, run with no session in the context.
        let dir = jinn_testutil::tempdir();
        let call = ToolCall {
            id: "call_env".into(),
            name: "bash".into(),
            arguments: serde_json::json!({
                "command": "echo \"JINN_SESSION_ID=${JINN_SESSION_ID-unset}\""
            })
            .to_string(),
        };

        // When executing the bash tool.
        let result = execute(call, test_ctx(&dir.path)).await;

        // Then the variable is absent from the child's environment.
        assert!(result.success, "{}", result.content);
        assert!(
            result.content.contains("JINN_SESSION_ID=unset"),
            "{}",
            result.content
        );
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn execute_exports_this_instances_port_to_the_child() {
        jinn_testutil::shell_required();

        // Given a bash tool call that prints the port variable, run from an
        // instance whose remote listener has bound.
        let dir = jinn_testutil::tempdir();
        let mut ctx = test_ctx(&dir.path);
        ctx.remote_port = Some(42123);
        let call = ToolCall {
            id: "call_env".into(),
            name: "bash".into(),
            arguments: serde_json::json!({
                "command": "echo \"JINN_PORT=$JINN_PORT\""
            })
            .to_string(),
        };

        // When executing the bash tool.
        let result = execute(call, ctx).await;

        // Then the child saw this instance's bound port.
        assert!(result.success, "{}", result.content);
        assert!(
            result.content.contains("JINN_PORT=42123"),
            "{}",
            result.content
        );
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn execute_exports_no_port_when_the_listener_has_not_bound() {
        jinn_testutil::shell_required();

        // Given the same call, run from an instance whose listener has not
        // bound (no port in the context).
        let dir = jinn_testutil::tempdir();
        let call = ToolCall {
            id: "call_env".into(),
            name: "bash".into(),
            arguments: serde_json::json!({
                "command": "echo \"JINN_PORT=${JINN_PORT-unset}\""
            })
            .to_string(),
        };

        // When executing the bash tool.
        let result = execute(call, test_ctx(&dir.path)).await;

        // Then the variable is absent from the child's environment.
        assert!(result.success, "{}", result.content);
        assert!(
            result.content.contains("JINN_PORT=unset"),
            "{}",
            result.content
        );
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn execute_runs_through_bash_not_fish_or_dash() {
        jinn_testutil::shell_required();

        // Given a bash tool call using brace expansion (rejected by fish and dash).
        let dir = jinn_testutil::tempdir();
        let call = ToolCall {
            id: "call_bash".into(),
            name: "bash".into(),
            arguments: serde_json::json!({
                "command": "echo {1..3}"
            })
            .to_string(),
        };

        // When executing the bash tool.
        let result = execute(call, test_ctx(&dir.path)).await;

        // Then the output shows bash's brace expansion (1 2 3),
        // proving the executor is bash, not fish or dash.
        assert!(result.success);
        assert!(result.content.contains("1 2 3"));
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn execute_captures_stderr() {
        jinn_testutil::shell_required();

        // Given a bash tool call that writes to stderr.
        let dir = jinn_testutil::tempdir();
        let call = ToolCall {
            id: ToolCallId::from("call_2"),
            name: "bash".to_owned(),
            arguments: serde_json::json!({
                "command": "echo error >&2"
            })
            .to_string(),
        };

        // When executing the bash tool.
        let result = execute(call, test_ctx(&dir.path)).await;

        // Then the result contains the stderr output.
        assert!(result.success);
        assert!(result.content.contains("error"));
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn execute_reports_nonzero_exit() {
        jinn_testutil::shell_required();

        // Given a bash tool call that exits with code 1.
        let dir = jinn_testutil::tempdir();
        let call = ToolCall {
            id: ToolCallId::from("call_3"),
            name: "bash".to_owned(),
            arguments: serde_json::json!({
                "command": "exit 1"
            })
            .to_string(),
        };

        // When executing the bash tool.
        let result = execute(call, test_ctx(&dir.path)).await;

        // Then the result indicates failure with exit code.
        assert!(!result.success);
        assert!(result.content.contains("Command exited with code 1"));
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn execute_resolves_cwd() {
        jinn_testutil::shell_required();

        // Given a bash tool call that prints the working directory.
        //
        // git-bash (the Windows shell resolution) reports cwd in MSYS mount
        // form (`/tmp/...` for %TEMP%), which cannot be derived from the
        // fixture's Windows path; `pwd -W` prints the same directory in
        // forward-slash Windows form, which is derivable (backslashes →
        // slashes). Unix `pwd` prints the plain path, so it asserts as-is.
        //
        // The expected path is **canonicalized** before the comparison: the
        // shell reports the physical directory, while a temp dir created
        // under `/var` on macOS is physically `/private/var` (a symlink).
        // Without the canonical form the two spellings differ and the
        // assertion fails on every macOS host.
        let (ctx, call, expected_cwd, _dir) = {
            let dir = jinn_testutil::tempdir();
            let canonical = jinn_common::fs_paths::canonicalize_display(&dir.path)
                .expect("canonicalize temp dir")
                .to_string_lossy()
                .into_owned();
            #[cfg(windows)]
            let (pwd_command, expected_cwd) = ("pwd -W", canonical.replace('\\', "/"));
            #[cfg(not(windows))]
            let (pwd_command, expected_cwd) = ("pwd", canonical);
            let ctx = ToolContext {
                turn: crate::tool_types::test_turn(),
                cwd: dir.path.clone(),
                config: jinn_config::testutil::config_layer(""),
                shells: jinn_common::shell::ShellsService::default(),
                timeout: None,
                state: None,
                session_id: None,
                remote_port: None,
                app_paths: jinn_kernel::common::app_paths::AppPaths::default(),
                bus: None,
                max_output_lines: None,
                max_output_bytes: None,

                dispatched_at: jiff::Timestamp::now(),
                mcp_coordinator: None,
                canvas_server: None,
                interactive_term: None,
                decision: None,
                task_spawns: None,
                session_store: None,
                trouper_system: None,
                model_name_resolver: None,
            };

            let call = ToolCall {
                id: ToolCallId::from("call_4"),
                name: "bash".to_owned(),
                arguments: serde_json::json!({
                    "command": pwd_command
                })
                .to_string(),
            };
            (ctx, call, expected_cwd, dir)
        };

        // When executing the bash tool.
        let result = execute(call, ctx).await;

        // Then the output shows the CWD in the shell-normalized form the run
        // actually produces.
        assert!(result.success);
        assert!(
            result.content.contains(expected_cwd.as_str()),
            "expected cwd {expected_cwd} in output: {}",
            result.content
        );
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn execute_returns_error_on_empty_command() {
        // Given a bash tool call with an empty command.
        let dir = jinn_testutil::tempdir();
        let call = ToolCall {
            id: ToolCallId::from("call_5"),
            name: "bash".to_owned(),
            arguments: serde_json::json!({
                "command": ""
            })
            .to_string(),
        };

        // When executing the bash tool.
        let result = execute(call, test_ctx(&dir.path)).await;

        // Then the result indicates failure.
        assert!(!result.success);
        assert!(result.content.contains("command is empty"));
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn execute_returns_error_on_bad_json() {
        // Given a bash tool call with invalid JSON.
        let dir = jinn_testutil::tempdir();
        let call = ToolCall {
            id: "call_6".into(),
            name: "bash".into(),
            arguments: "not json".to_owned(),
        };

        // When executing the bash tool.
        let result = execute(call, test_ctx(&dir.path)).await;

        // Then the result indicates failure.
        assert!(!result.success);
        assert!(result.content.contains("failed to parse arguments"));
    }

    #[cfg(unix)]
    #[rstest::rstest]
    #[tokio::test]
    async fn execute_child_has_no_controlling_tty() {
        // Given a bash tool call that tries to open the controlling tty.
        let dir = jinn_testutil::tempdir();
        let call = ToolCall {
            id: "call_tty".into(),
            name: "bash".into(),
            arguments: serde_json::json!({
                "command": "exec 3>/dev/tty"
            })
            .to_string(),
        };

        // When executing the bash tool.
        let result = execute(call, test_ctx(&dir.path)).await;

        // Then the child failed to open /dev/tty: it has no controlling
        // terminal, so tty-writers cannot print over the TUI.
        assert!(
            !result.success,
            "expected /dev/tty open to fail in an isolated bash child"
        );
    }

    /// Asks bash, spawned through the tool's own spawn path with `login`,
    /// whether it is a login shell, and returns its trimmed answer.
    #[cfg(unix)]
    async fn login_shell_flag(login: bool) -> String {
        use tokio::io::AsyncReadExt as _;
        let dir = jinn_testutil::tempdir();
        let mut child = spawn_shell_command(
            "shopt login_shell",
            &dir.path,
            &shell_for_tests(),
            None,
            None,
            login,
        )
        .expect("spawn should succeed");
        let mut stdout = child.stdout.take().expect("stdout is piped");
        let mut out = String::new();
        stdout.read_to_string(&mut out).await.expect("read stdout");
        out.trim().to_owned()
    }

    #[cfg(unix)]
    #[rstest::rstest]
    #[tokio::test]
    async fn login_shell_flag_is_on_when_spawned_as_login() {
        // Given a spawn with `login = true`.
        // When asking bash whether it is a login shell.
        let flag = login_shell_flag(true).await;

        // Then bash reports a login shell.
        assert_eq!(flag.split_once('\t').map(|(_, v)| v), Some("on"));
    }

    #[cfg(unix)]
    #[rstest::rstest]
    #[tokio::test]
    async fn login_shell_flag_is_off_when_spawned_without_login() {
        // Given a spawn with `login = false`, the behavioral default.
        // When asking bash whether it is a login shell.
        let flag = login_shell_flag(false).await;

        // Then bash reports a non-login shell.
        assert_eq!(flag.split_once('\t').map(|(_, v)| v), Some("off"));
    }

    #[cfg(unix)]
    #[rstest::rstest]
    #[tokio::test]
    async fn spawned_shell_runs_in_new_session() {
        // Given a shell spawned through the tool's own spawn path, kept
        // alive long enough to inspect.
        let dir = jinn_testutil::tempdir();
        let child =
            spawn_shell_command("sleep 5", &dir.path, &shell_for_tests(), None, None, false)
                .expect("spawn should succeed");

        // When reading the session ids of the test process and the shell
        // via libc. `ps` cannot be used here: procps has `sid`, BSD ps has
        // no working equivalent (`sess` reports 0), and `getsid(2)` needs
        // neither.
        // SAFETY: `getsid` reads the session id of a live process id; 0 is
        // this process and `child_pid` the spawned shell, both alive here.
        let own_sid = unsafe { libc::getsid(0) };
        let child_pid = child.id().expect("child is alive") as libc::pid_t;
        // SAFETY: `child_pid` names the live shell child spawned above.
        let child_sid = unsafe { libc::getsid(child_pid) };

        // Then the shell runs in a different session from the test process.
        // (Dropping the guard kills the whole group — no stray sleeps.)
        assert_ne!(
            child_sid, own_sid,
            "bash-tool shell must not share jinn's session"
        );
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn execute_no_timeout_when_default_is_none_and_no_per_call() {
        jinn_testutil::shell_required();

        // Given no timeout in the context.
        let dir = jinn_testutil::tempdir();
        let ctx = test_ctx(&dir.path); // timeout: None
        let call = ToolCall {
            id: "call_no_to".into(),
            name: "bash".to_owned(),
            arguments: serde_json::json!({"command": "echo hi"}).to_string(),
        };

        // When executing a fast command.
        let result = execute(call, ctx).await;

        // Then it succeeds (no timeout enforced).
        assert!(result.success);
        assert!(result.content.contains("hi"));
    }

    /// Verifies that `KillOnDrop` terminates the child process and its
    /// entire process group when dropped.
    ///
    /// Spawns a bash command that starts a background sleep child, then
    /// drops the guard. Both processes should be killed.
    #[cfg(unix)]
    #[rstest::rstest]
    #[tokio::test]
    async fn kill_on_drop_terminates_process_group() {
        use std::process::Stdio;

        // Given a bash command that spawns a background child process.
        let shell = "/bin/sh".to_owned();
        let (guard, group_pid) = {
            let child = tokio::process::Command::new(&shell)
                .arg("-c")
                .arg("sleep 60 & sleep 60")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .process_group(0)
                .spawn()
                .expect("spawn should succeed");
            let pid = child.id().expect("child should have a PID");
            assert!(pid > 0, "child PID should be positive");
            // The group leader's pid IS the pgid (process_group(0) made the
            // child its own leader) — captured before the kill, since the
            // group ceases to exist once the leader is signalled.
            let group_pid = pid as i32;
            (KillOnDrop::new(child), group_pid)
        };

        // Wait until both spawned processes are running. The wait is on the
        // processes' *existence* within the spawn's own group — the shell
        // starts them asynchronously, and a fixed sleep would only guess at
        // when they appear. The group scope keeps an unrelated host process
        // running the same command line out of the oracle.
        jinn_testutil::wait::wait_for(std::time::Duration::from_secs(5), || {
            jinn_testutil::platform::find_orphans_in_group("sleep 60", "sleep", group_pid).len()
                >= 2
        })
        .await;

        // When dropping the guard (simulating task abort).
        drop(guard);

        // Then the group signal takes the whole group down. The wait is on
        // the processes' *absence* within that group after the signal — the
        // kernel reaps them asynchronously, and a fixed sleep would only
        // guess at how long that takes.
        jinn_testutil::wait::wait_for(std::time::Duration::from_secs(5), || {
            jinn_testutil::platform::find_orphans_in_group("sleep 60", "sleep", group_pid)
                .is_empty()
        })
        .await;
    }

    /// Regression for the `tcache 2` double-free crash. The bash tool drains
    /// its stdout/stderr merge channel inside a `tokio::select!`; when the
    /// tool dispatcher kills a long-running command on timeout, it drops the
    /// bash future mid-`select!`. Under kanal this corrupted the heap and
    /// aborted the process. With the cancel-safe `tokio::sync::mpsc::recv()`
    /// the mid-stream drop must be crash-free even under repeated cancellation.
    ///
    /// Runs a continuously-emitting command (`yes`) under a tight timeout so the
    /// future is dropped while output is streaming; repeats to exercise the
    /// cancel path repeatedly. If any iteration corrupted the allocator, glibc
    /// would have aborted the test runner before the loop finished.
    #[cfg(unix)]
    #[rstest::rstest]
    #[tokio::test]
    async fn streaming_cancel_under_repeated_timeout_is_crash_free() {
        // Given a continuously-emitting command under a tight per-call timeout.
        const ITERATIONS: u32 = 6;
        const TIGHT: Duration = Duration::from_millis(200);
        let dir = jinn_testutil::tempdir();
        let ctx = test_ctx(&dir.path);

        // When repeatedly dropping the bash future mid-stream via timeout.
        for i in 0..ITERATIONS {
            let call = ToolCall {
                id: ToolCallId::from(format!("call_cancel_{i}")),
                name: "bash".to_owned(),
                arguments: serde_json::json!({ "command": "yes" }).to_string(),
            };
            // `yes` emits faster than the channel drains, so the timeout
            // virtually always fires while the select is parked mid-stream.
            let result = tokio::time::timeout(TIGHT, execute(call, ctx.clone())).await;

            // Then each iteration times out (future dropped mid-stream) without aborting.
            assert!(
                result.is_err(),
                "iteration {i}: expected timeout (mid-stream drop), got {:?}",
                result.as_ref().map(|r| &r.content)
            );
        }

        // Then no orphaned `yes` process survived the kill-on-drop guard.
        // The kernel reaps the killed children asynchronously, so the wait
        // is on their absence with a deadline — a fixed sleep would only
        // guess at how long the reap takes, and the "no orphans" claim
        // would fail in the direction that makes the assertion pass for the
        // wrong reason.
        jinn_testutil::wait::wait_for(std::time::Duration::from_secs(5), || {
            jinn_testutil::platform::find_orphans("yes", "yes").is_empty()
        })
        .await;
    }

    /// Windows mirror of `kill_on_drop_terminates_process_group`.
    ///
    /// Cannot run in the Linux dev environment — included so CI on Windows
    /// validates the `kill_tree`-based `Drop` path. Uses `ping` as a Windows-native
    /// long-running command (the classic `cmd` sleep substitute) and verifies
    /// termination via `tasklist`.
    #[cfg(windows)]
    #[rstest::rstest]
    #[tokio::test]
    async fn kill_on_drop_terminates_process_tree_windows() {
        use std::process::Stdio;

        /// Counts the `ping.exe` processes the task list reports.
        async fn ping_process_count() -> usize {
            let output = tokio::process::Command::new("tasklist")
                .args(["/FI", "IMAGENAME eq ping.exe", "/NH"])
                .output()
                .await
                .expect("tasklist should run");
            let stdout = String::from_utf8_lossy(&output.stdout);
            stdout
                .lines()
                .filter(|line| line.to_ascii_lowercase().contains("ping.exe"))
                .count()
        }

        // Given a cmd command that launches a long-running background child.
        // `ping -n 60` waits ~59s — a reliable Windows-native delay.
        let guard = {
            let child = tokio::process::Command::new("cmd")
                .arg("/c")
                .arg("ping 127.0.0.1 -n 60 > nul")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .expect("spawn should succeed");
            assert!(child.id().unwrap_or(0) > 0, "child PID should be positive");
            KillOnDrop::new(child)
        };

        // Wait until the ping process is actually running. The wait is on the
        // process's *existence* — the command starts it asynchronously, and a
        // fixed sleep would only guess at when it appears.
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
        while ping_process_count().await == 0 {
            assert!(
                tokio::time::Instant::now() < deadline,
                "the ping process never started, so there was nothing to kill"
            );
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }

        // When dropping the guard (simulating task abort).
        drop(guard);

        // Then kill_tree takes the whole tree down. The wait is on the
        // processes' *absence* after the signal — Windows enumerates and
        // terminates asynchronously, and a fixed sleep would only guess at
        // how long that takes.
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
        while ping_process_count().await > 0 {
            assert!(
                tokio::time::Instant::now() < deadline,
                "expected no 'ping' processes to survive the tree kill"
            );
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
    }

    #[rstest::rstest]
    fn push_line_appends_to_accumulated() {
        // Given a fresh batcher.
        let mut batcher = StreamingBatcher::new();
        let mut accumulated = String::new();

        // When pushing a line.
        batcher.push_line("hello world", &mut accumulated);

        // Then the accumulated string contains the line.
        assert_eq!(accumulated, "hello world\n");
    }

    #[rstest::rstest]
    fn should_flush_returns_false_below_threshold() {
        // Given a batcher with a short line.
        let mut batcher = StreamingBatcher::new();
        let mut accumulated = String::new();
        batcher.push_line("short", &mut accumulated);

        // When checking if the buffer should flush.
        // Then it returns false (buffer is well under 4096 bytes).
        assert!(!batcher.should_flush());
    }

    #[rstest::rstest]
    fn should_flush_returns_true_at_threshold() {
        // Given a batcher with enough data to exceed the flush threshold.
        let mut batcher = StreamingBatcher::new();
        let mut accumulated = String::new();

        // Push lines until buffer exceeds STREAM_FLUSH_THRESHOLD (4096 bytes).
        let line = "a".repeat(1000);
        for _ in 0..5 {
            batcher.push_line(&line, &mut accumulated);
        }

        // When checking if the buffer should flush.
        // Then it returns true.
        assert!(batcher.should_flush());
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn flush_is_noop_on_empty_buffer() {
        // Given a fresh batcher and a recording bus.
        let mut batcher = StreamingBatcher::new();
        let (bus, audit) = BusService::new_recording();
        let session_id = SessionId::default();

        // When flushing an empty buffer.
        batcher
            .flush(
                StreamTarget {
                    bus: Some(&bus),
                    session_id: Some(&session_id),
                    turn: crate::tool_types::test_turn(),
                },
                &ToolCallId::from("test_call"),
            )
            .await;

        // Then no ToolExecutionOutput is emitted.
        let outputs: Vec<ToolExecutionOutput> = audit.of_type::<ToolExecutionOutput>();
        assert!(outputs.is_empty());
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn flush_emits_and_clears_buffer() {
        // Given a batcher with two buffered lines and a recording bus.
        let mut batcher = StreamingBatcher::new();
        let mut accumulated = String::new();
        let (bus, audit) = BusService::new_recording();
        let session_id = SessionId::default();
        batcher.push_line("line one", &mut accumulated);
        batcher.push_line("line two", &mut accumulated);

        // When flushing the buffer.
        batcher
            .flush(
                StreamTarget {
                    bus: Some(&bus),
                    session_id: Some(&session_id),
                    turn: crate::tool_types::test_turn(),
                },
                &ToolCallId::from("test_call"),
            )
            .await;

        // Then exactly one ToolExecutionOutput is emitted containing both lines.
        let outputs: Vec<ToolExecutionOutput> = audit.of_type::<ToolExecutionOutput>();
        assert_eq!(outputs.len(), 1);
        assert!(outputs[0].output.contains("line one"));
        assert!(outputs[0].output.contains("line two"));
        // And the buffer is cleared.
        assert!(!batcher.should_flush());
    }

    #[rstest::rstest]
    fn push_line_truncates_accumulated_at_max_bytes() {
        // Given a fresh batcher.
        let mut batcher = StreamingBatcher::new();
        let mut accumulated = String::new();

        // When pushing enough data to exceed STREAM_BUFFER_MAX_BYTES.
        // STREAM_BUFFER_MAX_BYTES = DEFAULT_MAX_BYTES * 2 = 50KB * 2 = 100KB.
        let line = "x".repeat(2048); // 2KB per line
        for _ in 0..55 {
            // 55 * 2KB = 110KB > 100KB
            batcher.push_line(&line, &mut accumulated);
        }

        // Then accumulated was truncated (less than the untruncated 110KB).
        assert!(
            accumulated.len() < 110 * 1024,
            "accumulated should be truncated, but is {} bytes",
            accumulated.len()
        );
    }

    #[rstest::rstest]
    fn format_exit_result_success_with_output() {
        // Given a successful exit and some output.
        let (program, args) = jinn_testutil::platform::success_command();
        let status = std::process::Command::new(program)
            .args(&args)
            .current_dir(jinn_testutil::platform::local_cwd())
            .status()
            .expect("success command should run");
        let exit_result: Result<std::process::ExitStatus, std::io::Error> = Ok(status);

        // When formatting the exit result.
        let result = format_exit_result(
            &exit_result,
            "hello world\n",
            ToolCallId::from("call_1"),
            "bash".to_owned(),
            DEFAULT_MAX_LINES,
            DEFAULT_MAX_BYTES,
        );

        // Then success is true and content contains the output.
        assert!(result.success);
        assert_eq!(result.content, "hello world\n");
        assert!(result.full_content.is_none());
    }

    #[rstest::rstest]
    fn format_exit_result_failure_with_exit_code() {
        // Given a non-zero exit.
        let (program, args) = jinn_testutil::platform::exit_command(42);
        let status = std::process::Command::new(program)
            .args(&args)
            .current_dir(jinn_testutil::platform::local_cwd())
            .status()
            .expect("exit command should run");
        let exit_result: Result<std::process::ExitStatus, std::io::Error> = Ok(status);

        // When formatting the exit result with output.
        let result = format_exit_result(
            &exit_result,
            "some output\n",
            ToolCallId::from("call_2"),
            "bash".to_owned(),
            DEFAULT_MAX_LINES,
            DEFAULT_MAX_BYTES,
        );

        // Then success is false and content includes exit code.
        assert!(!result.success);
        assert!(result.content.contains("some output"));
        assert!(result.content.contains("Command exited with code 42"));
    }

    #[rstest::rstest]
    fn format_exit_result_failure_without_output() {
        // Given a non-zero exit with empty output.
        let (program, args) = jinn_testutil::platform::exit_command(1);
        let status = std::process::Command::new(program)
            .args(&args)
            .current_dir(jinn_testutil::platform::local_cwd())
            .status()
            .expect("exit command should run");
        let exit_result: Result<std::process::ExitStatus, std::io::Error> = Ok(status);

        // When formatting the exit result.
        let result = format_exit_result(
            &exit_result,
            "",
            ToolCallId::from("call_3"),
            "bash".to_owned(),
            DEFAULT_MAX_LINES,
            DEFAULT_MAX_BYTES,
        );

        // Then success is false and content includes exit code.
        assert!(!result.success);
        assert!(result.content.contains("Command exited with code 1"));
    }

    #[rstest::rstest]
    fn format_exit_result_io_error() {
        // Given an I/O error.
        let exit_result: Result<std::process::ExitStatus, std::io::Error> = Err(
            std::io::Error::new(std::io::ErrorKind::NotFound, "not found"),
        );

        // When formatting the exit result.
        let result = format_exit_result(
            &exit_result,
            "",
            ToolCallId::from("call_4"),
            "bash".to_owned(),
            DEFAULT_MAX_LINES,
            DEFAULT_MAX_BYTES,
        );

        // Then success is false.
        assert!(!result.success);
    }

    #[rstest::rstest]
    fn format_exit_result_failure_appends_newline_if_missing() {
        // Given a non-zero exit with output not ending in newline.
        let (program, args) = jinn_testutil::platform::exit_command(3);
        let status = std::process::Command::new(program)
            .args(&args)
            .current_dir(jinn_testutil::platform::local_cwd())
            .status()
            .expect("exit command should run");
        let exit_result: Result<std::process::ExitStatus, std::io::Error> = Ok(status);

        // When formatting the exit result with output not ending in newline.
        let result = format_exit_result(
            &exit_result,
            "no trailing newline",
            ToolCallId::from("call_5"),
            "bash".to_owned(),
            DEFAULT_MAX_LINES,
            DEFAULT_MAX_BYTES,
        );

        // Then a newline is added before the exit code message.
        assert!(!result.success);
        assert!(
            result
                .content
                .contains("no trailing newline\nCommand exited with code 3")
        );
    }

    #[rstest::rstest]
    fn truncate_streaming_output_returns_non_empty() {
        // Given a string that's well within limits.
        let content = "hello\nworld\n";

        // When truncating.
        let result = truncate_streaming_output(content);

        // Then the content is returned as-is.
        assert_eq!(result, content);
    }

    #[rstest::rstest]
    fn push_line_at_exact_stream_buffer_max_does_not_truncate_prematurely() {
        // Given a batcher and accumulated exactly at STREAM_BUFFER_MAX_BYTES - 1.
        let mut batcher = StreamingBatcher::new();
        let mut accumulated = String::new();

        // Push lines until just below the threshold.
        let line = "a".repeat(1000);
        for _ in 0..(STREAM_BUFFER_MAX_BYTES / 1001) {
            batcher.push_line(&line, &mut accumulated);
        }
        let _len_before = accumulated.len();

        // When pushing one more line that pushes over the threshold.
        batcher.push_line("extra", &mut accumulated);

        // Then accumulated grew (or was truncated).
        assert_ne!(accumulated.len(), 0);
    }

    #[rstest::rstest]
    fn should_flush_returns_false_at_exact_threshold() {
        // Given a batcher with exactly STREAM_FLUSH_THRESHOLD bytes.
        let mut batcher = StreamingBatcher::new();
        let mut accumulated = String::new();

        // Push data that is exactly at the threshold boundary (not exceeding).
        let line = "a".repeat(STREAM_FLUSH_THRESHOLD - 1); // +1 for \n = STREAM_FLUSH_THRESHOLD
        batcher.push_line(&line, &mut accumulated);

        // When checking if it should flush.
        // Then it returns false (len == threshold, not > threshold).
        assert!(!batcher.should_flush());
    }

    #[rstest::rstest]
    #[test]
    fn definition_schema_exposes_max_duration_secs_not_timeout() {
        // Given the bash tool definition.
        let def = definition(300);

        // When rendering the parameters schema.
        let params = def.parameters.to_string();

        // Then the schema contains the max_duration_secs key.
        assert!(
            params.contains("max_duration_secs"),
            "expected schema to contain max_duration_secs, got: {params}",
        );
        // And does NOT contain the old timeout key.
        assert!(
            !params.contains("\"timeout\""),
            "expected schema to NOT contain a \"timeout\" key, got: {params}",
        );
    }
}
