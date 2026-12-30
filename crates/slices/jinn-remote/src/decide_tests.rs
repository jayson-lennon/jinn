//! `POST /decide`'s handler: model resolution, the one wire, and the
//! refusals — driven through `handle_decide` against a mock OpenRouter host.

#![allow(
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "test code"
)]

use std::collections::BTreeMap;

use jinn_config::testutil::config_layer;
use jinn_core_types::QuestionMap;
use jinn_core_types::decision::{DecisionAnswer, DecisionQuestion};
use jinn_kernel::AppState;
use jinn_kernel::Services;
use jinn_kernel::State;
use jinn_preferences_config::app_state_file::AppStateFile;
use jinn_provider_config::ProviderEntry;
use jinn_provider_config::ProviderRegistry;
use jinn_provider_config::ProviderRegistryService;
use jinn_provider_config::ProvidersConfig;
use jinn_slices::bus::BusService;
use serde_json::json;

use jinn_core_types::ChatEntryKind;
use jinn_core_types::chat_entry::ChatEntry;
use jinn_session_msg::SessionOrigin;
use jinn_session_state::ChatSessionState;

use crate::decide::{DecideError, DecideRequest, RemoteDecisionHandle, handle_decide, status};
use crate::run::RunCtx;
use crate::run_tests::personas_cell;

/// The one decision model the registry knows, on the OpenRouter provider —
/// the registry's `{table}/{slug}` form, as the picker stores it.
const MODEL: &str = "openrouter/typesafe/jev-1.14";
/// The same model as OpenRouter names it: the slug without jinn's table
/// prefix. This is the only string the wire may carry.
const SLUG: &str = "typesafe/jev-1.14";
/// The env var the OpenRouter entry reads its key from.
const KEY_ENV: &str = "TEST_OPENROUTER_KEY";

/// A documented-shape reply carrying one `noul` answer.
const REPLY: &str = r#"{"answers":{"is_bug":{"type":"noul","noul":0.96,"confidence":0.9}},"model":"typesafe/jev-1.14"}"#;

fn noul(instructions: &str) -> DecisionQuestion {
    DecisionQuestion::Noul {
        instructions: instructions.to_owned(),
        criteria: None,
    }
}

fn request(model: Option<&str>) -> DecideRequest {
    DecideRequest {
        model: model.map(ToOwned::to_owned),
        state: serde_json::json!({ "ticket": "checkout shows a blank screen" }),
        questions: QuestionMap::from(
            [("is_bug".to_owned(), noul("Is this a bug report?"))]
                .into_iter()
                .collect::<BTreeMap<String, DecisionQuestion>>(),
        ),
    }
}

fn providers_config(providers: &[(&str, ProviderEntry)]) -> ProvidersConfig {
    ProvidersConfig {
        providers: providers
            .iter()
            .map(|(name, entry)| ((*name).to_owned(), entry.clone()))
            .collect(),
        aliases: vec![],
        default_provider: None,
        endpoint_defaults: vec![],
    }
}

/// An OpenRouter provider entry whose base URL points at the mock host and
/// whose key is read from `KEY_ENV`.
fn openrouter_entry(base_url: &str) -> ProviderEntry {
    ProviderEntry {
        backend: "openrouter".to_owned(),
        models: vec!["typesafe/jev-1.14".to_owned()],
        base_url: Some(format!("{base_url}/api/v1/")),
        api_key_env: Some(KEY_ENV.to_owned()),
        account: None,
        requires_key: true,
        extra_body: None,
        context_length: None,
        model_info: Vec::new(),
    }
}

/// A `RunCtx` over a fake services container whose registry is `config`,
/// with `KEY_ENV` resolved, and no picked model.
async fn ctx_with(config: ProvidersConfig) -> RunCtx {
    let (bus, _audit) = BusService::new_recording();
    let mut services = Services::new_fake_with_bus(bus.clone()).await;
    services.provider_registry = ProviderRegistryService::new(
        ProviderRegistry::from_config(config).expect("registry builds"),
    );
    services
        .api_keys
        .insert(KEY_ENV.to_owned(), "test-key".to_owned());
    RunCtx::new(
        State::new(AppState::default()),
        config_layer(""),
        services,
        personas_cell(),
        bus,
    )
}

/// A `RunCtx` whose registry knows `MODEL` on OpenRouter at `base_url`.
async fn ctx_at(base_url: &str) -> RunCtx {
    ctx_with(providers_config(&[(
        "openrouter",
        openrouter_entry(base_url),
    )]))
    .await
}

/// The production handle over a context's services and HTTP client — the
/// one `activate` sets on `Services.decision`.
fn handle(ctx: &RunCtx) -> std::sync::Arc<RemoteDecisionHandle> {
    RemoteDecisionHandle::new(
        ctx.services.clone(),
        reqwest::Client::new(),
        ctx.state.clone(),
        ctx.bus.clone(),
    )
}

/// Picks `MODEL` in the context's live app state, the way the picker's
/// `UpdateAppState` would.
fn pick_model(ctx: &RunCtx, model: &str) {
    ctx.state.with_frontend_app_state(|ops| {
        ops.set(AppStateFile {
            decision_model: Some(model.to_owned()),
            ..AppStateFile::default()
        });
    });
}

/// The mock's reply for a 200 that answers the one question.
async fn answering_server(body: &str) -> mockito::ServerGuard {
    let mut server = mockito::Server::new_async().await;
    server
        .mock("POST", "/api/alpha/decisions")
        .with_status(200)
        .with_body(body)
        .create_async()
        .await;
    server
}

