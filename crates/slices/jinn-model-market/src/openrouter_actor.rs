//! The OpenRouter market actor — the models/endpoints half of the
//! slice's data plane, and the market's **view** of the catalog.
//!
//! It performs no fetch. The model-catalog fetch actor (in
//! `jinn-provider-selection`) owns every listing request and publishes
//! what it fetched; this actor subscribes to those facts and writes
//! [`MarketDataState`] from them — the only OR-side writer of that cell.
//! `FetchModels` (the opener) and `FetchEndpoints` (the drill-in) are
//! still this actor's commands, but each only *asks*: `FetchModels`
//! serves what the cell holds and touches the catalog when the table is
//! empty; `FetchEndpoints` debounces the navigation against the UI
//! cell's `fetch_seq` and hands the surviving model to the fetch actor.
//!
//! `EciLoaded`/`ValsLoaded` are consumed here too: rows join against both
//! score indexes at build time, so when either lands after the models
//! (the common cold-open race), the handler rebuilds the rows from the
//! retained raw listings without a refetch.
//!
//! # Lock discipline
//!
//! Snapshot under the read lock → release → write the cell. Never hold a
//! cell guard across an await: the cells are `parking_lot` locks on the
//! render thread.
//!
//! # Debounce
//!
//! `FetchEndpoints` carries the UI cell's `fetch_seq` at publish time
//! (the action that mints it bumps it synchronously). The handler sleeps
//! [`ENDPOINT_DEBOUNCE`], then re-reads the UI cell's sequence and drops
//! the fetch when it advanced — a newer fetch owns the detail pane now.
//! The comparison works because the sequence lives in the shared cell,
//! not in the actor: a newer publish lands in the cell while this handler
//! sleeps, even though the actor processes messages sequentially.
//!
//! The actor never asks for detail on its own initiative: `FetchEndpoints`
//! arrives only from the table-mode drill-in ENTER.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use error_stack::Report;

use jinn_applets::browser::open_in_browser;
use jinn_kernel::common::actor_deps::{ActorDeps, BusPublish};
use jinn_model_market_msg::EciIndex;
use jinn_model_market_msg::EciLoaded;
use jinn_model_market_msg::EndpointsLoaded;
use jinn_model_market_msg::FetchEndpoints;
use jinn_model_market_msg::FetchModels;
use jinn_model_market_msg::MarketDataState;
use jinn_model_market_msg::MarketDetail;
use jinn_model_market_msg::MarketEndpointRow;
use jinn_model_market_msg::MarketUiState;
use jinn_model_market_msg::ModelsLoaded;
use jinn_model_market_msg::OpenModelPage;
use jinn_model_market_msg::RefreshFailed;
use jinn_model_market_msg::ValsIndex;
use jinn_model_market_msg::ValsLoaded;
use jinn_model_market_msg::model_page_url;
use jinn_provider::RawModel;
use jinn_provider_selection_msg::{
    FetchOpenRouterEndpoints, OpenRouterEndpointsFetched, OpenRouterModelsFetched, TouchCatalog,
};
use jinn_session_history_msg::PushChatEntry;
use jinn_slices::TypedCell;
use trouper::actor::{ActorPath, MsgHandler, ServiceActor};
use trouper::context::MsgCtx;
use trouper::registry::RegistryError;

use crate::or_endpoints::MarketEndpointInfo;
use crate::rows;

/// How long an endpoint fetch waits before comparing sequences.
///
/// Rapid `j`/`k` navigation mints one `FetchEndpoints` per row crossed;
/// only the last one should hit the network.
pub const ENDPOINT_DEBOUNCE: Duration = Duration::from_millis(250);

/// Why a model-page open could not run.
#[derive(Debug, wherror::Error)]
#[error(debug)]
pub struct PageOpenError;

/// The browser-launch seam for `O`: production wraps the applets slice's
/// `open_in_browser` (the OS default browser); tests inject a scripted
/// fake. Colocated with the actor that consumes it, after the
/// no-standalone-traits-file convention.
pub trait PageOpener: Send + Sync {
    /// Opens `url` — or `Err` carrying the debug chain for the chat
    /// note when the opener is missing or the spawn fails.
    ///
    /// # Errors
    ///
    /// Returns [`PageOpenError`] when the page could not be opened.
    fn open(&self, url: &str) -> Result<(), Report<PageOpenError>>;

