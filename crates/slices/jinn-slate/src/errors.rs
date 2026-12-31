//! Serve-path errors for the slate slice.
//!
//! Every variant is stop-and-report: the slate actor never degrades a
//! refusal into a fallback silently. The failure sentence a serve reply
//! carries is the variant's detail line plus its [`fix`] remedy, so the
//! tool result that surfaces it names both the cause and the way out.

use wherror::Error;

/// Failures raised by the slate serve path.
#[derive(Debug, Error)]
#[error(debug)]
pub enum SlateServeError {
    /// The requested artifact file does not exist or is a directory.
    ArtifactMissing,
    /// The artifact could not be read from disk (canonicalize failed).
    ArtifactRead,
    /// The web UI has not bound a listener yet, so there is no origin to
    /// build a slate URL from.
    NoWebUiBind,
    /// The directory watcher could not be established: the slate serves,
    /// but live reload cannot be armed for it.
    WatcherEstablish,
}

impl SlateServeError {
    /// The one-line fix sentence the serve reply carries beneath the
    /// cause, so every failure surfaces its remedy with it.
    #[must_use]
    pub fn fix(&self) -> &'static str {
        match self {
            Self::ArtifactMissing => "pass the path of an existing HTML file to serve",
            Self::ArtifactRead => "check the file's permissions and try again",
            Self::NoWebUiBind => {
                "the web UI's [webui] bind must be live before a slate can be served; \
                 start jinn with the web UI enabled and call the slate tool again"
            }
            Self::WatcherEstablish => {
                "check the artifact directory's permissions; serving continues without live reload"
            }
        }
    }
}
