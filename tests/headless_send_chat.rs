//! Process-level tests for `jinn headless send-chat`: the real binary, a
//! scratch jinn rooted under a temp directory, and a mock OpenAI-compatible
//! provider on a loopback port. The command must run its one turn to
//! completion, print the transcript, and exit by the turn's outcome — 0 when
//! it completed, 1 when it ended in an error entry.
//!
//! `headless` is a debug-only command (`cfg(debug_assertions)`), so this
//! file compiles only under a debug profile; a release test build sees no
//! tests here.
#![cfg(debug_assertions)]
#![allow(
    clippy::expect_used,
    clippy::panic,
    reason = "integration test: a failed spawn or IO step is the test's failure channel"
)]

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::Arc;
use std::time::Duration;

use marked_path::MarkedPathAccess;

/// Resolves the built `jinn` binary for integration tests.
#[expect(
    clippy::disallowed_types,
    reason = "cargo's CARGO_BIN_EXE plumbing, consumed only as a std::process::Command program"
)]
fn jinn_bin() -> std::path::PathBuf {
    std::env::var_os("CARGO_BIN_EXE_jinn")
        .map(std::path::PathBuf::from)
        .expect("CARGO_BIN_EXE_jinn not set; this file builds only as a test target")
}

/// A loopback OpenAI-compatible server: answers `POST /v1/chat/completions`
/// with a streamed reply, or with a 500, by the `mode` it was built with.
/// One thread accepts connections until the struct is dropped.
struct MockProvider {
    /// `http://127.0.0.1:<port>/v1`, the block's `base_url`.
    base_url: String,
    /// How many chat requests arrived, so a test can prove the turn reached
    /// the provider exactly once.
    requests: Arc<std::sync::atomic::AtomicUsize>,
    /// The accept loop's stop signal; set on drop.
    stop: Arc<std::sync::atomic::AtomicBool>,
    /// The accept thread's join handle.
    thread: Option<std::thread::JoinHandle<()>>,
}

/// What the mock answers a chat request with.
#[derive(Clone, Copy)]
enum Reply {
    /// One content chunk, `Hello from the mock`, then `[DONE]`.
    Text,
    /// HTTP 400 with an error body: a deterministic refusal the retry
    /// tier does not retry, so the turn ends in an error entry at once.
    BadRequest,
}

impl MockProvider {
    /// Binds a loopback listener and starts the accept loop for `reply`.
    fn spawn(reply: Reply) -> Self {
        use std::sync::atomic::{AtomicBool, AtomicUsize};
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind a loopback port");
        let port = listener.local_addr().expect("bound").port();
        let requests = Arc::new(AtomicUsize::new(0));
        let stop = Arc::new(AtomicBool::new(false));
        let thread = {
            let requests = requests.clone();
            let stop = stop.clone();
            std::thread::spawn(move || {
                listener.set_nonblocking(true).expect("nonblocking accept");
                while !stop.load(Ordering::SeqCst) {
                    match listener.accept() {
                        Ok((stream, _)) => {
                            requests.fetch_add(1, Ordering::SeqCst);
                            let _ = serve_one(stream, reply);
                        }
                        Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                            std::thread::sleep(Duration::from_millis(5));
                        }
                        Err(_) => break,
                    }
                }
            })
        };
        Self {
            base_url: format!("http://127.0.0.1:{port}/v1"),
            requests,
            stop,
            thread: Some(thread),
        }
    }

    /// How many chat requests have arrived so far.
    fn requests(&self) -> usize {
        self.requests.load(Ordering::SeqCst)
    }
}

