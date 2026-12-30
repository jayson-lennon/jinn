//! The model-catalog fetch actor — the one owner of every model-listing
//! fetch in the workspace.
//!
//! Five kinds of resource live here, each with its own `last_fetched`
//! stamp that changes **only** on a successful fetch:
//!
//! - **models.dev** — the reference file `enrich_cache` falls back to.
//! - **openrouter-models** — OpenRouter's `/models`, the text listing
//!   merged with the `output_modalities=decisions` query.
//! - **openrouter-endpoints** — `/models/{id}/endpoints`, one stamp per
//!   model id.
//! - **one per non-OpenRouter provider block** — `{base_url}/models`.
//!
//! Two shapes of ask. [`ForceRefreshCatalog`] fetches every listing
//! resource regardless of age; the age-restricted triggers — the events
//! the application emits as it is used ([`ModelCacheLoaded`],
//! [`ProviderSwitched`]) and the [`TouchCatalog`] command a surface
//! publishes — fetch only a resource that was never fetched or is
//! [`REFRESH_AGE`] old or older. A fresh resource
//! publishes nothing; a failed fetch publishes nothing and leaves the
//! stamp alone. There is no timer: a jinn that runs for weeks keeps its
//! catalog current because the application keeps touching model metadata.
//!
//! The OpenRouter endpoint detail is not part of either pass — it is
//! per-model and on demand ([`FetchOpenRouterEndpoints`]), carrying the
//! UI cell's debounce sequence the market's navigation mints.
//!
//! # Why the fetch lives here and nowhere else
//!
//! Discovery and the market each fetched OpenRouter independently, and
//! nothing owned "when did I last fetch": a stateless relay consulted the
//! file's mtime and ran full discovery on boot and on every model pick.
//! One actor with one stamp per resource is what makes "don't over
//! fetch" a local decision instead of a filesystem probe.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use error_stack::{Report, ResultExt as _};
use jinn_kernel::common::actor_deps::{ActorDeps, BusPublish};
use jinn_provider::openai_responses::service::ResponsesService;
use jinn_provider::{
    Backend, Bearer, LlmServiceError, ModelInfo, OpenAiCompatibleService, OrModelsError,
    ProviderConfig, RawModel, input_modalities_from_listing,
};
use jinn_provider_config::{ModelsDevData, ProviderEntry};
use jinn_provider_selection_msg::{
    CatalogFetchStarted, FetchOpenRouterEndpoints, ForceRefreshCatalog, ModelCacheLoaded,
    ModelsDevFetched, OpenRouterEndpointsFetched, OpenRouterModelsFetched, ProviderModelsFetched,
    ProviderSwitched, TouchCatalog,
};
use marked_path::{Absolute, MarkedPathAccess, MarkedPathBuf};
use trouper::actor::{ActorPath, MsgHandler, ServiceActor};
use trouper::context::MsgCtx;
use trouper::registry::RegistryError;

/// How old a resource's last successful fetch must be before an
/// age-restricted trigger refetches it. A resource exactly this old is
/// refetched: the rule is "this old or older".
pub const REFRESH_AGE: Duration = Duration::from_hours(7 * 24);

/// How long one provider's listing fetch may take before it is given up
/// on and recorded as that provider's failure. The pass must always
/// terminate: one unreachable endpoint must not hold every other
/// provider's result hostage.
const PROVIDER_TIMEOUT: Duration = Duration::from_secs(30);

/// Static path the actor spawns at (one instance per process).
pub const MODEL_CATALOG_FETCH_ACTOR_PATH: &str = "jinn.provider_selection.model_catalog_fetch";

/// The environment variable the OpenRouter listing's bearer header rides
/// when it is set. `/models` works without it; the endpoint percentiles
/// are auth-gated upstream.
const OPENROUTER_API_KEY_ENV: &str = "OPENROUTER_API_KEY";

