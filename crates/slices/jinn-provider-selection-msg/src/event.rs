//! Provider events. The prompt-scan pair lives in `jinn-session-init-msg`.

use serde::{Deserialize, Serialize};

use jinn_core_types::SessionId;
use jinn_provider::ModelInfo;
use jinn_provider_config::ModelCache;

use jinn_slices::BusMessage;

/// The active provider was switched.
///
/// Emitted after a successful [`ProviderSwitch`](crate::ProviderSwitch) command.
#[derive(Debug, Clone, Serialize, Deserialize, trouper::schema::Event)]
#[schema(description = "A session switched to a new provider.")]
pub struct ProviderSwitched {
    /// The session that switched provider.
    pub session_id: SessionId,
    /// The display name of the new provider.
    pub provider_name: String,
}

impl BusMessage for ProviderSwitched {}

/// The merged model cache was written into the provider cell.
///
/// Emitted by [`crate::ProviderActor`]'s handler **strictly after**
/// `store_model_cache` lands the merged cache in the cell — on the boot
/// path (`ModelCacheLoaded`) and once at the end of a forced refresh.
/// This is the push trigger the web UI's outbound actor subscribes —
/// deliberately a distinct schema, never a re-subscription of the raw
/// fetch facts:
///
/// - `ProviderModelsFetched` is the catalog actor's own publish, so a
///   push riding it could render before the cell holds the new cache and
///   the page's re-pull would read stale rows with no correction coming.
/// - `ModelCacheLoaded` is *handled* by `ProviderActor`; emitting it
///   would loop the actor onto itself.
///
/// The payload carries one thing: `stored_at`, the write's timestamp,
/// stamped by the emitter strictly after the cell write. It is
/// provenance, not content — every consumer still renders by reading
/// the cell (or re-pulling the picker rows built from it), never from
/// the event. The subscriber carries the timestamp on its push so the
/// frame always has a body to deliver.
#[derive(Debug, Clone, Serialize, Deserialize, trouper::schema::Event)]
#[schema(description = "The merged model cache was stored in the provider cell.")]
pub struct ModelCacheStored {
    /// When the merged cache was written to the provider cell. Read
    /// provenance for signal-only consumers; never a data source.
    pub stored_at: jiff::Timestamp,
}
impl BusMessage for ModelCacheStored {}

/// Model cache loaded from disk at startup.
///
/// Emitted by boot's `ProviderInitActor` after loading the cache from disk.
/// `ProviderActor` handles this by writing the cache into the provider cell
/// and reloading picker entries.
#[derive(Debug, Clone, Serialize, Deserialize, trouper::schema::Event)]
#[schema(description = "Model cache was loaded from disk.")]
pub struct ModelCacheLoaded {
    /// The loaded model cache.
    pub cache: ModelCache,
}

impl BusMessage for ModelCacheLoaded {}

/// Force every model-catalog fetch now, regardless of age.
///
/// The kind is a Command, and it stays one: an imperative instruction
/// ("fetch it now") is not a fact about the past. This schema has
/// exactly one handler — the model-catalog fetch actor — so the route
/// resolves to that actor and the delivery is unambiguous. A second
/// declarant would route round-robin and silently lose presses.
///
/// Every refresh gesture publishes it: `<c-r>` in the model picker, the
/// decision picker, and the model market, `gmr`, and the web UI's Refresh
/// models. The actor fetches every resource it owns and publishes one
/// [`ModelsDevFetched`], [`OpenRouterModelsFetched`], and
/// [`ProviderModelsFetched`] per resource that actually fetched.
///
/// `session_id` is the session that asked, so the provider actor can
/// push the summary table to that session once every result the force
/// produced has landed. An age-restricted pass publishes no table.
#[derive(Debug, Clone, Serialize, Deserialize, trouper::schema::Command)]
#[schema(description = "Force every model-catalog fetch now, regardless of cache age.")]
pub struct ForceRefreshCatalog {
    /// The session that asked, for the summary table's routing.
    pub session_id: SessionId,
}

impl BusMessage for ForceRefreshCatalog {}

/// The models.dev reference file was fetched and rewritten.
///
/// A past-tense fact, published only after a successful fetch of
/// `models.dev.json` — never when the file stood fresh, never when the
/// fetch failed. Nothing chains off it today; it exists so the file's
/// freshness is observable on the bus, beside the OpenRouter and
/// per-provider facts below.
#[derive(Debug, Clone, Serialize, Deserialize, trouper::schema::Event)]
#[schema(description = "The models.dev reference file was fetched and rewritten.")]
pub struct ModelsDevFetched;

