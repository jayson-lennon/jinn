//! Tool-age-window auto-prune worker.
//!
//! Protects the most recent `min_age` (default: 100) entries' worth of tool
//! activity from pruning. Any `ToolCall`/`ToolResult` pair older than that
//! floor is marked [`ForcedExclude`] so the LLM never sees stale tool output.
//!
//! # Semantics
//!
//! - The threshold counts every entry in raw history — already-excluded,
//!   thinking, transient, system, error, and pending-result entries all
//!   count. This makes the protection floor independent of what other
//!   auto-prune workers have already `ForcedExclude`d, so multiple workers
//!   compose cleanly: each worker's prune region is fixed by raw history
//!   length alone, not by what has already been `ForcedExclude`d by other
//!   workers.
//! - The floor is measured from the end of history backward. Entries whose
//!   age (`history.len() - entry_idx - 1`) is less than `min_age` are
//!   protected; older entries are prunable.
//! - A `ToolCall`/`ToolResult` pair is pruned **atomically**: when the
//!   `ToolCall` is in the prune region, both halves are excluded. Splitting
//!   a pair corrupts the LLM context (providers reject orphaned results).
//!   By history ordering the call always precedes the result, so a call in
//!   the prune region implies the result is at or beyond the call; both are
//!   pruned together.
//! - Pending/orphaned pairs (no matching `ToolResult`, or a `ToolResult`
//!   whose status is `Pending`) are never pruned — see Gotcha #2 in the
//!   plan.
//! - Already-excluded entries do not receive duplicate
//!   `SetContextOverride` mutations.
//!
//! # Example (min_age = 4)
//!
//! ```text
//!    [User]                  ← index 0 (untouched: not a tool call)
//! X  [Tool Call]: bash       ← index 1 (pruned: call in prune region)
//! X  [Tool Result] (OK)      ← index 2 (pruned atomically with its call)
//!    [Assistant]             ← index 3 (untouched: not a tool call)
//!    [User]                  ← index 4 (kept: age 3 < min_age)
//!    [Tool Call]: bash       ← index 5 (kept)
//!    [Tool Result] (OK)      ← index 6 (kept)
//!    [Assistant]             ← index 7 (kept, age 0)
//! ```
//!
//! [`ForcedExclude`]: jinn_core_types::ContextOverride::ForcedExclude

use std::sync::Arc;

pub use jinn_preferences_config::schemas::auto_prune::ToolAgeWindowAutoPruneConfig;

use crate::worker::HistoryWorker;
use jinn_core_types::HistoryMutation;
use jinn_core_types::SessionId;
use jinn_core_types::ToolResultStatus;
use jinn_core_types::{ChatEntry, ChatEntryId, ChatEntryKind, ToolCallId};

use super::worker_skeleton::prune_mutation;

/// Default enabled state for tool-age-window auto-prune.
/// Default `min_age` for tool-age-window auto-prune.
///
/// Number of entries from the end of history within which `ToolCall`/
/// `ToolResult` pairs are protected from pruning.
/// Tool-age-window auto-prune configuration.
///
/// Serialized as `[auto_prune.tool_age_window]` in `jinn.toml`.
/// Controls the auto-prune worker that excludes any `ToolCall`/`ToolResult`
/// pair older than `min_age` entries from the end of history. Both
/// halves of a pair are always excluded together.
///
/// The window counts every entry in raw history regardless of in-context
/// status, so that multiple auto-prune workers compose cleanly: each
/// worker's prune region is fixed by raw history length alone, not by what
/// has already been `ForcedExclude`d by other workers.
/// Tool-age-window auto-prune worker.
///
/// See module docs for full semantics. Construct with
/// [`ToolAgeWindowAutoPruneConfig`]; `min_age` is clamped to a minimum of 1
/// at evaluation time.
#[derive(Clone)]
pub struct ToolAgeWindowAutoPruneWorker {
    /// The configuration layer. The worker holds a cheap
    /// cloneable handle and re-reads its own subsection inside
    /// `evaluate`, so enablement and tuning are observed per pass
    /// rather than frozen at wiring time.
    pub layer: jinn_config::ConfigLayer,
    /// Configuration for the tool-age-window auto-prune strategy.
    pub config: ToolAgeWindowAutoPruneConfig,
}

