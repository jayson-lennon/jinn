# System templates

A system template is the shape of the system prompt. Every session names
the one it renders, and the session's own facts fill it in. jinn ships three,
in `~/.config/jinn/system-templates/`:

| Template     | What rides in the prompt                                                                                                              | Reach for it when                                  |
| ------------ | ------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------- |
| `behavioral` | The full prompt: static section, persona, project context, tool guidance, skills, the reserved-argument conventions, date, and cwd     | everything (the default)                            |
| `freehand`   | Only the transcript contract and, when the `skill` tool is enabled, the skills list                                             | handing context management to the model ([Freehand](#freehand)) |
| `empty`      | The frontmatter alone, so the request carries your message and nothing else                                                   | the bare model: one-off requests, raw classification, testing        |

Pick one with the system template picker: `<leader>sY` from anywhere, or
`c` in the sidebar's **System Template** section at the very top. The
section's row shows the active session's template, prefixed `[EDIT]` in
cyan when that template self-edits.

To switch the template together with the persona, model, tools, skills,
and MCP servers in one go, save them as a **session profile** and load it
onto any session — `pickers-and-search.md` → [Session profile](pickers-and-search.md).

`empty` is the floor. It renders to nothing, so the model gets only your
message and the tools you've left on. It is the same prompt a `POST /run`
session gets (`remote.md`). Its file is frontmatter alone:

```jinja
+++
name = "empty"
description = "The bare model, with only your message."
+++
```

## The picker follows the two-key rule

Like the persona and model pickers, every row leads with two markers:
`★` on the seed and `●` on the session's value.

- `<enter>` switches this session to the highlighted template.
- `<c-enter>` also makes it the seed: the template every new session
  starts on.

The seed lives in `state.toml`. A new session takes its template from the
seed, and so does the replacement session jinn creates after you archive
the last one. A seed naming a template you later deleted falls back to
`behavioral`.

## A template is a file with frontmatter

The format is a persona's: `+++` TOML frontmatter, then the template body.

`behavioral.j2` ships exactly as follows — frontmatter, then one
`{% if %}` block per section, in order:

```jinja
+++
name = "behavioral"
description = "The full prompt: static section, persona, project context, tool guidance, skills, and environment."
+++
{% if static_section %}
{{ static_section }}

{% endif %}
{% if persona %}
{{ persona }}

{% endif %}
{% if context_files %}
{{ context_files }}

{% endif %}
{% if tool_guidance %}
{{ tool_guidance }}

{% endif %}
{% if skills %}
{{ skills }}

{% endif %}
{% if reserved_arguments %}
{{ reserved_arguments }}

{% endif %}
{% if date %}
{{ date }}

{% endif %}
{% if cwd %}
{{ cwd }}
{% endif %}
```

`freehand.j2` is the same shape with two sections, which is the whole
of what makes a session self-edit:

```jinja
+++
name = "freehand"
description = "The transcript contract and your skills."
+++
{% if self_edit %}
{{ self_edit }}

{% endif %}
{% if skills %}
{{ skills }}
{% endif %}
```

- `name` is the template's identity — what the picker shows and what a
  session stores. The filename is only storage; rename the file freely.
- `description` is the line the picker shows under the name.
- Both are required: a file carrying both loads, and a file missing
  either, or whose frontmatter fails to parse, is skipped with a warning
  naming the file, while the rest still load.
- Two files declaring one `name`: the later filename wins, as with
  personas.

A file you drop in the directory appears in the picker at once — the
directory is watched live. `jinn install` leaves a template you have
changed alone; `jinn install --builtins` is the one command that restores
the shipped copy over it.

## The template language

A template is [minijinja](https://docs.rs/minijinja) over nine optional
sections, and nothing else:

| Section              | Holds                                                                                     |
| -------------------- | ----------------------------------------------------------------------------------------- |
| `static_section`     | Your `_static.md`, under a `# jinn` heading                                                |
| `self_edit`          | The transcript contract: the file path, the edit rules, the status footer, image insertion |
| `persona`            | The active persona's body                                                                  |
| `context_files`      | Discovered project context files, under `# Project Context`                                |
| `tool_guidance`      | One `<tool_guidance>` block per tool that has guidelines                                   |
| `skills`             | The skills list, plus the `skill` tool's own guidance                                       |
| `reserved_arguments` | The `max_duration_secs` and `dump_to_path` conventions                                      |
| `date`               | `Current date: …`                                                                          |
| `cwd`                | `Current working directory: …`                                                             |

A section is either present or absent, so `{% if %}` is the whole of the
control flow a template needs:

```jinja
{% if persona %}
{{ persona }}

{% endif %}
```

The blank line sits inside the `{% if %}` block, after its section, so it
disappears with the section and an absent one leaves no gap. `{% if %}`
tests presence only. A misspelt section name fails the render, and the
session falls back to `behavioral` while jinn logs the slot it did not
recognize.

Each tool's schema (its name, its parameters, and the description that says
what it does) rides the request as its own `tools` field beside the system
prompt, so it is sent on every request regardless of what the template
places. The template controls only the prose about tools: `tool_guidance`
for the per-tool guidelines and `reserved_arguments` for the two
conventions. A template that drops both still sends every enabled tool's
schema.

The two reserved arguments are extra parameters jinn adds to every tool
call, whatever the tool is. `max_duration_secs` overrides how long that one
call may run before it is killed, in seconds, with `0` meaning no limit;
the interactive terminal tool rejects it, since it runs until killed.
`dump_to_path` writes that one call's full result to a file instead of
keeping it in the conversation, leaving only a short pointer behind. It is
for results too large to hold: the result leaves the context, so the model
has to read the file to see it again.

The `skills` section is derived, not chosen: it is present only when the
`skill` tool is in the request. Turning the tool off (`<leader>st`)
removes the list with it, since a catalog with no tool to load from is an
unactionable list.

**Toggles are absent sections.** Disabling tools empties `tool_guidance`
and `reserved_arguments`; disabling skills empties `skills`; a persona
with no body empties `persona`; a project with no context files empties
`context_files`. The same template serves every configuration.

## Self-editing follows the template

A session self-edits when its template renders the `self_edit` section,
and stops the moment you switch it to another, on the very next request,
even in the middle of a tool loop. Of the shipped templates, `freehand`
carries the section.

jinn decides by rendering: a template counts as self-editing when the
section's text comes out of the render, however the template is written.

Switching a session away from a self-editing template while one of its
edits is pending restores the pre-edit history and deletes
`transcript.json`. Switching back writes it fresh on the next request.
See [Freehand](#freehand) for the loop itself.

## Freehand

On `freehand`, jinn hands the model its own context to manage. For each
request it writes the conversation — exactly the message array it is
about to send, without the system prompt — to `transcript.json` in the
session's working directory. Whatever the model does to that file with
the shell during a tool call is adopted on the next request: shorten a
result, drop a turn, splice in an image.

- The last tool result of every follow-up request carries a one-line
  status footer in a `<harness>` block: `turn 7 | context 11455 tokens |
  1 min elapsed`.
- The first request after an edit lands carries one line above it:
  `you changed transcript.json: 9 entries → 6; your current tool call
  follows this note.` It appears that once and is gone from the session.
- A malformed edit, one the provider refuses, or one whose snapshot
  cannot be saved is refused: the pre-edit context is kept, and the model
  reads why in an error entry.
- A session whose model is on an OpenAI Responses backend
  (`backend = "openai-api"` or `"openai-sub"`) does not send: the message
  is refused with an error entry naming the backend and both fixes —
  switch template or switch model. Freehand speaks the OpenAI-compatible
  wire alone.
- An edit that changes or removes a message that already existed is
  snapshotted first. `<leader>sS` lists this session's snapshots
  newest-first; `<enter>` opens one read-only. A session with snapshots
  carries a cyan `☐` before its title in the sidebar.

Freehand turns off the pruning and compaction jinn otherwise runs, so
disable those yourself (`context-management.md` → Tune pruning and
compaction). `transcript.json` is per working directory: two self-editing
sessions in one directory share it.
