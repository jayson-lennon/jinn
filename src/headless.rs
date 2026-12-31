//! Headless application state.
//!
//! [`HeadlessApp`] owns the processing pipeline for non-interactive mode.
//! It receives commands, submits them to the core, and shuts down gracefully.
//! `send-chat` runs its one turn to completion before the shutdown — a
//! [`TurnCompletionListener`] spawned ahead of the enqueue hands the turn's
//! terminal outcome back over a oneshot — and prints the transcript the way
//! `script` does, so a non-interactive caller reads the answer, not just
//! the echo of its own message.
//!
//! The [`ExitCode`] a `send-chat` run yields is defined in
//! [`crate::exit_code`], so the public signatures that name it keep the
//! same shape in release builds, where this module does not exist.

use error_stack::{Report, ResultExt};
use jinn_chat_input_msg::EnqueueUserMessage;
use jinn_core_types::SessionId;
use jinn_kernel::IntentHandler;
use jinn_kernel::common::services::Services;
use jinn_kernel::{AppCore, Bridge, ChatEntry};
use jinn_session_msg::{TurnCompleted, TurnOutcome};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use tokio::sync::oneshot;
use trouper::actor::{ActorPath, MsgHandler, ServiceActor};
use trouper::context::MsgCtx;
use trouper::registry::RegistryError;
use wherror::Error;

use crate::exit_code::ExitCode;

/// How long `send-chat` waits for its turn to end before giving up. A
/// turn that runs tool loops can legitimately take minutes; this is the
/// bound on a turn that never starts or never settles.
pub const SEND_CHAT_TURN_TIMEOUT: Duration = Duration::from_secs(600);

/// Error type for headless operations.
#[derive(Debug, Error)]
#[error(debug)]
pub struct HeadlessError;

/// How `send-chat`'s turn ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SendChatOutcome {
    /// The turn ended on its own with this outcome.
    Ended(TurnOutcome),
    /// No terminal outcome arrived within [`SEND_CHAT_TURN_TIMEOUT`].
    TimedOut,
}

impl ExitCode {
    /// The code for a `send-chat` run: 0 when the turn completed without
    /// an error, 1 when it ended in an error or never completed.
    #[must_use]
    pub fn for_send_chat(outcome: SendChatOutcome) -> Self {
        match outcome {
            SendChatOutcome::Ended(TurnOutcome::Error) | SendChatOutcome::TimedOut => Self(1),
            SendChatOutcome::Ended(_) => Self(0),
        }
    }
}

/// A one-shot actor that forwards the first **terminal** `TurnCompleted`
/// for one session over a oneshot and stops itself.
///
/// `RuleIntercepted` and `LoopRetried` arrive on the same event but rewind
/// and re-dispatch the turn rather than end it, so they are passed over.
/// A closed channel — the waiter's future was dropped — is the abort path,
/// noticed on the next bus traffic. Modelled on the remote slice's
/// `/run` completion listener: the spawn is the readiness point, so a
/// completion cannot slip past the subscription.
pub struct TurnCompletionListener {
    session_id: SessionId,
    completion: Option<oneshot::Sender<TurnOutcome>>,
}

impl ServiceActor for TurnCompletionListener {
    #[expect(
        clippy::unused_async_trait_impl,
        reason = "ServiceActor::init is async by trait contract; this impl never awaits"
    )]
    async fn init(_args: &trouper::json::Json) -> Result<Self, Report<RegistryError>> {
        // Never called: spawned via `init_with` (typed deps cannot ride
        // JSON args).
        Err(Report::new(RegistryError::InvalidSpec)
            .attach("TurnCompletionListener spawns via init_with"))
    }
}

impl TurnCompletionListener {
    /// Spawns the listener for `session_id` onto the system. Returns only
    /// after the subscription is live: the caller publishes the enqueue
    /// only after this call, closing the event-ordering race.
    pub fn spawn(
        system: &trouper::system::ActorSystem,
        session_id: &SessionId,
    ) -> oneshot::Receiver<TurnOutcome> {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let path = ActorPath::new(format!(
            "jinn.headless.turn-completion-listener.{}",
            SEQ.fetch_add(1, Ordering::SeqCst)
        ));
        let (tx, rx) = oneshot::channel();
        trouper::builder::spawn_service_builder::<Self>(system)
            .at(path)
            .init_with({
                let session_id = session_id.clone();
                move || {
                    let session_id = session_id.clone();
                    Box::pin(async move {
                        Ok(Self {
                            session_id,
                            completion: Some(tx),
                        })
                    })
                }
            })
            .handles::<TurnCompleted>()
            .mailbox(64, trouper::inbox::OverloadPolicy::Block)
            .start();
        rx
    }
}

impl MsgHandler<TurnCompleted> for TurnCompletionListener {
    async fn handle(&mut self, msg: &TurnCompleted, ctx: &mut MsgCtx<'_>) {
        if self
            .completion
            .as_ref()
            .is_none_or(oneshot::Sender::is_closed)
        {
            ctx.stop_self();
            return;
        }
        if msg.session_id != self.session_id || !msg.outcome.is_terminal() {
            return;
        }
        if let Some(completion) = self.completion.take() {
            let _ = completion.send(msg.outcome);
        }
        ctx.stop_self();
    }
}

