-- cwd.luau — the minimal POST /run with the `cwd` knob.
--
-- Same as hello.luau, plus `cwd`: the run is rooted in the directory the
-- script names instead of the instance's own. The fake turn does not read
-- files, so the test observes the knob through the session the server
-- built, not through the reply.
--
-- Usage: jinn luau --timeout 0 run cwd.luau <port> <dir> [model]

local port = jinn.args[1]
local dir = jinn.args[2]
if port == nil or dir == nil then
    jinn.stdio.eprint("usage: cwd.luau <port> <dir> [model]")
    return 2
end
local model = jinn.args[3] or "zai/glm-5.3-flash"

local res = jinn.http.request{
    url = "http://127.0.0.1:" .. port .. "/run",
    method = "POST",
    headers = { ["content-type"] = "application/json" },
    body = jinn.json.encode({
        prompt = "hello world",
        model = model,
        cwd = dir,
    }),
}
if res.status ~= 200 then
    -- stderr is lost under the test harness; the test reads this back.
    jinn.fs.write(dir .. "/refusal.txt", tostring(res.status) .. " " .. res.body)
    return 1
end
return 0
