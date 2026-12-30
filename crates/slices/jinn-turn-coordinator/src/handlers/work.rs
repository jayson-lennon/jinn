//! Work: the facts that change a turn's work set.
//!
//! A stream completion retires the turn's stream and records what happens
//! when the work set empties; a tool completion closes a call; a batch
//! registration opens calls. The ledger is linearized under one lock per
//! operation and emits exactly one settlement per round; this module
//! observes each and runs the settle.

use jinn_core_types::turn_identity::TurnToken;
use jinn_inference_msg::{StreamCompleted, StreamCompletedReason};
use jinn_kernel::common::actor_deps::BusPublish;
use jinn_kernel::common::turn_ledger::Next;
use jinn_turn_coordinator_msg::{RegisterToolBatch, ToolBatchRegistered};

use super::super::coordinator_actor::CoordinatorActor;
use super::settle::SettleSource;

impl CoordinatorActor {
    /// A provider stream completed: route by reason.
    ///
    /// The session actor folds the history half on the same message; this
    /// side owns the ledger ack and what follows. An intercept, a loop, or
    /// a retryable error does not end the turn — each rewinds and resumes,
    /// or defers to the provider-error watchdog — and every other reason
    /// retires the stream with the intent its shape records.
    pub(crate) async fn on_stream_completed(&self, event: &StreamCompleted) {
        // Stale-generation guard: a completion from an aborted prior stream
        // (a retry re-dispatched while the old task was still alive) predates
        // the live generation's stamp. The session actor's fold drops it on
        // the same comparison; the ledger must not ack what history refused.
        if let Some(active) = self
            .state
            .read()
            .try_session(&event.session_id)
            .and_then(jinn_kernel::ChatSessionState::stream_dispatched_at)
            && event.dispatched_at < active
        {
            tracing::warn!(
                session_id = %event.session_id,
                event_dispatched_at = %event.dispatched_at,
                active_dispatched_at = %active,
                reason = ?event.reason,
                "dropping stale StreamCompleted from superseded stream generation"
            );
            return;
        }
        match event.reason {
            StreamCompletedReason::RuleIntercept => {
                self.on_rule_intercept(event).await;
                return;
            }
            StreamCompletedReason::RepetitionLoop => {
                self.on_loop_retry(event).await;
                return;
            }
            StreamCompletedReason::Error
                if event.retryable && self.defer_provider_error_settle(event) =>
            {
                return;
            }
            _ => {}
        }
        let tool_call_ids = event
            .tool_calls
            .as_ref()
            .map_or_default(|calls| calls.iter().map(|c| c.id.clone()).collect());
        let next = self.next_for_completion(event);
        if next == Next::Continue && self.turns.get(&event.session_id).continuation_loop_owed {
            // The continuation prompt's stream reached a terminal outcome
            // mid-loop: its flag must not survive into the resumed loop,
            // where a stale pending flag would read as a second
            // continuation in flight and silence the handoff gate.
            self.turns.with(&event.session_id, |flags| {
                flags.continuation_pending = false;
                flags.continuation_loop_owed = false;
            });
        }
        match self.services.turn_ledger.ack_stream_with_calls(
            &event.session_id,
            &event.turn,
            &event.stream,
            next,
            tool_call_ids,
        ) {
            Err(refused) => {
                tracing::debug!(session_id = %event.session_id, turn = ?event.turn, reason = ?refused, "StreamCompleted refused by the turn ledger; no settle");
            }
            Ok(Some(settlement)) => {
                self.settle(
                    &event.session_id,
                    event.turn,
                    &settlement,
                    SettleSource::Completion,
                )
                .await;
            }
            Ok(None) => {}
        }
    }

    /// What the turn wants when a completed stream's work empties.
    fn next_for_completion(&self, event: &StreamCompleted) -> Next {
        let flags = self.turns.get(&event.session_id);
        match event.reason {
            // A tool-use completion always continues the loop: the calls are
            // open work now, whichever round asked for them.
            StreamCompletedReason::ToolUse => Next::Continue,
            // A recap that succeeded mid-loop is a loop round, not a turn
            // boundary: the fold is the live turn's next continuation.
            StreamCompletedReason::Finished
                if flags.handoff_pending && flags.handoff_continuation_owed =>
            {
                Next::Continue
            }
            // A context continuation that finished mid-loop resumes the
            // loop the same way.
            StreamCompletedReason::Finished
                if flags.continuation_pending && flags.continuation_loop_owed =>
            {
                Next::Continue
            }
            _ => Next::End,
        }
    }

