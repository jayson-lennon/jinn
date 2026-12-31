//! Tests for the `session_fetch` tool.

#![allow(
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::indexing_slicing,
    reason = "test code"
)]

use marked_path::{Absolute, MarkedPathAccess as _, MarkedPathBuf};
use std::sync::Mutex;

use error_stack::Report;

use crate::session_fetch::{FetchMode, definition, execute, parse_args};
use crate::tool_types::ToolContext;
use jinn_core_types::SessionId;
use jinn_core_types::tool_types::{ToolCall, ToolResult};
use jinn_kernel::common::app_paths::AppPaths;
use jinn_kernel::protocol::{ChatEntry, ChatEntryId};
use jinn_session_state::SessionSnapshot;
use jinn_session_state::{SessionStore, SessionStoreError, SessionStoreService};
use jinn_session_store_msg::{TranscriptEntry, TranscriptView, TranscriptWindow};

/// A stub store serving one canned transcript window, recording the last
/// read it was asked for.
#[derive(Debug, Default)]
struct StubStore {
    window: Mutex<Option<TranscriptWindow>>,
    last_read: Mutex<Option<String>>,
}

impl StubStore {
    fn with_window(window: TranscriptWindow) -> Self {
        Self {
            window: Mutex::new(Some(window)),
            last_read: Mutex::new(None),
        }
    }

    fn last_read(&self) -> Option<String> {
        self.last_read.lock().unwrap().clone()
    }
}

#[async_trait::async_trait]
impl SessionStore for StubStore {
    fn name(&self) -> &'static str {
        "stub"
    }

    async fn save(&self, _snapshot: &SessionSnapshot) -> Result<(), Report<SessionStoreError>> {
        Ok(())
    }

    async fn load_summaries(
        &self,
    ) -> Result<Vec<jinn_session_store_msg::SessionSummary>, Report<SessionStoreError>> {
        Ok(Vec::new())
    }

    async fn load_session(
        &self,
        _session_id: &SessionId,
    ) -> Result<Option<SessionSnapshot>, Report<SessionStoreError>> {
        Ok(None)
    }

    async fn delete(&self, _session_id: &SessionId) -> Result<(), Report<SessionStoreError>> {
        Ok(())
    }

    async fn fork(
        &self,
        _source_session_id: &SessionId,
        _at_ordinal: usize,
    ) -> Result<SessionId, Report<SessionStoreError>> {
        Ok(SessionId::new())
    }

    async fn set_archived(
        &self,
        _session_id: &SessionId,
        _archived: bool,
    ) -> Result<(), Report<SessionStoreError>> {
        Ok(())
    }

    async fn set_archived_many(
        &self,
        _session_ids: &[SessionId],
        _archived: bool,
    ) -> Result<(), Report<SessionStoreError>> {
        Ok(())
    }

    async fn set_in_library(
        &self,
        _session_id: &SessionId,
        _in_library: bool,
    ) -> Result<(), Report<SessionStoreError>> {
        Ok(())
    }

    async fn load_unarchived_summaries(
        &self,
    ) -> Result<Vec<jinn_session_store_msg::SessionSummary>, Report<SessionStoreError>> {
        Ok(Vec::new())
    }

    async fn shutdown(&self) -> Result<(), Report<SessionStoreError>> {
        Ok(())
    }

    async fn dirty_session_ids(&self) -> Result<Vec<SessionId>, Report<SessionStoreError>> {
        Ok(Vec::new())
    }

    async fn reindex_session_chunk(
        &self,
        _session_id: &SessionId,
        _max_entries: usize,
    ) -> Result<bool, Report<SessionStoreError>> {
        Ok(true)
    }

    async fn pending_dirty_count(&self) -> Result<usize, Report<SessionStoreError>> {
        Ok(0)
    }

    async fn search(
        &self,
        _params: jinn_session_store_msg::SearchParams,
    ) -> Result<jinn_session_store_msg::SearchOutcome, Report<SessionStoreError>> {
        Ok(jinn_session_store_msg::SearchOutcome {
            total_matches: 0,
            per_session: Vec::new(),
            hits: Vec::new(),
        })
    }

    async fn fetch_window(
        &self,
        _session_id: &SessionId,
        _anchor: &ChatEntryId,
        context: usize,
    ) -> Result<Option<TranscriptWindow>, Report<SessionStoreError>> {
        *self.last_read.lock().unwrap() = Some(format!("window:{context}"));
        Ok(self.window.lock().unwrap().clone())
    }

    async fn fetch_tail(
        &self,
        _session_id: &SessionId,
        limit: usize,
    ) -> Result<Option<TranscriptWindow>, Report<SessionStoreError>> {
        *self.last_read.lock().unwrap() = Some(format!("tail:{limit}"));
        Ok(self.window.lock().unwrap().clone())
    }

    async fn fetch_view(
        &self,
        _session_id: &SessionId,
        view: TranscriptView,
        before: Option<&ChatEntryId>,
        limit: usize,
    ) -> Result<Option<TranscriptWindow>, Report<SessionStoreError>> {
        *self.last_read.lock().unwrap() = Some(format!(
            "view:{view}:before={}:limit={limit}",
            before.map_or("none".to_owned(), ToString::to_string)
        ));
        Ok(self.window.lock().unwrap().clone())
    }
}

