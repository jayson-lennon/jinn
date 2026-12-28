use jinn_core_types::SessionId;
use jinn_kernel::BusService;
use jinn_kernel::common::actor_deps::BusPublish as _;
use jinn_session_history_msg::HistoryAppended;

/// Emit a `HistoryAppended` event.
///
/// Call this outside the write lock.
pub(in crate::session_actor) async fn emit_history_appended(
    bus: &BusService,
    session_id: &SessionId,
) {
    bus.publish(HistoryAppended {
        session_id: session_id.clone(),
    })
    .await;
}

/// The sentence a refused message leaves in a read-only session's transcript.
pub(in crate::session_actor) const READ_ONLY_REFUSAL: &str =
    "This session is read-only, so the message was not sent. Nothing further can be written to it.";

impl super::SessionPersistenceActor {
    /// Refuses new work on a read-only session before anything is pushed,
    /// minted, or dispatched.
    ///
    /// The keyboard already refuses through its validator; this is the same
    /// refusal for every path that reaches the actor without a keyboard —
    /// `/send`, `tell_session`, a bot's trigger, a queued drain. Without it
    /// a session the store refused to save kept turning, and every turn it
    /// ran was lost. The refusal is recorded as one in-memory `Error` entry
    /// so the transcript shows why the message vanished; the session is
    /// already unpersistable, so the entry is never written.
    ///
    /// A session not yet in the live map is not read-only — it is about to
    /// be created — and returns `false`.
    pub(in crate::session_actor) async fn refuse_if_read_only(
        &self,
        session_id: &SessionId,
    ) -> bool {
        let refused = {
            let mut state = self.state.write();
            match state.session.get_mut(session_id) {
                Some(session) if session.is_read_only() => {
                    session.push_entry(jinn_core_types::ChatEntry::error(READ_ONLY_REFUSAL));
                    true
                }
                _ => false,
            }
        };
        if refused {
            tracing::warn!(
                session_id = %session_id,
                "message refused: the session is read-only"
            );
            emit_history_appended(self.bus(), session_id).await;
        }
        refused
    }
}

#[cfg(test)]
pub(crate) async fn test_actor() -> super::SessionPersistenceActor {
    use jinn_kernel::common::app_state::AppState;
    use jinn_kernel::common::state::State;
    use jinn_llm_support::token_estimator::TiktokenCounter;
    use jinn_token_count_msg::HistoryWorkerChatEntryTokenCache;

    // A live turn for the active session: production mints before any token
    // or completion can arrive, so the harness mints the same way.
    let state = State::new(AppState::default_with_scope_focus());
    let services = jinn_kernel::common::services::Services::new_fake().await;
    {
        let session_id = state.read().session.active_session_id().clone();
        let _ = services.turn_ledger.mint(
            &session_id,
            jinn_kernel::common::turn_ledger::MintKind::FreshTurn,
        );
    }

    super::SessionPersistenceActor {
        state,
        services,
        counter: TiktokenCounter::o200k_base(),
        token_cache: HistoryWorkerChatEntryTokenCache::default(),
        image_converter: test_image_converter(),
        holds: super::hooks::Holds::default(),
        hook_runner: std::sync::Arc::new(super::hooks::ProcessHookRunner::new("bash".to_owned())),
    }
}

#[cfg(test)]
pub(crate) fn ensure_context_assembly(system: &trouper::system::ActorSystem) {
    let _ = jinn_context_assembly::service::ensure_spawned(system);
}

/// Delivers a stream completion the way the bus does: the session actor
/// folds it into history, then the coordinator acks the ledger and
/// settles, then the session actor receives whatever the settle published.
///
/// Both actors handle `StreamCompleted`; the order is production's —
/// the fold lands first so the history tail the coordinator reads for the
/// outcome is the one this completion wrote.
#[cfg(test)]
pub(in crate::session_actor) async fn complete_stream(
    actor: &super::SessionPersistenceActor,
    audit: &jinn_kernel::common::services::BusAudit,
    event: &jinn_inference_msg::StreamCompleted,
) {
    actor.on_stream_completed(event).await;
    let coordinator = coordinator_for(actor);
    coordinator.test_stream_completed(event).await;
    deliver_bridge(actor, audit).await;
}

