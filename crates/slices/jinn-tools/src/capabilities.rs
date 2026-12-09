//! `capabilities` — the agent's handle on its own session's tools, skills,
//! and MCP servers.
//!
//! The pickers write the same three pieces of session state (`tool_filter`,
//! `skill_filter`, `enabled_mcp_servers`) from the keyboard side; this tool
//! is the agent-side counterpart, and it is one tool with two actions.
//! `action: "list"` composes the session's complete on/off buffer — one entry
//! per tool, skill, and MCP server, as this session's state reads at call
//! time. `action: "apply"` accepts that whole buffer back with a state on
//! every entry, validating it against the same composition before touching
//! anything.
//!
//! The buffer is the atomicity device: an apply that misses an entry, or
//! names one the session no longer has, is rejected in full before the first
//! write, with the current buffer in the rejection so the caller can re-echo
//! it. A successful apply commits through the same `ChatSessionState` setters
//! the pickers use and publishes the same two messages the picker paths
//! publish (`McpEnablementChanged` to the coordinator, `PersistSession` to
//! the store) — there is no second writer path here.

use std::collections::BTreeSet;

use error_stack::Report;
use jinn_core_types::NameFilter;
use jinn_core_types::tool_types::{ToolCall, ToolDefinition, ToolResult};
use jinn_mcp_msg::McpEnablementChanged;
use jinn_preferences_config::schemas::mcp::McpServersConfig;
use jinn_session_store_msg::PersistSession;

use super::BoxedToolFuture;
use crate::tool_types::{ToolContext, failed};

/// Why a capabilities call could not run.
///
/// The call boundary renders the message into tool-result prose; a `Report`'s
/// `Display` prints only the outermost context, so each variant's message
/// stands alone.
#[derive(Debug, wherror::Error)]
pub enum CapabilitiesError {
    /// The call's JSON arguments were malformed.
    #[error("invalid arguments: {detail}")]
    InvalidArguments {
        /// The parser's complaint.
        detail: String,
    },
    /// The arguments were not a JSON object.
    #[error("arguments must be a JSON object")]
    NotAnObject,
    /// The mask omitted one of the three buffer sections.
    #[error("missing `{section}` section")]
    MissingSection {
        /// The missing section's wire token.
        section: &'static str,
    },
    /// A buffer entry's state was not a boolean.
    #[error("`{name}` state must be true or false")]
    InvalidState {
        /// The offending entry's name.
        name: String,
    },
    /// The apply named no `capabilities` argument.
    #[error("nothing to apply: the `capabilities` argument is missing")]
    MissingCapabilities,
    /// The call named no `action`.
    #[error("missing `action`: expected `list` or `apply`")]
    MissingAction,
    /// The call named an action other than `list` or `apply`.
    #[error("unknown action \"{action}\": expected `list` or `apply`")]
    UnknownAction {
        /// The refused action.
        action: String,
    },
    /// The mask named an entry the current buffer does not carry.
    #[error(
        "unknown or stale {kind} `{name}`: call `capabilities` with \
             `action: \"list\"` and echo its whole buffer back with states flipped"
    )]
    UnknownEntry {
        /// The entry's kind token.
        kind: &'static str,
        /// The refused name.
        name: String,
    },
    /// The mask's entry count differed from the current buffer's.
    #[error(
        "mask has {mask_len} {mask_plural} but this session has {current_len}: the mask \
             must cover every entry `capabilities` with `action: \"list\"` returns, \
             changed or not"
    )]
    EntryCountMismatch {
        /// Entries in the submitted mask.
        mask_len: usize,
        /// "y" when one, "ies" otherwise.
        mask_plural: &'static str,
        /// Entries in the current buffer.
        current_len: usize,
    },
}

/// The kind of capability a buffer entry describes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CapabilityKind {
    /// A tool: a global built-in or this session's `mcp__<server>__<tool>`.
    Tool,
    /// A discovered skill.
    Skill,
    /// A configured MCP server.
    McpServer,
}

impl CapabilityKind {
    /// The wire token naming this kind in the buffer.
    fn as_str(self) -> &'static str {
        match self {
            CapabilityKind::Tool => "tool",
            CapabilityKind::Skill => "skill",
            CapabilityKind::McpServer => "mcp_server",
        }
    }
}

