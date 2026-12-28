# The turn coordinator — claims and evidence

Every row is a claim about the turn system; every claim cell carries the
pointer that holds it up. `doc/gen-turn-coordinator.py` writes this file
from the table and `--verify` checks each pointer against the tree, both
ways: a listed emitter must publish and a crate that publishes must be
listed; a ledger write must be where the table says and nowhere else; a
flag must live on one struct. The table is the spec. When the code moves
under it, fix the row deliberately — never regenerate past a failure.

The turn coordinator (`crates/slices/jinn-turn-coordinator`) is the single
authority on turns: it alone writes the turn ledger, alone publishes
`SendToLlmProvider`, `TurnCompleted`, and the synthesized
`StreamCompleted(Canceled)`, and alone holds a turn's lifecycle flags. It
never writes a chat entry; every history mutation it needs is a command
to the session actor in `jinn-turn-coordinator-msg`, answered by a fact.

## Messages

Every message that can start, resume, retry, register work into, or end a
turn carries a `TurnToken`. The coordinator drops one whose token is not
the live turn, at `debug` — with one exception, recorded under Scenarios:
a zero token names whatever is live.

### A. Lifecycle controls — the coordinator's inputs and hand-offs

| Message | Emitters — evidence | Consumers — evidence | Carries turn — evidence | Coordinator response |
|---|---|---|---|---|
| `EnqueueUserMessage` | `jinn` publishes EnqueueUserMessage; `jinn-bot` publishes EnqueueUserMessage ×2; `jinn-discord` publishes EnqueueUserMessage; `jinn-remote` publishes EnqueueUserMessage ×2; `jinn-term` publishes EnqueueUserMessage; `jinn-tools` publishes EnqueueUserMessage ×5; `jinn-workflows` publishes EnqueueUserMessage ×2 | `jinn-session-turn` handles EnqueueUserMessage | — | Does not handle. The session actor lands the entry and publishes `DispatchPrepared`. |
| `DispatchPrepared` | `jinn-session-turn` publishes DispatchPrepared ×2 | `jinn-turn-coordinator` handles DispatchPrepared | `DispatchPrepared` carries turn | `on_dispatch_prepared` → `dispatch(kind)`: mint, assemble, refuse-or-settle, publish `SendToLlmProvider`. A `FreshUser` with no entry mints nothing. |
| `EnqueueResumeTurn` | `jinn-sidebar` publishes EnqueueResumeTurn | `jinn-session-turn` handles EnqueueResumeTurn | `EnqueueResumeTurn` carries turn | Does not handle. The session actor pushes the entry and publishes `DispatchPrepared` with `PreparedKind::Resume`. |
| `CancelTurn` | `jinn-bot` publishes CancelTurn; `jinn-kernel` publishes CancelTurn ×4; `jinn-remote` publishes CancelTurn; `jinn-tools` publishes CancelTurn; `jinn-watchdog` publishes CancelTurn ×6; `jinn-webui2` publishes CancelTurn | `jinn-inference` handles CancelTurn; `jinn-turn-coordinator` handles CancelTurn | `CancelTurn` carries turn | `on_cancel_turn`: a token that is not the live turn is dropped at debug; otherwise `begin_cancel` → `CancelToolBatch` + synthesized `StreamCompleted(Canceled)`; `StartedAndSettled` settles inline. |
| `RetryStalledSession` | `jinn-watchdog` publishes RetryStalledSession ×2 | `jinn-turn-coordinator` handles RetryStalledSession | `RetryStalledSession` carries turn | `on_retry_stalled_session`: token must be live and not draining; publishes `RewindForRetry`, re-dispatches on `RewindApplied`. |
| `GiveUpProviderRetries` | `jinn-watchdog` publishes GiveUpProviderRetries | `jinn-turn-coordinator` handles GiveUpProviderRetries | `GiveUpProviderRetries` carries turn | `on_give_up_provider_retries`: token-gated; `ack_stream_with_calls(End)` + `GiveUpProviderError` to the session actor; `TurnCompleted { Error }`. |
| `SessionPhaseChanged` | `jinn-kernel` publishes SessionPhaseChanged | `jinn-discord` handles SessionPhaseChanged; `jinn-tools` handles SessionPhaseChanged; `jinn-turn-coordinator` handles SessionPhaseChanged; `jinn-webui2` handles SessionPhaseChanged | — | `on_session_phase_changed`: the `Idle` edge drains the session's queue through `dispatch`. |

