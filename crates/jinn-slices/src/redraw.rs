//! The redraw flag, its wake, and the draw-slot scheduler.
//!
//! The TUI draws a frame only when something on screen changed or a spinner
//! is turning. Both facts arrive from anywhere — an actor's state write, a
//! slice's cell update, an intent's bus closure — so the "something changed"
//! signal is one process-wide flag rather than a message any one subsystem
//! owns. The poll thread hands the main loop a [`RedrawDue`] at the next draw
//! slot; an idle jinn never wakes, so the main loop stays parked on `recv()`.
//!
//! The doorbell has two halves. The ring log is the memory: each mark adds
//! to a per-target count, and a consumer takes the counts for the targets
//! it reads, so a burst coalesces and a mark that lands while a consumer is
//! awake is never lost. The wake is a [`Notify`] the mark rings so every
//! parked consumer resumes at once instead of sampling the log. The web UI's
//! outbound actor listens to the same doorbell, which is what lets it push
//! on a write with no timer.
//!
//! A ring names the `State` that was written, and every consumer hears
//! every ring: the doorbell wakes all waiters, and each keeps only the
//! rings for the `State` it reads. The TUI keeps all of them. Rings are a
//! log per `State`, not a single slot, so two `State`s interleaving their
//! writes cannot lose one of them, and no consumer's wake can consume
//! another's.
//!
//! The scheduler is a pure function of (now, dirty, animating, last slot) so
//! the timing rules are unit-testable without a terminal or a thread.
//!
//! The TUI's poll thread reads the terminal by a blocking poll, which no
//! ring can interrupt, so it learns of a ring only when its poll times out.
//! [`DrawSchedule::poll_timeout`] is how long that poll may block: until the
//! next draw slot when a frame is owed or a spinner turns, and otherwise no
//! longer than [`IDLE_POLL_CAP`], so a background write repaints within one
//! cap while an idle jinn still draws nothing.

use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use tokio::sync::Notify;

/// The shortest gap between two dirty-driven frames.
///
/// A burst of writes inside one slot coalesces into one frame drawn at the
/// slot's end, so a prune fan-out or a token burst never costs a frame per
/// event. Input bypasses this: a keystroke renders on the message, not the
/// slot.
pub const DRAW_SLOT: Duration = Duration::from_millis(33);

/// The longest the TUI's poll thread blocks on the terminal when nothing is
/// owed and nothing animates.
///
/// A blocking poll cannot be woken by a ring or by `stop`, so this is the
/// most an idle screen can lag behind a background state write, and the
/// longest a suspend waits for the poll thread to let go of the terminal.
/// It bounds only the *check*: a wake that finds nothing owed sends no
/// frame, so an idle jinn still draws nothing however often it wakes.
pub const IDLE_POLL_CAP: Duration = Duration::from_millis(100);

/// The doorbell a mark rings: one `Notify` every parked consumer listens on.
static WAKE: Notify = Notify::const_new();

/// A process-unique identity for one shared state.
///
/// Minted by the kernel's `State::new` from a counter, so every `State` is
/// a distinct id and clones share one. The redraw doorbell carries it: a
/// consumer told "a state was written" can tell whether it was one it
/// reads. Lives here, below the kernel, because the doorbell is what names
/// it — the kernel's `State` re-exports this type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct StateId(u64);

/// The next `StateId` to mint. Monotonic for the life of the process; never
/// reused, and never `u64::MAX` short of wrapping.
static NEXT_STATE_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

impl StateId {
    /// Mints a fresh id.
    #[must_use]
    pub fn mint() -> Self {
        Self(NEXT_STATE_ID.fetch_add(1, Ordering::Relaxed))
    }
}

/// What a ring is about: the shared state it was written through, or the
/// chrome — a slice's cell, a bridge closure — which belongs to no one
/// `State`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Target {
    /// A write through this `State`.
    State(StateId),
    /// A cell update or a bridge send: not any `State`'s, and every
    /// renderer's concern.
    Chrome,
}

/// The rings not yet taken, per target: how many writes each has pending.
///
/// A consumer takes its own targets' counts on wake. The log is the memory
/// the `Notify` cannot be — a `Notify` keeps one permit per notify, so
/// several rings before a consumer wakes would collapse to one wake, and a
/// consumer that cares *which* target rang would lose all but the last.
/// A count rather than a list: the fact is "something was written", and
/// how many times is the debounce's business, not the consumer's.
static RINGS: std::sync::LazyLock<std::sync::Mutex<std::collections::HashMap<Target, u64>>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(std::collections::HashMap::new()));

