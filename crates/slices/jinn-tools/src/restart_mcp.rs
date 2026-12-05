//! `restart_mcp_server` built-in tool — lets an LLM restart a dead MCP server
//! by name (or by stripping a `mcp__<server>__<tool>` namespace) and learn
//! whether the restart succeeded before retrying the original tool call.
//!
//! Architecture: this tool `ask`s the `McpCoordinatorActor` directly
//! (request/reply). The coordinator's `restart_one` kills the old actor,
//! spawns a fresh one, awaits its `on_start`, and queries its `ConnectionState`
//! to report success/failure deterministically. No bus eavesdropping, no
//! event-ordering race. The coordinator owns the timeout (60s); this tool just
//! awaits the reply.

use std::time::Duration;

use futures::FutureExt;

use crate::tool_types::ToolContext;
use crate::tool_types::failed;
use jinn_core_types::ToolCallId;
use jinn_core_types::tool_types::{ToolCall, ToolDefinition, ToolResult};
use jinn_mcp_msg::RestartError;

use super::BoxedToolFuture;
use jinn_preferences_config::schemas::mcp::McpServersConfig;

/// Defensive outer bound on the `ask`. The coordinator's own `restart_one`
/// already bounds at 60s; this catches a coordinator that never replies
/// (e.g. it died) so the tool loop can't hang forever. Generously above the
/// coordinator's bound to avoid racing it.
// Outer bound surfaced in the timeout error text; the actual bound lives
// in the handle impl (jinn-mcp-slice) with the same duration.
const ASK_TIMEOUT: Duration = Duration::from_secs(75);

/// Returns the tool definition for the `restart_mcp_server` built-in tool.
pub fn definition() -> ToolDefinition {
    ToolDefinition {
        name: "restart_mcp_server".to_owned(),
        description:
            "Restart an MCP server and wait until it has finished restarting (up to 60s for \
            slow-boot servers), then return whether it is back online. Takes the server's name \
            (e.g. `excalimate`); a full `mcp__<server>__<tool>` tool name is also accepted and \
            silently resolved."
                .to_owned(),
        prompt_snippet: None,
        prompt_guidelines: vec![
            "Call this when an `mcp__<server>__*` tool call fails — the server has likely died."
                .to_owned(),
            "After a successful restart, retry the original tool call.".to_owned(),
            "If this tool reports failure, STOP and wait for user instruction — do not retry."
                .to_owned(),
        ],
        parameters: serde_json::json!({
            "type": "object",
            "properties": {
                "server": {
                    "type": "string",
                    "description": "The MCP server to restart, by name (e.g. `excalimate`), \
                        or the failing `mcp__<server>__<tool>` tool name (the namespace is stripped)."
                }
            },
            "required": ["server"]
        }),
        server_tool_type: None,
    }
}

/// Executes the `restart_mcp_server` built-in tool.
pub fn execute(call: ToolCall, ctx: ToolContext) -> BoxedToolFuture {
    let tool_call_id = call.id;
    let tool_name = call.name;
    let args_str = call.arguments;

    // Resolve prerequisites up front; surface clear failures.
    let Some(coordinator) = ctx.mcp_coordinator else {
        return futures::future::ready(failed(
            tool_call_id,
            tool_name,
            "MCP coordinator is unavailable (this should only happen in tests)",
        ))
        .boxed();
    };
    if ctx.state.is_none() {
        return failure_future(&tool_call_id, &tool_name, "no application state available");
    }
    let Some(session_id) = ctx.session_id else {
        return failure_future(&tool_call_id, &tool_name, "no active session");
    };

    let server = match parse_args(&args_str, &ctx.config) {
        Ok(server) => server,
        Err(msg) => return failure_future(&tool_call_id, &tool_name, &msg.to_string()),
    };

    async move {
        //
        // the reply is a JSON-friendly success/error pair: awaiting
        // yields the decoded outcome, where the error side carries our
        // domain error variants. The handle bounds the ask internally:
        // Timeout/Mailbox surface as domain errors.
        match coordinator.restart(session_id.clone(), server.clone()).await {
            // Outer timeout: coordinator never replied.
            Err(RestartError::Timeout) => {
                return failed(
                    tool_call_id,
                    tool_name,
                    format!(
                        "MCP restart timed out after {ASK_TIMEOUT:?} with no reply from the coordinator. \
                         **STOP and wait for user instruction.**"
                    ),
                );
            }
            // Delivery failure (actor stopped / mailbox full / ask timeout).
            Err(RestartError::Mailbox) => {
                return failed(
                    tool_call_id,
                    tool_name,
                    "MCP coordinator is unreachable (mailbox failure). \
                     **STOP and wait for user instruction.**",
                );
            }
            // Domain-level failure from the coordinator's restart_one.
            Err(domain_err) => {
                return domain_failure_result(&tool_call_id, &tool_name, &server, &domain_err);
            }
            // Success: server reconnected.
            Ok(()) => {}
        }

        ToolResult {
            tool_call_id,
            name: tool_name,
            content: format!(
                "MCP server `{server}` restarted successfully and is back online. \
                 MCP tools are available again — retry your original tool call."
            ),
            success: true,
            full_content: None,
            truncation: None,
            pin_position: None,
            attachments: Vec::new(),
        }
    }
    .boxed()
}

