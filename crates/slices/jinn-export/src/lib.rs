//! The export slice — writes a session to a single self-contained file.
//!
//! The `/export` slash command publishes [`jinn_export_msg::ExportSessionToFile`]
//! with the session and whatever path the user typed; the remote slice's
//! `POST /export` publishes the same command for a caller that is not the
//! chat. Either way this slice picks the format from the resolved path's
//! extension, renders the session, and writes the file — then reports the
//! outcome back into the chat: a transient notice naming the file on success,
//! an `Error` entry on failure. Over the bus it also publishes exactly one of
//! [`jinn_export_msg::ExportCompleted`] or [`jinn_export_msg::ExportFailed`],
//! so a party that asked over the bus gets an answer it can await.
//!
//! Any known session exports, loaded or not: [`snapshot`] takes the session
//! from live state first and the session store second, so an archived chat
//! renders without being activated (which would unarchive it).
//!
//! Shape, in dependency order:
//!
//! - [`document`] projects a `SessionSnapshot` into a format-neutral
//!   [`document::ExportDocument`]. It names no output language.
//! - [`format`] holds the [`format::ExportFormat`] trait and the one
//!   extension-to-format resolver. Adding a format is one impl plus one arm.
//! - [`html`] and [`markdown`] are the two formats, each the only module that
//!   knows its own output language.
//! - [`snapshot`] finds the session to render, live state first, then the store.
//! - The destination rules (default-name ladder, `~`, relative paths) live in
//!   the contract crate and are re-exported here as [`path`], so the remote
//!   slice can apply the same rules without linking this slice.
//! - [`export_actor`] drives all of it, doing the slow parts on a blocking
//!   worker with the state lock released.
//!
//! The slice registers no cell, no scope, and no keybind: it owns no UI state
//! and is reached by typing `/export` or by asking the instance over the bus.

pub mod document;
pub mod export_actor;
pub mod format;
pub mod html;
pub mod markdown;
pub mod snapshot;

/// The destination rules, owned by the contract crate and re-exported so the
/// slice's own imports read as before the move.
pub use jinn_export_msg::path;

use jinn_kernel::Services;
use jinn_slices::RenderFacts;
use jinn_slices::SliceHost;

use crate::export_actor::ExportActor;
use crate::export_actor::ExportActorDeps;

/// Activates the slice: spawns the export actor on trouper (its
/// `.handles` declaration is the readiness point).
///
/// `services` carries the session store the actor reads a session that is
/// not in memory from. It is taken by value like every other slice's copy:
/// the container is cheap to clone and each clone shares one store.
///
/// Nothing else is registered — the slice has no cell, no overlay, and no
/// route rows, so this is the whole activation. The actor reports through the
/// message context's bus, which needs no `Services` handle of its own.
pub fn activate(
    host: &mut SliceHost<'_, RenderFacts>,
    state: jinn_kernel::common::state::State,
    services: Services,
) {
    let _ = ExportActor::spawn(host.system(), ExportActorDeps { state, services });
}
