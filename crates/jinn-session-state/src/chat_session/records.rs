//! Activity records: token ledger, task list, context size, and the discovered caches.

use super::*;

impl ChatSessionState {
    /// Read-only access to the token ledger.
    pub fn token_ledger(&self) -> &[TokenRecord] {
        &self.core.history_work.token_ledger
    }

    /// Push a token record onto the ledger.
    ///
    /// Records are immutable once pushed - this is the only way to add them.
    pub fn push_token_record(&mut self, record: TokenRecord) {
        self.core.history_work.token_ledger.push(record);
    }

    /// The model a reader sees this session as using: the one its profile
    /// dispatches to, else the one its ledger last records.
    ///
    /// A decision node has no profile model — it is a record, not a
    /// conversation, and must never read as a dispatch target — but it did
    /// run on a model, and the ledger row names it. A session with neither
    /// has no model to show.
    #[must_use]
    pub fn model_display(&self) -> Option<&str> {
        let selected = self.model_selection();
        if !selected.is_no_provider() {
            return Some(selected.display_str());
        }
        self.token_ledger()
            .last()
            .and_then(|record| record.model_used.as_deref())
    }

    /// Records what one decision call consumed as a single ledger row, so
    /// the node's cost rolls into its caller's and the tree's totals through
    /// the existing summing.
    ///
    /// `None` records nothing: a call whose usage the provider did not
    /// report has an unknown cost, and an unknown cost must never be summed
    /// as a zero.
    pub fn push_decision_cost(
        &mut self,
        usage: Option<jinn_core_types::DecisionUsage>,
        served_model: &str,
    ) {
        let Some(usage) = usage else {
            return;
        };
        self.core.history_work.token_ledger.push(TokenRecord {
            timestamp: jiff::Timestamp::now(),
            tokens_sent: usage.input_tokens,
            tokens_received: usage.output_tokens,
            cost: usage.cost,
            model_used: Some(served_model.to_owned()),
            prompt_tokens: Some(usage.input_tokens),
            cached_tokens: None,
        });
    }

    /// Read-only access to this session's task list.
    pub fn task_list(&self) -> &jinn_tools_msg::TaskList {
        &self.core.history_work.task_list
    }

    /// Mutable access to this session's task list.
    pub fn task_list_mut(&mut self) -> &mut jinn_tools_msg::TaskList {
        &mut self.core.history_work.task_list
    }

    /// Update the last token record's received count and cost.
    ///
    /// Called when `StreamCompleted` arrives to finalize the pending record.
    ///
    /// # Errors
    ///
    /// Returns a [`StreamingError`] if the ledger is empty.
    pub fn finalize_last_token_record(
        &mut self,
        tokens_received: u32,
        cost: Option<f64>,
        model_used: Option<String>,
        prompt_tokens: Option<u32>,
        cached_tokens: Option<u32>,
    ) -> Result<(), StreamingError> {
        let last = self
            .core
            .history_work
            .token_ledger
            .last_mut()
            .ok_or(StreamingError::EmptyLedger)?;
        last.tokens_received = tokens_received;
        last.cost = cost;
        last.model_used = model_used;
        last.prompt_tokens = prompt_tokens;
        last.cached_tokens = cached_tokens;
        Ok(())
    }

    /// Sets `model_used` on the last token record (the placeholder pushed at enqueue time).
    /// This makes the model visible in the status bar immediately, before streaming completes.
    pub fn set_last_token_model(&mut self, model: String) {
        if let Some(last) = self.core.history_work.token_ledger.last_mut() {
            last.model_used = Some(model);
        }
    }

    /// The cached context size in tokens, if a prompt has been assembled.
    pub fn context_size(&self) -> Option<u32> {
        self.core.ephemeral.cached_context_size
    }

    /// Record an honest assembly's sizes: the prompt total and the
    /// constant floor's share of it (system prompt, skills, shipped tool
    /// schemas).
    ///
    /// The only production writer is the context-size actor, and the pair
    /// must land together — a total without its system half would make
    /// [`Self::work_size`] read `None` (gate passes) rather than a
    /// plausible-looking wrong number.
    pub fn set_context_sizes(&mut self, total: u32, system: u32) {
        self.core.ephemeral.cached_context_size = Some(total);
        self.core.ephemeral.cached_system_size = Some(system);
    }

