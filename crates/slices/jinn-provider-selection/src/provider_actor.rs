//! Provider actor — applies model switches, merges model caches, and
//! loads picker entries.
//!
//! Subscribes to provider-related commands and events, writes the
//! provider cell (model cache, alloy mode, endpoint fetch state) and the
//! provider/endpoint picker fields (the picker render/navigation surface
//! on `FrontendState`), and emits events for other actors to react to.
//!
//! # State ownership
//!
//! This actor **owns** the provider cell
//! ([`ProviderCell`](jinn_provider_selection_msg::ProviderCell)) and is
//! the writer of the provider/endpoint picker `SelectionState`s on
//! `FrontendState` (the IntentHandler is the exempt sync writer for
//! navigation).
//!
//! # Lock discipline
//!
//! All handlers follow the same pattern: snapshot what is needed under
//! the state read lock → release → mutate the cell → then emit. Never
//! hold a lock during emission, and never hold the state guard across
//! the async endpoint fetch.

use error_stack::Report;
use jinn_core_types::model_selection::ModelSelection;
use jinn_kernel::common::actor_deps::{ActorDeps, BusPublish};
use jinn_kernel::common::state::State;
use jinn_provider_config::ModelCache;
use jinn_provider_config::ProviderRegistry;
use jinn_provider_config::{
    InputModalities, Modality, ModelInfo, OutputModalities, ProvidersConfig,
};
use jinn_provider_selection_msg::endpoint::EndpointEntry;
use jinn_provider_selection_msg::{
    CatalogFetchStarted, FetchOpenRouterEndpoints, LoadEndpointPickerEntries,
    LoadProviderPickerEntries, ModelCacheLoaded, ModelCacheStored, OpenRouterEndpointsFetched,
    OpenRouterModelsFetched, ProviderCell, ProviderModelsFetched, ProviderSwitch, ProviderSwitched,
    RefreshEndpointPickerEntries, SetEndpointDefault, SetSessionEndpoint,
};
use trouper::actor::{ActorPath, MsgHandler, ServiceActor};
use trouper::context::MsgCtx;
use trouper::registry::RegistryError;

use crate::endpoint_loader::{
    OwnedRouteMarkers, build_endpoint_entries, resolve_openrouter_target,
    unavailable_endpoint_entries,
};

/// The provider actor.
///
/// Subscribes to provider-related commands, mutates the provider cell and
/// the picker fields, and emits events via the bus.
pub struct ProviderActor {
    /// Shared application state.
    state: State,
    /// Runtime services (provider registry, API keys, LLM service factory).
    deps: ActorDeps,
    /// The provider cell — the shared model-cache + endpoint-fetch payload.
    provider_cell: jinn_slices::TypedCell<ProviderCell>,
    /// The endpoint picker's cell — where a completed fetch publishes its
    /// rows. The picker is slice-owned, so this is the only place the entry
    /// list lives; there is no kernel-side mirror to keep in step.
    endpoint_picker_cell:
        jinn_slices::cell::TypedCell<jinn_provider_selection_msg::endpoint::EndpointPickerState>,
    /// The model picker's cell — where each load publishes its rows. Slice-owned
    /// like the endpoint picker's, so there is no kernel-side mirror.
    provider_picker_cell:
        jinn_slices::cell::TypedCell<jinn_provider_selection_msg::ProviderPickerState>,
    /// In-memory, per-model cache of OpenRouter routing endpoints for the
    /// application's lifetime (not persisted to disk). Keyed by resolved model
    /// id; value is the parsed upstream list plus the fetch timestamp. The
    /// picker serves from this on open and re-fetches on-demand via `<c-r>`.
    endpoints_cache:
        std::collections::HashMap<String, (Vec<jinn_provider::EndpointInfo>, jiff::Timestamp)>,
    /// The model whose endpoint fetch is in flight, if any, with the
    /// markers its rows will be built from. The catalog fetch actor
    /// performs the request; the rows land when its event names this model.
    pending_endpoint_model: Option<(String, OwnedRouteMarkers)>,
    /// A forced catalog fetch in progress: the session to report to, the
    /// per-provider results landed so far, and how many are still owed.
    /// The summary table is pushed once the last result lands.
    forced_fetch: Option<ForcedFetch>,
}

/// One forced catalog fetch as the provider actor tracks it.
#[derive(Debug, Clone)]
struct ForcedFetch {
    /// The session that asked, for the summary table's routing.
    session_id: jinn_core_types::SessionId,
    /// Each per-provider result the force produced, in landing order.
    results: Vec<(String, Result<usize, String>)>,
    /// How many per-provider results are still owed.
    pending: u32,
}

/// Dependencies for [`ProviderActor`].
#[derive(Clone)]
pub struct ProviderActorDeps {
    /// Shared application state.
    pub state: State,
    /// Actor dependencies (services including bus).
    pub deps: ActorDeps,
    /// The provider cell handle.
    pub provider_cell: jinn_slices::TypedCell<ProviderCell>,
    /// The endpoint picker's cell handle.
    pub endpoint_picker_cell:
        jinn_slices::cell::TypedCell<jinn_provider_selection_msg::endpoint::EndpointPickerState>,
    /// The model picker's cell handle.
    pub provider_picker_cell:
        jinn_slices::cell::TypedCell<jinn_provider_selection_msg::ProviderPickerState>,
}

impl ServiceActor for ProviderActor {
    #[expect(
        clippy::unused_async_trait_impl,
        reason = "ServiceActor::start is async by trait contract"
    )]
    async fn init(_args: &trouper::json::Json) -> Result<Self, Report<RegistryError>> {
        // Never called: spawned via `spawn`'s init_with (typed deps can't
        // ride the JSON args).
        Err(Report::new(RegistryError::InvalidSpec).attach("ProviderActor spawns via init_with"))
    }
}

/// Builds the transient summary table for a forced refresh, from the
/// per-provider results the force produced.
fn catalog_fetch_transcript(results: &[(String, Result<usize, String>)]) -> String {
    if results.is_empty() {
        return "Models refreshed: no providers found".to_owned();
    }
    let mut rows: Vec<(usize, &str, &str)> = results
        .iter()
        .map(|(name, result)| match result {
            Ok(count) => (*count, name.as_str(), "✅"),
            Err(error) => (0, name.as_str(), error.as_str()),
        })
        .collect();
    rows.sort_by(|a, b| a.1.cmp(b.1));
    let body = rows
        .into_iter()
        .map(|(count, name, status)| match status {
            "✅" => format!("| {name} | {count} | ✅ |\n"),
            error => format!("| {name} | 0 | ❌ {error} |\n"),
        })
        .collect::<String>();
    format!("| Provider | Models | Status |\n|----------|--------|--------|\n{body}")
}

/// Static path the provider actor spawns at (one instance per process).
pub const PROVIDER_ACTOR_PATH: &str = "jinn.provider.actor";

impl ProviderActor {
    /// Spawns the provider actor onto the trouper system; subscriptions
    /// are live when this returns.
    #[expect(
        clippy::needless_pass_by_value,
        reason = "port convention: spawn takes owned deps and clones into init_with"
    )]
    /// # Panics
    ///
    /// Panics if the actor's path is already taken or its topic
    /// subscription fails — both mean a wiring bug at composition.
    pub fn spawn(system: &trouper::system::ActorSystem, deps: ProviderActorDeps) -> ActorPath {
        let path = ActorPath::new(PROVIDER_ACTOR_PATH);
        trouper::builder::spawn_service_builder::<Self>(system)
            .at(path.clone())
            .init_with({
                let deps = deps.clone();
                move || {
                    let deps = deps.clone();
                    Box::pin(async move {
                        Ok(Self {
                            state: deps.state,
                            deps: deps.deps,
                            provider_cell: deps.provider_cell,
                            endpoint_picker_cell: deps.endpoint_picker_cell,
                            provider_picker_cell: deps.provider_picker_cell,
                            endpoints_cache: std::collections::HashMap::new(),
                            pending_endpoint_model: None,
                            forced_fetch: None,
                        })
                    })
                }
            })
            .handles::<ProviderSwitch>()
            .handles::<LoadProviderPickerEntries>()
            .handles::<LoadEndpointPickerEntries>()
            .handles::<RefreshEndpointPickerEntries>()
            .handles::<CatalogFetchStarted>()
            .handles::<ProviderModelsFetched>()
            .handles::<OpenRouterModelsFetched>()
            .handles::<OpenRouterEndpointsFetched>()
            .handles::<ModelCacheLoaded>()
            .handles::<SetEndpointDefault>()
            .handles::<SetSessionEndpoint>()
            .mailbox(64, trouper::inbox::OverloadPolicy::Block)
            .start();
        path
    }
}

impl MsgHandler<ProviderSwitch> for ProviderActor {
    async fn handle(&mut self, msg: &ProviderSwitch, _ctx: &mut MsgCtx<'_>) {
        self.handle_provider_switch(msg);
        self.publish(ProviderSwitched {
            session_id: msg.session_id.clone(),
            provider_name: msg.provider_id.to_string(),
        })
        .await;
    }
}

impl MsgHandler<LoadProviderPickerEntries> for ProviderActor {
    async fn handle(&mut self, _msg: &LoadProviderPickerEntries, _ctx: &mut MsgCtx<'_>) {
        self.handle_load_provider_picker_entries();
        self.handle_reload_decision_picker();
    }
}

impl MsgHandler<LoadEndpointPickerEntries> for ProviderActor {
    async fn handle(&mut self, _msg: &LoadEndpointPickerEntries, _ctx: &mut MsgCtx<'_>) {
        self.handle_load_endpoint_picker_entries(false).await;
    }
}

impl MsgHandler<RefreshEndpointPickerEntries> for ProviderActor {
    async fn handle(&mut self, _msg: &RefreshEndpointPickerEntries, _ctx: &mut MsgCtx<'_>) {
        self.handle_load_endpoint_picker_entries(true).await;
    }
}

impl MsgHandler<CatalogFetchStarted> for ProviderActor {
    async fn handle(&mut self, msg: &CatalogFetchStarted, _ctx: &mut MsgCtx<'_>) {
        self.handle_catalog_fetch_started(msg).await;
    }
}

impl MsgHandler<ProviderModelsFetched> for ProviderActor {
    async fn handle(&mut self, msg: &ProviderModelsFetched, _ctx: &mut MsgCtx<'_>) {
        self.handle_provider_models_fetched(&msg.provider, msg.result.clone())
            .await;
    }
}

impl MsgHandler<OpenRouterModelsFetched> for ProviderActor {
    async fn handle(&mut self, msg: &OpenRouterModelsFetched, _ctx: &mut MsgCtx<'_>) {
        // With no OpenRouter block the listing has nowhere to land, but
        // a forced pass still counted it as one result.
        let listing = msg
            .provider
            .clone()
            .map(|provider| (provider, msg.models.clone()));
        self.handle_openrouter_models_fetched(listing, msg.models.len())
            .await;
    }
}

impl MsgHandler<OpenRouterEndpointsFetched> for ProviderActor {
    async fn handle(&mut self, msg: &OpenRouterEndpointsFetched, _ctx: &mut MsgCtx<'_>) {
        self.handle_openrouter_endpoints_fetched(msg);
    }
}

impl MsgHandler<ModelCacheLoaded> for ProviderActor {
    async fn handle(&mut self, msg: &ModelCacheLoaded, _ctx: &mut MsgCtx<'_>) {
        self.handle_model_cache_loaded(&msg.cache).await;
    }
}

impl MsgHandler<SetEndpointDefault> for ProviderActor {
    async fn handle(&mut self, msg: &SetEndpointDefault, _ctx: &mut MsgCtx<'_>) {
        self.handle_set_endpoint_default(msg);
    }
}

impl MsgHandler<SetSessionEndpoint> for ProviderActor {
    async fn handle(&mut self, msg: &SetSessionEndpoint, _ctx: &mut MsgCtx<'_>) {
        self.handle_set_session_endpoint(msg).await;
    }
}

impl BusPublish for ProviderActor {
    fn bus(&self) -> &jinn_kernel::common::services::bus_service::BusService {
        &self.deps.services.bus
    }
}

impl ProviderActor {
    /// ProviderSwitch: update session profile and emit ProviderSwitched event.
    fn handle_provider_switch(&self, payload: &ProviderSwitch) {
        self.state.with_session(|view| {
            view.session
                .map()
                .get_or_create(&payload.session_id)
                .set_model(payload.provider_id.clone());
        });
    }

    /// LoadProviderPickerEntries: reload the provider picker entries from
    /// the current model cache + registry.
    /// Re-seeds the decision-model picker's rows from the current cache
    /// and pick, keeping any filter the user has typed — so a picker left
    /// open through a `<c-r>` refresh fills in place.
    ///
    /// The cell is resolved from the registry rather than carried as a
    /// dep: the decision picker activates on its own, and this actor
    /// must not depend on that call's order. With the cell absent (a test
    /// registry), this is a no-op.
    fn handle_reload_decision_picker(&self) {
        let Some(cell) = self
            .deps
            .services
            .slices
            .reader::<jinn_provider_selection_msg::decision::DecisionPickerState>(
            &jinn_provider_selection_msg::decision::decision_picker_slot(),
        ) else {
            return;
        };
        let (theme, session, seed) = {
            let s = self.state.read();
            (
                s.frontend.theme.clone(),
                s.active_session()
                    .decision_model_override()
                    .map(ToOwned::to_owned),
                s.frontend.app_state.decision_model.clone(),
            )
        };
        let cache = self.model_cache();
        cell.update(|picker| {
            crate::decision_picker_actions::refresh(
                picker,
                cache.as_ref(),
                session.as_deref(),
                seed.as_deref(),
                &theme,
            );
        });
    }

    fn handle_load_provider_picker_entries(&self) {
        let (model_cache, theme, model_selection, seed_selection, alloy_mode) = {
            let s = self.state.read();
            let theme = s.frontend.theme.clone();
            let model_selection = s.active_session().profile().model.clone();
            // The seed is the model new sessions start from: `last_model`
            // in the persisted app state. An unset seed marks no row.
            let seed_selection = s.frontend.app_state.last_model.clone().unwrap_or_default();
            (
                None,
                theme,
                model_selection,
                seed_selection,
                self.alloy_mode(),
            )
        };
        let model_cache = model_cache.or_else(|| self.model_cache());
        // Into the picker's own cell, not the kernel's frontend state: the
        // menu is this slice's, so the actor that fetched the rows and the
        // renderer that draws them cannot end up on different stores.
        self.provider_picker_cell.update(|picker| {
            crate::loader::load_provider_picker_items(
                &self.deps.services,
                &mut picker.selection,
                model_cache.as_ref(),
                &theme,
                &model_selection,
                &seed_selection,
                alloy_mode,
            );
        });
    }

