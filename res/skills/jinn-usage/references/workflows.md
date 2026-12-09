# Workflows

A workflow is a repeatable task execution context stored under
`~/.config/jinn/workflows/`. It can be anything from a step-by-step
checklist the session follows, to orchestrated concurrent work where
multiple sessions talk to each other. Each step in a workflow is a
markdown file, editable to tune exactly what that step does.

A workflow is a named procedure: one directory under
`~/.config/jinn/workflows/<name>/` holding a `workflow.md` and a `steps/`
directory of prompt files. Nothing runs by itself; running one is a
discipline the session applies. **Run** executes an existing one —
installed, named, or launched with `<leader>sw` — as the orchestrator,
reading its directory and never editing it. **Author** produces that
directory from a procedure the human wants, architecture included. "Make
one and run it" is both, in order; neither is a side effect of the other.

## Running one

- **Workflow picker:** `<leader>sw` (`<enter>` loads the workflow into
  the current session; `<c-enter>` starts a new session for it).
- **Or just ask:** "run the autodev workflow and <what you want>" in a
  single message; jinn picks the workflow up straight from your request.

A loaded workflow drives the session: the session's task list tracks the
steps, and the session walks them, spawning bot sessions where the
workflow says to.

You are the orchestrator; the workflow's files govern and your judgment
supplements them. Read [`workflow-format.md`](workflow-format.md) or
[`workflows-event-driven.md`](workflows-event-driven.md) for your
architecture first. Stamp the task list with `todo_set_list`: one phase
named for the workflow, one task per flow step, updated the moment a
decision or result lands. A loop round becomes new entries added before
the current round closes, written back by resending the whole list with
`todo_set_list`; iterations are new instances.

Read the step file every time; it is the prompt, and dispatching from
memory is the failure this reference exists to prevent. Sequentially that
means one `spawn_subagent` call per step, prompted with the step body,
this run's parameter values, and the paths of its inputs. Check the
step's done-when against the returned message; on a miss, re-dispatch once
with the shortfall named, and stop after a second miss. Event-driven, the
loop body lives in `workflow.md` and the step files are the per-stage
procedures it names. Pass `model` only when the user pinned one, and close
by reporting produced paths and the loop count.

## The harness primitives

Worker sessions come two ways, and what the orchestrator does meanwhile
decides the architecture. `spawn_subagent` blocks: one-shot,
empty-context, frozen orchestrator until the child's final message
returns. `load_bot` returns at once with a standing child session from a
TOML seed, whose report arrives later as a queued message starting your
next turn. Use the first when the next action needs the result, the second
when work proceeds in parallel.

`tell_session` starts an idle bot from its template plus the message and
**queues** behind a busy one's turn. `notify_parent` lands as a user
message that starts the parent's turn, queueing until that turn ends —
which is why an event-driven orchestrator ends its turn after dispatching
or when nothing is left. `conclude` records one summary per run,
re-entering context only through the `<prior_report>` token.
`run_lifecycle` sets a session up once, adopting the last path its script
prints, and tears it down later from the session id alone. `save_plan`
persists a file across compaction.

## Building one

Ask jinn: "I need a code review workflow", "create a workflow that burns
captions into my videos"; it walks you through the creation process and
saves the workflow to `~/.config/jinn/workflows/<name>/`. A workflow is:

| File             | Role                                                                     |
| ---------------- | ------------------------------------------------------------------------ |
| `workflow.md`    | The top-level procedure the running session follows (with `+++` frontmatter naming it) |
| `steps/*.md`     | One markdown file per step; edit these to tune what each step does      |
| `bots/*.toml`    | Bot definitions the workflow attaches (see `bots.md`)                    |
| `lifecycle.toml` | Lifecycle scripts the workflow uses for branch/worktree isolation        |

Rescan with `<c-r>` after editing files by hand; workflows are re-read at
next use (see `configuration.md` for the reload categories).

Authoring is one protocol ending in a preview the user approves before
anything reaches disk. The deliverable is always a workflow — the user
asked for one.

1. **Pick the architecture.** A sequential workflow runs one step after
   another, each dispatched to a fresh subagent, and suits a pipeline. An
   event-driven one runs worker sessions concurrently, fitting flows with
   concurrency, recursion, or long-lived workers. When both fit, prefer
   sequential.
2. **Orient, then ask once.** Ask whether you can form the right questions
   about this domain. A code repo's README says yes, so skip; an AI
   voiceover pipeline says no, so run a few cheap searches first — minutes,
   not an hour — so the questions carry concrete options. Then put every
   question in one message and build regardless of what comes back. A
   question earns its place as one of three things: a **structural fork**
   that changes which steps exist, offered as lettered options with cost and
   a recommendation; an **environment prerequisite** the workflow dies
   without, such as a key or an account; or a **step the user would not have
   thought to name**. Parameter gaps with sensible defaults stay out:
   assume, and let the default appear in the preview.
3. **Preview, then write.** The preview is a chat message shown before
   anything is written: name, architecture, flow list with loop and branch
   lines, parameters with defaults, one line per step file, and for
   event-driven workflows the session topology. It reads in under a minute
   and surfaces every judgment call — a default, an instruction baked into
   a step — or never does. Then create the directory with `mkdir -p` through
   `bash` and report what was created in one closing sentence; running and tweaking
   it are the user's next message, not an offer. An explicit pre-approval —
   "just make it" — collapses both gates; silence is not one.

## What holds in both jobs

The orchestrator orchestrates and does not execute: research, drafts,
code, and reviews belong in dispatched sessions, the exception being a step
whose entire body is conversation with the user. Every dispatch is
self-contained, because the receiver sees only its prompt and the
filesystem: it carries the step file, the absolute paths of everything it
touches, and the report format, pasted rather than retyped. State lives in
files: anything that must survive compaction, a turn boundary, or a
restart is a file with a recorded path. Every prescribed action names its
tool, because an action verb without a mechanism sends the session hunting
— "create a plain new session" once became a `spawn_subagent` subagent,
discarding a bot seed. Fanout is bounded, one session per dispatch, and no
report vanishes: every non-success is re-dispatched, re-triaged, or filed
as an issue.

## The bundled `autodev` workflow

`autodev` is jinn's built-in orchestration loop for agentic coding: you
state **one goal** on your feature branch and the orchestrator does the
rest: decomposes the goal into a file-based issue tracker, a planner bot
plans each issue (splitting big ones into children), implementor bots are
attached on demand and land their work onto your branch through scripted
teardown, and agent-created issues recurse through the same loop. The
human reappears to QA the result, then lands the branch.

Run it via the picker or a single message ("run the autodev workflow and
add dark mode to the settings panel"). See `builtin-prompts.md` for how
it compares against the `#task` single-session workflow.

## Where to look next

| File | Covers |
| --- | --- |
| [`workflow-format.md`](workflow-format.md) | Sequential: layout, `workflow.md` fields, step files, loop notation, task-list stamping, dispatch assembly |
| [`workflows-event-driven.md`](workflows-event-driven.md) | Event-driven: topology, bot seeds, the wake model, lifecycle scripts, state files, orchestrator instructions, failures |
| `res/workflows/autodev/` | The shipped worked example — ten files; the installer copies it to `~/.config/jinn/workflows/autodev/`. Read it before authoring with concurrency |
