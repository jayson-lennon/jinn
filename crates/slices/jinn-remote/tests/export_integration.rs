//! The `/export` write path end to end: the real router on an ephemeral
//! port, over a real trouper bus, with the real export actor behind it.
//!
//! The route tests in `remote_tests.rs` cover the refusals over a recording
//! bus. This tier is for everything that needs the file to exist: a loaded
//! session, a session only the store holds, the default name, a relative
//! destination, and an extension with no renderer.
//!
//! One rule the fixture encodes: the router and the export actor share one
//! bus, because the route publishes the command and awaits the actor's
//! answer on it.

#![allow(
    clippy::expect_used,
    reason = "test assertions need expect to state what went wrong"
)]

use std::sync::Arc;

/// Installs the rustls crypto provider in this test binary. reqwest is
/// built with `rustls-no-provider`, so without a process-wide default every
/// `reqwest::Client` panics with "No provider set" at construction.
#[ctor::ctor]
fn install_rustls_provider_for_tests() {
    let _ = rustls::crypto::ring::default_provider().install_default();
}

use axum::http::StatusCode;
use jinn_app_state::AppState;
use jinn_config::testutil::config_layer;
use jinn_core_types::SessionId;
use jinn_export::export_actor::ExportActor;
use jinn_export::export_actor::ExportActorDeps;
use jinn_kernel::State;
use jinn_kernel::TestServices;
use jinn_persona_msg::Personas;
use jinn_persona_msg::personas_slot;
use jinn_remote::run::RunCtx;
use jinn_remote::server::ServerShared;
use jinn_remote::server::router;
use jinn_remote_msg::ErrorBody;
use jinn_remote_msg::ExportResponse;
use jinn_session_state::ChatSessionState;
use jinn_session_state::SessionSnapshot;
use jinn_session_state::SessionStore;
use jinn_session_state::SessionStoreError;
use jinn_session_state::SessionStoreService;
use jinn_slices::Slices;
use jinn_testutil::bus_harness::TestHarness;
use jinn_testutil::tempdir;
use marked_path::Absolute;
use marked_path::MarkedPathAccess as _;
use marked_path::MarkedPathBuf;

/// A store holding one optional snapshot and counting every write, so a
/// test can assert an export left the store alone.
#[derive(Default)]
struct FakeStore {
    snapshot: parking_lot::Mutex<Option<SessionSnapshot>>,
    writes: Arc<std::sync::atomic::AtomicUsize>,
}

#[async_trait::async_trait]
impl SessionStore for FakeStore {
    fn name(&self) -> &'static str {
        "export-integration-fake"
    }

    async fn save(
        &self,
        _snapshot: &SessionSnapshot,
    ) -> Result<(), error_stack::Report<SessionStoreError>> {
        self.writes
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(())
    }

    async fn set_archived(
        &self,
        _session_id: &SessionId,
        _archived: bool,
    ) -> Result<(), error_stack::Report<SessionStoreError>> {
        self.writes
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(())
    }

    async fn load_session(
        &self,
        _session_id: &SessionId,
    ) -> Result<Option<SessionSnapshot>, error_stack::Report<SessionStoreError>> {
        Ok(self.snapshot.lock().clone())
    }

    async fn load_unarchived_summaries(
        &self,
    ) -> Result<Vec<jinn_session_store_msg::SessionSummary>, error_stack::Report<SessionStoreError>>
    {
        Ok(Vec::new())
    }

    async fn dirty_session_ids(
        &self,
    ) -> Result<Vec<SessionId>, error_stack::Report<SessionStoreError>> {
        Ok(Vec::new())
    }

    async fn load_summaries(
        &self,
    ) -> Result<Vec<jinn_session_store_msg::SessionSummary>, error_stack::Report<SessionStoreError>>
    {
        Ok(Vec::new())
    }

    async fn delete(
        &self,
        _session_id: &SessionId,
    ) -> Result<(), error_stack::Report<SessionStoreError>> {
        Ok(())
    }

    async fn fork(
        &self,
        _source_session_id: &SessionId,
        _at_ordinal: usize,
    ) -> Result<SessionId, error_stack::Report<SessionStoreError>> {
        Ok(SessionId::new())
    }

    async fn set_archived_many(
        &self,
        _session_ids: &[SessionId],
        _archived: bool,
    ) -> Result<(), error_stack::Report<SessionStoreError>> {
        Ok(())
    }

    async fn set_in_library(
        &self,
        _session_id: &SessionId,
        _in_library: bool,
    ) -> Result<(), error_stack::Report<SessionStoreError>> {
        Ok(())
    }

    async fn reindex_session_chunk(
        &self,
        _session_id: &SessionId,
        _max_entries: usize,
    ) -> Result<bool, error_stack::Report<SessionStoreError>> {
        Ok(false)
    }

    async fn pending_dirty_count(&self) -> Result<usize, error_stack::Report<SessionStoreError>> {
        Ok(0)
    }

    async fn search(
        &self,
        _params: jinn_session_store_msg::SearchParams,
    ) -> Result<jinn_session_store_msg::SearchOutcome, error_stack::Report<SessionStoreError>> {
        Err(error_stack::Report::new(SessionStoreError))
    }

    async fn fetch_window(
        &self,
        _session_id: &SessionId,
        _anchor: &jinn_core_types::ChatEntryId,
        _context: usize,
    ) -> Result<
        Option<jinn_session_store_msg::TranscriptWindow>,
        error_stack::Report<SessionStoreError>,
    > {
        Ok(None)
    }

    async fn fetch_tail(
        &self,
        _session_id: &SessionId,
        _limit: usize,
    ) -> Result<
        Option<jinn_session_store_msg::TranscriptWindow>,
        error_stack::Report<SessionStoreError>,
    > {
        Ok(None)
    }

    async fn shutdown(&self) -> Result<(), error_stack::Report<SessionStoreError>> {
        Ok(())
    }
}

