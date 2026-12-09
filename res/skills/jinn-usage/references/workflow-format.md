# Workflow format — the sequential architecture

Part of the workflow reference: [`workflows.md`](workflows.md) covers running and
authoring one, and [`workflows-event-driven.md`](workflows-event-driven.md) covers the
session-topology architecture.

```
~/.config/jinn/workflows/<name>/
├── workflow.md
└── steps/
    ├── 01-scope.md
    ├── 02-research.md
    ├── 03-draft.md
    ├── 04-review.md
    └── 05-fix.md
```

One directory per workflow, named in kebab-case; both entries are required, since a
workflow with no steps is a note. The worked example, `res/workflows/autodev/`, is
event-driven.

## `workflow.md`

First the `+++`-fenced TOML frontmatter, the only machine-read part: an empty or missing
`description`, malformed fences, or no frontmatter means discovery skips the workflow,
so it never reaches the `<leader>sw` picker; `name` is optional, the directory name
standing in for it. Second, the **flow**: one ordered entry per step. Plain entries are
prose phrases; `*(inline — conversation)*` marks a step the orchestrator runs because its
whole body talks to the user. Loop and branch lines indent under their step, and the
notation is fixed — a loop line names both target and return edge, and "repeat until"
states its exit condition:

```
- If <condition> → step <n>, then back to step <m> (repeat until <condition>)
- If <condition> → step <n>
```

Third, optional, a **parameters** list: values the run needs, each naming its consumer. A
flow whose loop will not fit this notation needs restructuring.

```markdown
+++
name = "research-report"
description = "Research a topic and deliver a cited brief."
+++

## Flow

1. Scope — ask the user for the topic and depth. _(inline — conversation)_
2. Research the topic.
3. Draft the brief from the research notes.
4. Review the draft against the scope.
   - If the review found issues → step 5, then back to step 4 (repeat until clean).
   - If the review was clean → step 6.
5. Fix the issues the review found.
6. Deliver the brief. _(inline — conversation)_

## Parameters

- topic — what to research; consumed by step 2.
- depth — "quick" or "thorough"; consumed by step 2.
```

## Step files

`steps/NN-slug.md` — a zero-padded number and a kebab-case slug, sorting in execution
order. Each file is a complete prompt for whoever executes it, assuming the reader sees
nothing else: not the workflow, not the other steps, not the conversation that dispatched
it. It says where the step reads its inputs and what it produces, gives the output
location (a path when a later step consumes it, the message when short), and ends with one
`Done when:` sentence. `stop` in the body means the rest of the run is pointless, and the
orchestrator halts and tells the user. User confirmation is a step that must not proceed
without an explicit yes, which the orchestrator relays at dispatch.

## Names, stamped and derived

The task name is the only pointer to a step file, so the correspondence runs both ways.
Flow entry `3. Draft` is stamped as task `3. Draft`, which derives to `steps/03-draft.md`:
the slug lowercases the name and hyphenates it, so `4. Review draft` becomes
`04-review-draft.md`. In reverse, `4b. Review draft (round 2)` strips the round
annotation onto the same file. Instance letters and round annotations live on the list
side only, never in a filename.

## The task list

Stamp it in one `todo_set_list` call: one phase named for the workflow, one task per flow
step in order. Conditionals are stamped and resolved later; a loop is stamped as its
first round only. `pending` means not yet run, so the run's position is the first pending
task; `completed` is set once a step's done-when is met; `cancelled` marks a branch not
taken or a step abandoned after a `stop`, rewritten `— skipped` or `— abandoned after stop`.

A loop round is materialized as new entries, added **before** the current round's last
task completes:

```
Phase: research-report
1. Scope                        [completed]
2. Research                     [completed]
3. Draft                        [completed]
4. Review draft                 [completed]   (found issues — see 4b)
5. Fix issues                   [pending]
4b. Review draft (round 2)      [pending]
```

The next `todo_set_phase` rewrite adds only what exists: `5b. Fix issues (round 2)` appears
only if round 2 also produces issues; a clean round stops generating instances.

## Dispatch assembly

One `spawn_subagent` call per step, whose prompt is three things: the step file's body
verbatim, a parameter block with every value this step consumes, and the paths of prior
outputs it reads. Prior output travels by path, never pasted, and the workflow is never
summarized.

## What goes wrong

- Executing a step inline in the orchestrator instead of dispatching it.
- Growing the format with schema fields, a manifest, or status vocabulary.
- Reopening the conversation after approval with a trailing menu of next steps.
