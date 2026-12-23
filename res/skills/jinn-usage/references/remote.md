# Remote: messaging a running instance from outside

Every running jinn instance serves an **unauthenticated HTTP control surface
on loopback** and registers itself in an instance registry. Scripts, hooks,
or plain `curl` can deliver a message into a live session of that instance,
ask it to run one provider request and wait for the reply, or write one
session to a file and get its path back. The
`jinn remote` subcommand is the friendly client for the same surface; use
it first. Reach for curl when you're already in a shell script or hook.

**`/send` is strictly delivery** into an existing live session — bot
sessions and read-only sessions (one whose save the store refused) are
refused — and answers with an ack, not a reply.
**`/run` is the one external path that creates a session**: it builds a
fresh one from the request's prompt and profile, runs the turn, answers
with the reply, and archives the session. That session is an **automated**
session — its own kind, yellow in the session list, `[automated]` on the
status row — and it is parented to the session that ran the script when a
jinn session did: the bash tool exports `JINN_SESSION_ID` to every command
it runs, and the Lua host's `http` capability stamps it on every request
as `X-Jinn-Session`, so a script's `POST /run` names its caller without the
script knowing any session id. The parent is provenance only — nothing
reports the run's completion back to it (that is what bots are for) — but
cancelling the parent stops the run, like any child. The listener binds
loopback only, and the OS user boundary is the security model, same as the
canvas server.

## Find instances

| Command                                               | What it does                                                                                                                                                                               |
| ----------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `jinn remote instances`                               | One row per running instance: PID, PORT, STARTED, CWD                                                                                                                                      |
| `jinn remote endpoints <model>`                       | The model's routing tags, one per line; the seeded one marked `*`. Asks the instance, so it is the same list `/run` validates against. Empty list: exit 1, the provider has no endpoints   |
| `jinn remote export --session <id> [--path <dest>]`   | Write one session to a self-contained file on the instance and print its path. Loaded, unloaded, or archived — found by id, never activated                                                |
| `jinn remote send`                                    | Deliver a message (flags below)                                                                                                                                                            |

Each running instance registers `{pid, port, cwd, started_at}` in a registry
file under the state dir. Omit the instance and **the newest one is the
target**; `--instance <pid>` picks a specific one. Every reader probes
each row's port and prunes the row once it stops answering, so a killed
instance drops out of every listing at once, ahead of the row rewrite on
disk.

## Send: queue vs steer

| Flag                | Meaning                                                                                                                |
| ------------------- | ---------------------------------------------------------------------------------------------------------------------- |
| `--queue`           | Default. Waits until the session's current turn finishes, then runs as the user's next turn                            |
| `--steer`           | Lands as a steering fragment at the session's next prompt-assembly boundary (mid-turn guidance, leaves work running)   |
| `--instance <pid>`  | Target a specific instance by PID; the default target is the newest                                                    |

A steer aimed at an **idle** session falls back to queue delivery; the CLI
prints `(idle target; the steer was delivered as a queue message)`, so a
script survives the race between its check and the session going idle.
`--queue` and `--steer` together are a usage error.

```bash
jinn remote send --session 01a1a05a-f0f3-77d6-8521-b48c3e420f40 "build finished"
jinn remote send --session 01a1a05a-f0f3-77d6-8521-b48c3e420f40 --steer "also run the tests"
jinn remote send --instance 4242 --session 01a1a05a-f0f3-77d6-8521-b48c3e420f40 "for that instance"
```

Errors are named sentences, exit 1: unknown `--session`, unknown
`--instance`, zero instances running.

## Run: one provider request, reply in hand

`jinn remote run` sends a prompt and a model — plus whatever else you
name: a tool set, a skill set, MCP servers, a persona — and **waits for
the reply**. The instance builds a fresh session for it, runs the turn,
and archives the session once the reply is out. **Only the
model and the route are inherited**: omit `--model` and the run uses the
calling session's model (found through `JINN_SESSION_ID`), else the
instance's seed model; omit `--endpoint` and it takes the calling
session's own route when the run lands on that session's model, else the
model's seed. Every other knob you omit
means *none of that thing*: a run starts with nothing enabled, and
each call supplies what it wants. The prompt it assembles comes from
your `behavioral` system template, so a line you have added to that
template rides into every run. The reply text goes to **stdout**; one
outcome line goes to **stderr**. Exit is 0 on success, 1 on an error or a
timeout, 2 on a bad flag.

