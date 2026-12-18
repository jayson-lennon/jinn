-- load-jinn-usage.lua — a user_prompt_submit hook.
--
-- Loads the jinn-usage skill before a message that needs the manual. The
-- skill is large, and its one-line description is not enough for a model to
-- know when to open it, so this hook decides instead: a cheap term match
-- first, then one question to the decision model. A session that already
-- holds the skill answers nothing at all.
--
-- This hook never stops or rewrites a message. Every failure path — input
-- it cannot read, a skill file it cannot find, a decision that cannot be
-- made — exits 0 with no output, and the message goes on untouched.

local SKILL = "jinn-usage"
local THRESHOLD = 0.5

-- Terms a message about jinn typically contains. The match is a lowercase
-- substring test, deliberately loose: a miss costs a model call, while a
-- false negative costs the manual. Anything that misses here never reaches
-- the decision model.
local TERMS = {
    "jinn", "keybind", "key bind", "keybinding", "shortcut", "hotkey",
    "which-key", "picker", "persona", "prompt", "compaction", "pin ",
    "pinned", "pinning", "fork", "subagent", "bot", "workflow",
    "mcp server", "mcp_servers", "discord", "dictation", "overgraph",
    "canvas", "applet", "lua", "lua", "jinn.toml", "providers.toml", "hook",
    "session", "slash command", "remote", "web ui", "webui", "tui",
    "terminal overlay", "export", "market", "openrouter", "endpoint",
    "seed", "leader", "normal mode", "input mode", "library", "archive",
    "keep this", "save this", "save as an applet", "save as applet",
    "promote this", "promote the canvas", "standalone", "single file",
    "send it to someone",
    "chart", "plot", "diagram", "visualization", "dashboard", "infographic",
    "simulation", "animation", "sketch", "timeline", "mind map",
    "study guide", "graph this", "show me", "help me understand",
    "author a workflow", "write a workflow", "make a workflow",
    "create a workflow", "build a workflow", "design a workflow",
    "new workflow", "workflow that", "run it step by step",
    "workflow steps", "step-by-step procedure", "repeatable procedure",
    "draft-review", "review loop", "research pipeline",
    "quake", "stream rule", "context", "model", "provider", "skill",
    "tool filter", "skills filter", "system template", "context files",
    "vm", "smolvm", "microvm", "overgraph", "gql", "graph database", "graph db",
    "vector search", "vector db", "semantic search",
}

-- Whether the message mentions any term, as a lowercase substring.
---@param prompt string
---@return boolean
local function mentions_term(prompt)
    local lowered = string.lower(prompt)
    for _, term in ipairs(TERMS) do
        if string.find(lowered, term, 1, true) then
            return true
        end
    end
    return false
end

-- The skill's SKILL.md, found the way jinn's scan finds it: a project skill
-- shadows a same-named global one, and the project walk is closest-first.
-- The hook's input carries no path, so the roots are walked by hand, in
-- that precedence — the first candidate that exists wins.
---@param cwd string
---@return string?
local function find_skill_file(cwd)
    local candidates = {}
    -- Project skills: the session's cwd, then each ancestor, then home.
    local dir = cwd
    while dir ~= "" and dir ~= "/" do
        table.insert(candidates, dir .. "/.agents/skills/" .. SKILL .. "/SKILL.md")
        local parent = string.match(dir, "^(.*)/[^/]*$")
        if parent == dir then
            break
        end
        dir = parent or ""
    end
    -- The global skill, last: a project copy of the same name shadows it.
    local home = jinn.env.get("HOME")
    if home ~= nil then
        table.insert(candidates, home .. "/.agents/skills/" .. SKILL .. "/SKILL.md")
    end
    for _, candidate in ipairs(candidates) do
        if jinn.fs.exists(candidate) then
            return candidate
        end
    end
    return nil
end

-- Whether the session's filter permits loading the skill.
---@param input table
---@return boolean
local function skill_enabled(input)
    for _, name in ipairs(input.enabled_skills or {}) do
        if name == SKILL then
            return true
        end
    end
    return false
end

-- Whether the session already holds the skill's body.
---@param input table
---@return boolean
local function skill_loaded(input)
    for _, name in ipairs(input.loaded_skills or {}) do
        if name == SKILL then
            return true
        end
    end
    return false
end

-- The one question put to the decision model. The skill's full text is the
-- state, so the model reads what the manual covers before answering; the
-- question itself names what does not count.
---@param prompt string
---@param skill_text string
---@return boolean
local function needs_skill(prompt, skill_text)
    local ok, reply = pcall(jinn.llm.decide, {
        state = skill_text,
        questions = {
            needs_skill = {
                type = "noul",
                instructions = "Does the following message need the jinn-usage skill to be answered well?\n\nMessage: "
                    .. prompt,
                criteria = {
                    ["true"] = "The message asks how to use, configure, or drive jinn — a keybind, a screen surface, a setting, a workflow, a command, or what something on screen is; or it asks for a visual the agent builds and serves — a chart, plot, diagram, visualization, dashboard, infographic, timeline, simulation, animation, or sketch; or it asks to save, keep, promote, or export a page as an applet, or to export an applet as one standalone file; or it asks to author, create, or run a multi-step workflow — a repeatable procedure the session should execute step by step, whether sequential or with concurrent worker sessions.",
                    ["false"] = "The message is answered without the manual: general coding or tooling work, including an ordinary request to build me an app, CLI, or web app, or developing jinn's own source code, tests, or docs.",
                },
            },
        },
    })
    if not ok then
        return false
    end
    local answer = reply.answers.needs_skill
    if answer == nil or answer.type ~= "noul" then
        return false
    end
    return answer.noul >= THRESHOLD
end

-- Reads one JSON object from stdin. Returns nil when it cannot be read.
---@return table?
local function read_input()
    local ok, input = pcall(function()
        return jinn.json.decode(jinn.stdio.read())
    end)
    return ok and input or nil
end

local input = read_input()
if input == nil then
    return 0
end

-- The session may not load the skill: nothing to decide.
if not skill_enabled(input) then
    return 0
end

-- The skill is already in context. Nothing to load, so nothing to ask: the
-- term match and the decision call both cost more than they could return.
if skill_loaded(input) then
    return 0
end

local prompt = input.prompt
if type(prompt) ~= "string" or not mentions_term(prompt) then
    return 0
end

-- The skill's text, for the decision model to read. The hook's input
-- carries no path to it, so the roots are walked by hand.
local skill_file = find_skill_file(input.cwd or "")
if skill_file == nil then
    return 0
end
local ok, skill_text = pcall(jinn.fs.read, skill_file)
if not ok then
    return 0
end

if needs_skill(prompt, skill_text) then
    print(jinn.json.encode({ load_skills = { SKILL } }))
end
return 0
