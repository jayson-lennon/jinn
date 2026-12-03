//! Seeding a decision call as a session node — the one place a call
//! becomes a thing a user can open.
//!
//! A decision call has no conversation in it, but it has a request, an
//! answer, a model, a latency, and a cost, and those are worth reading.
//! The node reuses the model jinn already has for script-fired,
//! non-chattable work: an [`SessionOrigin::Automated`] session nested under
//! its caller — the chat session whose `decide` tool ran, the session a
//! script's `X-Jinn-Session` header names, or top-level for a bare
//! `/decide`. Its transcript is the request and the reply as a
//! `ToolCall`/`ToolResult` pair, and its cost is one ledger row on the
//! node, so it rolls into the caller's and the tree's totals through the
//! existing summing without a second aggregation path.
//!
//! The insert happens before `SessionCreated` is published, every time —
//! the same ordering `spawn_subagent` follows, because an event that
//! expects the node must never arrive before the node exists. The node
//! takes no turn, and a turn's end is what persists a session, so the seed
//! publishes `PersistSession` itself.

use jinn_core_types::SessionProfile;
use jinn_core_types::chat_entry::ChatEntry;
use jinn_core_types::decision::{
    DecisionCall, DecisionCallSource, render_answers, render_call_footer,
};
use jinn_core_types::{SessionId, ToolCallId, ToolResultStatus};
use jinn_kernel::State;
use jinn_session_lifecycle_msg::SessionCreated;
use jinn_session_msg::SessionOrigin;
use jinn_session_state::ChatSessionState;
use jinn_session_store_msg::PersistSession;
use jinn_slices::bus::BusService;
use marked_path::Absolute;
use marked_path::MarkedPathBuf;

/// The name on the node's `ToolCall` and `ToolResult` entries — the tool
/// the chat model called, or the capability a script invoked.
pub const DECISION_ENTRY_NAME: &str = "decide";

/// The request half of the transcript, as the caller wrote it.
fn request_text(call: &DecisionCall) -> String {
    serde_json::json!({ "state": call.state, "questions": call.questions }).to_string()
}

/// The reply half of the transcript: the answers, the call's figures, and
/// what asked.
fn reply_text(call: &DecisionCall) -> String {
    format!(
        "{}\n\n{}\nsource: {}",
        render_answers(&call.answers),
        render_call_footer(call),
        source_label(call.source)
    )
}

/// Builds the node: automated, nested under `caller`, titled after its
/// first question, holding the request and the reply, carrying the call's
/// cost.
fn build_node(
    cwd: &MarkedPathBuf<Absolute>,
    call: &DecisionCall,
    caller: Option<SessionId>,
) -> ChatSessionState {
    let mut node = ChatSessionState::new_with_profile(SessionProfile::default());
    node.set_origin(SessionOrigin::Automated);
    if let Some(parent) = caller {
        node.set_parent_session(parent);
    }
    node.set_bare_system_prompt(true);
    node.set_title(title_for(call));
    node.set_cwd(cwd.clone());
    node.mark_interacted();
    let id = ToolCallId::new(format!("decide_{}", node.session_id()));
    node.push_entry(ChatEntry::tool_call(
        id.clone(),
        DECISION_ENTRY_NAME,
        request_text(call),
    ));
    node.push_entry(ChatEntry::tool_result(
        id,
        DECISION_ENTRY_NAME,
        reply_text(call),
        ToolResultStatus::Success,
    ));
    node.push_decision_cost(call.usage.clone(), &call.served_model);
    node
}

/// The node's title: its first question key. The model that served the
/// call is the status bar's to name, from the ledger row — not the title's.
fn title_for(call: &DecisionCall) -> String {
    let key = call
        .questions
        .keys()
        .next()
        .map_or_else(|| "decision".to_owned(), Clone::clone);
    format!("decide: {key}")
}

/// The word a reader sees for the call's source.
fn source_label(source: DecisionCallSource) -> &'static str {
    match source {
        DecisionCallSource::Script => "script (jinn.llm.decide)",
        DecisionCallSource::Tool => "decide tool",
        DecisionCallSource::Route => "POST /decide",
    }
}

/// Links the caller to the node, by source: a `Tool` call is linked to the
/// `ToolCall` entry the orchestrator already recorded on the caller, by
/// `tool_call_id`, and never pushes a second pair; a `Script` or `Route`
/// call pushes its own pair onto the caller, because nothing else recorded
/// it there.
fn link_caller(
    map: &mut jinn_session_state::SessionMap,
    call: &DecisionCall,
    caller: Option<&SessionId>,
    tool_call_id: Option<&ToolCallId>,
    node_id: &SessionId,
) {
    let Some(parent) = caller.and_then(|id| map.get_mut(id)) else {
        return;
    };
    match call.source {
        DecisionCallSource::Tool => {
            if let Some(tool_call_id) = tool_call_id {
                parent.link_child_to_tool_call(tool_call_id, node_id);
            }
        }
        DecisionCallSource::Script | DecisionCallSource::Route => {
            let id = ToolCallId::new(format!("decide_{}", SessionId::new()));
            let mut entry =
                ChatEntry::tool_call(id.clone(), DECISION_ENTRY_NAME, request_text(call));
            if let jinn_core_types::ChatEntryKind::ToolCall { child_session, .. } = &mut entry.kind
            {
                *child_session = Some(node_id.clone());
            }
            parent.push_entry(entry);
            parent.push_entry(ChatEntry::tool_result(
                id,
                DECISION_ENTRY_NAME,
                reply_text(call),
                ToolResultStatus::Success,
            ));
        }
    }
}

/// Builds the node for `call`, nests it under `caller` (top-level when
/// `None`), links the caller to it, announces it, and returns its id.
pub async fn seed_decision_session(
    state: &State,
    bus: &BusService,
    cwd: &MarkedPathBuf<Absolute>,
    call: &DecisionCall,
    caller: Option<SessionId>,
    tool_call_id: Option<&ToolCallId>,
) -> SessionId {
    let node = build_node(cwd, call, caller.clone());
    let node_id = node.session_id().clone();
    state.with_session(|view| {
        let map = view.session.map();
        map.insert(node);
        link_caller(map, call, caller.as_ref(), tool_call_id, &node_id);
    });

    bus.publish(SessionCreated {
        session_id: node_id.clone(),
        cwd: cwd.clone(),
    })
    .await;
    // A node takes no turn, and a turn's end is what persists a session —
    // so the seed persists it itself, or a restart would lose the record.
    bus.publish(PersistSession {
        session_id: node_id.clone(),
    })
    .await;

    node_id
}