/// Walk forward from a `ToolCall` to find its matching non-pending
/// `ToolResult` by tool call id.
///
/// Returns `None` if:
/// - no matching result exists (orphaned call), or
/// - the matching result has status `Pending` (incomplete pair — pruning
///   the call would orphan the future result and corrupt the next provider
///   request).
///
/// This is the same shape as the shared `find_matching_result` helper, but
/// with an explicit `Pending` guard (see Gotcha #2).
fn find_completed_matching_result(
    history: &[ChatEntry],
    call_idx: usize,
    tool_call_id: &ToolCallId,
) -> Option<ChatEntryId> {
    // ToolResults appear after their ToolCall, so scan forward only.
    for entry in history.iter().skip(call_idx + 1) {
        if let ChatEntryKind::ToolResult { id, status, .. } = &entry.kind
            && id == tool_call_id
        {
            // Skip pending results — the pair is incomplete.
            if *status == ToolResultStatus::Pending {
                return None;
            }
            return Some(entry.id.clone());
        }
    }
    // No matching result found — the call is still pending or orphaned.
    None
}

/// Compute the index of the first entry outside the protection floor.
///
/// The protection floor is the last `min_age` entries in raw history,
/// regardless of whether each entry is currently in LLM context. Counting
/// every entry (rather than only `is_in_context()` entries) makes the floor
/// independent of decisions made by other auto-prune workers, so the
/// workers compose cleanly: each worker's prune region is fixed by raw
/// history length alone, not by what has already been `ForcedExclude`d.
///
/// `min_age` is clamped to a minimum of 1.
///
/// Returns `None` if `history.len() <= min_age` (every entry is protected,
/// nothing to prune).
fn compute_prune_region_start(history: &[ChatEntry], min_age: usize) -> Option<usize> {
    let min_age = min_age.max(1);
    if history.len() <= min_age {
        return None;
    }
    Some(history.len() - min_age)
}

/// Build the list of `SetContextOverride::ForcedExclude` mutations for a
/// single snapshot.
///
/// Pure function (no `&self`) so unit tests can call it directly without
/// spinning up a tokio runtime.
///
/// Algorithm:
/// 1. Find the prune region start index (entries at index `< start` are
///    prunable; entries at index `>= start` are protected by `min_age`).
/// 2. For every `ToolCall` in the prune region, attempt to find its
///    completed matching result.
/// 3. If found, emit `ForcedExclude` mutations for both halves — unless an
///    individual half is already excluded or `ForcedInclude`-protected.
///
/// Pair-atomicity across the cutoff is preserved by the forward scan in
/// `find_completed_matching_result`: even if the result lives at an index
/// `>= prune_region_start`, it is still found and excluded together with
/// its call.
fn build_age_window_mutations(
    history: &[ChatEntry],
    min_age: usize,
    worker_name: &str,
) -> Vec<HistoryMutation> {
    let Some(prune_region_start) = compute_prune_region_start(history, min_age) else {
        // Every entry is protected — nothing to prune.
        return Vec::new();
    };

    let mut mutations = Vec::new();

    for i in 0..prune_region_start {
        let Some(entry) = history.get(i) else {
            continue;
        };

        // Only ToolCalls in the prune region are candidates.
        let tool_call_id = match &entry.kind {
            ChatEntryKind::ToolCall { id, .. } => id.clone(),
            _ => continue,
        };

        let call_id = entry.id.clone();
        let call_protected = entry.is_protected_from_prune();

        // Find the matching non-pending result. If none (orphaned or still
        // pending), skip the entire pair.
        let Some(result_id) = find_completed_matching_result(history, i, &tool_call_id) else {
            continue;
        };

        // Locate the result entry to check its exclude state. Forward scan
        // from i+1 — guaranteed to find it because find_completed_matching_result
        // just did.
        let result_protected = history
            .iter()
            .skip(i + 1)
            .find(|e| e.id == result_id)
            .is_some_and(ChatEntry::is_protected_from_prune);

        // Emit mutations only for halves not protected from prune.
        if !call_protected {
            tracing::debug!(
                entry_id = %call_id,
                prune_region_start,
                "tool_age_window: excluding old tool call"
            );
            mutations.push(prune_mutation(&call_id, worker_name));
        }
        if !result_protected {
            tracing::debug!(
                entry_id = %result_id,
                prune_region_start,
                "tool_age_window: excluding old tool result"
            );
            mutations.push(prune_mutation(&result_id, worker_name));
        }
    }

    mutations
}

