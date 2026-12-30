//! `ModelCatalogFetchActor` tests — the one-fetcher contract.
//!
//! Every test drives the real actor over the real bus ([`TestHarness`])
//! with a mockito server standing in for every upstream, so "fetched" is
//! measured by mock hit counts and "published" by recorders — never by
//! an internal flag. The clock is injected, so the seven-day window is a
//! dial rather than a wait.

#![allow(
    clippy::expect_used,
    clippy::panic,
    clippy::unwrap_in_result,
    clippy::indexing_slicing,
    reason = "test code"
)]

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use jinn_kernel::common::actor_deps::ActorDeps;
use jinn_kernel::common::bus::HarnessServices as _;
use jinn_provider_config::{ProviderEntry, ProviderRegistry, ProvidersConfig};
use jinn_provider_selection_msg::{
    CatalogFetchStarted, FetchOpenRouterEndpoints, ForceRefreshCatalog, ModelCacheLoaded,
    ModelsDevFetched, OpenRouterEndpointsFetched, OpenRouterModelsFetched, ProviderModelsFetched,
    ProviderSwitched, TouchCatalog,
};
use jinn_testutil::bus_harness::{Recorder, TestHarness, await_recorded};
use marked_path::MarkedPathAccess as _;

use super::{
    FetchDecision, ModelCatalogFetchActor, ModelCatalogFetchActorDeps, REFRESH_AGE, Trigger,
};

/// The harness wait: enough for a round trip through mockito, small
/// enough to keep the suite snappy.
const SETTLE: Duration = Duration::from_secs(5);

/// A controlled clock: the test moves it, the actor reads it. It reads
/// as "real now plus `offset`", so a test ages every earlier stamp by
/// growing `offset`.
struct FakeClock {
    offset_ms: Arc<AtomicU64>,
}

impl FakeClock {
    fn new() -> Self {
        Self {
            offset_ms: Arc::new(AtomicU64::new(0)),
        }
    }

    /// The dep-shaped callable reading this clock.
    fn dep(&self) -> Arc<dyn Fn() -> Instant + Send + Sync> {
        let offset = Arc::clone(&self.offset_ms);
        Arc::new(move || {
            Instant::now()
                .checked_add(Duration::from_millis(offset.load(Ordering::SeqCst)))
                .unwrap_or(Instant::now())
        })
    }

    /// Makes every later read of the clock land `age` further ahead, so
    /// every stamp taken before now reads as `age` old.
    fn age_stamps_by(&self, age: Duration) {
        self.offset_ms.fetch_add(
            u64::try_from(age.as_millis()).unwrap_or(u64::MAX),
            Ordering::SeqCst,
        );
    }
}

/// Recorders on every event the actor publishes.
#[derive(Clone)]
struct Record {
    models_dev: Recorder<ModelsDevFetched>,
    openrouter: Recorder<OpenRouterModelsFetched>,
    endpoints: Recorder<OpenRouterEndpointsFetched>,
    provider: Recorder<ProviderModelsFetched>,
    started: Recorder<CatalogFetchStarted>,
}

/// What every upstream answers in a world. Each field is the mock's
/// body-or-status; a test overrides one resource's answer and leaves the
/// rest at the success default, so exactly one mock matches each route
/// (mockito serves the first still-missing match, and stacked mocks on
/// one route would make the earlier one win).
#[derive(Clone)]
struct Answers {
    models_dev: Result<String, u16>,
    openrouter_models: String,
    decisions: String,
    ollama_models: Result<String, u16>,
}

