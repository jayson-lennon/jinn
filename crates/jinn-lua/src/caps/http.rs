//! The `jinn.http` capability: one blocking HTTP request per call.
//!
//! The client is reqwest's blocking mode on the rustls provider `main`
//! installs at startup (a test binary installs its own through the same
//! entry). Redirects follow reqwest's default (up to ten). One client is
//! built per script run, held in the [`Caps`] context.
//!
//! The request takes a table `{method?, url, headers?, body?}` and the
//! response is a table `{status, headers, body}` — headers a name→value
//! table (multi-value headers keep the last value, the ordinary scripting
//! shape), body the response's raw bytes as a Lua string. Lua strings are
//! 8-bit clean, so an image, an archive, or any other non-UTF-8 body
//! reaches the script byte for byte; a text body is the text.

use std::rc::Rc;
use std::time::{Duration, Instant};

use mlua::Lua;
use mlua::Table;

use crate::caps::Caps;

/// Registers `jinn.http.request`.
///
/// # Errors
///
/// Propagates any registration failure (harness-side, not script-side).
pub fn inject(lua: &Lua, jinn: &Table, caps: &Rc<Caps>) -> mlua::Result<()> {
    let request_caps = Rc::clone(caps);
    let family = lua.create_table()?;
    family.raw_set(
        "request",
        lua.create_function(move |lua, request: Table| run_request(lua, &request_caps, &request))?,
    )?;
    jinn.raw_set("http", family)?;
    Ok(())
}

/// Runs one request table through the blocking client.
///
/// Visible to the `llm` family, which rides this exact path so `JINN_PORT`
/// resolution and the session header come for free.
pub(super) fn run_request(lua: &Lua, caps: &Rc<Caps>, request: &Table) -> mlua::Result<Table> {
    let url: String = request.get("url")?;
    let method: Option<String> = request.get("method").ok();
    let url = resolve_url(&url, caps.port)?;

    let builder = caps.http.request(method_name(method)?, &url);
    // The caller's session goes on first, before the script's own headers:
    // `apply_headers` returns early when the script passed none, and that
    // bare case is exactly the one `/run` must still see the header for.
    let builder = match &caps.session_id {
        Some(id) => builder.header(super::SESSION_HEADER, id),
        None => builder,
    };
    let builder = builder
        .apply_timeout(request.get::<Option<u64>>("timeout")?)
        .apply_headers(request.get::<Option<Table>>("headers")?)?
        .apply_body(request.get::<Option<mlua::LuaString>>("body")?);

    // The VM's deadline interrupt only fires between Lua instructions, so
    // it cannot reach this blocking call. It would fire on the very next
    // instruction after a slow request returns, killing the script before
    // it could use the reply it waited for. Extending the deadline by the
    // wait makes the budget count compute, not network.
    let started = Instant::now();
    let sent = builder.send();
    extend_deadline_by_the_wait(caps, started);
    caps.check_deadline()?;
    let response =
        sent.map_err(|error| mlua::Error::runtime(format!("request to `{url}` failed: {error}")))?;

    let status = response.status().as_u16();

    let headers = lua.create_table()?;
    for (name, value) in response.headers() {
        let Ok(value) = value.to_str() else {
            continue;
        };
        headers.raw_set(name.as_str(), value)?;
    }

    let body = response
        .bytes()
        .map_err(|error| mlua::Error::runtime(format!("cannot read the response body: {error}")))?;

    let result = lua.create_table()?;
    result.raw_set("status", mlua::Integer::from(status))?;
    result.raw_set("headers", headers)?;
    result.raw_set("body", lua.create_string(body.as_ref())?)?;
    Ok(result)
}

/// The response's `body` as text, for the families that ride
/// [`run_request`] and decode a JSON document from the reply.
///
/// The body is raw bytes, and a non-200 from a proxy or a misrouted port
/// can be an HTML error page in any encoding. Those families put the body
/// in an error message, never re-emit it, so one lossy conversion here
/// keeps a stray byte from raising a conversion error over the status
/// the script needs to see.
pub(super) fn body_as_text(response: &Table) -> mlua::Result<String> {
    let body: mlua::LuaString = response.get("body")?;
    Ok(String::from_utf8_lossy(&body.as_bytes()).into_owned())
}

