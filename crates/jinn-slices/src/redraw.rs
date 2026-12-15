//! The redraw flag and the draw-slot scheduler.
//!
//! The TUI draws a frame only when something on screen changed or a spinner
//! is turning. Both facts arrive from anywhere — an actor's state write, a
//! slice's cell update, an intent's bus closure — so the "something changed"
//! signal is one process-wide flag rather than a message any one subsystem
//! owns. The poll thread reads it on each wake and hands the main loop a
//! [`RedrawDue`] at the next draw slot; an idle jinn reads a false flag and
//! sends nothing, so the main loop stays parked on `recv()`.
//!
//! The scheduler is a pure function of (now, dirty, animating, last slot) so
//! the timing rules are unit-testable without a terminal or a thread.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// The shortest gap between two dirty-driven frames.
///
/// A burst of writes inside one slot coalesces into one frame drawn at the
/// slot's end, so a prune fan-out or a token burst never costs a frame per
/// event. Input bypasses this: a keystroke renders on the message, not the
/// slot.
pub const DRAW_SLOT: Duration = Duration::from_millis(33);

/// The process-wide "something that renders has changed" flag.
static DIRTY: AtomicBool = AtomicBool::new(false);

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
    if in_frame() {
        SUPPRESSED.with(|n| n.set(n.get() + 1));
        return;
    }
    DIRTY.store(true, Ordering::Relaxed);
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

/// Takes the dirty flag for a test's assertion; see [`mark_dirty`].
///
/// Compiled into the library, hidden from docs, so a downstream crate's
/// tests observe the flag through the same store production reads — a
/// frame being drawn is the only other observable, and that needs a
/// terminal.
#[doc(hidden)]
pub fn take_dirty_for_test() -> bool {
    take_dirty()
}

/// Reads the dirty flag without taking it, for a test's assertion.
#[doc(hidden)]
pub fn is_dirty_for_test() -> bool {
    DIRTY.load(Ordering::Relaxed)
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
    /// Sleep until `Instant`, or an input event, whichever is first.
    SleepUntil(Instant),
    /// Send one redraw to the main loop now; the next wake is at `Instant`.
    RedrawAt(Instant),
}

