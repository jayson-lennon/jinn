//! `POST /run` tests: the session build, the dispatch order, the wait,
//! the reply, and the archive — through the test bus harness and the
//! recording bus.

#![allow(
    clippy::expect_used,
    reason = "test assertions need expect to state what went wrong"
)]

use std::collections::BTreeSet;
use std::time::Duration;

use jinn_app_state::AppState;
use jinn_chat_input_msg::EnqueueUserMessage;
use jinn_config::testutil::config_layer;
use jinn_core_types::AlloyStrategy;
use jinn_core_types::ChatEntryKind;
use jinn_core_types::FilterMode;
use jinn_core_types::ModelSelection;
use jinn_core_types::NameFilter;
use jinn_core_types::SessionId;
use jinn_inference_msg::CancelTurn;
use jinn_kernel::ChatEntry;
use jinn_kernel::Services;
use jinn_kernel::State;
use jinn_persona_msg::Personas;
use jinn_persona_msg::personas_slot;
use jinn_provider_config::EndpointDefault;
use jinn_provider_config::ProviderEntry;
use jinn_provider_config::ProviderRegistry;
use jinn_provider_config::ProviderRegistryService;
use jinn_provider_config::ProvidersConfig;
use jinn_remote_msg::RunOutcome;
use jinn_remote_msg::RunRequest;
use jinn_session_lifecycle_msg::SessionCreated;
use jinn_session_msg::TurnCompleted;
use jinn_session_msg::TurnOutcome;
use jinn_session_state::ChatSessionState;
use jinn_session_store_msg::ArchiveSession;
use jinn_slices::bus::BusService;
use jinn_slices::persona::Persona;
use jinn_slices::{Slices, TypedCell};
use jinn_testutil::bus_harness::Recorder;
use jinn_testutil::bus_harness::TestHarness;
use jinn_testutil::bus_harness::await_recorded;
use marked_path::MarkedPathAccess as _;
use marked_path::{Absolute, MarkedPathBuf};

use crate::run::Awaited;
use crate::run::RunCtx;
use crate::run::RunError;
use crate::run::await_turn;
use crate::run::build_session;
use crate::run::dispatch;
use crate::run::handle_run;

/// The model the fixture registry knows, as an expanded id.
const MODEL: &str = "testprov/testmodel";
const MODEL2: &str = "testprov/testmodel2";

/// A request with exactly a prompt and a model — the minimal request —
/// for the tests that vary one field.
fn base_request() -> RunRequest {
    RunRequest {
        prompt: "say hello".to_owned(),
        tools: None,
        skills: None,
        mcp: BTreeSet::new(),
        model: Some(MODEL.to_owned()),
        endpoint: None,
        persona: None,
        reasoning_effort: None,
        context_files: None,
        timeout_secs: None,
        cwd: None,
    }
}

/// A provider entry that needs no key, so the registry resolves it in a
/// test with no environment.
fn provider_entry() -> ProviderEntry {
    ProviderEntry {
        backend: "openai-compat".to_owned(),
        models: vec!["testmodel".to_owned(), "testmodel2".to_owned()],
        base_url: Some("http://localhost:11434/v1".to_owned()),
        api_key_env: None,
        account: None,
        requires_key: false,
        extra_body: None,
        context_length: None,
        model_info: Vec::new(),
    }
}

/// A services container whose registry knows `testprov/testmodel` and
/// seeds it to endpoint `anthropic`, over the harness's bus and system.
pub(crate) async fn services_over(harness: &TestHarness) -> Services {
    let mut services = Services::new_fake_with_bus(harness.bus()).await;
    // `new_fake_with_bus` keeps a private actor system of its own; the run
    // listener and the test's recorders must share one fabric, so the
    // harness's system is the one the services carry.
    services.trouper_system = harness.system().clone();
    with_test_registry(services)
}

/// Replaces the registry of a fake services container with one that
/// knows `testprov/testmodel` and seeds it to endpoint `anthropic`. The
/// fake's own registry is empty, and every run now has to name a model.
pub(crate) fn with_test_registry(mut services: Services) -> Services {
    let config = ProvidersConfig {
        providers: [("testprov".to_owned(), provider_entry())]
            .into_iter()
            .collect(),
        aliases: vec![],
        default_provider: None,
        endpoint_defaults: vec![EndpointDefault {
            model: MODEL.to_owned(),
            tag: "anthropic".to_owned(),
        }],
    };
    services.provider_registry = ProviderRegistryService::new(
        ProviderRegistry::from_config(config).expect("registry builds"),
    );
    services
}

/// A persona catalog holding the two the tests name: `reviewer`, and the
/// shipped `empty` one every request resolves to when it names none. Every
/// seeded persona carries a block — a blockless one is refused by
/// `resolve_persona`, which is a test of its own.
pub(crate) fn personas_cell() -> TypedCell<Personas> {
    let persona = |name: &str| Persona {
        name: name.to_owned(),
        description: String::new(),
        body: String::new(),
        handoff_prompt: "Generate a context compaction summary of this session.".to_owned(),
    };
    let slices = Slices::new();
    slices
        .register::<Personas>(
            personas_slot(),
            Personas::new(vec![
                persona("reviewer"),
                persona(jinn_remote_msg::EMPTY_PERSONA_NAME),
            ]),
        )
        .expect("slot is free")
}

/// The fixture: a real trouper bus, a services container over it, and a
/// run context over both.
struct Fixture {
    ctx: RunCtx,
    state: State,
    harness: TestHarness,
}

