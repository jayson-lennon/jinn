// Session-ID yank for the web UI — the terminal's `y`, done in the browser.
//
// The terminal's yank stages a clipboard request its own writer drains; a
// browser cannot reach that path. So the page copies the id itself — the
// id is already on the page, since every row and the session header carry
// it — and the only thing the user sees is the outcome, as one toast: a
// confirmation when the id is on the clipboard, a refusal when nothing put
// it there. Nothing crosses the socket, and the server is asked nothing.

import type { ClientStore } from '../store/store';
import { copyText } from './clipboard';
import { pushToast } from '../overlays/toast_state';

/** The toast a copy that went through shows. */
export const COPIED_SESSION_ID = 'Copied session id';

/** The toast a copy that nothing could complete shows. */
export const COPY_SESSION_ID_FAILED = 'Could not copy the session id';

/**
 * Copies `id` to the clipboard and shows the outcome. A null id — no
 * session to copy — does nothing at all, since a caller that reaches here
 * with nothing to copy has nothing to confirm or refuse either.
 */
export async function yankSessionId(store: ClientStore, id: string | null): Promise<void> {
  if (id === null) return;
  const ok = await copyText(id);
  pushToast(store, ok ? COPIED_SESSION_ID : COPY_SESSION_ID_FAILED, ok ? 'info' : 'error');
}
