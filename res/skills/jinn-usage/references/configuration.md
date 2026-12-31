# Configuration

When the user asks for behavior jinn controls via config, your job is:
**explain the mechanism → show a snippet → offer to apply it → say when
it applies (the categories below).** Edit a config file only after they
accept the offer; that choice is theirs.

## File map

| File               | Location                                 | Contents                                                                                                                                                                                                                                                                        |
| ------------------ | ---------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `jinn.toml`        | `~/.config/jinn/jinn.toml`               | User preferences: tools/skills defaults, session lifecycles, projects, MCP servers, handoff compaction, auto-prune, stream rules, web search, Discord, interactive terminal, remote surface, web UI bind (the canvas and the applets ride it), the applets kiosk launcher, shell paths, session retention, message hooks   |
| `providers.toml`   | `~/.config/jinn/providers.toml`          | Providers, API keys, base URLs, per-model metadata                                                                                                                                                                                                                              |
| themes             | `~/.config/jinn/themes/*.toml`           | Color themes (picked with `<leader>sh`)                                                                                                                                                                                                                                         |
| system templates   | `~/.config/jinn/system-templates/*.j2`   | System templates: the shape of the system prompt (`+++` frontmatter + minijinja)                                                                                                                                                                                                |
| personas           | `~/.config/jinn/personas/*.md`           | Persona templates (markdown + TOML frontmatter)                                                                                                                                                                                                                                 |
| prompts            | `~/.config/jinn/prompts/*.md`            | Prompt templates (`#name` tokens in input)                                                                                                                                                                                                                                      |
| skills             | `~/.agents/skills/*/SKILL.md`            | Agent skills (project `.agents/skills/` override same-named globals)                                                                                                                                                                                                            |
| sessions           | `~/.local/share/jinn/sessions.db`        | SQLite: sessions, history, search index (leave it to jinn)                                                                                                                                                                                                                      |
| `state.toml`       | `~/.local/state/jinn/state.toml`         | Machine-managed picks and UI state: last model, reasoning effort, decision model, system template seed, web theme. Written by pickers, never by hand; no key here is documented as a setting.                                                                                   |

`jinn.toml` is auto-created with a fully commented default on first run.
Your comments survive every save: jinn patches documents in place.
Unknown keys survive upgrades too: an older jinn accepts newer keys and
reads the rest of the file.

## What reloads, and when

**jinn watches its config.** Edits to `jinn.toml`, `providers.toml`, and
`stream_rules.toml` reload when saved. A reloaded value takes effect on
one of three schedules:

| Category                  | What it covers                                                                                                                                                                                                                                                                                                                                                                                                                                          | When the edit takes effect                                                                                                                                                                                                                  |
| --- | --- | --- |
| **Re-read at next use**   | `[tools]` timeouts & output caps, `[chat_log]`, `[context_curation.handoff_compaction]`, `[context_curation.continuation]`, `[context_curation.auto_prune]`, `[provider.request_retry]`, `[provider.web_search]`, `[ui.cwd_selector]`, `[ui.minimap]`, every `[watchdog.*]` section, `[term]` settle keys, `[maintenance]`, `[[bot.entry]]` (next picker open or bot creation), `[[session_lifecycle.script]]`, `[[project.entry]]`, `[[profile.entry]]` (next picker open), `[[hooks]]`   | immediately: these items read the config on demand, so the next tool call, compaction, or picker open uses the new value                                                                                                                    |
| **Deferred update**       | `[remote]` binds; the `[webui]` bind (next launch — it is frozen while running; the canvas and the applets ride it); `[webui] kiosk_command` (at the next kiosk open); `[discord]`; `[dictation]`; `[shell]`; `[mcp.<name>]` entries; `providers.toml` (registry, keys, models, `[[endpoint_defaults]]`); `stream_rules.toml`                                                                                                                                                                                        | when the affected piece next reconnects or rebuilds: sockets rebind, Discord applies when the bot next goes idle, dictation at the next arm, an edited MCP server entry reconnects it, provider settings apply when the next stream opens   |
| **New session only**      | `[tools].tool_filter`, `[skills].skill_filter`, the session's enabled-MCP set (`auto_enable = true`)                                                                                                                                                                                                                                                                                                                                                    | in sessions created after the edit: existing sessions keep their picker/session configuration, which is the point. A session's pickers (`<leader>st` / `<leader>sk` / `<leader>sM`) are that session's control                              |

