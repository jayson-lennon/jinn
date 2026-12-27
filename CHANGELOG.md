**(Note to agents: CHANGELOG.md requires human authorization to edit)**

## (development)

- Sign in with ChatGPT: `jinn auth login openai` runs OpenAI's OAuth flow in your browser and saves one credential per account, so a ChatGPT subscription works without an API key. (contributed by @jayson-lennon)
  - A `providers.toml` block with `backend = "openai-sub"` and `account = "you@example.com"` routes through the subscription; `backend = "openai-api"` is the Responses API on an API key. `openai-responses` is retired.
  - The access token is refreshed silently within 5 minutes of expiry, under a lock on the credential file so two jinn windows never race one rotating refresh token. A jinn that died holding the lock is swept after 2 minutes.
  - A send with no sign-in, or after the sign-in was revoked at OpenAI, is an `Error` entry naming the command — never a request. Sign in from another terminal and send again; no restart.
  - `jinn auth list` shows the saved accounts. `jinn auth logout openai` says which of three things happened: OpenAI revoked the token, OpenAI refused (with its error code — the token may still be live there), or OpenAI could not be reached. The account is removed locally in every case. Signing in again over a saved account revokes the grant it replaces.
  - An HTTP 429 that names a quota or key error (`insufficient_quota`, `invalid_api_key`, …) is not retried; the `Error` entry quotes OpenAI's own message. Other 429s and 5xxs retry as before.
  - `jinn headless send-chat "<message>"` runs one turn to completion and prints the transcript, exiting 1 on an erroring turn (debug builds only).
  - Builds from source on Windows: a `.gitattributes` keeps vendor assets byte-exact under `core.autocrlf`, the web UI build invokes the `.cmd` shims, and `just build` is the build command. After pulling, run `git rm --cached -r . && git reset --hard` once.
- Canvas now hosts static files from the same directory as `index.html`.
- `session_fetch` tool reads a session's thread without the tool noise.
  - `view: "user"` returns only the user's messages; `view: "conversation"` returns the thread with tool calls, results, and thinking omitted. Both return the most recent 20, and `before` pages further back.
  - `entry_id`, `view`, and `before` never combine; a mixed call is refused.
- The continuation prompt now says the window was cleared, names the two reads, and tells the agent to stop when nothing is pending.
  - It no longer tells the agent to carry on the work or check the task list.
- A context fold or clear now removes entries you force-included with `x`; only an actual pin survives.
  - `x` is a soft pin: it holds an entry against the auto-pruners. It used to survive every fold and clear too, so a loop restored a day earlier stayed in context as a stale task.
- `session_search` finds entries past the 500th again.
  - The reindex marked a session fully indexed when a 500-entry chunk kept fewer than 500 rows, and the filter that drops `Thinking` entries made the count short. Every long session was searchable only in its first 500 entries.
  - Every session is reindexed once on the next launch
- Providers are now OpenRouter and any OpenAI-compatible API (`backend = "openai-compat"` plus a `base_url`); a new provider is a `providers.toml` block, not code. The Anthropic and Google adapters are removed, and ZAI, Ollama, and LM Studio are ordinary blocks.
  - An existing `providers.toml` still loads: the backend names jinn used to write (`zai`, `ollama`, `openai`, …) are read as `openai-compat` at their old address. Only `anthropic` and `google` blocks are skipped, and a startup notice in the chat names them.

## 2026-12-22 v1.50.0

- `providers.toml` no longer breaks when a `[[providers.<name>.model_info]]` block is added.
  - Saving the file used to write an empty `model_info = []` line under every provider (plus `aliases = []` and `endpoint_defaults = []` at the top). A `[[...model_info]]` block then redefined the same key, and jinn refused to load the whole file with a "duplicate key" error.
  - Empty lists are no longer written, and the next save removes any `= []` lines an earlier save left behind.
- (lua) `jinn.proc.run` returns a child's `stdout`/`stderr` as raw bytes, and takes an optional `stdin` of raw bytes, so a child that emits or reads an image or any other binary needs no workaround.
  - Previously a child's output went through a lossy UTF-8 conversion and every byte that was not valid UTF-8 became U+FFFD. This completes the change begun in v1.49.0: no host function replaces a byte.
  - Where a value must be text — a string in `jinn.json.encode` or `jinn.toml.encode`, a document handed to `jinn.toml.decode`, a request header, a `jinn.tool` spec string — a byte that is not UTF-8 now raises, naming the key, instead of being silently replaced.
  - `jinn.http.request` no longer drops the whole header table when one header is not UTF-8; it raises instead.
  - `jinn lua --eval` writes a returned string's bytes to stdout unchanged.

- New context curation strategy: "context continuation".
  - When hitting the context trigger limit, the session will be cleared (except pins) and the agent is instructed to continue the session via targeted searches and fetches.
  - Add new `strategy` key to `context_curation` configuration (`handoff_compaction` or `continuation`).
  - `enabled` key on `handoff_compaction` table is now ignored.

```toml
[context_curation]
strategy = "continuation"  # continuation | handoff_compecation

[context_curation.continuation]
workset_trigger_tokens = 300000
```

## 2026-12-21 v1.49.1

- (webui) Dashboard is now always populated regardless of session state.

## 2026-12-20 v1.49.0

- `jinn.http.request`'s `body`, `jinn.fs.read`, and `jinn.stdio.read` return the raw bytes instead of lossy UTF-8, so a script can download an image or read a binary file without corrupting it.
  - Previously every byte that was not valid UTF-8 became U+FFFD, which turned a downloaded PNG into a file that could not be opened. Scripts that decode JSON from `res.body` are unaffected.
  - The request `body` a script sends, and `jinn.fs.write`, accept raw bytes as well.

## 2026-12-18 v1.48.0

- Remove `settle_time_ms` from `interactive_term` tool.
- Add `wait_secs` to `interactive_term` tool.

## 2026-12-18 v1.47.0

- (dev) No longer leak test data into /tmp
- Replaced Luau with Lua
- Add "copy message" option to message kebab menus in webui
- `dump_to_path` tool call flag now works on `bash` and `session_fetch`

## 2026-12-18 v1.46.0

- `n` keybind now opens sessions in `jinn` (application) CWD instead of the previously used CWD.
- Pasting and arrow key movements now cause the TUI to re-render.
  - A bug introduced in v1.45.0 caused these events to skip TUI redraws and the application appeared frozen until a visible key was pressed.

## 2026-12-15 v1.45.1

- Models newly released on OpenRouter work right after a refresh in the model market, with no "unable to build provider" error.
- Models OpenRouter doesn't describe are hidden from the pickers instead of being shown as chat models.

## 2026-12-15 v1.45.0

- Reduced idle CPU usage.
- Interface no longer redraws on plain mouse movements.
- Fix data loss bug introduced by the optimization in `v1.44.1`.
  - Future regressions should be largely impossible since the backend will now always fallback to writing a snapshot if the incremental write fails.
  - Snapshots are large and expensive to write (full session rewrite on every message), so a WARN is logged when this happens. This is considered a bug and should be reported.

## 2026-12-09 v1.44.1

- Database writes are now incremental instead of snapshot.

## 2026-12-09 v1.44.0

- Add "session profiles" which save tools, skills, MCP, model, endpoint, reasoning effort, persona, system template into `jinn.toml`.
  - `<leader>sP` opens the profile picker to save or load a profile.
  - Web UI shows the last picked profile next to the persona in the session status bar.
- Endpoint configuration is now keyed by model (switching endpoints on one model no longer impacts other models that hapen to have the same endpoint).
- The shipped `load-jinn-usage.luau` hook only loads `jinn-usage` once.
- Read-only sessions now always land in normal mode and no longer allow entering insert mode.
- Images in sessions are now loaded on-demand. Fixes lag in image heavy sessions and reduced memory usage.

## 2026-12-08 v1.43.0

- Remove the `read`, `write`, `edit`, `grep`, and `todo_set_phase` built-in tools. `bash` is now the only tool that reads or writes arbitrary files; shipped instructions and `jinn.toml` examples name the shell equivalents (`rg`, `sed -n`, `cat`, `mkdir -p`) run through it.
  - `todo_set_list` keeps `todo_get_list`'s companion slot and now carries the day-to-day update guidance `todo_set_phase` used to own — resend the whole list with statuses flipped.
  - The shipped `[tools] tool_filter` no longer denies `grep`; a fresh install starts unrestricted.
  - The five tool-name-keyed auto-prune strategies `edit_read`, `read_edit`, `broken_edit`, `double_edit`, and `consecutive_reads` are removed with their config keys and workers. A `jinn.toml` still carrying their `[context_curation.auto_prune.*]` blocks parses and launches; the unknown sub-tables are ignored.
- Merge the `jinn-applets` skill into `jinn-usage`.
  - The applet workflows (build from scratch, promote the current canvas, export as a standalone file) now live in the `jinn-usage` skill's new `references/applets.md`.
  - The per-shape standalone-export guide moves into `references/canvas-and-applets.md`, which now covers export from workflow through proof.
  - On the next launch jinn removes an unedited installed `jinn-applets` directory, along with the empty `jinn-applets` folder its removal leaves. A copy you edited stays under its old name.
- Remove PROGRESS.md from `#task`
- Merge the `jinn-workflows` skill into `jinn-usage`.
  - The authoring protocol, the harness primitives, the running discipline, and the where-to-look pointers now live in the `jinn-usage` skill's `references/workflows.md`, beside the running guide it already held.
  - The two architecture references move to the `jinn-usage` skill: `references/workflow-format.md` (sequential step files and task-list stamping) and `references/workflows-event-driven.md` (bot-seeded session topologies).
  - On the next launch jinn removes an unedited installed `jinn-workflows` directory, along with the empty `jinn-workflows` folder its removal leaves. A copy you edited stays under its old name.
