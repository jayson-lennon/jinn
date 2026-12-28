//! Models.dev reference-file refresh actor.
//!
//! The one owner of `~/.cache/jinn/models.dev.json`. It has no timer: it
//! refreshes when the application touches model metadata, which is how a
//! jinn that runs for weeks keeps the file current without a background
//! waker. Two shapes of ask:
//!
//! - **Forced** — [`RefreshModelsDev`], the command the provider picker's
//!   and the model market's `<c-r>` publish. Fetch regardless of age.
//! - **Age-restricted** — the three events the application emits as it is
//!   used: [`ModelCacheLoaded`] (boot and every `providers.toml` reload),
//!   [`MarketModelsRefreshed`] (the market's listing landed), and
//!   [`ProviderSwitched`] (the user changed model). Fetch only when the
//!   file is [`REFRESH_AGE`] old or older.
//!
//! Every pass ends in one [`ModelsDevRefreshed`], whatever it did. The
//! `refreshed` flag says whether the file was rewritten; a failed fetch
//! keeps the standing file and publishes `refreshed: false`. Discovery
//! chains off that event, so one `<c-r>` press enriches from the file the
//! press fetched.

use std::time::{Duration, SystemTime};

use error_stack::Report;
use jinn_kernel::common::actor_deps::{ActorDeps, BusPublish};
use jinn_model_market_msg::MarketModelsRefreshed;
use jinn_provider_config::ModelsDevFetchError;
use jinn_provider_config_msg::{ModelsDevRefreshed, RefreshModelsDev};
use jinn_provider_selection_msg::{ModelCacheLoaded, ProviderSwitched};
use marked_path::{Absolute, MarkedPathBuf};
use trouper::actor::{ActorPath, MsgHandler, ServiceActor};
use trouper::context::MsgCtx;
use trouper::registry::RegistryError;

/// How old the reference file must be before an age-restricted trigger
/// refetches it. A file exactly this old is refetched: the rule is "this
/// old or older", so a weekly use never finds a file older than the window.
pub const REFRESH_AGE: Duration = Duration::from_hours(7 * 24);

/// Static path the actor spawns at (one instance per process).
pub const MODELS_DEV_REFRESH_ACTOR_PATH: &str = "jinn.provider_config.models_dev_refresh";

/// What asked for a pass. Pure data, so the age rule is decided without a
/// bus, a clock, or a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Trigger {
    /// `<c-r>`: fetch regardless of age.
    Forced,
    /// The application touched model metadata: fetch only when stale.
    AgeRestricted,
}

/// The reference-file refresh actor.
pub struct ModelsDevRefreshActor {
    deps: ActorDeps,
    path: MarkedPathBuf<Absolute>,
    url: String,
}

/// Dependencies for spawning a [`ModelsDevRefreshActor`].
#[derive(Clone)]
pub struct ModelsDevRefreshActorDeps {
    /// Universal actor dependencies (bus, services, etc.).
    pub deps: ActorDeps,
    /// Where the reference file lives. Composition passes the app paths'
    /// `models_dev_user_path`; a test passes a temp dir's.
    pub path: MarkedPathBuf<Absolute>,
    /// The dump's URL. Composition passes [`jinn_provider_config::MODELS_DEV_URL`];
    /// a test passes a mock server's.
    pub url: String,
}

impl ModelsDevRefreshActorDeps {
    /// The production deps: the app paths' reference file and the real dump.
    #[must_use]
    pub fn production(deps: ActorDeps) -> Self {
        let path = deps.services.paths.models_dev_user_path();
        Self {
            deps,
            path,
            url: jinn_provider_config::MODELS_DEV_URL.to_owned(),
        }
    }
}

impl ServiceActor for ModelsDevRefreshActor {
    #[expect(
        clippy::unused_async_trait_impl,
        reason = "ServiceActor::start is async by trait contract"
    )]
    async fn init(_args: &trouper::json::Json) -> Result<Self, Report<RegistryError>> {
        // Never called: spawned via `spawn`'s init_with (typed deps can't
        // ride the JSON args).
        Err(Report::new(RegistryError::InvalidSpec)
            .attach("ModelsDevRefreshActor spawns via init_with"))
    }
}

