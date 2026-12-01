# Luau: embedded scripting with `jinn luau`

jinn carries its own Lua interpreter, the vendored Luau VM. A script runs
on a host with no python, node, jq, or perl, and with no jinn config,
session store, or running jinn instance. The `jinn luau` subcommand is
config-free: every knob is a CLI flag on the invocation, and it reads
nothing from `jinn.toml`, the database, or a `[luau]` config section.

Scripts are ordinary Luau (a Lua 5.1 dialect with type annotations, string
interpolation, and compound assignment). Capabilities arrive through an
injected `jinn` table plus file-based `require` rooted at the script's
directory. **Scripts run with full access**: they read and write files,
spawn processes, and make network requests. The guardrails, a wall-clock
timeout and a memory cap, kill a runaway script an agent wrote by
accident. Containing hostile code is outside their job.

## Commands

| Command                            | What it does                                                                                      |
| ---------------------------------- | ------------------------------------------------------------------------------------------------- |
| `jinn luau run <script> [args…]`   | Run a script file; trailing args become `jinn.args`                                               |
| `jinn luau serve <script> [args…]` | Serve the script's `jinn.tool` registrations as MCP tools over stdio until the client disconnects |
| `jinn luau --eval '<code>'`        | Evaluate a one-liner; its result prints                                                           |
| `jinn luau check <script>…`        | Syntax-check files without executing them                                                         |
| `jinn luau version`                | Print `jinn <version> (Luau <version>)`                                                           |

Flags (place them **before** the subcommand — `jinn luau --timeout 5 run s.luau`):

| Flag               | Meaning                                                                                                                                                                                                                              |
| ------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `--timeout <secs>` | Compute budget; default 30. Time spent waiting inside `http.request` and `llm.request` does not count (the deadline is extended by the wait). Under `serve` it is the **per-call** budget instead, default 60; `0` disables entirely |
| `--eval <code>`    | Evaluate a code string instead of running a file                                                                                                                                                                                     |

## Exit codes