- Simplify `jinn-workflows` docs.
- `interactive_term*` tools consolidated into single `interactive_term` tool.
- `capabilities_*` tools merged into a single `capabilities` tool.

## 2026-12-08 v1.42.0

- Rename the bundled skills `workflows`, `canvas`, `applets`, and `micro-task-loop` to `jinn-workflows`, `jinn-canvas`, `jinn-applets`, and `jinn-task-loop`.
  - On the next launch jinn installs the renamed skills and removes the old copies it wrote, along with a skill directory those removals leave empty. A copy you edited stays under its old name.
  - A `[skills.skill_filter]` naming an old name is not rewritten. Change the names in `jinn.toml` by hand, or the renamed skills stay withheld.
- Make `jinn-canvas` ok/warn/danger colors colorblind safe-ish.
- `jinn-canvas` usage should follow the system theme automatically in all cases.

## 2026-12-05 v1.41.0

- (webui) Increase contrast in light mode.
- Add message hooks (`[[hooks]]` in `jinn.toml`, event `user_prompt_submit`).
  - A human-typed message is held outside history while its hooks run; a hook can load skills, replace the text, or stop the send. Hooks are off by default: no entry, nothing runs.
  - A hook's stdin carries `enabled_skills`, the discovered skills the session's filter permits, so a hook that loads a skill knows the session may load it.
  - Ship `load-jinn-usage.luau` hook, which loads the `jinn-usage` skill before a message that needs the manual. Disabled by default.
  - The `jinn-usage` skill's reference table gains a "Load when" column.

```toml
[[hooks]]
event = "user_prompt_submit"
command = "jinn luau run ~/.config/jinn/hooks/load-jinn-usage.luau"
timeout_secs = 30
```

## 2026-12-05 v1.40.1

- Fixed decision model integration.

## 2026-12-05 v1.40.0

- Update prompts/docs.
- Add `#task` prompt.

## 2026-12-04 v1.39.0

- The system prompt is now assembled from a template.
  - Two templates are shipped: "behavioral" (default behavior) and "freehand" (self-editing capabilities)
  - If the `{{ self_edit }}` template token is present in the system template, then there will be a `transcript.json` file dumped to the session CWD.
  - Templates are stored in `~/.config/jinn/system-templates/` and follow all the usual replacement rules (stock files updated with `jinn`, but edited files are untouched)
  - Add **System Template** section sits at the top of the sidebar. `c` opens the System Template picker when highlighted, `<leader>sY` opens it from anywhere.
  - A template containing `{{ self_edit }}` shows as `[EDIT] <name>`, with `[EDIT]` in cyan in the sidebar.
- Add Freehand system template.
  - Freehand allows the model to its own history
  - Each tool result carries a status footer indicating turn count, context size, and duration.
- Session snapshots are created automatically if a model edits it's own context.
  - Snapshots are pre-edit history and edits will be rejected if the snapshot cannot be saved, so nothing is ever lost.
  - Snapshots are read-only, but can be forked to continue as a regular session.
  - Add new session snapshot picker keybind `<leader>sS`
  - If a session has snapshots, a cyan square will be present next to the session in the sidebar.

## 2026-12-03 v1.38.0

- (tools) The `interactive_term` tools no longer accept `max_duration_secs`. Agents kept passing it to make the call wait, and a killed call orphans the program.
  - A call carrying it fails before running: "Interactive sessions run indefinitely until manually terminated; max_duration_secs does not apply. If you want to wait for the interactive session, use a bash sleep in your next tool call".
  - `interactive_term` and `interactive_term_send` take `settle_time_ms` instead: how long to wait for the screen to settle before returning it, in milliseconds. The call's value is honored with no ceiling; omitted or `0` uses `[term] settle_max_wait_ms`.
  - `settle_max_wait_ms` is now the default settle cap, not a hard ceiling.
  - The tools ignore `dump_to_path`. A rendered screen is small; write it to disk if needed.
- (tools) `[tools] max_output_lines` and `max_output_bytes` set to `0` mean no cap; the shipped caps (2000 lines / 50KB) apply only when the key is absent.
  - A configured cap is now respected end to end: bash's streaming buffer cuts against the same figure as the final pass instead of a hardcoded 100KB / 2000-line / 50KB threshold.
  - When the streaming buffer does cut, the result leads with `[harness] earlier output was discarded to bound memory; showing the tail]` so the model is told the head is gone. One marker, no matter how many cuts.
  - `read`, `grep`, `powershell`, and MCP tool results resolve the same two keys through the same rule.
- (pickers) The model, persona, reasoning-effort, and decision-model pickers follow the endpoint picker's two-key rule: `<enter>` sets the session's value, `<c-enter>` seeds it for new sessions and sets the session.
  - Every picker's rows lead with the same two markers: `★` on the seed and `●` on the session's value. Status lines read `Seed:` and `Session:`.
  - New sessions take their persona from the seed instead of copying the previous session's.
  - The decision model has a per-session value; `decide` uses the session's, else the seed, and a call's own `model` argument outranks both.
- (webui) The persona picker on the web sets only the session's persona.
- (openrouter) The model market's list marks the seed and session models, the detail page marks the model in its title, and `<c-enter>` on a model switches to it and seeds it.
- Subagents and bots inherit their parent's endpoint route and decision model.
- (remote) `model` is optional on `POST /run`, `jinn remote run`, and `jinn.llm.request`: absent, the run uses the calling session's model, else the seed. The endpoint follows the same rule.
  - A request with no model anywhere is refused with a 400.
- (remote) Add `POST /export`: write any session the instance knows to a self-contained file and get its path back. Loaded, unloaded, or archived — found by id, and an archived session is neither activated nor brought into memory.
  - `jinn remote export --session <id> [--path <dest>]` prints the written path; a refusal is one sentence on stderr, exit 1.
  - (tools) Luau `jinn.session.export{ session_id, path? }` returns `{ path }` and raises on every failure, riding `JINN_PORT` like `jinn.llm.request`.
  - An absent `path` writes `chat-export.html` in the session's working directory. The format follows the extension: `.html`/`.htm` or `.md`/`.markdown`.
- (export) `/export` with no argument writes the default file instead of failing with "no exporter for (none)". A destination that is a directory gets the default name inside it.
- (export) Missing parent directories of a destination are created, so `/export notes/chat.md` works in a session whose cwd has no `notes/`.
- (export) Export notices are transient and never persisted, including failures, which used to leave a permanent `Error` entry per attempt.
- (export) The HTML export reads my turn, your turn: each turn's reasoning, tool calls, results, and mid-loop narration fold into one `Tool loop · N steps` disclosure. The user's message, the turn's final reply, errors, and the Sources list stay visible. Each step inside keeps its own disclosure. The Markdown export stays flat.
- (export) Sources render as a bulleted list of links, one per line, and footnote definitions render as numbered notes with working links. Both used to collapse into a single paragraph.
  - A link is emitted only for an `http`, `https`, or `ftp` address, in prose and Sources alike; anything else shows its text and is not a link. Link addresses are model output.
  - Each entry's footnote anchors are prefixed with the entry's own, so two reports in one session can both define `[^1]`.
- (export) The HTML export's colours survive every common kind of colour-vision deficiency.
  - A failed tool result is the only state with its own colour (amber) and is bold; calls and successes use the text colour. Every disclosure leads with a glyph — `▸` call, `✓` success, `✕` failure, `…` pending — so the state never depends on colour alone.
  - The `You` and `Assistant` labels are coloured chips with black or white text, 5:1 or better on their fill.
  - `system`, `light`, `dark`, and `greyscale` switches sit at the top of the page, with no script: the file stays inert and still survives being emailed. The choice is not remembered across reloads.
- (export) The header's `model`, `working directory`, `created`, `updated`, and `entries` each sit on their own row as `term: value`, so a long working directory wraps inside its column. Footnote text shares the line with its number instead of dropping below it, and disclosure summaries no longer end in a raw `thinking`, `tool_call`, or `tool_result`.
- (stream-rules) `no-redirect-to-root-path` no longer fires on ordinary `sed`/`awk`/`grep` script.
  - It now matches only redirects into named system directories (`/etc`, `/usr`, `/boot`, `/opt`, ...) rather than any root path. A quoted script's `\">/word` tail was read as a redirect, because a closing quote is `\"` inside the tool call's JSON.

## 2026-12-02 v1.37.0

- Mess with plan and goal prompts again.
- Fix session processing hang during pruner context mutation application when working with long sessions.
- Routing endpoints can now be customized per-session.
- (pickers) The endpoint picker and OpenRouter model market detail panel both allow setting the pinned system endpoint (`<c-enter>`) and the session endpoint (`<enter>`)
  - Every endpoint row leads with two markers: `★` on the model's pinned default and `●` on the endpoint the session routes through. A row can carry both.
  - The endpoint picker's status displays both the pinned endpoint and the session endpoint
- (webui) Subagents, bots, and scripted `/run` sessions no longer raise notifications or mark their rows gold
- (decisions) Add decision models: typed yes/no, pick-one, and on-a-scale questions answered with calibrated probabilities, served by OpenRouter.
  - `<leader>sd` picks the default decision model (`<c-r>` refreshes the list in place), `jinn.llm.decide` asks from a script, `POST /decide` asks over curl, and the `decide` tool lets the model ask mid-turn.
  - Decision model requests are made through `Automated` sessions for auditing purposes.