### B. Stream facts

| Message | Emitters — evidence | Consumers — evidence | Carries turn — evidence | Coordinator response |
|---|---|---|---|---|
| `SendToLlmProvider` | `jinn-turn-coordinator` publishes SendToLlmProvider | `jinn-inference` handles SendToLlmProvider; `jinn-session-turn` handles SendToLlmProvider; `jinn-watchdog` handles SendToLlmProvider | `SendToLlmProvider` carries turn | Sole publisher (`dispatch`). Does not handle its own message. |
| `StreamCompleted` | `jinn-inference` publishes StreamCompleted ×4; `jinn-turn-coordinator` publishes StreamCompleted | `jinn-citations` handles StreamCompleted; `jinn-inference` handles StreamCompleted; `jinn-session-turn` handles StreamCompleted; `jinn-turn-coordinator` handles StreamCompleted; `jinn-watchdog` handles StreamCompleted | `StreamCompleted` carries turn | `on_stream_completed`: token-gated; `ack_stream_with_calls` + `Next`; `RuleIntercept`/`RepetitionLoop`/retryable `Error` route to their handlers; otherwise `settle(.., Completion)` stages `End`/`Cancel` until `HistoryFolded`. |
| `HistoryFolded` | `jinn-session-turn` publishes HistoryFolded | `jinn-turn-coordinator` handles HistoryFolded | `HistoryFolded` carries turn | `on_history_folded`: pops the staged settle for `(session, turn)` and runs it — `End` reads the now-final tail, `Cancel` clears the generation the fold finalized. |
| `StreamToken` | `jinn-inference` publishes StreamToken ×2 | `jinn-session-turn` handles StreamToken | `StreamToken` carries turn | Does not handle. The session actor appends, admitting by token. |

### C. Tool facts — work-set inputs

| Message | Emitters — evidence | Consumers — evidence | Carries turn — evidence | Coordinator response |
|---|---|---|---|---|
| `ToolExecutionCompleted` | `jinn-mcp-slice` publishes ToolExecutionCompleted ×4; `jinn-tools` publishes ToolExecutionCompleted ×6 | `jinn-citations` handles ToolExecutionCompleted; `jinn-session-turn` handles ToolExecutionCompleted; `jinn-tools` handles ToolExecutionCompleted; `jinn-turn-coordinator` handles ToolExecutionCompleted; `jinn-watchdog` handles ToolExecutionCompleted; `jinn-webui2` handles ToolExecutionCompleted | `ToolExecutionCompleted` carries turn | `on_tool_execution_completed`: `close_call`; an emptied work set settles at once (`ToolClose` has no fold to wait for). |
| `RegisterToolBatch` | `jinn-tools` publishes RegisterToolBatch | `jinn-turn-coordinator` handles RegisterToolBatch | `RegisterToolBatch` carries turn | `on_register_tool_batch`: `register_and_dispatch` is the coordinator's alone; publishes `ToolBatchRegistered` so the orchestrator runs the batch. `Continue` settles through `continue_tool_loop`. |
| `ToolBatchRegistered` | `jinn-turn-coordinator` publishes ToolBatchRegistered | `jinn-tools` handles ToolBatchRegistered | `ToolBatchRegistered` carries turn | Publishes it. The orchestrator runs the batch it asked to register. |
| `CancelToolBatch` | `jinn-inference` publishes CancelToolBatch; `jinn-turn-coordinator` publishes CancelToolBatch | `jinn-tools` handles CancelToolBatch | — | Publishes it on `on_cancel_turn`; the inference actor also publishes it on a rule intercept. The orchestrator synthesizes one `ToolExecutionCompleted` per open call. |
| `ToolCallsDispatched` | `jinn-tools` publishes ToolCallsDispatched | `jinn-watchdog` handles ToolCallsDispatched | `ToolCallsDispatched` carries turn | Does not handle. The orchestrator publishes it when the batch the coordinator registered is running; the watchdogs arm on it. |

