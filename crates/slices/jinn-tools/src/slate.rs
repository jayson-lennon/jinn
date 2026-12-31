//! `slate` built-in tool — serves an existing HTML artifact as the
//! calling session's slate and returns the URL the agent relays to the
//! user.
//!
//! Architecture: the tool `ask`s the slate actor through
//! [`jinn_slate_msg::SlateServerHandle`], the `canvas` precedent. The
//! actor records which artifact belongs to the session and arms the
//! directory watcher; the web UI serves the page at `/slate/<session-id>`
//! on its own listener. The page carries a layer the user annotates —
//! drawn regions with notes, picked elements — and one **Build** sends
//! everything drawn as a user entry in this session. The tool resolves
//! its path against the session's working directory before handing the
//! absolute path over.

use futures::FutureExt as _;
use marked_path::MarkedPathAccess as _;

use crate::tool_paths::resolve_path;
use crate::tool_types::ToolContext;
use crate::tool_types::failed;
use jinn_core_types::tool_types::{ToolCall, ToolDefinition, ToolResult};

use super::BoxedToolFuture;

/// Returns the tool definition for the `slate` built-in tool.
pub fn definition() -> ToolDefinition {
    ToolDefinition {
        name: "slate".to_owned(),
        description: "Serve an existing HTML file to the user as this session's slate — a copy \
            of the page they can point at: draw a region, leave a note, pick an element, then \
            press Build. A Build arrives in this session as a user message carrying each \
            region's position and note and each picked element's markup, as text; rewrite the \
            file from it and save — every save hot-reloads their page within a quarter second. \
            The page is served on the web UI at /slate/<session-id>; the result text names the \
            URL to give the user. The page keeps the same /vendor/ libraries the canvas \
            serves, so a canvas artifact works as a slate unchanged. Call this once per page; \
            call it again only to switch to a different file."
            .to_owned(),
        prompt_snippet: None,
        prompt_guidelines: vec![
            "After serving, put the returned URL in your reply so the user can click it.".to_owned(),
            "A Build is the user's instruction: treat its regions and notes as the change to make, \
             edit the file, and save — do not call this tool again after edits."
                .to_owned(),
        ],
        parameters: serde_json::json!({
            "type": "object",
            "properties": {
                "path": {
                    "type": "string",
                    "description": "Path of the HTML file to serve (relative or absolute). \
                        A relative path resolves against the session's working directory."
                }
            },
            "required": ["path"]
        }),
        server_tool_type: None,
    }
}

/// Executes the `slate` built-in tool.
pub fn execute(call: ToolCall, ctx: ToolContext) -> BoxedToolFuture {
    let tool_call_id = call.id;
    let tool_name = call.name;

    let Some(server) = ctx.slate_server else {
        return futures::future::ready(failed(
            tool_call_id,
            tool_name,
            "the slate server is not wired (the slate slice did not activate; \
             this should not happen in a running jinn)",
        ))
        .boxed();
    };
    let Some(session_id) = ctx.session_id else {
        return futures::future::ready(failed(
            tool_call_id,
            tool_name,
            "the slate tool needs a calling session to serve the page for; \
             none is on the tool context",
        ))
        .boxed();
    };

    let path = match parse_args(&call.arguments) {
        Ok(path) => path,
        Err(message) => {
            return futures::future::ready(failed(tool_call_id, tool_name, &message)).boxed();
        }
    };
    let absolute = resolve_path(&path, &ctx.cwd)
        .as_path()
        .to_string_lossy()
        .into_owned();

    async move {
        // The actor answers every command it receives; a transport error
        // here means the round trip never completed, and the sentence
        // names that (the domain refusals — missing file, no web UI —
        // arrive as `ok: false` outcomes).
        match server.serve(session_id, absolute).await {
            Ok(outcome) if outcome.ok => ToolResult {
                content: format!(
                    "Serving {} as this session's slate at {}\n\n\
                     Put the URL in your reply so the user can click it. \
                     When they press Build, their regions and notes arrive here as a user \
                     message; edit the file and save — the page reloads on its own, so do not \
                     call this tool again after edits.",
                    outcome.artifact, outcome.url
                ),
                success: true,
                ..failed_shaped(tool_call_id, tool_name)
            },
            Ok(outcome) => failed(tool_call_id, tool_name, &outcome.error),
            Err(jinn_slate_msg::SlateServeTransportError::Timeout) => failed(
                tool_call_id,
                tool_name,
                "the slate actor did not answer in time — retry once; \
                 a second timeout means the serving actor is wedged \
                 (**STOP and wait for user instruction**)",
            ),
            Err(jinn_slate_msg::SlateServeTransportError::Mailbox) => failed(
                tool_call_id,
                tool_name,
                "the slate actor is unreachable (mailbox failure) — \
                 **STOP and wait for user instruction**",
            ),
        }
    }
    .boxed()
}