/// Headless application state.
///
/// Owns an [`AppCore`] for non-interactive command processing.
/// Commands are submitted and results can be inspected after shutdown.
pub struct HeadlessApp {
    /// Application core (state, message channel).
    core: AppCore,
    /// Services container — holds the root supervisor for shutdown.
    services: Services,
    /// The `send-chat` turn's completion, awaited by [`Self::wait_for_turn_and_exit_code`].
    turn_completion: Option<oneshot::Receiver<TurnOutcome>>,
}

impl HeadlessApp {
    /// Creates a new headless app with the given core and services.
    #[must_use]
    pub fn new(core: AppCore, services: Services) -> Self {
        Self {
            core,
            services,
            turn_completion: None,
        }
    }

    /// Returns the trouper system handle, for the graceful shutdown
    /// sweep at exit.
    #[must_use]
    pub fn trouper_system(&self) -> trouper::system::ActorSystem {
        self.services.trouper_system.clone()
    }

    /// Sends a chat message through the core pipeline, and arms the wait
    /// for its turn to end.
    ///
    /// The completion listener is spawned **before** the message is
    /// enqueued, so the turn's terminal outcome cannot land before
    /// anything is listening for it. [`Self::wait_for_turn_and_exit_code`] returns it.
    ///
    /// # Errors
    ///
    /// Returns an error if the message cannot be sent.
    pub fn send_chat(&mut self, message: &str) -> Result<(), Report<HeadlessError>> {
        let session_id = {
            let state = self.core.state.read();
            state.session.active_session_id().clone()
        };
        // The listener's spawn needs a runtime context (trouper's `.start()`
        // enters the tokio context), and this runs on the main thread; the
        // services' handle supplies one for the spawn alone. The enqueue goes
        // out only once the subscription is live.
        self.turn_completion = Some({
            let _guard = self.services.handle.enter();
            TurnCompletionListener::spawn(&self.services.trouper_system, &session_id)
        });
        self.core
            .bridge
            .send(Bridge::publish_closure(EnqueueUserMessage {
                session_id,
                entry: ChatEntry::user(message.to_owned()),
                human_typed: false,
            }))
            .change_context(HeadlessError)
            .attach("failed to send chat command")
    }

    /// Waits, on the services' runtime handle, for a `send-chat` turn to
    /// end, and returns the exit code it asks for. `None` when no
    /// `send-chat` was run — a `script` or bare run never waited on a turn.
    ///
    /// Must be called from outside the tokio runtime. Blocks the calling
    /// thread until the terminal `TurnCompleted` arrives or
    /// [`SEND_CHAT_TURN_TIMEOUT`] elapses; a turn that never starts or
    /// never settles exits 1 with the reason on stderr.
    #[expect(
        clippy::print_stderr,
        reason = "a send-chat turn that never completed is one sentence on stderr before the process exits; no TUI exists"
    )]
    pub fn wait_for_turn_and_exit_code(&mut self) -> Option<ExitCode> {
        let receiver = self.turn_completion.take()?;
        let outcome = match self
            .services
            .handle
            .block_on(async { tokio::time::timeout(SEND_CHAT_TURN_TIMEOUT, receiver).await })
        {
            Ok(Ok(outcome)) => SendChatOutcome::Ended(outcome),
            Ok(Err(_recv_err)) => SendChatOutcome::TimedOut,
            Err(_elapsed) => SendChatOutcome::TimedOut,
        };
        if outcome == SendChatOutcome::TimedOut {
            eprintln!(
                "the turn did not complete within {}s",
                SEND_CHAT_TURN_TIMEOUT.as_secs()
            );
        }
        Some(ExitCode::for_send_chat(outcome))
    }

    /// Runs a keystroke script through the keymap → command → bus → component pipeline.
    ///
    /// Each non-empty, non-comment line read from `reader` is parsed as a key
    /// sequence by [`parse_script`]. Keys are fed to the which-key state machine,
    /// which resolves them to commands. Commands are submitted to `AppCore`.
    ///
    /// # Errors
    ///
    /// Returns an error if the script content cannot be read or a command cannot
    /// be sent.
    pub fn run_script<R>(&mut self, mut reader: R) -> Result<(), Report<HeadlessError>>
    where
        R: std::io::Read,
    {
        let mut which_key = {
            let keymap = jinn_tui::keymap::init();
            jinn_tui::app::WhichKeyInstance::new(keymap, jinn_tui::Scope::Normal)
        };

        let lines = {
            let leader = jinn_kernel::KeyEvent {
                key: jinn_kernel::Key::Char('\\'),
                modifiers: jinn_kernel::Modifiers::none(),
            };
            let mut content = String::new();
            reader
                .read_to_string(&mut content)
                .change_context(HeadlessError)
                .attach("failed to read script content")?;

            parse_script(&content, &leader)
        };

        for keys in lines {
            for key in keys {
                let state_read = self.core.state.read();
                let scope = jinn_tui::app::scope_for_focus(&state_read.frontend.scope());
                drop(state_read);
                which_key.set_scope(scope);

                if let Some(intent) =
                    jinn_tui::keymap_gen::handle_key_with_shift_fallback(&mut which_key, key)
                {
                    // Process the intent through the IntentHandler.
                    let mut state = self.core.state.write();
                    let result = IntentHandler::handle(
                        &intent,
                        &mut state,
                        &self.services.slices,
                        &self.services.key_routes,
                        &self.services.config,
                    );
                    drop(state);

                    // Send resulting messages to bus.
                    for closure in result.messages {
                        let _ = self.core.bridge.send(closure);
                    }
                }
            }
        }

        Ok(())
    }

    /// Prints the chat history to the log for visibility.
    pub fn print_history(&self) {
        let state = self.core.state.read();
        for entry in state.active_session().history() {
            tracing::info!("{entry:?}");
        }
    }

    /// Prints the session's transcript to stdout, one line per entry:
    /// `[kind] text`. The `send-chat` answer a non-interactive caller
    /// reads; `script` keeps the log-line form in [`Self::print_history`].
    #[expect(
        clippy::print_stdout,
        reason = "the headless send-chat command's transcript IS the process output; no TUI exists"
    )]
    pub fn print_transcript(&self) {
        let state = self.core.state.read();
        for entry in state.active_session().history() {
            println!("[{}] {}", entry.kind_str(), entry.text());
        }
    }

    /// Shuts down the actor system gracefully.
    ///
    /// Runs the trouper graceful sweep (drain + on_stop hooks + store
    /// flush), hard-capped at a 10-second deadline.
    pub fn shutdown(&self) {
        let system = self.services.trouper_system.clone();
        let result = self.services.handle.block_on(async {
            tokio::time::timeout(
                Duration::from_secs(20),
                system.shutdown_graceful(Duration::from_secs(10)),
            )
            .await
        });
        if result.is_err() {
            tracing::warn!("headless actor shutdown timed out after 20s; proceeding");
        }
    }
}