impl ModelsDevRefreshActor {
    /// Spawns the actor onto the trouper system; its subscriptions are
    /// live when this returns.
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
        deps: ModelsDevRefreshActorDeps,
    ) -> ActorPath {
        let path = ActorPath::new(MODELS_DEV_REFRESH_ACTOR_PATH);
        trouper::builder::spawn_service_builder::<Self>(system)
            .at(path.clone())
            .init_with({
                let deps = deps.clone();
                move || {
                    let deps = deps.clone();
                    Box::pin(async move {
                        Ok(Self {
                            deps: deps.deps,
                            path: deps.path,
                            url: deps.url,
                        })
                    })
                }
            })
            .handles::<RefreshModelsDev>()
            .handles::<ModelCacheLoaded>()
            .handles::<MarketModelsRefreshed>()
            .handles::<ProviderSwitched>()
            .emits::<ModelsDevRefreshed>()
            .mailbox(64, trouper::inbox::OverloadPolicy::Block)
            .start();
        path
    }
}

impl MsgHandler<RefreshModelsDev> for ModelsDevRefreshActor {
    async fn handle(&mut self, _msg: &RefreshModelsDev, _ctx: &mut MsgCtx<'_>) {
        self.run(Trigger::Forced).await;
    }
}

impl MsgHandler<ModelCacheLoaded> for ModelsDevRefreshActor {
    async fn handle(&mut self, _msg: &ModelCacheLoaded, _ctx: &mut MsgCtx<'_>) {
        self.run(Trigger::AgeRestricted).await;
    }
}

impl MsgHandler<MarketModelsRefreshed> for ModelsDevRefreshActor {
    async fn handle(&mut self, _msg: &MarketModelsRefreshed, _ctx: &mut MsgCtx<'_>) {
        self.run(Trigger::AgeRestricted).await;
    }
}

impl MsgHandler<ProviderSwitched> for ModelsDevRefreshActor {
    async fn handle(&mut self, _msg: &ProviderSwitched, _ctx: &mut MsgCtx<'_>) {
        self.run(Trigger::AgeRestricted).await;
    }
}

impl BusPublish for ModelsDevRefreshActor {
    fn bus(&self) -> &jinn_kernel::common::services::bus_service::BusService {
        self.deps.bus()
    }
}

impl ModelsDevRefreshActor {
    /// One pass: decide, maybe fetch, publish the outcome.
    async fn run(&self, trigger: Trigger) {
        let path = &self.path;
        let refreshed = match should_fetch(trigger, file_age(path), REFRESH_AGE) {
            FetchDecision::Fetch => match fetch(&self.url, path).await {
                Ok(_) => true,
                Err(report) => {
                    // The standing file is whole; the fetch wrote nothing.
                    // The next trigger asks again, so one outage costs one
                    // skipped pass, not a stale file forever.
                    tracing::warn!(?report, "models.dev refresh failed; standing file kept");
                    false
                }
            },
            FetchDecision::Keep => false,
        };
        self.publish(ModelsDevRefreshed { refreshed }).await;
    }
}

/// Fetches the reference file into `path` through the shared fetch.
async fn fetch(
    url: &str,
    path: &MarkedPathBuf<Absolute>,
) -> Result<jinn_provider_config::ModelsDevCounts, Report<ModelsDevFetchError>> {
    jinn_provider_config::fetch_models_dev(url, path).await
}

/// The outcome of the age rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FetchDecision {
    /// Run the fetch.
    Fetch,
    /// Leave the standing file alone.
    Keep,
}

/// The age rule, as a pure function of the trigger and the file's age.
///
/// A forced trigger always fetches. An age-restricted one fetches when the
/// file is `max_age` old or older — and when there is no file at all, so a
/// fresh root gets one on first use.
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

/// How old the file at `path` is, or `None` when there is no file.
///
/// A modification time in the future (clock skew) reads as zero — fresh —
/// so skew can never trigger a refetch loop.
fn file_age(path: &MarkedPathBuf<Absolute>) -> Option<Duration> {
    let modified = std::fs::metadata(path).ok()?.modified().ok()?;
    Some(
        SystemTime::now()
            .duration_since(modified)
            .unwrap_or(Duration::ZERO),
    )
}

