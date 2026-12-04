//! Coherent durable session snapshot exchanged between state and storage.

use std::collections::{BTreeSet, HashMap};

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use serde_json::Value as JsonValue;

use jinn_bot_msg::{BotBehavior, BotReport, BotTrigger, default_seed_template};
use jinn_core_types::WorkingInterval;
use jinn_core_types::{ChatEntry, ChatEntryKind, NameFilter, SessionId, SessionProfile};
use jinn_session_lifecycle_msg::LifecycleScriptState;
use jinn_session_msg::SessionOrigin;
use jinn_session_store_msg::SessionState;
use jinn_token_count_msg::TokenRecord;
use jinn_tools_msg::TaskList;

use crate::core::SessionCore;
use crate::fields::{LifecycleArgs, default_prep_mode};
use marked_path::{Absolute, MarkedPathBuf};

/// Monotonic in-process revision for one authoritative session capture.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
pub struct SessionRevision(u64);

impl SessionRevision {
    /// Creates a revision from a monotonic counter value.
    #[must_use]
    pub const fn new(value: u64) -> Self {
        Self(value)
    }

    /// Returns the underlying counter value.
    #[must_use]
    pub const fn get(self) -> u64 {
        self.0
    }
}

impl From<u64> for SessionRevision {
    fn from(value: u64) -> Self {
        Self::new(value)
    }
}

impl From<SessionRevision> for u64 {
    fn from(value: SessionRevision) -> Self {
        value.get()
    }
}

/// Flat durable metadata for one session revision.
///
/// Runtime-only clocks, phase state, input/UI state, and MCP connection state
/// are intentionally absent. `session_state` is derived from the authoritative
/// `sessions.archived` column when metadata is written, preserving the legacy
/// flat metadata shape.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionSnapshotMetadata {
    /// Unique identifier for this session.
    pub session_id: SessionId,
    /// Human-readable title.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Last durable update timestamp.
    pub updated_at: Timestamp,
    /// Session creation timestamp.
    pub created_at: Timestamp,
    /// Provider and prompt policy for this session.
    pub profile: SessionProfile,
    /// Working directory captured at this revision.
    pub cwd: MarkedPathBuf<Absolute>,
    /// Parent session for forks and subagents.
    #[serde(default)]
    pub parent_session: Option<SessionId>,
    /// Highest inherited entry ordinal for a fork.
    #[serde(default)]
    pub fork_ordinal: Option<usize>,
    /// Creation path for this session.
    #[serde(default)]
    pub origin: SessionOrigin,
    /// Project association stamped at session creation.
    #[serde(default)]
    pub project: Option<MarkedPathBuf<Absolute>>,
    /// Compatibility storage for existing serialized extensions.
    #[serde(default)]
    pub blobs: HashMap<String, JsonValue>,
    /// Lifecycle selector captured at creation.
    #[serde(default)]
    pub lifecycle_name: Option<String>,
    /// Replayed lifecycle arguments, as ordered name-value pairs.
    #[serde(default)]
    pub lifecycle_args: LifecycleArgs,
    /// The workflow-local TOML file the lifecycle was resolved from.
    /// Absent for jinn.toml lifecycles.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lifecycle_source: Option<String>,
    /// One-way lifecycle script progress.
    #[serde(default)]
    pub lifecycle_script_state: LifecycleScriptState,
    /// Durable task list owned by tools at runtime.
    #[serde(default)]
    pub task_list: TaskList,
    /// Durable MCP enablement set.
    #[serde(default)]
    pub enabled_mcp_servers: BTreeSet<String>,
    /// Whether this session may be persisted.
    #[serde(default = "crate::fields::default_persist")]
    pub persist: bool,
    /// Loaded/archived state, reconstructed from the sessions table.
    #[serde(skip, default)]
    pub session_state: SessionState,
    /// Library membership, reconstructed from the sessions table.
    #[serde(skip, default)]
    pub in_library: bool,
    /// `true` when the assembled system prompt omits the harness-authored
    /// date and cwd lines. A real key in the blob, so a reloaded session
    /// assembles the prompt it was built with.
    #[serde(default)]
    pub bare_system_prompt: bool,
    /// The routing tag this session sends every turn through, when the
    /// caller asked for one; `None` is the model's seed. A real key in the
    /// blob, so a reloaded session routes the same way.
    #[serde(default)]
    pub endpoint_override: Option<String>,
    /// The decision model this session's `decide` calls use when the call
    /// names none; `None` is the seed. Absent in older blobs.
    #[serde(default)]
    pub decision_model_override: Option<String>,
    /// What a run in a bot sees of the conversation.
    #[serde(default)]
    pub behavior: BotBehavior,
    /// Whether the bot is still being composed.
    ///
    /// Absent means composing, the state `N` creates a bot in: a
    /// bool has no third value, so the default is the answer rather than a
    /// sentinel standing in for one.
    #[serde(default = "default_prep_mode")]
    pub prep_mode: bool,
    /// The condition that causes an automatic bot re-run.
    #[serde(default)]
    pub trigger: BotTrigger,
    /// User-editable seed text used to inject the prior report.
    #[serde(default = "default_seed_template")]
    pub seed_template: String,
    /// The bot's append-only report log.
    #[serde(default)]
    pub reports: Vec<BotReport>,
    /// The workflow-local TOML file a workflow bot loaded from.
    /// Absent for personal bots.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workflow_source: Option<jinn_core_types::BotSourcePath>,
    /// Wall-clock intervals during which this session was working.
    ///
    /// Persisted in the metadata blob, so working time survives a restart.
    /// Absent in a snapshot written before working time was recorded, and
    /// that session's pre-existing working time is not recoverable — it is
    /// better to under-report than to invent a number.
    ///
    /// Omitted when empty, so a session that never worked persists a blob
    /// byte-identical to one written before this field existed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub working_intervals: Vec<WorkingInterval>,
}

