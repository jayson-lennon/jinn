---
name: jinn-usage
description: Explain and configure jinn, the terminal agent harness, and the web UI it serves — keybindings; workflows, running and authoring; sessions and subagents; bots; MCP servers; personas; builtin prompts; models and providers; the OpenRouter model market; jinn.toml and providers.toml configuration; context management (pinning, forking, compaction, rules); pickers and search; the UI map for "what is this on screen"; the web UI's sidebar, row menu, entry menu, menu bar, composer, status bar, and session dash; canvas and applets; canvas authoring — charts, plots, diagrams, visualizations, dashboards, infographics, timelines, simulations, and animations the agent builds and serves; saving a page as an applet and exporting one as a single standalone HTML file; the interactive terminal overlay; dictation; Discord; browser automation; the embedded Luau scripting runtime (`jinn luau`); the graph and vector database (overgraph); remote access (`/send`, `POST /run`, `POST /decide`); Luau batch processing of model requests; chat input tokens; and extending jinn with new capability.
---

# jinn Usage Guide

You are explaining **jinn**, a TUI agent harness with multi-session support,
Vim-style keybinds, and fine-grained context management, to a user who is
running it right now. The same instance also serves a **web UI** — a browser
page onto the same sessions — so most features have a TUI and a web way.

## How to answer

1. **Read the one reference that covers the ask.** Paths are relative to this
   skill's base directory, given in `<available_skills>`. Don't read more than
   you need.
2. **UI-identification asks → read `references/ui-map.md` first.** "What is
   the X on screen?", "where does Y live?", "which thing is the strip on the
   right?" Identify the surface by name and position in the map, then
   cross-link to the feature reference that owns its behavior. Answer with
   the surface's name, its position, and how to interact with it.
3. **Decide which surface the user is on: the TUI or the web UI.** jinn
   serves both from one instance — same sessions, same active session. The
   web UI (a browser page, served at the root of its own port) has few keybinds: almost every
   action is a click. Say "browser", "web UI", or a URL, or name a
   web-only element (the `#` drawer button, the **Archive** button, the
   **Q** / **Cancel** / **Send** buttons, the `☰` menu, a `⋮` on a
   session row or on a message, the persona name or context figure in the
   status bar, the session dash, a push notification or the **Notifications**
   menu item, or its **Skills**, **Persona**, **Session profile**, **Tools**, or **MCP servers**
   modal, the profile name beside the persona in its status bar, the **System Template** row at the top of the sidebar, and an ask about using jinn **on a phone or away from the
   terminal** — the web UI is that surface and its composer is where you
   reply; Discord is the alternative when the alerting must come from a
   chat app —)
   → read `references/webui.md` first. Unsaid → answer for the TUI, and when the feature also exists on
   the web, its reference names the web control and points at the section
   of `webui.md` that describes it — follow that pointer rather than
   answering from the feature reference alone, because a web behavior is
   described in exactly one place. A feature the web lacks is listed under
   "TUI-only features" there — say it is TUI-only and name the TUI
   surface that has it.
4. **Answer with real keybinds.** Every instruction cites a concrete binding:
   "press `p` in normal mode to pin", never "use the pin command". What's
   written here is the **defaults**; the user may be running different ones.
   When the exact key matters, tell them to press `?` (or `<f1>` in input
   mode) for the which-key popup, which shows the bindings live in the
   current scope.
5. **Walk workflows as sequences.** Anchor each step to its binding. Name the
   mode or scope it applies in. State the side effects: what enters or
   leaves context, what gets persisted.
6. **Configuration asks → read `references/configuration.md` first.** Follow
   its protocol: explain the mechanism, show a snippet, offer to apply it to
   the user's config file. Config edits reload when saved; say when the
   change takes effect per its category table (re-read at next use,
   deferred update, new session only).
7. **If it isn't covered, say so.** Don't invent a binding: a wrong bind
   costs the user more than an "I don't know" does.

