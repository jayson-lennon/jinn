# Message hooks (`user_prompt_submit`)

A **hook** is a shell command jinn runs when a message a human typed is
sent, before anything of it reaches the transcript. The hook can load
skills into the session, rewrite the message, or stop the send. The
typical use is a skill chooser: a small Luau script asks a decision model
which skills fit the message, and the reply loads them, so the model sees
only the skills it needs instead of one large guide.

Hooks are **off by default**: with no `[[hooks]]` entry, a send behaves
exactly as it does today.

## What fires a hook

One thing only: a message a human typed, from any surface — the terminal's
input box, the web UI's composer, or a Discord thread bound to a session.

Machine-written messages never run a hook, whatever they say: a bot
wake-up, a subagent's prompt, `jinn remote run`, `POST /run`, `/send`,
`tell_session`, a workflow, or another session's reply. There is nothing
to opt out of; a script cannot trigger a hook by writing text that looks
typed.

## Configure it

Each entry is a `[[hooks]]` table in `~/.config/jinn/jinn.toml` (see
`configuration.md` for the edit protocol). The section is in the shipped
file, commented out:

```toml
[[hooks]]
event = "user_prompt_submit"        # the only event today
command = "jinn luau run ~/.config/jinn/hooks/choose-skills.luau"
timeout_secs = 30                   # default 30; 0 disables the limit
```

Every entry with `event = "user_prompt_submit"` runs, in array order. A
later entry sees the message as the earlier replies left it. The first
reply that stops the send ends the run; the entries after it do not run.

Each entry runs as a child process in the session's working directory,
the way the `bash` tool runs a command, with `JINN_SESSION_ID` and
`JINN_PORT` exported. A `jinn luau` script therefore reaches the
launching instance as any script does — `jinn.llm.decide` posts to its
`/decide`, and `JINN_SESSION_ID` names the session.

## The input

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
  ]
}
```

`skills` lists every skill the session discovered — the same list the
Skills picker shows. The shape is the cross-tool one, so a hook script
written for another agent runs here; jinn adds `skills`. A hook that reads
only `prompt` needs nothing else.

## The reply

The hook's **exit code** decides how its output is read:

| Exit                | Meaning                                                            |
| ------------------- | ------------------------------------------------------------------ |
| `0`                 | Proceed. stdout is the reply; empty or non-JSON stdout means proceed with no effect. |
| `2`                 | Stop the send. stderr is the reason, shown to the user.            |
| any other, a signal | Stop the send. The reason names the cause.                         |
| `timeout_secs` pass | Stop the send. The reason names the timeout.                       |

Exit `0` with a JSON object on stdout is the reply. Three keys do
something; any other key is ignored, never an error:

| Key             | Effect                                                                         |
| --------------- | ------------------------------------------------------------------------------ |
| `continue`      | `false` stops the send; `reason` is why. A missing `reason` reads as a default sentence. |
| `load_skills`   | An array of skill names. Each loads exactly as the `skill` tool loads it — a pinned `<skill name="…">` result in history — and lands before the message. |
| `replace_text`  | The text to send instead of the message. `#prompt` and `@attachment` tokens in it expand as they do for a typed message. |

A skill the session has not discovered, or one its filter withholds, stops
the send with an error naming the skill.

## What the user sees

The message is **held** while the hooks run: it is in no history, the
session is idle, and no turn exists for it. In the terminal, the input box
keeps its border and height; its message line shows the text dimmed with a
`hook running…` marker, the badge reads `HOOK`, and keystrokes into the box
do nothing. Press `<esc>` to cancel: the running hook is killed, nothing is
sent, no error is shown, and the message returns to the composer as it was
typed. In the web UI the message appears at once as it does today; a reply
that stops the send removes it and shows the reason. On Discord, a held
message gets no reply until the hooks finish; a stopped send replies with
the reason.

A second message typed during a hold waits behind the first and is hooked
in order when the first settles.

- On **proceed**, the message — as amended — is sent as usual. A loaded
  skill is in history before it.
- On **stop**, nothing is sent and no turn starts. The session's history
  gains the user's message followed by an error line carrying the reason,
  so the refusal is a fact in the transcript.

A **failing** hook stops the send rather than letting the message through:
a hook that crashes, times out, or is killed is a hook whose decision is
unknown, and the error names the cause so the fix is visible.

## A worked script: choose skills

The script reads the skills the session discovered, asks the decision
model which ones the message needs — one yes/no question per skill — and
replies with the names to load. It runs as `jinn luau run
choose-skills.luau` and reads its input from stdin.

```lua
-- choose-skills.luau — a user_prompt_submit hook.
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
therefore adds one node per message; open the session tree to see them.
(See `luau.md` for the rest of `jinn.llm.decide`.)

To stop a message from Luau, print the reason to stderr and exit `2`:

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

## Testing a hook

Run the entry by hand with the input on stdin, the way jinn does:

```sh
printf '%s' '{"hook_event_name":"UserPromptSubmit","prompt":"hello","session_id":"","cwd":"'"$PWD"'","skills":[]}' \
  | jinn luau run ~/.config/jinn/hooks/choose-skills.luau
```

A JSON object on stdout is the reply; the exit code is the decision. A
`jinn.luau` script needs `JINN_SESSION_ID` and `JINN_PORT` only to reach
the instance, so a script that calls `jinn.llm.decide` wants both exported;
run it from inside a session's `bash` tool to get them for free.