    /// Returns the name of this backend for debugging.
    fn name(&self) -> &'static str;
}

/// The production opener: the OS default browser via the applets
/// slice's launcher (`xdg-open` / `open` / `cmd /c start`, detached
/// stdio so the browser outlives jinn and never paints the TUI).
pub struct DefaultPageOpener;

impl PageOpener for DefaultPageOpener {
    fn open(&self, url: &str) -> Result<(), Report<PageOpenError>> {
        // The local error keeps the seam self-contained — the fake
        // construction never depends on the applets error type.
        open_in_browser(url)
            .map_err(|report| Report::new(PageOpenError).attach(format!("{report:?}")))
    }

    fn name(&self) -> &'static str {
        "os-default"
    }
}

/// An opener that succeeds silently — the default the cache-contract
/// tests want: the caching tests publish fetch commands, never page
/// opens, and a page open that succeeded must publish nothing, so an
/// accidental `O`-handler publish shows up as an unexpected recorder
/// entry rather than a lost message.
pub struct SilentPageOpener;

impl PageOpener for SilentPageOpener {
    fn open(&self, _url: &str) -> Result<(), Report<PageOpenError>> {
        Ok(())
    }

    fn name(&self) -> &'static str {
        "silent"
    }
}

/// The OpenRouter market actor.
pub struct OpenRouterMarketActor {
    /// Runtime services (bus, paths, api keys).
    deps: ActorDeps,
    /// The data cell — the actor's write surface.
    data: TypedCell<MarketDataState>,
    /// The UI cell — read-only here, for the debounce's sequence check.
    ui: TypedCell<MarketUiState>,
    /// The browser-launch seam `O` rides — the OS default browser in
    /// production, a scripted fake in tests.
    opener: Arc<dyn PageOpener>,
    /// In-memory *raw* parsed listings with their fetch stamp — the
    /// re-join payload the score-loaded handlers need. `None` until the
    /// first `OpenRouterModelsFetched` lands.
    raw_models: Option<(Vec<RawModel>, jiff::Timestamp)>,
    /// In-memory joined models rows with their fetch stamp.
    models: Option<(Vec<jinn_model_market_msg::MarketRow>, jiff::Timestamp)>,
    /// In-memory per-model endpoint detail with fetch stamps.
    endpoints: HashMap<String, (Vec<MarketEndpointRow>, jiff::Timestamp)>,
}

/// Dependencies for [`OpenRouterMarketActor`].
#[derive(Clone)]
pub struct OpenRouterMarketActorDeps {
    /// Runtime services.
    pub deps: ActorDeps,
    /// The data cell handle (the actor writes it).
    pub data: TypedCell<MarketDataState>,
    /// The UI cell handle (read for the debounce sequence).
    pub ui: TypedCell<MarketUiState>,
    /// The browser-launch seam `O` rides; production wraps the applets
    /// launcher.
    pub opener: Arc<dyn PageOpener>,
}

impl OpenRouterMarketActorDeps {
    /// Production deps.
    #[must_use]
    pub fn production(
        deps: ActorDeps,
        data: TypedCell<MarketDataState>,
        ui: TypedCell<MarketUiState>,
    ) -> Self {
        Self {
            deps,
            data,
            ui,
            opener: Arc::new(DefaultPageOpener),
        }
    }
}

/// Static path the actor spawns at (one instance per process).
pub const OPENROUTER_MARKET_ACTOR_PATH: &str = "jinn.model_market.openrouter_actor";

impl ServiceActor for OpenRouterMarketActor {
    #[expect(
        clippy::unused_async_trait_impl,
        reason = "ServiceActor::start is async by trait contract"
    )]
    async fn init(_args: &trouper::json::Json) -> Result<Self, Report<RegistryError>> {
        // Never called: spawned via `spawn`'s init_with (typed deps
        // can't ride the JSON args). Err is the hard invariant every
        // actor's `start` carries.
        Err(Report::new(RegistryError::InvalidSpec)
            .attach("OpenRouterMarketActor spawns via init_with"))
    }
}

