//! The slate slice — one HTML artifact per session, served to the browser
//! on the web UI's own listener with a layer the user annotates.
//!
//! The agent writes an artifact with its ordinary file tools and serves
//! it through the `slate` tool, which asks this slice's actor. The web
//! UI serves the page at `/slate/<session-id>`: the artifact with the
//! slate script injected into the response (never into the file), and a
//! directory watcher on the artifact's parent so every edit under it
//! reloads the page. The user draws regions, leaves notes, picks
//! elements; one **Build** sends everything as a user entry in the
//! owning session, and the agent rewrites the page from it.
//!
//! Units, by module:
//!
//! - [`slate_actor`] — the actor that records each session's slate and
//!   arms its watcher; the tool-facing handle.
//! - [`errors`] — the serve path's refusal vocabulary and fix sentences.
//!
//! The serving itself — the routes, the injection, the page's socket —
//! lives in the web UI slice, which reads the [`jinn_slate_msg::SlateRegistry`]
//! this actor writes.

pub mod errors;
pub mod slate_actor;

use std::sync::Arc;

use jinn_slate_msg::SlateRegistry;
use jinn_slices::SliceHost;
use trouper::system::ActorSystem;

use crate::slate_actor::SlateActor;
use crate::slate_actor::SlateActorDeps;

