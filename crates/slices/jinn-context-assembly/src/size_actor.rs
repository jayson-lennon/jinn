//! Context size actor - recalculates active session context size after changes.
//!
//! A trouper [`ServiceActor`] subscribed to the slice's
//! `jinn.context-assembly` topic (fed by the kernel bridge's forward
//! routes). It folds the events that affect context size and runs
//! `assemble_prompt()` to update `cached_context_size` for the active
//! session.
//!
//! Events are debounced: the first context-affecting event opens a short
//! window ([`RECALC_DEBOUNCE`]) and every event landing inside it is
//! absorbed, so one recalculation serves a whole burst. A prune batch
//! publishes one `ContextOverrideChanged` per changed entry, and one
//! full-context assembly per event is what once wedged every session.

use trouper::actor::ActorPath;
use trouper::actor::{MsgHandler, ServiceActor};
use trouper::context::MsgCtx;
use trouper::registry::RegistryError;
use trouper::system::ActorSystem;

use crate::inputs_snapshot::assemble_via_service;
use crate::inputs_snapshot::build_assembly_inputs as build_assembly_inputs_snapshot;
use jinn_context_assembly_msg::ContextOverrideChanged;
use jinn_kernel::common::state::State;
use jinn_kernel::protocol::system::ActiveSessionChanged;
use jinn_session_history_msg::ChatEntryPinChanged;
use jinn_session_history_msg::HistoryAppended;
use jinn_session_store_msg::SessionLoadCompleted;
use tracing::error;

/// The context size actor's static trouper path.
pub const CONTEXT_SIZE_PATH: &str = "context-size";

/// How the context size actor's inbox behaves when it would be full.
///
/// Production always spawns [`SizeMailbox::Unbounded`]. The other variant
/// exists only so a test can pin why: it spawns the trouper default and
/// shows a slow recalculation parking the session actor that publishes into
/// this inbox.
#[derive(Debug, Clone, Copy)]
pub(crate) enum SizeMailbox {
    /// Never refuse: the debounce bounds the work, and the inbox only ever
    /// holds one in-flight fan-out.
    Unbounded,
    /// Trouper's default — a 64-slot inbox whose sender waits for room.
    /// Built only by the test that pins why `Unbounded` is load-bearing.
    #[cfg(test)]
    BlockingDefault,
}

/// How long the first context-affecting event waits before one recalculation
/// runs. Every event inside the window is absorbed into that one run.
const RECALC_DEBOUNCE: std::time::Duration = std::time::Duration::from_millis(50);

/// The debounce window closed: the actor owes one recalculation if any event
/// landed since the window opened.
///
/// Actor-private — scheduled to self through [`MsgCtx::schedule_self`], never
/// published, and no other slice sends it.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    serde::Serialize,
    serde::Deserialize,
    trouper::schema::Command,
)]
#[schema(description = "The context-size recalculation debounce window closed.")]
struct ContextSizeRecalcTick;

impl jinn_slices::BusMessage for ContextSizeRecalcTick {}

/// Recalculates context size for the active session after context-affecting changes.
///
/// Folds the events that change what's included in the assembled prompt
/// (history additions, context overrides, pin changes, session switches)
/// and updates `cached_context_size` so the status bar stays accurate.
pub struct ContextSizeActor {
    /// Shared application state.
    state: State,
    /// Runtime services (the trouper system for assembly asks).
    services: jinn_kernel::common::services::Services,
    /// Whether an event landed that no recalculation has served yet.
    recalc_dirty: bool,
    /// Whether a debounce timer is armed. One at a time: a second event
    /// inside the window only sets `recalc_dirty`.
    recalc_armed: bool,
}

impl ServiceActor for ContextSizeActor {
    #[expect(
        clippy::unused_async_trait_impl,
        reason = "trait contract: init is never called (spawn uses init_with)"
    )]
    async fn init(_args: &trouper::json::Json) -> Result<Self, error_stack::Report<RegistryError>> {
        // Never called: the spawn helper injects the state handle and
        // services via `init_with`.
        Err(
            error_stack::IntoReport::into_report(RegistryError::InvalidSpec)
                .attach("ContextSizeActor is spawned via init_with"),
        )
    }
}

