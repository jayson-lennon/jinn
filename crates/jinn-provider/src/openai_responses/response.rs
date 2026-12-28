//! Stream parser for the Responses API.
//!
//! The API streams typed events: each `data:` line is one JSON object with a
//! `type`. [`StreamResponseParser`] dispatches on that `type` and produces
//! the same [`StreamEvent`]s the Chat Completions parser does, so nothing
//! downstream knows which wire it is reading.
//!
//! An event type jinn does not know produces nothing — no error, no dropped
//! text. The event vocabulary grows without notice, and an unknown event
//! is never the one carrying the answer.
//!
//! A reasoning item the model emits ahead of a tool call is captured whole
//! and attached to that call's [`StreamEvent::ToolUseComplete`]: the next
//! request must replay it before the call, and the call's entry is where
//! it lives between requests.

use std::collections::HashMap;

use jinn_core_types::ToolCallId;
use jinn_core_types::reasoning_item::ReasoningItem;
use jinn_core_types::tool_types::ToolCall;
use serde_json::Value;

use crate::stream_event::{StopReason, StreamEvent, StreamUsage};

/// State carried across one response's events.
#[derive(Debug, Default)]
pub struct StreamResponseParser {
    /// Function calls seen this stream, by `output_index`.
    calls: HashMap<u64, CallState>,
    /// The reasoning item captured most recently and not yet attached.
    pending_reasoning: Option<ReasoningItem>,
    /// The model named on the response, echoed on `Done`.
    model: Option<String>,
    /// Whether a terminal `Done` has been emitted, so a dropped connection
    /// after `response.completed` does not emit a second.
    done_emitted: bool,
    /// Whether any function call completed this stream; decides the stop
    /// reason when the response completes.
    any_call_completed: bool,
}

/// One function call being assembled.
#[derive(Debug)]
struct CallState {
    id: ToolCallId,
    name: String,
    arguments: String,
    started: bool,
    reasoning_item: Option<ReasoningItem>,
    completed: bool,
}

impl StreamResponseParser {
    /// A parser for a fresh stream.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Parse one `data:` payload into stream events.
    pub fn parse_data(&mut self, json: &str) -> Vec<StreamEvent> {
        let Ok(value) = serde_json::from_str::<Value>(json) else {
            return Vec::new();
        };
        let Some(kind) = value.get("type").and_then(Value::as_str) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        match kind {
            "response.output_text.delta" => {
                if let Some(delta) = value.get("delta").and_then(Value::as_str)
                    && !delta.is_empty()
                {
                    out.push(StreamEvent::Text(delta.to_owned()));
                }
            }
            "response.reasoning_summary_text.delta" | "response.reasoning_text.delta" => {
                if let Some(delta) = value.get("delta").and_then(Value::as_str)
                    && !delta.is_empty()
                {
                    out.push(StreamEvent::Reasoning(delta.to_owned()));
                }
            }
            "response.output_item.added" => self.on_item_added(&value, &mut out),
            "response.function_call_arguments.delta" => {
                self.on_arguments_delta(&value, &mut out);
            }
            "response.function_call_arguments.done" => self.on_arguments_done(&value, &mut out),
            "response.completed" => self.on_completed(&value, &mut out),
            "response.failed" | "response.incomplete" => {
                if let Some(error) = terminal_error(&value, "response") {
                    out.push(error);
                }
                self.push_done(&mut out, None);
            }
            "error" => {
                if let Some(error) = terminal_error(&value, "") {
                    out.push(error);
                }
            }
            _ => {}
        }
        out
    }

    /// The byte stream ended. When no terminal event arrived — a dropped
    /// connection — complete every open call on what arrived and emit `Done`
    /// once, as the Chat Completions parser does. After a terminal event
    /// this yields nothing.
    pub fn on_stream_end(&mut self) -> Vec<StreamEvent> {
        if self.done_emitted {
            return Vec::new();
        }
        let mut out = Vec::new();
        self.push_done(&mut out, None);
        out
    }

    fn on_item_added(&mut self, value: &Value, out: &mut Vec<StreamEvent>) {
        let Some(item) = value.get("item") else {
            return;
        };
        let Some(index) = output_index(value) else {
            return;
        };
        match item.get("type").and_then(Value::as_str) {
            Some("reasoning") => {
                // Captured whole; it attaches to the next function call.
                if let Ok(captured) = serde_json::to_string(item)
                    && let Ok(parsed) = ReasoningItem::new(captured)
                {
                    self.pending_reasoning = Some(parsed);
                }
            }
            Some("function_call") => {
                let id = item
                    .get("call_id")
                    .or_else(|| item.get("id"))
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let name = item.get("name").and_then(Value::as_str).unwrap_or_default();
                let state = self.calls.entry(index).or_insert_with(|| CallState {
                    id: ToolCallId::from(id),
                    name: name.to_owned(),
                    arguments: String::new(),
                    started: false,
                    reasoning_item: None,
                    completed: false,
                });
                if let Some(reasoning) = self.pending_reasoning.take() {
                    state.reasoning_item = Some(reasoning);
                }
                if !state.started {
                    state.started = true;
                    out.push(StreamEvent::ToolUseStart {
                        index: index as usize,
                        id: state.id.clone(),
                        name: state.name.clone(),
                    });
                }
            }
            _ => {}
        }
    }