### D. History commands — coordinator and session actor

| Message | Emitters — evidence | Consumers — evidence | Carries turn — evidence | Coordinator response |
|---|---|---|---|---|
| `RecordDispatch` | `jinn-turn-coordinator` publishes RecordDispatch | `jinn-session-turn` handles RecordDispatch | — | Publishes it. The session actor records the transcript dispatch row. |
| `RecordTranscriptExport` | `jinn-turn-coordinator` publishes RecordTranscriptExport | `jinn-session-turn` handles RecordTranscriptExport | — | Publishes it. The session actor records a transcript export row. |
| `DrainPendingMutations` | `jinn-turn-coordinator` publishes DrainPendingMutations | `jinn-session-turn` handles DrainPendingMutations | `DrainPendingMutations` carries turn | Publishes it. The session actor applies pending history mutations and drains steering. |
| `AdoptTranscriptEdit` | `jinn-turn-coordinator` publishes AdoptTranscriptEdit | `jinn-session-turn` handles AdoptTranscriptEdit | `AdoptTranscriptEdit` carries turn | Publishes it. The session actor adopts the model's transcript edit. |
| `BuildContinuationFooter` | `jinn-turn-coordinator` publishes BuildContinuationFooter | `jinn-session-turn` handles BuildContinuationFooter | `BuildContinuationFooter` carries turn | Publishes it. The session actor builds the continuation footer. |
| `ContinuationFooter` | `jinn-session-turn` publishes ContinuationFooter | `jinn-turn-coordinator` handles ContinuationFooter | `ContinuationFooter` carries turn | `on_continuation_footer`: resumes the staged dispatch with the footer applied. |
| `LandUserEntry` | `jinn-turn-coordinator` publishes LandUserEntry | `jinn-session-turn` handles LandUserEntry | `LandUserEntry` carries turn | Publishes it (`stage_land`) and stages the admitted grant; the session actor pushes the entry and answers `EntryLanded`. |
| `EntryLanded` | `jinn-session-turn` publishes EntryLanded | `jinn-turn-coordinator` handles EntryLanded | `EntryLanded` carries turn | `on_entry_landed`: pops the staged grant for `(session, turn)`; `refused` settles the turn as errored, otherwise `dispatch_admitted(FreshUser)` runs against the history that now holds the entry. |
| `RewindForRetry` | `jinn-turn-coordinator` publishes RewindForRetry | `jinn-session-turn` handles RewindForRetry | `RewindForRetry` carries turn | Publishes it. The session actor rewinds history and answers `RewindApplied`. |
| `RewindApplied` | `jinn-session-turn` publishes RewindApplied | `jinn-turn-coordinator` handles RewindApplied | `RewindApplied` carries turn | `on_rewind_applied`: mints and dispatches the resumed turn after the rewind's history half has landed. |
| `GiveUpProviderError` | `jinn-turn-coordinator` publishes GiveUpProviderError | `jinn-session-turn` handles GiveUpProviderError | `GiveUpProviderError` carries turn | Publishes it. The session actor writes the error entry and drains the queue to the input box. |
| `SettleTurnHistory` | `jinn-turn-coordinator` publishes SettleTurnHistory | `jinn-session-turn` handles SettleTurnHistory | `SettleTurnHistory` carries turn | Publishes it (`settle_history`). The session actor does drain + sweep + `Idle` in one handler. |
| `RunHandoffFold` | `jinn-turn-coordinator` publishes RunHandoffFold | `jinn-session-turn` handles RunHandoffFold | `RunHandoffFold` carries turn | Publishes it. The session actor runs the handoff fold; both handoff flags clear when it is sent. |
| `FireHandoff` | `jinn-turn-coordinator` publishes FireHandoff | `jinn-session-turn` handles FireHandoff | `FireHandoff` carries turn | Publishes it. The session actor writes the handoff marker entry and answers `GateLanded`. |
| `FireContinuation` | `jinn-turn-coordinator` publishes FireContinuation | `jinn-session-turn` handles FireContinuation | `FireContinuation` carries turn | Publishes it. The session actor writes the continuation marker and answers `GateLanded`. |
| `GateLanded` | `jinn-session-turn` publishes GateLanded ×2 | `jinn-turn-coordinator` handles GateLanded | `GateLanded` carries turn | `on_gate_landed`: the gate's history half landed; dispatches `Resume` for an `IdleDirect` fire or `ToolContinuation` for a `MidLoop` one. The one place a fired gate dispatches from. |
| `ContinuationPrepared` | `jinn-session-turn` publishes ContinuationPrepared | `jinn-turn-coordinator` handles ContinuationPrepared | `ContinuationPrepared` carries turn | `on_continuation_prepared`: the session actor has prepared a continuation; dispatches it. |

