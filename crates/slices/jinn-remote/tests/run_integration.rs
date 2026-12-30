//! The script-to-server contract: a sample Lua batch script run through
//! the real `jinn lua` runtime against the real `/run` router, with the
//! turn's completion faked at the bus.
//!
//! This is the test tier the plan named in place of a shipped script: it
//! proves the shape a user writes against — `jinn.http.request` to
//! `POST /run`, the reply appended per line — end to end, without booting
//! a real jinn.

#![allow(
    clippy::expect_used,
    reason = "test assertions need expect to state what went wrong"
)]

use std::sync::Arc;
use std::time::Duration;

/// Installs the rustls crypto provider in this test binary. reqwest is
/// built with `rustls-no-provider`, so without a process-wide default every
/// `reqwest::Client` panics with "No provider set" at construction. Test
/// binaries never run `main()`, hence this hook — the `jinn` crate's own
/// test binaries carry the same one.
#[ctor::ctor]
fn install_rustls_provider_for_tests() {
    let _ = rustls::crypto::ring::default_provider().install_default();
}

use jinn_app_state::AppState;
use jinn_chat_input_msg::EnqueueUserMessage;
use jinn_config::testutil::config_layer;
use jinn_core_types::ModelSelection;
use jinn_kernel::ChatEntry;
use jinn_kernel::Services;
use jinn_kernel::State;
use jinn_persona_msg::Personas;
use jinn_persona_msg::personas_slot;
use jinn_preferences_config::app_state_file::AppStateFile;
use jinn_provider_config::ProviderEntry;
use jinn_provider_config::ProviderRegistry;
use jinn_provider_config::ProviderRegistryService;
use jinn_provider_config::ProvidersConfig;
use jinn_remote::run::RunCtx;
use jinn_remote::server::ServerShared;
use jinn_remote::server::router;
use jinn_session_msg::TurnCompleted;
use jinn_session_msg::TurnOutcome;
use jinn_slices::Slices;
use jinn_slices::bus::BusService;
use jinn_testutil::TestRoot;
use jinn_testutil::bus_harness::TestHarness;
use jinn_testutil::bus_harness::await_recorded;
use marked_path::Absolute;
use marked_path::MarkedPathAccess as _;
use marked_path::MarkedPathBuf;

/// The model the fixture registry knows.
const MODEL: &str = "testprov/testmodel";

/// What the fake turn saw for one run: the prompt and every profile
/// fact the bare-run assertion reads.
#[derive(Debug, Clone)]
struct SeenRun {
    prompt: String,
    tool_filter: Option<jinn_core_types::NameFilter>,
    skill_filter: Option<jinn_core_types::NameFilter>,
    model: ModelSelection,
    persona: String,
    mcp: std::collections::BTreeSet<String>,
    cwd: MarkedPathBuf<Absolute>,
    skips_environment_discovery: bool,
    is_bare_system_prompt: bool,
    origin: jinn_session_msg::SessionOrigin,
    parent_session: Option<jinn_core_types::SessionId>,
}

/// The whole fixture: harness, server on an ephemeral port, the fake turn.
struct Server {
    base_url: String,
    seen: Arc<parking_lot::Mutex<Vec<SeenRun>>>,
    /// The provider registry the server resolves against — shared with
    /// it, so a pin set here is visible to `/endpoints`.
    registry: jinn_provider_config::ProviderRegistryService,
    _harness: TestHarness,
    _serve: tokio::task::JoinHandle<()>,
}

impl Server {
    /// Pins `tag` as `model`'s default route, as `providers.toml` would.
    fn registry_pin(&self, model: &str, tag: &str) {
        self.registry.set_endpoint_default(model, tag);
    }

    /// Boots the real router over a real trouper bus on `127.0.0.1:0`
    /// and spawns the fake turn that completes every run.
    async fn boot() -> Self {
        Self::boot_with_lister(None).await
    }

