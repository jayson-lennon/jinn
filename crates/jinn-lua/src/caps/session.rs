//! The `jinn.session` capability: one session, written to one file.
//!
//! `jinn.session.export{ session_id = …, path = …? }` posts to the
//! launching instance's `POST /export` and hands back `{ path = "…" }` — the
//! absolute path of the file the instance wrote, on the instance's own disk.
//! Any session the instance knows exports by id, loaded or archived, and an
//! archived one is not activated.
//!
//! It rides [`super::http::run_request`] the way `jinn.llm.request` does, so
//! the `JINN_PORT` resolution and the session header come for free and the
//! script's deadline is extended by the wait rather than charged for it.
//!
//! **One failure model.** A transport failure, a non-200 (with the
//! instance's own sentence), and a 200 whose body carries no path all
//! raise, with the cause in the message. A script wraps the call in `pcall`
//! once; `ok == true` means a file exists and `reply.path` is always text.

use std::rc::Rc;

use mlua::{Lua, Table, Value};
use serde_json::Value as Json;

use super::Caps;
use super::http::{body_as_text, run_request};

/// The route's own wait budget on the instance side, so the client's
/// timeout covers the whole of it with a margin, the way `jinn.llm.request`'s
/// does.
const ROUTE_WAIT_SECS: u64 = 120;

/// How much longer than the instance's budget the client waits, so a
/// slow-but-live export is answered by the server's budget, never cut off by
/// the client's.
const CLIENT_MARGIN_SECS: u64 = 30;

/// Registers `jinn.session.export`.
///
/// # Errors
///
/// Propagates any registration failure (harness-side, not script-side).
pub fn inject(lua: &Lua, jinn: &Table, caps: &Rc<Caps>) -> mlua::Result<()> {
    let export_caps = Rc::clone(caps);
    let family = lua.create_table()?;
    family.raw_set(
        "export",
        lua.create_function(move |lua, request: Table| {
            run_session_export(lua, &export_caps, &request)
        })?,
    )?;
    jinn.raw_set("session", family)?;
    Ok(())
}

/// One export: validate, post the script's table to `/export`, hand back
/// the written path.
///
/// `session_id` is required and named when missing or not a string; `path`
/// is optional. The failure model is the module's: a transport failure, a
/// non-200 (with the instance's sentence), and an undecodable 200 all raise.
fn run_session_export(lua: &Lua, caps: &Rc<Caps>, request: &Table) -> mlua::Result<Table> {
    let session_id = required_string(request, "session_id")?;
    let path = optional_string(request, "path")?;

    let body = lua.create_table()?;
    body.raw_set("session_id", session_id)?;
    if let Some(path) = path {
        body.raw_set("path", path)?;
    }
    let body = super::json::to_json(&Value::Table(body)).map_err(|error| {
        mlua::Error::runtime(format!("cannot encode the request body: {error}"))
    })?;
    let body = serde_json::to_string(&body).map_err(|error| {
        mlua::Error::runtime(format!("cannot encode the request body: {error}"))
    })?;

    let http_request = lua.create_table()?;
    http_request.raw_set("url", "/export")?;
    http_request.raw_set("method", "POST")?;
    let headers = lua.create_table()?;
    headers.raw_set("content-type", "application/json")?;
    http_request.raw_set("headers", headers)?;
    http_request.raw_set("body", body)?;
    http_request.raw_set("timeout", ROUTE_WAIT_SECS + CLIENT_MARGIN_SECS)?;

    let response = run_request(lua, caps, &http_request)?;
    let status: u64 = response.get("status")?;
    let text = body_as_text(&response)?;
    if status != 200 {
        return Err(mlua::Error::runtime(format!(
            "`POST /export` returned {status}: {}",
            error_sentence(&text)
        )));
    }
    let reply: Json = serde_json::from_str(&text).map_err(|error| {
        mlua::Error::runtime(format!(
            "`POST /export` returned a body that is not JSON: {error}"
        ))
    })?;
    let path = reply.get("path").and_then(Json::as_str).ok_or_else(|| {
        mlua::Error::runtime("`POST /export` returned 200 with no `path` in its body")
    })?;

    let result = lua.create_table()?;
    result.raw_set("path", path)?;
    Ok(result)
}

/// The instance's `error` sentence from an `ErrorBody`, or the raw body.
fn error_sentence(body: &str) -> String {
    serde_json::from_str::<Json>(body)
        .ok()
        .and_then(|json| {
            json.get("error")
                .and_then(Json::as_str)
                .map(ToOwned::to_owned)
        })
        .unwrap_or_else(|| body.to_owned())
}

/// A string field that must be present and a string; anything else names
/// the field. Raised before any request is sent.
fn required_string(table: &Table, field: &'static str) -> mlua::Result<String> {
    match table.get::<Value>(field)? {
        Value::String(s) => Ok(s.to_str()?.to_owned()),
        _ => Err(mlua::Error::runtime(format!(
            "`jinn.session.export` needs `{field}` as a string"
        ))),
    }
}

