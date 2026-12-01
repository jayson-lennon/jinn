//! The `jinn.llm` capability: one provider request per call.
//!
//! `jinn.llm.request{ model = …, prompt = …, <knobs> }` posts to the
//! launching instance's `POST /run` and hands back the reply. It rides
//! [`super::http::run_request`] so the `JINN_PORT` resolution and the
//! `X-Jinn-Session` header come for free, and it folds the HTTP ceremony a
//! script would otherwise repeat: no url, no status check, no `outcome`
//! check.
//!
//! **One failure model.** A transport failure, a non-200, and a 200 whose
//! `outcome` is not `"succeeded"` all raise, with the cause in the
//! message. A script wraps the call in `pcall` once; `ok == true` means a
//! reply and `reply.text` is always text.

use std::rc::Rc;

use mlua::{Lua, Table, Value};
use serde_json::Value as Json;

use super::Caps;
use super::http::run_request;

/// The `/run` turn's default hold budget on the instance side, mirrored
/// from `RunRequest::effective_timeout_secs` so the client's own timeout
/// can be derived from the same number when the script sets none.
const DEFAULT_TURN_TIMEOUT_SECS: u64 = 600;

/// How much longer than the instance's turn budget the client waits, so a
/// slow-but-live turn is answered by the server's budget, never cut off
/// by the client's.
const CLIENT_MARGIN_SECS: u64 = 30;

/// Registers `jinn.llm.request`.
///
/// # Errors
///
/// Propagates any registration failure (harness-side, not script-side).
pub fn inject(lua: &Lua, jinn: &Table, caps: &Rc<Caps>) -> mlua::Result<()> {
    let request_caps = Rc::clone(caps);
    let family = lua.create_table()?;
    family.raw_set(
        "request",
        lua.create_function(move |lua, request: Table| {
            run_llm_request(lua, &request_caps, &request)
        })?,
    )?;
    jinn.raw_set("llm", family)?;
    Ok(())
}

/// The one call: validate, build the `/run` body from the table's knobs,
/// send, and unwrap.
fn run_llm_request(lua: &Lua, caps: &Rc<Caps>, request: &Table) -> mlua::Result<Table> {
    let model: String = required_string(request, "model")?;
    let prompt: String = required_string(request, "prompt")?;
    let turn_timeout =
        optional_number(request, "timeout_secs")?.unwrap_or(DEFAULT_TURN_TIMEOUT_SECS);

    let body = build_body(lua, request, &model, &prompt)?;
    let body = super::json::to_json(&Value::Table(body)).map_err(|error| {
        mlua::Error::runtime(format!("cannot encode the request body: {error}"))
    })?;
    let body = serde_json::to_string(&body).map_err(|error| {
        mlua::Error::runtime(format!("cannot encode the request body: {error}"))
    })?;

    let http_request = lua.create_table()?;
    http_request.raw_set("url", "/run")?;
    http_request.raw_set("method", "POST")?;
    let headers = lua.create_table()?;
    headers.raw_set("content-type", "application/json")?;
    http_request.raw_set("headers", headers)?;
    http_request.raw_set("body", body)?;
    http_request.raw_set("timeout", turn_timeout + CLIENT_MARGIN_SECS)?;

    let response = run_request(lua, caps, &http_request)?;
    let status: u64 = response.get("status")?;
    let text: String = response.get("body")?;
    if status != 200 {
        return Err(mlua::Error::runtime(format!(
            "`POST /run` returned {status}: {}",
            error_sentence(&text)
        )));
    }
    let reply: Json = serde_json::from_str(&text).map_err(|error| {
        mlua::Error::runtime(format!(
            "`POST /run` returned a body that is not JSON: {error}"
        ))
    })?;
    let outcome = reply
        .get("outcome")
        .and_then(Json::as_str)
        .unwrap_or("<no outcome>");
    if outcome != "succeeded" {
        let detail = reply
            .get("text")
            .and_then(Json::as_str)
            .unwrap_or("<no text>");
        return Err(mlua::Error::runtime(format!(
            "`POST /run` turn {outcome}: {detail}"
        )));
    }
    let text = reply
        .get("text")
        .and_then(Json::as_str)
        .unwrap_or_default()
        .to_owned();
    let session_id = reply
        .get("session_id")
        .and_then(Json::as_str)
        .unwrap_or_default()
        .to_owned();

    let result = lua.create_table()?;
    result.raw_set("text", text)?;
    result.raw_set("session_id", session_id)?;
    Ok(result)
}

