//! Session store abstraction.
//!
//! Defines [`SessionStore`] as the async trait for session persistence.
//! The SQLite implementation (`SqliteSessionStore`) and the schema
//! migrator live in the `jinn-session-store` slice crate; this module
//! owns the seam ([`SessionStore`] + [`SessionStoreService`]) that the
//! `Services` container carries.
//!
//! The seam lives beside [`SessionSnapshot`] rather than in the kernel
//! because both describe the same thing — a session as it is stored —
//! and splitting them made the kernel's service container depend on a
//! feature module for its storage type.

pub use crate::session_store_service::SessionStoreService;

use async_trait::async_trait;
use error_stack::Report;
use wherror::Error;

use crate::snapshot::SessionSnapshot;
use jinn_core_types::ChatEntryId;
use jinn_core_types::SessionId;
use jinn_session_store_msg::SessionSummary;
use jinn_session_store_msg::{
    SearchOutcome, SearchParams, TranscriptEntry, TranscriptView, TranscriptWindow,
};

/// Error type for session store operations.
#[derive(Debug, Error)]
#[error(debug)]
pub struct SessionStoreError;

/// Abstraction for session persistence.
///
/// Every external dependency must have a trait abstraction (AGENTS.md §2).
/// SQLite I/O is an external dependency - this trait abstracts it so
/// tests can swap in-memory storage.
///
/// All methods are async. Implementations use `tokio::task::spawn_blocking`
/// to bridge synchronous SQLite calls into the async runtime.
#[async_trait]
pub trait SessionStore: Send + Sync + 'static {
    /// Returns the storage backend name (for debugging).
    fn name(&self) -> &'static str;

    /// Save a complete session.
    ///
    /// The snapshot is the session's whole durable state, so a store may
    /// write it however it likes: replacing every row, or writing only what
    /// differs from what it already holds. Either way the stored session
    /// afterwards equals the snapshot, the write is one transaction, and
    /// entries are deduplicated across sessions via the junction table.
    ///
    /// # Errors
    ///
    /// Returns [`SessionStoreError`] if the write fails.
    async fn save(&self, snapshot: &SessionSnapshot) -> Result<(), Report<SessionStoreError>>;

    /// Archive one or more complete session snapshots.
    ///
    /// Implementations that can batch SQLite writes should override this method
    /// and commit every member atomically. The default preserves compatibility
    /// for simple test stores by saving snapshots in order.
    ///
    /// # Errors
    ///
    /// Returns [`SessionStoreError`] if any archive write fails.
    async fn archive_snapshots(
        &self,
        snapshots: &[SessionSnapshot],
    ) -> Result<(), Report<SessionStoreError>> {
        for snapshot in snapshots {
            self.save(snapshot).await?;
        }
        Ok(())
    }

    /// Returns the highest revision this store has already accepted for a session.
    ///
    /// The store refuses a write whose revision it has already taken, and it
    /// keeps that record for the whole process run. A session rebuilt from
    /// storage has to start its capture numbering above this value, or its next
    /// save is silently skipped and its next archive is rejected. Returns
    /// [`SessionRevision::new(0)`] for a session this store has never written,
    /// which is the floor a fresh session already starts above.
    async fn last_accepted_revision(
        &self,
        session_id: &SessionId,
    ) -> Result<crate::snapshot::SessionRevision, Report<SessionStoreError>> {
        let _ = session_id;
        Ok(crate::snapshot::SessionRevision::new(0))
    }

    /// Load lightweight summaries for all sessions.
    ///
    /// Returns one [`SessionSummary`] per session, suitable for picker display.
    ///
    /// # Errors
    ///
    /// Returns [`SessionStoreError`] if the database cannot be read.
    async fn load_summaries(&self) -> Result<Vec<SessionSummary>, Report<SessionStoreError>>;

    /// Load summaries for library members only.
    ///
    /// Membership is a column, not a blob key, so the read touches the scalar
    /// columns of the matching rows and parses no metadata — the cheap query
    /// the Library section's cell refreshes run on. The default falls back to
    /// filtering [`Self::load_summaries`], so backends without a dedicated
    /// query stay correct, just slower.
    ///
    /// # Errors
    ///
    /// Returns [`SessionStoreError`] if the database cannot be read.
    async fn library_members(&self) -> Result<Vec<SessionSummary>, Report<SessionStoreError>> {
        Ok(self
            .load_summaries()
            .await?
            .into_iter()
            .filter(|summary| summary.in_library)
            .collect())
    }

    /// Load the transcript snapshots taken of one live session, newest first.
    ///
    /// A snapshot is a child row of origin [`jinn_session_msg::SessionOrigin::SelfEdit`],
    /// which every summary carries as `is_snapshot`. The default filters
    /// [`Self::load_summaries`] on the parent link and that flag, so a
    /// backend without a dedicated query stays correct, just slower; the
    /// SQLite backend overrides it with one indexed read.
    ///
    /// # Errors
    ///
    /// Returns [`SessionStoreError`] if the database cannot be read.
    async fn transcript_snapshots_of(
        &self,
        parent: &SessionId,
    ) -> Result<Vec<SessionSummary>, Report<SessionStoreError>> {
        let summaries = self.load_summaries().await?;
        Ok(summaries
            .into_iter()
            .filter(|summary| {
                summary.is_snapshot && summary.parent_session.as_ref() == Some(parent)
            })
            .collect())
    }

    /// How many transcript snapshots each live session has, keyed by parent.
    ///
    /// One read answers the sidebar's snapshot marker for every row at once.
    /// The default groups [`Self::load_summaries`] on the parent link and the
    /// `is_snapshot` flag, so a backend without a dedicated query stays
    /// correct, just slower; the SQLite backend overrides it with one
    /// grouped query. A session with no snapshots is absent, not `0`.
    ///
    /// # Errors
    ///
    /// Returns [`SessionStoreError`] if the database cannot be read.
    async fn transcript_snapshot_counts(
        &self,
    ) -> Result<std::collections::HashMap<SessionId, usize>, Report<SessionStoreError>> {
        let mut counts = std::collections::HashMap::new();
        for summary in self
            .load_summaries()
            .await?
            .into_iter()
            .filter(|summary| summary.is_snapshot)
        {
            let Some(parent) = summary.parent_session else {
                continue;
            };
            *counts.entry(parent).or_insert(0) += 1;
        }
        Ok(counts)
    }

    /// Load summaries for every session, loaded and archived alike.
    ///
    /// The whole-store read the archive picker runs. It is a separate method
    /// from [`Self::load_summaries`] because that one carries each row's full
    /// metadata blob, which over a store of thousands dominates every read;
    /// a backend with a query that skips the blob overrides this. The default
    /// is the full read, so backends without one stay correct, just slower.
    ///
    /// # Errors
    ///
    /// Returns [`SessionStoreError`] if the database cannot be read.
    async fn load_archive_rows(&self) -> Result<Vec<SessionSummary>, Report<SessionStoreError>> {
        self.load_summaries().await
    }

    /// Load a full session by ID.
    ///
    /// Returns `None` if no session with the given ID exists.
    ///
    /// # Errors
    ///
    /// Returns [`SessionStoreError`] if the read fails.
    async fn load_session(
        &self,
        session_id: &SessionId,
    ) -> Result<Option<SessionSnapshot>, Report<SessionStoreError>>;

    /// Delete a session and all its data.
    ///
    /// Removes the session row, its junction rows, and any orphaned entries
    /// (entries no longer referenced by any session). Token ledger rows for
    /// the session are also deleted via `ON DELETE CASCADE`.
    ///
    /// # Errors
    ///
    /// Returns [`SessionStoreError`] if the delete fails.
    async fn delete(&self, session_id: &SessionId) -> Result<(), Report<SessionStoreError>>;

    /// Delete many sessions in one atomic operation.
    ///
    /// The session prune actor's bulk path: every id is removed in one
    /// transaction (all-or-nothing), with shared-entry reaping scoped to the
    /// deleted set — an entry claimed by any *surviving* session is kept, so
    /// forks of pruned sessions lose nothing. Unknown IDs match no rows and
    /// are not an error.
    ///
    /// The default loops [`Self::delete`], which is correct but per-session
    /// atomic; backends with a pool should override for one-transaction
    /// semantics.
    ///
    /// # Errors
    ///
    /// Returns [`SessionStoreError`] if any delete fails.
    async fn delete_many(
        &self,
        session_ids: &[SessionId],
    ) -> Result<(), Report<SessionStoreError>> {
        for session_id in session_ids {
            self.delete(session_id).await?;
        }
        Ok(())
    }

    /// Return freed pages to the filesystem (incremental auto-vacuum).
    ///
    /// After a bulk delete the freed pages sit on the freelist; this bounds
    /// how many are trimmed back to the OS in one call, keeping the operation
    /// short and non-blocking. A no-op on backends that do not run SQLite.
    ///
    /// # Errors
    ///
    /// Returns [`SessionStoreError`] if the vacuum command fails.
    async fn incremental_vacuum(&self, max_pages: u32) -> Result<(), Report<SessionStoreError>> {
        let _ = max_pages;
        Ok(())
    }

    /// Fork a session from a specific entry ordinal into a new session.
    ///
    /// Creates a new session with `parent_session` = `source_session_id`.
    /// Copies junction rows from the source session for entries with
    /// ordinal <= `at_ordinal`. Entry data is shared, not duplicated.
    /// The new session gets its own independent token ledger.
    ///
    /// Returns the new session's ID.
    ///
    /// # Errors
    ///
    /// Returns [`SessionStoreError`] if the source session doesn't exist or
    /// the fork fails.
    async fn fork(
        &self,
        source_session_id: &SessionId,
        at_ordinal: usize,
    ) -> Result<SessionId, Report<SessionStoreError>>;

    /// Set the `archived` flag for a session.
    ///
    /// # Errors
    ///
    /// Returns [`SessionStoreError`] if the update fails.
    async fn set_archived(
        &self,
        session_id: &SessionId,
        archived: bool,
    ) -> Result<(), Report<SessionStoreError>>;

    /// Set the `archived` flag for many sessions in one transaction.
    ///
    /// Used by the sidebar archive-tree action: the whole subtree is written
    /// atomically or not at all. Unknown IDs match no rows and are not an
    /// error (a session that was never persisted, or one already deleted,
    /// needs no writeback).
    ///
    /// # Errors
    ///
    /// Returns [`SessionStoreError`] if the update fails.
    async fn set_archived_many(
        &self,
        session_ids: &[SessionId],
        archived: bool,
    ) -> Result<(), Report<SessionStoreError>>;

    /// Set the `in_library` flag for a session.
    ///
    /// Library membership is a durable per-session flag, orthogonal to
    /// `archived`. Unknown IDs match no rows and are not an error.
    ///
    /// # Errors
    ///
    /// Returns [`SessionStoreError`] if the update fails.
    async fn set_in_library(
        &self,
        session_id: &SessionId,
        in_library: bool,
    ) -> Result<(), Report<SessionStoreError>>;

    /// Load lightweight summaries for all unarchived sessions.
    ///
    /// # Errors
    ///
    /// Returns [`SessionStoreError`] if the database cannot be read.
    async fn load_unarchived_summaries(
        &self,
    ) -> Result<Vec<SessionSummary>, Report<SessionStoreError>>;

    /// Returns the ids of all sessions with pending (dirty) FTS reindex work,
    /// in queue order (oldest marker first).
    ///
    /// Rows whose stored id cannot be parsed as a [`SessionId`] are skipped
    /// with a warning — a corrupt marker must not poison the batch, and it
    /// could never be reindexed anyway.
    ///
    /// # Errors
    ///
    /// Returns [`SessionStoreError`] if the read fails.
    async fn dirty_session_ids(&self) -> Result<Vec<SessionId>, Report<SessionStoreError>>;

    /// Advance one session's chunked FTS reindex by up to `max_entries`.
    ///
    /// The store tracks the rebuild's resume point on the session's dirty
    /// marker: the first chunk of a rebuild (resume point 0) deletes the
    /// session's existing FTS rows, later chunks append. Each call runs one
    /// bounded transaction and persists the advanced resume point, so a huge
    /// session cannot hold the write lock (or the caller) for an unbounded
    /// time, and progress survives restarts. Returns `true` when the session
    /// is fully indexed and its marker cleared — callers repeat across ticks
    /// until then. A failed chunk leaves the marker (and resume point)
    /// untouched, so the next call retries it.
    ///
    /// While a rebuild is partial the index holds a valid prefix of the
    /// session's entries; the dirty marker stays set. If a save lands
    /// mid-rebuild the `sessions` UPDATE trigger re-marks the session (its
    /// resume point stays put) and the next rebuild-from-zero repairs any
    /// staleness. A session deleted since being marked finishes as an empty
    /// rebuild — a no-op, not an error.
    ///
    /// # Errors
    ///
    /// Returns [`SessionStoreError`] if any read or write fails.
    async fn reindex_session_chunk(
        &self,
        session_id: &SessionId,
        max_entries: usize,
    ) -> Result<bool, Report<SessionStoreError>>;

    /// Returns how many sessions currently have pending (dirty) FTS reindex
    /// work.
    ///
    /// Unlike [`SessionStore::dirty_session_ids`], this counts every marker
    /// row — including ones whose stored id cannot be parsed — so the number
    /// reflects the true size of the pending queue.
    ///
    /// # Errors
    ///
    /// Returns [`SessionStoreError`] if the read fails.
    async fn pending_dirty_count(&self) -> Result<usize, Report<SessionStoreError>>;

    /// Run an FTS query over the index.
    ///
    /// Returns flat bm25-ranked hits plus total and per-session match counts.
    ///
    /// # Errors
    ///
    /// Returns [`SessionStoreError`] if the query fails — including FTS5
    /// syntax errors in `params.query`, which surface with the verbatim
    /// SQLite message attached.
    async fn search(
        &self,
        params: SearchParams,
    ) -> Result<SearchOutcome, Report<SessionStoreError>>;

    /// Load a window of entries around an anchor entry.
    ///
    /// `context` entries total are returned, centered on the anchor and
    /// clamped to the session's bounds. Returns `None` if the session does
    /// not exist, or a legible error if the anchor entry is not part of it.
    ///
    /// # Errors
    ///
    /// Returns [`SessionStoreError`] if the read fails.
    async fn fetch_window(
        &self,
        session_id: &SessionId,
        anchor: &ChatEntryId,
        context: usize,
    ) -> Result<Option<TranscriptWindow>, Report<SessionStoreError>>;

    /// Load the last `limit` entries of a session.
    ///
    /// Returns `None` if the session does not exist.
    ///
    /// # Errors
    ///
    /// Returns [`SessionStoreError`] if the read fails.
    async fn fetch_tail(
        &self,
        session_id: &SessionId,
        limit: usize,
    ) -> Result<Option<TranscriptWindow>, Report<SessionStoreError>>;

    /// Load the most recent `limit` entries of a session that belong to
    /// `view`, oldest first. With `before`, only entries strictly older than
    /// that entry are considered.
    ///
    /// Returns `None` if the session does not exist. A `before` anchor that
    /// is not part of the session is a legible error, as in
    /// [`Self::fetch_window`].
    ///
    /// The default pages backwards through [`Self::fetch_tail`] and filters
    /// by kind, so every store answers a view read without implementing
    /// anything. A store that can filter at the source overrides it: the
    /// default reads every entry a view drops on the way to the ones it keeps.
    ///
    /// # Errors
    ///
    /// Returns [`SessionStoreError`] if a read fails, or if `before` names an
    /// entry outside the session.
    async fn fetch_view(
        &self,
        session_id: &SessionId,
        view: TranscriptView,
        before: Option<&ChatEntryId>,
        limit: usize,
    ) -> Result<Option<TranscriptWindow>, Report<SessionStoreError>> {
        /// Raw entries the first page reads; each later page doubles.
        const FIRST_PAGE: usize = 256;

        let Some(probe) = self.fetch_tail(session_id, 1).await? else {
            return Ok(None);
        };
        let newest = probe.entries.last().map_or(0, |e| e.ordinal);
        let ceiling = match before {
            None => Some(newest),
            Some(anchor) => anchor_ordinal(self, session_id, anchor)
                .await?
                .checked_sub(1),
        };
        // A `before` anchor at the first entry leaves nothing older: an
        // empty window, not an error, exactly as a tail read of a session
        // with no matching entries is empty.
        let Some(ceiling) = ceiling else {
            return Ok(Some(TranscriptWindow {
                session_id: session_id.clone(),
                title: probe.title,
                total_entries: probe.total_entries,
                entries: Vec::new(),
            }));
        };
        let mut page = FIRST_PAGE.min(ceiling + 1).max(1);
        loop {
            let span = (newest - ceiling) + page;
            let Some(tail) = self.fetch_tail(session_id, span).await? else {
                return Ok(None);
            };
            let reached_start = tail.entries.first().is_none_or(|e| e.ordinal == 0);
            let exhausted = tail.entries.len() < span;
            let matched = view_matches(tail.entries, view, ceiling, limit);
            if matched.len() >= limit || reached_start || exhausted {
                return Ok(Some(TranscriptWindow {
                    session_id: tail.session_id,
                    title: tail.title,
                    total_entries: tail.total_entries,
                    entries: matched,
                }));
            }
            page = page.saturating_mul(2);
        }
    }

    /// Shut down the store, performing any cleanup or flush operations.
    ///
    /// Called once during application shutdown. Implementations may use
    /// this to delete stale data, fsync, flush WAL, etc. The default
    /// implementation is a no-op.
    ///
    /// # Errors
    ///
    /// Returns [`SessionStoreError`] if the cleanup fails.
    async fn shutdown(&self) -> Result<(), Report<SessionStoreError>> {
        Ok(())
    }
}