```bash
# The minimum: a prompt alone — the seed model, the bare model, nothing else.
jinn remote run --prompt "hello world"

# Or name the model for this one run.
jinn remote run --prompt "hello world" --model zai/glm-5.3-flash

# Add an allow-list of tools.
jinn remote run --prompt "summarize this" --model openrouter/anthropic/claude-sonnet-4 --tools allow:bash,session_search

# The prompt on stdin, every knob named.
some-cmd | jinn remote run --prompt-file - \
  --model openrouter/openai/gpt-5 \
  --tools allow:bash,session_search --skills allow:rust-programming \
  --mcp github,filesystem --persona reviewer --reasoning-effort high \
  --context-files --timeout 900
```

| Flag                        | Meaning                                                                                                                                            |
| --------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------- |
| `--prompt <text>`           | The prompt. One of `--prompt`/`--prompt-file` is required; both together is a usage error                                                          |
| `--prompt-file <path>`      | Read the prompt from this file; `-` reads stdin                                                                                                    |
| `--model <id>`              | Optional. Absent = the calling session's model, else the seed model. An id or a configured alias                                                   |
| `--tools <mode:names>`      | `allow:bash,session_search` or `deny:spawn_subagent` — the `[tools.tool_filter]` spelling; absent = no tools. Globs are allowed (`deny:spawn_*`)   |
| `--skills <mode:names>`     | Same shape for the skill filter; absent = no skills                                                                                                |
| `--mcp <a,b>`               | Enable these configured `[mcp.<name>]` servers for the run; absent = none                                                                          |
| `--persona <name>`          | A loaded persona; absent is `empty`, the shipped one with no body                                                                                  |
| `--reasoning-effort <l>`    | `minimal`/`low`/`medium`/`high`/`xhigh`/`max`; absent = the model's own default                                                                    |
| `--context-files`           | Turn on environment discovery: the user's `_static.md` and `AGENTS.md`/`CLAUDE.md` from the run's cwd go into the system prompt; off by default    |
| `--endpoint <tag>`          | Must name the model's seeded endpoint (see below); absent = no check                                                                               |
| `--timeout <secs>`          | How long the instance holds the turn; `0` (default) = the instance's ten-minute default                                                            |
| `--instance <pid>`          | Target a specific instance; the default target is the newest                                                                                       |

**The four withheld tools.** `conclude`, `notify_parent`, `spawn_subagent`,
and `load_bot` are withheld from every run whatever the filter says — they
only mean something inside a session tree, and a run is a provider call.