// ---------------------------------------------------------------------------
// Server-name resolution + arg parsing
// ---------------------------------------------------------------------------

/// Why restart arguments could not be resolved to a configured server.
///
/// The call boundary renders the message into tool-result prose; a `Report`'s
/// `Display` prints only the outermost context, so each variant's message
/// stands alone.
#[derive(Debug, wherror::Error)]
pub enum RestartArgsError {
    /// The call named no `server` argument.
    #[error("missing `server` argument")]
    MissingServer,
    /// The call's JSON arguments were malformed.
    #[error("invalid arguments: {detail}")]
    InvalidArguments {
        /// The parser's complaint.
        detail: String,
    },
    /// The `server` argument was not a string.
    #[error("`server` argument must be a string")]
    ServerNotAString,
    /// The named server is not in the configuration.
    #[error("unknown MCP server `{input}`")]
    UnknownServer {
        /// The refused name.
        input: String,
    },
}

/// Accepts either a bare server name (`excalimate`) or a full
/// `mcp__<server>__<tool>` tool name (the namespace is stripped silently).
///
/// # Errors
///
/// Returns [`RestartArgsError`] on missing/invalid args or an unknown server.
fn parse_args(
    args_str: &str,
    config: &jinn_config::ConfigLayer,
) -> Result<String, error_stack::Report<RestartArgsError>> {
    let value: serde_json::Value = if args_str.trim().is_empty() {
        return Err(RestartArgsError::MissingServer.into());
    } else {
        serde_json::from_str(args_str).map_err(|e| RestartArgsError::InvalidArguments {
            detail: e.to_string(),
        })?
    };
    let Some(input) = value.get("server").and_then(serde_json::Value::as_str) else {
        return Err(RestartArgsError::ServerNotAString.into());
    };
    let configured = configured_server_names(config);
    resolve_server(input, &configured).ok_or_else(|| {
        RestartArgsError::UnknownServer {
            input: input.to_owned(),
        }
        .into()
    })
}

/// Reads the configured server names from application state.
fn configured_server_names(config: &jinn_config::ConfigLayer) -> Vec<String> {
    config
        .get::<McpServersConfig>()
        .unwrap_or_default()
        .keys()
        .cloned()
        .collect()
}

/// Resolves a raw input to a configured server name.
///
/// - Exact match against `configured` → that name.
/// - `mcp__<X>__<rest>` form where `X` is configured → `X`.
/// - Otherwise `None`.
fn resolve_server(input: &str, configured: &[String]) -> Option<String> {
    // Exact match.
    if let Some(found) = configured.iter().find(|c| c.as_str() == input) {
        return Some(found.clone());
    }
    // Namespace-stripped form: mcp__<server>__<tool>.
    if let Some(rest) = input.strip_prefix("mcp__")
        && let Some((server, _tool)) = rest.split_once("__")
        && configured.iter().any(|c| c == server)
    {
        return Some(server.to_owned());
    }
    None
}

// ---------------------------------------------------------------------------
// Result helpers
// ---------------------------------------------------------------------------

fn failure_future(call_id: &ToolCallId, name: &str, message: &str) -> BoxedToolFuture {
    futures::future::ready(failed(call_id.clone(), name, message)).boxed()
}

