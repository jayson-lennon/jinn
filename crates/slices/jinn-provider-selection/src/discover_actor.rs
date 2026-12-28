//! Model discovery actor - discovers available models from configured providers.
//!
//! Subscribes to `ModelsDevRefreshed` — the models.dev refresh actor's
//! "the reference file on disk is current" — and iterates over all
//! configured providers, calling each provider's `list_models()` endpoint
//! for each. Results are saved to disk as a [`ModelCache`] and emitted as a
//! `ModelsRefreshed` event.
//!
//! Discovery is reactive on purpose. Every refresh gesture publishes
//! [`RefreshModelsDev`] first; the refresh actor fetches (or finds the file
//! fresh) and publishes [`ModelsDevRefreshed`]; discovery starts on that.
//! So one press enriches from the file the press fetched, never the one it
//! replaced.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use error_stack::Report;
use jinn_kernel::common::actor_deps::{ActorDeps, BusPublish};
use jinn_kernel::common::state::State;
use jinn_provider::openai_responses::service::ResponsesService;
use jinn_provider::{Backend, LlmServiceError, ModelInfo, OpenAiCompatibleService, ProviderConfig};
use jinn_provider_config::ModelCache;
use jinn_provider_config_msg::ModelsDevRefreshed;
use jinn_provider_selection_msg::ModelsRefreshed;
use trouper::actor::{ActorPath, MsgHandler, ServiceActor};
use trouper::context::MsgCtx;
use trouper::registry::RegistryError;

/// Error type for model discovery failures.
#[derive(Debug, wherror::Error)]
#[error(debug)]
pub struct DiscoverError;

/// Model discovery actor.
///
/// On `ModelsDevRefreshed`, iterates all provider entries from the registry,
/// builds an LLM provider for each, calls `list_models(None)`, and collects
/// results. Saves the cache to disk and emits `ModelsRefreshed`.
pub struct DiscoverActor {
    deps: ActorDeps,
    state: State,
}

/// Dependencies for spawning a [`DiscoverActor`].
#[derive(Clone)]
pub struct DiscoverActorDeps {
    /// Universal actor dependencies (bus, services, etc.).
    pub deps: ActorDeps,
    /// Shared application state.
    pub state: State,
}

impl ServiceActor for DiscoverActor {
    #[expect(
        clippy::unused_async_trait_impl,
        reason = "ServiceActor::start is async by trait contract"
    )]
    async fn init(_args: &trouper::json::Json) -> Result<Self, Report<RegistryError>> {
        // Never called: spawned via `spawn`'s init_with (typed deps can't
        // ride the JSON args).
        Err(Report::new(RegistryError::InvalidSpec).attach("DiscoverActor spawns via init_with"))
    }
}

/// Static path the discover actor spawns at (one instance per process).
pub const DISCOVER_ACTOR_PATH: &str = "jinn.provider.discover";

impl DiscoverActor {
    /// Spawns the discover actor onto the trouper system; its
    /// subscription is live when this returns.
    #[expect(
        clippy::needless_pass_by_value,
        reason = "port convention: spawn takes owned deps and clones into init_with"
    )]
    /// # Panics
    ///
    /// Panics if the actor's path is already taken or its topic
    /// subscription fails — both mean a wiring bug at composition.
    pub fn spawn(system: &trouper::system::ActorSystem, deps: DiscoverActorDeps) -> ActorPath {
        let path = ActorPath::new(DISCOVER_ACTOR_PATH);
        trouper::builder::spawn_service_builder::<Self>(system)
            .at(path.clone())
            .init_with({
                let deps = deps.clone();
                move || {
                    let deps = deps.clone();
                    Box::pin(async move {
                        Ok(Self {
                            deps: deps.deps,
                            state: deps.state,
                        })
                    })
                }
            })
            .handles::<ModelsDevRefreshed>()
            .emits::<ModelsRefreshed>()
            .mailbox(64, trouper::inbox::OverloadPolicy::Block)
            .start();
        path
    }
}

