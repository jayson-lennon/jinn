//! Actor-level tests for the `restart_mcp_server` tool (ask pattern).
//!
//! The tool `ask`s the coordinator directly (request/reply). These tests
//! exercise:
//!   - the coordinator's `restart_one` outcome (real actor, unrunnable command
//!     → `ConnectFailed`; unknown server → `UnknownServer`),
//!   - the tool's `execute()` failure paths (no coordinator ref; unknown
//!     server routed through the real ask).
//!
//! A success-path test (`restart_one` → `Ok`) requires a runnable MCP server
//! subprocess, which does not exist in this crate; the success path is
//! structurally identical to the existing dispatch-roundtrip tests that use
//! the in-process stub. See `mcp_actor/dispatch_roundtrip_tests.rs` for that
//! coverage.

#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    reason = "test assertions"
)]

use crate::coordinator::{McpCoordinatorActor, McpCoordinatorActorDeps};
use jinn_core_types::SessionId;
use jinn_core_types::tool_types::ToolCall;
use jinn_kernel::common::actor_deps::ActorDeps;
use jinn_kernel::common::app_paths::AppPaths;
use jinn_kernel::common::app_state::AppState;
use jinn_kernel::common::bus::HarnessServices;
use jinn_kernel::common::state::State;
use jinn_mcp_msg::RestartError;
use jinn_preferences_config::schemas::mcp::McpServerConfig;
use jinn_preferences_config::schemas::mcp::McpServersConfig;
use jinn_testutil::bus_harness::TestHarness;
use jinn_tools::restart_mcp::execute;
use jinn_tools::tool_types::ToolContext;
use marked_path::{Absolute, MarkedPathBuf};

/// A configured MCP server whose command will never spawn successfully, so the
/// spawned `McpActor` fails to connect and goes Dead.
fn unrunnable_server() -> McpServerConfig {
    McpServerConfig {
        command: Some("/this/command/does/not/exist".to_owned()),
        args: vec![],
        ..Default::default()
    }
}

/// Spawns a real coordinator seeded with the given configured servers.
async fn spawn_coordinator(
    harness: &TestHarness,
    servers: &[(&str, McpServerConfig)],
) -> (
    std::sync::Arc<dyn jinn_mcp_msg::McpCoordinatorHandle>,
    jinn_kernel::Services,
    jinn_kernel::common::state::State,
) {
    let services = harness.services().await;
    // Seeded through the layer the coordinator reads from.
    services
        .config
        .put::<McpServersConfig>(&McpServersConfig(
            servers
                .iter()
                .map(|(name, config)| ((*name).to_owned(), config.clone()))
                .collect(),
        ))
        .expect("seed the mcp.server section");
    let state = State::new(AppState::default());
    let runtime = crate::activate_runtime(&services.slices);
    let path = McpCoordinatorActor::spawn(
        &services.trouper_system,
        McpCoordinatorActorDeps {
            deps: ActorDeps {
                services: services.clone(),
            },
            state: state.clone(),
            runtime,
        },
    )
    .await;
    let handle = crate::mcp_coordinator_handle(services.trouper_system.clone(), path);
    (handle, services, state)
}

/// Builds a tool call targeting the given server.
fn call(server: &str) -> ToolCall {
    ToolCall::new(
        "tc_1".into(),
        "restart_mcp_server".to_owned(),
        format!("{{\"server\": \"{server}\"}}"),
    )
}

/// Builds a ToolContext wired to the given coordinator ref + state seeded with
/// `excalimate`. Every path derives from the test-owned `dir`, whose `TempDir`
/// keeps the tree alive for the whole test.
fn ctx_with_coordinator(
    coordinator: std::sync::Arc<dyn jinn_mcp_msg::McpCoordinatorHandle>,
    session_id: SessionId,
    dir: &MarkedPathBuf<Absolute>,
) -> ToolContext {
    let state = State::new(AppState::default());

    ToolContext {
        turn: fixture_turn(),
        cwd: dir.clone(),
        config: jinn_config::testutil::config_layer(""),
        shells: jinn_common::shell::ShellsService::default(),
        timeout: None,
        state: Some(state),
        session_id: Some(session_id),
        remote_port: None,
        app_paths: AppPaths::new_in(&dir.as_marked_path()),
        bus: None,
        max_output_lines: None,
        max_output_bytes: None,
        dispatched_at: jiff::Timestamp::now(),
        mcp_coordinator: Some(coordinator),
        canvas_server: None,
        slate_server: None,
        interactive_term: None,
        decision: None,
        task_spawns: None,
        session_store: None,
        trouper_system: None,
        model_name_resolver: None,
    }
}

// ---------------------------------------------------------------------------
// Coordinator-level: restart_one outcomes (the real ask)
// ---------------------------------------------------------------------------

