//! Request body for the Responses API.
//!
//! The assembled prompt becomes `instructions` (the system prompt) and an
//! `input` array of items in history order. Tool calls travel as
//! `function_call` items and their results as `function_call_output` items,
//! each paired by `call_id`. A tool call that carries a provider reasoning
//! item sends that item ahead of itself, verbatim: the API rejects a call
//! whose reasoning item is missing.

use serde::Serialize;

use crate::ToolChoice;
use jinn_core_types::reasoning::ReasoningEffort;
use jinn_core_types::tool_types::ToolDefinition;
use jinn_core_types::{Attachment, LlmMessage};

/// Top-level request body.
#[derive(Debug, Serialize)]
pub struct ResponsesRequest {
    /// The model that answers.
    pub model: String,
    /// The assembled system prompt, when there is one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub instructions: Option<String>,
    /// The conversation as items, in history order.
    pub input: Vec<serde_json::Value>,
    /// Always streamed.
    pub stream: bool,
    /// Never stored server-side: jinn owns the history.
    pub store: bool,
    /// Function tool definitions, when any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tools: Option<Vec<serde_json::Value>>,
    /// `auto` or `none`; definitions stay on the wire either way.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_choice: Option<&'static str>,
    /// Resolved reasoning effort, in the Responses shape.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<ReasoningBody>,
    /// Extra body fields from config, merged under jinn's own fields.
    #[serde(flatten)]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

/// The `reasoning` object: `{ "effort": "low" | "medium" | "high" | … }`.
#[derive(Debug, Serialize)]
pub struct ReasoningBody {
    /// The effort level in OpenAI's spelling.
    pub effort: &'static str,
}

/// Build the request body for one dispatch.
///
/// `extra_body` is merged last-but-one: a user key wins over a jinn key of
/// the same name, so a hand-written `reasoning` or `tool_choice` in
/// `providers.toml` is never clobbered.
#[must_use]
pub fn build_request(
    model: &str,
    system_prompt: Option<&str>,
    messages: &[LlmMessage],
    tools: &[ToolDefinition],
    extra_body: &serde_json::Map<String, serde_json::Value>,
    tool_choice: ToolChoice,
    reasoning: Option<ReasoningEffort>,
) -> ResponsesRequest {
    let input = messages
        .iter()
        .flat_map(message_to_items)
        .collect::<Vec<_>>();

    let tools = if tools.is_empty() {
        None
    } else {
        Some(tools.iter().map(tool_definition_to_item).collect())
    };

    let tool_choice = tools.as_ref().map(|_| match tool_choice {
        ToolChoice::Auto => "auto",
        ToolChoice::None => "none",
    });

    let reasoning = reasoning
        .filter(|_| {
            !extra_body.contains_key("reasoning") && !extra_body.contains_key("reasoning_effort")
        })
        .map(|effort| ReasoningBody {
            effort: effort.as_str(),
        });

    ResponsesRequest {
        model: model.to_owned(),
        instructions: system_prompt.map(str::to_owned),
        input,
        stream: true,
        store: false,
        tools,
        tool_choice,
        reasoning,
        extra: extra_body.clone(),
    }
}

/// One message's items: usually one, more for a tool result with images.
fn message_to_items(message: &LlmMessage) -> Vec<serde_json::Value> {
    match message {
        LlmMessage::User {
            content,
            attachments,
        } => vec![user_message(content, attachments)],
        LlmMessage::Assistant {
            content,
            tool_calls,
        } => assistant_items(content, tool_calls.as_deref()),
        LlmMessage::Tool {
            tool_call_id,
            name: _,
            content,
            attachments,
        } => {
            let mut items = vec![serde_json::json!({
                "type": "function_call_output",
                "call_id": tool_call_id.as_str(),
                "output": content,
            })];
            if !attachments.is_empty() {
                items.push(user_message("", attachments));
            }
            items
        }
    }
}

/// An assistant turn: a message item for its text, then one
/// `function_call` item per call, each preceded by its reasoning item.
fn assistant_items(
    content: &str,
    tool_calls: Option<&[jinn_core_types::ToolCall]>,
) -> Vec<serde_json::Value> {
    let mut items = Vec::new();
    if !content.is_empty() {
        items.push(serde_json::json!({
            "type": "message",
            "role": "assistant",
            "content": content,
        }));
    }
    for call in tool_calls.unwrap_or_default() {
        if let Some(item) = &call.reasoning_item {
            // The item is replayed exactly as the provider returned it; the
            // API validates its shape, and jinn never reads inside it.
            if let Ok(value) = serde_json::from_str::<serde_json::Value>(item.as_json()) {
                items.push(value);
            }
        }
        items.push(serde_json::json!({
            "type": "function_call",
            "call_id": call.id.as_str(),
            "name": call.name,
            "arguments": call.arguments,
        }));
    }
    if items.is_empty() {
        items.push(serde_json::json!({
            "type": "message",
            "role": "assistant",
            "content": "",
        }));
    }
    items
}

/// A user turn: plain text, or text plus `input_image` / `input_video` /
/// `input_audio` parts.
fn user_message(content: &str, attachments: &[Attachment]) -> serde_json::Value {
    if attachments.is_empty() {
        return serde_json::json!({
            "type": "message",
            "role": "user",
            "content": content,
        });
    }
    // The text part is omitted when empty, so a tool result's synthesized
    // user message carries its attachments alone.
    let mut parts = Vec::new();
    if !content.is_empty() {
        parts.push(serde_json::json!({ "type": "input_text", "text": content }));
    }
    parts.extend(attachments.iter().map(|attachment| match attachment {
        Attachment::Image { .. } => serde_json::json!({
            "type": "input_image",
            "image_url": attachment.data_url(),
        }),
        Attachment::Video { .. } => serde_json::json!({
            "type": "input_video",
            "video_url": attachment.data_url(),
        }),
        Attachment::Audio { media_type, .. } => serde_json::json!({
            "type": "input_audio",
            "input_audio": {
                "data": attachment.base64(),
                "format": audio_format(media_type),
            }
        }),
    }));
    serde_json::json!({
        "type": "message",
        "role": "user",
        "content": parts,
    })
}

/// The `input_audio.format` a media type names: the subtype itself, with
/// the two spellings OpenAI documents (`wav`, `mp3`) mapped from their
/// media-type spellings and every other container named as it is.
fn audio_format(media_type: &str) -> String {
    let subtype = media_type.split_once('/').map_or(media_type, |(_, s)| s);
    match subtype {
        "mpeg" => "mp3".to_owned(),
        "x-wav" | "wave" => "wav".to_owned(),
        "mp4" => "m4a".to_owned(),
        other => other.to_owned(),
    }
}

/// A function tool definition in the Responses shape.
fn tool_definition_to_item(def: &ToolDefinition) -> serde_json::Value {
    serde_json::json!({
        "type": "function",
        "name": def.name,
        "description": def.description,
        "parameters": def.parameters,
        "strict": false,
    })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, reason = "test code")]
    use super::*;
    use jinn_core_types::ReasoningItem;
    use jinn_core_types::tool_types::ToolCall;
    use serde_json::json;

    fn build(messages: &[LlmMessage]) -> serde_json::Value {
        let body = build_request(
            "gpt-5",
            Some("be terse"),
            messages,
            &[],
            &serde_json::Map::new(),
            ToolChoice::Auto,
            None,
        );
        serde_json::to_value(&body).expect("serializes")
    }

    fn tool_def() -> ToolDefinition {
        ToolDefinition {
            name: "read_file".to_owned(),
            description: "Read a file".to_owned(),
            parameters: json!({"type":"object","properties":{}}),
            prompt_snippet: None,
            prompt_guidelines: vec![],
            server_tool_type: None,
        }
    }

    fn user(text: &str) -> LlmMessage {
        LlmMessage::User {
            content: text.to_owned(),
            attachments: vec![],
        }
    }

    fn reasoning_call() -> ToolCall {
        ToolCall::new(
            "call_1".into(),
            "read_file".to_owned(),
            r#"{"path":"a.rs"}"#.to_owned(),
        )
        .with_reasoning_item(
            ReasoningItem::new(
                r#"{"type":"reasoning","id":"rs_1","summary":[],"encrypted_content":"gAAAA"}"#,
            )
            .expect("a JSON object"),
        )
    }

    #[rstest::rstest]
    #[test]
    fn a_text_turn_sends_instructions_and_a_user_message_item() {
        // Given a system prompt and one user message.
        // When building the request.
        let body = build(&[user("hi")]);

        // Then the system prompt is `instructions` and the message is an input item.
        assert_eq!(body["instructions"], "be terse");
        assert_eq!(
            body["input"],
            json!([{"type":"message","role":"user","content":"hi"}])
        );
    }

    #[rstest::rstest]
    #[test]
    fn the_request_always_streams_and_never_stores() {
        // When building any request.
        let body = build(&[user("hi")]);

        // Then it streams and is not stored server-side.
        assert_eq!(body["stream"], true);
        assert_eq!(body["store"], false);
    }

    #[rstest::rstest]
    #[test]
    fn a_tool_call_replays_its_reasoning_item_before_itself() {
        // Given a history with a tool call carrying a reasoning item.
        let messages = vec![
            user("read a"),
            LlmMessage::Assistant {
                content: String::new(),
                tool_calls: Some(vec![reasoning_call()]),
            },
            LlmMessage::Tool {
                tool_call_id: "call_1".into(),
                name: "read_file".to_owned(),
                content: "ok".to_owned(),
                attachments: vec![],
            },
        ];

        // When building the request.
        let body = build(&messages);

        // Then the reasoning item is sent verbatim, immediately before its call.
        assert_eq!(
            body["input"][1],
            json!({"type":"reasoning","id":"rs_1","summary":[],"encrypted_content":"gAAAA"})
        );
        assert_eq!(body["input"][2]["type"], "function_call");
        assert_eq!(body["input"][2]["call_id"], "call_1");
        assert_eq!(body["input"][3]["type"], "function_call_output");
    }

    #[rstest::rstest]
    #[test]
    fn a_tool_call_without_a_reasoning_item_sends_no_reasoning_item() {
        // Given a history with a tool call that carries no reasoning item.
        let messages = vec![LlmMessage::Assistant {
            content: String::new(),
            tool_calls: Some(vec![ToolCall::new(
                "call_1".into(),
                "read_file".to_owned(),
                "{}".to_owned(),
            )]),
        }];

        // When building the request.
        let body = build(&messages);

        // Then no reasoning item is sent.
        assert!(
            body["input"]
                .as_array()
                .expect("an array")
                .iter()
                .all(|item| item["type"] != "reasoning")
        );
    }

    #[rstest::rstest]
    #[test]
    fn function_tools_are_sent_in_the_responses_shape() {
        // Given one tool definition.
        // When building the request.
        let body = build_request(
            "gpt-5",
            None,
            &[user("hi")],
            &[tool_def()],
            &serde_json::Map::new(),
            ToolChoice::Auto,
            None,
        );

        // Then the tool is a flat function item with `strict: false`, and choice is `auto`.
        let body = serde_json::to_value(&body).expect("serializes");
        assert_eq!(
            body["tools"],
            json!([{"type":"function","name":"read_file","description":"Read a file",
                    "parameters":{"type":"object","properties":{}},"strict":false}])
        );
        assert_eq!(body["tool_choice"], "auto");
    }

    #[rstest::rstest]
    #[test]
    fn tool_choice_none_keeps_the_definitions() {
        // Given tools and `ToolChoice::None`.
        // When building the request.
        let body = build_request(
            "gpt-5",
            None,
            &[user("hi")],
            &[tool_def()],
            &serde_json::Map::new(),
            ToolChoice::None,
            None,
        );
        let body = serde_json::to_value(&body).expect("serializes");

        // Then the definitions stay and the choice is `none`.
        assert_eq!(body["tools"].as_array().map(Vec::len), Some(1));
        assert_eq!(body["tool_choice"], "none");
    }

    #[rstest::rstest]
    #[test]
    fn resolved_effort_is_sent_as_the_reasoning_object() {
        // Given a resolved effort.
        // When building the request.
        let body = build_request(
            "gpt-5",
            None,
            &[user("hi")],
            &[],
            &serde_json::Map::new(),
            ToolChoice::Auto,
            Some(ReasoningEffort::High),
        );
        let body = serde_json::to_value(&body).expect("serializes");

        // Then it is `reasoning.effort`.
        assert_eq!(body["reasoning"], json!({"effort":"high"}));
    }

    #[rstest::rstest]
    #[test]
    fn a_user_reasoning_key_in_extra_body_is_never_clobbered() {
        // Given a user-set `reasoning` key in extra_body and a resolved effort.
        let mut extra = serde_json::Map::new();
        extra.insert(
            "reasoning".to_owned(),
            json!({"effort":"low","summary":"auto"}),
        );

        // When building the request.
        let body = build_request(
            "gpt-5",
            None,
            &[user("hi")],
            &[],
            &extra,
            ToolChoice::Auto,
            Some(ReasoningEffort::High),
        );
        let body = serde_json::to_value(&body).expect("serializes");

        // Then the user's key is sent untouched.
        assert_eq!(body["reasoning"], json!({"effort":"low","summary":"auto"}));
    }

    #[rstest::rstest]
    #[test]
    fn an_image_attachment_is_sent_as_an_input_image_part() {
        // Given a user message with an image attachment.
        let attachment = Attachment::image("image/png".to_owned(), vec![1, 2, 3]);
        let messages = vec![LlmMessage::User {
            content: "what is this".to_owned(),
            attachments: vec![attachment],
        }];

        // When building the request.
        let body = build(&messages);

        // Then the image travels as `input_image` with the data URL.
        let parts = body["input"][0]["content"].as_array().expect("parts");
        assert_eq!(parts[0], json!({"type":"input_text","text":"what is this"}));
        assert_eq!(parts[1]["type"], "input_image");
        assert!(
            parts[1]["image_url"]
                .as_str()
                .expect("a url")
                .starts_with("data:image/png;base64,")
        );
    }

    #[rstest::rstest]
    #[test]
    fn a_video_clip_is_sent_as_an_input_video_part() {
        // Given a user message with a video clip.
        let messages = vec![LlmMessage::User {
            content: "watch".to_owned(),
            attachments: vec![Attachment::video(
                "video/webm".to_owned(),
                vec![1, 2, 3],
                Some(1_000),
            )],
        }];

        // When building the request.
        let body = build(&messages);

        // Then the clip travels as `input_video` with its data URL.
        let parts = body["input"][0]["content"].as_array().expect("parts");
        assert_eq!(parts[0], json!({"type":"input_text","text":"watch"}));
        assert_eq!(
            parts[1],
            json!({"type":"input_video","video_url":"data:video/webm;base64,AQID"})
        );
    }

    #[rstest::rstest]
    #[case("audio/wav", "wav")]
    #[case("audio/mpeg", "mp3")]
    #[case("audio/webm", "webm")]
    fn an_audio_clip_is_sent_as_an_input_audio_part(
        #[case] media_type: &str,
        #[case] format: &str,
    ) {
        // Given a user message with an audio clip in that container.
        let messages = vec![LlmMessage::User {
            content: "listen".to_owned(),
            attachments: vec![Attachment::audio(
                media_type.to_owned(),
                vec![1, 2, 3],
                Some(1_000),
            )],
        }];

        // When building the request.
        let body = build(&messages);

        // Then the clip travels as `input_audio` with bare base64 and the
        // format its media type names.
        let parts = body["input"][0]["content"].as_array().expect("parts");
        assert_eq!(
            parts[1],
            json!({"type":"input_audio","input_audio":{"data":"AQID","format":format}})
        );
    }

    #[rstest::rstest]
    fn a_tool_result_with_an_image_emits_its_output_then_a_user_message() {
        // Given a tool result carrying an image attachment.
        let attachment = Attachment::image("image/png".to_owned(), vec![1, 2, 3]);
        let messages = vec![LlmMessage::Tool {
            tool_call_id: "call_1".into(),
            name: "read_file".to_owned(),
            content: "saw a file".to_owned(),
            attachments: vec![attachment],
        }];

        // When building the request.
        let body = build(&messages);

        // Then the output comes first, the image in a user message after it.
        assert_eq!(body["input"][0]["type"], "function_call_output");
        assert_eq!(body["input"][1]["type"], "message");
        assert_eq!(body["input"][1]["role"], "user");
        assert_eq!(body["input"][1]["content"][0]["type"], "input_image");
    }
}
