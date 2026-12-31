# jinn

A TUI+web agent harness with multi-session support and Vim-style keybinds.

[CHANGELOG](./CHANGELOG.md)

![Screenshot](doc/screenshots/full.png)
![Screenshot-webui](doc/screenshots/webui.png)

## Major Features

### Multi-session

Run any number of concurrent sessions, with live preview session navigation.

- Session forking, subagents, [bots](#bots)
- Inter-session communication via the `tell_session` tool, so agents can hand work between sessions.
- Cache hit %, tokens up/down, context usage/max, total spend, and number of turns tracked per session. Aggregated across forks, subagents, and bots.

![Multisession](doc/screenshots/multi-session.png)

![Status bar](doc/screenshots/status-bar.png)

### Terminal-first experience with Vim-style keybinds

- WhichKey-like keybinding and popup help
- Navigate the interface with `hjkl`
- Fork a new session from any message by hitting `f`
- Toggle messages in and out of context with `x`
- Yank a message with `y`
- Shell out to `$EDITOR` for new chat messages

![WhichKey](doc/screenshots/which-key.png)

### Pickers

Quickly navigate and change things via Telescope-inspired pickers:

- Change model/provider, skills, tools, MCP servers, OpenRouter endpoints + more.

![Pickers](doc/screenshots/pickers.png)

![OpenRouter-Search](doc/screenshots/openrouter-search.png)

### Bots

Add "bots" that can fire when their parent session turn ends (or manually with `G`). Things that bots can do:

- Restarting a session if it stops mid-task (shipped by default as `auto-nudge`)
- Ensure implementation is actually done (shipped by default as `gap-check`)
- Code quality gate
- Build an orchestrator configuration (bots run concurrently; subagents are blocking)

They can be created entirely in-app by typing in the instructions in the bot session and then turning it on. Bots can be optionally saved to your `jinn.toml` via keybind so you can spawn them on-demand.

Bots can be configured to reset their context on each invocation which makes them useful for repeatable tasks.

### Workflows

`jinn` can create repeatable task execution contexts using workflows. These can range from simple step-by-step processes, to orchestrated concurrent processes with inter-session communication. To build a workflow, ask `jinn`:

- "I need a code review workflow"
- "I want to burn captions into my videos, can you make a workflow to do that?
- "Create a workflow to generate an article about a user-provided topic"

`jinn` will walk you through the workflow creation process and then save the workflow to the `~/.config/jinn/workflows/` directory.

Each step in a workflow is governed by a Markdown file which can be edited to tune specific workflow steps.

Included workflows:

- `autodev`: concurrent software development with built-in review (see [Agentic Coding](#orchestration-based-development) for details).

![Workflows](doc/screenshots/workflow.png)

### Canvas

`jinn` hosts a web server which includes embedded JavaScript libraries so an agent can make interactive illustrations, guides, charts, presentations, apps, etc.

Ask to "show me" something, and it will create a web page with an appropriate visual. Examples:

- "chart these benchmark numbers"
- "diagram the request lifecycle"
- "show me a 3D surface of this equation"
- "make an interactive quiz to test me on this chapter"
- "animate how this sorting algorithm works".

Additionally, there is an injected "canvas editor." This enables you to select regions and elements on the canvas and tell the agent what to change about the selection. The agent can then update it without leaving the canvas at all.

Embedded libraries include:

- [Chart.js](https://www.chartjs.org)
- [uPlot](https://github.com/leeoniya/uPlot)
- [Vega](https://vega.github.io/vega) / [Vega-Lite](https://vega.github.io/vega-lite) / [vega-embed](https://github.com/vega/vega-embed)
- [Observable Plot](https://observablehq.com/plot)
- [D3](https://d3js.org)
- [Mermaid](https://mermaid.js.org)
- [KaTeX](https://katex.org)
- [p5.js](https://p5js.org)
- [three.js](https://threejs.org) (with `OrbitControls`, `SVGLoader`, and post-processing addons)
- [matter.js](https://brm.io/matter-js/) (2D physics)
- [Rapier](https://rapier.rs) (3D physics)
- [Vue](https://vuejs.org)
- [Preact + htm](https://preactjs.com)
- [highlight.js](https://highlightjs.org)
- [Kanti AI TTS](https://kantiai.com/)
- [SortableJS](https://sortablejs.github.io/Sortable) and [gridstack.js](https://gridstackjs.com) (drag-and-drop lists, dashboard grids)
- [lucide](https://lucide.dev) (icons) and [marked](https://marked.js.org) (Markdown)
- [topojson-client](https://github.com/topojson/topojson-client) + [world-atlas](https://github.com/topojson/world-atlas) (offline maps)
- [SmilesDrawer](https://github.com/reymond-group/smilesDrawer) (molecules), [abcjs](https://www.abcjs.net) (sheet music), [Rough.js](https://roughjs.com) (hand-drawn diagrams)

#### Applets

[Canvas](#canvas) artifacts are transient, so if you want to keep it around ask `jinn` turn it into an applet so you can open it again later anytime.

### Task/todo list

Agent-managed task list with task search.

![Task List](doc/screenshots/task-list.png)

### Dictation

Speech-to-text capability activated with `<alt-i>` with live audio meter. Analysis performed locally by `parakeet-tdt-0.6b-v2` (file an issue if you want more model support).

### Interactive term

Run TUI apps in a separate task that an agent can interact with.

- TUI app runs continuously in the background without blocking the agent or `jinn`
- Take or release control of the TUI app within `jinn` at any time
- Send TUI "screenshots" to the agent with a single keystroke

![Interactive term](doc/screenshots/interactive-term.png)

### Context Curation

`jinn` splits context curation into "micro" and "macro" operations. There are also manual interventions that can be taken to adjust the context.

#### "Micro" context operations

Micro operations work on individual chat entries and are designed mostly to cut out the middle of long tool loops. This is accomplished using background workers that continuously check the state of the session and determine when an entry needs to be evicted. Changes are buffered so cache hits remain high.

This works well in agentic loops, but doesn't do much in freeform chat sessions.

#### "Macro" context operations

Macro operations work on the entire context at once. There are three kinds available:

- "Handoff compaction" which generates a handoff based on the persona, clears the context (except pins), then continues the session. This is the traditional "compaction" that many harnesses offer.
- "Context continuation" which clears the context immediately (except pins), and then instructs the agent to search the session for what it was doing, and then continue the session. This tends to work better than compaction because the agent sees what it was working on and gathers the relevant context from the session. Since the tool calls to search the session are at the start of the new context, an agent is more likely to search again later to find information rather than hallucinate something new.
- "Freehand" allows the agent to edit it's own context whenever it decides that it should do so. See below for more info.

Switching to the `freehand` system template, an agent can edit its own context. Snapshots of the history are taken prior to editing, so nothing is lost. The implementation is based on the [Freehand](https://github.com/microsoft/FreeHand) harness, from the paper [*Freehand: The Bitter Lesson Comes to Agent Harnesses*](https://arxiv.org/abs/2612.02442) (Zeng et al., 2026). Note that the `freehand` implementation requires dumping the entire session to disk in JSON format on every chat message, so it might result in some drive thrashing. If you use this mode frequently and want it to be more efficient, please open an issue.

<details>
<summary>BibTeX</summary>

```bibtex
@article{zeng2026freehand,
  title  = {Freehand: The Bitter Lesson Comes to Agent Harnesses},
  author = {Zeng, Zezi and Zhao, Yuke and Tian, Muzhao and Yang, Yifan and Dai, Qi and Liu, Bei and Qiu, Kai
            and Zhuang, Bohan and Zhu, Jihua and Luo, Chong},
  journal = {arXiv preprint arXiv:2612.02442},
  year   = {2026}
}
```

</details>

#### Manual interventions

- Individual chat entries can toggled in and out of context using `x`, good for when you send a message but then change your mind to avoid context poisoning.
- Pin messages with `p` to keep them in context indefinitely, with coarse positioning (start/mid/end).
- Made a plan and want to implement it? Use keybind `gci` on the plan message to "isolate" it, which excludes everything except the selected plan message and pins. No spawning of dedicated subagents nor session forking needed.

### Embedded Lua engine

A [Lua](https://lua.org/) embedding for running automations and creating custom MCP servers.

Scripts are ordinary Lua (a Lua 5.1 dialect with type annotations and string interpolation) and `jinn` provides several host functions:

- `jinn.fs`, `jinn.env`, `jinn.proc`, `jinn.stdio`: files, environment, subprocesses, stdin/stderr
- `jinn.http.request`: network requests, with a per-request `timeout`
- `jinn.llm.request`: one provider request through the launching instance, `{ model, prompt, <knobs> }` in and `{ text, session_id }` back; raises on every failure
- `jinn.json`, `jinn.toml`: encode/decode
- `jinn.args`, `jinn.sleep`, `jinn.exit`: argv, timing, and the exit code (`return N` from the main chunk works too)
- `jinn.tool`: register MCP tools, served over stdio by `jinn lua serve`
- `jinn.browser`: drive the shared browser daemon (same surface as the `browser` MCP server)
- `require("./module")`: load a sibling file, resolved from the script's directory

#### Custom MCP servers

Lua files can be written as MCP servers. `jinn lua serve <script>` runs the script once to collect its `jinn.tool` registrations, then stays alive speaking MCP over stdio:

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

Point a `[mcp.<name>]` entry at it and toggle it in the MCP picker like any other server:

```toml
[mcp.foomart]
command = "<jinn>"
args = ["lua", "serve", "<scripts>/foomart.lua"]
auto_enable = false
```

Save Lua MCP scripts under `~/.local/share/jinn/scripts` and reference them with the `<scripts>` token, so it works in any session.

Note that since `jinn` provides host functions for easy tool/MCP creation, you can also instruct `jinn` to turn a website operation or an API or a series of CLI tool calls into an MCP server for easy reuse.

#### Raw provider requests

A script can make a direct LLM call through the running `jinn` via `jinn.llm.request`. The created session starts with nothing enabled: no tools, skills, MCP servers, persona, or context files unless the call asks for one. Its prompt is rendered from your `behavioral` system template. It is rooted in the calling session's directory, or wherever a `cwd` knob says.

```lua
local ok, reply = pcall(jinn.llm.request, {
    model = "zai/glm-5.3-flash",
    prompt = "Say hello world.",
})
if not ok then
    jinn.stdio.eprint(tostring(reply):match("^[^\n]*"))
    return 1
end
print(reply.text)
```

### etc

`jinn` support many standard agent harness-y things, including:

- Web interface
- Quick loading of session configuration profiles
- `AGENTS.md` and `~/.agents` skill discovery
- Live configuration reload
- Decision model support
- Custom prompts inlined with `#prompt-name`
- System prompt configuration
- MCP server support (`stdout`, local HTTP, and remote HTTP transports)
- [`smolvm`](https://github.com/smol-machines/smolvm) integration
- Session search
- Agent-powered user guide
  - Ask `jinn` anything about a `jinn` feature, or how to do something, or have it update a config, or build a custom workflow
- Subagents/tasks as first-class citizens
  - They are regular sessions linked to a parent. So they can be steered in realtime, searched, viewed, canceled, forked from, etc.
- Image, video, audio input.
- Deterministic stream abort via regex
- Automatic continuation on intermittent errors
- SCM-aware (`git` worktrees) via [lifecycle scripts](#lifecycle-scripts)

## Usage

```sh
jinn
```

Note that each part of the UI has it's own set of keybinds. Make use of `?` to display which keybinds are available in any given scope (or `F1` if you are in a text input box).

### Creating new sessions

There are multiple ways to create new sessions:

- `/new` in the chat input
- `n` while in normal mode
- `<M-s>n` (alt+s)n: switch to session panel then create new
- `<leader>sp` (space)sp: search -> projects then create a session for a project

### Message Queueing

`jinn` supports multiple message queues based on the current session state:

- Session is idle -> message sends immediately
- Session is working:
  - STEER mode (default) -> Messages enter a buffer and will be flushed (entire buffer at once, concatenated) in between tool calls. This allows you to "steer" the model in the middle of it's work. This mode is required when steering a live subagent because the end of a subagent turn "disconnects" it from the parent.
  - QUEUE mode -> Messages enter a buffer and will be flushed (one at a time) after the agent _turn_ ends (a "turn" is over when the agent stops making tool calls). Use this mode if you want to wait for the model to finish work before they get the next message (like queueing "Please double-check your work" after you start an implementation).

Use `<M-q>` while in INSERT mode to change the messaging behavior.

### Navigation

Navigating between interface elements uses directional keybinds based on spatial position:

- `<c-h>` -> focus left
- `<c-l>` -> focus right
- `<c-j>` -> focus down
- `<c-k>` -> focus up

Under the default theme, anything colored `yellow` means "has focus" and anything colored `orange` is a keybind. Single letter orange keybinds are always "alt" binds (like `<M-s>`).

While in the sidebar, you can use hold `shift` to move up and down an entire section instead of single entries within sections.

### Custom Prompts

Prompts are inserted using `#foo` where `foo` is the name of the prompt. You will get a popup with your available prompts as soon as you type `#`. You can use the arrow keys to select a prompt.

Prompts are only expanded when they get sent to the model and will always show up as `#foo` in the chat input and in the history. If you want to edit the contents of a prompt _before_ sending, type `#foo#`. As soon as the second `#` is typed, the prompt will be fully expanded in the chat input and you can edit it before sending (this does _not_ change the on-disk prompt).

## Agentic Coding

The primary usage target for `jinn` is agentic coding, so it comes pre-packaged with features to help facilitate this.

Here is a table of the builtin mechanisms for coding, and what each costs you:

|                             | [Orchestration](#orchestration-based-development) (`autodev`)                                 | [Task](#task-based-feature-implementation) (`#task`)                                       | Plain prompting                                                                        |
| --------------------------- | --------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------ | -------------------------------------------------------------------------------------- |
| **You provide**             | **A goal statement** (any altitude)                                                           | **The end state** (the what)                                                               | **Everything**, per step                                                               |
| **Your effort**             | Describe the feature once; **QA at the end**                                                  | Answer a few question rounds; **review the brief; approve**                                | **Everything**: prompt, steer, verify each step                                        |
| **Human time (hands-on)**   | **Minutes**                                                                                   | **~15-30 min** across a feature                                                            | **The whole session**                                                                  |
| **Tokens (relative)**       | **Highest**. Contracts, reviews, and orchestration overhead on top of implementation          | **Medium-high**: plan + replan + autonomous implementation                                 | **Lowest**: no planning or review apparatus                                            |
| **Wall clock**              | **High**, but parallel: large features can implement concurrently                             | **Medium**: single-session, sequential                                                     | **Shortest** per step, **longest** overall on big features                             |
| **Autonomy**                | **Fully hands-off** between QA reports                                                        | **Autonomous** within the approved task                                                    | **None**: you drive every turn                                                         |
| **Quality control**         | **Built-in**: per-issue contracts, a reviewer gate, project checks at every landing           | Task end-state + verification you **approve up front**; optional `#gap-analysis`           | **Whatever you check yourself**                                                        |
| **When it goes wrong**      | **Misread requirements surface only at QA** (longest feedback loop)                           | **An underspecified end state**: the task inherits the fuzziness and misses the mark       | **Every mistake is yours to catch live**                                               |
| **Best for**                | **Bounded, decomposable work; parallel features**; letting it run while you do other things   | **Clear end state, fuzzy details**; one focused feature                                    | **Quick fixes, exploration, one-shot edits**                                           |

### Orchestration-Based Development

Use this when you want _fully hands-off_ development. If you want to make any important decisions, use [task-based implementation](#task-based-feature-implementation) instead. You'll tell the orchestrator what you want, and it will figure out what to do autonomously and then implement it. When it's done, it will generate a QA report describing what changed, how it should work, and how you can manually check that it works as expected. It _will_ use a lot of tokens, and take a while.

1. Start a new session (ideally in a new feature branch using the project picker + lifecycle script)
2. Use the workflow picker to load `autodev`
   - You can also tell `jinn` to `run the autodev workflow` and describe what you want done in a single prompt, without having to wait.
3. When prompted, describe the feature you want.
4. Once the orchestrator finishes, you'll be presented with a report.
5. Manually test (or not) the new build.
6. Merge your branch back into main/trunk using `X`.

### Task-Based Feature Implementation

Most agentic coding inputs are a "goal", or the thing we want done ("change the color of the button", "center the div", etc). A "task" contains the information needed for the agent to achieve the goal. This flow converts the goal into a task by asking a few important questions based on codebase exploration and then produces the task document needed for implementation.

Use this when you want an agent to arrive at a goal by giving it a rough idea of what you want. The agent will handle the implementation details needed to reach the goal. Although the agent will ultimately decide how things get done, you can still decide what it should and shouldn't do before entering autonomous mode.


1. Start a new session (ideally in a new feature branch using the project picker + lifecycle script)
2. Type `#task` followed by what you want to do. The agent will ask questions, gather context, and eventually propose a "_Task Brief_" in the chat.
   - The brief should be reviewed by you: it contains a summary+inventory of the end state.
3. If you want anything changed in the brief, tell the agent now.
4. When the brief looks good, approve it by saying "approved" or "confirmed" (the agent will guide you). The agent will then produce the full "task" for achieving the goal.
   - The task document is large and you are _not_ expected to read the whole thing (it's for the agent), though you can skim it if you want to ensure something important was properly captured.
5. If it looks good, select the task message and type `gcip` to isolate the message and pin it.
   - This gives you a fresh context containing just the task. The pin prevents the task from being evicted from context.
6. Tell the agent to begin.
7. After the agent finishes, it will produce a report documenting any potential issues and if any followups are needed.
8. You can optionally send a `#gap-analysis` prompt to double-check the agent's work.
9. Merge your branch back into main/trunk using `X` on the session sidebar.

## Builtin Prompts

`jinn` comes with several builtin prompts.

### General purpose

- `#diverge <the problem>`: find new approaches to a problem
- `#rank <list of choices>`: determine which is best from a set
- `#judge <a thing>`: determine if one thing is any good
- `#falsify <a thing>`: find the ways something goes wrong
- `#metaprompt <repeatable 1-shot task>`: generate a new prompt which can be used to perform some task. This is meant for smaller tasks that can be completed in 1-2 prompts.
- `#research <topic>`: search the web and produce a report after answering a few anchoring questions
- `#lookup <request>`: search the web and get a comprehensive, cited answer to a question directly in chat
- `#answer <request>`: search the web and get a brief answer to a question

### Code-specific

- `#task <thing to accomplish>`: autonomously reach a goal by converting it into a task and then implementing. See [above](#task-based-feature-implementation) for details.
- `#gap-analysis`: check an implementation to see if it was done correctly

## Configuration

jinn is configured via the files in the `~/.config/jinn` directory:

- [`jinn.toml`](./crates/jinn-preferences-config/src/default_jinn.toml) - user preferences (create new one with `jinn config init`)
- [`providers.toml`](./crates/jinn-provider-config/src/default_providers.toml) - LLM provider configuration. Create a new one with `jinn config providers`.
- `themes/` - color themes
- `personas/` - personas
- `system-templates/` - system templates (the shape of the system prompt)
- `prompts/` - custom prompts

### Lifecycle Scripts

`jinn` can associate "lifecycle" scripts with sessions. These scripts run when a new session is created (via `<leader>sp` or `<leader>sl`) and when it's closed (via `xx` on the sidebar). They are used to checkout branches and set up an environment on a new session, and also merge + cleanup when closing the session.

You can use any number of `<foo>` tokens in the scripts and their values will be prompted for interactively on session creation, saved to the session, and then re-used during teardown.

The [default config](./crates/jinn-preferences-config/src/default_jinn.toml) has `git` (two variants: a flat-history squash, and a merge commit) and `fossil` preconfigured. You'll need to make sure your directory structure matches below, otherwise you'll need to write your own scripts.

```toml
# Git worktrees
#
# Project directory should be a parent folder of the repo:
#
# my_project/        <-- configured as the project directory in jinn
#    repo/           <-- your actual repo
#       .git/
#    worktrees_will_go_here_as_siblings/
#       .git/
# 
# Setup opens the worktree as a sibling of the repo. Teardown lands the
# branch on `main` as a single commit (flat history), reusing the FIRST
# commit on the branch as the landed commit's author — so a branch whose
# first commit carries a contributor's identity (e.g. applied from a
# patch) keeps that attribution after landing. The branch is expected to
# contain `main` in its history; the rebase rewrites the branch.
# Symlink-safe: paths are captured before any `cd`, so a repo reached
# through a symlink still lands its worktree beside the repo (not in the
# symlink target's parent).
[[session_lifecycle.script]]
name = "git worktree (rebase + squash)"
description = "Open a git worktree + branch (teardown: squash branch to ONE commit, flat history)"
setup_command = """[ -d "<repo>" ] || { echo "repo dir '<repo>' not found under the project dir" >&2; exit 1; } && git -C "<repo>" worktree add -q -b "<branch>" "$(pwd)/<branch>" && echo "$(pwd)/<branch>\""""
teardown_command = """[ -z "$(git status --porcelain)" ] || { echo "TEARDOWN-DIRTY: uncommitted changes; commit or clean first" >&2; exit 1; } && wt="$(pwd)" && main="$(cd .. && pwd)/<repo>" && git rebase main && [ -z "$(git diff --name-only --diff-filter=U)" ] || { echo "TEARDOWN-CONFLICT\nNOTE TO AGENT: resolve the conflicts, then run 'git rebase --continue'" >&2; exit 1; } && landed=$(git rev-list --reverse main..HEAD | head -1) && { [ -z "$landed" ] || { git reset --soft main && git commit -q -C "$landed"; }; } && git -C "$main" merge --ff-only -q <branch> && git worktree remove "$wt" && git -C "$main" branch -d <branch>"""

[[session_lifecycle.script]]
name = "git worktree (branch + merge commit)"
description = "Open a git worktree + branch (teardown: merge into main; one merge commit per branch)"
setup_command = """[ -d "<repo>" ] || { echo "repo dir '<repo>' not found under the project dir" >&2; exit 1; } && git -C "<repo>" worktree add -q -b "<branch>" "$(pwd)/<branch>" && echo "$(pwd)/<branch>\""""
teardown_command = """[ -z "$(git status --porcelain)" ] || { echo "TEARDOWN-DIRTY: uncommitted changes; commit or clean first" >&2; exit 1; } && wt="$(pwd)" && main="$(cd .. && pwd)/<repo>" && { git merge main --no-edit || { git merge --abort 2>/dev/null; echo "TEARDOWN-CONFLICT\nNOTE TO AGENT: run 'git merge main' and resolve the conflicts, commit the merge, then run teardown again" >&2; exit 1; }; } && git -C "$main" merge --no-ff --no-edit <branch> && git worktree remove "$wt" && git -C "$main" branch -d <branch>"""

# Fossil
#
# Project directory should be a parent folder of the repo:
#
# my_project/        <-- configured as the project directory in jinn
#    repo.fossil
#    checkouts_will_go_here_as_siblings/
#       .fslckout
# 
[[session_lifecycle.script]]
name = "fossil branch checkout"
description = "Open a new checkout + branch"
setup_command = "mkdir <branch> && cd <branch> && fossil open ../<repo>.fossil && fossil commit -m 'Open <branch>' --branch <branch> --allow-empty && echo ./<branch>"
teardown_command = "[ -z \"$(fossil changes)\" ] || { echo \"TEARDOWN-DIRTY: uncommitted changes; commit or clean first\" >&2; exit 1; } && fossil merge trunk --force && { [ -z \"$(grep -rl '^<<<<<<<' --exclude-dir=.fslckout . 2>/dev/null)\" ] || { echo \"TEARDOWN-CONFLICT\nNOTE TO AGENT: fossil merge left conflict markers; resolve them, fossil commit, then run teardown again\" >&2; exit 1; }; } && fossil addremove && fossil commit -m 'Bring in latest trunk' && fossil update trunk && fossil merge <branch> && fossil addremove && fossil commit -m 'Merge <branch>' && fossil branch close <branch> && cd .. && rm -rfv <branch>"
```

## Builtin Personas

As indicated in the [persona](#persona) section, personas describe how the agent should behave in general for a given task (where "task" is broad like "write code" or "classify the inputs").

### coding-assistant

The default persona tuned for coding or step-by-step tasks. It is deliberately short: it says you cannot see the source code, so the agent explains what it references, and it stops whatever it is doing when you ask a question mid-task. It prescribes no workflow. How the agent explores, plans, and verifies is left to the model.

You should still follow the [agentic coding](#agentic-coding) guidelines while using this persona.


### general

The general persona is "You are a helpful assistant." with a few extra lines instructing it to be efficient with tool calls. Use this for general chat or as a base to hand-write your own persona.

### learning-tutor

`learning-tutor` teaches you a topic. It spawns a [bot](#bots) in the background to research the topic in order to reduce hallucinations and to stay grounded in accurate and updated information. It will also generate visual guides and examples, and pick different teaching methodologies to help maximize learning.

You can ask for different teaching styles or tell it where you struggle and it will tune the curriculum as needed.

To get the most out of this persona, include your thoughts while answering. You can "think out loud" using [dictation](#dictation), and/or provide long answers in your response. The agent will use this additional information to determine if you need more help in a specific area and to gauge your understanding for dynamically updating the curriculum.

### brainstorm

This persona helps you discover, validate, or refine ideas. Tell it that you want to do `foo`, and it will tell you everything wrong with it, forcing you to look at other perspectives or to defend it. It will never ultimately tell you what to pick or what to do. The purpose is to help you help yourself decide what thing is best for your particular situation.

### empty

No body at all: the bare model, with only a generic one-line compaction instruction. Use it for one-off provider requests, raw classification, or testing.

## Security

_None_

`jinn` has no security warnings, no checks for API keys hoovered up by tools, no tool approvals, no automatic sandboxes, no containerization. If you want to secure `jinn` (or anything), bring the sandboxing features from your OS:

- All OS: run as a user with limited privileges, [Podman](https://podman.io/) (NOT Docker)
- Linux: [bubblewrap](https://github.com/containers/bubblewrap)
- macOS: [App Sandbox](https://developer.apple.com/documentation/xcode/configuring-the-macos-app-sandbox)
- Windows: [Windows Sandbox (WSB)](https://learn.microsoft.com/en-us/windows/security/application-security/application-isolation/windows-sandbox/)

You only need to configure the above once and you can use it with any application that you don't trust (like `jinn`, [Claude Code](https://claude.com/product/claude-code), [Codex](https://github.com/openai/codex), [OpenCode](https://opencode.ai/), [Pi](https://pi.dev/), etc.).

## Discord Integration

jinn has basic Discord support. Add this to your `jinn.toml`:

```toml
[discord]
enabled = true
guild_id = "<guild id>"                     # Discord guild (server) ID the bot operates in.
forum_channel = "<snowflake channel id>"    # Forum channel where the bot creates session threads.
authorized_users = ["<numeric user id>"]    # Users allowed to interact with the bot.
```

And configure your environment variable `DISCORD_BOT_TOKEN` with the secret key from Discord.

Requirements to use:

- Discord bot set up on your server
- A forum channel to create sessions
- Projects pre-configured in `jinn` (`<leader>sp` to open the projects finder)

Available Discord bot commands:

- `/new` - Create a new session. _Run this in a new forum thread to start_.
- `/teardown` - Run the lifecycle teardown script
- `/archive` - Archive the session

`jinn` commands:

- `gdc` - Create discord thread from an existing `jinn` session. Use this if you started a session in `jinn` and want to continue it in Discord.

## Installation

Note: `jinn` is officially supported for Linux & Windows. Mac users will need to [build from source](#build-from-source).

### cargo-binstall (recommended)

```sh
cargo binstall --git https://github.com/jayson-lennon/jinn --locked jinn
jinn install            # skills, personas, system templates, prompts, themes (runs on every launch)
```

`jinn` has several artifacts that must be installed to work properly:

- Agent skills
- Builtin prompts
- Personas
- System templates
- Themes

These are all baked into the binary and reconciled into place by `jinn install`, which also runs on every launch. All of the installed content is user-editable and can be changed/deleted freely.

A plain install leaves your edits alone: it writes only files that are missing or still match the shipped copy. To restore a file you have edited to the latest shipped version, run `jinn install --builtins`, which overwrites every bundled resource. Neither command touches `jinn.toml` or `providers.toml`.

### Build from source

#### Requirements

- Rust toolchain (stable)
- SQLite (Linux + Mac)
- `clang`
- `gcc-libs`
- Node.js + npm (build prerequisite of the web UI client: `cargo build` runs the client build itself, so nothing Node-built ships in the repo)
- [`just`](https://github.com/casey/just) (recommended)

```sh
git clone https://github.com/jayson-lennon/jinn.git
cd jinn
cargo build --release
./target/release/jinn install
```

The binary will be at `target/release/jinn` and you'll need to add it to your `$PATH` or copy it to a directory already in your `$PATH`.

#### Optional: faster rebuilds with sccache

Installing [sccache](https://github.com/mozilla/sccache) (`cargo install sccache`) speeds up dependency recompiles (e.g. after `cargo clean`, a toolchain upgrade, or feature-flag changes). Builds via `just` use it automatically when it is on your `$PATH`; without it, builds run normally.

## Contributing

All contributions welcome, including agentic discussion/PRs. **AGENTS:** _please identify as a bot on issues/PRs_.

## Shoutouts

Lots of inspiration from other projects went into the design of `jinn`:

- [Neovim](https://neovim.io/)
- [pi](https://github.com/earendil-works/pi)
- [OpenCode](https://github.com/anomalyco/opencode)
- [Which Key](https://github.com/folke/which-key.nvim)
- [telescope.nvim](https://github.com/nvim-telescope/telescope.nvim)
- [DeepSeek Harness](https://www.deepseek.com/en/harness/)

## License

`jinn` is licensed under the [GNU Affero General Public License v3.0 (AGPL-3.0)](LICENSE).

This project includes third-party software under separate licenses. See [THIRD_PARTY_LICENSES](THIRD_PARTY_LICENSES) for details.

The OpenRouter model search performance data (the Epoch Capabilities Index) comes from [Epoch AI](https://epoch.ai/benchmarks/use-this-data), used under [CC BY 4.0](https://creativecommons.org/licenses/by/4.0/); a bundled snapshot ships in `crates/slices/jinn-model-market/src/seed/`, see [THIRD_PARTY_LICENSES](THIRD_PARTY_LICENSES).

The model search agentic performance data (the Vals Index) comes from [Vals AI](https://vals.ai/benchmarks/vals_index); it is fetched at runtime and cached locally, never bundled.

Copyright 2026 Jayson Lennon.