    fn on_arguments_delta(&mut self, value: &Value, out: &mut Vec<StreamEvent>) {
        let Some(index) = output_index(value) else {
            return;
        };
        let Some(delta) = value.get("delta").and_then(Value::as_str) else {
            return;
        };
        if let Some(state) = self.calls.get_mut(&index) {
            state.arguments.push_str(delta);
            out.push(StreamEvent::ToolUseInputDelta {
                index: index as usize,
                partial_json: delta.to_owned(),
            });
        }
    }

    fn on_arguments_done(&mut self, value: &Value, out: &mut Vec<StreamEvent>) {
        let Some(index) = output_index(value) else {
            return;
        };
        let Some(arguments) = value.get("arguments").and_then(Value::as_str) else {
            return;
        };
        let Some(state) = self.calls.get_mut(&index) else {
            return;
        };
        state.arguments.clear();
        state.arguments.push_str(arguments);
        if state.completed {
            return;
        }
        state.completed = true;
        self.any_call_completed = true;
        let mut tool_call = ToolCall::new(
            state.id.clone(),
            state.name.clone(),
            state.arguments.clone(),
        );
        if let Some(item) = &state.reasoning_item {
            tool_call = tool_call.with_reasoning_item(item.clone());
        }
        out.push(StreamEvent::ToolUseComplete {
            index: index as usize,
            tool_call,
        });
    }

    fn on_completed(&mut self, value: &Value, out: &mut Vec<StreamEvent>) {
        let Some(response) = value.get("response") else {
            self.push_done(out, None);
            return;
        };
        if let Some(model) = response.get("model").and_then(Value::as_str) {
            self.model = Some(model.to_owned());
        }
        let usage = response.get("usage").map(usage_from);
        self.push_done(out, usage);
    }

    fn push_done(&mut self, out: &mut Vec<StreamEvent>, usage: Option<StreamUsage>) {
        if self.done_emitted {
            return;
        }
        self.done_emitted = true;
        // Calls whose arguments never finished still complete, with what
        // arrived, so a call cut off by the terminal event is not lost.
        out.extend(self.drain_unfinished_calls());
        out.push(StreamEvent::Done {
            stop_reason: if self.any_call_completed {
                StopReason::ToolUse
            } else {
                StopReason::EndTurn
            },
            usage,
            model: self.model.clone(),
        });
    }

    fn drain_unfinished_calls(&mut self) -> Vec<StreamEvent> {
        let mut out = Vec::new();
        let mut indices: Vec<u64> = self
            .calls
            .iter()
            .filter(|(_, s)| !s.completed)
            .map(|(i, _)| *i)
            .collect();
        indices.sort_unstable();
        for index in indices {
            if let Some(state) = self.calls.get_mut(&index) {
                state.completed = true;
                self.any_call_completed = true;
                let mut tool_call = ToolCall::new(
                    state.id.clone(),
                    state.name.clone(),
                    state.arguments.clone(),
                );
                if let Some(item) = &state.reasoning_item {
                    tool_call = tool_call.with_reasoning_item(item.clone());
                }
                out.push(StreamEvent::ToolUseComplete {
                    index: index as usize,
                    tool_call,
                });
            }
        }
        out
    }
}

fn output_index(value: &Value) -> Option<u64> {
    value.get("output_index").and_then(Value::as_u64)
}

/// The error carried by a `response.failed`, `response.incomplete`, or
/// `error` event, classified for retry.
fn terminal_error(value: &Value, under: &str) -> Option<StreamEvent> {
    let error = if under.is_empty() {
        value
    } else {
        value.get(under)?.get("error")?
    };
    let code = error
        .get("code")
        .and_then(Value::as_str)
        .unwrap_or("unknown_error");
    let message = error
        .get("message")
        .and_then(Value::as_str)
        .unwrap_or("the response failed");
    Some(StreamEvent::Error {
        error_type: code.to_owned(),
        message: message.to_owned(),
        retryable: error_is_retryable(code),
    })
}

/// Whether a failed response's error code is worth retrying.
///
/// Auth, permission, malformed-request, and plan-usage codes are
/// deterministic: the same request fails the same way. Everything else —
/// server errors, timeouts, overloaded, a plain rate limit — is worth
/// another attempt.
#[must_use]
pub fn error_is_retryable(code: &str) -> bool {
    const DETERMINISTIC: &[&str] = &[
        "invalid_api_key",
        "invalid_prompt",
        "invalid_request_error",
        "permission_error",
        "authentication_error",
        "usage_limit_reached",
        "usage_not_included",
        "subscription_sharing_usage_limit_exceeded",
        "subscription_sharing_usage_unavailable",
        "insufficient_quota",
        "model_not_found",
    ];
    !DETERMINISTIC.contains(&code)
}

/// Usage as the terminal event reports it.
fn usage_from(usage: &Value) -> StreamUsage {
    let cached = usage
        .get("input_tokens_details")
        .and_then(|d| d.get("cached_tokens"))
        .and_then(Value::as_u64);
    StreamUsage {
        prompt_tokens: usage.get("input_tokens").and_then(Value::as_u64),
        completion_tokens: usage.get("output_tokens").and_then(Value::as_u64),
        cost: None,
        cached_tokens: cached,
    }
}
