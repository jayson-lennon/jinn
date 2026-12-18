//! Message channel handler and background event thread.
//!
//! [`MsgHandler`] manages the kanal channel, providing synchronous receive
//! for the main loop and a dedicated OS thread that forwards crossterm
//! events and schedules redraws.
//!
//! The thread reads the terminal by *blocking* `crossterm::event::poll`, on
//! its own thread, outside any async runtime. The poll's timeout is the
//! only thing that decides when the thread looks at the redraw rings: a
//! blocking poll cannot be interrupted by one, because crossterm's waker is
//! crate-private and reachable only through `EventStream`. So each poll
//! sleeps until the next draw slot when a frame is owed or a spinner turns,
//! and otherwise no longer than [`IDLE_POLL_CAP`], and on every return asks
//! the [`DrawSchedule`] whether a frame is owed. An idle jinn wakes four
//! times a second to read an empty ring log and sends nothing.
//!
//! The async `EventStream` was tried and is the reason this is blocking: it
//! hands its waker to a crossterm thread, and a `select!` that returns by
//! another branch drops the future while that thread still holds the waker.
//! The stream then never re-posts itself, and the next keystroke wakes
//! nobody — an idle jinn dropped keys and pastes until something else
//! happened to redraw.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crossterm::event::Event;
use derive_more::Debug;
use jinn_kernel::State;
use jinn_slices::redraw::DrawSchedule;
use kanal::Receiver;

use super::{Msg, MsgSender};

/// Manages the message channel for the TUI event loop.
///
/// Use [`Self::start_event_thread`] to spawn the background event thread, and
/// [`Self::drain`] to discard stale messages after stopping it.
#[derive(Debug)]
pub struct MsgHandler {
    /// Sending half of the message channel.
    #[debug(skip)]
    sender: kanal::Sender<Msg>,
    /// Receiving half of the message channel.
    #[debug(skip)]
    receiver: Receiver<Msg>,
}

impl MsgHandler {
    /// Creates a new message handler with an unbounded kanal channel.
    #[must_use]
    pub fn new() -> Self {
        let (sender, receiver) = kanal::unbounded();
        Self { sender, receiver }
    }

    /// Returns a clone of the channel sender.
    pub fn sender(&self) -> MsgSender {
        MsgSender::new(self.sender.clone())
    }

    /// Blocks until the next message is available.
    ///
    /// # Errors
    ///
    /// Returns [`kanal::ReceiveError`] if the channel sender has been dropped.
    pub fn recv(&self) -> Result<Msg, kanal::ReceiveError> {
        self.receiver.recv()
    }

    /// Non-blocking receive. Returns `None` if no message is available.
    pub fn try_recv(&self) -> Option<Msg> {
        self.receiver.try_recv().ok().flatten()
    }

    /// Discards all pending messages from the channel.
    pub fn drain(&self) {
        while self.try_recv().is_some() {}
    }

    /// Discards every pending message and returns how many there were.
    ///
    /// A test seam: "how many frames did the loop send" has no other
    /// observable, the frames being the point.
    #[cfg(test)]
    pub fn drain_count(&self) -> u64 {
        let mut n = 0;
        while self.try_recv().is_some() {
            n += 1;
        }
        n
    }

    /// Spawns a dedicated OS thread that forwards crossterm events and
    /// schedules redraws.
    ///
    /// The thread runs until the returned [`EventThreadGuard`] is dropped or
    /// [`EventThreadGuard::stop`] is called. It owns no runtime: the poll
    /// blocks on the terminal, and the schedule is pure arithmetic, so
    /// nothing here needs an executor.
    ///
    /// # Panics
    ///
    /// Panics if the OS thread cannot be spawned (e.g. resource exhaustion).
    #[expect(clippy::expect_used, reason = "thread spawn failure is fatal")]
    pub fn start_event_thread(&self, state: State) -> EventThreadGuard {
        let sender = self.sender();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_in_thread = Arc::clone(&stop);

        let handle = std::thread::Builder::new()
            .name("tui-event-poll".to_owned())
            .spawn(move || {
                run_event_poll(&sender, &state, &stop_in_thread);
            })
            .expect("failed to spawn tui-event-poll thread");

        EventThreadGuard {
            handle: Some(handle),
            stop,
        }
    }
}

impl Default for MsgHandler {
    fn default() -> Self {
        Self::new()
    }
}

/// Guard that stops and joins the background event thread on drop.
pub struct EventThreadGuard {
    /// Join handle for the event poll thread.
    handle: Option<std::thread::JoinHandle<()>>,
    /// The flag that tells the thread to stop.
    ///
    /// A flag rather than a bell because there is nothing to ring: the
    /// thread's one blocking call is the terminal poll, which no bell can
    /// interrupt. It reads the flag each time that poll returns.
    stop: Arc<AtomicBool>,
}