/// Installs the slate actor and hands its serve handle and registry to
/// composition.
///
/// Activation itself does no serving: the actor spawns with an empty
/// registry and nothing watched until a `slate` tool call asks it to
/// serve an artifact, or a session with a durable binding becomes
/// active. `set_handle` receives the tool-facing
/// [`jinn_slate_msg::SlateServerHandle`]; `set_registry` receives the
/// [`SlateRegistry`] the web UI reads. The web UI's origin arrives
/// later, through the returned `OnceLock`, once its listener has bound.
///
/// `state` is read, never written: a session's binding lives in its
/// blob map, which the store actor owns.
pub fn activate(
    host: &mut SliceHost<'_, jinn_slices::RenderFacts>,
    state: &jinn_kernel::common::state::State,
    set_handle: &dyn Fn(Arc<dyn jinn_slate_msg::SlateServerHandle>),
    set_registry: &dyn Fn(SlateRegistry),
) -> Arc<std::sync::OnceLock<String>> {
    let registry = SlateRegistry::new();
    let webui_base: Arc<std::sync::OnceLock<String>> = Arc::default();
    let system: ActorSystem = host.system().clone();
    let path = SlateActor::spawn(
        &system,
        &SlateActorDeps {
            registry: registry.clone(),
            webui_base: Arc::clone(&webui_base),
            state: state.clone(),
        },
    );
    set_handle(slate_actor::slate_server_handle(system, path));
    set_registry(registry);
    webui_base
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, reason = "test assertions need expect")]

    use std::sync::Arc;
    use std::time::Duration;

    use jinn_core_types::SessionId;
    use jinn_kernel::common::state::State;
    use jinn_kernel::protocol::system::ActiveSessionChanged;
    use jinn_session_msg::SessionRemoved;
    use jinn_session_state::ChatSessionState;
    use jinn_session_store_msg::{SESSION_SLATE_BLOB_KEY, SetSessionSlate};
    use jinn_slate_msg::{SlateRegistry, SlateServerHandle};
    use jinn_testutil::bus_harness::Recorder;
    use marked_path::MarkedPathAccess as _;

    /// A spawned actor with its handle and registry, the web UI origin
    /// already filled the way composition fills it after the listener
    /// binds, and the shared state the actor reads bindings from.
    struct Spawned {
        handle: Arc<dyn SlateServerHandle>,
        registry: SlateRegistry,
        harness: jinn_testutil::bus_harness::TestHarness,
        state: State,
    }

    async fn spawn(webui_base: Option<&str>) -> Spawned {
        let harness = jinn_testutil::bus_harness::TestHarness::new().await;
        let system = harness.system().clone();
        let registry = SlateRegistry::new();
        let base: Arc<std::sync::OnceLock<String>> = Arc::default();
        if let Some(origin) = webui_base {
            let _ = base.set(origin.to_owned());
        }
        let state = State::new(jinn_kernel::AppState::default());
        let path = super::SlateActor::spawn(
            &system,
            &super::SlateActorDeps {
                registry: registry.clone(),
                webui_base: Arc::clone(&base),
                state: state.clone(),
            },
        );
        Spawned {
            handle: super::slate_actor::slate_server_handle(system, path),
            registry,
            harness,
            state,
        }
    }

    /// Puts a live session in the map, optionally already bound to an
    /// artifact, the way the store leaves it after a `SetSessionSlate`.
    fn live_session(state: &State, bound_to: Option<&str>) -> SessionId {
        let session_id = SessionId::new();
        let mut live = ChatSessionState::new();
        live.set_session_id(session_id.clone());
        live.mark_interacted();
        if let Some(artifact) = bound_to {
            live.blobs_mut().insert(
                SESSION_SLATE_BLOB_KEY.to_owned(),
                serde_json::json!({ "artifact": artifact }),
            );
        }
        state.with_session(|view| {
            view.session.map().insert(live.clone());
        });
        session_id
    }

    /// An artifact on disk in a fresh temp directory.
    fn artifact() -> marked_path::MarkedPathBuf<marked_path::Absolute> {
        let dir = jinn_testutil::temp::tempdir();
        let path = dir.path.join("app.html").expect("join");
        std::fs::write(path.as_path(), "<html><body>hi</body></html>").expect("seed artifact");
        // The tempdir guard must outlive the test's reads.
        std::mem::forget(dir);
        jinn_canvas::server::canonical_artifact(path.as_path()).expect("canonicalizes")
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn serve_publishes_the_durable_binding_for_the_session() {
        // Given a spawned actor and a recorder for the binding command.
        let spawned = spawn(Some("http://127.0.0.1:4000")).await;
        let recorder: Recorder<SetSessionSlate> = spawned.harness.spawn_recorder().await;
        let session = SessionId::new();
        let artifact = artifact();

        // When serving the artifact for that session.
        spawned
            .handle
            .serve(session.clone(), artifact.to_string_lossy().into_owned())
            .await
            .expect("the actor answers");

        // Then the store is asked to bind that artifact to that session.
        let seen =
            jinn_testutil::bus_harness::await_recorded(&recorder, 1, Duration::from_secs(2)).await;
        let ask = seen
            .into_iter()
            .find(|m| m.session_id == session)
            .expect("the serve must publish a binding for its session");
        assert_eq!(
            ask.artifact.as_deref(),
            Some(artifact.to_string_lossy().as_ref())
        );
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn activation_reserves_a_bound_artifact_that_still_exists() {
        // Given a session bound to an artifact on disk, and nothing served.
        let spawned = spawn(Some("http://127.0.0.1:4000")).await;
        let artifact = artifact();
        let session = live_session(&spawned.state, Some(&artifact.to_string_lossy()));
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
            "an activated session with a binding must get its slate back"
        );
        assert_eq!(
            spawned.registry.get(&session).expect("served").artifact,
            artifact
        );
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn activation_clears_a_binding_whose_file_is_gone() {
        // Given a session bound to an artifact that no longer exists.
        let spawned = spawn(Some("http://127.0.0.1:4000")).await;
        let recorder: Recorder<SetSessionSlate> = spawned.harness.spawn_recorder().await;
        // The path is absolute and well-formed; it simply is not on disk.
        let missing = {
            let dir = jinn_testutil::temp::tempdir();
            let path = dir.path.join("gone.html").expect("join");
            std::mem::forget(dir);
            path.to_string_lossy().into_owned()
        };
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
    async fn removal_drops_the_slate_of_the_removed_session() {
        // Given a session with a served slate.
        let spawned = spawn(Some("http://127.0.0.1:4000")).await;
        let session = SessionId::new();
        let artifact = artifact();
        spawned
            .handle
            .serve(session.clone(), artifact.to_string_lossy().into_owned())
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

        // Then its slate is gone from the registry.
        let gone = jinn_testutil::wait::poll_until_async_fn(Duration::from_secs(2), || async {
            !spawned.registry.contains(&session)
        })
        .await;
        assert!(gone, "a removed session must take its slate with it");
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
            .serve(session.clone(), artifact.to_string_lossy().into_owned())
            .await
            .expect("the actor answers");

        // Then the registry holds that session's artifact, and the URL is
        // the web UI's origin plus the session's route.
        assert!(outcome.ok, "{}", outcome.error);
        let record = spawned
            .registry
            .get(&session)
            .expect("the session has a slate");
        assert_eq!(record.artifact, artifact);
        assert_eq!(
            outcome.url,
            format!("http://127.0.0.1:4000/slate/{session}")
        );
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn a_second_serve_for_a_session_swaps_its_artifact() {
        // Given a session with a first slate.
        let spawned = spawn(Some("http://127.0.0.1:4000")).await;
        let session = SessionId::new();
        let first = artifact();
        spawned
            .handle
            .serve(session.clone(), first.to_string_lossy().into_owned())
            .await
            .expect("the actor answers");

        // When serving a second artifact for the same session.
        let dir = jinn_testutil::temp::tempdir();
        let second_path = dir.path.join("two.html").expect("join");
        std::fs::write(second_path.as_path(), "<html></html>").expect("seed second");
        std::mem::forget(dir);
        let second =
            jinn_canvas::server::canonical_artifact(second_path.as_path()).expect("canonicalizes");
        let outcome = spawned
            .handle
            .serve(session.clone(), second.to_string_lossy().into_owned())
            .await
            .expect("the actor answers");

        // Then the registry holds one record for the session, and it is
        // the second artifact.
        assert!(outcome.ok, "{}", outcome.error);
        assert_eq!(spawned.registry.len(), 1);
        assert_eq!(
            spawned.registry.get(&session).expect("served").artifact,
            second
        );
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn serving_another_session_leaves_the_first_untouched() {
        // Given session A with a slate.
        let spawned = spawn(Some("http://127.0.0.1:4000")).await;
        let a = SessionId::new();
        let b = SessionId::new();
        let a_artifact = artifact();
        spawned
            .handle
            .serve(a.clone(), a_artifact.to_string_lossy().into_owned())
            .await
            .expect("the actor answers");

        // When session B serves a different artifact.
        let dir = jinn_testutil::temp::tempdir();
        let b_path = dir.path.join("b.html").expect("join");
        std::fs::write(b_path.as_path(), "<html></html>").expect("seed b");
        std::mem::forget(dir);
        let b_artifact =
            jinn_canvas::server::canonical_artifact(b_path.as_path()).expect("canonicalizes");
        let outcome = spawned
            .handle
            .serve(b.clone(), b_artifact.to_string_lossy().into_owned())
            .await
            .expect("the actor answers");

        // Then A's record is still A's artifact, at A's URL.
        assert!(outcome.ok, "{}", outcome.error);
        assert_eq!(
            spawned.registry.get(&a).expect("A served").artifact,
            a_artifact
        );
        assert_eq!(outcome.url, format!("http://127.0.0.1:4000/slate/{b}"));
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
            .serve(session.clone(), artifact.to_string_lossy().into_owned())
            .await
            .expect("the actor answers");

        // Then the refusal names the web UI bind as the cause.
        assert!(!outcome.ok);
        assert!(outcome.error.contains("[webui] bind"), "{}", outcome.error);
        assert!(!spawned.registry.contains(&session));
    }
}