impl From<&SessionCore> for SessionSnapshotMetadata {
    fn from(core: &SessionCore) -> Self {
        Self {
            session_id: core.identity.session_id.clone(),
            title: core.identity.title.clone(),
            updated_at: core.identity.updated_at,
            created_at: core.identity.created_at,
            profile: core.integrations.profile.clone(),
            cwd: core.lifecycle.cwd.clone(),
            parent_session: core.identity.parent_session.clone(),
            fork_ordinal: core.identity.fork_ordinal,
            origin: core.identity.origin,
            project: core.identity.project.clone(),
            blobs: core.integrations.blobs.clone(),
            lifecycle_name: core.lifecycle.lifecycle_name.clone(),
            lifecycle_args: core.lifecycle.lifecycle_args.clone(),
            lifecycle_source: core.lifecycle.lifecycle_source.clone(),
            lifecycle_script_state: core.lifecycle.lifecycle_script_state,
            task_list: core.history_work.task_list.clone(),
            enabled_mcp_servers: core.integrations.enabled_mcp_servers.clone(),
            persist: core.storage.persist,
            session_state: core.storage.session_state,
            in_library: core.storage.in_library,
            bare_system_prompt: core.storage.bare_system_prompt,
            endpoint_override: core.storage.endpoint_override.clone(),
            decision_model_override: core.storage.decision_model_override.clone(),
            behavior: core.bot.behavior,
            prep_mode: core.bot.prep_mode,
            trigger: core.bot.trigger,
            seed_template: core.bot.seed_template.clone(),
            reports: core.bot.reports.clone(),
            workflow_source: core.bot.workflow_source.clone(),
            // Working time is NOT read from the core. It lives in the
            // work-time slice's cell, and copying it onto the core would give
            // it a second home with a second writer. The store actor stamps it
            // onto the snapshot after capture; a snapshot captured anywhere
            // else carries none, which reads as "this session has not worked"
            // rather than inventing a number.
            working_intervals: Vec::new(),
        }
    }
}

