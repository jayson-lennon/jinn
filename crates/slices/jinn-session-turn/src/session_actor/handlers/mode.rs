//! The session actor's handler for a system-template selection.
//!
//! The selection runs through the actor, never straight from the picker,
//! because switching away from a self-editing template must undo a pending
//! transcript edit under the same write lock as adoption. A switch that
//! stays within self-editing, or enters it, only records the name: entering
//! needs nothing — the next dispatch writes the transcript fresh.

use jinn_kernel::common::actor_deps::BusPublish;
use jinn_session_store_msg::PersistSession;
use jinn_system_templates::session::resolve_template;
use jinn_system_templates_msg::SetSystemTemplate;

use super::super::SessionPersistenceActor;

impl SessionPersistenceActor {
    /// Records the session's template selection, reverting and cleaning up
    /// when the switch leaves self-editing.
    pub(in crate::session_actor) async fn handle_set_system_template(
        &self,
        payload: &SetSystemTemplate,
    ) {
        // Resolved before the lock: the template cell is a different lock
        // from the session map, and the two must not nest.
        let was_self_edit = {
            let guard = self.state.read();
            jinn_system_templates::session::session_self_edits(&guard, &payload.session_id)
        };
        let now_self_edit = {
            let guard = self.state.read();
            resolve_template(&guard, &payload.name).is_some_and(|t| t.self_edit)
        };

        let changed = self.state.with_session(|view| {
            let Some(session) = view.session.map().get_mut(&payload.session_id) else {
                return false;
            };
            if session.profile().system_template == payload.name && was_self_edit == now_self_edit {
                return false;
            }
            if was_self_edit && !now_self_edit {
                super::streaming::leave_self_edit(session);
            }
            session
                .profile_mut()
                .system_template
                .clone_from(&payload.name);
            true
        });
        if !changed {
            return;
        }
        tracing::info!(
            session_id = %payload.session_id,
            template = %payload.name,
            self_edit = now_self_edit,
            "system template selected"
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
    use jinn_system_templates_msg::{
        SetSystemTemplate, SystemTemplate, SystemTemplates, system_templates_slot,
    };
    use marked_path::MarkedPathAccess;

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

    /// Puts a catalog holding `behavioral` (no self-edit) and `freehand`
    /// (self-edit) into the state's template cell.
    fn catalog_with_both(state: &State) {
        let slices = state
            .read()
            .frontend
            .slices()
            .expect("slices attached")
            .clone();
        let cell = slices
            .reader::<SystemTemplates>(&system_templates_slot())
            .expect("the catalog registers the template cell");
        cell.update(|slot| {
            slot.replace_templates(vec![
                SystemTemplate {
                    name: "behavioral".to_owned(),
                    description: String::new(),
                    source: String::new(),
                    self_edit: false,
                },
                SystemTemplate {
                    name: "freehand".to_owned(),
                    description: String::new(),
                    source: String::new(),
                    self_edit: true,
                },
            ]);
        });
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn selecting_a_template_records_its_name() {
        // Given an idle session on the default template, with a catalog.
        let (actor, state, _audit) = create_actor().await;
        catalog_with_both(&state);
        let session_id = state.read().active_session().session_id().clone();

        // When selecting a self-editing template.
        actor
            .handle_set_system_template(&SetSystemTemplate {
                session_id,
                name: "freehand".to_owned(),
            })
            .await;

        // Then the profile records the name — and nothing about a mode.
        let guard = state.read();
        assert_eq!(guard.active_session().profile().system_template, "freehand");
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn selecting_the_same_template_again_is_a_noop() {
        // Given a session already on `freehand`.
        let (actor, state, audit) = create_actor().await;
        catalog_with_both(&state);
        let session_id = {
            let mut guard = state.write();
            guard.active_session_mut().profile_mut().system_template = "freehand".to_owned();
            guard.active_session().session_id().clone()
        };

        // When selecting it again.
        actor
            .handle_set_system_template(&SetSystemTemplate {
                session_id,
                name: "freehand".to_owned(),
            })
            .await;

        // Then nothing is persisted.
        assert!(!audit.contains_name("PersistSession"));
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn switching_away_from_self_edit_removes_the_transcript_file_and_clears_the_record() {
        // Given a self-editing session with a transcript file on disk and an
        // export record.
        let (actor, state, _audit) = create_actor().await;
        catalog_with_both(&state);
        let (session_id, cwd) = {
            let mut guard = state.write();
            let session = guard.active_session_mut();
            session.profile_mut().system_template = "freehand".to_owned();
            session.transcript_mut().record_export(
                "hash".to_owned(),
                "[]".to_owned(),
                jinn_session_state::TranscriptSpan { start: 0, end: 1 },
            );
            (session.session_id().clone(), session.cwd().clone())
        };
        let path = jinn_llm_support::transcript_export::transcript_path(&cwd).expect("path");
        std::fs::write(path.as_path(), "stale").expect("write stale transcript");

        // When switching to the behavioral template.
        actor
            .handle_set_system_template(&SetSystemTemplate {
                session_id,
                name: "behavioral".to_owned(),
            })
            .await;

        // Then the file is gone and the export record is cleared.
        assert!(!path.as_path().exists());
        assert!(
            state
                .read()
                .active_session()
                .transcript()
                .last_export
                .is_none()
        );
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn switching_away_with_a_pending_edit_restores_the_pre_edit_history() {
        // Given a self-editing session holding a pending edit.
        let (actor, state, _audit) = create_actor().await;
        catalog_with_both(&state);
        let session_id = {
            let mut guard = state.write();
            let session = guard.active_session_mut();
            session.profile_mut().system_template = "freehand".to_owned();
            session.push_entry(jinn_kernel::protocol::ChatEntry::user("before"));
            let history = session.history().to_vec();
            session.transcript_mut().record_adopted_edit(history);
            session.session_id().clone()
        };

        // When switching to the behavioral template.
        actor
            .handle_set_system_template(&SetSystemTemplate {
                session_id,
                name: "behavioral".to_owned(),
            })
            .await;

        // Then history is the pre-edit run plus the rejection entry.
        let guard = state.read();
        let history = guard.active_session().history();
        let last = history.last().expect("an entry");
        let jinn_kernel::protocol::ChatEntryKind::Error(text) = &last.kind else {
            panic!("expected an error entry, got {:?}", last.kind);
        };
        assert!(
            text.contains("system template changed away from self-editing"),
            "{text}"
        );
    }
}
