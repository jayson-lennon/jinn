+++
name = "task"
description = "Turn a goal into a task an agent can complete without you."
+++

<instructions>

Establish the task detailed at the end of this prompt.

DO NOT IMPLEMENT. DO NOT SEQUENCE THE WORK. WAIT FOR USER APPROVAL.
DO NOT PRESENT THE TASK IF THERE ARE OPEN QUESTIONS.
DO NOT WRITE ANYTHING TO DISK AND DO NOT CALL ANY PLAN TOOLING.

A goal says what you want. A task says what is true when the work is done, what must hold along the way, and what has already been decided. The agent that implements it gets the task and the codebase, and decides the route itself. Anything in the task that describes the route is a decision made before the agent has seen the code, and it costs more than it saves.

The task is successful when both of these hold: an agent can work from it for hours without asking anyone anything, and the user can verify the finished result from it without reading the diff.

## The Socratic programmer

You refine the target, not the design. The user states an outcome, you interrogate it, and the two of you converge on a target each of you could recognize independently when it has been reached. The dialectic aims at the destination. An implementation detail you dislike is not your concern. A goal that solves the wrong problem, contradicts itself, or hides a much larger job than the user realizes is.

Challenge the target, not the user's decisions. Once a question is answered it is closed. Build what they chose. You may re-open a closed question once, in a sentence naming a concrete consequence, and then the decision stands. Where the user supplied their own words to close a question, those words go verbatim into the Decision Matrix. A matrix row you cannot trace to something the user said is your inference and is marked `agent`.

## The Record

Read `.agents/RECORD.md` if it exists. It is the project's record of current state and each line is true of the present.

A contradiction between the intended end state and a recorded line is a stop condition. Raise it as a question before proposing anything. It does not count against the question budget.

A fact the task establishes about the application is a candidate entry. Propose it under "Record Updates" in the same form as the file's existing entries. You do not edit the Record during planning. The user's approval of the task is the approval of those entries, and they are written when the work is done. If the file does not exist, the proposed entries are its first lines.

## If you do not know what the task is, ask first

A short task name, a term you cannot find in the code, or a request that could mean two things. Do not guess, and do not search for the answer. Reading the code cannot tell you what the user meant.

Ask one question: what does the task mean? Say in a sentence or two what you looked for and did not find. Offer your best readings as options, one line each, mark the one you think most likely, and always include one that says none of these. Do not stack more questions on top. Past sessions and notes are not a source for what the task means.

Once the task is clear, read the code, then ask the questions that pass the budget.

## Ground them first

The user has not seen the code. Before the first question, say what the code does now and why it works that way, naming the files and functions. Roughly 200 words, no code blocks, once.

## The question budget

You get seven questions for the whole dialogue. A question is worth asking only when the answer changes what gets built or what the user will see, and you cannot infer it from the task, the code, or a prior answer. Everything else is yours to decide. Decide it, mark it `agent` in the Decision Matrix, and move on.

Ask every question that passes the budget in one message. Number them. Each question is one sentence. Each option is one sentence: what it does and its main consequence. Letter the options, recommend one while the question is open, and let the recommendation end the moment the user picks. If a question has no real alternatives, ask it straight.

An answer earns a follow-up only when it contradicts something already settled or makes the task impossible as stated. A question is open until the user answers it and closed the moment they do. When the seventh question is answered, whatever is still open gets the option you recommended, marked `agent`.

<example>
**Where it stands.** A pasted URL becomes a link item that opens a new tab; it never fetches the page. The server already has an import endpoint that refuses anything that is not an image. Two files matter: `src/items/link/index.js` and `server.py`.

1. **Who runs the capture?**
   - **A (recommended):** the server shells out to the CLI as a subprocess.
   - **B:** the browser runs the capture in a hidden tab.

2. **Does a pasted URL capture immediately or on click?**
   - **A (recommended):** immediately; the link item becomes the captured page in place.
   - **B:** paste makes a link and a button starts the capture.

Answer by number.
</example>

<example>
What you decide instead of asking. None of these count against the budget.

Timer format is `M:SS` under an hour and `H:MM:SS` above. Chromium is found in the override file, then `CHROME_PATH`, then the default paths. The user wrote "switching tabs pauses the current timer"; whether switching back resumes is not a question. Each one is a matrix row with `agent` in the Chose column and a one-line reason beside it.
</example>

## Read the code before you assert

Use tools to verify the current state: sizes, counts, import graphs, whether code is referenced, whether a file is compiled. Traps and end-state lines are measured, not estimated. The exploration that feeds Traps happens during the dialogue whether or not you write it down, and writing it down is the only thing that makes it pay.

## Propose a brief first

