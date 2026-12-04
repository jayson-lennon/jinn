//! Freehand transcript import — the model-edited `transcript.json` read
//! back into typed [`ChatEntry`] history.
//!
//! The file is the OpenAI Chat-Completions message array the exporter
//! wrote (see [`crate::transcript_export`]), possibly edited by the model
//! with the shell. This module converts each wire object back to the entry
//! kind it projects from, validates that the result is a well-formed
//! conversation the provider would accept, and fails closed on anything
//! else — a rejected edit never reaches the provider.
//!
//! # Mapping
//!
//! | Wire object | Entry |
//! |---|---|
//! | `user`, string content | `ChatEntry::user` |
//! | `user`, content array | `ChatEntry::user_with_attachments` (`image_url` parts → attachments, `text` parts joined) |
//! | `assistant` with text | `ChatEntry::assistant` |
//! | `assistant.tool_calls[]` | one `ChatEntry::tool_call` each |
//! | `tool` | `ChatEntry::tool_result` (name recovered from the matching call) |
//! | `user` directly after a `tool`, whose only text is `[Image attached from tool call …]` | folded onto that tool result's attachments |
//!
//! # Validation
//!
//! - A `tool` message must resolve to an id declared by a preceding
//!   assistant's `tool_calls`; an orphan is rejected.
//! - Every declared call must be resolved before the conversation ends.
//! - `system` is rejected: the system prompt is never in the file.
//! - The converted entries run through
//!   [`entries_to_messages::enforce_valid_tool_sequences`] as a second net.

use std::collections::HashMap;

use error_stack::{Report, ResultExt};
use jinn_core_types::attachment::Attachment;
use jinn_core_types::{ChatEntry, ToolResultStatus};
use wherror::Error;

use crate::entries_to_messages::{enforce_valid_tool_sequences, entries_to_messages};
use crate::status_footer_decoration::strip_footer_block;

/// The text the exporter writes on the synthesized user turn that carries a
/// tool result's images; the importer folds such a turn back onto the
/// preceding tool result.
const IMAGE_FOLLOW_ON_PREFIX: &str = "[Image attached from tool call ";

/// Why an edited transcript was rejected.
#[derive(Debug, Error)]
#[error(debug)]
pub enum TranscriptError {
    /// The file is not valid JSON or not a JSON array.
    Parse(String),
    /// A `tool` message names an id no preceding assistant declared.
    OrphanToolCall { id: String },
    /// An assistant declared a call that has no result before the end.
    UnresolvedCall { id: String },
    /// A message carried a role the wire format does not define here.
    UnknownRole(String),
    /// A message's content was neither a string nor a well-formed array.
    InvalidContent(String),
    /// An `image_url` part was not a base64 data URL.
    ImageDecode(String),
    /// The file could not be read or written.
    Io {
        /// The path involved, rendered for the message.
        path: String,
        /// The OS error text.
        message: String,
    },
}

/// Parses and validates an edited transcript into typed entries.
///
/// # Errors
///
/// Returns a [`Report<TranscriptError>`] naming the first reason the file
/// is not a well-formed conversation. The caller's history is expected to
/// be left untouched on error.
pub fn import_transcript(text: &str) -> Result<Vec<ChatEntry>, Report<TranscriptError>> {
    let wire: Vec<serde_json::Value> = serde_json::from_str(text)
        .map_err(|error| TranscriptError::Parse(error.to_string()))
        .attach("transcript.json is not a JSON array")?;
    let entries = walk(&wire)?;
    validate_sequences(&entries)?;
    Ok(entries)
}

/// The message the `Error` entry carries when an edit is rejected.
#[must_use]
pub fn rejection_message(error: &Report<TranscriptError>) -> String {
    format!("transcript.json rejected: {error}; the previous context was kept")
}

fn walk(wire: &[serde_json::Value]) -> Result<Vec<ChatEntry>, Report<TranscriptError>> {
    let mut walker = Walker::default();
    for message in wire {
        walker.message(message)?;
    }
    walker.finish()
}

