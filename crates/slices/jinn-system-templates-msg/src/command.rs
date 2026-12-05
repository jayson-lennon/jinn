use jinn_core_types::SessionId;
use jinn_slices::BusMessage;
use serde::{Deserialize, Serialize};

/// The user chose a system template for a session.
///
/// The choice runs through the session actor, never straight from the
/// picker: switching away from a self-editing template must revert a
/// pending transcript edit under the same write lock as adoption, so the
/// command is the only path that changes a session's selection.
#[derive(Debug, Clone, Serialize, Deserialize, trouper::schema::Command)]
#[schema(description = "Select the system template a session's prompt renders from.")]
pub struct SetSystemTemplate {
    /// The session whose selection changes.
    pub session_id: SessionId,
    /// The template's name — its file stem in `system-templates/`.
    pub name: String,
}

impl BusMessage for SetSystemTemplate {}