impl EventThreadGuard {
    /// Signals the event thread to stop and waits for it to finish.
    ///
    /// The thread is inside a blocking terminal poll when this is called, and
    /// that poll cannot be interrupted; the flag is read when the poll
    /// returns, which the [`IDLE_POLL_CAP`] bounds — so this returns within
    /// one cap. The join is what makes the return mean "stopped", so a
    /// caller that restarts the thread right after — the suspend path —
    /// never has two readers on the terminal.
    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for EventThreadGuard {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Concatenates a leading paste chunk with any immediately-following paste
/// chunks from `pending`, returning the full coalesced paste text and the
/// remaining (non-paste) tail.
///
/// `pending` are events already read from crossterm that follow the initial
/// paste chunk. Iteration stops at the first non-`Paste` event, which becomes
/// the head of the returned remaining slice so the caller can re-emit it in
/// order. Back-to-back paste chunks merge into a single string; any boundary
/// (a key, mouse, resize, etc.) terminates the run.
///
/// Pure over an already-read event slice so the merge contract is unit-testable
/// without a live terminal.
fn coalesce_paste(initial: String, pending: &[Event]) -> (String, &[Event]) {
    // Reserve the combined byte length up front so the result allocates once
    // instead of growing incrementally — matters for arbitrarily large pastes.
    let paste_byte_len: usize = pending
        .iter()
        .take_while(|e| matches!(e, Event::Paste(_)))
        .filter_map(|e| match e {
            Event::Paste(chunk) => Some(chunk.len()),
            _ => None,
        })
        .sum();

    let mut full = initial;
    full.reserve(paste_byte_len);

    let mut remaining = pending;
    while let Some((first, rest)) = remaining.split_first() {
        match first {
            Event::Paste(chunk) => {
                full.push_str(chunk);
                remaining = rest;
            }
            _ => break,
        }
    }

    (full, remaining)
}

/// Whether the poll loop drops `evt` instead of forwarding it.
///
/// Pointer motion with no button held is the one terminal event that
/// cannot change the screen: no scope binds a hover, and the selection
/// tracks a held button through `Drag`, never through `Moved`. Every
/// forwarded event costs the main loop a frame, so moving the mouse over
/// an idle jinn would otherwise render continuously for nothing. The event
/// ends here, before it crosses the channel.
fn is_pointer_motion(evt: &Event) -> bool {
    matches!(
        evt,
        Event::Mouse(crossterm::event::MouseEvent {
            kind: crossterm::event::MouseEventKind::Moved,
            ..
        })
    )
}

/// Where the poll loop reads terminal events from.
///
/// One method, so the loop is the same code in production and in a test:
/// production blocks on the terminal, a test hands back the events it
/// arranged. The loop owns the timeout, the schedule, and the ring log, so
/// what a test observes is the loop and not a stand-in for it.
trait PollSource {
    /// Blocks until a terminal event is available or `timeout` elapses.
    ///
    /// # Errors
    ///
    /// Returns an error when the terminal could not be read; the loop logs
    /// it and polls again.
    fn poll(&mut self, timeout: Duration) -> std::io::Result<bool>;

    /// Reads the event a `poll` that returned `true` announced.
    ///
    /// # Errors
    ///
    /// Returns an error when the event could not be read.
    fn read(&mut self) -> std::io::Result<Event>;

    /// Drains every event already buffered, without waiting.
    ///
    /// A paste arrives in chunks and the terminal may have delivered several
    /// by the time the first is read; gathering them here is what lets the
    /// loop emit one paste instead of one per chunk.
    fn drain_ready(&mut self) -> Vec<Event> {
        let mut events = Vec::new();
        while self.poll(Duration::ZERO).unwrap_or(false) {
            match self.read() {
                Ok(evt) => events.push(evt),
                Err(_) => break,
            }
        }
        events
    }
}

/// The production source: crossterm's blocking poll, on the calling thread.
struct CrosstermSource;

impl PollSource for CrosstermSource {
    fn poll(&mut self, timeout: Duration) -> std::io::Result<bool> {
        crossterm::event::poll(timeout)
    }

    fn read(&mut self) -> std::io::Result<Event> {
        crossterm::event::read()
    }
}

/// Forwards a terminal event read by the poll loop, coalescing pastes.
///
/// A `Paste` event triggers a non-blocking drain of any immediately-following
/// chunks; the merged text is emitted as a single [`Msg::Input(Event::Paste(_))`].
/// Any trailing non-paste event consumed by the drain is re-emitted in order.
/// Non-paste events forward unchanged, except pointer motion, which
/// [`is_pointer_motion`] drops.
fn forward_read_event(source: &mut dyn PollSource, sender: &MsgSender, evt: Event) {
    if is_pointer_motion(&evt) {
        return;
    }

    let Event::Paste(initial) = evt else {
        sender.send(Msg::Input(evt));
        return;
    };

    let drained = source.drain_ready();
    let (full, remaining) = coalesce_paste(initial, &drained);

    sender.send(Msg::Input(Event::Paste(full)));

    for trailing in remaining.iter().filter(|evt| !is_pointer_motion(evt)) {
        sender.send(Msg::Input(trailing.clone()));
    }
}

/// Whether `stop` has been set.
///
/// Read each time the terminal poll returns, never blocked on: a blocking
/// poll has nothing to ring, so `stop` is noticed within one poll timeout.
fn stop_rung(stop: &AtomicBool) -> bool {
    stop.load(Ordering::Acquire)
}

/// Runs the event poll loop on a dedicated OS thread.
///
/// Blocks on the terminal for at most one poll timeout at a time, forwarding
/// what it reads, and on every return asks the schedule whether a frame is
/// owed. Returns when `stop` is noticed at a poll's return.
fn run_event_poll(sender: &MsgSender, state: &State, stop: &AtomicBool) {
    poll_loop(
        sender,
        state,
        stop,
        &mut CrosstermSource,
        &jinn_slices::redraw::tui_targets(state.id()),
    );
}

/// The poll loop body: decide, then block on the terminal, until `stop`.
///
/// Each pass takes the pending rings, asks [`DrawSchedule::decide`] whether
/// they owe a frame, and sends a [`Msg::Redraw`] only when they do. It then
/// blocks on the source for the schedule's next timeout, so a frame held for
/// the slot's end is drawn on time and an idle loop wakes only at the cap.
/// A terminal event is forwarded and the pass repeats at once: input is
/// never held behind a timeout.
///
/// A poll that errors is not retried in a hot loop: the pass sleeps briefly
/// first, so a terminal that has gone away costs no CPU.
fn poll_loop(
    sender: &MsgSender,
    state: &State,
    stop: &AtomicBool,
    source: &mut dyn PollSource,
    targets: &[jinn_slices::redraw::Target],
) -> u64 {
    let mut schedule = DrawSchedule::new();
    let mut frames = 0;

    while !stop_rung(stop) {
        let now = Instant::now();
        let animating = jinn_kernel::common::render_ctx::screen_is_animating(&state.read());
        // A mark that landed while the loop was blocked in its poll sits in
        // the ring log — the TUI's own `State` and the chrome — and is spent
        // here, so a ring is one frame however many wakes pass before it.
        let pending = jinn_slices::redraw::take_rings(targets) > 0;

        if schedule.decide(now, pending, animating).redraws() {
            sender.send(Msg::Redraw);
            frames += 1;
        }

        let timeout = schedule.poll_timeout(now, animating);
        match source.poll(timeout) {
            Ok(true) => match source.read() {
                Ok(evt) => forward_read_event(source, sender, evt),
                Err(e) => tracing::error!(err = ?e, "crossterm event read error"),
            },
            Ok(false) => {}
            Err(e) => {
                tracing::error!(err = ?e, "crossterm event poll error");
                std::thread::sleep(Duration::from_millis(50));
            }
        }
    }

    frames
}

#[cfg(test)]
mod tests {
    #![allow(
        clippy::expect_used,
        clippy::indexing_slicing,
        clippy::panic,
        reason = "test code, panics are acceptable"
    )]
    use super::*;
    use jinn_slices::redraw::IDLE_POLL_CAP;

