//! Dispatch: the one place a provider request is published.
//!
//! Every dispatch — a fresh user turn, a tool-loop continuation, a resume
//! after a stall or an intercept, a handoff recap, a context continuation —
//! is the same shape here: admit through the ledger (minting or joining the
//! turn and its stream), assemble the prompt, run the two dispatch
//! refusals, stage the Freehand transcript, and publish
//! `SendToLlmProvider`. A mint that cannot be followed through settles the
//! turn it opened as errored, so no live turn outlives the dispatch that
//! abandoned it.

use jinn_context_assembly::inputs::build_assembly_inputs;

use jinn_context_assembly::inputs_snapshot::assemble_via_service;
use jinn_core_types::{ChatEntry, SessionId};
use jinn_inference_msg::{SendToLlmProvider, StreamOrigin, ToolChoiceKind};
use jinn_kernel::common::actor_deps::BusPublish;
use jinn_kernel::common::turn_ledger::{MintKind, Next, TurnGrant};
use jinn_provider_selection_msg::resolve_effort;
use jinn_slices::AssembledPrompt;

use super::super::coordinator_actor::CoordinatorActor;

/// What a dispatch is for, which decides how it joins the turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dispatch {
    /// A user message on an idle session: a fresh turn, the entry pushed
    /// to history, the title minted, `ChatEntrySubmitted` published.
    FreshUser,
    /// A fresh turn with no entry to land — a session resumed from Idle:
    /// mints like `FreshUser` and sends the history as it stands.
    BareTurn,
    /// The tool loop's next round: joins the live turn under a new stream.
    ToolContinuation,
    /// A resume of the live turn (stall retry, rule intercept): joins the
    /// live turn under a new stream, re-sending the rewound history.
    Resume,
}

impl Dispatch {
    /// The mint kind each dispatch asks the ledger for.
    fn mint_kind(self) -> MintKind {
        match self {
            Self::FreshUser | Self::BareTurn => MintKind::FreshTurn,
            Self::ToolContinuation | Self::Resume => MintKind::ToolContinuation,
        }
    }

    /// Whether the published request is user- or loop-originated.
    fn origin(self) -> StreamOrigin {
        match self {
            Self::FreshUser | Self::BareTurn | Self::Resume => StreamOrigin::User,
            Self::ToolContinuation => StreamOrigin::ToolContinuation,
        }
    }
}

/// Everything a staged request needs after the session actor has
/// acknowledged the dispatch's receipt — the request, minus the footer,
/// which is read after the receipt lands.
pub struct Staged {
    pub grant: TurnGrant,
    pub dispatch: Dispatch,
    pub assembled: AssembledPrompt,
    pub provider_id: Option<String>,
    pub model_used: Option<String>,
    pub reasoning_effort: Option<jinn_core_types::ReasoningEffort>,
    pub endpoint_tag: Option<String>,
}