/// A store implementing only the two required reads: whatever a view read
/// returns is the trait default's doing, never an override's.
#[derive(Debug, Default)]
struct TailOnlyStore {
    window: Mutex<Option<TranscriptWindow>>,
}

#[async_trait::async_trait]
impl SessionStore for TailOnlyStore {
    fn name(&self) -> &'static str {
        "tail-only"
    }
    async fn save(&self, _snapshot: &SessionSnapshot) -> Result<(), Report<SessionStoreError>> {
        Ok(())
    }
    async fn load_summaries(
        &self,
    ) -> Result<Vec<jinn_session_store_msg::SessionSummary>, Report<SessionStoreError>> {
        Ok(Vec::new())
    }
    async fn load_session(
        &self,
        _session_id: &SessionId,
    ) -> Result<Option<SessionSnapshot>, Report<SessionStoreError>> {
        Ok(None)
    }
    async fn delete(&self, _session_id: &SessionId) -> Result<(), Report<SessionStoreError>> {
        Ok(())
    }
    async fn fork(
        &self,
        _source_session_id: &SessionId,
        _at_ordinal: usize,
    ) -> Result<SessionId, Report<SessionStoreError>> {
        Ok(SessionId::new())
    }
    async fn set_archived(
        &self,
        _session_id: &SessionId,
        _archived: bool,
    ) -> Result<(), Report<SessionStoreError>> {
        Ok(())
    }
    async fn set_archived_many(
        &self,
        _session_ids: &[SessionId],
        _archived: bool,
    ) -> Result<(), Report<SessionStoreError>> {
        Ok(())
    }
    async fn set_in_library(
        &self,
        _session_id: &SessionId,
        _in_library: bool,
    ) -> Result<(), Report<SessionStoreError>> {
        Ok(())
    }
    async fn load_unarchived_summaries(
        &self,
    ) -> Result<Vec<jinn_session_store_msg::SessionSummary>, Report<SessionStoreError>> {
        Ok(Vec::new())
    }
    async fn dirty_session_ids(&self) -> Result<Vec<SessionId>, Report<SessionStoreError>> {
        Ok(Vec::new())
    }
    async fn reindex_session_chunk(
        &self,
        _session_id: &SessionId,
        _max_entries: usize,
    ) -> Result<bool, Report<SessionStoreError>> {
        Ok(true)
    }
    async fn pending_dirty_count(&self) -> Result<usize, Report<SessionStoreError>> {
        Ok(0)
    }
    async fn search(
        &self,
        _params: jinn_session_store_msg::SearchParams,
    ) -> Result<jinn_session_store_msg::SearchOutcome, Report<SessionStoreError>> {
        Ok(jinn_session_store_msg::SearchOutcome {
            total_matches: 0,
            per_session: Vec::new(),
            hits: Vec::new(),
        })
    }
    async fn fetch_window(
        &self,
        session_id: &SessionId,
        anchor: &ChatEntryId,
        context: usize,
    ) -> Result<Option<TranscriptWindow>, Report<SessionStoreError>> {
        let Some(all) = self.window.lock().unwrap().clone() else {
            return Ok(None);
        };
        if all.session_id != *session_id {
            return Ok(None);
        }
        let Some(pos) = all.entries.iter().position(|e| e.entry.id == *anchor) else {
            return Err(Report::new(SessionStoreError).attach("anchor not in session"));
        };
        let start = pos.saturating_sub(context / 2);
        Ok(Some(TranscriptWindow {
            entries: all.entries[start..(start + context).min(all.entries.len())].to_vec(),
            ..all
        }))
    }
    async fn fetch_tail(
        &self,
        session_id: &SessionId,
        limit: usize,
    ) -> Result<Option<TranscriptWindow>, Report<SessionStoreError>> {
        let Some(all) = self.window.lock().unwrap().clone() else {
            return Ok(None);
        };
        if all.session_id != *session_id {
            return Ok(None);
        }
        let start = all.entries.len().saturating_sub(limit);
        Ok(Some(TranscriptWindow {
            entries: all.entries[start..].to_vec(),
            ..all
        }))
    }
}

