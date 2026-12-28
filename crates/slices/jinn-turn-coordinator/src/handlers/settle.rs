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
use jinn_turn_coordinator_msg::{HistoryFolded, SettleTurnHistory, SettlementOutcome};

use super::super::coordinator_actor::CoordinatorActor;

/// The fact that emptied a turn's work set.
#[derive(Debug, Clone, Copy)]
pub(crate) enum SettleSource {
    /// A stream completion the session actor also folds into history.
    Completion,
    /// A tool call's result closed the last open call.
    ToolClose,
}
use super::dispatch::Dispatch;

impl CoordinatorActor {
    /// Applies a turn settlement: the one routine every settle site runs.
    /// Settles a turn whose work set emptied. `End` and `Cancel` reached
    /// through a stream completion wait on the session actor's history
    /// fold: `End` reads the tail it writes and `Cancel` clears the
    /// generation it finalizes against. A settle reached through a tool
    /// call's close has no fold to wait for, so it runs at once.
    pub(crate) async fn settle(
        &self,
        session_id: &SessionId,
        turn: TurnToken,
        settlement: &jinn_kernel::common::turn_ledger::Settlement,
        source: SettleSource,
    ) {
        tracing::info!(session_id = %session_id, turn = %turn.get(), next = ?settlement.next, "turn work settled");
        match (source, settlement.next) {
            (SettleSource::Completion, Next::End | Next::Cancel) => {
                self.pending_settles
                    .lock()
                    .insert((session_id.clone(), turn), settlement.next);
            }
            (SettleSource::Completion, Next::Continue) | (SettleSource::ToolClose, _) => {
                self.settle_now(session_id, turn, settlement.next).await;
            }
        }
    }

    /// The session actor's fold has landed: a settle staged for this turn
    /// runs now, against a history tail that names the turn's end.
    pub(crate) async fn on_history_folded(&self, msg: &HistoryFolded) {
        let Some(next) = self
            .pending_settles
            .lock()
            .remove(&(msg.session_id.clone(), msg.turn))
        else {
            tracing::debug!(session_id = %msg.session_id, turn = %msg.turn.get(), "history folded with no staged settle");
            return;
        };
        self.settle_now(&msg.session_id, msg.turn, next).await;
    }

    pub(crate) async fn settle_now(&self, session_id: &SessionId, turn: TurnToken, next: Next) {
        match next {
            Next::Continue => self.continue_tool_loop(session_id, turn).await,
            Next::End => self.settle_end(session_id, turn).await,
            Next::Cancel => self.settle_cancel(session_id, turn).await,
        }
    }

    /// The tool loop's next round: the fold a mid-loop recap owes, the
    /// pending mutations, the tool-loop-disabled check, the handoff and
    /// continuation gates, then the continuation dispatch.
    pub(crate) async fn continue_tool_loop(&self, session_id: &SessionId, turn: TurnToken) {
        if self.turns.get(session_id).handoff_pending {
            self.run_handoff_fold(session_id, turn).await;
        }
        // The continuation's pre-dispatch history steps are the session
        // actor's: apply pending mutations and drain steering, then adopt
        // the model's transcript edit and report the Freehand footer. The
        // footer's arrival continues the dispatch below — both commands
        // ride one mailbox, so the drain lands before the adoption.
        self.publish(jinn_turn_coordinator_msg::DrainPendingMutations {
            session_id: session_id.clone(),
            turn,
        })
        .await;
        self.publish(jinn_turn_coordinator_msg::AdoptTranscriptEdit {
            session_id: session_id.clone(),
            turn,
        })
        .await;
    }

    /// The footer for this continuation arrived: the transcript edit is
    /// adopted and the mutations drained. Evaluate the two gates and
    /// dispatch the continuation with the footer decorating its request.
    /// The session actor drained the pending mutations and adopted the
    /// edit. The gates run now, on the history they will decorate: one
    /// that fires publishes its `Fire*`, and the continuation stages when
    /// the session actor reports the write landed. None firing stages at
    /// once.
    pub(crate) async fn on_continuation_prepared(
        &self,
        msg: &jinn_turn_coordinator_msg::ContinuationPrepared,
    ) {
        let (session_id, turn) = (&msg.session_id, msg.turn);
        let boundary = jinn_turn_coordinator_msg::Boundary::MidLoop;
        if self
            .continuation_marker_if_gated(session_id, turn, boundary, None)
            .await
            || self
                .handoff_nudge_if_gated(session_id, turn, boundary, None)
                .await
        {
            return;
        }
        self.stage_continuation(session_id, turn).await;
    }

    /// A fired gate's history half is in history. The continuation
    /// assembles against it.
    /// The gate's history half has landed — the marker, and for an
    /// idle-direct fire the user entry it replaced, are in history — so the
    /// dispatch the fire replaced runs now, against a history that holds
    /// them. The boundary names which: an idle-direct fire resumes the
    /// turn's own request; a mid-loop fire is the tool loop's continuation.
    /// This is the one place a fired gate dispatches from: the fire's
    /// caller returns at the fire, so no dispatch assembles before the
    /// marker lands.
    pub(crate) async fn on_gate_landed(&self, msg: &jinn_turn_coordinator_msg::GateLanded) {
        let dispatch = match msg.boundary {
            jinn_turn_coordinator_msg::Boundary::IdleDirect => Dispatch::Resume,
            jinn_turn_coordinator_msg::Boundary::MidLoop => Dispatch::ToolContinuation,
        };
        self.dispatch(&msg.session_id, dispatch).await;
    }

