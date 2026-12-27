//! Handoff and continuation: the two context-curation gates a turn passes.
//!
//! Both gates are dispatch decisions — they replace the request a
//! boundary was about to make with a recap or a cleared-context prompt —
//! so both live here. A gate reads three things: the selected strategy's
//! config, the session's honest work size, and the coordinator's own
//! flags (whether a gate is already in flight, whether the previous fold
//! or clear has seen new user work since). The history half of a fire —
//! marking pending, holding the replaced request, pushing the nudge or
//! marker — is a command to the session actor.

use jinn_core_types::SessionId;
use jinn_core_types::turn_identity::TurnToken;
use jinn_kernel::common::actor_deps::BusPublish;
use jinn_preferences_config::schemas::{
    ContextCurationConfig, ContextCurationStrategy, ContinuationConfig, HandoffCompactionConfig,
};
use jinn_turn_coordinator_msg::{Boundary, FireContinuation, FireHandoff};

use super::super::coordinator_actor::CoordinatorActor;

/// The handoff gate's decision for one model-request boundary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GateDecision {
    /// Fire: replace the pending request with the handoff turn.
    Fire,
    /// Below the trigger, disabled, or no honest size — dispatch normally.
    Pass,
}

/// The continuation gate's decision for one model-request boundary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContinuationDecision {
    /// Fire: replace the pending request with the continuation prompt.
    Fire,
    /// Below the trigger, disabled, or no honest size — dispatch normally.
    Pass,
}

/// Evaluates the handoff gate: fires when the estimated work — the
/// assembled estimate minus the constant floor — meets the configured
/// trigger. `None` work size is a pass, never a guess.
#[must_use]
pub fn evaluate_handoff_gate(
    config: &HandoffCompactionConfig,
    work_size: Option<u32>,
) -> GateDecision {
    let Some(trigger) = config.resolve_trigger() else {
        return GateDecision::Pass;
    };
    let Some(work) = work_size else {
        return GateDecision::Pass;
    };
    if work >= trigger {
        GateDecision::Fire
    } else {
        GateDecision::Pass
    }
}

/// Evaluates the continuation gate against the same work size.
#[must_use]
pub fn evaluate_continuation_gate(
    config: &ContinuationConfig,
    work_size: Option<u32>,
) -> ContinuationDecision {
    let Some(trigger) = config.resolve_trigger() else {
        return ContinuationDecision::Pass;
    };
    let Some(work) = work_size else {
        return ContinuationDecision::Pass;
    };
    if work >= trigger {
        ContinuationDecision::Fire
    } else {
        ContinuationDecision::Pass
    }
}

/// The nudge content a handoff fire pushes: the recap prompt verbatim, as
/// the paper's own preamble instructs.
#[must_use]
pub fn build_handoff_nudge(recap_prompt: &str) -> String {
    recap_prompt.to_owned()
}

/// Renders the continuation prompt, addressing every `{session_id}`.
#[must_use]
pub fn build_continuation_prompt(template: &str, session_id: &SessionId) -> String {
    template.replace("{session_id}", &session_id.to_string())
}

/// Point-of-use prompt names and the shipped continuation fallback.
const HANDOFF_PROMPT_FILE: &str = "_handoff.md";
const CONTINUATION_PROMPT_FILE: &str = "_continuation.md";
static SHIPPED_CONTINUATION_PROMPT: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../../res/prompts/_continuation.md"
));

impl CoordinatorActor {
    /// The handoff section, when `[context_curation]`'s strategy selects it.
    fn selected_handoff_config(&self) -> Option<HandoffCompactionConfig> {
        let curation = self
            .services
            .config
            .get::<ContextCurationConfig>()
            .unwrap_or_default();
        (curation.strategy == ContextCurationStrategy::HandoffCompaction).then(|| {
            (*self
                .services
                .config
                .get::<HandoffCompactionConfig>()
                .unwrap_or_default())
            .clone()
        })
    }

    /// The continuation section, when the strategy selects it.
    fn selected_continuation_config(&self) -> Option<ContinuationConfig> {
        let curation = self
            .services
            .config
            .get::<ContextCurationConfig>()
            .unwrap_or_default();
        (curation.strategy == ContextCurationStrategy::Continuation).then(|| {
            (*self
                .services
                .config
                .get::<ContinuationConfig>()
                .unwrap_or_default())
            .clone()
        })
    }

    /// The recap prompt: the point-of-use load of `_handoff.md`, else the
    /// launch copy the coordinator was built with.
    fn current_handoff_prompt(&self) -> String {
        match jinn_common::system_resource::load_system_resource(
            HANDOFF_PROMPT_FILE,
            &self.services.paths.prompts_dir().as_marked_path(),
        ) {
            Ok(prompt) => prompt,
            Err(_) => self.handoff_prompt.clone(),
        }
    }