A malformed or invalid edit is refused: the previous values stay in
effect, and the refusal appears in the chat log and on the config
dashboard row. A clean reload shows `reloaded …` on that row. A launch
with `--config <path>` makes that file the watched config.
`[term].control_toggle_key` is the one value read only at launch.

Per-session choices made in the UI (enabled tools/skills/MCP servers,
model, persona) live in the session database, and the database owns
them; the new-session-only category keeps it that way. A deleted
`[mcp.<name>]` entry leaves an already-running connection up until
session end; sessions created after the edit start with the remaining
servers.

## Offer-to-edit protocol

When the user's ask maps to a config change:

1. Name the file and section. Say what the setting does in one or two
   sentences.
2. Show a minimal snippet for their ask: values they'd actually want,
   tailored to the request.
3. Ask: _"Want me to update `~/.config/jinn/jinn.toml` for you?"_ Say
   when the change takes effect, using the categories above.
4. On acceptance, read the file first. Apply the change surgically:
   preserve comments, ordering, and unknown keys. Confirm what you changed
   and where.
5. Point at the config dashboard row: the reload lands there, or the
   refusal shows if the file broke.

If a jinn **config subcommand** exists for the ask (e.g. `jinn install`),
prefer the command over hand-editing; it's the supported path.

## Common asks → settings

**Disable a tool or skill by default**

```toml
[tools]
tool_filter = { mode = "deny", names = ["openrouter:web_search", "mcp__context7__lookup"] }

[skills]
skill_filter = { mode = "deny", names = ["svg-creator"] }
```

`mode = "deny"` blocks every name that matches and permits everything
else. `mode = "allow"` permits **only** the names that match. Patterns are
**globs** over the namespaced name: one entry covers a whole MCP server
(`mcp__github__*`). An empty `names` list in an `allow` filter authorizes
zero names; omitting the filter entirely is a different state where
everything passes.

The shipped `[tools]` filter starts with no names — a fresh session gets
every builtin — and the shipped `[skills]` filter also starts empty.

Entries are **tool names**. A builtin is its bare name
(`bash`, `save_plan`, `spawn_subagent`, `skill`, …), a provider-side tool
keeps its namespace (`openrouter:web_search`), and an MCP tool is its full
namespaced name (`mcp__<server>__<tool>`). An entry matching zero tools is
inert.

These filters are new-session-only: sessions created after the edit start
with them applied, existing sessions keep theirs. Per-session toggles
(`<leader>st`, `<leader>sk`) override and persist in the session: config
is the starting point, the session the running state. Saved bots carry
the same two keys (see `bots.md`).

**Timeouts / output caps**

```toml
[tools]
default_timeout_secs = 300       # safety ceiling for all builtin tools
max_output_lines = 2000          # what the model sees per tool call
max_output_bytes = 51200

[chat_log]
tool_entry_max_lines = 6         # how much of a tool call renders in the TUI
```

`max_output_lines` / `max_output_bytes` are optional: unset, tools get
uncapped output. The shipped default file sets 2000/51200, so shipped
installs run capped.

**Session lifecycles** (branch/worktree bootstrap; see
`sessions-and-subagents.md`)

```toml
[[session_lifecycle.script]]
name = "git worktree"
description = "Open a git worktree + branch"
setup_command = "cd <repo> && git worktree add -b <branch> ../<branch> && echo $(pwd)/<branch>"
teardown_command = "..."
```

**Curated projects** (appear in the `<leader>sp` picker):

```toml
[[project.entry]]
path = "~/code/myapp"
```

A project's own rules are stream rules (see **Stream rules** below) with
the project's path in their `project` field. Configure them alongside
every other rule, in `jinn.toml`.

**Saved bots** (`[[bot.entry]]`; see `bots.md` for the
full field reference and the feature itself):

```toml
[[bot.entry]]
name = "reviewer"
trigger = "parent_completed"
behavior = "reset"
prep_mode = false
seed_template = "The parent session's id is <parent_id>. The previous run of this bot reported: <prior_report>."
model = { single = "openrouter/deepseek/deepseek-v4.1-flash" }
tool_filter = { mode = "allow", names = ["bash", "session_fetch", "session_search"] }
pins = [{ role = "user", text = "Review the parent's last turn and report one line." }]
```