    #[rstest::rstest]
    fn msg_handler_send_recv() {
        // Given a MsgHandler.
        let handler = MsgHandler::new();

        // When sending a Redraw.
        handler.sender().send(Msg::Redraw);

        // Then recv returns Redraw.
        let msg = handler.recv().expect("should receive");
        assert!(matches!(msg, Msg::Redraw));
    }

    #[rstest::rstest]
    fn msg_handler_try_recv_empty() {
        // Given an empty handler.
        let handler = MsgHandler::new();

        // When try_recv.
        let result = handler.try_recv();

        // Then None.
        assert!(result.is_none());
    }

    #[rstest::rstest]
    fn msg_handler_drain() {
        // Given a handler with 3 messages.
        let handler = MsgHandler::new();
        handler.sender().send(Msg::Redraw);
        handler.sender().send(Msg::Redraw);
        handler.sender().send(Msg::Redraw);

        // When draining.
        handler.drain();

        // Then try_recv returns None.
        assert!(handler.try_recv().is_none());
    }

    /// Builds an `Event::Paste` carrying `text`.
    fn paste(text: &str) -> Event {
        Event::Paste(text.to_owned())
    }

    /// A mouse event of the given kind, as crossterm parses it off a
    /// terminal with capture on.
    fn mouse_event(kind: crossterm::event::MouseEventKind) -> Event {
        Event::Mouse(crossterm::event::MouseEvent {
            kind,
            column: 10,
            row: 5,
            modifiers: crossterm::event::KeyModifiers::NONE,
        })
    }

