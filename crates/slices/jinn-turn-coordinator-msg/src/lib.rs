//! The turn coordinator's wire contracts.
//!
//! The turn coordinator is the single authority on a turn's lifecycle: it
//! alone mints, registers, acks, closes, cancels, and removes through the
//! turn ledger, and it alone publishes `SendToLlmProvider`, `TurnCompleted`,
//! and the synthesized `StreamCompleted(Canceled)`. It never writes a chat
//! entry. Every history mutation a lifecycle decision needs is a command in
//! this crate, addressed to the session actor — the one writer of chat
//! history — so the two actors' responsibilities meet only on the bus.
//!
//! Two directions ride here:
//!
//! - **Hand-offs** the session actor sends the coordinator when a turn's
//!   history is ready: [`DispatchPrepared`].
//! - **Surgery commands** the coordinator sends the session actor:
//!   [`SettleTurnHistory`], [`RewindForRetry`], [`GiveUpProviderError`],
//!   [`DrainPendingMutations`], [`RunHandoffFold`],
//!   [`FireHandoff`], [`FireContinuation`].
//! - **Registration** the tools orchestrator asks of the coordinator before
//!   it runs a batch: [`RegisterToolBatch`], answered by
//!   [`ToolBatchRegistered`] when the batch may run.

use jinn_core_types::SessionId;
use jinn_core_types::turn_identity::TurnToken;
use serde::{Deserialize, Serialize};

pub mod gates;
pub use gates::{
    ContinuationDecision, GateDecision, build_clear_mutations, build_continuation_prompt,
    build_fold_mutations, build_handoff_nudge, build_recap_entry, evaluate_continuation_gate,
    evaluate_handoff_gate, is_clear_protected, is_fold_protected,
};

/// Where a handoff or context-continuation gate was evaluated, which
/// decides whether the replaced request re-enters the live tool loop or
/// waits at the queue front for the next idle slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Boundary {
    /// The session was idle: the replaced request is held and re-dispatches
    /// through the ordinary idle drain after the fold.
    IdleDirect,
    /// The tool loop is live: the replaced request is the continuation, and
    /// the recap's success routes back into the same turn.
    MidLoop,
}

/// Apply a turn settlement's history half.
///
/// The coordinator has already adjudicated the turn's end through the
/// ledger; this command carries the projection and the sweep. `End` with a
/// `Succeeded` outcome runs the handoff fold when one is pending; `Cancel`
/// sweeps still-pending tool results to failure. Both clear every
/// turn-scoped handoff and continuation flag on the session and return the
/// session to `Idle`.
#[derive(Debug, Clone, Serialize, Deserialize, trouper::schema::Command)]
#[schema(
    description = "Apply a settled turn's history half: Idle projection, fold or sweep, flag clears."
)]
pub struct SettleTurnHistory {
    /// The session whose turn settled.
    pub session_id: SessionId,
    /// The turn that settled, for the log line the session actor writes.
    pub turn: TurnToken,
    /// How the turn ended; `Canceled` sweeps, anything else may fold.
    pub outcome: SettlementOutcome,
    /// `true` when the cancel was flagged to drain: the steering buffer and
    /// the turn queue land in the input box before the session returns to
    /// `Idle`, so the idle transition finds nothing to re-dispatch.
    pub drain_to_input: bool,
}

/// How a settled turn ended, as the history half needs to know it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SettlementOutcome {
    /// The turn ran to completion; a pending handoff folds.
    Succeeded,
    /// The turn ended on an error; no fold, flags clear.
    Error,
    /// The turn was cancelled; still-pending tool results sweep to failure.
    Canceled,
}

