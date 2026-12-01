//! End-to-end tests for the session-init slice: trigger events reach
//! the keyed worker through the real supervisor, the pending-cwd gate
//! suppresses scans, and a manual rescan runs the addressed session's
//! worker only. Sessions are driven purely by payloads — the tests
//! never seed a cwd into shared state, mirroring the supervisor's own
//! payload-only routing.

#![expect(
    clippy::expect_used,
    reason = "test code asserts with expect for clear failures"
)]

use std::time::Duration;

use jinn_core_types::SessionId;
use jinn_kernel::common::app_paths::AppPaths;
use jinn_kernel::common::app_state::AppState;
use jinn_kernel::common::state::State;
use jinn_session_lifecycle_msg::SessionCreated;
use marked_path::MarkedPathAccess as _;
use marked_path::{Absolute, MarkedPathBuf};

/// Polls `check` until it passes or the retry budget runs out.
/// Writes one skill under `<base>/.agents/skills/<name>`.
fn write_skill(base: &MarkedPathBuf<Absolute>, name: &str) {
    let dir = base
        .join_all([".agents", "skills", name])
        .expect("home root joins bare names");
    std::fs::create_dir_all(dir.as_path()).expect("create skill dir");
    std::fs::write(
        dir.join("SKILL.md").expect("skill dir joins a bare name"),
        format!("---\nname: {name}\ndescription: {name} skill\n---\n\nbody"),
    )
    .expect("write SKILL.md");
}

/// A wired supervisor + state + fabric over real temp paths. The temp
/// dir is boxed so the home outlives the harness.
struct Wired {
    fabric: jinn_testutil::TestFabric,
    state: State,
    session_id: SessionId,
    home: MarkedPathBuf<Absolute>,
    _dir: Box<jinn_testutil::JinnTempDir>,
}

impl Wired {
    /// Spawns the supervisor on a fresh fabric over a real temp home.
    /// The session's cwd lives only in test payloads — no state seeding.
    fn wire() -> Self {
        let dir = Box::new(jinn_testutil::tempdir());
        let home = dir.path.clone();
        let paths = AppPaths::new_in(&home.as_marked_path());
        let state = State::new(AppState::default());
        let session_id = state.read().session.active_session_id().clone();
        let fabric = jinn_testutil::TestFabric::new();
        jinn_session_init::install_actors(fabric.system(), &paths, state.clone())
            .expect("install session-init actors");
        Self {
            fabric,
            state,
            session_id,
            home,
            _dir: dir,
        }
    }

    /// Sends a `RunDiscovery` for `session_id` at `cwd` through the
    /// partition set's public path.
    async fn send_run_discovery(&self, session_id: &SessionId, cwd: &MarkedPathBuf<Absolute>) {
        let sent = self
            .fabric
            .system()
            .send(self.fabric.system().envelope(
                <jinn_session_init::commands::RunDiscovery as trouper::schema::Schema>::schema_id(),
                trouper::actor::ActorPath::new(jinn_session_init::DISCOVERY_PATH),
                serde_json::json!({
                    "session_id": session_id.to_string(),
                    "cwd": cwd.to_string(),
                }),
            ))
            .await;
        assert!(sent.is_ok(), "partition send must resolve: {sent:?}");
    }
}

#[rstest::rstest]
#[tokio::test]
async fn session_created_triggers_discovery_for_that_session() {
    // Given a wired supervisor whose payload cwd's home contains one skill.
    let wired = Wired::wire();
    write_skill(&wired.home, "test-skill");

    // When SessionCreated carrying that cwd crosses on the trigger topic.
    wired
        .fabric
        .send_to_topic(SessionCreated {
            session_id: wired.session_id.clone(),
            cwd: wired.home.clone(),
        })
        .await;

    // Then the worker discovers the skill into the session.
    jinn_testutil::wait::wait_for(Duration::from_secs(2), || {
        let guard = wired.state.read();
        guard
            .session
            .get(&wired.session_id)
            .is_some_and(|s| !s.discovered_skills().is_empty())
    })
    .await;
}

#[rstest::rstest]
#[tokio::test]
async fn scan_skills_command_threads_cwd_to_the_worker() {
    // Given a wired supervisor whose home contains one skill.
    let wired = Wired::wire();
    write_skill(&wired.home, "threaded-skill");

    // When ScanSkills carrying that cwd crosses on the trigger topic.
    wired
        .fabric
        .send_to_topic(jinn_skills_msg::ScanSkills {
            session_id: wired.session_id.clone(),
            cwd: wired.home.clone(),
        })
        .await;

    // Then the manual rescan ran against the payload cwd: the skill is
    // discovered into the session.
    jinn_testutil::wait::wait_for(Duration::from_secs(2), || {
        let guard = wired.state.read();
        guard
            .session
            .get(&wired.session_id)
            .is_some_and(|s| !s.discovered_skills().is_empty())
    })
    .await;
}

