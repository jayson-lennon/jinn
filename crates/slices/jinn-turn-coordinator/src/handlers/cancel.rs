//! Cancel: the one routine that ends a turn a person or a watchdog stopped.
//!
//! `CancelTurn` is a broadcast — the inference actor stops the stream on
//! it, the coordinator ends the turn on it. The once-ness lives in the
//! ledger: `begin_cancel` is idempotent, so the first cancel starts the
//! drain and every later one is a no-op. The drain's own bookkeeping — the
//! single `Canceled` report, the pending sweep — runs once.

use jinn_core_types::turn_identity::TurnToken;
use jinn_inference_msg::{CancelTurn, StreamCompleted, StreamCompletedReason};
use jinn_kernel::common::actor_deps::BusPublish;
use jinn_kernel::common::turn_ledger::CancelOutcome;
use jinn_tools_msg::CancelToolBatch;

use super::super::coordinator_actor::CoordinatorActor;

impl CoordinatorActor {
    /// Handles a cancel request by terminating the turn it names.
    pub(crate) async fn on_cancel_turn(&self, msg: &CancelTurn) {
        // A non-zero token names one turn: a cancel for a turn that already
        // settled is dropped here, before any write. Zero names the live
        // turn whatever it is.
        if !self.token_names_live_turn(&msg.session_id, msg.turn) {
            tracing::debug!(session_id = %msg.session_id, turn = %msg.turn.get(), "CancelTurn dropped: it names a turn that is not live");
            return;
        }
        let Some(outcome) = self.services.turn_ledger.begin_cancel(&msg.session_id) else {
            tracing::debug!(session_id = %msg.session_id, "CancelTurn with nothing to drain (no live turn, or already draining); not reporting twice");
            return;
        };
        if msg.drain_buffers_to_input {
            self.turns
                .with(&msg.session_id, |flags| flags.pending_cancel_drain = true);
        }
        // Open tool calls get a synthesized cancellation from the
        // orchestrator so the work set empties without waiting on a tool
        // that cannot be aborted; the stream's own abort rides this same
        // broadcast to the inference actor.
        self.publish(CancelToolBatch {
            session_id: msg.session_id.clone(),
        })
        .await;
        match outcome {
            CancelOutcome::StartedAndSettled => {
                // The cancel emptied the work set itself: no live identity
                // to stamp and no ledger that would admit a completion —
                // the settle runs here.
                let turn = self.services.live_turn_token(&msg.session_id);
                self.settle_now(
                    &msg.session_id,
                    turn,
                    jinn_kernel::common::turn_ledger::Next::Cancel,
                )
                .await;
            }
            CancelOutcome::Started => {
                // The drain waits for the stream ack or the last close. The
                // synthesized `Canceled` completion below retires the
                // stream; it carries the live turn's identity, read before
                // the drain began so the report names the turn it ends.
                self.publish_canceled_completion(&msg.session_id).await;
            }
        }
    }

    /// Publishes the single `StreamCompleted(Canceled)` the cancel owes.
    ///
    /// The session actor's history fold runs on it like any other
    /// completion; the ledger's ack on this side settles the turn when the
    /// work set empties. A session whose turn settled out from under the
    /// drain has nothing to stamp — nothing publishes.
    async fn publish_canceled_completion(&self, session_id: &jinn_core_types::SessionId) {
        let Some(live) = self.services.turn_ledger.live(session_id) else {
            tracing::debug!(session_id = %session_id, "cancel drain found no live turn to stamp; the settle already ran — no completion to publish");
            return;
        };
        let dispatched_at = self
            .state
            .read()
            .try_session(session_id)
            .and_then(jinn_kernel::ChatSessionState::stream_dispatched_at)
            .unwrap_or_else(jiff::Timestamp::now);
        self.publish(StreamCompleted {
            model_used: None,
            session_id: session_id.clone(),
            reason: StreamCompletedReason::Canceled,
            assistant_content: None,
            tool_calls: None,
            cost: None,
            provider_completion_tokens: None,
            provider_prompt_tokens: None,
            cached_tokens: None,
            thinking_content: None,
            dispatched_at,
            turn: live.turn,
            stream: live.stream.unwrap_or_default(),
            retryable: false,
        })
        .await;
    }

    /// Whether a message's token names the session's live turn.
    ///
    /// Zero names the live turn whatever it is. Any other value must equal
    /// the live turn's token, and no live turn refuses every non-zero.
    pub(crate) fn token_names_live_turn(
        &self,
        session_id: &jinn_core_types::SessionId,
        token: TurnToken,
    ) -> bool {
        if token == TurnToken::default() {
            return true;
        }
        self.services
            .turn_ledger
            .live(session_id)
            .is_some_and(|live| live.turn == token)
    }
}
