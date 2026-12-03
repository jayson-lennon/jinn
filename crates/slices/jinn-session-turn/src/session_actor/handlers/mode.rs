//! Freehand mode toggle — the session-owned flip between Freehand and
//! behavioral mode.
//!
//! The flag lives on the session profile, so the only work here is: write
//! it under the session lock, then persist. Nothing else changes at the
//! moment of the flip — the next dispatch reads the flag when it assembles
//! the prompt and decides whether to write the transcript, which is the
//! same read every other Freehand-aware site performs.

use jinn_kernel::common::actor_deps::BusPublish;
use jinn_session_history_msg::SetFreehand;
use jinn_session_store_msg::PersistSession;

use super::super::SessionPersistenceActor;

impl SessionPersistenceActor {
    /// Flips the session's Freehand flag and persists the profile.
    ///
    /// The flip is unconditional on phase: a user toggling the mode mid-turn
    /// is a legitimate request, and the next dispatch — user-origin or
    /// continuation — is the point the flag takes effect.
    pub(in crate::session_actor) async fn handle_set_freehand(&self, payload: &SetFreehand) {
        let changed = self.state.with_session(|view| {
            let Some(session) = view.session.map().get_mut(&payload.session_id) else {
                return false;
            };
            let profile = session.profile_mut();
            if profile.freehand == payload.enabled {
                return false;
            }
            profile.freehand = payload.enabled;
            true
        });
        if !changed {
            return;
        }
        tracing::info!(
            session_id = %payload.session_id,
            freehand = payload.enabled,
            "session mode switched"
        );
        self.publish(PersistSession {
            session_id: payload.session_id.clone(),
        })
        .await;
    }
}

#[cfg(test)]
mod tests {
    #![allow(
        clippy::expect_used,
        clippy::panic,
        clippy::unreachable,
        clippy::indexing_slicing,
        reason = "test code"
    )]
    use jinn_kernel::common::app_state::AppState;
    use jinn_kernel::common::services::BusAudit;
    use jinn_kernel::common::state::State;
    use jinn_session_history_msg::SetFreehand;

    use super::super::super::SessionPersistenceActor;

    async fn create_actor() -> (SessionPersistenceActor, State, BusAudit) {
        let state = State::new(AppState::default_with_scope_focus());
        let (actor, audit) = super::super::super::helpers::test_actor_recording().await;
        let actor = SessionPersistenceActor {
            state: state.clone(),
            ..actor
        };
        (actor, state, audit)
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn set_freehand_true_flips_the_flag() {
        // Given an idle behavioral session.
        let (actor, state, _audit) = create_actor().await;
        let session_id = state.read().active_session().session_id().clone();

        // When switching the session to Freehand mode.
        actor
            .handle_set_freehand(&SetFreehand {
                session_id: session_id.clone(),
                enabled: true,
            })
            .await;

        // Then the profile's Freehand flag is on.
        assert!(state.read().active_session().profile().freehand);
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn set_freehand_false_clears_the_flag() {
        // Given an idle session already in Freehand mode.
        let (actor, state, _audit) = create_actor().await;
        let session_id = {
            let mut guard = state.write();
            let session = guard.active_session_mut();
            session.profile_mut().freehand = true;
            session.session_id().clone()
        };

        // When switching back to behavioral mode.
        actor
            .handle_set_freehand(&SetFreehand {
                session_id,
                enabled: false,
            })
            .await;

        // Then the flag is off.
        assert!(!state.read().active_session().profile().freehand);
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn set_freehand_persists_the_session() {
        // Given an idle behavioral session with a fresh recording bus.
        let (actor, state, audit) = create_actor().await;
        let session_id = state.read().active_session().session_id().clone();

        // When switching to Freehand mode.
        actor
            .handle_set_freehand(&SetFreehand {
                session_id,
                enabled: true,
            })
            .await;

        // Then the session was persisted.
        assert!(audit.contains_name("PersistSession"));
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn set_freehand_to_the_current_mode_persists_nothing() {
        // Given an idle behavioral session.
        let (actor, state, audit) = create_actor().await;
        let session_id = state.read().active_session().session_id().clone();

        // When "switching" to behavioral mode, which is already active.
        actor
            .handle_set_freehand(&SetFreehand {
                session_id,
                enabled: false,
            })
            .await;

        // Then nothing is persisted.
        assert!(!audit.contains_name("PersistSession"));
    }
}
