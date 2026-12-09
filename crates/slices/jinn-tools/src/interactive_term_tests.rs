//! Tool-level tests for the consolidated `interactive_term` tool.
//!
//! Exercises the tool's `execute()` paths that don't need a running
//! coordinator:
//!   - every action is rejected without a chat session context (the terminal
//!     could never be shown or toggled),
//!   - `spawn` needs a `command`, and a missing one is rejected,
//!   - an unknown `action` fails before the coordinator is asked anything,
//!   - `max_duration_secs` is refused for every action before any PTY write,
//!   - the working directory, settle cap, and spawn size reach the handle.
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
fn schema_offers_settle_time_ms_and_omits_max_duration_secs() {
    // Given the interactive_term definition.
    let def = crate::interactive_term::definition();

    // When reading its schema properties.
    let props = schema_properties(&def);

    // Then settle_time_ms is offered as a number and max_duration_secs is not.
    let prop = props.get("settle_time_ms").expect("settle_time_ms offered");
    assert_eq!(prop.get("type").and_then(|t| t.as_str()), Some("number"));
    assert!(props.get("max_duration_secs").is_none());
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
#[derive(Debug, Clone, Default)]
struct FakeTermHandle {
    spawns: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
    /// The settle cap each spawn was asked with, in ask order.
    spawn_max_waits: std::sync::Arc<std::sync::Mutex<Vec<std::time::Duration>>>,
    /// The `(text, keys, enter)` each send received, in ask order.
    sends: std::sync::Arc<std::sync::Mutex<Vec<SendInput>>>,
    kills: std::sync::Arc<std::sync::Mutex<Vec<SessionId>>>,
}

#[async_trait::async_trait]
impl jinn_term_msg::TermHandle for FakeTermHandle {
    async fn spawn_term(
        &self,
        _chat_session_id: SessionId,
        command: String,
        _cwd: MarkedPathBuf<Absolute>,
        _size: (u16, u16),
        max_wait: std::time::Duration,
    ) -> Result<jinn_term_msg::SpawnTermOutcome, jinn_term_msg::TermAskError> {
        self.spawns.lock().unwrap().push(command);
        self.spawn_max_waits.lock().unwrap().push(max_wait);
        Ok(jinn_term_msg::SpawnTermOutcome::Started {
            screen: jinn_term_msg::TermScreen {
                screen: "fake screen".to_owned(),
                exited: None,
            },
            killed_previous: None,
        })
    }

    async fn send_input(
        &self,
        _chat_session_id: SessionId,
        text: Option<String>,
        keys: Vec<String>,
        enter: bool,
        _max_wait: std::time::Duration,
    ) -> Result<jinn_term_msg::SendTermOutcome, jinn_term_msg::TermAskError> {
        self.sends.lock().unwrap().push((text, keys, enter));
        Ok(jinn_term_msg::SendTermOutcome::UserHasControl)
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
        "Interactive sessions run indefinitely until manually terminated; max_duration_secs does not apply. If you want to wait for the interactive session, use a bash sleep in your next tool call"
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
// `settle_time_ms` — the per-call settle cap, the only time parameter.
// ---------------------------------------------------------------------------

#[rstest::rstest]
#[case(r#"{"settle_time_ms": 1200}"#, Some(1200))]
#[case(r#"{"settle_time_ms": 0}"#, None)]
#[case(r#"{"command": "vim"}"#, None)]
#[case(r#"{"max_duration_secs": 30}"#, None)]
#[case(r#"{"timeout": 30}"#, None)]
#[case(r#"{"settle_time_ms": 12.5}"#, None)]
#[case("not json", None)]
fn settle_time_ms_reads_only_a_positive_whole_number(
    #[case] raw: &str,
    #[case] expected: Option<u64>,
) {
    // Given tool-call arguments in each shape.
    // When reading the settle cap.
    let got = super::interactive_term::parse::settle_time_ms(raw);

    // Then only a positive whole number under settle_time_ms is a cap.
    assert_eq!(got, expected, "arguments: {raw}");
}

#[rstest::rstest]
#[tokio::test]
async fn settle_time_ms_value_reaches_the_handle_as_max_wait() {
    // Given a spawn call asking for a 1200 ms settle.
    let dir = jinn_testutil::tempdir();
    let ctx = ctx_with(Some(SessionId::new()), &dir.path, &dir.path);
    let call = action_call(
        "spawn",
        &serde_json::json!({ "command": "htop", "settle_time_ms": 1200 }),
    );

    // When the spawn action executes against a recording handle.
    let fake = FakeTermHandle::default();
    let mut ctx = ctx;
    ctx.interactive_term = Some(std::sync::Arc::new(fake.clone()));
    let _ = execute(call, ctx).await;

    // Then the handle was asked with that cap.
    assert_eq!(
        fake.spawn_max_waits.lock().unwrap().as_slice(),
        [std::time::Duration::from_millis(1200)]
    );
}

#[rstest::rstest]
#[tokio::test]
async fn settle_time_ms_default_comes_from_config() {
    // Given a context whose config sets a non-default [term] settle cap and a
    // call with no settle_time_ms.
    let dir = jinn_testutil::tempdir();
    let mut ctx = ctx_with(Some(SessionId::new()), &dir.path, &dir.path);
    ctx.config = jinn_config::testutil::config_layer("[term]\nsettle_max_wait_ms = 7000\n");
    let fake = FakeTermHandle::default();
    ctx.interactive_term = Some(std::sync::Arc::new(fake.clone()));

    // When the spawn action executes.
    let _ = execute(spawn_call("htop"), ctx).await;

    // Then the handle was asked with the configured default.
    assert_eq!(
        fake.spawn_max_waits.lock().unwrap().as_slice(),
        [std::time::Duration::from_millis(7000)]
    );
}
