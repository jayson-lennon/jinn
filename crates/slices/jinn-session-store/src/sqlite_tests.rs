#![allow(
    clippy::expect_used,
    clippy::panic,
    clippy::unreachable,
    clippy::indexing_slicing,
    reason = "test code"
)]

use super::sqlite::{extract_attachments, serialize_lean_kind};
use crate::sqlite::SqliteSessionStore;
use jinn_core_types::ToolResultStatus;
use jinn_core_types::{ChatEntry, ChatEntryKind, EntryTiming, SessionId};
use jinn_session_state::ChatSessionState;
use jinn_session_state::SessionRevision;
use jinn_session_state::SessionStore;
use jinn_session_store_msg::TranscriptView;
use marked_path::MarkedPathAccess as _;
use std::collections::HashSet;

/// Creates a minimal `ChatSessionState` for testing.
fn make_session(id: &SessionId, title: &str) -> ChatSessionState {
    let mut session = ChatSessionState::new();
    session.set_session_id(id.clone());
    session.set_title(title.to_owned());
    session.push_entry(ChatEntry::user("hello"));
    session
}

async fn make_store() -> (jinn_testutil::JinnTempDir, SqliteSessionStore) {
    let dir = jinn_testutil::tempdir();
    let store = SqliteSessionStore::new_in(&dir.path).await.expect("store");
    (dir, store)
}

#[rstest::rstest]
#[tokio::test]
async fn save_creates_summary() {
    // Given a SqliteSessionStore in a temp directory.
    let (_dir, store) = make_store().await;
    let session_id = SessionId::new();
    let session = make_session(&session_id, "Test Session");

    // When saving and loading summaries.
    store.save(&session.capture_snapshot()).await.expect("save");
    let summaries = store.load_summaries().await.expect("load_summaries");

    // Then one summary is returned.
    assert_eq!(summaries.len(), 1);
    assert_eq!(summaries[0].session_id, session_id);
    assert_eq!(summaries[0].title, "Test Session");
}

#[rstest::rstest]
#[tokio::test]
async fn load_session_restores_data() {
    // Given a SqliteSessionStore in a temp directory.
    let (_dir, store) = make_store().await;
    let session_id = SessionId::new();
    let session = make_session(&session_id, "Test Session");

    // When saving and loading the session.
    store.save(&session.capture_snapshot()).await.expect("save");
    let loaded = store
        .load_session(&session_id)
        .await
        .expect("load_session")
        .expect("should have a session");

    // Then the session data matches.
    assert_eq!(loaded.session_id(), &session_id);
    assert_eq!(loaded.title(), Some("Test Session"));
    assert_eq!(loaded.history().len(), 1);
}

#[rstest::rstest]
#[tokio::test]
async fn degraded_token_expanded_survives_save_and_reload() {
    // Given a session with a resolved degraded user entry (marker set, expanded literal).
    let (_dir, store) = make_store().await;
    let session_id = SessionId::new();
    let raw = jinn_testutil::volume_root()
        .join_all(["nonexistent", "whatever"])
        .expect("bare-name join keeps the root absolute");
    let raw = raw.as_path().to_string_lossy().into_owned();
    let token = format!("@{raw}");
    let mut session = ChatSessionState::new();
    session.set_session_id(session_id.clone());
    let mut entry = ChatEntry::user(format!("describe {token}"));
    // Simulate the post-resolution state: outcome set, expanded still containing the literal.
    if let jinn_core_types::ChatEntryKind::User { outcome, .. } = &mut entry.kind {
        outcome.degraded.push(jinn_core_types::ResolvedToken {
            raw: raw.clone(),
            abs: jinn_testutil::volume_root()
                .join_all(["nonexistent", "whatever"])
                .expect("bare-name join keeps the root absolute"),
        });
    }
    session.push_entry(entry);

    // When saving and reloading the session.
    store.save(&session.capture_snapshot()).await.expect("save");
    let loaded = store
        .load_session(&session_id)
        .await
        .expect("load_session")
        .expect("should have a session");

    // Then the AI-facing expanded text keeps the literal token (no file:// revert).
    let expanded = loaded
        .history()
        .iter()
        .rev()
        .find_map(|e| match &e.kind {
            ChatEntryKind::User { expanded, .. } => Some(expanded.clone()),
            _ => None,
        })
        .expect("user entry");
    assert!(
        expanded.contains(token.as_str()),
        "reloaded expanded must keep literal token: {expanded}"
    );
    assert!(
        !expanded.contains("file://"),
        "reloaded expanded must not contain file://: {expanded}"
    );
}

#[rstest::rstest]
#[tokio::test]
async fn attachment_outcome_survives_save_and_reload() {
    // Given a resolved user entry carrying BOTH an attached and a degraded token.
    let (_dir, store) = make_store().await;
    let session_id = SessionId::new();
    let mut session = ChatSessionState::new();
    session.set_session_id(session_id.clone());
    let mut entry = ChatEntry::user("see @real.png and @whatever");
    if let ChatEntryKind::User { outcome, .. } = &mut entry.kind {
        outcome.attached.push(jinn_core_types::ResolvedToken {
            raw: "real.png".to_owned(),
            abs: jinn_testutil::volume_root()
                .join_all(["abs", "real.png"])
                .expect("bare-name join keeps the root absolute"),
        });
        outcome.degraded.push(jinn_core_types::ResolvedToken {
            raw: "whatever".to_owned(),
            abs: jinn_testutil::volume_root()
                .join_all(["abs", "whatever"])
                .expect("bare-name join keeps the root absolute"),
        });
    }
    session.push_entry(entry);

    // When saving and reloading.
    store.save(&session.capture_snapshot()).await.expect("save");
    let loaded = store
        .load_session(&session_id)
        .await
        .expect("load_session")
        .expect("should have a session");

    // Then the per-token outcome marker round-trips through SQLite — both the
    // attached and degraded tokens survive, so the render can color them after
    // reload (closing the masked-marker gap).
    let outcome = loaded
        .history()
        .iter()
        .rev()
        .find_map(|e| match &e.kind {
            ChatEntryKind::User { outcome, .. } => Some(outcome.clone()),
            _ => None,
        })
        .expect("user entry");
    assert_eq!(outcome.attached.len(), 1);
    assert_eq!(outcome.attached[0].raw, "real.png");
    assert_eq!(outcome.degraded.len(), 1);
    assert_eq!(outcome.degraded[0].raw, "whatever");
}

#[rstest::rstest]
#[tokio::test]
async fn summaries_returns_correct_count() {
    // Given a store with 2 sessions.
    let (_dir, store) = make_store().await;
    let id_a = SessionId::new();
    let id_b = SessionId::new();

    store
        .save(&make_session(&id_a, "A").capture_snapshot())
        .await
        .expect("save A");
    store
        .save(&make_session(&id_b, "B").capture_snapshot())
        .await
        .expect("save B");

    // When loading summaries.
    let summaries = store.load_summaries().await.expect("load_summaries");

    // Then 2 summaries are returned.
    assert_eq!(summaries.len(), 2);
}

#[rstest::rstest]
#[tokio::test]
async fn save_updates_existing_session() {
    // Given a store with a saved session.
    let (_dir, store) = make_store().await;
    let session_id = SessionId::new();
    let mut session = make_session(&session_id, "v1");
    store
        .save(&session.capture_snapshot())
        .await
        .expect("save v1");

    // When saving again with updated title.
    session.set_title("v2".to_owned());
    session.push_entry(ChatEntry::assistant("world"));
    store
        .save(&session.capture_snapshot())
        .await
        .expect("save v2");

    // Then the summary reflects v2.
    let summaries = store.load_summaries().await.expect("load_summaries");
    assert_eq!(summaries.len(), 1);
    assert_eq!(summaries[0].title, "v2");

    // And the loaded session has both entries.
    let loaded = store
        .load_session(&session_id)
        .await
        .expect("load_session")
        .expect("should exist");
    assert_eq!(loaded.history().len(), 2);
}

/// A token ledger record with the given sent/received counts.
pub(super) fn token_record(sent: u32, received: u32) -> jinn_token_count_msg::TokenRecord {
    jinn_token_count_msg::TokenRecord {
        model_used: None,
        timestamp: jiff::Timestamp::now(),
        tokens_sent: sent,
        tokens_received: received,
        cost: None,
        prompt_tokens: None,
        cached_tokens: None,
    }
}

#[rstest::rstest]
#[tokio::test]
async fn failed_complete_snapshot_write_rolls_back_every_durable_part() {
    // Given one complete snapshot with metadata, an attachment, history, and a token record.
    let (_dir, store) = make_store().await;
    let session_id = SessionId::new();
    let mut session = ChatSessionState::new();
    session.set_session_id(session_id.clone());
    session.set_title("original".to_owned());
    let mut entry = ChatEntry::user("original message");
    if let ChatEntryKind::User { attachments, .. } = &mut entry.kind {
        attachments.push(jinn_provider::Attachment::image(
            "image/png".to_owned(),
            TINY_PNG.to_vec(),
        ));
    }
    session.push_entry(entry);
    session.push_token_record(token_record(100, 50));
    store
        .save(&session.capture_snapshot())
        .await
        .expect("baseline save");
    store
        .pool()
        .execute(
            "CREATE TRIGGER reject_token_ledger
             BEFORE INSERT ON token_ledger
             BEGIN SELECT RAISE(ABORT, 'injected ledger failure'); END;",
            vec![],
        )
        .await
        .expect("create failure trigger");
    session.set_title("newer".to_owned());
    session.push_entry(ChatEntry::assistant("new message"));
    session.push_token_record(token_record(200, 75));

    // When a newer complete snapshot is saved and its ledger insert fails.
    let result = store.save(&session.capture_snapshot()).await;

    // Then every durable part remains at the original complete snapshot.
    assert!(result.is_err());
    let loaded = store
        .load_session(&session_id)
        .await
        .expect("load after rollback")
        .expect("stored session");
    assert_eq!(loaded.metadata.title.as_deref(), Some("original"));
    assert_eq!(
        loaded.metadata.session_state,
        jinn_session_store_msg::SessionState::Loaded
    );
    assert_eq!(loaded.entries.len(), 1);
    let ChatEntryKind::User { attachments, .. } = &loaded.entries[0].kind else {
        panic!("original user entry should survive rollback");
    };
    assert_eq!(attachments[0].data(), TINY_PNG);
    assert_eq!(loaded.token_ledger.len(), 1);
    assert_eq!(loaded.token_ledger[0].tokens_sent, 100);
    assert_eq!(loaded.token_ledger[0].tokens_received, 50);
}

#[rstest::rstest]
#[tokio::test]
async fn save_refuses_a_snapshot_repeating_an_entry_id_and_writes_nothing() {
    // Given a store already holding the session's one entry on disk.
    let (_dir, store) = make_store().await;
    let session_id = SessionId::new();
    let session = make_session(&session_id, "once");
    let baseline = session.capture_snapshot();
    store.save(&baseline).await.expect("baseline save");

    // When a snapshot carrying that same entry twice is saved.
    let duplicated = jinn_session_state::SessionSnapshot {
        revision: SessionRevision::new(baseline.revision.get() + 1),
        entries: vec![baseline.entries[0].clone(), baseline.entries[0].clone()],
        ..baseline.clone()
    };
    let result = store.save(&duplicated).await;

    // Then the save is refused, naming both ordinals, and the stored
    // history is unchanged.
    let error = result.expect_err("a repeated entry id must be refused");
    let text = format!("{error:?}");
    assert!(
        text.contains("ordinals 0 and 1"),
        "the refusal must name both ordinals: {text}"
    );
    let loaded = store
        .load_session(&session_id)
        .await
        .expect("load")
        .expect("stored session");
    assert_eq!(loaded.entries.len(), 1);
    assert_eq!(loaded.entries[0].id, baseline.entries[0].id);
}

#[rstest::rstest]
#[tokio::test]
async fn stale_snapshot_does_not_replace_newer_snapshot() {
    // Given two ordered captures from one authoritative session.
    let (_dir, store) = make_store().await;
    let mut session = make_session(&SessionId::new(), "newer");
    let stale = session.capture_snapshot();
    session.set_title("newer".to_owned());
    let newer = session.capture_snapshot();

    // When saving the newer revision and then the stale revision.
    store.save(&newer).await.expect("save newer");
    store.save(&stale).await.expect("skip stale");

    // Then the newer revision remains persisted.
    let loaded = store
        .load_session(session.session_id())
        .await
        .expect("load session")
        .expect("stored session");
    assert_eq!(loaded.metadata.title.as_deref(), Some("newer"));
}

#[rstest::rstest]
#[tokio::test]
async fn load_session_returns_one_complete_durable_snapshot() {
    // Given a session containing metadata, an attachment, history, and token accounting.
    let (_dir, store) = make_store().await;
    let session_id = SessionId::new();
    let mut session = ChatSessionState::new();
    session.set_session_id(session_id.clone());
    session.set_title("complete".to_owned());
    let mut entry = ChatEntry::user("hello");
    if let ChatEntryKind::User { attachments, .. } = &mut entry.kind {
        attachments.push(jinn_provider::Attachment::image(
            "image/png".to_owned(),
            TINY_PNG.to_vec(),
        ));
    }
    session.push_entry(entry);
    session.push_token_record(jinn_token_count_msg::TokenRecord {
        model_used: None,
        timestamp: jiff::Timestamp::now(),
        tokens_sent: 10,
        tokens_received: 20,
        cost: None,
        prompt_tokens: None,
        cached_tokens: None,
    });
    store.save(&session.capture_snapshot()).await.expect("save");

    // When the session is loaded through the store.
    let loaded = store
        .load_session(&session_id)
        .await
        .expect("load")
        .expect("stored session");

    // Then one complete durable snapshot contains all parts from the same read.
    assert_eq!(loaded.metadata.title.as_deref(), Some("complete"));
    assert_eq!(
        loaded.metadata.session_state,
        jinn_session_store_msg::SessionState::Loaded
    );
    assert_eq!(loaded.entries.len(), 1);
    let ChatEntryKind::User { attachments, .. } = &loaded.entries[0].kind else {
        panic!("expected user entry");
    };
    assert_eq!(attachments[0].data(), TINY_PNG);
    assert_eq!(loaded.token_ledger.len(), 1);
    assert_eq!(loaded.token_ledger[0].tokens_sent, 10);
    assert_eq!(loaded.token_ledger[0].tokens_received, 20);
}

#[rstest::rstest]
#[tokio::test]
async fn stale_archive_snapshot_is_rejected() {
    // Given a newer revision already persisted for a session.
    let (_dir, store) = make_store().await;
    let session = make_session(&SessionId::new(), "newer");
    let stale = session.capture_snapshot();
    let newer = session.capture_snapshot();
    store.save(&newer).await.expect("save newer");

    // When an older revision is submitted for archive.
    let result = store.archive_snapshots(&[stale]).await;

    // Then the archive is rejected and the newer durable state remains unchanged.
    assert!(result.is_err());
    let loaded = store
        .load_session(session.session_id())
        .await
        .expect("load")
        .expect("stored session");
    assert_eq!(loaded.metadata.title.as_deref(), Some("newer"));
}

#[rstest::rstest]
#[tokio::test]
async fn a_revision_already_archived_is_refused_a_second_time() {
    // Given a snapshot the store has already archived.
    let (_dir, store) = make_store().await;
    let session = make_session(&SessionId::new(), "archived once");
    let snapshot = session.capture_snapshot();
    store
        .archive_snapshots(std::slice::from_ref(&snapshot))
        .await
        .expect("archive");

    // When the very same revision is archived again.
    let result = store.archive_snapshots(&[snapshot]).await;

    // Then the second archive is refused as stale.
    assert!(result.is_err());
}

#[rstest::rstest]
#[tokio::test]
async fn last_accepted_revision_reports_the_highest_revision_written() {
    // Given a session whose second snapshot was the one accepted.
    let (_dir, store) = make_store().await;
    let session = make_session(&SessionId::new(), "tracked");
    let first = session.capture_snapshot();
    let second = session.capture_snapshot();
    store.save(&first).await.expect("save first");
    store.save(&second).await.expect("save second");

    // When the store is asked what it has taken.
    let floor = store
        .last_accepted_revision(session.session_id())
        .await
        .expect("last accepted revision");

    // Then it reports the second revision, so a reloaded session can resume above it.
    assert_eq!(floor, second.revision);
}

#[rstest::rstest]
#[tokio::test]
async fn last_accepted_revision_is_zero_for_a_session_never_written() {
    // Given a store that has never seen this session.
    let (_dir, store) = make_store().await;

    // When the store is asked what it has taken.
    let floor = store
        .last_accepted_revision(&SessionId::new())
        .await
        .expect("last accepted revision");

    // Then the floor is zero, which every fresh session already starts above.
    assert_eq!(floor.get(), 0);
}

#[rstest::rstest]
#[tokio::test]
async fn load_session_returns_none_for_unknown_id() {
    // Given an empty store.
    let (_dir, store) = make_store().await;

    // When loading a nonexistent session.
    let result = store
        .load_session(&SessionId::new())
        .await
        .expect("load_session");

    // Then None is returned.
    assert!(result.is_none());
}

#[rstest::rstest]
#[tokio::test]
async fn load_summaries_returns_empty_when_no_sessions() {
    // Given a fresh store.
    let (_dir, store) = make_store().await;

    // When loading summaries.
    let summaries = store.load_summaries().await.expect("load_summaries");

    // Then an empty vec is returned.
    assert!(summaries.is_empty());
}

#[rstest::rstest]
#[tokio::test]
async fn save_creates_directory() {
    // Given a SqliteSessionStore pointed at a non-existent directory.
    let dir = jinn_testutil::tempdir();
    let nested = dir
        .path
        .join_all(["does", "not", "exist"])
        .expect("temp root joins bare names");
    let store = SqliteSessionStore::new_in(&nested).await.expect("store");
    let session = make_session(&SessionId::new(), "Mkdir Test");

    // When saving.
    store.save(&session.capture_snapshot()).await.expect("save");

    // Then the directory is created.
    assert!(nested.exists());
}

#[rstest::rstest]
#[tokio::test]
async fn delete_removes_session() {
    // Given a store with a saved session.
    let (_dir, store) = make_store().await;
    let session_id = SessionId::new();
    store
        .save(&make_session(&session_id, "To Delete").capture_snapshot())
        .await
        .expect("save");

    // When deleting.
    store.delete(&session_id).await.expect("delete");

    // Then the session is gone.
    let result = store.load_session(&session_id).await.expect("load_session");
    assert!(result.is_none());

    // And summaries are empty.
    let summaries = store.load_summaries().await.expect("load_summaries");
    assert!(summaries.is_empty());
}

#[rstest::rstest]
#[tokio::test]
async fn delete_is_noop_for_unknown_id() {
    // Given a store.
    let (_dir, store) = make_store().await;

    // When deleting a nonexistent session.
    store.delete(&SessionId::new()).await.expect("delete");

    // Then no error occurs.
}

#[rstest::rstest]
#[tokio::test]
async fn bulk_delete_removes_every_member() {
    // Given a store with three saved sessions.
    let (_dir, store) = make_store().await;
    let ids: Vec<SessionId> = std::iter::repeat_with(SessionId::new).take(3).collect();
    for (i, id) in ids.iter().enumerate() {
        store
            .save(&make_session(id, &format!("s{i}")).capture_snapshot())
            .await
            .expect("save");
    }

    // When bulk-deleting all three.
    store.delete_many(&ids).await.expect("delete_many");

    // Then none of them loads, and summaries are empty.
    for id in &ids {
        let loaded = store.load_session(id).await.expect("load_session");
        assert!(loaded.is_none(), "{id} must be gone after the bulk delete");
    }
    let summaries = store.load_summaries().await.expect("load_summaries");
    assert!(summaries.is_empty(), "no sessions may remain");
}

#[rstest::rstest]
#[tokio::test]
async fn bulk_delete_is_noop_for_unknown_ids() {
    // Given a store with one saved session.
    let (_dir, store) = make_store().await;
    let kept = SessionId::new();
    store
        .save(&make_session(&kept, "kept").capture_snapshot())
        .await
        .expect("save");

    // When bulk-deleting only unknown ids.
    store
        .delete_many(&[SessionId::new(), SessionId::new()])
        .await
        .expect("delete_many");

    // Then no error occurs and the saved session survives.
    let loaded = store.load_session(&kept).await.expect("load_session");
    assert!(loaded.is_some(), "the kept session must survive");
}

#[rstest::rstest]
#[tokio::test]
async fn bulk_delete_reaps_only_unclaimed_entries() {
    // Given two sessions where the first was forked into the second, so the
    // shared entry is claimed by both junction rows, plus an entry unique to
    // the doomed session.
    let (_dir, store) = make_store().await;
    let doomed = SessionId::new();
    store
        .save(&make_session(&doomed, "doomed").capture_snapshot())
        .await
        .expect("save doomed");
    let fork = store
        .fork(&doomed, 1)
        .await
        .expect("fork makes a child sharing the first entry");
    // A second entry, unique to the doomed session.
    {
        let snapshot = store
            .load_session(&doomed)
            .await
            .expect("load doomed")
            .expect("doomed exists");
        let mut live = snapshot.restore_live();
        live.push_entry(ChatEntry::user("doomed-only"));
        store.save(&live.capture_snapshot()).await.expect("save");
    }

    // When bulk-deleting the doomed session (fork survives).
    store
        .delete_many(std::slice::from_ref(&doomed))
        .await
        .expect("delete_many");

    // Then the fork still loads with its shared entry intact.
    let forked = store
        .load_session(&fork)
        .await
        .expect("load fork")
        .expect("fork survives");
    let texts: Vec<String> = forked.history().iter().map(|e| e.text().clone()).collect();
    assert!(
        texts.contains(&"hello".to_owned()),
        "the shared entry must survive the prune; got {texts:?}"
    );

    // And the entry unique to the deleted session is gone — the fork's
    // transcript holds only the shared prefix, not the pruned session's
    // later entry.
    assert!(
        !texts.contains(&"doomed-only".to_owned()),
        "the doomed session's unique entry must be reaped; got {texts:?}"
    );
}

#[rstest::rstest]
#[tokio::test]
async fn bulk_delete_allows_empty_batch() {
    // Given a store.
    let (_dir, store) = make_store().await;

    // When bulk-deleting an empty id list.
    store.delete_many(&[]).await.expect("delete_many");

    // Then no error occurs.
}

#[rstest::rstest]
#[tokio::test]
async fn fork_creates_new_session_with_entries_up_to_ordinal() {
    // Given a store with a session that has 3 entries.
    let (_dir, store) = make_store().await;
    let source_id = SessionId::new();
    let mut source = ChatSessionState::new();
    source.set_session_id(source_id.clone());
    source.set_title("Original".to_owned());
    source.push_entry(ChatEntry::user("first"));
    source.push_entry(ChatEntry::assistant("second"));
    source.push_entry(ChatEntry::user("third"));
    store
        .save(&source.capture_snapshot())
        .await
        .expect("save source");

    // When forking at ordinal 1 (includes entries 0 and 1).
    let forked_id = store.fork(&source_id, 1).await.expect("fork");

    // Then the forked session has 2 entries.
    let forked = store
        .load_session(&forked_id)
        .await
        .expect("load forked")
        .expect("should exist");
    assert_eq!(forked.history().len(), 2);

    // And the entries match the first two of the source.
    match &forked.history()[0].kind {
        ChatEntryKind::User { display, .. } => assert_eq!(display, "first"),
        other => panic!("expected User, got {other:?}"),
    }
    match &forked.history()[1].kind {
        ChatEntryKind::Assistant(t) => assert_eq!(t, "second"),
        other => panic!("expected Assistant, got {other:?}"),
    }

    // And the forked session has the source as parent.
    assert_eq!(forked.parent_session(), &Some(source_id.clone()));
}