/// The url the request goes to. A bare path (`"/run"`) is the instance
/// that launched this script: the bash tool exports its listener's port
/// as `JINN_PORT`, read once at capture. With no port — a bare terminal,
/// no jinn — a bare path is a script error naming the fix rather than a
/// guess at "the newest instance", which with two running is wrong half
/// the time. An absolute url is used as given.
fn resolve_url(url: &str, port: Option<u16>) -> mlua::Result<String> {
    match (url.starts_with('/'), port) {
        (true, Some(port)) => Ok(format!("http://127.0.0.1:{port}{url}")),
        (true, None) => Err(mlua::Error::runtime(format!(
            "a bare-path url (`{url}`) needs the launching instance's port, and `{}` is unset: pass an absolute url, or run the script from a jinn session",
            super::PORT_ENV_VAR
        ))),
        (false, _) => Ok(url.to_owned()),
    }
}

/// The method word, defaulting to GET; a word outside the HTTP method
/// grammar is a script error naming it. (reqwest accepts any token as a
/// method and only fails on the network hop, so the method grammar is
/// validated here — a "NOTAMETHOD" must be rejected at the table, not
/// surface as a connection error.)
fn method_name(method: Option<String>) -> mlua::Result<reqwest::Method> {
    const KNOWN: [&str; 9] = [
        "GET", "HEAD", "POST", "PUT", "DELETE", "OPTIONS", "PATCH", "TRACE", "CONNECT",
    ];
    let Some(word) = method else {
        return Ok(reqwest::Method::GET);
    };
    let upper = word.to_uppercase();
    if KNOWN.contains(&upper.as_str()) {
        // Inside the grammar by construction; an Err here is impossible,
        // but this function returns Result, so map it instead of panicking.
        reqwest::Method::from_bytes(upper.as_bytes())
            .map_err(|error| mlua::Error::runtime(format!("invalid method `{word}`: {error}")))
    } else {
        Err(mlua::Error::runtime(format!(
            "unknown method `{word}`: not one of {KNOWN:?}"
        )))
    }
}

/// Moves the script deadline forward by however long a blocking call took,
/// so the VM interrupt does not kill the script on the instruction after a
/// reply it waited for. A script with no deadline stays that way.
fn extend_deadline_by_the_wait(caps: &Caps, started: Instant) {
    if let Some(deadline) = caps.deadline.get() {
        caps.deadline.set(Some(deadline + started.elapsed()));
    }
}

/// The default per-request timeout, in seconds. A network wait is not
/// script compute, and no request should die at a budget meant for a loop.
const DEFAULT_REQUEST_TIMEOUT_SECS: u64 = 120;

/// A request builder mid-assembly, so each optional field is one named
/// step instead of a nested match.
trait RequestApplying {
    /// `None` is the default, `Some(0)` disables the client timeout, and
    /// any other value is the budget in seconds for this one request.
    fn apply_timeout(self, timeout: Option<u64>) -> Self;
    /// Applies the script's headers, raising when a name or value is not
    /// UTF-8 — an HTTP header is text on the wire, and dropping it, or
    /// every header, would send a request the script did not write.
    ///
    /// # Errors
    ///
    /// Returns the string-conversion error from the offending header.
    fn apply_headers(self, headers: Option<Table>) -> mlua::Result<Self>
    where
        Self: Sized;
    /// `body` is a Lua string, so a script may POST raw bytes as-is.
    fn apply_body(self, body: Option<mlua::LuaString>) -> Self;
}

impl RequestApplying for reqwest::blocking::RequestBuilder {
    fn apply_timeout(self, timeout: Option<u64>) -> Self {
        match timeout {
            Some(0) => self,
            Some(secs) => self.timeout(Duration::from_secs(secs)),
            None => self.timeout(Duration::from_secs(DEFAULT_REQUEST_TIMEOUT_SECS)),
        }
    }