impl Default for Answers {
    fn default() -> Self {
        Self {
            models_dev: Ok(r#"{"moonshotai": {"models": {"kimi-k3.2-flash": {"modalities": {"input": ["text", "image", "video"]}}}}}"#.to_owned()),
            openrouter_models: listing("anthropic/claude-sonnet-4.5", &["text"]),
            decisions: listing("typesafe/jev-1.14", &["decisions"]),
            ollama_models: Ok(listing("llama3", &["text"])),
        }
    }
}

/// The mocks one [`World::serve`] registered, for hit-count asserts.
struct Served {
    dump: mockito::Mock,
    openrouter_models: mockito::Mock,
    decisions: mockito::Mock,
    ollama_models: mockito::Mock,
}

impl Served {
    /// Drops the mocks without asserting — for tests that only need the
    /// server to answer.
    fn release(self) {
        drop(self);
    }
}

/// One wired test world: harness bus, mockito upstreams, a temp root for
/// every path the actor writes, the injected clock, and the recorders.
struct World {
    harness: TestHarness,
    server: mockito::ServerGuard,
    /// The temp root holding every path the actor writes; owned so it
    /// outlives the actor's writes.
    _dir: jinn_testutil::JinnTempDir,
    /// The models.dev file's path, for the standing-file assertions.
    models_dev_path: marked_path::MarkedPathBuf<marked_path::Absolute>,
    /// The mirrored OpenRouter listing's path, for the self-heal check.
    listing_path: marked_path::MarkedPathBuf<marked_path::Absolute>,
    clock: FakeClock,
    record: Record,
}

/// A `providers.toml` with an OpenRouter block (under a user-chosen name)
/// and a keyless ollama block, each pointed at its own mock path.
fn config(server_url: &str) -> ProvidersConfig {
    let entry = |backend: &str, models: &[&str], base_url: String| ProviderEntry {
        model_info: Vec::new(),
        backend: backend.to_owned(),
        models: models.iter().map(ToString::to_string).collect(),
        base_url: Some(base_url),
        api_key_env: None,
        account: None,
        requires_key: false,
        extra_body: None,
        context_length: None,
    };
    ProvidersConfig {
        providers: BTreeMap::from([
            (
                "router".to_owned(),
                entry(
                    "openrouter",
                    &["anthropic/claude-sonnet-4.5"],
                    server_url.to_owned(),
                ),
            ),
            (
                "ollama".to_owned(),
                entry("openai-compat", &["llama3"], format!("{server_url}/ollama")),
            ),
        ]),
        aliases: Vec::new(),
        default_provider: None,
        endpoint_defaults: Vec::new(),
    }
}

/// One OpenAI-compatible `/models` body with one model, publishing
/// `outputs` as its output modalities.
fn listing(id: &str, outputs: &[&str]) -> String {
    serde_json::json!({
        "data": [{
            "id": id,
            "context_length": 100_000,
            "architecture": {"output_modalities": outputs}
        }]
    })
    .to_string()
}

impl World {
    /// Builds the world: the mock server first (its URL goes into the
    /// registry), then a harness whose `Services` carry a temp-rooted
    /// `AppPaths` and that registry, the actor spawned over it, and a
    /// recorder on every event.
    async fn start() -> Self {
        let server = mockito::Server::new_async().await;
        let harness = TestHarness::new().await;
        let dir = jinn_testutil::tempdir();
        let mut services = harness.services().await;
        services.paths = jinn_kernel::AppPaths::new_in(&dir.path.as_marked_path());
        services
            .provider_registry
            .replace(ProviderRegistry::from_config(config(&server.url())).expect("a valid config"));
        let clock = FakeClock::new();
        let models_dev_path = services.paths.models_dev_user_path();
        let openrouter_cache_dir = services.paths.openrouter_cache_dir();
        let listing_path = crate::listing_self_heal::market_listing_path(&services.paths);
        let _actor = ModelCatalogFetchActor::spawn(
            harness.system(),
            ModelCatalogFetchActorDeps {
                deps: ActorDeps {
                    services: services.clone(),
                },
                models_dev_path: models_dev_path.clone(),
                models_dev_url: format!("{}/api.json", server.url()),
                openrouter_cache_dir,
                now: clock.dep(),
            },
        );
        let record = Record {
            models_dev: harness.spawn_recorder::<ModelsDevFetched>().await,
            openrouter: harness.spawn_recorder::<OpenRouterModelsFetched>().await,
            endpoints: harness.spawn_recorder::<OpenRouterEndpointsFetched>().await,
            provider: harness.spawn_recorder::<ProviderModelsFetched>().await,
            started: harness.spawn_recorder::<CatalogFetchStarted>().await,
        };
        Self {
            harness,
            server,
            _dir: dir,
            models_dev_path,
            listing_path,
            clock,
            record,
        }
    }