/// One capability in the on/off buffer: its name, kind, and current state.
#[derive(Debug, Clone, PartialEq, Eq)]
struct CapabilityEntry {
    kind: CapabilityKind,
    name: String,
    enabled: bool,
}

/// The session's complete capability buffer: every tool, skill, and MCP
/// server this session has, each with its current on/off state.
///
/// Ordering is deterministic (tools, then skills, then servers, each sorted)
/// so a query's output is stable and an apply's validation is exact-match.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
struct CapabilityBuffer {
    entries: Vec<CapabilityEntry>,
}

impl CapabilityBuffer {
    /// Renders the buffer as the JSON the model exchanges:
    /// `{"tools": {...}, "skills": {...}, "mcp_servers": {...}}` with
    /// `true` = enabled and `false` = off.
    fn to_json(&self) -> serde_json::Value {
        let mut tools = serde_json::Map::new();
        let mut skills = serde_json::Map::new();
        let mut servers = serde_json::Map::new();
        for entry in &self.entries {
            let map = match entry.kind {
                CapabilityKind::Tool => &mut tools,
                CapabilityKind::Skill => &mut skills,
                CapabilityKind::McpServer => &mut servers,
            };
            map.insert(entry.name.clone(), serde_json::Value::Bool(entry.enabled));
        }
        serde_json::json!({
            "tools": tools,
            "skills": skills,
            "mcp_servers": servers,
        })
    }

    /// Parses a buffer back from its JSON form, preserving entry order.
    ///
    /// `serde_json::Map` is a `BTreeMap` under the `preserve_order = false`
    /// default, so each family's names arrive sorted; the family order below
    /// is the one `to_json` writes.
    ///
    /// # Errors
    ///
    /// Returns an error when a declared capability family's section is
    /// absent or malformed.
    fn from_json(value: &serde_json::Value) -> Result<Self, Report<CapabilitiesError>> {
        let mut entries = Vec::new();
        let mut push_all = |kind: CapabilityKind,
                            map: Option<&serde_json::Map<String, serde_json::Value>>|
         -> Result<(), Report<CapabilitiesError>> {
            let Some(map) = map else {
                return Err(CapabilitiesError::MissingSection {
                    section: match kind {
                        CapabilityKind::Tool => "tools",
                        CapabilityKind::Skill => "skills",
                        CapabilityKind::McpServer => "mcp_servers",
                    },
                }
                .into());
            };
            for (name, state) in map {
                let Some(enabled) = state.as_bool() else {
                    return Err(CapabilitiesError::InvalidState { name: name.clone() }.into());
                };
                entries.push(CapabilityEntry {
                    kind,
                    name: name.clone(),
                    enabled,
                });
            }
            Ok(())
        };
        let obj = value.as_object().ok_or(CapabilitiesError::NotAnObject)?;
        push_all(
            CapabilityKind::Tool,
            obj.get("tools").and_then(|v| v.as_object()),
        )?;
        push_all(
            CapabilityKind::Skill,
            obj.get("skills").and_then(|v| v.as_object()),
        )?;
        push_all(
            CapabilityKind::McpServer,
            obj.get("mcp_servers").and_then(|v| v.as_object()),
        )?;
        Ok(Self { entries })
    }
}