/// A coordinator over the same `Services` and `State` as the test's
/// session actor: one ledger, one recording bus, two in-process actors.
///
/// A turn is settled by the coordinator and its history is written by the
/// session actor; the turn's contract tests drive the first and assert on
/// the second, so they need both over one world.
#[cfg(test)]
pub(in crate::session_actor) fn coordinator_for(
    actor: &super::SessionPersistenceActor,
) -> std::sync::Arc<jinn_turn_coordinator::coordinator_actor::CoordinatorActor> {
    // One coordinator per world: the per-session lifecycle flags live on
    // it, so a second instance over the same `Services` would be a second
    // actor with empty flags, which no production path ever sees. Keyed by
    // the `State`'s stable id, which every actor over one world shares.
    thread_local! {
        static COORDINATORS: std::cell::RefCell<
            std::collections::HashMap<jinn_slices::redraw::StateId, std::sync::Arc<jinn_turn_coordinator::coordinator_actor::CoordinatorActor>>,
        > = std::cell::RefCell::new(std::collections::HashMap::new());
    }
    COORDINATORS.with(|cell| {
        let mut map = cell.borrow_mut();
        map.entry(actor.state.id())
            .or_insert_with(|| {
                std::sync::Arc::new(
                    jinn_turn_coordinator::coordinator_actor::CoordinatorActor::for_test(
                        actor.state.clone(),
                        actor.services.clone(),
                    ),
                )
            })
            .clone()
    })
}

/// Seeds the coordinator's handoff-pending flags the way a fired
/// mid-loop gate leaves them: the recap is in flight and owes a return to
/// the live loop. The session aggregate's copy is a projection only.
#[cfg(test)]
pub(in crate::session_actor) fn seed_handoff_owed(
    actor: &super::SessionPersistenceActor,
    session_id: &jinn_core_types::SessionId,
) {
    use jinn_turn_coordinator::turns::TurnFlags;
    coordinator_for(actor).test_set_flag(session_id, |flags: &mut TurnFlags| {
        flags.handoff_pending = true;
        flags.handoff_continuation_owed = true;
    });
}

/// Seeds the coordinator's continuation-pending flags the way a fired
/// mid-loop gate leaves them.
#[cfg(test)]
pub(in crate::session_actor) fn seed_continuation_owed(
    actor: &super::SessionPersistenceActor,
    session_id: &jinn_core_types::SessionId,
) {
    use jinn_turn_coordinator::turns::TurnFlags;
    coordinator_for(actor).test_set_flag(session_id, |flags: &mut TurnFlags| {
        flags.continuation_pending = true;
        flags.continuation_loop_owed = true;
    });
}

/// Whether the coordinator's handoff-pending flag is clear.
#[cfg(test)]
pub(in crate::session_actor) fn handoff_pending(
    actor: &super::SessionPersistenceActor,
    session_id: &jinn_core_types::SessionId,
) -> bool {
    coordinator_for(actor).test_flag(session_id, |flags| flags.handoff_pending)
}

/// Whether the coordinator's handoff-continuation-owed flag is clear.
#[cfg(test)]
pub(in crate::session_actor) fn handoff_continuation_owed(
    actor: &super::SessionPersistenceActor,
    session_id: &jinn_core_types::SessionId,
) -> bool {
    coordinator_for(actor).test_flag(session_id, |flags| flags.handoff_continuation_owed)
}

/// Whether the coordinator's continuation-pending flag is set.
#[cfg(test)]
pub(in crate::session_actor) fn continuation_pending(
    actor: &super::SessionPersistenceActor,
    session_id: &jinn_core_types::SessionId,
) -> bool {
    coordinator_for(actor).test_flag(session_id, |flags| flags.continuation_pending)
}

/// Whether the coordinator's continuation-loop-owed flag is set.
#[cfg(test)]
pub(in crate::session_actor) fn continuation_loop_owed(
    actor: &super::SessionPersistenceActor,
    session_id: &jinn_core_types::SessionId,
) -> bool {
    coordinator_for(actor).test_flag(session_id, |flags| flags.continuation_loop_owed)
}