/// Ordinals `0..thread` alternate user/assistant, then `loop_len` tool pairs.
fn mixed_history(thread: usize, loop_len: usize) -> Vec<TranscriptEntry> {
    let mut entries = Vec::with_capacity(thread + loop_len * 2);
    for i in 0..thread {
        let kind = if i % 2 == 0 {
            ChatEntry::user(format!("question {}", i / 2))
        } else {
            ChatEntry::assistant(format!("answer {}", i / 2))
        };
        entries.push(entry(i, kind));
    }
    for i in 0..loop_len {
        let id = format!("call-{i}");
        let at = thread + i * 2;
        entries.push(entry(at, ChatEntry::tool_call(id.clone(), "bash", "{}")));
        entries.push(entry(
            at + 1,
            ChatEntry::tool_result(
                id,
                "bash",
                "ok",
                jinn_kernel::protocol::ToolResultStatus::Success,
            ),
        ));
    }
    entries
}

/// A `ToolContext` over a tail-only store serving `entries` as the current
/// session.
fn tail_only_ctx(entries: Vec<TranscriptEntry>) -> ToolContext {
    let store = TailOnlyStore {
        window: Mutex::new(Some(window(entries))),
    };
    let dir = jinn_testutil::tempdir();
    ToolContext {
        turn: crate::tool_types::test_turn(),
        cwd: dir.path.clone(),
        config: jinn_config::testutil::config_layer(""),
        shells: jinn_common::shell::ShellsService::default(),
        timeout: None,
        state: None,
        session_id: Some(
            SessionId::try_from_string("0199aaaa-0000-7000-8000-000000000009").unwrap(),
        ),
        app_paths: AppPaths::new_in(&dir.path.as_marked_path()),
        remote_port: None,
        bus: None,
        max_output_lines: None,
        max_output_bytes: None,
        dispatched_at: jiff::Timestamp::now(),
        mcp_coordinator: None,
        canvas_server: None,
        slate_server: None,
        interactive_term: None,
        decision: None,
        task_spawns: None,
        session_store: Some(SessionStoreService::new(std::sync::Arc::new(store))),
        trouper_system: None,
        model_name_resolver: None,
    }
}

#[rstest::rstest]
#[tokio::test]
async fn a_store_without_a_view_override_still_answers_a_view_read() {
    // Given a store that implements only the two required reads, over a
    // history whose tail is a tool loop.
    let ctx = tail_only_ctx(mixed_history(10, 3));

    // When the tool reads the user view.
    let result = run(ctx, serde_json::json!({ "view": "user", "limit": 3 })).await;

    // Then the thread is read through the trait default: only user lines.
    assert!(result.success, "{}", result.content);
    let user_lines = result
        .content
        .lines()
        .filter(|l| l.contains(" user: "))
        .count();
    assert_eq!(user_lines, 3, "{}", result.content);
    assert!(!result.content.contains("tool_call:"), "{}", result.content);
    assert!(result.content.contains("question 2"), "{}", result.content);
}

#[rstest::rstest]
#[tokio::test]
async fn a_before_anchor_at_the_first_entry_is_an_empty_read_not_an_error() {
    // Given a tail-only store whose first entry is the anchor.
    let history = mixed_history(4, 0);
    let first = history[0].entry.id.clone();
    let ctx = tail_only_ctx(history);

    // When reading before it.
    let result = run(
        ctx,
        serde_json::json!({ "view": "user", "before": first.to_string() }),
    )
    .await;

    // Then the tool reports nothing older rather than a store failure.
    assert!(!result.success);
    assert!(
        result
            .content
            .contains("no user entries older than that entry"),
        "{}",
        result.content
    );
}

fn entry(ordinal: usize, kind: ChatEntry) -> TranscriptEntry {
    TranscriptEntry {
        ordinal,
        entry: kind,
        excluded: false,
    }
}

fn window(entries: Vec<TranscriptEntry>) -> TranscriptWindow {
    TranscriptWindow {
        session_id: SessionId::try_from_string("0199aaaa-0000-7000-8000-000000000009").unwrap(),
        title: Some("migrate auth flow".to_owned()),
        total_entries: 1_204,
        entries,
    }
}

fn ctx_with(
    store: StubStore,
    paths_root: &MarkedPathBuf<Absolute>,
) -> (ToolContext, std::sync::Arc<StubStore>) {
    let arc = std::sync::Arc::new(store);
    let ctx = ToolContext {
        turn: crate::tool_types::test_turn(),
        cwd: paths_root.clone(),
        config: jinn_config::testutil::config_layer(""),
        shells: jinn_common::shell::ShellsService::default(),
        timeout: None,
        state: None,
        session_id: Some(
            SessionId::try_from_string("0199aaaa-0000-7000-8000-000000000001").unwrap(),
        ),
        app_paths: AppPaths::new_in(&paths_root.as_marked_path()),
        remote_port: None,
        bus: None,
        max_output_lines: None,
        max_output_bytes: None,
        dispatched_at: jiff::Timestamp::now(),
        mcp_coordinator: None,
        canvas_server: None,
        slate_server: None,
        interactive_term: None,
        decision: None,
        task_spawns: None,
        session_store: Some(SessionStoreService::new(arc.clone())),
        trouper_system: None,
        model_name_resolver: None,
    };
    (ctx, arc)
}