impl ContextSizeActor {
    /// Spawns the actor at its static path with an unbounded inbox. The
    /// caller subscribes the returned path to the context-assembly topic
    /// (composition's `SliceHost::subscribe_service`) — subscribe is the
    /// readiness point, so it must follow this call before any publish.
    ///
    /// The inbox is unbounded on purpose. This actor is the one consumer of
    /// `ContextOverrideChanged`, and the session actor publishes one per
    /// changed entry while holding its own turn — each `publish` awaited in
    /// order. A bounded, blocking inbox couples that publisher to this
    /// actor's latency: the moment a recalculation parks here for a full
    /// assembly, the inbox fills and the session actor itself parks on its
    /// next publish, taking every session's input and cancel down with it.
    /// The debounce is the real backpressure (one assembly per window); the
    /// inbox only ever holds one in-flight fan-out, so it never refuses.
    pub fn spawn(
        system: &ActorSystem,
        state: State,
        services: jinn_kernel::common::services::Services,
    ) -> ActorPath {
        Self::spawn_with_mailbox(system, state, services, SizeMailbox::Unbounded)
    }

    /// Spawns the actor with an explicit inbox policy.
    ///
    /// Production goes through [`Self::spawn`]. The only other caller is the
    /// test that pins why the inbox must be unbounded: it spawns the trouper
    /// default and shows a slow recalculation parking the publisher.
    pub(crate) fn spawn_with_mailbox(
        system: &ActorSystem,
        state: State,
        services: jinn_kernel::common::services::Services,
        mailbox: SizeMailbox,
    ) -> ActorPath {
        let builder = trouper::builder::spawn_service_builder::<Self>(system)
            .at(ActorPath::new(CONTEXT_SIZE_PATH))
            .init_with({
                move || {
                    let state = state.clone();
                    let services = services.clone();
                    Box::pin(async move {
                        Ok(Self {
                            state,
                            services,
                            recalc_dirty: false,
                            recalc_armed: false,
                        })
                    })
                }
            })
            .handles::<HistoryAppended>()
            .handles::<ContextOverrideChanged>()
            .handles::<ActiveSessionChanged>()
            .handles::<ChatEntryPinChanged>()
            .handles::<SessionLoadCompleted>()
            // The debounce timer lands here; `schedule_self` drops silently
            // on a type the actor does not declare.
            .handles::<ContextSizeRecalcTick>();
        match mailbox {
            SizeMailbox::Unbounded => builder.mailbox_unbounded().start(),
            // Nothing to set: trouper's default is a 64-slot blocking inbox,
            // which is the shape this actor had before the unbounded one.
            #[cfg(test)]
            SizeMailbox::BlockingDefault => builder.start(),
        }
    }

    /// Records that context changed and arms the debounce window if none is open.
    ///
    /// The first event in a window arms one timer; every later event inside
    /// the window only marks the recalculation owed. The timer's handler
    /// takes the owed flag, so an event landing *during* a recalculation
    /// (the flag is already cleared, no timer armed) opens the next window
    /// and exactly one follow-up runs.
    fn mark_dirty_and_arm(&mut self, ctx: &MsgCtx<'_>) {
        self.recalc_dirty = true;
        if self.recalc_armed {
            return;
        }
        self.recalc_armed = true;
        ctx.schedule_self(ContextSizeRecalcTick, RECALC_DEBOUNCE);
    }

