//! Miscellaneous handlers - skills refresh display and history mutation intake.

use super::super::SessionPersistenceActor;
use jinn_context_assembly_msg::ContextOverrideChanged;
use jinn_kernel::common::actor_deps::BusPublish;
use jinn_session_history_msg::SubmitHistoryMutations;
use jinn_skills_msg::{Skill, SkillsLoaded};
use jinn_slices::PhaseView;

use jinn_kernel::protocol::ChatEntry;
use jinn_preferences_config::schemas::AutoPruneConfig;

impl SessionPersistenceActor {
    /// Pushes a transient entry listing discovered skills.
    pub(in crate::session_actor) fn on_skills_loaded(&self, event: &SkillsLoaded) {
        // Only show a message when the skill picker is active (manual refresh).
        // Startup scans arrive while no picker is open.
        //
        // The picker is slice-owned, so its open state is a question about the
        // focus scope rather than a picker kind: the skills slice pushes its
        // own dynamic scope, and asking "is that scope on top?" keeps this
        // handler free of any picker identity.
        let is_picker_active = {
            let state = self.state.read();
            matches!(
                state.frontend.scope(),
                jinn_kernel::FocusScope::Dynamic(ref scope) if scope == &jinn_skills_msg::skill_picker_scope()
            )
        };

        if !is_picker_active {
            return;
        }

        let content = if let Some(err) = &event.error {
            format!("Skills refresh failed: {err}")
        } else if event.skills.is_empty() {
            "Skills refreshed: no skills found".to_owned()
        } else {
            build_skills_refresh_message(&event.skills)
        };

        self.state.with_session(|view| {
            if let Some(session) = view.session.map().get_mut(&event.session_id) {
                session.push_entry(ChatEntry::transient(content));
            }
        });
    }

    /// Routes a batch of history mutations from a worker.
    ///
    /// Workers submit `Vec<HistoryMutation>` batches via the
    /// `SubmitHistoryMutations` command. The batch splits two ways:
    ///
    /// - everything that is **not** a prune `ForcedExclude` routes at once,
    ///   under the write lock — it needs no token cost;
    /// - the prune `ForcedExclude` mutations need each entry's token cost so
    ///   the accumulator can count them, and tokenizing is a CPU-bound pass
    ///   that must not run on this actor's task. The actor snapshots the
    ///   cache misses; a warm cache routes them at once, a cold one publishes
    ///   [`ResolveTokenCosts`] and returns, and
    ///   [`handle_token_costs_resolved`] routes them when the worker answers.
    ///
    /// Either way the session applies immediately when idle (no active
    /// stream); otherwise mutations are deferred until the next stream
    /// completion. The previous shape tokenized the misses inside this
    /// handler, parking the actor — and every session's load, input and
    /// cancel — for the length of the pass.
    pub(in crate::session_actor) async fn handle_submit_history_mutations(
        &self,
        payload: &SubmitHistoryMutations,
    ) {
        if payload.mutations.is_empty() {
            return;
        }

        // Step A: one indexed pass under the read guard, splitting the prune
        // targets into cache hits and misses carrying their text.
        let (hits, misses) = self.snapshot_prune_costs(&payload.session_id, &payload.mutations);

        // Everything that needs no cost routes now, so a cold cache never
        // delays a ForcedInclude or an insert behind the tokenizing hop.
        let (non_prune, prune): (Vec<_>, Vec<_>) = payload
            .mutations
            .iter()
            .cloned()
            .partition(|mutation| !is_prune_override(mutation));
        self.route_history_mutations(&payload.session_id, &non_prune, &hits)
            .await;

        if misses.is_empty() {
            // Warm cache: every prune target already has a cost.
            self.route_history_mutations(&payload.session_id, &prune, &hits)
                .await;
            return;
        }

        // Cold cache: hand the misses to the worker and return. The prune
        // mutations ride along and route when the costs come back.
        self.publish(super::super::token_cost_worker::ResolveTokenCosts {
            session_id: payload.session_id.clone(),
            misses,
            pending: prune,
        })
        .await;
    }

