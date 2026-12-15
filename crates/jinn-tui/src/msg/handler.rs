//! Message channel handler and background event thread.
//!
//! [`MsgHandler`] manages the kanal channel, providing synchronous receive
//! for the main loop and a dedicated OS thread that forwards crossterm
//! events and schedules redraws.
//!
//! The thread has no timer. It blocks on exactly three things — a terminal
//! event, a redraw ring (a state write or cell update somewhere), or
//! `stop` — and wakes for nothing else. A spinner on screen is the one
//! exception: while one turns, the thread sleeps one spinner interval at a
//! time, a one-shot re-armed each frame, never a loop. An idle jinn's poll
//! thread never wakes.
//!
//! It runs on its own current-thread tokio runtime so terminal input never
//! competes with the main runtime's work; crossterm's `EventStream` does its
//! own blocking on a thread of its own, so the two never contend.

use std::sync::Arc;
use std::time::Instant;

use crossterm::event::Event;
use derive_more::Debug;
use futures::{FutureExt, Stream, StreamExt};
use jinn_kernel::State;
use jinn_slices::redraw::DrawSchedule;
use kanal::Receiver;
use tokio::sync::Notify;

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
    /// [`EventThreadGuard::stop`] is called. It owns a current-thread tokio
    /// runtime, so terminal input is never starved by the main runtime's
    /// work.
    ///
    /// # Panics
    ///
    /// Panics if the OS thread cannot be spawned (e.g. resource exhaustion).
    #[expect(clippy::expect_used, reason = "thread spawn failure is fatal")]
    pub fn start_event_thread(&self, state: State) -> EventThreadGuard {
        let sender = self.sender();
        let stop = Arc::new(Notify::const_new());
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
    /// The bell that tells the thread to stop: rung, not polled.
    stop: Arc<Notify>,
}