/// Hands the session actor every bridge command the audit holds, in the
/// order the coordinator publishes them — what the bus would deliver.
///
/// Each bridge type appears at most once per coordinator call, so the
/// replay walks the coordinator's publish order: the dispatch receipt and
/// the user entry first (a dispatch), the history settle before the
/// cancelled-work drain (a settle), the retry rewinds before their
/// re-dispatch. A type the audit does not hold is skipped.
///
/// The audit is left intact: the test's own assertions read it.
#[cfg(test)]
pub(in crate::session_actor) async fn deliver_bridge(
    actor: &super::SessionPersistenceActor,
    audit: &jinn_kernel::common::services::BusAudit,
) {
    // The bus delivers each message once, in publish order; so does this.
    // The audit only grows, so a per-actor cursor over its entries is what
    // tells a message already fed from a new one — a per-type replay would
    // re-run a drain or a dispatch every time a test takes a second look.
    thread_local! {
        static CURSORS: std::cell::RefCell<std::collections::HashMap<jinn_slices::redraw::StateId, usize>> =
            std::cell::RefCell::new(std::collections::HashMap::new());
    }
    // A cursor past the audit's length means the test cleared the audit
    // between two looks; start over, as a fresh audit would.
    let mut index = CURSORS.with(|c| c.borrow_mut().get(&actor.state.id()).copied().unwrap_or(0));
    if index > audit.len() {
        index = 0;
    }
    // The range grows under the loop: a delivered command can make the
    // session actor publish a reply the coordinator acts on, which
    // publishes further bridge commands. `audit.len()` is re-read each
    // pass so each lands exactly once.
    while let Some(feed) = audit.with_entry(index, classify) {
        CURSORS.with(|c| c.borrow_mut().insert(actor.state.id(), index + 1));
        index += 1;
        match feed {
            Feed::Session(msg) => deliver_session(actor, msg).await,
            Feed::Coordinator(msg) => deliver_coordinator(actor, msg).await,
            Feed::Both(msg) => deliver_both(actor, msg).await,
            Feed::Skip => {}
        }
    }
    CURSORS.with(|c| c.borrow_mut().insert(actor.state.id(), index));
}

/// A bridge message the harness can feed, with its payload owned so the
/// audit's lock is never held across an await.
#[cfg(test)]
enum Feed {
    Session(Box<dyn std::any::Any + Send>),
    Coordinator(Box<dyn std::any::Any + Send>),
    /// A message both actors handle, as the bus delivers it: the session
    /// actor's fold first, then the coordinator's ack.
    Both(Box<dyn std::any::Any + Send>),
    Skip,
}

/// Classifies one audit entry under the audit's lock; delivery happens
/// after, so the lock is short. Every input the coordinator `.handles` is
/// routed to it, so the harness runs the two-actor world as the bus would.
#[cfg(test)]
fn classify(entry: &jinn_slices::bus::RecordedMessage) -> Feed {
    use jinn_inference_msg::{CancelTurn, StreamCompleted};
    use jinn_session_msg::{GiveUpProviderRetries, RetryStalledSession, SessionPhaseChanged};
    use jinn_tools_msg::ToolExecutionCompleted;
    use jinn_turn_coordinator_msg::*;
    macro_rules! coordinator_inputs {
        ($($t:ty),* $(,)?) => { $(if let Some(m) = entry.downcast::<$t>() { return Feed::Coordinator(Box::new(m.clone())); })* };
    }
    macro_rules! session {
        ($($t:ty),* $(,)?) => { $(if let Some(m) = entry.downcast::<$t>() { return Feed::Session(Box::new(m.clone())); })* };
    }
    if let Some(m) = entry.downcast::<StreamCompleted>() {
        return Feed::Both(Box::new(m.clone()));
    }
    session!(
        RecordDispatch,
        RecordTranscriptExport,
        LandUserEntry,
        RunHandoffFold,
        SettleTurnHistory,
        DrainPendingMutations,
        AdoptTranscriptEdit,
        BuildContinuationFooter,
        RewindForRetry,
        GiveUpProviderError
    );
    coordinator_inputs!(
        ContinuationFooter,
        jinn_turn_coordinator_msg::ContinuationPrepared,
        jinn_turn_coordinator_msg::GateLanded,
        jinn_turn_coordinator_msg::DispatchPrepared,
        CancelTurn,
        jinn_turn_coordinator_msg::HistoryFolded,
        jinn_turn_coordinator_msg::EntryLanded,
        ToolExecutionCompleted,
        jinn_turn_coordinator_msg::RegisterToolBatch,
        RetryStalledSession,
        GiveUpProviderRetries,
        SessionPhaseChanged
    );
    Feed::Skip
}

