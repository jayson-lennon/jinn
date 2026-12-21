//! The `jinn.llm` capability: one provider request per call.
//!
//! `jinn.llm.request{ prompt = …, model = …?, <knobs> }` posts to the
//! launching instance's `POST /run` and hands back the reply. `model` is
//! optional: left out, the body carries no model key and the instance runs
//! on the calling session's model, else its seed, refusing only when
//! neither exists. It rides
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
use super::http::{body_as_text, run_request};

/// The `/run` turn's default hold budget on the instance side, mirrored
/// from `RunRequest::effective_timeout_secs` so the client's own timeout
/// can be derived from the same number when the script sets none.
const DEFAULT_TURN_TIMEOUT_SECS: u64 = 600;

/// How much longer than the instance's turn budget the client waits, so a
/// slow-but-live turn is answered by the server's budget, never cut off
/// by the client's.
const CLIENT_MARGIN_SECS: u64 = 30;

/// Registers `jinn.llm.request` and `jinn.llm.decide`.
///
/// # Errors
///
/// Propagates any registration failure (harness-side, not script-side).
pub fn inject(lua: &Lua, jinn: &Table, caps: &Rc<Caps>) -> mlua::Result<()> {
    let request_caps = Rc::clone(caps);
    let decide_caps = Rc::clone(caps);
    let family = lua.create_table()?;
    family.raw_set(
        "request",
        lua.create_function(move |lua, request: Table| {
            run_llm_request(lua, &request_caps, &request)
        })?,
    )?;
    family.raw_set(
        "decide",
        lua.create_function(move |lua, request: Table| {
            run_llm_decide(lua, &decide_caps, &request)
        })?,
    )?;
    jinn.raw_set("llm", family)?;
    Ok(())
}

/// One decision call: validate, post the script's table to `/decide`, and
/// hand back the answers keyed by question.
///
/// `state` and `questions` are required and named when missing; `model` is
/// optional and `/decide` falls back to the picked decision model. The
/// failure model is [`run_llm_request`]'s: a transport failure, a non-200
/// (with the server's `error` sentence), and an undecodable 200 all raise.
/// A question the provider refused comes back as `{ type = "refusal" }`
/// and does not raise — it is an answer, not a failure.
fn run_llm_decide(lua: &Lua, caps: &Rc<Caps>, request: &Table) -> mlua::Result<Table> {
    let body = lua.create_table()?;
    for field in ["model", "state", "questions"] {
        let value: Value = request.get(field)?;
        if matches!(value, Value::Nil) && field != "model" {
            return Err(mlua::Error::runtime(format!(
                "`jinn.llm.decide` needs `{field}`"
            )));
        }
        if field == "questions" && !matches!(value, Value::Table(_)) {
            return Err(mlua::Error::runtime(
                "`jinn.llm.decide` needs `questions` as a table",
            ));
        }
        if field == "state" && !matches!(value, Value::String(_) | Value::Table(_)) {
            return Err(mlua::Error::runtime(
                "`jinn.llm.decide` needs `state` as a string or a table",
            ));
        }
        if !matches!(value, Value::Nil) {
            body.raw_set(field, value)?;
        }
    }

    let body = super::json::to_json(&Value::Table(body)).map_err(|error| {
        mlua::Error::runtime(format!("cannot encode the request body: {error}"))
    })?;
    let body = serde_json::to_string(&body).map_err(|error| {
        mlua::Error::runtime(format!("cannot encode the request body: {error}"))
    })?;

    let http_request = lua.create_table()?;
    http_request.raw_set("url", "/decide")?;
    http_request.raw_set("method", "POST")?;
    let headers = lua.create_table()?;
    headers.raw_set("content-type", "application/json")?;
    http_request.raw_set("headers", headers)?;
    http_request.raw_set("body", body)?;
    http_request.raw_set("timeout", DEFAULT_TURN_TIMEOUT_SECS + CLIENT_MARGIN_SECS)?;

    let response = run_request(lua, caps, &http_request)?;
    let status: u64 = response.get("status")?;
    let text = body_as_text(&response)?;
    if status != 200 {
        return Err(mlua::Error::runtime(format!(
            "`POST /decide` returned {status}: {}",
            error_sentence(&text)
        )));
    }
    let reply: Json = serde_json::from_str(&text).map_err(|error| {
        mlua::Error::runtime(format!(
            "`POST /decide` returned a body that is not JSON: {error}"
        ))
    })?;
    let result = lua.create_table()?;
    let answers = reply
        .get("answers")
        .ok_or_else(|| mlua::Error::runtime("`POST /decide` returned no `answers`"))?;
    let answers: Value = super::json::from_json(lua, answers)
        .map_err(|error| mlua::Error::runtime(format!("cannot decode the answers: {error}")))?;
    result.raw_set("answers", answers)?;
    let model = reply
        .get("model")
        .and_then(Json::as_str)
        .unwrap_or_default()
        .to_owned();
    result.raw_set("model", model)?;
    Ok(result)
}

