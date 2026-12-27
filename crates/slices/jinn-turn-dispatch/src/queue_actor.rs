// Copyright (C) 2026 Jayson Lennon
//
// This program is free software: you can redistribute it and/or modify
// it under the terms of the GNU Affero General Public License as
// published by the Free Software Foundation, either version 3 of the
// License, or (at your option) any later version.
//
// This program is distributed in the hope that it will be useful,
// but WITHOUT ANY WARRANTY; without even the implied warranty of
// MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the
// GNU Affero General Public License for more details.
//
// You should have received a copy of the GNU Affero General Public License
// along with this program.  If not, see <https://www.gnu.org/licenses/>.

//! The queue actor — sole owner of turn dispatch queue consumption.
//!
//! A trouper [`ServiceActor`] subscribed to the slice's `jinn.turn-dispatch`
//! topic (fed by the kernel bridge's forward routes). Two triggers, three
//! dispatch bodies:
//!
//! - [`SessionPhaseChanged`] with a new phase of `Idle` — drains the
//!   steering buffer FIRST (steering always becomes the next turn; the
//!   queued item waits for the following idle slot), falling back to the
//!   turn queue only when no fragment is pending: `UserMessage` items run
//!   [`Self::dispatch_user_message`], `ToolContinuation` items run
//!   [`Self::dispatch_resume`].
//! - [`DispatchTurn`] — the session actor has prepared a turn (idle-direct
//!   send, resume tail, stall-retry re-dispatch: eligibility checked,
//!   entries pushed) and asks this slice to dispatch it:
//!   [`Self::dispatch_prepared`].
//!
//! # Dispatch behavior
//!
//! - `UserMessage` → vision gate, push entry, set title, begin sending,
//!   assemble via the context-assembly service, publish
//!   `SendToLlmProvider`, `ChatEntrySubmitted`, `PersistSession`
//! - `ToolContinuation` (queued) → normalize loop layout, assemble,
//!   publish `SendToLlmProvider`
//! - prepared turn → admission ask (a queued resume whose generation was
//!   cancelled is refused at mint, publishing nothing), steering drain (a
//!   fragment landing between preparation and dispatch still makes the
//!   turn), normalize loop layout, assemble, resolve model (mutating the
//!   alloy round-robin index), push the outgoing token record,
//!   publish `SendToLlmProvider`, `PersistSession`
//!
//! Steering fragments are dispatched only from the idle transition and the
//! prepared-turn drain — a queued/resumed turn never absorbs buffered
//! fragments, so each submitted message gets its own turn and its own LLM
//! response. All paths normalize loop layout, so committed loops never
//! contain interstitials in the request.

use trouper::actor::ActorPath;
use trouper::actor::{MsgHandler, ServiceActor};
use trouper::context::MsgCtx;
use trouper::registry::RegistryError;
use trouper::system::ActorSystem;

use jinn_chat_input_msg::ChatEntrySubmitted;
use jinn_context_assembly::inputs::build_assembly_inputs;
use jinn_context_assembly::inputs_snapshot::assemble_via_service;
use jinn_core_types::model_selection::ModelSelection;
use jinn_core_types::{ChatEntry, ChatEntryKind, ReasoningEffort, SessionId};
use jinn_inference_msg::{SendToLlmProvider, StreamOrigin, ToolChoiceKind};
use jinn_kernel::common::actor_deps::BusPublish;
use jinn_kernel::common::services::Services;
use jinn_kernel::common::services::bus_service::BusService;
use jinn_kernel::common::state::State;
use jinn_llm_support::transcript_export::stage_transcript;
use jinn_provider_selection::attachment_gate::evaluate_attachment_gate;
use jinn_provider_selection_msg::resolve_effort;
use jinn_session_history_msg::HistoryAppended;
use jinn_session_msg::SessionPhaseChanged;
use jinn_session_msg::SettleUndispatchedTurn;
use jinn_slices::PhaseView;

