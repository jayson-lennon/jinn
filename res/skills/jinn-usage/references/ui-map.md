# UI Map: what is on screen

Identifies every surface jinn draws, in the terminal and in the browser
web UI. When the user asks "what is the thing on the right / at the
bottom / above the input", find it here by position or appearance, then
follow the cross-link for how it behaves. When the ask leaves the
surface open, check both layouts.

This file is **defaults** for the *layout*; the keys shown are the default
bindings and may be rebound. The which-key popup (`?` in normal-like scopes,
`<f1>` in input mode) shows the bindings live in the current scope, and the
live screen is the truth if this file and your build disagree. The
web UI (a browser page at the root of its own port) has a few keybinds, all in its composer and overlays
(see [Web UI layout](#web-ui-layout)).

## Layout

Chat layout, top to bottom: main column (left), then the minimap column,
the border column, and the full-height sidebar:

```text
┌──────────────────────────────┬─┬─┬──────────────┐
│ Tab bar (1 row)              │m│││              │
├──────────────────────────────┤i│││              │
│                              │n│││              │
│  Chat log                    │i│b│   Sidebar    │
│  (scrolling conversation)    │m│o│  (full       │
│                              │a│r│   height)    │
│                              │p│d│              │
│                              │ │e│              │
├──────────────────────────────┤ │r│              │
│ Streaming indicator (1 row)  │ │ │              │
├──────────────────────────────┤M│ │              │
│ Input box (dynamic height)   │e│ │              │
├──────────────────────────────┤t│ │              │
│ Status bar (2 rows)          │e│ │              │
└──────────────────────────────┴─┴─┴──────────────┘
   main column                    │ border
                    minimap ──────┘
```

The minimap column and the dictation meter strip share the same column: the
minimap runs the height of the chat log, and the meter strip occupies the
same column from the streaming-indicator row down to the terminal bottom
(displayed only while recording; idle it paints dotted cells; see
`dictation.md`).

A dashboard tab replaces the whole main column (below); full-width tabs take
the entire window, edge to edge.

## Tab bar (top strip)

The 1-row strip at the very top. One label per registered tab slice plus the
always-present **Chat** tab (first). Tab `<Tab>` cycles between them; the
active tab highlights.

- **Chat**: the conversation layout described above.
- **Dashboard**: one row per actor with a per-row lifecycle status note
  (e.g. the canvas server's URL, the session pruner's progress, the
  dictation model's phase). Navigate rows with `j`/`k`, jump with `g`/`G`.
  Rows publish their own status; several references mention "the dashboard
  row" as where a subsystem's live state shows (dictation, canvas, session
  pruning).

The label is derived from the slice's scope id (e.g. `dashboard` →
"Dashboard"), so new tab slices appear here automatically.

## Main column

### Chat log
The scrolling conversation history, center of the content area. Selection,
pinning, exclusion, and the audit popup all operate here (see
`context-management.md` for the keys). The audit popup overlays this area;
see Popups below.

Two startup notices can open the log, each a transient entry that never
reaches the model: **No API keys found** when no key resolved from `.env`,
and **Some providers were not loaded** when a `providers.toml` block names a
backend jinn does not have — it lists each skipped block with its backend
and the fields that make a block load (`models-and-providers.md`).

### Streaming indicator
The 1-row line between the chat log and the input box. Three breathing
dots plus "Working..." while the active session is sending/streaming/compacting; idle
rows are blank. Shows a queued-message count when messages are waiting.
The right edge names the session kind (subagent / bot / automated) in its
own color at all times, busy or idle alike — `[automated]` in yellow marks
a session a Lua script's `POST /run` created.

### Input box
The message composer, above the status bar. Height grows with the message
(grows to a cap, ~half the terminal) and collapses to one row. Typing here
is input mode; `#`/`@`/`/` open the autocomplete popup (see
`chat-input-tokens.md`). The autocomplete popup hangs off this box.

While a `user_prompt_submit` hook decides on a sent message (`hooks.md`),
the box shows that message dimmed, the border's badge reads
`[HOOK] hook running`, and keystrokes do nothing until the hook replies
or `<esc>` cancels.

### Status bar
The bottom 2 rows of the main column.

- **Line 1**: the session's working directory (shortened).
- **Line 2**: token stats (context used / budget), turn count, working time,
  and the model: `({provider})/{model} <ti>`, or "no model selected". The
  angle-bracketed glyphs are the model's input modalities, one per
  modality, always in this order: `t` text, `i` image, `v` video, `a`
  audio. Every model shows `t`; `<t>` alone is a text-only model, and an
  image attachment to one is refused before it is sent (see
  `chat-input-tokens.md`). The right side swaps to a transient hint when
  one is showing (e.g. "yanked 42 terminal lines to the clipboard"); during
  a hint the model name yields its spot and returns after.

## Minimap column
The 1-column strip between the chat log and the border: a token-density map
of the chat log (lighter = fewer tokens, a `>` arrow pointing at the current
selection). Tuned by `[ui.minimap] max_tokens` in `jinn.toml` (see
`configuration.md`). The dictation meter replaces this column's lower part
while recording.

## Border column
The 1-column vertical line between the main column and the sidebar. Its
color follows focus: the focused surface's accent, dimmed when focus is
elsewhere.

## Sidebar (right column, full height)

Sections render top-down in this order; empty sections are skipped, so the
visible stack is always the full set of populated ones. `<c-l>` focuses the
sidebar, `<M-s>` jumps straight to Sessions, `<c-h>`/`<esc>` leaves.
`<c-w>` enters resize mode (`h`/`l`).

| Section           | Shows                                                                                | See                           |
| --- | --- | --- |
| System Template   | The active session's system template, `[EDIT]`-prefixed in cyan when it self-edits   | `system-templates.md`         |
| Persona           | The session's active persona                                                         | `personas.md`                 |
| Bots              | Child bot sessions and their latest reports                                          | `bots.md`                     |
| Pins              | Pinned context entries                                                               | `context-management.md`       |
| Task list         | The session's phases/tasks, with a preview pane                                      | `sessions-and-subagents.md`   |
| MCP servers       | Per-session enabled MCP servers + live status (read-only here)                       | `mcp-servers.md`              |
| Library           | Sessions moved out of the main tree with `L`                                         | `sessions-and-subagents.md`   |
| Sessions          | Open sessions (the main list)                                                        | `sessions-and-subagents.md`   |

Sidebar overlays: the rename-session input, close/archive confirmation
prompts (anchored to the sessions cursor row), and popups that hang off the
sidebar but may reach left across the chat column (e.g. the bots properties
popup, `P` in the Bots section; see `bots.md`). The wide-reaching popups
paint on a top layer (the code's "floating surfaces" region), so they draw
over everything on screen.

## Popups and overlays

| Surface               | Opens with                                       | What it is                                                                                                     | See                       |
| --- | --- | --- | --- |
| Which-key popup       | `?` (normal-like scopes) / `<f1>` (input mode)   | Bindings for the current scope, bottom-right                                                                   | `keybindings.md`          |
| Audit popup           | `a` on a selected entry                          | Per-entry context state (included/excluded, tokens) over the chat log                                          | `context-management.md`   |
| Autocomplete popup    | typing `#`, `@`, or `/` in input                 | Prompt/attachment/command completions anchored to the input box                                                | `chat-input-tokens.md`    |
| Terminal overlay      | `<M-t>`                                          | The interactive PTY overlay; `<c-g>` control mode                                                              | `terminal-overlay.md`     |
| Dictation meter       | `<M-i>` arms/records                             | The minimap column from the streaming-indicator row down: dotted idle strip, cyan level bars while recording   | `dictation.md`            |
| CWD input             | `<M-c>` / `<M-d>`                                | Type-a-path input for changing the session working directory                                                   | `keybindings.md`          |
| Lifecycle arg input   | launching a workflow with args                   | Input overlay collecting the recipe's arguments                                                                | `extending-jinn.md`       |

Two full-screen surfaces complete the set alongside the overlays: the
**dashboard tab** (see Tab bar) and the **task-list browser** (`s` in the
sidebar's task-list section), which replaces the main column content.

## Pickers

The `<leader>s` family opens centered filtered lists: models, sessions,
personas, session profiles, tools, skills, MCP servers, themes, reasoning
effort, decision models, endpoints, projects, lifecycles, bots, workflows,
applets, the OpenRouter model market, stream rules. One popup each; keys and the full table live in
`pickers-and-search.md`. Picker footers show a context-cost figure where it
applies.

Every picker's rows — model, persona, reasoning effort, decision model,
endpoint, and the model market — lead with the same two markers: a `★` on
the seed (what new sessions start from) and a `●` on the value the active
session uses. A row can carry both. Each picker's status line names each:
`Seed:` and `Session:`. In the model market the markers lead the MODEL
column and sit in the detail page's title beside the model's name; in detail
mode the ENDPOINT column marks the seeded endpoint and the session's route.

## Web UI layout

The browser page the instance serves beside the TUI (what it is and how
to open it: `webui.md`). Below 768px the
sidebar is an off-canvas drawer behind a `#` button left of the `☰`
(the menu's **Sessions** item opens it too); at wider widths it is the
fixed column drawn here, and the `#` button goes away.

```text
┌──────────────┬──────────────────────────────────────────────┐
│Sessions│Libra│ ☰ Session title        [provider/model]      │ ← title bar
│ ▎Session A   ├──────────────────────────────────────────────┤
│  Session B ● │ coding-assistant · review   12.3k/???        │ ← status bar
│        ⋮     ├──────────────────────────────────────────────┤
│              │  Transcript                                  │
│        ⋮     │  (scrolling conversation)              [⇱]   │ ← jump to start (top-right, when off the top)
│              │  a user message with an attached image:      │
│  Archive   [+]│    you  look at this                         │
│              │    [img]                                     │
│              │                                        [⇲]   │ ← jump to end (bottom-right, when off the end)
│              ├──────────────────────────────────────────────┤
│              │ [chip: dot.png ✕]                            │ ← chips
│              │ ┌ task - Turn a goal into a task an agent ──┐│
│              │ └ gap-analysis - Check for gaps versus ────┘│ ← `#` prompt popup (above the composer, while the caret is in a `#` token)
│              │ [Message jinn…      ] [+]        [Send]      │ ← composer
│              │ [Message jinn…      ] [+]     [Q] [Cancel]   │
└──────────────┴──────────────────────────────────────────────┘
  sidebar                   main
```

| Element                                                                  | What it is                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                     | See          |
| --- | --- | --- |
| `Sessions` / `Library`                                                   | The sidebar's two-segment control. Chooses which list it shows: the loaded sessions outside the library, or the library members. Exactly one shows at a time.                                                                                                                                                                                                                                                                                                                                                                                                                  | `webui.md`   |
| `⋮` on a session row                                                     | The row's menu. **add to library** / **remove from library** moves the session to the other list; **teardown + archive** runs the session's teardown lifecycle and then archives it (the terminal's `x`); **teardown + archive tree** and **archive tree** act on the whole subtree — the terminal's `X` and `A` — behind a first tap that turns the item into a confirm line naming how many sessions it will take; **archive** archives that session and skips the teardown; **Reset context** force-excludes every non-pinned entry of that session (the terminal's `R`).   | `webui.md`   |
| `Archive`                                                                | Opens a picker over every stored session, loaded or archived, with a title filter.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                             | `webui.md`   |
| `+` (beside `Archive`)                                                   | A square button filled in the accent colour that opens the New session modal — the same one the menu's **New session** item opens. Shown at every time, with or without an active session; on a phone, tapping it closes the drawer.                                                                                                                                                                                                                                                                                                                                           | `webui.md`   |
| A highlighted session row                                                | The active session — the same one the TUI shows.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                               | `webui.md`   |
| **Loading session…** card                                                | A full-page overlay with three breathing dots, raised the instant a session row or an Archive row is picked and cleared when that session arrives. Covers everything; `Esc` does nothing on it.                                                                                                                                                                                                                                                                                                                                                                                | `webui.md`   |
| A gold session row                                                       | That session finished a turn while the page viewed another one. Viewing it clears the mark.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                    | `webui.md`   |
| A gold Sessions / Library tab                                            | Its list holds an unread session, so the mark is never behind the other list.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                  | `webui.md`   |
| `●` after a session title                                                | That session's turn is running.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                | `webui.md`   |
| The session title                                                        | Click to rename in place: `Enter` commits, `Esc` cancels.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                      | `webui.md`   |
| `[provider/model]`                                                       | The model chip. Opens a two-row chooser: **OpenRouter Model Market** (the catalog's prices and scores as a phone-first table) or **Provider Model Picker** (whose **Refresh models** button asks the registry to rediscover).                                                                                                                                                                                                                                                                                                                                                  | `webui.md`   |
| The persona name / `· review` / `12.3k/???`                              | The status bar, under the title bar. Left: the session's persona — click it to open the persona picker — and, right of a `·`, the profile the session was last loaded from, shown only once one has — click it to open the profile picker. Right: the context usage figure, the same one the TUI status bar shows (`used%/max` or `used/???` when the model's window is unknown) — click it to open the session dash.                                                                                                                                                          | `webui.md`   |
| The card under `12.3k/???`                                               | The **session dash**: the session's statistics (model, context, tokens, cost, turns, working time, cache, directory), its enabled MCP servers, its task list, and its pinned entries — every figure the TUI's own. Click the MCP section to open the picker; click a pin to jump the transcript to it. `Esc` or a click outside closes it.                                                                                                                                                                                                                                     | `webui.md`   |
| `[chip: … ✕]`                                                            | A pending image, one per chip, above the composer. Arrives from a paste, the `+`, or an `https://` image URL already sent. `✕` removes it.                                                                                                                                                                                                                                                                                                                                                                                                                                     | `webui.md`   |
| `[img]` on a user message                                                | An image the message carried.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                  | `webui.md`   |
| `[img]` on an opened tool result                                         | A picture the result carried — a `read_image` result. Shown only while the result is opened. Click it to open the lightbox.                                                                                                                                                                                                                                                                                                                                                                                                                                                    | `webui.md`   |
| A full-screen dark overlay with one picture and a `✕` at the top right   | The **lightbox**: a tool result's picture at full size. `Esc`, a click outside the picture, or the `✕` closes it.                                                                                                                                                                                                                                                                                                                                                                                                                                                              | `webui.md`   |
| `[⇱]` top-right of the transcript                                        | **Jump to start** — an up arrow against a bar above it. Shown only while scrolled away from the top; click to land on the first entry.                                                                                                                                                                                                                                                                                                                                                                                                                                         | `webui.md`   |
| `[⇲]` bottom-right of the transcript                                     | **Jump to end** — a down arrow against a bar below it. Shown only while scrolled away from the end; click to land on the newest entry and follow the stream again.                                                                                                                                                                                                                                                                                                                                                                                                             | `webui.md`   |
| `[✕]` top-right of the transcript                                        | The way out of **full screen transcript mode** — the only control on screen in the mode, in the jump buttons' own style. Click it or press `Esc` to bring the rest of the page back.                                                                                                                                                                                                                                                                                                                                                                                           | `webui.md`   |
| **Change directory** (from the dash)                                     | A modal for changing the session's working directory. The field is seeded with the current directory and a line beneath it is the server's red/green verdict for the typed path, asked 100 ms after the last keystroke. **Accept** is enabled only while green and current; **Cancel**, `Esc`, or an outside click dismisses.                                                                                                                                                                                                                                                  | `webui.md`   |
| `⋮` at an entry's bottom-right                                           | Every transcript entry's menu, always visible at every width. **Copy message** puts the entry's text on the clipboard, the text the TUI's `y` copies, and a toast confirms it. **Pin** pins the entry at its relative position and it shows a 📌; pinned, the item reads **Unpin**. **Exclude from context / Include in context** flips the entry's override (absent on a pinned entry). **Fork** forks the session at that entry, as the TUI's `f` does, and the page moves onto the new session. `Esc`, an outside click, or picking an item closes it.                       | `webui.md`   |
| 📌 at an entry's left edge                                                | A pinned entry — always in context, and pinned at its relative position.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                       | `webui.md`   |
| `[Message jinn…]`                                                        | The composer's draft. `Enter` inserts a newline; `Ctrl+Enter` and `Shift+Enter` send. An image with no text sends.                                                                                                                                                                                                                                                                                                                                                                                                                                                             | `webui.md`   |
| The `name - description` list above the composer                         | The `#` prompt popup, open while the caret sits in a `#` token at a word boundary. `Tab` inserts the highlighted `#name`, `↑`/`↓` move, `Esc` or leaving the token closes it, a tap picks on a phone.                                                                                                                                                                                                                                                                                                                                                                          | `webui.md`   |
| `[+]`                                                                    | Attach an image. Opens the file picker.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                        | `webui.md`   |
| `[Q]` / `[Cancel]` (while busy)                                          | Queue the message until the turn settles / stop the turn.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                      | `webui.md`   |
| `[Send]` (while idle)                                                    | Send the message.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                              | `webui.md`   |
| **Notifications** (menu)                                                 | Asks notification permission on click, and its label names the state: **Enable notifications**, **Notifications: on**, **blocked by the browser**, **unavailable on http** (a non-loopback `http://` page), **unavailable on this server**, or **install the app to enable** (iOS in a Safari tab). Once on, a turn that ends while no page is visible raises a banner naming the session; tapping it activates that session.                                                                                                                                                  | `webui.md`   |
| **Archive session** (menu)                                               | Archives the session in view. Its row leaves the rail and the page moves to another session; a session running a turn is refused with a toast.                                                                                                                                                                                                                                                                                                                                                                                                                                 | `webui.md`   |
| **teardown + archive** (menu, or a row's `⋮`)                            | Runs the session's teardown lifecycle and then archives it — the terminal's `x`; a session with nothing to tear down is archived at once. Not confirmed on either door. The row leaves the rail and the page moves as for **Archive session**; a session running a turn is refused with the same toast.                                                                                                                                                                                                                                                                        | `webui.md`   |
| **Reset context** (menu, or a row's `⋮`)                                 | Force-excludes every non-pinned entry of the session, so the next request sees the pins alone. Nothing is dispatched; a session running a turn is refused with a toast.                                                                                                                                                                                                                                                                                                                                                                                                        | `webui.md`   |
| **Applets** (menu)                                                       | A modal over the saved applets, newest first, each a new-tab link while the web UI is serving and a disabled line while it is offline; a status line names the serving origin, and a filter narrows by title.                                                                                                                                                                                                                                                                                                                                                            | `webui.md`   |
| `serving http://<host:port>` / `<server offline>`                       | The applets modal's status line: the web UI's origin the applets are served from, or that the web UI is down (rows disabled).                                                                                                                                                                                                                                                                                                                                                                                                                                                                    | `webui.md`   |
| **New session** (menu)                                                   | A modal with a Project select, a Lifecycle select, **Setup arguments** when the lifecycle declares any, and **Create session**. The new session becomes active and the page moves to it.                                                                                                                                                                                                                                                                                                                                                                                       | `webui.md`   |
| `#` (phone only)                                                         | Below 768px, at the title bar's left. Opens the sidebar as an off-canvas drawer; a scrim tap, `Esc`, or picking a row closes it. Gold with a count while sessions are unread.                                                                                                                                                                                                                                                                                                                                                                                                  | `webui.md`   |
| The skills modal                                                         | A filter bar and the session's discovered skills — a `●` / `○` mark, name, description, a `project` badge on project skills, and a `+`. A row click toggles at once; `+` loads the body into context.                                                                                                                                                                                                                                                                                                                                                                          | `webui.md`   |
| The tools modal                                                          | A filter bar and one row per tool the session's registry offers — a `✓` (enabled) / `✗` (disabled) mark, the name, the description's first sentence. A row click commits at once and the modal stays open; a mis-click is undone by clicking the row again.                                                                                                                                                                                                                                                                                                                    | `webui.md`   |
| The MCP servers modal                                                    | A filter bar and one row per `[mcp.<name>]` in `jinn.toml` — a `●` (enabled) / `○` (disabled) mark, the name, the launch summary, and a status badge: `off`, `starting`, `running`, `dead`. A row click toggles at once; the badge updates live.                                                                                                                                                                                                                                                                                                                               | `webui.md`   |
| The persona modal                                                        | A filter bar and one row per persona — a `●` on the current persona / `○` on the rest, the name, the description; the current row is highlighted. A row click switches the persona and closes the modal.                                                                                                                                                                                                                                                                                                                                                                       | `webui.md`   |
| `disconnected, reconnecting…`                                            | A full-page overlay while the connection is down.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                              | `webui.md`   |
| A toast (bottom right)                                                   | Every refusal and failure the server reports — a busy archive, a refused image, an unknown skill. Dismisses itself after a few seconds; a tap dismisses it at once.                                                                                                                                                                                                                                                                                                                                                                                                            | `webui.md`   |

## Feature → screen location (reverse lookup)

| If asked about…                                                                                                                | It lives in                                                                                                                                                                                                            |
| --- | --- |
| Model name / token count / turn count                                                                                          | Status bar, line 2                                                                                                                                                                                                     |
| Session cwd                                                                                                                    | Status bar, line 1                                                                                                                                                                                                     |
| "Working…" / queue count / session kind                                                                                        | Streaming indicator row                                                                                                                                                                                                |
| Which OpenRouter endpoint a session uses / the model's seeded endpoint                                                         | The endpoint picker (`<leader>sE`): `★` is the seed, `●` is this session's route; its status line names both (`Seed:`, `Session:`)                                                                                     |
| Which model / persona / reasoning effort / decision model is the seed, and which this session uses                             | That picker (`<leader>sm`, `se`, `sr`, `sd`): `★` is the seed, `●` is this session's value; its status line names both (`Seed:`, `Session:`). The model market (`<leader>so`) marks the same two in its MODEL column   |
| Yank / hint messages ("yanked …")                                                                                              | Status bar, line 2 right side                                                                                                                                                                                          |
| "No API keys found" / "Some providers were not loaded" at the top of the chat                                                 | Startup notices in the chat log — transient entries; the second lists the skipped `providers.toml` blocks (`models-and-providers.md`)                                                                                  |
| Token-density strip / the `>` arrow                                                                                            | Minimap column                                                                                                                                                                                                         |
| The colored vertical line                                                                                                      | Border column (focus accent)                                                                                                                                                                                           |
| Pinned entries / isolate / audit                                                                                               | Chat log (selection) + Pins sidebar section + audit popup; on the web UI, a 📌 at the entry's left edge and the entry's `⋮` → Pin                                                                                       |
| A rule interrupt / watchdog guidance (`⚡ Rule fired: <rule>`)                                                                  | Web UI transcript, the yellow-tinted collapsed block where the turn changed course; in the TUI the same entry is the yellow `⚡ Rule fired` block                                                                       |
| Task phases / task list                                                                                                        | Task-list sidebar section + task-list browser (`s`) + tab                                                                                                                                                              |
| Child bots / bot reports                                                                                                       | Bots sidebar section + properties popup (`P`)                                                                                                                                                                          |
| Archived sessions                                                                                                              | Library sidebar section                                                                                                                                                                                                |
| MCP server status                                                                                                              | MCP servers sidebar section (read-only) + MCP picker/inspector                                                                                                                                                         |
| Voice recording level                                                                                                          | Dictation meter strip (minimap column, lower part)                                                                                                                                                                     |
| Command log / inline command submit                                                                                            | Quake bar (``<M-`>``)                                                                                                                                                                                                  |
| Actor lifecycle / canvas status / prune progress                                                                               | Dashboard tab                                                                                                                                                                                                          |
| Interactive shell                                                                                                              | Terminal overlay (`<M-t>`)                                                                                                                                                                                             |
| Persona in use                                                                                                                 | Persona sidebar section                                                                                                                                                                                                |
| Every `<leader>s*` chooser                                                                                                     | Pickers (see `pickers-and-search.md`)                                                                                                                                                                                  |
| The web UI's address                                                                                                           | Dashboard tab, **webui** row                                                                                                                                                                                           |
| The web UI page's `☰` / `#` / `[provider/model]` buttons                                                                       | Web UI title bar                                                                                                                                                                                                       |
| The web UI's "OpenRouter Model Market / Provider Model Picker" chooser                                                         | Behind the model chip — [Web UI layout](#web-ui-layout)                                                                                                                                                                |
| The web UI's model market (PROJ · IN/M · OUT/M · CACH/M · ECI · VALS table, mix/⟳, detail page with endpoints and ⧉ popout)    | Behind the model chip's chooser — [Web UI layout](#web-ui-layout)                                                                                                                                                      |
| Three breathing dots on the web UI                                                                                             | Its busy mark — a session row's turn or teardown running, a page loading, older entries loading, a full output loading, the reconnect overlay                                                                          |
| The `Notifications` menu item, a **jinn** banner, or a phone that misses a banner                                              | Web UI `☰` menu → **Notifications**                                                                                                                                                                                    |
| Saving, loading, or deleting a session profile                                                                                 | TUI: the session-profile picker, `<leader>sP`. Web UI: the `☰` menu's **Session profile** item, or the profile name in the status bar                                                                                  |
| Using jinn on a phone, or away from the terminal                                                                               | The web UI page — open it at an address the device can reach, reply in its composer, install it with **Add to Home Screen**. `webui.md` → Open it                                                                      |
| The web UI page's title (click to rename)                                                                                      | Web UI title bar                                                                                                                                                                                                       |
| The web UI page's persona name                                                                                                 | Web UI status bar, under the title bar — click it for the persona picker                                                                                                                                               |
| The web UI page's profile name (`· review`)                                                                                    | Web UI status bar, right of the persona, once a profile has been loaded — click it for the profile picker                                                                                                              |
| The web UI page's context usage figure (`12.3k/???`)                                                                           | Web UI status bar, under the title bar — click it for the session dash                                                                                                                                                 |
| The web UI page's session dash (statistics, MCP servers, pins, tasks)                                                          | Web UI, the card under the status bar's context figure                                                                                                                                                                 |
| The web UI page's task list, pinned entries, or MCP server status                                                              | Web UI session dash (the TUI keeps them in its sidebar)                                                                                                                                                                |
| The web UI page's `☰` button and its menu                                                                                      | Web UI title bar and menu                                                                                                                                                                                              |
| The web UI page's **Archive** button and the session picker it opens                                                           | Web UI sidebar                                                                                                                                                                                                         |
| A blue or gold session row, a `●` running row                                                                                  | Web UI sidebar                                                                                                                                                                                                         |
| A session row's `⋮` — add to library / teardown + archive / teardown + archive tree / archive / archive tree / Reset context   | Web UI sidebar, at the row's right edge                                                                                                                                                                                |
| An entry's `⋮` — Copy message, Pin / Unpin, Exclude from context, Fork                                                         | Web UI transcript, at each entry's bottom-right                                                                                                                                                                        |
| 📌 at an entry's left edge                                                                                                      | Web UI transcript — a pinned entry                                                                                                                                                                                     |
| A web-search reply's sources (`Sources (N)`)                                                                                   | Web UI transcript, the collapsed line under the reply                                                                                                                                                                  |
| A rule interrupt (`⚡ Rule fired`)                                                                                              | Web UI transcript, the yellow-tinted collapsed block                                                                                                                                                                   |
| The **Loading session…** card, the **Navigating…** card                                                                        | Web UI full-page overlays — the first clears on its own; the second has a **Cancel** button                                                                                                                            |
| The web UI page's Send / `Q` / Cancel buttons                                                                                  | Web UI composer                                                                                                                                                                                                        |
| The `#` prompt popup                                                                                                           | Web UI, above the composer, while the caret is in a `#` token                                                                                                                                                          |
| The web UI page's skills / tools / MCP servers / persona / applets modals                                                      | Web UI pickers, each opened from the `☰` menu                                                                                                                                                                          |
| The model picker and its **Refresh models**                                                                                    | Web UI, opened from the title bar's model chip                                                                                                                                                                         |
| A toast (bottom right)                                                                                                         | Web UI — every refusal and failure the server reports                                                                                                                                                                  |
| `disconnected, reconnecting…`                                                                                                  | Web UI full-page overlay while the connection is down                                                                                                                                                                  |
| Seeding a model's endpoint on the web UI                                                                                       | The model market's detail page → an endpoint row → **Use this model**                                                                                                                                                  |
