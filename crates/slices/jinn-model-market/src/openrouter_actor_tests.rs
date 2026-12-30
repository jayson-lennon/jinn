//! `OpenRouterMarketActor` tests — the market's **view** of the catalog.
//!
//! The actor performs no fetch: every listing request is the
//! model-catalog fetch actor's (in `jinn-provider-selection`), and this
//! actor writes its cell from the facts that actor publishes. So these
//! tests drive the real actor over the real bus ([`TestHarness`]) with
//! the fetched events as input and the cells and the actor's own
//! publishes as output — "asked for a fetch" is measured by a recorder
//! on the ask, never by a mock hit.

#![allow(
    clippy::expect_used,
    clippy::panic,
    clippy::unwrap_in_result,
    clippy::indexing_slicing,
    reason = "test code"
)]

use error_stack::Report;
use jinn_kernel::common::bus::HarnessServices;
use jinn_kernel::common::render_test::seed_cell;
use jinn_model_market_msg::EciLoaded;
use jinn_model_market_msg::EndpointsLoaded;
use jinn_model_market_msg::FetchEndpoints;
use jinn_model_market_msg::FetchModels;
use jinn_model_market_msg::MarketDataState;
use jinn_model_market_msg::MarketUiState;
use jinn_model_market_msg::ModelsLoaded;
use jinn_model_market_msg::RefreshFailed;
use jinn_model_market_msg::market_data_slot;
use jinn_model_market_msg::market_ui_slot;
use jinn_provider::RawModel;
use jinn_provider_selection_msg::FetchOpenRouterEndpoints;
use jinn_provider_selection_msg::OpenRouterEndpointsFetched;
use jinn_provider_selection_msg::OpenRouterModelsFetched;
use jinn_provider_selection_msg::TouchCatalog;
use jinn_session_history_msg::PushChatEntry;
use jinn_slices::Slices;
use jinn_slices::TypedCell;
use jinn_testutil::bus_harness::TestHarness;
use jinn_testutil::bus_harness::await_recorded;
use std::time::Duration;

use super::OpenRouterMarketActor;
use super::OpenRouterMarketActorDeps;

/// The harness wait: past the 250ms debounce, small enough to keep the
/// suite snappy.
const SETTLE: Duration = Duration::from_millis(700);

/// One wired test world: harness bus, the two cells, and the actor's deps.
struct World {
    /// The bus harness — publish here, record there.
    harness: TestHarness,
    /// The data cell the actor writes.
    data: TypedCell<MarketDataState>,
    /// The UI cell the actor reads for the debounce sequence.
    ui: TypedCell<MarketUiState>,
}

impl World {
    /// Builds the world and spawns the actor.
    ///
    /// The cells mint through a real `Slices` registry — the same
    /// registration path production's catalog walks — because
    /// `TypedCell::new` is registry-internal by design.
    async fn start() -> Self {
        Self::start_with_opener(std::sync::Arc::new(super::SilentPageOpener)).await
    }

    /// Builds the world with a scripted page opener.
    async fn start_with_opener(opener: std::sync::Arc<dyn super::PageOpener>) -> Self {
        let harness = TestHarness::new().await;
        let deps = harness.actor_deps().await;
        let slices = Slices::new();
        let data = seed_cell(&slices, &market_data_slot(), MarketDataState::default());
        let ui = seed_cell(&slices, &market_ui_slot(), MarketUiState::default());
        OpenRouterMarketActor::spawn(
            harness.system(),
            OpenRouterMarketActorDeps {
                deps: deps.clone(),
                data: data.clone(),
                ui: ui.clone(),
                opener,
            },
        );
        Self { harness, data, ui }
    }

    /// Records `ModelsLoaded` deliveries.
    async fn models_recorder(&self) -> jinn_testutil::bus_harness::Recorder<ModelsLoaded> {
        self.harness.spawn_recorder::<ModelsLoaded>().await
    }

    /// Records `EndpointsLoaded` deliveries.
    async fn endpoints_recorder(&self) -> jinn_testutil::bus_harness::Recorder<EndpointsLoaded> {
        self.harness.spawn_recorder::<EndpointsLoaded>().await
    }
}

/// A minimal one-listing catalog as the fetch actor parses it.
fn catalog() -> Vec<RawModel> {
    vec![raw_model(serde_json::json!({
        "id": "test/model",
        "pricing": {
            "prompt": "0.000003",
            "completion": "0.000015",
            "input_cache_read": "0.0000003"
        },
        "architecture": {"output_modalities": ["text"]},
        "context_length": 100_000
    }))]
}