    /// A non-paste event used as a boundary in merge tests.
    fn key_event() -> Event {
        Event::Key(crossterm::event::KeyEvent::new_with_kind_and_state(
            crossterm::event::KeyCode::Enter,
            crossterm::event::KeyModifiers::NONE,
            crossterm::event::KeyEventKind::Press,
            crossterm::event::KeyEventState::NONE,
        ))
    }

    #[rstest::rstest]
    fn coalesce_two_paste_chunks_merges_into_one() {
        // Given an initial paste chunk and a following paste chunk.
        let pending = [paste(" world")];

        // When coalescing.
        let (full, remaining) = coalesce_paste("hello".to_owned(), &pending);

        // Then the two chunks are concatenated.
        assert_eq!(full, "hello world");
        // And no non-paste event remains.
        assert_eq!(remaining, []);
    }

    #[rstest::rstest]
    fn coalesce_many_paste_chunks_preserve_order() {
        // Given an initial chunk plus four more, in order.
        let pending = [paste("b"), paste("c"), paste("d"), paste("e")];

        // When coalescing.
        let (full, remaining) = coalesce_paste("a".to_owned(), &pending);

        // Then all chunks merge in their original order.
        assert_eq!(full, "abcde");
        assert_eq!(remaining, []);
    }

    #[rstest::rstest]
    fn coalesce_stops_at_first_non_paste_event() {
        // Given a paste chunk, a key event, and another paste chunk.
        let key = key_event();
        let pending = [paste("tail"), key.clone(), paste("after")];

        // When coalescing.
        let (full, remaining) = coalesce_paste("head".to_owned(), &pending);

        // Then only the leading paste run merges.
        assert_eq!(full, "headtail");
        // And the key event is the head of the remaining tail (the
        // trailing paste stays after it, unmerged).
        assert_eq!(remaining.len(), 2);
        assert_eq!(remaining[0], key);
    }

    #[rstest::rstest]
    fn coalesce_empty_chunk_is_harmless() {
        // Given an initial empty paste chunk followed by a non-empty one.
        let pending = [paste(""), paste("data")];

        // When coalescing.
        let (full, remaining) = coalesce_paste(String::new(), &pending);

        // Then the empty chunks contribute nothing and the data merges in.
        assert_eq!(full, "data");
        assert_eq!(remaining, []);
    }

    /// A terminal event source a test scripts.
    ///
    /// Records every timeout the loop asked for, hands back queued events in
    /// order, and reports a timeout once the queue is empty. The loop is
    /// synchronous, so the source is also where a test ends it: after
    /// `stop_after` polls it sets the stop flag itself, and the loop returns
    /// on that pass rather than spinning forever on an empty queue.
    struct ScriptedSource {
        /// Events handed back one per `poll` that returns `true`.
        queue: std::collections::VecDeque<Event>,
        /// Every timeout the loop passed to `poll`, in order.
        timeouts: Arc<std::sync::Mutex<Vec<Duration>>>,
        /// After this many polls, set the stop flag so the loop ends.
        stop_after: u32,
        /// The flag to set when `stop_after` polls have happened.
        stop: Arc<AtomicBool>,
        /// How many polls have happened so far.
        polls: u32,
    }

    impl ScriptedSource {
        /// A source with `events` queued, ending the loop after `stop_after`
        /// polls by setting `stop`.
        fn new(
            events: impl IntoIterator<Item = Event>,
            stop_after: u32,
            stop: Arc<AtomicBool>,
            timeouts: Arc<std::sync::Mutex<Vec<Duration>>>,
        ) -> Self {
            Self {
                queue: events.into_iter().collect(),
                timeouts,
                stop_after,
                stop,
                polls: 0,
            }
        }

        /// The timeouts the loop asked for.
        fn asked(timeouts: &std::sync::Mutex<Vec<Duration>>) -> Vec<Duration> {
            timeouts
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone()
        }
    }