/// Regression pin for the fork-inclusion contract: `ordinal <= at_ordinal`
/// is inclusive, so forking at the newest entry's ordinal includes that
/// entry. (The "fork truncates to the last user message" report was a
/// stale-snapshot problem upstream of the store, not an exclusive bound
/// here — this test fails if the bound ever becomes exclusive.)
#[rstest::rstest]
#[tokio::test]
async fn fork_at_the_newest_entry_ordinal_includes_that_entry() {
    // Given a store with a session whose newest entry is an assistant reply.
    let (_dir, store) = make_store().await;
    let source_id = SessionId::new();
    let mut source = ChatSessionState::new();
    source.set_session_id(source_id.clone());
    source.set_title("Stale-source regression".to_owned());
    source.push_entry(ChatEntry::user("question"));
    source.push_entry(ChatEntry::assistant("fresh answer"));
    store
        .save(&source.capture_snapshot())
        .await
        .expect("save source");

    // When forking at the newest entry's ordinal (1).
    let forked_id = store.fork(&source_id, 1).await.expect("fork");

    // Then the fork includes the entry it was forked from.
    let forked = store
        .load_session(&forked_id)
        .await
        .expect("load forked")
        .expect("should exist");
    assert_eq!(
        forked.history().len(),
        2,
        "fork at ordinal 1 must include both entries (inclusive bound)"
    );
    match &forked.history()[1].kind {
        ChatEntryKind::Assistant(t) => assert_eq!(t, "fresh answer"),
        other => panic!("expected Assistant, got {other:?}"),
    }
}

#[rstest::rstest]
#[tokio::test]
async fn fork_does_not_modify_source() {
    // Given a store with a session that has 3 entries.
    let (_dir, store) = make_store().await;
    let source_id = SessionId::new();
    let mut source = ChatSessionState::new();
    source.set_session_id(source_id.clone());
    source.set_title("Original".to_owned());
    source.push_entry(ChatEntry::user("a"));
    source.push_entry(ChatEntry::assistant("b"));
    source.push_entry(ChatEntry::user("c"));
    store
        .save(&source.capture_snapshot())
        .await
        .expect("save source");

    // When forking at ordinal 1.
    store.fork(&source_id, 1).await.expect("fork");

    // Then the source session is unchanged.
    let reloaded = store
        .load_session(&source_id)
        .await
        .expect("load source")
        .expect("should exist");
    assert_eq!(reloaded.history().len(), 3);
    assert_eq!(reloaded.title(), Some("Original"));
}

#[rstest::rstest]
#[tokio::test]
async fn fork_shares_entry_data_not_junction_rows() {
    // Given a store with a saved session.
    let (_dir, store) = make_store().await;
    let source_id = SessionId::new();
    let mut source = ChatSessionState::new();
    source.set_session_id(source_id.clone());
    source.set_title("Source".to_owned());
    source.push_entry(ChatEntry::user("shared entry"));
    store
        .save(&source.capture_snapshot())
        .await
        .expect("save source");

    // When forking at ordinal 0.
    let forked_id = store.fork(&source_id, 0).await.expect("fork");

    // Then both sessions reference the same entry (same entry_id).
    let source = store
        .load_session(&source_id)
        .await
        .expect("load source")
        .expect("should exist");
    let forked = store
        .load_session(&forked_id)
        .await
        .expect("load forked")
        .expect("should exist");

    assert_eq!(source.history()[0].id, forked.history()[0].id);
}

#[rstest::rstest]
#[tokio::test]
async fn fork_returns_error_for_unknown_source() {
    // Given a store.
    let (_dir, store) = make_store().await;

    // When forking from a nonexistent source.
    let result = store.fork(&SessionId::new(), 0).await;

    // Then an error is returned.
    assert!(result.is_err());
}

#[rstest::rstest]
#[tokio::test]
async fn all_entry_kinds_round_trip() {
    // Given a session with every entry kind.
    let (_dir, store) = make_store().await;
    let session_id = SessionId::new();
    let mut session = ChatSessionState::new();
    session.set_session_id(session_id.clone());
    session.set_title("All Kinds".to_owned());

    session.push_entry(ChatEntry::user("user msg"));
    session.push_entry(ChatEntry::system("system msg"));
    session.push_entry(ChatEntry::error("error msg"));
    session.push_entry(ChatEntry::assistant("assistant msg"));
    session.push_entry(ChatEntry::actor("bash", "actor msg"));
    session.push_entry(ChatEntry::thinking("thinking text"));
    session.push_entry(ChatEntry::tool_call("call_1", "bash", "{\"cmd\": true}"));
    session.push_entry(ChatEntry::tool_result(
        "call_1",
        "bash",
        "ok",
        ToolResultStatus::Success,
    ));

    // When saving and loading.
    store.save(&session.capture_snapshot()).await.expect("save");
    let loaded = store
        .load_session(&session_id)
        .await
        .expect("load")
        .expect("should exist");

    // Then all entry kinds are preserved.
    assert_eq!(loaded.history().len(), 8);
    assert!(
        matches!(&loaded.history()[0].kind, ChatEntryKind::User { display, .. } if display == "user msg")
    );
    assert!(matches!(&loaded.history()[1].kind, ChatEntryKind::System(t) if t == "system msg"));
    assert!(matches!(&loaded.history()[2].kind, ChatEntryKind::Error(t) if t == "error msg"));
    assert!(
        matches!(&loaded.history()[3].kind, ChatEntryKind::Assistant(t) if t == "assistant msg")
    );
    assert!(
        matches!(&loaded.history()[4].kind, ChatEntryKind::Actor { source, text } if source == "bash" && text == "actor msg")
    );
    assert!(
        matches!(&loaded.history()[5].kind, ChatEntryKind::Thinking(t) if t == "thinking text")
    );
    assert!(
        matches!(&loaded.history()[6].kind, ChatEntryKind::ToolCall { id, name, arguments, .. } if id.as_str() == "call_1" && name == "bash" && arguments == "{\"cmd\": true}")
    );
    assert!(
        matches!(&loaded.history()[7].kind, ChatEntryKind::ToolResult { id, name, content, status, .. } if id.as_str() == "call_1" && name == "bash" && content == "ok" && *status == ToolResultStatus::Success)
    );
}

#[rstest::rstest]
#[tokio::test]
async fn pin_position_round_trips() {
    // Given a session with pinned entries.
    let (_dir, store) = make_store().await;
    let session_id = SessionId::new();
    let mut session = ChatSessionState::new();
    session.set_session_id(session_id.clone());
    session.set_title("Pins".to_owned());

    session.push_entry(ChatEntry::user("pinned top").with_pin(jinn_core_types::PinPosition::Top));
    session.push_entry(
        ChatEntry::assistant("pinned bottom").with_pin(jinn_core_types::PinPosition::Bottom),
    );
    session.push_entry(
        ChatEntry::user("pinned relative").with_pin(jinn_core_types::PinPosition::Relative),
    );
    session.push_entry(ChatEntry::user("unpinned"));

    // When saving and loading.
    store.save(&session.capture_snapshot()).await.expect("save");
    let loaded = store
        .load_session(&session_id)
        .await
        .expect("load")
        .expect("should exist");

    // Then pin positions are preserved.
    assert_eq!(
        loaded.history()[0].pin_position,
        Some(jinn_core_types::PinPosition::Top)
    );
    assert_eq!(
        loaded.history()[1].pin_position,
        Some(jinn_core_types::PinPosition::Bottom)
    );
    assert_eq!(
        loaded.history()[2].pin_position,
        Some(jinn_core_types::PinPosition::Relative)
    );
    assert_eq!(loaded.history()[3].pin_position, None);
}

#[rstest::rstest]
#[tokio::test]
async fn token_ledger_round_trips() {
    // Given a session with token records.
    let (_dir, store) = make_store().await;
    let session_id = SessionId::new();
    let mut session = ChatSessionState::new();
    session.set_session_id(session_id.clone());
    session.set_title("Tokens".to_owned());
    session.push_entry(ChatEntry::user("hello"));
    session.push_token_record(jinn_token_count_msg::TokenRecord {
        model_used: None,
        timestamp: jiff::Timestamp::now(),
        tokens_sent: 100,
        tokens_received: 50,
        cost: None,
        prompt_tokens: None,
        cached_tokens: None,
    });

    // When saving and loading.
    store.save(&session.capture_snapshot()).await.expect("save");
    let loaded = store
        .load_session(&session_id)
        .await
        .expect("load")
        .expect("should exist");

    // Then the token ledger is preserved.
    assert_eq!(loaded.token_ledger().len(), 1);
    assert_eq!(loaded.token_ledger()[0].tokens_sent, 100);
    assert_eq!(loaded.token_ledger()[0].tokens_received, 50);
}

#[rstest::rstest]
#[tokio::test]
async fn token_ledger_round_trips_prompt_and_cached_tokens() {
    // Given a session with token records carrying provider-reported prompt
    // and cached token counts, plus one record with both as None.
    use jinn_token_count_msg::TokenRecord;
    let (_dir, store) = make_store().await;
    let session_id = SessionId::new();
    let mut session = ChatSessionState::new();
    session.set_session_id(session_id.clone());
    session.set_title("Cache tokens".to_owned());
    session.push_entry(ChatEntry::user("hello"));
    session.push_token_record(TokenRecord {
        model_used: Some("openrouter/auto".to_owned()),
        timestamp: jiff::Timestamp::now(),
        tokens_sent: 1000,
        tokens_received: 50,
        cost: Some(0.01),
        prompt_tokens: Some(1000),
        cached_tokens: Some(400),
    });
    session.push_token_record(TokenRecord {
        model_used: None,
        timestamp: jiff::Timestamp::now(),
        tokens_sent: 200,
        tokens_received: 0,
        cost: None,
        prompt_tokens: None,
        cached_tokens: None,
    });

    // When saving and loading.
    store.save(&session.capture_snapshot()).await.expect("save");
    let loaded = store
        .load_session(&session_id)
        .await
        .expect("load")
        .expect("should exist");

    // Then the provider-reported counts round-trip exactly.
    let ledger = loaded.token_ledger();
    assert_eq!(ledger.len(), 2);
    assert_eq!(ledger[0].prompt_tokens, Some(1000));
    assert_eq!(ledger[0].cached_tokens, Some(400));
    // And None round-trips as None.
    assert_eq!(ledger[1].prompt_tokens, None);
    assert_eq!(ledger[1].cached_tokens, None);
}

/// A store holding a source session and a fork of it, which share entries.
async fn store_with_fork() -> (
    jinn_testutil::JinnTempDir,
    SqliteSessionStore,
    SessionId,
    SessionId,
) {
    let (dir, store) = make_store().await;
    let source_id = SessionId::new();
    let mut source = ChatSessionState::new();
    source.set_session_id(source_id.clone());
    source.set_title("Source".to_owned());
    source.push_entry(ChatEntry::user("shared"));
    store
        .save(&source.capture_snapshot())
        .await
        .expect("save source");
    let forked_id = store.fork(&source_id, 0).await.expect("fork");
    (dir, store, source_id, forked_id)
}

#[rstest::rstest]
#[tokio::test]
async fn deleting_a_fork_leaves_the_source_entries_intact() {
    // Given two sessions sharing entries via fork.
    let (_dir, store, source_id, forked_id) = store_with_fork().await;

    // When deleting the forked session.
    store.delete(&forked_id).await.expect("delete forked");

    // Then the source session still has its entry.
    let source = store
        .load_session(&source_id)
        .await
        .expect("load source")
        .expect("should exist");
    assert_eq!(source.history().len(), 1);
}

#[rstest::rstest]
#[tokio::test]
async fn deleting_both_sessions_cleans_up_orphaned_entries() {
    // Given two sessions sharing entries via fork, the fork already deleted.
    let (_dir, store, source_id, forked_id) = store_with_fork().await;
    store.delete(&forked_id).await.expect("delete forked");

    // When deleting the source too.
    store.delete(&source_id).await.expect("delete source");

    // Then the entry is fully cleaned up (verified by saving the same
    // entry ID again - should work since it was deleted).
    let summaries = store.load_summaries().await.expect("load_summaries");
    assert!(summaries.is_empty());
}

#[rstest::rstest]
#[tokio::test]
async fn cwd_round_trips_through_save_and_load() {
    // Given a store with a session that has a custom cwd.
    let (dir, store) = make_store().await;
    let session_id = SessionId::new();
    let mut session = ChatSessionState::new();
    session.set_session_id(session_id.clone());
    session.set_title("CWD Test".to_owned());
    session.push_entry(ChatEntry::user("hello"));
    let expected = dir
        .path
        .join("my-project")
        .expect("temp root joins a bare name");
    session.set_cwd(expected.clone());

    // When saving and loading.
    store.save(&session.capture_snapshot()).await.expect("save");
    let loaded = store
        .load_session(&session_id)
        .await
        .expect("load")
        .expect("should exist");

    // Then the cwd is preserved.
    assert_eq!(loaded.cwd(), &expected);
}

#[rstest::rstest]
#[tokio::test]
async fn fork_inherits_cwd_from_source() {
    // Given a store with a session that has a custom cwd.
    let (dir, store) = make_store().await;
    let source_id = SessionId::new();
    let mut source = ChatSessionState::new();
    source.set_session_id(source_id.clone());
    source.set_title("Original".to_owned());
    source.push_entry(ChatEntry::user("hello"));
    let expected = dir
        .path
        .join("user/project")
        .expect("temp root joins a bare name");
    source.set_cwd(expected.clone());
    store
        .save(&source.capture_snapshot())
        .await
        .expect("save source");

    // When forking.
    let forked_id = store.fork(&source_id, 0).await.expect("fork");

    // Then the forked session inherits the source cwd.
    let forked = store
        .load_session(&forked_id)
        .await
        .expect("load forked")
        .expect("should exist");
    assert_eq!(forked.cwd(), &expected);
}

#[rstest::rstest]
#[tokio::test]
async fn fork_strips_suppressed_task_tool() {
    // Given a store with a source session whose disabled tools include task.
    let (_dir, store) = make_store().await;
    let source_id = SessionId::new();
    let mut source = ChatSessionState::new();
    source.set_session_id(source_id.clone());
    source.set_title("Subagent".to_owned());
    source.push_entry(ChatEntry::user("hello"));
    source.set_tool_filter(Some(jinn_core_types::NameFilter::deny([
        jinn_tools_msg::SPAWN_SUBAGENT_TOOL_NAME.to_owned(),
    ])));
    store
        .save(&source.capture_snapshot())
        .await
        .expect("save source");

    // When forking.
    let forked_id = store.fork(&source_id, 0).await.expect("fork");

    // Then the forked session has the spawn_subagent tool enabled again.
    let forked = store
        .load_session(&forked_id)
        .await
        .expect("load forked")
        .expect("should exist");
    assert!(
        forked
            .profile()
            .tool_filter
            .as_ref()
            .is_none_or(|filter| filter.permits(jinn_tools_msg::SPAWN_SUBAGENT_TOOL_NAME)),
        "a fork must not inherit the task suppression stamp, got: {:?}",
        forked.profile().tool_filter
    );
}

#[rstest::rstest]
#[tokio::test]
async fn fork_preserves_other_filtered_tools() {
    // Given a store with a source session disabling write (not task).
    let (_dir, store) = make_store().await;
    let source_id = SessionId::new();
    let mut source = ChatSessionState::new();
    source.set_session_id(source_id.clone());
    source.set_title("Manual disable".to_owned());
    source.push_entry(ChatEntry::user("hello"));
    source.set_tool_filter(Some(jinn_core_types::NameFilter::deny(
        ["write".to_owned()],
    )));
    store
        .save(&source.capture_snapshot())
        .await
        .expect("save source");

    // When forking.
    let forked_id = store.fork(&source_id, 0).await.expect("fork");

    // Then the forked session still withholds write — the strip is targeted
    // at task, not a wipe of the filter.
    let forked = store
        .load_session(&forked_id)
        .await
        .expect("load forked")
        .expect("should exist");
    assert!(
        !forked
            .profile()
            .tool_filter
            .as_ref()
            .is_none_or(|filter| filter.permits("write")),
        "fork must preserve the other filtered tools, got: {:?}",
        forked.profile().tool_filter
    );
    // And it does not gain a task entry of its own.
    assert!(
        forked
            .profile()
            .tool_filter
            .as_ref()
            .is_none_or(|filter| filter.permits(jinn_tools_msg::SPAWN_SUBAGENT_TOOL_NAME)),
        "fork must not gain a task disable, got: {:?}",
        forked.profile().tool_filter
    );
}

#[rstest::rstest]
#[tokio::test]
async fn project_round_trips_through_save_and_load() {
    // Given a store with a session that has a project stamp.
    let (dir, store) = make_store().await;
    let session_id = SessionId::new();
    let mut session = ChatSessionState::new();
    session.set_session_id(session_id.clone());
    session.set_title("Project Test".to_owned());
    session.push_entry(ChatEntry::user("hello"));
    let expected = dir
        .path
        .join("user/projects/jinn")
        .expect("temp root joins a bare name");
    session.set_project(Some(expected.clone()));

    // When saving and loading.
    store.save(&session.capture_snapshot()).await.expect("save");
    let loaded = store
        .load_session(&session_id)
        .await
        .expect("load")
        .expect("should exist");

    // Then the project is preserved.
    assert_eq!(loaded.project(), Some(&expected));
}

#[rstest::rstest]
#[tokio::test]
async fn project_defaults_to_none_for_legacy_rows() {
    // Given a store with a session saved with no project (the pre-project
    // creation shape).
    let (_dir, store) = make_store().await;
    let session_id = SessionId::new();
    let session = make_session(&session_id, "Legacy Session");

    // When saving and loading.
    store.save(&session.capture_snapshot()).await.expect("save");
    let loaded = store
        .load_session(&session_id)
        .await
        .expect("load")
        .expect("should exist");

    // Then the project defaults to None (blank column).
    assert_eq!(loaded.project(), None);
}

#[rstest::rstest]
#[tokio::test]
async fn fork_inherits_project_from_source() {
    // Given a store with a session that has a project stamp.
    let (dir, store) = make_store().await;
    let source_id = SessionId::new();
    let mut source = ChatSessionState::new();
    source.set_session_id(source_id.clone());
    source.set_title("Original".to_owned());
    source.push_entry(ChatEntry::user("hello"));
    let expected = dir
        .path
        .join("user/projects/jinn")
        .expect("temp root joins a bare name");
    source.set_project(Some(expected.clone()));
    store
        .save(&source.capture_snapshot())
        .await
        .expect("save source");

    // When forking.
    let forked_id = store.fork(&source_id, 0).await.expect("fork");

    // Then the forked session inherits the source project.
    let forked = store
        .load_session(&forked_id)
        .await
        .expect("load forked")
        .expect("should exist");
    assert_eq!(forked.project(), Some(&expected));
}

#[rstest::rstest]
#[tokio::test]
async fn set_cwd_does_not_alter_project() {
    // Given a session with a project stamp.
    let dir = jinn_testutil::tempdir();
    let project = dir
        .path
        .join("user/projects/jinn")
        .expect("temp root joins a bare name");
    let mut session = ChatSessionState::new();
    session.set_project(Some(project.clone()));

    // When changing the session's cwd.
    let elsewhere = dir
        .path
        .join("somewhere/else/entirely")
        .expect("temp root joins a bare name");
    session.set_cwd(elsewhere);

    // Then the project stamp is unchanged.
    assert_eq!(session.project(), Some(&project));
}

#[rstest::rstest]
#[tokio::test]
async fn summary_from_store_carries_project() {
    // Given a store with a session that has a project stamp.
    let (dir, store) = make_store().await;
    let session_id = SessionId::new();
    let mut session = ChatSessionState::new();
    session.set_session_id(session_id.clone());
    session.set_title("Summary Project".to_owned());
    session.push_entry(ChatEntry::user("hello"));
    let project = dir
        .path
        .join("user/projects/jinn")
        .expect("temp root joins a bare name");
    session.set_project(Some(project.clone()));
    store.save(&session.capture_snapshot()).await.expect("save");

    // When loading summaries.
    let summaries = store.load_summaries().await.expect("load_summaries");

    // Then the summary carries the project from the metadata blob.
    assert_eq!(summaries.len(), 1);
    assert_eq!(summaries[0].project, Some(project));
}

#[rstest::rstest]
#[tokio::test]
async fn save_updates_cwd_on_existing_session() {
    // Given a store with a saved session.
    let (_dir, store) = make_store().await;
    let session_id = SessionId::new();
    let mut session = ChatSessionState::new();
    session.set_session_id(session_id.clone());
    session.set_title("CWD Update".to_owned());
    session.push_entry(ChatEntry::user("hello"));
    session.set_cwd(
        jinn_testutil::volume_root()
            .join_all(["old", "path"])
            .expect("bare-name join keeps the root absolute"),
    );
    store
        .save(&session.capture_snapshot())
        .await
        .expect("save v1");

    // When saving with an updated cwd.
    let new_cwd = jinn_testutil::volume_root()
        .join_all(["new", "path"])
        .expect("bare-name join keeps the root absolute");
    session.set_cwd(new_cwd.clone());
    store
        .save(&session.capture_snapshot())
        .await
        .expect("save v2");

    // Then the loaded session has the new cwd.
    let loaded = store
        .load_session(&session_id)
        .await
        .expect("load")
        .expect("should exist");
    assert_eq!(loaded.cwd(), &new_cwd);
}

#[rstest::rstest]
#[tokio::test]
async fn ignored_field_round_trips() {
    // Given a session with ignored entries.
    let (_dir, store) = make_store().await;
    let session_id = SessionId::new();
    let mut session = ChatSessionState::new();
    session.set_session_id(session_id.clone());
    session.set_title("Ignored".to_owned());

    session.push_entry(ChatEntry::user("normal"));
    session.push_entry(ChatEntry::assistant("response"));
    session.push_entry(ChatEntry::user("ignored message"));
    session.push_entry(ChatEntry::assistant("ignored response"));

    // When marking entries 2,3 as ignored.
    session.mark_entries_ignored(&[2, 3]);

    store.save(&session.capture_snapshot()).await.expect("save");
    let loaded = store
        .load_session(&session_id)
        .await
        .expect("load")
        .expect("should exist");

    // Then ignored flags are preserved after round-trip.
    assert!(
        !loaded.history()[0].ignored(),
        "entry 0 should not be ignored"
    );
    assert!(
        !loaded.history()[1].ignored(),
        "entry 1 should not be ignored"
    );
    assert!(loaded.history()[2].ignored(), "entry 2 should be ignored");
    assert!(loaded.history()[3].ignored(), "entry 3 should be ignored");
}

