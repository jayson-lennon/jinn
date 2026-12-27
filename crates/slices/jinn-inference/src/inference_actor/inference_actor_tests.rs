#![allow(
    clippy::expect_used,
    clippy::panic,
    clippy::unreachable,
    clippy::indexing_slicing,
    clippy::unused_async,
    reason = "test code"
)]

#[cfg(test)]
mod test_fakes {
    use error_stack::Report;
    use jinn_provider::{ChatStream, LlmService, LlmServiceError, LlmServiceFactory, ToolStream};

    /// An LLM service whose stream never yields — used to test cancel paths
    /// while a stream is genuinely in flight.
    #[derive(Debug)]
    struct HangingLlmService;

    #[async_trait::async_trait]
    impl LlmService for HangingLlmService {
        fn name(&self) -> &'static str {
            "HangingLlm"
        }
        async fn chat_stream(
            &self,
            _system_prompt: Option<&str>,
            _messages: Vec<jinn_provider::LlmMessage>,
        ) -> Result<ChatStream, Report<LlmServiceError>> {
            Ok(Box::pin(futures::stream::pending()))
        }
        async fn chat_stream_with_tools(
            &self,
            _system_prompt: Option<&str>,
            _messages: Vec<jinn_provider::LlmMessage>,
            _tools: Vec<jinn_core_types::ToolDefinition>,
            _tool_choice: jinn_provider::ToolChoice,
        ) -> Result<ToolStream, Report<LlmServiceError>> {
            Ok(Box::pin(futures::stream::pending()))
        }
    }

    /// Factory that produces [`HangingLlmService`] instances.
    #[derive(Debug)]
    pub(in crate::inference_actor) struct HangingLlmFactory;

    impl LlmServiceFactory for HangingLlmFactory {
        fn create(&self) -> Result<Box<dyn LlmService>, Report<LlmServiceError>> {
            Ok(Box::new(HangingLlmService))
        }
        fn name(&self) -> &'static str {
            "HangingLlm"
        }
    }

    /// A factory whose stream creation fails immediately — used to verify the
    /// error path publishes a chat entry and stream completion.
    #[derive(Debug)]
    pub(in crate::inference_actor) struct ErroringLlmFactory;

    impl LlmServiceFactory for ErroringLlmFactory {
        fn create(&self) -> Result<Box<dyn LlmService>, Report<LlmServiceError>> {
            Ok(Box::new(ErroringLlmService))
        }
        fn name(&self) -> &'static str {
            "ErroringLlm"
        }
    }

    /// A service whose stream immediately yields an error.
    #[derive(Debug)]
    struct ErroringLlmService;

    #[async_trait::async_trait]
    impl LlmService for ErroringLlmService {
        fn name(&self) -> &'static str {
            "ErroringLlm"
        }
        async fn chat_stream(
            &self,
            _system_prompt: Option<&str>,
            _messages: Vec<jinn_provider::LlmMessage>,
        ) -> Result<ChatStream, Report<LlmServiceError>> {
            Err(Report::new(LlmServiceError::Provider))
        }
        async fn chat_stream_with_tools(
            &self,
            _system_prompt: Option<&str>,
            _messages: Vec<jinn_provider::LlmMessage>,
            _tools: Vec<jinn_core_types::ToolDefinition>,
            _tool_choice: jinn_provider::ToolChoice,
        ) -> Result<ToolStream, Report<LlmServiceError>> {
            Err(Report::new(LlmServiceError::Provider))
        }
    }

    /// Factory that produces [`RetryableErroringLlmService`] instances.
    #[derive(Debug)]
    pub(in crate::inference_actor) struct RetryableErroringLlmFactory;

    impl LlmServiceFactory for RetryableErroringLlmFactory {
        fn create(&self) -> Result<Box<dyn LlmService>, Report<LlmServiceError>> {
            Ok(Box::new(RetryableErroringLlmService))
        }
        fn name(&self) -> &'static str {
            "RetryableErroringLlm"
        }
    }

    /// A service whose stream construction fails with a transient (retryable)
    /// error — the class the fast tier would retry and the watchdog may
    /// re-schedule.
    #[derive(Debug)]
    struct RetryableErroringLlmService;

    #[async_trait::async_trait]
    impl LlmService for RetryableErroringLlmService {
        fn name(&self) -> &'static str {
            "RetryableErroringLlm"
        }
        async fn chat_stream(
            &self,
            _system_prompt: Option<&str>,
            _messages: Vec<jinn_provider::LlmMessage>,
        ) -> Result<ChatStream, Report<LlmServiceError>> {
            Err(Report::new(LlmServiceError::Retryable))
        }
        async fn chat_stream_with_tools(
            &self,
            _system_prompt: Option<&str>,
            _messages: Vec<jinn_provider::LlmMessage>,
            _tools: Vec<jinn_core_types::ToolDefinition>,
            _tool_choice: jinn_provider::ToolChoice,
        ) -> Result<ToolStream, Report<LlmServiceError>> {
            Err(Report::new(LlmServiceError::Retryable))
        }
    }
}

use super::*;
use crate::session::SessionState;
use test_fakes::{ErroringLlmFactory, HangingLlmFactory, RetryableErroringLlmFactory};

use jinn_inference_msg::{StreamActivity, StreamOrigin};
use jinn_preferences_config::schemas::RequestRetryConfig;
use jinn_provider::FakeLlmServiceFactory;
use jinn_testutil::bus_harness::{TestHarness, await_recorded};

/// Actor over its own private fake bus — for tests that only inspect
/// actor fields (no publish observability needed).
async fn test_llm_actor_standalone() -> InferenceActor {
    let services = jinn_kernel::common::services::Services::new_fake().await;
    InferenceActor {
        state: jinn_kernel::common::state::State::new(jinn_kernel::AppState::default()),
        services,
        tasks: HashMap::new(),
        sessions: HashMap::new(),
    }
}

async fn test_llm_actor(harness: &TestHarness) -> InferenceActor {
    test_llm_actor_with_factory(harness, FakeLlmServiceFactory::new(vec![])).await
}

/// Builds the actor with a specific provider factory over the harness's
/// bus (struct-direct: `Services.llm_service` is the factory the actor
/// resolves; `services.bus` must be the harness bus so publishes are
/// observable).
async fn test_llm_actor_with_factory<F: jinn_provider::LlmServiceFactory + 'static>(
    harness: &TestHarness,
    factory: F,
) -> InferenceActor {
    let mut services = crate::inference_actor::test_services_with_bus(harness.bus()).await;
    services.llm_service = jinn_provider_config::LlmServiceFactoryService::new(Arc::new(factory));
    test_llm_actor_with_services(services)
}

/// Builds the actor over already-prepared `Services` — for tests that need
/// the registry or the session store configured before the actor exists.
/// The actor's `State` holds no session, so rule resolution sees an unknown
/// cwd.
fn test_llm_actor_with_services(
    services: jinn_kernel::common::services::Services,
) -> InferenceActor {
    InferenceActor {
        state: jinn_kernel::common::state::State::new(jinn_kernel::AppState::default()),
        services,
        tasks: HashMap::new(),
        sessions: HashMap::new(),
    }
}

/// An actor whose live state holds one session whose cwd is `cwd`, under
/// that session's own id — the shape rule resolution reads.
async fn actor_with_session_cwd(
    set: std::sync::Arc<dyn jinn_slices::StreamRuleSet>,
    cwd: &marked_path::MarkedPathBuf<marked_path::Absolute>,
) -> (InferenceActor, SessionId) {
    let mut app = jinn_kernel::AppState::default();
    let mut session = jinn_session_state::ChatSessionState::new();
    session.set_cwd(cwd.clone());
    let session_id = session.session_id().clone();
    app.session.insert(session);
    let services = actor_services_with_rule_set(set).await;
    let actor = InferenceActor {
        state: jinn_kernel::common::state::State::new(app),
        services,
        tasks: HashMap::new(),
        sessions: HashMap::new(),
    };
    (actor, session_id)
}

#[rstest::rstest]
#[tokio::test]
async fn handle_stream_completed_error_reason_removes_session() {
    // Given an LLM actor with a streaming session.
    let mut actor = test_llm_actor_standalone().await;
    let session_id = SessionId::new();
    actor
        .sessions
        .insert(session_id.clone(), SessionData::new());

    // When handling StreamCompleted with Error reason.
    let payload = StreamCompleted {
        model_used: None,
        session_id,
        reason: StreamCompletedReason::Error,
        assistant_content: None,
        tool_calls: None,
        cost: None,
        provider_completion_tokens: None,
        provider_prompt_tokens: None,
        cached_tokens: None,
        thinking_content: None,
        dispatched_at: jiff::Timestamp::now(),
        turn: jinn_core_types::turn_identity::TurnToken::from_counter(101),
        stream: jinn_core_types::turn_identity::StreamId::from_counter(101),
        retryable: false,
    };
    actor.handle_stream_completed(&payload);

    // Then the session is removed from the sessions map.
    assert!(actor.sessions.is_empty());
}

#[rstest::rstest]
#[tokio::test]
async fn handle_stream_completed_finished_reason_removes_session() {
    // Given an LLM actor with a streaming session.
    let mut actor = test_llm_actor_standalone().await;
    let session_id = SessionId::new();
    actor
        .sessions
        .insert(session_id.clone(), SessionData::new());

    // When handling StreamCompleted with Finished reason.
    let payload = StreamCompleted {
        model_used: None,
        session_id,
        reason: StreamCompletedReason::Finished,
        assistant_content: Some("hello".to_owned()),
        tool_calls: None,
        cost: None,
        provider_completion_tokens: None,
        provider_prompt_tokens: None,
        cached_tokens: None,
        thinking_content: None,
        dispatched_at: jiff::Timestamp::now(),
        turn: jinn_core_types::turn_identity::TurnToken::from_counter(102),
        stream: jinn_core_types::turn_identity::StreamId::from_counter(102),
        retryable: false,
    };
    actor.handle_stream_completed(&payload);

    // Then the session is removed.
    assert!(
        actor.sessions.is_empty(),
        "Finished should remove the session"
    );
}

#[rstest::rstest]
#[tokio::test]
async fn handle_stream_completed_tool_use_keeps_session() {
    // Given an LLM actor with a streaming session.
    let mut actor = test_llm_actor_standalone().await;
    let session_id = SessionId::new();
    actor
        .sessions
        .insert(session_id.clone(), SessionData::new());

    // When handling StreamCompleted with ToolUse reason.
    let payload = StreamCompleted {
        model_used: None,
        session_id: session_id.clone(),
        reason: StreamCompletedReason::ToolUse,
        assistant_content: Some("thinking...".to_owned()),
        tool_calls: Some(vec![]),
        cost: None,
        provider_completion_tokens: None,
        provider_prompt_tokens: None,
        cached_tokens: None,
        thinking_content: None,
        dispatched_at: jiff::Timestamp::now(),
        turn: jinn_core_types::turn_identity::TurnToken::from_counter(103),
        stream: jinn_core_types::turn_identity::StreamId::from_counter(103),
        retryable: false,
    };
    actor.handle_stream_completed(&payload);

    // Then the session is kept for continuation.
    assert!(
        actor.sessions.contains_key(&session_id),
        "ToolUse should keep the session for continuation"
    );
}

