# Message hooks

A **hook** is a shell command jinn runs at a named moment, before jinn
acts on whatever triggered it. The hook's reply can let the action
proceed, change it, or stop it. Hooks are **off by default**: with no
`[[hooks]]` entry in `jinn.toml`, nothing runs and everything behaves as
it does without them.

## Configure a hook

Each hook is one `[[hooks]]` table in `~/.config/jinn/jinn.toml` (see
`configuration.md` for the edit protocol):

```toml
[[hooks]]
event = "user_prompt_submit"        # which moment, from the table below
command = "your-command"            # any shell command
timeout_secs = 30                   # default 30; 0 disables the limit
```

| Key              | Meaning                                                                                   |
| ---------------- | ----------------------------------------------------------------------------------------- |
| `event`          | The moment the hook fires. One of the names in the table below.                           |
| `command`        | A shell command. It runs through `sh -c`, so a script, a pipe, or a one-liner all work.   |
| `timeout_secs`   | How long the command may run. Defaults to `30`; `0` disables the limit.                   |

Every entry for the same `event` runs, in array order. The first reply
that stops the action ends the run; the entries after it do not run.

The section is in the shipped `jinn.toml`, commented out. Edits reload
without a restart: the entries are read each time a hook would fire.

## Shipped scripts

Hook scripts ship with jinn and install to `~/.config/jinn/hooks/`, kept
current across updates the way the bundled skills are. None runs until an
entry names it — the shipped config's entry is commented out.

| Script                    | Does                                                                                                                                        |
| ------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------- |
| `load-jinn-usage.lua`     | Loads the `jinn-usage` skill before a message that needs the manual: a term match on the prompt, then one question to the decision model.   |

To turn it on, uncomment the `[[hooks]]` entry at the bottom of the shipped
`jinn.toml`. The entry runs the script by path, so `~` expands in the shell:

```toml
[[hooks]]
event = "user_prompt_submit"
command = "jinn lua run ~/.config/jinn/hooks/load-jinn-usage.lua"
```

`load-jinn-usage.lua` checks `enabled_skills` first, so a session whose
skill filter withholds `jinn-usage` sends every message untouched. It
checks `loaded_skills` next: once the session holds the skill, the script
exits at once, asking the decision model nothing, so a follow-up question
costs no decision call and pins no second copy. When the decision model
cannot be reached, the message goes on without the skill — the hook never
stops or rewrites a message.

## The contract

Every hook, whatever its event, runs the same way.

- **A child process.** It runs in the session's working directory, the
  way the `bash` tool runs a command, with `JINN_SESSION_ID` and
  `JINN_PORT` exported. A `jinn lua` script therefore reaches the
  launching instance as any script does.
- **One JSON object on stdin.** It carries `hook_event_name`, `session_id`,
  `cwd`, and the fields the event adds. jinn ignores a field a hook did
  not read, and a hook ignores a field it does not know.
- **The reply is the exit code and stdout.** There is no other channel: a
  hook changes what happens only through its reply.

| Exit                  | Meaning                                                                           |
| --------------------- | --------------------------------------------------------------------------------- |
| `0`                   | Proceed. stdout is the reply; empty or non-JSON stdout proceeds with no effect.   |
| `2`                   | Stop. stderr is the reason, shown to the user.                                    |
| any other, a signal   | Stop. The reason names the cause.                                                 |
| `timeout_secs` pass   | Stop. The reason names the timeout.                                               |

A failing hook stops the action rather than letting it through: a hook
that crashes, times out, or is killed is a hook whose decision is
unknown, and the error names the cause so the fix is visible.

## Hooks

| Hook                   | Fires when                                                               | Can do                                                       |
| ---------------------- | ------------------------------------------------------------------------ | ------------------------------------------------------------ |
| `user_prompt_submit`   | A human sends a message, before anything of it reaches the transcript.   | Load skills, replace the text, or stop the send.             |

### `user_prompt_submit`

Fires for one thing only: a message a human typed, from any surface —
the terminal's input box, the web UI's composer, or a Discord thread
bound to a session.

Machine-written messages never run it, whatever they say: a bot wake-up,
a subagent's prompt, `jinn remote run`, `POST /run`, `/send`,
`tell_session`, a workflow, or another session's reply. There is nothing
to opt out of; a script cannot trigger the hook by writing text that
looks typed.

The typical use is a skill chooser: a small Lua script asks a decision
model which skills fit the message, and the reply loads them, so the
model sees only the skills it needs instead of one large guide.

#### Input

One JSON object arrives on stdin:

