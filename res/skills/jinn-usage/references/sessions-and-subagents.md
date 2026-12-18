# Sessions & Subagents

jinn runs many concurrent sessions in one process. They form a **tree**:
forks and subagents are linked to the session that created them, and the
sidebar shows children nested under their parent (subagents get a dedicated
symbol; forks get the fork origin even when forked from a subagent).

## Creating sessions

| Key            | Action                                                                              |
| -------------- | ----------------------------------------------------------------------------------- |
| `n`            | New session (immediately active), started in the directory jinn was launched from   |
| `/new`         | Same as `n`, typed in the chat input                                                |
| `<leader>sp`   | Project picker: create a session in a curated project directory                     |
| `<leader>sl`   | Session lifecycle recipe picker                                                     |

One more slash command works the same way in the input box: `/export`
(write the session to a self-contained file — `.html` or `.md`). The HTML
reads my turn, your turn: each turn's reasoning and tool calls fold into one
`Tool loop · N steps` disclosure you click open, with the reply and the
Sources list left visible. Tool states read by glyph as well as colour, the
`You` and `Assistant` labels are coloured chips. Switches at the top of the
page pick `system`, `light`, or `dark`, and `greyscale` removes colour
entirely; none of them use script. Footnotes render as numbered
notes, and a source or link is clickable when its address is `http`,
`https`, or `ftp`. The Markdown export keeps every entry as its own section.
The web composer sends `/export` to the model as
text; to export from the web UI, ask the agent to run `jinn remote export
--session <id>` in bash, or call `jinn.session.export` from a script
(`remote.md` and `lua.md`). Both reach any session by id, archived ones
included. Context summarization is handoff compaction's job — see `context-management.md`.

**On the web UI**, sessions live in the sidebar's **Sessions | Library**
lists and its **Archive** button; the `☰` menu's **New session** item
creates one, a row's `⋮` adds to or removes from the Library, tears down
+ archives, or archives, and clicking the title renames. A `#` button
opens the lists as a drawer on a phone. Every page follows the instance's
active session. Each of these: `webui.md` → [What it
does](webui.md#what-it-does).

A **lifecycle recipe** is a named pair of setup/teardown commands configured
in `jinn.toml` (`[[session_lifecycle.script]]`, e.g. open a fossil branch
checkout or a git worktree). A command may be a shell string or a builtin
(`{ builtin = "…" }`). The setup command may print a path on its last
line; jinn switches the new session's cwd there. Lifecycle choices can
also take positional arguments (jinn prompts for them).

## Navigating sessions

| Key                          | Action                                                                      |
| ---------------------------- | --------------------------------------------------------------------------- |
| `<c-l>` → Persona section    | Focus the sidebar (`<M-s>` jumps straight to the Sessions section)          |
| `j` / `k` / `J` / `K`        | Move within / between sidebar sections                                      |
| `<enter>`                    | Switch to the selected session (live preview while browsing)                |
| `i`                          | Switch to the session and enter input mode                                  |
| `<leader>ss`                 | Session browser popup (filter by name; shows date + project + tree)         |

Sessions remember their own model, persona, cwd, enabled tools/skills, and
context state. Switching is instant; work continues in the background.

## Renaming, archiving, tearing down

Within the sidebar Sessions section:

| Key   | Action                                                                                 |
| ----- | -------------------------------------------------------------------------------------- |
| `r`   | Rename the session (type, `<enter>` confirm, `<esc>` cancel)                           |
| `a`   | Archive the session (removed from the sidebar, kept on disk; press again to confirm)   |
| `A`   | Archive the session **and its entire subtree** (press again to confirm)                |
| `x`   | Close the selected session (press again to confirm)                                    |
| `t`   | **Tear down**: run the session's `teardown_command` (the session stays open)           |
| `X`   | Tear down the session **and its whole subtree**; press again to confirm                |

Notes:

- Archiving the last active session creates a fresh one; archiving a fresh,
  unused session simply removes it.
- `X` runs the **root session's** teardown command, then archives the
  whole closure; only the busy check is tree-wide. Descendants are
  archived as-is; their own teardown commands are skipped.
- Archived sessions come back through the session browser (`<leader>ss`).
- A replacement session created by archiving inherits the archived
  session's model and reasoning effort, tool/skill toggles, and
  auto-enabled MCP servers.

## Resuming a session (`c`) and lifecycle setup (`s`)

| Key   | Action                                                                                                              |
| ----- | ------------------------------------------------------------------------------------------------------------------- |
| `c`   | Resume the session under the cursor: re-send its context to the provider (existing history only, focus unchanged)   |
| `s`   | Run the session's lifecycle setup command (first run only)                                                          |

`c` re-sends the session's existing history to the provider. A UI-only
"↻ session resumed" marker entry is added; focus stays where it is, and
the provider receives the existing history alone. Use it after a
rate-limit or an errored turn, or to resume a session rehydrated from
disk (in-memory sessions only). `s` runs the setup half of the session's
lifecycle recipe (`[[session_lifecycle.script]]`), leaving the model turn
alone; once setup has run, further presses are inert.

## Changing a session's cwd

| Key            | Action                                                                        |
| -------------- | ----------------------------------------------------------------------------- |
| `<M-c>`        | Change cwd, browsing from the session's current directory                     |
| `<M-d>`        | Change cwd, browsing from `$HOME`                                             |
| `<leader>cd`   | Type a path directly (ghosts a fuzzy match as you type; `<tab>` accepts it)   |

## Forking

Forks copy history **up to a chosen entry** into a new sibling session, to
branch a conversation at that point.

1. In normal mode, select the entry to fork from (`j`/`k` or jumps).
2. Press `f`: new session with history up to and including that entry,
   linked as a sibling in the tree.
3. `F` creates a **new session whose history is just that entry**; it
   works on user and assistant entries.

On the web UI, the same fork is the entry's `⋮` → **Fork**: the page moves
onto the new session and lists it as the source's child. (`F`'s
new-session-from-entry stays in the TUI.)

Forks always get fork origin; a fork of a subagent always has the
`spawn_subagent` tool enabled.

## Subagents (the `spawn_subagent` tool)

Ask the agent to "spawn a subagent for X"; it calls the `spawn_subagent`
tool, which creates a **regular session** linked as a child:

- **Fresh history.** It inherits your model, cwd, tools, skills, and MCP
  servers, and your endpoint route when it runs your model. It starts with
  an **empty task list** of its own: put the whole assignment in the prompt.
- **Give it the context it needs.** The parent's history stays in the
  parent; everything the child knows arrives in its prompt.
- **The parent blocks.** The `spawn_subagent` tool call waits until the
  child finishes and forwards the child's final message as the tool
  result.
- **You can steer it mid-run.** Switch to the child session in the
  sidebar (it's marked with the subagent symbol) and send messages:
  with the input in **Steer** mode (the default, `<M-q>` toggles) the
  message reaches the child between tool calls, your live channel to a
  running subagent. The child's turn end disconnects it from the
  parent, and a message sent in queue mode arrives after the turn. See
  `chat-input-tokens.md`.
- **The call shows in your history as a purple block.** Press `<enter>`
  on it to jump into that child session (archived children are
  unarchived automatically).
- **One level deep.** The `spawn_subagent` tool starts disabled in a
  subagent's session; re-enable it via the tool picker (`<leader>st`) if
  you want nested agents.
- **Cancellations forward to the parent** as a failure result.

## Where sessions live

Sessions and history persist to SQLite under `~/.local/share/jinn`
(`sessions.db`). Full-text search across sessions is covered in
`pickers-and-search.md`.