/// One fetchable resource, as the age rule keys it.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Resource {
    /// The models.dev reference file.
    ModelsDev,
    /// OpenRouter's `/models` listing.
    OpenRouterModels,
    /// One model's OpenRouter routing endpoints.
    OpenRouterEndpoints {
        /// The selection id (`openrouter/{author}/{slug}[:variant]`).
        model_id: String,
    },
    /// One non-OpenRouter provider block's `/models`.
    Provider {
        /// The `providers.toml` block name.
        name: String,
    },
}

/// What asked for a pass. Pure data, so the age rule is decided without
/// a bus, a clock, or a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Trigger {
    /// Fetch regardless of age.
    Forced,
    /// The application touched model metadata: fetch only when stale.
    AgeRestricted,
}

/// The outcome of the age rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FetchDecision {
    /// Run the fetch.
    Fetch,
    /// Leave the standing data alone.
    Keep,
}

/// The age rule, as a pure function of the trigger and the resource's
/// last successful fetch.
///
/// A forced trigger always fetches. An age-restricted one fetches when
/// the last fetch is `max_age` old or older — and when there was none, so
/// a fresh root gets its catalog on first use.
#[must_use]
pub fn should_fetch(trigger: Trigger, age: Option<Duration>, max_age: Duration) -> FetchDecision {
    match trigger {
        Trigger::Forced => FetchDecision::Fetch,
        Trigger::AgeRestricted => match age {
            None => FetchDecision::Fetch,
            Some(age) if age >= max_age => FetchDecision::Fetch,
            Some(_) => FetchDecision::Keep,
        },
    }
}

/// The model-catalog fetch actor.
pub struct ModelCatalogFetchActor {
    deps: ActorDeps,
    /// The models.dev reference file's path and the dump's URL.
    models_dev_path: MarkedPathBuf<Absolute>,
    models_dev_url: String,
    /// Where the OpenRouter listing's raw body is mirrored for the
    /// provider cache's self-heal (`listing_self_heal`).
    openrouter_cache_dir: MarkedPathBuf<Absolute>,
    /// The clock the stamps are read against; tests inject a controlled one.
    now: Arc<dyn Fn() -> Instant + Send + Sync>,
    /// Per resource, when it was last successfully fetched. Written only
    /// by a successful fetch; read by every age-restricted pass.
    last_fetched: HashMap<Resource, Instant>,
    /// The shared HTTP client.
    client: reqwest::Client,
}

/// Dependencies for spawning a [`ModelCatalogFetchActor`].
#[derive(Clone)]
pub struct ModelCatalogFetchActorDeps {
    /// Universal actor dependencies (bus, services, etc.).
    pub deps: ActorDeps,
    /// Where the models.dev reference file lives.
    pub models_dev_path: MarkedPathBuf<Absolute>,
    /// The models.dev dump's URL.
    pub models_dev_url: String,
    /// Where the OpenRouter listing's raw body is mirrored.
    pub openrouter_cache_dir: MarkedPathBuf<Absolute>,
    /// Injectable clock. Production passes [`system_clock`]; a test
    /// passes a controlled closure.
    pub now: Arc<dyn Fn() -> Instant + Send + Sync>,
}

impl ModelCatalogFetchActorDeps {
    /// The production deps: the app paths' reference file and cache dir,
    /// the real dump, and the system clock.
    #[must_use]
    pub fn production(deps: ActorDeps) -> Self {
        let paths = &deps.services.paths;
        Self {
            models_dev_path: paths.models_dev_user_path(),
            models_dev_url: jinn_provider_config::MODELS_DEV_URL.to_owned(),
            openrouter_cache_dir: paths.openrouter_cache_dir(),
            now: system_clock(),
            deps,
        }
    }
}

/// The production clock.
#[must_use]
pub fn system_clock() -> Arc<dyn Fn() -> Instant + Send + Sync> {
    Arc::new(Instant::now)
}

impl ServiceActor for ModelCatalogFetchActor {
    #[expect(
        clippy::unused_async_trait_impl,
        reason = "ServiceActor::start is async by trait contract"
    )]
    async fn init(_args: &trouper::json::Json) -> Result<Self, Report<RegistryError>> {
        // Never called: spawned via `spawn`'s init_with (typed deps can't
        // ride the JSON args).
        Err(Report::new(RegistryError::InvalidSpec)
            .attach("ModelCatalogFetchActor spawns via init_with"))
    }
}