    /// Routes a prune batch once the worker has costed its entries.
    ///
    /// The resolver's arrival is the mailbox's own ordering: any cancel or
    /// input that landed while the pass ran was handled first. Costs the
    /// pass could not produce are `0`, the accumulator's contract.
    pub(in crate::session_actor) async fn handle_token_costs_resolved(
        &self,
        payload: &super::super::token_cost_worker::TokenCostsResolved,
    ) {
        let costs: std::collections::HashMap<jinn_core_types::ChatEntryId, u32> =
            payload.costs.iter().cloned().collect();
        self.route_history_mutations(&payload.session_id, &payload.pending, &costs)
            .await;
    }

    /// Snapshots the token costs of a batch's prune `ForcedExclude` entries.
    ///
    /// One indexed pass over the history under a single read guard: every
    /// distinct prune target is either a cache hit, or a miss carrying the
    /// text the worker will tokenize. An entry no longer in the history is
    /// neither — it routes with cost `0` like any unresolvable entry.
    fn snapshot_prune_costs(
        &self,
        session_id: &jinn_core_types::SessionId,
        mutations: &[jinn_core_types::HistoryMutation],
    ) -> (
        std::collections::HashMap<jinn_core_types::ChatEntryId, u32>,
        Vec<(jinn_core_types::ChatEntryId, String)>,
    ) {
        let state = self.state.read();
        let entries_by_id: std::collections::HashMap<&jinn_core_types::ChatEntryId, &ChatEntry> =
            state
                .session
                .get(session_id)
                .map_or_else(std::collections::HashMap::new, |session| {
                    session.history().iter().map(|e| (&e.id, e)).collect()
                });
        let mut hits = std::collections::HashMap::new();
        let mut misses = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for entry_id in mutations.iter().filter_map(|m| match m {
            jinn_core_types::HistoryMutation::SetContextOverride { entry_id, .. }
                if is_prune_override(m) =>
            {
                Some(entry_id)
            }
            _ => None,
        }) {
            if !seen.insert(entry_id) {
                continue;
            }
            match self.token_cache.get(session_id, entry_id) {
                Some(cost) => {
                    hits.insert(entry_id.clone(), cost);
                }
                None => {
                    if let Some(text) = entries_by_id
                        .get(entry_id)
                        .and_then(|entry| entry.prompt_text())
                    {
                        misses.push((entry_id.clone(), text.to_owned()));
                    }
                }
            }
        }
        (hits, misses)
    }

    /// Routes one batch of mutations under the write lock, then fans out
    /// `ContextOverrideChanged` for every entry whose override changed.
    ///
    /// Prune `ForcedExclude` goes into the accumulation buffer with its cost
    /// so it counts toward the batch flush threshold; everything else applies
    /// immediately — compaction overrides, worker `ForcedInclude` (protection,
    /// never a prune), and any non-context mutation.
    async fn route_history_mutations(
        &self,
        session_id: &jinn_core_types::SessionId,
        mutations: &[jinn_core_types::HistoryMutation],
        token_costs: &std::collections::HashMap<jinn_core_types::ChatEntryId, u32>,
    ) {
        if mutations.is_empty() {
            return;
        }
        let threshold = self
            .services
            .config
            .get::<AutoPruneConfig>()
            .unwrap_or_default()
            .accumulation_threshold_tokens;

        // Capture what changed (if anything) so events can be emitted after releasing the write lock.
        let changed = {
            self.state.with_session(|view| {
                let session = view.session.map().get_or_create(session_id);

                for mutation in mutations {
                    if is_prune_override(mutation) {
                        // Pruner ForcedExclude: route into the accumulation buffer
                        // so it counts toward the batch flush threshold.
                        if let jinn_core_types::HistoryMutation::SetContextOverride {
                            entry_id,
                            value,
                            source,
                        } = mutation
                        {
                            let cost = token_costs.get(entry_id).copied().unwrap_or(0);
                            session.route_override(entry_id.clone(), *value, source.clone(), cost);
                        }
                    } else {
                        // All other mutations apply immediately:
                        //   - compaction overrides (compaction is itself a context reduction),
                        //   - worker ForcedInclude (protection, never a prune),
                        //   - any non-context mutation.
                        // Only prune ForcedExclude is subject to the accumulation gate.
                        session.queue_mutations(vec![mutation.clone()]);
                    }
                }

                // Flush the accumulator if its deduplicated token total crossed the threshold.
                session.flush_accumulated_overrides_if_needed(threshold);

                tracing::debug!(
                    session_id = %session_id,
                    queue_len = session.pending_mutation_count(),
                    accumulated = session.accumulated_overrides_total(),
                    threshold,
                    "routed history mutations from worker"
                );

                // If the session is idle (no active stream), drain immediately.
                // Otherwise mutations wait for the next stream completion.
                if matches!(session.phase(), PhaseView::Idle) {
                    let (_count, changed) = session.drain_and_apply_pending_mutations();
                    changed
                } else {
                    Vec::new()
                }
            })
        };

        // Emit ContextOverrideChanged events for any entry whose override actually changed.
        // Doing this outside the write lock keeps the bus dispatch decoupled from session state.
        for entry_id in changed {
            self.publish(ContextOverrideChanged {
                session_id: session_id.clone(),
                entry_id,
            })
            .await;
        }
    }
}

