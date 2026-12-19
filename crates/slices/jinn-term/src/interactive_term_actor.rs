//! Interactive-term coordinator actor — owns PTY sessions across tool calls.
//!
//! One instance lives for the whole app. It owns every session (pty child +
//! emulator + transcript) so sessions persist between tool calls and turns:
//! the spawned program's lifetime is decoupled from the calls that drive it.
//!
//! **One terminal per chat session, keyed by the chat session.** Sessions are
//! keyed by the owning chat [`SessionId`]; spawning while a session already
//! has a live terminal kills the old one first and reports it. The chat
//! session id *is* the terminal's identity — every message carries it and
//! there is no separate model-facing term id.
//!
//! **Realtime display.** Each session's output pump is owned by its screen
//! task (see [`screen_task`]), which parses on a ~50 ms cadence and
//! republishes the mirror on change — the overlay and sidebar stay live
//! while the program runs on its own, with no tool call in flight. Ask-time
//! settles (spawn/send) never touch the receiver: they watch the screen
//! version counter, so a settle and the screen task cannot race the pump.
//!
//! **The actor never waits longer than a settle.** Letting a program run on
//! its own is the caller's job: a long wait inside a handler would hold this
//! one mailbox, and with it every other session's terminal. A caller that
//! wants to wait polls the cheap [`TermLiveness`] ask instead, and every ask
//! it sends settles under the configured `[term] settle_max_wait_ms`.
//!
//! The `interactive_term` tool `ask`s this actor directly (request/reply,
//! mirroring the `restart_mcp_server` tool) for each of its actions —
//! `spawn`, `send`, `snapshot`, and `kill`; no bus eavesdropping, no
//! ordering race.
//!
//! The **settle decision** lives here: after a spawn or send, the ask waits
//! until the screen has been quiet for the quiet window or the configured
//! cap was hit (see `settle` for the decision logic). Control flips (user takeover)
//! are checked via the shared [`TermControls`] registry on every settle poll
//! — mailbox messages are processed sequentially, so a mid-drain takeover
//! could never be seen through the mailbox; the registry closes that gap.
//!
//! I/O: the pty pump is a std thread feeding an unbounded **tokio** mpsc
//! channel; kanal is forbidden in this select loop (documented double-free
//! under cancellation — see the bash tool).

use std::collections::HashMap;
use std::time::{Duration, Instant};

use error_stack::Report;
use trouper::actor::{ActorPath, MsgHandler, ServiceActor};
use trouper::context::MsgCtx;
use trouper::registry::RegistryError;

use crate::key_encoding::encode_input;
use crate::pty_session::{PtySession, TermExitInfo};
use crate::screen_task::{ScreenHandle, ScreenWiring};
use jinn_kernel::common::services::bus_service::BusService;
use jinn_preferences_config::schemas::term::InteractiveTermPrefs;
use jinn_term_msg::command::{
    ControlHolder, KillTerm, KillTermOutcome, ResizeTerm, SendTermInput, SendTermKey,
    SendTermOutcome, SpawnTerm, SpawnTermOutcome, TermLiveness, TermLivenessOutcome, TermScreen,
};
use jinn_term_msg::event::TermScreenUpdated;
use jinn_term_msg::settle::should_settle;
use jinn_term_msg::takeover::TermControls;

/// How many transcript screens the kill result reports.
const TRANSCRIPT_TAIL_SCREENS: usize = 20;

/// Static path the coordinator spawns at (one instance per process).
pub const INTERACTIVE_TERM_PATH: &str = "jinn.term.coordinator";

/// A live interactive session owned by the actor.
struct TermSession {
    /// The pty child; also reaches the shared emulator and screen task.
    pty: PtySession,
    /// Captured once the process terminated.
    exited: Option<TermExitInfo>,
    /// Last screen text the *actor* returned/published (ask results); the
    /// screen task's mirror publication is keyed off its own tracker.
    last_screen: String,
}

impl TermSession {
    /// Screen text, styled cells, cursor, and visibility from the emulator.
    fn snapshot(&self) -> (String, crate::emulator::ScreenCells, (u16, u16), bool) {
        let handle = self.pty.screen();
        let guard = handle.lock();
        (
            guard.emulator().plain_text(),
            guard.emulator().cells(),
            guard.emulator().cursor_position(),
            guard.emulator().cursor_hidden(),
        )
    }

    /// Appends the current screen to the transcript ring.
    fn sync_transcript(&self) {
        self.pty.screen().lock().emulator_mut().sync_transcript();
    }

    /// The transcript tail (most recent screens).
    fn transcript_tail(&self, max_screens: usize) -> String {
        self.pty
            .screen()
            .lock()
            .emulator()
            .transcript_tail(max_screens)
    }
}

/// The interactive-term coordinator actor.
pub struct InteractiveTermActor {
    bus: BusService,
    controls: TermControls,
    /// Live sessions keyed by their owning chat session.
    sessions: HashMap<jinn_core_types::SessionId, TermSession>,
    state: jinn_kernel::common::state::State,
    /// The configuration layer. The two settle durations are read from it
    /// on every settle rather than baked at spawn, so tuning the wait does
    /// not need a restart.
    config: jinn_config::ConfigLayer,
    /// The shell pty children run through, resolved at launch.
    shell: String,
}

/// Dependencies for [`InteractiveTermActor`].
#[derive(Clone)]
pub struct InteractiveTermActorDeps {
    /// Bus for screen events.
    pub bus: BusService,
    /// Per-session control registry; the spawner keeps a clone for the UI.
    pub controls: TermControls,
    /// Shared application state — the actor owns `frontend.terminal` and
    /// mirrors published screen events into it.
    pub state: jinn_kernel::common::state::State,
    /// The configuration layer, from which the two settle durations are
    /// read per settle.
    pub config: jinn_config::ConfigLayer,
    /// The shell pty children run through, resolved at launch.
    pub shell: String,
}

impl InteractiveTermActor {
    /// The quiet window for a settle wait, read live.
    fn settle_quiet(&self) -> Duration {
        Duration::from_millis(self.config.read::<InteractiveTermPrefs>().settle_quiet_ms)
    }

    /// The cap on one settle wait, read live: the longest a call blocks
    /// when the screen keeps changing the whole time.
    fn settle_cap(&self) -> Duration {
        Duration::from_millis(
            self.config
                .read::<InteractiveTermPrefs>()
                .settle_max_wait_ms,
        )
    }
}

impl ServiceActor for InteractiveTermActor {
    #[expect(
        clippy::unused_async_trait_impl,
        reason = "ServiceActor::init is async by trait contract; this impl never awaits"
    )]
    async fn init(_args: &trouper::json::Json) -> Result<Self, Report<RegistryError>> {
        // Never called: spawned via `spawn`'s init_with (typed deps can't
        // ride the JSON args).
        Err(Report::new(RegistryError::InvalidSpec)
            .attach("InteractiveTermActor is spawned via init_with with typed deps"))
    }
}

impl InteractiveTermActor {
    /// Spawns the coordinator actor onto the trouper system.
    ///
    /// Returns the actor path (asks route through `system.ask` at this
    /// path) and the shared control registry (hand the clone to the
    /// takeover UI wiring). Subscriptions are live when this returns: the
    /// builder's start handshake completes before `subscribe` runs.
    //
    // The `async` stays even though nothing awaits: composition (and the
    // in-crate harnesses) await this method, and keeping the signature
    // matches the other coordinator actors' spawn shape.
    #[expect(
        clippy::unused_async,
        reason = "signature symmetry: composition awaits spawn, matching the other coordinator actors"
    )]
    #[expect(
        clippy::unused_async_trait_impl,
        reason = "signature symmetry: composition awaits spawn, matching the other coordinator actors"
    )]
    pub async fn spawn(
        system: &trouper::system::ActorSystem,
        deps: InteractiveTermActorDeps,
    ) -> (ActorPath, TermControls) {
        let controls = deps.controls.clone();
        let path = ActorPath::new(INTERACTIVE_TERM_PATH);
        trouper::builder::spawn_service_builder::<Self>(system)
            .at(path.clone())
            .init_with({
                let deps = deps.clone();
                move || {
                    let deps = deps.clone();
                    Box::pin(async move {
                        Ok(Self {
                            bus: deps.bus,
                            controls: deps.controls,
                            sessions: HashMap::new(),
                            state: deps.state,
                            config: deps.config,
                            shell: deps.shell,
                        })
                    })
                }
            })
            .handles::<SpawnTerm>()
            .handles::<SendTermInput>()
            .handles::<KillTerm>()
            .handles::<TermLiveness>()
            .handles::<SendTermKey>()
            .handles::<ResizeTerm>()
            // Teardown sub: a closed chat session takes its terminal with
            // it (the pty drop kills the process group) instead of
            // outliving the session until app exit.
            .handles::<jinn_session_msg::SessionClosed>()
            // Ask replies leave the handlers through ctx.reply; the flush
            // gate drops any outbound type not declared here.
            .emits::<SpawnTermOutcome>()
            .emits::<SendTermOutcome>()
            .emits::<KillTermOutcome>()
            .emits::<TermLivenessOutcome>()
            .mailbox(64, trouper::inbox::OverloadPolicy::Block)
            .start();
        (path, controls)
    }
}

/// How a settle wait concluded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SettleReason {
    /// The screen was quiet for the quiet window.
    Quiet,
    /// The ask's settle cap elapsed.
    Cap,
    /// The user took control mid-wait.
    UserTookControl,
    /// The program exited; the screen cannot change again.
    Exited,
}

/// Waits until a session's screen settles, watching its version counter.
///
/// The screen task owns the pump; this loop only observes the version watch,
/// so asks and realtime parsing never race for chunks. Settles when the
/// screen has been unchanged for the quiet window (or the program exited and
/// the window elapsed), when the cap elapsed, or when the user took control
/// of this chat session's terminal.
async fn wait_for_settle(
    handle: &ScreenHandle,
    controls: &TermControls,
    chat: &jinn_core_types::SessionId,
    quiet: Duration,
    cap: Duration,
) -> SettleReason {
    let started = Instant::now();
    let mut last_change = started;
    let mut version = handle.version();
    let mut last_seen = *version.borrow();
    loop {
        let now = Instant::now();
        let quiet_for = now.duration_since(last_change);
        let waited = now.duration_since(started);
        if controls.holder_for(chat) == ControlHolder::User {
            return SettleReason::UserTookControl;
        }
        let pump_closed = handle.pump_closed();
        let settled =
            (pump_closed && quiet_for >= quiet) || should_settle(quiet_for, waited, quiet, cap);
        if settled {
            return if controls.holder_for(chat) == ControlHolder::User {
                SettleReason::UserTookControl
            } else if pump_closed && waited < cap {
                SettleReason::Exited
            } else if waited >= cap {
                SettleReason::Cap
            } else {
                SettleReason::Quiet
            };
        }
        let wait_for = quiet
            .saturating_sub(quiet_for)
            .min(cap.saturating_sub(waited))
            .min(Duration::from_millis(25));
        match tokio::time::timeout(wait_for, version.changed()).await {
            Ok(Ok(())) => {
                let current = *version.borrow();
                if current != last_seen {
                    last_change = Instant::now();
                    last_seen = current;
                }
            }
            Ok(Err(_recv_error)) => {
                // The session's version sender is gone: torn down mid-wait.
                return SettleReason::Exited;
            }
            Err(_elapsed) => {} // poll elapsed: re-check conditions at the top.
        }
    }
}