    /// [`Self::boot`] with an injected endpoint lister, so `/endpoints`
    /// and the `endpoint` knob can be exercised without the network.
    async fn boot_with_lister(lister: Option<jinn_remote::run::EndpointLister>) -> Self {
        let harness = TestHarness::new().await;
        let state = State::new(AppState::default());
        let mut services = Services::new_fake_with_bus(harness.bus()).await;
        services.trouper_system = harness.system().clone();
        services.provider_registry = ProviderRegistryService::new(
            ProviderRegistry::from_config(ProvidersConfig {
                providers: [(
                    "testprov".to_owned(),
                    ProviderEntry {
                        backend: "openai-compat".to_owned(),
                        models: vec!["testmodel".to_owned()],
                        base_url: Some("http://localhost:11434/v1".to_owned()),
                        api_key_env: None,
                        account: None,
                        requires_key: false,
                        extra_body: None,
                        context_length: None,
                        model_info: Vec::new(),
                    },
                )]
                .into_iter()
                .collect(),
                aliases: Vec::new(),
                default_provider: None,
                endpoint_defaults: Vec::new(),
            })
            .expect("registry builds"),
        );
        let personas = {
            let slices = Slices::new();
            slices
                .register::<Personas>(
                    personas_slot(),
                    Personas::new(vec![jinn_slices::persona::Persona {
                        name: jinn_remote_msg::EMPTY_PERSONA_NAME.to_owned(),
                        description: String::new(),
                        body: String::new(),
                        handoff_prompt: "Generate a context compaction summary of this session."
                            .to_owned(),
                    }]),
                )
                .expect("slot is free")
        };
        let registry = services.provider_registry.clone();
        let run = RunCtx::new(
            state.clone(),
            config_layer(""),
            services,
            personas,
            harness.bus(),
        )
        .with_settle_budget(Duration::from_millis(20));
        let run = RunCtx {
            endpoint_lister: lister,
            ..run
        };
        let shared = ServerShared::new(
            state.clone(),
            BusService::new_recording().0,
            4242,
            0,
            "test".to_owned(),
            run,
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("ephemeral bind");
        let port = listener.local_addr().expect("addr").port();
        let app = router(shared);
        let serve = tokio::spawn(async move {
            if let Err(e) = axum::serve(listener, app).await {
                tracing::warn!("test /run server ended: {e}");
            }
        });

        let seen = Arc::new(parking_lot::Mutex::new(Vec::new()));
        spawn_fake_turn(&harness, &state, seen.clone()).await;

        Self {
            base_url: format!("http://127.0.0.1:{port}"),
            seen,
            registry,
            _harness: harness,
            _serve: serve,
        }
    }
}

/// Completes every run: on each `EnqueueUserMessage`, record the run's
/// prompt and profile, push an assistant entry, and publish the terminal
/// `TurnCompleted`. The reply echoes the prompt so order is checkable.
async fn spawn_fake_turn(
    harness: &TestHarness,
    state: &State,
    seen: Arc<parking_lot::Mutex<Vec<SeenRun>>>,
) {
    let enqueued = harness.spawn_recorder::<EnqueueUserMessage>().await;
    let bus = harness.bus();
    let state = state.clone();
    tokio::spawn(async move {
        loop {
            let msgs = await_recorded(&enqueued, 1, Duration::from_secs(30)).await;
            if msgs.is_empty() {
                return;
            }
            for msg in msgs {
                let id = msg.session_id.clone();
                let prompt = msg.entry.text();
                let seen_run = {
                    let guard = state.read();
                    guard.session.get(&id).map(|s| SeenRun {
                        prompt: prompt.clone(),
                        tool_filter: s.profile().tool_filter.clone(),
                        skill_filter: s.profile().skill_filter.clone(),
                        model: s.profile().model.clone(),
                        persona: s.persona_name().to_owned(),
                        mcp: s.enabled_mcp_servers().clone(),
                        cwd: s.cwd().clone(),
                        skips_environment_discovery: s.skips_environment_discovery(),
                        is_bare_system_prompt: s.is_bare_system_prompt(),
                        origin: s.origin(),
                        parent_session: s.parent_session().clone(),
                    })
                };
                if let Some(seen_run) = seen_run {
                    seen.lock().push(seen_run);
                }
                state.with_session(|view| {
                    view.session
                        .map()
                        .get_mut(&id)
                        .expect("run is in the map")
                        .push_entry(ChatEntry::assistant(format!("reply to: {prompt}")));
                });
                bus.publish(TurnCompleted {
                    session_id: id,
                    outcome: TurnOutcome::Succeeded,
                    turn: jinn_core_types::turn_identity::TurnToken::default(),
                })
                .await;
            }
        }
    });
}

/// Writes a file under the test root and returns its absolute path.
fn write(root: &TestRoot, name: &str, contents: &str) -> MarkedPathBuf<Absolute> {
    let path = root.join_str(name).expect("name joins");
    std::fs::write(path.as_path(), contents).expect("write");
    path
}

/// A sample script's path, beside this test's source.
fn sample_script(name: &str) -> MarkedPathBuf<Absolute> {
    <MarkedPathBuf<Absolute>>::new(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/samples")
            .join(name),
    )
    .expect("script path is absolute")
}

/// Runs the sample through the real Lua runtime and returns its outcome.
///
/// The Lua runner builds its own tokio runtime, which must not be built
/// or dropped inside this test's async context — so the call rides a
/// blocking thread and the inner runtime never touches the outer one.
///
/// The script runs in this process, so `Caps::new` reads this process's
/// environment. The suite itself runs under the bash tool when launched
/// from a jinn session, which exports `JINN_SESSION_ID` and `JINN_PORT`
/// to its children — a value the "no caller" tests here must not inherit,
/// or every run would parent to the session running the suite. Scrubbed
/// here, at the one entry point, rather than assumed absent.
async fn run_sample(script: &str, args: Vec<String>) -> jinn_lua::commands::CommandOutcome {
    run_sample_with_env(script, args, None).await
}

/// [`run_sample`] with `JINN_PORT` set to `port` for the script's run, the
/// way a launching instance exports it to the scripts it spawns — so a
/// sample's bare-path `jinn.llm.*` call resolves to that listener.
async fn run_sample_on_port(
    script: &str,
    args: Vec<String>,
    port: u16,
) -> jinn_lua::commands::CommandOutcome {
    run_sample_with_env(script, args, Some(port)).await
}

/// Serialises every run that touches `JINN_PORT`: the variable is
/// process-global, and only one script may see a value at a time.
static SAMPLE_ENV_LOCK: parking_lot::Mutex<()> = parking_lot::Mutex::new(());

async fn run_sample_with_env(
    script: &str,
    args: Vec<String>,
    port: Option<u16>,
) -> jinn_lua::commands::CommandOutcome {
    let script = sample_script(script);
    tokio::task::spawn_blocking(move || {
        let _guard = SAMPLE_ENV_LOCK.lock();
        // SAFETY: the guard serialises every writer of these names in this
        // test binary, and the only other writer — the bash tool that
        // launched the suite — wrote before this process started.
        unsafe { std::env::remove_var(jinn_lua::caps::SESSION_ID_ENV_VAR) };
        // SAFETY: same argument as above, for the port.
        unsafe { std::env::remove_var(jinn_lua::caps::PORT_ENV_VAR) };
        if let Some(port) = port {
            // SAFETY: still under the guard, so no concurrent reader of
            // the environment races this write.
            unsafe { std::env::set_var(jinn_lua::caps::PORT_ENV_VAR, port.to_string()) };
        }
        let outcome = jinn_lua::commands::run(
            &jinn_lua::RunMode::Script(script),
            args,
            jinn_lua::Timeout::Secs(60),
        )
        .expect("script runs");
        // SAFETY: still under the guard: leave the process as the other
        // tests expect it.
        unsafe { std::env::remove_var(jinn_lua::caps::PORT_ENV_VAR) };
        outcome
    })
    .await
    .expect("blocking task joins")
}

/// The request template the tests send: an allow filter over two tools
/// and the fixture model, no prompt.
fn template_json() -> String {
    r#"{"tools":{"mode":"allow","names":["read","grep"]},"model":"testprov/testmodel"}"#.to_owned()
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[rstest::rstest]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sample_batch_script_appends_replies_in_input_order() {
    // Given a server whose fake turn completes every run, and an input of
    // three lines with one blank.
    let server = Server::boot().await;
    let root = TestRoot::new();
    let input = write(&root, "in.txt", "first\n\n   \nsecond\n");
    let output = root.join_str("out.txt").expect("name joins");
    let template = write(&root, "template.json", &template_json());

    // When the sample script runs against it.
    let outcome = run_sample(
        "batch.lua",
        vec![
            input.as_path().display().to_string(),
            output.as_path().display().to_string(),
            server.base_url.clone(),
            template.as_path().display().to_string(),
        ],
    )
    .await;

    // Then it exits 0, two replies land in input order, and two prompts ran.
    assert_eq!(
        outcome.status,
        jinn_lua::ExitStatus(0),
        "{:?}",
        outcome.lines
    );
    let written = std::fs::read_to_string(output.as_path()).expect("output reads");
    assert_eq!(written, "reply to: first\nreply to: second\n");
    assert_eq!(server.seen.lock().len(), 2);
}

#[rstest::rstest]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sample_batch_script_passes_the_profile_through() {
    // Given the same server and a one-line input.
    let server = Server::boot().await;
    let root = TestRoot::new();
    let input = write(&root, "in.txt", "only line\n");
    let output = root.join_str("out.txt").expect("name joins");
    let template = write(&root, "template.json", &template_json());

    // When the sample script runs against it.
    let outcome = run_sample(
        "batch.lua",
        vec![
            input.as_path().display().to_string(),
            output.as_path().display().to_string(),
            server.base_url.clone(),
            template.as_path().display().to_string(),
        ],
    )
    .await;

    // Then the run session carried the template's filter and model verbatim,
    // and the prompt was the line.
    assert_eq!(
        outcome.status,
        jinn_lua::ExitStatus(0),
        "{:?}",
        outcome.lines
    );
    let seen = server.seen.lock();
    assert_eq!(seen.len(), 1);
    let run = seen.first().expect("one run was seen");
    assert_eq!(run.prompt, "only line");
    let filter = run.tool_filter.as_ref().expect("a tool filter");
    assert!(filter.permits("read"));
    assert!(filter.permits("grep"));
    assert!(!filter.permits("bash"));
    assert_eq!(run.model, ModelSelection::Single(MODEL.to_owned()));
}

#[rstest::rstest]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sample_batch_script_exits_nonzero_when_the_server_refuses() {
    // Given a server and a template naming an MCP server that is not configured.
    let server = Server::boot().await;
    let root = TestRoot::new();
    let input = write(&root, "in.txt", "a line\n");
    let output = root.join_str("out.txt").expect("name joins");
    let template = write(
        &root,
        "template.json",
        r#"{"model":"testprov/testmodel","mcp":["ghost"]}"#,
    );