impl Fixture {
    async fn new(config: &str) -> Self {
        let harness = TestHarness::new().await;
        let state = State::new(AppState::default());
        let ctx = RunCtx::new(
            state.clone(),
            config_layer(config),
            services_over(&harness).await,
            personas_cell(),
            harness.bus(),
        )
        .with_settle_budget(Duration::from_millis(50));
        Self {
            ctx,
            state,
            harness,
        }
    }

    /// A recorder for `M` on the fixture's real trouper bus.
    async fn recorder<M>(&self) -> Recorder<M>
    where
        M: jinn_slices::route::BusMessage
            + trouper::schema::Schema
            + serde::Serialize
            + serde::de::DeserializeOwned
            + Clone
            + Send
            + Sync
            + trouper::envelope::PayloadValue,
    {
        self.harness.spawn_recorder::<M>().await
    }
}

/// A run context over a *recording* bus, for the one ordering assertion
/// a recorder per type cannot make — two recorders are two actors, and
/// delivery to two actors is unordered. The recording bus captures every
/// publish in one ordered list; nothing needs delivering because no
/// listener fires there.
struct RecordingFixture {
    ctx: RunCtx,
    audit: jinn_slices::bus::BusAudit,
}

impl RecordingFixture {
    async fn new() -> Self {
        let (bus, audit) = BusService::new_recording();
        let ctx = RunCtx::new(
            State::new(AppState::default()),
            config_layer(""),
            with_test_registry(Services::new_fake_with_bus(bus.clone()).await),
            personas_cell(),
            bus,
        )
        .with_settle_budget(Duration::from_millis(20));
        Self { ctx, audit }
    }
}

/// Inserts a session on `MODEL` and makes it active, so inheritance
/// tests have something a run must not pick up.
fn seed_active_session(state: &State) -> SessionId {
    seed_active_session_on(state, MODEL)
}

/// A session on `model`, made active; its id is returned.
fn seed_active_session_on(state: &State, model: &str) -> SessionId {
    let mut session = ChatSessionState::new();
    session.set_model(ModelSelection::Single(model.to_owned()));
    let id = session.session_id().clone();
    state.with_session(|view| {
        view.session.map().insert(session);
    });
    state.write().session.set_active(id.clone());
    id
}

/// The instance's seed model, set to `model`.
fn seed_last_model(state: &State, model: &str) {
    state.write().frontend.app_state.last_model = Some(ModelSelection::Single(model.to_owned()));
}

fn allow(names: &[&str]) -> NameFilter {
    NameFilter {
        mode: FilterMode::Allow,
        names: names.iter().map(|n| (*n).to_owned()).collect(),
    }
}

/// Pushes an entry onto the run's session and publishes its terminal
/// completion — the fake turn every "the turn ended" test runs.
async fn finish_turn(ctx: &RunCtx, state: &State, run_id: &SessionId, entry: ChatEntry) {
    state.with_session(|view| {
        view.session
            .map()
            .get_mut(run_id)
            .expect("run is in the map")
            .push_entry(entry);
    });
    ctx.bus
        .publish(TurnCompleted {
            session_id: run_id.clone(),
            outcome: TurnOutcome::Succeeded,
            turn: jinn_core_types::turn_identity::TurnToken::default(),
        })
        .await;
}

// ---------------------------------------------------------------------------
// Session build
// ---------------------------------------------------------------------------

#[rstest::rstest]
#[tokio::test]
async fn run_with_prompt_and_model_only_enables_nothing_from_the_config() {
    // Given a config denying bash, denying one skill, and auto-enabling alpha —
    // the instance's defaults, which a run must not pick up.
    let fixture = Fixture::new(
        "[tools.tool_filter]\nmode = \"deny\"\nnames = [\"bash\"]\n\
         [skills.skill_filter]\nmode = \"deny\"\nnames = [\"bad-skill\"]\n\
         [mcp.alpha]\nauto_enable = true\nurl = \"http://localhost:1\"\n",
    )
    .await;

    // When building a session from a prompt-and-model-only request.
    let run = build_session(&fixture.ctx, &base_request(), None)
        .await
        .expect("builds");

    // Then no tool and no skill is enabled and no MCP server is — not the
    // configured filter, not the auto-enabled set.
    assert!(!run.session.is_tool_enabled("read"));
    assert!(!run.session.is_tool_enabled("bash"));
    assert!(!run.session.is_skill_enabled("good-skill"));
    assert!(run.session.enabled_mcp_servers().is_empty());
}

#[rstest::rstest]
#[tokio::test]
async fn run_with_prompt_and_model_only_carries_the_empty_persona() {
    // Given no persona named in the request.
    let fixture = Fixture::new("").await;

    // When building the session.
    let run = build_session(&fixture.ctx, &base_request(), None)
        .await
        .expect("builds");

    // Then the session's persona is the shipped empty one.
    assert_eq!(
        run.session.persona_name(),
        jinn_remote_msg::EMPTY_PERSONA_NAME
    );
}

#[rstest::rstest]
#[tokio::test]
async fn run_with_prompt_and_model_only_skips_environment_discovery() {
    // Given neither discovery knob set.
    let fixture = Fixture::new("").await;

    // When building the session.
    let run = build_session(&fixture.ctx, &base_request(), None)
        .await
        .expect("builds");

    // Then the session opts out: no `_static.md`, no context files.
    assert!(run.session.skips_environment_discovery());
}

