//! History surgery, on the turn coordinator's command.
//!
//! The coordinator decides what a turn does next; this module performs the
//! history half of each decision. Every command here was a lifecycle
//! method's inline state mutation before the coordinator existed — a
//! settlement's `Idle` projection, a retry's rewind, a give-up's queue
//! drain, a gate's nudge — and each is now a message the session actor
//! receives, performs, and persists. The session actor remains the only
//! writer of chat history; the coordinator never writes an entry.

use jinn_context_assembly_msg::ContextOverrideChanged;
use jinn_core_types::ChatEntry;
use jinn_core_types::HistoryMutation;
use jinn_kernel::common::actor_deps::BusPublish;
use jinn_llm_support::token_estimator::TokenCounter;
use jinn_session_state::QueueItem;
use jinn_turn_coordinator_msg::{
    AdoptTranscriptEdit, BuildContinuationFooter, ContinuationFooter, ContinuationPrepared,
    DrainPendingMutations, FireContinuation, FireHandoff, GateLanded, GiveUpProviderError,
    RewindApplied, RewindForRetry, RunHandoffFold, SettleTurnHistory, SettlementOutcome,
};

use super::super::SessionPersistenceActor;
use super::super::helpers::emit_history_appended;
use jinn_turn_coordinator_msg::{
    build_clear_mutations, build_fold_mutations, build_handoff_nudge, build_recap_entry,
    is_fold_protected,
};

impl SessionPersistenceActor {
    /// A settled turn's history half: the `Idle` projection, the fold a
    /// successful recap owes, the cancel sweep, the flag clears.
    pub(in crate::session_actor) async fn on_settle_turn_history(&self, msg: &SettleTurnHistory) {
        let (old, new) = self.state.with_session(|view| {
            let session = view.session.map().get_or_create(&msg.session_id);
            // The drain lands first: the idle transition below re-dispatches
            // whatever is queued, and the ESC-ESC asked for the input box.
            if msg.drain_to_input {
                session.drain_cancelled_work_to_input();
            }
            if msg.outcome == SettlementOutcome::Canceled {
                session.sweep_pending_tool_results_to_failure();
            }
            let old = session.phase();
            session.settle_to_idle();
            session.clear_stream_generation();
            session.clear_stream_request_model();
            (old, session.phase())
        });
        if old != new {
            jinn_kernel::common::phase_events::publish_phase_change(
                self.bus(),
                &msg.session_id,
                old,
                new,
            )
            .await;
        }
        self.save_active_session(&msg.session_id).await;
    }

    /// A retry's rewind: the stalled or interrupted attempt's entries stay
    /// in history for the user to read and leave the resumed request; the
    /// phase projection rewinds so the resumed dispatch's first token is a
    /// legal transition. `explain_calls` pairs each interrupted tool call
    /// with a synthetic result reading its fragments.
    pub(in crate::session_actor) async fn on_rewind_for_retry(&self, msg: &RewindForRetry) {
        let rewound = self.state.with_session(|view| {
            let session = view.session.map().get_or_create(&msg.session_id);
            if !(session.phase().is_working() && session.has_in_flight_stream()) {
                return false;
            }
            let explained = if msg.explain_calls {
                session.explain_interrupted_tool_calls()
            } else {
                0
            };
            let excluded = session.reset_streaming_entries_for_retry();
            let dangling = session.force_exclude_dangling_tool_calls();
            tracing::warn!(
                session_id = %msg.session_id,
                turn = %msg.turn.get(),
                explained_calls = explained,
                excluded_entries = excluded.len(),
                excluded_dangling = dangling.len(),
                "rewinding the live turn for a resume"
            );
            session.rewind_for_retry();
            true
        });
        if rewound {
            emit_history_appended(self.bus(), &msg.session_id).await;
            self.save_active_session(&msg.session_id).await;
        } else {
            tracing::warn!(session_id = %msg.session_id, turn = %msg.turn.get(), "rewind refused: no in-flight stream");
        }
        self.publish(RewindApplied {
            session_id: msg.session_id.clone(),
            turn: msg.turn,
            rewound,
        })
        .await;
    }

    /// A provider-error give-up's history effects: finalize the partial
    /// entries, end the streaming round, drop the request stamp, drain the
    /// turn queue into the input box.
    pub(in crate::session_actor) async fn on_give_up_provider_error(
        &self,
        msg: &GiveUpProviderError,
    ) {
        let passed = {
            let mut state = self.state.write();
            match state.session.get_mut(&msg.session_id) {
                Some(session) if session.phase().is_working() && session.has_in_flight_stream() => {
                    session.finalize_entries_for_finish(false, jiff::Timestamp::now());
                    session.finish_streaming_round();
                    session.clear_stream_request_model();
                    let drained: std::collections::VecDeque<QueueItem> =
                        session.message_queue_mut().drain();
                    if let Some(text) = super::streaming::drained_queue_to_text(&drained) {
                        session.update_input(|input| input.replace_all(text));
                    }
                    true
                }
                _ => false,
            }
        };
        if !passed {
            tracing::warn!(session_id = %msg.session_id, turn = %msg.turn.get(), "give-up history effects refused: no deferred turn");
            return;
        }
        emit_history_appended(self.bus(), &msg.session_id).await;
        self.save_active_session(&msg.session_id).await;
    }