#[rstest::rstest]
#[tokio::test]
async fn manual_rescan_reaches_only_the_addressed_session() {
    // Given a wired supervisor with a second session whose home has a skill.
    let wired = Wired::wire();
    write_skill(&wired.home, "only-skill");
    let other = SessionId::new();
    {
        let mut guard = wired.state.write();
        guard.session.get_or_create(&other);
    }

    // When a rescan command is addressed to the first session only.
    wired
        .send_run_discovery(&wired.session_id, &wired.home)
        .await;

    // Then only the addressed session discovers skills.
    jinn_testutil::wait::wait_for(Duration::from_secs(2), || {
        let guard = wired.state.read();
        guard
            .session
            .get(&wired.session_id)
            .is_some_and(|s| !s.discovered_skills().is_empty())
    })
    .await;
    let guard = wired.state.read();
    let other_session = guard.session.get(&other).expect("other session");
    assert_eq!(other_session.discovered_skills(), []);
}

#[rstest::rstest]
#[tokio::test]
async fn worker_settles_and_notifier_writes_the_summary_entry() {
    // Given a wired supervisor + notifier whose payload cwd's home
    // contains one skill.
    let wired = Wired::wire();
    write_skill(&wired.home, "test-skill");

    // When a full discovery runs via the partition path.
    wired
        .send_run_discovery(&wired.session_id, &wired.home)
        .await;

    // Then the settle fires and the notifier writes one transient entry.
    jinn_testutil::wait::wait_for(Duration::from_secs(2), || {
        let guard = wired.state.read();
        guard
            .session
            .get(&wired.session_id)
            .is_some_and(|s| !s.history().is_empty())
    })
    .await;
}

#[rstest::rstest]
#[tokio::test]
async fn refresh_project_resources_command_runs_full_discovery_and_writes_the_summary() {
    // Given a wired supervisor + notifier whose home holds one skill that
    // no discovery run has picked up yet.
    let wired = Wired::wire();
    write_skill(&wired.home, "refreshed-skill");
    assert!(
        wired
            .state
            .read()
            .session
            .get(&wired.session_id)
            .is_none_or(|s| s.discovered_skills().is_empty()),
        "the precondition: nothing discovered before the refresh"
    );

    // When the manual refresh command crosses on the trigger topic.
    wired
        .fabric
        .send_to_topic(jinn_session_init_msg::RefreshProjectResources {
            session_id: wired.session_id.clone(),
            cwd: wired.home.clone(),
        })
        .await;

    // Then it ran as a full discovery: the skill is discovered, and the
    // settle wrote the summary entry into the session.
    jinn_testutil::wait::wait_for(Duration::from_secs(2), || {
        let guard = wired.state.read();
        guard
            .session
            .get(&wired.session_id)
            .is_some_and(|s| !s.discovered_skills().is_empty())
    })
    .await;
    jinn_testutil::wait::wait_for(Duration::from_secs(2), || {
        let guard = wired.state.read();
        guard
            .session
            .get(&wired.session_id)
            .is_some_and(|s| !s.history().is_empty())
    })
    .await;
}

#[rstest::rstest]
#[tokio::test]
async fn rescan_into_empty_dir_clears_stale_discovered_skills() {
    // Given a wired supervisor whose session discovered a skill, and the
    // skill file then removed from disk.
    let wired = Wired::wire();
    write_skill(&wired.home, "stale-skill");
    wired
        .send_run_discovery(&wired.session_id, &wired.home)
        .await;
    jinn_testutil::wait::wait_for(Duration::from_secs(2), || {
        let guard = wired.state.read();
        guard
            .session
            .get(&wired.session_id)
            .is_some_and(|s| !s.discovered_skills().is_empty())
    })
    .await;
    let skill_dir = wired
        .home
        .join_all([".agents", "skills", "stale-skill"])
        .expect("home root joins bare names");
    std::fs::remove_dir_all(skill_dir.as_path()).expect("remove skill dir");

    // When a second discovery runs against the now-empty tree.
    wired
        .send_run_discovery(&wired.session_id, &wired.home)
        .await;
    jinn_testutil::wait::wait_for(Duration::from_secs(2), || {
        let guard = wired.state.read();
        guard
            .session
            .get(&wired.session_id)
            .is_some_and(|s| s.discovered_skills().is_empty())
    })
    .await;

    // Then the discovered set is empty — no stale-skill carryover.
    let guard = wired.state.read();
    let session = guard.session.get(&wired.session_id).expect("session");
    assert!(
        session.discovered_skills().is_empty(),
        "empty tree must clear previously discovered skills"
    );
}