```json
{
  "hook_event_name": "UserPromptSubmit",
  "prompt": "review the auth flow in src/login.rs",
  "session_id": "0197…",
  "cwd": "/home/me/repo",
  "skills": [
    { "name": "code-review", "description": "Reviews a diff for bugs." },
    { "name": "rust-programming", "description": "Idiomatic Rust." }
  ],
  "enabled_skills": ["code-review"],
  "loaded_skills": [],
  "tools": ["bash", "decide", "mcp__github__create_pr"],
  "enabled_tools": ["bash", "mcp__github__create_pr"],
  "mcp_servers": ["github", "overgraph"],
  "enabled_mcp_servers": ["github"]
}
```

| Field                     | Meaning                                                                                                            |
| ------------------------- | ------------------------------------------------------------------------------------------------------------------ |
| `hook_event_name`         | `"UserPromptSubmit"`.                                                                                              |
| `prompt`                  | The message's text, as the earlier entries' replies left it.                                                       |
| `session_id`              | The session the message is for.                                                                                    |
| `cwd`                     | The session's working directory, which is also the child's cwd.                                                    |
| `skills`                  | Every skill the session discovered: `{ name, description }` pairs — the same list the Skills picker shows.         |
| `enabled_skills`          | The names from `skills` the session's filter permits: the ones `load_skills` may name without the send refusing.   |
| `loaded_skills`           | The names from `enabled_skills` whose body is already in the session: there is nothing to load.                    |
| `tools`                   | Every tool the session's provider offers it, by name — the list its prompt offers.                                 |
| `enabled_tools`           | The names from `tools` the session's tool filter permits.                                                          |
| `mcp_servers`             | Every MCP server configured in `jinn.toml`, by name.                                                               |
| `enabled_mcp_servers`     | The names from `mcp_servers` the session has enabled.                                                              |

The shape is the cross-tool one, so a hook script written for another
agent runs here; jinn adds the skills, tools, and MCP server fields. A
hook that reads only `prompt` needs nothing else. The example above shows
a session whose filter withholds `rust-programming`: it is still listed
under `skills`, and absent from `enabled_skills`. Its tool filter
withholds `decide` the same way.

Each enabled list keeps its catalog's order. `tools` and `mcp_servers`
are sorted case-insensitively; `skills` is in discovery order. Every
array is present even when empty.

`loaded_skills` holds a skill only while the session's filter still
permits it. A skill that is in the session but has since been withheld is
in neither list: a hook that names it in `load_skills` is refused.

#### Reply

Exit `0` with a JSON object on stdout is the reply. Three keys do
something; any other key is ignored, never an error. A later entry sees
the message as the earlier replies left it.

| Key              | Effect                                                                                                                                                                                                                                           |
| ---------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `continue`       | `false` stops the send; `reason` is why. A missing `reason` reads as a default sentence.                                                                                                                                                         |
| `load_skills`    | An array of skill names. Each loads exactly as the `skill` tool loads it — a pinned `<skill name="…">` result in history — and lands before the message. A skill already in the session is skipped, and a name repeated in one run loads once.   |
| `replace_text`   | The text to send instead of the message. `#prompt` and `@attachment` tokens in it expand as they do for a typed message.                                                                                                                         |
| `pin`            | `true` pins the message being sent, at the relative position. Absent leaves it unpinned.                                                                                                                                                             |
| `land`           | Entries the hook writes, landed in history before the message: `[{ text, pinned, position }]`, each pinned or not as it says.                                                                                                                      |

A skill the session has not discovered, or one its filter withholds, stops
the send with an error naming the skill. A hook that wants to load a skill
only when it can therefore checks `enabled_skills`, not `skills`, and one
that wants to load it only once checks `loaded_skills` too — the send goes
on either way, but asking for a skill the session has costs nothing.

A landed entry is a `User` entry, stored verbatim and drawn in the
transcript like a typed message. `User` is in context by default, so the
entry reaches the model pinned or not; unpinned, the auto-pruners and
compaction may exclude it like any other entry, and `x`/`r` act on it the
same way. Pinned, it sits at the relative position and survives every fold
or clear. `pin` and `land` are independent: one reply may do either, both,
or neither, beside any of the other keys.

Each landed entry names where it lands with `position`, a string with one
value today, `"before"`: before the hooked message, in history, the way a
loaded skill lands. An entry that omits it lands before the message too. A
`position` jinn does not know makes the whole reply unreadable, and an
unreadable reply is treated as no opinion — the send goes on with nothing
of it applied, `pin` included.

#### What the user sees

The message is **held** while the hooks run: it is in no history, the
session is idle, and no turn exists for it. A second message typed during
a hold waits behind the first and is hooked in order when the first
settles.