#[rstest::rstest]
#[tokio::test]
async fn lifecycle_metadata_round_trips() {
    // Given a store with a session that has lifecycle metadata.
    let (_dir, store) = make_store().await;
    let session_id = SessionId::new();
    let mut session = make_session(&session_id, "Lifecycle Session");
    session.set_lifecycle_name(Some("fossil branch".to_owned()));
    session.set_lifecycle_args(jinn_session_state::fields::LifecycleArgs::from_pairs([
        ("$1", "my-branch"),
        ("$2", "--private"),
    ]));

    // When saving and loading.
    store.save(&session.capture_snapshot()).await.expect("save");
    let loaded = store
        .load_session(&session_id)
        .await
        .expect("load")
        .expect("should exist");

    // Then lifecycle metadata is preserved.
    assert_eq!(loaded.lifecycle_name(), Some("fossil branch"));
    assert_eq!(
        loaded.lifecycle_args().as_pairs(),
        &[
            ("$1".to_owned(), "my-branch".to_owned()),
            ("$2".to_owned(), "--private".to_owned()),
        ]
    );
}

#[rstest::rstest]
#[tokio::test]
async fn session_without_lifecycle_loads_as_none() {
    // Given a store with a session that has no lifecycle metadata.
    let (_dir, store) = make_store().await;
    let session_id = SessionId::new();
    let session = make_session(&session_id, "Plain Session");

    // When saving and loading.
    store.save(&session.capture_snapshot()).await.expect("save");
    let loaded = store
        .load_session(&session_id)
        .await
        .expect("load")
        .expect("should exist");

    // Then lifecycle fields are None/empty.
    assert_eq!(loaded.lifecycle_name(), None);
    assert!(loaded.lifecycle_args().is_empty());
}

#[rstest::rstest]
#[tokio::test]
async fn fork_inherits_lifecycle_metadata() {
    // Given a store with a session that has lifecycle metadata.
    let (_dir, store) = make_store().await;
    let source_id = SessionId::new();
    let mut source = ChatSessionState::new();
    source.set_session_id(source_id.clone());
    source.set_title("Source".to_owned());
    source.push_entry(ChatEntry::user("hello"));
    source.set_lifecycle_name(Some("fossil branch".to_owned()));
    source.set_lifecycle_args(jinn_session_state::fields::LifecycleArgs::from_pairs([(
        "$1", "dev",
    )]));
    store
        .save(&source.capture_snapshot())
        .await
        .expect("save source");

    // When forking.
    let forked_id = store.fork(&source_id, 0).await.expect("fork");
    let forked = store
        .load_session(&forked_id)
        .await
        .expect("load forked")
        .expect("should exist");

    // Then the forked session inherits lifecycle metadata.
    assert_eq!(forked.lifecycle_name(), Some("fossil branch"));
    assert_eq!(
        forked.lifecycle_args().as_pairs(),
        &[("$1".to_owned(), "dev".to_owned())]
    );
}

#[rstest::rstest]
#[tokio::test]
async fn lifecycle_script_state_setup_ran_round_trips() {
    // Given a session with SetupRan.
    let (_dir, store) = make_store().await;
    let session_id = SessionId::new();
    let mut session = ChatSessionState::new();
    session.set_session_id(session_id.clone());
    session.set_title("Lifecycle State".to_owned());
    session.push_entry(ChatEntry::user("hello"));
    session.advance_lifecycle_after_setup();

    // When saving and loading.
    store.save(&session.capture_snapshot()).await.expect("save");
    let loaded = store
        .load_session(&session_id)
        .await
        .expect("load")
        .expect("should exist");

    // Then lifecycle_script_state is SetupRan.
    assert_eq!(
        loaded.lifecycle_script_state(),
        jinn_session_lifecycle_msg::LifecycleScriptState::SetupRan
    );
}

#[rstest::rstest]
#[tokio::test]
async fn lifecycle_source_round_trips() {
    // Given a session stamped with a workflow-local lifecycle source.
    let (_dir, store) = make_store().await;
    let session_id = SessionId::new();
    let mut session = ChatSessionState::new();
    session.set_session_id(session_id.clone());
    session.set_title("Sourced".to_owned());
    session.push_entry(ChatEntry::user("hello"));
    session.set_lifecycle_name(Some("stage".to_owned()));
    session.set_lifecycle_source(Some("workflows/autocoder/lifecycle.toml".to_owned()));

    // When saving and loading.
    store.save(&session.capture_snapshot()).await.expect("save");
    let loaded = store
        .load_session(&session_id)
        .await
        .expect("load")
        .expect("should exist");

    // Then the source survives, so teardown after a restart re-reads the
    // workflow's own file.
    assert_eq!(
        loaded.lifecycle_source(),
        Some("workflows/autocoder/lifecycle.toml")
    );
    assert_eq!(loaded.lifecycle_name(), Some("stage"));
}
#[rstest::rstest]
#[tokio::test]
async fn sessions_without_a_lifecycle_source_persist_without_the_key() {
    // Given a plain session (jinn.toml lifecycle or none).
    let (_dir, store) = make_store().await;
    let session_id = SessionId::new();
    let mut session = ChatSessionState::new();
    session.set_session_id(session_id.clone());
    session.set_title("Plain".to_owned());
    session.push_entry(ChatEntry::user("hello"));

    // When saving and reading the persisted metadata blob back.
    store.save(&session.capture_snapshot()).await.expect("save");
    let raw = raw_metadata_blob(&store, &session_id).await;

    // Then the blob omits the key entirely — byte-identical to a blob
    // written before the marker existed.
    assert!(!raw.contains("lifecycle_source"), "{raw}");
}

/// Reads one session's raw metadata blob out of the store's table.
async fn raw_metadata_blob(
    store: &crate::sqlite::SqliteSessionStore,
    session_id: &SessionId,
) -> String {
    let id = session_id.to_string();
    store
        .pool()
        .with_conn(move |conn| {
            let blob: Option<String> = conn
                .query_row(
                    "SELECT metadata FROM sessions WHERE id = ?1",
                    rusqlite::params![id],
                    |row| row.get(0),
                )
                .map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))?;
            Ok(blob.unwrap_or_default())
        })
        .await
        .expect("query blob")
}

#[rstest::rstest]
#[tokio::test]
async fn lifecycle_script_state_nothing_ran_round_trips() {
    // Given a session with NothingRan (default).
    let (_dir, store) = make_store().await;
    let session_id = SessionId::new();
    let session = make_session(&session_id, "Default State");

    // When saving and loading.
    store.save(&session.capture_snapshot()).await.expect("save");
    let loaded = store
        .load_session(&session_id)
        .await
        .expect("load")
        .expect("should exist");

    // Then lifecycle_script_state is NothingRan.
    assert_eq!(
        loaded.lifecycle_script_state(),
        jinn_session_lifecycle_msg::LifecycleScriptState::NothingRan
    );
}

#[rstest::rstest]
#[tokio::test]
async fn fork_inherits_lifecycle_script_state() {
    // Given a store with a session that has SetupRan.
    let (_dir, store) = make_store().await;
    let source_id = SessionId::new();
    let mut source = ChatSessionState::new();
    source.set_session_id(source_id.clone());
    source.set_title("Source".to_owned());
    source.push_entry(ChatEntry::user("hello"));
    source.advance_lifecycle_after_setup();
    store
        .save(&source.capture_snapshot())
        .await
        .expect("save source");

    // When forking.
    let forked_id = store.fork(&source_id, 0).await.expect("fork");
    let forked = store
        .load_session(&forked_id)
        .await
        .expect("load forked")
        .expect("should exist");

    // Then the forked session inherits SetupRan.
    assert_eq!(
        forked.lifecycle_script_state(),
        jinn_session_lifecycle_msg::LifecycleScriptState::SetupRan
    );
}

#[rstest::rstest]
#[tokio::test]
async fn non_persistent_session_is_not_written() {
    // Given a transient (persist=false) session.
    let (_dir, store) = make_store().await;
    let session_id = SessionId::new();
    let mut session = ChatSessionState::new();
    session.set_session_id(session_id.clone());
    session.set_title("Transient".to_owned());
    session.push_entry(ChatEntry::user("hello"));
    session.set_persist(false);

    // When saving.
    store
        .save(&session.capture_snapshot())
        .await
        .expect("save should be a no-op, not an error");

    // Then no row exists for this session.
    let loaded = store.load_session(&session_id).await.expect("load query");
    assert!(
        loaded.is_none(),
        "persist=false session must not be written"
    );
}

#[rstest::rstest]
#[tokio::test]
async fn persistent_session_is_written() {
    // Given a persistent (persist=true) session.
    let (_dir, store) = make_store().await;
    let session_id = SessionId::new();
    let mut session = ChatSessionState::new();
    session.set_session_id(session_id.clone());
    session.set_title("Persistent".to_owned());
    session.push_entry(ChatEntry::user("hello"));
    session.set_persist(true);

    // When saving.
    store.save(&session.capture_snapshot()).await.expect("save");

    // Then the row exists.
    let loaded = store
        .load_session(&session_id)
        .await
        .expect("load query")
        .expect("should exist");
    assert_eq!(loaded.session_id(), &session_id);
    // And the persist flag round-trips through SQLite.
    assert!(loaded.persist(), "persist must survive save/load");
}

#[rstest::rstest]
#[tokio::test]
async fn streamed_timing_roundtrips_through_db() {
    // Given a persisted session with an entry that has Streamed timing.
    let (_dir, store) = make_store().await;
    let session_id = SessionId::new();
    let mut session = make_session(&session_id, "Timing test");
    session.set_persist(true);

    let dispatched = jiff::Timestamp::now();
    let mut timing = EntryTiming::streamed(dispatched);
    timing.set_first_token();
    timing.finish();

    let mut entry = ChatEntry::user("hello");
    entry.timing = timing;
    session.push_entry(entry);

    // When saving and loading.
    store.save(&session.capture_snapshot()).await.expect("save");

    let loaded = store
        .load_session(&session_id)
        .await
        .expect("load")
        .expect("should exist");

    // Then the Streamed timing is preserved with all timestamps.
    let loaded_entry = &loaded.history()[1];
    match &loaded_entry.timing {
        EntryTiming::Streamed {
            dispatched_at,
            first_token_at,
            finished_at,
        } => {
            assert_eq!(
                *dispatched_at, dispatched,
                "dispatched_at should round-trip"
            );
            assert!(first_token_at.is_some(), "first_token_at should be Some");
            assert!(finished_at.is_some(), "finished_at should be Some");
        }
        other => panic!("expected Streamed timing, got {other:?}"),
    }
}

#[rstest::rstest]
#[tokio::test]
async fn fork_ordinal_persists_across_save_and_load() {
    // Given a store with a session that has 3 entries.
    let (_dir, store) = make_store().await;
    let source_id = SessionId::new();
    let mut source = ChatSessionState::new();
    source.set_session_id(source_id.clone());
    source.push_entry(ChatEntry::user("first"));
    source.push_entry(ChatEntry::assistant("second"));
    source.push_entry(ChatEntry::user("third"));
    store
        .save(&source.capture_snapshot())
        .await
        .expect("save source");

    // When forking at ordinal 1.
    let forked_id = store.fork(&source_id, 1).await.expect("fork");

    // Then the forked session has fork_ordinal = Some(1) after loading.
    let forked = store
        .load_session(&forked_id)
        .await
        .expect("load forked")
        .expect("should exist");
    assert_eq!(forked.fork_ordinal(), Some(1));
}

#[rstest::rstest]
#[tokio::test]
async fn fork_blocking_sets_fork_ordinal() {
    // Given a store with a session that has 5 entries.
    let (_dir, store) = make_store().await;
    let source_id = SessionId::new();
    let mut source = ChatSessionState::new();
    source.set_session_id(source_id.clone());
    source.push_entry(ChatEntry::user("a"));
    source.push_entry(ChatEntry::assistant("b"));
    source.push_entry(ChatEntry::user("c"));
    source.push_entry(ChatEntry::assistant("d"));
    source.push_entry(ChatEntry::user("e"));
    store
        .save(&source.capture_snapshot())
        .await
        .expect("save source");

    // When forking at ordinal 4 (all entries inherited).
    let forked_id = store.fork(&source_id, 4).await.expect("fork");

    // Then the forked session has fork_ordinal = Some(4).
    let forked = store
        .load_session(&forked_id)
        .await
        .expect("load forked")
        .expect("should exist");
    assert_eq!(forked.fork_ordinal(), Some(4));

    // And the root session has fork_ordinal = None.
    let root = store
        .load_session(&source_id)
        .await
        .expect("load root")
        .expect("should exist");
    assert_eq!(root.fork_ordinal(), None);
}

use crate::migrator::seed_at_version;
use jinn_core_types::model_selection::ModelSelection;
use rusqlite::params;

/// A metadata blob in the 0.65 shape: `profile.model` is a bare string.
///
/// Constructed by hand (not via `PersistableCore`) so it carries the legacy
/// serialization that v19 must repair.
const LEGACY_065_BLOB: &str = "{\"session_id\":\"10000000-0000-0000-0000-000000000065\",\"title\":\"Legacy 065\",\"profile\":{\"strategy\":\"sliding_window\",\"model\":\"ollama/llama3\",\"persona_name\":\"coding-assistant\",\"token_budget\":150000,\"sliding_window_size\":5},\"cwd\":\".\",\"parent_session\":null,\"blobs\":{},\"lifecycle_name\":null,\"lifecycle_args\":[],\"lifecycle_script_state\":\"nothing_ran\",\"session_state\":\"Loaded\",\"created_at\":\"2024-01-01T00:00:00Z\",\"updated_at\":\"2024-01-01T00:00:00Z\",\"is_automated\":false,\"persist\":true}";

/// A 0.66-shape metadata blob for the automated row (`is_automated: true`
/// as written by the removed workflow feature).
fn legacy_automated_blob() -> String {
    LEGACY_065_BLOB
        .replace(
            "\"10000000-0000-0000-0000-000000000065\"",
            "\"10000000-0000-0000-0000-000000000099\"",
        )
        .replace("\"Legacy 065\"", "\"Automated Legacy\"")
        .replace("\"is_automated\":false", "\"is_automated\":true")
}

/// A row recorded by the removed workflow feature with `is_automated = 1`.
/// After the automation removal, the flag no longer exists in code: the row
/// must load as a perfectly ordinary session.
#[rstest::rstest]
#[tokio::test]
async fn legacy_automated_row_loads_as_normal_session() {
    // Given a database holding a session row flagged is_automated = 1.
    let dir = jinn_testutil::tempdir();
    let db_path = dir
        .path
        .join("sessions.db")
        .expect("temp root joins a bare name");
    seed_at_version(db_path.to_string_lossy().as_ref(), 18, |conn| {
        conn.execute(
            "INSERT INTO sessions (id, title, updated_at, created_at, cwd, profile, blobs, \
             lifecycle_script_state, is_automated, persist, metadata) \
             VALUES ('10000000-0000-0000-0000-000000000099', 'Automated Legacy', '2024-01-01T00:00:00Z', '2024-01-01T00:00:00Z', '.', \
             '{\"model\":{\"single\":\"ollama/llama3\"}}', '{}', 'nothing_ran', 1, 1, ?)",
            params![legacy_automated_blob()],
        ).map(|_| ())
    })
    .await;

    // When loading the session through the store.
    let store = SqliteSessionStore::new_in(&dir.path).await.expect("store");
    let loaded = store
        .load_session(&SessionId::try_from_string("10000000-0000-0000-0000-000000000099").unwrap())
        .await
        .expect("load_session")
        .expect("session should exist");

    // Then it loads as an ordinary session: not a child, in the Loaded state.
    assert_eq!(
        loaded.parent_session(),
        &None,
        "flag row has no parent link"
    );
    assert_eq!(
        loaded.session_state(),
        jinn_session_store_msg::SessionState::Loaded,
    );
}

#[rstest::rstest]
#[tokio::test]
async fn legacy_065_blob_loads_after_v19() {
    // Given a 0.65 database (recorded at v18) with a legacy-shape metadata blob.
    // v19 has not yet run, so profile.model is still a bare string.
    let dir = jinn_testutil::tempdir();
    let db_path = dir
        .path
        .join("sessions.db")
        .expect("temp root joins a bare name");
    seed_at_version(db_path.to_string_lossy().as_ref(), 18, |conn| {
        conn.execute(
            "INSERT INTO sessions (id, title, updated_at, created_at, cwd, profile, blobs, \
             lifecycle_script_state, is_automated, persist, metadata) \
             VALUES ('10000000-0000-0000-0000-000000000065', 'Legacy 065', '2024-01-01T00:00:00Z', '2024-01-01T00:00:00Z', '.', \
             '{\"model\":\"ollama/llama3\"}', '{}', 'nothing_ran', 0, 0, ?)",
            params![LEGACY_065_BLOB],
        ).map(|_| ())
    })
    .await;

    // When loading the session through the store.
    // (The store re-runs migrations on open; v19 repairs the blob, v20 drops zombies.)
    let store = SqliteSessionStore::new_in(&dir.path).await.expect("store");
    let loaded = store
        .load_session(&SessionId::try_from_string("10000000-0000-0000-0000-000000000065").unwrap())
        .await
        .expect("load_session")
        .expect("session should exist");

    // Then the profile model is restored as Single(...) - not dropped or errored.
    assert_eq!(
        loaded.model_selection(),
        &ModelSelection::Single("ollama/llama3".to_owned()),
        "0.65 bare-string model must load as Single after v19"
    );

    // And other profile fields round-trip correctly.
    assert_eq!(loaded.persona_name(), "coding-assistant");
}

/// A metadata blob in the 0.66 shape: `profile.model` is already `{"single": ...}`.
const CURRENT_066_BLOB: &str = "{\"session_id\":\"10000000-0000-0000-0000-000000000066\",\"title\":\"Current 066\",\"profile\":{\"strategy\":\"sliding_window\",\"model\":{\"single\":\"ollama/llama3\"},\"persona_name\":\"coding-assistant\",\"token_budget\":150000,\"sliding_window_size\":5},\"cwd\":\".\",\"parent_session\":null,\"blobs\":{},\"lifecycle_name\":null,\"lifecycle_args\":[],\"lifecycle_script_state\":\"nothing_ran\",\"session_state\":\"Loaded\",\"created_at\":\"2024-01-01T00:00:00Z\",\"updated_at\":\"2024-01-01T00:00:00Z\",\"is_automated\":false,\"persist\":true}";

#[rstest::rstest]
#[tokio::test]
async fn current_066_blob_loads_unchanged() {
    // Given a fresh database with a 0.66-shape blob inserted directly.
    let dir = jinn_testutil::tempdir();
    let db_path = dir
        .path
        .join("sessions.db")
        .expect("temp root joins a bare name");
    seed_at_version(db_path.to_string_lossy().as_ref(), 18, |conn| {
        conn.execute(
            "INSERT INTO sessions (id, title, updated_at, created_at, cwd, profile, blobs, \
             lifecycle_script_state, is_automated, persist, metadata) \
             VALUES ('10000000-0000-0000-0000-000000000066', 'Current 066', '2024-01-01T00:00:00Z', '2024-01-01T00:00:00Z', '.', \
             '{\"model\":{\"single\":\"ollama/llama3\"}}', '{}', 'nothing_ran', 0, 0, ?)",
            params![CURRENT_066_BLOB],
        ).map(|_| ())
    })
    .await;

    // When loading the session through the store.
    let store = SqliteSessionStore::new_in(&dir.path).await.expect("store");
    let loaded = store
        .load_session(&SessionId::try_from_string("10000000-0000-0000-0000-000000000066").unwrap())
        .await
        .expect("load_session")
        .expect("session should exist");

    // Then the profile model loads correctly - no regression on current sessions.
    assert_eq!(
        loaded.model_selection(),
        &ModelSelection::Single("ollama/llama3".to_owned())
    );
    assert_eq!(loaded.persona_name(), "coding-assistant");
}

#[rstest::rstest]
fn metadata_blob_is_unchanged_by_group_composition() {
    // Given a session with every lifecycle field set to a non-default value.
    let mut session = ChatSessionState::new();
    session.set_session_id(
        SessionId::try_from_string("10000000-0000-0000-0000-000000000067").unwrap(),
    );
    let timestamp = jiff::Timestamp::new(1_704_067_200, 0).expect("valid timestamp");
    session.restore_updated_at(timestamp);
    session.restore_created_at(timestamp);
    session.set_title("Lifecycle title".to_owned());
    let dir = jinn_testutil::tempdir();
    let cwd = jinn_testutil::volume_root()
        .join_all(["workspace", "project"])
        .expect("bare-name join keeps the root absolute");
    session.set_cwd(cwd.clone());
    session.set_home(
        dir.path
            .join("home/developer")
            .expect("temp root joins a bare name"),
    );
    session.set_lifecycle_name(Some("dev".to_owned()));
    session.set_lifecycle_args(jinn_session_state::fields::LifecycleArgs::from_pairs([(
        "$1", "--fast",
    )]));
    session.advance_lifecycle_after_setup();
    session.set_session_state(jinn_session_store_msg::SessionState::Archived);
    session.set_persist(false);

    // When converting the session core to the persisted metadata representation.
    let blob = serde_json::to_string(&crate::sqlite::PersistableCore::from(
        &session.capture_snapshot().metadata,
    ))
    .expect("serialize metadata");

    // Then the legacy flat JSON shape is unchanged, with runtime-only home and
    // row-backed session state still absent. The bot group appends four
    // defaulted keys (activation, trigger, seed_template, reports) — flat, as
    // with every group; a blob written before bots lacks them and
    // deserializes to the same defaults. The cwd is spliced in from the
    // constructed fixture path, escaped for JSON (a no-op on Unix).
    let expected_blob = format!(
        concat!(
            r#"{{"session_id":"10000000-0000-0000-0000-000000000067","#,
            r#""title":"Lifecycle title","updated_at":"2024-01-01T00:00:00Z","#,
            r#""created_at":"2024-01-01T00:00:00Z","profile":{{"model":{{"single":"__no_provider__"}},"#,
            r#""persona_name":"coding-assistant","#,
            r#""reasoning_effort":null}},"cwd":{{"path":"{}","marker":"absolute"}},"#,
            r#""parent_session":null,"fork_ordinal":null,"origin":"user","project":null,"#,
            r#""blobs":{{}},"lifecycle_name":"dev","lifecycle_args":[["$1","--fast"]],"#,
            r#""lifecycle_script_state":"setup_ran","task_list":{{"phases":[]}},"#,
            r#""enabled_mcp_servers":[],"persist":false,"#,
            r#""bare_system_prompt":false,"endpoint_override":null,"#,
            r#""decision_model_override":null,"#,
            r#""behavior":"reset","prep_mode":true,"trigger":"manual","#,
            r#""seed_template":"The parent session's id is <parent_id>. The previous run of this bot reported: <prior_report>.","#,
            r#""reports":[]}}"#
        ),
        cwd.as_path().to_string_lossy().replace('\\', "\\\\")
    );
    assert_eq!(blob, expected_blob);
}

