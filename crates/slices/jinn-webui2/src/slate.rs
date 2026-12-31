//! The slate routes: a session's artifact served at `/slate/<session-id>`
//! with the slate layer injected, the page's own socket, and the files
//! under the artifact's directory.
//!
//! The web UI listener serves three slate routes beside its own:
//!
//! - `GET /slate/{session}` — the artifact, read fresh on every request,
//!   with a `<base>`, the slate stylesheet, and the slate script injected
//!   before `</head>`. The `<base>` points at the session's directory
//!   route, so the page's relative siblings resolve under it, and its
//!   `/vendor/` libraries resolve on this origin through the vendor
//!   route's canvas fall-through. The file on disk is never touched.
//! - `GET /slate/{session}/ws` — the page's socket. It is **not** the web
//!   UI's `/ws`: it carries only [`SlateFrame`]s — a reload for this
//!   artifact, the owning session's phase, the answer to a Build — and
//!   reads only [`SlateClientFrame`]s. Nothing from any transcript rides
//!   here, so a slate never receives another session's facts.
//! - `GET /slate/{session}/{*path}` — a file under the artifact's
//!   directory, resolved through the canvas server's own traversal guard.
//!
//! A session with no slate answers 404 with the sentence that names the
//! fix. A session not in memory is loaded, not activated: opening a slate
//! must never switch the session the user is viewing.

use std::sync::Arc;

use axum::extract::Path as AxPath;
use axum::extract::State as AxumState;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::http::{StatusCode, Uri, header};
use axum::response::{Html, IntoResponse, Response};
use futures::{SinkExt as _, StreamExt as _};
use jinn_kernel::common::actor_deps::BusPublish as _;
use jinn_slate_msg::{SlateClientFrame, SlateFrame};
use marked_path::MarkedPathAccess as _;

use crate::server::ServerShared;

/// The slate layer's script, injected into every slate page.
const SLATE_JS: &str = include_str!("../templates/slate/slate.js");
/// The slate layer's stylesheet, injected into every slate page.
const SLATE_CSS: &str = include_str!("../templates/slate/slate.css");

/// The route every slate page is served under.
pub const SLATE_ROUTE: &str = "/slate/{session}";
/// The page's own socket, under the page's route.
pub const SLATE_WS_ROUTE: &str = "/slate/{session}/ws";
/// A file under the artifact's directory, under the page's route.
pub const SLATE_FILE_ROUTE: &str = "/slate/{session}/{*path}";
/// The slate layer's own two static files, at a fixed path.
pub const SLATE_STATIC_ROUTE: &str = "/slate-static/{name}";

/// What is injected before `</head>`: the `<base>` so relative URLs
/// resolve under the session's directory route, the stylesheet, and the
/// script. The session id rides on the script tag as a data attribute so
/// the page never has to parse its own URL to learn it.
fn injection(session_id: &str, html: &[u8]) -> String {
    let viewport = if has_viewport_meta(html) {
        ""
    } else {
        // A phone lays a page out at a virtual 980px unless it says
        // otherwise, and zooms out to fit — which makes the bar a tiny
        // strip in the middle of the screen. The layer's controls need
        // the real viewport; a page that sets its own meta keeps it.
        "<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n"
    };
    format!(
        "{viewport}<base href=\"/slate/{session_id}/\">\n\
         <link rel=\"stylesheet\" href=\"/slate-static/slate.css\">\n\
         <script defer src=\"/slate-static/slate.js\" data-slate-session=\"{session_id}\"></script>"
    )
}

/// Whether the page declares its own viewport: a `<meta>` whose `name`
/// is `viewport`, in either attribute order and either quote style, in
/// the head or anywhere before the layer's own injection.
fn has_viewport_meta(html: &[u8]) -> bool {
    let body = String::from_utf8_lossy(html);
    let head = body.split("</head>").next().unwrap_or(&body);
    let lower = head.to_ascii_lowercase();
    lower
        .match_indices("<meta")
        .filter_map(|(i, _)| lower.get(i..)?.split_once('>'))
        .any(|(tag, _)| {
            tag.split_whitespace().any(|a| {
                a.strip_prefix("name=")
                    .is_some_and(|v| v.trim_matches(['"', '\'']).eq_ignore_ascii_case("viewport"))
            })
        })
}