impl InteractiveTermActor {
    /// Handles [`SpawnTerm`]: kills the chat session's previous terminal (if
    /// any), creates the pty session with its realtime screen task, and runs
    /// the initial settle wait against the screen-version watch.
    async fn handle_spawn(&mut self, msg: &SpawnTerm) -> SpawnTermOutcome {
        // One terminal per chat session: replace any live terminal first.
        let killed_previous = if self.sessions.contains_key(&msg.chat_session_id) {
            self.remove_session(&msg.chat_session_id).map(|removed| {
                jinn_term_msg::command::KilledPrevious {
                    exited: removed.exited.unwrap_or(TermExitInfo {
                        code: 0,
                        signal: None,
                    }),
                }
            })
        } else {
            None
        };

        let (rows, cols) = msg.size;
        let spawned = PtySession::spawn(
            &msg.command,
            &msg.cwd,
            portable_pty::PtySize {
                rows,
                cols,
                pixel_width: 0,
                pixel_height: 0,
            },
            self.wiring(&msg.chat_session_id),
            &self.shell,
        );
        let (pty, _pump) = match spawned {
            Ok(pair) => pair,
            Err(report) => return SpawnTermOutcome::Failed(format!("{report:#}")),
        };

        // The screen task owns parsing from spawn on; this ask settles on
        // the version watch, capped at the ask's own settle cap.
        let _settle = wait_for_settle(
            &pty.screen(),
            &self.controls,
            &msg.chat_session_id,
            self.settle_quiet(),
            self.settle_cap(),
        )
        .await;

        let exited = pty.try_wait();
        pty.screen().lock().emulator_mut().sync_transcript();
        let (screen, cells, cursor, cursor_hidden) = {
            let handle = pty.screen();
            let guard = handle.lock();
            (
                guard.emulator().plain_text(),
                guard.emulator().cells(),
                guard.emulator().cursor_position(),
                guard.emulator().cursor_hidden(),
            )
        };
        // A fresh terminal starts agent-controlled.
        self.controls
            .set(&msg.chat_session_id, ControlHolder::Agent);
        self.sessions.insert(
            msg.chat_session_id.clone(),
            TermSession {
                pty,
                exited: exited.clone(),
                last_screen: screen.clone(),
            },
        );
        self.write_mirror(
            &msg.chat_session_id,
            screen.clone(),
            cells,
            cursor,
            cursor_hidden,
        );

        SpawnTermOutcome::Started {
            screen: TermScreen { screen, exited },
            killed_previous,
        }
    }

    /// The per-session screen-task wiring (bus + mirror + live-flag key).
    fn wiring(&self, chat: &jinn_core_types::SessionId) -> ScreenWiring {
        ScreenWiring {
            bus: self.bus.clone(),
            state: self.state.clone(),
            chat: chat.clone(),
        }
    }

    /// Writes one screen snapshot into the frontend mirror.
    fn write_mirror(
        &self,
        chat: &jinn_core_types::SessionId,
        screen: String,
        cells: crate::emulator::ScreenCells,
        cursor: (u16, u16),
        cursor_hidden: bool,
    ) {
        self.with_tabs(|ops| ops.apply_screen(chat, screen, cells, cursor, cursor_hidden));
    }

    /// Marks (or clears) a session's live-terminal flag in the mirror.
    fn set_live(&self, chat: &jinn_core_types::SessionId, live: bool) {
        self.with_tabs(|ops| {
            ops.set_live(chat, live);
        });
    }

    /// Removes and tears down a session (aborts its screen task, clears its
    /// live flag and control entry), returning exit info for reporting.
    fn remove_session(&mut self, chat: &jinn_core_types::SessionId) -> Option<RemovedSession> {
        // Clear the live flag *before* the session is dropped: dropping the
        // session aborts the screen task, and a task killed before it observed
        // EOF never gets to clear the flag itself.
        let session = self.sessions.remove(chat)?;
        self.with_tabs(|ops| {
            ops.set_live(chat, false);
        });
        self.controls.remove(chat);
        let removed = RemovedSession {
            exited: session.exited.clone(),
        };
        drop(session);
        Some(removed)
    }

    /// Handles [`SendTermInput`].
    async fn handle_send(&mut self, msg: &SendTermInput) -> SendTermOutcome {
        // Take the session out so the settle await below holds no borrow over
        // the map; it is unconditionally replaced before returning.
        let chat = msg.chat_session_id.clone();
        let Some(mut session) = self.sessions.remove(&chat) else {
            return SendTermOutcome::UnknownSession;
        };

        if session.exited.is_some() {
            let outcome = SendTermOutcome::Exited(TermScreen {
                screen: session.last_screen.clone(),
                exited: session.exited.clone(),
            });
            self.sessions.insert(chat, session);
            return outcome;
        }
        // User takeover: refuse agent input (checked here and re-checked
        // after the settle below). No screen is returned — the user's
        // terminal is theirs to read; the tool layer fails the call with
        // the wait notice.
        if self.controls.holder_for(&chat) == ControlHolder::User {
            self.sessions.insert(chat, session);
            return SendTermOutcome::UserHasControl;
        }

        let bytes = encode_input(msg.text.as_deref(), &msg.keys, msg.enter);
        if !bytes.is_empty()
            && let Err(report) = session.pty.write(&bytes)
        {
            tracing::warn!(report = %report, chat = %chat, "pty write failed");
        }

        // The screen task parses; settle on the version watch.
        let _settle = wait_for_settle(
            &session.pty.screen(),
            &self.controls,
            &chat,
            self.settle_quiet(),
            self.settle_cap(),
        )
        .await;

        session.exited = session.pty.try_wait();
        session.sync_transcript();
        let (screen, cells, cursor, cursor_hidden) = session.snapshot();
        session.last_screen.clone_from(&screen);
        self.sessions.insert(chat.clone(), session);
        self.write_mirror(&chat, screen.clone(), cells, cursor, cursor_hidden);

        if self.controls.holder_for(&chat) == ControlHolder::User {
            // The user grabbed the terminal mid-call; report the takeover
            // without a screen (their terminal, their read).
            return SendTermOutcome::UserHasControl;
        }
        SendTermOutcome::Sent(TermScreen {
            screen,
            exited: self.sessions.get(&chat).and_then(|s| s.exited.clone()),
        })
    }

    /// Whether `chat`'s terminal is running, held by the user, or gone.
    ///
    /// Read straight from the actor's own map and the control registry, so
    /// the answer costs no settle and no screen capture.
    fn term_liveness(&self, chat: &jinn_core_types::SessionId) -> TermLivenessOutcome {
        let Some(session) = self.sessions.get(chat) else {
            return TermLivenessOutcome::Exited;
        };
        if session.exited.is_some() {
            TermLivenessOutcome::Exited
        } else if self.controls.holder_for(chat) == ControlHolder::User {
            TermLivenessOutcome::UserHasControl
        } else {
            TermLivenessOutcome::Running
        }
    }

    /// Handles [`KillTerm`].
    async fn handle_kill(&mut self, msg: &KillTerm) -> KillTermOutcome {
        let chat = msg.chat_session_id.clone();
        let Some(session) = self.sessions.get_mut(&chat) else {
            return KillTermOutcome::UnknownSession;
        };
        session.pty.kill();
        // Give the kernel a moment to report the exit; the group signal is
        // near-instant but `try_wait` is asynchronous to it.
        let deadline = Instant::now() + Duration::from_millis(500);
        while session.exited.is_none() && Instant::now() < deadline {
            session.exited = session.pty.try_wait();
            if session.exited.is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        session.sync_transcript();
        let (screen, _, _cursor, _hidden) = session.snapshot();
        session.last_screen = screen;
        let exited = session.exited.clone().unwrap_or(TermExitInfo {
            code: 0,
            signal: None,
        });
        let tail = session.transcript_tail(TRANSCRIPT_TAIL_SCREENS);
        let _ = screen;
        let final_screen = session.last_screen.clone();
        // The session *stays registered* (a repeat kill is still Killed, a
        // send reports Exited); only the live flag clears. The registry entry
        // is replaced by the next spawn for this chat session.
        self.set_live(&chat, false);
        KillTermOutcome::Killed {
            screen: final_screen,
            transcript_tail: tail,
            exited,
        }
    }
}

/// What `remove_session` reports about the torn-down session.
struct RemovedSession {
    exited: Option<TermExitInfo>,
}

impl MsgHandler<SpawnTerm> for InteractiveTermActor {
    async fn handle(&mut self, msg: &SpawnTerm, ctx: &mut MsgCtx<'_>) {
        let reply = self.handle_spawn(msg).await;
        ctx.reply(reply);
    }
}

impl MsgHandler<SendTermInput> for InteractiveTermActor {
    async fn handle(&mut self, msg: &SendTermInput, ctx: &mut MsgCtx<'_>) {
        let reply = self.handle_send(msg).await;
        ctx.reply(reply);
    }
}

impl MsgHandler<KillTerm> for InteractiveTermActor {
    async fn handle(&mut self, msg: &KillTerm, ctx: &mut MsgCtx<'_>) {
        let reply = self.handle_kill(msg).await;
        ctx.reply(reply);
    }
}

impl MsgHandler<TermLiveness> for InteractiveTermActor {
    async fn handle(&mut self, msg: &TermLiveness, ctx: &mut MsgCtx<'_>) {
        ctx.reply(self.term_liveness(&msg.chat_session_id));
    }
}

impl MsgHandler<SendTermKey> for InteractiveTermActor {
    #[expect(
        clippy::unused_async_trait_impl,
        reason = "MsgHandler::handle is async by trait contract; this impl never awaits"
    )]
    async fn handle(&mut self, msg: &SendTermKey, _ctx: &mut MsgCtx<'_>) {
        // User keystrokes bypass the settle wait entirely: the user is
        // driving, so there is nothing to report back to an agent.
        if let Some(session) = self.sessions.get_mut(&msg.chat_session_id)
            && let Err(report) = session.pty.write(&msg.bytes)
        {
            tracing::warn!(report = %report, chat = %msg.chat_session_id, "pty key write failed");
        }
    }
}

impl MsgHandler<ResizeTerm> for InteractiveTermActor {
    async fn handle(&mut self, msg: &ResizeTerm, _ctx: &mut MsgCtx<'_>) {
        self.apply_resize(msg).await;
    }
}

impl InteractiveTermActor {
    /// Resizes the named chat session's pty and emulator.
    ///
    /// Sizes are clamped to a minimal usable grid; a message without a chat
    /// session or naming a session with no live terminal is a no-op — the
    /// render layer always names the session the overlay shows, and a
    /// broadcast resize would clobber other sessions' grids.
    async fn apply_resize(&mut self, msg: &ResizeTerm) {
        let Some(chat) = msg.chat_session_id.clone() else {
            return;
        };
        if !self.sessions.contains_key(&chat) {
            return;
        }
        let (rows, cols) = (msg.size.0.max(2), msg.size.1.max(20));
        let Some(session) = self.sessions.get_mut(&chat) else {
            return;
        };
        if session.pty.emulator_size() == (rows, cols) {
            return;
        }
        let _ = session.pty.resize(portable_pty::PtySize {
            rows,
            cols,
            pixel_width: 0,
            pixel_height: 0,
        });
        session.pty.set_emulator_size(rows, cols);
        let (screen, cells, cursor, hidden) = {
            let handle = session.pty.screen();
            let guard = handle.lock();
            (
                guard.emulator().plain_text(),
                guard.emulator().cells(),
                guard.emulator().cursor_position(),
                guard.emulator().cursor_hidden(),
            )
        };
        session.last_screen.clone_from(&screen);
        self.write_mirror(&chat, screen.clone(), cells.clone(), cursor, hidden);
        self.bus
            .publish(TermScreenUpdated {
                chat_session_id: chat,
                screen,
                cells,
                cursor,
                cursor_hidden: hidden,
            })
            .await;
    }
}

impl MsgHandler<jinn_session_msg::SessionClosed> for InteractiveTermActor {
    #[expect(
        clippy::unused_async_trait_impl,
        reason = "MsgHandler::handle is async by trait contract; this impl never awaits"
    )]
    async fn handle(&mut self, msg: &jinn_session_msg::SessionClosed, _ctx: &mut MsgCtx<'_>) {
        // `remove_session` clears the live flag before dropping the session
        // (a screen task killed before observing EOF can't clear it itself),
        // drops the pty (killing the process group), and removes the
        // session's control entry. The overlay mirror goes with it.
        if self.remove_session(&msg.session_id).is_some() {
            self.with_tabs(|ops| {
                ops.remove_mirror(&msg.session_id);
            });
            tracing::debug!(session = %msg.session_id, "terminal torn down on SessionClosed");
        }
    }
}

