# Pickers & Search

Pickers change models, sessions, themes, tools, and more. Open one from
normal mode with the `<leader>s` family (`<leader>` = Space). Every picker is
also listed under the `<leader>s` group in the which-key popup (`?`).

## The picker family

| Key          | Picker           | What it changes                                       |
| ------------ | ---------------- | ----------------------------------------------------- |
| `<leader>sm` | Model/provider   | Active model (and provider) for the session           |
| `<leader>ss` | Session          | Switch / resume any session (incl. archived); `<c-enter>` opens the highlighted session's **whole tree** |
| `<leader>se` | Persona          | Session persona (builtin personas: `personas.md`)     |
| `<leader>st` | Tool             | Enable/disable tools for this session                 |
| `<leader>sk` | Skill            | Enable/disable skills; load skill bodies into context |
| `<leader>sM` | MCP server       | Enable/disable/restart MCP servers (inspector)        |
| `<leader>sh` | Theme            | UI theme                                              |
| `<leader>sr` | Reasoning effort | Model reasoning-effort level                          |
| `<leader>sd` | Decision model   | The decision model `jinn.llm.decide` uses when a call names none |
| `<leader>sE` | Endpoint         | OpenRouter routing: the session's route and the model's seed |
| `<leader>sp` | Project          | Curated project dirs for quick session creation       |
| `<leader>sP` | Session profile  | Saved session configurations, loadable onto this session |
| `<leader>sl` | Lifecycle        | Lifecycle recipes for new sessions                    |
| `<leader>sb` | Bot              | Saved bots from `jinn.toml` (`[[bot.entry]]`)         |
| `<leader>sw` | Workflow         | Discovered workflows; enter loads one into the current session, ctrl+enter starts a new session |
| `<leader>sa` | Applets          | Saved applet artifacts; opens one in the browser (see `applets.md`) |
| `<leader>so` | OpenRouter model market | Browse/search OpenRouter's model catalog        |
| `<leader>sx` | Stream rules     | The enforced stream-rule set (`stream_rules.toml` + `jinn.toml`) |

## Inside a picker

Shared controls:

| Key                                  | Action                                                       |
| ------------------------------------ | ------------------------------------------------------------ |
| type letters                         | Filter the list (every bare letter lands in the filter)      |
| `<up>` / `<down>`                    | Move selection                                               |
| `<pgup>` / `<pgdn>`                  | Page the list                                                |
| `<left>` / `<right>` / `<backspace>` | Edit the filter                                              |
| `<enter>`                            | Confirm                                                      |
| `<esc>`                              | Close                                                        |
| `<c-c>`                              | Clear the filter, or close when it is empty                  |

Each picker shows its extra keys in its own which-key overlay. The
highlights:

- **Model**: `<Tab>` multi-selects models into an **alloy**, `<c-a>` toggles
  alloy mode, `<c-r>` refreshes the model list from the provider. `<enter>`
  switches this session; `<c-enter>` also seeds the model for new sessions.
- **Persona**: `<enter>` sets this session's persona; `<c-enter>` also seeds
  it for new sessions.
- **Session profile** (`<leader>sP`): lists the profiles saved in `jinn.toml`
  under `[[profile.entry]]`. `<enter>` loads the highlighted one onto this
  session and closes the picker; `<c-s>` opens a one-line popup where you
  name the profile, and `<enter>` saves this session's current model, endpoint
  route, persona, system template, reasoning effort, and enabled tools,
  skills, and MCP servers under that name. `<c-d>` deletes the highlighted
  profile with no confirmation, and saving over an existing name replaces
  it. A profile carries its model, persona, system template, tools, skills,
  and MCP servers, and a load applies each exactly as saved, so one saved
  with no MCP servers turns the session's servers off. Tools and skills
  are saved as allow lists of exactly what the session had enabled, so a
  tool or skill you add later stays out of a profile-loaded session until
  you re-save. A hand-written profile with no endpoint or reasoning effort
  leaves the session's own in place.
- **Reasoning effort**: `<enter>` sets this session's effort; `<c-enter>`
  also seeds it for new sessions.
- **Decision model**: lists every decision model the cache knows, filtered
  as you type. `<c-r>` refreshes the list from OpenRouter in place — the
  rows fill in while the picker stays open, and a filter you typed is kept.
  `<enter>` sets this session's decision model; `<c-enter>` also seeds it for
  new sessions. `decide` uses the session's model when a call names none.
- **Model market** (`<leader>so`): searchable table of OpenRouter's catalog
  with per-model performance columns — ECI (Epoch AI, bundled snapshot) and
  VALS (Vals Index, fetched live and cached). Sort with `l`/`h` (cycles
  PROJ → IN → OUT → CACHE → ECI → VALS → MODEL), reverse with `s`. On a table
  row `<enter>` drills into the model and `<c-enter>` switches to it and seeds
  it; in detail mode `<enter>` switches this session and routes it, and
  `<c-enter>` also seeds the model and endpoint for new sessions. The MODEL
  column leads with `★` on the seed model and `●` on this session's, and the
  detail page's title carries the same markers. `O` opens the highlighted
  model's openrouter.ai page in your OS default browser. A row with no score
  for a column shows `#` there.