`name` is required. Every field you omit is inherited from the session the
bot is created under. **`prep_mode` defaults to `true`**; set
`prep_mode = false` to let the entry run. A pin must carry a `role`
(`"user"` or `"assistant"`); a roleless pin fails to parse.

This list is re-read on every saved-bots picker (`<leader>sb`) open, so
a hand edit shows up at the next picker open or bot creation. `name` is
the match key: same name, replaced in place.

**Session profiles** (`[[profile.entry]]`; load and save them from the
session-profile picker, `<leader>sP`, or from the web UI's **Session
profile** picker — both surfaces read and write this one list):

```toml
[[profile.entry]]
name = "review"
model = { single = "openrouter/anthropic/claude-sonnet-4" }
persona_name = "coding-assistant"
system_template = "behavioral"
reasoning_effort = "high"
endpoint = "anthropic"
tool_filter = { mode = "allow", names = ["bash", "session_fetch"] }
skill_filter = { mode = "allow", names = ["jinn-usage"] }
enabled_mcp_servers = ["parallel"]
```

A profile is a snapshot of one session's settings, saved with `<c-s>` and
loaded onto any session with `<enter>`. `name` is the match key: saving
over an existing name replaces that entry in place. `model`,
`persona_name`, `system_template`, `tool_filter`, `skill_filter`, and
`enabled_mcp_servers` are always written and always applied on a load.
`tool_filter` and `skill_filter` are allow lists of exactly what the saved
session had enabled, whatever its filter was; an empty list enables
nothing. `enabled_mcp_servers` names the servers the saved session had
enabled, whether or not they started; an empty list enables none. The
optional keys, `endpoint` and `reasoning_effort`, apply only when they are
present, so a hand-written profile without one leaves the session's own
value alone. The decision model is not part of a profile. This list is
re-read on every picker open; a save shows up in the open picker without
one.

