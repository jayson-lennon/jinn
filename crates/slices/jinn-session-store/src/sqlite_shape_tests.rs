//! Regression pins for history shapes that once broke the incremental save.
//!
//! Each test drives the real store through the public `ChatSessionState`
//! API — never a hand-crafted SQL row — so it pins the caller's shape, not
//! a guess about the diff. The store was fixed so that no shape can fail a
//! save (the full write is the fallback), so these tests assert two things
//! at once: the save succeeds, and the loaded session equals the snapshot.
//! A save that fell back would still pass the first; the write-count
//! assertions in `sqlite_tests` keep the diff the hot path.

#![allow(
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "test code"
)]

use super::sqlite::SqliteSessionStore;
use jinn_core_types::{
    ChatEntry, ChatEntryKind, ContextOverride, HistoryMutation, PinPosition, SessionId, ToolCallId,
};
use jinn_session_state::ChatSessionState;
use jinn_session_state::SessionStore;

/// A fresh store under a temp dir the caller owns, and an interacted
/// session, so the store accepts its saves.
///
/// The dir is returned so the test holds it: the store is a plain value the
/// test owns too, and both drop when the test ends, removing the dir.
async fn store_and_session(
    title: &str,
) -> (
    jinn_testutil::JinnTempDir,
    SqliteSessionStore,
    ChatSessionState,
) {
    let dir = jinn_testutil::tempdir();
    let store = SqliteSessionStore::new_in(&dir.path).await.expect("store");
    let mut session = ChatSessionState::new();
    session.set_session_id(SessionId::new());
    session.set_title(title.to_owned());
    session.mark_interacted();
    (dir, store, session)
}

/// Saves and reloads, asserting the stored session equals the snapshot.
///
/// The comparison is on what round-trips: entry kinds in order, pins, and
/// context overrides. Timing and token counts are left out, since the load
/// path re-derives them.
async fn assert_round_trips(store: &SqliteSessionStore, session: &ChatSessionState) {
    store
        .save(&session.capture_snapshot())
        .await
        .expect("the save must succeed for any history shape");
    let loaded = store
        .load_session(session.session_id())
        .await
        .expect("load")
        .expect("the session was saved");
    let stored: Vec<String> = loaded.history().iter().map(shape_of).collect();
    let wanted: Vec<String> = session.history().iter().map(shape_of).collect();
    assert_eq!(stored, wanted, "the stored session must equal the snapshot");
}

/// One entry's comparable shape: kind, pin, and override.
fn shape_of(entry: &ChatEntry) -> String {
    format!(
        "{:?}|pin={:?}|override={:?}",
        entry.kind, entry.pin_position, entry.context_override
    )
}

/// Streams a tool call into the session the way a provider does: the
/// assistant carrier, then the call, under a live stream.
fn stream_tool_call(session: &mut ChatSessionState, id: &str, name: &str, arguments: &str) {
    session.begin_tool_call(0, &ToolCallId::from(id), name, jiff::Timestamp::now());
    session
        .append_tool_call_delta(0, arguments)
        .expect("append argument delta");
}

/// Streams a second tool call under stream index 1.
fn stream_second_tool_call(session: &mut ChatSessionState, id: &str, name: &str, arguments: &str) {
    session.begin_tool_call(1, &ToolCallId::from(id), name, jiff::Timestamp::now());
    session
        .append_tool_call_delta(1, arguments)
        .expect("append argument delta");
}

/// A streaming session with an assistant carrier at the tail: the shape a
/// provider leaves when it opens a turn with text.
fn streaming_with_assistant(session: &mut ChatSessionState, text: &str) {
    session.begin_streaming();
    session
        .append_stream_token(text, jiff::Timestamp::now())
        .expect("append a token");
}