impl Drop for MockProvider {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

use std::sync::atomic::Ordering;

/// Reads one HTTP request off `stream` (headers plus a Content-Length body)
/// and writes `reply` back as the response.
fn serve_one(mut stream: TcpStream, reply: Reply) -> std::io::Result<()> {
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut line = String::new();
    let mut content_length = 0usize;
    loop {
        line.clear();
        if reader.read_line(&mut line)? == 0 {
            return Ok(());
        }
        let trimmed = line.trim_end();
        if trimmed.is_empty() {
            break;
        }
        if let Some(value) = trimmed
            .to_ascii_lowercase()
            .strip_prefix("content-length:")
            .map(str::trim)
        {
            content_length = value.parse().unwrap_or(0);
        }
    }
    let mut body = vec![0u8; content_length];
    if content_length > 0 {
        reader.read_exact(&mut body)?;
    }
    match reply {
        Reply::Text => {
            stream.write_all(
                b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n",
            )?;
            stream.write_all(
                b"data: {\"id\":\"x\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"Hello from the mock\"},\"finish_reason\":null}]}\n\n",
            )?;
            stream.write_all(
                b"data: {\"id\":\"x\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
            )?;
            stream.write_all(b"data: [DONE]\n\n")?;
        }
        Reply::BadRequest => {
            let body =
                b"{\"error\":{\"message\":\"mock refusal\",\"type\":\"invalid_request_error\"}}";
            stream.write_all(
                format!(
                    "HTTP/1.1 400 Bad Request\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                    body.len()
                )
                .as_bytes(),
            )?;
            stream.write_all(body)?;
        }
    }
    stream.flush()
}

/// A scratch jinn: a temp root with `jinn install` run, an `openai-compat`
/// block pointed at the mock, and `state.toml` pre-selecting the block's
/// model so the turn dispatches without a picker.
struct Scratch {
    /// The temp root every jinn base rebinds under; kept alive for the run.
    dir: jinn_testutil::JinnTempDir,
}

impl Scratch {
    /// Runs `jinn install` under a fresh root, then writes the two files.
    fn install(provider: &MockProvider) -> Self {
        let dir = jinn_testutil::tempdir();
        let root = dir.path.as_path();
        let bin = jinn_bin();
        let output = std::process::Command::new(&bin)
            .env("JINN_PATHS_ROOT", root)
            .arg("--db-path")
            .arg(root.join("sessions.db"))
            .arg("install")
            .output()
            .expect("run jinn install");
        assert!(
            output.status.success(),
            "jinn install failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let config = root.join("config").join("jinn");
        // The web UI binds a FIXED port by default, and the three tests in
        // this file run concurrently: each scratch takes its own port, read
        // from a listener bound to :0 and released before the run.
        let webui_port = {
            let probe = TcpListener::bind("127.0.0.1:0").expect("bind a probe port");
            probe.local_addr().expect("bound").port()
        };
        let jinn_toml = config.join("jinn.toml");
        let document = std::fs::read_to_string(&jinn_toml).expect("install seeded jinn.toml");
        std::fs::write(
            &jinn_toml,
            document.replacen(
                "bind = \"127.0.0.1:8388\"",
                &format!("bind = \"127.0.0.1:{webui_port}\""),
                1,
            ),
        )
        .expect("give this scratch its own [webui] port");
        std::fs::write(
            config.join("providers.toml"),
            format!(
                "[providers.mock]\nbackend = \"openai-compat\"\nbase_url = \"{}/\"\nrequires_key = false\nmodels = [\"model-v2\"]\n",
                provider.base_url
            ),
        )
        .expect("write providers.toml");
        let state = root.join("state").join("jinn");
        std::fs::create_dir_all(&state).expect("create the state dir");
        std::fs::write(
            state.join("state.toml"),
            "last_model = {single = \"mock/model-v2\"}\n",
        )
        .expect("write state.toml");
        Self { dir }
    }

    /// Runs `jinn headless <args>` under this root and returns the output.
    fn headless(&self, args: &[&str]) -> std::process::Output {
        let root = self.dir.path.as_path();
        let log = root.join("jinn.log");
        std::process::Command::new(jinn_bin())
            .env("JINN_PATHS_ROOT", root)
            .arg("--db-path")
            .arg(root.join("sessions.db"))
            .arg("--log-file")
            .arg(&log)
            .arg("headless")
            .args(args)
            .output()
            .expect("run jinn headless")
    }
}

/// Strips the harness's stdout noise and returns the transcript lines:
/// those of the form `[kind] text`.
fn transcript_lines(stdout: &str) -> Vec<&str> {
    stdout
        .lines()
        .filter(|line| line.starts_with('['))
        .collect()
}

#[rstest::rstest]
#[test]
#[timeout(Duration::from_secs(180))]
fn send_chat_runs_one_turn_and_exits_zero() {
    // Given a scratch jinn on a mock provider that answers with text.
    let provider = MockProvider::spawn(Reply::Text);
    let scratch = Scratch::install(&provider);

    // When running `jinn headless send-chat "say hi"`.
    let output = scratch.headless(&["send-chat", "say hi"]);

    // Then the process exits 0.
    assert!(
        output.status.code() == Some(0),
        "expected exit 0, got {:?}; stderr: {}",
        output.status.code(),
        String::from_utf8_lossy(&output.stderr)
    );

    // And the provider saw exactly one request.
    assert_eq!(provider.requests(), 1, "the turn must reach the mock once");

    // And the transcript printed the reply.
    let stdout = String::from_utf8_lossy(&output.stdout);
    let lines = transcript_lines(&stdout);
    assert!(
        lines.iter().any(|l| l.contains("Hello from the mock")),
        "expected the mock's reply on stdout; got: {lines:?}"
    );
}

#[rstest::rstest]
#[test]
#[timeout(Duration::from_secs(180))]
fn send_chat_exits_one_when_the_turn_errors() {
    // Given a scratch jinn on a mock provider that refuses every request.
    let provider = MockProvider::spawn(Reply::BadRequest);
    let scratch = Scratch::install(&provider);

    // When running `jinn headless send-chat "say hi"`.
    let output = scratch.headless(&["send-chat", "say hi"]);

    // Then the process exits 1.
    assert!(
        output.status.code() == Some(1),
        "expected exit 1, got {:?}; stderr: {}",
        output.status.code(),
        String::from_utf8_lossy(&output.stderr)
    );

    // And the transcript printed an error entry.
    let stdout = String::from_utf8_lossy(&output.stdout);
    let lines = transcript_lines(&stdout);
    assert!(
        lines.iter().any(|l| l.starts_with("[error]")),
        "expected an [error] line on stdout; got: {lines:?}"
    );
}

#[rstest::rstest]
#[test]
#[timeout(Duration::from_secs(180))]
fn script_still_runs_and_exits_zero() {
    // Given a scratch jinn and a keystroke script that does nothing.
    let provider = MockProvider::spawn(Reply::Text);
    let scratch = Scratch::install(&provider);
    let script = scratch
        .dir
        .path
        .join("empty.jinn-script")
        .expect("typed root joins a bare name");
    std::fs::write(&script, "").expect("write the script");

    // When running `jinn headless script <path>`.
    let output = scratch.headless(&["script", script.to_str().expect("utf-8 path")]);

    // Then the process exits 0: the script path is unchanged.
    assert!(
        output.status.code() == Some(0),
        "expected exit 0, got {:?}; stderr: {}",
        output.status.code(),
        String::from_utf8_lossy(&output.stderr)
    );
}