    // When the sample script runs against it.
    let outcome = run_sample(
        "batch.lua",
        vec![
            input.as_path().display().to_string(),
            output.as_path().display().to_string(),
            server.base_url.clone(),
            template.as_path().display().to_string(),
        ],
    )
    .await;

    // Then it exits 1 and wrote no reply.

    assert_eq!(outcome.status, jinn_lua::ExitStatus(1));
    let written = std::fs::read_to_string(output.as_path()).expect("output reads");
    assert_eq!(written, "");
}

/// The fixture server's port, stripped of its `http://127.0.0.1:` prefix —
/// the shape a sample script expects in `jinn.args[1]`.
fn port_of(server: &Server) -> String {
    server
        .base_url
        .strip_prefix("http://127.0.0.1:")
        .expect("the base url carries the port")
        .to_owned()
}

#[rstest::rstest]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn hello_script_with_a_cwd_knob_roots_the_run_there() {
    // Given a server, a fresh directory, and the cwd sample run against it.
    let server = Server::boot().await;
    let dir = jinn_testutil::tempdir();
    let raw = dir.path.as_path().to_string_lossy().into_owned();
    let outcome = run_sample("cwd.lua", vec![port_of(&server), raw, MODEL.to_owned()]).await;
    let refusal =
        std::fs::read_to_string(dir.path.as_path().join("refusal.txt")).unwrap_or_default();
    assert_eq!(
        outcome.status,
        jinn_lua::ExitStatus(0),
        "refusal: {refusal:?}; lines: {:?}",
        outcome.lines
    );

    // Then the run session is rooted in the directory the script named.
    let seen = server.seen.lock();
    let run = seen.first().expect("one run was seen");
    assert_eq!(run.cwd, dir.path);
}