#[rstest::rstest]
#[tokio::test]
async fn run_with_prompt_and_model_only_assembles_a_bare_system_prompt() {
    // Given a bare request.
    let fixture = Fixture::new("").await;

    // When building the session.
    let run = build_session(&fixture.ctx, &base_request(), None)
        .await
        .expect("builds");

    // Then the session omits the harness tail lines, so a bare run
    // assembles an empty system prompt.
    assert!(run.session.is_bare_system_prompt());
}

#[rstest::rstest]
#[tokio::test]
async fn run_is_automated_with_no_parent_when_no_session_called() {
    // Given a bare request with no calling session — the header was absent.
    let fixture = Fixture::new("").await;

    // When building the session.
    let run = build_session(&fixture.ctx, &base_request(), None)
        .await
        .expect("builds");

    // Then the kind names what made it, and there is no parent to point at.
    assert_eq!(
        run.session.origin(),
        jinn_session_msg::SessionOrigin::Automated
    );
    assert_eq!(run.session.parent_session(), &None);
}

#[rstest::rstest]
#[tokio::test]
async fn run_parents_to_the_calling_session() {
    // Given a request whose `X-Jinn-Session` named a session.
    let fixture = Fixture::new("").await;
    let caller = jinn_core_types::SessionId::new();

    // When building the session.
    let run = build_session(&fixture.ctx, &base_request(), Some(caller.clone()))
        .await
        .expect("builds");

    // Then that session is the parent, and the kind is unchanged.
    assert_eq!(run.session.parent_session(), &Some(caller));
    assert_eq!(
        run.session.origin(),
        jinn_session_msg::SessionOrigin::Automated
    );
}

#[rstest::rstest]
#[tokio::test]
async fn run_with_either_discovery_knob_opts_back_in() {
    // Given only the context-files knob on.
    let fixture = Fixture::new("").await;
    let mut request = base_request();
    request.context_files = Some(true);

    // When building the session.
    let run = build_session(&fixture.ctx, &request, None)
        .await
        .expect("builds");

    // Then the session discovers — one knob is enough, since the two
    // share a session flag and the prompt omits the other's content anyway.
    assert!(!run.session.skips_environment_discovery());
}

#[rstest::rstest]
#[tokio::test]
async fn run_cwd_falls_back_to_the_process_cwd_with_no_caller() {
    // Given an active session whose cwd is somewhere specific, and a
    // request that names neither a cwd nor a parent.
    let fixture = Fixture::new("").await;
    let elsewhere = jinn_testutil::volume_root()
        .join_all(["jinn-run-cwd-elsewhere"])
        .expect("bare names join onto the volume root");
    fixture
        .state
        .write()
        .active_session_mut()
        .set_cwd(elsewhere.clone());

    // When building the session.
    let run = build_session(&fixture.ctx, &base_request(), None)
        .await
        .expect("builds");

    // Then the run's cwd is the instance's own — not the active
    // session's, which is not its parent.
    assert_ne!(run.session.cwd(), &elsewhere);
    assert_eq!(
        run.session.cwd().as_path(),
        std::env::current_dir().expect("cwd").as_path()
    );
}

/// A tempdir as a marked absolute path, for a parent's cwd.
fn temp_cwd() -> (jinn_testutil::temp::JinnTempDir, MarkedPathBuf<Absolute>) {
    let dir = jinn_testutil::tempdir();
    let path = MarkedPathBuf::<Absolute>::new(dir.path.as_path().to_path_buf())
        .expect("temp dir is absolute");
    (dir, path)
}

#[rstest::rstest]
#[tokio::test]
async fn run_cwd_knob_wins_over_the_parent() {
    // Given a parent session rooted in one directory, and a request
    // whose cwd knob names another.
    let fixture = Fixture::new("").await;
    let (_parent_dir, parent_cwd) = temp_cwd();
    let parent = SessionId::new();
    fixture
        .state
        .write()
        .session_mut_or_create(&parent)
        .set_cwd(parent_cwd.clone());
    let (knob_dir, knob) = temp_cwd();
    let mut request = base_request();
    request.cwd = Some(knob.as_path().to_string_lossy().into_owned());

    // When building the session with that parent.
    let run = build_session(&fixture.ctx, &request, Some(parent))
        .await
        .expect("builds");

    // Then the run is rooted where the knob says, not where the parent is.
    assert_eq!(run.session.cwd(), &knob);
    drop(knob_dir);
}

#[rstest::rstest]
#[tokio::test]
async fn run_cwd_defaults_to_the_parent_session_when_no_knob() {
    // Given a parent session rooted in a specific directory.
    let fixture = Fixture::new("").await;
    let (_dir, parent_cwd) = temp_cwd();
    let parent = SessionId::new();
    fixture
        .state
        .write()
        .session_mut_or_create(&parent)
        .set_cwd(parent_cwd.clone());

    // When building the session for that parent with no cwd knob.
    let run = build_session(&fixture.ctx, &base_request(), Some(parent))
        .await
        .expect("builds");

    // Then the run is rooted in the parent's cwd.
    assert_eq!(run.session.cwd(), &parent_cwd);
}

#[rstest::rstest]
#[tokio::test]
async fn run_rejects_a_relative_cwd() {
    // Given a request whose cwd knob is relative.
    let fixture = Fixture::new("").await;
    let mut request = base_request();
    request.cwd = Some("relative/path".to_owned());

    // When building the session.
    let error = build_session(&fixture.ctx, &request, None).await.err();

    // Then the 400 names the absolute-path rule.
    assert!(
        matches!(error, Some(RunError::BadCwd { ref reason, .. }) if reason.contains("absolute")),
        "got: {error:?}"
    );
}

