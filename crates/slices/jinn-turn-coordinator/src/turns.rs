//! The coordinator's per-session turn state: the lifecycle flags that
//! decide what a turn does next.
//!
//! These lived on the session aggregate before the coordinator existed,
//! and every one of them is a decision input rather than a rendering
//! fact: whether a handoff or continuation is in flight and whether its
//! success routes back into the loop, whether a cancel asked for its
//! buffered work to come back as draft text, whether a judge tool ended
//! the loop. The session aggregate keeps the queue and the phase
//! projection; the coordinator keeps what the next step depends on.

use std::collections::HashMap;

use jinn_core_types::SessionId;
use parking_lot::Mutex;

/// One session's lifecycle flags.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct TurnFlags {
    /// A handoff-compaction turn is in flight: the gate fired, the recap
    /// request was dispatched, and the fold has not yet run.
    pub handoff_pending: bool,
    /// The fold will find the replaced request was a mid-loop continuation:
    /// the recap's success routes back into the live tool loop.
    pub handoff_continuation_owed: bool,
    /// A context continuation is in flight: every non-pinned entry was
    /// excluded and the continuation prompt was dispatched in place of the
    /// pending request.
    pub continuation_pending: bool,
    /// The continuation replaced a mid-loop continuation: its completion
    /// routes back into the live loop.
    pub continuation_loop_owed: bool,
    /// The cancel asked that the settle drain the steering buffer and turn
    /// queue into the input box instead of re-dispatching them.
    pub pending_cancel_drain: bool,
    /// When the work set empties, settle to `Idle` instead of continuing
    /// the tool loop. Set by judge verdict tools; consumed on read.
    pub tool_loop_disabled: bool,
}

impl TurnFlags {
    /// Clear every flag a turn's terminal settlement retires.
    pub fn clear_for_settle(&mut self) {
        self.handoff_pending = false;
        self.handoff_continuation_owed = false;
        self.continuation_pending = false;
        self.continuation_loop_owed = false;
        self.pending_cancel_drain = false;
        self.tool_loop_disabled = false;
    }
}

/// The flags for every session with a live or settling turn, keyed by
/// session. A session with no entry reads as all-false.
#[derive(Debug, Default)]
pub struct TurnStates {
    inner: Mutex<HashMap<SessionId, TurnFlags>>,
}

impl TurnStates {
    /// Runs `f` over the session's flags, creating them when absent.
    pub fn with<R>(&self, session_id: &SessionId, f: impl FnOnce(&mut TurnFlags) -> R) -> R {
        let mut map = self.inner.lock();
        f(map.entry(session_id.clone()).or_default())
    }

    /// Reads the session's flags as a snapshot; all-false when absent.
    #[must_use]
    pub fn get(&self, session_id: &SessionId) -> TurnFlags {
        self.inner.lock().get(session_id).copied().unwrap_or_default()
    }

    /// Drops the session's flags — the turn settled and nothing is owed.
    pub fn remove(&self, session_id: &SessionId) {
        self.inner.lock().remove(session_id);
    }
}