/// Returns the definition for the `capabilities` built-in tool.
///
/// One tool with an explicit `action`: `list` reads the session's buffer,
/// `apply` writes it back. A tool schema cannot conditionally require a
/// field, so `capabilities` is optional here and required by the execution
/// path when `action` is `apply`.
pub fn definition() -> ToolDefinition {
    ToolDefinition {
        name: "capabilities".to_owned(),
        description: "List or set this session's tools, skills, and MCP servers. \
            `action: \"list\"` returns the complete buffer as JSON: {\"tools\": {name: \
            bool}, \"skills\": {name: bool}, \"mcp_servers\": {name: bool}}, one entry \
            per registered tool, discovered skill, and configured MCP server, with true \
            = available and false = withheld. `action: \"apply\"` takes that exact \
            buffer under `capabilities` with a state on every entry and commits it in \
            one atomic step — a mask missing any entry, or naming an unknown one, is \
            rejected whole with the current buffer attached, and nothing changes. Off \
            tools and skills are withheld from the prompt; off MCP servers are \
            disconnected. The change persists with the session."
            .to_owned(),
        prompt_snippet: None,
        prompt_guidelines: vec![
            "Call `capabilities` with `action: \"list\"` before `action: \"apply\"`: build the new mask by taking that exact buffer and flipping states, then pass the WHOLE buffer (every entry, changed or not) under `capabilities` with `action: \"apply\"`.".to_owned(),
        ],
        parameters: serde_json::json!({
            "type": "object",
            "properties": {
                "action": {
                    "type": "string",
                    "enum": ["list", "apply"],
                    "description": "Which half to run: list reads the session's buffer; apply writes the whole buffer given under `capabilities`."
                },
                "capabilities": {
                    "type": "object",
                    "description": "Apply only. The complete buffer from `action: \"list\"` with each entry's state set: {\"tools\": {name: bool}, \"skills\": {name: bool}, \"mcp_servers\": {name: bool}}. Every entry must be present. Ignored by list.",
                    "properties": {
                        "tools": {"type": "object", "additionalProperties": {"type": "boolean"}},
                        "skills": {"type": "object", "additionalProperties": {"type": "boolean"}},
                        "mcp_servers": {"type": "object", "additionalProperties": {"type": "boolean"}}
                    },
                    "required": ["tools", "skills", "mcp_servers"]
                }
            },
            "required": ["action"]
        }),
        server_tool_type: None,
    }
}

/// Executes the `capabilities` built-in tool.
///
/// The action is resolved before any work: a missing or unrecognized action
/// is refused with a message naming `list` and `apply`, and commits nothing.
pub fn execute(call: ToolCall, ctx: ToolContext) -> BoxedToolFuture {
    Box::pin(async move {
        let args: serde_json::Value = match serde_json::from_str(&call.arguments) {
            Ok(value) => value,
            Err(error) => {
                return failed(
                    call.id.clone(),
                    &call.name,
                    CapabilitiesError::InvalidArguments {
                        detail: error.to_string(),
                    }
                    .to_string(),
                );
            }
        };
        let Some(object) = args.as_object() else {
            return failed(
                call.id.clone(),
                &call.name,
                CapabilitiesError::NotAnObject.to_string(),
            );
        };
        let Some(action) = object.get("action").and_then(|v| v.as_str()) else {
            return failed(
                call.id.clone(),
                &call.name,
                CapabilitiesError::MissingAction.to_string(),
            );
        };
        match action {
            "list" => list(call, &ctx),
            "apply" => apply(call, ctx, object).await,
            other => failed(
                call.id.clone(),
                &call.name,
                CapabilitiesError::UnknownAction {
                    action: other.to_owned(),
                }
                .to_string(),
            ),
        }
    })
}

/// The `list` action: composes the session's buffer and returns it as JSON.
fn list(call: ToolCall, ctx: &ToolContext) -> ToolResult {
    // Session state is what every family reads from; without it there is
    // nothing to report.
    let Some(session_id) = ctx.session_id.clone() else {
        return failed(call.id.clone(), &call.name, "no active session");
    };
    let Some(state) = ctx.state.clone() else {
        return failed(
            call.id.clone(),
            &call.name,
            "no application state available",
        );
    };

    let buffer = {
        let guard = state.read();
        let Some(session) = guard.session.get(&session_id) else {
            return failed(call.id.clone(), &call.name, "session not found");
        };
        compose_buffer(&guard, session, &ctx.config)
    };

    ToolResult {
        tool_call_id: call.id,
        name: call.name,
        content: buffer.to_json().to_string(),
        success: true,
        full_content: None,
        truncation: None,
        pin_position: None,
        attachments: Vec::new(),
    }
}