/// Answers one of the slate layer's two static files by name.
pub(crate) async fn slate_static(
    AxumState(_shared): AxumState<Arc<ServerShared>>,
    uri: Uri,
) -> Response {
    let name = uri.path().trim_start_matches("/slate-static/");
    match name {
        "slate.js" => (
            [(header::CONTENT_TYPE, "text/javascript; charset=utf-8")],
            SLATE_JS,
        )
            .into_response(),
        "slate.css" => (
            [(header::CONTENT_TYPE, "text/css; charset=utf-8")],
            SLATE_CSS,
        )
            .into_response(),
        _ => StatusCode::NOT_FOUND.into_response(),
    }
}

/// `GET /slate/{session}` — the artifact with the slate layer injected.
///
/// Read fresh on every request so an edit lands on the next load without
/// a re-serve. A session with no slate is a 404 naming the fix; a session
/// not in memory is loaded, not activated.
pub(crate) async fn page(
    AxumState(shared): AxumState<Arc<ServerShared>>,
    AxPath(session_id): AxPath<String>,
) -> Response {
    let session = match parse_session(&session_id) {
        Ok(session) => session,
        Err(response) => return *response,
    };
    load_if_absent(&shared, &session).await;

    let Some(record) = ensure_served(&shared, &session).await else {
        return (
            StatusCode::NOT_FOUND,
            "this session has no slate; ask the agent to serve one with the slate tool\n",
        )
            .into_response();
    };

    let path = record.artifact.to_path_buf();
    let bytes = match tokio::task::spawn_blocking(move || std::fs::read(&path)).await {
        Ok(Ok(bytes)) => bytes,
        Ok(Err(e)) => {
            return (
                StatusCode::NOT_FOUND,
                format!("slate artifact unreadable: {e}\n"),
            )
                .into_response();
        }
        Err(join) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("slate artifact read failed: {join}\n"),
            )
                .into_response();
        }
    };

    let html = jinn_canvas::server::inject_reload_snippet(&bytes, &injection(&session_id, &bytes));
    ([(header::CACHE_CONTROL, "no-cache")], Html(html)).into_response()
}

/// `GET /slate/{session}/ws` — the page's socket.
pub(crate) async fn ws(
    ws: WebSocketUpgrade,
    AxumState(shared): AxumState<Arc<ServerShared>>,
    AxPath(session_id): AxPath<String>,
) -> Response {
    let session = match parse_session(&session_id) {
        Ok(session) => session,
        Err(response) => return *response,
    };
    let Some(record) = ensure_served(&shared, &session).await else {
        return (StatusCode::NOT_FOUND, "this session has no slate\n").into_response();
    };
    ws.on_upgrade(move |socket| ws_loop(socket, shared, session, record.reload_tx))
}

/// One slate connection's life: relay reloads and the owning session's
/// phase to the page; read only Builds.
///
/// The page's pushes wait on a channel the outbound actor writes, the
/// same way the web UI's own connections do, so a stalled browser fills a
/// queue instead of blocking the dispatch that produced the frame.
async fn ws_loop(
    socket: WebSocket,
    shared: Arc<ServerShared>,
    session: jinn_core_types::SessionId,
    reload_tx: tokio::sync::broadcast::Sender<()>,
) {
    let (mut sink, mut stream) = socket.split();
    let (_id, mut pushed, _guard) = shared
        .outbound
        .slate_connections()
        .register_for(session.clone());
    let mut reloads = reload_tx.subscribe();

    // The current phase goes out at once so the pill never waits for a
    // change to learn where the session stands. The page asks for it
    // again on open (`Hello`), so the two agree.
    if sink
        .send(text_of(&current_phase(&shared.outbound, &session)))
        .await
        .is_err()
    {
        return;
    }

    loop {
        tokio::select! {
            reload = reloads.recv() => {
                if reload.is_err() {
                    break;
                }
                if sink.send(text_of(&SlateFrame::Reload)).await.is_err() {
                    break;
                }
            }
            Some(frame) = pushed.recv() => {
                if sink.send(text_of(&frame)).await.is_err() {
                    break;
                }
            }
            inbound = stream.next() => {
                let Some(Ok(Message::Text(text))) = inbound else {
                    break;
                };
                let reply = match serde_json::from_str::<SlateClientFrame>(&text) {
                    Ok(SlateClientFrame::Build { text }) => {
                        crate::actions::slate_build(&shared.outbound, &session, text).await
                    }
                    Ok(SlateClientFrame::Hello) => current_phase(&shared.outbound, &session),
                    Err(e) => SlateFrame::Error {
                        error: format!("this socket accepts only a build frame: {e}"),
                    },
                };
                if sink.send(text_of(&reply)).await.is_err() {
                    break;
                }
            }
        }
    }
}

