---@meta
-- jinn.d.lua — the shapes of the `jinn` table, for scripts run by `jinn lua`.
--
-- This file is the AUTHORITY for every `jinn.*` shape: the type, the
-- contract, and a runnable example, on the same lines. lua.md (beside this
-- file) is the narrative — the worked example, the bare-terminal case, the
-- failure-shapes story, serving MCP — and its table is an index that points
-- here. Read this before writing a script.
--
-- The annotations are LuaCATS comments (`---@class`, `---@field`,
-- `---@param`, `---@return`): the convention for a host API that exists
-- nowhere outside this project. Nothing executes this file. The same
-- annotations are legal inside a script, where they are comments.
--
-- Every ```lua fence below is runnable as written against a live instance.

-- ---------------------------------------------------------------------------
-- The language
-- ---------------------------------------------------------------------------
-- The interpreter is Lua 5.4 with its full standard library. The names a
-- script reaches for most: io, os, string, table, math, utf8, coroutine,
-- load, require. Two jinn-specific facts about them:
--   * `require("./name")` loads `name.lua` from the directory of the file
--     that calls it. A name without the `./` goes through `package.path`.
--   * `jinn lua serve` turns stdout and stdin into the MCP transport, so
--     there `print` and every `io` write go to stderr, `io.read` and
--     `io.stdin:read` raise, and `os.exit` follows `jinn.exit`'s rule.

-- ---------------------------------------------------------------------------
-- Composite shapes
-- ---------------------------------------------------------------------------

---A name filter for `/run`'s `tools` and `skills` knobs.
---
---`names` needs at least one entry: an empty Lua table encodes as the JSON
---object `{}`, not the array `[]`, and the instance refuses it with
---`names: invalid type: map, expected a sequence`. To deny nothing, deny a
---name that does not exist.
---@class NameFilter
---@field mode "allow"|"deny"
---@field names string[]

---The knobs every `/run` accepts. All optional; absent means the default,
---and the default for every one of them is "none". A run inherits nothing
---from the instance except, possibly, its directory (see `cwd`).
---@class RunKnobs
---@field cwd? string The directory the run is rooted in: `AGENTS.md` discovery and the `bash` tool's working directory resolve against it. Absolute, and an existing directory, or the request is a 400 naming the path. Absent: the calling session's cwd when the script was launched from a session (one that exported `JINN_SESSION_ID`), else the instance's own working directory. That is the one thing a run takes from its caller.
---@field tools? NameFilter Which tools the run may use. See `NameFilter` for the empty-names trap.
---@field skills? NameFilter Which skills the run may use. Same shape and trap as `tools`.
---@field mcp? string[] MCP servers to enable, by the names they carry in `jinn.toml`. Absent means none.
---@field endpoint? string The routing tag to send this run through. A selector: absent means the calling session's own route when it chose one, else the model's seeded endpoint (the session sets it, no work needed); present means that tag. Learn the names with `jinn remote endpoints <model>`. A tag not among the model's is a 400 listing the known ones; a model whose provider has no endpoints (zai, subscriptions) refuses the knob outright.
---@field persona? string A persona name. Absent is `empty`, the shipped persona with no body and a one-line compaction block. A persona without a `<compaction>` block is a 400 — a run has no one watching to catch the fallback.
---@field reasoning_effort? string The model's reasoning level: minimal, low, medium, high, xhigh, max.
---@field context_files? boolean Turn on environment discovery: the user's `_static.md` and the `AGENTS.md`/context files under the run's cwd go into the system prompt, the same files a regular session gets. Absent is false, which is also why `cwd` matters only when this is true or a file-reading tool is allowed.
---@field timeout_secs? integer The instance's hold-the-turn budget in seconds, default 600, at most 3600. `jinn.llm.request` adds 30 to this for its own HTTP timeout so the client never hangs up before the instance's budget does.

---One provider request. `prompt` is required; a missing one raises
---naming the field before any request is sent. `model` is optional:
---absent, the body carries no model key and the instance runs on the
---calling session's model (found through `JINN_SESSION_ID`), else the
---instance's seed model, and refuses the call only when neither exists.
---An alloy caller resolves to the one member it would use next.
---@class LlmRequest : RunKnobs
---@field prompt string
---@field model? string

---What a successful request returns. `session_id` is the archived session
---the run created — real, parented to the launching session, fetchable
---later with `session_fetch`.
---@class LlmReply
---@field text string
---@field session_id string

---A yes/no question for a decision model. The answer is `noul`, the
---probability that the condition holds. `criteria` optionally describes
---what counts as true and as false. Its keys are the **strings** `"true"`
---and `"false"` — `true`/`false` are keywords and cannot be table keys, so
---write `["true"] = "…"` / `["false"] = "…"`.
---@class NoulQuestion
---@field type "noul"
---@field instructions string
---@field criteria? { [string]: string }

---A pick-one question. `criteria` maps each option's key to its
---description; the answer's `choice` is one of those keys.
---@class ChoiceQuestion
---@field type "choice"
---@field instructions string
---@field criteria { [string]: string }

---An on-a-scale question. `criteria` lists the levels lowest first; the
---answer's `score` is an index into it.
---@class ScoreQuestion
---@field type "score"
---@field instructions string
---@field criteria string[]

---@alias DecisionQuestion NoulQuestion|ChoiceQuestion|ScoreQuestion

---One answer. **Check `type` before reading a number.** A `refusal` has no
---`noul`, `choice`, or `score` field: the provider declined the question,
---and "not answered" is never a safe or negative verdict.
---@class DecisionAnswer
---@field type "noul"|"choice"|"score"|"refusal"
---@field noul? number
---@field choice? string
---@field score? number
---@field probabilities? { [string]: number }
---@field confidence? number

---One decision call. `state` is what the questions are about — a string,
---or a table of related context. `questions` maps each question's key to
---the question; each answer comes back under the same key. `model` is
---optional: absent, the call uses the decision model picked in
---`<leader>sd`, and with no model picked the call raises naming the picker.
---@class DecideRequest
---@field state string|table
---@field questions { [string]: DecisionQuestion }
---@field model? string

---What a successful decision call returns: the answers keyed by question,
---and the model that served them.
---@class DecideReply
---@field answers { [string]: DecisionAnswer }
---@field model string

---A raw HTTP request. `url` may be a bare path (`"/run"`): it resolves to
---the launching instance when `JINN_PORT` is set, and is an error naming the
---fix when it is not. An absolute url is used as-is.
---@class HttpRequest
---@field url string
---@field method? string Default `"GET"`.
---@field headers? { [string]: string } Applied on top of the automatic `X-Jinn-Session` header. A name or value that is not UTF-8 raises.
---@field body? string
---@field timeout? number Seconds for this one request: default 120, `0` disables the client timeout. Independent of the script-wide `--timeout`, which is extended by the wait and so counts only compute.

---Every response is a table, non-200 included. Transport failure is the
---one thing that raises — see the contract on `jinn.http.request`.
---`body` is the response's RAW BYTES as a Lua string, which is 8-bit
---clean: an image, an archive, or any other non-text body arrives exactly
---as sent. A text body is simply the text.
---@class HttpResponse
---@field status integer
---@field headers { [string]: string }
---@field body string The raw bytes. `#res.body` is the byte count.

