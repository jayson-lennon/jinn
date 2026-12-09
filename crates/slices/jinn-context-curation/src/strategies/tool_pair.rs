//! Structural helper shared by the tool-call/tool-result pairing strategies.
//!
//! A strategy that reasons about a `ToolCall` pairs it with the `ToolResult`
//! that answers it. Resolving that pair is the same arithmetic in every such
//! strategy, so it lives here.
//!
//! Override state is deliberately **not** consulted here. These helpers are
//! purely structural lookups; the suppression of protected entries happens at
//! mutation-emission time in each strategy's own `build_prune_mutations`.

use jinn_core_types::{ChatEntry, ChatEntryId, ChatEntryKind, ToolCallId};

/// Walk forward from a `ToolCall` at `call_idx` to find its matching `ToolResult`.
///
/// Returns `Some((result_entry_id, result_index))` if a match is found.
/// Returns `None` if no result exists (pending/orphaned).
pub(super) fn find_matching_result(
    history: &[ChatEntry],
    call_idx: usize,
    tool_call_id: &ToolCallId,
) -> Option<(ChatEntryId, usize)> {
    // ToolResults appear after their ToolCall, so scan forward only.
    for (j, entry) in history.iter().enumerate().skip(call_idx + 1) {
        if let ChatEntryKind::ToolResult { id, .. } = &entry.kind
            && id == tool_call_id
        {
            return Some((entry.id.clone(), j));
        }
    }
    // No matching result found — the call is still pending or orphaned.
    None
}