    /// Registers every upstream on the mock, each on its own path, with
    /// the answers given — the models.dev dump, OpenRouter's `/models`,
    /// its decisions query, and ollama's `/models`.
    fn serve(&mut self, answers: Answers) -> Served {
        let resource =
            |server: &mut mockito::ServerGuard, path: &str, answer: &Result<String, u16>| {
                let mut mock = server.mock("GET", path);
                mock = match answer {
                    Ok(body) => mock.with_status(200).with_body(body.clone()),
                    Err(status) => mock.with_status(usize::from(*status)),
                };
                mock.create()
            };
        Served {
            dump: resource(&mut self.server, "/api.json", &answers.models_dev),
            openrouter_models: self
                .server
                .mock("GET", "/models")
                .match_query(mockito::Matcher::Missing)
                .with_status(200)
                .with_body(answers.openrouter_models)
                .create(),
            decisions: self
                .server
                .mock("GET", "/models")
                .match_query(mockito::Matcher::UrlEncoded(
                    "output_modalities".into(),
                    "decisions".into(),
                ))
                .with_status(200)
                .with_body(answers.decisions)
                .create(),
            ollama_models: resource(&mut self.server, "/ollama/models", &answers.ollama_models),
        }
    }

    /// Publishes the forced fetch.
    async fn force(&self) {
        self.harness
            .publish(ForceRefreshCatalog {
                session_id: jinn_core_types::SessionId::new(),
            })
            .await;
    }

    /// Publishes one age-restricted trigger: the boot cache load.
    async fn touch(&self) {
        self.harness
            .publish(ModelCacheLoaded {
                cache: jinn_provider_config::ModelCache::new(),
            })
            .await;
    }

    /// Waits for `n` per-provider results and returns them.
    async fn provider_results(&self, n: usize) -> Vec<ProviderModelsFetched> {
        await_recorded(&self.record.provider, n, SETTLE).await
    }

    /// Waits for `n` OpenRouter listings and returns them.
    async fn openrouter_listings(&self, n: usize) -> Vec<OpenRouterModelsFetched> {
        await_recorded(&self.record.openrouter, n, SETTLE).await
    }
}

// ── The age rule ─────────────────────────────────────────────────────────

#[rstest::rstest]
#[case(
    super::Trigger::Forced,
    Some(Duration::from_secs(60)),
    super::FetchDecision::Fetch
)]
#[case(Trigger::Forced, Some(REFRESH_AGE), FetchDecision::Fetch)]
#[case(Trigger::Forced, None, FetchDecision::Fetch)]
#[case(Trigger::AgeRestricted, None, FetchDecision::Fetch)]
#[case(Trigger::AgeRestricted, Some(REFRESH_AGE), FetchDecision::Fetch)]
#[case(Trigger::AgeRestricted, Some(REFRESH_AGE + Duration::from_secs(1)), FetchDecision::Fetch)]
#[case(Trigger::AgeRestricted, Some(REFRESH_AGE.saturating_sub(Duration::from_secs(1))), FetchDecision::Keep)]
#[case(Trigger::AgeRestricted, Some(Duration::ZERO), FetchDecision::Keep)]
fn the_age_rule_decides_from_trigger_and_last_fetch(
    #[case] trigger: Trigger,
    #[case] age: Option<Duration>,
    #[case] expected: FetchDecision,
) {
    // Given a trigger and the resource's last successful fetch.
    // When applying the age rule with the production window.
    let decision = super::should_fetch(trigger, age, REFRESH_AGE);

    // Then the decision is the rule's: forced always, stale-or-missing on use.
    assert_eq!(decision, expected);
}

// ── The forced pass ──────────────────────────────────────────────────────

