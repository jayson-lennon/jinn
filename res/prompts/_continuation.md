Note to agent: Continue session {session_id}.

The context window was just cleared. Earlier messages are excluded from
context, not deleted: the transcript still holds every entry, and the tools
below read it. Anything pinned stays in context.

## Read the thread first

- Read the last 20 user messages and 20 conversation entries using the available tools.
- Based on these messages, make targeted session searches to gather context.
- A session holds many tasks and runs continuously, with an occasional context clear.
- If you have a task in your context, determine if it needs to be completed. If so, complete it. If not, ignore it.
- If there is nothing to do, then say you are ready and stop.

`session_fetch` with `view: "user"` returns what the user said.
`session_fetch` with `view: "conversation"` returns the thread — user,
assistant, system, error, and compaction entries — without tool calls, tool
results, or thinking. Both default to 20 entries and take `limit`. Pass
`before` with an entry id to read the entries older than it. Drill into one
entry with `entry_id`.

- A task in your context may be finished. The thread settles it; read before
  you act.
- An instruction in your context is current until the thread shows it was
  completed or replaced.
- Do not invent work. A conversational thread has none to continue.

If the user asks about something you have no knowledge of, search session
{session_id} briefly with `session_search` before you say that you do not
know.
