//! The `decide` tool's observable behaviour, driven through `execute`
//! against a scripted [`DecisionHandle`]: which model it resolves, what
//! it renders on success, and what it answers when nothing can be asked.

#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    reason = "test code"
)]

use std::collections::BTreeMap;
use std::sync::Arc;

use error_stack::Report;
use jinn_common::app_paths::AppPaths;
use jinn_core_types::decision::{DecisionAnswer, DecisionQuestion, DecisionState};
use jinn_core_types::tool_types::ToolCall;
use jinn_kernel::common::app_state::AppState;
use jinn_kernel::common::decision_resolution::{DecisionHandle, DecisionResolveError};
use jinn_kernel::common::state::State;
use jinn_preferences_config::app_state_file::AppStateFile;
use jinn_provider::DecisionReply;

use crate::decide::{self, TOOL_NAME};
use crate::tool_types::ToolContext;

/// What the scripted handle was asked, so a test can assert on it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Asked {
    requested: Option<String>,
    picked: Option<String>,
    question_keys: Vec<String>,
}

/// A [`DecisionHandle`] that records the call and answers from a script.
enum Script {
    /// Answer with this reply.
    Reply(Vec<(&'static str, DecisionAnswer)>),
    /// Fail with this error.
    Fail(DecisionResolveError),
}

/// The scripted handle: one ask, recorded; one answer, scripted.
struct ScriptedHandle {
    script: Script,
    asked: std::sync::Mutex<Option<Asked>>,
}

impl ScriptedHandle {
    fn with(script: Script) -> Arc<Self> {
        Arc::new(Self {
            script,
            asked: std::sync::Mutex::new(None),
        })
    }

    /// The one ask this handle received.
    fn asked(&self) -> Asked {
        self.asked
            .lock()
            .expect("asked lock")
            .clone()
            .expect("the handle was asked once")
    }
}

#[async_trait::async_trait]
impl DecisionHandle for ScriptedHandle {
    fn name(&self) -> &'static str {
        "scripted-decision-handle"
    }

    async fn decide(
        &self,
        requested: Option<&str>,
        picked: Option<&str>,
        _state: &DecisionState,
        questions: &BTreeMap<String, DecisionQuestion>,
    ) -> Result<DecisionReply, Report<DecisionResolveError>> {
        *self.asked.lock().expect("asked lock") = Some(Asked {
            requested: requested.map(ToOwned::to_owned),
            picked: picked.map(ToOwned::to_owned),
            question_keys: questions.keys().cloned().collect(),
        });
        match &self.script {
            Script::Reply(rows) => Ok(DecisionReply {
                answers: rows
                    .iter()
                    .map(|(k, a)| ((*k).to_owned(), a.clone()))
                    .collect(),
                model: "typesafe/jev-1.14".to_owned(),
                usage: None,
            }),
            Script::Fail(error) => Err(Report::new(error.clone())),
        }
    }
}

/// A `ToolContext` carrying the handle and, when `picked` is `Some`, a
/// live app state with that decision model picked.
fn ctx(handle: Arc<ScriptedHandle>, picked: Option<&str>) -> ToolContext {
    let root = jinn_testutil::tempdir().path.clone();
    let state = State::new(AppState::default());
    if let Some(model) = picked {
        state.with_frontend_app_state(|ops| {
            ops.set(AppStateFile {
                decision_model: Some(model.to_owned()),
                ..AppStateFile::default()
            });
        });
    }
    ToolContext {
        turn: crate::tool_types::test_turn(),
        cwd: root.clone(),
        config: jinn_config::testutil::config_layer(""),
        shells: jinn_common::shell::ShellsService::default(),
        timeout: None,
        state: Some(state),
        session_id: None,
        remote_port: None,
        app_paths: AppPaths::new_in(&root.as_marked_path()),
        bus: None,
        max_output_lines: None,
        max_output_bytes: None,
        dispatched_at: jiff::Timestamp::now(),
        mcp_coordinator: None,
        canvas_server: None,
        interactive_term: None,
        decision: Some(handle),
        task_spawns: None,
        session_store: None,
        trouper_system: None,
        model_name_resolver: None,
    }
}

/// A `decide` call with the given arguments.
fn call(arguments: &serde_json::Value) -> ToolCall {
    ToolCall {
        id: "tc_decide_1".into(),
        name: TOOL_NAME.to_owned(),
        arguments: arguments.to_string(),
    }
}

/// One noul question, as the model writes it.
fn noul_args(model: Option<&str>) -> serde_json::Value {
    let mut args = serde_json::json!({
        "state": "checkout shows a blank screen",
        "questions": { "is_bug": { "type": "noul", "instructions": "Is this a bug?" } }
    });
    if let Some(model) = model {
        args["model"] = serde_json::json!(model);
    }
    args
}

/// The reply that answers the one noul question.
fn noul_reply() -> Script {
    Script::Reply(vec![(
        "is_bug",
        DecisionAnswer::Noul {
            noul: 0.92,
            confidence: None,
        },
    )])
}

#[rstest::rstest]
#[tokio::test]
async fn the_tool_is_registered_under_its_name() {
    // Given the builtin tool list.
    let names: Vec<String> = crate::registry::builtin_tools(30)
        .into_iter()
        .map(|(definition, _, _)| definition.name)
        .collect();

    // Then `decide` is registered.
    assert!(names.contains(&TOOL_NAME.to_owned()));
}

#[rstest::rstest]
#[tokio::test]
async fn a_call_naming_no_model_resolves_the_picked_one() {
    // Given a picked model and a call that names none.
    let handle = ScriptedHandle::with(noul_reply());

    // When the tool runs.
    let _ = decide::execute(
        call(&noul_args(None)),
        ctx(handle.clone(), Some("openrouter/jev")),
    )
    .await;

    // Then the handle was asked with no requested model and the picked one.
    let asked = handle.asked();
    assert_eq!(asked.requested, None);
    assert_eq!(asked.picked.as_deref(), Some("openrouter/jev"));
}

#[rstest::rstest]
#[tokio::test]
async fn a_call_naming_a_model_passes_it_through() {
    // Given a picked model and a call that names a different one.
    let handle = ScriptedHandle::with(noul_reply());

    // When the tool runs.
    let _ = decide::execute(
        call(&noul_args(Some("openrouter/other"))),
        ctx(handle.clone(), Some("openrouter/jev")),
    )
    .await;

    // Then the handle was asked for the named model.
    assert_eq!(
        handle.asked().requested.as_deref(),
        Some("openrouter/other")
    );
}

#[rstest::rstest]
#[tokio::test]
async fn the_questions_reach_the_handle_keyed_as_written() {
    // Given a call with one question.
    let handle = ScriptedHandle::with(noul_reply());

    // When the tool runs.
    let _ = decide::execute(call(&noul_args(None)), ctx(handle.clone(), None)).await;

    // Then the handle saw the question under its key.
    assert_eq!(handle.asked().question_keys, vec!["is_bug"]);
}

#[rstest::rstest]
#[tokio::test]
async fn a_replied_noul_renders_its_probability() {
    // Given a handle that answers the one question.
    let handle = ScriptedHandle::with(noul_reply());

    // When the tool runs.
    let result = decide::execute(call(&noul_args(None)), ctx(handle, None)).await;

    // Then the result succeeds with the rendered line.
    assert!(result.success);
    assert_eq!(result.content, "is_bug: 0.92");
}

#[rstest::rstest]
#[tokio::test]
async fn a_no_model_refusal_is_a_failed_result_naming_the_picker() {
    // Given a handle that refuses with NoModel, as the resolver does when
    // nothing is named or picked.
    let handle = ScriptedHandle::with(Script::Fail(DecisionResolveError::NoModel));

    // When the tool runs.
    let result = decide::execute(call(&noul_args(None)), ctx(handle, None)).await;

    // Then the result fails and its content names <leader>sd.
    assert!(!result.success);
    assert!(result.content.contains("<leader>sd"));
}

#[rstest::rstest]
#[tokio::test]
async fn an_upstream_failure_is_a_failed_result_carrying_its_sentence() {
    // Given a handle that fails on the wire.
    let handle = ScriptedHandle::with(Script::Fail(DecisionResolveError::Service));

    // When the tool runs.
    let result = decide::execute(call(&noul_args(None)), ctx(handle, None)).await;

    // Then the result fails and names the decision provider.
    assert!(!result.success);
    assert!(result.content.contains("decision provider failed"));
}

#[rstest::rstest]
#[tokio::test]
async fn a_context_with_no_handle_fails_instead_of_panicking() {
    // Given a context whose instance set no decision handle.
    let handle = ScriptedHandle::with(noul_reply());
    let mut context = ctx(handle, None);
    context.decision = None;

    // When the tool runs.
    let result = decide::execute(call(&noul_args(None)), context).await;

    // Then the result fails with a sentence that says so.
    assert!(!result.success);
    assert!(result.content.contains("not available"));
}

#[rstest::rstest]
#[tokio::test]
async fn malformed_arguments_fail_before_the_handle_is_asked() {
    // Given a call whose arguments are not the advertised shape.
    let handle = ScriptedHandle::with(noul_reply());

    // When the tool runs.
    let result = decide::execute(
        call(&serde_json::json!({ "state": 1 })),
        ctx(handle.clone(), None),
    )
    .await;

    // Then it fails naming the arguments, and the handle was never asked.
    assert!(!result.success);
    assert!(result.content.contains("failed to parse arguments"));
    assert!(handle.asked.lock().expect("asked lock").is_none());
}
