//! The Freehand status footer, carried inside the tool result it measures.
//!
//! Freehand reports where the model stands — turn, context size, cumulative
//! tokens, elapsed time — with one line per dispatch. That line is the meter
//! reading for the observation it rides with, so it is written into the last
//! tool result's content rather than stored as a chat entry: a `user`-role
//! line at the bottom of the context reads as a person speaking, and a
//! persisted entry survives into every later request.
//!
//! The block is bracketed in `<harness>…</harness>` because, inside a tool
//! result, a bare line is indistinguishable from the command's own stdout.
//! Decoration happens once, on the assembled messages, after
//! [`enforce_valid_tool_sequences`](crate::entries_to_messages) has ordered
//! the batch, so the dispatch and the `transcript.json` export carry the same
//! bytes. Nothing is persisted.

use jinn_provider::LlmMessage;

/// The opening tag of the footer block. Paired with [`FOOTER_CLOSE`] around
/// the status line; the importer strips exactly this trailing block.
pub const FOOTER_OPEN: &str = "<harness>";

/// The closing tag of the footer block.
pub const FOOTER_CLOSE: &str = "</harness>";

/// Appends `footer` as a `<harness>` block to the content of the **last**
/// message when that message is a tool result; otherwise does nothing.
///
/// Only the last element is inspected. A batch's results are in call order
/// after `enforce_valid_tool_sequences`, so the last `Tool` is the batch's
/// final result and the one the meter describes. A trailing message of any
/// other role — a steering nudge, a handoff nudge, an assistant reply — means
/// there is no observation for the meter to ride with, and the call is a
/// no-op. Decorating an already-decorated message changes nothing.
pub fn decorate_status_footer(messages: &mut [LlmMessage], footer: &str) {
    let Some(LlmMessage::Tool { content, .. }) = messages.last_mut() else {
        return;
    };
    if content.ends_with(FOOTER_CLOSE) {
        return;
    }
    content.push_str("\n\n");
    content.push_str(FOOTER_OPEN);
    content.push('\n');
    content.push_str(footer);
    content.push('\n');
    content.push_str(FOOTER_CLOSE);
}

/// Removes a trailing `<harness>` block from `content`, returning the text
/// that stood before it; `content` itself when no such block ends it.
///
/// The exporter writes the block into tool content, so an edited
/// `transcript.json` carries it. Only a block at the very end is the
/// footer — a command's stdout may legitimately print `<harness>` in the
/// middle, and that text is the model's to keep.
#[must_use]
pub fn strip_footer_block(content: &str) -> &str {
    // The separator the decorator writes, found last so a tag the command
    // itself printed earlier is never mistaken for the footer.
    const SEPARATOR: &str = "\n\n<harness>\n";
    content
        .rsplit_once(SEPARATOR)
        .filter(|(_, block)| block.ends_with(FOOTER_CLOSE))
        .map_or(content, |(output, _)| output)
}