/// Delivers a `StreamCompleted` the way the bus does: the session actor
/// folds it and publishes `HistoryFolded`; the coordinator acks and stages
/// its settle. The fold fact is appended to the audit behind this walk,
/// which then delivers it and the settle runs.
#[cfg(test)]
async fn deliver_both(actor: &super::SessionPersistenceActor, msg: Box<dyn std::any::Any + Send>) {
    let Some(event) = msg.downcast_ref::<jinn_inference_msg::StreamCompleted>() else {
        return;
    };
    actor.on_stream_completed(event).await;
    coordinator_for(actor).test_stream_completed(event).await;
}

#[cfg(test)]
async fn deliver_session(
    actor: &super::SessionPersistenceActor,
    msg: Box<dyn std::any::Any + Send>,
) {
    use jinn_turn_coordinator_msg::*;
    if let Some(m) = msg.downcast_ref::<RecordDispatch>() {
        actor.on_record_dispatch(m).await;
        return;
    }
    if let Some(m) = msg.downcast_ref::<RecordTranscriptExport>() {
        actor.on_record_transcript_export(m).await;
        return;
    }
    if let Some(m) = msg.downcast_ref::<LandUserEntry>() {
        actor.on_land_user_entry(m).await;
        return;
    }
    if let Some(m) = msg.downcast_ref::<RunHandoffFold>() {
        actor.on_run_handoff_fold(m).await;
        return;
    }
    if let Some(m) = msg.downcast_ref::<SettleTurnHistory>() {
        actor.on_settle_turn_history(m).await;
        return;
    }
    if let Some(m) = msg.downcast_ref::<DrainPendingMutations>() {
        actor.on_drain_pending_mutations(m).await;
        return;
    }
    if let Some(m) = msg.downcast_ref::<AdoptTranscriptEdit>() {
        actor.on_adopt_transcript_edit(m).await;
        return;
    }
    if let Some(m) = msg.downcast_ref::<BuildContinuationFooter>() {
        actor.on_build_continuation_footer(m).await;
        return;
    }
    if let Some(m) = msg.downcast_ref::<RewindForRetry>() {
        actor.on_rewind_for_retry(m).await;
        return;
    }
    if let Some(m) = msg.downcast_ref::<GiveUpProviderError>() {
        actor.on_give_up_provider_error(m).await;
    }
}

#[cfg(test)]
async fn deliver_coordinator(
    actor: &super::SessionPersistenceActor,
    msg: Box<dyn std::any::Any + Send>,
) {
    coordinator_for(actor).test_handle(&*msg).await;
}

/// A classified bridge message, with its payload owned so no lock is held across an await.
#[cfg(test)]
pub(crate) async fn test_actor_recording() -> (
    super::SessionPersistenceActor,
    jinn_kernel::common::services::BusAudit,
) {
    use jinn_kernel::common::app_state::AppState;
    use jinn_kernel::common::state::State;
    use jinn_llm_support::token_estimator::TiktokenCounter;
    use jinn_token_count_msg::HistoryWorkerChatEntryTokenCache;

    let (bus, audit) = jinn_kernel::common::services::BusService::new_recording();
    let services = jinn_kernel::common::services::Services::new_fake_with_bus(bus.clone()).await;
    ensure_context_assembly(&services.trouper_system);

    let state = State::new(AppState::default_with_scope_focus());

    // A live turn for the active session: production mints before any
    // completion or token can arrive, so the harness mints the same way.
    {
        let session_id = state.read().session.active_session_id().clone();
        let _ = services.turn_ledger.mint(
            &session_id,
            jinn_kernel::common::turn_ledger::MintKind::FreshTurn,
        );
    }

    (
        super::SessionPersistenceActor {
            state,
            services,
            counter: TiktokenCounter::o200k_base(),
            token_cache: HistoryWorkerChatEntryTokenCache::default(),
            image_converter: test_image_converter(),
            holds: super::hooks::Holds::default(),
            hook_runner: test_hook_runner(),
        },
        audit,
    )
}

#[cfg(test)]
use parking_lot::Mutex;

/// The runner the test actors hold: a recording spawner whose replies a
/// test holds back, so a hook's hold is under the test's control.
#[cfg(test)]
pub(crate) fn test_hook_runner() -> super::hooks::SharedHookRunner {
    std::sync::Arc::new(super::hooks::runner::RecordingHookRunner::default())
}