---A child process. No shell is involved: `program` is executed directly.
---@class ProcRequest
---@field program string
---@field args? string[] An array of strings; absent is `{}`. A non-array raises.
---@field stdin? string Raw bytes written to the child's stdin, closed after the last byte. Absent leaves the child's stdin closed.
---@field current_dir? string The child's working directory. Absent is the script's own cwd.

---@class ProcResult
---@field status integer The child's exit (0 success); `-1` when a signal killed it.
---@field stdout string The child's stdout as RAW BYTES, exactly as it wrote them.
---@field stderr string The child's stderr as RAW BYTES, exactly as it wrote them.

---The spec `jinn.tool` registers. `input` is a JSON-schema object —
---`{ type = "object", properties = { ... } }` — and a property is
---required unless its schema says `optional = true`. A call that omits a
---required property is refused before the handler runs.
---@class ToolSpec
---@field name string
---@field description string
---@field input? { [string]: any }

-- ---------------------------------------------------------------------------
-- The table
-- ---------------------------------------------------------------------------

---The `jinn` table — everything a script can call.
---@class jinn
---The trailing argv after the script name, 1-indexed. `jinn.args[1]`
---is the first argument after `--`; absent arguments are `nil`.
---@field args string[]

---File access. Relative paths resolve against the process cwd.
---Every call RAISES on failure (`cannot read \`path\`: …`); nothing
---returns a sentinel. `pcall` the ones that can fail.
---
---```lua
---local text = jinn.fs.read("notes.txt")        -- string; raises if absent
---jinn.fs.write("out.txt", text)                -- true
---if jinn.fs.exists("skip.txt") then ... end    -- boolean
---local names = jinn.fs.list_dir(".")           -- {string}, 1-indexed
---jinn.fs.remove("out.txt")                     -- true
---```
---@class jinn.fs