    /// The work size in tokens: assembled total minus the constant floor
    /// — the conversation content alone.
    ///
    /// `None` unless both halves of the cached pair are present — after a
    /// compaction invalidation this reads `None` until the next honest
    /// recalc lands, which is exactly the behavior that stops a stale
    /// gate from re-firing on fresh history. The floor (system prompt,
    /// skills, shipped tool schemas) is constant across requests, so it
    /// is subtracted out here and can neither grow with the conversation
    /// nor sit at a compaction trigger's fire line.
    #[must_use]
    pub fn work_size(&self) -> Option<u32> {
        self.core
            .ephemeral
            .cached_context_size
            .zip(self.core.ephemeral.cached_system_size)
            .map(|(total, system)| total.saturating_sub(system))
    }

    /// Invalidate the cached size pair and bump the size generation.
    ///
    /// Called from the mutation drain when an applied batch carries a
    /// compaction-sourced mutation: the just-applied fold means the
    /// cached pre-compaction total no longer describes the session, and
    /// a gate reading it would re-fire on the fresh, tiny history.
    /// Gates read [`Self::work_size`] as `None` and pass until the next
    /// honest recalc.
    pub fn invalidate_sizes_bumping_generation(&mut self) {
        self.core.ephemeral.cached_context_size = None;
        self.core.ephemeral.cached_system_size = None;
        self.core.ephemeral.size_generation = self.core.ephemeral.size_generation.wrapping_add(1);
    }

    /// The current size generation: recalcs snapshot it before assembling.
    pub fn size_generation(&self) -> u64 {
        self.core.ephemeral.size_generation
    }

    /// Re-checks a recalc's snapshot: `true` when the generation moved
    /// since `snapshotted`, meaning the recalc's result is stale and its
    /// write must be discarded.
    #[must_use]
    pub fn size_generation_moved_since(&self, snapshotted: u64) -> bool {
        self.core.ephemeral.size_generation != snapshotted
    }

    // ----- Handoff compaction (per-session, process-local) -----

    /// Whether a handoff-compaction turn is in flight.
    pub fn is_handoff_pending(&self) -> bool {
        self.core.ephemeral.handoff_pending
    }

    /// Marks the handoff turn as in flight: the gate fired and the recap
    /// request replaced the pending dispatch.
    pub fn begin_handoff(&mut self) {
        self.core.ephemeral.handoff_pending = true;
    }

    /// Ends the handoff turn. Returns whether the caller owes the fold
    /// (`true` only when the turn was pending and reached its terminal
    /// success; `false` for a cancel, an error, or a turn that was never
    /// pending).
    ///
    /// A non-terminal outcome (stream-rule intercept, loop retry) leaves
    /// the flags untouched: the turn is still live and the fold still
    /// fires at its eventual terminal completion. A terminal outcome —
    /// success or failure — clears both handoff fields: the recap cycle's
    /// bookkeeping is done either way, and a failure leaves nothing owed.
    /// The success-path fold re-clears idempotently; on the mid-loop
    /// shape the fold's call here is the clear.
    pub fn end_handoff(&mut self, turn_is_over: bool) -> bool {
        if !self.core.ephemeral.handoff_pending {
            return false;
        }
        if turn_is_over {
            self.core.ephemeral.handoff_pending = false;
            self.core.ephemeral.handoff_continuation_owed = false;
            return true;
        }
        // Terminal failure: the turn is over, the fold is not owed, and
        // the owed-continuation marker must not orphan — the field pair
        // clears together.
        self.core.ephemeral.handoff_pending = false;
        self.core.ephemeral.handoff_continuation_owed = false;
        false
    }

    /// Clears both handoff fields outright — the cancel sweep's cleanup:
    /// the turn is gone, so nothing owes the fold and no continuation is
    /// owed. Canceling a handoff cancels the turn; there is no
    /// handoff-specific cancel path.
    pub fn abandon_handoff(&mut self) {
        self.core.ephemeral.handoff_pending = false;
        self.core.ephemeral.handoff_continuation_owed = false;
    }