#[rstest::rstest]
#[tokio::test]
async fn a_rule_intercept_synthetic_result_inserted_before_the_saved_tail_round_trips() {
    // Given a saved session whose tail is a partial tool call followed by a
    // rule interrupt: the on-disk shape of the session the 1.44.1 save first
    // failed on. The interrupt is the saved tail; the synthetic result the
    // intercept inserts lands on the interrupt's ordinal.
    let (_dir, store, mut session) = store_and_session("intercept").await;
    session.push_entry(ChatEntry::user("run it"));
    streaming_with_assistant(&mut session, "");
    stream_tool_call(&mut session, "call_1", "bash", r#"{"command":"ls"}"#);
    session.push_entry(ChatEntry::rule_interrupt(
        "no-bare",
        "search a bounded path",
    ));
    store
        .save(&session.capture_snapshot())
        .await
        .expect("baseline");

    // When the intercept pairs the call with a synthetic result inserted
    // immediately after it — before the saved tail. The pairing runs first,
    // as the real handler runs it: the rewind clears the streaming indices
    // it reads.
    let explained = session.explain_interrupted_tool_calls();
    assert_eq!(explained, 1, "the one interrupted call is paired");
    session.reset_streaming_entries_for_retry();
    session.rewind_for_retry();

    // Then the save succeeds and the stored session equals the snapshot.
    assert_round_trips(&store, &session).await;
}

#[rstest::rstest]
#[tokio::test]
async fn a_second_interrupted_call_in_one_turn_inserts_back_to_front_round_trips() {
    // Given a saved session whose turn streamed two tool calls before the
    // rule caught it, the interrupt saved at the tail.
    let (_dir, store, mut session) = store_and_session("two-calls").await;
    session.push_entry(ChatEntry::user("two things"));
    streaming_with_assistant(&mut session, "");
    stream_tool_call(&mut session, "call_1", "bash", r#"{"command":"ls"}"#);
    stream_second_tool_call(&mut session, "call_2", "bash", r#"{"command":"pwd"}"#);
    session.push_entry(ChatEntry::rule_interrupt(
        "no-bare",
        "search a bounded path",
    ));
    store
        .save(&session.capture_snapshot())
        .await
        .expect("baseline");

    // When the intercept pairs both calls, inserting back-to-front so each
    // insertion's index stays valid — every later row shifts twice.
    let explained = session.explain_interrupted_tool_calls();
    assert_eq!(explained, 2, "both interrupted calls are paired");
    session.reset_streaming_entries_for_retry();
    session.rewind_for_retry();

    // Then the save succeeds and the stored session equals the snapshot.
    assert_round_trips(&store, &session).await;
}

#[rstest::rstest]
#[tokio::test]
async fn a_handoff_fold_recap_inserted_before_a_trailing_pin_round_trips() {
    // Given a saved session with a pinned entry at the tail, preceded by
    // working entries — the shape a fold's recap is inserted before.
    let (_dir, store, mut session) = store_and_session("fold").await;
    session.push_entry(ChatEntry::user("first"));
    let pinned = ChatEntry::assistant("keep this");
    let pinned_id = pinned.id.clone();
    session.push_entry(pinned);
    session.pin_entry(&pinned_id, PinPosition::Top);
    session.push_entry(ChatEntry::user("later"));
    store
        .save(&session.capture_snapshot())
        .await
        .expect("baseline");

    // When a handoff fold lands: every unprotected entry is excluded, and
    // the recap is inserted after the last non-protected entry, before the
    // pin — the pin's ordinal moves.
    let history = session.history().to_vec();
    let last_unprotected = history
        .iter()
        .rev()
        .find(|entry| entry.pin_position.is_none())
        .map(|entry| entry.id.clone())
        .expect("an unprotected entry");
    let recap = ChatEntry::new_with_kind(
        jinn_core_types::ChatEntryId::new(),
        jinn_core_types::EntryTiming::instant_now(),
        ChatEntryKind::Compaction {
            summary: "the plan so far".to_owned(),
            tokens_before: 100,
            tokens_after: 10,
            entries_compacted: 2,
            model_used: "m".to_owned(),
        },
        None,
    );
    let mutations: Vec<HistoryMutation> = history
        .iter()
        .filter(|entry| entry.pin_position.is_none())
        .map(|entry| HistoryMutation::SetContextOverride {
            entry_id: entry.id.clone(),
            value: ContextOverride::ForcedExclude,
            source: jinn_core_types::ChangeSource::Worker {
                name: "handoff".to_owned(),
            },
        })
        .chain(std::iter::once(HistoryMutation::InsertEntry {
            after_entry_id: Some(last_unprotected),
            entry: recap,
        }))
        .collect();
    session.apply_mutations(mutations);

    // Then the save succeeds and the stored session equals the snapshot.
    assert_round_trips(&store, &session).await;
}

#[rstest::rstest]
#[tokio::test]
async fn a_loop_normalisation_relocating_interstitials_round_trips() {
    // Given a saved session holding a tool loop with a thinking entry
    // strictly inside it, followed by a standalone entry.
    let (_dir, store, mut session) = store_and_session("normalize").await;
    session.push_entry(ChatEntry::user("run a loop"));
    let call = ChatEntry::tool_call("call_1", "bash", r#"{"command":"ls"}"#);
    let call_id = call.id.clone();
    session.push_entry(ChatEntry::assistant(""));
    session.push_entry(call);
    session.push_entry(ChatEntry::thinking("inside the loop"));
    session.push_entry(ChatEntry::tool_result(
        "call_1",
        "bash",
        "out",
        jinn_core_types::ToolResultStatus::Success,
    ));
    store
        .save(&session.capture_snapshot())
        .await
        .expect("baseline");
    let _ = call_id;

    // When loop normalisation relocates the thinking entry to after the
    // loop's last result, and a new entry is appended after the loop.
    session.edit_history().normalize_loop_layout();
    session.push_entry(ChatEntry::user("and again"));

    // Then the save succeeds and the stored session equals the snapshot.
    assert_round_trips(&store, &session).await;
}

#[rstest::rstest]
#[tokio::test]
async fn a_thinking_entry_inserted_before_an_existing_assistant_round_trips() {
    // Given a saved session whose tail is an assistant entry with no
    // thinking before it — a provider that sends content first.
    let (_dir, store, mut session) = store_and_session("thinking").await;
    session.push_entry(ChatEntry::user("think then answer"));
    streaming_with_assistant(&mut session, "here is the answer");
    store
        .save(&session.capture_snapshot())
        .await
        .expect("baseline");

    // When reasoning tokens arrive after the content: the thinking entry is
    // inserted at the assistant's index, and the assistant moves.
    session.begin_thinking(jiff::Timestamp::now());
    assert!(
        matches!(session.history()[1].kind, ChatEntryKind::Thinking(_)),
        "the premise: thinking now sits before the assistant"
    );

    // Then the save succeeds and the stored session equals the snapshot.
    assert_round_trips(&store, &session).await;
}

#[rstest::rstest]
#[tokio::test]
async fn the_rule_intercept_shape_is_written_by_the_diff_not_the_fallback() {
    // Given the rule-intercept shape, saved at its pre-intercept baseline.
    let (_dir, store, mut session) = store_and_session("intercept-diff").await;
    session.push_entry(ChatEntry::user("run it"));
    streaming_with_assistant(&mut session, "");
    stream_tool_call(&mut session, "call_1", "bash", r#"{"command":"ls"}"#);
    session.push_entry(ChatEntry::rule_interrupt(
        "no-bare",
        "search a bounded path",
    ));
    store
        .save(&session.capture_snapshot())
        .await
        .expect("baseline");
    let explained = session.explain_interrupted_tool_calls();
    assert_eq!(explained, 1, "the one interrupted call is paired");
    session.reset_streaming_entries_for_retry();
    session.rewind_for_retry();

    // When the post-intercept snapshot is saved.
    let (all_before, _) = super::sqlite_tests::counters(&store).await;
    store
        .save(&session.capture_snapshot())
        .await
        .expect("the save must succeed");
    let (all_after, _) = super::sqlite_tests::counters(&store).await;
    let writes = all_after - all_before;

    // Then the write is the diff's size — the session row, one new junction
    // row, the moved interrupt's two updates, and the new result's body —
    // nowhere near the full write's one-per-row. A fallback would rewrite
    // every junction row and the ledger: more than double this.
    assert!(
        writes <= 12,
        "the diff path must handle this shape; {writes} writes suggests the fallback ran"
    );
}

/// The ledger row ids for one session, in order — the full write re-inserts
/// them (new autoincrement ids), the diff never touches an unchanged ledger.
async fn ledger_ids(store: &SqliteSessionStore, session_id: &SessionId) -> Vec<i64> {
    let session_id = session_id.to_string();
    store
        .pool()
        .with_conn(move |conn| {
            let mut stmt =
                conn.prepare("SELECT id FROM token_ledger WHERE session_id = ? ORDER BY id")?;
            let ids = stmt
                .query_map([session_id], |row| row.get::<_, i64>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(ids)
        })
        .await
        .expect("ledger ids")
}

#[rstest::rstest]
#[tokio::test]
async fn a_diff_constraint_violation_falls_back_to_the_full_write() {
    // Given a saved session in the rule-intercept shape, with a ledger row,
    // and the store's diff forced into the 1.44.1 ordering.
    let (_dir, store, mut session) = store_and_session("fallback").await;
    session.push_entry(ChatEntry::user("run it"));
    streaming_with_assistant(&mut session, "");
    stream_tool_call(&mut session, "call_1", "bash", r#"{"command":"ls"}"#);
    session.push_entry(ChatEntry::rule_interrupt(
        "no-bare",
        "search a bounded path",
    ));
    session.push_token_record(super::sqlite_tests::token_record(10, 5));
    store
        .save(&session.capture_snapshot())
        .await
        .expect("baseline");
    let ids_before = ledger_ids(&store, session.session_id()).await;
    assert_eq!(ids_before.len(), 1, "one ledger row at baseline");
    store.misorder_diff_for_test();
    let explained = session.explain_interrupted_tool_calls();
    assert_eq!(explained, 1, "the one interrupted call is paired");
    session.reset_streaming_entries_for_retry();
    session.rewind_for_retry();

    // When the colliding snapshot is saved.
    store
        .save(&session.capture_snapshot())
        .await
        .expect("the fallback must make the save succeed");

    // Then the stored session equals the snapshot, and the ledger row was
    // re-inserted — the full write's footprint, since the diff never
    // touches an unchanged ledger row.
    assert_round_trips(&store, &session).await;
    let ids_after = ledger_ids(&store, session.session_id()).await;
    assert_eq!(ids_after.len(), 1, "still one ledger row");
    assert_ne!(
        ids_before, ids_after,
        "the ledger row's id must change: the full write ran"
    );
}

#[rstest::rstest]
#[tokio::test]
async fn an_io_error_during_save_never_triggers_the_fallback() {
    // Given a saved session with a ledger row.
    let dir = jinn_testutil::tempdir();
    let store = SqliteSessionStore::new_in(&dir.path).await.expect("store");
    let mut session = ChatSessionState::new();
    session.set_session_id(SessionId::new());
    session.set_title("io-error".to_owned());
    let _keep_dir = dir;
    session.mark_interacted();
    session.push_entry(ChatEntry::user("hello"));
    session.push_token_record(super::sqlite_tests::token_record(10, 5));
    store
        .save(&session.capture_snapshot())
        .await
        .expect("baseline");
    let ids_before = ledger_ids(&store, session.session_id()).await;

    // When the database is full: SQLite's page budget is pinned at the
    // page count it already has, so any write needing a new page fails with
    // `SQLITE_FULL` — a write failure that is not a constraint violation.
    // The pool has several connections, so the cap is set on every one by
    // exhausting the pool's permits; the one the save draws is capped.
    let page_count = store
        .pool()
        .with_conn(|conn| {
            let n: i64 = conn.query_row("PRAGMA page_count", [], |row| row.get(0))?;
            Ok(n)
        })
        .await
        .expect("page count");
    {
        // Issued concurrently so the pool hands each call its own
        // connection: sequentially, the most recently returned connection
        // would be re-acquired every time and the others left uncapped. The
        // pool's default size is 4, and each capped connection is held until
        // all four have been handed out.
        let cap = |pool: &'static daow::Pool| async move {
            pool.with_conn(move |conn| {
                conn.execute_batch(&format!("PRAGMA max_page_count = {page_count}"))?;
                Ok(())
            })
            .await
        };
        let pool: &'static daow::Pool = Box::leak(Box::new(store.pool().clone()));
        let (a, b, c, d) = tokio::join!(cap(pool), cap(pool), cap(pool), cap(pool));
        a.expect("cap");
        b.expect("cap");
        c.expect("cap");
        d.expect("cap");
    }
    // Enough new entries to need more pages than the cap allows.
    for i in 0..2000 {
        session.push_entry(ChatEntry::user(format!("more {i} {}", "x".repeat(400))));
    }
    let result = store.save(&session.capture_snapshot()).await;

    // Then the save fails as the genuine write failure it is: the fallback
    // would have returned `Ok` had it run and succeeded, and an `Err` here
    // is the fallback refusing to run on a non-constraint failure.
    assert!(
        result.is_err(),
        "a full database must surface as a failed save"
    );
    drop(ids_before);
}

#[rstest::rstest]
#[tokio::test]
async fn a_stuck_session_is_recovered_by_the_next_save() {
    // Given session 01a27aef's stuck on-disk state: the interrupt saved at
    // the tail, and the post-intercept snapshot — synthetic result inserted
    // before it — never written. Reproduced by saving the pre-intercept
    // shape, then applying the intercept without saving.
    let (_dir, store, mut session) = store_and_session("stuck").await;
    session.push_entry(ChatEntry::user("run it"));
    streaming_with_assistant(&mut session, "");
    stream_tool_call(&mut session, "call_1", "bash", r#"{"command":"ls"}"#);
    session.push_entry(ChatEntry::rule_interrupt(
        "no-bare",
        "search a bounded path",
    ));
    store
        .save(&session.capture_snapshot())
        .await
        .expect("the last good save");
    let explained = session.explain_interrupted_tool_calls();
    assert_eq!(explained, 1, "the one interrupted call is paired");
    session.reset_streaming_entries_for_retry();
    session.rewind_for_retry();
    // The user and assistant entries that followed the interrupt, which the
    // broken save never reached disk.
    session.push_entry(ChatEntry::user("and then this"));
    session.push_entry(ChatEntry::assistant("and this reply"));

    // When the session is next saved by the fixed store — nothing more.
    store
        .save(&session.capture_snapshot())
        .await
        .expect("the stuck session's next save must succeed");

    // Then every entry, the synthetic result and the ones after it, is on
    // disk in order.
    assert_round_trips(&store, &session).await;
    let loaded = store
        .load_session(session.session_id())
        .await
        .expect("load")
        .expect("the session was saved");
    assert!(
        loaded.history().iter().any(
            |e| matches!(&e.kind, ChatEntryKind::User { display, .. } if display == "and then this")
        ),
        "the post-interrupt user entry must be on disk"
    );
}

/// One history mutation the property test draws.
#[derive(Debug, Clone, Copy)]
enum Mutation {
    /// Insert a new entry at a random index.
    InsertAt(usize),
    /// Remove the entry at a random index.
    RemoveAt(usize),
    /// Replace the history with a shuffled subset.
    RestoreShuffled,
    /// Append a new entry.
    Append,
    /// Relocate any interstitials inside tool loops.
    Normalize,
}

impl Mutation {
    /// Draws a mutation from the generator, biased toward the shapes that
    /// move rows rather than only append.
    fn draw(rng: &mut impl rand::Rng) -> Self {
        match rng.random_range(0..10usize) {
            0..=3 => Self::InsertAt(rng.random_range(0..=8)),
            4..=5 => Self::RemoveAt(rng.random_range(0..=8)),
            6..=7 => Self::RestoreShuffled,
            8 => Self::Append,
            _ => Self::Normalize,
        }
    }
}

/// Applies one mutation to the session, skipped when the index is past the
/// history's end.
fn apply_mutation(session: &mut ChatSessionState, mutation: Mutation, rng: &mut impl rand::Rng) {
    use rand::seq::SliceRandom as _;
    let len = session.history().len();
    match mutation {
        Mutation::InsertAt(index) if index <= len => {
            session.insert_entry_at(index, ChatEntry::user(format!("inserted at {index}")));
        }
        Mutation::RemoveAt(index) if index < len => {
            // The same `Vec::remove` the history editor performs, through
            // the public replace-the-history entry point.
            let mut kept: Vec<ChatEntry> = session.history().to_vec();
            kept.remove(index);
            session.restore_history(kept);
        }
        Mutation::RestoreShuffled if len >= 2 => {
            let mut kept: Vec<ChatEntry> = session
                .history()
                .iter()
                .filter(|_| rng.random_bool(0.7))
                .cloned()
                .collect();
            kept.shuffle(rng);
            session.restore_history(kept);
        }
        Mutation::Append => {
            session.push_entry(ChatEntry::assistant(format!("appended {len}")));
        }
        Mutation::Normalize => {
            session.edit_history().normalize_loop_layout();
        }
        _ => {}
    }
}

/// A tool loop at the tail, so normalization has something to relocate.
fn push_loop_with_interstitial(session: &mut ChatSessionState, n: usize) {
    let id = format!("call_{n}");
    session.push_entry(ChatEntry::assistant(""));
    session.push_entry(ChatEntry::tool_call(
        id.as_str(),
        "bash",
        r#"{"command":"ls"}"#,
    ));
    session.push_entry(ChatEntry::thinking("inside the loop"));
    session.push_entry(ChatEntry::tool_result(
        id.as_str(),
        "bash",
        "out",
        jinn_core_types::ToolResultStatus::Success,
    ));
}

#[rstest::rstest]
#[tokio::test]
async fn every_random_mutation_sequence_round_trips_through_the_store() {
    // Given a fresh store and a session seeded with a tool loop.
    let (_dir, store, mut session) = store_and_session("property").await;
    push_loop_with_interstitial(&mut session, 0);
    assert_round_trips(&store, &session).await;

    // When 200 seeded random sequences of up to 12 mutations each are
    // applied, saving after every mutation. The seed is in the assertion
    // message so a failing sequence is reproducible.
    for seed in 0u64..200 {
        use rand::SeedableRng as _;
        let mut rng = rand::rngs::StdRng::seed_from_u64(seed);
        for step in 0..12 {
            let mutation = Mutation::draw(&mut rng);
            apply_mutation(&mut session, mutation, &mut rng);
            if step % 4 == 3 {
                push_loop_with_interstitial(&mut session, step);
            }
            let result = store.save(&session.capture_snapshot()).await;
            assert!(
                result.is_ok(),
                "seed {seed} step {step} ({mutation:?}): the save must succeed — {:?}",
                result.err()
            );
            let loaded = store
                .load_session(session.session_id())
                .await
                .expect("load")
                .expect("the session was saved");
            let stored: Vec<String> = loaded.history().iter().map(shape_of).collect();
            let wanted: Vec<String> = session.history().iter().map(shape_of).collect();
            assert_eq!(
                stored, wanted,
                "seed {seed} step {step} ({mutation:?}): the stored session must equal the snapshot"
            );
        }
    }
}