---The file's RAW BYTES as a Lua string — 8-bit clean, so a binary file
---round-trips through `read` then `write` byte for byte. Raises
---`cannot read \`path\`: …` when absent.
---@param path string
---@return string
function jinn.fs.read(path) end

---Returns `true`. Raises `cannot write \`path\`: …`. `content` is
---written as its bytes, so a string from `jinn.fs.read` or `res.body`
---lands on disk unaltered.
---@param path string
---@param content string
---@return boolean
function jinn.fs.write(path, content) end

---`true` when the path exists, file or directory.
---@param path string
---@return boolean
function jinn.fs.exists(path) end

---Entry names only (not full paths), sorted as the directory yields them.
---@param path string
---@return string[]
function jinn.fs.list_dir(path) end

---Removes the file or empty directory. Returns `true`.
---@param path string
---@return boolean
function jinn.fs.remove(path) end

---The process environment. The one family with a sentinel instead of a
---raise: `get` returns `nil` for an absent variable and never raises.
---
---```lua
---local port = jinn.env.get("JINN_PORT")  -- string, or nil by hand
---jinn.env.set("MY_FLAG", "1")
---```
---@class jinn.env

---@param name string
---@return string?
function jinn.env.get(name) end

---@param name string
---@param value string
function jinn.env.set(name, value) end

---stdin and stderr. `print` goes to stdout; `eprint` is the channel
---for errors and diagnostics that must not mix into a reply.
---
---```lua
---local input = jinn.stdio.read()          -- stdin to EOF; string
---jinn.stdio.eprint("usage: hello.lua <port>")  -- returns nothing
---```
---@class jinn.stdio

---Reads stdin to EOF, as raw bytes. Raises `cannot read stdin: …` on an I/O error.
---@return string
function jinn.stdio.read() end

---Writes one line to stderr. Raises `cannot write stderr: …`.
---@param s string
function jinn.stdio.eprint(s) end

---JSON. Sequential 1..n tables are arrays; an EMPTY table is `{}`, the
---object — not `[]`. That matters wherever the receiver wants an array
---(see `NameFilter.names`). Both directions raise on malformed input.
---
---```lua
---local body = jinn.json.encode({ prompt = "hi", model = "m/m" })
---local reply = jinn.json.decode(res.body)
---```
---Encodes a Lua value as JSON. A Lua string that is not UTF-8 raises,
---naming the key or array index it sits under.
---@class jinn.json

---@param value any
---@return string
function jinn.json.encode(value))

---@param text string
---@return any
function jinn.json.decode(text) end

---TOML. A table containing `nil` raises on encode — TOML has no null.
---A Lua string that is not UTF-8 raises on encode, naming the key it
---sits under, and a document that is not UTF-8 raises on decode.
---@class jinn.toml

---@param value any
---@return string
function jinn.toml.encode(value) end

---@param text string
---@return any
function jinn.toml.decode(text) end

---Sleep and exit, set at the top level.
---`sleep` blocks for `millis` milliseconds. The wait is compute: a sleep
---that runs past `--timeout` ends the script when it returns.
---@param millis integer
function jinn.sleep(millis) end

---`exit` ends the SCRIPT'S PROCESS immediately with `code` (default 0):
---the code reaches the shell, nothing unwinds, no `pcall` catches it.
---@param code? integer
function jinn.exit(code) end