    /// A turn boundary's drain: apply pending history mutations, normalize
    /// loop layout, and drain the steering buffer into history.
    pub(in crate::session_actor) async fn on_drain_pending_mutations(
        &self,
        msg: &DrainPendingMutations,
    ) {
        let changed = self.state.with_session(|view| {
            let session = view.session.map().get_or_create(&msg.session_id);
            let (count, changed) = session.drain_and_apply_pending_mutations();
            if count > 0 {
                tracing::debug!(session_id = %msg.session_id, applied = count, "applied pending history mutations");
            }
            session.edit_history().normalize_loop_layout();
            if let Some(entry) = session.steering_buffer_mut().drain_into_entry() {
                let entry_id = entry.id.clone();
                let index = session.push_entry(entry);
                tracing::debug!(session_id = %msg.session_id, entry_id = %entry_id, history_index = index, "drained steering entry into history at turn boundary");
            }
            changed
        });
        for entry_id in changed {
            self.publish(ContextOverrideChanged {
                session_id: msg.session_id.clone(),
                entry_id,
            })
            .await;
        }
    }

    /// The ESC-ESC drain: the steering buffer and turn queue come back as
    /// editable input-box text, steering fragments first.
    /// The handoff fold: exclude every non-pinned entry, insert the recap
    /// built from the last assistant entry, apply the batch, and mark that
    /// the fold ran since the last user turn.
    pub(in crate::session_actor) async fn on_run_handoff_fold(&self, msg: &RunHandoffFold) {
        let (history, last_entry, model_used, tokens_before) = {
            let state = self.state.read();
            let Some(session) = state.try_session(&msg.session_id) else {
                return;
            };
            (
                session.history().to_vec(),
                session.history().last().cloned(),
                session.profile().model.display_str().to_owned(),
                session.context_size().unwrap_or_default(),
            )
        };
        let recap_prose = last_entry
            .as_ref()
            .and_then(|entry| entry.prompt_text())
            .unwrap_or_default()
            .to_owned();
        let tokens_after = self.counter.count(&recap_prose) as u32;
        let excluded_count = history
            .iter()
            .filter(|entry| !is_fold_protected(entry))
            .count();
        let recap_entry = build_recap_entry(
            jinn_core_types::ChatEntryId::new(),
            recap_prose,
            tokens_before as usize,
            tokens_after as usize,
            excluded_count,
            model_used,
        );
        let last_id = history.last().map(|entry| entry.id.clone());
        let mutations = build_fold_mutations(&history, recap_entry, last_id);
        if mutations.is_empty() {
            return;
        }
        let changed = self.state.with_session(|view| {
            let session = view.session.map().get_or_create(&msg.session_id);
            session.set_last_fold_gathered();
            session.queue_mutations(mutations);
            let (_count, changed) = session.drain_and_apply_pending_mutations();
            changed
        });
        tracing::info!(session_id = %msg.session_id, changed = changed.len(), "handoff fold applied: fresh context is pins + recap");
        for entry_id in changed {
            self.publish(ContextOverrideChanged {
                session_id: msg.session_id.clone(),
                entry_id,
            })
            .await;
        }
        emit_history_appended(self.bus(), &msg.session_id).await;
        self.save_active_session(&msg.session_id).await;
    }

    /// The continuation's pre-dispatch history step: adopt the model's
    /// edit of `transcript.json`. The coordinator stages and receipts the
    /// request on this, then asks for the footer separately — after the
    /// receipt is on the ledger, so `<t>` counts the request being made.
    pub(in crate::session_actor) async fn on_adopt_transcript_edit(
        &self,
        msg: &AdoptTranscriptEdit,
    ) {
        self.adopt_transcript_edit(&msg.session_id).await;
        self.publish(ContinuationPrepared {
            session_id: msg.session_id.clone(),
            turn: msg.turn,
        })
        .await;
    }

    /// Reports the Freehand footer a continuation's request carries, read
    /// once the dispatch's receipt is on the token ledger. The coordinator
    /// sends on the footer's arrival.
    pub(in crate::session_actor) async fn on_build_continuation_footer(
        &self,
        msg: &BuildContinuationFooter,
    ) {
        let footer = self.footer_locked(&msg.session_id);
        self.publish(ContinuationFooter {
            session_id: msg.session_id.clone(),
            turn: msg.turn,
            footer,
        })
        .await;
    }

