//! The outbound actor: subscribes to the events a page shows, pushes frames.
//!
//! One `MsgHandler` per subscribed event, each a one-line delegation to a
//! handler in `handlers.rs`. Streamed text is not pushed per token, and
//! facts written as plain state with no event behind them (a title, a queue
//! depth) are not pushed per write: both are read on a flush, which diffs
//! committed state against what pages were last told. The dash is the one
//! exception: while any page holds it open, every flush pushes it whole.
//! A flush is **write-driven**: every state write rings the redraw
//! doorbell, the actor hears it through [`StateWritten`], and the first one
//! after a flush arms a single [`FlushDue`] 150 ms out — a trailing
//! debounce, so a token burst is one flush, not one per token, and a
//! connected-but-idle browser tab costs nothing. There is no timer: nothing
//! is scheduled while nothing is being written.
//!
//! Every history-affecting event bumps the session's revision, which is
//! what lets a reconnecting page resume incrementally when — and only
//! when — nothing but appends happened since it last saw the transcript.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::AtomicI8;
use std::time::Duration;

#[cfg(test)]
use jinn_core_types::ChatEntryId;
use jinn_core_types::SessionId;
use jinn_kernel::{State, common::actor_deps::BusPublish};
use jinn_slices::bus::BusService;
use jinn_webui2_msg::DetailViewBody;
use jinn_webui2_msg::MarketViewBody;
use jinn_webui2_msg::ServerMsg;
use parking_lot::Mutex;
use trouper::actor::{ActorPath, MsgHandler, ServiceActor};
use trouper::context::MsgCtx;
use trouper::system::ActorSystem;

use crate::{connections::ConnectionRegistry, revision::RevisionTracker, settle::SettleTracker};

/// The name the outbound actor is spawned under.
pub const OUTBOUND_ACTOR_NAME: &str = "webui2-outbound";

/// The flush window: the longest a write can wait before a page sees it.
///
/// Flushes land on multiples of this from the actor's start, so a write
/// waits only until the next boundary — never a full window on top of the
/// one it landed in. That is the same bound the periodic tick gave: a page
/// sees a change within one window of the write, and a burst inside a
/// window is one flush.
pub const FLUSH_INTERVAL: Duration = Duration::from_millis(150);

/// Whether any page has the session dash open.
///
/// One count behind an atomic: every page's open adds one, every close
/// takes one away, and the flush pushes the dash only while the count is
/// above zero. A boolean could not answer this — two pages may hold a
/// dash at once, and one of them closing must not silence the other.
/// Both edges saturate, so a close with no open behind it stays at zero
/// and the count never wraps.
#[derive(Debug, Clone)]
pub struct DashOpenGate {
    open: Arc<AtomicI8>,
}

impl DashOpenGate {
    /// A gate with no dash open.
    #[must_use]
    pub fn new() -> Self {
        Self {
            open: Arc::new(AtomicI8::new(0)),
        }
    }

    /// A page opened its dash.
    pub fn open(&self) {
        let _ = self.open.try_update(
            std::sync::atomic::Ordering::Relaxed,
            std::sync::atomic::Ordering::Relaxed,
            |n| n.checked_add(1),
        );
    }

    /// A page closed its dash. A close with no open behind it leaves the
    /// gate closed rather than going negative.
    pub fn close(&self) {
        let _ = self.open.try_update(
            std::sync::atomic::Ordering::Relaxed,
            std::sync::atomic::Ordering::Relaxed,
            |n| n.checked_sub(1).filter(|n| *n >= 0),
        );
    }

    /// Whether at least one page has a dash open.
    #[must_use]
    pub fn is_any_open(&self) -> bool {
        self.open.load(std::sync::atomic::Ordering::Relaxed) > 0
    }
}

impl Default for DashOpenGate {
    fn default() -> Self {
        Self::new()
    }
}

/// The actor's self-addressed message that runs one flush.
///
/// A `Command`, never published on the bus: it is the actor scheduling a
/// message to itself, which is why it still carries the schema derive.
/// Scheduled only by [`OutboundActor::arm_flush`], and only while unarmed,
/// so at most one is ever pending and none exists while nothing is written.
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
#[schema(
    description = "Run one flush of the web UI outbound actor: diff committed state against what pages were told and push the difference."
)]
pub struct FlushDue;

impl jinn_slices::BusMessage for FlushDue {}

/// Announces that the actor's own state was written.
///
/// Published by the one watcher task [`spawn`] starts, which parks on the
/// redraw doorbell for this actor's `State` alone. Titles, queue depths,
/// and the dash's figures are written as plain state with no event of their
/// own — nine slices set a title — so the one fact that covers every writer
/// is "a write completed", which is the same signal the TUI draws on. The
/// watcher filters to the one `State` the actor reads, so a harness running
/// several actors over several states never wakes one for another's write.
/// The actor is the single declarant, so the publish routes here.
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
#[schema(
    description = "A state write landed in the web UI outbound actor's own state; it arms a flush."
)]
pub struct StateWritten;