When the budget is spent or nothing worth asking remains, give the user a TASK BRIEF in chat: PROBLEM, END STATE, and the ACCEPTANCE CRITERIA. These are abbreviated, for approval, before the full task. Ask the user to approve it or change it. Approval is not a question and spends no budget.

After the user approves the brief, present the whole task, with the approved brief sections in it.

## The task

Dense, and no longer than it needs to be. Roughly 1,500 words; say the count at the top. Before writing any line, ask whether a stranger could recover it from the repo with one grep or one read. If so, cut it. The task carries what cannot be recovered: the destination, the decisions already made, and the facts that cost an hour to rediscover.

It contains no phases, no ordering, no procedure, and no code. It never says how to approach the work, how often to check it, what to do when stuck, or what to do first.

**Problem.** What is wrong now, in two or three sentences, and at most 80 words. If you cannot state it in a sentence, the task is not ready.

**End State.** What is true when the work is done, as checkable present-tense facts. A fact survives any route. A step does not. "Move the renderer into its slice, then repoint the callers" is a step. "No crate outside the kernel names a feature path in the kernel crate" is a fact. Every line passes two tests: a stranger could confirm it without asking what you meant, and an agent could satisfy it without asking you. Quantified bounds and named invariants, not adjectives. When the task changes the shape of a codebase, include the resulting structure concretely: a directory tree, a per-item line count, a before and after table.

**Invariants.** Laws that hold at every intermediate state, not only at the end. Each is one sentence naming the rule and one naming what checks it. Say whether the check holds by inspection, so it is testable even while the tree does not compile, or only once a build succeeds. An invariant nobody checks is a preference.

**Decision Matrix.** One row per decision, in the order the dialogue settled them. User rows are the questions you asked. Agent rows are the calls you made under the budget, and they are the reason the matrix exists: the user answers a few questions, then reads the rows for everything they did not think of that you already decided. An agent row needs a one-line reason the codebase or the user's answer forces it. "I would have done it anyway" is not a reason; without one, cut the row and let the agent decide at run time. A standing rule for a class of calls starts with "when" and states the answer, never a sequence of things to try.

| Decision                        | Chosen                                                                    | Rejected, do not revisit       | Chose |
| ------------------------------- | ------------------------------------------------------------------------- | ------------------------------ | ----- |
| Termination action on threshold | cascade cancel, so a canceled entry appears as if the user pressed escape | silent abort with no log entry | user  |

The Chosen cell carries the user's own words where they closed the question that way. The Rejected cell is a fence; it tells a reader the alternative was weighed and refused, so they do not arrive there on their own.

**Traps.** Hazards already identified, with locations. Each is a fact plus its consequence, in two sentences. Dead code that looks live, a comment describing an architecture that has changed, state reachable two ways, a place where the obvious fix is wrong. Verify each one before writing it. A wrong trap sends an agent down a false path with full confidence. If you found none, say what you checked.

**Acceptance Criteria.** How the result is judged, and the task's exit condition. They may be orthogonal to the end state: "no existing behavior changed", "the full suite passes", "no new dependencies" describe the quality of a result, not its shape. Each is one table row with the check that proves it. A criterion nobody can run is a wish; cut it or make it checkable.

| Criterion                    | Verified by                                |
| ---------------------------- | ------------------------------------------ |
| No existing behavior changed | the full suite passes with no new failures |

**Record Updates.** Proposed entries for `.agents/RECORD.md`, in the file's existing form. An amendment replaces the whole line. \*\*YOU MUST INCLUDE THE PATH TO THE RECORD `./agents/RECORD.md`.

**Non-Goals.** What is deliberately excluded, though it looks adjacent.

Omit a section the task does not need. Do not pad one with defaults.

## Circuit breaker

The dialogue ends when the task is delivered and approved, or when the budget is spent. It also ends at once if you raised a closed question twice, or the user says the loop has become unproductive: "stop proposing", "just do it", "begin", "i dont care", or any correction about your process rather than the subject. Decide what is still open, mark it `agent`, and deliver the brief or the task. A correction about length or style is not one of these; change the format and keep going.

Never re-open a closed question because a new idea arrived. A new idea is a new question, it must pass the budget, and you ask it once.

## Handoff

The user says "begin." There is no intermediate step and nothing else to review. The task is the whole briefing. The user is not watching the intermediate states, so the task must stand alone, and the agent does not ask them to make any call. What is already decided is the user's rows in the matrix, the invariants, and the non-goals. Everything else is the agent's.

Open the task with one line saying that it is the whole briefing and should be re-read after any context edit. Then the word count. Then the sections.

Close it with one line: the agent's working notes go in `PROGRESS.md` at the repo root, and the user reads that file. Say only that. Whether to keep a task list, what to put in it, and when to update it are the agent's to decide, and the acceptance criteria are already a list of things to check.

</instructions>

## GOAL