async fn run(ctx: ToolContext, args: serde_json::Value) -> ToolResult {
    let call = ToolCall::new(
        "call-1".into(),
        "session_fetch".to_owned(),
        args.to_string(),
    );
    execute(call, ctx).await
}

#[rstest::rstest]
#[tokio::test]
async fn anchored_fetch_passes_entry_id_and_context() {
    // Given a stub store serving an anchored window.
    let anchor_id = ChatEntryId::new();
    let window = window(vec![entry(
        5,
        ChatEntry::assistant("we decided the junction rewrites were fine"),
    )]);
    let dir = jinn_testutil::tempdir();
    let (ctx, stub) = ctx_with(StubStore::with_window(window), &dir.path);

    // When fetching with an entry_id and context.
    let result = run(
        ctx,
        serde_json::json!({ "entry_id": anchor_id.to_string(), "context": 10 }),
    )
    .await;

    // Then the window read succeeded with the requested context.
    assert!(result.success, "{}", result.content);
    assert_eq!(stub.last_read().as_deref(), Some("window:10"));
}

#[rstest::rstest]
#[tokio::test]
async fn tail_read_without_entry_id_uses_limit() {
    // Given a stub store serving a tail window.
    let window = window(vec![
        entry(1, ChatEntry::user("hello")),
        entry(2, ChatEntry::assistant("hi")),
    ]);
    let dir = jinn_testutil::tempdir();
    let (ctx, stub) = ctx_with(StubStore::with_window(window), &dir.path);

    // When fetching without entry_id.
    let result = run(ctx, serde_json::json!({ "limit": 15 })).await;

    // Then the tail read used the requested limit.
    assert!(result.success, "{}", result.content);
    assert_eq!(stub.last_read().as_deref(), Some("tail:15"));
}

#[rstest::rstest]
#[tokio::test]
async fn view_read_passes_the_view_and_default_limit_to_the_store() {
    // Given a stub store serving a window.
    let window = window(vec![entry(1, ChatEntry::user("hello"))]);
    let dir = jinn_testutil::tempdir();
    let (ctx, stub) = ctx_with(StubStore::with_window(window), &dir.path);

    // When fetching with a view and no limit.
    let result = run(ctx, serde_json::json!({ "view": "user" })).await;

    // Then the store saw the user view with the default limit of 20.
    assert!(result.success, "{}", result.content);
    assert_eq!(
        stub.last_read().as_deref(),
        Some("view:user:before=none:limit=20")
    );
}

#[rstest::rstest]
#[tokio::test]
async fn view_read_with_before_passes_the_anchor_to_the_store() {
    // Given a stub store serving a window.
    let anchor = ChatEntryId::new();
    let window = window(vec![entry(1, ChatEntry::user("hello"))]);
    let dir = jinn_testutil::tempdir();
    let (ctx, stub) = ctx_with(StubStore::with_window(window), &dir.path);

    // When fetching the conversation view before an entry, five at a time.
    let result = run(
        ctx,
        serde_json::json!({ "view": "conversation", "before": anchor.to_string(), "limit": 5 }),
    )
    .await;

    // Then the store saw the anchor and the limit.
    assert!(result.success, "{}", result.content);
    assert_eq!(
        stub.last_read().as_deref(),
        Some(format!("view:conversation:before={anchor}:limit=5").as_str())
    );
}

#[rstest::rstest]
#[tokio::test]
async fn before_without_a_view_is_refused_naming_the_valid_reads() {
    // Given a stub store.
    let anchor = ChatEntryId::new();
    let dir = jinn_testutil::tempdir();
    let (ctx, stub) = ctx_with(StubStore::default(), &dir.path);

    // When fetching with `before` but no `view`.
    let result = run(ctx, serde_json::json!({ "before": anchor.to_string() })).await;

    // Then the call is refused before any read, and names what a valid read is.
    assert!(!result.success);
    assert!(
        result.content.contains("before needs a view"),
        "{}",
        result.content
    );
    assert!(stub.last_read().is_none(), "no read should reach the store");
}

#[rstest::rstest]
#[case::with_view("view")]
#[case::with_before("before")]
#[tokio::test]
async fn entry_id_with_a_view_argument_is_refused(#[case] other: &str) {
    // Given a stub store.
    let anchor = ChatEntryId::new();
    let dir = jinn_testutil::tempdir();
    let (ctx, stub) = ctx_with(StubStore::default(), &dir.path);

    // When fetching with `entry_id` and a view-mode argument together.
    let mut args = serde_json::json!({ "entry_id": anchor.to_string() });
    args[other] = if other == "view" {
        serde_json::json!("user")
    } else {
        serde_json::json!(anchor.to_string())
    };
    let result = run(ctx, args).await;

    // Then the call is refused as conflicting, never resolved by precedence.
    assert!(!result.success);
    assert!(
        result.content.contains("entry_id cannot be combined with")
            && result.content.contains(other),
        "{}",
        result.content
    );
    assert!(stub.last_read().is_none());
}