impl ModelCatalogFetchActor {
    /// Spawns the actor onto the trouper system; its subscriptions are
    /// live when this returns.
    ///
    /// One declarant per schema: this actor alone handles the force
    /// command and the three age-restricted triggers, and alone emits the
    /// four fetched events — so no route table ever engages its
    /// round-robin and no fetch is lost to a second handler.
    #[expect(
        clippy::needless_pass_by_value,
        reason = "port convention: spawn takes owned deps and clones into init_with"
    )]
    /// # Panics
    ///
    /// Panics if the actor's path is already taken or a topic subscription
    /// fails — both mean a wiring bug at composition.
    pub fn spawn(
        system: &trouper::system::ActorSystem,
        deps: ModelCatalogFetchActorDeps,
    ) -> ActorPath {
        let path = ActorPath::new(MODEL_CATALOG_FETCH_ACTOR_PATH);
        trouper::builder::spawn_service_builder::<Self>(system)
            .at(path.clone())
            .init_with({
                let deps = deps.clone();
                move || {
                    let deps = deps.clone();
                    Box::pin(async move {
                        Ok(Self {
                            client: reqwest::Client::new(),
                            deps: deps.deps,
                            models_dev_path: deps.models_dev_path,
                            models_dev_url: deps.models_dev_url,
                            openrouter_cache_dir: deps.openrouter_cache_dir,
                            now: deps.now,
                            last_fetched: HashMap::new(),
                        })
                    })
                }
            })
            .handles::<ForceRefreshCatalog>()
            .handles::<FetchOpenRouterEndpoints>()
            .handles::<TouchCatalog>()
            .handles::<ModelCacheLoaded>()
            .handles::<ProviderSwitched>()
            .emits::<CatalogFetchStarted>()
            .emits::<ModelsDevFetched>()
            .emits::<OpenRouterModelsFetched>()
            .emits::<OpenRouterEndpointsFetched>()
            .emits::<ProviderModelsFetched>()
            .mailbox(64, trouper::inbox::OverloadPolicy::Block)
            .start();
        path
    }
}

impl MsgHandler<ForceRefreshCatalog> for ModelCatalogFetchActor {
    async fn handle(&mut self, msg: &ForceRefreshCatalog, _ctx: &mut MsgCtx<'_>) {
        // The count rides ahead of the results: the provider actor
        // pushes the summary table once the last one lands, and with
        // nothing configured it must still push once.
        let blocks = self.provider_blocks();
        let has_openrouter = self.has_openrouter_block();
        let expected =
            u32::try_from(blocks.len() + usize::from(has_openrouter)).unwrap_or(u32::MAX);
        self.publish(CatalogFetchStarted {
            session_id: msg.session_id.clone(),
            expected,
        })
        .await;
        self.run(Trigger::Forced).await;
    }
}

impl MsgHandler<FetchOpenRouterEndpoints> for ModelCatalogFetchActor {
    async fn handle(&mut self, msg: &FetchOpenRouterEndpoints, _ctx: &mut MsgCtx<'_>) {
        self.fetch_openrouter_endpoints(&msg.model_id).await;
    }
}

impl MsgHandler<TouchCatalog> for ModelCatalogFetchActor {
    async fn handle(&mut self, _msg: &TouchCatalog, _ctx: &mut MsgCtx<'_>) {
        self.run(Trigger::AgeRestricted).await;
    }
}

impl MsgHandler<ModelCacheLoaded> for ModelCatalogFetchActor {
    async fn handle(&mut self, _msg: &ModelCacheLoaded, _ctx: &mut MsgCtx<'_>) {
        self.run(Trigger::AgeRestricted).await;
    }
}

