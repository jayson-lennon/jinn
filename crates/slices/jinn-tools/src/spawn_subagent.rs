// Copyright (C) 2026 Jayson Lennon
//
// This program is free software: you can redistribute it and/or modify
// it under the terms of the GNU Affero General Public License as
// published by the Free Software Foundation, either version 3 of the
// License, or (at your option) any later version.
//
// This program is distributed in the hope that it will be useful,
// but WITHOUT ANY WARRANTY; without even the implied warranty of
// MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the
// GNU Affero General Public License for more details.
//
// You should have received a copy of the GNU Affero General Public License
// along with this program.  If not, see <https://www.gnu.org/licenses/>.

//! `spawn_subagent` built-in tool — delegate a sub-task to a fresh subagent session.
//!
//! Spawns a regular session linked to the caller (empty history, empty task
//! list, inheriting the parent's model, CWD, persona, tools, skills, and MCP
//! servers), enqueues the given prompt into it, and blocks until the child
//! reaches [`PhaseView::Idle`](jinn_slices::PhaseView). The
//! child's last chat entry becomes the tool result. Subagents are just
//! sessions: they appear in the sidebar, can be steered, and persist.
//!
//! The task list is deliberately not inherited. A subagent receives its whole
//! assignment in the prompt, and a copied parent list is context it did not ask
//! for and cannot act on: it describes the parent's plan, not the subagent's
//! scope. Any todo work a subagent does must come from the prompt.
//!
//! Ordering guarantees: both listeners (completion and discovery settlement)
//! are spawned and subscribed before `SessionCreated` is published (other
//! actors react to that event), and the in-flight spawn is registered before
//! the wait begins (so the stall watchdog sees the suspended parent). The
//! default duration is unlimited; `max_duration_secs` overrides per call. The
//! deadline is managed *here*, not by the dispatcher's outer timeout wrapper —
//! that wrapper drops its future on expiry, which would orphan the child. On
//! deadline expiry this tool cancels the child itself.
//!
//! Between `SessionCreated` and the first `EnqueueUserMessage`, the spawn
//! waits for the child's discovery to settle — the context-files, skills, and
//! prompt-template scans plus a terminal status from every enabled MCP
//! server — bounded by [`SETTLE_BUDGET`]. The gate only delays: on expiry the
//! message is sent regardless, so a hung discovery never blocks the child.
//!
//! The optional `model` argument is resolved before anything is created: an
//! expanded `provider/model` id resolves to itself, a configured alias
//! resolves to its target, and an unknown name fails the call with no child
//! session inserted and no event published. The resolution is existence
//! only — a known id with a missing API key still spawns, because keys
//! arrive late and local backends need none. With no `model`, the child
//! inherits the parent's whole [`ModelSelection`], alloys included.

use marked_path::{Absolute, MarkedPathBuf};
use std::time::Duration;

use crate::BoxedToolFuture;
use crate::subagent_phase_listener_actor::{SubagentPhaseListenerActor, SubagentPhaseListenerDeps};
use crate::subagent_settle_listener_actor::{
    SubagentSettleListenerActor, SubagentSettleListenerDeps,
};
use crate::tool_types::ToolContext;
use crate::tool_types::tool_error;
use jinn_chat_input_msg::EnqueueUserMessage;
use jinn_core_types::tool_types::{ToolCall, ToolDefinition, ToolResult};
use jinn_core_types::{ChatEntry, ChatEntryKind, ModelSelection, NameFilter, SessionId};
use jinn_inference_msg::CancelTurn;
use jinn_session_lifecycle_msg::SessionCreated;
use jinn_session_state::ChatSessionState;
use jinn_tools_msg::SPAWN_SUBAGENT_TOOL_NAME;