## Adjusting your own session's capabilities

An agent running inside jinn can turn its own tools, skills, and MCP servers
on or off with the built-in `capabilities` tool, no trip to the pickers
required. It has two actions.

1. Call `capabilities` with `action: "list"`. It returns the session's
   complete on/off buffer as JSON: `{"tools": {...}, "skills": {...},
   "mcp_servers": {...}}`, one entry per registered tool (including
   `mcp__<server>__<tool>` entries), per discovered skill, and per configured
   MCP server. `true` = available, `false` = withheld.
2. Flip only the states you want to change, then call `capabilities` again
   with `action: "apply"` and the **whole buffer** under `capabilities`. Echo
   the entire thing: an apply missing any entry, or naming an unknown one, is
   rejected whole. The current buffer rides the rejection, and nothing
   changes until every entry is present.
3. A successful apply is atomic and takes effect immediately. Off tools and
   skills vanish from the next prompt. Off MCP servers are disconnected. The
   change persists with the session. It commits deny-list filters, so a
   session under an allow-mode filter is demoted to the mask's deny list.
   Turning `capabilities` itself off is allowed, and honored.

If an apply is rejected because the session changed (tools registered or
removed since your list), call `action: "list"` again (it always returns the
current truth) and echo that.

## References

The **Load when** column names the asks each file answers, in the words a
person types them. Match the message against it to pick the file to read.