    /// Whether a retryable error's settle defers to the provider-error
    /// watchdog: the same turn must still be live, not draining, with a
    /// stream in flight and the session reading a working phase.
    pub(crate) fn defer_provider_error_settle(&self, event: &StreamCompleted) -> bool {
        let turn_live = self
            .services
            .turn_ledger
            .live(&event.session_id)
            .is_some_and(|t| t.stream.is_some() && !t.draining);
        let admitted = turn_live
            && self
                .state
                .read()
                .session
                .get(&event.session_id)
                .is_some_and(|session| {
                    session.phase().is_working() && session.has_in_flight_stream()
                });
        if admitted {
            tracing::info!(session_id = %event.session_id, "provider error deferred: holding the turn for the watchdog's retry");
        } else {
            tracing::debug!(session_id = %event.session_id, "retryable error completion not deferrable; settling ordinarily");
        }
        admitted
    }

    /// The orchestrator's registration ask before it runs a batch: the
    /// calls join the turn's open work in one ledger operation, and the
    /// answer tells the orchestrator to run them. A refused registration
    /// publishes nothing, so the batch never runs.
    pub(crate) async fn on_register_tool_batch(&self, msg: &RegisterToolBatch) {
        match self.services.turn_ledger.register_and_dispatch(
            &msg.session_id,
            &msg.turn,
            msg.call_ids.clone(),
            || (),
        ) {
            Ok(()) => {
                self.publish(ToolBatchRegistered {
                    session_id: msg.session_id.clone(),
                    turn: msg.turn,
                    call_ids: msg.call_ids.clone(),
                })
                .await;
            }
            Err(refused) => {
                tracing::info!(session_id = %msg.session_id, turn = %msg.turn.get(), reason = ?refused, "tool batch refused registration; the batch must not run");
            }
        }
    }

    /// A tool call's result landed: close it, and settle if the work set
    /// emptied. A completion the ledger never admitted names a call that
    /// was never registered, so the close no-ops.
    pub(crate) async fn on_tool_execution_completed(
        &self,
        session_id: &jinn_core_types::SessionId,
        tool_call_id: &jinn_core_types::ToolCallId,
    ) {
        let turn = self.services.live_turn_token(session_id);
        if let Some(settlement) = self
            .services
            .turn_ledger
            .close_call(session_id, tool_call_id)
        {
            self.settle(session_id, turn, &settlement, SettleSource::ToolClose)
                .await;
        }
    }

    /// The intercept's admission: the same turn live, not draining, with the
    /// intercepted stream still the live one.
    pub(crate) fn resume_admitted(&self, session_id: &jinn_core_types::SessionId) -> bool {
        self.services
            .turn_ledger
            .live(session_id)
            .is_some_and(|t| t.stream.is_some() && !t.draining)
    }

    /// Rewinds and resumes the live turn — the stall retry, the rule
    /// intercept, the loop retry share this once their admission passes.
    pub(crate) async fn rewind_and_resume(
        &self,
        session_id: &jinn_core_types::SessionId,
        turn: TurnToken,
        explain_calls: bool,
    ) {
        if !self.resume_admitted(session_id) {
            tracing::warn!(session_id = %session_id, "resume refused: no live, non-draining stream behind it");
            return;
        }
        self.publish(jinn_turn_coordinator_msg::RewindForRetry {
            session_id: session_id.clone(),
            turn,
            explain_calls,
        })
        .await;
    }

    /// The rewind's history half landed: the resume mints here, so its
    /// `Streaming` projection follows the rewind's `Working` instead of
    /// racing it across the two mailboxes.
    pub(crate) async fn on_rewind_applied(&self, msg: &jinn_turn_coordinator_msg::RewindApplied) {
        if !msg.rewound {
            tracing::debug!(session_id = %msg.session_id, turn = %msg.turn.get(), "rewind refused; the resume is dropped");
            return;
        }
        let live = self.services.live_turn_token(&msg.session_id);
        if live != msg.turn {
            tracing::debug!(session_id = %msg.session_id, turn = %msg.turn.get(), live = %live.get(), "rewind landed on a turn that is gone; the resume is dropped");
            return;
        }
        self.dispatch(&msg.session_id, super::dispatch::Dispatch::Resume)
            .await;
    }

    /// The intercept and loop paths report a non-terminal outcome so a
    /// consumer can tell an intercepted generation from a cancelled turn.
    pub(crate) async fn report_intercepted(
        &self,
        session_id: &jinn_core_types::SessionId,
        turn: TurnToken,
        outcome: jinn_session_msg::TurnOutcome,
    ) {
        self.publish(jinn_session_msg::TurnCompleted {
            session_id: session_id.clone(),
            turn,
            outcome,
        })
        .await;
    }
}