/// The session's phase right now, as the frame a page resolves a
/// restored Build from: a page in `waiting` that reads `idle` here is done.
fn current_phase(
    out: &crate::outbound::OutboundHandle,
    session: &jinn_core_types::SessionId,
) -> SlateFrame {
    let guard = out.state().read();
    let phase = guard
        .session
        .get(session)
        .map(|s| (s.phase(), s.queue_len()));
    drop(guard);
    match phase {
        Some((phase, queue_len)) => SlateFrame::Phase { phase, queue_len },
        // Not in memory: nothing is running for it, which is idle.
        None => SlateFrame::Phase {
            phase: jinn_slices::PhaseView::Idle,
            queue_len: 0,
        },
    }
}

/// The error frame's own text, which always encodes: a static tag and
/// one string.
const ERROR_FRAME_PREFIX: &str = "{\"type\":\"error\",\"error\":";

/// A frame as the wire's text.
fn text_of(frame: &SlateFrame) -> Message {
    let text = serde_json::to_string(frame).unwrap_or_else(|e| {
        format!(
            "{ERROR_FRAME_PREFIX}{}",
            serde_json::json!(format!("frame failed to encode: {e}"))
        )
    });
    Message::Text(text.into())
}

/// `GET /slate/{session}/{*path}` — a file under the artifact's
/// directory, through the canvas server's traversal guard.
pub(crate) async fn file(
    AxumState(shared): AxumState<Arc<ServerShared>>,
    AxPath((session_id, path)): AxPath<(String, String)>,
) -> Response {
    let session = match parse_session(&session_id) {
        Ok(session) => session,
        Err(response) => return *response,
    };
    let Some(record) = shared.slate_registry.get(&session) else {
        return (StatusCode::NOT_FOUND, "this session has no slate\n").into_response();
    };
    let Some(root) = record.artifact.parent() else {
        return StatusCode::NOT_FOUND.into_response();
    };
    // `path` is the part under the artifact's directory, as the route
    // captured it; the guard wants it spelled from `/`.
    jinn_canvas::root_files::serve_from_root(root.to_owned(), format!("/{path}")).await
}

/// The session id every slate route parses, or the 400 naming it.
///
/// Boxed: a `Response` is large enough that returning it by value from
/// every route's parse would make each `Result` carry the whole thing.
fn parse_session(session_id: &str) -> Result<jinn_core_types::SessionId, Box<Response>> {
    jinn_core_types::SessionId::try_from_string(session_id).ok_or_else(|| {
        Box::new(
            (
                StatusCode::BAD_REQUEST,
                "malformed session id in /slate/<session-id>\n",
            )
                .into_response(),
        )
    })
}