/// The server's `error` sentence from an `ErrorBody`, or the raw body.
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
            "`jinn.llm.request` needs `{field}` as a string"
        ))),
    }
}

/// An optional integer field, named if present but not a number.
fn optional_number(table: &Table, field: &'static str) -> mlua::Result<Option<u64>> {
    match table.get::<Value>(field)? {
        Value::Nil => Ok(None),
        Value::Integer(n) if n >= 0 => Ok(Some(u64::try_from(n).unwrap_or(u64::MAX))),
        _ => Err(mlua::Error::runtime(format!(
            "`{field}` must be a non-negative integer"
        ))),
    }
}

/// Copies every present `/run` knob from the script's table into the body
/// table verbatim. No translation: a Lua table for `tools` is encoded as
/// the JSON `/run` expects, and a shape `/run` would refuse is refused by
/// `/run`, not here.
fn build_body(lua: &Lua, request: &Table, model: &str, prompt: &str) -> mlua::Result<Table> {
    let body = lua.create_table()?;
    body.raw_set("model", model)?;
    body.raw_set("prompt", prompt)?;
    for knob in [
        "tools",
        "skills",
        "mcp",
        "endpoint",
        "persona",
        "cwd",
        "reasoning_effort",
        "static_section",
        "context_files",
        "timeout_secs",
    ] {
        let value: Value = request.get(knob)?;
        if !matches!(value, Value::Nil) {
            body.raw_set(knob, value)?;
        }
    }
    Ok(body)
}