/// Dispatch a turn the session actor has prepared.
///
/// The session actor decides the history half of a turn start — whether a
/// user message is dispatchable or queues behind a live turn, whether a
/// resume is eligible, whether a gate replaces the request — and lands the
/// entries. This command is its hand-off: the turn's history is ready, and
/// the coordinator owns everything from the mint onward. `kind` says how
/// the dispatch joins the turn.
///
#[derive(Debug, Clone, Serialize, Deserialize, trouper::schema::Command)]
#[schema(description = "Dispatch a turn whose history the session actor has prepared.")]
pub struct DispatchPrepared {
    /// The session whose prepared turn should be dispatched.
    pub session_id: SessionId,
    /// The turn to join, when the preparer already minted one. Zero asks
    /// for a fresh turn.
    pub turn: TurnToken,
    /// How the dispatch joins the turn.
    pub kind: PreparedKind,
    /// The user entry this dispatch is for, when there is one. An
    /// idle-direct user send carries it so the coordinator can land it in
    /// history — directly, after a continuation marker, or held behind a
    /// handoff nudge — by the gate's decision. `None` for a resume.
    pub entry: Option<jinn_core_types::ChatEntry>,
    /// The replaced request a handoff fire holds at the queue front. `None`
    /// for every path but an idle-direct user send.
    pub held: Option<jinn_session_state::QueueItem>,
}

/// How a prepared dispatch joins the turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PreparedKind {
    /// A fresh turn: the entry is already in history; mint and send.
    FreshUser,
    /// A fresh turn with no entry to land — a session resumed from Idle.
    /// Mints like `FreshUser` and dispatches the bare history at once;
    /// there is no land to wait on.
    BareTurn,
    /// A tool-loop continuation: join the live turn under a new stream.
    ToolContinuation,
    /// A resume of the live turn (stall retry, rule intercept): join it
    /// under a new stream and re-send the rewound history.
    Resume,
}

/// Land a user entry in history and dispatch it as a fresh turn.
///
/// The coordinator's decision when no gate replaces an idle-direct user
/// send: the session actor pushes the entry (minting the title for a
/// genuine user message), publishes `ChatEntrySubmitted`, persists, and
/// the coordinator's dispatch follows.
#[derive(Debug, Clone, Serialize, Deserialize, trouper::schema::Command)]
#[schema(description = "Land a user entry in history for the dispatch that follows.")]
pub struct LandUserEntry {
    /// The session the entry lands in.
    pub session_id: SessionId,
    /// The turn the entry opens.
    pub turn: TurnToken,
    /// The entry to land.
    pub entry: jinn_core_types::ChatEntry,
    /// An error entry to land directly after it, when the dispatch is
    /// refused before it sends: the attachment gate's refusal names the
    /// model the attachments need, and the user reads it beside the
    /// message it refused. `None` for an ordinary landing.
    pub refusal: Option<jinn_core_types::ChatEntry>,
}

/// Rewind the session's streaming entries for a re-dispatch of the live turn.
///
/// The stall-retry and rule-intercept resume paths: the stalled or
/// intercepted attempt's entries stay in history for the user to read and
/// are excluded from the resumed request; the phase projection rewinds
/// `Streaming` → `Working` so the resumed dispatch's first token is a legal
/// transition. `explain_calls` additionally pairs each interrupted tool call
/// with a synthetic result reading its fragments — the rule-intercept path,
/// where the model must see its own failed attempt.
#[derive(Debug, Clone, Serialize, Deserialize, trouper::schema::Command)]
#[schema(description = "Rewind a session's streaming entries so the live turn can re-dispatch.")]
pub struct RewindForRetry {
    /// The session to rewind.
    pub session_id: SessionId,
    /// The turn being resumed, for the log line.
    pub turn: TurnToken,
    /// Whether interrupted tool calls get synthetic results (rule intercept).
    pub explain_calls: bool,
}

/// Apply the error arm's history effects for a provider-error give-up.
///
/// Finalizes the partial entries with finish stamps, ends the streaming
/// round, drops the request-model stamp, and drains the turn queue into the
/// input box so the user's queued work survives for re-sending.
#[derive(Debug, Clone, Serialize, Deserialize, trouper::schema::Command)]
#[schema(description = "Apply a provider-error give-up's history effects.")]
pub struct GiveUpProviderError {
    /// The session whose deferred error now settles.
    pub session_id: SessionId,
    /// The turn that gave up, for the log line.
    pub turn: TurnToken,
}

/// Drain and apply pending history mutations, normalize loop layout, and
/// drain the steering buffer into history.
///
/// Runs at every tool-batch boundary before the continuation assembles, so
/// committed loops carry no interstitials and a steered fragment lands
/// ahead of the next request.
#[derive(Debug, Clone, Serialize, Deserialize, trouper::schema::Command)]
#[schema(
    description = "Drain pending history mutations and steering into history at a turn boundary."
)]
pub struct DrainPendingMutations {
    /// The session to drain.
    pub session_id: SessionId,
    /// The turn whose boundary this is, for the log line.
    pub turn: TurnToken,
}