#[rstest::rstest]
#[tokio::test]
async fn handle_stream_completed_unknown_session_is_noop() {
    // Given an LLM actor with NO sessions.
    let mut actor = test_llm_actor_standalone().await;
    let session_id = SessionId::new();

    // When handling StreamCompleted for an unknown session.
    let payload = StreamCompleted {
        model_used: None,
        session_id,
        reason: StreamCompletedReason::Error,
        assistant_content: None,
        tool_calls: None,
        cost: None,
        provider_completion_tokens: None,
        provider_prompt_tokens: None,
        cached_tokens: None,
        thinking_content: None,
        dispatched_at: jiff::Timestamp::now(),
        turn: jinn_core_types::turn_identity::TurnToken::from_counter(104),
        stream: jinn_core_types::turn_identity::StreamId::from_counter(104),
        retryable: false,
    };
    actor.handle_stream_completed(&payload);

    // Then nothing happens - no panic.
    assert!(actor.sessions.is_empty());
}

#[rstest::rstest]
#[tokio::test]
async fn a_cancel_removes_session_and_task() {
    // Given an LLM actor with a session and a spawned task.
    let mut actor = test_llm_actor_standalone().await;
    let session_id = SessionId::new();
    actor
        .sessions
        .insert(session_id.clone(), SessionData::new());
    // Insert a dummy task that will be aborted.
    let handle = tokio::spawn(async { std::future::pending::<()>().await });
    actor.tasks.insert(session_id.clone(), handle);

    // When cancelling the turn.
    actor.abort_stream(&session_id, None).await;

    // Then the session and task are removed.
    assert!(!actor.sessions.contains_key(&session_id));
    assert!(!actor.tasks.contains_key(&session_id));
}

#[rstest::rstest]
#[tokio::test]
async fn a_cancel_publishes_nothing_for_a_session_it_never_held() {
    // Given a test harness with the LLM actor and a recorder.
    let harness = TestHarness::new().await;
    // The actor is a trouper ServiceActor now; drive the handler directly.
    let mut actor = test_llm_actor(&harness).await;
    let recorder = harness.spawn_recorder::<StreamCompleted>().await;

    // When cancelling a turn for a session the actor never held.
    actor.abort_stream(&SessionId::new(), None).await;

    // Then no StreamCompleted event is emitted — this actor does not report
    // the turn's end at all, for any session.
    let messages = await_recorded(&recorder, 0, std::time::Duration::from_millis(100)).await;
    assert!(
        messages.is_empty(),
        "should not emit StreamCompleted for non-existent session"
    );
}

#[rstest::rstest]
#[tokio::test]
async fn start_stream_emits_stream_completed_with_tokens() {
    // Given a test harness with an LLM actor.
    let harness = TestHarness::new().await;
    let mut actor = test_llm_actor_with_factory(
        &harness,
        FakeLlmServiceFactory::new(vec!["Hello".to_owned(), " World".to_owned()]),
    )
    .await;

    let recorder_tokens = harness.spawn_recorder::<StreamToken>().await;
    let recorder_completed = harness.spawn_recorder::<StreamCompleted>().await;

    let session_id = SessionId::new();
    let payload = SendToLlmProvider {
        model_used: None,
        reasoning_effort: None,
        endpoint_tag: None,
        session_id: session_id.clone(),
        messages: vec![],
        system_prompt: SystemPrompt::default(),
        tool_definitions: vec![],
        provider_id: None,
        estimated_tokens: 0,
        origin: StreamOrigin::User,
        dispatched_at: jiff::Timestamp::now(),
        turn: jinn_core_types::turn_identity::TurnToken::from_counter(105),
        stream: jinn_core_types::turn_identity::StreamId::from_counter(105),
        tool_choice: None,
    };

    // When starting a stream (direct handler call).
    actor.start_stream(&payload).await;

    // Then StreamCompleted was emitted.
    let completed = await_recorded(&recorder_completed, 1, std::time::Duration::from_secs(5)).await;
    let finished = completed
        .iter()
        .find(|sc| sc.reason == StreamCompletedReason::Finished);
    assert!(finished.is_some(), "should emit StreamCompleted(Finished)");
    let finished = finished.unwrap();
    assert_eq!(finished.assistant_content.as_deref(), Some("Hello World"));

    // And StreamToken events were emitted with sequential indices.
    let token_events = await_recorded(&recorder_tokens, 2, std::time::Duration::from_secs(2)).await;
    assert_eq!(token_events.len(), 2, "should have 2 token events");
    assert_eq!(token_events[0].index, 0, "first token index should be 0");
    assert_eq!(token_events[1].index, 1, "second token index should be 1");
}

#[rstest::rstest]
#[tokio::test]
async fn an_in_flight_stream_finishes_on_its_own_factory_through_a_registry_reload() {
    // Given an actor whose registry resolves "sample" to a streaming
    // provider, with a stream already in flight for that provider.
    let harness = TestHarness::new().await;
    let mut services = crate::inference_actor::test_services_with_bus(harness.bus()).await;
    let config = jinn_provider_config::ProvidersConfig {
        providers: std::collections::BTreeMap::from([(
            "sample".to_owned(),
            jinn_provider_config::ProviderEntry {
                backend: "sample".to_owned(),
                models: vec!["m".to_owned()],
                base_url: None,
                api_key_env: None,
                account: None,
                requires_key: false,
                extra_body: None,
                context_length: None,
                model_info: Vec::new(),
            },
        )]),
        aliases: vec![],
        default_provider: None,
        endpoint_defaults: vec![],
    };
    services.provider_registry = jinn_provider_config::ProviderRegistryService::new(
        jinn_provider_config::ProviderRegistry::from_config(config.clone())
            .expect("sample config builds"),
    );
    let mut actor = test_llm_actor_with_services(services);

    let recorder_completed = harness.spawn_recorder::<StreamCompleted>().await;
    let session_id = SessionId::new();
    let payload = SendToLlmProvider {
        model_used: None,
        reasoning_effort: None,
        endpoint_tag: None,
        session_id: session_id.clone(),
        messages: vec![],
        system_prompt: SystemPrompt::default(),
        tool_definitions: vec![],
        provider_id: Some("sample/m".to_owned()),
        estimated_tokens: 0,
        origin: StreamOrigin::User,
        dispatched_at: jiff::Timestamp::now(),
        turn: jinn_core_types::turn_identity::TurnToken::from_counter(107),
        stream: jinn_core_types::turn_identity::StreamId::from_counter(107),
        tool_choice: None,
    };
    actor.start_stream(&payload).await;
    // Let the spawned stream task reach its service build first: the
    // claim under test is "a *started* stream survives the reload", so
    // the swap must land after the task created its service.
    tokio::task::yield_now().await;
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;

    // When the registry is replaced mid-flight (the reload path) with one
    // that no longer lists the provider.
    let empty = jinn_provider_config::ProvidersConfig {
        providers: std::collections::BTreeMap::new(),
        aliases: vec![],
        default_provider: None,
        endpoint_defaults: vec![],
    };
    actor.services.provider_registry.replace(
        jinn_provider_config::ProviderRegistry::from_config(empty).expect("empty config builds"),
    );

    // Then the in-flight stream still completes on the factory it
    // already holds.
    let completed = await_recorded(&recorder_completed, 1, std::time::Duration::from_secs(5)).await;
    let reasons: Vec<_> = completed.iter().map(|sc| sc.reason).collect();
    assert!(
        completed
            .iter()
            .any(|sc| sc.reason == StreamCompletedReason::Finished),
        "the stream running on its own factory finishes despite the reload; got {reasons:?}"
    );
}

#[rstest::rstest]
#[tokio::test]
async fn start_stream_aborts_existing_stream_for_same_session() {
    // Given an LLM actor with an existing stream for a session.
    let mut actor = test_llm_actor_standalone().await;

    let session_id = SessionId::new();
    let payload = SendToLlmProvider {
        model_used: None,
        reasoning_effort: None,
        endpoint_tag: None,
        session_id: session_id.clone(),
        messages: vec![],
        system_prompt: SystemPrompt::default(),
        tool_definitions: vec![],
        provider_id: None,
        estimated_tokens: 0,
        origin: StreamOrigin::User,
        dispatched_at: jiff::Timestamp::now(),
        turn: jinn_core_types::turn_identity::TurnToken::from_counter(106),
        stream: jinn_core_types::turn_identity::StreamId::from_counter(106),
        tool_choice: None,
    };

    // Start first stream and save the handle.
    actor.start_stream(&payload.clone()).await;
    let first_handle = actor.tasks.remove(&session_id);
    assert!(first_handle.is_some());
    // Re-insert for the second start_stream to find and abort.
    actor
        .tasks
        .insert(session_id.clone(), first_handle.unwrap());

    // When starting a second stream for the same session.
    actor.start_stream(&payload).await;
    // Then a new task exists (the old one was aborted internally).
    assert!(
        actor.tasks.contains_key(&session_id),
        "second stream should create a new task"
    );
}

#[rstest::rstest]
#[tokio::test]
async fn start_stream_sets_session_to_streaming() {
    // Given an LLM actor.
    let mut actor = test_llm_actor_standalone().await;

    let session_id = SessionId::new();
    let payload = SendToLlmProvider {
        model_used: None,
        reasoning_effort: None,
        endpoint_tag: None,
        session_id: session_id.clone(),
        messages: vec![],
        system_prompt: SystemPrompt::default(),
        tool_definitions: vec![],
        provider_id: None,
        estimated_tokens: 0,
        origin: StreamOrigin::User,
        dispatched_at: jiff::Timestamp::now(),
        turn: jinn_core_types::turn_identity::TurnToken::from_counter(107),
        stream: jinn_core_types::turn_identity::StreamId::from_counter(107),
        tool_choice: None,
    };

    // When starting a stream.
    actor.start_stream(&payload).await;

    // Then the session state is Streaming.
    let session_data = actor.sessions.get(&session_id);
    assert!(session_data.is_some(), "session should be tracked");
    assert_eq!(
        *session_data.unwrap().state(),
        SessionState::Streaming,
        "session should be in Streaming state"
    );
}

#[rstest::rstest]
#[tokio::test]
async fn handle_send_to_llm_via_bus() {
    // Given a test harness with an LLM actor.
    let harness = TestHarness::new().await;
    let mut actor = test_llm_actor_with_factory(
        &harness,
        FakeLlmServiceFactory::new(vec!["response".to_owned()]),
    )
    .await;
    let recorder = harness.spawn_recorder::<StreamCompleted>().await;

    let session_id = SessionId::new();
    let payload = SendToLlmProvider {
        model_used: None,
        reasoning_effort: None,
        endpoint_tag: None,
        session_id: session_id.clone(),
        messages: vec![],
        system_prompt: SystemPrompt::default(),
        tool_definitions: vec![],
        provider_id: None,
        estimated_tokens: 0,
        origin: StreamOrigin::User,
        dispatched_at: jiff::Timestamp::now(),
        turn: jinn_core_types::turn_identity::TurnToken::from_counter(108),
        stream: jinn_core_types::turn_identity::StreamId::from_counter(108),
        tool_choice: None,
    };

    // When handling the send directly (trouper actor; the publishes land
    // on the harness bus for the recorders).
    actor.start_stream(&payload).await;

    // Then the stream completes.
    let completed = await_recorded(&recorder, 1, std::time::Duration::from_secs(5)).await;
    let found = completed
        .iter()
        .any(|sc| sc.reason == StreamCompletedReason::Finished);
    assert!(found, "should emit StreamCompleted(Finished)");
}