| File | Covers | Load when |
| --- | --- | --- |
| `references/ui-map.md` | The on-screen surfaces, TUI and web UI: layout diagrams, what each element is, where it sits, its keys | what is the thing on the right / at the bottom / above the input; where does Y live; which strip is that; a screen layout question; naming a pane, bar, or column |
| `references/webui.md` | The web UI (the browser page served at the root of its own port): how to open it, its sidebar (Sessions / Library, the `⋮` row menu, the **Archive** picker), its transcript and `⋮` entry menu, its status bar (persona, profile name, context figure) and the session dash behind the figure, its `☰` menu (with its **Notifications** item), its push notifications and where they arrive, its pickers (Skills, Persona, Session profile, Tools, MCP servers, Applets, the model picker, the OpenRouter model market), its composer keys, reconnecting, its TUI-only features. The one place a web behavior is described | the web UI; the browser page; use jinn on my phone or away from the terminal; the sidebar, `⋮` row menu, `☰` menu, composer, status bar, session dash; notifications; install as an app; light/dark mode; a session profile on the web — its picker, its save `+`, the profile name in the status bar |
| `references/keybindings.md` | Every scope's default bindings, categorized | what's the key for X; the default binding; key notation like `<leader>sm`; the which-key popup; any `<leader>s…` or sidebar key |
| `references/context-management.md` | Pinning, context toggles, isolate, compaction/pruning tuning | pin, unpin, exclude from context, isolate; where a pin sits; compaction, handoff recap, pruning; the audit popup; reset a session's context; tuning `context_curation` |
| `references/sessions-and-subagents.md` | Sessions (create, switch, rename), the Library, forks, the session tree, subagents/tasks | new, switch, rename, archive, or tear down a session; the Library; fork a session; change a session's cwd; lifecycle setup; `/export`; spawn a subagent; where sessions are stored |
| `references/bots.md` | Bots: properties popup, triggers, `[[bot.entry]]`, report history, the Library | a bot; a session that watches another session; `[[bot.entry]]`; trigger, behavior, prep mode; `conclude`, `notify_parent`; the saved-bots picker; re-run a bot |
| `references/pickers-and-search.md` | The `<leader>s*` pickers (incl. the web UI's Tools, Skills, Persona, Session profile, and MCP modals), session search | any `<leader>s` picker; the model market; session profiles (`<leader>sP`) — their keys, what one carries, the web picker; fuzzy filter ranking; `session_search` across sessions; context-cost footers |
| `references/terminal-overlay.md` | Interactive terminal overlay, control mode | the interactive terminal; run vim/htop/a REPL inside jinn; take control of the program, hand back; push the screen to the model; the `[term]` section |
| `references/mcp-servers.md` | MCP server config, enabling, the inspector | an MCP server; `[mcp.<name>]`; the MCP picker or inspector; **smolvm, a VM, `vm_run`, `vm_info`, an Alpine microVM**; the browser MCP server; serving MCP tools from a Lua script |
| `references/discord.md` | The Discord bot: forum threads as sessions, the commands, authorization, `gdc`, and how it stands beside the web UI | Discord; a forum thread as a session; the `[discord]` section; `gdc`; `/new` `/archive` in a thread |
| `references/chat-input-tokens.md` | `#prompt`, `@attachment`, `/command` autocomplete tokens | `#prompt`, `@attachment`, `/command` in the input; attaching an image; the autocomplete popup; steer vs queue (`<M-q>`) |
| `references/dictation.md` | Local voice input: `<M-i>` toggle, the meter, `[dictation]` config, the CLI utilities | dictation, voice input, the microphone; `<M-i>`; the `[dictation]` section; `jinn dictation`, the parakeet model |
| `references/hooks.md` | Message hooks: the `[[hooks]]` config, the contract every hook shares (child process, JSON on stdin, exit-code reply), and the table of hooks with `user_prompt_submit` in full: what fires it (a human-typed message, never a machine-written one), its stdin/reply keys, an example Luau script that calls `jinn.llm.decide`, the held input box, failure behaviour | a hook; `[[hooks]]`; `user_prompt_submit`; a script that runs when I send a message; `load_skills` or `replace_text` from a hook |
| `references/builtin-prompts.md` | The builtin `#prompts`: what each is for, how they work, choosing between them | `#task`, `#gap-analysis`; `#judge`, `#rank`, `#diverge`, `#falsify`; `#research`, `#lookup`, `#answer`; `#metaprompt`; which prompt to use |
| `references/record-preamble.md` | The `.agents/RECORD.md` preamble: the marker-delimited template block and its lead-in, copied from here when a project bootstraps the file | bootstrap a project's RECORD.md; the record preamble; what goes in the record; the entry rules and the 20-word limit; copy the template for a new `.agents/RECORD.md` |
| `references/personas.md` | The builtin personas, choosing one, and guidance for writing your own | a persona; switch persona; `coding-assistant`, `general`, `learning-tutor`, `brainstorm`, `empty`; write my own persona; the `<compaction>` block |
| `references/system-templates.md` | System templates: the shape of the system prompt, the three shipped ones (`behavioral`, `freehand`, `empty`), the picker, the template language, and self-editing (a session on `freehand` manages its own context) | a system template; `behavioral`, `freehand`, `empty`; the system prompt's shape; self-editing, `transcript.json`; the template picker |
| `references/workflows.md` | Workflows: running one, authoring one (the protocol, the harness primitives, what holds in both jobs), the file layout, and the bundled `autodev` loop; points at both architecture references | a workflow; run the autodev workflow; create, author, or design a workflow; the workflow picker |
| `references/workflow-format.md` | Sequential workflows: the `workflow.md` and `steps/` layout, `+++` frontmatter, flow and loop notation, parameters, step-file naming, task-list stamping, dispatch assembly | how a sequential workflow is structured; write a `workflow.md`; step file naming; loop and branch lines; stamp a workflow onto the task list |
| `references/workflows-event-driven.md` | Event-driven workflows: the session topology, bot seeds, the wake model, lifecycle scripts, state files, orchestrator instructions, gates and baselines, failure handling | an event-driven workflow; a workflow with bots, concurrent workers, or a session pool; bot seeds, `notify_parent`, lifecycle teardown; state files for a workflow |
| `references/models-and-providers.md` | Model/provider pickers, alloys, seed vs session values, endpoint routing, reasoning effort, decision models | switch model; an alloy; reasoning effort; a decision model (`<leader>sd`); seed vs session; endpoint routing; `providers.toml`, API keys, base URLs |
| `references/remote.md` | `jinn remote`: messaging a running instance from outside — `send` into a live session, `run` one provider request and wait for the reply, `POST /decide` to ask a decision model; CLI + curl HTTP surface | `jinn remote`; `POST /run`, `/send`, `/decide`, `/export`; talk to a running jinn from a script or curl; **export a session to HTML or Markdown**; the `[remote]` bind |
| `references/luau.md` | `jinn luau`: the embedded Luau scripting runtime — run/serve/eval/check/version, the `jinn` capability table, exit codes, serving MCP tools from Lua, making a provider request through `POST /run` on a running jinn, asking a decision model through `jinn.llm.decide` | **run a script, a Lua or Luau script**; `jinn luau`; the `jinn` table (`fs`, `http`, `llm`, `session`, `proc`); `jinn.llm.request`, `jinn.llm.decide`, `jinn.session.export`; a batch of model requests |
| `references/canvas.md` | The canvas — HTML pages the agent writes and serves as "show me" answers: live reload on save, clicks fed back to the agent, the bundled libraries (Chart.js, Mermaid, KaTeX, three.js, p5, Vega), how to author and debug a page, the light/dark theme, and which library or chart type fits a request | make a chart, plot, diagram, visualization, dashboard, infographic, timeline, simulation, sketch, or demo page; show me; help me understand this visually; the canvas; author a canvas page |
| `references/canvas-export.md` | Turning a saved applet into one HTML file that opens from disk with no jinn running: the six-step procedure, then one section per thing that must be inlined (scripts, stylesheets, KaTeX fonts, three.js modules, fetched data), and checking the result in a headless browser | export an applet; a standalone or single HTML file; send a page to someone; the export shapes |
| `references/canvas/` | The detail behind each kind of page: the HTML skeleton to start from, choosing a chart for a dataset, Mermaid syntax for diagrams, study and explainer layouts, Sankey/treemap/force-graph charts, p5 and matter.js, math and map pages, three.js scenes, and the theme toggle | pick a library or chart genre; a Sankey, treemap, force graph, or heatmap; a Mermaid diagram; a physics or math page; real 3D with three.js; the theme toggle; the artifact skeleton |
| `references/applets.md` | Applet behavior (the picker, kiosk open, snapshot semantics) and the two authoring workflows: build one from scratch, promote the current canvas — the applets-root layout and the `applets.json` catalog | Save an agent-built HTML page as a durable applet — a small standalone web page jinn serves and the user reopens any time. Build a fresh applet from scratch or promote the current canvas artifact by copying it onto the shelf of saved applets. Listed in the `<leader>sa` picker. Use when the user wants to "keep this", "save this app/applet", "make it persistent", or reopen a page later without asking you to rebuild it — but not for ordinary "build me an app/CLI/web app" requests, which are just coding tasks. |
| `references/configuration.md` | Config file map, snippets, apply-to-user-config protocol | any `jinn.toml` or `providers.toml` setting; `tool_filter`, `skill_filter`; session profiles (`[[profile.entry]]`) — the keys a profile holds, which are always written, which are optional; watchdogs; stream rules; what reloads when; session retention; `[webui]` bind; offer to edit the config |
| `references/extending-jinn.md` | Adding capabilities or extending jinn: MCP servers, skills, prompts, personas, themes, etc | add a capability to jinn; write an MCP server, a skill, a prompt, a persona, or a theme; where skills live; `jinn.tool`; the routing table |
| `references/graph-database.md` | The bundled overgraph graph+vector DB: usage patterns, batch ingestion, gotchas | **the graph database; overgraph; GQL**; a vector or semantic search; `graph_query`, `graph_upsert_node`, `graph_vector_search`; ingest a JSONL batch; agent memory as a graph |