/// Parses one listing body into the fetch actor's wire type.
fn raw_model(value: serde_json::Value) -> RawModel {
    serde_json::from_value(value).expect("fixture parses")
}

/// The fetched event carrying `catalog`.
fn fetched(catalog: Vec<RawModel>) -> OpenRouterModelsFetched {
    OpenRouterModelsFetched {
        provider: Some("router".to_owned()),
        raw: catalog,
        models: Vec::new(),
    }
}

// ── The models table ─────────────────────────────────────────────────────

#[rstest::rstest]
#[tokio::test]
async fn a_fetched_catalog_becomes_the_rows_and_announces_the_load() {
    // Given an actor with an empty cell.
    let world = World::start().await;
    let recorder = world.models_recorder().await;

    // When the catalog fetch actor lands a listing.
    world.harness.publish(fetched(catalog())).await;
    let loaded = await_recorded(&recorder, 1, SETTLE).await;

    // Then the rows are in the cell, joined, and announced as fresh.
    assert_eq!(loaded.len(), 1, "exactly one ModelsLoaded");
    assert!(!loaded[0].from_cache, "a landed catalog is not from_cache");
    assert_eq!(loaded[0].count, 1);
    let rows = world.data.read().rows.clone();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].id, "openrouter/test/model");
    assert_eq!(rows[0].cache_read_price, Some(3e-7));
}

#[rstest::rstest]
#[tokio::test]
async fn a_fetched_catalog_keeps_every_text_listing_and_drops_the_rest() {
    // Given an actor with an empty cell and a catalog of one text, one
    // decision-only, and one audio listing.
    let world = World::start().await;
    let recorder = world.models_recorder().await;
    let catalog = vec![
        raw_model(
            serde_json::json!({"id": "author/chat", "architecture": {"output_modalities": ["text"]}}),
        ),
        raw_model(
            serde_json::json!({"id": "author/decider", "architecture": {"output_modalities": ["decisions"]}}),
        ),
        raw_model(
            serde_json::json!({"id": "author/asr", "architecture": {"output_modalities": ["audio"]}}),
        ),
    ];

    // When the listing lands.
    world.harness.publish(fetched(catalog)).await;
    let loaded = await_recorded(&recorder, 1, SETTLE).await;

    // Then only the text listing is a row — the market is the text table.
    assert_eq!(loaded[0].count, 1);
    let rows = world.data.read().rows.clone();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].id, "openrouter/author/chat");
}

#[rstest::rstest]
#[tokio::test]
async fn fetch_models_with_rows_held_serves_them_from_memory() {
    // Given an actor that has already received a catalog.
    let world = World::start().await;
    world.harness.publish(fetched(catalog())).await;
    let warm = world.models_recorder().await;
    await_recorded(&warm, 1, SETTLE).await;
    let asks = world.harness.spawn_recorder::<TouchCatalog>().await;

    // When the opener publishes FetchModels.
    world.harness.publish(FetchModels).await;
    let loaded = await_recorded(&warm, 1, SETTLE).await;

    // Then the held rows are served and announced as from-cache, and the
    // catalog is not touched.
    assert!(loaded[0].from_cache, "held rows are served from memory");
    assert_eq!(world.data.read().rows.len(), 1);
    jinn_testutil::wait::await_settled(&asks, Duration::from_millis(200), SETTLE).await;
    assert!(
        asks.is_empty(),
        "a held catalog must not touch the fetch actor, got: {:?}",
        asks.drain()
    );
}

#[rstest::rstest]
#[tokio::test]
async fn fetch_models_with_nothing_held_touches_the_catalog() {
    // Given an actor that has never received a catalog.
    let world = World::start().await;
    let asks = world.harness.spawn_recorder::<TouchCatalog>().await;

    // When the opener publishes FetchModels.
    world.harness.publish(FetchModels).await;
    let touched = await_recorded(&asks, 1, SETTLE).await;

    // Then one age-restricted ask goes to the fetch actor, and the cell
    // says the models are loading.
    assert_eq!(touched.len(), 1, "one touch per empty open");
    jinn_testutil::wait::await_cell(&world.data, SETTLE, |state| state.models_loading).await;
}