/// Returns the tool definition for `spawn_subagent`.
pub fn definition() -> ToolDefinition {
    ToolDefinition {
        name: SPAWN_SUBAGENT_TOOL_NAME.to_owned(),
        description: r#"
Delegate a self-contained task to a fresh subagent session.

Each call creates one subagent. To use multiple subagents, make multiple spawn_subagent
calls in the same assistant turn. Subagents inherit the model, cwd, tools,
skills, and MCP servers, but not the parent conversation history or the parent
task list — a subagent starts with an empty task list and receives its entire
assignment in the prompt. Only the subagent's final message is returned; its
intermediate tool calls and output remain in its own context.

WHEN TO USE:
 - open-ended exploration or research
 - multi-step work whose intermediate output you do not need
 - broad reviews, comparisons, investigations, or implementation work that contains multiple independent concerns
 - work that can be divided into separate, bounded workstreams

WHEN NOT TO USE: the work can run in the background while you continue (a bot
reports back as a message and never blocks you), or the same worker should
handle several dispatches over time — use load_bot + tell_session instead.

**AVOID SPAWNING INDIVIDUAL SUBAGENTS. PREFER SPAWNING 2+ SUBAGENTS WITH EXPLICIT BOUNDED TASKS**

PARALLEL DELEGATION DEFAULT:

For requests containing two or more independent workstreams, the default is
to delegate each workstream to a separate subagent and launch the first wave
concurrently.

Before making the first spawn_subagent call:
 1. Identify the relevant workstreams.
 2. Separate independent work from dependent work.
 3. For each independent workstream, write a distinct, self-contained brief.
 4. Emit all first-wave spawn_subagent calls in the same assistant turn.

Do not default to one subagent merely because this tool creates one subagent
per call. Multiple calls are the mechanism for fan-out.

A single call is appropriate when the work is genuinely indivisible, very
small, strictly sequential, or when delegation would cost more than doing the
work directly.

USE WAVES FOR DEPENDENT WORK:

For dependent tasks, launch only the independent portion of the current wave
concurrently. After collecting those results, determine the next wave from
their outputs.

The parent agent remains responsible for:
 - assigning clear boundaries to each workstream
 - collecting and comparing results
 - identifying duplicate or conflicting findings
 - resolving conflicts and integrating changes
 - performing final verification

Do not parallelize work that:
 - depends directly on another task's result
 - would duplicate substantially the same investigation
 - is too small to benefit from delegation
 - requires multiple agents to modify the same files concurrently

For concurrent code changes, assign disjoint files or scopes. Prefer parallel
read-only investigation when ownership is unclear; let the parent integrate
the changes.

EXAMPLES:
 - "Find relevant implementation files" + "Find relevant tests" -> two concurrent spawn_subagent calls.
 - "Review correctness" + "Review security" + "Review test coverage" -> three concurrent spawn_subagent calls.
 - "Investigate possible causes A and B" -> two concurrent calls, followed by parent synthesis.
 - "Implement A, then use A's result to implement B" -> sequential waves.
 - "Make changes to files A, B, C" -> three concurrent spawn_subagent calls.

PROMPT REQUIREMENTS:
 - The prompt must be self-contained: the subagent cannot see this conversation
   or the user's original intent.
 - State the goal, relevant context, constraints, scope, and expected result.
 - Avoid giving multiple overlapping workstreams to the same subagent.

TIMEOUT: unlimited by default. Pass max_duration_secs to bound the
subagent; on expiry the subagent is cancelled and a failure is returned.
        "# .to_owned(),



     prompt_snippet: Some(
       r#"Delegate one self-contained workstream to a fresh subagent. For multiple independent workstreams, make multiple spawn_subagent calls in the same assistant turn."#
            .to_owned(),
    ),

    prompt_guidelines: spawn_subagent_prompt_guidelines(),
    parameters: spawn_subagent_parameters(),
    server_tool_type: None,
    }
}