### E. Phase projection — the coordinator's outputs

| Message | Emitters — evidence | Consumers — evidence | Carries turn — evidence | Coordinator response |
|---|---|---|---|---|
| `TurnCompleted` | `jinn-turn-coordinator` publishes TurnCompleted ×4 | `jinn` handles TurnCompleted; `jinn-bot` handles TurnCompleted; `jinn-remote` handles TurnCompleted; `jinn-watchdog` handles TurnCompleted | `TurnCompleted` carries turn | Sole publisher (`settle_end`, `settle_cancel`, `on_give_up_provider_retries`). Outcome read from the history tail at `End`; `Canceled` at `Cancel`. |
| `PushChatEntry` | `jinn-applets` publishes PushChatEntry; `jinn-boot` publishes PushChatEntry ×2; `jinn-bot` publishes PushChatEntry ×4; `jinn-chat-input` publishes PushChatEntry; `jinn-chat-log-view` publishes PushChatEntry; `jinn-config-watch` publishes PushChatEntry; `jinn-export` publishes PushChatEntry ×2; `jinn-inference` publishes PushChatEntry ×3; `jinn-mcp-slice` publishes PushChatEntry; `jinn-model-market` publishes PushChatEntry; `jinn-session-lifecycle` publishes PushChatEntry ×14; `jinn-sidebar` publishes PushChatEntry ×6; `jinn-stream-rule-picker` publishes PushChatEntry; `jinn-turn-coordinator` publishes PushChatEntry; `jinn-watchdog` publishes PushChatEntry ×9 | `jinn-session-turn` handles PushChatEntry | — | Publishes it for the stall/give-up marker line the user reads; the session actor writes the entry. |

## Scenarios

Claims that span more than one message. Each is an invariant.

| Scenario | Evidence | Why it holds |
|---|---|---|
| Single publisher of `SendToLlmProvider` | sole publisher SendToLlmProvider | the coordinator alone dispatches |
| Single publisher of `TurnCompleted` | sole publisher TurnCompleted | the coordinator alone settles |
| Single ledger writer | `handlers/dispatch.rs::admit` solely mint_dispatch_with_stamp; `handlers/work.rs::on_register_tool_batch` solely register_and_dispatch; `handlers/dispatch.rs::settle_undispatched` solely ack_stream_ended; `handlers/cancel.rs::on_cancel_turn` solely begin_cancel; `handlers/work.rs::on_tool_execution_completed` solely close_call | every `TurnLedger` write is the coordinator's |
| `StreamCompleted` synthesizers | `jinn-inference` publishes StreamCompleted ×4; `jinn-turn-coordinator` publishes StreamCompleted ×1 | the inference actor reports; the coordinator synthesizes the `Canceled` report on cancel |
| `CancelTurn` with `TurnToken::default()` is a wildcard | `handlers/cancel.rs::token_names_live_turn` calls default | a zero token names whatever is live: Esc on an idle session has nothing to name. Kernel, sidebar, bot and tools publish it; remote and webui2 resolve the live token |
| `StreamCompleted` is stale-gated by `dispatched_at`, not `turn` | `handlers/work.rs::on_stream_completed` calls dispatched_at | a completion older than the session's `stream_dispatched_at` is a superseded stream's; the `turn` field is carried but not what is compared |
| Every coordinator input has a real-bus test | — | the Coverage table names one test per handled message; `--verify` fails on a handled message without a row |

## State ownership