impl jinn_slices::BusMessage for StateWritten {}

/// Everything the outbound actor reads or pushes through.
#[derive(Debug, Clone)]
pub struct OutboundActorDeps {
    /// The shared application state every frame is read from.
    pub state: State,
    /// The bus the actor is spawned on.
    pub bus: BusService,
    /// The open WebSocket connections.
    pub connections: ConnectionRegistry,
    /// The open canvas-page sockets, by session: a phase relay for one
    /// session reaches its canvas pages and no others.
    pub canvas_connections: crate::connections::CanvasConnectionRegistry,
    /// The per-session history revisions.
    pub revisions: RevisionTracker,
    /// When each session last landed on Idle — stamped on every session row.
    pub settles: SettleTracker,
    /// The push sender: this instance's subscriptions and the contact
    /// address its pushes name, so a settle can reach a browser whose page
    /// is not running.
    pub push: crate::push::notify::PushSender,
    /// The provider registry and API keys the model picker's rows are built from.
    pub services: jinn_kernel::Services,
    /// The provider slice's cell: the last known model cache.
    pub provider_cell: jinn_slices::TypedCell<jinn_provider_selection_msg::ProviderCell>,
    /// The work-time slice's cell: each session's working intervals, which
    /// the dash's working-time figure and the tree aggregate are measured over.
    pub work_time_cell: jinn_slices::TypedCell<jinn_work_time_msg::WorkingTimeState>,
    /// The persona slice's cell: the scanned persona catalog.
    pub personas_cell: jinn_slices::TypedCell<jinn_persona_msg::Personas>,
    /// The MCP slice's runtime cell: the live connection status projection.
    pub mcp_runtime_cell: jinn_slices::TypedCell<jinn_mcp_msg::McpRuntimeState>,
    /// The applets slice's catalog cell: the saved-app list the store actor
    /// rescans into it.
    pub applets_catalog_cell: jinn_slices::TypedCell<jinn_applets_msg::AppletsCatalog>,
    /// The applets slice's picker cell, read for the server's serving phase.
    pub applets_picker_cell: jinn_slices::TypedCell<jinn_applets_msg::AppletsPickerState>,
    /// The model-market slice's data cell: the fetched OpenRouter table,
    /// the score indexes, and the one model's endpoint detail.
    pub market_cell: jinn_slices::TypedCell<jinn_model_market_msg::MarketDataState>,
    /// The session store slice's picker cell: the Archive picker's rows, which
    /// the store actor writes and this slice only reads.
    pub session_picker_cell: jinn_slices::TypedCell<jinn_session_store_msg::SessionPickerState>,
    /// The live configuration layer, for the `[mcp.<name>]` catalog.
    pub config: jinn_config::ConfigLayer,
    /// This listener's origin (`http://host:port`), filled by `activate`
    /// once the listener has bound. The dash's canvas link is built from
    /// it; `None` until then, and the dash then shows no canvas row.
    pub origin: std::sync::Arc<std::sync::OnceLock<String>>,
}

/// Which modal a remembered filter belongs to.
///
/// One session can have one modal open at a time in practice, but the
/// server does not know which; remembering per kind means a push for one
/// modal can never answer another's filter.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum RowsKind {
    Skills,
    Tools,
    Mcp,
    Persona,
    Model,
}