/// The JSON schema for `spawn_subagent`'s arguments.
fn spawn_subagent_parameters() -> serde_json::Value {
    serde_json::json!({
        "type": "object",
        "properties": {
            "prompt": {
                "type": "string",
                "description": "Self-contained brief for the subagent. It sees nothing else — no conversation history, no user intent."
            },
            "description": {
                "type": "string",
                "description": "A 3-5 word summary of the task, shown as the subagent session's title in the sidebar."
            },
            "model": {
                "type": "string",
                "description": "Optional model override for the subagent. The value must name an expanded provider/model id (e.g. \"openrouter/anthropic/claude-sonnet-4\") or a configured alias name (e.g. \"fast\"); anything else fails the call before any subagent is created. Defaults to this session's model. Do not provide empty strings or use 'inherit' as the model. Use this field only when the user explicitly instructs a model for the subagent — you almost never need to do this."
            },
        },
        "required": ["prompt"]
    })
}

/// The per-call guidelines the model sees for `spawn_subagent`.
fn spawn_subagent_prompt_guidelines() -> Vec<String> {
    vec![
       r#"Before delegating, identify independent workstreams and their dependencies. If two or more workstreams can proceed without waiting for each other, launch them concurrently as separate spawn_subagent calls in the same assistant turn."#
            .to_owned(),

       r#"Treat fan-out as the default for multi-part work. Do not stop after one subagent when the request contains additional independent concerns. Use one subagent only when the work is tiny, indivisible, strictly sequential, or not worth coordinating."#
            .to_owned(),

       r#"Start with a small bounded fan-out, typically 2–4 subagents, and increase it only when the workstreams are substantial, clearly independent, and non-conflicting."#
            .to_owned(),

       r#"For dependent work, use waves: launch the independent tasks in the current wave, collect and synthesize their results, then launch the next wave."#
            .to_owned(),

       r#"Give each subagent a distinct scope. Avoid overlapping prompts, and do not ask multiple agents to edit the same files concurrently. Prefer read-only investigation when file ownership is unclear."#
            .to_owned(),

       r#"Write every subagent prompt as a complete brief: goal, context, constraints, relevant paths or symbols, whether to research or make changes, and the expected output."#
            .to_owned(),

       r#"A subagent starts with an empty task list; it does not see yours. Put the entire assignment in the prompt — the subagent must not be expected to read context from your task list, and its todo mutations never propagate back to you."#
            .to_owned(),

       r#"The model argument is only for when the user explicitly instructs a model for a subagent — you almost never need it. Its value must be an expanded provider/model id or a configured alias name; an unknown name fails the call without spawning anything."#
            .to_owned(),
    ]
}

/// Parsed `spawn_subagent` tool arguments.
struct SpawnSubagentArgs {
    /// The self-contained brief for the subagent.
    prompt: String,
    /// Optional 3-5 word title for the child session.
    description: Option<String>,
    /// Optional model override.
    model: Option<String>,
    /// Optional wait budget in seconds; `None` (or 0) means unlimited.
    max_duration_secs: Option<u64>,
}

/// Why spawn arguments could not be parsed.
///
/// The call boundary renders the message into tool-result prose; a `Report`'s
/// `Display` prints only the outermost context, so each variant's message
/// stands alone.
#[derive(Debug, wherror::Error)]
pub enum SpawnArgsError {
    /// The call's JSON arguments were malformed.
    #[error("invalid JSON arguments: {detail}")]
    InvalidArguments {
        /// The parser's complaint.
        detail: String,
    },
    /// The `prompt` argument was missing or empty.
    #[error("prompt is empty; provide a self-contained brief for the subagent")]
    EmptyPrompt,
}

/// Parses the tool call arguments.
fn parse_args(raw: &str) -> Result<SpawnSubagentArgs, error_stack::Report<SpawnArgsError>> {
    let v: serde_json::Value =
        serde_json::from_str(raw).map_err(|e| SpawnArgsError::InvalidArguments {
            detail: e.to_string(),
        })?;
    let prompt = v
        .get("prompt")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("")
        .trim()
        .to_owned();
    if prompt.is_empty() {
        return Err(SpawnArgsError::EmptyPrompt.into());
    }
    let model = v
        .get("model")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|m| !m.is_empty())
        .map(str::to_owned);
    let description = v
        .get("description")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|d| !d.is_empty())
        .map(str::to_owned);
    let max_duration_secs = crate::orchestrator::extract_max_duration(raw);
    Ok(SpawnSubagentArgs {
        prompt,
        description,
        model,
        max_duration_secs,
    })
}