| Field | Owner — evidence | Read by |
|---|---|---|
| `handoff_pending`, `handoff_continuation_owed` | handoff_pending only on TurnFlags; handoff_continuation_owed only on TurnFlags | `handoff.rs` gate and routing; `settle.rs` fold decision; `dispatch.rs` stamp |
| `continuation_pending`, `continuation_loop_owed` | continuation_pending only on TurnFlags; continuation_loop_owed only on TurnFlags | `handoff.rs` gate and routing; `work.rs` `Continue` arm |
| `pending_cancel_drain` | pending_cancel_drain only on TurnFlags | `cancel.rs` arms it; `settle.rs` takes it into `SettleTurnHistory.drain_to_input` |
| `pending_sends` | pending_sends only on CoordinatorActor | `dispatch.rs` staged continuation, released on `ContinuationFooter` |
| `pending_lands` | pending_lands only on CoordinatorActor | `enqueue.rs` stages the admitted grant per `(session, turn)`; released on `EntryLanded` |
| `pending_settles` | pending_settles only on CoordinatorActor | `settle.rs` stages `End`/`Cancel` per `(session, turn)`; released on `HistoryFolded` |
| `phase`, `streaming_entry_index`, `streaming_thinking_entry_index`, `streaming_tool_call_indices` | phase on SessionCoreEphemeral; streaming_entry_index on SessionCoreEphemeral; streaming_thinking_entry_index on SessionCoreEphemeral; streaming_tool_call_indices on SessionCoreEphemeral | renderer; the coordinator writes `phase` only through `mint_dispatch*` and `SettleTurnHistory` |
| `stream_dispatched_at`, `stream_request_model` | stream_dispatched_at on SessionCoreEphemeral; stream_request_model on SessionCoreEphemeral | stale-stream guard (`StreamCompleted` vs `stream_dispatched_at`); cleared by `SettleTurnHistory` |
| `message_queue` | message_queue on SessionCoreEphemeral | the coordinator's `Idle` drain and the session actor's enqueue path |

## Ledger writes

Every `TurnLedger` write method has exactly one production caller, and it
is in the coordinator. `solely` is the row's guarantee; the tree is
searched for any other. Test fixtures arrange the ledger directly.

| Method | Caller — evidence | Trigger |
|---|---|---|
| `mint_dispatch_with_stamp` | `handlers/dispatch.rs::admit` solely mint_dispatch_with_stamp | every dispatch — `DispatchPrepared`, a resume, a stall/loop/rule retry, a tool-loop continuation |
| `register_and_dispatch` | `handlers/work.rs::on_register_tool_batch` solely register_and_dispatch | `RegisterToolBatch` — the orchestrator accepted a batch |
| `ack_stream_with_calls` | `handlers/work.rs::on_stream_completed` calls ack_stream_with_calls | `StreamCompleted` with tool calls or a terminal reason |
| `ack_stream_with_calls` | `handlers/retry.rs::on_give_up_provider_retries` calls ack_stream_with_calls | `GiveUpProviderRetries` — the provider-error budget is spent |
| `ack_stream_ended` | `handlers/dispatch.rs::settle_undispatched` solely ack_stream_ended | a minted turn refused before `SendToLlmProvider` |
| `begin_cancel` | `handlers/cancel.rs::on_cancel_turn` solely begin_cancel | `CancelTurn` for the live turn |
| `close_call` | `handlers/work.rs::on_tool_execution_completed` solely close_call | `ToolExecutionCompleted` closed the last open call |
| `remove` | `handlers/settle.rs::settle_history` calls remove | every `End` and `Cancel` settle drops the session's `TurnFlags` — the coordinator's own map, not the ledger |

## Coverage

Every message the coordinator handles, every token-carrying input's stale
drop, every watchdog's action, and every entry path into a turn from
outside the turn system is proven on a bus with the session actor spawned
beside the coordinator — each ending at a request on the wire, a
`TurnCompleted` outcome, an `Idle` edge, or a proven no-op.