    /// Recalculate context size for the active session.
    ///
    /// The CPU-intensive `assemble_prompt` call is moved into
    /// `tokio::task::spawn_blocking` to avoid consuming the async worker's
    /// coop budget during startup bursts.
    ///
    /// The session's size generation is snapshotted alongside the assembly
    /// inputs and re-checked before the write: a compaction apply
    /// invalidates the cache and bumps the generation while this task is
    /// in flight, and a recalc that snapshotted before the fold must not
    /// re-poison the cache with the pre-fold total after it. A moved
    /// generation discards the write — the fold's own events schedule a
    /// fresh recalc, so the next honest number lands anyway.
    pub(crate) async fn recalculate(&self) {
        let (session_id, generation_snapshot) = {
            let state = self.state.read();
            let active = state.session.active_session_id();
            // A decision record never takes a chat turn, so there is no
            // chat prompt to size. Assembling one would write a figure
            // built from tools and a system prompt that were never sent;
            // its real request is already in its ledger row.
            if state
                .try_session(active)
                .is_some_and(jinn_session_state::ChatSessionState::is_decision_record)
            {
                return;
            }
            (
                active.clone(),
                state
                    .try_session(active)
                    .map(jinn_session_state::ChatSessionState::size_generation),
            )
        };

        let state_clone = self.state.clone();
        let id_for_blocking = session_id.clone();
        let result = async {
            let inputs = {
                let guard = state_clone.read();
                build_assembly_inputs_snapshot(&guard, &id_for_blocking)
            };
            assemble_via_service(&self.services, inputs).await
        }
        .await;

        match result {
            Ok(prompt) => {
                let Some(snapshotted) = generation_snapshot else {
                    return;
                };
                // The staleness window is the whole ask above: a fold's
                // synchronous drain ran on this session while the assembly
                // was in flight, invalidating the cache and bumping the
                // generation. The re-read below sees the moved value, and
                // the write is discarded — the pre-fold total never lands.
                // The fold's own HistoryAppended event schedules a fresh
                // recalc, so the next honest number arrives anyway.
                let stale = {
                    let state = self.state.read();
                    state
                        .try_session(&session_id)
                        .is_some_and(|session| session.size_generation_moved_since(snapshotted))
                };
                if stale {
                    tracing::debug!(
                        session_id = %session_id,
                        "context-size recalculate superseded by a compaction invalidation; discarding write"
                    );
                    return;
                }
                let assembled_tokens = prompt.estimated_tokens();
                let system_tokens = prompt.system_tokens();
                self.state.with_session(|view| {
                    if let Some(session) = view.session.map().get_mut(&session_id) {
                        session.set_context_sizes(assembled_tokens, system_tokens);
                    }
                });
            }
            Err(join_err) => {
                error!(error = %join_err, "context-size recalculate task failed");
            }
        }
    }
}

impl MsgHandler<HistoryAppended> for ContextSizeActor {
    async fn handle(&mut self, _msg: &HistoryAppended, ctx: &mut MsgCtx<'_>) {
        self.mark_dirty_and_arm(ctx);
    }
}

impl MsgHandler<ContextOverrideChanged> for ContextSizeActor {
    async fn handle(&mut self, _msg: &ContextOverrideChanged, ctx: &mut MsgCtx<'_>) {
        self.mark_dirty_and_arm(ctx);
    }
}

impl MsgHandler<ActiveSessionChanged> for ContextSizeActor {
    async fn handle(&mut self, _msg: &ActiveSessionChanged, ctx: &mut MsgCtx<'_>) {
        self.mark_dirty_and_arm(ctx);
    }
}

impl MsgHandler<ChatEntryPinChanged> for ContextSizeActor {
    async fn handle(&mut self, _msg: &ChatEntryPinChanged, ctx: &mut MsgCtx<'_>) {
        self.mark_dirty_and_arm(ctx);
    }
}

impl MsgHandler<SessionLoadCompleted> for ContextSizeActor {
    async fn handle(&mut self, _msg: &SessionLoadCompleted, ctx: &mut MsgCtx<'_>) {
        self.mark_dirty_and_arm(ctx);
    }
}

impl MsgHandler<ContextSizeRecalcTick> for ContextSizeActor {
    async fn handle(&mut self, _msg: &ContextSizeRecalcTick, _ctx: &mut MsgCtx<'_>) {
        // The window closed; a stale tick with nothing owed is a no-op.
        self.recalc_armed = false;
        if !self.recalc_dirty {
            return;
        }
        // Taken before the await: an event landing while the assembly is in
        // flight finds the flag clear and no timer armed, so it opens the
        // next window and exactly one follow-up runs.
        self.recalc_dirty = false;
        self.recalculate().await;
    }
}