    fn apply_headers(self, headers: Option<Table>) -> mlua::Result<Self> {
        let Some(headers) = headers else {
            return Ok(self);
        };
        let pairs: Vec<(String, String)> = headers
            .pairs::<String, String>()
            .collect::<mlua::Result<Vec<(String, String)>>>()
            .map_err(|error| {
                mlua::Error::runtime(format!(
                    "cannot set the request headers: a header name or value is not UTF-8: {error}"
                ))
            })?;
        let mut builder = self;
        for (name, value) in pairs {
            builder = builder.header(name, value);
        }
        Ok(builder)
    }

    fn apply_body(self, body: Option<mlua::LuaString>) -> Self {
        match body {
            Some(body) => {
                let bytes = body.as_bytes();
                self.body(bytes.to_vec())
            }
            None => self,
        }
    }
}

/// The root crate's crypto-provider installer, reachable from this
/// module's tests.
#[cfg(test)]
use crate::install_crypto_provider;

#[cfg(test)]
mod tests {
    #![allow(
        clippy::expect_used,
        clippy::panic,
        clippy::unwrap_used,
        reason = "test assertions need expect/panic to state what went wrong"
    )]

    use std::rc::Rc;

    use super::*;
    use crate::caps::Caps;

    /// A Caps carrying a blocking client, against a fresh temp cwd.
    fn http_caps() -> (Rc<Caps>, jinn_testutil::temp::JinnTempDir) {
        let dir = jinn_testutil::tempdir();
        let client = reqwest::blocking::Client::new();
        (
            Rc::new(Caps::with_http(Vec::new(), dir.path.clone(), None, client)),
            dir,
        )
    }

    /// The same caps, but as if launched from inside session `id`: the
    /// bash tool exported it and `Caps::new` captured it.
    fn http_caps_in_session(id: &str) -> (Rc<Caps>, jinn_testutil::temp::JinnTempDir) {
        let dir = jinn_testutil::tempdir();
        let client = reqwest::blocking::Client::new();
        let mut caps = Caps::with_http(Vec::new(), dir.path.clone(), None, client);
        caps.session_id = Some(id.to_owned());
        (Rc::new(caps), dir)
    }

    /// The same caps, but as if launched from an instance whose listener
    /// bound `port`: the bash tool exported it and `Caps::new` captured it.
    fn http_caps_from_instance(port: u16) -> (Rc<Caps>, jinn_testutil::temp::JinnTempDir) {
        let dir = jinn_testutil::tempdir();
        let client = reqwest::blocking::Client::new();
        let mut caps = Caps::with_http(Vec::new(), dir.path.clone(), None, client);
        caps.port = Some(port);
        (Rc::new(caps), dir)
    }

    /// A request table built in the given VM (the capability closure reads
    /// it inside that VM, so the table must belong to it).
    fn request_table(lua: &Lua, method: &str, url: &str) -> Table {
        let table = lua.create_table().expect("table");
        table.raw_set("method", method).expect("method");
        table.raw_set("url", url).expect("url");
        table
    }

    #[rstest::rstest]
    #[test]
    fn request_returns_status_and_body_from_a_mock_server() {
        // Given a mock server answering 200 with a fixed body.
        install_crypto_provider();
        let mut server = mockito::Server::new();
        let mock = server
            .mock("GET", "/thing")
            .with_status(200)
            .with_body("jinn-http-body")
            .create();
        let (caps, _dir) = http_caps();
        let lua = Lua::new();
        let jinn = lua.create_table().expect("table");
        inject(&lua, &jinn, &caps).expect("injects");
        let request: mlua::Function = jinn
            .get::<mlua::Table>("http")
            .expect("http family")
            .get("request")
            .expect("request");

        // When requesting the mocked path.
        let table = request_table(&lua, "GET", &format!("{}/thing", server.url()));
        let response: Table = request.call(table).expect("request runs");

        // Then the status and body come back.
        let status: mlua::Integer = response.get("status").expect("status");
        let body: String = response.get("body").expect("body");
        assert_eq!(status, 200);
        assert_eq!(body, "jinn-http-body");
        mock.assert();
    }

    /// The eight bytes every PNG starts with: `89` is invalid UTF-8, so a
    /// lossy conversion turns it into `EF BF BD` and the file is no longer
    /// a PNG. Any body with a byte above `7F` would do; this is the one
    /// that was actually ruined.
    const PNG_SIGNATURE: &[u8] = b"\x89PNG\r\n\x1a\n";

    #[rstest::rstest]
    #[test]
    fn request_returns_the_body_byte_for_byte_when_it_is_not_utf8() {
        // Given a mock server answering with a PNG signature.
        install_crypto_provider();
        let mut server = mockito::Server::new();
        let mock = server
            .mock("GET", "/image.png")
            .with_status(200)
            .with_body(PNG_SIGNATURE)
            .create();
        let (caps, _dir) = http_caps();
        let lua = Lua::new();
        let jinn = lua.create_table().expect("table");
        inject(&lua, &jinn, &caps).expect("injects");
        let request: mlua::Function = jinn
            .get::<mlua::Table>("http")
            .expect("http family")
            .get("request")
            .expect("request");

        // When requesting the image.
        let table = request_table(&lua, "GET", &format!("{}/image.png", server.url()));
        let response: Table = request.call(table).expect("request runs");

        // Then the body is the exact bytes, not a lossy conversion of them.
        let body: mlua::LuaString = response.get("body").expect("body");
        assert_eq!(&*body.as_bytes(), PNG_SIGNATURE);
        mock.assert();
    }

    #[rstest::rstest]
    #[test]
    fn request_sends_a_non_utf8_body_as_given() {
        // Given a listener that answers 200 and hands back the bytes it
        // received. mockito's matchers compare a body as text, so the
        // byte-exact claim is checked against what the socket really got.
        install_crypto_provider();
        let (port, received) = capture_server();
        let (caps, _dir) = http_caps();
        let lua = Lua::new();
        let jinn = lua.create_table().expect("table");
        inject(&lua, &jinn, &caps).expect("injects");
        let request: mlua::Function = jinn
            .get::<mlua::Table>("http")
            .expect("http family")
            .get("request")
            .expect("request");

        // When posting a body built from the raw bytes.
        let table = request_table(&lua, "POST", &format!("http://127.0.0.1:{port}/upload"));
        table
            .raw_set(
                "body",
                lua.create_string(PNG_SIGNATURE).expect("body string"),
            )
            .expect("body set");
        let response: Table = request.call(table).expect("request runs");
        drop(response);

        // Then the server saw the bytes unaltered.
        let received = received.recv().expect("the server got the request");
        assert_eq!(received, PNG_SIGNATURE);
    }

    /// A listener that reads one request (headers, then `content-length`
    /// bytes of body), answers 200, and sends the body bytes back on the
    /// channel. Returns the port it bound and the receiving end.
    fn capture_server() -> (u16, std::sync::mpsc::Receiver<Vec<u8>>) {
        use std::io::{Read as _, Write as _};

        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("capture binds");
        let port = listener.local_addr().expect("capture addr").port();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let Ok((mut stream, _)) = listener.accept() else {
                return;
            };
            let mut buf = Vec::new();
            let mut chunk = [0u8; 4096];
            // Read until the end of the headers, then the declared body.
            let header_end = loop {
                if let Some(at) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                    break at + 4;
                }
                let n = stream.read(&mut chunk).expect("read request");
                assert!(n > 0, "connection closed before the headers ended");
                buf.extend_from_slice(chunk.get(..n).expect("n is a read count"));
            };
            let head = String::from_utf8_lossy(
                buf.get(..header_end)
                    .expect("header_end is a position inside buf"),
            )
            .into_owned();
            let len: usize = head
                .lines()
                .find_map(|line| {
                    let lower = line.to_ascii_lowercase();
                    lower.strip_prefix("content-length:").map(str::to_owned)
                })
                .expect("a content-length header")
                .trim()
                .parse()
                .expect("content-length is a number");
            while buf.len() < header_end + len {
                let n = stream.read(&mut chunk).expect("read body");
                assert!(n > 0, "connection closed before the body ended");
                buf.extend_from_slice(chunk.get(..n).expect("n is a read count"));
            }
            let body = buf
                .get(header_end..header_end + len)
                .expect("the body lies inside what was read")
                .to_vec();
            let _ = tx.send(body);
            let _ = stream
                .write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 0\r\nconnection: close\r\n\r\n");
        });
        (port, rx)
    }

    /// A Lua string no UTF-8 decoder accepts.
    const NOT_UTF8: &[u8] = b"\x89PNG\xff";

    #[rstest::rstest]
    #[test]
    fn request_with_a_non_utf8_header_value_raises_instead_of_dropping_the_headers() {
        // Given a request carrying one valid header and one whose value is not UTF-8.
        install_crypto_provider();
        let (caps, _dir) = http_caps();
        let lua = Lua::new();
        let jinn = lua.create_table().expect("table");
        inject(&lua, &jinn, &caps).expect("injects");
        let request: mlua::Function = jinn
            .get::<mlua::Table>("http")
            .expect("http family")
            .get("request")
            .expect("request");
        let table = request_table(&lua, "GET", "http://127.0.0.1:1/");
        let headers = lua.create_table().expect("headers");
        headers.raw_set("x-ok", "fine").expect("header");
        headers
            .raw_set("x-bad", lua.create_string(NOT_UTF8).expect("string"))
            .expect("header");
        table.raw_set("headers", headers).expect("headers set");

        // When making the request.
        let result: mlua::Result<Table> = request.call(table);

        // Then it raises before anything is sent, rather than sending no headers.
        let error = result.expect_err("a header that is not text raises");
        let message = error.to_string();
        assert!(message.contains("request headers"), "got: {message}");
        assert!(message.contains("not UTF-8"), "got: {message}");
    }

    #[rstest::rstest]
    #[test]
    fn request_resolves_a_bare_path_against_the_launching_instance() {
        // Given a mock server standing in for the launching instance, and
        // caps captured with its port.
        install_crypto_provider();
        let mut server = mockito::Server::new();
        let mock = server
            .mock("POST", "/run")
            .with_status(200)
            .with_body("from-the-instance")
            .create();
        let port = server
            .host_with_port()
            .rsplit(':')
            .next()
            .and_then(|port| port.parse::<u16>().ok())
            .expect("mockito listens on 127.0.0.1:<port>");
        let (caps, _dir) = http_caps_from_instance(port);
        let lua = Lua::new();
        let jinn = lua.create_table().expect("table");
        inject(&lua, &jinn, &caps).expect("injects");
        let request: mlua::Function = jinn
            .get::<mlua::Table>("http")
            .expect("http family")
            .get("request")
            .expect("request");

        // When the script names only the path.
        let table = request_table(&lua, "POST", "/run");
        let response: Table = request.call(table).expect("request runs");

        // Then it reached the launching instance without the script naming it.
        let body: String = response.get("body").expect("body");
        assert_eq!(body, "from-the-instance");
        mock.assert();
    }

    #[rstest::rstest]
    #[test]
    fn request_without_a_port_refuses_a_bare_path_and_names_the_fix() {
        // Given caps captured from a bare terminal: no instance, no port.
        install_crypto_provider();
        let (caps, _dir) = http_caps();
        let lua = Lua::new();
        let jinn = lua.create_table().expect("table");
        inject(&lua, &jinn, &caps).expect("injects");
        let request: mlua::Function = jinn
            .get::<mlua::Table>("http")
            .expect("http family")
            .get("request")
            .expect("request");

        // When the script names only the path.
        let table = request_table(&lua, "POST", "/run");
        let error = request.call::<Table>(table).expect_err("no port, no guess");

        // Then the error names the variable and the two ways out, and no
        // request went anywhere.
        let message = error.to_string();
        assert!(message.contains("JINN_PORT"), "got: {message}");
        assert!(message.contains("absolute url"), "got: {message}");
        assert!(message.contains("jinn session"), "got: {message}");
    }

    #[rstest::rstest]
    #[test]
    fn request_uses_an_absolute_url_as_given_even_with_a_port() {
        // Given caps captured with a port that names a server with nothing
        // on it, and an absolute url pointing at a mock.
        install_crypto_provider();
        let mut server = mockito::Server::new();
        let mock = server.mock("GET", "/elsewhere").with_status(200).create();
        let (caps, _dir) = http_caps_from_instance(1);
        let lua = Lua::new();
        let jinn = lua.create_table().expect("table");
        inject(&lua, &jinn, &caps).expect("injects");
        let request: mlua::Function = jinn
            .get::<mlua::Table>("http")
            .expect("http family")
            .get("request")
            .expect("request");

        // When the script names the full url.
        let table = request_table(&lua, "GET", &format!("{}/elsewhere", server.url()));
        let response: Table = request.call(table).expect("request runs");
        drop(response);

        // Then the absolute url won; the captured port was not consulted.
        mock.assert();
    }

    /// A listener that accepts, holds each connection open for `stall`,
    /// and then answers 200. Returns the port it bound. mockito cannot
    /// delay a response, so this stands in for a slow server.
    fn stall_server(stall: Duration) -> u16 {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("stall binds");
        let port = listener.local_addr().expect("stall addr").port();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else {
                    return;
                };
                std::thread::sleep(stall);
                // Answer, so a client that outlasted the stall gets a real
                // reply rather than a closed socket.
                let _ = std::io::Write::write_all(
                    &mut stream,
                    b"HTTP/1.1 200 OK\r\ncontent-length: 2\r\nconnection: close\r\n\r\nok",
                );
            }
        });
        port
    }

    #[rstest::rstest]
    #[test]
    fn request_applies_the_default_timeout_when_none_is_given() {
        // Given a client and the builder step with no timeout.
        let client = reqwest::blocking::Client::new();

        // When applying no timeout.
        let request = client
            .get("http://127.0.0.1:1/")
            .apply_timeout(None)
            .build()
            .expect("builds");

        // Then the request carries the 120-second default.
        assert_eq!(request.timeout(), Some(&Duration::from_secs(120)));
    }

    #[rstest::rstest]
    #[test]
    fn request_applies_an_explicit_timeout() {
        // Given a client and the builder step with a download's budget.
        let client = reqwest::blocking::Client::new();

        // When applying 600 seconds.
        let request = client
            .get("http://127.0.0.1:1/")
            .apply_timeout(Some(600))
            .build()
            .expect("builds");

        // Then the request carries exactly that.
        assert_eq!(request.timeout(), Some(&Duration::from_secs(600)));
    }

    #[rstest::rstest]
    #[test]
    fn request_zero_timeout_disables_the_client_timeout() {
        // Given a client and the builder step with the escape hatch.
        let client = reqwest::blocking::Client::new();

        // When applying zero.
        let request = client
            .get("http://127.0.0.1:1/")
            .apply_timeout(Some(0))
            .build()
            .expect("builds");

        // Then the client waits as long as the server holds.
        assert_eq!(request.timeout(), None);
    }

    #[rstest::rstest]
    #[test]
    fn request_times_out_at_the_requested_timeout() {
        // Given a server that stalls for 5 seconds and a request allowed 1.
        install_crypto_provider();
        let port = stall_server(Duration::from_secs(5));
        let (caps, _dir) = http_caps_from_instance(port);
        let lua = Lua::new();
        let jinn = lua.create_table().expect("table");
        inject(&lua, &jinn, &caps).expect("injects");
        let request: mlua::Function = jinn
            .get::<mlua::Table>("http")
            .expect("http family")
            .get("request")
            .expect("request");
        let table = request_table(&lua, "GET", "/slow");
        table.raw_set("timeout", 1).expect("timeout");

        // When the request runs, timed.
        let started = Instant::now();
        let error = request.call::<Table>(table).expect_err("times out");
        let elapsed = started.elapsed();

        // Then it gave up near the 1-second budget, not the server's 5.
        let message = error.to_string();
        assert!(message.contains("failed"), "got: {message}");
        assert!(
            elapsed < Duration::from_secs(4),
            "gave up at {elapsed:?}, not the 1s budget"
        );
    }

    #[rstest::rstest]
    #[test]
    fn request_stamps_the_session_header_when_launched_from_a_session() {
        // Given a mock server that requires the session header, and caps
        // captured inside a session.
        install_crypto_provider();
        let mut server = mockito::Server::new();
        let mock = server
            .mock("POST", "/run")
            .match_header("x-jinn-session", "s-caller")
            .with_status(200)
            .create();
        let (caps, _dir) = http_caps_in_session("s-caller");
        let lua = Lua::new();
        let jinn = lua.create_table().expect("table");
        inject(&lua, &jinn, &caps).expect("injects");
        let request: mlua::Function = jinn
            .get::<mlua::Table>("http")
            .expect("http family")
            .get("request")
            .expect("request");

        // When sending a bare request — no `headers` table at all, the
        // shape a `/run` script writes.
        let table = request_table(&lua, "POST", &format!("{}/run", server.url()));
        let response: Table = request.call(table).expect("request runs");
        drop(response);

        // Then the header was on the wire without the script naming it.
        mock.assert();
    }

    #[rstest::rstest]
    #[test]
    fn request_layers_the_scripts_headers_over_the_session_header() {
        // Given a mock server that requires both the session header and one
        // the script sets itself.
        install_crypto_provider();
        let mut server = mockito::Server::new();
        let mock = server
            .mock("POST", "/submit")
            .match_header("x-jinn-session", "s-caller")
            .match_header("x-jinn-probe", "yes")
            .with_status(201)
            .create();
        let (caps, _dir) = http_caps_in_session("s-caller");
        let lua = Lua::new();
        let jinn = lua.create_table().expect("table");
        inject(&lua, &jinn, &caps).expect("injects");
        let request: mlua::Function = jinn
            .get::<mlua::Table>("http")
            .expect("http family")
            .get("request")
            .expect("request");

        // When sending with the script's own headers table.
        let table = request_table(&lua, "POST", &format!("{}/submit", server.url()));
        let headers = lua.create_table().expect("headers");
        headers.raw_set("x-jinn-probe", "yes").expect("header");
        table.raw_set("headers", headers).expect("headers set");
        let response: Table = request.call(table).expect("request runs");
        drop(response);

        // Then both headers reached the server.
        mock.assert();
    }

    #[rstest::rstest]
    #[test]
    fn request_sends_the_declared_method_and_header() {
        // Given a mock server matching POST plus one header.
        install_crypto_provider();
        let mut server = mockito::Server::new();
        let mock = server
            .mock("POST", "/submit")
            .match_header("x-jinn-probe", "yes")
            .with_status(201)
            .create();
        let (caps, _dir) = http_caps();
        let lua = Lua::new();
        let jinn = lua.create_table().expect("table");
        inject(&lua, &jinn, &caps).expect("injects");
        let request: mlua::Function = jinn
            .get::<mlua::Table>("http")
            .expect("http family")
            .get("request")
            .expect("request");

        // When sending a POST with the header. The request table is built
        // in this VM and read back inside the capability closure, so the
        // whole exchange lives and dies with `lua` below.
        let url = format!("{}/submit", server.url());
        let table = request_table(&lua, "POST", &url);
        let headers = lua.create_table().expect("headers");
        headers.raw_set("x-jinn-probe", "yes").expect("header");
        table.raw_set("headers", headers).expect("headers set");
        let response: Table = request.call(table).expect("request runs");
        let status: mlua::Integer = response.get("status").expect("status");
        let code = i32::try_from(status).expect("status fits");
        drop(response);

        // Then the mock matched and reports 201 (asserted after the Lua
        // values are dropped, before the VM goes away).
        std::mem::drop(lua);
        assert_eq!(code, 201);
        mock.assert();
    }

    #[rstest::rstest]
    #[test]
    fn an_unknown_method_is_a_script_error() {
        // Given the http capability.
        install_crypto_provider();
        let (caps, _dir) = http_caps();
        let lua = Lua::new();
        let jinn = lua.create_table().expect("table");
        inject(&lua, &jinn, &caps).expect("injects");
        let request: mlua::Function = jinn
            .get::<mlua::Table>("http")
            .expect("http family")
            .get("request")
            .expect("request");

        // When requesting with a nonsense method.
        let table = request_table(&lua, "NOTAMETHOD", "http://127.0.0.1:1/");
        let result: mlua::Result<Table> = request.call(table);

        // Then the error names the word, without a panic. The error text is
        // copied out before the VM drops (it may hold VM-owned internals).
        let message = result.expect_err("bad method").to_string();
        std::mem::drop(lua);
        assert!(message.contains("NOTAMETHOD"), "got {message}");
    }
}