use jinn_kernel::common::turn_ledger::{Next, TurnGrant};
use jinn_session_store_msg::PersistSession;
use jinn_slices::AssembledPrompt;
use jinn_token_count_msg::TokenRecord;
use jinn_turn_dispatch_msg::DispatchTurn;
use jinn_turn_dispatch_msg::QueueItem;

/// The queue actor's static trouper path.
pub const QUEUE_PATH: &str = "queue";

/// The queue actor.
///
/// The sole consumer of the turn dispatch queue. Reacts to session phase
/// transitions to `Idle` by popping and dispatching queued items, and to
/// [`DispatchTurn`] commands by dispatching the session's prepared turn.
pub struct QueueActor {
    /// Shared application state (read/write access to session queue and data).
    state: State,
    /// Application-wide runtime services (bus publish, assembly ask, paths).
    services: Services,
}

impl BusPublish for QueueActor {
    fn bus(&self) -> &BusService {
        &self.services.bus
    }
}

impl ServiceActor for QueueActor {
    #[expect(
        clippy::unused_async_trait_impl,
        reason = "trait contract: init is never called (spawn uses init_with)"
    )]
    async fn init(_args: &trouper::json::Json) -> Result<Self, error_stack::Report<RegistryError>> {
        // Never called: the spawn helper injects state and services via
        // `init_with`.
        Err(
            error_stack::IntoReport::into_report(RegistryError::InvalidSpec)
                .attach("QueueActor is spawned via init_with"),
        )
    }
}

impl QueueActor {
    /// Spawns the actor at its static path. The caller subscribes the
    /// returned path to the turn-dispatch topic (composition's
    /// `SliceHost::subscribe_service`) — subscribe is the readiness
    /// point, so it must follow this call before any publish.
    pub fn spawn(system: &ActorSystem, state: State, services: Services) -> ActorPath {
        trouper::builder::spawn_service_builder::<Self>(system)
            .at(ActorPath::new(QUEUE_PATH))
            .init_with({
                move || {
                    let state = state.clone();
                    let services = services.clone();
                    Box::pin(async move { Ok(Self { state, services }) })
                }
            })
            .handles::<SessionPhaseChanged>()
            .handles::<DispatchTurn>()
            .start()
    }

    /// Handle `SessionPhaseChanged` — dispatch on phase transitions.
    pub async fn handle_session_phase_changed(&self, payload: &SessionPhaseChanged) {
        if payload.new_phase == PhaseView::Idle {
            self.handle_idle_transition(&payload.session_id).await;
        }
    }

    /// Handle [`DispatchTurn`] — dispatch the session's prepared turn.
    pub async fn handle_dispatch_turn(&self, payload: &DispatchTurn) {
        self.dispatch_prepared(&payload.session_id).await;
    }

    /// Handle Idle transition — drain the steering buffer first (steering
    /// always becomes the next turn), falling back to the queue only when
    /// no fragment is pending.
    async fn handle_idle_transition(&self, session_id: &SessionId) {
        let item = {
            self.state.with_session(|view| {
                let session = view.session.map().get_or_create(session_id);
                // Steering takes priority: a steered fragment must become its
                // own turn (with its own LLM response), so the queued item
                // waits for the following idle slot. Fall back to the queue
                // only when the buffer is empty.
                session
                    .steering_buffer_mut()
                    .drain_into_entry()
                    .map(|entry| QueueItem::UserMessage(Box::new(entry)))
                    .or_else(|| session.dequeue())
            })
        };

        let Some(item) = item else { return };

        match item {
            QueueItem::UserMessage(entry) => {
                self.dispatch_user_message(session_id, &entry, StreamOrigin::User)
                    .await;
            }
            QueueItem::ToolContinuation => {
                self.dispatch_resume(session_id, StreamOrigin::ToolContinuation)
                    .await;
            }
        }
    }

