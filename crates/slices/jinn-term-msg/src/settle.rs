//! Output settle detection: when a terminal's output has stopped changing
//! long enough that the agent can act on it.
//!
//! Pure decision functions only. The two windows themselves — how long the
//! screen must be unchanged, and how long a settle may run when it never is
//! — are the `[term]` section's, read live by the coordinator.

use std::time::Duration;

/// Whether the settle condition is met.
///
/// `quiet_for` is how long no output arrived; `waited` is the total time in
/// this settle wait. Settled when either bound is reached.
#[must_use]
pub fn should_settle(
    quiet_for: Duration,
    waited: Duration,
    quiet: Duration,
    cap: Duration,
) -> bool {
    quiet_for >= quiet || waited >= cap
}

/// The deadline for the quiet window, given the last output instant.
///
/// Encapsulated so the actor's select loop and tests share one definition of
/// "quiet deadline" instead of each recomputing it.
#[must_use]
pub fn quiet_deadline(last_output_at: std::time::Instant, quiet: Duration) -> std::time::Instant {
    last_output_at + quiet
}
