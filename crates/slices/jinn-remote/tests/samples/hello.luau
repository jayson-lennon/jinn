-- hello.luau — one prompt to one model, nothing else.
--
-- The minimal POST /run: a prompt and a model. Nothing is inherited —
-- the run has no persona text, no tools, no skills, no MCP servers, no
-- _static.md, no AGENTS.md from the cwd. The bare model.
--
-- Usage: jinn luau --timeout 0 run hello.luau <port> [model]
--   port    from `jinn remote instances`
--   model   an expanded provider/model id; defaults to zai/glm-5.3-flash

local port = jinn.args[1]
if port == nil then
    jinn.stdio.eprint("usage: hello.luau <port> [model]")
    return 2
end
local model = jinn.args[2] or "zai/glm-5.3-flash"

local res = jinn.http.request{
    url = "http://127.0.0.1:" .. port .. "/run",
    method = "POST",
    headers = { ["content-type"] = "application/json" },
    body = jinn.json.encode({
        prompt = "hello world",
        model = model,
    }),
}
if res.status ~= 200 then
    jinn.stdio.eprint(res.body)
    return 1
end
local reply = jinn.json.decode(res.body)
print(reply.text)
return 0