    /// The session persona's `<compaction>` handoff block, when it carries one.
    fn persona_handoff_prompt(&self, persona_name: &str) -> Option<String> {
        let cell = self
            .services
            .slices
            .reader::<jinn_persona_msg::Personas>(&jinn_persona_msg::personas_slot())?;
        cell.read()
            .persona(persona_name)
            .map(|persona| persona.handoff_prompt.clone())
            .filter(|prompt| !prompt.trim().is_empty())
    }

    /// The continuation prompt: the point-of-use load of `_continuation.md`, else the shipped copy.
    fn current_continuation_prompt(&self) -> String {
        jinn_common::system_resource::try_load_system_resource(
            CONTINUATION_PROMPT_FILE,
            &self.services.paths.prompts_dir().as_marked_path(),
        )
        .filter(|text| !text.trim().is_empty())
        .unwrap_or_else(|| SHIPPED_CONTINUATION_PROMPT.to_owned())
    }

    /// Whether a gate may fire at all: the previous fold or clear has seen a
    /// User or Intersession entry since, so a fire has something to act on.
    fn progress_since_last_fold(&self, session_id: &SessionId) -> bool {
        !self
            .state
            .read()
            .try_session(session_id)
            .is_some_and(jinn_kernel::ChatSessionState::folded_since_last_user_turn)
    }

    /// Evaluates the handoff gate and, when it fires, commands the history
    /// half and marks the coordinator's flags. Returns whether it fired.
    pub(crate) async fn handoff_nudge_if_gated(
        &self,
        session_id: &SessionId,
        turn: TurnToken,
        boundary: Boundary,
        held: Option<jinn_session_state::QueueItem>,
    ) -> bool {
        let Some(config) = self.selected_handoff_config() else {
            return false;
        };
        if self.turns.get(session_id).handoff_pending {
            return false;
        }
        if !self.progress_since_last_fold(session_id) {
            tracing::warn!(session_id = %session_id, "handoff refused: no User or Intersession entry since the previous fold");
            return false;
        }
        let work_size = self
            .state
            .read()
            .try_session(session_id)
            .and_then(jinn_kernel::ChatSessionState::work_size);
        if evaluate_handoff_gate(&config, work_size) != GateDecision::Fire {
            return false;
        }
        let persona_name = self
            .state
            .read()
            .try_session(session_id)
            .map_or_default(|s| s.persona_name().to_owned());
        let recap_prompt = self
            .persona_handoff_prompt(&persona_name)
            .unwrap_or_else(|| self.current_handoff_prompt());
        self.turns.with(session_id, |flags| {
            flags.handoff_pending = true;
            flags.handoff_continuation_owed = boundary == Boundary::MidLoop;
        });
        self.publish(FireHandoff {
            session_id: session_id.clone(),
            turn,
            boundary,
            recap_prompt,
            held,
        })
        .await;
        tracing::info!(session_id = %session_id, boundary = ?boundary, "handoff gate fired: dispatching recap turn, holding the pending request");
        true
    }

    /// Evaluates the continuation gate and, when it fires, commands the
    /// history half and marks the coordinator's flags. Returns whether it fired.
    pub(crate) async fn continuation_marker_if_gated(
        &self,
        session_id: &SessionId,
        turn: TurnToken,
        boundary: Boundary,
        lands_after_marker: Option<jinn_core_types::ChatEntry>,
    ) -> bool {
        let Some(config) = self.selected_continuation_config() else {
            return false;
        };
        if self.turns.get(session_id).continuation_pending {
            return false;
        }
        if !self.progress_since_last_fold(session_id) {
            tracing::warn!(session_id = %session_id, "continuation refused: no User or Intersession entry since the previous clear or fold");
            return false;
        }
        let work_size = self
            .state
            .read()
            .try_session(session_id)
            .and_then(jinn_kernel::ChatSessionState::work_size);
        if evaluate_continuation_gate(&config, work_size) != ContinuationDecision::Fire {
            return false;
        }
        self.turns.with(session_id, |flags| {
            flags.continuation_pending = true;
            flags.continuation_loop_owed = boundary == Boundary::MidLoop;
        });
        let prompt = build_continuation_prompt(&self.current_continuation_prompt(), session_id);
        self.publish(FireContinuation {
            session_id: session_id.clone(),
            turn,
            boundary,
            prompt,
            lands_after_marker,
        })
        .await;
        tracing::info!(session_id = %session_id, boundary = ?boundary, "continuation gate fired: context cleared, dispatching the continuation prompt");
        true
    }

    /// Commands the fold a successful recap owes, then clears both handoff
    /// flags — the fold owns the clear on the session side too.
    pub(crate) async fn run_handoff_fold(&self, session_id: &SessionId, turn: TurnToken) {
        self.publish(jinn_turn_coordinator_msg::RunHandoffFold {
            session_id: session_id.clone(),
            turn,
        })
        .await;
        self.turns.with(session_id, |flags| {
            flags.handoff_pending = false;
            flags.handoff_continuation_owed = false;
        });
    }
}
