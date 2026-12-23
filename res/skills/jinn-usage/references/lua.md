# Lua: embedded scripting with `jinn lua`

jinn carries its own Lua interpreter, the vendored Lua 5.4 VM. A script runs
on a host with no python, node, jq, or perl, and with no jinn config,
session store, or running jinn instance. The `jinn lua` subcommand is
config-free: every knob is a CLI flag on the invocation, and it reads
nothing from `jinn.toml`, the database, or a `[lua]` config section.

Scripts are ordinary Lua 5.4 with its full standard library — `io`, `os`,
`string`, `table`, `math`, `utf8`, `coroutine`. Capabilities arrive through
an injected `jinn` table plus file-based `require` rooted at the script's
directory. **Scripts run with full access**: they read and write files,
spawn processes, and make network requests. The guardrails, a wall-clock
timeout and a memory cap, kill a runaway script an agent wrote by
accident. Containing hostile code is outside their job.

## Commands

| Command                              | What it does                                                                                        |
| ------------------------------------ | --------------------------------------------------------------------------------------------------- |
| `jinn lua run <script> [args…]`      | Run a script file; trailing args become `jinn.args`                                                 |
| `jinn lua serve <script> [args…]`    | Serve the script's `jinn.tool` registrations as MCP tools over stdio until the client disconnects   |
| `jinn lua --eval '<code>'`           | Evaluate a one-liner; its result prints                                                             |
| `jinn lua check <script>…`           | Syntax-check files without executing them                                                           |
| `jinn lua version`                   | Print `jinn <version> (Lua <version>)`                                                              |

Flags (place them **before** the subcommand — `jinn lua --timeout 5 run s.lua`):

| Flag                 | Meaning                                                                                                                                                                                                                                |
| -------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `--timeout <secs>`   | Compute budget; default 30. Time spent waiting inside `http.request` and `llm.request` does not count (the deadline is extended by the wait). Under `serve` it is the **per-call** budget instead, default 60; `0` disables entirely   |
| `--eval <code>`      | Evaluate a code string instead of running a file                                                                                                                                                                                       |

## Exit codes

