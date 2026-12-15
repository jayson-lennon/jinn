//! Message channel for the TUI event loop.
//!
//! Provides a unified message type that merges crossterm terminal events,
//! the poll thread's scheduled redraws, and commands into a single stream.

pub mod handler;
pub mod sender;

pub use sender::MsgSender;

/// A unified message from any source.
///
/// Merges crossterm terminal events, scheduled redraws,
/// and commands (from key handling or actors) into a single stream
/// consumed by the main event loop.
pub enum Msg {
    /// A frame is owed: something that renders changed, or a spinner on
    /// screen needs advancing.
    ///
    /// Sent only by the poll thread, and only when the draw schedule says
    /// so — never on a timer. An idle jinn receives none.
    Redraw,
    /// A crossterm terminal event (key press, resize, etc.).
    Input(crossterm::event::Event),
}

impl std::fmt::Debug for Msg {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Redraw => f.write_str("Redraw"),
            Self::Input(e) => f.debug_tuple("Input").field(e).finish(),
        }
    }
}
