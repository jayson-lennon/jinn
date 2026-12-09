-- jinn.d.luau — the shapes of the `jinn` table, for scripts run by `jinn luau`.
--
-- This file is the AUTHORITY for every `jinn.*` shape: the type, the
-- contract, and a runnable example, on the same lines. luau.md (beside this
-- file) is the narrative — the worked example, the bare-terminal case, the
-- failure-shapes story, serving MCP — and its table is an index that points
-- here. Read this before writing a script.
--
-- The `---` blocks are doc comments in Luau's own idiom. Every ```lua fence
-- inside one is runnable as written against a live instance.

-- ---------------------------------------------------------------------------
-- Composite shapes
-- ---------------------------------------------------------------------------

--- A name filter for `/run`'s `tools` and `skills` knobs.
---
--- `names` needs at least one entry: an empty Lua table encodes as the JSON
--- object `{}`, not the array `[]`, and the instance refuses it with
--- `names: invalid type: map, expected a sequence`. To deny nothing, deny a
--- name that does not exist.
export type NameFilter = {
	mode: "allow" | "deny",
	names: { string },
}

--- The knobs every `/run` accepts. All optional; absent means the default,
--- and the default for every one of them is "none". A run inherits nothing
--- from the instance except, possibly, its directory (see `cwd`).
export type RunKnobs = {
	--- The directory the run is rooted in: `AGENTS.md` discovery and the
	--- `bash` tool's working directory resolve against it. Absolute, and an existing directory,
	--- or the request is a 400 naming the path.
	---
	--- Absent: the calling session's cwd when the script was launched from a
	--- session (one that exported `JINN_SESSION_ID`), else the instance's own
	--- working directory. That is the one thing a run takes from its caller.
	cwd: string?,

	--- Which tools the run may use. See `NameFilter` for the empty-names trap.
	tools: NameFilter?,

	--- Which skills the run may use. Same shape and trap as `tools`.
	skills: NameFilter?,

	--- MCP servers to enable, by the names they carry in `jinn.toml`.
	--- Absent means none.
	mcp: { string }?,

	--- The routing tag to send this run through. A selector: absent means
	--- the calling session's own route when it chose one, else the model's
	--- seeded endpoint (the session sets it, no work needed); present means
	--- that tag. Learn the names with
	--- `jinn remote endpoints <model>`. A tag not among the model's is a
	--- 400 listing the known ones; a model whose provider has no endpoints
	--- (zai, subscriptions) refuses the knob outright.
	endpoint: string?,

	--- A persona name. Absent is `empty`, the shipped persona with no body
	--- and a one-line compaction block. A persona without a `<compaction>`
	--- block is a 400 — a run has no one watching to catch the fallback.
	persona: string?,

	--- The model's reasoning level: minimal, low, medium, high, xhigh, max.
	reasoning_effort: string?,

	--- Turn on environment discovery: the user's `_static.md` and the
	--- `AGENTS.md`/context files under the run's cwd go into the system
	--- prompt, the same files a regular session gets. Absent is false,
	--- which is also why `cwd` matters only when this is true or a
	--- file-reading tool is allowed.
	context_files: boolean?,

	--- The instance's hold-the-turn budget in seconds, default 600, at most
	--- 3600. `jinn.llm.request` adds 30 to this for its own HTTP timeout so
	--- the client never hangs up before the instance's budget does.
	timeout_secs: number?,
}

--- One provider request. `prompt` is required; a missing one raises
--- naming the field before any request is sent. `model` is optional:
--- absent, the body carries no model key and the instance runs on the
--- calling session's model (found through `JINN_SESSION_ID`), else the
--- instance's seed model, and refuses the call only when neither exists.
--- An alloy caller resolves to the one member it would use next.
export type LlmRequest = { prompt: string, model: string? } & RunKnobs

--- What a successful request returns. `session_id` is the archived session
--- the run created — real, parented to the launching session, fetchable
--- later with `session_fetch`.
export type LlmReply = {
	text: string,
	session_id: string,
}