/// Run the handoff fold: exclude every non-pinned entry, insert the recap
/// built from the last assistant entry, and apply the batch.
///
/// The coordinator asks this when a recap turn succeeded: the fresh context
/// is pins plus the recap, the fold marks that it ran since the last user
/// turn (the gate's progress guard), and every changed entry's override
/// change is published. Pure history surgery; the coordinator has already
/// decided the fold runs.
#[derive(Debug, Clone, Serialize, Deserialize, trouper::schema::Command)]
#[schema(description = "Run the handoff fold: clear to pins and recap.")]
pub struct RunHandoffFold {
    /// The session to fold.
    pub session_id: SessionId,
    /// The recap turn that succeeded, for the log line.
    pub turn: TurnToken,
}

/// Fire the handoff gate's history half.
///
/// Marks the session as holding a pending handoff, records whether the
/// recap's success routes back into the live loop (`MidLoop`), re-queues the
/// replaced request at the queue front, and pushes the nudge entry that
/// authors the recap. The coordinator has already decided the gate fires.
#[derive(Debug, Clone, Serialize, Deserialize, trouper::schema::Command)]
#[schema(
    description = "Fire a handoff gate's history half: mark pending, hold the request, push the nudge."
)]
pub struct FireHandoff {
    /// The session the gate fired for.
    pub session_id: SessionId,
    /// The turn the gate fired within, for the log line.
    pub turn: TurnToken,
    /// Where the gate was evaluated.
    pub boundary: Boundary,
    /// The recap prompt the nudge carries: the persona's own handoff block
    /// when it has one, else the shipped file's body.
    pub recap_prompt: String,
    /// The replaced request, re-queued at the queue front so it re-dispatches
    /// first after the fold.
    pub held: Option<jinn_session_state::QueueItem>,
}

/// Fire the context-continuation gate's history half.
///
/// Marks the session as holding a pending continuation, records whether the
/// prompt's completion routes back into the live loop (`MidLoop`), and
/// pushes the continuation marker so the next dispatched request carries a
/// cleared context. The coordinator has already decided the gate fires.
#[derive(Debug, Clone, Serialize, Deserialize, trouper::schema::Command)]
#[schema(
    description = "Fire a context-continuation gate's history half: mark pending, push the marker."
)]
pub struct FireContinuation {
    /// The session the gate fired for.
    pub session_id: SessionId,
    /// The turn the gate fired within, for the log line.
    pub turn: TurnToken,
    /// Where the gate was evaluated.
    pub boundary: Boundary,
    /// The continuation prompt the marker carries, with `{session_id}`
    /// already addressed.
    pub prompt: String,
    /// The user entry that lands directly after the marker, when the fire
    /// replaced one — the message rides in the prompt's own request.
    pub lands_after_marker: Option<jinn_core_types::ChatEntry>,
}

/// Register a tool batch as the live turn's open work.
///
/// The tools orchestrator asks this before it runs a batch: registration is
/// a ledger write, and the coordinator is the only ledger writer. The
/// batch's calls are parked by the orchestrator until the coordinator
/// answers with [`ToolBatchRegistered`] or lets the request lapse — a
/// refused batch produces no answer, so the orchestrator drops it on the
/// next turn-scoped fact for the session.
#[derive(Debug, Clone, Serialize, Deserialize, trouper::schema::Command)]
#[schema(description = "Register a tool batch as a turn's open work.")]
pub struct RegisterToolBatch {
    /// The session the batch belongs to.
    pub session_id: SessionId,
    /// The turn the batch belongs to.
    pub turn: TurnToken,
    /// The calls about to run, registered as open work before any starts.
    pub call_ids: Vec<jinn_core_types::ToolCallId>,
}

