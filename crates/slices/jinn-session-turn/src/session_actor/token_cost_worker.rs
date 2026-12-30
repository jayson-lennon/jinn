//! The token-cost worker: resolves prune batch costs off the session actor.
//!
//! A prune batch carries one `ForcedExclude` per entry it wants gone, and the
//! session actor needs each entry's token cost before it can route the batch
//! into the accumulation buffer. Tokenizing those entries is a CPU-bound
//! tiktoken pass, so it does not run on the session actor: the actor
//! snapshots the cache misses, publishes [`ResolveTokenCosts`], and returns.
//! This worker runs the pass on the blocking pool, writes every result
//! through to the shared cache (so a repeat batch is all hits), and publishes
//! [`TokenCostsResolved`] back. The session actor's handler for that message
//! routes the batch under the write lock — microseconds, in mailbox order.
//!
//! While the pass runs, the session actor's mailbox stays live: a `CancelTurn`
//! or an `EnqueueUserMessage` that lands mid-batch is handled at once, which
//! is the whole reason the hop exists. Both messages live in this crate
//! because neither end leaves the slice.

use std::sync::Arc;

use jinn_llm_support::token_estimator::{TiktokenCounter, TokenCounter};
use jinn_token_count_msg::HistoryWorkerChatEntryTokenCache;
use trouper::actor::{ActorPath, MsgHandler, ServiceActor};
use trouper::context::MsgCtx;
use trouper::registry::RegistryError;

use jinn_kernel::common::actor_deps::BusPublish;
use jinn_kernel::common::services::bus_service::BusService;
use jinn_slices::BusMessage;

/// The static path the worker registers at.
pub const TOKEN_COST_WORKER_PATH: &str = "jinn.session_turn.token_cost_worker";

/// Resolve the token cost of every listed entry.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, trouper::schema::Command)]
#[schema(description = "Tokenize the listed entries for one session's prune batch.")]
pub struct ResolveTokenCosts {
    /// The session the entries belong to; keys the shared cache.
    pub session_id: jinn_core_types::SessionId,
    /// `(entry_id, prompt_text)` for every entry the shared cache did not
    /// already hold.
    pub misses: Vec<(jinn_core_types::ChatEntryId, String)>,
    /// The prune mutations the costs are for; carried through untouched so
    /// the session actor routes exactly the batch it snapshotted.
    pub pending: Vec<jinn_core_types::HistoryMutation>,
}

impl BusMessage for ResolveTokenCosts {}

/// The costs [`ResolveTokenCosts`] asked for.
///
/// An entry the pass could not cost is absent; the session actor treats a
/// missing cost as `0`, which is the accumulator's standing contract.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, trouper::schema::Event)]
#[schema(description = "The resolved token costs for one session's prune batch.")]
pub struct TokenCostsResolved {
    /// The session the costs belong to.
    pub session_id: jinn_core_types::SessionId,
    /// `(entry_id, tokens)` for every entry the pass costed.
    pub costs: Vec<(jinn_core_types::ChatEntryId, u32)>,
    /// The prune mutations the costs were asked for, carried through
    /// untouched from the [`ResolveTokenCosts`] that opened the batch.
    pub pending: Vec<jinn_core_types::HistoryMutation>,
}

impl BusMessage for TokenCostsResolved {}

/// Dependencies for [`TokenCostWorker`].
#[derive(Clone)]
pub struct TokenCostWorkerDeps {
    /// The bus the worker publishes its result on.
    pub bus: BusService,
    /// The tokenizer, shared with the session actor it serves.
    pub counter: TiktokenCounter,
    /// The cache every prune cost is written through to.
    pub token_cache: HistoryWorkerChatEntryTokenCache,
}

/// Costs prune batch entries on the blocking pool.
pub struct TokenCostWorker {
    deps: TokenCostWorkerDeps,
    /// Test seam: when set, every batch parks on this permit before
    /// resolving, so a test can hold a batch open. `None` in production.
    hold: Option<Arc<tokio::sync::Semaphore>>,
}

impl ServiceActor for TokenCostWorker {
    #[expect(
        clippy::unused_async_trait_impl,
        reason = "port convention: spawn uses init_with; this is never called"
    )]
    async fn init(_args: &trouper::json::Json) -> Result<Self, error_stack::Report<RegistryError>> {
        Err(
            error_stack::IntoReport::into_report(RegistryError::InvalidSpec)
                .attach("TokenCostWorker is spawned via init_with"),
        )
    }
}

impl BusPublish for TokenCostWorker {
    fn bus(&self) -> &BusService {
        &self.deps.bus
    }
}