impl MsgHandler<ProviderSwitched> for ModelCatalogFetchActor {
    async fn handle(&mut self, _msg: &ProviderSwitched, _ctx: &mut MsgCtx<'_>) {
        self.run(Trigger::AgeRestricted).await;
    }
}

impl BusPublish for ModelCatalogFetchActor {
    fn bus(&self) -> &jinn_kernel::common::services::bus_service::BusService {
        self.deps.bus()
    }
}

impl ModelCatalogFetchActor {
    /// One pass over the listing resources: models.dev, OpenRouter's
    /// models, then every non-OpenRouter provider block. Each resource
    /// decides its own fetch against its own stamp; a resource that
    /// stands fresh is skipped without a request, and a failed fetch
    /// publishes nothing.
    async fn run(&mut self, trigger: Trigger) {
        if self.decides(trigger, &Resource::ModelsDev) == FetchDecision::Fetch {
            self.fetch_models_dev().await;
        }
        if self.decides(trigger, &Resource::OpenRouterModels) == FetchDecision::Fetch {
            self.fetch_openrouter_models().await;
        }
        for (name, entry) in self.provider_blocks() {
            let resource = Resource::Provider { name: name.clone() };
            if self.decides(trigger, &resource) != FetchDecision::Fetch {
                continue;
            }
            let result = self.fetch_provider_models(&name, &entry).await;
            if result.is_ok() {
                self.fetched(resource);
            }
            self.publish(ProviderModelsFetched {
                provider: name,
                result,
            })
            .await;
        }
    }

    /// The age rule for one resource against its stamp.
    fn decides(&self, trigger: Trigger, resource: &Resource) -> FetchDecision {
        let age = self
            .last_fetched
            .get(resource)
            .map(|at| (self.now)().saturating_duration_since(*at));
        should_fetch(trigger, age, REFRESH_AGE)
    }

    /// Records a successful fetch of `resource`.
    fn fetched(&mut self, resource: Resource) {
        self.last_fetched.insert(resource, (self.now)());
    }

    /// Whether any loaded block's backend is OpenRouter.
    fn has_openrouter_block(&self) -> bool {
        let registry = self.deps.services.provider_registry.read();
        registry.config().providers.iter().any(|(name, entry)| {
            registry.is_loaded(name)
                && entry
                    .backend
                    .parse::<Backend>()
                    .is_ok_and(|b| b == Backend::OpenRouter)
        })
    }

    /// The loaded provider blocks that are not OpenRouter — the catalog
    /// actor's dedicated OpenRouter fetch covers those under whatever
    /// name the block carries. A block the registry skipped is already
    /// reported there, not as a fetch error.
    fn provider_blocks(&self) -> Vec<(String, ProviderEntry)> {
        let registry = self.deps.services.provider_registry.read();
        registry
            .config()
            .providers
            .iter()
            .filter(|(name, entry)| {
                registry.is_loaded(name)
                    && !entry
                        .backend
                        .parse::<Backend>()
                        .is_ok_and(|b| b == Backend::OpenRouter)
            })
            .map(|(name, entry)| (name.clone(), entry.clone()))
            .collect()
    }

    /// Fetches the models.dev reference file into place.
    async fn fetch_models_dev(&mut self) {
        match jinn_provider_config::fetch_models_dev(&self.models_dev_url, &self.models_dev_path)
            .await
        {
            Ok(counts) => {
                tracing::info!(
                    providers = counts.providers,
                    models = counts.models,
                    "fetched models.dev reference file"
                );
                self.fetched(Resource::ModelsDev);
                self.publish(ModelsDevFetched).await;
            }
            Err(report) => {
                // The standing file is whole; the fetch wrote nothing.
                // The next trigger asks again, so one outage costs one
                // skipped pass, not a stale file forever.
                tracing::warn!(?report, "models.dev fetch failed; standing file kept");
            }
        }
    }