/// One pass over the wire array, carrying the pairing state the `tool`
/// role needs: which calls are open, and each call's name (the wire's
/// `tool` message does not repeat it).
#[derive(Default)]
struct Walker {
    entries: Vec<ChatEntry>,
    open_calls: Vec<String>,
    call_names: HashMap<String, String>,
}

impl Walker {
    fn message(&mut self, message: &serde_json::Value) -> Result<(), Report<TranscriptError>> {
        let role = message
            .get("role")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| TranscriptError::UnknownRole("<missing role>".to_owned()))?;
        match role {
            "user" => self.user(message),
            "assistant" => self.assistant(message),
            "tool" => self.tool(message),
            other => Err(TranscriptError::UnknownRole(other.to_owned()).into()),
        }
    }

    fn user(&mut self, message: &serde_json::Value) -> Result<(), Report<TranscriptError>> {
        let (text, attachments) = user_content(message)?;
        if self.fold_follow_on(&text, &attachments) {
            return Ok(());
        }
        if text.is_empty() && attachments.is_empty() {
            return Err(TranscriptError::InvalidContent("empty user message".to_owned()).into());
        }
        self.open_calls.clear();
        self.entries
            .push(ChatEntry::user_with_attachments(text, attachments));
        Ok(())
    }

    /// A user turn whose text is the exporter's follow-on caption is the
    /// second half of a tool result's two-object shape: its images belong
    /// on the preceding tool result, not on a new entry.
    fn fold_follow_on(&mut self, text: &str, attachments: &[Attachment]) -> bool {
        if !text.starts_with(IMAGE_FOLLOW_ON_PREFIX) {
            return false;
        }
        let Some(ChatEntry {
            kind:
                jinn_core_types::ChatEntryKind::ToolResult {
                    attachments: existing,
                    ..
                },
            ..
        }) = self.entries.last_mut()
        else {
            return false;
        };
        existing.extend_from_slice(attachments);
        true
    }

    fn assistant(&mut self, message: &serde_json::Value) -> Result<(), Report<TranscriptError>> {
        let text = message
            .get("content")
            .map_or(Ok(String::new()), |content| match content {
                serde_json::Value::Null => Ok(String::new()),
                serde_json::Value::String(s) => Ok(s.clone()),
                other => Err(TranscriptError::InvalidContent(format!(
                    "assistant content must be a string or null, got {other}"
                ))),
            })?;
        let calls = Self::declared_calls(message)?;
        if text.is_empty() && calls.is_empty() {
            return Err(TranscriptError::InvalidContent(
                "assistant message with neither text nor tool calls".to_owned(),
            )
            .into());
        }
        self.open_calls.clear();
        if !text.is_empty() {
            self.entries.push(ChatEntry::assistant(text));
        }
        for call in calls {
            self.open_calls.push(call.id.as_str().to_owned());
            self.call_names
                .insert(call.id.as_str().to_owned(), call.name.clone());
            self.entries
                .push(ChatEntry::tool_call(call.id, call.name, call.arguments));
        }
        Ok(())
    }

    fn declared_calls(
        message: &serde_json::Value,
    ) -> Result<Vec<jinn_core_types::ToolCall>, Report<TranscriptError>> {
        let Some(calls) = message.get("tool_calls") else {
            return Ok(Vec::new());
        };
        let serde_json::Value::Array(calls) = calls else {
            return Err(
                TranscriptError::InvalidContent("tool_calls must be an array".to_owned()).into(),
            );
        };
        calls.iter().map(parse_tool_call).collect()
    }

    fn tool(&mut self, message: &serde_json::Value) -> Result<(), Report<TranscriptError>> {
        let id = message
            .get("tool_call_id")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| {
                TranscriptError::InvalidContent("tool message without tool_call_id".to_owned())
            })?;
        let name = self
            .call_names
            .get(id)
            .ok_or_else(|| TranscriptError::OrphanToolCall { id: id.to_owned() })?;
        let content = match message.get("content") {
            Some(serde_json::Value::String(s)) => s.clone(),
            Some(serde_json::Value::Null) | None => String::new(),
            Some(other) => {
                return Err(TranscriptError::InvalidContent(format!(
                    "tool content must be a string, got {other}"
                ))
                .into());
            }
        };
        self.open_calls.retain(|open| open != id);
        // The footer the last export wrote into this result is the
        // harness's, not the model's; it is re-written fresh each dispatch.
        let content = strip_footer_block(&content).to_owned();
        self.entries.push(ChatEntry::tool_result(
            id,
            name.clone(),
            content,
            ToolResultStatus::Success,
        ));
        Ok(())
    }

    fn finish(self) -> Result<Vec<ChatEntry>, Report<TranscriptError>> {
        if let Some(id) = self.open_calls.first() {
            return Err(TranscriptError::UnresolvedCall { id: id.clone() }.into());
        }
        Ok(self.entries)
    }
}