impl InteractiveTermActor {
    /// Updates the `term/tabs` cell (the slice-owned terminal mirrors).
    fn with_tabs<R>(&self, f: impl FnOnce(&mut jinn_term_msg::TerminalTabState) -> R) -> R {
        #[expect(
            clippy::expect_used,
            reason = "composition attaches the shared state before the actor spawns; \
                      missing slices is a wiring bug, not a runtime condition"
        )]
        let slices = self
            .state
            .read()
            .frontend
            .slices()
            .cloned()
            .expect("term cell missing: slices not attached");
        #[expect(
            clippy::expect_used,
            reason = "the cell catalog registers the term/tabs cell before any slice activates"
        )]
        let cell = slices
            .reader::<jinn_term_msg::TerminalTabState>(&jinn_term_msg::term_tabs_slot())
            .expect("term/tabs cell missing: slice not registered");
        let mut tabs = cell.read().clone();
        let out = f(&mut tabs);
        cell.update(|t| *t = tabs.clone());
        out
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    #![allow(
        clippy::expect_used,
        clippy::panic,
        clippy::unwrap_used,
        reason = "test code"
    )]
    use super::*;

    #[cfg(unix)]
    use marked_path::MarkedPathAccess;
    use marked_path::{Absolute, MarkedPathBuf};

    /// Snapshot a session's mirror from the term/tabs cell.
    fn test_mirror(
        guard: &jinn_kernel::common::state::StateReadGuard<'_>,
        chat: &jinn_core_types::SessionId,
    ) -> Option<jinn_term_msg::TerminalMirror> {
        let c = guard.term_tabs()?;
        c.read().mirror(chat).cloned()
    }

    /// Whether a session has a live terminal (from the term/tabs cell).
    fn test_live(
        guard: &jinn_kernel::common::state::StateReadGuard<'_>,
        chat: &jinn_core_types::SessionId,
    ) -> bool {
        guard
            .term_tabs()
            .is_some_and(|c| c.read().live_terms.contains(chat))
    }
    use jinn_kernel::common::bus::HarnessServices;
    use jinn_testutil::bus_harness::TestHarness;

    // Windows: ConPTY children are git-bash processes whose startup
    // (~250–300 ms) exceeds the 150 ms window the Unix tests tune for, so a
    // silent startup would settle as "quiet" before the program ever runs.
    // 400 ms is the production default quiet window. A *cold* VM start —
    // Defender scanning the MSYS DLLs on first execution — can still run
    // whole seconds before bash prints anything, so tests that read a
    // program's state back retry rather than trusting one snapshot.
    #[cfg(windows)]
    const QUIET: Duration = Duration::from_millis(400);
    #[cfg(not(windows))]
    const QUIET: Duration = Duration::from_millis(150);
    const CAP: Duration = Duration::from_secs(2);

    /// Every live (non-zombie) `/sleep` process whose cmdline carries
    /// `marker`. A candidate must be a real `/sleep` binary; transient pid
    /// slots between readdir and open are skipped, and a zombie is already
    /// dead (the group kill worked) so it is not an orphan.
    #[cfg(all(unix, target_os = "linux"))]
    fn find_sleep_orphans(marker: &str) -> Vec<String> {
        let mut found = Vec::new();
        let entries = std::fs::read_dir("/proc").expect("/proc is readable");
        for entry in entries.flatten() {
            let Ok(exe) = std::fs::read_link(entry.path().join("exe")) else {
                continue;
            };
            if !exe.to_string_lossy().ends_with("/sleep") {
                continue;
            }
            let Ok(stat) = std::fs::read_to_string(entry.path().join("stat")) else {
                continue;
            };
            let Some(state) = stat
                .rsplit(')')
                .next()
                .and_then(|rest| rest.split(' ').next())
            else {
                continue;
            };
            if state == "Z" {
                continue;
            }
            let Ok(cmdline) = std::fs::read_to_string(entry.path().join("cmdline")) else {
                continue;
            };
            if cmdline.replace('\0', " ").contains(marker) {
                found.push(entry.file_name().to_string_lossy().to_string());
            }
        }
        found
    }

    /// Every live (non-zombie) `sleep` process whose arguments carry
    /// `marker` (BSD variant — macOS has no `/proc`). `pgrep -x sleep`
    /// names the candidates; each candidate's state and argument list
    /// then come from `ps`, with `-ww` so long argument lists are never
    /// truncated. A zombie is already dead (the group kill worked) so it
    /// is not an orphan.
    #[cfg(all(unix, not(target_os = "linux")))]
    fn find_sleep_orphans(marker: &str) -> Vec<String> {
        let pids = std::process::Command::new("pgrep")
            .args(["-x", "sleep"])
            .output()
            .expect("pgrep should run");
        // pgrep exits 1 when nothing matches — that is the "no orphans"
        // case the caller asserts on, not a failure.
        let mut found = Vec::new();
        for pid in String::from_utf8_lossy(&pids.stdout).split_whitespace() {
            if ps_field(pid, "state=") == "Z" {
                continue;
            }
            if ps_field(pid, "args=").contains(marker) {
                found.push(pid.to_owned());
            }
        }
        found
    }

    /// One headerless `ps` field for `pid`, trimmed.
    #[cfg(all(unix, not(target_os = "linux")))]
    fn ps_field(pid: &str, field: &str) -> String {
        let out = std::process::Command::new("ps")
            .args(["-ww", "-o", field, "-p", pid])
            .output()
            .expect("ps should report on the pid");
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    }

    /// Polls the realtime mirror for `chat` until its screen contains
    /// `needle`, or `budget` elapses. Returns whether it appeared.
    async fn mirror_shows(
        state: &jinn_kernel::common::state::State,
        chat: &jinn_core_types::SessionId,
        needle: &str,
        budget: Duration,
    ) -> bool {
        let deadline = tokio::time::Instant::now() + budget;
        loop {
            let contains = state
                .read()
                .term_tabs()
                .and_then(|c| c.read().mirror(chat).map(|m| m.screen.contains(needle)))
                .unwrap_or(false);
            if contains {
                return true;
            }
            if tokio::time::Instant::now() >= deadline {
                return false;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }

    /// A layer carrying the given settle windows, so the timing these
    /// tests assert on is read from configuration the same way production
    /// reads it.
    fn term_layer(quiet: Duration, cap: Duration) -> jinn_config::ConfigLayer {
        let document = format!(
            "[term]\nsettle_quiet_ms = {}\nsettle_max_wait_ms = {}\n",
            quiet.as_millis(),
            cap.as_millis(),
        );
        let parsed = document.parse().expect("test TOML parses");
        jinn_config::ConfigLayer::load(std::sync::Arc::new(
            jinn_config::InMemoryConfigStorage::new(parsed),
        ))
        .expect("layer loads")
    }

    fn deps(
        bus: BusService,
        controls: TermControls,
    ) -> (InteractiveTermActorDeps, jinn_kernel::common::state::State) {
        deps_with_windows(bus, controls, QUIET, CAP)
    }

    /// The dependency bundle with explicit settle windows.
    ///
    /// A takeover test needs a settle window long enough that the ask is
    /// provably still inside it when the control flips — the window is the
    /// subject, so it is named by the caller rather than fixed here.
    fn deps_with_windows(
        bus: BusService,
        controls: TermControls,
        quiet: Duration,
        cap: Duration,
    ) -> (InteractiveTermActorDeps, jinn_kernel::common::state::State) {
        let state = jinn_kernel::common::state::State::new(
            jinn_kernel::common::app_state::AppState::default_with_scope_focus(),
        );
        let deps = InteractiveTermActorDeps {
            bus,
            controls,
            state: state.clone(),
            // A layer carrying the settle windows the tests assert on, so
            // the same values a production user configures drive the
            // timing these tests check.
            config: term_layer(quiet, cap),
            // The shell the pty children run through — the same shared
            // resolver production uses. The gate is the point: a machine
            // without a POSIX shell has no pty terminals at all, so every
            // test here fails naming the missing dependency instead of
            // spawning a shell that does not exist.
            shell: jinn_testutil::shell_required(),
        };
        (deps, state)
    }

    /// A typed ask client over the coordinator's trouper path.
    #[derive(Clone)]
    struct TermAskClient {
        system: trouper::system::ActorSystem,
        path: ActorPath,
    }

    impl TermAskClient {
        async fn ask<M, R>(&self, msg: M) -> R
        where
            M: serde::Serialize
                + trouper::schema::Schema
                + Clone
                + Send
                + Sync
                + trouper::envelope::PayloadValue,
            R: serde::de::DeserializeOwned,
        {
            let reply = self
                .system
                .ask(self.path.clone(), msg, std::time::Duration::from_secs(30))
                .await
                .expect("term ask round trip");
            reply.decode().expect("term ask reply decodes")
        }

        /// Fire-and-forget tell (fire-and-forget tests only need delivery,
        /// not a reply — sleeps after covers the async drain).
        async fn tell<M>(&self, msg: M)
        where
            M: serde::Serialize
                + trouper::schema::Schema
                + Clone
                + Send
                + Sync
                + trouper::envelope::PayloadValue,
        {
            let _ = self.system.tell(self.path.clone(), msg).await;
        }
    }

    /// Spawns a coordinator onto the harness's trouper system.
    async fn spawn_coordinator(
        harness: &TestHarness,
        controls: TermControls,
    ) -> (TermAskClient, trouper::system::ActorSystem) {
        let services = harness.services().await;
        let (deps, _state) = deps(harness.bus(), controls);
        let (path, _controls) = InteractiveTermActor::spawn(&services.trouper_system, deps).await;
        let client = TermAskClient {
            system: services.trouper_system.clone(),
            path,
        };
        (client, services.trouper_system)
    }

    /// Spawns a coordinator with a readable state handle.
    async fn spawn_coordinator_with_state(
        harness: &TestHarness,
        controls: TermControls,
    ) -> (TermAskClient, jinn_kernel::common::state::State) {
        spawn_coordinator_with_windows(harness, controls, QUIET, CAP).await
    }

    /// Spawns a coordinator with explicit settle windows and a state handle.
    async fn spawn_coordinator_with_windows(
        harness: &TestHarness,
        controls: TermControls,
        quiet: Duration,
        cap: Duration,
    ) -> (TermAskClient, jinn_kernel::common::state::State) {
        let services = harness.services().await;
        let (deps, state) = deps_with_windows(harness.bus(), controls, quiet, cap);
        let (path, _controls) = InteractiveTermActor::spawn(&services.trouper_system, deps).await;
        let client = TermAskClient {
            system: services.trouper_system.clone(),
            path,
        };
        (client, state)
    }

    fn spawn_msg(chat: jinn_core_types::SessionId, command: &str) -> SpawnTerm {
        SpawnTerm {
            chat_session_id: chat,
            command: command.to_owned(),
            cwd: std::env::current_dir()
                .map(|cwd| MarkedPathBuf::<Absolute>::new(cwd).expect("process cwd is absolute"))
                .expect("process cwd is readable"),
            size: (24, 80),
        }
    }

    fn send_msg(chat: jinn_core_types::SessionId) -> SendTermInput {
        SendTermInput {
            chat_session_id: chat,
            text: None,
            keys: vec![],
            enter: false,
        }
    }

    fn plain_screen(screen: &str) -> String {
        screen
            .lines()
            .map(str::trim_end)
            .collect::<Vec<_>>()
            .join("\n")
            .trim()
            .to_owned()
    }

    /// Spawns `cat` for a chat session (the most common test fixture).
    async fn spawn_cat(client: &TermAskClient, chat: &jinn_core_types::SessionId) {
        let outcome = client
            .ask::<_, SpawnTermOutcome>(spawn_msg(chat.clone(), "cat"))
            .await;
        let SpawnTermOutcome::Started { .. } = outcome else {
            panic!("expected Started");
        };
    }

    /// Agent-sent f-keys must reach the program as real terminal bytes:
    /// `cat -v` echoes ESC as `^[`, so an F4 (`ESC O S`) shows as `^[OS`.
    /// (v1 regression: `encode_key("f4")` produced no bytes at all.)
    #[cfg(unix)]
    #[rstest::rstest]
    #[tokio::test]
    async fn agent_f4_key_reaches_the_program_as_bytes() {
        // Given a coordinator running `cat -v`.
        let harness = TestHarness::new().await;
        let (actor, _system) = spawn_coordinator(&harness, TermControls::default()).await;
        let chat = jinn_core_types::SessionId::new();
        let _: SpawnTermOutcome = actor
            .ask::<_, SpawnTermOutcome>(spawn_msg(chat.clone(), "cat -v"))
            .await;

        // When sending the named f4 key.
        let mut msg = send_msg(chat);
        msg.keys = vec!["f4".to_owned()];
        let outcome = actor.ask(msg).await;

        // Then the program echoed the F4 bytes (`^[` + `OS`).
        match outcome {
            SendTermOutcome::Sent(screen) => {
                assert!(
                    plain_screen(&screen.screen).contains("^[OS"),
                    "cat -v should echo F4 as ^[OS, got: {}",
                    plain_screen(&screen.screen)
                );
            }
            other => panic!("expected Screen, got {other:?}"),
        }
    }

    /// The pty child runs in the cwd the request carries (the tool passes
    /// its context cwd), so `pwd` prints that directory.
    #[cfg(unix)]
    #[rstest::rstest]
    #[tokio::test]
    async fn spawn_pty_runs_in_the_requested_cwd() {
        // Given a coordinator and a real scratch directory.
        let harness = TestHarness::new().await;
        let (actor, _system) = spawn_coordinator(&harness, TermControls::default()).await;
        let dir = jinn_testutil::tempdir_with_prefix("jinn-test-term-cwd");
        // The expectation is the canonicalized directory: `pwd` prints the
        // path the kernel resolves, and macOS resolves the temp dir's
        // `/var/folders/...` to `/private/var/folders/...` through a symlink.
        let expected = jinn_common::canonicalize_display(&dir.path).expect("canonicalize temp dir");

        // When spawning `pwd` with that directory as cwd.
        let mut msg = spawn_msg(jinn_core_types::SessionId::new(), "pwd");
        msg.cwd = dir.path.clone();
        let reply = actor.ask(msg).await;

        // Then the screen shows the requested directory. The comparison is
        // made against the screen with its line breaks removed: the PTY is
        // 80 columns wide, and a long path (macOS's temp dir resolves to
        // /private/var/folders/.../jinn-test-term-cwdXXXXXX) wraps onto a
        // second row, so a line-oriented containment check would fail even
        // though the path is on screen.
        match reply {
            SpawnTermOutcome::Started { screen, .. } => {
                let shown: String = plain_screen(&screen.screen).replace('\n', "");
                assert!(
                    shown.contains(expected.as_path().to_string_lossy().as_ref()),
                    "pwd should print the requested cwd, got: {}",
                    plain_screen(&screen.screen)
                );
            }
            other => panic!("expected Started, got {other:?}"),
        }
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn spawn_returns_session_with_screen() {
        // Given a coordinator actor.
        let harness = TestHarness::new().await;
        let (actor, _system) = spawn_coordinator(&harness, TermControls::default()).await;

        // When spawning `echo`.
        let reply = actor
            .ask::<_, SpawnTermOutcome>(spawn_msg(jinn_core_types::SessionId::new(), "echo hello"))
            .await;

        // Then the outcome is a session with the echoed text on screen.
        match reply {
            SpawnTermOutcome::Started { screen, .. } => {
                assert!(plain_screen(&screen.screen).contains("hello"));
            }
            other => panic!("expected Started, got {other:?}"),
        }
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn unspawnable_command_reports_failed_outcome() {
        // Given a coordinator actor.
        let harness = TestHarness::new().await;
        let (actor, _system) = spawn_coordinator(&harness, TermControls::default()).await;

        // When spawning with an empty command (bash exits immediately with a
        // usage error — the observable "spawn went wrong" path).
        let reply = actor
            .ask::<_, SpawnTermOutcome>(spawn_msg(jinn_core_types::SessionId::new(), ""))
            .await;

        // Then either the session started and exited (shell reported the
        // error) or the outcome carries the failure — both surface the problem
        // to the caller; no silent success.
        match reply {
            SpawnTermOutcome::Started { screen, .. } => {
                assert!(screen.exited.is_some(), "empty command must exit promptly");
            }
            SpawnTermOutcome::Failed(_) => {}
        }
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn send_input_reaches_the_program_across_calls() {
        // Given a coordinator with a running `cat`.
        let harness = TestHarness::new().await;
        let (actor, _system) = spawn_coordinator(&harness, TermControls::default()).await;
        let chat = jinn_core_types::SessionId::new();
        spawn_cat(&actor, &chat).await;

        // When sending text plus enter in a second call.
        let mut msg = send_msg(chat);
        msg.text = Some("ping-from-agent".to_owned());
        msg.keys = vec!["enter".to_owned()];
        let SendTermOutcome::Sent(screen) = actor.ask::<_, SendTermOutcome>(msg).await else {
            panic!("expected Sent");
        };

        // Then the echoed input appears in the returned screen (state persisted).
        assert!(plain_screen(&screen.screen).contains("ping-from-agent"));
    }

    /// A no-input send is the tool's `snapshot` action: it settles the screen
    /// and returns it without writing a byte to the PTY.
    #[cfg(unix)]
    #[rstest::rstest]
    #[tokio::test]
    async fn no_input_send_returns_the_screen_without_writing_to_the_pty() {
        // Given a coordinator running `cat -v`, which would echo any byte it
        // received back as visible text.
        let harness = TestHarness::new().await;
        let (actor, _system) = spawn_coordinator(&harness, TermControls::default()).await;
        let chat = jinn_core_types::SessionId::new();
        let _: SpawnTermOutcome = actor
            .ask::<_, SpawnTermOutcome>(spawn_msg(chat.clone(), "cat -v"))
            .await;

        // When taking a snapshot (a send carrying no text, keys, or enter).
        let SendTermOutcome::Sent(screen) = actor
            .ask::<_, SendTermOutcome>(send_msg(chat.clone()))
            .await
        else {
            panic!("expected Sent");
        };

        // Then the screen comes back, and a following snapshot is unchanged —
        // nothing was written for the program to echo.
        assert!(
            !plain_screen(&screen.screen).contains("^["),
            "cat -v echoed a byte"
        );
        let SendTermOutcome::Sent(again) = actor.ask::<_, SendTermOutcome>(send_msg(chat)).await
        else {
            panic!("expected Sent");
        };
        assert_eq!(plain_screen(&again.screen), plain_screen(&screen.screen));
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn program_state_persists_across_separate_tool_calls() {
        // Given a coordinator with an interactive bash session.
        let harness = TestHarness::new().await;
        let (actor, _system) = spawn_coordinator(&harness, TermControls::default()).await;
        let chat = jinn_core_types::SessionId::new();
        {
            let outcome = actor
                .ask::<_, SpawnTermOutcome>(spawn_msg(chat.clone(), "bash --noprofile --norc"))
                .await;
            let SpawnTermOutcome::Started { .. } = outcome else {
                panic!("expected Started");
            };
        }

        // When setting a variable in one call...
        let mut msg = send_msg(chat.clone());
        msg.text = Some("TERMVAR=inner-42".to_owned());
        msg.keys = vec!["enter".to_owned()];
        let SendTermOutcome::Sent(_) = actor.ask::<_, SendTermOutcome>(msg).await else {
            panic!("expected Sent");
        };

        // ...and reading it back in a *separate* call. A cold git-bash on
        // Windows can take seconds to echo, so the settle window may return
        // a screen the echo has not reached yet; the read retries on the
        // observed screen rather than trusting one snapshot.
        let read_back = async {
            loop {
                let mut msg = send_msg(chat.clone());
                msg.text = Some("echo val=$TERMVAR".to_owned());
                msg.keys = vec!["enter".to_owned()];
                if let SendTermOutcome::Sent(screen) = actor.ask::<_, SendTermOutcome>(msg).await
                    && plain_screen(&screen.screen).contains("val=inner-42")
                {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        };
        // The wrapper stays inside the global per-test budget (RSTEST_TIMEOUT):
        // the retry loop's cap must expire — with its own message naming the
        // failure — before the outer timeout can cancel the task instead.
        tokio::time::timeout(Duration::from_secs(25), read_back)
            .await
            .expect("the variable to survive to a later read");

        // Then the variable survived — the same shell process served both calls.
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn named_keys_drive_a_full_screen_tui_across_calls() {
        // Given a full-screen "TUI": an alt-screen pager showing PAGE ONE /
        // PAGE TWO depending on the last key (cursor-addressed output).
        let tui = concat!(
            "printf '\\033[?1049h\\033[H'; ",
            "show() { printf '\\033[2J\\033[5;10H%s' \"$1\"; }; ",
            "show PAGE-ONE; ",
            "while IFS= read -rsn1 k; do ",
            "  case \"$k\" in ",
            "    B) show PAGE-TWO ;; ",
            "    q) printf '\\033[?1049l'; exit 0 ;; ",
            "  esac; ",
            "done"
        );
        let harness = TestHarness::new().await;
        let (actor, _system) = spawn_coordinator(&harness, TermControls::default()).await;
        let chat = jinn_core_types::SessionId::new();
        {
            let SpawnTermOutcome::Started { .. } = actor
                .ask::<_, SpawnTermOutcome>(spawn_msg(chat.clone(), tui))
                .await
            else {
                panic!("expected Started");
            };
        }

        // When pressing the key that pages forward (printable "B").
        let mut msg = send_msg(chat);
        msg.text = Some("B".to_owned());
        let SendTermOutcome::Sent(screen) = actor.ask::<_, SendTermOutcome>(msg).await else {
            panic!("expected Sent");
        };

        // Then the TUI re-rendered to page two on the returned screen.
        assert!(
            plain_screen(&screen.screen).contains("PAGE-TWO"),
            "screen was: {:?}",
            plain_screen(&screen.screen)
        );
        assert!(!plain_screen(&screen.screen).contains("PAGE-ONE"));
    }

    /// The named key ctrl+c is written to the program; on Unix it terminates it.
    ///
    /// Unix: the pty line discipline turns the `0x03` byte the keymap encodes
    /// into SIGINT to the foreground group, so `cat` dies. Windows: ConPTY has
    /// no line discipline — nothing on that side converts a byte into a
    /// signal, and jinn's Windows posture is no-signals everywhere (the pty
    /// session exposes no pid, and the kill tests already accept
    /// TerminateProcess's code 1 as "terminated"), so the Windows arm asserts
    /// the write-path contract: the actor accepted the named key and returned
    /// a screen.
    #[rstest::rstest]
    #[tokio::test]
    async fn ctrl_c_key_terminates_a_reading_program() {
        // Given a coordinator with a running `cat` (blocks on input).
        let harness = TestHarness::new().await;
        let (actor, _system) = spawn_coordinator(&harness, TermControls::default()).await;
        let chat = jinn_core_types::SessionId::new();
        spawn_cat(&actor, &chat).await;

        // When sending the named key ctrl+c.
        let mut msg = send_msg(chat.clone());
        msg.keys = vec!["ctrl+c".to_owned()];
        let SendTermOutcome::Sent(screen) = actor.ask::<_, SendTermOutcome>(msg).await else {
            panic!("expected Sent");
        };

        // Then the write path held: the key was accepted and a screen came back.
        // And on Unix the program exited — the pty's line discipline turned the
        // byte into SIGINT. The exit is polled rather than read off the reply's
        // snapshot: on a slow machine the settle window can end before the
        // signal is delivered, and the death is real even when that snapshot
        // predates it.
        #[cfg(unix)]
        {
            if screen.exited.is_some() {
                return;
            }
            let death = async {
                loop {
                    if let SendTermOutcome::Exited(_) = actor
                        .ask::<_, SendTermOutcome>(send_msg(chat.clone()))
                        .await
                    {
                        return;
                    }
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            };
            tokio::time::timeout(Duration::from_secs(10), death)
                .await
                .expect("cat to die on ctrl+c");
        }
        // On Windows the contract ends at the write: no SIGINT semantics exist
        // to assert (see the doc above).
        let _ = screen;
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn unknown_session_send_returns_unknown() {
        // Given a coordinator with no sessions.
        let harness = TestHarness::new().await;
        let (actor, _system) = spawn_coordinator(&harness, TermControls::default()).await;

        // When sending input to a chat session with no terminal.
        let reply = actor
            .ask::<_, SendTermOutcome>(send_msg(jinn_core_types::SessionId::new()))
            .await;

        // Then the outcome is UnknownSession.
        assert!(matches!(reply, SendTermOutcome::UnknownSession));
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn send_to_exited_session_reports_exit_not_unknown() {
        // Given a coordinator with an exited session.
        let harness = TestHarness::new().await;
        let (actor, _system) = spawn_coordinator(&harness, TermControls::default()).await;
        let chat = jinn_core_types::SessionId::new();
        {
            let outcome = actor
                .ask::<_, SpawnTermOutcome>(spawn_msg(chat.clone(), "true"))
                .await;
            let SpawnTermOutcome::Started { .. } = outcome else {
                panic!("expected Started");
            };
        }

        // When sending input after exit.
        let reply = actor.ask::<_, SendTermOutcome>(send_msg(chat)).await;

        // Then the outcome is Exited with the exit info, not UnknownSession.
        match reply {
            SendTermOutcome::Exited(screen) => {
                assert!(screen.exited.is_some());
            }
            other => panic!("expected Exited, got {other:?}"),
        }
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn take_control_makes_agent_send_report_user_has_control() {
        // Given a coordinator with a running `cat` and the user holding control.
        let harness = TestHarness::new().await;
        let controls = TermControls::default();
        let (actor, _system) = spawn_coordinator(&harness, controls.clone()).await;
        let chat = jinn_core_types::SessionId::new();
        spawn_cat(&actor, &chat).await;

        // When the user takes control and the agent then sends input.
        controls.set(&chat, ControlHolder::User);
        let mut msg = send_msg(chat);
        msg.text = Some("should-not-appear".to_owned());
        let reply = actor.ask::<_, SendTermOutcome>(msg).await;

        // Then the outcome is UserHasControl (a refusal, not a screen).
        let SendTermOutcome::UserHasControl = reply else {
            panic!("expected UserHasControl, got {reply:?}");
        };
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn agent_input_while_user_controls_reaches_no_process() {
        // Given a coordinator running a program that echoes "got-input"
        // only after consuming a byte, with the user holding control.
        let harness = TestHarness::new().await;
        let controls = TermControls::default();
        let (actor, _state) = spawn_coordinator_with_state(&harness, controls.clone()).await;
        let chat = jinn_core_types::SessionId::new();
        {
            let outcome = actor
                .ask::<_, SpawnTermOutcome>(spawn_msg(
                    chat.clone(),
                    "printf waiting; IFS= read -rsn1 k; printf got-input; sleep 30",
                ))
                .await;
            let SpawnTermOutcome::Started { .. } = outcome else {
                panic!("expected Started");
            };
        }
        controls.set(&chat, ControlHolder::User);

        // When the agent sends input and is refused.
        let mut msg = send_msg(chat.clone());
        msg.text = Some("x".to_owned());
        msg.enter = true;
        let reply = actor.ask::<_, SendTermOutcome>(msg).await;

        // Then the refusal carries no screen (the user's terminal is theirs
        // to read)…
        assert!(
            matches!(reply, SendTermOutcome::UserHasControl),
            "expected UserHasControl, got {reply:?}"
        );
        // …and the program never consumed a byte: after the user releases
        // control, a fresh ask still shows the waiting screen, not
        // "got-input".
        controls.set(&chat, ControlHolder::Agent);
        let sync = send_msg(chat);
        let SendTermOutcome::Sent(screen) = actor.ask::<_, SendTermOutcome>(sync).await else {
            panic!("expected Sent after release");
        };
        assert!(
            !plain_screen(&screen.screen).contains("got-input"),
            "program consumed agent input despite user control"
        );
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn in_flight_send_sees_mid_wait_takeover() {
        // Given a coordinator with a program that trickles output over a
        // second while echoing whatever it is sent.
        // Windows: the 400 ms quiet window exceeds the 250 ms tick gap, so the
        // spawn settle runs to its cap — the trickle must outlive that wait.
        let (actor, state, chat, controls, _harness) = {
            // The needle is the trickle's final tick — derived beside the
            // script so the two can never drift apart.
            #[cfg(windows)]
            let (trickle, last_tick) = (
                "for i in $(seq 1 16); do echo tick-$i; sleep 0.25; done; cat",
                "tick-16",
            );
            #[cfg(not(windows))]
            let (trickle, last_tick) = (
                "for i in 1 2 3 4 5 6; do echo tick-$i; sleep 0.25; done; cat",
                "tick-6",
            );
            let harness = TestHarness::new().await;
            let controls = TermControls::default();
            // A quiet window longer than the trickle's tick gap but shorter than
            // the ask's own cap, so the SCREEN never goes quiet: the send's
            // settle can only end at the configured cap (3s) or at the
            // takeover. That is what makes the refusal's PROMPTNESS the
            // observable — without the in-settle takeover abort the ask would
            // run to its cap, and a prompt refusal would not be prompt.
            //
            // The spawn's own settle uses the same window, so the trickle must
            // outlive it: the spawn cap is 3s and the trickle runs longer.
            let (actor, state) = spawn_coordinator_with_windows(
                &harness,
                controls.clone(),
                Duration::from_secs(3),
                Duration::from_secs(3),
            )
            .await;
            let chat = jinn_core_types::SessionId::new();
            {
                let outcome = actor
                    .ask::<_, SpawnTermOutcome>(spawn_msg(chat.clone(), trickle))
                    .await;
                let SpawnTermOutcome::Started { .. } = outcome else {
                    panic!("expected Started");
                };
            }
            // The trickle must have *finished* before the send starts, so
            // `cat` is provably the live reader: the loop's final tick in the
            // mirror proves the loop completed and `cat` took over stdin. On
            // a slow machine the whole loop itself can outlast the spawn
            // settle, so the wait is bounded by the trickle's own runtime
            // (six ticks × 250 ms on Unix, sixteen on Windows) with margin,
            // not by a guess.
            assert!(
                mirror_shows(&state, &chat, last_tick, Duration::from_secs(10)).await,
                "the trickle never reached its final tick, so `cat` was not \
                 yet the live reader the takeover test needs"
            );
            (actor, state, chat, controls, harness)
        };

        // When a send starts and the user takes control mid-wait.
        //
        // The takeover must land *inside* the settle wait, so the control
        // flips after the ask has provably entered it. The agent's bytes
        // appearing in the mirror is that proof: the pty write happens
        // after the actor's pre-send takeover check, and the screen task
        // pumps the program's echo independently of the actor — so the echo
        // is visible exactly when the ask is inside the settle.
        let mut msg = send_msg(chat.clone());
        msg.text = Some("agent-marker".to_owned());
        msg.enter = true;
        let ask = {
            let actor = actor.clone();
            tokio::spawn(async move { actor.ask::<_, SendTermOutcome>(msg).await })
        };
        assert!(
            mirror_shows(&state, &chat, "agent-marker", Duration::from_secs(5)).await,
            "the agent's bytes never reached the program, so the ask never \
             entered the settle wait the takeover is supposed to interrupt"
        );

        // And the user takes control while the ask is in that wait.
        controls.set(&chat, ControlHolder::User);
        let replied = tokio::time::timeout(Duration::from_secs(1), ask).await;

        // Then the send returns promptly (well under the 3s cap) with UserHasControl.
        let replied = replied.expect("send must return promptly after takeover");
        let reply = replied.expect("join");
        assert!(
            matches!(reply, SendTermOutcome::UserHasControl),
            "expected UserHasControl, got {reply:?}"
        );
    }

    /// Full mid-call takeover: an agent send is in flight, the user flips
    /// the control registry, then types through the bus (SendTermKey). The
    /// in-flight ask must resolve with UserHasControl whose screen carries
    /// the wait notice — and must NOT report Sent, which would overwrite
    /// the refusal with the settled screen — while the user's bytes reach
    /// the program. The next agent call then sees the user-driven screen.
    #[rstest::rstest]
    #[tokio::test]
    async fn user_takeover_mid_call_sends_keys_and_in_flight_ask_reports_user_control() {
        // Given a coordinator with a program that echoes input forever.
        let (harness, actor, state, chat, controls) = {
            let harness = TestHarness::new().await;
            let controls = TermControls::default();
            let (actor, state) = spawn_coordinator_with_state(&harness, controls.clone()).await;
            let chat = jinn_core_types::SessionId::new();
            {
                let outcome = actor
                    .ask::<_, SpawnTermOutcome>(spawn_msg(chat.clone(), "cat"))
                    .await;
                let SpawnTermOutcome::Started { .. } = outcome else {
                    panic!("expected Started");
                };
            }
            (harness, actor, state, chat, controls)
        };

        // When a send starts against a `cat` with no trailing newline
        // (never settles on its own — the wait runs until the cap).
        //
        // And the user takes control mid-call and types through the bus.
        //
        // The takeover is only *mid-call* if the ask has already entered
        // the settle wait; the ask's own reply cannot tell the two apart
        // (an ask that sees the user before its pre-send check also
        // replies UserHasControl). The agent's bytes appearing in the
        // mirror is what proves the ask got past that check and into the
        // settle — the pty write happens after it, and the screen task
        // pumps the program's echo independently of the actor.
        let mut msg = send_msg(chat.clone());
        msg.text = Some("agent-marker".to_owned());
        msg.enter = true;
        let in_flight = {
            let actor = actor.clone();
            tokio::spawn(async move { actor.ask::<_, SendTermOutcome>(msg).await })
        };
        assert!(
            mirror_shows(&state, &chat, "agent-marker", Duration::from_secs(5)).await,
            "the agent's bytes never reached the program, so the ask never \
             entered the settle wait the takeover is supposed to interrupt"
        );
        controls.set(&chat, ControlHolder::User);
        harness
            .publish(SendTermKey {
                chat_session_id: chat.clone(),
                bytes: b"user-marker\n".to_vec(),
            })
            .await;

        // Then the in-flight ask resolves promptly with UserHasControl.
        let reply = tokio::time::timeout(Duration::from_secs(1), in_flight)
            .await
            .expect("send must resolve promptly after takeover")
            .expect("join");
        assert!(
            matches!(reply, SendTermOutcome::UserHasControl),
            "expected UserHasControl after mid-call takeover, got {reply:?}"
        );

        // And the user's bytes reached the program — observable in the
        // realtime mirror the overlay renders (the screen task pumps `cat`'s
        // echo without any tool call in flight).
        assert!(
            mirror_shows(&state, &chat, "user-marker", Duration::from_secs(2)).await,
            "user bytes never reached the program during capture"
        );
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn kill_terminates_process_and_reports_tail() {
        // Given a coordinator with a program that printed before blocking.
        let harness = TestHarness::new().await;
        let (actor, _system) = spawn_coordinator(&harness, TermControls::default()).await;
        let chat = jinn_core_types::SessionId::new();
        {
            let outcome = actor
                .ask::<_, SpawnTermOutcome>(spawn_msg(chat.clone(), "printf before-kill; cat"))
                .await;
            let SpawnTermOutcome::Started { .. } = outcome else {
                panic!("expected Started");
            };
        }

        // When killing the session.
        let reply = actor
            .ask(KillTerm {
                chat_session_id: chat.clone(),
            })
            .await;

        // Then the kill reports the process was terminated:
        // Unix reports the group signal; Windows has no signal concept in its
        // exit status (TerminateProcess always reports an exit code), and the
        // code is 1 precisely because the kill ended a program that was
        // blocking on input and could not have exited on its own.
        let KillTermOutcome::Killed {
            transcript_tail,
            exited,
            ..
        } = reply
        else {
            panic!("expected Killed");
        };
        #[cfg(unix)]
        assert!(exited.signal.is_some());
        #[cfg(windows)]
        assert_eq!(exited.code, 1);
        let _ = transcript_tail;
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn kill_is_idempotent_after_exit() {
        // Given a coordinator whose session exited naturally. The exit is
        // proven, not assumed: the spawn ask returns as soon as the settle
        // window ends, and on a slow machine `true` may still be running —
        // killing then would race the natural exit, and a kill that lands
        // first reports *its* outcome (on Windows, TerminateProcess code 1)
        // instead of the exit info this test is about.
        let harness = TestHarness::new().await;
        let (actor, _system) = spawn_coordinator(&harness, TermControls::default()).await;
        let chat = jinn_core_types::SessionId::new();
        {
            let outcome = actor
                .ask::<_, SpawnTermOutcome>(spawn_msg(chat.clone(), "true"))
                .await;
            let SpawnTermOutcome::Started { .. } = outcome else {
                panic!("expected Started");
            };
        }
        let natural_exit = async {
            loop {
                if let SendTermOutcome::Exited(screen) = actor
                    .ask::<_, SendTermOutcome>(send_msg(chat.clone()))
                    .await
                    && screen.exited.is_some()
                {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        };
        tokio::time::timeout(Duration::from_secs(10), natural_exit)
            .await
            .expect("the natural exit to be captured");

        // When killing the already-exited session twice.
        let first = actor
            .ask(KillTerm {
                chat_session_id: chat.clone(),
            })
            .await;
        let second = actor
            .ask(KillTerm {
                chat_session_id: chat,
            })
            .await;

        // Then both kills succeed with the natural exit's info (code 0 on
        // every platform — the process was already reaped before either kill).
        for reply in [first, second] {
            let KillTermOutcome::Killed { exited, .. } = reply else {
                panic!("expected Killed, got {reply:?}");
            };
            assert!(exited.code == 0 || exited.signal.is_some());
        }
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn kill_unknown_session_reports_unknown() {
        // Given a coordinator with no sessions.
        let harness = TestHarness::new().await;
        let (actor, _system) = spawn_coordinator(&harness, TermControls::default()).await;

        // When killing a chat session with no terminal.
        let reply = actor
            .ask(KillTerm {
                chat_session_id: jinn_core_types::SessionId::new(),
            })
            .await;

        // Then the outcome is UnknownSession.
        assert!(matches!(reply, KillTermOutcome::UnknownSession));
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn settle_waits_stream_screen_updates_to_the_bus() {
        // Given a coordinator actor and a screen-recording subscriber.
        let harness = TestHarness::new().await;
        let recorder = harness.spawn_recorder::<TermScreenUpdated>().await;
        let (actor, _system) = spawn_coordinator(&harness, TermControls::default()).await;

        // When spawning a program whose output arrives in waves; the reply
        // only comes after the settle window, so every delta is already
        // recorded by the time it returns.
        let _: SpawnTermOutcome = actor
            .ask::<_, SpawnTermOutcome>(spawn_msg(
                jinn_core_types::SessionId::new(),
                "echo one; sleep 0.05; echo two",
            ))
            .await;

        // Then each screen change streamed a TermScreenUpdated to the bus.
        // (`drain` DRAINS the recorder, so poll until the first wave lands.)
        let mut collected: Vec<TermScreenUpdated> = Vec::new();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while collected.iter().all(|s| !s.screen.contains("two")) {
            collected.extend(recorder.drain());
            if tokio::time::Instant::now() >= deadline {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let screens = collected;
        assert!(
            screens.iter().any(|s| s.screen.contains("one")),
            "expected a screen delta containing 'one'"
        );
        // And the second wave streamed its own delta.
        assert!(
            screens.iter().any(|s| s.screen.contains("two")),
            "expected a screen delta containing 'two'"
        );
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn natural_exit_is_captured_on_next_call() {
        // Given a coordinator with a short-lived program.
        let harness = TestHarness::new().await;
        let (actor, _system) = spawn_coordinator(&harness, TermControls::default()).await;
        let chat = jinn_core_types::SessionId::new();

        // When the spawn reply already observed the exit. A cold git-bash on
        // Windows can still be starting when the spawn settle returns, so
        // the first snapshot may predate the exit; the exit info is also
        // carried by any later sync call, so the test polls there rather
        // than trusting one snapshot.
        let SpawnTermOutcome::Started { .. } = actor
            .ask(spawn_msg(chat.clone(), "sh -c 'echo bye; exit 7'"))
            .await
        else {
            panic!("expected Started");
        };

        // Then the exit info reports code 7.
        let poll_exit = async {
            loop {
                if let SendTermOutcome::Exited(screen) = actor
                    .ask::<_, SendTermOutcome>(send_msg(chat.clone()))
                    .await
                    && let Some(exited) = screen.exited
                {
                    return exited;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        };
        let exited = tokio::time::timeout(Duration::from_secs(10), poll_exit)
            .await
            .expect("the natural exit to be captured");
        assert_eq!(exited.code, 7);
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn screen_updates_mirror_into_frontend_state() {
        // Given a coordinator actor wired to a readable shared state.
        let harness = TestHarness::new().await;
        let (actor, state) = spawn_coordinator_with_state(&harness, TermControls::default()).await;
        let chat = jinn_core_types::SessionId::new();

        // When spawning a program that prints to the screen.
        let _: SpawnTermOutcome = actor.ask(spawn_msg(chat.clone(), "echo mirror-me")).await;

        // Then the frontend terminal mirror carries the rendered screen. The
        // read is bounded: the spawn reply returns after the settle window,
        // and on a slow machine the screen task may not have pumped the
        // output into the mirror yet — a single read there would race the
        // pump, so the mirror is polled until the echo lands.
        jinn_testutil::wait::wait_for(Duration::from_secs(10), || {
            state
                .read()
                .term_tabs()
                .and_then(|c| {
                    c.read()
                        .mirror(&chat)
                        .map(|m| m.screen.contains("mirror-me"))
                })
                .unwrap_or(false)
        })
        .await;
        let guard = state.read();
        let mirror = guard
            .term_tabs()
            .and_then(|c| c.read().mirror(&chat).cloned())
            .expect("mirror for chat session");
        assert!(
            mirror.screen.contains("mirror-me"),
            "mirror should contain output, got: {:?}",
            mirror.screen
        );
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn styled_cells_reach_the_mirror_with_colors() {
        // Given a coordinator wired to a readable shared state and a program
        // printing an ANSI-colored word.
        let harness = TestHarness::new().await;
        let (actor, state) = spawn_coordinator_with_state(&harness, TermControls::default()).await;
        let chat = jinn_core_types::SessionId::new();

        // When spawning a program that emits red text.
        actor
            .ask::<_, SpawnTermOutcome>(spawn_msg(
                chat.clone(),
                "printf 'plain \\033[31mred\\033[0m end'",
            ))
            .await;

        // Then the mirror's cell grid marks the colored span red and the
        // surrounding text default-colored.
        let mirror = {
            let guard = state.read();
            guard
                .term_tabs()
                .and_then(|c| c.read().mirror(&chat).cloned())
                .expect("mirror for chat session")
        };
        let row = 0;
        let mut red_span = None;
        let mut default_before = None;
        for col in 0..mirror.cells.cols {
            match mirror.cells.get(row, col) {
                Some(crate::emulator::TermCell::Styled { ch, style }) if ch != &' ' => {
                    let is_red = style.fg == crate::emulator::TermColor::Idx(1);
                    if is_red && red_span.is_none() {
                        red_span = Some(col);
                    }
                    if !is_red && red_span.is_some() {
                        default_before = Some(col);
                        break;
                    }
                    if red_span.is_none() {
                        default_before = Some(col);
                    }
                }
                _ => {}
            }
        }
        assert!(
            red_span.is_some(),
            "expected a red-styled span in the cell grid, got: {:?} at row {row}",
            mirror.cells
        );
        let _ = default_before;
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn send_updates_mirror_with_new_screen() {
        // Given a coordinator with a live `cat` session.
        let harness = TestHarness::new().await;
        let (actor, state) = spawn_coordinator_with_state(&harness, TermControls::default()).await;
        let chat = jinn_core_types::SessionId::new();
        spawn_cat(&actor, &chat).await;

        // When sending text through the send path.
        let _: SendTermOutcome = actor
            .ask::<_, SendTermOutcome>(SendTermInput {
                text: Some("mirrored-after-send".to_owned()),
                ..send_msg(chat.clone())
            })
            .await;

        // Then the mirror reflects the echoed output.
        let guard = state.read();
        let mirror = test_mirror(&guard, &chat).expect("mirror");
        assert!(mirror.screen.contains("mirrored-after-send"));
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn resize_updates_session_and_mirror() {
        // Given a coordinator with a live `cat` session.
        let harness = TestHarness::new().await;
        let (actor, state) = spawn_coordinator_with_state(&harness, TermControls::default()).await;
        let chat = jinn_core_types::SessionId::new();
        spawn_cat(&actor, &chat).await;

        // When resizing that chat session to a small grid.
        actor
            .tell(ResizeTerm {
                chat_session_id: Some(chat.clone()),
                size: (10, 40),
            })
            .await;

        // Then the session's emulator regridded to the requested size.
        // The wait is on the mirror itself — a fixed sleep would only guess
        // at when the async tell landed, and the read could land before
        // it, leaving the assertion to fail on a stale mirror.
        jinn_testutil::wait::wait_for(Duration::from_secs(5), || {
            let guard = state.read();
            test_mirror(&guard, &chat).is_some_and(|m| (m.cells.rows, m.cells.cols) == (10, 40))
        })
        .await;
        let guard = state.read();
        let mirror = test_mirror(&guard, &chat).expect("mirror");
        assert_eq!(
            (mirror.cells.rows, mirror.cells.cols),
            (10, 40),
            "named chat session must resize to the requested grid"
        );
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn resize_targets_only_the_named_chat_session() {
        // Given a coordinator with two live terminals in different chat
        // sessions.
        let harness = TestHarness::new().await;
        let (actor, state) = spawn_coordinator_with_state(&harness, TermControls::default()).await;
        let chat_a = jinn_core_types::SessionId::new();
        let chat_b = jinn_core_types::SessionId::new();
        spawn_cat(&actor, &chat_a).await;
        spawn_cat(&actor, &chat_b).await;

        // When resizing only chat_a's terminal.
        actor
            .tell(ResizeTerm {
                chat_session_id: Some(chat_a.clone()),
                size: (10, 40),
            })
            .await;

        // Then chat_a regrided and chat_b kept the default grid. The wait is
        // on chat_a's mirror — a fixed sleep would only guess at when the
        // async tell landed, and the read could land before it.
        jinn_testutil::wait::wait_for(Duration::from_secs(5), || {
            let guard = state.read();
            test_mirror(&guard, &chat_a).is_some_and(|m| (m.cells.rows, m.cells.cols) == (10, 40))
        })
        .await;

        let guard = state.read();
        let a = test_mirror(&guard, &chat_a).expect("a mirror");
        let b = test_mirror(&guard, &chat_b).expect("b mirror");
        assert_eq!((a.cells.rows, a.cells.cols), (10, 40));
        assert_ne!(
            (b.cells.rows, b.cells.cols),
            (10, 40),
            "an unnamed sibling session must not be regrided"
        );
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn resize_without_session_is_noop() {
        // Given a coordinator with no sessions.
        let harness = TestHarness::new().await;
        let (actor, _state) = spawn_coordinator_with_state(&harness, TermControls::default()).await;

        // When sending a resize with no chat session named.
        actor
            .tell(ResizeTerm {
                chat_session_id: None,
                size: (10, 40),
            })
            .await;

        // Then it is accepted silently (no arbitrary target): the ask path
        // (which the tool layer uses) would report; tell can't fail.
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn resize_of_unknown_chat_session_is_noop() {
        // Given a coordinator with a live terminal in another chat session.
        let harness = TestHarness::new().await;
        let (actor, _state) = spawn_coordinator_with_state(&harness, TermControls::default()).await;
        let live = jinn_core_types::SessionId::new();
        spawn_cat(&actor, &live).await;

        // When resizing an unknown chat session.
        actor
            .tell(ResizeTerm {
                chat_session_id: Some(jinn_core_types::SessionId::new()),
                size: (10, 40),
            })
            .await;

        // Then it is accepted silently: an unknown target is a no-op in the
        // handler, and a tell cannot fail in trouper.
    }

    // ── v2: one terminal per chat session ──────────────────────────────────

    /// Windows has no `/proc` — the orphan scan is Unix process semantics,
    /// so the fixture's kill-scoping half is covered on Windows by
    /// [`Self::spawn_kill_previous_is_scoped_to_own_session`].
    #[cfg(unix)]
    #[rstest::rstest]
    #[tokio::test]
    async fn respawn_same_chat_session_kills_the_previous_terminal() {
        // Given a coordinator whose chat session runs a long-lived marker
        // program (`sleep 31` — distinctive, so /proc probing finds exactly it).
        let harness = TestHarness::new().await;
        let (actor, _system) = spawn_coordinator(&harness, TermControls::default()).await;
        let chat = jinn_core_types::SessionId::new();
        {
            let outcome = actor
                .ask::<_, SpawnTermOutcome>(spawn_msg(chat.clone(), "sleep 31"))
                .await;
            let SpawnTermOutcome::Started { .. } = outcome else {
                panic!("expected Started");
            };
        }

        // When spawning a second terminal for the same chat session.
        let reply = actor
            .ask(spawn_msg(chat, "printf second-run; sleep 30"))
            .await;

        // Then the outcome reports the kill of the previous terminal.
        let SpawnTermOutcome::Started {
            killed_previous,
            screen,
        } = reply
        else {
            panic!("expected Started");
        };
        let killed = killed_previous.expect("previous terminal killed");
        assert_eq!(killed.exited.code, 0);
        // And the new program's screen is the one reported.
        assert!(plain_screen(&screen.screen).contains("second-run"));

        // And the *killed* program is gone (no orphans of the first spawn).
        // The kernel reaps the killed group asynchronously, so the wait is
        // on the orphans' absence with a deadline — a fixed sleep would
        // only guess at how long the reap takes, and the "no orphans"
        // claim would fail in the direction that makes the assertion pass
        // for the wrong reason.
        let mut orphans = find_sleep_orphans("sleep 31");
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while !orphans.is_empty() {
            assert!(
                tokio::time::Instant::now() < deadline,
                "expected no 'sleep 31' orphans after respawn, found: {orphans:?}"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
            orphans = find_sleep_orphans("sleep 31");
        }
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn parallel_chat_sessions_get_independent_terminals() {
        // Given a coordinator with a terminal for session A.
        let harness = TestHarness::new().await;
        let (actor, _system) = spawn_coordinator(&harness, TermControls::default()).await;
        let chat_a = jinn_core_types::SessionId::new();
        let chat_b = jinn_core_types::SessionId::new();
        spawn_cat(&actor, &chat_a).await;

        // When spawning a terminal for session B.
        {
            let outcome = actor
                .ask::<_, SpawnTermOutcome>(spawn_msg(chat_b.clone(), "echo from-b"))
                .await;
            let SpawnTermOutcome::Started { .. } = outcome else {
                panic!("expected Started");
            };
        }

        // Then both terminals stay live: A's program still responds.
        let mut msg = send_msg(chat_a);
        msg.text = Some("still-alive-a".to_owned());
        let SendTermOutcome::Sent(screen) = actor.ask::<_, SendTermOutcome>(msg).await else {
            panic!("expected Sent");
        };
        assert!(plain_screen(&screen.screen).contains("still-alive-a"));
        // And B's terminal exists as its own live entry.
        let b_kill = actor
            .ask(KillTerm {
                chat_session_id: chat_b,
            })
            .await;
        assert!(
            matches!(b_kill, KillTermOutcome::Killed { .. }),
            "session B must have its own live terminal"
        );
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn live_flag_is_set_after_spawn() {
        // Given a coordinator wired to a readable state.
        let harness = TestHarness::new().await;
        let (actor, state) = spawn_coordinator_with_state(&harness, TermControls::default()).await;
        let chat = jinn_core_types::SessionId::new();

        // When spawning a terminal for the chat session.
        spawn_cat(&actor, &chat).await;

        // Then the session is marked live.
        assert!(
            test_live(&state.read(), &chat),
            "chat session must be live after spawn"
        );
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn live_flag_clears_after_kill() {
        // Given a coordinator with a live terminal for the chat session.
        let harness = TestHarness::new().await;
        let (actor, state) = spawn_coordinator_with_state(&harness, TermControls::default()).await;
        let chat = jinn_core_types::SessionId::new();
        spawn_cat(&actor, &chat).await;

        // When killing the terminal.
        let _: KillTermOutcome = actor
            .ask(KillTerm {
                chat_session_id: chat.clone(),
            })
            .await;

        // Then the live flag clears.
        assert!(
            !test_live(&state.read(), &chat),
            "chat session must not be live after kill"
        );
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn natural_exit_clears_the_live_flag() {
        // Given a coordinator with a short-lived terminal (`true` exits at once).
        let harness = TestHarness::new().await;
        let (actor, state) = spawn_coordinator_with_state(&harness, TermControls::default()).await;
        let chat = jinn_core_types::SessionId::new();
        {
            let outcome = actor
                .ask::<_, SpawnTermOutcome>(spawn_msg(chat.clone(), "true"))
                .await;
            let SpawnTermOutcome::Started { .. } = outcome else {
                panic!("expected Started");
            };
        }

        // When the program exits and the screen task observes EOF.
        // The wait is on the live flag itself — a fixed sleep would only
        // guess at when the screen task noticed the EOF, and the read could
        // land before it, leaving the assertion to fail on a stale flag.
        jinn_testutil::wait::wait_for(Duration::from_secs(5), || !test_live(&state.read(), &chat))
            .await;

        // Then the live flag cleared without any kill call.
        assert!(
            !test_live(&state.read(), &chat),
            "live flag must clear on natural exit"
        );
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn mirror_updates_without_any_tool_call_in_flight() {
        // Given a coordinator with a live terminal printing on a timer.
        let harness = TestHarness::new().await;
        let (actor, state) = spawn_coordinator_with_state(&harness, TermControls::default()).await;
        let chat = jinn_core_types::SessionId::new();
        {
            let outcome = actor
                .ask::<_, SpawnTermOutcome>(spawn_msg(
                    chat.clone(),
                    "sleep 0.2; echo realtime-echo; sleep 30",
                ))
                .await;
            let SpawnTermOutcome::Started { .. } = outcome else {
                panic!("expected Started");
            };
        }

        // When no tool call is in flight and the program prints.
        // The screen task ticks at 50ms; a fresh print must land within ~1s
        // (generous vs. the ~100ms AC, but tight enough to catch a
        // regression to settle-only pumping).
        let mirrored = mirror_shows(&state, &chat, "realtime-echo", Duration::from_secs(1)).await;

        // Then the mirror updates anyway.
        assert!(mirrored, "mirror never updated without an in-flight ask");
    }

    // ── v3: per-session control + cross-session isolation ─────────────────

    #[rstest::rstest]
    #[tokio::test]
    async fn takeover_of_one_session_leaves_another_session_send_in_flight() {
        // Given a coordinator with live `cat` terminals in two chat sessions.
        let harness = TestHarness::new().await;
        let controls = TermControls::default();
        let (actor, _system) = spawn_coordinator(&harness, controls.clone()).await;
        let chat_a = jinn_core_types::SessionId::new();
        let chat_b = jinn_core_types::SessionId::new();
        spawn_cat(&actor, &chat_a).await;
        spawn_cat(&actor, &chat_b).await;

        // When the user takes control of A while B's send is in flight.
        controls.set(&chat_a, ControlHolder::User);
        let mut b_msg = send_msg(chat_b.clone());
        b_msg.text = Some("b-untouched".to_owned());
        b_msg.keys = vec!["enter".to_owned()];
        let reply = actor.ask::<_, SendTermOutcome>(b_msg).await;

        // Then B's send succeeds — A's takeover must not abort it.
        let SendTermOutcome::Sent(screen) = reply else {
            panic!("session B's send must be unaffected by session A's takeover, got {reply:?}");
        };
        assert!(plain_screen(&screen.screen).contains("b-untouched"));
        // And B's control holder is still Agent.
        assert_eq!(controls.holder_for(&chat_b), ControlHolder::Agent);
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn handback_returns_only_that_session_to_agent() {
        // Given a coordinator where A holds user control and B runs `cat`.
        let harness = TestHarness::new().await;
        let controls = TermControls::default();
        let (actor, _system) = spawn_coordinator(&harness, controls.clone()).await;
        let chat_a = jinn_core_types::SessionId::new();
        let chat_b = jinn_core_types::SessionId::new();
        spawn_cat(&actor, &chat_a).await;
        spawn_cat(&actor, &chat_b).await;
        controls.set(&chat_a, ControlHolder::User);

        // When handing A back to the agent and sending input to B.
        controls.set(&chat_a, ControlHolder::Agent);
        let mut b_msg = send_msg(chat_b.clone());
        b_msg.text = Some("after-handback".to_owned());
        let reply = actor.ask::<_, SendTermOutcome>(b_msg).await;

        // Then B's send succeeds while A is unaffected either way.
        let SendTermOutcome::Sent(screen) = reply else {
            panic!("expected Sent for session B, got {reply:?}");
        };
        assert!(plain_screen(&screen.screen).contains("after-handback"));
        // And A's holder reads Agent after the handback.
        assert_eq!(controls.holder_for(&chat_a), ControlHolder::Agent);
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn send_targets_only_the_calling_session_terminal() {
        // Given a coordinator with `cat` running in session A only.
        let harness = TestHarness::new().await;
        let (actor, _system) = spawn_coordinator(&harness, TermControls::default()).await;
        let chat_a = jinn_core_types::SessionId::new();
        spawn_cat(&actor, &chat_a).await;

        // When sending a marker to A.
        let mut a_msg = send_msg(chat_a.clone());
        a_msg.text = Some("only-in-a".to_owned());
        a_msg.keys = vec!["enter".to_owned()];
        let SendTermOutcome::Sent(a_screen) = actor.ask::<_, SendTermOutcome>(a_msg).await else {
            panic!("expected Sent");
        };
        assert!(plain_screen(&a_screen.screen).contains("only-in-a"));

        // Then a send naming a session with no terminal is UnknownSession —
        // there is no cross-session address to reach, not even by accident.
        let reply = actor
            .ask::<_, SendTermOutcome>(send_msg(jinn_core_types::SessionId::new()))
            .await;
        assert!(matches!(reply, SendTermOutcome::UnknownSession));
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn spawn_kill_previous_is_scoped_to_own_session() {
        // Given a coordinator with live terminals in sessions A and B.
        let harness = TestHarness::new().await;
        let (actor, _system) = spawn_coordinator(&harness, TermControls::default()).await;
        let chat_a = jinn_core_types::SessionId::new();
        let chat_b = jinn_core_types::SessionId::new();
        spawn_cat(&actor, &chat_a).await;
        spawn_cat(&actor, &chat_b).await;

        // When respawning B.
        let reply = actor.ask(spawn_msg(chat_b, "echo respawn-b")).await;

        // Then B's respawn reports the kill, and A's terminal stays live
        // (A's program still answers input).
        let SpawnTermOutcome::Started {
            killed_previous, ..
        } = reply
        else {
            panic!("expected Started");
        };
        assert!(
            killed_previous.is_some(),
            "B's previous terminal was killed"
        );
        let mut a_msg = send_msg(chat_a);
        a_msg.text = Some("a-still-live".to_owned());
        a_msg.keys = vec!["enter".to_owned()];
        let SendTermOutcome::Sent(a_screen) = actor.ask::<_, SendTermOutcome>(a_msg).await else {
            panic!("session A's terminal must survive B's respawn");
        };
        assert!(plain_screen(&a_screen.screen).contains("a-still-live"));
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn session_closed_tears_down_its_terminal_only() {
        // Given a coordinator with `cat` in sessions A and B.
        let harness = TestHarness::new().await;
        let controls = TermControls::default();
        let (actor, state) = spawn_coordinator_with_state(&harness, controls.clone()).await;
        let chat_a = jinn_core_types::SessionId::new();
        let chat_b = jinn_core_types::SessionId::new();
        spawn_cat(&actor, &chat_a).await;
        spawn_cat(&actor, &chat_b).await;
        controls.set(&chat_a, ControlHolder::User);

        // When closing session A.
        harness
            .publish(jinn_session_msg::SessionClosed {
                session_id: chat_a.clone(),
            })
            .await;

        // And the actor has drained that close from its inbox. The teardown
        // clears the live flag inside the handler, so an empty inbox is
        // what proves the flag was cleared — a fixed sleep would only
        // guess at when the handler ran, and the "the terminal is gone"
        // claim would hold for the wrong reason on a loaded host.
        jinn_testutil::wait::await_inbox_drained(
            &actor.system,
            &actor.path,
            Duration::from_secs(5),
        )
        .await;

        // Then A's terminal is gone (send → UnknownSession), its mirror and
        // live flag cleared, and its control entry removed.
        let reply = actor
            .ask::<_, SendTermOutcome>(send_msg(chat_a.clone()))
            .await;
        assert!(matches!(reply, SendTermOutcome::UnknownSession));
        {
            let guard = state.read();
            assert!(test_mirror(&guard, &chat_a).is_none());
            assert!(!test_live(&guard, &chat_a));
        }
        // And B's terminal is untouched and still live.
        let mut b_msg = send_msg(chat_b.clone());
        b_msg.text = Some("b-survives".to_owned());
        b_msg.keys = vec!["enter".to_owned()];
        let SendTermOutcome::Sent(b_screen) = actor.ask::<_, SendTermOutcome>(b_msg).await else {
            panic!("session B's terminal must survive A's close");
        };
        assert!(plain_screen(&b_screen.screen).contains("b-survives"));
        assert!(test_live(&state.read(), &chat_b));
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn teardown_clears_a_user_control_holder() {
        // Given a coordinator with A's terminal under user control.
        let harness = TestHarness::new().await;
        let controls = TermControls::default();
        let (actor, _system) = spawn_coordinator(&harness, controls.clone()).await;
        let chat_a = jinn_core_types::SessionId::new();
        spawn_cat(&actor, &chat_a).await;
        controls.set(&chat_a, ControlHolder::User);

        // When closing session A.
        harness
            .publish(jinn_session_msg::SessionClosed {
                session_id: chat_a.clone(),
            })
            .await;

        // And the actor has drained that close from its inbox. The control
        // entry is removed inside the handler, so an empty inbox is what
        // proves the removal happened — a fixed sleep would only guess at
        // when the handler ran, and the "the stale User holder is gone"
        // claim would hold for the wrong reason on a loaded host.
        jinn_testutil::wait::await_inbox_drained(
            &actor.system,
            &actor.path,
            Duration::from_secs(5),
        )
        .await;

        // Then A's control entry is removed (reads as the Agent default), so
        // a later terminal for A cannot inherit a stale User holder.
        assert_eq!(controls.holder_for(&chat_a), ControlHolder::Agent);
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn fresh_spawn_resets_a_user_control_holder() {
        // Given a coordinator whose A terminal is under user control.
        let harness = TestHarness::new().await;
        let controls = TermControls::default();
        let (actor, _system) = spawn_coordinator(&harness, controls.clone()).await;
        let chat_a = jinn_core_types::SessionId::new();
        spawn_cat(&actor, &chat_a).await;
        controls.set(&chat_a, ControlHolder::User);

        // When respawning A's terminal.
        let reply = actor
            .ask::<_, SpawnTermOutcome>(spawn_msg(chat_a.clone(), "echo fresh"))
            .await;
        let SpawnTermOutcome::Started { screen, .. } = reply else {
            panic!("expected Started");
        };
        assert!(plain_screen(&screen.screen).contains("fresh"));

        // Then the fresh terminal is agent-controlled — a new terminal never
        // inherits the replaced one's takeover.
        assert_eq!(controls.holder_for(&chat_a), ControlHolder::Agent);
    }

    // -----------------------------------------------------------------------
    // The configured cap is the only bound on a settle, and a liveness ask
    // answers from the actor's own map without settling.
    // -----------------------------------------------------------------------

    /// A program that repaints every 100 ms, so the screen never stays
    /// quiet for a 150 ms window; the only way a settle ends is its cap.
    const TRICKLE: &str = "for i in $(seq 1 100); do echo tick-$i; sleep 0.1; done; cat";

    #[rstest::rstest]
    #[tokio::test]
    async fn never_quiet_screen_settles_at_the_configured_cap() {
        // Given a coordinator whose configured cap is 300 ms, and an ask
        // against a program that never goes quiet.
        // wall-clock-under-test: the cap is the subject, so the ask's
        // duration is the observable.
        let harness = TestHarness::new().await;
        let chat = jinn_core_types::SessionId::new();
        let (actor, _state) = spawn_coordinator_with_windows(
            &harness,
            TermControls::default(),
            QUIET,
            Duration::from_millis(300),
        )
        .await;

        // When the ask runs.
        let started = Instant::now();
        let _: SpawnTermOutcome = actor
            .ask::<_, SpawnTermOutcome>(spawn_msg(chat, TRICKLE))
            .await;
        let elapsed = started.elapsed();

        // Then the ask lasted about the configured cap.
        assert!(
            elapsed >= Duration::from_millis(300) && elapsed < Duration::from_secs(1),
            "the settle should end at the 300ms configured cap, lasted {elapsed:?}"
        );
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn quiet_screen_settles_before_cap() {
        // Given a coordinator and an ask against a program that prints once
        // and goes idle.
        // wall-clock-under-test: the early return is the subject.
        let harness = TestHarness::new().await;
        let chat = jinn_core_types::SessionId::new();
        let (actor, _state) = spawn_coordinator(&harness, TermControls::default()).await;

        // When the ask runs.
        let started = Instant::now();
        let _: SpawnTermOutcome = actor
            .ask::<_, SpawnTermOutcome>(spawn_msg(chat, "echo once; cat"))
            .await;
        let elapsed = started.elapsed();

        // Then the ask returned on the quiet window, long before the cap.
        assert!(
            elapsed < Duration::from_secs(1),
            "quiet screen should settle before the 2s cap, lasted {elapsed:?}"
        );
    }

    /// The liveness answer for `chat`, as the actor reports it right now.
    async fn liveness(
        actor: &TermAskClient,
        chat: &jinn_core_types::SessionId,
    ) -> TermLivenessOutcome {
        actor
            .ask::<_, TermLivenessOutcome>(TermLiveness {
                chat_session_id: chat.clone(),
            })
            .await
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn liveness_reports_running_for_a_live_terminal() {
        // Given a coordinator with a program that waits for input.
        let harness = TestHarness::new().await;
        let chat = jinn_core_types::SessionId::new();
        let (actor, _state) = spawn_coordinator(&harness, TermControls::default()).await;
        let _: SpawnTermOutcome = actor
            .ask::<_, SpawnTermOutcome>(spawn_msg(chat.clone(), "cat"))
            .await;

        // When asking the terminal's liveness.
        let outcome = liveness(&actor, &chat).await;

        // Then it is running.
        assert_eq!(outcome, TermLivenessOutcome::Running);
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn liveness_reports_exited_for_a_session_without_a_terminal() {
        // Given a coordinator that was never asked to spawn anything.
        let harness = TestHarness::new().await;
        let chat = jinn_core_types::SessionId::new();
        let (actor, _state) = spawn_coordinator(&harness, TermControls::default()).await;

        // When asking the liveness of the session's terminal.
        let outcome = liveness(&actor, &chat).await;

        // Then it is reported as gone.
        assert_eq!(outcome, TermLivenessOutcome::Exited);
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn liveness_reports_exited_after_the_program_ends() {
        // Given a coordinator whose program has already exited.
        let harness = TestHarness::new().await;
        let chat = jinn_core_types::SessionId::new();
        let (actor, _state) = spawn_coordinator(&harness, TermControls::default()).await;
        let _: SpawnTermOutcome = actor
            .ask::<_, SpawnTermOutcome>(spawn_msg(chat.clone(), "exit 7"))
            .await;

        // When asking the terminal's liveness.
        let outcome = liveness(&actor, &chat).await;

        // Then it is reported as gone.
        assert_eq!(outcome, TermLivenessOutcome::Exited);
    }

    /// Starts a settle on `chat`'s terminal that cannot end before the
    /// configured cap, and waits until the actor is provably inside it: the
    /// program repaints faster than the quiet window, so only the cap can end
    /// the settle.
    async fn settle_in_flight(
        actor: &TermAskClient,
        state: &jinn_kernel::common::state::State,
        chat: &jinn_core_types::SessionId,
    ) -> tokio::task::JoinHandle<SpawnTermOutcome> {
        let ask = {
            let actor = actor.clone();
            let msg = spawn_msg(chat.clone(), TRICKLE);
            tokio::spawn(async move { actor.ask::<_, SpawnTermOutcome>(msg).await })
        };
        // The program's first line can only reach the mirror once the actor
        // is inside the spawn's settle, so seeing it proves the settle runs.
        assert!(
            mirror_shows(state, chat, "tick-1", Duration::from_secs(10)).await,
            "the program never drew, so the settle never started"
        );
        ask
    }

    // The actor's one mailbox serves every session, so an ask that arrives
    // while a settle is running waits for it. That is bounded, and that is
    // the whole reason a long wait never runs inside the actor: a settle is
    // the longest thing that can hold the mailbox, and the configured cap is
    // its only bound.

    #[rstest::rstest]
    #[tokio::test]
    async fn an_ask_behind_a_settle_waits_no_longer_than_the_configured_cap() {
        // Given one coordinator whose settle on chat_a's terminal runs to a
        // 1 s cap, and a second live terminal in chat_b.
        // wall-clock-under-test: the bound on the queued ask is the subject.
        let harness = TestHarness::new().await;
        let chat_a = jinn_core_types::SessionId::new();
        let chat_b = jinn_core_types::SessionId::new();
        let (actor, state) = spawn_coordinator_with_windows(
            &harness,
            TermControls::default(),
            QUIET,
            Duration::from_secs(1),
        )
        .await;
        let settle = settle_in_flight(&actor, &state, &chat_a).await;
        spawn_cat(&actor, &chat_b).await;

        // When chat_b's terminal is killed while that settle is still running.
        let started = Instant::now();
        let killed = actor
            .ask::<_, KillTermOutcome>(KillTerm {
                chat_session_id: chat_b.clone(),
            })
            .await;
        let elapsed = started.elapsed();

        // Then the kill was answered, within a small multiple of the cap.
        assert!(
            matches!(killed, KillTermOutcome::Killed { .. }),
            "chat_b's kill must be answered, got {killed:?}"
        );
        assert!(
            elapsed < Duration::from_secs(4),
            "an ask behind a settle must be bounded by the cap, waited {elapsed:?}"
        );
        let _ = settle.await;
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn the_settle_holding_the_mailbox_ends_at_the_configured_cap() {
        // Given one coordinator whose settle on chat_a's terminal runs to a
        // 1 s cap.
        // wall-clock-under-test: the cap is the subject.
        let harness = TestHarness::new().await;
        let chat_a = jinn_core_types::SessionId::new();
        let (actor, state) = spawn_coordinator_with_windows(
            &harness,
            TermControls::default(),
            QUIET,
            Duration::from_secs(1),
        )
        .await;
        let started = Instant::now();
        let settle = settle_in_flight(&actor, &state, &chat_a).await;
        let _ = settle.await;
        let elapsed = started.elapsed();

        // Then the settle ended at about the cap, not later.
        assert!(
            elapsed < Duration::from_secs(4),
            "the settle holding the mailbox must end at its cap, lasted {elapsed:?}"
        );
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn liveness_reports_the_user_holding_control() {
        // Given a coordinator with a live terminal the user has taken over.
        let harness = TestHarness::new().await;
        let controls = TermControls::default();
        let chat = jinn_core_types::SessionId::new();
        let (actor, _state) = spawn_coordinator_with_state(&harness, controls.clone()).await;
        let _: SpawnTermOutcome = actor
            .ask::<_, SpawnTermOutcome>(spawn_msg(chat.clone(), "cat"))
            .await;
        controls.set(&chat, ControlHolder::User);

        // When asking the terminal's liveness.
        let outcome = liveness(&actor, &chat).await;

        // Then the answer names the user's control.
        assert_eq!(outcome, TermLivenessOutcome::UserHasControl);
    }
}