    impl PollSource for ScriptedSource {
        fn poll(&mut self, timeout: Duration) -> std::io::Result<bool> {
            // Recovering rather than unwrapping: this returns `Result`, and
            // a poisoned log is a test's own earlier failure, already told.
            self.timeouts
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(timeout);
            self.polls += 1;
            if self.polls >= self.stop_after {
                self.stop.store(true, Ordering::Release);
            }
            Ok(self.queue.pop_front().is_some_and(|evt| {
                self.queue.push_front(evt);
                true
            }))
        }

        fn read(&mut self) -> std::io::Result<Event> {
            self.queue
                .pop_front()
                .ok_or_else(|| std::io::Error::other("no event to read"))
        }
    }

    /// A loop test's fixed parts: a channel, an idle `State`, a stop flag,
    /// the TUI's ring targets with no ring pending, and a timeouts log.
    struct LoopRig {
        handler: MsgHandler,
        state: State,
        stop: Arc<AtomicBool>,
        targets: Vec<jinn_slices::redraw::Target>,
        timeouts: Arc<std::sync::Mutex<Vec<Duration>>>,
    }

    impl LoopRig {
        /// A rig over an idle `State` with the ring log taken for its targets.
        fn idle() -> Self {
            let state = State::new(jinn_kernel::AppState::default());
            let targets = jinn_slices::redraw::tui_targets(state.id()).to_vec();
            let _ = jinn_slices::redraw::take_rings(&targets);
            Self {
                handler: MsgHandler::new(),
                state,
                stop: Arc::new(AtomicBool::new(false)),
                targets,
                timeouts: Arc::new(std::sync::Mutex::new(Vec::new())),
            }
        }

        /// Runs the loop over `source` on this rig's thread, to completion.
        fn run(&self, source: &mut dyn PollSource) -> u64 {
            poll_loop(
                &self.handler.sender(),
                &self.state,
                &self.stop,
                source,
                &self.targets,
            )
        }
    }

    /// A pointer-motion event is dropped before it reaches the channel.
    ///
    /// Driven through the real poll loop over a scripted source, so what the
    /// channel holds afterwards is exactly what the loop forwarded.
    #[rstest::rstest]
    fn pointer_motion_is_not_forwarded() {
        // Given a poll loop fed one pointer-motion event.
        let rig = LoopRig::idle();
        let mut source = ScriptedSource::new(
            [mouse_event(crossterm::event::MouseEventKind::Moved)],
            2,
            Arc::clone(&rig.stop),
            Arc::clone(&rig.timeouts),
        );

        // When the loop runs to its stop.
        rig.run(&mut source);

        // Then nothing was forwarded and no frame was asked for.
        assert!(
            rig.handler.try_recv().is_none(),
            "pointer motion must not cross the channel"
        );
    }

    /// A scroll event still crosses the channel, so dropping motion did not
    /// take the rest of the mouse with it.
    #[rstest::rstest]
    fn scroll_is_forwarded() {
        // Given a poll loop fed one scroll-down event.
        let rig = LoopRig::idle();
        let scroll = mouse_event(crossterm::event::MouseEventKind::ScrollDown);
        let mut source = ScriptedSource::new(
            [scroll.clone()],
            2,
            Arc::clone(&rig.stop),
            Arc::clone(&rig.timeouts),
        );

        // When the loop runs to its stop.
        rig.run(&mut source);

        // Then the scroll event was forwarded as input.
        assert!(
            matches!(rig.handler.try_recv(), Some(Msg::Input(evt)) if evt == scroll),
            "a scroll must cross the channel as input"
        );
    }

    /// Pointer motion that trails a paste is dropped too, while the key
    /// after it still arrives.
    #[rstest::rstest]
    fn pointer_motion_trailing_a_paste_is_not_forwarded() {
        // Given a poll loop fed a paste, then pointer motion, then a key.
        let rig = LoopRig::idle();
        let mut source = ScriptedSource::new(
            [
                paste("hello"),
                mouse_event(crossterm::event::MouseEventKind::Moved),
                key_event(),
            ],
            4,
            Arc::clone(&rig.stop),
            Arc::clone(&rig.timeouts),
        );

        // When the loop runs to its stop.
        rig.run(&mut source);

        // Then the paste and the key were forwarded and the motion was not.
        let forwarded = [
            rig.handler.try_recv(),
            rig.handler.try_recv(),
            rig.handler.try_recv(),
        ];
        assert!(
            matches!(
                &forwarded,
                [
                    Some(Msg::Input(Event::Paste(text))),
                    Some(Msg::Input(Event::Key(_))),
                    None
                ] if text == "hello"
            ),
            "only the paste and the key may cross the channel: {forwarded:?}"
        );
    }