/// An optional string field: `None` when absent, named if present but not a
/// string.
fn optional_string(table: &Table, field: &'static str) -> mlua::Result<Option<String>> {
    match table.get::<Value>(field)? {
        Value::Nil => Ok(None),
        Value::String(s) => Ok(Some(s.to_str()?.to_owned())),
        _ => Err(mlua::Error::runtime(format!(
            "`jinn.session.export` needs `{field}` as a string"
        ))),
    }
}

#[cfg(test)]
mod tests {
    #![allow(
        clippy::expect_used,
        clippy::panic,
        clippy::unwrap_used,
        reason = "test assertions need expect/panic to state what went wrong"
    )]

    use super::*;
    use crate::install_crypto_provider;

    /// A Lua with the session family injected over `caps`, and the export
    /// function pulled off it.
    fn lua_with_session(caps: &Rc<Caps>) -> (Lua, mlua::Function) {
        let lua = Lua::new();
        let jinn = lua.create_table().expect("table");
        super::inject(&lua, &jinn, caps).expect("injects");
        let export: mlua::Function = jinn
            .get::<Table>("session")
            .expect("session family")
            .get("export")
            .expect("export");
        (lua, export)
    }

    /// Caps as if launched from an instance whose listener bound `port`.
    fn caps_on(port: u16) -> (Rc<Caps>, jinn_testutil::temp::JinnTempDir) {
        let dir = jinn_testutil::tempdir();
        let client = reqwest::blocking::Client::new();
        let mut caps = Caps::with_http(Vec::new(), dir.path.clone(), None, client);
        caps.port = Some(port);
        (Rc::new(caps), dir)
    }

    /// Caps as if launched from a bare terminal: no instance, no port.
    fn caps_bare() -> (Rc<Caps>, jinn_testutil::temp::JinnTempDir) {
        let dir = jinn_testutil::tempdir();
        let client = reqwest::blocking::Client::new();
        let caps = Caps::with_http(Vec::new(), dir.path.clone(), None, client);
        (Rc::new(caps), dir)
    }

    fn mock_port(server: &mockito::Server) -> u16 {
        server
            .host_with_port()
            .rsplit(':')
            .next()
            .and_then(|port| port.parse::<u16>().ok())
            .expect("mockito listens on 127.0.0.1:<port>")
    }

    /// An export table naming `session_id`, with `path` only when given.
    fn export_table(lua: &Lua, session_id: &str, path: Option<&str>) -> Table {
        let table = lua.create_table().expect("table");
        table.raw_set("session_id", session_id).expect("session_id");
        if let Some(path) = path {
            table.raw_set("path", path).expect("path");
        }
        table
    }

    #[rstest::rstest]
    #[test]
    fn export_returns_the_written_path() {
        // Given a mock `/export` that answers 200 with a path.
        install_crypto_provider();
        let mut server = mockito::Server::new();
        let mock = server
            .mock("POST", "/export")
            .with_status(200)
            .with_body(r#"{"session_id":"abc","path":"/x/chat-export.html"}"#)
            .create();
        let (caps, _dir) = caps_on(mock_port(&server));
        let (lua, export) = lua_with_session(&caps);

        // When the script exports a session.
        let reply: Table = export
            .call(export_table(&lua, "abc", None))
            .expect("export runs");

        // Then the written path comes back as text.
        let path: String = reply.get("path").expect("path");
        assert_eq!(path, "/x/chat-export.html");
        mock.assert();
    }

    #[rstest::rstest]
    #[test]
    fn the_request_carries_the_session_id_and_omits_an_absent_path() {
        // Given a mock `/export` that matches a body naming only the session.
        install_crypto_provider();
        let mut server = mockito::Server::new();
        let mock = server
            .mock("POST", "/export")
            .match_body(mockito::Matcher::Exact(
                r#"{"session_id":"abc"}"#.to_owned(),
            ))
            .with_status(200)
            .with_body(r#"{"session_id":"abc","path":"/x/chat-export.html"}"#)
            .create();
        let (caps, _dir) = caps_on(mock_port(&server));
        let (lua, export) = lua_with_session(&caps);

        // When the script exports with no destination.
        let _: Table = export
            .call(export_table(&lua, "abc", None))
            .expect("export runs");

        // Then the body carried no `path` key.
        mock.assert();
    }

    #[rstest::rstest]
    #[test]
    fn the_request_carries_a_named_destination() {
        // Given a mock `/export` that matches a body naming the destination.
        install_crypto_provider();
        let mut server = mockito::Server::new();
        let mock = server
            .mock("POST", "/export")
            .match_body(mockito::Matcher::Json(
                serde_json::json!({ "session_id": "abc", "path": "notes/chat.md" }),
            ))
            .with_status(200)
            .with_body(r#"{"session_id":"abc","path":"/x/notes/chat.md"}"#)
            .create();
        let (caps, _dir) = caps_on(mock_port(&server));
        let (lua, export) = lua_with_session(&caps);

        // When the script exports with a relative destination.
        let _: Table = export
            .call(export_table(&lua, "abc", Some("notes/chat.md")))
            .expect("export runs");

        // Then the body carried it verbatim.
        mock.assert();
    }

    #[rstest::rstest]
    #[test]
    fn a_non_200_raises_with_the_instance_sentence() {
        // Given a mock `/export` that refuses with the error shape.
        install_crypto_provider();
        let mut server = mockito::Server::new();
        server
            .mock("POST", "/export")
            .with_status(404)
            .with_body(r#"{"error":"no session with id abc"}"#)
            .create();
        let (caps, _dir) = caps_on(mock_port(&server));
        let (lua, export) = lua_with_session(&caps);

        // When the script exports an unknown session.
        let result = export.call::<Table>(export_table(&lua, "abc", None));

        // Then the call raises, naming the status and the instance's sentence.
        let message = result.expect_err("a 404 raises").to_string();
        assert!(message.contains("404"), "was: {message}");
        assert!(message.contains("no session with id abc"), "was: {message}");
    }

    #[rstest::rstest]
    #[test]
    fn a_missing_session_id_raises_before_any_request() {
        // Given a mock `/export` that expects no request at all.
        install_crypto_provider();
        let mut server = mockito::Server::new();
        let mock = server.mock("POST", "/export").expect(0).create();
        let (caps, _dir) = caps_on(mock_port(&server));
        let (lua, export) = lua_with_session(&caps);

        // When the script exports with no `session_id`.
        let result = export.call::<Table>(lua.create_table().expect("table"));

        // Then the call raises naming the field.
        let message = result.expect_err("a missing session_id raises").to_string();
        assert!(message.contains("session_id"), "was: {message}");
        // And nothing reached the instance.
        mock.assert();
    }

    #[rstest::rstest]
    #[test]
    fn a_numeric_session_id_raises_before_any_request() {
        // Given a mock `/export` that expects no request at all.
        install_crypto_provider();
        let mut server = mockito::Server::new();
        let mock = server.mock("POST", "/export").expect(0).create();
        let (caps, _dir) = caps_on(mock_port(&server));
        let (lua, export) = lua_with_session(&caps);

        // When the script exports with a number for `session_id`.
        let table = lua.create_table().expect("table");
        table.raw_set("session_id", 7).expect("session_id");
        let result = export.call::<Table>(table);

        // Then the call raises naming the field.
        let message = result.expect_err("a numeric session_id raises").to_string();
        assert!(message.contains("session_id"), "was: {message}");
        mock.assert();
    }

    #[rstest::rstest]
    #[test]
    fn a_non_string_path_raises_before_any_request() {
        // Given a mock `/export` that expects no request at all.
        install_crypto_provider();
        let mut server = mockito::Server::new();
        let mock = server.mock("POST", "/export").expect(0).create();
        let (caps, _dir) = caps_on(mock_port(&server));
        let (lua, export) = lua_with_session(&caps);

        // When the script exports with a table for `path`.
        let table = lua.create_table().expect("table");
        table.raw_set("session_id", "abc").expect("session_id");
        table
            .raw_set("path", lua.create_table().expect("table"))
            .expect("path");
        let result = export.call::<Table>(table);

        // Then the call raises naming the field.
        let message = result.expect_err("a table path raises").to_string();
        assert!(message.contains("path"), "was: {message}");
        mock.assert();
    }

    #[rstest::rstest]
    #[test]
    fn a_bare_terminal_raises_naming_the_fix() {
        // Given caps captured from a bare terminal: no instance, no port.
        install_crypto_provider();
        let (caps, _dir) = caps_bare();
        let (lua, export) = lua_with_session(&caps);

        // When the script exports anything.
        let result = export.call::<Table>(export_table(&lua, "abc", None));

        // Then the call raises naming the missing port and how to fix it.
        let message = result.expect_err("a bare terminal raises").to_string();
        assert!(message.contains("JINN_PORT"), "was: {message}");
    }

    #[rstest::rstest]
    #[test]
    fn a_200_without_a_path_raises() {
        // Given a mock `/export` that answers 200 with no `path`.
        install_crypto_provider();
        let mut server = mockito::Server::new();
        server
            .mock("POST", "/export")
            .with_status(200)
            .with_body(r#"{"session_id":"abc"}"#)
            .create();
        let (caps, _dir) = caps_on(mock_port(&server));
        let (lua, export) = lua_with_session(&caps);

        // When the script exports a session.
        let result = export.call::<Table>(export_table(&lua, "abc", None));

        // Then the call raises, rather than handing back a reply with no path.
        let message = result.expect_err("a pathless 200 raises").to_string();
        assert!(message.contains("no `path`"), "was: {message}");
    }
}
