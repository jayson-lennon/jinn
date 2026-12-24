//! Parser tests over SSE fixtures from the Responses API reference.

#![allow(clippy::expect_used, clippy::indexing_slicing, reason = "test code")]

use serde_json::json;

use super::response::StreamResponseParser;
use crate::stream_event::{StopReason, StreamEvent};

/// One event, as a `data:` payload.
fn ev(kind: &str, extra: &serde_json::Value) -> String {
    let mut value = json!({ "type": kind });
    for (k, v) in extra.as_object().expect("an object") {
        value[k.as_str()] = v.clone();
    }
    value.to_string()
}

fn parse_all(parser: &mut StreamResponseParser, events: &[String]) -> Vec<StreamEvent> {
    events.iter().flat_map(|e| parser.parse_data(e)).collect()
}

/// One streamed function call: item added, two argument deltas, done.
fn call_events() -> Vec<String> {
    vec![
        ev(
            "response.output_item.added",
            &json!({
                "output_index": 0,
                "item": {"type":"function_call","id":"fc_1","call_id":"call_1","name":"read_file","arguments":""}
            }),
        ),
        ev(
            "response.function_call_arguments.delta",
            &json!({"output_index":0,"delta":"{\"path\":"}),
        ),
        ev(
            "response.function_call_arguments.delta",
            &json!({"output_index":0,"delta":"\"a.rs\"}"}),
        ),
        ev(
            "response.function_call_arguments.done",
            &json!({"output_index":0,"arguments":"{\"path\":\"a.rs\"}"}),
        ),
    ]
}

/// The reasoning item a reasoning model streams ahead of a tool call.
fn reasoning_item_event() -> String {
    ev(
        "response.output_item.added",
        &json!({
            "output_index": 0,
            "item": {"type":"reasoning","id":"rs_1","summary":[],"encrypted_content":"gAAAA-opaque"}
        }),
    )
}

/// The function call that follows the reasoning item, on the next index.
fn call_after_reasoning_events() -> Vec<String> {
    vec![
        ev(
            "response.output_item.added",
            &json!({
                "output_index": 1,
                "item": {"type":"function_call","id":"fc_1","call_id":"call_1","name":"read_file","arguments":""}
            }),
        ),
        ev(
            "response.function_call_arguments.done",
            &json!({"output_index":1,"arguments":"{\"path\":\"a.rs\"}"}),
        ),
    ]
}

#[rstest::rstest]
#[test]
fn text_deltas_become_text_events() {
    // Given a parser and a text delta.
    let mut parser = StreamResponseParser::new();

    // When parsing it.
    let out = parser.parse_data(&ev("response.output_text.delta", &json!({"delta":"Hel"})));

    // Then it is a Text event.
    assert!(matches!(out.as_slice(), [StreamEvent::Text(t)] if t == "Hel"));
}

#[rstest::rstest]
#[test]
fn reasoning_summary_deltas_become_reasoning_events() {
    // Given a parser and a reasoning-summary delta.
    let mut parser = StreamResponseParser::new();

    // When parsing it.
    let out = parser.parse_data(&ev(
        "response.reasoning_summary_text.delta",
        &json!({"delta":"think"}),
    ));

    // Then it is a Reasoning event.
    assert!(matches!(out.as_slice(), [StreamEvent::Reasoning(t)] if t == "think"));
}

#[rstest::rstest]
#[test]
fn raw_reasoning_deltas_become_reasoning_events() {
    // Given a parser and a raw reasoning-text delta.
    let mut parser = StreamResponseParser::new();

    // When parsing it.
    let out = parser.parse_data(&ev(
        "response.reasoning_text.delta",
        &json!({"delta":"think"}),
    ));

    // Then it is a Reasoning event.
    assert!(matches!(out.as_slice(), [StreamEvent::Reasoning(t)] if t == "think"));
}

#[rstest::rstest]
#[test]
fn an_unknown_event_type_produces_nothing() {
    // Given a parser and an event type jinn does not know.
    let mut parser = StreamResponseParser::new();

    // When parsing it.
    let out = parser.parse_data(&ev("response.queued", &json!({})));

    // Then nothing is emitted, and nothing fails.
    assert_eq!(out, Vec::<StreamEvent>::new());
}