    /// A keystroke is forwarded the moment the poll returns it, with no ring
    /// pending and no frame owed — the case an idle jinn used to drop.
    #[rstest::rstest]
    fn a_key_from_an_idle_loop_is_forwarded_without_a_frame() {
        // Given an idle loop with nothing owed and one key queued.
        let rig = LoopRig::idle();
        let key = key_event();
        let mut source = ScriptedSource::new(
            [key.clone()],
            2,
            Arc::clone(&rig.stop),
            Arc::clone(&rig.timeouts),
        );

        // When the loop runs to its stop.
        let frames = rig.run(&mut source);

        // Then the key crossed the channel as input, and nothing else did.
        assert_eq!(frames, 0, "an idle loop owes no frame for a key");
        assert!(
            matches!(rig.handler.try_recv(), Some(Msg::Input(evt)) if evt == key),
            "the key must cross the channel as input"
        );
        assert!(rig.handler.try_recv().is_none(), "nothing else may follow");
    }

    /// A paste is forwarded the moment the poll returns it, coalesced, with
    /// no ring pending and no frame owed.
    #[rstest::rstest]
    fn a_paste_from_an_idle_loop_is_forwarded_as_one_message() {
        // Given an idle loop with nothing owed and a paste in two chunks.
        let rig = LoopRig::idle();
        let mut source = ScriptedSource::new(
            [paste("hello "), paste("world")],
            3,
            Arc::clone(&rig.stop),
            Arc::clone(&rig.timeouts),
        );

        // When the loop runs to its stop.
        let frames = rig.run(&mut source);

        // Then one coalesced paste crossed the channel, and nothing else.
        assert_eq!(frames, 0, "an idle loop owes no frame for a paste");
        let forwarded = [rig.handler.try_recv(), rig.handler.try_recv()];
        assert!(
            matches!(
                &forwarded,
                [Some(Msg::Input(Event::Paste(text))), None] if text == "hello world"
            ),
            "the chunks must arrive as one paste and nothing else: {forwarded:?}"
        );
    }

    /// The poll loop parked on an idle state sends nothing, however many
    /// times it wakes.
    ///
    /// Woken eight times — two seconds at the cap — with no input, no ring
    /// and no spinner, it must send no frame: the whole point of the
    /// event-driven loop, and the bound the blocking poll may not regress.
    #[rstest::rstest]
    fn an_idle_poll_loop_sends_no_frames() {
        // Given a loop over an idle state with an empty ring log.
        let rig = LoopRig::idle();
        let mut source =
            ScriptedSource::new([], 8, Arc::clone(&rig.stop), Arc::clone(&rig.timeouts));

        // When the loop wakes eight times with nothing to wake it.
        let frames = rig.run(&mut source);

        // Then no frame was sent, and the channel holds nothing at all.
        assert_eq!(frames, 0, "an idle poll loop must send nothing");
        assert!(rig.handler.try_recv().is_none());
    }

    /// An idle loop blocks for the cap and no longer, so a background write
    /// is noticed within one.
    #[rstest::rstest]
    fn an_idle_poll_blocks_for_the_cap() {
        // Given a loop over an idle state with an empty ring log.
        let rig = LoopRig::idle();
        let mut source =
            ScriptedSource::new([], 3, Arc::clone(&rig.stop), Arc::clone(&rig.timeouts));

        // When the loop wakes three times with nothing to wake it.
        rig.run(&mut source);

        // Then every poll it asked for was exactly the cap.
        let asked = ScriptedSource::asked(&rig.timeouts);
        assert!(
            !asked.is_empty() && asked.iter().all(|t| *t == IDLE_POLL_CAP),
            "an idle poll must block for the cap: {asked:?}"
        );
    }

    /// A source that marks a ring from inside chosen polls: a write landing
    /// while the loop is blocked on the terminal, which is the only way a
    /// background write can arrive.
    struct RingingSource {
        /// The scripted source this wraps.
        inner: ScriptedSource,
        /// The `State` the ring names.
        target: jinn_slices::redraw::StateId,
        /// The poll numbers (1-based) that mark a ring.
        rings_on: Vec<u32>,
        /// How many polls have happened so far.
        polls: u32,
    }

    impl RingingSource {
        /// A source that marks one ring inside its first poll.
        fn once(inner: ScriptedSource, target: jinn_slices::redraw::StateId) -> Self {
            Self::on_polls(inner, target, &[1])
        }