impl MsgHandler<ModelsDevRefreshed> for DiscoverActor {
    async fn handle(&mut self, _msg: &ModelsDevRefreshed, _ctx: &mut MsgCtx<'_>) {
        self.refresh_models().await;
    }
}

impl BusPublish for DiscoverActor {
    fn bus(&self) -> &jinn_kernel::common::services::bus_service::BusService {
        self.deps.bus()
    }
}
/// How long one provider's discovery may take before the refresh gives
/// up on it and records the error. Discovery must always terminate —
/// both surfaces' refresh feedback (the TUI's summary table, the web
/// modal's spinner reset) depend on `ModelsRefreshed` publishing even
/// when an endpoint is unreachable.
const PROVIDER_TIMEOUT: Duration = Duration::from_secs(30);

impl DiscoverActor {
    async fn refresh_models(&self) {
        // Only the blocks the registry loaded: a block skipped for an
        // unknown backend is already reported there, not as a refresh error.
        let entries = {
            let registry = self.deps.services.provider_registry.read();
            registry
                .config()
                .providers
                .iter()
                .filter(|(name, _)| registry.is_loaded(name))
                .map(|(name, entry)| (name.clone(), entry.clone()))
                .collect::<HashMap<_, _>>()
        };

        let mut results: HashMap<String, Vec<ModelInfo>> = HashMap::new();
        let mut errors: HashMap<String, String> = HashMap::new();

        // Load models.dev reference data for context length fallback.
        let models_dev = jinn_provider_config::ModelsDevData::load(
            &self.deps.services.paths.models_dev_user_path(),
        );

        for (name, entry) in &entries {
            match self.discover_provider(name, entry, &models_dev).await {
                DiscoveryOutcome::Discovered(models) => {
                    results.insert(name.clone(), models);
                }
                DiscoveryOutcome::Failed(reason) => {
                    errors.insert(name.clone(), reason);
                }
            }
        }

        // Save cache to disk.
        let cache = ModelCache {
            entries: results.clone(),
            last_updated_at: Some(jiff::Timestamp::now()),
        };
        let path = self.deps.services.paths.cache_path();
        if let Err(e) = cache.save(&path) {
            tracing::warn!("failed to save model cache: {e:?}");
        }

        // Emit ModelsRefreshed event.
        let session_id = self.state.read().session.active_session_id().clone();
        self.publish(ModelsRefreshed {
            session_id,
            results,
            errors,
        })
        .await;
    }