/// A pre-v8 session (no metadata blob) must still load after v20 backfills its
/// metadata from the zombie columns. The legacy column-read path is gone (v20
/// dropped those columns), so loading succeeds via the backfilled blob.
#[rstest::rstest]
#[tokio::test]
async fn legacy_pre_v8_row_loads_after_v20_backfill() {
    // Given a fresh database at v18 with a session row whose metadata is NULL
    // (pre-v8 shape). The profile column carries the post-v17 form.
    let dir = jinn_testutil::tempdir();
    let db_path = dir
        .path
        .join("sessions.db")
        .expect("temp root joins a bare name");
    seed_at_version(db_path.to_string_lossy().as_ref(), 18, |conn| {
        conn.execute(
            "INSERT INTO sessions (id, title, updated_at, created_at, cwd, profile, blobs, \
             lifecycle_script_state, is_automated, persist) \
             VALUES ('10000000-0000-0000-0000-000000000008', 'Legacy Pre-V8', '2024-01-01T00:00:00Z', '2024-01-01T00:00:00Z', '.', \
             '{\"model\":{\"single\":\"ollama/llama3\"},\"persona_name\":\"coding-assistant\"}', '{}', 'nothing_ran', 0, 0)",
            params![],
        ).map(|_| ())
    })
    .await;

    // When loading the session through the store (which runs v19 + v20 on open).
    let store = SqliteSessionStore::new_in(&dir.path).await.expect("store");
    let loaded = store
        .load_session(&SessionId::try_from_string("10000000-0000-0000-0000-000000000008").unwrap())
        .await
        .expect("load_session")
        .expect("session should exist");

    // Then v20 backfilled the metadata from the profile column, and the blob
    // path restores model + persona.
    assert_eq!(
        loaded.model_selection(),
        &ModelSelection::Single("ollama/llama3".to_owned()),
        "pre-v8 row must load its model after v20 backfill"
    );
    assert_eq!(
        loaded.persona_name(),
        "coding-assistant",
        "pre-v8 row must load persona after v20 backfill"
    );
}
/// After v20, the `sessions` table has exactly the authoritative columns —
/// the zombie columns (`profile`, `blobs`, `cwd`, `lifecycle_script_state`,
/// `lifecycle_args`) are gone. A saved session's real data lives entirely
/// in the `metadata` blob.
#[rstest::rstest]
#[tokio::test]
async fn sessions_table_has_exactly_the_authoritative_columns() {
    // Given a saved session.
    let (dir, store) = make_store().await;
    let session_id = SessionId::new();
    let mut session = make_session(&session_id, "Schema Check");
    session.set_model(ModelSelection::Single("anthropic/claude-opus-4".to_owned()));
    store.save(&session.capture_snapshot()).await.expect("save");

    // When listing the sessions table columns.
    let db_path = dir
        .path
        .join("sessions.db")
        .expect("temp root joins a bare name");
    let pool = daow::Pool::open(db_path.to_string_lossy().as_ref()).expect("open");
    let cols: Vec<ColumnRow> = pool
        .query_all::<ColumnRow>("PRAGMA table_info(sessions)", vec![])
        .await
        .expect("table_info");

    // Then exactly the authoritative columns exist (no zombies).
    let names: Vec<&str> = cols.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(
        names,
        vec![
            "id",
            "title",
            "updated_at",
            "created_at",
            "parent_session",
            "archived",
            "metadata",
            "is_automated",
            "persist",
            "in_library",
            "is_bot"
        ],
        "sessions table must have exactly the authoritative columns post-v20"
    );

    // And metadata carries the real model.
    let row: Option<MetadataRow> = pool
        .query_one(
            "SELECT metadata FROM sessions WHERE id = ?",
            vec![Box::new(session_id.to_string())],
        )
        .await
        .expect("select metadata");
    let metadata = row
        .expect("row exists")
        .metadata
        .expect("metadata non-null");
    assert!(
        metadata.contains("\"anthropic/claude-opus-4\""),
        "metadata blob should contain the real model: {metadata}"
    );
}

#[derive(Debug)]
struct ColumnRow {
    name: String,
}
impl daow::FromRow for ColumnRow {
    fn from_row(row: &daow::Row) -> daow::Result<Self> {
        Ok(Self {
            name: row.get("name")?,
        })
    }
}

#[derive(Debug)]
struct MetadataRow {
    metadata: Option<String>,
}
impl daow::FromRow for MetadataRow {
    fn from_row(row: &daow::Row) -> daow::Result<Self> {
        Ok(Self {
            metadata: row.get("metadata")?,
        })
    }
}

#[rstest::rstest]
#[tokio::test]
async fn user_entry_with_image_attachment_roundtrips_through_sqlite() {
    // Given a session with a user entry referencing a PNG on disk via @path.
    let (dir, store) = make_store().await;
    let session_id = SessionId::new();
    let png_path = dir
        .path
        .join("img.png")
        .expect("temp root joins a bare name");
    std::fs::write(&png_path, TINY_PNG).expect("write png");
    let display = format!("describe this @{}", png_path.to_string_lossy());
    let expanded = format!("describe this (file://{})", png_path.to_string_lossy());
    let mut entry = ChatEntry::user_expanded(display, expanded);
    // Populate the attachment directly — this test verifies SQLite persistence
    // of attachments, not the @path expansion pipeline (which resolves in the
    // session actor).
    if let ChatEntryKind::User { attachments, .. } = &mut entry.kind {
        attachments.push(jinn_provider::Attachment::image(
            "image/png".to_owned(),
            TINY_PNG.to_vec(),
        ));
    }
    let mut session = ChatSessionState::new();
    session.set_session_id(session_id.clone());
    session.set_title("Image Session".to_owned());
    session.push_entry(entry);

    // When saving and reloading the session.
    store.save(&session.capture_snapshot()).await.expect("save");
    let loaded = store
        .load_session(&session_id)
        .await
        .expect("load_session")
        .expect("session should exist");

    // Then the reloaded user entry carries the image attachment read from disk.
    let entry = &loaded.history()[0];
    let ChatEntryKind::User {
        attachments,
        expanded,
        ..
    } = &entry.kind
    else {
        panic!("expected a User entry");
    };
    assert_eq!(attachments.len(), 1);
    assert!(attachments[0].is_image());
    assert_eq!(attachments[0].data(), TINY_PNG);
    assert!(
        expanded.contains(&format!("(file://{})", png_path.to_string_lossy())),
        "expanded text should contain the file:// URI: {expanded}"
    );
}

#[rstest::rstest]
#[case(
    jinn_provider::Attachment::video("video/webm".to_owned(), vec![1, 1, 1, 1], Some(12_345)),
    jinn_core_types::attachment::AttachmentKind::Video,
    "video/webm",
    vec![1, 1, 1, 1],
    Some(12_345),
)]
#[case(
    jinn_provider::Attachment::audio("audio/ogg".to_owned(), vec![2, 2, 2], Some(90_000)),
    jinn_core_types::attachment::AttachmentKind::Audio,
    "audio/ogg",
    vec![2, 2, 2],
    Some(90_000),
)]
#[tokio::test]
async fn a_clip_roundtrips_through_entry_blobs_as_its_own_kind(
    #[case] clip: jinn_provider::Attachment,
    #[case] kind: jinn_core_types::attachment::AttachmentKind,
    #[case] media_type: &str,
    #[case] bytes: Vec<u8>,
    #[case] duration_ms: Option<u64>,
) {
    // Given a session with a user entry carrying one clip.
    let (_dir, store) = make_store().await;
    let session_id = SessionId::new();
    let mut entry = ChatEntry::user("listen to this");
    if let ChatEntryKind::User { attachments, .. } = &mut entry.kind {
        attachments.push(clip);
    }
    let mut session = ChatSessionState::new();
    session.set_session_id(session_id.clone());
    session.set_title("Clip Session".to_owned());
    session.push_entry(entry);

    // When saving and reloading the session.
    store.save(&session.capture_snapshot()).await.expect("save");
    let loaded = store
        .load_session(&session_id)
        .await
        .expect("load_session")
        .expect("session should exist");

    // Then the user entry's attachment is the same kind, media type, bytes,
    // and duration it was saved as — not an image with a clip's media type.
    let ChatEntryKind::User { attachments, .. } = &loaded.history()[0].kind else {
        panic!("expected a User entry");
    };
    assert_eq!(attachments.len(), 1);
    assert_eq!(attachments[0].kind(), kind);
    assert_eq!(attachments[0].media_type(), media_type);
    assert_eq!(attachments[0].data(), bytes);
    assert_eq!(attachments[0].duration_ms(), duration_ms);
    assert!(!attachments[0].is_image());
}

#[rstest::rstest]
#[tokio::test]
async fn an_image_roundtrips_through_entry_blobs_without_a_duration() {
    // Given a session with a user entry carrying one image.
    let (_dir, store) = make_store().await;
    let session_id = SessionId::new();
    let mut entry = ChatEntry::user("look");
    if let ChatEntryKind::User { attachments, .. } = &mut entry.kind {
        attachments.push(jinn_provider::Attachment::image(
            "image/png".to_owned(),
            TINY_PNG.to_vec(),
        ));
    }
    let mut session = ChatSessionState::new();
    session.set_session_id(session_id.clone());
    session.set_title("Image Session".to_owned());
    session.push_entry(entry);

    // When saving and reloading the session.
    store.save(&session.capture_snapshot()).await.expect("save");
    let loaded = store
        .load_session(&session_id)
        .await
        .expect("load_session")
        .expect("session should exist");

    // Then it is still an image with no duration, byte for byte.
    let ChatEntryKind::User { attachments, .. } = &loaded.history()[0].kind else {
        panic!("expected a User entry");
    };
    assert!(attachments[0].is_image());
    assert_eq!(attachments[0].media_type(), "image/png");
    assert_eq!(attachments[0].data(), TINY_PNG);
    assert_eq!(attachments[0].duration_ms(), None);
}

/// Minimal valid PNG (1×1) magic bytes for attachment roundtrip tests.
const TINY_PNG: &[u8] = &[
    0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1F, 0x15, 0xC4,
    0x89,
];

#[rstest::rstest]
#[tokio::test]
async fn tool_result_image_attachment_roundtrips_through_sqlite() {
    // Given a session whose read_image ToolResult carries a PNG attachment.
    let (_dir, store) = make_store().await;
    let session_id = SessionId::new();
    let mut entry = ChatEntry::tool_result(
        jinn_core_types::ToolCallId::from("call_img"),
        "read_image",
        "shot.png (image/png, 2 KiB)",
        ToolResultStatus::Success,
    );
    if let ChatEntryKind::ToolResult { attachments, .. } = &mut entry.kind {
        attachments.push(jinn_provider::Attachment::image(
            "image/png".to_owned(),
            TINY_PNG.to_vec(),
        ));
    }
    let mut session = ChatSessionState::new();
    session.set_session_id(session_id.clone());
    session.set_title("Tool Image Session".to_owned());
    session.push_entry(entry);

    // When saving and reloading the session.
    store.save(&session.capture_snapshot()).await.expect("save");
    let loaded = store
        .load_session(&session_id)
        .await
        .expect("load_session")
        .expect("session should exist");

    // Then the reloaded tool result carries the image attachment read from disk.
    let entry = &loaded.history()[0];
    let ChatEntryKind::ToolResult {
        id,
        name,
        attachments,
        ..
    } = &entry.kind
    else {
        panic!("expected a ToolResult entry");
    };
    assert_eq!(id.as_str(), "call_img");
    assert_eq!(name, "read_image");
    assert_eq!(attachments.len(), 1);
    assert!(attachments[0].is_image());
    assert_eq!(attachments[0].data(), TINY_PNG);
}

/// A session carrying one user entry with one image.
fn image_session(id: &SessionId) -> ChatSessionState {
    let mut session = ChatSessionState::new();
    session.set_session_id(id.clone());
    session.set_title("Image Session".to_owned());
    session.push_entry(ChatEntry::user_with_attachments(
        "describe this",
        vec![jinn_provider::Attachment::image(
            "image/png".to_owned(),
            TINY_PNG.to_vec(),
        )],
    ));
    session
}

/// Reads one scalar out of the store with raw SQL.
async fn scalar(store: &SqliteSessionStore, sql: &'static str) -> String {
    store
        .pool()
        .with_conn(move |conn| {
            // Cast in SQL: a count comes back an integer and a media type as
            // text, and one text read answers both.
            let value: String =
                conn.query_row(&format!("SELECT CAST(({sql}) AS TEXT)"), [], |row| {
                    row.get(0)
                })?;
            Ok(value)
        })
        .await
        .expect("scalar query")
}

/// How many image rows the store holds, in total.
async fn image_row_count(store: &SqliteSessionStore) -> i64 {
    scalar(store, "SELECT count(*) FROM entry_blobs")
        .await
        .parse()
        .expect("count parses")
}

#[rstest::rstest]
#[tokio::test]
async fn saving_a_session_twice_writes_its_image_once() {
    // Given a store holding a session whose one entry carries one image.
    let (_dir, store) = make_store().await;
    let session_id = SessionId::new();
    let session = image_session(&session_id);
    store
        .save(&session.capture_snapshot())
        .await
        .expect("first save");

    // When the same session is saved again.
    store
        .save(&session.capture_snapshot())
        .await
        .expect("second save");

    // Then the store still holds exactly one image row.
    assert_eq!(image_row_count(&store).await, 1);
}

#[rstest::rstest]
#[tokio::test]
async fn a_second_save_leaves_the_stored_image_untouched() {
    // Given a store holding a saved image, marked in place so a rewrite
    // would be visible.
    let (_dir, store) = make_store().await;
    let session_id = SessionId::new();
    let session = image_session(&session_id);
    store
        .save(&session.capture_snapshot())
        .await
        .expect("first save");
    store
        .pool()
        .execute("UPDATE entry_blobs SET media_type = 'image/marker'", vec![])
        .await
        .expect("mark the stored row");

    // When the same session is saved again, carrying its original media type.
    store
        .save(&session.capture_snapshot())
        .await
        .expect("second save");

    // Then the stored row was not rewritten: the marker is still there.
    let media_type = scalar(&store, "SELECT media_type FROM entry_blobs").await;
    assert_eq!(media_type, "image/marker");
}

#[rstest::rstest]
#[tokio::test]
async fn a_fork_adds_no_image_rows() {
    // Given a store holding a saved session with one image.
    let (_dir, store) = make_store().await;
    let session_id = SessionId::new();
    let session = image_session(&session_id);
    store.save(&session.capture_snapshot()).await.expect("save");

    // When forking that session.
    let fork_id = store.fork(&session_id, 0).await.expect("fork");

    // Then no image row was added: the fork shows the source's entry.
    assert_eq!(image_row_count(&store).await, 1);
    // And the fork's loaded entry still carries the image.
    let fork = store
        .load_session(&fork_id)
        .await
        .expect("load fork")
        .expect("fork exists");
    assert_eq!(extract_attachments(&fork.history()[0].kind).len(), 1);
}

#[rstest::rstest]
#[tokio::test]
async fn a_session_saved_before_an_image_completed_loads_it_after() {
    // Given a tool result saved while still pending, with no image — the
    // save that lands while the tool runs.
    let (_dir, store) = make_store().await;
    let session_id = SessionId::new();
    let pending = ChatEntry::tool_result(
        jinn_core_types::ToolCallId::from("call_img"),
        "read_image",
        "pending",
        ToolResultStatus::Pending,
    );
    let mut session = ChatSessionState::new();
    session.set_session_id(session_id.clone());
    session.push_entry(pending);
    store
        .save(&session.capture_snapshot())
        .await
        .expect("save pending");
    assert_eq!(image_row_count(&store).await, 0);

    // When the tool completes on that same live session — the entry gains
    // its image in place — and it is saved again.
    session.finalize_tool_result_with_attachments(
        &jinn_core_types::ToolCallId::from("call_img"),
        "read_image",
        "shot.png (image/png, 33 B)",
        true,
        None,
        None,
        None,
        vec![jinn_provider::Attachment::image(
            "image/png".to_owned(),
            TINY_PNG.to_vec(),
        )],
        None,
    );
    store
        .save(&session.capture_snapshot())
        .await
        .expect("save completed");

    // Then the image was written by that later save, and loads with the entry.
    let loaded = store
        .load_session(&session_id)
        .await
        .expect("load")
        .expect("session exists");
    assert_eq!(extract_attachments(&loaded.history()[0].kind).len(), 1);
}