#[rstest::rstest]
#[tokio::test]
async fn a_position_copied_into_before_is_refused() {
    // Given a stub store.
    let dir = jinn_testutil::tempdir();
    let (ctx, _stub) = ctx_with(StubStore::default(), &dir.path);

    // When `before` is a bare `#position` label.
    let result = run(ctx, serde_json::json!({ "view": "user", "before": "12" })).await;

    // Then it is refused as a rendered position, pointing at the id.
    assert!(!result.success);
    assert!(
        result.content.contains("before must be the entry id")
            && result.content.contains("position"),
        "{}",
        result.content
    );
}

#[rstest::rstest]
#[tokio::test]
async fn an_unknown_view_is_refused_naming_both_views() {
    // Given a stub store.
    let dir = jinn_testutil::tempdir();
    let (ctx, _stub) = ctx_with(StubStore::default(), &dir.path);

    // When the view label is not one of the two.
    let result = run(ctx, serde_json::json!({ "view": "assistant" })).await;

    // Then the refusal names the two views.
    assert!(!result.success);
    assert!(
        result.content.contains("unknown view")
            && result.content.contains("'conversation'")
            && result.content.contains("'user'"),
        "{}",
        result.content
    );
}

#[rstest::rstest]
#[tokio::test]
async fn view_read_renders_the_same_line_shape_as_a_tail_read() {
    // Given one window, fetched once as a tail and once as a view.
    let window = window(vec![
        entry(408, ChatEntry::user("why was rowid mapping dropped?")),
        entry(
            409,
            ChatEntry::assistant("the junction rewrites made it moot"),
        ),
    ]);
    let dir = jinn_testutil::tempdir();
    let (tail_ctx, _a) = ctx_with(StubStore::with_window(window.clone()), &dir.path);
    let (view_ctx, _b) = ctx_with(StubStore::with_window(window), &dir.path);

    // When reading both.
    let tail = run(tail_ctx, serde_json::json!({ "limit": 2 }))
        .await
        .content;
    let view = run(view_ctx, serde_json::json!({ "view": "conversation" }))
        .await
        .content;

    // Then every line carries the same `#ordinal (id) kind:` frame.
    for line in view.lines().filter(|l| l.starts_with('#')) {
        let frame = line.split(": ").next().unwrap().to_owned();
        assert!(tail.contains(&frame), "view line {line:?} has no tail twin");
    }
    assert!(view.starts_with("session \"migrate auth flow\""), "{view}");
}

#[rstest::rstest]
#[tokio::test]
async fn transcript_renders_header_and_positioned_lines() {
    // Given a window with two entries.
    let window = window(vec![
        entry(408, ChatEntry::user("why was rowid mapping dropped?")),
        entry(
            409,
            ChatEntry::assistant("the junction rewrites made it moot"),
        ),
    ]);
    let dir = jinn_testutil::tempdir();
    let (ctx, _stub) = ctx_with(StubStore::with_window(window), &dir.path);

    // When fetching.
    let result = run(ctx, serde_json::json!({ "limit": 2 })).await;

    // Then the header shows the live position range and each line is labeled.
    let content = result.content;
    assert!(
        content.contains("session \"migrate auth flow\" (0199aaaa-0000-7000-8000-000000000009) — entries 408–409 of 1204"),
        "{content}"
    );
    assert!(content.contains("#408 ("), "{content}");
    assert!(content.contains("user:"), "{content}");
    assert!(content.contains("#409 ("), "{content}");
    assert!(content.contains("assistant:"), "{content}");
}

#[rstest::rstest]
#[tokio::test]
async fn a_snapshot_by_id_or_as_current_renders_its_own_title() {
    // Given a transcript snapshot: its window carries its own title, and it
    // is both the id the model can pass and the session the model is in.
    const SNAPSHOT: &str = "0199aaaa-0000-7000-8000-000000000003";
    let mut snapshot_window = window(vec![entry(2, ChatEntry::user("before the rewrite"))]);
    snapshot_window.session_id = SessionId::try_from_string(SNAPSHOT).unwrap();
    snapshot_window.title = Some("live session — before the rewrite".to_owned());
    let dir = jinn_testutil::tempdir();
    let snapshot_id = SessionId::try_from_string(SNAPSHOT).unwrap();
    let make_ctx = || ToolContext {
        session_id: Some(snapshot_id.clone()),
        ..ctx_with(StubStore::with_window(snapshot_window.clone()), &dir.path).0
    };

    // When the model fetches it by its id, and again as the current session.
    let by_id = run(
        make_ctx(),
        serde_json::json!({ "limit": 1, "session_id": SNAPSHOT }),
    )
    .await;
    let as_current = run(make_ctx(), serde_json::json!({ "limit": 1 })).await;

    // Then each header names the snapshot by its own title — the row's, not
    // a nameless entry in a filtered list.
    for content in [by_id.content, as_current.content] {
        assert!(
            content.contains("session \"live session — before the rewrite\""),
            "{content}"
        );
    }
}