impl EventThreadGuard {
    /// Signals the event thread to stop and waits for it to finish.
    ///
    /// Rung rather than polled: the thread blocks indefinitely between
    /// events, so a flag it sampled would need a timer to notice. A bell
    /// is one of the three things it is already waiting on.
    pub fn stop(&mut self) {
        self.stop.notify_waiters();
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

/// The kind of stream crossterm's terminal events arrive on: each item a
/// read result, so a read error is an event the loop sees and logs.
type EventItem = std::io::Result<Event>;

/// Non-blocking drain of every event the stream has ready *right now*.
///
/// Used to gather follow-on paste chunks (and any interleaved non-paste
/// event) into one batch so a paste action can be coalesced before it
/// crosses the message channel. Stops at the first `Pending` without
/// consuming it: the event the stream is still waiting for stays the
/// stream's to deliver.
fn drain_ready_events<S>(stream: &mut S) -> Vec<Event>
where
    S: Stream<Item = EventItem> + Unpin,
{
    let mut events = Vec::new();
    while let Some(Some(Ok(evt))) = stream.next().now_or_never() {
        events.push(evt);
    }
    events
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

/// Forwards a crossterm event read by the poll loop, coalescing pastes.
///
/// A `Paste` event triggers a non-blocking drain of any immediately-following
/// chunks; the merged text is emitted as a single [`Msg::Input(Event::Paste(_))`].
/// Any trailing non-paste event consumed by the drain is re-emitted in order.
/// Non-paste events forward unchanged, except pointer motion, which
/// [`is_pointer_motion`] drops.
fn forward_read_event<S>(sender: &MsgSender, stream: &mut S, evt: Event)
where
    S: Stream<Item = EventItem> + Unpin,
{
    if is_pointer_motion(&evt) {
        return;
    }

    let Event::Paste(initial) = evt else {
        sender.send(Msg::Input(evt));
        return;
    };

    let drained = drain_ready_events(stream);
    let (full, remaining) = coalesce_paste(initial, &drained);

    sender.send(Msg::Input(Event::Paste(full)));

    for trailing in remaining.iter().filter(|evt| !is_pointer_motion(evt)) {
        sender.send(Msg::Input(trailing.clone()));
    }
}

/// What woke the poll loop.
#[derive(Debug, PartialEq, Eq)]
enum Woken {
    /// A terminal event arrived; already forwarded.
    Input,
    /// A redraw ring landed for one of the TUI's targets, and this is how
    /// many `wait` took on the way out — the loop must spend them, since
    /// the log no longer holds them.
    Dirty(u64),
    /// A spinner's slot elapsed.
    Slot,
    /// `stop` was rung.
    Stop,
}

/// Runs the event poll loop on a dedicated OS thread.
///
/// There is no timer. The loop blocks on a `select!` over exactly four
/// futures — crossterm's `EventStream`, the redraw rings for this `State`
/// and the chrome, `stop`, and (only while a spinner turns on screen or a
/// frame is held for the slot's end) a one-shot sleep. Each wake asks
/// [`DrawSchedule::decide`] whether a frame is owed and sends a
/// [`Msg::Redraw`] only when it is. An idle jinn's poll thread never
/// wakes: the `select!` has no timer branch and nothing rings.
///
/// Runs on its own current-thread tokio runtime, so terminal input never
/// competes with the main runtime's work. crossterm's `EventStream` blocks
/// on a thread of its own and wakes the stream's waker, so the two never
/// contend for this thread.
#[expect(
    clippy::expect_used,
    reason = "a runtime that fails to build has no recovery on this thread"
)]
fn run_event_poll(sender: &MsgSender, state: &State, stop: &Notify) {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .expect("the poll thread's runtime builds");
    runtime.block_on(poll_loop(
        sender,
        state,
        stop,
        crossterm::event::EventStream::new(),
        &jinn_slices::redraw::tui_targets(state.id()),
    ));
}

/// The poll loop body: decide, then block, until `stop` rings.
///
/// Generic over the input stream so a test drives it with a stream that
/// never yields (or yields on the test's terms) — crossterm's own needs a
/// terminal. Returns the number of frames it sent, so a test can assert an
/// idle loop sent none.
async fn poll_loop<S>(
    sender: &MsgSender,
    state: &State,
    stop: &Notify,
    stream: S,
    targets: &[jinn_slices::redraw::Target],
) -> u64
where
    S: Stream<Item = EventItem> + Unpin,
{
    let mut stream = stream;
    let mut schedule = DrawSchedule::new();
    let mut frames = 0;
    let mut carried = 0;

    loop {
        let now = Instant::now();
        let animating = jinn_kernel::common::render_ctx::screen_is_animating(&state.read());
        // A mark that landed while the loop was awake sits in this loop's
        // ring log — the TUI's own `State` and the chrome — never elsewhere.
        // The rings `wait` took on its way out are spent here too: the log
        // no longer has them.
        let pending = (carried + jinn_slices::redraw::take_rings(targets)) > 0;
        carried = 0;

        if schedule.decide(now, pending, animating).redraws() {
            sender.send(Msg::Redraw);
            frames += 1;
        }

        let wake_at = schedule.next_wake(now, animating);
        match wait(sender, &mut stream, targets, stop, wake_at).await {
            Woken::Stop => return frames,
            Woken::Dirty(n) => carried = n,
            _ => {}
        }
    }
}

/// Blocks until one of the four wake sources fires, forwarding any input.
async fn wait<S>(
    sender: &MsgSender,
    stream: &mut S,
    targets: &[jinn_slices::redraw::Target],
    stop: &Notify,
    wake_at: Option<Instant>,
) -> Woken
where
    S: Stream<Item = EventItem> + Unpin,
{
    let rings = jinn_slices::redraw::wait_for_writes(targets);
    let stopped = stop.notified();
    let input = stream.next();
    tokio::pin!(rings, stopped, input);

    // Built per call, and pending forever when nothing is armed, so an
    // idle jinn has no timer at all — and a sleep that lost a prior
    // `select!` is never reused.
    let sleep = async {
        match wake_at {
            Some(at) => tokio::time::sleep_until(tokio::time::Instant::from_std(at)).await,
            None => std::future::pending().await,
        }
    };
    tokio::pin!(sleep);

    tokio::select! {
        biased;
        () = &mut stopped => Woken::Stop,
        result = &mut input => {
            match result {
                Some(Ok(evt)) => {
                    forward_read_event(sender, stream, evt);
                    Woken::Input
                }
                Some(Err(e)) => {
                    tracing::error!(err = ?e, "crossterm event read error");
                    Woken::Input
                }
                None => Woken::Stop,
            }
        }
        n = &mut rings => Woken::Dirty(n),
        () = &mut sleep => Woken::Slot,
    }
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

    /// A pointer-motion event is dropped before it reaches the channel.
    ///
    /// Driven through the real poll loop over a finite stream, so the loop
    /// ends on its own when the input is exhausted; what the channel holds
    /// afterwards is exactly what the loop forwarded.
    #[rstest::rstest]
    #[tokio::test]
    async fn pointer_motion_is_not_forwarded() {
        // Given a poll loop fed one pointer-motion event.
        let handler = MsgHandler::new();
        let sender = handler.sender();
        let state = State::new(jinn_kernel::AppState::default());
        let stop = Notify::const_new();
        let targets = [jinn_slices::redraw::Target::State(state.id())];
        let _ = jinn_slices::redraw::take_rings(&targets);
        let motion = mouse_event(crossterm::event::MouseEventKind::Moved);

        // When the loop runs to the end of its input.
        poll_loop(
            &sender,
            &state,
            &stop,
            futures::stream::iter([Ok(motion)]),
            &targets,
        )
        .await;

        // Then nothing was forwarded and no frame was asked for.
        assert!(
            handler.try_recv().is_none(),
            "pointer motion must not cross the channel"
        );
    }

    /// A scroll event still crosses the channel, so dropping motion did not
    /// take the rest of the mouse with it.
    #[rstest::rstest]
    #[tokio::test]
    async fn scroll_is_forwarded() {
        // Given a poll loop fed one scroll-down event.
        let handler = MsgHandler::new();
        let sender = handler.sender();
        let state = State::new(jinn_kernel::AppState::default());
        let stop = Notify::const_new();
        let targets = [jinn_slices::redraw::Target::State(state.id())];
        let _ = jinn_slices::redraw::take_rings(&targets);
        let scroll = mouse_event(crossterm::event::MouseEventKind::ScrollDown);

        // When the loop runs to the end of its input.
        poll_loop(
            &sender,
            &state,
            &stop,
            futures::stream::iter([Ok(scroll.clone())]),
            &targets,
        )
        .await;

        // Then the scroll event was forwarded as input.
        assert!(
            matches!(handler.try_recv(), Some(Msg::Input(evt)) if evt == scroll),
            "a scroll must cross the channel as input"
        );
    }

    /// Pointer motion that trails a paste is dropped too, while the key
    /// after it still arrives.
    #[rstest::rstest]
    #[tokio::test]
    async fn pointer_motion_trailing_a_paste_is_not_forwarded() {
        // Given a poll loop fed a paste, then pointer motion, then a key.
        let handler = MsgHandler::new();
        let sender = handler.sender();
        let state = State::new(jinn_kernel::AppState::default());
        let stop = Notify::const_new();
        let targets = [jinn_slices::redraw::Target::State(state.id())];
        let _ = jinn_slices::redraw::take_rings(&targets);
        let events = [
            Ok(paste("hello")),
            Ok(mouse_event(crossterm::event::MouseEventKind::Moved)),
            Ok(key_event()),
        ];

        // When the loop runs to the end of its input.
        poll_loop(
            &sender,
            &state,
            &stop,
            futures::stream::iter(events),
            &targets,
        )
        .await;

        // Then the paste and the key were forwarded and the motion was not.
        let forwarded = [handler.try_recv(), handler.try_recv(), handler.try_recv()];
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

    /// The poll loop parked on an idle state sends nothing and never
    /// wakes on its own.
    ///
    /// The loop's own source of time is gone: with no input, no ring and no
    /// spinner there is no timer to fire. Driven for a few draw slots, it
    /// must send no frame — the whole point of the task. The loop is
    /// cancelled rather than stopped so the test need not touch crossterm's
    /// stream; what matters is that nothing arrived.
    #[rstest::rstest]
    #[tokio::test]
    async fn an_idle_poll_loop_sends_no_frames() {
        // Given a channel, an idle state, and an un-rung stop.
        let handler = MsgHandler::new();
        let sender = handler.sender();
        let state = State::new(jinn_kernel::AppState::default());
        let stop = Notify::const_new();
        let _ = jinn_slices::redraw::take_rings(&jinn_slices::redraw::tui_targets(state.id()));

        // When the loop runs for several slots with nothing to wake it.
        let loop_task = tokio::spawn(async move {
            let targets = [jinn_slices::redraw::Target::State(state.id())];
            poll_loop(&sender, &state, &stop, futures::stream::pending(), &targets).await
        });
        tokio::time::sleep(jinn_slices::redraw::DRAW_SLOT * 4).await;
        loop_task.abort();

        // Then no frame was sent.
        assert!(
            handler.try_recv().is_none(),
            "an idle poll loop must send nothing"
        );
    }

    /// A ring wakes the loop and sends exactly one frame.
    #[rstest::rstest]
    #[tokio::test]
    async fn a_ring_wakes_the_loop_and_sends_one_frame() {
        // Given a parked loop.
        let handler = MsgHandler::new();
        let sender = handler.sender();
        let state = State::new(jinn_kernel::AppState::default());
        let state_for_task = state.clone();
        let stop = Notify::const_new();
        let _ = jinn_slices::redraw::take_rings(&jinn_slices::redraw::tui_targets(state.id()));
        let loop_task = tokio::spawn(async move {
            let targets = [jinn_slices::redraw::Target::State(state_for_task.id())];
            poll_loop(
                &sender,
                &state_for_task,
                &stop,
                futures::stream::pending(),
                &targets,
            )
            .await
        });
        tokio::time::sleep(jinn_slices::redraw::DRAW_SLOT).await;

        // When a state write lands — one ring, through the real path.
        drop(state.write());

        // Then a frame arrives within a slot, and only one.
        let arrived = tokio::time::timeout(jinn_slices::redraw::DRAW_SLOT, async {
            while handler.try_recv().is_none() {
                tokio::time::sleep(std::time::Duration::from_millis(2)).await;
            }
        })
        .await;
        assert!(arrived.is_ok(), "a ring must wake the loop within a slot");
        tokio::time::sleep(jinn_slices::redraw::DRAW_SLOT * 2).await;
        loop_task.abort();
        assert!(handler.try_recv().is_none(), "one ring must be one frame");
    }

    /// `stop` ends the loop at once, with nothing else pending.
    #[rstest::rstest]
    #[tokio::test]
    async fn stop_ends_the_loop_at_once() {
        // Given a parked loop.
        let handler = MsgHandler::new();
        let sender = handler.sender();
        let state = State::new(jinn_kernel::AppState::default());
        let stop = Arc::new(Notify::const_new());
        let stop_for_task = Arc::clone(&stop);
        let loop_task = tokio::spawn(async move {
            let targets = [jinn_slices::redraw::Target::State(state.id())];
            poll_loop(
                &sender,
                &state,
                &stop_for_task,
                futures::stream::pending(),
                &targets,
            )
            .await
        });
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;

        // When stop is rung.
        stop.notify_waiters();

        // Then the loop returns within the stop budget.
        let joined = tokio::time::timeout(std::time::Duration::from_millis(100), loop_task).await;
        assert!(joined.is_ok(), "stop must end the loop within 100ms");
    }

    /// A spinner on screen drives one frame per slot without any ring.
    #[rstest::rstest]
    #[tokio::test]
    async fn a_spinner_drives_a_frame_per_slot() {
        // Given a loop over a state whose session is working.
        let handler = MsgHandler::new();
        let sender = handler.sender();
        let state = State::new(jinn_kernel::AppState::default());
        state.write().active_session_mut().rewind_for_retry();
        let stop = Notify::const_new();
        let loop_task = tokio::spawn(async move {
            let targets = [jinn_slices::redraw::Target::State(state.id())];
            poll_loop(&sender, &state, &stop, futures::stream::pending(), &targets).await
        });

        // When three slots pass.
        tokio::time::sleep(jinn_slices::redraw::DRAW_SLOT * 3).await;
        loop_task.abort();

        // Then frames arrived — at least two, and no more than one per
        // slot plus the first, which goes out at once.
        let frames = handler.drain_count();
        assert!(
            (2..=4).contains(&frames),
            "a spinner must draw once per slot: {frames} frames in three slots"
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
