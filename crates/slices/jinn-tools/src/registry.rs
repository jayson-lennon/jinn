//! Built-in tool registry.
//!
//! Wires each tool module into a list of (definition, execute) pairs
//! for registration by the tool orchestrator at activation.

use crate::tool_types::ToolContext;
use jinn_core_types::tool_types::{ToolCall, ToolDefinition};

use super::{
    BoxedToolFuture, bash, bot_tools, canvas, capabilities, decide, get_time, interactive_term,
    load_bot, read_image, restart_mcp, run_lifecycle, save_plan, session_fetch, session_search,
    skill, slate, spawn_subagent, tell_session,
};

/// A built-in tool entry: its definition paired with its execute function,
/// plus whether the tool manages its own deadline.
///
/// `self_managed_timeout` must be `true` for tools that outlive a dropped
/// future: the dispatcher's outer timeout wrapper *aborts* its inner future
/// on expiry, which for a tool like `spawn_subagent` would orphan the spawned child.
/// A self-managed tool receives the per-call `max_duration_secs` (peeked via
/// `extract_max_duration`) inside its `ToolContext.timeout` instead, and is
/// responsible for enforcing (or ignoring) that budget itself.
///
/// The interactive-terminal tools are the one family that goes further: a
/// program is meant to outlive its calls, so they refuse `max_duration_secs`
/// outright before executing rather than receiving it.
pub type BuiltinToolEntry = (
    ToolDefinition,
    fn(ToolCall, ToolContext) -> BoxedToolFuture,
    bool,
);

/// Returns the built-in tool definitions and their execute functions.
///
/// `default_timeout_secs` is a *seed* only, for the shape of the registry
/// at construction. `bash`'s schema advertises the timeout, and that
/// advertised value is re-resolved from the configuration layer on every
/// publish — see [`BuiltinToolEntry`]'s live definition slot — so a reload
/// changes the schema the model actually sees.
pub fn builtin_tools(default_timeout_secs: u64) -> Vec<BuiltinToolEntry> {
    let mut entries = core_entries(default_timeout_secs);

    // The PowerShell tool is Windows-only: on Linux and macOS the model
    // must not see a tool it cannot run.
    #[cfg(windows)]
    entries.push((
        crate::powershell::definition(default_timeout_secs),
        crate::powershell::execute as fn(ToolCall, ToolContext) -> BoxedToolFuture,
        false,
    ));

    entries.extend(crate::todo_tools::tool_entries());

    entries
}

/// The built-in entries, in registration order.
///
/// Split from [`builtin_tools`] so each function stays under the line
/// budget; the order here is the order the model sees.
fn core_entries(default_timeout_secs: u64) -> Vec<BuiltinToolEntry> {
    let mut entries = file_entries(default_timeout_secs);
    entries.extend(session_entries());
    entries
}

/// The output-facing tools: shell, images, plans, sessions, canvas.
fn file_entries(default_timeout_secs: u64) -> Vec<BuiltinToolEntry> {
    vec![
        (
            get_time::definition(),
            get_time::execute as fn(ToolCall, ToolContext) -> BoxedToolFuture,
            false,
        ),
        (
            decide::definition(),
            decide::execute as fn(ToolCall, ToolContext) -> BoxedToolFuture,
            false,
        ),
        (
            bash::definition(default_timeout_secs),
            bash::execute as fn(ToolCall, ToolContext) -> BoxedToolFuture,
            false,
        ),
        (
            read_image::definition(),
            read_image::execute as fn(ToolCall, ToolContext) -> BoxedToolFuture,
            false,
        ),
        (
            skill::definition(),
            skill::execute as fn(ToolCall, ToolContext) -> BoxedToolFuture,
            false,
        ),
        (
            save_plan::definition(),
            save_plan::execute as fn(ToolCall, ToolContext) -> BoxedToolFuture,
            false,
        ),
        (
            session_search::definition(),
            session_search::execute as fn(ToolCall, ToolContext) -> BoxedToolFuture,
            false,
        ),
        (
            session_fetch::definition(),
            session_fetch::execute as fn(ToolCall, ToolContext) -> BoxedToolFuture,
            false,
        ),
        (
            restart_mcp::definition(),
            restart_mcp::execute as fn(ToolCall, ToolContext) -> BoxedToolFuture,
            false,
        ),
        (
            canvas::definition(),
            canvas::execute as fn(ToolCall, ToolContext) -> BoxedToolFuture,
            false,
        ),
        (
            slate::definition(),
            slate::execute as fn(ToolCall, ToolContext) -> BoxedToolFuture,
            false,
        ),
        (
            interactive_term::definition(),
            interactive_term::execute as fn(ToolCall, ToolContext) -> BoxedToolFuture,
            true,
        ),
    ]
}