- (pickers) Add decision model picker under `<leader>sd`
- RECORD.md format changed.
  - Limited to 20 words for a fact and 20 words for a BECAUSE
  - Lots of positive and negative examples for what qualifies for a RECORD entry.

## 2026-12-01 v1.36.0

- (webui) Add teardown to hamburger menu
- Fix a hang where a large context-curation pass could leave every session unable to send messages or cancel a stream until it timed out, with CPU pegged, for tens of seconds. Context size is now recalculated once per burst of changes instead of once per changed entry.
- Context assembly and context-curation pruning now run on a background thread, so they no longer stall other actors while tokenizing.
- Add new `automated` session type used when a session is spawned from a Lua script.
- (remote) Add `POST /run` on `jinn remote` and `jinn remote run`.
  - Only `prompt` and `model` are required. Every other knob is opt-in; absent means none.
  - A `/run` session has an empty system prompt and a new `automated` kind, shown in yellow and nested under the session that spawned it.
  - A persona without a `<compaction>` block is refused with a 400.
- Compaction instructions come only from the persona's `<compaction>` block, no longer from a hard-coded section in every system prompt. The `empty` persona ships with a generic one.
- (tools) The bash tool exports `JINN_SESSION_ID` and `JINN_PORT`. A Luau script's `jinn.http.request` resolves a bare path like `"/run"` against the launching instance and stamps the session header automatically.
- (skills) `jinn-usage` now loads for luau script and batch request asks, and its luau reference opens with a self-tested `/run` example.
- (skills) Add `jinn.d.luau` type definitions to `jinn-usage`

## 2026-11-30 v1.35.0

- Add instructions for single file applet export.
- Task list previews are now aligned with the sidebar regardless of sidebar scrolling.

## 2026-11-30 v1.34.0

- Add `#answer` prompt for short answers backed by a web search.
- Minor instruction change in `#plan` and `#goal` to try and stop agent from asking too many questions.

## 2026-11-28 v1.33.0

- (webui) Display images in tool results.
- `providers.toml` will no longer fail to parse when extra model definitions are provided.
- The `no-pipe-to-shell` stream rule is renamed `no-remote-pipe-to-shell` and fires only when a pipe into a shell comes straight from `curl`, `wget`, `fetch`, `aria2c`, or httpie; a local file piped to a shell is no longer caught.
- Command-word stream rules (`no-shutdown`, `no-reboot`, the interactive editor/pager/tail/gdb/fossil-stash rules) no longer fire on an escaped `\|` inside a quoted grep or regex alternation, and now catch the `||` chain form.

## 2026-11-28 v1.32.0

- (webui) Add full screen transcript mode.
- (webui) Session title now updated immediately on first message.
- (webui) Hamburger menu now scrollable.
- (webui) Add context reset option for all sessions.
- (webui) Add 'copy session id' to session list kebabs and hamburger menu.
- Builtin teardown scripts have more specific fix instructions.
- Web UI status changes in README.
- `README` and `jinn-usage` skill no longer reference the removed `#generate-persona` prompt.

## 2026-11-28 v1.31.1

- `jinn-usage` skill updated with latest webui changes.

## 2026-11-28 v1.31.0

- (webui) Change session rail busy indicator from a pulsating circle to a ring spinner.
- (webui) Use consistent height for buttons in session rail.
- (webui) Markdown lists now render using exact numbers instead of calculating.
  - This means that a list containing items `1 3 5` will now render exactly as `1 3 5` instead of `1 2 3`.
- (webui) Session title is now truncated in session view (same as the session rail).
- (webui) Websocket frame pusher is now split into two queues, prioritizing smaller frames.
  - This should improve webui responsiveness on slow connections.
- `canvas` skill updated with styles matching webui.
- `canvas` skill now ships a builtin three-way theme toggle.
- (webui) Archive + Teardown tree functionality added to session rail kebab menu.

## 2026-11-28 v1.30.1

- `jinn-usage` skill updated with more reverse refs to the webui.

## 2026-11-28 v1.30.0

- (webui) Add "+" button to the session list to create a new session.
- (webui) Add directory changer to the dashboard.
- (webui) Clickable things in the interface now use the accent color.
  - MCP Servers in the dash were always clickable to open the MCP server picker. It is now accent colored.
  - The CWD is clickable and opens up the "Change directory" modal.
  - Pins in the dash were always clickable. There is now an accent-colored arrow to help indicate that it is clickable.
  - The persona in the status bar was always clickable to open the persona picker. It is now accent colored.
  - The context indication in the status bar was always clickable to open the dash. It is now accent colored.
- (webui) Queued message count color was too low contrast and is now high contrast.
- (webui) `canvas` interaction dumps are now collapsed when rendered.
- `jinn-usage` skill wording simplified and negations minimized.
- (webui) Changed light theme from Nord to vim-one.
- (webui) Session list/hamburger buttons are now a pill button.
- (webui) Theme buttons now use a pill button.

## 2026-11-27 v1.29.1

- (webui) Tokens now render at 150ms intervals instead of at the end of a tool round/thinking-assistant round.
- (webui) Session load timeout is now at 30sec (up from 10).
- (webui) Archiving a session while viewing it will now switch to another session (or create a new one). Mirrors the TUI behavior.
- (webui) Thinking blocks are now collapsed by default.
- (webui) Initial session load performance improved.
- New logo
- (weubi) Lighten dark mode slightly.
- (webui) Light mode now uses white text on darker background.
- (webui) Buttons now use colored backgrounds instead of just colored borders.
- (webui) Add push notifications.

## 2026-11-27 v1.28.0

- (webui) Rebuilt from scratch. Now uses websocket.
- Dashboard now shows link to webui.
- `#plan` and `#goal` prompts should use shorter questions and more concise language.
- `#plan` and `#goal` prompts will now short-circuit on ambiguous requests to ask what you meant.
- (webui) Add "jump to end" and "jump to start" buttons.
- (webui) Add ability to archive sessions (kebab menu + hamburger menu)
- (webui) Add messaging pinning functionality.
- Add instructions to `canvas` skill to encourage agent to flesh out specs on its own while creating.
- (webui) Add spinner to session list while loading sessions.
- (webui) Session list now displays in tree using indents.
- (webui) Subagent and bot sessions are now identified in session list and in session transcript.
- (webui) Add teardown functionality to session list.
- (webui) Add status bar showing persona + context usage
- (webui) Premade prompts using `#prompt` now have a popup when typing into the chat.
- (webui) Add dashboard for session stats by clicking on the "context usage" in the status bar.
- (webui) Add OpenRouter Model Market picker.


## 2026-11-24 v1.27.2
- `gcr` now refreshes all project resources.

## 2026-11-24 v1.27.1

- (webui) Web addresses are now linkified.
- (webui) Reduced network load.
- (webui) Session list now only shows loaded sessions.
- (webui) Session filter input changed to "Archive" button. Clicking activates a new session picker.

## 2026-11-24 v1.27.0

- (webui) Keystrokes no longer erroneously close modals.
- (webui) Sessions no longer auto-scroll while the model is generating tokens.
- (webui) Adjust rendering to more closely match TUI transcript.
- (webui) Enter key no longer sends a prompt.
- (webui) Add a new `Q` (queue) button to queue a message while session is working.
- (webui) Remove extraneous model indicator next to the model button.
- (webui) Add filter bars to pickers.
- (webui) Add dark/light modes.
- (webui) Add button to bring up session list.
- (webui) Show loading screen when switching sessions.
- (webui) Current session always highlighted in blue in session list.
- (webui) Paste/attach images.
- (webui) Session titles containing an apostrophe no longer crash the page.
- (webui) Reduce network load when switching sessions.
- Remove `#generate-persona` prompt.
- Agents should avoid using `dump_to_path` more often.
  - Blocked using `/dev/null` and similar "null" paths for `dump_to_path`
- (webui) Report errors when state is idle.
- Errors related to webui now use `error_stack` correctly instead of formatting into a string.
- (webui) Add applet picker
- Remove `#` flag in OpenRouter model market (the one that indicates if we have ECI/Vals data)
- (webui) Add Library/session split

- Add two new watchdogs monitoring for repeated tool calls:

```toml
# > Monitors for a tool call repeated byte-for-byte across responses — the
# > same command, the same arguments, the same result, over and over.
[watchdog.repeat_tool_call]
# > Identical repeats tolerated before the turn is nudged (a guidance entry
# > the model reads) and a further run of repeats cancels it. The
# > accumulator rises on a repeat and falls by one on a differing call, so
# > the repeats need not be strictly consecutive. 0 disables the watchdog.
max_repeats = 4

# > Monitors for a tool call repeated with small variations across responses
# > — near-identical commands producing near-identical results.
[watchdog.fuzzy_tool_call]
# > Near-identical repeats tolerated before the turn is nudged and a further
# > run of near-repeats cancels it, on the same accumulator as
# > [watchdog.repeat_tool_call]. 0 disables the watchdog.
max_repeats = 8
# > Similarity (0.0–1.0) at or above which a call's arguments count as a
# > repeat of the previous call's.
similarity = 0.85
# > Calls whose normalized arguments exceed this many characters are not
# > examined (a long argument is usually a script, not a stuck call).
# > 0 means no limit.
max_argument_chars = 500
```


## 2026-11-21 v1.26.1

- `#goal` prompt saves the contract to disk instead of as a chat response.
- Example `bind` key added to `remote` in default `jinn.toml`.

## 2026-11-20 v1.26.0

- Add minimal webui.
- Add Vals index to OpenRouter model market popup.
- The OpenRouter model page (web) can now be opened from the model market window using `O`.
- `dump_to_disk` tool parameter renamed to `dump_to_path`
  - Providing `true` or `false` to `dump_to_path` will result in a tool call error.