#[rstest::rstest]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn endpoints_route_lists_the_models_tags_with_the_pin_marked() {
    // Given a server whose endpoint lister answers two tags for the
    // fixture model, with the first pinned as its default.
    let server = Server::boot_with_lister(Some(Arc::new(|model| {
        assert_eq!(model, MODEL, "the lister is asked for the resolved model");
        Ok(vec!["gmicloud/fp8".to_owned(), "pearl/flex".to_owned()])
    })))
    .await;
    server.registry_pin(MODEL, "gmicloud/fp8");
    let client = reqwest::Client::new();

    // When asking the route for that model.
    let reply: jinn_remote_msg::EndpointsResponse = client
        .get(format!("{}/endpoints", server.base_url))
        .query(&[("model", MODEL)])
        .send()
        .await
        .expect("reachable")
        .json()
        .await
        .expect("json");

    // Then the tags come back in order with the pin named.
    assert_eq!(reply.model, MODEL);
    assert_eq!(reply.endpoints, vec!["gmicloud/fp8", "pearl/flex"]);
    assert_eq!(reply.pinned.as_deref(), Some("gmicloud/fp8"));
}

#[rstest::rstest]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn endpoints_route_refuses_an_unknown_model() {
    // Given a server with any lister, and a model it does not resolve.
    let server = Server::boot_with_lister(Some(Arc::new(|_| Ok(vec![])))).await;
    let client = reqwest::Client::new();

    // When asking the route for that model.
    let response = client
        .get(format!("{}/endpoints", server.base_url))
        .query(&[("model", "nope/nope")])
        .send()
        .await
        .expect("reachable");

    // Then it is a 400 naming the model, and the lister was never asked.
    assert_eq!(response.status(), reqwest::StatusCode::BAD_REQUEST);
    let error: jinn_remote_msg::ErrorBody = response.json().await.expect("json");
    assert!(
        error.error.contains("unknown model `nope/nope`"),
        "got: {}",
        error.error
    );
}

