//! Tool-level tests for the consolidated `interactive_term` tool.
//!
//! Exercises the tool's `execute()` paths that don't need a running
//! coordinator:
//!   - every action is rejected without a chat session context (the terminal
//!     could never be shown or toggled),
//!   - `spawn` needs a `command`, and a missing one is rejected,
//!   - an unknown `action` fails before the coordinator is asked anything,
//!   - `max_duration_secs` is refused for every action before any PTY write,
//!   - `wait_secs` holds the call, ends early on exit or takeover, and never
//!     applies to `kill`,
//!   - no timer spans a `wait_secs` hold: a wait longer than the settle
//!     bound still succeeds, and the heartbeat covers it,
//!   - the tool's schema and guidance describe the wait and nothing else.
//!
//! Paths that need the real coordinator are covered by the actor tests in
//! `jinn-term::interactive_term_actor` (spawn, respawn-kill, realtime
//! mirror) — this module only checks the tool's own wiring.

#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    reason = "test assertions"
)]

use super::interactive_term::{Action, execute};
use crate::tool_types::ToolContext;
use jinn_core_types::SessionId;
use jinn_core_types::tool_types::ToolCall;
use jinn_kernel::common::app_paths::AppPaths;
use marked_path::{Absolute, MarkedPathBuf};

/// A call for `action` with `args` merged in (the action always wins the
/// `action` key).
fn action_call(action: &str, args: &serde_json::Value) -> ToolCall {
    let mut object = args.as_object().cloned().unwrap_or_default();
    object.insert("action".to_owned(), serde_json::json!(action));
    ToolCall {
        id: "call-1".into(),
        name: "interactive_term".into(),
        arguments: serde_json::Value::Object(object).to_string(),
    }
}

/// A `spawn` call for `command`.
fn spawn_call(command: &str) -> ToolCall {
    action_call("spawn", &serde_json::json!({ "command": command }))
}

/// A no-argument call for `action`.
fn bare_call(action: &str) -> ToolCall {
    action_call(action, &serde_json::json!({}))
}