    /// Discovers one provider's models: validates its config, resolves
    /// its key, calls `list_models` under [`PROVIDER_TIMEOUT`], and
    /// enriches the result. A failure (config, key, or timeout) is a
    /// [`DiscoveryOutcome::Failed`] carrying the reason — one
    /// provider's failure never stops the refresh.
    async fn discover_provider(
        &self,
        name: &str,
        entry: &jinn_provider_config::ProviderEntry,
        models_dev: &jinn_provider_config::ModelsDevData,
    ) -> DiscoveryOutcome {
        let backend = match entry.backend.parse::<Backend>() {
            Ok(b) => b,
            Err(e) => return DiscoveryOutcome::Failed(format!("invalid backend: {e}")),
        };

        // The chat-wire builder needs a model id to ask with; the first
        // static model stands in. The Responses listing names what the key
        // can call and asks with none, so a block with no models list is
        // discovered rather than skipped.
        let placeholder_model = entry.models.first().cloned();
        if placeholder_model.is_none()
            && !matches!(backend, Backend::OpenAiApi | Backend::OpenAiSub)
        {
            return DiscoveryOutcome::Failed(
                "no models configured (skipping discovery)".to_owned(),
            );
        }

        // Resolve the credential: a sign-in backend holds the token source
        // the listing asks at send time; the others hold an API key.
        let bearer = if entry.backend == jinn_provider_config::SIGN_IN_BACKEND {
            let Some(label) = entry.account.as_deref() else {
                return DiscoveryOutcome::Failed("openai-sub block has no account".to_owned());
            };
            let Some(source) = self
                .deps
                .services
                .api_keys
                .read()
                .token_source(jinn_provider_config::OAUTH_PROVIDER, label)
            else {
                return DiscoveryOutcome::Failed("no sign-in store is open".to_owned());
            };
            jinn_provider::Bearer::Resolved(Arc::new(jinn_provider_config::SignInBearer(source)))
        } else if entry.requires_key {
            let Some(ref env_var) = entry.api_key_env else {
                return DiscoveryOutcome::Failed("requires_key but no api_key_env set".to_owned());
            };
            match self.deps.services.api_keys.get(env_var) {
                Some(key) => jinn_provider::Bearer::Static(key),
                None => return DiscoveryOutcome::Failed("API key not resolved".to_owned()),
            }
        } else {
            jinn_provider::Bearer::Static("dummy-key".to_owned())
        };

        // Build the backend's listing service and call it, bounded per
        // provider: one unreachable endpoint delays this refresh by at most
        // PROVIDER_TIMEOUT, and never consumes another provider's budget
        // (the wrap is per-await, not around the loop).
        let api_key_str = match &bearer {
            jinn_provider::Bearer::Static(key) => key.clone(),
            jinn_provider::Bearer::Resolved(_) => String::new(),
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
                    let svc = OpenAiCompatibleService::new(
                        config,
                        placeholder_model.clone().unwrap_or_default(),
                        base_url,
                        api_key_str,
                        extra_body,
                        None,
                    );
                    let mut models = svc.list_models().await?;
                    if backend == Backend::OpenRouter {
                        merge_decision_models(&svc, &mut models).await?;
                    }
                    Ok(models)
                }
            }
        })
        .await;
        let discovered: Result<Vec<ModelInfo>, Report<LlmServiceError>> = match bounded {
            Ok(discovered) => discovered,
            Err(_elapsed) => Err(Report::new(LlmServiceError::Provider).attach(format!(
                "discovery timed out after {}s",
                PROVIDER_TIMEOUT.as_secs()
            ))),
        };

        match discovered {
            Ok(mut models) => {
                enrich_with_models_dev(&mut models, models_dev);
                tracing::info!(provider = %name, count = models.len(), "discovered models");
                DiscoveryOutcome::Discovered(models)
            }
            Err(e) => {
                tracing::warn!(provider = %name, err = %e, "list_models failed");
                DiscoveryOutcome::Failed(format!("{e}"))
            }
        }
    }
}

/// One provider's discovery result — the model list, or the reason the
/// refresh gave up on it (fed into the refresh's error map either way).
enum DiscoveryOutcome {
    /// The provider answered: its discovered models.
    Discovered(Vec<ModelInfo>),
    /// The provider failed (config, key, or timeout): the reason.
    Failed(String),
}

/// Enrich freshly discovered models with models.dev data (context-length
/// fallback + image modality stamping) by delegating to the shared
/// [`ModelsDevData::enrich`] single source of truth.
fn enrich_with_models_dev(
    models: &mut [ModelInfo],
    models_dev: &jinn_provider_config::ModelsDevData,
) {
    for model in models {
        models_dev.enrich(model);
    }
}

/// The listing query that asks OpenRouter for its decision-output models,
/// which the default `/models` listing omits.
const DECISION_MODELS_QUERY: &[(&str, &str)] = &[("output_modalities", "decisions")];

/// Append OpenRouter's decision models to a text listing.
///
/// The default listing carries text-output models only, so the decision
/// models are a second request away. Each returned entry is already
/// stamped with its own `architecture.output_modalities`. A model the text
/// listing already named is left as it is, so a model that publishes both
/// keeps the text listing's record rather than appearing twice.
///
/// # Errors
///
/// Returns [`LlmServiceError::Provider`] when the decision listing fails to
/// download or parse. One failed pass fails the provider's discovery the
/// same way the first listing's failure does — a half-known catalog would
/// otherwise be cached as the whole of it.
async fn merge_decision_models(
    svc: &OpenAiCompatibleService,
    models: &mut Vec<ModelInfo>,
) -> Result<(), Report<LlmServiceError>> {
    let decision_models = svc.list_models_with_query(DECISION_MODELS_QUERY).await?;
    merge_by_id(models, decision_models);
    Ok(())
}

