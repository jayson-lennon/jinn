//! Context continuation — the gate and the clear.
//!
//! The alternative to handoff compaction. Where the handoff asks the
//! session model to compress the conversation into one recap and folds
//! everything else away, continuation clears the context outright and
//! asks the model to continue the session by its id: every non-pinned
//! entry is excluded, nothing is summarized, and the model gathers what it
//! needs from the transcript with tools. The user's transcript is
//! untouched — the clear is a context override, not a deletion.
//!
//! - **Gate** ([`evaluate_continuation_gate`]): the same work-token
//!   measure the handoff gate reads, against the continuation section's
//!   own trigger.
//! - **Clear** ([`build_clear_mutations`]): worker-sourced `ForcedExclude`
//!   on every non-pinned, not-yet-excluded entry, under the continuation
//!   worker name. The history editor keeps a pinned entry in and lets
//!   this source through a user force-include: a soft pin holds against
//!   the auto-pruners, which trim, and a clear rebuilds the context.
//!
//! Both pieces are pure. The session actor wires them at the request
//! boundary (`handoff_dispatch.rs`'s twin, `continuation_dispatch.rs`).

use jinn_core_types::{ChangeSource, ChatEntry, ContextOverride, HistoryMutation};
use jinn_preferences_config::schemas::ContinuationConfig;

/// The worker name the clear stamps on its mutations.
///
/// Must match `is_compaction_sourced` in `jinn-session-state`: that
/// predicate is what invalidates the session's cached size pair after the
/// clear, and a name it does not know would let the gate re-fire on the
/// stale pre-clear size.
pub(crate) const CONTINUATION_WORKER: &str = "continuation";

/// The gate's decision for one model-request boundary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContinuationDecision {
    /// Fire: clear the context and dispatch the continuation prompt in
    /// place of the pending request.
    Fire,
    /// Below the trigger, disabled, or no honest size — dispatch normally.
    Pass,
}

/// Evaluates the continuation gate for one model-request boundary.
///
/// Fires when the estimated accumulated **work** — the same
/// `work_size` the handoff gate reads, the assembled estimate minus the
/// constant floor — meets the continuation section's trigger. `None`
/// work size is a pass, never a guess.
#[must_use]
pub fn evaluate_continuation_gate(
    config: &ContinuationConfig,
    work_size: Option<u32>,
) -> ContinuationDecision {
    let Some(trigger) = config.resolve_trigger() else {
        return ContinuationDecision::Pass;
    };
    let Some(work) = work_size else {
        return ContinuationDecision::Pass;
    };
    if work >= trigger {
        ContinuationDecision::Fire
    } else {
        ContinuationDecision::Pass
    }
}

/// Whether the clear leaves `entry` in context.
///
/// Pins are the user's explicit keep-signal and outrank everything;
/// already-excluded entries are skipped so a re-run is a no-op on them.
/// A user force-include is not protected: it is a soft pin that holds an
/// entry against the auto-pruners, and a clear rebuilds the context.
#[must_use]
pub fn is_clear_protected(entry: &ChatEntry) -> bool {
    entry.pin_position.is_some() || entry.context_override == ContextOverride::ForcedExclude
}

/// Builds the clear's mutation batch: worker-sourced `ForcedExclude` on
/// every non-pinned, not-yet-excluded entry.
///
/// A user force-include is not filtered here because the clear is meant to
/// exclude it: the editor admits a compaction's exclude past a soft pin
/// and still refuses it past an actual pin, so a pin's refusal lands in
/// the one place that owns precedence and the audit trail records it.
#[must_use]
pub fn build_clear_mutations(history: &[ChatEntry]) -> Vec<HistoryMutation> {
    let source = ChangeSource::Worker {
        name: CONTINUATION_WORKER.to_owned(),
    };
    history
        .iter()
        .filter(|entry| !is_clear_protected(entry))
        .map(|entry| HistoryMutation::SetContextOverride {
            entry_id: entry.id.clone(),
            value: ContextOverride::ForcedExclude,
            source: source.clone(),
        })
        .collect()
}