#[rstest::rstest]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn hello_script_leaves_the_run_session_bare() {
    // Given a server, and the hello script run against it.
    let server = Server::boot().await;
    let outcome = run_sample("hello.lua", vec![port_of(&server), MODEL.to_owned()]).await;
    assert_eq!(
        outcome.status,
        jinn_lua::ExitStatus(0),
        "{:?}",
        outcome.lines
    );

    // Then the run session the server built carries nothing the request
    // did not name: no tools, no skills, no MCP servers, the empty persona,
    // no environment discovery, and the instance's own cwd.
    let seen = server.seen.lock();
    assert_eq!(seen.len(), 1);
    let run = seen.first().expect("one run was seen");
    assert_eq!(run.prompt, "hello world");
    assert!(!run.tool_filter.as_ref().expect("a filter").permits("read"));
    assert!(
        !run.skill_filter
            .as_ref()
            .expect("a filter")
            .permits("any-skill")
    );
    assert!(run.mcp.is_empty());
    assert_eq!(run.persona, jinn_remote_msg::EMPTY_PERSONA_NAME);
    assert!(run.skips_environment_discovery);
    assert!(run.is_bare_system_prompt);
    // The script ran with no `JINN_SESSION_ID` in its environment, so this
    // is the no-caller case: automated, with nothing to parent to.
    assert_eq!(run.origin, jinn_session_msg::SessionOrigin::Automated);
    assert_eq!(run.parent_session, None);
    assert_eq!(
        run.cwd.as_path(),
        std::env::current_dir().expect("cwd").as_path()
    );
}