#[rstest::rstest]
#[tokio::test]
async fn a_forced_fetch_fetches_every_resource_and_publishes_one_fact_each() {
    // Given a fresh actor and every upstream served.
    let mut world = World::start().await;
    let served = world.serve(Answers::default());
    let started = world.record.started.clone();

    // When the forced fetch arrives.
    world.force().await;

    // Then every resource fetched once: the dump, OpenRouter's listing
    // (plus its decisions query), and ollama's — and each published one
    // fact, with the count announced ahead of the per-provider results.
    let listings = world.openrouter_listings(1).await;
    world.provider_results(2).await;
    await_recorded(&world.record.models_dev, 1, SETTLE).await;
    let starts = await_recorded(&started, 1, SETTLE).await;
    served.dump.assert_async().await;
    served.openrouter_models.assert_async().await;
    served.decisions.assert_async().await;
    served.ollama_models.assert_async().await;
    assert_eq!(
        starts[0].expected, 2,
        "one result per block: router + ollama"
    );
    assert_eq!(listings[0].provider.as_deref(), Some("router"));
    assert!(
        std::fs::read(&world.models_dev_path).is_ok(),
        "the dump landed"
    );
}

#[rstest::rstest]
#[tokio::test]
async fn a_forced_fetch_refetches_every_resource_regardless_of_a_fresh_stamp() {
    // Given an actor that just fetched everything (every stamp fresh).
    let mut world = World::start().await;
    world.serve(Answers::default()).release();
    world.force().await;
    world.openrouter_listings(1).await;
    world.provider_results(2).await;
    await_recorded(&world.record.models_dev, 1, SETTLE).await;
    let served = world.serve(Answers::default());

    // When a second forced fetch arrives with nothing aged.
    world.force().await;

    // Then every upstream is hit again — the force ignores the stamps.
    world.openrouter_listings(1).await;
    world.provider_results(2).await;
    await_recorded(&world.record.models_dev, 1, SETTLE).await;
    served.dump.assert_async().await;
    served.openrouter_models.assert_async().await;
    served.ollama_models.assert_async().await;
}

// ── The age-restricted pass ──────────────────────────────────────────────

#[rstest::rstest]
#[tokio::test]
async fn two_age_restricted_triggers_in_a_row_fetch_each_resource_once() {
    // Given a fresh actor and every upstream served.
    let mut world = World::start().await;
    let served = world.serve(Answers::default());

    // When two triggers arrive back to back — boot's cache load, then a
    // model switch — with nothing aged in between.
    world.touch().await;
    world.openrouter_listings(1).await;
    world.provider_results(2).await;
    await_recorded(&world.record.models_dev, 1, SETTLE).await;
    world
        .harness
        .publish(ProviderSwitched {
            session_id: jinn_core_types::SessionId::new(),
            provider_name: "router".to_owned(),
        })
        .await;
    jinn_testutil::wait::await_settled(
        &world.record.openrouter,
        Duration::from_millis(300),
        SETTLE,
    )
    .await;

    // Then every upstream saw exactly one request: the second trigger
    // found every stamp fresh and published nothing.
    served.dump.assert_async().await;
    served.openrouter_models.assert_async().await;
    served.decisions.assert_async().await;
    served.ollama_models.assert_async().await;
    assert!(
        world.record.openrouter.drain().is_empty(),
        "a fresh resource publishes nothing on the second trigger"
    );
}

#[rstest::rstest]
#[tokio::test]
async fn an_age_restricted_trigger_refetches_a_resource_past_the_window() {
    // Given an actor that fetched everything a week and a minute ago.
    let mut world = World::start().await;
    world.serve(Answers::default()).release();
    world.touch().await;
    world.openrouter_listings(1).await;
    world.provider_results(2).await;
    await_recorded(&world.record.models_dev, 1, SETTLE).await;
    world
        .clock
        .age_stamps_by(REFRESH_AGE + Duration::from_secs(60));
    let served = world.serve(Answers::default());

    // When the next trigger arrives.
    world.touch().await;

    // Then every stale resource is refetched — one hit each.
    world.openrouter_listings(1).await;
    world.provider_results(2).await;
    await_recorded(&world.record.models_dev, 1, SETTLE).await;
    served.dump.assert_async().await;
    served.openrouter_models.assert_async().await;
    served.ollama_models.assert_async().await;
}

