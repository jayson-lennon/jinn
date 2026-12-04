# Context Management

You control what enters the LLM's context window. Every chat entry (user
message, assistant reply, tool call, tool result) can be pinned, excluded,
or reset individually, and background workers prune the rest automatically.
All bindings below are normal mode unless stated.

## Select an entry

- `j` / `k` move the selection down / up the chat history.
- **Jumps land on kinds of entries**: `]u`/`[u` user messages, `]p`/`[p`
  pinned, `]c`/`[c` compaction summaries, `]s`/`[s` Sources annotations,
  `gg`/`G` top/bottom. Each `]` jumps forward and its `[` partner backward.
  Jumps clamp at the ends of history.

## Pin an entry

**A pinned entry is always in context.** Auto-prune workers and compaction
skip it. Pin durable facts: a plan, an API contract, a naming decision, a
correction you want enforced for the rest of the session.

1. Select the entry with `j`/`k` (or a `]`/`[` jump).
2. Press `p`. Pressing `p` on a pinned entry unpins it.

**A pin takes the whole tool loop.** Pinning a tool call pins its matching
result too, so the pair stays intact in context.

On the web UI, the same pin is the entry's `⋮` → **Pin** (the item reads
**Unpin** once pinned), and the same `⋮` carries the exclude/include
toggle; relative position only, with top/bottom and the default-state
reset left to the TUI's Pins sidebar (`webui.md` → [Entry
menu](webui.md#entry-menu)).

**Resetting a session's context** — the TUI's `R` — force-excludes every
non-pinned entry at once, so the next request sees the pins alone; nothing
is dispatched. It works on any session, not only a bot, and a session
running a turn is refused. On the web UI it is **Reset context** in a
session row's `⋮` or the `☰` menu (`webui.md` → [Menu](webui.md#menu)).

### Choose where the pin sits

Position matters. Entries nearer the end of context carry more weight in the
next reply, and a pin dropped mid-history can change how the model reads the
messages after it. To reposition:

1. Press `<c-l>` for the sidebar, then `J`/`K` until **Pins** is highlighted
   (or jump straight there and browse).
2. Select a pin with `j`/`k`, then:
   - `t`: **top** of context. Strongest "always in view" signal.
   - `b`: **bottom** of context. High recency weight, and it splices in
     before the trailing tool run / final turn, which keeps the loop whole.
   - `r`: **relative** position, near where the entry sits in history.
   - `m`: **cycle** through positions.
   - `u`: unpin the selected entry.
3. `<enter>` (or `<esc>`/`<c-h>`) leaves the sidebar and returns to the chat,
   restoring your history position.

**What each position buys:**
- *Top*: reads like a standing rule. Best for project-wide constraints; far
  from the current turn.
- *Bottom*: among the newest messages, spliced in ahead of the trailing
  tool run / final assistant turn, so the loop stays whole and the pin sits
  in the highest-weight material of the next reply. Best for "do X now".
- *Relative*: stays beside the history it explains. Best for comments on a
  specific block.

### Jump among pins

`]p` / `[p` snap the selection to the next / previous pinned entry, straight
from the chat view.

## Exclude an entry

- **`x` toggles an entry out of context and back in** (`ForcedExclude` ↔
  `ForcedInclude`), advancing the cursor each press. Use it on a message you
  want hidden from the model: the text stays visible in the TUI and stays
  out of context. Hold `x` and the captured state sweeps across successive
  entries (presses within 100ms), skipping pinned and collapsed entries.
- `r` resets the entry to default handling: the auto-prune workers decide
  again.
- **Excluded entries stay visible**, collapsed and dimmed by default; `h`
  toggles the collapsed blocks.
- **`x` takes the loop too**: a tool call and its result toggle as one unit,
  like pinning.

## Isolate a single exchange: `gci`

Act on only one entry (a plan, a correction): select it and press `gci`
(`g`, `c`, `i`). jinn force-includes that entry's tool loop and
force-excludes every other entry, with pins exempt. The context is the
isolated exchange plus your pins. Pressing `p` right after (`gcip`) also
pins the isolated entry. Undo per-entry with `x`/`r`, or start a new session
(`n`).

## Tune pruning and compaction

jinn prunes stale detail automatically, keeping context small and
prefix-cache friendly. Handoff compaction (summarizing the history) is
the backstop; during coding, pruning keeps usage below the trigger, so
the handoff rarely fires. The tuning lives in `jinn.toml`:

- `[context_curation.auto_prune.*]`: per-strategy rules (stale reads,
  repeated edits, old tool output, trivial assistant chatter, regex
  rules...), each with `enabled`, `min_age`, and per-strategy thresholds.
- `[context_curation.auto_prune] accumulation_threshold_tokens`: prune
  mutations batch until this token budget accumulates, protecting
  prefix-cache hits.
- `[context_curation.handoff_compaction]`: "handoff" compaction
  (opt-in via `enabled = true`). When enabled, at the next
  model-request boundary after accumulated work reaches
  `workset_trigger_tokens`, jinn asks the same session model to write
  a handoff recap of the work so far. That turn runs with tools
  withheld, and its instruction is the persona's `<compaction>` block
  (the shipped handoff prompt when the persona has none — see
  `personas.md`); the system prompt itself carries no compaction
  instructions. jinn then drops everything except pins and the recap from
  context and continues: your own past messages fold away with the rest
  of the conversation, and the recap is the sole task carrier. To the
  model it rides back in under a fixed frame — "Your context was just
  compacted and includes a summary and permanently pinned chat entries.
  Continue the session." — while the transcript shows the bare recap.
  The fire
  line is
  work-relative: it counts the assembled prompt minus its system share
  (system prompt, tools, skills), so a large system floor leaves the
  whole budget to the work. An unset `workset_trigger_tokens` keeps
  the gate shut. Right after a fold the size
  cache is invalidated, so the gate passes until the next honest size
  recalculation; a fold lands on the fresh, tiny context and waits for
  it to grow again.
  The recap turn is visible in the transcript and jumpable with `]c`/`[c`
  like any compaction summary; a handoff cancelled mid-turn applies
  nothing and the gate re-fires on the next request. A handoff fired
  mid-loop (while the model is working through tool calls) keeps the
  turn live: the transcript shows the recap as one round inside the
  same turn, with no idle flash between it and the continuation; a
  handoff fired at an idle boundary is its own turn, and the message
  you sent (or your queued request) dispatches right after the fold.
- **The trigger must stay above the accumulation threshold.** A
  `workset_trigger_tokens` at or below
  `accumulation_threshold_tokens` would fold the context before the
  pruners' batch ever flushes, silently disabling every auto-pruner.
  jinn refuses that configuration outright: launch aborts naming both
  values, a live edit creating the conflict is refused (the previous
  config stays active), and the pruner-accumulation popup cannot save
  such a threshold.

See `configuration.md` for how to edit these; they are re-read at next
use, so an edit applies by the next compaction.

## Related bindings

| Key | Action |
| --- | --- |
| `e` | Expand / collapse the selected tool entry |
| `a` | Toggle the audit popup for the selected entry |
| `y` | Yank the selected entry's content (a tool call yanks its arguments; a tool result yanks its full untruncated content) |
| `gcp` | Set the pruner accumulation threshold interactively |

## Audit an entry (`a`)

`a` on a selected entry opens a read-only popup showing how that entry was
produced. When its model stamps resolve, a `Model:` line names the concrete
model that generated it. If that model differs from the model the session
requested at dispatch time (OpenRouter's `auto` routing strategy is the
usual cause), an indented `via <requested>` line renders beneath it. With
unresolved stamps (unpaired or unstamped), the popup omits the model line.

## Pins in the sidebar

The **Pins** section shows one row per standalone pinned entry, one row per
completed tool **result** of a pinned loop, and one row per tool call still
missing its result. Pin a saved plan or a skill load and the loop
contributes one row; pin state still applies to the whole loop.

## System templates

The system prompt is a template, and each session names the one it renders.
The **System Template** section sits at the very top of the sidebar with one
row — the active session's template, prefixed `[EDIT]` in cyan when that
template self-edits. Press `c` there (or `<leader>sY` from anywhere) to
open the picker; `<enter>` switches the session to the highlighted
template and the choice is saved with the session, while `<c-enter>` also
makes it the template every new session starts on — `★` marks that seed
row and `●` the active session's, as in the persona picker.

jinn ships two, in `system-templates/` under your config directory, and they
are yours to edit or extend: a file you add there appears in the picker at
once (the directory is watched live), and `jinn install` never overwrites a
template you have changed. A session whose template was deleted falls back
to `behavioral`, which the sidebar shows.

A template file opens with `+++` TOML frontmatter carrying a `name` and a
`description`, exactly as a persona does: the `name` is the template's
identity (the filename is only storage) and the description is what the
picker shows under it. A file without both is skipped; a self-editing
template's row carries a cyan `self-edit` tag before its description. Two
shipped, both yours to edit:

- **`behavioral`** — the default: your `_static.md`, the persona, project
  context files, tool guidance, the skills list, the reserved-argument
  conventions, the date, and the working directory, in that order.
- **`freehand`** — only the transcript contract and, when the `skill` tool
  is enabled, the skills list. No persona, project context, other tools'
  guidance, date, or working directory.

A template is a [minijinja](https://docs.rs/minijinja) file over nine
optional sections — `static_section`, `self_edit`, `persona`,
`context_files`, `tool_guidance`, `skills`, `reserved_arguments`, `date`,
`cwd` — and nothing else. A section is either present or absent, so
`{% if persona %}{{ persona }}{% endif %}` is the whole of the control flow
a template needs; a section that is absent leaves no gap. No filters,
functions, or loops are available, and a section name that is misspelt
fails the render rather than quietly coming out empty. The blank line
between two sections belongs inside the `{% if %}` block after its section,
so it disappears with it.

**Self-editing follows the template.** There is no Freehand mode to switch
on: a session self-edits when its template contains the `self_edit`
section, and stops the moment you move it to one that does not — on the
very next request, even in the middle of a tool loop. `behavioral` does
not carry it; `freehand` does. Switching a session away from a template
that self-edits while an edit is pending restores the pre-edit history,
deletes `transcript.json`, and tells the model so in an error entry.

## Freehand mode

Freehand mode turns context management over to the model, per session. Put
a session on the `freehand` template to enter it and on `behavioral` to
leave it (see "System templates" above).

In Freehand mode jinn:

- writes the conversation — exactly the message array it is about to send,
  in the provider's own format, without the system prompt — to
  `transcript.json` in the session's working directory, before every
  request;
- adopts whatever the model did to that file with the shell during a tool
  call (shorten a result, drop a turn, splice in an image) on the very next
  request, and tells the model in an error entry when an edit was malformed
  and the previous context was kept instead — the same revert runs when the
  provider rejects the edited request, so the next dispatch carries the
  pre-edit context;
- saves the pre-edit history as a snapshot before it adopts any edit that
  changed or removed a message that already existed — an edit that only
  appended never makes one, so a session that never rewrote its history has
  no snapshots to view; and refuses an edit outright when the snapshot
  cannot be saved, telling the model so in an error entry; and
- lets you review the trail: press `gs` in normal mode to list this
  session's snapshots newest-first, and `<enter>` opens one read-only. A
  snapshot is a child session of origin `SelfEdit` — it never appears in
  the sidebar or session search, only in this picker. In the sidebar, a
  session that has snapshots carries a cyan `☐` before its title;
- writes a one-line status footer — turn, context size, minutes elapsed —
  inside the last tool result of every follow-up request, in a `<harness>`
  block after the command's output, in place of the pruning and compaction
  it otherwise runs (which you disable yourself; see "Tune pruning and
  compaction" above); and on the first request after an edit lands, one
  line above the footer says so: `you changed transcript.json: 9 entries →
  6; your current tool call follows this note.` It appears once and is
  never saved in the session, and a malformed or refused edit gets the same
  voice — `you changed transcript.json but it could not be loaded: <reason>;
  the previous context was kept.`;
- sends a system prompt that is only the shipped description of this loop
  plus the `skill` tool's guidance (the list of skills you enabled) and the
  tool schemas — no persona, project context files, other tools' guidance,
  date, or working directory — and runs `bash` as a login shell so the model
  finds your profile's `PATH`.

Everything else about the session is untouched: skills, MCP servers, stream
rules, and the tool filter stay exactly as you set them. Freehand mode
covers the OpenAI-compatible backends; on Anthropic or Google the flag is
saved but no transcript is written.