/// Parses a script's content into a list of key sequences.
///
/// Each non-empty, non-comment line is parsed into a `Vec<KeyEvent>` via
/// [`ratatui_which_key::parse_key_sequence`]. Blank lines and lines starting
/// with `#` are skipped. Returns one `Vec<KeyEvent>` per non-skipped line.
pub fn parse_script(
    content: &str,
    leader: &jinn_kernel::KeyEvent,
) -> Vec<Vec<jinn_kernel::KeyEvent>> {
    content
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(|line| ratatui_which_key::parse_key_sequence(line, leader))
        .collect()
}

#[cfg(test)]
mod tests {
    #![allow(
        clippy::indexing_slicing,
        reason = "test code: fixture vectors with known lengths"
    )]

    use jinn_kernel::{Key, KeyEvent, Modifiers};

    use super::*;

    fn leader() -> KeyEvent {
        KeyEvent {
            key: Key::Char('\\'),
            modifiers: Modifiers::none(),
        }
    }

    #[rstest::rstest]
    fn parse_script_single_key() {
        // Given a script holding a single key.
        let script = "a";

        // When parsing the script.
        let result = parse_script(script, &leader());

        // Then it yields one key sequence.
        assert_eq!(result.len(), 1);
        // And the sequence holds one key.
        assert_eq!(result[0].len(), 1);
    }

    #[rstest::rstest]
    fn parse_script_ignores_blank_lines() {
        // Given a script whose second line is blank.
        let script = "a\n\nb";

        // When parsing the script.
        let result = parse_script(script, &leader());

        // Then the blank line is dropped, leaving two key sequences.
        assert_eq!(result.len(), 2);
    }

    #[rstest::rstest]
    fn parse_script_ignores_comments() {
        // Given a script with a comment line between two key lines.
        let script = "a\n# comment\nb";

        // When parsing the script.
        let result = parse_script(script, &leader());

        // Then the comment is dropped, leaving two key sequences.
        assert_eq!(result.len(), 2);
    }

    #[rstest::rstest]
    #[case(TurnOutcome::Succeeded, 0)]
    #[case(TurnOutcome::Canceled, 0)]
    #[case(TurnOutcome::Error, 1)]
    fn an_ended_turn_exits_by_its_outcome(#[case] outcome: TurnOutcome, #[case] expected: i32) {
        // Given a `send-chat` turn that ended with this outcome.
        // When asking for the exit code.
        let code = ExitCode::for_send_chat(SendChatOutcome::Ended(outcome));

        // Then only an error exits non-zero.
        assert_eq!(code.0, expected);
    }

    #[rstest::rstest]
    #[test]
    fn a_turn_that_never_completed_exits_one() {
        // Given a turn that timed out.
        // When asking for the exit code.
        let code = ExitCode::for_send_chat(SendChatOutcome::TimedOut);

        // Then it exits 1.
        assert_eq!(code.0, 1);
    }
}