#[cfg(test)]
mod tests {
    #![allow(
        clippy::expect_used,
        clippy::panic,
        clippy::unreachable,
        clippy::indexing_slicing,
        reason = "test code"
    )]

    use super::*;
    use jinn_kernel::common::app_state::AppState;
    use jinn_kernel::protocol::ChatEntry;
    use jinn_session_state::ChatSessionState;

    async fn test_actor() -> ContextSizeActor {
        let services = jinn_kernel::Services::new_fake().await;
        {
            // Spawn the service directly: this crate IS the slice under test.
            // The service is a router over a worker pool, so the pool comes
            // with it — a router without workers dead-letters every ask.
            let _ = crate::service::spawn(&services.trouper_system);
            let _ = crate::service::spawn_workers(&services.trouper_system);
        }
        ContextSizeActor {
            state: State::new(AppState::default()),
            services,
            recalc_dirty: false,
            recalc_armed: false,
        }
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn recalculate_updates_context_size_for_active_session() {
        // Given an actor with a session that has history.
        let actor = test_actor().await;
        let session_id = {
            let mut state = actor.state.write();
            state
                .active_session_mut()
                .push_entry(ChatEntry::user("hello world"));
            state.session.active_session_id().clone()
        };

        // When recalculating.
        actor.recalculate().await;

        // Then context_size is set to a positive value.
        let state = actor.state.read();
        let session = state.session.get(&session_id).expect("session");
        let ctx_size = session.context_size().expect("context size should be set");
        assert!(
            ctx_size > 0,
            "context_size should be positive, got {ctx_size}"
        );
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn recalculate_updates_after_entry_added() {
        // Given an actor with empty session.
        let actor = test_actor().await;
        let session_id = {
            let state = actor.state.read();
            state.session.active_session_id().clone()
        };

        // Recalculate with empty history.
        actor.recalculate().await;
        let size_before = {
            let state = actor.state.read();
            state
                .session
                .get(&session_id)
                .expect("session")
                .context_size()
                .expect("should be set")
        };

        // When adding an entry and recalculating.
        {
            let mut state = actor.state.write();
            state
                .active_session_mut()
                .push_entry(ChatEntry::user("a long message that adds tokens"));
        }
        actor.recalculate().await;

        // Then context_size increased.
        let size_after = {
            let state = actor.state.read();
            state
                .session
                .get(&session_id)
                .expect("session")
                .context_size()
                .expect("should be set")
        };
        assert!(
            size_after > size_before,
            "context_size should increase after adding entry: {size_after} vs {size_before}"
        );
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn recalculate_handles_empty_session_gracefully() {
        // Given an actor with empty session.
        let actor = test_actor().await;

        // When recalculating.
        actor.recalculate().await;

        // Then context_size is set (system prompt only).
        let state = actor.state.read();
        let ctx_size = state
            .active_session()
            .context_size()
            .expect("should be set even for empty session");
        // Should have some tokens from the system prompt / env context.
        assert!(
            ctx_size > 0,
            "context_size should be positive even for empty session, got {ctx_size}"
        );
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn recalculate_only_updates_active_session() {
        // Given an actor with two sessions.
        let actor = test_actor().await;
        let second = ChatSessionState::new();
        let second_id = second.session_id().clone();
        {
            let mut state = actor.state.write();
            state.session.insert(second);
            // Active session has history, second does not.
            state
                .active_session_mut()
                .push_entry(ChatEntry::user("hello"));
        }

        // When recalculating.
        actor.recalculate().await;

        // Then active session has context_size set, second does not.
        let state = actor.state.read();
        assert!(
            state.active_session().context_size().is_some(),
            "active session should have context_size"
        );
        assert!(
            state
                .session
                .get(&second_id)
                .expect("second")
                .context_size()
                .is_none(),
            "non-active session should not have context_size set"
        );
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn recalculate_leaves_a_decision_records_context_size_unset() {
        // Given a decision record as the active session.
        let actor = test_actor().await;
        let mut node = ChatSessionState::new();
        node.set_origin(jinn_session_msg::SessionOrigin::Automated);
        node.push_entry(ChatEntry::tool_call("tc_1", "decide", "{}"));
        let node_id = node.session_id().clone();
        {
            let mut state = actor.state.write();
            state.session.insert(node);
            assert!(state.session.set_active(node_id));
        }

        // When recalculating.
        actor.recalculate().await;

        // Then no chat-prompt figure was written: the record's request is
        // its ledger row's, not an assembly of tools it never received.
        let state = actor.state.read();
        assert!(
            state.active_session().context_size().is_none(),
            "a decision record must not have a context_size"
        );
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn recalculate_writes_the_system_share_alongside_the_total() {
        // Given an actor with a session that has history.
        let actor = test_actor().await;
        let session_id = {
            let mut state = actor.state.write();
            state
                .active_session_mut()
                .push_entry(ChatEntry::user("hello world"));
            state.session.active_session_id().clone()
        };

        // When recalculating.
        actor.recalculate().await;

        // Then both halves of the size pair are set, and the work size is
        // the total minus the system share — the gate's input is defined.
        let state = actor.state.read();
        let session = state.session.get(&session_id).expect("session");
        let total = session.context_size().expect("total set");
        let system = session
            .work_size()
            .map(|work| total - work)
            .expect("work size defined");
        assert!(system > 0, "system share should be positive");
        assert!(
            system < total,
            "system share must be part of the total: {system} vs {total}"
        );
        assert_eq!(
            session.work_size(),
            Some(total.saturating_sub(system)),
            "work size is total minus system"
        );
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn a_write_after_a_compaction_invalidation_is_discarded() {
        // Given an actor whose session carries a pending fold batch: the
        // recalc snapshots the generation, the assembly ask runs, and the
        // fold invalidates the cache while that ask is in flight.
        let actor = test_actor().await;
        let session_id = {
            let mut state = actor.state.write();
            let session = state.active_session_mut();
            let entry = ChatEntry::user("work that will fold");
            let entry_id = entry.id.clone();
            session.push_entry(entry);
            session.queue_mutations(vec![jinn_core_types::HistoryMutation::SetContextOverride {
                entry_id,
                value: jinn_core_types::ContextOverride::ForcedExclude,
                source: jinn_core_types::ChangeSource::Worker {
                    name: "handoff-compaction".to_owned(),
                },
            }]);
            state.session.active_session_id().clone()
        };
        let invalidate_during_ask = {
            let state = actor.state.clone();
            let fold_session = session_id.clone();
            async move {
                // Yield until the actor's snapshot is taken and the ask is
                // underway, then run the fold's synchronous drain.
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
                state.with_session(|view| {
                    let _ = view
                        .session
                        .map()
                        .get_or_create(&fold_session)
                        .drain_and_apply_pending_mutations();
                });
            }
        };
        let ((), ()) = tokio::join!(actor.recalculate(), invalidate_during_ask);

        // When the recalc finishes against the moved generation.
        // (Both tasks completed above.)

        // Then the write is discarded: the cache stays invalidated — the
        // pre-fold total never re-poisons it.
        let state = actor.state.read();
        let session = state.session.get(&session_id).expect("session");
        assert!(
            session.context_size().is_none(),
            "stale write must not land"
        );
        assert_eq!(session.work_size(), None);
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn a_write_at_an_unmoved_generation_lands() {
        // Given an actor whose recalc runs with no invalidation in flight.
        let actor = test_actor().await;
        let session_id = {
            let mut state = actor.state.write();
            state
                .active_session_mut()
                .push_entry(ChatEntry::user("hello world"));
            state.session.active_session_id().clone()
        };

        // When the recalc completes.
        actor.recalculate().await;

        // Then the honest sizes land.
        let state = actor.state.read();
        let session = state.session.get(&session_id).expect("session");
        assert!(session.context_size().is_some(), "fresh write should land");
        assert!(session.work_size().is_some());
    }

    // ── Debounce ──────────────────────────────────────────────────────
    //
    // Driven through a spawned actor so `schedule_self` has a scheduler,
    // against the counting test stub (an `AssembleContext` ask is not a bus
    // message, so a bus recorder never sees it).
    //
    // The window is driven by REAL time, not tokio's paused clock: the fake
    // `Services` spawn their actor system onto the shared test runtime — a
    // separate real-clocked runtime — so `schedule_self`'s sleep lives
    // outside the `#[tokio::test]` runtime and `time::advance` cannot
    // reach it. Each test sleeps past the window and yields to let the
    // actor's timer land.

    /// Sleeps past one debounce window and lets the actor's timer land.
    async fn pass_window() {
        tokio::time::sleep(RECALC_DEBOUNCE * 3).await;
        settle().await;
    }

    /// Spawns the counting stub and a size actor on one fake `Services`,
    /// and yields until both have drained their startup mail.
    async fn spawned_debounce_actor() -> (
        jinn_kernel::Services,
        State,
        std::sync::Arc<std::sync::atomic::AtomicUsize>,
    ) {
        let services = jinn_kernel::Services::new_fake().await;
        let (_, ask_count) = crate::assembly_test_bridge::spawn(&services.trouper_system);
        let state = State::new(AppState::default());
        ContextSizeActor::spawn(&services.trouper_system, state.clone(), services.clone());
        settle().await;
        (services, state, ask_count)
    }

    // ── Flood under a slow consumer ───────────────────────────────────
    //
    // A recalculation is often already in flight when a fan-out starts: a
    // `HistoryAppended` from the tool result armed the window, the tick
    // fired, and the size actor is parked inside a slow `recalculate()`
    // while the session actor begins publishing overrides. With a blocking
    // inbox that park reaches back and parks the publisher. These tests
    // arrange exactly that and assert what the publisher sees.
    //
    // One park interval and one deadline are shared by the A/B pair so the
    // only thing that varies between them is the inbox policy.

    /// How long the slow stub parks every ask. Deliberately longer than
    /// [`FLOOD_DEADLINE`]: a consumer parked this long must be fatal to a
    /// publisher behind a blocking inbox, and invisible to one behind an
    /// unbounded inbox. In the wild the assembly that caused the stall ran
    /// ~16 s; this only needs to outlast the deadline to prove the point.
    const SLOW_PARK: std::time::Duration = std::time::Duration::from_millis(3_000);

    /// How long the publisher gets to push the whole flood. An unbounded
    /// inbox finishes in well under a second; a 64-slot blocking one stalls
    /// for every `SLOW_PARK` the actor is parked, many times over.
    const FLOOD_DEADLINE: std::time::Duration = std::time::Duration::from_secs(2);

    /// How many overrides one flood pushes — the order of a real prune batch
    /// on a multi-thousand-entry session, and far past any bounded inbox.
    const FLOOD_LEN: usize = 5_000;

    /// Spawns the slow stub and a size actor with the given inbox policy,
    /// on one fake `Services`, with one entry to override.
    async fn spawned_flood_actor(
        mailbox: SizeMailbox,
    ) -> (
        jinn_kernel::Services,
        State,
        std::sync::Arc<std::sync::atomic::AtomicUsize>,
    ) {
        let services = jinn_kernel::Services::new_fake().await;
        let (_, ask_count) =
            crate::assembly_test_bridge::spawn_slow(&services.trouper_system, SLOW_PARK);
        let state = State::new(AppState::default());
        ContextSizeActor::spawn_with_mailbox(
            &services.trouper_system,
            state.clone(),
            services.clone(),
            mailbox,
        );
        settle().await;
        seed_one_entry(&state);
        (services, state, ask_count)
    }

    /// Like [`spawned_flood_actor`], but spawns the size actor through the
    /// production `ContextSizeActor::spawn` — so the inbox under test is the
    /// one production actually gets.
    async fn spawned_production_flood_actor() -> (
        jinn_kernel::Services,
        State,
        std::sync::Arc<std::sync::atomic::AtomicUsize>,
    ) {
        let services = jinn_kernel::Services::new_fake().await;
        let (_, ask_count) =
            crate::assembly_test_bridge::spawn_slow(&services.trouper_system, SLOW_PARK);
        let state = State::new(AppState::default());
        ContextSizeActor::spawn(&services.trouper_system, state.clone(), services.clone());
        settle().await;
        seed_one_entry(&state);
        (services, state, ask_count)
    }

    /// Pushes `FLOOD_LEN` overrides as fast as the bus takes them, off the
    /// test task so the test can race the publisher against a deadline.
    fn flood(services: &jinn_kernel::Services, state: &State) -> tokio::task::JoinHandle<()> {
        let services = services.clone();
        let state = state.clone();
        tokio::spawn(async move {
            for _ in 0..FLOOD_LEN {
                services.bus.publish(override_changed(&state)).await;
            }
        })
    }

    /// Lets every spawned task and scheduled timer run to its next park.
    async fn settle() {
        for _ in 0..50 {
            tokio::task::yield_now().await;
        }
    }

    /// A context-override change for the active session's first entry.
    fn override_changed(state: &State) -> ContextOverrideChanged {
        let guard = state.read();
        let session = guard.active_session();
        ContextOverrideChanged {
            session_id: guard.session.active_session_id().clone(),
            entry_id: session.history().first().expect("one entry").id.clone(),
        }
    }

    fn history_appended(state: &State) -> HistoryAppended {
        let guard = state.read();
        HistoryAppended {
            session_id: guard.session.active_session_id().clone(),
        }
    }

    /// Seeds the active session with one entry so an override has an id.
    fn seed_one_entry(state: &State) {
        state
            .write()
            .active_session_mut()
            .push_entry(ChatEntry::user("hello world"));
    }

    fn asks(ask_count: &std::sync::Arc<std::sync::atomic::AtomicUsize>) -> usize {
        ask_count.load(std::sync::atomic::Ordering::SeqCst)
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn override_burst_triggers_one_assembly_ask() {
        // Given a spawned size actor with one entry to override.
        let (services, state, ask_count) = spawned_debounce_actor().await;
        seed_one_entry(&state);

        // When 50 overrides change inside one window, and the window closes.
        for _ in 0..50 {
            services.bus.publish(override_changed(&state)).await;
        }
        pass_window().await;

        // Then exactly one assembly was asked.
        assert_eq!(
            asks(&ask_count),
            1,
            "a burst inside one window must collapse to one recalculation"
        );
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn five_thousand_overrides_ask_a_bounded_number_of_assemblies() {
        // Given the slow stub and an unbounded size actor with one entry.
        let (services, state, ask_count) = spawned_flood_actor(SizeMailbox::Unbounded).await;

        // When five thousand overrides are published back-to-back, and the
        // last window closes.
        //
        // One override opens the window and the slow stub parks the first
        // recalculation; the flood then lands while it is in flight. The
        // claim is a bound, not an exact count: the pre-debounce actor asked
        // once per event (5,000).
        services.bus.publish(override_changed(&state)).await;
        pass_window().await;
        flood(&services, &state)
            .await
            .expect("the flood task must not panic");
        pass_window().await;

        // Then the ask count stays in the tens, not the thousands: cost is
        // per window, never per event.
        let asked = asks(&ask_count);
        assert!(
            asked <= 64,
            "5,000 events must cost a bounded number of assemblies, got {asked}"
        );
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn a_slow_assembly_never_parks_the_flood_publisher() {
        // Given the slow stub (every ask parks for `SLOW_PARK`), the size
        // actor through the production `spawn` (the unbounded inbox is
        // whatever production ships, not what the test picks), and a
        // recalculation already in flight.
        let (services, state, _ask_count) = spawned_production_flood_actor().await;
        services.bus.publish(override_changed(&state)).await;
        pass_window().await;

        // When the fan-out pushes five thousand overrides while that
        // recalculation is still parked, and the publisher is raced against
        // a two-second deadline.
        let publisher = flood(&services, &state);

        // Then every publish completes inside the deadline: the actor is
        // parked on the slow ask and draining nothing, and the publisher
        // does not wait on it.
        tokio::time::timeout(FLOOD_DEADLINE, publisher)
            .await
            .expect("an unbounded inbox must never park the fan-out publisher on a recalculation in flight")
            .expect("the flood task must not panic");
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn a_blocking_mailbox_parks_the_flood_publisher() {
        // Given the slow stub (every ask parks for `SLOW_PARK`), the size actor
        // spawned with trouper's default 64-slot blocking inbox, and a
        // recalculation already in flight: one override landed, the window
        // closed, and the actor is parked inside the slow ask. This is the
        // real shape — the stall in the wild began 2 ms into a fan-out that
        // started while a recalc was already running, not 50 ms in.
        let (services, state, _ask_count) = spawned_flood_actor(SizeMailbox::BlockingDefault).await;
        services.bus.publish(override_changed(&state)).await;
        pass_window().await;

        // When the fan-out now pushes five thousand overrides while that
        // recalculation is still parked, under a two-second deadline.
        let publisher = flood(&services, &state);
        let abort = publisher.abort_handle();

        // Then the publisher is parked: the actor is not draining, its 64
        // slots fill, and the next publish waits on the actor — once per
        // slow ask, for as long as the fan-out lasts.
        let outcome = tokio::time::timeout(FLOOD_DEADLINE, publisher).await;
        assert!(
            outcome.is_err(),
            "a blocking inbox must park the fan-out publisher behind a recalculation in flight"
        );
        // Dropping a timed-out `JoinHandle` does not cancel its task; stop
        // the parked flood explicitly so it does not outlive the test.
        abort.abort();
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn a_flood_does_not_wedge_the_publisher() {
        // Given the slow stub, the production size actor, and a
        // recalculation already parked on the slow ask.
        let (services, state, _ask_count) = spawned_flood_actor(SizeMailbox::Unbounded).await;
        services.bus.publish(override_changed(&state)).await;
        pass_window().await;

        // When five thousand overrides are published and the publish side
        // is raced against a generous deadline.
        let publisher = flood(&services, &state);

        // Then every publish completed: the actor is parked and draining
        // nothing, and the publisher never waited on it.
        tokio::time::timeout(std::time::Duration::from_secs(30), publisher)
            .await
            .expect("the publisher must never be wedged by the recalc flood")
            .expect("the flood task must not panic");
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn history_appended_and_override_change_coalesce() {
        // Given a spawned size actor with one entry.
        let (services, state, ask_count) = spawned_debounce_actor().await;
        seed_one_entry(&state);

        // When three appends and two overrides land in one window, and it closes.
        for _ in 0..3 {
            services.bus.publish(history_appended(&state)).await;
        }
        for _ in 0..2 {
            services.bus.publish(override_changed(&state)).await;
        }
        pass_window().await;

        // Then every kind of event in the window rides one assembly.
        assert_eq!(
            asks(&ask_count),
            1,
            "mixed event kinds inside one window must collapse to one recalculation"
        );
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn isolated_event_recalculates_after_window() {
        // Given a spawned size actor with one entry.
        let (services, state, ask_count) = spawned_debounce_actor().await;
        seed_one_entry(&state);

        // When a single override lands and the window closes.
        services.bus.publish(override_changed(&state)).await;
        pass_window().await;

        // Then exactly one assembly is asked.
        assert_eq!(
            asks(&ask_count),
            1,
            "one event, one follow-up recalculation"
        );
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn no_assembly_is_asked_before_the_window_closes() {
        // Given a spawned size actor with one entry.
        let (services, state, ask_count) = spawned_debounce_actor().await;
        seed_one_entry(&state);

        // When an override lands and only a fraction of the window has passed.
        services.bus.publish(override_changed(&state)).await;
        tokio::time::sleep(RECALC_DEBOUNCE / 4).await;
        settle().await;

        // Then nothing has been asked yet.
        assert_eq!(
            asks(&ask_count),
            0,
            "an event waits out the window before recalculating"
        );
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn event_during_recalc_schedules_one_followup() {
        // Given a size actor whose assembly stub parks every ask mid-reply,
        // with one override already asked and parked.
        let services = jinn_kernel::Services::new_fake().await;
        let (_, ask_count, hold) =
            crate::assembly_test_bridge::spawn_held(&services.trouper_system);
        let state = State::new(AppState::default());
        ContextSizeActor::spawn(&services.trouper_system, state.clone(), services.clone());
        settle().await;
        seed_one_entry(&state);
        services.bus.publish(override_changed(&state)).await;
        pass_window().await;

        // When a second override lands while that recalculation is parked,
        // its own window closes, and the parked asks are let through.
        services.bus.publish(override_changed(&state)).await;
        pass_window().await;
        hold.release_all();
        settle().await;
        pass_window().await;

        // Then exactly one follow-up ran: never zero (the event was not lost
        // while the recalc was in flight), never two (it was not doubled).
        assert_eq!(
            asks(&ask_count),
            2,
            "an event during a recalculation schedules exactly one follow-up"
        );
    }
}