impl CoordinatorActor {
    /// Assembles the prompt for `session_id` through the context-assembly
    /// service, or `None` (logged) when assembly fails.
    pub async fn assemble(&self, session_id: &SessionId, label: &str) -> Option<AssembledPrompt> {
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

    /// Admits a dispatch through the ledger: mints or joins the turn and
    /// writes the `Streaming` projection with the in-flight-stream stamp.
    ///
    /// `None` when the ledger refuses — a cancel drain in progress for a
    /// fresh turn, no live turn for a join — and the caller publishes
    /// nothing.
    pub async fn admit(&self, session_id: &SessionId, dispatch: Dispatch) -> Option<TurnGrant> {
        let grant = jinn_kernel::common::turn_ledger::mint_dispatch_with_stamp(
            &self.services,
            &self.state,
            session_id,
            dispatch.mint_kind(),
            jiff::Timestamp::now(),
        )
        .await;
        if grant.is_none() {
            tracing::warn!(
                session_id = %session_id,
                dispatch = ?dispatch,
                "coordinator could not admit the dispatch; nothing is published"
            );
        }
        grant
    }

    /// The full dispatch: admit, assemble, resolve the model, refuse or
    /// settle, stage the transcript, publish. Every turn's provider request
    /// leaves from here.
    pub(crate) async fn dispatch(&self, session_id: &SessionId, dispatch: Dispatch) {
        self.dispatch_with_footer(session_id, dispatch).await;
    }

    /// The dispatch with a Freehand footer decorating the request: the
    /// notice rides the last tool result, the footer trails it.
    pub(crate) async fn dispatch_with_footer(&self, session_id: &SessionId, dispatch: Dispatch) {
        let Some(grant) = self.admit(session_id, dispatch).await else {
            return;
        };
        self.dispatch_admitted(session_id, grant, dispatch).await;
    }

    /// Everything a staged request needs after the session actor has
    /// acknowledged the dispatch's receipt — the request, minus the
    /// footer, which is read after the receipt lands.
    /// The dispatch body for a turn already admitted — the gates ran
    /// between the mint and the dispatch, so the grant is in hand. A
    /// continuation's footer is read only after its receipt is on the
    /// ledger, so `<t>` counts the request being made: the send waits for
    /// the session actor's `ContinuationFooter` reply. Every other dispatch
    /// sends at once.
    pub(crate) async fn dispatch_admitted(
        &self,
        session_id: &SessionId,
        grant: TurnGrant,
        dispatch: Dispatch,
    ) {
        let Some(staged) = self.stage(session_id, grant, dispatch).await else {
            return;
        };
        match dispatch {
            Dispatch::ToolContinuation => {
                self.publish(jinn_turn_coordinator_msg::BuildContinuationFooter {
                    session_id: session_id.clone(),
                    turn: grant.turn,
                })
                .await;
                self.pending_sends
                    .lock()
                    .insert((session_id.clone(), grant.turn), staged);
            }
            _ => self.send(session_id, staged, None).await,
        }
    }

    /// Admits nothing further: assembles, resolves the model, refuses or
    /// settles, stages the transcript, and lands the receipt. `None` when
    /// the turn settled on the way.
    async fn stage(
        &self,
        session_id: &SessionId,
        grant: TurnGrant,
        dispatch: Dispatch,
    ) -> Option<Staged> {
        let assembled = self.assemble_or_settle(session_id, dispatch, grant).await;
        let assembled = assembled?;
        let (provider_id, model_used, reasoning_effort, endpoint_tag, token_record) =
            self.resolve_dispatch_model(session_id, &assembled);
        // The outgoing token record is the session actor's write, on
        // command. Ordered first: the token ledger shows the request
        // before any response can land against it, and the continuation's
        // footer counts it. The transcript-export record lands with the
        // send, once the footer has decorated what it exports.
        self.publish(jinn_turn_coordinator_msg::RecordDispatch {
            session_id: session_id.clone(),
            token_record,
        })
        .await;
        Some(Staged {
            grant,
            dispatch,
            assembled,
            provider_id,
            model_used,
            reasoning_effort,
            endpoint_tag,
        })
    }

    /// Publishes the staged request, decorated with the Freehand footer
    /// when the session carries one. The export is staged after the
    /// decoration so what it records is what was sent.
    pub(crate) async fn send(
        &self,
        session_id: &SessionId,
        staged: Staged,
        footer: Option<(String, Option<String>)>,
    ) {
        let Staged {
            grant,
            dispatch,
            mut assembled,
            provider_id,
            model_used,
            reasoning_effort,
            endpoint_tag,
        } = staged;
        if let Some((footer, notice)) = footer {
            // Read before the footer is written in: `<c>` is the size of
            // the context the meter describes, not including the meter.
            if let Some(notice) = notice {
                jinn_llm_support::status_footer_decoration::decorate_harness_notice(
                    &mut assembled.messages,
                    &notice,
                );
            }
            jinn_llm_support::status_footer_decoration::decorate_status_footer(
                &mut assembled.messages,
                &footer,
            );
        }
        if self
            .refuse_or_settle(session_id, grant, model_used.as_deref())
            .await
        {
            return;
        }
        let transcript_export =
            self.stage_transcript_for(session_id, &assembled, model_used.as_deref());
        if let Some(transcript_export) = transcript_export {
            self.publish(jinn_turn_coordinator_msg::RecordTranscriptExport {
                session_id: session_id.clone(),
                transcript_export,
            })
            .await;
        }
        let estimated_tokens = assembled.estimated_tokens();
        self.publish(SendToLlmProvider {
            origin: dispatch.origin(),
            model_used,
            reasoning_effort,
            endpoint_tag,
            session_id: session_id.clone(),
            messages: assembled.messages,
            system_prompt: assembled.system_prompt,
            provider_id,
            estimated_tokens,
            tool_definitions: assembled.tool_definitions,
            dispatched_at: self.dispatched_at(session_id),
            turn: grant.turn,
            stream: grant.stream,
            tool_choice: self
                .handoff_constrains_tools(session_id)
                .then_some(ToolChoiceKind::None),
        })
        .await;
    }

    /// Assembles, or settles the minted turn as errored when assembly fails.
    pub(crate) async fn assemble_or_settle(
        &self,
        session_id: &SessionId,
        dispatch: Dispatch,
        grant: TurnGrant,
    ) -> Option<AssembledPrompt> {
        let label = match dispatch {
            Dispatch::FreshUser => "user message",
            Dispatch::BareTurn => "session resume",
            Dispatch::ToolContinuation => "tool continuation",
            Dispatch::Resume => "resume",
        };
        let assembled = self.assemble(session_id, label).await;
        if assembled.is_none() {
            self.settle_undispatched(
                session_id,
                grant,
                "The message could not be sent: assembling its context failed.",
            )
            .await;
        }
        assembled
    }

    /// The two dispatch refusals — a sign-in model with no credential, a
    /// Freehand session on a backend that forbids it — each of which pushed
    /// its own `Error` entry. `true` when the dispatch is refused and the
    /// turn settled.
    pub async fn refuse_or_settle(
        &self,
        session_id: &SessionId,
        grant: TurnGrant,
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

    /// Refuses a dispatch to a sign-in model with no saved credential.
    pub async fn refuse_without_sign_in(
        &self,
        session_id: &SessionId,
        model: Option<&str>,
    ) -> bool {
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

    /// Refuses a Freehand dispatch to the Responses backend.
    pub async fn refuse_freehand_on_responses(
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

    /// Lands `reason` in the session as an `Error` entry. The write is
    /// the session actor's — `PushChatEntry` is the same path every other
    /// non-actor publisher of an entry takes — so this actor writes no
    /// chat entry of its own.
    pub async fn push_error(&self, session_id: &SessionId, reason: String) {
        self.publish(jinn_session_history_msg::PushChatEntry {
            session_id: session_id.clone(),
            entry: ChatEntry::error(reason),
            pin: None,
        })
        .await;
    }

    /// Writes `transcript.json` for this dispatch when the session is in
    /// Freehand mode on an OpenAI-compatible model, and returns what was
    /// written for the session actor to record. A no-op for every other
    /// session. The file write is this actor's; the session-state record
    /// rides `RecordDispatch`, so the session actor stays the writer.
    pub(crate) fn stage_transcript_for(
        &self,
        session_id: &SessionId,
        assembled: &AssembledPrompt,
        model: Option<&str>,
    ) -> Option<(String, String, usize, usize)> {
        let registry = self.services.provider_registry.clone();
        let self_edit =
            jinn_system_templates::session::session_self_edits_locked(&self.state, session_id);
        let staged = self.state.with_session(|view| {
            let session = view.session.map().get(session_id)?;
            let (history, cwd) = (session.history().to_vec(), session.cwd().clone());
            match jinn_llm_support::transcript_export::stage_transcript(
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
        staged.map(|staged| {
            (
                staged.hash,
                staged.text.0,
                staged.span.start,
                staged.span.end,
            )
        })
    }

    /// A pending handoff turn is the recap request: tools stay defined for
    /// prefix continuity but the API layer forbids calls.
    fn handoff_constrains_tools(&self, session_id: &SessionId) -> bool {
        self.turns.get(session_id).handoff_pending
    }

    /// The session's in-flight-stream stamp — the dispatch's own time, as
    /// the mint wrote it. Fall back to now when the stamp is absent.
    pub(crate) fn dispatched_at(&self, session_id: &SessionId) -> jiff::Timestamp {
        self.state
            .read()
            .try_session(session_id)
            .and_then(jinn_kernel::ChatSessionState::stream_dispatched_at)
            .unwrap_or_else(jiff::Timestamp::now)
    }

    /// Resolves the model under write lock (the alloy round-robin mutates),
    /// the routing endpoint, and the reasoning effort, and pushes the
    /// outgoing token record against the admitted stamp.
    pub(crate) fn resolve_dispatch_model(
        &self,
        session_id: &SessionId,
        assembled: &AssembledPrompt,
    ) -> (
        Option<String>,
        Option<String>,
        Option<jinn_core_types::ReasoningEffort>,
        Option<String>,
        jinn_token_count_msg::TokenRecord,
    ) {
        let registry = self.services.provider_registry.clone();
        let stamp = self.dispatched_at(session_id);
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
            let pinned = match (&session.profile().model, &model_used) {
                (jinn_core_types::model_selection::ModelSelection::Single(_), Some(id)) => {
                    registry.pinned_endpoint_tag(id)
                }
                _ => None,
            };
            let endpoint_tag = jinn_provider_selection_msg::resolve_endpoint_tag(
                session.endpoint_override(),
                pinned,
            );
            let token_record = jinn_token_count_msg::TokenRecord {
                model_used: model_used.clone(),
                timestamp: stamp,
                tokens_sent: assembled.estimated_tokens(),
                tokens_received: 0,
                cost: None,
                prompt_tokens: None,
                cached_tokens: None,
            };
            (
                provider_id,
                model_used,
                reasoning_effort,
                endpoint_tag,
                token_record,
            )
        })
    }

    /// Settles a turn this actor minted and then could not dispatch, so no
    /// live turn outlives the dispatch that abandoned it. Both halves are
    /// the coordinator's: the ledger retires the stream with `Next::End`,
    /// then the settle runs inline. `failure` names the cause when the
    /// refusal did not push its own `Error` entry.
    pub async fn settle_undispatched(
        &self,
        session_id: &SessionId,
        grant: TurnGrant,
        failure: &str,
    ) {
        if !failure.is_empty() {
            self.push_error(session_id, failure.to_owned()).await;
        }
        match self.services.turn_ledger.ack_stream_ended(
            session_id,
            &grant.turn,
            &grant.stream,
            Next::End,
        ) {
            Err(refused) => {
                tracing::warn!(session_id = %session_id, turn = ?grant.turn, reason = ?refused, "undispatched-turn settle refused; the turn already ended");
            }
            // Boxed: the settle's `End` arm never re-enters a dispatch, but
            // the type-level cycle through `settle` → `continue_tool_loop`
            // → `dispatch` → here needs one boxed edge.
            Ok(Some(settlement)) => {
                Box::pin(self.settle(
                    session_id,
                    grant.turn,
                    &settlement,
                    super::settle::SettleSource::ToolClose,
                ))
                .await;
            }
            Ok(None) => {
                tracing::warn!(session_id = %session_id, "undispatched-turn settle left open work behind; the last closer settles");
            }
        }
    }
}