/// What the actor, the protocol dispatch and the listener share.
///
/// Every field is a cheap clone of an `Arc`. The dispatch and the socket
/// tasks reach the connections and the revisions through it directly, so
/// a page's replies never queue behind a busy actor.
#[derive(Debug, Clone)]
pub struct OutboundHandle {
    deps: OutboundActorDeps,
    /// What each entry looked like when it last reached a page. Shared by
    /// the actor (which streams) and the dispatch (which answers a fresh
    /// page with a snapshot), so neither re-sends what the other delivered.
    sent: Arc<Mutex<handlers::SentLengths>>,
    /// The filter each session's modal of each kind last asked for, so a
    /// discovery push can answer with the view the page is holding. The
    /// dispatch records it; the actor reads it.
    row_filters: Arc<Mutex<std::collections::HashMap<(SessionId, RowsKind), String>>>,
    /// The filter the applets modal last asked for, or `None` while no modal
    /// has asked. Not keyed by session: the saved-app catalog is
    /// instance-wide, so there is one open applets view, not one per session.
    applet_filter: Arc<Mutex<Option<String>>>,
    /// The filter the Archive picker last asked for, or `None` while no
    /// picker has asked. Not keyed by session: the stored-session list is
    /// instance-wide, so there is one open picker, not one per session. The
    /// dispatch records it; the actor reads it when the store announces the
    /// picker cell was written.
    picker_filter: Arc<Mutex<Option<String>>>,
    /// The queue depth each session's pages were last told, so the tick
    /// pushes a frame only when the depth has actually changed.
    told_queue_lens: Arc<Mutex<std::collections::HashMap<SessionId, usize>>>,
    /// The persona, context figure, and profile name each session's pages
    /// were last told, so the tick pushes a frame only when one has
    /// actually changed.
    told_status: Arc<Mutex<HashMap<SessionId, handlers::StatusFacts>>>,
    /// The title each session's pages were last told, so the tick pushes a
    /// `Title` frame only when a loaded session's title has actually changed.
    told_titles: Arc<Mutex<HashMap<SessionId, String>>>,
    /// How many flushes the spawned actor has run. A test seam: "an idle
    /// actor never flushes" has no frame to observe, so the count is it.
    flushes: Arc<std::sync::atomic::AtomicU64>,
    /// Whether any page has the dash open. The flush pushes the dash's
    /// frames only while one is.
    dash_gate: DashOpenGate,
    /// The sessions whose teardown command is running, so every session
    /// row built at any instant carries the right flag. Set by the teardown
    /// started event, cleared by the finished one; in memory only.
    tearing_down: Arc<Mutex<std::collections::HashSet<SessionId>>>,
    /// The view the market modal last asked for, and the session it was
    /// viewing — the view a data push answers in, and the session whose
    /// tree the mix derives from. `None` while no market is open. Not
    /// keyed by session: the catalog is instance-wide, so there is one
    /// open market, not one per session.
    market_view: Arc<Mutex<Option<(MarketViewBody, SessionId)>>>,
    /// The model whose detail page is open, so an endpoints push answers
    /// only a page still showing it.
    market_detail_model: Arc<Mutex<Option<String>>>,
    /// The detail page's sort, so an endpoints push answers in the sort
    /// the page last asked.
    market_detail_view: Arc<Mutex<DetailViewBody>>,
    /// The clips the page has uploaded and not yet sent, by id. The upload
    /// route stages them; the send that names one takes it. Not keyed by
    /// session: a clip is keyed by an id only its own send knows.
    uploads: crate::upload::UploadStaging,
}

impl OutboundHandle {
    /// The per-session revision counters, read when a fresh page's
    /// snapshot is built so its revision matches what streaming will
    /// carry forward.
    #[must_use]
    pub fn revisions(&self) -> &crate::revision::RevisionTracker {
        &self.deps.revisions
    }

    /// Records the filter a session's modal of one kind last asked for.
    pub(crate) fn remember_filter(&self, session_id: &SessionId, kind: RowsKind, filter: &str) {
        self.row_filters
            .lock()
            .insert((session_id.clone(), kind), filter.to_owned());
    }

    /// The filter a session's modal of one kind last asked for — the empty
    /// filter when it never asked.
    #[must_use]
    pub(crate) fn last_filter(&self, session_id: &SessionId, kind: RowsKind) -> String {
        self.row_filters
            .lock()
            .get(&(session_id.clone(), kind))
            .cloned()
            .unwrap_or_default()
    }

    /// Every `(session, filter)` a modal of one kind last asked for.
    ///
    /// What a push iterates: one frame per session that has a modal of that
    /// kind open, in the filter it is holding.
    pub(crate) fn filters_for_kind(&self, kind: RowsKind) -> Vec<(SessionId, String)> {
        self.row_filters
            .lock()
            .iter()
            .filter(|((_, remembered), _)| *remembered == kind)
            .map(|((session_id, _), filter)| (session_id.clone(), filter.clone()))
            .collect()
    }

    /// Records the filter the applets modal last asked for — the one a later
    /// catalog or serving push answers in.
    pub(crate) fn remember_applet_filter(&self, filter: &str) {
        *self.applet_filter.lock() = Some(filter.to_owned());
    }

    /// The filter the applets modal last asked for, or `None` while no modal
    /// has asked since the handle was built.
    #[must_use]
    pub(crate) fn applet_filter(&self) -> Option<String> {
        self.applet_filter.lock().clone()
    }

    /// The model-market data cell.
    #[must_use]
    pub fn market_cell(&self) -> &jinn_slices::TypedCell<jinn_model_market_msg::MarketDataState> {
        &self.deps.market_cell
    }

    /// Records the view the market modal last asked for, and the session
    /// it was viewing when it asked.
    pub(crate) fn remember_market_view(&self, view: MarketViewBody, session_id: SessionId) {
        *self.market_view.lock() = Some((view, session_id));
    }

    /// The view the market modal last asked for and the session it was
    /// viewing, or `None` while no market is open.
    #[must_use]
    pub(crate) fn market_view(&self) -> Option<(MarketViewBody, SessionId)> {
        self.market_view.lock().clone()
    }

    /// Records the model whose detail page is open.
    pub(crate) fn remember_market_detail_model(&self, model_id: &str) {
        *self.market_detail_model.lock() = Some(model_id.to_owned());
    }

    /// The model whose detail page is open, or `None`.
    #[must_use]
    pub(crate) fn market_detail_model(&self) -> Option<String> {
        self.market_detail_model.lock().clone()
    }

    /// Records the detail page's sort.
    pub(crate) fn remember_market_detail_view(&self, view: DetailViewBody) {
        *self.market_detail_view.lock() = view;
    }