---A raw HTTP request — one blocking call. Use this for endpoints that
---are not `/run`, or when you want the status. For a provider request
---prefer `jinn.llm.request`, which wraps this and raises on every
---failure.
---
---The failure model, precisely: a TRANSPORT failure (refused
---connection, timeout) RAISES `request to \`url\` failed: …`. A non-200
---is NOT a raise — it comes back as `status` with the server's error in
---`body`. That is the opposite of `jinn.llm.request`, and the reason
---the one-liner for `/run` by hand needs three checks and a `pcall`.
---
---```lua
---local ok, res = pcall(jinn.http.request, {
---    url = "/run",
---    method = "POST",
---    headers = { ["content-type"] = "application/json" },
---    body = jinn.json.encode({ prompt = "hello world", model = "zai/glm-5.3-flash" }),
---})
---if not ok then jinn.stdio.eprint(tostring(res):match("^[^\n]*")) return 1 end
---if res.status ~= 200 then jinn.stdio.eprint(res.body) return 1 end
---print(jinn.json.decode(res.body).text)
---```
---
---`res.body` is the raw bytes, so a download is one request and one
---`io.open` in `"wb"` mode — the mode that writes bytes as they are.
---
---```lua
---local res = jinn.http.request{ url = "https://example.com/cat.png" }
---if res.status ~= 200 then jinn.stdio.eprint("status " .. res.status) return 1 end
---local f = assert(io.open("cat.png", "wb"))   -- "wb": write the bytes, no newline translation
---f:write(res.body)
---f:close()
---```
---@class jinn.http

---@param request HttpRequest
---@return HttpResponse
function jinn.http.request(request) end