#[cfg(test)]
mod tests {
    #![allow(
        clippy::expect_used,
        clippy::panic,
        clippy::indexing_slicing,
        clippy::unchecked_time_subtraction,
        reason = "test code"
    )]

    use super::*;
    use jinn_kernel::common::bus::HarnessServices;
    use jinn_provider_selection_msg::{ModelCacheLoaded, ProviderSwitched};
    use jinn_testutil::bus_harness::{Recorder, TestHarness, await_recorded};
    use std::time::Duration;

    const WEEK: Duration = REFRESH_AGE;

    #[rstest::rstest]
    #[case(Trigger::Forced, Some(Duration::from_secs(60)), FetchDecision::Fetch)]
    #[case(Trigger::Forced, Some(WEEK), FetchDecision::Fetch)]
    #[case(Trigger::Forced, None, FetchDecision::Fetch)]
    #[case(Trigger::AgeRestricted, None, FetchDecision::Fetch)]
    #[case(Trigger::AgeRestricted, Some(WEEK), FetchDecision::Fetch)]
    #[case(Trigger::AgeRestricted, Some(WEEK + Duration::from_secs(1)), FetchDecision::Fetch)]
    #[case(Trigger::AgeRestricted, Some(WEEK - Duration::from_secs(1)), FetchDecision::Keep)]
    #[case(Trigger::AgeRestricted, Some(Duration::ZERO), FetchDecision::Keep)]
    fn the_age_rule_decides_from_trigger_and_file_age(
        #[case] trigger: Trigger,
        #[case] age: Option<Duration>,
        #[case] expected: FetchDecision,
    ) {
        // Given a trigger and the file's age.
        // When applying the age rule with the production window.
        let decision = should_fetch(trigger, age, WEEK);

        // Then the decision is the rule's: forced always, stale-or-missing on use.
        assert_eq!(decision, expected);
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn refresh_models_dev_fetches_regardless_of_a_fresh_file() {
        // Given a standing file one minute old.
        let mut fixture = Fixture::new().await;
        fixture.standing_file("STANDING");
        fixture.age_file(Duration::from_secs(60));
        let mock = fixture.serve_dump();
        let actor = fixture.spawn(mock).await;

        // When the forced refresh command arrives.
        fixture
            .harness
            .system()
            .tell(actor, RefreshModelsDev)
            .await
            .expect("command delivers");

        // Then the file is rewritten and the event says so.
        let events = fixture.await_events(1).await;
        assert!(events[0].refreshed, "a forced refresh rewrites the file");
        assert_eq!(fixture.read_file(), fixture.dump_body());
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn refresh_models_dev_fetches_when_there_is_no_file() {
        // Given no standing file at all.
        let mut fixture = Fixture::new().await;
        let mock = fixture.serve_dump();
        let actor = fixture.spawn(mock).await;

        // When the forced refresh command arrives.
        fixture
            .harness
            .system()
            .tell(actor, RefreshModelsDev)
            .await
            .expect("command delivers");

        // Then the file exists and holds the dump.
        fixture.await_events(1).await;
        assert_eq!(fixture.read_file(), fixture.dump_body());
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn a_market_refresh_refetches_a_file_seven_days_old_or_older() {
        // Given a standing file eight days old.
        let mut fixture = Fixture::new().await;
        fixture.standing_file("STANDING");
        fixture.age_file(REFRESH_AGE + Duration::from_secs(60));
        let mock = fixture.serve_dump();
        let _actor = fixture.spawn(mock).await;

        // When the market reports its listing refreshed.
        fixture.harness.publish(MarketModelsRefreshed).await;

        // Then the stale file is replaced and the event says so.
        let events = fixture.await_events(1).await;
        assert!(events[0].refreshed, "a file past the window is refetched");
        assert_eq!(fixture.read_file(), fixture.dump_body());
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn a_market_refresh_keeps_a_file_younger_than_seven_days() {
        // Given a standing file six days old.
        let mut fixture = Fixture::new().await;
        fixture.standing_file("STANDING");
        fixture.age_file(REFRESH_AGE - Duration::from_secs(60));
        let mock = fixture.serve_dump();
        let _actor = fixture.spawn(mock).await;

        // When the market reports its listing refreshed.
        fixture.harness.publish(MarketModelsRefreshed).await;

        // Then nothing is fetched: the file stands and the event says so.
        let events = fixture.await_events(1).await;
        assert!(!events[0].refreshed, "a file inside the window is kept");
        assert_eq!(fixture.read_file(), "STANDING");
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn a_model_switch_refetches_a_file_exactly_at_the_window() {
        // Given a standing file exactly seven days old.
        let mut fixture = Fixture::new().await;
        fixture.standing_file("STANDING");
        fixture.age_file(REFRESH_AGE);
        let mock = fixture.serve_dump();
        let _actor = fixture.spawn(mock).await;

        // When the user switches model.
        fixture
            .harness
            .publish(ProviderSwitched {
                session_id: jinn_core_types::SessionId::new(),
                provider_name: "openrouter".to_owned(),
            })
            .await;

        // Then the file at the window's edge is refetched — "this old or older".
        let events = fixture.await_events(1).await;
        assert!(
            events[0].refreshed,
            "a file exactly at the window is refetched"
        );
        assert_eq!(fixture.read_file(), fixture.dump_body());
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn a_cache_load_refetches_a_file_seven_days_old_or_older() {
        // Given a standing file eight days old.
        let mut fixture = Fixture::new().await;
        fixture.standing_file("STANDING");
        fixture.age_file(REFRESH_AGE + Duration::from_secs(60));
        let mock = fixture.serve_dump();
        let _actor = fixture.spawn(mock).await;

        // When a model cache load is announced (boot, or a providers.toml reload).
        fixture
            .harness
            .publish(ModelCacheLoaded {
                cache: jinn_provider_config::ModelCache::new(),
            })
            .await;

        // Then the stale file is replaced.
        let events = fixture.await_events(1).await;
        assert!(events[0].refreshed);
        assert_eq!(fixture.read_file(), fixture.dump_body());
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn a_failed_fetch_keeps_the_standing_file_and_reports_no_refresh() {
        // Given a standing file and a dump server that answers HTTP 500.
        let mut fixture = Fixture::new().await;
        fixture.standing_file("STANDING");
        let fail = fixture.fail_with(500);
        let actor = fixture.spawn(fail).await;

        // When the forced refresh command arrives.
        fixture
            .harness
            .system()
            .tell(actor, RefreshModelsDev)
            .await
            .expect("command delivers");

        // Then the standing file is byte-for-byte what it was and the event says no refresh.
        let events = fixture.await_events(1).await;
        assert!(!events[0].refreshed, "a failed fetch is not a refresh");
        assert_eq!(fixture.read_file(), "STANDING");
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn a_forced_refresh_runs_discovery_after_the_file_is_current() {
        // Given both actors on one bus, and a discover recorder.
        let mut fixture = Fixture::new().await;
        let mock = fixture.serve_dump();
        let actor = fixture.spawn(mock).await;
        let discover = super::super::discover_actor::DiscoverActor::spawn(
            fixture.harness.system(),
            super::super::discover_actor::DiscoverActorDeps {
                deps: fixture.harness.actor_deps().await,
                state: jinn_kernel::common::state::State::new(jinn_kernel::AppState::default()),
            },
        );
        let discover_events = fixture
            .harness
            .spawn_recorder::<jinn_provider_selection_msg::ModelsRefreshed>()
            .await;
        let _ = (actor, discover);

        // When the picker's `<c-r>` command arrives.
        fixture.harness.publish(RefreshModelsDev).await;

        // Then the reference file was made current first, and discovery ran after.
        let refresh = fixture.await_events(1).await;
        assert!(refresh[0].refreshed, "the forced pass fetched the file");
        let discovered = await_recorded(&discover_events, 1, Duration::from_secs(5)).await;
        assert_eq!(
            discovered.len(),
            1,
            "discovery ran once, on the refresh's event"
        );
        assert_eq!(fixture.read_file(), fixture.dump_body());
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn discovery_does_not_run_on_the_refresh_command_alone() {
        // Given a discover actor and no refresh actor: the command has no handler.
        let fixture = Fixture::new().await;
        let _discover = super::super::discover_actor::DiscoverActor::spawn(
            fixture.harness.system(),
            super::super::discover_actor::DiscoverActorDeps {
                deps: fixture.harness.actor_deps().await,
                state: jinn_kernel::common::state::State::new(jinn_kernel::AppState::default()),
            },
        );
        let discover_events = fixture
            .harness
            .spawn_recorder::<jinn_provider_selection_msg::ModelsRefreshed>()
            .await;

        // When the refresh command is published with nobody to handle it.
        fixture.harness.publish(RefreshModelsDev).await;

        // Then discovery never runs — it starts on the event, not the command.
        let discovered = await_recorded(&discover_events, 1, Duration::from_millis(300)).await;
        assert!(
            discovered.is_empty(),
            "discovery must wait for the refresh event"
        );
    }

    /// One spawned-actor test's pieces: a mock dump server, a temp file
    /// path, and the bus harness with a recorder for the actor's event.
    struct Fixture {
        harness: TestHarness,
        server: mockito::ServerGuard,
        path: MarkedPathBuf<Absolute>,
        /// The temp root holding `path`; the fixture owns it so it outlives
        /// every read and write the test makes.
        _dir: jinn_testutil::JinnTempDir,
        dump: serde_json::Value,
        recorder: Recorder<ModelsDevRefreshed>,
    }

    impl Fixture {
        async fn new() -> Self {
            let harness = TestHarness::new().await;
            let recorder = harness.spawn_recorder::<ModelsDevRefreshed>().await;
            let dir = jinn_testutil::tempdir();
            let path = dir
                .path
                .join("models.dev.json")
                .expect("temp root joins a bare name");
            Self {
                harness,
                server: mockito::Server::new_async().await,
                path,
                _dir: dir,
                dump: serde_json::json!({
                    "moonshotai": {"models": {"kimi-k3.2-flash": {
                        "modalities": {"input": ["text", "image", "video"]}
                    }}}
                }),
                recorder,
            }
        }

        fn url(&self) -> String {
            format!("{}/api.json", self.server.url())
        }

        fn dump_body(&self) -> String {
            self.dump.to_string()
        }

        /// Serves the dump with HTTP 200.
        fn serve_dump(&mut self) -> mockito::Mock {
            self.server
                .mock("GET", "/api.json")
                .with_status(200)
                .with_header("content-type", "application/json")
                .with_body(self.dump_body())
                .create()
        }

        /// Serves `status` with no body.
        fn fail_with(&mut self, status: usize) -> mockito::Mock {
            self.server
                .mock("GET", "/api.json")
                .with_status(status)
                .create()
        }

        fn standing_file(&self, body: &str) {
            std::fs::write(&self.path, body).expect("seed standing file");
        }

        /// Backdates the file's modification time by `age`.
        fn age_file(&self, age: Duration) {
            let file = std::fs::OpenOptions::new()
                .write(true)
                .open(&self.path)
                .expect("open standing file");
            let then = SystemTime::now() - age;
            file.set_times(std::fs::FileTimes::new().set_modified(then))
                .expect("backdate");
        }

        fn read_file(&self) -> String {
            std::fs::read_to_string(&self.path).expect("read file")
        }

        /// Spawns the actor; `mock` is the dump server's one standing mock,
        /// held by the caller so it lives as long as the test.
        async fn spawn(&self, _mock: mockito::Mock) -> ActorPath {
            let deps = self.harness.actor_deps().await;
            ModelsDevRefreshActor::spawn(
                self.harness.system(),
                ModelsDevRefreshActorDeps {
                    deps,
                    path: self.path.clone(),
                    url: self.url(),
                },
            )
        }

        async fn await_events(&self, min: usize) -> Vec<ModelsDevRefreshed> {
            await_recorded(&self.recorder, min, Duration::from_secs(5)).await
        }
    }
}
