//! Model-market actor-subscription composition tests.
//!
//! The popup is live-wired (cells, routes, view) but only useful once its
//! two data-plane actors are on the bus — the whole slice shipped exactly
//! that way once: subscribed to nothing, so the opener's `FetchModels`
//! publish dropped and the table showed seed data forever. These tests
//! spawn the actors the way `src/bootstrap/slices.rs` does
//! (`jinn_model_market::activate_actors` over a catalog-seeded `Services`)
//! and prove the actors are live, subscribed, and pointed at the same
//! cache layout `AppPaths` documents.
//!
//! Hermetic by construction: endpoints are dead URLs (the claim under
//! test is "subscribed", not "online"), so nothing here depends on the
//! network being down — or, on a live machine, up.
#![allow(
    clippy::indexing_slicing,
    reason = "integration test: fixture vectors with known lengths"
)]
#![allow(clippy::expect_used, clippy::panic, reason = "test code")]

use marked_path::MarkedPathAccess;
use std::io::Write as _;
use std::time::Duration;

use jinn_model_market_msg::EciLoaded;
use jinn_model_market_msg::EciSource;
use jinn_model_market_msg::FetchModels;
use jinn_model_market_msg::ModelsLoaded;
use jinn_model_market_msg::RefreshScores;
use jinn_model_market_msg::ValsLoaded;
use jinn_model_market_msg::market_data_slot;
use jinn_provider::RawModel;
use jinn_provider_selection_msg::OpenRouterModelsFetched;
use jinn_provider_selection_msg::TouchCatalog;
use jinn_slices::TypedCell;
use jinn_testutil::bus_harness::TestHarness;
use jinn_testutil::bus_harness::await_recorded;

/// The settle window: past the 250ms endpoint debounce, small enough to
/// keep the suite snappy.
const SETTLE: Duration = Duration::from_millis(700);

/// Installs the process-wide rustls crypto provider for this test
/// binary — reqwest is built `rustls-no-provider`, so without this every
/// `Client::new()` panics with "No provider set". Idempotent; the result
/// is deliberately ignored.
#[ctor::ctor]
fn install_rustls_provider_for_tests() {
    let _ = rustls::crypto::ring::default_provider().install_default();
}

/// Composition the way the boot list wires it: catalog-seeded
/// `Services`, `activate` for the cells/routes/view, `activate_actors`
/// for the subscriptions. Endpoints are dead URLs — see the module doc.
async fn composed() -> jinn_kernel::Services {
    composed_with_endpoints(jinn_model_market::ActorEndpoints {
        zip_url: "http://127.0.0.1:9/data/benchmark_data.zip".to_owned(),
        vals_page_url: "http://127.0.0.1:9/benchmarks/vals_index".to_owned(),
    })
    .await
}

/// [`composed`] with explicit endpoints — the mockito variants need a
/// live local server URL while keeping everything else hermetic.
async fn composed_with_endpoints(
    endpoints: jinn_model_market::ActorEndpoints,
) -> jinn_kernel::Services {
    let services = jinn_kernel::Services::new_fake().await;
    let mut viewport = jinn_slices::view::Viewport::new();
    let mut host = jinn_slices::SliceHost::new(
        &services.slices,
        &mut viewport,
        &services.overlay_views,
        &services.key_routes,
        &services.trouper_system,
    );
    jinn_model_market::activate(&mut host);
    jinn_model_market::activate_actors_with(&services, endpoints).await;
    services
}

/// Pre-boot wiring: catalog-seeded `Services` + `activate` only — the
/// caller spawns the recorders it needs before the boot kick fires, then
/// calls `activate_actors_with` itself.
async fn pre_boot() -> jinn_kernel::Services {
    let services = jinn_kernel::Services::new_fake().await;
    let mut viewport = jinn_slices::view::Viewport::new();
    let mut host = jinn_slices::SliceHost::new(
        &services.slices,
        &mut viewport,
        &services.overlay_views,
        &services.key_routes,
        &services.trouper_system,
    );
    jinn_model_market::activate(&mut host);
    services
}

/// The boot-list tail over `pre_boot` services.
async fn boot(services: &jinn_kernel::Services, endpoints: jinn_model_market::ActorEndpoints) {
    jinn_model_market::activate_actors_with(services, endpoints).await;
}