---A one-shot provider request through the launching instance's `/run`.
---The run starts with nothing enabled: no tools, skills, MCP servers,
---persona, or context files unless a knob asks for one. Its prompt is
---rendered from the `behavioral` system template, and it is rooted in
---the calling session's directory unless `cwd` says otherwise.
---
---RAISES on every failure shape — transport, a non-200 (with the
---server's `error` sentence), and a 200 whose `outcome ~= "succeeded"`
---(with the turn's text). Wrap it in `pcall`: a caught call is a reply,
---`ok == true` means `reply.text` is text.
---
---```lua
---local ok, reply = pcall(jinn.llm.request, {
---    model = "zai/glm-5.3-flash",
---    prompt = "Read note.txt in your cwd and reply with its contents.",
---    cwd = "/home/me/repo",                            -- the run is rooted here
---    tools = { mode = "allow", names = { "bash" } },   -- a NameFilter
---})
---if not ok then
---    jinn.stdio.eprint(tostring(reply):match("^[^\n]*"))  -- the first line only
---    return 1
---end
---print(reply.text)        -- the model's reply
---print(reply.session_id)  -- the archived run session
---```
---@class jinn.llm

---@param request LlmRequest
---@return LlmReply
function jinn.llm.request(request) end

---Ask a decision model typed questions about `state` and read back
---one calibrated answer per question, in one forward pass — no prose
---to parse. Reaches the instance's `POST /decide`; the API key stays
---on the instance.
---
---`state` and `questions` are required; a missing or wrongly-typed
---one raises naming the field before any request is sent. `model`
---is optional and defaults to the decision model picked in
---`<leader>sd`; with no model anywhere the call raises with the
---server's help sentence naming the picker.
---
---RAISES on every failure shape — transport, a non-200 (with the
---server's `error` sentence), and a 200 whose body cannot be decoded.
---A **refused question does not raise**: it comes back as
---`{ type = "refusal" }` under its key, so check `type` before
---reading a number.
---
---```lua
---local ok, reply = pcall(jinn.llm.decide, {
---    state = "My checkout page shows a blank screen after I click Pay.",
---    questions = {
---        is_bug = { type = "noul", instructions = "Is the customer reporting a software defect?",
---                   criteria = { ["true"] = "A behaviour that differs from what was intended",
---                               ["false"] = "A question, a request, or feedback" } },
---        team   = { type = "choice", instructions = "Which team should own this ticket?",
---                   criteria = { account = "Login or profile", payments = "Checkout or billing" } },
---    },
---})
---if not ok then jinn.stdio.eprint(tostring(reply):match("^[^\n]*")) return 1 end
---local bug = reply.answers.is_bug
---if bug.type == "noul" then print(string.format("is_bug: %.2f", bug.noul)) end
---```
---
---Format with `string.format("%s: %.2f", …)`. Call string methods with
---the colon, `s:format(a)`, never `("x").format(a)`: Lua parses that as
---a call of the literal and shifts the arguments left. Iterate arrays
---with `ipairs` and the answers map with `pairs`; print in a fixed key
---order when order matters, since `pairs` has none.
---@param request DecideRequest
---@return DecideReply
function jinn.llm.decide(request) end

---One session, written to one self-contained file on the instance's
---disk, and the file's absolute path handed back. Reaches the
---instance's `POST /export`; the file lands where the instance runs,
---never where the script runs.
---
---`session_id` is required; a missing or wrongly-typed one raises
---naming the field before any request is sent. `path` is optional:
---absent writes `chat-export.html` in the session's working directory
---(climbing to `chat-export-2.html` while the name is taken). An
---absolute `path` is used as given, a leading `~` expands to the home
---directory, and anything else is relative to the **session's** working
---directory. The format follows the extension: `.html`/`.htm` or
---`.md`/`.markdown`; any other is refused.
---
---Any session the instance knows exports by id — loaded, unloaded, or
---archived — and an archived one is not activated. Find ids with
---`jinn.remote`'s `GET /sessions`, or read `JINN_SESSION_ID` for the
---session that launched the script.
---
---RAISES on every failure shape — transport, a non-200 (with the
---instance's `error` sentence, a 404 for an unknown session), and a
---200 whose body carries no path. The wait does not count against
---`--timeout`, like `jinn.llm.request`.
---
---```lua
---local ok, reply = pcall(jinn.session.export, { session_id = jinn.env.get("JINN_SESSION_ID") })
---if not ok then jinn.stdio.eprint(tostring(reply):match("^[^\n]*")) return 1 end
---jinn.proc.run{ program = "s3cmd", args = { "put", reply.path, "s3://bucket/" } }
---```
---@class jinn.session

---@param request { session_id: string, path?: string }
---@return { path: string }
function jinn.session.export(request) end

---Run a child process. No shell: `program` is exec'd directly, so no
---globbing, no pipes, no `$VAR`. RAISES `cannot run \`program\`: …`
---when it cannot be spawned. Output is captured, not streamed; the
---child's run time is compute, so a child that outlives `--timeout`
---ends the script when it exits.
---
---```lua
---local r = jinn.proc.run({ program = "git", args = { "status", "--short" }, current_dir = "/home/me/repo" })
---if r.status ~= 0 then jinn.stdio.eprint(r.stderr) return 1 end
---print(r.stdout)
---```
---@class jinn.proc

---@param request ProcRequest
---@return ProcResult
function jinn.proc.run(request) end

---Register an MCP tool — `jinn lua serve` mode only. Under plain
---`run` it raises naming the serve subcommand. `handler` is called with
---the argument table and returns a table. A wedged call (one that
---outlives its timeout) poisons the server: see lua.md's MCP section.
---
---```lua
---jinn.tool({ name = "echo", description = "Echo the input",
---    input = { type = "object", properties = { text = { type = "string" } } } },
---  function(args) return { text = args.text } end)
---```
---@param spec ToolSpec
---@param handler fun(args: { [string]: any }): { [string]: any }
function jinn.tool(spec, handler) end

---Drive the shared browser daemon — the same twelve-tool surface as the
---`browser` MCP server. Every function except `open_tab` and
---`list_tabs` takes the `tab` id those two return. `snapshot` is a
---DOM-selector walk; `evaluate` returns the script's last top-level
---expression and passes IIFE-tailed scripts through unwrapped. On a
---consent banner, prefer snapshot `click` refs over script-side
---`.click()` or screenshot-measured coordinates.
---
---```lua
---local tab = jinn.browser.open_tab({ url = "https://example.com" })
---local snap = jinn.browser.snapshot({ tab = tab })
---jinn.browser.click({ tab = tab, ref = snap.refs["More information"] })
---jinn.browser.close_tab({ tab = tab })
---```
---@class jinn.browser

---@param request { url: string }
---@return string
function jinn.browser.open_tab(request) end

---@return string[]
function jinn.browser.list_tabs() end

---@param request { tab: string, url: string }
function jinn.browser.navigate(request) end

---@param request { tab: string }
---@return { [string]: any }
function jinn.browser.snapshot(request) end

---@param request { tab: string, ref: string }
function jinn.browser.click(request) end

---@param request { tab: string, x: number, y: number }
function jinn.browser.click_at(request) end

---@param request { tab: string, ref: string, text: string }
function jinn.browser.type(request) end

---@param request { tab: string, key: string }
function jinn.browser.press(request) end

---Returns the script's last top-level expression value.
---@param request { tab: string, script: string }
---@return any
function jinn.browser.evaluate(request) end

---@param request { tab: string }
---@return { path: string }
function jinn.browser.screenshot(request) end

---@param request { tab: string, condition: string }
function jinn.browser.wait(request) end

---@param request { tab: string }
function jinn.browser.close_tab(request) end