#[rstest::rstest]
#[tokio::test]
async fn gap_in_window_is_announced() {
    // Given a window whose ordinals skip (outer truncation aside).
    let window = window(vec![
        entry(2, ChatEntry::user("a")),
        entry(5, ChatEntry::user("b")),
    ]);
    let dir = jinn_testutil::tempdir();
    let (ctx, _stub) = ctx_with(StubStore::with_window(window), &dir.path);

    // When fetching.
    let result = run(ctx, serde_json::json!({ "limit": 2 })).await;

    // Then the skipped positions are announced.
    assert!(
        result.content.contains("[3] … 2 entries not shown …"),
        "{}",
        result.content
    );
}

#[rstest::rstest]
#[tokio::test]
async fn excluded_entry_is_flagged() {
    // Given a window containing an excluded entry.
    let mut excluded = TranscriptEntry {
        ordinal: 412,
        entry: ChatEntry::tool_result(
            "t1",
            "session_search",
            "big output",
            jinn_kernel::protocol::ToolResultStatus::Success,
        ),
        excluded: false,
    };
    excluded.excluded = true;
    let window = window(vec![entry(411, ChatEntry::user("run grep")), excluded]);
    let dir = jinn_testutil::tempdir();
    let (ctx, _stub) = ctx_with(StubStore::with_window(window), &dir.path);

    // When fetching.
    let result = run(ctx, serde_json::json!({ "limit": 2 })).await;

    // Then the excluded entry carries the flag and the included one does not.
    assert!(
        result
            .content
            .contains("tool_result [excluded from context]:"),
        "{}",
        result.content
    );
    assert!(
        !result.content.contains("[411] user [excluded"),
        "{}",
        result.content
    );
}

#[rstest::rstest]
#[tokio::test]
async fn oversized_entry_text_is_elided_with_note() {
    // Given a window whose assistant entry far exceeds the per-entry cap.
    let long = "word ".repeat(900);
    let window = window(vec![entry(1, ChatEntry::assistant(long.trim().to_owned()))]);
    let dir = jinn_testutil::tempdir();
    let (ctx, _stub) = ctx_with(StubStore::with_window(window), &dir.path);

    // When fetching.
    let result = run(ctx, serde_json::json!({ "limit": 1 })).await;

    // Then the entry is truncated with an elision note.
    assert!(
        result.content.contains("[entry truncated,"),
        "{}",
        result.content
    );
    // And the rendered entry stays within the cap plus ellipsis.
    let line = result
        .content
        .lines()
        .find(|l| l.starts_with("#1 (") && l.contains("assistant:"))
        .expect("entry line");
    assert!(line.len() < 2_100, "line len {}", line.len());
}

#[rstest::rstest]
#[tokio::test]
async fn unknown_session_or_anchor_is_a_legible_error() {
    // Given a stub store that returns no window.
    let dir = jinn_testutil::tempdir();
    let (ctx, _stub) = ctx_with(StubStore::default(), &dir.path);

    // When fetching by a non-UUID entry id.
    let result = run(ctx, serde_json::json!({ "entry_id": "e-1" })).await;

    // Then the error refuses the id and points back at search: a malformed
    // id is a malformed call, never silently resolved to nothing.
    assert!(!result.success);
    assert!(
        result.content.contains("invalid entry_id") && result.content.contains("session_search"),
        "{}",
        result.content
    );
}

#[rstest::rstest]
#[tokio::test]
async fn no_session_and_no_current_is_an_error() {
    // Given a context with no session store and no current session.
    let dir = jinn_testutil::tempdir();
    let arc = std::sync::Arc::new(StubStore::default());
    let ctx = ToolContext {
        turn: crate::tool_types::test_turn(),
        cwd: dir.path.clone(),
        config: jinn_config::testutil::config_layer(""),
        shells: jinn_common::shell::ShellsService::default(),
        timeout: None,
        state: None,
        session_id: None,
        remote_port: None,
        app_paths: AppPaths::new_in(&dir.path.as_marked_path()),
        bus: None,
        max_output_lines: None,
        max_output_bytes: None,
        dispatched_at: jiff::Timestamp::now(),
        mcp_coordinator: None,
        canvas_server: None,
        slate_server: None,
        interactive_term: None,
        decision: None,
        task_spawns: None,
        session_store: Some(SessionStoreService::new(arc)),
        trouper_system: None,
        model_name_resolver: None,
    };

    // When fetching without a session_id.
    let result = run(ctx, serde_json::json!({ "limit": 5 })).await;

    // Then the error explains both resolution paths failed.
    assert!(!result.success);
    assert!(
        result
            .content
            .contains("no session_id given and no current session"),
        "{}",
        result.content
    );
}

#[rstest::rstest]
#[test]
fn definition_names_session_fetch() {
    // Given the tool definition.
    let def = definition();

    // When reading its name and required parameters.
    // Then it is named session_fetch and requires no parameters.
    assert_eq!(def.name, "session_fetch");
    assert!(def.parameters["required"].is_null());
}