impl OpenRouterMarketActor {
    /// Spawns the actor onto the trouper system; subscriptions are live
    /// when this returns.
    ///
    /// `.handles` declares every consumed message and `.emits` every
    /// published one — both load-bearing: an undeclared emit is dropped
    /// silently at runtime.
    ///
    /// # Panics
    ///
    /// Panics if the actor's path is already taken — a composition bug.
    #[expect(
        clippy::needless_pass_by_value,
        reason = "port convention: spawn takes owned deps and clones into init_with"
    )]
    pub fn spawn(
        system: &trouper::system::ActorSystem,
        deps: OpenRouterMarketActorDeps,
    ) -> ActorPath {
        let path = ActorPath::new(OPENROUTER_MARKET_ACTOR_PATH);
        trouper::builder::spawn_service_builder::<Self>(system)
            .at(path.clone())
            .init_with({
                let deps = deps.clone();
                move || {
                    let deps = deps.clone();
                    Box::pin(async move { Ok(Self::build(deps)) })
                }
            })
            .handles::<FetchModels>()
            .handles::<FetchEndpoints>()
            .handles::<OpenRouterModelsFetched>()
            .handles::<OpenRouterEndpointsFetched>()
            .handles::<OpenModelPage>()
            .handles::<EciLoaded>()
            .handles::<ValsLoaded>()
            .emits::<ModelsLoaded>()
            .emits::<EndpointsLoaded>()
            .emits::<RefreshFailed>()
            .emits::<FetchOpenRouterEndpoints>()
            .emits::<TouchCatalog>()
            .emits::<PushChatEntry>()
            .mailbox(64, trouper::inbox::OverloadPolicy::Block)
            .start();
        path
    }

    /// Assembles the actor from its deps.
    #[must_use]
    fn build(deps: OpenRouterMarketActorDeps) -> Self {
        Self {
            deps: deps.deps,
            data: deps.data,
            ui: deps.ui,
            opener: deps.opener,
            raw_models: None,
            models: None,
            endpoints: HashMap::new(),
        }
    }
}

impl MsgHandler<FetchModels> for OpenRouterMarketActor {
    async fn handle(&mut self, _msg: &FetchModels, _ctx: &mut MsgCtx<'_>) {
        self.handle_fetch_models().await;
    }
}

impl MsgHandler<FetchEndpoints> for OpenRouterMarketActor {
    async fn handle(&mut self, msg: &FetchEndpoints, _ctx: &mut MsgCtx<'_>) {
        self.handle_fetch_endpoints(msg).await;
    }
}

impl MsgHandler<OpenRouterModelsFetched> for OpenRouterMarketActor {
    async fn handle(&mut self, msg: &OpenRouterModelsFetched, _ctx: &mut MsgCtx<'_>) {
        self.handle_models_fetched(&msg.raw).await;
    }
}

impl MsgHandler<OpenRouterEndpointsFetched> for OpenRouterMarketActor {
    async fn handle(&mut self, msg: &OpenRouterEndpointsFetched, _ctx: &mut MsgCtx<'_>) {
        self.handle_endpoints_fetched(msg).await;
    }
}

impl MsgHandler<OpenModelPage> for OpenRouterMarketActor {
    async fn handle(&mut self, msg: &OpenModelPage, _ctx: &mut MsgCtx<'_>) {
        self.handle_open_model_page(msg).await;
    }
}

impl MsgHandler<EciLoaded> for OpenRouterMarketActor {
    async fn handle(&mut self, _msg: &EciLoaded, _ctx: &mut MsgCtx<'_>) {
        self.handle_scores_loaded();
    }
}

impl MsgHandler<ValsLoaded> for OpenRouterMarketActor {
    async fn handle(&mut self, _msg: &ValsLoaded, _ctx: &mut MsgCtx<'_>) {
        self.handle_scores_loaded();
    }
}

impl BusPublish for OpenRouterMarketActor {
    fn bus(&self) -> &jinn_kernel::common::services::bus_service::BusService {
        &self.deps.services.bus
    }
}

impl OpenRouterMarketActor {
    /// FetchModels: serve the rows the actor holds, or — with nothing
    /// held yet — ask the catalog actor for an age-restricted pass. The
    /// rows land when `OpenRouterModelsFetched` arrives; nothing is
    /// fetched here.
    async fn handle_fetch_models(&mut self) {
        if let Some((rows, at)) = &self.models {
            let (rows, at) = (rows.clone(), *at);
            self.write_models(&rows, at);
            self.publish(ModelsLoaded {
                count: row_count(&rows),
                from_cache: true,
            })
            .await;
            return;
        }
        self.data.update(|d| d.models_loading = true);
        self.publish(TouchCatalog).await;
    }

