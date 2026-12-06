//! Headless application state.
//!
//! [`HeadlessApp`] owns the processing pipeline for non-interactive mode.
//! It receives commands, submits them to the core, and shuts down gracefully.

use error_stack::{Report, ResultExt};
use jinn_chat_input_msg::EnqueueUserMessage;
use jinn_kernel::IntentHandler;
use jinn_kernel::common::services::Services;
use jinn_kernel::{AppCore, Bridge, ChatEntry};
use std::time::Duration;
use wherror::Error;

/// Error type for headless operations.
#[derive(Debug, Error)]
#[error(debug)]
pub struct HeadlessError;

/// Headless application state.
///
/// Owns an [`AppCore`] for non-interactive command processing.
/// Commands are submitted and results can be inspected after shutdown.
pub struct HeadlessApp {
    /// Application core (state, message channel).
    core: AppCore,
    /// Services container — holds the root supervisor for shutdown.
    services: Services,
}

impl HeadlessApp {
    /// Creates a new headless app with the given core and services.
    #[must_use]
    pub fn new(core: AppCore, services: Services) -> Self {
        Self { core, services }
    }

    /// Returns the trouper system handle, for the graceful shutdown
    /// sweep at exit.
    #[must_use]
    pub fn trouper_system(&self) -> trouper::system::ActorSystem {
        self.services.trouper_system.clone()
    }

    /// Sends a chat message through the core pipeline.
    ///
    /// # Errors
    ///
    /// Returns an error if the message cannot be sent.
    pub fn send_chat(&self, message: &str) -> Result<(), Report<HeadlessError>> {
        let session_id = {
            let state = self.core.state.read();
            state.session.active_session_id().clone()
        };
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
}