/// An unrunnable command → the new actor fails to connect → `ConnectFailed`.
#[rstest::rstest]
#[tokio::test]
async fn restart_one_returns_connect_failed_for_unrunnable_command() {
    // Given a coordinator with an unrunnable server enabled for a session.
    let harness = TestHarness::new().await;
    let (coordinator, _services, _state) =
        spawn_coordinator(&harness, &[("unrunnable", unrunnable_server())]).await;
    let session_id = SessionId::new();

    // When asking the coordinator to restart that server (via the seam).
    let reply = coordinator
        .restart(session_id, "unrunnable".to_owned())
        .await;

    // Then the reply is a domain-level ConnectFailed.
    assert!(
        matches!(reply, Err(RestartError::ConnectFailed)),
        "unrunnable command should yield ConnectFailed; got: {reply:?}"
    );
}

/// A server that isn't in the config → `UnknownServer`.
#[rstest::rstest]
#[tokio::test]
async fn restart_one_returns_unknown_server_for_unconfigured_server() {
    // Given a coordinator with one configured server.
    let harness = TestHarness::new().await;
    let (coordinator, _services, _state) =
        spawn_coordinator(&harness, &[("unrunnable", unrunnable_server())]).await;
    let session_id = SessionId::new();

    // When asking to restart a different (unconfigured) server (via the seam).
    let reply = coordinator.restart(session_id, "ghost".to_owned()).await;

    // Then the reply is a domain-level UnknownServer.
    assert!(
        matches!(reply, Err(RestartError::UnknownServer)),
        "unconfigured server should yield UnknownServer; got: {reply:?}"
    );
}

// ---------------------------------------------------------------------------
// Tool-level: execute() failure paths
// ---------------------------------------------------------------------------

/// No coordinator ref (e.g. test seed without one) → immediate failure.
#[rstest::rstest]
#[tokio::test]
async fn execute_fails_when_coordinator_ref_is_none() {
    // Given a context with no coordinator ref, rooted in a test-owned temp dir.
    let dir = jinn_testutil::tempdir();
    let session_id = SessionId::new();
    let ctx = ToolContext {
        turn: fixture_turn(),
        cwd: dir.path.clone(),
        config: jinn_config::testutil::config_layer(""),
        shells: jinn_common::shell::ShellsService::default(),
        timeout: None,
        state: Some(State::new(AppState::default())),
        session_id: Some(session_id),
        remote_port: None,
        app_paths: AppPaths::new_in(&dir.path.as_marked_path()),
        bus: None,
        max_output_lines: None,
        max_output_bytes: None,
        dispatched_at: jiff::Timestamp::now(),
        mcp_coordinator: None,
        canvas_server: None,
        slate_server: None,
        interactive_term: None,
        decision: None,
        task_spawns: None,
        session_store: None,
        trouper_system: None,
        model_name_resolver: None,
    };

    // When executing.
    let result = execute(call("excalimate"), ctx).await;

    // Then the tool fails fast mentioning the coordinator.
    assert!(!result.success, "missing coordinator should fail");
    assert!(
        result.content.contains("coordinator"),
        "error should mention the coordinator; got: {}",
        result.content
    );
}

/// An unknown server routed through the real ask → failure naming the server.
#[rstest::rstest]
#[tokio::test]
async fn execute_returns_failure_for_unknown_server_via_ask() {
    // Given a coordinator with `excalimate` configured and a context wired to it.
    let harness = TestHarness::new().await;
    let (coordinator, _services, _state) =
        spawn_coordinator(&harness, &[("unrunnable", unrunnable_server())]).await;
    let dir = jinn_testutil::tempdir();
    let ctx = ctx_with_coordinator(coordinator, SessionId::new(), &dir.path);

    // When executing with an unconfigured server name.
    let result = execute(call("ghost"), ctx).await;

    // Then the tool fails, naming the unknown server.
    assert!(!result.success, "unknown server should fail");
    assert!(
        result.content.contains("ghost"),
        "error should name the unknown server; got: {}",
        result.content
    );
}

/// A namespaced tool name routes to the real ask (and fails UnknownServer if
/// the server isn't configured) — proves namespace-stripping reaches the ask.
#[rstest::rstest]
#[tokio::test]
async fn execute_strips_namespace_and_routes_to_ask() {
    // Given a coordinator with no `stub` server configured.
    let harness = TestHarness::new().await;
    let (coordinator, _services, _state) = spawn_coordinator(&harness, &[]).await;
    let dir = jinn_testutil::tempdir();
    let ctx = ctx_with_coordinator(coordinator, SessionId::new(), &dir.path);

    // When executing with a namespaced tool name.
    let result = execute(
        ToolCall::new(
            "tc_1".into(),
            "restart_mcp_server".to_owned(),
            "{\"server\": \"mcp__stub__echo\"}".to_owned(),
        ),
        ctx,
    )
    .await;

    // Then the tool fails with UnknownServer for `stub` (namespace stripped).
    assert!(!result.success, "should reach the ask and fail");
    assert!(
        result.content.contains("stub"),
        "error should name the stripped server; got: {}",
        result.content
    );
}

/// Mints a fixture turn identity the way the ledger's mint does — a monotonic
/// per-process counter starting at 1, never zero.
fn fixture_turn() -> jinn_core_types::turn_identity::TurnToken {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(0);
    jinn_core_types::turn_identity::TurnToken::from_counter(SEQ.fetch_add(1, Ordering::Relaxed) + 1)
}