#[cfg(test)]
/// A fake session store that returns pre-loaded sessions for testing.
pub(crate) struct PopulatedFakeStore {
    summaries: parking_lot::Mutex<Vec<jinn_session_store_msg::SessionSummary>>,
    sessions: parking_lot::Mutex<Vec<jinn_session_state::SessionSnapshot>>,
    archived: parking_lot::Mutex<Vec<jinn_core_types::SessionId>>,
    saved: parking_lot::Mutex<Vec<jinn_session_state::SessionSnapshot>>,
    fail_load_summaries: parking_lot::Mutex<bool>,
    /// When set, every `save` fails: the seam for a caller that has to know
    /// a write did not land.
    fail_save: parking_lot::Mutex<bool>,
    /// The lock-release probe: when armed with the actor's state handle,
    /// every `save` attempts one `try_write` and records whether it
    /// succeeded. A save that ran while the actor still held the write lock
    /// (the regression this detects) records `false`; the released-lock flow
    /// records `true` every time — one bit per save, no timing to flake.
    write_probe: parking_lot::Mutex<Option<WriteProbe>>,
}

#[cfg(test)]
struct WriteProbe {
    state: jinn_kernel::common::state::State,
    can_write: std::sync::Arc<parking_lot::Mutex<bool>>,
}

#[cfg(test)]
impl PopulatedFakeStore {
    pub(super) fn new(sessions: &[jinn_session_state::ChatSessionState]) -> Self {
        let summaries = sessions
            .iter()
            .map(|s| jinn_session_store_msg::SessionSummary {
                session_id: s.session_id().clone(),
                title: s.title().unwrap_or("Untitled Session").to_owned(),
                updated_at: *s.updated_at(),
                created_at: *s.created_at(),
                session_state: jinn_session_store_msg::SessionState::Loaded,
                in_library: s.in_library(),
                is_bot: s.is_bot(),
                is_snapshot: false,
                parent_session: s.parent_session().clone(),
                project: s.project().cloned(),
            })
            .collect();
        Self {
            summaries: Mutex::new(summaries),
            sessions: Mutex::new(
                sessions
                    .iter()
                    .map(jinn_session_state::ChatSessionState::capture_snapshot)
                    .collect(),
            ),
            archived: Mutex::new(Vec::new()),
            saved: Mutex::new(Vec::new()),
            fail_load_summaries: Mutex::new(false),
            fail_save: Mutex::new(false),
            write_probe: Mutex::new(None),
        }
    }

    /// Arms the lock-release probe against the actor's state: every save
    /// attempts one `try_write` and ANDs the result into `can_write`.
    pub(super) fn arm_write_probe(
        &self,
        state: jinn_kernel::common::state::State,
        can_write: std::sync::Arc<parking_lot::Mutex<bool>>,
    ) {
        *self.write_probe.lock() = Some(WriteProbe { state, can_write });
    }

    /// Makes every subsequent `save` fail, until cleared.
    pub(super) fn set_fail_save(&self, fail: bool) {
        *self.fail_save.lock() = fail;
    }

    pub(super) fn last_saved_session(
        &self,
        id: &jinn_core_types::SessionId,
    ) -> Option<jinn_session_state::SessionSnapshot> {
        self.saved
            .lock()
            .iter()
            .rev()
            .find(|s| s.session_id() == id)
            .cloned()
    }

    /// Every snapshot saved as a child of `parent`, oldest first.
    pub(super) fn saved_children_of(
        &self,
        parent: &jinn_core_types::SessionId,
    ) -> Vec<jinn_session_state::SessionSnapshot> {
        self.saved
            .lock()
            .iter()
            .filter(|s| s.metadata.parent_session.as_ref() == Some(parent))
            .cloned()
            .collect()
    }
}