    /// CatalogFetchStarted: a forced fetch began. With results owed it
    /// opens the tally; with none it reports an empty table at once, so
    /// the web UI's button never waits on a result that cannot come.
    async fn handle_catalog_fetch_started(&mut self, msg: &CatalogFetchStarted) {
        if msg.expected == 0 {
            self.push_forced_table(&msg.session_id, &[]).await;
            return;
        }
        self.forced_fetch = Some(ForcedFetch {
            session_id: msg.session_id.clone(),
            results: Vec::new(),
            pending: msg.expected,
        });
    }

    /// ProviderModelsFetched: replace that provider's entry with the
    /// listing the catalog actor fetched — and only that provider's.
    ///
    /// A replacement, never an append: a model whose modalities changed
    /// upstream must update, and one the provider dropped must go. Every
    /// other provider's entry stands exactly as it was. With no standing
    /// cache there is nothing to merge into and the event is dropped:
    /// the boot load has not landed, and it will carry the full catalog.
    /// A failed fetch leaves the standing entry alone and only counts
    /// toward the forced tally.
    async fn handle_provider_models_fetched(
        &mut self,
        provider: &str,
        result: Result<Vec<ModelInfo>, String>,
    ) {
        match &result {
            Ok(models) => self.merge_provider_listing(provider, models.clone()),
            Err(reason) => tracing::warn!(provider, reason, "provider listing fetch failed"),
        }
        let count = result
            .as_ref()
            .map_or_else(|e| Err(e.clone()), |m| Ok(m.len()));
        self.settle_forced_result(provider, count).await;
    }

    /// OpenRouterModelsFetched: the same replacement for the OpenRouter
    /// block, plus the forced tally's count. With no OpenRouter block the
    /// listing has nowhere to land — the tally records that as the
    /// result, so the table still closes.
    async fn handle_openrouter_models_fetched(
        &mut self,
        listing: Option<(String, Vec<ModelInfo>)>,
        count: usize,
    ) {
        let (name, result) = match listing {
            Some((provider, models)) => {
                self.merge_provider_listing(&provider, models);
                (provider, Ok(count))
            }
            None => (
                "openrouter".to_owned(),
                Err("no OpenRouter block configured".to_owned()),
            ),
        };
        self.settle_forced_result(&name, result).await;
    }

    /// Replaces `provider`'s entry in the standing cache with `models`,
    /// then walks the one enrichment pipeline every cache write walks
    /// and lands the result in the registry, the cell, both pickers, and
    /// the disk file — so a model the catalog just named resolves on the
    /// next dispatch.
    fn merge_provider_listing(&self, provider: &str, models: Vec<ModelInfo>) {
        let Some(mut cache) = self.model_cache() else {
            return;
        };
        cache.entries.insert(provider.to_owned(), models);
        cache.last_updated_at = Some(jiff::Timestamp::now());
        let cache = self.enrich_cache(cache);
        // The disk copy is written here too: the merged cache is the
        // file's whole content, so every other provider's models ride
        // along untouched.
        if let Err(e) = cache.save(&self.deps.services.paths.cache_path()) {
            tracing::warn!("failed to save model cache after a listing fetch: {e:?}");
        }
        self.deps.services.provider_registry.merge_cache(&cache);
        self.store_model_cache(cache);
        self.handle_load_provider_picker_entries();
        self.handle_reload_decision_picker();
    }

    /// Records one per-provider result of the forced fetch in progress,
    /// and pushes the summary table once none are owed.
    async fn settle_forced_result(&mut self, provider: &str, result: Result<usize, String>) {
        let Some(forced) = self.forced_fetch.as_mut() else {
            return;
        };
        forced.results.push((provider.to_owned(), result));
        forced.pending = forced.pending.saturating_sub(1);
        if forced.pending > 0 {
            return;
        }
        let Some(forced) = self.forced_fetch.take() else {
            return;
        };
        self.push_forced_table(&forced.session_id, &forced.results)
            .await;
    }

    /// Writes the forced refresh's summary table into the asking
    /// session's history as a transient entry, and announces the cache
    /// — the push the web UI's Refresh models button waits on. Published
    /// only on a forced refresh: an age-restricted pass is the
    /// application keeping its catalog current, not a user's ask to
    /// report.
    async fn push_forced_table(
        &self,
        session_id: &jinn_core_types::SessionId,
        results: &[(String, Result<usize, String>)],
    ) {
        self.state.with_session(|view| {
            let session = view.session.map().get_or_create(session_id);
            session.push_entry(jinn_core_types::ChatEntry::transient(
                catalog_fetch_transcript(results),
            ));
        });
        self.publish_after_cache_write().await;
    }

    /// ModelCacheLoaded: restore model cache from disk and reload picker entries.
    async fn handle_model_cache_loaded(&mut self, cache: &ModelCache) {
        let cache = self.enrich_cache(cache.clone());
        self.deps.services.provider_registry.merge_cache(&cache);
        self.store_model_cache(cache);
        self.handle_load_provider_picker_entries();
        self.handle_reload_decision_picker();
        // Same post-write ordering as the refresh path: the web UI's
        // push must not precede the cell write it answers.
        self.publish_after_cache_write().await;
    }

    /// The one enrichment pipeline every cache write walks: registry
    /// context lengths, then the OpenRouter listing's input modalities,
    /// then models.dev, then `providers.toml` overrides — so a model's
    /// metadata resolves the same way whichever source named it, and the
    /// precedence is listing > models.dev > text-only, with config over
    /// all three.
    fn enrich_cache(&self, mut cache: ModelCache) -> ModelCache {
        {
            let registry = self.deps.services.provider_registry.read();
            merge_context_lengths_from_registry(&mut cache, &registry);
            // The listing outranks models.dev, and both only add: a
            // text-only cached model takes what the listing names, and a
            // model already carrying a bit is left for models.dev to add to.
            crate::listing_self_heal::heal_from_market_listing(
                &mut cache,
                registry.config(),
                &crate::listing_self_heal::market_listing_path(&self.deps.services.paths),
            );
        }
        let models_dev = jinn_provider_config::ModelsDevData::load(
            &self.deps.services.paths.models_dev_user_path(),
        );
        merge_models_dev_data(&mut cache, &models_dev);
        // Config overrides apply last so explicit per-model values beat
        // the listing and models.dev enrichment (which unconditionally
        // stamps the Image bit).
        {
            let registry = self.deps.services.provider_registry.read();
            apply_config_overrides(&mut cache, registry.config());
        }
        cache
    }

    /// Emits [`ModelCacheStored`] — the push trigger the web UI's outbound
    /// actor subscribes — through the shared bus. The bus publish path rides
    /// the system broadcast directly (the same path every other event
    /// this actor emits uses), so no outbox `.emits` declaration
    /// applies; ordering is guaranteed by call placement, strictly
    /// after `store_model_cache` in every caller. The event stamps the
    /// write's timestamp as provenance: a push must carry a body to
    /// arrive, and these are the bytes it carries.
    async fn publish_after_cache_write(&self) {
        self.publish(ModelCacheStored {
            stored_at: jiff::Timestamp::now(),
        })
        .await;
    }

    /// Writes the merged cache into the provider cell.
    fn store_model_cache(&self, cache: ModelCache) {
        self.provider_cell.update(|cell| {
            cell.model_cache = Some(cache);
        });
    }

    /// The current model cache, if the cell carries one.
    fn model_cache(&self) -> Option<ModelCache> {
        self.provider_cell.read().model_cache.clone()
    }

    /// The current alloy-selection mode.
    fn alloy_mode(&self) -> bool {
        self.provider_cell.read().is_alloy_mode()
    }

    /// Resolve the active model's backend and either serve OpenRouter routing
    /// endpoints from the in-memory cache or fetch them, then write the picker
    /// entries, fetch timestamp, and clear the loading flag.
    ///
    /// `force` is true for `<c-r>` refresh (always re-fetch) and false for picker
    /// open (serve from cache when present). The backend gate lives here (the
    /// actor owns `Services`); the picker-open validator only checks `Single`.
    ///
    /// Each row is marked from the model's `[[endpoint_defaults]]` row and
    /// the active session's own override, so which rows carry which marker is
    /// known from the registry and session state on the cache-hit path as
    /// well as the fetch path — no network call is needed to know it.
    ///
    /// Every terminal branch writes back all three: items, fetched_at, and
    /// loading=false — so the spinner never sticks on success, error, or the
    /// non-OpenRouter placeholder path.
    async fn handle_load_endpoint_picker_entries(&mut self, force: bool) {
        // Snapshot what we need under the read lock, then release it before
        // the async network fetch.
        let (model, markers, theme) = {
            let s = self.state.read();
            let model = s.active_session().profile().model.clone();
            let theme = s.frontend.theme.clone();
            let seed_tag = self.seed_tag_for(&model);
            let session_tag = s.active_session().endpoint_override().map(str::to_owned);
            (model, OwnedRouteMarkers::new(seed_tag, session_tag), theme)
        };
        // The pin hint lets the status line name the pin before the rows land;
        // the open action cannot read the registry, so it is written here.
        self.endpoint_picker_cell.update(|picker| {
            picker.seed_tag_hint.clone_from(&markers.seed_tag);
        });

        let Some(target) = resolve_openrouter_target(&self.deps.services, &model) else {
            // Not served via OpenRouter (or an alloy): render the placeholder,
            // clear loading, and leave both the cache and fetched_at untouched
            // (this path never fetched anything).
            let entries = unavailable_endpoint_entries(&theme, markers.as_ref());
            self.write_endpoint_items(entries);
            self.provider_cell.update(|cell| {
                cell.endpoint_loading = false;
            });
            return;
        };

        let key = target.model_id().to_owned();

        // Cache hit on a non-forced open: rebuild entries from the cached
        // upstream list (theme/pin re-derived), no network call.
        if !force && let Some((endpoints, ts)) = self.endpoints_cache.get(&key).cloned() {
            let entries = build_endpoint_entries(&endpoints, &theme, markers.as_ref());
            self.write_endpoint_items(entries);
            self.provider_cell.update(|cell| {
                cell.endpoint_fetched_at = Some(ts);
                cell.endpoint_loading = false;
            });
            return;
        }

        // Cache miss or forced refresh: ask the catalog fetch actor —
        // the one owner of every listing fetch — and keep the model and
        // markers so the rows can be built when its event lands. The
        // loading flag stays up until then.
        self.pending_endpoint_model = Some((key, markers));
        self.publish(FetchOpenRouterEndpoints {
            model_id: target.model_id().to_owned(),
        })
        .await;
    }

    /// OpenRouterEndpointsFetched: build the endpoint picker's rows when
    /// the event names the model the picker is waiting on; otherwise it
    /// is another reader's fetch (the market's detail page) and is left
    /// alone. A fetch that failed publishes nothing, so the picker keeps
    /// showing its spinner only for the model it asked for — the catalog
    /// actor's own failure path is silent, and the next `<c-r>` asks again.
    fn handle_openrouter_endpoints_fetched(&mut self, msg: &OpenRouterEndpointsFetched) {
        let Some((pending_model, markers)) = self.pending_endpoint_model.take() else {
            return;
        };
        if pending_model != msg.model_id && msg.model_id != format!("openrouter/{pending_model}") {
            // Not ours: put it back and wait.
            self.pending_endpoint_model = Some((pending_model, markers));
            return;
        }
        let theme = self.state.read().frontend.theme.clone();
        let now = jiff::Timestamp::now();
        let (entries, fetched_at) = match &msg.result {
            Ok(endpoints) => {
                self.endpoints_cache
                    .insert(pending_model, (endpoints.clone(), now));
                (
                    build_endpoint_entries(endpoints, &theme, markers.as_ref()),
                    Some(now),
                )
            }
            // On error: sentinel only, cache untouched, keep prior fetched_at.
            Err(_) => (
                vec![EndpointEntry::auto_route(
                    markers.is_unseeded(),
                    markers.effective_tag().is_none(),
                    theme,
                )],
                None,
            ),
        };
        self.write_endpoint_items(entries);
        self.provider_cell.update(|cell| {
            // Only stamp fetched_at on a successful fetch; on error leave it.
            if let Some(at) = fetched_at {
                cell.endpoint_fetched_at = Some(at);
            }
            cell.endpoint_loading = false;
        });
    }

    /// The routing tag seeded for `model` in `providers.toml`, if any.
    ///
    /// `None` for an alloy, for a model with no row, and for the
    /// `no-provider` placeholder id — all three auto-route.
    fn seed_tag_for(&self, model: &ModelSelection) -> Option<String> {
        let ModelSelection::Single(provider_id) = model else {
            return None;
        };
        self.deps
            .services
            .provider_registry
            .pinned_endpoint_tag(provider_id)
    }

    /// Wraps `entries` through the picker's own hooks and publishes them into
    /// its cell (the render/navigation surface).
    ///
    /// The rows are built by the picker's own actions rather than a kernel
    /// spec, so the cell is the single home: the actor that fetched them and
    /// the renderer that draws them cannot end up on different stores.
    fn write_endpoint_items(&self, entries: Vec<EndpointEntry>) {
        self.endpoint_picker_cell
            .update(|picker| crate::endpoint_picker_actions::reload(picker, entries));
    }

    /// SetSessionEndpoint: route the named session through one endpoint.
    ///
    /// Addressed by id rather than "the active session" because the market
    /// publishes this right after a `ProviderSwitch` and the two must land
    /// on the same mailbox in order — the session is whichever one the switch
    /// named. The write is the session's own override; the
    /// `MarkSessionInteracted` that follows is what makes the session actor
    /// persist it. A session the map does not hold is a no-op: there is
    /// nothing to route.
    async fn handle_set_session_endpoint(&mut self, msg: &SetSessionEndpoint) {
        self.state.with_session(|view| {
            if let Some(session) = view.session.map().get_mut(&msg.session_id) {
                session.set_endpoint_override(msg.tag.clone());
            }
        });
        self.publish(jinn_session_msg::MarkSessionInteracted {
            session_id: msg.session_id.clone(),
        })
        .await;
    }

