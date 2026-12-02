// Copyright (C) 2026 Jayson Lennon
//
// This program is free software: you can redistribute it and/or modify
// it under the terms of the GNU Affero General Public License as
// published by the Free Software Foundation, either version 3 of the
// License, or (at your option) any later version.
//
// This program is distributed in the hope that it will be useful,
// but WITHOUT ANY WARRANTY; without even the implied warranty of
// MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the
// GNU Affero General Public License for more details.
//
// You should have received a copy of the GNU Affero General Public License
// along with this program.  If not, see <https://www.gnu.org/licenses/>.

//! `set_phase` built-in tool - writes one entire phase, keyed by description.
//!
//! The day-to-day write path: resend the phase with statuses declared inline
//! to record completions or cancellations. A phase whose description matches
//! an existing phase is replaced in place (first match wins); an unmatched
//! description appends a new phase, and the result says which happened.

use crate::BoxedToolFuture;
use crate::tool_types::ToolContext;
use crate::tool_types::tool_error;
use jinn_core_types::tool_types::{ToolCall, ToolDefinition, ToolResult};

/// Returns the tool definition for `set_phase`.
pub fn definition() -> ToolDefinition {
    ToolDefinition {
        name: "todo_set_phase".to_owned(),
        description: "Write one entire phase of the task list, matched by its description. \
            If a phase with this description exists, it is replaced (first match wins); \
            otherwise the phase is appended to the end of the list. Tasks declare their \
            status inline: each task is an object with 'description' and 'status' \
            (pending, completed, or cancelled). Use this for day-to-day updates - write \
            the entire phase including unchanged tasks; use todo_set_list to restructure \
            the whole list."
            .to_owned(),
        prompt_snippet: Some("Write one task-list phase".to_owned()),
        prompt_guidelines: vec![
            "Write the ENTIRE phase - every task you want it to contain, including \
             unchanged ones. Tasks left out of the payload are removed from the phase."
                .to_owned(),
            "Phase matching is exact (case-sensitive) on the trimmed description. \
             If no phase matches, a new phase is appended and the result says so - \
             check for typos when that wasn't intended."
                .to_owned(),
            "Record progress by resending the phase with statuses flipped: \
             {\"description\": \"...\", \"status\": \"completed\"}. Every task needs \
             both a 'description' and a 'status' (pending, completed, cancelled)."
                .to_owned(),
            "'postponed' is not a valid status - move the task to a later phase \
             or cancel it instead."
                .to_owned(),
            "To finish a whole phase and move on, flip all its tasks to completed \
             (or cancelled) in one call."
                .to_owned(),
        ],
        parameters: serde_json::json!({
            "type": "object",
            "properties": {
                "description": {
                    "type": "string",
                    "description": "Description of the phase to write. Matched exactly against existing phase descriptions; appended as a new phase when nothing matches."
                },
                "tasks": {
                    "type": "array",
                    "description": "The complete ordered task list for this phase. An empty or omitted list is valid.",
                    "items": {
                        "type": "object",
                        "properties": {
                            "description": {
                                "type": "string",
                                "description": "What the task is."
                            },
                            "status": {
                                "type": "string",
                                "enum": ["pending", "completed", "cancelled"],
                                "description": "Declared status of this task. 'pending' if the work has not been done yet."
                            }
                        },
                        "required": ["description", "status"],
                        "additionalProperties": false
                    }
                }
            },
            "required": ["description"],
            "additionalProperties": false
        }),
        server_tool_type: None,
    }
}

/// Executes the `set_phase` tool.
///
/// # Panics
///
/// Does not panic under normal operation. Panics indicate a bug.
pub fn execute(call: ToolCall, ctx: ToolContext) -> BoxedToolFuture {
    Box::pin(async move {
        let Some(state) = ctx.state else {
            return tool_error(&call, "no application state available");
        };
        let Some(session_id) = ctx.session_id else {
            return tool_error(&call, "no session ID available");
        };

        let args: serde_json::Value =
            serde_json::from_str(&call.arguments).unwrap_or(serde_json::Value::Null);

        // Parse the single-phase payload with the shared grammar. Pure: any
        // payload error aborts before task list state is touched.
        let phase_input = match super::task_payload::parse_phase_body(&args, "phase") {
            Ok(input) => input,
            Err(report) => return tool_error(&call, &report.to_string()),
        };

        let phase_description = phase_input.description.clone();
        let result = state.with_session(|view| {
            let session = view.session.map().get_unchecked_mut(&session_id);
            let list = session.task_list_mut();
            let replaced = list.set_phase_from_input(&phase_input);
            let next_block = list.render_next_block();
            let rendered = list.render_text_with_blockers();
            let verdict = if replaced {
                format!("Phase \"{phase_description}\" replaced.")
            } else {
                format!("No phase matched \"{phase_description}\" - appended as a new phase.")
            };
            Ok(format!("{next_block}\n{verdict}\n\n{rendered}"))
        });

        match result {
            Ok(content) => {
                if let Some(bus) = &ctx.bus {
                    bus.publish(jinn_session_history_msg::TaskListUpdated {
                        session_id: session_id.clone(),
                    })
                    .await;
                }
                ToolResult {
                    tool_call_id: call.id,
                    name: call.name,
                    content,
                    success: true,
                    full_content: None,
                    truncation: None,
                    pin_position: None,
                    attachments: Vec::new(),
                }
            }
            Err(content) => ToolResult {
                tool_call_id: call.id,
                name: call.name,
                content,
                success: false,
                full_content: None,
                truncation: None,
                pin_position: None,
                attachments: Vec::new(),
            },
        }
    })
}