    /// Evaluates the vision-capability gate for a queued user entry carrying
    /// attachments. Returns `Some(error_entry)` when the active model is not
    /// confirmed image-capable (known text-only or unknown); `None` otherwise
    /// (text-only entry, or a confirmed vision model).
    ///
    /// Mirrors the session actor's Idle-path gate, ensuring queued messages
    /// are gated identically.
    fn evaluate_gate(&self, session_id: &SessionId, entry: &ChatEntry) -> Option<ChatEntry> {
        evaluate_attachment_gate(&self.services, &self.state, session_id, entry)
    }

    /// Assembles the prompt for `session_id` via the context-assembly
    /// service. Returns `None` (and logs) when assembly fails — the caller
    /// must abort the dispatch without publishing `SendToLlmProvider`.
    async fn assemble(&self, session_id: &SessionId, label: &str) -> Option<AssembledPrompt> {
        let inputs = {
            let guard = self.state.read();
            build_assembly_inputs(&guard, session_id)
        };
        match assemble_via_service(&self.services, inputs).await {
            Ok(prompt) => Some(prompt),
            Err(error) => {
                tracing::error!(
                    error = ?error,
                    session_id = %session_id,
                    "context assembly failed; {label} dispatch aborted"
                );
                None
            }
        }
    }

    /// Dispatch a user message: admission ask (a fresh turn always mints,
    /// or the dispatch aborts with history untouched), vision gate, push
    /// to history, set title, assemble prompt, publish
    /// `SendToLlmProvider`, `ChatEntrySubmitted`, `PersistSession`. The
    /// phase transition itself is the admission — this path publishes no
    /// phase event of its own.
    async fn dispatch_user_message(
        &self,
        session_id: &SessionId,
        entry: &ChatEntry,
        origin: StreamOrigin,
    ) {
        // Admission first, before the entry is pushed: a refused mint
        // must leave history untouched (the caller re-queues the entry).
        // A user message always mints a fresh turn through the ledger —
        // the only refusal is a cancel drain in progress. The machine's
        // fused edge rides the mint as its projection.
        let stamp = jiff::Timestamp::now();
        let Some(grant) = jinn_kernel::common::turn_ledger::mint_dispatch_with_stamp(
            &self.services,
            &self.state,
            session_id,
            jinn_kernel::common::turn_ledger::MintKind::FreshTurn,
            stamp,
        )
        .await
        else {
            tracing::warn!(
                session_id = %session_id,
                "queue could not mint a turn; dispatch aborted before the entry landed"
            );
            return;
        };

        // Vision gate: if the entry carries attachments but the active model
        // is not confirmed image-capable, push entry + error and abort dispatch
        // (no begin_sending, no re-enqueue). Mirrors the Idle-path gate.
        if let Some(error_entry) = self.evaluate_gate(session_id, entry) {
            self.state.with_session(|view| {
                let session = view.session.map().get_or_create(session_id);
                session.push_entry(entry.clone());
                session.push_entry(error_entry);
            });
            self.publish(HistoryAppended {
                session_id: session_id.clone(),
            })
            .await;
            self.publish(PersistSession {
                session_id: session_id.clone(),
            })
            .await;
            self.settle_undispatched(
                session_id,
                Some(grant),
                "The message could not be sent: its attachments need a model that can see images.",
            )
            .await;
            return;
        }

        {
            self.state.with_session(|view| {
                let session = view.session.map().get_or_create(session_id);
                // Title minting is keyed to genuine user entries: an
                // inter-session delivery (or any other kind) leaves an
                // untitled session untitled, so a real user message can
                // still mint the title later. Stamping `""` here would flip
                // the guard to `Some("")` and block every future mint.
                if session.title().is_none()
                    && let ChatEntryKind::User { display, .. } = &entry.kind
                {
                    let title = display.lines().next().unwrap_or("").to_owned();
                    session.set_title(title);
                }
                session.push_entry(entry.clone());
                // Normalize loop layout so committed loops never contain
                // interstitials before assembly.
                session.edit_history().normalize_loop_layout();
            });
        };

        let Some(assembled) = self.assemble(session_id, "user message").await else {
            self.settle_undispatched(
                session_id,
                Some(grant),
                "The message could not be sent: assembling its context failed.",
            )
            .await;
            return;
        };

        let (provider_id, model_used, reasoning_effort, endpoint_tag) =
            self.resolve_dispatch_model(session_id);

        let estimated_tokens = assembled.estimated_tokens();

        if self
            .refuse_or_settle(session_id, Some(grant), model_used.as_deref())
            .await
        {
            return;
        }
        self.stage_transcript_for(session_id, &assembled, model_used.as_deref());
        self.publish(SendToLlmProvider {
            origin,
            model_used,
            reasoning_effort,
            endpoint_tag,
            session_id: session_id.clone(),
            messages: assembled.messages,
            system_prompt: assembled.system_prompt,
            provider_id,
            estimated_tokens,
            tool_definitions: assembled.tool_definitions,
            dispatched_at: stamp,
            turn: grant.turn,
            stream: grant.stream,
            tool_choice: None,
        })
        .await;

        self.publish(ChatEntrySubmitted {
            session_id: session_id.clone(),
            entry: entry.clone(),
        })
        .await;

        self.publish(PersistSession {
            session_id: session_id.clone(),
        })
        .await;
    }