## 2026-11-15 v1.25.0

- Add `browser` MCP for headed browser automation.
  - Browser functionality also exposed as host functions to Lua scripts.

```toml
[browser]
# Must be of the Chrome family of browsers. Uncomment
# to override autodetection.
# binary = "/usr/bin/google-chrome-stable"

# Add the MCP server.
[mcp.browser]
command = "<jinn>"
args = ["mcp", "browser"]
singleton = true
auto_enable = false
```

- Add MCP hosting functions for Lua scripts.

```lua
-- foomart.lua
jinn.tool(
  { name = "search_products", description = "Search the shop",
    input = { query = "string" } },
  function(args)
    local res = jinn.http.request{ url = "https://shop.foo/search?q=" .. args.query }
    return { results = jinn.json.decode(res.body) }  -- the returned table IS the result
  end
)
```

- Add `<scripts>` token for MCP servers expanding to the `jinn` data directory.
  - `jinn-usage` skill updated to reflect this info. Ask `jinn` to save to the "scripts dir". This will allow you to easily create Lua-based MCP servers and access them from any session.

## 2026-11-14 v1.24.1

- Change `workset_trigger_tokens` default to 300k.

## 2026-11-14 v1.24.0

- Add autocomplete to CWD picker (`cd`) using fuzzy matching. Press `TAB` to complete the proposed directory.
- Removed background compactor.
- Personas now carry their own compaction prompts enclosed in a `<compaction></compaction>` block.
  - Compaction blocks are now required for all personas.
- Add new "handoff compaction" automated compaction method. Compaction will now occur occasionally (versus almost never).

```toml
[context_curation.handoff_compaction]
enabled = true
# Triggers when the _chat context_ (workset) is at 200000.
# This ignores system prompt length.
workset_trigger_tokens = 200000
```

- (`jinn.toml`): `workset_trigger_tokens` triggers an error if less than `accumulation_threshold_tokens`.
- Set default `accumulation_threshold_tokens` to 170k (up from 150k).
- Update `learning-tutor` persona:
  - Now maintains a glossary
  - Provides a primary source at session end for further exploration
  - Should adjust difficulty based on the zone of proximal development
  - Should now use simpler and more direct phrasing
- Add "kiosk" mode to applet launcher using `<c-enter>`, defaulting to a Chrome-based browser.

```toml
[applets]
# override the builtin command.
kiosk_command = 'chromium --kiosk --app="{url}" --user-data-dir="{profile}"'
```

- OpenRouter model market cursor no longer "sticks" at the bottom when scrolling. Now stays centered when scrollable content is still available.
- Add terminal image support for protocols: kitty, sixel, iterm2, halfblocks.

```toml
[graphics]
enabled = true
protocol = "auto" # auto | kitty | sixel | iterm2 | halfblocks
# max height of an image (in rows)
max_image_rows = 16
```

- Add `smolvm` builtin MCP server, defaulting to Alpine Linux.
  - Primary use-case is to ship a stable environment across multiple platforms.

```toml
[mcp.smolvm]
command = "<jinn>"
args = ["mcp", "smolvm", "--cwd", "<session_cwd>"]
auto_enable = false
```

- Add embedded `luau` support, invoked with `jinn luau`.
- Add new `_static.md` prompt to the system prompt to instruct about the builtin Lua engine.
  - This is used to carry additional always-available information.
  - Editing it is OK. `jinn` will not overwrite your edits.

## 2026-11-10 v1.23.0

- Applet picker now shows the bind address for the applet server.
- Applet server now has an index page at `/`.
- Add experimental "task restatement" and "failure escalation" sections to `coding-assistant` persona.
- Add `env` support for MCP server configuration.
- Add `<session_cwd>` token to MCP server configuration.

## 2026-11-07 v1.22.0

- Massive overhaul of `load_bot` tool description. Agents should now sometimes spawn bots instead of subagents.
- Add `dump_to_disk` parameter globally to all tools so agents can inspect large tool results or save entire web pages without blowing up context.
- Add `--log-tail-lines` CLI flag to keep a specific number of log lines (truncates to 10k by default).
  - Setting to `0` will keep all log file lines.

## 2026-11-06 v1.21.0

- Update `RECORD.md` templates to now contain a `BECAUSE:` clause to explain _why_ a fact exists.
- Add anti-hedging instructions to `#lookup` and `#research` prompts.
- Remove `simple-task-loop` skill.
- `micro-task-loop` skill now defers check/test/commit cadence to plan if available.
- Minimap context usage display is now only shown when in Normal mode.
- `#gap-analysis` report should be much shorter
- Applet and canvas bind address is no longer limited to loopback.
- Add additional documentation to `jinn-usage` skill specifically about where things are in the UI and what they mean.
- Add additional `jinn-usage` docs for personas.
- `README.md` tweaks.
- Live reload: `jinn.toml`, `providers.toml`, `stream_rules.toml` all reload when edited.
  - Not all configuration values take effect instantly.
  - Reloaded values fall into three categories
    - New session only: new sessions get updated, but existing sessions don't get the update at all. This is to protect existing picker/session configurations. Impacts tool and skills configuration.
    - Re-read at next use: some items read the config on-demand, so the change takes effect immediately.
    - Deferred update: items that require internally rebuilding some object or rely on a network connection will update on their next rebuild/connect. For example, an MCP server needs to reconnect, so it will only update the next time the connection gets accessed. For provider updates, the configuration will update the next time a stream opens.
  - Ask `jinn` about a specific configuration item if you want more details.

- Add new watchdog to abort + retry streams where the LLM is stuck in a loop.

```toml
# jinn.toml
[watchdog.stuck_loop]
# Abort the stream after this many failures accumulate. Successful responses
# decrement the counter.
max_failures = 3
```

- Add new watchdog to restart streams if an error occurs _during streaming_.
  - The existing `provider.request_retry` is similar, but only handles failed _connection attempts_.

```toml
# jinn.toml
[watchdog.provider_error]
# Retry 3 times, waiting this many seconds between the attempts.
waits_secs = [10, 30, 60]
```

## 2026-11-04 v0.20.0

- Update `#research` prompt to generate a more comprehensive report.
- Add `#lookup` prompt to do a quick web search.

## 2026-11-04 v0.19.0

- Add branch + merge commit lifecycle script for git in default `jinn.toml`.
- Yanking now displays a status bar message.
  - Yanking a session ID now uses the status bar instead of a popup.
- Audio thread is now fed correctly sized audio chunks to prevent a decoding crash.

## 2026-11-03 v0.18.0

- Add "applet" feature.

## 2026-11-03 v0.17.0

- Canceling a long-running tool call now properly terminates the call + changes the session state.
- Add "interrupt" mode to `tell_session` tool. This uses the steering buffer to deliver a message quickly instead of waiting for turn end.
- Persona picker + sidebar will now always stay synced.
- Creating new sessions will always inherit the persona of the most recent active session.
- Add dictation via `<M-i>` keybind (disabled by default). Currently `parakeet-tdt-06b-v2` is supported.
  - Add CLI command `jinn dictation list-devices` to list available audio capture devices for dictation.
  - Add CLI command `jinn fetch dictation-model` to download `parakeet-tdt-06b-v2`
  - Dictation model will download automatically if dictation is enabled.
- Add basic remote messaging functionality (also `curl` accessible, see below).
  - `jinn remote instances` lists running `jinn` instances
  - `jinn remote send` sends a message to a running `jinn` session. Defaults to the most recently opened instance.
    - A session ID to receive the message is required. Use existing `y` keybind to copy a session ID for use with `jinn remote send`.

### Dictation

Enabling dictation and available configuration options.

```toml
[dictation]
enabled = true
model = "parakeet-tdt-0.6b-v2"
noise_reduction = true
# There are many other options for adjusting noise thresholds and segmentation lengths.
# Documentation is in the default jinn.toml file. Run `jinn config init sample.toml`
# to create a default TOML if you want to see everything.
```

### Remote Messaging

Remote messaging is currently fire-and-forget. More functionality will be added over time.

```bash
$ jinn remote instances
PID      PORT   STARTED              CWD
1953660  36913  2026-11-03T07:40:25Z /home/jayson_nvme/500g/buildcache/jinn

curl http://127.0.0.1:36913/health
# {"pid":1953660,"version":"1.16.0","port":36913}

curl http://127.0.0.1:36913/sessions
# {"sessions":[{"id":"01a1a05a-f0f3-77d6-8521-b48c3e420f40","title":null,"phase":"idle","bot":false}]}

curl -X POST http://127.0.0.1:36913/send \
  -H 'Content-Type: application/json' \
  -d '{"session_id":"01a1a05a-f0f3-77d6-8521-b48c3e420f40","text":"hello via curl"}'
# {"status":"queued","session_id":"01a1a05a-…","fell_back":false}

curl -X POST http://127.0.0.1:36913/send -H 'Content-Type: application/json' \
  -d '{"session_id":"01a1a05a-…","text":"steer try","mode":"steer"}'
# {"status":"queued","session_id":"01a1a05a-…","fell_back":true}   ← idle target
# {"status":"steered","session_id":"01a1a05a-…","fell_back":false} ← busy target


# Send a message to the first session
PORT=$(jinn remote instances | awk 'NR==2{print $2}')
SESS=$(curl -s http://127.0.0.1:$PORT/sessions | jq -r '.sessions[0].id')
curl -s -X POST http://127.0.0.1:$PORT/send -H 'Content-Type: application/json' \
  -d "{\"session_id\":\"$SESS\",\"text\":\"build finished\"}"
```

## 2026-11-01 v1.16.0