    /// FetchEndpoints: debounce, drop stale sequences, serve caches,
    /// fetch, write the detail.
    async fn handle_fetch_endpoints(&mut self, msg: &FetchEndpoints) {
        // The debounce: yield the handler so newer publishes land in the
        // UI cell, then compare. No cell guard is held across the sleep
        // or the fetch below.
        tokio::time::sleep(ENDPOINT_DEBOUNCE).await;
        let newest = self.ui.read().fetch_seq;
        if msg.seq < newest {
            return; // a newer navigation owns the pane; drop silently
        }
        self.fetch_endpoints_for(&msg.model_id).await;
    }

    /// The endpoint-detail core: memory, else ask the catalog actor.
    /// The detail lands when `OpenRouterEndpointsFetched` names the model.
    async fn fetch_endpoints_for(&mut self, model_id: &str) {
        if let Some((detail_rows, at)) = self.endpoints.get(model_id) {
            let (detail_rows, at) = (detail_rows.clone(), *at);
            self.write_detail(model_id, detail_rows, at);
            self.publish(EndpointsLoaded {
                model_id: model_id.to_owned(),
            })
            .await;
            return;
        }

        self.data.update(|d| d.endpoints_loading = true);
        self.publish(FetchOpenRouterEndpoints {
            model_id: model_id.to_owned(),
        })
        .await;
    }

    /// OpenModelPage: build the openrouter.ai URL and spawn the OS
    /// opener. A successful launch reports nothing; a failed one is
    /// user-facing feedback, not a log line — a chat error entry rides
    /// `PushChatEntry` into the session the popup opened over (the
    /// same vehicle the applets picker's failed open uses).
    async fn handle_open_model_page(&mut self, msg: &OpenModelPage) {
        let url = model_page_url(&msg.model_id);
        if let Err(report) = self.opener.open(&url) {
            tracing::warn!(?report, "model page open failed");
            let note = format!("could not open {url} in a browser: {report:?}");
            self.publish(PushChatEntry {
                session_id: msg.session_id.clone(),
                entry: jinn_core_types::ChatEntry::error(note),
                pin: None,
            })
            .await;
        }
    }

    /// OpenRouterModelsFetched: build the rows from the fetched
    /// listings, joined against the score indexes current at build time,
    /// and write them. Every listing is retained raw for the re-join.
    async fn handle_models_fetched(&mut self, raw: &[RawModel]) {
        let (eci, vals) = self.score_snapshots();
        let rows = rows::build_rows(raw, eci.as_deref(), vals.as_deref());
        let at = jiff::Timestamp::now();
        self.raw_models = Some((raw.to_vec(), at));
        self.models = Some((rows.clone(), at));
        self.write_models(&rows, at);
        self.publish(ModelsLoaded {
            count: row_count(&rows),
            from_cache: false,
        })
        .await;
    }

    /// OpenRouterEndpointsFetched: write the detail for the model the
    /// event names when it succeeded; a failed fetch reports
    /// `RefreshFailed` and leaves the standing detail in place.
    async fn handle_endpoints_fetched(&mut self, msg: &OpenRouterEndpointsFetched) {
        match &msg.result {
            Ok(endpoints) => {
                let detail_rows: Vec<MarketEndpointRow> =
                    endpoints.iter().map(endpoint_row).collect();
                let at = jiff::Timestamp::now();
                self.endpoints
                    .insert(msg.model_id.clone(), (detail_rows.clone(), at));
                self.write_detail(&msg.model_id, detail_rows, at);
                self.publish(EndpointsLoaded {
                    model_id: msg.model_id.clone(),
                })
                .await;
            }
            Err(report) => {
                self.data.update(|d| {
                    d.endpoints_loading = false;
                    d.last_error = Some("endpoint fetch failed".to_owned());
                });
                self.publish(RefreshFailed {
                    what: "endpoints".to_owned(),
                    message: report.clone(),
                })
                .await;
            }
        }
    }