// ---------------------------------------------------------------------------
// POST /decide through the real Lua runtime
// ---------------------------------------------------------------------------

/// The decision model the decide fixture's registry knows — the expanded
/// id, built from the provider name and the model listed under it.
const DECISION_MODEL: &str = "openrouter/typesafe/jev-1.14";
/// The env var the decide fixture's OpenRouter entry reads its key from.
const DECISION_KEY_ENV: &str = "TEST_OPENROUTER_KEY";

/// A booted router whose registry knows one OpenRouter provider at
/// `upstream`, with `DECISION_MODEL` picked in app state — the world
/// `<leader>sd` leaves behind.
struct DecideServer {
    port: u16,
    /// The instance's state, so a test can seed a caller session and read
    /// it back after a script ran against the real route.
    state: State,
    _harness: TestHarness,
    _serve: tokio::task::JoinHandle<()>,
}

impl DecideServer {
    /// [`Self::boot`] with `DECISION_MODEL` picked; `upstream` is the
    /// mockito host the OpenRouter wire is pointed at.
    async fn boot(upstream: &str) -> Self {
        Self::boot_with_pick(upstream, Some(DECISION_MODEL)).await
    }

    /// [`Self::boot`] with `pick` as the picked decision model, or none.
    async fn boot_with_pick(upstream: &str, pick: Option<&str>) -> Self {
        let harness = TestHarness::new().await;
        let state = State::new(AppState::default());
        state.with_frontend_app_state(|ops| {
            ops.set(AppStateFile {
                decision_model: pick.map(str::to_owned),
                ..AppStateFile::default()
            });
        });
        let mut services = Services::new_fake_with_bus(harness.bus()).await;
        services.trouper_system = harness.system().clone();
        services.provider_registry = ProviderRegistryService::new(
            ProviderRegistry::from_config(ProvidersConfig {
                providers: [(
                    "openrouter".to_owned(),
                    ProviderEntry {
                        backend: "openrouter".to_owned(),
                        models: vec!["typesafe/jev-1.14".to_owned()],
                        base_url: Some(format!("{upstream}/api/v1/")),
                        api_key_env: Some(DECISION_KEY_ENV.to_owned()),
                        account: None,
                        requires_key: true,
                        extra_body: None,
                        context_length: None,
                        model_info: Vec::new(),
                    },
                )]
                .into_iter()
                .collect(),
                aliases: Vec::new(),
                default_provider: None,
                endpoint_defaults: Vec::new(),
            })
            .expect("registry builds"),
        );
        services
            .api_keys
            .insert(DECISION_KEY_ENV.to_owned(), "test-key".to_owned());
        let personas = {
            let slices = Slices::new();
            slices
                .register::<Personas>(
                    personas_slot(),
                    Personas::new(vec![jinn_slices::persona::Persona {
                        name: jinn_remote_msg::EMPTY_PERSONA_NAME.to_owned(),
                        description: String::new(),
                        body: String::new(),
                        handoff_prompt: "Generate a context compaction summary of this session."
                            .to_owned(),
                    }]),
                )
                .expect("slot is free")
        };
        // What `activate` does: mint the one production decision handle
        // and set it on `Services.decision`, so `/decide` and the `decide`
        // tool reach the wire through it in this harness as in production.
        let decision_http = reqwest::Client::new();
        {
            let handle = jinn_remote::decide::RemoteDecisionHandle::new(
                services.clone(),
                decision_http.clone(),
                state.clone(),
                harness.bus().clone(),
            );
            let _ = services.decision.set(handle);
        }
        let run = RunCtx::new(
            state.clone(),
            config_layer(""),
            services,
            personas,
            harness.bus(),
        )
        .with_settle_budget(Duration::from_millis(20));
        let shared = ServerShared::new(
            state.clone(),
            BusService::new_recording().0,
            4242,
            0,
            "test".to_owned(),
            run,
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("ephemeral bind");
        let port = listener.local_addr().expect("addr").port();
        let app = router(shared);
        let serve = tokio::spawn(async move {
            if let Err(e) = axum::serve(listener, app).await {
                tracing::warn!("test /decide server ended: {e}");
            }
        });
        Self {
            port,
            state,
            _harness: harness,
            _serve: serve,
        }
    }
}

#[rstest::rstest]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sample_decide_script_reads_the_answer_from_the_picked_model() {
    // Given a mock OpenRouter decisions endpoint that answers the question
    // — and accepts only the model's BARE slug, never jinn's prefixed
    // registry id — and a booted instance with the decision model picked.
    let mut upstream = mockito::Server::new_async().await;
    let mock = upstream
        .mock("POST", "/api/alpha/decisions")
        .match_body(mockito::Matcher::JsonString(
            r#"{"model":"typesafe/jev-1.14","state":"My checkout page shows a blank screen after I click Pay.","questions":{"is_bug":{"type":"noul","instructions":"Is the customer reporting a software defect?"}}}"#
                .to_owned(),
        ))
        .with_status(200)
        .with_body(r#"{"answers":{"is_bug":{"type":"noul","noul":0.96}},"model":"typesafe/jev-1.14"}"#)
        .create_async()
        .await;
    let server = DecideServer::boot(upstream.url().as_str()).await;
    let dir = jinn_testutil::tempdir();
    let result_file = dir.path.as_path().join("result.txt");
    let error_file = dir.path.as_path().join("error.txt");

    // When the sample script runs against it, naming no model.
    let outcome = run_sample_on_port(
        "decide.lua",
        vec![
            server.port.to_string(),
            result_file.display().to_string(),
            error_file.display().to_string(),
        ],
        server.port,
    )
    .await;

    // Then the script read the answer and the model, and the upstream saw
    // exactly the request the contract names.
    let error_text = std::fs::read_to_string(&error_file).unwrap_or_default();
    assert_eq!(
        outcome.status,
        jinn_lua::ExitStatus(0),
        "script error: {error_text}"
    );
    assert_eq!(
        std::fs::read_to_string(&result_file).expect("result reads"),
        "noul=0.96 model=typesafe/jev-1.14"
    );
    mock.assert_async().await;
}

#[rstest::rstest]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sample_decide_script_raises_when_no_model_is_picked() {
    // Given a booted instance with no decision model picked, and a file
    // for the script's error line.
    let upstream = mockito::Server::new_async().await;
    let server = DecideServer::boot_with_pick(upstream.url().as_str(), None).await;
    let dir = jinn_testutil::tempdir();
    let result_file = dir.path.as_path().join("result.txt");
    let error_file = dir.path.as_path().join("error.txt");