/// Executes the `spawn_subagent` tool.
pub fn execute(call: ToolCall, ctx: ToolContext) -> BoxedToolFuture {
    Box::pin(async move { run(call, ctx).await })
}

/// How the awaited child run ended.
#[derive(Debug, Clone, Copy)]
enum ChildOutcome {
    /// The child reached `Idle` — read its last entry.
    Finished,
    /// The wait budget expired — the child was cancelled.
    TimedOut(u64),
    /// The completion channel closed without a signal (listener died).
    ListenerGone,
}

/// Builds the child session linked to `parent_id` with inherited config.
fn build_child(
    parent: &ChatSessionState,
    parent_id: &SessionId,
    args: &SpawnSubagentArgs,
    app_home: &MarkedPathBuf<Absolute>,
) -> ChatSessionState {
    let mut child = ChatSessionState::new_child(parent_id, true);
    let profile = parent.profile();
    let model = args
        .model
        .clone()
        .map_or_else(|| profile.model.clone(), ModelSelection::Single);
    {
        let p = child.profile_mut();
        p.model = model;
        p.persona_name.clone_from(&profile.persona_name);
        p.reasoning_effort = profile.reasoning_effort;
        // A child has to carry a filter either way: the parent's may be
        // absent, and "no filter" cannot be edited to withhold the spawn_subagent tool.
        let mut child_filter = profile
            .tool_filter
            .clone()
            .unwrap_or_else(NameFilter::inherited);
        // Subagents cannot spawn further subagents unless re-enabled via the
        // tool picker; the stamp is per-session, so the picker reflects it.
        // Unconditional: even a re-enabled subagent's child starts suppressed.
        // Withheld through the filter rather than by inserting a name, so
        // this reads correctly whichever mode the parent carried — inserting
        // into an allow list would instead strip the child of that one tool
        // while leaving everything else permitted.
        child_filter.withhold(SPAWN_SUBAGENT_TOOL_NAME);
        p.tool_filter = Some(child_filter);
        p.skill_filter.clone_from(&profile.skill_filter);
    }
    // The parent's per-session routing choices travel with the task: a child
    // spawned from a session that picked its own endpoint or decision model
    // runs on the same ones, and a parent following the seed leaves the child
    // following it too.
    child.set_endpoint_override(parent.endpoint_override().map(ToOwned::to_owned));
    child.set_decision_model_override(parent.decision_model_override().map(ToOwned::to_owned));
    child.set_cwd(parent.cwd().clone());
    // Subagents inherit the parent's project association (stamped at the
    // parent's creation; the child's cwd may differ but the project does not).
    child.set_project(parent.project().cloned());
    // Home resolves fresh at creation in every other path (runtime-only,
    // not persisted); the `spawn_subagent` tool's ctx carries the app paths.
    child.set_home(app_home.clone());
    child.set_enabled_mcp_servers(parent.enabled_mcp_servers().clone());
    let title = args
        .description
        .clone()
        .unwrap_or_else(|| title_from_prompt(&args.prompt));
    child.set_title(title);
    // Persistable: the child has been meaningfully created even though no
    // user keystrokes landed in it. Without this the child vanishes from
    // disk on archive.
    child.mark_interacted();
    child
}

/// Derives a fallback session title from the first line of the prompt.
fn title_from_prompt(prompt: &str) -> String {
    prompt
        .lines()
        .next()
        .unwrap_or("subagent task")
        .chars()
        .take(40)
        .collect()
}