#[rstest::rstest]
#[tokio::test]
async fn run_rejects_a_cwd_that_is_a_file() {
    // Given a cwd knob naming an existing file rather than a directory.
    let fixture = Fixture::new("").await;
    let dir = jinn_testutil::tempdir();
    let file = dir.path.as_path().join("note.txt");
    std::fs::write(&file, b"note").expect("file writes");
    let mut request = base_request();
    request.cwd = Some(file.to_string_lossy().into_owned());

    // When building the session.
    let error = build_session(&fixture.ctx, &request, None).await.err();

    // Then the 400 names the path as not a directory.
    assert!(
        matches!(error, Some(RunError::BadCwd { ref path, ref reason, .. }) if reason == "no such directory" && path.contains("note.txt")),
        "got: {error:?}"
    );
}

#[rstest::rstest]
#[tokio::test]
async fn run_rejects_a_missing_cwd() {
    // Given a cwd knob naming a directory that does not exist.
    let fixture = Fixture::new("").await;
    let mut request = base_request();
    // A path nothing ever creates: the volume root plus a name no test
    // writes, so no directory is made or removed to prove absence.
    let missing = jinn_testutil::volume_root()
        .join_all(["jinn-run-cwd-does-not-exist"])
        .expect("bare names join onto the volume root");
    request.cwd = Some(missing.to_string_lossy().into_owned());

    // When building the session.
    let error = build_session(&fixture.ctx, &request, None).await.err();

    // Then the 400 names the path.
    assert!(
        matches!(error, Some(RunError::BadCwd { ref path, ref reason, .. }) if reason == "no such directory" && path.contains("jinn-run-cwd-does-not-exist")),
        "got: {error:?}"
    );
}

#[rstest::rstest]
#[tokio::test]
async fn run_uses_the_parents_cwd_as_is_when_its_directory_is_gone() {
    // Given a parent session whose cwd existed when it was set, and has
    // since been deleted.
    let fixture = Fixture::new("").await;
    let (dir, parent_cwd) = temp_cwd();
    let parent = SessionId::new();
    fixture
        .state
        .write()
        .session_mut_or_create(&parent)
        .set_cwd(parent_cwd.clone());
    let raw = dir.path.as_path().to_path_buf();
    drop(dir);
    assert!(!raw.is_dir(), "precondition: the directory is gone");

    // When building the session for that parent with no cwd knob.
    let run = build_session(&fixture.ctx, &base_request(), Some(parent))
        .await
        .expect("no error");

    // Then the run is rooted in the parent's cwd anyway — read at call
    // time, trusted as-is, never re-validated.
    assert_eq!(run.session.cwd(), &parent_cwd);
}

#[rstest::rstest]
#[tokio::test]
async fn run_treats_an_unknown_parent_as_no_parent() {
    // Given a parent id that names no loaded session — a hand-set header.
    let fixture = Fixture::new("").await;
    let stranger = SessionId::new();

    // When building the session for it with no cwd knob.
    let run = build_session(&fixture.ctx, &base_request(), Some(stranger))
        .await
        .expect("no panic, no error");

    // Then the run falls back to the instance's own cwd.
    assert_eq!(
        run.session.cwd().as_path(),
        std::env::current_dir().expect("cwd").as_path()
    );
}

#[rstest::rstest]
#[tokio::test]
async fn run_with_allow_filter_withholds_unlisted_tools() {
    // Given a request allowing only read and grep.
    let fixture = Fixture::new("").await;
    let mut request = base_request();
    request.tools = Some(allow(&["read", "grep"]));

    // When building the session.
    let run = build_session(&fixture.ctx, &request, None)
        .await
        .expect("builds");

    // Then read and grep are permitted and bash is withheld.
    assert!(run.session.is_tool_enabled("read"));
    assert!(run.session.is_tool_enabled("grep"));
    assert!(!run.session.is_tool_enabled("bash"));
}

#[rstest::rstest]
#[tokio::test]
async fn run_always_withholds_bot_and_spawn_tools() {
    // Given a request allowing the four session-tree tools by name alongside read.
    let fixture = Fixture::new("").await;
    let mut request = base_request();
    request.tools = Some(allow(&[
        "conclude",
        "notify_parent",
        "spawn_subagent",
        "load_bot",
        "read",
    ]));

    // When building the session.
    let run = build_session(&fixture.ctx, &request, None)
        .await
        .expect("builds");

    // Then the four are withheld and read survives.
    assert!(!run.session.is_tool_enabled("conclude"));
    assert!(!run.session.is_tool_enabled("notify_parent"));
    assert!(!run.session.is_tool_enabled("spawn_subagent"));
    assert!(!run.session.is_tool_enabled("load_bot"));
    assert!(run.session.is_tool_enabled("read"));
}

#[rstest::rstest]
#[tokio::test]
async fn run_with_mcp_names_enables_those_servers() {
    // Given a config with two servers, neither auto-enabled.
    let fixture = Fixture::new(
        "[mcp.alpha]\nurl = \"http://localhost:1\"\n[mcp.beta]\nurl = \"http://localhost:2\"\n",
    )
    .await;
    let mut request = base_request();
    request.mcp = ["beta".to_owned()].into_iter().collect();

    // When building the session.
    let run = build_session(&fixture.ctx, &request, None)
        .await
        .expect("builds");

    // Then exactly the named server is enabled.
    assert_eq!(
        run.session.enabled_mcp_servers(),
        &["beta".to_owned()].into_iter().collect()
    );
}