A session remembers the name of the profile it was last loaded from — the
TUI and the web UI both record it — and keeps it until another profile is
loaded, even after a setting is changed by hand or the profile itself is
deleted. The web UI shows that name in its status bar
(`webui.md` → [Status bar](webui.md#status-bar)); the keys of the TUI's
picker are in `pickers-and-search.md`.

**Blocking a command before it runs** is a stream rule (see **Stream rules**
below) with a tool scope:

```toml
[[stream_rules.entry]]
name = 'no-force-push'
description = 'force-pushing main rewrites published history'
conditions = ['git push\s+.*--force']
scopes = ['tool:bash']
body = 'Force-pushing main rewrites published history — open a PR instead.'
```

A match interrupts the response as the arguments stream: jinn stops the
call at the dispatch gate, and the command stays blocked. `body` comes
back as guidance, and the resumed request shows the agent its abandoned
call, explained. Works for any tool you name a scope for, bash included.
`jinn.toml` rules append after the base set (see **Stream rules** below
for the shipped file and its replace/append semantics).

> The older `[[tools.bash_command_policy]]` section is read at load time and
> converted to exactly this form (pattern and message carried across), so
> an existing file keeps working. `[[project.entry]].command_policy` becomes
> a rule scoped with `project`. A file still carrying the old `on_trigger`
> key reads fine: jinn skips the key and the rule interrupts as normal.

A fresh install ships a set of command guards in an embedded
`stream_rules.toml`, compiled into the binary. That file is the base rule
set:

- **Filesystem destruction**: `rm` aimed at a root, home, variable, or
  glob; `mkfs`; `dd if=`; `shred`; `truncate -s`; `wipefs`; `fdisk`/
  `diskutil` on a device; redirects into root-owned paths.
- **Destructive git**: force-push, `clean -f`, reflog expire, `gc --prune`,
  history rewrite.
- **Publishing and cloud destruction**: `npm publish`/`unpublish`,
  `gh repo delete`, `gcloud`/`aws`/`terraform destroy`/`pulumi`/`kubectl`
  broad deletes, Heroku/Vercel/fly destroys, docker volume removal and
  `compose down -v`.
- **Database wipes**: `DROP DATABASE/TABLE`, `TRUNCATE`, a bare
  `DELETE FROM`, `FLUSHALL`/`FLUSHDB`, `dropdb`/`dropuser`.
- **Machine state**: `shutdown`, `reboot`, crontab replacement.
- **Credential and privacy reads**: macOS keychain reads/dumps, shell
  history files.
- **Machine-hangers**: interactive editors, pagers, `tail -f`, `gdb`;
  anything that would block the tool call until timeout.
- **Stashing**: every `git stash` and `fossil stash`, whatever the
  subcommand, `list` and `show` included. Stashing hides uncommitted work
  the session then loses track of; commit to a branch or leave the changes
  in the tree instead.
- **Pipe-to-shell**: a script fetched by `curl`, `wget`, `fetch`, `aria2c`, or
  httpie piped straight into `sh`/`bash`/`zsh`. A local file piped to a shell
  is not caught.

**The shipped guards catch accidents.** They aim at commands an agent
emits by accident during ordinary work, where one run destroys data,
leaks private material, or hangs the machine. Deliberate-but-destructive
operations a competent agent runs legitimately (`git reset --hard`,
`git branch -D`, `chmod -R`, `docker system prune`, `make`, a plain
`rm -rf` of a named build directory) stay off the list on purpose;
interrupting those routinely would make jinn annoying to use.

`jinn install` and `jinn config init` each write that file, once, as
**`stream_rules.toml` beside `jinn.toml`**: a plain file, so you can edit
it:

- **Your file replaces the embedded set entirely.** An empty file disables
  every shipped guard; that's the intended off switch. `jinn install`
  leaves an existing file alone, even with `--force`. `jinn config init
  --force` overwrites yours with the current shipped set; that's the
  supported path for pulling in updated guards.
- **A malformed file falls back to the embedded set**, with a warning.
  Guards stay up through a typo.
- **`[[stream_rules.entry]]` rules in `jinn.toml` append after the base
  set.** Your rules layer on top of the winning base.

The shipped entries also carry `positive` and `negative` fixture lists:
bare command strings that must trip (`positive`) and must stay quiet
(`negative`), plus a source/license comment each. Those fields drive the
test suite; jinn skips them at runtime. Each entry names its upstream
source: the shipped defaults this file grew out of,
dylancaponi/claude-code-permissions, openai/codex (Apache-2.0),
SWE-agent/SWE-agent (MIT), and the command-line folklore canon.

**MCP servers**: see `mcp-servers.md` for the full transport matrix:

```toml
[mcp.context7]
command = "npx"
args = ["@context7/mcp-server", "--stdio"]
auto_enable = true
```

**Context curation strategy** — which of the two context-clearing
strategies jinn uses. Both are tuned in their own sections below; only
the selected one is read, so switching is a one-line edit and your
triggers stay where you set them (see `context-management.md` for the
full behavior of each):

```toml
[context_curation]
strategy = "handoff_compaction"   # "handoff_compaction" (default) | "continuation"

[context_curation.handoff_compaction]
workset_trigger_tokens = 230000   # work tokens that trigger the handoff; must stay ABOVE the accumulation threshold below

[context_curation.continuation]
workset_trigger_tokens = 230000   # same measure as the handoff, same rule: ABOVE the accumulation threshold below
```

`"handoff_compaction"` is the context summarizer: the session model
writes a handoff recap when work reaches the trigger, and the context
folds down to pins and the recap. `"continuation"` is the alternative:
jinn clears the context outright and asks the model to continue the
session by its id, reading its own transcript back with tools. Its
prompt is the editable `_continuation.md` in your prompts dir. An
absent `strategy` key reads as `"handoff_compaction"`.

**Auto-prune** (context trimming workers; each has `enabled` + `min_age` and
its own thresholds):

```toml
[context_curation.auto_prune]
accumulation_threshold_tokens = 170000   # batch context-mutations to protect prefix cache

[context_curation.auto_prune.regex]
enabled = true
[[context_curation.auto_prune.regex.rules]]
pattern = "cargo test"
tool_name = "bash"
keep_last = 2
min_age = 100
```

Strategies: `tool_age_window`, `trivial_assistant`, `anchored_assistant`,
`todo`, `regex`; all documented with comments in the default `jinn.toml`.
Each is a `[context_curation.auto_prune.<name>]` table taking `enabled`
and `min_age`; the ones with extra tuning are under "Auto-prune
per-strategy knobs" below. `[context_curation.auto_prune.tool_age_window]`
is complete with those two keys.

**Web search tuning** (the provider-side `openrouter:web_search` tool):

```toml
[provider.web_search]
engine = "exa"          # "exa" | "firecrawl" | "parallel" | "native" | "auto"
# max_results = 5       # per search (provider accepts 1-25)
# max_total_results = 20        # cap across searches in one request
# search_context_size = "medium"  # "low" | "medium" | "high"; unset = adaptive
# allowed_domains = ["docs.example.com"]
# excluded_domains = ["pinterest.com"]
```

jinn passes these values straight through to the provider, and the
provider owns validation: a typo'd `engine` or an out-of-range
`max_results` is forwarded as written, and the provider decides what to
do with it.

**Interactive terminal** (see `terminal-overlay.md`):

```toml
[term]
control_toggle_key = "<c-g>"         # any keybind-notation key, e.g. "<m-g>"
settle_quiet_ms = 400
settle_max_wait_ms = 3000
```

**Minimap** (the chat-log token-density map):

```toml
[ui.minimap]
max_tokens = 2000     # entries at/above this size always render lightest
```

**CWD picker command** (backs `<M-c>`/`<M-d>`; any fuzzy finder works):

```toml
[ui.cwd_selector]
command = "find -L {path} -type d 2>/dev/null | fzf --no-multi"
# `{path}` is replaced with the start dir; must print one absolute path.
```

**Chat-log rendering caps:**

```toml
[chat_log]
tool_entry_max_lines = 6     # lines of a tool call/result before truncation
min_collapse_count = 3       # smallest collapsed run of excluded entries
```

These are the code defaults and the shipped values.

**Discord bot** (slice-owned section; full operation guide in
`discord.md`):

```toml
[discord]
enabled = false                    # with a token, runs a bot beside the TUI
# bot_token = "..."                # or DISCORD_BOT_TOKEN env var
# guild_id = "..."                 # optional server restriction
# forum_channel = "..."            # optional forum channel for threads
authorized_users = []              # deny-by-default; empty authorizes nobody
```

**Auto-prune per-strategy knobs** (every strategy takes `enabled` and
`min_age`; the ones with extra tuning):

```toml
[context_curation.auto_prune.regex.rules]
keep_last = 2             # matching calls kept

[context_curation.auto_prune.todo]
protect_latest = true     # keep the most recent todo_* loop only

[context_curation.auto_prune.trivial_assistant]
max_tokens = 80           # "trivial" size threshold

[context_curation.auto_prune.anchored_assistant]
radius = 20               # entries near user-message anchors kept
```

**Request retries:**

```toml
[provider.request_retry]
max_retries = 5
base_delay_secs = 2
max_delay_secs = 60
```

**Remote control surface** (see `remote.md` for the CLI, the HTTP routes,
and curl examples; `jinn remote send|instances`):

```toml
[remote]
# bind = "127.0.0.1:0"   # default: loopback, OS-assigned ephemeral port
```

A non-loopback bind aborts the launch outright: the surface ships with
loopback as its only protection, so jinn accepts loopback binds alone.
The resolved port is what `jinn remote instances` reports.

**Web UI** (the browser page jinn serves beside the TUI, at the root of
its own port; usage in `webui.md`). The canvas (`/canvas/<session-id>`)
and the applets (`/applets/<id>/`) are served from this same listener —
there is no `[canvas]` or `[applets]` bind. It has **no login** — keep
it on loopback or behind a VPN or SSH tunnel you secure:

```toml
[webui]
bind = "127.0.0.1:8388"   # default: loopback, fixed port (bookmarkable)
```

The bind is read once at launch; an edit applies at the next restart. An
open page's socket stays on the address it connected to, and a taken
port stops the launch. Port `0` picks a fresh port each launch; the
resolved URL is on the Dashboard tab's **webui** row. Unlike `[remote]`,
a non-loopback bind is accepted as configured: it makes the page
reachable from other devices on that interface, and nothing more. It is
still plain `http`, so the page stays open to everyone who can reach it,
and notifications stay off — a browser wants `https` for those.

`kiosk_command` (optional) replaces the browser the applets picker's
`<c-enter>` launches — the whole command, run through your shell, with
`{url}`, `{profile}`, `{id}`, and `{title}` substituted verbatim. Absent
or blank, jinn finds a Chromium-family browser itself. It is read at
each kiosk open, so an edit applies without a restart (`applets.md`).

```toml
[webui]
kiosk_command = 'chromium --kiosk --app="{url}" --user-data-dir="{profile}"'
```

**Watchdogs** (turn health; these cancel a turn that has gone bad):

```toml
[watchdog.stall]
timeout_secs = 60     # seconds of stream silence before a stalled turn retries
max_restarts = 3      # consecutive silent-stall retries before the turn cancels

[watchdog.tool_call]
max_failures = 6      # tool failures before the turn cancels
```

`max_failures` is a simple accumulator: up on failure, down on success.
Consecutive failures count too: any failure in the turn adds.

**Cross-call repeat watchdogs** (a model re-issuing the same tool call
across responses — the fault no single-response check can see):

```toml
[watchdog.repeat_tool_call]
max_repeats = 4      # byte-identical repeats before the turn is nudged

[watchdog.fuzzy_tool_call]
max_repeats = 8      # near-identical repeats before the turn is nudged
similarity = 0.85    # 0.0–1.0; at or above this, a call is a repeat
max_argument_chars = 500   # longer arguments are skipped; 0 = no limit
```

Both watch a tool call against the previous two completed calls of the
session (same tool name required). The exact watchdog fires on arguments
and results that are byte-equal after whitespace normalization. The
fuzzy watchdog fires when both are within `similarity` of their
predecessors. Either counts with the same accumulator as the
tool-failure watchdog: up on a repeat, down by one on a differing call,
floor at zero. Repeats need not be strictly consecutive.

The intervention is two-staged per turn. The first time the budget is
spent, a `RuleInterrupt` guidance entry is injected ("you have called X
N times with identical arguments and the same result — change approach")
and the turn continues. If the repeat continues and the budget is spent
again, the turn is cancelled. `max_repeats = 0` disables a watchdog
entirely; the other watchdog runs on independently.

**Stream rules** (regex over the assistant's output as it is produced; the
only rule kind that can act mid-response):

```toml
[[stream_rules.entry]]
name = "no-strict-off"              # unique; identifies the rule in logs
description = "Never turn off a TypeScript strictness flag"
conditions = ['"strict\s*:\s*false', '"noImplicitAny\s*:\s*false']   # regexes; first match trips the rule
scopes = ["tool:bash"]
body = """
Fix the type error instead of disabling strictness. Use `unknown`, a domain
type, or a type guard; never turn a strict flag off to silence an error.
"""
```

When a `conditions` regex matches the output so far, jinn stops the turn
_before_ that text reaches the chat log and resumes it with `body` injected
as guidance; the model corrects itself on the spot.
The interrupted text stays visible in the log while the resumed request
drops it; the model resumes with a clean context.

`scopes` decides which streams the rule is tested against:

| Scope token         | Matches                               |
| ------------------- | ------------------------------------- |
| `text`              | assistant prose                       |
| `thinking`          | reasoning output                      |
| `tool`              | any tool's serialized arguments       |
| `tool:bash`         | `bash` calls' serialized arguments    |

Omit `scopes` or leave it empty to test prose, reasoning, and tool
arguments alike. Prefer a narrow scope when the rule is about one medium:
a rule about TypeScript types belongs on tool arguments, where the source
text actually appears.

A `tool:<name>(<glob>)` token matches when the tool name is equal and any
path-like argument matches the glob. The glob decides **which files** the
rule applies to. `conditions` then tests the whole argument buffer, content
included. So `tool:save_plan(*.md)` with `conditions = [': any']` fires on
a plan written to a `.md` file and stays silent for a `.txt` file.

Which arguments count as paths: values under a key ending in `path`,
`file`, `dir`, or `pattern` (`save_plan`, `canvas`, and `run_lifecycle`
take `path`; `read_image` takes `file_path`). The glob is tried against
the full path and the bare basename, so `*.ts` matches
`src/deep/nested/x.ts`.

A match does one thing: interrupt the turn and resume it with `body` as
guidance. A `tool:<name>` rule matches the call's arguments as they arrive,
and the interrupt is what stops the call: blocking a command before it
executes is the same mechanism as catching the model mid-sentence.

A caught tool call is paired with a result recording the call as stopped
before execution, quoting the arguments the model had produced. The model
reads its own failed attempt and resumes clean.

**`[watchdog.stream_rules]`** tunes how many interrupts a session may take
in a row:

```toml
[watchdog.stream_rules]
max_failures = 4
```

Consecutive, per session, default 4. A clean response refunds one, floored
at zero. An interrupted one refunds zero, so repeats accumulate across a
turn. A value of 4 allows four interrupts; the **fifth** consecutive one
cancels the stream, which is what stops a rule whose condition also
matches its own injected guidance. Below 1 counts as 1.

The stream-rule watchdog owns the budget; the matcher stays outside it,
because the trip happens after the interrupting response resumes. An old
`[stream_rules] max_interrupts` keeps its value for that launch, logs a
warning naming the move, and stays untouched on disk.

A rule that fails to compile, reaches zero streams, or has an empty
`body` is logged and skipped: a bad rule costs one log line, and the turn
carries on. Write `conditions` as single-quoted strings: TOML passes their
content through raw, so regex metacharacters arrive intact.

Stream rules and `[[context_curation.auto_prune.regex.rules]]` are
different tools: the regex rules prune completed history; a stream rule is
the only rule that sees output while it's being produced.

`project` is optional: a path glob picking the sessions a rule applies in.
Absent means every project. A project-scoped rule can add to a global
rule; removal stays a global-rule job.

**Shell executables** (optional; both keys are absolute paths):

```toml
[shell]
bash_path = "..."        # POSIX shell commands run through; unset = auto-detect
powershell_path = "..."  # the powershell tool's executable
```

**A set path must point at an existing file; anything else fails the
launch.** Write Windows paths with forward slashes; a backslash is a
TOML escape, and it fails the whole file.

**Browser executable** (optional; absolute path):

```toml
[browser]
# binary = "/usr/bin/google-chrome-stable"
```

The browser daemon's Chrome. Unset = auto-detect (PATH first, then
platform install paths; branded Google Chrome preferred, Chromium
fallback). A set path that fails to resolve refuses the **daemon start**
and leaves jinn's launch alone; every tool call's error names the
configured path. Resolution happens once at daemon startup, whichever
client (MCP tool, lua script, `jinn browser start`) triggered it.
`jinn browser status` shows the resolved binary and
`jinn browser restart` applies an edit. Feature guide: the Browser
section of `mcp-servers.md`.

**Session retention** (database maintenance; every knob defaults to a
no-op):

```toml
[maintenance]
# session_retention = "90d"   # delete idle archived session trees older than this
```

Grammar: `<n>` + `m`/`h`/`d`/`w` (e.g. `"24h"`, `"2w"`). Deletion takes the
tree whole, and only when every member is archived, outside the Library,
and idle past the threshold. Absent or unparseable means deletion is off.

**Message hooks** (a shell command run when a human-typed message is
sent; off with no entry):

```toml
[[hooks]]
event = "user_prompt_submit"        # the only event today
command = "jinn lua run ~/.config/jinn/hooks/load-jinn-usage.lua"
timeout_secs = 30                   # default 30; 0 disables the limit
```

Every entry runs, in array order, before anything of the message reaches
the transcript. Each is a child process in the session's working
directory, with one JSON object on stdin and a JSON reply on stdout; exit
`2` stops the send. Shipped scripts install to `~/.config/jinn/hooks/`;
the contract, the reply keys, and a worked script are in `hooks.md`.

## Coverage note

Every section in the shipped default `jinn.toml` is represented above or in
a linked reference (`mcp-servers.md`, `terminal-overlay.md`,
`context-management.md`, `sessions-and-subagents.md`, `bots.md`,
`remote.md`, `hooks.md`, and the canvas/applets/shell/maintenance blocks
above).
Section names are exact: the interactive terminal section is `[term]`;
each MCP server is `[mcp.<name>]`; the summarizer nests as
`[context_curation.handoff_compaction]`. **A misspelled section reads as
absent**:
the file parses cleanly and the section silently sits at its defaults.

An ask touching a key beyond this reference? The full commented reference
ships inside the auto-created `~/.config/jinn/jinn.toml` itself.

## Upgrades

Config keys moved under slice-owned umbrellas. An older `jinn.toml`
still parses: every section using a pre-umbrella spelling falls back to
its default; **the symptom is a silent revert to defaults, and jinn
stays quiet about it**. Check the user's file for the umbrellas above
before recommending an edit.

jinn reconciles the bundled themes, personas, prompts, workflows, and
skills on every launch. A jinn-written file a binary update made stale is
refreshed automatically. A file outside jinn's records is user-owned and
stays hands-off; `jinn install --builtins` is the one command that
overwrites user-edited bundled files with the shipped copies. Bare
`jinn install` seeds `jinn.toml`, `providers.toml`, and
`stream_rules.toml`, each only when missing; an existing file stays
exactly as it is.