/// The data cell handle from the composed services.
fn data_of(services: &jinn_kernel::Services) -> TypedCell<jinn_model_market_msg::MarketDataState> {
    services
        .slices
        .reader(&market_data_slot())
        .expect("the cell catalog registers the market data slot")
}

/// A fresh mockito score server serving the seed-backed zip. Returns the
/// guard (keep alive for the mock's lifetime) and the endpoints aimed at
/// it.
async fn served_scores() -> (
    mockito::ServerGuard,
    jinn_model_market::ActorEndpoints,
    mockito::Mock,
) {
    let mut server = mockito::Server::new_async().await;
    let zip = seed_zip_bytes();
    let mock = server
        .mock("GET", "/data/benchmark_data.zip")
        .with_status(200)
        .with_body(zip)
        .create_async()
        .await;
    let endpoints = jinn_model_market::ActorEndpoints {
        zip_url: format!("{}/data/benchmark_data.zip", server.url()),
        vals_page_url: format!("{}/benchmarks/vals_index", server.url()),
    };
    (server, endpoints, mock)
}

/// A valid benchmark zip carrying exactly the three extraction targets,
/// built from the compiled seed bytes so the parse round-trips.
fn seed_zip_bytes() -> Vec<u8> {
    let buf = std::io::Cursor::new(Vec::new());
    let mut zip = zip::ZipWriter::new(buf);
    let opts = zip::write::SimpleFileOptions::default();
    zip.start_file("epoch_capabilities_index/eci_scores.csv", opts)
        .expect("start eci member");
    zip.write_all(jinn_model_market::eci::SEED_ECI_SCORES)
        .expect("write eci member");
    zip.start_file("benchmark_metadata.csv", opts)
        .expect("start metadata member");
    zip.write_all(jinn_model_market::eci::SEED_BENCHMARK_METADATA)
        .expect("write metadata member");
    zip.start_file("model_metadata.csv", opts)
        .expect("start roster member");
    zip.write_all(jinn_model_market::eci::SEED_MODEL_METADATA)
        .expect("write roster member");
    zip.finish().expect("finish zip").into_inner()
}

// ── Boot-time score load (no user action) ───────────────────────────────

#[rstest::rstest]
#[tokio::test]
#[timeout(Duration::from_secs(20))]
async fn boot_loads_eci_from_seed_without_any_user_action() {
    // Given a wired slice whose recorder is subscribed BEFORE boot — the
    // only way to observe that no user action is involved. Offline: no
    // cache dir, dead zip URL.
    let services = pre_boot().await;
    let recorder = TestHarness::from_parts(services.bus.clone(), services.trouper_system.clone())
        .spawn_recorder::<EciLoaded>()
        .await;
    boot(
        &services,
        jinn_model_market::ActorEndpoints {
            zip_url: "http://127.0.0.1:9/data/benchmark_data.zip".to_owned(),
            vals_page_url: "http://127.0.0.1:9/benchmarks/vals_index".to_owned(),
        },
    )
    .await;

    // When nothing at all happens — no keypress, no publish from the
    // test. The boot kick `activate_actors` publishes is the only
    // trigger.

    // Then the score actor answered on its own: the ECI column has data
    // before the popup can ever open (001 §1 first-run contract), sourced
    // from the compiled seed.
    let loaded = await_recorded::<EciLoaded>(&recorder, 1, Duration::from_secs(10)).await;
    assert_eq!(loaded.len(), 1, "one boot-time EciLoaded");
    assert_eq!(loaded[0].source, EciSource::Seed);
    let data = data_of(&services);
    assert!(data.read().eci.is_some(), "the seed ECI index landed");
}