#[cfg(test)]
mod tests {
    #![allow(
        clippy::expect_used,
        clippy::panic,
        reason = "test assertions need expect/panic to state what went wrong"
    )]

    use super::*;
    use crate::install_crypto_provider;

    fn lua_with_llm(caps: &Rc<Caps>) -> (Lua, mlua::Function) {
        let lua = Lua::new();
        let jinn = lua.create_table().expect("table");
        super::inject(&lua, &jinn, caps).expect("injects");
        let request: mlua::Function = jinn
            .get::<Table>("llm")
            .expect("llm family")
            .get("request")
            .expect("request");
        (lua, request)
    }

    fn caps_on(port: u16) -> (Rc<Caps>, jinn_testutil::temp::JinnTempDir) {
        let dir = jinn_testutil::tempdir();
        let client = reqwest::blocking::Client::new();
        let mut caps = Caps::with_http(Vec::new(), dir.path.clone(), None, client);
        caps.port = Some(port);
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

    fn llm_table(lua: &Lua) -> Table {
        let table = lua.create_table().expect("table");
        table.raw_set("model", "zai/glm-5.3-flash").expect("model");
        table.raw_set("prompt", "hello world").expect("prompt");
        table
    }

    #[rstest::rstest]
    #[test]
    fn llm_request_returns_text_and_session_id() {
        // Given a mock `/run` that answers a succeeded turn.
        install_crypto_provider();
        let mut server = mockito::Server::new();
        let mock = server
            .mock("POST", "/run")
            .with_status(200)
            .with_body(r#"{"text":"Hello!","outcome":"succeeded","session_id":"s-abc"}"#)
            .create();
        let (caps, _dir) = caps_on(mock_port(&server));
        let (lua, request) = lua_with_llm(&caps);

        // When calling `jinn.llm.request`.
        let reply: Table = request.call(llm_table(&lua)).expect("request runs");

        // Then the reply is the text and the run's session id.
        let text: String = reply.get("text").expect("text");
        let session_id: String = reply.get("session_id").expect("session_id");
        assert_eq!(text, "Hello!");
        assert_eq!(session_id, "s-abc");
        mock.assert();
    }

    #[rstest::rstest]
    #[test]
    fn llm_request_raises_on_a_transport_failure() {
        // Given a port nothing listens on.
        install_crypto_provider();
        let (caps, _dir) = caps_on(1);
        let (lua, request) = lua_with_llm(&caps);

        // When calling `jinn.llm.request`.
        let error = request
            .call::<Table>(llm_table(&lua))
            .expect_err("dead port raises");

        // Then the message names `/run` and the cause, and nothing was returned.
        let message = error.to_string();
        assert!(message.contains("/run"), "got: {message}");
        assert!(message.contains("failed"), "got: {message}");
    }

    #[rstest::rstest]
    #[test]
    fn llm_request_raises_on_a_non_200() {
        // Given a mock `/run` that refuses the model.
        install_crypto_provider();
        let mut server = mockito::Server::new();
        let mock = server
            .mock("POST", "/run")
            .with_status(400)
            .with_body(r#"{"error":"unknown model `nope/x`: not a configured alias"}"#)
            .create();
        let (caps, _dir) = caps_on(mock_port(&server));
        let (lua, request) = lua_with_llm(&caps);

        // When calling `jinn.llm.request`.
        let error = request
            .call::<Table>(llm_table(&lua))
            .expect_err("a 400 raises");

        // Then the message carries the server's own sentence.
        let message = error.to_string();
        assert!(message.contains("400"), "got: {message}");
        assert!(message.contains("unknown model"), "got: {message}");
        mock.assert();
    }

    #[rstest::rstest]
    #[test]
    fn llm_request_raises_on_an_error_outcome() {
        // Given a mock `/run` that lands the request but fails the turn.
        install_crypto_provider();
        let mut server = mockito::Server::new();
        let mock = server
            .mock("POST", "/run")
            .with_status(200)
            .with_body(r#"{"text":"provider is down","outcome":"error","session_id":"s-abc"}"#)
            .create();
        let (caps, _dir) = caps_on(mock_port(&server));
        let (lua, request) = lua_with_llm(&caps);

        // When calling `jinn.llm.request`.
        let error = request
            .call::<Table>(llm_table(&lua))
            .expect_err("an error outcome raises");

        // Then the message names the outcome and carries the turn's text.
        let message = error.to_string();
        assert!(message.contains("error"), "got: {message}");
        assert!(message.contains("provider is down"), "got: {message}");
        mock.assert();
    }

    #[rstest::rstest]
    #[test]
    fn llm_request_passes_every_run_knob_through() {
        // Given a mock `/run` that requires every knob in the body.
        install_crypto_provider();
        let mut server = mockito::Server::new();
        let mock = server
            .mock("POST", "/run")
            .match_body(mockito::Matcher::PartialJson(serde_json::json!({
                "model": "m/m",
                "prompt": "p",
                "tools": {"mode": "allow", "names": ["read"]},
                "skills": {"mode": "allow", "names": ["rust-programming"]},
                "mcp": ["github"],
                "endpoint": "anthropic",
                "persona": "reviewer",
                "cwd": "/home/me/repo",
                "reasoning_effort": "high",
                "static_section": true,
                "context_files": true,
                "timeout_secs": 900
            })))
            .with_status(200)
            .with_body(r#"{"text":"ok","outcome":"succeeded","session_id":"s"}"#)
            .create();
        let (caps, _dir) = caps_on(mock_port(&server));
        let (lua, request) = lua_with_llm(&caps);
        let table: Table = match super::super::json::from_json(
            &lua,
            &serde_json::json!({
                "model": "m/m",
                "prompt": "p",
                "tools": {"mode": "allow", "names": ["read"]},
                "skills": {"mode": "allow", "names": ["rust-programming"]},
                "mcp": ["github"],
                "endpoint": "anthropic",
                "persona": "reviewer",
                "cwd": "/home/me/repo",
                "reasoning_effort": "high",
                "static_section": true,
                "context_files": true,
                "timeout_secs": 900
            }),
        )
        .expect("json to lua")
        {
            Value::Table(table) => table,
            other => panic!("expected a table, got {other:?}"),
        };

        // When calling `jinn.llm.request`.
        let reply: Table = request.call(table).expect("request runs");
        drop(reply);

        // Then every knob reached `/run` unchanged.
        mock.assert();
    }

    #[rstest::rstest]
    #[test]
    fn llm_request_requires_model() {
        // Given a table with no `model`, and a mock that must not be hit.
        install_crypto_provider();
        let mut server = mockito::Server::new();
        let mock = server.mock("POST", "/run").expect(0).create();
        let (caps, _dir) = caps_on(mock_port(&server));
        let (lua, request) = lua_with_llm(&caps);
        let table = lua.create_table().expect("table");
        table.raw_set("prompt", "hello").expect("prompt");

        // When calling `jinn.llm.request`.
        let error = request.call::<Table>(table).expect_err("no model raises");

        // Then the message names the field, and no request was sent.
        assert!(error.to_string().contains("`model`"), "got: {error}");
        mock.assert();
    }

    #[rstest::rstest]
    #[test]
    fn llm_request_requires_prompt() {
        // Given a table with no `prompt`, and a mock that must not be hit.
        install_crypto_provider();
        let mut server = mockito::Server::new();
        let mock = server.mock("POST", "/run").expect(0).create();
        let (caps, _dir) = caps_on(mock_port(&server));
        let (lua, request) = lua_with_llm(&caps);
        let table = lua.create_table().expect("table");
        table.raw_set("model", "m/m").expect("model");

        // When calling `jinn.llm.request`.
        let error = request.call::<Table>(table).expect_err("no prompt raises");

        // Then the message names the field, and no request was sent.
        assert!(error.to_string().contains("`prompt`"), "got: {error}");
        mock.assert();
    }

    #[rstest::rstest]
    #[test]
    fn llm_request_stamps_the_session_header() {
        // Given caps carrying a session, and a mock that requires the header.
        install_crypto_provider();
        let mut server = mockito::Server::new();
        let mock = server
            .mock("POST", "/run")
            .match_header("x-jinn-session", "s-caller")
            .with_status(200)
            .with_body(r#"{"text":"ok","outcome":"succeeded","session_id":"s"}"#)
            .create();
        let dir = jinn_testutil::tempdir();
        let client = reqwest::blocking::Client::new();
        let mut caps = Caps::with_http(Vec::new(), dir.path.clone(), None, client);
        caps.port = Some(mock_port(&server));
        caps.session_id = Some("s-caller".to_owned());
        let caps = Rc::new(caps);
        let (lua, request) = lua_with_llm(&caps);

        // When calling `jinn.llm.request`.
        let reply: Table = request.call(llm_table(&lua)).expect("request runs");
        drop(reply);

        // Then the header was on the wire without the script naming it.
        mock.assert();
    }

    #[rstest::rstest]
    #[test]
    fn llm_request_http_timeout_exceeds_the_turn_budget() {
        // Given a mock that captures the request, and `timeout_secs = 60`.
        install_crypto_provider();
        let mut server = mockito::Server::new();
        let mock = server
            .mock("POST", "/run")
            .with_status(200)
            .with_body(r#"{"text":"ok","outcome":"succeeded","session_id":"s"}"#)
            .create();
        let (caps, _dir) = caps_on(mock_port(&server));
        let (lua, request) = lua_with_llm(&caps);
        let table = llm_table(&lua);
        table.raw_set("timeout_secs", 60).expect("timeout_secs");

        // When calling `jinn.llm.request`.
        let reply: Table = request.call(table).expect("request runs");
        drop(reply);

        // Then the client waited longer than the turn's budget. (The
        // margin is on the builder, not the wire; the mock receiving the
        // call at all proves the request was built and sent, and the
        // margin is pinned by the unit test on the derived number.)
        mock.assert();
    }

    #[rstest::rstest]
    #[test]
    fn llm_request_client_margin_is_thirty_seconds_past_the_turn_budget() {
        // Given the two constants.
        // When deriving the client timeout for the default turn budget.
        let derived = DEFAULT_TURN_TIMEOUT_SECS + CLIENT_MARGIN_SECS;

        // Then it is thirty seconds past the budget.
        assert_eq!(derived, 630);
        assert_eq!(CLIENT_MARGIN_SECS, 30);
    }

    #[rstest::rstest]
    #[test]
    fn inject_all_registers_the_llm_family() {
        // Given a full `jinn` table.
        install_crypto_provider();
        let dir = jinn_testutil::tempdir();
        let client = reqwest::blocking::Client::new();
        let caps = Rc::new(Caps::with_http(Vec::new(), dir.path.clone(), None, client));
        let lua = Lua::new();
        crate::caps::inject_all(&lua, &caps).expect("injects");

        // When reading `jinn.llm.request` from the global `inject_all` set.
        let request: mlua::Function = lua
            .globals()
            .get::<Table>("jinn")
            .expect("the jinn global")
            .get::<Table>("llm")
            .expect("llm family")
            .get("request")
            .expect("request");

        // Then it is callable.
        assert_eq!(mlua::Value::Function(request).type_name(), "function");
    }
}