impl BusMessage for ModelsDevFetched {}

/// OpenRouter's `/models` listing was fetched — the whole catalog, in
/// listing order.
///
/// Published by the model-catalog fetch actor after a successful fetch
/// of OpenRouter's `/models` (the text-output listing merged with the
/// `output_modalities=decisions` query). One event serves two readers:
/// the model market writes its rows from it, and the provider actor
/// replaces the OpenRouter block's entry in `model_cache.json` with it.
///
/// Every listing rides, not only the text-output rows the market keeps:
/// the decision-model picker reads its rows off the same cache, so a
/// decision-only model would vanish between the two sources otherwise.
#[derive(Debug, Clone, Serialize, Deserialize, trouper::schema::Event)]
#[schema(description = "OpenRouter's models listing was fetched.")]
pub struct OpenRouterModelsFetched {
    /// The `providers.toml` block whose backend is OpenRouter, by name —
    /// `None` when no block is.
    pub provider: Option<String>,
    /// The listings with their pricing and architecture intact, in
    /// catalog order — what the market builds its rows from.
    pub raw: Vec<jinn_provider::RawModel>,
    /// The same listings as the provider cache records them, in catalog
    /// order — what the provider actor files under the OpenRouter block.
    pub models: Vec<ModelInfo>,
}

impl BusMessage for OpenRouterModelsFetched {}

/// One model's OpenRouter routing endpoints were fetched, or the fetch
/// failed.
///
/// Published by the model-catalog fetch actor in answer to a
/// [`FetchOpenRouterEndpoints`](crate::FetchOpenRouterEndpoints), the
/// on-demand fetch the endpoint picker and the market's detail page
/// wait on. Unlike the pass-driven resources, this one always answers —
/// a reader is showing a spinner for exactly this model, so `Err`
/// carries the reason and lets it settle rather than hang. The
/// `model_id` is the id the ask named.
#[derive(Debug, Clone, Serialize, Deserialize, trouper::schema::Event)]
#[schema(
    description = "One model's OpenRouter routing endpoints were fetched, or the fetch failed."
)]
pub struct OpenRouterEndpointsFetched {
    /// The model the endpoints belong to.
    pub model_id: String,
    /// The upstream endpoint list on success, the reason on failure.
    pub result: Result<Vec<jinn_provider::EndpointInfo>, String>,
}

impl BusMessage for OpenRouterEndpointsFetched {}

/// One provider's `/models` listing was fetched, or the fetch failed.
///
/// Published by the model-catalog fetch actor once per non-OpenRouter
/// provider block it fetched. `Ok` carries the listings; `Err` carries
/// the reason the fetch gave up (config, key, timeout, HTTP). The
/// provider actor replaces that provider's entry in `model_cache.json`
/// on `Ok` and leaves the standing entry alone on `Err`.
#[derive(Debug, Clone, Serialize, Deserialize, trouper::schema::Event)]
#[schema(description = "One provider's model listing was fetched, or its fetch failed.")]
pub struct ProviderModelsFetched {
    /// The `providers.toml` block the result belongs to, by name.
    pub provider: String,
    /// The listings on success, the failure reason otherwise.
    pub result: Result<Vec<ModelInfo>, String>,
}

impl BusMessage for ProviderModelsFetched {}

/// A forced catalog fetch began, and how many per-provider results will
/// follow it.
///
/// Published by the model-catalog fetch actor on a forced pass alone,
/// before the per-provider loop. `expected` counts the
/// [`ProviderModelsFetched`] and [`OpenRouterModelsFetched`] events the
/// pass will publish — one per non-OpenRouter block, plus one when an
/// OpenRouter block is configured. The provider actor counts the
/// results down and pushes the summary table to `session_id` once the
/// last has landed, or immediately when `expected` is zero, so the web
/// UI's Refresh models button always resolves.
#[derive(Debug, Clone, Serialize, Deserialize, trouper::schema::Event)]
#[schema(description = "A forced model-catalog fetch began; N per-provider results will follow.")]
pub struct CatalogFetchStarted {
    /// The session that asked, for the summary table's routing.
    pub session_id: SessionId,
    /// How many per-provider results the pass will publish.
    pub expected: u32,
}

impl BusMessage for CatalogFetchStarted {}
