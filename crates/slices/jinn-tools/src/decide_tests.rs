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
use jinn_core_types::DecisionCall;
use jinn_core_types::decision::{DecisionAnswer, DecisionQuestion, DecisionState};
use jinn_core_types::tool_types::ToolCall;
use jinn_kernel::common::app_state::AppState;
use jinn_kernel::common::decision_resolution::{
    DecisionHandle, DecisionOutcome, DecisionResolveError, ResolvedDecision,
};
use jinn_kernel::common::state::State;
use jinn_preferences_config::app_state_file::AppStateFile;
use jinn_session_state::ChatSessionState;
use serde_json::json;

use crate::decide::{self, TOOL_NAME};
use crate::tool_types::ToolContext;

/// What the scripted handle was asked, so a test can assert on it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Asked {
    requested: Option<String>,
    picked: Option<String>,
    question_keys: Vec<String>,
    /// `(key, kind)` per question, in key order — the kind as it reached
    /// the handle, which is where an inferred one is proven.
    question_kinds: Vec<(String, &'static str)>,
}

/// The wire word for a question's kind, as the handle would encode it.
fn kind_of(question: &DecisionQuestion) -> &'static str {
    match question {
        DecisionQuestion::Noul { .. } => "noul",
        DecisionQuestion::Choice { .. } => "choice",
        DecisionQuestion::Score { .. } => "score",
    }
}