/// Backstop for discovery events that never arrive. The expected path is
/// milliseconds — bounded directory walks and local MCP handshakes.
const SETTLE_BUDGET: Duration = Duration::from_secs(15);

/// Waits until the child's discovery quorum settles, or `budget` expires —
/// whichever comes first. Either way the caller proceeds to enqueue.
///
/// Spawns a [`SubagentSettleListenerActor`] subscribed to the child's discovery
/// events (context files, skills, prompt templates, MCP server statuses) and
/// races its oneshot against the budget. Must be called *after* the actor's
/// subscriptions are live but *before* `EnqueueUserMessage` is published.
pub(crate) async fn await_discovery_settlement(
    system: &trouper::system::ActorSystem,
    bus: &jinn_kernel::common::services::bus_service::BusService,
    child_id: &SessionId,
    expected_servers: &std::collections::BTreeSet<String>,
    budget: Duration,
) {
    let (settled_tx, settled_rx) = tokio::sync::oneshot::channel();
    let listener = SubagentSettleListenerActor::spawn(SubagentSettleListenerDeps {
        system: system.clone(),
        bus: bus.clone(),
        child_id: child_id.clone(),
        expected_servers: expected_servers.clone(),
        settled: settled_tx,
    });
    settle_on_quorum(listener, settled_rx, budget, system.clone()).await;
}

/// The subscription and settlement halves of a settle-gate wait.
#[cfg(test)]
type SettleGateHalves = (
    std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>>,
    std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>>,
);

/// Spawns the settle listener and returns the handle that awaits its
/// quorum, plus the point at which the listener's subscriptions are live.
///
/// The returned `subscribed` future resolves once the listener has
/// registered its four subscriptions, which is the moment a caller may
/// publish discovery events without racing the subscription. The returned
/// `settled` future resolves when the quorum is met or the budget expires.
///
/// This is the test-facing seam: a test awaits `subscribed`, publishes its
/// events, and then awaits `settled`. The production path
/// ([`await_discovery_settlement`]) does both in one call.
#[cfg(test)]
pub(crate) fn spawn_discovery_settle_listener(
    system: &trouper::system::ActorSystem,
    bus: &jinn_kernel::common::services::bus_service::BusService,
    child_id: &SessionId,
    expected_servers: &std::collections::BTreeSet<String>,
    budget: Duration,
) -> SettleGateHalves {
    let (settled_tx, settled_rx) = tokio::sync::oneshot::channel();
    let listener = SubagentSettleListenerActor::spawn(SubagentSettleListenerDeps {
        system: system.clone(),
        bus: bus.clone(),
        child_id: child_id.clone(),
        expected_servers: expected_servers.clone(),
        settled: settled_tx,
    });
    // `spawn` returns only after the four subscriptions are registered, so
    // the subscription point is right here.
    let subscribed =
        Box::pin(async {}) as std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>>;
    let settled = Box::pin(settle_on_quorum(
        listener,
        settled_rx,
        budget,
        system.clone(),
    )) as std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>>;
    (subscribed, settled)
}

/// Waits for the discovery quorum, then stops the listener.
///
/// Split out from [`await_discovery_settlement`] so a test can await the
/// *subscription* and the *settlement* as two separate steps: the
/// subscription is live before the settlement wait begins, and a test that
/// publishes discovery events needs to know which step it is on.
async fn settle_on_quorum(
    listener: trouper::actor::ActorPath,
    settled_rx: tokio::sync::oneshot::Receiver<()>,
    budget: Duration,
    system: trouper::system::ActorSystem,
) {
    // Ok(quorum met) or Err(budget elapsed): both proceed. On expiry the
    // receiver drops with this future and the listener notices the closed
    // channel on its next event.
    let _ = tokio::time::timeout(budget, settled_rx).await;
    // Stop a listener that lingered past the budget. Idempotent: it already
    // self-stopped on quorum, which surfaces as a stop of a stopped path.
    system.stop(&listener).await;
}