/// The session-orchestration tools: capabilities, bot wiring, subagents.
fn session_entries() -> Vec<BuiltinToolEntry> {
    vec![
        (
            capabilities::definition(),
            capabilities::execute as fn(ToolCall, ToolContext) -> BoxedToolFuture,
            false,
        ),
        (
            bot_tools::conclude_definition(),
            bot_tools::conclude_execute as fn(ToolCall, ToolContext) -> BoxedToolFuture,
            false,
        ),
        (
            bot_tools::notify_parent_definition(),
            bot_tools::notify_parent_execute as fn(ToolCall, ToolContext) -> BoxedToolFuture,
            false,
        ),
        (
            spawn_subagent::definition(),
            spawn_subagent::execute as fn(ToolCall, ToolContext) -> BoxedToolFuture,
            // `spawn_subagent` blocks on a child session; the dispatcher's outer
            // timeout would drop its future and orphan the child.
            true,
        ),
        (
            tell_session::definition(),
            tell_session::execute as fn(ToolCall, ToolContext) -> BoxedToolFuture,
            false,
        ),
        (
            load_bot::definition(),
            load_bot::execute as fn(ToolCall, ToolContext) -> BoxedToolFuture,
            false,
        ),
        (
            run_lifecycle::definition(),
            run_lifecycle::execute as fn(ToolCall, ToolContext) -> BoxedToolFuture,
            // The tool awaits the script's completion event; the dispatcher's
            // outer timeout would abort that wait mid-script.
            true,
        ),
    ]
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, reason = "test assertions")]
    use super::builtin_tools;

    #[rstest::rstest]
    #[test]
    fn capabilities_is_registered_exactly_once() {
        // Given the builtin tool list.
        let tools = builtin_tools(30);

        // When collecting the registered tool names.
        let names: Vec<&str> = tools.iter().map(|(d, _, _)| d.name.as_str()).collect();

        // Then the one capability tool is present once, and neither
        // pre-consolidation name resolves.
        assert_eq!(
            names.iter().filter(|n| **n == "capabilities").count(),
            1,
            "capabilities must be registered exactly once; got: {names:?}"
        );
        assert!(
            !names.contains(&"capabilities_query"),
            "the old query name must be gone: {names:?}"
        );
        assert!(
            !names.contains(&"capabilities_apply"),
            "the old apply name must be gone: {names:?}"
        );
    }

    #[cfg(windows)]
    #[rstest::rstest]
    #[test]
    fn the_powershell_tool_is_registered_on_windows() {
        // Given the builtin tool list.
        let tools = builtin_tools(30);

        // When collecting the registered tool names.
        let names: Vec<&str> = tools.iter().map(|(d, _, _)| d.name.as_str()).collect();

        // Then the powershell tool is present.
        assert!(
            names.contains(&"powershell"),
            "the powershell tool must be registered on Windows; got: {names:?}"
        );
    }

    #[cfg(not(windows))]
    #[rstest::rstest]
    #[test]
    fn the_powershell_tool_is_not_registered_off_windows() {
        // Given the builtin tool list.
        let tools = builtin_tools(30);

        // When collecting the registered tool names.
        let names: Vec<&str> = tools.iter().map(|(d, _, _)| d.name.as_str()).collect();

        // Then the powershell tool is absent: the model must not see a
        // tool it cannot run.
        assert!(
            !names.contains(&"powershell"),
            "the powershell tool must not be registered off Windows; got: {names:?}"
        );
    }

    #[rstest::rstest]
    #[test]
    fn the_retired_file_tools_are_not_registered() {
        // Given the builtin tool list.
        let tools = builtin_tools(30);

        // When collecting the registered tool names.
        let names: Vec<&str> = tools.iter().map(|(d, _, _)| d.name.as_str()).collect();

        // Then none of the retired tools is offered: `bash` is the only
        // tool that touches arbitrary files, and the todo surface is the
        // whole-list pair alone.
        for retired in ["read", "write", "edit", "grep", "todo_set_phase"] {
            assert!(
                !names.contains(&retired),
                "{retired} must not be registered; got: {names:?}"
            );
        }
        assert!(names.contains(&"todo_get_list"));
        assert!(names.contains(&"todo_set_list"));
    }

    #[rstest::rstest]
    #[test]
    fn exactly_one_terminal_tool_is_registered() {
        // Given the builtin tool list.
        let tools = builtin_tools(30);

        // When counting the tools whose name carries the PTY interface.
        let terminal: Vec<&str> = tools
            .iter()
            .map(|(d, _, _)| d.name.as_str())
            .filter(|n| n.starts_with("interactive_term"))
            .collect();

        // Then the consolidated tool is the only one — no retired sibling
        // survives under another name.
        assert_eq!(terminal, ["interactive_term"]);
        // And it is registered with the self-managed-deadline flag, so the
        // dispatcher never wraps it and drops the ask future.
        let managed = tools
            .iter()
            .find(|(d, _, _)| d.name == "interactive_term")
            .map(|(_, _, managed)| *managed)
            .expect("interactive_term registered");
        assert!(managed, "interactive_term must manage its own deadline");
    }

    #[rstest::rstest]
    #[test]
    fn restart_mcp_server_is_registered() {
        // Given the builtin tool list.
        let tools = builtin_tools(30);

        // When collecting the registered tool names.
        let names: Vec<&str> = tools.iter().map(|(d, _, _)| d.name.as_str()).collect();

        // Then restart_mcp_server is present alongside the existing builtins.
        assert!(
            names.contains(&"restart_mcp_server"),
            "restart_mcp_server must be registered; got: {names:?}"
        );
        for required in [
            "get_time",
            "decide",
            "bash",
            "read_image",
            "skill",
            "save_plan",
            "session_search",
            "session_fetch",
            "capabilities",
            "tell_session",
            "load_bot",
            "run_lifecycle",
            "spawn_subagent",
            "canvas",
            "slate",
            "interactive_term",
        ] {
            assert!(
                names.contains(&required),
                "existing builtin {required} must still be present; got: {names:?}"
            );
        }
    }
}