    // When the sample script runs against it.
    let outcome = run_sample_on_port(
        "decide.lua",
        vec![
            server.port.to_string(),
            result_file.display().to_string(),
            error_file.display().to_string(),
        ],
        server.port,
    )
    .await;

    // Then the script exits non-zero and its error line carries the
    // server's help sentence naming the picker.
    assert_eq!(outcome.status, jinn_lua::ExitStatus(1));
    let written = std::fs::read_to_string(&error_file).expect("error file reads");
    assert!(written.contains("<leader>sd"), "got: {written}");
}

#[rstest::rstest]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sample_decide_script_reports_a_refused_question_without_raising() {
    // Given a mock decisions endpoint that refuses the question.
    let mut upstream = mockito::Server::new_async().await;
    upstream
        .mock("POST", "/api/alpha/decisions")
        .with_status(200)
        .with_body(r#"{"answers":{"is_bug":{"type":"refusal"}},"model":"typesafe/jev-1.14"}"#)
        .create_async()
        .await;
    let server = DecideServer::boot(upstream.url().as_str()).await;
    let dir = jinn_testutil::tempdir();
    let result_file = dir.path.as_path().join("result.txt");
    let error_file = dir.path.as_path().join("error.txt");

    // When the sample script runs against it.
    let outcome = run_sample_on_port(
        "decide.lua",
        vec![
            server.port.to_string(),
            result_file.display().to_string(),
            error_file.display().to_string(),
        ],
        server.port,
    )
    .await;

    // Then the script exits zero and reports the refusal.
    let error_text = std::fs::read_to_string(&error_file).unwrap_or_default();
    assert_eq!(
        outcome.status,
        jinn_lua::ExitStatus(0),
        "script error: {error_text}"
    );
    assert_eq!(
        std::fs::read_to_string(&result_file).expect("result reads"),
        "refused"
    );
}