    /// Record that the just-run fold excluded its set: the session has
    /// folded since the last User or Intersession entry, until the next
    /// such entry arrives. The gate refuses to fold again while this
    /// holds — a fire with nothing new to summarize would loop on the
    /// recap itself.
    pub fn set_last_fold_gathered(&mut self) {
        self.core.ephemeral.folded_since_last_user_turn = true;
    }

    /// Whether a fold has run since the last User or Intersession entry.
    #[must_use]
    pub fn folded_since_last_user_turn(&self) -> bool {
        self.core.ephemeral.folded_since_last_user_turn
    }

    /// A User or Intersession entry arrived: new task-bearing work exists
    /// for a fold to summarize, so re-arm the gate's fire line.
    pub fn note_user_turn_for_fold(&mut self) {
        self.core.ephemeral.folded_since_last_user_turn = false;
    }

    /// Records that the gate fired mid-loop: the replaced request was a
    /// live tool-loop continuation, so the recap's success must route
    /// back into the loop instead of ending the turn. Read (never
    /// cleared) by the completion routing; cleared alongside
    /// [`Self::is_handoff_pending`] by [`Self::end_handoff`] and
    /// [`Self::abandon_handoff`].
    pub fn set_handoff_continuation_owed(&mut self) {
        self.core.ephemeral.handoff_continuation_owed = true;
    }

    /// Whether the handoff replaced a mid-loop continuation, without
    /// clearing — the completion routing peeks this (together with
    /// [`Self::is_handoff_pending`]) to ack the recap's success as a loop
    /// continuation; the clears belong to [`Self::end_handoff`] and
    /// [`Self::abandon_handoff`].
    #[must_use]
    pub fn handoff_continuation_owed(&self) -> bool {
        self.core.ephemeral.handoff_continuation_owed
    }

    // ----- Context continuation (per-session, process-local) -----

    /// Whether a context continuation is in flight: the gate fired, the
    /// context was cleared, and the continuation prompt replaced the
    /// pending dispatch. While this holds the handoff gate passes too —
    /// one context cannot be both cleared and summarized at one boundary.
    pub fn is_continuation_pending(&self) -> bool {
        self.core.ephemeral.continuation_pending
    }

    /// Marks the continuation as in flight.
    pub fn begin_continuation(&mut self) {
        self.core.ephemeral.continuation_pending = true;
    }

    /// Ends the in-flight continuation. Returns whether it was pending and
    /// a loop continuation is owed (the prompt completed mid-loop and the
    /// live tool loop must resume). A non-pending or idle-direct
    /// continuation owes nothing. Clears both fields: the continuation has
    /// no post-clear work of its own — the clear already ran before the
    /// prompt dispatched — so every terminal outcome clears the same way.
    pub fn end_continuation(&mut self) -> bool {
        let owed = self.core.ephemeral.continuation_loop_owed;
        self.core.ephemeral.continuation_pending = false;
        self.core.ephemeral.continuation_loop_owed = false;
        owed
    }

    /// Records that the continuation replaced a mid-loop continuation, so
    /// the prompt's completion routes back into the live loop.
    pub fn set_continuation_loop_owed(&mut self) {
        self.core.ephemeral.continuation_loop_owed = true;
    }

    /// Whether the continuation replaced a mid-loop continuation, without
    /// clearing — the completion routing peeks this together with
    /// [`Self::is_continuation_pending`].
    #[must_use]
    pub fn continuation_loop_owed(&self) -> bool {
        self.core.ephemeral.continuation_loop_owed
    }

    // ----- Discovered resources (per-session, cwd-scoped) -----
    //
    // These are populated by the scan actors and read by prompt assembly and
    // the skill tool. They are NOT persisted.

    /// Returns the skills discovered for this session's cwd tree.
    pub fn discovered_skills(&self) -> &[Skill] {
        &self.core.ephemeral.discovered_skills
    }

    /// Returns the prompt templates discovered for this session's cwd tree.
    pub fn discovered_prompt_templates(&self) -> &PromptTemplateStore {
        &self.core.ephemeral.discovered_prompt_templates
    }

    /// Returns the context files discovered for this session's cwd tree.
    pub fn discovered_context_files(&self) -> &[jinn_context::ContextFile] {
        &self.core.ephemeral.discovered_context_files
    }

