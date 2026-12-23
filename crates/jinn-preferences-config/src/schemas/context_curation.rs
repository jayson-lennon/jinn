//! The `[context_curation]` umbrella — which strategy clears the context.
//!
//! Every other key under `[context_curation]` belongs to a child section
//! (`auto_prune`, `handoff_compaction`, `continuation`). This struct owns
//! the one key the umbrella itself carries: the strategy selector. The
//! selected strategy's section is the only one the gate reads; the other
//! is left inert, whatever its trigger says.

use serde::{Deserialize, Serialize};

use jinn_config::Configurable as _;

use super::{ContinuationConfig, HandoffCompactionConfig};

/// Which strategy clears the context when accumulated work passes its
/// trigger.
///
/// Serialized in `snake_case`, so the TOML value is the section's own name.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContextCurationStrategy {
    /// The session model writes a handoff recap in-conversation; the
    /// context then folds down to pins and the recap. The default, so an
    /// existing `jinn.toml` with no `strategy` key reads identically.
    #[default]
    HandoffCompaction,
    /// The context is cleared outright — every non-pinned entry excluded,
    /// nothing summarized — and the model continues the session by its id,
    /// gathering what it needs from the transcript with tools.
    Continuation,
}

impl ContextCurationStrategy {
    /// The section name this strategy reads its trigger from.
    #[must_use]
    pub fn section_key(self) -> &'static str {
        match self {
            Self::HandoffCompaction => HandoffCompactionConfig::KEY,
            Self::Continuation => ContinuationConfig::KEY,
        }
    }
}

/// The `[context_curation]` table's own keys.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextCurationConfig {
    /// Which strategy the gate consults. Defaults to handoff compaction.
    #[serde(default)]
    pub strategy: ContextCurationStrategy,
}

impl ContextCurationConfig {
    /// The selected strategy's work-token fire line, or `None` when
    /// nothing should fire: the selected section carries no trigger.
    ///
    /// The unselected section is never read. The returned strategy names
    /// which gate owns the fire, so a caller never has to re-derive it.
    #[must_use]
    pub fn selected_trigger(
        &self,
        handoff: &HandoffCompactionConfig,
        continuation: &ContinuationConfig,
    ) -> Option<(ContextCurationStrategy, u32)> {
        match self.strategy {
            ContextCurationStrategy::HandoffCompaction => handoff
                .resolve_trigger()
                .map(|trigger| (ContextCurationStrategy::HandoffCompaction, trigger)),
            ContextCurationStrategy::Continuation => continuation
                .resolve_trigger()
                .map(|trigger| (ContextCurationStrategy::Continuation, trigger)),
        }
    }
}

impl jinn_config::Configurable for ContextCurationConfig {
    const KEY: &'static str = "context_curation";
}

#[cfg(test)]
#[path = "context_curation_tests.rs"]
mod tests;