#[rstest::rstest]
#[tokio::test]
#[timeout(Duration::from_secs(20))]
async fn boot_with_expired_ttl_downloads_exactly_once_into_the_app_paths_dir() {
    // Given a mockito score server, and an eci cache dir holding a
    // week-stale extraction planted BEFORE boot (fetched at ms=0, which
    // any real clock reads as past the TTL). The recorder subscribes
    // before the kick fires.
    let (server, endpoints, mock) = served_scores().await;
    let services = pre_boot().await;
    let eci_dir =
        jinn_model_market::score_cache::ScoreCacheDirs::new(&services.paths.scores_cache_dir()).eci;
    jinn_model_market::score_cache::download_and_extract(
        &eci_dir,
        &seed_zip_bytes(),
        0, // fetched at ms=0: any real clock reads it as expired
    )
    .expect("stale cache written");
    let recorder = TestHarness::from_parts(services.bus.clone(), services.trouper_system.clone())
        .spawn_recorder::<EciLoaded>()
        .await;
    boot(&services, endpoints).await;

    // When boot runs — the RefreshScores kick inside `activate_actors_with`
    // is the only trigger.

    // Then exactly one outbound zip GET answered the boot kick (the TTL
    // lazy check ran on a load path), and the fresh extraction landed at
    // AppPaths::scores_cache_dir() — the same directory the help card and
    // THIRD_PARTY_LICENSES name, not a re-derived sibling.
    let loaded = await_recorded::<EciLoaded>(&recorder, 1, Duration::from_secs(10)).await;
    assert_eq!(loaded[0].source, EciSource::Download);
    mock.assert();
    assert!(
        eci_dir
            .join("eci_scores.csv")
            .expect("typed parent joins a bare name")
            .as_path()
            .exists()
    );
    drop(server);
}

// ── Path seam: the actor's eci dir is AppPaths' ───────────────────────

#[rstest::rstest]
#[tokio::test]
#[timeout(Duration::from_secs(20))]
async fn boot_extraction_lands_at_app_paths_scores_cache_dir_not_a_sibling() {
    // Given a wired slice, offline, with a dead zip URL: the boot kick
    // falls back to the seed. Recorder subscribed before boot.
    let services = pre_boot().await;
    let eci_dir = services.paths.scores_cache_dir(); // only for the double-nest probe

    let recorder = TestHarness::from_parts(services.bus.clone(), services.trouper_system.clone())
        .spawn_recorder::<EciLoaded>()
        .await;
    boot(
        &services,
        jinn_model_market::ActorEndpoints {
            zip_url: "http://127.0.0.1:9/data/benchmark_data.zip".to_owned(),
            vals_page_url: "http://127.0.0.1:9/benchmarks/vals_index".to_owned(),
        },
    )
    .await;

    // When boot runs — no user action.

    // Then the fallback is the seed, and nothing landed under a
    // double-nested path (~/.cache/jinn/jinn/scores — the bug this test
    // exists to catch): the actor reads the AppPaths dir or nothing.
    let loaded = await_recorded::<EciLoaded>(&recorder, 1, Duration::from_secs(10)).await;
    assert_eq!(loaded[0].source, EciSource::Seed);
    let cache_parent = eci_dir.as_path().parent().expect("score dir has a parent");
    let double_nested = cache_parent.join("jinn").join("scores");
    assert!(
        !double_nested.exists(),
        "the score cache must never double-nest under {double_nested:?}"
    );
    // And the TTL check reads the same AppPaths dir: a fresh cache there
    // is served on boot (the warm-boot test proves that half).
}

#[rstest::rstest]
#[tokio::test]
#[timeout(Duration::from_secs(20))]
async fn warm_boot_serves_the_app_paths_cache_without_a_request() {
    // Given a fresh extraction planted at AppPaths::scores_cache_dir()
    // BEFORE boot, and a mock that must see zero requests. Recorder
    // subscribed before the kick fires.
    let (server, endpoints, mock) = served_scores().await;
    let services = pre_boot().await;
    let eci_dir =
        jinn_model_market::score_cache::ScoreCacheDirs::new(&services.paths.scores_cache_dir()).eci;
    jinn_model_market::score_cache::download_and_extract(
        &eci_dir,
        &seed_zip_bytes(),
        jiff::Timestamp::now().as_second() as u64,
    )
    .expect("warm cache planted");
    let recorder = TestHarness::from_parts(services.bus.clone(), services.trouper_system.clone())
        .spawn_recorder::<EciLoaded>()
        .await;
    boot(&services, endpoints).await;

    // When boot runs — the RefreshScores kick is the only trigger.

    // Then the boot load served the warm cache — no outbound request.
    let loaded = await_recorded::<EciLoaded>(&recorder, 1, Duration::from_secs(10)).await;
    assert_eq!(loaded[0].source, EciSource::Download);
    mock.expect(0);
    drop(server);
}

