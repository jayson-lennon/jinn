//! The on-demand self-edit answer.
//!
//! Nothing stores whether a session self-edits. The session stores only the
//! name of the template it renders; this module reads that name and asks the
//! template cell whether that template emits the self-edit slot — every time
//! a reader asks, so a template edited on disk is honored at the next read
//! and never by a stale copy.

use jinn_core_types::SessionId;
use jinn_kernel::common::app_state::AppState;
use jinn_system_templates_msg::{SystemTemplate, SystemTemplates, system_templates_slot};

/// The template a selection resolves to: the named one, else the default.
///
/// `None` only when the template cell is absent or the catalog holds
/// neither — a failed scan. The caller must hold the state read guard.
#[must_use]
pub fn resolve_template(state: &AppState, name: &str) -> Option<SystemTemplate> {
    let cell = state
        .frontend
        .slices()
        .and_then(|slices| slices.reader::<SystemTemplates>(&system_templates_slot()))?;
    cell.read().resolve(name).cloned()
}

/// Whether the session self-edits: its template resolves to one that
/// renders the self-edit slot.
///
/// The caller holds the state read guard; the session's template name is
/// read from it and resolved through the template cell. The answer is
/// derived on every call and never stored, so a template edited on disk is
/// honored at the next read with nothing to propagate. A name the catalog
/// lacks resolves to the default, so a deleted file never leaves a session
/// without an answer.
#[must_use]
pub fn session_self_edits(state: &AppState, session_id: &SessionId) -> bool {
    let Some(session) = state.session.get(session_id) else {
        return false;
    };
    resolve_template(state, &session.profile().system_template).is_some_and(|t| t.self_edit)
}

/// Whether the session self-edits, taking the shared [`State`] so a caller
/// that holds no guard acquires it for the one read.
///
/// The lock is held only to read the template name; the template cell is
/// consulted after it drops, so this never nests the state lock under a
/// cell lock.
#[must_use]
pub fn session_self_edits_locked(
    state: &jinn_kernel::common::state::State,
    session_id: &SessionId,
) -> bool {
    let Some(name) = selected_template_name_locked(state, session_id) else {
        return false;
    };
    let guard = state.read();
    resolve_template(&guard, &name).is_some_and(|t| t.self_edit)
}

/// The template name a session has selected, as its profile records it.
#[must_use]
pub fn selected_template_name_locked(
    state: &jinn_kernel::common::state::State,
    session_id: &SessionId,
) -> Option<String> {
    let guard = state.read();
    guard
        .session
        .get(session_id)
        .map(|s| s.profile().system_template.clone())
}

#[cfg(test)]
mod tests {
    #![allow(
        clippy::expect_used,
        clippy::panic,
        clippy::unwrap_used,
        reason = "test code"
    )]
    use super::*;
    use jinn_app_state::AppState;
    use jinn_kernel::common::state::State;

    fn template_named(name: &str, self_edit: bool) -> SystemTemplate {
        SystemTemplate {
            name: name.to_owned(),
            description: String::new(),
            source: String::new(),
            self_edit,
        }
    }

    /// A state with the catalog cell attached, holding `templates`.
    fn state_with_templates(templates: Vec<SystemTemplate>) -> State {
        let slices = jinn_slices::Slices::new();
        jinn_cell_catalog::register_all_cells(&slices);
        // `default_with_scope_focus()` attaches a registry at construction and
        // a second attach is ignored, so the state is built bare and the
        // catalog-bearing registry is attached first.
        let state = State::new(AppState::default());
        state.read().frontend.attach_slices(slices.clone());
        slices
            .reader::<SystemTemplates>(&system_templates_slot())
            .expect("the catalog registers the template cell")
            .update(|slot| slot.replace_templates(templates));
        state
    }

    fn slices_of(state: &State) -> jinn_slices::Slices {
        state
            .read()
            .frontend
            .slices()
            .expect("slices attached")
            .clone()
    }

    /// Points the active session at `name`.
    fn select(state: &State, name: &str) -> SessionId {
        let id = state.read().session.active_session_id().clone();
        state.with_session(|view| {
            if let Some(session) = view.session.map().get_mut(&id) {
                session.profile_mut().system_template = name.to_owned();
            }
        });
        id
    }

    #[rstest::rstest]
    #[test]
    fn a_session_on_a_self_editing_template_self_edits() {
        // Given a catalog holding a self-editing template, and a session on it.
        let state = state_with_templates(vec![
            template_named("behavioral", false),
            template_named("freehand", true),
        ]);
        let id = select(&state, "freehand");

        // When asking whether the session self-edits.
        let self_edits = session_self_edits(&state.read(), &id);

        // Then it does.
        assert!(self_edits);
    }

    #[rstest::rstest]
    #[test]
    fn a_session_on_a_non_self_editing_template_does_not() {
        // Given a catalog holding only the default, and a session on it.
        let state = state_with_templates(vec![template_named("behavioral", false)]);
        let id = select(&state, "behavioral");

        // When asking.
        // Then it does not self-edit.
        assert!(!session_self_edits(&state.read(), &id));
    }

    #[rstest::rstest]
    #[test]
    fn the_answer_is_derived_on_every_call_and_never_cached() {
        // Given a session on a template that does not self-edit.
        let state = state_with_templates(vec![template_named("_mine", false)]);
        let id = select(&state, "_mine");
        assert!(!session_self_edits(&state.read(), &id));

        // When the template on disk changes and the rescan replaces the
        // catalog — with no write to the session at all.
        slices_of(&state)
            .reader::<SystemTemplates>(&system_templates_slot())
            .expect("template cell")
            .update(|slot| slot.replace_templates(vec![template_named("_mine", true)]));

        // Then the very next read reflects it.
        assert!(session_self_edits(&state.read(), &id));
    }

    #[rstest::rstest]
    #[test]
    fn a_deleted_template_falls_back_to_the_default() {
        // Given a catalog without the session's template, and a session naming it.
        let state = state_with_templates(vec![template_named("behavioral", false)]);
        let id = select(&state, "_gone");

        // When asking.
        // Then the default answers: the session does not self-edit.
        assert!(!session_self_edits(&state.read(), &id));
        // And the resolved template is the default, which the sidebar shows.
        assert_eq!(
            resolve_template(&state.read(), "_gone").map(|t| t.name),
            Some("behavioral".to_owned())
        );
    }

    #[rstest::rstest]
    #[test]
    fn two_sessions_on_different_templates_answer_independently() {
        // Given the active session on the default, and a second session on a
        // self-editing template.
        let state = state_with_templates(vec![
            template_named("behavioral", false),
            template_named("freehand", true),
        ]);
        let behavioral = select(&state, "behavioral");
        let freehand_id = {
            let mut guard = state.write();
            let mut second = jinn_session_state::ChatSessionState::default();
            second.profile_mut().system_template = "freehand".to_owned();
            let id = second.session_id().clone();
            guard.session.insert(second);
            id
        };

        // When asking about each.
        // Then each answers for its own template.
        assert!(!session_self_edits(&state.read(), &behavioral));
        assert!(session_self_edits(&state.read(), &freehand_id));
    }
}