- Renamed `load_attendant` to `load_bot`
- `load_bot` now accepts a bot config inline w/o require a file write
- Changes to `learning-tutor`
  - It now spawns a research bot in the background to help gather data for teaching
  - It might ask 1-2 intake/grounding questions before starting
  - It now generates and dynamically updates a curriculum file
  - All responses get logged to build a learner profile which should (hopefully) keep the model aware of the learner's strengths/weaknesses.

## 2026-11-01 v1.15.0

- Add a metrics script to `canvas` injection which reports interactions back to the agent.
  - Metrics are created specifically for the created `canvas` so the agent understands how the user is interacting with the page. For example, the agent may generate a multiple choice quiz and the choices made by the user can be reported back.
  - No metrics are sent to any third parties. Everything captured is reported back to the agent is visible and only shown when you send a message to the agent after interacting with the `canvas`.

## 2026-10-31 v1.14.0

- `jinn` now ships several JavaScript packages for making interactive and visual web pages.
  - The `canvas` tool starts a server to serve the canvas page with live reload.
  - The `canvas` skill provides general instructions on when and how to use the `canvas`.
- (dev): upgrade to `trouper` v0.14.0
- Fix: Stream errors now change the session state from streaming to idle
- `y` (yank session ID) now works in the Library section
- `i` (focus then enter Insert mode) now works in the Library section
- It should no longer be possible to have an empty session list in the sidebar
- Fix: `ESC ESC` behavior broke in v1.10.0 and has been restored.
  - `ESC ESC` drains queue+steering buffer into the chat input box.
- Bundled resources now self-update on launch: missing and outdated files are installed automatically. Edited files are detected and left untouched.
  - `jinn install` now only seeds missing config files. `--force` is replaced by `--builtins`, which overwrites local edits with the shipped versions.
  - Migration: existing users should run `jinn install --builtins` once to enable automatic update of all resource files.

## 2026-10-29 v1.13.0

- The chat entry metadata popup now displays the context size of a chat entry and how much is actually in context.
- "OpenRouter Model Search" popup renamed to "OpenRouter Model Market"
- Fix bug 21.
  - (Dev notes): now using a single serialization point for turn management.
- `--log-file`, and `--dump-requests` now accept both relative and absolute paths.
- Fix: OpenRouter Model Market now reports `LAT p50` and `TP p50` on the endpoint page.
  - Some endpoints don't have this data, so will still report `-`
  - Endpoint `LAT p50` and `TP p50` data after this update will NOT be shown for existing users until the model cache expires (7 days)
    - To force an update, you'll need to manually refresh model data using `<c-r>` in the Model Market popup, OR delete `~/.cache/jinn/openrouter/models.json`
- Enable incremental vacuum operation to database. Migration might take a long time at first run.
- Loosen `no-shutdown` stream rule. It should not trigger as often now.
- `jinn` logfile now caps at 10k lines, cleaned up at startup.
- Add `jinn.toml` configuration to delete old sessions. Default behavior is to never delete anything.

```toml
[maintenance]
# > Deletes session trees idle longer than this.
# >
# > Format: <number><unit> — a whole number followed by a unit suffix:
# >
# >   m  minutes      30m  = 30 minutes
# >   h  hours        24h  = 1 day
# >   d  days         90d  = 3 months
# >   w  weeks        2w   = 2 weeks
# >
# > A tree is deleted only when EVERY member is archived, not in the
# > Library, and idle past the threshold. Commented out = never delete.
session_retention = "90d"
```

## 2026-10-28 v1.12.0

- Session picker fuzzy search now sorts by score.
- `#approve-plan` prompt no longer requires a _verbatim_ copy of the decision ledger. This should fix the issue where an agent refuses to amend the ledger even after human approval to do so.
- Pinning a tool call/result chunk now only displays the tool result in the sidebar. This reduces the noise from pinning saved plans and skill loads.
- Add new `builtin-prompts.md` to `jinn-usage` skill that explains how to use the builtin prompts.
- Add new "Library" sidebar section that acts as a way to bookmark sessions.
  - `L` key moves a session to/from the Library
- The chat entry audit popup (`a` in chat history view) now shows the model + routing configuration that generated the response.
  - This was motivated by OpenRouter's "auto" routing strategy so you can see which model was used.
- The estimated context used by various subsystems is now displayed in pickers.
  - All pickers: if an entry is disabled (has an "x"), then the context used is 0 (except for loaded skills). If an entry is enabled (checkmark), then there is inherently some amount of context used (detailed below).
  - Skills: "list" and "loaded" context usage. "list" includes names + descriptions. "loaded" counts context used when the skill body is loaded into the chat.
  - MCP: context used by _strictly_ for advertising the existence of the MCP server. MCP tools are _not_ included.
  - Tools: includes names, schemas, descriptions, guidelines. This _includes_ MCP tooling.
- Big attendant overhaul:
  - "Attendants" renamed to "Bots"
  - Old attendant configuration values should still import fine
  - Bots can be created and run as standalone sessions
  - `b` in session sidebar: Add new bot to session
  - `B` in session sidebar: Create new standalone bot
  - `R` (rerun) changed to `G` (go)
  - `R` now resets the bot's context
  - Picker keybind changed from `<leader>sa` to `<leader>sb`
  - `<c-enter>` in bot picker creates the bot in it's own session (`<c-a>` and `<enter>` keybinds unchanged)
  - The replacement tokens for bot seed messages has changed:
    - `<parent_id>`: The ID of the parent session (if any)
    - `<prior_report>`: The previous `conclude` value for the bot
  - Manual `jinn.toml` update will be needed. Recommend changing `seed_template` on the two builtins (`gap-check` and `auto-nudge`) to:
    - `seed_template = "The parent session's id is <parent_id>. The previous run of this bot reported: <prior_report>."`

## 2026-10-22 v1.11.2

- Test suite now passes on Windows.

## 2026-10-22 v1.11.1

- Update `marked-path` to 0.5.0.

## 2026-10-22 v1.11.0

- Fix `git` lifecycle script in `autodev` workflow.
- Add `image` crate to convert BMP & TIFF images for image models. Shelling out `imagemagick` is now a fallback.

## 2026-10-22 v1.10.2

- Add `read_image` tool so image-capable models can view images. (Previously images could only be read via user providing an `@path` shortcut).
- (dev) Switch `Path` types to `MarkedPath`
- `stream_rules` `project` values are now whole-path anchored globs with no single-segment fallback.
  - `project` entries that are not valid globs will hard-error on `jinn` startup.
  - If you used a single term like `foo`, convert to:
    - `**/foo/**`: `foo` at any depth; applies in `foo` itself and everything below it, or
    - `**/foo`: `foo` at any depth; applies only when the session runs in `foo` itself, or
    - `/path/to/foo` (add `/**` for its subdirectories): an absolute path instead of a depth search.
- Add custom path for `bash` (see snippet below)

```toml
[shell]
# > Absolute path to the POSIX shell jinn runs commands through.
# > On Windows this should be a Git Bash (or MSYS2/Cygwin) `bash.exe`.
# > Leave unset to auto-detect Git Bash at the standard install locations.
# > There is deliberately no WSL fallback: a WSL shell builds Linux binaries
# > in a VM, invisible to jinn's Windows process handling. For Linux/Mac users,
# > recommend leaving commented out unless you want a custom shell. Note that the
# > `bash` tool expects (and has guidance for) the bash shell, so you will
# > get increased tool call errors using something like `zsh` or `fish`.
# > You can use forward slashes or backslashes. Both will convert to a path.
# > Triple quoting is to avoid having to escape Windows backslashes in paths.
bash_path = '''C:\Program Files\Git\bin\bash.exe'''

# > Absolute path to the PowerShell executable the `powershell` tool runs
# > through. Leave unset to auto-detect, preferring PowerShell 7 (`pwsh`)
# > over Windows PowerShell 5.1 (`powershell.exe`). Note that the `powershell`
# > tool is gated to Windows only.
# > You can use forward slashes or backslashes. Both will convert to a path.
# > Triple quoting is to avoid having to escape Windows backslashes in paths.
powershell_path = '''C:\Program Files\PowerShell\7\pwsh.exe'''
```

## 2026-10-19 v1.9.2

- Fix: OpenRouter Model Market `refresh` functionality now re-fetches OpenRouter models in addition to ECI data.

## 2026-10-18 v1.9.1

- Update git worktree lifecycle script so it handles symlinks better.
- `autodev` workflow implementors should get started faster with less exploration.
- `micro-task-loop` skill should respect the code check/test cadence specified in the plan.
- Add `overgraph` graph+vector database MCP. Use the below snippet to make it available in your MCP list.

```toml
[mcp.overgraph]
command = "<jinn>"
args = ["mcp", "overgraph"]
singleton = true
auto_enable = false
```

## 2026-10-16 v1.8.2

- `stream_rules` now respect `project` key.

## 2026-10-16 v1.8.1

- Use actual dashes in OpenRouter popup.

## 2026-10-16 v1.8.0

- These stream rule violations should now trigger less often:
  - no-interactive-editor
  - no-interactive-pater
  - no-tail-follow
  - no-interactive-dbg
  - no-interactive-fossil-stash
- The cursor on pickers is now clamped to the picker view area (previously the cursor could scroll out of the picker area).
- Multi-pane pickers now clamp the viewport when scrolling long content (previously it was possible to scroll content out of the picker area).
- Add `set_name` arg to `load_attendant` tool so attendants can be named at spawn time.
- Add OpenRouter model picker.
- Many changes to `autdev` workflow. Should use less tokens and name implementors.

## 2026-10-15 v1.7.0

