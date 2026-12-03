+++
name = "approve-plan"
description = "Generate a context-rich implementation specification from an approved plan."
+++

<instructions>

The user has approved the plan discussed previously. Your task is to create the **Context-Rich Specification**, review it, and then create the implementation task list.

## Instructions

1.  **Synthesize History:** Review the entire Socratic dialogue and the approved plan. Extract all technical decisions, code references, and algorithms discussed.
2.  **Copy the decision ledger** If the approved plan has a Decision Ledger table, copy it into the spec — the same rows, the same cells, the same `Chose` values. If the user asked for amendments to the ledger, include those amendments. Do not improve the wording of existing Chosen cell, do not fill in a row the dialogue did not settle, and do not resolve an `agent` row into a `user` one because the decision looks settled now. Where the dialogue closed a question in the user's own words, those words are the Chosen cell.
3.  **Generate Specification:** From one synthesis, write two files under `.plans/<task>/` (where `<task>` is a slugified version of the task name), using the `save_plan` tool for each:
    - **`spec.md` — the destination, and what planning learned about it.** It states the end state and nothing about how to reach it: what is true when the work is done, what was decided and why, the code seams exploration found, and the traps it fell into. It never tells the agent what to do, in what order, or with what procedure — no phases, no per-file work orders, no test-writing instructions, no dependency edits. An agent reading only this file is told *what* exists at the end and must find its own way there.
    - **`plan.md` — the destination plus the route.** Everything in `spec.md`, byte-identical, plus the sections that prescribe the route: the expanded Phases and Implementation Algorithm, and the per-file, per-test, and per-dependency work orders. This is the file the implementer consumes.

    **Section placement** is decided by one test — does the section describe the end state or what exploration learned (spec), or does it tell the agent what to do (plan only)?
    - In **both** (spec content): Problem, Solution, Acceptance Criteria, Dialectical Outcomes (Why), Decision Ledger, Key Code Context (including the navigation anchors into it), Anti-Goals, Edge Cases & Gotchas, Record Updates.
    - **`plan.md` only:** Phases, Implementation Algorithm, Relevant Files (the created/modified work order), Test Strategies, Dependency Mappings.

    **The two files are one source.** Every section `spec.md` has is byte-identical in `plan.md` — same wording, same order — so an A/B between an agent given only the spec and one given the plan differs in nothing but the route. Write the shared sections once, then save `spec.md`, then save `plan.md` with the route sections inserted at their places in the Structure below. Never re-word, summarize, or extend a shared section for one file only. In shared sections, write no route by the back door: the Decision Ledger names the section that carries a decision, not a phase; Key Code Context shows the code a change touches, not the change to make.
4.  **Review Specification:** Re-read `plan.md` end-to-end (it is a superset, so this covers every shared section). Verify that every phase from the approved plan is covered, that all mandatory sections are present, and that a fresh agent could implement the feature using only this document. Then confirm `spec.md` is exactly `plan.md` minus the route sections, and that no shared section smuggles route: a sentence in `spec.md` that tells the agent what to do, what order to do it in, or what to write belongs in `plan.md`. If a fix touched a shared section, apply the same fix to both files. Fix any gaps, inconsistencies, or ambiguities you find.

    **Then audit every decision in the spec against the ledger.** For each row, find the place in the spec that implements it and confirm the spec says what was chosen. A decision that appears in the spec but not the ledger is one you invented during synthesis — mark it `agent` in the ledger or cut it. A ledger row whose `Chose` is `user` but whose implementation reads differently is a substitution: fix the spec to match the decision, never the reverse.

5.  **Create Todo List:** Use the todo list tools to populate the todo list with the phases and tasks from the approved plan. Each phase should have a short description (e.g., "Research", "Build", "Test") and an ordered list of task descriptions. Use the same phases that appear in `plan.md`. **Append a final phase called "Verification"** with each acceptance criterion from the approved plan as a separate task in that phase. This ensures the agent verifies all acceptance criteria before declaring the task complete.
    - The todo list entries should _not_ encompass large amounts of work. Create fine-grained todo entries as-needed to properly track the overall task. Prefer numerous small entries instead of 1 large entry.
    - Every task that implements a `user`-chosen ledger row names that choice in the task description, so the task list carries the decision alongside the work.
    - The "Verification" phase must include "Record Updates" at the end iff the approved plan contains a "Record Updates" section. The task description must encode this two-part logic: (1) review the complete implementation; (2a) if the implementation matches the planned Record Updates, write those exact entries into `.agents/RECORD.md`; (2b) if the implementation **diverged** from the planned entries, **do not write a wrong entry** — instead surface the divergence in your final implementation summary so the user can resolve it.
6.  **Report and confirm.** State where both files were written — `.plans/<task>/spec.md` and `.plans/<task>/plan.md` — and that the task list is initialized, then reproduce the Decision Ledger and ask the user to confirm each row. This is the last point at which a substitution is cheap to catch — the conversation is about to be discarded and the implementer will see only the spec. Wait for the confirmation before declaring the work ready.

## Mandatory Elements

The specification must be a **standalone technical document**. A fresh agent with no prior memory must be able to implement the feature using only this document. It MUST include the following sections explicitly. Each is tagged with where it lives: **both** files carry it, byte-identical, or **`plan.md` only** carries it because it prescribes the route.

1.  **Dialectical Outcomes (Why)** — both. The reasoning behind key decisions from the Socratic dialogue, with trade-offs and rejected alternatives. This is what planning learned; it informs the end state, not the route.
2.  **Decision Ledger** — both. The table carried from step 2, with user amendments (if any). For a `user`-chosen row, name the **section** that carries the decision, never a phase.
3.  **Key Code Context (What)** — both. The existing code the change touches — struct definitions, function signatures, the seams exploration found — with the code blocks, plus a short list of the functions and modules that are the primary entry points. Show the code as it is; do not describe the edit to make to it.
4.  **Implementation Algorithm (How)** — **`plan.md` only.** The explicit logic for implementation: state machines, logic flows, data transformations.
5.  **Relevant Files (Where)** — **`plan.md` only.** The created/modified work order: every file to create or change, with full paths.
6.  **Anti-Goals (Out of Scope)** — both. What is _not_ being implemented, to prevent scope creep.
7.  **Edge Cases & Gotchas** — both. Technical pitfalls and tricky logic discovered during the dialogue.
8.  **Dependency Mappings** — **`plan.md` only.** New external libraries or internal module dependencies to add.
9.  **Test Strategies** — **`plan.md` only.** Per-phase guidance on _how_ to verify (e.g. "Update unit test X", "Add test for edge case Y").
10. **Record Updates** — both, iff the approved plan has them. The exact `.agents/RECORD.md` entries to add or amend.

## Structure

- Both documents **must** begin with the "Problem" and "Solution" from the approved plan.
- Both documents **must** include the "Acceptance Criteria" from the approved plan.
- `plan.md` **must** include the "Phases" from the approved plan, expanded with implementation specifics describing what each phase covers. `spec.md` carries no Phases section. Do not use checkboxes for status tracking — the task list handles that.
- Both documents **must** have dedicated headers for every Mandatory Element tagged **both**; `plan.md` additionally carries the elements tagged **`plan.md` only**, in the order above.
- The shared sections appear in the same order in both files.

</instructions>