    /// The prepared turn's steer-first drain: a fragment submitted in the
    /// window between the dispatching path's history push and this
    /// command's execution must still make this turn (it arrived while the
    /// turn was being prepared, so the user intended it to steer the
    /// ongoing dispatch).
    fn drain_steering_into_history(&self, session_id: &SessionId) {
        self.state.with_session(|view| {
            let session = view.session.map().get_or_create(session_id);
            if let Some(entry) = session.steering_buffer_mut().drain_into_entry() {
                let entry_id = entry.id.clone();
                session.push_entry(entry);
                tracing::debug!(
                    session_id = %session_id,
                    entry_id = %entry_id,
                    "drained steering entry into history at queue_actor::dispatch_prepared"
                );
            }
            session.edit_history().normalize_loop_layout();
        });
    }

    /// Runs the two dispatch refusals — no sign-in, Freehand on a
    /// forbidding backend — and, when either fired, settles the turn
    /// `grant` names as errored. `true` when the dispatch is refused.
    ///
    /// The refusal pushed its own `Error` entry, which the settle reads as
    /// the turn's outcome, so there is no failure text to pass.
    async fn refuse_or_settle(
        &self,
        session_id: &SessionId,
        grant: Option<TurnGrant>,
        model_used: Option<&str>,
    ) -> bool {
        let refused = self.refuse_without_sign_in(session_id, model_used).await
            || self
                .refuse_freehand_on_responses(session_id, model_used)
                .await;
        if refused {
            self.settle_undispatched(session_id, grant, "").await;
        }
        refused
    }

