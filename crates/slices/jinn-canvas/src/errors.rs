//! Serve-path errors for the canvas slice.
//!
//! Every variant is stop-and-report: the canvas actor never degrades a
//! refusal into a fallback silently. The failure sentence a serve reply
//! carries is the variant's detail line plus its [`CanvasServeError::fix`]
//! remedy, so the tool result that surfaces it names both the cause and
//! the way out.

use wherror::Error;

/// Failures raised by the canvas serve path.
#[derive(Debug, Error)]
#[error(debug)]
pub enum CanvasServeError {
    /// The requested artifact file does not exist or is a directory.
    ArtifactMissing,
    /// The artifact could not be read from disk (canonicalize failed).
    ArtifactRead,
    /// The web UI has not bound a listener yet, so there is no origin to
    /// build a canvas URL from.
    NoWebUiBind,
}

impl CanvasServeError {
    /// The one-line fix sentence the serve reply carries beneath the
    /// cause, so every failure surfaces its remedy with it.
    #[must_use]
    pub fn fix(&self) -> &'static str {
        match self {
            Self::ArtifactMissing => "pass the path of an existing HTML file to serve",
            Self::ArtifactRead => "check the file's permissions and try again",
            Self::NoWebUiBind => {
                "the web UI's [webui] bind must be live before a canvas can be served; \
                 start jinn with the web UI enabled and call the canvas tool again"
            }
        }
    }
}