#[rstest::rstest]
#[tokio::test]
async fn a_request_naming_a_model_is_served_by_that_model() {
    // Given a mock host that records the body it is sent — accepting only
    // the bare slug, never the registry's prefixed id — and a picked model
    // that is NOT the one the request names.
    let mut server = mockito::Server::new_async().await;
    let mock = server
        .mock("POST", "/api/alpha/decisions")
        .match_header("authorization", "Bearer test-key")
        .match_body(mockito::Matcher::PartialJson(
            serde_json::json!({ "model": SLUG }),
        ))
        .with_status(200)
        .with_body(REPLY)
        .create_async()
        .await;
    let ctx = ctx_at(&server.url()).await;
    pick_model(&ctx, "openrouter/something-else");

    // When handling a request that names MODEL.
    let reply = handle_decide(
        handle(&ctx).as_ref(),
        &ctx.state,
        &request(Some(MODEL)),
        None,
    )
    .await
    .expect("a reply");

    // Then the request named MODEL with the provider's key, and the answer
    // came back keyed by the question.
    mock.assert_async().await;
    assert!(matches!(
        reply.answers["is_bug"],
        DecisionAnswer::Noul { .. }
    ));
}

#[rstest::rstest]
#[tokio::test]
async fn a_request_naming_no_model_uses_the_picked_one() {
    // Given a mock host that accepts only the bare slug, and MODEL picked.
    let mut server = mockito::Server::new_async().await;
    let mock = server
        .mock("POST", "/api/alpha/decisions")
        .match_body(mockito::Matcher::PartialJson(
            serde_json::json!({ "model": SLUG }),
        ))
        .with_status(200)
        .with_body(REPLY)
        .create_async()
        .await;
    let ctx = ctx_at(&server.url()).await;
    pick_model(&ctx, MODEL);

    // When handling a request that names no model.
    let reply = handle_decide(handle(&ctx).as_ref(), &ctx.state, &request(None), None)
        .await
        .expect("a reply");

    // Then the picked model was the one sent.
    mock.assert_async().await;
    assert!(matches!(
        reply.answers["is_bug"],
        DecisionAnswer::Noul { .. }
    ));
}

#[rstest::rstest]
#[tokio::test]
async fn a_request_naming_no_model_uses_the_calling_sessions_override_over_the_seed() {
    // Given a host that serves two decision models, a seed on the first, and
    // a caller session overriding to the second.
    let mut server = mockito::Server::new_async().await;
    let seed_mock = server
        .mock("POST", "/api/alpha/decisions")
        .match_body(mockito::Matcher::PartialJson(
            serde_json::json!({ "model": SLUG }),
        ))
        .with_status(200)
        .with_body(REPLY)
        .expect(0)
        .create_async()
        .await;
    let override_mock = server
        .mock("POST", "/api/alpha/decisions")
        .match_body(mockito::Matcher::PartialJson(
            serde_json::json!({ "model": "typesafe/other-1" }),
        ))
        .with_status(200)
        .with_body(REPLY)
        .create_async()
        .await;
    let mut config = providers_config(&[("openrouter", openrouter_entry(&server.url()))]);
    config
        .providers
        .get_mut("openrouter")
        .expect("the openrouter entry")
        .models
        .push("typesafe/other-1".to_owned());
    let ctx = ctx_with(config).await;
    pick_model(&ctx, MODEL);
    let caller = seed_caller(&ctx);
    ctx.state.with_session(|view| {
        let session = view.session.map().get_mut(&caller).expect("the caller");
        session.set_decision_model_override(Some("openrouter/typesafe/other-1".to_owned()));
    });

    // When handling a request that names no model, from that caller.
    let reply = handle_decide(
        handle(&ctx).as_ref(),
        &ctx.state,
        &request(None),
        Some(caller),
    )
    .await
    .expect("a reply");

    // Then the override's model was the one sent, and the seed's was not.
    override_mock.assert_async().await;
    seed_mock.assert_async().await;
    assert!(matches!(
        reply.answers["is_bug"],
        DecisionAnswer::Noul { .. }
    ));
}

#[rstest::rstest]
#[tokio::test]
async fn a_request_with_no_caller_uses_the_seed() {
    // Given a seed model and a request with no caller session.
    let mut server = mockito::Server::new_async().await;
    let mock = server
        .mock("POST", "/api/alpha/decisions")
        .match_body(mockito::Matcher::PartialJson(
            serde_json::json!({ "model": SLUG }),
        ))
        .with_status(200)
        .with_body(REPLY)
        .create_async()
        .await;
    let ctx = ctx_at(&server.url()).await;
    pick_model(&ctx, MODEL);

    // When handling a request that names no model, from no caller.
    let reply = handle_decide(handle(&ctx).as_ref(), &ctx.state, &request(None), None)
        .await
        .expect("a reply");

    // Then the seed was the one sent.
    mock.assert_async().await;
    assert!(matches!(
        reply.answers["is_bug"],
        DecisionAnswer::Noul { .. }
    ));
}