/// The coordinator's answer: every call in the batch is registered as the
/// turn's open work, and the batch may run.
///
/// A refused registration — no live turn, a stale turn, a cancel drain —
/// produces no answer; the orchestrator that asked runs nothing.
#[derive(Debug, Clone, Serialize, Deserialize, trouper::schema::Event)]
#[schema(description = "A tool batch is registered as its turn's open work and may run.")]
pub struct ToolBatchRegistered {
    /// The session the batch belongs to.
    pub session_id: SessionId,
    /// The turn the batch was registered under.
    pub turn: TurnToken,
    /// The registered calls, in batch order.
    pub call_ids: Vec<jinn_core_types::ToolCallId>,
}

/// The session bookkeeping a dispatch's receipt owes, performed by the
/// session actor on the coordinator's command: the outgoing token record
/// and the Freehand transcript-export record. The coordinator resolves
/// the model and stages the transcript — reads — and this command carries
/// the writes, so the session actor stays the only writer of session state.
/// The transcript-export record for a sent request — the hash, the text,
/// and the span it covers — written after the footer decorated what was
/// sent. Rides separately from the token record so the record lands before
/// the footer is read and the export lands after.
#[derive(Debug, Clone, Serialize, Deserialize, trouper::schema::Command)]
#[schema(description = "Record a sent request's transcript export.")]
pub struct RecordTranscriptExport {
    /// The session whose transcript was exported.
    pub session_id: SessionId,
    /// The export's hash, text, and span.
    pub transcript_export: (String, String, usize, usize),
}

/// The outgoing token record for a dispatched request, pushed before the
/// request is published: the token ledger shows the request before any
/// response can land against it.
#[derive(Debug, Clone, Serialize, Deserialize, trouper::schema::Command)]
#[schema(description = "Record a dispatch's outgoing token record in session state.")]
pub struct RecordDispatch {
    /// The session the dispatch belongs to.
    pub session_id: SessionId,
    /// The token record to push.
    pub token_record: jinn_token_count_msg::TokenRecord,
}

/// Adopt the model's edit of `transcript.json` before a Freehand
/// continuation dispatches, then report the status footer its request
/// carries. The coordinator asks this at the top of the tool loop's next
/// round; the session actor applies the edit and answers with
/// [`ContinuationFooter`].
#[derive(Debug, Clone, Serialize, Deserialize, trouper::schema::Command)]
#[schema(description = "Adopt the transcript edit and report the continuation footer.")]
pub struct AdoptTranscriptEdit {
    /// The session to adopt the edit in.
    pub session_id: SessionId,
    /// The turn whose continuation this prepares, for the log line.
    pub turn: TurnToken,
}

/// The session actor's reply to `AdoptTranscriptEdit`: the pending
/// mutations are drained and the model's edit adopted. The coordinator
/// evaluates the gates on it and stages the continuation.
#[derive(Debug, Clone, Serialize, Deserialize, trouper::schema::Event)]
#[schema(description = "The continuation's history step is done; the gates may run.")]
pub struct ContinuationPrepared {
    /// The session the continuation is for.
    pub session_id: SessionId,
    /// The turn whose continuation this prepares.
    pub turn: TurnToken,
}

/// The session actor's reply to a fired gate: the nudge or marker is in
/// history, so a request assembled now carries it. The coordinator stages
/// the continuation on it.
#[derive(Debug, Clone, Serialize, Deserialize, trouper::schema::Event)]
#[schema(description = "A fired gate's history half landed; the continuation may assemble.")]
pub struct GateLanded {
    /// The session the gate wrote to.
    pub session_id: SessionId,
    /// The turn the gate fired for.
    pub turn: TurnToken,
    /// The boundary the gate fired at: an idle-direct fire's dispatch is a
    /// resume of the turn's own request, a mid-loop fire's is the tool
    /// loop's continuation. The coordinator dispatches from this fact alone,
    /// so the boundary rides on it rather than on a dispatch the fire's
    /// caller makes before the marker lands.
    pub boundary: Boundary,
}

/// Read the Freehand footer for a continuation whose receipt is already
/// on the ledger — so `<t>` counts the request being made. The session
/// actor answers with a `ContinuationFooter`.
#[derive(Debug, Clone, Serialize, Deserialize, trouper::schema::Command)]
#[schema(description = "Read the continuation footer after the dispatch receipt landed.")]
pub struct BuildContinuationFooter {
    /// The session the footer is for.
    pub session_id: SessionId,
    /// The turn whose continuation this decorates.
    pub turn: TurnToken,
}

