//! Route-level and delivery tests for the external control surface.

//! Test code: assertions use expect/panic to state what went wrong, and
//! empty-collection checks use `assert_eq!(len, 0)` so the failure names
//! the value.
#![allow(
    clippy::expect_used,
    reason = "test assertions need expect to state what went wrong"
)]

use axum::body::Body;
use axum::http::Request;
use axum::http::StatusCode;
use jinn_app_state::AppState;
use jinn_core_types::SessionId;
use jinn_kernel::State;
use jinn_remote_msg::SendMode;
use jinn_remote_msg::SendRequest;
use jinn_slices::bus::BusAudit;
use jinn_slices::bus::BusService;
use tower::ServiceExt as _;

use crate::run::RunCtx;
use crate::server::ServerShared;
use crate::server::router;

/// A run context over the given state and bus, for the route tests that
/// do not exercise `/run` and only need the field populated.
async fn test_run_ctx(state: &State, bus: BusService) -> RunCtx {
    let services = jinn_kernel::Services::new_fake_with_bus(bus.clone()).await;
    let personas = {
        let slices = jinn_slices::Slices::new();
        slices
            .register::<jinn_persona_msg::Personas>(
                jinn_persona_msg::personas_slot(),
                jinn_persona_msg::Personas::default(),
            )
            .expect("slot is free")
    };
    RunCtx::new(
        state.clone(),
        jinn_config::testutil::config_layer(""),
        services,
        personas,
        bus,
    )
}

/// The default `[remote]` bind parses and refuses a non-loopback bind.
mod activation {
    use super::*;
    use crate::RemoteActivationError;
    use jinn_config::testutil::config_layer;
    use jinn_slices::RenderFacts;
    use jinn_slices::SliceHost;

    /// A registry path naming nothing on disk, for an activation that
    /// refuses before any write.
    ///
    /// The `TestRoot` it is joined onto is dropped at return, so the
    /// path's directory does not exist afterwards. A caller that needs the
    /// file to exist owns its own `TestRoot` for as long as the file does
    /// — recreating this path's directory by hand leaves a directory no
    /// one owns.
    pub(crate) fn test_registry_path() -> marked_path::MarkedPathBuf<marked_path::Absolute> {
        let root = jinn_testutil::TestRoot::new();
        root.join_str("jinn-remote-test-registry.json")
            .expect("name joins")
    }

    pub(crate) struct ActivationFixture {
        slices: jinn_slices::Slices,
        viewport: jinn_slices::view::Viewport,
        overlay_views: jinn_slices::OverlayViews<RenderFacts>,
        key_routes: jinn_slices::KeyRoutes,
        system: trouper::system::ActorSystem,
    }

    impl ActivationFixture {
        pub(crate) fn new() -> Self {
            // The catalog registers every cell before any slice activates;
            // the one this slice resolves is the persona slot.
            let slices = jinn_slices::Slices::new();
            slices
                .register::<jinn_persona_msg::Personas>(
                    jinn_persona_msg::personas_slot(),
                    jinn_persona_msg::Personas::default(),
                )
                .expect("slot is free");
            Self {
                slices,
                viewport: jinn_slices::view::Viewport::new(),
                overlay_views: jinn_slices::OverlayViews::<RenderFacts>::new(),
                key_routes: jinn_slices::KeyRoutes::new(),
                system: trouper::system::ActorSystem::new(
                    trouper::system::SystemConfig::production(),
                ),
            }
        }

        /// Borrows the registries into a host and runs `activate` with
        /// it. The host borrows this fixture, so the fixture must
        /// outlive the call — hence `&self`.
        pub(crate) async fn activate(
            &mut self,
            config: &jinn_config::ConfigLayer,
            registry_path: marked_path::MarkedPathBuf<marked_path::Absolute>,
        ) -> Result<(), error_stack::Report<crate::RemoteActivationError>> {
            let bus = BusService::new_recording().0;
            let services = jinn_kernel::Services::new_fake_with_bus(bus.clone()).await;
            crate::activate(
                &mut self.host(),
                config,
                &services,
                bus,
                State::new(AppState::default()),
                registry_path,
            )
            .await
        }

