Note to agent: Continue session {session_id}.

You may have been given additional context in your window to assist you with
the continuation.

Gather enough information from session {session_id} to continue the work,
including checking the todo list via `todo_get_list`. Read its tail first with
`session_fetch`, widen the window or drill into an entry by ID when you need
more, and run other tools — the shell, a web search, whatever the work calls
for — as you normally would. Then carry on where the work left off; do not ask
the user to repeat anything you could have read.

If the user asks about something you have no knowledge of after you continue,
search session {session_id} briefly with `session_search` to see whether it was
discussed before you say that you do not know.