#[rstest::rstest]
#[test]
fn an_unknown_output_item_type_produces_nothing() {
    // Given a parser and an output item jinn does not know.
    let mut parser = StreamResponseParser::new();

    // When parsing it.
    let out = parser.parse_data(&ev(
        "response.output_item.added",
        &json!({"output_index":0,"item":{"type":"web_search_call"}}),
    ));

    // Then nothing is emitted.
    assert_eq!(out, Vec::<StreamEvent>::new());
}

#[rstest::rstest]
#[test]
fn a_function_call_emits_start_then_delta_then_complete() {
    // Given a parser and one function call's events.
    let mut parser = StreamResponseParser::new();

    // When parsing them.
    let out = parse_all(&mut parser, &call_events());

    // Then start, deltas, and complete arrive in order.
    let kinds: Vec<&str> = out
        .iter()
        .map(|e| match e {
            StreamEvent::ToolUseStart { .. } => "start",
            StreamEvent::ToolUseInputDelta { .. } => "delta",
            StreamEvent::ToolUseComplete { .. } => "complete",
            _ => "other",
        })
        .collect();
    assert_eq!(kinds, ["start", "delta", "delta", "complete"]);
}

#[rstest::rstest]
#[test]
fn the_complete_event_carries_the_arguments_the_done_event_named() {
    // Given a function call's events.
    let mut parser = StreamResponseParser::new();

    // When parsing them.
    let out = parse_all(&mut parser, &call_events());

    // Then the completed call carries the `done` event's arguments.
    let [.., StreamEvent::ToolUseComplete { tool_call, .. }] = out.as_slice() else {
        panic!("a complete event")
    };
    assert_eq!(tool_call.arguments, r#"{"path":"a.rs"}"#);
}

#[rstest::rstest]
#[test]
fn the_complete_event_carries_the_call_id_and_name() {
    // Given a function call's events.
    let mut parser = StreamResponseParser::new();

    // When parsing them.
    let out = parse_all(&mut parser, &call_events());

    // Then the completed call carries the item's id and name.
    let [.., StreamEvent::ToolUseComplete { tool_call, .. }] = out.as_slice() else {
        panic!("a complete event")
    };
    assert_eq!(tool_call.id.as_str(), "call_1");
    assert_eq!(tool_call.name, "read_file");
}

#[rstest::rstest]
#[test]
fn a_reasoning_item_attaches_to_the_next_function_call() {
    // Given a reasoning item followed by a function call.
    let mut parser = StreamResponseParser::new();

    // When parsing both.
    let mut events = vec![reasoning_item_event()];
    events.extend(call_after_reasoning_events());
    let out = parse_all(&mut parser, &events);

    // Then the completed call carries the reasoning item verbatim.
    let [.., StreamEvent::ToolUseComplete { tool_call, .. }] = out.as_slice() else {
        panic!("a complete event")
    };
    let item = tool_call.reasoning_item.as_ref().expect("a reasoning item");
    assert!(
        item.as_json()
            .contains(r#""encrypted_content":"gAAAA-opaque""#)
    );
    assert!(item.as_json().contains(r#""id":"rs_1""#));
}

#[rstest::rstest]
#[test]
fn a_call_with_no_reasoning_item_ahead_of_it_carries_none() {
    // Given a function call with no reasoning item ahead of it.
    let mut parser = StreamResponseParser::new();

    // When parsing it.
    let out = parse_all(&mut parser, &call_events());

    // Then the completed call carries no reasoning item.
    let [.., StreamEvent::ToolUseComplete { tool_call, .. }] = out.as_slice() else {
        panic!("a complete event")
    };
    assert!(tool_call.reasoning_item.is_none());
}

#[rstest::rstest]
#[test]
fn completion_emits_done_with_usage_and_cached_tokens() {
    // Given a parser and a `response.completed` event with usage.
    let mut parser = StreamResponseParser::new();
    let done = ev(
        "response.completed",
        &json!({
            "response": {
                "model": "gpt-5",
                "usage": {"input_tokens": 100, "output_tokens": 20, "input_tokens_details": {"cached_tokens": 64}}
            }
        }),
    );

    // When parsing it.
    let out = parse_all(&mut parser, &[done]);

    // Then Done carries the usage, the cached count, and the model.
    let [
        StreamEvent::Done {
            stop_reason,
            usage,
            model,
        },
    ] = out.as_slice()
    else {
        panic!("a done event: {out:?}")
    };
    assert_eq!(*stop_reason, StopReason::EndTurn);
    assert_eq!(usage.as_ref().map(|u| u.prompt_tokens), Some(Some(100)));
    assert_eq!(usage.as_ref().map(|u| u.completion_tokens), Some(Some(20)));
    assert_eq!(usage.as_ref().map(|u| u.cached_tokens), Some(Some(64)));
    assert_eq!(model.as_deref(), Some("gpt-5"));
}

#[rstest::rstest]
#[test]
fn completion_after_a_function_call_stops_on_tool_use() {
    // Given a function call, then a completion.
    let mut parser = StreamResponseParser::new();
    let mut events = call_events();
    events.push(ev(
        "response.completed",
        &json!({"response": {"model": "gpt-5"}}),
    ));
    let out = parse_all(&mut parser, &events);

    // Then Done names the tool use.
    let [.., StreamEvent::Done { stop_reason, .. }] = out.as_slice() else {
        panic!("a done event: {out:?}")
    };
    assert_eq!(*stop_reason, StopReason::ToolUse);
}

#[rstest::rstest]
#[test]
fn a_failed_response_emits_an_error_then_done() {
    // Given a `response.failed` event carrying a server error.
    let mut parser = StreamResponseParser::new();
    let failed = ev(
        "response.failed",
        &json!({
            "response": {"error": {"code": "server_error", "message": "boom"}}
        }),
    );

    // When parsing it.
    let out = parse_all(&mut parser, &[failed]);

    // Then an Error then a Done arrive, and the error is retryable.
    let [
        StreamEvent::Error {
            error_type,
            retryable,
            ..
        },
        StreamEvent::Done { .. },
    ] = out.as_slice()
    else {
        panic!("error then done: {out:?}")
    };
    assert_eq!(error_type, "server_error");
    assert!(*retryable);
}

#[rstest::rstest]
#[case("server_error", true)]
#[case("usage_limit_reached", false)]
#[case("invalid_api_key", false)]
#[case("rate_limit_exceeded", true)]
fn error_retryability_follows_the_code(#[case] code: &str, #[case] retryable: bool) {
    // Given a failure with the code.
    let mut parser = StreamResponseParser::new();
    let failed = ev(
        "response.failed",
        &json!({"response": {"error": {"code": code, "message": "x"}}}),
    );

    // When parsing it.
    let out = parse_all(&mut parser, &[failed]);

    // Then its retryability is the code's.
    let [StreamEvent::Error { retryable: got, .. }, ..] = out.as_slice() else {
        panic!("an error: {out:?}")
    };
    assert_eq!(*got, retryable);
}

#[rstest::rstest]
#[test]
fn a_dropped_stream_completes_an_open_call_with_what_arrived() {
    // Given a parser that saw a function call's start but no arguments done.
    let mut parser = StreamResponseParser::new();
    parser.parse_data(&ev("response.output_item.added", &json!({"output_index":0,"item":{"type":"function_call","id":"fc_1","call_id":"call_1","name":"read_file","arguments":""}}),
    ));
    parser.parse_data(&ev(
        "response.function_call_arguments.delta",
        &json!({"output_index":0,"delta":"{\"path\"}"}),
    ));

    // When the stream ends.
    let out = parser.on_stream_end();

    // Then the open call completes with what arrived, and Done follows.
    let [
        StreamEvent::ToolUseComplete { tool_call, .. },
        StreamEvent::Done { stop_reason, .. },
    ] = out.as_slice()
    else {
        panic!("a complete then a done: {out:?}")
    };
    assert_eq!(tool_call.arguments, r#"{"path"}"#);
    assert_eq!(stop_reason, &StopReason::ToolUse);
}

#[rstest::rstest]
#[test]
fn an_open_call_is_completed_only_once() {
    // Given a parser that saw a function call complete.
    let mut parser = StreamResponseParser::new();
    parse_all(&mut parser, &call_events());

    // When the stream ends without a terminal event.
    let out = parser.on_stream_end();

    // Then the call is not completed a second time, and Done arrives once.
    let [StreamEvent::Done { .. }] = out.as_slice() else {
        panic!("a done event: {out:?}")
    };
}