- Entire session trees can now be loaded using `<c-enter>` keybind in the session picker.
- Add `tell_session` tool for intersession communication.
  - Intersession messages now use a dark lavender color with standard white text + Markdown rendering.
- Added keybind `y` (yank session ID) to session sidebar section.
  - Use this to initiate ad-hoc intersession messaging or for session searches.
- Update `workflows` skill. It should now make more reliable workflows.
- Add `autodev` workflow. See README for details.
- `<leader>sx` can be used to disable/enable stream rules via picker.
  - Stream rule status is saved under `[stream_rules] disabled_rules = ["foo", ...]` in `jinn.toml`
- Workflow picker now supports "load in _current_ session" (`<enter>`) and "load in _new_ session" (`<c-enter>`).
- Session previews now show statistics in the status line.
- `task` tool renamed to `spawn_subagent`
  - Impacted docs/skills also updated.
- `phased-task-loop` skill removed. Superseded by `#goal` prompt and `autodev` workflow.
- Add `fossil stash` stream rule to block agents from incorrect stash usage.
- Test suite is now green on Windows (contributed by @crustyrustacean)
- Bugfix: lifecycle arg ordering can now change between startup and shutdown (previously the args had to be in the same order, causing confusing bugs triggered by incorrect substitution).
- Bugfix: `k` keybind will now properly transition from the Attendants section to the Persona section in the sidebar.

## 2026-10-13 v1.6.2

- Stream rules will no longer trigger prematurely.

## 2026-10-13 v1.6.1

- Remove unused `slate` path dependency.

## 2026-10-10 v1.6.0

- Add `capabilities_*` tools which allow `jinn` to enable/disable tools/skills/MCP servers when prompted.
- Change "tool call failure watchdog" trigger condition from 4 to 6.
- Add `stream_rules.toml` file, installed by default with `jinn install`.
  - Existing stream rules in `jinn.toml` will continue to work and are appended to the `stream_rules.toml` list.
- Add new `workflow` skill + picker (`<leader>sw`).
  - Workflows are a fancy way to create repeatable workflows. `jinn` can manage them completely, just ask it to make a workflow.
- Add `singleton` flag to `local_http` configured MCP servers. Setting to `true` will spawn only 1 instance of the MCP server and all sessions will share the connection.
- Bugfix: pasting text with newlines into the chat input box will no longer convert them to the letter `j`.
- Bugfix: `stream_rule` watchdog now properly manages the tracking window on successful tool calls. It should no longer terminate sessions prematurely.
- Batched tool calls for `edit`, `write`, and `save_plan` are now serialized, preventing concurrent write errors.
- Agents can now set a specific provider+model combo when spawning a subagent.
  - The agent must be _explicitly told_ to use a custom model. This is to reduce the chance of accidentally incurring additional charges.

## 2026-10-05 v1.5.0

- Display bug fix from v1.4.0 applied generically so all tool calls should display properly.
- Canceling via ESC ESC should now work properly under all circumstances.
- Remove `command_policy` and replaced with `stream_rules`. The new rules can trigger on anything instead of just tool calls.

```toml
# old
[[projects]]
path = "/project/path"
command_policy = [{ pattern = 'cargo\s+(test|t)\b.*\s-p\b', message = "Do not run tests on individual packages. Use `just test` or `cargo test --workspace` as indicated in AGENTS.md." }]

# new
[[stream_rules.entry]]
name = 'no-bare-find-home'
description = 'a bare find at the home root walks everything'

# trigger condition
conditions = ['\bfind\s+~(\s|$)']

# where to apply (text, thinking, tool)
scopes = ['tool:bash']

# what to do when condition is met.
# Default behavior interrupts the stream.
# `fail_tool` will cause the interrupted tool call to be failed (only applies
# for tool calls).
on_trigger = 'fail_tool'

# message sent to LLM
body = 'A bare find at the home root walks your entire home directory, including caches, build trees, and dotfile folders. Search a bounded path instead: find under the project directory with `-name`, or use `rg --files -g <glob>`. If you truly need a home-wide search, scope it with `-maxdepth` and prune build directories.'

# optional project-specific rule
project = "/glob/here"
```

## 2026-10-02 v1.4.0

- Fix display bug with `write` tool. It should now display immediately as tokens stream in.
- Attendants can now be canceled from an idle session.

## 2026-10-02 v1.3.0

- Agents should be less likely to use the `interactive_term` `max_duration_seconds` parameter as a sleep function.
- Paste now works properly across all input boxes.
- Attendant model configuration can now be edited in the property panel.
- Add work timer to session that shows total wall time that a session was processing.
  - Aggregate wall time is calculated and deduplicated across the entire tree, so it shows the total wall time for the whole tree, _not_ the sum of the individual sessions.
- Bugfix: Attendants can now re-trigger infinitely.
- Bugfix: Stall watchdog broke in the v1 migration and has been fixed.
- Improved rendering performance while streaming formatted LLM responses containing code blocks.
- Attendant picker UX changes:
  - `<c-a>` keybind will attach an attendant and keep the picker open
  - `<enter>` now keeps the current session focused instead of switching to the attendant

## 2026-09-30 v1.2.1

- Embedded resources meant to ship in v1.2.0 are now included.
  - Changed internal architecture to embed by directory instead of individual files.

## 2026-09-30 v1.2.0

- OpenRouter endpoint selection is now persisted automatically to `providers.toml`.
- Bugfix: `gci` now works when a pinned entry is selected.
- Session preview will no longer obscure the session selection cursor on small terminals.
- Session preview border is now colorized based on session type:
  - Regular session: gray
  - Subagent: purple
  - Attendant: pink
- Subagent and attendant sessions now display a colored indicator in the bottom right corner of the chat history section.
- The sidebar selection cursor now spans the entire width of the sidebar
- Canceling a session now recursively cancels child subagents and attendants.
  - The cascade skips child _forks_ under the assumption that forked sessions are now operating independently.
- Sessions that are cancelled or end in an error use a red background in the sidebar instead of a red foreground.
- Add attendants. See README for details.
- Add new builtin prompts:
  - `diverge`: find new approaches to a problem
  - `rank`: determine which is best from a set
  - `judge`: determine if one thing is any good
  - `falsify`: find the ways something goes wrong
- `jinn.toml` now supports allow or deny list for tools and skills, replacing the `disabled` key:

```toml
[tools]
# NO LONGER WORKS!
# disabled = ["..."]

# "deny" mode works the same as the previous "disabled" key. The `grep` tool will be disabled in all new sessions.
tool_filter = { mode = "deny", names = ["grep"] }

[skills]
# "allow" mode is an allow list. All tools are disabled except for the ones listed
skill_filter = { mode = "allow", names = ["read"] }
```

## 2026-09-27 v1.1.2

- Add a new "extending jinn" document. You should now be able to ask `jinn` to configure and extend itself.
  - There isn't a large customization surface, but the agent should be able to guide you to a solution.

## 2026-09-27 v1.1.1

- Todo tooling completely changed to reduce context tool block size and to more closely align with existing Claude + Codex tools.
  - `todo_set_list`: rewrites the entire todo list. Added a bunch of aliases for task states.
  - `todo_set_phase`: rewrites a single phase. Added a bunch of aliases for task states.
  - `todo_get_list`: returns the entire todo list
- Task loop skills reference `todo_*` tools generically instead of by exact name.
- The `#approve-plan` prompt should produce more detailed todo lists.
- The `RECORD.md` template has been updated, so records should be more durable across changes. This change shipped in the `#plan` prompt.
- Added a new `jinn-usage` skill.
  - This enables the agent to answer meta-questions about `jinn` usage and configuration. `jinn` should now be able to edit it's configuration on your behalf.
- Remove `jinn-plugin` skill. It will need to be manually removed from your `~/.agent/skills` directory.
- `interactive_*` family of tools and related keybinds now use session IDs instead of relying on current UI state.
  - Fix: now impossible to send keystrokes to the wrong interactive session
  - Fix: agent `interactive_*` invocations now go to the correct sessions even when forked
- Added guidelines to `interactive_term` instructing agents not to redirect it's output.
- The `#gap-analysis` prompt should produce more concise reports.
- Remove `anchor_shield` context worker.
- Add `protect_latest` option for the `[auto_prune.todo]` context worker. Setting to `true` (default) will keep the latest `todo_*` tool result in context indefinitely and should help keep agents on task.
- Fix context undercounting bug in status bar.
  - This only impacts the `<percent>/<total>` (`5%/1M`) display. It was not counting tool results nor system prompts which could lead to 10%+ undercounting.
  - Count now includes tool results, tool guidelines, tool schemas.
- Steering/queue ordering behaves as intended.
  - Previously the queue buffer would get dumped at the end of a turn even if there were messages in the steering buffer. This would occur in situations where both the queue buffer and steering buffer had messages, but the agent was already on their last message (hence no time to "steer" it). Now, anything in the steering buffer gets dumped first regardless of the state of the agent turn.
- `task` (subagent) tool changes:
  - Updated instructions to encourage concurrent sessions and discourage individual sessions.
  - Todo list no longer longer propagates subagent sessions.
  - `max_duration_seconds` is no longer presented to the model, but will still be accepted and applied if provided. This change was made because its not always clear how long a subagent task will take, and ending it prematurely throws away all the work.
- Active sessions are now progressively loaded and a spinner was added to the sidebar to indicate when sessions are loading.
- Arrows keys + a few non-printable keys now work properly in interactive terms.
  - `jinn` used codes that didn't match TERMINFO, so some applications wouldn't properly register non-printable keys.
- Overall performance improvement on Markdown rendering.
  - Chat log, session previews, and skill picker rendering is faster and uses significantly less memory.
  - There is no longer UI stuttering on gigantic sessions.