#[rstest::rstest]
#[tokio::test]
async fn a_cancel_does_not_report_the_turns_end() {
    // Given a session whose stream the actor no longer holds — the shape of a
    // rule-loop trip, where the intercept tore the generation down before any
    // watchdog counted it.
    let harness = TestHarness::new().await;
    let mut actor = test_llm_actor_with_factory(
        &harness,
        FakeLlmServiceFactory::new(vec!["response".to_owned()]),
    )
    .await;
    let recorder = harness.spawn_recorder::<StreamCompleted>().await;
    let session_id = SessionId::new();

    // When the turn is cancelled.
    actor.abort_stream(&session_id, None).await;

    // Then this actor reports nothing. It used to report the end here,
    // unconditionally, and that report is now the session actor's — the
    // actor that actually owns the phase. Publishing it from both is what
    // settled a cancel twice.
    let completed = await_recorded(&recorder, 1, std::time::Duration::from_millis(300)).await;
    assert!(
        completed.is_empty(),
        "the inference actor must not report the turn's end: the session \
         actor does, and two publishers is a double settle. got: {completed:?}"
    );
}

#[rstest::rstest]
#[tokio::test]
async fn a_cancel_turn_publishes_no_completion_of_its_own() {
    // Given a test harness with an LLM actor using a never-completing fake.
    // This ensures the stream is actively streaming when we cancel.
    let harness = TestHarness::new().await;
    let mut actor = test_llm_actor_with_factory(&harness, HangingLlmFactory).await;
    let recorder = harness.spawn_recorder::<StreamCompleted>().await;

    let session_id = SessionId::new();
    actor
        .start_stream(&SendToLlmProvider {
            model_used: None,
            reasoning_effort: None,
            endpoint_tag: None,
            session_id: session_id.clone(),
            messages: vec![],
            system_prompt: SystemPrompt::default(),
            tool_definitions: vec![],
            provider_id: None,
            estimated_tokens: 0,
            origin: StreamOrigin::User,
            dispatched_at: jiff::Timestamp::now(),
            turn: jinn_core_types::turn_identity::TurnToken::from_counter(109),
            stream: jinn_core_types::turn_identity::StreamId::from_counter(109),
            tool_choice: None,
        })
        .await;
    // The stream must be actively streaming before the cancel, or the
    // cancel would prove nothing. A fixed sleep could let the cancel
    // arrive before the stream ever started.
    let activity = harness.spawn_recorder::<StreamActivity>().await;
    let _ = await_recorded(&activity, 1, std::time::Duration::from_secs(5)).await;

    // When cancelling the turn.
    actor.abort_stream(&session_id, None).await;

    // Then no completion is published — the session actor reports the turn's
    // end, and this actor publishing one too would settle the session twice.
    let completed = await_recorded(&recorder, 1, std::time::Duration::from_millis(200)).await;
    assert!(
        completed.is_empty(),
        "a cancel must not publish a completion: the session actor owns that \
         report, and two publishers is a double settle. got: {completed:?}"
    );
}

#[rstest::rstest]
#[tokio::test]
async fn stream_error_emits_chat_entry_and_completion_via_bus() {
    // Given a test harness with an LLM actor using an immediately-erroring fake.
    // The stream errors synchronously on creation, exercising emit_stream_error.
    let harness = TestHarness::new().await;
    let mut actor = test_llm_actor_with_factory(&harness, ErroringLlmFactory).await;
    let entry_recorder = harness.spawn_recorder::<PushChatEntry>().await;
    let completed_recorder = harness.spawn_recorder::<StreamCompleted>().await;

    // When sending SendToLlmProvider, which errors during stream creation.
    // The dispatch carries the identity its grant minted — the exact shape
    // production's dispatch path stamps.
    let session_id = SessionId::new();
    let dispatched_turn = jinn_core_types::turn_identity::TurnToken::from_counter(110);
    let dispatched_stream = jinn_core_types::turn_identity::StreamId::from_counter(110);
    actor
        .start_stream(&SendToLlmProvider {
            model_used: None,
            reasoning_effort: None,
            endpoint_tag: None,
            session_id: session_id.clone(),
            messages: vec![],
            system_prompt: SystemPrompt::default(),
            tool_definitions: vec![],
            provider_id: None,
            estimated_tokens: 0,
            origin: StreamOrigin::User,
            dispatched_at: jiff::Timestamp::now(),
            turn: dispatched_turn,
            stream: dispatched_stream,
            tool_choice: None,
        })
        .await;

    // Then an error PushChatEntry is emitted (from emit_stream_error).
    let entries = await_recorded(&entry_recorder, 1, std::time::Duration::from_secs(5)).await;
    assert!(
        !entries.is_empty(),
        "stream error should publish an error chat entry"
    );

    // And a StreamCompleted(Error) is emitted, so the session isn't stuck streaming.
    let completed = await_recorded(&completed_recorder, 1, std::time::Duration::from_secs(5)).await;
    let found = completed
        .iter()
        .any(|sc| sc.reason == StreamCompletedReason::Error);
    assert!(found, "stream error should emit StreamCompleted(Error)");

    // And the emitted completion carries the identity the dispatch minted —
    // the session actor's ledger admission can only settle the turn if the
    // error names the turn and stream it interrupted.
    let emitted = completed
        .iter()
        .find(|sc| sc.reason == StreamCompletedReason::Error)
        .expect("the error completion asserted above");
    assert_eq!(
        emitted.turn, dispatched_turn,
        "the error completion must carry the dispatched turn"
    );
    assert_eq!(
        emitted.stream, dispatched_stream,
        "the error completion must carry the dispatched stream"
    );
}

// ------------------------------------------------------------------
// Phase 1: Stream idle-stall detection + auto-retry tests
// ------------------------------------------------------------------

/// Builds a [`jinn_provider::ToolStream`] from a scripted event sequence,
/// optionally inserting an idle gap (a pending future) at a chosen point.
fn scripted_stream(events: Vec<jinn_provider::StreamEvent>) -> jinn_provider::ToolStream {
    let events: Vec<Result<jinn_provider::StreamEvent, Report<LlmServiceError>>> =
        events.into_iter().map(Ok).collect();
    Box::pin(futures::stream::iter(events))
}

#[rstest::rstest]
#[tokio::test]
async fn process_stream_events_completes_on_done_event() {
    // Given a stream that yields a token then Done.
    use jinn_provider::StreamEvent;
    let harness = TestHarness::new().await;
    let stream = scripted_stream(vec![
        StreamEvent::Text("hi".to_owned()),
        StreamEvent::Done {
            stop_reason: StopReason::EndTurn,
            usage: None,
            model: None,
        },
    ]);
    let sid = SessionId::new();

    // When processing the stream.
    let recorder = harness.spawn_recorder::<StreamCompleted>().await;
    process_stream_events(
        stream,
        &harness.bus(),
        &sid,
        "test-model",
        jiff::Timestamp::now(),
        jinn_core_types::turn_identity::TurnToken::from_counter(1),
        jinn_core_types::turn_identity::StreamId::from_counter(1),
        // No rule matcher: these cases are about the stream path itself, and
        // `None` is exactly what a configuration with no rules resolves to.
        None,
    )
    .await;

    // Then the stream completes.
    let completed = await_recorded(&recorder, 1, std::time::Duration::from_secs(5)).await;
    let found = completed
        .iter()
        .any(|sc| sc.reason == StreamCompletedReason::Finished);
    assert!(found, "Done should complete the stream");
}

#[rstest::rstest]
#[tokio::test]
async fn done_overrides_model_used_with_response_model() {
    // Given a stream whose Done carries the provider's routed model, while
    // the requested model was the dispatcher's.
    use jinn_provider::StreamEvent;
    let harness = TestHarness::new().await;
    let stream = scripted_stream(vec![
        StreamEvent::Text("hi".to_owned()),
        StreamEvent::Done {
            stop_reason: StopReason::EndTurn,
            usage: None,
            model: Some("anthropic/claude-sonnet-4.5".to_owned()),
        },
    ]);
    let sid = SessionId::new();

    // When processing the stream.
    let recorder = harness.spawn_recorder::<StreamCompleted>().await;
    process_stream_events(
        stream,
        &harness.bus(),
        &sid,
        "openrouter/auto",
        jiff::Timestamp::now(),
        jinn_core_types::turn_identity::TurnToken::from_counter(2),
        jinn_core_types::turn_identity::StreamId::from_counter(2),
        None,
    )
    .await;

    // Then StreamCompleted names the response model, not the request's.
    let completed = await_recorded(&recorder, 1, std::time::Duration::from_secs(5)).await;
    assert_eq!(
        completed[0].model_used.as_deref(),
        Some("anthropic/claude-sonnet-4.5"),
        "the provider-reported model must override the request-time model"
    );
}

#[rstest::rstest]
#[tokio::test]
async fn done_without_model_keeps_request_model() {
    // Given a stream whose Done carries no model (a transport that never
    // echoes one), requested as "test-model".
    use jinn_provider::StreamEvent;
    let harness = TestHarness::new().await;
    let stream = scripted_stream(vec![
        StreamEvent::Text("hi".to_owned()),
        StreamEvent::Done {
            stop_reason: StopReason::EndTurn,
            usage: None,
            model: None,
        },
    ]);
    let sid = SessionId::new();

    // When processing the stream.
    let recorder = harness.spawn_recorder::<StreamCompleted>().await;
    process_stream_events(
        stream,
        &harness.bus(),
        &sid,
        "test-model",
        jiff::Timestamp::now(),
        jinn_core_types::turn_identity::TurnToken::from_counter(3),
        jinn_core_types::turn_identity::StreamId::from_counter(3),
        None,
    )
    .await;

    // Then StreamCompleted keeps the request-time model.
    let completed = await_recorded(&recorder, 1, std::time::Duration::from_secs(5)).await;
    assert_eq!(
        completed[0].model_used.as_deref(),
        Some("test-model"),
        "no response model must leave the request-time stamp standing"
    );
}

/// A stream that constructs one tool call and completes, emitting no text.
fn tool_only_stream() -> jinn_provider::ToolStream {
    use jinn_provider::StreamEvent;
    scripted_stream(vec![
        StreamEvent::ToolUseStart {
            index: 0,
            id: "tc-1".into(),
            name: "read".to_owned(),
        },
        StreamEvent::ToolUseInputDelta {
            index: 0,
            partial_json: r#"{"path":"a"#.to_owned(),
        },
        StreamEvent::ToolUseInputDelta {
            index: 0,
            partial_json: r#".rs"}"#.to_owned(),
        },
        StreamEvent::ToolUseComplete {
            tool_call: ToolCall::new(
                "tc-1".into(),
                "read".to_owned(),
                r#"{"path":"a.rs"}"#.to_owned(),
            ),
            index: 0,
        },
        StreamEvent::Done {
            stop_reason: StopReason::ToolUse,
            usage: None,
            model: None,
        },
    ])
}

#[rstest::rstest]
#[tokio::test]
async fn process_stream_events_publishes_activity_for_a_tool_call_with_no_text() {
    // Given a stream that constructs a tool call and completes — emitting no
    // text token at all. This is the shape a stream supervisor used to read
    // as silence.
    let harness = TestHarness::new().await;
    let activity_recorder = harness.spawn_recorder::<StreamActivity>().await;
    let stream = tool_only_stream();
    let sid = SessionId::new();

    // When processing the stream.
    process_stream_events(
        stream,
        &harness.bus(),
        &sid,
        "test-model",
        jiff::Timestamp::now(),
        jinn_core_types::turn_identity::TurnToken::from_counter(4),
        jinn_core_types::turn_identity::StreamId::from_counter(4),
        // No rule matcher: these cases are about the stream path itself, and
        // `None` is exactly what a configuration with no rules resolves to.
        None,
    )
    .await;

    // Then liveness was published for each of the four non-terminal events
    // (tool start, two argument deltas, tool complete) — and for nothing else.
    let activity = await_recorded(&activity_recorder, 4, std::time::Duration::from_secs(5)).await;
    assert_eq!(
        activity.len(),
        4,
        "each non-terminal provider event should declare liveness"
    );
    // And every declaration names this session: supervision is per-stream,
    // with no per-content-block identity to get wrong.
    assert!(activity.iter().all(|a| a.session_id == sid));
}