| Code   | Meaning                                                                                         |
| ------ | ----------------------------------------------------------------------------------------------- |
| 0      | Success (or the script's own code — see below)                                                  |
| 1      | The script raised (syntax, runtime, memory cap) or `check` found a syntax error                 |
| 2      | Harness trouble (script path unreadable, no script given, a script path not ending in `.lua`)   |
| 124    | The script exceeded its wall-clock budget (GNU timeout convention)                              |

A script chooses its own exit code two ways: `jinn.exit(n)` exits immediately,
and an integer returned from the main chunk becomes the process exit code.
`return 3` at the top level makes `jinn lua run s.lua` exit 3.

## The `jinn` table

**Read [`jinn.d.lua`](./jinn.d.lua) before writing a script.** It sits in
this folder and is the authority for every `jinn.*` shape: each function's
type, its contract, and a runnable example, on the same lines. Everything
below is an index.

| Family    | What it is                                                                                                       |
| --------- | ---------------------------------------------------------------------------------------------------------------- |
| args      | the trailing argv after the script name, 1-indexed                                                               |
| stdio     | `read()` (stdin to EOF), `eprint(s)` (stderr); `print` goes to stdout                                            |
| fs        | `read/write/exists/list_dir/remove(path)` — relative paths resolve against the process cwd                       |
| env       | `get(name)` (absent → nil), `set(name, value)`                                                                   |
| http      | `request{url, method, headers, body, timeout}` → `{status, headers, body}` — `body` is raw bytes                 |
| llm       | `request{model, prompt, <knobs>}` → `{text, session_id}` — one provider request through the launching instance   |
| session   | `export{session_id, path?}` → `{path}` — one session written to a file on the launching instance                 |
| proc      | `run{program, args, current_dir}` → `{status, stdout, stderr}` — no shell involved                               |
| json      | `encode/decode` — sequential 1..n tables are arrays; an empty table is `{}`                                      |
| toml      | `encode/decode` — a table containing nil errors (TOML has no null)                                               |
| time      | `sleep(ms)`, `exit(code)`                                                                                        |
| tool      | `tool(spec, fn)` — register an MCP tool (serve mode only)                                                        |
| browser   | twelve functions driving the shared browser daemon — the same surface as the `browser` MCP server                |

Four things the table used to leave unsaid, each stated on its function in
the def file:

- **`proc.run` takes `current_dir`.** Absent is the script's own cwd.
- **Which calls raise.** `fs.*` and `stdio.*` raise on failure; `env.get`
  is the one sentinel — it returns `nil` for an absent variable.
- **`http` and `llm` have opposite failure models.** `http.request` returns
  a non-200 as a status (only transport failure raises); `jinn.llm.request`
  and `jinn.llm.decide` raise on every failure shape, so both are always
  wrapped in `pcall`. A refused *question* in a decision call is not a
  failure: it is an answer, `{ type = "refusal" }`.
- **`endpoint` selects a route.** `jinn remote endpoints <model>` lists a
  model's routing tags, the pinned one marked `*`; the knob accepts any of
  them for one run.
- **`names = {}` is `{}`, not `[]`.** An empty Lua table encodes as the
  JSON object, and `/run` refuses it. A `NameFilter` needs at least one
  name; to deny nothing, deny a name that does not exist.

`require("./module")` loads a sibling file (the `./` prefix is mandatory);
the module file returns its exports table. `require` resolves relative to
the script's directory.

## Worked example

```lua
-- summarize.lua — fetch, extract, report
local res = jinn.http.request{ url = "https://api.github.com/repos/mlua/mlua" }
if res.status ~= 200 then
    jinn.stdio.eprint("fetch failed: " .. res.status)
    jinn.exit(1)
end
local repo = jinn.json.decode(res.body)
print(string.format("%d stars", repo.stargazers_count))
```

```
jinn lua run summarize.lua          # runs with the default 30s budget
jinn lua check summarize.lua        # syntax-gate before running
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
-- hello.lua — one prompt to one model, nothing else.
-- Run from a jinn session: `jinn lua run hello.lua`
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

**The knobs.** `prompt` is required (a missing one raises naming it,
before any request is sent). `model` is optional: leave it out and the
instance runs on the calling session's model, else its seed model, and
refuses the call only when neither exists. Every `/run` knob passes through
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

| Knob                 | Adds                                                                                                                 | Shape                                                  |
| -------------------- | -------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------ |
| `model`              | This run's model: an expanded `provider/model` id or an alias. Absent = the calling session's model, else the seed   | `"zai/glm-5.3-flash"`                                  |
| `tools`              | The tools the run may use, as a `[tools.tool_filter]` filter                                                         | `{"mode":"allow","names":["bash","session_search"]}`   |
| `skills`             | The skills it may load, same shape                                                                                   | `{"mode":"allow","names":["rust-programming"]}`        |
| `mcp`                | Configured `[mcp.<name>]` servers to enable                                                                          | `["github"]`                                           |
| `persona`            | A persona body in the system prompt; absent is `empty`                                                               | `"reviewer"`                                           |
| `cwd`                | The directory the run is rooted in; absolute. Absent: the parent session's cwd, else the instance's                  | `"/home/me/repo"`                                      |
| `reasoning_effort`   | The model's reasoning level                                                                                          | `"high"`                                               |
| `context_files`      | Environment discovery: the user's `_static.md` and `AGENTS.md`/`CLAUDE.md` from the run's cwd                        | `true`                                                 |
| `endpoint`           | A routing tag from `jinn remote endpoints <model>`; routes this run through it instead of the seed                   | `"gmicloud/fp8"`                                       |
| `timeout_secs`       | How long the instance holds the turn (default 600)                                                                   | `900`                                                  |

Every knob, on one call. In Lua the filter knobs are tables with `mode`
and `names`, `mcp` is a plain array, and the rest are strings, booleans,
or a number:

```lua
local ok, reply = pcall(jinn.llm.request, {
    model = "zai/glm-5.3-flash",              -- optional: absent = this session's model, else the seed
    prompt = "Review src/main.rs for bugs.",  -- required: the one message the model answers

    tools = { mode = "allow", names = { "bash", "session_search" } },
                                              -- which tools the run may use; absent means none
    skills = { mode = "allow", names = { "rust-programming" } },
                                              -- which skills it may load, same filter shape
    mcp = { "github" },                       -- configured [mcp.<name>] servers to enable
    persona = "reviewer",                     -- a persona body in the system prompt; absent is `empty`
    cwd = "/home/me/repo",                   -- the directory the run is rooted in; absent is the calling session's
    reasoning_effort = "high",                -- the model's reasoning level
    context_files = true,                     -- environment discovery: _static.md and the cwd's context files
    endpoint = "example/fp4",                -- a tag from `jinn remote endpoints <model>`; routes through it for this run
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

**Set `--timeout 0` on the jinn side.** `jinn lua --timeout 0 run …`
disables the script's thirty-second wall clock; a turn with tools takes
longer than that, and the kill would land mid-request. The server-side
deadline — the request's `timeout_secs`, or the instance's ten-minute
default — is the one that bounds each run, and a timeout comes back as a
`504` with `outcome: "canceled"` rather than a dropped connection.

**A batch is a loop.** Read a file, send one `/run` per line, append each
reply. The shape:

```lua
jinn lua --timeout 0 run batch.lua prompts.txt replies.txt 127.0.0.1:PORT
```

```lua
-- batch.lua — the shape of a prompts-file loop
local input, output, base = jinn.args[1], jinn.args[2], jinn.args[3]
local template = { tools = { mode = "allow", names = { "bash" } } }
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
posts to `"/run"` (or `"/decide"`) the same way, resolving the bare path
against `JINN_PORT`, and stamps the session header on every request. The HTTP
ceremony it leaves to you — a status check, a body decode, an `outcome`
check — is exactly what `jinn.llm` folds in, so reach for `http` only
when you want to see the wire. A request carries a per-request
`timeout` (seconds, default 120, `0` to disable), independent of the
script deadline.

**`res.body` is raw bytes.** Lua strings are 8-bit clean, so an image,
an archive, or any other non-text body arrives exactly as the server
sent it — no replacement characters, no re-encoding. A download is one
request and one `io.open` in `"wb"` mode:

```lua
local res = jinn.http.request{ url = "https://example.com/cat.png" }
if res.status ~= 200 then jinn.stdio.eprint("status " .. res.status) return 1 end
local f = assert(io.open("cat.png", "wb"))   -- "wb" writes the bytes as they are
f:write(res.body)
f:close()
```

A JSON body is text, so `jinn.json.decode(res.body)` is unchanged. Handing
`decode` bytes that are not UTF-8 raises `cannot decode JSON: the input
is not UTF-8 text`.

### From a bare terminal

No jinn session launched the script, so no `JINN_PORT`. A jinn still has
to be **running**, and _which_ one is the user's call — do not read the
registry and take "the newest row": with two instances that is a coin
flip, and it silently mis-parents the run. Pass the port in and build an
absolute url for `jinn.http.request`:

```bash
jinn remote instances        # PID  PORT  STARTED  CWD
jinn lua run hello.lua <port>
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

## Ask a decision model (a probability from a script)

A **decision call** asks a decision model typed questions about a piece of
state and reads back one calibrated answer per question — a probability, a
pick, or a position on a scale. `jinn.llm.decide`
makes that call against the launching instance's `POST /decide`; the API
key stays on the instance.

```lua
local ok, reply = pcall(jinn.llm.decide, {
    state = "My checkout page shows a blank screen after I click Pay.",
    questions = {
        is_bug = { type = "noul", instructions = "Is the customer reporting a software defect?" },
        team   = { type = "choice", instructions = "Which team should own this ticket?",
                   criteria = { account = "Login or profile", payments = "Checkout or billing" } },
    },
})
if not ok then
    jinn.stdio.eprint(tostring(reply):match("^[^\n]*"))
    return 1
end
local bug = reply.answers.is_bug
if bug.type == "noul" and bug.noul > 0.8 then
    print(string.format("is_bug: %.2f -> %s", bug.noul, reply.answers.team.choice))
end
```

Two rules the example follows. A `noul` question's `criteria` keys are the
**strings** `["true"]` / `["false"]` — `true` and `false` are keywords and
cannot be bare table keys, and a boolean key fails at encode time with
`cannot use a value as a JSON object key`. And format with
`string.format("%s: %.2f", …)`, calling string methods with the colon,
`s:format(a)`, never `("x").format(a)`: Lua parses that as a call of the
literal and shifts the arguments left, so `("x{}y").format("a")` prints `a`.

Iterate arrays with `ipairs`, and answer maps with `pairs`; `pairs` over
an answers map has no order, so print in a fixed key order when the order
matters.

`state` is what the questions are about — a string, or a table of related
context. `questions` maps each question's key to the question, and each
answer comes back under the same key. Three question types exist:
`noul` (a yes/no; the answer's `noul` is the probability the condition
holds), `choice` (`criteria` maps each option's key to its description; the
answer's `choice` is one of those keys), and `score` (`criteria` lists the
levels lowest first; the answer's `score` is an index into it). Every
numeric answer carries an optional `confidence`.

`type` is optional: left out, it is read from the shape of `criteria` —
an object with `true` and `false` keys is a `noul`, any other object is a
`choice`, and an array is a `score`. A question that states a `type` is
held to it, and jinn answers `noul`, `choice`, and `score` only — `box`
and any other word raise, naming the question's key and the reason.

**Check `type` before reading a number.** A question the provider declined
comes back as `{ type = "refusal" }` under its key and the call does not
raise — "not answered" is never a safe or negative verdict, so a refusal
must not be read as `0.0`. Everything else raises, under the same one
failure model as `jinn.llm.request`: a transport failure, a non-200 (with
the server's `error` sentence — the help sentence naming `<leader>sd` when
no decision model is picked and the call names none), and a 200 whose body
cannot be decoded. Wrap it in `pcall`.

`model` is optional: absent, the call uses the decision model picked in
`<leader>sd`; present, it names one call's model in `provider/model` form —
the same shape the picker stores — as in
`jinn.llm.decide{ model = "openrouter/typesafe/jev-1.14", ... }`. A bare
`jinn.llm.decide` resolves `/decide` against `JINN_PORT` exactly as
`jinn.llm.request` resolves `/run`, so the "From a bare terminal" rules
below apply the same way. Pick the model first; see `models-and-providers.md`.

Each call leaves a **node** in the session tree, nested under the session
the script ran in (the one `JINN_SESSION_ID` names) — a read-only record
of the state, each question, and each answer. Open it to see the call;
its cost rolls into the calling session's total, and the status bar names
the model that answered. A call that raises leaves no node.

The chat model reaches the same wire without a script: the **`decide`
tool** takes `state`, `questions` (the same map, any mix of types), and an
optional `model`, and answers one line per question — `is_bug: 0.96`,
`team: payments (payments 0.93, account 0.07)`, `severity: 2.20 (blocking)`,
or `is_bug: refused`. With no model named and none picked, the tool's
result is the help sentence naming `<leader>sd`, so the model can tell you
what to do. A tool call leaves the same node under the chat session, linked
from the chat log's `decide` entry the way a subagent is.

## Export a session (a file's path from a script)

**`jinn.session.export{ session_id = …, path = …? }`** asks the launching
instance to write one session to a self-contained file and hands back
`{ path = "…" }` — the file's absolute path, **on the instance's disk**.
It is the terminal's `/export` for a script: the same file, the same
default name, the same format rules. There is no upload; what happens to
the file next is the script's own business.

```lua
-- share.lua — export the session that launched this script, then do
-- whatever the destination needs with the file.
local ok, reply = pcall(jinn.session.export, {
    session_id = jinn.env.get("JINN_SESSION_ID"),   -- the calling session
})
if not ok then
    jinn.stdio.eprint(tostring(reply):match("^[^\n]*"))  -- the message, not the traceback
    return 1
end
jinn.proc.run{ program = "s3cmd", args = { "put", reply.path, "s3://my-bucket/" } }
```

**Which session.** `session_id` is required. `JINN_SESSION_ID` names the
session that launched the script (the bash tool exports it); for any other
session, read its id from the TUI or the web UI, or list the live ones
with `GET /sessions` over `jinn.http.request`. Any session the instance
knows exports by id — loaded, unloaded, or **archived** — and an archived
one is not activated.

**Where it lands.** `path` is optional. Absent writes `chat-export.html` in
the session's working directory, climbing to `chat-export-2.html` while the
name is taken. A relative `path` is relative to the **session's** working
directory, not the script's cwd; an absolute one is used as given. Missing
parent directories are created. The format follows the extension —
`.html`/`.htm`, `.md`/`.markdown` — and any other is refused.

**One failure model.** A transport failure, a non-200 (with the
instance's `error` sentence — a 404 for an unknown session, a 400 for an
extension with no renderer), and a 200 with no path all **raise**, with the
cause in the message. So the call sits inside `pcall` once, and
`ok == true` means a file exists. The wait does not count against
`--timeout`, like `jinn.llm.request`.

Without a script, the same export is `jinn remote export --session <id>`
from the shell, or `POST /export` over curl — `remote.md` has the body and
the error table.

## Serving MCP tools from Lua

One plain Lua file can be one MCP server. `jinn lua serve <script>` executes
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
args = ["lua", "serve", "<scripts>/foomart.lua"]
auto_enable = false
```

The scripts directory is **universal storage**. `jinn lua` leaves what
lives there alone. `jinn lua run <scripts>/summarize.lua` works by plain
path. Serve mode is where universality pays: a served script becomes a
cross-session MCP server rather than a one-off run. Keep loose single
files at the top, or one subdirectory per multi-file script. A script
`require`s modules rooted at its own directory, and subdirectories keep
two scripts' `util.lua` from colliding.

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
- **`jinn.tool` under plain `run` fails loudly**, naming `jinn lua serve`.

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
- **Binary is bytes, not text.** `res.body`, `jinn.fs.read`,
  `jinn.stdio.read`, and a child's `stdout`/`stderr` from
  `jinn.proc.run` return the raw bytes as an 8-bit clean Lua string, so
  a file, a download, or a child's output round-trips byte for byte
  through `io.open(…, "wb")` or `jinn.fs.write`. `jinn.proc.run` also
  takes `stdin` as raw bytes, written to the child and closed after the
  last byte. Where a value must be text — a JSON or TOML string, an HTTP
  header — a byte that is not UTF-8 raises, naming the key; nothing is
  ever replaced.
- **`jinn lua check` is a syntax gate.** It checks syntax alone.
- **A `/run` script needs `--timeout 0`.** The default 30-second budget
  kills a script holding an HTTP connection open for a turn. The server's
  own deadline bounds the request; the script's budget must not fire first.