#[cfg(test)]
mod tests {
    #![allow(
        clippy::expect_used,
        clippy::indexing_slicing,
        clippy::panic,
        reason = "tests index fixed fixtures and assert with expect/panic"
    )]

    use super::*;
    use jinn_core_types::ToolCallId;
    use jinn_provider::{LlmMessage, ToolCall};

    fn tool(id: &str, content: &str) -> LlmMessage {
        LlmMessage::Tool {
            tool_call_id: ToolCallId::new(id),
            name: "bash".to_owned(),
            content: content.to_owned(),
            attachments: Vec::new(),
        }
    }

    fn non_tool_tail(kind: &str) -> LlmMessage {
        match kind {
            "user" => LlmMessage::User {
                content: "nudge".to_owned(),
                attachments: Vec::new(),
            },
            "assistant" => LlmMessage::Assistant {
                content: "done".to_owned(),
                tool_calls: None,
            },
            "assistant_with_calls" => LlmMessage::Assistant {
                content: String::new(),
                tool_calls: Some(vec![ToolCall {
                    id: ToolCallId::new("call"),
                    name: "bash".to_owned(),
                    arguments: "{}".to_owned(),
                }]),
            },
            other => panic!("unknown tail kind {other}"),
        }
    }

    fn content_of(message: &LlmMessage) -> &str {
        match message {
            LlmMessage::Tool { content, .. } => content,
            other => panic!("not a tool message: {other:?}"),
        }
    }

    #[rstest::rstest]
    fn decoration_lands_on_the_last_tool_message_only() {
        // Given a batch of two tool results.
        let mut messages = vec![tool("a", "first"), tool("b", "second")];

        // When decorating.
        decorate_status_footer(&mut messages, "turn 2 | ...");

        // Then only the last result carries the block.
        assert_eq!(content_of(&messages[0]), "first");
        assert!(content_of(&messages[1]).ends_with(FOOTER_CLOSE));
    }

    #[rstest::rstest]
    fn decoration_is_a_no_op_when_the_last_message_is_not_a_tool(
        #[values("user", "assistant", "assistant_with_calls")] kind: &str,
    ) {
        // Given a tool result followed by a non-tool message.
        let mut messages = vec![tool("a", "first"), non_tool_tail(kind)];

        // When decorating.
        decorate_status_footer(&mut messages, "turn 2 | ...");

        // Then nothing changed.
        assert_eq!(content_of(&messages[0]), "first");
        assert!(!format!("{:?}", messages[1]).contains(FOOTER_CLOSE));
    }

    #[rstest::rstest]
    fn decoration_is_idempotent() {
        // Given a tool result.
        let mut messages = vec![tool("a", "out")];

        // When decorating twice.
        decorate_status_footer(&mut messages, "turn 2 | ...");
        decorate_status_footer(&mut messages, "turn 2 | ...");

        // Then exactly one block is present.
        assert_eq!(content_of(&messages[0]).matches(FOOTER_CLOSE).count(), 1);
    }

    #[rstest::rstest]
    fn decoration_preserves_the_tool_output_above_the_block() {
        // Given a tool result whose stdout ends in its own newline.
        let mut messages = vec![tool("a", "677\n")];

        // When decorating.
        decorate_status_footer(&mut messages, "turn 2 | ...");

        // Then the stdout is still the byte-exact prefix of the content.
        assert!(content_of(&messages[0]).starts_with("677\n\n\n<harness>\n"));
    }

    #[rstest::rstest]
    fn block_is_exactly_open_line_close() {
        // Given a tool result with empty stdout.
        let mut messages = vec![tool("a", "")];

        // When decorating.
        decorate_status_footer(&mut messages, "turn 2 | ...");

        // Then the appended text is the bracketed line and nothing else.
        assert_eq!(
            content_of(&messages[0]),
            "\n\n<harness>\nturn 2 | ...\n</harness>"
        );
    }

    #[rstest::rstest]
    fn strip_removes_a_trailing_block_and_keeps_the_output_above_it() {
        // Given a tool result as the exporter writes it.
        let content = "677\n\n<harness>\nturn 5 | ...\n</harness>";

        // When stripping.
        // Then only the output remains.
        assert_eq!(strip_footer_block(content), "677");
    }

    #[rstest::rstest]
    fn strip_leaves_a_non_trailing_harness_string_alone() {
        // Given stdout that happens to print the tag mid-stream.
        let content = "before <harness>\n</harness> after";

        // When stripping.
        // Then the content is unchanged: the tag is not at the end.
        assert_eq!(strip_footer_block(content), content);
    }

    #[rstest::rstest]
    fn strip_leaves_a_block_free_result_byte_identical() {
        // Given an ordinary tool result, trailing newline and all.
        let content = "678 Cargo.toml\n";

        // When stripping.
        // Then nothing changed.
        assert_eq!(strip_footer_block(content), content);
    }

    #[rstest::rstest]
    fn strip_of_an_empty_result_is_empty() {
        assert_eq!(strip_footer_block(""), "");
    }

    #[rstest::rstest]
    fn decoration_on_an_empty_vector_is_a_no_op() {
        // Given no messages at all.
        let mut messages: Vec<LlmMessage> = Vec::new();

        // When decorating.
        decorate_status_footer(&mut messages, "turn 2 | ...");

        // Then nothing happened.
        assert_eq!(messages, Vec::new());
    }
}