- There are now spinners while a session is being loaded.
- The sidebar is now presented as one large scrollable area that keeps the cursor bounded.
  - Removed the scrolling capability of the sessions since now the entire sidebar scrolls.
- The `jinn.toml` file was restructured dramatically. Recommend moving your existing `jinn.toml` to `jinn.toml.bak` and then running `jinn install` to get a new version.
- Initial application loading responsiveness has been improved.
- Session archival operation is now visualized in the sidebar by a gray background and distinct spinner.
- Added a new `--config` flag to load a specific `jinn.toml` file.
  - Passing `--config` to `jinn config init` will initialize the template to the provided path instead of `<config dir>/jinn`
- Add new `goal` prompt that autonomously works towards the planned goal, working similarly to the `plan` prompt. See the README for usage instructions.
- Add `/export [path]` command to export a chat.
  - Formats supported: `html`, `md`
- Dashboard changes:
  - Scrolling now pivots around the cursor
  - Actors are sorted by status and by notes
  - Notes are colorized based on severity

- These plugins were moved into the core in preparation for 1.0 release. They are now unused and will remain on-disk unless you manually delete them. Please see the next section on plugin-related TOML configuration changes.
  - Deleted `persona-loader`
  - Deleted `theme-loader`
  - Deleted `stall-watchdog`
  - Deleted `tool-call-watchdog`
  - Deleted `url-citations`

### TOML plugin-specific configuration changes

**theme-loader** is now always active. The TOML configuration is now ignored and should be deleted:

```toml
# (DELETE THIS)
[plugin.theme-loader]
wasm = "theme-loader.wasm"
enabled = true
```

**persona-loader** is now always active. The TOML configuration is now ignored and should be deleted:

```toml
# (DELETE THIS)
[plugin.persona-loader]
wasm = "persona-loader.wasm"
enabled = true
```

**stall-watchdog** is now always active. The TOML configuration CHANGED:

```toml
# (DELETE THIS)
[plugin.stall-watchdog]
wasm = "stall-watchdog.wasm"
enabled = true

# (USE THIS NOW)
[stall_watchdog]        # behavior config now lives here
# amount of time to wait for a response from a provider before restarting the stream
timeout_secs = 60
# number of restarts before aborting the stream
max_restarts = 3
```

**tool-call-watchdog** is now always active. The TOML configuration CHANGED:

```toml
# (DELETE THIS)
[plugin.tool-call-watchdog]
wasm = "tool-call-watchdog.wasm"
enabled = true

# (USE THIS NOW)
[tool_call_watchdog]    # behavior config now lives here
# stream will be terminated if there are this many tool call failures in a short window of time
max_failures = 4
```

**url-citations** is now always active. The TOML configuration is now ignored and should be deleted:

```toml
# (DELETE THIS)
[plugin.url-citations]
wasm = "url-citations.wasm"
enabled = true
```

## 2026-09-13 v0.118.0

- Fix build dependency error (`trouper` was not published to crates.io).
- Planning prompt updated to better accommodate absence of a RECORD.md file.
- Add project-level `bash` command blocking via regex.

### `bash` command blocking

Project-specific command blocks (`bash` only) can now be configured via `jinn.toml`:

```toml
[[projects]]
path = "/mnt/zed/repos/jinn"
command_policy = [{ pattern = 'cargo\s+(test|t)\b.*\s-p\b', message = "Do not run tests on individual packages. Use `just test` or `cargo test --workspace` as indicated in AGENTS.md." }]
```

Any `bash` command that matches the pattern will immediately fail and the `message` will be returned to the agent. Note that this feature makes _no effort_ to detect circumvention techniques. It's just a regex.

## 2026-09-13 v0.117.0

- Report app name/id to OpenRouter.
- Fix: `task` tool is now available in forked sessions at any depth and is automatically disabled for subagent sessions (unbound subagent storms are still impossible). Manually forking a subagent session re-activates the `task` tool automatically.
  - The assumption here is that a manual session fork means that the user wants to continue working with the session as if it were a normal session and therefore they probably want access to the `task` tool to spawn more subagents.
- Removed `session_query` tool and replaced with two new session searching tools:
  - `session_search`: searches all sessions by content
  - `session_fetch`: reads specific entries from a session; defaults to current session
- Added FTS indexing to support `session_search` tool. Initial indexing could take anywhere from several minutes to a half hour+ depending on number of sessions and their size.
  - Indexing status is displayed on the dashboard.
  - Indexes are large so expect database size to increase by 2x-2.5x.
  - Session search will work in a degraded state until initial indexing is complete. After that, indexes should only lag by about 10 seconds from when entries land in the chat history.
- Startup performance characteristics have changed. `jinn` should startup faster overall.
  - Already applied migrations are now skipped. Migrations get reported at startup as they are applied.
  - WASM plugin compilation is now cached. Plugins will only get compiled _once_ at startup instead of on every startup.
- Shutdown performance characteristics have changed. Shutdowns should now be immediate on average.
  - Shutting down immediately after startup has a minor slowdown. This is a known issue.
  - Shutting down during a large write has a minor slowdown (like in the middle of saving a large FTS index). This is unavoidable.
- Traces should be less noisy.
- Traces now are colorless by default since they log to files. Use `--trace-color` to re-enable colored traces.
- `-v` semantics have changed and it now manipulates `RUST_LOG`. Set `RUST_LOG=...` directly to override the new behavior.
  - `-v` now controls only the verbosity of `jinn_*` crates.
  - Third-party crates will now only display `WARN` and `ERROR` traces unless `-q` is passed.
- Use bundled SQLite3 on Windows. Should resolve issues when building from source on Windows.
- Precompiled Windows artifact will now be shipped with every version update.

## 2026-09-09 v0.116.1

- Change default "sources" section highlight to light blue.
- Reduce verbose subcommand help for `jinn install`

## 2026-09-09 v0.116.0

- Highlight "sources" section when the results of a web search or web fetch come in.

## 2026-09-02 v0.115.1

- Number of pruned token display from v0.115.0 now persists across restarts and session reloads.

## 2026-09-01 v0.115.0

- Add "research" prompt. Similar to the planning prompt: use `#research <the thing you want to research>` and the agent will guide you through it. Recommend using a third-party search service via MCP to avoid automated blocking.
- Session picker now shows tree relationships by titles (same format as the session sidebar)
- Fix stall restart handling. Should now properly restart a stream.
- Add total number of tokens pruned to the Quake bar session status area.
- Subagents now inherit a copy of the parent task list. The task lists are distinct, so changes will not impact child/parent sessions.
- Subagent sessions can now also be accessed straight from the tool call+tool result chat entry.
- Subagent invocations now use purple in the chat history.
- Update "gap-analysis" prompt to provide a list of recommendations.
- A previous change introduced `project` as an alias for `projects` in `jinn.toml`, which caused duplicate key errors. This has been fixed. The correct key for project configuration is `projects`.

## 2026-08-31 v0.114.0

- Add project + date info to session picker
- Remove experimental task reminder
- Remove experimental "todo auto steer"
- Remove customized linker config for Linux builds
- Change default pruner accumulation threshold to 150k
- `jinn install --force` will no longer overwrite `jinn.toml`
- URL sources are now collapsed by default. Press `e` keybind to toggle collapsed/expanded citations.
- (Dev note): `jinn.toml` configuration round-trip tests now use hard-coded values instead of defaults. This allows updating the values of default `jinn.toml` without causing test failures.

## 2026-08-29 v0.113.0

- Add `A` sidebar keybind to archive selected session and all of it's children.
- Add `X` sidebar keybind to teardown selected session and then archive all of it's children.
- Make archive/teardown confirmation banners use consistent wording.
- Add `micro-task-loop` skill for straightforward tasks.
- Add tool-call failure watchdog plugin.
- Move stalled stream detection to plugin.
  - Fixes issue where stall detection would trigger on long-running tool calls.
- Add subagents/spawnable subtasks.
- Add interactive TUI app driver.
- (Experimental) Add task list reminder; disabled by default.

### Stall detection

Stall detection starts a timer when sending a request to a provider which resets whenever tokens are received. If the provider doesn't send tokens for a configured amount of time, then the plugin will trigger a stream restart.

Stall detection can be enabled + configured in `jinn.toml`:

```toml
[plugin.stall-watchdog]
enabled = true
wasm = "stall-watchdog.wasm"
config = { max_restarts = 3, timeout_secs = 30}
```

### Tool call watchdog

This is a plugin that tracks how many tool calls have failed and automatically stops a session if a threshold is reached.

```toml
[plugin.tool-call-watchdog]
enabled = true
wasm = "tool-call-watchdog.wasm"
config.max_failures = 4
```

It uses a simple accumulator that increases by 1 on every tool call failure, and decreases by 1 on every tool call success. Once `max_failures` is reached, it will stop the session and reset to 0.

### Subagents

Subagents can be spawned using a new `task` tool and will appear in _purple text_ as a child session in the sidebar. The max depth is set to 1 prevent runaway cascading subagents.

Subagent sessions are regular sessions that you can load to view their progress, steer, or cancel whenever desired. Once the subagent session returns to an IDLE state, the last message in the session (regardless of what it is) is sent back to the parent as a tool result. This makes it impossible to introduce a broken program state by manually working with a subagent since it's just a parent session calling a tool and waiting for the result.

### Interactive TUI app driver

New tools make interactive terminal applications available to agents. Ask an agent to run an app "interactively" in order to launch in an interactive context. One app per session is supported (use subagents for multiple apps).

