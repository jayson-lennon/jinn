//! `POST /decide`'s handler: model resolution, the one wire, and the
//! refusals — driven through `handle_decide` against a mock OpenRouter host.

#![allow(
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "test code"
)]

use jinn_config::testutil::config_layer;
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
        questions: [("is_bug".to_owned(), noul("Is this a bug report?"))]
            .into_iter()
            .collect(),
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
    RemoteDecisionHandle::new(ctx.services.clone(), ctx.http.clone())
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
    let reply = handle_decide(handle(&ctx).as_ref(), &ctx.state, &request(Some(MODEL)))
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
    let reply = handle_decide(handle(&ctx).as_ref(), &ctx.state, &request(None))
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
async fn a_request_naming_no_model_with_none_picked_is_refused_naming_the_picker() {
    // Given a context with no model picked.
    let ctx = ctx_at("http://unused.invalid").await;

    // When handling a request that names no model.
    let report = handle_decide(handle(&ctx).as_ref(), &ctx.state, &request(None))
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
        backend: "ollama".to_owned(),
        models: vec!["llama3".to_owned()],
        base_url: None,
        api_key_env: None,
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
async fn a_decide_creates_no_session() {
    // Given a mock host and a context holding no sessions.
    let server = answering_server(REPLY).await;
    let ctx = ctx_at(&server.url()).await;
    let before = ctx.state.read().session.iter().count();

    // When handling a request.
    let _ = handle_decide(handle(&ctx).as_ref(), &ctx.state, &request(Some(MODEL)))
        .await
        .expect("a reply");

    // Then the session count is unchanged.
    let after = ctx.state.read().session.iter().count();
    assert_eq!(before, after);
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
    let report = handle_decide(handle(&ctx).as_ref(), &ctx.state, &request(Some(MODEL)))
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
    let reply = handle_decide(handle(&ctx).as_ref(), &ctx.state, &request(Some(MODEL)))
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
    let _ = handle_decide(handle(&ctx).as_ref(), &ctx.state, &request(None))
        .await
        .expect("a reply");

    // Then the wire saw the slug and never the prefix.
    bare.assert_async().await;
    prefixed.expect(0);
}