#[rstest::rstest]
#[tokio::test]
async fn outer_truncated_result_carries_full_content() {
    // Given a window with many entries and tight outer caps.
    let entries: Vec<TranscriptEntry> = (1..=80)
        .map(|i| entry(i, ChatEntry::user(format!("entry number {i} here"))))
        .collect();
    let (ctx, _stub, _dir) = {
        let dir = jinn_testutil::tempdir();
        let arc = std::sync::Arc::new(StubStore::with_window(window(entries)));
        let ctx = ToolContext {
            turn: crate::tool_types::test_turn(),
            cwd: dir.path.clone(),
            config: jinn_config::testutil::config_layer(""),
            shells: jinn_common::shell::ShellsService::default(),
            timeout: None,
            state: None,
            session_id: Some(
                SessionId::try_from_string("0199aaaa-0000-7000-8000-000000000001").unwrap(),
            ),
            app_paths: AppPaths::new_in(&dir.path.as_marked_path()),
            remote_port: None,
            bus: None,
            max_output_lines: Some(10),
            max_output_bytes: None,
            dispatched_at: jiff::Timestamp::now(),
            mcp_coordinator: None,
            canvas_server: None,
            slate_server: None,
            interactive_term: None,
            decision: None,
            task_spawns: None,
            session_store: Some(SessionStoreService::new(arc.clone())),
            trouper_system: None,
            model_name_resolver: None,
        };
        (ctx, arc, dir)
    };

    // When fetching.
    let result = run(ctx, serde_json::json!({ "limit": 80 })).await;

    // Then the result reports truncation metadata.
    assert!(result.success, "{}", result.content);
    let meta = result.truncation.expect("truncation meta");
    assert_eq!(
        meta.truncated_by,
        jinn_core_types::tool_types::TruncatedBy::Lines
    );
    assert_eq!(meta.total_lines, 82); // header, gap announcement, 80 entries
    assert_eq!(meta.output_lines, 10);

    // And the untruncated transcript is carried in full_content.
    let full = result.full_content.expect("full content");
    assert!(full.contains("#80 ("), "full content has the tail");
    assert!(full.contains("user:"), "full content has the tail line");
    assert!(
        !result.content.contains("#80 ("),
        "clipped content does not"
    );
}

/// A tail read carrying `dump_to_path`.
async fn run_dump(ctx: ToolContext, args: serde_json::Value, path: &str) -> ToolResult {
    let mut args = args;
    args["dump_to_path"] = serde_json::Value::String(path.to_owned());
    run(ctx, args).await
}

#[rstest::rstest]
#[tokio::test]
async fn dump_file_holds_an_entries_whole_text_with_its_newlines() {
    // Given an entry far longer than the per-entry cap, with real newlines
    // and runs of spaces the in-context rendering collapses.
    let body = (1..=600)
        .map(|i| format!("paragraph {i}   with   gaps"))
        .collect::<Vec<_>>()
        .join("\n");
    let window = window(vec![entry(7, ChatEntry::assistant(body.clone()))]);
    let id = window.entries[0].entry.id.clone();
    let dir = jinn_testutil::tempdir();
    let (ctx, _stub) = ctx_with(StubStore::with_window(window), &dir.path);

    // When fetching with a dump path.
    let result = run_dump(ctx, serde_json::json!({ "limit": 1 }), "dump/transcript.md").await;

    // Then the file holds the entry's whole text, verbatim, behind its
    // frame line — every paragraph, each on its own line.
    assert!(result.success, "{}", result.content);
    let written = std::fs::read_to_string(dir.path.as_path().join("dump/transcript.md"))
        .expect("dump file written");
    assert!(
        written.contains(&format!("#7 ({id}) assistant: paragraph 1   with   gaps\n")),
        "{written}"
    );
    assert!(
        written.contains("paragraph 600   with   gaps\n"),
        "{written}"
    );
    assert!(
        written.contains("paragraph 300   with   gaps\nparagraph 301   with   gaps"),
        "{written}"
    );
    assert!(!written.contains("[entry truncated"), "{written}");
}

#[rstest::rstest]
#[tokio::test]
async fn dump_file_holds_every_entry_when_the_window_exceeds_the_outer_caps() {
    // Given a window far past the outer line cap.
    let entries: Vec<TranscriptEntry> = (1..=80)
        .map(|i| entry(i, ChatEntry::user(format!("entry number {i} here"))))
        .collect();
    let dir = jinn_testutil::tempdir();
    let (ctx, _stub) = ctx_with(StubStore::with_window(window(entries)), &dir.path);
    let mut ctx = ctx;
    ctx.max_output_lines = Some(10);

    // When fetching with a dump path.
    let result = run_dump(ctx, serde_json::json!({ "limit": 80 }), "dump/all.md").await;

    // Then the dump file holds the last entry the in-context window
    // clipped away, and the result is a stub.
    assert!(result.success, "{}", result.content);
    let written =
        std::fs::read_to_string(dir.path.as_path().join("dump/all.md")).expect("dump file written");
    assert!(written.contains("#80 ("), "{written}");
    assert!(written.contains("#10 ("), "{written}");
    assert!(
        result.content.starts_with("[Tool result written to"),
        "{}",
        result.content
    );
}

