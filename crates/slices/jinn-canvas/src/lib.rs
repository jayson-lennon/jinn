//! The canvas slice — one HTML artifact per session, served to the browser
//! on the web UI's own listener with a layer the user annotates.
//!
//! The agent writes an artifact with its ordinary file tools and serves
//! it through the `canvas` tool, which asks this slice's actor. The web
//! UI serves the page at `/canvas/<session-id>`: the artifact with the
//! canvas layer injected into the response (never into the file), and a
//! directory watcher on the artifact's parent so every edit under it
//! reloads the page. The user draws regions, leaves notes, picks
//! elements; one **Build** sends everything as a user entry in the
//! owning session, and the agent rewrites the page from it. A page's
//! `data-metric` clicks post to the session's metrics route and ride the
//! session's next user message back to the agent.
//!
//! Units, by module:
//!
//! - [`canvas_actor`] — the actor that records each session's canvas,
//!   arms its watcher, and drains its metrics; the tool-facing handle.
//! - [`errors`] — the serve path's refusal vocabulary and fix sentences.
//! - [`server`] — the pure helpers a served response is built from: the
//!   canonical artifact path and the one injection rule.
//! - [`root_files`] — the served tree: request-path resolution with the
//!   traversal and symlink guards, the directory listing, the MIME table.
//! - [`watcher`] — the notify-based directory watcher driving reloads.
//! - [`vendor`] — the embedded `/vendor/` inventory and its manifest pin.
//!
//! The serving itself — the routes, the page's socket, the metrics
//! route — lives in the web UI slice, which reads the
//! [`jinn_canvas_msg::CanvasRegistry`] this actor writes.
//!
//! The artifact skeleton ships inside the jinn-usage skill
//! (`skills/jinn-usage/references/canvas/artifact-template.md`), not here:
//! the template is a file the agent reads, not a binary constant.

pub mod canvas_actor;
pub mod errors;
pub mod root_files;
pub mod server;
pub mod vendor;
pub mod watcher;

/// The generated vendor-asset table, built from
/// `resources/vendor/vendor-manifest.toml` by `build.rs`.
mod generated {
    include!(concat!(env!("OUT_DIR"), "/vendor_assets.rs"));
}

pub use generated::{VENDOR_ASSETS, VendorAsset};

use std::sync::Arc;

use jinn_slices::SliceHost;
use trouper::system::ActorSystem;

use crate::canvas_actor::CanvasActor;
use crate::canvas_actor::CanvasActorDeps;

/// Installs the canvas actor and hands its serve handle and registry to
/// composition.
///
/// Activation itself does no serving: the actor spawns with an empty
/// registry and nothing watched until a `canvas` tool call asks it to
/// serve an artifact, or a session with a durable binding becomes
/// active. `set_handle` receives the tool-facing
/// [`jinn_canvas_msg::CanvasServerHandle`]; `set_registry` receives the
/// [`jinn_canvas_msg::CanvasRegistry`] the web UI reads. The web UI's
/// origin arrives later, through the returned `OnceLock`, once its
/// listener has bound.
///
/// `state` is read, never written: a session's binding lives in its
/// blob map, which the store actor owns.
pub fn activate(
    host: &mut SliceHost<'_, jinn_slices::RenderFacts>,
    state: &jinn_kernel::common::state::State,
    set_handle: &dyn Fn(Arc<dyn jinn_canvas_msg::CanvasServerHandle>),
    set_registry: &dyn Fn(jinn_canvas_msg::CanvasRegistry),
) -> Arc<std::sync::OnceLock<String>> {
    let registry = jinn_canvas_msg::CanvasRegistry::new();
    let webui_base: Arc<std::sync::OnceLock<String>> = Arc::default();
    let system: ActorSystem = host.system().clone();
    let path = CanvasActor::spawn(
        &system,
        &CanvasActorDeps {
            registry: registry.clone(),
            webui_base: Arc::clone(&webui_base),
            state: state.clone(),
        },
    );
    set_handle(canvas_actor::canvas_server_handle(system, path));
    set_registry(registry);
    webui_base
}