#[async_trait::async_trait]
impl HistoryWorker for ToolAgeWindowAutoPruneWorker {
    fn name(&self) -> &'static str {
        "auto-prune-tool-age-window"
    }

    async fn evaluate(
        &self,
        _session_id: &SessionId,
        history: Arc<[ChatEntry]>,
    ) -> Vec<HistoryMutation> {
        // Live read: this strategy's own subsection, switched off or
        // unreadable means a no-op pass rather than an absent worker.
        let Some(config) = super::super::worker::strategy_section(&self.layer, |auto| {
            let section = &auto.tool_age_window;
            section.enabled.then(|| section.clone())
        }) else {
            return Vec::new();
        };
        let config = &config;

        let mutations = build_age_window_mutations(&history, config.min_age, self.name());
        tracing::debug!(
            mutations = mutations.len(),
            config.min_age = config.min_age,
            history_len = history.len(),
            "tool_age_window evaluate done"
        );
        mutations
    }
}

#[cfg(test)]
mod tests {
    #![allow(
        clippy::expect_used,
        clippy::panic,
        clippy::unreachable,
        clippy::indexing_slicing,
        reason = "test code"
    )]

    use super::*;
    use jinn_core_types::ChatEntry;
    use jinn_core_types::SessionId;
    use jinn_core_types::ToolResultStatus;
    use jinn_core_types::{ChangeSource, ContextOverride};

    /// Build a worker with the given `min_age` (enabled = true).
    fn worker(min_age: usize) -> ToolAgeWindowAutoPruneWorker {
        ToolAgeWindowAutoPruneWorker {
            layer: crate::worker::layer_with_strategy(
                "tool_age_window",
                format!("min_age = {min_age}\n"),
            ),
            config: ToolAgeWindowAutoPruneConfig::default(),
        }
    }

    /// Build N plain user entries (all in-context).
    fn users(n: usize) -> Vec<ChatEntry> {
        (0..n)
            .map(|i| ChatEntry::user(format!("user msg {i}")))
            .collect()
    }

    /// Build a bash ToolCall + successful ToolResult pair.
    fn bash_pair(call_id: &str, command: &str, output: &str) -> [ChatEntry; 2] {
        [
            ChatEntry::tool_call(call_id, "bash", format!(r#"{{"command": "{command}"}}"#)),
            ChatEntry::tool_result(call_id, "bash", output, ToolResultStatus::Success),
        ]
    }

    /// Build a bash ToolCall + pending ToolResult pair.
    fn bash_pending_pair(call_id: &str, command: &str) -> [ChatEntry; 2] {
        [
            ChatEntry::tool_call(call_id, "bash", format!(r#"{{"command": "{command}"}}"#)),
            ChatEntry::tool_result(call_id, "bash", "", ToolResultStatus::Pending),
        ]
    }

    /// Evaluate the worker on a history snapshot.
    fn evaluate(w: &ToolAgeWindowAutoPruneWorker, history: Vec<ChatEntry>) -> Vec<HistoryMutation> {
        let rt = tokio::runtime::Runtime::new().expect("runtime");
        let history: Arc<[ChatEntry]> = history.into();
        rt.block_on(async { w.evaluate(&SessionId::new(), history).await })
    }

    /// Collect the entry ids targeted by `SetContextOverride::ForcedExclude` mutations.
    fn excluded_ids(mutations: &[HistoryMutation]) -> std::collections::HashSet<ChatEntryId> {
        let mut out = std::collections::HashSet::new();
        for m in mutations {
            if let HistoryMutation::SetContextOverride {
                entry_id,
                value: ContextOverride::ForcedExclude,
                ..
            } = m
            {
                out.insert(entry_id.clone());
            }
        }
        out
    }

    // ------------------------------------------------------------------
    // 1. empty_history_produces_no_mutations
    // ------------------------------------------------------------------
    #[rstest::rstest]
    #[test]
    fn empty_history_produces_no_mutations() {
        // Given a worker keeping the last 100 entries and an empty history.
        let w = worker(100);

        // When evaluating the empty history.
        // Then no mutations are produced.
        assert!(evaluate(&w, Vec::new()).is_empty());
    }

    // ------------------------------------------------------------------
    // 2. history_under_threshold_produces_no_mutations
    // ------------------------------------------------------------------
    #[rstest::rstest]
    #[test]
    fn history_under_threshold_produces_no_mutations() {
        // Given a worker keeping the last 100 entries and a history of 50 user entries.
        let w = worker(100);
        let history = users(50);

        // When evaluating the history.
        // Then no mutations are produced.
        assert!(evaluate(&w, history).is_empty());
    }

    // ------------------------------------------------------------------
    // 3. history_exactly_at_threshold_produces_no_mutations
    //
    // history.len() == min_age → every entry is protected.
    // ------------------------------------------------------------------
    #[rstest::rstest]
    #[test]
    fn history_exactly_at_threshold_produces_no_mutations() {
        // Given a worker keeping the last 100 entries and a history of exactly 100 user entries.
        let w = worker(100);
        let history = users(100);

        // When evaluating the history.
        // Then no mutations are produced.
        assert!(evaluate(&w, history).is_empty());
    }

    // ------------------------------------------------------------------
    // 4. history_one_over_threshold_prunes_oldest_pair
    //
    // Old tool pair (positions 0, 1) + 100 user entries = 102 entries.
    // min_age = 100 → prune_region_start = 102 - 100 = 2. Pair at 0,1 is
    // in prune region → both pruned (pair-atomic).
    // ------------------------------------------------------------------
    #[rstest::rstest]
    #[test]
    fn history_one_over_threshold_prunes_oldest_pair() {
        // Given a worker keeping the last 100 entries and a bash pair at the start of a 102-entry history.
        let w = worker(100);
        let mut history = Vec::new();

        // Old tool pair (positions 0, 1) — should be pruned.
        let p = bash_pair("tc-1", "ls", "out");
        history.push(p[0].clone());
        history.push(p[1].clone());
        let call_id = history[0].id.clone();
        let result_id = history[1].id.clone();

        // 100 user entries → total entries = 102. Prune region start = 2.
        // Pair at positions 0,1 is in the prune region.
        history.extend(users(100));

        // When evaluating the history.
        let mutations = evaluate(&w, history);

        let excluded = excluded_ids(&mutations);

        // Then only the bash pair is pruned.
        assert_eq!(mutations.len(), 2, "exactly the pair should be pruned");
        assert!(excluded.contains(&call_id));
        assert!(excluded.contains(&result_id));
    }

    // ------------------------------------------------------------------
    // 5. pair_atomicity_when_result_straddles_cutoff
    //
    // Fixture: 100 user entries + ToolCall + 99 user entries + ToolResult
    // = 201 entries total. With min_age = 100, prune_region_start = 101.
    // The call at index 100 is in the prune region (100 < 101); the
    // result at index 200 is inside the protection floor. Both must be
    // excluded (pair-atomic): the call is pruned because it's in the
    // prune region; the result is pruned because
    // `find_completed_matching_result` forwards from the call and finds
    // the matching result regardless of the protection boundary.
    // ------------------------------------------------------------------
    #[rstest::rstest]
    #[test]
    fn pair_atomicity_when_result_straddles_cutoff() {
        // Given a worker keeping the last 100 entries and a bash pair whose result falls on the kept side of the cutoff.
        let w = worker(100);
        let mut history = Vec::new();

        // 100 filler user entries (positions 0..=99).
        history.extend(users(100));

        // The tool call at index 100 (in prune region: 100 < start = 101).
        let call = ChatEntry::tool_call("tc-straddle", "bash", r#"{"command": "ls"}"#);
        let call_id = call.id.clone();
        history.push(call);

        // 99 more user entries (positions 101..=199).
        history.extend(users(99));

        // The matching result at index 200 (inside protection floor).
        // Still excluded because pair-atomicity pulls it in via the
        // forward scan from the call.
        let result =
            ChatEntry::tool_result("tc-straddle", "bash", "out", ToolResultStatus::Success);
        let result_id = result.id.clone();
        history.push(result);

        // When evaluating the history.
        let mutations = evaluate(&w, history);

        let excluded = excluded_ids(&mutations);

        // Then both the call and the result are pruned.
        assert!(
            excluded.contains(&call_id),
            "call must be excluded (in prune region)"
        );
        assert!(
            excluded.contains(&result_id),
            "result must be excluded (pair-atomic with pruned call)"
        );
    }

    // ------------------------------------------------------------------
    // 6. pair_at_protection_boundary_is_not_pruned
    //
    // Fixture: 100 user entries + call + result = 102 entries.
    // min_age = 100 → prune_region_start = 2. Loop runs `for i in 0..2`:
    // examines only the first two users, neither is a ToolCall, so no
    // mutations are emitted. The pair (positions 100, 101) is inside
    // the protection floor and never even examined.
    // ------------------------------------------------------------------
    #[rstest::rstest]
    #[test]
    fn pair_at_protection_boundary_is_not_pruned() {
        // Given a worker keeping the last 100 entries and a bash pair sitting exactly at the protection boundary.
        let w = worker(100);
        let mut history = Vec::new();

        // 100 user entries (positions 0..=99).
        history.extend(users(100));

        // Tool pair at positions 100, 101 — inside protection floor.
        let call = ChatEntry::tool_call("tc-boundary", "bash", r#"{"command": "ls"}"#);
        let call_id = call.id.clone();
        history.push(call);
        let result =
            ChatEntry::tool_result("tc-boundary", "bash", "out", ToolResultStatus::Success);
        let result_id = result.id.clone();
        history.push(result);

        // When evaluating the history.
        let mutations = evaluate(&w, history);

        let excluded = excluded_ids(&mutations);

        // Then no mutations are produced.
        assert!(
            !excluded.contains(&call_id),
            "call inside protection floor must not be pruned"
        );
        assert!(
            !excluded.contains(&result_id),
            "result inside protection floor must not be pruned"
        );
        assert!(mutations.is_empty());
    }

    // ------------------------------------------------------------------
    // 7. pending_result_pair_is_skipped
    // ------------------------------------------------------------------
    #[rstest::rstest]
    #[test]
    fn pending_result_pair_is_skipped() {
        // Given a worker keeping the last 100 entries and a bash pair whose result is still pending.
        let w = worker(100);
        let mut history = Vec::new();

        // Old pending pair at positions 0, 1.
        let p = bash_pending_pair("tc-pending", "ls");
        history.push(p[0].clone());
        history.push(p[1].clone());

        // Push the prune region past the pair.
        history.extend(users(100));

        // When evaluating.
        let mutations = evaluate(&w, history);

        // Then no mutations are produced.
        assert!(mutations.is_empty(), "pending pair must never be pruned");
    }

    // ------------------------------------------------------------------
    // 8. orphaned_call_with_no_result_is_skipped
    // ------------------------------------------------------------------
    #[rstest::rstest]
    #[test]
    fn orphaned_call_with_no_result_is_skipped() {
        // Given a worker keeping the last 100 entries and a bash call with no result.
        let w = worker(100);
        let mut history = Vec::new();

        let call = ChatEntry::tool_call("tc-orphan", "bash", r#"{"command": "ls"}"#);
        history.push(call);

        history.extend(users(100));

        // When evaluating.
        let mutations = evaluate(&w, history);

        // Then no mutations are produced.
        assert!(mutations.is_empty(), "orphaned call must not be pruned");
    }

    // ------------------------------------------------------------------
    // 9. already_excluded_call_does_not_get_duplicate_mutation
    //
    // Old pair where the call is already ForcedExclude but the result is
    // not. Expect exactly 1 mutation (for the result only).
    // ------------------------------------------------------------------
    #[rstest::rstest]
    #[test]
    fn already_excluded_call_does_not_get_duplicate_mutation() {
        // Given a worker keeping the last 100 entries and a bash pair whose call is already excluded.
        let w = worker(100);
        let mut history = Vec::new();

        let p = bash_pair("tc-1", "ls", "out");
        let mut call = p[0].clone();
        call.apply_context_override(
            ContextOverride::ForcedExclude,
            ChangeSource::Internal {
                label: "test".into(),
            },
        );
        let call_id = call.id.clone();
        history.push(call);
        let result = p[1].clone();
        let result_id = result.id.clone();
        history.push(result);

        history.extend(users(100));

        // When evaluating.
        let mutations = evaluate(&w, history);

        // Then only the non-excluded result mutates.
        assert_eq!(mutations.len(), 1, "only the non-excluded result mutates");
        let excluded = excluded_ids(&mutations);
        assert!(excluded.contains(&result_id));
        assert!(!excluded.contains(&call_id));
    }

    // ------------------------------------------------------------------
    // 9b. forced_included_call_does_not_get_mutation
    //
    // Same as test 9 but with ForcedInclude. The call is protected,
    // the result is not. Expect exactly 1 mutation (for the result only).
    // ------------------------------------------------------------------
    #[rstest::rstest]
    #[test]
    fn forced_included_call_does_not_get_mutation() {
        // Given a worker keeping the last 100 entries and a bash pair whose call is force-included.
        let w = worker(100);
        let mut history = Vec::new();

        let p = bash_pair("tc-1", "ls", "out");
        let mut call = p[0].clone();
        call.context_override = ContextOverride::ForcedInclude;
        let call_id = call.id.clone();
        history.push(call);
        let result = p[1].clone();
        let result_id = result.id.clone();
        history.push(result);

        history.extend(users(100));

        // When evaluating.
        let mutations = evaluate(&w, history);

        // Then only the non-protected result mutates.
        assert_eq!(mutations.len(), 1, "only the non-protected result mutates");
        let excluded = excluded_ids(&mutations);
        assert!(excluded.contains(&result_id));
        assert!(!excluded.contains(&call_id));
    }

    // ------------------------------------------------------------------
    // 10. min_age_clamped_to_1
    //
    // Config min_age = 0 (clamped to 1). Single complete pair = 2
    // entries. Prune region start = 2 - 1 = 1. Loop runs `for i in 0..1`,
    // examines the call. Forward scan finds the result at index 1.
    // Both halves excluded (pair-atomic).
    // ------------------------------------------------------------------
    #[rstest::rstest]
    #[test]
    fn min_age_clamped_to_1() {
        // Given a worker with min_age 0 (clamped to 1) and a single bash pair.
        let w = worker(0);
        let history: Vec<ChatEntry> = bash_pair("tc-clamp", "ls", "out").into();
        // 2 entries. min_age=0 → clamped to 1. Prune region starts at
        // index 1 (the result). Loop runs `for i in 0..1`, examines the
        // call. find_completed_matching_result finds the result at index 1.
        // Both excluded.
        // When evaluating.
        let mutations = evaluate(&w, history);

        // Then the pair is pruned.
        assert_eq!(
            mutations.len(),
            2,
            "with min_age clamped to 1, the only pair is pruned"
        );
    }

    // ------------------------------------------------------------------
    // 11. multiple_tool_pairs_all_pruned_when_old
    //
    // 5 tool pairs scattered in the first 100 positions of a 200-entry
    // history. All 5 should be excluded (10 mutations).
    // ------------------------------------------------------------------
    #[rstest::rstest]
    #[test]
    fn multiple_tool_pairs_all_pruned_when_old() {
        // Given a worker keeping the last 100 entries and 5 bash pairs in a 200-entry history.
        let w = worker(100);
        let mut history = Vec::new();

        // 5 tool pairs (10 entries) at the start.
        for i in 0..5 {
            let p = bash_pair(&format!("tc-{i}"), "ls", "out");
            history.push(p[0].clone());
            history.push(p[1].clone());
        }

        // 190 user entries to push the total to 200.
        history.extend(users(190));

        // When evaluating.
        let mutations = evaluate(&w, history);
        // 5 pairs * 2 mutations each = 10.
        // Then all 5 pairs are pruned.
        assert_eq!(
            mutations.len(),
            10,
            "all 5 old pairs must be pruned, 2 mutations each"
        );
    }

    // ------------------------------------------------------------------
    // 12. non_tool_entries_in_prune_window_are_not_targeted
    //
    // Build history with old user/assistant entries plus one tool pair.
    // Only the tool pair should be excluded; user/assistant entries in
    // the prune region must NOT receive SetContextOverride mutations.
    // ------------------------------------------------------------------
    #[rstest::rstest]
    #[test]
    fn non_tool_entries_in_prune_window_are_not_targeted() {
        // Given a worker keeping the last 100 entries, an old user entry, an old assistant entry, and an old bash pair.
        let w = worker(100);
        let mut history = Vec::new();

        // User and Assistant at the start.
        history.push(ChatEntry::user("old user"));
        let asst = ChatEntry::assistant("old assistant");
        let asst_id = asst.id.clone();
        history.push(asst);

        // Tool pair.
        let p = bash_pair("tc-mix", "ls", "out");
        history.push(p[0].clone());
        history.push(p[1].clone());

        // 100 user entries → total entries = 104, prune region covers
        // positions 0..=3 (user, assistant, call, result). Only the pair
        // (positions 2, 3) should mutate.
        history.extend(users(100));

        // When evaluating the history.
        let mutations = evaluate(&w, history);

        let excluded = excluded_ids(&mutations);

        // Then only the bash pair is pruned and the assistant entry is left alone.
        assert_eq!(mutations.len(), 2);
        assert!(
            !excluded.contains(&asst_id),
            "non-tool assistant entry must not be pruned"
        );
    }

    // ------------------------------------------------------------------
    // 13. min_age_zero_prunes_everything
    //
    // With min_age=0 every completed tool pair is eligible for pruning
    // (no protection). This is the back-compat baseline.
    #[rstest::rstest]
    #[test]
    fn min_age_zero_prunes_everything() {
        // Given a worker with min_age 0 and 3 completed bash pairs.
        let w = worker(0);
        let mut history = Vec::new();

        // 3 tool pairs (6 entries).
        for i in 0..3 {
            let p = bash_pair(&format!("tc-{i}"), "ls", "out");
            history.push(p[0].clone());
            history.push(p[1].clone());
        }

        // 10 trailing user entries so history.len() > 0.
        history.extend(users(10));

        // When evaluating.
        let mutations = evaluate(&w, history);
        // 3 pairs * 2 mutations each = 6.
        // Then all 3 pairs are pruned.
        assert_eq!(
            mutations.len(),
            6,
            "min_age=0 must permit pruning of all completed pairs"
        );
    }
}
