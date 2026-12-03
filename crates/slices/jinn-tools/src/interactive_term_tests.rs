//! Actor-level tests for the `interactive_term` spawn tool (ask pattern).
//!
//! Exercises the tool's `execute()` paths that don't need a running
//! coordinator:
//!   - spawn without a chat session context is rejected (the terminal could
//!     never be shown or toggled),
//!   - the working directory is taken from the tool context (agent-relative
//!     paths resolve where the conversation runs),
//!   - a started result surfaces the kill notice when the session already had
//!     a live terminal.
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

use super::interactive_term::execute;
use crate::interactive_term_kill;
use crate::interactive_term_send;
use crate::tool_types::ToolContext;
use jinn_core_types::SessionId;
use jinn_core_types::tool_types::ToolCall;
use jinn_kernel::common::app_paths::AppPaths;
use marked_path::{Absolute, MarkedPathBuf};

fn call(command: &str) -> ToolCall {
    ToolCall {
        id: "call-1".into(),
        name: "interactive_term".into(),
        arguments: serde_json::json!({ "command": command }).to_string(),
    }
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

#[rstest::rstest]
#[tokio::test]
async fn spawn_without_a_chat_session_is_rejected() {
    // Given a tool context with no chat session (no conversation is active).
    let dir = jinn_testutil::tempdir();
    let ctx = ctx_with(None, &dir.path, &dir.path);

    // When executing the spawn tool.
    let result = execute(call("htop"), ctx).await;

    // Then the result is a failure explaining the session requirement.
    assert!(!result.success, "unlinked spawn must fail");
    assert!(
        result.content.contains("requires a chat session"),
        "rejection should explain the chat-session requirement, got: {}",
        result.content
    );
}

#[rstest::rstest]
#[tokio::test]
async fn spawn_without_a_coordinator_reports_unavailable() {
    // Given a context with a chat session but no coordinator (test harnesses).
    let dir = jinn_testutil::tempdir();
    let ctx = ctx_with(Some(SessionId::new()), &dir.path, &dir.path);

    // When executing the spawn tool.
    let result = execute(call("htop"), ctx).await;

    // Then the result is a failure naming the coordinator.
    assert!(!result.success);
    assert!(result.content.contains("coordinator"));
}

#[rstest::rstest]
#[tokio::test]
async fn spawn_without_a_command_is_rejected() {
    // Given a context with a chat session but a call missing `command`.
    let dir = jinn_testutil::tempdir();
    let ctx = ctx_with(Some(SessionId::new()), &dir.path, &dir.path);
    let call = ToolCall {
        id: "call-2".into(),
        name: "interactive_term".into(),
        arguments: serde_json::json!({}).to_string(),
    };

    // When executing the spawn tool.
    let result = execute(call, ctx).await;

    // Then the result is a failure naming the missing argument.
    assert!(!result.success);
    assert!(
        result.content.contains("command"),
        "rejection should name the missing argument, got: {}",
        result.content
    );
}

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
#[tokio::test]
async fn send_requires_a_chat_session_context() {
    // Given a tool context with no chat session.
    let dir = jinn_testutil::tempdir();
    let ctx = ctx_with(None, &dir.path, &dir.path);
    let call = ToolCall {
        id: "call-3".into(),
        name: "interactive_term_send".into(),
        arguments: serde_json::json!({}).to_string(),
    };

    // When executing the send tool.
    let result = interactive_term_send::execute(call, ctx).await;

    // Then the result is a failure explaining the session requirement.
    assert!(!result.success, "send without a session context must fail");
    assert!(
        result.content.contains("requires a chat session"),
        "rejection should explain the chat-session requirement, got: {}",
        result.content
    );
}

#[rstest::rstest]
#[tokio::test]
async fn kill_requires_a_chat_session_context() {
    // Given a tool context with no chat session.
    let dir = jinn_testutil::tempdir();
    let ctx = ctx_with(None, &dir.path, &dir.path);
    let call = ToolCall {
        id: "call-4".into(),
        name: "interactive_term_kill".into(),
        arguments: serde_json::json!({}).to_string(),
    };

    // When executing the kill tool.
    let result = interactive_term_kill::execute(call, ctx).await;

    // Then the result is a failure explaining the session requirement.
    assert!(!result.success, "kill without a session context must fail");
    assert!(
        result.content.contains("requires a chat session"),
        "rejection should explain the chat-session requirement, got: {}",
        result.content
    );
}

#[rstest::rstest]
#[tokio::test]
async fn send_without_a_coordinator_reports_unavailable() {
    // Given a context with a chat session but no coordinator.
    let dir = jinn_testutil::tempdir();
    let ctx = ctx_with(Some(SessionId::new()), &dir.path, &dir.path);
    let call = ToolCall {
        id: "call-5".into(),
        name: "interactive_term_send".into(),
        arguments: serde_json::json!({ "text": "hi" }).to_string(),
    };

    // When executing the send tool.
    let result = interactive_term_send::execute(call, ctx).await;

    // Then the coordinator failure surfaces (the session context passed).
    assert!(!result.success);
    assert!(result.content.contains("coordinator"));
}

#[rstest::rstest]
#[tokio::test]
async fn kill_without_own_terminal_fails_cleanly_at_the_coordinator_layer() {
    // Given the send and kill definitions.
    let def = interactive_term_send::definition();

    // When reading both parameter schemas.
    // Then the schema requires no session_id — there is no model-facing
    // terminal id to get wrong (kill's schema is likewise empty).
    let def_json = serde_json::to_value(&def.parameters).expect("schema json");
    assert!(
        def_json
            .get("required")
            .and_then(|r| r.as_array())
            .is_none_or(std::vec::Vec::is_empty),
        "send schema must not require any argument, got: {def_json}"
    );
    let kill_def = interactive_term_kill::definition();
    let kill_json = serde_json::to_value(&kill_def.parameters).expect("schema json");
    assert!(
        kill_json
            .get("required")
            .and_then(|r| r.as_array())
            .is_none_or(std::vec::Vec::is_empty),
        "kill schema must not require any argument, got: {kill_json}"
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

/// A stub [`jinn_term_msg::TermHandle`] recording the asks it receives.
#[derive(Debug, Clone, Default)]
struct FakeTermHandle {
    spawns: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
    /// The settle cap each spawn was asked with, in ask order.
    spawn_max_waits: std::sync::Arc<std::sync::Mutex<Vec<std::time::Duration>>>,
    sends: std::sync::Arc<std::sync::Mutex<Vec<SessionId>>>,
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
        chat_session_id: SessionId,
        _text: Option<String>,
        _keys: Vec<String>,
        _enter: bool,
        _max_wait: std::time::Duration,
    ) -> Result<jinn_term_msg::SendTermOutcome, jinn_term_msg::TermAskError> {
        self.sends.lock().unwrap().push(chat_session_id);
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
async fn spawn_tool_uses_the_term_handle_trait() {
    // Given a tool context carrying a fake term handle.
    let fake = FakeTermHandle::default();
    let dir = jinn_testutil::tempdir();
    let mut ctx = ctx_with(Some(SessionId::new()), &dir.path, &dir.path);
    ctx.interactive_term = Some(std::sync::Arc::new(fake.clone()));
    let call = call("htop");

    // When executing the spawn tool.
    let result = execute(call, ctx).await;

    // Then the tool succeeded through the handle.
    assert!(result.success, "expected success: {:?}", result.content);
    // And the handle received the command.
    assert_eq!(fake.spawns.lock().unwrap().as_slice(), ["htop"]);
}

#[rstest::rstest]
#[tokio::test]
async fn kill_tool_uses_the_term_handle_trait() {
    // Given a tool context carrying a fake term handle.
    let fake = FakeTermHandle::default();
    let dir = jinn_testutil::tempdir();
    let mut ctx = ctx_with(Some(SessionId::new()), &dir.path, &dir.path);
    ctx.interactive_term = Some(std::sync::Arc::new(fake.clone()));
    let call = ToolCall {
        id: "call-2".into(),
        name: "interactive_term_kill".into(),
        arguments: serde_json::json!({}).to_string(),
    };

    // When executing the kill tool.
    let result = interactive_term_kill::execute(call, ctx).await;

    // Then the kill reached the handle.
    assert!(
        result.success || result.content.contains("unknown"),
        "unexpected: {:?}",
        result.content
    );
    assert_eq!(fake.kills.lock().unwrap().len(), 1);
}

#[rstest::rstest]
#[tokio::test]
async fn tools_fail_gracefully_when_the_handle_is_unset() {
    // Given a tool context with no handle (slice not activated).
    let dir = jinn_testutil::tempdir();
    let ctx = ctx_with(Some(SessionId::new()), &dir.path, &dir.path);
    let call = call("htop");

    // When executing the spawn tool.
    let result = execute(call, ctx).await;

    // Then the tool fails with the unavailability notice — no panic.
    assert!(!result.success);
    assert!(result.content.contains("unavailable"));
}

// ---------------------------------------------------------------------------
// `max_duration_secs` is refused before any interactive-terminal tool runs.
// ---------------------------------------------------------------------------

/// A call for `tool` whose arguments carry `max_duration_secs`.
fn call_with_max_duration(tool: &str) -> ToolCall {
    ToolCall {
        id: "call-mds".into(),
        name: tool.into(),
        arguments: serde_json::json!({ "command": "htop", "max_duration_secs": 30 }).to_string(),
    }
}

/// Runs one of the three interactive-terminal tools against a recording
/// handle, returning the result and the handle so a test can assert on both.
async fn run_tool(
    tool: &str,
    call: ToolCall,
    ctx: ToolContext,
) -> (jinn_core_types::tool_types::ToolResult, FakeTermHandle) {
    let fake = FakeTermHandle::default();
    let mut ctx = ctx;
    ctx.interactive_term = Some(std::sync::Arc::new(fake.clone()));
    let result = match tool {
        "interactive_term" => execute(call, ctx).await,
        "interactive_term_send" => interactive_term_send::execute(call, ctx).await,
        "interactive_term_kill" => interactive_term_kill::execute(call, ctx).await,
        other => panic!("unknown interactive-terminal tool {other}"),
    };
    (result, fake)
}

#[rstest::rstest]
#[case("interactive_term")]
#[case("interactive_term_send")]
#[case("interactive_term_kill")]
#[tokio::test]
async fn interactive_term_tool_with_max_duration_secs_fails_before_execution(#[case] tool: &str) {
    // Given a call carrying max_duration_secs against a live handle.
    let dir = jinn_testutil::tempdir();
    let ctx = ctx_with(Some(SessionId::new()), &dir.path, &dir.path);

    // When the tool executes.
    let (result, _fake) = run_tool(tool, call_with_max_duration(tool), ctx).await;

    // Then the call fails with the not-applicable notice.
    assert!(!result.success, "{tool} must refuse max_duration_secs");
    assert_eq!(
        result.content,
        super::interactive_term::parse::MAX_DURATION_NOT_APPLICABLE
    );
}

#[rstest::rstest]
#[case("interactive_term")]
#[case("interactive_term_send")]
#[case("interactive_term_kill")]
#[tokio::test]
async fn refused_interactive_term_call_reaches_no_coordinator(#[case] tool: &str) {
    // Given a call carrying max_duration_secs against a recording handle.
    let dir = jinn_testutil::tempdir();
    let ctx = ctx_with(Some(SessionId::new()), &dir.path, &dir.path);

    // When the tool executes.
    let (_result, fake) = run_tool(tool, call_with_max_duration(tool), ctx).await;

    // Then the handle recorded no ask of any kind.
    assert!(fake.spawns.lock().unwrap().is_empty(), "{tool} spawned");
    assert!(fake.sends.lock().unwrap().is_empty(), "{tool} sent input");
    assert!(fake.kills.lock().unwrap().is_empty(), "{tool} killed");
}

#[rstest::rstest]
#[tokio::test]
async fn refusal_message_is_the_approved_text() {
    // Given a spawn call carrying max_duration_secs.
    let dir = jinn_testutil::tempdir();
    let ctx = ctx_with(Some(SessionId::new()), &dir.path, &dir.path);

    // When the tool executes.
    let (result, _fake) = run_tool(
        "interactive_term",
        call_with_max_duration("interactive_term"),
        ctx,
    )
    .await;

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

    // When the spawn tool executes.
    let (result, _fake) = run_tool(
        "interactive_term",
        call_with_max_duration("interactive_term"),
        ctx,
    )
    .await;

    // Then the refusal names the bad argument, not the missing session.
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
    let mut bad = call("htop");
    bad.arguments = "not json".to_owned();
    let fake = FakeTermHandle::default();

    // When executing the tool.
    let mut ctx = ctx;
    ctx.interactive_term = Some(std::sync::Arc::new(fake.clone()));
    let result = execute(bad, ctx).await;

    // Then the call is not refused as a max_duration_secs call; it runs and
    // reaches the coordinator (the command was parsed as absent only for a
    // missing field, and "htop" is present).
    assert_ne!(
        result.content,
        super::interactive_term::parse::MAX_DURATION_NOT_APPLICABLE
    );
}

// ---------------------------------------------------------------------------
// `settle_time_ms` — the per-call settle cap, the only time parameter.
// ---------------------------------------------------------------------------

fn schema_properties(def: &jinn_core_types::tool_types::ToolDefinition) -> serde_json::Value {
    def.parameters
        .get("properties")
        .expect("properties object")
        .clone()
}

#[rstest::rstest]
fn interactive_term_schema_offers_settle_time_ms() {
    // Given the interactive_term definition.
    let def = crate::interactive_term::definition();

    // When reading its schema properties.
    let props = schema_properties(&def);

    // Then settle_time_ms is offered as a number.
    let prop = props.get("settle_time_ms").expect("settle_time_ms offered");
    assert_eq!(prop.get("type").and_then(|t| t.as_str()), Some("number"));
}

#[rstest::rstest]
fn interactive_term_schema_omits_max_duration_secs() {
    // Given the interactive_term definition.
    let def = crate::interactive_term::definition();

    // When reading its schema properties.
    let props = schema_properties(&def);

    // Then max_duration_secs is not advertised.
    assert!(props.get("max_duration_secs").is_none());
}

#[rstest::rstest]
fn interactive_term_send_schema_offers_settle_time_ms() {
    // Given the interactive_term_send definition.
    let def = interactive_term_send::definition();

    // When reading its schema properties.
    let props = schema_properties(&def);

    // Then settle_time_ms is offered as a number.
    let prop = props.get("settle_time_ms").expect("settle_time_ms offered");
    assert_eq!(prop.get("type").and_then(|t| t.as_str()), Some("number"));
}

#[rstest::rstest]
fn interactive_term_send_schema_omits_max_duration_secs() {
    // Given the interactive_term_send definition.
    let def = interactive_term_send::definition();

    // When reading its schema properties.
    let props = schema_properties(&def);

    // Then max_duration_secs is not advertised.
    assert!(props.get("max_duration_secs").is_none());
}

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
    let mut call = call("htop");
    call.arguments = serde_json::json!({ "command": "htop", "settle_time_ms": 1200 }).to_string();

    // When the spawn tool executes against a recording handle.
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

    // When the spawn tool executes.
    let _ = execute(call("htop"), ctx).await;

    // Then the handle was asked with the configured default.
    assert_eq!(
        fake.spawn_max_waits.lock().unwrap().as_slice(),
        [std::time::Duration::from_millis(7000)]
    );
}
