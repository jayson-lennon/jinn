//! The `/new` slash command creates the next session in the application's
//! launch directory, whatever directory the current session is in.

#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    reason = "test code"
)]

use jinn_kernel::AppState;
use marked_path::MarkedPathAccess;

/// An `AppState` whose active session can read and write its input box.
fn state_with_input(text: &str) -> AppState {
    let mut state = AppState::default_with_scope_focus();
    {
        let slices = jinn_slices::Slices::new();
        jinn_cell_catalog::register_all_cells(&slices);
        state.session.attach_slices(slices);
    }
    state.update_active_input(|input| input.insert_text(text));
    state
}

#[rstest::rstest]
#[test]
fn slash_new_starts_the_session_in_the_launch_directory() {
    // Given a launch directory that differs from the active session's CWD,
    // and `/new` typed into the box.
    let dir = jinn_testutil::tempdir();
    let launch_dir = dir
        .path
        .join("launch")
        .expect("temp root joins a bare name");
    let mut state = state_with_input("/new");
    state.session.set_default_cwd(launch_dir.clone());
    state.active_session_mut().set_cwd(
        dir.path
            .join("active-project")
            .expect("temp root joins a bare name"),
    );
    let old_id = state.session.active_session_id().clone();

    // When submitting.
    let _ = crate::intent::handle_submit_message(&mut state, jinn_config::empty_config_layer());

    // Then a new session is active, and it starts in the launch directory.
    assert_ne!(*state.session.active_session_id(), old_id);
    assert_eq!(state.active_session().cwd().as_path(), launch_dir.as_path());
}