/// A tool call carrying a provider reasoning item.
fn tool_call_with_reasoning_item() -> ChatEntry {
    let mut entry = ChatEntry::tool_call("call_1", "read_file", r#"{"path":"a.rs"}"#);
    if let ChatEntryKind::ToolCall { reasoning_item, .. } = &mut entry.kind {
        *reasoning_item = Some(
            jinn_core_types::ReasoningItem::new(
                r#"{"type":"reasoning","id":"rs_1","summary":[],"encrypted_content":"gAAAA"}"#,
            )
            .expect("a JSON object"),
        );
    }
    entry
}

#[rstest::rstest]
#[tokio::test]
async fn tool_call_reasoning_item_roundtrips_through_sqlite() {
    // Given a session with a tool call carrying a reasoning item.
    let (_dir, store) = make_store().await;
    let session_id = SessionId::new();
    let mut session = ChatSessionState::new();
    session.set_session_id(session_id.clone());
    session.push_entry(tool_call_with_reasoning_item());

    // When saving and reloading the session.
    store.save(&session.capture_snapshot()).await.expect("save");
    let loaded = store
        .load_session(&session_id)
        .await
        .expect("load_session")
        .expect("session should exist");

    // Then the reloaded tool call carries the same reasoning item.
    let Some(ChatEntryKind::ToolCall { reasoning_item, .. }) =
        loaded.history().first().map(|e| &e.kind)
    else {
        panic!("expected a ToolCall entry")
    };
    let item = reasoning_item.as_ref().expect("a reasoning item");
    assert!(item.as_json().contains(r#""id":"rs_1""#));
    assert!(item.as_json().contains(r#""encrypted_content":"gAAAA""#));
}

#[rstest::rstest]
#[tokio::test]
async fn a_tool_call_without_a_reasoning_item_reloads_without_one() {
    // Given a session with a tool call that carries no reasoning item.
    let (_dir, store) = make_store().await;
    let session_id = SessionId::new();
    let mut session = ChatSessionState::new();
    session.set_session_id(session_id.clone());
    session.push_entry(ChatEntry::tool_call("call_1", "read_file", "{}"));

    // When saving and reloading the session.
    store.save(&session.capture_snapshot()).await.expect("save");
    let loaded = store
        .load_session(&session_id)
        .await
        .expect("load_session")
        .expect("session should exist");

    // Then the reloaded tool call carries none.
    let Some(ChatEntryKind::ToolCall { reasoning_item, .. }) =
        loaded.history().first().map(|e| &e.kind)
    else {
        panic!("expected a ToolCall entry")
    };
    assert!(reasoning_item.is_none());
}

#[rstest::rstest]
fn tool_call_kind_json_stays_lean_of_the_reasoning_item() {
    // Given a tool call entry carrying a reasoning item.
    let entry = tool_call_with_reasoning_item();

    // When serializing the lean kind.
    let kind_json = serialize_lean_kind(&entry.kind);

    // Then the kind JSON holds no item bytes, and a presence marker remains.
    assert!(
        !kind_json.contains("gAAAA"),
        "kind JSON must not carry the reasoning item: {kind_json}"
    );
    assert!(kind_json.contains("has_reasoning_item"));
}

#[rstest::rstest]
fn a_legacy_tool_call_kind_without_the_marker_loads_unchanged() {
    // Given a tool call persisted before reasoning items existed.
    let legacy =
        r#"{"ToolCall":{"id":"call_old","name":"bash","arguments":"{}","child_session":null}}"#;

    // When deserializing it.
    let kind: ChatEntryKind = serde_json::from_str(legacy).expect("legacy kind parses");

    // Then it loads as a tool call with no reasoning item.
    let Some(ChatEntryKind::ToolCall { reasoning_item, .. }) = Some(kind) else {
        panic!("expected a ToolCall entry")
    };
    assert!(reasoning_item.is_none());
}

#[rstest::rstest]
#[tokio::test]
async fn tool_result_kind_json_stays_lean_of_attachment_bytes() {
    // Given a tool result entry carrying an image attachment.
    let mut entry = ChatEntry::tool_result(
        jinn_core_types::ToolCallId::from("call_lean"),
        "read_image",
        "pic.png (image/png, 1 KiB)",
        ToolResultStatus::Success,
    );
    if let ChatEntryKind::ToolResult { attachments, .. } = &mut entry.kind {
        attachments.push(jinn_provider::Attachment::image(
            "image/png".to_owned(),
            TINY_PNG.to_vec(),
        ));
    }

    // When extracting attachments and serializing the lean kind.
    let attachments = extract_attachments(&entry.kind);
    let kind_json = serialize_lean_kind(&entry.kind);

    // Then the lean kind JSON holds no base64 while the attachments list does.
    assert!(
        !kind_json.contains("iVBOR"),
        "kind JSON must not carry base64 image bytes: {kind_json}"
    );
    assert_eq!(attachments.len(), 1);
    assert_eq!(attachments[0].data(), TINY_PNG);
}

#[rstest::rstest]
fn legacy_flat_lifecycle_blob_loads_after_group_composition() {
    // Given a metadata blob in the pre-group flat shape. The cwd is built
    // from the volume root so it is absolute on every platform; `json!`
    // escapes it for the JSON text (a no-op on Unix).
    let cwd = jinn_testutil::volume_root()
        .join_all(["legacy", "project"])
        .expect("bare-name join keeps the root absolute");
    let legacy_blob = serde_json::json!({
        "session_id": "10000000-0000-0000-0000-000000000068",
        "title": "Legacy lifecycle",
        "updated_at": "2024-01-01T00:00:00Z",
        "created_at": "2024-01-01T00:00:00Z",
        "profile": {"model": {"single": "ollama/llama3"},
            "persona_name": "coding-assistant",
            "reasoning_effort": null, "endpoint": null},
        "cwd": cwd.as_path().to_string_lossy(),
        "parent_session": null,
        "fork_ordinal": null,
        "origin": "fork",
        "project": null,
        "blobs": {},
        "lifecycle_name": "release",
        "lifecycle_args": ["--verbose"],
        "lifecycle_script_state": "teardown_ran",
        "task_list": {"phases": []},
        "enabled_mcp_servers": [],
        "persist": false,
    });
    let legacy_blob = serde_json::to_string(&legacy_blob).expect("legacy blob serializes");

    // When deserializing and restoring it into a session core.
    let persistable: crate::sqlite::PersistableCore =
        serde_json::from_str(&legacy_blob).expect("deserialize legacy blob");
    let metadata: jinn_session_state::SessionSnapshotMetadata = persistable.into();

    // Then every persisted lifecycle value is restored into snapshot metadata.
    assert_eq!(metadata.title.as_deref(), Some("Legacy lifecycle"));
    assert_eq!(metadata.cwd, cwd);
    assert_eq!(metadata.lifecycle_name.as_deref(), Some("release"));
    assert_eq!(
        metadata.lifecycle_args.as_pairs(),
        &[("$1".to_owned(), "--verbose".to_owned())]
    );
    assert_eq!(
        metadata.lifecycle_script_state,
        jinn_session_lifecycle_msg::LifecycleScriptState::TeardownRan
    );
    assert!(!metadata.persist);
}

#[rstest::rstest]
#[tokio::test]
async fn legacy_blob_without_origin_loads_as_user() {
    // Given a subagent-origin session serialized to the persisted blob shape.
    let parent_id = SessionId::new();
    let mut session = ChatSessionState::new_child(&parent_id, true);
    let session_id = SessionId::new();
    session.set_session_id(session_id.clone());
    let blob = serde_json::to_string(&crate::sqlite::PersistableCore::from(
        &session.capture_snapshot().metadata,
    ))
    .expect("serialize");

    // When stripping the `origin` key (simulating a blob written before the
    // field existed) and deserializing back.
    let mut value: serde_json::Value = serde_json::from_str(&blob).expect("parse");
    value
        .as_object_mut()
        .expect("blob is an object")
        .remove("origin");
    let stripped = serde_json::to_string(&value).expect("re-serialize");
    let persistable: crate::sqlite::PersistableCore =
        serde_json::from_str(&stripped).expect("deserialize legacy blob");
    let metadata: jinn_session_state::SessionSnapshotMetadata = persistable.into();

    // Then the legacy blob loads as User.
    assert_eq!(metadata.origin, jinn_session_msg::SessionOrigin::User);
}

#[rstest::rstest]
#[tokio::test]
async fn legacy_blob_without_project_defaults_to_none() {
    // Given a project-stamped session serialized to the persisted blob shape.
    let dir = jinn_testutil::tempdir();
    let mut session = ChatSessionState::new();
    session.set_project(Some(
        dir.path
            .join("user/projects/jinn")
            .expect("temp root joins a bare name"),
    ));
    let blob = serde_json::to_string(&crate::sqlite::PersistableCore::from(
        &session.capture_snapshot().metadata,
    ))
    .expect("serialize");

    // When stripping the `project` key (simulating a blob written before the
    // field existed) and deserializing back.
    let mut value: serde_json::Value = serde_json::from_str(&blob).expect("parse");
    value
        .as_object_mut()
        .expect("blob is an object")
        .remove("project");
    let stripped = serde_json::to_string(&value).expect("re-serialize");
    let persistable: crate::sqlite::PersistableCore =
        serde_json::from_str(&stripped).expect("deserialize legacy blob");
    let metadata: jinn_session_state::SessionSnapshotMetadata = persistable.into();

    // Then the legacy blob loads with no project (blank column).
    assert_eq!(metadata.project, None);
}

#[rstest::rstest]
#[tokio::test]
async fn subagent_origin_roundtrips_through_store() {
    // Given a store with a task-tool child session.
    let (_dir, store) = make_store().await;
    let parent_id = SessionId::new();
    let session_id = SessionId::new();
    let mut child = ChatSessionState::new_child(&parent_id, true);
    child.set_session_id(session_id.clone());
    child.set_title("subagent".to_owned());
    child.push_entry(ChatEntry::user("hello"));
    store.save(&child.capture_snapshot()).await.expect("save");

    // When loading it back.
    let loaded = store
        .load_session(&session_id)
        .await
        .expect("load")
        .expect("should exist");

    // Then the subagent origin survives persistence.
    assert_eq!(loaded.origin(), jinn_session_msg::SessionOrigin::Subagent);
}

#[rstest::rstest]
#[tokio::test]
async fn forked_session_persists_fork_origin() {
    // Given a store with a subagent-origin session that has 2 entries.
    let (_dir, store) = make_store().await;
    let parent_id = SessionId::new();
    let source_id = SessionId::new();
    let mut source = ChatSessionState::new_child(&parent_id, true);
    source.set_session_id(source_id.clone());
    source.set_title("subagent".to_owned());
    source.push_entry(ChatEntry::user("first"));
    source.push_entry(ChatEntry::assistant("second"));
    store
        .save(&source.capture_snapshot())
        .await
        .expect("save source");

    // When forking it at ordinal 0.
    let forked_id = store.fork(&source_id, 0).await.expect("fork");

    // Then the fork loads with Fork origin — even though its source was a
    // subagent.
    let forked = store
        .load_session(&forked_id)
        .await
        .expect("load forked")
        .expect("should exist");
    assert_eq!(forked.origin(), jinn_session_msg::SessionOrigin::Fork);
    // And the fork still carries the parent link.
    assert_eq!(forked.parent_session(), &Some(source_id.clone()));
}

#[rstest::rstest]
#[tokio::test]
async fn set_archived_many_round_trips_subset() {
    // Given a store with three saved sessions.
    let (_dir, store) = make_store().await;
    let a = SessionId::new();
    let b = SessionId::new();
    let c = SessionId::new();
    for (id, title) in [(&a, "a"), (&b, "b"), (&c, "c")] {
        store
            .save(&make_session(id, title).capture_snapshot())
            .await
            .expect("save");
    }

    // When archiving a subset (a and c) in one call.
    store
        .set_archived_many(&[a.clone(), c.clone()], true)
        .await
        .expect("set_archived_many");

    // Then exactly a and c are archived.
    let summaries = store.load_summaries().await.expect("summaries");
    let is_archived = |id: &SessionId| {
        summaries
            .iter()
            .find(|s| s.session_id == *id)
            .expect("summary")
            .session_state
            == jinn_session_store_msg::SessionState::Archived
    };
    assert!(is_archived(&a));
    assert!(!is_archived(&b));
    assert!(is_archived(&c));
}

#[rstest::rstest]
#[tokio::test]
async fn set_archived_many_with_empty_slice_is_noop() {
    // Given a store with one saved session.
    let (_dir, store) = make_store().await;
    let a = SessionId::new();
    store
        .save(&make_session(&a, "a").capture_snapshot())
        .await
        .expect("save");

    // When calling set_archived_many with an empty slice.
    store
        .set_archived_many(&[], true)
        .await
        .expect("set_archived_many");

    // Then the session is untouched (still loaded).
    let summaries = store.load_summaries().await.expect("summaries");
    assert_eq!(
        summaries[0].session_state,
        jinn_session_store_msg::SessionState::Loaded
    );
}

#[rstest::rstest]
#[tokio::test]
async fn set_archived_many_false_un_archives() {
    // Given a store with two sessions archived via set_archived_many.
    let (_dir, store) = make_store().await;
    let a = SessionId::new();
    let b = SessionId::new();
    store
        .save(&make_session(&a, "a").capture_snapshot())
        .await
        .expect("save");
    store
        .save(&make_session(&b, "b").capture_snapshot())
        .await
        .expect("save");
    store
        .set_archived_many(&[a.clone(), b.clone()], true)
        .await
        .expect("archive");

    // When un-archiving them with archived = false.
    store
        .set_archived_many(&[a.clone(), b.clone()], false)
        .await
        .expect("un-archive");

    // Then both sessions are loaded again.
    let summaries = store.load_summaries().await.expect("summaries");
    assert!(
        summaries
            .iter()
            .all(|s| { s.session_state == jinn_session_store_msg::SessionState::Loaded })
    );
}

#[rstest::rstest]
#[tokio::test]
async fn set_archived_many_ignores_unknown_ids() {
    // Given a store with one saved session.
    let (_dir, store) = make_store().await;
    let a = SessionId::new();
    store
        .save(&make_session(&a, "a").capture_snapshot())
        .await
        .expect("save");

    // When archiving a slice containing the session and an unknown ID.
    store
        .set_archived_many(&[a.clone(), SessionId::new()], true)
        .await
        .expect("set_archived_many");

    // Then the call succeeds and the known session is archived.
    let summaries = store.load_summaries().await.expect("summaries");
    assert_eq!(
        summaries[0].session_state,
        jinn_session_store_msg::SessionState::Archived
    );
}

#[rstest::rstest]
#[tokio::test]
async fn token_count_round_trips_through_store() {
    // Given a session with entries carrying mixed token counts.
    let (_dir, store) = make_store().await;
    let session_id = SessionId::new();
    let mut session = ChatSessionState::new();
    session.set_session_id(session_id.clone());
    session.set_title("Token Counts".to_owned());

    session.push_entry(ChatEntry::user("counted"));
    session.push_entry(ChatEntry::assistant("not counted yet"));

    let mut counted = ChatEntry::user("pre-computed");
    counted.token_count = Some(1234);
    session.push_entry(counted);

    // When saving and loading.
    store.save(&session.capture_snapshot()).await.expect("save");
    let loaded = store
        .load_session(&session_id)
        .await
        .expect("load")
        .expect("should exist");

    // Then persisted counts are restored and missing counts stay None.
    assert_eq!(loaded.history().len(), 3);
    assert_eq!(loaded.history()[0].token_count, None);
    assert_eq!(loaded.history()[1].token_count, None);
    assert_eq!(loaded.history()[2].token_count, Some(1234));
}

#[rstest::rstest]
#[tokio::test]
async fn saving_entry_with_uncomputed_count_preserves_persisted_count() {
    // Given a shared entry whose count another session already persisted.
    let (_dir, store) = make_store().await;
    let session_id = SessionId::new();
    let mut session = ChatSessionState::new();
    session.set_session_id(session_id.clone());
    let shared = ChatEntry::user("shared entry");
    let shared_id = shared.id.clone();
    session.push_entry(shared);
    store
        .save(&session.capture_snapshot())
        .await
        .expect("first save");

    // (Seed a persisted count directly, as if another session's save had.)
    store
        .pool()
        .execute(
            "UPDATE entries SET token_count = 77 WHERE id = ?",
            vec![Box::new(shared_id.to_string())],
        )
        .await
        .expect("seed persisted count");

    // When saving a second session sharing the same entry, but with the
    // count not yet computed in memory.
    let other_id = SessionId::new();
    let mut other = ChatSessionState::new();
    other.set_session_id(other_id.clone());
    other.push_entry({
        let mut clone = ChatEntry::user("shared entry");
        clone.id = shared_id.clone();
        clone
    });
    store
        .save(&other.capture_snapshot())
        .await
        .expect("second save");

    // Then the previously persisted count is not clobbered by the NULL.
    let loaded = store
        .load_session(&session_id)
        .await
        .expect("load")
        .expect("should exist");
    assert_eq!(loaded.history()[0].token_count, Some(77));
}

// ── FTS search index (schema v26) ────────────────────────────────────────

use crate::session_search::SearchableRole;

/// A session with a user entry and an assistant entry, both mentioning the
/// needle word used across the search tests.
fn make_two_entry_session(id: &SessionId, title: &str) -> ChatSessionState {
    let mut session = ChatSessionState::new();
    session.set_session_id(id.clone());
    session.set_title(title.to_owned());
    session.push_entry(ChatEntry::user("the zephyr needle sails home"));
    session.push_entry(ChatEntry::assistant("and the zephyr needle docks"));
    session
}

/// Drains the dirty set using the store primitives — the same chunked,
/// resumable loop the search-index actor runs, with a chunk size large
/// enough to finish each test session in one pass. Returns the number of
/// chunks run.
///
/// Store tests only exercise the store layer; batch isolation and progress
/// reporting belong to the actor and are covered there.
async fn drain(store: &SqliteSessionStore) -> usize {
    // Oversized chunks: store tests exercise single-shot rebuilds; chunked
    // resume semantics belong to the actor tests. Repeats while partial
    // chunks remain, counting sessions that reached their final chunk.
    // Test helper: failures abort the test immediately via expect.
    let mut reindexed = 0;
    for _ in 0..100 {
        let ids = store
            .dirty_session_ids()
            .await
            .expect("dirty session ids read");
        if ids.is_empty() {
            break;
        }
        for id in &ids {
            if store
                .reindex_session_chunk(id, 10_000)
                .await
                .expect("reindex chunk")
            {
                reindexed += 1;
            }
        }
    }
    reindexed
}

#[rstest::rstest]
#[tokio::test]
async fn save_marks_session_dirty_and_reindex_indexes_it() {
    // Given a store with a saved session mentioning a needle word.
    let (_dir, store) = make_store().await;
    let session_id = SessionId::new();
    store
        .save(&make_two_entry_session(&session_id, "sailing").capture_snapshot())
        .await
        .expect("save");

    // When reindexing the dirty set and searching for the needle.
    let reindexed = drain(&store).await;
    let outcome = store
        .search(crate::session_search::SearchParams {
            query: "needle".to_owned(),
            session_ids: Vec::new(),
            roles: Vec::new(),
            since: None,
            until: None,
            limit: 10,
        })
        .await
        .expect("search");

    // Then the session was reindexed and its user+assistant entries match.
    assert_eq!(reindexed, 1);
    assert_eq!(outcome.total_matches, 2);
    assert_eq!(outcome.hits.len(), 2);
    // And the marker is cleared: a second drain finds nothing to do.
    let second = drain(&store).await;
    assert_eq!(second, 0);
}

#[rstest::rstest]
#[tokio::test]
async fn reindex_keeps_walking_past_a_full_chunk_that_dropped_non_searchable_rows() {
    // Given a session whose first chunk is exactly full but holds a
    // `Thinking` entry the parse drops, with the needle just past the
    // boundary — the shape that made a 3,000-entry session stop indexing
    // at 500 and be marked clean.
    let (_dir, store) = make_store().await;
    let session_id = SessionId::new();
    let mut session = ChatSessionState::new();
    session.set_session_id(session_id.clone());
    session.set_title("chunk boundary".to_owned());
    let chunk = crate::search_index_actor::REINDEX_CHUNK;
    for i in 0..(chunk - 1) {
        session.push_entry(ChatEntry::user(format!("filler {i}")));
    }
    session.push_entry(ChatEntry::thinking("not indexed, and not a reason to stop"));
    session.push_entry(ChatEntry::user("the needle sits past the first chunk"));
    store.save(&session.capture_snapshot()).await.expect("save");

    // When the dirty set drains at the production chunk size — the real
    // actor's loop, not the single-shot helper, so the boundary is real.
    let mut chunks = 0;
    while !store
        .reindex_session_chunk(&session_id, chunk)
        .await
        .expect("reindex chunk")
    {
        chunks += 1;
        assert!(chunks < 10, "the walk must reach the end");
    }

    // Then the session is indexed to its end: the needle past the boundary
    // is found, and the marker is cleared because the walk really finished.
    let outcome = store
        .search(crate::session_search::SearchParams {
            query: "needle".to_owned(),
            session_ids: vec![session_id.clone()],
            roles: Vec::new(),
            since: None,
            until: None,
            limit: 10,
        })
        .await
        .expect("search");
    assert_eq!(
        chunks, 1,
        "one full chunk, then the short one that finishes it"
    );
    assert_eq!(
        outcome.total_matches, 1,
        "the entry past the chunk must be indexed"
    );
    assert_eq!(
        store.dirty_session_ids().await.expect("dirty"),
        Vec::<SessionId>::new(),
        "the marker clears only once the walk reached the end"
    );
}

#[rstest::rstest]
#[tokio::test]
async fn reindex_honors_default_field_visibility_via_roles() {
    // Given an indexed session with a tool_result entry.
    let (_dir, store) = make_store().await;
    let session_id = SessionId::new();
    let mut session = make_two_entry_session(&session_id, "tools");
    session.push_entry(ChatEntry::tool_result(
        "t1",
        "grep",
        "needle found in config.toml",
        ToolResultStatus::Success,
    ));
    store.save(&session.capture_snapshot()).await.expect("save");
    drain(&store).await;

    // When searching without a role filter.
    let all = store
        .search(crate::session_search::SearchParams {
            query: "needle".to_owned(),
            session_ids: vec![session_id.clone()],
            roles: Vec::new(),
            since: None,
            until: None,
            limit: 10,
        })
        .await
        .expect("search");
    drain(&store).await;
    let tool_only = store
        .search(crate::session_search::SearchParams {
            query: "needle".to_owned(),
            session_ids: vec![session_id.clone()],
            roles: vec![SearchableRole::ToolResult],
            since: None,
            until: None,
            limit: 10,
        })
        .await
        .expect("search");

    // Then the unfiltered search sees all three entries.
    assert!(all.total_matches >= 3);
    // And the role-filtered search sees only the tool_result.
    assert_eq!(tool_only.total_matches, 1);
    assert_eq!(tool_only.hits[0].role, "tool_result");
}

#[rstest::rstest]
#[tokio::test]
async fn reindex_clears_rows_of_deleted_sessions() {
    // Given a store with an indexed session.
    let (_dir, store) = make_store().await;
    let session_id = SessionId::new();
    store
        .save(&make_two_entry_session(&session_id, "doomed").capture_snapshot())
        .await
        .expect("save");
    drain(&store).await;

    // When deleting the session, marking it dirty, and reindexing.
    store.delete(&session_id).await.expect("delete");
    let reindexed = drain(&store).await;

    // Then the deletion marked it dirty, and its rows are gone.
    assert_eq!(reindexed, 1);
    let outcome = store
        .search(crate::session_search::SearchParams {
            query: "needle".to_owned(),
            session_ids: Vec::new(),
            roles: Vec::new(),
            since: None,
            until: None,
            limit: 10,
        })
        .await
        .expect("search");
    assert_eq!(outcome.total_matches, 0);
}

#[rstest::rstest]
#[tokio::test]
async fn search_reports_per_session_rollup() {
    // Given two indexed sessions both matching the needle.
    let (_dir, store) = make_store().await;
    let a = SessionId::new();
    let b = SessionId::new();
    store
        .save(&make_two_entry_session(&a, "alpha").capture_snapshot())
        .await
        .expect("save a");
    store
        .save(&make_two_entry_session(&b, "beta").capture_snapshot())
        .await
        .expect("save b");
    drain(&store).await;

    // When searching without scope restriction.
    let outcome = store
        .search(crate::session_search::SearchParams {
            query: "needle".to_owned(),
            session_ids: Vec::new(),
            roles: Vec::new(),
            since: None,
            until: None,
            limit: 50,
        })
        .await
        .expect("search");

    // Then both sessions appear in the rollup with their counts.
    assert_eq!(outcome.total_matches, 4);
    let mut counted: Vec<(SessionId, u64)> = outcome.per_session.clone();
    counted.sort();
    let mut expected: Vec<(SessionId, u64)> = vec![(a.clone(), 2), (b.clone(), 2)];
    expected.sort();
    assert_eq!(counted, expected);
}

#[rstest::rstest]
#[tokio::test]
async fn search_limits_hits_but_reports_full_totals() {
    // Given two matching entries in one session.
    let (_dir, store) = make_store().await;
    let session_id = SessionId::new();
    store
        .save(&make_two_entry_session(&session_id, "capped").capture_snapshot())
        .await
        .expect("save");
    drain(&store).await;

    // When searching with a limit of 1.
    let outcome = store
        .search(crate::session_search::SearchParams {
            query: "needle".to_owned(),
            session_ids: Vec::new(),
            roles: Vec::new(),
            since: None,
            until: None,
            limit: 1,
        })
        .await
        .expect("search");

    // Then only one hit is returned but the total is complete.
    assert_eq!(outcome.hits.len(), 1);
    assert_eq!(outcome.total_matches, 2);
    assert_eq!(outcome.per_session, vec![(session_id.clone(), 2)]);
}

#[rstest::rstest]
#[tokio::test]
async fn search_filters_by_session_ids() {
    // Given two indexed sessions.
    let (_dir, store) = make_store().await;
    let a = SessionId::new();
    let b = SessionId::new();
    store
        .save(&make_two_entry_session(&a, "alpha").capture_snapshot())
        .await
        .expect("save a");
    store
        .save(&make_two_entry_session(&b, "beta").capture_snapshot())
        .await
        .expect("save b");
    drain(&store).await;

    // When searching restricted to session b.
    let outcome = store
        .search(crate::session_search::SearchParams {
            query: "needle".to_owned(),
            session_ids: vec![b.clone()],
            roles: Vec::new(),
            since: None,
            until: None,
            limit: 10,
        })
        .await
        .expect("search");

    // Then only session b's entries match.
    assert_eq!(outcome.total_matches, 2);
    assert!(outcome.hits.iter().all(|h| h.session_id == b));
}

#[rstest::rstest]
#[tokio::test]
async fn search_surfaces_fts_syntax_errors_verbatim() {
    // Given an indexed store.
    let (_dir, store) = make_store().await;
    let session_id = SessionId::new();
    store
        .save(&make_two_entry_session(&session_id, "syntax").capture_snapshot())
        .await
        .expect("save");
    drain(&store).await;

    // When running a syntactically invalid MATCH query.
    let result = store
        .search(crate::session_search::SearchParams {
            query: "needle AND".to_owned(),
            session_ids: Vec::new(),
            roles: Vec::new(),
            since: None,
            until: None,
            limit: 10,
        })
        .await;

    // Then the error carries the fts5 message text.
    let report = result.expect_err("invalid query must fail");
    let rendered = format!("{report:?}");
    assert!(
        rendered.contains("fts5"),
        "expected verbatim fts5 error, got: {rendered}"
    );
}

#[rstest::rstest]
#[tokio::test]
async fn search_dates_filter_on_entry_timestamps() {
    // Given an indexed session whose entries are all from now.
    let (_dir, store) = make_store().await;
    let session_id = SessionId::new();
    store
        .save(&make_two_entry_session(&session_id, "dated").capture_snapshot())
        .await
        .expect("save");
    drain(&store).await;

    let until_long_ago = jiff::Timestamp::now() - jiff::Span::new().hours(25);

    // When searching with an `until` bound in the past.
    let outcome = store
        .search(crate::session_search::SearchParams {
            query: "needle".to_owned(),
            session_ids: Vec::new(),
            roles: Vec::new(),
            since: None,
            until: Some(until_long_ago),
            limit: 10,
        })
        .await
        .expect("search");

    // Then nothing matches.
    assert_eq!(outcome.total_matches, 0);
}

#[rstest::rstest]
#[tokio::test]
async fn search_snippets_are_single_line_with_match_markers() {
    // Given an indexed session with a multi-line assistant entry.
    let (_dir, store) = make_store().await;
    let session_id = SessionId::new();
    let mut session = ChatSessionState::new();
    session.set_session_id(session_id.clone());
    session.set_title("snippets".to_owned());
    session.push_entry(ChatEntry::assistant("first line\nneedle on its\nown line"));
    store.save(&session.capture_snapshot()).await.expect("save");
    drain(&store).await;

    // When searching for the needle.
    let outcome = store
        .search(crate::session_search::SearchParams {
            query: "needle".to_owned(),
            session_ids: Vec::new(),
            roles: Vec::new(),
            since: None,
            until: None,
            limit: 10,
        })
        .await
        .expect("search");

    // Then the snippet is a single line with <<>> markers around the match.
    assert_eq!(outcome.hits.len(), 1);
    let snippet = &outcome.hits[0].snippet;
    assert!(
        !snippet.contains('\n'),
        "snippet must be one line: {snippet:?}"
    );
    assert!(
        snippet.contains("<<needle>>"),
        "marker missing: {snippet:?}"
    );
}

#[rstest::rstest]
#[tokio::test]
async fn search_flags_ignored_entries_as_excluded() {
    // Given an indexed session where one entry is user-force-excluded.
    let (_dir, store) = make_store().await;
    let session_id = SessionId::new();
    let mut session = ChatSessionState::new();
    session.set_session_id(session_id.clone());
    session.set_title("excluded".to_owned());
    session.push_entry(ChatEntry::user("in context needle"));
    session.push_entry(
        ChatEntry::user("dropped needle")
            .with_context_override(jinn_core_types::ContextOverride::ForcedExclude),
    );
    store.save(&session.capture_snapshot()).await.expect("save");
    drain(&store).await;

    // When searching.
    let outcome = store
        .search(crate::session_search::SearchParams {
            query: "needle".to_owned(),
            session_ids: Vec::new(),
            roles: Vec::new(),
            since: None,
            until: None,
            limit: 10,
        })
        .await
        .expect("search");

    // Then both entries match but only the excluded one is flagged.
    assert_eq!(outcome.total_matches, 2);
    let mut flagged = 0;
    for hit in &outcome.hits {
        if hit.excluded {
            flagged += 1;
            assert!(hit.snippet.contains("dropped"), "wrong entry flagged");
        }
    }
    assert_eq!(flagged, 1);
}

#[rstest::rstest]
#[tokio::test]
async fn search_does_not_flag_pinned_entries_as_excluded() {
    // Given an indexed session with a pinned (thus in-context) entry.
    let (_dir, store) = make_store().await;
    let session_id = SessionId::new();
    let mut session = ChatSessionState::new();
    session.set_session_id(session_id.clone());
    session.set_title("pinned".to_owned());
    session
        .push_entry(ChatEntry::user("pinned needle").with_pin(jinn_core_types::PinPosition::Top));
    store.save(&session.capture_snapshot()).await.expect("save");
    drain(&store).await;

    // When searching.
    let outcome = store
        .search(crate::session_search::SearchParams {
            query: "needle".to_owned(),
            session_ids: Vec::new(),
            roles: Vec::new(),
            since: None,
            until: None,
            limit: 10,
        })
        .await
        .expect("search");

    // Then the pinned entry matches without the excluded flag.
    assert_eq!(outcome.total_matches, 1);
    assert!(!outcome.hits[0].excluded);
}

#[rstest::rstest]
#[tokio::test]
async fn fetch_window_returns_entries_around_anchor() {
    // Given an indexed session with five entries.
    let (_dir, store) = make_store().await;
    let session_id = SessionId::new();
    let mut session = ChatSessionState::new();
    session.set_session_id(session_id.clone());
    session.set_title("window".to_owned());
    for i in 0..5 {
        session.push_entry(ChatEntry::user(format!("entry {i}")));
    }
    store.save(&session.capture_snapshot()).await.expect("save");

    // When fetching a window of 3 entries anchored at the middle entry.
    let anchor = session.history()[2].id.clone();
    let window = store
        .fetch_window(&session_id, &anchor, 3)
        .await
        .expect("fetch_window")
        .expect("session exists");

    // Then the window has 3 entries starting at the anchor's neighborhood,
    // with live ordinals and total count.
    assert_eq!(window.total_entries, 5);
    assert_eq!(window.entries.len(), 3);
    let ordinals: Vec<usize> = window.entries.iter().map(|e| e.ordinal).collect();
    assert_eq!(ordinals, vec![1, 2, 3]);
}

#[rstest::rstest]
#[tokio::test]
async fn fetch_window_clamps_at_session_start() {
    // Given an indexed session with five entries.
    let (_dir, store) = make_store().await;
    let session_id = SessionId::new();
    let mut session = ChatSessionState::new();
    session.set_session_id(session_id.clone());
    session.set_title("clamp".to_owned());
    for i in 0..5 {
        session.push_entry(ChatEntry::user(format!("entry {i}")));
    }
    store.save(&session.capture_snapshot()).await.expect("save");

    // When fetching a window anchored at the first entry.
    let anchor = session.history()[0].id.clone();
    let window = store
        .fetch_window(&session_id, &anchor, 3)
        .await
        .expect("fetch_window")
        .expect("session exists");

    // Then the window is clamped to the start (no negative ordinals).
    let ordinals: Vec<usize> = window.entries.iter().map(|e| e.ordinal).collect();
    assert_eq!(ordinals, vec![0, 1, 2]);
}

#[rstest::rstest]
#[tokio::test]
async fn fetch_window_errors_for_anchor_in_wrong_session() {
    // Given an indexed session.
    let (_dir, store) = make_store().await;
    let session_id = SessionId::new();
    let mut session = ChatSessionState::new();
    session.set_session_id(session_id.clone());
    session.set_title("solo".to_owned());
    session.push_entry(ChatEntry::user("entry here"));
    store.save(&session.capture_snapshot()).await.expect("save");

    // When fetching a window anchored at an entry from another session.
    let stranger = ChatEntry::user("stranger");
    let result = store.fetch_window(&session_id, &stranger.id, 3).await;

    // Then the call fails with a legible error.
    assert!(result.is_err());
}

#[rstest::rstest]
#[tokio::test]
async fn fetch_window_returns_none_for_missing_session() {
    // Given a store with no such session.
    let (_dir, store) = make_store().await;

    // When fetching by an unknown session id.
    let anchor = ChatEntry::user("x");
    let window = store
        .fetch_window(&SessionId::new(), &anchor.id, 3)
        .await
        .expect("fetch_window");

    // Then no window is returned.
    assert!(window.is_none());
}

#[rstest::rstest]
#[tokio::test]
async fn fetch_tail_returns_last_entries() {
    // Given an indexed session with five entries.
    let (_dir, store) = make_store().await;
    let session_id = SessionId::new();
    let mut session = ChatSessionState::new();
    session.set_session_id(session_id.clone());
    session.set_title("tail".to_owned());
    for i in 0..5 {
        session.push_entry(ChatEntry::user(format!("entry {i}")));
    }
    store.save(&session.capture_snapshot()).await.expect("save");

    // When fetching the tail with a limit of 2.
    let window = store
        .fetch_tail(&session_id, 2)
        .await
        .expect("fetch_tail")
        .expect("session exists");

    // Then the last two entries are returned with live ordinals.
    assert_eq!(window.total_entries, 5);
    let ordinals: Vec<usize> = window.entries.iter().map(|e| e.ordinal).collect();
    assert_eq!(ordinals, vec![3, 4]);
}

#[rstest::rstest]
#[tokio::test]
async fn fetch_tail_marks_excluded_entries() {
    // Given a session whose last entry is user-force-excluded.
    let (_dir, store) = make_store().await;
    let session_id = SessionId::new();
    let mut session = ChatSessionState::new();
    session.set_session_id(session_id.clone());
    session.set_title("flagged".to_owned());
    session.push_entry(ChatEntry::user("kept"));
    session.push_entry(
        ChatEntry::assistant("dropped")
            .with_context_override(jinn_core_types::ContextOverride::ForcedExclude),
    );
    store.save(&session.capture_snapshot()).await.expect("save");

    // When fetching the tail.
    let window = store
        .fetch_tail(&session_id, 10)
        .await
        .expect("fetch_tail")
        .expect("session exists");

    // Then the excluded flag is true only for the dropped entry.
    assert_eq!(window.entries.len(), 2);
    assert!(!window.entries[0].excluded);
    assert!(window.entries[1].excluded);
}

/// A session whose history is `thread` entries around a run of tool
/// chatter — one assistant text, then `loop_len` tool-call/result pairs.
fn session_with_tool_loop(title: &str, thread: usize, loop_len: usize) -> ChatSessionState {
    let mut session = ChatSessionState::new();
    session.set_session_id(SessionId::new());
    session.set_title(title.to_owned());
    for i in 0..thread {
        session.push_entry(ChatEntry::user(format!("question {i}")));
        session.push_entry(ChatEntry::assistant(format!("answer {i}")));
    }
    for i in 0..loop_len {
        session.push_entry(ChatEntry::assistant(format!("let me look, step {i}")));
        session.push_entry(ChatEntry::tool_call(
            format!("call-{i}"),
            "bash",
            "{\"command\":\"ls\"}",
        ));
        session.push_entry(ChatEntry::tool_result(
            format!("call-{i}"),
            "bash",
            "file-a\nfile-b",
            ToolResultStatus::Success,
        ));
        session.push_entry(ChatEntry::thinking(format!("considering step {i}")));
    }
    session
}

#[rstest::rstest]
#[tokio::test]
async fn fetch_view_user_returns_only_user_entries_most_recent_first_page_oldest_first() {
    // Given a session of alternating user and assistant entries.
    let (_dir, store) = make_store().await;
    let session = session_with_tool_loop("users", 5, 0);
    let session_id = session.session_id().clone();
    store.save(&session.capture_snapshot()).await.expect("save");

    // When reading the user view with a limit of 3.
    let window = store
        .fetch_view(&session_id, TranscriptView::User, None, 3)
        .await
        .expect("fetch_view")
        .expect("session exists");

    // Then only user entries come back, the three most recent, oldest first.
    let kinds: Vec<_> = window.entries.iter().map(|e| e.entry.kind_str()).collect();
    assert_eq!(kinds, vec!["user", "user", "user"]);
    let texts: Vec<_> = window.entries.iter().map(|e| e.entry.text()).collect();
    assert_eq!(texts, vec!["question 2", "question 3", "question 4"]);
}

#[rstest::rstest]
#[tokio::test]
async fn fetch_view_conversation_drops_tool_kinds_and_keeps_assistant_text() {
    // Given a session with a tool loop of thinking, calls, and results.
    let (_dir, store) = make_store().await;
    let session = session_with_tool_loop("loop", 1, 5);
    let session_id = session.session_id().clone();
    store.save(&session.capture_snapshot()).await.expect("save");

    // When reading the whole conversation view.
    let window = store
        .fetch_view(&session_id, TranscriptView::Conversation, None, 100)
        .await
        .expect("fetch_view")
        .expect("session exists");

    // Then no tool kind survives and each assistant entry carries only text.
    let kinds: HashSet<&str> = window.entries.iter().map(|e| e.entry.kind_str()).collect();
    assert!(kinds.is_disjoint(&HashSet::from(["tool_call", "tool_result", "thinking"])));
    assert_eq!(
        window
            .entries
            .iter()
            .filter(|e| e.entry.kind_str() == "assistant")
            .count(),
        6
    );
}

#[rstest::rstest]
#[tokio::test]
async fn fetch_view_before_returns_only_entries_older_than_the_anchor() {
    // Given a ten-entry user-only session.
    let (_dir, store) = make_store().await;
    let mut session = ChatSessionState::new();
    session.set_session_id(SessionId::new());
    session.set_title("paged".to_owned());
    for i in 0..10 {
        session.push_entry(ChatEntry::user(format!("entry {i}")));
    }
    let session_id = session.session_id().clone();
    let anchor = session.history()[6].id.clone();
    store.save(&session.capture_snapshot()).await.expect("save");

    // When reading the user view before the seventh entry, four at a time.
    let window = store
        .fetch_view(&session_id, TranscriptView::User, Some(&anchor), 4)
        .await
        .expect("fetch_view")
        .expect("session exists");

    // Then every entry is strictly older than the anchor, oldest first.
    let ordinals: Vec<usize> = window.entries.iter().map(|e| e.ordinal).collect();
    assert_eq!(ordinals, vec![2, 3, 4, 5]);
}

#[rstest::rstest]
#[tokio::test]
async fn fetch_view_conversation_leaves_no_empty_assistant_behind_a_tool_loop() {
    // Given a session where every assistant turn after the first is a bare
    // tool call — the shell the loop rides in — and nothing else.
    let (_dir, store) = make_store().await;
    let mut session = ChatSessionState::new();
    session.set_session_id(SessionId::new());
    session.set_title("shells".to_owned());
    session.push_entry(ChatEntry::user("do it"));
    for i in 0..6 {
        let id = format!("c{i}");
        session.push_entry(ChatEntry::tool_call(id.clone(), "bash", "{}"));
        session.push_entry(ChatEntry::tool_result(
            id,
            "bash",
            "ok",
            ToolResultStatus::Success,
        ));
    }
    session.push_entry(ChatEntry::assistant("done, six steps"));
    let session_id = session.session_id().clone();
    store.save(&session.capture_snapshot()).await.expect("save");

    // When reading the conversation view.
    let window = store
        .fetch_view(&session_id, TranscriptView::Conversation, None, 100)
        .await
        .expect("fetch_view")
        .expect("session exists");

    // Then the thread is the two messages that say something, and the loop
    // leaves no blank assistant line behind it.
    let texts: Vec<String> = window.entries.iter().map(|e| e.entry.text()).collect();
    assert_eq!(texts, vec!["do it", "done, six steps"]);
}

#[rstest::rstest]
#[tokio::test]
async fn fetch_view_skips_a_thousand_entry_tool_loop_in_one_call() {
    // Given a thousand tool-loop entries followed by ten thread entries.
    let (_dir, store) = make_store().await;
    let session = session_with_tool_loop("thousand", 5, 250);
    let session_id = session.session_id().clone();
    let total = session.history().len();
    store.save(&session.capture_snapshot()).await.expect("save");

    // When reading the conversation view with a limit of ten.
    let window = store
        .fetch_view(&session_id, TranscriptView::Conversation, None, 10)
        .await
        .expect("fetch_view")
        .expect("session exists");

    // Then the ten thread entries come back and the header still counts the
    // whole session.
    assert_eq!(window.entries.len(), 10);
    assert_eq!(window.total_entries, total);
    assert!(
        window
            .entries
            .iter()
            .all(|e| e.entry.kind_str() != "tool_call")
    );
}

#[rstest::rstest]
#[tokio::test]
async fn dirty_session_ids_returns_saved_sessions() {
    // Given a store with two saved sessions (saves seed dirty markers).
    let (_dir, store) = make_store().await;
    let a = SessionId::new();
    let b = SessionId::new();
    store
        .save(&make_two_entry_session(&a, "a").capture_snapshot())
        .await
        .expect("save");
    store
        .save(&make_two_entry_session(&b, "b").capture_snapshot())
        .await
        .expect("save");

    // When reading the dirty ids.
    let mut ids = store.dirty_session_ids().await.expect("dirty ids");
    let mut expected = vec![a, b];
    ids.sort();
    expected.sort();

    // Then both saved sessions are pending.
    assert_eq!(ids, expected);
}

#[rstest::rstest]
#[tokio::test]
async fn pending_dirty_count_tracks_markers() {
    // Given a store with one saved session.
    let (_dir, store) = make_store().await;
    let id = SessionId::new();
    store
        .save(&make_two_entry_session(&id, "counted").capture_snapshot())
        .await
        .expect("save");

    // When reading the pending count before and after a drain.
    let before = store.pending_dirty_count().await.expect("count");
    drain(&store).await;
    let after = store.pending_dirty_count().await.expect("count");

    // Then the save left one pending session and the drain cleared it.
    assert_eq!(before, 1);
    assert_eq!(after, 0);
}

#[rstest::rstest]
#[tokio::test]
async fn dirty_session_ids_skips_unparseable_marker() {
    // Given a store whose dirty table holds a corrupt (unparseable) id.
    let (_dir, store) = make_store().await;
    store
        .pool()
        .with_conn(|conn| {
            conn.execute(
                "INSERT INTO fts_dirty(session_id) VALUES ('not-a-uuid')",
                [],
            )
            .map_err(daow::Error::from)
        })
        .await
        .expect("insert corrupt marker");

    // When reading the dirty ids.
    let ids = store.dirty_session_ids().await.expect("dirty ids");

    // Then the corrupt marker is not returned (it could never be reindexed).
    assert_eq!(ids, [] as [jinn_core_types::SessionId; 0]);
}

#[rstest::rstest]
#[tokio::test]
async fn pending_dirty_count_includes_unparseable_marker() {
    // Given a store whose dirty table holds a corrupt (unparseable) id.
    let (_dir, store) = make_store().await;
    store
        .pool()
        .with_conn(|conn| {
            conn.execute(
                "INSERT INTO fts_dirty(session_id) VALUES ('not-a-uuid')",
                [],
            )
            .map_err(daow::Error::from)
        })
        .await
        .expect("insert corrupt marker");

    // When reading the pending count.
    let count = store.pending_dirty_count().await.expect("count");

    // Then the corrupt marker is counted — the queue size reflects reality so
    // the dashboard can surface the stuck row instead of hiding it.
    assert_eq!(count, 1);
}
/// A store holding a saved six-entry session, each entry mentioning "needle".
async fn store_with_six_needle_entries()
-> (jinn_testutil::JinnTempDir, SqliteSessionStore, SessionId) {
    let (dir, store) = make_store().await;
    let id = SessionId::new();
    let mut session = ChatSessionState::new();
    session.set_session_id(id.clone());
    session.set_title("chunked".to_owned());
    for i in 0..6 {
        session.push_entry(ChatEntry::user(format!("entry {i} mentions needle")));
    }
    store.save(&session.capture_snapshot()).await.expect("save");
    (dir, store, id)
}

/// The total match count for a "needle" search across every session.
async fn needle_match_count(store: &SqliteSessionStore) -> u64 {
    store
        .search(crate::session_search::SearchParams {
            query: "needle".to_owned(),
            session_ids: Vec::new(),
            roles: Vec::new(),
            since: None,
            until: None,
            limit: 10,
        })
        .await
        .expect("search")
        .total_matches
}

#[rstest::rstest]
#[tokio::test]
async fn partial_chunk_persists_resume_point() {
    // Given a store with a 6-entry session and chunks of 2.
    let (_dir, store, id) = store_with_six_needle_entries().await;

    // When the first bounded chunk runs.
    let finished = store.reindex_session_chunk(&id, 2).await.expect("chunk 1");

    // Then the session is not finished, its marker stays, and the resume
    // point advanced to 2 — so search finds only the prefix.
    assert!(!finished);
    assert_eq!(store.pending_dirty_count().await.expect("count"), 1);
    assert_eq!(
        needle_match_count(&store).await,
        2,
        "only the indexed prefix is visible"
    );
}

#[rstest::rstest]
#[tokio::test]
async fn next_chunks_finish_a_partially_indexed_session() {
    // Given a store with a 6-entry session whose first chunk of 2 has run.
    let (_dir, store, id) = store_with_six_needle_entries().await;
    store.reindex_session_chunk(&id, 2).await.expect("chunk 1");

    // When the remaining chunks run (2+2+2 = three exactly-full chunks; the
    // final full chunk is followed by an empty one that reports completion).
    assert!(!store.reindex_session_chunk(&id, 2).await.expect("chunk 2"));
    assert!(!store.reindex_session_chunk(&id, 2).await.expect("chunk 3"));
    let finished = store.reindex_session_chunk(&id, 2).await.expect("chunk 4");

    // Then the rebuild completes, the marker clears, and all six entries
    // are searchable.
    assert!(finished);
    assert_eq!(store.pending_dirty_count().await.expect("count"), 0);
    assert_eq!(needle_match_count(&store).await, 6);
}

#[rstest::rstest]
#[tokio::test]
async fn reindex_chunk_on_deleted_session_clears_marker() {
    // Given a dirty marker for a session with no rows (deleted since marked).
    let (_dir, store) = make_store().await;
    let id = SessionId::new();
    let marker = id.to_string();
    store
        .pool()
        .with_conn(move |conn| {
            conn.execute(
                "INSERT INTO fts_dirty(session_id) VALUES (?)",
                rusqlite::params![marker],
            )
            .map_err(daow::Error::from)
        })
        .await
        .expect("mark dirty");

    // When a chunk runs for it.
    let finished = store.reindex_session_chunk(&id, 100).await.expect("chunk");

    // Then the rebuild is trivially finished and the marker cleared.
    assert!(finished);
    assert_eq!(store.pending_dirty_count().await.expect("count"), 0);
}

#[rstest::rstest]
#[tokio::test]
async fn reindex_maps_every_fts_row_in_the_rowid_side_table() {
    // Given a store with an indexed two-entry session.
    let (_dir, store) = make_store().await;
    let session_id = SessionId::new();
    store
        .save(&make_two_entry_session(&session_id, "mapped").capture_snapshot())
        .await
        .expect("save");
    drain(&store).await;

    // When counting FTS rows and map rows for the session.
    let (fts_count, map_count) = fts_and_map_counts(store.pool(), &session_id.to_string()).await;

    // Then the map is exactly as large as the index it mirrors.
    assert!(fts_count > 0, "precondition: the session was indexed");
    assert_eq!(
        map_count, fts_count,
        "one fts_rowids row per session_fts row"
    );
}

#[rstest::rstest]
#[tokio::test]
async fn reindexed_rebuild_replaces_rows_via_rowid_map() {
    // Given an indexed session.
    let (_dir, store) = make_store().await;
    let session_id = SessionId::new();
    let session = make_two_entry_session(&session_id, "rebuild");
    store.save(&session.capture_snapshot()).await.expect("save");
    drain(&store).await;
    let (initial_fts, initial_map) =
        fts_and_map_counts(store.pool(), &session_id.to_string()).await;

    // When the session is saved again (re-marked dirty: a rebuild-from-zero)
    // and reindexed.
    store
        .save(&session.capture_snapshot())
        .await
        .expect("save again");
    drain(&store).await;

    // Then no old row survives the rebuild — every pre-rebuild FTS rowid was
    // deleted, not re-inserted on top of — and the map is consistent.
    let (after_fts, after_map) = fts_and_map_counts(store.pool(), &session_id.to_string()).await;
    assert_eq!(after_fts, initial_fts, "same entry count after rebuild");
    assert_eq!(after_map, initial_map, "map tracks the rebuilt rows");
    let orphan_map_rows: i64 = {
        let sid = session_id.to_string();
        store
            .pool()
            .with_conn(move |conn| {
                conn.query_row(
                    "SELECT COUNT(*) FROM fts_rowids \
                     WHERE session_id = ? AND fts_rowid NOT IN \
                     (SELECT rowid FROM session_fts)",
                    rusqlite::params![sid],
                    |row| row.get(0),
                )
                .map_err(daow::Error::from)
            })
            .await
            .expect("orphan check")
    };
    assert_eq!(orphan_map_rows, 0, "no map row points at a dead FTS rowid");
    // And search still finds the session after the map-mediated rebuild.
    let outcome = store
        .search(crate::session_search::SearchParams {
            query: "needle".to_owned(),
            session_ids: vec![session_id.clone()],
            roles: Vec::new(),
            since: None,
            until: None,
            limit: 10,
        })
        .await
        .expect("search after rebuild");
    assert_eq!(outcome.total_matches, 2, "search works after rebuild");
}

#[rstest::rstest]
#[tokio::test]
async fn reindex_of_never_indexed_session_skips_delete_with_empty_map() {
    // Given a dirty marker for a session that has never been indexed
    // (so fts_rowids has no rows for it) and one saved entry.
    let (_dir, store) = make_store().await;
    let session_id = SessionId::new();
    let mut session = make_two_entry_session(&session_id, "fresh");
    // Save the session first so the marker exists with entries attached,
    // then clear its FTS presence to simulate a never-indexed session.
    store.save(&session.capture_snapshot()).await.expect("save");
    drain(&store).await;
    store
        .pool()
        .with_conn({
            let marker = session_id.to_string();
            move |conn| {
                conn.execute_batch(&format!(
                    "DELETE FROM session_fts WHERE session_id = '{marker}'; \
                     DELETE FROM fts_rowids WHERE session_id = '{marker}';"
                ))
                .map_err(daow::Error::from)
            }
        })
        .await
        .expect("strip index and map");
    // Re-mark the session dirty so a rebuild runs over the empty map.
    store
        .pool()
        .with_conn({
            let marker = session_id.to_string();
            move |conn| {
                conn.execute(
                    "INSERT INTO fts_dirty(session_id) VALUES (?)",
                    rusqlite::params![marker],
                )
                .map_err(daow::Error::from)
            }
        })
        .await
        .expect("re-mark dirty");
    session.set_session_id(session_id.clone());

    // When reindexing the session.
    let finished = store
        .reindex_session_chunk(&session_id, 10_000)
        .await
        .expect("chunk");

    // Then the rebuild succeeds (the empty-map delete was skipped, not
    // attempted as a full scan) and the session is fully indexed again.
    assert!(finished, "single oversized chunk finishes the session");
    let (fts_count, map_count) = fts_and_map_counts(store.pool(), &session_id.to_string()).await;
    assert_eq!(fts_count, 2, "both entries indexed");
    assert_eq!(map_count, 2, "map re-populated");
}

/// Returns the number of `session_fts` and `fts_rowids` rows for `session_id`.
async fn fts_and_map_counts(pool: &daow::Pool, session_id: &str) -> (i64, i64) {
    let sid = session_id.to_owned();
    pool.with_conn(move |conn| {
        let fts: i64 = conn.query_row(
            "SELECT COUNT(*) FROM session_fts WHERE session_id = ?",
            rusqlite::params![sid],
            |row| row.get(0),
        )?;
        let map: i64 = conn.query_row(
            "SELECT COUNT(*) FROM fts_rowids WHERE session_id = ?",
            rusqlite::params![sid],
            |row| row.get(0),
        )?;
        Ok((fts, map))
    })
    .await
    .expect("fts/map counts")
}

#[rstest::rstest]
#[tokio::test]
async fn bot_fields_round_trip_through_save_and_load() {
    // Given a store with a bot session carrying activation, trigger,
    // seed template, and a report.
    let (_dir, store) = make_store().await;
    let session_id = SessionId::new();
    let mut session = ChatSessionState::new_bot(&ChatSessionState::new(), true);
    session.set_session_id(session_id.clone());
    session.set_title("Judge".to_owned());
    session.set_bot_behavior(jinn_bot_msg::BotBehavior::Reset);
    session.set_bot_trigger(jinn_bot_msg::BotTrigger::ParentCompleted);
    session.set_seed_template("check: <prior_report>".to_owned());
    session.append_bot_report("the build was actually green".to_owned());

    // When saving and loading.
    store.save(&session.capture_snapshot()).await.expect("save");
    let snapshot = store
        .load_session(&session_id)
        .await
        .expect("load")
        .expect("should exist");

    // Then every bot field is preserved.
    let metadata = &snapshot.metadata;
    assert_eq!(metadata.origin, jinn_session_msg::SessionOrigin::Bot);
    assert_eq!(metadata.behavior, jinn_bot_msg::BotBehavior::Reset);
    assert_eq!(metadata.trigger, jinn_bot_msg::BotTrigger::ParentCompleted);
    assert_eq!(metadata.seed_template, "check: <prior_report>");
    assert_eq!(metadata.reports.len(), 1);
    assert_eq!(metadata.reports[0].body, "the build was actually green");
    assert_eq!(metadata.reports[0].run, 1);
}

#[rstest::rstest]
#[tokio::test]
async fn entry_model_survives_persist_roundtrip() {
    // Given a session whose entries carry model stamps.
    let (_dir, store) = make_store().await;
    let session_id = SessionId::new();
    let mut session = ChatSessionState::new();
    session.set_session_id(session_id.clone());
    session.set_title("Model Attribution".to_owned());

    let mut routed = ChatEntry::assistant("routed answer");
    routed.restore_model_used(Some("anthropic/claude-sonnet-4.5".to_owned()));
    routed.restore_model_requested(Some("openrouter/auto".to_owned()));
    let mut plain = ChatEntry::assistant("plain answer");
    plain.restore_model_used(Some("openai/gpt-5.1".to_owned()));
    plain.restore_model_requested(Some("openai/gpt-5.1".to_owned()));
    session.push_entry(routed);
    session.push_entry(plain);

    // When saving and loading.
    store.save(&session.capture_snapshot()).await.expect("save");
    let loaded = store
        .load_session(&session_id)
        .await
        .expect("load")
        .expect("should exist");

    // Then both stamps are restored on both entries.
    assert_eq!(loaded.history().len(), 2);
    assert_eq!(
        loaded.history()[0].model_used.as_deref(),
        Some("anthropic/claude-sonnet-4.5")
    );
    assert_eq!(
        loaded.history()[0].model_requested.as_deref(),
        Some("openrouter/auto")
    );
    assert_eq!(
        loaded.history()[1].model_used.as_deref(),
        Some("openai/gpt-5.1")
    );
    assert_eq!(
        loaded.history()[1].model_requested.as_deref(),
        Some("openai/gpt-5.1")
    );
}

#[rstest::rstest]
#[tokio::test]
async fn legacy_row_without_model_loads_as_none() {
    // Given a session saved without any model stamps (as a pre-v29 row).
    let (_dir, store) = make_store().await;
    let session_id = SessionId::new();
    let mut session = ChatSessionState::new();
    session.set_session_id(session_id.clone());
    session.push_entry(ChatEntry::assistant("old answer"));

    // When saving and loading.
    store.save(&session.capture_snapshot()).await.expect("save");
    let loaded = store
        .load_session(&session_id)
        .await
        .expect("load")
        .expect("should exist");

    // Then the entry loads with no model rather than failing.
    assert_eq!(loaded.history()[0].model_used, None);
    assert_eq!(loaded.history()[0].model_requested, None);
}

#[rstest::rstest]
#[tokio::test]
async fn conflicting_save_keeps_stored_model_over_null() {
    // Given a shared entry whose model another session already persisted.
    let (_dir, store) = make_store().await;
    let session_id = SessionId::new();
    let mut session = ChatSessionState::new();
    session.set_session_id(session_id.clone());
    let shared = ChatEntry::user("shared entry");
    let shared_id = shared.id.clone();
    session.push_entry(shared);
    store
        .save(&session.capture_snapshot())
        .await
        .expect("first save");

    // (Seed a persisted model directly, as if another session's save had.)
    store
        .pool()
        .execute(
            "UPDATE entries SET model_used = 'anthropic/claude-sonnet-4.5', \
             model_requested = 'openrouter/auto' WHERE id = ?",
            vec![Box::new(shared_id.to_string())],
        )
        .await
        .expect("seed persisted model");

    // When saving a second session sharing the same entry, but with no model
    // in memory (as a session from before attribution would).
    let other_id = SessionId::new();
    let mut other = ChatSessionState::new();
    other.set_session_id(other_id.clone());
    other.push_entry({
        let mut clone = ChatEntry::user("shared entry");
        clone.id = shared_id.clone();
        clone
    });
    store
        .save(&other.capture_snapshot())
        .await
        .expect("second save");

    // Then the previously persisted model is not clobbered by the NULL.
    let loaded = store
        .load_session(&session_id)
        .await
        .expect("load")
        .expect("should exist");
    assert_eq!(
        loaded.history()[0].model_used.as_deref(),
        Some("anthropic/claude-sonnet-4.5")
    );
    assert_eq!(
        loaded.history()[0].model_requested.as_deref(),
        Some("openrouter/auto")
    );
}

#[rstest::rstest]
#[tokio::test]
async fn setting_in_library_round_trips_through_the_store() {
    // Given a store with one saved session.
    let (_dir, store) = make_store().await;
    let session_id = SessionId::new();
    let session = make_session(&session_id, "Shelved");
    store.save(&session.capture_snapshot()).await.expect("save");

    // When marking it as a library member and reloading.
    store
        .set_in_library(&session_id, true)
        .await
        .expect("set_in_library");
    let snapshot = store
        .load_session(&session_id)
        .await
        .expect("load")
        .expect("should exist");
    let summaries = store.load_summaries().await.expect("summaries");

    // Then the roundtrip preserved the flag on both projections.
    assert!(
        snapshot.metadata.in_library,
        "the flag must survive a save/load roundtrip"
    );
    assert!(summaries[0].in_library, "the summary must carry the flag");
}

#[rstest::rstest]
#[tokio::test]
async fn clearing_in_library_round_trips_through_the_store() {
    // Given a saved session already marked as a library member.
    let (_dir, store) = make_store().await;
    let session_id = SessionId::new();
    let mut session = make_session(&session_id, "Shelved");
    session.set_in_library(true);
    store.save(&session.capture_snapshot()).await.expect("save");

    // When clearing the flag and reloading.
    store
        .set_in_library(&session_id, false)
        .await
        .expect("set_in_library");
    let cleared = store
        .load_session(&session_id)
        .await
        .expect("load")
        .expect("should exist");

    // Then the flag is cleared.
    assert!(!cleared.metadata.in_library);
}

#[rstest::rstest]
#[tokio::test]
async fn summaries_carry_is_bot_for_bots_and_ordinary_sessions() {
    // Given a store holding one bot and one ordinary session.
    let (_dir, store) = make_store().await;
    let bot_id = SessionId::new();
    let mut bot = {
        // A bot of the ordinary session carries `origin == Bot`.
        let parent = make_session(&SessionId::new(), "Parent");
        jinn_session_state::ChatSessionState::new_bot(&parent, true)
    };
    bot.set_session_id(bot_id.clone());
    bot.set_title("Watcher".to_owned());
    let plain_id = SessionId::new();
    let plain = make_session(&plain_id, "Plain");
    store.save(&bot.capture_snapshot()).await.expect("save bot");
    store.save(&plain.capture_snapshot()).await.expect("save");

    // When both summaries are read back.
    let summaries = store.load_summaries().await.expect("summaries");
    let bot_summary = summaries
        .iter()
        .find(|s| s.session_id == bot_id)
        .expect("bot summary");
    let plain_summary = summaries
        .iter()
        .find(|s| s.session_id == plain_id)
        .expect("plain summary");

    // Then only the bot's summary is flagged.
    assert!(bot_summary.is_bot, "the bot's summary must carry is_bot");
    assert!(
        !plain_summary.is_bot,
        "an ordinary session's summary must not"
    );
}

#[rstest::rstest]
#[tokio::test]
async fn is_bot_survives_reloading_the_session() {
    // Given a store holding one saved bot.
    let (_dir, store) = make_store().await;
    let bot_id = SessionId::new();
    let mut bot = {
        // A bot of the ordinary session carries `origin == Bot`.
        let parent = make_session(&SessionId::new(), "Parent");
        jinn_session_state::ChatSessionState::new_bot(&parent, true)
    };
    bot.set_session_id(bot_id.clone());
    bot.set_title("Watcher".to_owned());
    store.save(&bot.capture_snapshot()).await.expect("save bot");

    // When the bot is loaded back.
    let loaded = store
        .load_session(&bot_id)
        .await
        .expect("load")
        .expect("should exist");

    // Then it is still a bot.
    assert!(
        loaded.metadata.origin == jinn_session_msg::SessionOrigin::Bot,
        "the bot must still be a bot after a reload"
    );
}

#[rstest::rstest]
#[tokio::test]
async fn load_summaries_returns_archived_non_members() {
    // Given a store holding one loaded session and one ARCHIVED
    // session, neither in the library.
    let (_dir, store) = make_store().await;
    let loaded_id = SessionId::new();
    let archived_id = SessionId::new();
    store
        .save(&make_session(&loaded_id, "Loaded").capture_snapshot())
        .await
        .expect("save loaded");
    store
        .save(&make_session(&archived_id, "Archived").capture_snapshot())
        .await
        .expect("save archived");
    store
        .set_archived(&archived_id, true)
        .await
        .expect("archive");

    // When loading summaries.
    let summaries = store.load_summaries().await.expect("summaries");

    // Then both sessions return — the archive flag filters nothing
    // (the sessions surface ranks loaded first and serves archived
    // below; exclusion is the library filter's job, not the query's).
    let ids: Vec<_> = summaries.iter().map(|s| s.session_id.clone()).collect();
    assert!(
        ids.contains(&loaded_id) && ids.contains(&archived_id),
        "archived non-members stay in the summaries: {ids:?}"
    );
    assert!(
        summaries
            .iter()
            .find(|s| s.session_id == archived_id)
            .is_some_and(|s| s.session_state == jinn_session_store_msg::SessionState::Archived),
        "the archived row keeps its archived state"
    );
}

#[rstest::rstest]
#[tokio::test]
async fn library_members_returns_archived_members() {
    // Given an ARCHIVED library member.
    let (_dir, store) = make_store().await;
    let member_id = SessionId::new();
    store
        .save(&make_session(&member_id, "Member").capture_snapshot())
        .await
        .expect("save member");
    store
        .set_in_library(&member_id, true)
        .await
        .expect("set library");
    store
        .set_archived(&member_id, true)
        .await
        .expect("archive member");

    // When loading the library membership.
    let members = store.library_members().await.expect("members");

    // Then the archived member returns — the library lists members
    // loaded or archived alike.
    assert_eq!(members.len(), 1, "the archived member lists: {members:?}");
    assert_eq!(members[0].session_id, member_id);
}

#[rstest::rstest]
#[tokio::test]
async fn archive_rows_carry_a_stored_project() {
    // Given a store with a session stamped with a project — which the
    // metadata blob nests as {"path": …, "marker": …}, not a bare string.
    let (dir, store) = make_store().await;
    let session_id = SessionId::new();
    let mut session = ChatSessionState::new();
    session.set_session_id(session_id.clone());
    session.set_title("Projected".to_owned());
    session.push_entry(ChatEntry::user("hello"));
    let expected = dir
        .path
        .join("user/projects/jinn")
        .expect("temp root joins a bare name");
    session.set_project(Some(expected.clone()));

    // When saving and reading the archive rows.
    store.save(&session.capture_snapshot()).await.expect("save");
    let rows = store.load_archive_rows().await.expect("archive rows");

    // Then the project reaches the row — the blob's nested path is the
    // one extracted, not the enclosing object.
    assert_eq!(rows[0].project, Some(expected));
}

#[rstest::rstest]
#[tokio::test]
async fn archive_rows_include_archived_sessions() {
    // Given a store holding one loaded and one archived session.
    let (_dir, store) = make_store().await;
    let loaded_id = SessionId::new();
    store
        .save(&make_session(&loaded_id, "Loaded").capture_snapshot())
        .await
        .expect("save loaded");
    let archived_id = SessionId::new();
    store
        .save(&make_session(&archived_id, "Archived").capture_snapshot())
        .await
        .expect("save archived");
    store
        .set_archived(&archived_id, true)
        .await
        .expect("archive");

    // When reading the archive rows.
    let rows = store.load_archive_rows().await.expect("archive rows");

    // Then both sessions are listed — the archive picker spans the whole
    // store, loaded and archived alike.
    let ids: Vec<SessionId> = rows.into_iter().map(|row| row.session_id).collect();
    assert!(
        ids.contains(&loaded_id) && ids.contains(&archived_id),
        "both sessions list: {ids:?}"
    );
}

#[rstest::rstest]
#[tokio::test]
async fn archive_rows_match_the_full_summary_read() {
    // Given a store with two sessions differing in every summary field —
    // title, parent, archived, library, and project.
    let (dir, store) = make_store().await;
    let parent_id = SessionId::new();
    let child_id = SessionId::new();
    let mut parent = make_session(&parent_id, "Parent");
    parent.set_project(Some(
        dir.path
            .join("user/projects/jinn")
            .expect("temp root joins a bare name"),
    ));
    store
        .save(&parent.capture_snapshot())
        .await
        .expect("save parent");
    let mut child = ChatSessionState::new();
    child.set_session_id(child_id.clone());
    child.set_title("Child".to_owned());
    child.push_entry(ChatEntry::user("hi"));
    child.set_parent_session(parent_id.clone());
    store
        .save(&child.capture_snapshot())
        .await
        .expect("save child");
    store
        .set_archived(&child_id, true)
        .await
        .expect("archive child");
    store
        .set_in_library(&child_id, true)
        .await
        .expect("library child");

    // When reading the same store through the blob-free archive query and
    // through the full summary read.
    let archive = store.load_archive_rows().await.expect("archive rows");
    let full = store.load_summaries().await.expect("summaries");

    // Then the two reads agree on every summary — the fast query skips the
    // blob without changing what a row says.
    let key = |row: &jinn_session_store_msg::SessionSummary| {
        (
            row.session_id.clone(),
            row.title.clone(),
            row.parent_session.clone(),
            row.session_state,
            row.in_library,
            row.is_bot,
            row.project.clone(),
        )
    };
    let archive: Vec<_> = archive.iter().map(key).collect();
    let full: Vec<_> = full.iter().map(key).collect();
    assert_eq!(archive, full);
}

/// A session saved with both storage-policy fields set, in a store rooted
/// at a scratch `sessions.db`, plus the path for a raw column read.
async fn saved_session_with_storage_fields()
-> (jinn_testutil::JinnTempDir, SessionId, SqliteSessionStore) {
    let dir = jinn_testutil::tempdir();
    let store = SqliteSessionStore::new_in(&dir.path).await.expect("store");
    let session_id = SessionId::new();
    let mut session = ChatSessionState::new();
    session.set_session_id(session_id.clone());
    session.mark_interacted();
    session.set_bare_system_prompt(true);
    session.set_endpoint_override(Some("anthropic".to_owned()));
    session.set_decision_model_override(Some("jev".to_owned()));
    session.push_entry(ChatEntry::user("hi"));
    store.save(&session.capture_snapshot()).await.expect("save");
    (dir, session_id, store)
}

/// The raw `metadata` JSON for one row, read straight off the file — the
/// column the store actually writes, not what the API reports back.
fn raw_metadata_json(db_dir: &jinn_testutil::JinnTempDir, id: &SessionId) -> serde_json::Value {
    let conn = rusqlite::Connection::open(db_dir.path.join("sessions.db").expect("db path"))
        .expect("open sessions.db");
    let text: String = conn
        .query_row(
            "SELECT metadata FROM sessions WHERE id = ?1",
            [id.to_string()],
            |row| row.get(0),
        )
        .expect("row present");
    serde_json::from_str(&text).expect("metadata is JSON")
}

#[rstest::rstest]
#[tokio::test]
async fn bare_system_prompt_survives_the_sqlite_column() {
    // Given a session saved with `bare_system_prompt` set.
    let (dir, session_id, store) = saved_session_with_storage_fields().await;

    // When reading the raw metadata blob and reloading through the store.
    let json = raw_metadata_json(&dir, &session_id);
    let reloaded = store
        .load_session(&session_id)
        .await
        .expect("load")
        .expect("session");

    // Then the flag is a real key in the blob, and the reloaded session reports it.
    assert_eq!(json["bare_system_prompt"], serde_json::Value::Bool(true));
    assert!(reloaded.metadata.bare_system_prompt);
}

#[rstest::rstest]
#[tokio::test]
async fn the_routes_model_survives_the_sqlite_column() {
    // Given a session saved on a model, with a route chosen on another.
    let dir = jinn_testutil::tempdir();
    let store = SqliteSessionStore::new_in(&dir.path).await.expect("store");
    let session_id = SessionId::new();
    let session = {
        let mut session = ChatSessionState::new();
        session.set_session_id(session_id.clone());
        session.mark_interacted();
        session.set_model(ModelSelection::Single("openrouter/b/model-b".to_owned()));
        session.set_endpoint_override(Some("foo".to_owned()));
        session.set_model(ModelSelection::Single("openrouter/a/model-a".to_owned()));
        session.push_entry(ChatEntry::user("hi"));
        session
    };
    store.save(&session.capture_snapshot()).await.expect("save");

    // When reading the raw metadata blob and reloading through the store.
    let json = raw_metadata_json(&dir, &session_id);
    let reloaded = store
        .load_session(&session_id)
        .await
        .expect("load")
        .expect("session");

    // Then the owning model is a real key in the blob, and comes back with the tag.
    assert_eq!(
        json["endpoint_override_model"],
        serde_json::Value::String("openrouter/b/model-b".to_owned())
    );
    assert_eq!(
        reloaded.metadata.endpoint_override_model.as_deref(),
        Some("openrouter/b/model-b")
    );
}

#[rstest::rstest]
#[tokio::test]
async fn a_blob_without_the_routes_model_loads_and_treats_the_route_as_the_sessions() {
    // Given a saved row stripped back to the on-disk shape every row written
    // before routes remembered their model has: a tag, no owning model.
    let (dir, session_id, store) = saved_session_with_storage_fields().await;
    {
        let conn = rusqlite::Connection::open(dir.path.join("sessions.db").expect("db path"))
            .expect("open sessions.db");
        conn.execute(
            "UPDATE sessions SET metadata = json_remove(metadata, '$.endpoint_override_model') WHERE id = ?1",
            [session_id.to_string()],
        )
        .expect("strip the key");
    }

    // When loading it and restoring a live session.
    let reloaded = store
        .load_session(&session_id)
        .await
        .expect("load")
        .expect("session");
    let stored_tag = reloaded.metadata.endpoint_override.clone();
    let live = reloaded.restore_live();

    // Then the tag is kept and belongs to the session's own model, so it is
    // in effect there with no migration.
    assert_eq!(stored_tag.as_deref(), Some("anthropic"));
    assert_eq!(
        live.endpoint_override(),
        Some("anthropic"),
        "a pre-change route applies on the session's model"
    );
}

#[rstest::rstest]
#[tokio::test]
async fn endpoint_override_survives_the_sqlite_column() {
    // Given a session saved with an endpoint override.
    let (dir, session_id, store) = saved_session_with_storage_fields().await;

    // When reading the raw metadata blob and reloading through the store.
    let json = raw_metadata_json(&dir, &session_id);
    let reloaded = store
        .load_session(&session_id)
        .await
        .expect("load")
        .expect("session");

    // Then the tag is in the blob, and the reloaded session carries it intact.
    assert_eq!(
        json["endpoint_override"],
        serde_json::Value::String("anthropic".to_owned())
    );
    assert_eq!(
        reloaded.metadata.endpoint_override.as_deref(),
        Some("anthropic")
    );
}

#[rstest::rstest]
#[tokio::test]
async fn a_row_without_the_storage_keys_loads_with_defaults() {
    // Given a saved row stripped back to the on-disk shape every pre-fix
    // row has: neither key present in the blob.
    let (dir, session_id, store) = saved_session_with_storage_fields().await;
    {
        let conn = rusqlite::Connection::open(dir.path.join("sessions.db").expect("db path"))
            .expect("open sessions.db");
        conn.execute(
            "UPDATE sessions SET metadata = json_remove(metadata, '$.bare_system_prompt', '$.endpoint_override', '$.decision_model_override') WHERE id = ?1",
            [session_id.to_string()],
        )
        .expect("strip the keys");
    }

    // When loading it through the store.
    let reloaded = store
        .load_session(&session_id)
        .await
        .expect("load")
        .expect("session");

    // Then it loads without error and every field takes its default —
    // no migration is needed for rows written before the fields existed.
    assert!(!reloaded.metadata.bare_system_prompt);
    assert_eq!(reloaded.metadata.endpoint_override, None);
    assert_eq!(reloaded.metadata.decision_model_override, None);
}

#[rstest::rstest]
#[tokio::test]
async fn decision_model_override_survives_the_sqlite_column() {
    // Given a session saved with a decision model override.
    let (dir, session_id, store) = saved_session_with_storage_fields().await;

    // When reading the raw metadata blob and reloading through the store.
    let json = raw_metadata_json(&dir, &session_id);
    let reloaded = store
        .load_session(&session_id)
        .await
        .expect("load")
        .expect("session");

    // Then the model is in the blob, and the reloaded session carries it.
    assert_eq!(
        json["decision_model_override"],
        serde_json::Value::String("jev".to_owned())
    );
    assert_eq!(
        reloaded.metadata.decision_model_override.as_deref(),
        Some("jev")
    );
}

/// A transcript snapshot of `parent`, taken at `second`, saved.
async fn save_snapshot(
    store: &SqliteSessionStore,
    parent: &SessionId,
    title: &str,
    second: i64,
) -> SessionId {
    let source = {
        let mut session = ChatSessionState::new();
        session.set_session_id(parent.clone());
        session.set_title(title.to_owned());
        session.push_entry(ChatEntry::user("before the rewrite"));
        session.capture_snapshot()
    };
    let mut snapshot = source.snapshot_before_edit(SessionId::new());
    snapshot.metadata.created_at = jiff::Timestamp::from_second(second).expect("fixed second");
    snapshot.metadata.updated_at = snapshot.metadata.created_at;
    let id = snapshot.session_id().clone();
    store.save(&snapshot).await.expect("save snapshot");
    id
}

#[rstest::rstest]
#[tokio::test]
async fn transcript_snapshots_of_a_parent_are_newest_first() {
    // Given a live session with three snapshots, taken in this order.
    let (_dir, store) = make_store().await;
    let parent = SessionId::new();
    store
        .save(&make_session(&parent, "live").capture_snapshot())
        .await
        .expect("save parent");
    let oldest = save_snapshot(&store, &parent, "first", 10).await;
    let middle = save_snapshot(&store, &parent, "second", 20).await;
    let newest = save_snapshot(&store, &parent, "third", 30).await;

    // When the picker's load asks for the parent's snapshots.
    let snapshots = store.transcript_snapshots_of(&parent).await.expect("query");

    // Then every snapshot is returned, newest first.
    let ids: Vec<SessionId> = snapshots.iter().map(|s| s.session_id.clone()).collect();
    assert_eq!(ids, vec![newest, middle, oldest]);
}

#[rstest::rstest]
#[tokio::test]
async fn transcript_snapshots_of_a_parent_exclude_its_forks_and_other_children() {
    // Given a live session with one snapshot and one ordinary fork.
    let (_dir, store) = make_store().await;
    let parent = SessionId::new();
    store
        .save(&make_session(&parent, "live").capture_snapshot())
        .await
        .expect("save parent");
    let snapshot = save_snapshot(&store, &parent, "before", 10).await;
    let fork = store.fork(&parent, 0).await.expect("fork");

    // When the picker's load asks for the parent's snapshots.
    let snapshots = store.transcript_snapshots_of(&parent).await.expect("query");

    // Then only the snapshot is listed: the fork is a session, not a record.
    let ids: Vec<SessionId> = snapshots.iter().map(|s| s.session_id.clone()).collect();
    assert_eq!(ids, vec![snapshot]);
    assert_ne!(ids, vec![fork]);
}

#[rstest::rstest]
#[tokio::test]
async fn transcript_snapshots_of_a_session_with_none_is_empty() {
    // Given a live session that has never been rewritten.
    let (_dir, store) = make_store().await;
    let parent = SessionId::new();
    store
        .save(&make_session(&parent, "live").capture_snapshot())
        .await
        .expect("save parent");

    // When the picker's load asks for its snapshots.
    let snapshots = store.transcript_snapshots_of(&parent).await.expect("query");

    // Then the list is empty, and the picker shows its none-taken marker.
    assert!(snapshots.is_empty());
}

#[rstest::rstest]
#[tokio::test]
async fn summaries_flag_a_transcript_snapshot_and_not_the_session_it_belongs_to() {
    // Given a live session with one snapshot.
    let (_dir, store) = make_store().await;
    let parent = SessionId::new();
    store
        .save(&make_session(&parent, "live").capture_snapshot())
        .await
        .expect("save parent");
    let snapshot = save_snapshot(&store, &parent, "before", 10).await;

    // When the store's summaries are read back.
    let summaries = store.load_summaries().await.expect("summaries");

    // Then only the snapshot's summary is flagged.
    let flagged: Vec<SessionId> = summaries
        .iter()
        .filter(|summary| summary.is_snapshot)
        .map(|summary| summary.session_id.clone())
        .collect();
    assert_eq!(flagged, vec![snapshot]);
}

#[rstest::rstest]
#[tokio::test]
async fn archive_rows_leave_out_transcript_snapshots() {
    // Given an archived live session with one archived snapshot of it.
    let (_dir, store) = make_store().await;
    let parent = SessionId::new();
    let live = make_session(&parent, "live");
    let snapshot_id = SessionId::new();
    let archived = |mut snapshot: jinn_session_state::SessionSnapshot| {
        snapshot.metadata.session_state = jinn_session_store_msg::SessionState::Archived;
        snapshot
    };
    store
        .archive_snapshots(&[archived(live.capture_snapshot())])
        .await
        .expect("archive parent");
    store
        .archive_snapshots(&[archived(
            live.capture_snapshot()
                .snapshot_before_edit(snapshot_id.clone()),
        )])
        .await
        .expect("archive snapshot");

    // When the archive picker's rows are read.
    let rows = store.load_archive_rows().await.expect("archive rows");

    // Then the live session is offered and the snapshot is not.
    let ids: Vec<SessionId> = rows.iter().map(|row| row.session_id.clone()).collect();
    assert!(ids.contains(&parent), "the live session is archivable");
    assert!(
        !ids.contains(&snapshot_id),
        "a snapshot is never an archive row"
    );
}

#[rstest::rstest]
#[tokio::test]
async fn library_members_leave_out_a_transcript_snapshot_marked_as_a_member() {
    // Given a snapshot whose membership flag was somehow set.
    let (_dir, store) = make_store().await;
    let parent = SessionId::new();
    store
        .save(&make_session(&parent, "live").capture_snapshot())
        .await
        .expect("save parent");
    let snapshot_id = save_snapshot(&store, &parent, "before", 10).await;
    let mut snapshot = store
        .load_session(&snapshot_id)
        .await
        .expect("load snapshot")
        .expect("snapshot present");
    snapshot.metadata.in_library = true;
    store.save(&snapshot).await.expect("re-save snapshot");

    // When the Library's members are read.
    let members = store.library_members().await.expect("library members");

    // Then the snapshot is not among them, whatever its flag says.
    let ids: Vec<SessionId> = members.iter().map(|row| row.session_id.clone()).collect();
    assert!(
        !ids.contains(&snapshot_id),
        "a snapshot is never a Library row"
    );
}

#[rstest::rstest]
#[tokio::test]
async fn snapshot_counts_group_every_parents_snapshots_in_one_read() {
    // Given two live sessions, with two snapshots of the first and one of the second.
    let (_dir, store) = make_store().await;
    let a = SessionId::new();
    let b = SessionId::new();
    store
        .save(&make_session(&a, "a").capture_snapshot())
        .await
        .expect("save a");
    store
        .save(&make_session(&b, "b").capture_snapshot())
        .await
        .expect("save b");
    save_snapshot(&store, &a, "a1", 10).await;
    save_snapshot(&store, &a, "a2", 20).await;
    save_snapshot(&store, &b, "b1", 30).await;

    // When the counts are read.
    let counts = store.transcript_snapshot_counts().await.expect("counts");

    // Then each parent is counted once, with all of its snapshots.
    assert_eq!(counts.get(&a), Some(&2));
    assert_eq!(counts.get(&b), Some(&1));
}

#[rstest::rstest]
#[tokio::test]
async fn snapshot_counts_leave_out_a_session_with_none() {
    // Given a live session that has never been rewritten.
    let (_dir, store) = make_store().await;
    let parent = SessionId::new();
    store
        .save(&make_session(&parent, "live").capture_snapshot())
        .await
        .expect("save parent");

    // When the counts are read.
    let counts = store.transcript_snapshot_counts().await.expect("counts");

    // Then the session is absent, not present at zero.
    assert!(!counts.contains_key(&parent));
}

#[rstest::rstest]
#[tokio::test]
async fn snapshot_counts_forget_a_parents_snapshots_once_deleted() {
    // Given a live session with one snapshot, then deleted.
    let (_dir, store) = make_store().await;
    let parent = SessionId::new();
    store
        .save(&make_session(&parent, "live").capture_snapshot())
        .await
        .expect("save parent");
    let snapshot = save_snapshot(&store, &parent, "before", 10).await;
    store.delete(&snapshot).await.expect("delete snapshot");

    // When the counts are read.
    let counts = store.transcript_snapshot_counts().await.expect("counts");

    // Then the parent is absent: a deleted snapshot is no longer counted.
    assert!(!counts.contains_key(&parent));
}

#[rstest::rstest]
#[tokio::test]
async fn scope_all_never_enumerates_a_snapshot() {
    // Given a live session and a transcript snapshot of it, both holding the
    // searched-for text, saved the way a continuation saves a snapshot.
    use jinn_session_state::session_store::SessionStore;
    let (_dir, store) = make_store().await;
    let parent = SessionId::new();
    let mut live = make_session(&parent, "live");
    live.push_entry(ChatEntry::user("needle in the pre-edit history"));
    store
        .save(&live.capture_snapshot())
        .await
        .expect("save live");
    let snapshot_id = save_snapshot(&store, &parent, "live", 10).await;

    // When the scope a search tool enumerates is resolved, exactly as the
    // tool resolves `all`: every summary but the snapshots.
    let summaries = store.load_summaries().await.expect("summaries");
    let enumerated: Vec<SessionId> = summaries
        .iter()
        .filter(|summary| !summary.is_snapshot)
        .map(|summary| summary.session_id.clone())
        .collect();

    // Then the snapshot is not among them, while its parent is.
    assert!(enumerated.contains(&parent));
    assert!(!enumerated.contains(&snapshot_id));
}

// ── Incremental save: a save writes only what changed ─────────────────────
//
// The store diffs the snapshot against the session's stored rows, so these
// tests count rows written with SQLite's `total_changes()` across a save.
// The `sessions` row is upserted on every save — its trigger is what marks
// the session dirty for search — so "zero rows" for the data tables reads as
// exactly one change overall, and "unchanged" is asserted per table.

/// Rows written by a save, split by what wrote them.
///
/// SQLite's `total_changes()` counts every row any statement changed,
/// including rows written by triggers. Upserting the `sessions` row fires
/// `sessions_fts_dirty_upd`, which inserts into `fts_dirty` the first time a
/// session is marked, so a counter that does not separate the two over-reports
/// every save by one. This reads both totals around the save and reports the
/// trigger's contribution separately.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
struct WritesDuringSave {
    /// Every row any statement changed, triggers included.
    all: i64,
    /// Rows the dirty-marking trigger wrote into `fts_dirty`.
    fts_dirty: i64,
}

impl WritesDuringSave {
    /// Rows the save's own statements wrote.
    fn by_save(self) -> i64 {
        self.all - self.fts_dirty
    }
}

/// Reads the two counters a before/after pair is taken from.
pub(super) async fn counters(store: &SqliteSessionStore) -> (i64, i64) {
    store
        .pool()
        .with_conn(|conn| {
            let dirty: i64 =
                conn.query_row("SELECT COUNT(*) FROM fts_dirty", [], |row| row.get(0))?;
            Ok((
                i64::try_from(conn.total_changes()).expect("changes fit i64"),
                dirty,
            ))
        })
        .await
        .expect("counters")
}

/// Runs `save`, returning how many rows it wrote and how many of those the
/// dirty-marking trigger wrote.
async fn save_counting(
    store: &SqliteSessionStore,
    snapshot: &jinn_session_state::SessionSnapshot,
) -> WritesDuringSave {
    let (all_before, dirty_before) = counters(store).await;
    store.save(snapshot).await.expect("save");
    let (all_after, dirty_after) = counters(store).await;
    WritesDuringSave {
        all: all_after - all_before,
        fts_dirty: dirty_after - dirty_before,
    }
}

/// A three-entry session, saved once, with its entry ids in order.
async fn saved_three_entry_session() -> (
    jinn_testutil::JinnTempDir,
    SqliteSessionStore,
    ChatSessionState,
    Vec<jinn_core_types::ChatEntryId>,
) {
    let (dir, store) = make_store().await;
    let session_id = SessionId::new();
    let mut session = ChatSessionState::new();
    session.set_session_id(session_id);
    session.set_title("incremental".to_owned());
    session.push_entry(ChatEntry::user("one"));
    session.push_entry(ChatEntry::assistant("two"));
    session.push_entry(ChatEntry::user("three"));
    let ids: Vec<_> = session
        .history()
        .iter()
        .map(|entry| entry.id.clone())
        .collect();
    store
        .save(&session.capture_snapshot())
        .await
        .expect("baseline");
    (dir, store, session, ids)
}

/// Counts the rows in one of the session's data tables.
async fn count_rows(store: &SqliteSessionStore, sql: &str) -> i64 {
    let sql = sql.to_owned();
    store
        .pool()
        .with_conn(move |conn| {
            let n: i64 = conn.query_row(&sql, [], |row| row.get(0))?;
            Ok(n)
        })
        .await
        .expect("count")
}

#[rstest::rstest]
#[tokio::test]
async fn a_save_of_an_unchanged_session_writes_no_data_rows() {
    // Given a saved session and nothing changed since.
    let (_dir, store, session, _ids) = saved_three_entry_session().await;

    // When the same session is saved again at a new revision.
    let writes = save_counting(&store, &session.capture_snapshot()).await;

    // Then the save's own statements wrote only the session row.
    assert_eq!(
        writes.by_save(),
        1,
        "an unchanged session must write only its sessions row"
    );
}

#[rstest::rstest]
#[tokio::test]
async fn a_save_after_one_new_entry_inserts_only_that_entry() {
    // Given a saved three-entry session.
    let (_dir, store, mut session, _ids) = saved_three_entry_session().await;

    // When one entry is pushed and the session is saved.
    session.push_entry(ChatEntry::user("four"));
    let writes = save_counting(&store, &session.capture_snapshot()).await;

    // Then the save wrote the session row, one entry body, and one junction
    // row — nothing else.
    assert_eq!(
        writes.by_save(),
        3,
        "one new entry must write sessions + entries + session_history only"
    );
}

/// Per-table row counts for one session, for asserting which tables a save
/// touched.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
struct TableRowCounts {
    entries: i64,
    session_history: i64,
    token_ledger: i64,
    entry_blobs: i64,
}

impl TableRowCounts {
    async fn of(store: &SqliteSessionStore, session_id: &SessionId) -> Self {
        let id = session_id.to_string();
        Self {
            entries: count_rows(store, "SELECT COUNT(*) FROM entries").await,
            session_history: count_rows(
                store,
                &format!("SELECT COUNT(*) FROM session_history WHERE session_id = '{id}'"),
            )
            .await,
            token_ledger: count_rows(
                store,
                &format!("SELECT COUNT(*) FROM token_ledger WHERE session_id = '{id}'"),
            )
            .await,
            entry_blobs: count_rows(store, "SELECT COUNT(*) FROM entry_blobs").await,
        }
    }
}

#[rstest::rstest]
#[tokio::test]
async fn a_pin_on_an_old_entry_writes_only_session_history_rows() {
    // Given a saved session.
    let (dir, store, mut session, ids) = saved_three_entry_session().await;
    let session_id = session.session_id().clone();
    let rows_before = TableRowCounts::of(&store, &session_id).await;

    // When the oldest entry is pinned and the session is saved.
    session.pin_entry(&ids[0], jinn_core_types::PinPosition::Top);
    let writes = save_counting(&store, &session.capture_snapshot()).await;

    // Then every write past the session row was a junction-row update: no
    // table gained or lost a row, and the writes are the session row plus
    // one junction row per pinned entry — the pin, and nothing else.
    let written = writes.by_save();
    let pinned = session
        .history()
        .iter()
        .filter(|entry| entry.pin_position.is_some())
        .count() as i64;
    assert!(pinned >= 1, "the fixture must pin at least one entry");
    assert_eq!(
        written,
        1 + pinned,
        "a pin must write the session row and one row per pinned entry"
    );
    assert_eq!(
        TableRowCounts::of(&store, &session_id).await,
        rows_before,
        "a pin must not insert or delete any row"
    );
    drop(dir);
}

#[rstest::rstest]
#[tokio::test]
async fn a_context_override_on_an_old_entry_writes_only_session_history_rows() {
    // Given a saved session.
    let (dir, store, mut session, ids) = saved_three_entry_session().await;
    let session_id = session.session_id().clone();
    let rows_before = TableRowCounts::of(&store, &session_id).await;

    // When the oldest entry is force-excluded and the session is saved.
    session
        .set_entry_context_override_by_id(&ids[0], jinn_core_types::ContextOverride::ForcedExclude);
    let writes = save_counting(&store, &session.capture_snapshot()).await;

    // Then the writes are the session row, one junction row per entry
    // whose override changed, and one body upsert per such entry — the
    // override is recorded in the entry's context history, so its body
    // changes with it. Nothing else is written, and no table gains a row.
    let written = writes.by_save();
    let excluded = session
        .history()
        .iter()
        .filter(|entry| entry.context_override() == jinn_core_types::ContextOverride::ForcedExclude)
        .count() as i64;
    assert!(excluded >= 1, "the fixture must exclude at least one entry");
    assert_eq!(
        written,
        1 + 2 * excluded,
        "an override must write the session row and a junction and body row per excluded entry"
    );
    assert_eq!(
        TableRowCounts::of(&store, &session_id).await,
        rows_before,
        "an override must not insert or delete any row"
    );
    drop(dir);
}

#[rstest::rstest]
#[tokio::test]
async fn an_unchanged_entry_body_is_not_written_on_save() {
    // Given a saved session, with the entry bodies present.
    let (_dir, store, mut session, _ids) = saved_three_entry_session().await;
    let entries_before = count_rows(&store, "SELECT COUNT(*) FROM entries").await;

    // When a save that changes nothing about any entry body runs.
    session.set_title("retitled".to_owned());
    let writes = save_counting(&store, &session.capture_snapshot()).await;

    // Then no `entries` row was written: the table's row count is unchanged
    // and the save's only write was the session row.
    assert_eq!(
        writes.by_save(),
        1,
        "a retitle must write only the sessions row"
    );
    assert_eq!(
        count_rows(&store, "SELECT COUNT(*) FROM entries").await,
        entries_before
    );
}

#[rstest::rstest]
#[tokio::test]
async fn a_finalized_tool_result_body_is_rewritten_in_place() {
    // Given a saved session holding a pending tool result.
    let (_dir, store) = make_store().await;
    let session_id = SessionId::new();
    let mut session = ChatSessionState::new();
    session.set_session_id(session_id.clone());
    session.set_title("pending".to_owned());
    session.push_entry(ChatEntry::user("run it"));
    session.begin_tool_result(
        &jinn_core_types::ToolCallId::from("tc-1"),
        "bash",
        jiff::Timestamp::now(),
    );
    store
        .save(&session.capture_snapshot())
        .await
        .expect("save pending");

    // When the tool result is finalized with real output and saved again.
    session.finalize_tool_result(
        &jinn_core_types::ToolCallId::from("tc-1"),
        "bash",
        "real output",
        true,
        None,
        None,
        None,
    );
    store
        .save(&session.capture_snapshot())
        .await
        .expect("save finalized");

    // Then the stored body carries the finalized content, not the pending one.
    let loaded = store
        .load_session(&session_id)
        .await
        .expect("load")
        .expect("session");
    let jinn_core_types::ChatEntryKind::ToolResult {
        content, status, ..
    } = &loaded.entries[1].kind
    else {
        panic!("the tool result entry should survive");
    };
    assert_eq!(content, "real output");
    assert_eq!(*status, ToolResultStatus::Success);
}

#[rstest::rstest]
#[tokio::test]
async fn removing_entries_mid_session_leaves_dense_in_order_ordinals() {
    // Given a saved five-entry session.
    let (_dir, store) = make_store().await;
    let session_id = SessionId::new();
    let mut session = ChatSessionState::new();
    session.set_session_id(session_id.clone());
    session.set_title("shift".to_owned());
    for text in ["a", "b", "c", "d", "e"] {
        session.push_entry(ChatEntry::user(text));
    }
    let ids: Vec<_> = session
        .history()
        .iter()
        .map(|entry| entry.id.clone())
        .collect();
    store
        .save(&session.capture_snapshot())
        .await
        .expect("baseline");

    // When the middle entries are removed, as a self-edit adoption does by
    // replacing the history, so every later ordinal shifts down.
    let kept: Vec<ChatEntry> = session
        .history()
        .iter()
        .filter(|entry| entry.id == ids[0] || entry.id == ids[4])
        .cloned()
        .collect();
    session.restore_history(kept);
    store
        .save(&session.capture_snapshot())
        .await
        .expect("save shifted");

    // Then the stored ordinals are dense, in history order, and the removed
    // entries' junction rows are gone.
    let stored: Vec<(String, i64)> = {
        let session_id = session_id.to_string();
        store
            .pool()
            .with_conn(move |conn| {
                let mut stmt = conn.prepare(
                    "SELECT entry_id, ordinal FROM session_history WHERE session_id = ? ORDER BY ordinal",
                )?;
                let rows = stmt.query_map([session_id], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
                })?;
                Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
            })
            .await
            .expect("ordinals")
    };
    assert_eq!(
        stored,
        vec![(ids[0].to_string(), 0), (ids[4].to_string(), 1)],
        "ordinals must be dense after a removal"
    );
}

#[rstest::rstest]
#[tokio::test]
async fn a_reload_then_save_writes_no_data_rows() {
    // Given a saved session that is loaded back from the store, as after a
    // restart, so no in-memory state from the save survives.
    let (_dir, store) = make_store().await;
    let session_id = SessionId::new();
    let mut session = ChatSessionState::new();
    session.set_session_id(session_id.clone());
    session.set_title("restart".to_owned());
    session.push_entry(ChatEntry::user("kept"));
    session.push_token_record(token_record(10, 5));
    store
        .save(&session.capture_snapshot())
        .await
        .expect("baseline");

    // A session rebuilt from storage resumes its capture numbering above the
    // revision the store already accepted, or its next save is refused as
    // stale — the load path's standing rule.
    let floor = store
        .last_accepted_revision(&session_id)
        .await
        .expect("floor");
    let mut reloaded = ChatSessionState::new();
    reloaded.set_core(
        store
            .load_session(&session_id)
            .await
            .expect("load")
            .expect("session")
            .into_core_resuming_after(floor),
    );
    // When the reloaded session is saved unchanged.
    let writes = save_counting(&store, &reloaded.capture_snapshot()).await;

    // Then only the session row was written — the diff is against the disk,
    // not against in-memory state that a restart discarded.
    assert_eq!(
        writes.by_save(),
        1,
        "a reloaded session must not rewrite its rows"
    );
}

#[rstest::rstest]
#[tokio::test]
async fn a_new_token_record_inserts_exactly_one_row() {
    // Given a saved session whose last token record is a placeholder.
    let (_dir, store) = make_store().await;
    let session_id = SessionId::new();
    let mut session = ChatSessionState::new();
    session.set_session_id(session_id.clone());
    session.set_title("ledger".to_owned());
    session.push_entry(ChatEntry::user("hi"));
    session.push_token_record(token_record(100, 0));
    store
        .save(&session.capture_snapshot())
        .await
        .expect("baseline");

    // When a second token record is pushed and saved.
    session.push_token_record(token_record(100, 42));
    let writes = save_counting(&store, &session.capture_snapshot()).await;

    // Then exactly one ledger row was written — the new record — and the
    // ledger holds two rows, not a duplicate of the first.
    assert_eq!(
        writes.by_save(),
        2,
        "a new token record must insert exactly one row"
    );
    assert_eq!(
        count_rows(
            &store,
            &format!("SELECT COUNT(*) FROM token_ledger WHERE session_id = '{session_id}'")
        )
        .await,
        2
    );
}