impl From<SessionSnapshotMetadata> for SessionCore {
    fn from(metadata: SessionSnapshotMetadata) -> Self {
        let mut core = Self::default();
        core.identity.session_id = metadata.session_id;
        core.identity.title = metadata.title;
        core.identity.updated_at = metadata.updated_at;
        core.identity.created_at = metadata.created_at;
        core.integrations.profile = metadata.profile;
        core.lifecycle.cwd = metadata.cwd;
        core.identity.parent_session = metadata.parent_session;
        core.identity.fork_ordinal = metadata.fork_ordinal;
        core.identity.origin = metadata.origin;
        core.identity.project = metadata.project;
        core.integrations.blobs = metadata.blobs;
        core.lifecycle.lifecycle_name = metadata.lifecycle_name;
        core.lifecycle.lifecycle_args = metadata.lifecycle_args;
        core.lifecycle.lifecycle_source = metadata.lifecycle_source;
        core.lifecycle.lifecycle_script_state = metadata.lifecycle_script_state;
        core.history_work.task_list = metadata.task_list;
        core.integrations.enabled_mcp_servers = metadata.enabled_mcp_servers;
        core.storage.persist = metadata.persist;
        core.storage.session_state = metadata.session_state;
        core.storage.in_library = metadata.in_library;
        core.storage.bare_system_prompt = metadata.bare_system_prompt;
        core.storage.endpoint_override = metadata.endpoint_override;
        core.storage.decision_model_override = metadata.decision_model_override;
        core.bot.behavior = metadata.behavior;
        core.bot.prep_mode = metadata.prep_mode;
        core.bot.trigger = metadata.trigger;
        core.bot.seed_template = metadata.seed_template;
        core.bot.reports = metadata.reports;
        core.bot.workflow_source = metadata.workflow_source;
        core
    }
}

/// Complete durable state captured from one authoritative session revision.
///
/// History excludes transient UI hints because the store never persists them.
/// Attachments remain embedded in their `ChatEntry` values until the SQLite
/// adapter normalizes them into `entry_blobs` within the same transaction.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionSnapshot {
    /// In-process monotonic capture revision.
    pub revision: SessionRevision,
    /// Flat durable session metadata.
    pub metadata: SessionSnapshotMetadata,
    /// Ordered persisted conversation entries, including attachments.
    pub entries: Vec<ChatEntry>,
    /// Ordered token-accounting ledger.
    pub token_ledger: Vec<TokenRecord>,
}

impl SessionSnapshot {
    /// Derives a durable child snapshot from this coherent source snapshot.
    ///
    /// The child inherits durable metadata and entries through the inclusive
    /// `at_ordinal` boundary. It receives fresh identity timestamps, fork
    /// identity, and the source id as its parent. The subagent task-tool
    /// suppression is removed while every other profile policy is preserved.
    #[must_use]
    pub fn forked_from(&self, new_session_id: SessionId, at_ordinal: usize) -> Self {
        let mut metadata = self.metadata.clone();
        metadata.session_id = new_session_id;
        metadata.updated_at = Timestamp::now();
        metadata.created_at = metadata.updated_at;
        metadata.parent_session = Some(self.metadata.session_id.clone());
        metadata.fork_ordinal = Some(at_ordinal);
        metadata.origin = SessionOrigin::Fork;
        metadata.session_state = SessionState::Loaded;
        // A fork is a new session with its own list membership: it does not
        // inherit its source's library placement, any more than it inherits
        // its source's archived state.
        metadata.in_library = false;
        // A fork has taken no transcript snapshots of its own, whatever its
        // source took: the marker on its row must agree with what `gs` would
        // list for it, which is nothing.
        metadata.profile.snapshot_count = 0;
        // A fork of a session with no tool filter still has to have the task
        // tool permitted, and "no filter" cannot be edited in place: a
        // subagent inheriting nothing needs its filter to name the task tool
        // only in allow mode, or to withhold it in deny mode. So an absent
        // filter is materialized as the filter an absence inherits before
        // the one name is added to it.
        let mut forked_filter = metadata
            .profile
            .tool_filter
            .clone()
            .unwrap_or_else(NameFilter::inherited);
        forked_filter.permit(jinn_tools_msg::SPAWN_SUBAGENT_TOOL_NAME);
        metadata.profile.tool_filter = Some(forked_filter);
        // Working time is per-session and is not inherited: a fork is a new
        // session that has not worked yet. Inheriting the parent's span would
        // bill the child for the parent's history.
        metadata.working_intervals = Vec::new();

        Self {
            revision: SessionRevision::new(1),
            metadata,
            entries: self.entries.iter().take(at_ordinal + 1).cloned().collect(),
            // Token records are turn-level accounting and were not inherited by
            // historical forks. Keep that behavior while making the child a
            // complete snapshot with an explicit empty ledger.
            token_ledger: Vec::new(),
        }
    }