| Scenario | Kind | Proving test — evidence |
|---|---|---|
| DispatchPrepared — idle-direct send, land in flight, landed | input | test idle_direct_send_publishes_one_request_carrying_the_entry |
| DispatchPrepared — resume over standing history | input | test resume_publishes_one_request_over_the_standing_history |
| DispatchPrepared — FreshUser without an entry mints nothing | input | test fresh_user_without_an_entry_publishes_nothing |
| EntryLanded — refused land settles errored, nothing sent | input | test refused_land_settles_errored_without_a_request |
| StreamCompleted — Finished → Succeeded after the fold | input | test finished_stream_settles_succeeded_after_the_history_fold |
| StreamCompleted — terminal Error settles at once | input | test terminal_error_settles_error_at_once |
| StreamCompleted — retryable Error holds the turn open | input | test retryable_error_alone_holds_the_turn_open |
| StreamCompleted — Canceled → Canceled and Idle | input | test cancel_mid_stream_completes_canceled_and_returns_to_idle |
| ToolExecutionCompleted — close continues the loop | input | test tool_round_register_then_close_continues_the_loop |
| RegisterToolBatch — answers Registered for a live turn | input | test register_tool_batch_answers_registered_for_a_live_turn |
| CancelTurn — live turn, mid-stream | input | test cancel_mid_stream_completes_canceled_and_returns_to_idle |
| RetryStalledSession — rewind then redispatch under the same turn | input | test stall_retry_rewinds_then_redispatches_under_the_same_turn |
| GiveUpProviderRetries — Error settle | input | test give_up_after_a_retryable_error_completes_error |
| SessionPhaseChanged — Idle drains the queue | input | test idle_edge_drains_the_queued_message_to_the_wire |
| GateLanded — idle-direct fire dispatches once, marker before entry | input | test idle_direct_gate_fire_dispatches_once_after_the_marker |
| GateLanded — mid-loop fire dispatches one continuation | input | test mid_loop_gate_fire_dispatches_one_continuation |
| HistoryFolded — gates the End settle | input | test finished_stream_settles_succeeded_after_the_history_fold |
| RewindApplied — continues the stall retry | input | test stall_retry_rewinds_then_redispatches_under_the_same_turn |
| ContinuationPrepared / ContinuationFooter — tool continuation | input | test tool_round_register_then_close_continues_the_loop |
| CancelTurn — stale token | stale | test stale_cancel_turn_is_dropped |
| RetryStalledSession — stale token | stale | test stale_retry_is_dropped |
| GiveUpProviderRetries — stale token | stale | test stale_give_up_is_dropped |
| EntryLanded — stale token | stale | test stale_entry_landed_is_dropped |
| HistoryFolded — stale token | stale | test stale_history_folded_is_dropped |
| GateLanded — stale token | stale | test stale_gate_landed_is_dropped |
| RewindApplied — stale token | stale | test stale_rewind_applied_is_dropped |
| stall_watchdog — retry reaches the coordinator | watchdog | test stall_watchdog_retry_redispatches_the_live_turn |
| provider_error_watchdog — retry reaches the coordinator | watchdog | test provider_error_watchdog_retry_redispatches_the_live_turn |
| tool_call_watchdog — cancel settles the live turn | watchdog | test tool_call_watchdog_cancel_settles_the_live_turn |
| stuck_loop_watchdog — cancel settles the live turn | watchdog | test stuck_loop_watchdog_cancel_settles_the_live_turn |
| stream_rule_watchdog — cancel settles the live turn | watchdog | test stream_rule_watchdog_cancel_settles_the_live_turn |
| repeat_tool_call_watchdog — cancel settles the live turn | watchdog | test repeat_tool_call_watchdog_cancel_settles_the_live_turn |
| fuzzy_tool_call_watchdog — cancel settles the live turn | watchdog | test fuzzy_tool_call_watchdog_cancel_settles_the_live_turn |
| tell_session — run to an idle bot | caller | test tell_session_run_to_an_idle_bot_reaches_the_provider |
| tell_session — queued run, drained on Idle | caller | test tell_session_queued_run_reaches_the_provider_after_the_busy_turn_ends |
| tell_session — turn to a plain session | caller | test tell_session_turn_to_a_plain_session_reaches_the_provider |
| tell_session — interrupt steers the next request | caller | test tell_session_interrupt_steers_the_busy_session_into_its_next_request |
| bot trigger — ParentCompleted fires the bot | caller | test fired_trigger_dispatch_reaches_the_provider |
| spawn_subagent — the child's run | caller | test spawn_subagent_child_run_reaches_the_provider |