// Whether the calling thread is drawing a frame.
//
// Thread-local on purpose: the render pass runs on the main thread, and an
// actor writing state on its own thread mid-frame is a real change that
// must still wake the next frame.
thread_local! {
    static IN_FRAME: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    // How many marks the current frame window has swallowed. A test's only
    // deterministic observable for "the frame tried to mark and could not":
    // the process-wide flag can be set by any thread at any time, this
    // cannot leave the thread that drew the frame.
    static SUPPRESSED: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Marks the screen stale: the next draw slot draws a frame.
///
/// Cheap enough to call on every state write — one relaxed store. Flipping
/// it when it is already set is the coalescing: ten writes between slots
/// are one frame.
///
/// A no-op while the calling thread is inside [`begin_frame`]: a frame's
/// own bookkeeping — the measurements it records back, the caches it
/// fills — is output of this frame, not input to the next, and marking on
/// it would make every frame the reason for the next.
pub fn mark_dirty() {
    mark_dirty_from(Target::Chrome);
}

/// Marks the screen stale on behalf of `target`: the next draw slot draws a
/// frame, and every consumer of `target`'s doorbell is woken.
pub fn mark_dirty_from(target: Target) {
    if in_frame() {
        SUPPRESSED.with(|n| n.set(n.get() + 1));
        return;
    }
    push_ring(target);
    WAKE.notify_waiters();
}

fn push_ring(target: Target) {
    let mut rings = RINGS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    *rings.entry(target).or_insert(0) += 1;
}

/// Takes and clears the pending ring count for each of `targets`, summed.
fn take_rings_for(targets: &[Target]) -> u64 {
    let mut rings = RINGS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    targets.iter().filter_map(|t| rings.remove(t)).sum()
}

/// Resolves once any of `targets` has been written at least once, and
/// returns how many writes are pending across them.
///
/// The wait is per target: a ring for some other target wakes this
/// consumer (every ring wakes every waiter) but it goes straight back to
/// sleep, having taken nothing. A ring that lands between a consumer's
/// last wake and its next call is not lost — it sits in the log, and the
/// `Notify`'s stored permit resolves the wait at once.
pub async fn wait_for_writes(targets: &[Target]) -> u64 {
    loop {
        let pending = take_rings_for(targets);
        if pending > 0 {
            return pending;
        }
        WAKE.notified().await;
    }
}

/// The targets the TUI's poll thread listens on: its own `State` and the
/// chrome. Every frame input that is not a keystroke is one of the two.
#[must_use]
pub fn tui_targets(state: StateId) -> [Target; 2] {
    [Target::State(state), Target::Chrome]
}

/// Whether the calling thread is drawing a frame.
fn in_frame() -> bool {
    IN_FRAME.with(std::cell::Cell::get)
}

/// While held, `mark_dirty` on this thread is a no-op; see [`mark_dirty`].
///
/// A guard rather than a paired begin/end: a frame that unwinds through a
/// panic releases the window on its way out, so the thread cannot be left
/// with dirtiness silenced and a screen that never redraws.
#[derive(Debug)]
pub struct FrameWindow;

impl FrameWindow {
    /// Opens the frame window on the calling thread.
    #[must_use]
    pub fn enter() -> Self {
        IN_FRAME.with(|f| f.set(true));
        Self
    }
}

impl Drop for FrameWindow {
    fn drop(&mut self) {
        IN_FRAME.with(|f| f.set(false));
    }
}

/// Takes and clears the pending ring count for each of `targets`, summed.
///
/// The non-blocking form of [`wait_for_writes`]: what the TUI's poll loop
/// reads on each wake to decide whether a frame is owed — a mark that
/// landed while the loop was awake is in the log, never lost. Returns `0`
/// when nothing is pending.
pub fn take_rings(targets: &[Target]) -> u64 {
    take_rings_for(targets)
}

/// Takes the count of marks the current thread's frame window swallowed.
///
/// Zero outside a frame. A test draws a frame and reads this to prove the
/// frame's own bookkeeping was swallowed rather than written — the proof
/// that an idle frame schedules no successor, observed on the thread that
/// drew it.
#[doc(hidden)]
pub fn take_suppressed_for_test() -> u64 {
    SUPPRESSED.with(std::cell::Cell::take)
}

/// What the poll thread should do on this wake.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Wake {
    /// Block indefinitely: wake only on an event, a ring, or `stop`.
    Park,
    /// Send one redraw to the main loop now.
    Redraw,
}