/// Result of the await step.
async fn await_child(
    bus: &jinn_kernel::common::services::bus_service::BusService,
    completion: tokio::sync::oneshot::Receiver<()>,
    child_id: SessionId,
    deadline: Option<Duration>,
) -> ChildOutcome {
    let wait = async {
        // `send` fails only if the listener died; closing without a signal
        // is itself a signal of abnormal termination.
        match completion.await {
            Ok(()) => ChildOutcome::Finished,
            Err(_) => ChildOutcome::ListenerGone,
        }
    };
    match deadline {
        None => wait.await,
        Some(budget) => match tokio::time::timeout(budget, wait).await {
            Ok(outcome) => outcome,
            Err(_) => {
                bus.publish(CancelTurn {
                    session_id: child_id,
                    // A timeout stop is not ESC-ESC: buffered work
                    // re-dispatches after the settle.
                    drain_buffers_to_input: false,
                })
                .await;
                ChildOutcome::TimedOut(budget.as_secs())
            }
        },
    }
}

/// Classifies the child's final entry into a forwarded tool result message
/// and success flag.
fn classify_final_entry(entry: &ChatEntry) -> (bool, String) {
    match &entry.kind {
        ChatEntryKind::Error(text) => (false, text.clone()),
        _ => (true, entry.text()),
    }
}

async fn run(call: ToolCall, ctx: ToolContext) -> ToolResult {
    // Fail fast on missing context, mirroring restart_mcp.
    let Some(state) = ctx.state else {
        return tool_error(&call, "no application state available");
    };
    let Some(parent_id) = ctx.session_id else {
        return tool_error(&call, "no session ID available");
    };
    let Some(bus) = ctx.bus else {
        return tool_error(&call, "no message bus available");
    };
    let mut args = match parse_args(&call.arguments) {
        Ok(args) => args,
        Err(msg) => return tool_error(&call, &msg.to_string()),
    };

    // Resolve the model override before anything exists to roll back: an
    // unknown name must fail the call without inserting a session or
    // publishing an event. A `None` resolver is the bare-fixture case —
    // production always wires the registry — so validation is skipped
    // there and the given name is taken as final.
    if let (Some(requested), Some(resolver)) =
        (args.model.as_deref(), ctx.model_name_resolver.as_ref())
    {
        let Some(resolved) = resolver.resolve(requested) else {
            return tool_error(
                &call,
                &format!(
                    "unknown model `{requested}`: not an expanded provider/model id \
                     and not a configured alias; no subagent was created"
                ),
            );
        };
        args.model = Some(resolved);
    }

    let deadline = args
        .max_duration_secs
        .filter(|s| *s > 0)
        .map(Duration::from_secs);

    // Snapshot the parent and build the child under the read lock.
    let child = {
        let guard = state.read();
        let Some(parent) = guard.session.get(&parent_id) else {
            return tool_error(&call, "parent session not found in state");
        };
        build_child(parent, &parent_id, &args, ctx.app_paths.home_dir())
    };
    let child_id = child.session_id().clone();
    let child_cwd = child.cwd().clone();
    // The settle gate's expectation set, frozen at spawn: the MCP coordinator
    // reconciles exactly the child's enabled set on SessionCreated, so these
    // are the servers whose terminal statuses the gate waits on.
    let expected_servers = child.enabled_mcp_servers().clone();

    // Insert the child before any event flies.
    insert_child_session(&state, child, &parent_id, &call.id);

    // Register the in-flight pair before blocking so the stall watchdog sees
    // the suspended parent. The guard covers success, failure, and abort
    // (parent tool-call future dropped) paths.
    let registry = ctx.task_spawns.clone().unwrap_or_default();
    let guard = registry.guard(parent_id.clone(), child_id.clone());

    // Listener before publication: guarantees the Idle subscription exists
    // before SessionCreated/EnqueueUserMessage can trigger any phase change.
    let (completion_tx, completion_rx) = tokio::sync::oneshot::channel();
    let Some(system) = ctx.trouper_system.clone() else {
        return tool_error(&call, "no actor system available");
    };
    let _phase_listener = SubagentPhaseListenerActor::spawn(SubagentPhaseListenerDeps {
        system: system.clone(),
        bus: bus.clone(),
        child_id: child_id.clone(),
        completion: completion_tx,
    });

    // Publish the child's creation, settle discovery, then dispatch its
    // first (and only) user turn.
    bus.publish(SessionCreated {
        session_id: child_id.clone(),
        cwd: child_cwd,
    })
    .await;

    // Settle gate: give the discovery actors (context files, skills, prompt
    // templates, MCP servers) a bounded chance to land so the child's first
    // prompt is complete. Only delays — never fails the spawn.
    await_discovery_settlement(&system, &bus, &child_id, &expected_servers, SETTLE_BUDGET).await;

    bus.publish(EnqueueUserMessage {
        session_id: child_id.clone(),
        entry: ChatEntry::user(args.prompt.clone()),
        human_typed: false,
    })
    .await;

    let outcome = await_child(&bus, completion_rx, child_id.clone(), deadline).await;
    guard.defuse();

    finish_spawn(call, &state, &child_id, outcome)
}