#[rstest::rstest]
#[tokio::test]
async fn run_rejects_unknown_mcp_name() {
    // Given a config with no server named nope.
    let fixture = Fixture::new("[mcp.alpha]\nurl = \"http://localhost:1\"\n").await;
    let mut request = base_request();
    request.mcp = ["nope".to_owned()].into_iter().collect();

    // When building the session.
    let result = build_session(&fixture.ctx, &request, None).await;

    // Then the refusal names the server.
    assert!(matches!(result, Err(RunError::UnknownMcp(name)) if name == "nope"));
}

#[rstest::rstest]
#[tokio::test]
async fn run_rejects_unknown_model() {
    // Given a request naming a model the registry does not know.
    let fixture = Fixture::new("").await;
    let mut request = base_request();
    request.model = Some("nope/nope".to_owned());

    // When building the session.
    let result = build_session(&fixture.ctx, &request, None).await;

    // Then the refusal names the model.
    assert!(matches!(result, Err(RunError::UnknownModel(m)) if m == "nope/nope"));
}

#[rstest::rstest]
#[tokio::test]
async fn run_rejects_unknown_persona() {
    // Given a catalog holding only `reviewer`.
    let fixture = Fixture::new("").await;
    let mut request = base_request();
    request.persona = Some("ghost".to_owned());

    // When building the session.
    let result = build_session(&fixture.ctx, &request, None).await;

    // Then the refusal names the persona.
    assert!(matches!(result, Err(RunError::UnknownPersona(p)) if p == "ghost"));
}

#[rstest::rstest]
#[tokio::test]
async fn run_rejects_a_persona_without_a_compaction_block() {
    // Given a catalog whose `reviewer` carries no `<compaction>` block.
    let fixture = Fixture::new("").await;
    fixture.ctx.personas.update(|personas| {
        personas.replace_entries(vec![Persona {
            name: "reviewer".to_owned(),
            description: String::new(),
            body: "Review the diff.".to_owned(),
            handoff_prompt: String::new(),
        }]);
    });
    let mut request = base_request();
    request.persona = Some("reviewer".to_owned());

    // When building the session.
    let result = build_session(&fixture.ctx, &request, None).await;

    // Then the refusal names the persona and maps to a client error.
    assert!(matches!(result, Err(RunError::PersonaWithoutCompactionBlock(p)) if p == "reviewer"));
    assert_eq!(
        RunError::PersonaWithoutCompactionBlock("reviewer".to_owned()).status(),
        400
    );
}

#[rstest::rstest]
#[tokio::test]
async fn run_rejects_empty_prompt() {
    // Given a request whose prompt is whitespace.
    let fixture = Fixture::new("").await;
    let mut request = base_request();
    request.prompt = "   ".to_owned();

    // When building the session.
    let result = build_session(&fixture.ctx, &request, None).await;

    // Then the refusal is the empty-prompt one.
    assert!(matches!(result, Err(RunError::EmptyPrompt)));
}

/// A context whose endpoint lister answers `tags` for any model, in
/// place of the provider's live list.
async fn fixture_listing(tags: &'static [&'static str]) -> Fixture {
    let mut fixture = Fixture::new("").await;
    fixture.ctx.endpoint_lister = Some(std::sync::Arc::new(move |_| {
        Ok(tags.iter().map(|tag| (*tag).to_owned()).collect::<Vec<_>>())
    }));
    fixture
}

#[rstest::rstest]
#[tokio::test]
async fn run_endpoint_knob_routes_through_the_named_tag() {
    // Given a model whose endpoints include the tag the request names.
    let fixture = fixture_listing(&["gmicloud/fp8", "pearl/flex"]).await;
    let mut request = base_request();
    request.model = Some(MODEL.to_owned());
    request.endpoint = Some("pearl/flex".to_owned());

    // When building the session.
    let run = build_session(&fixture.ctx, &request, None)
        .await
        .expect("builds");

    // Then the session carries the tag as its route — not the seed.
    assert_eq!(run.session.endpoint_override(), Some("pearl/flex"));
}

#[rstest::rstest]
#[tokio::test]
async fn run_without_the_endpoint_knob_leaves_the_pin_in_charge() {
    // Given a model with endpoints, and a request that names none.
    let fixture = fixture_listing(&["gmicloud/fp8"]).await;
    let mut request = base_request();
    request.model = Some(MODEL.to_owned());

    // When building the session.
    let run = build_session(&fixture.ctx, &request, None)
        .await
        .expect("builds");

    // Then the session carries no override, so the model's seed decides.
    assert_eq!(run.session.endpoint_override(), None);
}

#[rstest::rstest]
#[tokio::test]
async fn run_rejects_a_tag_not_among_the_models_endpoints() {
    // Given a model with two endpoints, and a request naming a third.
    let fixture = fixture_listing(&["gmicloud/fp8", "pearl/flex"]).await;
    let mut request = base_request();
    request.model = Some(MODEL.to_owned());
    request.endpoint = Some("azure/flex".to_owned());

    // When building the session.
    let error = build_session(&fixture.ctx, &request, None).await.err();

    // Then the 400 names the tag and lists the known ones.
    assert!(
        matches!(error, Some(RunError::UnknownEndpoint { ref tag, ref known, .. })
            if tag == "azure/flex" && known.as_slice() == ["gmicloud/fp8", "pearl/flex"]),
        "got: {error:?}"
    );
}