**The session is visible while it works.** A run is an ordinary session in
the sidebar (and the web UI's rail) for the length of its turn, then moves
to the Archive picker. Nothing in the TUI or the page moves to it: the
active session and the viewed session stay where you left them.

**`--endpoint` is a selector.** An endpoint seed is a per-model value in
`providers.toml`. A session's route belongs to the model it was chosen on:
without the flag the run takes the calling session's route when the run's
model is that session's model, else routes through the seed; with the flag
it routes through the named tag for this one request, whatever either
says. The tag must be one of the model's —
`jinn remote endpoints <model>` lists them — and a model whose provider
has no endpoints refuses the flag. The flag is optional and most runs
omit it.

**The two zeros.** `--timeout 0` on the client sends no timeout, so the
instance applies its ten-minute default. `jinn lua --timeout 0` disables
Lua's own wall clock entirely — a batch of long turns needs that, or the
thirty-second script budget kills it.

## The HTTP surface (plain curl)

| Route         | Method   | Purpose                                                                                    |
| ------------- | -------- | ------------------------------------------------------------------------------------------ |
| `/health`     | GET      | `{"pid":…,"version":"…","port":…}` (liveness probe)                                        |
| `/sessions`   | GET      | Live sessions: `id`, `title`, `phase` (`idle`/`streaming`/`working`/`cancelling`), `bot`   |
| `/send`       | POST     | Deliver a message into a live session; JSON body                                           |
| `/run`        | POST     | Run one provider request in a fresh session and wait for the reply; JSON body              |
| `/decide`     | POST     | Ask a decision model typed questions about a state; JSON body; leaves a read-only node     |
| `/export`     | POST     | Write one session to a file on the instance; JSON body; answers with the written path      |

The port comes from `jinn remote instances` (or the registry); discovery
runs through jinn. All requests are plain `http://127.0.0.1:<port>/…`.

```bash
PORT=$(jinn remote instances | awk 'NR==2{print $2}')
SESS=$(curl -s http://127.0.0.1:$PORT/sessions | jq -r '.sessions[0].id')

# Queue a message (Content-Type is required; without it: 400).
curl -s -X POST http://127.0.0.1:$PORT/send \
  -H 'Content-Type: application/json' \
  -d "{\"session_id\":\"$SESS\",\"text\":\"hello via curl\"}"
# → {"status":"queued","session_id":"01a1a05a-…","fell_back":false}

# Steer instead:
curl -s -X POST http://127.0.0.1:$PORT/send -H 'Content-Type: application/json' \
  -d "{\"session_id\":\"$SESS\",\"text\":\"change course\",\"mode\":\"steer\"}"
# → {"status":"steered",…,"fell_back":false}   (busy target)
# → {"status":"queued",…,"fell_back":true}     (idle target; fell back)
```

The send body is `{"session_id": …, "text": …, "mode": "queue"|"steer"}`;
`mode` is optional and defaults to `queue`. Error responses are JSON
`{"error": "…"}`:

| Situation                          | Status   | Error body says                                                            |
| ---------------------------------- | -------- | -------------------------------------------------------------------------- |
| Missing/incorrect `Content-Type`   | 400      | `malformed request body: …`                                                |
| Session id of another shape        | 400      | `session_id is not a valid session id`                                     |
| `text` missing                     | 400      | `text must not be empty`                                                   |
| Target is a bot session            | 400      | `session … is a bot run; external delivery does not target bot sessions`   |
| Ended or unknown session id        | 404      | `no live session with id …`                                                |

### `/run` over curl

```bash
PORT=$(jinn remote instances | awk 'NR==2{print $2}')

# The minimum: a prompt alone — the seed model.
curl -s -X POST http://127.0.0.1:$PORT/run \
  -H 'Content-Type: application/json' \
  -d '{"prompt":"hello world"}'

# With a model named for this one run.
curl -s -X POST http://127.0.0.1:$PORT/run \
  -H 'Content-Type: application/json' \
  -d '{"prompt":"hello world","model":"zai/glm-5.3-flash"}'
# → {"text":"…the reply…","outcome":"succeeded","session_id":"01a1a05a-…"}

# With tools and a persona added.
curl -s -X POST http://127.0.0.1:$PORT/run \
  -H 'Content-Type: application/json' \
  -d '{"prompt":"summarize this","model":"openrouter/anthropic/claude-sonnet-4","tools":{"mode":"allow","names":["bash","session_search"]},"persona":"reviewer"}'
```

The body is the `RunRequest`. **`prompt` is required; `model` is
optional** (absent: the caller's model, else the seed); every other
field is a knob you add, and absent means none of it:

| Field                 | Shape                                                                        | Absent means                                                                          |
| --------------------- | ---------------------------------------------------------------------------- | ------------------------------------------------------------------------------------- |
| `prompt`              | string, required, non-blank                                                  | —                                                                                     |
| `model`               | string: an expanded id or an alias. Optional                                 | the caller's model, else the seed                                                     |
| `tools` / `skills`    | `{"mode":"allow"\|"deny","names":[…]}`                                       | no tools / no skills                                                                  |
| `mcp`                 | `[name, …]`                                                                  | no server                                                                             |
| `persona`             | string: a loaded persona's name; it must carry a `<compaction>` block        | `empty`, no body                                                                      |
| `cwd`                 | string: an absolute path to an existing directory; where the run is rooted   | the parent session's cwd, else the instance's                                         |
| `reasoning_effort`    | one of the lowercase level names                                             | the model's default                                                                   |
| `context_files`       | `true`                                                                       | no environment discovery: `_static.md` and the cwd's context files are both skipped   |
| `endpoint`            | string: a routing tag from `jinn remote endpoints <model>`                   | the model's seed                                                                      |
| `timeout_secs`        | integer; `0` = the default                                                   | the ten-minute default                                                                |

The reply is `{"text": …, "outcome": "succeeded"|"error"|"canceled", "session_id": …}`.
`text` is the last thing the assistant wrote — the error text when the
turn ended in an error, the partial text when the deadline passed. A
timeout answers **504** with `outcome: "canceled"` after cancelling the
turn.

| Situation                                    | Status   | Error body says                                                                 |
| -------------------------------------------- | -------- | ------------------------------------------------------------------------------- |
| `prompt` missing or blank                    | 400      | `prompt must not be empty`                                                      |
| `model` missing                              | 400      | `model must be named: a run inherits nothing`                                   |
| Unknown `model`                              | 400      | `unknown model: …`                                                              |
| Unknown `persona`                            | 400      | `unknown persona: …`                                                            |
| `persona` carries no `<compaction>` block    | 400      | `persona \`X\` carries no <compaction> block: …`                                |
| Unknown `mcp` name                           | 400      | `no [mcp.<name>] server is configured`                                          |
| `endpoint` not among the model's             | 400      | `endpoint \`…\` is not one of \`…\`'s endpoints; known: …`                      |
| `endpoint` on a provider with no endpoints   | 400      | `\`…\`'s provider has no endpoints to route through`                            |
| the endpoint list cannot be read             | 400      | `could not list \`…\`'s endpoints: …` — never a silent fall to the seed         |
| `timeout_secs` above 3600                    | 400      | `timeout_secs must be at most 3600`                                             |
| `cwd` not absolute, or not a directory       | 400      | `cwd \`/path\` is not usable: must be an absolute path` / `no such directory`   |
| The deadline passed                          | 504      | (a `RunResponse` with `outcome: canceled`)                                      |

### `/decide` over curl

`POST /decide` asks a **decision model** typed questions about a `state`
and answers one calibrated result per question — a probability, a pick, or
a position on a scale. It runs no turn: one call, one answer map. Each
call leaves a **node** in the session tree — a read-only record of what
was asked and what answered — nested under the session the
`X-Jinn-Session` header names, or top-level when it names none. Open it
to see the call; the status bar names the model that answered. `model` is
optional; absent, the picked decision model
(<leader>sd`) is used. Three question types: `noul` (yes/no), `choice`
(pick one of `criteria`'s keys), `score` (an index into `criteria`'s
levels, lowest first). `"type"` is optional: left out, it is read from the
shape of `criteria` — an object with `true` and `false` keys is a `noul`,
any other object is a `choice`, and an array is a `score`. A question
that states a `type` is held to it, and jinn answers `noul`, `choice`, and
`score` only; `box` and any other word are a 400 naming the question's key.

```bash
PORT=$(jinn remote instances | awk 'NR==2{print $2}')

curl -s -X POST http://127.0.0.1:$PORT/decide \
  -H 'Content-Type: application/json' \
  -d '{
    "state": "My checkout page shows a blank screen after I click Pay.",
    "questions": {
      "is_bug": { "type": "noul", "instructions": "Is the customer reporting a software defect?" },
      "team":   { "type": "choice", "instructions": "Which team should own this ticket?",
                  "criteria": { "account": "Login or profile", "payments": "Checkout or billing" } }
    }
  }'
# → {"answers":{"is_bug":{"type":"noul","noul":0.96,"confidence":0.9},
#               "team":{"type":"choice","choice":"payments","probabilities":{"account":0.07,"payments":0.93}}},
#    "model":"typesafe/jev-1.14"}
```

The reply's `model` is the model as OpenRouter names it — the slug without
jinn's `provider/` prefix. A `model` you send is in `provider/model` form
(the picker's shape); the route looks it up and sends OpenRouter the slug.
The chat model reaches the same wire through the `decide` tool.

A question the provider declined comes back as `{"type":"refusal"}` under
its key — never as a number, so never read a refusal as `0.0`. The same
`ErrorBody` shape `/run` uses carries every refusal:

| Case                                     | Status   | `error`                                             |
| ---------------------------------------- | -------- | --------------------------------------------------- |
| No `model`, none picked                  | 400      | the help sentence, naming `<leader>sd`              |
| `model` unknown to the registry          | 400      | `unknown model \`…\`: …`                            |
| `model` not on OpenRouter                | 400      | says decision calls are served by OpenRouter        |
| The OpenRouter provider has no API key   | 400      | names the env var the key is read from              |
| The provider fails                       | 502      | the upstream's sentence                             |

### `/export` over curl

The body names the session and, optionally, a destination. The reply names
the file the instance wrote — on the **instance's** disk, so a relative
`path` is relative to the session's working directory, never to yours.

```bash
PORT=$(jinn remote instances | awk 'NR==2{print $2}')

# The minimum: a session id. Writes chat-export.html in its cwd.
curl -s -X POST http://127.0.0.1:$PORT/export \
  -H 'content-type: application/json' \
  -d '{"session_id":"01a1a05a-f0f3-77d6-8521-b48c3e420f40"}'
# → {"session_id":"01a1a05a-…","path":"/home/me/project/chat-export.html"}

# A destination: absolute, `~`-prefixed, or relative to the session's cwd.
# The format follows the extension.
curl -s -X POST http://127.0.0.1:$PORT/export \
  -H 'content-type: application/json' \
  -d '{"session_id":"01a1a05a-…","path":"notes/chat.md"}'
```

Any session the instance knows exports by id — loaded, unloaded, or
archived — and an archived one stays archived. An absent `path` writes
`chat-export.html` in the session's working directory, climbing to
`chat-export-2.html` and on while the name is taken; a destination whose
parent directories do not exist yet has them created. The same `ErrorBody`
shape every route uses carries each refusal:

| Case                                        | Status   | `error`                                         |
| ------------------------------------------- | -------- | ----------------------------------------------- |
| `session_id` not a UUID                     | 400      | `session_id is not a valid session id`          |
| No loaded or stored session has that id     | 404      | names the id                                    |
| An extension with no renderer (`.txt`)      | 400      | names the extension and the supported set       |
| A relative `path` that cannot be resolved   | 400      | the path resolver's sentence                    |
| The file cannot be written                  | 500      | names the path and the filesystem's complaint   |
| The instance does not answer in 120 s       | 500      | says the export did not answer                  |

A busy session exports: the file is whatever the session holds at one
instant, and nothing waits for the turn to finish.

The bind lives in `jinn.toml` (see `configuration.md` for the path and
the reload categories; a bind edit takes effect at once):

```toml
[remote]
# bind = "127.0.0.1:0"   # default: loopback, OS-assigned ephemeral port
```

Port `0` means the OS picks a free port at launch, so concurrent instances
each get their own; the resolved port is what `jinn remote instances`
reports. The launch refuses a non-loopback bind, keeping the surface
loopback-only. A bind edit rebinds the running surface at once; the
dashboard row names the new port.

## Gotchas

- **An export lands on the instance, not the caller.** `/export` and
  `jinn remote export` write the file where jinn runs; the reply is a path
  on that machine. To get the bytes elsewhere, move them from there.
- **The CLI needs the instance running.** `jinn remote
  instances` reads the registry, then probes each port. A crashed instance
  leaves a stale row that the probe filters out of every listing.
  Conversely, a *running* instance from a build that predates `[remote]`
  exposes only its dashboard; the registry row exists solely for builds
  with the remote slice.
- **`jinn remote` touches only the delivery path.** It is a short-lived
  HTTP client. `--db-path` stays optional for it, debug builds included.
- **Ack ≠ turn start.** A `200` means the message was accepted onto the
  delivery path (queued or steered). Delivery happens when the agent
  picks the message up on its next turn or boundary.
- **`Cancelling` counts as busy** for steer routing. A steer during a
  cancel drain is accepted and lands at the next boundary; the turn
  finishes unwinding before any new turn starts.
- **`/run` is synchronous and serial.** One request is one session; the
  instance runs as many as arrive concurrently, and the caller owns any
  batching or parallelism. For a Lua loop over a file of prompts, see
  `lua.md`'s "Make a provider request".
- **A run inherits nothing** except the directory it is in. Not the
  active session's model, not the instance's `[tools]`/`[skills]`
  filters, not its auto-enabled MCP servers, not `_static.md` or the
  cwd's `AGENTS.md`. The request names what it wants; what it leaves
  out is off. The one thing a run does take from its caller is the cwd:
  the `cwd` knob when given, else the parent session's cwd when the
  request names a parent, else the instance's own — because a
  file-reading run needs a directory and cannot otherwise name one.
  `model` and `endpoint` are the two it takes from the caller first: the
  session's own model and route when the request names neither. A request
  that names another model takes no route from the caller.
- **A run's tool filter is always concrete.** Even with no `--tools`, the
  run carries an explicit allow-nothing filter holding the four withheld
  names, so the result is the same from every starting point.
