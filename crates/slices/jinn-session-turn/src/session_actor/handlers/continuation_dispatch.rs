//! The continuation dispatch: the actor-side half of context continuation.
//!
//! When the continuation gate fires at a model-request boundary, the
//! context is cleared in place and the continuation prompt replaces the
//! pending request. The two boundary shapes mirror the handoff's:
//!
//! - **Idle-direct** (`enqueue.rs`): the caller swaps the entry it was
//!   about to dispatch for the marker, and the gate lands that entry
//!   directly after the marker; the prompt's turn is its own turn, and
//!   nothing re-dispatches after it.
//! - **Resume** (`enqueue.rs`): the caller dispatches the marker in place
//!   of the resume; there is no entry to land, so the prompt is the whole
//!   first request.
//! - **Mid-loop** (`tool_calls.rs::continue_tool_loop`): the prompt joins
//!   the live turn through the existing tool-loop machinery, the clear
//!   runs before it, and the pending continuation dispatches within the
//!   same turn under a fresh stream.
//!
//! Unlike the handoff, there is no post-turn fold: the clear runs *before*
//! the prompt dispatches, because the whole point is that the prompt is
//! the first request on an empty context. So the only thing the
//! completion routing owes is the `Continue` ack on a mid-loop shape —
//! the tool loop resumes from the cleared context with no `Idle` or
//! `TurnCompleted` in between.
//!
//! The marker rides as its own `ChatEntryKind::Continuation` — default-
//! included (the model must see the prompt), visible in the transcript as
//! its own block, and never read as typed input or as a fired rule. Tools
//! stay callable: the continuation request is the one compaction-shaped
//! request that must *not* send `tool_choice = none`, because gathering
//! context from the transcript is the whole mechanism.
//!
//! **Where the triggering message lands.** An idle-direct fire is caused by
//! the user's own message, and that message lands in history directly after
//! the marker — the last entry of the continuation prompt's first request.
//! Nothing waits at the queue front: the prompt's instructions reach the
//! model with the new task already in frame, so the model reads the
//! transcript back *for* that task instead of resuming whichever older one
//! it finds. This is the deliberate difference from the handoff, whose
//! recap folds everything after it and so must re-dispatch the held entry.
//!
//! **Ordering with the handoff.** `[context_curation]`'s `strategy` names
//! the one gate that fires; the other is inert whatever its trigger says.
//! There is no ordering to settle, because one context is never both
//! summarized and cleared at one boundary.

use crate::session_actor::handlers::continuation::ContinuationDecision;
use crate::session_actor::handlers::continuation::build_clear_mutations;
use crate::session_actor::handlers::continuation::build_continuation_prompt;
use crate::session_actor::handlers::continuation::evaluate_continuation_gate;
use jinn_core_types::ChatEntry;
use jinn_kernel::common::actor_deps::BusPublish;
use jinn_preferences_config::schemas::ContextCurationConfig;
use jinn_preferences_config::schemas::ContextCurationStrategy;
use jinn_preferences_config::schemas::ContinuationConfig;
use jinn_preferences_config::schemas::HandoffCompactionConfig;

use super::handoff_dispatch::HandoffBoundary;

#[cfg(test)]
mod gate_tests;
#[cfg(test)]
mod prompt_tests;

/// Point-of-use prompt name for the continuation prompt.
const CONTINUATION_PROMPT_FILE: &str = "_continuation.md";

/// The shipped continuation prompt, compiled in as the last-good fallback.
///
/// The file in the user's prompts dir wins when present, so an edited
/// `_continuation.md` applies at the next continuation without a restart.
/// Unlike `_handoff.md`, a missing file never aborts launch: the
/// continuation is opt-in, and a user who never enabled it should not be
/// blocked by a resource it does not use.
static SHIPPED_CONTINUATION_PROMPT: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../../res/prompts/_continuation.md"
));

impl super::super::SessionPersistenceActor {
    /// The handoff section, when `[context_curation]`'s `strategy` selects
    /// it — the only condition under which the handoff gate consults the
    /// section at all. `None` means the handoff is inert at this boundary.
    pub(in crate::session_actor) fn selected_handoff_config(
        &self,
    ) -> Option<jinn_preferences_config::schemas::HandoffCompactionConfig> {
        let curation = self
            .services
            .config
            .get::<ContextCurationConfig>()
            .unwrap_or_default();
        (curation.strategy == ContextCurationStrategy::HandoffCompaction).then(|| {
            (*self
                .services
                .config
                .get::<HandoffCompactionConfig>()
                .unwrap_or_default())
            .clone()
        })
    }

    /// The continuation section, when `[context_curation]`'s `strategy`
    /// selects it — the only condition under which the continuation gate
    /// consults the section at all. `None` means the continuation is
    /// inert at this boundary.
    pub(in crate::session_actor) fn selected_continuation_config(
        &self,
    ) -> Option<ContinuationConfig> {
        let curation = self
            .services
            .config
            .get::<ContextCurationConfig>()
            .unwrap_or_default();
        (curation.strategy == ContextCurationStrategy::Continuation).then(|| {
            (*self
                .services
                .config
                .get::<ContinuationConfig>()
                .unwrap_or_default())
            .clone()
        })
    }