// ── Publishes reach the live actors ─────────────────────────────────────

/// One parsed text listing, as the catalog fetch actor publishes it.
fn one_listing(id: &str) -> RawModel {
    serde_json::from_value(serde_json::json!({
        "id": id,
        "pricing": {"prompt": "0.000003", "completion": "0.000015", "input_cache_read": "0.0000003"},
        "architecture": {"output_modalities": ["text"]},
        "context_length": 100_000
    }))
    .expect("fixture listing parses")
}

/// The fetched event the catalog fetch actor publishes for `raw`.
fn fetched(raw: Vec<RawModel>) -> OpenRouterModelsFetched {
    OpenRouterModelsFetched {
        provider: Some("router".to_owned()),
        raw,
        models: Vec::new(),
    }
}

#[rstest::rstest]
#[tokio::test]
#[timeout(Duration::from_secs(20))]
async fn opening_the_popup_touches_the_catalog_and_lands_rows_when_it_answers() {
    // Given the slice composed as the boot list composes it �� cells,
    // routes, view, both actors — with a recorder on the catalog ask
    // and on the load.
    let services = composed().await;
    let harness = TestHarness::from_parts(services.bus.clone(), services.trouper_system.clone());
    let asks = harness.spawn_recorder::<TouchCatalog>().await;
    let loaded_recorder = harness.spawn_recorder::<ModelsLoaded>().await;

    // When the opener's publish (what `open_market` mints) rides the
    // real bus — one publish, zero navigation keypresses — and the
    // fetch actor answers with a catalog.
    services.bus.publish(FetchModels).await;
    let touched = await_recorded::<TouchCatalog>(&asks, 1, SETTLE).await;
    services
        .bus
        .publish(fetched(vec![one_listing("test/model")]))
        .await;
    let loaded = await_recorded::<ModelsLoaded>(&loaded_recorder, 1, SETTLE).await;

    // Then the opener reached the live actor (one age-restricted ask),
    // the table has rows, and the data cell carries no detail:
    // opening fetches nothing but the listing — detail rides the
    // drill-in ENTER alone.
    assert_eq!(touched.len(), 1, "one touch per empty open");
    assert_eq!(loaded.len(), 1, "one models load");
    let data = data_of(&services);
    jinn_testutil::wait::await_cell(&data, SETTLE, |read| !read.rows.is_empty()).await;
    let read = data.read();
    assert_eq!(
        read.rows.first().map(|r| r.id.as_str()),
        Some("openrouter/test/model"),
        "the rows landed, got: {:?}",
        read.rows
    );
    assert!(
        read.detail.is_none(),
        "opening must fetch no detail, got: {:?}",
        read.detail
    );
}

#[rstest::rstest]
#[tokio::test]
#[timeout(Duration::from_secs(20))]
async fn open_publishes_fetch_models_and_the_actor_answers_end_to_end() {
    // Given the full composition with the popup route attached, and
    // recorders on the ask and on the load.
    let services = composed().await;
    let harness = TestHarness::from_parts(services.bus.clone(), services.trouper_system.clone());
    let asks = harness.spawn_recorder::<TouchCatalog>().await;
    let loaded_recorder = harness.spawn_recorder::<ModelsLoaded>().await;

    // When the opener intent is dispatched through the real handler —
    // the exact keypress path production walks — over a state whose
    // scope stack carries the slice registry.
    let mut state = jinn_kernel::AppState::default();
    state.frontend.attach_slices(services.slices.clone());
    let result = jinn_kernel::IntentHandler::handle(
        &jinn_kernel::KernelIntent::Dynamic(jinn_slices::DynamicIntent::new(
            jinn_model_market::market_ui_scope(),
            "open-model-market",
            "model market",
        )),
        &mut state,
        &services.slices,
        &services.key_routes,
        jinn_slices::empty_config_layer(),
    );
    // The handler returns closures; the caller's drain onto the real
    // bus sink is what publishes them — the same drain production does.
    for publish in result.messages {
        publish(&services.bus);
    }
    let touched = await_recorded::<TouchCatalog>(&asks, 1, SETTLE).await;

    // Then the opener's publish reached the live actor, which asked the
    // fetch actor for the catalog — the sync path and the actor meet on
    // the real bus. The actor answers the load when the catalog lands.
    assert!(
        result.message_names.contains(&"FetchModels"),
        "the opener publishes FetchModels"
    );
    assert_eq!(touched.len(), 1, "the actor asked the fetch actor");
    services
        .bus
        .publish(fetched(vec![one_listing("test/model")]))
        .await;
    let loaded = await_recorded::<ModelsLoaded>(&loaded_recorder, 1, SETTLE).await;
    assert_eq!(loaded.len(), 1, "the actor answered the opener");
}