/// Loads a session that is not in memory — without activating it.
///
/// The store actor reads it from disk and unarchives it; the active
/// session is untouched, so opening a slate never switches what the web
/// UI is viewing.
/// The session's served slate, bringing a bound one back first when it
/// is not served yet.
///
/// A `slate` serve binds the artifact to the session durably, and the
/// slate actor re-serves that binding when the session *activates*. A
/// page can be opened for a session that was never activated — a fresh
/// boot hydrates every unarchived session into memory without announcing
/// any of them — and then no activation ever comes: the registry stays
/// empty and the page would 404 for good. So the page asks: the binding
/// is read from the session's blob, and the slate actor is asked to
/// serve it (which arms the watcher and re-binds, exactly as the tool
/// path does). `None` when the session has no binding to serve.
async fn ensure_served(
    shared: &ServerShared,
    session: &jinn_core_types::SessionId,
) -> Option<jinn_slate_msg::SlateRecord> {
    if let Some(record) = shared.slate_registry.get(session) {
        return Some(record);
    }
    let bound = {
        let guard = shared.outbound.state().read();
        guard
            .session
            .get(session)
            .and_then(|s| {
                s.blobs()
                    .get(jinn_session_store_msg::SESSION_SLATE_BLOB_KEY)
                    .cloned()
            })
            .and_then(|v| {
                v.get("artifact")
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_owned)
            })
    };
    let artifact = bound?;
    let handle = shared
        .outbound
        .services()
        .slate_server
        .get()
        .map(std::sync::Arc::clone)?;
    match handle.serve(session.clone(), artifact).await {
        Ok(outcome) if outcome.ok => shared.slate_registry.get(session),
        Ok(outcome) => {
            tracing::warn!(
                session_id = %session,
                error = %outcome.error,
                "webui: a bound slate could not be served for a page"
            );
            None
        }
        Err(error) => {
            tracing::warn!(
                session_id = %session,
                error = ?error,
                "webui: the slate actor did not answer a bound-slate serve"
            );
            None
        }
    }
}

async fn load_if_absent(shared: &ServerShared, session: &jinn_core_types::SessionId) {
    let in_memory = shared
        .outbound
        .state()
        .read()
        .session
        .get(session)
        .is_some();
    if !in_memory {
        shared
            .outbound
            .publish(jinn_session_store_msg::SessionLoadRequested {
                session_id: session.clone(),
                content_width: None,
            })
            .await;
    }
}