    /// Settles a turn this actor minted (`grant`) and then could not
    /// dispatch — a refusal or a context-assembly failure — so no live
    /// turn outlives the dispatch that abandoned it.
    ///
    /// Two halves. The ledger half is this actor's, because it holds the
    /// grant: `ack_stream_ended` retires the stream the mint opened with
    /// `Next::End`, and the ledger now reads the turn as settled. The
    /// projection half is the session actor's — the `Idle` edge, the
    /// error arm's queue drain, and `TurnCompleted` — reached through
    /// [`SettleUndispatchedTurn`], which that actor gates on a working
    /// session so a settle racing a cancel publishes nothing.
    ///
    /// The outcome is `Error` by construction: the turn never reached the
    /// provider. The caller's refusal pushed its own `Error` entry, which
    /// `settle_turn` reads as the turn's outcome; an assembly failure
    /// pushed none, so this pushes one naming the failure. The entry is
    /// published and persisted as any other.
    async fn settle_undispatched(
        &self,
        session_id: &SessionId,
        grant: Option<TurnGrant>,
        failure: &str,
    ) {
        let tail_is_error = self.state.with_session(|view| {
            view.session.map().get(session_id).is_some_and(|session| {
                matches!(
                    session.history().last().map(|e| &e.kind),
                    Some(ChatEntryKind::Error(_))
                )
            })
        });
        if !tail_is_error {
            self.push_error(session_id, failure.to_owned()).await;
        }
        // The grant this body minted, or — when assembly failed before
        // the join — the live turn the session actor minted and handed
        // over. A turn with no in-flight stream is one whose stream the
        // session actor's own path owns; nothing is settled here.
        let grant = grant.or_else(|| {
            let live = self.services.turn_ledger.live(session_id)?;
            Some(TurnGrant {
                turn: live.turn,
                stream: live.stream?,
            })
        });
        let Some(grant) = grant else {
            tracing::warn!(
                session_id = %session_id,
                "undispatched-turn settle found no live stream to retire"
            );
            return;
        };
        match self.services.turn_ledger.ack_stream_ended(
            session_id,
            &grant.turn,
            &grant.stream,
            Next::End,
        ) {
            Err(refused) => {
                tracing::warn!(
                    session_id = %session_id,
                    turn = ?grant.turn,
                    stream = ?grant.stream,
                    reason = ?refused,
                    "undispatched-turn settle refused by the turn ledger; the turn already ended"
                );
            }
            Ok(Some(_settlement)) => {
                self.publish(SettleUndispatchedTurn {
                    session_id: session_id.clone(),
                })
                .await;
            }
            Ok(None) => {
                // The stream retired but the work set is not empty — open
                // tool calls hold the turn. Not reachable from a dispatch
                // that never registered work; logged so a future path that
                // does is visible rather than silently wedged.
                tracing::warn!(
                    session_id = %session_id,
                    "undispatched-turn settle left open work behind; the last closer settles"
                );
            }
        }
    }

    /// Refuses a dispatch to a sign-in model with no saved credential:
    /// pushes an `Error` entry naming the fix, and reports `true` so the
    /// caller stops before any transcript is written or request sent. A
    /// no-op returning `false` for every other session.
    async fn refuse_without_sign_in(&self, session_id: &SessionId, model: Option<&str>) -> bool {
        let Some(reason) = jinn_llm_support::transcript_export::sign_in_refusal(
            model,
            &self.services.provider_registry,
            &self.services.api_keys.read(),
        ) else {
            return false;
        };
        tracing::info!(session_id = %session_id, model = ?model, "dispatch refused: not signed in");
        self.push_error(session_id, reason).await;
        true
    }

    /// Writes `reason` to the session as an `Error` entry, published and
    /// persisted as any other entry.
    async fn push_error(&self, session_id: &SessionId, reason: String) {
        let entry = ChatEntry::error(reason);
        self.state.with_session(|view| {
            let session = view.session.map().get_or_create(session_id);
            session.push_entry(entry.clone());
        });
        self.publish(ChatEntrySubmitted {
            session_id: session_id.clone(),
            entry,
        })
        .await;
        self.publish(PersistSession {
            session_id: session_id.clone(),
        })
        .await;
    }

    /// Reads the active session's resolved model, reasoning effort, and
    /// routing endpoint for dispatch.
    /// Refuses a Freehand dispatch to the Responses backend: pushes an
    /// `Error` entry naming the backend and both fixes, and reports `true`
    /// so the caller stops before any transcript is written or request
    /// sent. A no-op returning `false` for every other session.
    async fn refuse_freehand_on_responses(
        &self,
        session_id: &SessionId,
        model: Option<&str>,
    ) -> bool {
        let self_edit =
            jinn_system_templates::session::session_self_edits_locked(&self.state, session_id);
        if !self_edit {
            return false;
        }
        let Some(reason) = jinn_llm_support::transcript_export::freehand_refusal(
            model,
            &self.services.provider_registry,
        ) else {
            return false;
        };
        tracing::info!(session_id = %session_id, model = ?model, "freehand dispatch refused: responses backend");
        self.push_error(session_id, reason).await;
        true
    }

