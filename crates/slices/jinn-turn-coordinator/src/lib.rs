//! The turn coordinator slice — the one actor that owns a turn's lifecycle.
//!
//! A turn is everything between a user's message landing and the harness
//! reporting how it ended: the dispatches, the tool loop's rounds, the
//! retries a watchdog schedules, the cancel a person presses, and the
//! settle that reports the outcome. This slice hosts the trouper
//! [`ServiceActor`] that decides every one of those steps — the
//! [`CoordinatorActor`] — and nothing else decides them.
//!
//! # Single authority, without exception
//!
//! The coordinator is the only caller of every `TurnLedger` write (mint,
//! register, ack, close, begin-cancel, finish, remove), the only publisher
//! of `SendToLlmProvider`, `TurnCompleted`, and the synthesized
//! `StreamCompleted(Canceled)`, and the only holder of a turn's lifecycle
//! flags (a pending handoff or continuation, a requested cancel drain, a
//! disabled tool loop). The turn ledger stays the admission authority it
//! always was — identity and work-set emptiness are order-independent
//! facts, not decisions — and the coordinator is the one actor that writes
//! to it.
//!
//! # Two actors, one seam
//!
//! The coordinator never writes a chat entry. Every history mutation a
//! lifecycle decision needs — a settlement's `Idle` projection, a retry's
//! rewind, a give-up's queue drain, a handoff gate's nudge — is a command
//! in `jinn-turn-coordinator-msg`, addressed to the session actor, which
//! remains the only writer of chat history. The session actor performs the
//! surgery and persists; the coordinator adjudicates and publishes.
//!
//! # Turn identity on every control
//!
//! Every message that can start, resume, retry, register work into, or end
//! a turn carries the `TurnToken` it names. A non-zero token that is not
//! the live turn is dropped at debug: a watchdog's retry landing after a
//! cancel, a cascade reaching a child that finished. A zero token names
//! the live turn whatever it is — what a person pressing escape means, and
//! what every publisher without the ledger in scope sends.

pub mod coordinator_actor;
pub mod handlers;
pub mod turns;

use jinn_slices::SliceHost;

/// Activates the slice: spawns the coordinator on trouper.
///
/// The actor's `.handles` declarations are the readiness point: a publish
/// after this call resolves cannot be missed. Spawned after the session
/// actor (whose surgery commands the coordinator consumes) and before the
/// inference actor (whose dispatches the coordinator publishes).
///
/// # Panics
///
/// Panics are none today — spawn owns the declaration; a failed
/// declaration would abort launch rather than leave a turn's lifecycle
/// decisions unowned.
pub fn activate(
    host: &mut SliceHost<'_, jinn_slices::RenderFacts>,
    state: jinn_kernel::common::state::State,
    services: jinn_kernel::Services,
    handoff_prompt: String,
) {
    let _path =
        coordinator_actor::CoordinatorActor::spawn(host.system(), state, services, handoff_prompt);
}