impl TokenCostWorker {
    /// Spawns the worker at its static path.
    pub fn spawn(system: &trouper::system::ActorSystem, deps: &TokenCostWorkerDeps) -> ActorPath {
        Self::spawn_with(system, deps, None)
    }

    /// Spawns the worker, optionally holding every batch on `hold`.
    fn spawn_with(
        system: &trouper::system::ActorSystem,
        deps: &TokenCostWorkerDeps,
        hold: Option<&Arc<tokio::sync::Semaphore>>,
    ) -> ActorPath {
        let path = ActorPath::new(TOKEN_COST_WORKER_PATH);
        trouper::builder::spawn_service_builder::<Self>(system)
            .at(path.clone())
            .init_with({
                let deps = deps.clone();
                let hold = hold.cloned();
                move || {
                    let deps = deps.clone();
                    let hold = hold.clone();
                    Box::pin(async move { Ok(Self { deps, hold }) })
                }
            })
            .handles::<ResolveTokenCosts>()
            // The result leaves through ctx.publish; the flush gate drops any
            // outbound type not declared here, and a dropped result would
            // leave the session actor waiting on a batch that never lands.
            .emits::<TokenCostsResolved>()
            .mailbox(64, trouper::inbox::OverloadPolicy::Block)
            .start();
        path
    }

    /// Costs every miss in one blocking pass, writing through to the cache.
    ///
    /// A panicking pass degrades to an empty result: the session actor routes
    /// the batch with zero costs, which is what an unresolvable entry already
    /// means to the accumulator.
    async fn resolve(&self, msg: &ResolveTokenCosts) -> Vec<(jinn_core_types::ChatEntryId, u32)> {
        let counter = self.deps.counter;
        let cache = self.deps.token_cache.clone();
        let session_id = msg.session_id.clone();
        let misses = msg.misses.clone();
        tokio::task::spawn_blocking(move || {
            misses
                .into_iter()
                .map(|(entry_id, text)| {
                    let cost = counter.count(&text) as u32;
                    cache.insert(session_id.clone(), entry_id.clone(), cost);
                    (entry_id, cost)
                })
                .collect::<Vec<_>>()
        })
        .await
        .unwrap_or_else(|join_error| {
            tracing::error!(
                error = %join_error,
                session_id = %msg.session_id,
                "prune token-cost batch panicked; costs degrade to zero for this batch"
            );
            Vec::new()
        })
    }
}