#[cfg(test)]
#[async_trait::async_trait]
impl jinn_session_state::SessionStore for PopulatedFakeStore {
    fn name(&self) -> &'static str {
        "populated-fake"
    }

    async fn save(
        &self,
        snapshot: &jinn_session_state::SessionSnapshot,
    ) -> Result<(), error_stack::Report<jinn_session_state::SessionStoreError>> {
        if *self.fail_save.lock() {
            return Err(error_stack::Report::new(
                jinn_session_state::SessionStoreError,
            ));
        }
        // The lock-release probe runs inside the store's save — the point
        // the save flow reaches only after the capture clone has fully
        // resolved. A try_write here fails exactly when the actor's write
        // lock is still held across the clone, which is the regression the
        // old sampling probe approximated with ratios.
        if let Some(probe) = self.write_probe.lock().as_ref() {
            let acquired = probe.state.try_write().is_some();
            *probe.can_write.lock() &= acquired;
        }
        self.saved.lock().push(snapshot.clone());
        // Upsert into the readable sessions vec (the real store persists the
        // session so later reads — fork, load — see it).
        let mut sessions = self.sessions.lock();
        match sessions
            .iter_mut()
            .find(|stored| stored.session_id() == snapshot.session_id())
        {
            Some(existing) => *existing = snapshot.clone(),
            None => sessions.push(snapshot.clone()),
        }
        Ok(())
    }

    async fn load_summaries(
        &self,
    ) -> Result<
        Vec<jinn_session_store_msg::SessionSummary>,
        error_stack::Report<jinn_session_state::SessionStoreError>,
    > {
        if *self.fail_load_summaries.lock() {
            return Err(error_stack::Report::new(
                jinn_session_state::SessionStoreError,
            ));
        }
        Ok(self.summaries.lock().clone())
    }

    async fn load_session(
        &self,
        session_id: &jinn_core_types::SessionId,
    ) -> Result<
        Option<jinn_session_state::SessionSnapshot>,
        error_stack::Report<jinn_session_state::SessionStoreError>,
    > {
        Ok(self
            .sessions
            .lock()
            .iter()
            .find(|s| s.session_id() == session_id)
            .cloned())
    }

    async fn delete(
        &self,
        _session_id: &jinn_core_types::SessionId,
    ) -> Result<(), error_stack::Report<jinn_session_state::SessionStoreError>> {
        Ok(())
    }

    async fn fork(
        &self,
        source_session_id: &jinn_core_types::SessionId,
        at_ordinal: usize,
    ) -> Result<
        jinn_core_types::SessionId,
        error_stack::Report<jinn_session_state::SessionStoreError>,
    > {
        // Mirror the SQL fork's contract: error when the source is not in the
        // store, otherwise copy entries up to and including `at_ordinal` into
        // a new child session (fresh id, parent set).
        let sessions = self.sessions.lock();
        let Some(source) = sessions
            .iter()
            .find(|s| s.session_id() == source_session_id)
            .cloned()
        else {
            return Err(error_stack::Report::new(
                jinn_session_state::SessionStoreError,
            ));
        };
        drop(sessions);
        let new_id = jinn_core_types::SessionId::new();
        let mut forked = jinn_session_state::ChatSessionState::new();
        forked.set_session_id(new_id.clone());
        forked.set_parent_session(source_session_id.clone());
        if let Some(title) = source.title() {
            forked.set_title(title.to_owned());
        }
        for entry in source.history().iter().take(at_ordinal + 1) {
            forked.push_entry(entry.clone());
        }
        let forked = forked.capture_snapshot();
        self.sessions.lock().push(forked);
        // Keep summaries in sync so follow-up loads see the fork.
        self.summaries
            .lock()
            .push(jinn_session_store_msg::SessionSummary {
                session_id: new_id.clone(),
                title: source.title().unwrap_or("Untitled Session").to_owned(),
                updated_at: source.metadata.updated_at,
                created_at: source.metadata.created_at,
                session_state: jinn_session_store_msg::SessionState::Loaded,
                in_library: false,
                is_bot: false,
                is_snapshot: false,
                parent_session: Some(source_session_id.clone()),
                project: source.metadata.project.clone(),
            });
        Ok(new_id)
    }

    async fn set_archived(
        &self,
        session_id: &jinn_core_types::SessionId,
        archived: bool,
    ) -> Result<(), error_stack::Report<jinn_session_state::SessionStoreError>> {
        if archived {
            self.archived.lock().push(session_id.clone());
        }
        Ok(())
    }

    async fn set_archived_many(
        &self,
        session_ids: &[jinn_core_types::SessionId],
        archived: bool,
    ) -> Result<(), error_stack::Report<jinn_session_state::SessionStoreError>> {
        if archived {
            let mut archived = self.archived.lock();
            archived.extend(session_ids.iter().cloned());
        }
        Ok(())
    }

    async fn set_in_library(
        &self,
        session_id: &jinn_core_types::SessionId,
        in_library: bool,
    ) -> Result<(), error_stack::Report<jinn_session_state::SessionStoreError>> {
        for summary in self.summaries.lock().iter_mut() {
            if &summary.session_id == session_id {
                summary.in_library = in_library;
            }
        }
        Ok(())
    }

    async fn load_unarchived_summaries(
        &self,
    ) -> Result<
        Vec<jinn_session_store_msg::SessionSummary>,
        error_stack::Report<jinn_session_state::SessionStoreError>,
    > {
        Ok(self.summaries.lock().clone())
    }

    async fn dirty_session_ids(
        &self,
    ) -> Result<
        Vec<jinn_core_types::SessionId>,
        error_stack::Report<jinn_session_state::SessionStoreError>,
    > {
        Ok(Vec::new())
    }

    async fn reindex_session_chunk(
        &self,
        _session_id: &jinn_core_types::SessionId,
        _max_entries: usize,
    ) -> Result<bool, error_stack::Report<jinn_session_state::SessionStoreError>> {
        Ok(true)
    }

    async fn pending_dirty_count(
        &self,
    ) -> Result<usize, error_stack::Report<jinn_session_state::SessionStoreError>> {
        Ok(0)
    }

    async fn search(
        &self,
        _params: jinn_session_store_msg::SearchParams,
    ) -> Result<
        jinn_session_store_msg::SearchOutcome,
        error_stack::Report<jinn_session_state::SessionStoreError>,
    > {
        Ok(jinn_session_store_msg::SearchOutcome {
            total_matches: 0,
            per_session: Vec::new(),
            hits: Vec::new(),
        })
    }

    async fn fetch_window(
        &self,
        _session_id: &jinn_core_types::SessionId,
        _anchor: &jinn_core_types::ChatEntryId,
        _context: usize,
    ) -> Result<
        Option<jinn_session_store_msg::TranscriptWindow>,
        error_stack::Report<jinn_session_state::SessionStoreError>,
    > {
        Ok(None)
    }

    async fn fetch_tail(
        &self,
        _session_id: &jinn_core_types::SessionId,
        _limit: usize,
    ) -> Result<
        Option<jinn_session_store_msg::TranscriptWindow>,
        error_stack::Report<jinn_session_state::SessionStoreError>,
    > {
        Ok(None)
    }
}