    /// Evaluates the continuation gate for one model-request boundary.
    ///
    /// On a fire, clears the context in place — every non-pinned entry
    /// excluded under the continuation worker, applied synchronously under
    /// one write guard so the dispatch that follows assembles the cleared
    /// context — pushes the marker, lands `lands_after_marker` directly
    /// after it (the user message that caused an idle-direct fire; the
    /// marker's prompt reaches the model with it as the request's last
    /// entry), marks the session continuation-pending, and records
    /// `loop_owed` for a [`HandoffBoundary::MidLoop`] fire. Returns the
    /// marker for the caller to dispatch instead, or `None` when the
    /// boundary dispatches normally.
    ///
    /// The handoff and continuation share the progress guard: after a
    /// clear, no second clear runs until a User or Intersession entry
    /// arrives — otherwise a work estimate still above the fire line
    /// would loop on the marker itself. The landed message is not that
    /// entry: it is the work the clear was made for, not work since it,
    /// so the guard is re-armed below it and holds until the prompt's turn
    /// settles.
    pub(in crate::session_actor) async fn continuation_marker_if_gated(
        &self,
        session_id: &jinn_core_types::SessionId,
        boundary: HandoffBoundary,
        lands_after_marker: Option<ChatEntry>,
    ) -> Option<ChatEntry> {
        // Only the selected strategy's gate fires; unselected, this
        // section is inert whatever its trigger says.
        let config = self.selected_continuation_config()?;
        let gate_input = {
            let mut state = self.state.write();
            let session = state.session_mut_or_create(session_id);
            if session.is_continuation_pending() {
                return None;
            }
            (session.work_size(),)
        };
        let (work_size,) = gate_input;

        let folded_since_last_user_turn = {
            self.state
                .read()
                .try_session(session_id)
                .is_some_and(jinn_kernel::ChatSessionState::folded_since_last_user_turn)
        };
        if folded_since_last_user_turn {
            tracing::warn!(
                session_id = %session_id,
                "continuation refused: no User or Intersession entry since the previous clear or fold"
            );
            return None;
        }

        if evaluate_continuation_gate(&config, work_size) != ContinuationDecision::Fire {
            return None;
        }

        let template = self.current_continuation_prompt();
        let prompt = build_continuation_prompt(&template, session_id);

        // The clear and the marker land under one write guard. The
        // mutation batch carries the continuation worker name, so the
        // drain invalidates the cached size pair — the gate reads no work
        // size until the next honest recalc, and cannot re-fire on the
        // pre-clear total.
        let marker = self.state.with_session(|view| {
            let session = view.session.map().get_or_create(session_id);
            let history = session.history().to_vec();
            let mutations = build_clear_mutations(&history);
            session.queue_mutations(mutations);
            let (_, changed) = session.drain_and_apply_pending_mutations();
            session.begin_continuation();
            if boundary == HandoffBoundary::MidLoop {
                session.set_continuation_loop_owed();
            }
            // The marker counts what the clear actually took out — the
            // history editor may refuse a chunk by precedence (a user
            // forced it in), and the header must not claim more than
            // the model lost.
            let marker = ChatEntry::continuation(prompt, changed.len());
            session.push_entry(marker.clone());
            if let Some(entry) = lands_after_marker {
                session.push_entry(entry);
            }
            // Arming the progress guard comes after the marker and the
            // landed message: a pushed User entry re-arms it
            // (`note_user_turn_for_fold`), and the triggering message is
            // not new work since the clear — it is what the clear was
            // for. Armed here, the guard refuses the next boundary until
            // a User or Intersession entry arrives after the prompt's
            // turn settles.
            session.set_last_fold_gathered();
            (marker, changed)
        });
        let (marker, changed) = marker;

        tracing::info!(
            session_id = %session_id,
            boundary = ?boundary,
            excluded = changed.len(),
            "continuation gate fired: context cleared, dispatching the continuation prompt"
        );
        // One event per changed entry, below the guard: the reconcile a
        // push-only page runs from, the same announce the handoff fold and
        // the `R` reset publish.
        for entry_id in changed {
            self.publish(jinn_context_assembly_msg::ContextOverrideChanged {
                session_id: session_id.clone(),
                entry_id,
            })
            .await;
        }
        Some(marker)
    }

    /// The continuation prompt: re-read at point of use from the user's
    /// prompts dir, falling back to the shipped copy.
    pub(in crate::session_actor) fn current_continuation_prompt(&self) -> String {
        jinn_common::system_resource::try_load_system_resource(
            CONTINUATION_PROMPT_FILE,
            &self.services.paths.prompts_dir().as_marked_path(),
        )
        .filter(|text| !text.trim().is_empty())
        .unwrap_or_else(|| SHIPPED_CONTINUATION_PROMPT.to_owned())
    }
}