#[rstest::rstest]
#[tokio::test]
async fn resources_changed_re_runs_discovery_for_every_live_session() {
    // Given a wired supervisor with a second live session, and a home
    // that initially contains no skills.
    let wired = Wired::wire();
    let other = SessionId::new();
    {
        let mut guard = wired.state.write();
        guard.session.get_or_create(&other);
    }

    // When a skill file lands in the resource tree and the config-watch
    // slice's ResourcesChanged crosses the fabric.
    write_skill(&wired.home, "live-skill");
    wired
        .fabric
        .send_to_topic(jinn_boot_msg::ResourcesChanged)
        .await;

    // Then both live sessions re-ran discovery against their cwd.
    jinn_testutil::wait::wait_for(Duration::from_secs(2), || {
        let guard = wired.state.read();
        guard
            .session
            .get(&wired.session_id)
            .is_some_and(|s| !s.discovered_skills().is_empty())
            && guard
                .session
                .get(&other)
                .is_some_and(|s| !s.discovered_skills().is_empty())
    })
    .await;
}

/// The environment fixture: a non-blank `_static.md` under `base`'s user
/// prompts dir (`<base>/config/jinn/prompts`, the layout `AppPaths::new_in`
/// builds) and an `AGENTS.md` under `<base>/proj`. Returns `proj` as the
/// session's cwd — the context walk stops at home without scanning it, so
/// the cwd must be a directory *below* home for the file to be found.
fn write_environment_files(base: &MarkedPathBuf<Absolute>) -> MarkedPathBuf<Absolute> {
    let prompts = base
        .join_all(["config", "jinn", "prompts"])
        .expect("home root joins bare names");
    std::fs::create_dir_all(prompts.as_path()).expect("create prompts dir");
    std::fs::write(
        prompts
            .join("_static.md")
            .expect("prompts joins a bare name"),
        "STATIC MARKER",
    )
    .expect("write _static.md");
    let proj = base.join("proj").expect("home root joins a bare name");
    std::fs::create_dir_all(proj.as_path()).expect("create proj dir");
    std::fs::write(
        proj.join("AGENTS.md").expect("proj joins a bare name"),
        "CONTEXT MARKER",
    )
    .expect("write AGENTS.md");
    proj
}

#[rstest::rstest]
#[tokio::test]
async fn a_session_opted_out_of_environment_discovery_receives_neither_static_nor_context() {
    // Given a wired supervisor, a home holding `_static.md` and a project
    // holding `AGENTS.md`, and the session opted out before any scan runs.
    let wired = Wired::wire();
    let cwd = write_environment_files(&wired.home);
    wired
        .state
        .write()
        .session
        .get_mut(&wired.session_id)
        .expect("the active session is in the map")
        .set_skip_environment_discovery(true);

    // When SessionCreated crosses and discovery settles.
    wired
        .fabric
        .send_to_topic(SessionCreated {
            session_id: wired.session_id.clone(),
            cwd: cwd.clone(),
        })
        .await;
    // The skills scan is ungated: it landing proves the run reached the
    // write phase, so the gated writes below had their chance and skipped.
    write_skill(&wired.home, "opt-out-probe");
    wired
        .fabric
        .send_to_topic(SessionCreated {
            session_id: wired.session_id.clone(),
            cwd: cwd.clone(),
        })
        .await;
    jinn_testutil::wait::wait_for(Duration::from_secs(2), || {
        wired
            .state
            .read()
            .session
            .get(&wired.session_id)
            .is_some_and(|s| !s.discovered_skills().is_empty())
    })
    .await;

    // Then the session holds neither the static section nor a context file.
    let guard = wired.state.read();
    let session = guard
        .session
        .get(&wired.session_id)
        .expect("the session is in the map");
    assert_eq!(session.discovered_static_section(), None);
    assert!(session.discovered_context_files().is_empty());
}

#[rstest::rstest]
#[tokio::test]
async fn a_session_that_did_not_opt_out_receives_static_and_context() {
    // Given the same files, and the session left at its default.
    let wired = Wired::wire();
    let cwd = write_environment_files(&wired.home);

    // When SessionCreated crosses and discovery settles.
    wired
        .fabric
        .send_to_topic(SessionCreated {
            session_id: wired.session_id.clone(),
            cwd,
        })
        .await;

    // Then the worker writes both into the session.
    jinn_testutil::wait::wait_for(Duration::from_secs(2), || {
        let guard = wired.state.read();
        guard.session.get(&wired.session_id).is_some_and(|s| {
            s.discovered_static_section().is_some() && !s.discovered_context_files().is_empty()
        })
    })
    .await;
}