- **Terminal** — the input box keeps its border and height. Its message
  line shows the text dimmed, keystrokes into the box do nothing, and the
  border's badge reads `[HOOK] hook running`, with `HOOK` in green and the
  rest in cyan. Press `<esc>` to cancel: the running hook is killed,
  nothing is sent, no error is shown, and the message returns to the
  composer as it was typed.
- **Web UI** — the message appears at once, as it does today. A reply that
  stops the send removes it and shows the reason.
- **Discord** — a held message gets no reply until the hooks finish. A
  stopped send replies with the reason.

On **proceed**, the message, as amended, is sent as usual; a loaded skill
is in history before it. On **stop**, nothing is sent and no turn starts;
the session's history gains the user's message followed by an error line
carrying the reason, so the refusal is a fact in the transcript.

#### Example: a skill chooser

The script reads the skills the session discovered, asks the decision
model which ones the message needs — one yes/no question per skill — and
replies with the names to load.

```lua
-- choose-skills.lua — a user_prompt_submit hook.
-- Asks the decision model which discovered skills the message needs, and
-- replies with the ones to load.

local input = jinn.json.decode(jinn.stdio.read())
local skills = input.skills or {}
if #skills == 0 then
    return 0                                   -- nothing to choose from
end

-- One yes/no question per skill, keyed by the skill's name.
local questions = {}
for _, skill in ipairs(skills) do
    questions[skill.name] = {
        type = "noul",
        instructions = string.format(
            "Does this message need the %s skill? %s",
            skill.name, skill.description
        ),
    }
end

local ok, reply = pcall(jinn.llm.decide, {
    state = input.prompt,
    questions = questions,
})

-- A decision that could not be made is no reason to refuse the message:
-- proceed and send it untouched.
if not ok then
    return 0
end

local load = {}
for _, skill in ipairs(skills) do
    local answer = reply.answers[skill.name]
    -- `type` is checked first: a refused question is { type = "refusal" }
    -- and must not be read as 0.0.
    if answer ~= nil and answer.type == "noul" and answer.noul > 0.5 then
        table.insert(load, skill.name)
    end
end

print(jinn.json.encode({ load_skills = load }))
return 0
```

Three rules the script follows.

- **A failure proceeds.** Any exit other than `0` or `2` stops the send,
  so a script that raises refuses the message by accident. `pcall` plus
  `return 0` sends it untouched instead.
- **`type` before a number.** A question the provider declined comes back
  as `{ type = "refusal" }` and does not raise; reading its `noul` would
  be reading a missing field.
- **The reply is the only channel.** The script changes the send only
  through its stdout. It cannot load a skill or edit the message any other
  way, and there is no route to call mid-run.

Each decision call is logged like any other: it leaves a node in the
session tree under the session the hook ran for, showing what was asked,
what answered, and what it cost. A hook that asks once per message
therefore adds one node per message. (See `lua.md` for the rest of
`jinn.llm.decide`.)

To stop a message from Lua, print the reason to stderr and exit `2`:

```lua
jinn.stdio.eprint("This session is for reviewing; questions go in the other one.")
return 2
```

To rewrite it, reply with `replace_text`:

```lua
print(jinn.json.encode({
    replace_text = input.prompt .. "\n\nCite the file and line for every claim.",
}))
return 0
```

To pin the message itself — it stays in context through prune and
compaction, at its place in history — reply with `pin`:

```lua
print(jinn.json.encode({ pin = true }))
return 0
```

To land an entry of your own before the message, reply with `land`. Each
entry is pinned or not as it says, and names where it lands:

```lua
print(jinn.json.encode({
    land = {
        { text = "The API key is `sk-...`; reuse it for every request.", pinned = true, position = "before" },
    },
}))
return 0
```

A pinned landed entry stays in context through prune and compaction, like
a pinned message. An unpinned one is an ordinary message as far as context
is concerned: it reaches the model now, and the auto-pruners may exclude it
later. `load_skills`, `land`, and the message land in that order.

#### Testing a hook

Run the entry by hand with the input on stdin, the way jinn does:

```sh
printf '%s' '{"hook_event_name":"UserPromptSubmit","prompt":"hello","session_id":"","cwd":"'"$PWD"'","skills":[],"enabled_skills":[],"loaded_skills":[],"tools":[],"enabled_tools":[],"mcp_servers":[],"enabled_mcp_servers":[]}' \
  | jinn lua run ~/.config/jinn/hooks/load-jinn-usage.lua
```

A JSON object on stdout is the reply; the exit code is the decision. A
`jinn lua` script needs `JINN_SESSION_ID` and `JINN_PORT` only to reach
the instance, so a script that calls `jinn.llm.decide` wants both
exported; run it from inside a session's `bash` tool to get them for free.
