-- decide.luau — one decision call through jinn.llm.decide, nothing else.
--
-- The minimal decision: a state and one yes/no question, no model named,
-- so the call uses the decision model picked in the instance's <leader>sd
-- picker. Prints the answer's probability and the model that served it,
-- or "refused" when the provider declines the question.
--
-- Usage: jinn luau run decide.luau <port> <result_file> [error_file]
--   port         the instance's listener port; `jinn.llm.decide` resolves
--                `/decide` against it the same way `jinn.llm.request` does.
--   result_file  where the one result line is written, so a caller can
--                read it back; stdout gets it too.
--   error_file   when named, a failed call writes its message here (one
--                line); stderr gets it too.

local port = jinn.args[1]
if port == nil then
    jinn.stdio.eprint("usage: decide.luau <port> [error_file]")
    return 2
end
local result_file = jinn.args[2]
local error_file = jinn.args[3]
if result_file == nil then
    jinn.stdio.eprint("usage: decide.luau <port> <result_file> [error_file]")
    return 2
end

local ok, reply = pcall(jinn.llm.decide, {
    state = "My checkout page shows a blank screen after I click Pay.",
    questions = {
        is_bug = { type = "noul", instructions = "Is the customer reporting a software defect?" },
    },
})
if not ok then
    local message = tostring(reply)
    jinn.stdio.eprint(message:match("^[^\n]*"))
    if error_file then
        jinn.fs.write(error_file, message)
    end
    return 1
end

local answer = reply.answers.is_bug
local line
if answer.type == "refusal" then
    line = "refused"
else
    line = string.format("noul=%.2f model=%s", answer.noul, reply.model)
end
print(line)
jinn.fs.write(result_file, line)
return 0