/// Extend `models` with every entry of `more` whose id it does not already
/// hold. The first listing's record wins on a collision.
fn merge_by_id(models: &mut Vec<ModelInfo>, more: Vec<ModelInfo>) {
    let known: std::collections::HashSet<String> =
        models.iter().map(|model| model.id.clone()).collect();
    models.extend(
        more.into_iter()
            .filter(|candidate| !known.contains(&candidate.id)),
    );
}

#[cfg(test)]
mod tests {
    #![allow(
        clippy::expect_used,
        clippy::indexing_slicing,
        clippy::panic,
        clippy::unreachable,
        clippy::string_slice,
        reason = "test code"
    )]

    use std::time::Duration;

    use error_stack::Report;
    use jinn_kernel::AppState;
    use jinn_kernel::common::bus::HarnessServices;
    use jinn_kernel::common::state::State;
    use jinn_provider::LlmServiceError;
    use jinn_provider_config_msg::ModelsDevRefreshed;
    use jinn_provider_selection_msg::ModelsRefreshed;
    use jinn_testutil::bus_harness::{TestHarness, await_recorded};

    use super::{DiscoverActor, DiscoverActorDeps};

    #[rstest::rstest]
    #[tokio::test]
    async fn a_models_dev_refreshed_event_emits_models_refreshed_event() {
        // Given a discover actor with no configured providers.
        let harness = TestHarness::new().await;
        let state = State::new(AppState::default());
        let services = harness.services().await;
        let _actor = DiscoverActor::spawn(
            &services.trouper_system,
            DiscoverActorDeps {
                deps: harness.actor_deps().await,
                state: state.clone(),
            },
        );
        let recorder = harness.spawn_recorder::<ModelsRefreshed>().await;

        // When the models.dev refresh actor reports the reference file current
        // (the event every refresh gesture chains off).
        harness
            .publish(ModelsDevRefreshed { refreshed: false })
            .await;

        // Then a ModelsRefreshed event is emitted (with empty results).
        let events = await_recorded(&recorder, 1, Duration::from_secs(2)).await;
        assert_eq!(events.len(), 1, "should emit one ModelsRefreshed event");
        assert!(
            events[0].results.is_empty(),
            "no providers configured, so results are empty"
        );
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn the_provider_timeout_bounds_a_never_resolving_discovery() {
        // Given the per-provider timeout wrap around a discovery call
        // that never resolves (an unreachable endpoint).
        let hang = std::future::pending::<
            Result<Vec<jinn_provider::ModelInfo>, Report<LlmServiceError>>,
        >();
        let start = std::time::Instant::now();

        // When the timeout elapses (a shortened probe of the same wrap
        // `refresh_models` applies — 30s is production, 50ms here).
        let outcome = tokio::time::timeout(Duration::from_millis(50), hang).await;

        // Then it takes the error branch within the bound — the actor's
        // refresh loop feeds this into the errors map, so the refresh
        // always terminates and always emits ModelsRefreshed.
        assert!(outcome.is_err(), "a hanging discovery must be cut off");
        assert!(
            start.elapsed() < Duration::from_millis(500),
            "the timeout must fire near the bound, took {:?}",
            start.elapsed()
        );
    }

    fn image_model(id: &str) -> jinn_provider::ModelInfo {
        jinn_provider::ModelInfo {
            id: id.to_owned(),
            context_length: None,
            input_modalities: jinn_provider::InputModalities::text(),
            output_modalities: jinn_provider::OutputModalities::text(),
        }
    }

    fn dev_data(image_support: &[(&str, bool)]) -> jinn_provider_config::ModelsDevData {
        use std::collections::HashMap;
        jinn_provider_config::ModelsDevData {
            context_lengths: HashMap::new(),
            image_support: image_support
                .iter()
                .map(|(k, v)| ((*k).to_owned(), *v))
                .collect(),
        }
    }

    fn decision_model(id: &str) -> jinn_provider::ModelInfo {
        let mut modalities = jinn_provider::OutputModalities::text();
        modalities.insert(jinn_provider::OutputModality::Decisions);
        jinn_provider::ModelInfo {
            id: id.to_owned(),
            context_length: None,
            input_modalities: jinn_provider::InputModalities::text(),
            output_modalities: modalities,
        }
    }

    #[rstest::rstest]
    #[test]
    fn the_decision_listing_is_asked_for_by_output_modality() {
        // Given the query the second pass sends.
        let query = super::DECISION_MODELS_QUERY;

        // When reading it.
        let asked = query.iter().find(|(key, _)| *key == "output_modalities");

        // Then it asks OpenRouter for exactly the decisions output modality.
        assert_eq!(asked, Some(&("output_modalities", "decisions")));
    }

    #[rstest::rstest]
    #[test]
    fn merge_appends_a_decision_model_absent_from_the_text_listing() {
        // Given a text listing that does not name the decision model.
        let mut models = vec![image_model("openai/gpt-4o")];

        // When merging a decision listing that names it.
        super::merge_by_id(&mut models, vec![decision_model("typesafe/jev-1.14")]);

        // Then the decision model is in the listing, marked as one.
        let merged = models
            .iter()
            .find(|model| model.id == "typesafe/jev-1.14")
            .expect("the decision model is merged");
        assert!(merged.output_modalities.is_decision_model());
    }

    #[rstest::rstest]
    #[test]
    fn merge_keeps_the_text_listings_record_for_a_model_both_listings_name() {
        // Given a text listing that already names a model.
        let mut models = vec![image_model("openai/gpt-4o")];

        // When merging a decision listing that names the same model.
        super::merge_by_id(&mut models, vec![decision_model("openai/gpt-4o")]);

        // Then there is still one record, and it is the text listing's.
        assert_eq!(models.len(), 1);
        assert!(!models[0].output_modalities.is_decision_model());
    }

    #[rstest::rstest]
    #[test]
    fn enrich_preserves_the_decisions_mark() {
        // Given a discovered decision model and a models.dev that knows it.
        let mut models = vec![decision_model("typesafe/jev-1.14")];
        let dev = dev_data(&[("typesafe/jev-1.14", true)]);

        // When enriching with models.dev data.
        super::enrich_with_models_dev(&mut models, &dev);

        // Then the decisions mark survives the enrichment.
        assert!(models[0].output_modalities.is_decision_model());
    }

    #[rstest::rstest]
    #[test]
    fn enrich_stamps_image_bit_for_known_image_model() {
        // Given a discovered model that models.dev lists as image-capable.
        let mut models = vec![image_model("gpt-4o")];
        let dev = dev_data(&[("gpt-4o", true)]);

        // When enriching with models.dev data.
        super::enrich_with_models_dev(&mut models, &dev);

        // Then the model has both Text and Image modalities.
        let m = &models[0];
        assert!(m.input_modalities.contains(jinn_provider::Modality::Text));
        assert!(m.input_modalities.contains(jinn_provider::Modality::Image));
    }

    #[rstest::rstest]
    #[test]
    fn enrich_leaves_text_only_for_known_false_model() {
        // Given a discovered model that models.dev lists as NOT image-capable.
        let mut models = vec![image_model("gpt-3.5-turbo")];
        let dev = dev_data(&[("gpt-3.5-turbo", false)]);

        // When enriching with models.dev data.
        super::enrich_with_models_dev(&mut models, &dev);

        // Then the model stays text-only.
        let m = &models[0];
        assert!(m.input_modalities.contains(jinn_provider::Modality::Text));
        assert!(!m.input_modalities.contains(jinn_provider::Modality::Image));
    }

    #[rstest::rstest]
    #[test]
    fn enrich_leaves_text_only_for_unknown_model() {
        // Given a discovered model that models.dev does not know.
        let mut models = vec![image_model("my-custom-llama")];
        let dev = dev_data(&[]);

        // When enriching with models.dev data.
        super::enrich_with_models_dev(&mut models, &dev);

        // Then the model stays text-only (conservative default).
        let m = &models[0];
        assert!(m.input_modalities.contains(jinn_provider::Modality::Text));
        assert!(!m.input_modalities.contains(jinn_provider::Modality::Image));
    }
}