    /// The Freehand status line for this continuation and any pending
    /// change notice, or `None` when the session is not self-editing on a
    /// transcript-capable backend.
    ///
    /// `<t>` is the dispatch count: the ledger holds one record per request
    /// and this continuation's record is already on it, so the second
    /// dispatch reads `turn 2`.
    ///
    /// The notice is taken here, once. It rides the last tool result in the
    /// request rather than the footer's trailing one: a refusal ends the
    /// request with the rejection's own entry, and the notice still has to
    /// reach the model.
    pub(in crate::session_actor) fn footer_locked(
        &self,
        session_id: &jinn_core_types::SessionId,
    ) -> Option<(String, Option<String>)> {
        let registry = self.services.provider_registry.clone();
        let self_edit =
            jinn_system_templates::session::session_self_edits_locked(&self.state, session_id);
        self.state.with_session(|view| {
            let session = view.session.map().get_or_create(session_id);
            if !super::transcript::transcript_active(self_edit, session, &registry) {
                return None;
            }
            let ledger = session.token_ledger();
            let elapsed_min = ledger.first().map_or(0, |record| {
                super::streaming::elapsed_ms(record.timestamp) / 60_000
            });
            let footer = super::transcript::status_footer(
                ledger.len() as u32,
                session.context_size().unwrap_or_default(),
                elapsed_min,
            );
            let notice = session.transcript_mut().pending_notice.take();
            Some((footer, notice))
        })
    }

    /// The handoff gate's history half: hold the replaced request at the
    /// queue front when there is one, push the nudge. The coordinator has
    /// already marked the turn as holding a pending handoff.
    pub(in crate::session_actor) async fn on_fire_handoff(&self, msg: &FireHandoff) {
        let nudge = ChatEntry::rule_interrupt("handoff", build_handoff_nudge(&msg.recap_prompt));
        self.state.with_session(|view| {
            let session = view.session.map().get_or_create(&msg.session_id);
            if let Some(held) = msg.held.clone() {
                // The replaced request jumps nothing: it waits at the front
                // and re-dispatches first after the fold.
                session.enqueue_front(held);
            }
            session.push_entry(nudge.clone());
        });
        self.publish(jinn_chat_input_msg::ChatEntrySubmitted {
            session_id: msg.session_id.clone(),
            entry: nudge,
        })
        .await;
        emit_history_appended(self.bus(), &msg.session_id).await;
        self.save_active_session(&msg.session_id).await;
        self.publish(GateLanded {
            session_id: msg.session_id.clone(),
            turn: msg.turn,
            boundary: msg.boundary,
        })
        .await;
    }

    /// The entry an idle-direct user send lands when no gate replaced it:
    /// mint the title for a genuine user message, push, publish, persist.
    pub(in crate::session_actor) async fn on_land_user_entry(
        &self,
        msg: &jinn_turn_coordinator_msg::LandUserEntry,
    ) {
        self.land_user_entry(&msg.session_id, &msg.entry, false);
        if let Some(refusal) = msg.refusal.clone() {
            self.land_user_entry(&msg.session_id, &refusal, false);
        }
        emit_history_appended(self.bus(), &msg.session_id).await;
        self.publish(jinn_chat_input_msg::ChatEntrySubmitted {
            session_id: msg.session_id.clone(),
            entry: msg.entry.clone(),
        })
        .await;
        self.save_active_session(&msg.session_id).await;
        // The fact the coordinator's dispatch waits on: history now holds
        // the turn's own message, so an assembly that reads it from here
        // sees the turn the entry opens.
        self.publish(jinn_turn_coordinator_msg::EntryLanded {
            session_id: msg.session_id.clone(),
            turn: msg.turn,
            refused: msg.refusal.is_some(),
        })
        .await;
    }

    /// The continuation gate's history half: clear to pins, push the marker.
    pub(in crate::session_actor) async fn on_fire_continuation(&self, msg: &FireContinuation) {
        let changed = self.state.with_session(|view| {
            let session = view.session.map().get_or_create(&msg.session_id);
            let history = session.history().to_vec();
            let mutations: Vec<HistoryMutation> = build_clear_mutations(&history);
            session.queue_mutations(mutations);
            let (_, changed) = session.drain_and_apply_pending_mutations();
            let marker = ChatEntry::continuation(msg.prompt.clone(), changed.len());
            session.push_entry(marker);
            // The user message the clear replaced lands directly after the
            // marker, so it rides in the continuation prompt's own request.
            if let Some(entry) = msg.lands_after_marker.clone() {
                session.push_entry(entry);
            }
            session.set_last_fold_gathered();
            changed
        });
        tracing::info!(session_id = %msg.session_id, boundary = ?msg.boundary, excluded = changed.len(), "continuation gate fired: context cleared");
        for entry_id in changed {
            self.publish(ContextOverrideChanged {
                session_id: msg.session_id.clone(),
                entry_id,
            })
            .await;
        }
        emit_history_appended(self.bus(), &msg.session_id).await;
        self.save_active_session(&msg.session_id).await;
        self.publish(GateLanded {
            session_id: msg.session_id.clone(),
            turn: msg.turn,
            boundary: msg.boundary,
        })
        .await;
    }
}