#[cfg(test)]
mod tests {
    #![allow(
        clippy::expect_used,
        clippy::indexing_slicing,
        reason = "test assertions need expect"
    )]

    use std::sync::Arc;

    use axum::body::to_bytes;
    use axum::http::header;
    use tower::ServiceExt as _;

    use super::*;
    use crate::server::ServerShared;

    /// A shared server, as the attachment route tests build one.
    fn shared() -> Arc<ServerShared> {
        crate::server::attachment_route_tests::shared()
    }

    async fn get(shared: &Arc<ServerShared>, path: &str) -> Response {
        crate::server::router(shared.clone())
            .oneshot(
                axum::http::Request::builder()
                    .uri(path)
                    .body(axum::body::Body::empty())
                    .expect("request builds"),
            )
            .await
            .expect("the router answers")
    }

    async fn body_text(response: Response) -> String {
        let bytes = to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("body reads");
        String::from_utf8(bytes.to_vec()).expect("utf8")
    }

    /// An artifact on disk, as a marked path, in its own directory.
    fn artifact(name: &str, html: &str) -> marked_path::MarkedPathBuf<marked_path::Absolute> {
        let dir = jinn_testutil::temp::tempdir();
        let path = dir.path.join(name).expect("join");
        std::fs::write(path.as_path(), html).expect("seed artifact");
        std::mem::forget(dir);
        marked_path::CanonicalPath::from_path(path.as_path())
            .expect("canonicalizes")
            .into_marked()
    }

    /// A shared server with its audit, for the tests that assert on
    /// what a route published.
    fn shared_audited() -> (Arc<ServerShared>, jinn_slices::bus::BusAudit) {
        crate::server::attachment_route_tests::shared_with_audit()
    }

    /// `shared` with `session` served `artifact`, as the slate actor would.
    fn with_slate(
        shared: &Arc<ServerShared>,
        session: &jinn_core_types::SessionId,
        artifact: marked_path::MarkedPathBuf<marked_path::Absolute>,
    ) {
        let (reload_tx, _rx) = tokio::sync::broadcast::channel(4);
        shared.slate_registry.insert(
            session.clone(),
            jinn_slate_msg::SlateRecord {
                artifact,
                reload_tx,
            },
        );
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn page_serves_the_artifact_with_the_layer_injected_and_the_file_untouched() {
        // Given a session served an artifact on disk.
        let shared = shared();
        let session = jinn_core_types::SessionId::new();
        let path = artifact(
            "app.html",
            "<html><head><title>t</title></head><body>x</body></html>",
        );
        with_slate(&shared, &session, path.clone());

        // When loading the page.
        let response = get(&shared, &format!("/slate/{session}")).await;

        // Then the response is the file plus the injection, and nothing else.
        assert_eq!(response.status(), StatusCode::OK);
        let served = body_text(response).await;
        assert!(
            served.starts_with("<html><head><title>t</title>"),
            "{served}"
        );
        assert!(served.contains("data-slate-session=\""), "{served}");
        assert!(served.ends_with("</body></html>"), "{served}");
        // And the file on disk never carries the layer.
        let on_disk = std::fs::read_to_string(path.as_path()).expect("read");
        assert!(!on_disk.contains("slate"), "{on_disk}");
    }

    /// A slate handle that serves whatever it is asked, into `registry`
    /// — the actor's contract as far as the route is concerned: asked to
    /// serve, it answers `served` and the record appears.
    struct ServingHandle {
        registry: jinn_slate_msg::SlateRegistry,
    }

    #[async_trait::async_trait]
    impl jinn_slate_msg::SlateServerHandle for ServingHandle {
        async fn serve(
            &self,
            session_id: jinn_core_types::SessionId,
            path: String,
        ) -> Result<jinn_slate_msg::SlateServeOutcome, jinn_slate_msg::SlateServeTransportError>
        {
            let artifact = marked_path::CanonicalPath::from_path(std::path::Path::new(&path))
                .expect("the bound artifact canonicalizes")
                .into_marked();
            let (reload_tx, _rx) = tokio::sync::broadcast::channel(4);
            self.registry.insert(
                session_id,
                jinn_slate_msg::SlateRecord {
                    artifact: artifact.clone(),
                    reload_tx,
                },
            );
            Ok(jinn_slate_msg::SlateServeOutcome::served(
                "/slate/x".to_owned(),
                artifact.as_path(),
            ))
        }
    }

    /// A session in memory, bound to `artifact`, **not** served — the
    /// state a fresh boot leaves every unarchived session in, since
    /// startup hydration loads them without announcing any.
    fn hydrated_and_bound(
        shared: &Arc<ServerShared>,
        artifact: &marked_path::MarkedPathBuf<marked_path::Absolute>,
    ) -> jinn_core_types::SessionId {
        let session = jinn_core_types::SessionId::new();
        let mut live = jinn_session_state::ChatSessionState::new();
        live.set_session_id(session.clone());
        live.mark_interacted();
        live.blobs_mut().insert(
            jinn_session_store_msg::SESSION_SLATE_BLOB_KEY.to_owned(),
            serde_json::json!({ "artifact": artifact.as_path().to_string_lossy() }),
        );
        shared.outbound.state().with_session(|view| {
            view.session.map().insert(live.clone());
        });
        session
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn page_serves_a_bound_slate_the_session_never_had_activated() {
        // Given a session hydrated with a binding but never activated, so
        // the slate actor has had no reason to serve it.
        let shared = shared();
        let path = artifact("app.html", "<html><head></head><body>x</body></html>");
        let session = hydrated_and_bound(&shared, &path);
        assert!(shared.slate_registry.get(&session).is_none());
        let handle: Arc<dyn jinn_slate_msg::SlateServerHandle> = Arc::new(ServingHandle {
            registry: shared.slate_registry.clone(),
        });
        let _ = shared.outbound.services().slate_server.set(handle);

        // When loading the page.
        let response = get(&shared, &format!("/slate/{session}")).await;

        // Then the page is served on the first request — no 404 for a
        // session that only lacked its activation.
        assert_eq!(response.status(), StatusCode::OK);
        assert!(shared.slate_registry.get(&session).is_some());
    }

    #[rstest::rstest]
    #[case(
        "<html><head><title>t</title></head><body>x</body></html>",
        true,
        "a page with no viewport meta gets one, so a phone lays it out at the real width"
    )]
    #[case(
        "<html><head><meta name=\"viewport\" content=\"width=device-width, initial-scale=1\"></head><body>x</body></html>",
        false,
        "a page that declares its viewport keeps it"
    )]
    #[case(
        "<html><head><META content=\"width=1024\" NAME=viewport></head><body>x</body></html>",
        false,
        "attribute order, quote style, and case do not hide a declared viewport"
    )]
    #[tokio::test]
    async fn page_injects_a_viewport_meta_only_when_the_page_lacks_one(
        #[case] html: &str,
        #[case] expects_injection: bool,
        #[case] because: &str,
    ) {
        // Given a session served an artifact with that head.
        let shared = shared();
        let session = jinn_core_types::SessionId::new();
        with_slate(&shared, &session, artifact("app.html", html));

        // When loading the page.
        let served = body_text(get(&shared, &format!("/slate/{session}")).await).await;

        // Then the page carries exactly one more viewport meta than it
        // declared — the layer's, when the page had none — and never a
        // duplicate of its own.
        let before = html.matches("iewport").count();
        let after = served.matches("iewport").count();
        assert_eq!(
            after,
            before + usize::from(expects_injection),
            "{because}: {served}"
        );
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn page_answers_404_naming_the_fix_for_a_session_without_a_slate() {
        // Given a session with no slate.
        let shared = shared();
        let session = jinn_core_types::SessionId::new();

        // When loading its page.
        let response = get(&shared, &format!("/slate/{session}")).await;

        // Then 404, naming the slate tool.
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        let body = body_text(response).await;
        assert!(body.contains("slate tool"), "{body}");
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn page_answers_400_for_a_malformed_session_id() {
        // Given a shared server.
        let shared = shared();

        // When loading a page under a non-uuid session.
        let response = get(&shared, "/slate/not-a-uuid").await;

        // Then 400.
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn a_sibling_file_under_the_artifacts_directory_is_served() {
        // Given a served artifact with a sibling data file beside it.
        let shared = shared();
        let session = jinn_core_types::SessionId::new();
        let dir = jinn_testutil::temp::tempdir();
        let app = dir.path.join("app.html").expect("join");
        std::fs::write(app.as_path(), "<html></html>").expect("seed app");
        let data = dir.path.join("data.json").expect("join");
        std::fs::write(data.as_path(), "{\"a\":1}").expect("seed data");
        std::mem::forget(dir);
        let path = marked_path::CanonicalPath::from_path(app.as_path())
            .expect("canonicalizes")
            .into_marked();
        with_slate(&shared, &session, path);

        // When the page asks for its sibling.
        let response = get(&shared, &format!("/slate/{session}/data.json")).await;

        // Then it is served, with its content type.
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response
                .headers()
                .get(header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok()),
            Some("application/json")
        );
        assert_eq!(body_text(response).await, "{\"a\":1}");
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn a_sibling_path_escaping_the_directory_is_refused() {
        // Given a served artifact in one directory and a secret in another.
        let shared = shared();
        let session = jinn_core_types::SessionId::new();
        let path = artifact("app.html", "<html></html>");
        with_slate(&shared, &session, path);

        // When the page asks for a traversal.
        let response = get(&shared, &format!("/slate/{session}/../etc/passwd")).await;

        // Then the guard refuses it.
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn the_layer_scripts_are_served_at_their_fixed_path() {
        // Given a shared server.
        let shared = shared();

        // When asking for each static file.
        let js = get(&shared, "/slate-static/slate.js").await;
        let css = get(&shared, "/slate-static/slate.css").await;

        // Then each is served with its type.
        assert_eq!(js.status(), StatusCode::OK);
        assert!(
            body_text(js).await.contains("slate-build"),
            "the script names the block"
        );
        assert_eq!(css.status(), StatusCode::OK);
        assert_eq!(
            css.headers()
                .get(header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok()),
            Some("text/css; charset=utf-8")
        );
        // And an unknown name is a 404.
        assert_eq!(
            get(&shared, "/slate-static/nope.js").await.status(),
            StatusCode::NOT_FOUND
        );
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn a_canvas_library_is_served_at_vendor_on_this_origin() {
        // Given a shared server.
        let shared = shared();

        // When asking for a vendored library by its plain canvas path.
        let response = get(&shared, "/vendor/chartjs/chart.umd.js").await;

        // Then it is served, gzipped, with the CORS blessing.
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response
                .headers()
                .get(header::CONTENT_ENCODING)
                .and_then(|v| v.to_str().ok()),
            Some("gzip")
        );
        assert_eq!(
            response
                .headers()
                .get(header::ACCESS_CONTROL_ALLOW_ORIGIN)
                .and_then(|v| v.to_str().ok()),
            Some("*")
        );
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn an_unknown_vendor_path_is_still_a_404() {
        // Given a shared server.
        let shared = shared();

        // When asking for a vendor path in neither table.
        let response = get(&shared, "/vendor/nope/missing.js").await;

        // Then 404.
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn slate_build_publishes_a_human_typed_user_entry_on_the_named_session() {
        // Given a session the web UI is not viewing, with a slate.
        let (shared, audit) = shared_audited();
        let session = jinn_core_types::SessionId::new();
        with_slate(&shared, &session, artifact("app.html", "<html></html>"));

        // When a Build lands for that session.
        let frame = crate::actions::slate_build(
            &shared.outbound,
            &session,
            "<slate-build regions=\"0\" elements=\"0\">\n</slate-build>".to_owned(),
        )
        .await;

        // Then it is accepted, and one enqueue for that session was
        // published — the dispatcher routes it by that session's phase.
        assert_eq!(frame, SlateFrame::BuildAccepted);
        let names = audit.names();
        let enqueues = names
            .iter()
            .filter(|n| n.contains("EnqueueUserMessage"))
            .count();
        assert_eq!(enqueues, 1, "{names:?}");
        assert!(
            names.iter().any(|n| n.contains("MarkSessionInteracted")),
            "{names:?}"
        );
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn slate_build_refuses_empty_text_without_publishing() {
        // Given a session with a slate.
        let shared = shared();
        let session = jinn_core_types::SessionId::new();
        with_slate(&shared, &session, artifact("app.html", "<html></html>"));

        // When a Build with no text lands.
        let frame = crate::actions::slate_build(&shared.outbound, &session, "   ".to_owned()).await;

        // Then it is refused, and no entry exists.
        assert!(matches!(frame, SlateFrame::BuildRefused { .. }));
        let guard = shared.outbound.state().read();
        assert!(guard.session.get(&session).is_none());
    }

    #[rstest::rstest]
    #[test]
    fn a_phase_relay_reaches_only_that_sessions_slate_pages() {
        // Given slate pages open for sessions A and B.
        let shared = shared();
        let a = jinn_core_types::SessionId::new();
        let b = jinn_core_types::SessionId::new();
        let (_ia, mut rx_a, _ga) = shared.outbound.slate_connections().register_for(a.clone());
        let (_ib, mut rx_b, _gb) = shared.outbound.slate_connections().register_for(b.clone());

        // When a phase for A is relayed.
        shared.outbound.slate_connections().send_to(
            &a,
            &SlateFrame::Phase {
                phase: jinn_slices::PhaseView::Idle,
                queue_len: 0,
            },
        );

        // Then A's page receives it and B's does not.
        assert!(rx_a.try_recv().is_ok());
        assert!(rx_b.try_recv().is_err());
    }

    #[rstest::rstest]
    #[test]
    fn a_closed_slate_page_leaves_its_session_slot() {
        // Given a slate page for A.
        let shared = shared();
        let a = jinn_core_types::SessionId::new();
        let (_id, _rx, guard) = shared.outbound.slate_connections().register_for(a.clone());
        assert_eq!(shared.outbound.slate_connections().len_for(&a), 1);

        // When the page closes.
        drop(guard);

        // Then nothing is registered for A.
        assert_eq!(shared.outbound.slate_connections().len_for(&a), 0);
    }

    #[rstest::rstest]
    #[test]
    fn the_page_layer_carries_the_contracts_reading_rule() {
        // Given the page's script, which builds the block the page sends,
        // and the contract's own hint.
        // Then the script spells the hint verbatim, so the two builders of
        // one block cannot drift apart on the rule the agent reads.
        assert!(
            SLATE_JS.contains(jinn_slate_msg::SLATE_BUILD_HINT),
            "the page's HINT must equal SLATE_BUILD_HINT"
        );
    }
}
