//! Enqueue: the ways a turn starts, and the idle drain that starts the next.
//!
//! The session actor owns the history half of a turn start — expanding a
//! user message, resolving its images, running the vision gate, deciding
//! whether it dispatches now or queues behind a live turn, evaluating the
//! handoff and continuation gates that may replace it, landing the entry —
//! and hands the prepared turn to the coordinator through
//! [`DispatchPrepared`]. The coordinator owns everything from the mint
//! onward. An `→ Idle` projection is the queue's trigger: steering first,
//! then the turn queue.

use jinn_core_types::SessionId;
use jinn_kernel::common::actor_deps::BusPublish;
use jinn_kernel::common::turn_ledger::TurnGrant;
use jinn_session_msg::SessionPhaseChanged;
use jinn_turn_coordinator_msg::{DispatchPrepared, PreparedKind};

use super::super::coordinator_actor::CoordinatorActor;
use super::dispatch::Dispatch;

impl CoordinatorActor {
    /// The session actor prepared a turn: mint or join, assemble, publish.
    ///
    /// A fresh user turn passes the two context-curation gates first — the
    /// continuation, then the handoff — and a fire replaces the request:
    /// the entry lands after a continuation marker, or waits at the queue
    /// front behind a handoff nudge, and the replaced request dispatches in
    /// its place. No fire lands the entry and dispatches it.
    pub(crate) async fn on_dispatch_prepared(&self, msg: &DispatchPrepared) {
        let dispatch = match msg.kind {
            PreparedKind::FreshUser => Dispatch::FreshUser,
            PreparedKind::BareTurn => Dispatch::BareTurn,
            PreparedKind::ToolContinuation => Dispatch::ToolContinuation,
            PreparedKind::Resume => Dispatch::Resume,
        };
        if msg.kind == PreparedKind::FreshUser {
            // A fresh user turn is the entry it carries; with none there is
            // nothing to send, and minting would open a turn no message
            // asked for — the gap a dispatch racing a cancel slipped through.
            let Some(entry) = msg.entry.clone() else {
                tracing::debug!(session_id = %msg.session_id, "DispatchPrepared(FreshUser) without an entry; nothing to dispatch");
                return;
            };
            self.dispatch_fresh_user(&msg.session_id, entry, msg.held.clone())
                .await;
            return;
        }
        self.dispatch(&msg.session_id, dispatch).await;
    }

    /// An idle-direct user send: the gates, then the entry's landing and
    /// the dispatch. A fire replaces the request and dispatches itself from
    /// the gate's `GateLanded` fact, so this returns at the fire and
    /// nothing assembles before the marker lands.
    async fn dispatch_fresh_user(
        &self,
        session_id: &SessionId,
        entry: jinn_core_types::ChatEntry,
        held: Option<jinn_session_state::QueueItem>,
    ) {
        // The gates need the turn's identity for the commands they send;
        // a fresh turn's identity is the mint's, so admit first.
        let Some(grant) = self.admit(session_id, Dispatch::FreshUser).await else {
            return;
        };
        let continued = self
            .continuation_marker_if_gated(
                session_id,
                grant.turn,
                jinn_turn_coordinator_msg::Boundary::IdleDirect,
                Some(entry.clone()),
            )
            .await;
        if continued {
            return;
        }
        let handed_off = self
            .handoff_nudge_if_gated(
                session_id,
                grant.turn,
                jinn_turn_coordinator_msg::Boundary::IdleDirect,
                held.or_else(|| {
                    Some(jinn_session_state::QueueItem::UserMessage(Box::new(
                        entry.clone(),
                    )))
                }),
            )
            .await;
        if handed_off {
            return;
        }
        self.stage_land(session_id, grant, entry, None).await;
    }

    /// An `→ Idle` transition: steering first (a steered fragment always
    /// becomes the next turn), then the queue.
    /// An `→ Idle` transition drains the session's queued work: steering
    /// first, then the turn queue. Any other transition is not a drain
    /// trigger.
    pub(crate) async fn on_session_phase_changed(&self, msg: &SessionPhaseChanged) {
        if msg.new_phase == jinn_slices::PhaseView::Idle {
            self.on_idle(&msg.session_id).await;
        }
    }

    pub(crate) async fn on_idle(&self, session_id: &SessionId) {
        let item = self.state.with_session(|view| {
            let session = view.session.map().get_or_create(session_id);
            session
                .steering_buffer_mut()
                .drain_into_entry()
                .map(|entry| jinn_session_state::QueueItem::UserMessage(Box::new(entry)))
                .or_else(|| session.dequeue())
        });
        match item {
            Some(jinn_session_state::QueueItem::UserMessage(entry)) => {
                self.dispatch_steered_user_message(session_id, &entry).await;
            }
            Some(jinn_session_state::QueueItem::ToolContinuation) => {
                self.dispatch(session_id, Dispatch::ToolContinuation).await;
            }
            None => {}
        }
    }

    /// A queued or steered user message draining on idle: the attachment
    /// gate, then the entry's landing and the dispatch. A refused gate
    /// lands the entry beside its refusal and settles the turn it opened.
    async fn dispatch_steered_user_message(
        &self,
        session_id: &SessionId,
        entry: &jinn_core_types::ChatEntry,
    ) {
        let Some(grant) = self.admit(session_id, Dispatch::FreshUser).await else {
            return;
        };
        let refusal = jinn_provider_selection::attachment_gate::evaluate_attachment_gate(
            &self.services,
            &self.state,
            session_id,
            entry,
        );
        self.stage_land(session_id, grant, entry.clone(), refusal)
            .await;
    }

    /// Hands the turn's user entry to the session actor and stages the
    /// admitted grant. The land is the session actor's write on its own
    /// mailbox; the dispatch runs from the `EntryLanded` fact it answers
    /// with, so the assembly reads a history that holds the turn's own
    /// message. A land carrying a refusal settles the turn as errored from
    /// the same fact — after the refused entry and its error have both
    /// landed.
    async fn stage_land(
        &self,
        session_id: &SessionId,
        grant: TurnGrant,
        entry: jinn_core_types::ChatEntry,
        refusal: Option<jinn_core_types::ChatEntry>,
    ) {
        self.pending_lands
            .lock()
            .insert((session_id.clone(), grant.turn), grant);
        self.publish(jinn_turn_coordinator_msg::LandUserEntry {
            session_id: session_id.clone(),
            turn: grant.turn,
            entry,
            refusal,
        })
        .await;
    }

    /// The session actor landed the turn's user entry. A fact for a turn
    /// nothing is staged for — settled, cancelled, or already dispatched —
    /// is dropped; a refused land settles the turn as errored; otherwise
    /// the staged dispatch runs against the history that now holds it.
    pub(crate) async fn on_entry_landed(&self, msg: &jinn_turn_coordinator_msg::EntryLanded) {
        let Some(grant) = self
            .pending_lands
            .lock()
            .remove(&(msg.session_id.clone(), msg.turn))
        else {
            tracing::debug!(session_id = %msg.session_id, turn = %msg.turn.get(), "entry landed with no staged dispatch");
            return;
        };
        if msg.refused {
            self.settle_undispatched(&msg.session_id, grant, "").await;
            return;
        }
        self.dispatch_admitted(&msg.session_id, grant, Dispatch::FreshUser)
            .await;
    }
}