#[rstest::rstest]
#[tokio::test]
async fn run_rejects_the_endpoint_knob_on_a_provider_without_endpoints() {
    // Given the fixture's model — not OpenRouter, so no routing tags —
    // and a request that names an endpoint anyway. No lister is injected:
    // the real path answers an empty list for this provider.
    let fixture = Fixture::new("").await;
    let mut request = base_request();
    request.model = Some(MODEL.to_owned());
    request.endpoint = Some("anywhere".to_owned());

    // When building the session.
    let result = build_session(&fixture.ctx, &request, None).await;

    // Then the 400 says the provider has no endpoints, rather than
    // ignoring the knob.
    assert!(matches!(result, Err(RunError::NoEndpoints { ref model }) if model == MODEL));
}

#[rstest::rstest]
#[tokio::test]
async fn run_rejects_the_endpoint_knob_when_the_list_cannot_be_read() {
    // Given a context whose endpoint lookup fails, and a request naming
    // an endpoint. A failed lookup must never fall back to the seed.
    let mut fixture = Fixture::new("").await;
    fixture.ctx.endpoint_lister = Some(std::sync::Arc::new(|_| {
        Err("openrouter: connection refused".to_owned())
    }));
    let mut request = base_request();
    request.model = Some(MODEL.to_owned());
    request.endpoint = Some("gmicloud/fp8".to_owned());

    // When building the session.
    let error = build_session(&fixture.ctx, &request, None).await.err();

    // Then the 400 names the source, and is not an unknown-endpoint 400.
    assert!(
        matches!(error, Some(RunError::EndpointLookup { ref why, .. }) if why.contains("connection refused")),
        "got: {error:?}"
    );
}

#[rstest::rstest]
#[tokio::test]
async fn run_rejects_a_request_whose_model_is_an_empty_string() {
    // Given a request whose model is present but blank.
    let fixture = Fixture::new("").await;
    let mut request = base_request();
    request.model = Some(String::new());

    // When building the session.
    let result = build_session(&fixture.ctx, &request, None).await;

    // Then the refusal names the blank, and nothing is inherited in its place.
    assert!(matches!(result, Err(RunError::EmptyModel)));
}

#[rstest::rstest]
#[tokio::test]
async fn run_without_a_model_uses_the_calling_sessions_model() {
    // Given a caller session on MODEL2 and a request naming no model.
    let fixture = Fixture::new("").await;
    let caller = seed_active_session_on(&fixture.state, MODEL2);
    let mut request = base_request();
    request.model = None;

    // When building the session for that caller.
    let built = build_session(&fixture.ctx, &request, Some(caller))
        .await
        .expect("the caller's model resolves");

    // Then the run's model is the caller's.
    assert_eq!(
        built.session.profile().model,
        ModelSelection::Single(MODEL2.to_owned())
    );
}

#[rstest::rstest]
#[tokio::test]
async fn run_without_a_model_uses_one_member_of_the_calling_sessions_alloy() {
    // Given a caller session running an alloy whose next model is MODEL.
    let fixture = Fixture::new("").await;
    let alloy = ModelSelection::Alloy {
        models: vec![MODEL.to_owned(), MODEL2.to_owned()],
        strategy: AlloyStrategy::RoundRobin { index: 0 },
    };
    let caller = seed_active_session_on(&fixture.state, MODEL);
    fixture.state.with_session(|view| {
        view.session
            .map()
            .get_mut(&caller)
            .expect("the caller")
            .set_model(alloy);
    });
    let mut request = base_request();
    request.model = None;

    // When building the session for that caller.
    let built = build_session(&fixture.ctx, &request, Some(caller))
        .await
        .expect("the alloy's next member resolves");

    // Then the run is a single model — the member the caller would use next.
    assert_eq!(
        built.session.profile().model,
        ModelSelection::Single(MODEL.to_owned())
    );
}

#[rstest::rstest]
#[tokio::test]
async fn run_without_a_model_or_caller_uses_the_seed_model() {
    // Given a seeded model, and a request with no model and no caller.
    let fixture = Fixture::new("").await;
    seed_last_model(&fixture.state, MODEL);
    let mut request = base_request();
    request.model = None;

    // When building the session.
    let built = build_session(&fixture.ctx, &request, None)
        .await
        .expect("the seed resolves");

    // Then the run's model is the seed.
    assert_eq!(
        built.session.profile().model,
        ModelSelection::Single(MODEL.to_owned())
    );
}

#[rstest::rstest]
#[tokio::test]
async fn run_with_no_model_anywhere_is_refused_naming_the_ladder() {
    // Given no caller, no seed, and a request naming no model.
    let fixture = Fixture::new("").await;
    let mut request = base_request();
    request.model = None;

    // When building the session.
    let result = build_session(&fixture.ctx, &request, None).await;

    // Then the refusal is NoModel — never a silent run on something else.
    assert!(matches!(result, Err(RunError::NoModel)));
}

