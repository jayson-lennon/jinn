//! Tests for the shipped continuation prompt: the reads it names, the stop
//! condition it carries, and the stale-task guidance it must not carry.

#![allow(
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "test code"
)]

use super::{SHIPPED_CONTINUATION_PROMPT, build_continuation_prompt};

const PROMPT: &str = SHIPPED_CONTINUATION_PROMPT;

#[rstest::rstest]
fn prompt_names_the_two_reads_and_the_search_step_verbatim() {
    // Given the shipped prompt.
    // When reading it.
    // Then the read-and-search bullets are there word for word.
    for bullet in [
        "- Read the last 20 user messages and 20 conversation entries using the available tools.",
        "- Based on these messages, make targeted session searches to gather context.",
    ] {
        assert!(PROMPT.contains(bullet), "missing {bullet:?}");
    }
}

#[rstest::rstest]
fn prompt_states_the_session_shape_and_the_stop_condition_verbatim() {
    // Given the shipped prompt.
    // When reading it.
    // Then the three bullets that govern a stale or absent task are there
    // word for word.
    for bullet in [
        "- A session holds many tasks and runs continuously, with an occasional context clear.",
        "- If you have a task in your context, determine if it needs to be completed. If so, complete it. If not, ignore it.",
        "- If there is nothing to do, then say you are ready and stop.",
    ] {
        assert!(PROMPT.contains(bullet), "missing {bullet:?}");
    }
}

#[rstest::rstest]
#[case::carry_on("carry on where the work left off")]
#[case::continue_work("continue the work")]
#[case::task_list("todo_get_list")]
#[case::gather_to_continue("to continue the work")]
fn prompt_carries_no_instruction_to_resume_unseen_work(#[case] stale: &str) {
    // Given the shipped prompt.
    // When reading it.
    // Then it nowhere presumes work exists or tells the model to carry it on.
    assert!(!PROMPT.contains(stale), "still contains {stale:?}");
}

#[rstest::rstest]
fn prompt_says_the_window_was_cleared_and_the_entries_excluded_not_deleted() {
    // Given the shipped prompt.
    // When reading its opening.
    // Then it states the clear as a fact about the context, and that the
    // transcript survives it.
    assert!(
        PROMPT.contains("context window was just cleared"),
        "{PROMPT}"
    );
    assert!(
        PROMPT.contains("excluded from\ncontext, not deleted"),
        "{PROMPT}"
    );
}

#[rstest::rstest]
fn shipped_prompt_still_holds_the_session_placeholder_for_replacement() {
    // Given the shipped prompt.
    // When rendering it for a session id.
    // Then every placeholder is replaced and the id survives into the text
    // the model can address its reads with.
    let id = jinn_core_types::SessionId::new();
    let rendered = build_continuation_prompt(PROMPT, &id);

    assert!(
        rendered.contains(&format!("Continue session {id}.")),
        "{rendered}"
    );
    assert!(!rendered.contains("{session_id}"), "{rendered}");
}