    /// Returns the static system-prompt section discovered for this session.
    pub fn discovered_static_section(&self) -> Option<&str> {
        self.core.ephemeral.discovered_static_section.as_deref()
    }

    /// Returns the workflows discovered for this session (launch-global).
    pub fn discovered_workflows(&self) -> &[Workflow] {
        &self.core.ephemeral.discovered_workflows
    }

    /// Replaces the discovered skills set for this session (scan-actor write path).
    pub fn set_discovered_skills(&mut self, skills: Vec<Skill>) {
        self.core.ephemeral.discovered_skills = skills;
    }

    /// Replaces the discovered prompt-template store for this session.
    pub fn set_discovered_prompt_templates(&mut self, store: PromptTemplateStore) {
        self.core.ephemeral.discovered_prompt_templates = store;
    }

    /// Replaces the discovered context files for this session.
    pub fn set_discovered_context_files(&mut self, files: Vec<jinn_context::ContextFile>) {
        self.core.ephemeral.discovered_context_files = files;
    }

    /// Replaces the static system-prompt section for this session
    /// (scan-actor write path). `None` clears the section.
    pub fn set_discovered_static_section(&mut self, section: Option<String>) {
        self.core.ephemeral.discovered_static_section = section;
    }

    /// Replaces the discovered workflows set for this session (scan-actor write path).
    pub fn set_discovered_workflows(&mut self, workflows: Vec<Workflow>) {
        self.core.ephemeral.discovered_workflows = workflows;
    }

    /// Returns `true` when this session opted out of environment discovery
    /// (`set_skip_environment_discovery`): its static section and project
    /// context files are never written, so neither reaches the prompt.
    #[must_use]
    pub fn skips_environment_discovery(&self) -> bool {
        self.core.ephemeral.skip_environment_discovery
    }

    /// Opts this session out of environment discovery: the session-init
    /// supervisor's writes of the static section and the project context
    /// files become no-ops for it. Set before the session's
    /// `SessionCreated` is published — the supervisor runs its scans once,
    /// on that event. Cleared writes are not restored; a session that opts
    /// back in is re-scanned by the next `ResourcesChanged`.
    pub fn set_skip_environment_discovery(&mut self, skip: bool) {
        self.core.ephemeral.skip_environment_discovery = skip;
    }

    /// Returns `true` when this session's assembled system prompt omits
    /// the harness-authored tail lines — current date and working
    /// directory (`set_bare_system_prompt`).
    #[must_use]
    pub fn is_bare_system_prompt(&self) -> bool {
        self.core.storage.bare_system_prompt
    }

    /// Omits the date and cwd tail lines from this session's assembled
    /// system prompt. Persisted with the session, so the choice survives
    /// a reload. The persona, tool, skill, and context-file sections are
    /// untouched: each is already gated on its own presence.
    pub fn set_bare_system_prompt(&mut self, bare: bool) {
        self.core.storage.bare_system_prompt = bare;
    }

    /// The routing tag this session's next request goes through by its own
    /// choice, when the session is on the model the route was chosen on.
    ///
    /// `None` when the session chose no route, and on every model but that
    /// one: the model's seeded endpoint then decides, exactly as for a
    /// session that never chose. The route is still held, and switching
    /// back to its model puts it in effect again.
    #[must_use]
    pub fn endpoint_override(&self) -> Option<&str> {
        self.core
            .storage
            .endpoint_override_on(&self.core.integrations.profile.model)
    }

    /// The route this session holds and the model it was chosen on, whether
    /// or not the session is on that model now.
    ///
    /// `None` when the session holds none. A caller handing a session's
    /// route to another session reads this, not [`Self::endpoint_override`],
    /// which reads `None` whenever the session is on another model.
    #[must_use]
    pub fn held_endpoint_route(&self) -> Option<EndpointRoute> {
        EndpointRoute::for_model(
            self.core.storage.endpoint_override.clone()?,
            &ModelSelection::Single(self.core.storage.endpoint_override_model.clone()?),
        )
    }