    /// SetEndpointDefault: persist the picker's choice as a per-model default.
    ///
    /// The write is one read-modify-write, in a fixed order: snapshot the
    /// config the registry holds → apply the row change → save through
    /// `ConfigStorage` → write the same change back into the registry. Disk
    /// before memory, so a save that fails leaves the run and the file
    /// agreeing on the old value rather than disagreeing.
    ///
    /// A `None` tag is the auto-route sentinel: the row is deleted instead of
    /// written, and the save is skipped entirely when the model has no row to
    /// begin with — there is nothing to persist and nothing to change.
    fn handle_set_endpoint_default(&self, msg: &SetEndpointDefault) {
        let mut config = self.deps.services.provider_registry.config_snapshot();

        if let Some(tag) = &msg.tag {
            set_endpoint_row(&mut config, msg.model.clone(), tag.clone());
        } else {
            let before = config.endpoint_defaults.len();
            config
                .endpoint_defaults
                .retain(|row| row.model != msg.model);
            if config.endpoint_defaults.len() == before {
                return;
            }
        }

        if let Err(report) = self.deps.services.config_storage.save(&config) {
            tracing::error!(
                model = %msg.model,
                tag = ?msg.tag,
                "{report:?}"
            );
            return;
        }

        match &msg.tag {
            Some(tag) => {
                self.deps
                    .services
                    .provider_registry
                    .set_endpoint_default(&msg.model, tag);
            }
            None => self
                .deps
                .services
                .provider_registry
                .clear_endpoint_default(&msg.model),
        }
    }
}

/// Sets the `[[endpoint_defaults]]` row for `model` to `tag`.
///
/// A field write in the same shape the registry uses, so a save patches only
/// this model's row and leaves every other row — and its comments — intact.
fn set_endpoint_row(config: &mut ProvidersConfig, model: String, tag: String) {
    match config
        .endpoint_defaults
        .iter_mut()
        .find(|row| row.model == model)
    {
        Some(row) => row.tag = tag,
        None => config
            .endpoint_defaults
            .push(jinn_provider_config::EndpointDefault { model, tag }),
    }
}

/// Merge `context_length` from the registry's resolved providers into the
/// model cache, overwriting API-discovered values.
///
/// Config precedence: `providers.toml` values (per-model `model_info`, then
/// block-level) beat API-discovered values, which in turn beat models.dev.
/// The registry's resolved providers already carry the config-side value, so
/// a `Some` here always wins; registry `None` leaves the cache value alone.
fn merge_context_lengths_from_registry(cache: &mut ModelCache, registry: &ProviderRegistry) {
    for provider in registry.providers() {
        let Some(registry_ctx) = provider.context_length else {
            continue;
        };
        let Some(models) = cache.entries.get_mut(&provider.name) else {
            continue;
        };
        for model in models.iter_mut() {
            if model.id == provider.model {
                model.context_length = Some(registry_ctx);
            }
        }
    }
}

/// Merge `context_length` and input modalities from the models.dev reference
// data into the model cache, filling in `None` slots where neither the API nor
// `providers.toml` provided a value.
//
// This is the lowest-priority merge: only `None` entries are filled,
// and existing values from the API or `providers.toml` are never overwritten.
//
// Modality stamping is unconditional (idempotent `insert`): a stale on-disk
// cache that predates the modalities field gets re-enriched from models.dev
// on every load, so the Image bit is never permanently lost across upgrades.
fn merge_models_dev_data(cache: &mut ModelCache, models_dev: &jinn_provider_config::ModelsDevData) {
    for models in cache.entries.values_mut() {
        for model in models.iter_mut() {
            models_dev.enrich(model);
        }
    }
}

/// Apply hand-authored per-model overrides from `providers.toml` onto the
/// model cache, and inject entries for static models that discovery never returned.
///
/// This is the highest-priority merge: explicit config values replace both
/// API-discovered and models.dev values. Config `context_length` fills `None`
/// slots (falling back to what discovery produced); config `input_modalities`
/// replace the discovered value outright when set.
///
/// Models that never appear in the cache get a new entry (so the status bar,
/// compaction gate, and attachment gate can resolve them); find-or-insert
/// semantics keep repeated applications idempotent.
fn apply_config_overrides(cache: &mut ModelCache, config: &ProvidersConfig) {
    for (name, entry) in &config.providers {
        for info in &entry.model_info {
            let block_ctx = info.context_length.or(entry.context_length);
            let models = cache.entries.entry(name.clone()).or_default();
            match models.iter_mut().find(|m| m.id == info.id) {
                Some(model) => {
                    if block_ctx.is_some() {
                        model.context_length = block_ctx;
                    }
                    if let Some(modalities) = parse_modalities(info.input_modalities.as_deref()) {
                        model.input_modalities = modalities;
                    }
                }
                None => {
                    models.push(ModelInfo {
                        id: info.id.clone(),
                        context_length: block_ctx,
                        input_modalities: parse_modalities(info.input_modalities.as_deref())
                            .unwrap_or_else(InputModalities::text),
                        output_modalities: OutputModalities::text(),
                    });
                }
            }
        }

        // Static models with only a block-level context_length (no
        // `model_info` entry) still need a cache entry so the status bar and
        // compaction gate can resolve them when discovery never returned them.
        if entry.context_length.is_some() {
            inject_block_level_static_models(cache, name, entry);
        }
    }
}

/// Inserts cache entries for configured models that discovery never returned,
/// carrying the block-level `context_length`.
///
/// Text-only modalities are the conservative default; models.dev enrichment
/// (applied earlier in the pipeline) has already stamped the `Image` bit for
/// any model it knows.
fn inject_block_level_static_models(
    cache: &mut ModelCache,
    name: &str,
    entry: &jinn_provider_config::ProviderEntry,
) {
    let models = cache.entries.entry(name.to_owned()).or_default();
    for id in &entry.models {
        if !models.iter().any(|m| &m.id == id) {
            models.push(ModelInfo {
                id: id.clone(),
                context_length: entry.context_length,
                input_modalities: InputModalities::text(),
                output_modalities: OutputModalities::text(),
            });
        }
    }
}

/// Parses config modality strings — `"text"`, `"image"`, `"video"`, `"audio"`,
/// `"file"` — into `InputModalities`. The vocabulary is the wire one
/// [`InputModalities`] itself deserializes from, so `providers.toml` and an
/// OpenRouter listing cannot spell a modality two ways. Unknown strings log a
/// warning and are ignored; `None` (field unset) returns `None` so the
/// discovered value is kept.
fn parse_modalities(spec: Option<&[String]>) -> Option<InputModalities> {
    let spec = spec?;
    let mut out = InputModalities::default();
    for s in spec {
        match Modality::from_wire(s) {
            Some(modality) => out.insert(modality),
            None => tracing::warn!(
                modality = %s,
                "unknown input modality in providers.toml model_info"
            ),
        }
    }
    Some(out)
}