#[rstest::rstest]
#[tokio::test]
async fn a_request_naming_no_model_with_none_picked_is_refused_naming_the_picker() {
    // Given a context with no model picked.
    let ctx = ctx_at("http://unused.invalid").await;

    // When handling a request that names no model.
    let report = handle_decide(handle(&ctx).as_ref(), &ctx.state, &request(None), None)
        .await
        .expect_err("no model anywhere refuses");

    // Then the refusal's sentence names the <leader>sd picker.
    assert!(matches!(report.current_context(), DecideError::NoModel));
    assert!(jinn_kernel::common::decision_resolution::sentence(&report).contains("<leader>sd"));
}

#[rstest::rstest]
#[tokio::test]
async fn a_request_naming_an_unknown_model_is_refused() {
    // Given a context whose registry knows only MODEL.
    let ctx = ctx_at("http://unused.invalid").await;

    // When handling a request naming a model the registry does not have.
    let report = handle_decide(
        handle(&ctx).as_ref(),
        &ctx.state,
        &request(Some("nowhere/nothing")),
        None,
    )
    .await
    .expect_err("an unknown model refuses");

    // Then it is refused as unknown.
    assert!(matches!(
        report.current_context(),
        DecideError::UnknownModel(_)
    ));
}

#[rstest::rstest]
#[tokio::test]
async fn a_request_naming_a_model_off_openrouter_is_refused() {
    // Given a context whose only provider is Ollama.
    let ollama = ProviderEntry {
        backend: "openai-compat".to_owned(),
        models: vec!["llama3".to_owned()],
        base_url: Some("http://localhost:11434/v1".to_owned()),
        api_key_env: None,
        account: None,
        requires_key: false,
        extra_body: None,
        context_length: None,
        model_info: Vec::new(),
    };
    let ctx = ctx_with(providers_config(&[("ollama", ollama)])).await;

    // When handling a request naming the Ollama model.
    let report = handle_decide(
        handle(&ctx).as_ref(),
        &ctx.state,
        &request(Some("ollama/llama3")),
        None,
    )
    .await
    .expect_err("an off-OpenRouter model refuses");

    // Then it is refused as off OpenRouter.
    assert!(matches!(
        report.current_context(),
        DecideError::NotOpenRouter(_)
    ));
}

#[rstest::rstest]
#[tokio::test]
async fn a_decide_leaves_a_node_under_no_caller() {
    // Given a mock host, a context, and no caller.
    let server = answering_server(REPLY).await;
    let ctx = ctx_at(&server.url()).await;
    let before = ctx.state.read().session.iter().count();

    // When handling a request.
    let _ = handle_decide(
        handle(&ctx).as_ref(),
        &ctx.state,
        &request(Some(MODEL)),
        None,
    )
    .await
    .expect("a reply");

    // Then exactly one session was added — the call's node — and it is
    // top-level: no parent.
    assert_eq!(ctx.state.read().session.iter().count(), before + 1);
    let node = decision_node(&ctx.state);
    assert_eq!(node.parent, None);
}