#[rstest::rstest]
#[tokio::test]
async fn eci_loaded_rejoins_rows_without_asking_for_a_refetch() {
    // Given an actor that received a catalog while the index was absent —
    // rows built with dead ECI fields — and a touch recorder that would
    // FAIL if hit (the re-join must not ask for anything). The catalog
    // carries a real seed joinable (Claude Sonnet 4.5, dot-vs-space).
    let world = World::start().await;
    let asks = world.harness.spawn_recorder::<TouchCatalog>().await;
    let joinable = fetched(vec![raw_model(serde_json::json!({
        "id": "anthropic/claude-sonnet-4.5",
        "pricing": {"prompt": "0.000003", "completion": "0.000015"},
        "architecture": {"output_modalities": ["text"]},
        "context_length": 100_000
    }))]);
    world.harness.publish(joinable).await;
    let before = world.data.read().rows.clone();
    assert!(
        before.iter().all(|r| r.eci.is_none()),
        "precondition: rows joined against an empty index"
    );

    // When the score actor lands the index in the cell and publishes
    // EciLoaded — the raw display-name key form the real epoch uses.
    let index = crate::eci::parse_eci_scores(crate::eci::SEED_ECI_SCORES)
        .expect("seed parses")
        .0;
    world
        .data
        .update(|d| d.eci = Some(std::sync::Arc::new(index)));
    world
        .harness
        .publish(EciLoaded {
            source: jinn_model_market_msg::EciSource::Seed,
            matched: 1,
            total: 1,
        })
        .await;

    // The ECI scores land on the cell's rows, so wait for the cell to
    // carry them. Reading the cell after a fixed sleep could happen
    // before the write, and the assertion would then prove nothing.
    jinn_testutil::wait::await_cell(&world.data, std::time::Duration::from_secs(10), |state| {
        state.rows.iter().any(|row| row.eci.is_some())
    })
    .await;

    // Then the rows in the cell carry ECI scores — and nothing was asked.
    jinn_testutil::wait::await_settled(&asks, Duration::from_millis(200), SETTLE).await;
    assert!(
        asks.is_empty(),
        "a re-join must not ask the fetch actor for anything, got: {:?}",
        asks.drain()
    );
    let after = world.data.read();
    assert!(
        after.rows.iter().any(|r| r.eci.is_some()),
        "EciLoaded must re-join the retained raw listings"
    );
}

// ── The endpoint detail ──────────────────────────────────────────────────

#[rstest::rstest]
#[tokio::test]
async fn endpoint_debounce_drops_stale_fetches() {
    // Given an actor with an empty cache and a recorder on the ask.
    let world = World::start().await;
    let recorder = world.endpoints_recorder().await;
    let asks = world
        .harness
        .spawn_recorder::<FetchOpenRouterEndpoints>()
        .await;

    // When two fetches race: seq 1 for the stale model, seq 2 for the
    // newest (the UI cell's sequence reads 2 when the debounce wakes).
    world.ui.update(|s| s.fetch_seq = 2);
    world
        .harness
        .publish(FetchEndpoints {
            model_id: "openrouter/stale/model".to_owned(),
            seq: 1,
        })
        .await;
    world
        .harness
        .publish(FetchEndpoints {
            model_id: "openrouter/test/model".to_owned(),
            seq: 2,
        })
        .await;
    let asked = await_recorded(&asks, 1, SETTLE).await;
    // Let a second ask (the stale one, wrongly kept) have every chance
    // to arrive before the count is read.
    jinn_testutil::wait::await_settled(&asks, Duration::from_millis(200), SETTLE).await;

    // Then only the newest model was asked for — one ask, naming it.
    let asked = asked.len() + asks.drain().len();
    assert_eq!(asked, 1, "only the newest ask goes out");
    // And nothing is announced as loaded until the fetch actor answers.
    assert!(
        recorder.is_empty(),
        "an ask is not a load, got: {:?}",
        recorder.drain()
    );
}

#[rstest::rstest]
#[tokio::test]
async fn equal_seq_fetch_still_asks_after_the_debounce() {
    // Given an actor whose UI sequence has not advanced since the
    // request was minted.
    let world = World::start().await;
    let asks = world
        .harness
        .spawn_recorder::<FetchOpenRouterEndpoints>()
        .await;

    // When a single fetch runs with the sequence unchanged.
    world
        .harness
        .publish(FetchEndpoints {
            model_id: "openrouter/test/model".to_owned(),
            seq: 0,
        })
        .await;
    let asked = await_recorded(&asks, 1, SETTLE).await;

    // Then the ask is sent — only strictly older sequences drop.
    assert_eq!(asked.len(), 1);
    assert_eq!(asked[0].model_id, "openrouter/test/model");
}