/// The footer a Freehand continuation's request carries, and the pending
/// change notice it rides with. `None` for every session not self-editing
/// on a transcript-capable backend.
#[derive(Debug, Clone, Serialize, Deserialize, trouper::schema::Event)]
#[schema(description = "The continuation footer and notice, from the transcript edit.")]
pub struct ContinuationFooter {
    /// The session the footer is for.
    pub session_id: SessionId,
    /// The turn the footer decorates.
    pub turn: TurnToken,
    /// The status footer, with the notice it rides with when one is pending.
    pub footer: Option<(String, Option<String>)>,
}

impl jinn_slices::BusMessage for AdoptTranscriptEdit {}
impl jinn_slices::BusMessage for BuildContinuationFooter {}
impl jinn_slices::BusMessage for ContinuationFooter {}
impl jinn_slices::BusMessage for ContinuationPrepared {}
impl jinn_slices::BusMessage for DispatchPrepared {}
impl jinn_slices::BusMessage for DrainPendingMutations {}
impl jinn_slices::BusMessage for FireContinuation {}
impl jinn_slices::BusMessage for FireHandoff {}
impl jinn_slices::BusMessage for GateLanded {}
impl jinn_slices::BusMessage for GiveUpProviderError {}
impl jinn_slices::BusMessage for LandUserEntry {}
impl jinn_slices::BusMessage for RecordDispatch {}
impl jinn_slices::BusMessage for RegisterToolBatch {}
impl jinn_slices::BusMessage for RewindForRetry {}

/// The session actor's reply to [`RewindForRetry`]: the history is rewound
/// (or the rewind was refused), and the resume may mint.
///
/// The resume's mint writes the `Streaming` projection, so it must run
/// after the rewind wrote `Working` — two mailboxes have no order between
/// them, and this reply is the one.
#[derive(Debug, Clone, Serialize, Deserialize, trouper::schema::Event)]
#[schema(description = "The retry rewind's history half landed; the resume may mint.")]
pub struct RewindApplied {
    /// The session whose history was rewound.
    pub session_id: SessionId,
    /// The turn being resumed.
    pub turn: TurnToken,
    /// Whether the rewind happened; `false` when nothing was in flight,
    /// and the resume must not dispatch.
    pub rewound: bool,
}

impl jinn_slices::BusMessage for RewindApplied {}
impl jinn_slices::BusMessage for RunHandoffFold {}
/// The session actor has landed a user entry in history: the entry is
/// pushed, saved, and announced, so a dispatch that assembles from history
/// reads the turn's own message. The coordinator stages the dispatch it
/// admitted and runs it only after this fact, so assembly never reads a
/// history the land has not reached yet.
#[derive(Debug, Clone, Serialize, Deserialize, trouper::schema::Event)]
#[schema(description = "A user entry has landed in history for its turn.")]
pub struct EntryLanded {
    /// The session whose history gained the entry.
    pub session_id: SessionId,
    /// The turn the entry opens.
    #[serde(default)]
    pub turn: TurnToken,
    /// The landing carried a refusal, so the dispatch it preceded is
    /// refused: the coordinator settles the turn as errored instead of
    /// assembling.
    pub refused: bool,
}

impl jinn_slices::BusMessage for EntryLanded {}
/// The session actor's history half of a stream completion has landed: the
/// assistant entry is finalized, or the error or cancellation entry is
/// written. The coordinator reads the history tail for a turn's outcome
/// only after this fact, so an `End` settle never reads a tail the fold
/// has not reached yet.
#[derive(Debug, Clone, Serialize, Deserialize, trouper::schema::Event)]
#[schema(description = "The history half of a stream completion has landed.")]
pub struct HistoryFolded {
    /// The session whose history was folded.
    pub session_id: SessionId,
    /// The turn whose completion was folded.
    pub turn: TurnToken,
}

impl jinn_slices::BusMessage for SettleTurnHistory {}

impl jinn_slices::BusMessage for HistoryFolded {}
impl jinn_slices::BusMessage for ToolBatchRegistered {}
impl jinn_slices::BusMessage for RecordTranscriptExport {}
