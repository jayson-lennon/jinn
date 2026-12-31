//! `canvas` built-in tool — serves an HTML artifact as the calling
//! session's canvas and returns the URL the agent relays to the user.
//!
//! Architecture: the tool `ask`s the canvas actor through
//! [`jinn_canvas_msg::CanvasServerHandle`]. The actor records which
//! artifact belongs to the session and arms the directory watcher; the
//! web UI serves the page at `/canvas/<session-id>` on its own listener,
//! with a layer the user annotates — drawn regions with notes, picked
//! elements — and one **Build** sends everything drawn as a user entry
//! in this session. The page's `data-metric` clicks ride the session's
//! next user message back as a `<canvas-metrics>` block. The tool
//! resolves its path against the session's working directory before
//! handing the absolute path over.

use futures::FutureExt as _;
use marked_path::MarkedPathAccess as _;

use crate::tool_paths::resolve_path;
use crate::tool_types::ToolContext;
use crate::tool_types::failed;
use jinn_core_types::tool_types::{ToolCall, ToolDefinition, ToolResult};

use super::BoxedToolFuture;

/// Returns the tool definition for the `canvas` built-in tool.
pub fn definition() -> ToolDefinition {
    ToolDefinition {
        name: "canvas".to_owned(),
        description: "Serve an HTML file to the user as this session's canvas — the page \
            they look at, and the page they point at: draw a region, leave a note, pick an \
            element, then press Build. A Build arrives in this session as a user message \
            carrying each region's position and note and each picked element's markup, as \
            text; rewrite the file from it and save. The page is served on the web UI at \
            /canvas/<session-id>; the result text names the URL to give the user. The \
            bundled libraries serve at /vendor/ on that origin, offline. \
            The served file's directory is the root: every file under it, at any depth, \
            serves at its root-relative path beside the page, so a sibling SVG, data JSON, \
            stylesheet, or texture resolves from a relative src/href/fetch. \
            Do not name files or directories ws, healthz, vendor, applets, canvas, or \
            canvas-static — those are the web UI's own routes. \
            Clicks on elements marked data-metric post back and reach you as a \
            canvas-metrics block on the user's next message. \
            Call this once per page; call it again only to switch to a different file — \
            saving the file (or any file under its directory) hot-reloads the page within \
            a quarter second."
            .to_owned(),
        prompt_snippet: None,
        prompt_guidelines: vec![
            "After serving, put the returned URL in your reply so the user can click it."
                .to_owned(),
            "Build artifacts from the canvas authoring guide in the jinn-usage skill; their /vendor/ paths are served offline on the web UI's origin."
                .to_owned(),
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

/// Parses the tool call's arguments: the one `path` string.
fn parse_args(args_str: &str) -> Result<String, String> {
    if args_str.trim().is_empty() {
        return Err("missing `path` argument: pass the HTML artifact to serve".to_owned());
    }
    let value: serde_json::Value = serde_json::from_str(args_str)
        .map_err(|e| format!("invalid arguments for the canvas tool: {e}"))?;
    value
        .get("path")
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
        .map(str::to_owned)
        .ok_or_else(|| "the canvas tool needs a `path`: the HTML file to serve".to_owned())
}

/// Executes the `canvas` built-in tool.
pub fn execute(call: ToolCall, ctx: ToolContext) -> BoxedToolFuture {
    let tool_call_id = call.id;
    let tool_name = call.name;

    let Some(server) = ctx.canvas_server else {
        return futures::future::ready(failed(
            tool_call_id,
            tool_name,
            "the canvas server is not wired (the canvas slice did not activate; \
             this should not happen in a running jinn)",
        ))
        .boxed();
    };
    let Some(session_id) = ctx.session_id else {
        return futures::future::ready(failed(
            tool_call_id,
            tool_name,
            "the canvas tool needs a calling session to serve the page for; \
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
                    "Serving {} as this session's canvas at {}\n\n\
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
            Err(jinn_canvas_msg::CanvasServeTransportError::Timeout) => failed(
                tool_call_id,
                tool_name,
                "the canvas actor did not answer in time — retry once; \
                 a second timeout means the serving actor is wedged \
                 (**STOP and wait for user instruction**)",
            ),
            Err(jinn_canvas_msg::CanvasServeTransportError::Mailbox) => failed(
                tool_call_id,
                tool_name,
                "the canvas actor is unreachable (mailbox failure) — \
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

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, reason = "test code")]
    use super::*;

    #[rstest::rstest]
    #[test]
    fn parse_args_reads_the_path_argument() {
        // Given a path argument.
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
    fn description_names_the_web_ui_route_and_the_vendor_paths() {
        // Given the tool's definition.
        // When reading the description.
        let d = description();

        // Then the agent learns where the page lives and that the
        // libraries resolve there.
        assert!(d.contains("/canvas/<session-id>"), "{d}");
        assert!(d.contains("/vendor/"), "{d}");
    }

    #[rstest::rstest]
    fn description_names_the_root_rule_and_the_reserved_names() {
        // Given the tool's definition.
        // When reading the description.
        let d = description();

        // Then the agent learns that siblings serve, and which names not to use.
        assert!(d.contains("directory is the root"), "{d}");
        for name in ["ws", "healthz", "vendor", "applets", "canvas"] {
            assert!(d.contains(name), "missing reserved name {name}: {d}");
        }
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

    #[rstest::rstest]
    fn guideline_carries_the_authoring_guide() {
        // Given the tool's definition.
        // When reading the guidelines.
        let guidelines = definition().prompt_guidelines;

        // Then exactly one names the skill's authoring guide.
        let n = guidelines
            .iter()
            .filter(|g| g.contains("canvas authoring guide"))
            .count();
        assert_eq!(n, 1, "appears {n} times in {guidelines:?}");
    }
}
