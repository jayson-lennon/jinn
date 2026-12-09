# Event-driven workflows — sessions that react

Part of the workflow reference: [`workflows.md`](workflows.md) covers running and
authoring one, and [`workflow-format.md`](workflow-format.md) covers the sequential
step-file architecture.

Where a sequential workflow is a pipeline of one-shot subagents, an event-driven one is a
**topology of sessions** exchanging messages and reacting to completion events — one
orchestrator, specialist bots, workers on demand. `res/workflows/autodev/` shows it.

```
                 ┌── tell_session ──▶ planner (1)
   orchestrator ─┼── tell_session ──▶ reviewer (1)
                 └── tell_session ──▶ workers (attached on demand)
        ▲                     │
        └──── notify_parent ──┘        (all reports ride one channel)
```

The orchestrator, the human-facing session that started the run, holds the task list, the
ledger, and every decision, and is the only session that talks to every other. Bots are
child sessions from one TOML seed each: a specialist loads once and is redriven with
dispatches, a worker attaches per unit of work. Messaging is hub-and-spoke — a bot knows
only its parent's id, payloads carry file paths, and bots cannot create bots.

## The wake model

All movement is turn-boundary. `tell_session` starts an idle bot at once and queues
behind a busy one's turn; one queued message is all a worker should hold, since the
state files carry the queue. `notify_parent` lands as a user message that starts the
parent's next turn, queueing until that turn ends. Hence **end your turn** — after
dispatching, or when nothing is left, announce it and stop calling tools. Turn ends
are the delivery mechanism; sleep loops and file watching are turn-holding.

## Bot seeds

One TOML file per role, beside the workflow, loaded by absolute path with `load_bot`; it
has the shape of an `[[bot.entry]]` in `jinn.toml` but is workflow-scoped. Load one file
K times for K workers: a pool is one seed loaded repeatedly, not K files.

```toml
[[bot.entry]]
name = "implementor"
behavior = "reset"          # reset | preserve — context across dispatches
trigger = "manual"          # ALWAYS manual for dispatch-driven roles
prep_mode = false
seed_template = "The parent session's id is <parent_id>. The previous run of this bot reported: <prior_report>."

pins = [{ role = "user", text = """ ...standing instructions... """ }]
```

`trigger` is `"manual"` for anything the orchestrator dispatches: a completion trigger
fires on every parent turn end and invents work. `behavior` is `"reset"` when each
dispatch must stand alone, and `"preserve"` when the session's exploration should survive
dispatches — with a hygiene rule, since a pin that keeps verdicts makes the next run
assume from its history.

`seed_template` is the standing text prepended to every dispatch: include `<parent_id>`
so the bot reaches its parent, and `<prior_report>` only when conclusions arrive in an
order that makes the previous one relevant — without the token, `conclude` text never
re-enters context, right for a reviewer judging in arbitrary order. `pins` are standing
instructions for a stranger: role, hard boundaries, the artifact, and the report format,
with information travelling only via `notify_parent`.

## Lifecycle scripts

`run_lifecycle` setup runs once per session, ever; teardown replays its recording from the
session id alone. Spawning a worker is `load_bot` the seed, then setup against the new
session's id, then the dispatch, so it wakes inside its own checkout. Landing is teardown:
merge back, commit, remove the checkout, retire the branch — from recorded coordinates, so
cleanup cannot be skipped or misdirected. Order it so conflicts fail before anything
irreversible. Fossil's `merge` exits 0 on conflict — markers and a `WARNING:` line are the
only signal, so its teardown greps for them — while git's `merge` exits nonzero, so its
teardown gates on that exit. The branch close comes last either way: everything before it
is retryable, a closed branch is not. A conflicted teardown leaves the worker alive; it
knows the code, so the fix dispatch goes to it and teardown re-runs after. Never nest `bash -c`.

## State files and instructions

State that outlives a turn lives in files, each with a declared owner: the ledger (the
orchestrator's private record of constants, paths, session ids, decisions), the tracker
(one file per work item, frontmatter for state, body for the work — the queue and the
run's history), and artifacts (contracts and briefs passed by path, with `save_plan` for
what must survive compaction). Single-writer keeps this safe: the orchestrator writes
every tracker transition and workers never touch it. A sequential `workflow.md` is a flow
list; an event-driven one is instructions, carrying in order the frontmatter; the
constants (branch conventions, tracker and artifact paths, stall thresholds, retry
bounds); the startup sequence (probe the seat, record the ledger, ignore-list run state,
file the goal, load the standing bots, stamp the task list); the loop, numbered stages
naming their step files and stating the turn-end rule; an amendment section for a
workflow edited mid-run (re-read, load new seeds, retire old sessions by never messaging
them, let in-flight workers finish, append a cycle to the ledger, continue — a prompt
update is never a restart); and boundaries. Step files are per-stage procedures written
for the orchestrator. Every dispatch states the report format, short and
first-line-parseable, and work-item ids carry a title slug, never a bare `003`.

## The human, gates, and baselines

Scheduled contacts are not the only contacts: the human can open any bot session and
message it directly, so write the pins to match. A direct message is authoritative input,
followed and disclosed in the next report, and an orchestrator hearing "the human approved
this" checks the channel before doubting the reporter. Sequencing remarks are quality
guidance, read in one sentence at the top of the next turn. State the feature-model
sentence in one line; autodev's is "the human's own branch, assembled incrementally by
teardowns, no landing step."

Gates are measured against a recorded baseline: a "green before you commit" rule needs the
starting state written down, so run the gate on the parent once during planning, record
pre-existing failures in the contract, and measure the worker against that. Without one
it faces an impossible dilemma — commit on red or stall on failures it did not cause —
and invents a justification that reads as dishonesty. Verdicts belong to the verifier.

## Failure handling and what goes wrong

The run has no remote cancel, no attention signal, and no watchdog for wedged turns. A
worker silent far past its expected effort is abandoned: its item returns to the queue
for re-triage, the orphan is named in the next report, and it is never messaged again. An
item bounced past a declared bound (autodev: four consecutive REJECTs) leaves the cycle,
back to the queue with the findings filed as an item. A message queued behind a cancelled
turn can land as an editable draft, so dispatches stay self-contained and idempotent. A
failing run is data: read first.

- Bot-to-bot messaging: the route dies with the sender that cannot reach the target.
- A pin saying "the human only sees X": the human opens every bot session and messages it.
- Names a second run would collide on: a fixed branch, a shared trash dir, a stale purge.
- A held turn: reports queue and never arrive while tool calls keep the turn open.