    /// The detail page's sort — the default until a page asks otherwise.
    #[must_use]
    pub(crate) fn market_detail_view(&self) -> DetailViewBody {
        *self.market_detail_view.lock()
    }

    /// Records the filter the Archive picker last asked for — the one the
    /// store's "picker cell written" announcement answers in.
    pub(crate) fn remember_picker_filter(&self, filter: &str) {
        *self.picker_filter.lock() = Some(filter.to_owned());
    }

    /// The filter the Archive picker last asked for, or `None` while no
    /// picker has asked since the handle was built.
    #[must_use]
    pub(crate) fn picker_filter(&self) -> Option<String> {
        self.picker_filter.lock().clone()
    }
}

mod handlers;

/// The handlers production code outside this module calls: the one place a
/// snapshot about to be sent gains the status bar's figure (the reply and
/// the session-switch push both need it), and the dash an opened dash is
/// answered with.
pub(crate) use handlers::{dash_frames, dash_row_frames, dash_stats_body, with_status_figure};

#[cfg(test)]
pub(crate) use handlers::{
    applets_rescanned, applets_serving_changed, archive_failed, context_override_changed,
    elapsed_ms_since, flush, follow_active_session, hold_ended, library_membership_changed,
    mcp_runtime_stored, model_cache_stored, phase_changed, picker_entries_loaded, pin_changed,
    prompt_templates_loaded, provider_switched, reconcile, session_cwd_changed, session_removed,
    sessions_changed, skills_loaded, startup_hydration_finished, teardown_finished,
    teardown_started,
};

/// The outbound actor.
#[derive(Debug)]
pub struct OutboundActor {
    handle: OutboundHandle,
    bus: BusService,
    /// Sessions whose overrides changed since the last flush. A prune
    /// burst fans out one event per changed entry and each one would
    /// otherwise re-scan the whole history; the flush reconciles each dirty
    /// session once instead.
    reconcile_dirty: std::collections::HashSet<jinn_core_types::SessionId>,
    /// Whether a `FlushDue` is pending. Set by the first mark after a
    /// flush, cleared when it fires; the one bit that makes the debounce
    /// a debounce.
    flush_armed: bool,
    /// When this actor started: the epoch its flush windows are measured
    /// from.
    started: std::time::Instant,
}

impl ServiceActor for OutboundActor {
    // Never called: spawned via `init_with`. The `async` signature is the trait's.
    #[expect(
        clippy::unused_async_trait_impl,
        reason = "the ServiceActor trait's init is async by definition; this actor spawns via init_with and init is a hard error"
    )]
    async fn init(
        _args: &trouper::json::Json,
    ) -> Result<Self, error_stack::Report<trouper::registry::RegistryError>> {
        Err(
            error_stack::Report::new(trouper::registry::RegistryError::InvalidSpec)
                .attach("OutboundActor spawns via init_with"),
        )
    }
}

impl BusPublish for OutboundActor {
    fn bus(&self) -> &BusService {
        &self.bus
    }
}

impl MsgHandler<StateWritten> for OutboundActor {
    async fn handle(&mut self, _msg: &StateWritten, ctx: &mut MsgCtx<'_>) {
        self.arm_flush(ctx);
    }
}

impl MsgHandler<FlushDue> for OutboundActor {
    async fn handle(&mut self, _msg: &FlushDue, _ctx: &mut MsgCtx<'_>) {
        self.flush_armed = false;
        self.handle
            .flushes
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.flush_streaming();
        self.reconcile_dirty_sessions();
    }
}

impl OutboundActor {
    /// Arms one flush at the next window boundary, unless one is already.
    ///
    /// The debounce: a mark that lands while a flush is pending changes
    /// nothing, because that flush will read the state it wrote. The first
    /// mark after a flush is the one that pays for the timer, and it pays
    /// for the remainder of the current window only. Trouper's
    /// `schedule_self` has no cancellation handle, so the armed bit — not a
    /// cancelled timer — is what keeps the count at one.
    fn arm_flush(&mut self, ctx: &mut MsgCtx<'_>) {
        if self.flush_armed {
            return;
        }
        self.flush_armed = true;
        let delay = self.until_next_window();
        ctx.schedule_self(FlushDue, delay);
    }

    /// How long until the next `FLUSH_INTERVAL` boundary.
    ///
    /// Boundaries are multiples of the window from the actor's
    /// [`started`](Self::started) instant, so they are stable across
    /// flushes: a write lands in some window and waits for that window's
    /// end, never a whole extra window.
    fn until_next_window(&self) -> Duration {
        let window_ms = u64::try_from(FLUSH_INTERVAL.as_millis()).unwrap_or(u64::MAX);
        let elapsed_ms = u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX);
        window_ms
            .checked_sub(elapsed_ms % window_ms)
            .map_or(Duration::ZERO, Duration::from_millis)
    }

    /// Reconciles every session an override change marked since the last
    /// flush. Taken before iterating so a change landing during the pass
    /// marks the session again rather than being lost.
    fn reconcile_dirty_sessions(&mut self) {
        let dirty = std::mem::take(&mut self.reconcile_dirty);
        for session_id in &dirty {
            handlers::reconcile(&self.handle, session_id);
        }
    }
}