/// Takes the dirty flag, leaving it clear.
///
/// The poll thread calls this once per wake, before asking the schedule to
/// decide. Split from the decision so the schedule is a pure function of
/// the bits it is handed and the tests never share the process-wide flag.
pub fn take_dirty() -> bool {
    DIRTY.swap(false, Ordering::Relaxed)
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
    /// * Nothing dirty and nothing animating: sleep, for the poll's stop-check
    ///   interval, and send nothing.
    /// * Dirty, and a slot has passed since the last frame: send one frame.
    /// * Dirty inside the slot: hold the frame until the slot ends.
    /// * Animating: a frame every slot, dirty or not, so a spinner turns at
    ///   the cadence the screen already uses. The first animation frame after
    ///   an idle stretch goes out at once so the spinner does not appear to
    ///   stall on the frame a turn started.
    ///
    /// A frame already sent inside this slot wins over a spinner tick, so a
    /// busy session never draws faster than the slot.
    pub fn decide(
        &mut self,
        now: Instant,
        dirty: bool,
        animating: bool,
        max_sleep: Duration,
    ) -> Wake {
        self.held |= dirty;
        let slot_open = self
            .last_frame
            .is_none_or(|t| now.duration_since(t) >= DRAW_SLOT);

        if slot_open && (self.held || animating) {
            self.last_frame = Some(now);
            self.held = false;
            return Wake::RedrawAt(now + DRAW_SLOT);
        }

        let next_slot = self.last_frame.map_or(now, |t| (t + DRAW_SLOT).max(now));
        let pending = self.held || animating;
        let deadline = if pending { next_slot } else { now + max_sleep };
        Wake::SleepUntil(deadline.min(now + max_sleep))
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

    const MAX_SLEEP: Duration = Duration::from_millis(16);

    /// A schedule that has just sent a frame at `now`, so its slot is closed.
    fn schedule_from(now: Instant) -> DrawSchedule {
        let mut schedule = DrawSchedule::new();
        let _ = schedule.decide(now, true, false, MAX_SLEEP);
        schedule
    }

    #[rstest::rstest]
    #[test]
    fn idle_wake_sleeps_and_sends_nothing() {
        // Given a schedule with no dirty flag set and nothing animating.
        let now = Instant::now();
        let mut schedule = DrawSchedule::new();

        // When deciding the wake.
        let wake = schedule.decide(now, false, false, MAX_SLEEP);

        // Then it sleeps to the stop-check horizon, not a redraw.
        assert_eq!(wake, Wake::SleepUntil(now + MAX_SLEEP));
    }

    #[rstest::rstest]
    #[test]
    fn a_dirty_flag_draws_one_frame() {
        // Given a dirty flag and an open slot.
        let now = Instant::now();
        let mut schedule = DrawSchedule::new();

        // When deciding the wake with the flag set.
        let wake = schedule.decide(now, true, false, MAX_SLEEP);

        // Then exactly one redraw is sent, and the slot closes.
        assert_eq!(wake, Wake::RedrawAt(now + DRAW_SLOT));
    }

    #[rstest::rstest]
    #[test]
    fn a_burst_of_writes_inside_a_slot_is_one_frame() {
        // Given a frame just drawn, and ten writes landing inside its slot.
        let now = Instant::now();
        let mut schedule = schedule_from(now);

        // When deciding inside the slot with the writes having landed.
        let inside = now + DRAW_SLOT / 2;
        let wake = schedule.decide(inside, true, false, MAX_SLEEP);

        // Then no second frame goes out before the slot ends.
        assert!(
            matches!(wake, Wake::SleepUntil(d) if d <= now + DRAW_SLOT),
            "a write inside the slot must not draw a second frame: {wake:?}"
        );
    }

    #[rstest::rstest]
    #[test]
    fn a_dirty_flag_waits_for_the_slot_then_draws_once() {
        // Given a frame just drawn and a write landing inside its slot.
        let now = Instant::now();
        let mut schedule = schedule_from(now);
        let _ = schedule.decide(now + DRAW_SLOT / 2, true, false, MAX_SLEEP);

        // When the slot has elapsed.
        let wake = schedule.decide(now + DRAW_SLOT, false, false, MAX_SLEEP);

        // Then the held frame is drawn, and the debt is spent.
        assert_eq!(wake, Wake::RedrawAt(now + 2 * DRAW_SLOT));
        assert_eq!(
            schedule.decide(now + 2 * DRAW_SLOT, false, false, MAX_SLEEP),
            Wake::SleepUntil(now + 2 * DRAW_SLOT + MAX_SLEEP),
            "a drawn frame clears the held debt"
        );
    }

    #[rstest::rstest]
    #[test]
    fn an_animation_draws_every_slot_without_a_dirty_flag() {
        // Given a spinner on screen and no writes.
        let now = Instant::now();
        let mut schedule = schedule_from(now);

        // When deciding one slot later.
        let wake = schedule.decide(now + DRAW_SLOT, false, true, MAX_SLEEP);

        // Then a frame goes out, dirty or not.
        assert_eq!(wake, Wake::RedrawAt(now + 2 * DRAW_SLOT));
    }

    #[rstest::rstest]
    #[test]
    fn an_animation_does_not_outpace_the_slot() {
        // Given a frame just drawn with a spinner on screen.
        let now = Instant::now();
        let mut schedule = schedule_from(now);

        // When deciding inside the slot.
        let wake = schedule.decide(now + DRAW_SLOT / 4, false, true, MAX_SLEEP);

        // Then the next animation frame waits for the slot's end.
        assert!(
            matches!(wake, Wake::SleepUntil(d) if d <= now + DRAW_SLOT),
            "a spinner must not draw faster than the slot: {wake:?}"
        );
    }

    #[rstest::rstest]
    #[test]
    fn the_first_animation_frame_after_idle_goes_out_at_once() {
        // Given a schedule that has been idle, then a spinner appears.
        let now = Instant::now();
        let mut schedule = schedule_from(now);

        // When deciding with animation on.
        let wake = schedule.decide(now + Duration::from_secs(30), false, true, MAX_SLEEP);

        // Then it draws immediately rather than after a slot.
        assert!(matches!(wake, Wake::RedrawAt(_)));
    }

    /// The three window tests observe the process-wide flag, which every
    /// test thread shares; they take turns so one test's mark cannot land
    /// between another's.
    static WINDOW_TESTS: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[rstest::rstest]
    #[test]
    fn a_mark_inside_the_frame_window_is_dropped() {
        let _turn = WINDOW_TESTS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _ = take_dirty();

        // Given a frame being drawn on this thread.
        let frame = FrameWindow::enter();

        // When the frame records a measurement back into state.
        mark_dirty();
        drop(frame);

        // Then the flag stays clear, so the frame draws no successor.
        assert!(!take_dirty());
    }

    #[rstest::rstest]
    #[test]
    fn a_mark_after_the_frame_window_lands() {
        let _turn = WINDOW_TESTS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _ = take_dirty();

        // Given a frame that has finished.
        {
            let _frame = FrameWindow::enter();
            mark_dirty();
        }

        // When a write lands outside the window.
        mark_dirty();

        // Then the flag is set.
        assert!(take_dirty());
    }

    #[rstest::rstest]
    #[test]
    fn the_window_closes_when_the_frame_unwinds() {
        let _turn = WINDOW_TESTS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _ = take_dirty();

        // Given a frame that panics while drawing.
        let result = std::panic::catch_unwind(|| {
            let _frame = FrameWindow::enter();
            panic!("a frame that unwinds");
        });
        assert!(result.is_err(), "the frame must have unwound");

        // When a write lands afterwards.
        mark_dirty();

        // Then the window closed on the way out, so the mark landed.
        assert!(take_dirty());
    }
}