/// The `apply` action: validates the whole mask, then commits it atomically.
async fn apply(
    call: ToolCall,
    ctx: ToolContext,
    object: &serde_json::Map<String, serde_json::Value>,
) -> ToolResult {
    let (Some(session_id), Some(state), Some(bus)) =
        (ctx.session_id.clone(), ctx.state.clone(), ctx.bus.clone())
    else {
        return failed(
            call.id.clone(),
            &call.name,
            "applying capabilities requires session state and the bus \
             (unavailable in this context)",
        );
    };

    // Parse and validate the whole mask before the first write: a rejected
    // apply must leave every field and message untouched.
    let mask = match parse_mask(object) {
        Ok(mask) => mask,
        Err(msg) => return failed(call.id.clone(), &call.name, msg.to_string()),
    };

    let (off_tools, off_skills, enabled_servers) = {
        let guard = state.read();
        let Some(session) = guard.session.get(&session_id) else {
            return failed(call.id.clone(), &call.name, "session not found");
        };
        let current = compose_buffer(&guard, session, &ctx.config);
        if let Err(msg) = validate_mask(&mask, &current) {
            // The rejection carries the current buffer so the caller can
            // re-echo it instead of making a second list call.
            return failed(
                call.id.clone(),
                &call.name,
                format!("{} Current buffer: {}", msg, current.to_json()),
            );
        }
        let off_tools = off_names(&mask, CapabilityKind::Tool);
        let off_skills = off_names(&mask, CapabilityKind::Skill);
        let enabled_servers = on_names(&mask, CapabilityKind::McpServer);
        (off_tools, off_skills, enabled_servers)
    };

    // Validation passed — commit through the same setters the pickers
    // use. A session holding an allow-mode filter is demoted by design:
    // the mask is a blocklist over everything this session has, and
    // committing it as a deny filter is what the mask describes.
    {
        let mut guard = state.write();
        let Some(session) = guard.session.get_mut(&session_id) else {
            return failed(
                call.id.clone(),
                &call.name,
                "session disappeared during apply",
            );
        };
        session.set_tool_filter(Some(NameFilter::deny(off_tools.clone())));
        session.set_skill_filter(Some(NameFilter::deny(off_skills.clone())));
        session.set_enabled_mcp_servers(enabled_servers.clone());
    }

    // Both publishes go out on every success, even when a family is
    // unchanged: the coordinator diffs the desired set, and persist is
    // cheap.
    bus.publish(McpEnablementChanged {
        session_id: session_id.clone(),
        enabled: enabled_servers,
    })
    .await;
    bus.publish(PersistSession { session_id }).await;

    ToolResult {
        tool_call_id: call.id,
        name: call.name,
        content: format!(
            "Capabilities applied: {} tool(s) off, {} skill(s) off, {} MCP server(s) \
             enabled. Tools and skills are withheld from the next prompt; MCP server \
             connections are being reconciled; the change persists with this session.",
            off_tools.len(),
            off_skills.len(),
            mask.servers_on_count(),
        ),
        success: true,
        full_content: None,
        truncation: None,
        pin_position: None,
        attachments: Vec::new(),
    }
}

// ---------------------------------------------------------------------------
// Buffer composition (the one source of truth both actions read)
// ---------------------------------------------------------------------------

/// Composes the session's capability buffer: one entry per tool (from the
/// session-merged registry cell), per discovered skill, and per configured
/// MCP server, with state read from the session's own filters and set.
///
/// Tools read `is_tool_enabled` and skills read `is_skill_enabled` — the same
/// predicates the prompt assembler and the gates use — so an allow-mode
/// session's withheld names report as off without this module re-deriving
/// filter semantics. Server state reads only `enabled_mcp_servers` (the
/// coordinator seeds it); config presence never invents an entry or flips a
/// state.
fn compose_buffer(
    app: &jinn_kernel::common::app_state::AppState,
    session: &jinn_session_state::ChatSessionState,
    config: &jinn_config::ConfigLayer,
) -> CapabilityBuffer {
    let mut entries = Vec::new();

    let tool_defs = app
        .tool_registry()
        .map_or_default(|cell| cell.read().tools_for_session(session.session_id()));
    for def in &tool_defs {
        entries.push(CapabilityEntry {
            kind: CapabilityKind::Tool,
            enabled: session.is_tool_enabled(&def.name),
            name: def.name.clone(),
        });
    }

    for skill in session.discovered_skills() {
        entries.push(CapabilityEntry {
            kind: CapabilityKind::Skill,
            enabled: session.is_skill_enabled(&skill.name),
            name: skill.name.clone(),
        });
    }

    for server in configured_server_names(config) {
        entries.push(CapabilityEntry {
            kind: CapabilityKind::McpServer,
            enabled: session.is_mcp_server_enabled(&server),
            name: server,
        });
    }

    CapabilityBuffer { entries }
}