#[rstest::rstest]
#[tokio::test]
async fn run_without_an_endpoint_takes_the_calling_sessions_route() {
    // Given a caller routed through its own endpoint, and a request naming none.
    let fixture = Fixture::new("").await;
    let caller = seed_active_session_on(&fixture.state, MODEL);
    fixture.state.with_session(|view| {
        view.session
            .map()
            .get_mut(&caller)
            .expect("the caller")
            .set_endpoint_override(Some("anthropic".to_owned()));
    });
    let mut request = base_request();
    request.endpoint = None;

    // When building the session for that caller.
    let built = build_session(&fixture.ctx, &request, Some(caller))
        .await
        .expect("the caller's route resolves");

    // Then the run is routed through the caller's endpoint.
    assert_eq!(built.session.endpoint_override(), Some("anthropic"));
}

#[rstest::rstest]
#[tokio::test]
async fn run_naming_another_model_takes_no_route_from_the_calling_session() {
    // Given a caller routed through its own endpoint, and a request naming
    // a different model.
    let fixture = Fixture::new("").await;
    let caller = seed_active_session_on(&fixture.state, MODEL);
    fixture.state.with_session(|view| {
        view.session
            .map()
            .get_mut(&caller)
            .expect("the caller")
            .set_endpoint_override(Some("anthropic".to_owned()));
    });
    let mut request = base_request();
    request.model = Some(MODEL2.to_owned());
    request.endpoint = None;

    // When building the session for that caller.
    let built = build_session(&fixture.ctx, &request, Some(caller))
        .await
        .expect("the run builds");

    // Then the run carries no route: the caller's was chosen for another model.
    assert_eq!(built.session.endpoint_override(), None);
}

// ---------------------------------------------------------------------------
// Dispatch
// ---------------------------------------------------------------------------

#[rstest::rstest]
#[tokio::test]
async fn run_inserts_session_without_setting_active() {
    // Given an active session and a built run.
    let fixture = Fixture::new("").await;
    let active = seed_active_session(&fixture.state);
    let run = build_session(&fixture.ctx, &base_request(), None)
        .await
        .expect("builds");
    let run_id = run.session.session_id().clone();

    // When dispatching.
    let _ = dispatch(&fixture.ctx, run).await;

    // Then the run's session is in the map and the active pointer did not move.
    assert!(fixture.state.read().session.contains(&run_id));
    assert_eq!(fixture.state.read().session.active_session_id(), &active);
}

#[rstest::rstest]
#[tokio::test]
async fn run_publishes_session_created_before_dispatch() {
    // Given a built run over a recording bus.
    let fixture = RecordingFixture::new().await;
    let run = build_session(&fixture.ctx, &base_request(), None)
        .await
        .expect("builds");

    // When dispatching.
    let _ = dispatch(&fixture.ctx, run).await;

    // Then SessionCreated precedes the first EnqueueUserMessage in the one
    // ordered capture a recording bus gives.
    let names = fixture.audit.names();
    let created = names
        .iter()
        .position(|n| n == "SessionCreated")
        .expect("created");
    let enqueued = names
        .iter()
        .position(|n| n == "EnqueueUserMessage")
        .expect("enqueued");
    assert!(created < enqueued, "{names:?}");
}

// ---------------------------------------------------------------------------
// Wait and reply
// ---------------------------------------------------------------------------

#[rstest::rstest]
#[tokio::test]
async fn run_answers_with_last_assistant_text_on_success() {
    // Given a dispatched run whose turn completes with an assistant entry.
    let fixture = Fixture::new("").await;
    let run = build_session(&fixture.ctx, &base_request(), None)
        .await
        .expect("builds");
    let run_id = run.session.session_id().clone();
    let (_, receiver) = dispatch(&fixture.ctx, run).await;
    finish_turn(
        &fixture.ctx,
        &fixture.state,
        &run_id,
        ChatEntry::assistant("the reply"),
    )
    .await;

    // When awaiting the turn.
    let awaited = await_turn(&fixture.ctx, &run_id, receiver, Duration::from_secs(5)).await;

    // Then the outcome is the turn's.
    assert!(matches!(
        awaited,
        Awaited::Completed(TurnOutcome::Succeeded)
    ));
}

#[rstest::rstest]
#[tokio::test]
async fn run_timeout_publishes_a_cancel() {
    // Given a dispatched run whose turn never completes, with a recorder on the cancel.
    let fixture = Fixture::new("").await;
    let cancels = fixture.recorder::<CancelTurn>().await;
    let run = build_session(&fixture.ctx, &base_request(), None)
        .await
        .expect("builds");
    let (run_id, receiver) = dispatch(&fixture.ctx, run).await;

    // When awaiting past a short deadline.
    let awaited = await_turn(&fixture.ctx, &run_id, receiver, Duration::from_millis(50)).await;

    // Then the wait timed out and a cancel naming the run was published.
    assert!(matches!(awaited, Awaited::TimedOut));
    let published = await_recorded(&cancels, 1, Duration::from_secs(5)).await;
    assert_eq!(
        published
            .first()
            .expect("the recorder holds the cancel")
            .session_id,
        run_id
    );
}