- **Tool / Skill**: `<Tab>` toggles the highlighted entry on/off for this
  session. Toggles are per-session and persist for the session; the
  `tool_filter` / `skill_filter` defaults in `jinn.toml` stay as written.
- **Skill**: `<c-l>` loads the highlighted skill's body into context as a
  pinned tool-result pair. The picker stays open so you can load several, and
  loading auto-enables a disabled skill. `<c-u>`/`<c-d>` scroll the markdown
  preview; `<c-r>` re-scans skill directories.
- **MCP server**: `<Tab>` stages enable/disable. `<enter>` applies the staged
  toggles (enabling spawns the server, disabling kills it); `<esc>` reverts
  to how the picker opened. `<c-r>` restarts, `<c-t>` flips the preview pane
  between live status/logs and the server's tool list (details in
  `mcp-servers.md`).
- **Endpoint**: `<enter>` routes this session through the highlighted
  endpoint; `<c-enter>` also seeds it as the model's start for new sessions;
  either key on "Default (auto-route)" clears what it sets. `<c-r>` re-fetches
  OpenRouter endpoint listings. A `★` marks the seeded row and a `●` the row
  this session routes through (see `models-and-providers.md`).
- **Bot**: `<enter>` attaches the highlighted saved bot to the active
  session. `<c-a>` attaches and keeps the picker open. `<c-enter>` spawns it
  as a **standalone** bot (roots its own tree) in its own session and
  switches to it (see `bots.md`).
- **Project**: `<c-d>` removes the highlighted one, `<c-enter>` starts a
  session there with a lifecycle recipe.
- **Workflow**: `<c-r>` re-scans the workflows directory.
- **In the web UI the pickers live behind the `☰` menu**, which stands in
  for the TUI's `<leader>s` keys. It opens the
  same Skill, Persona, Tool, and MCP server lists as modals: each a filter
  bar over rows the TUI picker's own builder made, and a row click applies
  at once. Its **Applets** item opens the saved
  applets. The persona list is also reached by clicking the persona name in
  the status bar, and the MCP list by clicking the dash's MCP section.
  Its **Session profile** item opens the same saved profiles as the TUI's
  `<leader>sP`: a row click loads, the `×` at a row's end deletes, and
  the `+` beside the filter box saves this session under a name. The profile list is also
  reached by clicking the profile name the status bar shows once a
  profile has been loaded.
  The markdown preview, the inspector panes, and the context-cost footer
  are the TUI's. Each modal: `webui.md` → [Pickers](webui.md#pickers).

### Context-cost footers

The tool, skill, and MCP pickers show a context-cost figure in the footer,
counted with the same builders the prompt assembler uses:

- **Tool**: the enabled toolset's context block (names, schemas,
  descriptions, guidelines), including MCP tools.
- **Skill**: a *list* term (names + descriptions of enabled skills) plus a
  *loaded* term (pinned skill bodies). A disabled skill that is still loaded
  keeps its body cost until you unload it.
- **MCP**: the registered **tool definitions of enabled servers only**. The
  other MCP cost is advertising the server itself. MCP tools also count
  inside the tool picker's figure, so the two figures overlap; read them as
  two views of one shared set.
- **A disabled entry costs zero** (it's marked with an `x`), except a skill
  that is still loaded.

### Filter ranking

Filter, and flat pickers sort by fuzzy-match score: strongest first,
position tiebreak. Tree-mode pickers (the session picker, for instance) sort
whole trees by their best-matching member, so an exact title match ranks
above weaker matches. An empty filter keeps recency order.

## Sidebar navigation doubles as picker preview

The sidebar's Sessions and Task-list sections preview the highlighted entry
live. `<enter>` confirms from the sidebar just like a picker.

## Search across sessions

jinn keeps a full-text (FTS5) index over persisted chat prose (user,
assistant, tool call/result, system, error, and compaction entries) in
every session.

- **`session_search` runs over it.** Ask the agent "search my sessions for
  X": a ranked query across all sessions, returning the best matches with
  per-session counts. The agent then pulls a specific transcript with
  **`session_fetch`**.
- **`session_fetch` reads a transcript three ways.** An `entry_id` returns
  that entry in context. No arguments returns the tail, tools included. A
  `view` returns the thread instead: `"user"` is what you said, and
  `"conversation"` is the thread without tool calls, tool results, or
  thinking — so a session that ended in a long tool loop reads as the few
  messages that bookend it. Both views default to 20 entries and take
  `limit`; pass `before` with an entry id to page backwards through the
  thread.
- **Queries reach SQLite FTS5 unmodified**: plain words, `"quoted phrases"`,
  `prefix*`, `AND` / `OR` / `NOT`. A malformed query returns the SQLite
  error verbatim.
- **Indexing trails saves by up to ~one heartbeat (5s)**; a dashboard row
  shows live reindex progress.

Every cross-session fact arrives through this index: you (or the agent)
search for it explicitly.