/// The configured MCP server names, from the config layer (the same read the
/// MCP picker uses for its catalog).
fn configured_server_names(config: &jinn_config::ConfigLayer) -> Vec<String> {
    config
        .get::<McpServersConfig>()
        .unwrap_or_default()
        .keys()
        .cloned()
        .collect()
}

// ---------------------------------------------------------------------------
// Mask validation + commit extraction
// ---------------------------------------------------------------------------

/// Parses the apply arguments' `capabilities` argument into a
/// `CapabilityBuffer` mask.
fn parse_mask(
    object: &serde_json::Map<String, serde_json::Value>,
) -> Result<CapabilityBuffer, Report<CapabilitiesError>> {
    let capabilities = object
        .get("capabilities")
        .ok_or(CapabilitiesError::MissingCapabilities)?;
    CapabilityBuffer::from_json(capabilities)
}

/// Validates the mask against the current buffer: exact same entry set, names
/// matched exactly per family. One mismatch rejects the whole apply.
fn validate_mask(
    mask: &CapabilityBuffer,
    current: &CapabilityBuffer,
) -> Result<(), Report<CapabilitiesError>> {
    for entry in &mask.entries {
        let matches = current
            .entries
            .iter()
            .any(|c| c.kind == entry.kind && c.name == entry.name);
        if !matches {
            return Err(CapabilitiesError::UnknownEntry {
                kind: entry.kind.as_str(),
                name: entry.name.clone(),
            }
            .into());
        }
    }
    if mask.entries.len() != current.entries.len() {
        return Err(CapabilitiesError::EntryCountMismatch {
            mask_len: mask.entries.len(),
            mask_plural: if mask.entries.len() == 1 { "y" } else { "ies" },
            current_len: current.entries.len(),
        }
        .into());
    }
    Ok(())
}

/// The mask's off names in one family.
fn off_names(mask: &CapabilityBuffer, kind: CapabilityKind) -> Vec<String> {
    mask.entries
        .iter()
        .filter(|e| e.kind == kind && !e.enabled)
        .map(|e| e.name.clone())
        .collect()
}

/// The mask's on names in one family.
fn on_names(mask: &CapabilityBuffer, kind: CapabilityKind) -> BTreeSet<String> {
    mask.entries
        .iter()
        .filter(|e| e.kind == kind && e.enabled)
        .map(|e| e.name.clone())
        .collect()
}

impl CapabilityBuffer {
    /// The number of MCP servers the mask leaves enabled (for the success text).
    fn servers_on_count(&self) -> usize {
        self.entries
            .iter()
            .filter(|e| e.kind == CapabilityKind::McpServer && e.enabled)
            .count()
    }
}

#[cfg(test)]
#[path = "capabilities_tests.rs"]
mod tests;

#[cfg(test)]
mod guidance_tests {
    #![allow(clippy::expect_used, reason = "test code")]
    use super::definition;

    #[rstest::rstest]
    fn description_names_both_actions() {
        // Given the tool's definition.
        // When reading the description.
        // Then both actions are named and no other tool is.
        let d = definition().description;
        assert!(d.contains("list"), "{d}");
        assert!(d.contains("apply"), "{d}");
        assert!(!d.contains("capabilities_query"), "{d}");
        assert!(!d.contains("capabilities_apply"), "{d}");
    }

    #[rstest::rstest]
    fn guideline_carries_the_ordering_rule() {
        // Given the tool's definition.
        // When reading the guidelines.
        // Then the ordering rule names the one tool and its two actions.
        let gs = definition().prompt_guidelines;
        let n = gs
            .iter()
            .filter(|g| g.contains("`action: \"list\"`") && g.contains("`action: \"apply\"`"))
            .count();
        assert_eq!(n, 1, "appears {n} times in {gs:?}");
    }
}