| Code | Meaning                                                                         |
| ---- | ------------------------------------------------------------------------------- |
| 0    | Success (or the script's own code — see below)                                  |
| 1    | The script raised (syntax, runtime, memory cap) or `check` found a syntax error |
| 2    | Harness trouble (script path unreadable, no script given)                       |
| 124  | The script exceeded its wall-clock budget (GNU timeout convention)              |

A script chooses its own exit code two ways: `jinn.exit(n)` exits immediately,
and an integer returned from the main chunk becomes the process exit code.
`return 3` at the top level makes `jinn luau run s.luau` exit 3.

## The `jinn` table

Everything is plain strings unless noted: argv comes in as strings and files
come back as strings. JSON is a library the script chooses (`jinn.json`).

| Family  | Calls                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                 |
| ------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| args    | `jinn.args` — 1-indexed array of the trailing argv after the script name                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                              |
| stdio   | `jinn.stdio.read()` (stdin to EOF), `jinn.stdio.eprint(s)` (stderr); `print` goes to stdout                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                           |
| fs      | `jinn.fs.read/write/exists/list_dir/remove(path)` — relative paths resolve against the process cwd                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                    |
| env     | `jinn.env.get(name)` (absent → nil), `jinn.env.set(name, value)`                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                      |
| http    | `jinn.http.request{url=…, method=…, headers={…}, body=…, timeout=…}` → `{status, headers, body}`; `timeout` is seconds for this one request, default 120, `0` disables                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                |
| llm     | `jinn.llm.request{model=…, prompt=…, <knobs>}` → `{text, session_id}` — one provider request through the launching instance's `/run`; raises on every failure shape                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                   |
| proc    | `jinn.proc.run{program=…, args={…}}` → `{status, stdout, stderr}` — no shell involved                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                 |
| json    | `jinn.json.encode/decode` — sequential 1..n tables are arrays; an empty table is `{}`                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                 |
| toml    | `jinn.toml.encode/decode` — a table containing nil errors (TOML has no null)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                          |
| time    | `jinn.sleep(ms)`, `jinn.exit(code)`                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                   |
| tool    | `jinn.tool(spec, fn)` — register an MCP tool (serve mode only; under plain `run` it fails naming the serve subcommand)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                |
| browser | `jinn.browser.open_tab{url}/list_tabs()/navigate{tab,url}/snapshot{tab}/click{tab,ref}/click_at{tab,x,y}/type{tab,ref,text}/press{tab,key}/evaluate{tab,script}/screenshot{tab}→{path}/wait{tab,condition}/close_tab{tab}` — drives the shared browser daemon (same twelve-tool surface as the `browser` MCP server); every tool except `open_tab`/`list_tabs` requires the `tab` id; `snapshot` is a DOM-selector walk, `evaluate` returns the script's last top-level expression value and passes IIFE-tailed scripts through unwrapped, and acting on consent banners prefers snapshot `click` refs over script-side `.click()` or screenshot-measured coordinates |

`require("./module")` loads a sibling file (the `./` prefix is mandatory);
the module file returns its exports table. `require` resolves relative to
the script's directory.

## Worked example

```lua
-- summarize.luau — fetch, extract, report
local res = jinn.http.request{ url = "https://api.github.com/repos/mlua/mlua" }
if res.status ~= 200 then
    jinn.stdio.eprint("fetch failed: " .. res.status)
    jinn.exit(1)
end
local repo = jinn.json.decode(res.body)
print(("{} stars").format(repo.stargazers_count))
```

```
jinn luau run summarize.luau          # runs with the default 30s budget
jinn luau check summarize.luau        # syntax-gate before running
```

## Make a provider request (a model reply from a script)

A **provider request** — a prompt plus a model, with tools, skills, and
MCP servers behind it — is made by a **running jinn instance**, over its
loopback control surface: the instance **holds the connection until the
turn finishes** and answers with the reply. One call is one request and
its reply, and the whole agent stack (tool loop, skills scan, prompt
assembly) is the instance's job, not the script's. `jinn.llm.request`
makes that call for you:

```lua
-- hello.luau — one prompt to one model, nothing else.
-- Run from a jinn session: `jinn luau run hello.luau`
local ok, reply = pcall(jinn.llm.request, {
    model = "zai/glm-5.3-flash",
    prompt = "hello world",
})
if not ok then
    jinn.stdio.eprint(tostring(reply):match("^[^\n]*"))  -- the message, not the traceback
    return 1
end
print(reply.text)
```

That is the whole script. No url, no status check, no body to decode:
`jinn.llm.request` posts to the launching instance's `POST /run`, stamps
the calling session, decodes the reply, and hands back `{ text, session_id }`
— the model's reply and the run's session, which is a real session in the
archive afterwards.

**One failure model.** A transport failure, a non-200, and a turn that
ended in `error` or `canceled` all **raise**, with the cause in the
message. So the call sits inside `pcall` once, and `ok == true` means a
reply — there is no `outcome` to inspect and no status to check.
`tostring(reply):match("^[^\n]*")` keeps the first line of a raised
error: Lua's `pcall` appends a `stack traceback:` to every one, and the
message before it is the part a user reads.

**The knobs.** `model` and `prompt` are required (a missing one raises
naming it, before any request is sent). Every `/run` knob passes through
unchanged, 1:1 — the table below. A `jinn.llm` call **does not count
against `--timeout`**: the wait is free, and only compute after the reply
counts (see Gotchas).

**Which instance.** A script that jinn itself ran — from a session, through
the bash tool — needs no port: the bash tool exports the instance's own
listener as `JINN_PORT`, and `jinn.llm.request` resolves the launching
instance from it. That is always the right instance, with two running
too: each instance exports _its_ port to _its_ scripts, so a run lands
where the session that spawned it lives. The run is rooted in that
session's cwd, too, unless a `cwd` knob says otherwise. A script run
from a **bare terminal** has no `JINN_PORT`, and `jinn.llm.request` is
an error naming the fix (see
[From a bare terminal](#from-a-bare-terminal) below).

(`remote.md` has the full `/run` request body, the error table, and the
`jinn remote run` CLI for the same call without a script.)

**The knobs, and what each one adds.** Every knob is optional; absent
means _none of that thing_.

| Knob               | Adds                                                                                                | Shape                                           |
| ------------------ | --------------------------------------------------------------------------------------------------- | ----------------------------------------------- |
| `model`            | **Required.** An expanded `provider/model` id or an alias                                           | `"zai/glm-5.3-flash"`                           |
| `tools`            | The tools the run may use, as a `[tools.tool_filter]` filter                                        | `{"mode":"allow","names":["read","grep"]}`      |
| `skills`           | The skills it may load, same shape                                                                  | `{"mode":"allow","names":["rust-programming"]}` |
| `mcp`              | Configured `[mcp.<name>]` servers to enable                                                         | `["github"]`                                    |
| `persona`          | A persona body in the system prompt; absent is `empty`                                              | `"reviewer"`                                    |
| `cwd`              | The directory the run is rooted in; absolute. Absent: the parent session's cwd, else the instance's | `"/home/me/repo"`                               |
| `reasoning_effort` | The model's reasoning level                                                                         | `"high"`                                        |
| `static_section`   | The user's `_static.md` in the system prompt                                                        | `true`                                          |
| `context_files`    | `AGENTS.md`/`CLAUDE.md` from the run's cwd                                                          | `true`                                          |
| `endpoint`         | A check that the model pins this routing tag                                                        | `"anthropic"`                                   |
| `timeout_secs`     | How long the instance holds the turn (default 600)                                                  | `900`                                           |

Every knob, on one call. In Lua the filter knobs are tables with `mode`
and `names`, `mcp` is a plain array, and the rest are strings, booleans,
or a number:

```lua
local ok, reply = pcall(jinn.llm.request, {
    model = "zai/glm-5.3-flash",              -- required: an id or a configured alias
    prompt = "Review src/main.rs for bugs.",  -- required: the one message the model answers

    tools = { mode = "allow", names = { "read", "grep" } },
                                              -- which tools the run may use; absent means none
    skills = { mode = "allow", names = { "rust-programming" } },
                                              -- which skills it may load, same filter shape
    mcp = { "github" },                       -- configured [mcp.<name>] servers to enable
    persona = "reviewer",                     -- a persona body in the system prompt; absent is `empty`
    cwd = "/home/me/repo",                   -- the directory the run is rooted in; absent is the calling session's
    reasoning_effort = "high",                -- the model's reasoning level
    static_section = true,                    -- include the user's _static.md
    context_files = true,                     -- include AGENTS.md/CLAUDE.md from the run's cwd
    endpoint = "anthropic",                   -- fail unless the model is pinned to this routing tag
    timeout_secs = 900,                       -- how long the instance holds the turn
})
if not ok then
    jinn.stdio.eprint(tostring(reply):match("^[^\n]*"))
    return 1
end
print(reply.text)
```

`conclude`, `notify_parent`, `spawn_subagent`, and `load_bot` are
withheld whatever `tools` says — they only mean something inside a
session tree. The run's cwd is the directory `jinn` was launched in.

**Set `--timeout 0` on the jinn side.** `jinn luau --timeout 0 run …`
disables the script's thirty-second wall clock; a turn with tools takes
longer than that, and the kill would land mid-request. The server-side
deadline — the request's `timeout_secs`, or the instance's ten-minute
default — is the one that bounds each run, and a timeout comes back as a
`504` with `outcome: "canceled"` rather than a dropped connection.

**A batch is a loop.** Read a file, send one `/run` per line, append each
reply. The shape:

```lua
jinn luau --timeout 0 run batch.luau prompts.txt replies.txt 127.0.0.1:PORT
```

```lua
-- batch.luau — the shape of a prompts-file loop
local input, output, base = jinn.args[1], jinn.args[2], jinn.args[3]
local template = { tools = { mode = "allow", names = { "read" } } }
for line in (jinn.fs.read(input) .. "\n"):gmatch("(.-)\n") do
    if line:match("^%s*$") == nil then            -- skip blank lines
        template.prompt = line
        local res = jinn.http.request{
            url = "http://" .. base .. "/run", method = "POST",
            headers = { ["content-type"] = "application/json" },
            body = jinn.json.encode(template),
        }
        local reply = jinn.json.decode(res.body)
        jinn.fs.write(output, (jinn.fs.exists(output) and jinn.fs.read(output) or "")
            .. reply.text .. "\n")
    end
end
return 0
```

`jinn.fs` has no append mode, so each write re-reads the file and writes
it back whole; for long batches write one file per reply instead. The
runs are serial and the script stops at the first failure — a refused
request is a non-200 and `return 1` keeps the output file holding only
the replies that landed.

**`return N` over `jinn.exit(N)` in a loop.** A chunk's integer return is
the exit code too, and `return` lets the caller — a shell, or a test
running the script in-process — read the outcome. `jinn.exit` ends the
process under the script, which is right for a one-shot and wrong for
anything composed.

### Under the hood: `jinn.http.request`

`jinn.llm.request` is a thin wrapper over the `http` family, which stays
available for anything that is not a provider request. `http.request`
posts to `"/run"` the same way, resolving the bare path against
`JINN_PORT`, and stamps the session header on every request. The HTTP
ceremony it leaves to you — a status check, a body decode, an `outcome`
check — is exactly what `jinn.llm` folds in, so reach for `http` only
when you want to see the wire. A request carries a per-request
`timeout` (seconds, default 120, `0` to disable), independent of the
script deadline.

### From a bare terminal

No jinn session launched the script, so no `JINN_PORT`. A jinn still has
to be **running**, and _which_ one is the user's call — do not read the
registry and take "the newest row": with two instances that is a coin
flip, and it silently mis-parents the run. Pass the port in and build an
absolute url for `jinn.http.request`:

```bash
jinn remote instances        # PID  PORT  STARTED  CWD
jinn luau run hello.luau <port>
```

`jinn.llm.request` has no port knob: it always targets the launching
instance. From a bare terminal there is none, so a provider request is
`jinn.http.request{ url = "http://127.0.0.1:" .. jinn.args[1] .. "/run",
… }` with the ceremony above, or `jinn remote run` from the shell. When
there is exactly one instance and a script must find it itself, the
registry is `~/.local/state/jinn/remote-instances.json` — a JSON array of
`{ pid, port, cwd, started_at }` rows — and a one-row file is
`jinn.json.decode(jinn.fs.read(path))[1].port`. Read it with `jinn.fs`,
not by shelling out to `jinn remote instances` and parsing its columns.

## Serving MCP tools from Lua

One plain Lua file can be one MCP server. `jinn luau serve <script>` executes
the script once to collect `jinn.tool` registrations, then keeps the process
alive speaking MCP over stdio:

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

Point a `[mcp.x]` entry at it (see `mcp-servers.md`) and toggle it in the MCP
picker like any other server. Save reusable scripts — especially serve scripts,
since a served script is an MCP server every session can enable — under the
universal scripts directory, `~/.local/share/jinn/scripts`, and reference them
with the `<scripts>` token so the entry works from any session in any working
directory (`<session_cwd>` remains available for scripts you want pinned to one
session's tree):

```toml
[mcp.foomart]
command = "<jinn>"
args = ["luau", "serve", "<scripts>/foomart.lua"]
auto_enable = false
```

The scripts directory is **universal storage**. `jinn luau` leaves what
lives there alone. `jinn luau run <scripts>/summarize.luau` works by plain
path. Serve mode is where universality pays: a served script becomes a
cross-session MCP server rather than a one-off run. Keep loose single
files at the top, or one subdirectory per multi-file script. A script
`require`s modules rooted at its own directory, and subdirectories keep
two scripts' `util.luau` from colliding.

The `input` map makes every field required. A table with a top-level
`type` or `properties` key passes through verbatim as a raw JSON schema,
the escape hatch for optional fields and nested constraints. A tool's
returned table is serialized as the result's structured content, with the
same JSON as a text fallback.

Serve-mode rules:

- **Per-call budget.** `--timeout` becomes the per-call budget under
  serve, defaulting to 60 seconds. A Lua loop past it unwinds as a clean
  tool error, and the server keeps serving.
- **A call wedged inside a capability** (the interrupt can't unwind a
  blocked `jinn.http`/`jinn.sleep`) is answered as a tool error at budget
  expiry, then **poisons the server**: every later call is refused.
  `<c-r>` in the MCP picker restarts it after fixing the script.
- **`print` writes to stderr.** Stdout and stdin are the MCP transport,
  and jinn's captured stderr tail (visible via `<c-t>` in the picker) is
  the log channel. `jinn.stdio.read` refuses, since stdin is the
  transport. `jinn.exit` inside a served tool refuses, naming the rule. A
  script may still `jinn.exit` while loading to refuse serving outright.
- **Registrations run while the script loads.** A `jinn.tool` call after
  the server has started fails. A script that registers nothing fails the
  start, naming the requirement. A duplicate tool name, a missing
  name/description, or a bad type name fails the load.
- **`jinn.tool` under plain `run` fails loudly**, naming `jinn luau serve`.

## Gotchas

- **Flag position matters.** `--timeout` must precede `run`. Everything
  after the script path is script argv.
- **`--timeout` counts compute, not waiting.** A blocking `http.request`
  or `jinn.llm.request` cannot be interrupted (the deadline is a VM
  interrupt that fires between Lua instructions), so the deadline is
  extended by however long the call took: a slow reply is never lost to
  the clock, and a script with a 30s budget can make a two-minute `/run`
  and keep going. Compute _after_ the reply still counts against the
  original budget. Each `http.request` has its own `timeout` (default
  120s) for the wait itself.
- **`jinn.exit` is immediate.** It skips unwinding; a `pcall` around it
  still terminates the process.
- **`jinn.stdio.read()` blocks to EOF.** Scripts are batch programs, and
  there is no TTY interaction.
- **JSON nil erasure.** Assigning `nil` into a table removes the key (Lua
  semantics), so absent fields simply don't serialize. The same bite hits
  served tool results: a handler assigning `nil` into its returned table
  drops that key from the structured content.
- **Non-UTF-8 files.** `jinn.fs.read` returns bytes as an 8-bit-clean Lua
  string; `jinn.proc.run` output is lossily converted to UTF-8.
- **`jinn luau check` is a syntax gate.** It checks syntax alone. The
  Luau type checker is outside it.
- **A `/run` script needs `--timeout 0`.** The default 30-second budget
  kills a script holding an HTTP connection open for a turn. The server's
  own deadline bounds the request; the script's budget must not fire first.