    /// Writes `transcript.json` for this dispatch when the session is in
    /// Freehand mode on an OpenAI-compatible model, and records what was
    /// written. A no-op for every other session: nothing is written and
    /// nothing is recorded.
    ///
    /// Runs *before* the request is published so the file already carries
    /// the assistant turn whose tool call the model is about to run.
    fn stage_transcript_for(
        &self,
        session_id: &SessionId,
        assembled: &jinn_slices::AssembledPrompt,
        model: Option<&str>,
    ) {
        let registry = self.services.provider_registry.clone();
        // Read fresh at every dispatch from the template cell, so a template
        // switch lands on the next request.
        let self_edit =
            jinn_system_templates::session::session_self_edits_locked(&self.state, session_id);
        let staged = self.state.with_session(|view| {
            let session = view.session.map().get(session_id)?;
            let (self_edit, history, cwd) = {
                let history = session.history().to_vec();
                let cwd = session.cwd().clone();
                (self_edit, history, cwd)
            };
            match stage_transcript(
                &history,
                &assembled.messages,
                &cwd,
                self_edit,
                model,
                &registry,
            ) {
                Ok(staged) => staged,
                Err(error) => {
                    tracing::warn!(%error, "freehand transcript export failed");
                    None
                }
            }
        });
        let Some(staged) = staged else {
            return;
        };
        self.state.with_session(|view| {
            if let Some(session) = view.session.map().get_mut(session_id) {
                session.record_transcript_export(staged.hash, staged.text.0, staged.span);
            }
        });
    }

    ///
    /// The routing endpoint is a per-model default in `providers.toml`, not
    /// session state, so it is looked up in the registry the process booted
    /// with. A model with no `[[endpoint_defaults]]` row auto-routes, and an
    /// alloy never has a row consulted at all: its members rotate, so a row
    /// keyed to one of them would silently pin whichever member that turn
    /// happened to land on, which is not what a pin means.
    fn resolve_dispatch_model(
        &self,
        session_id: &SessionId,
    ) -> (
        Option<String>,
        Option<String>,
        Option<ReasoningEffort>,
        Option<String>,
    ) {
        let registry = self.services.provider_registry.clone();
        self.state.with_session(|view| {
            let profile = view
                .session
                .map()
                .get_unchecked_mut(session_id)
                .profile_mut();
            let reasoning_effort = resolve_effort(profile.reasoning_effort);
            if profile.model.is_no_provider() {
                (None, None, reasoning_effort, None)
            } else {
                // Read the shape before `resolve_model` consumes the alloy's
                // rotation, so the guard describes the selection the caller
                // asked for rather than whichever member it rotated to.
                let is_single = matches!(profile.model, ModelSelection::Single(_));
                let resolved = profile.model.resolve_model();
                let pinned = if is_single {
                    registry.pinned_endpoint_tag(&resolved)
                } else {
                    None
                };
                let endpoint_tag = jinn_provider_selection_msg::resolve_endpoint_tag(
                    view.session
                        .map()
                        .get_unchecked(session_id)
                        .endpoint_override(),
                    pinned,
                );
                (
                    Some(resolved.clone()),
                    Some(resolved),
                    reasoning_effort,
                    endpoint_tag,
                )
            }
        })
    }