        /// A source that marks a ring inside each of `polls` (1-based).
        fn on_polls(
            inner: ScriptedSource,
            target: jinn_slices::redraw::StateId,
            polls: &[u32],
        ) -> Self {
            Self {
                inner,
                target,
                rings_on: polls.to_vec(),
                polls: 0,
            }
        }
    }

    impl PollSource for RingingSource {
        fn poll(&mut self, timeout: Duration) -> std::io::Result<bool> {
            let ready = self.inner.poll(timeout)?;
            self.polls += 1;
            if self.rings_on.contains(&self.polls) {
                jinn_slices::redraw::mark_dirty_from(jinn_slices::redraw::Target::State(
                    self.target,
                ));
            }
            Ok(ready)
        }

        fn read(&mut self) -> std::io::Result<Event> {
            self.inner.read()
        }
    }

    /// A ring that lands while the loop is blocked sends exactly one frame
    /// when the poll next returns — the lag the cap exists to bound.
    #[rstest::rstest]
    fn a_ring_landing_while_blocked_sends_one_frame() {
        // Given an idle loop whose source marks a ring inside its first poll.
        let rig = LoopRig::idle();
        let mut source = RingingSource::once(
            ScriptedSource::new([], 3, Arc::clone(&rig.stop), Arc::clone(&rig.timeouts)),
            rig.state.id(),
        );

        // When the loop runs to its stop: the ring lands in poll one, is
        // read on pass two, and pass three finds it spent.
        let frames = rig.run(&mut source);

        // Then exactly one frame was sent for the one ring.
        assert_eq!(frames, 1, "one ring is one frame");
        assert_eq!(rig.handler.drain_count(), 1, "one Redraw crosses");
    }

    /// A spinner on screen drives one frame per slot without any ring.
    ///
    /// The schedule is wall-clock, so this source waits out each timeout it
    /// is asked for, as the real terminal poll does: four slots of real
    /// time, and the frames that went out across them are counted.
    #[rstest::rstest]
    fn a_spinner_drives_a_frame_per_slot() {
        // Given a loop over a state whose session is working.
        let rig = LoopRig::idle();
        rig.state.write().active_session_mut().rewind_for_retry();
        let _ = jinn_slices::redraw::take_rings(&rig.targets);

        // When the loop runs for four real slots.
        let started = Instant::now();
        let mut source = SleepingSource {
            stop_after: 4,
            stop: Arc::clone(&rig.stop),
            polls: 0,
        };
        let frames = rig.run(&mut source);
        let elapsed = started.elapsed();

        // Then at least one frame went out per slot that passed, and no more
        // than one per pass — the first goes out at once, before any sleep.
        let slots = (elapsed.as_millis() / jinn_slices::redraw::DRAW_SLOT.as_millis()) as u64;
        assert!(
            frames >= slots,
            "a spinner must draw once per slot: {frames} frames in {elapsed:?}"
        );
        assert!(frames <= 5, "a spinner must not outpace the slot: {frames}");
    }

    /// A source that sleeps out every timeout it is asked for, as the real
    /// terminal poll does, and stops the loop after `stop_after` polls.
    struct SleepingSource {
        /// After this many polls, set the stop flag so the loop ends.
        stop_after: u32,
        /// The flag to set when `stop_after` polls have happened.
        stop: Arc<AtomicBool>,
        /// How many polls have happened so far.
        polls: u32,
    }

    impl PollSource for SleepingSource {
        fn poll(&mut self, timeout: Duration) -> std::io::Result<bool> {
            self.polls += 1;
            if self.polls > self.stop_after {
                self.stop.store(true, Ordering::Release);
                return Ok(false);
            }
            std::thread::sleep(timeout);
            Ok(false)
        }

        fn read(&mut self) -> std::io::Result<Event> {
            Err(std::io::Error::other("nothing to read"))
        }
    }

    /// A write that lands inside a draw slot is held and drawn at the slot's
    /// end, with no further wake: the poll asks to be woken exactly then.
    ///
    /// This is the one case where the blocking poll, not a ring, is what
    /// makes the frame happen — nothing else will wake the thread — so the
    /// timeout it asked for is what the test checks.
    #[rstest::rstest]
    fn a_write_inside_a_slot_is_held_until_the_slot_ends() {
        // Given a loop that sends a frame for a first ring, then takes a
        // second ring at once — inside the frame's slot, as a burst would.
        let rig = LoopRig::idle();
        let mut source = RingingSource::on_polls(
            ScriptedSource::new([], 4, Arc::clone(&rig.stop), Arc::clone(&rig.timeouts)),
            rig.state.id(),
            &[1, 2],
        );

        // When the loop runs: frame on pass two, second ring taken on pass
        // three inside the slot, debt held.
        rig.run(&mut source);

        // Then the poll after the held write asked for the slot's end, not
        // the cap, so the held frame is not a quarter second late.
        let after_held = ScriptedSource::asked(&rig.timeouts)[2];
        assert!(
            after_held <= jinn_slices::redraw::DRAW_SLOT && after_held != Duration::ZERO,
            "the poll after a held write must wait for the slot, not the cap: {after_held:?}"
        );
    }

