//! Settle: what happens when a turn's work set empties.
//!
//! The ledger emits exactly one settlement per round — a settled entry is
//! swept, so later acks refuse and later closes return `None` — so this
//! module runs exactly once per turn end, whichever site observed it.
//! `Continue` dispatches the tool loop's next round; `End` applies the
//! `Idle` projection, folds a pending handoff on success, and publishes
//! `TurnCompleted` with the outcome derived from the history tail; `Cancel`
//! sweeps still-pending results to failure and publishes `Canceled`.

use jinn_core_types::SessionId;
use jinn_core_types::turn_identity::TurnToken;
use jinn_kernel::common::actor_deps::BusPublish;
use jinn_kernel::common::turn_ledger::Next;
use jinn_session_msg::{TurnCompleted, TurnOutcome};
use jinn_turn_coordinator_msg::{SettlementOutcome, SettleTurnHistory};

use super::super::coordinator_actor::CoordinatorActor;
use super::dispatch::Dispatch;

impl CoordinatorActor {
    /// Applies a turn settlement: the one routine every settle site runs.
    pub(in crate) async fn settle(&self, session_id: &SessionId, turn: TurnToken, next: Next) {
        tracing::info!(session_id = %session_id, turn = %turn.get(), next = ?next, "turn work settled");
        match next {
            Next::Continue => self.continue_tool_loop(session_id, turn).await,
            Next::End => self.settle_end(session_id, turn).await,
            Next::Cancel => self.settle_cancel(session_id, turn).await,
        }
    }

    /// The tool loop's next round: the fold a mid-loop recap owes, the
    /// pending mutations, the tool-loop-disabled check, the handoff and
    /// continuation gates, then the continuation dispatch.
    pub(in crate) async fn continue_tool_loop(&self, session_id: &SessionId, turn: TurnToken) {
        if self.turns.get(session_id).handoff_pending {
            self.run_handoff_fold(session_id, turn).await;
        }
        if self.turns.with(session_id, |flags| std::mem::take(&mut flags.tool_loop_disabled)) {
            // A judge verdict ended the loop: retire the stream and end the
            // turn here, with the work set empty by construction.
            if let Some(_settlement) = self.services.turn_ledger.finish_streaming(session_id) {
                // Boxed for the type-level cycle `settle` → here → `settle`.
                Box::pin(self.settle(session_id, turn, Next::End)).await;
            }
            return;
        }
        // The continuation's pre-dispatch history steps are the session
        // actor's: apply pending mutations and drain steering, then adopt
        // the model's transcript edit and report the Freehand footer. The
        // footer's arrival continues the dispatch below — both commands
        // ride one mailbox, so the drain lands before the adoption.
        self.publish(jinn_turn_coordinator_msg::DrainPendingMutations { session_id: session_id.clone(), turn }).await;
        self.publish(jinn_turn_coordinator_msg::AdoptTranscriptEdit { session_id: session_id.clone(), turn }).await;
    }

    /// The footer for this continuation arrived: the transcript edit is
    /// adopted and the mutations drained. Evaluate the two gates and
    /// dispatch the continuation with the footer decorating its request.
    pub(in crate) async fn on_continuation_footer(&self, msg: &jinn_turn_coordinator_msg::ContinuationFooter) {
        let (session_id, turn) = (&msg.session_id, msg.turn);
        let continued = self.continuation_marker_if_gated(session_id, turn, jinn_turn_coordinator_msg::Boundary::MidLoop, None).await;
        if !continued {
            // When the gate pushes its nudge and holds the replaced
            // request, the recap dispatches below in its place.
            let _ = self.handoff_nudge_if_gated(session_id, turn, jinn_turn_coordinator_msg::Boundary::MidLoop, None).await;
        }
        // Boxed: a continuation that fails to assemble settles through
        // `Next::End`, which never re-enters a dispatch — but the
        // type-level cycle `settle` → here → `dispatch` → settle needs one
        // boxed edge, and this is the edge that closes it.
        Box::pin(self.dispatch_with_footer(session_id, Dispatch::ToolContinuation, msg.footer.clone())).await;
    }

    /// `Next::End`: the `Idle` projection, the fold a successful recap owes,
    /// `TurnCompleted` with the tail-derived outcome.
    async fn settle_end(&self, session_id: &SessionId, turn: TurnToken) {
        let outcome = self.outcome_from_history(session_id);
        self.publish(SettleTurnHistory { session_id: session_id.clone(), turn, outcome: match outcome {
            TurnOutcome::Succeeded => SettlementOutcome::Succeeded,
            TurnOutcome::Error => SettlementOutcome::Error,
            // The tail-derived outcome never names these at an `End` settle:
            // a cancel settles through `Cancel`, and the non-terminal
            // outcomes never settle at all.
            TurnOutcome::Canceled | TurnOutcome::RuleIntercepted | TurnOutcome::LoopRetried => SettlementOutcome::Error,
        }}).await;
        self.projection_to_idle(session_id).await;
        self.turns.remove(session_id);
        self.publish(TurnCompleted { session_id: session_id.clone(), turn, outcome }).await;
    }

    /// `Next::Cancel`: the buffered-work drain the ESC-ESC asked for, the
    /// sweep, the `Idle` projection, `TurnCompleted(Canceled)`.
    async fn settle_cancel(&self, session_id: &SessionId, turn: TurnToken) {
        let drain_requested = self.turns.with(session_id, |flags| std::mem::take(&mut flags.pending_cancel_drain));
        self.publish(SettleTurnHistory { session_id: session_id.clone(), turn, outcome: SettlementOutcome::Canceled }).await;
        if drain_requested {
            self.publish(jinn_turn_coordinator_msg::DrainCancelledWork { session_id: session_id.clone(), turn }).await;
        }
        self.projection_to_idle(session_id).await;
        self.turns.remove(session_id);
        self.publish(TurnCompleted { session_id: session_id.clone(), turn, outcome: TurnOutcome::Canceled }).await;
    }

    /// Writes the `Idle` projection and broadcasts the phase change — the
    /// projection half of the ledger's settle, which the queue drain and
    /// every display read.
    pub(in crate) async fn projection_to_idle(&self, session_id: &SessionId) {
        let (old, new) = self.state.with_session(|view| {
            let session = view.session.map().get_or_create(session_id);
            let old = session.phase();
            session.settle_to_idle();
            session.clear_stream_generation();
            (old, session.phase())
        });
        if old != new {
            jinn_kernel::common::phase_events::publish_phase_change(self.bus(), session_id, old, new).await;
        }
    }

    /// The outcome the history tail names, read fresh at settle time.
    fn outcome_from_history(&self, session_id: &SessionId) -> TurnOutcome {
        self.state.with_session(|view| {
            let session = view.session.map().get_or_create(session_id);
            match session.history().last().map(|e| &e.kind) {
                Some(jinn_core_types::ChatEntryKind::Error(text)) if text == "Cancelled" => TurnOutcome::Canceled,
                Some(jinn_core_types::ChatEntryKind::Error(_)) => TurnOutcome::Error,
                Some(_) | None => TurnOutcome::Succeeded,
            }
        })
    }
}