/// Maps a domain-level `RestartError` from the coordinator into a failure
/// result carrying the STOP-and-wait instruction.
fn domain_failure_result(
    call_id: &ToolCallId,
    name: &str,
    server: &str,
    err: &RestartError,
) -> ToolResult {
    let content = match err {
        RestartError::UnknownServer => format!("unknown MCP server `{server}`"),
        RestartError::ConnectFailed => format!(
            "MCP server `{server}` failed to restart — it is dead. \
             **STOP and wait for user instruction.** Do not retry; the user \
             should check the server config in the inspector (`<leader>sM`)."
        ),
        RestartError::Timeout => format!(
            "MCP server `{server}` did not finish starting within 60s — it is likely a \
             slow-to-boot server that hasn't come up yet. \
             **STOP and wait for user instruction.** The user can check its status in the \
             inspector (`<leader>sM`) and retry once it shows `running`."
        ),
        RestartError::Mailbox => "the restarted MCP actor stopped mid-restart (mailbox failure). \
             **STOP and wait for user instruction.**"
            .to_owned(),
    };
    failed(call_id.clone(), name, &content)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn configured() -> Vec<String> {
        vec!["excalimate".to_owned(), "context7".to_owned()]
    }

    /// A layer whose `[mcp]` section declares the servers these tests
    /// resolve and parse against — the document `parse_args` now reads
    /// instead of a state snapshot.
    fn configured_layer() -> jinn_config::ConfigLayer {
        jinn_config::testutil::config_layer(
            "[mcp.excalimate]\ncommand = \"npx\"\n[mcp.context7]\ncommand = \"npx\"\n",
        )
    }

    #[rstest::rstest]
    #[test]
    fn resolve_server_exact_match_returns_name() {
        // Given a configured server list and a bare server name.
        // When resolving.
        let resolved = resolve_server("excalimate", &configured());

        // Then the bare name is returned.
        assert_eq!(resolved.as_deref(), Some("excalimate"));
    }

    #[rstest::rstest]
    #[test]
    fn resolve_server_strips_mcp_namespace() {
        // Given a configured server list and a full mcp__ namespaced tool name.
        // When resolving.
        let resolved = resolve_server("mcp__excalimate__create_scene", &configured());

        // Then the server name is extracted from the namespace.
        assert_eq!(resolved.as_deref(), Some("excalimate"));
    }

    #[rstest::rstest]
    #[test]
    fn resolve_server_returns_none_for_unknown_server() {
        // Given a name that is not configured.
        // When resolving.
        let resolved = resolve_server("nonexistent", &configured());

        // Then it returns None.
        assert!(resolved.is_none());
    }

    #[rstest::rstest]
    #[test]
    fn resolve_server_returns_none_for_unknown_namespace() {
        // Given a namespaced tool whose server is not configured.
        // When resolving.
        let resolved = resolve_server("mcp__unknown__tool", &configured());

        // Then it returns None.
        assert!(resolved.is_none());
    }

    #[rstest::rstest]
    #[test]
    fn parse_args_rejects_missing_server_argument() {
        // Given a document with configured servers but no server arg.
        // When parsing empty args.
        let result = parse_args("", &configured_layer());

        // Then it errors with a clear message.
        assert!(result.is_err());
        assert!(
            result.unwrap_err().to_string().contains("server"),
            "error should mention server"
        );
    }

    #[rstest::rstest]
    #[test]
    fn parse_args_rejects_non_string_server() {
        // Given a document with configured servers and a numeric server arg.
        // When parsing args with a non-string server.
        let result = parse_args(r#"{"server": 42}"#, &configured_layer());

        // Then it errors.
        assert!(result.is_err());
    }

    #[rstest::rstest]
    #[test]
    fn parse_args_rejects_unknown_server() {
        // Given a document whose configured names exclude the argument.
        // When parsing args with an unknown server.
        let result = parse_args(r#"{"server": "ghost"}"#, &configured_layer());

        // Then it errors with the server name in the message.
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("ghost"));
    }

    #[rstest::rstest]
    #[test]
    fn guidelines_teach_when_to_call_and_to_stop() {
        // Given the tool definition.
        // When reading its guidelines.
        let def = definition();

        // Then they teach when to call and include the STOP instruction.
        let text = def.prompt_guidelines.join(" ");
        assert!(
            text.contains("mcp__"),
            "should teach the model to call on mcp tool failure: {text}"
        );
        assert!(
            text.contains("STOP"),
            "should include the STOP-and-wait instruction: {text}"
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
        // Then none of the workflow rules live there.
        let d = description();
        for rule in ["Call this when", "retry the original", "STOP and wait"] {
            assert!(!d.contains(rule), "description still carries {rule:?}: {d}");
        }
    }

    #[rstest::rstest]
    #[case("tool call fails — the server has likely died")]
    #[case("retry the original tool call")]
    #[case("STOP and wait for user instruction — do not retry")]
    fn guidelines_hold_the_workflow(#[case] rule: &str) {
        // Given the tool's definition.
        // When reading the guidelines.
        // Then each workflow rule appears exactly once.
        let n = guidelines().iter().filter(|g| g.contains(rule)).count();
        assert_eq!(n, 1, "{rule:?} appears {n} times in {:?}", guidelines());
    }
}
