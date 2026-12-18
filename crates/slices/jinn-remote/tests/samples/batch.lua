-- batch.lua — a sample, not a shipped tool.
--
-- Sends each line of an input file to a running jinn as one `POST /run`
-- request and appends each reply to an output file, in input order. The
-- point is to show the shape: Lua over `jinn.http` against the remote
-- surface, with the prompt + profile travelling as one JSON body.
--
-- Usage (through the integration test, or by hand against a live jinn):
--   jinn lua --timeout 0 run batch.lua <input> <output> <base-url> <request-template.json>
--
--   input              one prompt per line; blank and whitespace-only
--                      lines are skipped
--   output             replies appended here, one per line, in order
--   base-url           http://127.0.0.1:<port>  (jinn remote instances)
--   request-template   a JSON object holding every RunRequest field
--                      except `prompt` — tools, skills, mcp, model,
--                      persona, timeout_secs
--
-- `--timeout 0` on the jinn side disables Lua's own wall clock: a
-- batch of long turns must not be killed by a 30-second script budget.
-- The server-side deadline (the template's timeout_secs, or the
-- instance's ten-minute default) is the one that bounds each request.

-- Exit codes are the chunk's return value: `return N` is the script's
-- exit code (0 success), so the caller — a shell, or a test running the
-- script in-process — reads the outcome without the script killing the
-- process under it. `jinn.exit` is a hard process exit and is not used.

local args = jinn.args
if #args < 4 then
    jinn.stdio.eprint(
        "usage: batch.lua <input> <output> <base-url> <request-template.json>"
    )
    return 2
end

local input_path, output_path, base_url, template_path =
    args[1], args[2], args[3], args[4]

local function read_file(path)
    local ok, text = pcall(jinn.fs.read, path)
    if not ok then
        return nil, ("cannot read `%s`"):format(path)
    end
    return text
end

-- The template is the profile every line shares. A prompt field in it
-- is a mistake: each line supplies its own.
local template_text, read_error = read_file(template_path)
if template_text == nil then
    jinn.stdio.eprint(read_error)
    return 2
end
local template = jinn.json.decode(template_text)
if template.prompt ~= nil then
    jinn.stdio.eprint("the request template must not carry a `prompt`; each line is the prompt")
    return 2
end

local input_text = read_file(input_path)
if input_text == nil then
    jinn.stdio.eprint(("cannot read `%s`"):format(input_path))
    return 2
end

-- Blank and whitespace-only lines are skipped, not sent: an empty
-- prompt is a 400 from the server, and a gap in a list is not a request.
local function is_blank(line)
    return line:match("^%s*$") ~= nil
end

local function append_line(path, line)
    local existing = jinn.fs.exists(path) and jinn.fs.read(path) or ""
    jinn.fs.write(path, existing .. line .. "\n")
end

-- One request. Returns nil on success, or a sentence for stderr and the
-- exit code 1: the batch stops at the first failure so the output file
-- holds only replies that landed, in order.
local function run_one(prompt)
    local request = {}
    for key, value in pairs(template) do
        request[key] = value
    end
    request.prompt = prompt
    local response = jinn.http.request{
        url = base_url .. "/run",
        method = "POST",
        headers = { ["content-type"] = "application/json" },
        body = jinn.json.encode(request),
    }
    if response.status ~= 200 then
        return ("run failed with HTTP %d: %s"):format(response.status, response.body)
    end
    local reply = jinn.json.decode(response.body)
    if reply.outcome ~= "succeeded" then
        return ("run ended %s in session %s: %s"):format(reply.outcome, reply.session_id, reply.text)
    end
    append_line(output_path, reply.text)
    return nil
end

-- Start from an empty output file so a rerun never stacks on the last one.
jinn.fs.write(output_path, "")

local count = 0
for line in (input_text .. "\n"):gmatch("(.-)\n") do
    if not is_blank(line) then
        local failure = run_one(line)
        if failure then
            jinn.stdio.eprint(failure)
            return 1
        end
        count = count + 1
    end
end

print(("ran %d prompt(s)"):format(count))
return 0
