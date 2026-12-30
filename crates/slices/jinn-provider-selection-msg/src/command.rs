//! Provider commands. The prompt-scan pair lives in `jinn-session-init-msg`.

use jinn_core_types::ModelSelection;
use jinn_core_types::SessionId;
use serde::{Deserialize, Serialize};

use jinn_slices::BusMessage;

/// Switch the active LLM provider.
///
/// Carries the target provider ID. The handler validates it against the registry,
/// swaps the factory, and emits [`ProviderSwitched`](crate::ProviderSwitched).
#[derive(Debug, Clone, Serialize, Deserialize, trouper::schema::Command)]
#[schema(description = "Switch a session's model selection.")]
pub struct ProviderSwitch {
    /// The session to switch provider for.
    pub session_id: SessionId,
    /// The model selection to switch to.
    pub provider_id: ModelSelection,
}

impl BusMessage for ProviderSwitch {}

/// Load entries for the provider/model picker.
///
/// The provider actor receives this, loads entries from the provider registry,
/// and writes them into the provider cell.
#[derive(Debug, Clone, Serialize, Deserialize, trouper::schema::Command)]
#[schema(description = "Load provider picker entries from the registry.")]
pub struct LoadProviderPickerEntries;

impl BusMessage for LoadProviderPickerEntries {}

/// The provider actor receives this, resolves the active session's model
/// backend, and either fetches the model's OpenRouter routing endpoints via
/// `list_endpoints` or — for a non-OpenRouter backend — populates a single
/// explanatory "not served via OpenRouter" row. The entries are written into
/// the provider cell's endpoint picker.
#[derive(Debug, Clone, Serialize, Deserialize, trouper::schema::Command)]
#[schema(description = "Load endpoint picker entries for the active model.")]
pub struct LoadEndpointPickerEntries;

impl BusMessage for LoadEndpointPickerEntries {}

/// Force-refresh the OpenRouter endpoint picker entries for the active model,
/// bypassing the in-memory cache (used by the `<c-r>` keybind).
#[derive(Debug, Clone, Serialize, Deserialize, trouper::schema::Command)]
#[schema(description = "Force-refresh endpoint picker entries, bypassing the cache.")]
pub struct RefreshEndpointPickerEntries;

impl BusMessage for RefreshEndpointPickerEntries {}

/// The user chose a model-wide default in the OpenRouter endpoint picker
/// (or the model market's detail table): `<c-enter>`.
///
/// The seed is a per-model value in `providers.toml`, not session state: the
/// provider actor persists a `[[endpoint_defaults]]` row for `model` and then
/// writes it back into the registry it holds. A `None` `tag` is the
/// auto-route sentinel and removes the row.
///
/// The route action cannot do this itself — an `ActionCtx` carries only app
/// state, slices, and the config layer, never `Services` — so confirming
/// publishes this command and the actor performs the write. The same key
/// also routes the session, which is [`SetSessionEndpoint`]'s half of the
/// gesture.
#[derive(Debug, Clone, Serialize, Deserialize, trouper::schema::Command)]
#[schema(description = "Persist the chosen OpenRouter routing endpoint as a per-model default.")]
pub struct SetEndpointDefault {
    /// Full model id the choice applies to (`{provider}/{model}`).
    pub model: String,
    /// The routing tag to seed, or `None` to return the model to auto-route.
    pub tag: Option<String>,
}

impl BusMessage for SetEndpointDefault {}

/// Route one session through a chosen OpenRouter endpoint.
///
/// This is the session's own route — the override dispatch prefers over the
/// model's seed, for as long as the session is on the model the route was
/// chosen on. `None` clears the override, so the session follows each
/// model's seed again. The provider actor applies it to the named session by
/// id, for the model that session is on, and persists it.
///
/// The model market publishes this *after* the [`ProviderSwitch`] it sends
/// for the same key: the switch is asynchronous, and a route written before
/// it landed would attach to the previous model's profile. The endpoint
/// picker has no switch in flight, so its `<enter>` writes the active
/// session's override itself; the market's two confirms are this command's
/// callers.
#[derive(Debug, Clone, Serialize, Deserialize, trouper::schema::Command)]
#[schema(description = "Route the named session through a chosen OpenRouter endpoint.")]
pub struct SetSessionEndpoint {
    /// The session to route.
    pub session_id: SessionId,
    /// The routing tag to route through, or `None` to follow the model's seed.
    pub tag: Option<String>,
}

impl BusMessage for SetSessionEndpoint {}

/// Fetch one model's OpenRouter routing endpoints.
///
/// The catalog fetch actor performs the request and publishes
/// [`OpenRouterEndpointsFetched`](crate::OpenRouterEndpointsFetched);
/// the model market writes its detail page from that event. The market
/// publishes this after its own debounce has settled on a model, so
/// `model_id` is the one request the navigation landed on.
#[derive(Debug, Clone, Serialize, Deserialize, trouper::schema::Command)]
#[schema(description = "Fetch one model's OpenRouter routing endpoints.")]
pub struct FetchOpenRouterEndpoints {
    /// Full model id (`openrouter/{author}/{slug}[:variant]`).
    pub model_id: String,
}

impl BusMessage for FetchOpenRouterEndpoints {}

/// Ask for an age-restricted catalog pass.
///
/// The same rule the three shared events trigger — fetch only a resource
/// never fetched or 7 days old or older, publish only for what fetched —
/// reached from a surface that has no fact of its own to emit. The model
/// market's opener publishes it when its table is empty; a warm catalog
/// makes it a no-op.
#[derive(Debug, Clone, Serialize, Deserialize, trouper::schema::Command)]
#[schema(description = "Run an age-restricted model-catalog pass.")]
pub struct TouchCatalog;

impl BusMessage for TouchCatalog {}