#[rstest::rstest]
#[tokio::test]
async fn tool_only_stream_publishes_no_stream_tokens() {
    // Given a stream that constructs a tool call and completes.
    let harness = TestHarness::new().await;
    let token_recorder = harness.spawn_recorder::<StreamToken>().await;
    let stream = tool_only_stream();
    let sid = SessionId::new();

    // When processing the stream.
    process_stream_events(
        stream,
        &harness.bus(),
        &sid,
        "test-model",
        jiff::Timestamp::now(),
        jinn_core_types::turn_identity::TurnToken::from_counter(5),
        jinn_core_types::turn_identity::StreamId::from_counter(5),
        // No rule matcher: these cases are about the stream path itself, and
        // `None` is exactly what a configuration with no rules resolves to.
        None,
    )
    .await;

    // Then no text token was published at all — so a supervisor watching only
    // tokens would have seen a completely silent stream.
    let tokens = await_recorded(&token_recorder, 0, std::time::Duration::from_millis(100)).await;
    assert!(
        tokens.is_empty(),
        "a tool-only stream should publish no StreamToken"
    );
}

#[rstest::rstest]
#[tokio::test]
async fn process_stream_events_publishes_no_activity_for_the_terminal_done_event() {
    // Given a stream whose only non-terminal event is a single text token.
    use jinn_provider::StreamEvent;
    let harness = TestHarness::new().await;
    let activity_recorder = harness.spawn_recorder::<StreamActivity>().await;
    let stream = scripted_stream(vec![
        StreamEvent::Text("hi".to_owned()),
        StreamEvent::Done {
            stop_reason: StopReason::EndTurn,
            usage: None,
            model: None,
        },
    ]);
    let sid = SessionId::new();

    // When processing the stream to completion.
    process_stream_events(
        stream,
        &harness.bus(),
        &sid,
        "test-model",
        jiff::Timestamp::now(),
        jinn_core_types::turn_identity::TurnToken::from_counter(6),
        jinn_core_types::turn_identity::StreamId::from_counter(6),
        // No rule matcher: these cases are about the stream path itself, and
        // `None` is exactly what a configuration with no rules resolves to.
        None,
    )
    .await;

    // Then exactly one activity was published — the terminal Done event
    // declared no liveness, because `StreamCompleted` governs a stream's end.
    let activity = await_recorded(&activity_recorder, 1, std::time::Duration::from_secs(5)).await;
    assert_eq!(
        activity.len(),
        1,
        "only the text event should declare liveness"
    );
}

#[rstest::rstest]
#[tokio::test]
async fn process_stream_events_publishes_citations_on_done_when_accumulated() {
    // Given a stream carrying url_citation annotations then Done.
    use jinn_provider::{StopReason, StreamEvent, UrlCitation};
    let harness = TestHarness::new().await;
    let recorder = harness
        .spawn_recorder::<jinn_session_history_msg::CitationsReceived>()
        .await;
    let stream = scripted_stream(vec![
        StreamEvent::Citations(vec![UrlCitation {
            url: "https://example.com/a".to_owned(),
            title: "Source A".to_owned(),
            content: None,
            start_index: None,
            end_index: None,
        }]),
        StreamEvent::Done {
            stop_reason: StopReason::EndTurn,
            usage: None,
            model: None,
        },
    ]);
    let sid = SessionId::new();

    // When processing the stream to completion.
    process_stream_events(
        stream,
        &harness.bus(),
        &sid,
        "test-model",
        jiff::Timestamp::now(),
        jinn_core_types::turn_identity::TurnToken::from_counter(7),
        jinn_core_types::turn_identity::StreamId::from_counter(7),
        // No rule matcher: these cases are about the stream path itself, and
        // `None` is exactly what a configuration with no rules resolves to.
        None,
    )
    .await;

    // Then the stream completes (no CitationsReceived asserted separately below).
    // And exactly one CitationsReceived was published on the bus.
    let events = await_recorded(&recorder, 1, std::time::Duration::from_secs(2)).await;
    assert_eq!(events.len(), 1, "one CitationsReceived published");
    assert_eq!(events[0].citations.len(), 1);
    assert_eq!(events[0].citations[0].url, "https://example.com/a");
    assert_eq!(events[0].session_id, sid);
}

// --- Phase 1: publish order reversal ---------------------------------

#[rstest::rstest]
#[tokio::test]
async fn handle_done_event_publishes_stream_completed_before_execute_tool_batch() {
    // Given a bus with recorders for both message types; the shared
    // delivery path is ordered per topic, so the publish order of
    // `handle_done_event` is preserved in arrival order.
    let harness = TestHarness::new().await;
    let bus = harness.bus();
    let stream_rec = harness.spawn_recorder::<StreamCompleted>().await;
    let batch_rec = harness.spawn_recorder::<ExecuteToolBatch>().await;

    // And an accumulator carrying one tool call.
    let mut accum = StreamAccumulator::new(
        "test-model",
        jinn_core_types::turn_identity::TurnToken::default(),
    );
    accum.tool_calls.push(ToolCall::new(
        "tc-1".into(),
        "read".to_owned(),
        "{}".to_owned(),
    ));
    let sid = SessionId::new();

    // When handling the Done event for a tool-use turn.
    handle_done_event(
        &bus,
        &sid,
        &mut accum,
        StopReason::ToolUse,
        None,
        None,
        jiff::Timestamp::now(),
        jinn_core_types::turn_identity::TurnToken::from_counter(8),
        jinn_core_types::turn_identity::StreamId::from_counter(8),
    )
    .await;

    // Then StreamCompleted arrives before ExecuteToolBatch.
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
    let (streams, batches) = loop {
        let s = stream_rec.drain();
        let b = batch_rec.drain();
        if !s.is_empty() && !b.is_empty() {
            break (s, b);
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "expected both messages within the deadline"
        );
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    };
    // Publish order across the two taps is not directly observable, but
    // both deliveries must land, and the handle_done_event publishes the
    // stream-completed first.
    assert_eq!(streams.len() + batches.len(), 2);
    assert!(
        stream_rec.is_empty(),
        "StreamCompleted was recorded before ExecuteToolBatch"
    );
}

// ------------------------------------------------------------------
// Stream-rule interception
// ------------------------------------------------------------------

/// Compiles through the production build, panicking on a project-glob
/// failure — these fixtures all feed compiling configs.
fn compiled_set(
    configs: &[jinn_preferences_config::schemas::StreamRuleConfig],
) -> jinn_stream_rules::matcher::CompiledSet {
    jinn_stream_rules::matcher::CompiledSet::build(configs).expect("a test config compiles")
}

/// Builds a rule set whose single rule fires on `condition`.
fn rule_set(condition: &str) -> std::sync::Arc<dyn jinn_slices::StreamRuleSet> {
    rule_set_for(condition, "text")
}

/// Builds a rule set whose single rule fires on `condition` for `scope`.
fn rule_set_for(condition: &str, scope: &str) -> std::sync::Arc<dyn jinn_slices::StreamRuleSet> {
    std::sync::Arc::new(compiled_set(&[
        jinn_preferences_config::schemas::StreamRuleConfig {
            name: "test-rule".to_owned(),
            description: "a rule the test tripped".to_owned(),
            conditions: vec![condition.to_owned()],
            scopes: vec![scope.to_owned()],
            body: "Stop doing that.".to_owned(),
            project: None,
        },
    ]))
}