#[rstest::rstest]
#[tokio::test]
async fn a_failed_upstream_maps_to_a_gateway_error() {
    // Given a mock host answering 500.
    let mut server = mockito::Server::new_async().await;
    server
        .mock("POST", "/api/alpha/decisions")
        .with_status(500)
        .with_body(r#"{"error":{"message":"upstream down"}}"#)
        .create_async()
        .await;
    let ctx = ctx_at(&server.url()).await;

    // When handling a request.
    let report = handle_decide(
        handle(&ctx).as_ref(),
        &ctx.state,
        &request(Some(MODEL)),
        None,
    )
    .await
    .expect_err("a 500 fails");

    // Then the failure maps to 502.
    assert!(matches!(report.current_context(), DecideError::Service));
    assert_eq!(status(report.current_context()), 502);
}

#[rstest::rstest]
#[tokio::test]
async fn a_refused_question_comes_back_as_a_refusal_answer() {
    // Given a mock host whose reply refuses the one question.
    let server = answering_server(
        r#"{"answers":{"is_bug":{"type":"refusal"}},"model":"typesafe/jev-1.14"}"#,
    )
    .await;
    let ctx = ctx_at(&server.url()).await;

    // When handling a request.
    let reply = handle_decide(
        handle(&ctx).as_ref(),
        &ctx.state,
        &request(Some(MODEL)),
        None,
    )
    .await
    .expect("a reply");

    // Then the answer is a refusal, never a number.
    assert_eq!(reply.answers["is_bug"], DecisionAnswer::Refusal);
}

#[rstest::rstest]
#[tokio::test]
async fn the_registry_prefix_never_reaches_the_wire() {
    // Given a mock that would match the registry's prefixed id were it
    // ever sent, answering 200 so a hit would look like success.
    let mut server = mockito::Server::new_async().await;
    let prefixed = server
        .mock("POST", "/api/alpha/decisions")
        .match_body(mockito::Matcher::PartialJson(
            serde_json::json!({ "model": MODEL }),
        ))
        .with_status(200)
        .with_body(REPLY)
        .create_async()
        .await;
    let bare = server
        .mock("POST", "/api/alpha/decisions")
        .match_body(mockito::Matcher::PartialJson(
            serde_json::json!({ "model": SLUG }),
        ))
        .with_status(200)
        .with_body(REPLY)
        .create_async()
        .await;
    let ctx = ctx_at(&server.url()).await;
    pick_model(&ctx, MODEL);

    // When handling a request that names no model, so the picked —
    // prefixed — id is what gets resolved.
    let _ = handle_decide(handle(&ctx).as_ref(), &ctx.state, &request(None), None)
        .await
        .expect("a reply");

    // Then the wire saw the slug and never the prefix.
    bare.assert_async().await;
    prefixed.expect(0);
}

/// A caller session inserted into the context's state, as a script's
/// session would be.
fn seed_caller(ctx: &RunCtx) -> jinn_core_types::SessionId {
    let session = ChatSessionState::new();
    let id = session.session_id().clone();
    ctx.state.with_session(|view| {
        view.session.map().insert(session);
    });
    id
}

/// What the tests read off a decision node, copied out from under the
/// read guard.
#[derive(Debug, Clone)]
struct NodeSnapshot {
    parent: Option<jinn_core_types::SessionId>,
    title: Option<String>,
    entries: Vec<ChatEntry>,
    /// `(tokens_sent, tokens_received, cost, model_used)` per ledger row.
    ledger: Vec<(u32, u32, Option<f64>, Option<String>)>,
}

/// The one decision node under `state`: the session whose first entry is
/// a `decide` tool call.
fn decision_node(state: &State) -> NodeSnapshot {
    let guard = state.read();
    let (_, node) = guard
        .session
        .iter()
        .find(|(_, s)| {
            s.origin() == SessionOrigin::Automated
                && matches!(
                    s.history().first().map(|e| &e.kind),
                    Some(ChatEntryKind::ToolCall { name, .. }) if name == "decide"
                )
        })
        .expect("a decision node exists");
    NodeSnapshot {
        parent: node.parent_session().clone(),
        title: node.title().map(ToOwned::to_owned),
        entries: node.history().to_vec(),
        ledger: node
            .token_ledger()
            .iter()
            .map(|r| {
                (
                    r.tokens_sent,
                    r.tokens_received,
                    r.cost,
                    r.model_used.clone(),
                )
            })
            .collect(),
    }
}

#[rstest::rstest]
#[tokio::test]
async fn a_decide_nests_its_node_under_the_caller() {
    // Given a mock host, a context, and a caller session.
    let server = answering_server(REPLY).await;
    let ctx = ctx_at(&server.url()).await;
    let caller = seed_caller(&ctx);

    // When handling a request that names the caller.
    let _ = handle_decide(
        handle(&ctx).as_ref(),
        &ctx.state,
        &request(Some(MODEL)),
        Some(caller.clone()),
    )
    .await
    .expect("a reply");

    // Then the node's parent is the caller.
    let node = decision_node(&ctx.state);
    assert_eq!(node.parent, Some(caller));
}

#[rstest::rstest]
#[tokio::test]
async fn a_route_call_leaves_the_callers_transcript_untouched() {
    // Given a caller with a real history, snapshotted.
    let server = answering_server(REPLY).await;
    let ctx = ctx_at(&server.url()).await;
    let caller = seed_caller(&ctx);
    ctx.state.with_session(|view| {
        let session = view.session.map().get_mut(&caller).expect("the caller");
        session.push_entry(jinn_core_types::ChatEntry::user("one"));
        session.push_entry(jinn_core_types::ChatEntry::assistant("two"));
    });
    let before: Vec<String> = ctx
        .state
        .read()
        .session
        .get(&caller)
        .expect("the caller")
        .history()
        .iter()
        .map(|e| format!("{e:?}"))
        .collect();

    // When a route call names that caller.
    let _ = handle_decide(
        handle(&ctx).as_ref(),
        &ctx.state,
        &request(Some(MODEL)),
        Some(caller.clone()),
    )
    .await
    .expect("a reply");

    // Then the caller's transcript is byte-identical: a route call is not
    // the model's tool use, so it is not a transcript event.
    let after: Vec<String> = ctx
        .state
        .read()
        .session
        .get(&caller)
        .expect("the caller")
        .history()
        .iter()
        .map(|e| format!("{e:?}"))
        .collect();
    assert_eq!(after, before);
}

#[rstest::rstest]
#[tokio::test]
async fn a_route_call_puts_no_decide_tool_call_on_the_caller() {
    // Given a context with a caller session.
    let server = answering_server(REPLY).await;
    let ctx = ctx_at(&server.url()).await;
    let caller = seed_caller(&ctx);

    // When handling a request that names the caller.
    let _ = handle_decide(
        handle(&ctx).as_ref(),
        &ctx.state,
        &request(Some(MODEL)),
        Some(caller.clone()),
    )
    .await
    .expect("a reply");

    // Then no entry on the caller is a `decide` tool call or result.
    let guard = ctx.state.read();
    let parent = guard.session.get(&caller).expect("the caller exists");
    let decide_entries = parent
        .history()
        .iter()
        .filter(|e| matches!(&e.kind, ChatEntryKind::ToolCall { name, .. } | ChatEntryKind::ToolResult { name, .. } if name == "decide"))
        .count();
    assert_eq!(decide_entries, 0);
}

#[rstest::rstest]
#[tokio::test]
async fn a_route_call_still_nests_the_node_under_the_caller() {
    // Given a context with a caller session.
    let server = answering_server(REPLY).await;
    let ctx = ctx_at(&server.url()).await;
    let caller = seed_caller(&ctx);

    // When handling a request that names the caller.
    let _ = handle_decide(
        handle(&ctx).as_ref(),
        &ctx.state,
        &request(Some(MODEL)),
        Some(caller.clone()),
    )
    .await
    .expect("a reply");

    // Then the node's parent is the caller: the tree is where the link lives.
    let node = decision_node(&ctx.state);
    assert_eq!(node.parent, Some(caller));
}

#[rstest::rstest]
#[tokio::test]
async fn a_bare_route_call_lands_a_top_level_node_and_touches_no_caller() {
    // Given a context with one session that is not named by the request.
    let server = answering_server(REPLY).await;
    let ctx = ctx_at(&server.url()).await;
    let bystander = seed_caller(&ctx);
    let before = ctx
        .state
        .read()
        .session
        .get(&bystander)
        .expect("the bystander")
        .history()
        .len();

    // When handling a request that names no caller.
    let _ = handle_decide(
        handle(&ctx).as_ref(),
        &ctx.state,
        &request(Some(MODEL)),
        None,
    )
    .await
    .expect("a reply");

    // Then the node is top-level, and the bystander is untouched.
    let node = decision_node(&ctx.state);
    assert_eq!(node.parent, None);
    let after = ctx
        .state
        .read()
        .session
        .get(&bystander)
        .expect("the bystander")
        .history()
        .len();
    assert_eq!(after, before);
}

#[rstest::rstest]
#[tokio::test]
async fn the_node_holds_the_request_and_the_reply() {
    // Given a context.
    let server = answering_server(REPLY).await;
    let ctx = ctx_at(&server.url()).await;

    // When handling a request.
    let _ = handle_decide(
        handle(&ctx).as_ref(),
        &ctx.state,
        &request(Some(MODEL)),
        None,
    )
    .await
    .expect("a reply");

    // Then the node's two entries are the request's state and questions,
    // and the reply's answer.
    let node = decision_node(&ctx.state);
    let entries: Vec<&ChatEntryKind> = node.entries.iter().map(|e| &e.kind).collect();
    let Some(ChatEntryKind::ToolCall { arguments, .. }) = entries.first() else {
        panic!("the first entry is the request");
    };
    let request_json: serde_json::Value = serde_json::from_str(arguments).expect("json");
    assert_eq!(
        request_json["state"]["ticket"],
        "checkout shows a blank screen"
    );
    assert!(request_json["questions"]["is_bug"]["instructions"].is_string());
    let Some(ChatEntryKind::ToolResult { content, .. }) = entries.get(1) else {
        panic!("the second entry is the reply");
    };
    assert!(content.starts_with("is_bug: 0.96"));
}

#[rstest::rstest]
#[tokio::test]
async fn the_node_records_the_reported_cost() {
    // Given a mock host whose reply carries a usage block.
    let server = answering_server(
        r#"{"answers":{"is_bug":{"type":"noul","noul":0.96}},"model":"typesafe/jev-1.14","usage":{"input_tokens":42,"output_tokens":7,"cost":0.0000042}}"#,
    )
    .await;
    let ctx = ctx_at(&server.url()).await;

    // When handling a request.
    let _ = handle_decide(
        handle(&ctx).as_ref(),
        &ctx.state,
        &request(Some(MODEL)),
        None,
    )
    .await
    .expect("a reply");

    // Then the node's ledger holds exactly one row with that cost.
    let node = decision_node(&ctx.state);
    let [(sent, received, cost, model_used)] = &node.ledger[..] else {
        panic!("exactly one ledger row");
    };
    assert_eq!((*sent, *received, *cost), (42, 7, Some(0.000_004_2)));
    assert_eq!(model_used.as_deref(), Some("typesafe/jev-1.14"));
}

#[rstest::rstest]
#[tokio::test]
async fn a_reply_with_no_usage_records_no_ledger_row() {
    // Given a mock host whose reply carries no usage block.
    let server = answering_server(REPLY).await;
    let ctx = ctx_at(&server.url()).await;

    // When handling a request.
    let _ = handle_decide(
        handle(&ctx).as_ref(),
        &ctx.state,
        &request(Some(MODEL)),
        None,
    )
    .await
    .expect("a reply");

    // Then the node's ledger is empty — unknown, never a zero.
    let node = decision_node(&ctx.state);
    assert_eq!(node.ledger.len(), 0);
}

#[rstest::rstest]
#[tokio::test]
async fn a_refused_request_leaves_no_node() {
    // Given a context with nothing picked, and a request naming no model.
    let server = answering_server(REPLY).await;
    let ctx = ctx_at(&server.url()).await;
    let before = ctx.state.read().session.iter().count();

    // When the request is refused.
    let _ = handle_decide(handle(&ctx).as_ref(), &ctx.state, &request(None), None).await;

    // Then the session count is unchanged: the refusal created no node.
    assert_eq!(ctx.state.read().session.iter().count(), before);
}

#[rstest::rstest]
#[tokio::test]
async fn the_nodes_reply_is_the_answers_alone() {
    // Given a context.
    let server = answering_server(REPLY).await;
    let ctx = ctx_at(&server.url()).await;

    // When handling a request.
    let _ = handle_decide(
        handle(&ctx).as_ref(),
        &ctx.state,
        &request(Some(MODEL)),
        None,
    )
    .await
    .expect("a reply");

    // Then the node's reply is the answers alone: no model line, no
    // latency, no token count, no cost, no source — a transcript entry
    // carries no per-entry figures.
    let node = decision_node(&ctx.state);
    let Some(ChatEntryKind::ToolResult { content, .. }) = node.entries.get(1).map(|e| &e.kind)
    else {
        panic!("the second entry is the reply");
    };
    assert_eq!(content, "is_bug: 0.96");
}

#[rstest::rstest]
#[tokio::test]
async fn the_nodes_title_names_its_first_question() {
    // Given a context.
    let server = answering_server(REPLY).await;
    let ctx = ctx_at(&server.url()).await;

    // When handling a request.
    let _ = handle_decide(
        handle(&ctx).as_ref(),
        &ctx.state,
        &request(Some(MODEL)),
        None,
    )
    .await
    .expect("a reply");

    // Then the title is the first question key — the model is the status
    // bar's to name, from the ledger row.
    let node = decision_node(&ctx.state);
    assert_eq!(node.title.as_deref(), Some("decide: is_bug"));
}

/// A caller session with `n` decision nodes under it, each seeded by a real
/// request through the mock host, costing `cost` apiece. Returns the
/// caller's id.
async fn caller_with_nodes(n: usize, cost: f64) -> (RunCtx, jinn_core_types::SessionId) {
    let reply = format!(
        r#"{{"answers":{{"is_bug":{{"type":"noul","noul":0.96}}}},"model":"typesafe/jev-1.14","usage":{{"input_tokens":42,"output_tokens":7,"cost":{cost}}}}}"#
    );
    let server = answering_server(&reply).await;
    let ctx = ctx_at(&server.url()).await;
    let caller = seed_caller(&ctx);
    let handle = handle(&ctx);
    for _ in 0..n {
        let _ = handle_decide(
            handle.as_ref(),
            &ctx.state,
            &request(Some(MODEL)),
            Some(caller.clone()),
        )
        .await
        .expect("a reply");
    }
    (ctx, caller)
}

/// The map of sessions a tree is aggregated over, read out of state.
fn sessions_of(
    state: &State,
) -> std::collections::HashMap<jinn_core_types::SessionId, ChatSessionState> {
    state
        .read()
        .session
        .iter()
        .map(|(id, s)| (id.clone(), s.clone()))
        .collect()
}

#[rstest::rstest]
#[tokio::test]
async fn a_nodes_cost_rolls_into_its_callers_tree_total() {
    // Given a caller with one decision node costing 0.0000042.
    let (ctx, caller) = caller_with_nodes(1, 0.000_004_2).await;

    // When the caller's tree is aggregated.
    let stats = jinn_session_state::aggregate_session_stats(&sessions_of(&ctx.state), &caller);

    // Then the node's cost is the caller's children cost, and the caller
    // has no cost of its own.
    assert!((stats.children_cost - 0.000_004_2).abs() < 1e-12);
    assert_eq!(stats.own_cost, 0.0);
}

#[rstest::rstest]
#[tokio::test]
async fn two_hundred_nodes_roll_up_to_exactly_their_sum() {
    // Given a caller with 200 decision nodes costing 0.0000042 apiece.
    let (ctx, caller) = caller_with_nodes(200, 0.000_004_2).await;

    // When the caller's tree is aggregated.
    let sessions = sessions_of(&ctx.state);
    let stats = jinn_session_state::aggregate_session_stats(&sessions, &caller);

    // Then 200 children hang off the caller, each holding one ledger row,
    // and the tree total is exactly 200 times the one cost.
    let children = sessions
        .iter()
        .filter(|(_, s)| s.parent_session() == &Some(caller.clone()))
        .count();
    assert_eq!(children, 200);
    let rows: usize = sessions
        .iter()
        .filter(|(_, s)| s.parent_session() == &Some(caller.clone()))
        .map(|(_, s)| s.token_ledger().len())
        .sum();
    assert_eq!(rows, 200);
    let expected = 200.0 * 0.000_004_2;
    assert!((stats.total_cost() - expected).abs() < 1e-12);
}

#[rstest::rstest]
#[tokio::test]
async fn decision_records_add_no_turns_to_their_caller() {
    // Given a caller with a real two-turn history under it.
    let server = answering_server(REPLY).await;
    let ctx = ctx_at(&server.url()).await;
    let caller = seed_caller(&ctx);
    ctx.state.with_session(|view| {
        let session = view.session.map().get_mut(&caller).expect("the caller");
        session.push_entry(jinn_core_types::ChatEntry::user("one"));
        session.push_entry(jinn_core_types::ChatEntry::assistant("two"));
        session.push_entry(jinn_core_types::ChatEntry::user("three"));
        session.push_entry(jinn_core_types::ChatEntry::assistant("four"));
    });
    let before = jinn_session_state::compute_turn_count(
        ctx.state
            .read()
            .session
            .get(&caller)
            .expect("the caller")
            .history(),
        None,
    );

    // When five decision calls land under it through the real route.
    let handle = handle(&ctx);
    for _ in 0..5 {
        let _ = handle_decide(
            handle.as_ref(),
            &ctx.state,
            &request(Some(MODEL)),
            Some(caller.clone()),
        )
        .await
        .expect("a reply");
    }

    // Then the caller's turn count is what it was: a record is not a turn,
    // on its own node or rolled into its caller.
    let after = jinn_session_state::compute_turn_count(
        ctx.state
            .read()
            .session
            .get(&caller)
            .expect("the caller")
            .history(),
        None,
    );
    assert_eq!(before, 4, "two user entries and two final replies");
    // A record is not a turn — on its own node, rolled into its caller, nor
    // is the tool-call pair the seed links onto the caller for the route source.
    assert_eq!(after, before);
}

#[rstest::rstest]
#[tokio::test]
async fn a_node_is_announced_and_persisted_by_the_seed() {
    // Given a context wired to a recording bus, and a mock host.
    let server = answering_server(REPLY).await;
    let (bus, audit) = BusService::new_recording();
    let mut services = Services::new_fake_with_bus(bus.clone()).await;
    services.provider_registry = ProviderRegistryService::new(
        ProviderRegistry::from_config(providers_config(&[(
            "openrouter",
            openrouter_entry(&server.url()),
        )]))
        .expect("registry builds"),
    );
    services
        .api_keys
        .insert(KEY_ENV.to_owned(), "test-key".to_owned());
    let ctx = RunCtx::new(
        State::new(AppState::default()),
        config_layer(""),
        services,
        personas_cell(),
        bus,
    );

    // When handling a request.
    handle_decide(
        handle(&ctx).as_ref(),
        &ctx.state,
        &request(Some(MODEL)),
        None,
    )
    .await
    .expect("a reply");

    // Then the bus carried the node's creation and its persistence, in
    // that order.
    let names = audit.names();
    let created = names.iter().position(|n| n.contains("SessionCreated"));
    let persisted = names.iter().position(|n| n.contains("PersistSession"));
    assert!(created.is_some(), "SessionCreated was published: {names:?}");
    assert!(
        persisted.is_some(),
        "PersistSession was published: {names:?}"
    );
    assert!(
        created.zip(persisted).is_some_and(|(c, p)| c < p),
        "created before persisted: {names:?}"
    );
}

/// `POST /decide` through the real axum router: the body is extracted the
/// way a curl's is, so a decode failure surfaces through `JsonRejection`
/// exactly as a caller sees it.
mod route {
    use axum::body::Body;
    use axum::http::Request;
    use axum::http::StatusCode;
    use tower::ServiceExt as _;

    use super::*;

    /// The upstream host's answer to a well-formed request: one noul
    /// answer under whatever key the request asked. The mock is created
    /// per test so it can carry its own body matcher and expectation.
    const UPSTREAM_REPLY: &str =
        r#"{"answers":{"is_bug":{"type":"noul","noul":0.96}},"model":"typesafe/jev-1.14"}"#;

    /// A router over a context whose registry points at `base_url`, with
    /// the production handle set the way `activate` sets it and `MODEL`
    /// picked. Returns the router.
    async fn router_at(base_url: &str) -> axum::Router {
        let ctx = ctx_at(base_url).await;
        pick_model(&ctx, MODEL);
        let _ = ctx.services.decision.set(RemoteDecisionHandle::new(
            ctx.services.clone(),
            reqwest::Client::new(),
            ctx.state.clone(),
            ctx.bus.clone(),
        ));
        crate::server::router(crate::server::ServerShared::new(
            ctx.state.clone(),
            ctx.bus.clone(),
            4242,
            8080,
            "test".to_owned(),
            ctx,
        ))
    }

    /// Posts `body` to `/decide`, returning the status and the body text.
    async fn post_decide(router: axum::Router, body: &str) -> (StatusCode, String) {
        let response = router
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/decide")
                    .header("content-type", "application/json")
                    .body(Body::from(body.to_owned()))
                    .expect("request builds"),
            )
            .await
            .expect("response");
        let status = response.status();
        let text = axum::body::to_bytes(response.into_body(), 64 * 1024)
            .await
            .expect("body reads");
        (status, String::from_utf8_lossy(&text).into_owned())
    }

    /// A request body naming `MODEL`, with `questions` as given.
    fn body(questions: &serde_json::Value) -> String {
        serde_json::json!({
            "model": MODEL,
            "state": "checkout shows a blank screen",
            "questions": questions
        })
        .to_string()
    }

    /// An upstream mock that accepts any body and answers `UPSTREAM_REPLY`.
    async fn answering_upstream() -> mockito::ServerGuard {
        let mut server = mockito::Server::new_async().await;
        server
            .mock("POST", "/api/alpha/decisions")
            .with_status(200)
            .with_body(UPSTREAM_REPLY)
            .create_async()
            .await;
        server
    }

    #[rstest::rstest]
    #[case(
        json!({"is_bug": {"instructions": "Is this a bug?", "criteria": {"true": "broken", "false": "fine"}}}),
        "noul"
    )]
    #[case(
        json!({"is_bug": {"instructions": "Which team?", "criteria": {"billing": "money"}}}),
        "choice"
    )]
    #[case(
        json!({"is_bug": {"instructions": "How urgent?", "criteria": ["can wait", "now"]}}),
        "score"
    )]
    #[tokio::test]
    async fn a_question_with_no_type_is_sent_upstream_with_its_inferred_tag(
        #[case] questions: serde_json::Value,
        #[case] kind: &str,
    ) {
        // Given an upstream that accepts only a body whose question carries
        // the inferred tag — never one without it.
        let mut server = mockito::Server::new_async().await;
        let tagged = server
            .mock("POST", "/api/alpha/decisions")
            .match_body(mockito::Matcher::PartialJson(
                serde_json::json!({"questions": {"is_bug": {"type": kind}}}),
            ))
            .with_status(200)
            .with_body(UPSTREAM_REPLY)
            .create_async()
            .await;
        let router = router_at(&server.url()).await;

        // When a request states no `type` on its question.
        let (status, _) = post_decide(router, &body(&questions)).await;

        // Then it is answered, and the body upstream carried the tag.
        assert_eq!(status, StatusCode::OK);
        tagged.assert_async().await;
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn a_request_with_no_type_is_answered_with_the_answers() {
        // Given an upstream that answers, and a request stating no `type`.
        let server = answering_upstream().await;
        let router = router_at(&server.url()).await;

        // When the request is posted.
        let (status, text) = post_decide(
            router,
            &body(&json!({"is_bug": {
                "instructions": "Is this a bug?",
                "criteria": {"true": "broken", "false": "fine"}
            }})),
        )
        .await;

        // Then it is a 200 carrying the answer under the question's key.
        assert_eq!(status, StatusCode::OK);
        let reply: serde_json::Value = serde_json::from_str(&text).expect("json");
        assert_eq!(reply["answers"]["is_bug"]["type"], json!("noul"));
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn a_box_question_is_refused_and_the_provider_is_never_asked() {
        // Given an upstream that would answer were it ever asked.
        let mut server = mockito::Server::new_async().await;
        let never = server
            .mock("POST", "/api/alpha/decisions")
            .with_status(200)
            .with_body(UPSTREAM_REPLY)
            .expect(0)
            .create_async()
            .await;
        let router = router_at(&server.url()).await;

        // When a request names the `box` kind.
        let (status, text) = post_decide(
            router,
            &body(&json!({"button": {"type": "box", "instructions": "Where is the button?"}})),
        )
        .await;

        // Then it is refused naming `box` beside the supported kinds, and
        // the provider was not asked.
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(text.contains("`box`"), "got: {text}");
        assert!(
            text.contains("jinn supports `noul`, `choice`, and `score` only"),
            "got: {text}"
        );
        never.assert_async().await;
    }

    #[rstest::rstest]
    #[case(
        "is_bug",
        json!({"instructions": "Is this a bug?"}),
        "has no `type` and no `criteria`"
    )]
    #[case(
        "is_bug",
        json!({"instructions": "Is this a bug?", "criteria": "yes"}),
        "a `criteria` that is a string"
    )]
    #[case(
        "is_bug",
        json!({"instructions": "Is this a bug?", "criteria": 7}),
        "a `criteria` that is a number"
    )]
    #[case(
        "is_bug",
        json!({"instructions": "Is this a bug?", "criteria": true}),
        "a `criteria` that is a boolean"
    )]
    #[case(
        "is_bug",
        json!({"instructions": "Is this a bug?", "criteria": null}),
        "a `criteria` that is null"
    )]
    #[case(
        "is_bug",
        json!({"instructions": "Is this a bug?", "criteria": {}}),
        "a `criteria` that is an empty object"
    )]
    #[case(
        "urgency",
        json!({"instructions": "How urgent?", "criteria": []}),
        "a `criteria` that is an empty array"
    )]
    #[case(
        "is_bug",
        json!({"type": "noul"}),
        "missing field `instructions`"
    )]
    #[case(
        "team",
        json!({"type": "choice", "instructions": "Which team?"}),
        "missing field `criteria`"
    )]
    #[case(
        "urgency",
        json!({"type": "score", "instructions": "How urgent?"}),
        "missing field `criteria`"
    )]
    #[case(
        "is_bug",
        json!({"type": "banana", "instructions": "Is this a bug?"}),
        "names the kind `banana`"
    )]
    #[case(
        "team",
        json!({"type": "choice", "instructions": "Which team?", "criteria": ["a", "b"]}),
        "expected a map"
    )]
    #[case(
        "urgency",
        json!({"type": "score", "instructions": "How urgent?", "criteria": {"low": "l"}}),
        "expected a sequence"
    )]
    #[case(
        "is_bug",
        json!({"type": "noul", "instructions": "Is it late?", "criteria": {"true": "past the deadline"}}),
        "missing field `false`"
    )]
    #[tokio::test]
    async fn an_unreadable_question_is_a_400_naming_its_key(
        #[case] key: &str,
        #[case] question: serde_json::Value,
        #[case] reason: &str,
    ) {
        // Given an upstream that would answer were it ever asked.
        let mut server = mockito::Server::new_async().await;
        let never = server
            .mock("POST", "/api/alpha/decisions")
            .with_status(200)
            .with_body(UPSTREAM_REPLY)
            .expect(0)
            .create_async()
            .await;
        let router = router_at(&server.url()).await;

        // When a request carries a question that cannot be read.
        let (status, text) =
            post_decide(router, &body(&serde_json::json!({ key: question }))).await;

        // Then it is a 400 whose body names the question's key and serde's
        // own reason, and the provider was not asked.
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(text.contains(&format!("question `{key}`")), "got: {text}");
        assert!(text.contains(reason), "got: {text}");
        never.assert_async().await;
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn a_tagged_question_still_reaches_the_provider_as_written() {
        // Given an upstream that accepts only the tag the request wrote.
        let mut server = mockito::Server::new_async().await;
        let tagged = server
            .mock("POST", "/api/alpha/decisions")
            .match_body(mockito::Matcher::PartialJson(
                serde_json::json!({"questions": {"is_bug": {"type": "noul"}}}),
            ))
            .with_status(200)
            .with_body(UPSTREAM_REPLY)
            .create_async()
            .await;
        let router = router_at(&server.url()).await;

        // When a request states the kind, as every request did before.
        let (status, _) = post_decide(
            router,
            &body(&json!({"is_bug": {"type": "noul", "instructions": "Is this a bug?"}})),
        )
        .await;

        // Then it is answered as before.
        assert_eq!(status, StatusCode::OK);
        tagged.assert_async().await;
    }
}