#[rstest::rstest]
#[tokio::test]
async fn a_fetched_detail_becomes_the_detail_page_and_is_announced() {
    // Given an actor with an empty cache.
    let world = World::start().await;
    let recorder = world.endpoints_recorder().await;

    // When the fetch actor lands one model's endpoints.
    let endpoint = serde_json::from_value(serde_json::json!({
        "provider_name": "TestUp",
        "tag": "testup",
        "prompt_price": "0.000003",
        "completion_price": "0.000015",
        "uptime_1d": 99.0
    }))
    .expect("fixture endpoint parses");
    world
        .harness
        .publish(OpenRouterEndpointsFetched {
            model_id: "openrouter/test/model".to_owned(),
            result: Ok(vec![endpoint]),
        })
        .await;
    let loaded = await_recorded(&recorder, 1, SETTLE).await;

    // Then the detail is in the cell with its rows, and announced.
    assert_eq!(loaded.len(), 1);
    assert_eq!(loaded[0].model_id, "openrouter/test/model");
    let detail = world.data.read().detail.clone().expect("detail written");
    assert_eq!(detail.model_id, "openrouter/test/model");
    assert_eq!(detail.endpoints[0].tag, "testup");
    assert_eq!(detail.endpoints[0].uptime_1d, Some(0.99));
}

#[rstest::rstest]
#[tokio::test]
async fn a_failed_detail_fetch_reports_it_and_keeps_the_standing_detail() {
    // Given an actor whose cell already carries a detail.
    let world = World::start().await;
    let standing = jinn_model_market_msg::MarketDetail {
        model_id: "openrouter/test/model".to_owned(),
        endpoints: Vec::new(),
        pinned_endpoint: None,
    };
    world.data.update(|d| {
        d.detail = Some(standing.clone());
        d.endpoints_loading = true;
    });
    let failed = world.harness.spawn_recorder::<RefreshFailed>().await;

    // When the fetch actor reports the detail fetch failed.
    world
        .harness
        .publish(OpenRouterEndpointsFetched {
            model_id: "openrouter/test/model".to_owned(),
            result: Err("HTTP 500".to_owned()),
        })
        .await;
    let reports = await_recorded(&failed, 1, SETTLE).await;

    // Then the failure is reported against the endpoints, the standing
    // detail stands, the spinner clears, and the error line is set.
    assert_eq!(reports.len(), 1);
    assert_eq!(reports[0].what, "endpoints");
    let d = world.data.read();
    assert_eq!(
        d.detail.as_ref().map(|x| x.model_id.as_str()),
        Some("openrouter/test/model")
    );
    assert!(!d.endpoints_loading, "the spinner clears on failure");
    assert!(d.last_error.is_some(), "the degraded-mode line is set");
}

#[rstest::rstest]
#[tokio::test]
async fn a_fetched_detail_for_another_model_is_written_for_that_model() {
    // Given an actor with an empty cache and two models on display
    // over time.
    let world = World::start().await;
    let recorder = world.endpoints_recorder().await;
    let endpoint = serde_json::from_value(serde_json::json!({
        "provider_name": "TestUp", "tag": "testup"
    }))
    .expect("fixture endpoint parses");

    // When the fetch actor lands the second model's detail.
    world
        .harness
        .publish(OpenRouterEndpointsFetched {
            model_id: "openrouter/other/model".to_owned(),
            result: Ok(vec![endpoint]),
        })
        .await;
    let loaded = await_recorded(&recorder, 1, SETTLE).await;

    // Then the detail page is that model's.
    assert_eq!(loaded[0].model_id, "openrouter/other/model");
    assert_eq!(
        world
            .data
            .read()
            .detail
            .as_ref()
            .map(|d| d.model_id.as_str()),
        Some("openrouter/other/model")
    );
}

// ── The refresh gesture ──────────────────────────────────────────────────