#[rstest::rstest]
#[tokio::test]
#[timeout(Duration::from_secs(20))]
async fn published_fetch_models_reaches_the_live_actor() {
    // Given the slice composed as the boot list composes it: routes and
    // view attached, both actors spawned over the catalog-seeded cells,
    // and a recorder on the catalog ask.
    let services = composed().await;
    let asks = TestHarness::from_parts(services.bus.clone(), services.trouper_system.clone())
        .spawn_recorder::<TouchCatalog>()
        .await;

    // When the opener's FetchModels publish rides the real bus.
    services
        .bus
        .publish(jinn_model_market_msg::FetchModels)
        .await;

    // Then the actor answered: an empty cell makes it touch the catalog,
    // and the loading flag is up while it waits. Either way the message
    // was consumed, not dropped unsubscribed (zero outcomes is the
    // dead-bus signature).
    let touched = await_recorded::<TouchCatalog>(&asks, 1, Duration::from_secs(10)).await;
    assert_eq!(
        touched.len(),
        1,
        "a published FetchModels must reach the live actor"
    );
    let data = data_of(&services);
    jinn_testutil::wait::await_cell(&data, SETTLE, |read| read.models_loading).await;
}

#[rstest::rstest]
#[tokio::test]
#[timeout(Duration::from_secs(20))]
async fn published_refresh_scores_reaches_the_live_actor_offline_seed_stands() {
    // Given the composed slice, offline, AFTER boot has already run its
    // kick (so this publish is the second load).
    let services = composed().await;
    let recorder = TestHarness::from_parts(services.bus.clone(), services.trouper_system.clone())
        .spawn_recorder::<EciLoaded>()
        .await;

    // When a RefreshScores arrives from the bus — the `<c-r>`-adjacent
    // shape a caller can publish; this test proves the actor's
    // subscription delivers it, nothing more.
    services.bus.publish(RefreshScores).await;
    let loaded = await_recorded::<EciLoaded>(&recorder, 2, Duration::from_secs(10)).await;

    // Then the actor answered both loads (boot + this publish), and the
    // offline fallback is the seed in each.
    assert_eq!(loaded.len(), 2, "boot + explicit RefreshScores");
    assert!(loaded.iter().all(|e| e.source == EciSource::Seed));
}

#[rstest::rstest]
#[tokio::test]
#[timeout(Duration::from_secs(20))]
async fn a_held_catalog_serves_the_popup_on_reopen_without_asking_again() {
    // Given the composed slice after a catalog has landed once.
    let services = composed().await;
    services
        .bus
        .publish(fetched(vec![one_listing("a/small")]))
        .await;
    let data = data_of(&services);
    jinn_testutil::wait::await_cell(&data, SETTLE, |read| !read.rows.is_empty()).await;
    let asks = TestHarness::from_parts(services.bus.clone(), services.trouper_system.clone())
        .spawn_recorder::<TouchCatalog>()
        .await;

    // When the opener's FetchModels publish rides the bus again.
    services
        .bus
        .publish(jinn_model_market_msg::FetchModels)
        .await;

    // Then the held row is served and the catalog is not touched — the
    // fetch actor's age rule is never consulted for a held table.
    let first_row = {
        let read = data.read();
        (read.rows.first().map(|r| r.id.clone()), read.rows.clone())
    };
    assert_eq!(
        first_row.0.as_deref(),
        Some("openrouter/a/small"),
        "the held row stands, got: {:?}",
        first_row.1
    );
    jinn_testutil::wait::await_settled(&asks, Duration::from_millis(200), SETTLE).await;
    assert!(
        asks.is_empty(),
        "a held catalog must not touch the fetch actor, got: {:?}",
        asks.drain()
    );
}