#[cfg(test)]
pub(crate) async fn test_actor_with_store_recording(
    sessions: Vec<jinn_session_state::ChatSessionState>,
) -> (
    super::SessionPersistenceActor,
    std::sync::Arc<PopulatedFakeStore>,
    jinn_kernel::common::services::BusAudit,
) {
    let store = std::sync::Arc::new(PopulatedFakeStore::new(&sessions));
    let (bus, audit) = jinn_kernel::common::services::BusService::new_recording();
    let services = jinn_kernel::TestServices::builder()
        .session_store(jinn_session_state::SessionStoreService::new(store.clone()))
        .with_bus(bus)
        .build();

    // A live turn for the active session: production mints before any
    // completion can arrive, so the harness mints the same way. One `State`
    // is built here and handed to the actor — the minted session id and the
    // actor's active session must be the same one.
    let state = jinn_kernel::common::state::State::new(
        jinn_kernel::common::app_state::AppState::default_with_scope_focus(),
    );
    {
        let session_id = state.read().session.active_session_id().clone();
        let _ = services.turn_ledger.mint(
            &session_id,
            jinn_kernel::common::turn_ledger::MintKind::FreshTurn,
        );
    }

    (
        super::SessionPersistenceActor {
            state,
            services,
            counter: jinn_llm_support::token_estimator::TiktokenCounter::o200k_base(),
            token_cache: jinn_token_count_msg::HistoryWorkerChatEntryTokenCache::default(),
            image_converter: test_image_converter(),
            holds: super::hooks::Holds::default(),
            hook_runner: test_hook_runner(),
        },
        store,
        audit,
    )
}

/// Constructs an [`ImageConverterService`] for tests. Uses a no-op
/// converter so tests don't spawn ImageMagick. Actors that test the
/// conversion path inject their own converter.
#[cfg(test)]
pub(in crate::session_actor) fn test_image_converter()
-> jinn_llm_support::image_convert::ImageConverterService {
    jinn_llm_support::image_convert::ImageConverterService::unavailable()
}