--- A yes/no question for a decision model. The answer is `noul`, the
--- probability that the condition holds. `criteria` optionally describes
--- what counts as true and as false. Its keys are the **strings** `"true"`
--- and `"false"` — Luau's `true`/`false` are keywords and cannot be table
--- keys, so write `["true"] = "…"` / `["false"] = "…"`.
export type NoulQuestion = {
	type: "noul",
	instructions: string,
	criteria: { ["true"]: string, ["false"]: string }?,
}

--- A pick-one question. `criteria` maps each option's key to its
--- description; the answer's `choice` is one of those keys.
export type ChoiceQuestion = {
	type: "choice",
	instructions: string,
	criteria: { [string]: string },
}

--- An on-a-scale question. `criteria` lists the levels lowest first; the
--- answer's `score` is an index into it.
export type ScoreQuestion = {
	type: "score",
	instructions: string,
	criteria: { string },
}

--- One answer. **Check `type` before reading a number.** A `refusal` has no
--- `noul`, `choice`, or `score` field: the provider declined the question,
--- and "not answered" is never a safe or negative verdict.
export type DecisionAnswer =
	{ type: "noul", noul: number, confidence: number? }
	| { type: "choice", choice: string, probabilities: { [string]: number }?, confidence: number? }
	| { type: "score", score: number, probabilities: { [string]: number }?, confidence: number? }
	| { type: "refusal" }

--- One decision call. `state` is what the questions are about — a string,
--- or a table of related context. `questions` maps each question's key to
--- the question; each answer comes back under the same key. `model` is
--- optional: absent, the call uses the decision model picked in
--- `<leader>sd`, and with no model picked the call raises naming the picker.
export type DecideRequest = {
	state: string | { [string]: any },
	questions: { [string]: NoulQuestion | ChoiceQuestion | ScoreQuestion },
	model: string?,
}

--- What a successful decision call returns: the answers keyed by question,
--- and the model that served them.
export type DecideReply = {
	answers: { [string]: DecisionAnswer },
	model: string,
}

--- A raw HTTP request. `url` may be a bare path (`"/run"`): it resolves to
--- the launching instance when `JINN_PORT` is set, and is an error naming the
--- fix when it is not. An absolute url is used as-is.
export type HttpRequest = {
	url: string,
	--- Default `"GET"`.
	method: string?,
	--- Applied on top of the automatic `X-Jinn-Session` header.
	headers: { [string]: string }?,
	body: string?,
	--- Seconds for this one request: default 120, `0` disables the client
	--- timeout. Independent of the script-wide `--timeout`, which is extended
	--- by the wait and so counts only compute.
	timeout: number?,
}

--- Every response is a table, non-200 included. Transport failure is the
--- one thing that raises — see the contract on `http.request`.
export type HttpResponse = {
	status: number,
	headers: { [string]: string },
	body: string,
}

--- A child process. No shell is involved: `program` is executed directly.
export type ProcRequest = {
	program: string,
	--- An array of strings; absent is `{}`. A non-array raises.
	args: { string }?,
	--- The child's working directory. Absent is the script's own cwd.
	current_dir: string?,
}

export type ProcResult = {
	--- The child's exit code.
	status: number,
	stdout: string,
	stderr: string,
}

--- The spec `jinn.tool` registers. `input` is a JSON-schema object —
--- `{ type = "object", properties = { ... } }` — and a property is
--- required unless its schema says `optional = true`. A call that omits a
--- required property is refused before the handler runs.
export type ToolSpec = {
	name: string,
	description: string,
	input: { [string]: any }?,
}

-- ---------------------------------------------------------------------------
-- The table
-- ---------------------------------------------------------------------------