/// Whether a mutation is a prune `ForcedExclude` override — the only
/// direction subject to the accumulation gate.
///
/// The accumulator exists to batch pruner excludes into a single flush so
/// the server-side KV cache isn't invalidated per-entry. Worker
/// `ForcedInclude` (protection) and any non-context mutation apply
/// immediately instead.
fn is_prune_override(mutation: &jinn_core_types::HistoryMutation) -> bool {
    matches!(
        mutation,
        jinn_core_types::HistoryMutation::SetContextOverride {
            value: jinn_core_types::ContextOverride::ForcedExclude,
            ..
        }
    )
}

/// Builds a markdown message listing discovered skills.
fn build_skills_refresh_message(skills: &[Skill]) -> String {
    let mut msg = format!("Skills refreshed: {} found\n\n", skills.len());
    for skill in skills {
        msg.push_str("- ");
        msg.push_str(&skill.name);
        msg.push('\n');
    }
    msg
}

#[cfg(test)]
mod tests {
    #![allow(
        clippy::expect_used,
        clippy::panic,
        clippy::unreachable,
        clippy::indexing_slicing,
        clippy::unnecessary_mut_passed,
        reason = "test code"
    )]
    use crate::session_actor::helpers::test_actor_recording;
    use jinn_core_types::SessionId;
    use jinn_kernel::protocol::{ChangeSource, ChatEntry};

    use super::SessionPersistenceActor;

    /// Builds the mutation a pruner submits to exclude one entry from context.
    fn prune_override_mutation(
        entry_id: jinn_core_types::ChatEntryId,
    ) -> jinn_core_types::HistoryMutation {
        jinn_core_types::HistoryMutation::SetContextOverride {
            entry_id,
            value: jinn_core_types::ContextOverride::ForcedExclude,
            source: ChangeSource::Internal {
                label: "test".to_owned(),
            },
        }
    }

    /// Builds the mutation a worker submits to protect one entry from pruning.
    fn worker_include_override_mutation(
        entry_id: jinn_core_types::ChatEntryId,
    ) -> jinn_core_types::HistoryMutation {
        jinn_core_types::HistoryMutation::SetContextOverride {
            entry_id,
            value: jinn_core_types::ContextOverride::ForcedInclude,
            source: ChangeSource::Internal {
                label: "test".to_owned(),
            },
        }
    }

    /// Pushes two user entries into the active session, returning the session
    /// id and the first entry's id.
    fn seed_two_entry_session(
        actor: &SessionPersistenceActor,
    ) -> (SessionId, jinn_core_types::ChatEntryId) {
        let session_id = {
            let mut state = actor.state.write();
            let session = state.active_session_mut();
            session.push_entry(ChatEntry::user("first"));
            session.push_entry(ChatEntry::user("second"));
            state.session.active_session_id().clone()
        };
        let first_entry_id = {
            let state = actor.state.read();
            state.session.get(&session_id).unwrap().history()[0]
                .id
                .clone()
        };
        (session_id, first_entry_id)
    }

    /// Submits a single history mutation for the given session.
    async fn submit_history_mutations(
        actor: &SessionPersistenceActor,
        session_id: SessionId,
        mutation: jinn_core_types::HistoryMutation,
    ) {
        actor
            .handle_submit_history_mutations(&jinn_session_history_msg::SubmitHistoryMutations {
                session_id,
                mutations: vec![mutation],
            })
            .await;
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn handle_submit_history_mutations_buffers_subthreshold_override_when_idle() {
        // Given a default (10_000) accumulation threshold and one user entry.
        let (actor, audit) = test_actor_recording().await;
        let session_id = {
            let mut state = actor.state.write();
            let session = state.active_session_mut();
            session.push_entry(ChatEntry::user("hello"));
            state.session.active_session_id().clone()
        };
        let entry_id = {
            let state = actor.state.read();
            state.session.get(&session_id).unwrap().history()[0]
                .id
                .clone()
        };

        // When submitting a single sub-threshold ForcedExclude override and
        // the token-cost worker answers it.
        actor
            .handle_submit_history_mutations(&jinn_session_history_msg::SubmitHistoryMutations {
                session_id: session_id.clone(),
                mutations: vec![jinn_core_types::HistoryMutation::SetContextOverride {
                    entry_id: entry_id.clone(),
                    value: jinn_core_types::ContextOverride::ForcedExclude,
                    source: ChangeSource::Internal {
                        label: "test".to_owned(),
                    },
                }],
            })
            .await;
        settle_token_costs(&actor, &audit).await;

        // Then the override is buffered (not applied) and no pending batch exists.
        let state = actor.state.read();
        let session = state.session.get(&session_id).unwrap();
        assert_eq!(
            session.history()[0].context_override(),
            jinn_core_types::ContextOverride::Default
        );
        assert!(!session.has_pending_mutations());
        assert!(
            session.accumulated_prune_count() > 0,
            "sub-threshold override should be buffered in the accumulator"
        );
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn handle_submit_history_mutations_with_empty_batch_is_noop() {
        // Given a recording actor with an active session.
        let (actor, _audit) = test_actor_recording().await;
        let session_id = {
            let state = actor.state.read();
            state.session.active_session_id().clone()
        };

        // When submitting an empty mutation batch.
        actor
            .handle_submit_history_mutations(&jinn_session_history_msg::SubmitHistoryMutations {
                session_id: session_id.clone(),
                mutations: vec![],
            })
            .await;

        // Then no pending mutations are queued on the session.
        let state = actor.state.read();
        let session = state.session.get(&session_id).unwrap();
        assert!(!session.has_pending_mutations());
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn handle_submit_history_mutations_creates_session_if_missing() {
        // Given a recording actor and a session id that does not exist yet.
        let (actor, _audit) = test_actor_recording().await;
        let new_session_id = SessionId::new();

        // When submitting a mutation for the unknown session.
        actor
            .handle_submit_history_mutations(&jinn_session_history_msg::SubmitHistoryMutations {
                session_id: new_session_id.clone(),
                mutations: vec![jinn_core_types::HistoryMutation::SetContextOverride {
                    entry_id: jinn_core_types::ChatEntryId::new(),
                    value: jinn_core_types::ContextOverride::ForcedExclude,
                    source: ChangeSource::Internal {
                        label: "test".to_owned(),
                    },
                }],
            })
            .await;

        // Then the session is created and no pending mutations are queued.
        let state = actor.state.read();
        let session = state.session.get(&new_session_id).unwrap();
        assert!(!session.has_pending_mutations());
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn handle_submit_history_mutations_buffers_prune_override_and_applies_include_immediately()
     {
        // Given a default (10_000) accumulation threshold and two user entries.
        let (actor, audit) = test_actor_recording().await;
        let (session_id, exclude_entry_id) = seed_two_entry_session(&actor);
        let include_entry_id = {
            let state = actor.state.read();
            state.session.get(&session_id).unwrap().history()[1]
                .id
                .clone()
        };

        // When submitting a sub-threshold ForcedExclude (prune) for entry 1
        // and a ForcedInclude (worker protection) for entry 2.
        submit_history_mutations(
            &actor,
            session_id.clone(),
            prune_override_mutation(exclude_entry_id),
        )
        .await;
        submit_history_mutations(
            &actor,
            session_id.clone(),
            worker_include_override_mutation(include_entry_id),
        )
        .await;
        settle_token_costs(&actor, &audit).await;

        // Then the ForcedExclude is buffered (entry 1 still Default) and the
        // ForcedInclude applies immediately (entry 2 is ForcedInclude), so only
        // one override sits in the accumulator.
        let state = actor.state.read();
        let session = state.session.get(&session_id).unwrap();
        assert_eq!(session.pending_mutation_count(), 0);
        assert_eq!(
            session.history()[0].context_override(),
            jinn_core_types::ContextOverride::Default
        );
        assert_eq!(
            session.history()[1].context_override(),
            jinn_core_types::ContextOverride::ForcedInclude
        );
        assert_eq!(
            session.accumulated_prune_count(),
            1,
            "only the ForcedExclude (prune) should be buffered; the include applies immediately"
        );
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn handle_submit_history_mutations_emits_context_override_changed_on_change() {
        // Given a recording actor with one user entry in the active session.
        let (actor, audit) = test_actor_recording().await;
        let session_id = {
            let mut state = actor.state.write();
            let session = state.active_session_mut();
            session.push_entry(ChatEntry::user("hello"));
            state.session.active_session_id().clone()
        };
        let entry_id = {
            let state = actor.state.read();
            state.session.get(&session_id).unwrap().history()[0]
                .id
                .clone()
        };

        // When submitting a worker ForcedInclude override — protection
        // applies immediately and is visible to the change event.
        actor
            .handle_submit_history_mutations(&jinn_session_history_msg::SubmitHistoryMutations {
                session_id: session_id.clone(),
                mutations: vec![jinn_core_types::HistoryMutation::SetContextOverride {
                    entry_id: entry_id.clone(),
                    value: jinn_core_types::ContextOverride::ForcedInclude,
                    source: ChangeSource::Worker {
                        name: "tool_age_window".to_owned(),
                    },
                }],
            })
            .await;

        // Then ContextOverrideChanged is emitted for the applied change.
        assert!(
            audit.contains_name("ContextOverrideChanged"),
            "expected ContextOverrideChanged to be emitted for worker-applied change"
        );
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn handle_submit_history_mutations_does_not_emit_on_noop_mutation() {
        // Given a recording actor whose only entry already has a ForcedExclude override.
        let (actor, audit) = test_actor_recording().await;
        let session_id = {
            let mut state = actor.state.write();
            let session = state.active_session_mut();
            session.push_entry(ChatEntry::user("hello"));
            let id = session.session_id().clone();
            session.set_entry_context_override_at(
                0,
                jinn_core_types::ContextOverride::ForcedExclude,
                &ChangeSource::Internal {
                    label: "setup".to_owned(),
                },
            );
            id
        };
        let entry_id = {
            let state = actor.state.read();
            state.session.get(&session_id).unwrap().history()[0]
                .id
                .clone()
        };

        // When re-submitting the same ForcedExclude override from a worker source.
        actor
            .handle_submit_history_mutations(&jinn_session_history_msg::SubmitHistoryMutations {
                session_id: session_id.clone(),
                mutations: vec![jinn_core_types::HistoryMutation::SetContextOverride {
                    entry_id: entry_id.clone(),
                    value: jinn_core_types::ContextOverride::ForcedExclude,
                    source: ChangeSource::Worker {
                        name: "test_worker".to_owned(),
                    },
                }],
            })
            .await;

        // Then no ContextOverrideChanged is emitted and no context history entry is added.
        assert!(
            !audit.contains_name("ContextOverrideChanged"),
            "expected no ContextOverrideChanged for no-op mutation"
        );
        let state = actor.state.read();
        let session = state.session.get(&session_id).unwrap();
        assert_eq!(
            session.history()[0].context_history.len(),
            1,
            "context_history should contain only the setup event"
        );
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn worker_forced_include_override_applies_immediately_not_buffered() {
        // Given a session with one assistant entry and the default 10_000 threshold.
        let (actor, _audit) = test_actor_recording().await;
        let (session_id, entry_id) = {
            let mut state = actor.state.write();
            let session = state.active_session_mut();
            let entry = ChatEntry::assistant("response");
            let id = entry.id.clone();
            session.push_entry(entry);
            (state.session.active_session_id().clone(), id)
        };

        // When submitting a worker ForcedInclude override (protection, never a prune).
        actor
            .handle_submit_history_mutations(&jinn_session_history_msg::SubmitHistoryMutations {
                session_id: session_id.clone(),
                mutations: vec![jinn_core_types::HistoryMutation::SetContextOverride {
                    entry_id: entry_id.clone(),
                    value: jinn_core_types::ContextOverride::ForcedInclude,
                    source: ChangeSource::Worker {
                        name: "auto-prune-todo".to_owned(),
                    },
                }],
            })
            .await;

        // Then the override applied immediately (no buffering) because worker
        // includes never count toward the prune threshold.
        let state = actor.state.read();
        let session = state.session.get(&session_id).unwrap();
        assert_eq!(
            session.history()[0].context_override(),
            jinn_core_types::ContextOverride::ForcedInclude,
            "worker ForcedInclude must apply immediately"
        );
        assert!(
            session.accumulated_prune_count() == 0,
            "worker ForcedInclude must not enter the accumulation buffer"
        );
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn worker_forced_exclude_override_is_buffered_like_any_prune() {
        // Given a session with one assistant entry.
        let (actor, audit) = test_actor_recording().await;
        let (session_id, entry_id) = {
            let mut state = actor.state.write();
            let session = state.active_session_mut();
            let entry = ChatEntry::assistant("response");
            let id = entry.id.clone();
            session.push_entry(entry);
            (state.session.active_session_id().clone(), id)
        };

        // When submitting a worker-named ForcedExclude override — the shape
        // a persisted session still carries from the retired compaction
        // worker, and the shape every pruner submits today.
        actor
            .handle_submit_history_mutations(&jinn_session_history_msg::SubmitHistoryMutations {
                session_id: session_id.clone(),
                mutations: vec![jinn_core_types::HistoryMutation::SetContextOverride {
                    entry_id: entry_id.clone(),
                    value: jinn_core_types::ContextOverride::ForcedExclude,
                    source: ChangeSource::Worker {
                        name: "compaction".to_owned(),
                    },
                }],
            })
            .await;
        settle_token_costs(&actor, &audit).await;

        // Then the override entered the accumulation buffer like any prune
        // exclude — no worker name is special-cased anymore.
        let state = actor.state.read();
        let session = state.session.get(&session_id).unwrap();
        assert_eq!(
            session.history()[0].context_override(),
            jinn_core_types::ContextOverride::Default,
            "a worker exclude is a prune and must wait for the accumulator"
        );
        assert!(
            session.accumulated_prune_count() == 1,
            "the worker exclude must be buffered regardless of its name"
        );
    }

    /// Seeds `texts` as user entries in the active session, returning the
    /// session id and every entry id in order.
    fn seed_entry_session(
        actor: &SessionPersistenceActor,
        texts: &[&str],
    ) -> (SessionId, Vec<jinn_core_types::ChatEntryId>) {
        let session_id = {
            let mut state = actor.state.write();
            let session = state.active_session_mut();
            for text in texts {
                session.push_entry(ChatEntry::user(*text));
            }
            state.session.active_session_id().clone()
        };
        let ids = {
            let state = actor.state.read();
            state
                .session
                .get(&session_id)
                .unwrap()
                .history()
                .iter()
                .map(|e| e.id.clone())
                .collect()
        };
        (session_id, ids)
    }

    /// Submits a whole prune batch at once, the way the prune actor does.
    /// The prune batch over `entry_ids` that `submit_prune_batch` sends.
    fn prune_batch(
        session_id: SessionId,
        entry_ids: &[jinn_core_types::ChatEntryId],
    ) -> jinn_session_history_msg::SubmitHistoryMutations {
        jinn_session_history_msg::SubmitHistoryMutations {
            session_id,
            mutations: entry_ids
                .iter()
                .cloned()
                .map(prune_override_mutation)
                .collect(),
        }
    }

    /// Completes every `ResolveTokenCosts` the actor published, the way the
    /// token-cost worker does: tokenizes each miss, writes through to the
    /// shared cache, and hands the actor the `TokenCostsResolved`. Returns
    /// the number of batches that were pending.
    async fn settle_token_costs(
        actor: &SessionPersistenceActor,
        audit: &jinn_kernel::common::services::BusAudit,
    ) -> usize {
        use jinn_llm_support::token_estimator::TokenCounter;
        let pending: Vec<super::super::super::token_cost_worker::ResolveTokenCosts> =
            audit.of_type();
        audit.clear();
        let count = pending.len();
        for request in pending {
            let session_id = request.session_id.clone();
            let costs: Vec<(jinn_core_types::ChatEntryId, u32)> = request
                .misses
                .iter()
                .map(|(entry_id, text)| {
                    let cost = actor.counter.count(text) as u32;
                    actor
                        .token_cache
                        .insert(session_id.clone(), entry_id.clone(), cost);
                    (entry_id.clone(), cost)
                })
                .collect();
            actor
                .handle_token_costs_resolved(
                    &super::super::super::token_cost_worker::TokenCostsResolved {
                        session_id,
                        costs,
                        pending: request.pending,
                    },
                )
                .await;
        }
        count
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn a_cold_cache_batch_hops_to_the_cost_worker_and_routes_nothing_yet() {
        // Given a session with three entries and a cold cache.
        let (actor, audit) = test_actor_recording().await;
        let (session_id, ids) =
            seed_entry_session(&actor, &["alpha one", "beta two words", "gamma"]);

        // When one prune batch excludes all three.
        actor
            .handle_submit_history_mutations(&prune_batch(session_id.clone(), &ids))
            .await;

        // Then the actor asked the worker to cost all three, and routed
        // nothing until the costs come back.
        let requests: Vec<super::super::super::token_cost_worker::ResolveTokenCosts> =
            audit.of_type();
        assert_eq!(requests.len(), 1, "one resolution request per batch");
        assert_eq!(requests[0].misses.len(), 3, "every cold entry is a miss");
        assert_eq!(requests[0].pending.len(), 3, "the prune batch rides along");
        let state = actor.state.read();
        assert_eq!(
            state
                .session
                .get(&session_id)
                .unwrap()
                .accumulated_prune_count(),
            0,
            "nothing routes before the costs arrive"
        );
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn a_warm_cache_batch_routes_without_the_hop() {
        // Given three entries whose costs the cache already holds.
        let (actor, audit) = test_actor_recording().await;
        let (session_id, ids) =
            seed_entry_session(&actor, &["alpha one", "beta two words", "gamma"]);
        for id in &ids {
            actor.token_cache.insert(session_id.clone(), id.clone(), 7);
        }

        // When the prune batch lands.
        actor
            .handle_submit_history_mutations(&prune_batch(session_id.clone(), &ids))
            .await;

        // Then it routed at once and the worker was never asked.
        {
            let state = actor.state.read();
            assert_eq!(
                state
                    .session
                    .get(&session_id)
                    .unwrap()
                    .accumulated_prune_count(),
                3
            );
        }
        assert!(
            audit
                .of_type::<super::super::super::token_cost_worker::ResolveTokenCosts>()
                .is_empty(),
            "a warm cache must not open a cost hop"
        );
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn a_non_prune_mutation_routes_at_once_even_on_a_cold_cache() {
        // Given a cold cache and a batch holding both a prune exclude and a
        // worker include.
        let (actor, _audit) = test_actor_recording().await;
        let (session_id, exclude_entry_id) = seed_two_entry_session(&actor);
        let include_entry_id = {
            let state = actor.state.read();
            state.session.get(&session_id).unwrap().history()[1]
                .id
                .clone()
        };

        // When the batch lands and the cost hop is still open.
        actor
            .handle_submit_history_mutations(&jinn_session_history_msg::SubmitHistoryMutations {
                session_id: session_id.clone(),
                mutations: vec![
                    prune_override_mutation(exclude_entry_id),
                    worker_include_override_mutation(include_entry_id),
                ],
            })
            .await;

        // Then the include applied immediately — it never waited on the
        // tokenizer — while the exclude is still unrouted.
        let state = actor.state.read();
        let session = state.session.get(&session_id).unwrap();
        assert_eq!(
            session.history()[1].context_override(),
            jinn_core_types::ContextOverride::ForcedInclude
        );
        assert_eq!(session.accumulated_prune_count(), 0);
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn resolved_costs_route_the_batch_into_the_accumulator() {
        // Given a cold batch that hopped, for three entries.
        let (actor, audit) = test_actor_recording().await;
        let (session_id, ids) = seed_entry_session(&actor, &["a", "b", "c"]);
        actor
            .handle_submit_history_mutations(&prune_batch(session_id.clone(), &ids))
            .await;
        let request = {
            let mut all: Vec<super::super::super::token_cost_worker::ResolveTokenCosts> =
                audit.of_type();
            assert_eq!(all.len(), 1);
            all.remove(0)
        };

        // When the worker answers with a distinct cost per entry.
        actor
            .handle_token_costs_resolved(
                &super::super::super::token_cost_worker::TokenCostsResolved {
                    session_id: session_id.clone(),
                    costs: request
                        .misses
                        .iter()
                        .enumerate()
                        .map(|(i, (id, _))| (id.clone(), 100 * (i as u32 + 1)))
                        .collect(),
                    pending: request.pending,
                },
            )
            .await;

        // Then every exclude routes into the accumulator, counted at the
        // worker's cost — sub-threshold, so buffered rather than applied.
        let state = actor.state.read();
        let session = state.session.get(&session_id).unwrap();
        assert_eq!(session.accumulated_prune_count(), 3);
        assert_eq!(session.accumulated_overrides_total(), 600);
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn a_failed_cost_batch_routes_with_zero_costs() {
        // Given a cold batch that hopped.
        let (actor, audit) = test_actor_recording().await;
        let (session_id, ids) = seed_entry_session(&actor, &["a", "b"]);
        actor
            .handle_submit_history_mutations(&prune_batch(session_id.clone(), &ids))
            .await;
        let request = {
            let mut all: Vec<super::super::super::token_cost_worker::ResolveTokenCosts> =
                audit.of_type();
            assert_eq!(all.len(), 1);
            all.remove(0)
        };

        // When the resolver answers with no costs at all — a failed pass.
        actor
            .handle_token_costs_resolved(
                &super::super::super::token_cost_worker::TokenCostsResolved {
                    session_id: session_id.clone(),
                    costs: Vec::new(),
                    pending: request.pending,
                },
            )
            .await;

        // Then the batch still routed, at cost zero: both excludes sit in the
        // accumulator and the total counts them as nothing.
        let state = actor.state.read();
        let session = state.session.get(&session_id).unwrap();
        assert_eq!(session.accumulated_prune_count(), 2);
        assert_eq!(session.accumulated_overrides_total(), 0);
    }
}