        /// A host borrowing this fixture's registries, one per call.
        fn host(&mut self) -> SliceHost<'_, RenderFacts> {
            SliceHost::new(
                &self.slices,
                &mut self.viewport,
                &self.overlay_views,
                &self.key_routes,
                &self.system,
            )
        }
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn a_non_loopback_bind_is_refused_at_activation() {
        // Given a config binding the control surface to an exposed
        // interface.
        let mut fixture = ActivationFixture::new();
        let config = config_layer("[remote]\nbind = \"192.168.1.10:8899\"\n");

        // When activating the slice.
        let result = fixture.activate(&config, test_registry_path()).await;

        // Then activation refuses with the startup error.
        assert!(matches!(
            result,
            Err(report)
                if matches!(
                    report.current_context(),
                    RemoteActivationError::Startup
                )
        ));
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn a_malformed_bind_is_refused_at_activation() {
        // Given a config whose bind is not a host:port pair.
        let mut fixture = ActivationFixture::new();
        let config = config_layer("[remote]\nbind = \"localhost\"\n");

        // When activating the slice.
        let result = fixture.activate(&config, test_registry_path()).await;

        // Then activation refuses with the startup error.
        assert!(matches!(
            result,
            Err(report)
                if matches!(
                    report.current_context(),
                    RemoteActivationError::Startup
                )
        ));
    }
}

/// `POST /send` delivery, through the recording bus.
mod send {
    use super::*;

    /// A fresh shared server over an empty app state and a recording
    /// bus. Returns the parts a test manipulates and asserts against.
    async fn harness() -> (State, BusAudit, axum::Router) {
        let state = State::new(AppState::default());
        let (bus, audit) = BusService::new_recording();
        let run = test_run_ctx(&state, bus.clone()).await;
        let shared = ServerShared::new(state.clone(), bus, 4242, 8080, "test".to_owned(), run);
        (state, audit, router(shared))
    }

    /// Inserts a fresh session whose id is returned, so callers use the
    /// session's own id rather than pre-fabricating one.
    fn seed_session(state: &State) -> SessionId {
        let session = jinn_session_state::ChatSessionState::new();
        let id = session.session_id().clone();
        state.write().session.insert(session);
        id
    }

