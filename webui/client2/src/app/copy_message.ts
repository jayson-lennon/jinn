// **Copy message**, the entry menu's first item — the terminal's `y`,
// done in the browser.
//
// Like the session-id yank beside it, the copy is the browser's own: the
// text is already on the page, nothing crosses the socket, and the only
// thing the user sees is the outcome, as one toast — a confirmation when
// the text is on the clipboard, a refusal when nothing put it there.
//
// One kind needs the server first. A tool result the server truncated
// arrives with its full output left off the socket, and the terminal's `y`
// copies that untruncated output; so the page fetches it from the route
// the "full output" disclosure already uses before writing anything.
// Nothing reaches the clipboard until the fetch settles.

import type { ClientStore } from '../store/store';
import type { EntryEnvelope } from '../protocol/protocol';
import { copyText } from './clipboard';
import { pushToast } from '../overlays/toast_state';
import { TOOL_OUTPUT_PREFIX } from '../transcript/shared';
import { copyTextFor, needsFullOutput } from '../transcript/copy_text';

/** The toast a copy that went through shows. */
export const COPIED_MESSAGE = 'Copied message';

/** The toast a copy that nothing could complete shows. */
export const COPY_MESSAGE_FAILED = 'Could not copy the message';

/**
 * Copies `envelope`'s text to the clipboard and shows the outcome. A
 * truncated tool result has its full output fetched first; one whose full
 * output cannot be had is refused, since a truncated copy is not the
 * copy the item names.
 */
export async function copyMessage(
  store: ClientStore,
  envelope: EntryEnvelope,
  sessionId: string | null,
): Promise<void> {
  let text: string | null = copyTextFor(envelope);
  if (needsFullOutput(envelope)) text = await fetchFullOutput(sessionId, envelope.entry.id);
  if (text === null) {
    pushToast(store, COPY_MESSAGE_FAILED, 'error');
    return;
  }
  const ok = await copyText(text);
  pushToast(store, ok ? COPIED_MESSAGE : COPY_MESSAGE_FAILED, ok ? 'info' : 'error');
}

/**
 * The full output of one tool result, from the route the "full output"
 * disclosure uses; null when the server has none to give or the page has
 * no session to name.
 */
async function fetchFullOutput(sessionId: string | null, entryId: string): Promise<string | null> {
  if (sessionId === null) return null;
  try {
    const response = await fetch(`${TOOL_OUTPUT_PREFIX}${sessionId}/${entryId}`);
    return response.ok ? await response.text() : null;
  } catch {
    return null;
  }
}