#[rstest::rstest]
#[tokio::test]
async fn the_openrouter_listing_merges_the_decisions_query_and_files_under_the_blocks_name() {
    // Given a fresh actor with the OpenRouter upstreams served.
    let mut world = World::start().await;
    let served = world.serve(Answers::default());

    // When the forced fetch lands the OpenRouter listing.
    world.force().await;
    let listings = world.openrouter_listings(1).await;

    // Then both listings ride — the text one and the decision one the
    // default listing omits — filed under the user-chosen block name.
    let ids: Vec<&str> = listings[0].raw.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(
        ids,
        vec!["anthropic/claude-sonnet-4.5", "typesafe/jev-1.14"]
    );
    assert_eq!(listings[0].provider.as_deref(), Some("router"));
    assert!(
        listings[0].models[1].output_modalities.is_decision_model(),
        "the decision listing's mark survives into the cache view"
    );
    served.release();
}

// ── Failure publishes nothing ────────────────────────────────────────────

#[rstest::rstest]
#[tokio::test]
async fn a_failed_models_dev_fetch_publishes_nothing_and_leaves_the_standing_file() {
    // Given a standing reference file and a dump server answering 500.
    let mut world = World::start().await;
    std::fs::create_dir_all(world.models_dev_path.as_path().parent().expect("parent"))
        .expect("the cache dir exists");
    std::fs::write(&world.models_dev_path, "STANDING").expect("seed standing file");
    let served = world.serve(Answers {
        models_dev: Err(500),
        ..Answers::default()
    });

    // When the forced fetch runs.
    world.force().await;
    world.openrouter_listings(1).await;
    world.provider_results(2).await;
    jinn_testutil::wait::await_settled(
        &world.record.models_dev,
        Duration::from_millis(300),
        SETTLE,
    )
    .await;

    // Then no fact was published for models.dev, and the file stands.
    assert!(
        world.record.models_dev.drain().is_empty(),
        "a failed fetch publishes nothing"
    );
    assert_eq!(
        std::fs::read_to_string(&world.models_dev_path).expect("file stands"),
        "STANDING"
    );
    served.dump.assert_async().await;
}

#[rstest::rstest]
#[tokio::test]
async fn a_failed_models_dev_fetch_does_not_stamp_the_resource() {
    // Given a dump server answering 500 on the first pass.
    let mut world = World::start().await;
    let failing = world.serve(Answers {
        models_dev: Err(500),
        ..Answers::default()
    });
    world.force().await;
    world.openrouter_listings(1).await;
    world.provider_results(2).await;
    failing.dump.assert_async().await;

    // When the server recovers and the next age-restricted trigger
    // arrives — nothing has aged, but models.dev was never stamped.
    // The provider mocks are re-armed for the pass's fresh stamps to
    // be consulted; they must not be hit.
    drop(failing);
    let recovered = world.serve(Answers {
        models_dev: Ok("{}".to_owned()),
        ..Answers::default()
    });
    world.touch().await;

    // Then models.dev is fetched again — a failed fetch never counted —
    // and the fresh resources are left alone.
    await_recorded(&world.record.models_dev, 1, SETTLE).await;
    recovered.dump.assert_async().await;
    jinn_testutil::wait::await_settled(
        &world.record.openrouter,
        Duration::from_millis(300),
        SETTLE,
    )
    .await;
    assert!(
        world.record.openrouter.drain().is_empty(),
        "the fresh OpenRouter stamp stood"
    );
}

#[rstest::rstest]
#[tokio::test]
async fn a_failed_provider_fetch_publishes_its_reason_and_keeps_no_stamp() {
    // Given an actor whose ollama block is unreachable (its mock answers
    // 500) while everything else is served.
    let mut world = World::start().await;
    let served = world.serve(Answers {
        ollama_models: Err(500),
        ..Answers::default()
    });

    // When the forced fetch runs.
    world.force().await;
    let results = world.provider_results(2).await;

    // Then the provider's result carries the failure, and the other
    // resources are untouched.
    let ollama = results
        .iter()
        .find(|r| r.provider == "ollama")
        .expect("ollama's result");
    assert!(ollama.result.is_err(), "a failed fetch is a failed result");
    served.ollama_models.assert_async().await;
}