When an interactive application is running, there will be a green box displayed in the session sidebar. Interactive apps run on dedicated tasks continuously until they either exit or are replaced with a different interactive app. It's possible for you to manually work with the interactive app whenever you want. Note that an interactive app only supports one input stream at a time. If you are working with an interactive application and the agent tries to send keystrokes, the tool call will fail and the agent will be instructed to wait for you to finish.

Keybinds:

- `<m-t>`: toggle app display
- `<c-g>`: toggle app control
- `y`: yank a screenshot of the application
- `I`: send a screenshot to the agent

The key to toggle input capture for the app can be defined in `jinn.toml`:

```toml
[interactive_term]
control_toggle_key = "<m-g>"    # alt+g
```

## 2026-08-27 v0.112.1

- Add better Windows support (contributor: Jeff Mitchell <crusty.rustacean@gmail.com>)
  - Fix Kitty keyboard startup failure
  - Git Bash resolution
  - Browser version probe

## 2026-08-27 v0.112.0

- Add keybind `gci` in normal mode to "isolate" the selected chat entry.
  - The motivating use-case for this is planning -> isolate the approved plan -> implement with fresh context to maintain lifecycle.
- Changed context assembly order for system prompt.

## 2026-08-27 v0.111.0

- Add user filter for Discord bot usage. The bot will only respond to users listed in the TOML.
  - This is a minimal implementation, there is no role filtering or allow-all.

```toml
# jinn.toml
[discord]
enabled = true              # Whether the Discord bot is active.
guild_id = "123"            # Discord guild (server) ID the bot operates in.
forum_channel = "456"       # Forum channel where the bot creates session threads.
authorized_users = ["789"]  # Users allowed to interact with the bot.
```

## 2026-08-26 v0.110.0

- Move citation tracking into plugin.
  - Add support for tracking citations via ZAI `web-search-prime` MCP tool
  - Add support for tracking citations using `web-search` + `web-fetch` tool
  - Add support for tracking citations using `openrouter:web-search` tool
- Disabling an MCP server now removes it's associated tools from the session tool listing.
- Add plugin status screen under `<leader>sP`.
- Cache indicator is now colorized based on cache hit rate.
  - <90%: red
  - 90%-94%: yellow
  - 95%+: green
- Configuration update for to allow adjustment of default tools + skills + MCP servers for sessions.
- MCP servers can now use custom headers.

### TOML Config Update

The behavior of tools and skills is "enable everything" by default for every session. Configuration options have been added to disable specific tools and skills. These apply to all new sessions.

All MCP servers are disabled by default. There is now an additional `auto_enable` flag on the MCP server configuration block which will start the MCP server on every new session.

```toml
# list tools to be disabled by default
disabled_tools = ["web-search", "web-fetch", "openrouter:web_search"]

# list skills to be disabled by default
disabled_skills = ["foo", "bar"]

# MCP autostart example
[mcp_server.parallel-search]
transport = "remote_http"
url = "https://search.parallel.ai/mcp"
# Defaults to false, but when true: MCP server will start up on every session
auto_enable = true
```

### MCP Custom Headers

Many remote MCP servers require an API key. `jinn` now supports adding custom headers with environment variable token substitution.

```toml
[mcp_server.web-search-prime]
transport = "remote_http"
url = "https://api.z.ai/api/mcp/web_search_prime/mcp"

# Headers specified in another block
[mcp_server.web-search-prime.headers]
# `${FOO}` expands to an environment variable named FOO
Authorization = "Bearer ${ZAI_API_KEY}"
```

## 2026-08-25 v0.109.0

- Group tool calls atomically to prevent malformed chat history construction.
  - A side-effect of this change is that pins and context exclusion now operate on multiple entries as a group.

## 2026-08-20 v0.108.4

- Add filters to prevent invalid message sequencing being sent to providers.

## 2026-08-20 v0.108.3

- Switched tools + skills backing data to a `BTreeMap` to prevent future cache issues.

## 2026-08-19 v0.108.2

- Skill construction no longer busts cache.

## 2026-08-18 v0.108.1

- Tool construction no longer busts cache.

## 2026-08-18 v0.108.0

- `jinn install` now installs builtin plugins
- Removed hashline implementation.
- Updated read/write/edit tools to use more common harness schemas and tool descriptions.

## 2026-08-17 v0.107.0

- `jinn` will immediately exit on startup if `jinn.toml` or `providers.toml` is malformed.
- Yanking from chat history tool results will now return a complete JSON object instead of the displayed text. This is to enable piping into `jq` for processing.
- Bugfix: Tool output should no longer leak and overwrite the TUI.
- Experimental plugin system added. Plugins are written in Rust and compiled to WASM. See the jinn-plugin skill for more information.

## 2026-08-15 v0.106.0

- Add `[[providers.model_info]]` tables to `providers.toml`: per-model `context_length`, `input_modalities`, and `extra_body` overrides. Hand-authored values take precedence over API-discovered data and models.dev. Models that are only listed in `providers.toml` (never discovered) now appear in the model cache, so the status bar, compaction gate, and attachment gate resolve them; `input_modalities = ["text", "image"]` marks a local model vision-capable.
- Update learning-tutor persona.
- Skill preview rendering now uses a shared cache across all sessions.
- **Breaking:** `providers.toml` providers are now map-keyed tables (`[providers.<name>]`) instead of `[[providers]]` array-of-tables.

### Map-Keyed Providers

Nested tables are now part of the key path, so a nested table's provider is self-describing: `[providers.zai.extra_body]` and `[[providers.zai.model_info]]` unambiguously belong to zai instead of relying on which `[[providers]]` block came before them. Duplicate provider names are now rejected by TOML itself, and file order carries no meaning. Two things to know when converting an existing file: dotted names like `llama.cpp` are no longer valid as table keys (rename to something dot-free, e.g. `llamacpp`), and legacy files fail to load with an error naming the new syntax — the conversion is renaming each block header to `[providers.<its name>]` and deleting the `name =` key inside it.

```toml
# example
[providers.llamacpp]
backend = "openai"
requires_key = false
base_url = "http://127.0.0.1:8089/v1"
models = [
    "/path/to/model.gguf",
    "/foo/bar.gguf
]

[[providers.llamacpp.model_info]]
id = "/path/to/model.gguf"
context_length = 96000
input_modalities = ["text", "image"]

# the `bar.gguf` model is not listed, so it gets application defaults (unknown context + text-only modality)
```

## 2026-08-07 v0.105.0

- Add `F` keybind in Normal mode to create a _new_ session from an existing User or Assistant message _without_ existing history. Only the selected message will be present in the new session. The new session is not counted as a fork of the previous session since no history is preserved.
- Add `--dump-requests` debugging flag to get raw output of everything sent to a provider.
- Migrations should no longer fail if interrupted.
- Migrations performance improvement (single transaction).

## 2026-08-03 v0.104.1

- Simpler MCP configuration + added MCP configuration example

## 2026-08-03 v0.104.0

- MCP server sidebar entry only shows when MCP servers are enabled. Also uses consistent padding (1 cell top + 1 cell bottom).
- Uploaded tokens indicator now uses provider-returned value, falling back to local calculation.
- Cached tokens are now displayed (w/hexagon icon) next to uploaded tokens indicator as a percentage.
- Reasoning effort is now displayed upon starting `jinn`.

### OpenRouter Provider Selection

OpenRouter endpoints can now be selected using `<leader>sE` and selection is persisted per session. When using OpenRouter it's recommended to manually select a provider in order to maximize prompt cache pricing. Default behavior is unchanged and uses your OpenRouter account configuration for endpoints.

## 2026-07-27 v0.103.0

- `@` behavior now allows sending a message if the attachment cannot be found. Missing files are highlighted in red.
- `@` popup now scrolls.

## 2026-07-25 v0.102.0

- Fix slow startup performance on `install` and `config` commands.
- Add `--force` flag to `install` command to overwrite existing files.
- Fix positioning of file selection and prompt selection popups to be word-wrap aware. They now appear directly over the cursor instead of above the input box.
- Provide base directory in context for loaded skills to help agent load reference files.
- Add MCP server support.
- "Nag" system defaults changed: 200 chat entries + disabled
- Headed Chrome/Chromium instance restarts on connection lost. This happens if a `web_fetch` or `web_search` request hasn't happened for a while.

## 2026-07-23 v0.101.0

- Add ability to load skills directly via the skill picker using `<c-l>`.
- Skills that have been loaded can no longer be disabled from the skill picker.

### New Feature: Project Record

A new "record" file can be placed at `./agents/RECORD.md` which lists out current high-level facts about the project.

The idea behind the record is that it always gets managed by a human and gets surfaced during every feature change. Humans can easily read and edit the record, and the agent has been instructed to only write approved edits to the record. The agent loads it and so gains an understanding of how things are _supposed_ to work which should (in theory) speed up codebase exploration during planning. It also helps (but doesn't eliminate) the problem of docs drifting from the actual implementation since the record gets referenced regularly.

For example, a fact might be "The database backend is SQLite so the application can be ran easily standalone" and a new feature request might be "Add Postgres support". This pre-existing fact will get surfaced during planning so the developer can be made aware of potential implications of the feature.

The implementation is prompt-based and all relevant planning and analysis prompts have been updated to support managing the record. Note that this takes slightly more tokens since extra work is being performed. But the token cost shouldn't be significant since the agent will already have the relevant code loaded into context during planning and evaluation.

Currently its just a markdown file. As I experiment with using it, it might get changed to a vector search or some other lower-context mechanism.

## 2026-07-21 v0.100.0

- New "nag" system reminds agent to use the `todo_*` tools if they haven't done so after 100 chat entries.
- Add `cargo binstall` support

## 2026-07-21 v0.97.0

- Discord integration now allows selection of lifecycle script
