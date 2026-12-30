//! Dispatch receipt — the session actor's side of a provider dispatch.
//!
//! The turn coordinator is the only publisher of `SendToLlmProvider`; this
//! module is what the session actor does when one arrives: stamp the
//! generation's requested model so entries created while it streams carry
//! the model that actually produced them.

use jinn_inference_msg::SendToLlmProvider;

use super::super::SessionPersistenceActor;

impl SessionPersistenceActor {
    /// Logs dispatch receipt when an LLM dispatch reaches the actor.
    ///
    /// This is the guard's **single write point**: every `SendToLlmProvider`
    /// publisher (user message, queued/steered dispatch, direct dispatch,
    /// tool-loop continuation, stall retry) flows through the bus, so receipt
    /// here covers all dispatch paths — present and future. The in-flight
    /// guard itself is armed by the turn coordinator at admission (`BeginStream`),
    /// not here — a dispatch that was refused never reaches the bus, and an
    /// armed guard with no stream behind it was exactly the wedge.
    ///
    /// Receipt also records `model_used` as the generation's *requested*
    /// model (`stream_request_model`): entries created while this generation
    /// streams are stamped from it at creation. Overwrite-on-dispatch is the
    /// correctness mechanism — a rule-intercept resume arrives as its own
    /// user-originated send and restamps, so the resumed generation's
    /// entries carry the model that actually produced them.
    pub(in crate::session_actor) fn on_send_to_llm_provider(&self, payload: &SendToLlmProvider) {
        tracing::debug!(
            session_id = %payload.session_id,
            dispatched_at = %payload.dispatched_at,
            origin = ?payload.origin,
            "dispatch receipt (guard armed by the turn coordinator at admission)"
        );
        self.state.with_session(|view| {
            let session = view.session.map().get_or_create(&payload.session_id);
            session.set_stream_request_model(payload.model_used.clone());
        });
    }

    /// The session bookkeeping a dispatch's receipt owes: the outgoing
    /// token record, and the Freehand transcript-export record when one
    /// was written. The coordinator resolved the model and staged the
    /// transcript; the writes into session state are this actor's.
    pub(in crate::session_actor) async fn on_record_dispatch(
        &self,
        msg: &jinn_turn_coordinator_msg::RecordDispatch,
    ) {
        self.state.with_session(|view| {
            let session = view.session.map().get_or_create(&msg.session_id);
            session.push_token_record(msg.token_record.clone());
        });
        self.save_active_session(&msg.session_id).await;
    }
}

impl SessionPersistenceActor {
    /// The export record for a sent request: staged after the footer
    /// decorated it, so the record is what was sent.
    pub(in crate::session_actor) async fn on_record_transcript_export(
        &self,
        msg: &jinn_turn_coordinator_msg::RecordTranscriptExport,
    ) {
        self.state.with_session(|view| {
            let session = view.session.map().get_or_create(&msg.session_id);
            let (hash, text, start, end) = msg.transcript_export.clone();
            session.record_transcript_export(
                hash,
                text,
                jinn_session_state::TranscriptSpan { start, end },
            );
        });
        self.save_active_session(&msg.session_id).await;
    }
}