#[cfg(test)]
mod tests {
    #![allow(
        clippy::expect_used,
        clippy::indexing_slicing,
        reason = "test code: a failed expect or index aborts the test loudly"
    )]

    use std::sync::Arc;
    use std::time::Duration;

    use jinn_canvas_msg::{CanvasRegistry, CanvasServerHandle, DrainCanvasMetrics};
    use jinn_core_types::SessionId;
    use jinn_kernel::common::state::State;
    use jinn_kernel::protocol::system::ActiveSessionChanged;
    use jinn_session_msg::SessionRemoved;
    use jinn_session_state::ChatSessionState;
    use jinn_session_store_msg::{SESSION_CANVAS_BLOB_KEY, SetSessionCanvas};
    use jinn_testutil::bus_harness::Recorder;
    use marked_path::MarkedPathAccess as _;

    /// A spawned actor with its handle and registry, the web UI origin
    /// already filled the way composition fills it after the listener
    /// binds, and the shared state the actor reads bindings from.
    struct Spawned {
        handle: Arc<dyn CanvasServerHandle>,
        registry: CanvasRegistry,
        harness: jinn_testutil::bus_harness::TestHarness,
        state: State,
    }

    async fn spawn(webui_base: Option<&str>) -> Spawned {
        let harness = jinn_testutil::bus_harness::TestHarness::new().await;
        let system = harness.system().clone();
        let registry = CanvasRegistry::new();
        let base: Arc<std::sync::OnceLock<String>> = Arc::default();
        if let Some(origin) = webui_base {
            let _ = base.set(origin.to_owned());
        }
        let state = State::new(jinn_kernel::AppState::default());
        let path = super::CanvasActor::spawn(
            &system,
            &super::CanvasActorDeps {
                registry: registry.clone(),
                webui_base: Arc::clone(&base),
                state: state.clone(),
            },
        );
        Spawned {
            handle: super::canvas_actor::canvas_server_handle(system, path),
            registry,
            harness,
            state,
        }
    }

    /// Puts a live session in the map, optionally already bound to an
    /// artifact, the way the store leaves it after a `SetSessionCanvas`.
    fn live_session(state: &State, bound_to: Option<&str>) -> SessionId {
        let session_id = SessionId::new();
        let mut live = ChatSessionState::new();
        live.set_session_id(session_id.clone());
        live.mark_interacted();
        if let Some(artifact) = bound_to {
            live.blobs_mut().insert(
                SESSION_CANVAS_BLOB_KEY.to_owned(),
                serde_json::json!({ "artifact": artifact }),
            );
        }
        state.with_session(|view| {
            view.session.map().insert(live.clone());
        });
        session_id
    }

    /// An artifact on disk, owning the temp directory that holds it.
    ///
    /// The directory lives exactly as long as this value: a test binds
    /// it for its own scope, and `Drop` removes it when the test ends,
    /// on panic too. The actor's directory watcher is an inotify watch,
    /// which the kernel retires with the directory, so nothing holds the
    /// directory past the test.
    struct Artifact {
        /// Held for its `Drop`, which removes the directory; `Debug`
        /// prints its path so a failed assertion names the artifact.
        dir: jinn_testutil::JinnTempDir,
        path: marked_path::MarkedPathBuf<marked_path::Absolute>,
    }

    impl std::fmt::Debug for Artifact {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.debug_struct("Artifact")
                .field("dir", &self.dir.path.as_path())
                .field("path", &self.path.as_path())
                .finish()
        }
    }

    impl Artifact {
        /// Writes `html` to `name` in a fresh temp directory.
        fn new(name: &str, html: &str) -> Self {
            let dir = jinn_testutil::temp::tempdir();
            let path = dir.path.join(name).expect("join");
            std::fs::write(path.as_path(), html).expect("seed artifact");
            let path = crate::server::canonical_artifact(path.as_path()).expect("canonicalizes");
            Self { dir, path }
        }

        /// The usual artifact: `app.html`, already on disk.
        fn app() -> Self {
            Self::new("app.html", "<html><body>hi</body></html>")
        }

        /// The canonical artifact path as the string the actor takes.
        fn as_str(&self) -> std::borrow::Cow<'_, str> {
            self.path.to_string_lossy()
        }
    }

    /// An artifact on disk in a fresh temp directory.
    fn artifact() -> Artifact {
        Artifact::app()
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn serve_publishes_the_durable_binding_for_the_session() {
        // Given a spawned actor and a recorder for the binding command.
        let spawned = spawn(Some("http://127.0.0.1:4000")).await;
        let recorder: Recorder<SetSessionCanvas> = spawned.harness.spawn_recorder().await;
        let session = SessionId::new();
        let artifact = artifact();

        // When serving the artifact for that session.
        spawned
            .handle
            .serve(session.clone(), artifact.as_str().into_owned())
            .await
            .expect("the actor answers");

        // Then the store is asked to bind that artifact to that session.
        let seen =
            jinn_testutil::bus_harness::await_recorded(&recorder, 1, Duration::from_secs(2)).await;
        let ask = seen
            .into_iter()
            .find(|m| m.session_id == session)
            .expect("the serve must publish a binding for its session");
        assert_eq!(ask.artifact.as_deref(), Some(artifact.as_str().as_ref()));
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn activation_reserves_a_bound_artifact_that_still_exists() {
        // Given a session bound to an artifact on disk, and nothing served.
        let spawned = spawn(Some("http://127.0.0.1:4000")).await;
        let artifact = artifact();
        let session = live_session(&spawned.state, Some(&artifact.as_str()));
        assert!(spawned.registry.is_empty());

        // When that session becomes active.
        spawned
            .harness
            .publish(ActiveSessionChanged {
                session_id: session.clone(),
            })
            .await;

        // Then the page is served again with no tool call.
        let served = jinn_testutil::wait::poll_until_async_fn(Duration::from_secs(2), || async {
            spawned.registry.contains(&session)
        })
        .await;
        assert!(
            served,
            "an activated session with a binding must get its canvas back"
        );
        assert_eq!(
            spawned.registry.get(&session).expect("served").artifact,
            artifact.path
        );
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn activation_clears_a_binding_whose_file_is_gone() {
        // Given a session bound to an artifact that no longer exists.
        let spawned = spawn(Some("http://127.0.0.1:4000")).await;
        let recorder: Recorder<SetSessionCanvas> = spawned.harness.spawn_recorder().await;
        // The path is absolute and well-formed; it simply is not on disk.
        let gone_dir = jinn_testutil::temp::tempdir();
        let missing = gone_dir.path.join("gone.html").expect("join");
        let missing = missing.to_string_lossy().into_owned();
        let session = live_session(&spawned.state, Some(&missing));

        // When that session becomes active.
        spawned
            .harness
            .publish(ActiveSessionChanged {
                session_id: session.clone(),
            })
            .await;

        // Then nothing is served for it, and the binding is cleared.
        let cleared =
            jinn_testutil::bus_harness::await_recorded(&recorder, 1, Duration::from_secs(2)).await;
        assert!(
            cleared
                .iter()
                .any(|m| m.session_id == session && m.artifact.is_none()),
            "a vanished artifact must clear the binding"
        );
        assert!(!spawned.registry.contains(&session));
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn removal_drops_the_canvas_of_the_removed_session() {
        // Given a session with a served canvas.
        let spawned = spawn(Some("http://127.0.0.1:4000")).await;
        let session = SessionId::new();
        let artifact = artifact();
        spawned
            .handle
            .serve(session.clone(), artifact.as_str().into_owned())
            .await
            .expect("the actor answers");
        assert!(spawned.registry.contains(&session));

        // When the session leaves the live map.
        spawned
            .harness
            .publish(SessionRemoved {
                session_id: session.clone(),
                removed_parent: None,
                was_active: false,
            })
            .await;

        // Then its canvas is gone from the registry.
        let gone = jinn_testutil::wait::poll_until_async_fn(Duration::from_secs(2), || async {
            !spawned.registry.contains(&session)
        })
        .await;
        assert!(gone, "a removed session must take its canvas with it");
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn a_first_serve_records_the_artifact_under_the_calling_session() {
        // Given a spawned actor with the web UI bound.
        let spawned = spawn(Some("http://127.0.0.1:4000")).await;
        let session = SessionId::new();
        let artifact = artifact();

        // When serving the artifact for that session.
        let outcome = spawned
            .handle
            .serve(session.clone(), artifact.as_str().into_owned())
            .await
            .expect("the actor answers");

        // Then the registry holds that session's artifact, and the URL is
        // the web UI's origin plus the session's route.
        assert!(outcome.ok, "{}", outcome.error);
        let record = spawned
            .registry
            .get(&session)
            .expect("the session has a canvas");
        assert_eq!(record.artifact, artifact.path);
        assert_eq!(
            outcome.url,
            format!("http://127.0.0.1:4000/canvas/{session}")
        );
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn a_second_serve_for_a_session_swaps_its_artifact() {
        // Given a session with a first canvas.
        let spawned = spawn(Some("http://127.0.0.1:4000")).await;
        let session = SessionId::new();
        let first = artifact();
        spawned
            .handle
            .serve(session.clone(), first.as_str().into_owned())
            .await
            .expect("the actor answers");

        // When serving a second artifact for the same session.
        let second = Artifact::new("two.html", "<html></html>");
        let outcome = spawned
            .handle
            .serve(session.clone(), second.as_str().into_owned())
            .await
            .expect("the actor answers");

        // Then the registry holds one record for the session, and it is
        // the second artifact.
        assert!(outcome.ok, "{}", outcome.error);
        assert_eq!(spawned.registry.len(), 1);
        assert_eq!(
            spawned.registry.get(&session).expect("served").artifact,
            second.path
        );
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn serving_another_session_leaves_the_first_untouched() {
        // Given session A with a canvas.
        let spawned = spawn(Some("http://127.0.0.1:4000")).await;
        let a = SessionId::new();
        let b = SessionId::new();
        let a_artifact = artifact();
        spawned
            .handle
            .serve(a.clone(), a_artifact.as_str().into_owned())
            .await
            .expect("the actor answers");

        // When session B serves a different artifact.
        let b_artifact = Artifact::new("b.html", "<html></html>");
        let outcome = spawned
            .handle
            .serve(b.clone(), b_artifact.as_str().into_owned())
            .await
            .expect("the actor answers");

        // Then A's record is still A's artifact, at A's URL.
        assert!(outcome.ok, "{}", outcome.error);
        assert_eq!(
            spawned.registry.get(&a).expect("A served").artifact,
            a_artifact.path
        );
        assert_eq!(outcome.url, format!("http://127.0.0.1:4000/canvas/{b}"));
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn a_missing_artifact_is_refused_with_the_fix() {
        // Given a spawned actor.
        let spawned = spawn(Some("http://127.0.0.1:4000")).await;
        let session = SessionId::new();

        // When serving a path that is not a file.
        let outcome = spawned
            .handle
            .serve(session.clone(), "/nonexistent/app.html".to_owned())
            .await
            .expect("the actor answers");

        // Then the outcome is a refusal naming the fix, and nothing is recorded.
        assert!(!outcome.ok);
        assert!(
            outcome.error.contains("existing HTML file"),
            "{}",
            outcome.error
        );
        assert!(!spawned.registry.contains(&session));
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn a_serve_before_the_web_ui_binds_is_refused_with_the_fix() {
        // Given a spawned actor whose web UI has not bound an origin.
        let spawned = spawn(None).await;
        let session = SessionId::new();
        let artifact = artifact();

        // When serving.
        let outcome = spawned
            .handle
            .serve(session.clone(), artifact.as_str().into_owned())
            .await
            .expect("the actor answers");

        // Then the refusal names the web UI bind as the cause.
        assert!(!outcome.ok);
        assert!(outcome.error.contains("[webui] bind"), "{}", outcome.error);
        assert!(!spawned.registry.contains(&session));
    }

    /// A served session whose record has one click queued, with the
    /// artifact it was served — the caller binds it for its scope so the
    /// directory outlives the reads and no longer.
    async fn served_with_click(spawned: &Spawned) -> (SessionId, Artifact) {
        let session = SessionId::new();
        let artifact = artifact();
        spawned
            .handle
            .serve(session.clone(), artifact.as_str().into_owned())
            .await
            .expect("the actor answers");
        spawned.registry.get(&session).expect("served").push_metric(
            jinn_canvas_msg::CanvasMetricEvent {
                event: serde_json::json!({ "name": "clicked", "at": 1, "props": {} }),
                received_at: "2026-01-01T00:00:00Z".to_owned(),
                artifact: artifact.as_str().into_owned(),
            },
        );
        (session, artifact)
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn a_drain_returns_the_sessions_events_oldest_first() {
        // Given a session whose page posted two clicks.
        let spawned = spawn(Some("http://127.0.0.1:4000")).await;
        let session = SessionId::new();
        let artifact = artifact();
        spawned
            .handle
            .serve(session.clone(), artifact.as_str().into_owned())
            .await
            .expect("the actor answers");
        let record = spawned.registry.get(&session).expect("served");
        for name in ["first", "second"] {
            record.push_metric(jinn_canvas_msg::CanvasMetricEvent {
                event: serde_json::json!({ "name": name, "at": 1, "props": {} }),
                received_at: "2026-01-01T00:00:00Z".to_owned(),
                artifact: artifact.as_str().into_owned(),
            });
        }

        // When draining that session.
        let drained = spawned
            .handle
            .drain_metrics(session.clone())
            .await
            .expect("the actor answers");

        // Then both events come back, in the order they were posted.
        let names: Vec<&str> = drained
            .events
            .iter()
            .filter_map(|e| {
                let name = e.event.get("name")?;
                name.as_str()
            })
            .collect();
        assert_eq!(names, ["first", "second"]);
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn a_drain_leaves_the_buffer_empty() {
        // Given a session with one click queued.
        let spawned = spawn(Some("http://127.0.0.1:4000")).await;
        let (session, _artifact) = served_with_click(&spawned).await;

        // When draining twice.
        spawned
            .handle
            .drain_metrics(session.clone())
            .await
            .expect("the actor answers");
        let second = spawned
            .handle
            .drain_metrics(session.clone())
            .await
            .expect("the actor answers");

        // Then the second drain is empty.
        assert!(second.events.is_empty());
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn a_drain_of_one_session_leaves_another_sessions_events_queued() {
        // Given two served sessions, each with one click queued.
        let spawned = spawn(Some("http://127.0.0.1:4000")).await;
        let (a, _artifact) = served_with_click(&spawned).await;
        let (b, _artifact) = served_with_click(&spawned).await;

        // When draining session A.
        spawned
            .handle
            .drain_metrics(a.clone())
            .await
            .expect("the actor answers");

        // Then B's click is still queued, and A's is gone.
        assert_eq!(
            spawned
                .registry
                .get(&b)
                .expect("B served")
                .drain_metrics()
                .len(),
            1
        );
        assert!(
            spawned
                .registry
                .get(&a)
                .expect("A served")
                .drain_metrics()
                .is_empty()
        );
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn a_drain_of_a_session_with_no_canvas_is_empty() {
        // Given a spawned actor and a session that never served.
        let spawned = spawn(Some("http://127.0.0.1:4000")).await;

        // When draining that session.
        let drained = spawned
            .handle
            .drain_metrics(SessionId::new())
            .await
            .expect("the actor answers");

        // Then the answer is an empty outcome, not an error.
        assert!(drained.events.is_empty());
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn a_swap_keeps_the_sessions_undrained_clicks() {
        // Given a session with one click queued.
        let spawned = spawn(Some("http://127.0.0.1:4000")).await;
        let (session, _artifact) = served_with_click(&spawned).await;

        // When the session serves a second artifact.
        let second = Artifact::new("two.html", "<html></html>");
        spawned
            .handle
            .serve(session.clone(), second.as_str().into_owned())
            .await
            .expect("the actor answers");

        // Then the click is still queued on the new record.
        assert_eq!(
            spawned
                .registry
                .get(&session)
                .expect("served")
                .drain_metrics()
                .len(),
            1
        );
    }

    #[rstest::rstest]
    #[test]
    fn a_full_buffer_drops_the_oldest_event() {
        // Given a record whose buffer is at capacity.
        let artifact = Artifact::new("x.html", "<html></html>");
        let record = {
            let (reload_tx, _rx) = tokio::sync::broadcast::channel(4);
            CanvasRecordForTest::new(reload_tx, &artifact)
        };
        for i in 0..=jinn_canvas_msg::METRICS_BUFFER_CAPACITY {
            record.push_metric(jinn_canvas_msg::CanvasMetricEvent {
                event: serde_json::json!({ "name": format!("e{i}"), "at": 1, "props": {} }),
                received_at: String::new(),
                artifact: String::new(),
            });
        }

        // When draining.
        let drained = record.drain_metrics();

        // Then the count is the capacity, and the first event posted is
        // the one that was dropped.
        assert_eq!(drained.len(), jinn_canvas_msg::METRICS_BUFFER_CAPACITY);
        assert_ne!(
            drained[0].event.get("name").and_then(|n| n.as_str()),
            Some("e0")
        );
    }

    /// A record without an artifact on disk: the buffer is what the
    /// capacity test is about.
    struct CanvasRecordForTest(jinn_canvas_msg::CanvasRecord);

    impl CanvasRecordForTest {
        fn new(reload_tx: tokio::sync::broadcast::Sender<()>, artifact: &Artifact) -> Self {
            Self(jinn_canvas_msg::CanvasRecord {
                artifact: artifact.path.clone(),
                reload_tx,
                metrics: Arc::new(parking_lot::Mutex::new(std::collections::VecDeque::new())),
            })
        }
    }

    impl std::ops::Deref for CanvasRecordForTest {
        type Target = jinn_canvas_msg::CanvasRecord;
        fn deref(&self) -> &Self::Target {
            &self.0
        }
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn a_published_drain_consumes_the_sessions_buffer() {
        // Given a served session with one click queued. The drain's
        // reply rides the ask's return channel to whoever asked, so a
        // published command with no asker has no reply to record; what
        // the bus path leaves observable is the buffer it consumed.
        let spawned = spawn(Some("http://127.0.0.1:4000")).await;
        let (session, _artifact) = served_with_click(&spawned).await;
        assert_eq!(
            spawned
                .registry
                .get(&session)
                .expect("served")
                .drain_metrics()
                .len(),
            1,
            "the one click is queued before the drain"
        );
        spawned.registry.get(&session).expect("served").push_metric(
            jinn_canvas_msg::CanvasMetricEvent {
                event: serde_json::json!({ "name": "again", "at": 2, "props": {} }),
                received_at: "2026-01-01T00:00:00Z".to_owned(),
                artifact: String::new(),
            },
        );

        // When the drain command is published with no asker.
        spawned
            .harness
            .publish(DrainCanvasMetrics {
                session_id: session.clone(),
            })
            .await;

        // Then the buffer is empty once the actor has handled it.
        let drained = jinn_testutil::wait::poll_until_async_fn(Duration::from_secs(2), || async {
            spawned
                .registry
                .get(&session)
                .expect("served")
                .drain_metrics()
                .is_empty()
        })
        .await;
        assert!(drained, "a published drain must consume the buffer");
    }
}