// ── Tests ────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    #![allow(
        clippy::expect_used,
        clippy::panic,
        clippy::unreachable,
        clippy::indexing_slicing,
        reason = "test code"
    )]
    use marked_path::MarkedPathAccess;

    use std::collections::BTreeMap;

    use jinn_kernel::AppState;
    use jinn_kernel::common::bus::HarnessServices;
    use jinn_kernel::common::state::State;
    use jinn_provider_config::{
        InputModalities, Modality, ModelCache, ModelInfo, OutputModalities, ProviderEntry,
        ProviderRegistry, ProvidersConfig,
    };
    use jinn_provider_selection_msg::{ProviderCell, provider_state_slot};
    use jinn_testutil::bus_harness::{Recorder, TestHarness, await_recorded};

    use super::{
        CatalogFetchStarted, ModelCacheLoaded, OpenRouterModelsFetched, PROVIDER_ACTOR_PATH,
        ProviderActor, ProviderActorDeps, ProviderModelsFetched,
    };
    use jinn_core_types::model_selection::ModelSelection;
    use jinn_kernel::common::actor_deps::ActorDeps;
    use jinn_provider_selection_msg::LoadProviderPickerEntries;
    use jinn_provider_selection_msg::ProviderSwitched;
    use trouper::actor::ActorPath;

    /// The harness + state + deps pair, with the provider cell registered
    /// on the SAME `Services` the actor holds (harness `services()` mints a
    /// fresh registry per call, so the cell must be seeded once and the
    /// resulting `Services` threaded through).
    struct Ctx {
        harness: TestHarness,
        state: State,
        deps: ActorDeps,
    }

    impl Ctx {
        fn cell(&self) -> jinn_slices::TypedCell<ProviderCell> {
            self.deps
                .services
                .slices
                .reader(&provider_state_slot())
                .expect("provider cell registered")
        }

        /// The endpoint picker's cell, for the actor to publish fetches into.
        fn endpoint_picker_cell(
            &self,
        ) -> jinn_slices::cell::TypedCell<jinn_provider_selection_msg::endpoint::EndpointPickerState>
        {
            self.deps
                .services
                .slices
                .reader(&jinn_provider_selection_msg::endpoint::endpoint_picker_slot())
                .expect("endpoint picker cell registered")
        }

        /// The model picker's cell, the way `activate` mints it.
        fn provider_picker_cell(
            &self,
        ) -> jinn_slices::cell::TypedCell<jinn_provider_selection_msg::ProviderPickerState>
        {
            self.deps
                .services
                .slices
                .reader(&jinn_provider_selection_msg::provider_picker_slot())
                .expect("provider picker cell registered")
        }

        fn spawn_provider_actor(&self) {
            ProviderActor::spawn(
                &self.deps.services.trouper_system,
                ProviderActorDeps {
                    deps: self.deps.clone(),
                    state: self.state.clone(),
                    provider_cell: self.cell(),
                    endpoint_picker_cell: self.endpoint_picker_cell(),
                    provider_picker_cell: self.provider_picker_cell(),
                },
            );
        }

        fn cell_model_cache(&self) -> Option<ModelCache> {
            self.cell().read().model_cache.clone()
        }

        /// Waits until the model cache is set, then returns it.
        ///
        /// A fixed sleep would be a guess at how long the actor takes to
        /// process the event — a guess that is wrong in the direction that
        /// makes the test pass vacuously on a slow host. Waiting on the
        /// cell's own predicate is the signal that the work completed.
        async fn await_model_cache(&self) -> ModelCache {
            let cell = self.cell();
            jinn_testutil::wait::await_cell(&cell, std::time::Duration::from_secs(2), |c| {
                c.model_cache.is_some()
            })
            .await;
            self.cell_model_cache().expect("cache set after the wait")
        }
    }

    async fn create_ctx() -> Ctx {
        let harness = TestHarness::new().await;
        let deps = harness.actor_deps().await;
        let slices = deps.services.slices.clone();
        // Seed every cell the endpoint path reads, then attach *this* registry
        // to the state: `attach_slices` writes a `OnceLock`, so a state built
        // without it would keep a different registry and the actor could never
        // publish a fetch.
        let _ = slices.register(
            jinn_slices::scope_focus_slot(),
            jinn_slices::ScopeFocusState::default(),
        );
        let _ = slices.register(provider_state_slot(), ProviderCell::default());
        let _ = slices.register(
            jinn_provider_selection_msg::endpoint::endpoint_picker_slot(),
            jinn_provider_selection_msg::endpoint::EndpointPickerState::default(),
        );
        let _ = slices.register(
            jinn_provider_selection_msg::provider_picker_slot(),
            jinn_provider_selection_msg::ProviderPickerState::default(),
        );
        let app = AppState::default();
        app.frontend.attach_slices(slices);
        let state = State::new(app);
        Ctx {
            harness,
            state,
            deps,
        }
    }

    fn sample_config() -> ProvidersConfig {
        ProvidersConfig {
            providers: BTreeMap::from([(
                "ollama".to_owned(),
                ProviderEntry {
                    model_info: Vec::new(),
                    backend: "openai-compat".to_owned(),
                    models: vec!["llama3".to_owned()],
                    base_url: Some("http://localhost:11434/v1".to_owned()),
                    api_key_env: None,
                    account: None,
                    requires_key: false,
                    extra_body: None,
                    context_length: None,
                },
            )]),
            aliases: vec![],
            default_provider: None,
            endpoint_defaults: vec![],
        }
    }

    fn cache_with_ollama_llama3(ctx: Option<u32>) -> ModelCache {
        let mut cache = ModelCache::new();
        cache.entries.insert(
            "ollama".to_owned(),
            vec![ModelInfo {
                id: "llama3".to_owned(),
                context_length: ctx,
                input_modalities: InputModalities::text(),
                output_modalities: OutputModalities::text(),
            }],
        );
        cache.last_updated_at = Some(jiff::Timestamp::now());
        cache
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn model_cache_loaded_sets_model_cache_in_cell() {
        // Given a provider actor and a registry with a provider.
        let ctx = create_ctx().await;
        let registry = ProviderRegistry::from_config(sample_config()).expect("registry");
        ctx.deps.services.provider_registry.replace(registry);
        ctx.spawn_provider_actor();

        let cache = cache_with_ollama_llama3(Some(8192));

        // When publishing ModelCacheLoaded via bus.
        ctx.harness.publish(ModelCacheLoaded { cache }).await;

        // Then the model cache is set in the cell.
        let loaded = ctx.await_model_cache().await;
        assert_eq!(loaded.entries["ollama"].len(), 1);
        assert_eq!(loaded.entries["ollama"][0].id, "llama3");
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn cache_stored_event_fires_after_the_cell_write_when_a_forced_fetch_closes() {
        // Given a provider actor with a tap on ModelCacheStored, a
        // registry with one provider, and a standing cache.
        let ctx = create_ctx().await;
        let registry = ProviderRegistry::from_config(sample_config()).expect("registry");
        ctx.deps.services.provider_registry.replace(registry);
        let stored: Recorder<jinn_provider_selection_msg::ModelCacheStored> =
            ctx.harness.spawn_recorder().await;
        ctx.spawn_provider_actor();
        ctx.harness
            .publish(ModelCacheLoaded {
                cache: cache_with_ollama_llama3(None),
            })
            .await;
        let _ = ctx.await_model_cache().await;

        // When a forced fetch opens with one result owed, and the result
        // lands.
        let session_id = ctx.state.read().session.active_session_id().clone();
        ctx.harness
            .publish(CatalogFetchStarted {
                session_id,
                expected: 1,
            })
            .await;
        ctx.harness
            .publish(ProviderModelsFetched {
                provider: "ollama".to_owned(),
                result: Ok(vec![ModelInfo {
                    id: "llama3".to_owned(),
                    context_length: None,
                    input_modalities: InputModalities::text(),
                    output_modalities: OutputModalities::text(),
                }]),
            })
            .await;

        // Then exactly one ModelCacheStored was delivered, and the
        // provider cell ALREADY holds the merged cache at delivery
        // time — the ordering the web UI's push depends on (a
        // push rendered from a predating cache would show stale rows).
        let stored_events = await_recorded(&stored, 1, std::time::Duration::from_secs(2)).await;
        assert_eq!(stored_events.len(), 1);
        let cell = ctx.cell();
        assert!(
            cell.read().model_cache.is_some(),
            "the cell must hold the merged cache by the time the stored event is delivered"
        );
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn an_age_restricted_result_publishes_no_stored_event() {
        // Given a provider actor with a tap on ModelCacheStored and a
        // standing cache — no forced fetch in progress.
        let ctx = create_ctx().await;
        let registry = ProviderRegistry::from_config(sample_config()).expect("registry");
        ctx.deps.services.provider_registry.replace(registry);
        let stored: Recorder<jinn_provider_selection_msg::ModelCacheStored> =
            ctx.harness.spawn_recorder().await;
        ctx.spawn_provider_actor();
        ctx.harness
            .publish(ModelCacheLoaded {
                cache: cache_with_ollama_llama3(None),
            })
            .await;
        let _ = ctx.await_model_cache().await;
        stored.drain();

        // When a per-provider result lands outside a forced fetch.
        ctx.harness
            .publish(ProviderModelsFetched {
                provider: "ollama".to_owned(),
                result: Ok(vec![text_model("llama3")]),
            })
            .await;
        let cache = await_entry(&ctx, "ollama", "llama3").await;
        jinn_testutil::wait::await_settled(
            &stored,
            std::time::Duration::from_millis(200),
            std::time::Duration::from_secs(10),
        )
        .await;

        // Then the cache merged and nothing was pushed — only a forced
        // refresh reports.
        assert_eq!(cache.entries["ollama"].len(), 1);
        assert!(
            stored.is_empty(),
            "an age-restricted pass pushes no table, got: {:?}",
            stored.drain()
        );
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn a_forced_fetch_with_nothing_configured_pushes_an_empty_table_at_once() {
        // Given a provider actor with no providers configured and a tap
        // on ModelCacheStored.
        let ctx = create_ctx().await;
        let stored: Recorder<jinn_provider_selection_msg::ModelCacheStored> =
            ctx.harness.spawn_recorder().await;
        ctx.spawn_provider_actor();
        let session_id = ctx.state.read().session.active_session_id().clone();

        // When a forced fetch opens with zero results owed — nothing is
        // configured, so no per-provider event can ever follow.
        ctx.harness
            .publish(CatalogFetchStarted {
                session_id: session_id.clone(),
                expected: 0,
            })
            .await;

        // Then the table is pushed and the cache announced once, so the
        // web UI's button resolves rather than spinning.
        let stored_events = await_recorded(&stored, 1, std::time::Duration::from_secs(2)).await;
        assert_eq!(stored_events.len(), 1, "a zero-result force still closes");
        jinn_testutil::wait::wait_for(std::time::Duration::from_secs(2), || {
            ctx.state
                .read()
                .session
                .get(&session_id)
                .is_some_and(|s| s.history().len() == 1)
        })
        .await;
        let state = ctx.state.read();
        let session = state.session.get(&session_id).expect("session");
        assert!(matches!(
            &session.history()[0].kind,
            jinn_core_types::ChatEntryKind::Transient(content) if content.contains("no providers")
        ));
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn cache_stored_event_fires_on_the_boot_path() {
        // Given a provider actor with a tap on ModelCacheStored.
        let ctx = create_ctx().await;
        let registry = ProviderRegistry::from_config(sample_config()).expect("registry");
        ctx.deps.services.provider_registry.replace(registry);
        let stored: Recorder<jinn_provider_selection_msg::ModelCacheStored> =
            ctx.harness.spawn_recorder().await;
        ctx.spawn_provider_actor();

        // When the boot cache load lands.
        ctx.harness
            .publish(ModelCacheLoaded {
                cache: cache_with_ollama_llama3(None),
            })
            .await;

        // Then one ModelCacheStored was delivered and the cell holds
        // the cache — the boot path pushes too, not just refresh.
        let stored_events = await_recorded(&stored, 1, std::time::Duration::from_secs(2)).await;
        assert_eq!(stored_events.len(), 1);
        let _ = ctx.await_model_cache().await;
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn model_cache_loaded_preserves_timestamp() {
        // Given a provider actor with a cache that has a timestamp.
        let ctx = create_ctx().await;
        let registry = ProviderRegistry::from_config(sample_config()).expect("registry");
        ctx.deps.services.provider_registry.replace(registry);
        ctx.spawn_provider_actor();

        let ts = jiff::Timestamp::now();
        let mut cache = cache_with_ollama_llama3(None);
        cache.last_updated_at = Some(ts);

        // When publishing ModelCacheLoaded via bus.
        ctx.harness.publish(ModelCacheLoaded { cache }).await;

        // Then the cache's timestamp survives the load.
        let loaded = ctx.await_model_cache().await;
        assert!(loaded.last_updated_at.is_some());
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn a_landed_listing_fills_context_length_from_registry_when_api_returns_none() {
        // Given a registry with zai provider that has context_length: Some(128_000).
        let config = ProvidersConfig {
            providers: BTreeMap::from([(
                "zai".to_owned(),
                ProviderEntry {
                    model_info: Vec::new(),
                    backend: "openai-compat".to_owned(),
                    models: vec!["zai-1.5".to_owned()],
                    base_url: Some("https://api.z.ai/api/coding/paas/v4".to_owned()),
                    api_key_env: None,
                    account: None,
                    requires_key: false,
                    extra_body: None,
                    context_length: Some(128_000),
                },
            )]),
            aliases: vec![],
            default_provider: None,
            endpoint_defaults: vec![],
        };
        let ctx = create_ctx().await;
        let services = ctx.deps.services.clone();
        let registry = ProviderRegistry::from_config(config).expect("registry");
        services.provider_registry.replace(registry);
        ctx.spawn_provider_actor();

        ctx.harness
            .publish(ModelCacheLoaded {
                cache: ModelCache::new(),
            })
            .await;
        let _ = ctx.await_model_cache().await;

        // When the catalog fetch actor lands a zai listing whose
        // context_length is None.
        ctx.harness
            .publish(ProviderModelsFetched {
                provider: "zai".to_owned(),
                result: Ok(vec![ModelInfo {
                    id: "zai-1.5".to_owned(),
                    context_length: None,
                    input_modalities: InputModalities::text(),
                    output_modalities: OutputModalities::text(),
                }]),
            })
            .await;

        // Then the context length comes from the registry, not the API.
        let cache = await_entry(&ctx, "zai", "zai-1.5").await;
        assert_eq!(cache.entries["zai"][0].context_length, Some(128_000));

        // And the model is registered in the provider registry.
        let resolved = services
            .provider_registry
            .get(&jinn_provider_config::ProviderId::new(
                "zai/zai-1.5".to_owned(),
            ));
        assert!(
            resolved.is_some(),
            "model should be in registry after its listing landed"
        );
    }

    /// A `providers.toml` whose single block is an OpenRouter one, under
    /// a name the user chose rather than `openrouter` — the registry keys
    /// the listings under that name.
    fn openrouter_config_with(static_model: &str) -> ProvidersConfig {
        ProvidersConfig {
            providers: BTreeMap::from([(
                "router".to_owned(),
                ProviderEntry {
                    model_info: Vec::new(),
                    backend: "openrouter".to_owned(),
                    models: vec![static_model.to_owned()],
                    base_url: None,
                    api_key_env: None,
                    account: None,
                    requires_key: false,
                    extra_body: None,
                    context_length: None,
                },
            )]),
            aliases: vec![],
            default_provider: None,
            endpoint_defaults: vec![],
        }
    }

    fn text_model(id: &str) -> ModelInfo {
        ModelInfo {
            id: id.to_owned(),
            context_length: None,
            input_modalities: InputModalities::text(),
            output_modalities: OutputModalities::text(),
        }
    }

    /// A ctx with the OpenRouter registry installed and a standing cache
    /// in the cell — the state production is in once boot has loaded the
    /// disk cache, which is the only state a listing can merge into.
    async fn ctx_with_openrouter_and_standing_cache(static_model: &str) -> Ctx {
        let ctx = create_ctx().await;
        let registry =
            ProviderRegistry::from_config(openrouter_config_with(static_model)).expect("registry");
        ctx.deps.services.provider_registry.replace(registry);
        ctx.spawn_provider_actor();
        let mut standing = ModelCache::new();
        standing
            .entries
            .insert("router".to_owned(), vec![text_model(static_model)]);
        ctx.harness
            .publish(ModelCacheLoaded { cache: standing })
            .await;
        ctx.await_model_cache().await;
        ctx
    }

    /// Lands an OpenRouter listing as the catalog fetch actor publishes
    /// it: the raw view (empty here — the provider actor reads only the
    /// `ModelInfo` view) and the cache view.
    async fn hand_off(ctx: &Ctx, models: Vec<ModelInfo>) {
        ctx.harness
            .publish(OpenRouterModelsFetched {
                provider: Some("router".to_owned()),
                raw: Vec::new(),
                models,
            })
            .await;
    }

    /// Waits until the cell's cache holds `id` under `router`.
    async fn await_cached(ctx: &Ctx, id: &str) -> ModelCache {
        let cell = ctx.cell();
        let id = id.to_owned();
        jinn_testutil::wait::await_cell(&cell, std::time::Duration::from_secs(2), move |c| {
            c.model_cache
                .as_ref()
                .is_some_and(|cache| cache.entries["router"].iter().any(|m| m.id == id))
        })
        .await;
        ctx.cell_model_cache().expect("cache set after the wait")
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn a_fetched_openrouter_listing_makes_a_new_model_resolvable() {
        // Given a standing cache holding only the static model.
        let ctx = ctx_with_openrouter_and_standing_cache("anthropic/claude-sonnet-4.5").await;

        // When the catalog fetch actor lands a listing the registry has never seen.
        hand_off(&ctx, vec![text_model("deepseek/deepseek-flash-1214")]).await;
        await_cached(&ctx, "deepseek/deepseek-flash-1214").await;

        // Then dispatch can resolve it through the registry.
        let resolved =
            ctx.deps
                .services
                .provider_registry
                .get(&jinn_provider_config::ProviderId::new(
                    "router/deepseek/deepseek-flash-1214".to_owned(),
                ));
        assert!(
            resolved.is_some(),
            "a fetched model must be resolvable by create_factory"
        );
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn a_fetched_openrouter_listing_lands_in_the_cell_and_the_disk_cache() {
        // Given a standing cache holding only the static model.
        let ctx = ctx_with_openrouter_and_standing_cache("anthropic/claude-sonnet-4.5").await;

        // When an OpenRouter listing lands.
        hand_off(&ctx, vec![text_model("deepseek/deepseek-flash-1214")]).await;
        let cache = await_cached(&ctx, "deepseek/deepseek-flash-1214").await;

        // Then the cell's cache and the disk cache both carry it.
        assert!(
            cache.entries["router"]
                .iter()
                .any(|m| m.id == "deepseek/deepseek-flash-1214")
        );
        let disk = ModelCache::load(&ctx.deps.services.paths.cache_path())
            .expect("the disk cache loads")
            .expect("a landed listing writes the disk cache");
        assert!(
            disk.entries["router"]
                .iter()
                .any(|m| m.id == "deepseek/deepseek-flash-1214")
        );
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn a_fetched_openrouter_listing_keeps_a_static_model_wins_over_the_listing() {
        // Given a static model in providers.toml and a standing cache.
        let ctx = ctx_with_openrouter_and_standing_cache("deepseek/deepseek-flash-1214").await;

        // When the listing names the same id with a different context.
        let mut listing = text_model("deepseek/deepseek-flash-1214");
        listing.context_length = Some(1);
        hand_off(&ctx, vec![listing]).await;
        await_cached(&ctx, "deepseek/deepseek-flash-1214").await;

        // Then the registry still holds the static entry, not a remote one.
        let resolved =
            ctx.deps
                .services
                .provider_registry
                .get(&jinn_provider_config::ProviderId::new(
                    "router/deepseek/deepseek-flash-1214".to_owned(),
                ));
        assert!(
            resolved.is_some_and(|p| !p.is_remote),
            "a static model must win over a fetched listing with the same id"
        );
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn a_fetched_openrouter_listing_keeps_other_providers_models() {
        // Given a standing cache that also holds an ollama model.
        let ctx = create_ctx().await;
        let mut config = openrouter_config_with("anthropic/claude-sonnet-4.5");
        config.providers.insert(
            "ollama".to_owned(),
            ProviderEntry {
                model_info: Vec::new(),
                backend: "openai-compat".to_owned(),
                models: vec!["llama3".to_owned()],
                base_url: Some("http://localhost:11434/v1".to_owned()),
                api_key_env: None,
                account: None,
                requires_key: false,
                extra_body: None,
                context_length: None,
            },
        );
        let registry = ProviderRegistry::from_config(config).expect("registry");
        ctx.deps.services.provider_registry.replace(registry);
        ctx.spawn_provider_actor();
        let mut standing = ModelCache::new();
        standing.entries.insert(
            "router".to_owned(),
            vec![text_model("anthropic/claude-sonnet-4.5")],
        );
        standing
            .entries
            .insert("ollama".to_owned(), vec![text_model("llama3")]);
        ctx.harness
            .publish(ModelCacheLoaded { cache: standing })
            .await;
        ctx.await_model_cache().await;

        // When an OpenRouter listing lands.
        hand_off(&ctx, vec![text_model("deepseek/deepseek-flash-1214")]).await;
        let cache = await_cached(&ctx, "deepseek/deepseek-flash-1214").await;

        // Then the ollama model is still in the cell's cache.
        assert!(
            cache.entries["ollama"].iter().any(|m| m.id == "llama3"),
            "a landed listing must not drop another provider's models"
        );
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn a_fetched_listing_replaces_the_providers_entry_and_drops_a_model_it_no_longer_names() {
        // Given a standing cache whose router entry names two models.
        let ctx = ctx_with_openrouter_and_standing_cache("anthropic/claude-sonnet-4.5").await;
        ctx.cell().update(|cell| {
            if let Some(cache) = cell.model_cache.as_mut() {
                cache
                    .entries
                    .get_mut("router")
                    .expect("router entry")
                    .push(text_model("gone/gone-model"));
            }
        });

        // When a listing lands naming only the other model.
        hand_off(&ctx, vec![text_model("deepseek/deepseek-flash-1214")]).await;
        let cache = await_cached(&ctx, "deepseek/deepseek-flash-1214").await;

        // Then the entry is the listing — the dropped model is gone and
        // the standing one with it, nothing appended.
        let ids: Vec<&str> = cache.entries["router"]
            .iter()
            .map(|m| m.id.as_str())
            .collect();
        assert_eq!(ids, vec!["deepseek/deepseek-flash-1214"]);
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn a_fetched_listing_updates_a_model_whose_modalities_changed_upstream() {
        // Given a standing cache holding a model as text-only.
        let ctx = ctx_with_openrouter_and_standing_cache("anthropic/claude-sonnet-4.5").await;

        // When the listing names the same model with an image input.
        let mut changed = text_model("anthropic/claude-sonnet-4.5");
        changed
            .input_modalities
            .insert(jinn_provider::Modality::Image);
        hand_off(&ctx, vec![changed]).await;
        // The id was already present, so wait on the bit the replacement
        // carries — the one observable that distinguishes it from the
        // standing record.
        let cell = ctx.cell();
        jinn_testutil::wait::await_cell(&cell, std::time::Duration::from_secs(2), |c| {
            c.model_cache
                .as_ref()
                .and_then(|cache| cache.entries.get("router"))
                .is_some_and(|models| {
                    models.first().is_some_and(|m| {
                        m.input_modalities.contains(jinn_provider::Modality::Image)
                    })
                })
        })
        .await;

        // Then the cached model carries the new bit — a replacement, not
        // the standing record kept on an id collision.
        let cache = ctx.cell_model_cache().expect("cache set after the wait");
        assert!(
            cache.entries["router"][0]
                .input_modalities
                .contains(jinn_provider::Modality::Image)
        );
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn a_fetched_openrouter_listing_without_a_standing_cache_is_dropped() {
        // Given an actor whose cell holds no cache — boot has not loaded
        // one, and discovery has not run.
        let ctx = create_ctx().await;
        let registry =
            ProviderRegistry::from_config(openrouter_config_with("anthropic/claude-sonnet-4.5"))
                .expect("registry");
        ctx.deps.services.provider_registry.replace(registry);
        let stored: Recorder<jinn_provider_selection_msg::ModelCacheStored> =
            ctx.harness.spawn_recorder().await;
        ctx.spawn_provider_actor();

        // When an OpenRouter listing lands.
        hand_off(&ctx, vec![text_model("deepseek/deepseek-flash-1214")]).await;
        // The settle is the signal that the actor has finished with the
        // event: a stored event would follow any write, and the stream
        // has gone quiet without one.
        jinn_testutil::wait::await_settled(
            &stored,
            std::time::Duration::from_millis(200),
            std::time::Duration::from_secs(10),
        )
        .await;

        // Then nothing was written — the boot load will carry the full
        // catalog, and a partial one written now would be replaced.
        assert!(
            ctx.cell_model_cache().is_none(),
            "a listing with nothing to merge into must not create a cache"
        );
        assert!(
            ctx.deps
                .services
                .provider_registry
                .get(&jinn_provider_config::ProviderId::new(
                    "router/deepseek/deepseek-flash-1214".to_owned(),
                ))
                .is_none(),
            "a dropped listing must not reach the registry"
        );
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn a_fetched_openrouter_listing_outside_a_force_prints_no_table() {
        // Given a standing cache and an empty session.
        let ctx = ctx_with_openrouter_and_standing_cache("anthropic/claude-sonnet-4.5").await;
        let session_id = ctx.state.read().session.active_session_id().clone();

        // When an OpenRouter listing lands outside a forced fetch.
        hand_off(&ctx, vec![text_model("deepseek/deepseek-flash-1214")]).await;
        await_cached(&ctx, "deepseek/deepseek-flash-1214").await;

        // Then the session's history is untouched — only a forced fetch
        // reports.
        let history_len = ctx
            .state
            .read()
            .session
            .get(&session_id)
            .map_or(0, |s| s.history().len());
        assert_eq!(
            history_len, 0,
            "an age-restricted landing must not print into the chat"
        );
    }

    /// Puts a standing (empty) cache in the cell so a landed listing has
    /// something to merge into — the state boot leaves the actor in.
    /// Waits until the cell's cache holds `id` under `provider`.
    async fn await_entry(ctx: &Ctx, provider: &str, id: &str) -> ModelCache {
        let cell = ctx.cell();
        let (provider, id) = (provider.to_owned(), id.to_owned());
        jinn_testutil::wait::await_cell(&cell, std::time::Duration::from_secs(2), move |c| {
            c.model_cache
                .as_ref()
                .and_then(|cache| cache.entries.get(&provider))
                .is_some_and(|models| models.iter().any(|m| m.id == id))
        })
        .await;
        ctx.cell_model_cache().expect("cache set after the wait")
    }

    async fn seed_empty_standing_cache(ctx: &Ctx) {
        ctx.harness
            .publish(ModelCacheLoaded {
                cache: ModelCache::new(),
            })
            .await;
        // The event's write is the actor's. Wait for the actor to go
        // quiet so the merge below is not racing the boot write: the
        // stored event rides strictly after it.
        let stored: Recorder<jinn_provider_selection_msg::ModelCacheStored> =
            ctx.harness.spawn_recorder().await;
        let _ = ctx.await_model_cache().await;
        jinn_testutil::wait::await_settled(
            &stored,
            std::time::Duration::from_millis(200),
            std::time::Duration::from_secs(10),
        )
        .await;
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn a_forced_fetch_appends_its_summary_table_to_the_asking_session() {
        // Given a provider actor with a standing cache and an empty session.
        let ctx = create_ctx().await;
        ctx.spawn_provider_actor();
        seed_empty_standing_cache(&ctx).await;
        let session_id = ctx.state.read().session.active_session_id().clone();
        ctx.harness
            .publish(CatalogFetchStarted {
                session_id: session_id.clone(),
                expected: 2,
            })
            .await;

        // When both results the force promised have landed — one listing,
        // one failure.
        ctx.harness
            .publish(ProviderModelsFetched {
                provider: "ollama".to_owned(),
                result: Ok(vec![text_model("llama3")]),
            })
            .await;
        ctx.harness
            .publish(ProviderModelsFetched {
                provider: "zai".to_owned(),
                result: Err("API key not resolved".to_owned()),
            })
            .await;

        // Then the session history holds exactly one transient entry: the
        // table, naming the provider that answered and the one that did not.
        // The wait is on the history itself: a fixed sleep would be a guess
        // at how long the actor takes, and a guess that is wrong in the
        // direction that makes the assertion pass vacuously.
        jinn_testutil::wait::wait_for(std::time::Duration::from_secs(2), || {
            ctx.state
                .read()
                .session
                .get(&session_id)
                .is_some_and(|s| s.history().len() == 1)
        })
        .await;
        let state = ctx.state.read();
        let session = state.session.get(&session_id).expect("session");
        assert_eq!(session.history().len(), 1, "one table per forced fetch");
        assert!(matches!(
            &session.history()[0].kind,
            jinn_core_types::ChatEntryKind::Transient(content)
                if content.contains("ollama") && content.contains('1')
                    && content.contains("zai") && content.contains("API key not resolved")
        ));
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn a_landed_listing_block_config_beats_api_value() {
        // Given a registry with ollama provider that has context_length: Some(4096).
        let config = ProvidersConfig {
            providers: BTreeMap::from([(
                "ollama".to_owned(),
                ProviderEntry {
                    model_info: Vec::new(),
                    backend: "openai-compat".to_owned(),
                    models: vec!["llama3".to_owned()],
                    base_url: Some("http://localhost:11434/v1".to_owned()),
                    api_key_env: None,
                    account: None,
                    requires_key: false,
                    extra_body: None,
                    context_length: Some(4096),
                },
            )]),
            aliases: vec![],
            default_provider: None,
            endpoint_defaults: vec![],
        };
        let ctx = create_ctx().await;
        let services = ctx.deps.services.clone();
        let registry = ProviderRegistry::from_config(config).expect("registry");
        services.provider_registry.replace(registry);
        ctx.spawn_provider_actor();

        seed_empty_standing_cache(&ctx).await;

        // When a listing lands where the API returned context_length: Some(8192).
        let mut listing = text_model("llama3");
        listing.context_length = Some(8192);
        ctx.harness
            .publish(ProviderModelsFetched {
                provider: "ollama".to_owned(),
                result: Ok(vec![listing]),
            })
            .await;

        // Then the configured block value wins over the API's.
        let cache = await_entry(&ctx, "ollama", "llama3").await;
        assert_eq!(cache.entries["ollama"][0].context_length, Some(4096));
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn a_landed_listing_leaves_none_when_neither_source_has_context_length() {
        // Given a provider actor with a standing cache.
        let ctx = create_ctx().await;
        let registry = ProviderRegistry::from_config(sample_config()).expect("registry");
        ctx.deps.services.provider_registry.replace(registry);
        ctx.spawn_provider_actor();
        seed_empty_standing_cache(&ctx).await;

        // When a listing lands where the API also returned context_length: None.
        ctx.harness
            .publish(ProviderModelsFetched {
                provider: "ollama".to_owned(),
                result: Ok(vec![text_model("llama3")]),
            })
            .await;

        // Then the context length stays unset.
        let cache = await_entry(&ctx, "ollama", "llama3").await;
        assert_eq!(cache.entries["ollama"][0].context_length, None);
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn a_landed_listing_for_a_provider_not_in_the_registry_keeps_its_own_values() {
        // Given a provider actor with a standing cache and no groq block.
        let ctx = create_ctx().await;
        ctx.spawn_provider_actor();
        seed_empty_standing_cache(&ctx).await;

        // When a listing lands for groq (not in the registry).
        ctx.harness
            .publish(ProviderModelsFetched {
                provider: "groq".to_owned(),
                result: Ok(vec![text_model("llama3")]),
            })
            .await;

        // Then the unregistered provider is left as the fetch reported it.
        let cache = await_entry(&ctx, "groq", "llama3").await;
        assert_eq!(cache.entries["groq"][0].context_length, None);
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn model_cache_loaded_fills_context_length_from_registry_when_cache_has_none() {
        // Given a registry with zai provider that has context_length: Some(128_000).
        let config = ProvidersConfig {
            providers: BTreeMap::from([(
                "zai".to_owned(),
                ProviderEntry {
                    model_info: Vec::new(),
                    backend: "openai-compat".to_owned(),
                    models: vec!["zai-1.5".to_owned()],
                    base_url: Some("https://api.z.ai/api/coding/paas/v4".to_owned()),
                    api_key_env: None,
                    account: None,
                    requires_key: false,
                    extra_body: None,
                    context_length: Some(128_000),
                },
            )]),
            aliases: vec![],
            default_provider: None,
            endpoint_defaults: vec![],
        };
        let ctx = create_ctx().await;
        let services = ctx.deps.services.clone();
        let registry = ProviderRegistry::from_config(config).expect("registry");
        services.provider_registry.replace(registry);
        ctx.spawn_provider_actor();

        // When publishing ModelCacheLoaded with cache that has context_length: None.
        let cache = cache_with_ollama_llama3(None);
        let mut cache = cache;
        cache.entries.clear();
        cache.entries.insert(
            "zai".to_owned(),
            vec![ModelInfo {
                id: "zai-1.5".to_owned(),
                context_length: None,
                input_modalities: InputModalities::text(),
                output_modalities: OutputModalities::text(),
            }],
        );
        cache.last_updated_at = Some(jiff::Timestamp::now());

        ctx.harness.publish(ModelCacheLoaded { cache }).await;

        // Then the registry supplies the context length the cache lacked.
        let loaded = ctx.await_model_cache().await;
        assert_eq!(loaded.entries["zai"][0].context_length, Some(128_000));

        // And the model is registered in the provider registry.
        let resolved = services
            .provider_registry
            .get(&jinn_provider_config::ProviderId::new(
                "zai/zai-1.5".to_owned(),
            ));
        assert!(
            resolved.is_some(),
            "model should be in registry after ModelCacheLoaded"
        );
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn model_cache_loaded_block_config_beats_api_value() {
        // Given a registry with ollama provider that has context_length: Some(4096).
        let config = ProvidersConfig {
            providers: BTreeMap::from([(
                "ollama".to_owned(),
                ProviderEntry {
                    model_info: Vec::new(),
                    backend: "openai-compat".to_owned(),
                    models: vec!["llama3".to_owned()],
                    base_url: Some("http://localhost:11434/v1".to_owned()),
                    api_key_env: None,
                    account: None,
                    requires_key: false,
                    extra_body: None,
                    context_length: Some(4096),
                },
            )]),
            aliases: vec![],
            default_provider: None,
            endpoint_defaults: vec![],
        };
        let ctx = create_ctx().await;
        let services = ctx.deps.services.clone();
        let registry = ProviderRegistry::from_config(config).expect("registry");
        services.provider_registry.replace(registry);
        ctx.spawn_provider_actor();

        // When publishing ModelCacheLoaded with cache that has context_length: Some(8192).
        let cache = cache_with_ollama_llama3(Some(8192));

        ctx.harness.publish(ModelCacheLoaded { cache }).await;

        // Then the configured block value wins over the API's.
        let loaded = ctx.await_model_cache().await;
        assert_eq!(loaded.entries["ollama"][0].context_length, Some(4096));
    }

    /// Seeds a minimal models.dev user file into the harness's temp cache dir
    /// marking `model_id` image-capable (or not). Without this, the harness's
    /// temp-root `AppPaths` has no models.dev data and precedence over
    /// models.dev would go untested.
    fn seed_models_dev(
        services: &jinn_kernel::common::services::Services,
        model_id: &str,
        image: bool,
    ) {
        let inputs: Vec<&str> = if image {
            vec!["text", "image"]
        } else {
            vec!["text"]
        };
        let body = serde_json::json!({
            "data": {
                "ollama": {
                    "models": {
                        model_id: { "modality": { "input": inputs } }
                    }
                }
            }
        });
        let path = services.paths.models_dev_user_path();
        std::fs::create_dir_all(path.parent().expect("parent")).expect("create cache dir");
        std::fs::write(path, body.to_string()).expect("write models.dev");
    }

    /// Seeds a market models listing into the harness's temp OpenRouter cache
    /// dir, in the shape the market actor writes (`{fetched_at, value}`),
    /// naming `inputs` for `model_id`. This is what the self-heal reads.
    fn seed_market_listing(
        services: &jinn_kernel::common::services::Services,
        model_id: &str,
        inputs: &[&str],
    ) {
        let path = crate::listing_self_heal::market_listing_path(&services.paths);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("create cache dir");
        let body = serde_json::json!({
            "fetched_at": "2026-12-27T22:04:48.772502911Z",
            "value": {"data": [{"id": model_id, "architecture": {"input_modalities": inputs, "output_modalities": ["text"]}}]}
        });
        std::fs::write(path, body.to_string()).expect("write market listing");
    }

    fn config_with_model_info() -> ProvidersConfig {
        config_with_model_info_modalities(vec!["text".to_owned(), "image".to_owned()])
    }

    fn config_with_model_info_modalities(modalities: Vec<String>) -> ProvidersConfig {
        use jinn_provider_config::ModelInfoEntry;
        ProvidersConfig {
            providers: BTreeMap::from([(
                "ollama".to_owned(),
                ProviderEntry {
                    model_info: vec![ModelInfoEntry {
                        id: "llama3".to_owned(),
                        context_length: Some(16384),
                        input_modalities: Some(modalities),
                        extra_body: None,
                    }],
                    backend: "openai-compat".to_owned(),
                    models: vec!["llama3".to_owned()],
                    base_url: Some("http://localhost:11434/v1".to_owned()),
                    api_key_env: None,
                    account: None,
                    requires_key: false,
                    extra_body: None,
                    context_length: None,
                },
            )]),
            aliases: vec![],
            default_provider: None,
            endpoint_defaults: vec![],
        }
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn model_cache_loaded_per_model_config_beats_api_value() {
        // Given a registry with a per-model context_length of 16384 and
        // models.dev data that would leave the model text-only.
        let ctx = create_ctx().await;
        let services = ctx.deps.services.clone();
        seed_models_dev(&services, "llama3", false);
        let registry = ProviderRegistry::from_config(config_with_model_info()).expect("registry");
        services.provider_registry.replace(registry);
        ctx.spawn_provider_actor();

        // When publishing ModelCacheLoaded with an API-discovered value of 8192.
        let cache = cache_with_ollama_llama3(Some(8192));
        ctx.harness.publish(ModelCacheLoaded { cache }).await;
        let loaded = ctx.await_model_cache().await;
        // Then the per-model configuration wins over the API-discovered value.
        assert_eq!(loaded.entries["ollama"][0].context_length, Some(16384));
        // And the configured modalities replace the discovered text-only value.
        assert!(
            loaded.entries["ollama"][0]
                .input_modalities
                .contains(Modality::Image)
        );
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn model_info_naming_every_wire_modality_lands_each_bit() {
        // Given a registry whose model_info names all five modalities.
        let ctx = create_ctx().await;
        let services = ctx.deps.services.clone();
        seed_models_dev(&services, "llama3", false);
        let config = config_with_model_info_modalities(
            ["video", "audio", "file", "image", "text"]
                .map(str::to_owned)
                .to_vec(),
        );
        let registry = ProviderRegistry::from_config(config).expect("registry");
        services.provider_registry.replace(registry);
        ctx.spawn_provider_actor();

        // When a cache load applies the config override.
        ctx.harness
            .publish(ModelCacheLoaded {
                cache: cache_with_ollama_llama3(Some(8192)),
            })
            .await;
        let loaded = ctx.await_model_cache().await;

        let model = &loaded.entries["ollama"][0];

        // Then the model carries every named modality, `file` included —
        // And the display shows every one a surface can name.
        assert!(model.input_modalities.contains(Modality::File));
        assert_eq!(model.input_modalities.display(), "tiva");
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn model_cache_loaded_heals_a_text_only_openrouter_model_from_the_market_listing() {
        // Given an OpenRouter block, a cache that recorded its model as
        // text-only (as discovery did before it read input modalities), and
        // a market listing that names text, image, and video for it.
        let ctx = create_ctx().await;
        let services = ctx.deps.services.clone();
        seed_market_listing(
            &services,
            "moonshotai/kimi-k3.2-flash",
            &["text", "image", "video"],
        );
        let registry =
            ProviderRegistry::from_config(openrouter_config_with("moonshotai/kimi-k3.2-flash"))
                .expect("registry");
        services.provider_registry.replace(registry);
        ctx.spawn_provider_actor();

        let mut cache = ModelCache::new();
        cache.entries.insert(
            "router".to_owned(),
            vec![ModelInfo {
                id: "moonshotai/kimi-k3.2-flash".to_owned(),
                context_length: Some(1_048_576),
                input_modalities: InputModalities::text(),
                output_modalities: OutputModalities::text(),
            }],
        );

        // When a cache load walks the enrichment pipeline.
        ctx.harness.publish(ModelCacheLoaded { cache }).await;
        let loaded = ctx.await_model_cache().await;

        // Then the model carries what the listing named — the stale cache healed on load.
        assert_eq!(
            loaded.entries["router"][0].input_modalities.display(),
            "tiv"
        );
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn model_cache_loaded_never_reduces_a_models_input_modalities() {
        // Given a cache that already records image, and a market listing
        // that names only text for the same model.
        let ctx = create_ctx().await;
        let services = ctx.deps.services.clone();
        seed_market_listing(&services, "m", &["text"]);
        let registry =
            ProviderRegistry::from_config(openrouter_config_with("m")).expect("registry");
        services.provider_registry.replace(registry);
        ctx.spawn_provider_actor();

        let mut standing = InputModalities::text();
        standing.insert(Modality::Image);
        let mut cache = ModelCache::new();
        cache.entries.insert(
            "router".to_owned(),
            vec![ModelInfo {
                id: "m".to_owned(),
                context_length: None,
                input_modalities: standing,
                output_modalities: OutputModalities::text(),
            }],
        );

        // When a cache load walks the enrichment pipeline.
        ctx.harness.publish(ModelCacheLoaded { cache }).await;
        let loaded = ctx.await_model_cache().await;

        // Then the image bit is still there — enrichment only ever adds.
        assert_eq!(loaded.entries["router"][0].input_modalities.display(), "ti");
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn model_cache_loaded_injects_static_only_model() {
        // Given a registry whose model_info targets a model with no cache entry.
        let ctx = create_ctx().await;
        let services = ctx.deps.services.clone();
        let registry = ProviderRegistry::from_config(config_with_model_info()).expect("registry");
        services.provider_registry.replace(registry);
        ctx.spawn_provider_actor();

        // When publishing a ModelCacheLoaded that lacks the configured model.
        let mut cache = ModelCache::new();
        cache.entries.insert(
            "ollama".to_owned(),
            vec![ModelInfo {
                id: "mistral".to_owned(),
                context_length: None,
                input_modalities: InputModalities::text(),
                output_modalities: OutputModalities::text(),
            }],
        );
        cache.last_updated_at = Some(jiff::Timestamp::now());
        ctx.harness.publish(ModelCacheLoaded { cache }).await;
        let loaded = ctx.await_model_cache().await;
        let injected = loaded.entries["ollama"]
            .iter()
            .find(|m| m.id == "llama3")
            .expect("injected entry");
        // Then the statically configured model is injected.
        assert_eq!(injected.context_length, Some(16384));
        assert!(injected.input_modalities.contains(Modality::Image));
        // And no duplicate entries were created.
        assert_eq!(loaded.entries["ollama"].len(), 2);
    }

    fn sample_config_with_block_ctx() -> ProvidersConfig {
        ProvidersConfig {
            providers: BTreeMap::from([(
                "ollama".to_owned(),
                ProviderEntry {
                    model_info: Vec::new(),
                    backend: "openai-compat".to_owned(),
                    models: vec!["llama3".to_owned()],
                    base_url: Some("http://localhost:11434/v1".to_owned()),
                    api_key_env: None,
                    account: None,
                    requires_key: false,
                    extra_body: None,
                    context_length: Some(4096),
                },
            )]),
            aliases: vec![],
            default_provider: None,
            endpoint_defaults: vec![],
        }
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn model_cache_loaded_injects_block_level_only_static_model() {
        // Given a registry with a block-level context_length and no model_info.
        let ctx = create_ctx().await;
        let services = ctx.deps.services.clone();
        let registry =
            ProviderRegistry::from_config(sample_config_with_block_ctx()).expect("registry");
        services.provider_registry.replace(registry);
        ctx.spawn_provider_actor();

        // When publishing a ModelCacheLoaded that lacks the static model entirely.
        let mut cache = ModelCache::new();
        cache.entries.insert(
            "ollama".to_owned(),
            vec![ModelInfo {
                id: "mistral".to_owned(),
                context_length: None,
                input_modalities: InputModalities::text(),
                output_modalities: OutputModalities::text(),
            }],
        );
        cache.last_updated_at = Some(jiff::Timestamp::now());
        ctx.harness.publish(ModelCacheLoaded { cache }).await;
        let loaded = ctx.await_model_cache().await;
        let injected = loaded.entries["ollama"]
            .iter()
            .find(|m| m.id == "llama3")
            .expect("injected entry");
        // Then the block-level static model is injected.
        assert_eq!(injected.context_length, Some(4096));
        // And no duplicate entries.
        assert_eq!(loaded.entries["ollama"].len(), 2);
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn model_cache_loaded_config_modalities_beat_models_dev_enrichment() {
        // Given a config that explicitly declares llama3 text-only while the
        // seeded models.dev data marks it image-capable.
        let config = config_with_model_info_modalities(vec!["text".to_owned()]);
        let ctx = create_ctx().await;
        let services = ctx.deps.services.clone();
        seed_models_dev(&services, "llama3", true);
        let registry = ProviderRegistry::from_config(config).expect("registry");
        services.provider_registry.replace(registry);
        ctx.spawn_provider_actor();

        // When publishing ModelCacheLoaded for that model.
        let cache = cache_with_ollama_llama3(Some(8192));
        ctx.harness.publish(ModelCacheLoaded { cache }).await;
        let loaded = ctx.await_model_cache().await;
        // Then the configured text-only modality wins over the models.dev stamp.
        assert!(
            !loaded.entries["ollama"][0]
                .input_modalities
                .contains(Modality::Image),
            "config [\"text\"] must beat models.dev image stamping"
        );
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn merge_from_models_dev_fills_none() {
        // Given a cache with context_length: None and models.dev data.
        let mut cache = ModelCache::new();
        cache.entries.insert(
            "zai".to_owned(),
            vec![ModelInfo {
                id: "glm-5.1".to_owned(),
                context_length: None,
                input_modalities: InputModalities::text(),
                output_modalities: OutputModalities::text(),
            }],
        );

        let mut models_dev = jinn_provider_config::ModelsDevData::new();
        models_dev
            .context_lengths
            .insert("glm-5.1".to_owned(), 200_000);

        // When merging.
        super::merge_models_dev_data(&mut cache, &models_dev);

        // Then the model now has context_length from models.dev.
        assert_eq!(cache.entries["zai"][0].context_length, Some(200_000));
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn merge_from_models_dev_does_not_overwrite_existing() {
        // Given a cache with context_length: Some(100000) and models.dev has 200000.
        let mut cache = ModelCache::new();
        cache.entries.insert(
            "openai".to_owned(),
            vec![ModelInfo {
                id: "gpt-4o".to_owned(),
                context_length: Some(100_000),
                input_modalities: InputModalities::text(),
                output_modalities: OutputModalities::text(),
            }],
        );

        let mut models_dev = jinn_provider_config::ModelsDevData::new();
        models_dev
            .context_lengths
            .insert("gpt-4o".to_owned(), 200_000);

        // When merging.
        super::merge_models_dev_data(&mut cache, &models_dev);

        // Then the existing value is preserved.
        assert_eq!(cache.entries["openai"][0].context_length, Some(100_000));
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn merge_from_models_dev_leaves_none_when_not_in_data() {
        // Given a cache with an unknown model.
        let mut cache = ModelCache::new();
        cache.entries.insert(
            "local".to_owned(),
            vec![ModelInfo {
                id: "my-custom-llama".to_owned(),
                context_length: None,
                input_modalities: InputModalities::text(),
                output_modalities: OutputModalities::text(),
            }],
        );

        let models_dev = jinn_provider_config::ModelsDevData::new();

        // When merging with empty models.dev data.
        super::merge_models_dev_data(&mut cache, &models_dev);

        // Then it stays None.
        assert_eq!(cache.entries["local"][0].context_length, None);
    }

    /// A single-model cache entry keyed by provider, holding one model with
    /// the given id and context length.
    fn one_model(
        provider: &str,
        model_id: &str,
        context_length: Option<u32>,
    ) -> (String, Vec<ModelInfo>) {
        (
            provider.to_owned(),
            vec![ModelInfo {
                id: model_id.to_owned(),
                context_length,
                input_modalities: InputModalities::text(),
                output_modalities: OutputModalities::text(),
            }],
        )
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn merge_priority_is_api_then_config_then_models_dev() {
        // Given four models, one per source scenario: A already has an API
        // value, B is filled in by the config merge, C only models.dev can
        // fill, and D nothing can fill.
        let mut cache = ModelCache::new();
        for entry in [
            one_model("provider-a", "model-a", Some(100_000)),
            one_model("provider-b", "model-b", None),
            one_model("provider-c", "model-c", None),
            one_model("provider-d", "model-d", None),
        ] {
            cache.entries.insert(entry.0, entry.1);
        }

        // And a config merge that filled model-b, plus a models.dev dataset
        // carrying values for all but model-d.
        cache.entries.get_mut("provider-b").unwrap()[0].context_length = Some(64_000);
        let mut models_dev = jinn_provider_config::ModelsDevData::new();
        for (id, context_length) in [
            ("model-a", 999_999),
            ("model-b", 999_999),
            ("model-c", 300_000),
        ] {
            models_dev
                .context_lengths
                .insert(id.to_owned(), context_length);
        }

        // When merging from models.dev.
        super::merge_models_dev_data(&mut cache, &models_dev);

        // Then: A keeps API value, B keeps config value, C gets models.dev, D stays None.
        assert_eq!(cache.entries["provider-a"][0].context_length, Some(100_000));
        assert_eq!(cache.entries["provider-b"][0].context_length, Some(64_000));
        assert_eq!(cache.entries["provider-c"][0].context_length, Some(300_000));
        assert_eq!(cache.entries["provider-d"][0].context_length, None);
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn merge_from_models_dev_handles_multiple_providers() {
        // Given two providers with models that have None.
        let mut cache = ModelCache::new();
        cache.entries.insert(
            "zai".to_owned(),
            vec![ModelInfo {
                id: "glm-5.1".to_owned(),
                context_length: None,
                input_modalities: InputModalities::text(),
                output_modalities: OutputModalities::text(),
            }],
        );
        cache.entries.insert(
            "anthropic".to_owned(),
            vec![ModelInfo {
                id: "claude-sonnet-4-20250514".to_owned(),
                context_length: None,
                input_modalities: InputModalities::text(),
                output_modalities: OutputModalities::text(),
            }],
        );

        let mut models_dev = jinn_provider_config::ModelsDevData::new();
        models_dev
            .context_lengths
            .insert("glm-5.1".to_owned(), 200_000);
        models_dev
            .context_lengths
            .insert("claude-sonnet-4-20250514".to_owned(), 200_000);

        // When merging.
        super::merge_models_dev_data(&mut cache, &models_dev);

        // Then both providers get filled.
        assert_eq!(cache.entries["zai"][0].context_length, Some(200_000));
        assert_eq!(cache.entries["anthropic"][0].context_length, Some(200_000));
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn merge_from_models_dev_stamps_image_bit_on_disk_loaded_cache() {
        // Given a stale cache (as loaded from disk) whose model is image-capable
        // in models.dev but carries only the text-only default.
        let mut cache = ModelCache::new();
        cache.entries.insert(
            "openrouter".to_owned(),
            vec![ModelInfo {
                id: "xiaomi/mimo-v2.5".to_owned(),
                context_length: None,
                input_modalities: InputModalities::text(),
                output_modalities: OutputModalities::text(),
            }],
        );
        let mut models_dev = jinn_provider_config::ModelsDevData::new();
        models_dev
            .image_support
            .insert("xiaomi/mimo-v2.5".to_owned(), true);

        // When merging (the disk-load path re-enriches from models.dev).
        super::merge_models_dev_data(&mut cache, &models_dev);

        // Then the image bit is stamped despite the stale text-only cache.
        assert!(
            cache.entries["openrouter"][0]
                .input_modalities
                .contains(Modality::Image),
            "disk-loaded cache should gain the image bit via re-enrichment"
        );
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn handle_dispatches_provider_switch_command() {
        // Given a provider actor.
        let ctx = create_ctx().await;
        let recorder = ctx.harness.spawn_recorder::<ProviderSwitched>().await;
        ctx.spawn_provider_actor();
        let session_id = ctx.state.read().session.active_session_id().clone();

        // When telling the actor to switch (ProviderSwitch is a COMMAND:
        // point-to-point to the actor's path).
        ctx.deps
            .services
            .trouper_system
            .tell(
                ActorPath::new(PROVIDER_ACTOR_PATH),
                jinn_provider_selection_msg::ProviderSwitch {
                    session_id: session_id.clone(),
                    provider_id: ModelSelection::Single("ollama/llama3".to_owned()),
                },
            )
            .await
            .expect("switch command delivers");

        // Then the session model is updated.
        let messages = await_recorded(&recorder, 1, std::time::Duration::from_secs(2)).await;
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].provider_name, "ollama/llama3");

        let s = ctx.state.read();
        assert_eq!(
            s.session.active_session().profile().model,
            ModelSelection::Single("ollama/llama3".to_owned())
        );
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn handle_dispatches_load_provider_picker_entries_command() {
        // Given a provider actor with a registry.
        let ctx = create_ctx().await;
        let registry = ProviderRegistry::from_config(sample_config()).expect("registry");
        ctx.deps.services.provider_registry.replace(registry);
        ctx.spawn_provider_actor();

        // When telling the actor to load (a COMMAND: point-to-point).
        ctx.deps
            .services
            .trouper_system
            .tell(
                ActorPath::new(PROVIDER_ACTOR_PATH),
                LoadProviderPickerEntries,
            )
            .await
            .expect("load command delivers");

        // The picker cell is the signal that the command was processed.
        jinn_testutil::wait::wait_for(std::time::Duration::from_secs(2), || {
            !ctx.provider_picker_cell()
                .read()
                .selection
                .items()
                .is_empty()
        })
        .await;

        // Then the model picker has entries — in its own cell, since the
        // menu is slice-owned and there is no kernel-side mirror to check.
        let cell = ctx.provider_picker_cell();
        assert!(
            !cell.read().selection.items().is_empty(),
            "picker should have entries after loading"
        );
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn endpoint_load_for_non_openrouter_model_clears_loading_and_shows_placeholder() {
        // Given a provider actor whose registry has an ollama (non-OpenRouter) model,
        // and the loading flag pre-set as the open intent would.
        let ctx = create_ctx().await;
        let registry = ProviderRegistry::from_config(sample_config()).expect("registry");
        ctx.deps.services.provider_registry.replace(registry);
        ctx.spawn_provider_actor();

        ctx.state
            .write()
            .active_session_mut()
            .set_model(ModelSelection::Single("ollama/llama3".to_owned()));
        let cell = ctx.cell();
        cell.update(|c| c.endpoint_loading = true);

        // When telling the actor to load (a COMMAND: point-to-point).
        ctx.deps
            .services
            .trouper_system
            .tell(
                ActorPath::new(PROVIDER_ACTOR_PATH),
                jinn_provider_selection_msg::LoadEndpointPickerEntries,
            )
            .await
            .expect("load command delivers");
        // The picker cell is the signal that the command was processed.
        jinn_testutil::wait::wait_for(std::time::Duration::from_secs(2), || {
            !ctx.endpoint_picker_cell()
                .read()
                .selection
                .items()
                .is_empty()
        })
        .await;

        // Then loading is cleared (no stuck spinner) and a placeholder row shows.
        assert!(
            !cell.read().endpoint_loading,
            "non-OpenRouter load must clear the loading flag"
        );
        let picker = ctx.endpoint_picker_cell();
        assert!(
            !picker.read().selection.items().is_empty(),
            "non-OpenRouter load must still show the placeholder row"
        );
    }
}

/// Test-support shared by the provider actor's in-crate test modules.
#[cfg(test)]
mod test_support {
    use jinn_provider_config::{ProviderEntry, ProvidersConfig};

    /// A registry whose openrouter provider serves one model.
    pub(crate) fn openrouter_config() -> ProvidersConfig {
        ProvidersConfig {
            providers: std::collections::BTreeMap::from([(
                "openrouter".to_owned(),
                ProviderEntry {
                    model_info: Vec::new(),
                    backend: "openrouter".to_owned(),
                    models: vec!["anthropic/claude-sonnet-4".to_owned()],
                    base_url: None,
                    api_key_env: None,
                    account: None,
                    requires_key: false,
                    extra_body: None,
                    context_length: None,
                },
            )]),
            aliases: vec![],
            default_provider: None,
            endpoint_defaults: vec![],
        }
    }
}

#[cfg(test)]
mod endpoint_default_tests {
    #![allow(
        clippy::expect_used,
        clippy::panic,
        clippy::unreachable,
        clippy::indexing_slicing,
        reason = "test code"
    )]

    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use jinn_kernel::AppState;
    use jinn_kernel::common::actor_deps::ActorDeps;
    use jinn_kernel::common::bus::HarnessServices;
    use jinn_kernel::common::state::State;
    use jinn_provider_config::{
        ConfigStorage, InMemoryConfigStorage, ProviderRegistry, ProvidersConfig,
    };
    use jinn_provider_selection_msg::{ProviderCell, SetEndpointDefault, provider_state_slot};
    use jinn_testutil::bus_harness::TestHarness;
    use trouper::actor::ActorPath;

    use super::test_support::openrouter_config;
    use super::{PROVIDER_ACTOR_PATH, ProviderActor, ProviderActorDeps};

    /// A `ConfigStorage` that counts saves and can be made to fail, so the
    /// ordering guarantee ("one save per confirm", "a failed save changes
    /// nothing in memory") is observable rather than asserted by inspection.
    #[derive(Default)]
    struct CountingConfigStorage {
        saves: AtomicUsize,
        fail: bool,
    }

    impl CountingConfigStorage {
        fn failing() -> Arc<Self> {
            Arc::new(Self {
                saves: AtomicUsize::new(0),
                fail: true,
            })
        }

        fn working() -> Arc<Self> {
            Arc::new(Self::default())
        }

        fn save_count(&self) -> usize {
            self.saves.load(Ordering::SeqCst)
        }
    }

    impl ConfigStorage for CountingConfigStorage {
        fn name(&self) -> &'static str {
            "counting"
        }

        fn load(
            &self,
        ) -> Result<ProvidersConfig, error_stack::Report<jinn_provider_config::ConfigError>>
        {
            InMemoryConfigStorage::new().load()
        }

        fn save(
            &self,
            config: &ProvidersConfig,
        ) -> Result<(), error_stack::Report<jinn_provider_config::ConfigError>> {
            self.saves.fetch_add(1, Ordering::SeqCst);
            if self.fail {
                return Err(
                    error_stack::Report::new(jinn_provider_config::ConfigError::Io)
                        .attach("test storage is configured to fail"),
                );
            }
            InMemoryConfigStorage::with_config(config).save(config)
        }
    }

    /// Harness + state + deps, with a working storage and a registry built
    /// from `config`, and the provider actor spawned against them.
    async fn ctx_with(
        config: ProvidersConfig,
        storage: Arc<dyn ConfigStorage>,
    ) -> (TestHarness, State, ActorDeps) {
        let harness = TestHarness::new().await;
        let mut deps = harness.actor_deps().await;
        let slices = deps.services.slices.clone();
        let _ = slices.register(provider_state_slot(), ProviderCell::default());
        let _ = slices.register(
            jinn_provider_selection_msg::endpoint::endpoint_picker_slot(),
            jinn_provider_selection_msg::endpoint::EndpointPickerState::default(),
        );
        let _ = slices.register(
            jinn_provider_selection_msg::provider_picker_slot(),
            jinn_provider_selection_msg::ProviderPickerState::default(),
        );
        let app = AppState::default();
        app.frontend.attach_slices(slices);
        let state = State::new(app);
        deps.services
            .provider_registry
            .replace(ProviderRegistry::from_config(config).expect("registry"));
        deps.services.config_storage = jinn_provider_config::ConfigStorageService::new(storage);
        ProviderActor::spawn(
            &deps.services.trouper_system,
            ProviderActorDeps {
                deps: deps.clone(),
                state: state.clone(),
                provider_cell: deps
                    .services
                    .slices
                    .reader(&provider_state_slot())
                    .expect("provider cell"),
                endpoint_picker_cell: deps
                    .services
                    .slices
                    .reader(&jinn_provider_selection_msg::endpoint::endpoint_picker_slot())
                    .expect("endpoint picker cell"),
                provider_picker_cell: deps
                    .services
                    .slices
                    .reader(&jinn_provider_selection_msg::provider_picker_slot())
                    .expect("provider picker cell"),
            },
        );
        (harness, state, deps)
    }

    /// Tells the actor to apply a pin and waits for it to drain.
    async fn tell(deps: &ActorDeps, msg: SetEndpointDefault) {
        deps.services
            .trouper_system
            .tell(ActorPath::new(PROVIDER_ACTOR_PATH), msg)
            .await
            .expect("command delivers");
        // The handler is synchronous once dequeued; draining the actor's
        // inbox is what proves it was dequeued and run. A fixed sleep
        // would only guess at the queue hop.
        jinn_testutil::wait::await_inbox_drained(
            &deps.services.trouper_system,
            &ActorPath::new(PROVIDER_ACTOR_PATH),
            std::time::Duration::from_secs(2),
        )
        .await;
    }

    const CLAUDE: &str = "openrouter/anthropic/claude-sonnet-4";

    /// Tells the running actor to switch `session` to the single `model`,
    /// and waits for the switch to be handled.
    async fn tell_switch(deps: &ActorDeps, session: &jinn_core_types::SessionId, model: &str) {
        deps.services
            .trouper_system
            .tell(
                ActorPath::new(PROVIDER_ACTOR_PATH),
                jinn_provider_selection_msg::ProviderSwitch {
                    session_id: session.clone(),
                    provider_id: jinn_core_types::model_selection::ModelSelection::Single(
                        model.to_owned(),
                    ),
                },
            )
            .await
            .expect("switch command delivers");
        jinn_testutil::wait::await_inbox_drained(
            &deps.services.trouper_system,
            &ActorPath::new(PROVIDER_ACTOR_PATH),
            std::time::Duration::from_secs(2),
        )
        .await;
    }

    /// A config listing the two scenario models under one OpenRouter
    /// provider, with no endpoint seeded. Two models of one provider is the
    /// shape a seed written for one could reach the other through.
    #[must_use]
    fn two_model_config() -> ProvidersConfig {
        let mut config = openrouter_config();
        config
            .providers
            .get_mut("openrouter")
            .expect("the fixture provider")
            .models
            .push("openai/gpt-oss-120b".to_owned());
        config
    }

    const OTHER: &str = "openrouter/openai/gpt-oss-120b";

    #[rstest::rstest]
    #[tokio::test]
    async fn seeding_one_model_then_leaving_it_leaves_the_other_unseeded() {
        // Given two models, both at Default (auto-route).
        let storage = CountingConfigStorage::working();
        let (_harness, state, deps) = ctx_with(two_model_config(), storage).await;
        let session_id = state.read().session.active_session_id().clone();

        // When switching to the other model and seeding it, as `<c-enter>`
        // does, then switching back.
        tell_switch(&deps, &session_id, OTHER).await;
        tell(
            &deps,
            SetEndpointDefault {
                model: OTHER.to_owned(),
                tag: Some("foo".to_owned()),
            },
        )
        .await;
        tell_switch(&deps, &session_id, CLAUDE).await;

        // Then the first model is still unseeded: nothing wrote a row for it.
        let registry = &deps.services.provider_registry;
        assert_eq!(
            registry.pinned_endpoint_tag(CLAUDE),
            None,
            "model A gained a seed from a gesture on model B"
        );
        assert_eq!(registry.pinned_endpoint_tag(OTHER).as_deref(), Some("foo"));
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn set_endpoint_default_pins_the_tag_for_the_named_model() {
        // Given a registry with no endpoint seeds.
        let storage = CountingConfigStorage::working();
        let (_harness, _state, deps) = ctx_with(openrouter_config(), storage.clone()).await;

        // When the actor applies a pin.
        tell(
            &deps,
            SetEndpointDefault {
                model: CLAUDE.to_owned(),
                tag: Some("anthropic".to_owned()),
            },
        )
        .await;

        // Then the registry resolves that model to the seeded tag.
        assert_eq!(
            deps.services
                .provider_registry
                .pinned_endpoint_tag(CLAUDE)
                .as_deref(),
            Some("anthropic")
        );
        assert!(storage.save_count() > 0, "the pin must be persisted");
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn set_endpoint_default_persists_the_row_to_storage() {
        // Given a registry with no endpoint seeds.
        let storage = CountingConfigStorage::working();
        let (_harness, _state, deps) = ctx_with(openrouter_config(), storage).await;

        // When the actor applies a pin.
        tell(
            &deps,
            SetEndpointDefault {
                model: CLAUDE.to_owned(),
                tag: Some("anthropic".to_owned()),
            },
        )
        .await;

        // Then the snapshot the registry holds carries the row.
        let snapshot = deps.services.provider_registry.config_snapshot();
        assert_eq!(snapshot.endpoint_defaults.len(), 1);
        assert_eq!(snapshot.endpoint_defaults[0].model, CLAUDE);
        assert_eq!(snapshot.endpoint_defaults[0].tag, "anthropic");
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn set_endpoint_default_replaces_the_existing_row_for_the_same_model() {
        // Given a registry already seeding this model to one upstream.
        let mut config = openrouter_config();
        config
            .endpoint_defaults
            .push(jinn_provider_config::EndpointDefault {
                model: CLAUDE.to_owned(),
                tag: "anthropic".to_owned(),
            });
        let (_harness, _state, deps) = ctx_with(config, CountingConfigStorage::working()).await;

        // When the actor re-seeds the same model to another upstream.
        tell(
            &deps,
            SetEndpointDefault {
                model: CLAUDE.to_owned(),
                tag: Some("azure".to_owned()),
            },
        )
        .await;

        // Then the row is replaced, not duplicated.
        let rows = &deps
            .services
            .provider_registry
            .config_snapshot()
            .endpoint_defaults;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].tag, "azure");
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn set_endpoint_default_leaves_other_models_rows_untouched() {
        // Given a registry seeding two different models.
        let mut config = openrouter_config();
        config
            .endpoint_defaults
            .push(jinn_provider_config::EndpointDefault {
                model: CLAUDE.to_owned(),
                tag: "anthropic".to_owned(),
            });
        config
            .endpoint_defaults
            .push(jinn_provider_config::EndpointDefault {
                model: "openrouter/openai/gpt-oss-120b".to_owned(),
                tag: "openai".to_owned(),
            });
        let (_harness, _state, deps) = ctx_with(config, CountingConfigStorage::working()).await;

        // When the actor re-seeds only the first model.
        tell(
            &deps,
            SetEndpointDefault {
                model: CLAUDE.to_owned(),
                tag: Some("azure".to_owned()),
            },
        )
        .await;

        // Then the other model's row survives unchanged.
        let registry = &deps.services.provider_registry;
        assert_eq!(
            registry
                .pinned_endpoint_tag("openrouter/openai/gpt-oss-120b")
                .as_deref(),
            Some("openai")
        );
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn set_endpoint_default_performs_exactly_one_save() {
        // Given a registry with no endpoint seeds.
        let storage = CountingConfigStorage::working();
        let (_harness, _state, deps) = ctx_with(openrouter_config(), storage.clone()).await;

        // When the actor applies one pin.
        tell(
            &deps,
            SetEndpointDefault {
                model: CLAUDE.to_owned(),
                tag: Some("anthropic".to_owned()),
            },
        )
        .await;

        // Then the write is a single read-modify-write, not one per stage.
        assert_eq!(storage.save_count(), 1, "confirm must save exactly once");
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn clearing_the_pin_removes_the_row() {
        // Given a registry seeding this model.
        let mut config = openrouter_config();
        config
            .endpoint_defaults
            .push(jinn_provider_config::EndpointDefault {
                model: CLAUDE.to_owned(),
                tag: "anthropic".to_owned(),
            });
        let (_harness, _state, deps) = ctx_with(config, CountingConfigStorage::working()).await;

        // When the actor applies the auto-route sentinel.
        tell(
            &deps,
            SetEndpointDefault {
                model: CLAUDE.to_owned(),
                tag: None,
            },
        )
        .await;

        // Then the model has no seed and auto-routes again.
        assert!(
            deps.services
                .provider_registry
                .pinned_endpoint_tag(CLAUDE)
                .is_none()
        );
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn clearing_an_unpinned_model_does_not_save() {
        // Given a registry with no endpoint seeds.
        let storage = CountingConfigStorage::working();
        let (_harness, _state, deps) = ctx_with(openrouter_config(), storage.clone()).await;

        // When the actor applies the auto-route sentinel to an unseeded model.
        tell(
            &deps,
            SetEndpointDefault {
                model: CLAUDE.to_owned(),
                tag: None,
            },
        )
        .await;

        // Then nothing was written — there was no row to remove.
        assert_eq!(
            storage.save_count(),
            0,
            "a no-op delete must not rewrite the file"
        );
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn a_failed_save_leaves_the_in_memory_pin_unchanged() {
        // Given a registry with no endpoint pins and a storage that fails.
        let (_harness, _state, deps) =
            ctx_with(openrouter_config(), CountingConfigStorage::failing()).await;

        // When the actor tries to apply a pin.
        tell(
            &deps,
            SetEndpointDefault {
                model: CLAUDE.to_owned(),
                tag: Some("anthropic".to_owned()),
            },
        )
        .await;

        // Then memory is unchanged, so the run and the file still agree.
        assert!(
            deps.services
                .provider_registry
                .pinned_endpoint_tag(CLAUDE)
                .is_none(),
            "a failed save must not update the in-memory config"
        );
    }
}

#[cfg(test)]
mod session_endpoint_tests {
    #![allow(
        clippy::expect_used,
        clippy::panic,
        clippy::unreachable,
        clippy::indexing_slicing,
        reason = "test code"
    )]

    use std::sync::Arc;

    use jinn_core_types::SessionId;
    use jinn_core_types::model_selection::ModelSelection;
    use jinn_kernel::AppState;
    use jinn_kernel::common::bus::HarnessServices;
    use jinn_kernel::common::state::State;
    use jinn_provider_config::{InMemoryConfigStorage, ProviderRegistry};
    use jinn_provider_selection_msg::{
        ProviderCell, ProviderSwitch, SetSessionEndpoint, provider_state_slot,
    };
    use jinn_testutil::bus_harness::TestHarness;
    use trouper::actor::ActorPath;

    use super::test_support::openrouter_config;
    use super::{PROVIDER_ACTOR_PATH, ProviderActor, ProviderActorDeps};

    /// Harness + state + deps with the provider actor spawned, and the
    /// session map holding exactly the ids given.
    async fn ctx_with_sessions(
        ids: &[SessionId],
    ) -> (
        TestHarness,
        State,
        jinn_kernel::common::actor_deps::ActorDeps,
    ) {
        let harness = TestHarness::new().await;
        let mut deps = harness.actor_deps().await;
        let slices = deps.services.slices.clone();
        let _ = slices.register(provider_state_slot(), ProviderCell::default());
        let _ = slices.register(
            jinn_provider_selection_msg::endpoint::endpoint_picker_slot(),
            jinn_provider_selection_msg::endpoint::EndpointPickerState::default(),
        );
        let _ = slices.register(
            jinn_provider_selection_msg::provider_picker_slot(),
            jinn_provider_selection_msg::ProviderPickerState::default(),
        );
        let app = AppState::default();
        app.frontend.attach_slices(slices);
        let state = jinn_kernel::common::state::State::new(app);
        state.with_session(|view| {
            for id in ids {
                view.session.map().get_or_create(id);
            }
        });
        deps.services
            .provider_registry
            .replace(ProviderRegistry::from_config(openrouter_config()).expect("registry"));
        deps.services.config_storage =
            jinn_provider_config::ConfigStorageService::new(Arc::new(InMemoryConfigStorage::new()));
        ProviderActor::spawn(
            &deps.services.trouper_system,
            ProviderActorDeps {
                deps: deps.clone(),
                state: state.clone(),
                provider_cell: deps
                    .services
                    .slices
                    .reader(&provider_state_slot())
                    .expect("provider cell"),
                endpoint_picker_cell: deps
                    .services
                    .slices
                    .reader(&jinn_provider_selection_msg::endpoint::endpoint_picker_slot())
                    .expect("endpoint picker cell"),
                provider_picker_cell: deps
                    .services
                    .slices
                    .reader(&jinn_provider_selection_msg::provider_picker_slot())
                    .expect("provider picker cell"),
            },
        );
        (harness, state, deps)
    }

    /// Tells the actor to route a session and waits for it to drain.
    async fn tell(deps: &jinn_kernel::common::actor_deps::ActorDeps, msg: SetSessionEndpoint) {
        deps.services
            .trouper_system
            .tell(ActorPath::new(PROVIDER_ACTOR_PATH), msg)
            .await
            .expect("command delivers");
        jinn_testutil::wait::await_inbox_drained(
            &deps.services.trouper_system,
            &ActorPath::new(PROVIDER_ACTOR_PATH),
            std::time::Duration::from_secs(2),
        )
        .await;
    }

    /// The session's own routing override, read by id.
    fn route_of(state: &State, id: &SessionId) -> Option<String> {
        state.with_session(|view| {
            view.session
                .map()
                .get(id)
                .and_then(|session| session.endpoint_override().map(str::to_owned))
        })
    }

    /// Tells the actor to switch a session's model and waits for it to drain.
    async fn tell_switch(deps: &jinn_kernel::common::actor_deps::ActorDeps, msg: ProviderSwitch) {
        deps.services
            .trouper_system
            .tell(ActorPath::new(PROVIDER_ACTOR_PATH), msg)
            .await
            .expect("command delivers");
        jinn_testutil::wait::await_inbox_drained(
            &deps.services.trouper_system,
            &ActorPath::new(PROVIDER_ACTOR_PATH),
            std::time::Duration::from_secs(2),
        )
        .await;
    }

    const MODEL_A: &str = "openrouter/a/model-a";
    const MODEL_B: &str = "openrouter/b/model-b";

    /// The sequence a model market confirm publishes, message for message:
    /// the switch to `model`, then the route `tag`.
    async fn switch_then_route(
        deps: &jinn_kernel::common::actor_deps::ActorDeps,
        id: &SessionId,
        model: &str,
        tag: &str,
    ) {
        tell_switch(
            deps,
            ProviderSwitch {
                session_id: id.clone(),
                provider_id: ModelSelection::Single(model.to_owned()),
            },
        )
        .await;
        tell(
            deps,
            SetSessionEndpoint {
                session_id: id.clone(),
                tag: Some(tag.to_owned()),
            },
        )
        .await;
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn a_route_set_through_the_actor_stays_with_the_model_it_was_set_on() {
        // Given a session switched to model B and routed through foo, then
        // switched to model A with the picker's plain confirm.
        let id = SessionId::new();
        let (_harness, state, deps) = ctx_with_sessions(std::slice::from_ref(&id)).await;
        switch_then_route(&deps, &id, MODEL_B, "foo").await;
        assert_eq!(route_of(&state, &id).as_deref(), Some("foo"));
        tell_switch(
            &deps,
            ProviderSwitch {
                session_id: id.clone(),
                provider_id: ModelSelection::Single(MODEL_A.to_owned()),
            },
        )
        .await;

        // When the session's route is read on model A.
        let on_a = route_of(&state, &id);

        // Then it carries none: foo was chosen for B, so A follows its seed.
        assert_eq!(on_a, None);
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn a_route_set_through_the_actor_is_sent_again_when_the_session_returns() {
        // Given a session routed through foo on model B, then switched to A.
        let id = SessionId::new();
        let (_harness, state, deps) = ctx_with_sessions(std::slice::from_ref(&id)).await;
        switch_then_route(&deps, &id, MODEL_B, "foo").await;
        tell_switch(
            &deps,
            ProviderSwitch {
                session_id: id.clone(),
                provider_id: ModelSelection::Single(MODEL_A.to_owned()),
            },
        )
        .await;

        // When the session switches back to model B.
        tell_switch(
            &deps,
            ProviderSwitch {
                session_id: id.clone(),
                provider_id: ModelSelection::Single(MODEL_B.to_owned()),
            },
        )
        .await;

        // Then its route is foo again.
        assert_eq!(route_of(&state, &id).as_deref(), Some("foo"));
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn set_session_endpoint_writes_the_named_sessions_override() {
        // Given a spawned actor and one session with no route.
        let id = SessionId::new();
        let (_harness, state, deps) = ctx_with_sessions(std::slice::from_ref(&id)).await;
        assert_eq!(route_of(&state, &id), None);

        // When told to route that session through a tag.
        tell(
            &deps,
            SetSessionEndpoint {
                session_id: id.clone(),
                tag: Some("azure".to_owned()),
            },
        )
        .await;

        // Then the session carries that tag as its own route.
        assert_eq!(route_of(&state, &id).as_deref(), Some("azure"));
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn set_session_endpoint_leaves_other_sessions_untouched() {
        // Given a spawned actor and two sessions, the first already routed.
        let routed = SessionId::new();
        let other = SessionId::new();
        let (_harness, state, deps) = ctx_with_sessions(&[routed.clone(), other.clone()]).await;
        state.with_session(|view| {
            view.session
                .map()
                .get_mut(&other)
                .expect("other")
                .set_endpoint_override(Some("keep-me".to_owned()));
        });

        // When the first session is routed through a tag.
        tell(
            &deps,
            SetSessionEndpoint {
                session_id: routed.clone(),
                tag: Some("azure".to_owned()),
            },
        )
        .await;

        // Then the other session still carries the route it had.
        assert_eq!(route_of(&state, &other).as_deref(), Some("keep-me"));
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn set_session_endpoint_with_no_tag_clears_the_sessions_route() {
        // Given a spawned actor and a session a script routed through a tag.
        let id = SessionId::new();
        let (_harness, state, deps) = ctx_with_sessions(std::slice::from_ref(&id)).await;
        state.with_session(|view| {
            view.session
                .map()
                .get_mut(&id)
                .expect("session")
                .set_endpoint_override(Some("old".to_owned()));
        });

        // When told to route it through nothing.
        tell(
            &deps,
            SetSessionEndpoint {
                session_id: id.clone(),
                tag: None,
            },
        )
        .await;

        // Then the session follows the model's seed again.
        assert_eq!(route_of(&state, &id), None);
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn set_session_endpoint_publishes_mark_session_interacted() {
        // Given a spawned actor, one session, and a recorder for the persist
        // command the session actor persists on.
        let id = SessionId::new();
        let (harness, _state, deps) = ctx_with_sessions(std::slice::from_ref(&id)).await;
        let recorder = harness
            .spawn_recorder::<jinn_session_msg::MarkSessionInteracted>()
            .await;

        // When told to route that session.
        tell(
            &deps,
            SetSessionEndpoint {
                session_id: id.clone(),
                tag: Some("azure".to_owned()),
            },
        )
        .await;

        // Then exactly that session is marked interacted with.
        let recorded = recorder.drain();
        assert_eq!(recorded.len(), 1);
        assert_eq!(recorded[0].session_id, id);
    }
}