fn parse_tool_call(
    call: &serde_json::Value,
) -> Result<jinn_core_types::ToolCall, Report<TranscriptError>> {
    let invalid = |what: &str| {
        Report::new(TranscriptError::InvalidContent(format!(
            "tool_calls entry {what}"
        )))
        .attach("each entry needs id and function { name, arguments }")
    };
    let id = call
        .get("id")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| invalid("without a string id"))?;
    let function = call
        .get("function")
        .ok_or_else(|| invalid("without a function object"))?;
    let name = function
        .get("name")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| invalid("without a function.name"))?;
    // Providers send `arguments` as a JSON-encoded string; a model that
    // hand-edited the file may have written the object directly.
    let arguments = match function.get("arguments") {
        Some(serde_json::Value::String(s)) => s.clone(),
        Some(value @ serde_json::Value::Object(_)) => value.to_string(),
        _ => return Err(invalid("without function.arguments")),
    };
    Ok(jinn_core_types::ToolCall {
        id: id.into(),
        name: name.to_owned(),
        arguments,
    })
}

/// Splits a `user` message's content into text and attachments.
fn user_content(
    message: &serde_json::Value,
) -> Result<(String, Vec<Attachment>), Report<TranscriptError>> {
    match message.get("content") {
        Some(serde_json::Value::String(s)) => Ok((s.clone(), Vec::new())),
        Some(serde_json::Value::Array(parts)) => {
            let mut text = Vec::new();
            let mut attachments = Vec::new();
            for part in parts {
                match part.get("type").and_then(serde_json::Value::as_str) {
                    Some("text") => text.push(
                        part.get("text")
                            .and_then(serde_json::Value::as_str)
                            .unwrap_or_default()
                            .to_owned(),
                    ),
                    Some("image_url") => {
                        let url = part
                            .get("image_url")
                            .and_then(|image_url| image_url.get("url"))
                            .and_then(serde_json::Value::as_str)
                            .unwrap_or_default();
                        let attachment = Attachment::from_data_url(url).ok_or_else(|| {
                            TranscriptError::ImageDecode(url.chars().take(40).collect())
                        })?;
                        attachments.push(attachment);
                    }
                    _ => {
                        return Err(TranscriptError::InvalidContent(
                            "user content part must be text or image_url".to_owned(),
                        )
                        .into());
                    }
                }
            }
            Ok((text.join("\n"), attachments))
        }
        Some(serde_json::Value::Null) | None => {
            Err(TranscriptError::InvalidContent("user message has no content".to_owned()).into())
        }
        Some(serde_json::Value::Object(_)) => Err(TranscriptError::InvalidContent(
            "user content must be a string or an array of parts, not a single part".to_owned(),
        )
        .into()),
        Some(other) => Err(TranscriptError::InvalidContent(format!(
            "user content must be a string or an array of parts, got {other}"
        ))
        .into()),
    }
}

