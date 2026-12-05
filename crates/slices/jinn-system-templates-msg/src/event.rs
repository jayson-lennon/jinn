use jinn_slices::BusMessage;
use serde::{Deserialize, Serialize};

use crate::SystemTemplate;

/// The system-templates directory scan completed.
///
/// Published at activation and on every resource change; the session actor
/// replaces the catalog cell and rewrites every live session whose selected
/// template stopped resolving.
#[derive(Debug, Clone, Serialize, Deserialize, trouper::schema::Event)]
#[schema(description = "System-template directory scan completed.")]
pub struct SystemTemplatesLoaded {
    /// The scanned templates, sorted by name.
    pub templates: Vec<SystemTemplate>,
    /// Error message if scanning failed, `None` on success.
    pub error: Option<String>,
}

impl BusMessage for SystemTemplatesLoaded {}