#[rstest::rstest]
#[tokio::test]
async fn handle_run_archives_the_session_after_answering() {
    // Given a run whose turn completes as soon as the prompt lands.
    let fixture = Fixture::new("").await;
    let enqueued = fixture.recorder::<EnqueueUserMessage>().await;
    let archives = fixture.recorder::<ArchiveSession>().await;
    let ctx = fixture.ctx.clone();
    let state = fixture.state.clone();
    let fake_turn = tokio::spawn(async move {
        let msgs = await_recorded(&enqueued, 1, Duration::from_secs(10)).await;
        let run_id = msgs
            .first()
            .expect("the recorder holds the enqueued prompt")
            .session_id
            .clone();
        finish_turn(&ctx, &state, &run_id, ChatEntry::assistant("done")).await;
    });

    // When handling the run.
    let reply = handle_run(&fixture.ctx, &base_request(), None)
        .await
        .expect("runs");
    fake_turn.await.expect("fake turn ran");

    // Then the reply is the assistant text and the archive names the run.
    assert_eq!(reply.response.text, "done");
    assert_eq!(reply.response.outcome, RunOutcome::Succeeded);
    assert!(!reply.timed_out);
    let published = await_recorded(&archives, 1, Duration::from_secs(5)).await;
    assert_eq!(
        published
            .first()
            .expect("the recorder holds the archive")
            .session_id
            .to_string(),
        reply.response.session_id
    );
}

#[rstest::rstest]
#[tokio::test]
async fn handle_run_reports_an_error_entry_as_error_outcome() {
    // Given a run whose turn ends with an error entry.
    let fixture = Fixture::new("").await;
    let enqueued = fixture.recorder::<EnqueueUserMessage>().await;
    let ctx = fixture.ctx.clone();
    let state = fixture.state.clone();
    let fake_turn = tokio::spawn(async move {
        let msgs = await_recorded(&enqueued, 1, Duration::from_secs(10)).await;
        let run_id = msgs
            .first()
            .expect("the recorder holds the enqueued prompt")
            .session_id
            .clone();
        state.with_session(|view| {
            view.session
                .map()
                .get_mut(&run_id)
                .expect("run is in the map")
                .push_entry(ChatEntry::error("provider refused"));
        });
        ctx.bus
            .publish(TurnCompleted {
                session_id: run_id,
                outcome: TurnOutcome::Error,
                turn: jinn_core_types::turn_identity::TurnToken::default(),
            })
            .await;
    });

    // When handling the run.
    let reply = handle_run(&fixture.ctx, &base_request(), None)
        .await
        .expect("runs");
    fake_turn.await.expect("fake turn ran");

    // Then the outcome is error and the text is the error entry's.
    assert_eq!(reply.response.outcome, RunOutcome::Error);
    assert_eq!(reply.response.text, "provider refused");
}

#[rstest::rstest]
#[tokio::test]
async fn run_ignores_non_terminal_turn_completed() {
    // Given a dispatched run.
    let fixture = Fixture::new("").await;
    let run = build_session(&fixture.ctx, &base_request(), None)
        .await
        .expect("builds");
    let run_id = run.session.session_id().clone();
    let (_, receiver) = dispatch(&fixture.ctx, run).await;

    // When a non-terminal outcome lands, then a terminal one after a pause.
    fixture
        .ctx
        .bus
        .publish(TurnCompleted {
            session_id: run_id.clone(),
            outcome: TurnOutcome::RuleIntercepted,
            turn: jinn_core_types::turn_identity::TurnToken::default(),
        })
        .await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    finish_turn(
        &fixture.ctx,
        &fixture.state,
        &run_id,
        ChatEntry::assistant("after the rule"),
    )
    .await;
    let awaited = await_turn(&fixture.ctx, &run_id, receiver, Duration::from_secs(5)).await;

    // Then the wait ended on the terminal outcome, not the intercept.
    assert!(matches!(
        awaited,
        Awaited::Completed(TurnOutcome::Succeeded)
    ));
}

#[rstest::rstest]
#[tokio::test]
async fn run_classifies_an_error_entry_on_timeout_as_error() {
    // Given a run whose last entry is an error and whose turn then stalls.
    let fixture = Fixture::new("").await;
    let run = build_session(&fixture.ctx, &base_request(), None)
        .await
        .expect("builds");
    let run_id = run.session.session_id().clone();
    let (_, receiver) = dispatch(&fixture.ctx, run).await;
    fixture.state.with_session(|view| {
        view.session
            .map()
            .get_mut(&run_id)
            .expect("run is in the map")
            .push_entry(ChatEntry::error("stalled"));
    });

    // When the deadline passes with no completion.
    let awaited = await_turn(&fixture.ctx, &run_id, receiver, Duration::from_millis(20)).await;

    // Then the wait timed out and the history's error entry is what the
    // reply reads.
    assert!(matches!(awaited, Awaited::TimedOut));
    let last = fixture
        .state
        .read()
        .session
        .get(&run_id)
        .and_then(|s| s.history().last().cloned());
    assert!(matches!(
        last.map(|e| e.kind),
        Some(ChatEntryKind::Error(_))
    ));
}

// ---------------------------------------------------------------------------
// SessionCreated reaches the bus
// ---------------------------------------------------------------------------

#[rstest::rstest]
#[tokio::test]
async fn run_publishes_session_created_naming_the_run() {
    // Given a built run and a recorder on SessionCreated.
    let fixture = Fixture::new("").await;
    let created = fixture.recorder::<SessionCreated>().await;
    let run = build_session(&fixture.ctx, &base_request(), None)
        .await
        .expect("builds");
    let run_id = run.session.session_id().clone();

    // When dispatching.
    let _ = dispatch(&fixture.ctx, run).await;

    // Then exactly one SessionCreated names the run.
    let published = await_recorded(&created, 1, Duration::from_secs(5)).await;
    assert_eq!(
        published
            .first()
            .expect("the recorder holds the session-created event")
            .session_id,
        run_id
    );
}
