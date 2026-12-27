//! Retry: the paths that rewind a live turn and dispatch it again.
//!
//! Three faults resume a turn instead of ending it — a stalled stream, a
//! stream-rule intercept, a repetition loop — and one defers its settle to
//! a watchdog's schedule — a retryable provider error. Every path gates on
//! the same admission (the same turn live, not draining, its stream still
//! the live one) and every gate is a token compare first: a retry for a
//! turn that already settled is dropped before any history moves.

use jinn_inference_msg::StreamCompleted;
use jinn_kernel::common::actor_deps::BusPublish;
use jinn_kernel::common::turn_ledger::Next;
use jinn_session_msg::{GiveUpProviderRetries, RetryStalledSession, TurnCompleted, TurnOutcome};

use super::super::coordinator_actor::CoordinatorActor;

impl CoordinatorActor {
    /// A stalled stream's retry: the watchdog scheduled it within budget.
    pub(crate) async fn on_retry_stalled_session(&self, msg: &RetryStalledSession) {
        if !self.token_names_live_turn(&msg.session_id, msg.turn) {
            tracing::debug!(session_id = %msg.session_id, turn = %msg.turn.get(), attempt = msg.attempt, "RetryStalledSession dropped: it names a turn that is not live");
            return;
        }
        self.rewind_and_resume(
            &msg.session_id,
            self.services.live_turn_token(&msg.session_id),
            false,
        )
        .await;
    }

    /// A rule intercept: the stream stopped so the offending output could
    /// leave context; resume with the rule's body as guidance, which the
    /// resumed dispatch delivers as a user entry. Non-terminal, so the
    /// outcome is reported without ending the turn.
    pub(crate) async fn on_rule_intercept(&self, event: &StreamCompleted) {
        let turn = event.turn;
        self.rewind_and_resume(&event.session_id, turn, true).await;
        self.report_intercepted(&event.session_id, turn, TurnOutcome::RuleIntercepted)
            .await;
    }

    /// A repetition loop: the stream stopped so the looped output could
    /// leave context; resume silently.
    pub(crate) async fn on_loop_retry(&self, event: &StreamCompleted) {
        let turn = event.turn;
        self.rewind_and_resume(&event.session_id, turn, false).await;
        self.report_intercepted(&event.session_id, turn, TurnOutcome::LoopRetried)
            .await;
    }

    /// The provider-error watchdog's surrender: apply the error arm's
    /// history effects, retire the deferred stream, settle `Error`.
    ///
    /// The outcome is `Error` by construction rather than tail-derived: by
    /// give-up time the tail is the watchdog's own retry markers, which
    /// would read as `Succeeded` for a failed turn.
    pub(crate) async fn on_give_up_provider_retries(&self, msg: &GiveUpProviderRetries) {
        if !self.token_names_live_turn(&msg.session_id, msg.turn) {
            tracing::debug!(session_id = %msg.session_id, turn = %msg.turn.get(), "GiveUpProviderRetries dropped: it names a turn that is not live");
            return;
        }
        let Some(live) = self.services.turn_ledger.live(&msg.session_id) else {
            tracing::warn!(session_id = %msg.session_id, "provider-error give-up refused: no live turn in the ledger");
            return;
        };
        if !self
            .state
            .read()
            .session
            .get(&msg.session_id)
            .is_some_and(|session| session.phase().is_working() && session.has_in_flight_stream())
        {
            tracing::warn!(session_id = %msg.session_id, "provider-error give-up refused: no deferred turn to settle");
            return;
        }
        self.publish(jinn_turn_coordinator_msg::GiveUpProviderError {
            session_id: msg.session_id.clone(),
            turn: live.turn,
        })
        .await;
        match self.services.turn_ledger.ack_stream_with_calls(
            &msg.session_id,
            &live.turn,
            &live.stream.unwrap_or_default(),
            Next::End,
            vec![],
        ) {
            Err(refused) => {
                tracing::warn!(session_id = %msg.session_id, reason = ?refused, "provider-error give-up ack refused by the turn ledger");
            }
            Ok(Some(_settlement)) => {
                self.settle_history(
                    &msg.session_id,
                    live.turn,
                    jinn_turn_coordinator_msg::SettlementOutcome::Error,
                    false,
                )
                .await;
                self.publish(TurnCompleted {
                    session_id: msg.session_id.clone(),
                    turn: live.turn,
                    outcome: TurnOutcome::Error,
                })
                .await;
            }
            Ok(None) => {}
        }
    }
}