    /// Derives a transcript snapshot from this snapshot: the whole history
    /// as it stands, kept as a child of this session before a Freehand edit
    /// rewrites it.
    ///
    /// Unlike [`Self::forked_from`], nothing is truncated and the tool
    /// filter is left exactly as the source has it: a snapshot is a record
    /// of what the context was, never a session that runs, so it has no
    /// use for a subagent permit and no boundary to cut at.
    #[must_use]
    pub fn snapshot_before_edit(&self, new_session_id: SessionId) -> Self {
        let mut metadata = self.metadata.clone();
        metadata.session_id = new_session_id;
        metadata.updated_at = Timestamp::now();
        metadata.created_at = metadata.updated_at;
        metadata.parent_session = Some(self.metadata.session_id.clone());
        metadata.fork_ordinal = Some(self.entries.len().saturating_sub(1));
        metadata.origin = SessionOrigin::SelfEdit;
        metadata.session_state = SessionState::Loaded;
        // A record has no list membership of its own.
        metadata.in_library = false;
        // It never works, so it is never billed for the source's time.
        metadata.working_intervals = Vec::new();
        // Nor has it taken snapshots of its own.
        metadata.profile.snapshot_count = 0;

        Self {
            revision: SessionRevision::new(1),
            metadata,
            entries: self.entries.clone(),
            token_ledger: Vec::new(),
        }
    }

    /// Returns this snapshot's session identifier.
    #[must_use]
    pub fn session_id(&self) -> &SessionId {
        &self.metadata.session_id
    }

    /// Returns the snapshot title.
    #[must_use]
    pub fn title(&self) -> Option<&str> {
        self.metadata.title.as_deref()
    }

    /// Returns the snapshot working directory.
    #[must_use]
    pub fn cwd(&self) -> &MarkedPathBuf<Absolute> {
        &self.metadata.cwd
    }

    /// Returns the snapshot parent session.
    #[must_use]
    pub fn parent_session(&self) -> &Option<SessionId> {
        &self.metadata.parent_session
    }

    /// Returns the highest inherited entry ordinal for a fork.
    #[must_use]
    pub const fn fork_ordinal(&self) -> Option<usize> {
        self.metadata.fork_ordinal
    }

    /// Returns the creation origin.
    #[must_use]
    pub const fn origin(&self) -> SessionOrigin {
        self.metadata.origin
    }

    /// Returns the selected model.
    #[must_use]
    pub const fn model_selection(&self) -> &jinn_core_types::ModelSelection {
        &self.metadata.profile.model
    }

    /// Returns the complete provider and prompt policy.
    #[must_use]
    pub const fn profile(&self) -> &SessionProfile {
        &self.metadata.profile
    }

    /// Returns the project association.
    #[must_use]
    pub fn project(&self) -> Option<&MarkedPathBuf<Absolute>> {
        self.metadata.project.as_ref()
    }

    /// Returns the selected persona.
    #[must_use]
    pub fn persona_name(&self) -> &str {
        &self.metadata.profile.persona_name
    }

    /// Returns the lifecycle selector.
    #[must_use]
    pub fn lifecycle_name(&self) -> Option<&str> {
        self.metadata.lifecycle_name.as_deref()
    }

    /// Returns the lifecycle arguments.
    #[must_use]
    pub const fn lifecycle_args(&self) -> &LifecycleArgs {
        &self.metadata.lifecycle_args
    }

    /// Returns the workflow-local lifecycle file the lifecycle resolved
    /// from, if any.
    #[must_use]
    pub fn lifecycle_source(&self) -> Option<&str> {
        self.metadata.lifecycle_source.as_deref()
    }

