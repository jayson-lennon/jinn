# Personas

A persona is the session's identity: the `persona` section of the system
prompt's template (`system-templates.md`). Every session runs one: sessions default to `coding-assistant`
and fall back to it if their persona is deleted. A persona with an empty
body (`empty`, below) is still a persona, and the `persona` section is
simply left out; its `<compaction>` block is the generic summary line.
Select with the persona
picker (`<leader>se`, or `c` in the sidebar's persona section). In the
web UI, click the persona name in the status bar, or the `☰` menu's
**Persona** item (`webui.md` → [Status
bar](webui.md#status-bar), [Pickers](webui.md#pickers)). The file format
and install path are in `extending-jinn.md`.

To switch a persona together with the model, tools, skills, and MCP
servers in one go, save them as a **session profile** and load it onto
any session — `pickers-and-search.md` → [Session profile](pickers-and-search.md).

## The builtin personas

| Persona           | What it does for you                                                                                      | Reach for it when                            |
| ----------------- | --------------------------------------------------------------------------------------------------------- | -------------------------------------------- |
| `coding-assistant` | Names the job, says you cannot see the source code so it explains what it references, and stops whatever it is doing when you ask a question. How it explores, plans, and verifies is the model's call | coding and step-by-step tasks (the default) |
| `general`         | "You are a helpful assistant" plus a few lines on batching tool calls and planning before acting           | general chat; or as the base to hand-write your own |
| `learning-tutor`  | Teaches a topic: spawns a background bot to research it (grounding answers over guessing), generates visual guides and examples, adapts the teaching method to you | learning something new |
| `brainstorm`      | A Socratic facilitator: attacks your idea, forces other perspectives, and deliberately stops short of picking for you | discovering, validating, or refining an idea |
| `empty`           | Only a one-line `<compaction>` block ("Generate a context compaction summary of this session."), so the `persona` section is the one left out | the bare model — a one-off provider request, a raw classification, a test |

Pairings worth knowing: `learning-tutor` asks you to think out loud;
dictation (`<M-i>`) or long pasted answers feed the curriculum. The
analysis prompts (`#diverge`, `#rank`) are `brainstorm`'s single-turn
cousins. `coding-assistant` carries the coding workflow prompt
(`#task`) well.

## Writing your own

A persona is markdown with `+++` frontmatter. Four shipped personas
double as study material: `general` (12 lines) shows the minimal shape;
`coding-assistant` (37) adds an environment fact and one override on top
of a compaction block; `brainstorm` (66) shows a
structured persona with phases and behavioral constraints;
`learning-tutor` (205) shows a full operating manual with research
integration and a bot definition. Read the one closest to your goal,
then write.

Guidelines, drawn from how the shipped ones are built:

- **Write prose.** The model mirrors the persona's formatting in its
  replies, so a bullet-heavy persona produces bullet-heavy outputs.
  Paragraphs are the default; headings give structure; lists appear only
  when genuinely listing.
- **Open with identity and posture.** One paragraph: who the persona is,
  what it is for, and how it faces the user ("You are an expert coding
  assistant…" / "You are a one-on-one tutor. Your job is to…").
- **Give rules a name and a reason.** The personas that hold up under
  long sessions state each behavioral rule as a bold-named paragraph with
  its rationale: the `learning-tutor`'s prime directives, the
  `brainstorm`'s behavioral constraints. A rule with its why survives
  edge cases; a bare imperative gets argued with.
- **State the boundaries as behavior.** What the persona always does,
  what it refuses to do, in operational terms ("NEVER provide the
  solution. Instead ask, 'Have you considered X?'").
- **Cover tone explicitly**: how it handles mistakes, frustration, and
  disagreement, because that is where personas drift first.
- **Include a worked example** if the persona has a distinctive output
  shape: one concrete exchange showing the ideal response.
- **Name the tools it may lean on** when that matters (`learning-tutor`
  mandates the `jinn-usage` skill's `canvas.md` and defines its own researcher bot; a
  persona can carry a `[[bot.entry]]` seed of its own).
- **Keep frontmatter to the two keys**: `name` (a short slug:
  lowercase and hyphens) and `description` (one line, shown in the
  picker).

## The compaction block

A persona may carry one `<compaction>` block at the end of its body:

```markdown
+++
name = "brainstorm"
description = "Attacks ideas"
+++

[persona body]

<compaction>
Stop work. Write only a concise handoff recap; do not run commands or
call tools.

Record:
1. Thesis — the idea as it now stands.
2. ...
</compaction>
```

When handoff compaction fires in a session on that persona, the block's
text **replaces** the shipped handoff recap prompt wholesale — it is the
entire instruction the model receives for writing its recap. This block is
the **only** place the model ever learns how to write a recap: it is
injected as the recap turn's instruction, apart from the assembled system
prompt. A persona that processes
compaction its own way (a tutor recording curriculum
position; a brainstorm recording theses and critiques) states its own
recap structure here.

The block is extracted at parse time and stripped from the body, so the
model meets it only as the recap instruction. The tag is exactly
`<compaction>` and its closing `</compaction>` is required.

**A persona without a well-formed block raises an error.** Switching to
it — or starting jinn / loading a session on it — pushes an error entry
into that session's chat history naming the persona and stating that the
shipped default handoff prompt will be used instead. Everything still
works; the entry exists so the gap is visible. The four shipped personas
all carry blocks.