    /// Fetches OpenRouter's models: the text listing with its pricing and
    /// architecture intact, then the decisions query's listing merged in
    /// by id. The parsed body is mirrored to disk in the stamped shape
    /// the provider cache's self-heal reads, and published twice over —
    /// the raw listings for the market's rows and the `ModelInfo` view
    /// for the provider cache — under the name of the `providers.toml`
    /// block whose backend is OpenRouter, the key the registry files it
    /// under.
    async fn fetch_openrouter_models(&mut self) {
        let (provider, base_url, api_key) = {
            let registry = self.deps.services.provider_registry.read();
            let block = registry.config().providers.iter().find(|(_, entry)| {
                entry
                    .backend
                    .parse::<Backend>()
                    .is_ok_and(|b| b == Backend::OpenRouter)
            });
            let base_url = block
                .and_then(|(_, entry)| entry.base_url.clone())
                .filter(|url| !url.is_empty())
                .unwrap_or_else(|| {
                    ProviderConfig::openrouter()
                        .default_base_url
                        .trim_end_matches('/')
                        .to_owned()
                });
            let api_key = block
                .and_then(|(_, entry)| entry.api_key_env.clone())
                .and_then(|env| self.deps.services.api_keys.get(&env))
                .or_else(|| self.deps.services.api_keys.get(OPENROUTER_API_KEY_ENV));
            (block.map(|(name, _)| name.clone()), base_url, api_key)
        };
        let fetch = |query: &'static [(&'static str, &'static str)]| {
            let client = self.client.clone();
            let base_url = base_url.clone();
            let api_key = api_key.clone();
            async move {
                let mut request = client.get(format!("{base_url}/models")).query(query);
                if let Some(key) = api_key.as_deref() {
                    request = request.bearer_auth(key);
                }
                let response = request
                    .send()
                    .await
                    .change_context(OrModelsError)
                    .attach("failed to send the OpenRouter models request")?;
                let status = response.status();
                let body = response
                    .text()
                    .await
                    .change_context(OrModelsError)
                    .attach("failed to read the OpenRouter models response")?;
                if !status.is_success() {
                    return Err(Report::new(OrModelsError)
                        .attach(format!("OpenRouter /models HTTP {status}"))
                        .attach(body));
                }
                let parsed: ModelsListResponse = serde_json::from_str(&body)
                    .change_context(OrModelsError)
                    .attach("failed to parse the OpenRouter models response")?;
                Ok(parsed.data)
            }
        };
        let fetched: Result<Vec<RawModel>, Report<OrModelsError>> = async {
            let mut models = fetch(&[]).await?;
            let decision_models = fetch(DECISION_MODELS_QUERY).await?;
            merge_by_id(&mut models, decision_models, |m: &RawModel| m.id.clone());
            Ok(models)
        }
        .await;
        match fetched {
            Ok(raw) => {
                let models: Vec<ModelInfo> = raw.iter().map(listing_model_info).collect();
                self.mirror_openrouter_listing(&raw);
                self.fetched(Resource::OpenRouterModels);
                tracing::info!(count = raw.len(), "fetched OpenRouter models");
                self.publish(OpenRouterModelsFetched {
                    provider,
                    raw,
                    models,
                })
                .await;
            }
            Err(report) => {
                tracing::warn!(
                    ?report,
                    "OpenRouter models fetch failed; standing data kept"
                );
            }
        }
    }

    /// Writes the raw listing body to the market's cache path in the
    /// stamped `{fetched_at, value}` envelope — the file the provider
    /// cache's self-heal reads for input modalities. The body is the
    /// upstream shape (`{"data": [...]}`) reconstructed from the parsed
    /// listings, so the heal's reader sees exactly what it expects.
    fn mirror_openrouter_listing(&self, raw: &[RawModel]) {
        let path = self.openrouter_models_cache_path();
        let data: Vec<serde_json::Value> = raw
            .iter()
            .map(|model| serde_json::json!({ "id": model.id, "architecture": model.architecture }))
            .collect();
        let body = serde_json::json!({
            "fetched_at": jiff::Timestamp::now(),
            "value": {"data": data}
        });
        let parent = path.as_path().parent().map(std::path::Path::to_path_buf);
        if let Some(parent) = parent
            && let Err(error) = std::fs::create_dir_all(&parent)
        {
            tracing::warn!(?error, "failed to create the OpenRouter cache dir");
            return;
        }
        if let Err(error) =
            std::fs::write(&path, serde_json::to_vec_pretty(&body).unwrap_or_default())
        {
            tracing::warn!(?error, "failed to mirror the OpenRouter listing to disk");
        }
    }

    /// Fetches one model's OpenRouter routing endpoints and publishes
    /// the outcome — the one resource that answers on failure too,
    /// because a reader is showing a spinner for exactly this model.
    async fn fetch_openrouter_endpoints(&mut self, model_id: &str) {
        let base_url = {
            let registry = self.deps.services.provider_registry.read();
            registry
                .config()
                .providers
                .iter()
                .find(|(_, entry)| {
                    entry
                        .backend
                        .parse::<Backend>()
                        .is_ok_and(|b| b == Backend::OpenRouter)
                })
                .and_then(|(_, entry)| entry.base_url.clone())
                .unwrap_or_else(|| {
                    ProviderConfig::openrouter()
                        .default_base_url
                        .trim_end_matches('/')
                        .to_owned()
                })
        };
        let api_key = self.deps.services.api_keys.get(OPENROUTER_API_KEY_ENV);
        let listing_id = model_id.strip_prefix("openrouter/").unwrap_or(model_id);
        let fetched = jinn_provider::list_endpoints(
            &self.client,
            &base_url,
            listing_id,
            api_key.as_deref().unwrap_or_default(),
            &[],
        )
        .await;
        let result = match fetched {
            Ok(endpoints) => {
                self.fetched(Resource::OpenRouterEndpoints {
                    model_id: model_id.to_owned(),
                });
                Ok(endpoints)
            }
            Err(report) => {
                tracing::warn!(?report, model_id, "OpenRouter endpoints fetch failed");
                Err(format!("{report:?}"))
            }
        };
        self.publish(OpenRouterEndpointsFetched {
            model_id: model_id.to_owned(),
            result,
        })
        .await;
    }

    /// The OpenRouter listing's mirrored cache path.
    fn openrouter_models_cache_path(&self) -> MarkedPathBuf<Absolute> {
        #[expect(
            clippy::expect_used,
            reason = "an absolute parent joined with a bare constant file name cannot fail"
        )]
        let path = self
            .openrouter_cache_dir
            .join("models.json")
            .expect("an absolute parent joins a bare file name");
        path
    }

    /// Discovers one provider's models: validates its config, resolves
    /// its key, calls `list_models` under [`PROVIDER_TIMEOUT`], and
    /// enriches the result with models.dev. A failure (config, key, or
    /// timeout) is the reason the fetch gave up — one provider's failure
    /// never stops the pass.
    async fn fetch_provider_models(
        &self,
        name: &str,
        entry: &ProviderEntry,
    ) -> Result<Vec<ModelInfo>, String> {
        let backend = entry
            .backend
            .parse::<Backend>()
            .map_err(|e| format!("invalid backend: {e}"))?;

        // The chat-wire builder needs a model id to ask with; the first
        // static model stands in. The Responses listing names what the key
        // can call and asks with none, so a block with no models list is
        // fetched rather than skipped.
        let placeholder_model = entry.models.first().cloned();
        if placeholder_model.is_none()
            && !matches!(backend, Backend::OpenAiApi | Backend::OpenAiSub)
        {
            return Err("no models configured (skipping discovery)".to_owned());
        }

        // Resolve the credential: a sign-in backend holds the token source
        // the listing asks at send time; the others hold an API key.
        let bearer = if entry.backend == jinn_provider_config::SIGN_IN_BACKEND {
            let Some(label) = entry.account.as_deref() else {
                return Err("openai-sub block has no account".to_owned());
            };
            let Some(source) = self
                .deps
                .services
                .api_keys
                .read()
                .token_source(jinn_provider_config::OAUTH_PROVIDER, label)
            else {
                return Err("no sign-in store is open".to_owned());
            };
            Bearer::Resolved(Arc::new(jinn_provider_config::SignInBearer(source)))
        } else if entry.requires_key {
            let Some(ref env_var) = entry.api_key_env else {
                return Err("requires_key but no api_key_env set".to_owned());
            };
            match self.deps.services.api_keys.get(env_var) {
                Some(key) => Bearer::Static(key),
                None => return Err("API key not resolved".to_owned()),
            }
        } else {
            Bearer::Static("dummy-key".to_owned())
        };

        let api_key_str = match &bearer {
            Bearer::Static(key) => key.clone(),
            Bearer::Resolved(_) => String::new(),
        };
        let config = ProviderConfig::from(&backend);
        let base_url = entry.base_url.clone();
        let extra_body = entry.extra_body.clone();
        let bounded = tokio::time::timeout(PROVIDER_TIMEOUT, async move {
            match backend {
                Backend::OpenAiApi | Backend::OpenAiSub => {
                    ResponsesService::new(config, String::new(), base_url, bearer, extra_body, None)
                        .list_models()
                        .await
                }
                Backend::OpenRouter | Backend::OpenAiCompat => {
                    OpenAiCompatibleService::new(
                        config,
                        placeholder_model.clone().unwrap_or_default(),
                        base_url,
                        api_key_str,
                        extra_body,
                        None,
                    )
                    .list_models()
                    .await
                }
            }
        })
        .await;
        let discovered = match bounded {
            Ok(discovered) => discovered,
            Err(_elapsed) => Err(Report::new(LlmServiceError::Provider).attach(format!(
                "discovery timed out after {}s",
                PROVIDER_TIMEOUT.as_secs()
            ))),
        };
        match discovered {
            Ok(mut models) => {
                let models_dev =
                    ModelsDevData::load(&self.deps.services.paths.models_dev_user_path());
                for model in &mut models {
                    models_dev.enrich(model);
                }
                tracing::info!(provider = %name, count = models.len(), "fetched provider models");
                Ok(models)
            }
            Err(e) => {
                tracing::warn!(provider = %name, err = %e, "provider list_models failed");
                Err(format!("{e}"))
            }
        }
    }
}