    /// Routes this session through `tag` from the model it is on now.
    /// `None` drops the route, so every model follows its own seeded
    /// endpoint. A later model switch holds the route for the model it was
    /// chosen on. Persisted with the session. The tag is not validated
    /// here: a `/run` validates it against the model's endpoint list before
    /// the session exists.
    pub fn set_endpoint_override(&mut self, tag: Option<String>) {
        let route = tag
            .and_then(|tag| EndpointRoute::for_model(tag, &self.core.integrations.profile.model));
        self.set_endpoint_route(route);
    }

    /// Holds `route` as this session's route, replacing any it held.
    ///
    /// For a caller that builds a session on a model it has not put on the
    /// profile yet. `None` drops the route.
    pub fn set_endpoint_route(&mut self, route: Option<EndpointRoute>) {
        self.core.storage.set_endpoint_route(route);
    }

    /// The decision model this session's `decide` calls use when the call
    /// names none, when the session has one of its own. `None` means the
    /// seed decides.
    pub fn decision_model_override(&self) -> Option<&str> {
        self.core.storage.decision_model_override.as_deref()
    }

    /// Makes every `decide` call in this session that names no model use
    /// `model`. `None` returns to the seed. Persisted with the session.
    pub fn set_decision_model_override(&mut self, model: Option<String>) {
        self.core.storage.decision_model_override = model;
    }

    /// The name of the session profile last loaded onto this session, when
    /// one was.
    ///
    /// `None` until a profile is loaded. It names what was loaded, not
    /// whether the session still matches it: a setting changed by hand
    /// afterwards leaves it unchanged.
    #[must_use]
    pub fn profile_name(&self) -> Option<&str> {
        self.core.storage.profile_name.as_deref()
    }

    /// Records `name` as the session profile this session was last loaded
    /// from. `None` forgets it. Persisted with the session, so a reloaded
    /// session still names the profile.
    pub fn set_profile_name(&mut self, name: Option<String>) {
        self.core.storage.profile_name = name;
    }

    /// Restore the token ledger from persisted data.
    pub fn restore_token_ledger(&mut self, records: Vec<TokenRecord>) {
        self.core.history_work.token_ledger = records;
    }

    /// Restore the parent session from persisted data.
    pub fn restore_parent_session(&mut self, parent: Option<SessionId>) {
        self.core.identity.parent_session = parent;
    }

    /// Restore the updated_at timestamp from persisted data.
    pub fn restore_updated_at(&mut self, ts: jiff::Timestamp) {
        self.core.identity.updated_at = ts;
    }

    /// Restore the creation timestamp from persisted data.
    pub fn restore_created_at(&mut self, ts: jiff::Timestamp) {
        self.core.identity.created_at = ts;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ledger_row(model: &str) -> TokenRecord {
        TokenRecord {
            timestamp: jiff::Timestamp::now(),
            tokens_sent: 10,
            tokens_received: 2,
            cost: None,
            model_used: Some(model.to_owned()),
            prompt_tokens: None,
            cached_tokens: None,
        }
    }

    #[rstest::rstest]
    #[test]
    fn model_display_is_the_profile_model_when_the_session_has_one() {
        // Given a session whose profile selects a model, and a ledger row naming another.
        let mut session = ChatSessionState::new();
        session.set_model(ModelSelection::Single("openai/gpt-4".to_owned()));
        session.push_token_record(ledger_row("typesafe/jev-1.14"));

        // When reading the model a reader sees.
        let shown = session.model_display();

        // Then it is the profile's model, not the ledger's.
        assert_eq!(shown, Some("openai/gpt-4"));
    }

    #[rstest::rstest]
    #[test]
    fn model_display_falls_back_to_the_ledgers_last_model_with_no_profile_model() {
        // Given a session with no selected model and a ledger row naming the model that ran.
        let mut session = ChatSessionState::new();
        session.push_token_record(ledger_row("typesafe/jev-1.14"));

        // When reading the model a reader sees.
        let shown = session.model_display();

        // Then it is the ledger's model.
        assert_eq!(shown, Some("typesafe/jev-1.14"));
    }

    #[rstest::rstest]
    #[test]
    fn model_display_is_none_with_no_profile_model_and_no_ledger_row() {
        // Given a fresh session: no selected model, nothing recorded.
        let session = ChatSessionState::new();

        // When reading the model a reader sees.
        let shown = session.model_display();

        // Then there is no model to show.
        assert_eq!(shown, None);
    }
}