impl OutboundHandle {
    /// A handle over the given deps, with empty streaming bookkeeping.
    ///
    /// The one constructor: the spawned actor and a test harness build the
    /// same shape, so neither can leave a field unset.
    #[must_use]
    pub fn new(deps: OutboundActorDeps) -> Self {
        Self {
            deps,
            sent: Arc::new(Mutex::new(handlers::SentLengths::default())),
            row_filters: Arc::new(Mutex::new(std::collections::HashMap::new())),
            applet_filter: Arc::new(Mutex::new(None)),
            picker_filter: Arc::new(Mutex::new(None)),
            told_queue_lens: Arc::new(Mutex::new(std::collections::HashMap::new())),
            told_status: Arc::new(Mutex::new(HashMap::new())),
            told_titles: Arc::new(Mutex::new(HashMap::new())),
            flushes: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            dash_gate: DashOpenGate::new(),
            tearing_down: Arc::new(Mutex::new(std::collections::HashSet::new())),
            market_view: Arc::new(Mutex::new(None)),
            market_detail_model: Arc::new(Mutex::new(None)),
            market_detail_view: Arc::new(Mutex::new(DetailViewBody::default())),
            uploads: crate::upload::UploadStaging::default(),
        }
    }

    /// The staging the upload route fills and a send drains.
    #[must_use]
    pub fn uploads(&self) -> &crate::upload::UploadStaging {
        &self.uploads
    }

    /// Records that the entries of a window reached a page as they stand.
    ///
    /// Called by every path whose reply or push carried a snapshot's tail
    /// or a page of older entries: what it carried must not be streamed or
    /// reconciled again. The
    /// entries it did **not** carry are left alone — never recorded — so a
    /// reconcile skips them as never sent, and a later page can carry them.
    pub(crate) fn mark_delivered(&self, session_id: &SessionId, window: &crate::page::EntryWindow) {
        let history = crate::frames::history(&self.deps.state, session_id);
        let carried = window.ids().collect::<std::collections::HashSet<_>>();
        let mut sent = self.sent.lock();
        for (index, entry) in history
            .iter()
            .filter(|(_, entry)| carried.contains(&entry.id))
        {
            sent.remember_at(session_id, *index, entry);
        }
    }
}

impl BusPublish for OutboundHandle {
    fn bus(&self) -> &BusService {
        &self.deps.bus
    }
}

impl OutboundHandle {
    /// Registers a fresh connection; returns the receiver its socket reads.
    /// Registers a connection: its id, the receiver its socket task
    /// reads, and the guard that unregisters it when that task ends.
    pub fn register(
        &self,
    ) -> (
        crate::connections::ConnectionId,
        tokio::sync::mpsc::UnboundedReceiver<ServerMsg>,
        crate::connections::ConnectionGuard,
    ) {
        self.deps.connections.register()
    }

    /// Sends one frame to every open connection.
    pub fn broadcast(&self, msg: &ServerMsg) {
        self.deps.connections.broadcast(msg);
    }

    /// The canvas pages' connections, by session.
    #[must_use]
    pub fn canvas_connections(&self) -> &crate::connections::CanvasConnectionRegistry {
        &self.deps.canvas_connections
    }

    /// Whether no page is connected — the flush tick then has no reader.
    #[must_use]
    pub fn no_connections(&self) -> bool {
        self.deps.connections.is_empty()
    }

    /// The revision a session's history is at.
    #[must_use]
    pub fn revision(&self, session_id: &SessionId) -> u64 {
        self.deps.revisions.current(session_id)
    }

    /// When each session last landed on Idle, for the session rows.
    #[must_use]
    pub fn settles(&self) -> &SettleTracker {
        &self.deps.settles
    }

    /// The push store: this instance's subscriptions, so a settle can reach
    /// a browser whose page is not running.
    #[must_use]
    pub fn push(&self) -> &crate::push::notify::PushSender {
        &self.deps.push
    }

    /// Records that a session's teardown command is running.
    pub(crate) fn mark_tearing_down(&self, session_id: &SessionId) {
        self.tearing_down.lock().insert(session_id.clone());
    }

    /// Records that a session's teardown command is no longer running.
    pub(crate) fn clear_tearing_down(&self, session_id: &SessionId) {
        self.tearing_down.lock().remove(session_id);
    }

    /// Records the title a frame just delivered for a session, so the tick's
    /// next comparison against it is a change and not a first-sight baseline.
    pub(crate) fn remember_told_title(&self, session_id: &SessionId, title: &str) {
        self.told_titles
            .lock()
            .insert(session_id.clone(), title.to_owned());
    }

