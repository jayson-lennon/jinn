# The Record Preamble

`.agents/RECORD.md` is a short list of facts about how the application works
now. A project that has no such file yet is bootstrapped with the text below.

Copy the block between the BEGIN and END markers — markers included — into
the top of `.agents/RECORD.md`, then append the approved entries beneath it as
markdown list lines. The preamble is never rewritten, abbreviated, or
extended; only the tagged entries under it are authored.

A plan, task, or contract that lists record entries needs this text only when
the file is missing. Once `.agents/RECORD.md` exists, propose entries in that
file's existing form and leave the preamble alone.

<!-- RECORD-PREAMBLE-BEGIN -->

# The Record

A short list of facts about how the application works **right now**. Each line is true of the present, never of the future.

Read this file before you propose work on a task.

- **A contradiction stops the work.** If the task would change, break, or replace something a line here says, raise it as a question before you go on. Do not work around it.
- **A new fact goes in the plan.** If the task establishes a new fact about the application, propose the exact line in your plan or contract, under "Record Updates", for the human to approve.
- **Any other edit needs a yes.** To add or change a line outside an approved plan or contract, show the change to a human first and get their approval.

**An approved plan's record edits are already approved.** A human who approves a plan or contract that lists record entries has approved those entries. When the work is done, write them. Do not ask again. Asking again is not caution; it is an unmet instruction.

## Why This File Exists

**IMPORTANT**:

- It is common for a behavior to span several lines and modules. A message sent in module `Foo` may be received in module `Bar`, which then performs a side effect in `Baz`. That takes three hops to find, so it is expensive to work out. This file puts the whole behavior on **one line**, so an agent can learn how the application works without the hunt.
- If a reader can recover a fact with one grep or one file read, it does not belong here. Most things do not belong here. Keep the list short. Adding a line is a claim that the fact is not already obvious from the code.
- Deleting a line is always safe. A reader who needs it will find it. A record that grows to mirror the codebase costs every future reader and goes stale within weeks.

## What goes in the Record

Each subsection is one rule, a line that obeys it, and a line that breaks it. Apply every rule to a line before writing it.

### It describes the application as it is

An entry states how the application works _now_, as it reads right after the implementation. If renaming the thing tomorrow (a config key, a crate, a type, an actor) would make the line false, it describes today's source tree and not the application.

- ✅ `- (kernel) Each bus message is spawned separately, making a message Vec unordered, so dependent push then pin must be one message. BECAUSE: the second silently no-ops when it arrives first.`
- ❌ `- (session) Archiving the last active session will create a new one. BECAUSE: …` — "will" is plan-speak.
- ❌ `- (keybinds) Feature keybinds are route rows carrying scope and key; keymap bindings are generated from registered rows at launch; dynamic intents and scope ids are data-carried, so an unregistered slice leaves no key. BECAUSE: …` — rename `RouteRow` and every clause is false.

### One grep does not recover it

If one grep or one file read gets the fact, it does not belong here. An entry earns its line when the behavior takes three hops to find: sent in one module, received in a second, side effect in a third.

- ✅ `- (tools) The bash tool exports the calling session's id as `JINN_SESSION_ID` to the subprocess, and Luau `http` stamps `X-Jinn-Session` per request. BECAUSE: Scripts cannot learn their session, and an automatic header removes a flag the agent would forget.`
- ❌ `- (remote) `POST /run` returns 400 for unknown model `endpoint`, naming the tag and known model endpoints. BECAUSE: …` — `grep endpoint` in the remote slice finds it in one read.
- ❌ `- (dictation) The volume meter owns the minimap column from the streaming-indicator row to the terminal bottom: idle it paints dotted cells in the inactive border color with a constant hotkey-accent… BECAUSE: …` — the paint loop in prose; one read of the widget.

### One line, one fact — **THE FACT IS AT MOST 20 WORDS AND THE BECAUSE IS AT MOST 20 WORDS**

A word is a whitespace-separated token. A line that needs "and", "while", or "which" to carry a second fact is two entries: write both. A fact that does not fit in 20 words is more than one fact.

- ✅ `- (remote) A `POST /run` request requires `prompt` and `model` and inherits nothing else. BECAUSE: a caller-built provider call omits unrequested instance defaults, session settings, and harness chrome.`
- ❌ `- (session) Archiving the last active session creates a new one; archiving an empty session removes and archives it; archiving the active session makes the row the sidebar cursor lands on the active session. BECAUSE: …` — three rules in one line.

### No packing tricks

A semicolon, an em dash, a parenthetical, or a comma-separated list inside a fact is a second fact in disguise. Each becomes its own line.

- ✅ `- (compaction) The system prompt carries no compaction instructions. BECAUSE: The fold-kept message's persona `<compaction>` block carries per-fold, persona-neutral guidance as the only recap source.`
- ❌ `- (context) jinn has no memory subsystem by decision: durable cross-session facts are carried by AGENTS.md/CLAUDE.md files, personas, and skills; cross-session recall is via `session_search` and `session_fetch`. BECAUSE: …` — a list and a semicolon carrying four facts.

### One tag

Each line begins with exactly one lowercase subsystem tag, and the tag is the line's scope: it names what the fact applies to. A line that seems to need two tags is two lines.

- ✅ `- (session) The provider actor writes a session's endpoint route after each model switch gesture publishes. BECAUSE: the switch is asynchronous, so a synchronous write lands on the previous model.`
- ❌ `- (session)(pickers) Setting an endpoint route is TUI-only; the picker's confirm publishes the switch the provider actor then writes after. BECAUSE: …`

### Every line carries its why

The entry is `<fact>. BECAUSE: <why>.` The because is the reason the fact holds, from the dialogue that settled it. It is never history and never a restatement of the fact. A line written before this rule has no because and keeps none; never invent one for it.

- ✅ `- (remote) The remote slice's `/send` is strictly delivery into a live session and refuses bot targets. BECAUSE: `/send` must not bypass tell_session's bot composition.`
- ❌ `… BECAUSE: we originally used `/send` for bots and it caused composition bugs.` — history.
- ❌ `- (webui2) Only the TUI sets a session's endpoint route, while the web pins the model's default.` — a line written today with no because.

The four shapes an entry usually takes: `[Scope] currently [does X / is Y]` · `[Scope] persists [what] to [where]` · `[Input/event] is handled by [actor/subsystem], which [action]` · `[Scope] is bounded by [constraint]`.

## Absence

A missing record, or an area with no line, means the list has nothing there yet. Absence is not a constraint. It is an open question, and a task that fills the gap may establish the first line for that area. Propose it for human approval as part of the plan or contract.

## Editing

Entries are added or amended **only with human approval**, and a plan or contract that a human approved, and that lists them, is that approval. Write them when the work is done.

---

<!-- RECORD-PREAMBLE-END -->
