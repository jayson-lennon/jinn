//! Tests for the entry-kind → (role, body) extraction that feeds the FTS index.

use jinn_core_types::ChatEntryKind;
use jinn_core_types::session_id::SessionId;

use super::extract::extract_searchable;
use super::model::{SearchableRole, TranscriptView};

#[rstest::rstest]
#[test]
fn intersession_extracts_as_a_user_role_body() {
    // Given an inter-session kind whose text carries the sender's attribution.
    let kind = ChatEntryKind::Intersession {
        source_session: SessionId::new(),
        source_name: None,
        target_session: SessionId::new(),
        text: "[Message from session abc]: orchestrator says hello".to_owned(),
    };

    // When extracting the searchable view.
    let extracted = extract_searchable(&kind);

    // Then it is indexed under the User role with the full text as the body.
    assert_eq!(
        extracted,
        Some((
            SearchableRole::User,
            "[Message from session abc]: orchestrator says hello".to_owned()
        ))
    );
}

#[rstest::rstest]
#[test]
fn actor_kind_remains_unindexed() {
    // Given an actor kind (hidden agent chatter).
    let kind = ChatEntryKind::Actor {
        source: "worker".to_owned(),
        text: "internal progress note".to_owned(),
    };

    // When extracting the searchable view.
    let extracted = extract_searchable(&kind);

    // Then it yields None — only the intersession arm's membership changed.
    assert_eq!(extracted, None);
}

#[rstest::rstest]
#[case::user(ChatEntryKind::User { display: "hi".to_owned(), expanded: "hi".to_owned(), attachments: Vec::new(), outcome: jinn_core_types::AttachmentOutcome::default() })]
#[case::assistant(ChatEntryKind::Assistant("hello".to_owned()))]
#[case::system(ChatEntryKind::System("status".to_owned()))]
#[case::error(ChatEntryKind::Error("boom".to_owned()))]
fn conversation_view_keeps_the_thread_kinds(#[case] kind: ChatEntryKind) {
    // Given a thread-bearing kind.
    // When asking the conversation view about it.
    // Then it belongs to the view.
    assert!(TranscriptView::Conversation.includes(&kind));
}

#[rstest::rstest]
#[case::tool_call(ChatEntryKind::ToolCall { id: jinn_core_types::ToolCallId::from("c"), name: "bash".to_owned(), arguments: "{}".to_owned(), child_session: None, reasoning_item: None })]
#[case::tool_result(ChatEntryKind::ToolResult { id: jinn_core_types::ToolCallId::from("c"), name: "bash".to_owned(), content: "ok".to_owned(), status: jinn_core_types::ToolResultStatus::Success, full_content: None, truncation: None, pin_position: None, is_alert: false, attachments: Vec::new() })]
#[case::thinking(ChatEntryKind::Thinking("hmm".to_owned()))]
#[case::transient(ChatEntryKind::Transient("hint".to_owned()))]
#[case::actor(ChatEntryKind::Actor { source: "bash".to_owned(), text: "out".to_owned() })]
#[case::annotation(ChatEntryKind::Annotation { citations: Vec::new() })]
fn conversation_view_drops_the_non_thread_kinds(#[case] kind: ChatEntryKind) {
    // Given a kind that is tool noise, UI-only, or display-only.
    // When asking the conversation view about it.
    // Then it is dropped.
    assert!(!TranscriptView::Conversation.includes(&kind));
}

#[rstest::rstest]
#[case::assistant(ChatEntryKind::Assistant("hello".to_owned()))]
#[case::system(ChatEntryKind::System("status".to_owned()))]
#[case::compaction(ChatEntryKind::Compaction { summary: "s".to_owned(), tokens_before: 1, tokens_after: 1, entries_compacted: 1, model_used: String::new() })]
fn user_view_keeps_nothing_but_user_entries(#[case] kind: ChatEntryKind) {
    // Given a non-user thread kind.
    // When asking the user view about it.
    // Then it is dropped — the view is what the user said.
    assert!(!TranscriptView::User.includes(&kind));
}

#[rstest::rstest]
fn conversation_view_drops_an_assistant_shell_that_carried_only_a_tool_call() {
    // Given the empty assistant entry a tool call rides in.
    let shell = ChatEntryKind::Assistant(String::new());

    // When asking the conversation view about it.
    // Then it is dropped — the shell keeps a tool loop well-formed and says
    // nothing to a reader, while a text-bearing assistant is kept.
    assert!(!TranscriptView::Conversation.includes(&shell));
    assert!(TranscriptView::Conversation.includes(&ChatEntryKind::Assistant("done".to_owned())));
}

#[rstest::rstest]
fn view_labels_round_trip_through_parse() {
    // Given the two view labels.
    // When parsing each.
    // Then each parses back to its view, and an unknown label is None.
    assert_eq!(
        TranscriptView::parse("conversation"),
        Some(TranscriptView::Conversation)
    );
    assert_eq!(TranscriptView::parse("user"), Some(TranscriptView::User));
    assert_eq!(TranscriptView::parse("assistant"), None);
}
