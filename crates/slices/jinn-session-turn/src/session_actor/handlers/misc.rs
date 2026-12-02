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

    /// Queues a batch of history mutations for deferred application.
    ///
    /// Workers submit `Vec<HistoryMutation>` batches via the
    /// `SubmitHistoryMutations` command. This handler pushes them to
    /// `pending_mutations` and applies them immediately if the session is
    /// idle (no active stream). If the session is streaming or sending,
    /// mutations are deferred until the next stream completion.
    pub(in crate::session_actor) async fn handle_submit_history_mutations(
        &self,
        payload: &SubmitHistoryMutations,
    ) {
        if payload.mutations.is_empty() {
            return;
        }

        // Resolve token costs for the prune `ForcedExclude` mutations in
        // three steps: an indexed snapshot under one read guard, one
        // blocking tokenization pass over the cache misses, then a merge.
        // The previous shape did a linear history scan and an inline
        // tiktoken pass per mutation on this actor's own task — a 500-entry
        // prune batch on a 3,000-entry session parked the actor for seconds,
        // taking every session's load, input and cancel down with it.
        let token_costs = self
            .resolve_prune_token_costs(&payload.session_id, &payload.mutations)
            .await;
        let threshold = self
            .services
            .config
            .get::<AutoPruneConfig>()
            .unwrap_or_default()
            .accumulation_threshold_tokens;

        // Capture what changed (if anything) so events can be emitted after releasing the write lock.
        let (session_id, changed) = {
            self.state.with_session(|view| {
                let session = view.session.map().get_or_create(&payload.session_id);

                for mutation in payload.mutations.clone() {
                    if is_prune_override(&mutation) {
                        // Pruner ForcedExclude: route into the accumulation buffer
                        // so it counts toward the batch flush threshold.
                        if let jinn_core_types::HistoryMutation::SetContextOverride {
                            entry_id,
                            value,
                            source,
                        } = &mutation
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
                        session.queue_mutations(vec![mutation]);
                    }
                }

                // Flush the accumulator if its deduplicated token total crossed the threshold.
                session.flush_accumulated_overrides_if_needed(threshold);

                tracing::debug!(
                    session_id = %payload.session_id,
                    queue_len = session.pending_mutation_count(),
                    accumulated = session.accumulated_overrides_total(),
                    threshold,
                    "routed history mutations from worker"
                );

                // If the session is idle (no active stream), drain immediately.
                // Otherwise mutations wait for the next stream completion.
                if matches!(session.phase(), PhaseView::Idle) {
                    let (_count, changed) = session.drain_and_apply_pending_mutations();
                    (payload.session_id.clone(), changed)
                } else {
                    (payload.session_id.clone(), Vec::new())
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

    /// Resolves a token cost for every prune `ForcedExclude` entry in a
    /// mutation batch, so the accumulator can count it toward the flush
    /// threshold.
    ///
    /// Returns costs keyed by entry id. An entry that cannot be resolved —
    /// removed between the snapshot and the tokenization, or a batch that
    /// failed — is simply absent; the caller treats a missing cost as `0`,
    /// which is the accumulator's existing contract for an unresolvable
    /// entry.
    ///
    /// The cost map is built before the caller takes the write lock, so the
    /// accumulator consumes it inside that lock without a self-borrow.
    async fn resolve_prune_token_costs(
        &self,
        session_id: &jinn_core_types::SessionId,
        mutations: &[jinn_core_types::HistoryMutation],
    ) -> std::collections::HashMap<jinn_core_types::ChatEntryId, u32> {
        use jinn_llm_support::token_estimator::TokenCounter;

        // Step A: one indexed pass under the read guard. Every distinct
        // prune target splits into a cache hit or a miss carrying its text.
        let (hits, misses) = {
            let state = self.state.read();
            let entries_by_id: std::collections::HashMap<
                &jinn_core_types::ChatEntryId,
                &ChatEntry,
            > = state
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
                        // Only prune ForcedExclude mutations reach the
                        // accumulator, so only their cost is relevant.
                        // Worker ForcedInclude overrides apply immediately
                        // and need no cost.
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
        };

        // Step B: one blocking pass over the misses. The tokenizer is
        // CPU-bound; a batch of N misses is N passes on this actor's task
        // if done inline. Each result is written straight through to the
        // shared cache, so the next identical batch is all hits.
        let computed: Vec<(jinn_core_types::ChatEntryId, u32)> = if misses.is_empty() {
            Vec::new()
        } else {
            let counter = self.counter;
            let cache = self.token_cache.clone();
            let session_id = session_id.clone();
            tokio::task::spawn_blocking(move || {
                misses
                    .into_iter()
                    .map(|(entry_id, text)| {
                        let cost = counter.count(&text) as u32;
                        cache.insert(session_id.clone(), entry_id.clone(), cost);
                        (entry_id, cost)
                    })
                    .collect()
            })
            .await
            .unwrap_or_else(|join_error| {
                tracing::error!(
                    error = %join_error,
                    "prune token-cost batch panicked; costs degrade to zero for this batch"
                );
                Vec::new()
            })
        };

        // Step C: merge.
        let mut token_costs = hits;
        token_costs.extend(computed);
        token_costs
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
        let (actor, _audit) = test_actor_recording().await;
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

        // When submitting a single sub-threshold ForcedExclude override.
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
        let (actor, _audit) = test_actor_recording().await;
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
                        name: "edit_read".to_owned(),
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
        let (actor, _audit) = test_actor_recording().await;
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
    async fn submit_prune_batch(
        actor: &SessionPersistenceActor,
        session_id: SessionId,
        entry_ids: &[jinn_core_types::ChatEntryId],
    ) {
        actor
            .handle_submit_history_mutations(&jinn_session_history_msg::SubmitHistoryMutations {
                session_id,
                mutations: entry_ids
                    .iter()
                    .cloned()
                    .map(prune_override_mutation)
                    .collect(),
            })
            .await;
    }

    /// The costs the shared cache holds for `entry_ids`, in order.
    fn cached_costs(
        actor: &SessionPersistenceActor,
        session_id: &SessionId,
        entry_ids: &[jinn_core_types::ChatEntryId],
    ) -> Vec<Option<u32>> {
        entry_ids
            .iter()
            .map(|id| actor.token_cache.get(session_id, id))
            .collect()
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn a_prune_batch_populates_the_shared_token_cache() {
        // Given a session with three entries and a cold cache.
        let (actor, _audit) = test_actor_recording().await;
        let (session_id, ids) =
            seed_entry_session(&actor, &["alpha one", "beta two words", "gamma"]);

        // When one prune batch excludes all three.
        submit_prune_batch(&actor, session_id.clone(), &ids).await;

        // Then the cache holds a cost for each of the three entries.
        let costs = cached_costs(&actor, &session_id, &ids);
        assert!(
            costs.iter().all(Option::is_some),
            "every prune target must land in the shared cache, got {costs:?}"
        );
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn a_second_identical_prune_batch_tokenizes_nothing() {
        // Given a prune batch has warmed the cache for three entries, and the
        // first entry's cached cost is then replaced by a sentinel that no
        // tokenization of its text could produce.
        const SENTINEL: u32 = u32::MAX;
        let (actor, _audit) = test_actor_recording().await;
        let (session_id, ids) =
            seed_entry_session(&actor, &["alpha one", "beta two words", "gamma"]);
        submit_prune_batch(&actor, session_id.clone(), &ids).await;
        actor
            .token_cache
            .insert(session_id.clone(), ids[0].clone(), SENTINEL);

        // When the identical batch lands again.
        submit_prune_batch(&actor, session_id.clone(), &ids).await;

        // Then the sentinel survives: the second batch was served from the
        // cache and never re-tokenized the entry (a re-count would overwrite
        // it with the real, small token count).
        assert_eq!(
            actor.token_cache.get(&session_id, &ids[0]),
            Some(SENTINEL),
            "a warm cache must serve the second batch without re-tokenizing"
        );
    }
}