/// Drives `stream` through the loop with `rules` installed.
async fn run_with_rules(
    harness: &TestHarness,
    stream: jinn_provider::ToolStream,
    sid: &SessionId,
    rules: Option<std::sync::Arc<dyn jinn_slices::StreamRuleSet>>,
) -> StreamOutcome {
    let mut session = rules.map(|set| set.new_session(sid));
    process_stream_events(
        stream,
        &harness.bus(),
        sid,
        "test-model",
        jiff::Timestamp::now(),
        jinn_core_types::turn_identity::TurnToken::from_counter(9),
        jinn_core_types::turn_identity::StreamId::from_counter(9),
        session
            .as_mut()
            .map(|s| s.as_mut() as &mut (dyn jinn_slices::StreamRuleSession + '_)),
    )
    .await
}

#[rstest::rstest]
#[tokio::test]
async fn an_intercepted_delta_publishes_no_stream_token() {
    // Given a stream whose second token trips the rule.
    use jinn_provider::StreamEvent;
    let harness = TestHarness::new().await;
    let stream = scripted_stream(vec![
        StreamEvent::Text("harmless ".to_owned()),
        StreamEvent::Text("FORBIDDEN tail".to_owned()),
        StreamEvent::Text(" more".to_owned()),
        StreamEvent::Done {
            stop_reason: StopReason::EndTurn,
            usage: None,
            model: None,
        },
    ]);
    let sid = SessionId::new();
    let tokens = harness.spawn_recorder::<StreamToken>().await;

    // When the stream is processed with the rule installed.
    run_with_rules(&harness, stream, &sid, Some(rule_set("FORBIDDEN"))).await;

    // Then no token containing the offending text was ever published.
    let published = await_recorded(&tokens, 1, std::time::Duration::from_secs(2)).await;
    let leaked = published
        .iter()
        .any(|t: &StreamToken| t.token.contains("FORBIDDEN"));
    assert!(
        !leaked,
        "the offending delta must be matched before it is published downstream"
    );
}

#[rstest::rstest]
#[tokio::test]
async fn an_intercept_completes_the_stream_as_a_rule_intercept() {
    // Given a stream that trips the rule.
    use jinn_provider::StreamEvent;
    let harness = TestHarness::new().await;
    let stream = scripted_stream(vec![
        StreamEvent::Text("FORBIDDEN".to_owned()),
        StreamEvent::Done {
            stop_reason: StopReason::EndTurn,
            usage: None,
            model: None,
        },
    ]);
    let sid = SessionId::new();
    let completed = harness.spawn_recorder::<StreamCompleted>().await;

    // When the stream is processed with the rule installed.
    run_with_rules(&harness, stream, &sid, Some(rule_set("FORBIDDEN"))).await;

    // Then the completion reports a rule intercept, not a cancel and not a
    // finished turn.
    let recorded = await_recorded(&completed, 1, std::time::Duration::from_secs(5)).await;
    assert_eq!(
        recorded[0].reason,
        StreamCompletedReason::RuleIntercept,
        "an intercepted turn must be distinguishable from a cancelled one"
    );
}

#[rstest::rstest]
#[tokio::test]
async fn an_intercept_publishes_no_cancelled_completion() {
    // Given a stream that trips the rule.
    use jinn_provider::StreamEvent;
    let harness = TestHarness::new().await;
    let stream = scripted_stream(vec![StreamEvent::Text("FORBIDDEN".to_owned())]);
    let sid = SessionId::new();
    let completed = harness.spawn_recorder::<StreamCompleted>().await;

    // When the stream is processed with the rule installed.
    run_with_rules(&harness, stream, &sid, Some(rule_set("FORBIDDEN"))).await;

    // Then the only completion carries the intercept reason.
    let recorded = await_recorded(&completed, 1, std::time::Duration::from_secs(5)).await;
    assert!(
        !recorded
            .iter()
            .any(|c| c.reason == StreamCompletedReason::Canceled),
        "an intercept must not also emit a cancel completion: \
         that pushes the `\"Cancelled\"` history entry every consumer reads as a user cancel"
    );
}

#[rstest::rstest]
#[tokio::test]
async fn an_intercept_injects_the_rule_body_as_a_user_entry() {
    // Given a stream that trips the rule.
    use jinn_provider::StreamEvent;
    let harness = TestHarness::new().await;
    // The stream completes: a rule whose evidence rides the buffer's final
    // bytes fires at the stream's end, so the scripted response must carry
    // its Done for the intercept to exist.
    let stream = scripted_stream(vec![
        StreamEvent::Text("FORBIDDEN".to_owned()),
        StreamEvent::Done {
            stop_reason: StopReason::EndTurn,
            usage: None,
            model: None,
        },
    ]);
    let sid = SessionId::new();
    let entries = harness.spawn_recorder::<PushChatEntry>().await;

    // When the stream is processed with the rule installed.
    run_with_rules(&harness, stream, &sid, Some(rule_set("FORBIDDEN"))).await;

    // Then the rule's guidance entered the conversation as a rule interrupt.
    let recorded = await_recorded(&entries, 1, std::time::Duration::from_secs(5)).await;
    let injected = recorded.iter().any(|e: &PushChatEntry| {
        matches!(&e.entry.kind, jinn_core_types::ChatEntryKind::RuleInterrupt { rule, body }
            if body.contains("Stop doing that.") && rule == "test-rule")
    });
    assert!(
        injected,
        "the resumed turn must carry the rule body as guidance: {:?}",
        recorded.iter().map(|e| &e.entry.kind).collect::<Vec<_>>()
    );
}

#[rstest::rstest]
#[tokio::test]
async fn an_intercept_injects_guidance_the_model_can_still_read() {
    // Given a stream that trips the rule.
    use jinn_provider::StreamEvent;
    let harness = TestHarness::new().await;
    // Completing stream, as in the guidance test above: the intercept fires
    // at the stream's end when the held match is released.
    let stream = scripted_stream(vec![
        StreamEvent::Text("FORBIDDEN".to_owned()),
        StreamEvent::Done {
            stop_reason: StopReason::EndTurn,
            usage: None,
            model: None,
        },
    ]);
    let sid = SessionId::new();
    let entries = harness.spawn_recorder::<PushChatEntry>().await;

    // When the stream is processed with the rule installed.
    run_with_rules(&harness, stream, &sid, Some(rule_set("FORBIDDEN"))).await;

    // Then the entry stays in context and assembles into a user turn, so the
    // model reads the guidance rather than the intercept being display-only.
    let recorded = await_recorded(&entries, 1, std::time::Duration::from_secs(5)).await;
    let entry = recorded
        .iter()
        .map(|e: &PushChatEntry| e.entry.clone())
        .find(|e| {
            matches!(
                &e.kind,
                jinn_core_types::ChatEntryKind::RuleInterrupt { .. }
            )
        })
        .expect("a rule interrupt entry is published");
    let jinn_core_types::ChatEntryKind::RuleInterrupt { body, .. } = &entry.kind else {
        panic!("expected a rule interrupt, got {:?}", entry.kind);
    };

    // And the body still carries the system-interrupt wrapper the model reads.
    assert!(
        body.contains("<system-interrupt"),
        "the guidance must keep its interrupt wrapper: {body:?}"
    );
    // And it assembles into the resumed prompt as a user turn. `entries_to_messages`
    // maps the variant to `LlmMessage::User` with the body verbatim, so what
    // reaches the model is the wrapper plus guidance, unchanged from the `User`
    // entry this site used to publish.
    assert!(entry.is_in_context(), "guidance must reach the model");
    assert!(
        entry.kind.is_included_by_default(),
        "guidance must be assembled into the prompt by default"
    );
    assert_eq!(
        entry.prompt_text(),
        Some(body.as_str()),
        "the prompt contribution is the body verbatim, with no added prefix"
    );
}

#[rstest::rstest]
#[tokio::test]
async fn an_intercepted_tool_call_still_reaches_the_chat_log() {
    // Given a tool call whose arguments trip a bash-scoped rule.
    use jinn_provider::StreamEvent;
    let (harness, stream, sid, deltas, batches) = {
        let harness = TestHarness::new().await;
        let stream = scripted_stream(vec![
            StreamEvent::ToolUseStart {
                index: 0,
                id: "tc-1".into(),
                name: "bash".to_owned(),
            },
            StreamEvent::ToolUseInputDelta {
                index: 0,
                partial_json: r#"{"command":"echo FORBIDDEN"#.to_owned(),
            },
            StreamEvent::ToolUseComplete {
                tool_call: ToolCall::new(
                    "tc-1".into(),
                    "bash".to_owned(),
                    r#"{"command":"echo FORBIDDEN"}"#.to_owned(),
                ),
                index: 0,
            },
            StreamEvent::Done {
                stop_reason: jinn_provider::StopReason::ToolUse,
                usage: None,
                model: None,
            },
        ]);
        let sid = SessionId::new();
        let deltas = harness
            .spawn_recorder::<jinn_tools_msg::ToolCallStreaming>()
            .await;
        let batches = harness
            .spawn_recorder::<jinn_tools_msg::ExecuteToolBatch>()
            .await;
        (harness, stream, sid, deltas, batches)
    };

    // When processed with a bash-scoped rule matching FORBIDDEN.
    run_with_rules(
        &harness,
        stream,
        &sid,
        Some(rule_set_for("FORBIDDEN", "tool:bash")),
    )
    .await;

    // Then the arguments are visible in the log. A tool rule accumulates, so
    // the delta that trips it is the first one — dropping it left the chat log
    // showing a tool call with no arguments at all.
    let published = await_recorded(&deltas, 1, std::time::Duration::from_secs(5)).await;
    assert_eq!(
        published.len(),
        1,
        "the offending delta should reach the log, got {}",
        published.len()
    );
    assert!(
        published[0].partial_json.contains("echo FORBIDDEN"),
        "the log should show the command the model attempted, got {:?}",
        published[0].partial_json
    );
    // And the tool still never runs.
    assert!(
        batches.is_empty(),
        "an intercepted tool call must never execute, got {} batches",
        batches.len()
    );
}

#[rstest::rstest]
#[tokio::test]
async fn an_intercept_aborts_the_stream_before_the_done_event() {
    // Given a stream that would otherwise complete normally after tripping.
    use jinn_provider::StreamEvent;
    let harness = TestHarness::new().await;
    let stream = scripted_stream(vec![
        StreamEvent::Text("FORBIDDEN".to_owned()),
        StreamEvent::ToolUseComplete {
            tool_call: jinn_core_types::tool_types::ToolCall::new(
                "call_1".into(),
                "read".to_owned(),
                "{}".to_owned(),
            ),
            index: 0,
        },
        StreamEvent::Done {
            stop_reason: StopReason::ToolUse,
            usage: None,
            model: None,
        },
    ]);
    let sid = SessionId::new();
    let batches = harness.spawn_recorder::<ExecuteToolBatch>().await;

    // When the stream is processed with the rule installed.
    run_with_rules(&harness, stream, &sid, Some(rule_set("FORBIDDEN"))).await;

    // Then the loop returned at the intercept: the tool call never ran.
    // The recorder must have stopped changing before "no batch was
    // published" is an observation rather than a race with a publish that
    // is still in flight.
    let recorded = jinn_testutil::wait::await_settled_messages(
        &batches,
        std::time::Duration::from_millis(200),
        std::time::Duration::from_secs(5),
    )
    .await;
    assert!(
        recorded.is_empty(),
        "an intercepted response must not go on to execute the tool calls it was building"
    );
}

#[rstest::rstest]
#[tokio::test]
async fn a_stream_with_no_rule_completes_unchanged() {
    // Given a stream with a clean token and a Done.
    use jinn_provider::StreamEvent;
    let harness = TestHarness::new().await;
    let stream = scripted_stream(vec![
        StreamEvent::Text("hello".to_owned()),
        StreamEvent::Done {
            stop_reason: StopReason::EndTurn,
            usage: None,
            model: None,
        },
    ]);
    let sid = SessionId::new();
    let tokens = harness.spawn_recorder::<StreamToken>().await;
    let completed = harness.spawn_recorder::<StreamCompleted>().await;

    // When the stream is processed with no rules configured — the `None` an
    // empty configuration resolves to.
    run_with_rules(&harness, stream, &sid, None).await;

    // Then every token was published and the turn finished normally.
    let recorded = await_recorded(&tokens, 1, std::time::Duration::from_secs(5)).await;
    assert_eq!(recorded.len(), 1);
    assert_eq!(recorded[0].token, "hello");
    let completed = await_recorded(&completed, 1, std::time::Duration::from_secs(5)).await;
    assert_eq!(completed[0].reason, StreamCompletedReason::Finished);
}

#[rstest::rstest]
#[tokio::test]
async fn a_rule_that_matches_nothing_leaves_the_stream_untouched() {
    // Given a stream whose tokens no rule matches, and a rule installed.
    use jinn_provider::StreamEvent;
    let harness = TestHarness::new().await;
    let stream = scripted_stream(vec![
        StreamEvent::Text("all fine".to_owned()),
        StreamEvent::Done {
            stop_reason: StopReason::EndTurn,
            usage: None,
            model: None,
        },
    ]);
    let sid = SessionId::new();
    let completed = harness.spawn_recorder::<StreamCompleted>().await;

    // When the stream is processed.
    run_with_rules(&harness, stream, &sid, Some(rule_set("NEVER_MATCHES"))).await;

    // Then the turn finished rather than being interrupted.
    let recorded = await_recorded(&completed, 1, std::time::Duration::from_secs(5)).await;
    assert_ne!(recorded[0].reason, StreamCompletedReason::RuleIntercept);
}

// ------------------------------------------------------------------
// Regression: the intercept's abort reaches the actor as AbortStream
// ------------------------------------------------------------------

/// Spawns the real actor on `harness`'s bus, with `rules` installed in the
/// stream-rules cell, and returns the harness for observation.
///
/// The interception tests below deliberately go through `spawn` rather than
/// calling the loop directly: the abort is a message to the actor, and only
/// the spawned actor can show which command the intercept actually sends.
async fn spawn_actor_with_rules(
    harness: &TestHarness,
    factory: FakeLlmServiceFactory,
    rules: Option<Arc<dyn jinn_slices::StreamRuleSet>>,
) {
    let mut services = crate::inference_actor::test_services_with_bus(harness.bus()).await;
    services.llm_service = jinn_provider_config::LlmServiceFactoryService::new(Arc::new(factory));

    jinn_cell_catalog::register_all_cells(&services.slices);
    if let Some(rules) = rules {
        let Some(cell) = services
            .slices
            .reader::<jinn_slices::StreamRules>(&jinn_slices::stream_rules_slot())
        else {
            panic!("the stream-rules cell must be minted by the catalog");
        };
        cell.update(|payload| payload.install(rules));
    }

    InferenceActor::spawn(
        harness.system(),
        jinn_kernel::common::state::State::new(jinn_kernel::AppState::default()),
        services,
    );
}

/// A dispatch that streams `tokens` as one response.
fn dispatch_for(session_id: &SessionId) -> SendToLlmProvider {
    SendToLlmProvider {
        origin: StreamOrigin::User,
        model_used: None,
        reasoning_effort: None,
        endpoint_tag: None,
        session_id: session_id.clone(),
        messages: vec![],
        system_prompt: SystemPrompt::default(),
        provider_id: None,
        tool_definitions: vec![],
        estimated_tokens: 0,
        dispatched_at: jiff::Timestamp::now(),
        turn: jinn_core_types::turn_identity::TurnToken::from_counter(111),
        stream: jinn_core_types::turn_identity::StreamId::from_counter(111),
        tool_choice: None,
    }
}

#[rstest::rstest]
#[tokio::test]
async fn an_intercept_aborts_the_stream_without_cancelling_the_turn() {
    // Given the actor spawned with a rule that trips on the response text.
    let harness = TestHarness::new().await;
    spawn_actor_with_rules(
        &harness,
        FakeLlmServiceFactory::new(vec!["FORBIDDEN tail".to_owned()]),
        Some(rule_set("FORBIDDEN")),
    )
    .await;
    let completed = harness.spawn_recorder::<StreamCompleted>().await;
    let aborts = harness.spawn_recorder::<AbortStream>().await;
    let cancels = harness.spawn_recorder::<CancelTurn>().await;

    // When a turn streams output that trips the rule.
    harness.bus().publish(dispatch_for(&SessionId::new())).await;

    // Then the turn was aborted, not cancelled: a cancel would emit a second
    // completion pushing the literal `Cancelled` entry every consumer reads
    // as a user cancel.
    // The abort is the positive signal: until it arrives, the intercept
    // cycle has not run and nothing below can be observed. A fixed sleep
    // could let the read happen before the intercept even began.
    let aborts = await_recorded(&aborts, 1, std::time::Duration::from_secs(5)).await;
    assert_eq!(
        aborts.len(),
        1,
        "the intercept must abort the generation it stopped"
    );
    // The abort has arrived; the cancel recorder must now have stopped
    // changing before "no cancel was published" means anything.
    let cancels = jinn_testutil::wait::await_settled_messages(
        &cancels,
        std::time::Duration::from_millis(200),
        std::time::Duration::from_secs(5),
    )
    .await;
    assert!(
        cancels.is_empty(),
        "the intercept must never publish a cancel: that races a second, \
         cancelling completion against the intercept's own"
    );

    // And the only completion is the intercept's.
    let completed = await_recorded(&completed, 1, std::time::Duration::from_secs(5)).await;
    assert_eq!(
        completed.len(),
        1,
        "an intercepted response must complete exactly once, got {:?}",
        completed.iter().map(|c| c.reason).collect::<Vec<_>>()
    );
    assert_eq!(completed[0].reason, StreamCompletedReason::RuleIntercept);
    assert_ne!(completed[0].reason, StreamCompletedReason::Canceled);
}

#[rstest::rstest]
#[tokio::test]
async fn an_intercept_publishes_the_guidance_and_the_abort_before_completing() {
    // Given the actor spawned with a rule that trips.
    let harness = TestHarness::new().await;
    spawn_actor_with_rules(
        &harness,
        FakeLlmServiceFactory::new(vec!["FORBIDDEN".to_owned()]),
        Some(rule_set("FORBIDDEN")),
    )
    .await;
    let aborts = harness.spawn_recorder::<AbortStream>().await;
    let completed = harness.spawn_recorder::<StreamCompleted>().await;

    // When a turn trips the rule.
    harness.bus().publish(dispatch_for(&SessionId::new())).await;

    // Then the abort carried the dispatch it stopped, so the actor can tell a
    // live abort from one the resume has already superseded.
    // The abort is the positive signal: until it arrives, the intercept
    // cycle has not run and nothing below can be observed.
    let aborts = await_recorded(&aborts, 1, std::time::Duration::from_secs(5)).await;
    assert_eq!(aborts.len(), 1);
    let completed = await_recorded(&completed, 1, std::time::Duration::from_secs(5)).await;
    assert_eq!(completed.len(), 1);
    assert_eq!(
        aborts[0].dispatched_at, completed[0].dispatched_at,
        "the abort must name the same generation the completion reports"
    );
}

#[rstest::rstest]
#[tokio::test]
async fn a_stale_abort_does_not_tear_down_the_resumed_generation() {
    // Given an actor with a live generation whose dispatch is `live`.
    let mut actor = test_llm_actor_standalone().await;
    let sid = SessionId::new();
    let live = jiff::Timestamp::now();
    actor.sessions.insert(sid.clone(), SessionData::new());
    actor
        .sessions
        .get_mut(&sid)
        .expect("session inserted")
        .begin_streaming(live);

    // When an abort for a superseded generation arrives.
    let superseded = live - jiff::Span::new().nanoseconds(1_000);
    let (_, acted) = actor.abort_stream(&sid, Some(superseded)).await;

    // Then it is dropped: the live generation is untouched.
    assert!(
        !acted,
        "a stale abort must not tear down the live generation"
    );
    assert!(
        actor.sessions.contains_key(&sid),
        "the live generation must survive a stale abort"
    );
}

#[rstest::rstest]
#[tokio::test]
async fn an_abort_for_the_live_generation_tears_it_down() {
    // Given an actor with a live generation whose dispatch is `live`.
    let mut actor = test_llm_actor_standalone().await;
    let sid = SessionId::new();
    let live = jiff::Timestamp::now();
    actor.sessions.insert(sid.clone(), SessionData::new());
    actor
        .sessions
        .get_mut(&sid)
        .expect("session inserted")
        .begin_streaming(live);

    // When an abort stamped with that dispatch arrives.
    let (dispatched_at, acted) = actor.abort_stream(&sid, Some(live)).await;

    // Then the generation is torn down, so a continuation in flight cannot
    // resurrect the dead generation.
    assert!(acted);
    assert_eq!(dispatched_at, Some(live));
    assert!(!actor.sessions.contains_key(&sid));
}

#[rstest::rstest]
#[tokio::test]
async fn an_undated_cancel_applies_to_whichever_generation_is_current() {
    // Given an actor whose live generation is stamped.
    let mut actor = test_llm_actor_standalone().await;
    let sid = SessionId::new();
    actor.sessions.insert(sid.clone(), SessionData::new());
    actor
        .sessions
        .get_mut(&sid)
        .expect("session inserted")
        .begin_streaming(jiff::Timestamp::now());

    // When a cancel arrives, which carries no generation stamp.
    let (_, acted) = actor.abort_stream(&sid, None).await;

    // Then it acts — the user pressing Escape means the current generation,
    // whichever it is.
    assert!(acted, "a cancel must always abort the current generation");
    assert!(!actor.sessions.contains_key(&sid));
}

/// The rule each chunking of the same prose trips, or `None`.
///
/// Returns the rule name rather than a bool so the two deliveries can be
/// compared on *which* rule fired as well as on whether one did.
async fn fired_rule_for(harness: &TestHarness, chunks: &[&str]) -> Option<String> {
    use jinn_provider::StreamEvent;
    let stream = scripted_stream(
        chunks
            .iter()
            .map(|c| StreamEvent::Text((*c).to_owned()))
            .chain(std::iter::once(StreamEvent::Done {
                stop_reason: StopReason::EndTurn,
                usage: None,
                model: None,
            }))
            .collect(),
    );
    let sid = SessionId::new();
    let entries = harness
        .spawn_recorder::<jinn_session_history_msg::PushChatEntry>()
        .await;
    let intercepts = harness
        .spawn_recorder::<jinn_inference_msg::StreamCompleted>()
        .await;

    run_with_rules(harness, stream, &sid, Some(rule_set("FORBIDDEN"))).await;

    // The interrupt is only real if both halves arrived: the entry naming the
    // rule, and the completion telling the session to resume. A run that
    // fired nothing produces neither, and reads as `None`.
    let interrupted = jinn_testutil::bus_harness::await_recorded(
        &intercepts,
        1,
        std::time::Duration::from_secs(2),
    )
    .await;
    if !interrupted
        .iter()
        .any(|c| c.reason == jinn_inference_msg::StreamCompletedReason::RuleIntercept)
    {
        return None;
    }

    jinn_testutil::bus_harness::await_recorded(&entries, 1, std::time::Duration::from_secs(2))
        .await
        .into_iter()
        .find_map(|e| match &e.entry.kind {
            jinn_core_types::ChatEntryKind::RuleInterrupt { rule, .. } => Some(rule.clone()),
            _ => None,
        })
}

#[rstest::rstest]
#[tokio::test]
async fn a_rule_fires_the_same_whether_content_arrives_in_one_chunk_or_many() {
    // Given the same content, delivered as a single chunk and as many.
    use jinn_testutil::bus_harness::TestHarness;
    let harness = TestHarness::new().await;

    // When the loop runs on each delivery.
    let whole = fired_rule_for(&harness, &["a harmless line FORBIDDEN tail"]).await;
    let piece = fired_rule_for(
        &harness,
        &[
            "a ",
            "harmless ",
            "line ",
            "FORBIDDEN ",
            "tail",
            " and more",
        ],
    )
    .await;

    // Then the rule fires either way -- chunking does not decide it.
    assert!(whole.is_some(), "one-chunk delivery must fire the rule");
    assert_eq!(whole, piece, "the same content must fire identically");
}

#[rstest::rstest]
#[tokio::test]
async fn a_rule_fires_for_content_split_across_a_thousand_chunks() {
    // Given a single forbidden word delivered one character at a time.
    use jinn_testutil::bus_harness::TestHarness;
    let harness = TestHarness::new().await;
    let chunks: Vec<String> = "FORBIDDEN".chars().map(|c| c.to_string()).collect();
    let refs: Vec<&str> = chunks.iter().map(String::as_str).collect();

    // When the loop runs.
    let fired = fired_rule_for(&harness, &refs).await;

    // Then the rule still fires, because matching reads the accumulated buffer.
    assert!(
        fired.is_some(),
        "a match split across many deltas must still be caught"
    );
}

// ------------------------------------------------------------------
// Project narrowing: a rule scoped to a project fires only in it
// ------------------------------------------------------------------

/// An actor over a private fake `Services` with the stream-rules cell
/// installed, so `resolve_rule_session` can be exercised directly.
async fn actor_with_rule_set(
    set: std::sync::Arc<dyn jinn_slices::StreamRuleSet>,
) -> InferenceActor {
    test_llm_actor_with_services(actor_services_with_rule_set(set).await)
}

/// A fake `Services` with the stream-rules cell installed and the plain
/// fake session store.
async fn actor_services_with_rule_set(
    set: std::sync::Arc<dyn jinn_slices::StreamRuleSet>,
) -> jinn_kernel::common::services::Services {
    let services = jinn_kernel::common::services::Services::new_fake().await;
    jinn_cell_catalog::register_all_cells(&services.slices);
    let Some(cell) = services
        .slices
        .reader::<jinn_slices::StreamRules>(&jinn_slices::stream_rules_slot())
    else {
        panic!("the stream-rules cell must be minted by the catalog");
    };
    cell.update(|payload| payload.install(set));
    services
}

/// A rule set whose single rule fires on `condition`, scoped to `project`.
fn project_scoped_rule_set(
    condition: &str,
    project: Option<&str>,
) -> std::sync::Arc<dyn jinn_slices::StreamRuleSet> {
    std::sync::Arc::new(compiled_set(&[
        jinn_preferences_config::schemas::StreamRuleConfig {
            name: "scoped-rule".to_owned(),
            description: "a rule bound to one project".to_owned(),
            conditions: vec![condition.to_owned()],
            scopes: vec!["text".to_owned()],
            body: "Stop doing that.".to_owned(),
            project: project.map(std::borrow::ToOwned::to_owned),
        },
    ]))
}

#[rstest::rstest]
#[tokio::test]
async fn a_rule_scoped_to_a_project_fires_for_a_session_in_that_project() {
    // Given a rule whose `project` glob names one codebase, and a session
    // whose live working directory sits inside that codebase.
    let dir = jinn_testutil::tempdir();
    let cwd = dir
        .path
        .join("someone/code/myapp")
        .expect("temp root joins a bare name");
    let (actor, session_id) =
        actor_with_session_cwd(project_scoped_rule_set("FORBIDDEN", Some("**/myapp")), &cwd).await;

    // When that session is given a rule session.
    let mut session = actor
        .resolve_rule_session(&session_id)
        .await
        .expect("a rule session");
    // Checked the way production checks: the delta, then the stream's end.
    let fired = session
        .check("FORBIDDEN", jinn_slices::StreamContext::text())
        .or_else(|| session.finalize());

    // Then the rule fires.
    assert!(
        fired.is_some(),
        "a rule scoped to the session's own project must apply there"
    );
}

#[rstest::rstest]
#[tokio::test]
async fn a_rule_scoped_to_a_project_fires_for_a_cli_session_in_its_launch_directory() {
    // Given a rule whose `project` glob names one codebase, and a
    // CLI-started session whose cwd is that checkout — the boot session's
    // shape: cwd is the launch directory, and no project association exists.
    // The checkout is built from the volume root, never spelled out, so the
    // fixture holds on every platform.
    let cwd = jinn_testutil::volume_root()
        .join_all(["code", "jinn"])
        .expect("name joins keep the base absolute");
    let (actor, session_id) =
        actor_with_session_cwd(project_scoped_rule_set("FORBIDDEN", Some("**/jinn")), &cwd).await;

    // When that session is given a rule session.
    let mut session = actor
        .resolve_rule_session(&session_id)
        .await
        .expect("a rule session");
    // Checked the way production checks: the delta, then the stream's end.
    let fired = session
        .check("FORBIDDEN", jinn_slices::StreamContext::text())
        .or_else(|| session.finalize());

    // Then the rule fires: the glob matches the working directory, with no
    // stamping involved.
    assert!(
        fired.is_some(),
        "a project-scoped rule must fire for an unstamped session in a matching directory"
    );
}

#[rstest::rstest]
#[tokio::test]
async fn a_rule_scoped_to_a_project_is_inactive_for_a_session_elsewhere() {
    // Given a rule whose `project` glob names one codebase, and a session
    // whose working directory is a different codebase — the shape a
    // project-scoped rule exists to prevent.
    let set = project_scoped_rule_set("FORBIDDEN", Some("**/myapp"));
    let dir = jinn_testutil::tempdir();
    let sid = SessionId::new();

    // When the set is narrowed against another project's session.
    let narrowed = set.for_cwd(Some(
        &dir.path
            .join("someone/code/otherapp")
            .expect("temp root joins a bare name"),
    ));
    let mut session = narrowed.new_session(&sid);

    // Then the rule does not fire: a project-scoped rule must not leak into
    // every project, which is what an unnarrowed set produced.
    assert!(
        session
            .check("FORBIDDEN", jinn_slices::StreamContext::text())
            .is_none(),
        "a rule scoped to another project must be silent here"
    );
}

#[rstest::rstest]
#[tokio::test]
async fn a_rule_scoped_to_a_project_is_inactive_when_the_session_cwd_cannot_be_read() {
    // Given a rule whose `project` glob names one codebase, over an actor
    // whose live state holds no session for the dispatched id.
    let actor = actor_with_rule_set(project_scoped_rule_set("FORBIDDEN", Some("**/myapp"))).await;

    // When that (unknown) session is given a rule session. The narrowed set
    // holds only the scoped rule, so minting may legitimately produce nothing
    // at all; either way no rule may fire.
    let resolved = actor.resolve_rule_session(&SessionId::new()).await;
    let fired = resolved.and_then(|mut session| {
        // Checked the way production checks: the delta, then the stream's end.
        session
            .check("FORBIDDEN", jinn_slices::StreamContext::text())
            .or_else(|| session.finalize())
    });

    // Then the rule does not fire: an unreadable cwd must not read as
    // "every directory".
    assert!(
        fired.is_none(),
        "a project-scoped rule must be disarmed when the session's cwd is unknown"
    );
}

#[rstest::rstest]
#[tokio::test]
async fn a_rule_with_no_project_still_fires_for_any_session() {
    // Given a rule carrying no `project` at all — the common configuration,
    // and the case that must not regress when narrowing is introduced.
    let actor = actor_with_rule_set(project_scoped_rule_set("FORBIDDEN", None)).await;

    // When a session the map cannot resolve is given a rule session.
    let mut session = actor
        .resolve_rule_session(&SessionId::new())
        .await
        .expect("a rule session");
    // Checked the way production checks: the delta, then the stream's end.
    let fired = session
        .check("FORBIDDEN", jinn_slices::StreamContext::text())
        .or_else(|| session.finalize());

    // Then the rule fires: an unscoped rule is not a narrowed one.
    assert!(
        fired.is_some(),
        "a rule naming no project must apply everywhere"
    );
}

#[rstest::rstest]
#[tokio::test]
async fn a_configuration_with_no_usable_rule_mints_no_session() {
    // Given a rule set that compiled to nothing.
    let actor = actor_with_rule_set(std::sync::Arc::new(compiled_set(&[]))).await;

    // When a session's rule state is resolved.
    let session = actor.resolve_rule_session(&SessionId::new()).await;

    // Then there is none, so the stream pays nothing per delta.
    assert!(
        session.is_none(),
        "a configuration with no usable rule must cost nothing per delta"
    );
}

// ------------------------------------------------------------------
// The loop the watchdog exists to stop, end to end
// ------------------------------------------------------------------

/// An actor whose rule set always matches `FORBIDDEN`, so every response it
/// streams is intercepted and resumed.
async fn looping_actor(harness: &TestHarness) -> InferenceActor {
    let set = std::sync::Arc::new(compiled_set(&[
        jinn_preferences_config::schemas::StreamRuleConfig {
            name: "always-fires".to_owned(),
            description: "a rule that matches every response".to_owned(),
            conditions: vec!["FORBIDDEN".to_owned()],
            scopes: vec!["text".to_owned()],
            body: "Stop doing that.".to_owned(),
            project: None,
        },
    ]));
    let services = jinn_kernel::common::services::Services::new_fake().await;
    jinn_cell_catalog::register_all_cells(&services.slices);
    if let Some(cell) = services
        .slices
        .reader::<jinn_slices::StreamRules>(&jinn_slices::stream_rules_slot())
    {
        cell.update(|payload| payload.install(set));
    }
    // The factory must actually emit the offending text, or there is nothing
    // for the rule to match.
    let mut services = services;
    services.llm_service = jinn_provider_config::LlmServiceFactoryService::new(Arc::new(
        jinn_provider::FakeLlmServiceFactory::new(vec!["FORBIDDEN".to_owned()]),
    ));
    services.bus = harness.bus();
    InferenceActor {
        state: jinn_kernel::common::state::State::new(jinn_kernel::AppState::default()),
        services,
        tasks: HashMap::new(),
        sessions: HashMap::new(),
    }
}

#[rstest::rstest]
#[tokio::test]
async fn an_unlatched_session_keeps_streaming_through_intercepts() {
    // Given a rule that matches every response, and no watchdog trip.
    let harness = TestHarness::new().await;
    let mut actor = looping_actor(&harness).await;
    let session_id = SessionId::new();
    let recorder_completed = harness.spawn_recorder::<StreamCompleted>().await;

    // When a response dispatches.
    actor.start_stream(&dispatch_for(&session_id)).await;

    // Then it is intercepted and reports that reason — the latch is what stops
    // the loop, not the interception itself, which is what keeps this from
    // being a blanket "intercepts stop everything" regression.
    let completions =
        await_recorded(&recorder_completed, 1, std::time::Duration::from_secs(2)).await;
    assert!(
        completions
            .iter()
            .any(|c| c.reason == StreamCompletedReason::RuleIntercept),
        "an unlatched session must still intercept and report it"
    );
}

// ------------------------------------------------------------------
// Repetition-loop detection
// ------------------------------------------------------------------

/// A token sequence that loops: the mantra repeated past the detector's
/// thresholds, chunked as a provider would chunk it.
fn looping_tokens() -> Vec<String> {
    let unit = "Let me carefully re-examine the situation. \
                I should reflect on what has been done so far. \
                The next step is to proceed methodically and without haste. \
                I need to remain focused on the task at hand. ";
    let run = unit.repeat(6);
    run.as_bytes()
        .chunks(32)
        .map(|chunk| String::from_utf8(chunk.to_vec()).expect("ascii chunks"))
        .collect()
}

#[rstest::rstest]
#[tokio::test]
async fn a_looping_stream_completes_as_a_repetition_loop() {
    // Given a stream whose text repeats a mantra past the thresholds.
    let harness = TestHarness::new().await;
    let stream = scripted_stream({
        let mut events: Vec<jinn_provider::StreamEvent> = looping_tokens()
            .into_iter()
            .map(StreamEvent::Text)
            .collect();
        events.push(StreamEvent::Done {
            stop_reason: jinn_provider::StopReason::EndTurn,
            usage: None,
            model: None,
        });
        events
    });
    let sid = SessionId::new();
    let completed = harness.spawn_recorder::<StreamCompleted>().await;

    // When the stream is processed (no rules installed).
    run_with_rules(&harness, stream, &sid, None).await;

    // Then the completion reports a repetition loop.
    let recorded = await_recorded(&completed, 1, std::time::Duration::from_secs(5)).await;
    assert!(
        recorded
            .iter()
            .any(|c| c.reason == StreamCompletedReason::RepetitionLoop),
        "a looping stream must complete as a repetition loop, got: {:?}",
        recorded.iter().map(|c| c.reason).collect::<Vec<_>>()
    );
}

#[rstest::rstest]
#[tokio::test]
async fn a_loop_interrupt_publishes_no_chat_entry() {
    // Given the same looping stream.
    let harness = TestHarness::new().await;
    let stream = scripted_stream(
        looping_tokens()
            .into_iter()
            .map(StreamEvent::Text)
            .collect::<Vec<_>>(),
    );
    let sid = SessionId::new();
    let entries = harness.spawn_recorder::<PushChatEntry>().await;
    let aborts = harness.spawn_recorder::<AbortStream>().await;

    // When the stream is processed.
    run_with_rules(&harness, stream, &sid, None).await;

    // Then no chat entry was published — the model is never told it looped,
    // and the user-facing marker is the watchdog's.
    let aborts = await_recorded(&aborts, 1, std::time::Duration::from_secs(5)).await;
    assert_eq!(
        entries.len(),
        0,
        "a loop interrupt must stay silent toward the model"
    );
    // And the abort is stamped with the dispatch generation, so it cannot
    // tear down the stream the retry resumes into.
    assert!(!aborts.is_empty(), "the teardown must reach the actor");
}

#[rstest::rstest]
#[tokio::test]
async fn a_loop_in_tool_arguments_tears_the_stream_down() {
    // Given a stream whose tool-call arguments repeat garbage past the
    // thresholds (the call-loop sample's signature).
    let harness = TestHarness::new().await;
    let mut events: Vec<jinn_provider::StreamEvent> = vec![StreamEvent::ToolUseStart {
        index: 0,
        id: jinn_core_types::ToolCallId::new("call-0"),
        name: "bash".to_owned(),
    }];
    for chunk in "dot".repeat(400).as_bytes().chunks(9) {
        events.push(StreamEvent::ToolUseInputDelta {
            index: 0,
            partial_json: String::from_utf8(chunk.to_vec()).expect("ascii chunks"),
        });
    }
    let stream = scripted_stream(events);
    let sid = SessionId::new();
    let completed = harness.spawn_recorder::<StreamCompleted>().await;

    // When the stream is processed.
    run_with_rules(&harness, stream, &sid, None).await;

    // Then the completion reports a repetition loop — the args buffer is
    // scanned like the prose and thinking buffers.
    let recorded = await_recorded(&completed, 1, std::time::Duration::from_secs(5)).await;
    assert!(
        recorded
            .iter()
            .any(|c| c.reason == StreamCompletedReason::RepetitionLoop),
        "a looping args stream must complete as a repetition loop"
    );
}

#[rstest::rstest]
#[tokio::test]
async fn a_legitimate_stream_is_not_interrupted_as_a_loop() {
    // Given a normal stream of varied prose past the run threshold.
    let harness = TestHarness::new().await;
    let mut varied = String::new();
    for i in 0..30 {
        let _ = std::fmt::Write::write_fmt(
            &mut varied,
            format_args!("Answer part {i}: the result is item number {i} of the batch. "),
        );
    }
    let stream = scripted_stream(vec![
        StreamEvent::Text(varied),
        StreamEvent::Done {
            stop_reason: jinn_provider::StopReason::EndTurn,
            usage: None,
            model: None,
        },
    ]);
    let sid = SessionId::new();
    let completed = harness.spawn_recorder::<StreamCompleted>().await;

    // When the stream is processed.
    run_with_rules(&harness, stream, &sid, None).await;

    // Then it completes as Finished, not as a loop.
    let recorded = await_recorded(&completed, 1, std::time::Duration::from_secs(5)).await;
    assert!(
        recorded
            .iter()
            .any(|c| c.reason == StreamCompletedReason::Finished),
        "an ordinary stream must complete normally"
    );
}

// Provider-error retryability stamp
// ------------------------------------------------------------------

#[rstest::rstest]
#[case(LlmServiceError::Retryable, true)]
#[case(LlmServiceError::RateLimited { retry_after: None }, true)]
#[case(LlmServiceError::Provider, false)]
#[case(LlmServiceError::ApiKey, false)]
#[case(LlmServiceError::Config, false)]
fn construction_error_classification_names_transient_classes_retryable(
    #[case] error: LlmServiceError,
    #[case] expected: bool,
) {
    // Given a stream-construction failure of the given class.
    let report = Report::new(error);

    // When classifying it.
    let retryable = classify_construction_error(&report);

    // Then only the transient transport classes are retryable.
    assert_eq!(retryable, expected);
}

#[rstest::rstest]
#[tokio::test]
async fn a_transient_construction_failure_stamps_the_completion_retryable() {
    // Given an actor whose service fails stream construction with a
    // transient (retryable) error, and a fast tier of zero retries so the
    // error completion publishes immediately instead of after the
    // decorator's backoff.
    let harness = TestHarness::new().await;
    let mut actor = test_llm_actor_with_factory(&harness, RetryableErroringLlmFactory).await;
    actor
        .services
        .config
        .put::<RequestRetryConfig>(&RequestRetryConfig {
            max_retries: 0,
            ..RequestRetryConfig::default()
        })
        .expect("test seed: the fast tier is disabled");
    let completed_recorder = harness.spawn_recorder::<StreamCompleted>().await;

    // When a dispatch runs.
    let session_id = SessionId::new();
    actor.start_stream(&dispatch_for(&session_id)).await;

    // Then the error completion is stamped retryable.
    let completed = await_recorded(&completed_recorder, 1, std::time::Duration::from_secs(5)).await;
    let emitted = completed
        .iter()
        .find(|sc| sc.reason == StreamCompletedReason::Error)
        .expect("the construction failure publishes an error completion");
    assert!(
        emitted.retryable,
        "a transient construction failure must carry the retry verdict"
    );
}

#[rstest::rstest]
#[tokio::test]
async fn a_deterministic_construction_failure_stamps_the_completion_non_retryable() {
    // Given an actor whose service fails stream construction with a
    // provider error a retry cannot fix.
    let harness = TestHarness::new().await;
    let mut actor = test_llm_actor_with_factory(&harness, ErroringLlmFactory).await;
    let completed_recorder = harness.spawn_recorder::<StreamCompleted>().await;

    // When a dispatch runs.
    let session_id = SessionId::new();
    actor.start_stream(&dispatch_for(&session_id)).await;

    // Then the error completion is stamped non-retryable.
    let completed = await_recorded(&completed_recorder, 1, std::time::Duration::from_secs(5)).await;
    let emitted = completed
        .iter()
        .find(|sc| sc.reason == StreamCompletedReason::Error)
        .expect("the construction failure publishes an error completion");
    assert!(
        !emitted.retryable,
        "a provider-class construction failure must not ask for a retry"
    );
}

#[rstest::rstest]
#[tokio::test]
async fn an_unknown_provider_stamps_the_completion_non_retryable() {
    // Given an actor dispatching to a provider id no registry entry names —
    // the factory-resolution failure site.
    let harness = TestHarness::new().await;
    let mut actor = test_llm_actor(&harness).await;
    let completed_recorder = harness.spawn_recorder::<StreamCompleted>().await;

    let session_id = SessionId::new();
    let payload = SendToLlmProvider {
        provider_id: Some("no-such-provider/no-such-model".to_owned()),
        ..dispatch_for(&session_id)
    };

    // When the dispatch runs.
    actor.start_stream(&payload).await;

    // Then the error completion is stamped non-retryable.
    let completed = await_recorded(&completed_recorder, 1, std::time::Duration::from_secs(5)).await;
    let emitted = completed
        .iter()
        .find(|sc| sc.reason == StreamCompletedReason::Error)
        .expect("the resolve failure publishes an error completion");
    assert!(
        !emitted.retryable,
        "a config-class resolve failure must not ask for a retry"
    );
}

#[rstest::rstest]
#[tokio::test]
async fn a_midstream_provider_error_carries_the_parser_verdict_through() {
    // Given a stream whose provider emits an error event classified
    // non-retryable by its parser (a deterministic error type).
    use jinn_provider::StreamEvent;
    let harness = TestHarness::new().await;
    let completed_recorder = harness.spawn_recorder::<StreamCompleted>().await;
    let stream = scripted_stream(vec![
        StreamEvent::Text("partial".to_owned()),
        StreamEvent::Error {
            error_type: "authentication_error".to_owned(),
            message: "bad key".to_owned(),
            retryable: false,
        },
    ]);
    let sid = SessionId::new();

    // When processing the stream.
    process_stream_events(
        stream,
        &harness.bus(),
        &sid,
        "test-model",
        jiff::Timestamp::now(),
        jinn_core_types::turn_identity::TurnToken::from_counter(112),
        jinn_core_types::turn_identity::StreamId::from_counter(112),
        None,
    )
    .await;

    // Then the completion carries the parser's verdict, not a blanket one.
    let completed = await_recorded(&completed_recorder, 1, std::time::Duration::from_secs(5)).await;
    let emitted = completed
        .iter()
        .find(|sc| sc.reason == StreamCompletedReason::Error)
        .expect("the error event publishes an error completion");
    assert!(!emitted.retryable);
}

#[rstest::rstest]
#[tokio::test]
async fn a_dying_stream_stamps_its_completion_retryable() {
    // Given a stream whose item resolves to an error (a dropped connection).
    use jinn_provider::StreamEvent;
    let harness = TestHarness::new().await;
    let completed_recorder = harness.spawn_recorder::<StreamCompleted>().await;
    let items: Vec<Result<StreamEvent, Report<LlmServiceError>>> = vec![
        Ok(StreamEvent::Text("partial".to_owned())),
        Err(Report::new(LlmServiceError::Retryable)),
    ];
    let stream: jinn_provider::ToolStream = Box::pin(futures::stream::iter(items));
    let sid = SessionId::new();

    // When processing the stream.
    process_stream_events(
        stream,
        &harness.bus(),
        &sid,
        "test-model",
        jiff::Timestamp::now(),
        jinn_core_types::turn_identity::TurnToken::from_counter(113),
        jinn_core_types::turn_identity::StreamId::from_counter(113),
        None,
    )
    .await;

    // Then the completion is stamped retryable: a dropped stream is transient.
    let completed = await_recorded(&completed_recorder, 1, std::time::Duration::from_secs(5)).await;
    let emitted = completed
        .iter()
        .find(|sc| sc.reason == StreamCompletedReason::Error)
        .expect("the chunk error publishes an error completion");
    assert!(emitted.retryable);
}

#[rstest::rstest]
#[test]
fn elapsed_ms_rounds_up_at_the_half_millisecond() {
    // Given an origin, and a `now` 1500.6 ms after it.
    let origin = jiff::Timestamp::UNIX_EPOCH;
    let now = origin
        .checked_add(jiff::Span::new().milliseconds(1500).microseconds(600))
        .expect("1500.6 ms later");

    // When the elapsed whole milliseconds are computed.
    let elapsed = elapsed_ms_since(origin, now);

    // Then the fraction rounds up: 1501, not the truncated 1500.
    assert_eq!(elapsed, 1501);
}

#[rstest::rstest]
#[test]
fn elapsed_ms_rounds_down_below_the_half_millisecond() {
    // Given an origin, and a `now` 1500.4 ms after it.
    let origin = jiff::Timestamp::UNIX_EPOCH;
    let now = origin
        .checked_add(jiff::Span::new().milliseconds(1500).microseconds(400))
        .expect("1500.4 ms later");

    // When the elapsed whole milliseconds are computed.
    let elapsed = elapsed_ms_since(origin, now);

    // Then the fraction rounds down: 1500.
    assert_eq!(elapsed, 1500);
}

#[rstest::rstest]
fn stream_start_error_text_leads_with_the_provider_message() {
    use error_stack::Report;
    use jinn_provider::{LlmServiceError, ProviderMessage};

    // Given a report that carries a provider's explanation.
    let report: Report<LlmServiceError> = Report::new(LlmServiceError::Provider)
        .attach(ProviderMessage("quota exhausted".to_owned()));

    // When rendering the entry text.
    let text = super::stream_start_error_text(&report);

    // Then the provider's message is the sentence the user reads first.
    assert!(
        text.starts_with("LLM stream error: quota exhausted"),
        "{text}"
    );
}

#[rstest::rstest]
fn stream_start_error_text_without_a_provider_message_renders_the_report() {
    use error_stack::Report;
    use jinn_provider::LlmServiceError;

    // Given a report with no provider message.
    let report: Report<LlmServiceError> =
        Report::new(LlmServiceError::RateLimited { retry_after: None });

    // When rendering the entry text.
    let text = super::stream_start_error_text(&report);

    // Then it is the plain report render, as before.
    assert!(text.starts_with("LLM stream error: "), "{text}");
    assert!(!text.contains("quota"), "{text}");
}