    /// `stop` ends the loop at the next poll return, so within one cap.
    #[rstest::rstest]
    fn stop_ends_the_loop_at_the_next_poll() {
        // Given a loop over an idle state that is told to stop on its
        // second poll.
        let rig = LoopRig::idle();
        let mut source =
            ScriptedSource::new([], 2, Arc::clone(&rig.stop), Arc::clone(&rig.timeouts));

        // When the loop runs to its stop.
        let frames = rig.run(&mut source);

        // Then it returned after exactly two polls, sending nothing.
        assert_eq!(frames, 0);
        assert_eq!(
            ScriptedSource::asked(&rig.timeouts).len(),
            2,
            "stop must end the loop at the poll that reads it"
        );
    }

    /// The production thread stops within one cap of `stop` being called.
    ///
    /// The real loop is inside a blocking terminal poll when `stop` is
    /// called, and that poll cannot be interrupted; this is the bound the
    /// cap exists to give. A real terminal is not needed: the thread polls
    /// a tty that never delivers, which is the worst case.
    #[rstest::rstest]
    fn the_event_thread_stops_within_one_cap() {
        // Given a started event thread with nothing to read.
        let handler = MsgHandler::new();
        let state = State::new(jinn_kernel::AppState::default());
        let mut guard = handler.start_event_thread(state);

        // When stopping it.
        let started = Instant::now();
        guard.stop();

        // Then it returned within one cap and a little slack.
        let elapsed = started.elapsed();
        assert!(
            elapsed <= IDLE_POLL_CAP + Duration::from_millis(150),
            "stop must return within one cap: {elapsed:?}"
        );
    }

    /// A poll error is not a hot loop: the loop sleeps before polling again.
    #[rstest::rstest]
    fn a_poll_error_costs_a_pause_not_a_spin() {
        // Given a source whose first poll errors, then stops the loop.
        struct ErroringSource {
            polls: u32,
            stop: Arc<AtomicBool>,
            slept: Arc<AtomicBool>,
        }
        impl PollSource for ErroringSource {
            fn poll(&mut self, _timeout: Duration) -> std::io::Result<bool> {
                self.polls += 1;
                if self.polls >= 2 {
                    self.stop.store(true, Ordering::Release);
                    self.slept.store(true, Ordering::Release);
                }
                Err(std::io::Error::other("the terminal is gone"))
            }
            fn read(&mut self) -> std::io::Result<Event> {
                Err(std::io::Error::other("nothing to read"))
            }
        }
        let rig = LoopRig::idle();
        let slept = Arc::new(AtomicBool::new(false));
        let mut source = ErroringSource {
            polls: 0,
            stop: Arc::clone(&rig.stop),
            slept: Arc::clone(&slept),
        };

        // When the loop runs over it.
        let started = Instant::now();

        // Then the two erroring polls took at least one pause between them.
        rig.run(&mut source);
        assert!(slept.load(Ordering::Acquire));
        assert!(
            started.elapsed() >= Duration::from_millis(50),
            "a poll error must pause before the next poll"
        );
    }

    #[rstest::rstest]
    fn coalesce_single_paste_with_no_pending_returns_full() {
        // Given an initial paste with no following events.
        // When coalescing.
        let (full, remaining) = coalesce_paste("only".to_owned(), &[]);

        // Then the initial text is returned unchanged with no remainder.
        assert_eq!(full, "only");
        assert_eq!(remaining, []);
    }

    #[rstest::rstest]
    fn coalesce_large_paste_is_byte_equal_to_chunk_sum() {
        // Given many paste chunks whose sizes vary.
        let chunk_sizes = [0, 1, 64, 1_024, 16_384, 1];
        let pending: Vec<Event> = chunk_sizes.iter().map(|&n| paste(&"x".repeat(n))).collect();
        let expected: String = chunk_sizes.iter().map(|&n| "x".repeat(n)).collect();

        // When coalescing.
        let (full, remaining) = coalesce_paste(String::new(), &pending);

        // Then the result is byte-for-byte equal to the concatenation.
        assert_eq!(full.len(), expected.len());
        assert_eq!(full, expected);
        assert_eq!(remaining, []);
    }
}