#[rstest::rstest]
#[tokio::test]
async fn dump_stub_reports_the_file_size_and_shows_the_head() {
    // Given a window whose first entry is short and whose later entries
    // are long.
    let entries: Vec<TranscriptEntry> = (1..=40)
        .map(|i| {
            let text = if i == 1 {
                "the first entry".to_owned()
            } else {
                format!("entry {i} {}", "x".repeat(500))
            };
            entry(i, ChatEntry::assistant(text))
        })
        .collect();
    let dir = jinn_testutil::tempdir();
    let (ctx, _stub) = ctx_with(StubStore::with_window(window(entries)), &dir.path);

    // When fetching with a dump path.
    let result = run_dump(ctx, serde_json::json!({ "limit": 40 }), "w.md").await;

    // Then the stub's size is the file's real size on disk, and its
    // preview opens with the window's first entry.
    let size = std::fs::metadata(dir.path.as_path().join("w.md"))
        .expect("dump file")
        .len() as usize;
    let meta = result.truncation.expect("dump meta");
    assert_eq!(
        meta.truncated_by,
        jinn_core_types::tool_types::TruncatedBy::DumpedToDisk
    );
    assert_eq!(meta.total_bytes, size);
    assert!(
        result.content.contains("the first entry"),
        "{}",
        result.content
    );
    assert!(result.content.contains("First"), "{}", result.content);
}

#[rstest::rstest]
#[tokio::test]
async fn in_context_result_is_identical_with_and_without_a_dump() {
    // Given one long window, fetched once with a dump path and once
    // without.
    let entries: Vec<TranscriptEntry> = (1..=30)
        .map(|i| {
            entry(
                i,
                ChatEntry::assistant(format!("entry {i} {}", "word ".repeat(900))),
            )
        })
        .collect();
    let dir = jinn_testutil::tempdir();
    let (ctx, _stub) = ctx_with(StubStore::with_window(window(entries)), &dir.path);
    let mut ctx = ctx;
    ctx.max_output_lines = Some(12);

    // When fetching both.
    let without = run(ctx.clone(), serde_json::json!({ "limit": 30 })).await;
    let with = run_dump(ctx, serde_json::json!({ "limit": 30 }), "w.md").await;

    // Then the stub's preview body is the undumped result's in-context
    // window — the same elided entries, clipped at the same line — cut to
    // the preview's own byte budget.
    assert_eq!(without.success, with.success);
    assert!(
        with.content.starts_with("[Tool result written to"),
        "{}",
        with.content
    );
    let preview_body = with
        .content
        .split("of the content:]\n\n")
        .nth(1)
        .expect("stub carries a preview body");
    let expected = jinn_tools_msg::dump::head_preview(&without.content, 2048);
    assert_eq!(
        preview_body.trim_end(),
        expected.trim_end(),
        "the stub's preview must be the undumped in-context window's head"
    );
}

#[rstest::rstest]
#[tokio::test]
async fn a_failed_fetch_leaves_no_dump_file() {
    // Given a stub store that returns no window, so the fetch fails.
    let dir = jinn_testutil::tempdir();
    let (ctx, _stub) = ctx_with(StubStore::default(), &dir.path);

    // When fetching with a dump path.
    let result = run_dump(ctx, serde_json::json!({ "limit": 5 }), "none.md").await;

    // Then the failure is the result and no file remains.
    assert!(!result.success);
    assert!(!dir.path.as_path().join("none.md").exists());
}

#[rstest::rstest]
fn a_positional_label_is_rejected_rather_than_resolved_as_an_entry_id() {
    // Given the bracketed position label the output prints, e.g. "[0] user: hi".
    let args = r#"{"entry_id": "0", "session_id": "s-1"}"#;

    // When the arguments are parsed.
    let parsed = parse_args(args);

    // Then parsing refuses, because that label is a rendered position and
    // positions shift as a session grows. Silently looking one up turns a
    // readable position into a wrong entry in some other session, which is
    // the exact confusion the label invites.
    assert!(
        parsed.is_err(),
        "a bare position must not be accepted as an entry id"
    );
}

#[rstest::rstest]
fn a_search_hit_anchor_is_accepted() {
    // Given an entry id copied verbatim from a session_search hit.
    let args = r#"{"entry_id": "e-7f3a0000-0000-7000-8000-000000000001"}"#;

    // When the arguments are parsed.
    let parsed = parse_args(args);

    // Then it parses as an anchored read.
    assert!(matches!(parsed, Ok((_, FetchMode::Anchored { .. }))));
}