/// A [`DecisionHandle`] that records the call and answers from a script.
enum Script {
    /// Answer with this reply.
    Reply(Vec<(&'static str, DecisionAnswer)>),
    /// Fail with this error.
    Fail(DecisionResolveError),
}

/// What the scripted handle was asked to record, so a test can assert on it.
#[derive(Debug, Clone)]
struct Recorded {
    call: DecisionCall,
    caller: Option<jinn_core_types::SessionId>,
    tool_call_id: Option<jinn_core_types::ToolCallId>,
}

/// The scripted handle: one ask, recorded; one answer, scripted; every
/// record request captured.
struct ScriptedHandle {
    script: Script,
    asked: std::sync::Mutex<Option<Asked>>,
    recorded: std::sync::Mutex<Vec<Recorded>>,
}

impl ScriptedHandle {
    fn with(script: Script) -> Arc<Self> {
        Arc::new(Self {
            script,
            asked: std::sync::Mutex::new(None),
            recorded: std::sync::Mutex::new(Vec::new()),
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

    /// Everything this handle was asked to record.
    fn recorded(&self) -> Vec<Recorded> {
        self.recorded.lock().expect("recorded lock").clone()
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
    ) -> Result<DecisionOutcome, Report<DecisionResolveError>> {
        *self.asked.lock().expect("asked lock") = Some(Asked {
            requested: requested.map(ToOwned::to_owned),
            picked: picked.map(ToOwned::to_owned),
            question_keys: questions.keys().cloned().collect(),
            question_kinds: questions
                .iter()
                .map(|(key, question)| (key.clone(), kind_of(question)))
                .collect(),
        });
        match &self.script {
            Script::Reply(rows) => Ok(DecisionOutcome {
                reply: jinn_provider::DecisionReply {
                    answers: rows
                        .iter()
                        .map(|(k, a)| ((*k).to_owned(), a.clone()))
                        .collect(),
                    model: "typesafe/jev-1.14".to_owned(),
                    usage: None,
                },
                resolved: ResolvedDecision {
                    id: "openrouter/typesafe/jev-1.14".to_owned(),
                    slug: "typesafe/jev-1.14".to_owned(),
                },
            }),
            Script::Fail(error) => Err(Report::new(error.clone())),
        }
    }

    async fn record(
        &self,
        call: &DecisionCall,
        caller: Option<jinn_core_types::SessionId>,
        tool_call_id: Option<&jinn_core_types::ToolCallId>,
    ) -> jinn_core_types::SessionId {
        self.recorded.lock().expect("recorded lock").push(Recorded {
            call: call.clone(),
            caller,
            tool_call_id: tool_call_id.cloned(),
        });
        jinn_core_types::SessionId::new()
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

/// A `ToolContext` whose caller session carries its own decision model
/// override, beside a seed model.
fn ctx_with_session_override(
    handle: Arc<ScriptedHandle>,
    seed: Option<&str>,
    session_model: Option<&str>,
) -> ToolContext {
    let mut ctx = ctx(handle, seed);
    let session = ChatSessionState::new();
    let id = session.session_id().clone();
    let state = ctx.state.clone().expect("the context carries a state");
    state.with_session(|view| {
        let mut owned = session;
        if let Some(model) = session_model {
            owned.set_decision_model_override(Some(model.to_owned()));
        }
        view.session.map().insert(owned);
    });
    ctx.session_id = Some(id);
    ctx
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
async fn a_call_naming_no_model_resolves_the_calling_sessions_override() {
    // Given a seed model and a caller session on a different one.
    let handle = ScriptedHandle::with(noul_reply());
    let ctx = ctx_with_session_override(
        handle.clone(),
        Some("openrouter/seed"),
        Some("openrouter/own"),
    );

    // When a call that names no model runs.
    let _ = decide::execute(call(&noul_args(None)), ctx).await;

    // Then the session's model is the one the handle was asked with.
    let asked = handle.asked();
    assert_eq!(asked.picked.as_deref(), Some("openrouter/own"));
}

#[rstest::rstest]
#[tokio::test]
async fn a_call_naming_no_model_falls_back_to_the_seed_when_the_session_has_no_override() {
    // Given a seed model and a caller session with no override of its own.
    let handle = ScriptedHandle::with(noul_reply());
    let ctx = ctx_with_session_override(handle.clone(), Some("openrouter/seed"), None);

    // When a call that names no model runs.
    let _ = decide::execute(call(&noul_args(None)), ctx).await;

    // Then the seed is the one the handle was asked with.
    let asked = handle.asked();
    assert_eq!(asked.picked.as_deref(), Some("openrouter/seed"));
}

#[rstest::rstest]
#[tokio::test]
async fn a_call_naming_a_model_outranks_the_sessions_override() {
    // Given a caller session with an override and a call naming a different model.
    let handle = ScriptedHandle::with(noul_reply());
    let ctx = ctx_with_session_override(
        handle.clone(),
        Some("openrouter/seed"),
        Some("openrouter/own"),
    );

    // When the call runs.
    let _ = decide::execute(call(&noul_args(Some("openrouter/named"))), ctx).await;

    // Then the named model is what the handle was asked for.
    let asked = handle.asked();
    assert_eq!(asked.requested.as_deref(), Some("openrouter/named"));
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

#[rstest::rstest]
#[tokio::test]
async fn malformed_arguments_carry_serdes_reason_not_a_fixed_sentence() {
    // Given a call with a state but no questions at all.
    let handle = ScriptedHandle::with(noul_reply());

    // When the tool runs.
    let result = decide::execute(call(&serde_json::json!({ "state": 1 })), ctx(handle, None)).await;

    // Then the failure names the field that is actually missing, and no
    // longer the one fixed sentence every fault used to read.
    assert!(
        result.content.contains("missing field `questions`"),
        "got: {}",
        result.content
    );
    assert!(
        !result.content.contains("expected `state` and `questions`"),
        "got: {}",
        result.content
    );
}

/// A call carrying `questions` only, so each test spells just its question.
fn args_with_questions(questions: &serde_json::Value) -> serde_json::Value {
    serde_json::json!({ "state": "checkout shows a blank screen", "questions": questions })
}

#[rstest::rstest]
#[case(
    "is_bug",
    json!({ "instructions": "Is this a bug?", "criteria": {"true": "broken", "false": "fine"} }),
    "noul"
)]
#[case(
    "team",
    json!({ "instructions": "Which team?", "criteria": {"billing": "money"} }),
    "choice"
)]
#[case(
    "urgency",
    json!({ "instructions": "How urgent?", "criteria": ["can wait", "now"] }),
    "score"
)]
#[tokio::test]
async fn a_question_with_no_type_reaches_the_handle_as_the_kind_its_criteria_names(
    #[case] key: &str,
    #[case] question: serde_json::Value,
    #[case] kind: &'static str,
) {
    // Given a call whose question states no `type`.
    let handle = ScriptedHandle::with(Script::Reply(vec![]));

    // When the tool runs.
    let _ = decide::execute(
        call(&args_with_questions(&serde_json::json!({ key: question }))),
        ctx(handle.clone(), None),
    )
    .await;

    // Then the handle was asked, and the question reached it as that kind.
    let asked = handle.asked();
    assert_eq!(asked.question_kinds, vec![(key.to_owned(), kind)]);
}

#[rstest::rstest]
#[tokio::test]
async fn an_inferred_question_is_answered() {
    // Given a handle that answers the one question.
    let handle = ScriptedHandle::with(noul_reply());

    // When a call states no `type` on its question.
    let result = decide::execute(
        call(&args_with_questions(&json!({
            "is_bug": { "instructions": "Is this a bug?", "criteria": {"true": "broken", "false": "fine"} }
        }))),
        ctx(handle, None),
    )
    .await;

    // Then the call succeeds with the rendered answer.
    assert!(result.success, "got: {}", result.content);
    assert_eq!(result.content, "is_bug: 0.92");
}

#[rstest::rstest]
#[tokio::test]
async fn a_box_question_is_rejected_naming_the_supported_kinds_before_the_handle_is_asked() {
    // Given a call whose question names the `box` kind.
    let handle = ScriptedHandle::with(noul_reply());

    // When the tool runs.
    let result = decide::execute(
        call(&args_with_questions(&json!({
            "button": { "type": "box", "instructions": "Where is the button?" }
        }))),
        ctx(handle.clone(), None),
    )
    .await;

    // Then it fails naming `box` beside the three supported kinds, and the
    // handle — and so the provider — was never asked.
    assert!(!result.success);
    assert!(result.content.contains("`box`"), "got: {}", result.content);
    assert!(
        result
            .content
            .contains("jinn supports `noul`, `choice`, and `score` only"),
        "got: {}",
        result.content
    );
    assert!(handle.asked.lock().expect("asked lock").is_none());
}

#[rstest::rstest]
#[case(
    "is_bug",
    json!({ "instructions": "Is this a bug?" }),
    "has no `type` and no `criteria`"
)]
#[case(
    "is_bug",
    json!({ "instructions": "Is this a bug?", "criteria": "yes" }),
    "a `criteria` that is a string"
)]
#[case(
    "is_bug",
    json!({ "instructions": "Is this a bug?", "criteria": {} }),
    "a `criteria` that is an empty object"
)]
#[case(
    "urgency",
    json!({ "instructions": "How urgent?", "criteria": [] }),
    "a `criteria` that is an empty array"
)]
#[case(
    "is_bug",
    json!({ "type": "noul" }),
    "missing field `instructions`"
)]
#[case(
    "team",
    json!({ "type": "choice", "instructions": "Which team?" }),
    "missing field `criteria`"
)]
#[case(
    "is_bug",
    json!({ "type": "banana", "instructions": "Is this a bug?" }),
    "names the kind `banana`"
)]
#[case(
    "team",
    json!({ "type": "choice", "instructions": "Which team?", "criteria": ["a", "b"] }),
    "expected a map"
)]
#[tokio::test]
async fn a_failed_question_names_its_key_and_serdes_reason(
    #[case] key: &str,
    #[case] question: serde_json::Value,
    #[case] reason: &str,
) {
    // Given a call whose one question cannot be read.
    let handle = ScriptedHandle::with(noul_reply());

    // When the tool runs.
    let result = decide::execute(
        call(&args_with_questions(&serde_json::json!({ key: question }))),
        ctx(handle.clone(), None),
    )
    .await;

    // Then the failure names the question's key and serde's own reason,
    // and the handle was never asked.
    assert!(!result.success);
    assert!(
        result.content.contains(&format!("question `{key}`")),
        "got: {}",
        result.content
    );
    assert!(result.content.contains(reason), "got: {}", result.content);
    assert!(handle.asked.lock().expect("asked lock").is_none());
}