    /// `EciLoaded`/`ValsLoaded`: a score index changed under the rows —
    /// rebuild them from the retained raw listings against the fresh
    /// indexes.
    ///
    /// This is the cold-open race fix: models frequently win the race
    /// against the score downloads, and a row's score fields are
    /// decided at build time. No refetch, no emission — the rows simply
    /// become correct on the next read of the data cell. Without raw
    /// listings (nothing fetched yet) this is a no-op; the eventual
    /// `FetchModels` will join against the then-present indexes.
    fn handle_scores_loaded(&mut self) {
        let Some((raw, at)) = self.raw_models.clone() else {
            return;
        };
        let (eci, vals) = self.score_snapshots();
        let rows = rows::build_rows(&raw, eci.as_deref(), vals.as_deref());
        self.models = Some((rows, at));
        if let Some((rows, at)) = &self.models {
            self.write_models(rows, *at);
        }
    }

    /// Writes a models load into the data cell. The rows arrive
    /// pre-joined with the score indexes current at build time.
    fn write_models(&self, rows: &[jinn_model_market_msg::MarketRow], at: jiff::Timestamp) {
        self.data.update(|d| {
            d.rows = rows.to_vec();
            d.models_fetched_at = Some(at);
            d.models_loading = false;
        });
    }

    /// Writes an endpoint-detail load into the data cell.
    ///
    /// The model's seeded endpoint is stamped here rather than looked up at
    /// render: the pin lives in the registry behind `Services`, which the
    /// view cannot reach, and this is the one moment both the detail and the
    /// registry are in hand. The detail rows then mark it with the same
    /// star the endpoint picker uses.
    fn write_detail(&self, model_id: &str, endpoints: Vec<MarketEndpointRow>, at: jiff::Timestamp) {
        let pinned_endpoint = self
            .deps
            .services
            .provider_registry
            .pinned_endpoint_tag(model_id);
        self.data.update(|d| {
            d.detail = Some(MarketDetail {
                model_id: model_id.to_owned(),
                endpoints,
                pinned_endpoint,
            });
            d.endpoints_fetched_at = Some(at);
            d.endpoints_loading = false;
        });
    }

    /// Snapshots both score indexes off the data cell.
    ///
    /// The cell read is taken and dropped before any await; the `Arc`
    /// clones are cheap by construction.
    fn score_snapshots(&self) -> (Option<Arc<EciIndex>>, Option<Arc<ValsIndex>>) {
        let read = self.data.read();
        (read.eci.clone(), read.vals.clone())
    }
}

/// The models event's count, clamped to the event's `u32` field.
fn row_count(rows: &[jinn_model_market_msg::MarketRow]) -> u32 {
    u32::try_from(rows.len()).unwrap_or(u32::MAX)
}

/// Converts one fetched endpoint into the `-msg` detail row.
///
/// Uptime arrives as a percentage (`99.2`) and leaves as the fraction
/// (`0.992`) the `-msg` row documents; prices parse from their wire
/// strings, unparseable ones landing at zero rather than failing the
/// whole detail.
fn endpoint_row(ep: &MarketEndpointInfo) -> MarketEndpointRow {
    MarketEndpointRow {
        tag: ep.tag.clone(),
        provider_name: ep.provider_name.clone(),
        prompt_price: parse_or_zero(ep.prompt_price.as_deref()),
        completion_price: parse_or_zero(ep.completion_price.as_deref()),
        cache_read_price: ep
            .input_cache_read
            .as_deref()
            .and_then(|v| v.parse::<f64>().ok()),
        latency_p50_ms: ep.latency_p50_ms,
        throughput_p50: ep.throughput_p50,
        uptime_1d: ep.uptime_1d.map(|p| p / 100.0),
        quantization: ep.quantization.clone(),
        overrides: ep
            .overrides
            .iter()
            .map(|o| {
                (
                    o.min_prompt_tokens,
                    parse_or_zero(o.prompt.as_deref()),
                    parse_or_zero(o.completion.as_deref()),
                )
            })
            .collect(),
    }
}

/// Parses a wire price string, junk at zero.
fn parse_or_zero(raw: Option<&str>) -> f64 {
    raw.and_then(|v| v.parse::<f64>().ok()).unwrap_or_default()
}

// ── Tests ────────────────────────────────────────────────────────────────

#[cfg(test)]
#[path = "openrouter_actor_tests.rs"]
mod tests;
