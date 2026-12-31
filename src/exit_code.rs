//! The process exit code a mode asks for.
//!
//! [`ExitCode`] is the one piece of headless mode that exists in every build
//! profile: `App::dispatch` and [`crate::runner::Runner::run`] return it, and
//! a public signature must not change shape between debug and release. Only
//! the headless mode that *produces* a non-`None` code is debug-only.

/// The process exit code a `send-chat` run exits with.
///
/// In release builds nothing produces this, so `dispatch` always yields
/// `None` there and the process exits 0.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExitCode(pub i32);
