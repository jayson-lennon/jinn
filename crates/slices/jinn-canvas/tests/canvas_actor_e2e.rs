//! End-to-end tests for the in-process canvas actor, driven through the
//! same handle the `canvas` tool holds.
//!
//! Every test spawns a real [`CanvasActor`] on a test trouper system,
//! asks through the minted [`CanvasServerHandle`], and asserts at the
//! HTTP/WS surface with the hand-rolled loopback client the detached
//! e2e used — rehosted on the in-process path. The bind is port `0`
//! (the shipped default), so no test ever fights a real port.

#![allow(
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::missing_panics_doc,
    clippy::panic,
    reason = "test harness: a failed expect aborts the test loudly"
)]

use std::io::Read as _;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use jinn_canvas::canvas_actor::{CanvasActor, CanvasActorDeps, canvas_server_handle};
use jinn_canvas_msg::CanvasServeOutcome;
use jinn_canvas_msg::CanvasServerHandle;
use jinn_testutil::bus_harness::{TestHarness, await_recorded};
use marked_path::{Absolute, MarkedPathAccess as _, MarkedPathBuf};

/// A spawned canvas actor wired to the harness fabric, with its
/// tool-facing handle and the artifact directory it serves from.
struct ActorFixture {
    handle: Arc<dyn CanvasServerHandle>,
    /// Collects every `ServiceStatusUpdate` the actor publishes, via
    /// the harness's declarant recorder.
    statuses: jinn_testutil::bus_harness::Recorder<jinn_slices::ServiceStatusUpdate>,
    dir: jinn_testutil::JinnTempDir,
    /// The artifact path the serve helpers re-serve; set by each test
    /// after seeding.
    serve_path: String,
    /// The recorder's tap actor — the reload tests publish through its
    /// bus.
    harness: TestHarness,
}

/// Spawns the actor at a port-0 bind, the shipped default.
async fn spawn_actor() -> ActorFixture {
    spawn_actor_with(jinn_config::testutil::config_layer("")).await
}

/// Spawns the actor at a port-0 bind over `config` — the reload tests
/// point the layer at a `[canvas]` section and edit it behind the
/// actor's back, the way the config-watch slice's validated swap does.
async fn spawn_actor_with(config: jinn_config::ConfigLayer) -> ActorFixture {
    let harness = TestHarness::new().await;
    let statuses = harness
        .spawn_recorder::<jinn_slices::ServiceStatusUpdate>()
        .await;
    let handle = CanvasActor::spawn(
        harness.system(),
        &CanvasActorDeps {
            bind: "127.0.0.1:0".parse::<SocketAddr>().expect("bind parses"),
            config,
            bus: harness.bus(),
        },
    );
    ActorFixture {
        handle: canvas_server_handle(harness.system().clone(), handle),
        statuses,
        dir: jinn_testutil::retained_tempdir(),
        serve_path: String::new(),
        harness,
    }
}

impl ActorFixture {
    /// Writes an artifact into the fixture's directory.
    fn seed(&self, name: &str, contents: &str) -> MarkedPathBuf<Absolute> {
        let path = self.dir.path.join(name).expect("name join keeps root");
        std::fs::write(path.as_path(), contents).expect("seed artifact");
        path
    }

    /// Waits for a status publication naming the canvas row that is not
    /// the spawn-time baseline. The spawn handshake publishes
    /// `server offline` before any ask can land, so the publication a
    /// serve produced is the first non-offline one.
    async fn next_serve_status(&self) -> jinn_slices::ServiceStatusUpdate {
        // Drain whatever has landed; retry until a non-offline status
        // shows up or the bound expires.
        let deadline = tokio::time::Instant::now() + STATUS_TIMEOUT;
        loop {
            let updates = await_recorded(&self.statuses, 1, STATUS_TIMEOUT).await;
            if let Some(found) = updates.iter().find(|u| {
                u.name == "canvas" && u.status_message.as_deref() != Some("server offline")
            }) {
                return found.clone();
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "no canvas serve status arrived; offline baseline only"
            );
        }
    }
}

/// How long any single blocking read may hold the connection.
const HTTP_READ_TIMEOUT: Duration = Duration::from_secs(5);