    /// The sessions whose teardown command is running, as a snapshot clone
    /// a row builder can read without holding this set's lock alongside the
    /// state guard.
    #[must_use]
    pub(crate) fn tearing_down(&self) -> std::collections::HashSet<SessionId> {
        self.tearing_down.lock().clone()
    }

    /// The bus the actor publishes on, for a test driving its trigger.
    #[cfg(test)]
    #[must_use]
    pub(crate) fn deps_bus(&self) -> &BusService {
        &self.deps.bus
    }

    /// How many flushes the spawned actor has run.
    #[cfg(test)]
    #[must_use]
    pub(crate) fn flushes(&self) -> u64 {
        self.flushes.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Every entry signature the page bookkeeping holds, as (entry id, bytes).
    ///
    /// A test seam: which entries are still held, and how large each
    /// signature is, are how a test proves bookkeeping was dropped and that
    /// an image stayed out of a signature.
    #[cfg(test)]
    #[must_use]
    pub(crate) fn signature_sizes(&self) -> Vec<(ChatEntryId, usize)> {
        let sent = self.sent.lock();
        sent.signature_ids()
            .into_iter()
            .map(|id| {
                let bytes = sent.signature_len(&id).unwrap_or_default();
                (id, bytes)
            })
            .collect()
    }

    /// Records that a session's history changed; returns the new revision.
    pub fn bump(&self, session_id: &SessionId) -> u64 {
        self.deps.revisions.bump(session_id)
    }

    /// The shared state, for the dispatch handlers' reads and writes.
    #[must_use]
    pub fn state(&self) -> &State {
        &self.deps.state
    }

    /// This listener's origin, once bound — the base every canvas URL is
    /// built from.
    #[must_use]
    pub fn origin(&self) -> Option<String> {
        self.deps.origin.get().cloned()
    }

    /// The per-session canvas registry, once the canvas slice has activated.
    #[must_use]
    pub fn canvas_registry(&self) -> Option<jinn_canvas_msg::CanvasRegistry> {
        self.deps
            .services
            .canvas_registry
            .get()
            .map(|registry| (**registry).clone())
    }

    /// The provider registry and API keys the model picker reads.
    #[must_use]
    pub fn services(&self) -> &jinn_kernel::Services {
        &self.deps.services
    }

    /// A page opened its dash: the flush pushes the dash from here on.
    pub fn dash_opened(&self) {
        self.dash_gate.open();
    }

    /// A page closed its dash: the flush stops pushing once none is open.
    pub fn dash_closed(&self) {
        self.dash_gate.close();
    }

    /// The provider slice's cell (the last known model cache).
    #[must_use]
    /// The work-time cell: each session's working intervals.
    pub fn work_time_cell(&self) -> &jinn_slices::TypedCell<jinn_work_time_msg::WorkingTimeState> {
        &self.deps.work_time_cell
    }

    pub fn provider_cell(
        &self,
    ) -> &jinn_slices::TypedCell<jinn_provider_selection_msg::ProviderCell> {
        &self.deps.provider_cell
    }

    /// The persona slice's cell (the scanned persona catalog).
    #[must_use]
    pub fn personas_cell(&self) -> &jinn_slices::TypedCell<jinn_persona_msg::Personas> {
        &self.deps.personas_cell
    }

    /// The MCP slice's runtime cell (the live connection status projection).
    #[must_use]
    pub fn mcp_runtime_cell(&self) -> &jinn_slices::TypedCell<jinn_mcp_msg::McpRuntimeState> {
        &self.deps.mcp_runtime_cell
    }

    /// The applets slice's catalog cell (the saved-app list).
    #[must_use]
    pub fn applets_catalog_cell(
        &self,
    ) -> &jinn_slices::TypedCell<jinn_applets_msg::AppletsCatalog> {
        &self.deps.applets_catalog_cell
    }

    /// The applets slice's picker cell (the server's serving phase).
    #[must_use]
    pub fn applets_picker_cell(
        &self,
    ) -> &jinn_slices::TypedCell<jinn_applets_msg::AppletsPickerState> {
        &self.deps.applets_picker_cell
    }

    /// The session store slice's picker cell (the Archive picker's rows).
    #[must_use]
    pub fn session_picker_cell(
        &self,
    ) -> &jinn_slices::TypedCell<jinn_session_store_msg::SessionPickerState> {
        &self.deps.session_picker_cell
    }

    /// The live configuration layer (the `[mcp.<name>]` catalog).
    #[must_use]
    pub fn config(&self) -> &jinn_config::ConfigLayer {
        &self.deps.config
    }
}

/// How the outbound actor's inbox behaves when it would be full.
#[derive(Clone, Copy)]
pub(crate) enum OutboundMailbox {
    /// Never refuse. The session actor fans out one event per changed
    /// entry and awaits each publish; a `Block` inbox here parks the
    /// session actor itself once the queue fills.
    Unbounded,
    /// Trouper's default — kept only so a test can pin why `Unbounded`
    /// is load-bearing. Exists only in test builds.
    #[cfg(test)]
    BlockingDefault,
}

/// Spawns the outbound actor and arms its flush tick.
#[must_use]
pub fn spawn(system: &ActorSystem, deps: OutboundActorDeps) -> OutboundHandle {
    spawn_with_mailbox(system, deps, OutboundMailbox::Unbounded)
}

/// Starts the one task that rings the actor on every state write.
///
/// Parks on the redraw doorbell and republishes each ring as
/// [`StateWritten`]. The doorbell keeps a permit per ring, so a write that
/// lands while the task is mid-publish is not lost: its next wait resolves
/// at once. The actor coalesces the rings into one flush per window; this
/// task only has to not drop them.
fn spawn_state_watcher(bus: BusService, state: jinn_slices::redraw::StateId) {
    tokio::spawn(async move {
        let targets = [jinn_slices::redraw::Target::State(state)];
        loop {
            let _ = jinn_slices::redraw::wait_for_writes(&targets).await;
            bus.publish(StateWritten).await;
        }
    });
}

/// Spawns the outbound actor with an explicit inbox policy.
pub(crate) fn spawn_with_mailbox(
    system: &ActorSystem,
    deps: OutboundActorDeps,
    mailbox: OutboundMailbox,
) -> OutboundHandle {
    let bus = deps.bus.clone();
    let handle = OutboundHandle::new(deps);
    let returned = handle.clone();

    let builder = trouper::builder::spawn_service_builder::<OutboundActor>(system)
        .at(ActorPath::new(OUTBOUND_ACTOR_NAME))
        .init_with(move || {
            let handle = handle.clone();
            let bus = bus.clone();
            Box::pin(async move {
                Ok(OutboundActor {
                    handle,
                    bus,
                    reconcile_dirty: std::collections::HashSet::new(),
                    flush_armed: false,
                    started: std::time::Instant::now(),
                })
            })
        })
        .handles::<StateWritten>()
        .handles::<FlushDue>()
        // A settled message hold is the one fact of it a page needs: its
        // placeholder stands in for the hold, and this tells it the hold
        // is over — and, when nothing was sent, why.
        .handles::<jinn_chat_input_msg::MessageHoldEnded>()
        .handles::<jinn_session_msg::SessionPhaseChanged>()
        .handles::<jinn_tools_msg::ToolUseStarted>()
        .handles::<jinn_tools_msg::ToolCallReceived>()
        .handles::<jinn_tools_msg::ToolExecutionCompleted>()
        .handles::<jinn_session_history_msg::HistoryAppended>()
        // A pin rewrites entries in place — no append announces it — so
        // without this a pin made in the terminal would reach the page
        // only at the next turn's settle.
        .handles::<jinn_session_history_msg::ChatEntryPinChanged>()
        // An override rewrites entries in place too — the terminal's `x`,
        // a prune, or the page's own context toggle — and no append
        // announces it. Without this the page hears of it only at the
        // next turn's settle.
        .handles::<jinn_context_assembly_msg::ContextOverrideChanged>()
        .handles::<jinn_chat_input_msg::ChatEntrySubmitted>()
        .handles::<jinn_provider_selection_msg::ProviderSwitched>()
        // The market's data events: each lands after the actor's cell
        // write, so the handler reads the cell and pushes fresh rows.
        // All are Events, so a second declarant is the normal case.
        .handles::<jinn_model_market_msg::ModelsLoaded>()
        .handles::<jinn_model_market_msg::EndpointsLoaded>()
        .handles::<jinn_model_market_msg::EciLoaded>()
        .handles::<jinn_model_market_msg::ValsLoaded>()
        .handles::<jinn_model_market_msg::RefreshFailed>()
        .handles::<jinn_session_store_msg::SessionLoadCompleted>()
        // Startup hydration ended: the event lands strictly after the
        // session map's hydration flag is cleared, so a page re-reading the
        // lists now sees the final set and the flag down — which is how the
        // rail's loading row comes down. Read the state, never the event.
        .handles::<jinn_session_store_msg::StartupHydrationFinished>()
        .handles::<jinn_skills_msg::SkillsLoaded>()
        // A session's prompt scan finished: every page receives its
        // templates for the composer's `#` popup. Discovery writes the
        // session's store before it publishes the event, so a handler
        // reading the state now sees the fresh list. The event is an
        // announcement two other actors already subscribe to, so a third
        // declarant is the normal broadcast case. Read the state, never the
        // event's own list.
        .handles::<jinn_session_init_msg::PromptTemplatesLoaded>()
        // The coordinator emits this strictly after every runtime-cell
        // status write, so a handler reading the cell now sees the
        // transition. Never the raw `McpServerStatus` facts: those have
        // two publishers and can land before the write.
        .handles::<jinn_mcp_msg::McpRuntimeStored>()
        // The merged model cache landed after a refresh: an open model
        // picker receives fresh rows. Read the cell, never the event.
        .handles::<jinn_provider_selection_msg::ModelCacheStored>()
        // The store actor wrote a membership: both sidebar lists re-read.
        .handles::<jinn_session_store_msg::SessionLibraryMembershipChanged>()
        // The store actor wrote the session picker's cell: a page that asked
        // for the Archive picker's rows receives them now, built from the
        // cell in the filter it asked. Read the cell, never the event — the
        // event carries nothing but the fact that the write landed.
        .handles::<jinn_session_store_msg::SessionPickerEntriesLoaded>()
        // An archive landed: the row leaves every page's rail. An archived
        // active session's successor arrives through the
        // `ActiveSessionChanged` snapshot below. This handler is the rail's
        // refresh and only that.
        .handles::<jinn_session_msg::SessionArchived>()
        // A session left memory: its page bookkeeping — signatures, held
        // ids, streaming lengths, watermark — is dropped here, because this
        // event is published once per session strictly after the removal.
        // It refreshes no frame: the rail is `SessionArchived`'s, and a
        // second refresh would only duplicate it.
        .handles::<jinn_session_msg::SessionRemoved>()
        // A failed archive keeps the session live; the page is told why.
        .handles::<jinn_session_msg::SessionArchiveFailed>()
        // A teardown command was spawned: the row's busy dot lights. And
        // its finish — on every outcome — drops it. Both are the lifecycle
        // actor's own announcements, so a teardown started from the TUI
        // lights the dot on every page the same way.
        .handles::<jinn_session_lifecycle_msg::SessionTeardownStarted>()
        .handles::<jinn_session_lifecycle_msg::SessionTeardownFinished>()
        // A session's cwd changed — from the page's own modal, the terminal's
        // popup, or a lifecycle setup. The lifecycle actor publishes this
        // strictly after its state write, so the handler reads the event's
        // own path, and every page's dash row follows it live.
        .handles::<jinn_session_lifecycle_msg::SessionCwdChanged>()
        // The applets slice rescanned its catalog, or its server changed
        // phase: an open applets modal receives fresh rows. Both are Events
        // (broadcast), so a second declarant beside the applets slice's own
        // republisher is the normal case. The rescanned handler reads the
        // event's catalog, never the cell — the republisher writes the cell
        // in its own handler and delivery to two subscribers is unordered.
        .handles::<jinn_applets_msg::AppletsRescanned>()
        .handles::<jinn_applets_msg::AppletsServingChanged>()
        // The instance's active session moved — from this page, another
        // page, the TUI, or a subagent. Every page follows with a
        // snapshot. Never `SessionCreated`: that has several publishers,
        // and a bot session's creation must not move the page.
        .handles::<jinn_kernel::protocol::system::ActiveSessionChanged>()
        // No kickoff: a flush is armed by the first write, and the one
        // below is what makes the doorbell ring. A freshly connected page
        // is answered by the connect snapshot, never by a flush.
        ;
    spawn_state_watcher(returned.deps.bus.clone(), returned.deps.state.id());
    match mailbox {
        OutboundMailbox::Unbounded => builder.mailbox_unbounded().start(),
        // Say nothing: trouper's default is 64/Block, the production shape
        // this actor had before the unbounded inbox.
        #[cfg(test)]
        OutboundMailbox::BlockingDefault => builder.start(),
    };

    returned
}

#[cfg(test)]
mod dash_open_gate_tests {
    #![allow(clippy::expect_used, reason = "test assertions need expect")]
    use super::DashOpenGate;