/// The neutral `ToolResult` skeleton the success arm fills in: the
/// idiom's shape comes from the failure helper, minus its failure
/// semantics.
fn failed_shaped(tool_call_id: jinn_core_types::ToolCallId, name: String) -> ToolResult {
    ToolResult {
        tool_call_id,
        name,
        content: String::new(),
        success: true,
        full_content: None,
        truncation: None,
        pin_position: None,
        attachments: Vec::new(),
    }
}

/// Why slate arguments could not be resolved.
///
/// The message is the tool-result prose, worded to name the fix.
fn parse_args(args_str: &str) -> Result<String, String> {
    if args_str.trim().is_empty() {
        return Err("missing `path` argument: pass the HTML file to serve".to_owned());
    }
    let value: serde_json::Value =
        serde_json::from_str(args_str).map_err(|e| format!("invalid arguments: {e}"))?;
    value
        .get("path")
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| "`path` argument must be a string naming the HTML file".to_owned())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, reason = "test assertions need expect")]

    use super::parse_args;

    #[rstest::rstest]
    #[test]
    fn parse_args_reads_the_path_argument() {
        // Given the tool's argument JSON.
        // When parsing.
        let path = parse_args(r#"{"path": "app.html"}"#).expect("parses");

        // Then the path comes back.
        assert_eq!(path, "app.html");
    }

    #[rstest::rstest]
    #[test]
    fn parse_args_rejects_a_missing_path_with_the_fix() {
        // Given an arguments object without `path`.
        // When parsing.
        let error = parse_args(r#"{"file": "app.html"}"#).expect_err("refused");

        // Then the message names the argument and the fix.
        assert!(error.contains("`path`"), "{error}");
    }

    #[rstest::rstest]
    #[test]
    fn parse_args_rejects_empty_arguments_by_name() {
        // Given no arguments at all.
        // When parsing.
        let error = parse_args("").expect_err("refused");

        // Then the message names `path`.
        assert!(error.contains("`path`"), "{error}");
    }

    #[rstest::rstest]
    #[test]
    fn parse_args_rejects_malformed_json() {
        // Given malformed JSON.
        // When parsing.
        let error = parse_args("{nope").expect_err("refused");

        // Then the message names the parse failure.
        assert!(error.contains("invalid arguments"), "{error}");
    }
}

#[cfg(test)]
mod guidance_tests {
    #![allow(clippy::expect_used, reason = "test code")]
    use super::*;

    fn description() -> String {
        definition().description
    }

    #[rstest::rstest]
    fn description_tells_the_agent_a_build_arrives_as_a_user_message() {
        // Given the tool's definition.
        // When reading the description.
        let d = description();

        // Then the agent learns what a Build is and where it lands.
        assert!(d.contains("Build"), "{d}");
        assert!(d.contains("user message"), "{d}");
    }

    #[rstest::rstest]
    fn description_keeps_the_same_vendor_paths_as_canvas() {
        // Given the tool's definition.
        // When reading the description.
        let d = description();

        // Then the agent learns a canvas artifact works unchanged.
        assert!(d.contains("/vendor/"), "{d}");
    }

    #[rstest::rstest]
    fn guideline_tells_the_agent_to_edit_and_save_not_re_serve() {
        // Given the tool's definition.
        // When reading the guidelines.
        let guidelines = definition().prompt_guidelines;

        // Then exactly one carries the edit-and-save rule.
        let n = guidelines
            .iter()
            .filter(|g| g.contains("do not call this tool again"))
            .count();
        assert_eq!(n, 1, "appears {n} times in {guidelines:?}");
    }
}