/// Runs a sample script as the `lua` tool would: with `JINN_SESSION_ID`
/// set to `session`, so every request it makes rides `X-Jinn-Session`.
async fn run_sample_as_session(
    script: &str,
    args: Vec<String>,
    port: u16,
    session: &jinn_core_types::SessionId,
) -> jinn_lua::commands::CommandOutcome {
    let script = sample_script(script);
    let session = session.to_string();
    tokio::task::spawn_blocking(move || {
        let _guard = SAMPLE_ENV_LOCK.lock();
        // SAFETY: the guard serialises every writer of these names in this
        // test binary; same argument as `run_sample_with_env`.
        unsafe { std::env::set_var(jinn_lua::caps::PORT_ENV_VAR, port.to_string()) };
        // SAFETY: still under the guard, so no concurrent reader races it.
        unsafe { std::env::set_var(jinn_lua::caps::SESSION_ID_ENV_VAR, session) };
        let outcome = jinn_lua::commands::run(
            &jinn_lua::RunMode::Script(script),
            args,
            jinn_lua::Timeout::Secs(60),
        )
        .expect("script runs");
        // SAFETY: still under the guard: leave the process as the other
        // tests expect it.
        unsafe { std::env::remove_var(jinn_lua::caps::SESSION_ID_ENV_VAR) };
        // SAFETY: still under the guard, same restoration.
        unsafe { std::env::remove_var(jinn_lua::caps::PORT_ENV_VAR) };
        outcome
    })
    .await
    .expect("the script task joins")
}

#[rstest::rstest]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_script_run_as_a_session_leaves_that_sessions_transcript_untouched() {
    // Given a booted instance with the model picked, a caller session with a
    // real history, and a mock upstream answering the question.
    let mut upstream = mockito::Server::new_async().await;
    upstream
        .mock("POST", "/api/alpha/decisions")
        .with_status(200)
        .with_body(
            r#"{"answers":{"is_bug":{"type":"noul","noul":0.96}},"model":"typesafe/jev-1.14"}"#,
        )
        .create_async()
        .await;
    let server = DecideServer::boot(upstream.url().as_str()).await;
    let mut caller = jinn_session_state::ChatSessionState::new();
    caller.push_entry(ChatEntry::user("one"));
    caller.push_entry(ChatEntry::assistant("two"));
    let caller_id = caller.session_id().clone();
    let before: Vec<String> = caller.history().iter().map(|e| format!("{e:?}")).collect();
    server
        .state
        .with_session(|view| view.session.map().insert(caller));
    let dir = jinn_testutil::tempdir();

    // When the sample script runs as that session — the `lua` tool's
    // environment, `JINN_SESSION_ID` and all.
    let outcome = run_sample_as_session(
        "decide.lua",
        vec![
            server.port.to_string(),
            dir.path.as_path().join("result.txt").display().to_string(),
            dir.path.as_path().join("error.txt").display().to_string(),
        ],
        server.port,
        &caller_id,
    )
    .await;
    let error_text =
        std::fs::read_to_string(dir.path.as_path().join("error.txt")).unwrap_or_default();
    assert_eq!(
        outcome.status,
        jinn_lua::ExitStatus(0),
        "script error: {error_text}"
    );

    // Then the caller's transcript is byte-identical — a script's decision
    // is not the model's tool use, so nothing was written into its chat —
    // and the node still landed under it in the tree.
    let guard = server.state.read();
    let parent = guard.session.get(&caller_id).expect("the caller");
    let after: Vec<String> = parent.history().iter().map(|e| format!("{e:?}")).collect();
    assert_eq!(after, before);
    let nested = guard
        .session
        .iter()
        .filter(|(_, s)| s.parent_session() == &Some(caller_id.clone()))
        .count();
    assert_eq!(nested, 1, "one decision node under the caller");
}