    /// Dispatch a queued tool continuation: normalize loop layout, assemble,
    /// publish `SendToLlmProvider`. No history writes (a queued continuation
    /// is a re-send of the current history from the Idle state), no phase
    /// writes, and no token record — the session actor's tool-loop path owns
    /// those for real continuations.
    async fn dispatch_resume(&self, session_id: &SessionId, origin: StreamOrigin) {
        let stamp = jiff::Timestamp::now();

        // Normalize loop layout so committed loops never contain
        // interstitials before assembly. Steering fragments are NOT drained
        // here — steering waits for its own turn at the next idle slot.
        {
            self.state.with_session(|view| {
                let session = view.session.map().get_or_create(session_id);
                session.edit_history().normalize_loop_layout();
            });
        }

        let Some(assembled) = self.assemble(session_id, "tool continuation").await else {
            // Nothing was minted yet on this path: the continuation joins
            // the live turn below, after assembly. A live turn here is
            // the session actor's own (the tool loop's), and its
            // continuation abort is that actor's to settle.
            return;
        };

        // Admit before publishing: the continuation joins the live turn
        // through the ledger, minting its stream id. A turn the cancel
        // drained (or that already settled) refuses the join — nothing is
        // sent for a dead turn, and a cancel landing in the assemble window
        // is exactly what this late mint refuses. A tool continuation
        // racing a cancel would otherwise start a stream nothing watches.
        // The machine's fused edge rides the mint as its projection.
        let Some(grant) = jinn_kernel::common::turn_ledger::mint_dispatch_with_stamp(
            &self.services,
            &self.state,
            session_id,
            jinn_kernel::common::turn_ledger::MintKind::ToolContinuation,
            stamp,
        )
        .await
        else {
            tracing::warn!(
                session_id = %session_id,
                "queue refused a tool continuation at publish: its turn was cancelled mid-assemble"
            );
            return;
        };

        let (provider_id, model_used, reasoning_effort, endpoint_tag) =
            self.resolve_dispatch_model(session_id);

        // A pending handoff turn is the recap request: tools stay defined
        // (prefix continuity) but the API layer forbids calls — the recap
        // prompt's "no commands" constraint enforced at the API, not just
        // the prompt. By
        // fold time the flag is cleared, so every later dispatch is
        // unconstrained.
        let tool_choice = self
            .state
            .read()
            .try_session(session_id)
            .is_some_and(jinn_kernel::ChatSessionState::is_handoff_pending)
            .then_some(ToolChoiceKind::None);

        let estimated_tokens = assembled.estimated_tokens();

        if self
            .refuse_or_settle(session_id, Some(grant), model_used.as_deref())
            .await
        {
            return;
        }
        self.stage_transcript_for(session_id, &assembled, model_used.as_deref());
        self.publish(SendToLlmProvider {
            origin,
            model_used,
            reasoning_effort,
            endpoint_tag,
            session_id: session_id.clone(),
            messages: assembled.messages,
            system_prompt: assembled.system_prompt,
            provider_id,
            estimated_tokens,
            tool_definitions: assembled.tool_definitions,
            dispatched_at: stamp,
            turn: grant.turn,
            stream: grant.stream,
            tool_choice,
        })
        .await;
    }