/// The second net: project the entries the way dispatch would and confirm
/// the tripwire has nothing to strip.
fn validate_sequences(entries: &[ChatEntry]) -> Result<(), Report<TranscriptError>> {
    let mut messages = entries_to_messages(entries);
    let before = messages.len();
    enforce_valid_tool_sequences(&mut messages);
    if messages.len() != before {
        return Err(Report::new(TranscriptError::OrphanToolCall {
            id: "<stripped by sequence validation>".to_owned(),
        })
        .attach("the edited transcript leaves a tool loop the provider would reject"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #![allow(
        clippy::expect_used,
        clippy::panic,
        clippy::indexing_slicing,
        reason = "test code"
    )]
    use jinn_core_types::ChatEntryKind;

    use jinn_provider::LlmMessage;

    use super::*;
    use crate::transcript_export::serialize_history;

    fn import(text: &str) -> Result<Vec<ChatEntry>, Report<TranscriptError>> {
        import_transcript(text)
    }

    fn kinds(entries: &[ChatEntry]) -> Vec<&str> {
        entries
            .iter()
            .map(|entry| match &entry.kind {
                ChatEntryKind::User { .. } => "user",
                ChatEntryKind::Assistant(_) => "assistant",
                ChatEntryKind::ToolCall { .. } => "tool_call",
                ChatEntryKind::ToolResult { .. } => "tool_result",
                _ => "other",
            })
            .collect()
    }

    #[rstest::rstest]
    fn import_user_with_string_content() {
        // Given a user message with plain string content.
        let text = r#"[{"role":"user","content":"hello"}]"#;

        // When importing.
        let entries = import(text).expect("imports");

        // Then one User entry carries the text.
        assert!(
            matches!(&entries[0].kind, ChatEntryKind::User { expanded, .. } if expanded == "hello")
        );
    }

    #[rstest::rstest]
    fn import_user_with_image_url_decodes_to_attachment() {
        // Given a user message with an inline PNG data URL.
        let text = r#"[{"role":"user","content":[{"type":"image_url","image_url":{"url":"data:image/png;base64,AQID"}},{"type":"text","text":"look"}]}]"#;

        // When importing.
        let entries = import(text).expect("imports");

        // Then the entry carries one image attachment with the decoded bytes.
        let ChatEntryKind::User {
            expanded,
            attachments,
            ..
        } = &entries[0].kind
        else {
            panic!("expected a user entry");
        };
        assert_eq!(expanded, "look");
        assert_eq!(attachments.len(), 1);
        assert_eq!(attachments[0].media_type(), "image/png");
        assert_eq!(attachments[0].data(), &[1, 2, 3]);
    }

    #[rstest::rstest]
    fn import_assistant_with_null_content_and_tool_calls_emits_only_tool_call_entries() {
        // Given an assistant whose content is null and which declares one call.
        let text = r#"[{"role":"assistant","content":null,"tool_calls":[{"id":"c1","type":"function","function":{"name":"bash","arguments":"{\"command\":\"ls\"}"}}]}]"#;

        // When importing (the call is unresolved, so only the walk is checked).
        let error = import(text).expect_err("unresolved call is rejected");

        // Then the error is UnresolvedCall — the assistant itself produced no
        // Assistant entry that would have been accepted first.
        assert!(
            matches!(error.current_context(), TranscriptError::UnresolvedCall { id } if id == "c1")
        );
    }

    #[rstest::rstest]
    fn import_tool_message_recovers_name_from_its_call() {
        // Given a complete tool loop.
        let text = r#"[{"role":"assistant","content":null,"tool_calls":[{"id":"c1","type":"function","function":{"name":"bash","arguments":"{}"}}]},{"role":"tool","tool_call_id":"c1","content":"ok"}]"#;

        // When importing.
        let entries = import(text).expect("imports");

        // Then the tool result entry names the tool its call declared.
        let ChatEntryKind::ToolResult { name, content, .. } = &entries[1].kind else {
            panic!("expected a tool result entry, got {:?}", kinds(&entries));
        };
        assert_eq!(name, "bash");
        assert_eq!(content, "ok");
    }

    #[rstest::rstest]
    fn import_strips_a_trailing_footer_block_from_tool_content() {
        // Given a tool result as the exporter writes it, footer inside.
        let text = r#"[{"role":"assistant","content":null,"tool_calls":[{"id":"c1","type":"function","function":{"name":"bash","arguments":"{}"}}]},{"role":"tool","tool_call_id":"c1","content":"677\n\n<harness>\nturn 5 | ...\n</harness>"}]"#;

        // When importing.
        let entries = import(text).expect("imports");

        // Then the result holds only the command's output.
        let ChatEntryKind::ToolResult { content, .. } = &entries[1].kind else {
            panic!("expected a tool result entry, got {:?}", kinds(&entries));
        };
        assert_eq!(content, "677");
    }

    #[rstest::rstest]
    fn import_leaves_a_non_trailing_harness_string_in_tool_content() {
        // Given stdout that prints the tag mid-stream — the model's text.
        let text = r#"[{"role":"assistant","content":null,"tool_calls":[{"id":"c1","type":"function","function":{"name":"bash","arguments":"{}"}}]},{"role":"tool","tool_call_id":"c1","content":"before <harness>\n</harness> after"}]"#;

        // When importing.
        let entries = import(text).expect("imports");

        // Then the content is kept whole.
        let ChatEntryKind::ToolResult { content, .. } = &entries[1].kind else {
            panic!("expected a tool result entry, got {:?}", kinds(&entries));
        };
        assert_eq!(content, "before <harness>\n</harness> after");
    }

    #[rstest::rstest]
    fn import_folds_synthesized_image_user_message_onto_preceding_tool_result() {
        // Given the two-object shape the exporter writes for an image-bearing
        // tool result.
        let text = r#"[{"role":"assistant","content":null,"tool_calls":[{"id":"c1","type":"function","function":{"name":"read_image","arguments":"{}"}}]},{"role":"tool","tool_call_id":"c1","content":""},{"role":"user","content":[{"type":"image_url","image_url":{"url":"data:image/png;base64,AQID"}},{"type":"text","text":"[Image attached from tool call c1 (read_image)]"}]}]"#;

        // When importing.
        let entries = import(text).expect("imports");

        // Then there are exactly two entries and the tool result carries the image.
        assert_eq!(kinds(&entries), ["tool_call", "tool_result"]);
        let ChatEntryKind::ToolResult { attachments, .. } = &entries[1].kind else {
            panic!("expected a tool result");
        };
        assert_eq!(attachments.len(), 1);
    }

    #[rstest::rstest]
    #[case(r#"{"role":"user"}"#, "user message has no content")]
    #[case(r#"{"role":"user","content":null}"#, "user message has no content")]
    #[case(
        r#"{"role":"user","content":{"type":"text","text":"hi"}}"#,
        "user content must be a string or an array of parts, not a single part"
    )]
    #[case(
        r#"{"role":"user","content":7}"#,
        "user content must be a string or an array of parts, got 7"
    )]
    fn import_names_what_is_wrong_with_a_user_message(
        #[case] message: &str,
        #[case] expected: &str,
    ) {
        // Given a user message whose content has the wrong shape.
        let text = format!("[{message}]");

        // When importing.
        let error = import(&text).expect_err("malformed content rejected");

        // Then the rejection names the shape it got, not a generic rule.
        let message = rejection_message(&error);
        assert!(message.contains(expected), "{message}");
    }

    #[rstest::rstest]
    fn import_rejects_orphan_tool_message() {
        // Given a tool message no assistant declared.
        let text = r#"[{"role":"user","content":"hi"},{"role":"tool","tool_call_id":"nope","content":"ok"}]"#;

        // When importing.
        let error = import(text).expect_err("orphan rejected");

        // Then the error names the orphan id.
        assert!(
            matches!(error.current_context(), TranscriptError::OrphanToolCall { id } if id == "nope")
        );
    }

    #[rstest::rstest]
    fn import_rejects_declared_call_without_result() {
        // Given an assistant that declares a call the conversation never resolves.
        let text = r#"[{"role":"assistant","content":null,"tool_calls":[{"id":"c1","type":"function","function":{"name":"bash","arguments":"{}"}}]}]"#;

        // When importing.
        let error = import(text).expect_err("unresolved rejected");

        // Then the error names the unresolved id.
        assert!(
            matches!(error.current_context(), TranscriptError::UnresolvedCall { id } if id == "c1")
        );
    }

    #[rstest::rstest]
    fn import_rejects_system_role() {
        // Given a system message: the system prompt is never in the file.
        let text = r#"[{"role":"system","content":"you are"}]"#;

        // When importing.
        let error = import(text).expect_err("system rejected");

        // Then the error names the role.
        assert!(
            matches!(error.current_context(), TranscriptError::UnknownRole(role) if role == "system")
        );
    }

    #[rstest::rstest]
    fn import_rejects_non_data_image_url() {
        // Given an image_url that points at a remote URL instead of inline bytes.
        let text = r#"[{"role":"user","content":[{"type":"image_url","image_url":{"url":"https://example.com/a.png"}}]}]"#;

        // When importing.
        let error = import(text).expect_err("remote URL rejected");

        // Then the error is ImageDecode naming the URL.
        assert!(
            matches!(error.current_context(), TranscriptError::ImageDecode(url) if url.starts_with("https://"))
        );
    }

    #[rstest::rstest]
    fn import_rejects_invalid_json() {
        // Given text that is not JSON.
        let text = "[{role: user";

        // When importing.
        let error = import(text).expect_err("invalid JSON rejected");

        // Then the error is Parse.
        assert!(matches!(error.current_context(), TranscriptError::Parse(_)));
    }

    #[rstest::rstest]
    fn export_then_import_preserves_every_message() {
        // Given a history exercising every wire shape in the canonical
        // projection `assemble()` produces: text and its calls share one
        // assistant message, as a real provider emits them.
        let messages = vec![
            LlmMessage::User {
                content: "hello".to_owned(),
                attachments: Vec::new(),
            },
            LlmMessage::Assistant {
                content: "checking".to_owned(),
                tool_calls: Some(vec![jinn_core_types::ToolCall {
                    id: "c1".into(),
                    name: "bash".to_owned(),
                    arguments: r#"{"command":"ls"}"#.to_owned(),
                }]),
            },
            LlmMessage::Tool {
                tool_call_id: "c1".into(),
                name: "bash".to_owned(),
                content: "ok".to_owned(),
                attachments: vec![Attachment::image("image/png".to_owned(), vec![1, 2, 3])],
            },
            LlmMessage::Assistant {
                content: "done".to_owned(),
                tool_calls: None,
            },
        ];

        // When exporting and importing the result unchanged.
        let export = serialize_history(&messages);
        let entries = import(&export.text).expect("round-trips");

        // Then the imported entries project back to the same wire array.
        let round_tripped = jinn_provider::history_to_wire_json(&entries_to_messages(&entries));
        assert_eq!(
            serde_json::to_value(round_tripped).expect("serializes"),
            serde_json::from_str::<serde_json::Value>(&export.text).expect("parses")
        );
    }

    #[rstest::rstest]
    fn export_import_export_is_stable_across_a_footer() {
        // Given a continuation whose last tool result carries the footer,
        // as every Freehand dispatch writes it.
        let mut messages = vec![
            LlmMessage::Assistant {
                content: String::new(),
                tool_calls: Some(vec![jinn_core_types::ToolCall {
                    id: "c1".into(),
                    name: "bash".to_owned(),
                    arguments: "{}".to_owned(),
                }]),
            },
            LlmMessage::Tool {
                tool_call_id: "c1".into(),
                name: "bash".to_owned(),
                content: "ok".to_owned(),
                attachments: Vec::new(),
            },
        ];
        crate::status_footer_decoration::decorate_status_footer(&mut messages, "turn 2 | ...");
        let first = serialize_history(&messages);

        // When importing that file and dispatching the next continuation,
        // which decorates the same result again with the same line.
        let entries = import(&first.text).expect("imports");
        let mut again = entries_to_messages(&entries);
        crate::status_footer_decoration::decorate_status_footer(&mut again, "turn 2 | ...");
        let second = serialize_history(&again);

        // Then the second export is byte-identical: the stale block was
        // stripped on the way in, not nested.
        assert_eq!(first.text, second.text);
    }
}
