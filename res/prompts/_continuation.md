Continue session {session_id}.

Your context was just cleared: the conversation above is no longer in your
window, and nothing was summarized. The session itself is unchanged — every
message, tool call, and result is still on disk, and the user still sees the
whole transcript.

Gather enough information from that session to continue the work. Read its
tail first with `session_fetch` (omit `session_id` to read this one), widen
the window or drill into an entry by id when you need more, and run other
tools — the shell, a web search, whatever the work calls for — as you
normally would. Then carry on where the work left off; do not ask the user
to repeat anything you could have read.

If the user asks about something you have no knowledge of after you continue,
search session {session_id} briefly with `session_search` to see whether it
was discussed before you say you do not know.