    /// Returns the lifecycle script progression.
    #[must_use]
    pub const fn lifecycle_script_state(&self) -> LifecycleScriptState {
        self.metadata.lifecycle_script_state
    }

    /// Returns whether this session is eligible for persistence.
    #[must_use]
    pub const fn persist(&self) -> bool {
        self.metadata.persist
    }

    /// Returns the loaded/archived state.
    #[must_use]
    pub const fn session_state(&self) -> SessionState {
        self.metadata.session_state
    }

    /// Returns the ordered persisted conversation entries.
    #[must_use]
    pub fn history(&self) -> &[ChatEntry] {
        &self.entries
    }

    /// Returns the ordered token-accounting ledger.
    #[must_use]
    pub fn token_ledger(&self) -> &[TokenRecord] {
        &self.token_ledger
    }

    /// Reconstructs a complete live session from this coherent snapshot.
    ///
    /// The returned session has fresh runtime-only state and is not visible to
    /// callers until their state container publishes it. Its capture counter
    /// starts fresh, so a caller that re-saves a restored session must have
    /// told storage what floor to resume above — see
    /// [`Self::restore_live_above`].
    #[must_use]
    pub fn restore_live(self) -> crate::chat_session::ChatSessionState {
        self.restore_live_above(SessionRevision::new(0))
    }

    /// Reconstructs a live session whose captures resume above `floor`.
    ///
    /// Storage refuses a write whose revision it has already accepted, and it
    /// keeps that record for the whole process run. A session rebuilt from
    /// storage therefore has to start its capture numbering above the last
    /// revision written for it, or its next save is refused as stale and its
    /// next archive fails outright.
    #[must_use]
    pub fn restore_live_above(
        self,
        floor: SessionRevision,
    ) -> crate::chat_session::ChatSessionState {
        let mut session = crate::chat_session::ChatSessionState::default();
        session.set_core(self.into_core_resuming_after(floor));
        session
    }

    /// Reconstructs a live session core from this coherent snapshot.
    #[must_use]
    pub fn into_core(self) -> SessionCore {
        self.into_core_resuming_after(SessionRevision::new(0))
    }

    /// Reconstructs a live session core whose captures resume above `floor`.
    ///
    /// Stored `Pending` tool results are swept to `Failure` here, the one
    /// boundary every load path crosses: a `Pending` in storage is a turn
    /// that never finalized (a crash mid-tool-loop, a bug-21-era straggler),
    /// and an unresolved batch makes the context converter strip the whole
    /// assistant tool-call block — erasing tool history including sibling
    /// successes. A live session never carries `Pending` across a settle,
    /// so the sweep can only ever touch storage residue.
    #[must_use]
    pub fn into_core_resuming_after(self, floor: SessionRevision) -> SessionCore {
        let mut core = SessionCore::from(self.metadata);
        core.resume_captures_after(floor);
        core.restore_history(self.entries);
        core.restore_token_ledger(self.token_ledger);
        let swept = core.ephemeral_sweep_pending_tool_results();
        if swept > 0 {
            tracing::info!(
                swept,
                session_id = %core.identity.session_id,
                "swept stored Pending tool results to Failure on load"
            );
        }
        core
    }
}

impl From<(SessionRevision, &SessionCore)> for SessionSnapshot {
    fn from((revision, core): (SessionRevision, &SessionCore)) -> Self {
        let entries = core
            .history_work
            .history
            .iter()
            .filter(|entry| !matches!(entry.kind, ChatEntryKind::Transient(_)))
            .cloned()
            .collect();
        Self {
            revision,
            metadata: SessionSnapshotMetadata::from(core),
            entries,
            token_ledger: core.history_work.token_ledger.clone(),
        }
    }
}