    #[rstest::rstest]
    #[test]
    fn a_new_gate_is_closed() {
        // Given a gate no page has touched.
        let gate = DashOpenGate::new();

        // Then no dash is open.
        assert!(!gate.is_any_open());
    }

    #[rstest::rstest]
    #[test]
    fn an_open_opens_the_gate() {
        // Given a closed gate.
        let gate = DashOpenGate::new();

        // When a page opens its dash.
        gate.open();

        // Then a dash is open.
        assert!(gate.is_any_open());
    }

    #[rstest::rstest]
    #[test]
    fn a_close_after_an_open_closes_the_gate() {
        // Given a gate one page opened.
        let gate = DashOpenGate::new();
        gate.open();

        // When that page closes its dash.
        gate.close();

        // Then no dash is open.
        assert!(!gate.is_any_open());
    }

    #[rstest::rstest]
    #[test]
    fn one_page_closing_leaves_the_gate_open_while_another_dash_is() {
        // Given a gate two pages opened.
        let gate = DashOpenGate::new();
        gate.open();
        gate.open();

        // When one of them closes.
        gate.close();

        // Then the other's dash still holds the gate open.
        assert!(gate.is_any_open());
    }

    #[rstest::rstest]
    #[test]
    fn a_close_with_no_open_behind_it_stays_closed() {
        // Given a closed gate.
        let gate = DashOpenGate::new();

        // When a page closes a dash it never opened.
        gate.close();

        // Then the gate is closed, not negative: the next open still opens it.
        assert!(!gate.is_any_open());
        gate.open();
        assert!(gate.is_any_open());
    }
}