/// Inserts the built child session and stamps the parent's tool-call entry
/// with the child link.
///
/// Insertion must precede publication: every later writer (session actor on
/// `EnqueueUserMessage`, MCP coordinator on `SessionCreated`) looks the
/// session up by id, and a miss would `get_or_create` a bare session over
/// the real child. The tool-call entry exists by the time this future runs
/// (the executor only starts after the provider finished streaming the
/// call); a missing entry is a defensive no-op.
fn insert_child_session(
    state: &jinn_kernel::common::state::State,
    child: ChatSessionState,
    parent_id: &SessionId,
    tool_call_id: &jinn_core_types::ToolCallId,
) {
    state.with_session(|view| {
        let child_id = child.session_id().clone();
        let map = view.session.map();
        map.insert(child);
        // The UI reads the entry to offer "open subagent session" and to show
        // the waiting line.
        if let Some(parent) = map.get_mut(parent_id) {
            parent.edit_history().with_last_matching_mut(
                |entry| {
                    matches!(&entry.kind, ChatEntryKind::ToolCall { id, .. } if id == tool_call_id)
                },
                |entry| {
                    if let ChatEntryKind::ToolCall { child_session, .. } = &mut entry.kind {
                        child_session.replace(child_id.clone());
                    }
                },
            );
        }
    });
}

/// Turns the awaited child outcome into the forwarded tool result.
fn finish_spawn(
    call: ToolCall,
    state: &jinn_kernel::common::state::State,
    child_id: &SessionId,
    outcome: ChildOutcome,
) -> ToolResult {
    match outcome {
        ChildOutcome::Finished => {
            let (success, content) = {
                let snapshot = state.read();
                snapshot
                    .session
                    .get(child_id)
                    .and_then(|child| child.history().last())
                    .map_or_else(
                        || (false, "subagent produced no output".to_owned()),
                        classify_final_entry,
                    )
            };
            forward(call, success, content)
        }
        ChildOutcome::TimedOut(secs) => forward(
            call,
            false,
            format!(
                "Subagent task timed out after {secs}s and was cancelled. \
                 Retry with a larger max_duration_secs value, or split the task."
            ),
        ),
        ChildOutcome::ListenerGone => forward(
            call,
            false,
            "Subagent completion listener terminated unexpectedly.".to_owned(),
        ),
    }
}

/// Builds the final [`ToolResult`].
fn forward(call: ToolCall, success: bool, content: String) -> ToolResult {
    ToolResult {
        tool_call_id: call.id,
        name: call.name,
        content,
        success,
        full_content: None,
        truncation: None,
        pin_position: None,
        attachments: Vec::new(),
    }
}