#[cfg(test)]
mod snapshot_before_edit_tests {
    #![allow(
        clippy::expect_used,
        clippy::panic,
        clippy::indexing_slicing,
        reason = "test code"
    )]
    use super::SessionSnapshot;
    use crate::ChatSessionState;
    use jinn_core_types::{ChatEntry, SessionId};
    use jinn_session_msg::SessionOrigin;
    use jinn_session_store_msg::SessionState;

    /// A live three-entry session, as a snapshot.
    fn source() -> SessionSnapshot {
        let mut session = ChatSessionState::new();
        session.push_entry(ChatEntry::user("a"));
        session.push_entry(ChatEntry::user("b"));
        session.push_entry(ChatEntry::user("c"));
        session.capture_snapshot()
    }

    fn texts(snapshot: &SessionSnapshot) -> Vec<String> {
        snapshot
            .entries
            .iter()
            .map(|entry| entry.text().clone())
            .collect()
    }

    /// The source, having taken three snapshots of itself.
    fn source_with_snapshots() -> SessionSnapshot {
        let mut source = source();
        source.metadata.profile.snapshot_count = 3;
        source
    }

    #[rstest::rstest]
    fn a_snapshot_is_a_self_edit_child_of_its_source() {
        // Given a live session and a fresh id for its snapshot.
        let source = source();
        let id = SessionId::new();

        // When deriving the snapshot.
        let snapshot = source.snapshot_before_edit(id.clone());

        // Then it is parented to the source and marked as a transcript snapshot.
        assert_eq!(snapshot.session_id(), &id);
        assert_eq!(
            snapshot.metadata.parent_session,
            Some(source.session_id().clone())
        );
        assert_eq!(snapshot.metadata.origin, SessionOrigin::SelfEdit);
    }

    #[rstest::rstest]
    fn a_snapshot_holds_the_whole_history() {
        // Given a three-entry session.
        let source = source();

        // When deriving the snapshot.
        let snapshot = source.snapshot_before_edit(SessionId::new());

        // Then every entry is kept, unlike a fork's cut at an ordinal.
        assert_eq!(texts(&snapshot), ["a", "b", "c"]);
        assert_eq!(snapshot.metadata.fork_ordinal, Some(2));
    }

    #[rstest::rstest]
    fn a_snapshot_leaves_the_tool_filter_as_the_source_has_it() {
        // Given a session with no tool filter at all.
        let source = source();

        // When deriving the snapshot.
        let snapshot = source.snapshot_before_edit(SessionId::new());

        // Then no filter is materialized: a fork would have added one.
        assert!(snapshot.metadata.profile.tool_filter.is_none());
    }

    #[rstest::rstest]
    fn a_snapshot_is_loaded_but_unlisted_and_unbilled() {
        // Given a session with recorded working time.
        let mut session = ChatSessionState::new();
        session.push_entry(ChatEntry::user("a"));
        let mut source = session.capture_snapshot();
        let at = jiff::Timestamp::from_second(1_000_000_000).expect("valid time");
        source.metadata.working_intervals = vec![jinn_core_types::WorkingInterval::closed(at, at)];

        // When deriving the snapshot and loading it back the way jinn opens one.
        let snapshot = source.snapshot_before_edit(SessionId::new());
        let restored = snapshot
            .clone()
            .restore_live_above(crate::SessionRevision::new(0));

        // Then it is loaded, hidden from every list, and carries no time.
        assert_eq!(snapshot.metadata.session_state, SessionState::Loaded);
        assert!(!restored.is_listed());
        assert_eq!(snapshot.metadata.working_intervals, Vec::new());
    }

    #[rstest::rstest]
    fn a_snapshot_does_not_inherit_its_sources_snapshot_count() {
        // Given a session that has taken snapshots of itself.
        let source = source_with_snapshots();

        // When a snapshot of it is taken.
        let snapshot = source.snapshot_before_edit(SessionId::new());

        // Then the record starts with no snapshots of its own.
        assert_eq!(snapshot.metadata.profile.snapshot_count, 0);
    }

    #[rstest::rstest]
    fn a_fork_does_not_inherit_its_sources_snapshot_count() {
        // Given a session that has taken snapshots of itself.
        let source = source_with_snapshots();

        // When it is forked at its last entry.
        let fork = source.forked_from(SessionId::new(), 2);

        // Then the fork starts with no snapshots of its own.
        assert_eq!(fork.metadata.profile.snapshot_count, 0);
    }
}