impl MsgHandler<ResolveTokenCosts> for TokenCostWorker {
    async fn handle(&mut self, msg: &ResolveTokenCosts, ctx: &mut MsgCtx<'_>) {
        if let Some(hold) = &self.hold {
            // Hold the batch until a test releases it. A closed semaphore is
            // not a production state, so the error arm is unreachable.
            if let Ok(permit) = hold.acquire().await {
                permit.forget();
            }
        }
        let costs = self.resolve(msg).await;
        ctx.publish(TokenCostsResolved {
            session_id: msg.session_id.clone(),
            costs,
            pending: msg.pending.clone(),
        });
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::panic, reason = "test code")]
    use super::*;

    /// A harness with a worker spawned on it, sharing one cache.
    async fn spawned_worker() -> (
        jinn_testutil::bus_harness::TestHarness,
        jinn_kernel::common::services::Services,
        HistoryWorkerChatEntryTokenCache,
    ) {
        use jinn_kernel::common::bus::HarnessServices as _;
        let harness = jinn_testutil::bus_harness::TestHarness::new().await;
        let services = harness.services().await;
        let token_cache = HistoryWorkerChatEntryTokenCache::default();
        let deps = TokenCostWorkerDeps {
            bus: harness.bus(),
            counter: TiktokenCounter::o200k_base(),
            token_cache: token_cache.clone(),
        };
        TokenCostWorker::spawn(harness.system(), &deps);
        (harness, services, token_cache)
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn resolving_costs_writes_through_to_the_shared_cache_and_publishes() {
        // Given a worker on the harness, a cold shared cache, one session,
        // and a recorder for the result.
        use jinn_testutil::bus_harness::await_recorded;
        let (harness, services, token_cache) = spawned_worker().await;
        let recorder = harness.spawn_recorder::<TokenCostsResolved>().await;
        let session_id = jinn_core_types::SessionId::new();
        let (first, second) = (
            jinn_core_types::ChatEntryId::new(),
            jinn_core_types::ChatEntryId::new(),
        );

        // When a resolution request is published onto the bus.
        services
            .bus
            .publish(ResolveTokenCosts {
                session_id: session_id.clone(),
                misses: vec![
                    (first.clone(), "alpha one".to_owned()),
                    (second.clone(), "beta two words here".to_owned()),
                ],
                pending: Vec::new(),
            })
            .await;
        let resolved = await_recorded(&recorder, 1, std::time::Duration::from_secs(5)).await;

        // Then the result carries a cost per entry, each is in the cache,
        // and the longer text cost more than the shorter.
        assert_eq!(resolved.len(), 1);
        let costs: std::collections::HashMap<_, _> = resolved
            .first()
            .expect("one resolution")
            .costs
            .iter()
            .cloned()
            .collect();
        let first_cost = token_cache.get(&session_id, &first).expect("first cached");
        let second_cost = token_cache
            .get(&session_id, &second)
            .expect("second cached");
        assert_eq!(costs.get(&first), Some(&first_cost));
        assert_eq!(costs.get(&second), Some(&second_cost));
        assert!(second_cost > first_cost, "longer text must cost more");
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn a_cancels_settle_lands_while_a_cost_batch_is_in_flight() {
        // Given a streaming session on the harness, its session actor, and a
        // cost worker that holds every batch open until released.
        use jinn_kernel::common::bus::HarnessServices as _;
        use jinn_testutil::bus_harness::TestHarness;
        let harness = TestHarness::new().await;
        let services = harness.services().await;
        let state = jinn_kernel::common::state::State::new(
            jinn_kernel::common::app_state::AppState::default(),
        );
        let hold = Arc::new(tokio::sync::Semaphore::new(0));
        let token_cache = HistoryWorkerChatEntryTokenCache::default();
        let deps = TokenCostWorkerDeps {
            bus: harness.bus(),
            counter: TiktokenCounter::o200k_base(),
            token_cache: token_cache.clone(),
        };
        TokenCostWorker::spawn_with(harness.system(), &deps, Some(&hold));
        crate::session_actor::SessionPersistenceActor::spawn(
            harness.system(),
            crate::session_actor::SessionPersistenceActorDeps {
                deps: jinn_kernel::common::actor_deps::ActorDeps {
                    services: services.clone(),
                },
                state: state.clone(),
                counter: TiktokenCounter::o200k_base(),
                token_cache,
                image_converter:
                    jinn_llm_support::image_convert::ImageConverterService::unavailable(),
                hook_runner: None,
            },
        );
        let (session_id, entry_id) = {
            let mut guard = state.write();
            let session = guard.active_session_mut();
            session.push_entry(jinn_kernel::protocol::ChatEntry::user("a cold entry"));
            let entry_id = session
                .history()
                .first()
                .expect("one seeded entry")
                .id
                .clone();
            (guard.session.active_session_id().clone(), entry_id)
        };
        let _grant = services
            .turn_ledger
            .mint(
                &session_id,
                jinn_kernel::common::turn_ledger::MintKind::FreshTurn,
            )
            .expect("fixture mint is admitted");
        let _completed = harness
            .spawn_recorder::<jinn_inference_msg::StreamCompleted>()
            .await;

        // When a cold prune batch lands — the actor hops and returns — and
        // the turn's settle then lands while the worker still holds the batch.
        services
            .bus
            .publish(jinn_session_history_msg::SubmitHistoryMutations {
                session_id: session_id.clone(),
                mutations: vec![jinn_core_types::HistoryMutation::SetContextOverride {
                    entry_id,
                    value: jinn_core_types::ContextOverride::ForcedExclude,
                    source: jinn_core_types::ChangeSource::Internal {
                        label: "test".to_owned(),
                    },
                }],
            })
            .await;
        {
            let mut guard = state.write();
            guard
                .session
                .get_mut(&session_id)
                .expect("session")
                .begin_streaming();
        }
        services
            .bus
            .publish(jinn_turn_coordinator_msg::SettleTurnHistory {
                session_id: session_id.clone(),
                turn: services.live_turn_token(&session_id),
                outcome: jinn_turn_coordinator_msg::SettlementOutcome::Canceled,
                drain_to_input: false,
            })
            .await;

        // Then the settle's history half lands BEFORE the batch is released:
        // the phase reads Idle while the tokenizing hop is still open.
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            let idle = state
                .read()
                .session
                .get(&session_id)
                .is_some_and(|s| s.phase() == jinn_slices::PhaseView::Idle);
            if idle {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "the cancel's settle must land while the cost batch is still held"
            );
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        hold.add_permits(1);
    }
}