/// Extend `models` with every entry of `more` whose id it does not already
/// hold. The first listing's record wins on a collision, so a model that
/// publishes both text and decisions keeps the text listing's record.
fn merge_by_id<T>(models: &mut Vec<T>, more: Vec<T>, id: impl Fn(&T) -> String) {
    let known: std::collections::HashSet<String> = models.iter().map(&id).collect();
    models.extend(
        more.into_iter()
            .filter(|candidate| !known.contains(&id(candidate))),
    );
}

/// The `/api/v1/models` response envelope.
#[derive(Debug, serde::Deserialize)]
struct ModelsListResponse {
    /// Every listing OpenRouter publishes; `data` is always present.
    data: Vec<RawModel>,
}

/// The listing query that asks OpenRouter for its decision-output models,
/// which the default `/models` listing omits.
const DECISION_MODELS_QUERY: &[(&str, &str)] = &[("output_modalities", "decisions")];

/// One listing as the provider cache's `ModelInfo`.
///
/// Input and output modalities are read off the listing's own architecture
/// block in OpenRouter's spelling, through the same function the
/// provider-side listing reader uses, so a model the two sources both
/// name carries the same marks from each.
fn listing_model_info(model: &RawModel) -> ModelInfo {
    ModelInfo {
        id: model.id.clone(),
        context_length: model.context_length,
        input_modalities: input_modalities_from_listing(
            model
                .architecture
                .as_ref()
                .and_then(|a| a.input_modalities.as_deref()),
        ),
        output_modalities: model
            .architecture
            .as_ref()
            .and_then(|arch| arch.output_modalities.as_deref())
            .and_then(|list| serde_json::from_value(serde_json::json!(list)).ok())
            .unwrap_or_else(jinn_provider::OutputModalities::empty),
    }
}

#[cfg(test)]
#[path = "model_catalog_fetch_actor_tests.rs"]
mod tests;