    /// Dispatch the session's prepared turn (the [`DispatchTurn`] body):
    /// drain any steering fragment submitted in the window between the
    /// dispatching path's preparation and this command's execution (the
    /// primary steer-first drain for this path), assemble the prompt,
    /// resolve the model (mutating the alloy round-robin index under write
    /// lock), transition the phase to Streaming, push the outgoing token
    /// record, publish `SessionPhaseChanged` (no-op safe),
    /// `SendToLlmProvider`, and `PersistSession`.
    ///
    /// The in-flight-stream guard is armed by the session actor's own
    /// `SendToLlmProvider` subscription — the single write point — not
    /// here.
    async fn dispatch_prepared(&self, session_id: &SessionId) {
        let stamp = jiff::Timestamp::now();

        self.drain_steering_into_history(session_id);

        let Some(assembled) = self.assemble(session_id, "prepared turn").await else {
            // The session actor minted this turn before handing it over;
            // assembly failed before this body's join, so the grant is
            // read from the ledger's live entry rather than a local mint.
            self.settle_undispatched(
                session_id,
                None,
                "The message could not be sent: assembling its context failed.",
            )
            .await;
            return;
        };
        let estimated_tokens = assembled.estimated_tokens();

        // Admit before publishing: the prepared turn (a queued resume, or a
        // steering handoff) joins the live turn through the ledger, minting
        // its stream id. A cancel that landed while the turn sat queued —
        // or in the assemble window between preparation and this command's
        // execution, the stream-rule watchdog's trip racing the intercept's
        // own resume by construction — has already begun the drain, and the
        // ledger refuses the join. Without this, the resume of an
        // interrupted turn lands one provider request past the trip, and
        // the next rule match on that zombie stream is the extra interrupt
        // the user finds in the log after the cancel. The machine's fused
        // edge rides the mint as its projection.
        let Some(grant) = jinn_kernel::common::turn_ledger::mint_dispatch_with_stamp(
            &self.services,
            &self.state,
            session_id,
            jinn_kernel::common::turn_ledger::MintKind::Resume,
            stamp,
        )
        .await
        else {
            tracing::warn!(
                session_id = %session_id,
                "queue refused a prepared dispatch at publish: no live turn behind it"
            );
            return;
        };

        // Resolve model under write lock (round-robin mutates index), then
        // record the outgoing token count against the stamp the phase
        // actor admitted. The transition itself already happened — the
        // admission above IS the phase write.
        let registry = self.services.provider_registry.clone();
        let (provider_id, model_used, reasoning_effort, endpoint_tag) = {
            self.state.with_session(|view| {
                let session = view.session.map().get_or_create(session_id);
                let reasoning_effort = resolve_effort(session.profile().reasoning_effort);
                let model = &mut session.profile_mut().model;
                let (provider_id, model_used) = if model.is_no_provider() {
                    (None, None)
                } else {
                    let resolved = model.resolve_model();
                    (Some(resolved.clone()), Some(resolved))
                };
                // The routing endpoint is keyed by model, so it is resolved
                // from the member `resolve_model` just produced — but only
                // for a `Single` selection. An alloy rotates, and a row keyed
                // to one of its members would pin whichever member this turn
                // landed on rather than expressing a choice.
                let pinned = match (&session.profile().model, &model_used) {
                    (ModelSelection::Single(_), Some(id)) => registry.pinned_endpoint_tag(id),
                    _ => None,
                };
                let endpoint_tag = jinn_provider_selection_msg::resolve_endpoint_tag(
                    session.endpoint_override(),
                    pinned,
                );
                session.push_token_record(TokenRecord {
                    model_used: model_used.clone(),
                    timestamp: stamp,
                    tokens_sent: estimated_tokens,
                    tokens_received: 0,
                    cost: None,
                    prompt_tokens: None,
                    cached_tokens: None,
                });
                (provider_id, model_used, reasoning_effort, endpoint_tag)
            })
        };

        if self
            .refuse_or_settle(session_id, Some(grant), model_used.as_deref())
            .await
        {
            return;
        }
        self.stage_transcript_for(session_id, &assembled, model_used.as_deref());
        self.publish(SendToLlmProvider {
            origin: StreamOrigin::User,
            model_used,
            reasoning_effort,
            endpoint_tag,
            session_id: session_id.clone(),
            messages: assembled.messages,
            system_prompt: assembled.system_prompt,
            provider_id,
            estimated_tokens,
            tool_definitions: assembled.tool_definitions,
            dispatched_at: stamp,
            turn: grant.turn,
            stream: grant.stream,
            tool_choice: None,
        })
        .await;

        self.publish(PersistSession {
            session_id: session_id.clone(),
        })
        .await;
    }
}

impl MsgHandler<SessionPhaseChanged> for QueueActor {
    async fn handle(&mut self, msg: &SessionPhaseChanged, _ctx: &mut MsgCtx<'_>) {
        self.handle_session_phase_changed(msg).await;
    }
}

impl MsgHandler<DispatchTurn> for QueueActor {
    async fn handle(&mut self, msg: &DispatchTurn, _ctx: &mut MsgCtx<'_>) {
        self.handle_dispatch_turn(msg).await;
    }
}

#[cfg(test)]
mod queue_actor_tests;