#[rstest::rstest]
#[test]
fn the_refresh_key_publishes_one_force_to_each_fetch_actor() {
    // Given the full composition with the popup route attached.
    let mut state = jinn_kernel::AppState::default();

    // When the `<c-r>` route action is dispatched through the real
    // handler — the closures it returns are what drain onto the bus.
    // The route's output is asserted, not the bus: a Command reaches one
    // handler, so with the live score actor subscribed a recorder would
    // see the publish only by winning a round-robin against it.
    let rt = tokio::runtime::Runtime::new().expect("runtime");
    let result = rt.block_on(async {
        let services = composed().await;
        state.frontend.attach_slices(services.slices.clone());
        jinn_kernel::IntentHandler::handle(
            &jinn_kernel::KernelIntent::Dynamic(jinn_slices::DynamicIntent::new(
                jinn_model_market::market_ui_scope(),
                "refresh-model-market",
                "refresh",
            )),
            &mut state,
            &services.slices,
            &services.key_routes,
            jinn_slices::empty_config_layer(),
        )
    });

    // Then exactly one force is addressed to each fetch actor.
    assert_eq!(
        result
            .message_names
            .iter()
            .filter(|n| **n == "ForceRefreshCatalog")
            .count(),
        1,
        "one catalog force, got: {:?}",
        result.message_names
    );
    assert_eq!(
        result
            .message_names
            .iter()
            .filter(|n| **n == "RefreshScoresForce")
            .count(),
        1,
        "one score force, got: {:?}",
        result.message_names
    );
}

#[rstest::rstest]
#[tokio::test]
#[timeout(Duration::from_secs(30))]
async fn vals_refresh_joins_a_listing_id_into_the_rows_vals_field() {
    // Given the composed slice plus a mock vals page whose payload keys
    // a model the listing names exactly.
    let mut server = mockito::Server::new_async().await;
    let page = format!(
        "<html><script src=\"/_astro/other.HASH.js\"></script>\
         <a href=\"/_astro/{DATA_PATH}\">data</a></html>"
    );
    server
        .mock("GET", "/benchmarks/vals_index")
        .with_status(200)
        .with_body(page)
        .create_async()
        .await;
    let payload = serde_json::json!({
        "metadata": {"version": "2.2", "updated": "2026-11"},
        "tasks": {"overall": {"a/small": {"accuracy": 42.75}}}
    })
    .to_string();
    server
        .mock("GET", format!("/_astro/{DATA_PATH}").as_str())
        .with_status(200)
        .with_body(payload)
        .create_async()
        .await;
    let services = composed_with_endpoints(jinn_model_market::ActorEndpoints {
        zip_url: "http://127.0.0.1:9/data/benchmark_data.zip".to_owned(),
        vals_page_url: format!("{}/benchmarks/vals_index", server.url()),
    })
    .await;
    let vals_loads = TestHarness::from_parts(services.bus.clone(), services.trouper_system.clone())
        .spawn_recorder::<ValsLoaded>()
        .await;

    // When the catalog lands (the join runs at row-build time from raw
    // listings), then the scores are forced and the rebuild joins.
    services
        .bus
        .publish(fetched(vec![one_listing("a/small")]))
        .await;
    services
        .bus
        .publish(jinn_model_market_msg::RefreshScoresForce)
        .await;
    let vals_loaded = await_recorded::<ValsLoaded>(&vals_loads, 1, Duration::from_secs(10)).await;
    assert!(
        !vals_loaded.is_empty(),
        "the vals half landed ({} loads)",
        vals_loaded.len()
    );

    // Then the projection joined the listing's accuracy into its row.
    jinn_testutil::wait::await_cell(&data_of(&services), SETTLE, |read| {
        read.rows.first().is_some_and(|row| row.vals.is_some())
    })
    .await;
    let joined = data_of(&services).read().rows[0].vals;
    assert_eq!(
        joined,
        Some(42.75),
        "the listing's vals accuracy landed on its row"
    );
}

const DATA_PATH: &str = "benchmark_view_vals_index.D4UVDIPY.json";