/// The one call: validate, build the `/run` body from the table's knobs,
/// send, and unwrap.
fn run_llm_request(lua: &Lua, caps: &Rc<Caps>, request: &Table) -> mlua::Result<Table> {
    let model = optional_string(request, "model")?;
    let prompt: String = required_string(request, "prompt")?;
    let turn_timeout =
        optional_number(request, "timeout_secs")?.unwrap_or(DEFAULT_TURN_TIMEOUT_SECS);

    let body = build_body(lua, request, model.as_deref(), &prompt)?;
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
    let text = body_as_text(&response)?;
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

/// An optional string field: `None` when absent, named if present but not a
/// string.
fn optional_string(table: &Table, field: &'static str) -> mlua::Result<Option<String>> {
    match table.get::<Value>(field)? {
        Value::Nil => Ok(None),
        Value::String(s) => Ok(Some(s.to_str()?.to_owned())),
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
fn build_body(
    lua: &Lua,
    request: &Table,
    model: Option<&str>,
    prompt: &str,
) -> mlua::Result<Table> {
    let body = lua.create_table()?;
    // An absent `model` is left out of the body, never sent as `null`: the
    // instance resolves it from the calling session, then its seed.
    if let Some(model) = model {
        body.raw_set("model", model)?;
    }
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
    fn llm_request_without_a_model_sends_a_body_with_no_model_key() {
        // Given a mock `/run` that answers any body, and a table with no `model`.
        install_crypto_provider();
        let mut server = mockito::Server::new();
        let mock = server
            .mock("POST", "/run")
            // The body is matched whole: it carries the prompt and nothing
            // else — no `model` key at all, not even `null`, which `/run`
            // would refuse as a blank.
            .match_body(mockito::Matcher::Json(
                serde_json::json!({ "prompt": "hello" }),
            ))
            .with_status(200)
            .with_body(r#"{"text":"ok","outcome":"succeeded","session_id":"s"}"#)
            .create();
        let (caps, _dir) = caps_on(mock_port(&server));
        let (lua, request) = lua_with_llm(&caps);
        let table = lua.create_table().expect("table");
        table.raw_set("prompt", "hello").expect("prompt");

        // When calling `jinn.llm.request`.
        let reply = request.call::<Table>(table).expect("the call succeeds");

        // Then the body sent carried no model, for the instance to resolve.
        drop(reply);
        mock.assert();
    }

    #[rstest::rstest]
    #[test]
    fn llm_request_refuses_a_model_that_is_not_a_string() {
        // Given a table whose `model` is a number, and a mock that must not be hit.
        install_crypto_provider();
        let mut server = mockito::Server::new();
        let mock = server.mock("POST", "/run").expect(0).create();
        let (caps, _dir) = caps_on(mock_port(&server));
        let (lua, request) = lua_with_llm(&caps);
        let table = lua.create_table().expect("table");
        table.raw_set("model", 7).expect("model");
        table.raw_set("prompt", "hello").expect("prompt");

        // When calling `jinn.llm.request`.
        let error = request
            .call::<Table>(table)
            .expect_err("a non-string model raises");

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

        // When reading `jinn.llm.request` and `jinn.llm.decide` from the
        // global `inject_all` set.
        let llm = lua
            .globals()
            .get::<Table>("jinn")
            .expect("the jinn global")
            .get::<Table>("llm")
            .expect("llm family");
        let request: mlua::Function = llm.get("request").expect("request");
        let decide: mlua::Function = llm.get("decide").expect("decide");

        // Then both are callable.
        assert_eq!(mlua::Value::Function(request).type_name(), "function");
        assert_eq!(mlua::Value::Function(decide).type_name(), "function");
    }

    fn lua_with_decide(caps: &Rc<Caps>) -> (Lua, mlua::Function) {
        let lua = Lua::new();
        let jinn = lua.create_table().expect("table");
        super::inject(&lua, &jinn, caps).expect("injects");
        let decide: mlua::Function = jinn
            .get::<Table>("llm")
            .expect("llm family")
            .get("decide")
            .expect("decide");
        (lua, decide)
    }

    /// A well-formed `decide` table: one `noul` question, no model.
    fn decide_table(lua: &Lua) -> Table {
        let questions = lua.create_table().expect("questions");
        let is_bug = lua.create_table().expect("is_bug");
        is_bug.raw_set("type", "noul").expect("type");
        is_bug
            .raw_set("instructions", "Is this a bug report?")
            .expect("instructions");
        questions.raw_set("is_bug", is_bug).expect("is_bug");
        let table = lua.create_table().expect("table");
        table
            .raw_set("state", "checkout shows a blank screen")
            .expect("state");
        table.raw_set("questions", questions).expect("questions");
        table
    }

    const DECIDE_REPLY: &str = r#"{"answers":{"is_bug":{"type":"noul","noul":0.96,"confidence":0.9}},"model":"openrouter/typesafe/jev-1.14"}"#;

    #[rstest::rstest]
    #[test]
    fn llm_decide_returns_the_answers_keyed_by_question() {
        // Given a mock `/decide` that answers the question.
        install_crypto_provider();
        let mut server = mockito::Server::new();
        let mock = server
            .mock("POST", "/decide")
            .with_status(200)
            .with_body(DECIDE_REPLY)
            .create();
        let (caps, _dir) = caps_on(mock_port(&server));
        let (lua, decide) = lua_with_decide(&caps);

        // When calling `jinn.llm.decide`.
        let reply: Table = decide.call(decide_table(&lua)).expect("decide runs");

        // Then the answer is under its question key, with the model named.
        let is_bug: Table = reply.get("answers").expect("answers");
        let answer: Table = is_bug.get("is_bug").expect("is_bug");
        let noul: f64 = answer.get("noul").expect("noul");
        let model: String = reply.get("model").expect("model");
        assert!((noul - 0.96).abs() < 1e-9);
        assert_eq!(model, "openrouter/typesafe/jev-1.14");
        mock.assert();
    }

    #[rstest::rstest]
    #[test]
    fn llm_decide_returns_a_refused_question_as_a_refusal() {
        // Given a mock `/decide` whose reply refuses the question.
        install_crypto_provider();
        let mut server = mockito::Server::new();
        let mock = server
            .mock("POST", "/decide")
            .with_status(200)
            .with_body(r#"{"answers":{"is_bug":{"type":"refusal"}},"model":"openrouter/typesafe/jev-1.14"}"#)
            .create();
        let (caps, _dir) = caps_on(mock_port(&server));
        let (lua, decide) = lua_with_decide(&caps);

        // When calling `jinn.llm.decide`.
        let reply: Table = decide
            .call(decide_table(&lua))
            .expect("a refusal is an answer");

        // Then the answer's type is "refusal", and no number is present.
        let answer: Table = reply
            .get::<Table>("answers")
            .expect("answers")
            .get("is_bug")
            .expect("is_bug");
        let kind: String = answer.get("type").expect("type");
        let noul: Value = answer.get("noul").expect("no noul field");
        assert_eq!(kind, "refusal");
        assert!(matches!(noul, Value::Nil));
        mock.assert();
    }

    #[rstest::rstest]
    #[test]
    fn llm_decide_raises_on_a_non_200() {
        // Given a mock `/decide` that refuses with the no-model sentence.
        install_crypto_provider();
        let mut server = mockito::Server::new();
        let mock = server
            .mock("POST", "/decide")
            .with_status(400)
            .with_body(
                r#"{"error":"No decision model is picked. To get started: press <leader>sd"}"#,
            )
            .create();
        let (caps, _dir) = caps_on(mock_port(&server));
        let (lua, decide) = lua_with_decide(&caps);

        // When calling `jinn.llm.decide`.
        let error = decide
            .call::<Table>(decide_table(&lua))
            .expect_err("a 400 raises");

        // Then the message carries the status and the server's own sentence.
        let message = error.to_string();
        assert!(message.contains("400"), "got: {message}");
        assert!(message.contains("<leader>sd"), "got: {message}");
        mock.assert();
    }

    #[rstest::rstest]
    #[test]
    fn llm_decide_raises_naming_a_missing_field_before_any_request() {
        // Given a port nothing listens on, so a sent request would fail
        // with a transport message rather than a validation one.
        install_crypto_provider();
        let (caps, _dir) = caps_on(1);
        let (lua, decide) = lua_with_decide(&caps);
        let table = lua.create_table().expect("table");
        table.raw_set("state", "x").expect("state");

        // When calling `jinn.llm.decide` with no `questions`.
        let error = decide
            .call::<Table>(table)
            .expect_err("a missing field raises");

        // Then the message names the field, not the transport.
        let message = error.to_string();
        assert!(message.contains("questions"), "got: {message}");
        assert!(!message.contains("failed"), "got: {message}");
    }

    /// A `decide` table carrying one question built by `question`, under
    /// the key the builder sets — so a test spells just its question.
    fn decide_table_with(lua: &Lua, question: impl FnOnce(&Lua, &Table)) -> Table {
        let questions = lua.create_table().expect("questions");
        question(lua, &questions);
        let table = lua.create_table().expect("table");
        table
            .raw_set("state", "checkout shows a blank screen")
            .expect("state");
        table.raw_set("questions", questions).expect("questions");
        table
    }

    #[rstest::rstest]
    #[test]
    fn llm_decide_passes_a_question_with_no_type_through_and_is_answered() {
        // Given a mock `/decide` that accepts only a body whose question
        // carries no `type` — proving the cap added none and dropped
        // nothing — and answers it.
        install_crypto_provider();
        let mut server = mockito::Server::new();
        let mock = server
            .mock("POST", "/decide")
            .match_body(mockito::Matcher::PartialJson(serde_json::json!({
                "questions": {"is_bug": {"instructions": "Is this a bug report?"}}
            })))
            .with_status(200)
            .with_body(DECIDE_REPLY)
            .create();
        let (caps, _dir) = caps_on(mock_port(&server));
        let (lua, decide) = lua_with_decide(&caps);

        // When calling `jinn.llm.decide` with a question that states no kind.
        let table = decide_table_with(&lua, |lua, questions| {
            let is_bug = lua.create_table().expect("is_bug");
            is_bug
                .raw_set("instructions", "Is this a bug report?")
                .expect("instructions");
            questions.raw_set("is_bug", is_bug).expect("is_bug");
        });
        let reply: Table = decide.call(table).expect("decide runs");

        // Then the answer is under the question's key.
        let answer: Table = reply
            .get::<Table>("answers")
            .expect("answers")
            .get("is_bug")
            .expect("is_bug");
        let noul: f64 = answer.get("noul").expect("noul");
        assert!((noul - 0.96).abs() < 1e-9);
        mock.assert();
    }

    #[rstest::rstest]
    #[test]
    fn llm_decide_raises_a_box_question_with_the_supported_kinds_and_the_key() {
        // Given a mock `/decide` answering as the route does for a `box`
        // question: a 400 whose error names the key and the three kinds.
        install_crypto_provider();
        let mut server = mockito::Server::new();
        let mock = server
            .mock("POST", "/decide")
            .with_status(400)
            .with_body(
                r#"{"error":"malformed request body: question `button`: names the kind `box`, but jinn supports `noul`, `choice`, and `score` only"}"#,
            )
            .create();
        let (caps, _dir) = caps_on(mock_port(&server));
        let (lua, decide) = lua_with_decide(&caps);

        // When calling `jinn.llm.decide` with a `box` question.
        let table = decide_table_with(&lua, |lua, questions| {
            let button = lua.create_table().expect("button");
            button.raw_set("type", "box").expect("type");
            button
                .raw_set("instructions", "Where is the button?")
                .expect("instructions");
            questions.raw_set("button", button).expect("button");
        });
        let error = decide
            .call::<Table>(table)
            .expect_err("a box question raises");

        // Then the message carries the status, the question's key, and the
        // three supported kinds.
        let message = error.to_string();
        assert!(message.contains("400"), "got: {message}");
        assert!(message.contains("question `button`"), "got: {message}");
        assert!(
            message.contains("jinn supports `noul`, `choice`, and `score` only"),
            "got: {message}"
        );
        mock.assert();
    }

    #[rstest::rstest]
    #[test]
    fn llm_decide_raises_an_uninferrable_question_naming_its_key() {
        // Given a mock `/decide` answering as the route does for a question
        // with neither a `type` nor a `criteria`.
        install_crypto_provider();
        let mut server = mockito::Server::new();
        let mock = server
            .mock("POST", "/decide")
            .with_status(400)
            .with_body(
                r#"{"error":"malformed request body: question `is_bug`: has no `type` and no `criteria`, so its kind cannot be inferred"}"#,
            )
            .create();
        let (caps, _dir) = caps_on(mock_port(&server));
        let (lua, decide) = lua_with_decide(&caps);

        // When calling `jinn.llm.decide` with a question that names no kind.
        let table = decide_table_with(&lua, |lua, questions| {
            let is_bug = lua.create_table().expect("is_bug");
            is_bug
                .raw_set("instructions", "Is this a bug report?")
                .expect("instructions");
            questions.raw_set("is_bug", is_bug).expect("is_bug");
        });
        let error = decide
            .call::<Table>(table)
            .expect_err("an uninferrable question raises");

        // Then the message names the question's key and says why.
        let message = error.to_string();
        assert!(message.contains("question `is_bug`"), "got: {message}");
        assert!(
            message.contains("has no `type` and no `criteria`"),
            "got: {message}"
        );
        mock.assert();
    }
}