/// Runs a blocking closure on the blocking pool: the single-threaded
/// test runtime thread is the one that polls the trouper tasks and the
/// axum server task — no socket I/O may park it, or the response being
/// waited for can never be produced (and a blocked thread fires no
/// timers, so even the test timeout would hang).
async fn off_runtime<R>(io: impl FnOnce() -> R + Send + 'static) -> R
where
    R: Send + 'static,
{
    tokio::task::spawn_blocking(io)
        .await
        .expect("blocking task joins")
}

/// A loopback HTTP/1.0 GET returning the raw response bytes.
async fn http_get(bind: SocketAddr, path: &str) -> Vec<u8> {
    http_request(bind, "GET", path).await
}

/// A loopback HTTP/1.0 request with an arbitrary method, returning the
/// raw response bytes — the reserved-route tests need methods the server
/// does not define, to prove they answer 405 and never reach a file.
async fn http_request(bind: SocketAddr, method: &str, path: &str) -> Vec<u8> {
    let request = format!("{method} {path} HTTP/1.0\r\nHost: localhost\r\n\r\n");
    off_runtime(move || {
        use std::io::Write as _;
        let mut stream = std::net::TcpStream::connect_timeout(&bind, Duration::from_secs(5))
            .expect("canvas server reachable");
        stream
            .set_read_timeout(Some(HTTP_READ_TIMEOUT))
            .expect("read timeout applies");
        stream
            .write_all(request.as_bytes())
            .expect("request written");
        let mut body = Vec::new();
        stream.read_to_end(&mut body).expect("response read");
        body
    })
    .await
}

/// The status line of a raw HTTP response: `HTTP/1.0 200 OK`.
fn status_line(raw: &[u8]) -> String {
    String::from_utf8_lossy(raw)
        .lines()
        .next()
        .unwrap_or("")
        .to_owned()
}

/// The status code of a raw HTTP response, parsed from its status line.
fn status_of(raw: &[u8]) -> u16 {
    let line = status_line(raw);
    line.split(' ')
        .nth(1)
        .and_then(|code| code.parse().ok())
        .unwrap_or_else(|| panic!("no status code in {line:?}"))
}

/// Whether a raw HTTP response carries `name: value` (case-insensitive
/// on the name, whitespace-tolerant around the value).
fn header_carries(raw: &[u8], name: &str, value: &str) -> bool {
    String::from_utf8_lossy(raw)
        .lines()
        .take_while(|line| !line.is_empty())
        .any(|line| {
            line.split_once(':')
                .is_some_and(|(k, v)| k.eq_ignore_ascii_case(name) && v.trim() == value)
        })
}

/// Extracts the body from a raw HTTP response (first `\r\n\r\n` split).
fn body_of(raw: &[u8]) -> String {
    let idx = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .expect("response headers terminate");
    String::from_utf8_lossy(
        raw.get(idx + 4..)
            .expect("headers terminate within the response"),
    )
    .into_owned()
}

/// Writes `contents` to `path` via temp-file + rename — the atomic-save
/// pattern editors actually produce.
fn atomic_write(path: &std::path::Path, contents: &str) {
    let tmp = path.with_extension("html.tmp");
    std::fs::write(&tmp, contents).expect("temp file written");
    std::fs::rename(&tmp, path).expect("rename into place");
}

/// How long a status publication may take to cross the fabric.
const STATUS_TIMEOUT: Duration = Duration::from_secs(5);

/// The URL from a successful outcome, parsed back to its socket address.
fn bind_of_url(url: &str) -> SocketAddr {
    url.strip_prefix("http://")
        .expect("the URL carries the http scheme")
        .parse::<SocketAddr>()
        .expect("the URL's authority is a socket address")
}

#[rstest::rstest]
#[tokio::test]
async fn first_serve_answers_the_url_with_the_artifact_injected() {
    // Given a dormant canvas actor and an artifact on disk.
    let fixture = spawn_actor().await;
    let artifact = fixture.seed(
        "chart.html",
        "<html><head><title>v1</title></head><body>v1</body></html>",
    );

    // When asking the actor to serve it (the tool's ask).
    let outcome = fixture
        .handle
        .serve(artifact.to_string_lossy().into_owned())
        .await
        .expect("the round trip completes");

    // Then the outcome carries the http-schemed URL and the canonical path.
    assert!(outcome.ok, "serve refused: {}", outcome.error);
    assert!(
        outcome.url.starts_with("http://127.0.0.1:"),
        "{}",
        outcome.url
    );
    assert!(outcome.artifact.ends_with("chart.html"));

    // And the served page is the artifact with the reload snippet
    // injected — the content a browser at that URL renders.
    let bind = bind_of_url(&outcome.url);
    let body = body_of(&http_get(bind, "/").await);
    assert!(body.contains("<title>v1</title>"));
    assert!(body.contains("new WebSocket"));
    // And the file on disk is untouched — injection is response-only.
    let on_disk = std::fs::read(artifact.as_path()).expect("artifact readable");
    assert_eq!(
        String::from_utf8_lossy(&on_disk),
        "<html><head><title>v1</title></head><body>v1</body></html>"
    );
}

#[rstest::rstest]
#[tokio::test]
async fn first_serve_publishes_the_serving_status_with_scheme_and_path() {
    // Given a dormant canvas actor and an artifact on disk.
    let fixture = spawn_actor().await;
    let artifact = fixture.seed("chart.html", "<html><head></head></html>");

    // When serving it and waiting for the actor's status publication.
    let outcome = fixture
        .handle
        .serve(artifact.to_string_lossy().into_owned())
        .await
        .expect("the round trip completes");
    let update = fixture.next_serve_status().await;

    // Then the row reads `http://<bind> (<path>)` — the link-shaped
    // contract string.
    assert_eq!(update.name, "canvas");
    let status = update.status_message.expect("serving status set");
    assert_eq!(
        status,
        format!("{} ({})", outcome.url, outcome.artifact),
        "status must be scheme'd URL, space, path in parens"
    );
}

#[rstest::rstest]
#[tokio::test]
async fn atomic_save_edit_pushes_a_reload_to_a_connected_ws_client() {
    // Given a serving actor and a WebSocket client subscribed to /ws.
    let fixture = spawn_actor().await;
    let artifact = fixture.seed(
        "chart.html",
        "<html><head><title>v1</title></head><body>v1</body></html>",
    );
    let outcome = fixture
        .handle
        .serve(artifact.to_string_lossy().into_owned())
        .await
        .expect("serve succeeds");
    let bind = bind_of_url(&outcome.url);
    let ws = ws_connect(bind).await;
    ws_send_handshake_done(&ws).await;

    // When editing the artifact atomically.
    atomic_write(
        artifact.as_path(),
        "<html><head><title>v2</title></head><body>v2</body></html>",
    );

    // Then the client receives the reload message.
    let frame = ws_read_frame(&ws).await;
    assert_eq!(frame, "reload");

    // And a fresh GET now serves the edited content.
    let body = body_of(&http_get(bind, "/").await);
    assert!(body.contains("<title>v2</title>"));
}

#[rstest::rstest]
#[tokio::test]
async fn second_serve_retargets_the_same_bind_without_restart() {
    // Given a serving actor with a connected WS client.
    let fixture = spawn_actor().await;
    let first = fixture.seed("chart.html", "<html><head><title>v1</title></head></html>");
    let outcome = fixture
        .handle
        .serve(first.to_string_lossy().into_owned())
        .await
        .expect("serve succeeds");
    let bind = bind_of_url(&outcome.url);
    let ws = ws_connect(bind).await;
    ws_send_handshake_done(&ws).await;

    // When serving a second artifact through the same handle.
    let second = fixture.seed("second.html", "<html><head><title>r2</title></head></html>");
    let retarget = fixture
        .handle
        .serve(second.to_string_lossy().into_owned())
        .await
        .expect("the round trip completes");

    // Then the URL is the same bind — the listener never restarted.
    assert_eq!(retarget.url, outcome.url, "same bind across serves");
    assert!(retarget.artifact.ends_with("second.html"));

    // And the connected browser was told to reload, and the fresh GET
    // serves the second artifact.
    assert_eq!(ws_read_frame(&ws).await, "reload");
    let body = body_of(&http_get(bind, "/").await);
    assert!(body.contains("<title>r2</title>"));
}

#[rstest::rstest]
#[tokio::test]
async fn refused_serve_names_the_cause_and_publishes_the_error_note() {
    // Given a dormant canvas actor.
    let fixture = spawn_actor().await;
    let missing = fixture.dir.path.join("nope.html").expect("join");

    // When serving a path that does not exist.
    let outcome = fixture
        .handle
        .serve(missing.to_string_lossy().into_owned())
        .await
        .expect("the round trip completes (the refusal is a real reply)");

    // Then the outcome carries the cause and the fix, not a success.
    assert!(!outcome.ok);
    assert!(
        outcome.error.contains("existing HTML file"),
        "{}",
        outcome.error
    );
    assert!(outcome.error.contains("fix:"), "{}", outcome.error);

    // And the dashboard row carries the refusal as an error-toned note.
    let update = fixture.next_serve_status().await;
    assert_eq!(
        update.status_message.as_deref(),
        Some(outcome.error.as_str())
    );
    assert_eq!(update.note_tone, Some(jinn_slices::NoteTone::Error));
}

#[rstest::rstest]
#[tokio::test]
async fn sibling_file_write_pushes_a_reload_too() {
    // Given a serving actor with a connected WS client.
    let fixture = spawn_actor().await;
    let artifact = fixture.seed("chart.html", "<html><head></head></html>");
    let outcome = fixture
        .handle
        .serve(artifact.to_string_lossy().into_owned())
        .await
        .expect("serve succeeds");
    let bind = bind_of_url(&outcome.url);
    let ws = ws_connect(bind).await;
    ws_send_handshake_done(&ws).await;

    // When a sibling file in the same directory is written.
    let sibling = fixture.seed("data.json", "{}");
    atomic_write(sibling.as_path(), "{\"v\":2}");

    // Then the client still receives the reload — the watch is
    // directory-scoped.
    assert_eq!(ws_read_frame(&ws).await, "reload");
}

#[rstest::rstest]
#[tokio::test]
async fn vendor_route_serves_the_gzip_marked_stylesheet() {
    // Given a serving actor.
    let fixture = spawn_actor().await;
    let artifact = fixture.seed("chart.html", "<html><head></head></html>");
    let outcome = fixture
        .handle
        .serve(artifact.to_string_lossy().into_owned())
        .await
        .expect("serve succeeds");
    let bind = bind_of_url(&outcome.url);

    // When fetching the authored stylesheet through the vendor route.
    let raw = http_get(bind, "/vendor/canvas.css").await;
    let head = String::from_utf8_lossy(&raw).into_owned();

    // Then the response carries the stylesheet's pinned type.
    assert!(
        head.contains("text/css"),
        "{}",
        head.lines().next().unwrap_or("")
    );
}

#[rstest::rstest]
#[tokio::test]
async fn vendor_route_serves_the_dark_highlight_stylesheet() {
    // Given a serving actor.
    let fixture = spawn_actor().await;
    let artifact = fixture.seed("code.html", "<html><head></head></html>");
    let outcome = fixture
        .handle
        .serve(artifact.to_string_lossy().into_owned())
        .await
        .expect("serve succeeds");
    let bind = bind_of_url(&outcome.url);

    // When fetching the dark highlight.js theme through the vendor route.
    let raw = http_get(bind, "/vendor/highlightjs/github-dark.min.css").await;
    let head = String::from_utf8_lossy(&raw).into_owned();

    // Then the response carries the stylesheet's pinned type.
    assert!(
        head.contains("text/css"),
        "{}",
        head.lines().next().unwrap_or("")
    );
}

#[rstest::rstest]
#[tokio::test]
async fn vendor_route_serves_three_core_with_gzip_marking() {
    // Given a serving actor.
    let fixture = spawn_actor().await;
    let artifact = fixture.seed("scene.html", "<html><head></head></html>");
    let outcome = fixture
        .handle
        .serve(artifact.to_string_lossy().into_owned())
        .await
        .expect("serve succeeds");
    let bind = bind_of_url(&outcome.url);

    // When fetching the three.js core module build through the vendor
    // route.
    let raw = http_get(bind, "/vendor/three/three.module.min.js").await;
    let head = String::from_utf8_lossy(&raw).into_owned();
    let status = head.lines().next().unwrap_or("");

    // Then it serves 200, typed as JavaScript, gzip-marked — the shape a
    // browser's module loader requires of an import-map target.
    assert!(status.contains("200"), "{status}");
    assert!(head.contains("text/javascript"), "{status}");
    assert!(head.to_ascii_lowercase().contains("content-encoding: gzip"));
}

#[rstest::rstest]
#[tokio::test]
async fn vendor_route_serves_three_addons_at_their_import_map_paths() {
    // Given a serving actor.
    let fixture = spawn_actor().await;
    let artifact = fixture.seed("scene.html", "<html><head></head></html>");
    let outcome = fixture
        .handle
        .serve(artifact.to_string_lossy().into_owned())
        .await
        .expect("serve succeeds");
    let bind = bind_of_url(&outcome.url);

    // When fetching each addon at the exact path the artifact import
    // map and the addons' own relative imports resolve to.
    for path in [
        "/vendor/three/three.core.min.js",
        "/vendor/three/addons/controls/OrbitControls.js",
        "/vendor/three/addons/loaders/GLTFLoader.js",
        "/vendor/three/addons/loaders/STLLoader.js",
        "/vendor/three/addons/loaders/OBJLoader.js",
        "/vendor/three/addons/controls/PointerLockControls.js",
        "/vendor/three/addons/geometries/ParametricGeometry.js",
        "/vendor/three/addons/geometries/ParametricFunctions.js",
        "/vendor/three/addons/utils/BufferGeometryUtils.js",
        "/vendor/three/addons/utils/SkeletonUtils.js",
    ] {
        let raw = http_get(bind, path).await;
        let head = String::from_utf8_lossy(&raw).into_owned();
        let status = head.lines().next().unwrap_or("");

        // Then each serves 200 with the JavaScript type — a miss here
        // means the import map points at nothing.
        assert!(status.contains("200"), "{path}: {status}");
        assert!(head.contains("text/javascript"), "{path}: {status}");
    }
}

#[rstest::rstest]
#[case("/vendor/kanti/index.js")]
#[case("/vendor/kanti/core.js")]
#[case("/vendor/kanti/element.js")]
#[tokio::test]
async fn vendor_route_serves_each_readable_kanti_module_plain(#[case] path: &str) {
    // Given a serving actor.
    let fixture = spawn_actor().await;
    let artifact = fixture.seed("talk.html", "<html><head></head></html>");
    let outcome = fixture
        .handle
        .serve(artifact.to_string_lossy().into_owned())
        .await
        .expect("serve succeeds");
    let bind = bind_of_url(&outcome.url);

    // When fetching one of Kanti's small, readable modules through the
    // vendor route.
    let raw = http_get(bind, path).await;

    // Then it serves 200 as identity-encoded JavaScript — the upstream
    // source, so reading the committed file shows the API.
    assert_eq!(status_of(&raw), 200, "{path}");
    assert!(
        header_carries(&raw, "content-type", "text/javascript; charset=utf-8"),
        "{path}"
    );
    assert!(!header_carries(&raw, "content-encoding", "gzip"), "{path}");
}

#[rstest::rstest]
#[tokio::test]
async fn vendor_route_serves_the_kanti_voice_gzip_marked() {
    // Given a serving actor.
    let fixture = spawn_actor().await;
    let artifact = fixture.seed("talk.html", "<html><head></head></html>");
    let outcome = fixture
        .handle
        .serve(artifact.to_string_lossy().into_owned())
        .await
        .expect("serve succeeds");
    let bind = bind_of_url(&outcome.url);

    // When fetching the Kanti engine through the vendor route.
    let raw = http_get(bind, "/vendor/kanti/voice.js").await;
    let head = String::from_utf8_lossy(&raw).into_owned();
    let status = head.lines().next().unwrap_or("");

    // Then it serves 200 as gzip-marked JavaScript — the one Kanti file
    // that is a compressed payload rather than readable source.
    assert!(status.contains("200"), "{status}");
    assert!(head.contains("text/javascript"), "{status}");
    assert!(head.to_ascii_lowercase().contains("content-encoding: gzip"));
}

#[rstest::rstest]
#[case("/vendor/kanti/LICENSE")]
#[case("/vendor/kanti/NOTICE")]
#[case("/vendor/kanti/CMUDICT-LICENSE")]
#[tokio::test]
async fn vendor_route_serves_each_kanti_notice_as_plain_text(#[case] path: &str) {
    // Given a serving actor.
    let fixture = spawn_actor().await;
    let artifact = fixture.seed("talk.html", "<html><head></head></html>");
    let outcome = fixture
        .handle
        .serve(artifact.to_string_lossy().into_owned())
        .await
        .expect("serve succeeds");
    let bind = bind_of_url(&outcome.url);

    // When fetching one Kanti notice through the vendor route.
    let raw = http_get(bind, path).await;

    // Then it serves 200 as identity-encoded plain text — readable in a
    // browser, the way every other vendored license is.
    assert_eq!(status_of(&raw), 200, "{path}");
    assert!(
        header_carries(&raw, "content-type", "text/plain; charset=utf-8"),
        "{path}"
    );
    assert!(!header_carries(&raw, "content-encoding", "gzip"), "{path}");
}

// -- WebSocket test client (hand-rolled; the server accepts any WS
//    upgrade axum accepts, and the client below speaks just enough RFC
//    6455 for one text frame).

async fn ws_connect(bind: SocketAddr) -> std::net::TcpStream {
    // Fixed key per RFC 6455 example; the server only needs a well-formed upgrade.
    let key = "dGhlIHNhbXBsZSBub25jZQ==";
    let request = format!(
        "GET /ws HTTP/1.1\r\nHost: localhost\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n\r\n"
    );
    off_runtime(move || {
        use std::io::Write as _;
        let mut stream = std::net::TcpStream::connect_timeout(&bind, Duration::from_secs(5))
            .expect("ws connect");
        // Read deadlines on every blocking read below: without one, a
        // missing frame would fail with an opaque timeout error instead
        // of a clear one.
        stream
            .set_read_timeout(Some(WS_READ_TIMEOUT))
            .expect("read timeout applies");
        stream
            .write_all(request.as_bytes())
            .expect("handshake written");
        stream.flush().expect("handshake flushed");
        stream
    })
    .await
}

/// How long any single blocking read may hold the connection.
const WS_READ_TIMEOUT: Duration = Duration::from_secs(5);

/// Runs a blocking read on the blocking pool: the reads below must
/// never park the single-threaded test runtime, which is the very
/// thread that has to poll the trouper tasks producing the frames.
async fn blocking_read<R>(
    stream: &std::net::TcpStream,
    read: impl FnOnce(&mut std::net::TcpStream) -> std::io::Result<R> + Send + 'static,
) -> R
where
    R: Send + 'static,
{
    let mut owned = stream
        .try_clone()
        .expect("the ws socket clones for the blocking pool");
    off_runtime(move || read(&mut owned).expect("blocking read completes")).await
}

async fn ws_send_handshake_done(stream: &std::net::TcpStream) {
    let reply = blocking_read(stream, |s| {
        let mut buf = [0u8; 1024];
        let read = std::io::Read::read(s, &mut buf)?;
        String::from_utf8_lossy(buf.get(..read).expect("read fills within buffer")).into_owned();
        Ok(
            String::from_utf8_lossy(buf.get(..read).expect("read fills within buffer"))
                .into_owned(),
        )
    })
    .await;
    assert!(reply.contains("101"), "upgrade refused: {reply}");
}

/// Reads one server frame (server frames are unmasked per RFC 6455) and
/// returns its UTF-8 payload.
async fn ws_read_frame(stream: &std::net::TcpStream) -> String {
    let header = blocking_read(stream, |s| {
        let mut header = [0u8; 2];
        std::io::Read::read_exact(s, &mut header).map(|()| header)
    })
    .await;
    let len = (header[1] & 0x7f) as usize;
    let payload_bytes = blocking_read(stream, move |s| {
        let mut payload_bytes = vec![0u8; len];
        std::io::Read::read_exact(s, &mut payload_bytes).map(|()| payload_bytes)
    })
    .await;
    String::from_utf8(payload_bytes).expect("text frame")
}

/// Polls until `serve` answers at `port`, driving the actor's heartbeat
/// (the drain tick applies a pending bind when quiet).
async fn wait_for_serve_port(fixture: &ActorFixture, port: u16) -> CanvasServeOutcome {
    let deadline = tokio::time::Instant::now() + STATUS_TIMEOUT;
    loop {
        let outcome = fixture
            .handle
            .serve(fixture.serve_path.clone())
            .await
            .expect("the round trip completes");
        if outcome.ok && bind_of_url(&outcome.url).port() == port {
            return outcome;
        }
        fixture
            .handle
            .drain_metrics()
            .await
            .expect("drain completes");
        assert!(
            tokio::time::Instant::now() < deadline,
            "pending bind never applied; serve still at {}",
            outcome.url
        );
    }
}

#[rstest::rstest]
#[tokio::test]
async fn bind_change_while_serving_names_it_pending_and_applies_when_the_last_client_leaves() {
    // Given a serving canvas actor over a layer whose [canvas] bind
    // names a second (held, then released) port, and a browser holding
    // the served page.
    let probe = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("probe binds");
    let port_b = probe.local_addr().expect("probe addr").port();
    let config = jinn_config::testutil::config_layer("");
    let layer = config.clone();
    let mut fixture = spawn_actor_with(config).await;
    let artifact = fixture.seed("chart.html", "<html><body>a</body></html>");
    fixture.serve_path = artifact.to_string_lossy().into_owned();
    let first = fixture
        .handle
        .serve(fixture.serve_path.clone())
        .await
        .expect("the round trip completes");
    assert!(first.ok, "serve refused: {}", first.error);
    let url_a = first.url.clone();
    let port_a = bind_of_url(&url_a).port();
    let ws = ws_connect(bind_of_url(&url_a)).await;

    // When the bind changes behind the actor's back and a reload
    // re-reads the layer (the config-watch slice's own write path).
    layer
        .put(&jinn_preferences_config::schemas::CanvasConfig {
            bind: format!("127.0.0.1:{port_b}"),
        })
        .expect("layer put lands");
    fixture
        .harness
        .bus()
        .publish(jinn_boot_msg::JinnTomlReloaded)
        .await;

    // Then the live listener is unchanged — the same URL still serves —
    // and the row names the change pending with a warning tone.
    let again = fixture
        .handle
        .serve(fixture.serve_path.clone())
        .await
        .expect("the round trip completes");
    assert_eq!(
        bind_of_url(&again.url).port(),
        port_a,
        "live listener stays while a client holds the page"
    );
    let deadline = tokio::time::Instant::now() + STATUS_TIMEOUT;
    let pending = loop {
        if let Some(found) = fixture.statuses.drain().into_iter().find(|u| {
            u.name == "canvas"
                && u.status_message
                    .as_deref()
                    .is_some_and(|m| m.contains("pending"))
        }) {
            break found;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "pending-bind status never arrived; got {:?}",
            fixture.statuses.drain()
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    assert!(
        pending
            .status_message
            .as_deref()
            .is_some_and(|m| m.contains(&format!("127.0.0.1:{port_b}"))),
        "note must name the new bind: {:?}",
        pending.status_message
    );
    assert_eq!(pending.note_tone, Some(jinn_slices::NoteTone::Warning));

    // When the last client leaves, the heartbeat applies the pending
    // bind: the fresh URL serves at port_b.
    drop(probe);
    drop(ws);
    let rebound = wait_for_serve_port(&fixture, port_b).await;

    // Then the new listener answers end to end, and the old one closed.
    let new_bind = bind_of_url(&rebound.url);
    let body = body_of(&http_get(new_bind, "/").await);
    assert!(body.contains("a</body>"), "new bind serves: {body}");
    let old_closed = off_runtime(move || {
        std::net::TcpStream::connect_timeout(
            &format!("127.0.0.1:{port_a}").parse().expect("bind parses"),
            Duration::from_secs(1),
        )
        .is_err()
    })
    .await;
    assert!(
        old_closed,
        "old listener must stop once the pending bind applied"
    );
}

#[rstest::rstest]
#[tokio::test]
async fn bind_change_while_dormant_adopts_the_new_bind_at_the_next_serve() {
    // Given a dormant actor over a layer with a second bind.
    let probe = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("probe binds");
    let port_b = probe.local_addr().expect("probe addr").port();
    let config = jinn_config::testutil::config_layer("");
    let layer = config.clone();
    let mut fixture = spawn_actor_with(config).await;
    let artifact = fixture.seed("chart.html", "<html><body>b</body></html>");
    fixture.serve_path = artifact.to_string_lossy().into_owned();
    layer
        .put(&jinn_preferences_config::schemas::CanvasConfig {
            bind: format!("127.0.0.1:{port_b}"),
        })
        .expect("layer put lands");

    // When a reload re-reads the bind while nothing is serving.
    fixture
        .harness
        .bus()
        .publish(jinn_boot_msg::JinnTomlReloaded)
        .await;

    // Then the next serve answers at the new bind, not the default.
    drop(probe);
    let outcome = fixture
        .handle
        .serve(fixture.serve_path.clone())
        .await
        .expect("the round trip completes");
    assert!(outcome.ok, "serve refused: {}", outcome.error);
    let bind = bind_of_url(&outcome.url);
    assert_eq!(bind.port(), port_b, "dormant reload adopts the new bind");
    let body = body_of(&http_get(bind, "/").await);
    assert!(body.contains("b</body>"));
}

#[rstest::rstest]
#[tokio::test]
async fn a_failed_rebind_while_quiet_goes_dormant_and_surfaces_the_refusal() {
    // Given a serving actor whose pageholder has left, and a layer
    // whose bind names a port that is already taken by another
    // listener.
    let squatter = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("squatter binds");
    let port_taken = squatter.local_addr().expect("squatter addr").port();
    let config = jinn_config::testutil::config_layer("");
    let layer = config.clone();
    let mut fixture = spawn_actor_with(config).await;
    let artifact = fixture.seed("chart.html", "<html><body>x</body></html>");
    fixture.serve_path = artifact.to_string_lossy().into_owned();
    let first = fixture
        .handle
        .serve(fixture.serve_path.clone())
        .await
        .expect("the round trip completes");
    let url_a = first.url.clone();
    let ws = ws_connect(bind_of_url(&url_a)).await;
    ws_send_handshake_done(&ws).await;
    drop(ws);
    layer
        .put(&jinn_preferences_config::schemas::CanvasConfig {
            bind: format!("127.0.0.1:{port_taken}"),
        })
        .expect("layer put lands");

    // When a reload parks the pending bind and the quiet heartbeat
    // tries to apply it.
    fixture
        .harness
        .bus()
        .publish(jinn_boot_msg::JinnTomlReloaded)
        .await;
    let deadline = tokio::time::Instant::now() + STATUS_TIMEOUT;
    let refused = loop {
        if let Some(found) = fixture
            .statuses
            .drain()
            .into_iter()
            .find(|u| u.name == "canvas" && u.note_tone == Some(jinn_slices::NoteTone::Error))
        {
            break found;
        }
        fixture
            .handle
            .drain_metrics()
            .await
            .expect("drain completes");
        assert!(
            tokio::time::Instant::now() < deadline,
            "the rebind refusal never surfaced"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    };

    // Then the row carries the refusal, and the next serve fails too —
    // the actor went dormant AT the pending bind (the taken port), so
    // serving stays refused until the port frees or the bind changes
    // again.
    // Anchor on strings jinn itself renders — the taken bind and the
    // fix hint — never on OS error text, which differs per platform
    // ("Address already in use" vs "Only one usage of each socket
    // address …" on Windows).
    let taken_bind = format!("failed to bind 127.0.0.1:{port_taken}");
    assert!(
        refused
            .status_message
            .as_deref()
            .is_some_and(|m| m.contains("serve failed")
                && m.contains(&taken_bind)
                && m.contains("fix: choose another [canvas] bind port")),
        "refusal must name the failure: {:?}",
        refused.status_message
    );
    let _ = squatter;
    let next = fixture
        .handle
        .serve(fixture.serve_path.clone())
        .await
        .expect("the round trip completes");
    assert!(
        !next.ok,
        "the actor is dormant at the taken bind: the next serve refuses rather than silently serving elsewhere"
    );
}

// -- The served tree: every file under the artifact's directory serves at
//    its root-relative path; directories list; nothing outside the root
//    does; the server's own routes shadow same-named files.

/// Seeds `chart.html` as the artifact plus the siblings the tree tests
/// reference, serves the artifact, and returns the bind plus a WS client
/// already subscribed (so a test that only reads HTTP simply drops it).
async fn serving_tree() -> (ActorFixture, SocketAddr, MarkedPathBuf<Absolute>) {
    let fixture = spawn_actor().await;
    let artifact = fixture.seed("chart.html", "<html><head><title>v1</title></head></html>");
    std::fs::write(
        fixture
            .dir
            .path
            .join("diagram.svg")
            .expect("join")
            .as_path(),
        "<svg xmlns=\"http://www.w3.org/2000/svg\"><rect/></svg>",
    )
    .expect("seed svg");
    std::fs::write(
        fixture.dir.path.join("data.json").expect("join").as_path(),
        r#"{"series":[1,2,3]}"#,
    )
    .expect("seed json");
    std::fs::write(
        fixture
            .dir
            .path
            .join("second.html")
            .expect("join")
            .as_path(),
        "<html><head><title>second</title></head><body>2</body></html>",
    )
    .expect("seed sibling html");
    let textures = fixture.dir.path.join("textures").expect("join");
    std::fs::create_dir_all(textures.as_path()).expect("mkdir textures");
    std::fs::write(
        textures.join("wall.png").expect("join").as_path(),
        b"\x89PNG\r\n\x1a\n",
    )
    .expect("seed png");
    std::fs::create_dir_all(fixture.dir.path.join("empty").expect("join").as_path())
        .expect("mkdir empty");

    let outcome = fixture
        .handle
        .serve(artifact.to_string_lossy().into_owned())
        .await
        .expect("serve succeeds");
    let bind = bind_of_url(&outcome.url);
    (fixture, bind, artifact)
}

#[rstest::rstest]
#[tokio::test]
async fn sibling_svg_serves_with_its_mime_type() {
    // Given a serving artifact with a sibling SVG.
    let (_fixture, bind, _artifact) = serving_tree().await;

    // When fetching the sibling by its root-relative path.
    let raw = http_get(bind, "/diagram.svg").await;

    // Then it serves 200 as SVG with the file's exact bytes.
    assert_eq!(status_of(&raw), 200, "{}", status_line(&raw));
    assert!(
        header_carries(&raw, "content-type", "image/svg+xml"),
        "{}",
        String::from_utf8_lossy(&raw)
    );
    assert!(body_of(&raw).contains("<rect/>"));
}

#[rstest::rstest]
#[tokio::test]
async fn sibling_json_serves_as_json() {
    // Given a serving artifact with a sibling data file.
    let (_fixture, bind, _artifact) = serving_tree().await;

    // When fetching it.
    let raw = http_get(bind, "/data.json").await;

    // Then it serves as JSON, byte for byte.
    assert_eq!(status_of(&raw), 200);
    assert!(header_carries(&raw, "content-type", "application/json"));
    assert_eq!(body_of(&raw), r#"{"series":[1,2,3]}"#);
}

#[rstest::rstest]
#[tokio::test]
async fn file_in_a_subdirectory_serves() {
    // Given a serving artifact with a nested texture.
    let (_fixture, bind, _artifact) = serving_tree().await;

    // When fetching the nested file by its depth.
    let raw = http_get(bind, "/textures/wall.png").await;

    // Then it serves 200 as PNG.
    assert_eq!(status_of(&raw), 200, "{}", status_line(&raw));
    assert!(header_carries(&raw, "content-type", "image/png"));
}

#[rstest::rstest]
#[tokio::test]
async fn sibling_html_serves_un_injected() {
    // Given a serving artifact with a sibling HTML page.
    let (_fixture, bind, _artifact) = serving_tree().await;

    // When fetching the sibling page.
    let raw = http_get(bind, "/second.html").await;

    // Then the response is the file's bytes with no reload or tracker snippet.
    let body = body_of(&raw);
    assert!(!body.contains("WebSocket"), "injected: {body}");
    assert!(!body.contains("canvas-telemetry"), "injected: {body}");
    assert_eq!(
        body,
        "<html><head><title>second</title></head><body>2</body></html>"
    );
}

#[rstest::rstest]
#[tokio::test]
async fn artifact_at_its_own_filename_serves_un_injected() {
    // Given a serving artifact.
    let (_fixture, bind, _artifact) = serving_tree().await;

    // When fetching the artifact by name instead of at `/`.
    let named = http_get(bind, "/chart.html").await;
    let root = http_get(bind, "/").await;

    // Then only `/` carries the injection; the named path is the plain file.
    assert!(
        !body_of(&named).contains("WebSocket"),
        "{}",
        body_of(&named)
    );
    assert!(body_of(&root).contains("WebSocket"));
}

#[rstest::rstest]
#[tokio::test]
async fn percent_encoded_path_serves_the_decoded_file() {
    // Given a serving artifact with a sibling SVG.
    let (_fixture, bind, _artifact) = serving_tree().await;

    // When fetching it with the first letter percent-encoded.
    let raw = http_get(bind, "/%64iagram.svg").await;

    // Then the decoded path serves.
    assert_eq!(status_of(&raw), 200, "{}", status_line(&raw));
}

#[rstest::rstest]
#[tokio::test]
async fn unknown_path_is_a_plain_404() {
    // Given a serving artifact.
    let (_fixture, bind, _artifact) = serving_tree().await;

    // When fetching a path that exists nowhere under the root.
    let raw = http_get(bind, "/nope.svg").await;

    // Then it is a 404 whose body names the path and carries no listing.
    assert_eq!(status_of(&raw), 404);
    assert!(body_of(&raw).contains("/nope.svg"));
    assert!(!body_of(&raw).contains("<li>"));
}

#[rstest::rstest]
#[case("/../secret.txt")]
#[case("/%2e%2e/secret.txt")]
#[case("/..%2fsecret.txt")]
#[case("/textures/../../secret.txt")]
#[case("/%2e%2e%2fsecret.txt")]
#[tokio::test]
async fn traversal_is_a_404_never_a_file(#[case] path: &'static str) {
    // Given a serving artifact with a secret one directory above the root.
    let (fixture, bind, _artifact) = serving_tree().await;
    let secret = fixture
        .dir
        .path
        .join("..")
        .expect("join")
        .join("secret.txt")
        .expect("join");
    std::fs::write(secret.as_path(), "SECRET").expect("seed secret");

    // When requesting it through a traversal shape.
    let raw = http_get(bind, path).await;

    // Then the response is a 404 and the secret is nowhere in it.
    assert_eq!(status_of(&raw), 404, "{path}: {}", status_line(&raw));
    assert!(!body_of(&raw).contains("SECRET"), "{path}");
}

#[cfg(unix)]
#[rstest::rstest]
#[tokio::test]
async fn symlink_outside_the_root_is_a_404() {
    // Given a serving artifact whose root holds a link to a directory above it.
    let (fixture, bind, _artifact) = serving_tree().await;
    let outside_dir = fixture.dir.path.join("..").expect("join");
    std::fs::write(
        outside_dir.join("leak.txt").expect("join").as_path(),
        "LEAK",
    )
    .expect("seed leak");
    std::os::unix::fs::symlink(
        outside_dir.as_path(),
        fixture.dir.path.join("linked").expect("join").as_path(),
    )
    .expect("symlink");

    // When requesting the file through the link.
    let raw = http_get(bind, "/linked/leak.txt").await;

    // Then it is a 404 and the outside file's bytes never appear.
    assert_eq!(status_of(&raw), 404, "{}", status_line(&raw));
    assert!(!body_of(&raw).contains("LEAK"));
}

#[rstest::rstest]
#[tokio::test]
async fn directory_request_lists_its_entries_with_relative_links() {
    // Given a serving artifact whose root holds files and a subdirectory.
    let (_fixture, bind, _artifact) = serving_tree().await;

    // When requesting the subdirectory.
    let raw = http_get(bind, "/textures/").await;

    // Then the response is an HTML listing linking the entry relative to it.
    assert_eq!(status_of(&raw), 200);
    assert!(header_carries(
        &raw,
        "content-type",
        "text/html; charset=utf-8"
    ));
    assert!(
        body_of(&raw).contains("<a href=\"wall.png\">wall.png</a>"),
        "{}",
        body_of(&raw)
    );
}

#[rstest::rstest]
#[tokio::test]
async fn directory_listing_links_resolve_to_200() {
    // Given a subdirectory holding a file and a nested directory, so the
    // listing carries both link shapes.
    //
    // The root itself is never listed: `/` is the artifact, by design,
    // so the root's entries are reachable only by name.
    let (fixture, bind, _artifact) = serving_tree().await;
    let textures = fixture.dir.path.join("textures").expect("join");
    std::fs::write(textures.join("floor.png").expect("join").as_path(), "png").expect("seed");
    std::fs::create_dir_all(textures.join("normal").expect("join").as_path()).expect("mkdir");
    std::fs::write(
        textures
            .join("normal")
            .expect("join")
            .join("bump.png")
            .expect("join")
            .as_path(),
        "png",
    )
    .expect("seed nested");
    let listing = body_of(&http_get(bind, "/textures/").await);

    // When following every link the listing carries.
    let hrefs: Vec<String> = listing
        .split("<a href=\"")
        .skip(1)
        .filter_map(|rest| rest.split('"').next().map(str::to_owned))
        .collect();

    // Then the listing carries a plain and a directory link, and each
    // resolves relative to `/textures/` to a 200.
    assert!(hrefs.contains(&"floor.png".to_owned()), "{listing}");
    assert!(hrefs.contains(&"normal/".to_owned()), "{listing}");
    for href in &hrefs {
        let raw = http_get(bind, &format!("/textures/{href}")).await;
        assert_eq!(status_of(&raw), 200, "{href}: {}", status_line(&raw));
    }
}

#[rstest::rstest]
#[tokio::test]
async fn nested_directory_link_resolves_from_a_slashless_directory_url() {
    // Given `notes/nested/deep.txt`, reached the way a user clicks: the
    // first directory requested without its trailing slash.
    let (fixture, bind, _artifact) = serving_tree().await;
    let notes = fixture.dir.path.join("notes").expect("join");
    std::fs::create_dir_all(notes.join("nested").expect("join").as_path()).expect("mkdir");
    std::fs::write(
        notes
            .join("nested")
            .expect("join")
            .join("deep.txt")
            .expect("join")
            .as_path(),
        "deep",
    )
    .expect("seed");

    // When following `/notes` the way a browser does: take the redirect,
    // then resolve the listing's `nested/` link against the slashed base.
    let first = http_get(bind, "/notes").await;
    assert_eq!(status_of(&first), 301, "{}", status_line(&first));
    let location = String::from_utf8_lossy(&first)
        .lines()
        .find_map(|l| l.strip_prefix("location: "))
        .unwrap_or("no location")
        .trim()
        .to_owned();
    assert_eq!(location, "/notes/");
    let listing = body_of(&http_get(bind, &location).await);
    assert!(
        listing.contains("<a href=\"nested/\">nested/</a>"),
        "{listing}"
    );

    // Then the link resolves to `/notes/nested/` — not `/nested/` — and
    // that page lists deep.txt, which serves.
    let nested = http_get(bind, "/notes/nested/").await;
    assert_eq!(status_of(&nested), 200, "{}", status_line(&nested));
    assert!(body_of(&nested).contains("deep.txt"));
    assert_eq!(
        status_of(&http_get(bind, "/notes/nested/deep.txt").await),
        200
    );
}

#[rstest::rstest]
#[tokio::test]
async fn empty_directory_lists_no_entries() {
    // Given a serving artifact whose root holds an empty directory.
    let (_fixture, bind, _artifact) = serving_tree().await;

    // When requesting it in its canonical, slashed form.
    let raw = http_get(bind, "/empty/").await;

    // Then the listing has no items.
    assert_eq!(status_of(&raw), 200);
    assert!(!body_of(&raw).contains("<li>"), "{}", body_of(&raw));
}

#[rstest::rstest]
#[case("/ws", "GET")]
#[case("/healthz", "GET")]
#[case("/reload", "GET")]
#[case("/metrics", "POST")]
#[case("/vendor", "GET")]
#[tokio::test]
async fn reserved_route_shadows_a_same_named_file(
    #[case] path: &'static str,
    #[case] method: &'static str,
) {
    // Given a serving artifact whose root holds a file under every reserved
    // name, with contents that would be unmistakable if served.
    let (fixture, bind, _artifact) = serving_tree().await;
    let name = path.trim_start_matches('/');
    std::fs::write(
        fixture.dir.path.join(name).expect("join").as_path(),
        "SHADOWED-FILE-CONTENT",
    )
    .expect("seed reserved name");

    // When requesting the reserved path with the method its route defines.
    let raw = http_request(bind, method, path).await;

    // Then the route answers and the file's content is nowhere in the response.
    let text = String::from_utf8_lossy(&raw);
    assert!(
        !text.contains("SHADOWED-FILE-CONTENT"),
        "{method} {path} served the file: {text}"
    );
}

#[rstest::rstest]
#[case("/healthz", "POST")]
#[case("/reload", "DELETE")]
#[case("/metrics", "GET")]
#[case("/ws", "POST")]
#[tokio::test]
async fn wrong_method_on_a_reserved_route_is_405_not_a_file(
    #[case] path: &'static str,
    #[case] method: &'static str,
) {
    // Given a serving artifact whose root holds a file under the reserved name.
    let (fixture, bind, _artifact) = serving_tree().await;
    let name = path.trim_start_matches('/');
    std::fs::write(
        fixture.dir.path.join(name).expect("join").as_path(),
        "SHADOWED-FILE-CONTENT",
    )
    .expect("seed reserved name");

    // When requesting the reserved path with a method its route does not define.
    let raw = http_request(bind, method, path).await;

    // Then the answer is 405 and never the file.
    assert_eq!(
        status_of(&raw),
        405,
        "{method} {path}: {}",
        status_line(&raw)
    );
    assert!(!String::from_utf8_lossy(&raw).contains("SHADOWED-FILE-CONTENT"));
}

#[rstest::rstest]
#[tokio::test]
async fn non_get_on_a_file_path_is_405() {
    // Given a serving artifact with a sibling.
    let (_fixture, bind, _artifact) = serving_tree().await;

    // When POSTing to the sibling's path.
    let raw = http_request(bind, "POST", "/diagram.svg").await;

    // Then the answer is 405 naming GET and HEAD as allowed.
    assert_eq!(status_of(&raw), 405, "{}", status_line(&raw));
    assert!(
        header_carries(&raw, "allow", "GET, HEAD"),
        "{}",
        String::from_utf8_lossy(&raw)
    );
}

#[rstest::rstest]
#[tokio::test]
async fn retarget_re_roots_the_served_tree() {
    // Given a serving artifact with a sibling, and a second artifact in
    // another directory with its own sibling.
    let (fixture, bind, _artifact) = serving_tree().await;
    let other = jinn_testutil::retained_tempdir();
    let second = other.path.join("second.html").expect("join");
    std::fs::write(
        second.as_path(),
        "<html><head><title>r2</title></head></html>",
    )
    .expect("seed second");
    std::fs::write(
        other.path.join("only-here.txt").expect("join").as_path(),
        "here",
    )
    .expect("seed sibling");

    // When re-targeting to the second artifact.
    fixture
        .handle
        .serve(second.to_string_lossy().into_owned())
        .await
        .expect("retarget succeeds");

    // Then the previous root's sibling is gone and the new root's serves.
    assert_eq!(status_of(&http_get(bind, "/diagram.svg").await), 404);
    let raw = http_get(bind, "/only-here.txt").await;
    assert_eq!(status_of(&raw), 200, "{}", status_line(&raw));
    assert_eq!(body_of(&raw), "here");
}

#[rstest::rstest]
#[tokio::test]
async fn nested_file_edit_pushes_a_reload() {
    // Given a serving artifact with a connected browser and a nested file.
    let (fixture, bind, artifact) = serving_tree().await;
    let ws = ws_connect(bind).await;
    ws_send_handshake_done(&ws).await;
    let _ = artifact;

    // When a nested file changes.
    let nested = fixture
        .dir
        .path
        .join("textures")
        .expect("join")
        .join("wall.png")
        .expect("join");
    atomic_write(nested.as_path(), "changed");

    // Then the browser is told to reload.
    assert_eq!(ws_read_frame(&ws).await, "reload");
}

#[rstest::rstest]
#[tokio::test]
async fn file_created_in_a_new_subdirectory_serves_without_a_reserve() {
    // Given a serving artifact.
    let (fixture, bind, _artifact) = serving_tree().await;

    // When a subdirectory that did not exist at serve time gains a file.
    let fresh = fixture.dir.path.join("fresh").expect("join");
    std::fs::create_dir_all(fresh.as_path()).expect("mkdir fresh");
    std::fs::write(
        fresh.join("new.json").expect("join").as_path(),
        "{\"new\":true}",
    )
    .expect("seed new");

    // Then the file serves — the tree is read per request, not indexed at serve.
    let raw = http_get(bind, "/fresh/new.json").await;
    assert_eq!(status_of(&raw), 200, "{}", status_line(&raw));
}
