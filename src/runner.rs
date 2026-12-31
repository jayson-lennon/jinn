//! Runner dispatch for TUI and headless modes.

use error_stack::{Report, ResultExt};

use crate::app::AppError;
#[cfg(debug_assertions)]
use crate::headless::HeadlessApp;

/// Mode-specific runner.
///
/// Each variant owns the state needed for its execution mode.
/// The [`Runner::run`] method delegates to the appropriate event loop and
/// returns the process exit code the mode asks for, when it asks for one:
/// a `send-chat` run exits 1 on an erroring or unstarted turn.
pub enum Runner {
    /// Terminal UI mode.
    Tui(Box<jinn_tui::TuiApp>),
    /// Headless (non-interactive) mode.
    #[cfg(debug_assertions)]
    Headless(Box<HeadlessApp>),
}

impl Runner {
    /// Returns the trouper system handle, for the graceful shutdown sweep
    /// at exit.
    ///
    /// Returns `None` in modes that don't have a trouper fabric.
    pub fn trouper_system(&self) -> Option<trouper::system::ActorSystem> {
        match self {
            Runner::Tui(app) => Some(app.services.trouper_system.clone()),
            #[cfg(debug_assertions)]
            Runner::Headless(app) => Some(app.trouper_system()),
        }
    }

    /// Runs the selected mode to completion.
    ///
    /// For TUI mode, runs the terminal event loop.
    /// For headless mode, waits for the `send-chat` turn to end when one
    /// was sent, prints the transcript, and shuts down.
    ///
    /// # Errors
    ///
    /// Returns an error if the runner fails.
    pub fn run(self) -> Result<Option<crate::exit_code::ExitCode>, Report<AppError>> {
        match self {
            Runner::Tui(app) => {
                jinn_tui::run(*app).change_context(AppError)?;
            }
            #[cfg(debug_assertions)]
            Runner::Headless(mut app) => {
                // A `send-chat` run waits for its turn before the sweep, so
                // the transcript printed after it is the whole turn.
                let exit_code = app.wait_for_turn_and_exit_code();
                app.shutdown();
                if exit_code.is_some() {
                    app.print_transcript();
                } else {
                    app.print_history();
                }
                return Ok(exit_code);
            }
        }
        Ok(None)
    }
}