/// Builds a tool context rooted at `app_paths_root` with `cwd` as the
/// working directory. Both paths must outlive the returned context — each
/// test owns the [`jinn_testutil::JinnTempDir`] they are derived from.
fn ctx_with(
    session_id: Option<SessionId>,
    app_paths_root: &MarkedPathBuf<Absolute>,
    cwd: &MarkedPathBuf<Absolute>,
) -> ToolContext {
    ToolContext {
        turn: crate::tool_types::test_turn(),
        cwd: cwd.clone(),
        config: jinn_config::testutil::config_layer(""),
        shells: jinn_common::shell::ShellsService::default(),
        timeout: None,
        state: None,
        session_id,
        remote_port: None,
        app_paths: AppPaths::new_in(&app_paths_root.as_marked_path()),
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

// ---------------------------------------------------------------------------
// Session context and argument validation.
// ---------------------------------------------------------------------------

#[rstest::rstest]
#[case("spawn")]
#[case("send")]
#[case("snapshot")]
#[case("kill")]
#[tokio::test]
async fn action_without_a_chat_session_is_rejected(#[case] action: &str) {
    // Given a tool context with no chat session (no conversation is active).
    let dir = jinn_testutil::tempdir();
    let ctx = ctx_with(None, &dir.path, &dir.path);

    // When executing the action.
    let result = execute(
        action_call(action, &serde_json::json!({ "command": "htop" })),
        ctx,
    )
    .await;

    // Then the result is a failure explaining the session requirement.
    assert!(!result.success, "{action} without a session must fail");
    assert!(
        result.content.contains("requires a chat session"),
        "rejection should explain the chat-session requirement, got: {}",
        result.content
    );
}

#[rstest::rstest]
#[case("spawn")]
#[case("send")]
#[case("snapshot")]
#[case("kill")]
#[tokio::test]
async fn action_without_a_coordinator_reports_unavailable(#[case] action: &str) {
    // Given a context with a chat session but no coordinator (test harnesses).
    let dir = jinn_testutil::tempdir();
    let ctx = ctx_with(Some(SessionId::new()), &dir.path, &dir.path);

    // When executing the action.
    let result = execute(
        action_call(action, &serde_json::json!({ "command": "htop" })),
        ctx,
    )
    .await;

    // Then the result is a failure naming the coordinator.
    assert!(!result.success, "{action} without a coordinator must fail");
    assert!(
        result.content.contains("coordinator"),
        "got: {}",
        result.content
    );
}

#[rstest::rstest]
#[tokio::test]
async fn spawn_without_a_command_is_rejected() {
    // Given a context with a chat session but a spawn call missing `command`.
    let dir = jinn_testutil::tempdir();
    let ctx = ctx_with(Some(SessionId::new()), &dir.path, &dir.path);

    // When executing the spawn action.
    let result = execute(bare_call("spawn"), ctx).await;

    // Then the result is a failure naming the missing argument.
    assert!(!result.success);
    assert!(
        result.content.contains("command"),
        "rejection should name the missing argument, got: {}",
        result.content
    );
}

#[rstest::rstest]
#[case("bogus")]
#[case("")]
#[tokio::test]
async fn unknown_action_fails_before_the_coordinator(#[case] action: &str) {
    // Given a context with a session and a recording handle.
    let fake = FakeTermHandle::default();
    let dir = jinn_testutil::tempdir();
    let mut ctx = ctx_with(Some(SessionId::new()), &dir.path, &dir.path);
    ctx.interactive_term = Some(std::sync::Arc::new(fake.clone()));

    // When executing a call with an unrecognized action.
    let result = execute(bare_call(action), ctx).await;

    // Then it fails naming the four valid values.
    assert!(!result.success);
    for valid in Action::VALUES {
        assert!(
            result.content.contains(valid),
            "notice must name `{valid}`, got: {}",
            result.content
        );
    }
    // And the coordinator was never asked anything.
    assert!(fake.spawns.lock().unwrap().is_empty());
    assert!(fake.sends.lock().unwrap().is_empty());
    assert!(fake.kills.lock().unwrap().is_empty());
}

#[rstest::rstest]
#[tokio::test]
async fn missing_action_fails_before_the_coordinator() {
    // Given a context with a session and a recording handle.
    let fake = FakeTermHandle::default();
    let dir = jinn_testutil::tempdir();
    let mut ctx = ctx_with(Some(SessionId::new()), &dir.path, &dir.path);
    ctx.interactive_term = Some(std::sync::Arc::new(fake.clone()));
    let call = ToolCall {
        id: "call-noaction".into(),
        name: "interactive_term".into(),
        arguments: serde_json::json!({ "command": "htop" }).to_string(),
    };

    // When executing a call with no action.
    let result = execute(call, ctx).await;

    // Then it fails naming the four valid values without touching the PTY.
    assert!(!result.success);
    for valid in Action::VALUES {
        assert!(result.content.contains(valid), "got: {}", result.content);
    }
    assert!(fake.spawns.lock().unwrap().is_empty());
}

// ---------------------------------------------------------------------------
// Result formatting.
// ---------------------------------------------------------------------------

#[rstest::rstest]
fn started_result_surfaces_the_kill_notice() {
    // Given a started outcome describing a replaced terminal.
    let killed = jinn_term_msg::command::KilledPrevious {
        exited: jinn_term_msg::TermExitInfo {
            code: 0,
            signal: None,
        },
    };

    // When formatting the success result with the kill notice.
    let result = super::interactive_term::success_result(
        &jinn_core_types::ToolCallId::from("call-1"),
        "interactive_term",
        "screen text",
        None,
        Some(&killed),
    );

    // Then the result is success and carries the notice.
    assert!(result.success);
    assert!(
        result.content.contains("killed"),
        "notice must say the old terminal was killed, got: {}",
        result.content
    );
}

#[rstest::rstest]
fn started_result_without_a_kill_has_no_notice() {
    // Given a started outcome for a fresh session (no previous terminal).

    // When formatting the success result without a kill notice.
    let result = super::interactive_term::success_result(
        &jinn_core_types::ToolCallId::from("call-1"),
        "interactive_term",
        "screen text",
        None,
        None,
    );

    // Then the result carries no kill notice.
    assert!(result.success);
    assert!(
        !result.content.contains("killed"),
        "no notice expected on a fresh spawn, got: {}",
        result.content
    );
}

#[rstest::rstest]
fn started_result_has_no_model_facing_session_id() {
    // Given a started outcome.

    // When formatting the success result.
    let result = super::interactive_term::success_result(
        &jinn_core_types::ToolCallId::from("call-1"),
        "interactive_term",
        "screen text",
        None,
        None,
    );

    // Then the body carries no session_id line — there is no model-facing
    // terminal id to pass back.
    assert!(
        !result.content.contains("session_id"),
        "results must not advertise a session id, got: {}",
        result.content
    );
}

#[rstest::rstest]
fn usage_footer_mentions_the_snapshot_and_no_piping() {
    // Given the shared usage footer.

    // When formatting it.
    let footer = super::interactive_term::usage_footer();

    // Then it advertises the snapshot affordance and steers away from
    // piping output.
    assert!(footer.contains("snapshot"));
    assert!(footer.contains("pipe or redirect"));
}

// ---------------------------------------------------------------------------
// Schema.
// ---------------------------------------------------------------------------

fn schema_properties(def: &jinn_core_types::tool_types::ToolDefinition) -> serde_json::Value {
    def.parameters
        .get("properties")
        .expect("properties object")
        .clone()
}

#[rstest::rstest]
fn schema_requires_action_and_enumerates_the_four_values() {
    // Given the interactive_term definition.
    let def = crate::interactive_term::definition();

    // When reading its requirement and the action enum.
    let required = def
        .parameters
        .get("required")
        .and_then(|r| r.as_array())
        .cloned()
        .expect("required list");
    let action = schema_properties(&def)
        .get("action")
        .cloned()
        .expect("action");

    // Then `action` is the sole required field and enumerates exactly four values.
    assert_eq!(required, vec![serde_json::json!("action")]);
    let values: Vec<&str> = action
        .get("enum")
        .and_then(|e| e.as_array())
        .expect("enum")
        .iter()
        .filter_map(|v| v.as_str())
        .collect();
    assert_eq!(values, Action::VALUES);
}

#[rstest::rstest]
fn schema_offers_wait_secs_as_a_number() {
    // Given the interactive_term definition.
    let def = crate::interactive_term::definition();

    // When reading the `wait_secs` property.
    let props = schema_properties(&def);
    let prop = props.get("wait_secs").expect("wait_secs offered");

    // Then it is a number.
    assert_eq!(prop.get("type").and_then(|t| t.as_str()), Some("number"));
}

#[rstest::rstest]
fn schema_offers_neither_max_duration_secs_nor_settle_time_ms() {
    // Given the interactive_term definition.
    let def = crate::interactive_term::definition();

    // When reading its schema properties.
    let props = schema_properties(&def);

    // Then neither time parameter the tool used to carry is offered.
    assert!(props.get("max_duration_secs").is_none());
    assert!(props.get("settle_time_ms").is_none());
}

#[rstest::rstest]
fn schema_offers_no_session_id() {
    // Given the interactive_term definition.

    // When reading the schema.
    let props = schema_properties(&crate::interactive_term::definition());

    // Then there is no model-facing terminal/session id to get wrong.
    assert!(props.get("session_id").is_none());
    assert!(props.get("chat_session_id").is_none());
}

// ---------------------------------------------------------------------------
// The coordinator is reached through the handle.
// ---------------------------------------------------------------------------

/// One recorded `send` ask: the text, the named keys, and the enter flag.
type SendInput = (Option<String>, Vec<String>, bool);

/// A stub [`jinn_term_msg::TermHandle`] recording the asks it receives.
///
/// Two knobs let tests shape a call's timing: `liveness_script` is the
/// answers the liveness ask returns in order (the last one repeats), and
/// `screen_delay` is how long a spawn or send ask takes before replying.
#[derive(Debug, Clone, Default)]
struct FakeTermHandle {
    spawns: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
    /// The `(text, keys, enter)` each send received, in ask order.
    sends: std::sync::Arc<std::sync::Mutex<Vec<SendInput>>>,
    kills: std::sync::Arc<std::sync::Mutex<Vec<SessionId>>>,
    liveness_asks: std::sync::Arc<std::sync::Mutex<Vec<SessionId>>>,
    liveness_script: std::sync::Arc<std::sync::Mutex<Vec<jinn_term_msg::TermLivenessOutcome>>>,
    screen_delay: std::time::Duration,
    /// The exit every screen-carrying reply reports, when a test wants one.
    exited: Option<jinn_term_msg::TermExitInfo>,
    /// Whether every spawn is refused, as a missing binary would be.
    fail_spawn: bool,
}

impl FakeTermHandle {
    /// A handle that keeps every terminal running.
    fn running() -> Self {
        Self::default()
    }

    /// A handle that answers each liveness ask from `script` in order.
    fn liveness_script(
        script: impl IntoIterator<Item = jinn_term_msg::TermLivenessOutcome>,
    ) -> Self {
        Self {
            liveness_script: std::sync::Arc::new(std::sync::Mutex::new(
                script.into_iter().collect(),
            )),
            ..Self::default()
        }
    }

    async fn settle_screen(&self) {
        tokio::time::sleep(self.screen_delay).await;
    }

    fn screen(&self) -> jinn_term_msg::TermScreen {
        jinn_term_msg::TermScreen {
            screen: "fake screen".to_owned(),
            exited: self.exited.clone(),
        }
    }

    /// The next scripted liveness answer, or `Running` with no script.
    fn next_liveness(&self) -> jinn_term_msg::TermLivenessOutcome {
        let mut script = self.liveness_script.lock().unwrap();
        if script.len() > 1 {
            script.remove(0)
        } else {
            script.first().copied().unwrap_or_default()
        }
    }
}

#[async_trait::async_trait]
impl jinn_term_msg::TermHandle for FakeTermHandle {
    async fn spawn_term(
        &self,
        _chat_session_id: SessionId,
        command: String,
        _cwd: MarkedPathBuf<Absolute>,
        _size: (u16, u16),
    ) -> Result<jinn_term_msg::SpawnTermOutcome, jinn_term_msg::TermAskError> {
        self.spawns.lock().unwrap().push(command.clone());
        self.settle_screen().await;
        if self.fail_spawn {
            return Ok(jinn_term_msg::SpawnTermOutcome::Failed(format!(
                "No such file or directory (os error 2): `{command}`"
            )));
        }
        Ok(jinn_term_msg::SpawnTermOutcome::Started {
            screen: self.screen(),
            killed_previous: None,
        })
    }

    async fn send_input(
        &self,
        _chat_session_id: SessionId,
        text: Option<String>,
        keys: Vec<String>,
        enter: bool,
    ) -> Result<jinn_term_msg::SendTermOutcome, jinn_term_msg::TermAskError> {
        self.sends.lock().unwrap().push((text, keys, enter));
        self.settle_screen().await;
        Ok(jinn_term_msg::SendTermOutcome::Sent(self.screen()))
    }

    async fn kill_term(
        &self,
        chat_session_id: SessionId,
    ) -> Result<jinn_term_msg::KillTermOutcome, jinn_term_msg::TermAskError> {
        self.kills.lock().unwrap().push(chat_session_id);
        Ok(jinn_term_msg::KillTermOutcome::Killed {
            screen: String::new(),
            transcript_tail: String::new(),
            exited: jinn_term_msg::TermExitInfo {
                code: 0,
                signal: None,
            },
        })
    }

    async fn term_liveness(
        &self,
        chat_session_id: SessionId,
    ) -> Result<jinn_term_msg::TermLivenessOutcome, jinn_term_msg::TermAskError> {
        self.liveness_asks.lock().unwrap().push(chat_session_id);
        Ok(self.next_liveness())
    }

    fn name(&self) -> &'static str {
        "fake-term"
    }
}

#[rstest::rstest]
#[tokio::test]
async fn spawn_reaches_the_term_handle() {
    // Given a tool context carrying a fake term handle.
    let fake = FakeTermHandle::default();
    let dir = jinn_testutil::tempdir();
    let mut ctx = ctx_with(Some(SessionId::new()), &dir.path, &dir.path);
    ctx.interactive_term = Some(std::sync::Arc::new(fake.clone()));

    // When executing a spawn.
    let result = execute(spawn_call("htop"), ctx).await;

    // Then the tool succeeded through the handle and the command reached it.
    assert!(result.success, "expected success: {:?}", result.content);
    assert_eq!(fake.spawns.lock().unwrap().as_slice(), ["htop"]);
}

#[rstest::rstest]
#[tokio::test]
async fn kill_reaches_the_term_handle() {
    // Given a tool context carrying a fake term handle.
    let fake = FakeTermHandle::default();
    let dir = jinn_testutil::tempdir();
    let mut ctx = ctx_with(Some(SessionId::new()), &dir.path, &dir.path);
    ctx.interactive_term = Some(std::sync::Arc::new(fake.clone()));

    // When executing a kill.
    let _ = execute(bare_call("kill"), ctx).await;

    // Then the kill reached the handle exactly once.
    assert_eq!(fake.kills.lock().unwrap().len(), 1);
}

#[rstest::rstest]
#[tokio::test]
async fn snapshot_reaches_the_handle_without_input() {
    // Given a tool context carrying a fake term handle.
    let fake = FakeTermHandle::default();
    let dir = jinn_testutil::tempdir();
    let mut ctx = ctx_with(Some(SessionId::new()), &dir.path, &dir.path);
    ctx.interactive_term = Some(std::sync::Arc::new(fake.clone()));

    // When executing a snapshot.
    let _ = execute(bare_call("snapshot"), ctx).await;

    // Then the handle received a send with no text, no keys, and no enter.
    assert_eq!(
        fake.sends.lock().unwrap().as_slice(),
        [(None, Vec::new(), false)]
    );
}

#[rstest::rstest]
#[tokio::test]
async fn snapshot_ignores_send_shaped_arguments() {
    // Given a snapshot call that also carries text and keys.
    let fake = FakeTermHandle::default();
    let dir = jinn_testutil::tempdir();
    let mut ctx = ctx_with(Some(SessionId::new()), &dir.path, &dir.path);
    ctx.interactive_term = Some(std::sync::Arc::new(fake.clone()));
    let call = action_call(
        "snapshot",
        &serde_json::json!({ "text": "typed", "keys": ["enter"], "enter": true }),
    );

    // When executing the snapshot.
    let _ = execute(call, ctx).await;

    // Then the handle received no input — a snapshot writes nothing.
    assert_eq!(
        fake.sends.lock().unwrap().as_slice(),
        [(None, Vec::new(), false)]
    );
}

#[rstest::rstest]
#[tokio::test]
async fn send_carries_text_keys_and_enter() {
    // Given a send call carrying text, a named key, and enter.
    let fake = FakeTermHandle::default();
    let dir = jinn_testutil::tempdir();
    let mut ctx = ctx_with(Some(SessionId::new()), &dir.path, &dir.path);
    ctx.interactive_term = Some(std::sync::Arc::new(fake.clone()));
    let call = action_call(
        "send",
        &serde_json::json!({ "text": "q", "keys": ["ctrl+c"], "enter": true }),
    );

    // When executing the send.
    let _ = execute(call, ctx).await;

    // Then the handle received exactly those inputs, in one ask.
    assert_eq!(
        fake.sends.lock().unwrap().as_slice(),
        [(Some("q".to_owned()), vec!["ctrl+c".to_owned()], true)]
    );
}

#[rstest::rstest]
#[tokio::test]
async fn spawn_fails_gracefully_when_the_handle_is_unset() {
    // Given a tool context with no handle (slice not activated).
    let dir = jinn_testutil::tempdir();
    let ctx = ctx_with(Some(SessionId::new()), &dir.path, &dir.path);

    // When executing the spawn action.
    let result = execute(spawn_call("htop"), ctx).await;

    // Then the tool fails with the unavailability notice — no panic.
    assert!(!result.success);
    assert!(result.content.contains("unavailable"));
}

// ---------------------------------------------------------------------------
// `max_duration_secs` is refused before any action runs.
// ---------------------------------------------------------------------------

/// A call for `action` whose arguments carry `max_duration_secs`.
fn call_with_max_duration(action: &str) -> ToolCall {
    action_call(
        action,
        &serde_json::json!({ "command": "htop", "max_duration_secs": 30 }),
    )
}

#[rstest::rstest]
#[case("spawn")]
#[case("send")]
#[case("snapshot")]
#[case("kill")]
#[tokio::test]
async fn max_duration_secs_fails_before_execution(#[case] action: &str) {
    // Given a call carrying max_duration_secs against a live handle.
    let fake = FakeTermHandle::default();
    let dir = jinn_testutil::tempdir();
    let mut ctx = ctx_with(Some(SessionId::new()), &dir.path, &dir.path);
    ctx.interactive_term = Some(std::sync::Arc::new(fake));

    // When the action executes.
    let result = execute(call_with_max_duration(action), ctx).await;

    // Then the call fails with the not-applicable notice.
    assert!(!result.success, "{action} must refuse max_duration_secs");
    assert_eq!(
        result.content,
        super::interactive_term::parse::MAX_DURATION_NOT_APPLICABLE
    );
}

#[rstest::rstest]
#[case("spawn")]
#[case("send")]
#[case("snapshot")]
#[case("kill")]
#[tokio::test]
async fn refused_call_reaches_no_coordinator(#[case] action: &str) {
    // Given a call carrying max_duration_secs against a recording handle.
    let fake = FakeTermHandle::default();
    let dir = jinn_testutil::tempdir();
    let mut ctx = ctx_with(Some(SessionId::new()), &dir.path, &dir.path);
    ctx.interactive_term = Some(std::sync::Arc::new(fake.clone()));

    // When the action executes.
    let _ = execute(call_with_max_duration(action), ctx).await;

    // Then the handle recorded no ask of any kind.
    assert!(fake.spawns.lock().unwrap().is_empty(), "{action} spawned");
    assert!(fake.sends.lock().unwrap().is_empty(), "{action} sent input");
    assert!(fake.kills.lock().unwrap().is_empty(), "{action} killed");
}

#[rstest::rstest]
#[tokio::test]
async fn refusal_message_is_the_approved_text() {
    // Given a spawn call carrying max_duration_secs.
    let dir = jinn_testutil::tempdir();
    let ctx = ctx_with(Some(SessionId::new()), &dir.path, &dir.path);

    // When the tool executes.
    let result = execute(call_with_max_duration("spawn"), ctx).await;

    // Then the notice is the approved wording, verbatim.
    assert_eq!(
        result.content,
        "Interactive sessions run indefinitely until manually terminated; max_duration_secs does not apply. To let the program run before reading its screen, pass wait_secs."
    );
}

#[rstest::rstest]
#[tokio::test]
async fn max_duration_secs_gate_precedes_session_check() {
    // Given a call carrying max_duration_secs with no chat session active.
    let dir = jinn_testutil::tempdir();
    let ctx = ctx_with(None, &dir.path, &dir.path);

    // When the spawn action executes.
    let result = execute(call_with_max_duration("spawn"), ctx).await;

    // Then the refusal names the bad argument, not the missing session.
    assert_eq!(
        result.content,
        super::interactive_term::parse::MAX_DURATION_NOT_APPLICABLE
    );
}

#[rstest::rstest]
#[tokio::test]
async fn max_duration_secs_gate_precedes_action_parsing() {
    // Given a call carrying max_duration_secs but no usable action.
    let dir = jinn_testutil::tempdir();
    let ctx = ctx_with(Some(SessionId::new()), &dir.path, &dir.path);
    let call = ToolCall {
        id: "call-mds-action".into(),
        name: "interactive_term".into(),
        arguments: serde_json::json!({ "action": "bogus", "max_duration_secs": 30 }).to_string(),
    };

    // When the tool executes.
    let result = execute(call, ctx).await;

    // Then the reserved-argument refusal wins, not the unknown-action notice.
    assert_eq!(
        result.content,
        super::interactive_term::parse::MAX_DURATION_NOT_APPLICABLE
    );
}

#[rstest::rstest]
#[tokio::test]
async fn has_max_duration_secs_ignores_malformed_json() {
    // Given a spawn call whose arguments are not JSON.
    let dir = jinn_testutil::tempdir();
    let ctx = ctx_with(Some(SessionId::new()), &dir.path, &dir.path);
    let mut bad = spawn_call("htop");
    bad.arguments = "not json".to_owned();
    let fake = FakeTermHandle::default();
    let mut ctx = ctx;
    ctx.interactive_term = Some(std::sync::Arc::new(fake.clone()));

    // When executing the tool.
    let result = execute(bad, ctx).await;

    // Then the call is not refused as a max_duration_secs call — it fails on
    // the unparseable action instead.
    assert_ne!(
        result.content,
        super::interactive_term::parse::MAX_DURATION_NOT_APPLICABLE
    );
    assert!(!result.success);
    assert!(fake.spawns.lock().unwrap().is_empty());
}

// ---------------------------------------------------------------------------
// `wait_secs` — how long a call lets the program run first.
// ---------------------------------------------------------------------------

#[rstest::rstest]
#[case(r#"{"wait_secs": 120}"#, Some(120))]
#[case(r#"{"wait_secs": 0}"#, None)]
#[case(r#"{"command": "vim"}"#, None)]
#[case(r#"{"max_duration_secs": 30}"#, None)]
#[case(r#"{"timeout": 30}"#, None)]
#[case(r#"{"wait_secs": 12.5}"#, None)]
#[case("not json", None)]
fn wait_secs_reads_only_a_positive_whole_number(#[case] raw: &str, #[case] expected: Option<u64>) {
    // Given tool-call arguments in each shape.
    // When reading the wait.
    let got =
        super::interactive_term::parse::wait_secs(raw).map(super::interactive_term::WaitSecs::secs);

    // Then only a positive whole number under wait_secs is a wait.
    assert_eq!(got, expected, "arguments: {raw}");
}

/// A tool context carrying `handle`, rooted at `dir`.
fn ctx_with_handle(
    dir: &jinn_testutil::JinnTempDir,
    handle: FakeTermHandle,
) -> (ToolContext, SessionId) {
    let session = SessionId::new();
    let mut ctx = ctx_with(Some(session.clone()), &dir.path, &dir.path);
    ctx.interactive_term = Some(std::sync::Arc::new(handle));
    (ctx, session)
}

/// How long executing `call` took.
async fn timed_execute(
    call: ToolCall,
    ctx: ToolContext,
) -> (jinn_core_types::tool_types::ToolResult, std::time::Duration) {
    let started = std::time::Instant::now();
    let result = execute(call, ctx).await;
    (result, started.elapsed())
}

#[rstest::rstest]
#[case("spawn")]
#[case("send")]
#[case("snapshot")]
#[tokio::test]
async fn wait_secs_holds_the_call_for_the_stated_time(#[case] action: &str) {
    // Given a running terminal and a call asking to wait 1 second.
    // wall-clock-under-test: the hold is the subject, so the call's
    // duration is the observable.
    let dir = jinn_testutil::tempdir();
    let (ctx, _session) = ctx_with_handle(&dir, FakeTermHandle::running());
    let call = action_call(
        action,
        &serde_json::json!({ "command": "htop", "wait_secs": 1 }),
    );

    // When the call runs.
    let (result, elapsed) = timed_execute(call, ctx).await;

    // Then it returned a screen no earlier than the stated time.
    assert!(result.success, "{}", result.content);
    assert!(
        elapsed >= std::time::Duration::from_secs(1),
        "{action} with wait_secs 1 returned after {elapsed:?}"
    );
}

#[rstest::rstest]
#[tokio::test]
async fn wait_secs_returns_the_settled_screen() {
    // Given a running terminal whose screen ask takes a moment, and a
    // snapshot asking to wait.
    let dir = jinn_testutil::tempdir();
    let mut fake = FakeTermHandle::running();
    fake.screen_delay = std::time::Duration::from_millis(120);
    let (ctx, _session) = ctx_with_handle(&dir, fake);
    let call = action_call("snapshot", &serde_json::json!({ "wait_secs": 1 }));

    // When the snapshot runs.
    let (result, _elapsed) = timed_execute(call, ctx).await;

    // Then the result is the screen the settle produced.
    assert!(result.content.contains("fake screen"), "{}", result.content);
}

#[rstest::rstest]
#[tokio::test]
async fn wait_ends_early_when_the_program_exits() {
    // Given a terminal that reports itself exited on the first liveness
    // check, and a snapshot asking to wait 30 seconds.
    let dir = jinn_testutil::tempdir();
    let fake = FakeTermHandle::liveness_script([jinn_term_msg::TermLivenessOutcome::Exited]);
    let (ctx, _session) = ctx_with_handle(&dir, fake);
    let call = action_call("snapshot", &serde_json::json!({ "wait_secs": 30 }));

    // When the snapshot runs.
    // wall-clock-under-test: the early return is the subject.
    let (result, elapsed) = timed_execute(call, ctx).await;

    // Then it returned well before the stated time.
    assert!(
        elapsed < std::time::Duration::from_secs(5),
        "an exited program must end the wait early, returned after {elapsed:?}"
    );
    assert!(result.success, "{}", result.content);
}

#[rstest::rstest]
#[tokio::test]
async fn wait_ends_early_when_the_user_takes_control() {
    // Given a terminal that reports the user holding control on the first
    // liveness check, and a snapshot asking to wait 30 seconds.
    let dir = jinn_testutil::tempdir();
    let fake =
        FakeTermHandle::liveness_script([jinn_term_msg::TermLivenessOutcome::UserHasControl]);
    let (ctx, _session) = ctx_with_handle(&dir, fake);
    let call = action_call("snapshot", &serde_json::json!({ "wait_secs": 30 }));

    // When the snapshot runs.
    // wall-clock-under-test: the early return is the subject.
    let (result, elapsed) = timed_execute(call, ctx).await;

    // Then it returned well before the stated time.
    assert!(
        elapsed < std::time::Duration::from_secs(5),
        "a takeover must end the wait early, returned after {elapsed:?}"
    );
    // And it still returned a screen.
    assert!(result.success, "{}", result.content);
}

#[rstest::rstest]
#[tokio::test]
async fn an_exited_programs_wait_result_carries_the_exit_summary() {
    // Given a terminal that reports itself exited, whose screen replies
    // carry an exit code, and a snapshot asking to wait.
    let dir = jinn_testutil::tempdir();
    let mut fake = FakeTermHandle::liveness_script([jinn_term_msg::TermLivenessOutcome::Exited]);
    fake.exited = Some(jinn_term_msg::TermExitInfo {
        code: 3,
        signal: None,
    });
    let (ctx, _session) = ctx_with_handle(&dir, fake);
    let call = action_call("snapshot", &serde_json::json!({ "wait_secs": 30 }));

    // When the snapshot runs.
    let (result, _elapsed) = timed_execute(call, ctx).await;

    // Then the result names the exit code.
    assert!(
        result.content.contains("exited with code 3"),
        "{}",
        result.content
    );
}

#[rstest::rstest]
#[tokio::test]
async fn kill_ignores_wait_secs() {
    // Given a kill call that also carries a wait.
    let dir = jinn_testutil::tempdir();
    let fake = FakeTermHandle::running();
    let (ctx, _session) = ctx_with_handle(&dir, fake.clone());
    let call = action_call("kill", &serde_json::json!({ "wait_secs": 30 }));

    // When the kill runs.
    // wall-clock-under-test: the kill must not wait at all.
    let (result, elapsed) = timed_execute(call, ctx).await;

    // Then it returned at once, and the kill succeeded.
    assert!(
        elapsed < std::time::Duration::from_secs(5),
        "kill must not wait, returned after {elapsed:?}"
    );
    assert!(result.success, "{}", result.content);
}

#[rstest::rstest]
#[tokio::test]
async fn a_call_without_wait_secs_takes_the_screen_at_once() {
    // Given a running terminal and a snapshot with no wait.
    let dir = jinn_testutil::tempdir();
    let fake = FakeTermHandle::running();
    let (ctx, _session) = ctx_with_handle(&dir, fake.clone());
    let call = bare_call("snapshot");

    // When the snapshot runs.
    // wall-clock-under-test: the absence of a hold is the subject.
    let (result, elapsed) = timed_execute(call, ctx).await;

    // Then it returned at once and never polled the terminal's liveness.
    assert!(elapsed < std::time::Duration::from_secs(1), "{elapsed:?}");
    assert!(fake.liveness_asks.lock().unwrap().is_empty());
    assert!(result.success, "{}", result.content);
}

#[rstest::rstest]
#[tokio::test]
async fn settle_time_ms_no_longer_lengthens_a_call() {
    // Given a running terminal and a snapshot carrying the removed
    // `settle_time_ms` name.
    let dir = jinn_testutil::tempdir();
    let fake = FakeTermHandle::running();
    let (ctx, _session) = ctx_with_handle(&dir, fake);
    let call = action_call("snapshot", &serde_json::json!({ "settle_time_ms": 60000 }));

    // When the snapshot runs.
    // wall-clock-under-test: the old name must not act as a wait.
    let (result, elapsed) = timed_execute(call, ctx).await;

    // Then it returned at once, as a call with no wait does.
    assert!(elapsed < std::time::Duration::from_secs(1), "{elapsed:?}");
    assert!(result.success, "{}", result.content);
}

#[rstest::rstest]
#[tokio::test]
async fn the_screen_is_not_asked_for_until_the_wait_ends() {
    // Given a terminal that keeps reporting itself running, and a snapshot
    // asking to wait.
    let dir = jinn_testutil::tempdir();
    let fake = FakeTermHandle::running();
    let (ctx, _session) = ctx_with_handle(&dir, fake.clone());
    let call = action_call("snapshot", &serde_json::json!({ "wait_secs": 1 }));

    // When the snapshot has been running for a fraction of the wait.
    let running = tokio::spawn(execute(call, ctx));
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    let sends_mid_wait = fake.sends.lock().unwrap().len();
    let _ = running.await;

    // Then no screen had been asked for yet: the wait runs before the ask,
    // so nothing is holding the terminal actor while the call waits.
    assert_eq!(
        sends_mid_wait, 0,
        "the screen ask must not be sent until the wait ends"
    );
}

#[rstest::rstest]
#[tokio::test]
async fn spawn_starts_the_program_before_the_wait_runs() {
    // Given a terminal that keeps reporting itself running, and a spawn
    // asking to wait.
    let dir = jinn_testutil::tempdir();
    let fake = FakeTermHandle::running();
    let (ctx, _session) = ctx_with_handle(&dir, fake.clone());
    let call = action_call(
        "spawn",
        &serde_json::json!({ "command": "htop", "wait_secs": 1 }),
    );

    // When the spawn has been running for a fraction of the wait.
    let running = tokio::spawn(execute(call, ctx));
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    let spawns_mid_wait = fake.spawns.lock().unwrap().len();
    let sends_mid_wait = fake.sends.lock().unwrap().len();
    let result = running.await.expect("spawn joins");

    // Then the program was already started, so the wait is time it has
    // been running; and no screen was asked for until the wait ended.
    assert_eq!(spawns_mid_wait, 1, "spawn must start before waiting");
    assert_eq!(sends_mid_wait, 0, "the screen must wait for the wait");
    assert!(result.success, "{}", result.content);
}

#[rstest::rstest]
#[tokio::test]
async fn a_spawn_that_fails_to_start_is_reported_without_waiting() {
    // Given a terminal that keeps reporting itself running, and a spawn of
    // a command the coordinator refuses.
    let dir = jinn_testutil::tempdir();
    let mut fake = FakeTermHandle::running();
    fake.fail_spawn = true;
    let (ctx, _session) = ctx_with_handle(&dir, fake);
    let call = action_call(
        "spawn",
        &serde_json::json!({ "command": "no-such-binary", "wait_secs": 30 }),
    );

    // When the spawn runs.
    // wall-clock-under-test: the early failure is the subject.
    let (result, elapsed) = timed_execute(call, ctx).await;

    // Then the failure is reported at once, naming the command.
    assert!(
        elapsed < std::time::Duration::from_secs(5),
        "a failed start must not sit through the wait, returned after {elapsed:?}"
    );
    assert!(!result.success);
    assert!(
        result.content.contains("no-such-binary"),
        "{}",
        result.content
    );
}

#[rstest::rstest]
#[tokio::test]
async fn the_wait_polls_the_terminals_liveness() {
    // Given a terminal that keeps reporting itself running, and a snapshot
    // asking to wait.
    let dir = jinn_testutil::tempdir();
    let fake = FakeTermHandle::running();
    let (ctx, _session) = ctx_with_handle(&dir, fake.clone());
    let call = action_call("snapshot", &serde_json::json!({ "wait_secs": 1 }));

    // When the snapshot runs.
    let _ = execute(call, ctx).await;

    // Then the terminal's liveness was polled more than once during it.
    let polls = fake.liveness_asks.lock().unwrap().len();
    assert!(polls >= 2, "expected repeated liveness polls, got {polls}");
}

// ---------------------------------------------------------------------------
// No timer spans the wait.
// ---------------------------------------------------------------------------

/// A settle bound far shorter than the waits below, so a wait that outlives
/// it reproduces the shape that failed at the old 75-second bound without a
/// test that runs for 75 seconds.
const SHORT_SETTLE_BOUND: std::time::Duration = std::time::Duration::from_millis(300);

#[rstest::rstest]
#[case("spawn")]
#[case("send")]
#[case("snapshot")]
#[tokio::test]
async fn a_wait_longer_than_the_settle_bound_succeeds(#[case] action: &str) {
    // Given a running terminal, a settle bound of 300 ms, and a call whose
    // wait outlives that bound several times over.
    let _bound = super::interactive_term::SettleAskTimeoutForTest::set(SHORT_SETTLE_BOUND);
    let dir = jinn_testutil::tempdir();
    let (ctx, _session) = ctx_with_handle(&dir, FakeTermHandle::running());
    let call = action_call(
        action,
        &serde_json::json!({ "command": "htop", "wait_secs": 2 }),
    );

    // When the call runs.
    // wall-clock-under-test: the wait's outliving the bound is the subject.
    let result = execute(call, ctx).await;

    // Then it succeeded and carried the screen, not a timeout.
    assert!(result.success, "{action}: {}", result.content);
    assert!(
        result.content.contains("fake screen"),
        "{action}: no screen in {:?}",
        result.content
    );
}

#[rstest::rstest]
#[tokio::test]
async fn the_call_is_still_pending_after_the_settle_bound_has_passed() {
    // Given a running terminal, a settle bound of 300 ms, and a snapshot
    // asking to wait well past it.
    let _bound = super::interactive_term::SettleAskTimeoutForTest::set(SHORT_SETTLE_BOUND);
    let dir = jinn_testutil::tempdir();
    let (ctx, _session) = ctx_with_handle(&dir, FakeTermHandle::running());
    let call = action_call("snapshot", &serde_json::json!({ "wait_secs": 2 }));

    // When the call has been running for several times the settle bound.
    let pending = tokio::spawn(execute(call, ctx));
    tokio::time::sleep(SHORT_SETTLE_BOUND * 4).await;
    let settled_early = pending.is_finished();

    // Then it was still waiting: nothing had ended it at the bound.
    assert!(
        !settled_early,
        "the call ended before its wait did — a timer still spans the wait"
    );
    let _ = pending.await;
}

#[rstest::rstest]
#[tokio::test]
async fn heartbeats_continue_past_the_settle_bound_during_a_wait() {
    // Given a recording bus, a settle bound of 300 ms, and a snapshot asking
    // to wait well past it.
    let _bound = super::interactive_term::SettleAskTimeoutForTest::set(SHORT_SETTLE_BOUND);
    let (bus, audit) = jinn_kernel::common::services::bus_service::BusService::new_recording();
    let dir = jinn_testutil::tempdir();
    let (mut ctx, session) = ctx_with_handle(&dir, FakeTermHandle::running());
    ctx.bus = Some(bus);
    ctx.session_id = Some(session);
    let call = action_call("snapshot", &serde_json::json!({ "wait_secs": 3 }));

    // When the snapshot runs to completion.
    // wall-clock-under-test: the heartbeat cadence across the bound is the
    // subject.
    let _ = execute(call, ctx).await;

    // Then heartbeats were published after the bound had passed, not just
    // before it: a 3-second wait at one beat a second yields at least 2.
    let beats = audit.of_type::<jinn_tools_msg::ToolExecutionOutput>();
    assert!(
        beats.len() >= 2,
        "expected heartbeats past the 300ms bound over a 3s wait, got {}",
        beats.len()
    );
}

#[rstest::rstest]
#[case(r#"{"wait_secs": 600}"#, Some(600))]
#[case(r#"{"wait_secs": 86400}"#, Some(86400))]
#[case(r#"{"wait_secs": 4294967296}"#, Some(4_294_967_296))]
fn wait_secs_has_no_ceiling(#[case] raw: &str, #[case] expected: Option<u64>) {
    // Given tool-call arguments carrying a large wait.
    // When reading the wait.
    let got =
        super::interactive_term::parse::wait_secs(raw).map(super::interactive_term::WaitSecs::secs);

    // Then it is honored in full, with no ceiling applied.
    assert_eq!(got, expected, "arguments: {raw}");
}

// ---------------------------------------------------------------------------
// The tool's text describes the wait and names no other way to wait.
// ---------------------------------------------------------------------------

#[rstest::rstest]
fn guidance_names_wait_secs_as_the_way_to_let_a_program_run() {
    // Given the tool's guidelines.
    // When reading them.
    let guidelines = crate::interactive_term::definition()
        .prompt_guidelines
        .join("\n");

    // Then the wait is named as the way to let a program run.
    assert!(guidelines.contains("pass `wait_secs`"), "{guidelines}");
}

#[rstest::rstest]
fn no_tool_text_tells_the_agent_to_sleep_in_bash() {
    // Given every string the tool shows the model: its description,
    // guidelines, parameter descriptions, and the notices it can return.
    let def = crate::interactive_term::definition();
    let texts = [
        def.description.clone(),
        def.prompt_guidelines.join("\n"),
        def.parameters.to_string(),
        super::interactive_term::parse::MAX_DURATION_NOT_APPLICABLE.to_owned(),
        super::interactive_term::usage_footer(),
    ];

    // When reading them for the old advice.
    // Then none sends the agent to `bash` to wait: no "bash sleep", and the
    // only mention of sleeping in bash is the sentence that replaces it.
    for text in &texts {
        assert!(!text.contains("bash sleep"), "{text}");
        assert!(!text.contains("sleep in `bash`"), "{text}");
    }
}

#[rstest::rstest]
fn no_tool_text_names_settle_time_ms() {
    // Given every string the tool shows the model.
    let def = crate::interactive_term::definition();
    let texts = [
        def.description.clone(),
        def.prompt_guidelines.join("\n"),
        def.parameters.to_string(),
        super::interactive_term::parse::MAX_DURATION_NOT_APPLICABLE.to_owned(),
        super::interactive_term::usage_footer(),
    ];

    // When reading them for the removed parameter.
    // Then none names it.
    for text in &texts {
        assert!(!text.contains("settle_time_ms"), "{text}");
    }
}

#[rstest::rstest]
#[tokio::test]
async fn wait_publishes_heartbeats_to_the_recording_bus() {
    // Given a recording bus, a stream context, and a snapshot asking to
    // wait long enough for several heartbeat ticks.
    let (bus, audit) = jinn_kernel::common::services::bus_service::BusService::new_recording();
    let dir = jinn_testutil::tempdir();
    let (mut ctx, session) = ctx_with_handle(&dir, FakeTermHandle::running());
    ctx.bus = Some(bus);
    ctx.session_id = Some(session);
    let call = action_call("snapshot", &serde_json::json!({ "wait_secs": 3 }));

    // When the snapshot runs.
    // wall-clock-under-test: the heartbeat cadence over the wait is the
    // subject.
    let _ = execute(call, ctx).await;

    // Then the watchdog saw the call as live throughout the wait.
    let beats = audit.of_type::<jinn_tools_msg::ToolExecutionOutput>();
    assert!(
        beats.len() >= 2,
        "expected heartbeats during a 3s wait, got {}",
        beats.len()
    );
}