    /// Admits the continuation against the live turn and stages it: the
    /// request is assembled, receipted, and held for its footer.
    async fn stage_continuation(&self, session_id: &SessionId, _turn: TurnToken) {
        self.dispatch_with_footer(session_id, Dispatch::ToolContinuation)
            .await;
    }

    /// The continuation's footer, read after its receipt landed so `<t>`
    /// counts the request being made. The staged request sends decorated.
    pub(crate) async fn on_continuation_footer(
        &self,
        msg: &jinn_turn_coordinator_msg::ContinuationFooter,
    ) {
        let (session_id, turn) = (&msg.session_id, msg.turn);
        let Some(staged) = self
            .pending_sends
            .lock()
            .remove(&(session_id.clone(), turn))
        else {
            tracing::debug!(session_id = %session_id, turn = %turn.get(), "continuation footer for a turn with nothing staged; nothing sends");
            return;
        };
        self.send(session_id, staged, msg.footer.clone()).await;
    }

    /// The history half is one command so the session actor does drain,
    /// sweep, and the `Idle` edge in one handler — a separate drain raced
    /// the idle transition's re-dispatch across the two mailboxes.
    pub(crate) async fn settle_history(
        &self,
        session_id: &SessionId,
        turn: TurnToken,
        outcome: SettlementOutcome,
        drain_to_input: bool,
    ) {
        self.publish(SettleTurnHistory {
            session_id: session_id.clone(),
            turn,
            outcome,
            drain_to_input,
        })
        .await;
        self.turns.remove(session_id);
    }

    /// `Next::End`: the history half, then `TurnCompleted` with the
    /// tail-derived outcome.
    async fn settle_end(&self, session_id: &SessionId, turn: TurnToken) {
        let outcome = self.outcome_from_history(session_id);
        // The tail-derived outcome names `Succeeded` or `Error` at an `End`
        // settle; a cancel settles through `Cancel`, and the non-terminal
        // outcomes never settle at all. Anything else still lands as an
        // error so the history half never silently succeeds.
        let settlement = match outcome {
            TurnOutcome::Succeeded => SettlementOutcome::Succeeded,
            _ => SettlementOutcome::Error,
        };
        self.settle_history(session_id, turn, settlement, false)
            .await;
        self.publish(TurnCompleted {
            session_id: session_id.clone(),
            turn,
            outcome,
        })
        .await;
    }

    /// `Next::Cancel`: the history half, carrying the ESC-ESC's drain
    /// request, then `TurnCompleted(Canceled)`.
    async fn settle_cancel(&self, session_id: &SessionId, turn: TurnToken) {
        let drain_requested = self.turns.with(session_id, |flags| {
            std::mem::take(&mut flags.pending_cancel_drain)
        });
        self.settle_history(
            session_id,
            turn,
            SettlementOutcome::Canceled,
            drain_requested,
        )
        .await;
        self.publish(TurnCompleted {
            session_id: session_id.clone(),
            turn,
            outcome: TurnOutcome::Canceled,
        })
        .await;
    }
    /// The outcome the history tail names, read fresh at settle time.
    fn outcome_from_history(&self, session_id: &SessionId) -> TurnOutcome {
        self.state.with_session(|view| {
            let session = view.session.map().get_or_create(session_id);
            outcome_from_last_entry(session.history().last())
        })
    }
}

/// The outcome a history's last entry names: the literal "Cancelled" is a
/// cancel, any other error a failure, everything else — and no entry at
/// all — a success.
pub(crate) fn outcome_from_last_entry(last: Option<&jinn_core_types::ChatEntry>) -> TurnOutcome {
    match last.map(|e| &e.kind) {
        Some(jinn_core_types::ChatEntryKind::Error(text)) if text == "Cancelled" => {
            TurnOutcome::Canceled
        }
        Some(jinn_core_types::ChatEntryKind::Error(_)) => TurnOutcome::Error,
        Some(_) | None => TurnOutcome::Succeeded,
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::panic, reason = "test assertions")]
    use super::outcome_from_last_entry;
    use jinn_core_types::{ChatEntry, ChatEntryKind};

    #[rstest::rstest]
    #[case(ChatEntryKind::Error("Cancelled".to_owned()), jinn_session_msg::TurnOutcome::Canceled)]
    #[case(ChatEntryKind::Error("provider unreachable".to_owned()), jinn_session_msg::TurnOutcome::Error)]
    #[case(ChatEntryKind::Assistant("done".to_owned()), jinn_session_msg::TurnOutcome::Succeeded)]
    #[case(ChatEntryKind::System("note".to_owned()), jinn_session_msg::TurnOutcome::Succeeded)]
    fn outcome_from_history_reads_the_last_entry(
        #[case] last_kind: ChatEntryKind,
        #[case] expected: jinn_session_msg::TurnOutcome,
    ) {
        // Given a history whose last entry carries the terminal kind.
        let entry = ChatEntry {
            kind: last_kind,
            ..ChatEntry::assistant("base")
        };

        // When the outcome is derived from that entry.
        let outcome = outcome_from_last_entry(Some(&entry));

        // Then it matches the policy: the literal "Cancelled" is a cancel,
        // any other error is a failure, everything else succeeded.
        assert_eq!(outcome, expected);
    }

    #[rstest::rstest]
    #[test]
    fn outcome_from_empty_history_is_success() {
        // Given a session with no entries at all.

        // When the outcome is derived.
        let outcome = outcome_from_last_entry(None);

        // Then the turn counts as succeeded — no error means no failure.
        assert_eq!(outcome, jinn_session_msg::TurnOutcome::Succeeded);
    }
}