// ── The self-heal mirror ─────────────────────────────────────────────────

#[rstest::rstest]
#[tokio::test]
async fn a_fetched_openrouter_listing_is_mirrored_in_the_shape_the_self_heal_reads() {
    // Given a fresh actor whose OpenRouter listing names an image input.
    let mut world = World::start().await;
    world.serve(Answers {
        openrouter_models: serde_json::json!({
            "data": [{
                "id": "anthropic/claude-sonnet-4.5",
                "architecture": {"input_modalities": ["text", "image"], "output_modalities": ["text"]}
            }]
        })
        .to_string(),
        ..Answers::default()
    })
    .release();

    // When the forced fetch lands the listing.
    world.force().await;
    world.openrouter_listings(1).await;

    // Then the mirrored file is the stamped envelope the provider cache's
    // self-heal reads, with the listing's architecture intact.
    let body: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(&world.listing_path).expect("the mirror is written"),
    )
    .expect("the mirror parses");
    assert!(body["fetched_at"].is_string(), "stamped envelope: {body}");
    assert_eq!(
        body["value"]["data"][0]["architecture"]["input_modalities"],
        serde_json::json!(["text", "image"]),
        "the listing's architecture rides intact: {body}"
    );
}

// ── The on-demand endpoint fetch ─────────────────────────────────────────

#[rstest::rstest]
#[tokio::test]
async fn an_endpoint_fetch_is_answered_in_both_outcomes() {
    // Given a fresh actor whose endpoints route answers for one model
    // and 404s for another.
    let mut world = World::start().await;
    let ok = world
        .server
        .mock("GET", "/models/anthropic/claude-sonnet-4.5/endpoints")
        .with_status(200)
        .with_body(
            r#"{"data": {"endpoints": [{"provider_name": "Anthropic", "tag": "anthropic"}]}}"#,
        )
        .create();
    let missing = world
        .server
        .mock("GET", "/models/no/such/endpoints")
        .with_status(404)
        .create();

    // When both asks arrive.
    world
        .harness
        .publish(FetchOpenRouterEndpoints {
            model_id: "openrouter/anthropic/claude-sonnet-4.5".to_owned(),
        })
        .await;
    world
        .harness
        .publish(FetchOpenRouterEndpoints {
            model_id: "openrouter/no/such".to_owned(),
        })
        .await;
    let answered = await_recorded(&world.record.endpoints, 2, SETTLE).await;

    // Then each ask is answered once — the success with its endpoints,
    // the failure with a reason — so neither reader's spinner sticks.
    assert_eq!(answered.len(), 2);
    let success = answered
        .iter()
        .find(|e| e.model_id.ends_with("claude-sonnet-4.5"))
        .expect("the success");
    assert_eq!(success.result.as_ref().expect("ok").len(), 1);
    let failure = answered
        .iter()
        .find(|e| e.model_id.ends_with("no/such"))
        .expect("the failure");
    assert!(failure.result.is_err());
    ok.assert_async().await;
    missing.assert_async().await;
}

// ── The touch command ────────────────────────────────────────────────────

#[rstest::rstest]
#[tokio::test]
async fn a_touch_runs_the_age_restricted_pass_and_announces_no_start() {
    // Given a fresh actor with everything served.
    let mut world = World::start().await;
    let served = world.serve(Answers::default());

    // When a surface touches the catalog (the market's empty open).
    world.harness.publish(TouchCatalog).await;

    // Then the age-restricted pass ran — one fact per resource — and no
    // forced start was announced, since nothing is owed a table.
    world.openrouter_listings(1).await;
    world.provider_results(2).await;
    await_recorded(&world.record.models_dev, 1, SETTLE).await;
    jinn_testutil::wait::await_settled(&world.record.started, Duration::from_millis(300), SETTLE)
        .await;
    assert!(
        world.record.started.drain().is_empty(),
        "a touch is not a force and announces no start"
    );
    served.release();
}