#[rstest::rstest]
fn refresh_route_action_publishes_one_force_to_each_fetch_actor() {
    // Given the popup's route table with the market rows attached, over
    // a session the popup opened on.
    let slices = Slices::new();
    let ui = seed_cell(&slices, &market_ui_slot(), MarketUiState::default());
    let data = seed_cell(&slices, &market_data_slot(), MarketDataState::default());
    let routes = jinn_slices::KeyRoutes::new();
    crate::routes::attach_market_rows(&routes, &ui, &data);
    let mut state = jinn_kernel::AppState::default();

    // When the refresh action is dispatched.
    let result = routes
        .action_for(
            &jinn_slices::DynamicIntent::new(
                jinn_model_market_msg::market_ui_scope(),
                "refresh-model-market",
                "refresh",
            ),
            jinn_slices::ActionCtx {
                state: &mut state,
                slices: &slices,
                config: jinn_slices::empty_config_layer(),
                key_bytes: Vec::new(),
            },
        )
        .expect("the popup attaches a refresh action");

    // Then the action publishes exactly one force to each fetch actor.
    assert_eq!(
        result.message_names,
        vec!["ForceRefreshCatalog", "RefreshScoresForce"]
    );
    assert_eq!(result.messages.len(), 2);
}

// ── `O`: the model-page open ─────────────────────────────────────────────

/// An opener scripted to fail — the `xdg-open`-missing shape.
struct FailingPageOpener;

impl super::PageOpener for FailingPageOpener {
    fn open(&self, url: &str) -> Result<(), Report<super::PageOpenError>> {
        Err(Report::new(super::PageOpenError)
            .attach(format!("no browser opener on this platform for {url}")))
    }

    fn name(&self) -> &'static str {
        "failing"
    }
}

/// `O` against a broken opener reports into the stamped session: one
/// `PushChatEntry`, an `Error` entry, user-facing prose naming the URL.
#[rstest::rstest]
#[tokio::test]
async fn a_failed_page_open_reports_a_chat_error_into_the_stamped_session() {
    // Given an actor whose opener always fails, and a page-open command
    // addressed to a session.
    let world = World::start_with_opener(std::sync::Arc::new(FailingPageOpener)).await;
    let session_id = jinn_core_types::SessionId::new_v5_tag("s-page-open");
    let chat = world.harness.spawn_recorder::<PushChatEntry>().await;

    // When the open is published.
    world
        .harness
        .publish(jinn_model_market_msg::OpenModelPage {
            model_id: "openrouter/a/small:free".to_owned(),
            session_id: session_id.clone(),
        })
        .await;
    let pushed = await_recorded(&chat, 1, SETTLE).await;

    // Then exactly one chat entry lands, in the addressed session, an
    // Error entry carrying the URL and the failure detail.
    assert_eq!(pushed.len(), 1, "exactly one PushChatEntry, got {pushed:?}");
    assert_eq!(pushed[0].session_id, session_id);
    let jinn_core_types::ChatEntryKind::Error(text) = &pushed[0].entry.kind else {
        panic!(
            "a failed open reports an Error entry, got {:?}",
            pushed[0].entry.kind
        );
    };
    assert!(
        text.contains("https://openrouter.ai/a/small:free"),
        "the note names the URL, got: {text}"
    );
    assert!(
        text.contains("could not open"),
        "the note is user-facing prose, got: {text}"
    );
}

/// `O` against a working opener reports nothing: the recorder drains
/// empty — silence is the success contract.
#[rstest::rstest]
#[tokio::test]
async fn a_successful_page_open_reports_nothing() {
    // Given an actor whose opener succeeds.
    let world = World::start().await;
    let chat = world.harness.spawn_recorder::<PushChatEntry>().await;

    // When the open is published and the stream settles.
    world
        .harness
        .publish(jinn_model_market_msg::OpenModelPage {
            model_id: "openrouter/a/small".to_owned(),
            session_id: jinn_core_types::SessionId::new_v5_tag("s-page-ok"),
        })
        .await;
    jinn_testutil::wait::await_settled(&chat, Duration::from_millis(200), SETTLE).await;

    // Then nothing was pushed.
    assert!(
        chat.is_empty(),
        "a successful open is silent, got: {:?}",
        chat.drain()
    );
}

// ── Reader parity: the row builder reads a listing as the deserializer does ─

#[rstest::rstest]
#[case::text(&["text"][..], true)]
#[case::decisions_only(&["decisions"][..], false)]
#[case::unknown_kind(&["audio"][..], false)]
#[case::nothing(&[][..], false)]
fn the_row_builder_gates_on_text_output(#[case] wire: &[&str], #[case] is_text: bool) {
    // Given a listing whose architecture names exactly `wire`.
    let raw = serde_json::json!({
        "id": "author/m",
        "architecture": {"output_modalities": wire}
    });
    let model: RawModel = serde_json::from_value(raw).expect("fixture parses");

    // When gating the listing.
    let got = crate::or_models::is_text_output(&model);

    // Then it is a market row exactly when it publishes text.
    assert_eq!(got, is_text);
}