#[cfg(test)]
mod tests {
    #![allow(
        clippy::expect_used,
        clippy::indexing_slicing,
        clippy::panic,
        clippy::uninlined_format_args,
        reason = "test code"
    )]
    use crate::tool_types::ToolContext;
    use jinn_core_types::SessionId;
    use jinn_core_types::tool_types::ToolCall;
    use jinn_kernel::common::app_state::AppState;
    use jinn_kernel::common::state::State;
    use jinn_tools_msg::{PhaseInput, TaskStatus};

    use super::*;
    use jinn_testutil::volume_root;

    fn make_context(state: Option<State>, session_id: Option<SessionId>) -> ToolContext {
        ToolContext {
            turn: crate::tool_types::test_turn(),
            cwd: volume_root(),
            timeout: None,
            state,
            session_id,
            remote_port: None,
            app_paths: jinn_kernel::common::app_paths::AppPaths::default(),
            bus: None,
            max_output_lines: None,
            max_output_bytes: None,

            dispatched_at: jiff::Timestamp::now(),
            mcp_coordinator: None,
            canvas_server: None,
            interactive_term: None,
            decision: None,
            task_spawns: None,
            session_store: None,
            trouper_system: None,
            model_name_resolver: None,
            config: jinn_config::testutil::config_layer(""),
            shells: jinn_common::shell::ShellsService::default(),
        }
    }

    fn setup_with_two_phases() -> (State, SessionId) {
        let app = AppState::default();
        let state = State::new(app);
        let session_id = {
            let r = state.read();
            r.session.active_session_id().clone()
        };
        {
            let mut w = state.write();
            let session = w.session_mut(&session_id);
            session.task_list_mut().set_from_inputs(&[
                PhaseInput {
                    description: "Build".to_owned(),
                    tasks: vec![
                        ("Write code".to_owned(), TaskStatus::Pending),
                        ("Review code".to_owned(), TaskStatus::Pending),
                    ],
                },
                PhaseInput {
                    description: "Test".to_owned(),
                    tasks: vec![("Run suite".to_owned(), TaskStatus::Pending)],
                },
            ]);
        };
        (state, session_id)
    }

    fn set_phase_call(description: &str, tasks: &serde_json::Value) -> ToolCall {
        ToolCall {
            id: "call-1".into(),
            name: "todo_set_phase".to_owned(),
            arguments: serde_json::json!({ "description": description, "tasks": tasks })
                .to_string(),
        }
    }

    #[rstest::rstest]
    #[test]
    fn set_phase_accepts_single_task_wrapped_in_item_envelope() {
        // Given the exact payload shape a model emitted: a single task
        // wrapped in an `item` envelope instead of an array.
        let (state, session_id) = setup_with_two_phases();

        // When writing the phase.
        let call = set_phase_call(
            "Theme vocabulary",
            &serde_json::json!({ "item": "first task" }),
        );
        let ctx = make_context(Some(state.clone()), Some(session_id.clone()));
        let result = futures::executor::block_on(execute(call, ctx));

        // Then the write succeeds with the single intended task.
        assert!(result.success, "expected success: {:?}", result.content);
        let snapshot = state.read();
        let session = snapshot.session.get(&session_id).expect("session present");
        let phase = session
            .task_list()
            .phases()
            .iter()
            .find(|p| p.description() == "Theme vocabulary")
            .expect("phase written");
        assert_eq!(phase.tasks().len(), 1);
        assert_eq!(phase.tasks()[0].description, "first task");
        assert_eq!(phase.tasks()[0].status, TaskStatus::Pending);
    }

    #[rstest::rstest]
    #[test]
    fn set_phase_unrecoverable_tasks_shape_reports_worked_example() {
        // Given a tasks value with no recoverable array.
        let (state, session_id) = setup_with_two_phases();

        // When writing the phase.
        let call = set_phase_call("Build", &serde_json::json!(42));
        let ctx = make_context(Some(state.clone()), Some(session_id.clone()));
        let result = futures::executor::block_on(execute(call, ctx));

        // Then the failure names the expectation and shows an example.
        assert!(!result.success);
        assert!(
            result.content.contains("must be an array of task objects"),
            "got: {:?}",
            result.content
        );
        assert!(
            result.content.contains("\"description\""),
            "got: {:?}",
            result.content
        );
    }

    #[rstest::rstest]
    #[test]
    fn set_phase_unrecoverable_tasks_shape_keeps_phase_intact() {
        // Given a tasks value with no recoverable array.
        let (state, session_id) = setup_with_two_phases();

        // When writing the phase.
        let call = set_phase_call("Build", &serde_json::json!(42));
        let ctx = make_context(Some(state.clone()), Some(session_id.clone()));
        let result = futures::executor::block_on(execute(call, ctx));

        // Then the phase keeps its original tasks.
        assert!(!result.success);
        let snapshot = state.read();
        let session = snapshot.session.get(&session_id).expect("session present");
        assert_eq!(session.task_list().phases()[0].tasks().len(), 2);
    }

    #[rstest::rstest]
    #[test]
    fn set_phase_task_items_schema_advertises_no_union() {
        // Given the published set_phase schema.
        let schema = serde_json::to_value(&definition().parameters).expect("serializes");

        // When inspecting the task item schema.
        let items = schema
            .pointer("/properties/tasks/items")
            .expect("task items schema present");

        // Then it is a single object type, not a string-or-object union.
        assert_eq!(
            items.get("type").and_then(serde_json::Value::as_str),
            Some("object")
        );
        assert!(items.get("oneOf").is_none(), "no union expected: {items}");
    }

    #[rstest::rstest]
    #[test]
    fn set_phase_task_items_require_description_and_status() {
        // Given the published set_phase schema.
        let schema = serde_json::to_value(&definition().parameters).expect("serializes");

        // When inspecting the task item's required keys.
        let items = schema
            .pointer("/properties/tasks/items")
            .expect("task items schema present");
        let required = items
            .get("required")
            .and_then(serde_json::Value::as_array)
            .expect("required present");

        // Then both fields are required.
        let required: Vec<&str> = required
            .iter()
            .filter_map(serde_json::Value::as_str)
            .collect();
        assert_eq!(required, vec!["description", "status"]);
    }

    #[rstest::rstest]
    #[test]
    fn set_phase_task_items_reject_unknown_keys() {
        // Given the published set_phase schema.
        let schema = serde_json::to_value(&definition().parameters).expect("serializes");

        // When inspecting the task item's closed-ness and status enum.
        let items = schema
            .pointer("/properties/tasks/items")
            .expect("task items schema present");

        // Then unknown keys are rejected and the enum is unchanged.
        assert_eq!(
            items
                .get("additionalProperties")
                .and_then(serde_json::Value::as_bool),
            Some(false)
        );
        let statuses = items
            .pointer("/properties/status/enum")
            .and_then(serde_json::Value::as_array)
            .expect("status enum present");
        assert_eq!(statuses.len(), 3);
    }

    #[rstest::rstest]
    #[test]
    fn set_phase_writes_entire_phase() {
        // Given a session with a Build phase holding two pending tasks.
        let (state, session_id) = setup_with_two_phases();

        // When writing the entire Build phase (one dropped, one completed, one added).
        let call = set_phase_call(
            "Build",
            &serde_json::json!([
                { "description": "Write code", "status": "completed" },
                { "description": "Ship it" }
            ]),
        );
        let ctx = make_context(Some(state.clone()), Some(session_id.clone()));
        let result = futures::executor::block_on(execute(call, ctx));
        assert!(result.success, "expected success: {:?}", result.content);

        // Then the phase holds exactly the sent tasks with declared statuses.
        let snapshot = state.read();
        let session = snapshot.session.get(&session_id).expect("session present");
        let tasks = &session.task_list().phases()[0].tasks;
        assert_eq!(tasks.len(), 2);
        assert_eq!(tasks[0].description, "Write code");
        assert_eq!(tasks[0].status, TaskStatus::Completed);
        assert_eq!(tasks[1].description, "Ship it");
        assert_eq!(tasks[1].status, TaskStatus::Pending);
    }

    #[rstest::rstest]
    #[test]
    fn set_phase_preserves_other_phases() {
        // Given a session with Build and Test phases.
        let (state, session_id) = setup_with_two_phases();

        // When rewriting only Build.
        let call = set_phase_call("Build", &serde_json::json!(["a", "b"]));
        let ctx = make_context(Some(state.clone()), Some(session_id.clone()));
        let result = futures::executor::block_on(execute(call, ctx));
        assert!(result.success);

        // Then Test is untouched at its original position.
        let snapshot = state.read();
        let session = snapshot.session.get(&session_id).expect("session present");
        let phases = session.task_list().phases();
        assert_eq!(phases.len(), 2);
        assert_eq!(phases[1].description(), "Test");
        assert_eq!(phases[1].tasks()[0].description, "Run suite");
    }

    #[rstest::rstest]
    #[test]
    fn set_phase_no_match_appends_and_says_so() {
        // Given a session whose phases don't include "Deploy".
        let (state, session_id) = setup_with_two_phases();

        // When writing a phase named Deploy.
        let call = set_phase_call("Deploy", &serde_json::json!(["Push"]));
        let ctx = make_context(Some(state.clone()), Some(session_id.clone()));
        let result = futures::executor::block_on(execute(call, ctx));
        assert!(result.success, "expected success: {:?}", result.content);

        // Then the result explicitly reports the append.
        assert!(
            result
                .content
                .contains("No phase matched \"Deploy\" - appended as a new phase."),
            "got: {:?}",
            result.content
        );
        // And the new phase is at the end.
        let snapshot = state.read();
        let session = snapshot.session.get(&session_id).expect("session present");
        let phases = session.task_list().phases();
        assert_eq!(phases.len(), 3);
        assert_eq!(phases[2].description(), "Deploy");
    }

    #[rstest::rstest]
    #[test]
    fn set_phase_first_match_replaced_on_duplicate_descriptions() {
        // Given a session with two phases both named Build.
        let (state, session_id) = setup_with_two_phases();
        {
            let mut w = state.write();
            let session = w.session_mut(&session_id);
            session.task_list_mut().set_from_inputs(&[
                PhaseInput {
                    description: "Build".to_owned(),
                    tasks: vec![("First build task".to_owned(), TaskStatus::Pending)],
                },
                PhaseInput {
                    description: "Build".to_owned(),
                    tasks: vec![("Second build task".to_owned(), TaskStatus::Pending)],
                },
                PhaseInput {
                    description: "Test".to_owned(),
                    tasks: vec![("Run suite".to_owned(), TaskStatus::Pending)],
                },
            ]);
        }

        // When writing to the duplicated description.
        let call = set_phase_call("Build", &serde_json::json!(["rewritten"]));
        let ctx = make_context(Some(state.clone()), Some(session_id.clone()));
        let result = futures::executor::block_on(execute(call, ctx));
        assert!(result.success);

        // Then only the first Build phase was replaced.
        let snapshot = state.read();
        let session = snapshot.session.get(&session_id).expect("session present");
        let phases = session.task_list().phases();
        assert_eq!(phases.len(), 3);
        assert_eq!(phases[0].tasks()[0].description, "rewritten");
        // And the second Build keeps its own task.
        assert_eq!(phases[1].tasks()[0].description, "Second build task");
    }

    #[rstest::rstest]
    #[test]
    fn multi_completion_in_one_set_phase_call() {
        // Given a session with a Build phase of three pending tasks.
        let (state, session_id) = setup_with_two_phases();

        // When flipping two tasks to completed and one to cancelled in one call.
        let call = set_phase_call(
            "Build",
            &serde_json::json!([
                { "description": "Write code", "status": "completed" },
                { "description": "Review code", "status": "completed" },
                { "description": "Ship it", "status": "cancelled" }
            ]),
        );
        let ctx = make_context(Some(state.clone()), Some(session_id.clone()));
        let result = futures::executor::block_on(execute(call, ctx));
        assert!(result.success, "expected success: {:?}", result.content);

        // Then the statuses are as declared, in a single tool call.
        let snapshot = state.read();
        let session = snapshot.session.get(&session_id).expect("session present");
        let tasks = &session.task_list().phases()[0].tasks;
        assert_eq!(tasks[0].status, TaskStatus::Completed);
        assert_eq!(tasks[1].status, TaskStatus::Completed);
        assert_eq!(tasks[2].status, TaskStatus::Cancelled);
    }

    #[rstest::rstest]
    #[case("postponed")]
    #[case("deferred")]
    #[test]
    fn set_phase_rejects_postponed_status(#[case] status: &str) {
        // Given a payload declaring a status jinn cannot represent.
        let (state, session_id) = setup_with_two_phases();

        // When executing the tool.
        let call = set_phase_call(
            "Build",
            &serde_json::json!([{ "description": "t", "status": status }]),
        );
        let ctx = make_context(Some(state.clone()), Some(session_id.clone()));
        let result = futures::executor::block_on(execute(call, ctx));

        // Then the call fails, naming the word and the accepted vocabulary.
        assert!(!result.success);
        assert!(
            result
                .content
                .contains(&format!("unknown status \"{status}\"")),
            "got: {:?}",
            result.content
        );
        assert!(
            result
                .content
                .contains("expected pending, completed, or cancelled"),
            "got: {:?}",
            result.content
        );
        // And the phase is untouched.
        let snapshot = state.read();
        let session = snapshot.session.get(&session_id).expect("session present");
        assert_eq!(session.task_list().phases()[0].tasks().len(), 2);
    }

    #[rstest::rstest]
    #[test]
    fn set_phase_accepts_model_status_vocabulary() {
        // Given a progress update written entirely in the status words a
        // model trained on other task tooling reaches for.
        let (state, session_id) = setup_with_two_phases();
        let call = set_phase_call(
            "Build",
            &serde_json::json!([
                { "description": "Write code", "status": "in_progress" },
                { "description": "Review code", "status": "done" }
            ]),
        );

        // When executing the tool.
        let ctx = make_context(Some(state.clone()), Some(session_id.clone()));
        let result = futures::executor::block_on(execute(call, ctx));
        assert!(result.success, "expected success: {:?}", result.content);

        // Then the update is written, each alias coerced to the declarable
        // status it stands for.
        let snapshot = state.read();
        let session = snapshot.session.get(&session_id).expect("session present");
        let tasks = &session.task_list().phases()[0].tasks;
        assert_eq!(tasks[0].status, TaskStatus::Pending);
        assert_eq!(tasks[1].status, TaskStatus::Completed);
    }

    #[rstest::rstest]
    #[test]
    fn set_phase_replaced_result_says_replaced() {
        // Given a session with a Build phase.
        let (state, session_id) = setup_with_two_phases();

        // When rewriting it.
        let call = set_phase_call("Build", &serde_json::json!(["x"]));
        let ctx = make_context(Some(state), Some(session_id));
        let result = futures::executor::block_on(execute(call, ctx));
        assert!(result.success);

        // Then the result reports a replacement, not an append.
        assert!(
            result.content.contains("Phase \"Build\" replaced."),
            "got: {:?}",
            result.content
        );
    }

    #[rstest::rstest]
    #[test]
    fn set_phase_result_has_next_block_at_top() {
        // Given a session with a Build phase.
        let (state, session_id) = setup_with_two_phases();

        // When rewriting it.
        let call = set_phase_call("Build", &serde_json::json!(["x"]));
        let ctx = make_context(Some(state), Some(session_id));
        let result = futures::executor::block_on(execute(call, ctx));
        assert!(result.success);

        // Then the result opens with the NEXT cue.
        assert!(
            result.content.starts_with("\u{2192}"),
            "got: {:?}",
            result.content
        );
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn set_phase_publishes_task_list_updated() {
        // Given a session and a recorder on the bus.
        let harness = jinn_testutil::bus_harness::TestHarness::new().await;
        let (state, session_id) = setup_with_two_phases();
        let recorder = harness
            .spawn_recorder::<jinn_session_history_msg::TaskListUpdated>()
            .await;
        let mut ctx = make_context(Some(state), Some(session_id.clone()));
        ctx.bus = Some(harness.bus());

        // When writing a phase.
        let call = set_phase_call("Build", &serde_json::json!(["x"]));
        let result = execute(call, ctx).await;
        assert!(result.success, "expected success: {:?}", result.content);

        // Then exactly one TaskListUpdated is published for the session.
        let events = jinn_testutil::bus_harness::await_recorded(
            &recorder,
            1,
            std::time::Duration::from_secs(5),
        )
        .await;
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].session_id, session_id);
    }

    #[rstest::rstest]
    #[test]
    fn set_phase_requires_state() {
        // Given no application state in the context.
        let call = set_phase_call("Build", &serde_json::json!(["x"]));

        // When executing the tool.
        let ctx = make_context(None, Some(SessionId::new()));
        let result = futures::executor::block_on(execute(call, ctx));

        // Then it fails legibly.
        assert!(!result.success);
        assert!(result.content.contains("no application state"));
    }
}