impl Wake {
    /// Whether this wake owes the main loop a frame.
    #[must_use]
    pub const fn redraws(self) -> bool {
        matches!(self, Self::Redraw)
    }
}

/// The scheduler's memory across wakes: when the last frame was sent.
#[derive(Debug, Clone, Copy)]
pub struct DrawSchedule {
    /// When the last frame was handed to the main loop.
    last_frame: Option<Instant>,
    /// A dirty flag taken while the slot was closed, owed a frame when it
    /// opens. The flag is spent on take, so the schedule remembers the debt.
    held: bool,
}

impl DrawSchedule {
    /// A schedule with no frame sent yet, so the first dirty wake draws at once.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            last_frame: None,
            held: false,
        }
    }

    /// Decides this wake's action.
    ///
    /// * Nothing dirty and nothing animating: park, and send nothing.
    /// * Dirty, and a slot has passed since the last frame: send one frame.
    /// * Dirty inside the slot: hold the frame until the slot ends.
    /// * Animating: a frame every slot, dirty or not, so a spinner turns at
    ///   the cadence the screen already uses. The first animation frame after
    ///   an idle stretch goes out at once so the spinner does not appear to
    ///   stall on the frame a turn started.
    ///
    /// A frame already sent inside this slot wins over a spinner tick, so a
    /// busy session never draws faster than the slot.
    pub fn decide(&mut self, now: Instant, dirty: bool, animating: bool) -> Wake {
        self.held |= dirty;
        let slot_open = self
            .last_frame
            .is_none_or(|t| now.duration_since(t) >= DRAW_SLOT);

        if slot_open && (self.held || animating) {
            self.last_frame = Some(now);
            self.held = false;
            return Wake::Redraw;
        }
        Wake::Park
    }

    /// When the poll thread must next wake on its own, if ever: the end of
    /// the current slot while a frame is held or a spinner turns, and never
    /// otherwise.
    ///
    /// The poll thread has no timer. This is the one thing that arms one: a
    /// one-shot to the returned instant, built fresh each time the thread
    /// blocks. `None` means block indefinitely — an idle jinn.
    #[must_use]
    pub fn next_wake(&self, now: Instant, animating: bool) -> Option<Instant> {
        (self.held || animating).then(|| self.last_frame.map_or(now, |t| (t + DRAW_SLOT).max(now)))
    }

    /// How long a blocking terminal poll may sleep from `now` before the
    /// schedule must be asked again.
    ///
    /// The earlier of the next wake, when one is owed, and [`IDLE_POLL_CAP`].
    /// A wake already due is a zero timeout, so the caller re-decides at
    /// once rather than after the cap. Always finite: a poll with no timeout
    /// would never notice a ring, so an idle screen would not repaint for a
    /// background write until the next keypress.
    #[must_use]
    pub fn poll_timeout(&self, now: Instant, animating: bool) -> Duration {
        self.next_wake(now, animating).map_or(IDLE_POLL_CAP, |at| {
            at.saturating_duration_since(now).min(IDLE_POLL_CAP)
        })
    }
}