/// Resolves an entry's ordinal within a session through the window read
/// every store already implements.
///
/// # Errors
///
/// Returns [`SessionStoreError`] when the entry is not part of the session.
async fn anchor_ordinal<S: SessionStore + ?Sized>(
    store: &S,
    session_id: &SessionId,
    anchor: &ChatEntryId,
) -> Result<usize, Report<SessionStoreError>> {
    let window = store.fetch_window(session_id, anchor, 1).await?;
    window
        .and_then(|w| w.entries.into_iter().find(|e| e.entry.id == *anchor))
        .map(|e| e.ordinal)
        .ok_or_else(|| {
            Report::new(SessionStoreError).attach(format!(
                "entry {anchor} was not found in session {session_id} - it may belong to another \
                 session; re-run session_search to locate an entry in this session"
            ))
        })
}

/// Keeps the `limit` most recent entries at or below `ceiling` that belong to
/// `view`, oldest first.
fn view_matches(
    entries: Vec<TranscriptEntry>,
    view: TranscriptView,
    ceiling: usize,
    limit: usize,
) -> Vec<TranscriptEntry> {
    let mut kept: Vec<_> = entries
        .into_iter()
        .filter(|item| item.ordinal <= ceiling && view.includes(&item.entry.kind))
        .collect();
    let overflow = kept.len().saturating_sub(limit.max(1));
    kept.drain(..overflow).for_each(drop);
    kept
}

impl std::fmt::Debug for dyn SessionStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SessionStore")
            .field("name", &self.name())
            .finish()
    }
}
