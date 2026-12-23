//! Context continuation configuration schema — the `jinn.toml`
//! `[context_curation.continuation]` section.
//!
//! Pure serde data. Context continuation: at each model-request boundary
//! whose accumulated *work* reaches the configured trigger, the session's
//! context is cleared — every non-pinned entry excluded — and the model is
//! asked to continue the session by its id, gathering what it needs from the
//! transcript with tools. Nothing is summarized and nothing is deleted.
//!
//! The section carries no switch of its own: `[context_curation]`'s
//! `strategy` key decides whether this strategy is the one the gate
//! reads. Unselected, the section is inert whatever its trigger says.

use serde::{Deserialize, Serialize};

/// Context continuation configuration.
///
/// # Behavior: Snapshot Read.
///
/// Re-read at each gate evaluation, so an edit applies at the next
/// model-request boundary.
///
/// The trigger is **work-relative**, the same measure the handoff gate
/// reads: assembled size minus the constant floor (system prompt, skills,
/// shipped tool schemas), i.e. the conversation content alone. Keeping the
/// two triggers on one measure lets a user move between the strategies
/// without re-tuning the number.
///
/// Serialized as `[context_curation.continuation]` in `jinn.toml`.
#[derive(Default, Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ContinuationConfig {
    /// The fire line in work tokens — assembled size minus the constant
    /// floor (system prompt, skills, shipped tool schemas). The continuation
    /// fires at the first model-request boundary whose estimated work
    /// meets or exceeds this count.
    ///
    /// Required for a firing regime. An unset value is a pass — the
    /// gate never fires an unbounded continuation.
    #[serde(default)]
    pub workset_trigger_tokens: Option<usize>,
}

impl ContinuationConfig {
    /// The work-token fire line, or `None` when unconfigured (no trigger
    /// set — a config from before this field resolves to nothing rather
    /// than guessing). Whether the gate consults this section at all is
    /// `[context_curation]`'s `strategy` key's decision.
    #[must_use]
    pub fn resolve_trigger(&self) -> Option<u32> {
        u32::try_from(self.workset_trigger_tokens?).ok()
    }
}

impl jinn_config::Configurable for ContinuationConfig {
    const KEY: &'static str = "context_curation.continuation";
}

#[cfg(test)]
#[path = "continuation_tests.rs"]
mod tests;