/// The whole fixture: the live state, the write counter, the base URL.
struct Server {
    base_url: String,
    state: State,
    store_writes: Arc<std::sync::atomic::AtomicUsize>,
    _harness: TestHarness,
    _serve: tokio::task::JoinHandle<()>,
}

impl Server {
    /// Boots the real router over a real trouper bus on `127.0.0.1:0`,
    /// with the real export actor spawned on that bus.
    async fn boot(app: AppState, store: FakeStore) -> Self {
        let harness = TestHarness::new().await;
        let store_writes = Arc::clone(&store.writes);
        let services = {
            let mut services = TestServices::builder()
                .session_store(SessionStoreService::new(Arc::new(store)))
                .with_bus(harness.bus())
                .build();
            services.trouper_system = harness.system().clone();
            services
        };
        let state = State::new(app);
        let personas = {
            let slices = Slices::new();
            slices
                .register::<Personas>(personas_slot(), Personas::default())
                .expect("slot is free")
        };
        let run = RunCtx::new(
            state.clone(),
            config_layer(""),
            services.clone(),
            personas,
            harness.bus(),
        );
        let shared = ServerShared::new(
            state.clone(),
            harness.bus(),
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
        let _ = ExportActor::spawn(
            harness.system(),
            ExportActorDeps {
                state: state.clone(),
                services,
            },
        );
        let serve = tokio::spawn(async move {
            if let Err(e) = axum::serve(listener, app).await {
                tracing::warn!("test /export server ended: {e}");
            }
        });
        Self {
            base_url: format!("http://127.0.0.1:{port}"),
            state,
            store_writes,
            _harness: harness,
            _serve: serve,
        }
    }

    /// One `POST /export`, answering status and the decoded reply on 200.
    async fn export(
        &self,
        body: serde_json::Value,
    ) -> (StatusCode, Option<ExportResponse>, String) {
        let client = reqwest::Client::new();
        let response = client
            .post(format!("{}/export", self.base_url))
            .json(&body)
            .send()
            .await
            .expect("request reaches the router");
        let status = StatusCode::from_u16(response.status().as_u16()).expect("status maps");
        let text = response.text().await.expect("body reads");
        let reply = serde_json::from_str::<ExportResponse>(&text).ok();
        let sentence =
            serde_json::from_str::<ErrorBody>(&text).map_or_else(|_| text.clone(), |e| e.error);
        (status, reply, sentence)
    }
}

/// A snapshot of a fresh session whose cwd is `dir`.
fn stored_snapshot(dir: &MarkedPathBuf<Absolute>) -> SessionSnapshot {
    let mut session = ChatSessionState::new();
    session.set_cwd(dir.clone());
    session.capture_snapshot()
}

/// A fresh session loaded in `app`, whose cwd is `dir`; returns its id.
fn load_session(app: &mut AppState, dir: &MarkedPathBuf<Absolute>) -> SessionId {
    let mut session = ChatSessionState::new();
    session.set_cwd(dir.clone());
    let id = session.session_id().clone();
    app.session.insert(session);
    app.session.set_active(id.clone());
    id
}

#[rstest::rstest]
#[tokio::test]
async fn a_loaded_session_exports_to_the_named_absolute_path() {
    // Given a loaded session and a destination in a temp dir.
    let dir = tempdir();
    let mut app = AppState::default();
    let session_id = load_session(&mut app, &dir.path);
    let target = dir
        .path
        .join("out.html")
        .expect("temp root joins a bare name");
    let server = Server::boot(app, FakeStore::default()).await;

    // When posting an export naming that destination.
    let (status, reply, sentence) = server
        .export(serde_json::json!({
            "session_id": session_id.to_string(),
            "path": target.to_string(),
        }))
        .await;

    // Then the answer is 200 naming the written file.
    assert_eq!(status, StatusCode::OK, "{sentence}");
    let path = reply.expect("a 200 carries the reply").path;
    assert_eq!(path, target.to_string());
    // And the file exists.
    assert!(target.exists(), "no file was written");
}

#[rstest::rstest]
#[tokio::test]
async fn an_absent_path_writes_the_default_name_in_the_session_cwd() {
    // Given a loaded session whose cwd is an empty temp dir.
    let dir = tempdir();
    let mut app = AppState::default();
    let session_id = load_session(&mut app, &dir.path);
    let server = Server::boot(app, FakeStore::default()).await;

    // When posting an export with no path.
    let (status, reply, sentence) = server
        .export(serde_json::json!({ "session_id": session_id.to_string() }))
        .await;

    // Then the written file is the default name in that cwd.
    assert_eq!(status, StatusCode::OK, "{sentence}");
    let path = reply.expect("a 200 carries the reply").path;
    let expected = dir
        .path
        .join("chat-export.html")
        .expect("temp root joins a bare name");
    assert_eq!(path, expected.to_string());
}

#[rstest::rstest]
#[tokio::test]
async fn a_relative_path_is_resolved_against_the_session_cwd() {
    // Given a loaded session whose cwd is a temp dir, with a `notes/` subdirectory
    // for the destination to land in (the export writes the file; it does not
    // create missing parent directories).
    let dir = tempdir();
    let notes = dir.path.join("notes").expect("temp root joins a bare name");
    std::fs::create_dir_all(notes.as_path()).expect("notes/ exists");
    let mut app = AppState::default();
    let session_id = load_session(&mut app, &dir.path);
    let server = Server::boot(app, FakeStore::default()).await;

    // When posting an export with a relative destination under it.
    let (status, reply, sentence) = server
        .export(serde_json::json!({
            "session_id": session_id.to_string(),
            "path": "notes/chat.md",
        }))
        .await;

    // Then the written file is under the session's cwd.
    assert_eq!(status, StatusCode::OK, "{sentence}");
    let path = reply.expect("a 200 carries the reply").path;
    let expected = dir
        .path
        .join("notes/chat.md")
        .expect("temp root joins a bare name");
    assert_eq!(path, expected.to_string());
}

#[rstest::rstest]
#[tokio::test]
async fn a_stored_session_exports_without_being_loaded_or_written_back() {
    // Given a session only the store holds — live state is empty.
    let dir = tempdir();
    let snapshot = stored_snapshot(&dir.path);
    let session_id = snapshot.session_id().clone();
    let server = Server::boot(
        AppState::default(),
        FakeStore {
            snapshot: parking_lot::Mutex::new(Some(snapshot)),
            ..FakeStore::default()
        },
    )
    .await;
    let target = dir
        .path
        .join("out.html")
        .expect("temp root joins a bare name");

    // When posting an export for that stored session.
    let (status, reply, sentence) = server
        .export(serde_json::json!({
            "session_id": session_id.to_string(),
            "path": target.to_string(),
        }))
        .await;

    // Then the file is written from the stored snapshot.
    assert_eq!(status, StatusCode::OK, "{sentence}");
    assert_eq!(
        reply.expect("a 200 carries the reply").path,
        target.to_string()
    );
    assert!(
        target.exists(),
        "no file was written for the stored session"
    );
    // And the session was never loaded into live state by the export: a
    // route-driven export pushes no chat notice, so there is nothing to
    // materialize the session for. Settled first, so a push that was merely
    // still in flight would be caught rather than raced past.
    tokio::time::sleep(std::time::Duration::from_millis(150)).await;
    assert!(
        server.state.read().session.get(&session_id).is_none(),
        "the export brought the stored session into live state"
    );
    // And nothing was written back to the store.
    assert_eq!(
        server
            .store_writes
            .load(std::sync::atomic::Ordering::SeqCst),
        0
    );
}

#[rstest::rstest]
#[tokio::test]
async fn an_unsupported_extension_is_a_400_naming_the_supported_set() {
    // Given a loaded session.
    let dir = tempdir();
    let mut app = AppState::default();
    let session_id = load_session(&mut app, &dir.path);
    let server = Server::boot(app, FakeStore::default()).await;

    // When posting an export to an extension with no renderer.
    let (status, _reply, sentence) = server
        .export(serde_json::json!({
            "session_id": session_id.to_string(),
            "path": "chat.txt",
        }))
        .await;

    // Then the answer is 400 carrying the export slice's sentence.
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(
        sentence.starts_with("no exporter for .txt"),
        "was: {sentence}"
    );
}