--- The `jinn` table — everything a script can call.
declare jinn: {
	--- The trailing argv after the script name, 1-indexed. `jinn.args[1]`
	--- is the first argument after `--`; absent arguments are `nil`.
	args: { [number]: string },

	--- File access. Relative paths resolve against the process cwd.
	--- Every call RAISES on failure (`cannot read \`path\`: …`); nothing
	--- returns a sentinel. `pcall` the ones that can fail.
	---
	--- ```lua
	--- local text = jinn.fs.read("notes.txt")        -- string; raises if absent
	--- jinn.fs.write("out.txt", text)                -- true
	--- if jinn.fs.exists("skip.txt") then ... end    -- boolean
	--- local names = jinn.fs.list_dir(".")           -- {string}, 1-indexed
	--- jinn.fs.remove("out.txt")                     -- true
	--- ```
	fs: {
		--- The file's contents. Raises `cannot read \`path\`: …` when absent.
		read: (path: string) -> string,
		--- Returns `true`. Raises `cannot write \`path\`: …`.
		write: (path: string, content: string) -> boolean,
		--- `true` when the path exists, file or directory.
		exists: (path: string) -> boolean,
		--- Entry names only (not full paths), sorted as the directory yields them.
		list_dir: (path: string) -> { string },
		remove: (path: string) -> boolean,
	},

	--- The process environment. The one family with a sentinel instead of a
	--- raise: `get` returns `nil` for an absent variable and never raises.
	---
	--- ```lua
	--- local port = jinn.env.get("JINN_PORT")  -- string, or nil by hand
	--- jinn.env.set("MY_FLAG", "1")
	--- ```
	env: {
		get: (name: string) -> string?,
		set: (name: string, value: string) -> (),
	},

	--- stdin and stderr. `print` goes to stdout; `eprint` is the channel
	--- for errors and diagnostics that must not mix into a reply.
	---
	--- ```lua
	--- local input = jinn.stdio.read()          -- stdin to EOF; string
	--- jinn.stdio.eprint("usage: hello.luau <port>")  -- returns nothing
	--- ```
	stdio: {
		--- Reads stdin to EOF. Raises `cannot read stdin: …` on an I/O error.
		read: () -> string,
		--- Writes one line to stderr. Raises `cannot write stderr: …`.
		eprint: (s: string) -> (),
	},

	--- JSON. Sequential 1..n tables are arrays; an EMPTY table is `{}`, the
	--- object — not `[]`. That matters wherever the receiver wants an array
	--- (see `NameFilter.names`). Both directions raise on malformed input.
	---
	--- ```lua
	--- local body = jinn.json.encode({ prompt = "hi", model = "m/m" })
	--- local reply = jinn.json.decode(res.body)
	--- ```
	json: {
		encode: (value: any) -> string,
		decode: (text: string) -> any,
	},

	--- TOML. A table containing `nil` raises on encode — TOML has no null.
	toml: {
		encode: (value: any) -> string,
		decode: (text: string) -> any,
	},

	--- Sleep and exit, set at the top level.
	--- `sleep` blocks for `millis` milliseconds.
	--- `exit` ends the SCRIPT'S PROCESS immediately with `code` (default 0):
	--- the code reaches the shell, nothing unwinds, no `pcall` catches it.
	sleep: (millis: number) -> (),
	exit: (code: number?) -> (),

	--- A raw HTTP request — one blocking call. Use this for endpoints that
	--- are not `/run`, or when you want the status. For a provider request
	--- prefer `jinn.llm.request`, which wraps this and raises on every
	--- failure.
	---
	--- The failure model, precisely: a TRANSPORT failure (refused
	--- connection, timeout) RAISES `request to \`url\` failed: …`. A non-200
	--- is NOT a raise — it comes back as `status` with the server's error in
	--- `body`. That is the opposite of `jinn.llm.request`, and the reason
	--- the one-liner for `/run` by hand needs three checks and a `pcall`.
	---
	--- ```lua
	--- local ok, res = pcall(jinn.http.request, {
	---     url = "/run",
	---     method = "POST",
	---     headers = { ["content-type"] = "application/json" },
	---     body = jinn.json.encode({ prompt = "hello world", model = "zai/glm-5.3-flash" }),
	--- })
	--- if not ok then jinn.stdio.eprint(tostring(res):match("^[^\n]*")) return 1 end
	--- if res.status ~= 200 then jinn.stdio.eprint(res.body) return 1 end
	--- print(jinn.json.decode(res.body).text)
	--- ```
	http: {
		request: (request: HttpRequest) -> HttpResponse,
	},

	--- A one-shot provider request through the launching instance's `/run`.
	--- The run starts with nothing enabled: no tools, skills, MCP servers,
	--- persona, or context files unless a knob asks for one. Its prompt is
	--- rendered from the `behavioral` system template, and it is rooted in
	--- the calling session's directory unless `cwd` says otherwise.
	---
	--- RAISES on every failure shape — transport, a non-200 (with the
	--- server's `error` sentence), and a 200 whose `outcome ~= "succeeded"`
	--- (with the turn's text). Wrap it in `pcall`: a caught call is a reply,
	--- `ok == true` means `reply.text` is text.
	---
	--- ```lua
	--- local ok, reply = pcall(jinn.llm.request, {
	---     model = "zai/glm-5.3-flash",
	---     prompt = "Read note.txt in your cwd and reply with its contents.",
	---     cwd = "/home/me/repo",                            -- the run is rooted here
	---     tools = { mode = "allow", names = { "bash" } },   -- a NameFilter
	--- })
	--- if not ok then
	---     jinn.stdio.eprint(tostring(reply):match("^[^\n]*"))  -- the first line only
	---     return 1
	--- end
	--- print(reply.text)        -- the model's reply
	--- print(reply.session_id)  -- the archived run session
	--- ```
	llm: {
		request: (request: LlmRequest) -> LlmReply,

		--- Ask a decision model typed questions about `state` and read back
		--- one calibrated answer per question, in one forward pass — no prose
		--- to parse. Reaches the instance's `POST /decide`; the API key stays
		--- on the instance.
		---
		--- `state` and `questions` are required; a missing or wrongly-typed
		--- one raises naming the field before any request is sent. `model`
		--- is optional and defaults to the decision model picked in
		--- `<leader>sd`; with no model anywhere the call raises with the
		--- server's help sentence naming the picker.
		---
		--- RAISES on every failure shape — transport, a non-200 (with the
		--- server's `error` sentence), and a 200 whose body cannot be decoded.
		--- A **refused question does not raise**: it comes back as
		--- `{ type = "refusal" }` under its key, so check `type` before
		--- reading a number.
		---
		--- ```lua
		--- local ok, reply = pcall(jinn.llm.decide, {
		---     state = "My checkout page shows a blank screen after I click Pay.",
		---     questions = {
		---         is_bug = { type = "noul", instructions = "Is the customer reporting a software defect?",
		---                    criteria = { ["true"] = "A behaviour that differs from what was intended",
		---                                ["false"] = "A question, a request, or feedback" } },
		---         team   = { type = "choice", instructions = "Which team should own this ticket?",
		---                    criteria = { account = "Login or profile", payments = "Checkout or billing" } },
		---     },
		--- })
		--- if not ok then jinn.stdio.eprint(tostring(reply):match("^[^\n]*")) return 1 end
		--- local bug = reply.answers.is_bug
		--- if bug.type == "noul" then print(string.format("is_bug: %.2f", bug.noul)) end
		--- ```
		---
		--- Format with `string.format("%s: %.2f", …)` or backtick interpolation
		--- `` `is_bug: {bug.noul:.2f}` `` — `{}` is not a Luau placeholder. Call
		--- string methods with `:`, never `("x").format(a)`: Luau parses that as
		--- a call of the literal, drops it, and shifts the arguments left.
		--- Iterate arrays with `ipairs` and the answers map with `pairs`; print
		--- in a fixed key order when order matters, since `pairs` has none.
		decide: (request: DecideRequest) -> DecideReply,
	},

	--- One session, written to one self-contained file on the instance's
	--- disk, and the file's absolute path handed back. Reaches the
	--- instance's `POST /export`; the file lands where the instance runs,
	--- never where the script runs.
	---
	--- `session_id` is required; a missing or wrongly-typed one raises
	--- naming the field before any request is sent. `path` is optional:
	--- absent writes `chat-export.html` in the session's working directory
	--- (climbing to `chat-export-2.html` while the name is taken). An
	--- absolute `path` is used as given, a leading `~` expands to the home
	--- directory, and anything else is relative to the **session's** working
	--- directory. The format follows the extension: `.html`/`.htm` or
	--- `.md`/`.markdown`; any other is refused.
	---
	--- Any session the instance knows exports by id — loaded, unloaded, or
	--- archived — and an archived one is not activated. Find ids with
	--- `jinn.remote`'s `GET /sessions`, or read `JINN_SESSION_ID` for the
	--- session that launched the script.
	---
	--- RAISES on every failure shape — transport, a non-200 (with the
	--- instance's `error` sentence, a 404 for an unknown session), and a
	--- 200 whose body carries no path. The wait does not count against
	--- `--timeout`, like `jinn.llm.request`.
	---
	--- ```lua
	--- local ok, reply = pcall(jinn.session.export, { session_id = jinn.env.get("JINN_SESSION_ID") })
	--- if not ok then jinn.stdio.eprint(tostring(reply):match("^[^\n]*")) return 1 end
	--- jinn.proc.run{ program = "s3cmd", args = { "put", reply.path, "s3://bucket/" } }
	--- ```
	session: {
		export: (request: { session_id: string, path: string? }) -> { path: string },
	},

	--- Run a child process. No shell: `program` is exec'd directly, so no
	--- globbing, no pipes, no `$VAR`. RAISES `cannot run \`program\`: …`
	--- when it cannot be spawned. Output is captured, not streamed; a
	--- program that never exits blocks the script until `--timeout`.
	---
	--- ```lua
	--- local r = jinn.proc.run({ program = "git", args = { "status", "--short" }, current_dir = "/home/me/repo" })
	--- if r.status ~= 0 then jinn.stdio.eprint(r.stderr) return 1 end
	--- print(r.stdout)
	--- ```
	proc: {
		run: (request: ProcRequest) -> ProcResult,
	},

	--- Register an MCP tool — `jinn luau serve` mode only. Under plain
	--- `run` it raises naming the serve subcommand. `handler` is called with
	--- the argument table and returns a table. A wedged call (one that
	--- outlives its timeout) poisons the server: see luau.md's MCP section.
	---
	--- ```lua
	--- jinn.tool({ name = "echo", description = "Echo the input",
	---     input = { type = "object", properties = { text = { type = "string" } } } },
	---   function(args) return { text = args.text } end)
	--- ```
	tool: (spec: ToolSpec, handler: (args: { [string]: any }) -> { [string]: any }) -> (),

	--- Drive the shared browser daemon — the same twelve-tool surface as the
	--- `browser` MCP server. Every function except `open_tab` and
	--- `list_tabs` takes the `tab` id those two return. `snapshot` is a
	--- DOM-selector walk; `evaluate` returns the script's last top-level
	--- expression and passes IIFE-tailed scripts through unwrapped. On a
	--- consent banner, prefer snapshot `click` refs over script-side
	--- `.click()` or screenshot-measured coordinates.
	---
	--- ```lua
	--- local tab = jinn.browser.open_tab({ url = "https://example.com" })
	--- local snap = jinn.browser.snapshot({ tab = tab })
	--- jinn.browser.click({ tab = tab, ref = snap.refs["More information"] })
	--- jinn.browser.close_tab({ tab = tab })
	--- ```
	browser: {
		open_tab: (request: { url: string }) -> string,
		list_tabs: () -> { string },
		navigate: (request: { tab: string, url: string }) -> (),
		snapshot: (request: { tab: string }) -> { [string]: any },
		click: (request: { tab: string, ref: string }) -> (),
		click_at: (request: { tab: string, x: number, y: number }) -> (),
		type: (request: { tab: string, ref: string, text: string }) -> (),
		press: (request: { tab: string, key: string }) -> (),
		--- Returns the script's last top-level expression value.
		evaluate: (request: { tab: string, script: string }) -> any,
		screenshot: (request: { tab: string }) -> { path: string },
		wait: (request: { tab: string, condition: string }) -> (),
		close_tab: (request: { tab: string }) -> (),
	},
}