#[rstest::rstest]
#[test]
fn the_definition_carries_one_worked_example_per_kind() {
    // Given the advertised definition.
    let definition = decide::definition();

    // When reading its description.
    let description = &definition.description;

    // Then each kind is shown with its `type` and the shape its `criteria` takes.
    assert!(
        description.contains(r#""type": "noul""#),
        "got: {description}"
    );
    assert!(
        description.contains(r#""type": "choice""#),
        "got: {description}"
    );
    assert!(
        description.contains(r#""type": "score""#),
        "got: {description}"
    );
    assert!(
        description.contains(r#""criteria": {"true""#),
        "got: {description}"
    );
    assert!(
        description.contains(r#""criteria": {"billing""#),
        "got: {description}"
    );
    assert!(
        description.contains(r#""criteria": ["can wait""#),
        "got: {description}"
    );
}

#[rstest::rstest]
#[test]
fn the_guidelines_carry_one_worked_example_per_kind() {
    // Given the advertised definition.
    let definition = decide::definition();

    // When reading its prompt guidelines.
    let guidelines = definition.prompt_guidelines.join(" ");

    // Then each kind is shown with its `type` and the shape its `criteria` takes.
    assert!(
        guidelines.contains(r#""type": "noul""#),
        "got: {guidelines}"
    );
    assert!(
        guidelines.contains(r#""type": "choice""#),
        "got: {guidelines}"
    );
    assert!(
        guidelines.contains(r#""type": "score""#),
        "got: {guidelines}"
    );
    assert!(
        guidelines.contains(r#""criteria": {"true""#),
        "got: {guidelines}"
    );
    assert!(
        guidelines.contains(r#""criteria": {"billing""#),
        "got: {guidelines}"
    );
    assert!(
        guidelines.contains(r#""criteria": ["can wait""#),
        "got: {guidelines}"
    );
}

#[rstest::rstest]
#[tokio::test]
async fn a_finished_call_is_recorded_under_the_session_as_a_tool_call() {
    // Given a session the tool runs inside, and a handle that answers.
    let handle = ScriptedHandle::with(noul_reply());
    let session_id = jinn_core_types::SessionId::new();
    let mut context = ctx(handle.clone(), None);
    context.session_id = Some(session_id.clone());

    // When the tool runs.
    let _ = decide::execute(call(&noul_args(None)), context).await;

    // Then one record was asked for: source Tool, under the session, keyed
    // to this call's tool-call id.
    let recorded = handle.recorded();
    assert_eq!(recorded.len(), 1);
    assert_eq!(
        recorded[0].call.source,
        jinn_core_types::DecisionCallSource::Tool
    );
    assert_eq!(recorded[0].caller, Some(session_id));
    assert_eq!(
        recorded[0].tool_call_id.as_ref().map(ToString::to_string),
        Some("tc_decide_1".to_owned())
    );
}

#[rstest::rstest]
#[tokio::test]
async fn the_recorded_call_carries_the_request_the_reply_and_the_resolved_model() {
    // Given a handle that answers.
    let handle = ScriptedHandle::with(noul_reply());

    // When the tool runs.
    let _ = decide::execute(call(&noul_args(None)), ctx(handle.clone(), None)).await;

    // Then the record holds the state, the question under its key, the
    // answer, the served model, and the registry id the call resolved to.
    let recorded = handle.recorded();
    let call = &recorded[0].call;
    assert_eq!(
        call.state,
        serde_json::json!("checkout shows a blank screen")
    );
    assert!(call.questions.contains_key("is_bug"));
    assert!(
        matches!(call.answers.get("is_bug"), Some(DecisionAnswer::Noul { noul, .. }) if (noul - 0.92).abs() < 1e-9)
    );
    assert_eq!(call.served_model, "typesafe/jev-1.14");
    assert_eq!(
        call.resolved_model.as_deref(),
        Some("openrouter/typesafe/jev-1.14")
    );
}

#[rstest::rstest]
#[tokio::test]
async fn a_failed_call_records_nothing() {
    // Given a handle that refuses with NoModel.
    let handle = ScriptedHandle::with(Script::Fail(DecisionResolveError::NoModel));

    // When the tool runs.
    let _ = decide::execute(call(&noul_args(None)), ctx(handle.clone(), None)).await;

    // Then nothing was recorded: there is no reply to record.
    assert!(handle.recorded().is_empty());
}

#[rstest::rstest]
#[tokio::test]
async fn a_context_with_no_session_records_under_no_caller() {
    // Given a context whose tool runs outside any session.
    let handle = ScriptedHandle::with(noul_reply());

    // When the tool runs.
    let _ = decide::execute(call(&noul_args(None)), ctx(handle.clone(), None)).await;

    // Then the record's caller is None, so the node lands top-level.
    assert_eq!(handle.recorded()[0].caller, None);
}

#[rstest::rstest]
#[test]
fn the_description_joins_the_prose_and_the_examples_with_one_space() {
    // Given the advertised definition.
    let definition = decide::definition();

    // When reading across the seam between the prose and the examples.
    let seam = &definition.description[..];

    // Then the prose's last word is followed by exactly one space and the
    // examples' first word — no doubled space, no run-together words.
    assert!(
        seam.contains("reads `refused`. Examples — noul:"),
        "got: {}",
        &seam[seam
            .find("reads `refused`")
            .map_or(0, |i| i.saturating_sub(4))..]
            .lines()
            .next()
            .unwrap_or("")
            .to_owned()
    );
    assert!(!seam.contains("  "), "no doubled space anywhere: {seam}");
}