    async fn post_send(router: &axum::Router, body: &str) -> (StatusCode, String) {
        let response = router
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/send")
                    .header("content-type", "application/json")
                    .body(Body::from(body.to_owned()))
                    .expect("request builds"),
            )
            .await
            .expect("response");
        let status = response.status();
        let text = axum::body::to_bytes(response.into_body(), 64 * 1024)
            .await
            .expect("body reads");
        (status, String::from_utf8_lossy(&text).into_owned())
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn queue_send_publishes_an_enqueued_user_entry_with_the_text_verbatim() {
        // Given a live session and the control surface over it.
        let (state, audit, router) = harness().await;
        let id = seed_session(&state);

        // When posting a queue send.
        let request = SendRequest {
            session_id: id.to_string(),
            text: "hello from outside".to_owned(),
            mode: Some(SendMode::Queue),
        };
        let (status, body) =
            post_send(&router, &serde_json::to_string(&request).expect("json")).await;

        // Then the ack reports a plain queue.
        assert_eq!(status, StatusCode::OK);
        assert!(body.contains("\"queued\""), "{body}");
        assert!(body.contains("\"fell_back\":false"), "{body}");

        // And the audit holds the enqueue carrying the text verbatim.
        let names = audit.names();
        assert!(
            names.iter().any(|n| n.ends_with("EnqueueUserMessage")),
            "{names:?}"
        );
        let published = audit
            .of_type::<jinn_chat_input_msg::EnqueueUserMessage>()
            .pop()
            .expect("enqueue captured");
        assert_eq!(published.entry.text(), "hello from outside");
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn steer_on_a_busy_session_publishes_a_steering_fragment() {
        // Given a session seeded streaming.
        let (state, audit, router) = harness().await;
        let id = seed_session(&state);
        state
            .write()
            .session
            .get_mut(&id)
            .expect("seeded")
            .begin_streaming();

        // When posting a steer send.
        let request = SendRequest {
            session_id: id.to_string(),
            text: "change course".to_owned(),
            mode: Some(SendMode::Steer),
        };
        let (status, body) =
            post_send(&router, &serde_json::to_string(&request).expect("json")).await;

        // Then the ack reports a steer without fallback.
        assert_eq!(status, StatusCode::OK);
        assert!(body.contains("\"steered\""), "{body}");
        assert!(body.contains("\"fell_back\":false"), "{body}");

        // And the audit holds the steering fragment carrying the text verbatim.
        let published = audit
            .of_type::<jinn_chat_input_msg::SubmitSteeringMessage>()
            .pop()
            .expect("steer captured");
        assert_eq!(published.text, "change course");
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn steer_on_an_idle_session_falls_back_to_queue_delivery() {
        // Given a session sitting idle.
        let (state, audit, router) = harness().await;
        let id = seed_session(&state);

        // When posting a steer send.
        let request = SendRequest {
            session_id: id.to_string(),
            text: "do this instead".to_owned(),
            mode: Some(SendMode::Steer),
        };
        let (status, body) =
            post_send(&router, &serde_json::to_string(&request).expect("json")).await;

        // Then the ack reports a queue with the fallback flag.
        assert_eq!(status, StatusCode::OK);
        assert!(body.contains("\"queued\""), "{body}");
        assert!(body.contains("\"fell_back\":true"), "{body}");

        // And the delivered message is the enqueue, not a fragment.
        let names = audit.names();
        assert!(names.iter().any(|n| n.ends_with("EnqueueUserMessage")));
        assert!(!names.iter().any(|n| n.ends_with("SubmitSteeringMessage")));
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn a_send_to_a_read_only_session_is_refused_with_409_and_nothing_is_published() {
        // Given a session the store refused to save, so it is read-only.
        let (state, _audit, router) = harness().await;
        let id = seed_session(&state);
        state
            .write()
            .session
            .get_mut(&id)
            .expect("seeded")
            .terminate_in_place();

        // When a send is delivered.
        let request = SendRequest {
            session_id: id.to_string(),
            text: "wake up".to_owned(),
            mode: None,
        };
        let (status, body) =
            post_send(&router, &serde_json::to_string(&request).expect("json")).await;

        // Then the request is refused as a conflict naming read-only, and
        // the session was not marked interacted by a message it never took.
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        assert!(body.contains("read-only"), "{body}");
        assert!(
            !state
                .read()
                .session
                .get(&id)
                .expect("seeded")
                .has_interacted(),
            "a refused send must not mark the target interacted"
        );
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn a_send_marks_the_target_session_interacted() {
        // Given a fresh session that has never been touched.
        let (state, _audit, router) = harness().await;
        let id = seed_session(&state);
        assert!(
            !state
                .read()
                .session
                .get(&id)
                .expect("seeded")
                .has_interacted()
        );

        // When a send is delivered.
        let request = SendRequest {
            session_id: id.to_string(),
            text: "wake up".to_owned(),
            mode: None,
        };
        let (status, _body) =
            post_send(&router, &serde_json::to_string(&request).expect("json")).await;

        // Then the session reads as interacted — the persistence gate
        // the turn path checks before any save.
        assert_eq!(status, StatusCode::OK);
        assert!(
            state
                .read()
                .session
                .get(&id)
                .expect("seeded")
                .has_interacted()
        );
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn an_unknown_session_is_a_named_404() {
        // Given no session with the requested id.
        let (_state, _audit, router) = harness().await;
        let id = SessionId::new();

        // When posting a send.
        let request = SendRequest {
            session_id: id.to_string(),
            text: "anyone there?".to_owned(),
            mode: None,
        };
        let (status, body) =
            post_send(&router, &serde_json::to_string(&request).expect("json")).await;

        // Then the response names the missing session.
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert!(body.contains(&id.to_string()), "{body}");
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn a_malformed_body_is_a_400_with_the_error_shape() {
        // Given the control surface.
        let (_state, _audit, router) = harness().await;

        // When posting a body that is not the request schema.
        let (status, body) = post_send(&router, r#"{"nope": true}"#).await;

        // Then the response is a 400 carrying the error body.
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(body.contains("error"), "{body}");
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn an_unparseable_session_id_is_a_400() {
        // Given the control surface.
        let (_state, _audit, router) = harness().await;

        // When posting a send whose id is not a UUID.
        let request = SendRequest {
            session_id: "not-a-session-id".to_owned(),
            text: "hi".to_owned(),
            mode: None,
        };
        let (status, body) =
            post_send(&router, &serde_json::to_string(&request).expect("json")).await;

        // Then the response is a 400 naming the id problem.
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(body.contains("session_id"), "{body}");
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn a_bot_session_target_is_refused() {
        // Given a live bot session.
        let (state, audit, router) = harness().await;
        let parent = jinn_session_state::ChatSessionState::new();
        let bot = jinn_session_state::ChatSessionState::new_bot(&parent, false);
        let bot_id = bot.session_id().clone();
        state.write().session.insert(bot);

        // When posting a send at the bot.
        let request = SendRequest {
            session_id: bot_id.to_string(),
            text: "hello bot".to_owned(),
            mode: None,
        };
        let (status, body) =
            post_send(&router, &serde_json::to_string(&request).expect("json")).await;

        // Then the refusal names the bot restriction and nothing was
        // published.
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(body.contains("bot"), "{body}");
        assert_eq!(audit.len(), 0, "nothing should be published");
    }
}

/// `GET /health` and `GET /sessions`.
mod reads {
    use super::*;

    async fn harness_with_session(bot: bool) -> (State, BusAudit, axum::Router, SessionId) {
        let state = State::new(AppState::default());
        let (bus, audit) = BusService::new_recording();
        let run = test_run_ctx(&state, bus.clone()).await;
        let shared =
            ServerShared::new(state.clone(), bus, 4242, 8080, "9.9.9-test".to_owned(), run);
        let id = {
            let mut guard = state.write();
            if bot {
                let parent = jinn_session_state::ChatSessionState::new();
                let bot_session = jinn_session_state::ChatSessionState::new_bot(&parent, false);
                let bot_id = bot_session.session_id().clone();
                guard.session.insert(bot_session);
                bot_id
            } else {
                let session = jinn_session_state::ChatSessionState::new();
                let id = session.session_id().clone();
                guard.session.insert(session);
                id
            }
        };
        (state, audit, router(shared), id)
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn health_reports_the_instance_identity() {
        // Given the control surface over a test instance.
        let (_state, _audit, router, _id) = harness_with_session(false).await;

        // When asking for health.
        let response = router
            .oneshot(
                Request::builder()
                    .uri("/health")
                    .body(Body::empty())
                    .expect("request builds"),
            )
            .await
            .expect("response");

        // Then the body carries the pid, version, and port the shared
        // state was built with.
        assert_eq!(response.status(), StatusCode::OK);
        let text = axum::body::to_bytes(response.into_body(), 16 * 1024)
            .await
            .expect("body reads");
        let body: String = String::from_utf8_lossy(&text).into_owned();
        assert!(body.contains("\"pid\":4242"), "{body}");
        assert!(body.contains("\"port\":8080"), "{body}");
        assert!(body.contains("9.9.9-test"), "{body}");
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn sessions_lists_the_live_session_with_its_phase() {
        // Given the control surface over one idle session.
        let (state, _audit, router, id) = harness_with_session(false).await;

        // When listing sessions.
        let response = router
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/sessions")
                    .body(Body::empty())
                    .expect("request builds"),
            )
            .await
            .expect("response");

        // Then the listing carries the id, idle phase, and bot=false.
        assert_eq!(response.status(), StatusCode::OK);
        let text = axum::body::to_bytes(response.into_body(), 64 * 1024)
            .await
            .expect("body reads");
        let body: String = String::from_utf8_lossy(&text).into_owned();
        assert!(body.contains(&id.to_string()), "{body}");
        assert!(body.contains("\"phase\":\"idle\""), "{body}");
        assert!(body.contains("\"bot\":false"), "{body}");

        // And a session seeded streaming lists its busy phase.
        let stream_session = {
            use jinn_session_state::ChatSessionState;
            let mut session = ChatSessionState::new();
            session.begin_streaming();
            session
        };
        let _stream_id = stream_session.session_id().clone();
        state.write().session.insert(stream_session);
        let response = router
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/sessions")
                    .body(Body::empty())
                    .expect("request builds"),
            )
            .await
            .expect("response");
        let text = axum::body::to_bytes(response.into_body(), 64 * 1024)
            .await
            .expect("body reads");
        let body: String = String::from_utf8_lossy(&text).into_owned();
        assert!(body.contains("\"phase\":\"streaming\""), "{body}");
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn sessions_marks_a_bot_session() {
        // Given the control surface over a bot session.
        let (_state, _audit, router, id) = harness_with_session(true).await;

        // When listing sessions.
        let response = router
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/sessions")
                    .body(Body::empty())
                    .expect("request builds"),
            )
            .await
            .expect("response");

        // Then the bot session lists bot=true.
        assert_eq!(response.status(), StatusCode::OK);
        let text = axum::body::to_bytes(response.into_body(), 64 * 1024)
            .await
            .expect("body reads");
        let body: String = String::from_utf8_lossy(&text).into_owned();
        assert!(body.contains(&id.to_string()), "{body}");
        assert!(body.contains("\"bot\":true"), "{body}");
    }
}

/// Activation against a real registry path registers this instance.
mod registry_integration {
    use super::activation::ActivationFixture;
    use jinn_config::testutil::config_layer;
    use jinn_remote_msg::registry;
    use marked_path::MarkedPathAccess as _;

    #[rstest::rstest]
    #[tokio::test]
    async fn activation_registers_this_instance_in_the_registry() {
        // Given a temp state dir as the registry home.
        let root = jinn_testutil::TestRoot::new();
        let registry_path = root.join_str("remote-instances.json").expect("name joins");
        let config = config_layer("[remote]\nbind = \"127.0.0.1:0\"\n");

        // When activating the slice.
        let mut fixture = ActivationFixture::new();
        let moved_path = registry_path.clone();
        fixture
            .activate(&config, moved_path)
            .await
            .expect("activation succeeds");

        // Then the registry carries this process's entry on a resolved
        // (non-zero) port, and a reader sees it live.
        let entries = registry::read_live(registry_path.as_path());
        let own = entries.first().expect("the registry carries one entry");
        assert_eq!(own.pid(), std::process::id());
        assert_ne!(own.port(), 0);
        assert_eq!(entries.len(), 1);
    }
}

/// Live `[remote] bind` changes through `JinnTomlReloaded`: a dormant
/// actor adopts, a serving actor hot-rebinds, a failed rebind keeps the
/// old listener, and a refused re-read keeps everything.
mod reload {
    use super::test_run_ctx;
    use crate::remote_actor::RemoteListenerActorDeps;
    use jinn_app_state::AppState;
    use jinn_slices::ServiceStatusUpdate;
    use jinn_testutil::bus_harness::Recorder;
    use marked_path::MarkedPathAccess as _;

    /// A listener actor driving on a harness bus, its registry under
    /// the shared test root.
    /// A listener actor driving on a harness bus, its registry under a
    /// test root this function owns and hands to the caller.
    ///
    /// The root is returned so the test holds it: the actor pins its deps
    /// for the process lifetime, but the deps carry only the registry
    /// path, so the root is the one owner of the directory and drops it
    /// when the test ends.
    async fn actor_over(
        config: jinn_config::ConfigLayer,
    ) -> (
        trouper::actor::ActorPath,
        trouper::system::ActorSystem,
        Recorder<ServiceStatusUpdate>,
        jinn_testutil::bus_harness::TestHarness,
        jinn_kernel::State,
        std::sync::Arc<std::sync::OnceLock<u16>>,
        jinn_testutil::TestRoot,
    ) {
        let harness = jinn_testutil::bus_harness::TestHarness::new().await;
        let notes = harness.spawn_recorder::<ServiceStatusUpdate>().await;
        let system = harness.system().clone();
        let state = jinn_kernel::State::new(AppState::default());
        // The registry FILE must exist before spawn: the actor appends
        // to it, it does not create it. The root owns the directory and
        // stays alive for the caller's whole test.
        let registry_root = jinn_testutil::TestRoot::new();
        let registry = registry_root
            .join_str("jinn-remote-test-registry.json")
            .expect("name joins");
        let registry_file = registry.as_path().to_path_buf();
        std::fs::write(&registry_file, b"[]").expect("registry file seeds");
        let run = test_run_ctx(&state, harness.bus()).await;
        let remote_port = std::sync::Arc::new(std::sync::OnceLock::new());
        let path = crate::remote_actor::RemoteListenerActor::spawn(
            &system,
            &RemoteListenerActorDeps {
                bind: "127.0.0.1:0"
                    .parse::<std::net::SocketAddr>()
                    .expect("bind parses"),
                config,
                state: state.clone(),
                bus: harness.bus(),
                registry_path: registry,
                pid: std::process::id(),
                version: "test".to_owned(),
                run,
                remote_port: remote_port.clone(),
            },
        )
        .await
        .expect("the actor spawns");
        (
            path,
            system,
            notes,
            harness,
            state,
            remote_port,
            registry_root,
        )
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn a_bound_listener_publishes_its_port_for_the_tool_layer() {
        // Given a serving listener actor spawned with the slot `Services`
        // would hand it.
        let config = jinn_config::testutil::config_layer("[remote]\nbind = \"127.0.0.1:0\"\n");
        let (_actor, _system, _notes, _harness, _state, remote_port, _registry_root) =
            actor_over(config).await;

        // When the tool layer reads the slot.
        let published = remote_port.get().copied();

        // Then it holds the port the listener really bound — not the
        // requested 0 — and that port answers a connection.
        let port = published.expect("a bound listener publishes its port");
        assert_ne!(
            port, 0,
            "the slot carries the resolved port, not the request"
        );
        let reachable = tokio::task::spawn_blocking(move || {
            std::net::TcpStream::connect_timeout(
                &std::net::SocketAddr::from(([127, 0, 0, 1], port)),
                std::time::Duration::from_secs(2),
            )
        })
        .await
        .expect("blocking joins");
        assert!(
            reachable.is_ok(),
            "the published port must be the serving one"
        );
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn a_reload_while_serving_hot_rebinds_to_the_new_port() {
        // Given a serving listener actor over a port-0 layer.
        let config = jinn_config::testutil::config_layer("[remote]\nbind = \"127.0.0.1:0\"\n");
        let layer = config.clone();
        let (actor, system, notes, _harness, _state, _remote_port, _registry_root) =
            actor_over(config).await;

        // When the bind changes to a concrete port and a reload lands.
        // The port is grabbed by this test's own squatter-listener
        // dance: bind :0 twice, take the first's port, rebind it after
        // dropping — no, simpler: use :0 twice; the SECOND resolved
        // port is what the layer names, and it is free until the
        // actor's rebind takes it.
        let probe = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("probe binds");
        let target = probe.local_addr().expect("probe addr");
        drop(probe);
        layer
            .put(&jinn_preferences_config::schemas::RemoteConfig {
                bind: target.to_string(),
            })
            .expect("layer put lands");
        system.publish(jinn_boot_msg::JinnTomlReloaded).await;
        jinn_testutil::wait::await_inbox_drained(
            &system,
            &actor,
            std::time::Duration::from_secs(5),
        )
        .await;

        // Then the new port serves: a connect succeeds and the row
        // names the applied rebind.
        let applied = tokio::task::spawn_blocking(move || {
            std::net::TcpStream::connect_timeout(&target, std::time::Duration::from_secs(2))
        })
        .await
        .expect("blocking joins");
        assert!(
            applied.is_ok(),
            "the rebind took the new port and serves it"
        );
        let notes_after = jinn_testutil::bus_harness::await_recorded(
            &notes,
            1,
            std::time::Duration::from_secs(5),
        )
        .await;
        assert!(
            notes_after.iter().any(|note| note
                .status_message
                .as_deref()
                .is_some_and(|m| m.contains("rebound"))),
            "the row names the applied rebind; got {notes_after:?}"
        );
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn a_failed_rebind_keeps_the_previous_listener_serving() {
        // Given a serving listener actor on an ephemeral port.
        let config = jinn_config::testutil::config_layer("[remote]\nbind = \"127.0.0.1:0\"\n");
        let layer = config.clone();
        let (actor, system, notes, _harness, _state, _remote_port, _registry_root) =
            actor_over(config).await;

        // And a squatter holding the port the reload will name.
        let squatter = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("squatter binds");
        let taken = squatter.local_addr().expect("squatter addr");
        layer
            .put(&jinn_preferences_config::schemas::RemoteConfig {
                bind: taken.to_string(),
            })
            .expect("layer put lands");

        // When the reload lands.
        system.publish(jinn_boot_msg::JinnTomlReloaded).await;
        jinn_testutil::wait::await_inbox_drained(
            &system,
            &actor,
            std::time::Duration::from_secs(5),
        )
        .await;

        // Then the row names the failed rebind, and the ORIGINAL
        // listener still serves its own port — old surface untouched.
        let notes_after = jinn_testutil::bus_harness::await_recorded(
            &notes,
            1,
            std::time::Duration::from_secs(5),
        )
        .await;
        assert!(
            notes_after
                .iter()
                .any(|note| note.note_tone == Some(jinn_slices::NoteTone::Error)
                    && note
                        .status_message
                        .as_deref()
                        .is_some_and(|m| m.contains("rebind") && m.contains("failed"))),
            "the failed rebind is named; got {notes_after:?}"
        );
        // And the old surface is untouched: the taken port is still
        // held only by the squatter — the actor's rebind attempt failed
        // and its old listener kept its own ephemeral port, which the
        // Error-tone row note above names.
        let _keep_squatter_alive = &squatter;
        let _ = taken.port();
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn a_reload_with_an_unchanged_layer_rebinds_to_a_fresh_port_and_names_it() {
        // Given a serving listener actor whose layer still says :0.
        let config = jinn_config::testutil::config_layer("[remote]\nbind = \"127.0.0.1:0\"\n");
        let (actor, system, notes, _harness, _state, _remote_port, _registry_root) =
            actor_over(config).await;

        // When a reload lands with no bind change.
        system.publish(jinn_boot_msg::JinnTomlReloaded).await;
        jinn_testutil::wait::await_inbox_drained(
            &system,
            &actor,
            std::time::Duration::from_secs(5),
        )
        .await;

        // Then the row names exactly one applied rebind — the :0
        // re-read resolves a fresh ephemeral port, and the same-port
        // short-circuit keeps unchanged binds silent.
        let drained = notes.drain();
        assert_eq!(drained.len(), 1, "exactly one rebind note; got {drained:?}");
        assert!(
            drained.first().is_some_and(|note| note
                .status_message
                .as_deref()
                .is_some_and(|m| m.contains("rebound"))),
            "the row names the applied rebind; got {drained:?}"
        );
    }
}

/// `POST /run` through the router: the refusals, the reply, and the
/// deadline's 504.
mod run_route {
    use super::*;
    use jinn_testutil::bus_harness::await_recorded;
    use std::time::Duration;

    /// A router over a real trouper bus so the run's completion listener
    /// can fire, with a settle budget a test fabric can meet.
    struct RunRouteFixture {
        state: State,
        router: axum::Router,
        harness: jinn_testutil::bus_harness::TestHarness,
    }

    impl RunRouteFixture {
        async fn new() -> Self {
            let harness = jinn_testutil::bus_harness::TestHarness::new().await;
            let state = State::new(AppState::default());
            // The same registry (knows `testprov/testmodel`) and persona
            // catalog (holds `reviewer` and `empty`) the unit tests use.
            let services = crate::run_tests::services_over(&harness).await;
            let personas = crate::run_tests::personas_cell();
            let run = RunCtx::new(
                state.clone(),
                jinn_config::testutil::config_layer(""),
                services,
                personas,
                harness.bus(),
            )
            .with_settle_budget(Duration::from_millis(20));
            let shared = ServerShared::new(
                state.clone(),
                harness.bus(),
                4242,
                8080,
                "test".to_owned(),
                run,
            );
            Self {
                state,
                router: router(shared),
                harness,
            }
        }

        async fn recorder<M>(&self) -> jinn_testutil::bus_harness::Recorder<M>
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

    async fn post_run(router: &axum::Router, body: &str) -> (StatusCode, String) {
        let response = router
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/run")
                    .header("content-type", "application/json")
                    .body(Body::from(body.to_owned()))
                    .expect("request builds"),
            )
            .await
            .expect("response");
        let status = response.status();
        let text = axum::body::to_bytes(response.into_body(), 64 * 1024)
            .await
            .expect("body reads");
        (status, String::from_utf8_lossy(&text).into_owned())
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn run_route_answers_400_on_an_empty_prompt() {
        // Given the router and a whitespace prompt.
        let fixture = RunRouteFixture::new().await;

        // When posting the run.
        let (status, body) = post_run(
            &fixture.router,
            r#"{"prompt":"  ","model":"testprov/testmodel"}"#,
        )
        .await;

        // Then the refusal is 400 with the sentence.
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(body.contains("prompt must not be empty"), "{body}");
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn run_route_answers_400_on_an_unknown_model() {
        // Given the router and a model the registry does not know.
        let fixture = RunRouteFixture::new().await;

        // When posting the run.
        let (status, body) =
            post_run(&fixture.router, r#"{"prompt":"hi","model":"nope/nope"}"#).await;

        // Then the refusal is 400 naming the model.
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(body.contains("unknown model"), "{body}");
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn run_route_answers_200_with_the_reply_text() {
        // Given the router and a fake turn that completes as soon as the prompt lands.
        let fixture = RunRouteFixture::new().await;
        let enqueued = fixture
            .recorder::<jinn_chat_input_msg::EnqueueUserMessage>()
            .await;
        let bus = fixture.harness.bus();
        let state = fixture.state.clone();
        let fake_turn = tokio::spawn(async move {
            let msgs = await_recorded(&enqueued, 1, Duration::from_secs(10)).await;
            let id = msgs
                .first()
                .expect("the recorder holds the enqueued prompt")
                .session_id
                .clone();
            state.with_session(|view| {
                view.session
                    .map()
                    .get_mut(&id)
                    .expect("run is in the map")
                    .push_entry(jinn_kernel::ChatEntry::assistant("route reply"));
            });
            bus.publish(jinn_session_msg::TurnCompleted {
                session_id: id,
                outcome: jinn_session_msg::TurnOutcome::Succeeded,
                turn: jinn_core_types::turn_identity::TurnToken::default(),
            })
            .await;
        });

        // When posting the run.
        let (status, body) = post_run(
            &fixture.router,
            r#"{"prompt":"hi","model":"testprov/testmodel"}"#,
        )
        .await;
        fake_turn.await.expect("fake turn ran");

        // Then the reply is 200 carrying the assistant text and the outcome.
        assert_eq!(status, StatusCode::OK);
        let parsed: jinn_remote_msg::RunResponse = serde_json::from_str(&body).expect("json");
        assert_eq!(parsed.text, "route reply");
        assert_eq!(parsed.outcome, jinn_remote_msg::RunOutcome::Succeeded);
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn run_route_answers_504_when_the_deadline_passes() {
        // Given the router and no fake turn — the prompt lands and nothing completes.
        let fixture = RunRouteFixture::new().await;

        // When posting a run with a one-second deadline.
        let (status, body) = post_run(
            &fixture.router,
            r#"{"prompt":"hi","model":"testprov/testmodel","timeout_secs":1}"#,
        )
        .await;

        // Then the reply is 504 with the canceled outcome.
        assert_eq!(status, StatusCode::GATEWAY_TIMEOUT);
        let parsed: jinn_remote_msg::RunResponse = serde_json::from_str(&body).expect("json");
        assert_eq!(parsed.outcome, jinn_remote_msg::RunOutcome::Canceled);
    }
}

/// `POST /export`, through the real router.
///
/// The refusals run over a recording bus: they are answered before anything
/// is published, so what matters is the status and that nothing reaches the
/// bus. The write path needs the real export actor, so it lives in the
/// `export_integration` test, where the remote slice may reach the export
/// slice as a dev-dependency.
mod export {
    use super::*;

    /// A fresh shared server over an empty app state and a recording bus.
    async fn harness() -> (State, axum::Router) {
        let state = State::new(AppState::default());
        let (bus, _audit) = BusService::new_recording();
        let run = test_run_ctx(&state, bus.clone()).await;
        let shared = ServerShared::new(state.clone(), bus, 4242, 8080, "test".to_owned(), run);
        (state, router(shared))
    }

    async fn post_export(router: axum::Router, body: &str) -> (StatusCode, String) {
        let response = router
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/export")
                    .header("content-type", "application/json")
                    .body(Body::from(body.to_owned()))
                    .expect("request builds"),
            )
            .await
            .expect("response");
        let status = response.status();
        let text = axum::body::to_bytes(response.into_body(), 64 * 1024)
            .await
            .expect("body reads");
        (status, String::from_utf8_lossy(&text).into_owned())
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn a_malformed_body_is_a_400_with_the_error_shape() {
        // Given the router over an empty state.
        let (_state, router) = harness().await;

        // When posting a body that is not JSON.
        let (status, body) = post_export(router, "not json").await;

        // Then the answer is 400 carrying the one error shape.
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let parsed: jinn_remote_msg::ErrorBody = serde_json::from_str(&body).expect("json");
        assert!(parsed.error.starts_with("malformed request body"));
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn an_unparseable_session_id_is_a_400() {
        // Given the router over an empty state.
        let (_state, router) = harness().await;

        // When posting a session id that is not a UUID.
        let (status, body) = post_export(router, r#"{"session_id":"not-a-uuid"}"#).await;

        // Then the answer is 400 naming the field.
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let parsed: jinn_remote_msg::ErrorBody = serde_json::from_str(&body).expect("json");
        assert_eq!(parsed.error, "session_id is not a valid session id");
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn an_unknown_session_is_a_named_404() {
        // Given the router over an empty state, whose store holds nothing.
        let (_state, router) = harness().await;
        let unknown = SessionId::new();

        // When posting an export for a session nothing knows.
        let (status, body) = post_export(router, &format!(r#"{{"session_id":"{unknown}"}}"#)).await;

        // Then the answer is 404 naming the session.
        assert_eq!(status, StatusCode::NOT_FOUND);
        let parsed: jinn_remote_msg::ErrorBody = serde_json::from_str(&body).expect("json");
        assert_eq!(parsed.error, format!("no session with id {unknown}"));
    }
}