/// Renders the continuation prompt for one session.
///
/// The prompt file carries `{session_id}` placeholders; every occurrence
/// is replaced with the session's id so the model can address it in
/// `session_fetch` and `session_search`.
#[must_use]
pub fn build_continuation_prompt(
    template: &str,
    session_id: &jinn_core_types::SessionId,
) -> String {
    template.replace("{session_id}", &session_id.to_string())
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
    use jinn_core_types::PinPosition;

    fn triggered(trigger: usize) -> ContinuationConfig {
        ContinuationConfig {
            workset_trigger_tokens: Some(trigger),
        }
    }

    #[rstest::rstest]
    fn gate_fires_at_or_past_the_trigger() {
        // Given a continuation trigger of 600 work tokens and a 600-token reading.
        // When evaluating.
        // Then it fires — the line is inclusive, as the handoff's is.
        assert_eq!(
            evaluate_continuation_gate(&triggered(600), Some(600)),
            ContinuationDecision::Fire
        );
        assert_eq!(
            evaluate_continuation_gate(&triggered(600), Some(601)),
            ContinuationDecision::Fire
        );
    }

    #[rstest::rstest]
    fn gate_passes_below_the_trigger_when_disabled_or_unmeasured() {
        // Given a below-trigger reading, a disabled section, and no reading at all.
        // When evaluating each.
        // Then each passes — none is a guess.
        assert_eq!(
            evaluate_continuation_gate(&triggered(600), Some(599)),
            ContinuationDecision::Pass
        );
        assert_eq!(
            evaluate_continuation_gate(&ContinuationConfig::default(), Some(9_999)),
            ContinuationDecision::Pass
        );
        assert_eq!(
            evaluate_continuation_gate(&triggered(600), None),
            ContinuationDecision::Pass
        );
    }

    #[rstest::rstest]
    fn clear_excludes_every_non_pinned_entry_and_nothing_else() {
        // Given two plain entries, one pinned top, one already excluded.
        let mut pinned = ChatEntry::user("keep me");
        pinned.pin_position = Some(PinPosition::Top);
        let mut excluded = ChatEntry::user("already out");
        excluded.context_override = ContextOverride::ForcedExclude;
        let history = vec![
            ChatEntry::user("one"),
            pinned,
            ChatEntry::assistant("two"),
            excluded,
        ];

        // When building the clear.
        let mutations = build_clear_mutations(&history);

        // Then exactly the two plain entries are excluded, worker-sourced.
        let ids: Vec<_> = mutations
            .iter()
            .map(|m| match m {
                HistoryMutation::SetContextOverride { entry_id, .. } => entry_id.clone(),
                other => panic!("unexpected mutation {other:?}"),
            })
            .collect();
        assert_eq!(ids, vec![history[0].id.clone(), history[2].id.clone()]);
        for m in &mutations {
            let HistoryMutation::SetContextOverride { value, source, .. } = m else {
                unreachable!()
            };
            assert_eq!(*value, ContextOverride::ForcedExclude);
            assert_eq!(
                *source,
                ChangeSource::Worker {
                    name: CONTINUATION_WORKER.to_owned()
                }
            );
        }
    }

    #[rstest::rstest]
    fn prompt_carries_the_session_id_at_every_placeholder() {
        // Given a template naming the session twice.
        let id = jinn_core_types::SessionId::new();

        // When rendering.
        let prompt = build_continuation_prompt(
            "Continue session {session_id}. Search {session_id} if asked.",
            &id,
        );

        // Then both occurrences are the id and no placeholder remains.
        assert_eq!(
            prompt,
            format!("Continue session {id}. Search {id} if asked.")
        );
        assert!(!prompt.contains("{session_id}"));
    }
}