impl Default for DrawSchedule {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::panic, reason = "test code")]

    use super::*;

    /// A schedule that has just sent a frame at `now`, so its slot is closed.
    fn schedule_from(now: Instant) -> DrawSchedule {
        let mut schedule = DrawSchedule::new();
        let _ = schedule.decide(now, true, false);
        schedule
    }

    #[rstest::rstest]
    #[test]
    fn idle_wake_parks_and_arms_no_timer() {
        // Given a schedule with nothing dirty and nothing animating.
        let now = Instant::now();
        let mut schedule = DrawSchedule::new();

        // When deciding the wake.
        let wake = schedule.decide(now, false, false);

        // Then no frame is owed, and nothing is armed: the thread blocks
        // until an event, a ring, or stop.
        assert_eq!(wake, Wake::Park);
        assert_eq!(schedule.next_wake(now, false), None);
    }

    #[rstest::rstest]
    #[test]
    fn a_dirty_flag_draws_one_frame() {
        // Given a dirty flag and an open slot.
        let now = Instant::now();
        let mut schedule = DrawSchedule::new();

        // When deciding the wake with the flag set.
        let wake = schedule.decide(now, true, false);

        // Then exactly one frame is sent, and nothing further is armed.
        assert_eq!(wake, Wake::Redraw);
        assert_eq!(schedule.next_wake(now, false), None);
    }

    #[rstest::rstest]
    #[test]
    fn a_burst_of_writes_inside_a_slot_is_one_frame() {
        // Given a frame just drawn, and writes landing inside its slot.
        let now = Instant::now();
        let mut schedule = schedule_from(now);

        // When deciding inside the slot with a write having landed.
        let inside = now + DRAW_SLOT / 2;
        let wake = schedule.decide(inside, true, false);

        // Then no second frame goes out, and the slot's end is armed.
        assert_eq!(wake, Wake::Park);
        assert_eq!(schedule.next_wake(inside, false), Some(now + DRAW_SLOT));
    }

    #[rstest::rstest]
    #[test]
    fn a_held_frame_draws_once_the_slot_elapses() {
        // Given a frame just drawn and a write landing inside its slot.
        let now = Instant::now();
        let mut schedule = schedule_from(now);
        let _ = schedule.decide(now + DRAW_SLOT / 2, true, false);

        // When the slot has elapsed.
        let wake = schedule.decide(now + DRAW_SLOT, false, false);

        // Then the held frame is drawn, the debt is spent, and nothing is
        // armed afterwards.
        assert_eq!(wake, Wake::Redraw);
        assert_eq!(schedule.next_wake(now + DRAW_SLOT, false), None);
    }

    #[rstest::rstest]
    #[test]
    fn an_animation_draws_every_slot_without_a_dirty_flag() {
        // Given a spinner on screen and no writes.
        let now = Instant::now();
        let mut schedule = schedule_from(now);

        // When deciding one slot later.
        let wake = schedule.decide(now + DRAW_SLOT, false, true);

        // Then a frame goes out, dirty or not, and the next slot is armed.
        assert_eq!(wake, Wake::Redraw);
        assert_eq!(
            schedule.next_wake(now + DRAW_SLOT, true),
            Some(now + 2 * DRAW_SLOT)
        );
    }

    #[rstest::rstest]
    #[test]
    fn an_animation_does_not_outpace_the_slot() {
        // Given a frame just drawn with a spinner on screen.
        let now = Instant::now();
        let mut schedule = schedule_from(now);

        // When deciding inside the slot.
        let wake = schedule.decide(now + DRAW_SLOT / 4, false, true);

        // Then no frame goes out, and the slot's end is what is armed.
        assert_eq!(wake, Wake::Park);
        assert_eq!(
            schedule.next_wake(now + DRAW_SLOT / 4, true),
            Some(now + DRAW_SLOT)
        );
    }

    #[rstest::rstest]
    #[test]
    fn the_first_animation_frame_after_idle_goes_out_at_once() {
        // Given a schedule that has been idle, then a spinner appears.
        let now = Instant::now();
        let mut schedule = DrawSchedule::new();
        let _ = schedule.decide(now, false, false);

        // When deciding with animation on, long after.
        let wake = schedule.decide(now + Duration::from_secs(30), false, true);

        // Then it draws immediately rather than after a slot.
        assert_eq!(wake, Wake::Redraw);
    }

    #[rstest::rstest]
    #[test]
    fn an_idle_poll_blocks_for_the_cap() {
        // Given a schedule with nothing held and nothing animating.
        let now = Instant::now();
        let schedule = DrawSchedule::new();

        // When asking how long the poll may block.
        let timeout = schedule.poll_timeout(now, false);

        // Then it is the cap: no shorter, so an idle jinn wakes least.
        assert_eq!(timeout, IDLE_POLL_CAP);
    }

    #[rstest::rstest]
    #[test]
    fn a_held_frame_shortens_the_poll_to_its_slot() {
        // Given a frame just drawn and a write landing inside its slot.
        let now = Instant::now();
        let mut schedule = schedule_from(now);
        let inside = now + DRAW_SLOT / 2;
        let _ = schedule.decide(inside, true, false);

        // When asking how long the poll may block from inside the slot.
        let timeout = schedule.poll_timeout(inside, false);

        // Then it ends exactly at the slot, so the held frame is not late.
        assert_eq!(timeout, now + DRAW_SLOT - inside);
    }

    #[rstest::rstest]
    #[test]
    fn a_due_wake_is_a_zero_poll() {
        // Given a frame held past the end of its slot, as after a long frame.
        let now = Instant::now();
        let mut schedule = schedule_from(now);
        let _ = schedule.decide(now + DRAW_SLOT / 2, true, false);
        let late = now + 3 * DRAW_SLOT;

        // When asking how long the poll may block.
        let timeout = schedule.poll_timeout(late, false);

        // Then not at all: the owed frame is decided now, not after the cap.
        assert_eq!(timeout, Duration::ZERO);
    }

    #[rstest::rstest]
    #[test]
    fn a_spinner_poll_never_exceeds_the_cap() {
        // Given a fresh schedule with a spinner on screen and no frame sent.
        let now = Instant::now();
        let schedule = DrawSchedule::new();

        // When asking how long the poll may block.
        let timeout = schedule.poll_timeout(now, true);

        // Then a wake due now is a zero poll rather than the cap.
        assert_eq!(timeout, Duration::ZERO);
    }

    #[rstest::rstest]
    #[test]
    fn a_mark_inside_the_frame_window_is_dropped() {
        // Given a frame being drawn on this thread, and a target only this
        // test writes.
        let mine = StateId::mint();
        let target = [Target::State(mine)];
        let frame = FrameWindow::enter();

        // When the frame records a measurement back into state.
        mark_dirty_from(Target::State(mine));
        drop(frame);

        // Then no ring landed, so the frame draws no successor — and the
        // swallowed count is the proof the mark was made, not merely absent.
        assert_eq!(take_rings(&target), 0);
        assert!(take_suppressed_for_test() > 0);
    }

    #[rstest::rstest]
    #[test]
    fn a_mark_after_the_frame_window_lands() {
        // Given a frame that has finished, and a target only this test
        // writes.
        let mine = StateId::mint();
        let target = [Target::State(mine)];
        let _ = take_suppressed_for_test();
        {
            let _frame = FrameWindow::enter();
            mark_dirty_from(Target::State(mine));
        }

        // When a write lands outside the window.
        mark_dirty_from(Target::State(mine));

        // Then exactly that one rang.
        assert_eq!(take_rings(&target), 1);
    }

    #[rstest::rstest]
    #[test]
    fn the_window_closes_when_the_frame_unwinds() {
        // Given a frame that panics while drawing.
        let mine = StateId::mint();
        let target = [Target::State(mine)];
        let _ = take_suppressed_for_test();
        let result = std::panic::catch_unwind(|| {
            let _frame = FrameWindow::enter();
            panic!("a frame that unwinds");
        });
        assert!(result.is_err(), "the frame must have unwound");

        // When a write lands afterwards.
        mark_dirty_from(Target::State(mine));

        // Then the window closed on the way out, so the mark rang.
        assert_eq!(take_rings(&target), 1);
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn a_ring_wakes_only_its_target() {
        // Given a consumer waiting on one state, and a ring for another.
        let mine = StateId::mint();
        let other = StateId::mint();
        mark_dirty_from(Target::State(other));

        // When the consumer waits with a bound: the foreign ring must not
        // resolve it.
        let woke = tokio::time::timeout(
            Duration::from_millis(50),
            wait_for_writes(&[Target::State(mine)]),
        )
        .await;

        // Then it stayed parked.
        assert!(
            woke.is_err(),
            "a ring for another state must not wake this one"
        );
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn a_ring_for_my_target_resolves_the_wait() {
        // Given a ring for the consumer's own target.
        let mine = StateId::mint();
        mark_dirty_from(Target::State(mine));

        // When the consumer waits.
        let pending = wait_for_writes(&[Target::State(mine)]).await;

        // Then it resolves at once with the pending count.
        assert_eq!(pending, 1);
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn a_ring_landing_while_parked_resolves_the_wait() {
        // Given a consumer parked on its target.
        let mine = StateId::mint();
        let waiter = tokio::spawn(async move { wait_for_writes(&[Target::State(mine)]).await });

        // When a ring lands from elsewhere.
        tokio::time::sleep(Duration::from_millis(10)).await;
        mark_dirty_from(Target::State(mine));

        // Then the parked consumer wakes.
        let pending = tokio::time::timeout(Duration::from_secs(1), waiter)
            .await
            .expect("the waiter wakes")
            .expect("the task joins");
        assert_eq!(pending, 1);
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn several_rings_before_the_wait_are_all_counted() {
        // Given three rings landed before anyone waited.
        let mine = StateId::mint();
        for _ in 0..3 {
            mark_dirty_from(Target::State(mine));
        }

        // When the consumer waits.
        let pending = wait_for_writes(&[Target::State(mine)]).await;

        // Then it sees all three, and a second wait finds none.
        assert_eq!(pending, 3);
        assert_eq!(take_rings_for(&[Target::State(mine)]), 0);
    }
}
